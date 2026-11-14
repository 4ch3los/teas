#!/bin/bash
# Record the sessions replayed by crates/teas-client/tests/replay.rs (plan, section 10).
#
#   scripts/test-server.sh start
#   scripts/record-sessions.sh                 all scenarios
#   scripts/record-sessions.sh chat admin      only these
#
# Scenarios: chat, kicked, banned, shutdown (restarts the test server), admin. Drives headless
# clients against the local test server, plus ServerQuery for setup and the admin side.
# Writes crates/teas-client/tests/recordings/<scenario>.tsrec.
# Recordings contain the test server's data only; passwords are redacted by the recorder.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/crates/teas-client/tests/recordings"
TMP=$(mktemp -d)
# Also take back the server chat permission granted below if the script stops early.
trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${GUEST:-}" ] && revoke_server_chat; rm -rf "$TMP"' EXIT

cargo build -q -p teas-cli --manifest-path "$ROOT/Cargo.toml"
BIN="$ROOT/target/debug/teas-cli"
PW=$(sed -n 's/.*password= *"\{0,1\}\([^", ]*\)"\{0,1\}.*/\1/p' "$ROOT/.local/ts3-test-server.txt")
[ -n "$PW" ] || { echo "no ServerQuery login in .local/ts3-test-server.txt" >&2; exit 1; }

# Run ServerQuery commands on virtual server 1, from inside the container: there they come
# from 127.0.0.1, which the server allow-lists. Through Docker's port forwarding they would
# come from the gateway address and get banned for flooding after a few logins.
query() {
	{ echo "login serveradmin $PW"; echo "use 1"; printf '%s\n' "$@"; echo quit; sleep 1; } |
		docker exec -i teas-ts3 nc 127.0.0.1 10011 | tr -d '\r'
}
# Own client id of a client started below, from the tree it prints once connected.
clid() {
	for _ in $(seq 30); do
		c=$(sed -n "s/.*- $1 \[\([0-9]*\)\] (you)/\1/p" "$TMP/$1.log" | head -1)
		[ -n "$c" ] && { echo "$c"; return; }
		sleep 1
	done
	echo "$1 did not connect:" >&2
	cat "$TMP/$1.log" >&2
	exit 1
}
# Start a client named $1 reading commands from fd $2; extra arguments go to `connect`.
start() {
	local name=$1 fd=$2; shift 2
	mkfifo "$TMP/$name.in"
	"$BIN" --data-dir "$TMP/$name" connect 127.0.0.1 --nickname "$name" --no-audio \
		--identity "$("$BIN" --data-dir "$TMP/$name" identity | sed -n 's/^identity: *//p')" \
		"$@" < "$TMP/$name.in" > "$TMP/$name.log" 2>&1 &
	eval "exec $fd> \"$TMP/$name.in\""
}
step() { sleep 1; }

ALL="chat kicked banned shutdown admin"
SCENARIOS=${*:-$ALL}
for s in $SCENARIOS; do
	case " $ALL " in *" $s "*) ;; *) echo "unknown scenario $s (have: $ALL)" >&2; exit 2 ;; esac
done

# Channels (errors if they exist already are fine), and leftovers of an interrupted run,
# which would make the server rename the new clients.
SETUP=$(query "channelcreate channel_name=Talk channel_topic=Just\stalk channel_flag_permanent=1" \
	"channelcreate channel_name=Secret channel_password=hunter2 channel_flag_permanent=1" \
	"channelcreate channel_name=[cspacer]Games channel_flag_permanent=1" \
	channellist clientlist serverinfo | tr '|' '\n')
cid() { echo "$SETUP" | sed -n "s/^cid=\([0-9]*\) .*channel_name=$1 .*/\1/p"; }
TALK=$(cid Talk)
SECRET=$(cid Secret)
[ -n "$TALK" ] && [ -n "$SECRET" ] || { echo "ServerQuery failed" >&2; exit 1; }
IFS=$'\n' read -r -d '' -a LEFTOVERS < <(echo "$SETUP" |
	sed -nE 's/^clid=([0-9]+) .*client_nickname=(Alice|Bob|Carol|Dave|Erin|Hank)( .*)?$/clientkick clid=\1 reasonid=5/p') || true
query "channelcreate channel_name=Corner cpid=$TALK channel_flag_permanent=1" \
	${LEFTOVERS[@]+"${LEFTOVERS[@]}"} > /dev/null

header() {
	echo "# Recorded by scripts/record-sessions.sh on $(date +%Y-%m-%d) against the local test server."
	for line in "$@"; do echo "# $line"; done
}

GUEST_GROUP=$(echo "$SETUP" | sed -n 's/.*virtualserver_default_server_group=\([0-9]*\).*/\1/p')
[ -n "$GUEST_GROUP" ] || { echo "ServerQuery failed" >&2; exit 1; }
revoke_server_chat() {
	query "servergroupdelperm sgid=$GUEST permsid=b_client_server_textmessage_send" > /dev/null
}

# ---- chat.tsrec ------------------------------------------------------------------------
record_chat() {
# Guests may not write in the server chat by default; allow it for this scenario.
GUEST=$GUEST_GROUP
query "servergroupaddperm sgid=$GUEST permsid=b_client_server_textmessage_send permvalue=1 permnegated=0 permskip=0" > /dev/null
start Alice 3 --record "$TMP/chat.tsrec"
A=$(clid Alice)
start Bob 4
B=$(clid Bob)
step
echo "Hi Alice, this is [b]bold[/b] and [url=https://example.com]a link[/url]" >&4; step
echo "/pm $A psst, private" >&4; step
echo "/poke $A wake up" >&4; step
echo "Hello Bob" >&3; step
echo "/server hello everyone" >&3; step
echo "/pm $B private reply" >&3; step
echo "/away making tea" >&3; step
echo "/back" >&3; step
echo "/away lunch" >&4; step
echo "/join $SECRET wrong" >&3; step
echo "/join $SECRET hunter2" >&3; step
echo "/join $TALK" >&4; step
echo "/join $TALK" >&3; step
echo "in talk now" >&3; step
echo "/quit bye" >&4; step; step
echo "/quit" >&3; step; step
exec 3>&- 4>&-
wait
revoke_server_chat
GUEST=
{ header "Alice (recorded) and Bob. Channels: Default Channel, Talk > Corner, Secret (password" \
	"hunter2), [cspacer]Games. Other clients on the server and ServerQuery logins may appear." \
	"Bob sends a channel message with BBCode, a private message and a poke. Alice answers in" \
	"channel, writes to the server chat, answers privately, goes away and back; Bob goes away. Alice tries Secret with a wrong" \
	"password, then the right one. Bob moves to Talk (out of Alice's view), Alice follows (Bob" \
	"back in view) and writes there. Bob quits, then Alice disconnects."
	grep -v '^#' "$TMP/chat.tsrec"; } > "$OUT/chat.tsrec"
}

# ---- kicked.tsrec ----------------------------------------------------------------------
record_kicked() {
start Carol 5 --record "$TMP/kicked.tsrec"
C=$(clid Carol)
step
query "clientkick clid=$C reasonid=5 reasonmsg=Testing\skicks" > /dev/null
step; step
echo "/quit" >&5
exec 5>&-
wait
{ header "Carol (recorded) is kicked from the server by serveradmin with the message \"Testing kicks\"."
	grep -v '^#' "$TMP/kicked.tsrec"; } > "$OUT/kicked.tsrec"
}

# ---- banned.tsrec ----------------------------------------------------------------------
record_banned() {
start Dave 6 --record "$TMP/banned.tsrec"
D=$(clid Dave)
step
# The ban also covers our address, so lift it again right away.
IFS=$'\n' read -r -d '' -a BANS < <(query "banclient clid=$D time=60 banreason=Testing\sbans" |
	sed -n 's/^banid=\([0-9]*\).*/bandel banid=\1/p') || true
[ ${#BANS[@]} -gt 0 ] || { echo "ban failed" >&2; exit 1; }
query "${BANS[@]}" > /dev/null
step; step
echo "/quit" >&6
exec 6>&-
wait
{ header "Dave (recorded) is banned by serveradmin for 60 s with the reason \"Testing bans\"."
	grep -v '^#' "$TMP/banned.tsrec"; } > "$OUT/banned.tsrec"
}

# ---- shutdown.tsrec --------------------------------------------------------------------
# Restarts the test server; other clients on it are disconnected too.
record_shutdown() {
start Erin 7 --record "$TMP/shutdown.tsrec"
clid Erin > /dev/null
step
docker stop teas-ts3 > /dev/null
"$ROOT/scripts/test-server.sh" start > /dev/null
for _ in $(seq 120); do
	[ "$(grep -c '^\[status\] Connected' "$TMP/Erin.log")" -ge 2 ] && break
	sleep 1
done
[ "$(grep -c '^\[status\] Connected' "$TMP/Erin.log")" -ge 2 ] || { cat "$TMP/Erin.log" >&2; exit 1; }
step
echo "/quit" >&7
exec 7>&-
wait
{ header "Erin (recorded) is connected when the server shuts down; Teas reconnects once the server" \
	"is back, then Erin disconnects."
	grep -v '^#' "$TMP/shutdown.tsrec"; } > "$OUT/shutdown.tsrec"
}

# ---- admin.tsrec -----------------------------------------------------------------------
record_admin() {
start Hank 8 --record "$TMP/admin.tsrec"
H=$(clid Hank)
step
INFO=$(query "clientinfo clid=$H" servergrouplist \
	"channelcreate channel_name=Temp channel_topic=before channel_flag_permanent=1" | tr '|' '\n')
DBID=$(echo "$INFO" | sed -n 's/.*client_database_id=\([0-9]*\).*/\1/p' | head -1)
NORMAL=$(echo "$INFO" | sed -n 's/^sgid=\([0-9]*\) name=Normal type=1 .*/\1/p' | head -1)
TEMP=$(echo "$INFO" | sed -n 's/^cid=\([0-9]*\)$/\1/p' | head -1)
[ -n "$DBID" ] && [ -n "$NORMAL" ] && [ -n "$TEMP" ] || { echo "admin setup failed" >&2; exit 1; }
step
query "channeledit cid=$TEMP channel_name=Temp\srenamed channel_topic=after" > /dev/null; step
INNER=$(query "channelcreate channel_name=Inner cpid=$TALK" | sed -n 's/^cid=\([0-9]*\)$/\1/p')
step
query "channeldelete cid=$INNER force=1" \
	"servergroupaddclient sgid=$NORMAL cldbid=$DBID" > /dev/null; step
query "servergroupdelclient sgid=$NORMAL cldbid=$DBID" \
	"clientmove clid=$H cid=$TALK" > /dev/null; step
query "channeldelete cid=$TEMP force=1" > /dev/null; step
echo "/quit" >&8
exec 8>&-
wait
{ header "Hank (recorded) watches serveradmin over ServerQuery: create channel \"Temp\" (topic" \
	"\"before\"), rename it to \"Temp renamed\" (topic \"after\"), create \"Inner\" under Talk and" \
	"delete it, add Hank to the Normal server group and remove him, move Hank to Talk, delete" \
	"the renamed channel. Then Hank disconnects."
	grep -v '^#' "$TMP/admin.tsrec"; } > "$OUT/admin.tsrec"
}

for s in $SCENARIOS; do
	"record_$s"
done

echo "Recorded:"
wc -l "$OUT"/*.tsrec
