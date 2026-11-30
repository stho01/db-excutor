//! Integration tests against the databases in docker-compose.yml.
//! Run with `docker compose up -d` and `cargo test -- --ignored`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use db_xctr::config::{ConnectionConfig, DbKind, TlsMode};
use db_xctr::db::mysql::MyDriver;
use db_xctr::db::postgres::PgDriver;
use db_xctr::db::{self, Driver, NodePath, QueryResult, SchemaNode};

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
