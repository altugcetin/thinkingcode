use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Editor {
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    pub anchor: Option<(usize, usize)>,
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

    pub fn selection(&self) -> Option<((usize, usize), (usize, usize))> {
        let a = self.anchor?;
        let b = (self.row, self.col);
        match a.cmp(&b) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some((a, b)),
            std::cmp::Ordering::Greater => Some((b, a)),
        }
    }

    pub fn selected(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.selection()?;
        let part = |r: usize, from: usize, to: usize| -> String {
            self.lines[r]
                .chars()
                .skip(from)
                .take(to.saturating_sub(from))
                .collect()
        };
        if r0 == r1 {
            return Some(part(r0, c0, c1));
        }
        let mut out = vec![part(r0, c0, usize::MAX)];
        out.extend(self.lines[r0 + 1..r1].iter().cloned());
        out.push(part(r1, 0, c1));
        Some(out.join("\n"))
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some(((r0, c0), (r1, c1))) = self.selection() else {
            self.anchor = None;
            return false;
        };
        let tail = self.lines[r1][byte_at(&self.lines[r1], c1)..].to_string();
        let head = byte_at(&self.lines[r0], c0);
        self.lines[r0].truncate(head);
        self.lines[r0].push_str(&tail);
        self.lines.drain(r0 + 1..=r1);
        self.row = r0;
        self.col = c0;
        self.anchor = None;
        true
    }

    pub fn select_all(&mut self) {
        self.anchor = Some((0, 0));
        self.row = self.lines.len() - 1;
        self.col = char_len(&self.lines[self.row]);
    }

    pub fn shift(&mut self, extend: bool) {
        if !extend {
            self.anchor = None;
        } else if self.anchor.is_none() {
            self.anchor = Some((self.row, self.col));
        }
    }

    pub fn place(&mut self, at: (usize, usize)) {
        self.row = at.0.min(self.lines.len() - 1);
        self.col = at.1.min(char_len(&self.lines[self.row]));
    }

    pub fn word_at(&self, at: (usize, usize)) -> ((usize, usize), (usize, usize)) {
        let chars: Vec<char> = self.lines[at.0].chars().collect();
        let kind = |c: char| c.is_alphanumeric() || c == '_';
        let mut a = at.1.min(chars.len());
        let mut b = a;
        let probe = chars.get(a).or(a.checked_sub(1).and_then(|i| chars.get(i)));
        let Some(&first) = probe else {
            return (at, at);
        };
        let same = |c: char| kind(c) == kind(first) && c.is_whitespace() == first.is_whitespace();
        while a > 0 && same(chars[a - 1]) {
            a -= 1;
        }
        while b < chars.len() && same(chars[b]) {
            b += 1;
        }
        ((at.0, a), (at.0, b))
    }

    pub fn visual_rows(&self, width: usize) -> Vec<(usize, usize, usize)> {
        let width = width.max(4);
        let mut out = Vec::new();
        for (r, line) in self.lines.iter().enumerate() {
            let (mut start, mut w) = (0, 0);
            for (i, ch) in line.chars().enumerate() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > width {
                    out.push((r, start, i));
                    start = i;
                    w = 0;
                }
                w += cw;
            }
            out.push((r, start, char_len(line)));
        }
        out
    }

    pub fn pos_at(&self, width: usize, x: usize, y: usize) -> (usize, usize) {
        let rows = self.visual_rows(width);
        let (r, start, end) = rows[y.min(rows.len() - 1)];
        let mut w = 0;
        for (i, ch) in self.lines[r]
            .chars()
            .enumerate()
            .skip(start)
            .take(end - start)
        {
            let cw = ch.width().unwrap_or(0);
            if w + cw.div_ceil(2) > x {
                return (r, i);
            }
            w += cw;
        }
        (r, end)
    }

    pub fn set(&mut self, text: &str) {
        self.anchor = None;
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
        self.anchor = None;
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
        self.delete_selection();
        let line = &mut self.lines[self.row];
        let b = byte_at(line, self.col);
        line.insert(b, ch);
        self.col += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        self.delete_selection();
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
        self.delete_selection();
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
        if self.delete_selection() {
            return;
        }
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
        if self.delete_selection() {
            return;
        }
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
        if self.delete_selection() {
            return;
        }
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
        if self.delete_selection() {
            return;
        }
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
    fn selections_copy_replace_and_map_from_the_mouse() {
        let mut e = Editor::new();
        e.insert_str("first line\nsecond line here");
        e.select_all();
        assert_eq!(
            e.selected().as_deref(),
            Some("first line\nsecond line here")
        );
        e.insert('x');
        assert_eq!(e.text(), "x");
        e.set("hello brave new world");
        e.home();
        e.word_right();
        e.shift(true);
        e.word_right();
        e.word_right();
        assert_eq!(e.selected().as_deref(), Some("brave new "));
        e.backspace();
        assert_eq!(e.text(), "hello world");
        e.set("ab\ncd\nef");
        e.anchor = Some((0, 1));
        e.place((2, 1));
        assert_eq!(e.selected().as_deref(), Some("b\ncd\ne"));
        assert!(e.delete_selection());
        assert_eq!((e.text().as_str(), e.row, e.col), ("af", 0, 1));
        e.set("héllo world\nsecond");
        let (rows, _) = e.layout(5);
        let mapped: Vec<String> = e
            .visual_rows(5)
            .iter()
            .map(|(r, a, b)| e.lines[*r].chars().skip(*a).take(b - a).collect())
            .collect();
        assert_eq!(mapped, rows);
        assert_eq!(e.pos_at(5, 0, 1), (0, 5));
        assert_eq!(e.pos_at(5, 2, 1), (0, 7));
        assert_eq!(e.pos_at(5, 99, 3), (1, 5));
        assert_eq!(e.pos_at(5, 99, 9), (1, 6));
        assert_eq!(e.word_at((0, 8)), ((0, 6), (0, 11)));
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
