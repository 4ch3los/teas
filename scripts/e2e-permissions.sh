#!/bin/bash
# End-to-end check of groups and permissions against the local test server
# (scripts/test-server.sh), with headless clients:
#
#   Mod is made Server Admin through ServerQuery; Vic is a plain user. Mod lists the
#   server's permissions (names must match ServerQuery's ids), sets and removes a
#   permission, a grant, skip and negate on a server group, permissions on a channel
#   group, a channel, a user and a user in a channel, each checked through ServerQuery.
#   Mod creates, renames, copies and deletes server groups, adds Vic to one and removes
#   Vic again, gives Vic a channel group, deletes a channel group with force, and edits
#   Vic's description.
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
# Ids of server (sg) or channel (cg) groups whose name starts with "e2e".
e2e_groups() {
	query "$1grouplist" | tr '|' '\n' | grep "name=e2e" | sed -n "s/.*$2gid=\([0-9]*\).*/\1/p"
}
group_id() { # sg|cg, exact name with \s for spaces
	query "$1grouplist" | tr '|' '\n' | grep "name=$2 " | sed -n "s/.*$3gid=\([0-9]*\).*/\1/p" | head -1
}
cleanup() {
	for g in $(e2e_groups server s); do query "servergroupdel sgid=$g force=1" >/dev/null; done
	for g in $(e2e_groups channel c); do query "channelgroupdel cgid=$g force=1" >/dev/null; done
	[ -n "${NORMAL:-}" ] && query "servergroupdelperm sgid=$NORMAL permsid=b_client_info_view|permsid=i_client_poke_power" >/dev/null
	true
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
fail() { echo "FAIL: $*"; echo "--- e2e-mod"; cat "$TMP/e2e-mod.log"; exit 1; }
until_matches() { # pattern command...
	local pattern=$1; shift
	for _ in $(seq 10); do "$@" | grep -q -- "$pattern" && return 0; sleep 1; done
	return 1
}
until_gone() { # pattern command...
	local pattern=$1; shift
	for _ in $(seq 10); do "$@" | grep -q -- "$pattern" || return 0; sleep 1; done
	return 1
}
mod() { echo "$*" >&3; }

cleanup
start e2e-mod 3
start e2e-vic 4
MOD=$(own_id e2e-mod)
VIC=$(own_id e2e-vic)
dbid() { query "clientinfo clid=$1" | sed -n 's/.*client_database_id=\([0-9]*\).*/\1/p' | head -1; }
MOD_DB=$(dbid "$MOD")
VIC_DB=$(dbid "$VIC")
ADMIN=$(query servergrouplist | tr '|' '\n' | grep 'name=Server\\sAdmin type=1' |
	sed -n 's/.*sgid=\([0-9]*\).*/\1/p' | head -1)
NORMAL=$(query servergrouplist | tr '|' '\n' | grep 'name=Normal type=1' |
	sed -n 's/.*sgid=\([0-9]*\).*/\1/p' | head -1)
CHANNEL_ADMIN=$(query channelgrouplist | tr '|' '\n' | grep 'name=Channel\\sAdmin type=1' |
	sed -n 's/.*cgid=\([0-9]*\).*/\1/p' | head -1)
[ -n "$MOD_DB" ] && [ -n "$VIC_DB" ] && [ -n "$ADMIN" ] && [ -n "$NORMAL" ] ||
	fail "could not find the database ids or the groups"
query "servergroupaddclient sgid=$ADMIN cldbid=$MOD_DB" >/dev/null
CID=$(query "clientinfo clid=$VIC" | sed -n 's/^cid=\([0-9]*\) .*/\1/p' | head -1)
sleep 1

# Names: the server's ids for a few permissions, against Teas's list.
mod /permdefs
until_matches '^\[permdefs\] [0-9]' cat "$TMP/e2e-mod.log" || fail "no permission list"
mod "/setperm sg:$NORMAL b_client_info_view 1"
sleep 1
grep -q 'usage: /setperm' "$TMP/e2e-mod.log" && fail "Teas does not know b_client_info_view"
echo "permission names: ok"

# Server group: value, skip, negate, grant.
sgperms() { query "servergrouppermlist sgid=$NORMAL -permsid"; }
mod "/setperm sg:$NORMAL i_client_poke_power 42 skip negated"
mod "/setperm sg:$NORMAL i_client_poke_power 30 grant"
until_matches 'permsid=i_client_poke_power permvalue=42 permnegated=1 permskip=1' sgperms ||
	fail "the server group permission was not set with negate and skip"
until_matches 'permsid=i_needed_modify_power_client_poke_power permvalue=30' sgperms ||
	fail "the grant was not set"
until_matches 'permsid=b_client_info_view permvalue=1' sgperms || fail "b_client_info_view was not set"
grep -q "i_client_poke_power = 42 negated skip" "$TMP/e2e-mod.log" ||
	fail "Teas did not list the changed permission"
grep -q "i_client_poke_power (grant) = 30" "$TMP/e2e-mod.log" || fail "Teas did not list the grant"
mod "/delperm sg:$NORMAL i_client_poke_power"
mod "/delperm sg:$NORMAL i_client_poke_power grant"
mod "/delperm sg:$NORMAL b_client_info_view"
until_gone 'i_client_poke_power\|b_client_info_view\|needed_modify_power_client_poke' sgperms ||
	fail "the server group permissions were not removed"
echo "server group permissions: ok"

# Channel group, channel, user, user in a channel.
mod "/setperm cg:$CHANNEL_ADMIN i_client_poke_power 9"
until_matches 'permsid=i_client_poke_power permvalue=9' query "channelgrouppermlist cgid=$CHANNEL_ADMIN -permsid" ||
	fail "the channel group permission was not set"
mod "/delperm cg:$CHANNEL_ADMIN i_client_poke_power"
until_gone 'i_client_poke_power' query "channelgrouppermlist cgid=$CHANNEL_ADMIN -permsid" ||
	fail "the channel group permission was not removed"
mod "/setperm ch:$CID i_channel_needed_join_power 5"
until_matches 'permsid=i_channel_needed_join_power permvalue=5' query "channelpermlist cid=$CID -permsid" ||
	fail "the channel permission was not set"
mod "/delperm ch:$CID i_channel_needed_join_power"
until_gone 'i_channel_needed_join_power' query "channelpermlist cid=$CID -permsid" ||
	fail "the channel permission was not removed"
mod "/setperm cl:$VIC_DB i_client_talk_power 77 skip"
until_matches 'permsid=i_client_talk_power permvalue=77 permnegated=0 permskip=1' query "clientpermlist cldbid=$VIC_DB -permsid" ||
	fail "the user permission was not set"
mod "/delperm cl:$VIC_DB i_client_talk_power"
until_gone 'i_client_talk_power' query "clientpermlist cldbid=$VIC_DB -permsid" ||
	fail "the user permission was not removed"
mod "/setperm cc:$CID:$VIC_DB i_client_talk_power 12"
until_matches 'permsid=i_client_talk_power permvalue=12' query "channelclientpermlist cid=$CID cldbid=$VIC_DB -permsid" ||
	fail "the channel user permission was not set"
mod "/delperm cc:$CID:$VIC_DB i_client_talk_power"
until_gone 'i_client_talk_power' query "channelclientpermlist cid=$CID cldbid=$VIC_DB -permsid" ||
	fail "the channel user permission was not removed"
echo "channel group, channel and user permissions: ok"

# Server groups: create, rename, copy, members, delete.
mod "/mkgroup sg e2e group"
until_matches 'name=e2e\\sgroup ' query servergrouplist || fail "the server group was not created"
GROUP=$(group_id server 'e2e\\sgroup' s)
mod "/rngroup sg $GROUP e2e renamed"
until_matches 'name=e2e\\srenamed ' query servergrouplist || fail "the server group was not renamed"
mod "/cpgroup sg $NORMAL e2e copy"
until_matches 'name=e2e\\scopy ' query servergrouplist || fail "the server group was not copied"
COPY=$(group_id server 'e2e\\scopy' s)
[ "$(query "servergrouppermlist sgid=$COPY" | tr '|' '\n' | grep -c permid)" = \
	"$(query "servergrouppermlist sgid=$NORMAL" | tr '|' '\n' | grep -c permid)" ] ||
	fail "the copy does not have the permissions of Normal"
mod "/sgadd $GROUP $VIC_DB"
until_matches "cldbid=$VIC_DB" query "servergroupclientlist sgid=$GROUP" || fail "Vic was not added"
until_matches "^\[members\] Server $GROUP: 1" cat "$TMP/e2e-mod.log" || fail "Teas did not list Vic"
grep -q "^  $VIC_DB e2e-vic" "$TMP/e2e-mod.log" || fail "the member list has no name for Vic"
mod "/sgdel $GROUP $VIC_DB"
until_gone "cldbid=$VIC_DB" query "servergroupclientlist sgid=$GROUP" || fail "Vic was not removed"
mod "/rmgroup sg $GROUP"
mod "/rmgroup sg $COPY"
until_gone 'name=e2e' query servergrouplist || fail "the server groups were not deleted"
mod /groups
sleep 1
grep -q 'group\] server [0-9]* e2e' <(sed -n '/^\[members\] Server [0-9]*: 0/,$p' "$TMP/e2e-mod.log") &&
	fail "Teas still shows a deleted group"
echo "server groups: ok"

# Channel groups: create, give one to Vic, delete with force.
mod "/mkgroup cg e2e cgroup"
until_matches 'name=e2e\\scgroup ' query channelgrouplist || fail "the channel group was not created"
CGROUP=$(group_id channel 'e2e\\scgroup' c)
mod "/setcg $CGROUP $CID $VIC_DB"
until_matches "client_channel_group_id=$CGROUP" query "clientinfo clid=$VIC" ||
	fail "Vic did not get the channel group"
until_matches "^  $VIC_DB e2e-vic .* in #$CID" cat "$TMP/e2e-mod.log" ||
	fail "Teas did not list Vic in the channel group"
mod "/rmgroup cg $CGROUP force"
until_gone 'name=e2e' query channelgrouplist || fail "the channel group was not deleted"
echo "channel groups: ok"

mod "/cdesc $VIC e2e about Vic"
until_matches 'client_description=e2e\\sabout\\sVic' query "clientinfo clid=$VIC" ||
	fail "Vic's description was not set"
echo "description of someone else: ok"

mod /quit
echo /quit >&4
exec 3>&- 4>&- || true
grep -q '^\[error\]\|failed:' "$TMP/e2e-mod.log" && fail "Mod got an unexpected error"
echo "PASS: permission names, permissions of groups, channels and users, groups and members, others' descriptions"
