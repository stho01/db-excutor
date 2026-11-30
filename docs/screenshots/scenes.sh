#!/usr/bin/env bash
# Runs inside the container (see make.ps1): drives db-xctr in tmux with real keys,
# paste and mouse escape sequences, and writes one SVG per scene next to this script.
# Every scene waits for text it expects on the real screen; a timeout fails the run.
source "$(dirname "$0")/lib.sh"  # builds, config, helpers

# docker-pg has no env password on purpose: its connect shows the prompt.
$T new-session -d -s s -x $COLS -y $ROWS \
  "env DBXCTR_PASSWORD_DOCKER_MYSQL_RO=test DBXCTR_PASSWORD_DOCKER_PG_PROD=test DBXCTR_PASSWORD_DOCKER_PG_ALL=test $BIN; echo EXITED \$?; sleep 600"
$T set -g status off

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
wait_for 'customer_id integer not'  # cut at the panel edge, one level deeper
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
wait_for 'where c\.email'  # the selected item as dim ghost text after the cursor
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

# 16 DELETE without WHERE asks first; n cancels and the row from 07 is still there
clear_editor
typ 'delete from shop.notes'
keys F5
wait_for 'Destructive statement'
wait_for 'DELETE without WHERE on docker-pg'
shot 16-confirm-destructive
keys n
gone 'Destructive statement'
wait_for 'statement not run'
clear_editor
paste "select count(*) as after_cancel from shop.notes;"
keys F5
wait_for 'after_cancel │'
read -r x y < <(pos 'after_cancel │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 1 +│' || { echo 'cancel ran the delete' >&2; exit 1; }

clear_editor
paste "select count(*) as before_undo from shop.notes where body = 'screenshot';"
keys F5
wait_for 'before_undo │'
clear_editor
paste "delete from shop.notes where body = 'screenshot';"
keys F5
wait_for '1 row affected'
clear_editor
paste "select count(*) as after_undo from shop.notes where body = 'screenshot';"
keys F5
wait_for 'after_undo │'
read -r x y < <(pos 'after_undo │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 0 +│' || { echo 'undo failed' >&2; exit 1; }

# 17 unsafe mode (F8): DELETE without WHERE runs with no dialog. shop.notes is empty again
# here (seed state), so it removes only the throwaway row inserted first.
clear_editor
paste "insert into shop.notes (body) values ('unsafe-mode');"
keys F5
wait_for '1 row affected'
keys F8
wait_for ' UNSAFE  unsafe mode'
clear_editor
typ 'delete from shop.notes'
keys F5
# A dialog would leave the F8 message in the status bar; the run replaces it.
wait_for ' UNSAFE  docker-pg/test \(postgres\)'
wait_for '1 row affected'
if screen | grep -q 'Destructive statement'; then echo 'unsafe mode asked' >&2; exit 1; fi
shot 17-unsafe-mode
keys F8
wait_for 'safe mode: destructive statements ask first'
gone 'UNSAFE'
clear_editor
paste "select count(*) as after_unsafe from shop.notes;"
keys F5
wait_for 'after_unsafe │'
read -r x y < <(pos 'after_unsafe │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 0 +│' || { echo 'notes not empty' >&2; exit 1; }

# 22 cell edit: c on the note of order 2, a new value, Ctrl-S. The grid changes in place
# and a fresh SELECT shows the stored value; then the seeded 'gift' is put back the same way.
clear_editor
paste 'select * from shop.orders order by id;'
keys F5
wait_for ' 3 rows · [0-9]+ ms '
leave_editor
keys Down End c
wait_for 'Edit shop.orders.note'
wait_for 'Ctrl-S/Ctrl-Enter/F5: save'
typ ' wrapped'
wait_for 'gift wrapped'
shot 22-edit-cell
keys C-s
wait_for 'saved shop.orders.note · 1 row updated'
gone 'Edit shop.orders.note'
wait_for '│ gift wrapped'
keys 3
clear_editor
paste "select note as stored_note from shop.orders where id = 2;"
keys F5
wait_for 'stored_note'
wait_for '│ gift wrapped'
clear_editor
paste 'select * from shop.orders order by id;'
keys F5
wait_for ' 3 rows · [0-9]+ ms '
leave_editor
keys Down End c
wait_for 'Edit shop.orders.note'
keys -N 8 BSpace
gone 'gift wrapped'
keys C-s
wait_for 'saved shop.orders.note · 1 row updated'
keys 3
clear_editor
paste "select count(*) as gift_back from shop.orders where id = 2 and note = 'gift';"
keys F5
wait_for 'gift_back │'
read -r x y < <(pos 'gift_back │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 1 +│' || { echo 'edit not restored' >&2; exit 1; }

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
keys 1 Down Down Enter  # past the "test" group header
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
typ stagingpg
keys Left Left
typ -  # inserted at the cursor
wait_for "Name +staging-pg"
keys Tab Tab
keys -N 20 BSpace
typ db.staging.example
keys Tab Tab
typ app_user
keys Tab Tab
typ staging
wait_for 'Group +staging'
keys Left Left Left  # the cursor into the middle of the field, for the shot
shot 14-add-connection
keys Escape
gone 'Ctrl-T: test'

# 19 collapse the groups local and test with mouse clicks; the open docker-mysql-ro is
# hidden, so its dot is on the test header. Then expand both with the keyboard.
read -r x y < <(pos '▾ local'); click "$x" "$y"
wait_for '▸ local \(1\)'
read -r x y < <(pos '▾ test'); click "$x" "$y"
wait_for '▸ test \(1\) ●'
gone 'docker-mysql-ro mysql'
wait_for 'docker-pg-prod'
shot 19-groups-collapsed
keys Right  # the selection is on the test header
wait_for 'docker-mysql-ro mysql ro'
keys Up Right
wait_for '▾ local'
wait_for '  docker-pg postgres'

# 18 production: DELETE without WHERE needs the connection name typed. A throwaway row
# first (an INSERT on production asks y/n), so a wrongly run delete would show.
keys -N 5 Down
keys Enter
wait_for '● docker-pg-prod'
wait_for ' PROD  connected to docker-pg-prod'
keys 3
clear_editor
paste "insert into shop.notes (body) values ('prod-scene');"
keys F5
wait_for 'Write on production'
keys y
wait_for '1 row affected'
clear_editor
typ 'delete from shop.notes'
keys F5
wait_for 'Destructive statement on production'
wait_for 'type docker-pg-prod to run'
typ 'docker-pg'
keys Enter
gone 'Destructive statement on production'
wait_for 'statement not run'
# Unsafe mode has no effect on production: the dialog still comes.
keys F8
wait_for ' PROD  UNSAFE  unsafe mode: no effect on production'
keys F5
wait_for 'Destructive statement on production'
keys Escape
gone 'Destructive statement on production'
keys F8
gone 'UNSAFE'
keys F5
wait_for 'Destructive statement on production'
typ 'docker-pg-p'
wait_for 'to run: docker-pg-p +│'  # the cursor (reversed) after the name
shot 18-prod-confirm
keys Escape
gone 'Destructive statement on production'
clear_editor
paste "select count(*) as prod_kept from shop.notes;"
keys F5
wait_for 'prod_kept │'
read -r x y < <(pos 'prod_kept │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 1 +│' || { echo 'production delete ran' >&2; exit 1; }
clear_editor
paste "delete from shop.notes where body = 'prod-scene';"
keys F5
wait_for 'Write on production'
keys y
wait_for '1 row affected'

# Editor keys as tmux sends them (no screenshot). tmux has no C-BSpace: terminals send
# Ctrl-H (0x08) for it; C-/ goes out as 0x1f, C-S-k as Ctrl-K.
above() { local a b; read -r _ a < <(pos "$1"); read -r _ b < <(pos "$2"); [ "$a" -lt "$b" ]; }
clear_editor
paste 'select keycheck1
from keycheck2'
wait_for 'from keycheck2'
keys M-Up
for _ in $(seq 50); do above keycheck2 keycheck1 && break; sleep 0.1; done
above keycheck2 keycheck1 || { echo 'Alt-Up did not move the line' >&2; exit 1; }
keys C-S-k
gone 'from keycheck2'
keys C-z
wait_for 'from keycheck2'
clear_editor
typ 'select abc'
keys C-h
gone 'select abc'
typ x
wait_for 'select x'
keys C-Left S-Right
typ y
wait_for 'select y'
keys C-/
wait_for '-- select y'
keys C-a C-c
wait_for 'copied 11 chars'
clear_editor
paste "select count(*) as prod_clean from shop.notes;"
keys F5
wait_for 'prod_clean │'
read -r x y < <(pos 'prod_clean │' 36)
screen | sed -n "$((y + 2))p" | grep -qE '│ 0 +│' || { echo 'notes not empty' >&2; exit 1; }
leave_editor

# 15 help
keys '?'
wait_for 'jump to panel'
shot 15-help
keys Escape
gone 'jump to panel'

# 21 a connection without a database: every database at the root, postgres current and
# open; Enter on test makes it current (second connection) and opens it.
keys 1
keys -N 20 Down  # docker-pg-all, the last row
keys Enter
wait_for '● docker-pg-all'
keys 2
wait_for '▾ postgres \(current\)'
wait_for '▸ test'
keys Down Down Enter  # past public, onto test
wait_for '▾ test \(current\)'
wait_for 'using database test'
wait_for '▸ shop'
read -r x y < <(pos '▸ shop'); click "$x" "$y"
wait_for '▸ customers'
keys 3
clear_editor
paste 'select current_database();'
keys F5
wait_for ' 1 rows · [0-9]+ ms '
wait_for '│ test +│'
leave_editor
keys 2
wait_for 'docker-pg-all/test \(postgres\)'
shot 21-databases
# Back to docker-pg-prod for scene 20.
keys 1 Up Up Enter
wait_for ' PROD  connected to docker-pg-prod'

# 20 resized panels (last scene, sizes not restored): a 40-row result, then the
# Editor/Results border dragged up with the mouse and the left column widened with
# Shift-F7, so more rows show and the index and foreign-key lines are not clipped.
keys 2
wait_for '▸ shop'
read -r x y < <(pos '▸ shop'); click "$x" "$y"
wait_for '▸ orders'
read -r x y < <(pos '▸ orders'); click "$x" "$y"
wait_for 'orders_customer_id_fkey'
keys 3
clear_editor
paste "select 'row' || g as label, g * g as square from generate_series(1, 40) g;"
keys F5
wait_for ' 40 rows · [0-9]+ ms '
if screen | grep -q 'row22'; then echo 'row22 fits before the resize' >&2; exit 1; fi
read -r x y < <(pos '[4] Results')
drag "$((x + 6))" "$((y - 1))" "$((x + 6))" 4
wait_for 'row22'
keys -N 29 S-F7  # the tree is one level deeper than the old 27
wait_for 'FOREIGN KEY \(customer_id\) REFERENCES shop\.customers\(id\)'
wait_for 'orders_customer_idx \(customer_id\)'
shot 20-resized-panels
keys C-q
wait_for 'EXITED 0'
