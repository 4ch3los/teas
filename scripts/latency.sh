#!/bin/bash
# Voice latency baseline against the local test server (scripts/test-server.sh), without
# audio devices: a headless sender captures 0.5 s tone bursts every 2 s, a headless listener
# decodes and mixes them like playback would. Both log Unix-ms timestamps on this machine,
# so each pair gives capture → Opus → server → jitter buffer → mixer, without device
# latency (add the devices' buffers for the full mouth-to-ear figure).
#
#   scripts/latency.sh [seconds]     default 30
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
cargo build -q -p teas-cli
CLI=./target/debug/teas-cli
TMP=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$TMP"' EXIT
export RUST_LOG=error
RUN=${1:-30}

ident() { $CLI --data-dir "$TMP/$1" identity | awk '/identity:/{print $2}'; }
$CLI --data-dir "$TMP/rx" connect 127.0.0.1 --nickname latency-rx --identity "$(ident rx)" \
	--listen --duration $((RUN + 6)) </dev/null >"$TMP/rx.log" 2>&1 &
RX=$!
sleep 3
$CLI --data-dir "$TMP/tx" connect 127.0.0.1 --nickname latency-tx --identity "$(ident tx)" \
	--tone 440 --bursts --duration "$RUN" </dev/null >"$TMP/tx.log" 2>&1
wait "$RX"

# Pair every arrival with the latest burst before it (within 1 s). The first three bursts
# are skipped: they may be captured before the connection is up and arrive in one go.
awk '
	FNR == NR { if ($1 == "[tone]" && $2 == "onset") tx[n++] = $3; next }
	$1 == "[audio]" && $2 == "onset" {
		best = -1
		for (i = 3; i < n; i++) if (tx[i] <= $3 && $3 - tx[i] < 1000) best = $3 - tx[i]
		if (best >= 0) lat[m++] = best
	}
	END {
		if (m == 0) { print "FAIL: no bursts arrived"; exit 1 }
		for (i = 0; i < m; i++) for (j = i + 1; j < m; j++) if (lat[j] < lat[i]) { t = lat[i]; lat[i] = lat[j]; lat[j] = t }
		printf "%d bursts: median %d ms, 95th percentile %d ms, min %d ms, max %d ms\n", m, lat[int(m / 2)], lat[int(m * 0.95)], lat[0], lat[m - 1]
		over = 0; for (i = 0; i < m; i++) if (lat[i] > 100) over++
		if (over) printf "%d bursts over 100 ms:", over
		for (i = 0; i < m; i++) if (lat[i] > 100) printf " %d", lat[i]
		if (over) printf "\n"
	}
' "$TMP/tx.log" "$TMP/rx.log"
