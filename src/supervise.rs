use crate::{Event, maintain, record::RECORDING, seconds};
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
    while events.recv().await.is_some() {
        loop {
            match cover(camera, &mut events).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    eprintln!("{camera} failed: {e:#}");
                    break;
                }
            }
        }
    }
}

/// Records from an event until a clip's length after the last one. Returns
/// whether a later event still needs a recording of its own.
async fn cover(camera: &str, events: &mut UnboundedReceiver<Event>) -> Result<bool> {
    let clip = seconds("CLIP_SECONDS", 60)?;
    // Constant motion must not drain a battery camera in one go.
    let cap = Instant::now() + seconds("MAX_CLIP_SECONDS", 180)?;
    let mut end = None;
    let mut retries = RETRIES.iter();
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
        // Events this recorder can still cover, and ones it cannot.
        let mut extended = false;
        let mut uncovered = false;
        loop {
            tokio::select! {
                line = lines.next_line() => match line? {
                    Some(line) if line == RECORDING => {
                        end.get_or_insert_with(|| (Instant::now() + clip).min(cap));
                    }
                    Some(_) => {}
                    None => break,
                },
                event = events.recv(), if open => match event {
                    Some(event) if hold.is_some() => {
                        extended = true;
                        // Before the first keyframe there is nothing to extend yet.
                        end = end.map(|_| (Instant::now() + clip).min(cap));
                        // Whoever rang gets a full clip, even at the end of a long one.
                        uncovered |= event == Event::Doorbell && end == Some(cap);
                    }
                    Some(_) => uncovered = true,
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
            return Ok(uncovered && open);
        }
        let left = end.unwrap_or(cap).saturating_duration_since(Instant::now());
        match retries.next() {
            Some(pause) if left > *pause + WORTH_REOPENING => {
                eprintln!("{camera} reopening Live View for {}s", left.as_secs());
                sleep(*pause).await;
            }
            // An event may have come while this recorder was already failing.
            _ => return Ok(uncovered || extended),
        }
    }
    Ok(false)
}
