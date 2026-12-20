//! Built-in functions and operators on single values.
//!
//! The function list is a table rather than code scattered through the
//! evaluator, so functions defined elsewhere (Lua, after v1) can plug in.
//!
//! Rules for values, applied everywhere:
//! - An error in an argument is the result (the leftmost wins), except in
//!   `iserror` and `coalesce`.
//! - An empty value counts as 0 in arithmetic and number functions, as `""`
//!   in text functions, and as the other side's zero (0, `""` or false) in
//!   comparisons. Folds (`sum`, `avg`, `count`, ...) skip empty cells.
//!   `coalesce(x, 1)` gives another default.
//! - Text in arithmetic is `#VALUE`. Numbers are never parsed from text inside
//!   a formula; cells from the file that look like numbers already are numbers.
//! - Truth: `true`, `false`, numbers (non-zero is true) and empty (false).

use std::borrow::Cow;
use std::sync::Arc;

use regex::Regex;
use rustc_hash::FxHashMap;

use super::parse::{BinOp, UnOp};
use super::value::{ErrorKind, Value, ValueRef};

/// A built-in function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Function {
    /// `sum(area, ...)`
    Sum,
    /// `avg(area, ...)`
    Avg,
    /// `min(area, ...)`
    Min,
    /// `max(area, ...)`
    Max,
    /// `count(area, ...)`: non-empty values.
    Count,
    /// `abs(x)`
    Abs,
    /// `round(x, [digits])`
    Round,
    /// `floor(x)`
    Floor,
    /// `ceil(x)`
    Ceil,
    /// `sqrt(x)`
    Sqrt,
    /// `pow(x, y)`
    Pow,
    /// `ln(x)`
    Ln,
    /// `exp(x)`
    Exp,
    /// `log10(x)`
    Log10,
    /// `len(s)`: characters.
    Len,
    /// `lower(s)`
    Lower,
    /// `upper(s)`
    Upper,
    /// `trim(s)`
    Trim,
    /// `left(s, n)`: the first `n` characters.
    Left,
    /// `right(s, n)`: the last `n` characters.
    Right,
    /// `contains(s, part)`
    Contains,
    /// `startswith(s, prefix)`
    StartsWith,
    /// `endswith(s, suffix)`
    EndsWith,
    /// `text(x)`: as shown.
    Text,
    /// `num(s)`: text read as a number.
    Num,
    /// `matches(s, regex)`
    Matches,
    /// `extract(s, regex, [group])`: the first match (or its first group).
    Extract,
    /// `replace(s, regex, with)`: every match, `$1` for groups.
    Replace,
    /// `if(cond, then, [else])`
    If,
    /// `isempty(x)`
    IsEmpty,
    /// `iserror(x)`
    IsError,
    /// `coalesce(x, ...)`: the first value that is neither empty nor an error.
    Coalesce,
}

const MANY: usize = usize::MAX;

/// Name, minimum and maximum argument count.
const TABLE: [(Function, &str, usize, usize); 32] = [
    (Function::Sum, "sum", 1, MANY),
    (Function::Avg, "avg", 1, MANY),
    (Function::Min, "min", 1, MANY),
    (Function::Max, "max", 1, MANY),
    (Function::Count, "count", 1, MANY),
    (Function::Abs, "abs", 1, 1),
    (Function::Round, "round", 1, 2),
    (Function::Floor, "floor", 1, 1),
    (Function::Ceil, "ceil", 1, 1),
    (Function::Sqrt, "sqrt", 1, 1),
    (Function::Pow, "pow", 2, 2),
    (Function::Ln, "ln", 1, 1),
    (Function::Exp, "exp", 1, 1),
    (Function::Log10, "log10", 1, 1),
    (Function::Len, "len", 1, 1),
    (Function::Lower, "lower", 1, 1),
    (Function::Upper, "upper", 1, 1),
    (Function::Trim, "trim", 1, 1),
    (Function::Left, "left", 2, 2),
    (Function::Right, "right", 2, 2),
    (Function::Contains, "contains", 2, 2),
    (Function::StartsWith, "startswith", 2, 2),
    (Function::EndsWith, "endswith", 2, 2),
    (Function::Text, "text", 1, 1),
    (Function::Num, "num", 1, 1),
    (Function::Matches, "matches", 2, 2),
    (Function::Extract, "extract", 2, 3),
    (Function::Replace, "replace", 3, 3),
    (Function::If, "if", 2, 3),
    (Function::IsEmpty, "isempty", 1, 1),
    (Function::IsError, "iserror", 1, 1),
    (Function::Coalesce, "coalesce", 1, MANY),
];

impl Function {
    /// The function called `name`.
    pub fn lookup(name: &str) -> Option<Self> {
        TABLE.iter().find(|t| t.1 == name).map(|t| t.0)
    }

    fn entry(self) -> &'static (Self, &'static str, usize, usize) {
        TABLE
            .iter()
            .find(|t| t.0 == self)
            .expect("every function is in the table")
    }

    /// How the function is written.
    pub fn name(self) -> &'static str {
        self.entry().1
    }

    /// Minimum and maximum number of arguments (`usize::MAX`: any number).
    pub fn arity(self) -> (usize, usize) {
        let e = self.entry();
        (e.2, e.3)
    }

    /// Whether the arguments are areas (ranges or whole columns) folded into
    /// one value, rather than single values.
    pub fn takes_areas(self) -> bool {
        matches!(
            self,
            Self::Sum | Self::Avg | Self::Min | Self::Max | Self::Count
        )
    }
}

// ----- Coercions -----

/// A number from a value. Empty counts as 0.
pub(crate) fn number(v: ValueRef<'_>) -> Result<f64, ErrorKind> {
    match v {
        ValueRef::Number(x) => Ok(x),
        ValueRef::Empty => Ok(0.0),
        ValueRef::Bool(b) => Ok(f64::from(u8::from(b))),
        ValueRef::Text(_) => Err(ErrorKind::Value),
        ValueRef::Error(e) => Err(e),
    }
}

/// Whether a value counts as true.
pub(crate) fn truth(v: ValueRef<'_>) -> Result<bool, ErrorKind> {
    match v {
        ValueRef::Bool(b) => Ok(b),
        ValueRef::Number(x) => Ok(x != 0.0),
        ValueRef::Empty => Ok(false),
        ValueRef::Text(_) => Err(ErrorKind::Value),
        ValueRef::Error(e) => Err(e),
    }
}

/// The text of a value as shown, borrowed when it already is text.
fn text(v: ValueRef<'_>) -> Result<Cow<'_, str>, ErrorKind> {
    match v {
        ValueRef::Text(s) => Ok(Cow::Borrowed(s)),
        ValueRef::Error(e) => Err(e),
        other => {
            let mut s = String::new();
            other.write_display(&mut s);
            Ok(Cow::Owned(s))
        }
    }
}

// ----- Operators -----

/// `-x` and `!x`.
pub(crate) fn unary(op: UnOp, v: ValueRef<'_>) -> Value {
    match op {
        UnOp::Neg => match number(v) {
            Ok(x) => Value::number(-x),
            Err(e) => Value::Error(e),
        },
        UnOp::Not => match truth(v) {
            Ok(b) => Value::Bool(!b),
            Err(e) => Value::Error(e),
        },
    }
}

/// A binary operation on two values. `&&` and `||` here are strict (both
/// sides already evaluated); the evaluators short-circuit before calling.
pub(crate) fn binary(op: BinOp, a: ValueRef<'_>, b: ValueRef<'_>) -> Value {
    if let ValueRef::Error(e) = a {
        return Value::Error(e);
    }
    if let ValueRef::Error(e) = b {
        return Value::Error(e);
    }
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => arithmetic(op, a, b),
        BinOp::Concat => {
            let mut s = String::new();
            a.write_display(&mut s);
            b.write_display(&mut s);
            Value::Text(Arc::from(s))
        }
        BinOp::Eq => Value::Bool(equal(a, b)),
        BinOp::Ne => Value::Bool(!equal(a, b)),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => compare(op, a, b),
        BinOp::And | BinOp::Or => match (truth(a), truth(b)) {
            (Ok(x), Ok(y)) => Value::Bool(if op == BinOp::And { x && y } else { x || y }),
            (Err(e), _) | (_, Err(e)) => Value::Error(e),
        },
    }
}

fn arithmetic(op: BinOp, a: ValueRef<'_>, b: ValueRef<'_>) -> Value {
    let (x, y) = match (number(a), number(b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return Value::Error(e),
    };
    match arith(op, x, y) {
        Ok(z) => Value::number(z),
        Err(e) => Value::Error(e),
    }
}

/// Arithmetic on two numbers.
pub(crate) fn arith(op: BinOp, x: f64, y: f64) -> Result<f64, ErrorKind> {
    match op {
        BinOp::Add => Ok(x + y),
        BinOp::Sub => Ok(x - y),
        BinOp::Mul => Ok(x * y),
        BinOp::Div | BinOp::Rem if y == 0.0 => Err(ErrorKind::Div0),
        BinOp::Div => Ok(x / y),
        BinOp::Rem => Ok(x % y),
        _ => Err(ErrorKind::Value),
    }
}

/// Empty compared with another value stands for that kind's zero: 0, `""`
/// or false.
fn fill_empty<'a>(a: ValueRef<'a>, b: ValueRef<'a>) -> (ValueRef<'a>, ValueRef<'a>) {
    let zero = |other: ValueRef<'a>| match other {
        ValueRef::Text(_) => ValueRef::Text(""),
        ValueRef::Bool(_) => ValueRef::Bool(false),
        _ => ValueRef::Number(0.0),
    };
    match (a, b) {
        (ValueRef::Empty, ValueRef::Empty) => (a, b),
        (ValueRef::Empty, b) => (zero(b), b),
        (a, ValueRef::Empty) => (a, zero(a)),
        _ => (a, b),
    }
}

fn equal(a: ValueRef<'_>, b: ValueRef<'_>) -> bool {
    let (a, b) = fill_empty(a, b);
    a == b
}

fn compare(op: BinOp, a: ValueRef<'_>, b: ValueRef<'_>) -> Value {
    let ordering = match fill_empty(a, b) {
        (ValueRef::Empty, ValueRef::Empty) => Some(std::cmp::Ordering::Equal),
        (ValueRef::Number(x), ValueRef::Number(y)) => x.partial_cmp(&y),
        (ValueRef::Text(x), ValueRef::Text(y)) => Some(x.cmp(y)),
        (ValueRef::Bool(x), ValueRef::Bool(y)) => Some(x.cmp(&y)),
        _ => return Value::Error(ErrorKind::Value),
    };
    let Some(o) = ordering else {
        return Value::Error(ErrorKind::Num);
    };
    Value::Bool(match op {
        BinOp::Lt => o.is_lt(),
        BinOp::Le => o.is_le(),
        BinOp::Gt => o.is_gt(),
        _ => o.is_ge(),
    })
}

// ----- Functions on single values -----

/// Compiled regular expressions for the patterns written as literals in a
/// formula, so they compile once rather than once per row.
pub type Regexes = FxHashMap<Box<str>, Regex>;

fn regex<'r>(pattern: ValueRef<'_>, cache: &'r Regexes) -> Result<Cow<'r, Regex>, ErrorKind> {
    let pattern = text(pattern)?;
    if let Some(re) = cache.get(pattern.as_ref()) {
        return Ok(Cow::Borrowed(re));
    }
    Regex::new(&pattern)
        .map(Cow::Owned)
        .map_err(|_| ErrorKind::Regex)
}

/// Calls a function that takes single values, with its arguments evaluated.
/// Area functions and `if` are handled by the evaluators.
pub(crate) fn call(f: Function, args: &[ValueRef<'_>], regexes: &Regexes) -> Value {
    match call_inner(f, args, regexes) {
        Ok(v) => v,
        Err(e) => Value::Error(e),
    }
}

fn arg<'a>(args: &[ValueRef<'a>], i: usize) -> ValueRef<'a> {
    args.get(i).copied().unwrap_or(ValueRef::Empty)
}

fn call_inner(f: Function, args: &[ValueRef<'_>], regexes: &Regexes) -> Result<Value, ErrorKind> {
    match f {
        Function::IsEmpty => return Ok(Value::Bool(arg(args, 0) == ValueRef::Empty)),
        Function::IsError => {
            return Ok(Value::Bool(matches!(arg(args, 0), ValueRef::Error(_))));
        }
        Function::Coalesce => {
            return Ok(args
                .iter()
                .find(|v| !matches!(v, ValueRef::Empty | ValueRef::Error(_)))
                .map_or(Value::Empty, |v| v.to_value()));
        }
        Function::If => {
            let branch = if truth(arg(args, 0))? { 1 } else { 2 };
            return Ok(arg(args, branch).to_value());
        }
        _ => {}
    }
    if let Some(ValueRef::Error(e)) = args.iter().find(|v| matches!(v, ValueRef::Error(_))) {
        return Err(*e);
    }
    let a = arg(args, 0);
    match f {
        Function::Abs => math(a, f64::abs),
        Function::Floor => math(a, f64::floor),
        Function::Ceil => math(a, f64::ceil),
        Function::Exp => math(a, f64::exp),
        Function::Sqrt => domain(a, |x| x >= 0.0, f64::sqrt),
        Function::Ln => domain(a, |x| x > 0.0, f64::ln),
        Function::Log10 => domain(a, |x| x > 0.0, f64::log10),
        Function::Round => {
            let x = number(a)?;
            let digits = number(arg(args, 1))?.trunc().clamp(-15.0, 15.0);
            let scale = 10f64.powf(digits);
            Ok(Value::number((x * scale).round() / scale))
        }
        Function::Pow => Ok(Value::number(number(a)?.powf(number(arg(args, 1))?))),
        Function::Sum
        | Function::Avg
        | Function::Min
        | Function::Max
        | Function::Count
        | Function::If
        | Function::IsEmpty
        | Function::IsError
        | Function::Coalesce => {
            // Single values passed to an area function fold like a one-cell area.
            let mut agg = Agg::default();
            for &v in args {
                agg.add(v);
            }
            Ok(agg.finish(f))
        }
        _ => call_text(f, a, args, regexes),
    }
}

/// Text and regex functions, with `a` (the first argument) not empty.
fn call_text(
    f: Function,
    a: ValueRef<'_>,
    args: &[ValueRef<'_>],
    regexes: &Regexes,
) -> Result<Value, ErrorKind> {
    match f {
        Function::Len => {
            let n = text(a)?.chars().count();
            #[expect(
                clippy::cast_precision_loss,
                reason = "a cell's length is far below 2^52"
            )]
            Ok(Value::Number(n as f64))
        }
        Function::Lower => Ok(Value::Text(Arc::from(text(a)?.to_lowercase()))),
        Function::Upper => Ok(Value::Text(Arc::from(text(a)?.to_uppercase()))),
        Function::Trim => Ok(Value::text(text(a)?.trim())),
        Function::Left | Function::Right => {
            let s = text(a)?;
            let n = count_arg(arg(args, 1))?;
            let total = s.chars().count();
            let part: String = if f == Function::Left {
                s.chars().take(n).collect()
            } else {
                s.chars().skip(total.saturating_sub(n)).collect()
            };
            Ok(Value::Text(Arc::from(part)))
        }
        Function::Contains | Function::StartsWith | Function::EndsWith => {
            let s = text(a)?;
            let part = text(arg(args, 1))?;
            Ok(Value::Bool(match f {
                Function::Contains => s.contains(part.as_ref()),
                Function::StartsWith => s.starts_with(part.as_ref()),
                _ => s.ends_with(part.as_ref()),
            }))
        }
        Function::Text => Ok(Value::Text(Arc::from(text(a)?.into_owned()))),
        Function::Num => match a {
            ValueRef::Number(x) => Ok(Value::Number(x)),
            ValueRef::Empty => Ok(Value::Number(0.0)),
            other => match ValueRef::from_cell_text(&text(other)?) {
                ValueRef::Number(x) => Ok(Value::Number(x)),
                _ => Err(ErrorKind::Value),
            },
        },
        Function::Matches => {
            let re = regex(arg(args, 1), regexes)?;
            Ok(Value::Bool(re.is_match(&text(a)?)))
        }
        Function::Extract => {
            let re = regex(arg(args, 1), regexes)?;
            let s = text(a)?;
            let default_group = usize::from(re.captures_len() > 1);
            let group = match arg(args, 2) {
                ValueRef::Empty => default_group,
                g => count_arg(g)?,
            };
            if group >= re.captures_len() {
                return Err(ErrorKind::Value);
            }
            Ok(re
                .captures(&s)
                .and_then(|c| c.get(group))
                .map_or(Value::Empty, |m| Value::text(m.as_str())))
        }
        Function::Replace => {
            let re = regex(arg(args, 1), regexes)?;
            let with = text(arg(args, 2))?;
            Ok(Value::Text(Arc::from(
                re.replace_all(&text(a)?, with.as_ref()).into_owned(),
            )))
        }
        _ => Err(ErrorKind::Value),
    }
}
fn math(v: ValueRef<'_>, f: impl Fn(f64) -> f64) -> Result<Value, ErrorKind> {
    Ok(Value::number(f(number(v)?)))
}

fn domain(
    v: ValueRef<'_>,
    ok: impl Fn(f64) -> bool,
    f: impl Fn(f64) -> f64,
) -> Result<Value, ErrorKind> {
    let x = number(v)?;
    if ok(x) {
        Ok(Value::number(f(x)))
    } else {
        Err(ErrorKind::Num)
    }
}

/// A non-negative whole count from a value.
fn count_arg(v: ValueRef<'_>) -> Result<usize, ErrorKind> {
    let x = number(v)?;
    if x < 0.0 {
        return Err(ErrorKind::Value);
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked non-negative; huge counts saturate, which is harmless"
    )]
    Ok(x.trunc() as usize)
}

// ----- Folding areas -----

/// The sum of `xs` in eight independent lanes, which the compiler turns into
/// vector adds instead of one long chain of dependent additions.
fn lane_sum(xs: &[f64]) -> f64 {
    const LANES: usize = 8;
    let blocks = xs.chunks_exact(LANES);
    let tail = blocks.remainder();
    let mut lanes = [0.0; LANES];
    for block in blocks {
        for (lane, x) in lanes.iter_mut().zip(block) {
            *lane += x;
        }
    }
    lanes.iter().sum::<f64>() + tail.iter().sum::<f64>()
}

/// Running state of an area function: sum, avg, min, max, count.
#[derive(Clone, Copy, Debug)]
pub struct Agg {
    sum: f64,
    numbers: u64,
    non_empty: u64,
    min: f64,
    max: f64,
    error: Option<ErrorKind>,
    /// Whether to keep the sum, and the minimum and maximum: skipping what a
    /// function doesn't need makes folding millions of numbers faster.
    sums: bool,
    extremes: bool,
}

impl Default for Agg {
    fn default() -> Self {
        Self {
            sum: 0.0,
            numbers: 0,
            non_empty: 0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            error: None,
            sums: true,
            extremes: true,
        }
    }
}

impl Agg {
    /// A fold keeping only what area function `f` needs.
    pub(crate) fn for_function(f: Function) -> Self {
        Self {
            sums: matches!(f, Function::Sum | Function::Avg),
            extremes: matches!(f, Function::Min | Function::Max),
            ..Self::default()
        }
    }

    /// Adds one value. Text and truth values count but aren't summed.
    pub fn add(&mut self, v: ValueRef<'_>) {
        match v {
            ValueRef::Empty => {}
            ValueRef::Number(x) => self.add_number(x),
            ValueRef::Error(e) => {
                self.error.get_or_insert(e);
                self.non_empty += 1;
            }
            ValueRef::Text(_) | ValueRef::Bool(_) => self.non_empty += 1,
        }
    }

    fn add_number(&mut self, x: f64) {
        self.sum += x;
        self.numbers += 1;
        self.non_empty += 1;
        self.min = self.min.min(x);
        self.max = self.max.max(x);
    }

    /// Adds numbers known to all be numbers (no tagged slots).
    pub fn add_numbers(&mut self, xs: &[f64]) {
        let sum = lane_sum(xs);
        self.add_known_numbers(xs, sum);
    }

    /// Adds a chunk's slots, which may hold non-numbers. One pass when they
    /// are all numbers: a tagged slot is a NaN, so it shows up in the sum.
    pub(crate) fn add_slots(&mut self, chunk: &super::value::Chunk, slots: &[f64]) {
        let sum = lane_sum(slots);
        if sum.is_nan() {
            for &x in slots {
                self.add(chunk.decode(x));
            }
        } else {
            self.add_known_numbers(slots, sum);
        }
    }

    fn add_known_numbers(&mut self, xs: &[f64], sum: f64) {
        const LANES: usize = 8;
        let blocks = xs.chunks_exact(LANES);
        let tail = blocks.remainder();
        if self.sums {
            self.sum += sum;
        }
        if self.extremes {
            let mut lo = [f64::INFINITY; LANES];
            let mut hi = [f64::NEG_INFINITY; LANES];
            for block in blocks {
                for k in 0..LANES {
                    lo[k] = lo[k].min(block[k]);
                    hi[k] = hi[k].max(block[k]);
                }
            }
            for &x in lo.iter().chain(tail) {
                self.min = self.min.min(x);
            }
            for &x in hi.iter().chain(tail) {
                self.max = self.max.max(x);
            }
        }
        let n = xs.len() as u64;
        self.numbers += n;
        self.non_empty += n;
    }

    /// The result of area function `f`.
    pub(crate) fn finish(&self, f: Function) -> Value {
        if let Some(e) = self.error {
            return Value::Error(e);
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "counts of cells are far below 2^52"
        )]
        match f {
            Function::Count => Value::Number(self.non_empty as f64),
            _ if self.numbers == 0 => {
                if f == Function::Sum {
                    Value::Number(0.0)
                } else {
                    Value::Empty
                }
            }
            Function::Sum => Value::number(self.sum),
            Function::Avg => Value::number(self.sum / self.numbers as f64),
            Function::Min => Value::number(self.min),
            Function::Max => Value::number(self.max),
            _ => Value::Error(ErrorKind::Value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ValueRef::{Bool, Empty, Number as N, Text as T};

    fn call1(f: Function, args: &[ValueRef<'_>]) -> Value {
        call(f, args, &Regexes::default())
    }

    fn t(s: &str) -> Value {
        Value::text(s)
    }

    #[test]
    fn every_function_has_a_unique_name() {
        for (f, name, ..) in TABLE {
            assert_eq!(Function::lookup(name), Some(f));
            assert_eq!(f.name(), name);
        }
    }

    #[test]
    fn arithmetic_rules() {
        assert_eq!(binary(BinOp::Add, N(1.0), N(2.0)), Value::Number(3.0));
        assert_eq!(
            binary(BinOp::Div, N(1.0), N(0.0)),
            Value::Error(ErrorKind::Div0)
        );
        assert_eq!(binary(BinOp::Rem, N(7.0), N(4.0)), Value::Number(3.0));
        assert_eq!(
            binary(BinOp::Add, N(2.0), Empty),
            Value::Number(2.0),
            "empty counts as 0"
        );
        assert_eq!(
            binary(BinOp::Add, T("a"), N(1.0)),
            Value::Error(ErrorKind::Value)
        );
        assert_eq!(binary(BinOp::Add, Bool(true), N(1.0)), Value::Number(2.0));
        assert_eq!(
            binary(BinOp::Mul, N(1e308), N(10.0)),
            Value::Error(ErrorKind::Num),
            "overflow is an error, not infinity"
        );
        assert_eq!(
            binary(BinOp::Add, Empty, ValueRef::Error(ErrorKind::Ref)),
            Value::Error(ErrorKind::Ref),
            "errors win over empties"
        );
        assert_eq!(unary(UnOp::Neg, N(2.0)), Value::Number(-2.0));
        assert_eq!(unary(UnOp::Not, Empty), Value::Bool(true));
    }

    #[test]
    fn comparison_and_concat_rules() {
        assert_eq!(binary(BinOp::Lt, N(1.0), N(2.0)), Value::Bool(true));
        assert_eq!(binary(BinOp::Ge, T("b"), T("a")), Value::Bool(true));
        assert_eq!(
            binary(BinOp::Lt, N(1.0), T("a")),
            Value::Error(ErrorKind::Value)
        );
        assert_eq!(binary(BinOp::Gt, Empty, N(1.0)), Value::Bool(false));
        assert_eq!(binary(BinOp::Lt, N(-1.0), Empty), Value::Bool(true));
        assert_eq!(binary(BinOp::Eq, Empty, N(0.0)), Value::Bool(true));
        assert_eq!(binary(BinOp::Lt, Empty, T("a")), Value::Bool(true));
        assert_eq!(binary(BinOp::Eq, Empty, Bool(false)), Value::Bool(true));
        assert_eq!(binary(BinOp::Le, Empty, Empty), Value::Bool(true));
        assert_eq!(binary(BinOp::Eq, N(1.0), T("1")), Value::Bool(false));
        assert_eq!(binary(BinOp::Eq, Empty, T("")), Value::Bool(true));
        assert_eq!(binary(BinOp::Ne, Empty, Empty), Value::Bool(false));
        assert_eq!(binary(BinOp::Concat, T("x"), N(1.5)), t("x1.5"));
        assert_eq!(binary(BinOp::Concat, Empty, Bool(true)), t("true"));
        assert_eq!(binary(BinOp::And, N(1.0), Empty), Value::Bool(false));
        assert_eq!(
            binary(BinOp::Or, T("x"), Bool(true)),
            Value::Error(ErrorKind::Value)
        );
    }

    #[test]
    fn empty_counts_as_zero_in_functions() {
        assert_eq!(call1(Function::Abs, &[Empty]), Value::Number(0.0));
        assert_eq!(call1(Function::Ln, &[Empty]), Value::Error(ErrorKind::Num));
        assert_eq!(call1(Function::Num, &[Empty]), Value::Number(0.0));
        assert_eq!(call1(Function::Len, &[Empty]), Value::Number(0.0));
        assert_eq!(call1(Function::Upper, &[Empty]), t(""));
    }

    #[test]
    fn math_functions() {
        assert_eq!(call1(Function::Abs, &[N(-2.5)]), Value::Number(2.5));
        assert_eq!(call1(Function::Round, &[N(2.5)]), Value::Number(3.0));
        assert_eq!(call1(Function::Round, &[N(-2.5)]), Value::Number(-3.0));
        assert_eq!(
            call1(Function::Round, &[N(1.2345), N(2.0)]),
            Value::Number(1.23)
        );
        assert_eq!(
            call1(Function::Round, &[N(1250.0), N(-2.0)]),
            Value::Number(1300.0)
        );
        assert_eq!(call1(Function::Floor, &[N(-1.5)]), Value::Number(-2.0));
        assert_eq!(call1(Function::Ceil, &[N(1.2)]), Value::Number(2.0));
        assert_eq!(call1(Function::Sqrt, &[N(9.0)]), Value::Number(3.0));
        assert_eq!(
            call1(Function::Sqrt, &[N(-1.0)]),
            Value::Error(ErrorKind::Num)
        );
        assert_eq!(
            call1(Function::Pow, &[N(2.0), N(10.0)]),
            Value::Number(1024.0)
        );
        assert_eq!(call1(Function::Ln, &[N(1.0)]), Value::Number(0.0));
        assert_eq!(call1(Function::Ln, &[N(0.0)]), Value::Error(ErrorKind::Num));
        assert_eq!(call1(Function::Exp, &[N(0.0)]), Value::Number(1.0));
        assert_eq!(call1(Function::Log10, &[N(1000.0)]), Value::Number(3.0));
        assert_eq!(
            call1(Function::Abs, &[T("x")]),
            Value::Error(ErrorKind::Value)
        );
    }

    #[test]
    fn text_functions() {
        assert_eq!(call1(Function::Len, &[T("Zoë")]), Value::Number(3.0));
        assert_eq!(call1(Function::Len, &[N(12.5)]), Value::Number(4.0));
        assert_eq!(call1(Function::Lower, &[T("ÀB")]), t("àb"));
        assert_eq!(call1(Function::Upper, &[T("straße")]), t("STRASSE"));
        assert_eq!(call1(Function::Trim, &[T("  a b ")]), t("a b"));
        assert_eq!(call1(Function::Left, &[T("東京都"), N(2.0)]), t("東京"));
        assert_eq!(call1(Function::Right, &[T("abc"), N(5.0)]), t("abc"));
        assert_eq!(
            call1(Function::Left, &[T("abc"), N(-1.0)]),
            Value::Error(ErrorKind::Value)
        );
        assert_eq!(
            call1(Function::Contains, &[T("abc"), T("b")]),
            Value::Bool(true)
        );
        assert_eq!(
            call1(Function::StartsWith, &[T("abc"), T("ab")]),
            Value::Bool(true)
        );
        assert_eq!(
            call1(Function::EndsWith, &[T("abc"), T("b")]),
            Value::Bool(false)
        );
        assert_eq!(call1(Function::Text, &[N(0.5)]), t("0.5"));
        assert_eq!(call1(Function::Text, &[Empty]), t(""));
        assert_eq!(call1(Function::Num, &[T(" 42 ")]), Value::Number(42.0));
        assert_eq!(
            call1(Function::Num, &[T("4x")]),
            Value::Error(ErrorKind::Value)
        );
    }

    #[test]
    fn regex_functions() {
        assert_eq!(
            call1(Function::Matches, &[T("ab12"), T(r"\d+$")]),
            Value::Bool(true)
        );
        assert_eq!(call1(Function::Extract, &[T("id=42;"), T(r"\d+")]), t("42"));
        assert_eq!(
            call1(Function::Extract, &[T("k=v"), T(r"(\w)=(\w)")]),
            t("k"),
            "the first group by default when there are groups"
        );
        assert_eq!(
            call1(Function::Extract, &[T("k=v"), T(r"(\w)=(\w)"), N(2.0)]),
            t("v")
        );
        assert_eq!(
            call1(Function::Extract, &[T("k=v"), T(r"(\w)=(\w)"), N(0.0)]),
            t("k=v")
        );
        assert_eq!(
            call1(Function::Extract, &[T("abc"), T(r"\d")]),
            Value::Empty
        );
        assert_eq!(
            call1(Function::Extract, &[T("a"), T("a"), N(3.0)]),
            Value::Error(ErrorKind::Value)
        );
        assert_eq!(
            call1(Function::Replace, &[T("a-b-c"), T("-"), T("+")]),
            t("a+b+c")
        );
        assert_eq!(
            call1(Function::Replace, &[T("ab"), T("(a)(b)"), T("$2$1")]),
            t("ba")
        );
        assert_eq!(
            call1(Function::Matches, &[T("a"), T("(")]),
            Value::Error(ErrorKind::Regex)
        );
        let mut cache = Regexes::default();
        cache.insert("x".into(), Regex::new("y").expect("compiles"));
        assert_eq!(
            call(Function::Matches, &[T("y"), T("x")], &cache),
            Value::Bool(true),
            "uses the precompiled pattern"
        );
    }

    #[test]
    fn logic_functions() {
        assert_eq!(
            call1(Function::If, &[Bool(true), N(1.0), N(2.0)]),
            Value::Number(1.0)
        );
        assert_eq!(call1(Function::If, &[N(0.0), N(1.0)]), Value::Empty);
        assert_eq!(
            call1(Function::If, &[T("x"), N(1.0)]),
            Value::Error(ErrorKind::Value)
        );
        assert_eq!(call1(Function::IsEmpty, &[Empty]), Value::Bool(true));
        assert_eq!(
            call1(Function::IsError, &[ValueRef::Error(ErrorKind::Div0)]),
            Value::Bool(true)
        );
        assert_eq!(
            call1(
                Function::Coalesce,
                &[Empty, ValueRef::Error(ErrorKind::Div0), N(3.0)]
            ),
            Value::Number(3.0)
        );
        assert_eq!(call1(Function::Coalesce, &[Empty]), Value::Empty);
    }

    #[test]
    fn folding_areas() {
        let mut a = Agg::default();
        for v in [N(1.0), Empty, T("x"), N(5.0), Bool(true)] {
            a.add(v);
        }
        a.add_numbers(&[2.0, 4.0]);
        assert_eq!(a.finish(Function::Sum), Value::Number(12.0));
        assert_eq!(a.finish(Function::Avg), Value::Number(3.0));
        assert_eq!(a.finish(Function::Min), Value::Number(1.0));
        assert_eq!(a.finish(Function::Max), Value::Number(5.0));
        assert_eq!(a.finish(Function::Count), Value::Number(6.0));
        let xs: Vec<f64> = (1..=21).map(f64::from).collect();
        for f in [
            Function::Sum,
            Function::Avg,
            Function::Min,
            Function::Max,
            Function::Count,
        ] {
            let mut lean = Agg::for_function(f);
            lean.add_numbers(&xs);
            let mut full = Agg::default();
            for &x in &xs {
                full.add(ValueRef::Number(x));
            }
            assert_eq!(lean.finish(f), full.finish(f), "{f:?}");
        }
        let empty = Agg::default();
        assert_eq!(empty.finish(Function::Sum), Value::Number(0.0));
        assert_eq!(empty.finish(Function::Avg), Value::Empty);
        a.add(ValueRef::Error(ErrorKind::Ref));
        assert_eq!(a.finish(Function::Sum), Value::Error(ErrorKind::Ref));
    }
}
