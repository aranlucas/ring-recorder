# Notifications

One notification per incident updates in place: first a picture, then the clip, then a sentence about what happened.

## Sub-features

- Picture, clip and description in that order
- A doorbell press makes a sound again, the rest updates quietly
- A message when Live View does not open

## How to get to it (user POV)

Set `NOTIFY` to a phone, and `DESCRIBE_WITH` to an AI Task for the description. Then something happens at the door.

## Driving it with the stand-in

Preconditions: Doctor passed. The stand-in is the phone and the AI Task. It answers `A courier leaves a box.` and opens each picture that it is sent.

1. Motion, then a doorbell press. Expect `Motion` with a `.jpg`, `Doorbell` with a `.jpg`, `Doorbell` with an `.mp4`, one `asked` line with a picture 960 wide, and `Doorbell: A courier leaves a box.` Only the first two have `"quiet":false`.

```sh
ring front_door_motion && recording && house event.front_door_ding; saved 1; news 'Doorbell: A courier'
```

2. Open the picture that the phone got first.

```sh
picture=$(news | jq -r '.shows | strings | select(endswith(".jpg"))' | head -1); [ -n "$picture" ] && cp "$EVIDENCE/clips/${picture#/media/local/Ring/}" "$EVIDENCE/phone-picture.jpg" && echo "$EVIDENCE/phone-picture.jpg"
```

3. The camera refuses Live View three times. One message says `Doorbell, but Live View did not open`, with nothing to show, and no clip appears.

```sh
house busy && ring front_door_ding; news 'did not open'; echo "new clips: $(fresh | grep -c .)"; house ready
```

## Gotchas

- The AI Task line sits between the messages in the order the stand-in saw them.
- A real phone was not involved: sounds and how the app draws the picture are not covered.
