---
name: verify
description: Verify ring-recorder by running the real recorder against a stand-in Home Assistant with a real WebRTC camera, then looking at the clips, pictures and notifications it makes. Use after changing recording, reconnects, the MP4 writer, notifications, clean-up of old clips, the health check or a media dependency. Skip for docs-only changes.
---

# Verify ring-recorder

`cargo test` checks numbers and deletes its clips. This keeps them, so you can see what a person would get on their phone.

**Never point it at a real Home Assistant.** That opens Live View on a real camera and can send real notifications. Nothing here can: the recorder starts with an empty environment, so an `HA_URL` or `NOTIFY` in your shell does not reach it.

Run everything from the repository root in one zsh or bash shell. You need macOS, Rust, Node, `jq`, `lsof` and network for the crates and ffmpeg.

## Launch

This builds a copy of your working tree, without ignored files and without any `.env*`, with a temporary home folder. The checkout stays untouched, and runs can go side by side. A cold build takes one to several minutes.

```sh
REPO=$PWD; OWNER=
RUN=$(mktemp -d) && RUN=$(cd "$RUN" && pwd -P) && : > "$RUN/.verify-run" &&
  OWNER=$(stat -f '%d:%i:%B:%N' "$RUN" "$RUN/.verify-run") || RUN=
EVIDENCE=${VERIFY_EVIDENCE:-$(mktemp -d)}; COPY=$RUN/app APP= HOUSE= CHECKED=
printf 'RUN=%q OWNER=%q EVIDENCE=%q\n' "$RUN" "$OWNER" "$EVIDENCE"
ISO=(env -i PATH="$PATH" HOME="$RUN/home" TMPDIR="$RUN/tmp" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}")
iso() { "${ISO[@]}" "$@" < /dev/null; }
files() { (cd "$REPO" && comm -23 <(git -c core.quotePath=false ls-files -co --exclude-standard | sort -u) <(git -c core.quotePath=false ls-files -d | sort -u) | grep -vE '(^|/)\.env'); }
sums() { files | (cd "$REPO" && tr '\n' '\0' | xargs -0 shasum 2> /dev/null); }
until_ok() { local i; for i in $(seq 300); do "$@" > /dev/null 2>&1 && return; sleep 0.2; done; echo "FAILED: waited 60 s for: $*"; return 1; }
start() {
  URL=$(cat "$RUN/url") && : > "$EVIDENCE/recorder.log" || return 1
  RECORDER=("${ISO[@]}" HA_URL="$URL" HA_TOKEN_FILE="$RUN/token" CLIPS_DIR="$EVIDENCE/clips" CLIP_SECONDS=10 MAX_CLIP_SECONDS=20 NOTIFY=notify.phone DESCRIBE_WITH=ai_task.stand_in "$RUN/ring-recorder")
  "${RECORDER[@]}" >> "$EVIDENCE/recorder.log" 2>&1 < /dev/null & APP=$!
  until_ok grep '^Listening for' "$EVIDENCE/recorder.log"
}
launch() {
  [ -n "$RUN" ] && cd "$RUN" && mkdir -p "$RUN/home" "$RUN/tmp" "$COPY" "$EVIDENCE/clips" && ln -s "$EVIDENCE/clips" "$RUN/clips" || return 1
  SUMS=$(sums); files | tar -C "$REPO" -cf "$RUN/copy.tar" -T - && tar -xf "$RUN/copy.tar" -C "$COPY" || return 1
  (cd "$COPY" && iso cargo test --locked --no-run --test e2e --message-format json --manifest-path "$COPY/Cargo.toml" > "$RUN/build.json" &&
    cp target/debug/ring-recorder "$RUN/" && cp "$(jq -r 'select(.target.name? == "e2e") | .executable' "$RUN/build.json")" "$RUN/stand-in" &&
    iso npm install --silent --prefix "$RUN/tools" @ffmpeg-installer/ffmpeg@1.1.0) > "$EVIDENCE/build.log" 2>&1 || return 1
  BUILT=$(shasum "$RUN/ring-recorder" "$RUN/stand-in") && FFMPEG=$(ls "$RUN"/tools/node_modules/@ffmpeg-installer/*/ffmpeg) || return 1
  "${ISO[@]}" STAND_IN="$RUN" "$RUN/stand-in" --ignored --exact stand_in --nocapture > "$EVIDENCE/house.log" 2>&1 < /dev/null & HOUSE=$!
  until_ok test -s "$RUN/url" && start
}
launch; echo "launch $?"; cd "$REPO"
```

`launch 0` means that the recorder listens. If not, read the logs in `$EVIDENCE`, clean up and stop.

## Doctor

```sh
checks() {
  iso "$FFMPEG" -version > /dev/null && jq --version > /dev/null && echo "tools work" &&
    [ -n "$SUMS" ] && [ "$SUMS" = "$(sums)" ] && [ -n "$BUILT" ] && [ "$BUILT" = "$(shasum "$RUN/ring-recorder" "$RUN/stand-in")" ] && echo "build is current" &&
    [ "$(lsof -a -p "$HOUSE" -nP -iTCP -sTCP:LISTEN -Fn | grep '^n')" = "n$(echo "$URL" | cut -d/ -f3)" ] && echo "stand-in is ours, on loopback only: $URL" &&
    [ "$(ps -ww -o command= -p "$APP")" = "$RUN/ring-recorder" ] && lsof -a -p "$APP" -nP -iTCP -sTCP:ESTABLISHED -Fn | grep -q -- "->$(echo "$URL" | cut -d/ -f3)$" && echo "recorder is ours and connected" &&
    "${RECORDER[@]}" --health && ! grep '^cleanup:' "$EVIDENCE/recorder.log" && echo "clips folder is usable"
}
doctor() { CHECKED=; checks > "$EVIDENCE/doctor.txt" 2>&1 && CHECKED=1; cat "$EVIDENCE/doctor.txt"; [ -n "$CHECKED" ] || { echo "STOP: Doctor failed"; return 1; }; }
doctor
```

Expect six lines, with `Home Assistant accepted the token` as the fifth. The checks stop at the first that fails, and every helper below refuses to run until all have passed.

## Helpers

```sh
gate() { [ -n "$CHECKED" ] || { echo "STOP: Doctor has not passed" >&2; return 1; }; kill -0 "$HOUSE" && kill -0 "$APP"; }
clips() { find "$EVIDENCE/clips" -type f | sort; }
fresh() { find "$EVIDENCE/clips" -name '*.mp4' -newer "$RUN/mark" | sort; }
mark() { gate && touch "$RUN/mark" && SEEN=$(wc -l < "$EVIDENCE/house.log"); }
obeyed() { [ "$(grep -c '"did"' "$EVIDENCE/house.log")" = "$(grep -c . "$RUN/commands")" ]; }
house() { gate && echo "$1" >> "$RUN/commands" && until_ok obeyed; }
idle() {
  local i was quiet=0; gate || return 1
  for i in $(seq 30); do
    was=$(grep -c . "$EVIDENCE/house.log"); sleep 3
    if find_part || [ "$was" != "$(grep -c . "$EVIDENCE/house.log")" ]; then quiet=0; continue; fi
    quiet=$((quiet + 1)); [ $quiet = 5 ] || described || continue; return 0
  done; echo "FAILED: the recorder did not become quiet"; return 1
}
described() { [ "$(grep -c '"domain":"ai_task"' "$EVIDENCE/house.log")" = "$(grep -c 'A courier leaves' "$EVIDENCE/house.log")" ]; }
ring() { idle && mark && house "event.$1"; }
recording() { gate && until_ok find_part; }
find_part() { [ -n "$(find "$EVIDENCE/clips" -name '*.part' -size +0)" ]; }
settled() { [ "$(fresh | grep -c .)" -ge "$1" ] && [ -z "$(find "$EVIDENCE/clips" -name '*.part' -newer "$RUN/mark")" ]; }
saved() { gate && until_ok settled "$1" && fresh | while read -r clip; do play "$clip"; done; }
play() { echo "$1"; iso "$FFMPEG" -hide_banner -nostdin -i "$1" -f null - 2>&1 | grep -E 'Duration|Stream.*(Video|Audio): (h264|opus)|Lsize=|rror|nvalid|orrupt' | tr '\r' '\n' | cut -c1-120; }
frame() { gate && iso "$FFMPEG" -v error -nostdin -y -ss "$2" -i "$1" -frames:v 1 "$EVIDENCE/$3.png" && echo "$EVIDENCE/$3.png"; }
after() { tail -n +$((SEEN + 1)) "$EVIDENCE/house.log" | grep -F -- "$1"; }
news() { gate && { [ -z "$1" ] || until_ok after "$1"; } && tail -n +$((SEEN + 1)) "$EVIDENCE/house.log" | grep '^{' | jq -c 'select(.type) | if .domain == "ai_task" then {asked: .service_data.entity_id, picture} else .service_data | {title, message, shows: (.data.video // .data.image), quiet: (.data.alert_once // false)} end'; }
```

`ring` waits until the recorder is quiet, so that nothing of an earlier event gets mixed in, and then makes a camera event happen: `front_door_motion`, `front_door_ding` or `garage_motion`. `house` changes the stand-in: `hangup`, `offline`, `online`, `busy` or `ready`. `saved 1` waits for one clip since that event and plays all new ones to the end. `fresh` lists them. `news TEXT` waits for a message with that text, then prints all that the phone and the AI Task got since the last `ring`. Clips here end 10 seconds after the last event and after 20 in total, not 60 and 180. Any `FAILED:` line is a finding.

## Drive

[features/README.md](features/README.md) lists each feature. Run the files your change touches, or all of them for a change to shared code or a dependency.

## Evidence

Clips, pictures and logs go in `$EVIDENCE`, outside the repository. Open every picture. Pair each action with the clip or `news` line it caused.

## Clean up

Run this after every Launch, also a failed one. In a new shell, first paste the `RUN=` line that Launch printed.

```sh
owned() {
  [ -n "$RUN" ] && [ -n "$OWNER" ] && [ -f "$RUN/.verify-run" ] && [ ! -L "$RUN/.verify-run" ] && [ ! -s "$RUN/.verify-run" ] &&
    [ "$OWNER" = "$(stat -f '%d:%i:%B:%N' "$RUN" "$RUN/.verify-run")" ]
}
ours() (
  set -o pipefail
  uid=$(id -u) && procs=$(ps -ww -U "$uid" -o pid=,comm=) && dirs=$(lsof -a -u "$uid" -d cwd -Fpn) || exit 1
  printf '%s\n' "$procs" '---' "$dirs" | ROOT="$RUN/" awk -v me=$$ '
    BEGIN { root = ENVIRON["ROOT"] }
    /^---$/ { cwd = 1; next }
    !cwd { p = $1; sub(/^ *[0-9]+ +/, ""); if (p == me) shell = 1; if (index($0, root) == 1) found[p] = 1; next }
    /^p/ { p = substr($0, 2) }
    /^n/ { if (p == me) here = 1; if (index(substr($0, 2) "/", root) == 1) found[p] = 1 }
    END { if (!shell || !here || (me in found)) exit 1; for (p in found) print p }'
)
clean_up() {
  local pids i
  if [ "$PWD" = "$RUN" ]; then owned && cd "${REPO:?}" || return 1; fi
  for i in {0..21}; do
    owned && pids=$(ours) && owned || return 1
    if [ -z "$pids" ]; then rm -rf "${RUN:?}" && echo "all processes stopped"; return; fi
    if [ "$i" = 0 ]; then echo "$pids" | xargs kill; elif [ "$i" = 20 ]; then echo "$pids" | xargs kill -9; fi
    sleep 0.5
  done
  return 1
}
CHECKED=
clean_up && ls "$EVIDENCE" && echo "evidence: $EVIDENCE" && git --no-optional-locks status --short || { echo "STOP: check run ownership, processes and evidence"; false; }
```

Launch runs inside its folder so cleanup can find a shell suspended by Ctrl-Z. If cleanup stops, check the printed Launch values and that both `ps` and `lsof` work, then retry. Suspended jobs may take 10 seconds to stop. Keep `$EVIDENCE`. The checkout must show only your own changes.

## Report

Give each step you ran, the `play` or `news` line that proves it, the pictures you looked at and the evidence path. Say that a real Ring camera, a real Home Assistant, a phone and the Docker image were not covered.
