mod ha;
mod video;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local, NaiveDateTime, Utc};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};
use tokio::{process::Command, time::timeout};
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
        setting_engine::SettingEngine,
    },
    ice::network_type::NetworkType,
    interceptor::registry::Registry,
    rtp_transceiver::{
        RTCRtpTransceiverInit, rtp_codec::RTPCodecType,
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
};

const EVENTS: [&str; 3] = [
    "event.front_door_motion",
    "event.front_door_ding",
    "event.garage_motion",
];
const CAMERAS: [&str; 2] = ["front_door", "garage"];
const STAMP: &str = "%Y-%m-%d_%H-%M-%S";
const ROOT: &str = "/clips";

async fn record(camera: &str) -> Result<()> {
    let dir = Path::new(ROOT).join(camera);
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.mp4", Local::now().format(STAMP)));
    let tmp = path.with_extension("part");
    let mut media = MediaEngine::default();
    media.register_default_codecs()?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let mut settings = SettingEngine::default();
    // IPv6 ICE succeeds on OrbStack but DTLS stalls.
    settings.set_network_types(vec![NetworkType::Udp4]);
    let api = APIBuilder::new()
        .with_setting_engine(settings)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .build();
    let pc = api.new_peer_connection(Default::default()).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    pc.on_track(Box::new(move |track, _, _| {
        let tx = tx.clone();
        Box::pin(async move {
            if track.kind() == RTPCodecType::Video {
                let _ = tx.send(track).await;
            } else {
                // The SDK serializes track callbacks. Drain audio outside the callback so video can start.
                tokio::spawn(async move { while track.read_rtp().await.is_ok() {} });
            }
        })
    }));
    for kind in [RTPCodecType::Audio, RTPCodecType::Video] {
        pc.add_transceiver_from_kind(
            kind,
            Some(RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: vec![],
            }),
        )
        .await?;
    }
    println!("{camera} opening Live View");
    let mut clip = video::Clip::default();
    let result = tokio::select! {
        r=ha::signal(&pc,camera)=>r,
        r=async {
            let track=timeout(Duration::from_secs(25),rx.recv()).await?.context("no video")?;
            println!("{camera} receiving {}",track.codec().capability.mime_type);
            timeout(Duration::from_secs(90),clip.save(&track,&tmp)).await?
        }=>r
    };
    let _ = pc.close().await;
    if let Err(error) = clip.finish().and_then(|_| Ok(fs::rename(&tmp, &path)?)) {
        let _ = fs::remove_file(&tmp);
        result?;
        return Err(error);
    }
    println!("saved {}", path.display());
    result
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut cameras = std::env::args().skip(1).collect::<Vec<_>>();
    if cameras.is_empty() {
        return listen().await;
    }
    ensure!(
        cameras.iter().all(|c| CAMERAS.contains(&c.as_str())),
        "unknown camera"
    );
    cameras.sort();
    cameras.dedup();
    let results = futures_util::future::join_all(cameras.iter().map(|c| record(c))).await;
    results.into_iter().collect()
}

fn trigger(data: &Value) -> Option<&'static str> {
    let entity = data["entity_id"].as_str()?;
    let camera = match entity {
        "event.front_door_motion" | "event.front_door_ding" => "front_door",
        "event.garage_motion" => "garage",
        _ => return None,
    };
    let old = data["from_state"]["state"].as_str()?;
    let new = data["to_state"]["state"].as_str()?;
    if old.is_empty() || old == new || old == "unavailable" {
        return None;
    }
    let age = Utc::now()
        .signed_duration_since(DateTime::parse_from_rfc3339(new).ok()?)
        .num_milliseconds();
    (-5000..=30000).contains(&age).then_some(camera)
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
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file()
                || !path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.len() == 19 && NaiveDateTime::parse_from_str(s, STAMP).is_ok()
                })
            {
                continue;
            }
            let info = entry.metadata()?;
            let age = now
                .duration_since(info.modified()?)
                .unwrap_or_default()
                .as_secs();
            match path.extension().and_then(|s| s.to_str()) {
                Some("part") if age > 3600 => fs::remove_file(path)?,
                Some("mp4") => clips.push((age, path, info.len())),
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
        fs::remove_file(path)?;
        total -= size;
    }
    Ok(())
}

fn maintain() -> Result<()> {
    cleanup(Path::new(ROOT), 5_000_000_000)?;
    ensure!(
        fs2::available_space(ROOT)? >= 2_000_000_000,
        "less than 2 GB free"
    );
    Ok(())
}

type Active = std::collections::HashMap<&'static str, tokio::task::JoinHandle<()>>;

async fn capture(camera: &'static str) -> Result<()> {
    maintain()?;
    // Release the WebRTC and jitter buffers completely between events.
    let status = Command::new(std::env::current_exe()?)
        .arg(camera)
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(status.success(), "recorder exited with {status}");
    maintain()
}

async fn stream_events(active: &mut Active) -> Result<()> {
    let mut ws = ha::socket().await?;
    ha::subscribe(&mut ws).await?;
    println!("Listening for {}", EVENTS.join(", "));
    loop {
        let msg = ha::next(&mut ws).await?;
        let data = &msg["event"]["variables"]["trigger"];
        let Some(camera) = trigger(data) else {
            continue;
        };
        if active.get(camera).is_some_and(|task| !task.is_finished()) {
            continue;
        }
        println!("Triggered by {}", data["entity_id"]);
        active.insert(
            camera,
            tokio::spawn(async move {
                if let Err(e) = capture(camera).await {
                    eprintln!("{camera} failed: {e}");
                }
            }),
        );
    }
}

async fn listen() -> Result<()> {
    tokio::spawn(async {
        loop {
            if let Err(e) = maintain() {
                eprintln!("cleanup: {e}");
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
    let mut active = Active::new();
    loop {
        if let Err(e) = stream_events(&mut active).await {
            eprintln!("listener disconnected: {e}");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_filters() {
        for (entity, camera) in EVENTS
            .into_iter()
            .zip(["front_door", "front_door", "garage"])
        {
            let mut event = json!({"entity_id":entity,"from_state":{"state":"unknown"},"to_state":{"state":Utc::now().to_rfc3339()}});
            assert_eq!(trigger(&event), Some(camera));
            event["from_state"] = event["to_state"].clone();
            assert_eq!(trigger(&event), None);
            event["from_state"] = Value::Null;
            assert_eq!(trigger(&event), None);
            event["from_state"] = json!({"state":"unavailable"});
            assert_eq!(trigger(&event), None);
            event["from_state"] = json!({"state":"unknown"});
            for offset in [-120, 60] {
                event["to_state"]["state"] =
                    json!((Utc::now() + chrono::Duration::seconds(offset)).to_rfc3339());
                assert_eq!(trigger(&event), None);
            }
        }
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
        cleanup(&root, 100)?;
        assert!(!expired.exists() && !stale.exists() && old.exists());
        cleanup(&root, 4)?;
        assert!(!old.exists() && recent.exists() && active.exists() && other.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
