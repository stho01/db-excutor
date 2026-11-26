use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{List, Paragraph, Wrap},
};

use super::selected_style;
use crate::app::{App, ConnRow, Panel, conn_rows, password_env};

const EXAMPLE: &str = r#"[[connection]]
name = "local-pg"
kind = "postgres"  # or "mysql"
host = "127.0.0.1"
port = 5432
user = "me"
database = "app"
read_only = false"#;

/// Draws the connection list (or a how-to when there is none) into `area`, the panel inside
/// its border.
pub fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    if app.connections.is_empty() {
        let path = app
            .config_path
            .as_ref()
            .map_or("connections.toml".into(), |p| p.display().to_string());
        let mut lines = vec![
            Line::from("No connections. Press a to add one, or create").dark_gray(),
            Line::from(path).yellow(),
            Line::from("like this:").dark_gray(),
        ];
        lines.extend(EXAMPLE.lines().map(Line::from));
        lines.push(
            Line::from(format!(
                "Password: env {}, keyring or prompt",
                password_env("local-pg")
            ))
            .dark_gray(),
        );
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
        return;
    }

    let rows = conn_rows(&app.connections);
    // Scrolling up onto a group's first connection shows its header too.
    if let Some(s) = app.conn_list.selected()
        && s > 0
        && matches!(rows.get(s - 1), Some(ConnRow::Group(_)))
        && app.conn_list.offset() >= s
    {
        *app.conn_list.offset_mut() = s - 1;
    }
    let active = app.active.as_ref().map(|a| a.index);
    let items = rows.iter().map(|&row| {
        let i = match row {
            ConnRow::Group(g) => return Line::from(g.to_string()).dark_gray().bold(),
            ConnRow::Conn(i) => i,
        };
        let c = &app.connections[i];
        let mark = if active == Some(i) {
            "● ".green()
        } else if app.connecting == Some(i) {
            "… ".yellow()
        } else {
            "  ".into()
        };
        let indent = if c.group.is_some() { "  " } else { "" };
        let mut spans = vec![
            Span::raw(indent),
            mark,
            Span::raw(c.name.clone()),
            format!(" {:?}", c.kind).to_lowercase().dark_gray(),
        ];
        if c.read_only {
            spans.push(Span::styled(" ro", Style::new().fg(Color::Yellow)));
        }
        Line::from(spans)
    });
    let list = List::new(items).highlight_style(selected_style(app.focus == Panel::Connections));
    frame.render_stateful_widget(list, area, &mut app.conn_list);
}
