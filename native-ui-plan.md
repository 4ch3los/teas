# Teas: project plan

Status: phase 1 done for the CLI, phase 2 under way, phase 3 built with its exit open, phase 4 started; updated 15 November 2026. Written as a proposal in November 2026; the specification in sections 1–12 still applies. "Current state" below records progress and findings; details are in `docs/phase-0.md`, `docs/phase-1.md`, `docs/phase-2.md` and `docs/phase-4.md`.

## Current state (14 November 2026)

**Summary:** the headless client is complete for "Connecting" and "Text chat" (phase 1), tested on sessions recorded from a real server. Phase 2 has whisper and a latency baseline. The owner decided on 14 November 2026 to keep Slint, so the SwiftUI fallback (section 3) is off the table. Phase 3 is built: design mockups, the restyled main window, start screen and connect flow, server and chat tabs, first-run setup, settings, voice on by default, global shortcuts, notifications and the menu bar extra. Voice from the app was checked end to end against the test server on the Mac with real devices and in the iOS simulator. Teas runs on a real iPhone (iOS 27). Its microphone reaches the test server (it is silent only while the phone is under remote control). What is left of the phase 3 exit needs a person: daily use on a Mac.

### Phase 0: setup and prototypes

| Item | State |
|---|---|
| Workspace, licence files, `cargo deny` | Done: five crates (`teas-client`, `teas-audio`, `teas-store`, `teas-ui`, `teas-cli`), Apache-2.0, `NOTICE`, DCO in `CONTRIBUTING.md`. `cargo deny check` passes |
| CI | Green: all seven jobs pass on `5068407` (macOS, `cargo deny`, iOS device and simulator, compile-only Windows, Linux and Android). The first run had failed on three small errors, fixed in `f9bdc84` |
| Local TeamSpeak test server | Done: official server in Docker (`scripts/test-server.sh`), licence accepted by the project owner |
| Protocol prototype | Done: `teas-cli` connects, joins, chats and handles voice through `teas-client` |
| Audio round trip | Done with a test tone (`scripts/e2e-audio.sh`: 8 s at 440 Hz, exact level). **Open:** real microphone and speakers between two people |
| UI prototype | Done: 10 000 messages, 500-row tree, desktop three-pane and phone layouts |
| Runs on Mac and iOS | Mac: yes. iOS simulator: yes, live against the test server, history kept across restarts. Real iPhone (iOS 27): runs, connects and sends voice |
| Opus, SQLite, `cpal` build for both | Yes (device and simulator targets link) |
| "Feels at home on the Mac" | Decided by the owner on 14 November 2026: keep Slint. A hands-on pass for scrolling, focus, VoiceOver and drag and drop moves to phase 5 (usability) |

**What the prototypes showed (section 3):**

1. Rich chat text works. Slint 1.18 has a stable `StyledText` element (Markdown subset with links, colours, inline code). BBCode is converted to it; code blocks are highlighted with `syntect`; colour emoji and inline images render.
2. Long lists with rows of varying height work, with one constraint: a repeater nested inside a `ListView` row does not get the row width, so wrapped text overlaps. Each segment of a message (text, code block, image) is therefore its own row.
3. Drag and drop is built into Slint 1.18 (`DragArea`, `DropArea`, files from the OS). Wired up, not yet tried with a real mouse.
4. The tray icon (`tray-icon`) runs next to Slint's event loop.
5. On iOS, Slint exposes `safe-area-insets` and `virtual-keyboard-size`; the phone layout uses both.

Nothing pointed to the SwiftUI fallback, and the owner chose to keep Slint.

### Phase 1: client foundation — done for the CLI

| Section 5 area | State |
|---|---|
| Connecting | Bookmarks with saved server passwords, quick connect, recent servers, several servers at once (tabs), identities (create, import incl. the official client's format, export, rename, delete, raise level), automatic reconnect with visible state. All in `teas-client`, used by `teas-cli` |
| Text chat | Server, channel and private chats with unread counts, BBCode passed through, history in SQLite with full-text search, pokes. The UI keeps history and pages older messages |
| Secrets | OS keychain, per data directory; where there is none, an encrypted file with a machine key (owner's choice) |
| Tests on recorded sessions | `teas-cli connect --record` and `Client::replay`; five recordings from the test server (chat, kick, ban, server shutdown, admin changes), 11 replay tests. `scripts/record-sessions.sh` re-records them |

Not in phase 1, by plan: link previews (phase 4) and every UI screen for these features (phase 3).

**Bugs the recordings and live tests found, all fixed:** a server shutdown or restart ended the connection instead of reconnecting; after an outage longer than the protocol timeout, the server's refusal of the old client's "clone" ended in Failed instead of retrying; levels raised by a server while connecting were thrown away; a test data directory could overwrite the real identity in the keychain.

### Phase 2: audio — under way

- Whisper to clients and channels in the client and CLI; `scripts/e2e-whisper.sh` checks it end to end (target hears it, the channel does not).
- Latency baseline without audio devices (`scripts/latency.sh`): about 40–60 ms from capture to decoded playback on the local server. Longer runs keep that median but show a tail: about 9 % of bursts take 100–220 ms, in 20 ms steps, which suggests the jitter buffer (to investigate).
- Soak test (`scripts/soak.sh`): a 10-minute tone session through the headless CLI, with 0.08 % dropout frames, pitch steady and memory flat. This covers the CLI half of the exit without devices.
- iOS audio session (`IosSession` in `teas-audio`): play and record, voice-chat mode, speaker by default, Bluetooth headsets, 48 kHz preferred. Before it, opening the microphone failed on iOS. It is the one place the workspace allows `unsafe` (objc2's AVAudioSession bindings), scoped to iOS.
- **Open:** a real voice call between two people, latency and quality compared with the official client, a real iOS device.

### Phase 3: core UI — built, exit open

| Item | State |
|---|---|
| Design | Mockups of every phase 3 screen (desktop dark and light, start, first run, settings, dialogs, menu bar extra, iPhone) on a design canvas. TeamSpeak's layout, modernised |
| Main window | Done in Slint: theme tokens for light and dark, line icons (after Lucide, ISC), toolbar, tree and details above the chat, avatars with a talking ring, status bar. Away, disconnect and per-user volume wired |
| Start screen and connect flow | Done: `teas` opens on quick connect, bookmark cards and recent servers (`--demo` for generated data). Bookmark editor (add, edit, delete, saved password), one default identity for quick connect, raised levels saved. Connecting, reconnecting and failed each show a banner with the next action; disconnect returns to the start screen. Checked live against the test server |
| Channel password prompt | Done: locked channels ask first; a refusal from the server reopens the prompt with the reason. Checked live |
| Server and chat tabs | Done: several servers at once as tabs, each keeping its own tree, chats and status in the background (⌘T opens the start screen, ⌘W closes the tab). Chat tabs per server: server, channel and private chats with unread counts on chat and server tabs; private chats open from the details panel or by double-clicking a user, close with ×, reopen on a new message. Each chat loads its own stored history |
| Voice | On by default (`--no-audio` turns it off). The engine sits behind a switch, so changing a device reopens only the devices; mute, volumes and whisper carry over. Settings apply live |
| First-run setup | Nickname, microphone with a live level meter and threshold, how to talk (voice activation, push to talk, always on). Shown until finished; the system asks for microphone access when the devices open |
| Settings | Sheet with General (nickname, theme, history), Audio (devices, how to talk, threshold, noise suppression, microphone and voice volume), Hotkeys and Notifications; saved on every change. ⌘, and toolbar, start screen and menu bar entries |
| Hotkeys | Global push to talk, mute microphone and mute speakers (`global-hotkey`, desktop only), recorded by pressing the keys; in-app ⌘⇧M, ⌘⇧D, ⌘⇧A, ⌘T, ⌘W, ⌘, |
| Notifications | System notifications (`notify-rust`, desktop) for pokes, private messages and mentions of the nickname, each switchable; not for the chat on screen |
| Menu bar extra | Status line, mute microphone, mute speakers, away, open, settings, quit (disconnects every tab) |
| Phones | All of the above in the compact layout, without tray and hotkeys; first-run setup and settings checked in the iOS simulator |
| Voice, checked | 14 November 2026, against the test server with two CLI clients (one sending a 440 Hz tone, one listening). **Mac, real devices:** the app played the tone (talking ring on the sender) and its microphone reached the listener. **iOS simulator:** the same in both directions, after the iOS audio session above. Devices open on a background thread: on iOS the microphone prompt needs the main thread, and blocking it had frozen the app |
| Fixed after the check | Our own row shows the talking ring (the server does not report it, the client does); on phones fields are no longer focused from code, since iOS only opens the keyboard for a tap; the phone status bar shortens its text so the buttons stay on screen |
| Real iPhone | 15 November 2026, iPhone 16 Pro on iOS 27.2, through `scripts/ios-device-app.sh --run` (Personal Team; installs last 7 days). iOS 27 stops apps without the scene lifecycle at launch, so the bundle's `UIApplicationSceneManifest` names Slint's `SlintWindowSceneDelegate`; with UIKit's default scene instead, each frame only showed after the next touch. The app runs and connects to the test server (playback on the phone not confirmed yet). Teas now asks for microphone access before opening the input and says so in settings and setup when it is off. While the iPhone was under remote control its microphone delivered exact silence (every sample 0.0) with access granted, also to a minimal native AVAudioEngine app; with remote control off the microphone works: the listening CLI client heard the iPhone's voice above -60 dBFS between the tone sender's bursts. Playback on the phone is not confirmed yet |
| Open for the exit | Daily use by a person on a Mac. Needs people |
| Moved to phase 4 | Context menus, command palette, poke dialog, whisper UI, with the rest of section 5 |

### Phase 4: feature completion — started

Started 15 November 2026; inventory and details in `docs/phase-4.md`.

| Item | State |
|---|---|
| Moderation | Kick (channel or server) and ban (with duration) in `teas-client` and the CLI; `scripts/e2e-moderation.sh` passes against the test server (poke, both kicks, ban) |
| Context menus | Right-click on users (message, poke, whisper, mute for me, kick, ban) and channels (join, whisper, expand); the same as buttons in the details panel for phones |
| Poke, kick and ban dialog | One sheet with message or reason, kick target, ban duration |
| Whisper UI | Whisper list of users and channels, ear markers in the tree, "Whispering to …" in the status bar to stop it |
| Details sidebar | Server card with banner, user and channel facts, groups, descriptions, avatar pictures |
| Channel administration | Create, edit and delete channels from the tree menu, the tree header and the details panel; own description and avatar; `scripts/e2e-admin.sh` passes |
| Identities and account | Identity manager in settings, import from the official client, myTeamSpeak sign-in and sync |
| Files | Channel file browser (folders, upload, download, rename, delete), transfer list with pause, resume and cancel, drop to upload; `scripts/e2e-files.sh` passes |
| Icons and avatars | Channel, group and client icons (server icons downloaded through a queue, default group ids drawn by Teas), avatar pictures in the tree |
| Link previews and privacy | Preview cards and pictures from links (opt-in, local addresses refused), a Privacy page with the history switch and deleting the history |
| Command palette | ⌘K: actions, settings pages, channels, users, chats, tabs and bookmarks, narrowed as you type |
| Sounds and speech | Sound packs (Teas's own chimes and spoken lines, TeamSpeak 3 packs, freedesktop.org sound themes), per-event switches, system speech |
| Groups and permissions | Others' descriptions, a user's server and channel groups, a group manager (create, copy, rename, delete, members) and a permission editor for groups, channels and users; `scripts/e2e-permissions.sh` passes |
| Open | Default channel picker |

### Next steps

1. Use the app daily with voice on a Mac (phase 3 exit) and a real voice conversation between two people on the test server.
2. Confirm that the iPhone plays others' voices (its microphone already reaches the server).
3. The official client against the same server, for the latency and quality comparison.

**Known issues:**

- Advisory RUSTSEC-2026-0387 in `crypto-bigint` 0.5, which comes in through `tsclientlib` (`p256` 0.13) and needs an upstream update; documented exception in `deny.toml`.
- `tsclientlib` comes from a fork, [4ch3los/tsclientlib](https://github.com/4ch3los/tsclientlib) at `cd44dda`: upstream `ee3bc6f` plus one commit so kick and ban messages reach the user (`docs/upstream/tsclientlib-reason-message.patch`). No upstream pull request yet; switch back once upstream has the change.
- Icons are placeholders (the app's own line icons are drawn after Lucide; there is no app icon yet).

## 1. Goal

Teas is a new open-source voice and text chat client for TeamSpeak 3 servers, written in Rust with a native UI, that

- runs from one UI codebase on macOS, iOS, Windows, Android and Linux,
- is built for macOS first and iOS second, with the other three following in that order (section 6),
- is easy to use with keyboard, mouse, touch and screen readers (section 7),
- leaves room for a CarPlay front end,
- is free of copyleft code, so it can be distributed through any channel.

Out of scope: hosting or administering servers beyond what a client does, a browser version, and a plugin system in the first release.

## 2. Starting point and licence rules

The project starts from an empty repository. The only TeamSpeak-specific dependency is `tsclientlib`.

| Component | Licence | Use |
|---|---|---|
| `tsclientlib` and its sub-crates (`tsproto`, `ts-bookkeeping`, ...) | MIT OR Apache-2.0 | Protocol, connection, server state ("book"), audio packet handling |
| `tsdeclarations` (pulled in by `tsclientlib`) | Apache-2.0 | Protocol message and permission definitions |
| Slint | Royalty-free licence (also GPLv3 or commercial) | UI toolkit |

Rules:

1. **No code from Qint or any other AGPL/GPL client.** Not copied, not translated, not paraphrased file by file. This plan and the feature list in section 5 are the specification. Developers who know Qint's source should work from this document and from observed behaviour, not from its code.
2. **Every dependency is checked by `cargo deny`** in CI with an allow-list of permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0, Unicode). Slint is the one explicit exception and is used under its royalty-free licence (`LicenseRef-Slint-Royalty-free-2.0`, checked for Slint 1.18; attribution is shown in the About sheet).
3. **Project licence: Apache-2.0.** The repository carries `LICENSE` and a `NOTICE` file, and every crate sets `license = "Apache-2.0"`. `tsclientlib` is used under its Apache-2.0 option.
4. **Open source with outside contributions.** Contributors sign off each commit (Developer Certificate of Origin) and the contributing guide states rule 1 explicitly. Pull requests that port code from copyleft clients are declined.
5. **Do not reimplement the protocol.** There is no official specification, only the reverse-engineered notes that `tsclientlib` is built from, and the library's licence already allows everything this project needs.

## 3. Framework: Slint

### Why Slint

- **One codebase for all five platforms.** Desktop, Android and iOS are supported targets, which no other Rust toolkit offers at the same maturity.
- **Touch, on-screen keyboard, IME and accessibility are handled by the toolkit.**
- **Declarative `.slint` markup with live preview** keeps views separate from logic.

### What the prototype must prove

1. **Rich chat text:** formatted text, code blocks, links, emoji and inline images in one message.
2. **A long list with rows of varying height** (chat history), including scroll-to-bottom and loading older messages on demand.
3. **Drag and drop** inside the channel tree and of files from the OS.
4. **System tray** through the `tray-icon` crate running next to Slint's event loop, since the toolkit has none.

### Fallback

If points 1 or 2 fail, or the result does not feel right on the Mac, re-evaluate before writing more UI. With macOS and iOS as the priority, the strongest alternative is a SwiftUI front end over the Rust core through `teas-ffi`, with the other platforms served by a Rust toolkit later. iced would serve desktop well but has no official mobile support. Because the UI is one crate (section 4), switching does not touch the rest.

### Alternatives considered

| Option | Reason not chosen |
|---|---|
| iced | Good for desktop chat; mobile unofficial, accessibility weak |
| egui | Mobile text input is rough; hard to make polished |
| GPUI | Desktop only |
| Makepad | Small ecosystem, thin documentation |
| Dioxus | Renders in a webview on mobile |
| Tauri | Web UI, which is what this project wants to avoid |
| SwiftUI over the Rust core | Best possible look and feel on macOS and iOS, and CarPlay needs Swift anyway. Not chosen because Windows, Android and Linux would each need a second UI. Worth reconsidering if the phase 0 prototype does not feel at home on the Mac |

## 4. Architecture

```
tsclientlib
   ├── teas-audio     capture, playback, codec, processing
   ├── teas-store     database, settings, secrets, file cache
   └── teas-client    connections, typed state, actions, notifications
          ├── teas-ui      Slint views; desktop and mobile shells; the binaries
          └── teas-ffi     later: UniFFI bindings for the Swift CarPlay layer
```

One Cargo workspace. Only `teas-ui` depends on Slint; everything below it is headless and testable.

### teas-client

The centre of the application.

- **Connections:** one `tsclientlib` connection per server tab, with a state machine (connecting, connected, reconnecting, failed) and automatic reconnect.
- **State:** servers, channel tree, clients, own client, selection, chat buffers, unread counts, file transfers. Built from `tsclientlib`'s book and its events.
- **Actions:** a single `Action` enum (connect, switch channel, send message, set mute, edit channel, ...). The UI never calls `tsclientlib` directly.
- **Change notifications:** state changes are published on a channel so any front end can subscribe.
- **Notification rules:** which events produce a toast, a sound or spoken text.
- Runs on a tokio runtime on background threads.

### teas-audio

- **Devices:** `cpal` for capture and playback on all five platforms.
- **Codec:** Opus. Use the audio support built into `tsclientlib` for decoding and jitter handling where it fits.
- **Processing:** noise suppression (`nnnoiseless`), loudness measurement (`ebur128`), voice activation with adjustable threshold, per-user and master volume.
- **Modes:** voice activation, push-to-talk, continuous.

### teas-store

- **Database:** SQLite through `rusqlite` with bundled SQLite. Holds bookmarks, identities, message history, per-user volume and saved channel passwords. Versioned migrations from day one.
- **Search:** SQLite FTS5 over message history, so no separate search engine is needed.
- **Settings:** one typed serde struct saved as TOML, with defaults and a version field.
- **Secrets:** identity keys and passwords in the OS keychain through the `keyring` crate, with an encrypted-file fallback where none exists.
- **File cache:** avatars, icons and image previews on disk with a size limit.

### teas-ui

- `.slint` files for views, compiled by `slint-build`.
- Rust glue maps `teas-client` state into Slint models and UI callbacks into `Action`s; updates are posted to the UI thread with `slint::invoke_from_event_loop`.
- Two shells over shared components: a three-pane desktop layout (tree, chat, details) and a single-pane mobile stack (tree → chat → details).

### Supporting crates

| Need | Crate |
|---|---|
| Global hotkeys | `global-hotkey` (must report key release for push-to-talk) |
| System notifications | `notify-rust` on desktop; platform APIs on mobile |
| File dialogs | `rfd` |
| Tray | `tray-icon` |
| Text to speech | `tts` |
| Link previews | `reqwest` + `scraper` |
| Syntax highlighting | `syntect` |
| Logging | `tracing` |

## 5. Feature list

This is the functional specification. "v1" is required for the first macOS release; "later" is not.

### Connecting

- Bookmarks with name, address, nickname, identity, server password, default channel (v1)
- Quick connect by address; recent servers (v1)
- Several servers at once, as tabs (v1)
- Identities: create, rename, delete, import and export, raise security level (v1)
- Automatic reconnect with visible state (v1)

### Voice

- Voice activation, push-to-talk, continuous transmission (v1)
- Mute microphone, mute speakers, away with message (v1)
- Per-user volume and local mute (v1)
- Talking indicators in the tree (v1)
- Whisper to selected users and channels (v1)
- Device selection, mic test with level meter (v1)
- Noise suppression toggle (v1)

### Server view

- Channel tree with spacers, sub-channels, icons, collapse state (v1)
- Users with status icons, server groups, country, avatar (v1)
- Join channel (with password prompt), move users by drag and drop (v1)
- Context menus for server, channel and user actions: poke, kick, ban, move, mute (v1)
- Multi-selection for bulk actions (later)

### Text chat

- Server, channel and private chats, with unread counts (v1)
- Rendering of TeamSpeak's BBCode formatting, links, emoji and code blocks with highlighting (v1)
- Local message history that persists across sessions, with full-text search (v1)
- Link preview cards and inline images, with a privacy toggle (v1)
- Poke send and receive (v1)

### Details and administration

- Info views for server, channel and user (v1)
- Create, edit and delete channels (v1)
- Edit own description and avatar (v1); others' descriptions with the permission (v1)
- Permission viewer and editor for server groups, channel groups, channels and clients (v1, brought forward in phase 4)
- Group management: create, copy, rename and delete groups, add and remove members (v1, brought forward in phase 4)
- Server settings editor, server log viewer, ban list (later)

### Files

- Channel file browser: list, upload, download, rename, delete, create folder (v1)
- Transfer list with progress, pause and resume (v1)
- Drag and drop upload from the OS (v1)

### Application

- Settings for audio, hotkeys, notifications, appearance, identities, privacy (v1)
- System notifications and optional spoken notifications (v1)
- Tray icon with mute, away and quit (v1, desktop)
- Light and dark theme following the system (v1); user theme files (later)
- Command palette (v1)

## 6. Platform specifics

Priority order: **macOS, iOS, Windows, Android, Linux.** macOS and iOS are developed and tested continuously and released first. The other three must keep compiling in CI from the start, but get no platform-specific work or testing until their own phase.

### macOS

- Native menu bar, standard shortcuts, system light/dark theme and accent colour.
- **Permissions:** microphone access prompt; global hotkeys (push-to-talk while another app is focused) need the Input Monitoring or Accessibility permission, so the first-run setup must explain and request it.
- Menu bar extra (tray) with mute, away and quit.
- Secrets in the macOS Keychain.
- Universal binary (Apple silicon and Intel), hardened runtime, signed and notarised `.dmg`; Homebrew cask as a second channel.
- The Mac App Store is optional and carries the same review risk as iOS; direct download is the main route.

### iOS

iOS is built and run from phase 0 onward. Consequences for the whole project:

- **No dependency without iOS support** enters the headless crates. Desktop-only pieces (tray, global hotkeys, file dialogs) live behind a `desktop` feature in `teas-ui`.
- **CI builds the iOS target on every change,** and every phase exit includes a smoke test on an iOS device.
- **`teas-client` models app lifecycle:** suspend, resume, network change and audio interruption are explicit events, because iOS will deliver all of them.
- **A voice session is a first-class object** in `teas-client` with start, hold, mute and end, so CallKit (and Android's equivalent) can drive it without special cases.
- **`teas-audio` hides the platform audio session** behind a trait, so iOS session categories and route changes do not leak into the pipeline.
- **`teas-store` takes its directories from the platform layer,** never from hard-coded paths, to work inside the iOS sandbox; secrets go to the iOS Keychain.
- **The mobile shell is developed together with the macOS shell** in phases 3 and 4, not afterwards. Phase 7 is then integration and polish, not a port.

Platform work:

- Audio session configuration, microphone permission, background VoIP mode.
- **CallKit:** an active channel is modelled as a call. This gives lock-screen controls, correct audio routing and interruption handling, and is the basis for CarPlay.
- On-screen push-to-talk; no global hotkeys.
- **App Review risk.** The clean code base removes the copyright licence problem, but not these:
  - Apple asks apps that access a third-party service to show they are permitted to. This is an unofficial client built on a reverse-engineered protocol library that presents itself to servers as an official client version, so there is no permission to show.
  - TeamSpeak has its own iOS app and a commercial interest in objecting.
  - "TeamSpeak" is a trademark: keep it out of the app name, icon and screenshots, and describe the app only as "compatible with TeamSpeak 3 servers".
- Distribution is planned through TestFlight, EU alternative marketplaces and sideloading, with the App Store as a bonus. Being open source means anyone can also build it for their own device. Read TeamSpeak's current terms and Apple's current guidelines before the first public iOS build.
- The name "Teas" reads as "TS". That is unlikely to be a trademark problem on its own, but keep the icon and wording clearly distinct from TeamSpeak's.

### CarPlay

- Cannot be drawn by Slint. Apple only allows its own templates, written in Swift.
- A small Swift target inside the iOS app talks to `teas-client` through `teas-ffi` (UniFFI).
- Scope: pick a bookmark, list channels, join, see who is present, mute, deafen, disconnect. Text chat only through Siri.
- A home-screen CarPlay app needs a communication-category entitlement that Apple grants per app, which is unlikely given the App Review risk. The CallKit integration shows the call in the car without it, so that is the realistic scope.

### Windows

- Window decorations and menus following Windows conventions; system tray.
- Secrets in the Windows Credential Manager.
- Signed `.msi` installer; `winget` as a second channel.

### Android

- Built through Slint's Android backend with `cargo-apk` or `xbuild`. Reuses the mobile shell built for iOS.
- Foreground service to keep voice alive in the background; microphone and notification permissions.
- On-screen push-to-talk.
- Distribution: Play Store, F-Droid or direct APK.

### Linux

- X11 and Wayland; PipeWire, PulseAudio and ALSA through `cpal`.
- Global hotkeys on Wayland depend on the desktop's portal support; document the limits.
- Secrets through the Secret Service API.
- Flatpak or AppImage.

## 7. Usability requirements

| Requirement | Detail |
|---|---|
| Own state is always visible | Status bar with server, current channel, mic live/muted, speakers, connection quality |
| Everything reachable by keyboard | Full focus navigation, visible focus ring, shortcuts shown in tooltips and menus |
| Screen-reader support | Accessible name and role on every control; talking and unread state announced |
| Command palette | Ctrl/Cmd+K to jump to channels, users, servers and actions |
| Labelled controls | No icon-only buttons without a tooltip; text labels where space allows |
| First-run setup | Nickname, audio devices, mic test, activation mode, in under a minute |
| Clear connection states | Connecting, reconnecting and failed are distinct, each with a next action |
| Forgiving forms | Grouped sections, inline validation, visible unsaved changes, undo for destructive actions |
| Layout adapts | Resizable, persisted panes; sensible minimum window size; proper empty states |
| Touch targets | At least 44 pt on mobile; no hover-only functions |
| Bookmarks first | The start screen shows bookmarks and recent servers, not an empty form |

## 8. Phases

Estimates assume one developer working full time.

### Phase 0: Setup and prototypes (2 weeks)

- Create the workspace, CI (build, test, `clippy`, `cargo deny`) and a local TeamSpeak test server.
- **Protocol prototype:** headless binary that connects with `tsclientlib`, joins a channel, sends a message and plays received audio.
- **UI prototype:** chat list with 10k fake messages and a channel tree with 500 nodes in Slint.
- Run both on a Mac and an iOS device. This also proves that Opus, SQLite and `cpal` build for both.
- Add compile-only CI jobs for Windows, Android and Linux.

**Exit:** audio round trip and smooth, correct UI on macOS and iOS, and the prototype feels at home on the Mac. Otherwise apply the fallback in section 3.

**State (14 November 2026):** all items built; tone round trip and iOS simulator done; the owner kept Slint. Open: real-device iOS run, voice between two people. CI green. See "Current state".

### Phase 1: Client foundation (4 weeks)

- `teas-client`: connections, state model, actions, change notifications, reconnect.
- `teas-store`: database with migrations, settings, secrets, bookmarks, identities.
- Message history and search.

**Exit:** a headless CLI can do everything in "Connecting" and "Text chat" from section 5, with tests driven by recorded event sequences.

**State (14 November 2026):** exit met for the CLI; see "Current state" and `docs/phase-1.md`.

### Phase 2: Audio (3–4 weeks, can overlap with phase 1)

- `teas-audio`: devices, Opus encode and decode, processing chain, three transmission modes, whisper, per-user volume.
- Latency and quality tuning against the official client.

**Exit:** a headless CLI holds a stable voice session on macOS, and the same pipeline runs on an iOS device.

**State (14 November 2026):** whisper and a latency baseline done; voice between two people, the comparison with the official client and the iOS device run are open. See `docs/phase-2.md`.

### Phase 3: Core UI on macOS and iOS (4 weeks)

- Start screen with bookmarks, connect flow, first-run setup including permissions.
- Channel tree, chat, status bar, menu bar extra, notifications, hotkeys.
- Audio and general settings.
- The mobile shell for the same screens, minus tray and hotkeys.

**Exit:** usable as a daily driver for voice and chat on macOS; the same flows work on an iOS device.

### Phase 4: Feature completion (5–6 weeks)

Everything else marked v1 in section 5, in both shells: details and editing views, files and transfers, link previews, whisper UI, remaining settings, command palette.

### Phase 5: Usability pass (2 weeks, partly parallel to 3 and 4)

Check every requirement in section 7 on macOS and iOS, including VoiceOver; test with a handful of real users.

### Phase 6: macOS release (1 week)

Signing, notarisation, update mechanism, README and screenshots.

### Phase 7: iOS release (3–4 weeks)

Background voice, CallKit, notifications, polish of the mobile shell, TestFlight.

### Phase 8: Windows (2 weeks)

Fix what compile-only CI did not catch, audio and hotkey testing, tray, installer and signing.

### Phase 9: Android (2–3 weeks)

Foreground service, permissions, adjustments to the mobile shell, packaging.

### Phase 10: Linux (1–2 weeks)

Audio back ends, Wayland hotkey limits, packaging.

### Phase 11: CarPlay (2–3 weeks, optional)

`teas-ffi`, CallKit polish for in-car use, and Swift templates if an entitlement is obtainable. Can move directly after phase 7 if it matters more than the remaining platforms.

**Totals:** about 5–6 months to the macOS release, about one more month to iOS, then roughly 6 weeks for Windows, Android and Linux together.

## 9. Environment

What a clean machine needs:

| For | Install |
|---|---|
| All | Rust via `rustup` (stable), `cargo-deny`, CMake, a C compiler |
| macOS | `pkg-config` and Homebrew `opus` (linked statically); building the bundled Opus with CMake fails with some Command Line Tools versions |
| Linux | ALSA or PipeWire development headers, fontconfig |
| Android | Android SDK and NDK, `rustup` Android targets, `cargo-apk` or `xbuild` |
| iOS and macOS | Xcode, `rustup` Apple targets, an Apple developer account for device builds |
| Testing | Docker for the local TeamSpeak 3 server (`scripts/test-server.sh`; the first start requires accepting TeamSpeak's server licence) |

Pin the Rust toolchain in `rust-toolchain.toml` and the `tsclientlib` git revision in `Cargo.toml`. Done: Rust 1.100.0, `tsclientlib` rev `ee3bc6f`, since 14 November a fork at `cd44dda` (`ee3bc6f` plus the kick message, see "Current state"). `.cargo/config.toml` sets one deployment target for Rust and C code (iOS 17, macOS 12), otherwise iOS builds fail to link.

## 10. Testing

- **`teas-client`:** unit tests on recorded event sequences; this is where most logic bugs are caught. Recordings are made with `teas-cli connect --record` (`scripts/record-sessions.sh`) and replayed with `Client::replay`.
- **`teas-store`:** migration tests from every earlier schema version.
- **`teas-audio`:** encode/decode round trips and processing tests on sample files.
- **UI:** Slint's testing backend for view logic; screenshot comparisons for main screens.
- **End to end:** headless client against the local test server: connect, reconnect, chat, file transfer.
- **Accessibility:** VoiceOver walkthrough of the main flows on macOS and iOS before each release.
- **CI:** build and test on macOS; build for iOS; compile-only for Windows, Android and Linux until their phase, then full tests.

## 11. Risks

| Risk | Mitigation |
|---|---|
| Slint cannot render rich chat well | Phase 0 prototype before any real UI work. Checked: it can (see "Current state") |
| Audio quality or latency falls short | Phase 2 has its own exit test; compare against the official client throughout |
| `tsclientlib` lacks a needed feature or breaks | Pin the revision; contribute fixes upstream; fork under its permissive licence if needed. Current case: its `p256` 0.13 pulls in a `crypto-bigint` advisory |
| Copyleft code enters by accident | Rule 1 in section 2; `cargo deny` in CI; review of contributions |
| Apple rejects or removes the app | iOS does not depend on the App Store: TestFlight, EU marketplaces, sideloading and self-builds are the planned routes |
| Keeping iOS working slows macOS progress | Until phase 7, iOS gets the shared mobile shell and a smoke test per phase; CallKit and background work wait |
| Later platforms have rotted by the time their phase starts | Compile-only CI for Windows, Android and Linux from phase 0; no Apple-only dependency in the headless crates |
| Slint does not feel native enough on the Mac | Judged in phase 0: the owner kept Slint (14 November 2026). Remaining rough edges are phase 5 work |
| TeamSpeak objects to an unofficial client | No trademark use; no bundled TeamSpeak assets; accurate "compatible with" wording |
| Scope grows before the first release | Only v1 items in section 5 block the macOS release |
| Toolkit facts here are out of date | Verify Slint's platform, licence and widget status at the start of phase 0. Done for Slint 1.18 |
| Slint `ListView` limits (nested repeaters lose the row width) | Keep list rows flat; report upstream |

## 12. Open decisions

1. **Bundle identifier,** which needs a domain the project controls.
2. **CarPlay timing:** last, as planned, or directly after the iOS release.

Decided: the name is Teas; it is open source under Apache-2.0; platform order is macOS, iOS, Windows, Android, Linux; the official TeamSpeak 3 server (licence accepted) is the local test server. Until open decision 1 is made, builds use the placeholder bundle id `org.example.teas`.
