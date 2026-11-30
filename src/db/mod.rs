//! Database layer. The UI talks to databases only through [`Driver`].

pub mod edit;
pub mod mysql;
pub mod postgres;
pub mod readonly;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use anyhow::Result;

use crate::config::{ConnectionConfig, DbKind};

/// Row limit the UI uses unless the user picks another one.
pub const DEFAULT_ROW_LIMIT: usize = 1000;

/// Boxed future so [`Driver`] stays usable as `Box<dyn Driver>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// One row of text values; `None` is SQL NULL.
pub type Row = Vec<Option<String>>;

#[derive(Debug, Clone, PartialEq)]
pub enum QueryResult {
    /// A result set. `truncated` is true when the server had more rows than the limit.
    Rows {
        columns: Vec<String>,
        rows: Vec<Row>,
        truncated: bool,
    },
    /// A statement without a result set (INSERT, UPDATE, DDL, SET ...).
    Affected(u64),
}

/// Where in the schema tree to list children.
/// Root lists schemas (Postgres) or databases (MySQL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodePath {
    Root,
    Schema(String),
    Table { schema: String, table: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaNode {
    /// A Postgres database; its children come from a connection to it.
    Database {
        name: String,
    },
    Schema {
        name: String,
    },
    Table {
        name: String,
        view: bool,
    },
    Column {
        name: String,
        data_type: String,
        nullable: bool,
        primary_key: bool,
    },
    Index {
        name: String,
        columns: String,
        unique: bool,
    },
    ForeignKey {
        name: String,
        definition: String,
    },
}

/// A table name as the session resolves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRef {
    pub schema: String,
    pub name: String,
    /// A plain (or partitioned) table, not a view or other relation.
    pub base: bool,
    /// Postgres: has inheritance children, whose rows a query on it returns too.
    pub inherited: bool,
}

pub trait Driver: Send + Sync {
    /// Runs `sql` and keeps at most `limit` rows. With several statements, the result of
    /// the last one is returned. Read-only connections check the statement first.
    fn execute<'a>(&'a self, sql: &'a str, limit: usize) -> BoxFuture<'a, QueryResult>;
    /// Cancels the statement `execute` is running, if any. Safe to call from another task.
    fn cancel(&self) -> BoxFuture<'_, ()>;
    /// Lazy schema tree: Root -> schemas, Schema -> tables/views,
    /// Table -> columns, then indexes, then foreign keys. System schemas are hidden.
    fn list_children<'a>(&'a self, path: &'a NodePath) -> BoxFuture<'a, Vec<SchemaNode>>;
    /// Databases this user can connect to, sorted by name. Postgres: no templates, only
    /// `datallowconn` and with CONNECT privilege. MySQL: the same list as `Root`.
    fn list_databases(&self) -> BoxFuture<'_, Vec<String>>;
    /// All tables and views of a schema with their column names in column order.
    fn schema_columns<'a>(
        &'a self,
        schema: &'a str,
    ) -> BoxFuture<'a, BTreeMap<String, Vec<String>>>;
    /// The relation `[schema.]table` names in this session right now (Postgres: by
    /// search_path, MySQL: the current database), `None` if there is none. Names are as the
    /// server sees them (unquoted, case already folded).
    fn resolve_table<'a>(
        &'a self,
        schema: Option<&'a str>,
        table: &'a str,
    ) -> BoxFuture<'a, Option<TableRef>>;
}

/// Connects with the driver for `config.kind`. Read-only is applied on the server session
/// and by the client-side statement check.
pub async fn connect(config: &ConnectionConfig, password: &str) -> Result<Box<dyn Driver>> {
    Ok(match config.kind {
        DbKind::Postgres => Box::new(postgres::PgDriver::connect(config, password).await?),
        DbKind::Mysql => Box::new(mysql::MyDriver::connect(config, password).await?),
    })
}

/// Quotes an identifier: `"name"` for Postgres, `` `name` `` for MySQL, the quote doubled inside.
pub fn quote_ident(kind: DbKind, name: &str) -> String {
    let q = match kind {
        DbKind::Postgres => "\"",
        DbKind::Mysql => "`",
    };
    format!("{q}{}{q}", name.replace(q, &q.repeat(2)))
}

fn rows_of(result: QueryResult) -> Vec<Row> {
    match result {
        QueryResult::Rows { rows, .. } => rows,
        QueryResult::Affected(_) => Vec::new(),
    }
}

fn text(v: &Option<String>) -> String {
    v.clone().unwrap_or_default()
}

fn truthy(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("t" | "1"))
}

/// Builds tree nodes from the result sets of the driver's schema queries.
/// Root: [name]. Schema: [name, is_view]. Table: columns [name, type, nullable, pk],
/// indexes [name, unique, columns], foreign keys [name, definition].
fn nodes(path: &NodePath, sets: Vec<Vec<Row>>) -> Vec<SchemaNode> {
    let mut out = Vec::new();
    for (i, rows) in sets.into_iter().enumerate() {
        for r in rows {
            out.push(match (path, i) {
                (NodePath::Root, _) => SchemaNode::Schema { name: text(&r[0]) },
                (NodePath::Schema(_), _) => SchemaNode::Table {
                    name: text(&r[0]),
                    view: truthy(&r[1]),
                },
                (NodePath::Table { .. }, 0) => SchemaNode::Column {
                    name: text(&r[0]),
                    data_type: text(&r[1]),
                    nullable: truthy(&r[2]),
                    primary_key: truthy(&r[3]),
                },
                (NodePath::Table { .. }, 1) => SchemaNode::Index {
                    name: text(&r[0]),
                    unique: truthy(&r[1]),
                    columns: text(&r[2]),
                },
                (NodePath::Table { .. }, _) => SchemaNode::ForeignKey {
                    name: text(&r[0]),
                    definition: text(&r[1]),
                },
            });
        }
    }
    out
}

/// Groups [table, column] rows into a map.
fn group_columns(rows: Vec<Row>) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        map.entry(text(&r[0])).or_default().push(text(&r[1]));
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote_ident(DbKind::Postgres, "users"), "\"users\"");
        assert_eq!(quote_ident(DbKind::Postgres, "a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident(DbKind::Mysql, "my table"), "`my table`");
        assert_eq!(quote_ident(DbKind::Mysql, "a`b"), "`a``b`");
    }
}
