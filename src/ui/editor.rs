use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Editor {
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    history: Vec<String>,
    hist: Option<usize>,
    draft: String,
}

fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map(|(i, _)| i).unwrap_or(s.len())
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

impl Editor {
    pub fn new() -> Editor {
        Editor {
            lines: vec![String::new()],
            ..Default::default()
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.trim().is_empty())
    }

    pub fn set(&mut self, text: &str) {
        self.lines = text.split('\n').map(str::to_string).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.lines.len() - 1;
        self.col = char_len(&self.lines[self.row]);
    }

    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.row = 0;
        self.col = 0;
        self.hist = None;
    }

    pub fn take(&mut self) -> String {
        let t = self.text();
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        self.clear();
        t
    }

    pub fn insert(&mut self, ch: char) {
        let line = &mut self.lines[self.row];
        let b = byte_at(line, self.col);
        line.insert(b, ch);
        self.col += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        for (i, part) in s.split('\n').enumerate() {
            if i > 0 {
                self.newline();
            }
            for ch in part.chars() {
                self.insert(if ch == '\t' { ' ' } else { ch });
            }
        }
    }

    pub fn newline(&mut self) {
        let line = &mut self.lines[self.row];
        let b = byte_at(line, self.col);
        let tail = line.split_off(b);
        self.lines.insert(self.row + 1, tail);
        self.row += 1;
        self.col = 0;
    }

    fn chip_before(&self) -> usize {
        let line = &self.lines[self.row];
        let head = &line[..byte_at(line, self.col)];
        head.rfind('[')
            .map(|i| &head[i..])
            .filter(|s| crate::attach::chip_len(s) == s.len())
            .map(char_len)
            .unwrap_or(0)
    }

    fn chip_after(&self) -> usize {
        let line = &self.lines[self.row];
        let tail = &line[byte_at(line, self.col)..];
        char_len(&tail[..crate::attach::chip_len(tail)])
    }

    fn remove_back(&mut self, n: usize) {
        let line = &mut self.lines[self.row];
        let (a, b) = (byte_at(line, self.col - n), byte_at(line, self.col));
        line.replace_range(a..b, "");
        self.col -= n;
    }

    pub fn backspace(&mut self) {
        let chip = self.chip_before();
        if chip > 0 {
            self.remove_back(chip);
            return;
        }
        if self.col > 0 {
            let line = &mut self.lines[self.row];
            let b = byte_at(line, self.col - 1);
            line.remove(b);
            self.col -= 1;
        } else if self.row > 0 {
            let cur = self.lines.remove(self.row);
            self.row -= 1;
            self.col = char_len(&self.lines[self.row]);
            self.lines[self.row].push_str(&cur);
        }
    }

    pub fn delete(&mut self) {
        let chip = self.chip_after();
        if chip > 0 {
            self.col += chip;
            self.remove_back(chip);
            return;
        }
        let len = char_len(&self.lines[self.row]);
        if self.col < len {
            let line = &mut self.lines[self.row];
            let b = byte_at(line, self.col);
            line.remove(b);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    pub fn delete_word(&mut self) {
        if self.col == 0 {
            self.backspace();
            return;
        }
        let chip = self.chip_before();
        if chip > 0 {
            self.remove_back(chip);
            return;
        }
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        let mut i = self.col;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let line = &mut self.lines[self.row];
        let (a, b) = (byte_at(line, i), byte_at(line, self.col));
        line.replace_range(a..b, "");
        self.col = i;
    }

    pub fn kill_to_start(&mut self) {
        let line = &mut self.lines[self.row];
        let b = byte_at(line, self.col);
        line.replace_range(..b, "");
        self.col = 0;
    }

    pub fn left(&mut self) {
        if self.col > 0 {
            self.col -= self.chip_before().max(1);
        } else if self.row > 0 {
            self.row -= 1;
            self.col = char_len(&self.lines[self.row]);
        }
    }

    pub fn right(&mut self) {
        if self.col < char_len(&self.lines[self.row]) {
            self.col += self.chip_after().max(1);
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    pub fn word_left(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if self.col == 0 {
            self.left();
            return;
        }
        let mut i = self.col;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        self.col = i;
    }

    pub fn word_right(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if self.col >= chars.len() {
            self.right();
            return;
        }
        let mut i = self.col;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        self.col = i;
    }

    pub fn home(&mut self) {
        self.col = 0;
    }

    pub fn end(&mut self) {
        self.col = char_len(&self.lines[self.row]);
    }

    pub fn up(&mut self) -> bool {
        if self.row == 0 {
            return false;
        }
        self.row -= 1;
        self.col = self.col.min(char_len(&self.lines[self.row]));
        true
    }

    pub fn down(&mut self) -> bool {
        if self.row + 1 >= self.lines.len() {
            return false;
        }
        self.row += 1;
        self.col = self.col.min(char_len(&self.lines[self.row]));
        true
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let idx = match self.hist {
            None => {
                self.draft = self.text();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.hist = Some(idx);
        let t = self.history[idx].clone();
        self.set(&t);
    }

    pub fn history_next(&mut self) {
        let Some(i) = self.hist else { return };
        if i + 1 < self.history.len() {
            self.hist = Some(i + 1);
            let t = self.history[i + 1].clone();
            self.set(&t);
        } else {
            self.hist = None;
            let d = std::mem::take(&mut self.draft);
            self.set(&d);
        }
    }

    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(4);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (r, line) in self.lines.iter().enumerate() {
            let mut cur = String::new();
            let mut w = 0;
            let mut ci = 0;
            if r == self.row && self.col == 0 {
                cursor = (0, rows.len());
            }
            for ch in line.chars() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > width {
                    rows.push(std::mem::take(&mut cur));
                    w = 0;
                }
                cur.push(ch);
                w += cw;
                ci += 1;
                if r == self.row && ci == self.col {
                    if w >= width {
                        cursor = (0, rows.len() + 1);
                    } else {
                        cursor = (w, rows.len());
                    }
                }
            }
            rows.push(cur);
            if r == self.row && cursor.1 >= rows.len() {
                rows.push(String::new());
            }
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_and_wraps() {
        let mut e = Editor::new();
        e.insert_str("héllo world\nsecond");
        assert_eq!(e.text(), "héllo world\nsecond");
        e.delete_word();
        assert_eq!(e.text(), "héllo world\n");
        e.backspace();
        e.left();
        e.insert('!');
        assert_eq!(e.text(), "héllo worl!d");
        let (rows, cur) = e.layout(5);
        assert_eq!(rows, ["héllo", " worl", "!d"]);
        assert_eq!(cur, (1, 2));
        assert_eq!(e.take(), "héllo worl!d");
        e.history_prev();
        assert_eq!(e.text(), "héllo worl!d");
    }

    #[test]
    fn attachment_chips_move_and_delete_as_one() {
        let mut e = Editor::new();
        e.insert_str("look [Image #12] here");
        for _ in 0.." here".len() {
            e.left();
        }
        let after = e.col;
        e.left();
        assert_eq!(after - e.col, "[Image #12]".len());
        e.right();
        assert_eq!(e.col, after);
        e.backspace();
        assert_eq!(e.text(), "look  here");
        e.insert_str("[Video #3]");
        e.delete_word();
        assert_eq!(e.text(), "look  here");
        e.insert_str("[x #3]");
        e.backspace();
        assert_eq!(e.text(), "look [x #3 here");
    }

    #[test]
    fn cursor_at_exact_wrap_moves_to_next_row() {
        let mut e = Editor::new();
        e.insert_str("abcd");
        let (rows, cur) = e.layout(4);
        assert_eq!(rows, ["abcd", ""]);
        assert_eq!(cur, (0, 1));
    }
}
