//! Integration tests against the databases in docker-compose.yml.
//! Run with `docker compose up -d` and `cargo test -- --ignored`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use db_xctr::config::{ConnectionConfig, DbKind, TlsMode};
use db_xctr::db::mysql::MyDriver;
use db_xctr::db::postgres::PgDriver;
use db_xctr::db::{self, Driver, NodePath, QueryResult, SchemaNode, edit};

const KINDS: [DbKind; 2] = [DbKind::Postgres, DbKind::Mysql];

fn config(kind: DbKind, read_only: bool) -> ConnectionConfig {
    let (port, database) = match kind {
        DbKind::Postgres => (55432, "test"),
        DbKind::Mysql => (53306, "shop"),
    };
    ConnectionConfig {
        name: format!("{kind:?}"),
        kind,
        host: "127.0.0.1".into(),
        port,
        user: "test".into(),
        database: Some(database.into()),
        read_only,
        // Both test servers have a self-signed certificate: prefer encrypts without checking it.
        tls: TlsMode::Prefer,
        group: None,
    }
}

async fn connect(kind: DbKind, read_only: bool) -> Box<dyn Driver> {
    db::connect(&config(kind, read_only), "test").await.unwrap()
}

fn rows(r: QueryResult) -> (Vec<String>, Vec<Vec<Option<String>>>, bool) {
    match r {
        QueryResult::Rows {
            columns,
            rows,
            truncated,
        } => (columns, rows, truncated),
        other => panic!("expected rows, got {other:?}"),
    }
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[tokio::test]
#[ignore]
async fn select_null_and_text_values() {
    for kind in KINDS {
        let d = connect(kind, false).await;
        let (cols, data, truncated) = rows(
            d.execute("SELECT id, email FROM shop.customers ORDER BY id", 1000)
                .await
                .unwrap(),
        );
        assert_eq!(cols, ["id", "email"]);
        assert_eq!(
            data,
            vec![
                vec![s("1"), s("ada@example.com")],
                vec![s("2"), None],
                vec![s("3"), s("")],
            ],
            "{kind:?}"
        );
        assert!(!truncated);

        // Text protocols: numbers and dates arrive as text, no type decoding.
        let (_, data, _) = rows(
            d.execute("SELECT 1, 2.5, CAST('2026-01-02' AS DATE), NULL", 10)
                .await
                .unwrap(),
        );
        assert_eq!(data, vec![vec![s("1"), s("2.5"), s("2026-01-02"), None]]);

        // Multi-statement: the last result counts.
        let (_, data, _) = rows(d.execute("SELECT 1; SELECT 2", 10).await.unwrap());
        assert_eq!(data, vec![vec![s("2")]], "{kind:?}");
    }
}

#[tokio::test]
#[ignore]
async fn row_limit() {
    for kind in KINDS {
        let d = connect(kind, false).await;
        let sql = "SELECT * FROM shop.orders ORDER BY id";
        let (_, data, truncated) = rows(d.execute(sql, 2).await.unwrap());
        assert_eq!(data.len(), 2);
        assert!(truncated, "{kind:?}");
        let (_, data, truncated) = rows(d.execute(sql, 3).await.unwrap());
        assert_eq!(data.len(), 3);
        assert!(!truncated, "{kind:?}");
    }
}

#[tokio::test]
#[ignore]
async fn schema_tree() {
    for kind in KINDS {
        let d = connect(kind, false).await;
        let schemas = d.list_children(&NodePath::Root).await.unwrap();
        let names: Vec<_> = schemas
            .iter()
            .map(|n| match n {
                SchemaNode::Schema { name } => name.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert!(names.contains(&"shop"), "{kind:?} {names:?}");
        for hidden in [
            "information_schema",
            "pg_catalog",
            "mysql",
            "performance_schema",
        ] {
            assert!(!names.contains(&hidden), "{kind:?} shows {hidden}");
        }

        let tables = d
            .list_children(&NodePath::Schema("shop".into()))
            .await
            .unwrap();
        assert!(tables.contains(&SchemaNode::Table {
            name: "customers".into(),
            view: false
        }));
        assert!(tables.contains(&SchemaNode::Table {
            name: "customer_totals".into(),
            view: true
        }));

        let orders = d
            .list_children(&NodePath::Table {
                schema: "shop".into(),
                table: "orders".into(),
            })
            .await
            .unwrap();
        let col = |name: &str| {
            orders
                .iter()
                .find_map(|n| match n {
                    SchemaNode::Column {
                        name: c,
                        nullable,
                        primary_key,
                        data_type,
                    } if c == name => Some((*nullable, *primary_key, data_type.clone())),
                    _ => None,
                })
                .unwrap()
        };
        let (nullable, pk, ty) = col("id");
        assert!(!nullable && pk, "{kind:?}");
        assert!(ty.starts_with("int"), "{kind:?} {ty}");
        let (nullable, pk, _) = col("note");
        assert!(nullable && !pk, "{kind:?}");
        assert!(orders.iter().any(|n| matches!(n,
            SchemaNode::Index { name, columns, unique: false } if name == "orders_customer_idx" && columns == "customer_id")),
            "{kind:?} {orders:?}");
        assert!(
            orders.iter().any(|n| matches!(n,
            SchemaNode::Index { unique: true, columns, .. } if columns == "id")),
            "{kind:?} {orders:?}"
        );
        assert!(orders.iter().any(|n| matches!(n,
            SchemaNode::ForeignKey { definition, .. } if definition.contains("customers") && definition.contains("customer_id"))),
            "{kind:?} {orders:?}");

        let all = d.schema_columns("shop").await.unwrap();
        assert_eq!(all["customers"], ["id", "name", "email"], "{kind:?}");
        assert!(all.contains_key("customer_totals"));
    }
}

#[tokio::test]
#[ignore]
async fn write_on_normal_connection() {
    for kind in KINDS {
        let d = connect(kind, false).await;
        let r = d
            .execute("INSERT INTO shop.notes (body) VALUES ('x')", 10)
            .await
            .unwrap();
        assert_eq!(r, QueryResult::Affected(1), "{kind:?}");
        let r = d
            .execute("DELETE FROM shop.notes WHERE body = 'x'", 10)
            .await
            .unwrap();
        assert!(matches!(r, QueryResult::Affected(n) if n >= 1));
    }
}

#[tokio::test]
#[ignore]
async fn read_only_rejects_writes_on_both_layers() {
    let insert = "INSERT INTO shop.notes (body) VALUES ('ro')";
    for kind in KINDS {
        let cfg = config(kind, true);
        // Layer 1, server: bypass the client check.
        let err = match kind {
            DbKind::Postgres => PgDriver::connect(&cfg, "test")
                .await
                .unwrap()
                .query(insert, 10)
                .await
                .unwrap_err(),
            DbKind::Mysql => MyDriver::connect(&cfg, "test")
                .await
                .unwrap()
                .query(insert, 10)
                .await
                .unwrap_err(),
        };
        let msg = format!("{err:#}").to_lowercase();
        assert!(
            msg.contains("read-only") || msg.contains("read only"),
            "{kind:?}: {msg}"
        );

        // Layer 2, client check through the trait.
        let d = connect(kind, true).await;
        let msg = d.execute(insert, 10).await.unwrap_err().to_string();
        assert!(msg.starts_with("read-only connection"), "{kind:?}: {msg}");
        assert!(d.execute("SELECT 1", 10).await.is_ok());
    }
    // A SELECT that switches the server layer off is rejected by the client check.
    let d = connect(DbKind::Postgres, true).await;
    let off = "SELECT set_config('default_transaction_read_only','off',false)";
    assert!(d.execute(off, 10).await.is_err());
    assert!(d.execute(insert, 10).await.is_err());
}

/// Is the session encrypted, asked from the server side.
async fn encrypted(d: &dyn Driver, kind: DbKind) -> bool {
    let sql = match kind {
        DbKind::Postgres => "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
        DbKind::Mysql => "SHOW SESSION STATUS LIKE 'Ssl_cipher'",
    };
    let (_, data, _) = rows(d.execute(sql, 10).await.unwrap());
    let v = data[0].last().unwrap().clone().unwrap_or_default();
    match kind {
        DbKind::Postgres => v == "t",
        DbKind::Mysql => !v.is_empty(),
    }
}

/// Both servers use a self-signed certificate (docker-compose.yml).
#[tokio::test]
#[ignore]
async fn tls_modes_against_self_signed_servers() {
    for kind in KINDS {
        let with = |tls| ConnectionConfig {
            tls,
            ..config(kind, false)
        };
        for (mode, want) in [
            (TlsMode::Require, true),
            (TlsMode::Prefer, true),
            (TlsMode::Disable, false),
        ] {
            let d = db::connect(&with(mode), "test")
                .await
                .unwrap_or_else(|e| panic!("{kind:?} {mode:?}: {e:#}"));
            assert_eq!(encrypted(d.as_ref(), kind).await, want, "{kind:?} {mode:?}");
        }
        let err = match db::connect(&with(TlsMode::VerifyFull), "test").await {
            Ok(_) => panic!("{kind:?}: verify-full accepted a self-signed certificate"),
            Err(e) => format!("{e:#}").to_lowercase(),
        };
        eprintln!("{kind:?} verify-full: {err}");
        assert!(
            err.contains("certificate") || err.contains("tls") || err.contains("ssl"),
            "{kind:?}: {err}"
        );
    }
}

#[tokio::test]
#[ignore]
async fn cancel_running_query() {
    for kind in KINDS {
        let d: Arc<dyn Driver> = connect(kind, false).await.into();
        let sql = match kind {
            DbKind::Postgres => "SELECT pg_sleep(30)",
            DbKind::Mysql => "SELECT SLEEP(30)",
        };
        let start = Instant::now();
        let running = tokio::spawn({
            let d = d.clone();
            async move { d.execute(sql, 10).await }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        d.cancel().await.unwrap();
        let r = tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("query not cancelled")
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
        match kind {
            DbKind::Postgres => assert!(r.is_err()),
            // An interrupted SLEEP() returns 1 instead of an error.
            DbKind::Mysql => assert!(r.is_err() || rows(r.unwrap()).1 == vec![vec![s("1")]]),
        }
        // The connection is still usable.
        assert!(d.execute("SELECT 1", 10).await.is_ok(), "{kind:?}");
    }
}

#[tokio::test]
#[ignore]
async fn list_databases() {
    let d = connect(DbKind::Postgres, true).await;
    let dbs = d.list_databases().await.unwrap();
    assert!(
        dbs.contains(&"postgres".into()) && dbs.contains(&"test".into()),
        "{dbs:?}"
    );
    assert!(!dbs.iter().any(|d| d.starts_with("template")), "{dbs:?}");
    let mut sorted = dbs.clone();
    sorted.sort();
    assert_eq!(dbs, sorted);
    let d = connect(DbKind::Mysql, true).await;
    assert!(d.list_databases().await.unwrap().contains(&"shop".into()));
}

/// Without a database name Postgres would use one named like the user; we ask for `postgres`.
#[tokio::test]
#[ignore]
async fn postgres_default_database() {
    let mut c = config(DbKind::Postgres, false);
    c.database = None;
    let d = db::connect(&c, "test").await.unwrap();
    let (_, data, _) = rows(d.execute("SELECT current_database()", 10).await.unwrap());
    assert_eq!(data, vec![vec![s("postgres")]]);
}

/// Edits one cell the way the app does (parse, load the table in the same session, target,
/// UPDATE) on the row whose first column is `id`; returns the rows the UPDATE matched.
async fn edit_cell(
    d: &dyn Driver,
    kind: DbKind,
    select: &str,
    id: &str,
    col: &str,
    value: Option<&str>,
) -> u64 {
    let (columns, data, _) = rows(d.execute(select, 1000).await.unwrap());
    let s = edit::parse_select(kind, select).unwrap();
    let table = edit::load_table(d, &s).await.unwrap();
    let t = edit::target(kind, &s, &table, &columns).unwrap();
    let row = data.iter().find(|r| r[0].as_deref() == Some(id)).unwrap();
    let c = columns.iter().position(|c| c == col).unwrap();
    let sql = edit::update_sql(kind, &t, row, c, value).unwrap();
    match d.execute(&sql, 10).await {
        Ok(QueryResult::Affected(n)) => n,
        other => panic!("{kind:?} {sql}: {other:?}"),
    }
}

async fn value(d: &dyn Driver, sql: &str) -> Option<String> {
    rows(d.execute(sql, 10).await.unwrap()).1[0][0].clone()
}

const NASTY: &[&str] = &[
    "a'b",
    r"a\b",
    r"a\'b",
    "'; drop table x; --",
    "line 1\nline 2\r\n\tline 3",
    "emoji 😀 ü ß 中",
    r"\",
    "''",
    r"\\'\",
    "50% _off_",
    r"trailing \",
    r#"{"a": [1, "x\"y"], "b": null}"#,
];

async fn edit_cells(kind: DbKind) {
    let d = connect(kind, false).await;
    let d = d.as_ref();
    let orders = "SELECT * FROM shop.orders ORDER BY id";
    let note = |id| format!("SELECT note FROM shop.orders WHERE id = {id}");
    // Text.
    let sql = "select id, name from shop.customers where id = 3";
    assert_eq!(edit_cell(d, kind, sql, "3", "name", Some("Cyrus")).await, 1);
    assert_eq!(
        value(d, "SELECT name FROM shop.customers WHERE id = 3").await,
        s("Cyrus")
    );
    // Numeric.
    assert_eq!(
        edit_cell(d, kind, orders, "3", "total", Some("8.5")).await,
        1
    );
    assert_eq!(
        value(d, "SELECT total FROM shop.orders WHERE id = 3").await,
        s("8.50")
    );
    // Nullable: to a value, to NULL; the same value again still matches the row (MySQL
    // reports matched rows, CLIENT_FOUND_ROWS).
    assert_eq!(edit_cell(d, kind, orders, "3", "note", Some("x")).await, 1);
    assert_eq!(edit_cell(d, kind, orders, "3", "note", Some("x")).await, 1);
    assert_eq!(value(d, &note(3)).await, s("x"));
    assert_eq!(edit_cell(d, kind, orders, "3", "note", None).await, 1);
    assert_eq!(value(d, &note(3)).await, None);
    // JSON-ish text.
    let json = r#"{"k": [1, 2.5, "x"], "n": null}"#;
    assert_eq!(edit_cell(d, kind, orders, "1", "note", Some(json)).await, 1);
    assert_eq!(value(d, &note(1)).await, s(json));
    // Nasty values, with backslash escapes in literals on and off.
    let modes: [&str; 2] = match kind {
        DbKind::Postgres => [
            "SET standard_conforming_strings = off",
            "SET standard_conforming_strings = on",
        ],
        DbKind::Mysql => [
            "SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')",
            "SET SESSION sql_mode = REPLACE(@@sql_mode, 'NO_BACKSLASH_ESCAPES', '')",
        ],
    };
    for mode in modes {
        d.execute(mode, 10).await.unwrap();
        for v in NASTY {
            assert_eq!(
                edit_cell(d, kind, orders, "2", "note", Some(v)).await,
                1,
                "{kind:?} {mode}: {v}"
            );
            assert_eq!(
                value(d, &note(2)).await.as_deref(),
                Some(*v),
                "{kind:?} {mode}"
            );
        }
    }
    // Only the edited rows changed.
    let (_, data, _) = rows(d.execute(orders, 10).await.unwrap());
    assert_eq!(data.len(), 3);
    assert_eq!(data[0][3].as_deref(), Some(json));
    assert_eq!(data[2][2].as_deref(), Some("8.50"));
    // A row that is gone matches nothing.
    let (columns, _, _) = rows(d.execute(orders, 10).await.unwrap());
    let s_ = edit::parse_select(kind, orders).unwrap();
    let t = edit::target(
        kind,
        &s_,
        &edit::load_table(d, &s_).await.unwrap(),
        &columns,
    )
    .unwrap();
    let gone = vec![s("999"), s("1"), s("1.00"), None];
    let sql = edit::update_sql(kind, &t, &gone, 3, Some("y")).unwrap();
    assert_eq!(d.execute(&sql, 10).await.unwrap(), QueryResult::Affected(0));
    // Unqualified names resolve like the query did: by search_path / current database.
    if kind == DbKind::Postgres {
        let sql = "select * from customers";
        d.execute(sql, 10).await.unwrap_err(); // shop is not on the search_path
        let s_ = edit::parse_select(kind, sql).unwrap();
        assert!(
            edit::load_table(d, &s_)
                .await
                .unwrap_err()
                .contains("not found")
        );
        d.execute("SET search_path = shop", 10).await.unwrap();
    }
    let sql = "select id, NAME from customers where id = 3";
    assert_eq!(
        edit_cell(
            d,
            kind,
            sql,
            "3",
            if kind == DbKind::Mysql {
                "NAME"
            } else {
                "name"
            },
            Some("Cy2")
        )
        .await,
        1
    );
    // Views are not editable.
    let s_ = edit::parse_select(kind, "select * from shop.customer_totals").unwrap();
    let e = edit::load_table(d, &s_).await.unwrap_err();
    assert!(e.contains("is a view"), "{kind:?}: {e}");
}

/// The seeded values of the rows `edit_cells` changes (docker/*/init.sql).
async fn restore_seed(kind: DbKind) {
    let d = connect(kind, false).await;
    d.execute(
        "UPDATE shop.customers SET name = 'Cy' WHERE id = 3; \
         UPDATE shop.orders SET total = 7.25, note = NULL WHERE id = 3; \
         UPDATE shop.orders SET note = NULL WHERE id = 1; \
         UPDATE shop.orders SET note = 'gift' WHERE id = 2",
        10,
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn edit_cells_round_trip_and_restore() {
    for kind in KINDS {
        let r = tokio::spawn(edit_cells(kind)).await;
        restore_seed(kind).await;
        if let Err(e) = r {
            std::panic::resume_unwind(e.into_panic());
        }
    }
}
