//! One line of text with a cursor: the text fields of the popups (connection form, password
//! prompt, export path, history filter, the typed connection name).

use ratatui::buffer::CellWidth;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineEdit {
    pub text: String,
    /// Char index, `0..=` the char count; a larger value counts as the end.
    pub cursor: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Cells `c` takes; control characters none (they are never inserted).
fn cells(c: char) -> usize {
    if c.is_control() {
        0
    } else {
        usize::from(c.encode_utf8(&mut [0; 4]).cell_width())
    }
}

impl LineEdit {
    /// `text` with the cursor at its end.
    pub fn new(text: impl Into<String>) -> LineEdit {
        LineEdit {
            text: text.into(),
            cursor: usize::MAX,
        }
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn pos(&self) -> usize {
        self.cursor.min(self.len())
    }

    fn byte(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map_or(self.text.len(), |(b, _)| b)
    }

    /// Inserts `s` at the cursor, control characters (line breaks) dropped.
    pub fn insert(&mut self, s: &str) {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        let at = self.pos();
        self.text.insert_str(self.byte(at), &s);
        self.cursor = at + s.chars().count();
    }

    /// Start of the word left of the cursor (spaces and punctuation before it skipped).
    fn word_left(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.pos();
        while i > 0 && !is_word(chars[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word(chars[i - 1]) {
            i -= 1;
        }
        i
    }

    /// End of the word right of the cursor.
    fn word_right(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.pos();
        while i < chars.len() && !is_word(chars[i]) {
            i += 1;
        }
        while i < chars.len() && is_word(chars[i]) {
            i += 1;
        }
        i
    }

    /// Removes chars `from..to`; the cursor goes to `from`. True when something went.
    fn remove(&mut self, from: usize, to: usize) -> bool {
        self.cursor = from;
        if from >= to {
            return false;
        }
        let (a, b) = (self.byte(from), self.byte(to));
        self.text.replace_range(a..b, "");
        true
    }

    /// Typing, deleting and cursor keys; others are ignored. True when the text changed.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        // AltGr arrives as Ctrl+Alt on Windows: those are typed characters (e.g. '@').
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        let (at, len) = (self.pos(), self.len());
        match key.code {
            KeyCode::Left if ctrl => self.cursor = self.word_left(),
            KeyCode::Right if ctrl => self.cursor = self.word_right(),
            KeyCode::Left => self.cursor = at.saturating_sub(1),
            KeyCode::Right => self.cursor = (at + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            // Ctrl-Backspace arrives as Ctrl-W or Ctrl-H in many terminals.
            KeyCode::Backspace if ctrl => return self.remove(self.word_left(), at),
            KeyCode::Char('w' | 'h') if ctrl => return self.remove(self.word_left(), at),
            KeyCode::Backspace => return self.remove(at.saturating_sub(1), at),
            KeyCode::Delete if ctrl => {
                let end = self.word_right();
                return self.remove(at, end);
            }
            KeyCode::Delete => return self.remove(at, (at + 1).min(len)),
            KeyCode::Char(c) if !ctrl => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                return true;
            }
            _ => {}
        }
        false
    }

    /// The line in a field `width` cells wide with the cursor cell reversed, scrolled so the
    /// cursor is in view. `mask`: every char drawn as `*`.
    pub fn spans(&self, width: usize, mask: bool) -> Vec<Span<'static>> {
        let chars: Vec<char> = if mask {
            vec!['*'; self.len()]
        } else {
            self.text.chars().collect()
        };
        let at = self.pos();
        let mut start = 0;
        while start < at && chars[start..at].iter().map(|&c| cells(c)).sum::<usize>() >= width {
            start += 1;
        }
        let s = |r: &[char]| r.iter().collect::<String>();
        let under = chars.get(at).map_or(" ".to_string(), |c| c.to_string());
        vec![
            Span::raw(s(&chars[start..at])),
            Span::styled(under, Style::new().add_modifier(Modifier::REVERSED)),
            Span::raw(s(chars.get(at + 1..).unwrap_or_default())),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(e: &mut LineEdit, code: KeyCode, mods: KeyModifiers) -> bool {
        e.key(KeyEvent::new(code, mods))
    }

    fn keys(e: &mut LineEdit, codes: &[KeyCode]) {
        for &c in codes {
            press(e, c, KeyModifiers::NONE);
        }
    }

    /// The text with `|` at the cursor.
    fn shown(e: &LineEdit) -> String {
        let mut s = e.text.clone();
        s.insert(e.byte(e.pos()), '|');
        s
    }

    #[test]
    fn moves_inserts_and_deletes() {
        let mut e = LineEdit::new("hello world");
        assert_eq!(shown(&e), "hello world|");
        keys(&mut e, &[KeyCode::Home, KeyCode::Right, KeyCode::Right]);
        assert_eq!(shown(&e), "he|llo world");
        assert!(press(&mut e, KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(shown(&e), "heX|llo world");
        assert!(press(&mut e, KeyCode::Delete, KeyModifiers::NONE));
        assert!(press(&mut e, KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(shown(&e), "he|lo world");
        assert!(!press(&mut e, KeyCode::Left, KeyModifiers::NONE));
        keys(&mut e, &[KeyCode::Left, KeyCode::Left, KeyCode::Left]);
        assert!(!press(&mut e, KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(shown(&e), "|helo world");
        keys(&mut e, &[KeyCode::End, KeyCode::Right]);
        assert!(!press(&mut e, KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(shown(&e), "helo world|");
        // Paste at the cursor, line breaks dropped.
        keys(&mut e, &[KeyCode::Home]);
        e.insert("a\r\nb ");
        assert_eq!(shown(&e), "ab |helo world");
        // Ctrl is not typed; AltGr (Ctrl+Alt) is.
        assert!(!press(&mut e, KeyCode::Char('x'), KeyModifiers::CONTROL));
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert!(press(&mut e, KeyCode::Char('@'), altgr));
        assert_eq!(shown(&e), "ab @|helo world");
    }

    #[test]
    fn words() {
        let ctrl = KeyModifiers::CONTROL;
        let mut e = LineEdit::new("./result-2026 x.csv");
        press(&mut e, KeyCode::Left, ctrl);
        assert_eq!(shown(&e), "./result-2026 x.|csv");
        press(&mut e, KeyCode::Left, ctrl);
        press(&mut e, KeyCode::Left, ctrl);
        assert_eq!(shown(&e), "./result-|2026 x.csv");
        press(&mut e, KeyCode::Right, ctrl);
        assert_eq!(shown(&e), "./result-2026| x.csv");
        assert!(press(&mut e, KeyCode::Backspace, ctrl));
        assert_eq!(shown(&e), "./result-| x.csv");
        assert!(press(&mut e, KeyCode::Char('w'), ctrl));
        assert_eq!(shown(&e), "./| x.csv");
        assert!(press(&mut e, KeyCode::Delete, ctrl));
        assert_eq!(shown(&e), "./|.csv");
        assert!(press(&mut e, KeyCode::Char('h'), ctrl));
        assert_eq!(shown(&e), "|.csv");
        assert!(!press(&mut e, KeyCode::Char('w'), ctrl));
    }

    #[test]
    fn multibyte_chars() {
        let mut e = LineEdit::new("日本é");
        keys(&mut e, &[KeyCode::Left, KeyCode::Backspace]);
        assert_eq!(shown(&e), "日|é");
        e.insert("語");
        assert_eq!(shown(&e), "日語|é");
    }

    #[test]
    fn spans_show_and_scroll_to_the_cursor() {
        fn text(sp: &[Span]) -> Vec<String> {
            sp.iter().map(|s| s.content.to_string()).collect()
        }
        let mut e = LineEdit::new("abc");
        assert_eq!(text(&e.spans(10, false)), ["abc", " ", ""]);
        e.cursor = 1;
        let sp = e.spans(10, false);
        assert_eq!(text(&sp), ["a", "b", "c"]);
        assert!(sp[1].style.add_modifier.contains(Modifier::REVERSED));
        assert_eq!(text(&e.spans(10, true)), ["*", "*", "*"]);
        // Too long: the start scrolls out so the cursor stays in the last cell.
        let e = LineEdit::new("abcdefgh");
        assert_eq!(text(&e.spans(4, false)), ["fgh", " ", ""]);
        let e = LineEdit::new("日本語");
        assert_eq!(text(&e.spans(4, false)), ["語", " ", ""]);
    }
}
