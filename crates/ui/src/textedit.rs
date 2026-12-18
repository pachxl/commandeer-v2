//! Single text buffer with caret + selection, used by the search box and form
//! fields. Positions are UTF-8 byte offsets on char boundaries; helpers convert
//! to/from UTF-16 indices for DirectWrite hit-testing.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextBuf {
    text: String,
    caret: usize,
    anchor: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

impl TextBuf {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let end = text.len();
        TextBuf {
            text,
            caret: end,
            anchor: end,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace the whole text, caret at the end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        *self = TextBuf::new(text);
    }

    pub fn clear(&mut self) {
        self.set_text("");
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    #[cfg(test)]
    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// Ordered selection range (start, end); empty when start == end.
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    pub fn selected_text(&self) -> &str {
        let (a, b) = self.selection();
        &self.text[a..b]
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Place the caret (mouse click / drag). `extend` keeps the anchor.
    pub fn set_caret(&mut self, pos: usize, extend: bool) {
        let pos = self.floor_boundary(pos.min(self.text.len()));
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
    }

    /// Select the word around `pos` (double-click).
    pub fn select_word_at(&mut self, pos: usize) {
        let pos = self.floor_boundary(pos.min(self.text.len()));
        let cls = self.text[pos..]
            .chars()
            .next()
            .or_else(|| self.text[..pos].chars().next_back())
            .map(class);
        let Some(cls) = cls else { return };
        let mut start = pos;
        while let Some(c) = self.text[..start].chars().next_back() {
            if class(c) != cls {
                break;
            }
            start -= c.len_utf8();
        }
        let mut end = pos;
        while let Some(c) = self.text[end..].chars().next() {
            if class(c) != cls {
                break;
            }
            end += c.len_utf8();
        }
        self.anchor = start;
        self.caret = end;
    }

    fn floor_boundary(&self, mut pos: usize) -> usize {
        while pos > 0 && !self.text.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    /// Insert (replacing the selection).
    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.selection();
        self.text.replace_range(a..b, s);
        self.caret = a + s.len();
        self.anchor = self.caret;
    }

    fn delete_selection(&mut self) -> bool {
        if !self.has_selection() {
            return false;
        }
        self.insert("");
        true
    }

    fn prev_pos(&self, pos: usize, word: bool) -> usize {
        if !word {
            return self.text[..pos].chars().next_back().map_or(0, |c| pos - c.len_utf8());
        }
        let mut p = pos;
        // Skip whitespace, then one run of the same class.
        while let Some(c) = self.text[..p].chars().next_back() {
            if class(c) != Class::Space {
                break;
            }
            p -= c.len_utf8();
        }
        if let Some(c) = self.text[..p].chars().next_back() {
            let cls = class(c);
            while let Some(c) = self.text[..p].chars().next_back() {
                if class(c) != cls {
                    break;
                }
                p -= c.len_utf8();
            }
        }
        p
    }

    fn next_pos(&self, pos: usize, word: bool) -> usize {
        if !word {
            return self.text[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8());
        }
        // Windows-style: skip the current run, then the whitespace after it.
        let mut p = pos;
        if let Some(c) = self.text[p..].chars().next() {
            let cls = class(c);
            if cls != Class::Space {
                while let Some(c) = self.text[p..].chars().next() {
                    if class(c) != cls {
                        break;
                    }
                    p += c.len_utf8();
                }
            }
        }
        while let Some(c) = self.text[p..].chars().next() {
            if class(c) != Class::Space {
                break;
            }
            p += c.len_utf8();
        }
        p
    }

    pub fn backspace(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let start = self.prev_pos(self.caret, word);
        self.text.replace_range(start..self.caret, "");
        self.caret = start;
        self.anchor = start;
    }

    pub fn delete(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let end = self.next_pos(self.caret, word);
        self.text.replace_range(self.caret..end, "");
    }

    pub fn move_left(&mut self, extend: bool, word: bool) {
        let p = if self.has_selection() && !extend && !word {
            self.selection().0
        } else {
            self.prev_pos(self.caret, word)
        };
        self.set_caret(p, extend);
    }

    pub fn move_right(&mut self, extend: bool, word: bool) {
        let p = if self.has_selection() && !extend && !word {
            self.selection().1
        } else {
            self.next_pos(self.caret, word)
        };
        self.set_caret(p, extend);
    }

    /// Home: start of the text, or of the current line when `line`.
    pub fn home(&mut self, extend: bool, line: bool) {
        let p = if line {
            self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1)
        } else {
            0
        };
        self.set_caret(p, extend);
    }

    /// End: end of the text, or of the current line when `line`.
    pub fn end(&mut self, extend: bool, line: bool) {
        let p = if line {
            self.text[self.caret..]
                .find('\n')
                .map_or(self.text.len(), |i| self.caret + i)
        } else {
            self.text.len()
        };
        self.set_caret(p, extend);
    }

    /// UTF-16 index of byte offset `pos`.
    pub fn utf16_index(&self, pos: usize) -> u32 {
        self.text[..pos.min(self.text.len())].encode_utf16().count() as u32
    }

    /// Byte offset for UTF-16 index `idx` (clamped; never splits a char).
    pub fn byte_from_utf16(&self, idx: u32) -> usize {
        let mut units = 0u32;
        for (b, c) in self.text.char_indices() {
            if units >= idx {
                return b;
            }
            units += c.len_utf16() as u32;
        }
        self.text.len()
    }

    /// Char index of byte offset `pos` (password masking: one bullet per char).
    pub fn char_index(&self, pos: usize) -> usize {
        self.text[..pos.min(self.text.len())].chars().count()
    }

    pub fn byte_from_char(&self, idx: usize) -> usize {
        self.text.char_indices().nth(idx).map_or(self.text.len(), |(b, _)| b)
    }

    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }
}

/// Assembles UTF-16 surrogate pairs from successive `WM_CHAR` messages.
#[derive(Default, Debug)]
pub struct Utf16Assembler {
    high: Option<u16>,
}

impl Utf16Assembler {
    /// Feed one UTF-16 unit; returns a complete char when available.
    pub fn push(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.high = Some(unit);
                None
            }
            0xDC00..=0xDFFF => {
                let high = self.high.take()?;
                char::decode_utf16([high, unit]).next()?.ok()
            }
            _ => {
                self.high = None;
                char::from_u32(unit as u32)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace() {
        let mut t = TextBuf::new("");
        t.insert("hello");
        t.insert(" world");
        assert_eq!(t.text(), "hello world");
        t.backspace(false);
        assert_eq!(t.text(), "hello worl");
        t.backspace(true);
        assert_eq!(t.text(), "hello ");
        t.backspace(true);
        assert_eq!(t.text(), "");
        t.backspace(false);
        assert_eq!(t.text(), "");
    }

    #[test]
    fn selection_replace_and_delete() {
        let mut t = TextBuf::new("abc def");
        t.select_all();
        assert_eq!(t.selected_text(), "abc def");
        t.insert("x");
        assert_eq!(t.text(), "x");
        let mut t = TextBuf::new("abc def");
        t.home(false, false);
        t.move_right(true, true);
        assert_eq!(t.selected_text(), "abc ");
        t.delete(false);
        assert_eq!(t.text(), "def");
    }

    #[test]
    fn word_movement() {
        let mut t = TextBuf::new("foo.bar baz");
        t.move_left(false, true);
        assert_eq!(t.caret(), 8);
        t.move_left(false, true);
        assert_eq!(t.caret(), 4);
        t.move_left(false, true);
        assert_eq!(t.caret(), 3);
        t.home(false, false);
        t.move_right(false, true);
        assert_eq!(t.caret(), 3);
        t.move_right(false, true);
        assert_eq!(t.caret(), 4);
        t.move_right(false, true);
        assert_eq!(t.caret(), 8);
        let mut t = TextBuf::new("foo bar");
        t.home(false, false);
        t.delete(true);
        assert_eq!(t.text(), "bar");
    }

    #[test]
    fn collapse_selection_on_arrow() {
        let mut t = TextBuf::new("hello");
        t.select_all();
        t.move_left(false, false);
        assert_eq!((t.caret(), t.anchor()), (0, 0));
        t.select_all();
        t.move_right(false, false);
        assert_eq!(t.caret(), 5);
    }

    #[test]
    fn unicode_boundaries_and_utf16() {
        let mut t = TextBuf::new("aé😀b");
        assert_eq!(t.utf16_index(t.text().len()), 5);
        assert_eq!(t.byte_from_utf16(2), 3);
        assert_eq!(t.byte_from_utf16(4), 7);
        t.move_left(false, false);
        t.move_left(false, false);
        assert_eq!(t.caret(), 3);
        t.backspace(false);
        assert_eq!(t.text(), "a😀b");
        assert_eq!(t.char_index(5), 2);
        assert_eq!(t.byte_from_char(2), 5);
        t.set_caret(2, false); // inside the emoji → floored to a boundary
        assert_eq!(t.caret(), 1);
    }

    #[test]
    fn lines_and_words() {
        let mut t = TextBuf::new("one\ntwo three");
        t.home(false, true);
        assert_eq!(t.caret(), 4);
        t.end(true, true);
        assert_eq!(t.selected_text(), "two three");
        t.select_word_at(9);
        assert_eq!(t.selected_text(), "three");
    }

    #[test]
    fn surrogate_assembly() {
        let mut a = Utf16Assembler::default();
        let units: Vec<u16> = "😀".encode_utf16().collect();
        assert_eq!(a.push(units[0]), None);
        assert_eq!(a.push(units[1]), Some('😀'));
        assert_eq!(a.push('x' as u16), Some('x'));
        assert_eq!(a.push(0xDC00), None); // lone low surrogate dropped
    }
}
