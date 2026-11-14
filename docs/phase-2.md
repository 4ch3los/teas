# Phase 2: audio

Status as of 14 November 2026. Plan reference: [native-ui-plan.md](../native-ui-plan.md),
section 8. Phase 2 may overlap with phase 1; most of `teas-audio` was built during phase 0
(Opus, voice activation, push-to-talk, noise suppression, per-user volume). This file
records what phase 2 adds.

## Whisper (done 14 November 2026)

`teas-audio` could already produce whisper packets; nothing above it used them. Now
`Action::SetWhisper(Some(WhisperTarget { clients, channels }))` sends the voice
connection's audio to those clients and channels only, and `SetWhisper(None)` talks to the
channel again (`VoiceIo::set_whisper`). CLI: `/whisper 12 15 #3` (clients 12 and 15,
channel 3), `/whisper off`.

[`scripts/e2e-whisper.sh`](../scripts/e2e-whisper.sh) checks it against the local test
server with a generated tone instead of a microphone. Ben listens in Talk; Ann sends 440 Hz
in the default channel and whispers to Ben; Cid listens in Ann's channel. Result of the
first run: Ben received 10.2 s at 441 Hz, Cid received nothing while Ann whispered and 9 s
after `/whisper off`.

Not done: whisper in the UI (phase 4, "whisper UI"), whisper lists bound to a hotkey, and
the newer group whisper (to all channel commanders and similar), which uses a different
packet type.

## Still open in phase 2

- A real voice conversation between two people (from phase 0).
- Latency and quality compared with the official client.
- The same pipeline on an iOS device.
