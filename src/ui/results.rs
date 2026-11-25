use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style, Stylize},
    widgets::{Paragraph, Wrap},
};

use super::grid::{Grid, cell_text, fit};
use super::selected_style;
use crate::app::{App, Outcome, Panel};

/// Draws the last result into `area`, the panel inside its border.
pub fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Panel::Results;
    let Some(r) = &mut app.results else {
        let hint = "F5 / Ctrl-R / Ctrl-Enter in the editor runs the statement under the cursor.";
        frame.render_widget(
            Paragraph::new(hint.dark_gray()).wrap(Wrap { trim: false }),
            area,
        );
        return;
    };
    match &mut r.outcome {
        Outcome::Rows(g) => draw_grid(frame, area, g, focused),
        Outcome::Affected(n) => frame.render_widget(
            Paragraph::new(format!(
                "{n} row{} affected",
                if *n == 1 { "" } else { "s" }
            )),
            area,
        ),
        Outcome::Error(e) => frame.render_widget(
            Paragraph::new(e.as_str()).red().wrap(Wrap { trim: false }),
            area,
        ),
    }
}

/// Row count, truncation and time, for the bottom border.
pub fn footer(app: &App) -> String {
    let Some(r) = &app.results else {
        return String::new();
    };
    let ms = r.elapsed.as_millis();
    match &r.outcome {
        Outcome::Rows(g) if g.truncated => {
            format!(" first {} rows (truncated) · {ms} ms ", g.rows.len())
        }
        Outcome::Rows(g) => format!(" {} rows · {ms} ms ", g.rows.len()),
        _ => format!(" {ms} ms "),
    }
}

/// Header plus the visible rows; only visible cells are touched.
fn draw_grid(frame: &mut Frame, area: Rect, g: &mut Grid, focused: bool) {
    g.clamp(area.height.saturating_sub(1) as usize, area.width as usize);
    let buf = frame.buffer_mut();
    let sep = Style::new().fg(Color::DarkGray);
    let cols = g.visible_cols();
    let put = |buf: &mut ratatui::buffer::Buffer, x: usize, y: u16, text: &str, w: usize, style| {
        let max = (area.width as usize).saturating_sub(x).min(w);
        buf.set_stringn(area.x + x as u16, y, text, max, style);
    };
    for &(c, x, w) in &cols {
        let style = Style::new().add_modifier(Modifier::BOLD);
        put(buf, x, area.y, &fit(&g.columns[c], w), w, style);
        put(buf, x + w, area.y, "│", 1, sep);
    }
    for (i, row) in g.visible_rows().enumerate() {
        let y = area.y + 1 + i as u16;
        for &(c, x, w) in &cols {
            let v = g.rows[row].get(c).unwrap_or(&None);
            let mut style = match v {
                None => Style::new().fg(Color::DarkGray).add_modifier(Modifier::DIM),
                Some(_) => Style::new(),
            };
            if (row, c) == (g.row, g.col) {
                style = style.patch(selected_style(focused));
            }
            // Pad so the selection highlight covers the whole cell.
            put(
                buf,
                x,
                y,
                &format!("{:w$}", fit(&cell_text(v), w)),
                w,
                style,
            );
            put(buf, x + w, y, "│", 1, sep);
        }
    }
}
