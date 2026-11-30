use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use db_xctr::completion::lsp::{self, Sqls};
use db_xctr::completion::{self, CompletionItem, SchemaCache, TableInfo, builtin};
use db_xctr::config::{self, ConnectionConfig, DbKind};
use db_xctr::db::{self, Driver, NodePath, QueryResult, SchemaNode, edit, readonly};
use db_xctr::secrets::{self, OsKeyring, Secrets};
use db_xctr::{export, format, history};
use ratatui::{
    DefaultTerminal,
    crossterm::event::{
        self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    widgets::ListState,
};
use ratatui_textarea::{CursorMove, TextArea};
use tokio::sync::mpsc;

use crate::form::{self, Form};
use crate::line_edit::LineEdit;
use crate::ui::{
    self,
    grid::Grid,
    tree::{Load, Tree},
};

const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// How often the status bar's elapsed time is redrawn while a query runs.
const TICK: Duration = Duration::from_millis(200);

/// Everything the event loop reacts to. Background tasks send their results over the
/// same channel; `generation` tells results of an old connection apart.
pub enum AppMsg {
    Input(Event),
    Connected {
        generation: u64,
        index: usize,
        result: Result<Arc<dyn Driver>, String>,
    },
    Children {
        generation: u64,
        path: Load,
        result: Result<Vec<SchemaNode>, String>,
    },
    /// A connection to another database of the open connection, for browsing it.
    DbConnected {
        generation: u64,
        database: String,
        result: Result<Arc<dyn Driver>, String>,
    },
    Query {
        generation: u64,
        /// For the history.
        sql: String,
        connection: String,
        result: Result<QueryResult, String>,
        elapsed: Duration,
        /// `Active::database` when it ran.
        database: Option<String>,
        /// The table behind the rows, for editing; Err: why they cannot be edited.
        source: Result<edit::Target, String>,
    },
    /// Password from the keyring for connection `name`; `Ok(None)`: none saved.
    KeyringLookup {
        name: String,
        result: Result<Option<String>, String>,
    },
    /// A keyring write or delete finished; `done` is shown on success.
    Keyring {
        done: Option<String>,
        result: Result<(), String>,
    },
    /// Result of the form's "Test connection" number `seq`.
    TestConnection {
        seq: u64,
        result: Result<(), String>,
    },
    /// Tables and columns of one schema for the completion cache.
    SchemaTables {
        generation: u64,
        /// The current database when the load started.
        database: Option<String>,
        schema: String,
        result: Result<BTreeMap<String, TableInfo>, String>,
    },
    /// `sqls` started (or not) for a connection.
    LspStarted {
        generation: u64,
        /// `App::lsp_epoch` of the start; only the latest start counts.
        epoch: u64,
        result: Result<Arc<Sqls>, String>,
    },
    /// LSP answer to completion request `seq`.
    LspCompletion {
        generation: u64,
        seq: u64,
        result: Result<Vec<CompletionItem>, String>,
    },
    /// Redraw only (elapsed time of a running query).
    Tick,
    /// Shown in the status bar.
    Error(String),
}

/// What the Results panel shows.
pub enum Outcome {
    Rows(Grid),
    Affected(u64),
    Error(String),
}

pub struct Results {
    pub outcome: Outcome,
    pub elapsed: Duration,
    /// Where the rows came from, for `c`; Err: why its cells cannot be edited.
    pub source: Result<RowSource, String>,
}

/// The table and session a result was read from.
pub struct RowSource {
    pub generation: u64,
    pub database: Option<String>,
    pub target: edit::Target,
}

/// `c` in Results: the new value of one cell.
pub struct EditPopup {
    pub text: TextArea<'static>,
    /// `schema.table.column`
    pub title: String,
    pub original: Option<String>,
    pub row: usize,
    pub col: usize,
}

pub const EDIT_HINT: &str =
    "Ctrl-S/Ctrl-Enter/F5: save · Ctrl-N: save NULL · Enter: new line · Esc: cancel";

/// A cell edit sent through `run_sql`; its `AppMsg::Query` updates the cell in place.
struct PendingEdit {
    sql: String,
    value: Option<String>,
    /// Comes back when the database refuses the UPDATE, with what was typed.
    popup: EditPopup,
}

/// An adjustable panel border, an index into `App::splits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    /// Left column width.
    Width,
    /// Connections height in the left column.
    Left,
    /// Editor height on the right side.
    Right,
}

impl Split {
    /// Smallest size of the first and of the second panel, in cells.
    pub fn mins(self) -> (u16, u16) {
        match self {
            Split::Width => (16, 20),
            Split::Left | Split::Right => (3, 3),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    Connections,
    Schema,
    Editor,
    Results,
}

impl Panel {
    /// Order used by number keys (1-4) and Tab.
    pub const ALL: [Panel; 4] = [
        Panel::Connections,
        Panel::Schema,
        Panel::Editor,
        Panel::Results,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Panel::Connections => "Connections",
            Panel::Schema => "Schema",
            Panel::Editor => "Editor",
            Panel::Results => "Results",
        }
    }

    fn index(self) -> usize {
        Panel::ALL.iter().position(|&p| p == self).unwrap()
    }

    pub fn next(self) -> Panel {
        Panel::ALL[(self.index() + 1) % Panel::ALL.len()]
    }

    pub fn prev(self) -> Panel {
        Panel::ALL[(self.index() + Panel::ALL.len() - 1) % Panel::ALL.len()]
    }
}

/// The open connection. Clone `driver` into a task to call it.
pub struct Active {
    pub index: usize,
    /// Runs the editor's queries and fills the completion cache: the connection to
    /// `database`.
    pub driver: Arc<dyn Driver>,
    /// Postgres: the current database. MySQL: `None` (one connection, no database level).
    pub database: Option<String>,
    /// Postgres: a connection per database opened in the tree, the current one included;
    /// `None` while it is being opened. All are dropped (closed) with `Active`.
    pub dbs: BTreeMap<String, Option<Arc<dyn Driver>>>,
}

#[derive(Default)]
pub enum Status {
    #[default]
    None,
    Info(String),
    /// Shown until the next key press or click.
    Error(String),
}

pub struct PasswordPrompt {
    pub index: usize,
    pub input: LineEdit,
    /// Store the password in the keyring once the connect succeeds.
    pub save: bool,
}

/// Buttons of the small popups, in drawing order.
pub const PROMPT_BUTTONS: [&str; 2] = ["[ Connect ]", "[ Cancel ]"];
pub const CONFIRM_BUTTONS: [&str; 2] = ["[ Yes (y) ]", "[ No (n) ]"];
pub const EXPORT_BUTTONS: [&str; 2] = ["[ Export ]", "[ Cancel ]"];

/// A statement waiting for an answer before it runs: destructive (`readonly::destructive`)
/// on a writable connection, or any write on a production one.
pub struct ConfirmRun {
    pub sql: String,
    pub why: &'static str,
    pub connection: String,
    /// Destructive on production: the connection name typed so far; y and the Yes button do
    /// not run it, only the exact name and Enter. `None`: a y/n question.
    pub typed: Option<LineEdit>,
}

/// `ConfirmRun::why` for a statement on production that is not read-only nor destructive.
pub const PROD_WRITE: &str = "write statement";

/// F2: past statements, newest first, filtered as you type.
pub struct HistoryPopup {
    pub filter: LineEdit,
    /// Indexes into `App::history` that match `filter`, newest first.
    pub matches: Vec<usize>,
    pub selected: usize,
    pub offset: usize,
    /// Visible list rows at the last draw.
    pub rows: usize,
}

/// Enter in Results: the whole cell value; JSON and XML also pretty-printed, `f` toggles.
pub struct CellPopup {
    pub raw: String,
    /// "json" or "xml" and the formatted text.
    pub formatted: Option<(&'static str, String)>,
    pub show_raw: bool,
    /// "Cell", or "Error" / "Message" for the status message (F1).
    pub title: &'static str,
    pub scroll: u16,
}

impl CellPopup {
    /// What is on screen: "json", "xml" or "raw", and the text.
    pub fn shown(&self) -> (&'static str, &str) {
        match &self.formatted {
            Some((kind, text)) if !self.show_raw => (kind, text),
            _ => ("raw", &self.raw),
        }
    }
}

/// `e` in Results: where to write the CSV.
pub struct ExportPrompt {
    pub path: LineEdit,
    /// The file exists and the next Enter overwrites it.
    pub confirm: bool,
    pub error: Option<String>,
}

/// Rows of the completion popup when it is not clipped.
pub const COMPLETION_ROWS: usize = 8;

/// The completion list under the editor cursor.
pub struct CompletionPopup {
    /// Char index in `editor_text` where the replaced prefix starts.
    pub start: usize,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    pub offset: usize,
    /// Screen rectangle and visible rows from the last draw, for the mouse and scrolling.
    pub area: Option<Rect>,
    pub rows: usize,
    /// Opened with Ctrl-Space: Enter accepts even when nothing is typed.
    pub asked: bool,
}

struct Click {
    at: Instant,
    panel: Panel,
    row: usize,
    toggled: bool,
}

pub struct App {
    pub focus: Panel,
    pub show_help: bool,
    pub quit: bool,
    /// Panel rectangles from the last draw, for mouse hit-testing.
    pub panel_areas: Vec<(Panel, Rect)>,
    /// Size of the first panel of each `Split` as a share of both; `None`: the default.
    /// This session only.
    pub splits: [Option<f32>; 3],
    /// The border being dragged with the mouse.
    dragging: Option<Split>,
    tx: mpsc::UnboundedSender<AppMsg>,
    pub config_path: Option<PathBuf>,
    pub connections: Vec<ConnectionConfig>,
    pub conn_list: ListState,
    /// Collapsed connection groups, by name. This session only; all start expanded.
    pub collapsed: BTreeSet<String>,
    pub active: Option<Active>,
    pub connecting: Option<usize>,
    /// Bumped on every connect and disconnect.
    generation: u64,
    /// Password of the open connection, for its connections to other databases. Memory
    /// only; never shown, saved or logged.
    password: String,
    /// Database to make current once its connection is open (Enter on it).
    switch_to: Option<String>,
    pub tree: Tree,
    pub status: Status,
    pub password_prompt: Option<PasswordPrompt>,
    /// Status bar width at the last draw; longer errors are shown in a popup.
    pub status_width: u16,
    last_click: Option<Click>,
    /// SQL editor. Text: `editor.lines()`, cursor: `editor.cursor()` (row, char column),
    /// insert at the cursor: `editor.insert_str(..)`.
    pub editor: TextArea<'static>,
    /// Editor clipboard for Ctrl-C/X/V. Not the crate's yank buffer: word deletes fill that.
    clipboard: String,
    /// Edits the crate records as two undo steps (delete, then insert), as text hashes
    /// (before, between, after); undo and redo step over the state between.
    undo_joins: Vec<(u64, u64, u64)>,
    /// Start time of the running query; one at a time.
    pub running: Option<Instant>,
    /// Last query result, kept while the next one runs.
    pub results: Option<Results>,
    /// Full value of a result cell in a popup.
    pub cell_popup: Option<CellPopup>,
    pub edit_popup: Option<EditPopup>,
    pending_edit: Option<PendingEdit>,
    /// Text for the clipboard; the event loop sends it as OSC 52 and clears it.
    pub copy: Option<String>,
    /// Schema names and loaded tables for completion; refreshed with the tree root.
    pub cache: SchemaCache,
    /// Schemas whose tables are being loaded into `cache`.
    cache_loading: BTreeSet<String>,
    /// Reopen completion when a schema load finishes (it was asked for with nothing to show).
    completion_wanted: bool,
    pub completion: Option<CompletionPopup>,
    /// Id of the last LSP completion request, bumped per request. Only the answer for
    /// `lsp_pending` is merged into the list (`completion::merge`), older ones are dropped.
    completion_seq: u64,
    lsp_pending: Option<LspPending>,
    /// `sqls` for the open connection, when it is installed and started.
    pub lsp: Option<Arc<Sqls>>,
    /// Failed LSP requests in a row; at `LSP_MAX_FAILURES` the LSP is stopped.
    lsp_failures: u32,
    /// Bumped on every `sqls` start; `lsp_starting` until the latest one has answered.
    lsp_epoch: u64,
    lsp_starting: bool,
    /// The `sqls` program, if found (`DBXCTR_SQLS` or PATH).
    pub sqls: Option<PathBuf>,
    /// OS keyring; a fake in tests.
    pub secrets: Arc<dyn Secrets>,
    /// The "keyring unavailable" note was shown; it is shown once.
    keyring_warned: bool,
    /// (connection name, password) to store in the keyring when the connect succeeds.
    save_after_connect: Option<(String, String)>,
    pub form: Option<Form>,
    form_seq: u64,
    /// Connection index waiting for y/n before it is deleted.
    pub confirm_delete: Option<usize>,
    pub confirm_run: Option<ConfirmRun>,
    /// F8: destructive statements run without `confirm_run`. Never saved, so every start is safe.
    pub unsafe_mode: bool,
    /// Query history, oldest first, and its file (none: not saved, as in tests).
    pub history: Vec<history::Entry>,
    pub history_path: Option<PathBuf>,
    pub history_popup: Option<HistoryPopup>,
    pub export: Option<ExportPrompt>,
    /// Rectangle of the open modal popup at the last draw, for the mouse.
    pub modal_area: Option<Rect>,
}

const LSP_MAX_FAILURES: u32 = 3;

/// The LSP completion request in flight and what it was asked about.
struct LspPending {
    seq: u64,
    start: usize,
    cursor: usize,
    text: String,
}

/// A row of the Connections panel. `conn_list` selects these rows, not connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnRow<'a> {
    Group(&'a str),
    /// Index into `App::connections`.
    Conn(usize),
}

/// The Connections panel rows, for drawing, keys and clicks: ungrouped connections first,
/// then each group (in order of its first connection) as a header and its connections,
/// all in file order. A group in `collapsed` shows its header only.
pub fn conn_rows<'a>(
    connections: &'a [ConnectionConfig],
    collapsed: &BTreeSet<String>,
) -> Vec<ConnRow<'a>> {
    let mut groups = vec![None];
    for c in connections {
        if !groups.contains(&c.group.as_deref()) {
            groups.push(c.group.as_deref());
        }
    }
    let mut rows = Vec::new();
    for g in groups {
        rows.extend(g.map(ConnRow::Group));
        if g.is_some_and(|g| collapsed.contains(g)) {
            continue;
        }
        rows.extend(
            (0..connections.len())
                .filter(|&i| connections[i].group.as_deref() == g)
                .map(ConnRow::Conn),
        );
    }
    rows
}

/// `DBXCTR_PASSWORD_<NAME>`: name uppercased, everything but ASCII letters and digits as `_`.
pub fn password_env(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("DBXCTR_PASSWORD_{name}")
}

impl App {
    pub fn new(tx: mpsc::UnboundedSender<AppMsg>) -> App {
        App {
            focus: Panel::default(),
            show_help: false,
            quit: false,
            panel_areas: Vec::new(),
            splits: [None; 3],
            dragging: None,
            tx,
            config_path: None,
            connections: Vec::new(),
            conn_list: ListState::default(),
            collapsed: BTreeSet::new(),
            active: None,
            connecting: None,
            generation: 0,
            password: String::new(),
            switch_to: None,
            tree: Tree::default(),
            status: Status::None,
            password_prompt: None,
            status_width: 0,
            last_click: None,
            editor: {
                let mut e = TextArea::default();
                e.set_cursor_line_style(ratatui::style::Style::new());
                e.set_placeholder_text(
                    "Type SQL here. F5 or Ctrl-R runs the statement under the cursor.",
                );
                e
            },
            clipboard: String::new(),
            undo_joins: Vec::new(),
            running: None,
            results: None,
            cell_popup: None,
            edit_popup: None,
            pending_edit: None,
            copy: None,
            cache: SchemaCache::default(),
            cache_loading: BTreeSet::new(),
            completion_wanted: false,
            completion: None,
            completion_seq: 0,
            lsp_pending: None,
            lsp: None,
            lsp_failures: 0,
            lsp_epoch: 0,
            lsp_starting: false,
            sqls: lsp::find(),
            secrets: Arc::new(OsKeyring),
            keyring_warned: false,
            save_after_connect: None,
            form: None,
            form_seq: 0,
            confirm_delete: None,
            confirm_run: None,
            unsafe_mode: false,
            history: Vec::new(),
            history_path: None,
            history_popup: None,
            export: None,
            modal_area: None,
        }
    }

    /// A popup that takes all keys is open.
    fn modal_open(&self) -> bool {
        self.password_prompt.is_some()
            || self.form.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_run.is_some()
            || self.history_popup.is_some()
            || self.export.is_some()
            || self.edit_popup.is_some()
    }

    /// Runs a keyring call off the UI thread (it may block on D-Bus or an unlock prompt).
    fn keyring<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn Secrets) -> Result<T, String> + Send + 'static,
        msg: impl FnOnce(Result<T, String>) -> AppMsg + Send + 'static,
    ) {
        let s = self.secrets.clone();
        self.spawn(async move {
            let r = tokio::task::spawn_blocking(move || call(s.as_ref()))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            msg(r)
        });
    }

    /// Shown once per run: the keyring failed, so passwords come from the prompt.
    fn keyring_note(&mut self, e: &str) {
        if !self.keyring_warned {
            self.keyring_warned = true;
            self.status = Status::Info(format!(
                "keyring unavailable · passwords are not saved, enter them at the prompt ({e})"
            ));
        }
    }

    pub fn db_kind(&self) -> DbKind {
        self.active
            .as_ref()
            .map_or(DbKind::Postgres, |a| self.connections[a.index].kind)
    }

    /// Char index of the editor cursor in `editor_text`.
    pub fn cursor_offset(&self) -> usize {
        let c = self.editor.cursor();
        self.editor_offset((c.0, c.1))
    }

    /// Recomputes the completion list. `open`: show it if there is something to show (else
    /// only an open list is updated). Without `forced` it only shows while an identifier is
    /// typed or right after a `.`, and not when the typed word is the only suggestion.
    pub fn update_completion(&mut self, open: bool, forced: bool) {
        self.completion_wanted = false;
        // An LSP answer on the way stays wanted: it is checked against text and cursor.
        if !open && self.completion.is_none() {
            return;
        }
        self.lsp_pending = None;
        let text = self.editor_text();
        let cursor = self.cursor_offset();
        let c = builtin::complete(
            &completion::Request {
                text: &text,
                cursor,
                kind: self.db_kind(),
            },
            &self.cache,
        );
        if let Some(schema) = c.missing_schema {
            self.load_schema_tables(schema.clone());
            self.completion_wanted = self.cache_loading.contains(&schema);
        }
        let prefix: String = text.chars().skip(c.start).take(cursor - c.start).collect();
        let prefix = prefix.trim_start_matches(['"', '`']);
        let after_dot = c.start > 0 && text.chars().nth(c.start - 1) == Some('.');
        let only_itself = c.items.iter().all(|i| i.label.eq_ignore_ascii_case(prefix));
        // Group 0 columns: column context with the statement's tables (or after a dot).
        let columns = c
            .items
            .first()
            .is_some_and(|i| i.kind == completion::ItemKind::Column && i.group == 0);
        let context = !prefix.is_empty() || after_dot || (open && columns);
        if forced || context {
            self.request_lsp(text, cursor, c.start);
        }
        let show = forced || (!only_itself && context);
        if c.items.is_empty() || !show {
            self.completion = None;
            if forced && !self.completion_wanted && self.lsp_pending.is_none() {
                self.status = Status::Info("no completions here".into());
            }
            return;
        }
        self.completion_wanted = false;
        self.completion = Some(CompletionPopup {
            start: c.start,
            items: c.items,
            selected: 0,
            offset: 0,
            area: None,
            rows: COMPLETION_ROWS,
            asked: forced,
        });
    }

    /// Asks the LSP (if any) for the same completion; the answer arrives as
    /// `AppMsg::LspCompletion` and is merged by `lsp_merge`.
    fn request_lsp(&mut self, text: String, cursor: usize, start: usize) {
        let Some(lsp) = &self.lsp else {
            return;
        };
        self.completion_seq += 1;
        let (seq, generation) = (self.completion_seq, self.generation);
        let reply = lsp.complete(&text, cursor);
        self.lsp_pending = Some(LspPending {
            seq,
            start,
            cursor,
            text,
        });
        self.spawn(async move {
            let result = reply.await.map_err(|e| format!("{e:#}"));
            AppMsg::LspCompletion {
                generation,
                seq,
                result,
            }
        });
    }

    /// Adds LSP items to the list if they answer the current request and the text and
    /// cursor are unchanged; opens the list if the built-in source had nothing.
    fn lsp_merge(&mut self, seq: u64, items: Vec<CompletionItem>) {
        let Some(p) = self.lsp_pending.take_if(|p| p.seq == seq) else {
            return;
        };
        if self.focus != Panel::Editor
            || self.cursor_offset() != p.cursor
            || self.editor_text() != p.text
        {
            return;
        }
        let prefix: String = p
            .text
            .chars()
            .skip(p.start)
            .take(p.cursor - p.start)
            .collect();
        let prefix = prefix.trim_start_matches(['"', '`']);
        match &mut self.completion {
            Some(c) => {
                let selected = c.items.get(c.selected).cloned();
                c.items = completion::merge(prefix, std::mem::take(&mut c.items), items);
                c.selected = selected
                    .and_then(|s| c.items.iter().position(|i| *i == s))
                    .unwrap_or(0);
                self.completion_move(0);
            }
            None => {
                let items = completion::merge(prefix, Vec::new(), items);
                if items.iter().all(|i| i.label.eq_ignore_ascii_case(prefix)) {
                    return;
                }
                self.completion = Some(CompletionPopup {
                    start: p.start,
                    items,
                    selected: 0,
                    offset: 0,
                    area: None,
                    rows: COMPLETION_ROWS,
                    asked: false,
                });
            }
        }
    }

    fn close_completion(&mut self) {
        self.completion = None;
        self.lsp_pending = None;
    }

    /// The typed prefix that accepting replaces (chars `start..cursor`, on the cursor line).
    fn completion_typed(&self, p: &CompletionPopup) -> Option<String> {
        let (row, col) = (self.editor.cursor().0, self.editor.cursor().1);
        let n = self.cursor_offset().saturating_sub(p.start);
        let line = &self.editor.lines()[row];
        (n <= col).then(|| line.chars().skip(col - n).take(n).collect())
    }

    /// True when Enter has nothing to complete: the typed word already equals the selected
    /// item's insert text, or nothing is typed and no item was picked in a list that opened
    /// by itself after a space or comma (it must not eat the newline).
    fn typed_is_selected(&self) -> bool {
        let Some(p) = &self.completion else {
            return false;
        };
        let typed = self.completion_typed(p);
        p.items.get(p.selected).zip(typed).is_some_and(|(i, t)| {
            i.insert_text.eq_ignore_ascii_case(&t) || (t.is_empty() && p.selected == 0 && !p.asked)
        })
    }

    /// Ghost text: what accepting the selected item adds after the cursor (its insert text
    /// minus the typed prefix, compared case-insensitively), up to a line break. None when
    /// accepting would rewrite the prefix, or when text follows the cursor on its line.
    pub fn completion_ghost(&self) -> Option<String> {
        let p = self.completion.as_ref()?;
        let item = p.items.get(p.selected)?;
        let (row, col) = (self.editor.cursor().0, self.editor.cursor().1);
        if !self.editor.lines()[row]
            .chars()
            .skip(col)
            .all(char::is_whitespace)
        {
            return None;
        }
        let mut rest = item.insert_text.chars();
        let extends = self.completion_typed(p)?.chars().all(|t| {
            rest.next()
                .is_some_and(|i| i.to_lowercase().eq(t.to_lowercase()))
        });
        let ghost: String = rest.take_while(|&c| c != '\n').collect();
        (extends && !ghost.is_empty()).then_some(ghost)
    }

    /// Replaces the typed prefix with item `index` and closes the list.
    pub fn accept_completion(&mut self, index: usize) {
        self.lsp_pending = None;
        let Some(p) = self.completion.take() else {
            return;
        };
        let Some(item) = p.items.get(index) else {
            return;
        };
        let (row, col) = (self.editor.cursor().0, self.editor.cursor().1);
        let n = self.cursor_offset().saturating_sub(p.start);
        if n > col {
            return; // the prefix starts on an earlier line; never produced by the engine
        }
        self.editor.cancel_selection();
        self.editor
            .move_cursor(CursorMove::Jump(row as u16, (col - n) as u16));
        self.editor.delete_str(n);
        self.editor.insert_str(&item.insert_text);
    }

    fn completion_move(&mut self, delta: isize) {
        let Some(p) = &mut self.completion else {
            return;
        };
        p.selected = p
            .selected
            .saturating_add_signed(delta)
            .min(p.items.len() - 1);
        let rows = p.rows.max(1);
        p.offset = p
            .offset
            .min(p.selected)
            .max((p.selected + 1).saturating_sub(rows));
    }

    /// Keys for an open completion list. False: not a list key, the editor gets it.
    fn completion_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Up if plain => self.completion_move(-1),
            KeyCode::Down if plain => self.completion_move(1),
            KeyCode::Char('p') if ctrl => self.completion_move(-1),
            KeyCode::Char('n') if ctrl => self.completion_move(1),
            KeyCode::PageUp => self.completion_move(-(COMPLETION_ROWS as isize)),
            KeyCode::PageDown => self.completion_move(COMPLETION_ROWS as isize),
            // Nothing to replace: Enter is a newline.
            KeyCode::Enter if plain && self.typed_is_selected() => {
                self.close_completion();
                return false;
            }
            KeyCode::Enter | KeyCode::Tab if plain => {
                let i = self.completion.as_ref().map_or(0, |p| p.selected);
                self.accept_completion(i);
            }
            KeyCode::Esc => self.close_completion(),
            _ => return false,
        }
        true
    }

    /// Mouse on the completion list: click accepts, wheel scrolls. False: not on the list.
    fn completion_mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) -> bool {
        let Some(p) = &mut self.completion else {
            return false;
        };
        let Some(area) = p.area.filter(|a| a.contains(Position { x, y })) else {
            return false;
        };
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let row = y.saturating_sub(area.y + 1) as usize;
                if y > area.y && row < p.rows {
                    let i = p.offset + row;
                    self.accept_completion(i);
                }
            }
            MouseEventKind::ScrollUp => p.offset = p.offset.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                p.offset = (p.offset + 1).min(p.items.len().saturating_sub(p.rows));
            }
            _ => {}
        }
        true
    }

    /// Loads one schema's tables into the cache in the background, unless there is no
    /// connection or it is already loaded or loading.
    fn load_schema_tables(&mut self, schema: String) {
        let Some(active) = &self.active else {
            return;
        };
        if self.cache.tables.contains_key(&schema) || !self.cache_loading.insert(schema.clone()) {
            return;
        }
        let driver = active.driver.clone();
        let database = active.database.clone();
        let generation = self.generation;
        self.spawn(async move {
            let load = async {
                let views: BTreeSet<String> = driver
                    .list_children(&NodePath::Schema(schema.clone()))
                    .await?
                    .into_iter()
                    .filter_map(|n| match n {
                        SchemaNode::Table { name, view: true } => Some(name),
                        _ => None,
                    })
                    .collect();
                let columns = driver.schema_columns(&schema).await?;
                anyhow::Ok(
                    columns
                        .into_iter()
                        .map(|(t, columns)| {
                            let view = views.contains(&t);
                            (t, TableInfo { view, columns })
                        })
                        .collect(),
                )
            };
            let result = load.await.map_err(|e| format!("{e:#}"));
            AppMsg::SchemaTables {
                generation,
                database,
                schema,
                result,
            }
        });
    }

    /// New schema names: forget loaded tables and load the default schemas again.
    fn reset_cache(&mut self, schemas: Vec<String>) {
        let defaults = match self.active.as_ref().map(|a| &self.connections[a.index]) {
            Some(c) if c.kind == DbKind::Mysql => c.database.iter().cloned().collect(),
            Some(_) => vec!["public".to_string()],
            None => Vec::new(),
        };
        self.cache = SchemaCache {
            schemas,
            defaults: defaults.clone(),
            tables: BTreeMap::new(),
        };
        self.cache_loading.clear();
        for d in defaults {
            self.load_schema_tables(d);
        }
    }

    /// The editor content, lines joined with `\n`.
    pub fn editor_text(&self) -> String {
        self.editor.lines().join("\n")
    }

    /// Char index in `editor_text` of a (row, column) editor position.
    fn editor_offset(&self, (row, col): (usize, usize)) -> usize {
        let lines = self.editor.lines();
        lines[..row]
            .iter()
            .map(|l| l.chars().count() + 1)
            .sum::<usize>()
            + col
    }

    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.editor.selection_range()?;
        let (a, b) = (self.editor_offset(a), self.editor_offset(b));
        Some(self.editor_text().chars().skip(a).take(b - a).collect())
    }

    /// The selection if there is one, else the statement under the cursor.
    pub fn sql_to_run(&self) -> Option<String> {
        if let Some(sel) = self.selected_text().filter(|s| !s.trim().is_empty()) {
            return Some(sel);
        }
        let cursor = self.editor.cursor();
        readonly::statement_at(
            &self.editor_text(),
            self.editor_offset((cursor.0, cursor.1)),
            self.db_kind(),
        )
    }

    /// On a writable connection a destructive statement asks first, unless in unsafe mode.
    /// On a writable production connection unsafe mode does not count, a destructive
    /// statement needs the connection name typed, and any other write asks y/n.
    /// Read-only connections reject writes in the driver as before, and a running query
    /// blocks it in `execute`.
    fn run_editor(&mut self) {
        let Some(sql) = self.sql_to_run() else {
            self.status = Status::Info("nothing to run".into());
            return;
        };
        self.run_sql(sql);
    }

    /// The decision point for every statement the user runs, from the editor or a cell edit.
    fn run_sql(&mut self, sql: String) {
        let writable = self
            .active
            .as_ref()
            .map(|a| &self.connections[a.index])
            .filter(|c| !c.read_only && self.running.is_none());
        let Some(c) = writable else {
            return self.execute(sql);
        };
        let prod = c.is_production();
        let (why, typed) = match readonly::destructive(&sql, c.kind) {
            Some(why) if prod => (why, Some(LineEdit::default())),
            Some(why) if !self.unsafe_mode => (why, None),
            None if prod && readonly::check(&sql, c.kind).is_err() => (PROD_WRITE, None),
            _ => return self.execute(sql),
        };
        self.confirm_run = Some(ConfirmRun {
            sql,
            why,
            connection: c.name.clone(),
            typed,
        });
    }

    fn confirm_run_answer(&mut self, run: bool) {
        let Some(c) = self.confirm_run.take() else {
            return;
        };
        // Typed confirmation: only the exact connection name runs it.
        let run = run && c.typed.as_ref().is_none_or(|t| t.text == c.connection);
        if run {
            self.execute(c.sql);
        } else {
            self.pending_edit = None;
            self.status = Status::Info(format!("{}: statement not run", c.why));
        }
    }

    /// Runs `sql` on the open connection; the result arrives as `AppMsg::Query`.
    pub fn execute(&mut self, sql: String) {
        let Some(active) = &self.active else {
            self.status = Status::Error("not connected".into());
            return;
        };
        if self.running.is_some() {
            self.status = Status::Info("a query is already running".into());
            return;
        }
        let driver = active.driver.clone();
        let c = &self.connections[active.index];
        let connection = c.name.clone();
        let database = active.database.clone();
        // Read-only: never editable, so no metadata queries.
        let select = if c.read_only {
            Err("read-only connection".to_string())
        } else {
            edit::parse_select(c.kind, &sql)
        };
        let kind = c.kind;
        let generation = self.generation;
        let tx = self.tx.clone();
        let start = Instant::now();
        self.running = Some(start);
        self.status = Status::None;
        self.spawn(async move {
            let result = {
                let exec = driver.execute(&sql, db::DEFAULT_ROW_LIMIT);
                tokio::pin!(exec);
                let mut tick = tokio::time::interval_at((start + TICK).into(), TICK);
                loop {
                    tokio::select! {
                        r = &mut exec => break r,
                        _ = tick.tick() => { let _ = tx.send(AppMsg::Tick); }
                    }
                }
            };
            let elapsed = start.elapsed();
            // In the same task, so nothing (a SET search_path, a USE) runs in between and
            // an unqualified table name resolves as it did for the query.
            let source = match (&result, select) {
                (Ok(QueryResult::Rows { columns, .. }), Ok(s)) => {
                    match edit::load_table(driver.as_ref(), &s).await {
                        Ok(table) => edit::target(kind, &s, &table, columns),
                        Err(e) => Err(e),
                    }
                }
                (_, Err(e)) => Err(e),
                _ => Err("no result rows".into()),
            };
            AppMsg::Query {
                generation,
                sql,
                connection,
                result: result.map_err(|e| format!("{e:#}")),
                elapsed,
                database,
                source,
            }
        });
    }

    fn cancel_query(&mut self) {
        let Some(active) = self.active.as_ref().filter(|_| self.running.is_some()) else {
            return;
        };
        let driver = active.driver.clone();
        self.spawn(async move {
            match driver.cancel().await {
                Ok(()) => AppMsg::Tick,
                Err(e) => AppMsg::Error(format!("cancel failed: {e:#}")),
            }
        });
    }

    /// `s` in the schema tree: appends a SELECT for the selected table or view and runs it.
    fn select_table(&mut self) {
        let (Some(active), Some((db, schema, table))) = (&self.active, self.tree.selected_table())
        else {
            return;
        };
        // Queries go to the current database only.
        if let Some(db) = db.filter(|d| active.database.as_ref() != Some(d)) {
            self.status =
                Status::Info(format!("{table} is in database {db} · Enter on {db} first"));
            return;
        }
        let kind = self.connections[active.index].kind;
        let sql = format!(
            "SELECT * FROM {}.{} LIMIT 100;",
            db::quote_ident(kind, &schema),
            db::quote_ident(kind, &table)
        );
        self.editor.cancel_selection();
        self.editor.move_cursor(CursorMove::Bottom);
        self.editor.move_cursor(CursorMove::End);
        if !self.editor.lines().last().is_some_and(|l| l.is_empty()) {
            self.editor.insert_newline();
        }
        self.editor.insert_str(&sql);
        self.run_editor();
    }

    pub fn load_config(&mut self) {
        let loaded = config::default_path().and_then(|p| {
            self.config_path = Some(p.clone());
            config::load(&p)
        });
        match loaded {
            Ok(c) => self.connections = c,
            Err(e) => self.status = Status::Error(format!("{e:#}")),
        }
        self.conn_list.select(None);
        self.conn_move(0); // the first connection row
        let loaded = history::default_path().and_then(|p| {
            self.history_path = Some(p.clone());
            history::load(&p)
        });
        match loaded {
            Ok(h) => self.history = h,
            Err(e) => self.status = Status::Error(format!("history: {e:#}")),
        }
    }

    /// Appends an executed statement to the history (and its file, if any).
    fn record(&mut self, sql: String, connection: String, ok: bool, elapsed: Duration) {
        let entry = history::Entry {
            ts: history::timestamp(),
            connection,
            sql,
            ok,
            ms: elapsed.as_millis() as u64,
        };
        match &self.history_path {
            Some(p) => {
                if let Err(e) = history::append(p, &mut self.history, entry) {
                    self.status = Status::Error(format!("history: {e:#}"));
                }
            }
            None => {
                self.history.push(entry);
                let old = self.history.len().saturating_sub(history::CAP);
                self.history.drain(..old);
            }
        }
    }

    /// Runs `task` on the runtime and feeds its message back into the event loop.
    fn spawn(&self, task: impl Future<Output = AppMsg> + Send + 'static) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(task.await);
        });
    }

    /// Loads tree children in the background. A database without a connection gets one
    /// first; its root loads when that is open.
    fn load_children(&mut self, path: Load) {
        let Some(active) = &mut self.active else {
            return;
        };
        let driver = match &path {
            Load::Node { db: Some(db), .. } => match active.dbs.get(db) {
                Some(Some(d)) => d.clone(),
                Some(None) => return,
                None => {
                    active.dbs.insert(db.clone(), None);
                    let mut config = self.connections[active.index].clone();
                    config.database = Some(db.clone());
                    return self.open_database(config);
                }
            },
            _ => active.driver.clone(),
        };
        // With a database configured, the root shows only that one.
        let configured = self.connections[active.index].database.clone();
        let generation = self.generation;
        self.spawn(async move {
            let result = match &path {
                Load::Databases => match configured {
                    Some(d) => Ok(vec![d]),
                    None => driver.list_databases().await,
                }
                .map(|v| {
                    v.into_iter()
                        .map(|name| SchemaNode::Database { name })
                        .collect()
                }),
                Load::Node { path, .. } => driver.list_children(path).await,
            };
            AppMsg::Children {
                generation,
                path,
                result: result.map_err(|e| format!("{e:#}")),
            }
        });
    }

    /// Opens a browsing connection to `config.database`, with the settings (read-only
    /// included) and password of the open connection.
    fn open_database(&self, config: ConnectionConfig) {
        let password = self.password.clone();
        let generation = self.generation;
        self.spawn(async move {
            let result = db::connect(&config, &password)
                .await
                .map(Arc::from)
                .map_err(|e| format!("{e:#}"));
            AppMsg::DbConnected {
                generation,
                database: config.database.unwrap_or_default(),
                result,
            }
        });
    }

    /// Enter on a database that is not current: makes it current once its connection is
    /// open, and expands it.
    fn switch_database(&mut self, db: String) {
        if self.running.is_some() {
            self.status = Status::Info("a query is running · switch database when it ends".into());
            return;
        }
        if let Some(p) = self.tree.open_database(&db) {
            self.load_children(p);
        }
        let open = self
            .active
            .as_ref()
            .is_some_and(|a| matches!(a.dbs.get(&db), Some(Some(_))));
        if open {
            self.use_database(db);
        } else {
            self.switch_to = Some(db);
        }
    }

    /// Makes the open connection to `db` the one for queries, the completion cache and sqls.
    fn use_database(&mut self, db: String) {
        if self.running.is_some() {
            self.status = Status::Info("a query is running · switch database when it ends".into());
            return;
        }
        let Some(active) = &mut self.active else {
            return;
        };
        let Some(Some(driver)) = active.dbs.get(&db) else {
            return;
        };
        active.driver = driver.clone();
        active.database = Some(db.clone());
        let mut config = self.connections[active.index].clone();
        config.database = Some(db.clone());
        self.status = Status::Info(format!("using database {db}"));
        self.close_completion();
        // Schema names now if the tree has them, else when its root arrives.
        let names = self.tree.loaded_names(&Load::root(Some(db)));
        self.reset_cache(names.unwrap_or_default());
        if self.lsp.is_some() || self.lsp_starting {
            self.stop_lsp();
            let password = self.password.clone();
            self.start_lsp(&config, &password);
        }
    }

    pub fn panel_at(&self, x: u16, y: u16) -> Option<Panel> {
        self.panel_areas
            .iter()
            .find(|(_, r)| r.contains(Position { x, y }))
            .map(|&(p, _)| p)
    }

    /// List row under the pointer in the Connections or Schema panel.
    pub fn row_at(&self, panel: Panel, x: u16, y: u16) -> Option<usize> {
        let area = self.panel_areas.iter().find(|(p, _)| *p == panel)?.1;
        let (offset, len) = match panel {
            Panel::Connections => (
                self.conn_list.offset(),
                conn_rows(&self.connections, &self.collapsed).len(),
            ),
            Panel::Schema => (self.tree.offset, self.tree.rows().len()),
            _ => return None,
        };
        ui::row_at(area, offset, len, x, y)
    }

    fn area(&self, panel: Panel) -> Option<Rect> {
        self.panel_areas
            .iter()
            .find(|(p, _)| *p == panel)
            .map(|&(_, r)| r)
    }

    /// (first panel's size, both panels' size) along `s` at the last draw, if `s` can move
    /// there: both panels fit their minimum.
    fn split_size(&self, s: Split) -> Option<(u16, u16)> {
        let c = self.area(Panel::Connections)?;
        let e = self.area(Panel::Editor)?;
        let (first, second) = match s {
            Split::Width => (c.width, e.width),
            Split::Left => (c.height, self.area(Panel::Schema)?.height),
            Split::Right => (e.height, self.area(Panel::Results)?.height),
        };
        let (a, b) = s.mins();
        (first + second >= a + b).then_some((first, first + second))
    }

    /// Makes the first panel of `s` `size` cells, clamped to the limits.
    fn set_split(&mut self, s: Split, size: i32) {
        let Some((_, total)) = self.split_size(s) else {
            return;
        };
        let (a, b) = s.mins();
        let size = size.clamp(a as i32, (total - b) as i32);
        self.splits[s as usize] = Some(size as f32 / total as f32);
    }

    /// F6/F7 (one row) and Shift-F6/F7 (two columns): moves a split by `delta` cells.
    fn nudge_split(&mut self, s: Split, delta: i32) {
        let Some((first, total)) = self.split_size(s) else {
            return;
        };
        // From the ratio, not the last draw: several keys may come before the next draw.
        let now = self.splits[s as usize].map_or(first as f32, |r| (r * total as f32).round());
        self.set_split(s, now as i32 + delta);
    }

    /// The split whose divider is at (x, y): the bottom border of Connections and of Editor,
    /// the right border of the left column. Titles on the top borders stay clickable.
    fn divider_at(&self, x: u16, y: u16) -> Option<Split> {
        let c = self.area(Panel::Connections)?;
        let s = self.area(Panel::Schema)?;
        let e = self.area(Panel::Editor)?;
        let hit = if x + 1 == c.right() && (c.y..s.bottom()).contains(&y) {
            Split::Width
        } else if y + 1 == c.bottom() && (c.x..c.right()).contains(&x) {
            Split::Left
        } else if y + 1 == e.bottom() && (e.x..e.right()).contains(&x) {
            Split::Right
        } else {
            return None;
        };
        self.split_size(hit).map(|_| hit)
    }

    /// Moves the dragged divider to (x, y).
    fn drag_split(&mut self, x: u16, y: u16) {
        let Some(s) = self.dragging else { return };
        let start = match s {
            Split::Width => self.area(Panel::Connections).map(|r| (r.x, x)),
            Split::Left => self.area(Panel::Connections).map(|r| (r.y, y)),
            Split::Right => self.area(Panel::Editor).map(|r| (r.y, y)),
        };
        if let Some((from, at)) = start {
            self.set_split(s, at as i32 - from as i32 + 1);
        }
    }

    pub fn handle(&mut self, msg: AppMsg) {
        // Every statement goes into the history, also when its connection is gone.
        if let AppMsg::Query {
            sql,
            connection,
            result,
            elapsed,
            ..
        } = &msg
        {
            self.record(sql.clone(), connection.clone(), result.is_ok(), *elapsed);
        }
        match msg {
            AppMsg::Input(ev) => self.handle_input(ev),
            AppMsg::Connected {
                generation,
                index,
                result,
            } if generation == self.generation => {
                self.connecting = None;
                let name = self.connections[index].name.clone();
                let save = self.save_after_connect.take();
                match result {
                    Ok(driver) => {
                        self.status = Status::Info(format!("connected to {name}"));
                        let c = &self.connections[index];
                        // Postgres: the root lists databases; the session's is current.
                        let database = (c.kind == DbKind::Postgres).then(|| {
                            c.database
                                .clone()
                                .unwrap_or_else(|| db::postgres::DEFAULT_DATABASE.into())
                        });
                        self.tree.db_level = database.is_some();
                        self.active = Some(Active {
                            index,
                            dbs: database
                                .iter()
                                .map(|d| (d.clone(), Some(driver.clone())))
                                .collect(),
                            driver,
                            database,
                        });
                        if let Some(p) = self.tree.refresh() {
                            self.load_children(p);
                        }
                        if let Some((account, password)) = save {
                            let done = format!("connected to {name} · password saved in keyring");
                            self.keyring(
                                move |s| s.set(&account, &password),
                                |result| AppMsg::Keyring {
                                    done: Some(done),
                                    result,
                                },
                            );
                        }
                    }
                    Err(e) => {
                        self.status = Status::Error(format!("{name}: {e}"));
                        self.password.clear();
                        self.stop_lsp();
                    }
                }
            }
            AppMsg::KeyringLookup { name, result } => {
                let index = self.connections.iter().position(|c| c.name == name);
                // The user moved on (another popup) or the connection is gone.
                let Some(index) = index.filter(|_| !self.modal_open()) else {
                    return;
                };
                match result {
                    Ok(Some(password)) => self.connect(index, password),
                    Ok(None) => self.prompt_password(index),
                    Err(e) => {
                        self.prompt_password(index);
                        self.keyring_note(&e);
                    }
                }
            }
            AppMsg::Keyring { done, result } => match result {
                Ok(()) => {
                    if let Some(d) = done {
                        self.status = Status::Info(d);
                    }
                }
                Err(e) => self.keyring_note(&e),
            },
            AppMsg::TestConnection { seq, result } => {
                if let Some(f) = self.form.as_mut().filter(|f| f.test_seq == Some(seq)) {
                    f.test_seq = None;
                    f.message = Some(match result {
                        Ok(()) => (false, "connection OK".into()),
                        Err(e) => (true, e),
                    });
                }
            }
            AppMsg::Children {
                generation,
                path,
                result,
            } if generation == self.generation => match result {
                Ok(items) => {
                    let current = self.active.as_ref().and_then(|a| a.database.clone());
                    if path == Load::root(current.clone()) {
                        let names = items
                            .iter()
                            .filter_map(|n| match n {
                                SchemaNode::Schema { name } => Some(name.clone()),
                                _ => None,
                            })
                            .collect();
                        self.reset_cache(names);
                    }
                    for p in self.tree.loaded(&path, Some(items)) {
                        self.load_children(p);
                    }
                    // The current database opens by itself, as the schemas did before.
                    if path == Load::Databases
                        && let Some(p) = current.and_then(|d| self.tree.open_database(&d))
                    {
                        self.load_children(p);
                    }
                }
                Err(e) => {
                    self.tree.loaded(&path, None);
                    self.status = Status::Error(e);
                }
            },
            AppMsg::DbConnected {
                generation,
                database,
                result,
            } if generation == self.generation => {
                let Some(active) = &mut self.active else {
                    return;
                };
                let switch = self.switch_to.take_if(|d| *d == database).is_some();
                match result {
                    Ok(driver) => {
                        active.dbs.insert(database.clone(), Some(driver));
                        self.load_children(Load::root(Some(database.clone())));
                        if switch {
                            self.use_database(database);
                        }
                    }
                    Err(e) => {
                        active.dbs.remove(&database);
                        self.tree.loaded(&Load::root(Some(database.clone())), None);
                        self.status = Status::Error(format!("{database}: {e}"));
                    }
                }
            }
            AppMsg::Query {
                generation,
                sql,
                result,
                elapsed,
                database,
                source,
                ..
            } if generation == self.generation => {
                self.running = None;
                if let Some(p) = self.pending_edit.take().filter(|p| p.sql == sql) {
                    return self.edit_done(p, result);
                }
                let source = source.map(|target| RowSource {
                    generation,
                    database,
                    target,
                });
                let outcome = match result {
                    Ok(QueryResult::Rows {
                        columns,
                        rows,
                        truncated,
                    }) => Outcome::Rows(Grid::new(columns, rows, truncated)),
                    Ok(QueryResult::Affected(n)) => Outcome::Affected(n),
                    Err(e) => {
                        self.status = Status::Error("query failed, see Results".into());
                        Outcome::Error(e)
                    }
                };
                self.results = Some(Results {
                    outcome,
                    elapsed,
                    source,
                });
            }
            AppMsg::SchemaTables {
                generation,
                database,
                schema,
                result,
            } if generation == self.generation
                && self.active.as_ref().is_some_and(|a| a.database == database) =>
            {
                self.cache_loading.remove(&schema);
                match result {
                    Ok(tables) => {
                        self.cache.tables.insert(schema, tables);
                        let wanted = self.completion_wanted && self.focus == Panel::Editor;
                        self.update_completion(wanted, false);
                    }
                    Err(e) => self.status = Status::Error(format!("completion: {e}")),
                }
            }
            AppMsg::LspStarted {
                generation,
                epoch,
                result,
            } => {
                let current = generation == self.generation
                    && self.lsp_starting
                    && epoch == self.lsp_epoch
                    && (self.active.is_some() || self.connecting.is_some());
                if current {
                    self.lsp_starting = false;
                }
                match result {
                    Ok(l) if current => {
                        self.lsp = Some(l);
                        self.lsp_failures = 0;
                    }
                    Ok(l) => {
                        tokio::spawn(async move { l.stop().await });
                    }
                    Err(e) if current => {
                        self.status = Status::Info(format!("{e} · built-in completion only"));
                    }
                    Err(_) => {}
                }
            }
            AppMsg::LspCompletion {
                generation,
                seq,
                result,
            } if generation == self.generation && self.lsp.is_some() => match result {
                Ok(items) => {
                    self.lsp_failures = 0;
                    self.lsp_merge(seq, items);
                }
                Err(_) => {
                    self.lsp_failures += 1;
                    let dead = self.lsp.as_ref().is_some_and(|l| l.is_closed());
                    if dead || self.lsp_failures >= LSP_MAX_FAILURES {
                        self.stop_lsp();
                        self.status = Status::Info(
                            "sqls stopped answering · built-in completion only".into(),
                        );
                    }
                }
            },
            AppMsg::Error(e) => self.status = Status::Error(e),
            // A result for a connection that is gone.
            AppMsg::Connected { .. }
            | AppMsg::Children { .. }
            | AppMsg::DbConnected { .. }
            | AppMsg::Query { .. }
            | AppMsg::SchemaTables { .. }
            | AppMsg::LspCompletion { .. } => {}
            AppMsg::Tick => {}
        }
    }

    fn handle_input(&mut self, ev: Event) {
        match ev {
            // Windows reports key release too; act on press only.
            Event::Key(key) if key.kind == KeyEventKind::Press => self.key(key),
            Event::Paste(s) if self.modal_open() => {
                if let Some(p) = &mut self.password_prompt {
                    p.input.insert(&s);
                } else if let Some(f) = &mut self.form {
                    f.paste(&s);
                } else if let Some(h) = &mut self.history_popup {
                    h.filter.insert(&s);
                    self.history_filter();
                } else if let Some(x) = &mut self.export {
                    x.path.insert(&s);
                    x.confirm = false;
                } else if let Some(ConfirmRun { typed: Some(t), .. }) = &mut self.confirm_run {
                    t.insert(&s);
                } else if let Some(p) = &mut self.edit_popup {
                    p.text
                        .insert_str(s.replace("\r\n", "\n").replace('\r', "\n"));
                }
            }
            Event::Paste(s) if self.focus == Panel::Editor => {
                self.edit(|e| e.insert_str(s.replace("\r\n", "\n").replace('\r', "\n")));
                self.update_completion(false, false);
            }
            Event::Mouse(m) if self.modal_open() => self.modal_mouse(m.kind, m.column, m.row),
            Event::Mouse(m) => {
                if self.completion_mouse(m.kind, m.column, m.row) {
                    return;
                }
                if matches!(m.kind, MouseEventKind::Down(_)) {
                    self.close_completion();
                }
                let shift = m.modifiers.contains(KeyModifiers::SHIFT);
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.cell_popup = None;
                        self.dragging = None;
                        if !self.dismiss_error() {
                            self.dragging = self.divider_at(m.column, m.row);
                            if self.dragging.is_none() {
                                self.click(m.column, m.row);
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) if self.dragging.is_some() => {
                        self.drag_split(m.column, m.row);
                    }
                    MouseEventKind::Up(_) => self.dragging = None,
                    MouseEventKind::Drag(MouseButton::Left) if self.focus == Panel::Editor => {
                        if let Some((row, col)) = self.editor_pos(m.column, m.row) {
                            if !self.editor.is_selecting() {
                                self.editor.start_selection();
                            }
                            self.editor.move_cursor(CursorMove::Jump(row, col));
                        }
                    }
                    MouseEventKind::ScrollUp => self.wheel(m.column, m.row, -1, shift),
                    MouseEventKind::ScrollDown => self.wheel(m.column, m.row, 1, shift),
                    MouseEventKind::ScrollLeft => self.wheel(m.column, m.row, -1, true),
                    MouseEventKind::ScrollRight => self.wheel(m.column, m.row, 1, true),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Order: quit and cancel, popups, run, then the editor (it gets plain characters before
    /// the global shortcuts), then global keys, then the focused panel.
    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('q') if ctrl => {
                self.quit = true;
                return;
            }
            KeyCode::Char('c') if ctrl => {
                if self.running.is_some() {
                    self.cancel_query();
                } else if self.close_topmost_popup() {
                } else if self.focus != Panel::Editor {
                    self.quit = true;
                } else if let Some(text) = self.selected_text() {
                    self.clipboard = text.clone();
                    self.set_copy(text);
                } else {
                    self.status = Status::Info("nothing selected · Ctrl-Q quits".into());
                }
                return;
            }
            _ => {}
        }
        if key.code == KeyCode::F(1) && self.show_message() {
            return;
        }
        // The error popup is drawn on top of everything, so it takes the key first.
        if self.dismiss_error() {
            return;
        }
        // Drawn over a modal popup when F1 opened it there.
        if self.cell_popup.is_some() {
            self.popup_key(key.code);
            return;
        }
        if self.password_prompt.is_some() {
            self.prompt_key(key);
            return;
        }
        if let Some(i) = self.confirm_delete {
            match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.delete_connection(i),
                KeyCode::Char('n' | 'N') | KeyCode::Esc => self.confirm_delete = None,
                _ => {}
            }
            return;
        }
        if let Some(ConfirmRun { typed: Some(t), .. }) = &mut self.confirm_run {
            // Same line editing as the other prompts; Enter runs only on the exact name.
            match key.code {
                KeyCode::Enter => self.confirm_run_answer(true),
                KeyCode::Esc => self.confirm_run_answer(false),
                _ => {
                    t.key(key);
                }
            }
            return;
        }
        if self.confirm_run.is_some() {
            // Enter cancels: the safe answer is the default.
            match key.code {
                KeyCode::Char('y' | 'Y') => self.confirm_run_answer(true),
                KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Enter => {
                    self.confirm_run_answer(false)
                }
                _ => {}
            }
            return;
        }
        if let Some(f) = &mut self.form {
            let action = f.key(key);
            self.form_action(action);
            return;
        }
        if self.history_popup.is_some() {
            self.history_key(key);
            return;
        }
        if self.export.is_some() {
            self.export_key(key);
            return;
        }
        if self.edit_popup.is_some() {
            self.edit_key(key);
            return;
        }
        // F6/F7: focused panel shorter/taller; with Shift (F18/F19 on some terminals): the
        // left column narrower/wider. Shift-Alt-arrows: the border moves the way the arrow
        // points; Up/Down the one between the focused panel and the other of its column,
        // Left/Right the one between the columns.
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let shift_alt = shift && key.modifiers.contains(KeyModifiers::ALT);
        let nudge = match key.code {
            KeyCode::F(6) if shift => Some((Split::Width, -2)),
            KeyCode::F(7) if shift => Some((Split::Width, 2)),
            KeyCode::F(18) => Some((Split::Width, -2)),
            KeyCode::F(19) => Some((Split::Width, 2)),
            KeyCode::Left if shift_alt => Some((Split::Width, -2)),
            KeyCode::Right if shift_alt => Some((Split::Width, 2)),
            code @ (KeyCode::Up | KeyCode::Down) if shift_alt => {
                let down = if code == KeyCode::Down { 1 } else { -1 };
                Some(match self.focus {
                    Panel::Connections | Panel::Schema => (Split::Left, down),
                    Panel::Editor | Panel::Results => (Split::Right, down),
                })
            }
            KeyCode::F(n @ (6 | 7)) => {
                let taller = if n == 7 { 1 } else { -1 };
                Some(match self.focus {
                    Panel::Connections => (Split::Left, taller),
                    Panel::Schema => (Split::Left, -taller),
                    Panel::Editor => (Split::Right, taller),
                    Panel::Results => (Split::Right, -taller),
                })
            }
            _ => None,
        };
        if let Some((s, delta)) = nudge {
            if !self.show_help {
                self.nudge_split(s, delta);
            }
            return;
        }
        if key.code == KeyCode::F(2) {
            self.open_history();
            return;
        }
        if key.code == KeyCode::F(8) {
            self.unsafe_mode = !self.unsafe_mode;
            let prod = self
                .active
                .as_ref()
                .is_some_and(|a| self.connections[a.index].is_production());
            self.status = Status::Info(
                match (self.unsafe_mode, prod) {
                    (true, true) => "unsafe mode: no effect on production, it still asks",
                    (true, false) => "unsafe mode: destructive statements run without asking",
                    (false, _) => "safe mode: destructive statements ask first",
                }
                .into(),
            );
            return;
        }
        let run = match key.code {
            KeyCode::F(5) => true,
            KeyCode::Char('r') | KeyCode::Enter => ctrl,
            _ => false,
        };
        if run {
            self.close_completion();
            self.run_editor();
            return;
        }
        if self.focus == Panel::Editor {
            if self.completion.is_some() && self.completion_key(key) {
                return;
            }
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                // Ctrl-N too: some terminals send nothing for Ctrl-Space. Down still moves.
                KeyCode::Char(' ' | 'n') if ctrl => self.update_completion(true, true),
                KeyCode::Esc if self.show_help => self.show_help = false,
                KeyCode::Esc => self.focus = Panel::Results,
                code => {
                    let ident = matches!(code, KeyCode::Char(c) if !ctrl && !alt
                        && (c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '`')));
                    let edit = !ctrl
                        && !alt
                        && matches!(
                            code,
                            KeyCode::Char(_)
                                | KeyCode::Backspace
                                | KeyCode::Delete
                                | KeyCode::Enter
                        );
                    self.editor_key(key);
                    // A space, comma or deletion may open the list at an empty prefix only
                    // (columns, see update_completion); not inside a word.
                    let at = self.cursor_offset();
                    let in_word =
                        at > 0
                            && self.editor_text().chars().nth(at - 1).is_some_and(|c| {
                                c.is_alphanumeric() || matches!(c, '_' | '"' | '`')
                            });
                    self.update_completion(ident || (edit && !in_word), false);
                }
            }
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Esc if self.show_help => self.show_help = false,
            KeyCode::Char(c @ '1'..='4') => {
                self.focus = Panel::ALL[c as usize - '1' as usize];
            }
            KeyCode::Tab => self.focus = self.focus.next(),
            KeyCode::BackTab => self.focus = self.focus.prev(),
            code => self.panel_key(code),
        }
    }

    /// Editor keys, mapped like an ordinary (VS Code style) editor. Not the crate's `input`:
    /// its Emacs keys (Ctrl-A/D/H/K/U/V/Y...) mean other things here.
    fn editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let e = &mut self.editor;
        match key.code {
            KeyCode::Home | KeyCode::End if ctrl => {
                if !shift {
                    e.cancel_selection();
                } else if !e.is_selecting() {
                    e.start_selection();
                }
                let to = if key.code == KeyCode::Home {
                    0
                } else {
                    u16::MAX
                };
                e.move_cursor(CursorMove::Jump(to, to));
            }
            KeyCode::Up | KeyCode::Down if alt => self.move_rows(key.code == KeyCode::Up),
            // The crate's own moves: arrows, Ctrl-arrows by word, Home/End, PgUp/PgDn;
            // Shift extends the selection.
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
                if !alt =>
            {
                if !shift {
                    e.cancel_selection();
                }
                e.input(key);
            }
            // Ctrl-H: what many terminals send for Ctrl-Backspace.
            KeyCode::Backspace if ctrl || alt => _ = e.delete_word(),
            KeyCode::Char('h' | 'w') if ctrl => _ = e.delete_word(),
            KeyCode::Delete if ctrl || alt => _ = e.delete_next_word(),
            KeyCode::Char('d') if alt && !ctrl => _ = e.delete_next_word(),
            KeyCode::Backspace => _ = e.delete_char(),
            KeyCode::Delete => _ = e.delete_next_char(),
            KeyCode::Char('a') if ctrl => e.select_all(),
            KeyCode::Char('x') if ctrl => {
                if let Some(text) = self.selected_text() {
                    self.editor.cut();
                    self.clipboard = text.clone();
                    self.set_copy(text);
                }
            }
            KeyCode::Char('v') if ctrl => {
                let text = self.clipboard.clone();
                self.edit(|e| e.insert_str(text));
            }
            KeyCode::Char('Z') if ctrl => self.undo(true),
            KeyCode::Char('z') if ctrl => self.undo(shift),
            KeyCode::Char('y') if ctrl => self.undo(true),
            // Ctrl-/ arrives as Ctrl-_ or Ctrl-7 from many terminals.
            KeyCode::Char('/' | '_' | '7') if ctrl => self.toggle_comment(),
            KeyCode::Char('d') if ctrl => self.duplicate_rows(),
            // Ctrl-K too: most terminals cannot send Ctrl-Shift-K.
            KeyCode::Char('k' | 'K') if ctrl => self.delete_rows(),
            KeyCode::Tab
                if self
                    .editor
                    .selection_range()
                    .is_some_and(|(a, b)| a.0 != b.0) =>
            {
                let indent = self.editor.indent();
                self.map_rows(|l| format!("{indent}{l}"));
            }
            KeyCode::Tab => self.edit(|e| e.insert_tab()),
            KeyCode::BackTab => {
                let tab = self.editor.tab_length() as usize;
                self.map_rows(|l| {
                    let spaces = l.len() - l.trim_start_matches(' ').len();
                    let n = if l.starts_with('\t') {
                        1
                    } else {
                        spaces.min(tab)
                    };
                    l[n..].to_string()
                });
            }
            // Keeps the indentation of the line it splits.
            KeyCode::Enter => self.edit(|e| {
                let (row, col) = (e.cursor().0, e.cursor().1);
                let indent: String = e.lines()[row]
                    .chars()
                    .take(col)
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                e.insert_str(format!("\n{indent}"))
            }),
            // Ctrl+Alt: AltGr on Windows (e.g. '@' or '{' on many layouts).
            KeyCode::Char(c) if ctrl == alt => self.edit(|e| {
                e.insert_char(c);
                true
            }),
            _ => {}
        }
    }

    fn text_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        self.editor.lines().hash(&mut h);
        h.finish()
    }

    /// An edit that replaces the selection, if any, as one undo step.
    fn edit(&mut self, f: impl FnOnce(&mut TextArea<'static>) -> bool) {
        if self.editor.selection_range().is_none() {
            f(&mut self.editor);
            return;
        }
        let before = self.text_hash();
        self.editor.delete_str(0); // deletes the selection
        let between = self.text_hash();
        if f(&mut self.editor) {
            // shortcut: keeps the last 100 joins, older ones undo in two steps.
            if self.undo_joins.len() >= 100 {
                self.undo_joins.remove(0);
            }
            self.undo_joins.push((before, between, self.text_hash()));
        }
    }

    fn undo(&mut self, redo: bool) {
        loop {
            let from = self.text_hash();
            let done = if redo {
                self.editor.redo()
            } else {
                self.editor.undo()
            };
            let to = self.text_hash();
            let joined = self.undo_joins.iter().any(|&(b, m, a)| {
                if redo {
                    (b, m) == (from, to)
                } else {
                    (m, a) == (to, from)
                }
            });
            if !done || !joined {
                return;
            }
        }
    }

    /// Rows the selection touches (not the last one if it ends at column 0), else the
    /// cursor row.
    fn selected_rows(&self) -> (usize, usize) {
        match self.editor.selection_range() {
            Some(((r0, _), (r1, 0))) if r1 > r0 => (r0, r1 - 1),
            Some(((r0, _), (r1, _))) => (r0, r1),
            None => (self.editor.cursor().0, self.editor.cursor().0),
        }
    }

    /// Replaces rows `r0..=r1` with `new` as one undo step. The cursor and the selection's
    /// other end move `shift` rows; with no shift and as many rows they keep their place in
    /// the edited text.
    fn replace_rows(&mut self, r0: usize, r1: usize, new: Vec<String>, shift: isize) {
        let old_len: Vec<usize> = self
            .editor
            .lines()
            .iter()
            .map(|l| l.chars().count())
            .collect();
        let cursor = (self.editor.cursor().0, self.editor.cursor().1);
        let anchor = self
            .editor
            .selection_range()
            .map(|(a, b)| if b == cursor { a } else { b });
        let in_place = shift == 0 && new.len() == r1 + 1 - r0;
        let e = &mut self.editor;
        e.cancel_selection();
        e.move_cursor(CursorMove::Jump(r0 as u16, 0));
        e.start_selection();
        e.move_cursor(CursorMove::Jump(r1 as u16, u16::MAX));
        self.edit(|e| e.insert_str(new.join("\n")));
        let e = &mut self.editor;
        let place = |(r, c): (usize, usize)| {
            let row = r.saturating_add_signed(shift);
            let col = match e.lines().get(row) {
                Some(l) if in_place => (c + l.chars().count()).saturating_sub(old_len[r]),
                _ => c,
            };
            CursorMove::Jump(row as u16, col as u16)
        };
        let (cursor, anchor) = (place(cursor), anchor.map(place));
        if let Some(anchor) = anchor {
            e.move_cursor(anchor);
            e.start_selection();
        }
        e.move_cursor(cursor);
    }

    /// Rewrites each selected row (or the cursor row) with `f`.
    fn map_rows(&mut self, f: impl Fn(&str) -> String) {
        let (r0, r1) = self.selected_rows();
        let new = self.editor.lines()[r0..=r1].iter().map(|l| f(l)).collect();
        self.replace_rows(r0, r1, new, 0);
    }

    /// `-- ` line comments on or off for the selected rows; blank rows are left alone.
    fn toggle_comment(&mut self) {
        let (r0, r1) = self.selected_rows();
        let rows = &self.editor.lines()[r0..=r1];
        let mut code = rows.iter().filter(|l| !l.trim().is_empty()).peekable();
        let off = code.peek().is_some() && code.all(|l| l.trim_start().starts_with("--"));
        self.map_rows(|l| {
            let rest = l.trim_start();
            if rest.is_empty() {
                l.to_string()
            } else if off {
                let rest = rest.strip_prefix("-- ").unwrap_or(&rest[2..]);
                format!("{}{rest}", &l[..l.len() - l.trim_start().len()])
            } else {
                format!("-- {l}")
            }
        });
    }

    fn duplicate_rows(&mut self) {
        let (r0, r1) = self.selected_rows();
        let rows = &self.editor.lines()[r0..=r1];
        let new = [rows, rows].concat();
        self.replace_rows(r0, r1, new, (r1 + 1 - r0) as isize);
    }

    /// Alt-Up/Down: swaps the selected rows with the row above or below.
    fn move_rows(&mut self, up: bool) {
        let (r0, r1) = self.selected_rows();
        let lines = self.editor.lines();
        if (up && r0 == 0) || (!up && r1 + 1 >= lines.len()) {
            return;
        }
        let (a, b) = if up { (r0 - 1, r1) } else { (r0, r1 + 1) };
        let mut new = lines[a..=b].to_vec();
        if up {
            new.rotate_left(1);
        } else {
            new.rotate_right(1);
        }
        self.replace_rows(a, b, new, if up { -1 } else { 1 });
    }

    fn delete_rows(&mut self) {
        let (r0, r1) = self.selected_rows();
        let lines = self.editor.lines();
        let col = self.editor.cursor().1 as u16;
        // Takes the row after (or before) along, so the line break goes too.
        if r1 + 1 < lines.len() {
            let next = lines[r1 + 1].clone();
            self.replace_rows(r0, r1 + 1, vec![next], 0);
        } else if r0 > 0 {
            let prev = lines[r0 - 1].clone();
            self.replace_rows(r0 - 1, r1, vec![prev], 0);
        } else {
            self.replace_rows(r0, r1, vec![String::new()], 0);
        }
        self.editor.cancel_selection();
        let row = r0.min(self.editor.lines().len() - 1) as u16;
        self.editor.move_cursor(CursorMove::Jump(row, col));
    }

    /// Closes the popup that is drawn on top (same order as `ui::draw`). False if none is open.
    fn close_topmost_popup(&mut self) -> bool {
        if self.dismiss_error() || self.cell_popup.take().is_some() {
            return true;
        }
        if self.confirm_run.is_some() {
            self.confirm_run_answer(false);
            return true;
        }
        if self.password_prompt.take().is_some()
            || self.confirm_delete.take().is_some()
            || self.form.take().is_some()
            || self.history_popup.take().is_some()
            || self.export.take().is_some()
            || self.edit_popup.take().is_some()
        {
            return true;
        }
        std::mem::take(&mut self.show_help)
    }

    fn popup_key(&mut self, code: KeyCode) {
        let Some(p) = &mut self.cell_popup else {
            return;
        };
        let scroll = &mut p.scroll;
        match code {
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
            KeyCode::PageDown => *scroll = scroll.saturating_add(10),
            KeyCode::Char('f') if p.formatted.is_some() => {
                p.show_raw = !p.show_raw;
                p.scroll = 0;
            }
            KeyCode::Char('y') => match p.shown() {
                ("raw", _) if p.title == "Cell" => self.copy_cell(),
                (_, text) => {
                    let text = text.to_string();
                    self.set_copy(text);
                }
            },
            _ => self.cell_popup = None,
        }
    }

    fn grid(&mut self) -> Option<&mut Grid> {
        match &mut self.results {
            Some(Results {
                outcome: Outcome::Rows(g),
                ..
            }) => Some(g),
            _ => None,
        }
    }

    fn copy_cell(&mut self) {
        if let Some(v) = self.grid().and_then(|g| g.cell().cloned()) {
            self.set_copy(v.unwrap_or_default());
        }
    }

    fn set_copy(&mut self, text: String) {
        self.status = Status::Info(format!("copied {} chars", text.chars().count()));
        self.copy = Some(text);
    }

    fn results_key(&mut self, code: KeyCode) {
        if code == KeyCode::Esc {
            self.cancel_query();
            return;
        }
        if code == KeyCode::Char('c') {
            return self.start_edit();
        }
        let Some(g) = self.grid() else { return };
        let page = g.height.max(1) as isize;
        match code {
            KeyCode::Up | KeyCode::Char('k') => g.move_by(-1, 0),
            KeyCode::Down | KeyCode::Char('j') => g.move_by(1, 0),
            KeyCode::Left | KeyCode::Char('h') => g.move_by(0, -1),
            KeyCode::Right | KeyCode::Char('l') => g.move_by(0, 1),
            KeyCode::PageUp => g.move_by(-page, 0),
            KeyCode::PageDown => g.move_by(page, 0),
            KeyCode::Home => g.select(g.row, 0),
            KeyCode::End => g.select(g.row, usize::MAX),
            KeyCode::Char('g') => g.select(0, g.col),
            KeyCode::Char('G') => g.select(usize::MAX, g.col),
            KeyCode::Enter => {
                if let Some(v) = g.cell() {
                    self.cell_popup = Some(CellPopup {
                        formatted: v.as_deref().and_then(format::pretty),
                        raw: v.clone().unwrap_or_else(|| "NULL".into()),
                        show_raw: false,
                        title: "Cell",
                        scroll: 0,
                    });
                }
            }
            KeyCode::Char('y') => self.copy_cell(),
            KeyCode::Char('Y') => {
                let row = g.row_tsv();
                if !g.rows.is_empty() {
                    self.set_copy(row);
                }
            }
            _ => {}
        }
    }

    /// What an edit of the shown result needs, checked again on every use: a writable
    /// connection with nothing running, and rows from a table of this connection and database.
    fn edit_context(&self) -> Result<(DbKind, &edit::Target, &Grid), String> {
        let active = self.active.as_ref().ok_or("not connected")?;
        let conn = &self.connections[active.index];
        if conn.read_only {
            return Err("read-only connection".into());
        }
        if self.running.is_some() {
            return Err("a query is running".into());
        }
        let Some(Results {
            outcome: Outcome::Rows(g),
            source,
            ..
        }) = &self.results
        else {
            return Err("no result rows".into());
        };
        let s = source.as_ref().map_err(Clone::clone)?;
        if s.generation != self.generation {
            return Err("the result is from an earlier connection; rerun the query".into());
        }
        if s.database != active.database {
            let db = s.database.as_deref().unwrap_or("?");
            return Err(format!(
                "the result is from database {db}; make it current first"
            ));
        }
        Ok((conn.kind, &s.target, g))
    }

    /// `c` in Results: the edit popup for the selected cell, or why it cannot be edited.
    fn start_edit(&mut self) {
        let popup = self.edit_context().and_then(|(kind, t, g)| {
            let row = g.rows.get(g.row).ok_or("no row selected")?;
            // A dry run: the row's key must pin it down exactly before anything is typed.
            edit::update_sql(kind, t, row, g.col, row[g.col].as_deref())?;
            let original = row[g.col].clone();
            let lines = original.as_deref().unwrap_or("").split('\n');
            let mut text = TextArea::new(lines.map(String::from).collect());
            text.set_cursor_line_style(ratatui::style::Style::new());
            text.move_cursor(CursorMove::Bottom);
            text.move_cursor(CursorMove::End);
            Ok(EditPopup {
                text,
                title: format!("{}.{}.{}", t.schema, t.table, t.columns[g.col].name),
                original,
                row: g.row,
                col: g.col,
            })
        });
        match popup {
            Ok(p) => {
                self.show_help = false;
                self.edit_popup = Some(p);
            }
            Err(e) => self.status = Status::Info(format!("cannot edit this cell: {e}")),
        }
    }

    /// Keys of the edit popup; text keys as in the editor.
    fn edit_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.edit_popup = None;
                self.status = Status::Info("edit cancelled".into());
            }
            KeyCode::F(5) => self.save_edit(false),
            KeyCode::Char('s' | 'S') | KeyCode::Enter if ctrl => self.save_edit(false),
            KeyCode::Char('n' | 'N') if ctrl => self.save_edit(true),
            _ => {
                // The editor's key map works on `self.editor`: lend it the popup's text.
                let Some(p) = &mut self.edit_popup else {
                    return;
                };
                std::mem::swap(&mut self.editor, &mut p.text);
                self.editor_key(key);
                let p = self.edit_popup.as_mut().unwrap();
                std::mem::swap(&mut self.editor, &mut p.text);
            }
        }
    }

    /// Sends the UPDATE for the edit popup through `run_sql`, like a statement from the
    /// editor. An unchanged value sends nothing.
    fn save_edit(&mut self, null: bool) {
        let Some(p) = self.edit_popup.take() else {
            return;
        };
        let value = (!null).then(|| p.text.lines().join("\n"));
        // A NULL cell opens empty: empty is unchanged too.
        let unchanged = match (&p.original, &value) {
            (None, Some(v)) => v.is_empty(),
            (o, v) => o == v,
        };
        if unchanged {
            self.status = Status::Info("unchanged · nothing saved".into());
            return;
        }
        let sql = self.edit_context().and_then(|(kind, t, g)| {
            let row = g.rows.get(p.row).ok_or("the row is gone")?;
            edit::update_sql(kind, t, row, p.col, value.as_deref())
        });
        let sql = match sql {
            Ok(sql) => sql,
            Err(e) => {
                // Keeps the popup and what was typed.
                self.status = Status::Error(format!("cannot save: {e}"));
                self.edit_popup = Some(p);
                return;
            }
        };
        self.pending_edit = Some(PendingEdit {
            sql: sql.clone(),
            value,
            popup: p,
        });
        self.run_sql(sql);
        if self.running.is_none() && self.confirm_run.is_none() {
            self.pending_edit = None;
        }
    }

    /// The result of a cell edit: exactly one row changes the cell in place; anything else
    /// leaves the grid as it is. A database error reopens the edit popup with the typed text.
    fn edit_done(&mut self, p: PendingEdit, result: Result<QueryResult, String>) {
        let title = &p.popup.title;
        self.status = match result {
            Ok(QueryResult::Affected(1)) => match self.grid() {
                Some(g) => {
                    g.set(p.popup.row, p.popup.col, p.value);
                    Status::Info(format!("saved {title} · 1 row updated"))
                }
                None => Status::Info(format!("saved {title} · 1 row updated")),
            },
            Ok(QueryResult::Affected(0)) => {
                Status::Error("row not found — it changed or was deleted; rerun the query".into())
            }
            Ok(QueryResult::Affected(n)) => Status::Error(format!(
                "{n} rows were updated, not 1 · the grid is unchanged; rerun the query and check {title}"
            )),
            Ok(QueryResult::Rows { .. }) => {
                Status::Error("the UPDATE returned rows · the grid is unchanged".into())
            }
            Err(e) => {
                self.status = Status::Error(format!("not saved: {e}"));
                self.edit_popup = Some(p.popup);
                return;
            }
        };
    }

    /// F1: the status message in full, wrapped and scrollable in the cell popup. An error
    /// moves there (any key clears it anyway). In the connection form, its own message
    /// instead, which stays. False when there is no message.
    fn show_message(&mut self) -> bool {
        let form = self.form.as_ref().and_then(|f| f.message.clone());
        let (title, raw) = match std::mem::take(&mut self.status) {
            s if form.is_some() => {
                self.status = s;
                let (error, m) = form.unwrap();
                (if error { "Error" } else { "Message" }, m)
            }
            Status::Error(e) => ("Error", e),
            Status::Info(s) => {
                self.status = Status::Info(s.clone());
                ("Message", s)
            }
            Status::None => return false,
        };
        self.cell_popup = Some(CellPopup {
            raw,
            formatted: None,
            show_raw: false,
            title,
            scroll: 0,
        });
        true
    }

    /// Clears an error. True when it was shown as a popup: then the input only closes it.
    fn dismiss_error(&mut self) -> bool {
        let Status::Error(e) = &self.status else {
            return false;
        };
        let popup = ui::error_needs_popup(e, self.status_width);
        self.status = Status::None;
        popup
    }

    fn panel_key(&mut self, code: KeyCode) {
        match (self.focus, code) {
            (Panel::Connections, KeyCode::Up | KeyCode::Char('k')) => self.conn_move(-1),
            (Panel::Connections, KeyCode::Down | KeyCode::Char('j')) => self.conn_move(1),
            (Panel::Connections, KeyCode::Enter) => {
                if !self.fold_group(None) {
                    self.connect_selected();
                }
            }
            (Panel::Connections, KeyCode::Char(' ')) => {
                self.fold_group(None);
            }
            (Panel::Connections, KeyCode::Right) => {
                self.fold_group(Some(false));
            }
            // As in the schema tree: on a connection, Left goes to its group header.
            (Panel::Connections, KeyCode::Left) => {
                if !self.fold_group(Some(true))
                    && let Some(i) = self.selected_connection()
                    && let Some(g) = self.connections[i].group.as_deref()
                {
                    let rows = conn_rows(&self.connections, &self.collapsed);
                    let header = rows.iter().position(|&r| r == ConnRow::Group(g));
                    self.conn_list.select(header);
                }
            }
            (Panel::Connections, KeyCode::Char('d')) => self.disconnect(),
            (Panel::Connections, KeyCode::Char('a')) => self.form = Some(Form::new()),
            (Panel::Connections, KeyCode::Char('e')) => {
                if let Some(i) = self.selected_connection() {
                    self.form = Some(Form::edit(i, &self.connections[i]));
                }
            }
            (Panel::Connections, KeyCode::Char('x')) => {
                self.confirm_delete = self.selected_connection();
            }
            (Panel::Results, KeyCode::Char('e')) => self.open_export(),
            (Panel::Schema, KeyCode::Up | KeyCode::Char('k')) => self.tree.move_by(-1),
            (Panel::Schema, KeyCode::Down | KeyCode::Char('j')) => self.tree.move_by(1),
            (Panel::Schema, KeyCode::Left) => self.tree.collapse(),
            (Panel::Schema, KeyCode::Right) => {
                if let Some(p) = self.tree.expand() {
                    self.load_children(p);
                }
            }
            // On a database that is not current Enter switches to it; else open/close.
            (Panel::Schema, KeyCode::Enter) => match self.tree.selected_database() {
                Some(db) if self.active.as_ref().and_then(|a| a.database.as_ref()) != Some(&db) => {
                    self.switch_database(db)
                }
                _ => self.tree_toggle(),
            },
            (Panel::Schema, KeyCode::Char('r')) if self.active.is_some() => {
                if let Some(p) = self.tree.refresh() {
                    self.load_children(p);
                }
            }
            (Panel::Schema, KeyCode::Char('s')) => self.select_table(),
            (Panel::Results, code) => self.results_key(code),
            _ => {}
        }
    }

    fn tree_toggle(&mut self) {
        if let Some(p) = self.tree.toggle() {
            self.load_children(p);
        }
    }

    /// Moves the selection `delta` display rows (group headers included), clamped. With
    /// nothing selected it selects the first connection row, else the first row.
    fn conn_move(&mut self, delta: isize) {
        let rows = conn_rows(&self.connections, &self.collapsed);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let row = match self.conn_list.selected() {
            Some(s) => s.saturating_add_signed(delta).min(last),
            None => rows
                .iter()
                .position(|r| matches!(r, ConnRow::Conn(_)))
                .unwrap_or(0),
        };
        self.conn_list.select(Some(row));
    }

    fn selected_connection(&self) -> Option<usize> {
        match conn_rows(&self.connections, &self.collapsed).get(self.conn_list.selected()?) {
            Some(&ConnRow::Conn(i)) => Some(i),
            _ => None,
        }
    }

    /// Selects connection `i`, or its group header when the group is collapsed.
    fn select_connection(&mut self, i: usize) {
        let rows = conn_rows(&self.connections, &self.collapsed);
        let header = self.connections[i].group.as_deref().map(ConnRow::Group);
        let row = (rows.iter().position(|&r| r == ConnRow::Conn(i)))
            .or_else(|| rows.iter().position(|&r| Some(r) == header));
        self.conn_list.select(row);
    }

    /// On a group header: collapses it (`Some(true)`), expands it (`Some(false)`) or
    /// toggles it (`None`); the selection stays on the header. False if no header is
    /// selected.
    fn fold_group(&mut self, collapse: Option<bool>) -> bool {
        let rows = conn_rows(&self.connections, &self.collapsed);
        let Some(&ConnRow::Group(g)) = self.conn_list.selected().and_then(|s| rows.get(s)) else {
            return false;
        };
        let g = g.to_string();
        if collapse.unwrap_or(!self.collapsed.contains(&g)) {
            self.collapsed.insert(g);
        } else {
            self.collapsed.remove(&g);
        }
        true
    }

    /// Forgets collapsed groups that no longer exist, so a new group of the same name
    /// starts expanded.
    fn prune_collapsed(&mut self) {
        let connections = &self.connections;
        self.collapsed
            .retain(|g| connections.iter().any(|c| c.group.as_ref() == Some(g)));
    }

    /// Password from the env var, else the keyring (in the background), else the prompt.
    fn connect_selected(&mut self) {
        let Some(i) = self.selected_connection() else {
            return;
        };
        if self.active.as_ref().is_some_and(|a| a.index == i) {
            self.status = Status::Info("already connected · d: disconnect".into());
            return;
        }
        let name = self.connections[i].name.clone();
        match std::env::var(password_env(&name)) {
            Ok(password) => self.connect(i, password),
            Err(_) => {
                let account = name.clone();
                self.keyring(
                    move |s| s.get(&account),
                    |result| AppMsg::KeyringLookup { name, result },
                );
            }
        }
    }

    fn prompt_password(&mut self, index: usize) {
        self.password_prompt = Some(PasswordPrompt {
            index,
            input: LineEdit::default(),
            save: false,
        });
    }

    fn form_action(&mut self, action: form::Action) {
        match action {
            form::Action::None => {}
            form::Action::Cancel => self.form = None,
            form::Action::Save => self.save_form(),
            form::Action::Test => self.test_form(),
        }
    }

    /// Validates the form, writes connections.toml, then updates the keyring in the
    /// background. Errors stay in the form.
    fn save_form(&mut self) {
        let Some(f) = &mut self.form else { return };
        let config = match f.validate(&self.connections) {
            Ok(c) => c,
            Err(e) => {
                f.message = Some((true, e));
                return;
            }
        };
        let Some(path) = self.config_path.clone() else {
            f.message = Some((true, "no config file path".into()));
            return;
        };
        let mut connections = self.connections.clone();
        let index = match f.editing {
            Some(i) => {
                connections[i] = config.clone();
                i
            }
            None => {
                connections.push(config.clone());
                connections.len() - 1
            }
        };
        if let Err(e) = config::save(&path, &connections) {
            f.message = Some((true, format!("{e:#}")));
            return;
        }
        let f = self.form.take().unwrap();
        let busy = self.active.as_ref().map(|a| a.index).or(self.connecting);
        if f.editing.is_some() && busy == f.editing {
            self.disconnect();
        }
        let old = f.editing.map(|i| self.connections[i].name.clone());
        self.connections = connections;
        // The saved row must be visible.
        if let Some(g) = &config.group {
            self.collapsed.remove(g);
        }
        self.prune_collapsed();
        self.select_connection(index);
        self.status = Status::Info(format!("saved {}", config.name));
        let change = f.keyring_change();
        if old.is_none() && !matches!(change, secrets::Change::Set(_)) {
            return; // a new connection without a password: nothing in the keyring
        }
        let done = matches!(change, secrets::Change::Set(_))
            .then(|| format!("saved {} · password saved in keyring", config.name));
        let new = config.name;
        self.keyring(
            move |s| secrets::apply(s, old.as_deref(), &new, &change),
            |result| AppMsg::Keyring { done, result },
        );
    }

    /// Connects with the form's values in the background; the result shows in the form.
    fn test_form(&mut self) {
        let Some(f) = &mut self.form else { return };
        let config = match f.validate(&self.connections) {
            Ok(c) => c,
            Err(e) => {
                f.message = Some((true, e));
                return;
            }
        };
        self.form_seq += 1;
        let seq = self.form_seq;
        f.test_seq = Some(seq);
        f.message = Some((false, format!("testing {}…", config.name)));
        // An empty password field: the env var, then the keyring of the saved name.
        let account = f
            .editing
            .map_or(config.name.clone(), |i| self.connections[i].name.clone());
        let typed = Some(f.password.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| std::env::var(password_env(&account)).ok());
        let s = self.secrets.clone();
        self.spawn(async move {
            let password = match typed {
                Some(p) => p,
                None => tokio::task::spawn_blocking(move || s.get(&account))
                    .await
                    .ok()
                    .and_then(|r| r.ok().flatten())
                    .unwrap_or_default(),
            };
            let connect = db::connect(&config, &password);
            let result = match tokio::time::timeout(Duration::from_secs(15), connect).await {
                Ok(Ok(_driver)) => Ok(()),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(_) => Err("no answer in 15 s".into()),
            };
            AppMsg::TestConnection { seq, result }
        });
    }

    /// Deletes connection `i` from the list, the file and the keyring; disconnects first
    /// when it is the open one.
    fn delete_connection(&mut self, i: usize) {
        self.confirm_delete = None;
        let Some(path) = self.config_path.clone() else {
            self.status = Status::Error("no config file path".into());
            return;
        };
        let mut connections = self.connections.clone();
        let removed = connections.remove(i);
        if let Err(e) = config::save(&path, &connections) {
            self.status = Status::Error(format!("{e:#}"));
            return;
        }
        // A connect in progress carries its index: drop it rather than fix it up.
        if self.active.as_ref().is_some_and(|a| a.index == i) || self.connecting.is_some() {
            self.disconnect();
        }
        if let Some(a) = self.active.as_mut().filter(|a| a.index > i) {
            a.index -= 1;
        }
        // Select the connection shown after it (else before it), at its index after the removal.
        let rows = conn_rows(&self.connections, &self.collapsed);
        let at = rows
            .iter()
            .position(|&r| r == ConnRow::Conn(i))
            .unwrap_or(0);
        let next = rows[at + 1..]
            .iter()
            .chain(rows[..at].iter().rev())
            .find_map(|&r| match r {
                ConnRow::Conn(j) => Some(j - usize::from(j > i)),
                ConnRow::Group(_) => None,
            });
        self.connections = connections;
        self.prune_collapsed();
        self.conn_list.select(None);
        if let Some(j) = next {
            self.select_connection(j);
        }
        if self.conn_list.selected().is_none() {
            self.conn_move(0); // e.g. only collapsed groups are left
        }
        self.status = Status::Info(format!("deleted {}", removed.name));
        let name = removed.name;
        self.keyring(
            move |s| s.delete(&name),
            |result| AppMsg::Keyring { done: None, result },
        );
    }

    fn connect(&mut self, index: usize, password: String) {
        self.disconnect();
        self.save_after_connect = None;
        self.connecting = Some(index);
        let config = self.connections[index].clone();
        self.status = Status::Info(format!("connecting to {}…", config.name));
        let generation = self.generation;
        self.start_lsp(&config, &password);
        self.password = password.clone();
        self.spawn(async move {
            let result = db::connect(&config, &password)
                .await
                .map(Arc::from)
                .map_err(|e| format!("{e:#}"));
            AppMsg::Connected {
                generation,
                index,
                result,
            }
        });
    }

    /// Starts `sqls` for `config` (its `database` is the `dbName`), if it is installed.
    fn start_lsp(&mut self, config: &ConnectionConfig, password: &str) {
        let Some(program) = self.sqls.clone() else {
            return;
        };
        self.lsp_epoch += 1;
        self.lsp_starting = true;
        let (generation, epoch) = (self.generation, self.lsp_epoch);
        let (config, password) = (config.clone(), password.to_string());
        self.spawn(async move {
            let result = Sqls::start(&program, &config, &password)
                .await
                .map(Arc::new)
                .map_err(|e| format!("sqls: {e:#}"));
            AppMsg::LspStarted {
                generation,
                epoch,
                result,
            }
        });
    }

    /// Drops the connection (or a connect in progress) and forgets the tree.
    fn disconnect(&mut self) {
        if self.active.is_some() || self.connecting.is_some() {
            self.status = Status::Info("disconnected".into());
        }
        self.cancel_query();
        self.generation += 1;
        self.pending_edit = None;
        // Dropping `Active` closes every connection of it, browsing ones included.
        self.active = None;
        self.password.clear();
        self.switch_to = None;
        self.connecting = None;
        self.running = None;
        self.tree.clear();
        self.cache = SchemaCache::default();
        self.cache_loading.clear();
        self.close_completion();
        self.stop_lsp();
    }

    /// Stops the LSP in the background; the next connect starts a new one.
    fn stop_lsp(&mut self) {
        self.lsp_pending = None;
        self.lsp_failures = 0;
        // A start still running is stopped when it answers.
        self.lsp_starting = false;
        if let Some(l) = self.lsp.take() {
            tokio::spawn(async move { l.stop().await });
        }
    }

    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(p) = &mut self.password_prompt else {
            return;
        };
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => p.save = !p.save,
            KeyCode::Esc => self.password_prompt = None,
            KeyCode::Enter => self.prompt_connect(),
            _ => {
                p.input.key(key);
            }
        }
    }

    fn prompt_connect(&mut self) {
        let Some(p) = self.password_prompt.take() else {
            return;
        };
        let name = self.connections[p.index].name.clone();
        self.connect(p.index, p.input.text.clone());
        if p.save {
            self.save_after_connect = Some((name, p.input.text));
        }
    }

    /// Mouse while a modal popup is open: clicks on its rows and buttons, the wheel in the
    /// history list. A click outside closes it, except the form (it would lose input).
    fn modal_mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        let Some(area) = self.modal_area else { return };
        let inner = area.inner(ratatui::layout::Margin::new(1, 1));
        let inside = inner.contains(Position { x, y });
        let (dx, dy) = (x.saturating_sub(inner.x), y.saturating_sub(inner.y));
        let click = matches!(kind, MouseEventKind::Down(MouseButton::Left));
        // The F1 message over the modal: a click closes only it.
        if self.cell_popup.is_some() {
            if click {
                self.cell_popup = None;
            }
            return;
        }
        // The edit popup ignores the mouse: an outside click would lose the typed value.
        if self.edit_popup.is_some() {
            return;
        }
        if self.history_popup.is_some() {
            match kind {
                MouseEventKind::ScrollUp => self.history_move(-3, false),
                MouseEventKind::ScrollDown => self.history_move(3, false),
                _ if click && !area.contains(Position { x, y }) => self.history_popup = None,
                // Row 0 is the filter; a click selects, a click on the selected row inserts.
                _ if click && inside && dy > 0 => {
                    let h = self.history_popup.as_mut().unwrap();
                    let i = h.offset + dy as usize - 1;
                    if i < h.matches.len() {
                        if i == h.selected {
                            self.history_insert();
                        } else {
                            h.selected = i;
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if !click {
            return;
        }
        if !area.contains(Position { x, y }) {
            self.password_prompt = None;
            self.confirm_delete = None;
            self.export = None;
            self.confirm_run_answer(false);
            return;
        }
        if !inside {
            return;
        }
        if let Some(f) = &mut self.form {
            let action = f.click(dx, dy);
            self.form_action(action);
        } else if let Some(p) = &mut self.password_prompt {
            match dy {
                1 => p.save = !p.save,
                2 => match ui::button_at(&PROMPT_BUTTONS, dx) {
                    Some(0) => self.prompt_connect(),
                    Some(_) => self.password_prompt = None,
                    None => {}
                },
                _ => {}
            }
        } else if let Some(i) = self.confirm_delete {
            match ui::button_at(&CONFIRM_BUTTONS, dx).filter(|_| dy == 1) {
                Some(0) => self.delete_connection(i),
                Some(_) => self.confirm_delete = None,
                None => {}
            }
        } else if let Some(c) = &self.confirm_run {
            // The typed variant has no buttons: a click inside does nothing.
            if let Some(b) =
                ui::button_at(&CONFIRM_BUTTONS, dx).filter(|_| dy == 2 && c.typed.is_none())
            {
                self.confirm_run_answer(b == 0);
            }
        } else if self.export.is_some() {
            match ui::button_at(&EXPORT_BUTTONS, dx).filter(|_| dy == 2) {
                Some(0) => self.export_write(),
                Some(_) => self.export = None,
                None => {}
            }
        }
    }

    fn open_history(&mut self) {
        self.close_completion();
        self.history_popup = Some(HistoryPopup {
            filter: LineEdit::default(),
            matches: Vec::new(),
            selected: 0,
            offset: 0,
            rows: 1,
        });
        self.history_filter();
    }

    /// Recomputes the matches after the filter changed; the selection goes to the newest.
    fn history_filter(&mut self) {
        if let Some(h) = &mut self.history_popup {
            h.matches = history::matches(&self.history, &h.filter.text);
            h.selected = 0;
            h.offset = 0;
        }
    }

    /// `select`: move the selection (keys); else scroll only (wheel).
    fn history_move(&mut self, delta: isize, select: bool) {
        let Some(h) = &mut self.history_popup else {
            return;
        };
        let last = h.matches.len().saturating_sub(1);
        let rows = h.rows.max(1);
        if select {
            h.selected = h.selected.saturating_add_signed(delta).min(last);
            h.offset = h
                .offset
                .min(h.selected)
                .max((h.selected + 1).saturating_sub(rows));
        } else {
            h.offset = h
                .offset
                .saturating_add_signed(delta)
                .min(h.matches.len().saturating_sub(rows));
        }
    }

    fn history_key(&mut self, key: KeyEvent) {
        let Some(h) = &mut self.history_popup else {
            return;
        };
        let page = h.rows.max(1) as isize;
        match key.code {
            KeyCode::Esc => self.history_popup = None,
            KeyCode::Enter => self.history_insert(),
            KeyCode::Up => self.history_move(-1, true),
            KeyCode::Down => self.history_move(1, true),
            KeyCode::PageUp => self.history_move(-page, true),
            KeyCode::PageDown => self.history_move(page, true),
            _ => {
                if h.filter.key(key) {
                    self.history_filter();
                }
            }
        }
    }

    /// Inserts the selected statement at the editor cursor (does not run it).
    fn history_insert(&mut self) {
        let Some(h) = self.history_popup.take() else {
            return;
        };
        if let Some(&i) = h.matches.get(h.selected) {
            self.editor.insert_str(&self.history[i].sql);
            self.focus = Panel::Editor;
        }
    }

    fn open_export(&mut self) {
        if self.grid().is_none() {
            self.status = Status::Info("no result rows to export".into());
            return;
        }
        let (y, mo, d, h, mi, s) = history::utc(history::now_secs());
        self.export = Some(ExportPrompt {
            path: LineEdit::new(format!(
                "./result-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}.csv"
            )),
            confirm: false,
            error: None,
        });
    }

    fn export_key(&mut self, key: KeyEvent) {
        let Some(x) = &mut self.export else { return };
        match key.code {
            KeyCode::Esc => self.export = None,
            KeyCode::Enter => self.export_write(),
            _ => {
                if x.path.key(key) {
                    x.confirm = false;
                }
            }
        }
    }

    /// Writes the loaded rows as CSV. An existing file needs a second Enter.
    fn export_write(&mut self) {
        let Some(x) = &self.export else { return };
        let (path, confirm) = (PathBuf::from(x.path.text.trim()), x.confirm);
        if path.as_os_str().is_empty() {
            return;
        }
        let Some(Results {
            outcome: Outcome::Rows(g),
            ..
        }) = &self.results
        else {
            self.export = None;
            return;
        };
        let result = export::write_csv(&path, &g.columns, &g.rows, confirm);
        let (rows, truncated) = (g.rows.len(), g.truncated);
        let x = self.export.as_mut().unwrap();
        match result {
            Ok(()) => {
                let shown = std::path::absolute(&path).unwrap_or(path);
                let mut msg = format!("exported {rows} rows to {}", shown.display());
                if truncated {
                    msg +=
                        &format!(" · result was cut at {rows} rows, the rest is not in the file");
                }
                self.status = Status::Info(msg);
                self.export = None;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                x.confirm = true;
                x.error = None;
            }
            Err(e) => x.error = Some(e.to_string()),
        }
    }

    fn click(&mut self, x: u16, y: u16) {
        let Some(panel) = self.panel_at(x, y) else {
            return;
        };
        self.focus = panel;
        if let Some((dx, dy)) = self.inner_pos(panel, x, y) {
            match panel {
                Panel::Editor => {
                    let (row, col) = self.editor_pos(x, y).unwrap_or_default();
                    self.editor.cancel_selection();
                    self.editor.move_cursor(CursorMove::Jump(row, col));
                }
                Panel::Results => {
                    if let Some(g) = self.grid()
                        && let Some((row, col)) = g.cell_at(dx as usize, dy as usize)
                    {
                        g.select(row, col);
                    }
                }
                _ => {}
            }
        }
        let now = Instant::now();
        let Some(row) = self.row_at(panel, x, y) else {
            self.last_click = None;
            return;
        };
        let repeat = self
            .last_click
            .as_ref()
            .filter(|c| c.panel == panel && c.row == row && now - c.at < DOUBLE_CLICK);
        let mut toggled = false;
        match panel {
            Panel::Connections => {
                let header = matches!(
                    conn_rows(&self.connections, &self.collapsed)[row],
                    ConnRow::Group(_)
                );
                self.conn_list.select(Some(row));
                if header {
                    // A click toggles; the second click of a double-click does not undo it.
                    if !repeat.is_some_and(|c| c.toggled) {
                        self.fold_group(None);
                    }
                    toggled = true;
                } else if repeat.is_some() {
                    self.connect_selected();
                    self.last_click = None;
                    return;
                }
            }
            Panel::Schema => {
                // Toggle on a click on the arrow or on the selected row. The second click of
                // a double-click on the same row would undo the first toggle, so skip it.
                let already = repeat.is_some_and(|c| c.toggled);
                let on_arrow = self.on_arrow(row, x);
                let was_selected = self.tree.selected() == Some(row);
                self.tree.select(row);
                if (on_arrow || was_selected) && !already {
                    self.tree_toggle();
                }
                toggled = already || on_arrow || was_selected;
            }
            _ => {}
        }
        self.last_click = Some(Click {
            at: now,
            panel,
            row,
            toggled,
        });
    }

    /// The arrow of a tree row sits at two columns per depth level inside the border.
    fn on_arrow(&self, row: usize, x: u16) -> bool {
        let Some(&(_, area)) = self.panel_areas.iter().find(|(p, _)| *p == Panel::Schema) else {
            return false;
        };
        let rows = self.tree.rows();
        let Some(r) = rows
            .get(row)
            .filter(|r| r.node.is_some_and(|n| n.expandable()))
        else {
            return false;
        };
        let start = area.x as usize + 1 + r.depth * 2;
        (start..start + 2).contains(&(x as usize))
    }

    /// (x, y) relative to the inside of `panel`'s border, if it is inside.
    /// Text (row, column) under a screen cell of the editor.
    fn editor_pos(&self, x: u16, y: u16) -> Option<(u16, u16)> {
        let (dx, dy) = self.inner_pos(Panel::Editor, x, y)?;
        let (top, left) = self.editor.scroll_offset();
        let at = self
            .editor
            .screen_to_data((dy + top) as usize, (dx + left) as usize);
        Some((at.0 as u16, at.1 as u16))
    }

    fn inner_pos(&self, panel: Panel, x: u16, y: u16) -> Option<(u16, u16)> {
        let area = self.panel_areas.iter().find(|(p, _)| *p == panel)?.1;
        let inner = area.inner(ratatui::layout::Margin::new(1, 1));
        inner
            .contains(Position { x, y })
            .then(|| (x - inner.x, y - inner.y))
    }

    /// `sideways`: Shift+wheel or a horizontal wheel; scrolls result columns.
    fn wheel(&mut self, x: u16, y: u16, delta: isize, sideways: bool) {
        match self.panel_at(x, y) {
            Some(Panel::Connections) => self.conn_move(delta),
            Some(Panel::Schema) => self.tree.scroll(delta * 3),
            Some(Panel::Editor) if !sideways => self.editor.scroll((delta as i16 * 3, 0)),
            Some(Panel::Results) => {
                if let Some(g) = self.grid() {
                    if sideways {
                        g.scroll(0, delta);
                    } else {
                        g.scroll(delta * 3, 0);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Standard base64 with padding, for the OSC 52 clipboard sequence.
fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Runs until the user quits. Input is read on a plain thread and fed into the channel,
/// so the loop only ever awaits messages and never blocks on the terminal.
pub async fn run(terminal: &mut DefaultTerminal) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let input_tx = tx.clone();
    // A std thread, not spawn_blocking: the runtime would wait for it on shutdown.
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if input_tx.send(AppMsg::Input(ev)).is_err() {
                break;
            }
        }
    });

    let mut app = App::new(tx);
    app.load_config();
    terminal.draw(|f| ui::draw(f, &mut app))?;
    while let Some(msg) = rx.recv().await {
        app.handle(msg);
        if app.quit {
            break;
        }
        if let Some(text) = app.copy.take() {
            use std::io::Write;
            let mut out = std::io::stdout();
            write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
            out.flush()?;
        }
        terminal.draw(|f| ui::draw(f, &mut app))?;
    }
    if let Some(l) = app.lsp.take() {
        l.stop().await;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ui::tree::tests::{column, schema, table};
    use db_xctr::config::{DbKind, TlsMode};
    use db_xctr::db::{BoxFuture, QueryResult};
    use db_xctr::secrets::FakeKeyring;
    use ratatui::{
        Terminal,
        backend::TestBackend,
        crossterm::event::{KeyEvent, MouseEvent},
        style::Color,
    };
    use std::collections::BTreeMap;

    /// Answers `list_children` from a fixed schema: shop -> customers (view: totals).
    /// `execute`: "sleep" waits for `cancel`, "fail" errors, "update…" affects 2 rows,
    /// anything else returns one row [sql, NULL] in columns [sql, n].
    /// Databases: postgres, test. `db`: the database it stands for; another than the
    /// default adds a schema `<db>_only` to the root.
    /// Cell edits: `rows` answers every "select…" when set, "UPDATE…" is logged and answers
    /// `updated` (default 1 row). `resolve_table`: schema "shop"; "missing" is not found,
    /// "totals" is a view, "kids" has child tables. Table "kv" has the key (k1, k2), "nopk"
    /// none.
    #[derive(Default)]
    pub struct FakeDriver {
        cancelled: tokio::sync::Notify,
        db: Option<String>,
        rows: std::sync::Mutex<Option<(Vec<String>, Vec<db::Row>)>>,
        updated: std::sync::Mutex<Option<Result<u64, String>>>,
        log: std::sync::Mutex<Vec<String>>,
    }

    impl FakeDriver {
        fn on(db: &str) -> Arc<dyn Driver> {
            Arc::new(FakeDriver {
                db: Some(db.into()),
                ..FakeDriver::default()
            })
        }
    }

    impl Driver for FakeDriver {
        fn execute<'a>(&'a self, sql: &'a str, _: usize) -> BoxFuture<'a, QueryResult> {
            Box::pin(async move {
                match sql {
                    "sleep" => {
                        self.cancelled.notified().await;
                        anyhow::bail!("canceling statement due to user request")
                    }
                    "fail" => anyhow::bail!("syntax error at or near \"fail\""),
                    s if s.starts_with("update") => Ok(QueryResult::Affected(2)),
                    s if s.starts_with("UPDATE") => {
                        self.log.lock().unwrap().push(s.into());
                        match self.updated.lock().unwrap().clone() {
                            None => Ok(QueryResult::Affected(1)),
                            Some(Ok(n)) => Ok(QueryResult::Affected(n)),
                            Some(Err(e)) => anyhow::bail!(e),
                        }
                    }
                    s if s.starts_with("select") && self.rows.lock().unwrap().is_some() => {
                        let (columns, rows) = self.rows.lock().unwrap().clone().unwrap();
                        Ok(QueryResult::Rows {
                            columns,
                            rows,
                            truncated: false,
                        })
                    }
                    s => Ok(QueryResult::Rows {
                        columns: vec!["sql".into(), "n".into()],
                        rows: vec![vec![Some(s.into()), None]],
                        truncated: false,
                    }),
                }
            })
        }
        fn cancel(&self) -> BoxFuture<'_, ()> {
            self.cancelled.notify_one();
            Box::pin(async { Ok(()) })
        }
        fn list_children<'a>(&'a self, path: &'a NodePath) -> BoxFuture<'a, Vec<SchemaNode>> {
            Box::pin(async move {
                Ok(match path {
                    NodePath::Root => [schema("shop")]
                        .into_iter()
                        .chain(self.db.iter().map(|d| schema(&format!("{d}_only"))))
                        .collect(),
                    NodePath::Schema(_) => vec![table("customers", false), table("totals", true)],
                    NodePath::Table { table, .. } if table == "kv" => {
                        vec![column("k1", true), column("k2", true), column("v", false)]
                    }
                    NodePath::Table { table, .. } if table == "nopk" => {
                        vec![column("id", false), column("name", false)]
                    }
                    NodePath::Table { .. } => vec![column("id", true), column("name", false)],
                })
            })
        }
        fn list_databases(&self) -> BoxFuture<'_, Vec<String>> {
            Box::pin(async { Ok(vec!["postgres".into(), "test".into()]) })
        }
        /// Only "shop" has columns.
        fn schema_columns<'a>(
            &'a self,
            schema: &'a str,
        ) -> BoxFuture<'a, BTreeMap<String, Vec<String>>> {
            Box::pin(async move {
                let cols = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
                Ok(match schema {
                    "shop" => BTreeMap::from([
                        ("customers".into(), cols(&["id", "name"])),
                        ("totals".into(), cols(&["name", "total"])),
                    ]),
                    _ => BTreeMap::new(),
                })
            })
        }
        fn resolve_table<'a>(
            &'a self,
            schema: Option<&'a str>,
            table: &'a str,
        ) -> BoxFuture<'a, Option<db::TableRef>> {
            Box::pin(async move {
                Ok((table != "missing").then(|| db::TableRef {
                    schema: schema.unwrap_or("shop").into(),
                    name: table.into(),
                    base: table != "totals",
                    inherited: table == "kids",
                }))
            })
        }
    }

    fn conn(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            name: name.into(),
            kind: DbKind::Postgres,
            host: "127.0.0.1".into(),
            port: 1,
            user: "u".into(),
            database: None,
            read_only: true,
            tls: TlsMode::Disable,
            group: None,
        }
    }

    fn new_app() -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.sqls = None; // an installed sqls must not change the tests
        app.secrets = Arc::new(FakeKeyring::default());
        (app, rx)
    }

    fn key(code: KeyCode) -> AppMsg {
        AppMsg::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> AppMsg {
        AppMsg::Input(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    }

    fn click(column: u16, row: u16) -> AppMsg {
        mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    fn draw(app: &mut App) {
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, app)).unwrap();
    }

    fn drawn_app() -> App {
        let (mut app, _) = new_app();
        draw(&mut app);
        app
    }

    /// Connected to `FakeDriver` without a database: postgres (current, expanded: shop)
    /// and test, postgres selected. Drawn at 100x30.
    pub async fn connected_app() -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (mut app, mut rx) = new_app();
        app.connections = vec![conn("a"), conn("b")];
        app.conn_list.select(Some(0));
        app.handle(AppMsg::Connected {
            generation: 0,
            index: 0,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        for _ in 0..2 {
            let msg = next(&mut rx).await; // the databases, then the schemas of postgres
            app.handle(msg);
        }
        draw(&mut app);
        (app, rx)
    }

    fn ctrl(c: char) -> AppMsg {
        AppMsg::Input(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::CONTROL,
        )))
    }

    /// Skips redraw ticks and completion cache loads.
    pub async fn next(rx: &mut mpsc::UnboundedReceiver<AppMsg>) -> AppMsg {
        loop {
            match rx.recv().await.unwrap() {
                AppMsg::Tick | AppMsg::SchemaTables { .. } => {}
                m => return m,
            }
        }
    }

    fn grid(app: &App) -> &Grid {
        match &app.results.as_ref().expect("no result").outcome {
            Outcome::Rows(g) => g,
            _ => panic!("not rows"),
        }
    }

    fn type_text(app: &mut App, s: &str) {
        for c in s.chars() {
            app.handle(key(if c == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(c)
            }));
        }
    }

    #[test]
    fn tab_cycles_and_wraps() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Results;
        for expected in [Panel::Connections, Panel::Schema, Panel::Editor] {
            app.handle(key(KeyCode::Tab));
            assert_eq!(app.focus, expected);
        }
        // In the editor Tab indents.
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.focus, Panel::Editor);
        assert_eq!(app.editor.lines(), ["    "]);
        app.focus = Panel::Connections;
        app.handle(key(KeyCode::BackTab));
        assert_eq!(app.focus, Panel::Results);
    }

    #[test]
    fn number_keys_jump() {
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('4')));
        assert_eq!(app.focus, Panel::Results);
        app.handle(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Panel::Connections);
        app.handle(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Panel::Editor);
    }

    #[test]
    fn editor_takes_plain_keys() {
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('3')));
        type_text(&mut app, "q1?2 4");
        assert_eq!(app.focus, Panel::Editor);
        assert!(!app.quit && !app.show_help);
        assert_eq!(app.editor.lines(), ["q1?2 4"]);
        // Ctrl-C does not quit from the editor; Esc leaves it; then q quits.
        app.handle(ctrl('c'));
        assert!(!app.quit);
        app.handle(key(KeyCode::Esc));
        assert_eq!(app.focus, Panel::Results);
        app.handle(key(KeyCode::Char('q')));
        assert!(app.quit);
    }

    #[test]
    fn ctrl_q_quits_everywhere() {
        for panel in Panel::ALL {
            let (mut app, _rx) = new_app();
            app.focus = panel;
            app.handle(ctrl('q'));
            assert!(app.quit, "{panel:?}");
        }
        let (mut app, _rx) = new_app();
        app.handle(ctrl('c'));
        assert!(app.quit);
    }

    #[test]
    fn ctrl_c_closes_popups_before_quitting() {
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('a')));
        text(&mut app, "typed");
        assert!(app.form.is_some());
        app.handle(ctrl('c'));
        assert!(app.form.is_none() && !app.quit);
        app.handle(key(KeyCode::F(2)));
        assert!(app.history_popup.is_some());
        app.handle(ctrl('c'));
        assert!(app.history_popup.is_none() && !app.quit);
        app.show_help = true;
        app.cell_popup = Some(CellPopup {
            raw: "v".into(),
            formatted: None,
            show_raw: false,
            title: "Cell",
            scroll: 0,
        });
        app.handle(ctrl('c'));
        assert!(app.cell_popup.is_none() && app.show_help && !app.quit);
        app.handle(ctrl('c'));
        assert!(!app.show_help && !app.quit);
        // Nothing open: quits as before. Ctrl-Q quits even with a popup open.
        app.handle(ctrl('c'));
        assert!(app.quit);
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('a')));
        app.handle(ctrl('q'));
        assert!(app.quit);
    }

    #[test]
    fn paste_goes_to_editor() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        app.handle(AppMsg::Input(Event::Paste("select 1;\r\nselect 2".into())));
        assert_eq!(app.editor.lines(), ["select 1;", "select 2"]);
    }

    #[test]
    fn selection_or_statement_under_cursor() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        type_text(&mut app, "select 1;\nselect 'a;b' from t;\n");
        assert_eq!(app.sql_to_run().as_deref(), Some("select 'a;b' from t"));
        app.handle(key(KeyCode::Up));
        app.handle(key(KeyCode::Up));
        app.handle(key(KeyCode::End));
        assert_eq!(app.sql_to_run().as_deref(), Some("select 1"));
        // Shift+Left x2 selects "1;".
        for _ in 0..2 {
            app.handle(AppMsg::Input(Event::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::SHIFT,
            ))));
        }
        assert_eq!(app.sql_to_run().as_deref(), Some("1;"));
    }

    fn km(code: KeyCode, modifiers: KeyModifiers) -> AppMsg {
        AppMsg::Input(Event::Key(KeyEvent::new(code, modifiers)))
    }

    const C: KeyModifiers = KeyModifiers::CONTROL;
    const S: KeyModifiers = KeyModifiers::SHIFT;
    const A: KeyModifiers = KeyModifiers::ALT;

    /// Editor-focused app holding `text`, cursor at the end.
    fn editor_app(text: &str) -> App {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        app.editor.insert_str(text);
        app
    }

    #[test]
    fn editor_deletes_words() {
        // Windows: Backspace+Ctrl; Unix terminals: Ctrl-H (0x08); also Ctrl-W, Alt-Backspace.
        for k in [
            km(KeyCode::Backspace, C),
            ctrl('h'),
            ctrl('w'),
            km(KeyCode::Backspace, A),
        ] {
            let mut app = editor_app("select abc");
            app.handle(k);
            assert_eq!(app.editor.lines(), ["select "]);
        }
        for k in [km(KeyCode::Delete, C), km(KeyCode::Char('d'), A)] {
            let mut app = editor_app("select abc");
            app.editor.move_cursor(CursorMove::Head);
            app.handle(k);
            assert_eq!(app.editor.lines(), [" abc"]);
        }
        // Plain Backspace and Delete still delete one char.
        let mut app = editor_app("ab");
        app.handle(key(KeyCode::Backspace));
        assert_eq!(app.editor.lines(), ["a"]);
    }

    #[test]
    fn editor_moves_and_selects() {
        let mut app = editor_app("select a,\nfrom t");
        app.handle(km(KeyCode::Home, C));
        assert_eq!(app.editor.cursor(), (0, 0));
        app.handle(km(KeyCode::Right, C | S));
        // The crate's word move stops at the next word's start.
        assert_eq!(app.selected_text().as_deref(), Some("select "));
        app.handle(km(KeyCode::End, S));
        assert_eq!(app.selected_text().as_deref(), Some("select a,"));
        app.handle(km(KeyCode::End, C | S));
        assert_eq!(app.selected_text().as_deref(), Some("select a,\nfrom t"));
        // A plain move ends the selection.
        app.handle(key(KeyCode::Left));
        assert_eq!(app.selected_text(), None);
        assert_eq!(app.editor.cursor(), (1, 5));
        app.handle(km(KeyCode::Left, C));
        assert_eq!(app.editor.cursor(), (1, 0));
        app.handle(key(KeyCode::Home));
        assert_eq!(app.editor.cursor(), (1, 0));
        app.handle(km(KeyCode::Home, C | S));
        assert_eq!(app.selected_text().as_deref(), Some("select a,\n"));
        app.handle(km(KeyCode::End, C));
        assert_eq!(app.editor.cursor(), (1, 6));
        assert_eq!(app.selected_text(), None);
        app.handle(ctrl('a'));
        assert_eq!(app.selected_text().as_deref(), Some("select a,\nfrom t"));
        // Typing replaces the selection, as one undo step.
        app.handle(key(KeyCode::Char('x')));
        assert_eq!(app.editor.lines(), ["x"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor_text(), "select a,\nfrom t");
        app.handle(ctrl('y'));
        assert_eq!(app.editor.lines(), ["x"]);
        // Bracketed paste and Backspace replace / delete it too.
        app.handle(ctrl('a'));
        app.handle(AppMsg::Input(Event::Paste("select 1".into())));
        assert_eq!(app.editor.lines(), ["select 1"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), ["x"]);
        app.handle(ctrl('a'));
        app.handle(key(KeyCode::Backspace));
        assert_eq!(app.editor.lines(), [""]);
    }

    #[test]
    fn editor_mouse_drag_selects() {
        let mut app = editor_app("select 1");
        draw(&mut app);
        let area = app
            .panel_areas
            .iter()
            .find(|(p, _)| *p == Panel::Editor)
            .unwrap()
            .1;
        app.handle(mouse(
            MouseEventKind::Down(MouseButton::Left),
            area.x + 1,
            area.y + 1,
        ));
        app.handle(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            area.x + 7,
            area.y + 1,
        ));
        assert_eq!(app.selected_text().as_deref(), Some("select"));
        app.handle(mouse(
            MouseEventKind::Down(MouseButton::Left),
            area.x + 3,
            area.y + 1,
        ));
        assert_eq!(app.selected_text(), None);
    }

    #[test]
    fn editor_clipboard_and_ctrl_c() {
        let mut app = editor_app("select 1");
        // Nothing selected: no quit, a hint.
        app.handle(ctrl('c'));
        assert!(!app.quit);
        assert!(matches!(app.status, Status::Info(ref s) if s.contains("Ctrl-Q quits")));
        app.handle(km(KeyCode::Left, S));
        app.handle(ctrl('c'));
        assert!(!app.quit);
        assert_eq!(app.copy.as_deref(), Some("1")); // OSC 52
        assert_eq!(
            app.selected_text().as_deref(),
            Some("1"),
            "copy keeps the selection"
        );
        app.handle(km(KeyCode::Home, S));
        app.handle(ctrl('x'));
        assert_eq!(app.editor.lines(), [""]);
        assert_eq!(app.copy.as_deref(), Some("select 1"));
        // A word delete does not overwrite the clipboard.
        type_text(&mut app, "x y");
        app.handle(km(KeyCode::Backspace, C));
        app.handle(ctrl('v'));
        app.handle(ctrl('v'));
        assert_eq!(app.editor.lines(), ["x select 1select 1"]);
        // Ctrl-C still closes a popup first.
        app.show_help = true;
        app.handle(ctrl('c'));
        assert!(!app.show_help && !app.quit);
    }

    #[tokio::test]
    async fn editor_ctrl_c_cancels_a_running_query_before_copying() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Editor;
        app.editor.insert_str("sleep");
        app.handle(key(KeyCode::F(5)));
        app.handle(ctrl('a'));
        app.handle(ctrl('c'));
        assert!(!app.quit);
        assert_eq!(app.copy, None);
        while app.running.is_some() {
            app.handle(next(&mut rx).await);
        }
        assert!(
            matches!(&app.results.as_ref().unwrap().outcome, Outcome::Error(e) if e.contains("canceling"))
        );
    }

    #[test]
    fn editor_undo_redo() {
        let mut app = editor_app("");
        type_text(&mut app, "ab");
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), ["a"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), [""]);
        app.handle(km(KeyCode::Char('z'), C | S));
        assert_eq!(app.editor.lines(), ["a"]);
        // Some terminals report Ctrl-Shift-Z as an upper-case Z.
        app.handle(km(KeyCode::Char('Z'), C));
        assert_eq!(app.editor.lines(), ["ab"]);
        // The crate's Emacs keys are gone: Ctrl-U (undo) and Ctrl-J (delete to line start).
        app.handle(ctrl('u'));
        app.handle(ctrl('j'));
        assert_eq!(app.editor.lines(), ["ab"]);
    }

    #[test]
    fn editor_tab_indents_and_outdents() {
        let mut app = editor_app("ab");
        app.editor.move_cursor(CursorMove::Head);
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.editor.lines(), ["    ab"]);
        app.handle(key(KeyCode::BackTab));
        assert_eq!(app.editor.lines(), ["ab"]);
        // Several selected rows: each one, one undo step; the selection stays.
        let mut app = editor_app("a\n  b\nc");
        app.handle(km(KeyCode::Up, S));
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.editor.lines(), ["a", "      b", "    c"]);
        assert_eq!(app.selected_text().as_deref(), Some(" b\n    c"));
        app.handle(key(KeyCode::BackTab));
        app.handle(key(KeyCode::BackTab));
        assert_eq!(app.editor.lines(), ["a", "b", "c"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), ["a", "  b", "c"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), ["a", "      b", "    c"]);
        // Enter keeps the indentation.
        let mut app = editor_app("  select");
        app.handle(key(KeyCode::Enter));
        app.handle(key(KeyCode::Char('x')));
        assert_eq!(app.editor.lines(), ["  select", "  x"]);
    }

    #[test]
    fn editor_toggles_comments() {
        let mut app = editor_app("select 1");
        for k in [ctrl('/'), ctrl('_'), ctrl('7')] {
            app.handle(k);
            assert_eq!(app.editor.lines(), ["-- select 1"]);
            app.handle(ctrl('/'));
            assert_eq!(app.editor.lines(), ["select 1"]);
        }
        let mut app = editor_app("select 1,\n\n  2\nfrom t");
        app.handle(km(KeyCode::Up, S));
        app.handle(km(KeyCode::Up, S));
        app.handle(km(KeyCode::Up, S));
        app.handle(ctrl('/'));
        assert_eq!(
            app.editor.lines(),
            ["-- select 1,", "", "--   2", "-- from t"]
        );
        app.handle(ctrl('/'));
        assert_eq!(app.editor_text(), "select 1,\n\n  2\nfrom t");
        app.handle(ctrl('z'));
        assert_eq!(
            app.editor.lines(),
            ["-- select 1,", "", "--   2", "-- from t"]
        );
    }

    #[test]
    fn editor_line_commands() {
        let mut app = editor_app("a\nb\nc");
        app.handle(ctrl('d'));
        assert_eq!(app.editor.lines(), ["a", "b", "c", "c"]);
        assert_eq!(app.editor.cursor(), (3, 1));
        app.handle(km(KeyCode::Up, A));
        app.handle(km(KeyCode::Up, A));
        assert_eq!(app.editor.lines(), ["a", "c", "b", "c"]);
        assert_eq!(app.editor.cursor(), (1, 1));
        app.handle(km(KeyCode::Down, A));
        assert_eq!(app.editor.lines(), ["a", "b", "c", "c"]);
        app.handle(km(KeyCode::Char('K'), C | S));
        assert_eq!(app.editor.lines(), ["a", "b", "c"]);
        app.handle(ctrl('z'));
        assert_eq!(app.editor.lines(), ["a", "b", "c", "c"]);
        // Two selected rows move together and stay selected.
        let mut app = editor_app("a\nb\nc");
        app.handle(km(KeyCode::Up, S));
        app.handle(km(KeyCode::Home, S));
        app.handle(km(KeyCode::Down, A));
        assert_eq!(app.editor.lines(), ["a", "b", "c"], "nothing below");
        app.handle(km(KeyCode::Up, A));
        assert_eq!(app.editor.lines(), ["b", "c", "a"]);
        assert_eq!(app.selected_text().as_deref(), Some("b\nc"));
        // Deleting the last line takes the line break before it.
        let mut app = editor_app("a\nb");
        app.handle(ctrl('k'));
        assert_eq!(app.editor.lines(), ["a"]);
        app.handle(ctrl('k'));
        assert_eq!(app.editor.lines(), [""]);
    }

    #[tokio::test]
    async fn f5_runs_the_shift_arrow_selection() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Editor;
        app.editor.insert_str("select 1;\nselect 2");
        app.handle(km(KeyCode::Up, S));
        app.handle(km(KeyCode::Home, S));
        assert_eq!(app.sql_to_run().as_deref(), Some("select 1;\nselect 2"));
        app.handle(key(KeyCode::F(5)));
        app.handle(next(&mut rx).await);
        let g = grid(&app);
        assert_eq!(g.rows[0][0].as_deref(), Some("select 1;\nselect 2"));
    }

    #[test]
    fn tab_still_accepts_a_completion() {
        let mut app = editor_app("");
        type_text(&mut app, "sel");
        assert!(app.completion.is_some());
        app.handle(key(KeyCode::Tab));
        assert!(app.completion.is_none());
        assert!(app.editor.lines()[0].to_lowercase().starts_with("select"));
    }

    #[test]
    fn base64_encodes() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("hé\tx".as_bytes()), "aMOpCXg=");
    }

    #[test]
    fn run_needs_connection() {
        let (mut app, _rx) = new_app();
        app.editor.insert_str("select 1");
        app.handle(key(KeyCode::F(5)));
        assert!(matches!(app.status, Status::Error(ref e) if e == "not connected"));
        assert!(app.running.is_none());
    }

    #[tokio::test]
    async fn run_shows_rows_affected_and_errors() {
        let (mut app, mut rx) = connected_app().await;
        app.editor
            .insert_str("select 1;\nupdate t set a = 1;\nfail");
        app.handle(key(KeyCode::F(5))); // cursor on "fail"
        assert!(app.running.is_some());
        app.handle(next(&mut rx).await);
        assert!(app.running.is_none());
        assert!(
            matches!(&app.results.as_ref().unwrap().outcome, Outcome::Error(e) if e.contains("near \"fail\""))
        );
        app.editor.move_cursor(CursorMove::Up);
        app.handle(ctrl('r'));
        app.handle(next(&mut rx).await);
        assert!(matches!(
            app.results.as_ref().unwrap().outcome,
            Outcome::Affected(2)
        ));
        app.editor.move_cursor(CursorMove::Top);
        app.handle(AppMsg::Input(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL,
        ))));
        app.handle(next(&mut rx).await);
        let g = grid(&app);
        assert_eq!(g.columns, ["sql", "n"]);
        assert_eq!(g.rows, [vec![Some("select 1".to_string()), None]]);
        assert_eq!(
            app.editor.lines().len(),
            3,
            "Ctrl-Enter must not insert a newline"
        );
    }

    /// Connected app on a writable connection with `sql` in the editor.
    async fn writable_app(sql: &str) -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (mut app, rx) = connected_app().await;
        app.connections[0].read_only = false;
        app.focus = Panel::Editor;
        app.editor.insert_str(sql);
        (app, rx)
    }

    #[tokio::test]
    async fn destructive_run_asks_and_cancels() {
        let (mut app, _rx) = writable_app("delete from t").await;
        let ctrl_enter = || {
            AppMsg::Input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::CONTROL,
            )))
        };
        for cancel in [
            key(KeyCode::Char('n')),
            key(KeyCode::Esc),
            key(KeyCode::Enter),
            ctrl_enter(),
            ctrl('c'),
        ] {
            app.handle(key(KeyCode::F(5)));
            let c = app.confirm_run.as_ref().expect("dialog");
            assert_eq!(
                (c.why, c.connection.as_str()),
                ("DELETE without WHERE", "a")
            );
            // Other keys do nothing while it is open.
            app.handle(key(KeyCode::Char('x')));
            app.handle(key(KeyCode::F(5)));
            assert!(app.confirm_run.is_some());
            app.handle(cancel);
            assert!(app.confirm_run.is_none() && !app.quit);
            assert!(app.running.is_none(), "nothing sent to the driver");
            assert!(matches!(&app.status, Status::Info(s) if s.contains("not run")));
        }
        assert_eq!(app.editor.lines(), ["delete from t"]);
        assert!(app.history.is_empty() && app.results.is_none());
    }

    #[tokio::test]
    async fn destructive_run_yes_runs_and_safe_or_read_only_skip_dialog() {
        let (mut app, mut rx) = writable_app("delete from t").await;
        app.handle(key(KeyCode::F(5)));
        app.handle(key(KeyCode::Char('y')));
        assert!(app.confirm_run.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        assert_eq!(grid(&app).rows[0][0].as_deref(), Some("delete from t"));
        assert_eq!(app.history.len(), 1);
        // Safe statement: no dialog.
        app.editor.insert_str(" where a");
        app.handle(key(KeyCode::F(5)));
        assert!(app.confirm_run.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        // A selection with several statements asks when any one of them is destructive.
        app.editor.select_all();
        app.editor.cut();
        app.editor.insert_str("select 1; drop table t");
        app.editor.select_all();
        app.handle(key(KeyCode::F(5)));
        assert_eq!(
            app.confirm_run.as_ref().map(|c| c.why),
            Some("DROP statement")
        );
        app.handle(key(KeyCode::Esc));
        // Read-only: no dialog; the statement goes to the driver, which rejects it.
        app.connections[0].read_only = true;
        app.handle(key(KeyCode::F(5)));
        assert!(app.confirm_run.is_none() && app.running.is_some());
    }

    #[tokio::test]
    async fn destructive_run_mouse() {
        let (mut app, mut rx) = writable_app("truncate t").await;
        let open = |app: &mut App| {
            app.handle(key(KeyCode::F(5)));
            draw(app);
            app.modal_area
                .unwrap()
                .inner(ratatui::layout::Margin::new(1, 1))
        };
        // No, then a click outside, cancel.
        let inner = open(&mut app);
        app.handle(click(
            inner.x + CONFIRM_BUTTONS[0].len() as u16 + 2,
            inner.y + 2,
        ));
        assert!(app.confirm_run.is_none() && app.running.is_none());
        open(&mut app);
        app.handle(click(0, 0));
        assert!(app.confirm_run.is_none() && app.running.is_none());
        // A click off the button row does nothing; Yes runs.
        let inner = open(&mut app);
        app.handle(click(inner.x + 2, inner.y + 1));
        assert!(app.confirm_run.is_some());
        app.handle(click(inner.x + 2, inner.y + 2));
        assert!(app.confirm_run.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        assert_eq!(grid(&app).rows[0][0].as_deref(), Some("truncate t"));
    }

    #[tokio::test]
    async fn unsafe_mode_skips_dialog_until_toggled_back() {
        let (mut app, mut rx) = writable_app("delete from t").await;
        assert!(!app.unsafe_mode, "safe by default");
        // F8 works from the editor and says which mode is on.
        app.handle(key(KeyCode::F(8)));
        assert!(app.unsafe_mode);
        assert!(matches!(&app.status, Status::Info(s) if s.starts_with("unsafe mode")));
        assert_eq!(app.editor.lines(), ["delete from t"], "F8 is not typed");
        app.handle(key(KeyCode::F(5)));
        assert!(app.confirm_run.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        assert_eq!(grid(&app).rows[0][0].as_deref(), Some("delete from t"));
        // From another panel too; back to safe, the dialog is back.
        app.focus = Panel::Schema;
        app.handle(key(KeyCode::F(8)));
        assert!(!app.unsafe_mode);
        assert!(matches!(&app.status, Status::Info(s) if s.starts_with("safe mode")));
        app.handle(key(KeyCode::F(5)));
        assert!(app.confirm_run.is_some() && app.running.is_none());
        // Ignored while the dialog is open.
        app.handle(key(KeyCode::F(8)));
        assert!(!app.unsafe_mode && app.confirm_run.is_some());
        app.handle(key(KeyCode::Esc));
        assert!(app.confirm_run.is_none() && app.running.is_none());
    }

    #[tokio::test]
    async fn unsafe_mode_leaves_read_only_alone() {
        for unsafe_mode in [false, true] {
            let (mut app, mut rx) = connected_app().await; // read-only
            app.unsafe_mode = unsafe_mode;
            app.editor.insert_str("delete from t");
            app.handle(key(KeyCode::F(5)));
            // Same in both modes: no dialog, the driver gets it (the real ones reject it).
            assert!(app.confirm_run.is_none() && app.running.is_some());
            app.handle(next(&mut rx).await);
            assert_eq!(grid(&app).rows[0][0].as_deref(), Some("delete from t"));
        }
    }

    /// `writable_app` with connection "a" in the group `prod`.
    async fn prod_app(sql: &str) -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (mut app, rx) = writable_app(sql).await;
        app.connections[0].group = Some("prod".into());
        (app, rx)
    }

    #[tokio::test]
    async fn production_destructive_needs_the_typed_name() {
        let (mut app, mut rx) = prod_app("delete from t").await;
        app.handle(key(KeyCode::F(8)));
        assert!(app.unsafe_mode);
        assert!(matches!(&app.status, Status::Info(s) if s.contains("production")));
        // Asks in unsafe mode too; y is typed, not an answer.
        app.handle(key(KeyCode::F(5)));
        let typed = |app: &App| {
            app.confirm_run
                .as_ref()
                .and_then(|c| c.typed.as_ref().map(|t| t.text.clone()))
        };
        assert_eq!(typed(&app).as_deref(), Some(""));
        app.handle(key(KeyCode::Char('y')));
        assert_eq!(typed(&app).as_deref(), Some("y"));
        assert!(app.running.is_none());
        // A wrong name and Enter cancels; nothing reaches the driver.
        app.handle(key(KeyCode::Backspace));
        text(&mut app, "b");
        app.handle(key(KeyCode::Enter));
        assert!(app.confirm_run.is_none() && app.running.is_none());
        assert!(matches!(&app.status, Status::Info(s) if s.contains("not run")));
        // A prefix is not enough either.
        app.handle(key(KeyCode::F(5)));
        text(&mut app, "aa");
        app.handle(key(KeyCode::Backspace));
        app.handle(key(KeyCode::Char('A')));
        app.handle(key(KeyCode::Enter));
        assert!(app.confirm_run.is_none() && app.running.is_none());
        // Esc and Ctrl-C cancel even with the right name typed.
        for cancel in [key(KeyCode::Esc), ctrl('c')] {
            app.handle(key(KeyCode::F(5)));
            text(&mut app, "a");
            app.handle(cancel);
            assert!(app.confirm_run.is_none() && app.running.is_none() && !app.quit);
        }
        // The exact name and Enter runs it.
        app.handle(key(KeyCode::F(5)));
        text(&mut app, "a");
        app.handle(key(KeyCode::Enter));
        assert!(app.confirm_run.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        assert_eq!(grid(&app).rows[0][0].as_deref(), Some("delete from t"));
        assert_eq!(app.history.len(), 1);
    }

    #[tokio::test]
    async fn production_typed_dialog_mouse() {
        let (mut app, _rx) = prod_app("drop table t").await;
        app.handle(key(KeyCode::F(5)));
        text(&mut app, "a"); // the right name: still, a click must not run it
        draw(&mut app);
        let inner = app
            .modal_area
            .unwrap()
            .inner(ratatui::layout::Margin::new(1, 1));
        for dy in 0..inner.height {
            app.handle(click(inner.x + 2, inner.y + dy)); // where Yes would be on row 2
        }
        assert!(app.confirm_run.is_some() && app.running.is_none());
        // The dialog shows what to type and no buttons.
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..30)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect();
        assert!(text.contains("type a to run: a "), "{text}");
        assert!(!text.contains("Yes (y)"), "{text}");
        // Paste goes into the name too.
        app.handle(AppMsg::Input(Event::Paste("x".into())));
        assert_eq!(
            app.confirm_run
                .as_ref()
                .unwrap()
                .typed
                .as_ref()
                .map(|t| t.text.as_str()),
            Some("ax")
        );
        // A click outside cancels.
        app.handle(click(0, 0));
        assert!(app.confirm_run.is_none() && app.running.is_none());
    }

    #[tokio::test]
    async fn production_writes_ask_y_n_reads_do_not() {
        for unsafe_mode in [false, true] {
            let (mut app, mut rx) = prod_app("insert into t values (1)").await;
            app.unsafe_mode = unsafe_mode;
            app.handle(key(KeyCode::F(5)));
            let c = app.confirm_run.as_ref().expect("dialog");
            assert_eq!((c.why, c.typed.as_ref()), (PROD_WRITE, None));
            // Enter cancels, y runs.
            app.handle(key(KeyCode::Enter));
            assert!(app.confirm_run.is_none() && app.running.is_none());
            app.handle(key(KeyCode::F(5)));
            app.handle(key(KeyCode::Char('y')));
            assert!(app.confirm_run.is_none() && app.running.is_some());
            app.handle(next(&mut rx).await);
            // UPDATE with WHERE and CREATE ask too; SELECT runs at once.
            for (sql, asks) in [
                ("update t set a = 1 where b = 2", true),
                ("create table x (a int)", true),
                ("select * from t", false),
            ] {
                app.editor.select_all();
                app.editor.cut();
                app.editor.insert_str(sql);
                app.handle(key(KeyCode::F(5)));
                assert_eq!(app.confirm_run.is_some(), asks, "{sql}");
                assert_eq!(app.running.is_some(), !asks, "{sql}");
                app.handle(key(KeyCode::Esc));
                if !asks {
                    app.handle(next(&mut rx).await);
                }
            }
        }
    }

    #[tokio::test]
    async fn production_read_only_has_no_dialog() {
        for sql in ["delete from t", "insert into t values (1)"] {
            let (mut app, mut rx) = connected_app().await; // read-only
            app.connections[0].group = Some("prod".into());
            app.editor.insert_str(sql);
            app.handle(key(KeyCode::F(5)));
            // The driver gets it (the real ones reject it on the session and client side).
            assert!(app.confirm_run.is_none() && app.running.is_some());
            app.handle(next(&mut rx).await);
        }
    }

    #[tokio::test]
    async fn non_production_write_runs_without_dialog() {
        let (mut app, _rx) = writable_app("insert into t values (1)").await;
        app.connections[0].group = Some("preprod".into());
        app.handle(key(KeyCode::F(5)));
        assert!(app.confirm_run.is_none() && app.running.is_some());
    }

    #[tokio::test]
    async fn one_query_at_a_time_cancel_and_stale_results() {
        let (mut app, mut rx) = connected_app().await;
        app.editor.insert_str("sleep");
        app.handle(key(KeyCode::F(5)));
        app.handle(key(KeyCode::F(5)));
        assert!(matches!(app.status, Status::Info(ref s) if s.contains("already running")));
        // Ctrl-C cancels instead of quitting; the driver's error is shown.
        app.focus = Panel::Schema;
        app.handle(ctrl('c'));
        assert!(!app.quit);
        let msg = next(&mut rx).await;
        app.handle(msg);
        if app.running.is_some() {
            app.handle(next(&mut rx).await);
        }
        assert!(app.running.is_none());
        assert!(
            matches!(&app.results.as_ref().unwrap().outcome, Outcome::Error(e) if e.contains("canceling"))
        );
        // Esc in Results cancels too.
        app.handle(key(KeyCode::F(5)));
        app.focus = Panel::Results;
        app.handle(key(KeyCode::Esc));
        loop {
            app.handle(next(&mut rx).await);
            if app.running.is_none() {
                break;
            }
        }
        // A result from before a disconnect is dropped.
        let old = app.generation;
        app.handle(key(KeyCode::F(5)));
        app.disconnect();
        assert!(app.running.is_none());
        app.results = None;
        app.handle(AppMsg::Query {
            generation: old,
            sql: "update".into(),
            connection: "a".into(),
            result: Ok(QueryResult::Affected(1)),
            elapsed: Duration::ZERO,
            database: None,
            source: Err(String::new()),
        });
        assert!(app.results.is_none());
    }

    #[tokio::test]
    async fn s_selects_from_table() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.handle(key(KeyCode::Down)); // shop
        app.handle(key(KeyCode::Right));
        app.handle(next(&mut rx).await);
        app.handle(key(KeyCode::Char('s'))); // on the schema: nothing
        assert!(app.editor.is_empty());
        app.handle(key(KeyCode::Down));
        app.editor.insert_str("select 2;");
        app.handle(key(KeyCode::Char('s')));
        assert_eq!(
            app.editor.lines(),
            [
                "select 2;",
                "SELECT * FROM \"shop\".\"customers\" LIMIT 100;"
            ]
        );
        app.handle(next(&mut rx).await);
        assert_eq!(
            grid(&app).rows[0][0].as_deref(),
            Some("SELECT * FROM \"shop\".\"customers\" LIMIT 100")
        );
        assert_eq!(app.focus, Panel::Schema);
    }

    #[tokio::test]
    async fn cell_popup_formats_json_and_xml() {
        let (mut app, _rx) = connected_app().await;
        let json = r#"{"a":[1,2,{"b":null}]}"#;
        let xml = r#"<r><a x="1">t</a><b/></r>"#;
        app.handle(AppMsg::Query {
            generation: app.generation,
            sql: "select".into(),
            connection: "a".into(),
            result: Ok(QueryResult::Rows {
                columns: vec!["j".into(), "x".into()],
                rows: vec![vec![Some(json.into()), Some(xml.into())]],
                truncated: false,
            }),
            elapsed: Duration::from_millis(1),
            database: None,
            source: Err(String::new()),
        });
        app.focus = Panel::Results;
        draw(&mut app);
        app.handle(key(KeyCode::Enter));
        let screen = screen_text(&mut app);
        assert!(screen.contains("Cell · json · f: raw"), "{screen}");
        assert!(screen.contains("│    1,"), "{screen}");
        assert!(screen.contains("│      \"b\": null"), "{screen}");
        app.handle(key(KeyCode::Char('y')));
        let pretty = app.copy.take().unwrap();
        assert!(pretty.starts_with("{\n  \"a\": [\n    1,"), "{pretty}");

        app.handle(key(KeyCode::Char('f')));
        let screen = screen_text(&mut app);
        assert!(screen.contains("Cell · raw · f: json"), "{screen}");
        assert!(screen.contains(json), "{screen}");
        app.handle(key(KeyCode::Char('y')));
        assert_eq!(app.copy.take().as_deref(), Some(json));
        app.handle(key(KeyCode::Char('f')));
        assert_eq!(app.cell_popup.as_ref().unwrap().shown().0, "json");
        app.handle(key(KeyCode::Esc));

        app.handle(key(KeyCode::Char('l')));
        app.handle(key(KeyCode::Enter));
        let screen = screen_text(&mut app);
        assert!(screen.contains("Cell · xml · f: raw"), "{screen}");
        assert!(screen.contains("│  <a x=\"1\">t</a>"), "{screen}");
        assert!(screen.contains("│  <b/>"), "{screen}");
    }

    #[tokio::test]
    async fn results_keys_mouse_and_copy() {
        let (mut app, _rx) = connected_app().await;
        app.handle(AppMsg::Query {
            generation: app.generation,
            sql: "select".into(),
            connection: "a".into(),
            result: Ok(QueryResult::Rows {
                columns: (0..10).map(|c| format!("c{c}")).collect(),
                rows: (0..100)
                    .map(|r| (0..10).map(|c| Some(format!("r{r}c{c}"))).collect())
                    .collect(),
                truncated: true,
            }),
            elapsed: Duration::from_millis(12),
            database: None,
            source: Err(String::new()),
        });
        app.focus = Panel::Results;
        draw(&mut app);
        for c in ['j', 'j', 'l'] {
            app.handle(key(KeyCode::Char(c)));
        }
        assert_eq!((grid(&app).row, grid(&app).col), (2, 1));
        app.handle(key(KeyCode::Char('G')));
        app.handle(key(KeyCode::End));
        assert_eq!((grid(&app).row, grid(&app).col), (99, 9));
        app.handle(key(KeyCode::Char('g')));
        app.handle(key(KeyCode::Home));
        app.handle(key(KeyCode::PageDown));
        let h = grid(&app).height;
        assert_eq!(grid(&app).row, h);

        app.handle(key(KeyCode::Char('y')));
        assert_eq!(app.copy.take(), Some(format!("r{h}c0")));
        app.handle(key(KeyCode::Char('Y')));
        assert!(
            app.copy
                .take()
                .unwrap()
                .starts_with(&format!("r{h}c0\tr{h}c1\t"))
        );
        app.handle(key(KeyCode::Enter));
        let p = app.cell_popup.as_ref().unwrap();
        assert_eq!(p.shown(), ("raw", format!("r{h}c0").as_str()));
        assert_eq!(p.scroll, 0);
        app.handle(key(KeyCode::Char('j')));
        assert_eq!(app.cell_popup.as_ref().unwrap().scroll, 1);
        app.handle(key(KeyCode::Char('f')));
        assert!(
            app.cell_popup.is_none(),
            "f on a plain value closes like any key"
        );

        // Inside the border: header on the first line, then data.
        let offset = grid(&app).row_offset;
        let r = app.panel_areas[3].1;
        app.handle(click(r.x + 1 + 9, r.y + 2 + 2));
        assert_eq!((grid(&app).row, grid(&app).col), (offset + 2, 1));
        app.handle(mouse(MouseEventKind::ScrollDown, 50, 20));
        assert_eq!(grid(&app).row_offset, offset + 3);
        app.handle(AppMsg::Input(Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 50,
            row: 20,
            modifiers: KeyModifiers::SHIFT,
        })));
        assert_eq!(grid(&app).col_offset, 1);
        assert_eq!(grid(&app).row, offset + 2);
    }

    fn rows_of(rows: &[&[Option<&str>]]) -> Vec<db::Row> {
        rows.iter()
            .map(|r| r.iter().map(|v| v.map(String::from)).collect())
            .collect()
    }

    /// A writable connection whose driver answers every "select…" with `columns`/`rows`;
    /// `sql` has run, Results has focus. The fake is returned for its UPDATE log.
    async fn edit_app(
        sql: &str,
        columns: &[&str],
        rows: Vec<db::Row>,
    ) -> (App, mpsc::UnboundedReceiver<AppMsg>, Arc<FakeDriver>) {
        let (mut app, mut rx) = connected_app().await;
        app.connections[0].read_only = false;
        let fake = Arc::new(FakeDriver::default());
        *fake.rows.lock().unwrap() = Some((columns.iter().map(|c| c.to_string()).collect(), rows));
        app.active.as_mut().unwrap().driver = fake.clone() as Arc<dyn Driver>;
        app.editor.insert_str(sql);
        app.editor.select_all(); // all of it, also with two statements
        app.handle(key(KeyCode::F(5)));
        app.handle(next(&mut rx).await);
        app.focus = Panel::Results;
        draw(&mut app);
        (app, rx, fake)
    }

    fn log(fake: &FakeDriver) -> Vec<String> {
        fake.log.lock().unwrap().clone()
    }

    fn popup_text(app: &App) -> String {
        app.edit_popup
            .as_ref()
            .expect("edit popup")
            .text
            .lines()
            .join("\n")
    }

    fn info(app: &App) -> String {
        match &app.status {
            Status::Info(s) | Status::Error(s) => s.clone(),
            Status::None => String::new(),
        }
    }

    #[tokio::test]
    async fn edit_cell_sends_one_update_and_changes_the_cell_in_place() {
        let rows: Vec<db::Row> = (1..=40)
            .map(|i| vec![Some(i.to_string()), Some(format!("n{i}"))])
            .collect();
        let (mut app, mut rx, fake) =
            edit_app("select * from customers", &["id", "name"], rows.clone()).await;
        for _ in 0..30 {
            app.handle(key(KeyCode::Char('j')));
        }
        app.handle(key(KeyCode::Char('l')));
        let offset = grid(&app).row_offset;
        assert!(offset > 0);
        app.show_help = true;
        app.handle(key(KeyCode::Char('c')));
        assert!(!app.show_help, "no other popup next to the edit popup");
        assert_eq!(popup_text(&app), "n31");
        let screen = screen_text(&mut app);
        assert!(screen.contains("Edit shop.customers.name"), "{screen}");
        assert!(screen.contains("Ctrl-S/Ctrl-Enter/F5: save"), "{screen}");
        // Typing, Enter is a newline, paste, and keys that are no-ops here.
        text(&mut app, "!");
        app.handle(key(KeyCode::Enter));
        app.handle(AppMsg::Input(Event::Paste("x\r\ny".into())));
        app.handle(key(KeyCode::F(2)));
        app.handle(click(0, 0));
        assert!(app.history_popup.is_none() && app.edit_popup.is_some());
        assert_eq!(popup_text(&app), "n31!\nx\ny");
        app.handle(ctrl('s'));
        assert!(app.edit_popup.is_none() && app.running.is_some());
        app.handle(next(&mut rx).await);
        let update =
            "UPDATE \"shop\".\"customers\" SET \"name\" = 'n31!\nx\ny' WHERE \"id\" = '31'";
        assert_eq!(log(&fake), [update]);
        // In place: same result, selection and scroll; only that cell changed.
        let g = grid(&app);
        assert_eq!((g.row, g.col, g.row_offset), (30, 1, offset));
        assert_eq!(g.rows[30][1].as_deref(), Some("n31!\nx\ny"));
        assert_eq!(g.rows.len(), 40);
        assert_eq!(&g.rows[..30], &rows[..30]);
        assert_eq!(info(&app), "saved shop.customers.name · 1 row updated");
        assert_eq!(app.history.last().unwrap().sql, update);

        // Ctrl-N saves NULL; then the NULL cell opened and saved empty is unchanged.
        app.handle(key(KeyCode::Char('c')));
        app.handle(ctrl('n'));
        app.handle(next(&mut rx).await);
        assert_eq!(
            log(&fake)[1],
            "UPDATE \"shop\".\"customers\" SET \"name\" = NULL WHERE \"id\" = '31'"
        );
        assert_eq!(grid(&app).rows[30][1], None);
        for save in [ctrl('s'), ctrl('n'), key(KeyCode::F(5))] {
            app.handle(key(KeyCode::Char('c')));
            assert_eq!(popup_text(&app), "");
            app.handle(save);
            assert!(app.edit_popup.is_none() && app.running.is_none());
            assert_eq!(info(&app), "unchanged · nothing saved");
        }
        // Esc and Ctrl-C cancel.
        app.handle(key(KeyCode::Char('h')));
        for cancel in [key(KeyCode::Esc), ctrl('c')] {
            app.handle(key(KeyCode::Char('c')));
            text(&mut app, "9");
            app.handle(cancel);
            assert!(app.edit_popup.is_none() && app.running.is_none() && !app.quit);
        }
        assert_eq!(log(&fake).len(), 2);

        // The key column itself: the WHERE has the old value, the next edit the new one.
        app.handle(key(KeyCode::Char('c')));
        app.handle(key(KeyCode::Backspace));
        app.handle(key(KeyCode::Backspace));
        text(&mut app, "99");
        app.handle(key(KeyCode::F(5)));
        app.handle(next(&mut rx).await);
        assert_eq!(
            log(&fake)[2],
            "UPDATE \"shop\".\"customers\" SET \"id\" = '99' WHERE \"id\" = '31'"
        );
        app.handle(key(KeyCode::Char('l')));
        app.handle(key(KeyCode::Char('c')));
        text(&mut app, "z");
        app.handle(AppMsg::Input(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL,
        ))));
        app.handle(next(&mut rx).await);
        assert_eq!(
            log(&fake)[3],
            "UPDATE \"shop\".\"customers\" SET \"name\" = 'z' WHERE \"id\" = '99'"
        );
    }

    #[tokio::test]
    async fn edit_cell_failures_leave_the_grid_alone() {
        let rows = rows_of(&[&[Some("1"), Some("Ada")], &[Some("2"), None]]);
        let (mut app, mut rx, fake) = edit_app(
            "select id, name from shop.customers",
            &["id", "name"],
            rows.clone(),
        )
        .await;
        app.handle(key(KeyCode::Char('l')));
        for (answer, want) in [
            (
                Ok(0),
                "row not found — it changed or was deleted; rerun the query",
            ),
            (Ok(3), "3 rows were updated, not 1"),
            (
                Err("value too long".to_string()),
                "not saved: value too long",
            ),
        ] {
            *fake.updated.lock().unwrap() = Some(answer);
            app.status = Status::None;
            app.handle(key(KeyCode::Char('c')));
            text(&mut app, "!");
            app.handle(ctrl('s'));
            app.handle(next(&mut rx).await);
            assert!(
                matches!(&app.status, Status::Error(e) if e.starts_with(want)),
                "{}",
                info(&app)
            );
            assert_eq!(grid(&app).rows, rows, "grid untouched");
            assert_eq!((grid(&app).row, grid(&app).col), (0, 1));
            // A database error brings the popup back with what was typed; "row not found"
            // and the others leave it closed.
            if want.starts_with("not saved") {
                assert_eq!(popup_text(&app), "Ada!");
                draw(&mut app);
                text(&mut app, "?");
                assert_eq!(popup_text(&app), "Ada!?", "the error does not eat the key");
                app.handle(key(KeyCode::Esc));
            }
            assert!(app.edit_popup.is_none(), "{want}");
        }
        assert_eq!(log(&fake).len(), 3);
        // A NUL cannot be saved: the popup stays with the text.
        app.status = Status::None;
        app.handle(key(KeyCode::Char('c')));
        app.handle(AppMsg::Input(Event::Paste("a\0b".into())));
        app.handle(ctrl('s'));
        assert!(matches!(&app.status, Status::Error(e) if e.contains("NUL")));
        assert_eq!(popup_text(&app), "Adaa\0b");
        assert_eq!(log(&fake).len(), 3);
    }

    #[tokio::test]
    async fn edit_cell_composite_key() {
        let rows = rows_of(&[&[Some("a"), Some("b'c"), Some("x")]]);
        let (mut app, mut rx, fake) = edit_app("select * from kv", &["k1", "k2", "v"], rows).await;
        app.handle(key(KeyCode::End));
        app.handle(key(KeyCode::Char('c')));
        text(&mut app, "y");
        app.handle(ctrl('s'));
        app.handle(next(&mut rx).await);
        assert_eq!(
            log(&fake),
            ["UPDATE \"shop\".\"kv\" SET \"v\" = 'xy' WHERE \"k1\" = 'a' AND \"k2\" = 'b''c'"]
        );
        assert_eq!(grid(&app).rows[0][2].as_deref(), Some("xy"));
    }

    #[tokio::test]
    async fn edit_cell_on_production_asks_with_the_update() {
        let rows = rows_of(&[&[Some("1"), Some("Ada")]]);
        let (mut app, mut rx, fake) =
            edit_app("select * from customers", &["id", "name"], rows).await;
        app.connections[0].group = Some("prod".into());
        app.handle(key(KeyCode::Char('l')));
        let update = "UPDATE \"shop\".\"customers\" SET \"name\" = 'Ada2' WHERE \"id\" = '1'";
        for (answer, runs) in [('n', false), ('y', true)] {
            app.handle(key(KeyCode::Char('c')));
            text(&mut app, "2");
            app.handle(ctrl('s'));
            let c = app.confirm_run.as_ref().expect("confirmation");
            assert_eq!((c.sql.as_str(), c.why), (update, PROD_WRITE));
            let screen = screen_text(&mut app);
            assert!(screen.contains("Write on production"), "{screen}");
            assert!(screen.contains(update), "{screen}");
            app.handle(key(KeyCode::Char(answer)));
            assert_eq!(app.running.is_some(), runs);
            if runs {
                app.handle(next(&mut rx).await);
                assert_eq!(log(&fake), [update]);
                assert_eq!(grid(&app).rows[0][1].as_deref(), Some("Ada2"));
            } else {
                assert!(log(&fake).is_empty() && app.pending_edit.is_none());
                assert!(info(&app).contains("not run"));
                assert_eq!(grid(&app).rows[0][1].as_deref(), Some("Ada"));
            }
        }
    }

    #[tokio::test]
    async fn edit_cell_refusals() {
        let rows = rows_of(&[&[Some("1"), Some("Ada")], &[None, Some("x")]]);
        let refused = |app: &App, why: &str| {
            assert!(app.edit_popup.is_none());
            let s = info(app);
            assert!(
                s.starts_with("cannot edit this cell: ") && s.contains(why),
                "{s}, want {why}"
            );
        };
        for (sql, why) in [
            (
                "select * from customers c join orders o on o.c = c.id",
                "a JOIN",
            ),
            (
                "select name as id, id as name from customers",
                "expression or alias",
            ),
            ("select * from totals", "shop.totals is a view"),
            ("select * from nopk", "shop.nopk has no primary key"),
            ("select * from kids", "child tables"),
            ("select * from missing", "table missing not found"),
            ("select name from customers", "do not match"),
            (
                "select * from customers; select * from customers",
                "more than one statement",
            ),
        ] {
            let (mut app, _rx, _) = edit_app(sql, &["id", "name"], rows.clone()).await;
            app.handle(key(KeyCode::Char('c')));
            refused(&app, why);
        }
        let (mut app, mut rx, fake) =
            edit_app("select * from customers", &["id", "name"], rows.clone()).await;
        // NULL key.
        app.handle(key(KeyCode::Char('j')));
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "primary key id is NULL");
        // Another database made current after the query.
        app.handle(key(KeyCode::Char('k')));
        app.active.as_mut().unwrap().database = Some("test".into());
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "from database postgres");
        app.active.as_mut().unwrap().database = Some("postgres".into());
        // Read-only connection.
        app.connections[0].read_only = true;
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "read-only connection");
        app.connections[0].read_only = false;
        // A query running.
        app.editor = TextArea::from(["sleep"]);
        app.handle(key(KeyCode::F(5)));
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "a query is running");
        app.handle(ctrl('c'));
        app.handle(next(&mut rx).await);
        assert!(log(&fake).is_empty());
        // A result from a read-only run stays not editable after the connection is writable.
        let (mut app, mut rx) = connected_app().await;
        let fake = Arc::new(FakeDriver::default());
        *fake.rows.lock().unwrap() = Some((vec!["id".into(), "name".into()], rows));
        app.active.as_mut().unwrap().driver = fake.clone() as Arc<dyn Driver>;
        app.editor.insert_str("select * from customers");
        app.handle(key(KeyCode::F(5)));
        app.handle(next(&mut rx).await);
        app.focus = Panel::Results;
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "read-only connection");
        app.connections[0].read_only = false;
        app.handle(key(KeyCode::Char('c')));
        refused(&app, "read-only connection");
    }

    #[test]
    fn click_and_wheel_in_editor() {
        let mut app = drawn_app();
        app.editor = (0..50).map(|i| format!("line {i}")).collect();
        draw(&mut app);
        // Editor area at 100x30: x 30..100, y 0..11, text from (31, 1).
        app.handle(click(31 + 3, 1 + 2));
        assert_eq!(app.focus, Panel::Editor);
        assert_eq!(app.editor.cursor(), (2, 3));
        app.handle(mouse(MouseEventKind::ScrollDown, 50, 5));
        draw(&mut app);
        assert_eq!(app.editor.scroll_offset().0, 3);
        app.handle(click(31, 1));
        assert_eq!(app.editor.cursor(), (3, 0));
    }

    #[test]
    fn panel_at_hits_each_panel() {
        // 100x30: left column 30 wide, status bar on row 29.
        let app = drawn_app();
        assert_eq!(app.panel_at(1, 1), Some(Panel::Connections));
        assert_eq!(app.panel_at(1, 27), Some(Panel::Schema));
        assert_eq!(app.panel_at(50, 1), Some(Panel::Editor));
        assert_eq!(app.panel_at(99, 28), Some(Panel::Results));
        assert_eq!(app.panel_at(50, 29), None);
        assert_eq!(app.panel_at(200, 1), None);
    }

    #[test]
    fn click_focuses_panel() {
        let mut app = drawn_app();
        app.handle(click(50, 27));
        assert_eq!(app.focus, Panel::Results);
    }

    #[test]
    fn env_var_name() {
        assert_eq!(password_env("prod"), "DBXCTR_PASSWORD_PROD");
        assert_eq!(password_env("local-pg 2"), "DBXCTR_PASSWORD_LOCAL_PG_2");
        assert_eq!(password_env("Ünï.db"), "DBXCTR_PASSWORD__N__DB");
    }

    #[tokio::test]
    async fn password_prompt_takes_keys_and_cancels() {
        let (mut app, mut rx) = new_app();
        app.connections = vec![conn("no such env var here")];
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Enter));
        app.handle(next(&mut rx).await); // keyring: nothing saved
        assert!(app.password_prompt.is_some());
        app.handle(AppMsg::Input(Event::Paste("p\r\n".into())));
        assert_eq!(app.password_prompt.as_ref().unwrap().input.text, "p");
        app.handle(key(KeyCode::Backspace));
        for c in ['q', '1', 'x'] {
            app.handle(key(KeyCode::Char(c)));
        }
        app.handle(key(KeyCode::Backspace));
        assert_eq!(app.password_prompt.as_ref().unwrap().input.text, "q1");
        assert!(!app.quit);
        app.handle(key(KeyCode::Esc));
        assert!(app.password_prompt.is_none());
        assert!(app.connecting.is_none());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("db-xctr-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn with_keyring(app: &mut App) -> Arc<FakeKeyring> {
        let k = Arc::new(FakeKeyring::default());
        app.secrets = k.clone();
        k
    }

    fn keyring_entries(k: &FakeKeyring) -> Vec<(String, String)> {
        k.entries.lock().unwrap().clone().into_iter().collect()
    }

    fn text(app: &mut App, s: &str) {
        for c in s.chars() {
            app.handle(key(KeyCode::Char(c)));
        }
    }

    /// Waits for the next keyring message and handles it.
    async fn keyring_done(app: &mut App, rx: &mut mpsc::UnboundedReceiver<AppMsg>) {
        loop {
            let m = next(rx).await;
            let done = matches!(m, AppMsg::Keyring { .. } | AppMsg::KeyringLookup { .. });
            app.handle(m);
            if done {
                return;
            }
        }
    }

    #[tokio::test]
    async fn form_add_edit_rename_delete() {
        let dir = temp_dir("form");
        let path = dir.join("connections.toml");
        let (mut app, mut rx) = new_app();
        let k = with_keyring(&mut app);
        app.config_path = Some(path.clone());
        draw(&mut app);

        // Add: validation errors stay in the form.
        app.handle(key(KeyCode::Char('a')));
        app.handle(key(KeyCode::Enter));
        assert_eq!(
            app.form.as_ref().unwrap().message,
            Some((true, "name is empty".into()))
        );
        text(&mut app, "pg one");
        for (field, value) in [(4, "me"), (9, "s3cret")] {
            app.form.as_mut().unwrap().focus = field;
            text(&mut app, value);
        }
        app.handle(key(KeyCode::Enter));
        assert!(app.form.is_none());
        let saved = config::load(&path).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0].port, saved[0].user.as_str()), (5432, "me"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("s3cret"));
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(keyring_entries(&k), [("pg one".into(), "s3cret".into())]);

        // Duplicate name.
        app.handle(key(KeyCode::Char('a')));
        text(&mut app, "pg one");
        app.handle(key(KeyCode::Enter));
        assert!(
            app.form
                .as_ref()
                .unwrap()
                .message
                .as_ref()
                .unwrap()
                .1
                .contains("exists")
        );
        app.handle(key(KeyCode::Esc));
        assert!(app.form.is_none());

        // Edit the open connection: it is disconnected, renamed, and the password moves.
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 0,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        app.handle(key(KeyCode::Char('e')));
        assert_eq!(app.form.as_ref().unwrap().name, "pg one");
        text(&mut app, "!");
        app.handle(key(KeyCode::Enter));
        assert!(app.active.is_none());
        assert_eq!(config::load(&path).unwrap()[0].name, "pg one!");
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(keyring_entries(&k), [("pg one!".into(), "s3cret".into())]);

        // Delete asks first; n keeps it, y deletes it and its password.
        app.handle(key(KeyCode::Char('x')));
        app.handle(key(KeyCode::Char('n')));
        assert_eq!(app.connections.len(), 1);
        app.handle(key(KeyCode::Char('x')));
        assert!(app.confirm_delete.is_some());
        app.handle(key(KeyCode::Char('y')));
        assert!(app.connections.is_empty());
        assert!(config::load(&path).unwrap().is_empty());
        keyring_done(&mut app, &mut rx).await;
        assert!(keyring_entries(&k).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn delete_before_open_connection_shifts_its_index() {
        let dir = temp_dir("shift");
        let (mut app, mut rx) = connected_app().await;
        app.config_path = Some(dir.join("connections.toml"));
        app.conn_list.select(Some(0));
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 1,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        app.handle(key(KeyCode::Char('x')));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(app.active.as_ref().unwrap().index, 0);
        assert_eq!(app.connections[0].name, "b");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn form_mouse_and_test_connection() {
        let (mut app, mut rx) = new_app();
        app.handle(key(KeyCode::Char('a')));
        draw(&mut app);
        let inner = app
            .modal_area
            .unwrap()
            .inner(ratatui::layout::Margin::new(1, 1));
        // A click on the Kind row toggles it; the port follows.
        app.handle(click(inner.x + 20, inner.y + 1));
        assert_eq!(app.form.as_ref().unwrap().port, "3306");
        // A click outside the form does not close it.
        app.handle(click(0, 0));
        assert!(app.form.is_some());
        let f = app.form.as_mut().unwrap();
        (f.name, f.user, f.host, f.port) = ("t".into(), "u".into(), "127.0.0.1".into(), "1".into());
        // [ Test ] on the button row: nothing listens on port 1.
        app.handle(click(inner.x + 10, inner.y + form::BUTTON_ROW as u16));
        assert!(app.form.as_ref().unwrap().test_seq.is_some());
        loop {
            let m = next(&mut rx).await;
            let done = matches!(m, AppMsg::TestConnection { .. });
            app.handle(m);
            if done {
                break;
            }
        }
        let f = app.form.as_ref().unwrap();
        assert!(f.message.as_ref().is_some_and(|m| m.0), "{:?}", f.message);
        // [ Cancel ].
        app.handle(click(inner.x + 20, inner.y + form::BUTTON_ROW as u16));
        assert!(app.form.is_none());
    }

    #[test]
    fn form_renders() {
        let (mut app, _rx) = new_app();
        app.connections = vec![conn("a")];
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Char('e')));
        app.form.as_mut().unwrap().message = Some((true, "port must be a number".into()));
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let screen: String = (0..30)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|p| buf[p].symbol().to_string())
            .collect();
        for s in [
            "Edit connection",
            "Name            a",
            "Kind            postgres",
            "Read-only       [x]",
            "TLS             disable",
            "Save password   [x]",
            "empty: keep saved",
            "port must be a number",
            "[ Save ] [ Test ] [ Cancel ]",
            "Ctrl-T: test",
        ] {
            assert!(screen.contains(s), "missing {s}");
        }
    }

    #[tokio::test]
    async fn password_lookup_env_then_keyring_then_prompt() {
        let (mut app, mut rx) = new_app();
        let k = with_keyring(&mut app);
        let env_name = format!("env-first-{}", std::process::id());
        app.connections = vec![conn(&env_name), conn("in-keyring"), conn("nowhere")];
        k.set("in-keyring", "pw").unwrap();
        k.set(&env_name, "from-keyring").unwrap();
        // SAFETY: a name only this test uses; no other thread reads it.
        unsafe { std::env::set_var(password_env(&env_name), "from-env") };
        // Env var: connects at once, no keyring lookup.
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.connecting, Some(0));
        unsafe { std::env::remove_var(password_env(&env_name)) };
        // Keyring: connects after the lookup, no prompt.
        app.conn_list.select(Some(1));
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.connecting, Some(0));
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(app.connecting, Some(1));
        assert!(app.password_prompt.is_none());
        // Neither: the prompt.
        app.conn_list.select(Some(2));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(app.password_prompt.as_ref().map(|p| p.index), Some(2));
    }

    #[tokio::test]
    async fn prompt_saves_to_keyring_after_connect() {
        let (mut app, mut rx) = new_app();
        let k = with_keyring(&mut app);
        app.connections = vec![conn("p")];
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        text(&mut app, "pw");
        app.handle(key(KeyCode::Tab));
        assert!(app.password_prompt.as_ref().unwrap().save);
        app.handle(key(KeyCode::Enter));
        // Nothing is stored before the connect succeeds.
        assert!(keyring_entries(&k).is_empty());
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 0,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(keyring_entries(&k), [("p".into(), "pw".into())]);
        assert!(matches!(app.status, Status::Info(ref s) if s.contains("saved in keyring")));
    }

    #[tokio::test]
    async fn keyring_unavailable_falls_back_to_prompt_with_one_note() {
        let (mut app, mut rx) = new_app();
        app.secrets = Arc::new(FakeKeyring {
            unavailable: true,
            ..Default::default()
        });
        app.connections = vec![conn("k")];
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        assert!(app.password_prompt.is_some());
        assert!(
            matches!(app.status, Status::Info(ref s) if s.starts_with("keyring unavailable") && s.ends_with("(no secret service)"))
        );
        // The second failure says nothing new.
        app.status = Status::None;
        app.handle(key(KeyCode::Esc));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        assert!(app.password_prompt.is_some());
        assert!(matches!(app.status, Status::None));
    }

    #[tokio::test]
    async fn history_records_filters_and_inserts() {
        let dir = temp_dir("history");
        let (mut app, mut rx) = connected_app().await;
        app.history_path = Some(dir.join("history.jsonl"));
        for sql in ["select 1", "fail", "SELECT name"] {
            app.execute(sql.into());
            app.handle(next(&mut rx).await);
        }
        let saved = history::load(app.history_path.as_ref().unwrap()).unwrap();
        assert_eq!(saved.len(), 3);
        assert_eq!((saved[1].sql.as_str(), saved[1].ok), ("fail", false));
        assert_eq!(saved[0].connection, "a");

        app.focus = Panel::Editor;
        app.editor.insert_str("-- ");
        app.handle(key(KeyCode::F(2)));
        let h = app.history_popup.as_ref().unwrap();
        assert_eq!(h.matches, [2, 1, 0]); // newest first
        text(&mut app, "sel");
        assert_eq!(app.history_popup.as_ref().unwrap().matches, [2, 0]);
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        assert!(app.history_popup.is_none());
        assert_eq!(app.editor.lines(), ["-- select 1"]);
        assert!(app.running.is_none(), "insert must not run");

        // Mouse: the wheel scrolls, a click selects, a second click on it inserts.
        for i in 0..50 {
            app.history.push(history::Entry {
                ts: "2026-01-01T00:00:00Z".into(),
                connection: "a".into(),
                sql: format!("select {i}"),
                ok: true,
                ms: 0,
            });
        }
        app.handle(key(KeyCode::F(2)));
        draw(&mut app);
        let inner = app
            .modal_area
            .unwrap()
            .inner(ratatui::layout::Margin::new(1, 1));
        app.handle(mouse(MouseEventKind::ScrollDown, inner.x + 5, inner.y + 5));
        assert_eq!(app.history_popup.as_ref().unwrap().offset, 3);
        app.handle(click(inner.x + 5, inner.y + 1)); // first list row
        assert_eq!(app.history_popup.as_ref().unwrap().selected, 3);
        app.handle(click(inner.x + 5, inner.y + 1));
        assert!(app.history_popup.is_none());
        assert_eq!(app.editor.lines(), ["-- select 1select 46"]);
        // A click outside closes it.
        app.handle(key(KeyCode::F(2)));
        app.handle(click(0, 0));
        assert!(app.history_popup.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn csv_export_writes_refuses_overwrite_and_warns_on_truncation() {
        let dir = temp_dir("export");
        let (mut app, _rx) = connected_app().await;
        app.focus = Panel::Results;
        app.handle(key(KeyCode::Char('e')));
        assert!(app.export.is_none(), "no result yet");
        app.handle(AppMsg::Query {
            generation: app.generation,
            sql: "select".into(),
            connection: "a".into(),
            result: Ok(QueryResult::Rows {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec![Some("x,y".into()), None]],
                truncated: true,
            }),
            elapsed: Duration::ZERO,
            database: None,
            source: Err(String::new()),
        });
        app.handle(key(KeyCode::Char('e')));
        let default = app.export.as_ref().unwrap().path.text.clone();
        assert!(
            default.starts_with("./result-") && default.ends_with(".csv"),
            "{default}"
        );
        let file = dir.join("out.csv");
        app.export.as_mut().unwrap().path = LineEdit::default();
        app.handle(AppMsg::Input(Event::Paste(file.display().to_string())));
        app.handle(key(KeyCode::Enter));
        assert!(app.export.is_none());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "a,b\r\n\"x,y\",\r\n"
        );
        assert!(
            matches!(app.status, Status::Info(ref s) if s.contains("exported 1 rows to") && s.contains("cut at 1 rows")),
        );
        // Again: the file exists, so Enter asks first; the second Enter overwrites.
        std::fs::write(&file, "keep").unwrap();
        app.handle(key(KeyCode::Char('e')));
        app.export.as_mut().unwrap().path = LineEdit::new(file.display().to_string());
        app.handle(key(KeyCode::Enter));
        assert!(app.export.as_ref().unwrap().confirm);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        draw(&mut app);
        let inner = app
            .modal_area
            .unwrap()
            .inner(ratatui::layout::Margin::new(1, 1));
        app.handle(click(inner.x + 2, inner.y + 2)); // [ Export ]
        assert!(app.export.is_none());
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("a,b"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn connect_loads_root_and_expand_loads_table() {
        let (mut app, mut rx) = connected_app().await;
        assert!(matches!(app.status, Status::Info(ref s) if s == "connected to a"));
        app.handle(key(KeyCode::Char('2')));
        app.handle(key(KeyCode::Right)); // postgres is open: into shop
        app.handle(key(KeyCode::Right));
        app.handle(next(&mut rx).await);
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        app.handle(next(&mut rx).await);
        // postgres, shop, customers, id, name, totals, test
        assert_eq!(app.tree.rows().len(), 7);

        // A result from before a disconnect is dropped.
        app.handle(key(KeyCode::Char('r')));
        app.handle(key(KeyCode::Char('1')));
        app.handle(key(KeyCode::Char('d')));
        assert!(app.active.is_none());
        app.handle(next(&mut rx).await);
        assert!(app.tree.rows().is_empty());
    }

    #[tokio::test]
    async fn connect_error_shows_until_next_key() {
        let (mut app, _rx) = connected_app().await;
        app.status_width = 100;
        app.disconnect();
        app.connecting = Some(1);
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 1,
            result: Err("refused".into()),
        });
        assert!(matches!(app.status, Status::Error(ref e) if e == "b: refused"));
        assert!(app.connecting.is_none());
        // Short error: the key both clears it and acts.
        app.handle(key(KeyCode::Char('2')));
        assert!(matches!(app.status, Status::None));
        assert_eq!(app.focus, Panel::Schema);
    }

    fn tree_labels(app: &App) -> Vec<String> {
        app.tree
            .rows()
            .iter()
            .map(|r| {
                let name = match r.node.map(|n| &n.item) {
                    Some(
                        SchemaNode::Database { name }
                        | SchemaNode::Schema { name }
                        | SchemaNode::Table { name, .. }
                        | SchemaNode::Column { name, .. },
                    ) => name.as_str(),
                    _ => "…",
                };
                format!("{}{name}", " ".repeat(r.depth))
            })
            .collect()
    }

    fn screen_text(app: &mut App) -> String {
        let buf = render(app, 100, 30);
        (0..30)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    fn active(app: &App) -> &Active {
        app.active.as_ref().unwrap()
    }

    /// Answers the next browsing connect with `FakeDriver::on(database)`.
    async fn open_fake_db(app: &mut App, rx: &mut mpsc::UnboundedReceiver<AppMsg>) {
        let AppMsg::DbConnected {
            generation,
            database,
            ..
        } = next(rx).await
        else {
            panic!("expected a browsing connect");
        };
        app.handle(AppMsg::DbConnected {
            generation,
            result: Ok(FakeDriver::on(&database)),
            database,
        });
    }

    #[tokio::test]
    async fn without_database_all_databases_and_the_current_one_open() {
        let (mut app, _rx) = connected_app().await;
        assert_eq!(tree_labels(&app), ["postgres", " shop", "test"]);
        assert_eq!(app.tree.selected(), Some(0));
        assert_eq!(active(&app).database.as_deref(), Some("postgres"));
        assert_eq!(active(&app).dbs.len(), 1, "no connection before an expand");
        assert_eq!(app.cache.schemas, ["shop"]);
        app.status = Status::None;
        let s = screen_text(&mut app);
        assert!(s.contains("▾ postgres (current)"), "{s}");
        assert!(s.contains("▸ test "), "{s}");
        assert!(s.contains("a/postgres (postgres, read-only)"), "{s}");
    }

    #[tokio::test]
    async fn reload_database_keeps_its_connection_and_open_nodes() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.tree.move_by(1); // shop
        app.handle(key(KeyCode::Enter));
        app.handle(next(&mut rx).await);
        let open = tree_labels(&app);
        assert!(open.len() > 3, "{open:?}");
        app.tree.select(0);
        let dbs = active(&app).dbs.len();
        app.handle(key(KeyCode::Char('r')));
        assert_eq!(
            tree_labels(&app),
            open,
            "nothing collapses while it reloads"
        );
        // The database's children come over its open connection: no new connect.
        let msg = next(&mut rx).await;
        assert!(
            matches!(&msg, AppMsg::Children { path, .. } if *path == Load::root(Some("postgres".into()))),
            "expected the database's children"
        );
        app.handle(msg);
        // shop was open: it reloads too and stays open.
        let msg = next(&mut rx).await;
        assert!(matches!(&msg, AppMsg::Children { .. }));
        app.handle(msg);
        assert_eq!(tree_labels(&app), open);
        assert_eq!(active(&app).dbs.len(), dbs);
        assert_eq!(app.tree.selected(), Some(0));
        app.status = Status::None;
        assert!(screen_text(&mut app).contains("▾ postgres (current)"));
    }

    #[tokio::test]
    async fn with_database_only_that_one_at_the_root() {
        let (mut app, mut rx) = new_app();
        app.connections = vec![ConnectionConfig {
            database: Some("test".into()),
            ..conn("a")
        }];
        app.handle(AppMsg::Connected {
            generation: 0,
            index: 0,
            result: Ok(FakeDriver::on("test")),
        });
        for _ in 0..2 {
            app.handle(next(&mut rx).await);
        }
        assert_eq!(tree_labels(&app), ["test", " shop", " test_only"]);
        assert_eq!(active(&app).database.as_deref(), Some("test"));
        assert_eq!(app.cache.schemas, ["shop", "test_only"]);
    }

    #[tokio::test]
    async fn expanding_another_database_opens_a_connection_lazily() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.tree.select(2); // test
        app.handle(key(KeyCode::Right));
        assert_eq!(tree_labels(&app)[3], " …");
        assert!(matches!(active(&app).dbs.get("test"), Some(None)));
        open_fake_db(&mut app, &mut rx).await;
        app.handle(next(&mut rx).await);
        assert_eq!(
            tree_labels(&app),
            ["postgres", " shop", "test", " shop", " test_only"]
        );
        // Browsing only: queries and completion stay on postgres.
        let a = active(&app);
        assert_eq!(a.database.as_deref(), Some("postgres"));
        assert!(Arc::ptr_eq(&a.driver, a.dbs["postgres"].as_ref().unwrap()));
        assert_eq!(app.cache.schemas, ["shop"]);
        // Its tables load through its own connection.
        app.tree.select(4);
        app.handle(key(KeyCode::Right));
        app.handle(next(&mut rx).await);
        assert_eq!(tree_labels(&app)[5], "  customers");
        // `s` there does not run on the current database.
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Char('s')));
        assert!(app.editor.is_empty() && app.running.is_none());
        assert!(matches!(app.status, Status::Info(ref s) if s.contains("in database test")));
    }

    #[tokio::test]
    async fn a_database_that_cannot_be_opened_shows_an_error() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.tree.select(2);
        app.handle(key(KeyCode::Right));
        let AppMsg::DbConnected { generation, .. } = next(&mut rx).await else {
            panic!("expected a browsing connect");
        };
        app.handle(AppMsg::DbConnected {
            generation,
            database: "test".into(),
            result: Err("permission denied for database \"test\"".into()),
        });
        assert!(
            matches!(app.status, Status::Error(ref e) if e.starts_with("test: permission denied"))
        );
        assert_eq!(tree_labels(&app), ["postgres", " shop", "test"]);
        assert!(!active(&app).dbs.contains_key("test"));
        // Right tries again.
        app.handle(key(KeyCode::Right));
        assert!(matches!(active(&app).dbs.get("test"), Some(None)));
    }

    #[tokio::test]
    async fn enter_on_a_database_switches_to_it() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        // Refused while a query runs; nothing opens.
        app.editor.insert_str("sleep");
        app.handle(key(KeyCode::F(5)));
        app.focus = Panel::Schema;
        app.tree.select(2);
        app.handle(key(KeyCode::Enter));
        assert!(matches!(app.status, Status::Info(ref s) if s.contains("a query is running")));
        assert_eq!(active(&app).database.as_deref(), Some("postgres"));
        assert_eq!(tree_labels(&app).len(), 3);
        app.handle(ctrl('c'));
        while app.running.is_some() {
            app.handle(next(&mut rx).await);
        }

        // Enter: opens the connection, then makes it current.
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.switch_to.as_deref(), Some("test"));
        open_fake_db(&mut app, &mut rx).await;
        let a = active(&app);
        assert_eq!(a.database.as_deref(), Some("test"));
        assert!(Arc::ptr_eq(&a.driver, a.dbs["test"].as_ref().unwrap()));
        assert!(matches!(app.status, Status::Info(ref s) if s == "using database test"));
        // The cache was reset; it gets the schema names when the root arrives.
        assert!(app.cache.schemas.is_empty() && app.cache.tables.is_empty());
        app.handle(next(&mut rx).await);
        assert_eq!(app.cache.schemas, ["shop", "test_only"]);
        // A cache load from postgres that ends late is dropped.
        app.handle(AppMsg::SchemaTables {
            generation: app.generation,
            database: Some("postgres".into()),
            schema: "old".into(),
            result: Ok(BTreeMap::new()),
        });
        assert!(!app.cache.tables.contains_key("old"));
        app.status = Status::None;
        let s = screen_text(&mut app);
        assert!(s.contains("▾ test (current)") && !s.contains("postgres (current)"));
        assert!(s.contains("a/test (postgres, read-only)"), "{s}");

        // Enter on the current database only closes and opens it.
        app.handle(key(KeyCode::Enter));
        assert_eq!(tree_labels(&app), ["postgres", " shop", "test"]);
        assert_eq!(active(&app).database.as_deref(), Some("test"));
        // Back to postgres: its connection is open, so at once.
        app.tree.select(0);
        app.handle(key(KeyCode::Enter));
        assert_eq!(active(&app).database.as_deref(), Some("postgres"));
        assert!(app.switch_to.is_none());
        assert_eq!(app.cache.schemas, ["shop"]);
    }

    #[tokio::test]
    async fn switching_restarts_sqls_and_ignores_older_starts() {
        let (mut app, mut rx) = connected_app().await;
        with_fake_lsp(&mut app);
        app.sqls = Some(PathBuf::from("no/such/dir/sqls"));
        app.active
            .as_mut()
            .unwrap()
            .dbs
            .insert("test".into(), Some(FakeDriver::on("test")));
        let epoch = app.lsp_epoch;
        app.use_database("test".into());
        assert!(app.lsp.is_none() && app.lsp_starting);
        assert_eq!(app.lsp_epoch, epoch + 1);
        app.handle(AppMsg::LspStarted {
            generation: app.generation,
            epoch,
            result: Err("old start".into()),
        });
        assert!(app.lsp_starting, "an older start does not count");
        pump(&mut app, &mut rx, |a| !a.lsp_starting).await;
        assert!(
            matches!(app.status, Status::Info(ref s) if s.contains("built-in completion only"))
        );
    }

    #[tokio::test]
    async fn disconnect_closes_every_database_connection() {
        let (mut app, mut rx) = connected_app().await;
        let test = FakeDriver::on("test");
        let weak = [Arc::downgrade(&test), Arc::downgrade(&active(&app).driver)];
        app.handle(AppMsg::DbConnected {
            generation: app.generation,
            database: "test".into(),
            result: Ok(test),
        });
        // The cache load of public and the schemas of test; their tasks are done.
        for _ in 0..2 {
            app.handle(rx.recv().await.unwrap());
        }
        assert_eq!(active(&app).dbs.len(), 2);
        let old = app.generation;
        app.focus = Panel::Connections;
        app.handle(key(KeyCode::Char('d')));
        assert!(
            weak.iter().all(|w| w.upgrade().is_none()),
            "a connection is still open"
        );
        // One that finishes opening after the disconnect is closed too.
        let late = FakeDriver::on("test");
        let w = Arc::downgrade(&late);
        app.handle(AppMsg::DbConnected {
            generation: old,
            database: "test".into(),
            result: Ok(late),
        });
        assert!(w.upgrade().is_none());
    }

    #[tokio::test]
    async fn rows_hit_and_click_toggles() {
        // 100x30: Connections rows start at y=1, Schema border at y=12, rows from y=13.
        let (mut app, mut rx) = connected_app().await;
        assert_eq!(app.row_at(Panel::Connections, 5, 1), Some(0));
        assert_eq!(app.row_at(Panel::Connections, 5, 2), Some(1));
        assert_eq!(app.row_at(Panel::Connections, 5, 3), None);
        assert_eq!(app.row_at(Panel::Connections, 0, 1), None); // border
        // postgres, shop, test
        assert_eq!(app.row_at(Panel::Schema, 5, 13), Some(0));
        assert_eq!(app.row_at(Panel::Schema, 5, 15), Some(2));
        assert_eq!(app.row_at(Panel::Schema, 5, 16), None);

        app.handle(click(5, 2));
        assert_eq!(app.conn_list.selected(), Some(1));
        assert_eq!(app.focus, Panel::Connections);

        // Click on the arrow of "shop" (depth 1) expands it; the second click of a
        // double-click does not collapse it again.
        app.handle(click(3, 14));
        app.handle(click(3, 14));
        assert_eq!(app.focus, Panel::Schema);
        app.handle(next(&mut rx).await);
        assert_eq!(app.tree.rows().len(), 5);
        // Click on an unselected row selects, a click on the selected row toggles.
        app.handle(click(10, 15));
        assert_eq!(app.tree.selected(), Some(2));
        assert_eq!(app.tree.rows().len(), 5);
        app.last_click = None;
        app.handle(click(10, 15));
        app.handle(next(&mut rx).await);
        assert_eq!(app.tree.rows().len(), 7);
        // A click on a database that is not current only expands it (no switch).
        app.last_click = None;
        app.handle(click(1, 19));
        assert_eq!(app.tree.selected_database().as_deref(), Some("test"));
        let a = app.active.as_ref().unwrap();
        assert_eq!(a.database.as_deref(), Some("postgres"));
        assert!(matches!(a.dbs.get("test"), Some(None)), "opening");
        assert!(app.switch_to.is_none());
    }

    fn grouped(names: &[(&str, Option<&str>)]) -> Vec<ConnectionConfig> {
        names
            .iter()
            .map(|&(n, g)| ConnectionConfig {
                group: g.map(Into::into),
                ..conn(n)
            })
            .collect()
    }

    /// prod: p1, p2; test: t1. Rows: prod, p1, p2, test, t1.
    fn grouped_app() -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (mut app, rx) = new_app();
        app.connections = grouped(&[
            ("p1", Some("prod")),
            ("t1", Some("test")),
            ("p2", Some("prod")),
        ]);
        app.conn_move(0);
        (app, rx)
    }

    #[test]
    fn conn_rows_order() {
        let c = grouped(&[
            ("a", None),
            ("b", Some("test")),
            ("c", Some("prod")),
            ("d", None),
            ("e", Some("test")),
        ]);
        use ConnRow::*;
        let none = BTreeSet::new();
        assert_eq!(
            conn_rows(&c, &none),
            [
                Conn(0),
                Conn(3),
                Group("test"),
                Conn(1),
                Conn(4),
                Group("prod"),
                Conn(2)
            ]
        );
        assert!(conn_rows(&[], &none).is_empty());
        // A collapsed group keeps its header only; a stale name changes nothing.
        let collapsed = BTreeSet::from(["test".to_string(), "gone".to_string()]);
        assert_eq!(
            conn_rows(&c, &collapsed),
            [Conn(0), Conn(3), Group("test"), Group("prod"), Conn(2)]
        );
    }

    #[test]
    fn keys_stop_on_group_headers_and_fold() {
        let (mut app, _rx) = grouped_app();
        let sel = |app: &mut App, k| {
            app.handle(key(k));
            (app.conn_list.selected(), app.selected_connection())
        };
        assert_eq!(app.conn_list.selected(), Some(1)); // first connection, under its header
        assert_eq!(sel(&mut app, KeyCode::Up), (Some(0), None)); // header at the top
        assert_eq!(sel(&mut app, KeyCode::Up), (Some(0), None));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(1), Some(0)));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(2), Some(2)));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(3), None)); // header in the middle
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(4), Some(1)));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(4), Some(1))); // bottom
        // Left on a connection goes to its header; Left on the header collapses it.
        assert_eq!(sel(&mut app, KeyCode::Left), (Some(3), None));
        assert_eq!(sel(&mut app, KeyCode::Left), (Some(3), None));
        assert!(app.collapsed.contains("test"));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(3), None)); // nothing below
        // Enter and Space toggle, Right expands, Left collapses; all stay on the header.
        for (k, collapsed) in [
            (KeyCode::Enter, false),
            (KeyCode::Enter, true),
            (KeyCode::Char(' '), false),
            (KeyCode::Char(' '), true),
            (KeyCode::Right, false),
            (KeyCode::Right, false),
            (KeyCode::Left, true),
        ] {
            assert_eq!(sel(&mut app, k), (Some(3), None), "{k:?}");
            assert_eq!(app.collapsed.contains("test"), collapsed, "{k:?}");
        }
        assert!(app.connecting.is_none());
        // Collapse prod from its header: rows prod, test.
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Left));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(1), None));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(1), None));
        assert_eq!(sel(&mut app, KeyCode::Right), (Some(1), None));
        assert_eq!(sel(&mut app, KeyCode::Down), (Some(2), Some(1)));
        assert_eq!(sel(&mut app, KeyCode::Up), (Some(1), None));
        assert_eq!(sel(&mut app, KeyCode::Up), (Some(0), None));
    }

    #[test]
    fn connection_keys_on_a_header_do_nothing() {
        let (mut app, _rx) = grouped_app();
        app.conn_list.select(Some(0)); // prod header
        for k in [KeyCode::Char('e'), KeyCode::Char('x'), KeyCode::Char('d')] {
            app.handle(key(k));
        }
        assert!(app.form.is_none() && app.confirm_delete.is_none());
        assert!(app.connecting.is_none() && app.active.is_none());
        assert_eq!(app.connections.len(), 3);
        // Enter folds instead of connecting.
        app.handle(key(KeyCode::Enter));
        assert!(app.connecting.is_none() && app.password_prompt.is_none());
        assert!(app.collapsed.contains("prod"));
        // `a` still opens an empty form.
        app.handle(key(KeyCode::Char('a')));
        assert_eq!(app.form.as_ref().unwrap().editing, None);
    }

    #[test]
    fn click_on_group_header_toggles() {
        // Rows from y=1: prod, p1, p2, test, t1.
        let (mut app, _rx) = grouped_app();
        draw(&mut app);
        app.handle(click(5, 3)); // p2
        assert_eq!(app.selected_connection(), Some(2));
        // A double-click on the header collapses once; the selection moves to it.
        app.handle(click(5, 1));
        app.handle(click(5, 1));
        assert!(app.collapsed.contains("prod"));
        assert_eq!(app.conn_list.selected(), Some(0));
        assert!(app.connecting.is_none());
        // Rows now: prod, test, t1. Another click expands.
        app.last_click = None;
        app.handle(click(5, 1));
        assert!(app.collapsed.is_empty());
        app.handle(click(5, 4)); // test header
        assert!(app.collapsed.contains("test"));
        assert_eq!(app.conn_list.selected(), Some(3));
        app.handle(click(5, 2)); // p1
        app.handle(key(KeyCode::Char('e')));
        assert_eq!(app.form.as_ref().unwrap().editing, Some(0));
    }

    #[tokio::test]
    async fn collapsed_header_text_count_and_dot() {
        let (mut app, _rx) = grouped_app();
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 2,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        app.collapsed.insert("prod".into());
        app.collapsed.insert("test".into());
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let row = |y: u16| (1..20).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert_eq!(row(1).trim_end(), "▸ prod (2) ●");
        assert_eq!(row(2).trim_end(), "▸ test (1)");
        assert_eq!(row(3).trim_end(), "");
        assert_eq!(buf[(1, 1)].fg, Color::Red);
        assert_eq!(buf[(12, 1)].fg, Color::Green);
        assert_eq!(buf[(1, 2)].fg, Color::DarkGray);
    }

    #[test]
    fn grouped_rows_render_and_scroll_shows_header() {
        let (mut app, _rx) = grouped_app();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let row = |y: u16| (1..20).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert_eq!(row(1).trim_end(), "▾ prod");
        assert!(
            buf[(1, 1)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert_eq!(row(2).trim_end(), "    p1 postgres ro");
        assert_eq!(row(4).trim_end(), "▾ test");
        assert_eq!(row(5).trim_end(), "    t1 postgres ro");
        // prod is production: header and names red; kind, ro and other groups not.
        for (x, y, color) in [
            (1, 1, Color::Red),
            (5, 2, Color::Red),
            (8, 2, Color::DarkGray),
            (17, 2, Color::Yellow),
            (1, 4, Color::DarkGray),
            (5, 5, Color::Reset),
        ] {
            assert_eq!(buf[(x, y)].fg, color, "({x}, {y})");
        }

        // Longer than the panel (10 rows): back at the top, the header shows again.
        let names: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
        app.connections = grouped(
            &names
                .iter()
                .map(|n| (n.as_str(), Some("g")))
                .collect::<Vec<_>>(),
        );
        for _ in 0..11 {
            app.handle(key(KeyCode::Down));
        }
        draw(&mut app);
        assert_eq!(
            (app.conn_list.selected(), app.conn_list.offset()),
            (Some(12), 3)
        );
        for _ in 0..11 {
            app.handle(key(KeyCode::Up));
        }
        draw(&mut app);
        assert_eq!(
            (app.conn_list.selected(), app.conn_list.offset()),
            (Some(1), 0)
        );
    }

    #[tokio::test]
    async fn delete_in_group_keeps_others() {
        let dir = temp_dir("group-delete");
        let (mut app, mut rx) = grouped_app();
        app.config_path = Some(dir.join("connections.toml"));
        app.handle(AppMsg::Connected {
            generation: app.generation,
            index: 2,
            result: Ok(Arc::new(FakeDriver::default())),
        });
        // Delete p1: p2 moves to index 1 and stays open and selected.
        app.handle(key(KeyCode::Char('x')));
        app.handle(key(KeyCode::Enter));
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(app.active.as_ref().unwrap().index, 1);
        assert_eq!(app.selected_connection(), Some(1));
        assert_eq!(
            (
                app.connections[1].name.as_str(),
                app.connections[1].group.as_deref()
            ),
            ("p2", Some("prod"))
        );
        let saved = config::load(&dir.join("connections.toml")).unwrap();
        assert_eq!(saved, app.connections);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn form_save_into_collapsed_group_expands_it() {
        let dir = temp_dir("group-fold-save");
        let (mut app, _rx) = grouped_app();
        app.config_path = Some(dir.join("connections.toml"));
        app.collapsed.insert("test".into());
        app.collapsed.insert("old".into()); // stale: no such group
        app.handle(key(KeyCode::Char('a')));
        let f = app.form.as_mut().unwrap();
        (f.name, f.user, f.group) = ("t2".into(), "u".into(), "test".into());
        app.handle(key(KeyCode::Enter));
        assert!(app.form.is_none());
        assert!(app.collapsed.is_empty(), "{:?}", app.collapsed);
        // Rows: prod, p1, p2, test, t1, t2.
        assert_eq!(app.conn_list.selected(), Some(5));
        assert_eq!(app.selected_connection(), Some(3));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn delete_last_of_collapsed_group_keeps_a_selection() {
        let dir = temp_dir("group-fold-delete");
        let (mut app, mut rx) = grouped_app();
        app.config_path = Some(dir.join("connections.toml"));
        // Both groups collapsed; t1 is the only one in test.
        app.collapsed.insert("prod".into());
        app.collapsed.insert("test".into());
        app.conn_list.select(Some(1)); // test header
        app.delete_connection(1);
        keyring_done(&mut app, &mut rx).await;
        assert_eq!(
            conn_rows(&app.connections, &app.collapsed),
            [ConnRow::Group("prod")]
        );
        assert_eq!(app.conn_list.selected(), Some(0));
        assert_eq!(app.collapsed, BTreeSet::from(["prod".to_string()]));
        // A new "test" group starts expanded.
        app.connections.push(ConnectionConfig {
            group: Some("test".into()),
            ..conn("t9")
        });
        assert_eq!(conn_rows(&app.connections, &app.collapsed).len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wheel_scrolls_panel_under_pointer() {
        let (mut app, _rx) = connected_app().await;
        app.tree.loaded(
            &Load::Databases,
            Some((0..40).map(|i| schema(&format!("s{i}"))).collect()),
        );
        draw(&mut app);
        assert_eq!(app.focus, Panel::Connections);
        app.handle(mouse(MouseEventKind::ScrollDown, 5, 20));
        assert_eq!(app.tree.offset, 3);
        assert_eq!(app.tree.selected(), Some(0));
        app.handle(mouse(MouseEventKind::ScrollDown, 5, 2));
        assert_eq!(app.conn_list.selected(), Some(1));
    }

    fn popup_labels(app: &App) -> Vec<String> {
        let p = app.completion.as_ref().expect("no completion list");
        p.items.iter().map(|i| i.label.clone()).collect()
    }

    #[test]
    fn completion_opens_while_typing_enter_accepts_esc_closes() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        type_text(&mut app, "sel");
        assert_eq!(popup_labels(&app)[0], "SELECT");
        // Enter accepts instead of inserting a newline.
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select"]);
        assert!(app.completion.is_none());
        // A space closes the list; the typed word as the only match shows none.
        type_text(&mut app, " * fr");
        assert!(popup_labels(&app).contains(&"FROM".to_string()));
        app.handle(key(KeyCode::Char('o')));
        app.handle(key(KeyCode::Char('m')));
        assert!(app.completion.is_none(), "only FROM itself");
        type_text(&mut app, " t wh");
        assert!(app.completion.is_some());
        // Esc closes the list but stays in the editor; the second Esc leaves.
        app.handle(key(KeyCode::Esc));
        assert!(app.completion.is_none());
        assert_eq!(app.focus, Panel::Editor);
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select * from t wh", ""]);
        app.handle(key(KeyCode::Esc));
        assert_eq!(app.focus, Panel::Results);
    }

    #[test]
    fn ctrl_space_forces_and_keys_move() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        app.handle(ctrl(' '));
        let labels = popup_labels(&app);
        assert!(labels.len() > 10);
        app.handle(key(KeyCode::Down));
        app.handle(ctrl('n'));
        app.handle(ctrl('p'));
        assert_eq!(app.completion.as_ref().unwrap().selected, 1);
        for _ in 0..19 {
            app.handle(key(KeyCode::Down));
        }
        let p = app.completion.as_ref().unwrap();
        assert_eq!(p.selected, 20);
        assert_eq!(p.offset, 20 + 1 - COMPLETION_ROWS);
        app.handle(key(KeyCode::Up));
        app.handle(key(KeyCode::PageUp));
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.editor.lines(), [labels[11].as_str()]);
        // Ctrl-N with the list closed opens it.
        type_text(&mut app, ";");
        assert!(app.completion.is_none());
        app.handle(ctrl('n'));
        assert!(app.completion.is_some());
        // F5 closes it and runs.
        app.handle(key(KeyCode::F(5)));
        assert!(app.completion.is_none());
        assert!(matches!(app.status, Status::Error(ref e) if e == "not connected"));
    }

    #[test]
    fn accept_replaces_only_the_prefix() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        app.editor.insert_str("select 1;\nselect * fr t");
        app.editor.move_cursor(CursorMove::Jump(1, 11));
        app.handle(ctrl(' '));
        assert_eq!(popup_labels(&app)[0], "FROM");
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select 1;", "select * from t"]);
        assert_eq!(app.editor.cursor(), (1, 13));
    }

    #[tokio::test]
    async fn cache_loads_defaults_and_schema_on_dot() {
        let (mut app, mut rx) = connected_app().await;
        assert_eq!(app.cache.schemas, ["shop"]);
        assert_eq!(app.cache.defaults, ["public"]);
        // The load of "public" was spawned on connect.
        match rx.recv().await.unwrap() {
            m @ AppMsg::SchemaTables { .. } => app.handle(m),
            _ => panic!("expected the public schema"),
        }
        assert!(app.cache.tables["public"].is_empty());
        app.focus = Panel::Editor;
        type_text(&mut app, "select c.na from shop.customers c");
        // Typing "shop." asked for shop; once it is there the alias resolves.
        app.handle(rx.recv().await.unwrap());
        assert!(app.cache.tables["shop"]["totals"].view);
        app.editor.move_cursor(CursorMove::Jump(0, 11));
        app.handle(ctrl(' '));
        assert_eq!(popup_labels(&app), ["name"]);
        assert_eq!(
            app.completion.as_ref().unwrap().items[0].detail.as_deref(),
            Some("customers")
        );
        // Disconnect forgets the cache.
        app.disconnect();
        assert!(app.cache.schemas.is_empty() && app.completion.is_none());
    }

    #[tokio::test]
    async fn completion_opens_after_dot_when_schema_arrives() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        app.focus = Panel::Editor;
        type_text(&mut app, "select * from shop.");
        assert!(app.completion.is_none());
        app.handle(rx.recv().await.unwrap());
        assert_eq!(popup_labels(&app), ["customers", "totals"]);
    }

    #[tokio::test]
    async fn column_list_in_the_select_list() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        app.focus = Panel::Editor;
        app.editor.insert_str("select  from shop.customers");
        app.editor.move_cursor(CursorMove::Jump(0, 7));
        // A letter asks for the unloaded schema; its columns show when it arrives.
        type_text(&mut app, "n");
        app.handle(rx.recv().await.unwrap());
        assert_eq!(popup_labels(&app)[0], "name");
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select name from shop.customers"]);
        // A comma, a space or a deletion there opens the column list by itself.
        type_text(&mut app, ",");
        assert_eq!(popup_labels(&app)[..2], ["id", "name"]);
        type_text(&mut app, " ");
        assert_eq!(popup_labels(&app)[0], "id");
        // Enter with nothing typed is still a newline; Tab accepts.
        app.handle(key(KeyCode::Enter));
        assert_eq!(
            app.editor.lines(),
            ["select name, ", " from shop.customers"]
        );
        app.handle(key(KeyCode::Backspace));
        assert_eq!(popup_labels(&app)[0], "id");
        // Asked for with Ctrl-Space, Enter accepts.
        app.handle(key(KeyCode::Esc));
        app.handle(ctrl(' '));
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select name, id from shop.customers"]);
        for _ in 0..2 {
            app.handle(key(KeyCode::Backspace));
        }
        assert_eq!(popup_labels(&app)[0], "id");
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.editor.lines(), ["select name, id from shop.customers"]);
        for _ in 0..3 {
            app.handle(key(KeyCode::Backspace));
        }
        assert_eq!(app.editor.lines(), ["select name, from shop.customers"]);
        assert_eq!(popup_labels(&app)[0], "id");
        // Not on cursor movement, nor on a deletion inside a word.
        app.handle(key(KeyCode::Esc));
        app.handle(key(KeyCode::Left));
        app.handle(key(KeyCode::Right));
        assert!(app.completion.is_none());
        app.handle(key(KeyCode::Left));
        app.handle(key(KeyCode::Backspace));
        assert_eq!(app.editor.lines(), ["select nam, from shop.customers"]);
        assert!(app.completion.is_none());
        // Nor on an empty prefix elsewhere.
        app.handle(key(KeyCode::End));
        type_text(&mut app, " ");
        assert!(app.completion.is_none());
        // No FROM yet: the cached tables' columns.
        type_text(&mut app, ";\nselect to");
        assert_eq!(popup_labels(&app)[0], "total");
        // An empty select list without FROM stays quiet.
        type_text(&mut app, ";\nselect ");
        assert!(app.completion.is_none());
    }

    #[test]
    fn mouse_on_completion_list() {
        let mut app = drawn_app();
        app.focus = Panel::Editor;
        app.handle(ctrl(' '));
        draw(&mut app);
        let p = app.completion.as_ref().unwrap();
        let area = p.area.unwrap();
        // Editor text starts at (31, 1); the list opens below the cursor, from its column.
        assert_eq!((area.x, area.y), (31, 2));
        app.handle(mouse(MouseEventKind::ScrollDown, area.x + 1, area.y + 1));
        assert_eq!(app.completion.as_ref().unwrap().offset, 1);
        let label = popup_labels(&app)[3].clone();
        app.handle(click(area.x + 2, area.y + 3)); // third visible row
        assert!(app.completion.is_none());
        assert_eq!(app.editor.lines(), [label.as_str()]);
        // A click elsewhere closes the list.
        app.handle(ctrl(' '));
        app.handle(click(50, 25));
        assert!(app.completion.is_none());
    }

    #[test]
    fn enter_on_fully_typed_item_is_a_newline() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        type_text(&mut app, "select * from t where");
        app.handle(ctrl(' '));
        assert_eq!(popup_labels(&app)[0], "WHERE");
        app.handle(key(KeyCode::Enter));
        assert!(app.completion.is_none());
        assert_eq!(app.editor.lines(), ["select * from t where", ""]);
        // Tab still accepts.
        type_text(&mut app, "select");
        app.handle(ctrl(' '));
        assert_eq!(popup_labels(&app)[0], "SELECT");
        app.handle(key(KeyCode::Tab));
        assert!(app.completion.is_none());
        assert_eq!(app.editor.lines(), ["select * from t where", "select"]);
    }

    /// An in-process `lsp::fake` server as the app's LSP.
    fn with_fake_lsp(app: &mut App) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (sr, sw) = tokio::io::split(server);
        tokio::spawn(lsp::fake::serve(sr, sw));
        let (cr, cw) = tokio::io::split(client);
        app.lsp = Some(Arc::new(Sqls::over(cr, cw)));
    }

    /// Handles messages until `done`; a database connect is answered by `FakeDriver`.
    async fn pump(
        app: &mut App,
        rx: &mut mpsc::UnboundedReceiver<AppMsg>,
        done: impl Fn(&App) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            let msg = tokio::time::timeout_at(deadline.into(), rx.recv())
                .await
                .expect("timed out")
                .unwrap();
            match msg {
                AppMsg::Connected {
                    generation, index, ..
                } => app.handle(AppMsg::Connected {
                    generation,
                    index,
                    result: Ok(Arc::new(FakeDriver::default())),
                }),
                m => app.handle(m),
            }
        }
    }

    #[tokio::test]
    async fn lsp_items_merge_and_stale_answers_drop() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        with_fake_lsp(&mut app);
        app.focus = Panel::Editor;
        type_text(&mut app, "select ls");
        // One answer per typed identifier char; keep the last two.
        let mut answers = Vec::new();
        while !answers
            .iter()
            .any(|m| matches!(m, AppMsg::LspCompletion { seq, .. } if *seq == app.completion_seq))
        {
            match rx.recv().await.unwrap() {
                m @ AppMsg::LspCompletion { .. } => answers.push(m),
                m => app.handle(m),
            }
        }
        let fresh = answers.pop().unwrap();
        let stale = answers.pop().unwrap();
        let has_lsp = |app: &App| {
            app.completion
                .as_ref()
                .is_some_and(|p| p.items.iter().any(|i| i.label == "lsp_table"))
        };
        app.handle(stale);
        assert!(!has_lsp(&app), "stale answer merged");
        let builtin = popup_labels(&app);
        app.handle(fresh);
        let labels = popup_labels(&app);
        // Built-in items keep their place, LSP items come after; snippets are skipped.
        assert_eq!(labels[..builtin.len()], builtin[..]);
        for l in ["lsp_table", "lsp_col", "lsp_pos_0_9"] {
            assert!(labels.contains(&l.to_string()), "{l} in {labels:?}");
        }
        assert!(!labels.contains(&"lsp_join".to_string()));
        // textEdit.newText is inserted, not the label.
        let i = labels.iter().position(|l| l == "lsp_col").unwrap();
        app.accept_completion(i);
        assert_eq!(app.editor.lines(), ["select lsp_col_edit"]);
    }

    #[tokio::test]
    async fn lsp_opens_list_when_builtin_has_nothing() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        with_fake_lsp(&mut app);
        app.focus = Panel::Editor;
        type_text(&mut app, "select lsp_ta");
        assert!(app.completion.is_none());
        pump(&mut app, &mut rx, |a| a.lsp_pending.is_none()).await;
        assert_eq!(popup_labels(&app), ["lsp_table"]);
        // Esc with an answer on the way: it must not reopen the list.
        app.handle(key(KeyCode::Backspace));
        app.handle(key(KeyCode::Char('a')));
        app.handle(key(KeyCode::Esc));
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(m) = rx.try_recv() {
            app.handle(m);
        }
        assert!(app.completion.is_none());
    }

    fn render(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| ui::draw(f, app)).unwrap();
        term.backend().buffer().clone()
    }

    /// Opens a list with the given insert texts, replacing the `typed` chars before the cursor.
    fn manual_popup(app: &mut App, typed: usize, inserts: &[&str]) {
        let items = inserts
            .iter()
            .map(|s| CompletionItem {
                label: s.to_string(),
                kind: completion::ItemKind::Keyword,
                detail: None,
                insert_text: s.to_string(),
                group: 0,
            })
            .collect();
        app.completion = Some(CompletionPopup {
            start: app.cursor_offset() - typed,
            items,
            selected: 0,
            offset: 0,
            area: None,
            rows: COMPLETION_ROWS,
            asked: false,
        });
    }

    /// Symbols of row `y` in `xs`, and whether each of those cells is dim (DarkGray).
    fn cells(
        buf: &ratatui::buffer::Buffer,
        xs: std::ops::Range<u16>,
        y: u16,
    ) -> (String, Vec<bool>) {
        let dim = |x| buf[(x, y)].fg == ratatui::style::Color::DarkGray;
        (
            xs.clone().map(|x| buf[(x, y)].symbol()).collect(),
            xs.map(dim).collect(),
        )
    }

    #[test]
    fn ghost_text_shows_the_rest_of_the_selected_item() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        type_text(&mut app, "select 1;\nsel");
        assert_eq!(popup_labels(&app)[0], "SELECT");
        assert_eq!(app.completion_ghost().as_deref(), Some("ect"));
        // Editor text from (31, 1); cursor on row 2 after "sel": ghost from (34, 2), dim,
        // the cursor cell still reversed; the list starts on the row below.
        let buf = render(&mut app, 100, 30);
        let (text, dim) = cells(&buf, 31..38, 2);
        assert_eq!(text, "select ");
        assert_eq!(dim, [false, false, false, true, true, true, false]);
        assert!(
            buf[(34, 2)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
        assert_eq!(app.completion.as_ref().unwrap().area.unwrap().y, 3);
        // Follows the selection.
        let ghost_of = |app: &App| {
            let p = app.completion.as_ref().unwrap();
            p.items[p.selected].insert_text[3..].to_string()
        };
        app.handle(key(KeyCode::Down));
        assert_eq!(app.completion_ghost(), Some(ghost_of(&app)));
        app.handle(key(KeyCode::Up));
        assert_eq!(app.completion_ghost().as_deref(), Some("ect"));
        // Typing narrows it; Esc removes it.
        type_text(&mut app, "e");
        assert_eq!(app.completion_ghost().as_deref(), Some("ct"));
        app.handle(key(KeyCode::Esc));
        assert_eq!(app.completion_ghost(), None);
        let buf = render(&mut app, 100, 30);
        assert_eq!(cells(&buf, 31..38, 2).0, "sele   ");
        // Accept adds exactly the ghost, then it is gone.
        app.editor = TextArea::default();
        type_text(&mut app, "sel");
        let ghost = app.completion_ghost().unwrap();
        app.handle(key(KeyCode::Tab));
        assert_eq!(app.editor.lines(), [format!("sel{ghost}")]);
        assert_eq!(app.completion_ghost(), None);
        assert_eq!(cells(&render(&mut app, 100, 30), 31..38, 1).1, [false; 7]);
    }

    #[test]
    fn ghost_text_only_when_it_extends_the_prefix_and_nothing_follows() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        // Case-insensitive remainder.
        type_text(&mut app, "sel");
        manual_popup(&mut app, 3, &["SELECT", "\"Selection\"", "x\ny"]);
        assert_eq!(app.completion_ghost().as_deref(), Some("ECT"));
        // Accept would rewrite the prefix: no ghost.
        app.handle(key(KeyCode::Down));
        assert_eq!(app.completion_ghost(), None);
        // Text after the cursor: none; trailing spaces are fine.
        app.editor = TextArea::from(["sel x"]);
        app.editor.move_cursor(CursorMove::Jump(0, 3));
        manual_popup(&mut app, 3, &["select"]);
        assert_eq!(app.completion_ghost(), None);
        let buf = render(&mut app, 100, 30);
        assert_eq!(cells(&buf, 31..36, 1), ("sel x".into(), vec![false; 5]));
        app.editor = TextArea::from(["sel  "]);
        app.editor.move_cursor(CursorMove::Jump(0, 3));
        manual_popup(&mut app, 3, &["selected\nmore"]);
        assert_eq!(app.completion_ghost().as_deref(), Some("ected"));
    }

    #[test]
    fn ghost_text_is_clipped_at_the_editor_edge() {
        let (mut app, _rx) = new_app();
        app.focus = Panel::Editor;
        // 50 wide: editor text columns 16..49, its right border at 49.
        type_text(&mut app, "sel");
        let long = format!("select{}", "_x".repeat(40));
        manual_popup(&mut app, 3, &[&long]);
        let buf = render(&mut app, 50, 20);
        let (text, dim) = cells(&buf, 16..50, 1);
        assert_eq!(text, format!("{}│", &long[..33]));
        assert_eq!(dim[3..33], [true; 30]);
        assert_eq!(buf[(49, 1)].fg, ratatui::style::Color::Green, "border kept");
        // A horizontally scrolled long line: the ghost follows the typed text on screen.
        app.editor = TextArea::from([format!("{} sel", "a".repeat(100))]);
        app.editor.move_cursor(CursorMove::End);
        app.completion = None;
        render(&mut app, 50, 20); // scrolls the editor
        manual_popup(&mut app, 3, &[&long]);
        let buf = render(&mut app, 50, 20);
        let x = (16..49)
            .find(|&x| {
                buf[(x, 1)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED)
            })
            .expect("cursor cell");
        assert!(app.editor.scroll_offset().1 > 0);
        assert_eq!(cells(&buf, x - 3..x, 1).0, "sel");
        let (text, dim) = cells(&buf, x..50, 1);
        assert_eq!(text, format!("{}│", &long[3..3 + (49 - x) as usize]));
        assert!(dim[..dim.len() - 1].iter().all(|&d| d));
    }

    #[tokio::test]
    async fn ghost_text_for_an_lsp_item() {
        let (mut app, mut rx) = connected_app().await;
        app.handle(rx.recv().await.unwrap()); // public
        with_fake_lsp(&mut app);
        app.focus = Panel::Editor;
        type_text(&mut app, "select lsp_c");
        pump(&mut app, &mut rx, |a| a.lsp_pending.is_none()).await;
        // textEdit.newText "lsp_col_edit" is what accept inserts, so that is the ghost.
        assert_eq!(popup_labels(&app)[0], "lsp_col");
        assert_eq!(app.completion_ghost().as_deref(), Some("ol_edit"));
        let buf = render(&mut app, 100, 30);
        let (text, dim) = cells(&buf, 31..51, 1);
        assert_eq!(text, "select lsp_col_edit ");
        assert_eq!(dim, [vec![false; 12], vec![true; 7], vec![false]].concat());
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.editor.lines(), ["select lsp_col_edit"]);
    }

    #[tokio::test]
    async fn lsp_stops_after_failures_or_crash() {
        let (mut app, mut rx) = connected_app().await;
        with_fake_lsp(&mut app);
        for i in 0..LSP_MAX_FAILURES {
            assert!(app.lsp.is_some(), "stopped after {i}");
            app.handle(AppMsg::LspCompletion {
                generation: app.generation,
                seq: 0,
                result: Err("textDocument/completion: no answer in 2s".into()),
            });
        }
        assert!(app.lsp.is_none());
        assert!(
            matches!(app.status, Status::Info(ref s) if s.contains("built-in completion only"))
        );

        // A crash: the next failure stops it, built-in completion goes on.
        with_fake_lsp(&mut app);
        app.focus = Panel::Editor;
        type_text(&mut app, "select crash");
        pump(&mut app, &mut rx, |a| a.lsp.is_none()).await;
        app.editor = TextArea::default();
        type_text(&mut app, "sel");
        assert!(popup_labels(&app).contains(&"SELECT".to_string()));
    }

    #[tokio::test]
    async fn sqls_that_does_not_start_leaves_builtin() {
        let (mut app, mut rx) = new_app();
        app.sqls = Some(PathBuf::from("no/such/dir/sqls"));
        app.connections = vec![conn("a")];
        app.connect(0, "pw".into());
        pump(
            &mut app,
            &mut rx,
            |a| matches!(a.status, Status::Info(ref s) if s.contains("built-in completion only")),
        )
        .await;
        assert!(
            matches!(app.status, Status::Info(ref s) if s.starts_with("sqls: starting no/such/dir/sqls"))
        );
        assert!(app.lsp.is_none());
        app.focus = Panel::Editor;
        type_text(&mut app, "sel");
        assert_eq!(popup_labels(&app)[0], "SELECT");
    }

    /// The `fake_sqls` example as a child process (`cargo test` builds examples).
    #[tokio::test]
    async fn sqls_process_end_to_end() {
        let test_exe = std::env::current_exe().unwrap();
        let name = format!("fake_sqls{}", std::env::consts::EXE_SUFFIX);
        // target/debug/examples; newer cargo puts test binaries deeper (build-dir layout).
        let exe = test_exe
            .ancestors()
            .map(|a| a.join("examples").join(&name))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("{name} missing: cargo build --examples"));
        let (mut app, mut rx) = new_app();
        app.sqls = Some(exe);
        app.connections = vec![conn("a")];
        app.connect(0, "pw-Zx81-secret".into());
        pump(&mut app, &mut rx, |a| a.lsp.is_some() && a.active.is_some()).await;

        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let status: String = (0..100)
            .map(|x| term.backend().buffer()[(x, 29)].symbol().to_string())
            .collect();
        assert!(status.contains("connected to a · sqls"), "{status}");

        app.focus = Panel::Editor;
        type_text(&mut app, "select\nlsp_");
        pump(&mut app, &mut rx, |a| a.lsp_pending.is_none()).await;
        let labels = popup_labels(&app);
        // The fake got the password and found it in neither its argv nor its env.
        for l in ["lsp_table", "lsp_pos_1_4", "lsp_leak_clean"] {
            assert!(labels.contains(&l.to_string()), "{l} in {labels:?}");
        }
        let l = app.lsp.take().unwrap();
        assert!(l.stop().await, "fake_sqls did not exit after shutdown/exit");
    }

    /// Completes a column after an alias against the docker-compose databases.
    #[tokio::test]
    #[ignore]
    async fn real_databases_completion() {
        for (kind, port, database) in [
            (DbKind::Postgres, 55432, "test"),
            (DbKind::Mysql, 53306, "shop"),
        ] {
            let (mut app, mut rx) = new_app();
            app.connections = vec![ConnectionConfig {
                kind,
                port,
                user: "test".into(),
                database: Some(database.into()),
                tls: TlsMode::Prefer,
                group: None,
                ..conn("docker")
            }];
            app.connect(0, "test".into());
            app.focus = Panel::Editor;
            app.editor
                .insert_str("select o.total from shop.orders o join shop.customers c on c.");
            app.update_completion(true, true);
            let deadline = Instant::now() + Duration::from_secs(10);
            while app.completion.is_none() {
                let msg = tokio::time::timeout_at(deadline.into(), rx.recv())
                    .await
                    .unwrap_or_else(|_| panic!("{kind:?}: no completion"))
                    .unwrap();
                app.handle(msg);
                if let Status::Error(e) = &app.status {
                    panic!("{kind:?}: {e}");
                }
                if app.active.is_some() && app.completion.is_none() && !app.completion_wanted {
                    app.update_completion(true, true);
                }
            }
            assert_eq!(popup_labels(&app), ["email", "id", "name"], "{kind:?}");
            app.accept_completion(0);
            assert!(app.editor_text().ends_with("on c.email"), "{kind:?}");
        }
    }

    /// Connect, then expand shop and customers against the docker-compose databases.
    #[tokio::test]
    #[ignore]
    async fn real_databases_tree() {
        for (kind, port, database) in [
            (DbKind::Postgres, 55432, "test"),
            (DbKind::Mysql, 53306, "shop"),
        ] {
            let (mut app, mut rx) = new_app();
            app.connections = vec![ConnectionConfig {
                kind,
                port,
                user: "test".into(),
                database: Some(database.into()),
                tls: TlsMode::Prefer,
                group: None,
                ..conn("docker")
            }];
            app.focus = Panel::Schema;
            app.connect(0, "test".into());
            let connected = next(&mut rx).await;
            app.handle(connected);
            // Postgres: the database list, then the configured database opens by itself.
            while !tree_labels(&app).iter().any(|l| l.trim() == "shop") {
                app.handle(next(&mut rx).await);
            }
            if kind == DbKind::Postgres {
                assert_eq!(tree_labels(&app)[0], "test", "only the configured database");
            }
            for name in ["shop", "customers"] {
                let rows = app.tree.rows();
                let i = rows.iter().position(|r| {
                    r.node.is_some_and(|n| matches!(&n.item,
                        SchemaNode::Schema { name: s } | SchemaNode::Table { name: s, .. } if s == name))
                });
                drop(rows);
                app.tree
                    .select(i.unwrap_or_else(|| panic!("{kind:?}: no {name}")));
                app.handle(key(KeyCode::Right));
                let msg = next(&mut rx).await;
                app.handle(msg);
                if let Status::Error(e) = &app.status {
                    panic!("{kind:?}: {e}");
                }
            }
            assert!(app.active.is_some());
            let has = |want: &SchemaNode| {
                app.tree
                    .rows()
                    .iter()
                    .any(|r| r.node.is_some_and(|n| &n.item == want))
            };
            assert!(
                has(&SchemaNode::Table {
                    name: "customer_totals".into(),
                    view: true
                }),
                "{kind:?}"
            );
            let id = app
                .tree
                .rows()
                .iter()
                .find_map(|r| match r.node.map(|n| &n.item) {
                    Some(SchemaNode::Column {
                        name,
                        primary_key,
                        nullable,
                        ..
                    }) if name == "id" => Some((*primary_key, *nullable)),
                    _ => None,
                });
            assert_eq!(id, Some((true, false)), "{kind:?}");

            // `s` on customers runs a quoted SELECT through the app.
            let i = app.tree.rows().iter().position(|r| {
                r.node.is_some_and(
                    |n| matches!(&n.item, SchemaNode::Table { name, .. } if name == "customers"),
                )
            });
            app.tree.select(i.unwrap());
            app.handle(key(KeyCode::Char('s')));
            app.handle(next(&mut rx).await);
            let g = grid(&app);
            assert_eq!(g.columns, ["id", "name", "email"], "{kind:?}");
            let s = |v: &str| Some(v.to_string());
            assert_eq!(
                g.rows,
                [
                    vec![s("1"), s("Ada"), s("ada@example.com")],
                    vec![s("2"), s("Bob"), None],
                    vec![s("3"), s("Cy"), s("")],
                ],
                "{kind:?}"
            );
            assert!(!g.truncated);

            // A typed statement under the cursor, after another one.
            app.editor = TextArea::default();
            app.editor
                .insert_str("select 1;\nselect count(*) as n from shop.orders where note is null");
            app.focus = Panel::Editor;
            app.handle(key(KeyCode::F(5)));
            app.handle(next(&mut rx).await);
            let g = grid(&app);
            assert_eq!(g.columns, ["n"], "{kind:?}");
            assert_eq!(g.rows, [vec![s("2")]], "{kind:?}");
        }
    }

    /// Handles messages until `done`, failing on an error in the status bar.
    async fn real_pump(
        app: &mut App,
        rx: &mut mpsc::UnboundedReceiver<AppMsg>,
        what: &str,
        done: impl Fn(&App) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(app) {
            let msg = tokio::time::timeout_at(deadline.into(), rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out: {what}"))
                .unwrap();
            app.handle(msg);
            if let Status::Error(e) = &app.status {
                panic!("{what}: {e}");
            }
        }
    }

    fn first_cell(app: &App) -> Option<String> {
        match &app.results.as_ref()?.outcome {
            Outcome::Rows(g) => g.rows.first()?.first()?.clone(),
            Outcome::Error(e) => Some(format!("error: {e}")),
            Outcome::Affected(n) => Some(format!("affected {n}")),
        }
    }

    /// Runs `sql` from the editor and waits for its result.
    async fn real_run(
        app: &mut App,
        rx: &mut mpsc::UnboundedReceiver<AppMsg>,
        sql: &str,
    ) -> String {
        app.editor = TextArea::default();
        app.editor.insert_str(sql);
        app.results = None;
        app.execute(sql.into());
        let deadline = Instant::now() + Duration::from_secs(15);
        while app.running.is_some() {
            let msg = tokio::time::timeout_at(deadline.into(), rx.recv())
                .await
                .expect("query timed out")
                .unwrap();
            app.handle(msg);
        }
        first_cell(app).unwrap_or_default()
    }

    /// Postgres without a database: databases listed, `test` browsed through a second
    /// connection, then made current; read-only still holds on both layers there.
    #[tokio::test]
    #[ignore]
    async fn real_postgres_databases_browse_and_switch() {
        let (mut app, mut rx) = new_app();
        app.connections = vec![ConnectionConfig {
            port: 55432,
            user: "test".into(),
            database: None,
            read_only: true,
            tls: TlsMode::Prefer,
            ..conn("docker")
        }];
        app.focus = Panel::Schema;
        app.connect(0, "test".into());
        real_pump(&mut app, &mut rx, "connect", |a| {
            tree_labels(a).iter().any(|l| l == " public")
        })
        .await;
        let labels = tree_labels(&app);
        let dbs: Vec<&String> = labels.iter().filter(|l| !l.starts_with(' ')).collect();
        assert!(dbs.contains(&&"postgres".to_string()) && dbs.contains(&&"test".to_string()));
        assert!(!dbs.iter().any(|d| d.starts_with("template")), "{dbs:?}");
        assert_eq!(
            labels[0], "postgres",
            "sorted, current one open: {labels:?}"
        );
        assert_eq!(active(&app).database.as_deref(), Some("postgres"));

        // Expand test: its schemas through a second connection, postgres stays current.
        let test = labels.iter().position(|l| l == "test").unwrap();
        app.tree.select(test);
        app.handle(key(KeyCode::Right));
        real_pump(&mut app, &mut rx, "expand test", |a| {
            tree_labels(a).iter().any(|l| l == " shop")
        })
        .await;
        assert_eq!(active(&app).dbs.len(), 2);
        assert_eq!(
            real_run(&mut app, &mut rx, "select current_database()").await,
            "postgres"
        );

        // Enter switches.
        app.tree.select(test);
        app.handle(key(KeyCode::Enter));
        assert_eq!(active(&app).database.as_deref(), Some("test"));
        assert_eq!(
            real_run(&mut app, &mut rx, "select current_database()").await,
            "test"
        );
        // Completion offers the tables of test.
        app.focus = Panel::Editor;
        app.editor = TextArea::default();
        app.editor.insert_str("select * from shop.cus");
        app.update_completion(true, true);
        real_pump(&mut app, &mut rx, "completion", |a| a.completion.is_some()).await;
        let labels = popup_labels(&app);
        assert!(labels.contains(&"customers".to_string()), "{labels:?}");

        // Read-only on the switched session: the client check rejects writes and the
        // SELECT that would switch the server layer off; the server session is read-only.
        let insert = "INSERT INTO shop.notes (body) VALUES ('ro')";
        let r = real_run(&mut app, &mut rx, insert).await;
        assert!(r.starts_with("error: read-only connection"), "{r}");
        let off = "SELECT set_config('default_transaction_read_only','off',false)";
        let r = real_run(&mut app, &mut rx, off).await;
        assert!(r.starts_with("error: read-only connection"), "{r}");
        let ro = "SELECT current_setting('transaction_read_only')";
        assert_eq!(real_run(&mut app, &mut rx, ro).await, "on");
        let r = real_run(
            &mut app,
            &mut rx,
            "SELECT count(*) FROM pg_stat_activity WHERE datname = 'test' AND pid = pg_backend_pid()",
        )
        .await;
        assert_eq!(r, "1");

        // Disconnect closes both connections.
        let weak: Vec<_> = active(&app)
            .dbs
            .values()
            .map(|d| Arc::downgrade(d.as_ref().unwrap()))
            .collect();
        app.disconnect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(weak.iter().all(|w| w.upgrade().is_none()));
    }

    fn rects(app: &App) -> [Rect; 4] {
        Panel::ALL.map(|p| app.area(p).unwrap())
    }

    /// Press on (x, y), move with the button held to (tx, ty), release; then a draw.
    fn drag(app: &mut App, (x, y): (u16, u16), (tx, ty): (u16, u16)) {
        app.handle(click(x, y));
        app.handle(mouse(MouseEventKind::Drag(MouseButton::Left), tx, ty));
        app.handle(mouse(MouseEventKind::Up(MouseButton::Left), tx, ty));
        draw(app);
    }

    #[tokio::test]
    async fn dragging_dividers_moves_and_clamps_splits() {
        let (mut app, _rx) = connected_app().await; // 100x30: panels in 0..100 x 0..29
        app.editor.insert_str("select 1");
        app.focus = Panel::Schema;
        app.tree.select(0);
        let before = (
            app.editor.cursor(),
            app.conn_list.selected(),
            app.tree.selected(),
        );
        let [c, ..] = rects(&app);
        // Left column width: its right border, below the titles.
        let at = (c.right() - 1, c.y + 2);
        drag(&mut app, at, (49, 5));
        assert_eq!(rects(&app)[0].width, 50);
        assert_eq!(rects(&app)[1].width, 50);
        drag(&mut app, (49, 20), (0, 5));
        assert_eq!(rects(&app)[0].width, 16);
        drag(&mut app, (15, 5), (99, 5));
        assert_eq!(rects(&app)[2].width, 20);
        // Connections / Schema: the bottom border of Connections.
        let [c, ..] = rects(&app);
        drag(&mut app, (c.x + 3, c.bottom() - 1), (5, 19));
        let [c, s, ..] = rects(&app);
        assert_eq!((c.height, s.y, s.height), (20, 20, 9));
        drag(&mut app, (3, 19), (3, 0));
        assert_eq!(rects(&app)[0].height, 3);
        drag(&mut app, (3, 2), (3, 40));
        assert_eq!(rects(&app)[1].height, 3);
        // Editor / Results: the bottom border of Editor.
        let [.., e, _] = rects(&app);
        drag(&mut app, (e.x + 5, e.bottom() - 1), (e.x + 5, 4));
        let [.., e, r] = rects(&app);
        assert_eq!((e.height, r.height), (5, 24));
        drag(&mut app, (e.x + 5, 4), (e.x, 0));
        assert_eq!(rects(&app)[2].height, 3);
        drag(&mut app, (e.x + 5, 2), (e.x, 29));
        assert_eq!(rects(&app)[3].height, 3);
        // No press on a divider moved focus, selection or the cursor, or selected text.
        let after = (
            app.editor.cursor(),
            app.conn_list.selected(),
            app.tree.selected(),
        );
        assert_eq!(after, before);
        assert_eq!(app.focus, Panel::Schema);
        assert_eq!(app.selected_text(), None);
        // A drag ends on release; a later drag in the editor selects text again.
        app.focus = Panel::Editor;
        let [.., e, _] = rects(&app);
        app.handle(click(e.x + 1, e.y + 1));
        app.handle(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            e.x + 7,
            e.y + 1,
        ));
        assert_eq!(app.selected_text().as_deref(), Some("select"));
        assert_eq!(rects(&app)[2], e);
    }

    #[test]
    fn panel_titles_stay_clickable() {
        let mut app = drawn_app();
        for (i, p) in Panel::ALL.into_iter().enumerate() {
            let r = app.area(p).unwrap();
            app.handle(click(r.x + 2, r.y));
            assert_eq!(app.focus, p, "title {}", i + 1);
        }
    }

    #[tokio::test]
    async fn clicks_hit_rows_and_cells_after_a_resize() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.handle(key(KeyCode::Down)); // shop
        app.handle(key(KeyCode::Enter));
        app.handle(next(&mut rx).await);
        app.results = Some(Results {
            outcome: Outcome::Rows(crate::ui::grid::tests::sample(30, 4)),
            elapsed: Duration::ZERO,
            source: Err(String::new()),
        });
        app.editor.insert_str("select 1\nselect 22");
        app.splits = [Some(0.5), Some(0.2), Some(0.7)];
        draw(&mut app);
        let [c, s, e, r] = rects(&app);
        assert_eq!((c.width, c.height, e.height), (50, 6, 20));
        app.handle(click(c.x + 3, c.y + 2));
        assert_eq!(app.conn_list.selected(), Some(1));
        app.handle(click(s.x + 8, s.y + 2));
        assert_eq!(app.tree.selected(), Some(1));
        app.handle(click(e.x + 4, e.y + 2));
        assert_eq!(app.editor.cursor(), (1, 3));
        app.handle(click(r.x + 1, r.y + 3)); // header row, then rows 0 and 1
        let g = grid(&app);
        assert_eq!((g.row, g.col), (1, 0));
        // The grid page follows the panel height (header and borders off).
        assert_eq!(g.height, r.height as usize - 3);
    }

    #[test]
    fn f6_f7_resize_the_focused_column_and_shift_the_width() {
        let (mut app, _rx) = new_app();
        draw(&mut app);
        let [c0, _, e0, _] = rects(&app);
        for (focus, i, d) in [
            (Panel::Connections, 0, 1),
            (Panel::Schema, 1, 1),
            (Panel::Editor, 2, 1),
            (Panel::Results, 3, 1),
        ] {
            app.splits = [None; 3];
            app.focus = focus;
            draw(&mut app);
            let h = rects(&app)[i].height;
            app.handle(key(KeyCode::F(7)));
            app.handle(key(KeyCode::F(7)));
            draw(&mut app);
            assert_eq!(rects(&app)[i].height, h + 2 * d, "{focus:?} taller");
            app.handle(key(KeyCode::F(6)));
            draw(&mut app);
            assert_eq!(rects(&app)[i].height, h + d, "{focus:?} shorter");
            // Shift-Alt-Down/Up move the border down/up: the top panel grows on Down, the
            // bottom one on Up.
            let grow = if i % 2 == 0 {
                KeyCode::Down
            } else {
                KeyCode::Up
            };
            let shrink = if i % 2 == 0 {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            app.handle(km(grow, S | A));
            draw(&mut app);
            assert_eq!(rects(&app)[i].height, h + 2 * d, "{focus:?} taller");
            app.handle(km(shrink, S | A));
            draw(&mut app);
            assert_eq!(rects(&app)[i].height, h + d, "{focus:?} shorter");
            assert_eq!(app.focus, focus);
        }
        app.splits = [None; 3];
        app.focus = Panel::Editor;
        app.editor.insert_str("x");
        app.handle(km(KeyCode::F(7), S));
        draw(&mut app);
        assert_eq!(rects(&app)[0].width, c0.width + 2);
        app.handle(key(KeyCode::F(19)));
        draw(&mut app);
        assert_eq!(rects(&app)[0].width, c0.width + 4);
        app.handle(km(KeyCode::F(6), S));
        app.handle(key(KeyCode::F(18)));
        app.handle(key(KeyCode::F(18)));
        draw(&mut app);
        assert_eq!(rects(&app)[2].width, e0.width + 2);
        // Shift-Alt-Right/Left move the column border right/left.
        app.handle(km(KeyCode::Right, S | A));
        draw(&mut app);
        assert_eq!(rects(&app)[2].width, e0.width);
        app.handle(km(KeyCode::Left, S | A));
        draw(&mut app);
        assert_eq!(rects(&app)[2].width, e0.width + 2);
        assert_eq!(app.editor.lines(), ["x"], "keys do not reach the editor");
        // Held down, a key stops at the limit.
        for _ in 0..100 {
            app.handle(key(KeyCode::F(6)));
        }
        draw(&mut app);
        assert_eq!(rects(&app)[2].height, 3);
        // Ignored while a popup is open.
        let before = app.splits;
        app.show_help = true;
        app.handle(key(KeyCode::F(7)));
        app.show_help = false;
        app.handle(key(KeyCode::F(2)));
        assert!(app.history_popup.is_some());
        app.handle(key(KeyCode::F(7)));
        app.handle(km(KeyCode::F(7), S));
        assert_eq!(app.splits, before);
    }

    #[test]
    fn splits_survive_a_terminal_resize_and_tiny_terminals() {
        let (mut app, _rx) = new_app();
        draw(&mut app); // 100x30
        app.splits = [Some(0.5), Some(0.25), Some(0.75)];
        render(&mut app, 200, 61);
        let [c, s, e, r] = rects(&app);
        assert_eq!((c.width, e.width), (100, 100));
        assert_eq!((c.height, s.height), (15, 45));
        assert_eq!((e.height, r.height), (45, 15));
        // Too small for the limits: the default layout, no panic; nothing moves.
        for (w, h) in [
            (0, 0),
            (1, 1),
            (20, 6),
            (40, 10),
            (35, 7),
            (36, 8),
            (10, 40),
        ] {
            for splits in [[None; 3], [Some(0.0); 3], [Some(1.0); 3], app.splits] {
                app.splits = splits;
                render(&mut app, w, h);
                for x in 0..w {
                    for y in 0..h {
                        app.handle(click(x, y));
                        app.handle(mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0));
                        app.handle(mouse(MouseEventKind::Drag(MouseButton::Left), w, h));
                        app.handle(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
                    }
                }
                for k in [6, 7, 18, 19] {
                    app.handle(key(KeyCode::F(k)));
                }
                render(&mut app, w, h);
            }
        }
    }
}
