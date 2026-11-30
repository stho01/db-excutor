# db-xctr

A terminal database client for PostgreSQL and MySQL. It is inspired by DataGrip and uses a
lazydocker-style layout: a column of panels on the left, the editor and results on the right,
and a status bar with key hints at the bottom.

```
┌[1] Connections ┐┌[3] Editor ──────────────────────────┐
│ ● prod (ro)    ││ select * from users where ...       │
│   local-pg     ││                                     │
├[2] Schema ─────┤├[4] Results ─────────────────────────┤
│ ▾ public       ││ id │ email          │ created_at    │
│   ▾ users      ││ 1  │ a@example.com  │ 2026-01-01    │
│     id int4    ││                                     │
└────────────────┘└─────────────────────────────────────┘
 status: connection · read-only · rows · time · key hints
```

## Features

- Saved connections for PostgreSQL and MySQL, added, edited and deleted inside the app.
- Read-only connections (a guardrail, see below).
- Schema tree loaded lazily: databases (Postgres), schemas, tables and views, columns, indexes,
  foreign keys. A Postgres connection without a database lists every database it can connect to.
- Multi-line SQL editor with syntax colouring. Runs the selection, or the statement under the cursor.
- Scrollable result grid, cell viewer (JSON and XML values pretty-printed), copy of a cell or
  row, CSV export, editing a cell of a single-table result (see Editing cells).
- Running queries can be cancelled. Results are capped at 1000 rows; for a single read-only
  query the server stops producing rows once the cap is passed.
- Schema-aware autocompletion, plus suggestions from the `sqls` language server if installed.
- Searchable query history.
- Mouse support: click to focus, select, open and place the cursor; the wheel scrolls.
- Adjustable panel sizes: drag a border or use F6 / F7 (sizes reset at every start).
- Runs on Linux and Windows.

## Build and install

Needs a recent stable Rust toolchain (the crate uses edition 2024, so Rust 1.85 or newer).

```
cargo build --release
```

The binary is `target/release/db-xctr` (`db-xctr.exe` on Windows). Copy it to a directory on
your PATH, or run `cargo install --path .`.

On Windows, `install.ps1` does this for you, for the current user and without administrator
rights: it copies the binary to `%LOCALAPPDATA%\Programs\db-xctr`, adds that folder to the
user PATH and lists db-xctr under Installed apps, where it can also be uninstalled. It uses a `db-xctr.exe` next to the script (the release zip), otherwise it builds
one with cargo. Run it again to upgrade.

```
.\install.ps1              # install or upgrade from this folder
.\install.ps1 -Uninstall   # remove; connections and saved passwords are kept
db-xctr --update           # fetch and install the latest GitHub release
db-xctr --version
```

`db-xctr --update` (the same as `install.ps1 -Update`) asks GitHub for the latest release,
downloads the Windows zip, checks its SHA-256 against the one GitHub reports and installs it.
It works while db-xctr is running in another window; that window keeps the old version until
it is restarted. Windows only; on Linux download the release archive.

If PowerShell refuses to run the script: `powershell -ExecutionPolicy Bypass -File install.ps1`.

## Quick start

Run `db-xctr`. Press `a` in the Connections panel to add a connection, fill in the form and
press Enter to save. Ctrl-T in the form tests the connection without saving. Select a
connection in the list and press Enter to connect. Then go to the editor (`3`), type a query
and press F5.

You can also write `connections.toml` by hand (locations below):

```toml
[[connection]]
name = "local-pg"
kind = "postgres"        # "postgres" or "mysql"
host = "127.0.0.1"
port = 5432
user = "me"
database = "app"         # optional; Postgres: defaults to "postgres"
read_only = false        # optional, default false
tls = "prefer"           # optional: disable, prefer (default), require, verify-full
group = "local"          # optional, see below

[[connection]]
name = "prod"
kind = "mysql"
host = "db.example.com"
port = 3306
user = "reader"
read_only = true
tls = "verify-full"
group = "prod"
```

`group` (the Group field in the form) sorts the Connections panel into groups such as
`prod`, `test` or `local`: connections without a group come first, then each group under its
name, in the order its first connection appears in the file. A group header folds and
unfolds (Enter, Space, Right/Left or a click); folding lasts for the session only. The group
`prod` or `production` (any case) is special: it is drawn red, and writable connections in
it get extra confirmations (see Production below). Any other group is only for display.

## Files

| File | Linux | Windows |
|------|-------|---------|
| `connections.toml` | `~/.config/db-xctr/` | `%APPDATA%\db-xctr\config\` |
| `history.jsonl` | `~/.local/share/db-xctr/` | `%APPDATA%\db-xctr\data\` |

On Linux, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` are honoured.

## Passwords

Passwords are never written to `connections.toml` or to the history. When you connect, the
password is looked up in this order:

1. The environment variable `DBXCTR_PASSWORD_<NAME>`. `<NAME>` is the connection name in upper
   case, with every character other than an ASCII letter or digit replaced by `_`. The
   connection `local-pg` uses `DBXCTR_PASSWORD_LOCAL_PG`.
2. The OS keyring (Windows Credential Manager, Secret Service on Linux): service `db-xctr`,
   account = connection name.
3. A prompt. Tab in the prompt toggles saving the password to the keyring after a successful
   connect.

The connection form can also save a password to the keyring. If no keyring is available (for
example a Linux session without a Secret Service), the app says so once and falls back to the
prompt.

## Read-only connections

Tick "Read-only" in the form, or set `read_only = true`. This is a guardrail, not a security
boundary. It has two layers:

1. Server session: the session is set read-only on connect (Postgres
   `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY`, MySQL
   `SET SESSION TRANSACTION READ ONLY`), so the server rejects writes.
2. Client statement check: every statement must start with an allow-listed keyword (`SELECT`,
   `SHOW`, `EXPLAIN`, `DESCRIBE`, `DESC`, `WITH`, `VALUES`, `TABLE`). This stops a user from
   switching layer 1 off with a `SET`. `EXPLAIN ANALYZE` is only allowed for statements that
   are themselves allowed. The check reads the input once for each way the server may lex it
   (backslash escapes on or off: MySQL `NO_BACKSLASH_ESCAPES`, Postgres
   `standard_conforming_strings` and `E'...'`; MySQL `#`, `--` and `/*! */` comments) and
   rejects it if any reading sees a statement that is not allowed. So a `;` after an escaped
   quote, as in `select 'it\'s; ok'`, is rejected on a read-only connection even where the
   server would read one string.

Neither layer replaces permissions. For real protection, connect with a database user that has
no write privileges.

## Production

While connected to a connection in the group `prod` or `production`, the status bar shows a red
`PROD`. On a writable production connection unsafe mode (F8) has no effect: a destructive
statement asks you to type the connection name and press Enter (anything else cancels), and
any other statement that is not read-only (INSERT, UPDATE with WHERE, CREATE, ...) asks y/n.
Read-only production connections work like any read-only connection.

## TLS

The `tls` setting follows libpq semantics:

| Mode | Behaviour |
|------|-----------|
| `disable` | No TLS. |
| `prefer` | TLS if the server offers it, otherwise plaintext. Default. |
| `require` | TLS or fail. |
| `verify-full` | TLS, and the certificate is verified against the public root certificates (Mozilla set) and the host name. |

`prefer` and `require` encrypt the connection but do not verify the server certificate. They
protect against eavesdropping, not against a man-in-the-middle attack. Only `verify-full`
checks who you are talking to. There is no option for a custom CA certificate, so a server
with a private CA or a self-signed certificate cannot be used with `verify-full`.

## Keybindings

The status bar shows the keys for the focused panel. `?` opens the full list.

### Global

| Key | Action |
|-----|--------|
| `1` `2` `3` `4` | Focus Connections, Schema, Editor, Results (not while the editor has focus) |
| Tab / Shift-Tab | Next / previous panel (not in the editor) |
| F1 | Show the status message in full, wrapped and scrollable (`j` / `k`, `y` copies). A message too long for the status bar ends in `… F1: full message`; an error popup also offers it. Works over popups too |
| F2 | Query history (any panel) |
| F8 | Toggle safe / unsafe mode (any panel, not while a popup is open). Unsafe mode runs destructive statements without asking and shows a red `UNSAFE` in the status bar; not on production connections, which always ask. It lasts only until the app exits: every start is in safe mode. Read-only connections still reject writes in both modes |
| F6 / F7 | Make the focused panel one row shorter / taller (moves the border between it and the other panel of its column; any panel, not while a popup is open) |
| Shift-Alt-Up / Shift-Alt-Down | Move that same border one row up / down: Down makes a top panel taller, Up makes a bottom panel taller |
| Shift-Alt-Left / Shift-Alt-Right | Move the border between the left and right columns two columns left / right (same as Shift-F6 / Shift-F7) |
| Shift-F6 / Shift-F7 | Make the left column two columns narrower / wider (F18 / F19, which some terminals send for these, too) |
| `?` | Toggle help (not in the editor); Esc closes it |
| `q` | Quit (not in the editor) |
| Ctrl-C | Cancel the running query; otherwise close the topmost popup; otherwise quit (in the editor: copy the selection, never quit) |
| Ctrl-Q | Quit from anywhere |

### Connections

| Key | Action |
|-----|--------|
| Up / Down, `k` / `j` | Move (group headers included) |
| Enter | Connect; on a group header fold / unfold it |
| Space | On a group header: fold / unfold |
| Right / Left | On a group header: unfold / fold. Left on a grouped connection goes to its header |
| `d` | Disconnect |
| `a` / `e` / `x` | Add / edit / delete (delete asks for confirmation) |

In the connection form: Tab/Down and Shift-Tab/Up move between fields, Space toggles choice
fields (kind, read-only, TLS, save password), Enter saves, Ctrl-T tests, Esc cancels.

Text fields in popups (connection form, password prompt, CSV export path, history filter, the
connection name to type on production) edit at a cursor: Left / Right, Home / End,
Ctrl-Left / Ctrl-Right by word, Backspace / Delete, Ctrl-Backspace (Ctrl-W, Ctrl-H) and
Ctrl-Delete delete a word; typing and pasting insert at the cursor.

### Schema

Postgres: the root lists databases. With a database in the connection only that one,
without one every database you can connect to (no templates). The current database, the one
queries, completion and `sqls` use, is marked `(current)`, shown after the connection name in
the status bar and opened at connect. Expanding another database opens a second connection to
it (same settings, read-only included) for browsing; Enter on it makes it current (not while a
query runs). Every such connection is closed on disconnect. MySQL lists databases at the root
as before.

| Key | Action |
|-----|--------|
| Up / Down, `k` / `j` | Move |
| Right / Left | Expand / collapse |
| Enter | Toggle; on a Postgres database that is not current: make it current and expand it |
| `r` | Reload the selected node (on a column: its table). It and the nodes open below it stay open and reload too; the selection stays on its node, nodes that are gone disappear. A Postgres database reloads over its open connection |
| `s` | Run `SELECT * ... LIMIT 100` on the selected table |

### Editor

Plain keys are typed, so the global keys above do not apply. The keys work like an ordinary
(VS Code style) editor.

| Key | Action |
|-----|--------|
| F5, Ctrl-R, Ctrl-Enter | Run the selection, or the statement under the cursor |
| y / n | On a writable connection, DROP, TRUNCATE, ALTER and DELETE or UPDATE without WHERE ask first (not in unsafe mode, F8): y runs; n, Esc, Enter or Ctrl-C cancel. On a writable production connection: see Production |
| Arrows, Ctrl-Left / Ctrl-Right | Move by character / word |
| Home / End, Ctrl-Home / Ctrl-End, PgUp / PgDn | Line start / end, document start / end, page |
| Shift + any move, mouse drag | Select |
| Ctrl-A | Select all |
| Ctrl-C / Ctrl-X / Ctrl-V | Copy / cut / paste the selection (copy and cut also go to the system clipboard by OSC 52; Ctrl-V pastes the editor's own clipboard, the terminal's paste inserts the system one). Ctrl-C with nothing selected does nothing; it never quits here |
| Ctrl-Z, Ctrl-Y / Ctrl-Shift-Z | Undo, redo |
| Ctrl-Backspace, Ctrl-W, Ctrl-H, Alt-Backspace | Delete the word left |
| Ctrl-Delete, Alt-D | Delete the word right |
| Tab / Shift-Tab | Indent (4 spaces) / outdent; with several lines selected, each line |
| Enter | New line with the indentation of the current one |
| Ctrl-/ | Toggle `-- ` comments on the line or the selected lines |
| Ctrl-D | Duplicate the line or the selected lines |
| Alt-Up / Alt-Down | Move the line or the selected lines up / down |
| Ctrl-Shift-K (Ctrl-K) | Delete the line or the selected lines |
| Ctrl-Space, Ctrl-N | Open completion (it also opens while you type) |
| Up / Down, Ctrl-P / Ctrl-N, PgUp / PgDn | Choose a completion |
| Enter, Tab | Accept the completion |
| Esc | Close the completion list; otherwise leave the editor (focus goes to Results) |

Typing, pasting, Backspace or Delete with a selection replaces or deletes it. Terminals differ
in what they send for Ctrl-Backspace (often Ctrl-H), Ctrl-/ (often Ctrl-_ or Ctrl-7) and
Ctrl-Shift-Z/K (often the same as without Shift, so use Ctrl-Y to redo); the alternatives are
accepted. Where the terminal
supports the kitty keyboard protocol it is switched on, so Ctrl-Enter and the others arrive
as themselves.

### Results

| Key | Action |
|-----|--------|
| Arrows, `h` `j` `k` `l` | Move the cell cursor |
| PgUp / PgDn | Page up / down |
| Home / End | First / last column |
| `g` / `G` | First / last row |
| Enter | Show the full cell value (Up/Down/PgUp/PgDn scroll it, `y` copies what is shown, any other key closes). JSON and XML values are shown indented; `f` toggles formatted / raw |
| `c` | Edit the cell (see Editing cells): Ctrl-S, Ctrl-Enter or F5 saves, Ctrl-N saves NULL, Enter is a new line, Esc cancels |
| `y` / `Y` | Copy the cell / the row (tab-separated) |
| `e` | Export the loaded rows as CSV |
| Esc | Cancel the running query |

### Mouse

| Action | Effect |
|--------|--------|
| Click a panel | Focus it |
| Click a connection, click it again | Select it, then connect |
| Click a group header | Fold / unfold it |
| Click a schema row; click the selected row or its arrow | Select it; expand or collapse |
| Click in the editor | Place the cursor |
| Click a result cell | Select it |
| Click a completion item | Accept it |
| Wheel | Scroll the panel under the pointer (also the completion and history lists) |
| Shift-wheel, horizontal wheel | Scroll result columns |
| Drag the bottom border of Connections or Editor, or the right border of the left column | Resize the panels. Each panel keeps at least 3 rows; the left column at least 16 columns, the right side 20. Proportions are kept when the terminal is resized; sizes reset at every start |
| Click a popup button | Press it. In the history list, a click selects a row and a click on the selected row inserts it |
| Click outside a popup | Closes the password prompt, delete and run confirmations, export prompt and history. The connection form and the cell edit popup ignore outside clicks so they do not lose input |

## Autocompletion

The built-in completion knows SQL keywords and the tables, views and columns of the connected
database. It understands table aliases, CTEs (`WITH t AS (...)`, also nested, and with a
column list `WITH t(a, b)`) and subqueries in FROM (`(SELECT ...) s`): their output columns are
offered after `t.` / `s.` and in column positions, and a CTE name is offered as a table. Output
columns come from the select list: plain columns and aliases; an expression without an alias
is left out, and `*` / `x.*` is expanded from the tables it reads when they are loaded (if one
is not, that CTE or subquery offers nothing). It does not show column types.

While the list is open, the rest of the selected suggestion is shown dimmed after the cursor
(ghost text) when nothing follows the cursor on the line; Enter or Tab inserts it.

In a column position (the select list, WHERE, ON, ...) the list of the statement's columns
also opens after a space, comma or deletion, with nothing typed yet; there Enter stays a
newline unless you choose an item, Tab inserts it. Before the FROM is written, the columns of
all tables loaded so far are offered.

If the `sqls` language server is found, it is started for the connection and its suggestions
are added after the built-in ones. It is found through the `DBXCTR_SQLS` environment variable
(a path to the program), or else as `sqls` on `PATH`. If it does not start or stops answering,
the app says so and keeps using the built-in completion. The database password is passed to
`sqls` over its stdin only.

The integration was checked with the real `sqls` (v0.2.48, built from source) against the
Postgres and MySQL test databases in the screenshot container (`docs/screenshots/`: the
`lsp-completion` video for Postgres, `make.ps1 -LspMysql` for MySQL), and its protocol handling
against a fake server in the unit tests.

## History and export

F2 opens the query history. Type to filter, Up/Down to choose, Enter to insert the statement
into the editor. The history keeps the last 1000 statements with time, connection name,
success flag and duration. It stores the SQL text as typed and never a password, so do not
put secrets in statements.

In the Results panel, `e` writes the loaded rows to a CSV file (UTF-8, RFC 4180, CRLF line
ends, NULL as an empty field). The prompt suggests `./result-<timestamp>.csv`. An existing file
is only overwritten after a second Enter. If the result was cut at 1000 rows, only the loaded
rows are exported.

## Editing cells

In the Results panel, `c` opens the selected cell's value (raw, never the formatted JSON/XML
view) in an edit popup. Ctrl-S, Ctrl-Enter or F5 saves, Ctrl-N saves NULL, Esc cancels. A value
that did not change saves nothing; a NULL cell opens empty, and saving it empty keeps it NULL.

Saving runs exactly one statement,
`UPDATE schema.table SET column = 'value' WHERE key1 = 'old value' [AND key2 = ...]`, through
the same checks as a statement from the editor: the read-only check, the production
confirmation (which shows the UPDATE), history. It must report exactly one row: then the cell
changes in place and the grid keeps its selection. With 0 rows ("row not found") or an error
the grid stays as it was; rerun the query. When the server refuses the UPDATE with an error,
the edit popup opens again with what you typed, so you can correct it. The grid shows the value
as typed, not as the server stored it (e.g. `8.5` in a `numeric(10,2)` column is stored as
`8.50`).

A result is editable only when all of these hold, otherwise `c` says why:

- the connection is not read-only and no query is running;
- it came from one statement `SELECT <list> FROM [schema.]table [alias] [WHERE ...]
  [ORDER BY ...] [LIMIT ...] [OFFSET ...]`: no JOIN, no second table, subquery, UNION,
  GROUP BY, DISTINCT, window or CTE;
- `<list>` is `*`, `alias.*` or plain column names (optionally `table.` or `alias.`), no
  expressions, no `AS`, no column twice;
- the table (not a view) has a primary key and all of its columns are in the result, and the
  row's key has no NULL. Postgres tables with inheritance children are not editable;
- the result is from the current database of the connection (switch back to edit it).

Values are written as SQL string literals and the server converts them to the column type, so
a value the column type does not accept is an error from the server. A value cannot contain a
NUL character. On MySQL, cells and keys holding binary (non-UTF-8) data are not editable.

MySQL connections ask the server for matched rows (`CLIENT_FOUND_ROWS`), so an UPDATE that
sets a value it already had still counts its row, as on Postgres. This applies to UPDATEs run
from the editor too.

## Terminal notes

- Many terminals do not report Ctrl-Enter as a distinct key. Use F5 or Ctrl-R to run.
- Copying (`y`, `Y`) uses the OSC 52 escape sequence, so the terminal must support it and have
  it enabled. Over SSH or in tmux you may have to turn it on in the terminal or tmux settings.
- Mouse features need a terminal that reports mouse events.

## Development

```
docker compose up -d --wait     # Postgres (port 55432) and MySQL (port 53306), seeded
cargo test                      # unit tests, no database needed
cargo test -- --ignored         # integration tests, need the databases above
cargo clippy --all-targets -- -D warnings
cargo fmt
```

The credentials in `docker-compose.yml` are for local tests only. One ignored test,
`real_keyring_round_trip`, writes and deletes an entry in the real OS keyring.

The UI talks to databases only through the `Driver` trait in `src/db/mod.rs`. The `docs/`
directory has the goals, plan and progress notes.

## Known limitations

- The row cap stops the server only for a single `SELECT` / `WITH` / `VALUES` / `TABLE`
  statement with no INSERT, UPDATE, DELETE, MERGE, INTO, CALL, COPY, LOCK or DO in it. For
  anything else (several statements, `UPDATE ... RETURNING`, a data-modifying CTE) the
  statement runs to the end and the rows past 1000 are read and dropped, so a write is never
  cut short. On MySQL a query with its own LIMIT above 1000 is not stopped either. On Postgres
  the stop is a cancel request: a SELECT that calls a function that writes is rolled back when
  it is stopped.
- The editor splits statements the way the server does by default (MySQL with backslash
  escapes, Postgres `standard_conforming_strings` on); a session that changed `sql_mode` or
  `standard_conforming_strings` can split differently.
- CI builds and tests on Linux and Windows on every push, and the integration tests run against
  the databases on Linux. Keyboard and mouse handling is covered by tests and by the scripted
  tmux runs in `docs/screenshots/`, but has had little use in real terminals.

## Not supported yet

- SSH tunnels
- Manual transactions (every statement auto-commits)
- Multiple editor tabs
- SQLite and other databases (the `Driver` trait is meant to make them addable)

## License

MIT, see [LICENSE](LICENSE).
