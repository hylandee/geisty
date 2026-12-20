//! Editing one cell's text: the inner level of geisty's nested modes.
//!
//! `i`/`a` on the grid open this editor in insert mode. Esc drops to the
//! cell's own normal mode, where vim motions and operators work on the
//! text; a second Esc commits and returns to the grid. Enter commits and
//! moves down, Tab commits and moves right, and Ctrl-c cancels.

use crate::key::Key;

/// Which of the editor's two modes is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    /// Typing inserts text.
    Insert,
    /// Keys are vim commands on the text.
    Normal,
}

/// Where the grid cursor goes after a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    /// Stays on the cell (Esc).
    Stay,
    /// Next row (Enter, Down).
    Down,
    /// Previous row (Up).
    Up,
    /// Next column (Tab).
    Right,
}

/// What a key did to the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Still editing.
    Editing,
    /// Finished: write the text and move.
    Commit(Then),
    /// Finished: drop the edit.
    Cancel,
}

/// The editor for one cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEditor {
    chars: Vec<char>,
    /// Caret position as a char index: before `chars[caret]`.
    caret: usize,
    mode: EditMode,
    /// An operator (`d`, `c`) or `r` waiting for its motion or character.
    pending: Option<char>,
    count: Option<usize>,
    /// A count typed after the operator (`d2w`).
    op_count: Option<usize>,
}

impl CellEditor {
    /// An editor in insert mode, caret at the start or end of `text`.
    pub fn new(text: &str, at_end: bool) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let caret = if at_end { chars.len() } else { 0 };
        Self {
            chars,
            caret,
            mode: EditMode::Insert,
            pending: None,
            count: None,
            op_count: None,
        }
    }

    /// The text being edited.
    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    /// The text as a string.
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// The caret's position, in chars.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The active mode.
    pub fn mode(&self) -> EditMode {
        self.mode
    }

    /// Inserts `text` at the caret (pasting).
    pub fn insert_str(&mut self, text: &str) {
        for c in text.chars() {
            self.chars.insert(self.caret, c);
            self.caret += 1;
        }
        self.clamp();
    }

    /// Handles one key.
    pub fn key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Enter => return Outcome::Commit(Then::Down),
            Key::Tab => return Outcome::Commit(Then::Right),
            Key::Ctrl('c') => return Outcome::Cancel,
            _ => {}
        }
        match self.mode {
            EditMode::Insert => self.insert_key(key),
            EditMode::Normal => self.normal_key(key),
        }
    }

    fn insert_key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Char(c) => {
                self.chars.insert(self.caret, c);
                self.caret += 1;
            }
            Key::Backspace | Key::Ctrl('h') => {
                if self.caret > 0 {
                    self.caret -= 1;
                    self.chars.remove(self.caret);
                }
            }
            Key::Ctrl('w') => {
                let start = self.word_back(self.caret);
                self.chars.drain(start..self.caret);
                self.caret = start;
            }
            Key::Ctrl('u') => {
                self.chars.drain(..self.caret);
                self.caret = 0;
            }
            Key::Left => self.caret = self.caret.saturating_sub(1),
            Key::Right => self.caret = (self.caret + 1).min(self.chars.len()),
            Key::Up => return Outcome::Commit(Then::Up),
            Key::Down => return Outcome::Commit(Then::Down),
            Key::Esc => {
                self.mode = EditMode::Normal;
                self.caret = self.caret.saturating_sub(1);
                self.clamp();
            }
            _ => {}
        }
        Outcome::Editing
    }

    fn normal_key(&mut self, key: Key) -> Outcome {
        if let Some(op) = self.pending.take() {
            return self.pending_key(op, key);
        }
        if let Key::Char(d @ '0'..='9') = key
            && (d != '0' || self.count.is_some())
        {
            let digit = d.to_digit(10).expect("matched an ASCII digit") as usize;
            self.count = Some(
                self.count
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
            return Outcome::Editing;
        }
        let count = self.count.take().unwrap_or(1).max(1);
        let len = self.chars.len();
        match key {
            Key::Esc => return Outcome::Commit(Then::Stay),
            Key::Up => return Outcome::Commit(Then::Up),
            Key::Down => return Outcome::Commit(Then::Down),
            Key::Char(c @ ('d' | 'c' | 'r')) => {
                self.count = Some(count);
                self.pending = Some(c);
            }
            Key::Char('i') => self.mode = EditMode::Insert,
            Key::Char('a') => {
                self.caret = (self.caret + 1).min(len);
                self.mode = EditMode::Insert;
            }
            Key::Char('I') => {
                self.caret = self.first_non_blank();
                self.mode = EditMode::Insert;
            }
            Key::Char('A') => {
                self.caret = len;
                self.mode = EditMode::Insert;
            }
            Key::Char('x') => {
                let end = (self.caret + count).min(len);
                self.chars.drain(self.caret..end);
            }
            Key::Char('X') => {
                let start = self.caret.saturating_sub(count);
                self.chars.drain(start..self.caret);
                self.caret = start;
            }
            Key::Char('D') => {
                self.chars.truncate(self.caret);
            }
            Key::Char('C') => {
                self.chars.truncate(self.caret);
                self.mode = EditMode::Insert;
            }
            Key::Char('s') => {
                let end = (self.caret + count).min(len);
                self.chars.drain(self.caret..end);
                self.mode = EditMode::Insert;
            }
            Key::Char('S') => {
                self.chars.clear();
                self.caret = 0;
                self.mode = EditMode::Insert;
            }
            key => {
                if let Some(to) = self.motion(key, count) {
                    self.caret = to;
                }
            }
        }
        self.clamp();
        Outcome::Editing
    }

    /// The key after `d`, `c` or `r`.
    fn pending_key(&mut self, op: char, key: Key) -> Outcome {
        if let Key::Char(d @ '0'..='9') = key
            && op != 'r'
            && (d != '0' || self.op_count.is_some())
        {
            let digit = d.to_digit(10).expect("matched an ASCII digit") as usize;
            self.op_count = Some(
                self.op_count
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
            self.pending = Some(op);
            return Outcome::Editing;
        }
        let count = self
            .count
            .take()
            .unwrap_or(1)
            .max(1)
            .saturating_mul(self.op_count.take().unwrap_or(1).max(1));
        if op == 'r' {
            if let Key::Char(c) = key
                && self.caret + count <= self.chars.len()
            {
                self.chars[self.caret..self.caret + count].fill(c);
                self.caret += count - 1;
            }
            return Outcome::Editing;
        }
        let len = self.chars.len();
        let range = match key {
            Key::Char(c) if c == op => Some(0..len),
            // `cw` changes to the end of the word, like `ce`.
            Key::Char('w') if op == 'c' && self.class_at(self.caret) != Class::Blank => {
                Some(self.caret..self.word_end(self.caret, count) + 1)
            }
            Key::Char('e') => Some(self.caret..(self.word_end(self.caret, count) + 1).min(len)),
            Key::Char('$') => Some(self.caret..len),
            key => self.motion(key, count).map(|to| {
                if to < self.caret {
                    to..self.caret
                } else {
                    self.caret..to
                }
            }),
        };
        if let Some(range) = range {
            let start = range.start.min(len);
            let end = range.end.min(len);
            self.chars.drain(start..end);
            self.caret = start;
            if op == 'c' {
                self.mode = EditMode::Insert;
            }
        }
        self.clamp();
        Outcome::Editing
    }

    /// Where a motion key takes the caret.
    fn motion(&self, key: Key, count: usize) -> Option<usize> {
        let len = self.chars.len();
        let mut at = self.caret;
        match key {
            Key::Char('h') | Key::Left | Key::Backspace => at = at.saturating_sub(count),
            Key::Char('l' | ' ') | Key::Right => at = (at + count).min(len),
            Key::Char('0') => at = 0,
            Key::Char('^') => at = self.first_non_blank(),
            Key::Char('$') => at = len,
            Key::Char('w') => (0..count).for_each(|_| at = self.word_forward(at)),
            Key::Char('b') => (0..count).for_each(|_| at = self.word_back(at)),
            Key::Char('e') => at = self.word_end(at, count),
            _ => return None,
        }
        Some(at)
    }

    /// In normal mode the caret sits on a character, not after the last.
    fn clamp(&mut self) {
        let max = match self.mode {
            EditMode::Insert => self.chars.len(),
            EditMode::Normal => self.chars.len().saturating_sub(1),
        };
        self.caret = self.caret.min(max);
    }

    fn class_at(&self, i: usize) -> Class {
        self.chars.get(i).map_or(Class::Blank, |&c| Class::of(c))
    }

    fn first_non_blank(&self) -> usize {
        self.chars
            .iter()
            .position(|c| !c.is_whitespace())
            .unwrap_or(self.chars.len())
    }

    /// Start of the next word.
    fn word_forward(&self, mut i: usize) -> usize {
        let len = self.chars.len();
        let class = self.class_at(i);
        if class != Class::Blank {
            while i < len && self.class_at(i) == class {
                i += 1;
            }
        }
        while i < len && self.class_at(i) == Class::Blank {
            i += 1;
        }
        i
    }

    /// Start of this or the previous word.
    fn word_back(&self, mut i: usize) -> usize {
        while i > 0 && self.class_at(i - 1) == Class::Blank {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let class = self.class_at(i - 1);
        while i > 0 && self.class_at(i - 1) == class {
            i -= 1;
        }
        i
    }

    /// Last character of the `count`th word end after `i`.
    fn word_end(&self, mut i: usize, count: usize) -> usize {
        let len = self.chars.len();
        if len == 0 {
            return 0;
        }
        for _ in 0..count {
            i += 1;
            while i < len && self.class_at(i) == Class::Blank {
                i += 1;
            }
            if i >= len {
                return len - 1;
            }
            let class = self.class_at(i);
            while i + 1 < len && self.class_at(i + 1) == class {
                i += 1;
            }
        }
        i
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punct,
}

impl Class {
    fn of(c: char) -> Self {
        if c.is_whitespace() {
            Self::Blank
        } else if c.is_alphanumeric() || c == '_' {
            Self::Word
        } else {
            Self::Punct
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::parse_keys;

    /// Opens an editor on `text` (caret at the start), types `keys`, and
    /// returns the text with `|` at the caret, plus the last outcome.
    fn type_keys(text: &str, keys: &str) -> (String, Outcome) {
        let mut e = CellEditor::new(text, false);
        let mut last = Outcome::Editing;
        for k in parse_keys(keys) {
            last = e.key(k);
        }
        let mut shown: String = e.chars[..e.caret].iter().collect();
        shown.push('|');
        shown.extend(&e.chars[e.caret..]);
        (shown, last)
    }

    #[track_caller]
    fn check(text: &str, keys: &str, expected: &str) {
        assert_eq!(type_keys(text, keys).0, expected, "{keys:?} on {text:?}");
    }

    #[test]
    fn insert_typing_and_deleting() {
        check("", "hello", "hello|");
        check("world", "hello ", "hello |world");
        check("abc", "<Right><Right><BS>", "a|c");
        check("x", "foo bar<C-w>", "foo |x");
        check("x", "foo bar<C-u>", "|x");
    }

    #[test]
    fn escape_enters_normal_mode_on_the_last_typed_char() {
        let mut e = CellEditor::new("", false);
        for k in parse_keys("abc<Esc>") {
            e.key(k);
        }
        assert_eq!(e.mode(), EditMode::Normal);
        assert_eq!(e.caret(), 2);
        assert_eq!(
            e.key(Key::Esc),
            Outcome::Commit(Then::Stay),
            "second Esc commits"
        );
    }

    #[test]
    fn normal_motions() {
        check("foo bar-baz qux", "<Esc>w", "foo |bar-baz qux");
        check("foo bar-baz qux", "<Esc>3w", "foo bar-|baz qux");
        check("foo bar-baz qux", "<Esc>$b", "foo bar-baz |qux");
        check("foo bar-baz qux", "<Esc>e", "fo|o bar-baz qux");
        check("foo bar", "<Esc>$", "foo ba|r");
        check("  indented", "<Esc>$^", "  |indented");
    }

    #[test]
    fn normal_editing_commands() {
        check("hello", "<Esc>x", "|ello");
        check("hello", "<Esc>3x", "|lo");
        check("hello", "<Esc>$X", "hel|o");
        check("hello world", "<Esc>wD", "hello| ");
        check("hello world", "<Esc>wCthere", "hello there|");
        check("hello", "<Esc>rj", "|jello");
        check("hello", "<Esc>Ayes", "helloyes|");
        check("  hello", "<Esc>$Ix", "  x|hello");
        check("hello", "<Esc>ay", "hy|ello");
    }

    #[test]
    fn operators_with_motions() {
        check("foo bar baz", "<Esc>dw", "|bar baz");
        check("foo bar baz", "<Esc>d2w", "|baz");
        check("foo bar baz", "<Esc>cwqux", "qux| bar baz");
        check("foo bar baz", "<Esc>wde", "foo | baz");
        check("foo bar baz", "<Esc>wd$", "foo| ");
        check("foo bar baz", "<Esc>$db", "foo bar |z");
        check("foo bar baz", "<Esc>wd0", "|bar baz");
        check("foo bar baz", "<Esc>ddnew", "|");
        check("foo bar baz", "<Esc>ccnew", "new|");
        check("foo", "<Esc>Snew", "new|");
    }

    #[test]
    fn enter_tab_and_cancel_finish_from_either_mode() {
        assert_eq!(type_keys("a", "x<CR>").1, Outcome::Commit(Then::Down));
        assert_eq!(type_keys("a", "<Esc><Tab>").1, Outcome::Commit(Then::Right));
        assert_eq!(type_keys("a", "x<C-c>").1, Outcome::Cancel);
        assert_eq!(type_keys("a", "<Up>").1, Outcome::Commit(Then::Up));
    }

    #[test]
    fn editing_handles_any_characters() {
        check("", "日本語<Left><BS>", "日|語");
        check("€5", "<Esc>x", "|5");
    }
}
