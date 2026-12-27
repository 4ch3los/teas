# Teas

An open-source voice and text chat client for TeamSpeak 3 servers, written in Rust with a
native UI ([Slint](https://slint.dev)). One UI codebase for macOS, iOS, Windows, Android and
Linux, built macOS first and iOS second.

Teas is an independent project. It is compatible with TeamSpeak 3 servers and is not
affiliated with TeamSpeak Systems GmbH.

**Status:** phase 0 (setup and prototypes). See [docs/phase-0.md](docs/phase-0.md) for what
works and what the prototypes showed, and [native-ui-plan.md](native-ui-plan.md) for the full
plan.

## Install

There is no stable release yet. These links always give the newest build of `main`:

| System | Download |
|---|---|
| macOS 12.3 or newer (Apple silicon and Intel) | [Teas-macos.dmg](https://github.com/4ch3los/teas/releases/download/preview/Teas-macos.dmg) |
| Windows (x64) | [Installer (.msi)](https://github.com/4ch3los/teas/releases/download/preview/Teas-windows.msi) or [portable .zip](https://github.com/4ch3los/teas/releases/download/preview/Teas-windows.zip) |
| Linux (x86_64) | [AppImage](https://github.com/4ch3los/teas/releases/download/preview/Teas-linux.AppImage) or [.tar.gz](https://github.com/4ch3los/teas/releases/download/preview/Teas-linux.tar.gz) |

Checksums are in [SHA256SUMS](https://github.com/4ch3los/teas/releases/download/preview/SHA256SUMS).

On macOS you can also use Homebrew:

```bash
brew tap 4ch3los/teas https://github.com/4ch3los/teas
```

```bash
brew install --cask 4ch3los/teas/teas@preview
```

Teas updates itself. To update it with Homebrew instead, run
`brew upgrade --cask --greedy teas@preview`.

The builds are not notarised or code-signed for Windows, so the system warns on the first
start; see [Packages](#packages) for how to open them.

## Layout

| Crate | What it does |
|---|---|
| `crates/teas-client` | Connections, typed server state, `Action`s, notifications, reconnect, voice session |
| `crates/teas-audio` | Capture, playback, Opus, noise suppression, voice activation, per-user volume |
| `crates/teas-store` | SQLite (migrations, history with full-text search and a link index), TOML settings, keychain secrets |
| `crates/teas-screen` | Screen sharing through Screego: signalling, WebRTC (webrtc-rs), H.264 (openh264), screen capture (ScreenCaptureKit on macOS, xcap elsewhere); desktop only for now |
| `crates/teas-ui` | Slint views, desktop and mobile shells, the `teas` binary |
| `crates/teas-cli` | Headless client: the protocol prototype and a test tool |

Only `teas-ui` depends on Slint. Everything else is headless and testable.

## Building

Needs Rust (pinned in `rust-toolchain.toml`), CMake and a C compiler. Opus and SQLite are
built from source and linked statically (see `.cargo/config.toml`).

```bash
cargo run -p teas-ui --bin teas
```

That opens the start screen: quick connect, bookmarks and recent servers. Useful flags:
`--demo` (generated data: 10 000 messages and a 500-row channel tree), `--compact` (mobile
layout on the desktop), `--connect HOST --nickname NAME` (connect right away), `--no-audio`
(do not open the microphone and speakers), `--data-dir DIR` (keep everything below DIR).
The first start shows a short setup (nickname, microphone test, how to talk).

The headless client:

```bash
cargo run -p teas-cli -- connect localhost --nickname bot --channel Lobby --message hello
```

```bash
cargo run -p teas-cli -- devices
```

iOS simulator bundle (needs an installed iOS simulator runtime to run):

```bash
scripts/ios-sim-app.sh --run
```

Local TeamSpeak 3 test server and the end-to-end check (Docker; the first start asks you to
accept TeamSpeak's server licence):

```bash
scripts/test-server.sh start --accept-license
```

```bash
scripts/e2e-audio.sh
```

## Packages

The `Package` workflow builds a macOS `.dmg` (universal), a Windows `.msi` and `.zip` and a
Linux AppImage and `.tar.gz` on every push. Every run keeps them as artifacts for 14 days.
Pushes to `main` also replace the `preview` pre-release, and a `vX.Y.Z` tag that matches the
version in `Cargo.toml` makes a draft release. Both also carry every package under a fixed
name without the version (`Teas-macos.dmg`), which the links above and the Homebrew cask
(`Casks/teas@preview.rb`) use. Builds from commits without that tag are
labelled previews, for example `0.1.0-preview.412-1a2b3c4d` (`teas --version` shows it).

To make a release: set `version` in `Cargo.toml`, commit, then tag and push.

```bash
git tag v0.1.0 && git push origin v0.1.0
```

The scripts also run locally and write to `target/dist`: `scripts/package-macos.sh` (on a
Mac), `scripts/package-windows.sh` (Git Bash, needs WiX 5) and `scripts/package-linux.sh`.
Each script's header lists what it needs. Previews are not code-signed:

- **macOS:** open the app once, then System Settings → Privacy & Security → Open Anyway. The
  workflow signs and notarises once `MACOS_CERTIFICATE` and `MACOS_CERTIFICATE_PASSWORD` hold
  a Developer ID Application certificate (the iOS distribution certificate does not work
  outside the App Store). Notarisation uses the same `ASC_*` API key secrets as TestFlight.
- **Windows:** SmartScreen warns; "More info" → "Run anyway".
- **Linux:** the packages use the system's ALSA, fontconfig, xkbcommon, GTK 3, libxdo and
  libayatana-appindicator3.
- **iOS (TestFlight):** the `TestFlight` workflow builds `scripts/package-ios.sh` on every push
  to `main` and `vX.Y.Z` tag, and checks weekly whether the newest active TestFlight build
  expires within 21 days (rebuilding automatically with a bumped `CFBundleVersion` ahead of
  Apple's 90-day expiry, and opening an issue if a scheduled refresh fails). Set the
  `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_PRIVATE_KEY`, `IOS_DISTRIBUTION_CERT_P12` and
  `IOS_DISTRIBUTION_CERT_PASSWORD` secrets to enable it; the provisioning profile is fetched or
  renewed automatically via the App Store Connect API unless `IOS_PROVISIONING_PROFILE` is set.
  Builds are distributed to the `teas` external TestFlight group by default; set the
  `TESTFLIGHT_BETA_GROUPS` repository variable (comma-separated group names) to customize
  which internal or external TestFlight groups receive builds.

The app icon is `packaging/icon.svg`; after changing it, run `scripts/make-icons.sh`.

Checks run by CI:

```bash
cargo fmt --all -- --check && cargo clippy --workspace --all-targets && cargo test --workspace && cargo deny check
```

## Licence

Apache-2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE). Contributions are welcome under the
rules in [CONTRIBUTING.md](CONTRIBUTING.md).
