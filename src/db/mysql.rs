//! MySQL over the text protocol (`COM_QUERY`): every value arrives as bytes of text.

use std::collections::BTreeMap;

use anyhow::Result;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, SslOpts, Value};
use tokio::sync::Mutex;

use super::{BoxFuture, Driver, NodePath, QueryResult, Row, SchemaNode, TableRef, readonly};
use crate::config::{ConnectionConfig, DbKind, TlsMode};

pub struct MyDriver {
    /// The session and its `sql_select_limit` (`usize::MAX`: DEFAULT, None: not set yet).
    conn: Mutex<(Conn, Option<usize>)>,
    /// Server thread id of `conn`, for `KILL QUERY`.
    id: u32,
    opts: Opts,
    read_only: bool,
}

impl MyDriver {
    pub async fn connect(config: &ConnectionConfig, password: &str) -> Result<Self> {
        let base = OptsBuilder::default()
            .ip_or_hostname(config.host.clone())
            .tcp_port(config.port)
            .user(Some(config.user.clone()))
            .pass(Some(password))
            .db_name(config.database.clone())
            // Affected rows of an UPDATE are the rows it matched (as Postgres and JDBC
            // report), not only those whose value changed.
            .client_found_rows(true);
        // Prefer and Require: encrypted, certificate not checked (libpq semantics).
        let unverified = SslOpts::default()
            .with_danger_accept_invalid_certs(true)
            .with_danger_skip_domain_validation(true);
        let tls = OptsBuilder::from_opts(base.clone()).ssl_opts(unverified);
        let (mut conn, opts) = match config.tls {
            TlsMode::Disable => (Conn::new(base.clone()).await?, base),
            TlsMode::Require => (Conn::new(tls.clone()).await?, tls),
            TlsMode::VerifyFull => {
                let verified = OptsBuilder::from_opts(base).ssl_opts(SslOpts::default());
                (Conn::new(verified.clone()).await?, verified)
            }
            TlsMode::Prefer => match Conn::new(tls.clone()).await {
                Ok(c) => (c, tls),
                Err(_) => (Conn::new(base.clone()).await?, base),
            },
        };
        if config.read_only {
            conn.query_drop("SET SESSION TRANSACTION READ ONLY").await?;
        }
        Ok(Self {
            id: conn.id(),
            conn: Mutex::new((conn, None)),
            opts: opts.into(),
            read_only: config.read_only,
        })
    }

    /// Runs `sql` without the read-only statement check. For a single read-only statement
    /// (`readonly::stoppable`) the session's `sql_select_limit` is `limit + 1`: the server
    /// stops after one row more than is kept, unless the statement has a larger LIMIT of
    /// its own. Anything else runs with the server default (`SELECT ... INTO OUTFILE` would
    /// be cut too) and rows past `limit` are read and dropped.
    pub async fn query(&self, sql: &str, limit: usize) -> Result<QueryResult> {
        let reads = readonly::stoppable(sql, DbKind::Mysql);
        let want = match limit.checked_add(1) {
            Some(n) if reads => n,
            _ => usize::MAX,
        };
        let mut guard = self.conn.lock().await;
        let (conn, select_limit) = &mut *guard;
        if *select_limit != Some(want) {
            *select_limit = None; // unknown until the SET succeeds
            let n = if want == usize::MAX {
                "DEFAULT".into()
            } else {
                want.to_string()
            };
            conn.query_drop(format!("SET SESSION sql_select_limit = {n}"))
                .await?;
            *select_limit = Some(want);
        }
        if !reads {
            // It may be a `SET sql_select_limit` of the user's own.
            *select_limit = None;
        }
        let mut res = conn.query_iter(sql).await?;
        let mut result;
        // One pass per result set; rows past the limit are read and dropped.
        loop {
            match res.columns().filter(|c| !c.is_empty()) {
                Some(cols) => {
                    let mut rows = Vec::new();
                    let mut truncated = false;
                    while let Some(row) = res.next().await? {
                        if rows.len() < limit {
                            rows.push(row.unwrap().into_iter().map(text).collect());
                        } else {
                            truncated = true;
                        }
                    }
                    result = QueryResult::Rows {
                        columns: cols.iter().map(|c| c.name_str().into_owned()).collect(),
                        rows,
                        truncated,
                    };
                }
                None => {
                    result = QueryResult::Affected(res.affected_rows());
                    res.next().await?;
                }
            }
            if res.is_empty() {
                break;
            }
        }
        Ok(result)
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Row>> {
        Ok(super::rows_of(self.query(sql, usize::MAX).await?))
    }
}

/// Text protocol gives `Bytes` or `NULL`; other variants come only from the binary protocol.
fn text(v: Value) -> Option<String> {
    match v {
        Value::NULL => None,
        Value::Bytes(b) => Some(String::from_utf8_lossy(&b).into_owned()),
        other => Some(other.as_sql(true)),
    }
}

/// SQL string literal; MySQL treats backslash as an escape by default.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

/// Queries behind each tree level, columns in the order `super::nodes` expects.
fn children_sql(path: &NodePath) -> Vec<String> {
    match path {
        NodePath::Root => vec![
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN \
             ('mysql', 'information_schema', 'performance_schema', 'sys') ORDER BY 1"
                .into(),
        ],
        NodePath::Schema(s) => vec![format!(
            "SELECT TABLE_NAME, TABLE_TYPE = 'VIEW' FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = {} ORDER BY 1",
            lit(s)
        )],
        NodePath::Table { schema, table } => {
            let filter = format!(
                "TABLE_SCHEMA = {} AND TABLE_NAME = {}",
                lit(schema),
                lit(table)
            );
            vec![
                format!(
                    "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE = 'YES', COLUMN_KEY = 'PRI' \
                     FROM information_schema.COLUMNS WHERE {filter} ORDER BY ORDINAL_POSITION"
                ),
                format!(
                    "SELECT INDEX_NAME, MAX(NON_UNIQUE) = 0, \
                     GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', ') \
                     FROM information_schema.STATISTICS WHERE {filter} \
                     GROUP BY INDEX_NAME ORDER BY 1"
                ),
                format!(
                    "SELECT CONSTRAINT_NAME, CONCAT('FOREIGN KEY (', \
                     GROUP_CONCAT(COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '), \
                     ') REFERENCES ', MAX(REFERENCED_TABLE_SCHEMA), '.', MAX(REFERENCED_TABLE_NAME), '(', \
                     GROUP_CONCAT(REFERENCED_COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '), ')') \
                     FROM information_schema.KEY_COLUMN_USAGE \
                     WHERE {filter} AND REFERENCED_TABLE_NAME IS NOT NULL \
                     GROUP BY CONSTRAINT_NAME ORDER BY 1"
                ),
            ]
        }
    }
}

impl Driver for MyDriver {
    fn execute<'a>(&'a self, sql: &'a str, limit: usize) -> BoxFuture<'a, QueryResult> {
        Box::pin(async move {
            if self.read_only {
                readonly::check(sql, DbKind::Mysql)?;
            }
            self.query(sql, limit).await
        })
    }

    fn cancel(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // The main connection is busy, so kill from a second one.
            let mut killer = Conn::new(self.opts.clone()).await?;
            killer.query_drop(format!("KILL QUERY {}", self.id)).await?;
            killer.disconnect().await?;
            Ok(())
        })
    }

    fn list_children<'a>(&'a self, path: &'a NodePath) -> BoxFuture<'a, Vec<SchemaNode>> {
        Box::pin(async move {
            let mut sets = Vec::new();
            for sql in children_sql(path) {
                sets.push(self.rows(&sql).await?);
            }
            Ok(super::nodes(path, sets))
        })
    }

    fn list_databases(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            let rows = self.rows(&children_sql(&NodePath::Root)[0]).await?;
            Ok(rows.iter().map(|r| super::text(&r[0])).collect())
        })
    }

    fn schema_columns<'a>(
        &'a self,
        schema: &'a str,
    ) -> BoxFuture<'a, BTreeMap<String, Vec<String>>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = {} ORDER BY TABLE_NAME, ORDINAL_POSITION",
                lit(schema)
            );
            Ok(super::group_columns(self.rows(&sql).await?))
        })
    }

    fn resolve_table<'a>(
        &'a self,
        schema: Option<&'a str>,
        table: &'a str,
    ) -> BoxFuture<'a, Option<TableRef>> {
        Box::pin(async move {
            // `lit` above is wrong under NO_BACKSLASH_ESCAPES; this one is not.
            let lit = |v: Option<&str>| super::edit::literal(DbKind::Mysql, v);
            let schema = match schema {
                Some(s) => lit(Some(s)),
                None => Ok("DATABASE()".into()),
            };
            let sql = format!(
                "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE = 'BASE TABLE', 0 \
                 FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
                schema.map_err(anyhow::Error::msg)?,
                lit(Some(table)).map_err(anyhow::Error::msg)?
            );
            let rows = self.rows(&sql).await?;
            if rows.len() > 1 {
                anyhow::bail!("table name {table} is ambiguous");
            }
            Ok(rows.first().map(|r| TableRef {
                schema: super::text(&r[0]),
                name: super::text(&r[1]),
                base: super::truthy(&r[2]),
                inherited: false,
            }))
        })
    }
}
