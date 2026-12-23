//! An editable sheet: the file as opened, plus edits.
//!
//! The file underneath ([`CsvTable`]) is never modified. Edits live beside it:
//! the order of rows and of columns (as runs of stable ids, see [`order`]),
//! and a map of cells whose text was changed. A cell reads as its edited text
//! if it has one, else as the file's field. Writing copies every untouched
//! row's bytes exactly, and re-serialises only rows that were edited.
//!
//! Each change is a list of invertible operations recorded in an undo tree.
//!
//! Formulas live here too: a cell typed as `=...` holds a formula, and a
//! column can have a column formula. Their values are computed by
//! [`RecalcJob`]s off the main thread.

mod base;
mod calc;
mod history;
pub mod order;
mod undo;
mod write;

use std::ops::Range;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::coord::{Col, Cursor, GridSize, Row};
use crate::csv::{CsvSheet, CsvTable, Dialect, Summary, looks_numeric};
use crate::formula::bind::{Formula, Layout};
use crate::formula::value::{Value, ValueRef};
use crate::sheet::{Align, CellSource, Direction};
use crate::store::StoredSheet;
use base::Base;
use calc::{BaseColumn, CellEdit, Dirty, Inputs, Results};
pub use calc::{RecalcDone, RecalcJob};
pub use history::{
    FileId, History, HistoryParts, MAX_DETACHED, NotKept, find_history, keep_history, undo_file,
};
use order::{FIRST_ADDED, Id, Order, Run};
use undo::{Step, UndoTree};
pub use write::{Snapshot, WriteReport};

/// What a cell shows while its formula hasn't been computed yet.
pub const PENDING: &str = "…";

/// A rectangle of cell texts, row by row: what yank and delete put in a
/// register, and what put inserts.
pub type Block = Vec<Vec<String>>;

/// One invertible edit.
#[derive(Clone, Debug)]
enum Op {
    /// A cell's edit changed (`None` = not edited, read from the file).
    Cell {
        row: Id,
        col: Id,
        before: Option<CellEdit>,
        after: Option<CellEdit>,
    },
    /// A column's formula changed (`None` = no formula).
    ColFormula {
        col: Id,
        before: Option<Arc<Formula>>,
        after: Option<Arc<Formula>>,
    },
    /// Rows inserted (or, inverted, removed) at a position.
    Rows {
        at: u32,
        runs: Vec<Run>,
        insert: bool,
    },
    /// Columns inserted (or, inverted, removed) at a position.
    Cols {
        at: u32,
        runs: Vec<Run>,
        insert: bool,
    },
}

/// One undoable change: its operations and where the cursor was.
#[derive(Clone, Debug)]
struct Change {
    ops: Vec<Op>,
    cursor: Cursor,
}

/// An editable sheet. See the module docs.
#[derive(Debug)]
pub struct Document {
    base: Option<Base>,
    rows: Order,
    cols: Order,
    cells: FxHashMap<(Id, Id), CellEdit>,
    /// Column formulas, by column id.
    col_formulas: FxHashMap<Id, Arc<Formula>>,
    /// Whether the first row is a header (names for formulas, skipped by
    /// column formulas).
    header: bool,
    /// The last computed formula values.
    results: Results,
    /// The file's columns parsed for formulas, by file column.
    base_cols: FxHashMap<u32, Arc<BaseColumn>>,
    /// What changed since the last recalculation started.
    dirty: Dirty,
    /// Number of edited cells per row id, to know which rows to re-serialise.
    edited_rows: FxHashMap<Id, u32>,
    /// Number of edited cells per column id, to know where summaries still hold.
    edited_cols: FxHashMap<Id, u32>,
    next_id: Id,
    undo: UndoTree<Change>,
    pending: Option<Change>,
    saved_at: usize,
}

impl Document {
    /// A document over a loaded CSV.
    pub fn from_table(table: Arc<CsvTable>) -> Self {
        let sheet = Base::Csv(CsvSheet::new(table));
        let size = sheet.size();
        Self {
            base: Some(sheet),
            rows: Order::identity(size.rows),
            cols: Order::identity(size.cols),
            ..Self::empty()
        }
    }

    /// A document over a sheet opened from a `.geisty` file, with its
    /// formulas and header. Formulas need a recalculation to show values.
    pub fn from_stored(sheet: &Arc<StoredSheet>) -> Self {
        let mut d = Self {
            base: Some(Base::Stored(Arc::clone(sheet))),
            rows: Order::identity(sheet.rows()),
            cols: Order::identity(sheet.cols()),
            header: sheet.header(),
            ..Self::empty()
        };
        for f in sheet.formulas() {
            if let (Some(r), Some(c)) = (d.rows.get(f.row), d.cols.get(f.col)) {
                let formula = Arc::new(Formula::compile(&f.source, &d));
                d.set_override(r, c, false, Some(CellEdit::Formula(formula)));
            }
        }
        for (col, source) in sheet.col_formulas() {
            if let Some(c) = d.cols.get(*col) {
                let formula = Arc::new(Formula::compile(source, &d));
                d.col_formulas.insert(c, formula);
            }
        }
        d.dirty.all = true;
        d
    }

    /// An empty document (a new file).
    pub fn empty() -> Self {
        Self {
            base: None,
            rows: Order::default(),
            cols: Order::default(),
            cells: FxHashMap::default(),
            col_formulas: FxHashMap::default(),
            header: false,
            results: Results::default(),
            base_cols: FxHashMap::default(),
            dirty: Dirty::default(),
            edited_rows: FxHashMap::default(),
            edited_cols: FxHashMap::default(),
            next_id: FIRST_ADDED,
            undo: UndoTree::default(),
            pending: None,
            saved_at: 0,
        }
    }

    /// Attaches the background pass's results. Columns it reveals beyond the
    /// first rows' width are appended.
    pub fn set_summary(&mut self, summary: Arc<Summary>) {
        let Some(base) = &mut self.base else {
            return;
        };
        let before = base.size().cols;
        base.set_summary(summary);
        let after = base.size().cols;
        if after > before {
            let run = Run {
                first: u64::from(before),
                len: after - before,
            };
            self.cols.insert(self.cols.len(), &[run]);
        }
    }

    /// Whether the background pass has finished (always true without a file).
    pub fn has_summary(&self) -> bool {
        self.base.as_ref().is_none_or(Base::has_summary)
    }

    /// The file underneath, if any.
    pub fn table(&self) -> Option<&Arc<CsvTable>> {
        match &self.base {
            Some(Base::Csv(s)) => Some(s.table()),
            _ => None,
        }
    }

    /// The dialect used to write the document.
    pub fn dialect(&self) -> Dialect {
        self.table().map_or_else(Dialect::default, |t| *t.dialect())
    }

    /// Whether there are changes since the file was opened or last saved.
    pub fn is_modified(&self) -> bool {
        self.undo.current() != self.saved_at || self.pending.is_some()
    }

    /// Records that the current state was saved.
    pub fn mark_saved(&mut self) {
        self.saved_at = self.undo.current();
    }

    /// The current state in the undo history, to pass to
    /// [`Document::mark_saved_at`] when a save of it finishes.
    pub fn state(&self) -> usize {
        self.undo.current()
    }

    /// Records that `state` (from [`Document::state`]) was saved. Editing may
    /// have continued meanwhile; then the document is still modified.
    pub fn mark_saved_at(&mut self, state: usize) {
        self.saved_at = state;
    }

    // ----- Reading -----

    /// Where the text of the cell at `(row, col)` comes from.
    fn locate(&self, row: Row, col: Col) -> Option<(Id, Id)> {
        Some((self.rows.get(row.0)?, self.cols.get(col.0)?))
    }

    /// The cell's text as it would be typed, appended to `out`: a formula
    /// as `=...`, and text that starts with `=` or `'` behind a `'` so it
    /// stays text when typed back. A cell of a column formula gives its
    /// value. This is what editing starts from and what yanking copies.
    pub fn cell_text(&self, row: Row, col: Col, out: &mut String) {
        let Some((r, c)) = self.locate(row, col) else {
            return;
        };
        if self.in_formula_column(r, c) {
            self.write_value(r, c, out);
            return;
        }
        let start = out.len();
        match self.cells.get(&(r, c)) {
            Some(CellEdit::Formula(f)) => {
                out.push('=');
                f.write_source(self, out);
                return;
            }
            Some(CellEdit::Text(text)) => out.push_str(text),
            None => self.write_file_text(r, c, out),
        }
        if out[start..].starts_with(['=', '\'']) {
            out.insert(start, '\'');
        }
    }

    /// The text of a cell as stored in the file (unquoted and decoded).
    fn write_file_text(&self, r: Id, c: Id, out: &mut String) {
        if let (Some(base), true) = (&self.base, r < FIRST_ADDED && c < FIRST_ADDED) {
            base.write_raw_text(Row(base_index(r)), Col(base_index(c)), out);
        }
    }

    /// The cell's value as shown (a formula's result), appended to `out`.
    /// This is what goes to other apps on the clipboard and into CSV.
    pub fn cell_value_text(&self, row: Row, col: Col, out: &mut String) {
        if let Some((r, c)) = self.locate(row, col) {
            self.write_value(r, c, out);
        }
    }

    fn write_value(&self, r: Id, c: Id, out: &mut String) {
        if self.in_formula_column(r, c) {
            match self.results.columns.get(&c).and_then(|v| v.get(r)) {
                Some(v) => v.write_display(out),
                None => out.push_str(PENDING),
            }
            return;
        }
        match self.cells.get(&(r, c)) {
            Some(CellEdit::Formula(_)) => match self.results.cells.get(&(r, c)) {
                Some(v) => v.as_ref().write_display(out),
                None => out.push_str(PENDING),
            },
            Some(CellEdit::Text(text)) => out.push_str(text),
            None => self.write_file_text(r, c, out),
        }
    }

    /// Whether `(r, c)` is computed by its column's formula (every row but
    /// the header).
    fn in_formula_column(&self, r: Id, c: Id) -> bool {
        self.col_formulas.contains_key(&c) && !(self.header && self.rows.get(0) == Some(r))
    }

    /// Copies the texts of a rectangle of cells, as typed (see
    /// [`Document::cell_text`]).
    pub fn block(&self, rows: Range<u32>, cols: Range<u32>) -> Block {
        self.block_with(rows, cols, Self::cell_text)
    }

    /// Copies the values of a rectangle of cells, as shown.
    pub fn value_block(&self, rows: Range<u32>, cols: Range<u32>) -> Block {
        self.block_with(rows, cols, Self::cell_value_text)
    }

    fn block_with(
        &self,
        rows: Range<u32>,
        cols: Range<u32>,
        read: fn(&Self, Row, Col, &mut String),
    ) -> Block {
        let mut text = String::new();
        rows.map(|r| {
            cols.clone()
                .map(|c| {
                    text.clear();
                    read(self, Row(r), Col(c), &mut text);
                    text.clone()
                })
                .collect()
        })
        .collect()
    }

    // ----- Editing -----

    /// Starts a change made with the cursor at `cursor`. Edits until
    /// [`Document::commit`] undo together.
    pub fn begin(&mut self, cursor: Cursor) {
        if self.pending.is_none() {
            self.pending = Some(Change {
                ops: Vec::new(),
                cursor,
            });
        }
    }

    /// Ends the change started by [`Document::begin`], recording it for undo
    /// if it changed anything.
    pub fn commit(&mut self) {
        if let Some(change) = self.pending.take()
            && !change.ops.is_empty()
        {
            self.undo.push(change);
        }
    }

    /// Abandons the change started by [`Document::begin`], reverting
    /// everything it did.
    pub fn rollback(&mut self) {
        if let Some(change) = self.pending.take() {
            for op in change.ops.iter().rev() {
                self.apply(op, false);
            }
        }
    }

    /// Whether a change started by [`Document::begin`] is still open.
    pub fn in_change(&self) -> bool {
        self.pending.is_some()
    }

    fn record(&mut self, op: Op) {
        self.apply(&op, true);
        if let Some(change) = &mut self.pending {
            change.ops.push(op);
        }
    }

    /// Runs `edit` as one change: inside the current [`Document::begin`] if
    /// there is one, else as a change of its own.
    fn edit(&mut self, cursor: Cursor, edit: impl FnOnce(&mut Self)) {
        let own = self.pending.is_none();
        if own {
            self.begin(cursor);
        }
        edit(self);
        if own {
            self.commit();
        }
    }

    /// Sets a cell from text as typed, growing the sheet if it is past the
    /// end: `=...` is a formula, and a leading `'` keeps the rest as text.
    /// Cells computed by a column formula are left alone.
    pub fn set_cell(&mut self, row: Row, col: Col, text: &str) {
        self.edit(Cursor { row, col }, |d| {
            d.set_cell_in_change(row, col, text);
        });
    }

    fn set_cell_in_change(&mut self, row: Row, col: Col, text: &str) {
        let mut current = String::new();
        self.cell_text(row, col, &mut current);
        if current == text {
            return;
        }
        if let Some((r, c)) = self.locate(row, col)
            && self.in_formula_column(r, c)
        {
            return;
        }
        self.ensure_size(row.0 + 1, col.0 + 1);
        let (r, c) = self.locate(row, col).expect("sheet grown to fit");
        let after = if let Some(source) = text.strip_prefix('=') {
            CellEdit::Formula(Arc::new(Formula::compile(source, self)))
        } else {
            CellEdit::Text(text.strip_prefix('\'').unwrap_or(text).into())
        };
        let before = self.cells.get(&(r, c)).cloned();
        self.record(Op::Cell {
            row: r,
            col: c,
            before,
            after: Some(after),
        });
    }

    /// Why the formula in a cell doesn't parse, if it has one that doesn't.
    pub fn formula_error(&self, row: Row, col: Col) -> Option<String> {
        let (r, c) = self.locate(row, col)?;
        match self.cells.get(&(r, c))? {
            CellEdit::Formula(f) => f.error().map(ToString::to_string),
            CellEdit::Text(_) => None,
        }
    }

    /// Grows the sheet with empty rows and columns to at least `rows` x `cols`.
    fn ensure_size(&mut self, rows: u32, cols: u32) {
        if rows > self.rows.len() {
            let n = rows - self.rows.len();
            let run = self.new_ids(n);
            self.record(Op::Rows {
                at: self.rows.len(),
                runs: vec![run],
                insert: true,
            });
        }
        if cols > self.cols.len() {
            let n = cols - self.cols.len();
            let run = self.new_ids(n);
            self.record(Op::Cols {
                at: self.cols.len(),
                runs: vec![run],
                insert: true,
            });
        }
    }

    fn new_ids(&mut self, n: u32) -> Run {
        let run = Run {
            first: self.next_id,
            len: n,
        };
        self.next_id += u64::from(n);
        run
    }

    /// Inserts `block` as new rows at `at`. Rows wider than the sheet widen it.
    pub fn insert_rows(&mut self, at: Row, block: &Block) {
        let n = u32::try_from(block.len()).expect("a block fits in a sheet");
        if n == 0 {
            return;
        }
        let at = at.0.min(self.rows.len());
        self.edit(Cursor::new(at, 0), |d| {
            let run = d.new_ids(n);
            d.record(Op::Rows {
                at,
                runs: vec![run],
                insert: true,
            });
            d.fill_in_change(at, 0, block);
        });
    }

    /// Deletes rows `range` (clamped to the sheet).
    pub fn delete_rows(&mut self, range: Range<u32>) {
        let mut probe = self.rows.clone();
        let runs = probe.remove(range.clone());
        if !runs.is_empty() {
            self.edit(Cursor::new(range.start, 0), |d| {
                d.record(Op::Rows {
                    at: range.start,
                    runs,
                    insert: false,
                });
            });
        }
    }

    /// Inserts `block` as new columns at `at`; its rows are the columns' cells
    /// from the top.
    pub fn insert_cols(&mut self, at: Col, block: &Block) {
        let n = block.iter().map(Vec::len).max().unwrap_or(0);
        let n = u32::try_from(n).expect("a block fits in a sheet");
        if n == 0 {
            return;
        }
        let at = at.0.min(self.cols.len());
        self.edit(Cursor::new(0, at), |d| {
            let run = d.new_ids(n);
            d.record(Op::Cols {
                at,
                runs: vec![run],
                insert: true,
            });
            d.fill_in_change(0, at, block);
        });
    }

    /// Deletes columns `range` (clamped to the sheet).
    pub fn delete_cols(&mut self, range: Range<u32>) {
        let mut probe = self.cols.clone();
        let runs = probe.remove(range.clone());
        if !runs.is_empty() {
            self.edit(Cursor::new(0, range.start), |d| {
                d.record(Op::Cols {
                    at: range.start,
                    runs,
                    insert: false,
                });
            });
        }
    }

    /// Empties the cells in a rectangle (clamped to the sheet).
    pub fn clear(&mut self, rows: Range<u32>, cols: Range<u32>) {
        let size = self.size();
        let rows = rows.start.min(size.rows)..rows.end.min(size.rows);
        let cols = cols.start.min(size.cols)..cols.end.min(size.cols);
        self.edit(Cursor::new(rows.start, cols.start), |d| {
            for r in rows {
                for c in cols.clone() {
                    if !d.is_empty(Row(r), Col(c)) {
                        d.set_cell_in_change(Row(r), Col(c), "");
                    }
                }
            }
        });
    }

    /// Writes `block`'s texts with its top-left at `(row, col)`.
    pub fn fill(&mut self, row: u32, col: u32, block: &Block) {
        self.edit(Cursor::new(row, col), |d| d.fill_in_change(row, col, block));
    }

    fn fill_in_change(&mut self, row: u32, col: u32, block: &Block) {
        for (dr, cells) in (0..).zip(block) {
            for (dc, text) in (0..).zip(cells) {
                self.set_cell_in_change(Row(row + dr), Col(col + dc), text);
            }
        }
    }

    /// Applies an op forwards, or its inverse.
    fn apply(&mut self, op: &Op, forward: bool) {
        match op {
            Op::Cell {
                row,
                col,
                before,
                after,
            } => {
                let (from, to) = if forward {
                    (before, after)
                } else {
                    (after, before)
                };
                self.set_override(*row, *col, from.is_some(), to.clone());
            }
            Op::Rows { at, runs, insert } => {
                if *insert == forward {
                    self.rows.insert(*at, runs);
                } else {
                    let len = runs.iter().map(|r| r.len).sum::<u32>();
                    self.rows.remove(*at..*at + len);
                }
                self.dirty.rows = true;
            }
            Op::Cols { at, runs, insert } => {
                if *insert == forward {
                    self.cols.insert(*at, runs);
                } else {
                    let len = runs.iter().map(|r| r.len).sum::<u32>();
                    self.cols.remove(*at..*at + len);
                }
                // Columns that appeared or went changed as a whole; areas
                // may now cover different columns.
                self.dirty.rows = true;
                for run in runs {
                    self.dirty
                        .cols
                        .extend((0..u64::from(run.len)).map(|k| run.first + k));
                }
            }
            Op::ColFormula { col, before, after } => {
                let to = if forward { after } else { before };
                match to {
                    Some(f) => self.col_formulas.insert(*col, Arc::clone(f)),
                    None => self.col_formulas.remove(col),
                };
                self.dirty.cols.push(*col);
            }
        }
    }

    fn set_override(&mut self, row: Id, col: Id, had: bool, edit: Option<CellEdit>) {
        let has = edit.is_some();
        match edit {
            Some(e) => self.cells.insert((row, col), e),
            None => self.cells.remove(&(row, col)),
        };
        self.dirty.cells.push((row, col));
        let delta = i64::from(has) - i64::from(had);
        bump(&mut self.edited_rows, row, delta);
        bump(&mut self.edited_cols, col, delta);
    }

    // ----- Undo -----

    /// `u`: undoes the last change. Returns where to put the cursor.
    pub fn undo(&mut self) -> Option<Cursor> {
        self.commit();
        let step = self.undo.undo_step()?;
        Some(self.perform(&[step]))
    }

    /// Ctrl-r: redoes the change last undone. Returns where to put the cursor.
    pub fn redo(&mut self) -> Option<Cursor> {
        self.commit();
        let step = self.undo.redo_step()?;
        Some(self.perform(&[step]))
    }

    /// `g-` / `g+` / `:earlier N` / `:later N`: moves `by` states through
    /// history in the order they were made, across branches.
    pub fn travel(&mut self, by: i64) -> Option<Cursor> {
        self.commit();
        let current = i64::try_from(self.undo.current()).unwrap_or(i64::MAX);
        let newest = i64::try_from(self.undo.newest()).unwrap_or(i64::MAX);
        let target = usize::try_from(current.saturating_add(by).clamp(0, newest)).unwrap_or(0);
        let steps = self.undo.path_to(target);
        (!steps.is_empty()).then(|| self.perform(&steps))
    }

    /// Performs undo-tree steps; returns the cursor of the last change touched.
    fn perform(&mut self, steps: &[Step]) -> Cursor {
        let mut cursor = Cursor::default();
        for &step in steps {
            let (n, forward) = match step {
                Step::Undo(n) => (n, false),
                Step::Redo(n) => (n, true),
            };
            let change = self.undo.change(n).clone();
            if forward {
                change.ops.iter().for_each(|op| self.apply(op, true));
            } else {
                change.ops.iter().rev().for_each(|op| self.apply(op, false));
            }
            cursor = change.cursor;
            self.undo.did(step);
        }
        cursor
    }

    /// A consistent copy for writing on another thread. Cheap: it shares the
    /// file and copies only the edits.
    pub fn snapshot(&self) -> Snapshot {
        let mut value = String::new();
        let cells = self
            .cells
            .iter()
            .map(|(&(r, c), edit)| {
                let text: Box<str> = match edit {
                    CellEdit::Text(t) => t.clone(),
                    CellEdit::Formula(_) => {
                        value.clear();
                        self.write_value(r, c, &mut value);
                        value.as_str().into()
                    }
                };
                ((r, c), text)
            })
            .collect();
        let formula_cols = self
            .col_formulas
            .keys()
            .map(|&c| (c, self.results.columns.get(&c).cloned().unwrap_or_default()))
            .collect();
        let formulas = self.col_formulas.len()
            + self
                .cells
                .values()
                .filter(|e| matches!(e, CellEdit::Formula(_)))
                .count();
        let native = self.native_parts();
        Snapshot::new(
            self.base.as_ref().map(Base::data),
            self.rows.clone(),
            self.cols.clone(),
            cells,
            self.edited_rows.clone(),
            write::Computed {
                columns: formula_cols,
                header_row: self.header.then(|| self.rows.get(0)).flatten(),
                formulas,
            },
            native,
            self.base.as_ref().map_or(0, |b| b.size().cols),
        )
    }

    /// The formulas by position, for a `.geisty` file.
    fn native_parts(&self) -> write::Native {
        let mut native = write::Native::default();
        native.extra.header = self.header;
        let source = |f: &Formula| {
            let mut s = String::new();
            f.write_source(self, &mut s);
            s
        };
        for (&(r, c), edit) in &self.cells {
            let CellEdit::Formula(f) = edit else { continue };
            native.formula_cells.insert((r, c));
            if let (Some(row), Some(col)) = (self.rows.position(r), self.cols.position(c)) {
                native.extra.formulas.push(crate::store::StoredFormula {
                    row,
                    col,
                    source: source(f),
                });
            }
        }
        native.extra.formulas.sort_by_key(|f| (f.row, f.col));
        for (&c, f) in &self.col_formulas {
            if let Some(col) = self.cols.position(c) {
                native.extra.col_formulas.push((col, source(f)));
            }
        }
        native.extra.col_formulas.sort_by_key(|f| f.0);
        native
    }

    // ----- Formulas -----

    /// Whether the first row is a header row.
    pub fn header(&self) -> bool {
        self.header
    }

    /// Sets whether the first row is a header row: its names are what
    /// formulas call columns, and column formulas skip it.
    pub fn set_header(&mut self, header: bool) {
        if self.header != header {
            self.header = header;
            self.dirty.all = true;
        }
    }

    /// Whether any cell or column has a formula.
    pub fn has_formulas(&self) -> bool {
        !self.col_formulas.is_empty()
            || self
                .cells
                .values()
                .any(|e| matches!(e, CellEdit::Formula(_)))
    }

    /// The column called `name`: by header name, else by letter (`C`).
    pub fn column_by_name(&self, name: &str) -> Option<Col> {
        let id = self
            .column_named(name)
            .or_else(|| Col::from_name(name).and_then(|c| self.cols.get(c.0)))?;
        self.cols.position(id).map(Col)
    }

    /// Whether column `col` has a column formula.
    pub fn is_formula_column(&self, col: Col) -> bool {
        self.cols
            .get(col.0)
            .is_some_and(|c| self.col_formulas.contains_key(&c))
    }

    /// Whether the cell at `(row, col)` is computed by its column's formula.
    pub fn is_computed(&self, row: Row, col: Col) -> bool {
        self.locate(row, col)
            .is_some_and(|(r, c)| self.in_formula_column(r, c))
    }

    /// The formula of column `col`, as it would be typed now.
    pub fn column_formula(&self, col: Col) -> Option<String> {
        let f = self.col_formulas.get(&self.cols.get(col.0)?)?;
        let mut out = String::new();
        f.write_source(self, &mut out);
        Some(out)
    }

    /// `:col name = formula`: gives column `name` a column formula. A name
    /// no column has (with a header row) becomes a new column at the end.
    /// Returns the column, or why it can't.
    pub fn set_column_formula(
        &mut self,
        name: &str,
        source: &str,
        cursor: Cursor,
    ) -> Result<Col, String> {
        let existing = self.column_by_name(name);
        let letter = Col::from_name(name);
        if existing.is_none() && !self.header && letter.is_none() {
            return Err(format!(
                "no column {name} (without a header row, name a column by letter)"
            ));
        }
        if let Err(e) = crate::formula::parse(source) {
            return Err(e.to_string());
        }
        let mut result = Ok(Col(0));
        self.edit(cursor, |d| {
            let col = existing.unwrap_or_else(|| {
                if let Some(c) = letter.filter(|_| !d.header) {
                    d.ensure_size(d.rows.len(), c.0 + 1);
                    return c;
                }
                let at = Col(d.cols.len());
                let header = vec![vec![name.to_owned()]];
                let run = d.new_ids(1);
                d.record(Op::Cols {
                    at: at.0,
                    runs: vec![run],
                    insert: true,
                });
                d.fill_in_change(0, at.0, &header);
                at
            });
            let id = d.cols.get(col.0).expect("the column exists");
            let formula = Arc::new(Formula::compile(source, d));
            let before = d.col_formulas.get(&id).cloned();
            d.record(Op::ColFormula {
                col: id,
                before,
                after: Some(formula),
            });
            result = Ok(col);
        });
        result
    }

    /// `:col! name`: removes column `name`'s formula; its cells show what
    /// they held before.
    pub fn remove_column_formula(&mut self, name: &str, cursor: Cursor) -> Result<Col, String> {
        let col = self
            .column_by_name(name)
            .ok_or_else(|| format!("no column {name}"))?;
        let id = self.cols.get(col.0).expect("found by position");
        let before = self
            .col_formulas
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("column {name} has no formula"))?;
        self.edit(cursor, |d| {
            d.record(Op::ColFormula {
                col: id,
                before: Some(before),
                after: None,
            });
        });
        Ok(col)
    }

    // ----- Recalculation -----

    /// Whether formulas need recomputing.
    pub fn needs_recalc(&self) -> bool {
        !self.dirty.is_empty() && self.has_formulas_or_results()
    }

    fn has_formulas_or_results(&self) -> bool {
        self.has_formulas() || !self.results.cells.is_empty() || !self.results.columns.is_empty()
    }

    /// The recalculation for everything changed since the last one, to run
    /// on another thread. `None` if nothing needs it.
    pub fn recalc_job(&mut self) -> Option<RecalcJob> {
        if !self.needs_recalc() {
            self.dirty = Dirty::default();
            return None;
        }
        let dirty = std::mem::take(&mut self.dirty);
        Some(RecalcJob::new(
            Inputs {
                base: self.base.as_ref().map(Base::data),
                rows: self.rows.clone(),
                cols: self.cols.clone(),
                header: self.header,
                cells: self.cells.clone(),
                col_formulas: self.col_formulas.clone(),
            },
            self.results.clone(),
            self.base_cols.clone(),
            dirty,
        ))
    }

    /// Takes a finished recalculation's values.
    pub fn finish_recalc(&mut self, done: RecalcDone) {
        self.results = done.results;
        self.base_cols.extend(done.base);
    }

    /// Recalculates now, on this thread: for tests and for tools that don't
    /// draw.
    pub fn recalc_now(&mut self) {
        while let Some(job) = self.recalc_job() {
            self.finish_recalc(job.run());
        }
    }
}

impl Layout for Document {
    fn row_id(&self, pos: u32) -> Option<Id> {
        self.rows.get(pos)
    }

    fn col_id(&self, pos: u32) -> Option<Id> {
        self.cols.get(pos)
    }

    fn row_pos(&self, id: Id) -> Option<u32> {
        self.rows.position(id)
    }

    fn col_pos(&self, id: Id) -> Option<u32> {
        self.cols.position(id)
    }

    fn column_named(&self, name: &str) -> Option<Id> {
        if !self.header {
            return None;
        }
        let mut text = String::new();
        (0..self.cols.len()).find_map(|c| {
            text.clear();
            self.write_column_name(self.cols.get(c)?, &mut text);
            text.trim()
                .eq_ignore_ascii_case(name.trim())
                .then(|| self.cols.get(c))
                .flatten()
        })
    }

    fn write_column_name(&self, col: Id, out: &mut String) -> bool {
        let Some(header) = self.rows.get(0).filter(|_| self.header) else {
            return false;
        };
        let start = out.len();
        match self.cells.get(&(header, col)) {
            Some(CellEdit::Text(t)) => out.push_str(t),
            Some(CellEdit::Formula(_)) => return false,
            None => self.write_file_text(header, col, out),
        }
        out.len() > start
    }
}

fn bump(counts: &mut FxHashMap<Id, u32>, id: Id, delta: i64) {
    let n = i64::from(counts.get(&id).copied().unwrap_or(0)) + delta;
    match u32::try_from(n) {
        Ok(0) | Err(_) => counts.remove(&id),
        Ok(n) => counts.insert(id, n),
    };
}

/// The position in the file of an id below [`FIRST_ADDED`].
fn base_index(id: Id) -> u32 {
    u32::try_from(id).expect("ids of rows and columns from the file fit in u32")
}

impl CellSource for Document {
    fn size(&self) -> GridSize {
        GridSize {
            rows: self.rows.len(),
            cols: self.cols.len(),
        }
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        let Some((r, c)) = self.locate(row, col) else {
            return Align::Left;
        };
        let computed = self.in_formula_column(r, c);
        if computed || self.cells.contains_key(&(r, c)) {
            let value = if computed {
                self.results.columns.get(&c).and_then(|v| v.get(r))
            } else {
                match self.cells.get(&(r, c)) {
                    Some(CellEdit::Formula(_)) => {
                        self.results.cells.get(&(r, c)).map(Value::as_ref)
                    }
                    Some(CellEdit::Text(t)) => Some(ValueRef::Text(t)),
                    None => None,
                }
            };
            let start = out.len();
            match value {
                Some(ValueRef::Number(x)) => {
                    crate::formula::write_number(x, out);
                    return Align::Right;
                }
                Some(ValueRef::Text(t)) => out.extend(t.chars().map(|ch| match ch {
                    '\n' => '↵',
                    '\r' => ' ',
                    ch => ch,
                })),
                Some(v) => v.write_display(out),
                None => out.push_str(PENDING),
            }
            return if looks_numeric(&out.as_bytes()[start..]) {
                Align::Right
            } else {
                Align::Left
            };
        }
        match &self.base {
            Some(base) if r < FIRST_ADDED && c < FIRST_ADDED => {
                base.write_cell(Row(base_index(r)), Col(base_index(c)), out)
            }
            _ => Align::Left,
        }
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        let Some((r, c)) = self.locate(row, col) else {
            return true;
        };
        if self.in_formula_column(r, c) {
            return self
                .results
                .columns
                .get(&c)
                .and_then(|v| v.get(r))
                .is_some_and(|v| v == ValueRef::Empty);
        }
        match self.cells.get(&(r, c)) {
            Some(CellEdit::Text(text)) => return text.is_empty(),
            Some(CellEdit::Formula(_)) => {
                return self.results.cells.get(&(r, c)) == Some(&Value::Empty);
            }
            None => {}
        }
        match &self.base {
            Some(base) if r < FIRST_ADDED && c < FIRST_ADDED => {
                base.is_empty(Row(base_index(r)), Col(base_index(c)))
            }
            _ => true,
        }
    }

    fn same_emptiness_until(&self, row: Row, col: Col, direction: Direction) -> Row {
        // The file's summary only describes rows still in their original
        // places, in a column with no edited cells.
        let Some(base) = &self.base else {
            return row;
        };
        let Some(c) = self.cols.get(col.0) else {
            return row;
        };
        if !self.rows.is_identity()
            || c >= FIRST_ADDED
            || self.edited_cols.contains_key(&c)
            || self.col_formulas.contains_key(&c)
        {
            return row;
        }
        base.same_emptiness_until(row, Col(base_index(c)), direction)
    }
}

#[cfg(test)]
#[path = "calc_tests.rs"]
mod calc_tests;
#[cfg(test)]
#[path = "history_tests.rs"]
mod history_tests;
#[cfg(test)]
#[path = "native_tests.rs"]
mod native_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csv::DialectHint;

    pub(super) fn doc(text: &str) -> Document {
        let table =
            CsvTable::from_bytes(text.as_bytes().to_vec(), DialectHint::default()).expect("loads");
        Document::from_table(Arc::new(table))
    }

    fn grid(d: &Document) -> Vec<Vec<String>> {
        let size = d.size();
        d.block(0..size.rows, 0..size.cols)
    }

    fn g(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter()
            .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
            .collect()
    }

    #[test]
    fn reads_the_file_through_the_document() {
        let d = doc("a,b\n1,\"x,y\"\n");
        assert_eq!(grid(&d), g(&[&["a", "b"], &["1", "x,y"]]));
        assert!(!d.is_modified());
    }

    #[test]
    fn set_cell_overrides_and_undo_restores() {
        let mut d = doc("a,b\n1,2\n");
        d.set_cell(Row(1), Col(1), "20");
        assert_eq!(grid(&d), g(&[&["a", "b"], &["1", "20"]]));
        assert!(d.is_modified());
        d.undo();
        assert_eq!(grid(&d), g(&[&["a", "b"], &["1", "2"]]));
        assert!(!d.is_modified());
        d.redo();
        assert_eq!(grid(&d)[1][1], "20");
    }

    #[test]
    fn setting_the_same_text_is_not_a_change() {
        let mut d = doc("a\n1\n");
        d.set_cell(Row(1), Col(0), "1");
        assert!(!d.is_modified());
    }

    #[test]
    fn setting_past_the_end_grows_the_sheet() {
        let mut d = doc("a\n");
        d.set_cell(Row(2), Col(1), "z");
        assert_eq!(d.size(), GridSize { rows: 3, cols: 2 });
        assert_eq!(grid(&d), g(&[&["a", ""], &["", ""], &["", "z"]]));
        d.undo();
        assert_eq!(d.size(), GridSize { rows: 1, cols: 1 }, "growth undone too");
    }

    #[test]
    fn delete_and_insert_rows_keep_edits_attached_to_their_rows() {
        let mut d = doc("h\nr1\nr2\nr3\n");
        d.set_cell(Row(3), Col(0), "R3");
        d.delete_rows(1..2);
        assert_eq!(grid(&d), g(&[&["h"], &["r2"], &["R3"]]));
        d.insert_rows(Row(1), &g(&[&["new"]]));
        assert_eq!(grid(&d), g(&[&["h"], &["new"], &["r2"], &["R3"]]));
        d.undo();
        d.undo();
        assert_eq!(grid(&d), g(&[&["h"], &["r1"], &["r2"], &["R3"]]));
    }

    #[test]
    fn delete_and_insert_columns() {
        let mut d = doc("a,b,c\n1,2,3\n");
        d.delete_cols(1..2);
        assert_eq!(grid(&d), g(&[&["a", "c"], &["1", "3"]]));
        d.insert_cols(Col(0), &g(&[&["x"], &["9"]]));
        assert_eq!(grid(&d), g(&[&["x", "a", "c"], &["9", "1", "3"]]));
        d.undo();
        d.undo();
        assert_eq!(grid(&d), g(&[&["a", "b", "c"], &["1", "2", "3"]]));
    }

    #[test]
    fn begin_and_commit_group_edits_into_one_undo() {
        let mut d = doc("a,b\n");
        d.begin(Cursor::new(0, 1));
        d.set_cell(Row(0), Col(0), "x");
        d.set_cell(Row(0), Col(1), "y");
        d.commit();
        assert_eq!(d.undo(), Some(Cursor::new(0, 1)), "cursor of the change");
        assert_eq!(grid(&d), g(&[&["a", "b"]]));
    }

    #[test]
    fn rollback_reverts_an_open_change() {
        let mut d = doc("a,b\n");
        d.begin(Cursor::default());
        d.insert_rows(Row(0), &g(&[&["x"]]));
        d.set_cell(Row(1), Col(1), "y");
        assert!(d.in_change());
        d.rollback();
        assert!(!d.in_change());
        assert_eq!(grid(&d), g(&[&["a", "b"]]));
        assert_eq!(d.undo(), None, "nothing was recorded");
    }

    #[test]
    fn clear_empties_a_rectangle_as_one_change() {
        let mut d = doc("a,b,c\n1,2,3\n");
        d.clear(0..2, 1..9);
        assert_eq!(grid(&d), g(&[&["a", "", ""], &["1", "", ""]]));
        d.undo();
        assert_eq!(grid(&d), g(&[&["a", "b", "c"], &["1", "2", "3"]]));
    }

    #[test]
    fn saving_an_older_state_leaves_later_edits_modified() {
        let mut d = doc("a\n");
        d.set_cell(Row(0), Col(0), "b");
        let saved = d.state();
        d.set_cell(Row(0), Col(0), "c");
        d.mark_saved_at(saved);
        assert!(d.is_modified());
        d.undo();
        assert!(!d.is_modified());
    }

    #[test]
    fn travel_crosses_branches_in_time_order() {
        let mut d = doc("v\n");
        d.set_cell(Row(0), Col(0), "1");
        d.set_cell(Row(0), Col(0), "2");
        d.undo();
        d.set_cell(Row(0), Col(0), "3"); // a branch from "1"
        d.travel(-1);
        assert_eq!(grid(&d)[0][0], "2", "g- reaches the undone branch");
        d.travel(-10);
        assert_eq!(grid(&d)[0][0], "v");
        d.travel(10);
        assert_eq!(grid(&d)[0][0], "3");
        assert_eq!(d.travel(1), None, "already newest");
    }

    #[test]
    fn edited_cells_display_on_one_line_and_align_numbers() {
        let mut d = doc("a,b\n");
        d.set_cell(Row(0), Col(0), "x\ny");
        d.set_cell(Row(0), Col(1), "-3.5");
        let mut out = String::new();
        assert_eq!(d.write_cell(Row(0), Col(0), &mut out), Align::Left);
        assert_eq!(out, "x↵y");
        out.clear();
        assert_eq!(d.write_cell(Row(0), Col(1), &mut out), Align::Right);
    }

    #[test]
    fn summary_shortcuts_stop_once_a_column_is_edited() {
        let mut text = String::from("a,b\n");
        for _ in 0..10_000 {
            text.push_str("1,\n");
        }
        let mut d = doc(&text);
        let table = Arc::clone(d.table().expect("from a file"));
        d.set_summary(Arc::new(crate::csv::summarize(&table)));
        // Chunk 0 holds the header, so it is mixed; chunks 1 and 2 are empty.
        let far = d.same_emptiness_until(Row(5000), Col(1), Direction::Forward);
        assert_eq!(far, Row(10_000), "skips to the last row while unedited");
        d.set_cell(Row(9000), Col(1), "x");
        assert_eq!(
            d.same_emptiness_until(Row(5000), Col(1), Direction::Forward),
            Row(5000)
        );
    }
}
