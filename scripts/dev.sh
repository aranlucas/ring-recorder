#!/bin/sh
# Runs the recorder under `varlock run`. The recorder reads the Home Assistant
# token from a file, so write HA_TOKEN to a private temp file first.
set -eu
: "${HA_TOKEN:?HA_TOKEN is not set; add it to /ring-recorder in Infisical}"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
(umask 077; printf %s "$HA_TOKEN" > "$dir/ha-token")
HA_TOKEN_FILE="$dir/ha-token" CLIPS_DIR="${CLIPS_DIR:-$PWD/target/clips}" cargo run --locked -- "$@"
