# Goals

A terminal (TUI) database tool inspired by DataGrip, with a lazydocker-style layout.

## Requirements

| # | Requirement | Done when |
|---|-------------|-----------|
| G1 | Fully functional database tool | A user can go from launch to query results without leaving the app |
| G2 | Connect to databases, incl. read-only connections (like DataGrip) | Saved connections for Postgres and MySQL; a read-only connection rejects writes |
| G3 | Read database schemas | Tree of databases / schemas / tables / columns (+ views, indexes, keys), loaded lazily |
| G4 | Write and run queries | Multi-line SQL editor, run statement, scrollable result grid, errors shown |
| G5 | Autocompletion, ideally via an LSP | Popup with keywords, tables and columns; LSP (sqls) used when installed |
| G6 | Mouse support | Click to focus panels, select tree nodes, place cursor, select cells; wheel scrolls |
| G7 | Runs on Linux, bonus Windows | Builds and runs on both; CI builds both |

## Connectors

Postgres and MySQL are required. More connectors must be addable by implementing one trait
(SQLite is the obvious third).

## Not goals (for now)

Editing data in the result grid, ER diagrams, schema migration/diff tools, data import,
query plan visualisation, non-SQL databases. See "Open questions" in PLAN.md for the
things that are undecided rather than excluded.
