//! SQL completion. The built-in engine ([`builtin::complete`]) is synchronous and pure:
//! text + cursor + [`SchemaCache`] -> [`Completion`]. A second, asynchronous source (the
//! `sqls` LSP in phase 5b) delivers more [`CompletionItem`]s for the same request later;
//! the app merges them with [`merge`].

pub mod builtin;
pub mod lsp;

use std::collections::BTreeMap;

use crate::config::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    Keyword,
    Schema,
    Table,
    View,
    Column,
    Function,
}

impl ItemKind {
    /// One-letter marker shown in the popup.
    pub fn marker(self) -> char {
        match self {
            ItemKind::Keyword => 'k',
            ItemKind::Schema => 's',
            ItemKind::Table => 't',
            ItemKind::View => 'v',
            ItemKind::Column => 'c',
            ItemKind::Function => 'f',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub kind: ItemKind,
    /// Shown next to the label, e.g. the table of a column.
    pub detail: Option<String>,
    /// Replaces the typed prefix on accept.
    pub insert_text: String,
    /// Context relevance, lower first. Sorting: group, prefix before subsequence match,
    /// then label.
    pub group: u8,
}

/// What to complete: the whole editor text and the cursor as a char index into it.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub text: &'a str,
    pub cursor: usize,
    pub kind: DbKind,
}

/// Suggestions for a request. Accepting replaces chars `start..cursor` (the typed prefix,
/// with its opening quote if any) with the item's `insert_text`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    pub start: usize,
    pub items: Vec<CompletionItem>,
    /// A schema the statement names that is not in the cache yet; load it and ask again.
    pub missing_schema: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableInfo {
    pub view: bool,
    pub columns: Vec<String>,
}

/// What the built-in engine knows about the database. Filled in the background.
#[derive(Debug, Clone, Default)]
pub struct SchemaCache {
    /// All schema names (MySQL: databases).
    pub schemas: Vec<String>,
    /// Schemas whose tables are offered without a qualifier.
    pub defaults: Vec<String>,
    /// Loaded schemas: table -> info.
    pub tables: BTreeMap<String, BTreeMap<String, TableInfo>>,
}

/// 0: prefix match, 1: subsequence match, None: no match. Case-insensitive.
fn match_class(prefix: &str, label: &str) -> Option<u8> {
    let p = prefix.to_lowercase();
    let l = label.to_lowercase();
    if l.starts_with(&p) {
        return Some(0);
    }
    let mut rest = l.chars();
    p.chars().all(|c| rest.any(|x| x == c)).then_some(1)
}

/// Keeps the items matching `prefix` (without a leading quote), sorted for display,
/// without duplicate (label, kind, detail).
pub fn rank(prefix: &str, items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    let prefix = prefix.trim_start_matches(['"', '`']);
    let mut v: Vec<(u8, CompletionItem)> = items
        .into_iter()
        .filter_map(|it| match_class(prefix, &it.label).map(|m| (m, it)))
        .collect();
    v.sort_by(|(ma, a), (mb, b)| {
        (a.group, *ma, a.label.to_lowercase(), a.kind, &a.detail).cmp(&(
            b.group,
            *mb,
            b.label.to_lowercase(),
            b.kind,
            &b.detail,
        ))
    });
    v.dedup_by(|(_, a), (_, b)| a.label == b.label && a.kind == b.kind && a.detail == b.detail);
    v.into_iter().map(|(_, it)| it).collect()
}

/// Adds items from another source (LSP) to a shown list and re-ranks it. An added item is
/// dropped when one with the same label (case-insensitive) and kind is there already; a
/// view counts as a table (the LSP does not tell them apart).
pub fn merge(
    prefix: &str,
    shown: Vec<CompletionItem>,
    more: Vec<CompletionItem>,
) -> Vec<CompletionItem> {
    let key = |i: &CompletionItem| {
        let kind = if i.kind == ItemKind::View {
            ItemKind::Table
        } else {
            i.kind
        };
        (i.label.to_lowercase(), kind)
    };
    let mut seen: std::collections::BTreeSet<_> = shown.iter().map(key).collect();
    let more = more.into_iter().filter(|i| seen.insert(key(i)));
    rank(prefix, shown.into_iter().chain(more).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, group: u8) -> CompletionItem {
        CompletionItem {
            label: label.into(),
            kind: ItemKind::Column,
            detail: None,
            insert_text: label.into(),
            group,
        }
    }

    fn labels(v: &[CompletionItem]) -> Vec<&str> {
        v.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn ranking() {
        let items = vec![
            item("customer_id", 0),
            item("id", 0),
            item("is_deleted", 0),
            item("ID_X", 1),
            item("width", 0),
            item("name", 0),
        ];
        // group, then prefix before subsequence, then alphabetical; case-insensitive.
        assert_eq!(
            labels(&rank("id", items.clone())),
            ["id", "customer_id", "is_deleted", "width", "ID_X"]
        );
        assert_eq!(labels(&rank("", items.clone())).len(), 6);
        assert_eq!(labels(&rank("\"Na", items.clone())), ["name"]);
        assert!(rank("zz", items).is_empty());
    }

    #[test]
    fn merge_dedups() {
        let shown = rank("n", vec![item("name", 0)]);
        let lsp = |label: &str, kind| CompletionItem {
            kind,
            detail: Some("from lsp".into()),
            ..item(label, 4)
        };
        let shown = merge("n", shown, vec![]);
        let mut view = item("nv", 0);
        view.kind = ItemKind::View;
        let merged = merge(
            "n",
            [shown, vec![view]].concat(),
            vec![
                lsp("NAME", ItemKind::Column),
                lsp("name", ItemKind::Keyword),
                lsp("nv", ItemKind::Table),
                lsp("note", ItemKind::Column),
                lsp("note", ItemKind::Column),
                lsp("x", ItemKind::Column),
            ],
        );
        let got: Vec<_> = merged.iter().map(|i| (i.label.as_str(), i.kind)).collect();
        assert_eq!(
            got,
            [
                ("name", ItemKind::Column),
                ("nv", ItemKind::View),
                ("name", ItemKind::Keyword),
                ("note", ItemKind::Column),
            ]
        );
    }
}
