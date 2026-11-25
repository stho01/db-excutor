mod connections;
mod schema;
pub mod tree;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};

use crate::app::{App, Panel, Status, password_env};

const STATUS_HINTS: &str = "1-4/Tab: focus · Enter: open · ?: help · q: quit";

const HELP: &[&str] = &[
    "1-4          jump to panel",
    "Tab          next panel",
    "Shift-Tab    previous panel",
    "Up/Down j/k  move",
    "Enter        connect / expand-collapse",
    "d            disconnect",
    "Right/Left   expand / collapse",
    "r            reload schema node",
    "Mouse        click: select, again: open",
    "?            toggle this help",
    "Esc          close help",
    "q            quit (not in editor)",
    "Ctrl-C       quit",
];

/// Draws the whole screen and records panel areas on `app` for hit-testing.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let [main, status] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Min(0)]).areas(main);
    let [connections, schema] =
        Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(left);
    let [editor, results] =
        Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(right);

    app.panel_areas = vec![
        (Panel::Connections, connections),
        (Panel::Schema, schema),
        (Panel::Editor, editor),
        (Panel::Results, results),
    ];
    for (i, &(panel, area)) in app.panel_areas.iter().enumerate() {
        let border = if panel == app.focus {
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        let block = Block::bordered()
            .title(format!("[{}] {}", i + 1, panel.title()))
            .border_style(border);
        frame.render_widget(block, area);
    }
    connections::draw(frame, inner(connections), app);
    schema::draw(frame, inner(schema), app);

    draw_status(frame, status, app);

    if let Some(p) = &app.password_prompt {
        draw_password(frame, frame.area(), app, p.index, p.input.chars().count());
    } else if app.show_help {
        draw_help(frame, frame.area());
    }
}

fn inner(area: Rect) -> Rect {
    area.inner(Margin::new(1, 1))
}

/// Highlight of the selected row; dimmer when the panel has no focus.
fn selected_style(focused: bool) -> Style {
    if focused {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().bg(Color::DarkGray)
    }
}

/// Row index under (x, y) for a bordered list panel scrolled by `offset`.
pub fn row_at(area: Rect, offset: usize, len: usize, x: u16, y: u16) -> Option<usize> {
    let inner = inner(area);
    if !inner.contains(Position { x, y }) {
        return None;
    }
    let row = offset + (y - inner.y) as usize;
    (row < len).then_some(row)
}

/// An error too long for the status bar is also shown in a popup.
pub fn error_needs_popup(error: &str, width: u16) -> bool {
    error.contains('\n') || error.chars().count() + 1 > width as usize
}

fn draw_status(frame: &mut Frame, area: Rect, app: &mut App) {
    app.status_width = area.width;
    let msg = match &app.status {
        Status::Error(e) => {
            frame.render_widget(
                Paragraph::new(format!(" {}", e.replace('\n', " ")))
                    .red()
                    .bold(),
                area,
            );
            if error_needs_popup(e, area.width) {
                draw_error(frame, frame.area(), e);
            }
            return;
        }
        Status::Info(s) => s.clone(),
        Status::None => match &app.active {
            Some(a) => {
                let c = &app.connections[a.index];
                let ro = if c.read_only { ", read-only" } else { "" };
                format!("{} ({:?}{ro})", c.name, c.kind).to_lowercase()
            }
            None => "not connected".into(),
        },
    };
    let line = Line::from(vec![
        Span::raw(format!(" {msg} · ")),
        Span::styled(STATUS_HINTS, Style::new().fg(Color::DarkGray)),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn popup(frame: &mut Frame, area: Rect, width: u16, height: u16) -> Rect {
    let r = area.centered(Constraint::Length(width), Constraint::Length(height));
    frame.render_widget(Clear, r);
    r
}

fn draw_error(frame: &mut Frame, area: Rect, error: &str) {
    let width = area.width.saturating_sub(4).min(80);
    let text = Paragraph::new(error.to_string())
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title("Error · any key closes").red());
    // shortcut: counts chars, not word-wrapped width, plus one spare line; very long errors may cut off.
    let inner = width.saturating_sub(2).max(1) as usize;
    let lines: usize = error
        .lines()
        .map(|l| l.chars().count().max(1).div_ceil(inner))
        .sum();
    let height = (lines as u16 + 3).min(area.height);
    let r = popup(frame, area, width, height);
    frame.render_widget(text, r);
}

fn draw_password(frame: &mut Frame, area: Rect, app: &App, index: usize, len: usize) {
    let name = &app.connections[index].name;
    let lines = vec![
        Line::from(format!("> {}", "*".repeat(len))),
        Line::from(format!(
            "Enter: connect · Esc: cancel · or set {}",
            password_env(name)
        ))
        .dark_gray(),
    ];
    let r = popup(frame, area, area.width.saturating_sub(4).min(70), 4);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(format!("Password for {name}"))),
        r,
    );
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let r = popup(frame, area, 44, HELP.len() as u16 + 2);
    frame.render_widget(
        Paragraph::new(HELP.iter().map(|&l| Line::from(l)).collect::<Vec<_>>())
            .block(Block::bordered().title("Keys")),
        r,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::connected_app;
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};

    fn screen(app: &mut App) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn renders_panel_titles_and_config_hint() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        let text = screen(&mut app).concat();
        for s in [
            "Connections",
            "Schema",
            "Editor",
            "Results",
            "No connections",
            "[[connection]]",
            "Not connected",
        ] {
            assert!(text.contains(s), "missing {s}");
        }
    }

    #[test]
    fn row_hit_testing() {
        let area = Rect::new(0, 10, 20, 5); // rows at y 11..=13
        assert_eq!(row_at(area, 0, 10, 1, 11), Some(0));
        assert_eq!(row_at(area, 4, 10, 1, 13), Some(6));
        assert_eq!(row_at(area, 8, 10, 1, 13), None); // past the end
        assert_eq!(row_at(area, 0, 10, 1, 10), None); // top border
        assert_eq!(row_at(area, 0, 10, 0, 11), None); // left border
        assert_eq!(row_at(area, 0, 10, 1, 14), None); // bottom border
    }

    #[tokio::test]
    async fn renders_populated_tree() {
        let (mut app, mut rx) = connected_app().await;
        app.focus = Panel::Schema;
        app.handle(crate::app::AppMsg::Input(
            ratatui::crossterm::event::Event::Key(KeyCode::Enter.into()),
        ));
        app.handle(rx.recv().await.unwrap());
        app.tree.move_by(1);
        app.handle(crate::app::AppMsg::Input(
            ratatui::crossterm::event::Event::Key(KeyCode::Right.into()),
        ));
        let lines = screen(&mut app);
        assert!(lines[1].contains("● a postgres ro"), "{}", lines[1]);
        // Schema panel rows from y=13, inside the border at x=1.
        let cells = |l: &String| {
            l.chars()
                .skip(1)
                .take(28)
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        let tree: Vec<String> = lines[13..18].iter().map(cells).collect();
        assert_eq!(
            tree,
            [
                "▾ shop",
                "  ▾ customers",
                "      loading…",
                "  ▸ totals view",
                ""
            ]
        );
        app.handle(rx.recv().await.unwrap());
        let lines = screen(&mut app);
        let tree: Vec<String> = lines[13..18].iter().map(cells).collect();
        assert!(
            tree[2].starts_with("      id integer not null PK"),
            "{}",
            tree[2]
        );
        assert!(tree[3].starts_with("      name integer"), "{}", tree[3]);
        assert!(!tree[3].contains("not null"));
        assert!(tree[4].starts_with("  ▸ totals view"));
        assert!(
            lines[29].contains("a (postgres, read-only)") || lines[29].contains("connected to a")
        );
    }
}
