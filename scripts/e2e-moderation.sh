#!/bin/bash
# End-to-end check of the moderation actions against the local test server
# (scripts/test-server.sh), with headless clients:
#
#   Mod is made Server Admin through ServerQuery. Vic joins "Talk". Mod pokes Vic, kicks Vic
#   from the channel (Vic must land in the default channel), kicks Vic from the server (Vic
#   must see the reason). Vic comes back and Mod bans Vic for one minute (Vic must see the
#   ban); the ban is lifted again right away, since it also covers our address.
#
# Needs the channel "Talk" (created by scripts/record-sessions.sh) and the ServerQuery login
# in .local/ts3-test-server.txt.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; lift_bans; rm -rf "$TMP"' EXIT
export RUST_LOG=error
PW=$(sed -n 's/.*password= *"\{0,1\}\([^", ]*\)"\{0,1\}.*/\1/p' .local/ts3-test-server.txt)
[ -n "$PW" ] || { echo "no ServerQuery login in .local/ts3-test-server.txt" >&2; exit 1; }

# ServerQuery from inside the container, where it comes from the allow-listed 127.0.0.1.
query() {
	{ echo "login serveradmin $PW"; echo "use 1"; printf '%s\n' "$@"; echo quit; sleep 1; } |
		docker exec -i teas-ts3 nc 127.0.0.1 10011 | tr -d '\r'
}
lift_bans() {
	local dels
	dels=$(query banlist | tr '|' '\n' | grep 'reason=e2e\\sban' |
		sed -n 's/.*banid=\([0-9]*\).*/bandel banid=\1/p') || true
	[ -n "$dels" ] && query $dels >/dev/null || true
}
own_id() {
	for _ in $(seq 30); do
		id=$(sed -n "s/.*- $1 \[\([0-9]*\)\] (you)/\1/p" "$TMP/$1.log" 2>/dev/null | head -1)
		[ -n "$id" ] && { echo "$id"; return; }
		sleep 1
	done
	echo "FAIL: $1 did not connect" >&2; cat "$TMP/$1.log" >&2; exit 1
}
# Start client $1 reading commands from fd $2; extra arguments go to `connect`.
start() {
	local name=$1 fd=$2; shift 2
	: >"$TMP/$name.log"
	[ -p "$TMP/$name.in" ] || mkfifo "$TMP/$name.in"
	$CLI --data-dir "$TMP/$name" connect 127.0.0.1 --nickname "$name" --no-audio \
		--identity "$($CLI --data-dir "$TMP/$name" identity | sed -n 's/^identity: *//p')" \
		"$@" <"$TMP/$name.in" >"$TMP/$name.log" 2>&1 &
	eval "exec $fd> \"$TMP/$name.in\""
}
channel_of() { query "clientinfo clid=$1" | sed -n 's/^cid=\([0-9]*\) .*/\1/p' | head -1; }
fail() { echo "FAIL: $*"; echo "--- e2e-mod"; cat "$TMP/e2e-mod.log"; echo "--- e2e-vic"; cat "$TMP/e2e-vic.log"; exit 1; }
wait_for() { # file pattern
	for _ in $(seq 10); do grep -q "$2" "$1" && return 0; sleep 1; done
	return 1
}

lift_bans
start e2e-mod 3
MOD=$(own_id e2e-mod)
DBID=$(query "clientinfo clid=$MOD" | sed -n 's/.*client_database_id=\([0-9]*\).*/\1/p' | head -1)
ADMIN=$(query servergrouplist | tr '|' '\n' | grep 'name=Server\\sAdmin type=1' |
	sed -n 's/.*sgid=\([0-9]*\).*/\1/p' | head -1)
[ -n "$DBID" ] && [ -n "$ADMIN" ] || fail "could not find Mod's database id or the Server Admin group"
query "servergroupaddclient sgid=$ADMIN cldbid=$DBID" >/dev/null
sleep 1

start e2e-vic 4 --channel Talk
VIC=$(own_id e2e-vic)
TALK=$(channel_of "$VIC")
DEFAULT=$(channel_of "$MOD")
[ "$TALK" != "$DEFAULT" ] || fail "Vic did not join Talk"

echo "/poke $VIC e2e poke" >&3
wait_for "$TMP/e2e-vic.log" '\[poke\] e2e-mod: e2e poke' || fail "Vic did not get the poke"
echo "poke: ok"

echo "/kickch $VIC e2e channel kick" >&3
sleep 2
[ "$(channel_of "$VIC")" = "$DEFAULT" ] || fail "Vic is not in the default channel after the channel kick"
echo "kick from channel: ok"

echo "/kick $VIC e2e server kick" >&3
wait_for "$TMP/e2e-vic.log" 'kicked from the server by e2e-mod: e2e server kick' ||
	fail "Vic did not see the server kick"
echo "kick from server: ok"
echo "/quit" >&4 || true
exec 4>&-
sleep 1

start e2e-vic 4
VIC=$(own_id e2e-vic)
echo "/ban $VIC 1 e2e ban" >&3
wait_for "$TMP/e2e-vic.log" 'banned from the server by e2e-mod: e2e ban' ||
	fail "Vic did not see the ban"
query banlist | tr '|' '\n' | grep -q 'reason=e2e\\sban' || fail "the ban is not in the ban list"
echo "ban: ok"
lift_bans

echo "/quit" >&3
exec 3>&- 4>&- || true
grep -q '^\[error\]\|failed:' "$TMP/e2e-mod.log" && fail "Mod got an error"
echo "PASS: poke, kick from channel, kick from server and ban all reached Vic"
