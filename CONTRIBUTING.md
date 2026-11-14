# Contributing to Teas

Thank you for helping. Teas is licensed under Apache-2.0 and must stay free of copyleft code
so it can be distributed through any channel, including app stores.

## Rule 1: no code from copyleft clients

Do not copy, translate or paraphrase code from Qint or any other AGPL- or GPL-licensed
client, file by file or otherwise. The specification is the plan
([native-ui-plan.md](native-ui-plan.md)) and observed behaviour, not another client's source.
If you have worked on such a client, write from the specification and from how the program
behaves, not from memory of its code.

Pull requests that port code from copyleft clients are declined.

## Rule 2: permissive dependencies only

New dependencies must use a licence on the allow-list in [deny.toml](deny.toml) (MIT,
Apache-2.0, BSD, ISC, Zlib, MPL-2.0, Unicode and similar). Slint is the single exception and
is used under its royalty-free licence. `cargo deny check` runs in CI.

Headless crates (`teas-client`, `teas-audio`, `teas-store`) must not take dependencies that
do not build for iOS. Desktop-only pieces live behind the `desktop` feature of `teas-ui`.

## Sign-off (Developer Certificate of Origin)

Every commit must be signed off, certifying the
[Developer Certificate of Origin](https://developercertificate.org/):

```bash
git commit -s
```

This adds a `Signed-off-by: Your Name <you@example.com>` line.

## Before you open a pull request

```bash
cargo fmt --all && cargo clippy --workspace --all-targets && cargo test --workspace && cargo deny check
```

Keep changes focused, add tests for logic in the headless crates, and describe user-visible
changes in the pull request. UI changes should keep keyboard access, screen-reader labels and
44 pt touch targets (plan, section 7).

## Trademarks

Do not use "TeamSpeak" in the app name, icons or screenshots. Describe Teas as "compatible
with TeamSpeak 3 servers".
