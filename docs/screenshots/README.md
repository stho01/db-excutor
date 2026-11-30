# Screenshots

These images come from the real `db-xctr` binary (Linux debug build) running in a real
pseudo-terminal: tmux inside a Docker container on the docker compose network, against the
compose Postgres and MySQL databases with their seed data. The script sends real key
presses, bracketed pastes and SGR mouse reports (clicks), waits for the text each scene
expects on screen (a timeout fails the run), and saves the screen with
`tmux capture-pane -e`. `ansi2svg.py` turns that ANSI text into an SVG, and headless Edge or
Chrome turns the SVG into a PNG.

So they show exactly the characters and colours the app sent to the terminal. They are not
photos of a terminal window: the font, the colour palette (a dark xterm-like theme in
`ansi2svg.py`) and the box-drawing lines are drawn by the converter, not by a terminal
emulator.

| Image | Shows |
|-------|-------|
| `01-connections` | Connection list in groups (`docker-pg` under `local`, `docker-mysql-ro` under `test`, `docker-pg-prod` in red under `prod`: the same Postgres again, writable; `docker-pg-all` under `browse`: the same Postgres without a database), nothing connected; `docker-mysql-ro` has the `ro` marker |
| `02-password-prompt` | Masked password prompt for `docker-pg` with its cursor; the status bar has the "keyring unavailable" note (no Secret Service in the container), too long for the bar, so it ends in `… F1: full message` |
| `03-schema-tree` | The configured database `test` (current) at the root, its schema `shop` and table `orders` expanded by mouse clicks: columns with types and PK, indexes, foreign key, the view |
| `04-query-results` | Multi-line JOIN, 3 result rows with NULL cells, a cell selected by a mouse click, row count and time in the footer |
| `05-complete-columns` | Completion of columns after the alias `c.`; the selected `email` as dim ghost text after the cursor |
| `06-complete-tables` | Completion of tables and the view after `from shop.`, with the selected one as ghost text |
| `07-write-ok` | `insert` on the normal Postgres connection: "1 rows affected" (the script deletes the row again and checks it is gone) |
| `08-cell-popup` | Cell viewer (Enter on a cell) |
| `09-mysql-readonly-select` | Read-only MySQL connection: tree of `shop`, a SELECT with results, "read-only" in the status bar |
| `10-readonly-rejected` | An UPDATE on the read-only connection rejected, red error in Results |
| `11-query-error` | Error for a missing table |
| `12-history` | Query history (F2) with the statements run so far, a failed one marked |
| `13-export-prompt` | CSV export prompt from Results (not written) |
| `14-add-connection` | Add-connection form, partly filled in, with a Group; the name was typed as `stagingpg` and the `-` inserted at the cursor moved left, and the cursor stands in the middle of the Group field |
| `15-help` | Help popup (`?`) |
| `16-confirm-destructive` | `delete from shop.notes` (no WHERE) on the normal Postgres connection asks first; the script answers n and checks the row from `07` is still there |
| `17-unsafe-mode` | F8 turned unsafe mode on: red `UNSAFE` in the status bar, and `delete from shop.notes` (no WHERE) ran with no confirmation, removing only a throwaway row the script inserted just before; then F8 back to safe mode |
| `18-prod-confirm` | `delete from shop.notes` on `docker-pg-prod`: red `PROD` in the status bar and the dialog that wants the connection name typed, partly typed. Before the shot the script inserts a throwaway row (the INSERT asks y/n), types a wrong name and checks the delete did not run, and checks the dialog still comes in unsafe mode; after it, Esc, then it deletes the throwaway row (y/n) and checks `shop.notes` is empty |
| `22-edit-cell` | `c` on the `note` of order 2 in `select * from shop.orders`: the edit popup with the raw value and ` wrapped` typed. After the shot the script saves with Ctrl-S, waits for the cell to change in place and the "saved" status, checks the value with a fresh SELECT, then puts the seeded `gift` back the same way and checks it |
| `19-groups-collapsed` | Groups `local` and `test` folded by mouse clicks: `▸ local (1)`, `▸ test (1)` with the connected dot of the hidden `docker-mysql-ro`; then unfolded with Right |
| `21-databases` | `docker-pg-all` (no database): `postgres` and `test` at the root, `postgres` opened at connect; Enter on `test` made it current through a second connection, `select current_database()` returns `test` and the status bar shows `docker-pg-all/test`; then the script reconnects to `docker-pg-prod` for `20` |
| `20-resized-panels` | Panels resized (last scene): a 40-row result, the Editor/Results border dragged up with the mouse (SGR press, motion with the button held, release) so Results shows 25 rows instead of 17, and the left column widened with Shift-F7 so the index and foreign-key lines of `orders` are no longer clipped |

Before the help shot the script also checks editor keys as tmux sends them, without a
screenshot: Alt-Up moves a line, Ctrl-Shift-K (sent as Ctrl-K) deletes it, Ctrl-Z brings it
back, Ctrl-H (what terminals send for Ctrl-Backspace; tmux has no `C-BSpace`) deletes a word,
Ctrl-Left and Shift-Right select a word that typing replaces, Ctrl-/ (sent as 0x1f) comments
the line, and Ctrl-A Ctrl-C copies it.

## LSP completion video

`lsp-completion.mp4` (and `lsp-completion.gif`, about 23 s) shows completion from the real
[sqls](https://github.com/sqls-server/sqls) language server, v0.2.48, built from source
(`go install github.com/sqls-server/sqls@v0.2.48`) in the first stage of `Dockerfile`. It
lives at `/opt/sqls/sqls`, off PATH, so the still screenshots above keep built-in completion
only; `lsp-video.sh` passes it to the app with `DBXCTR_SQLS`.

The status bar says `connected to docker-pg · sqls` once sqls is running. Then
`select table_name from information_schema.tables where table_schema = 'shop'` is typed one
key at a time, and the schema, the table and the column are each picked from a popup. All
three popups come from sqls only: the built-in engine leaves out system schemas such as
`information_schema`, and the same keys without sqls show no popup at all. sqls items carry
sqls's own detail text (`schema`, `table`, `column from "tables"`), and the selected one
shows as dim ghost text after the cursor. Last, F5 runs the query
and the result grid lists the four tables of `shop`.

As with the stills, every step waits for the text it expects (and, before each accept, for
the highlighted popup row) and the run fails on a timeout. One SVG frame is saved after each
key and each wait; `frames.txt` gives each frame its duration (1.5 s on each popup), and
ffmpeg turns them into the video. Frames go to `video-frames/` (gitignored).

```
docker compose up -d --wait
pwsh docs/screenshots/make.ps1 -Video
```

Needs ffmpeg on PATH as well as Edge or Chrome. It does not touch the still screenshots.

## sqls against MySQL

`lsp-mysql.sh` runs the same sqls against the compose MySQL through the read-only
`docker-mysql-ro` connection, without images: it waits for `connected to docker-mysql-ro ·
sqls`, then for the sqls-only items `information_schema` (detail `schema`), `TABLES` (`table`)
and `TABLE_SCHEMA` (`column from "TABLES"`), printing the screen at each step.

```
pwsh docs/screenshots/make.ps1 -LspMysql
```

## Regenerate

On Windows, from the repo root, with the databases running:

```
docker compose up -d --wait
pwsh docs/screenshots/make.ps1
```

`make.ps1` builds the image from `Dockerfile` (rust:1-slim plus tmux, python3 and sqls), runs
`scenes.sh` in it on the `db-xctr_default` network (`-Network` to change it), and converts the
SVGs to PNG with Edge or Chrome if one is installed (otherwise SVG only). The cargo registry
and build output are kept in the Docker volumes `db-xctr-screenshots-cargo` and
`db-xctr-screenshots-target`, apart from the Windows `target/`.

On Linux or macOS run the container step by hand and convert the SVGs with any browser:

```
docker build -t db-xctr-screenshots docs/screenshots
docker run --rm --network db-xctr_default -v "$PWD:/src" \
  -v db-xctr-screenshots-target:/target -v db-xctr-screenshots-cargo:/usr/local/cargo/registry \
  db-xctr-screenshots bash /src/docs/screenshots/scenes.sh
```
