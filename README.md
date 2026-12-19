# ring-recorder

Rust recorder for Ring cameras. It subscribes to Ring event/doorbell entities over Home Assistant's WebSocket API, records Ring Live View H.264 to MP4 clips, and attaches them to Home Assistant events.

## Runtime

- Network: host
- Mounts:
  - `/clips` — clip output directory (e.g. `/Users/lucas/srv/homeassistant/media/Ring`)
  - `/run/ha-token` — Home Assistant long-lived token (read-only)
- Image: `ghcr.io/aranlucas/ring-recorder:v1.0.0`

## Build

```sh
docker buildx build --platform linux/arm64 \
  -t ghcr.io/aranlucas/ring-recorder:v1.0.0 --push .
```

Docker Compose configuration lives in the `aranlucas/homelab` repo (`hosts/mac-mini/homeassistant/compose.yaml`).
