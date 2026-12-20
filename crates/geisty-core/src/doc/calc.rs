//! Formulas in a document, and recalculation.
//!
//! The document keeps formulas (cell formulas among its edited cells, column
//! formulas per column) and their last computed [`Results`]. Edits record
//! what they touched in [`Dirty`]. Recalculation is a [`RecalcJob`]: a copy of
//! everything formulas read, run on another thread, so the main thread never
//! waits for it; the document takes the results back when it finishes.
//!
//! A job only recomputes what an edit can have changed:
//! - Formulas form a graph (a cell formula is one node, a column formula is
//!   one node), evaluated in dependency order; a cycle makes `#CYCLE`.
//! - A cell formula is recomputed when a cell it reads changed.
//! - A column formula is recomputed only in the rows whose inputs changed
//!   (the 4096-row chunk holding them), unless it reads cells outside its own
//!   row (`sum(price)`, `B1`), which changes every row.
//!
//! The file's columns that formulas read in bulk are parsed once into
//! [`Chunk`]s of numbers and kept (the file never changes underneath); edits
//! are laid over them when read.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::base_index;
use super::order::{FIRST_ADDED, Id, Order};
use crate::coord::Row;
use crate::csv::{CsvTable, FieldSpan};
use crate::formula::bind::{Formula, Layout, Node, Ref};
use crate::formula::eval::{self, Sheet};
use crate::formula::func::Agg;
use crate::formula::value::{CHUNK_ROWS, Chunk, ErrorKind, Value, ValueRef};

/// An edited cell: text as typed, or a formula.
#[derive(Clone, Debug)]
pub(crate) enum CellEdit {
    Text(Box<str>),
    Formula(Arc<Formula>),
}

/// A column formula's values: one chunk per 4096 of the file's rows (by
/// file position, so moving rows doesn't move values), plus rows added in
/// the editor. `None` is a chunk not computed yet.
#[derive(Clone, Debug, Default)]
pub(crate) struct ColumnValues {
    base: Vec<Option<Arc<Chunk>>>,
    added: FxHashMap<Id, Value>,
}

impl ColumnValues {
    /// The value in row `row`; `None` if not computed yet.
    pub(crate) fn get(&self, row: Id) -> Option<ValueRef<'_>> {
        if row >= FIRST_ADDED {
            return self.added.get(&row).map(Value::as_ref);
        }
        let i = base_index(row) as usize;
        self.base
            .get(i / CHUNK_ROWS)?
            .as_ref()
            .map(|c| c.get(i % CHUNK_ROWS))
    }
}

/// Computed values of every formula.
#[derive(Clone, Debug, Default)]
pub(crate) struct Results {
    pub(crate) cells: FxHashMap<(Id, Id), Value>,
    pub(crate) columns: FxHashMap<Id, Arc<ColumnValues>>,
    /// Column formulas last found in a cycle, to recompute when it's broken.
    cyclic_cols: FxHashSet<Id>,
}

/// What changed since the last recalculation.
#[derive(Clone, Debug, Default)]
pub(crate) struct Dirty {
    /// Cells whose text or formula changed.
    pub(crate) cells: Vec<(Id, Id)>,
    /// Columns whose every value changed (a column formula set or removed).
    pub(crate) cols: Vec<Id>,
    /// Rows or columns were inserted or removed, so areas may cover other
    /// cells now.
    pub(crate) rows: bool,
    /// Anything may have changed (columns moved, header toggled).
    pub(crate) all: bool,
}

impl Dirty {
    pub(crate) fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.cols.is_empty() && !self.rows && !self.all
    }
}

/// One of the file's columns parsed into chunks, by file position.
pub(crate) type BaseColumn = Vec<Arc<Chunk>>;

/// Everything formulas read: a copy of the document's contents.
#[derive(Clone, Debug)]
pub(crate) struct Inputs {
    pub(crate) table: Option<Arc<CsvTable>>,
    pub(crate) rows: Order,
    pub(crate) cols: Order,
    pub(crate) header: bool,
    pub(crate) cells: FxHashMap<(Id, Id), CellEdit>,
    pub(crate) col_formulas: FxHashMap<Id, Arc<Formula>>,
}

/// A recalculation to run on another thread: see the module docs.
#[derive(Debug)]
pub struct RecalcJob {
    inputs: Inputs,
    results: Results,
    base: FxHashMap<u32, Arc<BaseColumn>>,
    dirty: Dirty,
}

/// A finished recalculation, for [`super::Document::finish_recalc`].
#[derive(Debug)]
pub struct RecalcDone {
    pub(crate) results: Results,
    pub(crate) base: FxHashMap<u32, Arc<BaseColumn>>,
    /// How long it took.
    pub elapsed: Duration,
}

/// Rows with edited cells, per column, sorted.
fn edited_rows_by_col(inputs: &Inputs) -> FxHashMap<Id, Vec<Id>> {
    let mut by_col: FxHashMap<Id, Vec<Id>> = FxHashMap::default();
    for &(r, c) in inputs.cells.keys() {
        by_col.entry(c).or_default().push(r);
    }
    for rows in by_col.values_mut() {
        rows.sort_unstable();
    }
    by_col
}

impl RecalcJob {
    pub(crate) fn new(
        inputs: Inputs,
        results: Results,
        base: FxHashMap<u32, Arc<BaseColumn>>,
        dirty: Dirty,
    ) -> Self {
        Self {
            inputs,
            results,
            base,
            dirty,
        }
    }

    /// Recalculates. Runs in the calling thread and uses the rayon pool for
    /// column formulas over many rows.
    pub fn run(self) -> RecalcDone {
        let started = Instant::now();
        let Self {
            inputs,
            mut results,
            mut base,
            dirty,
        } = self;
        results
            .cells
            .retain(|key, _| matches!(inputs.cells.get(key), Some(CellEdit::Formula(_))));
        results
            .columns
            .retain(|col, _| inputs.col_formulas.contains_key(col));
        let was_cyclic = std::mem::take(&mut results.cyclic_cols);
        let graph = Graph::new(&inputs);
        load_base_columns(&inputs, &graph, &mut base);
        let edited_by_col = edited_rows_by_col(&inputs);
        let mut changes = Changes::new(&dirty);
        for &k in &graph.order {
            let node = &graph.nodes[k];
            let ctx = Ctx {
                inp: &inputs,
                results: &results,
                base: &base,
                edited_by_col: &edited_by_col,
                header_row: inputs.header.then(|| inputs.rows.get(0)).flatten(),
                own_cell: match node.key {
                    Key::Cell(r, c) => Some((r, c)),
                    Key::Col(_) => None,
                },
            };
            let cyclic = graph.cyclic[k];
            match node.key {
                Key::Cell(r, c) => {
                    let previous = results.cells.get(&(r, c));
                    let stale = previous.is_none_or(|v| *v == Value::Error(ErrorKind::Cycle));
                    if !(cyclic
                        || stale
                        || changes.everything()
                        || changes.cells.contains(&(r, c))
                        || changes.touches(&ctx, &node.deps, Some(r)))
                    {
                        continue;
                    }
                    let value = if cyclic {
                        Value::Error(ErrorKind::Cycle)
                    } else {
                        eval::eval(&node.formula.node, &ctx, Some(r), &node.formula.regexes)
                    };
                    if results.cells.get(&(r, c)) != Some(&value) {
                        results.cells.insert((r, c), value);
                        changes.add_cell(r, c);
                    }
                }
                Key::Col(c) => {
                    let previous = results.columns.get(&c).filter(|_| !was_cyclic.contains(&c));
                    let update = column_update(&ctx, &changes, node, previous, cyclic);
                    let Some(update) = update else { continue };
                    let previous = results.columns.get(&c).cloned().unwrap_or_default();
                    let (values, touched) = compute_column(&ctx, node, &previous, &update, cyclic);
                    results.columns.insert(c, Arc::new(values));
                    if cyclic {
                        results.cyclic_cols.insert(c);
                    }
                    match touched {
                        None => changes.add_col(c),
                        Some(rows) => rows.into_iter().for_each(|r| changes.add_cell(r, c)),
                    }
                }
            }
        }
        RecalcDone {
            results,
            base,
            elapsed: started.elapsed(),
        }
    }
}

// ----- Reading the sheet -----

/// The sheet as formulas see it during a job.
struct Ctx<'a> {
    inp: &'a Inputs,
    results: &'a Results,
    base: &'a FxHashMap<u32, Arc<BaseColumn>>,
    /// Rows with edited cells, per column, sorted.
    edited_by_col: &'a FxHashMap<Id, Vec<Id>>,
    header_row: Option<Id>,
    /// The cell whose formula is being evaluated: it reads as empty to
    /// itself, so `sum(price)` below the prices isn't a cycle.
    own_cell: Option<(Id, Id)>,
}

impl Ctx<'_> {
    fn is_formula_cell(&self, row: Id, col: Id) -> bool {
        self.inp.col_formulas.contains_key(&col) && Some(row) != self.header_row
    }

    /// The chunk of column `col` covering file rows `k * 4096..` (`n` rows),
    /// edits included.
    fn column_chunk(&self, col: Id, k: usize, n: usize) -> Cow<'_, Chunk> {
        if self.inp.col_formulas.contains_key(&col) {
            return self
                .results
                .columns
                .get(&col)
                .and_then(|v| v.base.get(k)?.as_deref())
                .map_or_else(|| Cow::Owned(Chunk::empty(n)), Cow::Borrowed);
        }
        let start = (k * CHUNK_ROWS) as u64;
        let edited = self.edited_by_col.get(&col).map_or(&[][..], |rows| {
            let a = rows.partition_point(|&r| r < start);
            let b = rows.partition_point(|&r| r < start + n as u64);
            &rows[a..b]
        });
        let base = (col < FIRST_ADDED)
            .then(|| self.base.get(&base_index(col))?.get(k))
            .flatten();
        match base {
            Some(chunk) if edited.is_empty() => Cow::Borrowed(chunk),
            None if col >= FIRST_ADDED && edited.is_empty() => Cow::Owned(Chunk::empty(n)),
            _ => {
                // Edits over the file's values, or a column not loaded: build
                // the chunk row by row.
                let mut out = Chunk::with_capacity(n);
                for i in 0..n {
                    let id = start + i as u64;
                    match base {
                        Some(chunk) if edited.binary_search(&id).is_err() => out.push(chunk.get(i)),
                        _ => out.push(self.value(id, col).as_ref()),
                    }
                }
                Cow::Owned(out)
            }
        }
    }

    /// Folds file rows `ids` (a run of ids below `FIRST_ADDED`) of `col`.
    fn fold_base(&self, ids: Range<Id>, col: Id, agg: &mut Agg) {
        let formula = self.inp.col_formulas.contains_key(&col);
        let source: Option<Vec<Option<&Chunk>>> = if formula {
            self.results
                .columns
                .get(&col)
                .map(|v| v.base.iter().map(Option::as_deref).collect())
        } else if col < FIRST_ADDED {
            self.base
                .get(&base_index(col))
                .map(|c| c.iter().map(|a| Some(&**a)).collect())
        } else {
            None
        };
        // Rows read one by one: edited cells, and the header row of a formula
        // column.
        let mut exceptions: Vec<Id> = if formula {
            Vec::new()
        } else {
            self.edited_by_col.get(&col).map_or_else(Vec::new, |rows| {
                let a = rows.partition_point(|&r| r < ids.start);
                let b = rows.partition_point(|&r| r < ids.end);
                rows[a..b].to_vec()
            })
        };
        if let Some(h) = self.header_row.filter(|h| ids.contains(h) && formula) {
            exceptions.push(h);
        }
        exceptions.sort_unstable();
        let Some(source) = source else {
            if col >= FIRST_ADDED {
                for &r in &exceptions {
                    agg.add(self.value(r, col).as_ref());
                }
            } else {
                ids.for_each(|r| agg.add(self.value(r, col).as_ref()));
            }
            return;
        };
        let mut at = ids.start;
        for &e in exceptions.iter().chain(std::iter::once(&ids.end)) {
            fold_slices(&source, at..e, agg);
            if e < ids.end {
                agg.add(self.value(e, col).as_ref());
            }
            at = e + 1;
        }
    }
}

/// Folds file rows `ids` of a column held as chunks.
fn fold_slices(chunks: &[Option<&Chunk>], ids: Range<Id>, agg: &mut Agg) {
    let mut i = usize::try_from(ids.start).unwrap_or(usize::MAX);
    let end = usize::try_from(ids.end).unwrap_or(usize::MAX);
    while i < end {
        let k = i / CHUNK_ROWS;
        let lo = i % CHUNK_ROWS;
        let hi = (end - k * CHUNK_ROWS).min(CHUNK_ROWS);
        if let Some(Some(chunk)) = chunks.get(k) {
            let hi = hi.min(chunk.len());
            agg.add_slots(chunk, &chunk.slots()[lo.min(hi)..hi]);
        }
        i = (k + 1) * CHUNK_ROWS;
    }
}

impl Layout for Ctx<'_> {
    fn row_id(&self, pos: u32) -> Option<Id> {
        self.inp.rows.get(pos)
    }
    fn col_id(&self, pos: u32) -> Option<Id> {
        self.inp.cols.get(pos)
    }
    fn row_pos(&self, id: Id) -> Option<u32> {
        self.inp.rows.position(id)
    }
    fn col_pos(&self, id: Id) -> Option<u32> {
        self.inp.cols.position(id)
    }
    fn column_named(&self, _: &str) -> Option<Id> {
        None
    }
    fn write_column_name(&self, _: Id, _: &mut String) -> bool {
        false
    }
}

impl Sheet for Ctx<'_> {
    fn value(&self, row: Id, col: Id) -> Value {
        if self.own_cell == Some((row, col)) {
            return Value::Empty;
        }
        if self.is_formula_cell(row, col) {
            return self
                .results
                .columns
                .get(&col)
                .and_then(|v| v.get(row))
                .map_or(Value::Empty, ValueRef::to_value);
        }
        match self.inp.cells.get(&(row, col)) {
            Some(CellEdit::Text(t)) => ValueRef::from_cell_text(t).to_value(),
            Some(CellEdit::Formula(_)) => self
                .results
                .cells
                .get(&(row, col))
                .cloned()
                .unwrap_or(Value::Empty),
            None => match &self.inp.table {
                Some(table) if row < FIRST_ADDED && col < FIRST_ADDED => {
                    let (r, c) = (base_index(row), base_index(col));
                    if let Some(column) = self.base.get(&c) {
                        let i = r as usize;
                        return column
                            .get(i / CHUNK_ROWS)
                            .map_or(Value::Empty, |ch| ch.get(i % CHUNK_ROWS).to_value());
                    }
                    let mut spans = Vec::new();
                    let mut text = String::new();
                    table.field_text(Row(r), c, &mut spans, &mut text);
                    ValueRef::from_cell_text(&text).to_value()
                }
                _ => Value::Empty,
            },
        }
    }

    fn rows_len(&self) -> u32 {
        self.inp.rows.len()
    }

    fn cols_len(&self) -> u32 {
        self.inp.cols.len()
    }

    fn data_start(&self) -> u32 {
        u32::from(self.inp.header)
    }

    fn fold(&self, rows: Range<u32>, col: Id, agg: &mut Agg) {
        for run in self.inp.rows.segments(rows) {
            let ids = run.first..run.first + u64::from(run.len);
            if run.first >= FIRST_ADDED {
                ids.for_each(|r| agg.add(self.value(r, col).as_ref()));
            } else {
                self.fold_base(ids, col, agg);
            }
        }
    }
}

// ----- The graph -----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Cell(Id, Id),
    Col(Id),
}

/// What a formula reads.
#[derive(Debug, Default)]
struct Deps {
    /// Single cells.
    points: Vec<(Ref, Ref)>,
    /// Rectangles: first row, last row, first column, last column.
    areas: Vec<[Ref; 4]>,
    /// Whole columns folded by area functions.
    area_cols: Vec<Id>,
    /// Columns read in the formula's own row.
    row_cols: Vec<Id>,
}

impl Deps {
    fn of(node: &Node) -> Self {
        let mut d = Self::default();
        d.collect(node);
        d
    }

    fn collect(&mut self, node: &Node) {
        match node {
            Node::Cell(r, c, _) => self.points.push((*r, *c)),
            Node::Range(a, b, c, e, _) => self.areas.push([*a, *b, *c, *e]),
            Node::Column(c) => self.row_cols.push(*c),
            Node::Unary(_, a) => self.collect(a),
            Node::Binary(_, a, b) => {
                self.collect(a);
                self.collect(b);
            }
            Node::Call(f, args) => {
                for a in args {
                    match a {
                        Node::Column(c) if f.takes_areas() => self.area_cols.push(*c),
                        other => self.collect(other),
                    }
                }
            }
            Node::Lit(_) | Node::Unknown(_) => {}
        }
    }

    /// Whether the formula reads anything outside its own row.
    fn reads_outside_row(&self) -> bool {
        !(self.points.is_empty() && self.areas.is_empty() && self.area_cols.is_empty())
    }
}

struct GraphNode {
    key: Key,
    formula: Arc<Formula>,
    deps: Deps,
}

/// Formulas in dependency order.
struct Graph {
    nodes: Vec<GraphNode>,
    /// Indices into `nodes`, each after everything it reads.
    order: Vec<usize>,
    /// Whether each node is in (or depends on) a cycle.
    cyclic: Vec<bool>,
}

/// Every formula as a graph node, in a stable order.
fn graph_nodes(inp: &Inputs) -> Vec<GraphNode> {
    let mut nodes: Vec<GraphNode> = inp
        .cells
        .iter()
        .filter_map(|(&(r, c), edit)| match edit {
            CellEdit::Formula(f)
                if inp.rows.position(r).is_some() && inp.cols.position(c).is_some() =>
            {
                Some(GraphNode {
                    key: Key::Cell(r, c),
                    formula: Arc::clone(f),
                    deps: Deps::of(&f.node),
                })
            }
            _ => None,
        })
        .filter(|n| match n.key {
            Key::Cell(r, c) => {
                !(inp.col_formulas.contains_key(&c) && !(inp.header && inp.rows.get(0) == Some(r)))
            }
            Key::Col(_) => true,
        })
        .collect();
    nodes.extend(
        inp.col_formulas
            .iter()
            .filter(|(c, _)| inp.cols.position(**c).is_some())
            .map(|(&c, f)| GraphNode {
                key: Key::Col(c),
                formula: Arc::clone(f),
                deps: Deps::of(&f.node),
            }),
    );
    // Stable order for reproducible results.
    nodes.sort_by_key(|n| match n.key {
        Key::Cell(r, c) => (0, r, c),
        Key::Col(c) => (1, c, 0),
    });
    nodes
}

impl Graph {
    fn new(inp: &Inputs) -> Self {
        let nodes = graph_nodes(inp);
        let lookup = Lookup::new(inp);
        let n = nodes.len();
        let mut readers: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut waiting = vec![0usize; n];
        for (a, reader) in nodes.iter().enumerate() {
            for (b, source) in nodes.iter().enumerate() {
                if a == b && matches!(reader.key, Key::Cell(..)) {
                    continue;
                }
                let reads = match source.key {
                    Key::Cell(r, c) => lookup.reads_cell(&reader.deps, reader.key, r, c),
                    Key::Col(c) => lookup.reads_col(&reader.deps, c),
                };
                if reads {
                    readers[b].push(a);
                    waiting[a] += 1;
                }
            }
        }
        let mut order: Vec<usize> = (0..n).filter(|&i| waiting[i] == 0).collect();
        let mut i = 0;
        while i < order.len() {
            for &r in &readers[order[i]] {
                waiting[r] -= 1;
                if waiting[r] == 0 {
                    order.push(r);
                }
            }
            i += 1;
        }
        let mut cyclic = vec![false; n];
        for k in 0..n {
            if waiting[k] > 0 {
                cyclic[k] = true;
                order.push(k);
            }
        }
        Self {
            nodes,
            order,
            cyclic,
        }
    }
}

/// Position lookups that remember what they found.
struct Positions<'a> {
    order: &'a Order,
    memo: std::cell::RefCell<FxHashMap<Id, Option<u32>>>,
}

impl<'a> Positions<'a> {
    fn new(order: &'a Order) -> Self {
        Self {
            order,
            memo: std::cell::RefCell::default(),
        }
    }

    fn of(&self, id: Id) -> Option<u32> {
        *self
            .memo
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| self.order.position(id))
    }

    fn resolve(&self, r: Ref) -> Option<u32> {
        match r {
            Ref::Id(id) => self.of(id),
            Ref::Past(p) => Some(p),
        }
    }

    fn id(&self, r: Ref) -> Option<Id> {
        match r {
            Ref::Id(id) => Some(id),
            Ref::Past(p) => self.order.get(p),
        }
    }
}

fn in_span(a: Ref, b: Ref, pos: Option<u32>, positions: &Positions<'_>) -> bool {
    let (Some(p), Some(x), Some(y)) = (pos, positions.resolve(a), positions.resolve(b)) else {
        return false;
    };
    (x.min(y)..=x.max(y)).contains(&p)
}

/// Positions of rows and columns, for asking what formulas read.
struct Lookup<'a> {
    rows: Positions<'a>,
    cols: Positions<'a>,
    inp: &'a Inputs,
}

impl<'a> Lookup<'a> {
    fn new(inp: &'a Inputs) -> Self {
        Self {
            rows: Positions::new(&inp.rows),
            cols: Positions::new(&inp.cols),
            inp,
        }
    }

    /// Whether a formula with `deps` (at `key`) reads cell `(r, c)`.
    fn reads_cell(&self, deps: &Deps, key: Key, r: Id, c: Id) -> bool {
        let (rows, cols) = (&self.rows, &self.cols);
        let data_row = !(self.inp.header && self.inp.rows.get(0) == Some(r));
        deps.points
            .iter()
            .any(|&(pr, pc)| rows.id(pr) == Some(r) && cols.id(pc) == Some(c))
            || deps.areas.iter().any(|&[r0, r1, c0, c1]| {
                in_span(c0, c1, cols.of(c), cols) && in_span(r0, r1, rows.of(r), rows)
            })
            || (data_row && deps.area_cols.contains(&c))
            || deps.row_cols.contains(&c)
                && match key {
                    Key::Cell(own, _) => own == r,
                    Key::Col(_) => data_row,
                }
    }

    /// Whether a formula with `deps` reads anything in column `c`.
    fn reads_col(&self, deps: &Deps, c: Id) -> bool {
        let cols = &self.cols;
        deps.points.iter().any(|&(_, pc)| cols.id(pc) == Some(c))
            || deps
                .areas
                .iter()
                .any(|&[_, _, c0, c1]| in_span(c0, c1, cols.of(c), cols))
            || deps.area_cols.contains(&c)
            || deps.row_cols.contains(&c)
    }
}

// ----- Changes -----

/// What has changed so far in a job: the edits, then each formula's new
/// values as they are computed.
struct Changes {
    cells: FxHashSet<(Id, Id)>,
    by_col: FxHashMap<Id, Vec<Id>>,
    whole: FxHashSet<Id>,
    rows: bool,
    all: bool,
}

/// Past this many changed cells, a job recomputes everything rather than
/// checking each formula against each change.
const MANY_CHANGES: usize = 10_000;

impl Changes {
    fn new(dirty: &Dirty) -> Self {
        let mut c = Self {
            cells: FxHashSet::default(),
            by_col: FxHashMap::default(),
            whole: dirty.cols.iter().copied().collect(),
            rows: dirty.rows,
            all: dirty.all || dirty.cells.len() > MANY_CHANGES,
        };
        if !c.all {
            dirty.cells.iter().for_each(|&(r, col)| c.add_cell(r, col));
        }
        c
    }

    fn everything(&self) -> bool {
        self.all || self.rows
    }

    fn add_cell(&mut self, r: Id, c: Id) {
        if self.cells.insert((r, c)) {
            self.by_col.entry(c).or_default().push(r);
        }
    }

    fn add_col(&mut self, c: Id) {
        self.whole.insert(c);
    }

    /// Whether anything a formula reads outside its own row changed, or (for
    /// a cell formula, `own_row`) anything in its row it reads.
    fn touches(&self, ctx: &Ctx<'_>, deps: &Deps, own_row: Option<Id>) -> bool {
        if self.all {
            return true;
        }
        let lookup = Lookup::new(ctx.inp);
        let key = match own_row {
            Some(r) => Key::Cell(r, 0),
            None => Key::Col(0),
        };
        let probe = Deps {
            points: deps.points.clone(),
            areas: deps.areas.clone(),
            area_cols: deps.area_cols.clone(),
            row_cols: if own_row.is_some() {
                deps.row_cols.clone()
            } else {
                Vec::new()
            },
        };
        self.whole.iter().any(|&c| lookup.reads_col(&probe, c))
            || self
                .cells
                .iter()
                .any(|&(r, c)| lookup.reads_cell(&probe, key, r, c))
    }
}

// ----- Column formulas -----

/// Which part of a column formula to recompute.
enum Update {
    All,
    Some { chunks: Vec<usize>, added: Vec<Id> },
}

fn column_update(
    ctx: &Ctx<'_>,
    changes: &Changes,
    node: &GraphNode,
    previous: Option<&Arc<ColumnValues>>,
    cyclic: bool,
) -> Option<Update> {
    let Key::Col(c) = node.key else { return None };
    let Some(previous) = previous else {
        return Some(Update::All);
    };
    if cyclic
        || changes.all
        || changes.whole.contains(&c)
        || node.deps.row_cols.iter().any(|d| changes.whole.contains(d))
        || (changes.rows && node.deps.reads_outside_row())
        || changes.touches(ctx, &node.deps, None)
    {
        return Some(Update::All);
    }
    let mut chunks: Vec<usize> = Vec::new();
    let mut added: Vec<Id> = Vec::new();
    for d in &node.deps.row_cols {
        for &r in changes.by_col.get(d).map_or(&[][..], Vec::as_slice) {
            if r >= FIRST_ADDED {
                added.push(r);
            } else {
                chunks.push(base_index(r) as usize / CHUNK_ROWS);
            }
        }
    }
    if changes.rows {
        // New rows: compute the ones without values.
        for run in ctx.inp.rows.runs() {
            if run.first >= FIRST_ADDED {
                added.extend(
                    (0..u64::from(run.len))
                        .map(|k| run.first + k)
                        .filter(|r| !previous.added.contains_key(r)),
                );
            }
        }
        chunks.extend(
            previous
                .base
                .iter()
                .enumerate()
                .filter(|(_, c)| c.is_none())
                .map(|(k, _)| k),
        );
    }
    chunks.sort_unstable();
    chunks.dedup();
    added.sort_unstable();
    added.dedup();
    if chunks.is_empty() && added.is_empty() {
        return None;
    }
    Some(Update::Some { chunks, added })
}

/// Computes a column formula. Returns its values, and the rows recomputed
/// (`None`: all of them).
fn compute_column(
    ctx: &Ctx<'_>,
    node: &GraphNode,
    previous: &ColumnValues,
    update: &Update,
    cyclic: bool,
) -> (ColumnValues, Option<Vec<Id>>) {
    let f = &node.formula;
    let base_rows = ctx.inp.table.as_ref().map_or(0, |t| t.row_count() as usize);
    let n_chunks = base_rows.div_ceil(CHUNK_ROWS);
    let mut values = previous.clone();
    values.base.resize(n_chunks, None);
    let (chunks, added): (Vec<usize>, Vec<Id>) = match update {
        Update::All => (
            (0..n_chunks).collect(),
            ctx.inp
                .rows
                .runs()
                .iter()
                .filter(|run| run.first >= FIRST_ADDED)
                .flat_map(|run| (0..u64::from(run.len)).map(move |k| run.first + k))
                .collect(),
        ),
        Update::Some { chunks, added } => (chunks.clone(), added.clone()),
    };
    let hoisted = eval::hoist(&f.node, ctx, &f.regexes);
    let mut row_cols = Deps::of(&hoisted).row_cols;
    row_cols.sort_unstable();
    row_cols.dedup();
    let computed: Vec<(usize, Arc<Chunk>)> = chunks
        .par_iter()
        .map(|&k| {
            let n = (base_rows - k * CHUNK_ROWS).min(CHUNK_ROWS);
            let mut chunk = if cyclic {
                let mut c = Chunk::with_capacity(n);
                (0..n).for_each(|_| c.push(ValueRef::Error(ErrorKind::Cycle)));
                c
            } else {
                let inputs: Vec<(Id, Cow<'_, Chunk>)> = row_cols
                    .iter()
                    .map(|&d| (d, ctx.column_chunk(d, k, n)))
                    .collect();
                let get = |id: Id| {
                    inputs
                        .iter()
                        .find(|(d, _)| *d == id)
                        .map(|(_, c)| c.as_ref())
                };
                eval::eval_chunk(&hoisted, n, &get, &f.regexes).into_chunk(n)
            };
            if let Some(h) = ctx.header_row.filter(|&h| h < FIRST_ADDED) {
                let i = base_index(h) as usize;
                if i / CHUNK_ROWS == k {
                    chunk.set_empty(i % CHUNK_ROWS);
                }
            }
            (k, Arc::new(chunk))
        })
        .collect();
    for (k, chunk) in computed {
        values.base[k] = Some(chunk);
    }
    for &r in &added {
        let v = if cyclic {
            Value::Error(ErrorKind::Cycle)
        } else if Some(r) == ctx.header_row {
            Value::Empty
        } else {
            eval::eval(&f.node, ctx, Some(r), &f.regexes)
        };
        values.added.insert(r, v);
    }
    let touched = match update {
        Update::All => None,
        Update::Some { .. } => Some(
            chunks
                .iter()
                .flat_map(|&k| {
                    let start = k * CHUNK_ROWS;
                    (start..(start + CHUNK_ROWS).min(base_rows)).map(|i| i as Id)
                })
                .chain(added.iter().copied())
                .collect(),
        ),
    };
    (values, touched)
}

// ----- The file's columns -----

/// Rows past which a range's columns are parsed in bulk rather than read
/// cell by cell.
const BULK_RANGE: u32 = 50_000;

/// Parses the file's columns that formulas read in bulk, all in one pass
/// over the rows, in parallel.
fn load_base_columns(inp: &Inputs, graph: &Graph, base: &mut FxHashMap<u32, Arc<BaseColumn>>) {
    let Some(table) = &inp.table else { return };
    let mut wanted: Vec<u32> = Vec::new();
    let mut want = |c: Id| {
        if c < FIRST_ADDED && !base.contains_key(&base_index(c)) {
            wanted.push(base_index(c));
        }
    };
    let Lookup { rows, cols, .. } = Lookup::new(inp);
    for node in &graph.nodes {
        node.deps.area_cols.iter().for_each(|&c| want(c));
        if matches!(node.key, Key::Col(_)) {
            node.deps.row_cols.iter().for_each(|&c| want(c));
        }
        for &[r0, r1, c0, c1] in &node.deps.areas {
            let (Some(a), Some(b)) = (rows.resolve(r0), rows.resolve(r1)) else {
                continue;
            };
            if a.abs_diff(b) < BULK_RANGE {
                continue;
            }
            let (Some(x), Some(y)) = (cols.resolve(c0), cols.resolve(c1)) else {
                continue;
            };
            for p in x.min(y)..=x.max(y) {
                if let Some(c) = inp.cols.get(p) {
                    want(c);
                }
            }
        }
    }
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return;
    }
    let total = table.row_count() as usize;
    let per_chunk: Vec<Vec<Chunk>> = (0..total.div_ceil(CHUNK_ROWS))
        .into_par_iter()
        .map_init(
            || (Vec::<FieldSpan>::new(), String::new()),
            |(spans, text), k| {
                let start = k * CHUNK_ROWS;
                let n = (total - start).min(CHUNK_ROWS);
                let mut chunks: Vec<Chunk> =
                    wanted.iter().map(|_| Chunk::with_capacity(n)).collect();
                for r in start..start + n {
                    let row = Row(u32::try_from(r).expect("rows fit in u32"));
                    let bytes = table.split_row(row, spans);
                    for (chunk, &c) in chunks.iter_mut().zip(&wanted) {
                        text.clear();
                        if let Some(&span) = spans.get(c as usize) {
                            table.write_span(bytes, span, text);
                        }
                        chunk.push(ValueRef::from_cell_text(text));
                    }
                }
                chunks
            },
        )
        .collect();
    let mut columns: Vec<BaseColumn> = wanted
        .iter()
        .map(|_| Vec::with_capacity(per_chunk.len()))
        .collect();
    for chunks in per_chunk {
        for (column, chunk) in columns.iter_mut().zip(chunks) {
            column.push(Arc::new(chunk));
        }
    }
    for (c, column) in wanted.into_iter().zip(columns) {
        base.insert(c, Arc::new(column));
    }
}
