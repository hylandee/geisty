//! The normal-mode key parser: counts, registers, operators, text objects
//! and prefixes, turned into complete [`Command`]s.

use crate::key::Key;
use crate::motion::Motion;
use crate::register::Registers;

/// An operator waiting for what to act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    /// `d`: delete rows or columns, or clear cells.
    Delete,
    /// `y`: copy.
    Yank,
    /// `c`: clear, then edit.
    Change,
}

/// What an operator acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The cells a motion moves over: whole rows for vertical motions, cells
    /// in the row for horizontal ones.
    Motion(Motion),
    /// Whole rows from the cursor down: `dd`, `yy`, `cc`, `dir`, `dar`.
    Rows,
    /// Whole columns from the cursor right: `dc`, `yc`, `dic`, `dac`.
    Cols,
    /// The block of data around the cursor: `dip`, `yap`.
    Block,
}

/// Which kind of visual selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualKind {
    /// `v` or Ctrl-v: a rectangle of cells.
    Cells,
    /// `V`: whole rows.
    Rows,
}

/// Commands that are neither motions nor operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `x`: clear cells from the cursor right.
    ClearCell,
    /// `D`: clear to the end of the row.
    ClearToEnd,
    /// `C`: clear to the end of the row and edit.
    ChangeToEnd,
    /// `s`: clear the cell and edit.
    Substitute,
    /// `S`: clear the row and edit.
    ChangeRow,
    /// `i`: edit the cell, caret at the start.
    Insert,
    /// `a`: edit the cell, caret at the end.
    Append,
    /// `o`: new row below, and edit.
    OpenBelow,
    /// `O`: new row above, and edit.
    OpenAbove,
    /// `p`: put after the cursor.
    PutAfter,
    /// `P`: put before the cursor.
    PutBefore,
    /// `u`.
    Undo,
    /// Ctrl-r.
    Redo,
    /// `g-`: back one state in time.
    Earlier,
    /// `g+`: forward one state in time.
    Later,
    /// `.`: repeat the last change.
    Repeat,
    /// `v`, `V`, Ctrl-v.
    Visual(VisualKind),
    /// Ctrl-o.
    JumpBack,
    /// Ctrl-i or Tab.
    JumpForward,
    /// Cmd-C: copy to the system clipboard.
    Copy,
    /// Cmd-X: cut to the system clipboard.
    Cut,
    /// Cmd-V: paste from the system clipboard.
    Paste,
}

/// A complete normal-mode command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Move the cursor.
    Move {
        /// The motion.
        motion: Motion,
        /// The typed count, if any.
        count: Option<u32>,
    },
    /// An operator and what it acts on.
    Operate {
        /// The operator.
        op: Operator,
        /// What it acts on.
        target: Target,
        /// Both counts multiplied (`2d3j` is 6), if any was typed.
        count: Option<u32>,
    },
    /// Anything else.
    Act {
        /// The action.
        action: Action,
        /// The typed count, if any.
        count: Option<u32>,
    },
}

/// The motion a key stands for, outside of prefixes.
pub fn motion_for(key: Key) -> Option<Motion> {
    Some(match key {
        Key::Char('h') | Key::Left => Motion::Left,
        Key::Char('l') | Key::Right => Motion::Right,
        Key::Char('k') | Key::Up => Motion::Up,
        Key::Char('j') | Key::Down => Motion::Down,
        Key::Char('0') => Motion::FirstCol,
        Key::Char('^') => Motion::FirstNonEmpty,
        Key::Char('$') => Motion::LastCol,
        Key::Char('w') => Motion::RunStartForward,
        Key::Char('b') => Motion::RunStartBackward,
        Key::Char('e') => Motion::RunEndForward,
        Key::Char('}') => Motion::DataEdgeDown,
        Key::Char('{') => Motion::DataEdgeUp,
        Key::Char('H') => Motion::ScreenTop,
        Key::Char('M') => Motion::ScreenMiddle,
        Key::Char('L') => Motion::ScreenBottom,
        Key::Char('G') => Motion::LastRow,
        Key::Ctrl('d') => Motion::HalfPageDown,
        Key::Ctrl('u') => Motion::HalfPageUp,
        Key::Ctrl('f') | Key::PageDown => Motion::PageDown,
        Key::Ctrl('b') | Key::PageUp => Motion::PageUp,
        _ => return None,
    })
}

fn action_for(key: Key) -> Option<Action> {
    Some(match key {
        Key::Char('x') => Action::ClearCell,
        Key::Char('D') => Action::ClearToEnd,
        Key::Char('C') => Action::ChangeToEnd,
        Key::Char('s') => Action::Substitute,
        Key::Char('S') => Action::ChangeRow,
        Key::Char('i') => Action::Insert,
        Key::Char('a') => Action::Append,
        Key::Char('o') => Action::OpenBelow,
        Key::Char('O') => Action::OpenAbove,
        Key::Char('p') => Action::PutAfter,
        Key::Char('P') => Action::PutBefore,
        Key::Char('u') => Action::Undo,
        Key::Ctrl('r') => Action::Redo,
        Key::Char('.') => Action::Repeat,
        Key::Char('v') | Key::Ctrl('v') => Action::Visual(VisualKind::Cells),
        Key::Char('V') => Action::Visual(VisualKind::Rows),
        Key::Ctrl('o') => Action::JumpBack,
        Key::Tab | Key::Ctrl('i') => Action::JumpForward,
        Key::Cmd('c') => Action::Copy,
        Key::Cmd('x') => Action::Cut,
        Key::Cmd('v') => Action::Paste,
        _ => return None,
    })
}

/// Normal-mode key parser. Holds partially typed input between key presses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NormalMode {
    count: Option<u32>,
    register: Option<char>,
    awaiting_register: bool,
    op: Option<Operator>,
    op_count: Option<u32>,
    pending_g: bool,
    /// `i` or `a` typed after an operator.
    object: bool,
}

impl NormalMode {
    /// Feeds one key. Returns a command once a sequence completes; unknown
    /// sequences are discarded, as in vim.
    pub fn feed(&mut self, key: Key) -> Option<Command> {
        if key == Key::Esc {
            *self = Self::default();
            return None;
        }
        if self.awaiting_register {
            self.awaiting_register = false;
            match key {
                Key::Char(c) if Registers::is_name(c) => self.register = Some(c),
                _ => self.reset(),
            }
            return None;
        }
        if self.object {
            let target = match key {
                Key::Char('r') => Some(Target::Rows),
                Key::Char('c') => Some(Target::Cols),
                Key::Char('p') => Some(Target::Block),
                _ => None,
            };
            return target.and_then(|t| self.operate(t));
        }
        if let Key::Char(d @ '0'..='9') = key
            && !self.pending_g
        {
            let slot = if self.op.is_some() {
                &mut self.op_count
            } else {
                &mut self.count
            };
            if d != '0' || slot.is_some() {
                let digit = d.to_digit(10).expect("matched an ASCII digit");
                *slot = Some(slot.unwrap_or(0).saturating_mul(10).saturating_add(digit));
                return None;
            }
        }
        if self.pending_g {
            self.pending_g = false;
            return match key {
                Key::Char('g') => self.motion(Motion::FirstRow),
                Key::Char('-') if self.op.is_none() => Some(self.act(Action::Earlier)),
                Key::Char('+') if self.op.is_none() => Some(self.act(Action::Later)),
                _ => {
                    self.reset();
                    None
                }
            };
        }
        if key == Key::Char('g') {
            self.pending_g = true;
            return None;
        }
        if let Some(op) = self.op {
            return self.after_operator(op, key);
        }
        let op = match key {
            Key::Char('d') => Some(Operator::Delete),
            Key::Char('y') => Some(Operator::Yank),
            Key::Char('c') => Some(Operator::Change),
            _ => None,
        };
        if op.is_some() {
            self.op = op;
            return None;
        }
        if key == Key::Char('"') {
            self.awaiting_register = true;
            return None;
        }
        if let Some(m) = motion_for(key) {
            return self.motion(m);
        }
        if let Some(a) = action_for(key) {
            return Some(self.act(a));
        }
        self.reset();
        None
    }

    /// The key after an operator: the same key again, `c`, a text object
    /// or a motion.
    fn after_operator(&mut self, op: Operator, key: Key) -> Option<Command> {
        let same = matches!(
            (op, key),
            (Operator::Delete, Key::Char('d'))
                | (Operator::Yank, Key::Char('y'))
                | (Operator::Change, Key::Char('c'))
        );
        if same {
            return self.operate(Target::Rows);
        }
        match key {
            Key::Char('c') => self.operate(Target::Cols),
            Key::Char('i' | 'a') => {
                self.object = true;
                None
            }
            key => {
                if let Some(m) = motion_for(key) {
                    self.motion(m)
                } else {
                    self.reset();
                    None
                }
            }
        }
    }

    /// Whether a count, register, operator or prefix is partially typed.
    pub fn is_pending(&self) -> bool {
        *self != Self::default()
    }

    /// The register named with `"x` for the command just completed (or
    /// being typed), taking it.
    pub fn take_register(&mut self) -> Option<char> {
        self.register.take()
    }

    /// The count typed so far, taking it (used by visual mode, whose
    /// operators act on the selection rather than a motion).
    pub fn take_count(&mut self) -> Option<u32> {
        self.count.take()
    }

    /// Forgets partially typed input, keeping a `"x` register.
    fn reset(&mut self) {
        *self = Self {
            register: self.register,
            ..Self::default()
        };
    }

    fn total_count(&self) -> Option<u32> {
        match (self.count, self.op_count) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1))),
        }
    }

    fn motion(&mut self, motion: Motion) -> Option<Command> {
        if self.op.is_some() {
            return self.operate(Target::Motion(motion));
        }
        let count = self.total_count();
        self.reset();
        Some(Command::Move { motion, count })
    }

    fn operate(&mut self, target: Target) -> Option<Command> {
        let op = self.op?;
        let count = self.total_count();
        self.reset();
        Some(Command::Operate { op, target, count })
    }

    fn act(&mut self, action: Action) -> Command {
        let count = self.total_count();
        self.reset();
        Command::Act { action, count }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::parse_keys;

    fn parse(keys: &str) -> (Vec<Command>, Option<char>) {
        let mut n = NormalMode::default();
        let commands = parse_keys(keys)
            .into_iter()
            .filter_map(|k| n.feed(k))
            .collect();
        (commands, n.take_register())
    }

    fn one(keys: &str) -> Command {
        let (commands, _) = parse(keys);
        assert_eq!(commands.len(), 1, "{keys:?} gave {commands:?}");
        commands[0]
    }

    #[test]
    fn motions_and_counts() {
        assert_eq!(
            one("12j"),
            Command::Move {
                motion: Motion::Down,
                count: Some(12)
            }
        );
        assert_eq!(
            one("0"),
            Command::Move {
                motion: Motion::FirstCol,
                count: None
            }
        );
    }

    #[test]
    fn operators_take_motions_doubles_and_objects() {
        let op = |op, target, count| Command::Operate { op, target, count };
        assert_eq!(one("dd"), op(Operator::Delete, Target::Rows, None));
        assert_eq!(one("2y3y"), op(Operator::Yank, Target::Rows, Some(6)));
        assert_eq!(one("cc"), op(Operator::Change, Target::Rows, None));
        assert_eq!(one("dc"), op(Operator::Delete, Target::Cols, None));
        assert_eq!(one("y2c"), op(Operator::Yank, Target::Cols, Some(2)));
        assert_eq!(one("dir"), op(Operator::Delete, Target::Rows, None));
        assert_eq!(one("yac"), op(Operator::Yank, Target::Cols, None));
        assert_eq!(one("yip"), op(Operator::Yank, Target::Block, None));
        assert_eq!(
            one("dgg"),
            op(Operator::Delete, Target::Motion(Motion::FirstRow), None)
        );
        assert_eq!(
            one("c$"),
            op(Operator::Change, Target::Motion(Motion::LastCol), None)
        );
        assert_eq!(
            one("d0"),
            op(Operator::Delete, Target::Motion(Motion::FirstCol), None)
        );
    }

    #[test]
    fn unknown_sequences_are_discarded() {
        assert_eq!(parse("dzj").0.len(), 1, "dz is dropped, j still moves");
        assert_eq!(parse("diz").0.len(), 0);
        assert_eq!(parse("gxj").0.len(), 1);
    }

    #[test]
    fn registers_prefix_commands() {
        let mut n = NormalMode::default();
        for k in parse_keys("\"ay") {
            assert_eq!(n.feed(k), None);
        }
        assert_eq!(
            n.feed(Key::Char('y')),
            Some(Command::Operate {
                op: Operator::Yank,
                target: Target::Rows,
                count: None
            })
        );
        assert_eq!(n.take_register(), Some('a'));
        assert_eq!(parse("\"!p").1, None, "not a register name");
    }

    #[test]
    fn actions() {
        let act = |action| Command::Act {
            action,
            count: None,
        };
        assert_eq!(one("g-"), act(Action::Earlier));
        assert_eq!(one("<C-r>"), act(Action::Redo));
        assert_eq!(one("V"), act(Action::Visual(VisualKind::Rows)));
        assert_eq!(one("<D-v>"), act(Action::Paste));
        assert_eq!(
            one("3x"),
            Command::Act {
                action: Action::ClearCell,
                count: Some(3)
            }
        );
    }

    #[test]
    fn pending_state_is_reported() {
        let mut n = NormalMode::default();
        assert!(!n.is_pending());
        n.feed(Key::Char('3'));
        assert!(n.is_pending());
        n.feed(Key::Char('d'));
        assert!(n.is_pending());
        n.feed(Key::Char('j'));
        assert!(!n.is_pending());
    }
}
