//! Editing one cell of a result: which results qualify (one plain `SELECT` from one table
//! that has all of its primary key in the result), and the single `UPDATE` that writes it.
//! When in doubt a result is not editable: every check here only ever refuses.

use super::readonly::{TokenKind, tokens};
use super::{Driver, NodePath, SchemaNode, quote_ident};
use crate::config::DbKind;

/// The table a plain `SELECT` reads, names as the server resolves them (Postgres: unquoted
/// names folded to lower case), and its select list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Select {
    pub schema: Option<String>,
    pub table: String,
    /// `None`: `*` or `alias.*`. Else the column names in order.
    pub columns: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub primary_key: bool,
}

/// A table with all its columns, from the schema metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub schema: String,
    pub name: String,
    pub columns: Vec<Column>,
}

/// An editable result: its table and the table column behind each result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub schema: String,
    pub table: String,
    pub columns: Vec<Column>,
}

/// Bare words that read as a value, not as a column of the same name.
const NOT_COLUMNS: &[&str] = &[
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "CURRENT_ROLE",
    "CURRENT_CATALOG",
    "CURRENT_SCHEMA",
    "SESSION_USER",
    "SYSTEM_USER",
    "USER",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "UTC_DATE",
    "UTC_TIME",
    "UTC_TIMESTAMP",
    "NULL",
    "TRUE",
    "FALSE",
    "DEFAULT",
];

/// Clauses that may follow the table.
const CLAUSES: &[&str] = &["WHERE", "ORDER", "LIMIT", "OFFSET"];

const JOINS: &[&str] = &[
    "JOIN",
    "NATURAL",
    "CROSS",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "OUTER",
    "STRAIGHT_JOIN",
];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    /// Quote char and content.
    Quoted(char, String),
    Sym(char),
    Str,
}

impl Tok {
    fn is(&self, kw: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }
}

/// Tokens of the one statement in `sql`, without comments. Refuses comments that the
/// shared tokenizer reads differently from the server.
fn statement(kind: DbKind, sql: &str) -> Result<Vec<Tok>, String> {
    let b: Vec<char> = sql.chars().collect();
    let mut stmts = vec![Vec::new()];
    let mut prev_end = usize::MAX;
    for t in tokens(sql) {
        let text: String = b[t.start..t.end].iter().collect();
        if !t.closed {
            return Err("unclosed quote or comment".into());
        }
        let after = std::mem::replace(&mut prev_end, t.end) == t.start;
        // The tokenizer splits `"a""b"` in two; the server reads one name with a quote in it.
        if t.kind == TokenKind::Quoted
            && after
            && let Some(Tok::Quoted(q, s)) = stmts.last_mut().unwrap().last_mut()
            && *q == b[t.start]
        {
            s.push(*q);
            s.extend(&b[t.start + 1..t.end - 1]);
            continue;
        }
        let tok = match t.kind {
            TokenKind::BlockComment => {
                // Postgres nests block comments, MySQL runs `/*! ... */`; the tokenizer
                // does neither.
                let inner = &text[2..text.len() - 2];
                if inner.contains("/*") || text.starts_with("/*!") || text.starts_with("/*M!") {
                    return Err("a comment the editor cannot read safely".into());
                }
                continue;
            }
            TokenKind::LineComment => {
                // MySQL: `--` starts a comment only before whitespace.
                if kind == DbKind::Mysql && text.chars().nth(2).is_some_and(|c| !c.is_whitespace())
                {
                    return Err("`--` without a space after it".into());
                }
                continue;
            }
            TokenKind::Semicolon => {
                stmts.push(Vec::new());
                continue;
            }
            TokenKind::Word => Tok::Word(text),
            TokenKind::Quoted => {
                Tok::Quoted(b[t.start], b[t.start + 1..t.end - 1].iter().collect())
            }
            TokenKind::Str => Tok::Str,
            TokenKind::Other => Tok::Sym(b[t.start]),
        };
        stmts.last_mut().unwrap().push(tok);
    }
    stmts.retain(|s| !s.is_empty());
    match stmts.len() {
        0 => Err("no statement".into()),
        1 => Ok(stmts.pop().unwrap()),
        _ => Err("more than one statement".into()),
    }
}

/// A name as the server sees it: an unquoted word (Postgres: lower case) or a quoted
/// identifier. MySQL `"..."` is a string unless ANSI_QUOTES is on, so it is no name here.
fn ident(kind: DbKind, t: Option<&Tok>) -> Option<String> {
    match (kind, t?) {
        (DbKind::Postgres, Tok::Word(w)) => Some(w.to_ascii_lowercase()),
        (DbKind::Mysql, Tok::Word(w)) => Some(w.clone()),
        (DbKind::Postgres, Tok::Quoted('"', s)) | (DbKind::Mysql, Tok::Quoted('`', s)) => {
            Some(s.clone())
        }
        _ => None,
    }
}

const LIST: &str =
    "the select list has an expression or alias; only plain column names can be edited";

/// Accepts only `SELECT <list> FROM [schema.]table [[AS] alias] [WHERE ...] [ORDER BY ...]
/// [LIMIT ...] [OFFSET ...]`, `<list>` being `*`, `alias.*` or plain column names
/// (optionally qualified by the table or its alias). Err: why not, for the status bar.
pub fn parse_select(kind: DbKind, sql: &str) -> Result<Select, String> {
    let t = statement(kind, sql)?;
    let word = |i: usize, kw: &str| t.get(i).is_some_and(|x| x.is(kw));
    if !word(0, "SELECT") {
        return Err("not a SELECT".into());
    }
    if word(1, "DISTINCT") {
        return Err("SELECT DISTINCT".into());
    }
    // Select list: (qualifier, name); name None is `*`.
    let mut items: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut i = 1;
    loop {
        let bare = |i: usize| matches!(t.get(i), Some(Tok::Word(w)) if NOT_COLUMNS.iter().any(|k| w.eq_ignore_ascii_case(k)));
        let item = if t.get(i) == Some(&Tok::Sym('*')) {
            i += 1;
            (None, None)
        } else if let Some(a) = ident(kind, t.get(i)).filter(|_| !bare(i)) {
            if t.get(i + 1) == Some(&Tok::Sym('.')) {
                i += 2;
                if t.get(i) == Some(&Tok::Sym('*')) {
                    i += 1;
                    (Some(a), None)
                } else {
                    let b = ident(kind, t.get(i)).filter(|_| !bare(i)).ok_or(LIST)?;
                    i += 1;
                    (Some(a), Some(b))
                }
            } else {
                i += 1;
                (None, Some(a))
            }
        } else {
            return Err(LIST.into());
        };
        items.push(item);
        match t.get(i) {
            Some(Tok::Sym(',')) => i += 1,
            Some(x) if x.is("FROM") => break,
            _ => return Err(LIST.into()),
        }
    }
    let star = items.iter().any(|(_, n)| n.is_none());
    if star && items.len() > 1 {
        return Err("* together with other columns".into());
    }
    i += 1; // FROM
    for x in &t[i..] {
        let why = match x {
            x if x.is("SELECT") => "a subquery",
            x if x.is("UNION") || x.is("INTERSECT") || x.is("EXCEPT") => {
                "UNION / INTERSECT / EXCEPT"
            }
            x if x.is("GROUP") || x.is("HAVING") => "GROUP BY / HAVING",
            x if x.is("WINDOW") || x.is("OVER") => "a window",
            x if x.is("JOIN") => "a JOIN",
            x if x.is("INTO") => "SELECT INTO",
            _ => continue,
        };
        return Err(why.into());
    }
    if word(i, "ONLY") || word(i, "LATERAL") {
        return Err("FROM ONLY / LATERAL".into());
    }
    let first = ident(kind, t.get(i)).ok_or("the FROM clause is not a plain table name")?;
    i += 1;
    let (schema, table) = if t.get(i) == Some(&Tok::Sym('.')) {
        let second =
            ident(kind, t.get(i + 1)).ok_or("the FROM clause is not a plain table name")?;
        i += 2;
        if t.get(i) == Some(&Tok::Sym('.')) {
            return Err("a table name with more than two parts".into());
        }
        (Some(first), second)
    } else {
        (None, first)
    };
    let alias_at = if word(i, "AS") { i + 1 } else { i };
    let alias = match t.get(alias_at) {
        Some(x) if CLAUSES.iter().chain(JOINS).any(|c| x.is(c)) => None,
        x => ident(kind, x).inspect(|_| i = alias_at + 1),
    };
    if word(alias_at, "AS") && alias.is_none() {
        return Err("the FROM clause is not a plain table name".into());
    }
    match t.get(i) {
        None => {}
        Some(x) if CLAUSES.iter().any(|c| x.is(c)) => {}
        Some(Tok::Sym(',')) => return Err("more than one table in FROM".into()),
        Some(x) if JOINS.iter().any(|j| x.is(j)) => return Err("a JOIN".into()),
        Some(_) => {
            return Err("only WHERE, ORDER BY, LIMIT and OFFSET may follow the table".into());
        }
    }
    // A qualifier must name the one table.
    let same = |a: &str, b: &str| match kind {
        DbKind::Postgres => a == b,
        DbKind::Mysql => a.eq_ignore_ascii_case(b),
    };
    for (q, _) in &items {
        if let Some(q) = q
            && !alias.as_deref().is_some_and(|a| same(a, q))
            && !same(q, &table)
        {
            return Err(format!("{q} is not the table or its alias"));
        }
    }
    Ok(Select {
        schema,
        table,
        columns: (!star).then(|| items.into_iter().filter_map(|(_, n)| n).collect()),
    })
}

/// The table `s` reads, with its columns, through the driver. Run it in the session that ran
/// `s`, before anything else: an unqualified name resolves like it did for the query.
pub async fn load_table(driver: &dyn Driver, s: &Select) -> Result<Table, String> {
    let e = |e: anyhow::Error| format!("{e:#}");
    let name = match &s.schema {
        Some(sc) => format!("{sc}.{}", s.table),
        None => s.table.clone(),
    };
    let r = driver
        .resolve_table(s.schema.as_deref(), &s.table)
        .await
        .map_err(e)?
        .ok_or_else(|| format!("table {name} not found"))?;
    let name = format!("{}.{}", r.schema, r.name);
    if !r.base {
        return Err(format!("{name} is a view, not a table"));
    }
    if r.inherited {
        return Err(format!(
            "{name} has child tables; its primary key does not cover their rows"
        ));
    }
    let path = NodePath::Table {
        schema: r.schema.clone(),
        table: r.name.clone(),
    };
    let columns = driver
        .list_children(&path)
        .await
        .map_err(e)?
        .into_iter()
        .filter_map(|n| match n {
            SchemaNode::Column {
                name,
                data_type,
                primary_key,
                ..
            } => Some(Column {
                name,
                data_type,
                primary_key,
            }),
            _ => None,
        })
        .collect();
    Ok(Table {
        schema: r.schema,
        name: r.name,
        columns,
    })
}

/// MySQL compares these with a string as a double; `binary` and `bit` keys arrive as lossy
/// text over the text protocol.
fn mysql_type(data_type: &str) -> (bool, bool) {
    let t = data_type.to_ascii_lowercase();
    let numeric = [
        "tinyint",
        "smallint",
        "mediumint",
        "int",
        "bigint",
        "decimal",
        "numeric",
    ]
    .iter()
    .any(|p| t.starts_with(p));
    let binary = [
        "bit",
        "binary",
        "varbinary",
        "tinyblob",
        "blob",
        "mediumblob",
        "longblob",
    ]
    .iter()
    .any(|p| t.starts_with(p));
    (numeric, binary)
}

/// Checks that result `columns` (names as the server sent them) are exactly what `s` asked
/// for from `table` and that the whole primary key is among them.
pub fn target(
    kind: DbKind,
    s: &Select,
    table: &Table,
    columns: &[String],
) -> Result<Target, String> {
    let same = |a: &str, b: &str| match kind {
        DbKind::Postgres => a == b,
        DbKind::Mysql => a.eq_ignore_ascii_case(b),
    };
    let name = format!("{}.{}", table.schema, table.name);
    let keys: Vec<&Column> = table.columns.iter().filter(|c| c.primary_key).collect();
    if keys.is_empty() {
        return Err(format!("{name} has no primary key"));
    }
    // The server's column names must match what the parse saw: a mismatch means the server
    // read the statement differently.
    let expected: Vec<&str> = match &s.columns {
        Some(list) => list.iter().map(String::as_str).collect(),
        None => table.columns.iter().map(|c| c.name.as_str()).collect(),
    };
    if expected.len() != columns.len() || !expected.iter().zip(columns).all(|(a, b)| same(a, b)) {
        return Err("the result columns do not match the select list".into());
    }
    let mut out: Vec<Column> = Vec::new();
    for c in columns {
        let col = table
            .columns
            .iter()
            .find(|t| same(&t.name, c))
            .ok_or_else(|| format!("{c} is not a column of {name}"))?;
        if out.iter().any(|o| o.name == col.name) {
            return Err(format!("column {c} appears twice"));
        }
        out.push(col.clone());
    }
    for k in keys {
        if !out.iter().any(|o| o.name == k.name) {
            return Err(format!(
                "primary key column {} is not in the result",
                k.name
            ));
        }
        if kind == DbKind::Mysql && mysql_type(&k.data_type).1 {
            return Err(format!("primary key column {} is binary", k.name));
        }
    }
    Ok(Target {
        schema: table.schema.clone(),
        table: table.name.clone(),
        columns: out,
    })
}

/// A SQL string literal for `value`, or `NULL`. Values without a backslash are `'...'` with
/// `'` doubled, read the same in every mode. With a backslash: Postgres `E'...'` (backslash
/// and quote escaped, whatever `standard_conforming_strings` is), MySQL a utf8mb4 hex string
/// (with or without NO_BACKSLASH_ESCAPES). NUL cannot be stored in text: refused.
pub fn literal(kind: DbKind, value: Option<&str>) -> Result<String, String> {
    let Some(v) = value else {
        return Ok("NULL".into());
    };
    if v.contains('\0') {
        return Err("the value contains a NUL character".into());
    }
    if !v.contains('\\') {
        return Ok(format!("'{}'", v.replace('\'', "''")));
    }
    Ok(match kind {
        DbKind::Postgres => format!("E'{}'", v.replace('\\', "\\\\").replace('\'', "''")),
        DbKind::Mysql => {
            let hex: String = v.bytes().map(|b| format!("{b:02X}")).collect();
            format!("_utf8mb4 X'{hex}'")
        }
    })
}

/// `-?digits[.digits]`
fn plain_number(v: &str) -> bool {
    let v = v.strip_prefix('-').unwrap_or(v);
    let mut parts = v.splitn(2, '.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_some_and(digits) && parts.next().is_none_or(digits)
}

/// The one statement that sets column `col` of `row` (a result row of `t`) to `value`, keyed
/// by the row's primary key. Err when the row cannot be pinned down exactly.
pub fn update_sql(
    kind: DbKind,
    t: &Target,
    row: &[Option<String>],
    col: usize,
    value: Option<&str>,
) -> Result<String, String> {
    if row.len() != t.columns.len() || col >= row.len() {
        return Err("the row does not match the result columns".into());
    }
    // MySQL text protocol: invalid UTF-8 arrives as U+FFFD, so the text is not the value.
    let lossy =
        |v: Option<&str>| kind == DbKind::Mysql && v.is_some_and(|v| v.contains('\u{FFFD}'));
    if lossy(row[col].as_deref()) {
        return Err("the value is binary data, not text".into());
    }
    let q = |n: &str| quote_ident(kind, n);
    let mut keys = Vec::new();
    for (c, v) in t.columns.iter().zip(row).filter(|(c, _)| c.primary_key) {
        let Some(v) = v else {
            return Err(format!("primary key {} is NULL in this row", c.name));
        };
        if lossy(Some(v)) {
            return Err(format!("primary key {} is binary data, not text", c.name));
        }
        // MySQL compares a number column with a string as a double: exact numbers stay bare.
        let lit = if kind == DbKind::Mysql && mysql_type(&c.data_type).0 && plain_number(v) {
            v.clone()
        } else {
            literal(kind, Some(v))?
        };
        keys.push(format!("{} = {lit}", q(&c.name)));
    }
    Ok(format!(
        "UPDATE {}.{} SET {} = {} WHERE {}",
        q(&t.schema),
        q(&t.table),
        q(&t.columns[col].name),
        literal(kind, value)?,
        keys.join(" AND ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use DbKind::{Mysql, Postgres};

    fn sel(schema: Option<&str>, table: &str, cols: Option<&[&str]>) -> Select {
        Select {
            schema: schema.map(Into::into),
            table: table.into(),
            columns: cols.map(|c| c.iter().map(|s| s.to_string()).collect()),
        }
    }

    #[test]
    fn editable_statements() {
        let p = |sql: &str| parse_select(Postgres, sql);
        let m = |sql: &str| parse_select(Mysql, sql);
        assert_eq!(
            p("select * from customers"),
            Ok(sel(None, "customers", None))
        );
        assert_eq!(
            p("SELECT * FROM shop.Customers WHERE id > 1 ORDER BY name LIMIT 5 OFFSET 2;"),
            Ok(sel(Some("shop"), "customers", None))
        );
        assert_eq!(
            p("select c.* from shop.customers c where c.id = 1"),
            Ok(sel(Some("shop"), "customers", None))
        );
        assert_eq!(
            p("select c.id, name, customers.email from customers as c"),
            Ok(sel(None, "customers", Some(&["id", "name", "email"])))
        );
        // Quoted names keep their case; trailing semicolons and comments are fine.
        assert_eq!(
            p("-- hi\nselect \"Id\", \"a\"\"b\" /* c */ from \"Shop\".\"My T\";;  -- end"),
            Ok(sel(Some("Shop"), "My T", Some(&["Id", "a\"b"])))
        );
        assert_eq!(
            m("select `id`, Name from `shop`.`Customers` where id in (1, 2)"),
            Ok(sel(Some("shop"), "Customers", Some(&["id", "Name"])))
        );
        // `"a""b"` is one name with a quote in it; `"a" "b"` a table and an alias.
        assert_eq!(p("select * from \"a\"\"b\"").unwrap().table, "a\"b");
        assert_eq!(p("select * from \"a\" \"b\"").unwrap().table, "a");
        assert_eq!(m("select * from `a``b`").unwrap().table, "a`b");
        // A WHERE with strings and keywords inside them.
        assert!(p("select * from t where a = 'select x union y' and b is distinct from c").is_ok());
    }

    #[test]
    fn statements_that_are_not_editable() {
        for (sql, why) in [
            ("select * from a join b on a.id = b.id", "JOIN"),
            ("select * from a left join b using (id)", "JOIN"),
            ("select * from a x join b on true", "JOIN"),
            // `"a""b"` is one name to the server, not a table and an alias.
            ("select * from \"a\"\"b\" join c", "JOIN"),
            ("select * from \"a\" \"b\" join c", "JOIN"),
            ("select * from a, b", "more than one table"),
            ("select name as n from t", "expression or alias"),
            ("select name n from t", "expression or alias"),
            ("select upper(name) from t", "expression or alias"),
            ("select id + 1 from t", "expression or alias"),
            ("select 'x' from t", "expression or alias"),
            ("select current_user from t", "expression or alias"),
            ("select distinct id from t", "DISTINCT"),
            ("select * from t where id in (select id from u)", "subquery"),
            ("select * from (select * from t) x", "subquery"),
            ("select * from t x, u", "more than one table"),
            ("with x as (select 1) select * from x", "not a SELECT"),
            ("select * from t union select * from u", "UNION"),
            ("select id from t group by id", "GROUP BY"),
            (
                "select id from t where 1 = 1 having count(*) > 1",
                "GROUP BY",
            ),
            ("select *, id from t", "* together"),
            ("select id, * from t", "* together"),
            ("select 1; select * from t", "more than one statement"),
            ("select * from t; delete from t", "more than one statement"),
            ("update t set a = 1", "not a SELECT"),
            ("", "no statement"),
            ("select * from only t", "ONLY"),
            ("select * from t c(a, b)", "only WHERE"),
            ("select * from t tablesample system (10)", "only WHERE"),
            ("select * from t for update", "only WHERE"),
            ("select * from a.b.c", "more than two parts"),
            ("select x.id from t c", "not the table or its alias"),
            ("select * from t /* /* */ x */", "comment"),
            ("select 'unclosed from t", "unclosed"),
        ] {
            let r = parse_select(Postgres, sql);
            assert!(
                r.as_ref().is_err_and(|e| e.contains(why)),
                "{sql}: {r:?}, want {why}"
            );
        }
        for (sql, why) in [
            ("select \"id\" from t", "expression or alias"),
            ("select * /*! , 1 as id */ from t", "comment"),
            ("select name--1 as id\nfrom t", "`--`"),
            ("select * from t where a = 1 into @x", "INTO"),
            ("select * from t into @x", "INTO"),
        ] {
            let r = parse_select(Mysql, sql);
            assert!(
                r.as_ref().is_err_and(|e| e.contains(why)),
                "{sql}: {r:?}, want {why}"
            );
        }
        // MySQL comment with a space is a comment.
        assert!(parse_select(Mysql, "select * from t -- x").is_ok());
    }

    fn col(name: &str, data_type: &str, pk: bool) -> Column {
        Column {
            name: name.into(),
            data_type: data_type.into(),
            primary_key: pk,
        }
    }

    fn customers() -> Table {
        Table {
            schema: "shop".into(),
            name: "customers".into(),
            columns: vec![
                col("id", "integer", true),
                col("name", "text", false),
                col("email", "text", false),
            ],
        }
    }

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn target_needs_the_whole_key_and_matching_columns() {
        let t = customers();
        let star = sel(None, "customers", None);
        let ok = target(Postgres, &star, &t, &names(&["id", "name", "email"])).unwrap();
        assert_eq!(ok.columns, t.columns);
        let list = |c: &[&str]| sel(None, "customers", Some(c));
        let err = |kind, s: &Select, cols: &[&str]| target(kind, s, &t, &names(cols)).unwrap_err();
        assert!(err(Postgres, &star, &["id", "name"]).contains("do not match"));
        assert!(err(Postgres, &list(&["name"]), &["name"]).contains("primary key column id"));
        assert!(err(Postgres, &list(&["id", "id"]), &["id", "id"]).contains("twice"));
        assert!(err(Postgres, &list(&["id", "x"]), &["id", "x"]).contains("not a column"));
        // The server named the column differently from the parse.
        assert!(err(Postgres, &list(&["name"]), &["id"]).contains("do not match"));
        assert!(err(Postgres, &list(&["id", "Name"]), &["id", "Name"]).contains("not a column"));
        // MySQL names are case-insensitive; the table's spelling is used.
        let m = target(Mysql, &list(&["ID", "Name"]), &t, &names(&["ID", "Name"])).unwrap();
        assert_eq!(m.columns[1].name, "name");
        assert!(err(Mysql, &list(&["id", "ID"]), &["id", "ID"]).contains("twice"));
        // No primary key (views have none either).
        let mut nopk = t.clone();
        nopk.columns[0].primary_key = false;
        assert!(
            target(Postgres, &star, &nopk, &names(&["id", "name", "email"]))
                .unwrap_err()
                .contains("no primary key")
        );
        // Composite key: both parts needed.
        let mut two = t.clone();
        two.columns[1].primary_key = true;
        assert!(err_two(&two, &["id", "email"]).contains("primary key column name"));
        assert!(
            target(
                Postgres,
                &list(&["name", "id"]),
                &two,
                &names(&["name", "id"])
            )
            .is_ok()
        );
        // MySQL binary key.
        let mut bin = t.clone();
        bin.columns[0].data_type = "varbinary(16)".into();
        assert!(
            target(Mysql, &star, &bin, &names(&["id", "name", "email"]))
                .unwrap_err()
                .contains("binary")
        );
    }

    fn err_two(t: &Table, cols: &[&str]) -> String {
        target(
            Postgres,
            &sel(None, "customers", Some(cols)),
            t,
            &names(cols),
        )
        .unwrap_err()
    }

    #[test]
    fn literals() {
        for kind in [Postgres, Mysql] {
            assert_eq!(literal(kind, None).unwrap(), "NULL");
            assert_eq!(literal(kind, Some("")).unwrap(), "''");
            assert_eq!(literal(kind, Some("a'b")).unwrap(), "'a''b'");
            assert_eq!(
                literal(kind, Some("'; drop table x; --")).unwrap(),
                "'''; drop table x; --'"
            );
            assert_eq!(literal(kind, Some("a\nb 😀")).unwrap(), "'a\nb 😀'");
            assert!(literal(kind, Some("a\0b")).is_err());
        }
        assert_eq!(literal(Postgres, Some("a\\b")).unwrap(), r"E'a\\b'");
        assert_eq!(literal(Postgres, Some("a\\'b")).unwrap(), r"E'a\\''b'");
        assert_eq!(literal(Postgres, Some("\\")).unwrap(), r"E'\\'");
        assert_eq!(literal(Mysql, Some("a\\b")).unwrap(), "_utf8mb4 X'615C62'");
        assert_eq!(
            literal(Mysql, Some("\\'é")).unwrap(),
            "_utf8mb4 X'5C27C3A9'"
        );
        // The read-only tokenizer (no backslash escapes) sees one string region, so the
        // statement checks read an UPDATE with such a literal correctly.
        let sql = format!(
            "update t set a = {} where id = 1",
            literal(Postgres, Some("x\\'; delete from t; --")).unwrap()
        );
        assert_eq!(crate::db::readonly::destructive(&sql), None);
        assert!(crate::db::readonly::statement_at(&sql, 0).is_some_and(|s| s == sql));
    }

    #[test]
    fn update_statement() {
        let t = target(
            Postgres,
            &sel(None, "customers", None),
            &customers(),
            &names(&["id", "name", "email"]),
        )
        .unwrap();
        let row = vec![Some("7".into()), Some("Ada".into()), None];
        assert_eq!(
            update_sql(Postgres, &t, &row, 1, Some("O'Hara")).unwrap(),
            r#"UPDATE "shop"."customers" SET "name" = 'O''Hara' WHERE "id" = '7'"#
        );
        assert_eq!(
            update_sql(Postgres, &t, &row, 2, None).unwrap(),
            r#"UPDATE "shop"."customers" SET "email" = NULL WHERE "id" = '7'"#
        );
        // Editing the key itself: the WHERE has the old value.
        assert_eq!(
            update_sql(Postgres, &t, &row, 0, Some("8")).unwrap(),
            r#"UPDATE "shop"."customers" SET "id" = '8' WHERE "id" = '7'"#
        );
        let mut null_key = row.clone();
        null_key[0] = None;
        assert!(
            update_sql(Postgres, &t, &null_key, 1, Some("x"))
                .unwrap_err()
                .contains("NULL")
        );
        // MySQL: a number key stays bare, a text key is quoted; lossy text is refused.
        let mut mt = t.clone();
        mt.columns[0].data_type = "bigint unsigned".into();
        assert_eq!(
            update_sql(Mysql, &mt, &row, 1, Some("a\\b")).unwrap(),
            "UPDATE `shop`.`customers` SET `name` = _utf8mb4 X'615C62' WHERE `id` = 7"
        );
        let text_key = vec![Some("007".into()), Some("x".into()), None];
        mt.columns[0].data_type = "varchar(10)".into();
        assert!(
            update_sql(Mysql, &mt, &text_key, 1, Some("y"))
                .unwrap()
                .ends_with("WHERE `id` = '007'")
        );
        mt.columns[0].data_type = "int".into();
        let odd = vec![Some("1e3".into()), Some("x".into()), None];
        assert!(
            update_sql(Mysql, &mt, &odd, 1, Some("y"))
                .unwrap()
                .ends_with("WHERE `id` = '1e3'")
        );
        let lossy = vec![Some("1".into()), Some("a\u{FFFD}".into()), None];
        assert!(update_sql(Mysql, &mt, &lossy, 1, Some("y")).is_err());
        assert!(update_sql(Postgres, &t, &lossy, 1, Some("y")).is_ok());
        // Composite key.
        let mut two = customers();
        two.columns[2].primary_key = true;
        let t2 = target(
            Postgres,
            &sel(None, "customers", None),
            &two,
            &names(&["id", "name", "email"]),
        )
        .unwrap();
        let row2 = vec![Some("1".into()), Some("n".into()), Some("e".into())];
        assert_eq!(
            update_sql(Postgres, &t2, &row2, 1, Some("m")).unwrap(),
            r#"UPDATE "shop"."customers" SET "name" = 'm' WHERE "id" = '1' AND "email" = 'e'"#
        );
        assert!(
            plain_number("-12.50")
                && plain_number("0")
                && !plain_number("1.")
                && !plain_number("")
                && !plain_number("1e3")
                && !plain_number(" 1")
        );
    }
}
