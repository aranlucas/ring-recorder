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

## Commits and releases

Releases come from release-please, which reads Conventional Commits. PRs are squash-merged with the PR title as the commit subject, so the title must look like `feat: …` or `fix: …`, or nothing is released. `.github/workflows/pr-title.yml` checks this. Merging the release PR creates the `vX.Y.Z` tag and GitHub release, and the same workflow publishes the image as `vX.Y.Z` and `X.Y.Z`.
