#!/bin/sh
# End-to-end check against the local test server (scripts/test-server.sh):
# two headless clients join the default channel, one sends a chat message and a 440 Hz
# tone through the real capture chain, the other decodes what arrives without speakers.
# Fails unless the message arrives and at least 5 s of audio near 440 Hz is received.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
IA=$($CLI --data-dir "$TMP/a" identity | awk '/identity:/{print $2}')
IB=$($CLI --data-dir "$TMP/b" identity | awk '/identity:/{print $2}')
export RUST_LOG=error

$CLI --data-dir "$TMP/b" connect 127.0.0.1 --nickname e2e-listener --identity "$IB" \
	--listen --duration 14 </dev/null >"$TMP/b.log" 2>&1 &
LISTENER=$!
sleep 2
$CLI --data-dir "$TMP/a" connect 127.0.0.1 --nickname e2e-speaker --identity "$IA" \
	--tone 440 --message "e2e ping" --duration 8 </dev/null >"$TMP/a.log" 2>&1
wait "$LISTENER"

cat "$TMP/b.log" | grep -E '^\[(channel|voice|audio)'
grep -q "e2e-speaker: e2e ping" "$TMP/b.log" || { echo "FAIL: chat message not received"; exit 1; }
LINE=$(grep '^\[audio\] received' "$TMP/b.log") || { echo "FAIL: no audio report"; exit 1; }
SECONDS_RX=$(echo "$LINE" | sed -E 's/.*\(([0-9.]+) s\).*/\1/')
PITCH=$(echo "$LINE" | sed -E 's/.*pitch about ([0-9]+) Hz.*/\1/')
awk -v s="$SECONDS_RX" -v p="$PITCH" 'BEGIN { exit !(s >= 5 && p >= 420 && p <= 460) }' \
	|| { echo "FAIL: received ${SECONDS_RX}s at ${PITCH} Hz"; exit 1; }
echo "PASS: chat and ${SECONDS_RX}s of audio at ${PITCH} Hz"
