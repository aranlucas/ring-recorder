use crate::{Event, env, ha, picture};
use anyhow::{Context, Result};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{fs, path::Path};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::{JoinSet, spawn_blocking},
};

/// What happens while one incident is recorded. Clips go by their path in the
/// clips folder without extension, such as `garage/2026-01-31_12-00-00`.
pub enum News {
    Event(Event),
    /// The clip has its first keyframe, saved next to it as `STILL`.
    Started(String),
    /// The clip is saved. Its `STILLS` are there too if it gets a description.
    Saved(String),
}

/// Keyframes that the recorder leaves for us to draw.
pub const STILL: &str = "still";
pub const STILLS: &str = "stills";
/// The picture a description is based on. It is only there meanwhile.
pub const FRAMES: &str = "frames.jpg";

// The phone apps refuse larger videos.
const LARGEST_VIDEO: u64 = 50_000_000;
const INSTRUCTIONS: &str = "These are frames of one doorbell or security camera clip, in order \
    from left to right. Say what happens in one plain sentence of at most 15 words, for a phone \
    notification. Mention people, vehicles, animals and packages, and whether something was left \
    or taken. Do not guess who anyone is. Do not mention frames, images or the camera.";

/// The notify services to call, without empty entries such as after a last comma.
fn services() -> Vec<String> {
    env("NOTIFY", "")
        .split(',')
        .map(|service| service.trim().trim_start_matches("notify.").to_owned())
        .filter(|service| !service.is_empty())
        .collect()
}

pub fn enabled() -> bool {
    !services().is_empty()
}

/// Whether clips are described. This sends pictures to that AI Task's provider.
pub fn describes() -> bool {
    enabled() && !env("DESCRIBE_WITH", "").is_empty()
}

/// Reports one incident in a single notification that updates in place. It runs
/// on its own, so that nothing here can delay or fail a recording.
pub fn start(camera: &'static str) -> UnboundedSender<News> {
    let (tx, rx) = unbounded_channel();
    if enabled() {
        tokio::spawn(report(camera, rx));
    }
    tx
}

/// The latest clip of the incident, as far as it is known.
struct Clip {
    name: String,
    /// `image` or `video`, and its extension.
    attachment: Option<(&'static str, &'static str)>,
    description: Option<String>,
}

struct Target {
    service: String,
    /// The most important event this phone has made a sound for.
    alerted: Option<Event>,
    shown: Value,
}

async fn report(camera: &'static str, mut news: UnboundedReceiver<News>) {
    let tag = format!("ring-{camera}-{}", chrono::Utc::now().timestamp());
    let mut targets: Vec<_> = services()
        .into_iter()
        .map(|service| Target {
            service,
            alerted: None,
            shown: Value::Null,
        })
        .collect();
    let mut event = Event::Motion;
    let mut clip: Option<Clip> = None;
    let mut descriptions = JoinSet::new();
    let mut open = true;
    while open || !descriptions.is_empty() {
        tokio::select! {
            item = news.recv(), if open => match item {
                // A doorbell press says more than the motion around it.
                Some(News::Event(new)) => event = event.max(new),
                Some(News::Started(name)) => {
                    let drawn = draw(&name, STILL, "jpg").await;
                    if let Err(e) = &drawn {
                        eprintln!("{camera} has no picture: {e:#}");
                    }
                    let attachment = drawn.is_ok().then_some(("image", "jpg"));
                    clip = Some(Clip { name, attachment, description: None });
                }
                Some(News::Saved(name)) => {
                    let video = file(&name, "mp4").metadata();
                    if let Some(clip) = clip.as_mut().filter(|c| c.name == name)
                        && video.is_ok_and(|m| m.len() <= LARGEST_VIDEO)
                    {
                        clip.attachment = Some(("video", "mp4"));
                    }
                    if describes() {
                        descriptions.spawn(async { (describe(&name).await, name) });
                    }
                }
                None => open = false,
            },
            Some(done) = descriptions.join_next() => match done {
                Ok((Ok(text), name)) => {
                    if let Some(clip) = clip.as_mut().filter(|c| c.name == name) {
                        clip.description = Some(text);
                    }
                }
                Ok((Err(e), _)) => eprintln!("{camera} has no description: {e:#}"),
                Err(e) => eprintln!("{camera} has no description: {e}"),
            },
        }
        // Wait for something to show, unless nothing is coming.
        if clip.is_some() || !open {
            let content = content(camera, &tag, event, clip.as_ref());
            join_all(targets.iter_mut().map(|t| t.show(event, &content))).await;
        }
    }
}

fn content(camera: &str, tag: &str, event: Event, clip: Option<&Clip>) -> Value {
    let mut title = camera.replace('_', " ");
    title[..1].make_ascii_uppercase();
    // A tap opens the media browser. iOS calls that url and Android clickAction.
    let mut data =
        json!({"tag":tag,"group":"ring","url":"/media-browser","clickAction":"/media-browser"});
    let message = match clip {
        None => format!("{event:?}, but Live View did not open"),
        Some(clip) => {
            if let Some((kind, extension)) = clip.attachment {
                data[kind] = format!("/media/{}/{}.{extension}", media(), clip.name).into();
            }
            match &clip.description {
                Some(text) => format!("{event:?}: {text}"),
                None => format!("{event:?}"),
            }
        }
    };
    json!({"title":title,"message":message,"data":data})
}

impl Target {
    /// Makes a sound once per kind of event. Everything else updates quietly.
    async fn show(&mut self, event: Event, content: &Value) {
        if self.shown == *content {
            return;
        }
        let mut message = content.clone();
        if self.alerted >= Some(event) {
            message["data"]["alert_once"] = true.into();
            message["data"]["push"] = json!({"interruption-level":"passive"});
        }
        match ha::call("notify", &self.service, message, false).await {
            Ok(_) => {
                self.alerted = self.alerted.max(Some(event));
                self.shown = content.clone();
            }
            Err(e) => eprintln!("could not notify {}: {e:#}", self.service),
        }
    }
}

/// Where Home Assistant's media browser has the clips folder.
fn media() -> String {
    env("HA_MEDIA", "local/Ring")
}

fn file(name: &str, extension: &str) -> std::path::PathBuf {
    crate::root().join(name).with_extension(extension)
}

/// Turns the keyframes the recorder left into a picture.
async fn draw(name: &str, stills: &str, picture: &str) -> Result<()> {
    let (stills, picture) = (file(name, stills), file(name, picture));
    spawn_blocking(move || {
        let keyframes = fs::read(&stills)?;
        fs::remove_file(&stills)?;
        Ok(fs::write(picture, picture::jpeg(&keyframes)?)?)
    })
    .await?
}

async fn describe(name: &str) -> Result<String> {
    draw(name, STILLS, FRAMES).await?;
    let path = format!("{}/{name}.{FRAMES}", media());
    let request = json!({
        "task_name": "Ring clip",
        "entity_id": env("DESCRIBE_WITH", ""),
        "instructions": INSTRUCTIONS,
        "attachments": [{
            "media_content_id": format!("media-source://media_source/{path}"),
            "media_content_type": "image/jpeg",
        }],
    });
    let reply = ha::call("ai_task", "generate_data", request, true).await;
    let _ = fs::remove_file(file(name, FRAMES));
    one_line(&reply?["response"]["data"]).context("empty reply")
}

fn one_line(reply: &Value) -> Option<String> {
    let line = reply.as_str()?.lines().find(|l| !l.trim().is_empty())?;
    let line = line.trim().trim_matches('"');
    Some(line.chars().take(160).collect())
}

/// Turns a clip's path into the name that `News` uses.
pub fn name(path: &Path) -> Option<String> {
    let path = path.strip_prefix(crate::root()).ok()?.with_extension("");
    Some(path.to_str()?.to_owned())
}

#[test]
fn descriptions_fit_a_notification() {
    assert_eq!(
        one_line(&json!("\n \"A courier leaves a box.\"\nMore")).unwrap(),
        "A courier leaves a box."
    );
    assert_eq!(
        one_line(&json!("é".repeat(500))).unwrap().chars().count(),
        160
    );
    assert_eq!(one_line(&json!({"text":"no"})), None);
    assert_eq!(one_line(&json!(" \n")), None);
}
