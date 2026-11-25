use ratatui::{
    DefaultTerminal,
    crossterm::event::{
        self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
};
use tokio::sync::mpsc;

use crate::ui;

/// Everything the event loop reacts to. Background tasks (queries, schema loads, LSP)
/// add their own variants and send them over the same channel.
#[derive(Debug)]
pub enum AppMsg {
    Input(Event),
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

#[derive(Default)]
pub struct App {
    pub focus: Panel,
    pub show_help: bool,
    pub quit: bool,
    /// Panel rectangles from the last draw, for mouse hit-testing.
    pub panel_areas: Vec<(Panel, Rect)>,
}

impl App {
    pub fn panel_at(&self, x: u16, y: u16) -> Option<Panel> {
        self.panel_areas
            .iter()
            .find(|(_, r)| r.contains(Position { x, y }))
            .map(|&(p, _)| p)
    }

    pub fn handle(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Input(ev) => self.handle_input(ev),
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
                match key.code {
                    KeyCode::Char('q') if self.focus != Panel::Editor => self.quit = true,
                    KeyCode::Char('?') => self.show_help = !self.show_help,
                    KeyCode::Esc => self.show_help = false,
                    KeyCode::Char(c @ '1'..='4') => {
                        self.focus = Panel::ALL[c as usize - '1' as usize];
                    }
                    KeyCode::Tab => self.focus = self.focus.next(),
                    KeyCode::BackTab => self.focus = self.focus.prev(),
                    _ => {}
                }
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                if let Some(p) = self.panel_at(m.column, m.row) {
                    self.focus = p;
                }
            }
            _ => {}
        }
    }
}

/// Runs until the user quits. Input is read on a plain thread and fed into the channel,
/// so the loop only ever awaits messages and never blocks on the terminal.
pub async fn run(terminal: &mut DefaultTerminal) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    // A std thread, not spawn_blocking: the runtime would wait for it on shutdown.
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.send(AppMsg::Input(ev)).is_err() {
                break;
            }
        }
    });

    let mut app = App::default();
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
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyEvent};

    fn key(code: KeyCode) -> AppMsg {
        AppMsg::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn drawn_app() -> App {
        let mut app = App::default();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        app
    }

    #[test]
    fn tab_cycles_and_wraps() {
        let mut app = App::default();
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
        let mut app = App::default();
        app.handle(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Panel::Editor);
        app.handle(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Panel::Connections);
    }

    #[test]
    fn q_quits_except_in_editor() {
        let mut app = App::default();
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
        let click = ratatui::crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 50,
            row: 27,
            modifiers: KeyModifiers::NONE,
        };
        app.handle(AppMsg::Input(Event::Mouse(click)));
        assert_eq!(app.focus, Panel::Results);
    }
}
