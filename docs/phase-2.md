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

## Soak test: a stable voice session (14 November 2026)

[`scripts/soak.sh`](../scripts/soak.sh) checks the CLI half of the phase 2 exit ("a
headless CLI holds a stable voice session on macOS") without audio devices. A headless
sender streams a continuous 440 Hz tone through the capture chain for N minutes (default
10), and a headless listener decodes and mixes it the way playback would. Both print an
`[audio] window` line every minute (`--report 60`), and the script samples their resident
memory. `--listen` now also counts **dropouts**: silence shorter than 1 s inside received
sound, which in a continuous tone means lost or late packets.

The test fails if any full minute receives less than 99 % of its 3000 frames, if dropouts
exceed 0.1 % of the frames, if the pitch drifts outside 430–450 Hz, or if either process
grows by more than 20 MB. The first minute, which includes connecting, is not judged.

First 10-minute run: **pass**.

| Minute | Sent | Received | Dropouts (frames) | Pitch | tx / rx MB |
|---|---|---|---|---|---|
| 1 | 3000 | 2744 | 2 (3) | 439 Hz | 11.6 / 11.7 |
| 2 | 3001 | 2987 | 2 (13) | 442 Hz | 11.7 / 11.7 |
| 3–6 | 3000 each | 2999–3000 | 1 (1) | 439–440 Hz | 11.3 → 7.8 |
| 7 | 3000 | 2997 | 2 (4) | 440 Hz | 7.8 / 8.0 |
| 8 | 3000 | 2995 | 1 (4) | 441 Hz | 7.8 / 8.0 |
| 9–10 | 3000 each | 2999–3001 | 0 | 440 Hz | 7.8 / 8.0 |

So 22 dropout frames in 26 978 (0.08 %), all of them single gaps of 1–13 frames. Memory
stays flat; the drop at minute 6 is macOS compressing idle pages. Over the whole run,
30 751 packets were sent and 614.5 s of audio was received.

Longer latency runs keep the median but show a tail:

| Run | Bursts | Median | 95th percentile | Min | Max |
|---|---|---|---|---|---|
| `latency.sh 600` | 298 | 42 ms | (not yet printed) | 20 ms | 301 ms |
| `latency.sh 300` | 148 | 38 ms | 155 ms | 16 ms | 221 ms |

In the 5-minute run, 13 of 148 bursts (9 %) took more than 100 ms: 116, 117, 117, 136,
137, 155, 156, 156, 176, 180, 198, 219 and 221 ms. The steps of about 20 ms point to a
jitter buffer that sometimes holds one or more extra frames before playing a new burst,
rather than to network delay. That needs investigating before the comparison with the
official client. Both runs use the debug build. `latency.sh` now prints the 95th
percentile and every burst over 100 ms.

## Still open in phase 2

- A real voice conversation between two people (from phase 0).
- Latency and quality compared with the official client: needs the official client running
  against the same server; the Teas side of the comparison is the baseline above.
- The same pipeline on an iOS device.
- The latency tail above: bursts that wait 100–220 ms in steps of one frame.
