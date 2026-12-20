//! The editor: grid modes, operators, registers, undo and ex commands,
//! applied to a [`Document`].
//!
//! A cell is vim's character and a row its line. Operators with vertical
//! motions act on whole rows (`dj` deletes two rows); with horizontal motions
//! they act on cells in the row, which are cleared rather than shifted left,
//! since shifting would misalign every column after them.

use std::ops::Range;

use geisty_core::csv::HeaderRow;
use geisty_core::doc::{Block, Document};
use geisty_core::{CellSource, Col, Cursor, GridSize, Row};

use crate::cell_edit::{CellEditor, EditMode, Outcome, Then};
use crate::key::Key;
use crate::motion::{Motion, MotionContext, apply_motion};
use crate::normal::{Action, Command, NormalMode, Operator, Target, VisualKind};
use crate::register::{Clipboard, Kind, Register, Registers, Shape};

/// The most cells one command copies into a register, clears or fills.
/// Deleting whole rows or columns has no limit, since it copies nothing,
/// but past this many cells the deleted cells are not kept in a register.
pub const MAX_CELLS: u64 = 1_000_000;

/// What the editor works on for one key press.
pub struct Env<'a> {
    /// The sheet.
    pub doc: &'a mut Document,
    /// The system clipboard.
    pub clipboard: &'a mut dyn Clipboard,
    /// The first row of the scrolling area on screen, for `H`/`M`/`L`.
    pub top_row: Row,
    /// Whole rows visible, for `H`/`M`/`L` and paging.
    pub page_rows: u32,
}

/// What a key press changed, for the window to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing visible changed.
    None,
    /// The cursor or selection moved.
    Moved,
    /// The sheet or the mode changed.
    Changed,
    /// The command line opened, closed or changed.
    CommandLine,
    /// An ex command the window must carry out.
    Run(ExCommand),
    /// A message for the status line.
    Message(String),
}

/// Ex commands that the window carries out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExCommand {
    /// Close the window, discarding changes.
    Quit,
    /// `:w`, `:w path`, `:w!`, `:wq`, `:x`.
    Write {
        /// Where to write; `None` for the file that was opened.
        path: Option<String>,
        /// `!`: write even if the file changed on disk since it was read.
        force: bool,
        /// Close the window once written.
        quit: bool,
    },
    /// `:set header` / `:set noheader`.
    SetHeader(HeaderRow),
}

/// The visual selection, for drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Selected rows.
    pub rows: Range<u32>,
    /// Selected columns.
    pub cols: Range<u32>,
}

/// A region an operator acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Region {
    Rows(Range<u32>),
    Cols(Range<u32>),
    Cells(Range<u32>, Range<u32>),
}

impl Region {
    fn cells(&self, size: GridSize) -> u64 {
        let len = |r: &Range<u32>| u64::from(r.end.saturating_sub(r.start));
        match self {
            Self::Rows(r) => len(r) * u64::from(size.cols),
            Self::Cols(c) => len(c) * u64::from(size.rows),
            Self::Cells(r, c) => len(r) * len(c),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Rows(r) | Self::Cols(r) => r.is_empty(),
            Self::Cells(r, c) => r.is_empty() || c.is_empty(),
        }
    }

    /// Where the cursor goes after an operator.
    fn start(&self, cursor: Cursor) -> Cursor {
        match self {
            Self::Rows(r) => Cursor::new(r.start, cursor.col.0),
            Self::Cols(c) => Cursor::new(cursor.row.0, c.start),
            Self::Cells(r, c) => Cursor::new(r.start, c.start),
        }
    }
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Normal,
    Visual {
        anchor: Cursor,
        kind: VisualKind,
    },
    Edit(Box<Editing>),
}

#[derive(Clone, Debug)]
struct Editing {
    editor: CellEditor,
    at: Cursor,
    original: String,
    /// Where the cursor was before the change, for cancelling.
    before: Cursor,
}

/// The modal editor state: mode, cursor, registers, history of jumps and the
/// last change for `.`.
#[derive(Clone, Debug, Default)]
pub struct Vim {
    normal: NormalMode,
    /// The cursor.
    pub cursor: Cursor,
    mode: Mode,
    command_line: Option<String>,
    /// All registers.
    pub registers: Registers,
    /// Keys of the command being typed, saved as `last_change` if it changes
    /// the sheet.
    recording: Vec<Key>,
    last_change: Vec<Key>,
    jumps: Vec<Cursor>,
    jump_pos: usize,
}

impl Vim {
    /// Handles one key.
    pub fn handle(&mut self, key: Key, env: &mut Env<'_>) -> Effect {
        if self.command_line.is_some() {
            return self.command_key(key, env);
        }
        match self.mode {
            Mode::Edit(_) => {
                self.recording.push(key);
                self.edit_key(key, env)
            }
            Mode::Visual { .. } => self.visual_key(key, env),
            Mode::Normal => self.normal_key(key, env),
        }
    }

    /// The command line's text (without the `:`), if it is open.
    pub fn command_line(&self) -> Option<&str> {
        self.command_line.as_deref()
    }

    /// The mode's name for the status line; empty in normal mode.
    pub fn mode_label(&self) -> &'static str {
        match &self.mode {
            Mode::Normal => "",
            Mode::Visual {
                kind: VisualKind::Cells,
                ..
            } => "-- VISUAL --",
            Mode::Visual {
                kind: VisualKind::Rows,
                ..
            } => "-- VISUAL ROW --",
            Mode::Edit(e) => match e.editor.mode() {
                EditMode::Insert => "-- INSERT --",
                EditMode::Normal => "-- EDIT --",
            },
        }
    }

    /// The visual selection, if visual mode is on.
    pub fn selection(&self, size: GridSize) -> Option<Selection> {
        let Mode::Visual { anchor, kind } = self.mode else {
            return None;
        };
        let rows = span(anchor.row.0, self.cursor.row.0);
        let cols = match kind {
            VisualKind::Cells => span(anchor.col.0, self.cursor.col.0),
            VisualKind::Rows => 0..size.cols.max(1),
        };
        Some(Selection { rows, cols })
    }

    /// The cell being edited and its editor, if editing.
    pub fn editing(&self) -> Option<(Cursor, &CellEditor)> {
        match &self.mode {
            Mode::Edit(e) => Some((e.at, &e.editor)),
            _ => None,
        }
    }

    /// Whether keys are going to the cell editor.
    pub fn is_editing(&self) -> bool {
        matches!(self.mode, Mode::Edit(_))
    }

    // ----- Normal mode -----

    fn normal_key(&mut self, key: Key, env: &mut Env<'_>) -> Effect {
        if key == Key::Char(':') && !self.normal.is_pending() {
            self.command_line = Some(String::new());
            return Effect::CommandLine;
        }
        if key == Key::Esc {
            self.normal = NormalMode::default();
            return Effect::None;
        }
        if !self.normal.is_pending() {
            self.recording.clear();
        }
        self.recording.push(key);
        let Some(command) = self.normal.feed(key) else {
            return Effect::None;
        };
        let register = self.normal.take_register();
        let effect = self.run_command(command, register, env);
        if is_change(command) && !self.is_editing() {
            self.last_change.clone_from(&self.recording);
        }
        effect
    }

    fn run_command(
        &mut self,
        command: Command,
        register: Option<char>,
        env: &mut Env<'_>,
    ) -> Effect {
        match command {
            Command::Move { motion, count } => {
                let next = apply_motion(self.cursor, motion, count, &ctx(env));
                if motion.is_jump() && next != self.cursor {
                    self.remember_jump();
                }
                self.move_to(next)
            }
            Command::Operate { op, target, count } => match self.region(target, count, env) {
                Some(region) => self.operate(op, &region, register, env),
                None => Effect::None,
            },
            Command::Act { action, count } => self.act(action, count, register, env),
        }
    }

    fn act(
        &mut self,
        action: Action,
        count: Option<u32>,
        register: Option<char>,
        env: &mut Env<'_>,
    ) -> Effect {
        let n = count.unwrap_or(1).max(1);
        let size = env.doc.size();
        let Cursor { row, col } = self.cursor;
        let cells_right = |n: u32| {
            Region::Cells(
                row.0..row.0 + 1,
                col.0..col.0.saturating_add(n).min(size.cols),
            )
        };
        let to_end = Region::Cells(row.0..row.0 + 1, col.0..size.cols);
        let rows_down = Region::Rows(row.0..row.0.saturating_add(n).min(size.rows));
        match action {
            Action::ClearCell => {
                self.operate_clamped(Operator::Delete, &cells_right(n), register, env)
            }
            Action::ClearToEnd => self.operate_clamped(Operator::Delete, &to_end, register, env),
            Action::ChangeToEnd => self.change_or_edit(&to_end, register, env),
            Action::Substitute => self.change_or_edit(&cells_right(n), register, env),
            Action::ChangeRow => self.change_or_edit(&rows_down, register, env),
            Action::Insert => self.start_edit(self.cursor, None, false, env),
            Action::Append => self.start_edit(self.cursor, None, true, env),
            Action::OpenBelow | Action::OpenAbove => {
                env.doc.begin(self.cursor);
                let at = if action == Action::OpenAbove || size.rows == 0 {
                    row.0
                } else {
                    row.0 + 1
                };
                env.doc.insert_rows(Row(at), &vec![Vec::new(); n as usize]);
                self.start_edit(Cursor::new(at, col.0), Some(String::new()), false, env)
            }
            Action::PutAfter => self.put(register, true, n, env),
            Action::PutBefore => self.put(register, false, n, env),
            Action::Paste => self.put(Some('+'), false, n, env),
            Action::Copy => self.operate_clamped(Operator::Yank, &cells_right(1), Some('+'), env),
            Action::Cut => self.operate_clamped(Operator::Delete, &cells_right(1), Some('+'), env),
            Action::Undo => self.history(env.doc.undo(), "Already at oldest change", env),
            Action::Redo => self.history(env.doc.redo(), "Already at newest change", env),
            Action::Earlier => {
                let to = env.doc.travel(-i64::from(n));
                self.history(to, "Already at oldest change", env)
            }
            Action::Later => {
                let to = env.doc.travel(i64::from(n));
                self.history(to, "Already at newest change", env)
            }
            Action::Repeat => self.repeat(count, env),
            Action::Visual(kind) => {
                self.mode = Mode::Visual {
                    anchor: self.cursor,
                    kind,
                };
                Effect::Moved
            }
            Action::JumpBack => self.jump_back(env),
            Action::JumpForward => self.jump_forward(env),
        }
    }

    fn operate_clamped(
        &mut self,
        op: Operator,
        region: &Region,
        register: Option<char>,
        env: &mut Env<'_>,
    ) -> Effect {
        if region.is_empty() {
            return Effect::None;
        }
        self.operate(op, region, register, env)
    }

    /// `c`-style commands: clear the region and edit its first cell. On an
    /// empty sheet there is nothing to clear, so just edit.
    fn change_or_edit(
        &mut self,
        region: &Region,
        register: Option<char>,
        env: &mut Env<'_>,
    ) -> Effect {
        if region.is_empty() {
            return self.start_edit(self.cursor, Some(String::new()), false, env);
        }
        self.operate(Operator::Change, region, register, env)
    }

    fn region(&self, target: Target, count: Option<u32>, env: &Env<'_>) -> Option<Region> {
        let doc: &Document = env.doc;
        let size = doc.size();
        let n = count.unwrap_or(1).max(1);
        let Cursor { row, col } = self.cursor;
        if row.0 >= size.rows || col.0 >= size.cols {
            return None;
        }
        let region = match target {
            Target::Rows => Region::Rows(row.0..row.0.saturating_add(n).min(size.rows)),
            Target::Cols => Region::Cols(col.0..col.0.saturating_add(n).min(size.cols)),
            Target::Block => data_block(doc, self.cursor),
            Target::Motion(motion) => {
                let to = apply_motion(self.cursor, motion, count, &ctx(env));
                if motion.is_vertical() {
                    Region::Rows(span(row.0, to.row.0))
                } else {
                    let (from, to) = (col.0, to.col.0);
                    let inclusive = motion.is_inclusive()
                        || (motion == Motion::Right && to == from)
                        || (motion == Motion::RunStartForward
                            && !(to > from
                                && !doc.is_empty(row, Col(to))
                                && doc.is_empty(row, Col(to - 1))));
                    let cols = if to > from {
                        from..to + u32::from(inclusive)
                    } else if to < from {
                        to..from
                    } else if inclusive {
                        from..from + 1
                    } else {
                        from..from
                    };
                    Region::Cells(row.0..row.0 + 1, cols)
                }
            }
        };
        (!region.is_empty()).then_some(region)
    }

    fn operate(
        &mut self,
        op: Operator,
        region: &Region,
        register: Option<char>,
        env: &mut Env<'_>,
    ) -> Effect {
        let size = env.doc.size();
        let cells = region.cells(size);
        let copied = (cells <= MAX_CELLS).then(|| read_region(env.doc, region));
        let start = region.start(self.cursor);
        let kind = if op == Operator::Yank {
            Kind::Yank
        } else {
            Kind::Delete
        };
        if let Region::Cells(..) = region
            && copied.is_none()
        {
            let verb = if op == Operator::Yank {
                "yank"
            } else {
                "clear"
            };
            return Effect::Message(format!(
                "Too many cells to {verb}: {cells} (the limit is {MAX_CELLS})"
            ));
        }
        if op == Operator::Yank && copied.is_none() {
            return Effect::Message(format!(
                "Too many cells to yank: {cells} (the limit is {MAX_CELLS})"
            ));
        }
        if let Some(reg) = copied {
            self.registers.store(register, kind, reg, env.clipboard);
        }
        match op {
            Operator::Yank => {
                self.cursor = start;
                match region {
                    Region::Rows(r) if r.len() > 2 => {
                        Effect::Message(format!("{} rows yanked", r.len()))
                    }
                    Region::Cols(c) if c.len() > 2 => {
                        Effect::Message(format!("{} columns yanked", c.len()))
                    }
                    _ => Effect::Moved,
                }
            }
            Operator::Delete => {
                match region {
                    Region::Rows(r) => env.doc.delete_rows(r.clone()),
                    Region::Cols(c) => env.doc.delete_cols(c.clone()),
                    Region::Cells(r, c) => env.doc.clear(r.clone(), c.clone()),
                }
                self.cursor = start;
                self.clamp(env.doc);
                if cells > MAX_CELLS {
                    return Effect::Message(format!(
                        "Deleted {cells} cells: too many to keep in a register (the limit is {MAX_CELLS})"
                    ));
                }
                Effect::Changed
            }
            Operator::Change => {
                env.doc.begin(self.cursor);
                let at = match region {
                    Region::Rows(r) => {
                        env.doc.delete_rows(r.clone());
                        env.doc
                            .insert_rows(Row(r.start), &vec![Vec::new(); r.len()]);
                        Cursor::new(r.start, self.cursor.col.0)
                    }
                    Region::Cols(c) => {
                        env.doc.delete_cols(c.clone());
                        env.doc
                            .insert_cols(Col(c.start), &vec![vec![String::new(); c.len()]]);
                        Cursor::new(self.cursor.row.0, c.start)
                    }
                    Region::Cells(r, c) => {
                        env.doc.clear(r.clone(), c.clone());
                        start
                    }
                };
                self.start_edit(at, Some(String::new()), false, env)
            }
        }
    }

    fn put(&mut self, register: Option<char>, after: bool, n: u32, env: &mut Env<'_>) -> Effect {
        let Some(reg) = self.registers.get(register, env.clipboard) else {
            return Effect::Message(format!("Nothing in register {}", register.unwrap_or('"')));
        };
        let total = reg.cells() as u64 * u64::from(n);
        if total > MAX_CELLS {
            return Effect::Message(format!(
                "Too many cells to put: {total} (the limit is {MAX_CELLS})"
            ));
        }
        let size = env.doc.size();
        let Cursor { row, col } = self.cursor;
        match reg.shape {
            Shape::Rows => {
                let at = if after && size.rows > 0 {
                    row.0 + 1
                } else {
                    row.0
                };
                let height = u32::try_from(reg.block.len()).unwrap_or(u32::MAX);
                let mut block = Block::with_capacity(reg.block.len() * n as usize);
                for k in 0..n {
                    let top = at.saturating_add(height.saturating_mul(k));
                    block.extend(reg.block_at(top, 0).iter().cloned());
                }
                env.doc.insert_rows(Row(at), &block);
                self.cursor = Cursor::new(at, col.0);
            }
            Shape::Cols => {
                let at = if after && size.cols > 0 {
                    col.0 + 1
                } else {
                    col.0
                };
                let width = reg.block.iter().map(Vec::len).max().unwrap_or(0);
                let width = u32::try_from(width).unwrap_or(u32::MAX);
                let copies: Vec<_> = (0..n)
                    .map(|k| reg.block_at(0, at.saturating_add(width.saturating_mul(k))))
                    .collect();
                let block: Block = (0..reg.block.len())
                    .map(|i| copies.iter().flat_map(|c| c[i].iter().cloned()).collect())
                    .collect();
                env.doc.insert_cols(Col(at), &block);
                self.cursor = Cursor::new(row.0, at);
            }
            Shape::Cells => env.doc.fill(row.0, col.0, &reg.block_at(row.0, col.0)),
        }
        Effect::Changed
    }

    fn history(&mut self, to: Option<Cursor>, none: &str, env: &mut Env<'_>) -> Effect {
        match to {
            Some(cursor) => {
                self.cursor = cursor;
                self.clamp(env.doc);
                Effect::Changed
            }
            None => Effect::Message(none.to_owned()),
        }
    }

    /// `.`: replays the keys of the last change, with a new count if given.
    fn repeat(&mut self, count: Option<u32>, env: &mut Env<'_>) -> Effect {
        let mut keys = self.last_change.clone();
        if keys.is_empty() {
            return Effect::None;
        }
        if let Some(n) = count {
            let digits = keys
                .iter()
                .take_while(|k| matches!(k, Key::Char('0'..='9')))
                .count();
            keys.splice(..digits, n.to_string().chars().map(Key::Char));
        }
        let mut effect = Effect::None;
        for key in keys {
            match self.handle(key, env) {
                Effect::None => {}
                e => effect = e,
            }
        }
        effect
    }

    fn start_edit(
        &mut self,
        at: Cursor,
        text: Option<String>,
        at_end: bool,
        env: &mut Env<'_>,
    ) -> Effect {
        if env.doc.is_computed(at.row, at.col) {
            // Whatever led here (`o` adding a row, say) still happened.
            env.doc.commit();
            self.cursor = at;
            let name = column_label(env.doc, at.col);
            let formula = env.doc.column_formula(at.col).unwrap_or_default();
            return Effect::Message(format!(
                "{name} is computed by :col {name} = {formula} (:col! {name} removes it)"
            ));
        }
        env.doc.begin(self.cursor);
        let mut original = String::new();
        env.doc.cell_text(at.row, at.col, &mut original);
        let initial = text.unwrap_or_else(|| original.clone());
        let before = self.cursor;
        self.cursor = at;
        self.mode = Mode::Edit(Box::new(Editing {
            editor: CellEditor::new(&initial, at_end),
            at,
            original,
            before,
        }));
        Effect::Changed
    }

    // ----- Cell editing -----

    fn edit_key(&mut self, key: Key, env: &mut Env<'_>) -> Effect {
        let Mode::Edit(editing) = &mut self.mode else {
            return Effect::None;
        };
        if key == Key::Cmd('v') {
            if let Some(text) = env.clipboard.read() {
                editing.editor.insert_str(&text);
            }
            return Effect::Changed;
        }
        match editing.editor.key(key) {
            Outcome::Editing => Effect::Changed,
            Outcome::Commit(then) => {
                let text = editing.editor.text();
                let at = editing.at;
                let changed = text != editing.original;
                self.mode = Mode::Normal;
                if changed {
                    env.doc.set_cell(at.row, at.col, &text);
                }
                env.doc.commit();
                let error = env.doc.formula_error(at.row, at.col);
                self.last_change.clone_from(&self.recording);
                let size = env.doc.size();
                let (r, c) = (at.row.0, at.col.0);
                self.cursor = match then {
                    Then::Stay => at,
                    // Enter and Tab may step one past the last row or
                    // column, so typing can carry on into a new one.
                    Then::Down => Cursor::new((r + 1).min(size.rows), c),
                    Then::Up => Cursor::new(r.saturating_sub(1), c),
                    Then::Right => Cursor::new(r, (c + 1).min(size.cols)),
                };
                error.map_or(Effect::Changed, |e| {
                    Effect::Message(format!("Formula: {e}"))
                })
            }
            Outcome::Cancel => {
                self.cursor = editing.before;
                self.mode = Mode::Normal;
                env.doc.rollback();
                self.recording.clear();
                self.clamp(env.doc);
                Effect::Changed
            }
        }
    }

    // ----- Visual mode -----

    fn visual_key(&mut self, key: Key, env: &mut Env<'_>) -> Effect {
        let Mode::Visual { anchor, kind } = self.mode else {
            return Effect::None;
        };
        let pending = self.normal.is_pending();
        let op = match key {
            Key::Char(':') if !pending => {
                self.exit_visual();
                self.command_line = Some(String::new());
                return Effect::CommandLine;
            }
            Key::Esc | Key::Ctrl('c') => {
                self.exit_visual();
                return Effect::Moved;
            }
            Key::Char('o') => {
                self.mode = Mode::Visual {
                    anchor: self.cursor,
                    kind,
                };
                self.cursor = anchor;
                return Effect::Moved;
            }
            Key::Char('v' | 'V') | Key::Ctrl('v') => {
                let new = if key == Key::Char('V') {
                    VisualKind::Rows
                } else {
                    VisualKind::Cells
                };
                if new == kind {
                    self.exit_visual();
                } else {
                    self.mode = Mode::Visual { anchor, kind: new };
                }
                return Effect::Moved;
            }
            Key::Char('d' | 'x') => Some((Operator::Delete, None)),
            Key::Cmd('x') => Some((Operator::Delete, Some('+'))),
            Key::Char('y') => Some((Operator::Yank, None)),
            Key::Cmd('c') => Some((Operator::Yank, Some('+'))),
            Key::Char('c' | 's') => Some((Operator::Change, None)),
            Key::Char('p' | 'P') | Key::Cmd('v') => {
                let register = if key == Key::Cmd('v') {
                    Some('+')
                } else {
                    self.normal.take_register()
                };
                let region = self.visual_region(env.doc.size());
                self.exit_visual();
                return self.replace(&region, register, env);
            }
            _ => None,
        };
        if let Some((op, forced)) = op {
            let register = forced.or_else(|| self.normal.take_register());
            let region = self.visual_region(env.doc.size());
            self.exit_visual();
            if region.is_empty() {
                return Effect::Moved;
            }
            return self.operate(op, &region, register, env);
        }
        match self.normal.feed(key) {
            Some(Command::Move { motion, count }) => {
                let next = apply_motion(self.cursor, motion, count, &ctx(env));
                self.move_to(next)
            }
            _ => Effect::None,
        }
    }

    fn visual_region(&self, size: GridSize) -> Region {
        let Mode::Visual { anchor, kind } = self.mode else {
            return Region::Cells(0..0, 0..0);
        };
        let clamp = |r: Range<u32>, max: u32| r.start.min(max)..r.end.min(max);
        let rows = clamp(span(anchor.row.0, self.cursor.row.0), size.rows);
        match kind {
            VisualKind::Rows => Region::Rows(rows),
            VisualKind::Cells => Region::Cells(
                rows,
                clamp(span(anchor.col.0, self.cursor.col.0), size.cols),
            ),
        }
    }

    fn exit_visual(&mut self) {
        self.normal = NormalMode::default();
        if let Mode::Visual { .. } = self.mode {
            self.mode = Mode::Normal;
        }
    }

    /// Visual `p`: replaces the selection with a register. A single cell
    /// fills the whole selection.
    fn replace(&mut self, region: &Region, register: Option<char>, env: &mut Env<'_>) -> Effect {
        let Some(reg) = self.registers.get(register, env.clipboard) else {
            return Effect::Message(format!("Nothing in register {}", register.unwrap_or('"')));
        };
        let size = env.doc.size();
        let cells = region.cells(size);
        if cells > MAX_CELLS || reg.cells() as u64 > MAX_CELLS {
            return Effect::Message(format!(
                "Too many cells to replace: {cells} (the limit is {MAX_CELLS})"
            ));
        }
        env.doc.begin(self.cursor);
        let (rows, cols) = match region {
            Region::Rows(r) if reg.shape == Shape::Rows => {
                env.doc.delete_rows(r.clone());
                env.doc.insert_rows(Row(r.start), &reg.block);
                env.doc.commit();
                self.cursor = Cursor::new(r.start, self.cursor.col.0);
                return Effect::Changed;
            }
            Region::Rows(r) => (r.clone(), 0..size.cols),
            Region::Cols(c) => (0..size.rows, c.clone()),
            Region::Cells(r, c) => (r.clone(), c.clone()),
        };
        if let [single] = reg.block.as_slice()
            && let [text] = single.as_slice()
        {
            for r in rows.clone() {
                for c in cols.clone() {
                    env.doc.set_cell(Row(r), Col(c), text);
                }
            }
        } else {
            env.doc.clear(rows.clone(), cols.clone());
            env.doc.fill(rows.start, cols.start, &reg.block);
        }
        env.doc.commit();
        self.cursor = Cursor::new(rows.start, cols.start);
        Effect::Changed
    }

    // ----- Jumps -----

    fn remember_jump(&mut self) {
        self.jumps.truncate(self.jump_pos);
        if self.jumps.last() != Some(&self.cursor) {
            self.jumps.push(self.cursor);
        }
        if self.jumps.len() > 100 {
            self.jumps.remove(0);
        }
        self.jump_pos = self.jumps.len();
    }

    fn jump_back(&mut self, env: &Env<'_>) -> Effect {
        if self.jump_pos >= self.jumps.len() {
            if self.jumps.last() != Some(&self.cursor) {
                self.jumps.push(self.cursor);
            }
            self.jump_pos = self.jumps.len() - 1;
        }
        if self.jump_pos == 0 {
            return Effect::None;
        }
        self.jump_pos -= 1;
        let to = self.jumps[self.jump_pos].clamped(env.doc.size());
        self.move_to(to)
    }

    fn jump_forward(&mut self, env: &Env<'_>) -> Effect {
        if self.jump_pos + 1 >= self.jumps.len() {
            return Effect::None;
        }
        self.jump_pos += 1;
        let to = self.jumps[self.jump_pos].clamped(env.doc.size());
        self.move_to(to)
    }

    // ----- Command line -----

    fn command_key(&mut self, key: Key, env: &mut Env<'_>) -> Effect {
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
            Key::Cmd('v') => {
                if let Some(text) = env.clipboard.read() {
                    line.push_str(text.lines().next().unwrap_or(""));
                }
            }
            Key::Enter => {
                let text = self.command_line.take().unwrap_or_default();
                return self.run_ex(text.trim(), env);
            }
            _ => return Effect::None,
        }
        Effect::CommandLine
    }

    fn run_ex(&mut self, text: &str, env: &mut Env<'_>) -> Effect {
        if text.is_empty() {
            return Effect::CommandLine;
        }
        if let Ok(line) = text.parse::<u32>() {
            let next = apply_motion(self.cursor, Motion::FirstRow, Some(line.max(1)), &ctx(env));
            if next != self.cursor {
                self.remember_jump();
            }
            return match self.move_to(next) {
                Effect::None => Effect::CommandLine,
                e => e,
            };
        }
        let (word, rest) = text
            .split_once(char::is_whitespace)
            .map_or((text, ""), |(w, r)| (w, r.trim()));
        let (name, bang) = word.strip_suffix('!').map_or((word, false), |w| (w, true));
        let path = (!rest.is_empty()).then(|| rest.to_owned());
        let modified = env.doc.is_modified();
        let count = || {
            rest.parse::<i64>()
                .ok()
                .filter(|_| !rest.is_empty())
                .unwrap_or(1)
        };
        match (name, rest) {
            ("q" | "quit" | "qa" | "qall" | "close", "") => {
                if modified && !bang {
                    Effect::Message("E37: No write since last change (add ! to override)".into())
                } else {
                    Effect::Run(ExCommand::Quit)
                }
            }
            ("w" | "write", _) => Effect::Run(ExCommand::Write {
                path,
                force: bang,
                quit: false,
            }),
            ("wq" | "wqa", _) => Effect::Run(ExCommand::Write {
                path,
                force: bang,
                quit: true,
            }),
            ("x" | "xit" | "exit", _) => {
                if modified || path.is_some() {
                    Effect::Run(ExCommand::Write {
                        path,
                        force: bang,
                        quit: true,
                    })
                } else {
                    Effect::Run(ExCommand::Quit)
                }
            }
            ("u" | "undo", "") => self.act(Action::Undo, None, None, env),
            ("red" | "redo", "") => self.act(Action::Redo, None, None, env),
            ("earlier" | "ea", _) => {
                let to = env.doc.travel(-count());
                self.history(to, "Already at oldest change", env)
            }
            ("later" | "lat", _) => {
                let to = env.doc.travel(count());
                self.history(to, "Already at newest change", env)
            }
            ("col" | "column", _) => self.column_command(rest, bang, env),
            ("set" | "se", "header") => Effect::Run(ExCommand::SetHeader(HeaderRow::Present)),
            ("set" | "se", "noheader") => Effect::Run(ExCommand::SetHeader(HeaderRow::Absent)),
            ("set" | "se", "clipboard=" | "clipboard=unnamed" | "clipboard=unnamedplus") => {
                self.registers.use_clipboard = rest != "clipboard=";
                Effect::CommandLine
            }
            _ => Effect::Message(format!("Not an editor command: {text}")),
        }
    }

    /// `:col name = formula`, `:col name` (show it) and `:col! name`
    /// (remove it).
    fn column_command(&mut self, rest: &str, bang: bool, env: &mut Env<'_>) -> Effect {
        let unbrace = |n: &str| {
            let n = n.trim();
            n.strip_prefix('{')
                .and_then(|n| n.strip_suffix('}'))
                .unwrap_or(n)
                .trim()
                .to_owned()
        };
        let (name, source) = match rest.split_once('=') {
            Some((name, source)) => (unbrace(name), Some(source.trim())),
            None => (unbrace(rest), None),
        };
        if name.is_empty() {
            return Effect::Message("Usage: :col name = formula".into());
        }
        let result = match (bang, source) {
            (true, _) => env.doc.remove_column_formula(&name, self.cursor),
            (false, Some(source)) => env.doc.set_column_formula(&name, source, self.cursor),
            (false, None) => {
                return Effect::Message(match env.doc.column_by_name(&name) {
                    Some(col) => match env.doc.column_formula(col) {
                        Some(f) => format!(":col {name} = {f}"),
                        None => format!("{name} has no formula"),
                    },
                    None => format!("No column {name}"),
                });
            }
        };
        match result {
            Ok(col) => {
                self.cursor.col = col;
                Effect::Changed
            }
            Err(e) => Effect::Message(format!("E: {e}")),
        }
    }

    // ----- Helpers -----

    fn move_to(&mut self, next: Cursor) -> Effect {
        let moved = next != self.cursor;
        self.cursor = next;
        if moved { Effect::Moved } else { Effect::None }
    }

    fn clamp(&mut self, doc: &Document) {
        self.cursor = self.cursor.clamped(doc.size());
    }
}

fn ctx<'a>(env: &'a Env<'_>) -> MotionContext<'a> {
    MotionContext {
        sheet: &*env.doc,
        top_row: env.top_row,
        page_rows: env.page_rows,
    }
}

/// `a..=b` in either order, as a half-open range.
fn span(a: u32, b: u32) -> Range<u32> {
    a.min(b)..a.max(b).saturating_add(1)
}

fn is_change(command: Command) -> bool {
    match command {
        Command::Move { .. } => false,
        Command::Operate { op, .. } => op != Operator::Yank,
        Command::Act { action, .. } => matches!(
            action,
            Action::ClearCell
                | Action::ClearToEnd
                | Action::ChangeToEnd
                | Action::Substitute
                | Action::ChangeRow
                | Action::Insert
                | Action::Append
                | Action::OpenBelow
                | Action::OpenAbove
                | Action::PutAfter
                | Action::PutBefore
                | Action::Cut
                | Action::Paste
        ),
    }
}

/// How messages name a column: its header, else its letter.
fn column_label(doc: &Document, col: Col) -> String {
    let mut name = String::new();
    if doc.header() {
        doc.cell_value_text(Row(0), col, &mut name);
    }
    if name.is_empty() {
        col.write_name(&mut name);
    }
    name
}

fn read_region(doc: &Document, region: &Region) -> Register {
    let size = doc.size();
    let (shape, rows, cols): (_, Range<u32>, Range<u32>) = match region {
        Region::Rows(r) => (Shape::Rows, r.clone(), 0..size.cols),
        Region::Cols(c) => (Shape::Cols, 0..size.rows, c.clone()),
        Region::Cells(r, c) => (Shape::Cells, r.clone(), c.clone()),
    };
    let mut block = doc.block(rows.clone(), cols.clone());
    let origin = Some((rows.start, cols.start));
    let mut shown = doc.value_block(rows, cols);
    if shape == Shape::Rows {
        for row in block.iter_mut().chain(shown.iter_mut()) {
            while row.last().is_some_and(String::is_empty) {
                row.pop();
            }
        }
    }
    Register {
        shape,
        shown: (shown != block).then_some(shown),
        origin,
        block,
    }
}

/// The rows and columns of data around the cursor (`ip`): down and up the
/// cursor's column, and along its row, until an empty cell.
fn data_block(doc: &Document, at: Cursor) -> Region {
    const LIMIT: u32 = 1_000_000;
    let size = doc.size();
    let Cursor { row, col } = at;
    let full = |r: u32, c: u32| !doc.is_empty(Row(r), Col(c));
    if !full(row.0, col.0) {
        return Region::Cells(row.0..row.0 + 1, col.0..col.0 + 1);
    }
    let mut top = row.0;
    while top > 0 && row.0 - top < LIMIT && full(top - 1, col.0) {
        top -= 1;
    }
    let mut bottom = row.0;
    while bottom + 1 < size.rows && bottom - row.0 < LIMIT && full(bottom + 1, col.0) {
        bottom += 1;
    }
    let mut left = col.0;
    while left > 0 && full(row.0, left - 1) {
        left -= 1;
    }
    let mut right = col.0;
    while right + 1 < size.cols && full(row.0, right + 1) {
        right += 1;
    }
    Region::Cells(top..bottom + 1, left..right + 1)
}

#[cfg(test)]
#[path = "editor_tests.rs"]
mod tests;
