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

## Latency baseline (14 November 2026)

[`scripts/latency.sh`](../scripts/latency.sh) measures Teas' own voice latency without
audio devices: a headless sender (`--tone 440 --bursts`) captures 0.5 s bursts every 2 s
and logs when each starts; a headless listener (`--listen`) logs when sound arrives after
silence. Both run on this machine against the local test server, so the gap is capture →
Opus → server → jitter buffer → mixer, measured in 20 ms frames.

| Run | Bursts | Median | Min | Max |
|---|---|---|---|---|
| 1 | 12 | 59 ms | 40 ms | 60 ms |
| 2 | 12 | 42 ms | 40 ms | 62 ms |

So about 40–60 ms before the audio devices; their input and output buffers come on top for
mouth to ear and are not measured here. This is the figure to compare with the official
client and to watch while tuning.

## Latency baseline (14 November 2026)

[`scripts/latency.sh`](../scripts/latency.sh) sends 0.5 s tone bursts every 2 s
(`teas-cli connect --tone 440 --bursts`) and times their arrival at a headless listener on
the same machine: capture, Opus, local test server, jitter buffer and mixer, without audio
devices. Two runs of 30 s: median 59 ms (40–60) and 64 ms (44–66); the measurement has
20 ms steps. Add the devices' buffers for mouth-to-ear. The official client has not been
measured the same way yet.

## Still open in phase 2

- A real voice conversation between two people (from phase 0).
- Latency and quality compared with the official client: needs the official client running
  against the same server; the Teas side of the comparison is the baseline above.
- The same pipeline on an iOS device.
