mod connections;
pub mod grid;
mod highlight;
mod popups;
mod results;
mod schema;
pub mod tree;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};

use crate::app::{App, COMPLETION_ROWS, CellPopup, Panel, Split, Status};

fn status_hints(app: &App) -> &'static str {
    match app.focus {
        Panel::Editor if app.completion.is_some() => {
            "Enter/Tab: accept · Up/Down: choose · Esc: close list"
        }
        Panel::Editor => {
            "F5/Ctrl-R: run · Ctrl-Space: complete · F2: history · Esc: leave editor · Ctrl-Q: quit"
        }
        Panel::Results => {
            "Enter: view cell · c: edit · y/Y: copy cell/row · e: export CSV · F2: history · ?: help"
        }
        Panel::Connections => {
            "Enter: connect/fold group · a/e/x: add/edit/delete · d: disconnect · F2: history · ?: help"
        }
        Panel::Schema => {
            "Enter: open/use database · r: reload · s: select rows · F2: history · ?: help · q: quit"
        }
    }
}

const HELP: &[&str] = &[
    "1-4 Tab S-Tab jump to panel, next/prev",
    "arrows j/k   move · click, again: open",
    "F1           full status/error message",
    "F2           query history",
    "F8           unsafe mode (until exit)",
    "F6 / F7      panel shorter / taller",
    "S-F6 / S-F7  left side narrower/wider",
    "S-A-arrows   move border (or drag)",
    "? / Esc      toggle / close this help",
    "q Ctrl-C     quit (not in editor)",
    "Ctrl-C       closes popups first",
    "Ctrl-Q       quit from anywhere",
    "Connections: Enter connect",
    "d            disconnect",
    "group row    Enter Space Left/Right",
    "a / e / x    add / edit / delete",
    "  form: Tab field · Space toggle",
    "  Ctrl-T test · Enter save · Esc close",
    "  password: Tab = save in keyring",
    "Schema: Enter Right/Left open/close",
    "Enter on db  use it for queries",
    "r            reload schema node",
    "s            SELECT * from table, run",
    "History: type to filter, Enter inserts",
    "Fields: arrows Home/End, word keys",
    "Editor: keys type text · Esc leaves",
    "F5 Ctrl-R    run selection/statement",
    "Ctrl-Enter   run, too (some terminals)",
    "Shift-move   select · Ctrl-A all",
    "Ctrl-arrows  word left / right",
    "Home/End     line · Ctrl: document",
    "Ctrl-C/X/V   copy / cut / paste",
    "Ctrl-Z       undo · Ctrl-Y/S-Z redo",
    "Ctrl-Bksp/Del delete word (Ctrl-W/H)",
    "Tab S-Tab    indent / outdent",
    "Ctrl-/       comment / uncomment",
    "Ctrl-D       duplicate line(s)",
    "Alt-Up/Down  move line(s)",
    "Ctrl-Shift-K delete line(s)",
    "Ctrl-Space   complete (also Ctrl-N)",
    "  list: Up/Down Ctrl-N/P choose",
    "  Enter Tab  accept · Esc close",
    "sqls         on PATH: more suggestions",
    "",
    "Results:",
    "arrows hjkl  move · PgUp/PgDn Home/End",
    "g / G        first / last row",
    "Enter        show full cell value",
    "  f          JSON/XML: formatted / raw",
    "c            edit cell · Ctrl-S saves",
    "y / Y        copy cell / row (OSC 52)",
    "e            export loaded rows as CSV",
    "Shift-wheel  scroll columns",
    "Esc Ctrl-C   cancel running query",
];

/// Draws the whole screen and records panel areas on `app` for hit-testing.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let [main, status] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
    let [connections, schema, editor, results] = panel_rects(main, app.splits);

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
        let mut block = Block::bordered()
            .title(format!("[{}] {}", i + 1, panel.title()))
            .border_style(border);
        if panel == Panel::Results {
            block = block.title_bottom(results::footer(app));
        }
        frame.render_widget(block, area);
    }
    connections::draw(frame, inner(connections), app);
    schema::draw(frame, inner(schema), app);
    draw_editor(frame, inner(editor), app);
    results::draw(frame, inner(results), app);

    if app.focus == Panel::Editor {
        draw_completion(frame, inner(editor), app);
    }
    draw_status(frame, status, app);

    let screen = frame.area();
    app.modal_area = if let Some(p) = &app.password_prompt {
        Some(popups::password(frame, screen, app, p))
    } else if let Some(f) = &app.form {
        Some(popups::form(frame, screen, f))
    } else if let Some(i) = app.confirm_delete {
        Some(popups::confirm_delete(
            frame,
            screen,
            &app.connections[i].name,
        ))
    } else if let Some(c) = &app.confirm_run {
        Some(popups::confirm_run(frame, screen, c))
    } else if let Some(mut h) = app.history_popup.take() {
        let r = popups::history(frame, screen, app, &mut h);
        app.history_popup = Some(h);
        Some(r)
    } else if let Some(x) = &app.export {
        Some(popups::export(frame, screen, x))
    } else if let Some(p) = &app.edit_popup {
        Some(popups::edit(frame, screen, p))
    } else {
        if app.show_help && app.cell_popup.is_none() {
            draw_help(frame, screen);
        }
        None
    };
    // Over a modal too: F1 shows the status message from anywhere.
    if let Some(p) = &app.cell_popup {
        draw_cell(frame, screen, p);
    }
    // Last, so nothing covers it; the next key or click closes it.
    if let Status::Error(e) = &app.status
        && error_needs_popup(e, app.status_width)
    {
        draw_error(frame, screen, e);
    }
}

/// Connections, Schema, Editor, Results in `main`. A split left at `None`, or one the area
/// is too small for, keeps the default percentage.
pub fn panel_rects(main: Rect, splits: [Option<f32>; 3]) -> [Rect; 4] {
    let cut = |s: Split, total: u16, pct: u16| {
        let (a, b) = s.mins();
        match splits[s as usize] {
            Some(r) if total >= a + b => {
                Constraint::Length(((r * total as f32).round() as u16).clamp(a, total - b))
            }
            _ => Constraint::Percentage(pct),
        }
    };
    let [left, right] =
        Layout::horizontal([cut(Split::Width, main.width, 30), Constraint::Min(0)]).areas(main);
    let [connections, schema] =
        Layout::vertical([cut(Split::Left, left.height, 40), Constraint::Min(0)]).areas(left);
    let [editor, results] =
        Layout::vertical([cut(Split::Right, right.height, 40), Constraint::Min(0)]).areas(right);
    [connections, schema, editor, results]
}

/// Buttons on one line, one space apart.
pub fn buttons(labels: &[&str]) -> Line<'static> {
    Line::from(labels.join(" ")).bold()
}

/// Which of `buttons(labels)` is at column `dx` of its line.
pub fn button_at(labels: &[&str], dx: u16) -> Option<usize> {
    let mut x = 0;
    for (i, l) in labels.iter().enumerate() {
        let w = l.chars().count();
        if (x..x + w).contains(&(dx as usize)) {
            return Some(i);
        }
        x += w + 1;
    }
    None
}

/// The cursor is only shown while the editor has focus.
fn draw_editor(frame: &mut Frame, area: Rect, app: &mut App) {
    let cursor = if app.focus == Panel::Editor {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new()
    };
    app.editor.set_cursor_style(cursor);
    frame.render_widget(&app.editor, area);
    highlight::highlight(frame.buffer_mut(), area, &app.editor, app.db_kind());
}

/// Completion list under the start of the typed word, above it if there is no room below.
/// The selected item's ghost text is drawn dim from the cursor cell, clipped to the editor;
/// the list never covers the cursor row.
fn draw_completion(frame: &mut Frame, editor: Rect, app: &mut App) {
    let back = app.cursor_offset();
    let (top, left) = app.editor.scroll_offset();
    let sc = app.editor.screen_cursor();
    let ghost = app.completion_ghost();
    let Some(p) = &mut app.completion else {
        return;
    };
    let back = back.saturating_sub(p.start) as u16;
    let cursor_x = editor.x + (sc.col as u16).saturating_sub(left);
    let x = cursor_x.saturating_sub(back);
    let y = editor.y + (sc.row as u16).saturating_sub(top);
    if let Some(g) = ghost
        && cursor_x < editor.right()
        && y < editor.bottom()
    {
        // Patches the style: the cursor cell keeps its REVERSED, so the cursor stays visible.
        let max = (editor.right() - cursor_x) as usize;
        frame
            .buffer_mut()
            .set_stringn(cursor_x, y, g, max, Style::new().fg(Color::DarkGray));
    }
    let label_w = p
        .items
        .iter()
        .map(|i| grid::text_width(&i.label))
        .max()
        .unwrap_or(0);
    let detail_w = p
        .items
        .iter()
        .filter_map(|i| i.detail.as_ref().map(|d| grid::text_width(d) + 1))
        .max()
        .unwrap_or(0);
    let width = (label_w + detail_w + 4).clamp(16, 60) as u16;
    let height = p.items.len().min(COMPLETION_ROWS) as u16 + 2;
    let r = completion_rect(frame.area(), x, y, width, height);
    p.rows = r.height.saturating_sub(2) as usize;
    p.offset = p.offset.min(p.items.len().saturating_sub(p.rows));
    p.area = Some(r);
    let lines: Vec<Line> = p
        .items
        .iter()
        .enumerate()
        .skip(p.offset)
        .take(p.rows)
        .map(|(i, it)| {
            let style = if i == p.selected {
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                Style::new()
            };
            Line::from(vec![
                Span::styled(
                    format!("{} ", it.kind.marker()),
                    Style::new().fg(Color::DarkGray),
                ),
                Span::raw(grid::fit_pad(&it.label, label_w)),
                Span::styled(
                    format!(" {}", it.detail.as_deref().unwrap_or("")),
                    Style::new().fg(Color::DarkGray),
                ),
            ])
            .style(style)
        })
        .collect();
    frame.render_widget(Clear, r);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().border_style(Color::DarkGray)),
        r,
    );
}

/// A `width` x `height` box below screen row `y` starting at column `x`; above `y` when it
/// fits better there. Shrunk and moved left to stay on `screen`.
pub fn completion_rect(screen: Rect, x: u16, y: u16, width: u16, height: u16) -> Rect {
    let below = screen.bottom().saturating_sub(y + 1);
    let above = y.saturating_sub(screen.y);
    let (top, height) = if height <= below || below >= above {
        (y + 1, height.min(below))
    } else {
        let h = height.min(above);
        (y - h, h)
    };
    let width = width.min(screen.width);
    let x = x.min(screen.right() - width).max(screen.x);
    Rect::new(x, top, width, height)
}

fn draw_cell(frame: &mut Frame, area: Rect, p: &CellPopup) {
    let r = popup(
        frame,
        area,
        area.width.saturating_sub(4).min(100),
        area.height.saturating_sub(4),
    );
    let (kind, text) = p.shown();
    let name = p.title;
    let title = match &p.formatted {
        None => format!("{name} · j/k: scroll · y: copy · any key closes"),
        Some((fmt, _)) => {
            let other = if p.show_raw { fmt } else { "raw" };
            format!("{name} · {kind} · f: {other} · j/k: scroll · y: copy · any key closes")
        }
    };
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((p.scroll, 0))
            .block(Block::bordered().title(title)),
        r,
    );
}

fn inner(area: Rect) -> Rect {
    area.inner(Margin::new(1, 1))
}

/// Highlight of the selected row; dimmer when the panel has no focus.
fn selected_style(focused: bool) -> Style {
    if focused {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        // Darker than DarkGray, so dark-gray detail text on the row stays readable.
        Style::new().bg(Color::Indexed(238))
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
    error.contains('\n') || grid::text_width(error) + 1 > width as usize
}

/// Ends a status message that is cut; F1 shows all of it.
pub const MORE: &str = " F1: full message";

/// ` {msg}` for a status bar `width` cells wide, and whether it was cut. A cut message (too
/// wide, or more than one line) ends in `…` and `MORE`.
fn status_text(msg: &str, width: u16) -> (String, bool) {
    let line = format!(" {}", msg.replace('\n', " "));
    if !msg.contains('\n') && grid::text_width(&line) <= width as usize {
        return (line, false);
    }
    let room = (width as usize).saturating_sub(MORE.len());
    let mut cut = grid::fit(&line, room);
    if !cut.ends_with('…') {
        cut.push('…');
    }
    (cut + MORE, true)
}

const UNSAFE: &str = " UNSAFE ";
const PROD: &str = " PROD ";

fn draw_status(frame: &mut Frame, area: Rect, app: &mut App) {
    // Connected to production, unsafe mode: markers on the left that nothing else in the
    // bar replaces.
    let prod = app
        .active
        .as_ref()
        .is_some_and(|a| app.connections[a.index].is_production());
    let mut area = area;
    for marker in [(prod, PROD), (app.unsafe_mode, UNSAFE)]
        .into_iter()
        .filter_map(|(on, m)| on.then_some(m))
    {
        let [left, rest] =
            Layout::horizontal([Constraint::Length(marker.len() as u16), Constraint::Min(0)])
                .areas(area);
        frame.render_widget(
            Span::styled(marker, Style::new().white().on_red().bold()),
            left,
        );
        area = rest;
    }
    app.status_width = area.width;
    let msg = match &app.status {
        Status::Error(e) => {
            let (text, _) = status_text(e, area.width);
            frame.render_widget(Paragraph::new(text).red().bold(), area);
            return;
        }
        _ if app.running.is_some() => {
            let secs = app.running.unwrap().elapsed().as_secs_f32();
            format!("running… {secs:.1}s (Ctrl-C to cancel)")
        }
        Status::Info(s) => s.clone(),
        Status::None => match &app.active {
            Some(a) => {
                let c = &app.connections[a.index];
                let ro = if c.read_only { ", read-only" } else { "" };
                // The current database next to the connection name.
                let db = a
                    .database
                    .as_ref()
                    .map(|d| format!("/{d}"))
                    .unwrap_or_default();
                let kind = format!("{:?}", c.kind).to_lowercase();
                format!("{}{db} ({kind}{ro})", c.name)
            }
            None => "not connected".into(),
        },
    };
    // The LSP completion source is running for this connection.
    let msg = if app.lsp.is_some() {
        format!("{msg} · sqls")
    } else {
        msg
    };
    // A message that does not fit leaves no room for the key hints.
    let (text, cut) = status_text(&msg, area.width.saturating_sub(3));
    let line = if cut {
        Line::from(status_text(&msg, area.width).0)
    } else {
        Line::from(vec![
            Span::raw(format!("{text} · ")),
            Span::styled(status_hints(app), Style::new().fg(Color::DarkGray)),
        ])
    };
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
        .block(
            Block::bordered()
                .title("Error · F1: full text, scrollable · any key closes")
                .red(),
        );
    // shortcut: counts cells, not word-wrapped width, plus one spare line; a very long error
    // may be cut off here, F1 shows all of it.
    let inner = width.saturating_sub(2).max(1) as usize;
    let lines: usize = error
        .lines()
        .map(|l| grid::text_width(l).max(1).div_ceil(inner))
        .sum();
    let height = (lines as u16 + 3).min(area.height);
    let r = popup(frame, area, width, height);
    frame.render_widget(text, r);
}

/// Width of a help column; every `HELP` line is shorter.
const HELP_COL: u16 = 39;

/// In as many columns as a short terminal needs (three at 120x20).
fn draw_help(frame: &mut Frame, area: Rect) {
    const COL: u16 = HELP_COL;
    let per = (area.height.saturating_sub(2) as usize).clamp(1, HELP.len());
    let cols = HELP.len().div_ceil(per);
    let r = popup(frame, area, COL * cols as u16 + 2, per as u16 + 2);
    frame.render_widget(Block::bordered().title("Keys"), r);
    for (i, chunk) in HELP.chunks(per).enumerate() {
        let col =
            Rect::new(r.x + 1 + COL * i as u16, r.y + 1, COL, per as u16).intersection(inner(r));
        frame.render_widget(
            Paragraph::new(chunk.iter().map(|&l| Line::from(l)).collect::<Vec<_>>()),
            col,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{connected_app, next};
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
    fn renders_grid_with_null_and_truncated_cell() {
        use crate::app::{Outcome, Results};
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.results = Some(Results {
            outcome: Outcome::Rows(grid::Grid::new(
                vec!["id".into(), "note".into(), "long".into()],
                vec![
                    vec![Some("1".into()), None, Some("x".repeat(60))],
                    vec![Some("2".into()), Some("".into()), Some("short".into())],
                ],
                true,
            )),
            elapsed: std::time::Duration::from_millis(7),
            source: Err(String::new()),
        });
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let area = app.panel_areas[3].1;
        let buf = term.backend().buffer();
        let line = |y: u16| -> String {
            (area.x + 1..area.right() - 1)
                .map(|x| buf[(x, y)].symbol())
                .collect()
        };
        let (x, y) = (area.x + 1, area.y + 1);
        assert!(line(y).starts_with(" id │ note │ long"), "{}", line(y));
        let first = line(y + 1);
        assert!(
            first.starts_with(&format!(" 1  │ NULL │ {}… │", "x".repeat(39))),
            "{first}"
        );
        assert!(
            line(y + 2).starts_with(" 2  │      │ short "),
            "{}",
            line(y + 2)
        );
        // NULL is dim gray; the empty string next to it is not.
        assert_eq!(buf[(x + 6, y + 1)].fg, Color::DarkGray);
        assert_ne!(buf[(x + 6, y + 2)].fg, Color::DarkGray);
        let bottom: String = (area.x..area.right())
            .map(|x| buf[(x, area.bottom() - 1)].symbol())
            .collect();
        assert!(
            bottom.contains("first 2 rows (truncated) · 7 ms"),
            "{bottom}"
        );
    }

    /// Draws `rows` under `columns` in the Results panel; returns the panel's inner area and
    /// the buffer.
    fn grid_cells(columns: &[&str], rows: &[&[&str]]) -> (Rect, ratatui::buffer::Buffer) {
        use crate::app::{Outcome, Results};
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        let rows = rows
            .iter()
            .map(|r| r.iter().map(|v| Some(v.to_string())).collect())
            .collect();
        app.results = Some(Results {
            outcome: Outcome::Rows(grid::Grid::new(
                columns.iter().map(|c| c.to_string()).collect(),
                rows,
                false,
            )),
            elapsed: std::time::Duration::from_millis(1),
            source: Err(String::new()),
        });
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        (inner(app.panel_areas[3].1), term.backend().buffer().clone())
    }

    #[test]
    fn grid_columns_by_display_width() {
        let (a, buf) = grid_cells(
            &["a", "b", "c", "d"],
            &[
                &["日本語テキスト", "x", "cafe\u{301}", "👍👍"],
                &["abc", "y", "e", "z"],
            ],
        );
        // Widths 14, 1, 4, 4: separators after PAD + width + PAD.
        for y in a.y..a.y + 3 {
            for x in [16, 20, 27, 34] {
                assert_eq!(buf[(a.x + x, y)].symbol(), "│", "x {x}, y {y}");
            }
        }
        let row = a.y + 1;
        assert_eq!(buf[(a.x + 1, row)].symbol(), "日");
        assert_eq!(buf[(a.x + 13, row)].symbol(), "ト");
        assert_eq!(buf[(a.x + 18, row)].symbol(), "x");
        assert_eq!(buf[(a.x + 25, row)].symbol(), "e\u{301}"); // one cell
        assert_eq!(buf[(a.x + 29, row)].symbol(), "👍");
        assert_eq!(buf[(a.x + 31, row)].symbol(), "👍");
    }

    #[test]
    fn grid_cuts_wide_chars_whole() {
        let long = "日".repeat(50);
        // Column 0 is 39 cells: column 1 starts at 42, its text at 43.
        let (a, buf) = grid_cells(&["a", "b"], &[&[&"x".repeat(39), &long]]);
        let row = a.y + 1;
        assert_eq!(buf[(a.x + 41, row)].symbol(), "│");
        // 68 cells wide: 12 glyphs fill 43..=66; the 13th would straddle the edge and is
        // left out whole.
        assert_eq!(a.width, 68);
        assert_eq!(buf[(a.x + 65, row)].symbol(), "日");
        assert_eq!(buf[(a.x + 67, row)].symbol(), " ");
        // Cut by the 40-cell cap: 19 glyphs, `…`, a spare cell, then the separator.
        let (a, buf) = grid_cells(&["a"], &[&[&long]]);
        let row = a.y + 1;
        assert_eq!(buf[(a.x + 37, row)].symbol(), "日");
        assert_eq!(buf[(a.x + 39, row)].symbol(), "…");
        assert_eq!(buf[(a.x + 40, row)].symbol(), " ");
        assert_eq!(buf[(a.x + 42, row)].symbol(), "│");
    }

    #[test]
    fn long_status_message_ends_with_f1_hint_and_opens_in_full() {
        use crate::app::AppMsg;
        use ratatui::crossterm::event::Event;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        let long = format!("start {} end", "word ".repeat(60));
        for status in [Status::Info(long.clone()), Status::Error(long.clone())] {
            app.status = status;
            let lines = screen(&mut app);
            assert!(
                lines[29].trim_end().ends_with("… F1: full message"),
                "{}",
                lines[29]
            );
            assert!(lines[29].starts_with(" start word"), "{}", lines[29]);
            app.handle(AppMsg::Input(Event::Key(KeyCode::F(1).into())));
            let p = app.cell_popup.as_ref().expect("F1 opens the message");
            assert_eq!(p.raw, long);
            let text = screen(&mut app).concat();
            assert!(text.contains(" end"), "the whole text is shown");
            assert!(text.contains("· j/k: scroll"));
            // j scrolls, another key closes.
            app.handle(AppMsg::Input(Event::Key(KeyCode::Char('j').into())));
            assert_eq!(app.cell_popup.as_ref().unwrap().scroll, 1);
            app.handle(AppMsg::Input(Event::Key(KeyCode::Esc.into())));
            assert!(app.cell_popup.is_none());
        }
        // The error moved to the popup; the info message stays in the bar.
        assert!(matches!(app.status, Status::None));
        // A short message is not cut.
        app.status = Status::Info("short".into());
        let lines = screen(&mut app);
        assert!(lines[29].starts_with(" short · "), "{}", lines[29]);
        assert!(!lines[29].contains("F1"));
        // Over a modal popup too: F1 opens it on top, Esc closes only it.
        app.status = Status::Error(long.clone());
        app.export = Some(crate::app::ExportPrompt {
            path: crate::line_edit::LineEdit::new("x.csv"),
            confirm: false,
            error: None,
        });
        screen(&mut app);
        app.handle(AppMsg::Input(Event::Key(KeyCode::F(1).into())));
        assert!(screen(&mut app).concat().contains("Error · j/k: scroll"));
        app.handle(AppMsg::Input(Event::Key(KeyCode::Esc.into())));
        assert!(app.cell_popup.is_none() && app.export.is_some());
    }

    #[test]
    fn completion_placement() {
        let screen = Rect::new(0, 0, 80, 24);
        // Below the cursor row.
        assert_eq!(
            completion_rect(screen, 10, 5, 30, 10),
            Rect::new(10, 6, 30, 10)
        );
        // No room below: above.
        assert_eq!(
            completion_rect(screen, 10, 20, 30, 10),
            Rect::new(10, 10, 30, 10)
        );
        // Moved left to stay on screen.
        assert_eq!(
            completion_rect(screen, 70, 5, 30, 10),
            Rect::new(50, 6, 30, 10)
        );
        // Neither side fits: the larger one, shrunk.
        assert_eq!(
            completion_rect(screen, 0, 15, 20, 30),
            Rect::new(0, 0, 20, 15)
        );
        assert_eq!(
            completion_rect(screen, 0, 5, 20, 30),
            Rect::new(0, 6, 20, 18)
        );
        assert_eq!(
            completion_rect(Rect::new(0, 0, 10, 24), 0, 5, 30, 4),
            Rect::new(0, 6, 10, 4)
        );
    }

    #[test]
    fn renders_completion_under_cursor() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.focus = Panel::Editor;
        app.editor.insert_str("select 1;\nsel");
        app.update_completion(true, false);
        let lines = screen(&mut app);
        // Editor text from (31, 1); cursor on row 2 after "sel": list from (31, 3).
        assert_eq!(lines[3].chars().nth(31), Some('┌'), "{}", lines[3]);
        assert!(lines[4].contains("│k SELECT"), "{}", lines[4]);
        assert!(lines[29].contains("Enter/Tab: accept"), "{}", lines[29]);
    }

    /// Draws `sql` (cursor at its end) and returns the editor's inner area, the buffer and
    /// the textarea's `(top, left)` scroll.
    fn editor_cells(sql: &str) -> (Rect, ratatui::buffer::Buffer, (usize, usize)) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.editor.insert_str(sql);
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let (top, left) = app.editor.scroll_offset();
        let area = inner(app.panel_areas[2].1);
        let buf = term.backend().buffer().clone();
        (area, buf, (top as usize, left as usize))
    }

    #[test]
    fn highlights_sql_tokens() {
        let (a, buf, _) = editor_cells(r#"select 'a', 42 from "T" -- c"#);
        let at = |col: u16| &buf[(a.x + col, a.y)];
        for (col, sym, fg) in [
            (0, "s", Color::Blue),
            (5, "t", Color::Blue),
            (7, "'", Color::Green),
            (9, "'", Color::Green),
            (12, "4", Color::Magenta),
            (15, "f", Color::Blue),
            (20, "\"", Color::Cyan),
            (22, "\"", Color::Cyan),
            (24, "-", Color::DarkGray),
            (27, "c", Color::DarkGray),
        ] {
            let c = at(col);
            assert_eq!((c.symbol(), c.fg), (sym, fg), "col {col}");
            // Only keywords are bold.
            assert_eq!(
                c.modifier.contains(Modifier::BOLD),
                fg == Color::Blue,
                "col {col}"
            );
        }
        // Punctuation and spaces keep the default colour.
        assert_eq!(at(10).fg, Color::Reset);
        assert_eq!(at(6).fg, Color::Reset);
    }

    #[test]
    fn highlights_block_comment_started_above_viewport() {
        let sql = format!("/* start\n{}end */ select", "x\n".repeat(20));
        let (a, buf, (top, _)) = editor_cells(&sql);
        assert!(top > 1, "not scrolled: {top}");
        // Row 0 of the viewport is inside the comment.
        assert_eq!(buf[(a.x, a.y)].symbol(), "x");
        assert_eq!(buf[(a.x, a.y)].fg, Color::DarkGray);
        let y = a.y + (21 - top) as u16;
        assert_eq!(buf[(a.x + 4, y)].symbol(), "*");
        assert_eq!(buf[(a.x + 4, y)].fg, Color::DarkGray);
        assert_eq!(buf[(a.x + 7, y)].symbol(), "s");
        assert_eq!(buf[(a.x + 7, y)].fg, Color::Blue);
    }

    #[test]
    fn highlights_scrolled_line_with_wide_chars() {
        // "日本 " is 3 chars but 5 cells wide.
        let sql = format!("日本 {}select 'v'", "x ".repeat(40));
        let (a, buf, (_, left)) = editor_cells(&sql);
        assert!(left > 5, "not scrolled: {left}");
        let cell = |col: usize| &buf[(a.x + (col - left) as u16, a.y)];
        assert_eq!(cell(85).symbol(), "s");
        assert_eq!(cell(85).fg, Color::Blue);
        assert_eq!(cell(90).symbol(), "t");
        assert_eq!(cell(90).fg, Color::Blue);
        assert_eq!(cell(91).fg, Color::Reset);
        assert_eq!(cell(92).symbol(), "'");
        assert_eq!(cell(92).fg, Color::Green);
        assert_eq!(cell(83).symbol(), "x");
        assert_eq!(cell(83).fg, Color::Reset);
    }

    #[test]
    fn highlight_leaves_selection_alone() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.editor.insert_str("select 1");
        app.editor.select_all();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let a = inner(app.panel_areas[2].1);
        let c = &term.backend().buffer()[(a.x, a.y)];
        assert_eq!((c.fg, c.bg), (Color::Reset, Color::LightBlue));
    }

    #[test]
    fn help_fits_short_terminal_in_columns() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.show_help = true;
        let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..20)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .map(|p| buf[p].symbol().to_string())
            .collect();
        assert!(text.contains("jump to panel"));
        for s in [
            "Ctrl-Q ",
            "cancel running query",
            "a / e / x",
            "Ctrl-T test",
            "F2",
            "F8           unsafe mode",
            "export loaded rows as CSV",
            "Ctrl-/       comment",
            "Ctrl-Shift-K delete line(s)",
            "F6 / F7      panel shorter / taller",
            "S-A-arrows   move border (or drag)",
        ] {
            assert!(text.contains(s), "{s}");
        }
        for l in HELP {
            assert!(l.chars().count() < HELP_COL as usize, "too long: {l}");
        }
    }

    #[test]
    fn status_bar_unsafe_marker() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        for width in [80, 120] {
            for (unsafe_mode, status) in [
                (false, Status::None),
                (true, Status::None),
                (true, Status::Error("boom".into())),
            ] {
                app.unsafe_mode = unsafe_mode;
                app.status = status;
                let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
                term.draw(|f| draw(f, &mut app)).unwrap();
                let buf = term.backend().buffer();
                let bar: String = (0..width).map(|x| buf[(x, 23)].symbol()).collect();
                assert_eq!(bar.contains("UNSAFE"), unsafe_mode, "{bar}");
                if unsafe_mode {
                    assert!(bar.starts_with(UNSAFE), "{bar}");
                    assert_eq!(buf[(1, 23)].bg, Color::Red);
                    assert!(bar.contains("boom") || bar.contains("not connected"));
                    assert_eq!(app.status_width, width - UNSAFE.len() as u16);
                }
            }
        }
    }

    #[tokio::test]
    async fn production_marker_and_red_rows() {
        let (mut app, _rx) = connected_app().await; // connected to "a"
        app.connections[0].group = Some("PROD".into());
        let long = "e".repeat(200);
        for width in [80u16, 120] {
            for (unsafe_mode, status) in [
                (false, Status::None),
                (true, Status::None),
                (true, Status::Error("boom".into())),
                (true, Status::Error(long.clone())),
            ] {
                app.unsafe_mode = unsafe_mode;
                app.status = status;
                let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
                term.draw(|f| draw(f, &mut app)).unwrap();
                let buf = term.backend().buffer();
                let bar: String = (0..width).map(|x| buf[(x, 23)].symbol()).collect();
                let markers = if unsafe_mode {
                    format!("{PROD}{UNSAFE}")
                } else {
                    PROD.to_string()
                };
                assert!(bar.starts_with(&markers), "{bar}");
                assert_eq!(buf[(1, 23)].bg, Color::Red);
                assert_eq!(app.status_width, width - markers.len() as u16);
                // A long error does not fit: it goes to the popup.
                if let Status::Error(e) = &app.status {
                    assert_eq!(error_needs_popup(e, app.status_width), e.len() > 10);
                } else {
                    assert!(bar.contains("a/postgres (postgres, read-only)"), "{bar}");
                }
                // Header "▾ PROD" and the name "a" red, "b" (no group) not.
                let row = |y: u16| (1..12).map(|x| buf[(x, y)].symbol()).collect::<String>();
                assert_eq!(row(1).trim_end(), "  b postgre");
                assert_eq!(row(2).trim_end(), "▾ PROD");
                assert_eq!(row(3).trim_end(), "  ● a postg");
                assert_eq!(buf[(1, 2)].fg, Color::Red);
                assert_eq!(buf[(5, 3)].fg, Color::Red);
                assert_eq!(buf[(3, 3)].fg, Color::Green);
                assert_ne!(buf[(3, 1)].fg, Color::Red);
            }
        }
    }

    #[test]
    fn default_layout_is_the_old_fixed_one() {
        for (w, h) in [(120, 34), (80, 24), (100, 30), (20, 6), (0, 0)] {
            let main = Rect::new(0, 0, w, h - h.min(1));
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(30), Constraint::Min(0)]).areas(main);
            let [c, s] =
                Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(left);
            let [e, r] =
                Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(right);
            assert_eq!(panel_rects(main, [None; 3]), [c, s, e, r], "{w}x{h}");
            // The drawn panels too.
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let mut app = App::new(tx);
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &mut app)).unwrap();
            let drawn: Vec<Rect> = app.panel_areas.iter().map(|&(_, r)| r).collect();
            assert_eq!(drawn, [c, s, e, r], "{w}x{h}");
        }
        // 120x34: left column 36 wide, Connections and Editor 13 of 33 rows.
        let [c, s, e, r] = panel_rects(Rect::new(0, 0, 120, 33), [None; 3]);
        assert_eq!((c.width, c.height, s.height), (36, 13, 20));
        assert_eq!((e.x, e.width, e.height, r.height), (36, 84, 13, 20));
    }

    #[test]
    fn button_hit_testing() {
        let b = ["[ Yes ]", "[ No ]"]; // "[ Yes ] [ No ]"
        assert_eq!(button_at(&b, 0), Some(0));
        assert_eq!(button_at(&b, 6), Some(0));
        assert_eq!(button_at(&b, 7), None); // the gap
        assert_eq!(button_at(&b, 8), Some(1));
        assert_eq!(button_at(&b, 13), Some(1));
        assert_eq!(button_at(&b, 14), None);
    }

    #[test]
    fn error_popup_is_drawn_over_the_completion_list() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.focus = Panel::Editor;
        app.editor.insert_str("\n".repeat(9)); // the list opens mid-screen
        app.update_completion(true, true);
        app.status = Status::Error(format!("{}\nsecond line", "e".repeat(70)));
        let lines = screen(&mut app);
        let r = app.completion.as_ref().unwrap().area.unwrap();
        // The error box is centred; its title row must not be overwritten by the list.
        let title = lines
            .iter()
            .position(|l| l.contains("Error · F1: full text"))
            .unwrap();
        assert!(
            title as u16 >= r.y && (title as u16) < r.bottom(),
            "test needs overlap"
        );
    }

    #[test]
    fn long_form_message_is_cut_and_f1_shows_it() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        let long = format!("connection refused {} the end", "detail ".repeat(20));
        let mut form = crate::form::Form::new();
        form.message = Some((true, long.clone()));
        app.form = Some(form);
        let text = screen(&mut app).concat();
        assert!(text.contains("… F1: full message"), "{text}");
        app.handle(crate::app::AppMsg::Input(
            ratatui::crossterm::event::Event::Key(KeyCode::F(1).into()),
        ));
        assert_eq!(app.cell_popup.as_ref().expect("F1 opens it").raw, long);
        assert_eq!(app.cell_popup.as_ref().unwrap().title, "Error");
        assert!(screen(&mut app).concat().contains("the end"));
        app.handle(crate::app::AppMsg::Input(
            ratatui::crossterm::event::Event::Key(KeyCode::Esc.into()),
        ));
        assert!(app.cell_popup.is_none());
        // The form and its message stay.
        assert!(app.form.as_ref().is_some_and(|f| f.message.is_some()));
        // A short message is shown as it is.
        app.form.as_mut().unwrap().message = Some((false, "connected".into()));
        let text = screen(&mut app).concat();
        assert!(text.contains("connected") && !text.contains("F1: full"));
    }

    #[test]
    fn completion_columns_line_up_with_wide_labels() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx);
        app.focus = Panel::Editor;
        let it = |label: &str| db_xctr::completion::CompletionItem {
            label: label.into(),
            kind: db_xctr::completion::ItemKind::Column,
            detail: Some("tbl".into()),
            insert_text: label.into(),
            group: 0,
        };
        app.completion = Some(crate::app::CompletionPopup {
            start: 0,
            items: vec![it("日本語"), it("abcdef"), it("ab")],
            selected: 0,
            offset: 0,
            area: None,
            rows: 0,
            asked: false,
        });
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let r = app.completion.as_ref().unwrap().area.unwrap();
        let detail_x: Vec<u16> = (r.y + 1..r.bottom() - 1)
            .map(|y| {
                (r.x..r.right())
                    .find(|&x| buf[(x, y)].symbol() == "t" && buf[(x + 1, y)].symbol() == "b")
                    .unwrap()
            })
            .collect();
        assert_eq!(detail_x.len(), 3);
        assert!(detail_x.iter().all(|&x| x == detail_x[0]), "{detail_x:?}");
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
        app.tree.move_by(1); // shop, in the current database postgres
        app.handle(crate::app::AppMsg::Input(
            ratatui::crossterm::event::Event::Key(KeyCode::Enter.into()),
        ));
        app.handle(next(&mut rx).await);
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
        let tree: Vec<String> = lines[13..20].iter().map(cells).collect();
        assert_eq!(
            tree,
            [
                "▾ postgres (current)",
                "  ▾ shop",
                "    ▾ customers",
                "        loading…",
                "    ▸ totals view",
                "▸ test",
                ""
            ]
        );
        app.handle(next(&mut rx).await);
        let lines = screen(&mut app);
        let tree: Vec<String> = lines[14..19].iter().map(cells).collect();
        assert!(
            // " PK" is past the 28 columns read here, one level deeper than before.
            tree[2].starts_with("        id integer not null"),
            "{}",
            tree[2]
        );
        assert!(tree[3].starts_with("        name integer"), "{}", tree[3]);
        assert!(!tree[3].contains("not null"));
        assert!(tree[4].starts_with("    ▸ totals view"));
        assert!(
            lines[29].contains("a/postgres (postgres, read-only)")
                || lines[29].contains("connected to a")
        );
    }
}
