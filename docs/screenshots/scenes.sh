#!/usr/bin/env bash
# Runs inside the container (see make.ps1): builds db-xctr, drives it in tmux with real keys,
# paste and mouse escape sequences, and writes one SVG per scene next to this script.
# Every scene waits for text it expects on the real screen; a timeout fails the run.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
COLS=120 ROWS=34
cargo build --quiet --manifest-path /src/Cargo.toml --target-dir /target
BIN=/target/debug/db-xctr

# Throwaway config and history; no keyring in the container.
export HOME=$(mktemp -d) XDG_CONFIG_HOME=$HOME/config XDG_DATA_HOME=$HOME/data
mkdir -p "$XDG_CONFIG_HOME/db-xctr"
cat > "$XDG_CONFIG_HOME/db-xctr/connections.toml" <<'EOF'
[[connection]]
name = "docker-pg"
kind = "postgres"
host = "postgres"
port = 5432
user = "test"
database = "test"

[[connection]]
name = "docker-mysql-ro"
kind = "mysql"
host = "mysql"
port = 3306
user = "test"
database = "shop"
read_only = true
EOF

T="tmux -f /dev/null -L shots"
$T kill-server 2>/dev/null || true
# docker-pg has no env password on purpose: its connect shows the prompt.
$T new-session -d -s s -x $COLS -y $ROWS \
  "env DBXCTR_PASSWORD_DOCKER_MYSQL_RO=test $BIN; echo EXITED \$?; sleep 600"
$T set -g status off
trap '$T kill-server 2>/dev/null || true' EXIT

screen() { $T capture-pane -p -t s; }
keys() { $T send-keys -t s "$@"; }
typ() { $T send-keys -t s -l -- "$1"; }
paste() { $T set-buffer -- "$1"; $T paste-buffer -p -t s; }  # bracketed paste
wait_for() {  # extended regex on the plain screen text
  for _ in $(seq 300); do
    if screen | grep -qE -- "$1"; then return 0; fi
    sleep 0.1
  done
  echo "TIMEOUT waiting for: $1" >&2; screen >&2; exit 1
}
gone() {  # waits until the regex is no longer on screen
  for _ in $(seq 300); do
    if ! screen | grep -qE -- "$1"; then return 0; fi
    sleep 0.1
  done
  echo "TIMEOUT waiting for absence of: $1" >&2; screen >&2; exit 1
}
# 0-based "x y" of the first match of a literal string in screen columns >= $2.
pos() {
  screen | python3 -c '
import sys
needle, minx = sys.argv[1], int(sys.argv[2])
for y, line in enumerate(sys.stdin.read().split("\n")):
    x = line.find(needle, minx)
    if x >= 0:
        print(x, y); sys.exit(0)
sys.exit("not on screen: " + needle)' "$1" "${2:-0}"
}
# A left click as the SGR mouse report a terminal sends (1-based on the wire).
click() {
  local seq
  seq=$(printf '\e[<0;%d;%dM\e[<0;%d;%dm' $(($1 + 1)) $(($2 + 1)) $(($1 + 1)) $(($2 + 1)))
  $T send-keys -t s -l -- "$seq"
}
shot() {
  sleep 0.3  # let the last redraw land; the content was already checked by wait_for
  $T capture-pane -p -e -N -t s > "/tmp/$1.ans"
  python3 "$HERE/ansi2svg.py" "/tmp/$1.ans" "$HERE/$1.svg" $COLS $ROWS
  echo "wrote $1.svg"
}
clear_editor() { keys -N 400 BSpace; wait_for 'Type SQL here'; }
# A lone Esc followed at once by another key reads as Alt+key (as in any terminal): wait.
leave_editor() { keys Escape; wait_for 'Enter: view cell'; }

# 01 connection list
wait_for 'docker-mysql-ro mysql ro'
wait_for 'not connected'
shot 01-connections

# 02 password prompt (keyring unavailable in the container -> prompt)
keys Enter
wait_for 'Password for docker-pg'
typ test
wait_for '> \*\*\*\*'
shot 02-password-prompt
keys Enter
wait_for '● docker-pg'

# 03 schema tree, expanded with mouse clicks on the arrows
keys 2
wait_for '▸ shop'
read -r x y < <(pos '▸ shop'); click "$x" "$y"
wait_for '▸ orders'
read -r x y < <(pos '▸ orders'); click "$x" "$y"
wait_for 'orders_customer_idx'
wait_for 'customer_id integer not null'
wait_for 'id integer not null PK'
wait_for 'customer_totals view'
shot 03-schema-tree

# 04 JOIN query, result grid; a cell selected with a mouse click
keys 3
paste 'select o.id, c.name, c.email, o.total, o.note
from shop.orders o
join shop.customers c on c.id = o.customer_id
order by o.id;'
keys F5
wait_for ' 3 rows · [0-9]+ ms '
wait_for 'NULL'
read -r x y < <(pos 'ada@example.com' 36); click "$((x + 2))" "$y"
wait_for 'Enter: view cell'
shot 04-query-results

# 08 cell detail popup
keys Enter
wait_for 'Cell · j/k: scroll'
wait_for 'ada@example.com'
shot 08-cell-popup
keys Escape
gone 'Cell · j/k: scroll'

# 13 CSV export prompt (not written)
keys e
wait_for 'Export result as CSV'
wait_for '> \./result-[0-9-]+\.csv'
shot 13-export-prompt
keys Escape
gone 'Export result as CSV'

# 05 completion: columns after an alias
keys 3
keys End Enter
typ 'select * from shop.customers c where c.'
wait_for 'Enter/Tab: accept'
wait_for 'email'
shot 05-complete-columns
keys Escape
gone 'Enter/Tab: accept'

# 06 completion: tables after FROM
keys Enter
typ 'select * from shop.'
wait_for 'Enter/Tab: accept'
wait_for 'customer_totals'
shot 06-complete-tables
keys Escape
gone 'Enter/Tab: accept'

# 07 a write on the normal connection, then undone
clear_editor
paste "insert into shop.notes (body) values ('screenshot');"
keys F5
wait_for '1 row affected'
shot 07-write-ok
clear_editor
paste "select count(*) as before_undo from shop.notes where body = 'screenshot';"
keys F5
wait_for 'before_undo│'
clear_editor
paste "delete from shop.notes where body = 'screenshot';"
keys F5
wait_for '1 row affected'
clear_editor
paste "select count(*) as after_undo from shop.notes where body = 'screenshot';"
keys F5
wait_for 'after_undo│'
read -r x y < <(pos 'after_undo│' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│0 +│' || { echo 'undo failed' >&2; exit 1; }

# 11 query error
clear_editor
paste 'select * from shop.no_such_table;'
keys F5
wait_for 'relation "shop.no_such_table" does not exist'
shot 11-query-error

# 12 history
keys F2
wait_for "insert into shop.notes"
wait_for "delete from shop.notes"
shot 12-history
keys Escape
gone "insert into shop.notes"

# 09 read-only MySQL: tree and a SELECT
leave_editor
keys 1 Down Enter
wait_for '● docker-mysql-ro'
keys 2
wait_for '▸ shop'
read -r x y < <(pos '▸ shop'); click "$x" "$y"
wait_for '▸ customers'
read -r x y < <(pos '▸ customers'); click "$x" "$y"
wait_for 'id int not null PK'
keys 3
clear_editor
paste 'select id, name, email from customers order by id;'
keys F5
wait_for ' 3 rows · [0-9]+ ms '
wait_for 'read-only'
shot 09-mysql-readonly-select

# 10 read-only rejects a write
clear_editor
paste "update customers set name = 'Eve' where id = 1;"
keys F5
wait_for 'read-only connection'
shot 10-readonly-rejected

# 14 add-connection form, partly filled in
leave_editor
keys 1 a
wait_for 'Ctrl-T: test'
typ staging-pg
keys Tab Tab
keys -N 20 BSpace
typ db.staging.example
keys Tab Tab
typ app_user
wait_for 'app_user'
shot 14-add-connection
keys Escape
gone 'Ctrl-T: test'

# 15 help
keys '?'
wait_for 'jump to panel'
shot 15-help
keys C-q
wait_for 'EXITED 0'
