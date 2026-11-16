# Phase 4: feature completion

Status as of 15 November 2026. Plan reference: [native-ui-plan.md](../native-ui-plan.md),
section 8: everything else marked v1 in section 5, in both shells (desktop and phone).
Started while the phase 3 exit (daily use by a person on a Mac) is still open.

## What phase 4 covers

Every v1 item of section 5 that phases 1–3 did not finish, checked against the code on
15 November 2026:

| Section 5 area | Left for phase 4 | State |
|---|---|---|
| Server view | Context menus for user and channel actions: poke, kick, ban, move, mute | **Done** (below); move stays drag and drop |
| Voice | Whisper to selected users and channels, in the UI | **Done** (below) |
| Text chat | Poke send | **Done** (below) |
| Server view | Channel and server group icons; server group names and badges; avatar images | **Done** (below): icons on channels, group and client icons in the tree and on the details badges, avatar pictures in the tree, group names where the group asks for it |
| Text chat | Link preview cards and inline images from links, with a privacy toggle | **Done** (below) |
| Details and administration | Richer info views (server, channel, user: groups, versions, connection) | **Done** (commit `ba75685`: server card, user and channel facts, groups, descriptions) |
| Details and administration | Create, edit and delete channels | **Done** (below) |
| Details and administration | Edit own description and avatar | **Done** (below); choosing an avatar on phones open (no file picker there yet) |
| Files | Channel file browser: list, upload, download, rename, delete, create folder | **Done** (below) |
| Files | Transfer list with progress, pause and resume; drag and drop upload | **Done** (below); uploading on phones open (no file picker there yet) |
| Connecting / Application | Identities in settings (create, import, export, rename, delete, raise level); bookmark identity and default channel pickers | **Done** for identities and the bookmark identity picker (below); default channel picker open |
| Application | Privacy settings (link previews, history); spoken notifications (`tts`) | **Done** (below): privacy, and sound packs with spoken lines |
| Application | Command palette | **Done** (below) |
| Details and administration | Brought forward from "later": others' descriptions, group management, permission editor | **Done** (below) |
| Connecting | myTeamSpeak account: sign in, sync identities and bookmarks (with folders) to the start screen | **Done** (below), read-only |

## Moderation and whisper (15 November 2026)

**Client.** `Action::Kick { from_server, reason }` and `Action::Ban { duration, reason }`
(`None` is permanent). Both build the command from the client id alone: the first version
looked the target up in our own view of the server, which only holds clients in channels we
are subscribed to, so kicking someone in another channel failed with "not connected". CLI:
`/kick`, `/kickch`, `/ban <id> <minutes, 0 for permanent> [reason]`.

**End to end.** [`scripts/e2e-moderation.sh`](../scripts/e2e-moderation.sh): Mod is made
Server Admin through ServerQuery, Vic joins Talk; Mod pokes Vic, kicks Vic from the channel
(Vic lands in the default channel), kicks Vic from the server (Vic sees "kicked from the
server by e2e-mod: e2e server kick"), then bans Vic for a minute (Vic sees the ban, the ban
list has it; the script lifts it again, since bans cover the address and every test client
comes from the same one). First full run: PASS. Note for scripts: the server has two groups
called "Server Admin"; the template (type 0) grants nothing.

**UI.**

- Right-click in the channel tree opens a context menu (Slint 1.18 `ContextMenuArea`, built
  per row). Other users: Send Message, Poke…, Whisper to / Stop Whispering to, Mute or
  Unmute for Me, Kick from Channel…, Kick from Server…, Ban…. Channels: Join Channel, Whisper
  to Channel, Expand or Collapse. Stop Whispering whenever a whisper is on.
- The details panel offers the same as buttons (Poke, Whisper, Mute; Kick, Ban; Join and
  Whisper to channel), so phones, which have no right-click, get them too. The panel now
  scrolls: with the new buttons its height had raised the window's minimum height and
  pushed the status bar off-screen.
- Poke, kick and ban open one prompt sheet: a message or reason, and for kicks the choice
  channel or server, for bans the duration (1 hour, 1 day, 1 week, 30 days, permanent).
  A poke leaves a note in the chat. Refusals for lack of permission read "Could not kick from
  channel: you do not have the permission on this server."
- Whisper: users and channels are added to a whisper list; the tree marks them with an ear,
  the status bar shows "Whispering to Ann, #Lobby" (on phones an ear button) and stops the
  whisper when clicked. One server whispers at a time; whispering on a server that does not
  carry our voice moves the voice there. Users who leave and channels that are deleted drop
  out of the list.
- Mute for Me is the local per-user mute (`SetUserMuted`), marked in the tree.

**Checked.** Unit tests for the whisper list (markers, target, pruning, the status label);
the moderation end-to-end script above; pictures of the demo (`TEAS_SNAPSHOT` with the new
`TEAS_SNAPSHOT_SELECT=client|channel` and `TEAS_SNAPSHOT_ACTIONS=whisper,mute,poke,ban`) for
the details buttons, tree markers, whisper chip, ban sheet and the phone layout; the iOS
target builds. **Not yet checked by hand:** the context menu itself (it is a popup, which a
window snapshot does not show) and the UI's actions against the live test server.

## Identity manager (15 November 2026)

**Reading the official client.** [`teamspeak.rs`](../crates/teas-client/src/teamspeak.rs)
reads three formats:

- `settings.db` of TeamSpeak 3.5 and later (opened read-only, so the client may keep
  running). Its `ProtobufItems` table holds every synced item as a protobuf message; field 6
  is the item type, 1 for identities, whose body (field 17) has the key (1), name (2),
  nickname (3), phonetic nickname (4) and whether it is the default (5). Worked out from the
  owner's own install: all 12 identities read, names with umlauts, levels 8 to 34, the
  default marked.
- `ts3clientui_qt.secrets.conf` of older clients: the Qt INI `[Identities]` array
  (`1\id=`, `1\identity=`, `1\nickname=`, `SelectedIdentity=`), with Qt's escapes.
- The client's `.ini` export, and keys pasted one per line (`<counter>V<key>`, obfuscated or
  not, or bare).

It looks in `~/Library/Application Support/TeamSpeak 3` (macOS), `%APPDATA%\TS3Client`
(Windows) and `~/.ts3client` (Linux). TeamSpeak 5 and 6 keep identities elsewhere (not in
their `settings.db`); export them to an `.ini` there and import that.

**Client.** `IdentityInfo` has a nickname (database migration 1 → 2) and its level comes
from the database (migration 2 → 3). Listing identities used to read every key from the
keychain for its level; once settings listed them at start-up, a rebuilt binary waited on
macOS's keychain prompts before the window could open. Now listing reads the database only,
and `fill_levels` stores the level of older rows on a worker thread. The same prompts froze
importing (`SecKeychainAddGenericPassword` waiting on the user), so everything in the
identity manager that reads or writes keys (create, import, export, delete, raise) runs on a
worker thread, with a note in settings and "Importing…" in the sheet meanwhile. The rest of
the UI followed: `Ui::store_in_background` runs keychain work on a worker (the `Store` is
cheap to clone). Connecting (quick connect, recent, bookmarks, `--connect`) gathers the key
and saved password there before the tab opens; saving and deleting bookmarks, and saving an
identity a server created or upgraded, too. The start screen's "has a saved password" marks
come from a cache filled once on a worker, so drawing the start screen reads no keys. Checked
live: `--connect 127.0.0.1` against the test server with the default identity "Work" joined
as its nickname. `Identities::candidates`
checks found identities (uid, level, already saved under which name, unreadable count, the
same key found twice listed once); `add` saves one under a free name ("Default (2)") with its
nickname; `export_teamspeak` writes the official client's `.ini` with the obfuscated key, so
both TeamSpeak and Teas import it; `set_nickname`. Settings gain `default_identity`. Connecting
uses the bookmark's identity, else the default one (else the oldest); the nickname is the
bookmark's, else the identity's, else the one from General settings.

**CLI.** `identity teamspeak [--file F] [--import]` lists (and imports) the official client's
identities; `identity export --teamspeak NAME`; `identity nickname NAME NICK`.

**UI.** Settings → Identities lists them (avatar, name, Default tag, nickname, level). A row
opens to edit the name and nickname (Save/Undo), copy the unique ID, raise the security level
on a worker thread (the row shows "Raising to level N…"), make it the default, export, or
delete (a sheet warns that server groups go with the key and offers Export first). Import
opens a sheet that on desktop reads the installed TeamSpeak 3 client straight away; Choose
file… (native dialog via `rfd`, desktop only) takes an `.ini`, `settings.db` or
`secrets.conf`, and pasted text works everywhere. Found identities are listed with checkboxes,
saved ones greyed out ("Already saved as …"); importing into an empty Teas keeps the
client's default as the default. Export shows the `.ini` with a private-key warning, Copy, and
Save as… (written owner-only). The bookmark editor has an Identity choice ("Default (Main)"
and the saved ones). The phone settings chips scroll sideways now that there are five.

**Checked.** Unit tests: the three formats (a `settings.db` built in the test, secrets.conf
arrays with escapes, pasted keys), export reading back, candidates and duplicates, nicknames,
the migration from version 1, the default identity and nickname rules for quick connect and
bookmarks. The CLI against the owner's real TeamSpeak 3 install (12 found, imported, a second
run marks them saved, an exported `.ini` imports elsewhere with the same uid). Pictures with
`TEAS_SNAPSHOT_OPEN=identities|identity|import|export` of the page, an opened row, the import
sheet reading the real install, the export sheet and the phone layout. **Not yet checked by
hand:** the native file dialogs, clicking through an import and a level raise in the
running app, and connecting with a bookmark's own identity on the test server.

## myTeamSpeak account and sync (15 November 2026)

Sign in with a myTeamSpeak account and Teas brings over the identities and bookmarks the
official client keeps there. The protocol is the one in `docs/myteamspeak-api` (kept out of
the repository; reconstructed from the official client's traffic).

**Client.** [`myteamspeak.rs`](../crates/teas-client/src/myteamspeak.rs) speaks to
`clientapi.myteamspeak.com`: `login` on `/authentication` and `requestServerItems` on
`/synchronization` (one length byte, the method name, then protobuf; replies are plain
protobuf). The messages are written out by hand with `prost` derives, only the fields Teas
reads, with the official field numbers. Signing in sends
`base64(PBKDF2-HMAC-SHA512(password, lower(email) + "ts3Login" + password, 10000, 48))`, never
the password. The item key comes wrapped in the login reply and is unwrapped with AES-256-GCM
under `PBKDF2(…"ts3Encryption"…, 32)`; each item is `IV || AES-256-CTR (counter little-endian)
|| SHA-512(plaintext)` and is checked before it is read. Bookmark folders (`ITEM_FOLDER` items
of bookmark type, nested through `parent`) become a path like `Games / Clan`. What
`sort_order` holds is not documented: when every value names a sibling it is read as "after
that item", else items sort by it, then by name.

What is kept: the derived login hash, the encryption key, the item key and the session go into
the secret store (`SecretKey::MyTeamSpeak`), never the password; the e-mail, user name, last
sync and "sync at start" into settings (`[account]`). A sync reuses the session and signs in
again with the stored hash when it has expired.

[`account.rs`](../crates/teas-client/src/account.rs) applies what the account holds (database
migration 3 → 4 adds `sync_uuid` to identities and bookmarks, and `folder` to bookmarks):

- Identities: linked by item, else by the same key (a local identity is linked, not added
  twice); synced ones take the account's name and nickname; new ones are added with their key.
  Identities that left the account are unlinked and kept, never deleted: their keys may
  exist nowhere else. The account's default becomes Teas's default if none was chosen.
- Bookmarks: linked by item, else by the same address (case and `:9987` aside); synced ones
  follow the account (name, address with port, nickname, identity by item uuid or name,
  default channel, folder, server password); bookmarks deleted in the account are removed.
  A local bookmark being linked keeps its own password unless the account has one. The
  account's bookmarks come first, in its order, then local ones.
- One way only: Teas never uploads (the official client's upload was not observed). The
  editor of a synced bookmark says the next sync replaces changes made in Teas.
- Signing out removes the secret and every link; synced identities and bookmarks stay as
  local ones.

**CLI.** `account login EMAIL` (password from `TEAS_MYTS_PASSWORD` or asked for without echo),
`account sync`, `account logout`, `account status`. `TEAS_MYTS_URL` points it at another
server.

**UI.** Settings → Account: sign in (e-mail, password), then the user name, "Last synced …",
Sync now, "Sync when Teas starts" (on by default) and Sign out (asks first). The start screen
shows the sync state above the bookmarks with Sync now (or, with no bookmarks yet, an offer to
sign in), groups bookmarks by folder (those in none first) and marks synced ones with a cloud;
synced identities carry a "myTeamSpeak" tag in settings. Signing in and syncing run on worker
threads (network and keychain).

**Checked.** Unit tests: key derivation against Python's `hashlib.pbkdf2_hmac`, key unwrap and
item decryption with a tampered item refused, the little-endian counter carrying into byte 1,
folders, ports and order; the sync rules (linking by key and address, updates written only
when something changed, removals, unlinking, passwords, sign-out); and end to end against a
fake myTeamSpeak server over HTTP (wrong password, sign-in, session reuse, an expired session
signing in again with the stored hash, then `Account::sync` from a plain thread as the UI
calls it). Against the real server: `account login` with a made-up address gets "the e-mail
address or password is wrong", so the framing and the reply are understood. Pictures of the
start screen with synced bookmarks and folders, the account page signed in and out, and the
phone layout; `cargo check` for `aarch64-apple-ios`. **Not yet checked:** signing in to a real
account and decrypting its items with Teas (the derivation and ciphers match the captured
values in `docs/myteamspeak-api`, but only the owner's account can confirm it end to end),
and the start-up sync in the running app.

## Channel administration and own profile (15 November 2026)

**Client.** `Action::CreateChannel { parent, after, properties }`,
`Action::EditChannel { channel, properties }`, `Action::DeleteChannel { channel, force }`,
`Action::SetDescription` and `Action::SetAvatar(Option<image>)`.
[`ChannelProperties`](../crates/teas-client/src/action.rs) holds name, topic, description,
password, lifetime, default flag, user limit, voice quality and needed talk power, each
optional; `changes_from` keeps only what differs from the channel as it is, since servers
refuse an edit that "renames" a channel to its own name. [`admin.rs`](../crates/teas-client/src/admin.rs)
turns them into `channelcreate` and `channeledit`: channel passwords go as base64 of their
SHA-1 (as the official client sends them; ServerQuery takes plain text), the lifetime as the
two permanent and semi-permanent flags, an unlimited user limit as its own flag. Things the
server does on its own: a channel created without a lifetime is temporary, and creating one
moves the creator into it. The server takes no talk power in `channelcreate`, so the editor
offers it only when changing a channel.

The description is `clientedit` on our own client. An avatar is uploaded as `/avatar` to
channel 0 (the server stores it under the uid-derived name), then `clientupdate
client_flag_avatar=<MD5 of the file, hex>` tells others. Removing it clears the hash only:
the server refuses `ftdeletefile` outside channels ("convert error", for ServerQuery as well),
and the next upload replaces the file.

**CLI.** `/mkch <parent id> <name>`, `/editch <channel id> <setting>=<value>` (name, topic,
description, password, `lifetime=permanent|semi|temporary`, `max=<n>|unlimited`,
`quality=0..10`, `talkpower=<n>`, `default`), `/rmch <channel id> [force]`, `/desc <text>`,
`/avatar <file>|none`.

**End to end.** [`scripts/e2e-admin.sh`](../scripts/e2e-admin.sh): Mod (made Server Admin)
creates "e2e room" (temporary, as the server decides), makes it permanent and sets topic,
BBCode description, password and a limit of 3, all checked through ServerQuery; Vic is
refused with a wrong password and gets in with the right one; deleting without force fails
with "ChannelNotEmpty" while Vic is inside, with force Vic lands in the default channel;
Mod's description arrives; the avatar's file and MD5 are on the server; removing it clears
the hash. PASS.

**UI.** The tree's context menu gains Create Sub-channel…, Create Channel…, Edit Channel…
and Delete Channel… (also on spacers, which were left without a menu before), and on our own
row Edit Description…, Choose Avatar… (desktop) and Remove Avatar. The tree header has a +
for a top-level channel. The details panel offers the same as buttons (Edit, Sub-channel,
Delete for channels; description and avatar for ourselves; New channel with nothing selected
on phones). The channel editor ([`channel.slint`](../crates/teas-ui/ui/channel.slint)) has
name, topic, a multi-line description (fetched from the server when not known yet; the field
waits with "Loading…"), lifetime with a line on what it means, password (with Remove the
password when there is one), user limit, talk power, voice quality and the default flag
(which can be moved to a channel, not taken away). New channels default to Temporary, which
most users may create, at quality 6, sorted after the last sibling. Deleting asks first and
names how many users are moved and how many sub-channels go with it; it forces only then.
Avatars are chosen with the native dialog (PNG or JPEG); images over 300×300 or 200 KB are
scaled to fit 300×300 (JPEG, or PNG with transparency) on a worker thread. The prompt sheet
builds its text field and choice only when asked for, so a plain question has no gap.
Failures show in the chat like the moderation ones ("Could not create the channel: you do not
have the permission on this server.").

**Checked.** Unit tests: password and avatar hashes against `openssl`/`md5`, only changes
sent, the flags of create and edit parts, editor fields to properties, avatar scaling. The
end-to-end script above. Pictures of the demo (`TEAS_SNAPSHOT_SELECT=channel|self` with
`TEAS_SNAPSHOT_ACTIONS=edit|subchannel|delete|description`; the new
`TEAS_SNAPSHOT_SIZE=390x844` pictures phone sizes on the Mac): the editor on desktop and
phone, the delete question, the description prompt, the own-profile buttons. The iOS target
type-checks without warnings. **Not yet checked by hand:** the editor, menus and avatar
dialog in the running app against the test server.

## Channel files and transfers (15 November 2026)

**Client.** [`files.rs`](../crates/teas-client/src/files.rs). `Action::ListFiles` answers
with `Notification::FileList` (folders first, by name); the server sends `notifyfilelist`
parts and `notifyfilelistfinished`, and an empty folder as the error "database empty result
set", which reads as an empty list. `CreateFolder`, `RenameFile` and `DeleteFile` publish
`FilesChanged` for the folder when the server agrees. Channel passwords go hashed, as for
channel edits. `Download` and `Upload` take an id from `Client::new_transfer_id`; the
server's stream is copied by a task that publishes `Notification::Transfer` (state, bytes,
speed) at most four times a second. Downloads are written to `<file>.part` and renamed when
complete. `PauseTransfer` stops the copy and keeps what arrived; `ResumeTransfer` asks again
from there (downloads seek to the size of the `.part`; uploads ask the server with
`resume`, and it says how much it has); `CancelTransfer` stops for good and deletes a
partial download. What the server does: when resuming a download it still reports the whole
file's size (not what is left); a guest may not upload or create folders on a default
server ("PermissionsClientInsufficient"); Server Admins ignore channel passwords for files.
Transfers outlive reconnects: open streams keep going, and requests the old session never
answered become "failed" and can be resumed.

**CLI.** `/ls <channel> [path]`, `/mkdir`, `/rm`, `/mv`, `/get <channel> <path> <file>`,
`/put <channel> <file> <path> [overwrite]`, `/pause`, `/resume`, `/cancel <transfer>`, and
`/chpw <password>` for the channel password; transfers print as `[transfer N] …`.

**End to end.** [`scripts/e2e-files.sh`](../scripts/e2e-files.sh): listing a channel with a
password fails without it and works with it; then, as admin, a folder is created and
listed, a 3 MB random file is uploaded and listed with its size, downloaded again (same
bytes), downloaded a second time paused mid-way and resumed from a 1 MB partial file (same
bytes, no `.part` left), renamed, a missing file is refused, and the folder is deleted.
PASS; `scripts/e2e-admin.sh` passes again too (avatar uploads share the stream handling).

**UI.** [`files.slint`](../crates/teas-ui/ui/files.slint): Browse Files… in the channel's
context menu and a Files button in its details open a sheet (full screen on phones) with two
tabs. Files: a path bar (up, folders as crumbs), refresh, New folder, Upload… (desktop file
dialog, several files), and rows with icon, size, date and buttons to download, rename and
delete (the delete question says a folder goes with everything in it). Clicking a folder
opens it, double-clicking a file downloads it; files dropped on the sheet upload into the
folder shown, files dropped on the chat into the top of our own channel (until now the drop
only said "arrives in phase 4"). Channels with a password ask for it first and remember it
for the session; a wrong one asks again. Transfers: newest first, with a progress bar,
"17 MB of 48 MB · 6.4 MB/s", "Paused at 33 %", "Failed: the file is not there any more", or
where a finished download is; pause, resume and cancel, and Clear finished. While something
runs, the status bar shows "map-pack-v3.zip · 35 %" (or "2 transfers · 40 %") and opens the
list. Downloads go to the Downloads folder (on iOS the app's Documents) under a free name
(`name (2).ext`); uploads take a free name in the folder too, so nothing is overwritten. A
finished download raises a system notification. New icons (file, download, upload, trash,
pencil, pause, play, new folder, up) are drawn after Lucide like the others.

**Checked.** Unit tests: paths and names, folder order, download resume and rename from a
`.part`, pause keeping and cancel deleting the part, upload from an offset (all against a
local TCP pair), sizes, free names, transfer rows. The end-to-end script above. Pictures of
the demo (`TEAS_SNAPSHOT_ACTIONS=files` and `transfers`, which adds sample transfers in
every state) on desktop and phone sizes, and of the live app listing the test server's
files. iOS type-checks. **Not yet checked by hand:** clicking a download, upload, rename and
delete in the running app, dropping files from Finder, and transfers of large files over a
real network.

## Icons and avatars in the tree (15 November 2026)

**Client.** Channels, clients, server and channel groups and the server carry their icon id
(`icon`), groups also their `namemode`. `Action::FetchIcon` downloads `/icon_<id>` from the
server's file store and answers with `Notification::Icon`. Ids below 1000 are not on the
server: TeamSpeak's default groups use 100 (Channel Admin), 200 (Operator), 300 (Server
Admin), 500 (Admin Server Query) and 600 (Voice), and clients draw those themselves.
Avatars and icons now go through one queue ([`media.rs`](../crates/teas-client/src/media.rs)):
each picture is asked for once per session and at most three downloads run at a time, so a
full tree does not use up the server's transfer slots. A channel's icon is set through its
`i_icon_id` permission; `channel_icon_id` follows from it.

**UI.** [`icons.rs`](../crates/teas-ui/src/icons.rs). Tree rows show the avatar picture once
it arrived (initials until then), the channel's icon after its name, and up to four badges
after a client's name: their server groups with icons in sort order, their channel group,
and an icon set for the client. Server icons are drawn as they are; for the ids below 1000
Teas has its own line drawings (star, wrench, shield, terminal, microphone), tinted per group.
The details panel's group badges carry the same icons. Groups with a name mode put their name
before or after members' names (`[Clan] Ann`). Pictures are asked for the rows in view after
every tree refresh; arriving pictures redraw the tree once they stop coming for 120 ms.
Icons are cached per server (ids mean nothing elsewhere), avatars by hash for all tabs. The
demo has icons on groups, generated "server" icons on some channels and a group, and avatars.

**Checked.** Unit tests: badge order (server groups by sort id, channel group, client icon),
built-in icons drawn without downloads, wanted ids, name modes, icon paths. Live against the
test server: a 16 px icon uploaded as `/icon_1234567` and put on "Talk" through `i_icon_id`
shows in the tree; a Server Admin who is Channel Admin shows the shield and the star; an
avatar set with `/avatar` shows in the tree. `scripts/e2e-files.sh` passes again (downloads
pass the picture queue first). Pictures of the demo. iOS type-checks. Note for live checks:
`TEAS_SECRETS=file` keeps a test data folder's identity out of the keychain, so a rebuilt
binary does not wait on a keychain prompt.

## Link previews and privacy (15 November 2026)

**Client.** [`preview.rs`](../crates/teas-client/src/preview.rs): `Action::FetchLinkPreview`
answers with `Notification::LinkPreview`: a page's title, description, site name and
picture (Open Graph, then Twitter cards, then `<title>` and the plain description), or the
picture itself when the link points at one (PNG, JPEG, GIF, WebP). Limits: http(s) only,
10 s, pages read up to `</head>` and at most 512 KB, pictures up to 4 MB, five redirects.
Addresses on this device or a private network are never fetched (loopback, private,
link-local, carrier-grade NAT, unique-local IPv6, `localhost`, `.local`); every redirect is
checked again after resolving its host, so a link in a chat cannot make Teas talk to a
router or a local service. The user agent is a plain "Teas link preview". CLI:
`teas-cli preview <url>`.

**UI.** Messages are scanned for links (`[url]`, `[url=…]`, bare addresses; not code or
`[img]`), at most two per message. When previews are on and a message comes into view, its
links are asked for once; when one arrives, a card row is added under every message with that
link (site, title, three lines of description, the page's picture on the right; clicking
opens the link), and a link that is a picture shows it inline instead. `[img]` pictures from
the web now load too (until now only the demo's did), fitted into 320 × 240 at their own
aspect ratio and clickable. Links with nothing to show add nothing.

Settings gain a **Privacy** page: "Show link previews" (off by default; the hint says the
sites see your address and local addresses are never loaded), "Keep message history" (moved
from General) and "Delete history…", which asks first and then deletes every stored message
with its search index (`Database::delete_all_messages`, then `VACUUM`). Host banners are not
covered by the switch: like the official client, Teas shows the banner a server sets.

**Checked.** Unit tests: head parsing (Open Graph first, fallbacks, entities, long text cut),
local addresses and hosts refused, link extraction, preview rows (nothing fetched while off,
each link once, the card ends its message, nothing for links without a preview, hidden when
turned off, new messages with a known link get the card at once), deleting the history.
`teas-cli preview` against rust-lang.org and GitHub (title, description, picture), a direct
`.jpg` (the picture), and `localhost` and `192.168.1.1` (refused). Live: a message with two
links sent on the test server shows both cards in the app, and an `[img]` from the web shows
scaled. Pictures of the demo chat and the Privacy page. iOS type-checks. **Not yet checked by
hand:** clicking cards, the delete question, and turning the switch while chats are open.

## Command palette (15 November 2026)

[`palette.rs`](../crates/teas-ui/src/palette.rs), [`palette.slint`](../crates/teas-ui/ui/palette.slint).
⌘K (Ctrl+K elsewhere), the search button in the toolbar, or on phones the search button in
the header opens one list of everything: actions (mute, sound, away, stop whispering,
browse this channel's files, create a channel, edit my description, disconnect, show
transfers, connect to a server), each settings page, "Join …" for every channel, "Message …"
for every user, the other chats and server tabs, and "Connect to …" for every bookmark
(also from the start screen). Actions show their shortcut. Typing narrows the list:
every typed character must continue the previous match or start a word (a capital or a
digit counts as a start; the first character may sit inside a word, for less), so `jo ar`
finds "Join Area 1" and `mm` "Mute microphone", while `mute` does not match letters strewn
over "Message Uma". Runs and word starts score most; equal scores keep the list's own order
(actions, then channels, users, chats, tabs, bookmarks); hidden keywords help too
(`deafen` finds "Turn sound off", an address finds its bookmark). Arrows or Tab move,
Return runs, Escape or a click outside closes; the chosen row stays in view. Commands run
through the same callbacks as the buttons, so they behave the same.

**Checked.** Unit tests for the matching and the order. Pictures of the demo: the whole list,
`jo ar` (channels), and `mute` on a phone (only "Mute microphone"). iOS type-checks.
**Not yet checked by hand:** the keyboard in the running app (⌘K from the message field,
arrows, Return).

## Sound packs and spoken notifications (15 November 2026)

Every event can play a sound, be spoken, or stay quiet, as the chosen pack says. Events
carry the names TeamSpeak 3 sound packs use (`OTHER_RECEIVED_POKE`,
`CLIENT_SWITCHED_TO_CURRENT_CHANNEL_APPEARS` …; "current channel" is ours, "appears" and
"disappears" mean coming from or going to a channel we cannot see), so TeamSpeak's own
`settings.ini` packs work as they are.

**Client.** [`sound_event.rs`](../crates/teas-client/src/sound_event.rs) names book events
next to the server-chat lines: clients connecting, leaving, losing the connection,
switching, being moved, kicked or banned (relative to our channel), our own switches,
moves, kicks and bans, channels created or deleted (not those listed while connecting);
the connection adds connected, disconnected and connection lost, and chat messages
(received and sent, per kind) and pokes. They arrive as `Notification::Sound` with the
client, channel and server names for spoken lines.

**Audio.** [`cue.rs`](../crates/teas-audio/src/cue.rs) decodes WAV (`hound`) and Ogg Vorbis
(`lewton`), any channel count and rate, to stereo 48 kHz (linear resampling; at most 12 s),
and makes Teas's own sounds: eight short sine chimes (up, down, pop, poke, alert, click,
done, whisper) computed in code, so they carry no one else's licence. The mixer plays up
to four sounds over the voices, also while the speakers are muted (muting is about voices,
and "sound muted" is itself a notification). [`speech.rs`](../crates/teas-audio/src/speech.rs)
speaks with AVSpeechSynthesizer on macOS and iOS (queued), `spd-say` or `espeak-ng` on
Linux and System.Speech through PowerShell on Windows (no build-time dependencies; silent
when the tool is missing; the last two are compile-checked by CI only).

**Packs.** [`sound_packs.rs`](../crates/teas-ui/src/sound_packs.rs):
- Teas's own: "Teas sounds" (the default), "Teas speech" (spoken lines written for Teas,
  with `${clientname}`, `${channelname}`, `${servername}`), "Off". Busy events (channel and
  server messages) stay quiet in both.
- TeamSpeak 3 packs: `[info] name` and `[soundfiles]` with `play("file.wav")`,
  `say("text")` or nothing per event; `${clientType}` in file names is `neutral` (Teas has
  no contacts). Found in the installed client (macOS `/Applications/TeamSpeak 3
  Client.app/…/sound`, Windows `Program Files`, Linux `/opt/teamspeak3-client`) and the
  user's TeamSpeak folder; Teas ships none of them, it only reads what is installed.
- freedesktop.org sound themes (the open Sound Theme Specification): `index.theme` with
  `Directories`, `Inherits` and stereo profiles, files `.oga`, `.ogg`, `.wav` or
  `.disabled` (silent on purpose), names shortened at dashes when missing, as the spec
  says. Teas looks up names of the Sound Naming Specification (`service-login`,
  `service-logout`, `message-new-instant`, `phone-incoming-call`, `bell`, `complete`,
  `dialog-warning`, `dialog-error` …) and names of its own a theme may add:
  `teas-client-joined`, `teas-client-left`, `teas-poke`, `teas-kicked`, `teas-muted`,
  `teas-unmuted`. Found in `~/.local/share/sounds` and the `XDG_DATA_DIRS` on Linux.
- Any folder holding either kind (Choose folder…, desktop), and the `sounds` folder next
  to Teas's settings file for packs put there by hand.

**UI.** [`sounds_ui.rs`](../crates/teas-ui/src/sounds_ui.rs). Settings → Notifications →
Sounds: the pack (Teas's and every pack found, with its kind), volume, Test (a poke as the
pack has it), Choose folder…, and "Play for" with a switch per kind of event (switching
one switches its partners: mute and unmute, joins and moves into the channel …). Packs load
on a worker thread. Events of every tab sound; the same event again within 400 ms, or more
than five in three seconds, stay quiet, so a burst of joins after a server restart is one
sound. Teas adds its own: microphone and sound muted or on, away and back, transfers done
or failed, and refusals (insufficient permissions or an error).

**Checked.** Unit tests: decoding (mono 44.1 kHz WAV to stereo 48 kHz keeps the length,
stereo keeps its sides, other data refused), Teas's sounds short and unclipped, the mixer
plays a sound once over muted voices, TeamSpeak packs (play, say, empty, missing files,
`${clientType}`), sound themes (fallback at dashes, inheritance, `.disabled`), lines filled
in, the burst limit; replay tests: the recorded sessions raise the expected events
(connect, join, switches, messages, poke, moved, kicked, banned, connection lost; no
"created" for channels listed at connect). The packs of the installed TeamSpeak 3 client
load (female and male: 69 sounds each in about 60 ms; its speech pack: 86 lines). Picture
of the settings page. iOS type-checks. **Not yet checked by hand:** listening to the
sounds and the speech in the running app, and the speech fallbacks on Linux and Windows.

## Audio devices at their own rate (15 November 2026)

Found while listening to the sounds: with AirPods Max as microphone and speakers Teas could
not open audio at all ("Sample rate update timed out"). A Bluetooth headset with its
microphone in use runs at 16 or 24 kHz; the engine asked for 48 kHz, cpal then sets the
device's nominal rate (for every app on the Mac) and waits for it, and the AirPods never
switch. Now [`engine.rs`](../crates/teas-audio/src/engine.rs) opens each device at the rate
and channel count it runs at, and [`resample.rs`](../crates/teas-audio/src/resample.rs)
converts: playback is mixed in 10 ms blocks at 48 kHz stereo, converted to the device's
rate and mapped to its channels (mono averaged, extra channels silent); the microphone is
mixed to mono and converted to 48 kHz before Opus. Linear interpolation, carried across
blocks so block sizes do not matter. A device at 48 kHz stereo keeps the direct path.

A device can also change its rate while open: AirPods leave headset mode (24 → 48 kHz) when
no app uses their microphone any more, and enter it when one does. cpal then ends the stream
("Device sample rate changed", `StreamInvalidated`); a device that goes away ends it too
(`DeviceNotAvailable`). The stream's error callback now asks the engine thread to open the
streams again: it waits 400 ms for the system to finish switching, takes a burst of changes
as one, and opens output and microphone at their new format (falling back to the system
default if the chosen device is gone), five tries a second apart. The mixer and its queued
voices and sounds carry on.

**Checked.** Unit tests: 48 → 48 unchanged, 24 → 48 kHz gives the same in blocks of 37 as in
one block and keeps a 440 Hz tone, 48 ↔ 44.1, 48 → 24, 16 → 48 and 48 → 96 kHz keep length
and level, channel mapping. On this Mac: AirPods Max as both microphone and speakers open
at 24 kHz (they failed before), and AirPods Max output at 24 kHz with a Shure MV7 at 48 kHz.
With Teas playing on the AirPods, another client took and released their microphone: Teas
followed 48 → 24 → 48 kHz, each time open again about half a second after the switch (this
is what broke when the owner switched microphones during a test).
**Not yet checked:** how voice sounds through a converted device in a real conversation.

## Groups, permissions and others' descriptions (15 November 2026)

Asked for after the sounds: only our own description could be changed, there was no way to
put users in groups or manage groups, and no permission editor. The plan had the editor as
"later"; it is in now.

**Client.** [`permissions.rs`](../crates/teas-client/src/permissions.rs).
`Action::SetDescription` takes a `client` (`None` for our own). `ListPermissionDefinitions`
asks for the server's `permissionlist` once per session: the server sends where each section
ends, then names and descriptions in order without their ids, the first being 1 (checked
against ServerQuery's `permidgetbyname`). Permissions are sent by number, so Teas works with
what each server version has. `ListPermissions` for a `PermissionTarget` (server group,
channel group, channel, user, user in a channel) collects the list's parts until the answer
to the request and publishes `Notification::Permissions` (an empty list is TeamSpeak's
"database empty result set"). `SetPermission` and `RemovePermission` list again after the
change. A grant (TeamSpeak's power needed to change a permission) is the permission's id
plus 0x8000 (`GRANT`). Negate is for server groups only, skip for server groups and users,
as the commands allow. `ListGroupMembers` (`servergroupclientlist -names`;
`channelgroupclientlist`, whose members come without names, which are then asked for one by
one, at most 100), `CreateGroup` (empty, or a copy of another group's permissions),
`RenameGroup`, `DeleteGroup`, `AddToServerGroup`, `RemoveFromServerGroup` and
`SetChannelGroup`. The library's book only ever adds groups, so groups we delete are
remembered and left out of the state; a group someone else deletes stays until reconnecting.
`GroupInfo` gains the group's use (regular, template, query), whether it is permanent and
the powers it needs; `ServerInfo` the default server and channel groups.

**CLI.** `/cdesc <client id> <text>`, `/clients` (ids, database ids, groups), `/groups`,
`/members sg|cg <id>`, `/mkgroup`, `/cpgroup`, `/rngroup`, `/rmgroup`, `/sgadd`, `/sgdel`,
`/setcg`, `/permdefs`, `/perms <target>`, `/setperm <target> <permission> <value> [negated]
[skip] [grant]`, `/delperm`; targets `sg:<id>`, `cg:<id>`, `ch:<id>`, `cl:<database id>`,
`cc:<channel id>:<database id>`, permissions by number or (after `/permdefs`) by name.

**End to end.** [`scripts/e2e-permissions.sh`](../scripts/e2e-permissions.sh): Mod (made
Server Admin) lists the permissions; sets a value with negate and skip, a grant and a
boolean on the Normal group, and removes them; sets and removes permissions on the Channel
Admin group, a channel, Vic, and Vic in a channel; creates, renames and copies server groups
(the copy has Normal's permissions), adds Vic to one and removes Vic, deletes both (and Teas
no longer lists them); creates a channel group, gives it to Vic in their channel, deletes it
with force; and changes Vic's description. Each step is checked through ServerQuery. PASS.

**UI.** [`groups.slint`](../crates/teas-ui/ui/groups.slint),
[`groups_ui.rs`](../crates/teas-ui/src/groups_ui.rs). The details of another user gain
Groups, Permissions and Description; our own My groups and My permissions; channels
Permissions; the server overview Groups and permissions (also in the command palette). The
tree's menu has the same: Edit Description…, Groups… and Permissions… on users, Permissions…
on channels.
- *A user's groups*: switches for the server groups (not the default group, which users have
  when they have no other) and a choice of channel group in their channel.
- *Groups*: server and channel groups as tabs, the list in TeamSpeak's order (sort id, then
  id) with the default and temporary ones marked; the selected group's Permissions, Rename,
  Delete (asks first; members lose it), its members with a remove button (for a channel
  group that gives the default channel group back), Add member (users online now) and New
  group (empty or copying another's permissions). The default group lists nobody: the server
  refuses ("access to default group is forbidden"), so it says why instead. Phones show the
  list, then the group.
- *Permissions*: search over names and descriptions, All to show permissions not set here,
  sections by name (server instance, virtual server, channels, groups, clients, file
  transfer); switches for `b_` permissions, number fields for the others (applied on Enter
  or leaving the field; empty removes), Negate and Skip where the target has them, Grant,
  and remove. Users get two tabs: on the server and in their channel. Phones put the
  controls under the name.
Changes apply at once; refusals show in the chat as before. The demo has its own groups and
a few real permissions to try.

**Checked.** Unit tests: categories, what targets allow, the `-names` flag, editor rows
(sections, grants on their permission's row, search over descriptions, All). The script
above, and `scripts/e2e-admin.sh` still passes. Pictures of the demo (desktop and phone: a
user's groups, the group manager, channel groups, the permission editor with All) and of the
live app against the test server as Server Admin (the group list and the Guest group's real
permissions). iOS type-checks. **Not yet checked by hand:** clicking switches, fields and
prompts in the running app.

## Screen sharing through Screego, step 1 (15 November 2026)

Not in section 5; asked for by the owner. Teas does not send or show video itself yet: it
uses a [Screego](https://screego.net) server set in Settings → General → Screen sharing.

**Client.** `screen_share` (headless): every channel has one Screego room, named
`teas-` plus 16 hex characters of SHA-256 over the server's unique id and the channel id,
so everyone sharing in a channel lands in the same room and the link tells nothing about
the server. Links, the channel announcement and the private invitation are plain `[URL]`
BBCode, so other clients get a working link. `Sharing` follows the server state: people
who come into the channel get the invitation once (by unique id, so leaving and coming
back does not repeat it; query clients get none); leaving the channel ends the share.

**UI.** "Share screen" in the status bar (desktop only; phone browsers cannot share a
screen) and in the command palette, shown when a server is set and we are in a channel. It
opens `?room=…&create=true&closeOnOwnerLeave=false` in the browser (Screego creates the
room, or joins it when someone else already shares, and uses the browser's Screego login
for TURN), posts the announcement in the channel and starts inviting newcomers, also from
background tabs. Clicking it again stops the invitations; the stream itself ends in the
browser. Any link to a `teas-` room on any Screego server shows a card under its message
("Ann is sharing their screen", the host, Watch), and is not fetched for a link preview.

**Checked.** Unit tests: server addresses, room names, link recognition (other rooms,
odd characters and other schemes are no stream), invitations once per person, leaving;
the chat model puts the card after the text and before previews. Picture of the demo
(`TEAS_SNAPSHOT_OPEN=share`: someone else's card, our own, the status bar button).
**Not yet checked:** a real share against a Screego server with two TeamSpeak clients.

**Next.** Step 2 (below). Step 3: share from Teas (screen capture and encoding, macOS
first).

## Screen sharing, step 2: watching inside Teas (16 November 2026)

**`teas-screen`** (new crate, headless): Screego's WebSocket protocol (`signal`, checked
against Screego 1.12's source), WebRTC with [webrtc-rs](https://webrtc.rs) 0.21 and H.264
with openh264 0.9 (built from source). `watch(link)` joins the room like a browser does:
for every person sharing, the server opens a session; Teas answers their offer, trades ICE
candidates (STUN and TURN servers come from Screego per session), puts RTP packets back in
order (`SampleBuilder`, NACK through the default interceptors) and decodes on a thread of its
own. It asks for a key frame at the start, after lost packets and when a picture does not
decode (at most every 0.8 s). Only H.264 is offered in the answer (constrained baseline,
baseline, main, high, constrained high; packetization mode 1, no RTX), so browsers send
that; every browser can. `share_test_pattern` is the other side, encoding moving colour
bars, so all of this can be tested without a browser; it is also the start of step 3.
The WebSocket uses rustls with aws-lc-rs and the system's verifier, as reqwest does.

**UI.** Clicking a stream card (or its link) opens the viewer over the window instead of
the browser: the picture fitted to the window, a chip per person when several share, "Open
in browser" and Close (Esc). Decoded pictures go to the UI thread newest-first: a picture
that arrives while the previous one is still waiting replaces it. The last picture of each
screen is kept, so switching between people shows one at once. Messages say what is going
on: connecting, nobody sharing, waiting for the first picture, someone stopped; after 12 s
without a picture it suggests the browser.

**CLI.** `teas-cli screen-watch <link> [--seconds N] [--save last.ppm]` and
`teas-cli screen-share <link> [--mode local|stun|turn]`.

**Checked.** Unit tests: room links to WebSocket addresses, the JSON of every message we
send and some we receive. [`scripts/e2e-screen.sh`](../scripts/e2e-screen.sh) against the
owner's Screego server (both ends on this Mac, STUN room): 149 pictures in 10 s from a
15 fps source, 640×360, the saved picture exact. A picture of the app watching a live test
share (`TEAS_SNAPSHOT_OPEN=watch:<link>`). The owner shared a whole Retina screen from
Chrome into a room on that server and `screen-watch` decoded it: 3420×2354, 228 pictures in
15 s, the saved picture sharp and right. macOS build; the iOS simulator build still
type-checks. **Not yet checked:** Firefox and Safari as the sharing browser, watching
between two different networks (TURN), and the viewer in the app with a browser share.

**Limits.**
- Desktop only. webrtc-rs needs nix 0.31, which uses Apple constants that libc 0.2.191
  defines for macOS only, so it does not build for iOS; phones get a `watch` that says so.
  Report upstream (nix or webrtc-rs) and drop the gate once a fix is out.
- H.264 only: a browser that offers no H.264 (rare; Firefox without its OpenH264 plugin)
  gives no picture, and the viewer suggests the browser.
- openh264 is built from source. Cisco's royalty-free H.264 patent licence covers only its
  own binaries; before shipping release builds, decide whether to load Cisco's library at
  run time instead (`openh264`'s `libloading` feature, as Firefox does).
- webrtc-rs logs every failed write on virtual network interfaces (Docker, VPN) while ICE
  tries them, for about a second per connection. The default log filter keeps only errors
  from the WebRTC crates (`rtc*`, `webrtc`); `RUST_LOG` brings their warnings back.

## Screen sharing, step 3: sharing from Teas (16 November 2026)

"Share screen" now shares from Teas itself instead of opening the browser: it captures the
main display, encodes it and sends it into the channel's Screego room. The announcement,
the invitations and the Watch cards stay as in step 1. Stopping, leaving the channel,
closing the tab or losing the connection now ends the stream itself, not only the
invitations. While sharing, the status bar says how many watch ("Sharing · 2 watching").
Viewers can be browsers or Teas.

**Capture** (`teas_screen::capture`, one interface, a backend per system; the owner chose
this split):
- macOS: ScreenCaptureKit through the `screencapturekit` crate. The system scales the
  picture to at most 1920×1080 and delivers NV12 (BT.709, video range), so a Retina screen
  costs little. Reading the pixel planes needs Teas's first `#[allow(unsafe_code)]` (one
  function, `capture/macos.rs`, with its SAFETY note); the crate has no safe accessor.
  macOS asks for Screen Recording permission the first time; until it is given, sharing
  fails with a message that says where to allow it. The minimum macOS is now 12.3 (was
  12.0), the first with ScreenCaptureKit.
- Windows and Linux: xcap (Windows.Graphics.Capture or DXGI; PipeWire through the desktop
  portal on Wayland, XCB on X11). Full-size RGBA, scaled down by averaging blocks and
  converted here. **Compiled for neither yet and not run**: CI gets the Linux libraries
  (PipeWire, SPA, libclang, GBM, EGL, Wayland, XCB with RandR) in `ci.yml` and
  `package.yml`.

**Sending** (`host.rs`, `encode.rs`): one encoder thread (openh264, screen-content mode,
2.5 Mbit/s, BT.709 signalled) for all viewers, each on their own WebRTC connection. Only
the newest picture is encoded; if sending falls behind, pictures are dropped and the next
one is a key frame. ScreenCaptureKit only delivers pictures when the screen changes, so the
last one is sent again every second. New viewers get a key frame, and so do viewers who ask
for one (PLI, FIR): an interceptor passes those requests through to the track
(`peer::KeyRequestForwarder`, after webrtc-rs's `rtcp-processing` example). RTP time follows
the clock, since pictures come irregularly. The test pattern goes through the same path.

**CLI.** `teas-cli screen-sources`; `teas-cli screen-share <link> [--display ID | --window
ID] [--fps N] [--test-pattern]`.

**Checked.** Unit tests for fitting sizes, RGBA to I420 (colours, block scaling) and NV12
with row padding. `scripts/e2e-screen.sh` (now with `--test-pattern`) passes against the
owner's server through the new encoder thread: 139 pictures in 10 s. macOS (Apple silicon
and Intel) builds; the iOS simulator build type-checks (sharing is a stub there).
**Not yet checked:** capturing a real screen (needs the owner to allow Screen Recording; see
below), the share button in the app, Windows and Linux.

The owner shared a real screen from the CLI successfully.

**Limits.** No audio. The bitrate is fixed: webrtc-rs does not adapt the sender to the network, so slow
links lose pictures and recover through key frames. Rooms are created in STUN mode, which
servers in `turn` auth mode allow without a login; people behind strict NATs need TURN,
which needs a Screego login that Teas does not have yet.

To try a real screen (macOS asks for permission the first time; allow it, then run it
again):

```bash
cargo run -p teas-cli -- screen-share "https://screen.example.org/?room=teas-try" --seconds 60
```

## Screen sharing: choosing a screen or window (16 November 2026)

"Share screen" first opens a chooser: every screen, then the windows worth sharing (normal
windows on screen, with a title, at least 120×80, not Teas's own), each with a preview,
its name and its application (screens show their size). The main screen is chosen; Share,
Enter or a double click starts sharing, Esc or Cancel closes it. The list comes first
(quick, off the UI thread) and previews fill in one at a time; when the screen may not be
recorded, the chooser says so and where to allow it.

With two instances of Teas open, the chooser stayed at "Looking for screens and windows…"
(reported by the owner). Each ScreenCaptureKit request waits up to 30 s for macOS, and the
previews were taken one after another before anything was shown, so a few windows the
system does not answer for (likely the other Teas's) kept it there for minutes. Now each
preview gets 2 s (`capture::thumbnails`, on a thread of its own; a card without one shows an
icon), the log names any that ran out (`RUST_LOG=teas_screen=debug`), and if even the list
takes over 10 s the chooser says so and offers the main screen.

`teas_screen::capture` now takes a `Target` (a display or window, by the system's id) and
lists `sources(thumbnails)`:
- macOS: windows from ScreenCaptureKit, captured on their own (`SCContentFilter` with the
  window); previews through `SCScreenshotManager`, which macOS 14 added (the crate's
  `macos_14_0` feature; the bridge checks the version at run time, so 12.3 and 13 list
  without previews).
- Windows and Linux: xcap's windows; xcap streams only displays, so a window is captured
  picture by picture at the frame rate. Wayland does not let applications list windows:
  screens only there (the portal shows its own chooser). Not yet run.

**Checked.** Unit tests for shrinking RGBA and back from YUV. A picture of the chooser with
made-up sources (`TEAS_SNAPSHOT_OPEN=share-chooser`, so no real windows are captured for
it). `scripts/e2e-screen.sh` passes; macOS (both architectures) builds, iOS type-checks.
**Not yet checked:** the chooser with real screens and windows, and sharing a single window.

## First CI run of the screen sharing (16 November 2026)

- **macOS:** screencapturekit's Metal bridge (`apple-metal`) uses Metal API from the macOS
  26 SDK; the `macos-15` image defaults to Xcode 16.4. The macOS jobs (CI and Package)
  select the image's Xcode 26.3 with `DEVELOPER_DIR`. Teas still targets macOS 12.3.
- **iOS:** `teas-cli`'s screen commands used desktop-only types; they and its
  `teas-screen` dependency are now desktop only.
- **Linux:** the packages are built on Ubuntu 22.04 for an old glibc, whose PipeWire is too
  old for the `libspa` crate in xcap's Wayland capture, which xcap always includes; it
  would also make PipeWire 0.3.65+ a requirement for starting Teas at all. The owner chose
  watch-only Linux packages for now: Linux capture is `teas-screen`'s off-by-default
  `capture-linux` feature (CI checks it on Ubuntu 24.04), and builds without it hide Share
  screen (`teas_screen::CAN_SHARE`). Capturing through the desktop portal with PipeWire
  loaded at run time would lift this.

