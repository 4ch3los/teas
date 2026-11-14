#!/bin/bash
# End-to-end whisper check against the local test server (scripts/test-server.sh), with
# headless clients and a generated tone instead of a microphone:
#
#   Ben listens in Talk. Ann sends a 440 Hz tone in the default channel and whispers to Ben.
#   Cid listens in Ann's channel: first while she whispers (must hear nothing), then after
#   `/whisper off` (must hear her).
#
# Needs the channel "Talk" (created by scripts/record-sessions.sh).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$TMP"' EXIT
export RUST_LOG=error

ident() { $CLI --data-dir "$TMP/$1" identity | awk '/identity:/{print $2}'; }
# Own client id from the tree a client prints once connected.
own_id() {
	for _ in $(seq 30); do
		id=$(sed -n "s/.*- $1 \[\([0-9]*\)\] (you)/\1/p" "$TMP/$1.log" 2>/dev/null | head -1)
		[ -n "$id" ] && { echo "$id"; return; }
		sleep 1
	done
	echo "FAIL: $1 did not connect"; cat "$TMP/$1.log"; exit 1
}
listen() { # name seconds [channel]
	$CLI --data-dir "$TMP/$1" connect 127.0.0.1 --nickname "$1" --identity "$(ident "$1")" \
		--listen --duration "$2" ${3:+--channel "$3"} </dev/null >"$TMP/$1.log" 2>&1
}
seconds() { sed -nE 's/^\[audio\] received .*\(([0-9.]+) s\).*/\1/p' "$TMP/$1.log"; }
pitch() { sed -nE 's/.*pitch about ([0-9]+) Hz.*/\1/p' "$TMP/$1.log"; }

listen e2e-ben 40 Talk &
BEN_PID=$!
BEN=$(own_id e2e-ben)

mkfifo "$TMP/ann.in"
$CLI --data-dir "$TMP/ann" connect 127.0.0.1 --nickname e2e-ann --identity "$(ident ann)" \
	--tone 440 --duration 34 <"$TMP/ann.in" >"$TMP/e2e-ann.log" 2>&1 &
exec 3>"$TMP/ann.in"
own_id e2e-ann >/dev/null
echo "/whisper $BEN" >&3
sleep 1

listen e2e-cid-during 9
echo "/whisper off" >&3
sleep 1
listen e2e-cid-after 9
echo "/quit" >&3
exec 3>&-
wait "$BEN_PID"

for c in e2e-ben e2e-cid-during e2e-cid-after; do
	echo "$c: $(grep '^\[audio\] received' "$TMP/$c.log" || echo 'no audio report')"
done
grep -q '^\[error\]' "$TMP/e2e-ann.log" && { echo "FAIL: Ann got an error:"; grep '^\[error\]' "$TMP/e2e-ann.log"; exit 1; }
check() { awk -v s="$1" -v op="$2" -v n="$3" 'BEGIN { exit !(op == ">=" ? s >= n : s < n) }'; }
check "$(seconds e2e-ben)" ">=" 5 && check "$(pitch e2e-ben)" ">=" 420 \
	|| { echo "FAIL: Ben did not hear the whisper"; exit 1; }
check "$(seconds e2e-cid-during)" "<" 0.5 \
	|| { echo "FAIL: Cid heard Ann while she whispered to Ben"; exit 1; }
check "$(seconds e2e-cid-after)" ">=" 3 \
	|| { echo "FAIL: Cid did not hear Ann after /whisper off"; exit 1; }
echo "PASS: whisper reached Ben only; after /whisper off the channel heard Ann"
