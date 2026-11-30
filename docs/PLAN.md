# Implementation plan

Goals are in [GOALS.md](GOALS.md). Status is in [PROGRESS.md](PROGRESS.md).

## Decisions

| Topic | Decision | Why |
|-------|----------|-----|
| Language | Rust (stable) | Already installed here; single static binary; same code on Linux and Windows |
| TUI | `ratatui` + `crossterm` | Most used Rust TUI stack; crossterm gives mouse events and Windows support |
| Async | `tokio` | Queries must not freeze the UI; both DB drivers use it |
| Postgres | `tokio-postgres`, simple-query protocol | Simple protocol returns every value as text, so no per-type decoding |
| MySQL | `mysql_async`, text protocol | Same reason |
| SQL editor | `ratatui-textarea` (2026-11-25: was `tui-textarea`, which lacks ratatui 0.30 support) | Multi-line editing, selection, undo already built |
| Config | TOML in the OS config dir (`directories` crate) | `~/.config/db-xctr/` on Linux, `%APPDATA%` on Windows |
| Passwords | OS keyring (`keyring` crate); prompt if absent | Never written to the config file |
| Completion | Built-in schema-aware engine first, `sqls` LSP as optional second source | Built-in needs no install and reuses the loaded schema; LSP is used when `sqls` is on PATH |
| Tests | Unit tests + integration tests against Postgres and MySQL in Docker | `docker compose up` gives both databases with seed data |
| Distribution (2026-11-30) | GitHub releases at `stho01/db-excutor`; Windows install and update by `install.ps1` (PowerShell), `db-xctr --update` hands over to it | The owner chose GitHub releases. A script needs no new dependency: an in-process updater would need an HTTP and a zip crate |
| Database level (2026-11-30) | Postgres: the Schema panel root lists databases (all connectable ones, or only the configured one); one extra connection per expanded database; Enter makes a database current | Asked for by the owner. A Postgres session cannot change database, so browsing and switching need their own connections |
| Cell editing (2026-11-30) | `c` in Results: one `UPDATE ... WHERE <primary key>` per cell, run at once through the editor pipeline; only for plain single-table selects that return the whole primary key; anything ambiguous is refused. MySQL sessions use `CLIENT_FOUND_ROWS` | Asked for by the owner. No transactions in the app, so no pending-changes model. Refusing beats guessing when data is written. Found-rows makes "1 row" mean one row matched, as on Postgres |
| Row limit (2026-11-30) | A single read-only statement is stopped once limit+1 rows are in: Postgres by a cancel request (waits for the server to close the cancel socket), MySQL by `sql_select_limit`. Anything that may write runs to the end | Was a known limitation. Never cancel a write halfway; no rewriting of the user's SQL |
| Tokenizer readings (2026-11-30) | The tokenizer is dialect-aware (MySQL backslash escapes, `#`, `/*! */`; Postgres `E'...'`). The read-only check runs under every reading a session can be switched to and rejects if any rejects | Splitting must follow the server; the check must not be foolable by the difference |

Not used: `sqlx` (dynamic result sets need a type-by-type decoder), an ORM, a plugin system.

## Layout (lazydocker style)

```
┌ Connections ───┐┌ Editor ─────────────────────────────┐
│ ● prod (ro)    ││ select * from users where ...       │
│   local-pg     ││                                     │
├ Schema ────────┤├ Results ────────────────────────────┤
│ ▾ public       ││ id │ email          │ created_at    │
│   ▾ users      ││ 1  │ a@example.com  │ 2026-01-01    │
│     id int4    ││                                     │
└────────────────┘└─────────────────────────────────────┘
 status: connection · read-only · rows · time · key hints
```

Left column is a stack of panels, right side is the main view. Number keys and mouse clicks
switch focus. Keys shown in the status bar, `?` opens the full list.

## Code structure

```
src/
  main.rs          start-up, terminal setup/restore
  app.rs           state, event loop, messages from background tasks
  config.rs        connections file, keyring
  db/mod.rs        Driver trait, shared types (QueryResult, SchemaNode)
  db/postgres.rs
  db/mysql.rs
  db/readonly.rs   statement check for read-only connections
  ui/              one file per panel + layout + mouse hit-testing
  completion/      mod.rs (trait), builtin.rs, lsp.rs
tests/             integration tests (need Docker databases)
docker-compose.yml Postgres + MySQL with seed data
```

The `Driver` trait is the only abstraction: `connect`, `execute`, `cancel`, `list_children`
(lazy schema tree). The UI never talks to a driver crate directly.

## Read-only connections

Two layers, both required:

1. Server side: the session is set read-only on connect
   (Postgres `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY`, MySQL
   `SET SESSION TRANSACTION READ ONLY`). The database itself rejects writes.
2. Client side: `db/readonly.rs` rejects any statement whose first keyword is not on an
   allow-list (`SELECT`, `SHOW`, `EXPLAIN`, `DESCRIBE`, `WITH`, `VALUES`, `TABLE`). This
   stops the user from switching layer 1 off with a `SET`.

This is a guardrail, as in DataGrip. Real protection is a database user without write grants;
the README must say so.

## Phases

Each phase ends with `cargo build`, `cargo clippy -- -D warnings` and `cargo test` passing,
a commit, and an update to PROGRESS.md. A phase is verified by running the app, not only tests.

| Phase | Content | Goals | Agent |
|-------|---------|-------|-------|
| 0 | Repo, CLAUDE.md, goals, plan, progress | – | orchestrator |
| 1 | Cargo project, app loop, lazydocker layout with empty panels, focus by key and mouse, clean terminal restore on exit and panic | G6, G7 | Opus |
| 2 | `Driver` trait, Postgres and MySQL drivers, config file, read-only (both layers), docker-compose + seed data, integration tests | G2 | Opus |
| 3 | Connections panel (list, connect, disconnect) and schema tree with lazy loading, keyboard and mouse | G2, G3, G6 | Opus |
| 4 | Editor panel, run statement under cursor or selection, result grid with scrolling, row limit, cancel running query, error display | G4, G6 | Opus |
| 5a | Built-in completion: keywords, tables, columns, alias-aware; popup in editor | G5 | Opus |
| 5b | LSP client for `sqls` (spawn, initialize, didChange, completion), merged into the same popup | G5 | Opus |
| 6 | Add/edit connection form, keyring, query history, CSV export of results, help screen | G1 | Opus |
| 7 | GitHub Actions: build + test on Linux and Windows, release binaries, README | G7 | Sonnet |

Phases 1 and 2 touch different files and run in parallel. From phase 3 on, phases run one at a
time because they all edit `app.rs` and `ui/`.

## Orchestration rules

- The orchestrator writes the brief for each phase, reviews the diff, runs the app, updates
  PROGRESS.md. Subagents write the code.
- A subagent brief names the files it may touch, what done looks like, and the checks to run.
- A phase is not marked done on the subagent's word; the orchestrator runs the checks.
- Decisions that change this plan are recorded in the table at the top, with the date.

## Open questions

Not in the original requirements. Defaults below are used unless the owner says otherwise.

| Question | Default |
|----------|---------|
| SSH tunnels and TLS options for connections | TLS modes disable/prefer/require (no cert check, like libpq) and verify-full (2026-11-25); SSH tunnel not planned |
| Editing rows in the result grid | Not planned |
| Transaction control (manual commit / rollback) | Auto-commit only |
| Several editor tabs / consoles per connection | One editor per connection |
| Saved queries / query files | History only (phase 6) |
| Vim-style keys | lazydocker-style keys, no modal editing |
| More connectors (SQLite, MSSQL, …) | SQLite after phase 7 if wanted |
| Result size | First 1000 rows, load more on demand |
| Import of DataGrip connections | Not planned |
