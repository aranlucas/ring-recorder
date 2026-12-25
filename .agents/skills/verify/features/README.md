# Features to verify

| File | Covers |
| --- | --- |
| [event-recording.md](event-recording.md) | A camera event becomes a clip; a second event, a lost connection, a stop |
| [notifications.md](notifications.md) | The picture, the clip and the description on the phone; a busy camera |
| [clip-storage.md](clip-storage.md) | A missing clips folder, old clips, left-over files |
| [command-line.md](command-line.md) | Recording on demand, unknown cameras, `--health` |

## Baseline preconditions

Launch, Doctor and Helpers from [SKILL.md](../SKILL.md) ran in this shell, and Doctor passed. The files can run in any order. Each waits for its own clips.

## Proof rules

- A clip counts when `play` shows an `h264` stream, an `opus` stream and a last `Lsize` line, with no error lines. `play` decodes the whole clip.
- Look at one frame with `frame` and open the PNG. It shows colour bars and a running clock, not a grey or smeared picture.
- A file name or a log line alone proves nothing about the picture.
