mod clock;
mod ha;
mod mp4;
mod notify;
mod picture;
mod record;
mod supervise;
mod video;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc::{UnboundedSender, unbounded_channel},
    task::JoinSet,
    time::{sleep, timeout},
};

const EVENTS: [&str; 3] = [
    "event.front_door_motion",
    "event.front_door_ding",
    "event.garage_motion",
];
const CAMERAS: [&str; 2] = ["front_door", "garage"];
const STAMP: &str = "%Y-%m-%d_%H-%M-%S";

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn root() -> PathBuf {
    env("CLIPS_DIR", "/clips").into()
}

fn seconds(name: &str, default: u64) -> Result<Duration> {
    let value = env(name, &default.to_string());
    Ok(Duration::from_secs(value.parse().context(name.to_owned())?))
}

/// Docker stops a container with SIGTERM, which the first process in it ignores
/// unless it asks for the signal.
async fn terminated() {
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut cameras = std::env::args().skip(1).collect::<Vec<_>>();
    if cameras == ["--health"] {
        // For a container health check: exit 0 only if Home Assistant accepts the token.
        ha::socket().await?;
        println!("Home Assistant accepted the token");
        return Ok(());
    }
    let supervised = cameras.first().is_some_and(|a| a == "--supervised");
    if supervised {
        cameras.remove(0);
    }
    if cameras.is_empty() {
        return listen().await;
    }
    ensure!(
        cameras.iter().all(|c| CAMERAS.contains(&c.as_str())),
        "unknown camera"
    );
    if !supervised {
        // A bad value must not open Live View first.
        seconds("CLIP_SECONDS", 60)?;
        maintain()?;
    }
    cameras.sort();
    cameras.dedup();
    let results =
        futures_util::future::join_all(cameras.iter().map(|c| record::record(c, supervised))).await;
    results.into_iter().collect()
}

/// In order of importance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Event {
    Motion,
    Doorbell,
}

fn camera(entity: &str) -> Option<(&'static str, Event)> {
    match entity {
        "event.front_door_motion" => Some(("front_door", Event::Motion)),
        "event.front_door_ding" => Some(("front_door", Event::Doorbell)),
        "event.garage_motion" => Some(("garage", Event::Motion)),
        _ => None,
    }
}

/// An event entity's state is the time of its last event.
fn recent(state: &str) -> bool {
    DateTime::parse_from_rfc3339(state).is_ok_and(|at| {
        let age = Utc::now().signed_duration_since(at).num_milliseconds();
        (-5000..=30000).contains(&age)
    })
}

/// The last state of each entity, which outlives a connection. Home Assistant
/// repeats current states on every subscription, so this is what tells an event
/// that happened while we were away from one we already recorded.
#[derive(Default)]
struct Seen(HashMap<String, String>);

impl Seen {
    /// The new events in a `subscribe_entities` message.
    fn update(&mut self, event: &Value) -> Vec<(&'static str, Event)> {
        let added = event["a"].as_object().into_iter().flatten();
        let changed = event["c"].as_object().into_iter().flatten();
        let states = added
            .map(|(entity, state)| (entity, &state["s"]))
            .chain(changed.map(|(entity, diff)| (entity, &diff["+"]["s"])));
        let mut events = vec![];
        for (entity, state) in states {
            let (Some(event), Some(state)) = (camera(entity), state.as_str()) else {
                continue;
            };
            // An entity that was unavailable comes back with its old time.
            if !recent(state) || self.0.get(entity).is_some_and(|old| old == state) {
                continue;
            }
            println!("Triggered by {entity}");
            self.0.insert(entity.clone(), state.to_owned());
            events.push(event);
        }
        events
    }
}

/// A file that another recorder or the notifier removed meanwhile is not an error.
fn present<T>(result: std::io::Result<T>) -> Result<Option<T>> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        result => Ok(Some(result?)),
    }
}

fn cleanup(root: &Path, limit: u64) -> Result<()> {
    let now = SystemTime::now();
    let mut clips = Vec::new();
    for camera in CAMERAS {
        let dir = root.join(camera);
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let Some(entry) = present(entry)? else {
                continue;
            };
            let path = entry.path();
            let name = entry.file_name();
            let Some((stamp, kind)) = name.to_str().and_then(|n| n.split_once('.')) else {
                continue;
            };
            let Some(file_type) = present(entry.file_type())? else {
                continue;
            };
            if !file_type.is_file()
                || stamp.len() != 19
                || NaiveDateTime::parse_from_str(stamp, STAMP).is_err()
            {
                continue;
            }
            let Some(info) = present(entry.metadata())? else {
                continue;
            };
            let age = now
                .duration_since(info.modified()?)
                .unwrap_or_default()
                .as_secs();
            match kind {
                "part" | notify::STILL | notify::STILLS | notify::FRAMES if age > 3600 => {
                    present(fs::remove_file(path))?;
                }
                "jpg" if age > 3600 && !path.with_extension("mp4").exists() => {
                    present(fs::remove_file(path))?;
                }
                "mp4" => {
                    let picture = path.with_extension("jpg").metadata().map_or(0, |m| m.len());
                    clips.push((age, path, info.len() + picture));
                }
                _ => {}
            }
        }
    }
    clips.sort_unstable();
    let mut total: u64 = clips.iter().map(|c| c.2).sum();
    for (age, path, size) in clips.into_iter().rev() {
        if age <= 30 * 86400 && total <= limit {
            break;
        }
        present(fs::remove_file(&path))?;
        // A clip's picture goes with it.
        let _ = fs::remove_file(path.with_extension("jpg"));
        total -= size;
    }
    Ok(())
}

fn maintain() -> Result<()> {
    // A new setup has no clips folder yet, and measuring its free space needs one.
    let root = root();
    fs::create_dir_all(&root)?;
    // Only a full disk may stop a recording, not a clip that could not be tidied.
    if let Err(e) = cleanup(&root, 5_000_000_000) {
        eprintln!("cleanup: {e:#}");
    }
    ensure!(
        fs2::available_space(&root)? >= 2_000_000_000,
        "less than 2 GB free"
    );
    Ok(())
}

type Cameras = HashMap<&'static str, UnboundedSender<Event>>;

async fn stream_events(cameras: &Cameras, seen: &mut Seen) -> Result<()> {
    let mut ws = ha::socket().await?;
    ha::subscribe(&mut ws).await?;
    println!("Listening for {}", EVENTS.join(", "));
    loop {
        let msg = ha::next(&mut ws).await?;
        for (camera, event) in seen.update(&msg["event"]) {
            let _ = cameras[camera].send(event);
        }
    }
}

async fn listen() -> Result<()> {
    // A bad value must stop the start, not lose the first event.
    seconds("CLIP_SECONDS", 60)?;
    seconds("MAX_CLIP_SECONDS", 180)?;
    tokio::spawn(async {
        loop {
            if let Err(e) = maintain() {
                eprintln!("cleanup: {e}");
            }
            sleep(Duration::from_secs(3600)).await;
        }
    });
    let mut recorders = JoinSet::new();
    let mut cameras = Cameras::new();
    for camera in CAMERAS {
        let (tx, rx) = unbounded_channel();
        cameras.insert(camera, tx);
        recorders.spawn(supervise::supervise(camera, rx));
    }
    let mut seen = Seen::default();
    let events = async {
        loop {
            if let Err(e) = stream_events(&cameras, &mut seen).await {
                eprintln!("listener disconnected: {e}");
            }
            sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::select! {
        _ = events => {}
        _ = terminated() => {}
    }
    // Closing the channels ends the clips. Docker allows ten seconds.
    drop(cameras);
    timeout(Duration::from_secs(8), recorders.join_all())
        .await
        .context("recordings did not finish")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_new_events_trigger() {
        let mut seen = Seen::default();
        let at = |offset| (Utc::now() + chrono::Duration::seconds(offset)).to_rfc3339();
        let motion = "event.front_door_motion";
        // Subscribing reports every entity as it is now.
        let old = at(-120);
        let snapshot = json!({"a":{
            motion:{"s":old}, "event.front_door_ding":{"s":"unknown"}, "event.garage_motion":{"s":at(-3)}}});
        assert_eq!(seen.update(&snapshot), [("garage", Event::Motion)]);
        assert!(seen.update(&snapshot).is_empty());
        let change = |entity: &str, state: &str| json!({"c":{entity:{"+":{"s":state}}}});
        assert!(seen.update(&change(motion, "unavailable")).is_empty());
        assert!(seen.update(&change(motion, &old)).is_empty());
        assert!(seen.update(&change(motion, &at(60))).is_empty());
        let now = at(0);
        assert_eq!(
            seen.update(&change(motion, &now)),
            [("front_door", Event::Motion)]
        );
        assert!(seen.update(&change(motion, "unavailable")).is_empty());
        assert!(seen.update(&change(motion, &now)).is_empty());
        assert_eq!(
            seen.update(&change("event.front_door_ding", &now)),
            [("front_door", Event::Doorbell)]
        );
        assert!(seen.update(&change("light.porch", &now)).is_empty());
        assert!(
            seen.update(&json!({"c":{motion:{"+":{"a":{}}}}}))
                .is_empty()
        );
        assert!(seen.update(&Value::Null).is_empty());
    }

    #[test]
    fn a_vanished_file_is_skipped() -> Result<()> {
        let missing = std::env::temp_dir().join(format!("ring-gone-{}", std::process::id()));
        assert!(present(fs::metadata(&missing))?.is_none());
        let not_a_folder = std::env::temp_dir().join(format!("ring-file-{}", std::process::id()));
        fs::write(&not_a_folder, b"x")?;
        assert!(present(fs::read_dir(&not_a_folder)).is_err());
        fs::remove_file(not_a_folder)?;
        Ok(())
    }

    #[test]
    fn retention_across_cameras() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ring-test-{}", std::process::id()));
        for camera in CAMERAS {
            fs::create_dir_all(root.join(camera))?;
        }
        let create = |name: &str, age: u64| -> Result<_> {
            let path = root.join(name);
            fs::write(&path, b"clip")?;
            fs::File::open(&path)?.set_modified(SystemTime::now() - Duration::from_secs(age))?;
            Ok(path)
        };
        let expired = create("garage/2026-01-01_00-00-00.mp4", 31 * 86400)?;
        let old = create("front_door/2026-01-02_00-00-00.mp4", 100)?;
        let recent = create("garage/2026-01-03_00-00-00.mp4", 0)?;
        let other = create("garage/snapshot.jpg", 31 * 86400)?;
        let stale = create("garage/2026-01-04_00-00-00.part", 3700)?;
        let active = create("garage/2026-01-05_00-00-00.part", 0)?;
        let orphan = create("garage/2026-01-06_00-00-00.jpg", 3700)?;
        let frames = create("garage/2026-01-03_00-00-00.frames.jpg", 3700)?;
        let picture = create("garage/2026-01-03_00-00-00.jpg", 3700)?;
        let expired_picture = create("garage/2026-01-01_00-00-00.jpg", 0)?;
        cleanup(&root, 100)?;
        assert!(!expired_picture.exists() && !frames.exists());
        assert!(!expired.exists() && !stale.exists() && old.exists());
        assert!(!orphan.exists() && picture.exists());
        // The recent clip and its picture.
        cleanup(&root, 8)?;
        assert!(!old.exists() && recent.exists() && active.exists() && other.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
