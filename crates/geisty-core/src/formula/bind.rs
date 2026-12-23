//! Binding: a parsed formula's references tied to rows and columns.
//!
//! As written, `B2` means "the cell at column 2, row 2". Bound, it means "the
//! cell in this row and this column", by their stable ids, so it keeps
//! pointing at the same cell when rows or columns are inserted, deleted or
//! moved, as a spreadsheet user expects. Editing a formula shows it written
//! back with the cells' current positions.
//!
//! A reference past the end of the sheet when the formula is entered has no
//! id; it stays a position (`Ref::Past`), so `sum(B2:B1000)` on a 50-row sheet
//! still means rows 2 to 1000.

use std::fmt::Write as _;

use regex::Regex;

use super::func::{Function, Regexes};
use super::parse::{Addr, BinOp, Expr, ParseError, Pin, UnOp, parse};
use super::value::Value;
use crate::coord::{Col, Row};
use crate::doc::order::Id;

/// A row or column a formula refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ref {
    /// A row or column of the sheet, by id.
    Id(Id),
    /// A position past the end of the sheet when the formula was entered.
    Past(u32),
}

/// A bound formula expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// A literal.
    Lit(Value),
    /// One cell, and which parts were written with `$`.
    Cell(Ref, Ref, Pin),
    /// A rectangle: first row, last row, first column, last column, and the
    /// `$`s of the top-left and bottom-right corners.
    Range(Ref, Ref, Ref, Ref, [Pin; 2]),
    /// A column by name: in a column formula or as a single value, this row's
    /// cell; as an argument of an area function, the column's data rows.
    Column(Id),
    /// A name that matched no column: evaluates to `#NAME`.
    Unknown(Box<str>),
    /// A unary operation.
    Unary(UnOp, Box<Node>),
    /// A binary operation.
    Binary(BinOp, Box<Node>, Box<Node>),
    /// A function call.
    Call(Function, Vec<Node>),
}

/// What binding needs to know about the sheet.
pub trait Layout {
    /// The id of the row at a position.
    fn row_id(&self, pos: u32) -> Option<Id>;
    /// The id of the column at a position.
    fn col_id(&self, pos: u32) -> Option<Id>;
    /// The current position of a row.
    fn row_pos(&self, id: Id) -> Option<u32>;
    /// The current position of a column.
    fn col_pos(&self, id: Id) -> Option<u32>;
    /// The column whose header is `name` (ignoring ASCII case).
    fn column_named(&self, name: &str) -> Option<Id>;
    /// Appends a column's header name; false if it has none.
    fn write_column_name(&self, col: Id, out: &mut String) -> bool;
}

/// A formula ready to evaluate.
#[derive(Clone, Debug)]
pub struct Formula {
    pub(crate) node: Node,
    /// The text as typed, kept only when it didn't parse.
    pub(crate) source: Option<Box<str>>,
    pub(crate) error: Option<ParseError>,
    pub(crate) regexes: Regexes,
}

impl Formula {
    /// Parses and binds `source` (without its `=`). A formula that doesn't
    /// parse is kept as typed and evaluates to `#SYNTAX`.
    pub fn compile(source: &str, layout: &impl Layout) -> Self {
        match parse(source) {
            Ok(expr) => {
                let node = bind(&expr, layout);
                let mut regexes = Regexes::default();
                collect_regexes(&node, &mut regexes);
                Self {
                    node,
                    source: None,
                    error: None,
                    regexes,
                }
            }
            Err(e) => Self {
                node: Node::Lit(Value::Error(super::ErrorKind::Syntax)),
                source: Some(source.into()),
                error: Some(e),
                regexes: Regexes::default(),
            },
        }
    }

    /// A formula from its bound tree, or from the text it was typed as when
    /// that didn't parse (as saved in an undo file).
    pub(crate) fn from_parts(node: Node, source: Option<Box<str>>) -> Self {
        if let Some(source) = source {
            return Self {
                node: Node::Lit(Value::Error(super::ErrorKind::Syntax)),
                error: parse(&source).err(),
                source: Some(source),
                regexes: Regexes::default(),
            };
        }
        let mut regexes = Regexes::default();
        collect_regexes(&node, &mut regexes);
        Self {
            node,
            source: None,
            error: None,
            regexes,
        }
    }

    /// Why the formula didn't parse, if it didn't.
    pub fn error(&self) -> Option<&ParseError> {
        self.error.as_ref()
    }

    /// The bound expression.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Appends the formula as it would be typed now (without `=`), with
    /// references at their current positions.
    pub fn write_source(&self, layout: &impl Layout, out: &mut String) {
        match &self.source {
            Some(s) => out.push_str(s),
            None => write_node(&self.node, layout, 0, out),
        }
    }
}

fn row_ref(pos: u32, layout: &impl Layout) -> Ref {
    layout.row_id(pos).map_or(Ref::Past(pos), Ref::Id)
}

fn col_ref(pos: u32, layout: &impl Layout) -> Ref {
    layout.col_id(pos).map_or(Ref::Past(pos), Ref::Id)
}

fn bind(expr: &Expr, layout: &impl Layout) -> Node {
    match expr {
        Expr::Lit(v) => Node::Lit(v.clone()),
        Expr::Cell(Addr { row, col, pin }) => {
            Node::Cell(row_ref(*row, layout), col_ref(*col, layout), *pin)
        }
        Expr::Range(a, b) => Node::Range(
            row_ref(a.row, layout),
            row_ref(b.row, layout),
            col_ref(a.col, layout),
            col_ref(b.col, layout),
            [a.pin, b.pin],
        ),
        Expr::Name(name) => {
            let by_header = layout.column_named(name);
            let by_letter = || Col::from_name(name).and_then(|c| layout.col_id(c.0));
            by_header
                .or_else(by_letter)
                .map_or_else(|| Node::Unknown(name.clone()), Node::Column)
        }
        Expr::Unary(op, e) => Node::Unary(*op, Box::new(bind(e, layout))),
        Expr::Binary(op, a, b) => {
            Node::Binary(*op, Box::new(bind(a, layout)), Box::new(bind(b, layout)))
        }
        Expr::Call(f, args) => Node::Call(*f, args.iter().map(|a| bind(a, layout)).collect()),
    }
}

pub(crate) fn collect_regexes(node: &Node, out: &mut Regexes) {
    match node {
        Node::Call(f, args) => {
            if matches!(f, Function::Matches | Function::Extract | Function::Replace)
                && let Some(Node::Lit(Value::Text(pattern))) = args.get(1)
                && let Ok(re) = Regex::new(pattern)
            {
                out.insert(pattern.as_ref().into(), re);
            }
            for a in args {
                collect_regexes(a, out);
            }
        }
        Node::Unary(_, a) => collect_regexes(a, out),
        Node::Binary(_, a, b) => {
            collect_regexes(a, out);
            collect_regexes(b, out);
        }
        _ => {}
    }
}

// ----- Writing back -----

fn write_row(r: Ref, layout: &impl Layout, out: &mut String) -> bool {
    let pos = match r {
        Ref::Id(id) => layout.row_pos(id),
        Ref::Past(p) => Some(p),
    };
    pos.map(|p| Row(p).write_name(out)).is_some()
}

fn write_col(c: Ref, layout: &impl Layout, out: &mut String) -> bool {
    let pos = match c {
        Ref::Id(id) => layout.col_pos(id),
        Ref::Past(p) => Some(p),
    };
    pos.map(|p| Col(p).write_name(out)).is_some()
}

fn write_cell(row: Ref, col: Ref, pin: Pin, layout: &impl Layout, out: &mut String) {
    let start = out.len();
    let dollar = |on: bool, out: &mut String| {
        if on {
            out.push('$');
        }
    };
    dollar(pin.col, out);
    let col_ok = write_col(col, layout, out);
    dollar(pin.row, out);
    if !(col_ok && write_row(row, layout, out)) {
        out.truncate(start);
        out.push_str("#REF");
    }
}

/// Whether `name` can be written bare and read back as a name.
fn is_bare_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !matches!(name, "true" | "false")
        && !(name.bytes().any(|b| b.is_ascii_digit())
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
}

fn write_node(node: &Node, layout: &impl Layout, outer: u8, out: &mut String) {
    match node {
        Node::Lit(v) => write_literal(v, out),
        Node::Cell(r, c, pin) => write_cell(*r, *c, *pin, layout, out),
        Node::Range(r0, r1, c0, c1, [p0, p1]) => {
            write_cell(*r0, *c0, *p0, layout, out);
            out.push(':');
            write_cell(*r1, *c1, *p1, layout, out);
        }
        Node::Column(id) => {
            let mut name = String::new();
            if layout.write_column_name(*id, &mut name) && !name.contains('}') {
                if is_bare_name(&name) {
                    out.push_str(&name);
                } else {
                    let _ = write!(out, "{{{name}}}");
                }
            } else if !write_col(Ref::Id(*id), layout, out) {
                out.push_str("#REF");
            }
        }
        Node::Unknown(name) => {
            if is_bare_name(name) {
                out.push_str(name);
            } else {
                let _ = write!(out, "{{{name}}}");
            }
        }
        Node::Unary(op, a) => {
            out.push(match op {
                UnOp::Neg => '-',
                UnOp::Not => '!',
            });
            write_node(a, layout, 7, out);
        }
        Node::Binary(op, a, b) => {
            let p = op.power();
            let parens = p <= outer;
            if parens {
                out.push('(');
            }
            write_node(a, layout, p - 1, out);
            let _ = write!(out, " {} ", op.symbol());
            write_node(b, layout, p, out);
            if parens {
                out.push(')');
            }
        }
        Node::Call(f, args) => {
            out.push_str(f.name());
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_node(a, layout, 0, out);
            }
            out.push(')');
        }
    }
}

fn write_literal(v: &Value, out: &mut String) {
    match v {
        Value::Text(s) => {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Number(x) if *x < 0.0 => {
            out.push('(');
            v.as_ref().write_display(out);
            out.push(')');
        }
        other => other.as_ref().write_display(out),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A layout over plain vectors of ids, for tests.
    #[derive(Default)]
    pub(crate) struct Ids {
        pub(crate) rows: Vec<Id>,
        pub(crate) cols: Vec<Id>,
        pub(crate) names: Vec<(Id, &'static str)>,
    }

    impl Ids {
        pub(crate) fn grid(rows: u32, cols: u32) -> Self {
            Self {
                rows: (0..u64::from(rows)).collect(),
                cols: (0..u64::from(cols)).collect(),
                names: Vec::new(),
            }
        }
    }

    impl Layout for Ids {
        fn row_id(&self, pos: u32) -> Option<Id> {
            self.rows.get(pos as usize).copied()
        }
        fn col_id(&self, pos: u32) -> Option<Id> {
            self.cols.get(pos as usize).copied()
        }
        fn row_pos(&self, id: Id) -> Option<u32> {
            self.rows
                .iter()
                .position(|&r| r == id)
                .and_then(|p| u32::try_from(p).ok())
        }
        fn col_pos(&self, id: Id) -> Option<u32> {
            self.cols
                .iter()
                .position(|&c| c == id)
                .and_then(|p| u32::try_from(p).ok())
        }
        fn column_named(&self, name: &str) -> Option<Id> {
            self.names
                .iter()
                .find(|(_, n)| n.eq_ignore_ascii_case(name))
                .map(|(id, _)| *id)
        }
        fn write_column_name(&self, col: Id, out: &mut String) -> bool {
            self.names
                .iter()
                .find(|(id, _)| *id == col)
                .map(|(_, n)| out.push_str(n))
                .is_some()
        }
    }

    fn round_trip(src: &str, layout: &Ids) -> String {
        let f = Formula::compile(src, layout);
        let mut out = String::new();
        f.write_source(layout, &mut out);
        out
    }

    #[test]
    fn references_follow_moved_rows_and_columns() {
        let mut ids = Ids::grid(10, 4);
        let f = Formula::compile("sum(B2:C9) + D3", &ids);
        // Insert a row above row 2 and delete column A.
        ids.rows.insert(1, 100);
        ids.cols.remove(0);
        let mut out = String::new();
        f.write_source(&ids, &mut out);
        assert_eq!(out, "sum(A3:B10) + C4");
    }

    #[test]
    fn deleted_references_show_as_ref_errors() {
        let mut ids = Ids::grid(5, 3);
        let f = Formula::compile("B2 * 2", &ids);
        ids.rows.remove(1);
        let mut out = String::new();
        f.write_source(&ids, &mut out);
        assert_eq!(out, "#REF * 2");
    }

    #[test]
    fn dollars_are_kept_and_follow_moves() {
        let mut ids = Ids::grid(5, 3);
        let f = Formula::compile("$A1 + A$2 + $B$3 + sum($A$1:B2)", &ids);
        assert_eq!(f.error(), None);
        ids.rows.swap(0, 4);
        let mut out = String::new();
        f.write_source(&ids, &mut out);
        assert_eq!(out, "$A5 + A$2 + $B$3 + sum($A$5:B2)");
        assert_eq!(
            round_trip("sum(B$9:$A2)", &ids),
            "sum($A2:B$9)",
            "corners in order, each part keeps its $"
        );
        assert_eq!(round_trip("#REF * 2", &ids), "#REF * 2");
        assert!(Formula::compile("$price", &ids).error().is_some());
    }

    #[test]
    fn references_past_the_end_stay_positions() {
        let ids = Ids::grid(3, 2);
        let f = Formula::compile("sum(B2:B1000)", &ids);
        assert_eq!(
            f.node,
            Node::Call(
                Function::Sum,
                vec![Node::Range(
                    Ref::Id(1),
                    Ref::Past(999),
                    Ref::Id(1),
                    Ref::Id(1),
                    [Pin::default(); 2]
                )]
            )
        );
        assert_eq!(round_trip("sum(B2:B1000)", &ids), "sum(B2:B1000)");
    }

    #[test]
    fn names_bind_to_header_columns_then_letters() {
        let mut ids = Ids::grid(3, 3);
        ids.names = vec![(0, "price"), (1, "qty"), (2, "unit cost")];
        let f = Formula::compile("Price * {unit cost} + C + nope", &ids);
        assert_eq!(
            f.node,
            Node::Binary(
                BinOp::Add,
                Box::new(Node::Binary(
                    BinOp::Add,
                    Box::new(Node::Binary(
                        BinOp::Mul,
                        Box::new(Node::Column(0)),
                        Box::new(Node::Column(2))
                    )),
                    Box::new(Node::Column(2))
                )),
                Box::new(Node::Unknown("nope".into()))
            )
        );
        assert_eq!(
            round_trip("Price * {unit cost} + nope", &ids),
            "price * {unit cost} + nope"
        );
    }

    #[test]
    fn writing_back_adds_only_needed_parentheses() {
        let ids = Ids::grid(3, 3);
        for (src, shown) in [
            ("1+2*3", "1 + 2 * 3"),
            ("(1+2)*3", "(1 + 2) * 3"),
            ("1-(2-3)", "1 - (2 - 3)"),
            ("(1-2)-3", "1 - 2 - 3"),
            ("-(A1+1)", "-(A1 + 1)"),
            ("2 * -3", "2 * (-3)"),
            ("a || b && !c", "a || b && !c"),
            ("(a || b) && c", "(a || b) && c"),
            (
                "if(A1 > 0, \"y\\\"es\", text(B2))",
                "if(A1 > 0, \"y\\\"es\", text(B2))",
            ),
            ("x .. 1.5", "x .. 1.5"),
        ] {
            assert_eq!(round_trip(src, &ids), shown, "{src}");
            assert_eq!(round_trip(shown, &ids), shown, "stable: {shown}");
        }
    }

    #[test]
    fn formulas_that_dont_parse_are_kept_as_typed() {
        let ids = Ids::grid(1, 1);
        let f = Formula::compile("1 +", &ids);
        assert!(f.error().is_some());
        assert_eq!(round_trip("1 +", &ids), "1 +");
    }

    #[test]
    fn literal_regexes_compile_once() {
        let ids = Ids::grid(1, 1);
        let f = Formula::compile(r#"extract(A1, "\d+") .. matches(A1, "(")"#, &ids);
        assert!(f.regexes.contains_key(r"\d+"));
        assert!(
            !f.regexes.contains_key("("),
            "a bad pattern fails when used"
        );
    }
}
