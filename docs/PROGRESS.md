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
| 5b | LSP (`sqls`) completion | done | 2026-11-25 | phase 5b | Verified against a fake server only; real `sqls` not installed |
| 6 | Connection form, keyring, history, CSV | done | 2026-11-25 | phase 6 | TLS now libpq semantics + `verify-full`; history key is F2 |
| 7 | CI, release binaries, README | not started | | | |

## Goal status

| Goal | Status |
|------|--------|
| G1 Functional tool | not started |
| G2 Connections incl. read-only | not started |
| G3 Schema browser | not started |
| G4 Queries | not started |
| G5 Autocompletion | not started |
| G6 Mouse | not started |
| G7 Linux + Windows | not started |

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
