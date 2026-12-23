# ring-recorder

Rust recorder for Ring cameras. It watches Ring motion and doorbell events over Home Assistant's WebSocket API and records Ring Live View to MP4 clips with sound.

## Recording

- A clip runs until 60 seconds after the last event, up to 3 minutes. A doorbell press late in a motion clip extends it, and one at the 3-minute limit gets its own clip.
- When Home Assistant or Ring drops the stream, the recorder saves what it has and reopens Live View for the time that is left, at most twice.
- An event that happens while Home Assistant is unreachable is recorded if the connection is back within 30 seconds.
- `docker stop` ends and saves the clips in progress.
- Clips go to `<camera>/<local time>.mp4`, with a `.jpg` next to them when notifications are on. The oldest are removed after 30 days or beyond 5 GB in total. Nothing is recorded with less than 2 GB free.

Run it with camera names, such as `ring-recorder front_door garage`, to record one clip of each right away.

## Notifications

Set `NOTIFY` to get one notification per event that updates in place:

1. A picture as soon as Live View opens.
2. The clip when it is saved. This update is silent. iPhones play it in the notification, and Android shows frames of it. Clips over 50 MB keep the picture.

A doorbell press during a motion clip alerts again. If Live View never opens, the notification says so. A tap opens Home Assistant's media browser.

Set `DESCRIBE_WITH` as well to have a Home Assistant [AI Task](https://www.home-assistant.io/integrations/ai_task/) entity describe the clip, such as "A courier leaves a box at the door." It gets up to three frames of the clip side by side in one picture. **Those frames go to whichever provider the entity uses.**

## Runtime

- Network: host
- Mounts:
  - `/clips` — clip output directory (e.g. `/Users/lucas/srv/homeassistant/media/Ring`)
  - `/run/ha-token` — Home Assistant long-lived token (read-only)
- Image: `ghcr.io/aranlucas/ring-recorder:v1.0.0`

| Variable | Default |
| --- | --- |
| `HA_URL` | `ws://127.0.0.1:8123/api/websocket` |
| `HA_TOKEN_FILE` | `/run/ha-token` |
| `CLIPS_DIR` | `/clips` |
| `CLIP_SECONDS` | `60` |
| `MAX_CLIP_SECONDS` | `180` |
| `NOTIFY` | None. For example `notify.mobile_app_phone`, or several with commas. |
| `DESCRIBE_WITH` | None. For example `ai_task.home`. |
| `HA_MEDIA` | `local/Ring`, the clips folder in Home Assistant's media browser |

## Health check

`ring-recorder --health` connects to Home Assistant at `HA_URL` with the token from `HA_TOKEN_FILE`. It exits 0 if Home Assistant accepts the token and 1 otherwise, within about 10 seconds. The image has no shell, so use it as an exec-form check, such as `["/recorder", "--health"]`.

It does not prove that the running recorder is healthy. It opens its own connection, so it cannot tell whether the listener is connected, a recording is stuck, the clips folder is writable or the disk has room.

## Build

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
docker buildx build --platform linux/arm64 -t ring-recorder .
```

`tests/e2e.rs` runs the recorder against a fake Home Assistant with a real WebRTC camera, so it needs no hardware. Every pull request runs the three checks above and builds the image. `main` and `v*` tags also publish the image.

Docker Compose configuration lives in the `aranlucas/homelab` repo (`hosts/mac-mini/homeassistant/compose.yaml`).
