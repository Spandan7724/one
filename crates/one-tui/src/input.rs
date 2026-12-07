//! A small multi-line editor with history.

use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Input {
    lines: Vec<String>,
    row: usize,
    /// Cursor column in chars.
    col: usize,
    history: Vec<String>,
    /// Position while browsing history (None = editing a new entry).
    hist_pos: Option<usize>,
    draft: String,
}

impl Input {
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            ..Default::default()
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn set_text(&mut self, s: &str) {
        self.lines = s.split('\n').map(String::from).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].chars().count();
    }

    pub fn clear(&mut self) {
        self.set_text("");
        self.hist_pos = None;
    }

    /// Take the text, remembering it in history (unless `remember` is false, e.g. secrets).
    pub fn take(&mut self, remember: bool) -> String {
        let t = self.text();
        if remember && !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        self.clear();
        t
    }

    pub fn set_history(&mut self, h: Vec<String>) {
        self.history = h;
    }

    fn byte_idx(s: &str, col: usize) -> usize {
        s.char_indices().nth(col).map(|(i, _)| i).unwrap_or(s.len())
    }

    fn line_len(&self) -> usize {
        self.lines[self.row].chars().count()
    }

    pub fn insert_char(&mut self, c: char) {
        if c == '\n' {
            return self.newline();
        }
        let i = Self::byte_idx(&self.lines[self.row], self.col);
        self.lines[self.row].insert(i, c);
        self.col += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        for c in s.chars() {
            if c == '\t' {
                self.insert_str_raw("    ");
            } else {
                self.insert_char(c);
            }
        }
    }

    fn insert_str_raw(&mut self, s: &str) {
        for c in s.chars() {
            self.insert_char(c);
        }
    }

    pub fn newline(&mut self) {
        let i = Self::byte_idx(&self.lines[self.row], self.col);
        let rest = self.lines[self.row].split_off(i);
        self.lines.insert(self.row + 1, rest);
        self.row += 1;
        self.col = 0;
    }

    pub fn backspace(&mut self) {
        if self.col > 0 {
            let i = Self::byte_idx(&self.lines[self.row], self.col - 1);
            self.lines[self.row].remove(i);
            self.col -= 1;
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.line_len();
            self.lines[self.row].push_str(&line);
        }
    }

    pub fn delete(&mut self) {
        if self.col < self.line_len() {
            let i = Self::byte_idx(&self.lines[self.row], self.col);
            self.lines[self.row].remove(i);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    pub fn left(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.line_len();
        }
    }

    pub fn right(&mut self) {
        if self.col < self.line_len() {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    pub fn home(&mut self) {
        self.col = 0;
    }

    pub fn end(&mut self) {
        self.col = self.line_len();
    }

    pub fn word_left(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if self.col == 0 {
            return self.left();
        }
        let mut c = self.col;
        while c > 0 && chars[c - 1].is_whitespace() {
            c -= 1;
        }
        while c > 0 && !chars[c - 1].is_whitespace() {
            c -= 1;
        }
        self.col = c;
    }

    pub fn word_right(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if self.col >= chars.len() {
            return self.right();
        }
        let mut c = self.col;
        while c < chars.len() && !chars[c].is_whitespace() {
            c += 1;
        }
        while c < chars.len() && chars[c].is_whitespace() {
            c += 1;
        }
        self.col = c;
    }

    pub fn delete_word_back(&mut self) {
        let end = self.col;
        self.word_left();
        if self.col < end && self.row < self.lines.len() {
            let a = Self::byte_idx(&self.lines[self.row], self.col);
            let b = Self::byte_idx(&self.lines[self.row], end);
            self.lines[self.row].replace_range(a..b, "");
        }
    }

    pub fn kill_to_start(&mut self) {
        let i = Self::byte_idx(&self.lines[self.row], self.col);
        self.lines[self.row].replace_range(..i, "");
        self.col = 0;
    }

    pub fn kill_to_end(&mut self) {
        let i = Self::byte_idx(&self.lines[self.row], self.col);
        self.lines[self.row].truncate(i);
    }

    /// Up: move within the text, or browse history from the first line. Returns true if handled.
    pub fn up(&mut self) -> bool {
        if self.row > 0 {
            self.row -= 1;
            self.col = self.col.min(self.line_len());
            return true;
        }
        self.history_prev()
    }

    pub fn down(&mut self) -> bool {
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = self.col.min(self.line_len());
            return true;
        }
        self.history_next()
    }

    fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let pos = match self.hist_pos {
            None => {
                self.draft = self.text();
                self.history.len() - 1
            }
            Some(0) => return true,
            Some(p) => p - 1,
        };
        self.hist_pos = Some(pos);
        let t = self.history[pos].clone();
        self.set_text(&t);
        true
    }

    fn history_next(&mut self) -> bool {
        let Some(p) = self.hist_pos else { return false };
        if p + 1 < self.history.len() {
            self.hist_pos = Some(p + 1);
            let t = self.history[p + 1].clone();
            self.set_text(&t);
        } else {
            self.hist_pos = None;
            let d = std::mem::take(&mut self.draft);
            self.set_text(&d);
        }
        true
    }

    /// Visual rows (hard-wrapped at `width`) and the cursor's (row, col) within them.
    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(4);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (li, line) in self.lines.iter().enumerate() {
            let mut row = String::new();
            let mut w = 0;
            let mut ci = 0;
            if li == self.row && self.col == 0 {
                cursor = (rows.len(), 0);
            }
            for ch in line.chars() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > width {
                    rows.push(std::mem::take(&mut row));
                    w = 0;
                }
                row.push(ch);
                w += cw;
                ci += 1;
                if li == self.row && ci == self.col {
                    cursor = (rows.len(), w);
                }
            }
            if li == self.row && cursor.1 >= width {
                rows.push(std::mem::take(&mut row));
                cursor = (rows.len(), 0);
            }
            rows.push(row);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing() {
        let mut i = Input::new();
        i.insert_str("hello world");
        i.word_left();
        i.insert_str("big ");
        assert_eq!(i.text(), "hello big world");
        i.end();
        i.newline();
        i.insert_str("x");
        assert_eq!(i.text(), "hello big world\nx");
        i.backspace();
        i.backspace();
        assert_eq!(i.text(), "hello big world");
        i.delete_word_back();
        assert_eq!(i.text(), "hello big ");
    }

    #[test]
    fn history() {
        let mut i = Input::new();
        i.insert_str("one");
        i.take(true);
        i.insert_str("two");
        i.take(true);
        i.insert_str("draft");
        assert!(i.up());
        assert_eq!(i.text(), "two");
        i.up();
        assert_eq!(i.text(), "one");
        i.down();
        i.down();
        assert_eq!(i.text(), "draft");
    }

    #[test]
    fn layout_wraps_and_places_cursor() {
        let mut i = Input::new();
        i.insert_str("abcdef\ngh");
        let (rows, cur) = i.layout(4);
        assert_eq!(rows, vec!["abcd", "ef", "gh"]);
        assert_eq!(cur, (2, 2));
        i.set_text("abcd");
        let (rows, cur) = i.layout(4);
        assert_eq!(rows, vec!["abcd", ""]);
        assert_eq!(cur, (1, 0));
    }
}
