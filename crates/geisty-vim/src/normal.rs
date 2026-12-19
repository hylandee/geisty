//! Normal mode: counts, pending prefixes (`g`) and dispatch to motions.

use geisty_core::Cursor;
use geisty_core::csv::HeaderRow;

use crate::key::Key;
use crate::motion::{Motion, MotionContext, apply_motion};

/// What a completed key sequence asks the editor to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Move the cursor.
    Move {
        /// The motion.
        motion: Motion,
        /// The typed count, if any.
        count: Option<u32>,
    },
}

/// Normal-mode key parser. Holds partially typed input (a count, a `g`
/// prefix) between key presses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NormalMode {
    count: Option<u32>,
    pending_g: bool,
}

impl NormalMode {
    /// Feeds one key. Returns a command once a sequence completes; unknown
    /// sequences are discarded, as in vim.
    pub fn feed(&mut self, key: Key) -> Option<Command> {
        if let Key::Char(d @ '0'..='9') = key
            && (d != '0' || self.count.is_some())
            && !self.pending_g
        {
            let digit = d.to_digit(10).expect("matched an ASCII digit");
            self.count = Some(
                self.count
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
            return None;
        }

        let motion = if self.pending_g {
            self.pending_g = false;
            match key {
                Key::Char('g') => Some(Motion::FirstRow),
                _ => None,
            }
        } else {
            match key {
                Key::Char('g') => {
                    self.pending_g = true;
                    return None;
                }
                Key::Char('h') | Key::Left => Some(Motion::Left),
                Key::Char('l') | Key::Right => Some(Motion::Right),
                Key::Char('k') | Key::Up => Some(Motion::Up),
                Key::Char('j') | Key::Down => Some(Motion::Down),
                Key::Char('0') => Some(Motion::FirstCol),
                Key::Char('^') => Some(Motion::FirstNonEmpty),
                Key::Char('$') => Some(Motion::LastCol),
                Key::Char('w') => Some(Motion::RunStartForward),
                Key::Char('b') => Some(Motion::RunStartBackward),
                Key::Char('e') => Some(Motion::RunEndForward),
                Key::Char('}') => Some(Motion::DataEdgeDown),
                Key::Char('{') => Some(Motion::DataEdgeUp),
                Key::Char('H') => Some(Motion::ScreenTop),
                Key::Char('M') => Some(Motion::ScreenMiddle),
                Key::Char('L') => Some(Motion::ScreenBottom),
                Key::Char('G') => Some(Motion::LastRow),
                Key::Ctrl('d') => Some(Motion::HalfPageDown),
                Key::Ctrl('u') => Some(Motion::HalfPageUp),
                Key::Ctrl('f') | Key::PageDown => Some(Motion::PageDown),
                Key::Ctrl('b') | Key::PageUp => Some(Motion::PageUp),
                _ => None,
            }
        };
        let count = self.count.take();
        motion.map(|motion| Command::Move { motion, count })
    }

    /// Whether a count or prefix is partially typed (shown in the status line).
    pub fn is_pending(&self) -> bool {
        self.count.is_some() || self.pending_g
    }
}

/// What a key press changed, for the editor to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing visible changed.
    None,
    /// The cursor moved.
    Moved,
    /// The command line opened, closed or changed.
    CommandLine,
    /// An ex command the editor must carry out.
    Run(ExCommand),
    /// A message for the status line, such as an error.
    Message(String),
}

/// Ex commands that act outside the cursor, carried out by the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExCommand {
    /// `:q`: close the window.
    Quit,
    /// `:set header` / `:set noheader`.
    SetHeader(HeaderRow),
}

/// The editor state driven by keys: mode plus cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vim {
    /// Normal-mode parser state.
    pub normal: NormalMode,
    /// The cursor.
    pub cursor: Cursor,
    /// The `:` command line being typed, if open.
    command_line: Option<String>,
}

impl Vim {
    /// Handles one key.
    pub fn handle(&mut self, key: Key, ctx: &MotionContext<'_>) -> Effect {
        if self.command_line.is_some() {
            return self.command_key(key, ctx);
        }
        if key == Key::Char(':') && !self.normal.pending_g {
            self.normal = NormalMode::default();
            self.command_line = Some(String::new());
            return Effect::CommandLine;
        }
        match self.normal.feed(key) {
            Some(Command::Move { motion, count }) => {
                self.move_to(apply_motion(self.cursor, motion, count, ctx))
            }
            None => Effect::None,
        }
    }

    /// The command line's text (without the `:`), if it is open.
    pub fn command_line(&self) -> Option<&str> {
        self.command_line.as_deref()
    }

    fn move_to(&mut self, next: Cursor) -> Effect {
        let moved = next != self.cursor;
        self.cursor = next;
        if moved { Effect::Moved } else { Effect::None }
    }

    fn command_key(&mut self, key: Key, ctx: &MotionContext<'_>) -> Effect {
        let Some(line) = self.command_line.as_mut() else {
            return Effect::None;
        };
        match key {
            Key::Char(c) => line.push(c),
            Key::Backspace => {
                if line.pop().is_none() {
                    self.command_line = None;
                }
            }
            Key::Ctrl('u') => line.clear(),
            Key::Esc | Key::Ctrl('c') => self.command_line = None,
            Key::Enter => {
                let text = self.command_line.take().unwrap_or_default();
                return self.run(text.trim(), ctx);
            }
            _ => return Effect::None,
        }
        Effect::CommandLine
    }

    fn run(&mut self, text: &str, ctx: &MotionContext<'_>) -> Effect {
        if text.is_empty() {
            return Effect::CommandLine;
        }
        if let Ok(line) = text.parse::<u32>() {
            let next = apply_motion(self.cursor, Motion::FirstRow, Some(line.max(1)), ctx);
            return match self.move_to(next) {
                Effect::None => Effect::CommandLine,
                e => e,
            };
        }
        let mut words = text.split_whitespace();
        let command = match (words.next(), words.next(), words.next()) {
            (Some("q" | "q!" | "quit" | "quit!" | "qa" | "qa!"), None, _) => ExCommand::Quit,
            (Some("set" | "se"), Some("header"), None) => ExCommand::SetHeader(HeaderRow::Present),
            (Some("set" | "se"), Some("noheader"), None) => ExCommand::SetHeader(HeaderRow::Absent),
            _ => return Effect::Message(format!("Not an editor command: {text}")),
        };
        Effect::Run(command)
    }
}

#[cfg(test)]
mod tests {
    use geisty_core::Row;

    use super::*;
    use crate::key::parse_keys;
    use crate::testing::Picture;

    /// A 1000 x 26 sheet of full cells.
    fn full() -> Picture {
        Picture::new(&format!("{}\n", "x".repeat(26)).repeat(1000))
    }

    fn run(sheet: &Picture, vim: &mut Vim, keys: &str) -> Vec<Effect> {
        let ctx = MotionContext {
            sheet,
            top_row: Row(0),
            page_rows: 20,
        };
        parse_keys(keys)
            .into_iter()
            .map(|k| vim.handle(k, &ctx))
            .collect()
    }

    /// Starts at `start`, types `keys`, and asserts the cursor ends at `expected`.
    #[track_caller]
    fn assert_keys(start: (u32, u32), keys: &str, expected: (u32, u32)) {
        let mut vim = Vim {
            cursor: Cursor::new(start.0, start.1),
            ..Vim::default()
        };
        run(&full(), &mut vim, keys);
        assert_eq!(
            (vim.cursor.row.0, vim.cursor.col.0),
            expected,
            "keys {keys:?} from {start:?}"
        );
    }

    #[test]
    fn hjkl_move_one_cell() {
        assert_keys((5, 5), "h", (5, 4));
        assert_keys((5, 5), "l", (5, 6));
        assert_keys((5, 5), "k", (4, 5));
        assert_keys((5, 5), "j", (6, 5));
    }

    #[test]
    fn arrows_match_hjkl() {
        assert_keys((5, 5), "<Left><Down><Down><Right><Up>", (6, 5));
    }

    #[test]
    fn counts_repeat_motions() {
        assert_keys((0, 0), "3j", (3, 0));
        assert_keys((0, 0), "12l", (0, 12));
        assert_keys((0, 0), "10j", (10, 0));
    }

    #[test]
    fn motions_stop_at_grid_edges() {
        assert_keys((0, 0), "hk", (0, 0));
        assert_keys((0, 0), "5000j", (999, 0));
        assert_keys((0, 0), "99l", (0, 25));
    }

    #[test]
    fn zero_is_first_column_unless_part_of_a_count() {
        assert_keys((4, 10), "0", (4, 0));
        assert_keys((0, 0), "20j", (20, 0));
    }

    #[test]
    fn dollar_goes_to_last_column() {
        assert_keys((4, 3), "$", (4, 25));
    }

    #[test]
    fn gg_and_g_jump_rows() {
        assert_keys((500, 3), "gg", (0, 3));
        assert_keys((5, 3), "G", (999, 3));
        assert_keys((0, 3), "42G", (41, 3));
        assert_keys((0, 3), "42gg", (41, 3));
        assert_keys((0, 3), "5000G", (999, 3));
    }

    #[test]
    fn unknown_g_sequence_is_discarded() {
        assert_keys((5, 5), "gxj", (6, 5));
    }

    #[test]
    fn escape_discards_pending_count() {
        assert_keys((0, 0), "5<Esc>j", (1, 0));
    }

    #[test]
    fn page_motions_use_screen_height() {
        assert_keys((0, 0), "<C-d>", (10, 0));
        assert_keys((50, 0), "<C-u>", (40, 0));
        assert_keys((0, 0), "<C-f>", (20, 0));
        assert_keys((50, 0), "<C-b>", (30, 0));
        assert_keys((0, 0), "2<C-f><PageDown>", (60, 0));
    }

    #[test]
    fn huge_counts_saturate_instead_of_overflowing() {
        assert_keys((0, 0), "99999999999999j", (999, 0));
    }

    #[test]
    fn data_motions_take_counts() {
        let sheet = Picture::new("x.x.x.x.x");
        let mut vim = Vim::default();
        run(&sheet, &mut vim, "3w");
        assert_eq!(vim.cursor, Cursor::new(0, 6));
        run(&sheet, &mut vim, "2b");
        assert_eq!(vim.cursor, Cursor::new(0, 2));
    }

    #[test]
    fn empty_grid_keeps_cursor_at_origin() {
        let sheet = Picture::new("");
        let mut vim = Vim::default();
        run(&sheet, &mut vim, "jjlG$w}");
        assert_eq!(vim.cursor, Cursor::new(0, 0));
    }

    #[test]
    fn pending_state_is_reported() {
        let mut n = NormalMode::default();
        assert!(!n.is_pending());
        n.feed(Key::Char('3'));
        assert!(n.is_pending());
        n.feed(Key::Char('j'));
        assert!(!n.is_pending());
    }

    #[test]
    fn colon_number_goes_to_that_row() {
        assert_keys((500, 3), ":42<CR>", (41, 3));
        assert_keys((500, 3), ":0<CR>", (0, 3));
        assert_keys((5, 3), ":99999<CR>", (999, 3));
    }

    #[test]
    fn command_line_is_edited_and_cancelled() {
        let sheet = full();
        let mut vim = Vim::default();
        run(&sheet, &mut vim, ":set heax<BS>");
        assert_eq!(vim.command_line(), Some("set hea"));
        run(&sheet, &mut vim, "<Esc>");
        assert_eq!(vim.command_line(), None);
        run(&sheet, &mut vim, ":<BS>");
        assert_eq!(
            vim.command_line(),
            None,
            "backspace on an empty line closes it"
        );
        run(&sheet, &mut vim, ":12<C-c>j");
        assert_eq!(
            vim.cursor,
            Cursor::new(1, 0),
            "cancelled, then j works again"
        );
    }

    #[test]
    fn ex_commands_are_returned_to_the_editor() {
        let sheet = full();
        let mut vim = Vim::default();
        let last = |effects: Vec<Effect>| effects.last().cloned();
        assert_eq!(
            last(run(&sheet, &mut vim, ":q<CR>")),
            Some(Effect::Run(ExCommand::Quit))
        );
        assert_eq!(
            last(run(&sheet, &mut vim, ":set noheader<CR>")),
            Some(Effect::Run(ExCommand::SetHeader(HeaderRow::Absent)))
        );
        assert_eq!(
            last(run(&sheet, &mut vim, ":se header<CR>")),
            Some(Effect::Run(ExCommand::SetHeader(HeaderRow::Present)))
        );
        assert_eq!(
            last(run(&sheet, &mut vim, ":frob<CR>")),
            Some(Effect::Message("Not an editor command: frob".into()))
        );
    }

    #[test]
    fn keys_typed_on_the_command_line_are_not_motions() {
        assert_keys((0, 0), ":jjj<Esc>", (0, 0));
    }
}
