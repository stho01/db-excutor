//! SQL colouring for the editor: after the textarea is drawn, the foreground of the visible
//! cells of each token is patched. The textarea itself stays as it is.

use ratatui::{
    buffer::{Buffer, CellWidth},
    layout::Rect,
    style::{Color, Modifier, Style},
};
use ratatui_textarea::TextArea;

use db_xctr::completion::builtin::is_keyword;
use db_xctr::config::DbKind;
use db_xctr::db::readonly::{TokenKind, tokens};

/// Colours the SQL of `editor`, which was just rendered into `area` (no wrap, no gutter).
/// Cells with a background (the selection) are left alone so they stay readable.
// shortcut: tokenises the whole text every frame; fine for hand-written SQL (tens of KB),
// cache per text change if huge pasted scripts get slow.
pub fn highlight(buf: &mut Buffer, area: Rect, editor: &TextArea, kind: DbKind) {
    let lines = editor.lines();
    let text = lines.join("\n");
    let chars: Vec<char> = text.chars().collect();
    let mut styles: Vec<Option<Style>> = vec![None; chars.len()];
    for t in tokens(&text, kind) {
        let fg = match t.kind {
            TokenKind::Word if chars[t.start].is_ascii_digit() => Style::new().fg(Color::Magenta),
            TokenKind::Word if is_keyword(&chars[t.start..t.end].iter().collect::<String>()) => {
                Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)
            }
            TokenKind::Str => Style::new().fg(Color::Green),
            TokenKind::Quoted => Style::new().fg(Color::Cyan),
            TokenKind::LineComment | TokenKind::BlockComment => Style::new().fg(Color::DarkGray),
            _ => continue,
        };
        styles[t.start..t.end].fill(Some(fg));
    }

    let (top, left) = editor.scroll_offset();
    let (top, left) = (top as usize, left as usize);
    let right = left + area.width as usize;
    let tab = editor.tab_length() as usize;
    let mut offset = 0; // char index of the line's start in `text`
    for (row, line) in lines.iter().enumerate() {
        if row >= top + area.height as usize {
            break;
        }
        if row >= top {
            let y = area.y + (row - top) as u16;
            let mut col = 0; // display column, as the textarea lays it out
            for (i, c) in line.chars().enumerate() {
                let w = match c {
                    '\t' if tab > 0 => tab - col % tab,
                    c if c.is_control() => 0,
                    c => usize::from(c.encode_utf8(&mut [0; 4]).cell_width()),
                };
                if let Some(s) = styles[offset + i] {
                    for x in col.max(left)..(col + w).min(right) {
                        let cell = &mut buf[(area.x + (x - left) as u16, y)];
                        if cell.bg == Color::Reset {
                            cell.set_style(s);
                        }
                    }
                }
                col += w;
                if col >= right {
                    break;
                }
            }
        }
        offset += line.chars().count() + 1;
    }
}
