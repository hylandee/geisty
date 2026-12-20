//! Evaluation: one value at a time, or a column chunk at a time.
//!
//! Cell formulas (and column formulas on rows added in the editor, which are
//! few) are evaluated by walking the bound tree; their time goes into folding
//! areas, which run as tight loops over column chunks. Column formulas over
//! the file's rows run [`eval_chunk`] on 4096 rows at a time: operators over
//! two all-number chunks are a plain `f64` loop the compiler vectorises.

use std::borrow::Cow;
use std::ops::Range;

use super::bind::{Layout, Node, Ref};
use super::func::{self, Agg, Function, Regexes};
use super::parse::BinOp;
use super::value::{Chunk, ErrorKind, Value, ValueRef};
use crate::doc::order::Id;

/// What evaluation reads from the sheet.
pub trait Sheet: Layout {
    /// The value of one cell.
    fn value(&self, row: Id, col: Id) -> Value;
    /// Number of rows.
    fn rows_len(&self) -> u32;
    /// Number of columns.
    fn cols_len(&self) -> u32;
    /// The first data row: 1 when there is a header row, else 0.
    fn data_start(&self) -> u32;
    /// Folds the cells of column `col` in row positions `rows` into `agg`.
    fn fold(&self, rows: Range<u32>, col: Id, agg: &mut Agg);
}

/// Evaluates a node to one value. `this_row` is the row a bare column name
/// reads from: the formula's own row.
pub fn eval(node: &Node, sheet: &impl Sheet, this_row: Option<Id>, regexes: &Regexes) -> Value {
    match node {
        Node::Lit(v) => v.clone(),
        Node::Cell(r, c, _) => cell(*r, *c, sheet),
        Node::Range(..) => Value::Error(ErrorKind::Value),
        Node::Column(c) => this_row.map_or(Value::Error(ErrorKind::Value), |r| sheet.value(r, *c)),
        Node::Unknown(_) => Value::Error(ErrorKind::Name),
        Node::Unary(op, a) => func::unary(*op, eval(a, sheet, this_row, regexes).as_ref()),
        Node::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
            let left = eval(a, sheet, this_row, regexes);
            match func::truth(left.as_ref()) {
                Err(e) => Value::Error(e),
                Ok(x) if x == (*op == BinOp::Or) => Value::Bool(x),
                Ok(_) => match func::truth(eval(b, sheet, this_row, regexes).as_ref()) {
                    Ok(y) => Value::Bool(y),
                    Err(e) => Value::Error(e),
                },
            }
        }
        Node::Binary(op, a, b) => {
            let a = eval(a, sheet, this_row, regexes);
            let b = eval(b, sheet, this_row, regexes);
            func::binary(*op, a.as_ref(), b.as_ref())
        }
        Node::Call(Function::If, args) => {
            let cond = eval(&args[0], sheet, this_row, regexes);
            match func::truth(cond.as_ref()) {
                Err(e) => Value::Error(e),
                Ok(true) => eval(&args[1], sheet, this_row, regexes),
                Ok(false) => args
                    .get(2)
                    .map_or(Value::Empty, |e| eval(e, sheet, this_row, regexes)),
            }
        }
        Node::Call(f, args) if f.takes_areas() => {
            let mut agg = Agg::for_function(*f);
            for a in args {
                fold_arg(a, sheet, this_row, regexes, &mut agg);
            }
            agg.finish(*f)
        }
        Node::Call(f, args) => {
            let values: Vec<Value> = args
                .iter()
                .map(|a| eval(a, sheet, this_row, regexes))
                .collect();
            let refs: Vec<ValueRef<'_>> = values.iter().map(Value::as_ref).collect();
            func::call(*f, &refs, regexes)
        }
    }
}

fn fold_arg(
    node: &Node,
    sheet: &impl Sheet,
    this_row: Option<Id>,
    regexes: &Regexes,
    agg: &mut Agg,
) {
    match node {
        Node::Range(r0, r1, c0, c1, _) => {
            let (Some(rows), Some(cols)) = (
                span(*r0, *r1, sheet.rows_len(), |id| sheet.row_pos(id)),
                span(*c0, *c1, sheet.cols_len(), |id| sheet.col_pos(id)),
            ) else {
                agg.add(ValueRef::Error(ErrorKind::Ref));
                return;
            };
            for c in cols {
                if let Some(col) = sheet.col_id(c) {
                    sheet.fold(rows.clone(), col, agg);
                }
            }
        }
        Node::Column(c) => {
            if sheet.col_pos(*c).is_some() {
                sheet.fold(sheet.data_start()..sheet.rows_len(), *c, agg);
            } else {
                agg.add(ValueRef::Error(ErrorKind::Ref));
            }
        }
        other => agg.add(eval(other, sheet, this_row, regexes).as_ref()),
    }
}

/// Positions from `a` to `b` inclusive, clamped to `len`. `None` if either
/// end was deleted.
fn span(a: Ref, b: Ref, len: u32, pos: impl Fn(Id) -> Option<u32>) -> Option<Range<u32>> {
    let resolve = |r: Ref| match r {
        Ref::Id(id) => pos(id),
        Ref::Past(p) => Some(p),
    };
    let (a, b) = (resolve(a)?, resolve(b)?);
    let (lo, hi) = (a.min(b), a.max(b));
    Some(lo.min(len)..hi.saturating_add(1).min(len))
}

fn cell(r: Ref, c: Ref, sheet: &impl Sheet) -> Value {
    let row = match r {
        Ref::Id(id) if sheet.row_pos(id).is_some() => id,
        Ref::Id(_) => return Value::Error(ErrorKind::Ref),
        Ref::Past(p) => match sheet.row_id(p) {
            Some(id) => id,
            None => return Value::Empty,
        },
    };
    let col = match c {
        Ref::Id(id) if sheet.col_pos(id).is_some() => id,
        Ref::Id(_) => return Value::Error(ErrorKind::Ref),
        Ref::Past(p) => match sheet.col_id(p) {
            Some(id) => id,
            None => return Value::Empty,
        },
    };
    sheet.value(row, col)
}

/// Replaces the parts of a column formula that don't depend on the row
/// (cell references, ranges and area functions) with their values, so the
/// chunk loop only sees columns, literals and operations.
pub fn hoist(node: &Node, sheet: &impl Sheet, regexes: &Regexes) -> Node {
    if !reads_row(node) {
        return Node::Lit(eval(node, sheet, None, regexes));
    }
    match node {
        Node::Unary(op, a) => Node::Unary(*op, Box::new(hoist(a, sheet, regexes))),
        Node::Binary(op, a, b) => Node::Binary(
            *op,
            Box::new(hoist(a, sheet, regexes)),
            Box::new(hoist(b, sheet, regexes)),
        ),
        Node::Call(f, args) => {
            Node::Call(*f, args.iter().map(|a| hoist(a, sheet, regexes)).collect())
        }
        other => other.clone(),
    }
}

/// Whether a node reads the current row (a bare column outside an area
/// function).
pub fn reads_row(node: &Node) -> bool {
    match node {
        Node::Column(_) => true,
        Node::Unary(_, a) => reads_row(a),
        Node::Binary(_, a, b) => reads_row(a) || reads_row(b),
        Node::Call(f, args) => !f.takes_areas() && args.iter().any(reads_row),
        _ => false,
    }
}

// ----- Chunks -----

/// A column of values or one value for every row.
#[derive(Clone, Debug)]
pub enum Vector<'a> {
    /// The same value in every row.
    Scalar(Value),
    /// One value per row.
    Chunk(Cow<'a, Chunk>),
}

impl Vector<'_> {
    fn get(&self, i: usize) -> ValueRef<'_> {
        match self {
            Self::Scalar(v) => v.as_ref(),
            Self::Chunk(c) => c.get(i),
        }
    }

    /// The numbers, if every value is a number: a slice for a chunk, or the
    /// one number repeated.
    fn numbers(&self) -> Option<Numbers<'_>> {
        match self {
            Self::Scalar(Value::Number(x)) => Some(Numbers::One(*x)),
            Self::Chunk(c) if c.all_numbers() => Some(Numbers::Many(c.slots())),
            _ => None,
        }
    }

    /// As a chunk of `n` values.
    pub fn into_chunk(self, n: usize) -> Chunk {
        match self {
            Self::Chunk(c) => c.into_owned(),
            Self::Scalar(v) => {
                let mut c = Chunk::with_capacity(n);
                for _ in 0..n {
                    c.push(v.as_ref());
                }
                c
            }
        }
    }
}

enum Numbers<'a> {
    One(f64),
    Many(&'a [f64]),
}

/// Evaluates a hoisted column formula (see [`hoist`]) over `n` rows.
/// `column` gives each referenced column's chunk for these rows.
pub fn eval_chunk<'a>(
    node: &Node,
    n: usize,
    column: &dyn Fn(Id) -> Option<&'a Chunk>,
    regexes: &Regexes,
) -> Vector<'a> {
    match node {
        Node::Lit(v) => Vector::Scalar(v.clone()),
        Node::Column(c) => column(*c).map_or(Vector::Scalar(Value::Error(ErrorKind::Ref)), |ch| {
            Vector::Chunk(Cow::Borrowed(ch))
        }),
        Node::Unknown(_) => Vector::Scalar(Value::Error(ErrorKind::Name)),
        Node::Cell(..) | Node::Range(..) => Vector::Scalar(Value::Error(ErrorKind::Value)),
        Node::Unary(op, a) => {
            let a = eval_chunk(a, n, column, regexes);
            map_rows(n, |i| func::unary(*op, a.get(i)))
        }
        Node::Binary(op, a, b) => {
            let a = eval_chunk(a, n, column, regexes);
            let b = eval_chunk(b, n, column, regexes);
            if let (Vector::Scalar(x), Vector::Scalar(y)) = (&a, &b) {
                return Vector::Scalar(func::binary(*op, x.as_ref(), y.as_ref()));
            }
            if matches!(
                op,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
            ) && let (Some(x), Some(y)) = (a.numbers(), b.numbers())
            {
                return Vector::Chunk(Cow::Owned(arith_chunk(*op, &x, &y, n)));
            }
            if *op == BinOp::Concat {
                return Vector::Chunk(Cow::Owned(concat_chunk(&a, &b, n)));
            }
            map_rows(n, |i| func::binary(*op, a.get(i), b.get(i)))
        }
        Node::Call(f, args) => {
            let args: Vec<Vector<'a>> = args
                .iter()
                .map(|a| eval_chunk(a, n, column, regexes))
                .collect();
            if args.iter().all(|a| matches!(a, Vector::Scalar(_))) {
                let refs: Vec<ValueRef<'_>> = (0..args.len()).map(|k| args[k].get(0)).collect();
                return Vector::Scalar(func::call(*f, &refs, regexes));
            }
            let mut refs = Vec::with_capacity(args.len());
            map_rows(n, |i| {
                refs.clear();
                refs.extend(args.iter().map(|a| a.get(i)));
                func::call(*f, &refs, regexes)
            })
        }
    }
}

fn map_rows<'a>(n: usize, mut f: impl FnMut(usize) -> Value) -> Vector<'a> {
    let mut out = Chunk::with_capacity(n);
    for i in 0..n {
        out.push(f(i).as_ref());
    }
    Vector::Chunk(Cow::Owned(out))
}

/// `a .. b` row by row, building each text in one reused buffer.
fn concat_chunk(a: &Vector<'_>, b: &Vector<'_>, n: usize) -> Chunk {
    let mut out = Chunk::with_capacity(n);
    let mut text = String::new();
    for i in 0..n {
        match (a.get(i), b.get(i)) {
            (ValueRef::Error(e), _) | (_, ValueRef::Error(e)) => out.push(ValueRef::Error(e)),
            (x, y) => {
                text.clear();
                x.write_display(&mut text);
                y.write_display(&mut text);
                out.push(ValueRef::Text(&text));
            }
        }
    }
    out
}

/// Arithmetic over all-number inputs: one plain loop, then a pass that turns
/// the rare non-finite results into the right errors.
fn arith_chunk(op: BinOp, a: &Numbers<'_>, b: &Numbers<'_>, n: usize) -> Chunk {
    fn run(op: BinOp, n: usize, x: impl Fn(usize) -> f64, y: impl Fn(usize) -> f64) -> Vec<f64> {
        match op {
            BinOp::Add => (0..n).map(|i| x(i) + y(i)).collect(),
            BinOp::Sub => (0..n).map(|i| x(i) - y(i)).collect(),
            BinOp::Mul => (0..n).map(|i| x(i) * y(i)).collect(),
            BinOp::Div => (0..n).map(|i| x(i) / y(i)).collect(),
            _ => (0..n).map(|i| x(i) % y(i)).collect(),
        }
    }
    let slots = match (a, b) {
        (Numbers::Many(x), Numbers::Many(y)) => run(op, n, |i| x[i], |i| y[i]),
        (Numbers::Many(x), Numbers::One(y)) => run(op, n, |i| x[i], |_| *y),
        (Numbers::One(x), Numbers::Many(y)) => run(op, n, |_| *x, |i| y[i]),
        (Numbers::One(x), Numbers::One(y)) => run(op, n, |_| *x, |_| *y),
    };
    let mut out = Chunk::with_capacity(n);
    for (i, z) in slots.into_iter().enumerate() {
        if z.is_finite() {
            out.push_slot(z);
        } else {
            let x = match a {
                Numbers::One(x) => *x,
                Numbers::Many(x) => x[i],
            };
            let y = match b {
                Numbers::One(y) => *y,
                Numbers::Many(y) => y[i],
            };
            let e = func::arith(op, x, y).err().unwrap_or(ErrorKind::Num);
            out.push(ValueRef::Error(e));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formula::bind::Formula;
    use crate::formula::bind::tests::Ids;

    /// A sheet of values in a vector of rows, header names on row 0.
    struct Grid {
        ids: Ids,
        cells: Vec<Vec<Value>>,
    }

    impl Grid {
        fn new(header: &[&'static str], rows: &[&[Value]]) -> Self {
            let cols = u32::try_from(header.len()).expect("small");
            let n = u32::try_from(rows.len() + 1).expect("small");
            let mut ids = Ids::grid(n, cols);
            ids.names = (0..).zip(header.iter().copied()).collect();
            let mut cells = vec![header.iter().map(|h| Value::text(h)).collect()];
            cells.extend(rows.iter().map(|r| r.to_vec()));
            Self { ids, cells }
        }

        fn eval(&self, src: &str, row: Option<Id>) -> Value {
            let f = Formula::compile(src, &self.ids);
            eval(&f.node, self, row, &f.regexes)
        }
    }

    impl Layout for Grid {
        fn row_id(&self, pos: u32) -> Option<Id> {
            self.ids.row_id(pos)
        }
        fn col_id(&self, pos: u32) -> Option<Id> {
            self.ids.col_id(pos)
        }
        fn row_pos(&self, id: Id) -> Option<u32> {
            self.ids.row_pos(id)
        }
        fn col_pos(&self, id: Id) -> Option<u32> {
            self.ids.col_pos(id)
        }
        fn column_named(&self, name: &str) -> Option<Id> {
            self.ids.column_named(name)
        }
        fn write_column_name(&self, col: Id, out: &mut String) -> bool {
            self.ids.write_column_name(col, out)
        }
    }

    impl Sheet for Grid {
        fn value(&self, row: Id, col: Id) -> Value {
            let (Some(r), Some(c)) = (self.row_pos(row), self.col_pos(col)) else {
                return Value::Empty;
            };
            self.cells[r as usize]
                .get(c as usize)
                .cloned()
                .unwrap_or(Value::Empty)
        }
        fn rows_len(&self) -> u32 {
            u32::try_from(self.ids.rows.len()).expect("small")
        }
        fn cols_len(&self) -> u32 {
            u32::try_from(self.ids.cols.len()).expect("small")
        }
        fn data_start(&self) -> u32 {
            1
        }
        fn fold(&self, rows: Range<u32>, col: Id, agg: &mut Agg) {
            for r in rows {
                let row = self.row_id(r).expect("in range");
                agg.add(self.value(row, col).as_ref());
            }
        }
    }

    fn n(x: f64) -> Value {
        Value::Number(x)
    }

    fn sample() -> Grid {
        Grid::new(
            &["price", "qty", "name"],
            &[
                &[n(2.0), n(3.0), Value::text("a")],
                &[n(10.0), Value::Empty, Value::text("b")],
                &[n(0.5), n(4.0), Value::text("c")],
            ],
        )
    }

    #[test]
    fn cells_ranges_and_areas() {
        let g = sample();
        assert_eq!(g.eval("A2 * B2", None), n(6.0));
        assert_eq!(g.eval("sum(A2:B4)", None), n(19.5));
        assert_eq!(g.eval("sum(price)", None), n(12.5));
        assert_eq!(g.eval("count(qty)", None), n(2.0));
        assert_eq!(g.eval("avg(A2:A4, 7.5)", None), n(5.0));
        assert_eq!(
            g.eval("max(A2:A1000)", None),
            n(10.0),
            "past the end is empty"
        );
        assert_eq!(g.eval("A2:A3", None), Value::Error(ErrorKind::Value));
        assert_eq!(g.eval("Z99", None), Value::Empty);
        assert_eq!(g.eval("nope + 1", None), Value::Error(ErrorKind::Name));
    }

    #[test]
    fn a_bare_column_reads_the_formulas_row() {
        let g = sample();
        assert_eq!(g.eval("price * qty", Some(1)), n(6.0));
        assert_eq!(g.eval("price * qty", Some(2)), n(0.0), "empty counts as 0");
        assert_eq!(g.eval("name .. price", Some(3)), Value::text("c0.5"));
        assert_eq!(g.eval("price", None), Value::Error(ErrorKind::Value));
    }

    #[test]
    fn logic_short_circuits() {
        let g = sample();
        assert_eq!(g.eval("false && 1/0", None), Value::Bool(false));
        assert_eq!(g.eval("true || 1/0", None), Value::Bool(true));
        assert_eq!(g.eval("true && 1/0", None), Value::Error(ErrorKind::Div0));
        assert_eq!(g.eval("if(1 > 2, 1/0, \"ok\")", None), Value::text("ok"));
        assert_eq!(
            g.eval("if(\"x\", 1, 2)", None),
            Value::Error(ErrorKind::Value)
        );
    }

    #[test]
    fn deleted_references_are_ref_errors() {
        let mut g = sample();
        let f = Formula::compile("A2 + sum(B2:B4)", &g.ids);
        g.ids.rows.remove(1);
        g.cells.remove(1);
        assert_eq!(
            eval(&f.node, &g, None, &f.regexes),
            Value::Error(ErrorKind::Ref)
        );
        let f = Formula::compile("sum(A3:A4)", &g.ids);
        g.ids.cols.remove(0);
        assert_eq!(
            eval(&f.node, &g, None, &f.regexes),
            Value::Error(ErrorKind::Ref)
        );
    }

    fn chunk(values: &[Value]) -> Chunk {
        let mut c = Chunk::with_capacity(values.len());
        for v in values {
            c.push(v.as_ref());
        }
        c
    }

    fn run(src: &str, g: &Grid, cols: &[Chunk]) -> Chunk {
        let f = Formula::compile(src, &g.ids);
        let node = hoist(&f.node, g, &f.regexes);
        let n = cols[0].len();
        let get = |id: Id| cols.get(usize::try_from(id).ok()?);
        eval_chunk(&node, n, &get, &f.regexes).into_chunk(n)
    }

    #[test]
    fn chunks_match_row_by_row_evaluation() {
        let g = sample();
        let price = chunk(&[n(2.0), n(10.0), n(0.5)]);
        let qty = chunk(&[n(3.0), Value::Empty, n(0.0)]);
        let name = chunk(&[Value::text("a"), Value::text("b"), Value::text("c")]);
        let cols = [price, qty, name];
        for (src, expected) in [
            ("price * 2", vec![n(4.0), n(20.0), n(1.0)]),
            (
                "price / qty",
                vec![
                    n(2.0 / 3.0),
                    Value::Error(ErrorKind::Div0),
                    Value::Error(ErrorKind::Div0),
                ],
            ),
            ("price / sum(price)", vec![n(0.16), n(0.8), n(0.04)]),
            (
                "upper(name) .. \"-\" .. qty",
                vec![Value::text("A-3"), Value::text("B-"), Value::text("C-0")],
            ),
            ("if(qty > 0, price, -1)", vec![n(2.0), n(-1.0), n(-1.0)]),
            ("7", vec![n(7.0), n(7.0), n(7.0)]),
            ("price + A2", vec![n(4.0), n(12.0), n(2.5)]),
        ] {
            let c = run(src, &g, &cols);
            let got: Vec<Value> = (0..3).map(|i| c.get(i).to_value()).collect();
            assert_eq!(got, expected, "{src}");
        }
    }

    #[test]
    fn arithmetic_over_numbers_turns_overflow_into_errors() {
        let g = sample();
        let price = chunk(&[n(1e308), n(1.0), n(-1.0)]);
        let zero = chunk(&[n(10.0), n(0.0), n(0.0)]);
        let c = run("price * qty", &g, &[price.clone(), zero.clone()]);
        assert_eq!(c.get(0), ValueRef::Error(ErrorKind::Num));
        assert_eq!(c.get(1), ValueRef::Number(0.0));
        let c = run("price % qty", &g, &[price, zero]);
        assert_eq!(c.get(1), ValueRef::Error(ErrorKind::Div0));
    }
}
