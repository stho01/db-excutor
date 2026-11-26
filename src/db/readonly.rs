//! Client-side check for read-only connections. The server session is also set read-only;
//! this check stops the user from switching that off with a `SET`.

use anyhow::{Result, bail};

const ALLOWED: &[&str] = &[
    "SELECT", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "WITH", "VALUES", "TABLE",
];

/// Words that may sit between `EXPLAIN` and the explained statement.
const EXPLAIN_OPTIONS: &[&str] = &[
    "ANALYZE",
    "ANALYSE",
    "VERBOSE",
    "COSTS",
    "SETTINGS",
    "GENERIC_PLAN",
    "BUFFERS",
    "SERIALIZE",
    "WAL",
    "TIMING",
    "SUMMARY",
    "MEMORY",
    "FORMAT",
    "TRUE",
    "FALSE",
    "ON",
    "OFF",
    "NONE",
    "TEXT",
    "BINARY",
    "JSON",
    "XML",
    "YAML",
    "TREE",
    "TRADITIONAL",
    "0",
    "1",
];

/// Names that switch the server-side read-only layer off from inside a `SELECT`
/// (Postgres `set_config('default_transaction_read_only', 'off', false)`).
const FORBIDDEN: &[&str] = &["SET_CONFIG", "TRANSACTION_READ_ONLY"];

/// Rejects input unless every statement starts with an allowed keyword.
/// `EXPLAIN ANALYZE` runs its statement, so that statement must be allowed too.
pub fn check(sql: &str) -> Result<()> {
    let (stmts, idents, _) = statements(sql);
    let words = stmts.iter().flatten().flatten().chain(&idents);
    if let Some(w) = words
        .into_iter()
        .find(|w| FORBIDDEN.iter().any(|f| w.contains(f)))
    {
        bail!("read-only connection: {w} is not allowed");
    }
    for stmt in stmts {
        let Some(first) = stmt.first() else { continue };
        let ok = match first.as_deref() {
            Some("EXPLAIN" | "DESCRIBE" | "DESC") => explain_ok(&stmt[1..]),
            Some(w) => ALLOWED.contains(&w),
            None => false,
        };
        if !ok {
            let word = first.as_deref().unwrap_or("?");
            bail!("read-only connection: {word} statements are not allowed");
        }
    }
    Ok(())
}

fn explain_ok(rest: &[Option<String>]) -> bool {
    let analyze = rest
        .iter()
        .any(|t| matches!(t.as_deref(), Some("ANALYZE" | "ANALYSE")));
    if !analyze {
        return true;
    }
    // Punctuation and option words are skipped; the first other word is the statement.
    rest.iter()
        .flatten()
        .find(|w| !EXPLAIN_OPTIONS.contains(&w.as_str()))
        .is_some_and(|w| ALLOWED.contains(&w.as_str()))
}

/// Why `sql` should be confirmed before it runs on a writable connection, if it should: a
/// statement whose first word is DROP, TRUNCATE or ALTER, or a DELETE or UPDATE (also under
/// a leading WITH) with no WHERE anywhere in it. Comments, strings and quoted names are
/// ignored. Any one such statement in `sql` is enough.
pub fn destructive(sql: &str) -> Option<&'static str> {
    statements(sql).0.iter().find_map(|stmt| {
        let words: Vec<&str> = stmt.iter().flatten().map(String::as_str).collect();
        let verb = match *words.first()? {
            "DROP" => return Some("DROP statement"),
            "TRUNCATE" => return Some("TRUNCATE statement"),
            "ALTER" => return Some("ALTER statement"),
            // shortcut: a `FOR UPDATE` inside a WITH also counts, refine if that gets noisy.
            "WITH" => *words.iter().find(|w| matches!(**w, "DELETE" | "UPDATE"))?,
            w => w,
        };
        if words.contains(&"WHERE") {
            return None;
        }
        match verb {
            "DELETE" => Some("DELETE without WHERE"),
            "UPDATE" => Some("UPDATE without WHERE"),
            _ => None,
        }
    })
}

type Statements = (Vec<Vec<Option<String>>>, Vec<String>, Vec<usize>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Bare word: letters, digits, `_`, `$`.
    Word,
    /// `"..."` or `` `...` `` identifier.
    Quoted,
    /// `'...'` or Postgres `$tag$...$tag$`.
    Str,
    LineComment,
    BlockComment,
    Semicolon,
    /// Any other single char.
    Other,
}

/// A token as char indices `start..end` into the input. `closed` is false for a string,
/// quoted identifier or block comment that runs to the end of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
    pub closed: bool,
}

/// Splits SQL into tokens; whitespace is dropped. Backslash is never an escape and block
/// comments do not nest. Shared by the read-only check and completion.
pub fn tokens(sql: &str) -> Vec<Token> {
    let b: Vec<char> = sql.chars().collect();
    let n = b.len();
    let at = |i: usize, c: char| b.get(i) == Some(&c);
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = b[i];
        let start = i;
        let mut closed = true;
        let kind = if c.is_whitespace() {
            i += 1;
            continue;
        } else if c == '-' && at(i + 1, '-') {
            while i < n && b[i] != '\n' {
                i += 1;
            }
            TokenKind::LineComment
        } else if c == '/' && at(i + 1, '*') {
            i += 2;
            while i < n && !(b[i] == '*' && at(i + 1, '/')) {
                i += 1;
            }
            closed = i < n;
            i += 2;
            TokenKind::BlockComment
        } else if c == ';' {
            i += 1;
            TokenKind::Semicolon
        } else if c == '\'' || c == '"' || c == '`' {
            i += 1;
            while i < n && b[i] != c {
                i += 1;
            }
            closed = i < n;
            i += 1;
            if c == '\'' {
                TokenKind::Str
            } else {
                TokenKind::Quoted
            }
        } else if c.is_alphanumeric() || c == '_' {
            while i < n && (b[i].is_alphanumeric() || b[i] == '_' || b[i] == '$') {
                i += 1;
            }
            TokenKind::Word
        } else if let Some(tag) = dollar_tag(&b[i..]) {
            // Postgres $tag$ ... $tag$ string.
            i += tag.len();
            while i < n && !b[i..].starts_with(&tag) {
                i += 1;
            }
            closed = i < n;
            i += tag.len();
            TokenKind::Str
        } else {
            i += 1;
            TokenKind::Other
        };
        out.push(Token {
            kind,
            start,
            end: i.min(n),
            closed,
        });
    }
    out
}

/// Splits on top-level `;` and returns each statement as tokens: `Some(WORD)` for a bare
/// word (uppercased), `None` for anything else. Comments are dropped.
/// When the dialects disagree the tokenizer sees more statements, never fewer, so this
/// errs on rejecting.
/// Also returns the uppercased content of quoted identifiers; a Postgres `U&"..."`
/// identifier (escapes could spell any name) comes back as `SET_CONFIG` so it is rejected.
/// Last: the char index of each top-level `;`.
fn statements(sql: &str) -> Statements {
    let b: Vec<char> = sql.chars().collect();
    let mut out = vec![Vec::new()];
    let mut idents = Vec::new();
    let mut splits = Vec::new();
    for t in tokens(sql) {
        let text = || b[t.start..t.end].iter().collect::<String>();
        let tok = match t.kind {
            TokenKind::LineComment | TokenKind::BlockComment => continue,
            TokenKind::Semicolon => {
                splits.push(t.start);
                out.push(Vec::new());
                continue;
            }
            TokenKind::Word => Some(text().to_uppercase()),
            TokenKind::Quoted => {
                let unicode = b[t.start] == '"' && t.start >= 1 && b[t.start - 1] == '&';
                let inner = &b[t.start + 1..if t.closed { t.end - 1 } else { t.end }];
                idents.push(if unicode {
                    "SET_CONFIG".to_string()
                } else {
                    inner.iter().collect::<String>().to_uppercase()
                });
                None
            }
            TokenKind::Str | TokenKind::Other => None,
        };
        out.last_mut().unwrap().push(tok);
    }
    (out, idents, splits)
}

/// The statement to run for a cursor at char index `cursor`: the one containing it, where a
/// cursor right after a `;` still belongs to the statement that `;` ends. When that part has
/// no tokens (blank or only comments), the nearest earlier statement with tokens is used.
/// Trimmed, without its `;`. Same tokenizer as the read-only check.
pub fn statement_at(sql: &str, cursor: usize) -> Option<String> {
    let (stmts, _, splits) = statements(sql);
    let i = splits
        .iter()
        .position(|&s| cursor <= s + 1)
        .unwrap_or(splits.len());
    let i = (0..=i).rev().find(|&i| !stmts[i].is_empty())?;
    let start = if i == 0 { 0 } else { splits[i - 1] + 1 };
    let end = splits.get(i).copied().unwrap_or(usize::MAX);
    let s: String = sql.chars().skip(start).take(end - start).collect();
    Some(s.trim().to_string())
}

/// `$$` or `$name$` at the start of `s`.
fn dollar_tag(s: &[char]) -> Option<Vec<char>> {
    if s.first() != Some(&'$') {
        return None;
    }
    let end = s[1..].iter().position(|&c| c == '$')? + 1;
    let name = &s[1..end];
    let valid = name.iter().all(|c| c.is_alphanumeric() || *c == '_')
        && !name.first().is_some_and(|c| c.is_ascii_digit());
    valid.then(|| s[..=end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::{check, destructive, statement_at};

    #[test]
    fn destructive_statements() {
        let d = |sql: &str| destructive(sql);
        assert_eq!(d("drop database x"), Some("DROP statement"));
        assert_eq!(d("TRUNCATE shop.notes"), Some("TRUNCATE statement"));
        assert_eq!(d("alter table t add c int"), Some("ALTER statement"));
        assert_eq!(d("delete from t"), Some("DELETE without WHERE"));
        assert_eq!(d("Update t set a = 1"), Some("UPDATE without WHERE"));
        assert_eq!(d("delete from t where id = 1"), None);
        assert_eq!(d("UPDATE t SET a = 1 WHERE b"), None);
        // WHERE only in a string or comment does not count.
        assert_eq!(
            d("delete from t -- where id = 1"),
            Some("DELETE without WHERE")
        );
        assert_eq!(
            d("update t set a = 'where' /* where */"),
            Some("UPDATE without WHERE")
        );
        assert_eq!(d("delete from \"where\""), Some("DELETE without WHERE"));
        // Leading comments are skipped; keywords in comments or strings are not statements.
        assert_eq!(d("-- note\n/* x */ drop table t"), Some("DROP statement"));
        assert_eq!(d("-- drop table t\nselect 1"), None);
        assert_eq!(d("select 'drop table t'"), None);
        // WITH ... DELETE/UPDATE.
        assert_eq!(
            d("with x as (select 1) delete from t"),
            Some("DELETE without WHERE")
        );
        assert_eq!(d("with x as (select 1) update t set a = 1 where b"), None);
        assert_eq!(d("with x as (select 1) select * from x"), None);
        // Several statements: any one is enough.
        assert_eq!(d("select 1; delete from t;"), Some("DELETE without WHERE"));
        assert_eq!(d("delete from t where a; select 1"), None);
        // Safe statements.
        for sql in [
            "select * from t",
            "insert into t values (1)",
            "insert into t values (1) on conflict (id) do update set a = 1",
            "create table t (id int)",
            "select updated_at, dropped from t",
            "",
        ] {
            assert_eq!(d(sql), None, "{sql}");
        }
    }

    fn ok(sql: &str) {
        assert!(check(sql).is_ok(), "should allow: {sql}");
    }
    fn no(sql: &str) {
        assert!(check(sql).is_err(), "should reject: {sql}");
    }

    #[test]
    fn allow_list_and_case() {
        ok("select 1");
        ok("  SeLeCt * from t");
        ok("show tables");
        ok("describe t");
        ok("desc t");
        ok("values (1)");
        ok("table t");
        ok("explain select 1");
        ok("");
        ok("  ;  ; ");
        no("insert into t values (1)");
        no("UPDATE t SET a = 1");
        no("delete from t");
        no("set session transaction read write");
        no("SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE");
        no("begin");
        no("drop table t");
        no("selectx 1");
        no("(select 1)");
    }

    #[test]
    fn comments() {
        ok("-- hi\nselect 1");
        ok("/* x */ select 1");
        ok("/* multi\nline */\n -- c\n SELECT 1 -- trailing");
        no("-- select\ndelete from t");
        no("/* select */ delete from t");
        no("select 1 /* ; */; delete from t");
        // Postgres nests block comments; the check must still see the DELETE.
        no("/* /* */ select 1; */ delete from t");
    }

    #[test]
    fn cte() {
        ok("with x as (select 1) select * from x");
        ok("WITH RECURSIVE r(n) AS (VALUES (1)) SELECT * FROM r");
    }

    #[test]
    fn multi_statement() {
        ok("select 1; select 2;");
        no("select 1; delete from t");
        no("select 1;delete from t;");
        no("select ';'; update t set a = 1");
        ok("select 'a;b', \"c;d\", `e;f`; select 2");
        ok("select $$ ; delete $$; select $tag$;$tag$");
        no("select $$x$$; delete from t");
    }

    #[test]
    fn server_read_only_switches() {
        no("SELECT set_config('default_transaction_read_only','off',false)");
        no("select PG_CATALOG.Set_Config('transaction_read_only', 'off', true)");
        no("select \"set_config\"('x', 'y', false)");
        no(r#"select U&"set\005Fconfig"('x', 'y', false)"#);
        no("select @@session.transaction_read_only");
        no("show transaction_read_only");
        ok("select 'set_config' -- set_config\n /* transaction_read_only */");
        ok("select \"name\" from t");
    }

    #[test]
    fn explain_analyze() {
        ok("explain analyze select 1");
        ok("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT 1");
        ok("explain analyze with x as (select 1) select * from x");
        ok("EXPLAIN ANALYZE FORMAT=TREE SELECT 1");
        ok("explain delete from t");
        no("explain analyze delete from t");
        no("EXPLAIN (ANALYZE true) UPDATE t SET a = 1");
        no("explain analyse insert into t values (1)");
        no("EXPLAIN ANALYZE FORMAT=TREE DELETE FROM t");
        no("explain verbose analyze delete from t");
    }

    /// `|` marks the cursor.
    fn at(marked: &str) -> Option<String> {
        let cursor = marked.chars().position(|c| c == '|').unwrap();
        statement_at(&marked.replacen('|', "", 1), cursor)
    }

    #[test]
    fn statement_under_cursor() {
        assert_eq!(at("sel|ect 1").as_deref(), Some("select 1"));
        assert_eq!(at("|select 1; select 2").as_deref(), Some("select 1"));
        assert_eq!(at("select 1|; select 2").as_deref(), Some("select 1"));
        // Right after the `;` still runs the statement it ends.
        assert_eq!(at("select 1;| select 2").as_deref(), Some("select 1"));
        assert_eq!(at("select 1; |select 2").as_deref(), Some("select 2"));
        assert_eq!(at("select 1;\nselect 2;\n|").as_deref(), Some("select 2"));
        assert_eq!(
            at("select 1;\nselect 2; -- done|").as_deref(),
            Some("select 2")
        );
        assert_eq!(at("select 1;\n\n|\nselect 2").as_deref(), Some("select 2"));
        assert_eq!(
            at("select 'a;b', \"c;d\" |from t; select 2").as_deref(),
            Some("select 'a;b', \"c;d\" from t")
        );
        assert_eq!(
            at("select 1; select /* ; */ 2 -- ;\n|, 3").as_deref(),
            Some("select /* ; */ 2 -- ;\n, 3")
        );
        assert_eq!(
            at("select 0; select $x$ ; $x$ |as d; select 3").as_deref(),
            Some("select $x$ ; $x$ as d")
        );
        assert_eq!(at("sélect 'ü'; sel|ect 2").as_deref(), Some("select 2"));
        assert_eq!(at("|"), None);
        assert_eq!(at("  ; -- x\n|"), None);
    }
}
