//! A text being edited, with a cursor: one line (eg. a path), or several lines that are wrapped to
//! the width they are shown at (eg. a prompt).

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextEdit {
    chars: Vec<char>,
    // position in `chars`, 0..=chars.len()
    cursor: usize,
}

/// A row on screen: `chars[start..end]`, without the line break that may follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub start: usize,
    pub end: usize,
    // the last row of its line (rather than one that was wrapped)
    pub ends_line: bool,
}

impl TextEdit {
    /// The text, with the cursor at its end.
    pub fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let cursor = chars.len();
        TextEdit { chars, cursor }
    }
    /// The text, with the cursor `cursor` characters into it (at most at its end).
    pub fn with_cursor(text: &str, cursor: usize) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        TextEdit { chars, cursor }
    }
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn chars(&self) -> &[char] {
        &self.chars
    }
    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor, c);
        self.cursor += 1;
    }
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }
    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }
    /// To the start of the word before the cursor.
    pub fn word_left(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
    }
    /// To the end of the word after the cursor.
    pub fn word_right(&mut self) {
        let len = self.chars.len();
        while self.cursor < len && self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < len && !self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
    }
    /// Deletes the word before the cursor.
    pub fn delete_word(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.chars.drain(self.cursor..end);
    }
    /// To the start of the path component before the cursor (eg. `admin\` of `C:\Users\tests\`).
    pub fn path_component_left(&mut self) {
        while self.cursor > 0 && is_path_break(self.chars[self.cursor - 1]) {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !is_path_break(self.chars[self.cursor - 1]) {
            self.cursor -= 1;
        }
    }
    /// To the end of the path component after the cursor.
    pub fn path_component_right(&mut self) {
        let len = self.chars.len();
        while self.cursor < len && is_path_break(self.chars[self.cursor]) {
            self.cursor += 1;
        }
        while self.cursor < len && !is_path_break(self.chars[self.cursor]) {
            self.cursor += 1;
        }
    }
    /// Deletes the path component before the cursor, up to the separator before it.
    pub fn delete_path_component(&mut self) {
        let end = self.cursor;
        self.path_component_left();
        self.chars.drain(self.cursor..end);
    }
    fn line_start(&self) -> usize {
        self.chars[..self.cursor]
            .iter()
            .rposition(|c| *c == '\n')
            .map_or(0, |i| i + 1)
    }
    fn line_end(&self) -> usize {
        self.chars[self.cursor..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(self.chars.len(), |i| self.cursor + i)
    }
    /// Moves the cursor to the start of the text.
    pub fn to_start(&mut self) {
        self.cursor = 0;
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }
    /// Deletes from the start of the line to the cursor (or the line break before it, on an
    /// empty line).
    pub fn delete_to_line_start(&mut self) {
        let start = self.line_start();
        if start == self.cursor {
            self.backspace();
        } else {
            self.chars.drain(start..self.cursor);
            self.cursor = start;
        }
    }
    /// The rows the text takes when wrapped at `width` columns, breaking after the last space
    /// that fits (or anywhere in a word longer than a row).
    pub fn rows(&self, width: usize) -> Vec<Row> {
        let width = width.max(1);
        let mut rows = vec![];
        let mut line_start = 0;
        loop {
            let line_end = self.chars[line_start..]
                .iter()
                .position(|c| *c == '\n')
                .map_or(self.chars.len(), |i| line_start + i);
            let mut start = line_start;
            while line_end - start > width {
                let fits = &self.chars[start..start + width];
                let end = match fits.iter().rposition(|c| *c == ' ') {
                    Some(space) if space > 0 => start + space + 1,
                    _ => start + width,
                };
                rows.push(Row {
                    start,
                    end,
                    ends_line: false,
                });
                start = end;
            }
            rows.push(Row {
                start,
                end: line_end,
                ends_line: true,
            });
            if line_end == self.chars.len() {
                return rows;
            }
            line_start = line_end + 1;
        }
    }
    /// The row and column of the cursor in `rows`.
    pub fn cursor_position(&self, rows: &[Row]) -> (usize, usize) {
        for (index, row) in rows.iter().enumerate() {
            let on_row = self.cursor >= row.start
                && (self.cursor < row.end || (self.cursor == row.end && row.ends_line));
            if on_row {
                return (index, self.cursor - row.start);
            }
        }
        (rows.len().saturating_sub(1), 0)
    }
    /// Moves the cursor to the row above (`-1`) or below (`1`) at the same column, if there is
    /// one. Returns whether it moved.
    pub fn vertical(&mut self, step: isize, width: usize) -> bool {
        let rows = self.rows(width);
        let (row, column) = self.cursor_position(&rows);
        let target = row as isize + step;
        if target < 0 || target >= rows.len() as isize {
            return false;
        }
        let target = rows[target as usize];
        let len = target.end - target.start;
        // a wrapped row's end is the start of the next row
        let max_column = if target.ends_line {
            len
        } else {
            len.saturating_sub(1)
        };
        self.cursor = target.start + column.min(max_column);
        true
    }
}

fn is_path_break(c: char) -> bool {
    c == '/' || c == '\\' || c.is_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_text(edit: &TextEdit, width: usize) -> Vec<String> {
        edit.rows(width)
            .iter()
            .map(|row| edit.chars()[row.start..row.end].iter().collect())
            .collect()
    }

    #[test]
    fn lines_wrap_at_spaces() {
        let edit = TextEdit::new("fix the flaky test\n\nthen run it");
        assert_eq!(
            rows_text(&edit, 8),
            vec!["fix the ", "flaky ", "test", "", "then ", "run it"]
        );
        assert_eq!(
            rows_text(&TextEdit::new("abcdefghij"), 4),
            vec!["abcd", "efgh", "ij"]
        );
        assert_eq!(rows_text(&TextEdit::new(""), 4), vec![""]);
        assert_eq!(rows_text(&TextEdit::new("a\n"), 4), vec!["a", ""]);
    }

    #[test]
    fn the_cursor_moves_between_rows() {
        let mut edit = TextEdit::new("fix the flaky test\nok");
        let width = 8;
        // at the end of "ok"
        assert_eq!(edit.cursor_position(&edit.rows(width)), (3, 2));
        assert!(edit.vertical(-1, width));
        assert_eq!(edit.cursor_position(&edit.rows(width)), (2, 2));
        assert!(edit.vertical(-1, width));
        assert_eq!(edit.cursor_position(&edit.rows(width)), (1, 2));
        assert!(edit.vertical(-1, width));
        assert!(!edit.vertical(-1, width));
        assert_eq!(edit.cursor(), 2);
        edit.end();
        assert_eq!(edit.cursor(), 18);
        edit.home();
        assert_eq!(edit.cursor(), 0);
    }

    #[test]
    fn editing_at_the_cursor() {
        let mut edit = TextEdit::new("hello world");
        edit.word_left();
        edit.insert('x');
        assert_eq!(edit.text(), "hello xworld");
        edit.delete_word();
        assert_eq!(edit.text(), "hello world");
        edit.end();
        edit.insert('\n');
        edit.insert('a');
        edit.delete_to_line_start();
        assert_eq!(edit.text(), "hello world\n");
        edit.delete_to_line_start();
        assert_eq!(edit.text(), "hello world");
        edit.home();
        edit.delete();
        assert_eq!(edit.text(), "ello world");
    }

    #[test]
    fn deleting_path_components() {
        let mut edit = TextEdit::new(r"C:\Users\tests\src");
        edit.delete_path_component();
        assert_eq!(edit.text(), r"C:\Users\tests\");
        edit.delete_path_component();
        assert_eq!(edit.text(), r"C:\Users\");
        let mut edit = TextEdit::new("/home/me/");
        edit.delete_path_component();
        assert_eq!(edit.text(), "/home/");
        edit.path_component_left();
        assert_eq!(edit.cursor(), 1);
        edit.path_component_right();
        assert_eq!(edit.cursor(), 5);
    }
}
