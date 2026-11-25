# db-xctr

TUI database tool inspired by DataGrip, lazydocker-style layout. Rust, ratatui, crossterm.
Postgres and MySQL first.

- Goals: [docs/GOALS.md](docs/GOALS.md)
- Plan and decisions: [docs/PLAN.md](docs/PLAN.md)
- Status: [docs/PROGRESS.md](docs/PROGRESS.md)

## Commands

```
cargo run                      # start the app
cargo test                     # unit tests
docker compose up -d           # test databases (Postgres + MySQL)
cargo test -- --ignored        # integration tests, need the databases
cargo clippy -- -D warnings    # must be clean before a commit
cargo fmt
```

## Rules

- The UI talks to databases only through the `Driver` trait in `src/db/mod.rs`.
- Nothing blocks the UI thread: database and LSP work runs in tokio tasks and reports back
  over a channel.
- The terminal is always restored on exit, including on panic.
- Read-only connections are enforced on the server session and by the client-side statement
  check. Never remove one because the other exists.
- Passwords go to the OS keyring, never to the config file or logs.
- Must build on Linux and Windows: no Unix-only APIs without a `cfg` alternative.
- No new dependency for something a few lines can do.

## Working as orchestrator

- Work phase by phase from docs/PLAN.md. Subagents implement; preferred model Opus 5.5.
- Each brief names the files the agent may touch, what done looks like, and the checks to run.
- Before marking a phase done: run build, clippy, tests, and the app itself. Then commit and
  update docs/PROGRESS.md.
- A change of plan is recorded in the Decisions table in docs/PLAN.md.
