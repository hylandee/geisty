//! Undo history kept between sessions, like vim's undo files.
//!
//! The history is written when a file is saved, next to nothing else: the
//! app keeps it in its own folder, keyed by the file's path, with the saved
//! file's content hash. Opening the file again restores the history only if
//! the file is exactly as saved.
//!
//! The history refers to rows and columns by id, and ids are positions in
//! the file as opened. After a save the file is different, so the history is
//! **rebased** onto the file as saved: a row or column that is in the sheet
//! gets its saved position as its id, and one that isn't (deleted, or only
//! in another branch) gets a fresh id above all of those. Anything the old
//! history read from the old file is made explicit:
//!
//! - an edit that went back to "the file's text" stores that text;
//! - the cells of deleted rows and columns are stored, so that undoing the
//!   delete brings them back (at most [`MAX_DETACHED`] cells; past that the
//!   history isn't kept);
//! - a CSV keeps only the values of formulas, so their formulas are stored
//!   and put back on opening: the sheet is then exactly the state the
//!   history describes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::base::BaseData;
use super::calc::CellEdit;
use super::order::{FIRST_ADDED, Id, Order, Run};
use super::undo::UndoTree;
use super::{Change, Document, Op, base_index};
use crate::coord::{Cursor, GridSize};
use crate::formula::bind::{Formula, Node, Ref};
use crate::formula::{BinOp, ErrorKind, Function, Pin, UnOp, Value};
use crate::sheet::CellSource;

const MAGIC: [u8; 8] = *b"\x89gundo\n\0";
const VERSION: u32 = 1;

/// Most cells of deleted rows and columns an undo file stores.
pub const MAX_DETACHED: usize = 1_000_000;

/// Deepest formula an undo file may hold (guards against damaged files).
const MAX_DEPTH: u32 = 1000;

/// Identifies a file's exact contents: its xxh3 hash and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    /// xxh3 of the bytes.
    pub hash: u64,
    /// Length in bytes.
    pub len: u64,
}

impl FileId {
    /// The id of `bytes`.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self {
            hash: twox_hash::XxHash3_64::oneshot(bytes),
            len: bytes.len() as u64,
        }
    }

    /// The id of the file at `path`, read through a memory map.
    pub fn of_file(path: &Path) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() == 0 {
            return Ok(Self::of_bytes(&[]));
        }
        // SAFETY: read-only map, read once to hash. A concurrent change to
        // the file gives a hash that won't match, so the history is dropped.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Self::of_bytes(&map))
    }
}

/// Why a history couldn't be kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotKept {
    /// Deleted rows and columns hold more than [`MAX_DETACHED`] cells.
    TooBig,
    /// The file is a CSV and the sheet has column formulas: CSV keeps only
    /// their values, not the cells they hide, which undoing them would show.
    ColumnFormulas,
    /// The undo file couldn't be written.
    Io(io::ErrorKind),
}

impl std::fmt::Display for NotKept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TooBig => "deleted rows and columns are too big to keep",
            Self::ColumnFormulas => "CSV can't keep what column formulas hide",
            Self::Io(kind) => return write!(f, "can't write the undo file: {kind}"),
        })
    }
}

/// Where the history of the file at `path` is kept, in the folder `dir`:
/// named by a hash of the file's full path.
pub fn undo_file(dir: &Path, path: &Path) -> PathBuf {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let hash = twox_hash::XxHash3_64::oneshot(full.as_os_str().as_encoded_bytes());
    dir.join(format!("{hash:016x}.undo"))
}

/// Writes the history of the file just saved at `path` (a `.geisty` file
/// if `native`) into `dir`. Replaces the old history atomically.
pub fn keep_history(
    dir: &Path,
    path: &Path,
    parts: &HistoryParts,
    native: bool,
) -> Result<(), NotKept> {
    let io = |e: io::Error| NotKept::Io(e.kind());
    let target = undo_file(dir, path);
    let file = FileId::of_file(path).map_err(io)?;
    let bytes = match parts.encode(file, native) {
        Ok(bytes) => bytes,
        Err(why) => {
            // The old history is for the old contents: don't leave it about.
            let _ = std::fs::remove_file(&target);
            return Err(why);
        }
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    let temp = target.with_extension("undo.tmp");
    std::fs::write(&temp, bytes).map_err(io)?;
    std::fs::rename(&temp, &target).map_err(io)
}

/// The history kept in `dir` for the file at `path`, if there is one and
/// the file is exactly as it was saved with it.
pub fn find_history(dir: &Path, path: &Path) -> Option<History> {
    let bytes = std::fs::read(undo_file(dir, path)).ok()?;
    History::decode(&bytes, FileId::of_file(path).ok()?)
}

/// A copy of what the history needs, to encode on the saving thread.
#[derive(Debug, Clone)]
pub struct HistoryParts {
    tree: UndoTree<Change>,
    cells: FxHashMap<(Id, Id), CellEdit>,
    rows: Order,
    cols: Order,
    base: Option<BaseData>,
    col_formulas: bool,
}

/// An edit at a (row id, column id).
type Placed = ((Id, Id), CellEdit);

/// A history read from an undo file, ready for [`Document::restore_history`].
#[derive(Debug)]
pub struct History {
    tree: UndoTree<Change>,
    detached: Vec<Placed>,
    next_id: Id,
    size: GridSize,
}

impl Document {
    /// Whether there is any history to keep.
    pub fn has_history(&self) -> bool {
        self.undo.newest() != 0
    }

    /// What saving the undo history needs.
    pub fn history_parts(&self) -> HistoryParts {
        HistoryParts {
            tree: self.undo.clone(),
            cells: self.cells.clone(),
            rows: self.rows.clone(),
            cols: self.cols.clone(),
            base: self.base.as_ref().map(super::base::Base::data),
            col_formulas: !self.col_formulas.is_empty(),
        }
    }

    /// Takes a history saved with this file, if nothing has been edited yet
    /// and the sheet is the size it was saved at. Returns whether it did.
    pub fn restore_history(&mut self, history: History) -> bool {
        if self.undo.newest() != 0 || self.pending.is_some() || self.size() != history.size {
            return false;
        }
        self.undo = history.tree;
        self.saved_at = self.undo.current();
        for ((r, c), edit) in history.detached {
            let had = self.cells.contains_key(&(r, c));
            self.set_override(r, c, had, Some(edit));
        }
        self.next_id = self.next_id.max(history.next_id);
        true
    }
}

impl HistoryParts {
    /// Encodes the history, rebased onto the file as saved (`file`), which
    /// is a CSV or (`native`) a `.geisty` file.
    pub fn encode(&self, file: FileId, native: bool) -> Result<Vec<u8>, NotKept> {
        if self.col_formulas && !native {
            return Err(NotKept::ColumnFormulas);
        }
        let mut row_refs = Vec::new();
        let mut col_refs = Vec::new();
        for (_, _, change) in self.tree.parts() {
            for op in change.map_or(&[][..], |c| &c.ops) {
                op_refs(op, &mut row_refs, &mut col_refs);
            }
        }
        for (&(r, c), edit) in &self.cells {
            row_refs.push((r, 1));
            col_refs.push((c, 1));
            edit_refs(Some(edit), &mut row_refs, &mut col_refs);
        }
        let mut fresh = FIRST_ADDED;
        let rows = IdMap::new(&self.rows, row_refs, &mut fresh);
        let cols = IdMap::new(&self.cols, col_refs, &mut fresh);
        let detached = self.detached(&rows, &cols, native)?;
        let maps = Maps {
            rows: &rows,
            cols: &cols,
        };

        let mut body = Enc::default();
        body.u64(fresh);
        body.count(self.tree.current());
        let parts: Vec<_> = self.tree.parts().collect();
        body.count(parts.len());
        for (parent, redo, change) in parts {
            body.count(parent);
            body.u64(redo.map_or(u64::MAX, |r| r as u64));
            if let Some(change) = change {
                body.u32(change.cursor.row.0);
                body.u32(change.cursor.col.0);
                body.count(change.ops.len());
                for op in &change.ops {
                    self.encode_op(op, &maps, &mut body);
                }
            }
        }
        body.count(detached.len());
        for ((r, c), edit) in &detached {
            body.u64(*r);
            body.u64(*c);
            encode_edit(Some(edit), &mut body);
        }

        let mut out = Enc::default();
        out.0.extend_from_slice(&MAGIC);
        out.u32(VERSION);
        out.u64(file.hash);
        out.u64(file.len);
        out.u32(self.rows.len());
        out.u32(self.cols.len());
        let packed = zstd::bulk::compress(&body.0, 3).map_err(|_| NotKept::TooBig)?;
        out.0.extend_from_slice(&packed);
        Ok(out.0)
    }

    /// The text a cell had in the file as opened, with no edit.
    fn base_text(&self, r: Id, c: Id) -> String {
        let mut text = String::new();
        if let Some(base) = &self.base
            && r < FIRST_ADDED
            && c < FIRST_ADDED
        {
            base.field_text(base_index(r), base_index(c), &mut Vec::new(), &mut text);
        }
        text
    }

    /// Edits the saved file doesn't hold, by new id: the cells of rows and
    /// columns not in the sheet now (their edits, or the file's text where
    /// they have none), and for a CSV the formula cells.
    fn detached(&self, rows: &IdMap, cols: &IdMap, native: bool) -> Result<Vec<Placed>, NotKept> {
        let maps = Maps { rows, cols };
        let mut out: Vec<Placed> = self
            .cells
            .iter()
            .filter(|((r, c), edit)| {
                !rows.is_alive(*r)
                    || !cols.is_alive(*c)
                    || (!native && matches!(edit, CellEdit::Formula(_)))
            })
            .filter_map(|(&(r, c), edit)| {
                Some(((rows.get(r)?, cols.get(c)?), map_edit(edit, &maps)))
            })
            .collect();
        if self.base.is_none() {
            return Ok(out);
        }
        // Base ids as ranges: deleted ones, and all of them.
        let ranges = |m: &IdMap, dead_only: bool| -> Vec<std::ops::Range<Id>> {
            m.pieces
                .iter()
                .filter(|p| p.old < FIRST_ADDED && !(dead_only && p.alive))
                .map(|p| p.old..p.old + p.len)
                .collect()
        };
        let count = |r: &[std::ops::Range<Id>]| r.iter().map(|r| r.end - r.start).sum::<u64>();
        let (dead_rows, dead_cols) = (ranges(rows, true), ranges(cols, true));
        let (all_rows, all_cols) = (ranges(rows, false), ranges(cols, false));
        let total = count(&dead_rows).saturating_mul(count(&all_cols))
            + count(&all_rows).saturating_mul(count(&dead_cols));
        if total > MAX_DETACHED as u64 {
            return Err(NotKept::TooBig);
        }
        let mut add = |r: Id, c: Id| {
            if self.cells.contains_key(&(r, c)) {
                return;
            }
            let text = self.base_text(r, c);
            if let (false, Some(nr), Some(nc)) = (text.is_empty(), rows.get(r), cols.get(c)) {
                out.push(((nr, nc), CellEdit::Text(text.into())));
            }
        };
        for r in dead_rows.iter().cloned().flatten() {
            for c in all_cols.iter().cloned().flatten() {
                add(r, c);
            }
        }
        if !dead_cols.is_empty() {
            for r in all_rows
                .iter()
                .cloned()
                .flatten()
                .filter(|&r| rows.is_alive(r))
            {
                for c in dead_cols.iter().cloned().flatten() {
                    add(r, c);
                }
            }
        }
        Ok(out)
    }

    fn encode_op(&self, op: &Op, maps: &Maps<'_>, out: &mut Enc) {
        match op {
            Op::Cell {
                row,
                col,
                before,
                after,
            } => {
                out.u8(0);
                out.u64(maps.rows.get(*row).unwrap_or(*row));
                out.u64(maps.cols.get(*col).unwrap_or(*col));
                for edit in [before, after] {
                    let edit = edit.as_ref().map_or_else(
                        || CellEdit::Text(self.base_text(*row, *col).into()),
                        |e| map_edit(e, maps),
                    );
                    encode_edit(Some(&edit), out);
                }
            }
            Op::ColFormula { col, before, after } => {
                out.u8(1);
                out.u64(maps.cols.get(*col).unwrap_or(*col));
                for f in [before, after] {
                    match f {
                        Some(f) => {
                            out.u8(1);
                            encode_formula(&map_formula(f, maps), out);
                        }
                        None => out.u8(0),
                    }
                }
            }
            Op::Rows { at, runs, insert } | Op::Cols { at, runs, insert } => {
                let rows = matches!(op, Op::Rows { .. });
                out.u8(if rows { 2 } else { 3 });
                out.u32(*at);
                out.u8(u8::from(*insert));
                let map = if rows { maps.rows } else { maps.cols };
                let mapped: Vec<Run> = runs.iter().flat_map(|r| map.runs(*r)).collect();
                out.count(mapped.len());
                for run in mapped {
                    out.u64(run.first);
                    out.u32(run.len);
                }
            }
        }
    }
}

impl History {
    /// Reads an undo file. `None` if it is damaged, of another version, or
    /// for different file contents than `file`.
    pub fn decode(bytes: &[u8], file: FileId) -> Option<Self> {
        let mut head = Dec(bytes);
        if head.take(8)? != MAGIC || head.u32()? != VERSION {
            return None;
        }
        if head.u64()? != file.hash || head.u64()? != file.len {
            return None;
        }
        let size = GridSize {
            rows: head.u32()?,
            cols: head.u32()?,
        };
        let body = zstd::bulk::decompress(head.0, 1 << 30).ok()?;
        let mut d = Dec(&body);
        let next_id = d.u64()?;
        let current = d.count()?;
        let n = d.count()?;
        let mut parts = Vec::with_capacity(n.min(1 << 20));
        for i in 0..n {
            let parent = d.count()?;
            let redo = match d.u64()? {
                u64::MAX => None,
                r => Some(usize::try_from(r).ok()?),
            };
            let change = if i == 0 {
                None
            } else {
                let cursor = Cursor::new(d.u32()?, d.u32()?);
                let ops = (0..d.count()?)
                    .map(|_| decode_op(&mut d))
                    .collect::<Option<_>>()?;
                Some(Change { ops, cursor })
            };
            parts.push((parent, redo, change));
        }
        let tree = UndoTree::from_parts(parts, current)?;
        let detached = (0..d.count()?)
            .map(|_| {
                let key = (d.u64()?, d.u64()?);
                Some((key, decode_edit(&mut d)??))
            })
            .collect::<Option<_>>()?;
        d.0.is_empty().then_some(Self {
            tree,
            detached,
            next_id,
            size,
        })
    }
}

// ----- Rebasing ids -----

/// Consecutive old ids `old..old + len`, now `new..new + len`.
#[derive(Clone, Copy, Debug)]
struct Piece {
    old: Id,
    len: u64,
    new: Id,
    alive: bool,
}

/// Old ids to new ones, as pieces sorted by old id.
#[derive(Debug)]
struct IdMap {
    pieces: Vec<Piece>,
}

impl IdMap {
    /// Ids in `alive` (the sheet as saved) become their positions; the other
    /// ids in `refs` get fresh ids from `fresh` up.
    fn new(alive: &Order, mut refs: Vec<(Id, u64)>, fresh: &mut Id) -> Self {
        let mut pieces: Vec<Piece> = Vec::new();
        let mut pos: Id = 0;
        for run in alive.runs() {
            pieces.push(Piece {
                old: run.first,
                len: u64::from(run.len),
                new: pos,
                alive: true,
            });
            pos += u64::from(run.len);
        }
        pieces.sort_unstable_by_key(|p| p.old);
        refs.sort_unstable();
        let mut dead: Vec<Piece> = Vec::new();
        let mut covered_to: Id = 0;
        for (first, len) in refs {
            let end = first + len;
            let mut at = first.max(covered_to);
            while at < end {
                // The first alive piece that ends after `at`.
                let k = pieces.partition_point(|p| p.old + p.len <= at);
                match pieces.get(k) {
                    Some(p) if p.old <= at => at = (p.old + p.len).min(end),
                    next => {
                        let gap_end = next.map_or(end, |p| p.old.min(end));
                        dead.push(Piece {
                            old: at,
                            len: gap_end - at,
                            new: *fresh,
                            alive: false,
                        });
                        *fresh += gap_end - at;
                        at = gap_end;
                    }
                }
            }
            covered_to = covered_to.max(end);
        }
        pieces.extend(dead);
        pieces.sort_unstable_by_key(|p| p.old);
        Self { pieces }
    }

    fn piece(&self, id: Id) -> Option<&Piece> {
        let k = self.pieces.partition_point(|p| p.old + p.len <= id);
        self.pieces.get(k).filter(|p| p.old <= id)
    }

    fn get(&self, id: Id) -> Option<Id> {
        self.piece(id).map(|p| p.new + (id - p.old))
    }

    fn is_alive(&self, id: Id) -> bool {
        self.piece(id).is_some_and(|p| p.alive)
    }

    /// A run of old ids as runs of new ones.
    fn runs(&self, run: Run) -> Vec<Run> {
        let mut out: Vec<Run> = Vec::new();
        let end = run.first + u64::from(run.len);
        let mut at = run.first;
        while at < end {
            let Some(p) = self.piece(at) else { break };
            let stop = (p.old + p.len).min(end);
            let first = p.new + (at - p.old);
            let len = u32::try_from(stop - at).unwrap_or(u32::MAX);
            match out.last_mut() {
                Some(last) if last.first + u64::from(last.len) == first => last.len += len,
                _ => out.push(Run { first, len }),
            }
            at = stop;
        }
        out
    }
}

struct Maps<'a> {
    rows: &'a IdMap,
    cols: &'a IdMap,
}

fn op_refs(op: &Op, rows: &mut Vec<(Id, u64)>, cols: &mut Vec<(Id, u64)>) {
    match op {
        Op::Cell {
            row,
            col,
            before,
            after,
        } => {
            rows.push((*row, 1));
            cols.push((*col, 1));
            edit_refs(before.as_ref(), rows, cols);
            edit_refs(after.as_ref(), rows, cols);
        }
        Op::ColFormula { col, before, after } => {
            cols.push((*col, 1));
            for f in [before, after].into_iter().flatten() {
                node_refs(&f.node, rows, cols);
            }
        }
        Op::Rows { runs, .. } => rows.extend(runs.iter().map(|r| (r.first, u64::from(r.len)))),
        Op::Cols { runs, .. } => cols.extend(runs.iter().map(|r| (r.first, u64::from(r.len)))),
    }
}

fn edit_refs(edit: Option<&CellEdit>, rows: &mut Vec<(Id, u64)>, cols: &mut Vec<(Id, u64)>) {
    if let Some(CellEdit::Formula(f)) = edit {
        node_refs(&f.node, rows, cols);
    }
}

fn node_refs(node: &Node, rows: &mut Vec<(Id, u64)>, cols: &mut Vec<(Id, u64)>) {
    let push = |r: &Ref, out: &mut Vec<(Id, u64)>| {
        if let Ref::Id(id) = r {
            out.push((*id, 1));
        }
    };
    match node {
        Node::Cell(r, c, _) => {
            push(r, rows);
            push(c, cols);
        }
        Node::Range(r0, r1, c0, c1, _) => {
            push(r0, rows);
            push(r1, rows);
            push(c0, cols);
            push(c1, cols);
        }
        Node::Column(c) => cols.push((*c, 1)),
        Node::Unary(_, a) => node_refs(a, rows, cols),
        Node::Binary(_, a, b) => {
            node_refs(a, rows, cols);
            node_refs(b, rows, cols);
        }
        Node::Call(_, args) => args.iter().for_each(|a| node_refs(a, rows, cols)),
        Node::Lit(_) | Node::Unknown(_) => {}
    }
}

fn map_edit(edit: &CellEdit, maps: &Maps<'_>) -> CellEdit {
    match edit {
        CellEdit::Text(t) => CellEdit::Text(t.clone()),
        CellEdit::Formula(f) => CellEdit::Formula(Arc::new(map_formula(f, maps))),
    }
}

fn map_formula(f: &Formula, maps: &Maps<'_>) -> Formula {
    Formula::from_parts(map_node(&f.node, maps), f.source.clone())
}

fn map_node(node: &Node, maps: &Maps<'_>) -> Node {
    let row = |r: &Ref| match r {
        Ref::Id(id) => Ref::Id(maps.rows.get(*id).unwrap_or(*id)),
        Ref::Past(p) => Ref::Past(*p),
    };
    let col = |c: &Ref| match c {
        Ref::Id(id) => Ref::Id(maps.cols.get(*id).unwrap_or(*id)),
        Ref::Past(p) => Ref::Past(*p),
    };
    match node {
        Node::Cell(r, c, pin) => Node::Cell(row(r), col(c), *pin),
        Node::Range(r0, r1, c0, c1, pins) => Node::Range(row(r0), row(r1), col(c0), col(c1), *pins),
        Node::Column(c) => Node::Column(maps.cols.get(*c).unwrap_or(*c)),
        Node::Unary(op, a) => Node::Unary(*op, Box::new(map_node(a, maps))),
        Node::Binary(op, a, b) => Node::Binary(
            *op,
            Box::new(map_node(a, maps)),
            Box::new(map_node(b, maps)),
        ),
        Node::Call(f, args) => Node::Call(*f, args.iter().map(|a| map_node(a, maps)).collect()),
        Node::Lit(_) | Node::Unknown(_) => node.clone(),
    }
}

// ----- Encoding -----

#[derive(Default)]
struct Enc(Vec<u8>);

impl Enc {
    fn u8(&mut self, x: u8) {
        self.0.push(x);
    }

    fn u32(&mut self, x: u32) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }

    fn u64(&mut self, x: u64) {
        self.0.extend_from_slice(&x.to_le_bytes());
    }

    fn count(&mut self, n: usize) {
        self.u64(n as u64);
    }

    fn text(&mut self, s: &str) {
        self.count(s.len());
        self.0.extend_from_slice(s.as_bytes());
    }
}

struct Dec<'a>(&'a [u8]);

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn count(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }

    fn text(&mut self) -> Option<&'a str> {
        let n = self.count()?;
        std::str::from_utf8(self.take(n)?).ok()
    }
}

fn encode_edit(edit: Option<&CellEdit>, out: &mut Enc) {
    match edit {
        None => out.u8(0),
        Some(CellEdit::Text(t)) => {
            out.u8(1);
            out.text(t);
        }
        Some(CellEdit::Formula(f)) => {
            out.u8(2);
            encode_formula(f, out);
        }
    }
}

/// `Some(None)` for no edit; `None` if damaged.
#[expect(
    clippy::option_option,
    reason = "the outer option is the damaged file, the inner one no edit"
)]
fn decode_edit(d: &mut Dec<'_>) -> Option<Option<CellEdit>> {
    Some(match d.u8()? {
        0 => None,
        1 => Some(CellEdit::Text(d.text()?.into())),
        2 => Some(CellEdit::Formula(Arc::new(decode_formula(d)?))),
        _ => return None,
    })
}

fn decode_op(d: &mut Dec<'_>) -> Option<Op> {
    Some(match d.u8()? {
        0 => Op::Cell {
            row: d.u64()?,
            col: d.u64()?,
            before: decode_edit(d)?,
            after: decode_edit(d)?,
        },
        1 => {
            let col = d.u64()?;
            let mut formula = || -> Option<Option<Arc<Formula>>> {
                Some(match d.u8()? {
                    0 => None,
                    1 => Some(Arc::new(decode_formula(d)?)),
                    _ => return None,
                })
            };
            let before = formula()?;
            let after = formula()?;
            Op::ColFormula { col, before, after }
        }
        kind @ (2 | 3) => {
            let at = d.u32()?;
            let insert = d.u8()? != 0;
            let n = d.count()?;
            let runs = (0..n)
                .map(|_| {
                    Some(Run {
                        first: d.u64()?,
                        len: d.u32()?,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            if kind == 2 {
                Op::Rows { at, runs, insert }
            } else {
                Op::Cols { at, runs, insert }
            }
        }
        _ => return None,
    })
}

fn encode_formula(f: &Formula, out: &mut Enc) {
    if let Some(source) = &f.source {
        out.u8(1);
        out.text(source);
    } else {
        out.u8(0);
        encode_node(&f.node, out);
    }
}

fn decode_formula(d: &mut Dec<'_>) -> Option<Formula> {
    match d.u8()? {
        1 => Some(Formula::from_parts(
            Node::Lit(Value::Empty),
            Some(d.text()?.into()),
        )),
        0 => Some(Formula::from_parts(decode_node(d, 0)?, None)),
        _ => None,
    }
}

fn encode_ref(r: &Ref, out: &mut Enc) {
    match r {
        Ref::Id(id) => {
            out.u8(0);
            out.u64(*id);
        }
        Ref::Past(p) => {
            out.u8(1);
            out.u32(*p);
        }
    }
}

fn decode_ref(d: &mut Dec<'_>) -> Option<Ref> {
    match d.u8()? {
        0 => Some(Ref::Id(d.u64()?)),
        1 => Some(Ref::Past(d.u32()?)),
        _ => None,
    }
}

fn encode_pin(p: Pin, out: &mut Enc) {
    out.u8(u8::from(p.row) | (u8::from(p.col) << 1));
}

fn decode_pin(d: &mut Dec<'_>) -> Option<Pin> {
    let b = d.u8()?;
    Some(Pin {
        row: b & 1 != 0,
        col: b & 2 != 0,
    })
}

const BIN_OPS: [BinOp; 14] = [
    BinOp::Add,
    BinOp::Sub,
    BinOp::Mul,
    BinOp::Div,
    BinOp::Rem,
    BinOp::Concat,
    BinOp::Eq,
    BinOp::Ne,
    BinOp::Lt,
    BinOp::Le,
    BinOp::Gt,
    BinOp::Ge,
    BinOp::And,
    BinOp::Or,
];

fn encode_node(node: &Node, out: &mut Enc) {
    match node {
        Node::Lit(v) => {
            out.u8(0);
            match v {
                Value::Empty => out.u8(0),
                Value::Number(x) => {
                    out.u8(1);
                    out.u64(x.to_bits());
                }
                Value::Text(t) => {
                    out.u8(2);
                    out.text(t);
                }
                Value::Bool(b) => {
                    out.u8(3);
                    out.u8(u8::from(*b));
                }
                Value::Error(e) => {
                    out.u8(4);
                    out.text(e.as_str());
                }
            }
        }
        Node::Cell(r, c, pin) => {
            out.u8(1);
            encode_ref(r, out);
            encode_ref(c, out);
            encode_pin(*pin, out);
        }
        Node::Range(r0, r1, c0, c1, [p0, p1]) => {
            out.u8(2);
            for r in [r0, r1, c0, c1] {
                encode_ref(r, out);
            }
            encode_pin(*p0, out);
            encode_pin(*p1, out);
        }
        Node::Column(c) => {
            out.u8(3);
            out.u64(*c);
        }
        Node::Unknown(name) => {
            out.u8(4);
            out.text(name);
        }
        Node::Unary(op, a) => {
            out.u8(5);
            out.text(match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
            });
            encode_node(a, out);
        }
        Node::Binary(op, a, b) => {
            out.u8(6);
            out.text(op.symbol());
            encode_node(a, out);
            encode_node(b, out);
        }
        Node::Call(f, args) => {
            out.u8(7);
            out.text(f.name());
            out.count(args.len());
            for a in args {
                encode_node(a, out);
            }
        }
    }
}

fn decode_node(d: &mut Dec<'_>, depth: u32) -> Option<Node> {
    if depth > MAX_DEPTH {
        return None;
    }
    let sub = |d: &mut Dec<'_>| decode_node(d, depth + 1).map(Box::new);
    Some(match d.u8()? {
        0 => Node::Lit(match d.u8()? {
            0 => Value::Empty,
            1 => Value::Number(f64::from_bits(d.u64()?)),
            2 => Value::text(d.text()?),
            3 => Value::Bool(d.u8()? != 0),
            4 => Value::Error(ErrorKind::from_name(d.text()?)?),
            _ => return None,
        }),
        1 => Node::Cell(decode_ref(d)?, decode_ref(d)?, decode_pin(d)?),
        2 => Node::Range(
            decode_ref(d)?,
            decode_ref(d)?,
            decode_ref(d)?,
            decode_ref(d)?,
            [decode_pin(d)?, decode_pin(d)?],
        ),
        3 => Node::Column(d.u64()?),
        4 => Node::Unknown(d.text()?.into()),
        5 => {
            let op = match d.text()? {
                "-" => UnOp::Neg,
                "!" => UnOp::Not,
                _ => return None,
            };
            Node::Unary(op, sub(d)?)
        }
        6 => {
            let symbol = d.text()?;
            let op = *BIN_OPS.iter().find(|o| o.symbol() == symbol)?;
            Node::Binary(op, sub(d)?, sub(d)?)
        }
        7 => {
            let f = Function::lookup(d.text()?)?;
            let n = d.count()?;
            let args = (0..n)
                .map(|_| decode_node(d, depth + 1))
                .collect::<Option<Vec<_>>>()?;
            Node::Call(f, args)
        }
        _ => return None,
    })
}
