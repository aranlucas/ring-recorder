use crate::{Event, env, ha};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// What happens while one incident is recorded.
pub enum News {
    Event(Event),
    /// A still of the clip that is being recorded, by its name without extension.
    Picture(String),
    Saved(String),
}

// The phone apps refuse larger videos.
const LARGEST_VIDEO: u64 = 50_000_000;
const INSTRUCTIONS: &str = "These are frames of one doorbell or security camera clip, in order \
    from left to right. Say what happens in one plain sentence of at most 15 words, for a phone \
    notification. Mention people, vehicles, animals and packages, and whether something was left \
    or taken. Do not guess who anyone is. Do not mention frames, images or the camera.";

pub fn enabled() -> bool {
    !env("NOTIFY", "").is_empty()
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

async fn report(camera: &'static str, mut news: UnboundedReceiver<News>) {
    let tag = format!("ring-{camera}-{}", chrono::Utc::now().timestamp());
    let mut event = Event::Motion;
    let mut picture = None;
    let mut said = String::new();
    while let Some(item) = news.recv().await {
        let mut message = format!("{event:?}");
        let mut video = None;
        match item {
            News::Event(new) => {
                // A doorbell press says more than the motion around it.
                if event == Event::Motion {
                    event = new;
                }
                message = format!("{event:?}");
            }
            News::Picture(name) => picture = Some(name),
            News::Saved(name) => {
                if describes() {
                    match describe(&name).await {
                        Ok(text) => message = format!("{event:?}: {text}"),
                        Err(e) => eprintln!("{camera} has no description: {e:#}"),
                    }
                }
                let path = crate::root().join(&name).with_extension("mp4");
                video = path
                    .metadata()
                    .is_ok_and(|m| m.len() <= LARGEST_VIDEO)
                    .then(|| name.clone());
                picture = Some(name);
            }
        }
        // Wait for something to show, and say each thing once.
        let Some(name) = &picture else { continue };
        if video.is_none() && said == message {
            continue;
        }
        let quiet = said.starts_with(&format!("{event:?}"));
        send(camera, &tag, &message, name, video.as_deref(), quiet).await;
        said = message;
    }
    if said.is_empty() {
        let message = format!("{event:?}, but Live View did not open");
        send(camera, &tag, &message, "", None, false).await;
    }
}

async fn send(camera: &str, tag: &str, text: &str, name: &str, video: Option<&str>, quiet: bool) {
    let mut data = json!({"tag":tag,"group":"ring","alert_once":quiet});
    if quiet {
        data["push"] = json!({"interruption-level":"passive"});
    }
    if let Some(name) = video {
        data["video"] = format!("/media/{}/{name}.mp4", media()).into();
    } else if !name.is_empty() {
        data["image"] = format!("/media/{}/{name}.jpg", media()).into();
    }
    let mut title = camera.replace('_', " ");
    title[..1].make_ascii_uppercase();
    let message = json!({"title":title,"message":text,"data":data});
    for target in env("NOTIFY", "").split(',') {
        let service = target.trim().trim_start_matches("notify.");
        if let Err(e) = ha::call("notify", service, message.clone(), false).await {
            eprintln!("{camera} could not notify {service}: {e:#}");
        }
    }
}

/// Where Home Assistant's media browser has the clips folder.
fn media() -> String {
    env("HA_MEDIA", "local/Ring")
}

async fn describe(name: &str) -> Result<String> {
    let path = format!("{}/{name}.jpg", media());
    let request = json!({
        "task_name": "Ring clip",
        "entity_id": env("DESCRIBE_WITH", ""),
        "instructions": INSTRUCTIONS,
        "attachments": [{
            "media_content_id": format!("media-source://media_source/{path}"),
            "media_content_type": "image/jpeg",
        }],
    });
    let reply = ha::call("ai_task", "generate_data", request, true).await?;
    let text = one_line(&reply["response"]["data"]).context("empty reply")?;
    Ok(text)
}

fn one_line(reply: &Value) -> Option<String> {
    let line = reply.as_str()?.lines().find(|l| !l.trim().is_empty())?;
    let line = line.trim().trim_matches('"');
    Some(line.chars().take(160).collect())
}

/// Turns a clip's path into the name the messages use, such as `garage/2026-…`.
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
