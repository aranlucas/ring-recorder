# Ring Recorder

Save Ring Live View as MP4 clips with audio when Home Assistant reports motion or a doorbell press. This Rust service subscribes to Home Assistant’s WebSocket API.

![A doorbell camera looks out over a warmly lit porch as a cat crosses the mat.](docs/images/cover.jpg)

## Run

Use `ghcr.io/aranlucas/ring-recorder:v1.2.1` with host networking and two mounts: `/clips` for output and `/run/ha-token` for a Home Assistant long-lived token (read-only). The Docker Compose configuration lives in the `aranlucas/homelab` repo (`hosts/mac-mini/homeassistant/compose.yaml`).

| Variable | Default |
| --- | --- |
| `HA_URL` | `ws://127.0.0.1:8123/api/websocket` |
| `HA_TOKEN_FILE` | `/run/ha-token` |
| `CLIPS_DIR` | `/clips` |
| `CLIP_SECONDS` | `60`, recorded after the last event |
| `MAX_CLIP_SECONDS` | `180` |
| `NOTIFY` | None. For example `notify.mobile_app_phone`, or several with commas. |
| `DESCRIBE_WITH` | None. A Home Assistant [AI Task](https://www.home-assistant.io/integrations/ai_task/) entity, for example `ai_task.home`. Needs `NOTIFY`. |
| `HA_MEDIA` | `local/Ring`, the clips folder in Home Assistant's media browser |

- **The oldest clips are deleted after 30 days or beyond 5 GB in total.** Nothing is recorded with less than 2 GB free.
- **`DESCRIBE_WITH` sends up to three frames of each clip to whichever provider the entity uses.**
- `docker stop` ends and saves the clips in progress.
- Pass camera names, such as `ring-recorder front_door garage`, to record one clip of each right away.

The image has no shell, so use an exec-form health check: `["/recorder", "--health"]`. It only proves that Home Assistant accepts the token, not that the running recorder is connected or can write clips.

## Develop

The recorder connects to Home Assistant as a client. It has no HTTP listener, so
the Portless configuration keeps the recording process off the local proxy.

`pnpm install`, then `pnpm dev` runs the recorder through `varlock run`. `.env.schema` declares the variables and loads their values from the `/ring-recorder` folder (`dev` environment) of our Infisical. It needs the `infisical-personal-dev` Keychain entry. Without it, set `NO_INFISICAL=true` and supply `HA_TOKEN` yourself. Put `HA_TOKEN` (a Home Assistant long-lived token) in that folder. `pnpm env:check` validates the setup. Extra arguments go to the recorder, for example `pnpm dev --health`.

## Build

```sh
cargo test --locked
docker buildx build --platform linux/arm64 -t ring-recorder .
```

The tests need no hardware or Home Assistant.

Run `pnpm install --frozen-lockfile` and `pnpm check` for Rust formatting, Clippy, the Rust tests, and the Vitest suite. The wrapper tests use a temporary directory and a stand-in for Cargo. They check how the development launcher passes and removes its token file.
