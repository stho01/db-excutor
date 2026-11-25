//! Query history: one JSON object per line in `history.jsonl` in the OS data dir.
//! Holds SQL and the connection name only; never a password or connection string.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Entries kept; the oldest are dropped.
pub const CAP: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// UTC, `YYYY-MM-DDTHH:MM:SSZ`.
    pub ts: String,
    pub connection: String,
    pub sql: String,
    pub ok: bool,
    pub ms: u64,
}

/// `history.jsonl` in the OS data dir (`~/.local/share/db-xctr/` on Linux, `%APPDATA%` on Windows).
pub fn default_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "db-xctr")
        .context("no data directory for this user")?;
    Ok(dirs.data_dir().join("history.jsonl"))
}

/// Oldest first. A missing file is an empty history; unreadable lines are skipped.
pub fn load(path: &Path) -> Result<Vec<Entry>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut v: Vec<Entry> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    v.drain(..v.len().saturating_sub(CAP));
    Ok(v)
}

/// Adds `entry` to `entries` and the file. Over the cap, the file is rewritten without the
/// oldest entries.
pub fn append(path: &Path, entries: &mut Vec<Entry>, entry: Entry) -> Result<()> {
    entries.push(entry);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let line = |e: &Entry| serde_json::to_string(e).map(|s| s + "\n");
    let mut write = || -> Result<()> {
        if entries.len() > CAP {
            entries.drain(..entries.len() - CAP);
            let text = entries.iter().map(line).collect::<Result<String, _>>()?;
            std::fs::write(path, text)?;
        } else {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            f.write_all(line(entries.last().unwrap())?.as_bytes())?;
        }
        Ok(())
    };
    write().with_context(|| format!("writing {}", path.display()))
}

/// Indexes into `entries`, newest first, whose SQL contains `filter` (case-insensitive).
pub fn matches(entries: &[Entry], filter: &str) -> Vec<usize> {
    let f = filter.to_lowercase();
    (0..entries.len())
        .rev()
        .filter(|&i| entries[i].sql.to_lowercase().contains(&f))
        .collect()
}

/// (year, month, day, hour, minute, second) in UTC for a Unix time.
pub fn utc(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, s) = (
        (rem / 3600) as u32,
        (rem / 60 % 60) as u32,
        (rem % 60) as u32,
    );
    (y, m, d, h, mi, s)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `YYYY-MM-DDTHH:MM:SSZ` for now.
pub fn timestamp() -> String {
    let (y, mo, d, h, mi, s) = utc(now_secs());
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(sql: &str) -> Entry {
        Entry {
            ts: "2026-01-01T00:00:00Z".into(),
            connection: "c".into(),
            sql: sql.into(),
            ok: true,
            ms: 1,
        }
    }

    #[test]
    fn append_load_and_cap() {
        let dir = std::env::temp_dir().join(format!("db-xctr-hist-{}", std::process::id()));
        let path = dir.join("history.jsonl");
        let mut v = load(&path).unwrap();
        assert!(v.is_empty());
        for i in 0..CAP + 5 {
            append(&path, &mut v, e(&format!("select {i}\n-- line two"))).unwrap();
        }
        assert_eq!(v.len(), CAP);
        assert_eq!(v[0].sql, "select 5\n-- line two");
        let loaded = load(&path).unwrap();
        assert_eq!(loaded, v);
        // A broken line does not lose the rest.
        std::fs::write(
            &path,
            "garbage\n".to_string() + &serde_json::to_string(&e("x")).unwrap(),
        )
        .unwrap();
        assert_eq!(load(&path).unwrap(), [e("x")]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn filter_newest_first_case_insensitive() {
        let v = [e("SELECT a"), e("update b"), e("select c")];
        assert_eq!(matches(&v, ""), [2, 1, 0]);
        assert_eq!(matches(&v, "Sel"), [2, 0]);
        assert_eq!(matches(&v, "zzz"), Vec::<usize>::new());
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(utc(1_798_761_599), (2026, 12, 31, 23, 59, 59));
        assert_eq!(timestamp().len(), 20);
    }
}
