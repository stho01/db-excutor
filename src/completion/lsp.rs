//! Minimal LSP client for the `sqls` SQL language server: Content-Length framing and
//! JSON-RPC over the child's stdio. Completion only. The transport is generic over
//! AsyncRead/AsyncWrite, so tests run against an in-process fake ([`fake`]).

use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

use super::{CompletionItem, ItemKind};
use crate::config::{ConnectionConfig, DbKind, TlsMode};

/// A completion request gets this long.
pub const TIMEOUT: Duration = Duration::from_secs(2);
/// sqls connects to the database and reads the schema inside `initialize`.
const INIT_TIMEOUT: Duration = Duration::from_secs(15);
/// After the built-in items, which know the context better.
pub const LSP_GROUP: u8 = 4;
const URI: &str = "file:///db-xctr/editor.sql";
const MAX_MESSAGE: usize = 64 << 20;

/// `DBXCTR_SQLS` if set, else `sqls` on PATH.
pub fn find() -> Option<PathBuf> {
    find_in(std::env::var_os("DBXCTR_SQLS"), std::env::var_os("PATH"))
}

fn find_in(over: Option<OsString>, path: Option<OsString>) -> Option<PathBuf> {
    if let Some(p) = over.filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let name = format!("sqls{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path?)
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
}

pub fn frame(msg: &Value) -> Vec<u8> {
    let body = msg.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Reads one framed message; `None` at the end of the stream.
pub async fn read_message<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Option<Value>> {
    let mut len = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = Some(v.trim().parse::<usize>()?);
        }
    }
    let len = len.context("missing Content-Length")?;
    if len > MAX_MESSAGE {
        bail!("message of {len} bytes");
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn message(id: Option<u64>, method: &str, params: Value) -> Value {
    let mut m = json!({ "jsonrpc": "2.0", "method": method });
    if let Some(id) = id {
        m["id"] = id.into();
    }
    if !params.is_null() {
        m["params"] = params;
    }
    m
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// JSON-RPC over a byte stream. Server requests get a `null` result so the server never
/// waits on us; server notifications are dropped, except the first error message.
pub struct Client {
    out: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    /// First `window/showMessage` of type error.
    error: Arc<Mutex<Option<String>>>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
}

impl Client {
    pub fn new(
        r: impl AsyncRead + Unpin + Send + 'static,
        mut w: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Client {
        let (out, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(b) = rx.recv().await {
                if w.write_all(&b).await.is_err() || w.flush().await.is_err() {
                    break;
                }
            }
        });
        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));
        let (p, c, reply) = (pending.clone(), closed.clone(), out.clone());
        let error = Arc::new(Mutex::new(None));
        let first_error = error.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(r);
            while let Ok(Some(msg)) = read_message(&mut r).await {
                match (msg.get("id"), msg.get("method")) {
                    (Some(id), Some(_)) => {
                        let answer = json!({ "jsonrpc": "2.0", "id": id, "result": null });
                        let _ = reply.send(frame(&answer));
                    }
                    (Some(id), None) => {
                        let tx = id.as_u64().and_then(|id| p.lock().unwrap().remove(&id));
                        if let Some(tx) = tx {
                            let r = match msg.get("error") {
                                Some(e) => Err(e["message"].as_str().unwrap_or("error").into()),
                                None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(r);
                        }
                    }
                    (None, Some(m)) if m == "window/showMessage" && msg["params"]["type"] == 1 => {
                        let text = msg["params"]["message"].as_str().unwrap_or("error");
                        first_error
                            .lock()
                            .unwrap()
                            .get_or_insert_with(|| text.into());
                    }
                    _ => {}
                }
            }
            c.store(true, Ordering::Relaxed);
            p.lock().unwrap().clear(); // waiting requests fail now
        });
        Client {
            out,
            pending,
            error,
            next_id: AtomicU64::new(1),
            closed,
        }
    }

    /// True once the server's output ended.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.out.send(frame(&message(None, method, params)));
    }

    /// Sends the request now (so it stays in order with notifications); the future waits
    /// for the answer, at most `timeout`.
    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> impl Future<Output = Result<Value>> + Send + 'static {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if !self.is_closed() {
            // shortcut: an entry whose answer never comes stays in the map; fine for a
            // few timeouts before the client gives up on the server.
            self.pending.lock().unwrap().insert(id, tx);
            let _ = self.out.send(frame(&message(Some(id), method, params)));
        }
        let method = method.to_string();
        async move {
            match tokio::time::timeout(timeout, rx).await {
                Err(_) => bail!("{method}: no answer in {timeout:?}"),
                Ok(Err(_)) => bail!("{method}: server exited"),
                Ok(Ok(r)) => r.map_err(|e| anyhow!("{method}: {e}")),
            }
        }
    }
}

/// A running `sqls` for one connection, with one open document: the editor text.
pub struct Sqls {
    client: Client,
    child: tokio::sync::Mutex<Option<Child>>,
    version: AtomicI64,
}

impl Sqls {
    /// Over any stream, without a process (tests) and without `initialize`.
    pub fn over(
        r: impl AsyncRead + Unpin + Send + 'static,
        w: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Sqls {
        Sqls {
            client: Client::new(r, w),
            child: tokio::sync::Mutex::new(None),
            version: AtomicI64::new(1),
        }
    }

    /// Spawns `program` and initializes it with the connection. The password travels only
    /// in the `initialize` message on the child's stdin.
    pub async fn start(program: &Path, config: &ConnectionConfig, password: &str) -> Result<Sqls> {
        let mut child = tokio::process::Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", program.display()))?;
        let (stdout, stdin) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let sqls = Sqls::over(stdout, stdin);
        *sqls.child.lock().await = Some(child);
        sqls.init(config, password).await?;
        Ok(sqls)
    }

    /// `initialize` with the connection, then opens the document. Fails when the server
    /// says it cannot reach the database: sqls still answers `initialize` then, and would
    /// return empty completions from there on.
    async fn init(&self, config: &ConnectionConfig, password: &str) -> Result<()> {
        // The server's error text could echo its DSN.
        let masked = |e: String| match password.is_empty() {
            true => anyhow!(e),
            false => anyhow!(e.replace(password, "***")),
        };
        let params = json!({
            "processId": std::process::id(),
            "rootUri": null,
            "capabilities": {},
            "initializationOptions": { "connectionConfig": connection_config(config, password) },
        });
        self.client
            .request("initialize", params, INIT_TIMEOUT)
            .await
            .map_err(|e| masked(format!("{e:#}")))?;
        // sqls sends its connection error before the `initialize` answer.
        if let Some(e) = self.client.error.lock().unwrap().take() {
            return Err(masked(e));
        }
        self.client.notify("initialized", json!({}));
        self.client.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": URI, "languageId": "sql", "version": 1, "text": "" } }),
        );
        Ok(())
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    /// Sends the text (full sync) and a completion request at `cursor` (a char index) now;
    /// the future yields the items.
    pub fn complete(
        &self,
        text: &str,
        cursor: usize,
    ) -> impl Future<Output = Result<Vec<CompletionItem>>> + Send + 'static {
        let version = self.version.fetch_add(1, Ordering::Relaxed) + 1;
        self.client.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": URI, "version": version },
                "contentChanges": [{ "text": text }],
            }),
        );
        let (line, character) = position(text, cursor);
        let reply = self.client.request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": URI },
                "position": { "line": line, "character": character },
                "context": { "triggerKind": 1 },
            }),
            TIMEOUT,
        );
        async move { Ok(items(reply.await?)) }
    }

    /// shutdown + exit, then kill if the process is still there. True: it exited by itself.
    pub async fn stop(&self) -> bool {
        let short = Duration::from_millis(500);
        let _ = self.client.request("shutdown", Value::Null, short).await;
        self.client.notify("exit", Value::Null);
        let Some(child) = &mut *self.child.lock().await else {
            return true;
        };
        if tokio::time::timeout(short, child.wait()).await.is_ok() {
            return true;
        }
        let _ = child.kill().await;
        false
    }
}

/// sqls `connectionConfig`. Postgres as fields (sqls quotes them into a pgx key=value
/// string); MySQL as a go-sql-driver DSN, the only way to pass `tls`.
pub fn connection_config(c: &ConnectionConfig, password: &str) -> Value {
    match c.kind {
        DbKind::Postgres => {
            // pgx follows libpq: prefer/require skip certificate checks, verify-full checks.
            let sslmode = c.tls.name();
            let mut v = json!({
                "driver": "postgresql",
                "proto": "tcp",
                "host": c.host,
                "port": c.port,
                "user": c.user,
                "passwd": password,
                "params": { "sslmode": sslmode },
            });
            if let Some(db) = &c.database {
                v["dbName"] = db.as_str().into();
            }
            v
        }
        DbKind::Mysql => {
            // go-sql-driver: preferred = skip-verify with plaintext fallback, true = verified.
            let tls = match c.tls {
                TlsMode::Disable => "false",
                TlsMode::Prefer => "preferred",
                TlsMode::Require => "skip-verify",
                TlsMode::VerifyFull => "true",
            };
            let host = if c.host.contains(':') {
                format!("[{}]", c.host)
            } else {
                c.host.clone()
            };
            let db = c.database.as_deref().unwrap_or("");
            json!({
                "driver": "mysql",
                "dataSourceName": format!("{}:{password}@tcp({host}:{})/{db}?tls={tls}", c.user, c.port),
            })
        }
    }
}

/// LSP position (line, UTF-16 column) of a char index into `text`.
pub fn position(text: &str, cursor: usize) -> (u32, u32) {
    text.chars()
        .take(cursor)
        .fold((0, 0), |(line, col), c| match c {
            '\n' => (line + 1, 0),
            c => (line, col + c.len_utf16() as u32),
        })
}

/// Items of a completion result (`CompletionItem[]`, `CompletionList` or null).
/// Snippets and kinds without an [`ItemKind`] are skipped.
pub fn items(result: Value) -> Vec<CompletionItem> {
    let list = match result {
        Value::Array(v) => v,
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(v)) => v,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    list.iter().filter_map(item).collect()
}

fn item(v: &Value) -> Option<CompletionItem> {
    if v.get("insertTextFormat").and_then(Value::as_u64) == Some(2) {
        return None; // snippet placeholders like $1 would be inserted literally
    }
    let label = v.get("label")?.as_str()?;
    let kind = match v.get("kind").and_then(Value::as_u64)? {
        14 => ItemKind::Keyword,
        2 | 3 => ItemKind::Function,
        7 | 8 | 22 => ItemKind::Table,
        5 | 6 | 10 => ItemKind::Column,
        9 | 19 => ItemKind::Schema,
        _ => return None,
    };
    let insert = v
        .pointer("/textEdit/newText")
        .or(v.get("insertText"))
        .and_then(Value::as_str)
        .unwrap_or(label);
    Some(CompletionItem {
        label: label.into(),
        kind,
        // sqls's own detail ("schema", `column from "t"`) also marks its items in the popup.
        detail: v.get("detail").and_then(Value::as_str).map(Into::into),
        insert_text: insert.into(),
        group: LSP_GROUP,
    })
}

/// A fake `sqls` for tests (in-process and `examples/fake_sqls.rs`). Completion answers
/// items starting with `lsp_`: a table, a column with a textEdit, a snippet, `SELECT`,
/// `lsp_pos_<line>_<char>` of the request, and `lsp_leak_clean` when the password it got
/// is not empty and not in its own argv or env (`lsp_leak_found` otherwise). Text with
/// `hang` gets no answer, text with `crash` ends the server.
#[doc(hidden)]
pub mod fake {
    use super::*;

    pub async fn serve(
        r: impl AsyncRead + Unpin + Send + 'static,
        mut w: impl AsyncWrite + Unpin + Send + 'static,
    ) {
        let mut r = BufReader::new(r);
        let mut text = String::new();
        let mut password = String::new();
        while let Ok(Some(msg)) = read_message(&mut r).await {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let mut send = async |m: Value| {
                let _ = w.write_all(&frame(&m)).await;
                let _ = w.flush().await;
            };
            let result = match msg["method"].as_str().unwrap_or("") {
                "initialize" => {
                    let c = &msg["params"]["initializationOptions"]["connectionConfig"];
                    password = c["passwd"].as_str().unwrap_or("").into();
                    if let Some(dsn) = c["dataSourceName"].as_str() {
                        let auth = dsn.rsplit_once('@').map_or("", |(a, _)| a);
                        password = auth.split_once(':').map_or("", |(_, p)| p).into();
                    }
                    json!({ "capabilities": { "textDocumentSync": 1,
                        "completionProvider": { "triggerCharacters": [".", "("] } } })
                }
                "textDocument/didOpen" => {
                    text = msg["params"]["textDocument"]["text"]
                        .as_str()
                        .unwrap_or("")
                        .into();
                    continue;
                }
                "textDocument/didChange" => {
                    text = msg["params"]["contentChanges"][0]["text"]
                        .as_str()
                        .unwrap_or("")
                        .into();
                    continue;
                }
                "textDocument/completion" => {
                    if text.contains("crash") {
                        return;
                    }
                    if text.contains("hang") {
                        continue;
                    }
                    // Noise a real server sends: a notification and a request.
                    send(
                        json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                        "params": { "uri": URI, "diagnostics": [] } }),
                    )
                    .await;
                    send(json!({ "jsonrpc": "2.0", "id": "srv", "method": "window/workDoneProgress/create",
                        "params": { "token": 1 } }))
                    .await;
                    let p = &msg["params"]["position"];
                    let leaked = password.is_empty()
                        || std::env::args().any(|a| a.contains(&password))
                        || std::env::vars_os().any(|(k, v)| {
                            k.to_string_lossy().contains(&password)
                                || v.to_string_lossy().contains(&password)
                        });
                    let leak = if leaked {
                        "lsp_leak_found"
                    } else {
                        "lsp_leak_clean"
                    };
                    json!([
                        { "label": "lsp_table", "kind": 7, "detail": "table" },
                        { "label": "lsp_col", "kind": 5, "textEdit": { "newText": "lsp_col_edit",
                            "range": { "start": p, "end": p } } },
                        { "label": "lsp_join", "kind": 15, "insertText": "lsp_join ${1}", "insertTextFormat": 2 },
                        { "label": "SELECT", "kind": 14, "detail": "keyword" },
                        { "label": format!("lsp_pos_{}_{}", p["line"], p["character"]), "kind": 5 },
                        { "label": leak, "kind": 5 },
                    ])
                }
                "shutdown" => Value::Null,
                "exit" => return,
                _ if id.is_null() => continue, // notifications, answers to our requests
                m => {
                    send(json!({ "jsonrpc": "2.0", "id": id,
                        "error": { "code": -32601, "message": format!("method not supported: {m}") } }))
                    .await;
                    continue;
                }
            };
            send(json!({ "jsonrpc": "2.0", "id": id, "result": result })).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, duplex, split};

    async fn read_all(bytes: Vec<Vec<u8>>) -> Vec<Value> {
        let (a, mut b) = duplex(4);
        let writer = tokio::spawn(async move {
            for chunk in bytes {
                b.write_all(&chunk).await.unwrap();
            }
        });
        let mut r = BufReader::new(a);
        let mut out = Vec::new();
        while let Some(m) = read_message(&mut r).await.unwrap() {
            out.push(m);
        }
        writer.await.unwrap();
        out
    }

    #[tokio::test]
    async fn framing_split_joined_and_non_ascii() {
        let m1 = json!({ "id": 1, "result": "é𝄞" });
        let m2 = json!({ "method": "x" });
        let f1 = frame(&m1);
        let body = m1.to_string();
        assert!(body.len() > body.chars().count());
        assert!(f1.starts_with(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes()));
        // One byte per write, through a 4-byte pipe.
        let bytes = f1.iter().map(|b| vec![*b]).collect();
        assert_eq!(read_all(bytes).await, std::slice::from_ref(&m1));
        // Two messages in one write, with an extra header.
        let mut both = b"Content-Type: x\r\n".to_vec();
        both.extend(frame(&m1));
        both.extend(frame(&m2));
        assert_eq!(read_all(vec![both]).await, [m1, m2]);
    }

    /// Answers request 2 before 1, with a notification and a server request in between,
    /// and checks that the client answers the server request.
    #[tokio::test]
    async fn ids_match_across_noise() {
        let (client_end, server_end) = duplex(1024);
        let (cr, cw) = split(client_end);
        let client = Client::new(cr, cw);
        let (sr, mut sw) = split(server_end);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(sr);
            let a = read_message(&mut r).await.unwrap().unwrap();
            let b = read_message(&mut r).await.unwrap().unwrap();
            assert_eq!((a["id"].as_u64(), b["id"].as_u64()), (Some(1), Some(2)));
            for m in [
                json!({ "method": "window/logMessage", "params": {} }),
                json!({ "id": 7, "method": "workspace/configuration", "params": {} }),
                json!({ "id": 2, "result": "two" }),
                json!({ "id": 1, "error": { "code": 1, "message": "bad" } }),
            ] {
                sw.write_all(&frame(&m)).await.unwrap();
            }
            let answer = read_message(&mut r).await.unwrap().unwrap();
            assert_eq!(answer["id"], 7);
            assert!(answer["result"].is_null());
        });
        let one = client.request("one", json!({}), TIMEOUT);
        let two = client.request("two", json!({}), TIMEOUT);
        assert_eq!(two.await.unwrap(), "two");
        assert_eq!(one.await.unwrap_err().to_string(), "one: bad");
        server.await.unwrap();
    }

    /// What real sqls does when it cannot reach the database: an error message, then a
    /// normal `initialize` answer.
    #[tokio::test]
    async fn init_fails_on_connection_error_message() {
        let (client_end, server_end) = duplex(4096);
        let (cr, cw) = split(client_end);
        let sqls = Sqls::over(cr, cw);
        let (sr, mut sw) = split(server_end);
        tokio::spawn(async move {
            let mut r = BufReader::new(sr);
            let init = read_message(&mut r).await.unwrap().unwrap();
            for m in [
                json!({ "method": "window/showMessage",
                    "params": { "type": 1, "message": "failed to connect with s3cret" } }),
                json!({ "id": init["id"], "result": { "capabilities": {} } }),
            ] {
                sw.write_all(&frame(&m)).await.unwrap();
            }
        });
        let c = ConnectionConfig {
            name: "n".into(),
            kind: DbKind::Postgres,
            host: "h".into(),
            port: 1,
            user: "u".into(),
            database: None,
            read_only: false,
            tls: TlsMode::Prefer,
            group: None,
        };
        let e = sqls.init(&c, "s3cret").await.unwrap_err().to_string();
        assert_eq!(e, "failed to connect with ***");
    }

    #[tokio::test]
    async fn timeout_and_server_exit() {
        let (client_end, server_end) = duplex(1024);
        let (cr, cw) = split(client_end);
        let client = Client::new(cr, cw);
        let silent = client.request("x", Value::Null, Duration::from_millis(50));
        assert!(silent.await.unwrap_err().to_string().contains("no answer"));
        let waiting = client.request("y", Value::Null, TIMEOUT);
        drop(server_end);
        assert!(
            waiting
                .await
                .unwrap_err()
                .to_string()
                .contains("server exited")
        );
        assert!(client.is_closed());
        let after = client.request("z", Value::Null, TIMEOUT);
        assert!(
            after
                .await
                .unwrap_err()
                .to_string()
                .contains("server exited")
        );
    }

    #[test]
    fn utf16_positions() {
        assert_eq!(position("select", 3), (0, 3));
        assert_eq!(position("a\nbé c", 5), (1, 3));
        // U+1D11E is one char, two UTF-16 units.
        assert_eq!(position("x𝄞y\n𝄞z", 3), (0, 4));
        assert_eq!(position("x𝄞y\n𝄞z", 6), (1, 3));
        assert_eq!(position("ab", 99), (0, 2));
    }

    #[test]
    fn maps_items() {
        let v = json!({ "isIncomplete": false, "items": [
            { "label": "users", "kind": 7, "detail": "table" },
            { "label": "id", "kind": 5, "insertText": "\"id\"" },
            { "label": "e", "kind": 5, "textEdit": { "newText": "email", "range": {} }, "insertText": "no" },
            { "label": "SELECT", "kind": 14 },
            { "label": "count", "kind": 3 },
            { "label": "public", "kind": 9 },
            { "label": "join", "kind": 15, "insertText": "x ${1}", "insertTextFormat": 2 },
            { "label": "nokind" },
            { "kind": 5 },
        ]});
        let got: Vec<_> = items(v)
            .into_iter()
            .map(|i| (i.label, i.kind, i.insert_text))
            .collect();
        let s = |a: &str, k, b: &str| (a.to_string(), k, b.to_string());
        assert_eq!(
            got,
            [
                s("users", ItemKind::Table, "users"),
                s("id", ItemKind::Column, "\"id\""),
                s("e", ItemKind::Column, "email"),
                s("SELECT", ItemKind::Keyword, "SELECT"),
                s("count", ItemKind::Function, "count"),
                s("public", ItemKind::Schema, "public"),
            ]
        );
        let details: Vec<_> = items(json!([{ "label": "users", "kind": 7, "detail": "table" },
            { "label": "id", "kind": 5 }]))
        .into_iter()
        .map(|i| i.detail)
        .collect();
        assert_eq!(details, [Some("table".into()), None]);
        assert!(items(json!([{ "label": "a", "kind": 14 }])).len() == 1);
        assert!(items(Value::Null).is_empty());
    }

    #[test]
    fn connection_configs() {
        let mut c = ConnectionConfig {
            name: "n".into(),
            kind: DbKind::Postgres,
            host: "db.local".into(),
            port: 5433,
            user: "me".into(),
            database: Some("app".into()),
            read_only: false,
            tls: TlsMode::Require,
            group: None,
        };
        assert_eq!(
            connection_config(&c, "p w'd"),
            json!({ "driver": "postgresql", "proto": "tcp", "host": "db.local", "port": 5433,
                "user": "me", "passwd": "p w'd", "dbName": "app", "params": { "sslmode": "require" } })
        );
        c.kind = DbKind::Mysql;
        c.tls = TlsMode::Prefer;
        assert_eq!(
            connection_config(&c, "a:b@c"),
            json!({ "driver": "mysql", "dataSourceName": "me:a:b@c@tcp(db.local:5433)/app?tls=preferred" })
        );
        c.host = "::1".into();
        c.database = None;
        c.tls = TlsMode::Disable;
        assert_eq!(
            connection_config(&c, "")["dataSourceName"],
            "me:@tcp([::1]:5433)/?tls=false"
        );
        for (mode, my, pg) in [
            (TlsMode::Require, "skip-verify", "require"),
            (TlsMode::VerifyFull, "true", "verify-full"),
        ] {
            c.tls = mode;
            c.kind = DbKind::Mysql;
            let dsn = connection_config(&c, "")["dataSourceName"].clone();
            assert!(dsn.as_str().unwrap().ends_with(&format!("?tls={my}")));
            c.kind = DbKind::Postgres;
            assert_eq!(connection_config(&c, "")["params"]["sslmode"], pg);
        }
    }

    #[test]
    fn finds_override_or_path() {
        assert_eq!(
            find_in(Some("/x/fake".into()), None),
            Some(PathBuf::from("/x/fake"))
        );
        assert_eq!(find_in(Some("".into()), None), None);
        let dir = std::env::temp_dir().join(format!("db-xctr-sqls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(format!("sqls{}", std::env::consts::EXE_SUFFIX));
        let path = std::env::join_paths([dir.join("nope"), dir.clone()]).unwrap();
        assert_eq!(find_in(None, Some(path.clone())), None);
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_in(None, Some(path)), Some(exe));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn fake_server_round_trip() {
        let (client_end, server_end) = duplex(4096);
        let (sr, sw) = split(server_end);
        let server = tokio::spawn(fake::serve(sr, sw));
        let (cr, cw) = split(client_end);
        let sqls = Sqls::over(cr, cw);
        let got = sqls.complete("select é𝄞", 9).await.unwrap();
        let labels: Vec<_> = got.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"lsp_pos_0_10"), "{labels:?}");
        assert!(!labels.contains(&"lsp_join"));
        assert!(sqls.stop().await);
        server.await.unwrap();
    }
}
