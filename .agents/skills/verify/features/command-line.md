# Command line

Recording on demand, and the check that a container uses for its health.

## Sub-features

- `ring-recorder front_door garage` records one clip of each
- An unknown camera is refused
- `--health` is about the token, not about the running recorder

## How to get to it (user POV)

Run `ring-recorder` with camera names or with `--health`.

## Driving it with the stand-in

Preconditions: Doctor passed. `"${RECORDER[@]}"` is the recorder with the stand-in's settings.

1. Record both cameras. Exit 0 and two clips of about 10 seconds, one in each folder.

```sh
mark && { "${RECORDER[@]}" garage front_door garage; echo "exit $?"; }; saved 2
```

2. A camera that does not exist. `unknown camera`, exit 1, no clip.

```sh
mark && { "${RECORDER[@]}" front_door kitchen; echo "exit $?"; echo "new clips: $(fresh | grep -c .)"; }
```

3. Health with a good token, a wrong token and nobody there. Exit 0, 1 and 1.

```sh
gate && echo wrong > "$RUN/wrong" && for bad in HA_WAS=fine HA_TOKEN_FILE="$RUN/wrong" HA_URL=ws://127.0.0.1:1/api/websocket; do "${RECORDER[@]:0:$((${#RECORDER[@]} - 1))}" "$bad" "$RUN/ring-recorder" --health; echo "exit $?"; done
```

## Gotchas

- Clips on demand get no notification and no picture.
