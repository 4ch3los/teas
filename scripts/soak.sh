#!/bin/bash
# Voice soak test against the local test server (scripts/test-server.sh), without audio
# devices: a headless sender streams a continuous 440 Hz tone through the capture chain for
# N minutes, a headless listener decodes and mixes it like playback would. Every minute both
# report what they sent and received, and the script samples their memory.
#
# Fails if a full minute received less than 99 % of its frames, if dropouts (silence under
# 1 s inside the tone) exceed 0.1 % of the frames, if the pitch is off, or if either
# process's memory grew by more than 20 MB between the second minute and the end.
#
#   scripts/soak.sh [minutes]     default 10
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$TMP"' EXIT
export RUST_LOG=error
MIN=${1:-10}
RUN=$((MIN * 60))

ident() { $CLI --data-dir "$TMP/$1" identity | awk '/identity:/{print $2}'; }
IRX=$(ident rx)
ITX=$(ident tx)
# Both run 15 s past the last memory sample; only the first N report windows are judged.
$CLI --data-dir "$TMP/rx" connect 127.0.0.1 --nickname soak-rx --identity "$IRX" \
	--listen --report 60 --duration $((RUN + 20)) </dev/null >"$TMP/rx.log" 2>&1 &
RX=$!
sleep 5
$CLI --data-dir "$TMP/tx" connect 127.0.0.1 --nickname soak-tx --identity "$ITX" \
	--tone 440 --report 60 --duration $((RUN + 15)) </dev/null >"$TMP/tx.log" 2>&1 &
TX=$!

# Resident memory in MB of sender and listener, once a minute.
for ((i = 1; i <= MIN; i++)); do
	sleep 60
	echo "$(ps -o rss= -p "$TX") $(ps -o rss= -p "$RX")" | awk '{printf "%.1f %.1f\n", $1 / 1024, $2 / 1024}' >>"$TMP/mem"
done
wait "$TX"
wait "$RX"

# One row per minute: sent, received, dropouts, dropout frames, pitch, tx MB, rx MB.
fields() { grep '^\[audio\] window' "$1" | head -n "$MIN" | sed -E 's/.*sent=([0-9]+) voiced=([0-9]+) dropouts=([0-9]+) dropout_frames=([0-9]+) hz=([0-9]+).*/\1 \2 \3 \4 \5/'; }
paste -d ' ' <(fields "$TMP/tx.log" | cut -d ' ' -f 1) <(fields "$TMP/rx.log" | cut -d ' ' -f 2-) "$TMP/mem" |
	awk -v min="$MIN" '
	BEGIN { print "minute  sent  received  dropouts (frames)  pitch  tx MB  rx MB" }
	{
		n++
		sent = $1; voiced = $2; drop = $3; dropf = $4; hz = $5; txm = $6; rxm = $7
		printf "%6d %5d %9d %9d (%d) %9d %6.1f %6.1f\n", n, sent, voiced, drop, dropf, hz, txm, rxm
		# The first minute includes connecting; judge the full minutes after it.
		if (n >= 2) {
			if (voiced < 0.99 * 3000) bad = bad sprintf("minute %d: received %d of 3000 frames; ", n, voiced)
			if (hz < 430 || hz > 450) bad = bad sprintf("minute %d: pitch %d Hz; ", n, hz)
			frames += voiced; dropframes += dropf
		}
		if (n == 2) { tx0 = txm; rx0 = rxm }
		tx1 = txm; rx1 = rxm
	}
	END {
		if (n < min) bad = bad sprintf("only %d of %d minutes reported; ", n, min)
		if (dropframes > 0.001 * frames) bad = bad sprintf("%d dropout frames in %d; ", dropframes, frames)
		if (tx1 - tx0 > 20 || rx1 - rx0 > 20) bad = bad sprintf("memory grew: tx %.1f -> %.1f MB, rx %.1f -> %.1f MB; ", tx0, tx1, rx0, rx1)
		if (bad != "") { print "FAIL: " bad; exit 1 }
		printf "PASS: %d min, %d dropout frames in %d, memory tx %.1f -> %.1f MB, rx %.1f -> %.1f MB\n", n, dropframes, frames, tx0, tx1, rx0, rx1
	}'
grep -hE '^\[audio\] (sent|received)' "$TMP/tx.log" "$TMP/rx.log"
