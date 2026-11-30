# Shared by scenes.sh and lsp-video.sh (sourced, runs inside the container): builds
# db-xctr, writes a throwaway config, and defines the tmux helpers. The caller starts the
# tmux session `s` on server $T. `shot NAME` writes $OUT/NAME.svg (default: next to this file).
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OUT=${OUT:-$HERE}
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
group = "local"

[[connection]]
name = "docker-mysql-ro"
kind = "mysql"
host = "mysql"
port = 3306
user = "test"
database = "shop"
read_only = true
group = "test"

# The same Postgres again, as a writable production connection (red, extra confirmations).
[[connection]]
name = "docker-pg-prod"
kind = "postgres"
host = "postgres"
port = 5432
user = "test"
database = "test"
group = "prod"

# No database: the Schema panel lists every database of the server.
[[connection]]
name = "docker-pg-all"
kind = "postgres"
host = "postgres"
port = 5432
user = "test"
group = "browse"
EOF

T="tmux -f /dev/null -L shots"
$T kill-server 2>/dev/null || true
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
# A left-button drag from ($1, $2) to ($3, $4): press, one motion with the button held
# (SGR button 32), release.
drag() {
  local a=$(($1 + 1)) b=$(($2 + 1)) c=$(($3 + 1)) d=$(($4 + 1)) seq
  seq=$(printf '\e[<0;%d;%dM\e[<32;%d;%dM\e[<0;%d;%dm' $a $b $c $d $c $d)
  $T send-keys -t s -l -- "$seq"
}
shot() {
  sleep 0.3  # let the last redraw land; the content was already checked by wait_for
  $T capture-pane -p -e -N -t s > "/tmp/$1.ans"
  python3 "$HERE/ansi2svg.py" "/tmp/$1.ans" "$OUT/$1.svg" $COLS $ROWS
  echo "wrote $1.svg"
}
clear_editor() { keys -N 400 BSpace; wait_for 'Type SQL here'; }
# A lone Esc followed at once by another key reads as Alt+key (as in any terminal): wait.
leave_editor() { keys Escape; wait_for 'Enter: view cell'; }
