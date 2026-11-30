//! Modal popups: connection form, password prompt, delete and run confirmations, history,
//! CSV export, cell edit.
//! Each returns its rectangle for mouse hit-testing (`App::modal_area`).

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use super::grid::fit;
use super::{buttons, popup};
use crate::app::{
    App, CONFIRM_BUTTONS, ConfirmRun, EDIT_HINT, EXPORT_BUTTONS, EditPopup, ExportPrompt,
    HistoryPopup, PROD_WRITE, PROMPT_BUTTONS, PasswordPrompt, password_env,
};
use crate::form::{self, Field, Form};
use crate::line_edit::LineEdit;

fn check(b: bool) -> &'static str {
    if b { "[x]" } else { "[ ]" }
}

/// `label` then the field with its cursor, in the room left inside popup `r`.
fn prompt_line(mut label: Vec<Span<'static>>, e: &LineEdit, r: Rect, mask: bool) -> Line<'static> {
    let used: usize = label.iter().map(Span::width).sum();
    label.extend(e.spans((r.width as usize).saturating_sub(2 + used), mask));
    Line::from(label)
}

pub fn form(frame: &mut Frame, area: Rect, f: &Form) -> Rect {
    let title = match f.editing {
        Some(_) => "Edit connection",
        None => "Add connection",
    };
    let r = popup(
        frame,
        area,
        area.width.saturating_sub(4).min(72),
        form::ROWS as u16 + 2,
    );
    let value_w = (r.width as usize).saturating_sub(form::LABEL_W + 3);
    let mut lines: Vec<Line> = Field::ALL
        .iter()
        .enumerate()
        .map(|(i, &field)| {
            let focused = i == f.focus;
            let label = Span::styled(
                format!("{:w$}", field.label(), w = form::LABEL_W),
                if focused {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                },
            );
            let mut spans = vec![label, Span::raw(" ")];
            match f.focused_text().filter(|_| focused) {
                Some(e) => spans.extend(e.spans(value_w, false)),
                None => spans.push(Span::raw(f.value(field))),
            }
            let hint = match field {
                Field::Kind | Field::Tls if focused => " (Space: change)",
                Field::ReadOnly | Field::SavePassword if focused => " (Space: toggle)",
                Field::Database if f.kind == db_xctr::config::DbKind::Postgres => {
                    " optional (postgres)"
                }
                Field::Database | Field::Group => " optional",
                Field::Password if f.editing.is_some() => " empty: keep saved",
                _ => "",
            };
            spans.push(Span::styled(hint, Style::new().fg(Color::DarkGray)));
            Line::from(spans)
        })
        .collect();
    // A message too long for its line is cut and ends in `F1: full message`.
    let message = |m: &str| super::status_text(m, r.width.saturating_sub(1)).0[1..].to_string();
    lines.push(match &f.message {
        Some((true, m)) => Line::from(message(m)).red(),
        Some((false, m)) => Line::from(message(m)).green(),
        None => Line::default(),
    });
    lines.push(buttons(&form::BUTTONS.map(|b| b.0)));
    lines.push(
        Line::from("Enter: save · Ctrl-T: test · Esc: cancel · Tab/Up/Down: field").dark_gray(),
    );
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title)),
        r,
    );
    r
}

pub fn password(frame: &mut Frame, area: Rect, app: &App, p: &PasswordPrompt) -> Rect {
    let name = &app.connections[p.index].name;
    let r = popup(frame, area, area.width.saturating_sub(4).min(70), 6);
    let lines = vec![
        prompt_line(vec!["> ".into()], &p.input, r, true),
        Line::from(format!("{} save in keyring (Tab)", check(p.save))),
        buttons(&PROMPT_BUTTONS),
        Line::from(format!(
            "Enter: connect · Esc: cancel · or set {}",
            password_env(name)
        ))
        .dark_gray(),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(format!("Password for {name}"))),
        r,
    );
    r
}

pub fn confirm_delete(frame: &mut Frame, area: Rect, name: &str) -> Rect {
    let lines = vec![
        Line::from(format!("Delete {name}? Its saved password goes too.")),
        buttons(&CONFIRM_BUTTONS),
    ];
    let r = popup(frame, area, area.width.saturating_sub(4).min(60), 4);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title("Delete connection").red()),
        r,
    );
    r
}

/// Lines: reason, the statement on one line (clipped), buttons (row 2), keys. Typed
/// variant: no buttons, the name to type and the input instead.
pub fn confirm_run(frame: &mut Frame, area: Rect, c: &ConfirmRun) -> Rect {
    let r = popup(frame, area, area.width.saturating_sub(4).min(80), 6);
    let w = r.width.saturating_sub(2) as usize;
    let sql = fit(&c.sql.split_whitespace().collect::<Vec<_>>().join(" "), w);
    let (title, lines) = match &c.typed {
        Some(t) => (
            "Destructive statement on production",
            vec![
                Line::from(format!("{} on {}.", c.why, c.connection)),
                Line::from(sql).yellow(),
                prompt_line(
                    vec![
                        "type ".into(),
                        Span::raw(c.connection.clone()).bold(),
                        " to run: ".into(),
                    ],
                    t,
                    r,
                    false,
                ),
                Line::from("Enter: run if the name matches · Esc: cancel").dark_gray(),
            ],
        ),
        None => (
            if c.why == PROD_WRITE {
                "Write on production"
            } else {
                "Destructive statement"
            },
            vec![
                Line::from(format!("{} on {}. Run it?", c.why, c.connection)),
                Line::from(sql).yellow(),
                buttons(&CONFIRM_BUTTONS),
                Line::from("y: run · n Esc Enter: cancel").dark_gray(),
            ],
        ),
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title).red()),
        r,
    );
    r
}

pub fn export(frame: &mut Frame, area: Rect, x: &ExportPrompt) -> Rect {
    let note = match (&x.error, x.confirm) {
        (Some(e), _) => Line::from(e.clone()).red(),
        (None, true) => Line::from("file exists · Enter again: overwrite · Esc: cancel").yellow(),
        (None, false) => Line::from("Enter: write CSV · Esc: cancel").dark_gray(),
    };
    let r = popup(frame, area, area.width.saturating_sub(4).min(80), 5);
    let lines = vec![
        prompt_line(vec!["> ".into()], &x.path, r, false),
        note,
        buttons(&EXPORT_BUTTONS),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title("Export result as CSV")),
        r,
    );
    r
}

/// The new value of one cell: a text area, the column in the title, the keys at the bottom.
pub fn edit(frame: &mut Frame, area: Rect, p: &EditPopup) -> Rect {
    let r = popup(
        frame,
        area,
        area.width.saturating_sub(4).min(100),
        area.height.saturating_sub(4).min(14),
    );
    let was = if p.original.is_none() {
        " · currently NULL"
    } else {
        ""
    };
    let block = Block::bordered()
        .title(format!("Edit {}{was}", p.title))
        .title_bottom(Line::from(EDIT_HINT).dark_gray());
    let inner = block.inner(r);
    frame.render_widget(block, r);
    frame.render_widget(&p.text, inner);
    r
}

pub fn history(frame: &mut Frame, area: Rect, app: &App, h: &mut HistoryPopup) -> Rect {
    let r = popup(
        frame,
        area,
        area.width.saturating_sub(4).min(110),
        area.height.saturating_sub(4).min(24),
    );
    h.rows = r.height.saturating_sub(3) as usize;
    h.offset = h.offset.min(h.matches.len().saturating_sub(h.rows));
    let mut lines = vec![prompt_line(
        vec![Span::styled("filter: ", Style::new().fg(Color::DarkGray))],
        &h.filter,
        r,
        false,
    )];
    if h.matches.is_empty() {
        lines.push(Line::from("no statements").dark_gray());
    }
    for (i, &e) in h.matches.iter().enumerate().skip(h.offset).take(h.rows) {
        let e = &app.history[e];
        let style = if i == h.selected {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        let mark = if e.ok { "  " } else { "✗ " };
        lines.push(
            Line::from(vec![
                Span::styled(mark, Style::new().fg(Color::Red)),
                Span::styled(
                    format!("{} {} ", &e.ts[..16.min(e.ts.len())], e.connection),
                    Style::new().fg(Color::DarkGray),
                ),
                Span::raw(e.sql.split_whitespace().collect::<Vec<_>>().join(" ")),
            ])
            .style(style),
        );
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::bordered().title(
                "History (F2) · type to filter · Enter: insert · click twice: insert · Esc",
            )),
        r,
    );
    r
}
