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
| Server view | Channel and server group icons; server group names and badges; avatar images (initials so far) | Open |
| Text chat | Link preview cards and inline images from links, with a privacy toggle | Open |
| Details and administration | Richer info views (server, channel, user: groups, versions, connection) | Open |
| Details and administration | Create, edit and delete channels | Open |
| Details and administration | Edit own description and avatar | Open |
| Files | Channel file browser: list, upload, download, rename, delete, create folder | Open |
| Files | Transfer list with progress, pause and resume; drag and drop upload (the drop is wired, upload is not) | Open |
| Connecting / Application | Identities in settings (create, import, export, rename, delete, raise level); bookmark identity and default channel pickers | Open (all in `teas-client` since phase 1) |
| Application | Privacy settings (link previews, history); spoken notifications (`tts`) | Open |
| Application | Command palette | Open |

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
