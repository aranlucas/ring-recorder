# Clip storage

The recorder keeps its own folder tidy: clips go after 30 days or beyond 5 GB, and so do files left by a crash. It never removes other files.

## Sub-features

- The clips folder is made when it is missing
- Old clips go with their picture; recent ones and other files stay

## How to get to it (user POV)

It happens by itself, at every start, every hour and around each recording.

## Driving it with the stand-in

Preconditions: Doctor passed.

1. Put an old clip with its picture, an old left-over `.part` and somebody else's old file in the folder, then let an event start a clean-up. Only `keep-me.jpg` is still there.

```sh
gate && mkdir -p "$EVIDENCE/clips/garage" && for f in 2026-01-01_00-00-00.mp4 2026-01-01_00-00-00.jpg 2026-01-02_00-00-00.part keep-me.jpg; do touch -t 202601010000 "$EVIDENCE/clips/garage/$f"; done
ring garage_motion; saved 1; clips | grep -E '2026-01-0|keep-me'
```

2. Remove the whole folder while the recorder runs. The next event is recorded all the same.

```sh
gate && mv "$EVIDENCE/clips" "$EVIDENCE/clips-before-$(date +%s)" && ring front_door_motion; saved 1
```

## Gotchas

- The 5 GB limit and the 2 GB of free space are not driven here. A unit test covers the first; nothing covers the second.
