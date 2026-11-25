#!/usr/bin/env bash
# Runs inside the container (see make.ps1 -Video): db-xctr with the real sqls server against
# the compose Postgres. Types a query one key at a time and saves a frame after each key and
# each wait, plus an ffmpeg concat list with each frame's duration, into video-frames/.
# The whole query is completed from information_schema, which only sqls offers: the
# built-in engine skips system schemas.
OUT=$(dirname "$0")/video-frames
rm -rf "$OUT" && mkdir -p "$OUT"
source "$(dirname "$0")/lib.sh"  # builds, config, helpers

$T new-session -d -s s -x $COLS -y $ROWS \
  "env DBXCTR_PASSWORD_DOCKER_PG=test DBXCTR_SQLS=/opt/sqls/sqls $BIN; echo EXITED \$?; sleep 600"
$T set -g status off

n=0
frame() {  # frame [seconds shown]
  n=$((n + 1))
  local name
  name=$(printf 'f%04d' $n)
  shot "$name" >/dev/null
  printf "file '%s.png'\nduration %s\n" "$name" "${1:-0.12}" >> "$OUT/frames.txt"
}
hold() { frame 1.5; }
# Types $2 one char at a time after the text $1 already on the editor line.
slow() {
  local done=$1 i
  for ((i = 0; i < ${#2}; i++)); do
    typ "${2:i:1}"
    done+=${2:i:1}
    wait_for "│$(printf '%s' "$done" | sed 's/[][\.*^$()+?{}|]/\\&/g')"
    frame
  done
}
# Waits until the popup row "<kind marker> <label>" is the highlighted (reversed) one.
selected() {
  local s
  s=$(printf '\e[7m%s \e[39m%s' "$1" "$2")
  for _ in $(seq 50); do  # the label ends in padding or, if it is the longest, an escape
    if $T capture-pane -p -e -t s | grep -qF -e "$s " -e "$s"$'\e'; then return 0; fi
    sleep 0.1
  done
  echo "TIMEOUT waiting for selected: $2" >&2; screen >&2; exit 1
}
q='select table_name from '

wait_for 'not connected'
frame 1
keys Enter
wait_for 'connected to docker-pg · sqls'  # the status bar: sqls started for this connection
hold
keys 3
wait_for 'Type SQL here'
frame 0.6

slow '' "${q}in"
wait_for 'information_schema +schema'  # sqls's item, with sqls's detail
selected s information_schema
hold
keys Tab
wait_for "│${q}information_schema"
gone 'information_schema +schema'
frame 0.6
q+='information_schema'
slow "$q" '.'
wait_for 'administrable_role_authorizations +table'
hold
slow "$q." 'tab'
wait_for 't tables +table'
selected t table_constraints
hold
keys Down
selected t table_privileges
frame 0.5
keys Down
selected t tables
frame 0.8
keys Tab
wait_for "│$q\.tables"
gone 't tables +table'
frame 0.6
q+='.tables'
slow "$q" ' where table_s'
wait_for 'table_schema +column from "tables"'
selected c table_schema
hold
keys Tab
wait_for "│$q where table_schema"
gone 'column from "tables"'
frame 0.6
slow "$q where table_schema" " = 'shop'"
keys F5
wait_for ' [0-9]+ rows · [0-9]+ ms '
wait_for 'customer_totals'
frame 2.5
printf "file 'f%04d.png'\n" $n >> "$OUT/frames.txt"  # the concat demuxer needs the last file twice
keys C-q
wait_for 'EXITED 0'
echo "wrote $n frames"
