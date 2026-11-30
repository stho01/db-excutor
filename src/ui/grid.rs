//! Result grid state: column widths, selected cell, scrolling. No drawing here.

use db_xctr::db::Row;
use ratatui::{buffer::CellWidth, style::Style, text::Span};

/// Widest a column gets; longer values are cut with `…`.
pub const MAX_WIDTH: usize = 40;
/// Blank cells on each side of a cell's text.
pub const PAD: usize = 1;

#[derive(Debug)]
pub struct Grid {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    pub truncated: bool,
    /// Display width per column, fitted to header and values, capped at `MAX_WIDTH`.
    pub widths: Vec<usize>,
    /// Selected cell.
    pub row: usize,
    pub col: usize,
    /// First visible data row and column.
    pub row_offset: usize,
    pub col_offset: usize,
    /// Visible data rows and text width at the last draw.
    pub height: usize,
    pub width: usize,
}

/// One line for a grid cell: NULL as "NULL", line breaks and tabs as spaces.
pub fn cell_text(v: &Option<String>) -> String {
    match v {
        None => "NULL".into(),
        Some(s) => s.replace(['\n', '\r', '\t'], " "),
    }
}

/// Calls `f` with each grapheme of `s` as `Buffer::set_stringn` draws it (control
/// characters dropped) and its width in cells, until `f` returns false.
fn each_grapheme(s: &str, mut f: impl FnMut(&str, usize) -> bool) {
    let span = Span::raw(s);
    for g in span.styled_graphemes(Style::new()) {
        if !f(g.symbol, usize::from(g.symbol.cell_width())) {
            break;
        }
    }
}

/// Cells `s` takes on screen: wide (CJK, emoji) graphemes two, zero-width ones none.
pub fn text_width(s: &str) -> usize {
    let mut n = 0;
    each_grapheme(s, |_, w| {
        n += w;
        true
    });
    n
}

/// `s` cut to at most `width` cells, ending in `…` when cut. A wide grapheme that would
/// straddle the edge is left out whole, so a cut result may be a cell short.
pub fn fit(s: &str, width: usize) -> String {
    if text_width(s) <= width {
        return s.to_string();
    }
    let (mut out, mut used) = (String::new(), 0);
    each_grapheme(s, |g, w| {
        let fits = used + w < width; // one cell stays for `…`
        if fits {
            out.push_str(g);
            used += w;
        }
        fits
    });
    if width > 0 {
        out.push('…');
    }
    out
}

/// `s` fitted, then padded with spaces to exactly `width` cells.
pub fn fit_pad(s: &str, width: usize) -> String {
    let s = fit(s, width);
    let pad = width.saturating_sub(text_width(&s));
    s + &" ".repeat(pad)
}

/// Column `c` fitted to header and values, capped at `MAX_WIDTH`.
fn width(columns: &[String], rows: &[Row], c: usize) -> usize {
    rows.iter()
        .map(|r| r.get(c).map_or(0, |v| text_width(&cell_text(v))))
        .chain([text_width(&columns[c]), 1])
        .max()
        .unwrap()
        .min(MAX_WIDTH)
}

impl Grid {
    pub fn new(columns: Vec<String>, rows: Vec<Row>, truncated: bool) -> Grid {
        let widths = (0..columns.len())
            .map(|c| width(&columns, &rows, c))
            .collect();
        Grid {
            columns,
            rows,
            truncated,
            widths,
            row: 0,
            col: 0,
            row_offset: 0,
            col_offset: 0,
            height: 0,
            width: 0,
        }
    }

    pub fn cell(&self) -> Option<&Option<String>> {
        self.rows.get(self.row)?.get(self.col)
    }

    /// Replaces one value and refits its column; selection and scrolling stay.
    pub fn set(&mut self, row: usize, col: usize, value: Option<String>) {
        let Some(v) = self.rows.get_mut(row).and_then(|r| r.get_mut(col)) else {
            return;
        };
        *v = value;
        self.widths[col] = width(&self.columns, &self.rows, col);
    }

    /// Moves the selection, clamped to the grid, and scrolls it into view.
    pub fn move_by(&mut self, rows: isize, cols: isize) {
        let last_row = self.rows.len().saturating_sub(1);
        let last_col = self.columns.len().saturating_sub(1);
        self.select(
            self.row.saturating_add_signed(rows).min(last_row),
            self.col.saturating_add_signed(cols).min(last_col),
        );
    }

    pub fn select(&mut self, row: usize, col: usize) {
        self.row = row.min(self.rows.len().saturating_sub(1));
        self.col = col.min(self.columns.len().saturating_sub(1));
        self.ensure_visible();
    }

    /// Wheel: scrolls without moving the selection.
    pub fn scroll(&mut self, rows: isize, cols: isize) {
        self.row_offset = self
            .row_offset
            .saturating_add_signed(rows)
            .min(self.rows.len().saturating_sub(self.height));
        self.col_offset = self
            .col_offset
            .saturating_add_signed(cols)
            .min(self.columns.len().saturating_sub(1));
    }

    fn ensure_visible(&mut self) {
        if self.row < self.row_offset {
            self.row_offset = self.row;
        } else if self.height > 0 && self.row >= self.row_offset + self.height {
            self.row_offset = self.row + 1 - self.height;
        }
        if self.col < self.col_offset {
            self.col_offset = self.col;
        } else if self.width > 0 {
            while self.col_offset < self.col && self.right_edge(self.col) > self.width {
                self.col_offset += 1;
            }
        }
    }

    /// Text columns from the left edge to the end of column `col` (padding and one separator
    /// per column).
    fn right_edge(&self, col: usize) -> usize {
        self.widths[self.col_offset..=col]
            .iter()
            .map(|w| w + 2 * PAD + 1)
            .sum::<usize>()
            - 1
    }

    /// Visible columns as (index, x offset, text width), the last one possibly cut by the edge.
    /// A column takes `PAD + width + PAD` cells, then one for the separator.
    pub fn visible_cols(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        let mut x = 0;
        for c in self.col_offset..self.columns.len() {
            if x >= self.width {
                break;
            }
            out.push((c, x, self.widths[c]));
            x += self.widths[c] + 2 * PAD + 1;
        }
        out
    }

    /// Visible data rows.
    pub fn visible_rows(&self) -> std::ops::Range<usize> {
        self.row_offset..self.rows.len().min(self.row_offset + self.height)
    }

    /// Keeps the offsets valid after a resize; called on draw.
    pub fn clamp(&mut self, height: usize, width: usize) {
        self.height = height;
        self.width = width;
        self.row_offset = self.row_offset.min(self.rows.len().saturating_sub(height));
        self.col_offset = self.col_offset.min(self.columns.len().saturating_sub(1));
    }

    /// Data cell at (x, y) relative to the grid's top-left; y = 0 is the header.
    pub fn cell_at(&self, x: usize, y: usize) -> Option<(usize, usize)> {
        let row = self.row_offset + y.checked_sub(1)?;
        if !self.visible_rows().contains(&row) {
            return None;
        }
        let (col, ..) = self
            .visible_cols()
            .into_iter()
            .find(|&(_, cx, w)| (cx..=cx + w + 2 * PAD).contains(&x))?;
        Some((row, col))
    }

    /// Selected row as tab-separated values, NULL as empty.
    pub fn row_tsv(&self) -> String {
        self.rows.get(self.row).map_or(String::new(), |r| {
            r.iter()
                .map(|v| v.as_deref().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\t")
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// `cols` columns named c0.., `rows` rows of "r{row}c{col}".
    pub fn sample(rows: usize, cols: usize) -> Grid {
        Grid::new(
            (0..cols).map(|c| format!("c{c}")).collect(),
            (0..rows)
                .map(|r| (0..cols).map(|c| Some(format!("r{r}c{c}"))).collect())
                .collect(),
            false,
        )
    }

    #[test]
    fn widths_fit_content_and_cap() {
        let g = Grid::new(
            vec!["id".into(), "a_long_header".into(), "".into(), "v".into()],
            vec![vec![
                Some("12345".into()),
                Some("x".into()),
                Some("".into()),
                Some("y".repeat(100)),
            ]],
            false,
        );
        assert_eq!(g.widths, [5, 13, 1, MAX_WIDTH]);
        let g = Grid::new(vec!["n".into()], vec![vec![None]], false);
        assert_eq!(g.widths, [4]); // "NULL"
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abcd", 4), "abcd");
        assert_eq!(cell_text(&Some("a\nb\tc".into())), "a b c");
    }

    #[test]
    fn widths_count_display_cells() {
        let g = Grid::new(
            vec!["a".into(), "b".into(), "日本".into()],
            vec![
                vec![Some("日本語テキスト".into()), Some("x".into()), None],
                vec![Some("abc".into()), Some("e\u{301}e\u{301}".into()), None],
            ],
            false,
        );
        assert_eq!(g.widths, [14, 2, 4]);
        assert_eq!(text_width("👍x"), 3);
        assert_eq!(text_width("a\u{200B}b\u{1}"), 2); // zero-width and control: none
        assert_eq!(fit("日本語", 6), "日本語");
        assert_eq!(fit("日本語", 5), "日本…");
        // 本 would straddle the `…` cell: left out whole, one cell short.
        assert_eq!(fit("日本語", 4), "日…");
        assert_eq!(fit_pad("日本語", 4), "日… ");
        assert_eq!(fit_pad("ab", 4), "ab  ");
        assert_eq!(fit("e\u{301}e\u{301}e\u{301}", 2), "e\u{301}…");
        assert_eq!(fit("👍👍", 3), "👍…");
        assert_eq!(fit("abc", 0), "");
    }

    #[test]
    fn selection_clamps_and_scrolls() {
        let mut g = sample(100, 10); // widths 5 ("r0c0" is 4, "r10c0" is 5)
        g.clamp(10, 31); // 31 wide: 4 columns of 5 plus padding and separators
        g.move_by(-1, -1);
        assert_eq!((g.row, g.col), (0, 0));
        g.move_by(15, 0);
        assert_eq!((g.row, g.row_offset), (15, 6));
        g.move_by(1000, 1000);
        assert_eq!((g.row, g.col, g.row_offset), (99, 9, 90));
        assert_eq!(g.col_offset, 6); // columns 6..=9 fit
        assert_eq!(g.visible_rows(), 90..100);
        let cols: Vec<usize> = g.visible_cols().iter().map(|c| c.0).collect();
        assert_eq!(cols, [6, 7, 8, 9]);
        g.select(0, 0);
        assert_eq!((g.row_offset, g.col_offset), (0, 0));
        // The wheel scrolls without moving the selection, within bounds.
        g.scroll(1000, 1000);
        assert_eq!((g.row, g.col, g.row_offset, g.col_offset), (0, 0, 90, 9));
        g.scroll(-3, -2);
        assert_eq!((g.row_offset, g.col_offset), (87, 7));
        // A taller view pulls the offset back.
        g.clamp(50, 31);
        assert_eq!(g.row_offset, 50);
    }

    #[test]
    fn empty_grid_is_safe() {
        let mut g = Grid::new(vec!["a".into()], vec![], false);
        g.clamp(5, 20);
        g.move_by(3, 3);
        g.scroll(3, 3);
        assert_eq!((g.row, g.col, g.row_offset), (0, 0, 0));
        assert_eq!(g.cell(), None);
        assert_eq!(g.cell_at(1, 1), None);
        assert_eq!(g.row_tsv(), "");
    }

    #[test]
    fn hit_testing() {
        let mut g = sample(100, 10);
        g.clamp(10, 31);
        assert_eq!(g.cell_at(0, 0), None); // header
        assert_eq!(g.cell_at(0, 1), Some((0, 0)));
        assert_eq!(g.cell_at(7, 1), Some((0, 0))); // separator belongs to the left cell
        assert_eq!(g.cell_at(8, 2), Some((1, 1)));
        assert_eq!(g.cell_at(30, 10), Some((9, 3)));
        assert_eq!(g.cell_at(0, 11), None); // below the visible rows
        g.scroll(20, 2);
        assert_eq!(g.cell_at(0, 1), Some((20, 2)));
    }

    #[test]
    fn tsv_and_cell() {
        let mut g = Grid::new(
            vec!["a".into(), "b".into()],
            vec![vec![Some("x".into()), None]],
            false,
        );
        assert_eq!(g.row_tsv(), "x\t");
        g.move_by(0, 1);
        assert_eq!(g.cell(), Some(&None));
        g.set(0, 1, Some("a longer value".into()));
        assert_eq!(
            (g.cell(), g.widths[1]),
            (Some(&Some("a longer value".into())), 14)
        );
        g.set(0, 1, None);
        assert_eq!(g.widths[1], 4);
        g.set(5, 5, None); // out of range: nothing
    }

    #[test]
    fn large_result_window() {
        let mut g = sample(1000, 50);
        g.clamp(20, 100);
        g.move_by(500, 25);
        assert_eq!(g.visible_rows().len(), 20);
        assert!(g.visible_cols().len() <= 17);
        assert!(g.visible_cols().iter().any(|c| c.0 == 25));
    }
}
