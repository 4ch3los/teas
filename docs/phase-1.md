# Phase 1: client foundation

Status as of 14 November 2026. Plan reference: [native-ui-plan.md](../native-ui-plan.md),
sections 8 and 10. Much of phase 1 was built ahead during phase 0 (see the plan's "Current
state"); this file records what phase 1 adds.

## Tests on recorded sessions (started 14 November 2026)

The phase 1 exit asks for tests "driven by recorded event sequences". They now exist for the
chat and connection paths of `teas-client`.

**Format.** A recording (`*.tsrec`) is plain text, one TeamSpeak command per line as it went
over the wire: `<` received, `>` sent, `L` for low-priority packets (pokes arrive that way,
and the parser checks the packet type), `#` for comments. The handshake (key exchange,
`clientinit`) is left out, and a reconnect shows up as a second `initserver`; passwords, channel password hashes (`cpw`) and the hardware
id are redacted when recording.

**Recording.** `teas-cli connect --record <file>` captures the command log that tsproto
writes after reassembly, in order, through a tracing layer
([recorder.rs](../crates/teas-cli/src/recorder.rs)). Nothing in the connection code knows
about recording. [`scripts/record-sessions.sh`](../scripts/record-sessions.sh) drives the
scripted sessions against the local test server and writes the fixtures to
[`crates/teas-client/tests/recordings`](../crates/teas-client/tests/recordings); rerun it
when `tsclientlib` or the server image changes; `scripts/record-sessions.sh admin chat`
records only the named scenarios (`shutdown` restarts the server).

**Replay.** `Client::replay(&Recording)` ([replay.rs](../crates/teas-client/src/replay.rs))
feeds incoming commands through `tsclientlib`'s book (`data::Connection::handle_command`) and
the resulting events through `apply_book_events`, the function a live session now uses too.
So state snapshots, chat routing, unread counts, history in SQLite, pokes and status changes
are checked with the same code. Replay mirrors what `tsclientlib` does around the book: our
own outgoing `clientupdate` (mute, away) applies at once and the server's echo of it is
dropped; `error` replies are matched to sent commands by `return_code` and reported as
`CommandFailed`; after our own `clientdisconnect` the rest is ignored; a second
`initserver` starts a new session, as after a reconnect. The server key is
fixed (it comes from the handshake), so the server uid differs from the real one.

**What the tests cover** ([tests/replay.rs](../crates/teas-client/tests/replay.rs)):

| Recording | Checks |
|---|---|
| `chat.tsrec` (Alice and Bob) | Status Connecting → Connected → Disconnected; channel tree order, sub-channel, password flag, topic, centred spacer; Bob joining, his away message, leaving; Bob dropping out of view when he moves to a channel Alice is not subscribed to and coming back when she follows; Alice's own away applied immediately; channel, private and own messages routed to the right chats with BBCode intact; unread counts and private chat title; poke; wrong channel password reported as `switch channel: ChannelInvalidPassword`; history stored per chat and found by full-text search |
| `kicked.tsrec` (Carol) | Kick by serveradmin ends in `Failed` with "kicked from the server by serveradmin: Testing kicks" |
| `banned.tsrec` (Dave) | Ban ends in `Failed` with "banned from the server by serveradmin: Testing bans" |
| `shutdown.tsrec` (Erin) | Server shutdown → `Reconnecting` ("the server shut down") → `Connected` in a new session → `Disconnected` |
| `admin.tsrec` (Hank) | Channel created, renamed with a new topic (same id), sub-channel created and deleted, server group added and removed, moved by the admin, channel deleted |

Tests look up clients and channels by name, so re-recording does not break them.

**Found while recording:**

- **Fixed:** every removal of our own client was treated as final, so a server shutdown or
  restart ended in `Failed` instead of reconnecting. Removals now go by the reason code:
  kicks and bans are final, shutdown and lost connection retry. Verified live: the
  shutdown recording only completes once the client has reconnected by itself.
- **Fixed:** the status said "removed from the server" for kicks and bans alike; it now
  says which.
- **Fixed through a fork (14 November):** the free-text message of a kick or ban
  ("Testing kicks", "Testing bans" in the recordings) did not reach the user, because
  `tsclientlib`'s removal event dropped `reasonmsg`. Teas now uses
  [4ch3los/tsclientlib](https://github.com/4ch3los/tsclientlib) at `cd44dda` (branch
  `reason-message`): upstream `ee3bc6f` plus one commit that adds `message` to `ExtraInfo`
  ([docs/upstream/tsclientlib-reason-message.patch](upstream/tsclientlib-reason-message.patch)).
  The status now reads "kicked from the server by serveradmin: Testing kicks"; checked on
  the replays and live. No upstream pull request yet; switch back once upstream has it.
- ServerQuery through Docker's port forwarding comes from the gateway address, not from the
  allow-listed `127.0.0.1`, so the server bans it for flooding after a handful of logins
  (about ten minutes). The recording script runs ServerQuery inside the container instead
  (`docker exec teas-ts3 nc 127.0.0.1 10011`).

## Identities (done 14 November 2026)

`teas_client::Identities` ([identity.rs](../crates/teas-client/src/identity.rs)) ties the
database rows (name, uid) to the keys in the keychain: create, import, export, rename,
delete, raise the security level, list with levels. Import takes TeamSpeak's
`<counter>V<key>` format, including the obfuscated key the official client stores, a bare
key, or an exported `.ini` with an `identity="…"` line; the same key is refused twice.

When a server requires a higher level than the identity has, `tsclientlib` raises it while
connecting. That work used to be lost; the connection now publishes
`Notification::IdentityUpgraded` and `Identities::update_from_connection` saves it (only for
the same key and a higher level). Verified live: with the test server set to level 14, a
level 12 identity connected, came out at level 15 and was saved.

CLI: `teas-cli identity list | new | import | export | rename | delete | level`, and
`connect --identity <name>`. Without `--identity`, `connect` uses the first saved identity;
on the first run it takes over the one earlier versions kept in the keychain, or creates
"Default". `teas-cli identity` without a subcommand still prints a throwaway identity.

**Fixed on the way:** keychain entries are keyed by database id, but `--data-dir` gives a
run its own database, so a test data directory would have overwritten the real identity
`identity/1`. `teas_store::secret_store(namespace)` now gives each custom data directory its
own keychain service, `Teas (<directory>)`.

Not verified: importing a file exported by the official client (no official client on this
machine); the parser path is the one `tsclientlib` uses for that format. The UI has no
identity screens yet (phase 3).

## Bookmarks and recent servers (done 14 November 2026)

`teas_client::Bookmarks` ([bookmark.rs](../crates/teas-client/src/bookmark.rs)) adds the
server password (keychain, `SecretKey::ServerPassword`) to the stored bookmark and turns a
bookmark into `ConnectParams` with its identity's key, password and default channel.
Deleting a bookmark deletes its password; deleting an identity leaves its bookmarks without
one. Recent servers were already recorded on connect.

CLI: `teas-cli bookmark list | add | delete`, `teas-cli recent`, and `connect <bookmark>`
(a bookmark name or an address; options on the command line override the bookmark's).
Verified live against the test server with a temporary server password: right password
connects with the bookmark's nickname and identity into its default channel; a wrong one
ends in `Failed` ("ServerInvalidPassword").

## Several servers at once (done 14 November 2026)

`teas-cli connect A B …` opens a tab per bookmark or address; `/connect <target>` opens
another while running, `/tabs` lists them, `/tab <n>` picks the one typed into, `/quit`
closes it, and end of input or `--duration` closes all. Once there is more than one tab,
output lines start with `[#n]`. The first tab carries voice, as in `Client`. Verified live:
three tabs on the test server with different identities, messages typed into each arrived
in the right channel.

With that, the CLI covers all of "Connecting" in section 5.

## Exit review (14 November 2026)

Phase 1 exit: "a headless CLI can do everything in 'Connecting' and 'Text chat' from
section 5, with tests driven by recorded event sequences."

| Section 5 item | CLI | Recorded-session test |
|---|---|---|
| Bookmarks with name, address, nickname, identity, server password, default channel | `bookmark`, `connect <bookmark>`; live with a server password | Unit tests on `Bookmarks`; no recording with a server password yet |
| Quick connect by address; recent servers | `connect <address>`, `recent` | — |
| Several servers at once, as tabs | `connect A B`, `/connect`, `/tab` | — |
| Identities: create, rename, delete, import, export, raise level | `identity …`; live level upgrade by the server | Unit tests on `Identities` |
| Automatic reconnect with visible state | Status lines; live after a 40 s outage (see below) | `shutdown.tsrec`; kicks and bans do not retry (`kicked`, `banned`) |
| Server, channel and private chats, with unread counts | Channel by default, `/pm`, `/server` (added in the review) | `chat.tsrec`: channel, server and private, unread counts |
| BBCode, links, emoji, code blocks | Passed through raw; rendering is the UI's (phase 0 prototype) | BBCode survives the round trip in `chat.tsrec` |
| History across sessions, full-text search | `search` | `chat.tsrec`: stored per chat, found by search |
| Link previews and inline images | — (UI, phase 4) | — |
| Poke send and receive | `/poke` | `chat.tsrec` |

**Found in the review — fixed:** after a network outage longer than the protocol timeout
(tested by pausing the server container for 40 s), the server still holds our old client
and refuses the reconnect with `ClientTooManyClonesConnected`. Teas treated every refusal at
connect as final and gave up. That refusal is now retried; live, the client got back in
after five attempts, once the server had dropped the old client (about 30 s). The iOS
simulator app, still on the old build during that test, showed the bug itself: it stopped
at "Failed: … ClientTooManyClonesConnected"; rebuilt, it connects again. Status
updates are also no longer published twice per attempt.

**Verdict:** the exit is met for the CLI. Two things are covered by live tests rather than
recordings, because recordings cannot show them: server passwords are checked during the
handshake, which recordings leave out, and an outage is the absence of traffic, so its
recording is just two sessions. The recording script grants guests server chat for the chat
scenario and takes it back afterwards. Link previews are a UI feature and belong to phase 4.

## History in the UI (done 14 November 2026)

Live mode used to keep no history at all (no database) and could not load older messages.
Now `teas` opens the database (`--data-dir` for another location; in memory, with a
warning, if the per-user one cannot be opened) and passes it to the client. On iOS it lives
in the app's `Library/Application Support/Teas`. Chat notifications carry the row id of the stored message (`ChatMessage::history_id`,
checked against the database in the replay tests). On entering a channel the chat shows
its newest 200 stored messages; scrolling to the top loads the next 200 older ones until
none are left. Messages already in the loaded page are not shown twice.

Verified: unit tests on the paging (`teas-ui`); a snapshot of the live UI on the Mac with
450 stored messages, which opens at the newest one; and in the iOS simulator, a message
sent while the app ran was still in the channel after relaunching it. Not tried: loading older pages by actually
scrolling up (the Mac review can cover it). Server and private messages still appear in the
same list as the channel, as in the prototype; separate chat tabs are phase 3.

## Still open in phase 1

Nothing; phase 1 is complete for the CLI. The UI uses the client's identities and bookmarks
from phase 3 on.

## Encrypted-file secrets (done 14 November 2026)

`teas_store::EncryptedFileSecrets` ([secret_file.rs](../crates/teas-store/src/secret_file.rs))
is a `SecretStore` that keeps all secrets in one file, encrypted with XChaCha20-Poly1305
(`chacha20poly1305` 0.10, Apache-2.0 OR MIT; `cargo deny` passes) under a 32-byte key. Each
write uses a new random nonce and replaces the file atomically, owner-readable only. A wrong
key, a changed byte or a foreign file is refused when opening. Tests cover reopening,
deletion, that neither values nor account names appear in the file, file mode 0600, wrong
key and tampering.

Key source, decided by the project owner: a random key in `secrets.key` next to
`secrets.bin` in the data directory, owner-readable only, created on first use. No prompt;
it keeps secrets out of plain text but not from someone who can read the user's files.
`teas_store::secret_store(data_dir, namespace)` uses the OS keychain where there is one and
this file otherwise (memory only if even that fails); `TEAS_SECRETS=file` forces the file,
for testing. On iOS and Android, which have no keychain store yet, this replaces the memory
fallback. Verified with the CLI and `TEAS_SECRETS=file`: an identity and a bookmark's server
password were saved, a connection used both, neither appears in the file, and the keychain
stayed empty.
