//! Built-in completion: the read-only tokenizer plus a scan of the statement's clauses.
//! No parser, so it copes with incomplete statements.

use std::collections::BTreeMap;

use super::{Completion, CompletionItem, ItemKind, Request, SchemaCache, TableInfo, rank};
use crate::config::DbKind;
use crate::db::quote_ident;
use crate::db::readonly::{Token, TokenKind, tokens};

const STATEMENTS: &[&str] = &[
    "SELECT",
    "INSERT INTO",
    "UPDATE",
    "DELETE FROM",
    "WITH",
    "VALUES",
    "TABLE",
    "EXPLAIN",
    "SHOW",
    "CREATE TABLE",
    "CREATE VIEW",
    "CREATE INDEX",
    "ALTER TABLE",
    "DROP TABLE",
    "TRUNCATE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SET",
];
const PG_STATEMENTS: &[&str] = &["COPY", "VACUUM", "ANALYZE"];
const MY_STATEMENTS: &[&str] = &["DESCRIBE", "USE", "REPLACE INTO"];

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "ON",
    "USING",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "UNION",
    "UNION ALL",
    "EXCEPT",
    "INTERSECT",
    "DISTINCT",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "NULL",
    "LIKE",
    "BETWEEN",
    "EXISTS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ASC",
    "DESC",
    "INTO",
    "VALUES",
    "SET",
    "DEFAULT",
    "TRUE",
    "FALSE",
    "ALL",
    "ANY",
    "CAST",
];
const PG_KEYWORDS: &[&str] = &["ILIKE", "RETURNING", "ON CONFLICT", "LATERAL", "NULLS LAST"];
const MY_KEYWORDS: &[&str] = &["REGEXP", "STRAIGHT_JOIN", "ON DUPLICATE KEY UPDATE"];

/// Whether `word` is a word of any statement or keyword above, in any dialect.
pub fn is_keyword(word: &str) -> bool {
    [
        STATEMENTS,
        PG_STATEMENTS,
        MY_STATEMENTS,
        KEYWORDS,
        PG_KEYWORDS,
        MY_KEYWORDS,
    ]
    .iter()
    .flat_map(|l| l.iter())
    .flat_map(|p| p.split_whitespace())
    .any(|k| k.eq_ignore_ascii_case(word))
}

const FUNCTIONS: &[&str] = &[
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "coalesce",
    "nullif",
    "lower",
    "upper",
    "length",
    "substring",
    "trim",
    "replace",
    "concat",
    "abs",
    "round",
    "now",
    "current_date",
    "current_timestamp",
];
const PG_FUNCTIONS: &[&str] = &[
    "string_agg",
    "array_agg",
    "date_trunc",
    "to_char",
    "generate_series",
    "jsonb_build_object",
    "jsonb_agg",
];
const MY_FUNCTIONS: &[&str] = &[
    "group_concat",
    "ifnull",
    "date_format",
    "str_to_date",
    "json_extract",
    "curdate",
    "last_insert_id",
];

/// Words that end a table reference and that an identifier must be quoted to be.
const RESERVED: &[&str] = &[
    "all",
    "and",
    "any",
    "as",
    "asc",
    "between",
    "by",
    "case",
    "check",
    "column",
    "constraint",
    "create",
    "cross",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "key",
    "lateral",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "set",
    "table",
    "then",
    "to",
    "true",
    "union",
    "unique",
    "update",
    "user",
    "using",
    "values",
    "when",
    "where",
    "window",
    "with",
];

fn reserved(w: &str) -> bool {
    RESERVED.contains(&w.to_lowercase().as_str())
}

/// An identifier as written: quoted ones match exactly, bare ones case-insensitively.
#[derive(Debug, Clone)]
struct Name {
    text: String,
    quoted: bool,
}

impl Name {
    fn matches(&self, s: &str) -> bool {
        if self.quoted {
            self.text == s
        } else {
            self.text.eq_ignore_ascii_case(s)
        }
    }

    /// Same name: exact if either side is quoted, else case-insensitive.
    fn same(&self, other: &Name) -> bool {
        if self.quoted || other.quoted {
            self.text == other.text
        } else {
            self.text.eq_ignore_ascii_case(&other.text)
        }
    }
}

struct TableRef<'t> {
    schema: Option<Name>,
    table: Name,
    alias: Option<Name>,
    /// A subquery in FROM (`table` is then its alias): its tokens and the alias's column
    /// list, if it has one.
    body: Option<&'t [&'t Token]>,
    columns: Option<Vec<Name>>,
    /// Parentheses around it, and its index in the tokens scanned.
    depth: usize,
    pos: usize,
}

/// `WITH name [(columns)] AS (body)`.
struct Cte<'t> {
    name: Name,
    columns: Option<Vec<Name>>,
    body: &'t [&'t Token],
    /// Where `body` is in the tokens scanned.
    span: std::ops::Range<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Context {
    Start,
    Table,
    Column,
    General,
}

struct Scan<'a> {
    chars: Vec<char>,
    req: &'a Request<'a>,
    cache: &'a SchemaCache,
    missing: Option<String>,
}

impl<'a> Scan<'a> {
    fn text(&self, t: &Token) -> String {
        self.chars[t.start..t.end].iter().collect()
    }

    fn is(&self, t: &Token, c: char) -> bool {
        t.kind == TokenKind::Other && self.chars[t.start] == c
    }

    /// Uppercased bare word.
    fn word(&self, t: &Token) -> Option<String> {
        (t.kind == TokenKind::Word).then(|| self.text(t).to_uppercase())
    }

    fn name(&self, t: &Token) -> Option<Name> {
        match t.kind {
            TokenKind::Word => Some(Name {
                text: self.text(t),
                quoted: false,
            }),
            TokenKind::Quoted => {
                let q = self.chars[t.start];
                let end = if t.closed { t.end - 1 } else { t.end };
                let inner: String = self.chars[t.start + 1..end].iter().collect();
                Some(Name {
                    text: inner.replace(&format!("{q}{q}"), &q.to_string()),
                    quoted: true,
                })
            }
            _ => None,
        }
    }

    /// FROM / JOIN / UPDATE / INTO / TABLE references: `[schema.]table [[AS] alias]` or
    /// `(subquery) [AS] alias [(columns)]`, comma lists after FROM. Also those inside
    /// subqueries, with their depth.
    fn table_refs<'t>(&self, stmt: &'t [&'t Token]) -> Vec<TableRef<'t>> {
        let depths = self.depths(stmt);
        let mut refs = Vec::new();
        for (k, t) in stmt.iter().enumerate() {
            let list = match self.word(t).as_deref() {
                Some("FROM" | "UPDATE") => true,
                Some("JOIN" | "INTO" | "TABLE") => false,
                _ => continue,
            };
            let mut i = k + 1;
            loop {
                if self
                    .word_at(stmt, i)
                    .is_some_and(|w| w == "ONLY" || w == "LATERAL")
                {
                    i += 1;
                }
                let (depth, pos) = (depths.get(i).copied().unwrap_or(0), i);
                let (schema, table, alias, body) = if stmt.get(i).is_some_and(|t| self.is(t, '(')) {
                    let Some(end) = self.close(stmt, i) else {
                        break;
                    };
                    let body = &stmt[i + 1..end];
                    i = end + 1;
                    if self.word_at(stmt, i).as_deref() == Some("AS") {
                        i += 1;
                    }
                    // A subquery needs an alias to be referred to.
                    let Some(alias) = self.alias_at(stmt, i) else {
                        break;
                    };
                    i += 1;
                    (None, alias.clone(), Some(alias), Some(body))
                } else {
                    let Some(first) = stmt.get(i).and_then(|t| self.name(t)) else {
                        break;
                    };
                    i += 1;
                    let (schema, table) = match (stmt.get(i), stmt.get(i + 1)) {
                        (Some(d), Some(t)) if self.is(d, '.') && self.name(t).is_some() => {
                            i += 2;
                            (Some(first), self.name(t).unwrap())
                        }
                        _ => (None, first),
                    };
                    if self.word_at(stmt, i).as_deref() == Some("AS") {
                        i += 1;
                    }
                    let alias = self.alias_at(stmt, i);
                    if alias.is_some() {
                        i += 1;
                    }
                    (schema, table, alias, None)
                };
                let mut columns = None;
                if body.is_some() && stmt.get(i).is_some_and(|t| self.is(t, '(')) {
                    let Some((names, next)) = self.name_list(stmt, i) else {
                        break;
                    };
                    columns = Some(names);
                    i = next;
                }
                refs.push(TableRef {
                    schema,
                    table,
                    alias,
                    body,
                    columns,
                    depth,
                    pos,
                });
                match stmt.get(i) {
                    Some(t) if list && self.is(t, ',') => i += 1,
                    _ => break,
                }
            }
        }
        refs
    }

    fn word_at(&self, toks: &[&Token], i: usize) -> Option<String> {
        toks.get(i).and_then(|t| self.word(t))
    }

    fn alias_at(&self, toks: &[&Token], i: usize) -> Option<Name> {
        toks.get(i)
            .and_then(|t| self.name(t))
            .filter(|n| n.quoted || !reserved(&n.text))
    }

    /// Open parentheses before each token.
    fn depths(&self, toks: &[&Token]) -> Vec<usize> {
        let mut d = 0usize;
        toks.iter()
            .map(|t| {
                if self.is(t, ')') {
                    d = d.saturating_sub(1);
                }
                let here = d;
                if self.is(t, '(') {
                    d += 1;
                }
                here
            })
            .collect()
    }

    /// Index of the `)` that closes the `(` at `open`.
    fn close(&self, toks: &[&Token], open: usize) -> Option<usize> {
        let mut d = 0;
        for (k, t) in toks.iter().enumerate().skip(open) {
            if self.is(t, '(') {
                d += 1;
            } else if self.is(t, ')') {
                d -= 1;
                if d == 0 {
                    return Some(k);
                }
            }
        }
        None
    }

    /// `(a, b, ...)` at `open`: the names and the index after the `)`.
    fn name_list(&self, toks: &[&Token], open: usize) -> Option<(Vec<Name>, usize)> {
        let end = self.close(toks, open)?;
        let names = toks[open + 1..end]
            .split(|t| self.is(t, ','))
            .map(|n| match n {
                [t] => self.name(t),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some((names, end + 1))
    }

    /// Every `WITH` list in the statement, nested ones too. Unclosed bodies are left out.
    fn ctes<'t>(&self, toks: &'t [&'t Token]) -> Vec<Cte<'t>> {
        let mut out = Vec::new();
        for (k, t) in toks.iter().enumerate() {
            if self.word(t).as_deref() != Some("WITH") {
                continue;
            }
            let mut i = k + 1;
            if self.word_at(toks, i).as_deref() == Some("RECURSIVE") {
                i += 1;
            }
            while let Some(name) = toks.get(i).and_then(|t| self.name(t)) {
                i += 1;
                let mut columns = None;
                if toks.get(i).is_some_and(|t| self.is(t, '(')) {
                    let Some((names, next)) = self.name_list(toks, i) else {
                        break;
                    };
                    columns = Some(names);
                    i = next;
                }
                if self.word_at(toks, i).as_deref() != Some("AS") {
                    break;
                }
                i += 1;
                for w in ["NOT", "MATERIALIZED"] {
                    if self.word_at(toks, i).as_deref() == Some(w) {
                        i += 1;
                    }
                }
                let end = match toks.get(i) {
                    Some(t) if self.is(t, '(') => self.close(toks, i),
                    _ => None,
                };
                let Some(end) = end else { break };
                out.push(Cte {
                    name,
                    columns,
                    body: &toks[i + 1..end],
                    span: i + 1..end,
                });
                i = end + 1;
                if !toks.get(i).is_some_and(|t| self.is(t, ',')) {
                    break;
                }
                i += 1;
            }
        }
        out
    }

    /// A column name as the server reports it: Postgres folds bare names to lower case.
    fn out_name(&self, n: &Name) -> String {
        if n.quoted || self.req.kind == DbKind::Mysql {
            n.text.clone()
        } else {
            n.text.to_lowercase()
        }
    }

    /// Columns of a table reference: (name shown as detail, columns). A subquery or CTE by
    /// its select list; `None` when that cannot be told.
    fn ref_columns(
        &mut self,
        r: &TableRef,
        ctes: &[Cte],
        depth: usize,
    ) -> Option<(String, Vec<String>)> {
        if let Some(body) = r.body {
            let cols = match &r.columns {
                Some(c) => c.iter().map(|n| self.out_name(n)).collect(),
                None => self.select_columns(body, ctes, depth)?,
            };
            return Some((r.table.text.clone(), cols));
        }
        if r.schema.is_none()
            && let Some(c) = ctes.iter().find(|c| c.name.same(&r.table))
        {
            return self.cte_columns(c, ctes, depth);
        }
        self.columns(r.schema.as_ref(), &r.table)
    }

    fn cte_columns(
        &mut self,
        c: &Cte,
        ctes: &[Cte],
        depth: usize,
    ) -> Option<(String, Vec<String>)> {
        let cols = match &c.columns {
            Some(names) => names.iter().map(|n| self.out_name(n)).collect(),
            None => self.select_columns(c.body, ctes, depth)?,
        };
        Some((c.name.text.clone(), cols))
    }

    /// Output columns of a query body: its (first) select list. An expression without an
    /// alias is skipped; `*` and `x.*` expand from the tables the query reads, and give
    /// `None` when one of them is not known.
    fn select_columns(
        &mut self,
        body: &[&Token],
        ctes: &[Cte],
        depth: usize,
    ) -> Option<Vec<String>> {
        if depth > 8 {
            return None; // a recursive CTE without a column list
        }
        let depths = self.depths(body);
        let top = |k: usize, words: &[&str]| {
            depths[k] == 0
                && self
                    .word(body[k])
                    .is_some_and(|w| words.contains(&w.as_str()))
        };
        let end = (0..body.len())
            .find(|&k| top(k, &["UNION", "INTERSECT", "EXCEPT"]))
            .unwrap_or(body.len());
        let body = &body[..end];
        let mut start = (0..body.len()).find(|&k| top(k, &["SELECT"]))? + 1;
        match self.word_at(body, start).as_deref() {
            Some("ALL") => start += 1,
            Some("DISTINCT") => {
                start += 1;
                if self.word_at(body, start).as_deref() == Some("ON") {
                    start = self.close(body, start + 1)? + 1;
                }
            }
            _ => {}
        }
        let clauses = [
            "FROM", "INTO", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "WINDOW",
        ];
        let stop = (start..body.len())
            .find(|&k| top(k, &clauses))
            .unwrap_or(body.len());
        let refs: Vec<TableRef> = self
            .table_refs(body)
            .into_iter()
            .filter(|r| r.depth == 0)
            .collect();
        let mut out: Vec<String> = Vec::new();
        let list = &body[start..stop];
        let list_depths = &depths[start..stop];
        let mut items = Vec::new();
        let mut from = 0;
        for (k, t) in list.iter().enumerate() {
            if list_depths[k] == 0 && self.is(t, ',') {
                items.push(&list[from..k]);
                from = k + 1;
            }
        }
        items.push(&list[from..]);
        for it in items {
            let cols = match it {
                [t] if self.is(t, '*') => {
                    if refs.is_empty() {
                        return None;
                    }
                    let mut cols = Vec::new();
                    for r in &refs {
                        cols.extend(self.ref_columns(r, ctes, depth + 1)?.1);
                    }
                    cols
                }
                [q, dot, star] if self.is(dot, '.') && self.is(star, '*') => {
                    let q = self.name(q)?;
                    let r = refs.iter().find(|r| match &r.alias {
                        Some(a) => a.same(&q),
                        None => r.table.same(&q),
                    })?;
                    self.ref_columns(r, ctes, depth + 1)?.1
                }
                _ => self.item_name(it).into_iter().collect(),
            };
            for c in cols {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        Some(out)
    }

    /// The output name of a select-list item: a plain (qualified) column or an alias.
    fn item_name(&self, item: &[&Token]) -> Option<String> {
        let (last, rest) = item.split_last()?;
        let name = self.name(last).filter(|n| {
            n.quoted || !reserved(&n.text) && !n.text.starts_with(|c: char| c.is_ascii_digit())
        })?;
        let path = item.iter().enumerate().all(|(k, t)| {
            if k % 2 == 1 {
                self.is(t, '.')
            } else {
                self.name(t).is_some()
            }
        });
        let alias = match rest.last() {
            None => true,
            Some(p) if self.is(p, '.') => path,
            Some(p) if self.word(p).as_deref() == Some("AS") => true,
            // `expr alias` after a value, not after an operator: `a + b` names nothing.
            Some(p) => match p.kind {
                TokenKind::Word => !reserved(&self.text(p)),
                TokenKind::Quoted | TokenKind::Str => true,
                _ => self.is(p, ')') || self.is(p, ']'),
            },
        };
        alias.then(|| self.out_name(&name))
    }

    /// Tables of a loaded schema. An unknown schema is noted in `missing` for loading.
    fn schema_tables(
        &mut self,
        schema: &Name,
    ) -> Option<(&'a str, &'a BTreeMap<String, TableInfo>)> {
        let cache = self.cache;
        if let Some((s, t)) = cache.tables.iter().find(|(s, _)| schema.matches(s)) {
            return Some((s.as_str(), t));
        }
        let known = cache.schemas.iter().find(|s| schema.matches(s));
        if cache.schemas.is_empty() || known.is_some() {
            self.missing
                .get_or_insert_with(|| known.cloned().unwrap_or_else(|| schema.text.clone()));
        }
        None
    }

    /// Columns of `[schema.]table`: (table name, columns). Unqualified tables are looked up
    /// in the default schemas first, then in any loaded one.
    fn columns(&mut self, schema: Option<&Name>, table: &Name) -> Option<(String, Vec<String>)> {
        let cache = self.cache;
        let found = match schema {
            Some(s) => self
                .schema_tables(s)?
                .1
                .iter()
                .find(|(t, _)| table.matches(t)),
            None => {
                let defaults = cache.defaults.iter().filter_map(|d| cache.tables.get(d));
                defaults
                    .chain(cache.tables.values())
                    .find_map(|ts| ts.iter().find(|(t, _)| table.matches(t)))
            }
        };
        found.map(|(t, info)| (t.clone(), info.columns.clone()))
    }

    fn ident(&self, name: &str, force_quote: bool) -> String {
        let mut cs = name.chars();
        let ok = |c: char| {
            c.is_ascii_lowercase()
                || c == '_'
                || (self.req.kind == DbKind::Mysql && c.is_ascii_uppercase())
        };
        let plain = cs.next().is_some_and(ok)
            && cs.all(|c| ok(c) || c.is_ascii_digit() || c == '$')
            && !reserved(name);
        if plain && !force_quote {
            name.to_string()
        } else {
            quote_ident(self.req.kind, name)
        }
    }
}

fn item(
    label: &str,
    kind: ItemKind,
    detail: Option<&str>,
    insert: String,
    group: u8,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind,
        detail: detail.map(str::to_string),
        insert_text: insert,
        group,
    }
}

/// Suggestions for the statement under the cursor. Nothing inside strings and comments.
pub fn complete(req: &Request, cache: &SchemaCache) -> Completion {
    let cursor = req.cursor.min(req.text.chars().count());
    // An unclosed quoted identifier being typed would swallow the rest of the text: close
    // it at the cursor.
    let mut text = req.text.to_string();
    if let Some(t) = tokens(&text, req.kind)
        .iter()
        .find(|t| t.kind == TokenKind::Quoted && !t.closed && t.start < cursor)
    {
        let q = text.chars().nth(t.start).unwrap();
        let at = text
            .char_indices()
            .nth(cursor)
            .map_or(text.len(), |(b, _)| b);
        text.insert(at, q);
    }
    let mut s = Scan {
        chars: text.chars().collect(),
        req,
        cache,
        missing: None,
    };
    let toks = tokens(&text, req.kind);

    // The word (or quoted identifier) being typed starts at `start`.
    let mut start = cursor;
    let mut quoted = false;
    for t in &toks {
        let inside = t.start < cursor
            && (cursor < t.end
                || (cursor == t.end && (!t.closed || t.kind == TokenKind::LineComment)));
        match t.kind {
            TokenKind::Str | TokenKind::LineComment | TokenKind::BlockComment if inside => {
                return Completion {
                    start: cursor,
                    ..Completion::default()
                };
            }
            TokenKind::Word if t.start < cursor && cursor <= t.end => start = t.start,
            TokenKind::Quoted if inside => {
                start = t.start;
                quoted = true;
            }
            _ => {}
        }
    }
    let prefix: String = s.chars[start..cursor].iter().collect();

    // Only the statement around the cursor; a cursor right after `;` starts a new one.
    let from = toks
        .iter()
        .filter(|t| t.kind == TokenKind::Semicolon && t.end <= start)
        .map(|t| t.end)
        .next_back()
        .unwrap_or(0);
    let to = toks
        .iter()
        .find(|t| t.kind == TokenKind::Semicolon && t.start >= cursor)
        .map_or(usize::MAX, |t| t.start);
    let stmt: Vec<&Token> = toks
        .iter()
        .filter(|t| t.start >= from && t.end <= to)
        .filter(|t| !matches!(t.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .collect();
    let before: Vec<&Token> = stmt.iter().copied().filter(|t| t.end <= start).collect();
    let refs = s.table_refs(&stmt);
    let ctes = s.ctes(&stmt);

    let mut items = Vec::new();
    let column_items_in = |s: &Scan, (table, cols): (String, Vec<String>), group: u8| {
        cols.iter()
            .map(|c| item(c, ItemKind::Column, Some(&table), s.ident(c, quoted), group))
            .collect::<Vec<_>>()
    };
    let column_items = |s: &Scan, c| column_items_in(s, c, 0);

    // `q.` or `schema.table.` directly before the prefix.
    if let [.., q, dot] = before.as_slice()
        && s.is(dot, '.')
        && dot.end == start
        && q.end == dot.start
        && let Some(q) = s.name(q)
    {
        let outer = match before.as_slice() {
            [.., o, d, _, _] if s.is(d, '.') && d.end == before[before.len() - 2].start => {
                s.name(o)
            }
            _ => None,
        };
        // Alias or table of the statement first, then a schema, then any cached table.
        let cols = match &outer {
            Some(schema) => s.columns(Some(schema), &q),
            None => match refs.iter().find(|r| match &r.alias {
                Some(a) => a.matches(&q.text),
                None => q.matches(&r.table.text),
            }) {
                Some(r) => s.ref_columns(r, &ctes, 0),
                None => ctes
                    .iter()
                    .find(|c| c.name.same(&q))
                    .and_then(|c| s.cte_columns(c, &ctes, 0)),
            },
        };
        if let Some(c) = cols {
            items = column_items(&s, c);
        } else if outer.is_none() {
            if let Some((schema, tables)) = s.schema_tables(&q) {
                items = tables
                    .iter()
                    .map(|(t, info)| table_item(&s, t, info, schema, quoted, 0))
                    .collect();
            } else if let Some(c) = s.columns(None, &q) {
                items = column_items(&s, c);
            }
        }
        return Completion {
            start,
            items: rank(&prefix, items),
            missing_schema: s.missing,
        };
    }

    let context = context(&s, &before);
    let lower = keyword_lowercase(&s, &prefix, &before);
    let case = |k: &str| {
        if lower {
            k.to_lowercase()
        } else {
            k.to_uppercase()
        }
    };
    let (kw_group, col_group, fn_group, table_group) = match context {
        Context::Start => {
            let dialect = match req.kind {
                DbKind::Postgres => PG_STATEMENTS,
                DbKind::Mysql => MY_STATEMENTS,
            };
            items = STATEMENTS
                .iter()
                .chain(dialect)
                .map(|k| item(k, ItemKind::Keyword, None, case(k), 0))
                .collect();
            return Completion {
                start,
                items: rank(&prefix, items),
                missing_schema: None,
            };
        }
        Context::Table => {
            for schema in &cache.schemas {
                items.push(item(
                    schema,
                    ItemKind::Schema,
                    None,
                    s.ident(schema, quoted),
                    1,
                ));
            }
            (None, None, None, Some(0))
        }
        Context::Column => (Some(3), Some(0), Some(2), Some(1)),
        Context::General => (Some(0), Some(1), Some(2), Some(3)),
    };
    if let Some(g) = table_group {
        for c in &ctes {
            let name = s.out_name(&c.name);
            let insert = s.ident(&name, quoted);
            items.push(item(&name, ItemKind::Table, Some("WITH"), insert, g));
        }
        for d in &cache.defaults {
            for (t, info) in cache.tables.get(d).into_iter().flatten() {
                items.push(table_item(&s, t, info, d, quoted, g));
            }
        }
    }
    if let Some(g) = col_group {
        // No FROM yet (written left to right): columns of every cached table, ranked with
        // the tables, below the statement's own columns.
        if refs.is_empty() && context == Context::Column {
            for (t, info) in cache.tables.values().flatten() {
                items.extend(column_items_in(
                    &s,
                    (t.clone(), info.columns.clone()),
                    g + 1,
                ));
            }
        }
        // A CTE's tables are in scope only inside it, the main query's only outside them.
        let innermost = |at: usize| {
            ctes.iter()
                .filter(|c| (c.span.start..=c.span.end).contains(&at))
                .min_by_key(|c| c.span.len())
                .map(|c| c.span.clone())
        };
        let here = innermost(before.len());
        for r in refs.iter().filter(|r| innermost(r.pos) == here) {
            if let Some(c) = s.ref_columns(r, &ctes, 0) {
                items.extend(column_items_in(&s, c, g));
            }
        }
    }
    if let Some(g) = fn_group {
        let dialect = match req.kind {
            DbKind::Postgres => PG_FUNCTIONS,
            DbKind::Mysql => MY_FUNCTIONS,
        };
        for f in FUNCTIONS.iter().chain(dialect) {
            items.push(item(
                f,
                ItemKind::Function,
                None,
                format!("{}(", case(f)),
                g,
            ));
        }
    }
    if let Some(g) = kw_group {
        let dialect = match req.kind {
            DbKind::Postgres => PG_KEYWORDS,
            DbKind::Mysql => MY_KEYWORDS,
        };
        for k in KEYWORDS.iter().chain(dialect) {
            items.push(item(k, ItemKind::Keyword, None, case(k), g));
        }
    }
    Completion {
        start,
        items: rank(&prefix, items),
        missing_schema: s.missing,
    }
}

fn table_item(
    s: &Scan,
    name: &str,
    info: &TableInfo,
    schema: &str,
    quoted: bool,
    group: u8,
) -> CompletionItem {
    let kind = if info.view {
        ItemKind::View
    } else {
        ItemKind::Table
    };
    item(name, kind, Some(schema), s.ident(name, quoted), group)
}

/// What fits at the cursor, from the tokens of the statement before it.
fn context(s: &Scan, before: &[&Token]) -> Context {
    let Some(prev) = before.last() else {
        return Context::Start;
    };
    if matches!(
        s.word(prev).as_deref(),
        Some("FROM" | "JOIN" | "UPDATE" | "INTO" | "TABLE")
    ) {
        return Context::Table;
    }
    let mut paren = false;
    for t in before.iter().rev() {
        paren |= s.is(t, '(');
        match s.word(t).as_deref() {
            Some("FROM") if s.is(prev, ',') => return Context::Table,
            Some("INTO") if paren => return Context::Column,
            Some("FROM" | "JOIN" | "UPDATE" | "INTO") => return Context::General,
            Some(
                "SELECT" | "WHERE" | "ON" | "BY" | "SET" | "HAVING" | "RETURNING" | "USING" | "AND"
                | "OR",
            ) => return Context::Column,
            _ => {}
        }
    }
    Context::General
}

/// Keywords follow the typed prefix's case; with no prefix, the last keyword's.
fn keyword_lowercase(s: &Scan, prefix: &str, before: &[&Token]) -> bool {
    let sample = if prefix.chars().any(char::is_alphabetic) {
        prefix.to_string()
    } else {
        before
            .iter()
            .rev()
            .filter(|t| t.kind == TokenKind::Word)
            .map(|t| s.text(t))
            .find(|w| reserved(w))
            .unwrap_or_default()
    };
    !sample.is_empty() && sample == sample.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> SchemaCache {
        let table = |view: bool, cols: &[&str]| TableInfo {
            view,
            columns: cols.iter().map(|c| c.to_string()).collect(),
        };
        let mut tables = BTreeMap::new();
        tables.insert(
            "public".to_string(),
            BTreeMap::from([
                ("users".to_string(), table(false, &["id", "email", "Name"])),
                (
                    "orders".to_string(),
                    table(false, &["id", "user_id", "total"]),
                ),
                ("Order Items".to_string(), table(false, &["qty", "order"])),
                ("user_stats".to_string(), table(true, &["user_id", "n"])),
            ]),
        );
        tables.insert(
            "shop".to_string(),
            BTreeMap::from([("customers".to_string(), table(false, &["cid", "cname"]))]),
        );
        SchemaCache {
            schemas: vec!["public".into(), "shop".into(), "audit".into()],
            defaults: vec!["public".into()],
            tables,
        }
    }

    /// `|` marks the cursor.
    fn run(marked: &str, kind: DbKind, cache: &SchemaCache) -> Completion {
        let cursor = marked.chars().position(|c| c == '|').unwrap();
        let text = marked.replacen('|', "", 1);
        complete(
            &Request {
                text: &text,
                cursor,
                kind,
            },
            cache,
        )
    }

    fn pg(marked: &str) -> Completion {
        run(marked, DbKind::Postgres, &cache())
    }

    fn labels(c: &Completion) -> Vec<String> {
        c.items.iter().map(|i| i.label.clone()).collect()
    }

    fn first(c: &Completion) -> (&str, ItemKind, &str) {
        let i = &c.items[0];
        (&i.label, i.kind, &i.insert_text)
    }

    #[test]
    fn statement_start_keywords() {
        let c = pg("sel|");
        assert_eq!(c.start, 0);
        assert_eq!(first(&c), ("SELECT", ItemKind::Keyword, "select"));
        assert!(c.items.iter().all(|i| i.kind == ItemKind::Keyword));
        let c = pg("select 1;\nUP|");
        assert_eq!(first(&c), ("UPDATE", ItemKind::Keyword, "UPDATE"));
        assert!(labels(&pg("|")).contains(&"VACUUM".to_string()));
        assert!(labels(&run("|", DbKind::Mysql, &cache())).contains(&"USE".to_string()));
        // Keywords only before the cache has arrived.
        let c = run(
            "select * from users where i|",
            DbKind::Postgres,
            &SchemaCache::default(),
        );
        assert!(c.items.iter().all(|i| i.kind != ItemKind::Column));
        assert!(labels(&c).contains(&"IN".to_string()));
    }

    #[test]
    fn tables_after_from_join_update_into() {
        for sql in [
            "select * from |",
            "select * from users u join |",
            "update |",
            "insert into |",
            "table |",
            "select * from users, |",
        ] {
            let c = pg(sql);
            let l = labels(&c);
            assert_eq!(
                &l[..4],
                ["Order Items", "orders", "user_stats", "users"],
                "{sql}"
            );
            assert_eq!(&l[4..], ["audit", "public", "shop"], "{sql}");
        }
        let c = pg("select * from us|");
        assert_eq!(labels(&c), ["user_stats", "users"]);
        assert_eq!(c.items[0].kind, ItemKind::View);
        assert_eq!(c.items[1].detail.as_deref(), Some("public"));
        assert_eq!(c.start, 14);
    }

    #[test]
    fn schema_dot_lists_its_tables_or_asks_to_load() {
        let c = pg("select * from shop.|");
        assert_eq!(labels(&c), ["customers"]);
        assert_eq!(c.missing_schema, None);
        let c = pg("select * from audit.lo|");
        assert!(c.items.is_empty());
        assert_eq!(c.missing_schema.as_deref(), Some("audit"));
        let c = pg("select * from AUDIT.|");
        assert_eq!(c.missing_schema.as_deref(), Some("audit"));
        // Not a schema, table or alias: nothing to load.
        assert_eq!(pg("select nope.|").missing_schema, None);
    }

    #[test]
    fn columns_after_alias_or_table() {
        let c = pg("select u.| from users u");
        assert_eq!(labels(&c), ["email", "id", "Name"]);
        assert_eq!(c.items[0].detail.as_deref(), Some("users"));
        assert_eq!(
            labels(&pg(
                "select o.to| from users AS u JOIN orders AS o ON o.user_id = u.id"
            )),
            ["total"]
        );
        assert_eq!(labels(&pg("select users.e| from users")), ["email", "Name"]);
        assert_eq!(
            labels(&pg("select c.| from shop.customers c")),
            ["cid", "cname"]
        );
        assert_eq!(
            labels(&pg("select shop.customers.c| from x")),
            ["cid", "cname"]
        );
        assert_eq!(
            labels(&pg("select x.| from public.\"Order Items\" x")),
            ["order", "qty"]
        );
        assert_eq!(
            labels(&pg("select \"X\".q| from \"Order Items\" \"X\"")),
            ["qty"]
        );
        // A table without alias in the statement, or only known to the cache.
        assert_eq!(labels(&pg("select orders.t|")), ["total"]);
        // Alias of an unloaded schema: ask for it.
        let c = pg("select a.| from audit.log a");
        assert_eq!(c.missing_schema.as_deref(), Some("audit"));
        // Comma list.
        assert_eq!(
            labels(&pg("select b.| from users a, orders b")),
            ["id", "total", "user_id"]
        );
    }

    #[test]
    fn columns_first_in_clauses() {
        for sql in [
            "select | from users",
            "select id from users where |",
            "select * from users u join orders o on |",
            "select * from users group by |",
            "select * from users order by |",
            "update users set |",
            "select * from users where id = 1 and |",
        ] {
            let c = pg(sql);
            assert_eq!(c.items[0].kind, ItemKind::Column, "{sql}");
            let kinds: Vec<ItemKind> = c.items.iter().map(|i| i.kind).collect();
            let pos = |k| kinds.iter().position(|&x| x == k).unwrap();
            assert!(pos(ItemKind::Column) < pos(ItemKind::Table), "{sql}");
            assert!(pos(ItemKind::Table) < pos(ItemKind::Function), "{sql}");
            assert!(pos(ItemKind::Function) < pos(ItemKind::Keyword), "{sql}");
        }
        let c = pg("select e| from users");
        assert_eq!(first(&c), ("email", ItemKind::Column, "email"));
        // No FROM yet: the columns of every cached table, with their table.
        let c = pg("select to|");
        assert_eq!(first(&c), ("total", ItemKind::Column, "total"));
        assert_eq!(c.items[0].detail.as_deref(), Some("orders"));
        assert!(labels(&pg("select id, cn|")).contains(&"cname".to_string()));
        assert_eq!(pg("select id, |").items[0].group, 1);
        // Only in column context, and not when the statement names its tables.
        let c = pg("create table x (to|");
        assert!(c.items.iter().all(|i| i.kind != ItemKind::Column));
        assert!(!labels(&pg("select to| from users")).contains(&"total".to_string()));
        // After a table: keywords first.
        assert_eq!(pg("select * from users wher|").items[0].label, "WHERE");
        assert_eq!(pg("insert into users (|").items[0].kind, ItemKind::Column);
    }

    #[test]
    fn only_current_statement_counts() {
        let c = pg("select * from orders;\nselect i| from users;\nselect * from orders o");
        let cols: Vec<_> = c
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Column)
            .map(|i| (i.label.as_str(), i.detail.as_deref().unwrap()))
            .collect();
        assert_eq!(cols[0], ("id", "users"));
        assert!(cols.iter().all(|(_, t)| *t == "users"), "{cols:?}");
        assert!(pg("select * from users u; select u.|").items.is_empty());
    }

    #[test]
    fn cursor_mid_word_and_string_comment() {
        let c = pg("select * from us|ers");
        assert_eq!(c.start, 14);
        assert_eq!(labels(&c), ["user_stats", "users"]);
        for sql in [
            "select 'fr|",
            "select 'a|b' from t",
            "select 1 -- fr|",
            "select /* fr| */ 1",
            "select $$ fr|",
        ] {
            assert!(pg(sql).items.is_empty(), "{sql}");
        }
        assert!(!pg("select 'a' |").items.is_empty());
        assert!(!pg("-- c\nsel|").items.is_empty());
    }

    #[test]
    fn keyword_case_follows_typing() {
        assert_eq!(
            pg("select * from users wher|").items[0].insert_text,
            "where"
        );
        assert_eq!(
            pg("select * from users WHER|").items[0].insert_text,
            "WHERE"
        );
        assert_eq!(
            pg("select * from users Wher|").items[0].insert_text,
            "WHERE"
        );
        // No prefix: like the last keyword.
        let c = pg("select * from users |");
        assert_eq!(c.items[0].insert_text, c.items[0].label.to_lowercase());
        let c = pg("SELECT * FROM users |");
        assert_eq!(c.items[0].insert_text, c.items[0].label);
        let c = pg("select cou|");
        let f = c
            .items
            .iter()
            .find(|i| i.kind == ItemKind::Function)
            .unwrap();
        assert_eq!(f.insert_text, "count(");
    }

    #[test]
    fn quoting_on_insert() {
        let c = pg("select * from Ord|");
        let order_items = c.items.iter().find(|i| i.label == "Order Items").unwrap();
        assert_eq!(order_items.insert_text, "\"Order Items\"");
        let c = pg("select u.Na| from users u");
        assert_eq!(c.items[0].insert_text, "\"Name\"");
        let c = run("select u.Na| from users u", DbKind::Mysql, &cache());
        assert_eq!(c.items[0].insert_text, "Name");
        let c = pg("select x.or| from \"Order Items\" x");
        assert_eq!(c.items[0].insert_text, "\"order\"");
        // A started quote replaces from the quote and stays quoted.
        let c = pg("select u.\"em| from users u");
        assert_eq!(c.start, 9);
        assert_eq!(c.items[0].insert_text, "\"email\"");
        let c = run("select * from `Or|", DbKind::Mysql, &cache());
        assert_eq!(c.items[0].insert_text, "`Order Items`");
    }

    #[test]
    fn cte_and_subquery_columns() {
        let l = |sql| labels(&pg(sql));
        assert_eq!(
            l("with t as (select id, name from users) select t.| from t"),
            ["id", "name"]
        );
        assert_eq!(
            l("select s.| from (select id, total as sum from orders) s"),
            ["id", "sum"]
        );
        assert_eq!(
            l("select s.| from (select id, total from orders) as s(a, b)"),
            ["a", "b"]
        );
        // An explicit column list wins.
        assert_eq!(
            l("with t(a, b) as (select id, email from users) select t.| from t"),
            ["a", "b"]
        );
        // `*` and `x.*` from cached tables.
        assert_eq!(
            l("with t as (select * from users) select x.| from t x"),
            ["email", "id", "Name"]
        );
        assert_eq!(
            l(
                "with t as (select o.*, u.email from orders o join users u on u.id = o.user_id) \
               select t.| from t"
            ),
            ["email", "id", "total", "user_id"]
        );
        // Expressions without an alias are skipped; aliases with or without AS count.
        assert_eq!(
            l(
                "with t as (select user_id, count(*), max(total) m, sum(total) as \"S\", \
               total + 1, total::text from orders group by user_id) select t.| from t"
            ),
            ["m", "S", "user_id"]
        );
        // Several and nested CTEs; a later one reads an earlier one.
        assert_eq!(
            l(
                "with a as (select id from users), b as (select a.id as aid, 1 as one from a) \
               select b.| from b"
            ),
            ["aid", "one"]
        );
        assert_eq!(
            l("with o as (with i as (select id from users) select * from i) select o.| from o"),
            ["id"]
        );
        assert_eq!(
            l("with recursive r(n) as (select 1 union all select n + 1 from r) select r.| from r"),
            ["n"]
        );
        // UNION: the first select names the columns.
        assert_eq!(
            l(
                "with t as (select id from users union select user_id from orders) select t.| from t"
            ),
            ["id"]
        );
        // Without FROM yet, a CTE is still found by name.
        assert_eq!(l("with t as (select id as k from users) select t.|"), ["k"]);
        // Unknown: offer nothing rather than something wrong.
        assert!(l("select s.| from (select * from nope) s").is_empty());
        assert!(l("with t as (select * from users, nope) select t.| from t").is_empty());
        assert!(l("with recursive r as (select * from r) select r.| from r").is_empty());
        // Column context lists them with the statement's other columns.
        let c = pg("with t as (select id as tid from users) select | from t");
        assert_eq!(first(&c), ("tid", ItemKind::Column, "tid"));
        assert_eq!(c.items[0].detail.as_deref(), Some("t"));
        assert!(!labels(&c).contains(&"email".to_string()));
        // Inside the CTE its own tables count.
        let c = pg("with t as (select e| from users) select * from t");
        assert_eq!(first(&c), ("email", ItemKind::Column, "email"));
        // A CTE name is a table after FROM / JOIN.
        let c = pg("with recent as (select 1 as x) select * from users join re|");
        assert_eq!(first(&c), ("recent", ItemKind::Table, "recent"));
        assert!(l("WITH Big AS (select 1 as x) select * from |").contains(&"big".to_string()));
        // MySQL keeps the case of bare names.
        assert_eq!(
            labels(&run(
                "with T as (select Name, id AS Id from users) select t.| from T",
                DbKind::Mysql,
                &cache()
            )),
            ["Id", "Name"]
        );
    }
}
