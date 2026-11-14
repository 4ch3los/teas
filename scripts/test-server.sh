#!/bin/sh
# Local TeamSpeak 3 test server in Docker (plan, section 9).
#
#   scripts/test-server.sh start --accept-license   first start; you accept TeamSpeak's server licence
#   scripts/test-server.sh start                    later starts of the existing container
#   scripts/test-server.sh stop | logs | rm
#
# Ports are bound to 127.0.0.1 only. The admin login and privilege key printed on the first
# start are saved to .local/ts3-test-server.txt (git-ignored).
set -eu
NAME=teas-ts3
ROOT=$(cd "$(dirname "$0")/.." && pwd)

case "${1:-}" in
start)
	if docker container inspect "$NAME" >/dev/null 2>&1; then
		docker start "$NAME" >/dev/null
	else
		if [ "${2:-}" != "--accept-license" ]; then
			echo "The official server image requires accepting TeamSpeak's server licence." >&2
			echo "Read it, then run: $0 start --accept-license" >&2
			exit 1
		fi
		docker run -d --name "$NAME" --platform linux/amd64 -e TS3SERVER_LICENSE=accept \
			-p 127.0.0.1:9987:9987/udp -p 127.0.0.1:10011:10011 -p 127.0.0.1:30033:30033 \
			teamspeak:latest >/dev/null
	fi
	i=0
	until docker logs "$NAME" 2>&1 | grep -q "listening on 0.0.0.0:9987"; do
		i=$((i + 1))
		[ "$i" -gt 60 ] && { echo "server did not start" >&2; exit 1; }
		sleep 1
	done
	mkdir -p "$ROOT/.local"
	if [ ! -s "$ROOT/.local/ts3-test-server.txt" ]; then
		{ echo "# Local TeamSpeak 3 test server ($NAME). Local only."
		  docker logs "$NAME" 2>&1 | grep -E 'loginname=|^\s*token=' | head -2 | sed 's/^ *//'; } \
			> "$ROOT/.local/ts3-test-server.txt"
	fi
	echo "TeamSpeak 3 test server running on 127.0.0.1:9987"
	;;
stop) docker stop "$NAME" >/dev/null && echo stopped ;;
logs) docker logs "$NAME" ;;
rm) docker rm -f "$NAME" >/dev/null && echo removed ;;
*) echo "usage: $0 start [--accept-license] | stop | logs | rm" >&2; exit 2 ;;
esac
