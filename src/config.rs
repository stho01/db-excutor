//! Connections file `connections.toml` in the OS config dir. Passwords are never stored here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    Postgres,
    Mysql,
}

/// libpq semantics. `Prefer` and `Require` encrypt without checking the certificate (so
/// self-signed servers work); only `VerifyFull` checks it against the Mozilla roots and the
/// host name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    Disable,
    /// TLS if the server offers it, else plaintext.
    #[default]
    Prefer,
    /// TLS or fail.
    Require,
    #[serde(rename = "verify-full")]
    VerifyFull,
}

impl TlsMode {
    pub const ALL: [TlsMode; 4] = [
        TlsMode::Disable,
        TlsMode::Prefer,
        TlsMode::Require,
        TlsMode::VerifyFull,
    ];

    /// The name used in connections.toml.
    pub fn name(self) -> &'static str {
        match self {
            TlsMode::Disable => "disable",
            TlsMode::Prefer => "prefer",
            TlsMode::Require => "require",
            TlsMode::VerifyFull => "verify-full",
        }
    }
}

impl DbKind {
    pub fn default_port(self) -> u16 {
        match self {
            DbKind::Postgres => 5432,
            DbKind::Mysql => 3306,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub tls: TlsMode,
    /// Display group in the Connections panel, e.g. `prod`. Never empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl ConnectionConfig {
    /// In the group `prod` or `production` (trimmed, any case): drawn red, and writes on it
    /// always ask before they run.
    pub fn is_production(&self) -> bool {
        self.group.as_deref().is_some_and(|g| {
            matches!(
                g.trim().to_ascii_lowercase().as_str(),
                "prod" | "production"
            )
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "connection")]
    connections: Vec<ConnectionConfig>,
}

/// `connections.toml` in the OS config dir (`~/.config/db-xctr/` on Linux, `%APPDATA%` on Windows).
pub fn default_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "db-xctr")
        .context("no config directory for this user")?;
    Ok(dirs.config_dir().join("connections.toml"))
}

/// Loads connections; a missing file means no connections.
pub fn load(path: &Path) -> Result<Vec<ConnectionConfig>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut file: File =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    for c in &mut file.connections {
        c.group = normalize_group(c.group.as_deref());
    }
    Ok(file.connections)
}

/// Trimmed group name; empty or whitespace-only is no group.
pub fn normalize_group(g: Option<&str>) -> Option<String> {
    g.map(str::trim).filter(|g| !g.is_empty()).map(Into::into)
}

pub fn save(path: &Path, connections: &[ConnectionConfig]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = File {
        connections: connections.to_vec(),
    };
    std::fs::write(path, toml::to_string(&file)?)
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let path = std::env::temp_dir()
            .join(format!("db-xctr-test-{}", std::process::id()))
            .join("connections.toml");
        assert!(load(&path).unwrap().is_empty());
        let conns = vec![
            ConnectionConfig {
                name: "pg".into(),
                kind: DbKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                user: "me".into(),
                database: Some("app".into()),
                read_only: true,
                tls: TlsMode::Require,
                group: Some("prod".into()),
            },
            ConnectionConfig {
                name: "my".into(),
                kind: DbKind::Mysql,
                host: "db".into(),
                port: 3306,
                user: "root".into(),
                database: None,
                read_only: false,
                tls: TlsMode::Disable,
                group: None,
            },
            ConnectionConfig {
                name: "v".into(),
                kind: DbKind::Postgres,
                host: "db".into(),
                port: 5432,
                user: "u".into(),
                database: None,
                read_only: false,
                tls: TlsMode::VerifyFull,
                group: None,
            },
        ];
        save(&path, &conns).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("password"));
        assert!(text.contains("tls = \"verify-full\""), "{text}");
        // Only the grouped connection writes the field.
        assert_eq!(text.matches("group").count(), 1, "{text}");
        assert!(text.contains("group = \"prod\""), "{text}");
        assert_eq!(load(&path).unwrap(), conns);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn defaults() {
        let file: File =
            toml::from_str("[[connection]]\nname='x'\nkind='mysql'\nhost='h'\nport=1\nuser='u'\n")
                .unwrap();
        let c = &file.connections[0];
        assert!(!c.read_only);
        assert_eq!(c.tls, TlsMode::Prefer);
        assert_eq!(c.database, None);
        assert_eq!(c.group, None);
    }

    #[test]
    fn production_group() {
        let file: File =
            toml::from_str("[[connection]]\nname='x'\nkind='mysql'\nhost='h'\nport=1\nuser='u'\n")
                .unwrap();
        let mut c = file.connections[0].clone();
        assert!(!c.is_production());
        for (g, prod) in [
            ("prod", true),
            ("PROD", true),
            (" production ", true),
            ("Production", true),
            ("preprod", false),
            ("prod2", false),
            ("test", false),
        ] {
            c.group = Some(g.into());
            assert_eq!(c.is_production(), prod, "{g}");
        }
    }

    #[test]
    fn blank_group_is_none() {
        let path = std::env::temp_dir()
            .join(format!("db-xctr-group-{}", std::process::id()))
            .join("connections.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let c = "[[connection]]\nname='x'\nkind='mysql'\nhost='h'\nport=1\nuser='u'\n";
        std::fs::write(&path, format!("{c}group='  '\n{c}group=' test '\n")).unwrap();
        let groups: Vec<_> = load(&path).unwrap().into_iter().map(|c| c.group).collect();
        assert_eq!(groups, [None, Some("test".into())]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
