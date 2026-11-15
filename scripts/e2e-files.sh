#!/bin/bash
# End-to-end check of channel files against the local test server (scripts/test-server.sh),
# with a headless client made Server Admin through ServerQuery:
#
#   create a folder, upload a 3 MB file into it, list it, download it again (same bytes),
#   download it a second time paused and resumed from a partial file of 1 MB (same bytes),
#   rename, a refused download of a file that does not exist, and delete the folder. First,
#   before it is admin (Server Admins ignore channel passwords for files): listing a channel
#   with a password fails without the password and works with it.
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
locked_id() {
	query channellist | tr '|' '\n' | grep 'channel_name=e2e\\sfiles' |
		sed -n 's/.*cid=\([0-9]*\).*/\1/p' | head -1
}
cleanup() {
	local cid
	cid=$(locked_id) || true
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
fail() { echo "FAIL: $*"; echo "--- e2e-files"; cat "$TMP/e2e-files.log"; exit 1; }
# Wait until the log has a line matching the pattern (after the first $3 lines).
wait_for() { # pattern [seconds]
	for _ in $(seq "${2:-15}"); do grep -q -- "$1" "$TMP/e2e-files.log" && return 0; sleep 1; done
	return 1
}
send() { echo "$*" >&3; }

cleanup
: >"$TMP/e2e-files.log"
mkfifo "$TMP/in"
$CLI --data-dir "$TMP/c" connect 127.0.0.1 --nickname e2e-files --no-audio \
	--identity "$($CLI --data-dir "$TMP/c" identity | sed -n 's/^identity: *//p')" \
	<"$TMP/in" >"$TMP/e2e-files.log" 2>&1 &
exec 3>"$TMP/in"
ME=$(own_id e2e-files)

# Before Mod becomes admin: Server Admins ignore channel passwords for files.
query "channelcreate channel_name=e2e\\sfiles channel_password=e2e-pw channel_flag_permanent=1" >/dev/null
LOCKED=$(locked_id)
[ -n "$LOCKED" ] || fail "could not create the channel with a password"
send "/ls $LOCKED /"
wait_for "^\[files\] #$LOCKED /: [A-Za-z]" || fail "listing without the password did not fail"
send "/chpw e2e-pw"
send "/ls $LOCKED /"
wait_for "^\[files\] #$LOCKED /: 0 entries" || fail "listing with the password did not work"
echo "channel password: ok"
send "/chpw"
DBID=$(query "clientinfo clid=$ME" | sed -n 's/.*client_database_id=\([0-9]*\).*/\1/p' | head -1)
ADMIN=$(query servergrouplist | tr '|' '\n' | grep 'name=Server\\sAdmin type=1' |
	sed -n 's/.*sgid=\([0-9]*\).*/\1/p' | head -1)
query "servergroupaddclient sgid=$ADMIN cldbid=$DBID" >/dev/null
CH=$(query "clientinfo clid=$ME" | sed -n 's/^cid=\([0-9]*\) .*/\1/p' | head -1)
sleep 1

# Leftovers of an earlier run.
send "/rm $CH /e2e"
sleep 1

send "/mkdir $CH /e2e"
wait_for "\[files\] #$CH / changed" || fail "creating the folder was not confirmed"
send "/ls $CH /"
wait_for "^  e2e/" || fail "the new folder is not listed"
echo "create folder: ok"

head -c 3145728 /dev/urandom >"$TMP/big.bin"
send "/put $CH $TMP/big.bin /e2e/big.bin"
wait_for "\] /e2e/big.bin: done, 3145728 bytes" 30 || fail "the upload did not finish"
# The server may still be writing the end of the file when our side is done.
for _ in $(seq 10); do
	send "/ls $CH /e2e"
	sleep 1
	grep -q "big.bin (3145728 bytes)" "$TMP/e2e-files.log" && break
done
grep -q "big.bin (3145728 bytes)" "$TMP/e2e-files.log" || fail "the uploaded file is not listed with its size"
echo "upload: ok"

send "/get $CH /e2e/big.bin $TMP/copy.bin"
for _ in $(seq 30); do [ -f "$TMP/copy.bin" ] && break; sleep 1; done
wait_for "\] /e2e/big.bin: done" || fail "the download did not finish"
cmp -s "$TMP/big.bin" "$TMP/copy.bin" || fail "the download differs from the upload"
echo "download: ok"

# Pause a download right away, give it a partial file of 1 MB and resume: the rest must
# come from the server from there on.
lines=$(($(wc -l <"$TMP/e2e-files.log") + 1))
send "/get $CH /e2e/big.bin $TMP/resumed.bin"
wait_for "/e2e/big.bin: waiting" || fail "the second download did not start"
ID=$(tail -n +"$lines" "$TMP/e2e-files.log" | sed -n 's/^\[transfer \([0-9]*\)\] \/e2e\/big.bin: waiting.*/\1/p' | head -1)
send "/pause $ID"
for _ in $(seq 15); do
	tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^\[transfer $ID\] .*\(paused\|done\)" && break
	sleep 1
done
if tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^\[transfer $ID\] .*done"; then
	fail "the download finished before it could be paused"
fi
head -c 1048576 "$TMP/big.bin" >"$TMP/resumed.bin.part"
send "/resume $ID"
for _ in $(seq 30); do
	tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^\[transfer $ID\] .*\(done\|failed\)" && break
	sleep 1
done
tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^\[transfer $ID\] /e2e/big.bin: done, 3145728 bytes" ||
	fail "the resumed download did not finish with the full size"
cmp -s "$TMP/big.bin" "$TMP/resumed.bin" || fail "the resumed download differs"
[ ! -e "$TMP/resumed.bin.part" ] || fail "the partial file is left over"
echo "pause and resume: ok"

send "/mv $CH /e2e/big.bin /e2e/renamed.bin"
wait_for "\[files\] #$CH /e2e changed" || fail "renaming was not confirmed"
lines=$(($(wc -l <"$TMP/e2e-files.log") + 1))
send "/ls $CH /e2e"
for _ in $(seq 10); do tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "renamed.bin" && break; sleep 1; done
tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "renamed.bin (3145728 bytes)" || fail "the renamed file is not listed"
echo "rename: ok"

send "/get $CH /e2e/missing.bin $TMP/missing.bin"
wait_for "/e2e/missing.bin: failed" || fail "downloading a missing file did not fail"
echo "missing file: ok"

send "/rm $CH /e2e"
lines=$(($(wc -l <"$TMP/e2e-files.log") + 1))
sleep 1
send "/ls $CH /"
for _ in $(seq 10); do tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^\[files\] #$CH /:" && break; sleep 1; done
tail -n +"$lines" "$TMP/e2e-files.log" | grep -q "^  e2e/" && fail "the folder is still there"
echo "delete: ok"


send "/quit"
exec 3>&-
echo "PASS: channel password, folders, upload, download, pause and resume, rename, delete"
