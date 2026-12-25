# Event recording

A motion or doorbell event opens Live View and saves an MP4 with sound. Another event makes the clip longer. A lost connection or a stop must not lose what was seen.

## Sub-features

- One clip for motion followed by a doorbell press
- A second clip when the connection to Home Assistant drops
- A stop in the middle saves the clip

## How to get to it (user POV)

Someone walks up to the door. The clip shows up in the `Ring` folder of Home Assistant's media browser.

## Driving it with the stand-in

Preconditions: Doctor passed.

1. Motion, then a doorbell press while it records. One clip of about 13 seconds: the 3 before the press and the 10 after it. A clip of 10 seconds means that the press did not make it longer.

```sh
ring front_door_motion && recording && sleep 3 && house event.front_door_ding; saved 1
frame "$(fresh)" 2 event-frame
```

2. Home Assistant drops the connection two seconds in. Two clips, and the log says `reopening Live View`. Together they last most of the 10 seconds.

```sh
ring front_door_motion && recording && sleep 2 && house hangup; saved 2
grep -E 'lost its session|reopening' "$EVIDENCE/recorder.log" | tail -2
```

3. An event while Home Assistant is away. It is recorded once it is back, and there is exactly one new clip.

```sh
idle && house offline && house hangup && sleep 1 && ring garage_motion && sleep 1 && house online; saved 1; echo "new clips: $(fresh | grep -c .)"
```

4. Stop the recorder two seconds into a clip. It exits 0, a short clip of about 2 seconds is left, and there is no `.part` file. Then start it again.

```sh
ring front_door_motion && recording && sleep 2 && kill "$APP" && { wait "$APP"; echo "exit $?"; play "$(fresh)"; echo "part files: $(clips | grep -c '\.part$')"; start; }
```

## Gotchas

- Every start replays the last events. One from the last 30 seconds is recorded again, by design, so step 4 may start another clip. The next `ring` waits for it.
- The video goes from one local process to another over this Mac's own network address. The recorder has no setting for loopback.
