---
name: verify
description: Verify ring-recorder by recording from a fake Home Assistant and a real WebRTC camera on loopback, keeping the MP4 clips, and looking at them. Use after changing recording, reconnects, the MP4 writer, notifications, the health check or a media dependency. Skip for docs-only changes.
---

# Verify ring-recorder

`cargo test` deletes the clips it records. This skill keeps them, so you can see what a person would get on their phone.

**Do not point it at a real Home Assistant without an explicit go-ahead.** That opens Live View on a real camera and can send real notifications.

## Launch

Needs Rust, and `ffmpeg` with `ffprobe` to look at the clips. No camera, token, network or fixed port. Run everything in one shell, from the repo root. A cold build takes several minutes.

```sh
cargo build --locked && cargo test --locked --no-run
OUT=$(mktemp -d); mkdir "$OUT/clips"
# record <test>...: run these cases from tests/e2e.rs against the real binary and keep their files
record() { TMPDIR=$OUT KEEP_CLIPS=1 cargo test --locked --test e2e -- --nocapture "$@"; }
probe() { ffprobe -v error -show_entries stream=codec_name,width,height,duration,nb_frames -of compact "$1"; }
```

Ready when both cargo commands exit 0.

## Drive

1. Record a motion event that turns into a doorbell press, with notifications. The log says `Triggered by event.front_door_motion`, then `..._ding`. One `.mp4` and one `.jpg` are left, and no `.part` file.

```sh
record one_notification_follows_the_clip
find "$OUT" -type f | grep clips
```

2. Look at the clip. It has an `h264` stream of 320x180 and an `opus` stream of about the same length, 4 seconds or more. It decodes without errors. View `frame.png` and the `.jpg`: both show colour bars and a running clock, not a grey or smeared picture.

```sh
CLIP=$(find "$OUT" -name '*.mp4' | head -1)
probe "$CLIP"; ffmpeg -v error -i "$CLIP" -f null - && echo decodes
ffmpeg -v error -y -i "$CLIP" -ss 2 -frames:v 1 "$OUT/frame.png"; cp "${CLIP%.mp4}.jpg" "$OUT/still.jpg"
```

If your change is about another case, pass its test name to `record` and probe those clips too.

Then try to break it:

3. Home Assistant drops the connection in the middle, and a stop arrives while recording. The first case leaves two clips that both decode, the second leaves one short clip, and neither leaves a `.part` file.

```sh
record a_disconnect_does_not_cut_the_event_short stopping_saves_the_clip
for clip in $(find "$OUT"/ring-e2e-disconnect-* "$OUT"/ring-e2e-stop-* -name '*.mp4'); do probe "$clip" | head -1; ffmpeg -v error -i "$clip" -f null - && echo decodes; done
find "$OUT" -name '*.part'
```

4. Run the binary by hand with nothing to connect to. `--health` exits 1, and `kitchen` exits 1 with `unknown camera`. The listener keeps retrying with `listener disconnected`, and exits 0 on SIGTERM.

```sh
export HA_URL=ws://127.0.0.1:1/api/websocket CLIPS_DIR=$OUT/clips
./target/debug/ring-recorder --health; echo "exit $?"
./target/debug/ring-recorder kitchen; echo "exit $?"
./target/debug/ring-recorder & PID=$!; sleep 4; kill $PID; wait $PID; echo "exit $?"
```

Not covered: a real Ring camera, a real Home Assistant, a phone showing the notification, and the Docker image.

## Clean up

```sh
unset HA_URL CLIPS_DIR; rm -rf "${OUT:?}"
```

## Report

Give the `ffprobe` line for each clip, the frame you looked at, and the result of each break attempt. Say what was not covered.
