//! CSV export of a result (RFC 4180, UTF-8, CRLF line ends, NULL as an empty field).

use std::io::Write;
use std::path::Path;

use crate::db::Row;

fn field(s: &str) -> String {
    if s.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Header row, then one line per row.
pub fn csv(columns: &[String], rows: &[Row]) -> String {
    let mut out = String::new();
    let mut line = |fields: Vec<String>| {
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    };
    line(columns.iter().map(|c| field(c)).collect());
    for r in rows {
        line(
            r.iter()
                .map(|v| v.as_deref().map_or(String::new(), field))
                .collect(),
        );
    }
    out
}

/// Writes the CSV to `path`. Without `overwrite` an existing file is an error
/// (`ErrorKind::AlreadyExists`) and is left untouched.
pub fn write_csv(
    path: &Path,
    columns: &[String],
    rows: &[Row],
    overwrite: bool,
) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(overwrite)
        .create_new(!overwrite)
        .open(path)?;
    f.write_all(csv(columns, rows).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_where_needed() {
        let s = |v: &str| Some(v.to_string());
        let cols = vec!["id".into(), "note, \"quoted\"".into()];
        let rows = vec![
            vec![s("1"), s("plain")],
            vec![s("2"), s("a,b")],
            vec![s("3"), s("say \"hi\"")],
            vec![s("4"), s("two\nlines\r\n")],
            vec![None, s("")],
            vec![s("5"), s("grüße 日本")],
        ];
        assert_eq!(
            csv(&cols, &rows),
            "id,\"note, \"\"quoted\"\"\"\r\n1,plain\r\n2,\"a,b\"\r\n3,\"say \"\"hi\"\"\"\r\n\
             4,\"two\nlines\r\n\"\r\n,\r\n5,grüße 日本\r\n"
        );
    }

    #[test]
    fn refuses_to_overwrite_unless_asked() {
        let dir = std::env::temp_dir().join(format!("db-xctr-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.csv");
        let cols = vec!["a".to_string()];
        write_csv(&path, &cols, &[vec![Some("1".into())]], false).unwrap();
        let err = write_csv(&path, &cols, &[], false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\r\n1\r\n");
        write_csv(&path, &cols, &[], true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\r\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
