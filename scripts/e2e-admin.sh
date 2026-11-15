#!/bin/bash
# End-to-end check of channel administration and the own profile against the local test
# server (scripts/test-server.sh), with headless clients:
#
#   Mod is made Server Admin through ServerQuery. Mod creates the channel "e2e room"
#   (temporary), makes it permanent, sets its topic, description, password and user limit, and checks them through ServerQuery.
#   Vic joins it with the password. Deleting it without force must fail while Vic is in it;
#   with force Vic lands in the default channel and the channel is gone. Mod then sets a
#   description and an avatar (the server must hold the file and the MD5 of it), and
#   removes the avatar again (the hash is cleared; the server keeps the file, since it
#   refuses deleting files outside channels).
#
# Needs the ServerQuery login in .local/ts3-test-server.txt.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; cleanup; rm -rf "$TMP"' EXIT
export RUST_LOG=error
PW=$(sed -n 's/.*password= *"\{0,1\}\([^", ]*\)"\{0,1\}.*/\1/p' .local/ts3-test-server.txt)
[ -n "$PW" ] || { echo "no ServerQuery login in .local/ts3-test-server.txt" >&2; exit 1; }

query() {
	{ echo "login serveradmin $PW"; echo "use 1"; printf '%s\n' "$@"; echo quit; sleep 1; } |
		docker exec -i teas-ts3 nc 127.0.0.1 10011 | tr -d '\r'
}
room_id() {
	query channellist | tr '|' '\n' | grep 'channel_name=e2e\\sroom' |
		sed -n 's/.*cid=\([0-9]*\).*/\1/p' | head -1
}
cleanup() {
	local cid
	cid=$(room_id) || true
	[ -n "$cid" ] && query "channeldelete cid=$cid force=1" >/dev/null || true
}
own_id() {
	for _ in $(seq 30); do
		id=$(sed -n "s/.*- $1[0-9]* \[\([0-9]*\)\] (you)/\1/p" "$TMP/$1.log" 2>/dev/null | head -1)
		[ -n "$id" ] && { echo "$id"; return; }
		sleep 1
	done
	echo "FAIL: $1 did not connect" >&2; cat "$TMP/$1.log" >&2; exit 1
}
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
fail() { echo "FAIL: $*"; echo "--- e2e-mod"; cat "$TMP/e2e-mod.log"; echo "--- e2e-vic"; cat "$TMP/e2e-vic.log" 2>/dev/null; exit 1; }
# Poll a command until its output matches.
until_matches() { # pattern command...
	local pattern=$1; shift
	for _ in $(seq 10); do "$@" | grep -q -- "$pattern" && return 0; sleep 1; done
	return 1
}

cleanup
start e2e-mod 3
MOD=$(own_id e2e-mod)
DBID=$(query "clientinfo clid=$MOD" | sed -n 's/.*client_database_id=\([0-9]*\).*/\1/p' | head -1)
ADMIN=$(query servergrouplist | tr '|' '\n' | grep 'name=Server\\sAdmin type=1' |
	sed -n 's/.*sgid=\([0-9]*\).*/\1/p' | head -1)
[ -n "$DBID" ] && [ -n "$ADMIN" ] || fail "could not find Mod's database id or the Server Admin group"
query "servergroupaddclient sgid=$ADMIN cldbid=$DBID" >/dev/null
DEFAULT=$(channel_of "$MOD")
sleep 1

echo "/mkch 0 e2e room" >&3
for _ in $(seq 10); do ROOM=$(room_id); [ -n "$ROOM" ] && break; sleep 1; done
[ -n "${ROOM:-}" ] || fail "the channel was not created"
query "channelinfo cid=$ROOM" | grep -q 'channel_flag_permanent=0' ||
	fail "a new channel without a lifetime should be temporary"
echo "create: ok"

echo "/editch $ROOM topic=e2e topic" >&3
echo "/editch $ROOM description=[b]e2e[/b] description" >&3
echo "/editch $ROOM password=e2e-pw" >&3
echo "/editch $ROOM lifetime=permanent" >&3
echo "/editch $ROOM max=3" >&3
info() { query "channelinfo cid=$ROOM"; }
until_matches 'channel_maxclients=3' info || fail "the user limit was not set"
INFO=$(info)
grep -q 'channel_topic=e2e\\stopic' <<<"$INFO" || fail "the topic was not set"
grep -qF 'channel_description=[b]e2e[\/b]\sdescription' <<<"$INFO" || fail "the description was not set: $INFO"
grep -q 'channel_flag_password=1' <<<"$INFO" || fail "the password was not set"
grep -q 'channel_flag_permanent=1' <<<"$INFO" || fail "the channel is not permanent"
echo "edit: ok"

start e2e-vic 4
VIC=$(own_id e2e-vic)
echo "/join $ROOM wrong" >&4
sleep 2
[ "$(channel_of "$VIC")" = "$DEFAULT" ] || fail "Vic joined with a wrong password"
echo "/join $ROOM e2e-pw" >&4
until_matches "^$ROOM\$" channel_of "$VIC" || fail "Vic could not join with the password"
echo "password: ok"

echo "/rmch $ROOM" >&3
sleep 2
[ -n "$(room_id)" ] || fail "the channel was deleted without force while Vic was in it"
grep -q 'delete the channel: ChannelNotEmpty' "$TMP/e2e-mod.log" || fail "Mod was not told that deleting failed"
echo "/rmch $ROOM force" >&3
for _ in $(seq 10); do [ -z "$(room_id)" ] && break; sleep 1; done
[ -z "$(room_id)" ] || fail "the channel was not deleted with force"
[ "$(channel_of "$VIC")" = "$DEFAULT" ] || fail "Vic is not in the default channel after the delete"
echo "delete: ok"

echo "/desc e2e about me" >&3
desc() { query "clientinfo clid=$MOD"; }
until_matches 'client_description=e2e\\sabout\\sme' desc || fail "the description was not set"
echo "description: ok"

# A 2x2 PNG.
python3 -c '
import struct, sys, zlib
def chunk(t, d): return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
raw = b"".join(b"\0" + b"\xff\x80\x00" * 2 for _ in range(2))
sys.stdout.buffer.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 2, 8, 2, 0, 0, 0))
	+ chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))' >"$TMP/avatar.png"
HASH=$(md5 -q "$TMP/avatar.png" 2>/dev/null || md5sum "$TMP/avatar.png" | cut -d' ' -f1)
echo "/avatar $TMP/avatar.png" >&3
until_matches "client_flag_avatar=$HASH" desc || fail "the avatar hash was not set"
# The avatar's file name: /avatar_ and the uid's bytes as hex shifted to a..p.
UID_=$(query "clientinfo clid=$MOD" | sed -n 's/.*client_unique_identifier=\([^ ]*\).*/\1/p' | head -1 | sed 's/\\\//\//g')
FILE=/avatar_$(printf '%s' "$UID_" | base64 -d | xxd -p | tr -d '\n' | tr '0-9a-f' 'a-p')
SIZE=$(stat -f%z "$TMP/avatar.png" 2>/dev/null || stat -c%s "$TMP/avatar.png")
fileinfo() { query "ftgetfileinfo cid=0 cpw= name=${FILE//\//\\/}"; }
fileinfo | grep -q "size=$SIZE" || fail "the server does not hold the avatar file ($FILE)"
echo "avatar: ok"

echo "/avatar none" >&3
until_matches 'client_flag_avatar ' desc || until_matches 'client_flag_avatar$' desc ||
	fail "the avatar was not removed"
echo "remove avatar: ok"

echo "/quit" >&3
echo "/quit" >&4
exec 3>&- 4>&- || true
grep -v 'delete the channel: ChannelNotEmpty' "$TMP/e2e-mod.log" | grep -q '^\[error\]\|failed:' &&
	fail "Mod got an unexpected error"
echo "PASS: create, edit, password, delete (with and without force), description and avatar"
