use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use db_xctr::config::{self, ConnectionConfig};
use db_xctr::db::{self, Driver, NodePath, SchemaNode};
use ratatui::{
    DefaultTerminal,
    crossterm::event::{
        self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    widgets::ListState,
};
use tokio::sync::mpsc;

use crate::ui::{self, tree::Tree};

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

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
        path: NodePath,
        result: Result<Vec<SchemaNode>, String>,
    },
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
    pub driver: Arc<dyn Driver>,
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
    pub input: String,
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
    tx: mpsc::UnboundedSender<AppMsg>,
    pub config_path: Option<PathBuf>,
    pub connections: Vec<ConnectionConfig>,
    pub conn_list: ListState,
    pub active: Option<Active>,
    pub connecting: Option<usize>,
    /// Bumped on every connect and disconnect.
    generation: u64,
    pub tree: Tree,
    pub status: Status,
    pub password_prompt: Option<PasswordPrompt>,
    /// Status bar width at the last draw; longer errors are shown in a popup.
    pub status_width: u16,
    last_click: Option<Click>,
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
            tx,
            config_path: None,
            connections: Vec::new(),
            conn_list: ListState::default(),
            active: None,
            connecting: None,
            generation: 0,
            tree: Tree::default(),
            status: Status::None,
            password_prompt: None,
            status_width: 0,
            last_click: None,
        }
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
        if !self.connections.is_empty() {
            self.conn_list.select(Some(0));
        }
    }

    /// Runs `task` on the runtime and feeds its message back into the event loop.
    fn spawn(&self, task: impl Future<Output = AppMsg> + Send + 'static) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(task.await);
        });
    }

    fn load_children(&self, path: NodePath) {
        let Some(active) = &self.active else { return };
        let driver = active.driver.clone();
        let generation = self.generation;
        self.spawn(async move {
            let result = driver
                .list_children(&path)
                .await
                .map_err(|e| format!("{e:#}"));
            AppMsg::Children {
                generation,
                path,
                result,
            }
        });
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
            Panel::Connections => (self.conn_list.offset(), self.connections.len()),
            Panel::Schema => (self.tree.offset, self.tree.rows().len()),
            _ => return None,
        };
        ui::row_at(area, offset, len, x, y)
    }

    pub fn handle(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Input(ev) => self.handle_input(ev),
            AppMsg::Connected {
                generation,
                index,
                result,
            } if generation == self.generation => {
                self.connecting = None;
                let name = &self.connections[index].name;
                match result {
                    Ok(driver) => {
                        self.status = Status::Info(format!("connected to {name}"));
                        self.active = Some(Active { index, driver });
                        if let Some(p) = self.tree.refresh() {
                            self.load_children(p);
                        }
                    }
                    Err(e) => self.status = Status::Error(format!("{name}: {e}")),
                }
            }
            AppMsg::Children {
                generation,
                path,
                result,
            } if generation == self.generation => match result {
                Ok(items) => self.tree.loaded(&path, Some(items)),
                Err(e) => {
                    self.tree.loaded(&path, None);
                    self.status = Status::Error(e);
                }
            },
            // A result for a connection that is gone.
            AppMsg::Connected { .. } | AppMsg::Children { .. } => {}
        }
    }

    fn handle_input(&mut self, ev: Event) {
        match ev {
            // Windows reports key release too; act on press only.
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    self.quit = true;
                    return;
                }
                if self.password_prompt.is_some() {
                    self.prompt_key(key.code);
                    return;
                }
                if self.dismiss_error() {
                    return;
                }
                match key.code {
                    KeyCode::Char('q') if self.focus != Panel::Editor => self.quit = true,
                    KeyCode::Char('?') => self.show_help = !self.show_help,
                    KeyCode::Esc => self.show_help = false,
                    KeyCode::Char(c @ '1'..='4') => {
                        self.focus = Panel::ALL[c as usize - '1' as usize];
                    }
                    KeyCode::Tab => self.focus = self.focus.next(),
                    KeyCode::BackTab => self.focus = self.focus.prev(),
                    code => self.panel_key(code),
                }
            }
            Event::Mouse(m) if self.password_prompt.is_none() => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if !self.dismiss_error() {
                        self.click(m.column, m.row);
                    }
                }
                MouseEventKind::ScrollUp => self.wheel(m.column, m.row, -1),
                MouseEventKind::ScrollDown => self.wheel(m.column, m.row, 1),
                _ => {}
            },
            _ => {}
        }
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
            (Panel::Connections, KeyCode::Enter) => self.connect_selected(),
            (Panel::Connections, KeyCode::Char('d')) => self.disconnect(),
            (Panel::Schema, KeyCode::Up | KeyCode::Char('k')) => self.tree.move_by(-1),
            (Panel::Schema, KeyCode::Down | KeyCode::Char('j')) => self.tree.move_by(1),
            (Panel::Schema, KeyCode::Left) => self.tree.collapse(),
            (Panel::Schema, KeyCode::Right) => {
                if let Some(p) = self.tree.expand() {
                    self.load_children(p);
                }
            }
            (Panel::Schema, KeyCode::Enter) => self.tree_toggle(),
            (Panel::Schema, KeyCode::Char('r')) if self.active.is_some() => {
                if let Some(p) = self.tree.refresh() {
                    self.load_children(p);
                }
            }
            _ => {}
        }
    }

    fn tree_toggle(&mut self) {
        if let Some(p) = self.tree.toggle() {
            self.load_children(p);
        }
    }

    fn conn_move(&mut self, delta: isize) {
        if let Some(last) = self.connections.len().checked_sub(1) {
            let cur = self.conn_list.selected().unwrap_or(0);
            self.conn_list
                .select(Some(cur.saturating_add_signed(delta).min(last)));
        }
    }

    fn connect_selected(&mut self) {
        let Some(i) = self
            .conn_list
            .selected()
            .filter(|&i| i < self.connections.len())
        else {
            return;
        };
        if self.active.as_ref().is_some_and(|a| a.index == i) {
            self.status = Status::Info("already connected · d: disconnect".into());
            return;
        }
        match std::env::var(password_env(&self.connections[i].name)) {
            Ok(password) => self.connect(i, password),
            Err(_) => {
                self.password_prompt = Some(PasswordPrompt {
                    index: i,
                    input: String::new(),
                })
            }
        }
    }

    fn connect(&mut self, index: usize, password: String) {
        self.disconnect();
        self.connecting = Some(index);
        let config = self.connections[index].clone();
        self.status = Status::Info(format!("connecting to {}…", config.name));
        let generation = self.generation;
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

    /// Drops the connection (or a connect in progress) and forgets the tree.
    fn disconnect(&mut self) {
        if self.active.is_some() || self.connecting.is_some() {
            self.status = Status::Info("disconnected".into());
        }
        self.generation += 1;
        self.active = None;
        self.connecting = None;
        self.tree.clear();
    }

    fn prompt_key(&mut self, code: KeyCode) {
        let Some(p) = &mut self.password_prompt else {
            return;
        };
        match code {
            KeyCode::Char(c) => p.input.push(c),
            KeyCode::Backspace => {
                p.input.pop();
            }
            KeyCode::Esc => self.password_prompt = None,
            KeyCode::Enter => {
                let p = self.password_prompt.take().unwrap();
                self.connect(p.index, p.input);
            }
            _ => {}
        }
    }

    fn click(&mut self, x: u16, y: u16) {
        let Some(panel) = self.panel_at(x, y) else {
            return;
        };
        self.focus = panel;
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
                self.conn_list.select(Some(row));
                if repeat.is_some() {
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

    fn wheel(&mut self, x: u16, y: u16, delta: isize) {
        match self.panel_at(x, y) {
            Some(Panel::Connections) => self.conn_move(delta),
            Some(Panel::Schema) => self.tree.scroll(delta * 3),
            _ => {}
        }
    }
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
        terminal.draw(|f| ui::draw(f, &mut app))?;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ui::tree::tests::{column, schema, table};
    use db_xctr::config::{DbKind, TlsMode};
    use db_xctr::db::{BoxFuture, QueryResult};
    use ratatui::{
        Terminal,
        backend::TestBackend,
        crossterm::event::{KeyEvent, MouseEvent},
    };
    use std::collections::BTreeMap;

    /// Answers `list_children` from a fixed schema: shop -> customers (view: totals).
    pub struct FakeDriver;

    impl Driver for FakeDriver {
        fn execute<'a>(&'a self, _: &'a str, _: usize) -> BoxFuture<'a, QueryResult> {
            Box::pin(async { anyhow::bail!("not supported") })
        }
        fn cancel(&self) -> BoxFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn list_children<'a>(&'a self, path: &'a NodePath) -> BoxFuture<'a, Vec<SchemaNode>> {
            Box::pin(async move {
                Ok(match path {
                    NodePath::Root => vec![schema("shop")],
                    NodePath::Schema(_) => vec![table("customers", false), table("totals", true)],
                    NodePath::Table { .. } => vec![column("id", true), column("name", false)],
                })
            })
        }
        fn schema_columns<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, BTreeMap<String, Vec<String>>> {
            Box::pin(async { Ok(BTreeMap::new()) })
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
        }
    }

    fn new_app() -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (App::new(tx), rx)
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

    /// Connected to `FakeDriver` with the root loaded, drawn at 100x30.
    pub async fn connected_app() -> (App, mpsc::UnboundedReceiver<AppMsg>) {
        let (mut app, mut rx) = new_app();
        app.connections = vec![conn("a"), conn("b")];
        app.conn_list.select(Some(0));
        app.handle(AppMsg::Connected {
            generation: 0,
            index: 0,
            result: Ok(Arc::new(FakeDriver)),
        });
        let msg = rx.recv().await.unwrap();
        app.handle(msg);
        draw(&mut app);
        (app, rx)
    }

    #[test]
    fn tab_cycles_and_wraps() {
        let (mut app, _rx) = new_app();
        for expected in [
            Panel::Schema,
            Panel::Editor,
            Panel::Results,
            Panel::Connections,
        ] {
            app.handle(key(KeyCode::Tab));
            assert_eq!(app.focus, expected);
        }
        app.handle(key(KeyCode::BackTab));
        assert_eq!(app.focus, Panel::Results);
    }

    #[test]
    fn number_keys_jump() {
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Panel::Editor);
        app.handle(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Panel::Connections);
    }

    #[test]
    fn q_quits_except_in_editor() {
        let (mut app, _rx) = new_app();
        app.handle(key(KeyCode::Char('3')));
        app.handle(key(KeyCode::Char('q')));
        assert!(!app.quit);
        app.handle(key(KeyCode::Char('2')));
        app.handle(key(KeyCode::Char('q')));
        assert!(app.quit);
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

    #[test]
    fn password_prompt_takes_keys_and_cancels() {
        let (mut app, _rx) = new_app();
        app.connections = vec![conn("no such env var here")];
        app.conn_list.select(Some(0));
        app.handle(key(KeyCode::Enter));
        assert!(app.password_prompt.is_some());
        for c in ['q', '1', 'x'] {
            app.handle(key(KeyCode::Char(c)));
        }
        app.handle(key(KeyCode::Backspace));
        assert_eq!(app.password_prompt.as_ref().unwrap().input, "q1");
        assert!(!app.quit);
        app.handle(key(KeyCode::Esc));
        assert!(app.password_prompt.is_none());
        assert!(app.connecting.is_none());
    }

    #[tokio::test]
    async fn connect_loads_root_and_expand_loads_table() {
        let (mut app, mut rx) = connected_app().await;
        assert!(matches!(app.status, Status::Info(ref s) if s == "connected to a"));
        app.handle(key(KeyCode::Char('2')));
        app.handle(key(KeyCode::Right));
        app.handle(rx.recv().await.unwrap());
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        app.handle(rx.recv().await.unwrap());
        assert_eq!(app.tree.rows().len(), 5); // shop, customers, id, name, totals

        // A result from before a disconnect is dropped.
        app.handle(key(KeyCode::Char('r')));
        app.handle(key(KeyCode::Char('1')));
        app.handle(key(KeyCode::Char('d')));
        assert!(app.active.is_none());
        app.handle(rx.recv().await.unwrap());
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

    #[tokio::test]
    async fn rows_hit_and_click_toggles() {
        // 100x30: Connections rows start at y=1, Schema border at y=12, rows from y=13.
        let (mut app, mut rx) = connected_app().await;
        assert_eq!(app.row_at(Panel::Connections, 5, 1), Some(0));
        assert_eq!(app.row_at(Panel::Connections, 5, 2), Some(1));
        assert_eq!(app.row_at(Panel::Connections, 5, 3), None);
        assert_eq!(app.row_at(Panel::Connections, 0, 1), None); // border
        assert_eq!(app.row_at(Panel::Schema, 5, 13), Some(0));
        assert_eq!(app.row_at(Panel::Schema, 5, 14), None);

        app.handle(click(5, 2));
        assert_eq!(app.conn_list.selected(), Some(1));
        assert_eq!(app.focus, Panel::Connections);

        // Click on the arrow of "shop" expands it; the second click of a double-click
        // does not collapse it again.
        app.handle(click(1, 13));
        app.handle(click(1, 13));
        assert_eq!(app.focus, Panel::Schema);
        app.handle(rx.recv().await.unwrap());
        assert_eq!(app.tree.rows().len(), 3);
        // Click on an unselected row selects, a click on the selected row toggles.
        app.handle(click(10, 14));
        assert_eq!(app.tree.selected(), Some(1));
        assert_eq!(app.tree.rows().len(), 3);
        app.last_click = None;
        app.handle(click(10, 14));
        app.handle(rx.recv().await.unwrap());
        assert_eq!(app.tree.rows().len(), 5);
    }

    #[tokio::test]
    async fn wheel_scrolls_panel_under_pointer() {
        let (mut app, _rx) = connected_app().await;
        app.tree.loaded(
            &NodePath::Root,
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
                ..conn("docker")
            }];
            app.focus = Panel::Schema;
            app.connect(0, "test".into());
            let connected = rx.recv().await.unwrap();
            app.handle(connected);
            for name in ["", "shop", "customers"] {
                if !name.is_empty() {
                    let rows = app.tree.rows();
                    let i = rows.iter().position(|r| {
                        r.node.is_some_and(|n| matches!(&n.item,
                            SchemaNode::Schema { name: s } | SchemaNode::Table { name: s, .. } if s == name))
                    });
                    drop(rows);
                    app.tree
                        .select(i.unwrap_or_else(|| panic!("{kind:?}: no {name}")));
                    app.handle(key(KeyCode::Right));
                }
                let msg = rx.recv().await.unwrap();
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
        }
    }
}
