//! Client-side check for read-only connections. The server session is also set read-only;
//! this check stops the user from switching that off with a `SET`.

use anyhow::{Result, bail};

use crate::config::DbKind;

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
/// The input is read once per way a session of `kind` might lex it (backslash escapes on
/// or off, see [`Reading::all`]) and is rejected if any one reading rejects it.
pub fn check(sql: &str, kind: DbKind) -> Result<()> {
    Reading::all(kind)
        .into_iter()
        .try_for_each(|r| check_reading(sql, r))
}

fn check_reading(sql: &str, reading: Reading) -> Result<()> {
    let (stmts, idents, _) = statements(sql, reading);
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
pub fn destructive(sql: &str, kind: DbKind) -> Option<&'static str> {
    let stmts = statements(sql, Reading::of(kind)).0;
    stmts.iter().find_map(|stmt| {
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

/// Words that make a statement write (or call code that may), or act on more than its rows.
const WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "INTO", "CALL", "COPY", "LOCK", "DO",
];

/// True when `sql` is a single `SELECT`, `WITH`, `VALUES` or `TABLE` statement without a
/// write anywhere in it, in every reading of [`check`]: stopping it once enough rows are in
/// loses nothing. Functions it calls are not looked into.
pub fn stoppable(sql: &str, kind: DbKind) -> bool {
    Reading::all(kind).into_iter().all(|r| {
        let mut stmts = statements(sql, r).0.into_iter().filter(|s| !s.is_empty());
        let (Some(s), None) = (stmts.next(), stmts.next()) else {
            return false;
        };
        let mut words = s.iter().flatten();
        matches!(
            s[0].as_deref(),
            Some("SELECT" | "WITH" | "VALUES" | "TABLE")
        ) && !words.any(|w| WRITES.contains(&w.as_str()))
    })
}

type Statements = (Vec<Vec<Option<String>>>, Vec<String>, Vec<usize>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Bare word: letters, digits, `_`, `$`.
    Word,
    /// `"..."` or `` `...` `` identifier.
    Quoted,
    /// `'...'` or Postgres `$tag$...$tag$` (the `E` of `E'...'` is a word of its own).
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

/// How backslash is read inside quotes. Ordered: each level escapes in more places.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Backslash {
    /// Never (MySQL NO_BACKSLASH_ESCAPES; also how this file read everything before).
    Never,
    /// Only in Postgres `E'...'` (Postgres default).
    EStrings,
    /// In every `'...'` (Postgres with standard_conforming_strings off, MySQL ANSI_QUOTES).
    Strings,
    /// Also in `"..."`, which MySQL reads as a string (MySQL default).
    All,
}

/// One way to lex SQL. `mysql`: `#` starts a comment, `--` does only before whitespace,
/// the inside of `/*! ... */` is code and there are no `$tag$` strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reading {
    mysql: bool,
    backslash: Backslash,
}

impl Reading {
    /// The server's default lexing, for splitting, highlighting and completion.
    fn of(kind: DbKind) -> Self {
        match kind {
            DbKind::Postgres => Reading {
                mysql: false,
                backslash: Backslash::EStrings,
            },
            DbKind::Mysql => Reading {
                mysql: true,
                backslash: Backslash::All,
            },
        }
    }

    /// For the read-only check: every lexing a session of `kind` can be switched to by a
    /// `SET` (sql_mode, standard_conforming_strings), plus the dialect-blind one the check
    /// used before.
    fn all(kind: DbKind) -> Vec<Self> {
        let r = |mysql, backslash| Reading { mysql, backslash };
        let mut out = vec![r(false, Backslash::Never)];
        match kind {
            DbKind::Postgres => {
                out.extend([r(false, Backslash::EStrings), r(false, Backslash::Strings)])
            }
            DbKind::Mysql => out.extend([
                r(true, Backslash::Never),
                r(true, Backslash::Strings),
                r(true, Backslash::All),
            ]),
        }
        out
    }
}

/// Splits SQL into tokens as a server of `kind` reads it by default; whitespace is dropped.
/// Postgres: backslash escapes only in `E'...'`. MySQL: backslash escapes in `'...'` and
/// `"..."`, `#` comments, `--` only before whitespace. A doubled quote stays inside its
/// string or name. Block comments do not nest. Shared by the read-only check, statement
/// splitting, completion, highlighting and cell editing.
pub fn tokens(sql: &str, kind: DbKind) -> Vec<Token> {
    lex(sql, Reading::of(kind))
}

fn lex(sql: &str, r: Reading) -> Vec<Token> {
    let b: Vec<char> = sql.chars().collect();
    let n = b.len();
    let at = |i: usize, c: char| b.get(i) == Some(&c);
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = b[i];
        let start = i;
        let mut closed = true;
        let kind = if c.is_whitespace() {
            i += 1;
            continue;
        } else if (c == '-'
            && at(i + 1, '-')
            && (!r.mysql
                || b.get(i + 2)
                    .is_none_or(|c| c.is_whitespace() || c.is_control())))
            || (c == '#' && r.mysql)
        {
            while i < n && b[i] != '\n' {
                i += 1;
            }
            TokenKind::LineComment
        } else if r.mysql
            && c == '/'
            && at(i + 1, '*')
            && (at(i + 2, '!') || at(i + 2, 'M') && at(i + 3, '!'))
        {
            // MySQL runs what is inside `/*! ... */`: only the opener is skipped, the `*/`
            // reads as two symbols.
            i += if at(i + 2, '!') { 3 } else { 4 };
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
            TokenKind::Other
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
            let e_string = i >= 1 && matches!(b[i - 1], 'e' | 'E') && (i < 2 || !word(b[i - 2]));
            let escapes = match c {
                '\'' => {
                    r.backslash >= Backslash::Strings
                        || (r.backslash == Backslash::EStrings && !r.mysql && e_string)
                }
                '"' => r.mysql && r.backslash == Backslash::All,
                _ => false,
            };
            i += 1;
            while i < n {
                if escapes && b[i] == '\\' {
                    i += 2;
                } else if b[i] != c {
                    i += 1;
                } else if at(i + 1, c) {
                    i += 2; // doubled quote
                } else {
                    break;
                }
            }
            closed = i < n;
            i += 1;
            if c == '\'' {
                TokenKind::Str
            } else {
                TokenKind::Quoted
            }
        } else if c.is_alphanumeric() || c == '_' {
            while i < n && word(b[i]) {
                i += 1;
            }
            TokenKind::Word
        } else if let Some(tag) = dollar_tag(&b[i..]).filter(|_| !r.mysql) {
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
/// Also returns the uppercased content of quoted identifiers (MySQL `"..."` strings too);
/// a Postgres `U&"..."`
/// identifier (escapes could spell any name) comes back as `SET_CONFIG` so it is rejected.
/// Last: the char index of each top-level `;`.
fn statements(sql: &str, reading: Reading) -> Statements {
    let b: Vec<char> = sql.chars().collect();
    let mut out = vec![Vec::new()];
    let mut idents = Vec::new();
    let mut splits = Vec::new();
    for t in lex(sql, reading) {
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
                let q = b[t.start];
                let unicode = q == '"' && t.start >= 1 && b[t.start - 1] == '&';
                let inner: String = b[t.start + 1..if t.closed { t.end - 1 } else { t.end }]
                    .iter()
                    .collect();
                idents.push(if unicode {
                    "SET_CONFIG".to_string()
                } else {
                    inner
                        .replace(&format!("{q}{q}"), &q.to_string())
                        .to_uppercase()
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
/// Trimmed, without its `;`. Read as a server of `kind` reads it by default.
pub fn statement_at(sql: &str, cursor: usize, kind: DbKind) -> Option<String> {
    let (stmts, _, splits) = statements(sql, Reading::of(kind));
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
    use crate::config::DbKind::{self, Mysql, Postgres};

    #[test]
    fn destructive_statements() {
        let d = |sql: &str| destructive(sql, Postgres);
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

    /// Allowed on Postgres.
    fn ok(sql: &str) {
        assert!(check(sql, Postgres).is_ok(), "should allow: {sql}");
    }
    /// Rejected on both.
    fn no(sql: &str) {
        for kind in [Postgres, Mysql] {
            assert!(check(sql, kind).is_err(), "{kind:?} should reject: {sql}");
        }
    }
    fn ok_on(kind: DbKind, sql: &str) {
        assert!(check(sql, kind).is_ok(), "{kind:?} should allow: {sql}");
    }
    fn no_on(kind: DbKind, sql: &str) {
        assert!(check(sql, kind).is_err(), "{kind:?} should reject: {sql}");
    }

    #[test]
    fn backslash_cannot_smuggle_a_write() {
        // Whether `\'` ends the string depends on the session (MySQL NO_BACKSLASH_ESCAPES,
        // Postgres standard_conforming_strings, E'...'): every reading must pass.
        for sql in [
            // Literal backslash: the string ends after `\`, the DELETE runs.
            r"select 'a\'; delete from t; --'",
            // Escaping backslash: `\\` is one backslash, the string ends, the DELETE runs.
            r"select 'a\\'; delete from t",
            // Escaping backslash: `\'` then `'` ends the string; literal reads `''` inside.
            r"select 'a\'' ; delete from t; -- '",
            r"select 'a\'', 'b' ; delete from t; -- '",
            // Postgres E'...': `''` and `\'` are both quotes inside it.
            r"select E'a''\' ' ; delete from t; --'",
            r"select e'\\' ; delete from t",
        ] {
            no(sql);
        }
        no_on(Postgres, r"select E'\'', '\'; delete from t; --'");
        // MySQL `"..."` is a string with the same escapes.
        no_on(Mysql, r#"select "a\"" ; delete from t; -- ""#);
        no_on(Mysql, r#"select "a\"; delete from t; --""#);
        // MySQL comments and quoting that Postgres does not have.
        no_on(Mysql, "select 1 # '\n; delete from t; -- '");
        no_on(Mysql, "select 1 --1; delete from t");
        no_on(Mysql, "/*! delete from t */");
        no_on(Mysql, "select 1 /*!50000 ; delete from t */");
        no_on(Mysql, "select 1 $$; delete from t; $$");
        // Harmless backslashes still pass.
        for kind in [Postgres, Mysql] {
            ok_on(kind, r"select 'a\'");
            ok_on(kind, r"select 'a\'b'");
            ok_on(kind, r"select 'C:\temp\', 'x'");
            ok_on(kind, "select 'it''s; fine'");
        }
        ok_on(Postgres, r"select E'a\'b'");
        // The price: a `;` after an escaped quote reads as a split in some reading.
        no_on(Postgres, r"select E'a\'b; c'");
        no_on(Mysql, r"select 'a\'b; c'");
        ok_on(Mysql, "select 1 # comment\n, 2");
        ok_on(Mysql, "select `a``b;c` from t");
    }

    #[test]
    fn stoppable_statements() {
        use super::stoppable;
        for kind in [Postgres, Mysql] {
            for sql in [
                "select * from t",
                "  -- c\n SELECT 1;",
                "with x as (select 1) select * from x",
                "values (1), (2)",
                "table t",
                "select 'insert', \"update\" from t",
            ] {
                assert!(stoppable(sql, kind), "{kind:?}: {sql}");
            }
            for sql in [
                "update t set a = 1 returning *",
                "insert into t select * from u returning id",
                "delete from t returning *",
                "with d as (delete from t returning *) select * from d",
                "select * into t2 from t",
                "select * from t for update",
                "select 1; select 2",
                "select * from t; delete from t",
                "explain analyze select 1",
                "show tables",
                "call p()",
                "",
                // A split that some reading sees.
                r"select 'a\'; delete from t; --'",
            ] {
                assert!(!stoppable(sql, kind), "{kind:?}: {sql}");
            }
        }
    }

    #[test]
    fn dialect_reading() {
        let one = |kind, sql: &str| assert_eq!(statement_at(sql, 0, kind).as_deref(), Some(sql));
        one(Mysql, r"select 'a\'b; c'");
        one(Mysql, r#"select "a\"b; c""#);
        one(Mysql, r"select 'a\\', ';'");
        one(Mysql, "select 1 # ;\n, 2");
        one(Mysql, "select 1 -- ;\n, 2");
        one(Postgres, r"select E'a\'b; c'");
        one(Postgres, r"select e'a\\', ';'");
        one(Postgres, "select 'it''s; fine'");
        one(Postgres, "select $$ a\\'; $$");
        // Postgres: backslash is literal outside E'...'.
        assert_eq!(
            statement_at(r"select 'a\'; select 2", 0, Postgres).as_deref(),
            Some(r"select 'a\'")
        );
        assert_eq!(
            statement_at(r"select we'a\'; select 2", 0, Postgres).as_deref(),
            Some(r"select we'a\'")
        );
        // MySQL: `--` without a space, `$` and `/*!` are code.
        assert_eq!(
            statement_at("select 1 --1; select 2", 0, Mysql).as_deref(),
            Some("select 1 --1")
        );
        assert_eq!(
            statement_at("select 1, $$; select 2", 0, Mysql).as_deref(),
            Some("select 1, $$")
        );
        assert_eq!(
            statement_at("select 1 /*! ; */; select 2", 0, Mysql).as_deref(),
            Some("select 1 /*!")
        );
        let sql = r"update t set a = '\' where id = 1 --'";
        assert_eq!(destructive(sql, Mysql), Some("UPDATE without WHERE"));
        assert_eq!(destructive(sql, Postgres), None);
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
        statement_at(&marked.replacen('|', "", 1), cursor, Postgres)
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
