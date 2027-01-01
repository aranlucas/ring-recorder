use crate::{
    Event, maintain,
    notify::{self, News},
    record::{RECORDING, SAVED, STARTED},
    seconds,
};
use anyhow::{Context, Result};
use std::{
    pin::pin,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
    time::{Instant, sleep, sleep_until, timeout},
};

// Pauses before reopening a Live View that failed or ended early.
const RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
const WORTH_REOPENING: Duration = Duration::from_secs(1);
// With no more than this left, the events of a clip count as recorded.
const NEARLY_DONE: Duration = Duration::from_secs(4);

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
        let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        let mut extended = None;
        let mut recorded = false;
        let stop_requested = loop {
            tokio::select! {
                line = lines.next_line() => match line? {
                    Some(line) if line == RECORDING => {
                        recorded = true;
                        end.get_or_insert_with(|| (Instant::now() + clip).min(cap));
                    }
                    Some(line) => report(&news, &line),
                    None => break false,
                },
                event = events.recv() => match event {
                    Some(event) => {
                        extended = extended.max(Some(event));
                        let _ = news.send(News::Event(event));
                        // Before the first keyframe there is nothing to extend yet.
                        end = end.map(|_| (Instant::now() + clip).min(cap));
                        // Whoever rang gets a full clip, even at the end of a long one.
                        if event == Event::Doorbell && end == Some(cap) {
                            uncovered = Some(event);
                        }
                    }
                    None => break true,
                },
                _ = sleep_until(end.unwrap_or(cap)) => break true,
            }
        };
        let mut exit = pin!(finish(&mut child, lines, &news, Duration::from_secs(5)));
        let status = loop {
            tokio::select! {
                status = &mut exit => break status?,
                // Events during teardown belong to the next recording.
                Some(event) = events.recv(), if stop_requested => uncovered = uncovered.max(Some(event)),
            }
        };
        if !status.success() {
            eprintln!("{camera} recorder exited with {status}");
        }
        // It ran to the end we chose.
        if stop_requested {
            maintain()?;
            return Ok(uncovered.filter(|_| !events.is_closed()));
        }
        let left = end.unwrap_or(cap).saturating_duration_since(Instant::now());
        match retries.next() {
            Some(pause) if left > *pause + WORTH_REOPENING => {
                eprintln!("{camera} reopening Live View for {}s", left.as_secs());
                sleep(*pause).await;
            }
            _ if recorded && left <= NEARLY_DONE.min(clip / 2) => return Ok(uncovered),
            // An event may have come while this recorder was already failing.
            _ => return Ok(uncovered.max(extended)),
        }
    }
    Ok(None)
}

fn report(news: &UnboundedSender<News>, line: &str) {
    if let Some(name) = line.strip_prefix(STARTED) {
        let _ = news.send(News::Started(name.to_owned()));
    } else if let Some(name) = line.strip_prefix(SAVED) {
        let _ = news.send(News::Saved(name.to_owned()));
    }
}

/// Closing stdin asks the recorder to save. Give it time to report the clip
/// and close WebRTC, within the listener's eight-second shutdown budget.
async fn finish(
    child: &mut Child,
    mut lines: Lines<BufReader<ChildStdout>>,
    news: &UnboundedSender<News>,
    grace: Duration,
) -> Result<ExitStatus> {
    drop(child.stdin.take());
    let exit = async {
        while let Some(line) = lines.next_line().await? {
            report(news, &line);
        }
        child.wait().await
    };
    let status = match timeout(grace, exit).await {
        Ok(status) => status,
        Err(_) => {
            eprintln!("recorder did not stop within {grace:?}, killing it");
            child.start_kill()?;
            timeout(Duration::from_secs(1), child.wait())
                .await
                .context("recorder did not exit after kill")?
        }
    };
    Ok(status?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use tokio::sync::mpsc::unbounded_channel;

    async fn stop(script: &str, grace: Duration) -> (ExitStatus, UnboundedReceiver<News>) {
        let mut child = Command::new("sh")
            .env_clear()
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (news, received) = unbounded_channel();
        let status = timeout(
            Duration::from_secs(3),
            finish(&mut child, lines, &news, grace),
        )
        .await
        .expect("supervisor stuck")
        .unwrap();
        assert!(child.id().is_none(), "recorder not reaped");
        (status, received)
    }

    #[tokio::test]
    async fn stopping_forwards_the_final_clip() {
        let (status, mut news) = stop(
            "read line; echo 'saved garage/clip'",
            Duration::from_secs(2),
        )
        .await;
        assert!(status.success());
        assert!(matches!(news.try_recv(), Ok(News::Saved(name)) if name == "garage/clip"));
    }

    #[tokio::test]
    async fn a_stuck_recorder_is_reaped_even_if_it_closed_stdout() {
        // Replace the shell so that killing it never leaves a sleeping grandchild.
        for script in ["exec sleep 30", "exec 1>&-; exec sleep 30"] {
            let (status, _) = stop(script, Duration::from_millis(100)).await;
            assert_eq!(status.signal(), Some(9));
        }
    }
}
