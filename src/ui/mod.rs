use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};

use crate::app::{App, Panel};

const STATUS_HINTS: &str = " 1-4/Tab: focus · click: focus · ?: help · q: quit";

const HELP: &[&str] = &[
    "1-4          jump to panel",
    "Tab          next panel",
    "Shift-Tab    previous panel",
    "Mouse click  focus panel",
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

    frame.render_widget(
        Paragraph::new(STATUS_HINTS).style(Style::new().fg(Color::DarkGray)),
        status,
    );

    if app.show_help {
        draw_help(frame, frame.area());
    }
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let popup = area.centered(
        Constraint::Length(40),
        Constraint::Length(HELP.len() as u16 + 2),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(HELP.iter().map(|&l| Line::from(l)).collect::<Vec<_>>())
            .block(Block::bordered().title("Keys")),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn renders_panel_titles() {
        let mut app = App::default();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        for title in ["Connections", "Schema", "Editor", "Results"] {
            assert!(text.contains(title), "missing {title}");
        }
    }
}
