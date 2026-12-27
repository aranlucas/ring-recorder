use crate::{
    Event, maintain,
    notify::{self, News},
    record::{RECORDING, SAVED, STARTED},
    seconds,
};
use anyhow::{Context, Result};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc::UnboundedReceiver,
    time::{Instant, sleep, sleep_until},
};

// Pauses before reopening a Live View that failed or ended early.
const RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
const WORTH_REOPENING: Duration = Duration::from_secs(1);

/// Records one camera's events until `events` closes. This is the only owner of
/// the recorder process and its deadline, so no event can fall between clips.
pub async fn supervise(camera: &'static str, mut events: UnboundedReceiver<Event>) {
    while let Some(event) = events.recv().await {
        let mut next = Some(event);
        while let Some(event) = next {
            next = cover(camera, event, &mut events).await.unwrap_or_else(|e| {
                eprintln!("{camera} failed: {e:#}");
                None
            });
        }
    }
}

/// Records from an event until a clip's length after the last one. Returns
/// a later event that still needs a recording of its own.
async fn cover(
    camera: &'static str,
    event: Event,
    events: &mut UnboundedReceiver<Event>,
) -> Result<Option<Event>> {
    let news = notify::start(camera);
    let _ = news.send(News::Event(event));
    let clip = seconds("CLIP_SECONDS", 60)?;
    // Constant motion must not drain a battery camera in one go.
    let cap = Instant::now() + seconds("MAX_CLIP_SECONDS", 180)?;
    let mut end = None;
    let mut retries = RETRIES.iter();
    // A follow-up belongs to the event, even if Live View restarts before the cap.
    let mut uncovered = None;
    // All senders are gone when we are shutting down.
    while !events.is_closed() {
        maintain()?;
        // Release the WebRTC and jitter buffers completely between events.
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--supervised", camera])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut hold = child.stdin.take();
        let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        let mut open = true;
        let mut extended = None;
        loop {
            tokio::select! {
                line = lines.next_line() => match line? {
                    Some(line) if line == RECORDING => {
                        end.get_or_insert_with(|| (Instant::now() + clip).min(cap));
                    }
                    Some(line) => {
                        if let Some(name) = line.strip_prefix(STARTED) {
                            let _ = news.send(News::Started(name.to_owned()));
                        } else if let Some(name) = line.strip_prefix(SAVED) {
                            let _ = news.send(News::Saved(name.to_owned()));
                        }
                    }
                    None => break,
                },
                event = events.recv(), if open => match event {
                    Some(event) if hold.is_some() => {
                        extended = extended.max(Some(event));
                        let _ = news.send(News::Event(event));
                        // Before the first keyframe there is nothing to extend yet.
                        end = end.map(|_| (Instant::now() + clip).min(cap));
                        // Whoever rang gets a full clip, even at the end of a long one.
                        if event == Event::Doorbell && end == Some(cap) {
                            uncovered = Some(event);
                        }
                    }
                    Some(event) => uncovered = uncovered.max(Some(event)),
                    None => {
                        open = false;
                        hold = None;
                    }
                },
                _ = sleep_until(end.unwrap_or(cap)), if hold.is_some() => hold = None,
            }
        }
        let status = child.wait().await?;
        if !status.success() {
            eprintln!("{camera} recorder exited with {status}");
        }
        // It ran to the end we chose.
        if hold.is_none() {
            maintain()?;
            return Ok(uncovered.filter(|_| open));
        }
        let left = end.unwrap_or(cap).saturating_duration_since(Instant::now());
        match retries.next() {
            Some(pause) if left > *pause + WORTH_REOPENING => {
                eprintln!("{camera} reopening Live View for {}s", left.as_secs());
                sleep(*pause).await;
            }
            // An event may have come while this recorder was already failing.
            _ => return Ok(uncovered.max(extended)),
        }
    }
    Ok(None)
}
