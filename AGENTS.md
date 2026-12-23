# AGENTS.md

Rust recorder for Ring cameras. See README.md for what it does.

## Check your work

Run these three from the repo root. CI runs the same ones in the `check` job of `.github/workflows/docker.yml`.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

- Time: about 1 minute with a warm `target/`. A cold build takes several minutes.
- `cargo test` includes `tests/e2e.rs`, which runs the binary against a fake Home Assistant and a real WebRTC peer on loopback. It needs no camera, Home Assistant, token or network.
- Not covered: the Docker image build (`docker buildx build --platform linux/arm64 -t ring-recorder .`, needs Docker), the real Home Assistant and Ring, and publishing.
