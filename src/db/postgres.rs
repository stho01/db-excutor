//! Postgres over the simple-query protocol: every value arrives as text, no type decoding.

use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use anyhow::Result;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::{CancelToken, Client, NoTls, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::{BoxFuture, Driver, NodePath, QueryResult, Row, SchemaNode, TableRef, readonly};
use crate::config::{ConnectionConfig, DbKind, TlsMode};

pub struct PgDriver {
    client: Client,
    cancel: CancelToken,
    tls: Option<MakeRustlsConnect>,
    read_only: bool,
    host: String,
    port: u16,
}

/// Used when the connection names no database. The server's own default is a database
/// named like the user, which usually does not exist.
pub const DEFAULT_DATABASE: &str = "postgres";

impl PgDriver {
    pub async fn connect(config: &ConnectionConfig, password: &str) -> Result<Self> {
        let mut pg = tokio_postgres::Config::new();
        pg.host(&config.host)
            .port(config.port)
            .user(&config.user)
            .password(password)
            .dbname(config.database.as_deref().unwrap_or(DEFAULT_DATABASE));
        let (client, tls) = if config.tls == TlsMode::Disable {
            let (client, conn) = pg.ssl_mode(SslMode::Disable).connect(NoTls).await?;
            tokio::spawn(conn);
            (client, None)
        } else {
            let (mode, tls) = match config.tls {
                TlsMode::Prefer => (SslMode::Prefer, unverified_tls()?),
                TlsMode::Require => (SslMode::Require, unverified_tls()?),
                _ => (SslMode::Require, MakeRustlsConnect::with_webpki_roots()),
            };
            let (client, conn) = pg.ssl_mode(mode).connect(tls.clone()).await?;
            tokio::spawn(conn);
            (client, Some(tls))
        };
        if config.read_only {
            client
                .batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
                .await?;
        }
        Ok(Self {
            cancel: client.cancel_token(),
            client,
            tls,
            read_only: config.read_only,
            host: config.host.clone(),
            port: config.port,
        })
    }

    /// Runs `sql` without the read-only statement check. A single read-only statement
    /// (`readonly::stoppable`) is cancelled on the server once a row past `limit` arrives;
    /// anything else runs to the end and rows past `limit` are dropped.
    pub async fn query(&self, sql: &str, limit: usize) -> Result<QueryResult> {
        use futures_util::StreamExt;
        let stoppable = limit < usize::MAX && readonly::stoppable(sql, DbKind::Postgres);
        let stream = self.client.simple_query_raw(sql).await?;
        let mut stream = std::pin::pin!(stream);
        let mut result = QueryResult::Affected(0);
        // True between a RowDescription and its CommandComplete.
        let mut in_rows = false;
        let mut cancelled = false;
        while let Some(msg) = stream.next().await {
            let msg = match msg {
                // Our cancel landed: the statement was a read and the rows we keep are in.
                Err(e) if cancelled && e.code() == Some(&SqlState::QUERY_CANCELED) => break,
                m => m?,
            };
            match msg {
                SimpleQueryMessage::RowDescription(cols) => {
                    in_rows = true;
                    result = QueryResult::Rows {
                        columns: cols.iter().map(|c| c.name().to_string()).collect(),
                        rows: Vec::new(),
                        truncated: false,
                    };
                }
                SimpleQueryMessage::Row(row) => {
                    if let QueryResult::Rows {
                        rows, truncated, ..
                    } = &mut result
                    {
                        if rows.len() < limit {
                            rows.push(
                                (0..row.len())
                                    .map(|i| row.get(i).map(str::to_string))
                                    .collect(),
                            );
                        } else {
                            *truncated = true;
                            if stoppable && !cancelled {
                                // Returns once the server has signalled the backend; a
                                // cancel that arrives after the statement ended is ignored
                                // by an idle backend, so it cannot hit the next query. If
                                // it fails, the rest is read and dropped as before.
                                cancelled = true;
                                let _ = self.cancel().await;
                            }
                        }
                    }
                }
                SimpleQueryMessage::CommandComplete(n) => {
                    if !in_rows {
                        result = QueryResult::Affected(n);
                    }
                    in_rows = false;
                }
                _ => {}
            }
        }
        Ok(result)
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Row>> {
        Ok(super::rows_of(self.query(sql, usize::MAX).await?))
    }
}

/// The socket of a cancel request. Its shutdown also waits until the server closes the
/// connection, which it does once it has signalled the backend: when the cancel returns,
/// the signal has been sent, so a backend that went idle before it arrived ignores it and
/// it cannot hit the next statement. (tokio-postgres alone returns right after sending.)
struct UntilClosed(TcpStream);

impl AsyncRead for UntilClosed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for UntilClosed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Read to the end; an error (a reset on Windows) means closed as well.
        let mut b = [0u8; 256];
        loop {
            let mut buf = ReadBuf::new(&mut b);
            match ready!(Pin::new(&mut self.0).poll_read(cx, &mut buf)) {
                Ok(()) if !buf.filled().is_empty() => continue,
                _ => return Poll::Ready(Ok(())),
            }
        }
    }
}

/// TLS that accepts any server certificate (libpq `prefer`/`require`): encrypted, but not
/// authenticated. Handshake signatures are still checked.
fn unverified_tls() -> Result<MakeRustlsConnect> {
    use rustls::DigitallySignedStruct;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use std::sync::Arc;

    #[derive(Debug)]
    struct AnyCert(Arc<CryptoProvider>);

    impl ServerCertVerifier for AnyCert {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls12_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls13_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

/// SQL string literal (standard_conforming_strings: only quotes are special).
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Queries behind each tree level, columns in the order `super::nodes` expects.
fn children_sql(path: &NodePath) -> Vec<String> {
    match path {
        NodePath::Root => vec![
            "SELECT nspname FROM pg_namespace \
             WHERE nspname <> 'information_schema' AND nspname NOT LIKE 'pg\\_%' ORDER BY 1"
                .into(),
        ],
        NodePath::Schema(s) => vec![format!(
            "SELECT c.relname, c.relkind IN ('v', 'm') FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') ORDER BY 1",
            lit(s)
        )],
        NodePath::Table { schema, table } => {
            let oid = format!(
                "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = {} AND c.relname = {})",
                lit(schema),
                lit(table)
            );
            vec![
                format!(
                    "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                     EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = a.attrelid \
                     AND i.indisprimary AND a.attnum = ANY (i.indkey)) \
                     FROM pg_attribute a WHERE a.attrelid = {oid} \
                     AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
                ),
                format!(
                    "SELECT ic.relname, i.indisunique, \
                     (SELECT string_agg(a.attname, ', ' ORDER BY k.n) \
                      FROM unnest(i.indkey) WITH ORDINALITY k(attnum, n) \
                      JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum) \
                     FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                     WHERE i.indrelid = {oid} ORDER BY 1"
                ),
                format!(
                    "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint \
                     WHERE conrelid = {oid} AND contype = 'f' ORDER BY 1"
                ),
            ]
        }
    }
}

impl Driver for PgDriver {
    fn execute<'a>(&'a self, sql: &'a str, limit: usize) -> BoxFuture<'a, QueryResult> {
        Box::pin(async move {
            if self.read_only {
                readonly::check(sql, DbKind::Postgres)?;
            }
            self.query(sql, limit).await
        })
    }

    fn cancel(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let socket = UntilClosed(TcpStream::connect((self.host.as_str(), self.port)).await?);
            match &self.tls {
                None => self.cancel.cancel_query_raw(socket, NoTls).await?,
                Some(tls) => {
                    let tls = MakeTlsConnect::<UntilClosed>::make_tls_connect(
                        &mut tls.clone(),
                        &self.host,
                    )?;
                    self.cancel.cancel_query_raw(socket, tls).await?
                }
            }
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
            let rows = self
                .rows(
                    "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn \
                     AND has_database_privilege(datname, 'CONNECT') ORDER BY 1",
                )
                .await?;
            Ok(rows.iter().map(|r| super::text(&r[0])).collect())
        })
    }

    fn schema_columns<'a>(
        &'a self,
        schema: &'a str,
    ) -> BoxFuture<'a, BTreeMap<String, Vec<String>>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT c.relname, a.attname FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY c.relname, a.attnum",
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
            let q = |n: &str| super::quote_ident(DbKind::Postgres, n);
            let name = match schema {
                Some(s) => format!("{}.{}", q(s), q(table)),
                None => q(table),
            };
            let name =
                super::edit::literal(DbKind::Postgres, Some(&name)).map_err(anyhow::Error::msg)?;
            let rows = self
                .rows(&format!(
                    "SELECT n.nspname, c.relname, c.relkind IN ('r', 'p'), \
                     c.relkind = 'r' AND c.relhassubclass \
                     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE c.oid = to_regclass({name})"
                ))
                .await?;
            Ok(rows.first().map(|r| TableRef {
                schema: super::text(&r[0]),
                name: super::text(&r[1]),
                base: super::truthy(&r[2]),
                inherited: super::truthy(&r[3]),
            }))
        })
    }
}
