#!/bin/bash
# End-to-end check of screen sharing through a Screego server, with headless clients:
#
#   "Host" creates a room and shares a moving test pattern (H.264 from openh264); "Viewer"
#   joins, must decode pictures for 10 s, and saves the last one. Both run here, so the
#   video goes between two processes on this machine; the server only does the signalling.
#
# Usage: scripts/e2e-screen.sh https://screen.example.org
# The room is a throwaway one (teas-e2e-<time>) in STUN mode, which servers in `turn` auth
# mode allow without a login.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
SERVER=${1:?usage: scripts/e2e-screen.sh https://screego.example.org}
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; wait 2>/dev/null; rm -rf "$TMP"' EXIT
export RUST_LOG=error
LINK="${SERVER%/}/?room=teas-e2e-$(date +%s)"

$CLI screen-share "$LINK" --name Host --seconds 25 --test-pattern >"$TMP/host.log" 2>&1 &
sleep 3
if ! $CLI screen-watch "$LINK" --name Viewer --seconds 10 --save "$TMP/last.ppm" >"$TMP/viewer.log" 2>&1; then
	echo "FAIL: no picture arrived" >&2
	cat "$TMP/viewer.log" "$TMP/host.log" >&2
	exit 1
fi
grep -E '^(first picture|\[screen\] total)' "$TMP/viewer.log"
# The pattern is 640×360; a picture of another size means the stream got mixed up.
SIZE=$(head -c 20 "$TMP/last.ppm" | sed -n 2p)
[ "$SIZE" = "640 360" ] || { echo "FAIL: picture is $SIZE, not 640 360" >&2; exit 1; }
echo "PASS: pictures decoded through $SERVER"
