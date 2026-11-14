# Phase 0: setup and prototypes

Status as of 14 November 2026. Plan reference: [native-ui-plan.md](../native-ui-plan.md),
section 8.

## Done

| Plan item | State |
|---|---|
| Workspace, licence files, `cargo deny` | Done. Apache-2.0, `NOTICE`, DCO in `CONTRIBUTING.md`, allow-list in `deny.toml` (`cargo deny check` passes) |
| CI | `.github/workflows/ci.yml`: macOS fmt/clippy/test/build, `cargo deny`, iOS device + simulator builds, compile-only Windows, Linux and Android (headless crates). First run on GitHub: macOS and `cargo deny` pass; iOS, Linux, Windows and Android failed on an unused import (iOS), a macOS-only tray call (Linux, Windows) and an empty NDK path (Android). Fixed in `f9bdc84`; since then all seven jobs pass ([run on `5068407`](https://github.com/4ch3los/teas/actions/runs/43615831659), 14 November) |
| Toolchain pins | `rust-toolchain.toml` (1.100.0), `tsclientlib` pinned to git rev `ee3bc6f` (since 14 November the fork 4ch3los/tsclientlib at `cd44dda`, see `docs/phase-1.md`) |
| Protocol prototype | `teas-cli connect`: connects, joins a channel, sends a message, plays received audio and sends the microphone, stdin chat with `/join`, `/pm`, `/poke`, `/mute`, `/away`. Built on `teas-client`, not on `tsclientlib` directly |
| UI prototype | `teas` binary: 10 000 messages, 500-row channel tree, desktop three-pane and mobile single-pane layouts |
| Opus, SQLite, cpal build for macOS and iOS | Yes: `aarch64-apple-ios` and `aarch64-apple-ios-sim` link the whole app |

Tests: 49 unit tests across `teas-store` (migrations, bookmarks, FTS search, settings),
`teas-audio` (VAD, push-to-talk, framing, Opus round trip, denoise), `teas-client` (tree order,
spacers, chat routing, unread counts, voice session, reconnect state machine against a
closed port) and `teas-ui` (BBCode, highlighting, chat model).

## What the UI prototype showed (plan, section 3)

1. **Rich chat text: works.** Slint 1.18 has a stable `StyledText` element (CommonMark subset
   plus `<u>` and `<font color>`). TeamSpeak BBCode is converted to it in
   `teas-ui/src/bbcode.rs`: bold, italic, underline, strike, colours, links, bare URLs, lists.
   Code blocks are highlighted with `syntect` and rendered as `StyledText` in a monospace
   font. Colour emoji render. Inline images render (fed by an image resolver, so the privacy
   switch can turn remote images into links). Headings, tables and quotes are not supported
   by `StyledText`; TeamSpeak BBCode rarely uses them.
2. **Long list with rows of varying height: works, with one constraint.** A repeater nested
   inside a `ListView` row does not receive the row width, so wrapped text is measured as one
   line and rows overlap. Rows are therefore flat: each segment of a message (text, code
   block, image) is its own list row (`chat_model.rs`). With that, 10 000 messages scroll
   smoothly, rendering is lazy (only visible rows are converted and highlighted), older pages
   load on scroll-up, and the view follows new messages when it is at the bottom. Worth
   reporting upstream to Slint.
3. **Drag and drop: available.** `DragArea`/`DropArea` are stable in 1.18. Users can be
   dragged onto channels; files dropped on the chat arrive as paths. Not yet tried by hand
   with a real mouse drag (only built and wired); do this as part of the Mac review below.
4. **Tray: works next to Slint's event loop.** `tray-icon` is installed from a Slint timer
   after start-up and its menu (show, mute, away, quit) is polled every 150 ms.

Screenshots were taken with the built-in snapshot aid:
`TEAS_SNAPSHOT=out.bmp cargo run -p teas-ui --bin teas -- --demo` (add `--compact` for the
mobile layout; since phase 3 the demo data needs `--demo`).

## Audio round trip against a real server (done 14 November 2026)

Official TeamSpeak 3 server in Docker (`scripts/test-server.sh`; the licence was accepted by
the project owner). `scripts/e2e-audio.sh` runs two headless `teas-cli` clients in the
default channel:

- chat: the message arrives at the other client, and the sender sees its own echo;
- voice: the speaker sends a 440 Hz tone through the real capture chain (`CaptureProcessor`,
  Opus) and `teas-client`'s voice routing; the listener decodes it through
  `tsclientlib`'s jitter buffer and the `Mixer`, without speakers. Result: 401 packets sent,
  8.0 s received, −13.5 dBFS (the tone's exact level), pitch measured at 440 Hz; talking
  start/stop notifications on both sides.

Not covered yet: a test with real microphone and speakers between two people (run
`teas-cli connect 127.0.0.1 --nickname NAME` in two terminals, or the UI with `--audio`), and
latency compared with the official client (phase 2). Connecting to `localhost` takes about
5 s because it tries IPv6 `::1` first while the container listens on IPv4; use `127.0.0.1`.

## iOS simulator (done 14 November 2026)

`scripts/ios-sim-app.sh --run` on an iPhone 17 Pro simulator (iOS 26.5):

- The demo starts in the phone layout, with 44 pt rows and the hold-to-talk button. Tree,
  chat with wrapped text, inline images, colour emoji and links render as on the Mac.
- Content now respects `safe-area-insets` (Dynamic Island, home indicator) and moves up for
  the on-screen keyboard (`virtual-keyboard-size`).
- Touch navigation between tree, chat and details works; typing and sending (button or
  Return) work.
- Live: `xcrun simctl launch booted org.example.teas --connect 127.0.0.1 --nickname iPhone`
  connects to the local test server through `teas-client`. Chat works in both directions with
  a `teas-cli` client on the Mac.
- Not tested on iOS yet: audio (no audio session or microphone permission until phase 7).

## Still open before the phase 0 exit

- **Run on a real iOS device.** Needs signing and a bundle id (open decision 12.1). The
  simulator works, see below.
- **"Feels at home on the Mac" review.** A person has to judge this. Things to look at: the
  Cupertino widget style, scrolling feel, text rendering, keyboard focus, VoiceOver.

## Known issues and follow-ups

| Issue | Note |
|---|---|
| RUSTSEC-2026-0387 (`crypto-bigint` 0.5 timing) | Comes from `tsclientlib` → `p256` 0.13. Needs `p256` 0.14 upstream. Ignored in `deny.toml` with this reason; raise with tsclientlib |
| macOS host builds use Homebrew's `libopus` (static) | Building bundled Opus with CMake fails on this machine's Command Line Tools (SDK 27.2 vs linker). iOS and Android always build Opus from source |
| Secrets on iOS/Android | The `keyring` v1 front end covers desktop only; mobile keychain stores come with phases 7 and 9. Until then the store falls back to memory and logs a warning |
| Live mode history paging | Done in phase 1: the live UI keeps history in the database and pages it (see `docs/phase-1.md`) |
| Icons | Status glyphs are emoji placeholders; real icon set in phase 3 |
| Start at newest message | The chat follows the bottom by re-snapping on a 16 ms timer until the variable-height list stops growing. Verified with a trace; when the app is launched in the background (as by the snapshot aid) macOS starves its timers and the first screen can still show older messages. Check in the foreground during the Mac review; if it shows up there too, move the initial scroll into Rust after the first frame |
| Snapshot aid | `take_snapshot` sometimes fails with the FemtoVG renderer ("not supported by this FemtoVG backend"); rerun, or set `SLINT_BACKEND=winit-skia` |

![Desktop layout](img/prototype-desktop.png)

![Mobile layout](img/prototype-compact.png)
