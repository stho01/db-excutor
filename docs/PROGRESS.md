# Progress

Updated by the orchestrator at the end of every phase. Plan: [PLAN.md](PLAN.md).

| Phase | Content | Status | Date | Commit | Notes |
|-------|---------|--------|------|--------|-------|
| 0 | Repo, CLAUDE.md, goals, plan | done | 2026-11-25 | initial | |
| 1 | App skeleton, layout, focus, mouse | done | 2026-11-25 | phases 1+2 | Not yet run in a real terminal |
| 2 | Drivers, config, read-only, test DBs | done | 2026-11-25 | phases 1+2 | TLS never negotiated in a test; Prefer/Require verify certs (self-signed fails) |
| 3 | Connections panel, schema tree | done | 2026-11-25 | phase 3 | Password via env var or prompt; set_config read-only bypass closed |
| 4 | Editor, run query, result grid | done | 2026-11-25 | phase 4 | Editor is `ratatui-textarea` (tui-textarea does not support ratatui 0.30) |
| 5a | Built-in completion | done | 2026-11-25 | phase 5a | No CTE/subquery aliases, no column types in popup |
| 5b | LSP (`sqls`) completion | done | 2026-11-25 | phase 5b | Works against real sqls v0.2.48 on Postgres (in Docker); MySQL only probed outside the app |
| 6 | Connection form, keyring, history, CSV | done | 2026-11-25 | phase 6 | TLS now libpq semantics + `verify-full`; history key is F2 |
| 7 | CI, release binaries, README | done | 2026-11-25 | phase 7 | Workflows ran green 2026-11-30; MIT license added 2026-11-30 |

## Goal status

| Goal | Status |
|------|--------|
| G1 Functional tool | done in tests; interactive use in a real terminal not yet tried by a person |
| G2 Connections incl. read-only | done, tested against Postgres 17 and MySQL 8.4 in Docker |
| G3 Schema browser | done, tested against both databases |
| G4 Queries | done, tested against both databases |
| G5 Autocompletion | built-in: done and tested. `sqls` LSP: works against real sqls v0.2.48 on Postgres in the app; MySQL not tried in the app |
| G6 Mouse | done in unit tests (hit-testing, clicks, wheel); not tried with a real mouse |
| G7 Linux + Windows | Windows: builds, tests pass, app launches. Linux: build + unit tests passed once in a container; CI not yet run |

## Log

- 2026-11-25: Project set up. Rust chosen (Go is not installed on the dev machine, Rust 1.99 is).
  Docker 29 available for test databases. `sqls` not installed; needed for phase 5b.
- 2026-11-25: Phases 1 and 2 done. Checks run by orchestrator: fmt, clippy, 13 unit tests,
  6 integration tests against Postgres and MySQL in Docker. Text-protocol assumption held for
  both drivers. Known gaps: Postgres `SELECT set_config('default_transaction_read_only',...)`
  passes both read-only layers (fix planned in phase 3); TLS untested against a real
  certificate; rows past the limit are still read from the server and discarded.
- 2026-11-25: Phase 3 done. Checks run by orchestrator: fmt, clippy, 27 unit tests, 7 integration
  tests (incl. App-level connect + tree expand against both databases). Still not run in a real
  terminal. Limits: refresh collapses the node; pasting into the password prompt does not work.
- 2026-11-25: Phase 4 done. Checks run by orchestrator: fmt, clippy, unit and integration tests.
  Decision: `ratatui-textarea` 0.9 replaces `tui-textarea`. Limits: MySQL backslash escapes
  split statements wrongly; column widths count chars, not display width; Ctrl-R is run, so
  editor redo is gone.
- 2026-11-25: Phase 5a done. Checks run by orchestrator: fmt, clippy, unit and integration tests
  (completion after an alias verified against both databases). App launched in a real terminal
  after phase 4: layout draws, Ctrl-C quits and restores. Keyboard/mouse interaction in a real
  terminal still unverified.
- 2026-11-25: Phase 5b done. Checks run by orchestrator: fmt, clippy, unit and integration tests,
  no orphan processes. LSP client is hand-written (serde_json only). sqls gets the connection
  via `initializationOptions.connectionConfig`; password travels only over the child's stdin.
  UNVERIFIED: everything about the real `sqls` binary (config shape accepted, TLS mapping, timing).
- 2026-11-25: Phase 6 done. Checks run by orchestrator: fmt, clippy, unit and integration tests.
  Decision: TLS `prefer`/`require` encrypt without verifying the certificate (libpq semantics);
  `verify-full` verifies. TLS tested against self-signed certs on both databases. Linux build +
  unit tests passed in a rust:1-slim container (subagent's run, not repeated by orchestrator).
  Limits: popup text fields have no cursor movement; Ctrl-C with a popup open quits (fix in 7).
- 2026-11-25: Phase 7 done; all planned phases complete. Checks run by orchestrator: fmt, clippy,
  103 unit tests, integration tests with the CI skip list, release build (8.8 MB exe), release
  binary launched in a real terminal (layout draws; quit restores the terminal).

## Open items for the owner

- Use the app by hand in a real terminal (typing, mouse, Ctrl-Space, OSC 52 copy) — only
  automated tests and a look at the rendered screen so far.
- Try `sqls` on your own machine and against MySQL (verified in Docker against Postgres only).
- Add a git remote and see the CI and release workflows run.
- Linux: try with a real Secret Service keyring.

## After phase 7

- 2026-11-25: Screenshots in docs/screenshots/ (regenerate: `pwsh docs/screenshots/make.ps1`).
  The Linux build runs in tmux in a Docker container against both databases, driven by real
  key presses and SGR mouse reports; 15 scenes. First interactive run and first real Linux run
  of the app: no crash. Fixed from it: unreadable kind label on the selected unfocused row,
  "1 rows affected", keyring note cut off before its useful part. Still open: index/foreign-key
  text clipped in the 30%-wide schema panel (no horizontal scroll); help popup fills a 34-row
  screen; Esc followed instantly by a key is read as Alt+key (terminal behaviour).
- 2026-11-25: LSP video docs/screenshots/lsp-completion.mp4/.gif (regenerate:
  `pwsh docs/screenshots/make.ps1 -Video`). Real sqls v0.2.48, built from source in the
  screenshot image, worked with the client unchanged (Postgres, TLS `prefer`). Only code change:
  the popup now shows sqls's `detail` text. Found: sqls gives nothing after an alias of a
  schema-qualified table or a CTE (built-in engine covers the first); sqls items equal to
  built-in ones are dropped by the merge; if sqls cannot reach the database the status bar
  still said `sqls` while it returned nothing (fixed 2026-11-26: sqls start now fails on the
  error message sqls sends before its `initialize` answer).
- 2026-11-26: Confirmation before destructive statements on writable connections
  (`readonly::destructive`): DROP, TRUNCATE, ALTER, and DELETE/UPDATE without WHERE (also under
  WITH). Enter cancels; only `y` or a click on Yes runs. Checks run by orchestrator: fmt, clippy,
  108 unit tests, 9 ignored/integration tests; scene 16 from the real binary. Not flagged:
  `WHERE true`, `EXPLAIN ANALYZE DELETE`, writes inside DO/CALL/functions, MERGE, REPLACE,
  RENAME TABLE, GRANT/REVOKE. No manual commit/rollback, so a confirmed statement cannot be undone.
- 2026-11-26: Safe/unsafe mode. Safe (default) asks before destructive statements; F8 switches to
  unsafe, which skips the question and shows a red `UNSAFE` marker in the status bar. Not
  persisted: every start is safe. Read-only connections are unaffected. Checks run by
  orchestrator: fmt, clippy, 111 unit tests, 9 ignored/integration tests; scene 17 from the real
  binary.
- 2026-11-26: Connection groups. Optional `group` per connection (config field and form field);
  the Connections panel shows ungrouped connections first, then a header per group. Headers are
  not selectable. Checks run by orchestrator: fmt, clippy, 118 unit tests, 9 ignored/integration
  tests; all 17 scenes from the real binary. Not built: several tags per connection, collapsing
  a group, per-group colour or extra protection for a `prod` group. The LSP video predates this
  and shows the ungrouped list.
- 2026-11-26: Production group and group folding. A group named `prod`/`production` is red and
  shows a `PROD` status marker; on a writable production connection a destructive statement
  needs the connection name typed and any other write asks y/n, in unsafe mode too. Group
  headers are now selectable and fold/unfold (Enter, Space, Left/Right, click); folded state is
  per session. Checks run by orchestrator: fmt, clippy, 129 unit tests, 9 ignored/integration
  tests; all 19 scenes from the real binary. Gaps: writes hidden in a statement the read-only
  check accepts (data-modifying CTE with WHERE, functions that write) run without a dialog;
  only the exact group names count; client-side only.
- 2026-11-26: Ghost text. While the completion list is open, the rest of the selected item is
  drawn dim after the cursor (built-in and sqls items alike); only when nothing follows the
  cursor on its line. Checks run by orchestrator: fmt, clippy, 133 unit tests, 9
  ignored/integration tests; stills and LSP video regenerated from the real binary.
- 2026-11-26: Editor keys. The editor no longer passes keys to the textarea crate's Emacs-style
  defaults; keys are mapped explicitly: word delete (Ctrl-Backspace/Ctrl-H/Ctrl-W, Ctrl-Delete),
  Ctrl-Home/End, Ctrl-A, Ctrl-C/X/V (copy/cut also via OSC 52), Ctrl-Z / Ctrl-Y, Tab/Shift-Tab
  indent, auto-indent, Ctrl-/ comment, Ctrl-D duplicate, Alt-Up/Down move line, Ctrl-Shift-K
  delete line, mouse drag selection, AltGr characters on Windows. Ctrl-C never quits from the
  editor. Kitty keyboard protocol enabled where supported (never on Windows). Checks run by
  orchestrator: fmt, clippy, 144 unit tests, 9 ignored/integration tests; all 19 scenes plus a
  scripted key check in tmux. Not verified: key delivery in Windows Terminal; the kitty path.
- 2026-11-26: Resizable panels. Three splits (Connections/Schema height, Editor/Results height,
  left column width) move by dragging the border or with F6/F7 (focused panel shorter/taller)
  and Shift-F6/F7 (left column narrower/wider; also F18/F19). Defaults unchanged; not saved.
  Widening the left column also solves the clipped index/foreign-key text. Checks run by
  orchestrator: fmt, clippy, 150 unit tests, 9 ignored/integration tests; all 20 scenes from
  the real binary (scene 20 drags a border and uses Shift-F7).
- 2026-11-26: Syntax colouring in the editor (`src/ui/highlight.rs`): an overlay on the rendered
  textarea using the existing tokenizer and keyword list; keywords blue+bold, strings green,
  comments grey, numbers magenta, quoted identifiers cyan (ANSI colours, so the terminal theme
  applies). No new dependency. Checks run by orchestrator: fmt, clippy, 154 unit tests, 10
  ignored/integration tests; screenshot 07 viewed. Limits: functions and types are not coloured;
  the dot in `42.5` is not; the whole text is tokenised every frame (subagent measured ~5 ms
  per frame at 100 KB in release); number, comment and quoted-identifier colours are covered by
  unit tests only, no screenshot shows them.
- 2026-11-26: Result grid cells have one blank cell of padding on each side (`grid::PAD`).
  Checks run by orchestrator: fmt, clippy, 154 unit tests, 10 ignored/integration tests; all 20
  scenes from the real binary, screenshot 04 viewed.
- 2026-11-26: Column completion in the select list. Reported by the owner: no column suggestions
  in `select | from shop.orders`. Causes: the list never opened on an empty prefix, and before a
  FROM exists there were no columns at all. Now the statement's columns open by themselves after
  a space, comma or deletion in a column position (Enter stays a newline there, Tab accepts;
  after Ctrl-Space Enter accepts), and without a FROM the columns of all cached tables are
  offered. Checks run by orchestrator: fmt, clippy, 155 unit tests, 10 ignored/integration
  tests. Real app (Linux build in tmux) driven by the subagent only, not repeated by the
  orchestrator. Limits: without a FROM only already loaded schemas contribute columns; a list
  that only the LSP filled after Ctrl-Space treats Enter as a newline.
- 2026-11-30: Windows installer `install.ps1` (per user, no admin): copies the release binary to
  `%LOCALAPPDATA%\Programs\db-xctr`, adds it to the user PATH, `-Uninstall` removes both and
  keeps config and passwords. Also added to the Windows release zip. Checked by orchestrator:
  install, upgrade and uninstall into a scratch folder with `-NoPath`, in PowerShell 7 and 5.1.
  Not checked: the PATH change (it edits the owner's account; left for the owner to run). No
  MSI, no Start menu entry, no code signing, no Linux installer.
- 2026-11-30: The installer now registers db-xctr under Installed apps (HKCU uninstall key,
  uninstall runs the copied `install.ps1 -Uninstall`); new `db-xctr --version` supplies the
  version. `-NoPath` became `-FilesOnly`. Run for real on the owner's machine: files, PATH
  (existing `%VAR%` entries kept) and the registry key verified. Not checked: the entry as shown
  in Windows Settings, and uninstalling from there.
- 2026-11-30: Remote added (public `stho01/db-excutor`), `main` pushed. Updater:
  `db-xctr --update` / `install.ps1 -Update` installs the latest GitHub release (SHA-256
  checked against GitHub's digest; replaces the exe while it runs by renaming it first).
  Checks run by orchestrator: fmt, clippy, 155 unit tests.
- 2026-11-30: First release `v0.1.0` published; CI and the release workflow ran for the first
  time, both green (Linux, Windows, integration). Updater tried by orchestrator against the real
  release in a scratch folder: fresh download (Windows PowerShell 5.1), "is the latest"
  (PowerShell 7 and via `db-xctr --update`), replacing an exe while it runs. Not tried: an
  update from an older to a newer version (only one release exists); the Linux archive.
- 2026-11-30: Bug reported by the owner: a Postgres connection without a database failed with
  `database "<user>" does not exist` (the server default is a database named like the user).
  Now `postgres` is used when none is given, in the driver and in the sqls config; the form
  hint says so. Checks run by orchestrator: fmt, clippy, 155 unit tests, 11 ignored/integration
  tests incl. a new one against the real Postgres. MySQL unchanged (no database is valid there).
- 2026-11-30: Release `v0.1.1` (the Postgres default-database fix, LICENSE in the archives).
  Updater tried by orchestrator from the published 0.1.0 zip to 0.1.1 in a scratch folder: works.
- 2026-11-30: `db-xctr --update` failed on the owner's machine ("Get-FileHash is not
  recognized"): started from PowerShell 7, the exe passed PS 7's `PSModulePath` on to Windows
  PowerShell. Fixed by removing that variable for the child. Cause reproduced and the fix
  principle confirmed by orchestrator from a shell; my earlier scratch test missed it because
  it called the script directly, not through the exe.
- 2026-11-30: Installer failed when an old copy renamed by an earlier install was still running
  (`db-xctr.exe.old` could not be replaced). Old copies now get a unique name and are removed
  when free. Tried by orchestrator in a scratch folder with two old copies running.
- 2026-11-30: Release `v0.1.2` (the two updater fixes). `db-xctr --update` run on the owner's
  real installation from PowerShell 7: 0.1.1 -> 0.1.2, version and Installed apps entry updated.
  Known: the copy that ran the update stays as `db-xctr.exe.old-<pid>` until the next install.
- 2026-11-30: Database level in the Schema panel (Postgres). Root = databases; the current one
  is marked, shown in the status bar (`name/db`) and opened after connect; expanding another
  opens a browsing connection; Enter switches (queries, completion cache, sqls). New
  `Driver::list_databases`. MySQL unchanged. Checks run by orchestrator: fmt, clippy, 163 unit
  tests, 13 ignored/integration tests (incl. browse + switch on a read-only connection against
  the real Postgres); screenshot 21 viewed. Scenes (21) and the LSP video were run by the
  subagent only. Limits: one server connection per expanded database until disconnect; a
  dropped browsing connection only shows on its next load; without a database the app still
  connects to `postgres` first, so a user who may not connect there cannot connect at all;
  sqls restart on switch tested with a fake only; with the extra level column types are cut
  earlier in the default panel width.
- 2026-11-30: Release `v0.2.0` (database level). CI and release workflows green; the owner's
  installation updated 0.1.2 -> 0.2.0 with `db-xctr --update`.
- 2026-11-30: JSON and XML values are pretty-printed in the cell popup (`src/format.rs`),
  detected by content; `f` toggles raw, `y` copies what is shown. Text-level formatting: only
  whitespace is added, numbers and key order untouched; XML that does not balance or has mixed
  content is shown raw. No new dependency. Checks run by orchestrator: fmt, clippy, 173 unit
  tests; formatter code read. Real run (Postgres json and xml values in tmux) and the 21 scenes
  by the subagent only. Not tried: MySQL JSON columns, very large values.
- 2026-11-30: Cell editing (`src/db/edit.rs`). `c` on a result cell opens an edit box; Ctrl-S /
  F5 saves one UPDATE keyed by the primary key, Ctrl-N saves NULL; the cell changes in place.
  Goes through the editor pipeline (read-only check, production confirmation, history). New
  `Driver::resolve_table`. Refused: joins, aliases, expressions, CTEs, views, tables without a
  primary key or with inheritance children, results from another database, and statements our
  tokenizer and the server may read differently. Checks run by orchestrator: fmt, clippy, 183
  unit tests, 14 ignored/integration tests (edits and a nasty-string round trip on both real
  databases, seed data restored and checked); quoting and UPDATE builder read; screenshot 22
  viewed. Real tmux run and the 22 scenes by the subagent only. Limits: no undo; a primary key
  altered after the query, or UPDATE rules/triggers, can still redirect a write; table metadata
  costs a few extra round trips after each qualifying SELECT on writable connections; MySQL
  affected-row counts for UPDATEs from the editor are now matched rows; Ctrl-Enter and a real
  Windows terminal not tried; MySQL not tried in tmux.
- 2026-11-30: Release `v0.3.0` (JSON/XML formatting, cell editing). CI and release workflows
  green; the owner's installation updated 0.2.0 -> 0.3.0 with `db-xctr --update`.
- 2026-11-30: Known limitations, round A (UI). Result grid widths in display cells (CJK, emoji,
  combining chars; ratatui's own width function, no new dependency). A status message that does
  not fit ends in `… F1: full message`; F1 opens it wrapped and scrollable. Popup text fields
  share `src/line_edit.rs` (cursor movement, word moves and deletes, paste at the cursor). `r`
  in the Schema panel keeps the whole open subtree, the selection and the scroll. Checks run by
  orchestrator: fmt, clippy, 194 unit tests, 14 ignored/integration tests; screenshot 14 viewed.
  Real tmux runs and the 22 scenes by the subagent only. Left: the completion list still sizes
  by characters; the connection form's own message line can clip; a failed cell save drops the
  typed value.
- 2026-11-30: Known limitations, round B. Dialect-aware tokenizer (MySQL backslash escapes,
  Postgres E-strings); the read-only check runs under every reading and rejects if any does,
  which also closed seven ways to get a write past the client check (the server-side read-only
  session blocked them already). Row limit stops the server (subagent measured Postgres 5M rows
  ~4 s -> ~250 ms, MySQL 10M rows ~15 s -> ~8 ms); a cancel race that hit the next query was
  found and fixed. Completion sees CTE and subquery columns. Real sqls 0.2.48 verified against
  MySQL in the app (`make.ps1 -LspMysql`), no code change needed. Leftovers from round A fixed
  (completion list width, form message via F1, failed cell save keeps the typed text). Checks
  run by orchestrator: fmt, clippy, 200 unit tests, 16 ignored/integration tests; `check` and
  `stoppable` read; seed data checked. Timings, the sqls run and the 22 scenes by the subagent
  only. Limits: on read-only connections a statement with a backslash-quote in a string is now
  rejected; a MySQL query with its own LIMIT above 1000 is not stopped; a Postgres SELECT that
  calls a writing function is rolled back when stopped; cancel over TLS verify-full not tried.
- 2026-11-30: Release `v0.4.0` (known limitations, rounds A and B). CI and release workflows
  green; the owner's installation updated 0.3.0 -> 0.4.0. The push of `main` was rejected:
  GitHub had a merged pull request (Shift-Alt-Up/Down resize the focused panel, from another
  session). Merged it into `main` (no conflicts; fmt, clippy, 200 unit tests green) and pushed.
  v0.4.0 was tagged before that merge, so the release does not contain the Shift-Alt keys.
- 2026-11-30: Release `v0.4.1` (Shift-Alt-Up/Down resize the focused panel, from the merged
  pull request). CI and release workflows green; the owner's installation updated 0.4.0 -> 0.4.1.
- 2026-11-30: Release `v0.4.2` (Shift-Alt-arrows move the panel borders the way the arrow
  points: Up/Down the border in the focused panel's column, Left/Right the column border; from
  the second merged pull request). CI and release workflows green.
