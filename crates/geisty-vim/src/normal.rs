//! Normal mode: counts, pending prefixes (`g`) and dispatch to motions.

use geisty_core::Cursor;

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
                Key::Char('$') => Some(Motion::LastCol),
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

/// The editor state driven by keys: mode plus cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vim {
    /// Normal-mode parser state.
    pub normal: NormalMode,
    /// The cursor.
    pub cursor: Cursor,
}

impl Vim {
    /// Handles one key. Returns `true` if the cursor moved.
    pub fn handle(&mut self, key: Key, ctx: MotionContext) -> bool {
        match self.normal.feed(key) {
            Some(Command::Move { motion, count }) => {
                let next = apply_motion(self.cursor, motion, count, ctx);
                let moved = next != self.cursor;
                self.cursor = next;
                moved
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use geisty_core::GridSize;

    use super::*;
    use crate::key::parse_keys;

    const CTX: MotionContext = MotionContext {
        size: GridSize {
            rows: 1000,
            cols: 26,
        },
        page_rows: 20,
    };

    /// Starts at `start`, types `keys`, and asserts the cursor ends at `expected`.
    #[track_caller]
    fn assert_keys(start: (u32, u32), keys: &str, expected: (u32, u32)) {
        let mut vim = Vim {
            cursor: Cursor::new(start.0, start.1),
            ..Vim::default()
        };
        for key in parse_keys(keys) {
            vim.handle(key, CTX);
        }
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
    fn empty_grid_keeps_cursor_at_origin() {
        let ctx = MotionContext {
            size: GridSize::default(),
            page_rows: 20,
        };
        let mut vim = Vim::default();
        for key in parse_keys("jjlG$") {
            vim.handle(key, ctx);
        }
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
}
