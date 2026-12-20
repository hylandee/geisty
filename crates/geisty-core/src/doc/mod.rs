//! An editable sheet: the file as opened, plus edits.
//!
//! The file underneath ([`CsvTable`]) is never modified. Edits live beside it:
//! the order of rows and of columns (as runs of stable ids, see [`order`]),
//! and a map of cells whose text was changed. A cell reads as its edited text
//! if it has one, else as the file's field. Writing copies every untouched
//! row's bytes exactly, and re-serialises only rows that were edited.
//!
//! Each change is a list of invertible operations recorded in an undo tree.

pub mod order;
mod undo;
mod write;

use std::ops::Range;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::coord::{Col, Cursor, GridSize, Row};
use crate::csv::{CsvSheet, CsvTable, Dialect, Summary, looks_numeric};
use crate::sheet::{Align, CellSource, Direction};
use order::{FIRST_ADDED, Id, Order, Run};
use undo::{Step, UndoTree};
pub use write::{Snapshot, WriteReport};

/// A rectangle of cell texts, row by row: what yank and delete put in a
/// register, and what put inserts.
pub type Block = Vec<Vec<String>>;

/// One invertible edit.
#[derive(Clone, Debug)]
enum Op {
    /// A cell's edited text changed (`None` = not edited, read from the file).
    Cell {
        row: Id,
        col: Id,
        before: Option<Box<str>>,
        after: Option<Box<str>>,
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
    base: Option<CsvSheet>,
    rows: Order,
    cols: Order,
    cells: FxHashMap<(Id, Id), Box<str>>,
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
        let sheet = CsvSheet::new(table);
        let size = sheet.size();
        Self {
            base: Some(sheet),
            rows: Order::identity(size.rows),
            cols: Order::identity(size.cols),
            ..Self::empty()
        }
    }

    /// An empty document (a new file).
    pub fn empty() -> Self {
        Self {
            base: None,
            rows: Order::default(),
            cols: Order::default(),
            cells: FxHashMap::default(),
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
        self.base.as_ref().is_none_or(CsvSheet::has_summary)
    }

    /// The file underneath, if any.
    pub fn table(&self) -> Option<&Arc<CsvTable>> {
        self.base.as_ref().map(CsvSheet::table)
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

    /// The cell's text, appended to `out`.
    pub fn cell_text(&self, row: Row, col: Col, out: &mut String) {
        let Some((r, c)) = self.locate(row, col) else {
            return;
        };
        if let Some(text) = self.cells.get(&(r, c)) {
            out.push_str(text);
        } else if let (Some(base), true) = (&self.base, r < FIRST_ADDED && c < FIRST_ADDED) {
            base.write_raw_text(Row(base_index(r)), Col(base_index(c)), out);
        }
    }

    /// Copies the texts of a rectangle of cells.
    pub fn block(&self, rows: Range<u32>, cols: Range<u32>) -> Block {
        let mut text = String::new();
        rows.map(|r| {
            cols.clone()
                .map(|c| {
                    text.clear();
                    self.cell_text(Row(r), Col(c), &mut text);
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

    /// Sets the text of a cell, growing the sheet if it is past the end.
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
        self.ensure_size(row.0 + 1, col.0 + 1);
        let (r, c) = self.locate(row, col).expect("sheet grown to fit");
        let before = self.cells.get(&(r, c)).cloned();
        self.record(Op::Cell {
            row: r,
            col: c,
            before,
            after: Some(text.into()),
        });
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
            }
            Op::Cols { at, runs, insert } => {
                if *insert == forward {
                    self.cols.insert(*at, runs);
                } else {
                    let len = runs.iter().map(|r| r.len).sum::<u32>();
                    self.cols.remove(*at..*at + len);
                }
            }
        }
    }

    fn set_override(&mut self, row: Id, col: Id, had: bool, text: Option<Box<str>>) {
        let has = text.is_some();
        match text {
            Some(t) => self.cells.insert((row, col), t),
            None => self.cells.remove(&(row, col)),
        };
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
        Snapshot::new(
            self.table().cloned(),
            self.rows.clone(),
            self.cols.clone(),
            self.cells.clone(),
            self.edited_rows.clone(),
        )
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
        if let Some(text) = self.cells.get(&(r, c)) {
            let start = out.len();
            out.extend(text.chars().map(|ch| match ch {
                '\n' => '↵',
                '\r' => ' ',
                ch => ch,
            }));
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
        if let Some(text) = self.cells.get(&(r, c)) {
            return text.is_empty();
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
        if !self.rows.is_identity() || c >= FIRST_ADDED || self.edited_cols.contains_key(&c) {
            return row;
        }
        base.same_emptiness_until(row, Col(base_index(c)), direction)
    }
}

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
