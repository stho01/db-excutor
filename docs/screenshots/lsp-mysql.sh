#!/usr/bin/env bash
# Runs inside the container (`pwsh docs/screenshots/make.ps1 -LspMysql`): db-xctr with the real sqls server against
# the compose MySQL, read-only connection. Checks that sqls starts for it and that an item
# only sqls offers (the system schema information_schema, which the built-in engine skips)
# appears. Prints the screen at each step; no images.
source "$(dirname "$0")/lib.sh"  # builds, config, helpers

$T new-session -d -s s -x $COLS -y $ROWS \
  "env DBXCTR_PASSWORD_DOCKER_MYSQL_RO=test DBXCTR_SQLS=/opt/sqls/sqls $BIN; echo EXITED \$?; sleep 600"
$T set -g status off

wait_for 'not connected'
keys Down Down Enter  # past the "test" group header
wait_for 'connected to docker-mysql-ro · sqls'
screen | tail -n 1
keys 3
wait_for 'Type SQL here'
typ 'select table_name from in'
wait_for 'information_schema +schema'  # sqls's item, with sqls's detail
screen
keys Tab
wait_for '│select table_name from information_schema'
typ '.'
wait_for 't ADMINISTRABLE_ROLE_AUTHORIZATIONS +table'
typ 'TABLES'
wait_for 't TABLES +table'
screen
keys Escape
gone 't TABLES +table'
typ ' where table_s'
wait_for 'c TABLE_SCHEMA'
screen
keys C-q
wait_for 'EXITED 0'
echo "sqls against MySQL: ok"
