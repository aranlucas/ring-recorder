# AGENTS.md

## Check your work

CI runs these three too:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

About 1 minute with a warm `target/`, several cold. No camera, Home Assistant, token or network is needed. Not covered: the Docker image build, the real Home Assistant and Ring, and publishing.

## Commits and releases

PRs are squash-merged and release-please reads the PR title, so it must look like `feat: …` or `fix: …`, or nothing is released. Merging the release PR tags the version and publishes the image.
