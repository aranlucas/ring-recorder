# ring-recorder

Rust recorder for Ring cameras. It watches Ring motion and doorbell events over Home Assistant's WebSocket API and records Ring Live View to MP4 clips with sound.

## Recording

- A clip runs until 60 seconds after the last event, up to 3 minutes. A doorbell press late in a motion clip extends it, and one at the 3-minute limit gets its own clip.
- When Home Assistant or Ring drops the stream, the recorder saves what it has and reopens Live View for the time that is left, at most twice.
- An event that happens while Home Assistant is unreachable is recorded if the connection is back within 30 seconds.
- `docker stop` ends and saves the clips in progress.
- Clips go to `<camera>/<local time>.mp4`. The oldest are removed after 30 days or beyond 5 GB in total. Nothing is recorded with less than 2 GB free.

Run it with camera names, such as `ring-recorder front_door garage`, to record one clip of each right away.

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

## Build

```sh
cargo test
docker buildx build --platform linux/arm64 -t ring-recorder .
```

`tests/e2e.rs` runs the recorder against a fake Home Assistant with a real WebRTC camera, so it needs no hardware. Every pull request runs it and builds the image. `main` and `v*` tags also publish the image.

Docker Compose configuration lives in the `aranlucas/homelab` repo (`hosts/mac-mini/homeassistant/compose.yaml`).
