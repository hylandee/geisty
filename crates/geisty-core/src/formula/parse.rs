//! Formula syntax: text to an expression tree.
//!
//! ```text
//! expr    := or
//! or      := and ("||" and)*
//! and     := cmp ("&&" cmp)*
//! cmp     := concat (("==" | "!=" | "<" | "<=" | ">" | ">=") concat)*
//! concat  := sum (".." sum)*
//! sum     := product (("+" | "-") product)*
//! product := unary (("*" | "/" | "%") unary)*
//! unary   := ("-" | "!") unary | primary
//! primary := number | "string" | true | false | A1 | A1:B9
//!          | name | {name with spaces} | func(args) | (expr)
//! ```
//!
//! Cell references are uppercase letters then a row number (`B2`), and always
//! absolute. A lowercase or underscored word is a column name (`price`),
//! looked up in the header row when the formula is bound.

use std::fmt;
use std::sync::Arc;

use super::func::Function;
use super::value::{ErrorKind, Value};
use crate::coord::{Col, Row};

/// A cell position as written in a formula: 0-based row and column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Addr {
    /// Row index.
    pub row: u32,
    /// Column index.
    pub col: u32,
    /// Which parts were written with `$`.
    pub pin: Pin,
}

impl Addr {
    /// A relative address (no `$`).
    pub fn new(row: u32, col: u32) -> Self {
        Self {
            row,
            col,
            pin: Pin::default(),
        }
    }
}

/// Which parts of a cell address are absolute (`$A$1`). Relative parts move
/// when a formula is copied to another cell; absolute ones don't. Either kind
/// follows its row or column when rows and columns move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pin {
    /// `A$1`: the row is absolute.
    pub row: bool,
    /// `$A1`: the column is absolute.
    pub col: bool,
}

/// A unary operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    /// `-x`
    Neg,
    /// `!x`
    Not,
}

/// A binary operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%` (remainder)
    Rem,
    /// `..` (join as text)
    Concat,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `&&`
    And,
    /// `||`
    Or,
}

impl BinOp {
    /// How the operator is written.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Concat => "..",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::And => "&&",
            Self::Or => "||",
        }
    }

    /// Binding power: higher binds tighter.
    pub(crate) fn power(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge => 3,
            Self::Concat => 4,
            Self::Add | Self::Sub => 5,
            Self::Mul | Self::Div | Self::Rem => 6,
        }
    }
}

/// A parsed formula, with references still as written.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    /// A literal.
    Lit(Value),
    /// A single cell.
    Cell(Addr),
    /// A rectangle of cells, corners inclusive.
    Range(Addr, Addr),
    /// A column by name.
    Name(Box<str>),
    /// A unary operation.
    Unary(UnOp, Box<Expr>),
    /// A binary operation.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// A function call.
    Call(Function, Vec<Expr>),
}

/// Why a formula didn't parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset in the formula where the problem is.
    pub at: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at character {})", self.message, self.at + 1)
    }
}

impl std::error::Error for ParseError {}

/// Parses a formula (without its leading `=`).
pub fn parse(source: &str) -> Result<Expr, ParseError> {
    let tokens = lex(source)?;
    let mut p = Parser {
        tokens: &tokens,
        pos: 0,
        end: source.len(),
    };
    let expr = p.expr(0)?;
    match p.peek() {
        None => Ok(expr),
        Some(t) => Err(p.error_at(t.at, "expected an operator or the end")),
    }
}

// ----- Lexing -----

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Word(String),
    Braced(String),
    Sym(&'static str),
    /// An error written as a value: `#REF`.
    Error(ErrorKind),
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    at: usize,
}

const SYMBOLS: [&str; 19] = [
    "==", "!=", "<=", ">=", "&&", "||", "..", "+", "-", "*", "/", "%", "<", ">", "!", "(", ")",
    ",", ":",
];

fn lex(src: &str) -> Result<Vec<Token>, ParseError> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let at = i;
        let tok = if b.is_ascii_whitespace() {
            i += 1;
            continue;
        } else if b.is_ascii_digit()
            || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let (x, len) = lex_number(&src[i..]).ok_or_else(|| ParseError {
                at,
                message: "bad number".into(),
            })?;
            i += len;
            Tok::Num(x)
        } else if b == b'"' {
            let (s, len) = lex_string(&src[i..]).ok_or_else(|| ParseError {
                at,
                message: "unclosed string".into(),
            })?;
            i += len;
            Tok::Str(s)
        } else if b == b'{' {
            let close = src[i..].find('}').ok_or_else(|| ParseError {
                at,
                message: "unclosed {".into(),
            })?;
            let name = src[i + 1..i + close].trim().to_owned();
            i += close + 1;
            Tok::Braced(name)
        } else if b == b'#' {
            let len = 1 + src[i + 1..]
                .bytes()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'/')
                .count();
            let name = &src[i..i + len];
            i += len;
            Tok::Error(ErrorKind::from_name(name).ok_or_else(|| ParseError {
                at,
                message: format!("no error called {name}"),
            })?)
        } else if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let len = src[i..]
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$')
                .count();
            i += len;
            Tok::Word(src[at..i].to_owned())
        } else if let Some(sym) = SYMBOLS.iter().find(|s| src[i..].starts_with(**s)) {
            i += sym.len();
            Tok::Sym(sym)
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            return Err(ParseError {
                at,
                message: format!("unexpected '{ch}'"),
            });
        };
        out.push(Token { tok, at });
    }
    Ok(out)
}

/// A number at the start of `s`: digits, an optional fraction, an optional
/// exponent. Returns it and its length.
fn lex_number(s: &str) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut len = digits(0);
    // A fraction, but not the `..` operator.
    if b.get(len) == Some(&b'.') && b.get(len + 1) != Some(&b'.') {
        len += 1 + digits(len + 1);
    }
    if matches!(b.get(len), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(len + 1), Some(b'+' | b'-')));
        let exp = digits(len + 1 + sign);
        if exp > 0 {
            len += 1 + sign + exp;
        }
    }
    s[..len].parse().ok().map(|x| (x, len))
}

/// A `"string"` at the start of `s`, with `\"`, `\\`, `\n` and `\t` escapes.
/// Any other backslash is kept, so regexes read naturally: `"\d+"`.
/// Returns its text and its length including quotes.
fn lex_string(s: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, i + 1)),
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '"' | '\\' => out.push(e),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            c => out.push(c),
        }
    }
    None
}

// ----- Parsing -----

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    end: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn here(&self) -> usize {
        self.peek().map_or(self.end, |t| t.at)
    }

    fn error_at(&self, at: usize, message: &str) -> ParseError {
        let _ = self;
        ParseError {
            at,
            message: message.to_owned(),
        }
    }

    fn eat(&mut self, sym: &str) -> bool {
        if matches!(self.peek(), Some(Token { tok: Tok::Sym(s), .. }) if *s == sym) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, sym: &str) -> Result<(), ParseError> {
        if self.eat(sym) {
            Ok(())
        } else {
            Err(self.error_at(self.here(), &format!("expected '{sym}'")))
        }
    }

    fn binop(&self) -> Option<BinOp> {
        let Some(Token {
            tok: Tok::Sym(s), ..
        }) = self.peek()
        else {
            return None;
        };
        Some(match *s {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            "/" => BinOp::Div,
            "%" => BinOp::Rem,
            ".." => BinOp::Concat,
            "==" => BinOp::Eq,
            "!=" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            "&&" => BinOp::And,
            "||" => BinOp::Or,
            _ => return None,
        })
    }

    /// Precedence climbing: parses operators binding tighter than `min`.
    fn expr(&mut self, min: u8) -> Result<Expr, ParseError> {
        let mut left = self.unary()?;
        while let Some(op) = self.binop() {
            if op.power() <= min {
                break;
            }
            self.pos += 1;
            let right = self.expr(op.power())?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        if self.eat("-") {
            return Ok(match self.unary()? {
                Expr::Lit(Value::Number(x)) => Expr::Lit(Value::Number(-x)),
                e => Expr::Unary(UnOp::Neg, Box::new(e)),
            });
        }
        if self.eat("!") {
            return Ok(Expr::Unary(UnOp::Not, Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        let Some(token) = self.peek().cloned() else {
            return Err(self.error_at(self.end, "unexpected end of formula"));
        };
        self.pos += 1;
        match token.tok {
            Tok::Num(x) => Ok(Expr::Lit(Value::Number(x))),
            Tok::Error(e) => Ok(Expr::Lit(Value::Error(e))),
            Tok::Str(s) => Ok(Expr::Lit(Value::Text(Arc::from(s)))),
            Tok::Braced(name) => Ok(Expr::Name(name.into())),
            Tok::Sym("(") => {
                let e = self.expr(0)?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Sym(s) => Err(self.error_at(token.at, &format!("unexpected '{s}'"))),
            Tok::Word(word) => self.word(&word, token.at),
        }
    }

    fn word(&mut self, word: &str, at: usize) -> Result<Expr, ParseError> {
        if self.eat("(") {
            let f = Function::lookup(word)
                .ok_or_else(|| self.error_at(at, &format!("no function called {word}")))?;
            let args = self.args()?;
            let (min, max) = f.arity();
            if args.len() < min || args.len() > max {
                return Err(self.error_at(at, &arity_message(f, min, max)));
            }
            return Ok(Expr::Call(f, args));
        }
        match word {
            "true" => return Ok(Expr::Lit(Value::Bool(true))),
            "false" => return Ok(Expr::Lit(Value::Bool(false))),
            _ => {}
        }
        let Some(first) = cell_addr(word) else {
            if word.contains('$') {
                return Err(self.error_at(at, &format!("{word} isn't a cell")));
            }
            return Ok(Expr::Name(word.into()));
        };
        if !self.eat(":") {
            return Ok(Expr::Cell(first));
        }
        let at = self.here();
        match self.peek().map(|t| &t.tok) {
            Some(Tok::Word(w)) => {
                let second =
                    cell_addr(w).ok_or_else(|| self.error_at(at, "expected a cell after ':'"))?;
                self.pos += 1;
                Ok(range(first, second))
            }
            _ => Err(self.error_at(at, "expected a cell after ':'")),
        }
    }

    fn args(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut args = Vec::new();
        if self.eat(")") {
            return Ok(args);
        }
        loop {
            args.push(self.expr(0)?);
            if self.eat(")") {
                return Ok(args);
            }
            self.expect(",")?;
        }
    }
}

fn arity_message(f: Function, min: usize, max: usize) -> String {
    let name = f.name();
    if min == max {
        format!(
            "{name} takes {min} argument{}",
            if min == 1 { "" } else { "s" }
        )
    } else if max == usize::MAX {
        format!(
            "{name} takes at least {min} argument{}",
            if min == 1 { "" } else { "s" }
        )
    } else {
        format!("{name} takes {min} to {max} arguments")
    }
}

/// `B2` as a cell position: uppercase letters then a row number from 1.
/// A range with its corners put in order: top-left, then bottom-right. Each
/// row and column keeps its own `$`.
fn range(a: Addr, b: Addr) -> Expr {
    let (top, bottom) = if a.row <= b.row { (a, b) } else { (b, a) };
    let (left, right) = if a.col <= b.col { (a, b) } else { (b, a) };
    let corner = |r: Addr, c: Addr| Addr {
        row: r.row,
        col: c.col,
        pin: Pin {
            row: r.pin.row,
            col: c.pin.col,
        },
    };
    Expr::Range(corner(top, left), corner(bottom, right))
}

/// `A1`, `$A1`, `A$1` or `$A$1`.
fn cell_addr(word: &str) -> Option<Addr> {
    let (pin_col, word) = match word.strip_prefix('$') {
        Some(rest) => (true, rest),
        None => (false, word),
    };
    let letters = word.bytes().take_while(u8::is_ascii_uppercase).count();
    let (col, row) = word.split_at(letters);
    let (pin_row, row) = match row.strip_prefix('$') {
        Some(rest) => (true, rest),
        None => (false, row),
    };
    if row.is_empty() || !row.bytes().all(|b| b.is_ascii_digit()) || row.starts_with('0') {
        return None;
    }
    let row: u32 = row.parse().ok()?;
    Some(Addr {
        row: row - 1,
        col: Col::from_name(col)?.0,
        pin: Pin {
            row: pin_row,
            col: pin_col,
        },
    })
}

/// Moves the relative parts of the cell addresses in formula `source` by
/// `rows` and `cols`, as when a formula is copied that far: `A1 + $B$1`
/// moved down one is `A2 + $B$1`. An address moved off the sheet becomes
/// `#REF`. Everything else is kept as written. Text that doesn't lex is
/// returned as it is.
pub fn shift_refs(source: &str, rows: i64, cols: i64) -> String {
    let Ok(tokens) = lex(source) else {
        return source.to_owned();
    };
    let mut out = String::with_capacity(source.len());
    let mut copied = 0;
    for token in tokens {
        let Tok::Word(word) = &token.tok else {
            continue;
        };
        let Some(addr) = cell_addr(word) else {
            continue;
        };
        out.push_str(&source[copied..token.at]);
        copied = token.at + word.len();
        let moved = |pos: u32, pinned: bool, by: i64| {
            if pinned {
                Some(pos)
            } else {
                u32::try_from(i64::from(pos) + by).ok()
            }
        };
        match (
            moved(addr.row, addr.pin.row, rows),
            moved(addr.col, addr.pin.col, cols),
        ) {
            (Some(row), Some(col)) => write_addr(Addr { row, col, ..addr }, &mut out),
            _ => out.push_str(ErrorKind::Ref.as_str()),
        }
    }
    out.push_str(&source[copied..]);
    out
}

/// Writes an address as `A1`, with `$` where pinned.
fn write_addr(a: Addr, out: &mut String) {
    if a.pin.col {
        out.push('$');
    }
    Col(a.col).write_name(out);
    if a.pin.row {
        out.push('$');
    }
    Row(a.row).write_name(out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(x: f64) -> Expr {
        Expr::Lit(Value::Number(x))
    }

    fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
        Expr::Binary(op, Box::new(a), Box::new(b))
    }

    fn name(n: &str) -> Expr {
        Expr::Name(n.into())
    }

    #[test]
    fn precedence_and_associativity() {
        assert_eq!(
            parse("1 + 2 * 3").expect("parses"),
            bin(BinOp::Add, num(1.0), bin(BinOp::Mul, num(2.0), num(3.0)))
        );
        assert_eq!(
            parse("10 - 3 - 2").expect("parses"),
            bin(BinOp::Sub, bin(BinOp::Sub, num(10.0), num(3.0)), num(2.0))
        );
        assert_eq!(
            parse("a > 1 && b < 2 || c").expect("parses"),
            bin(
                BinOp::Or,
                bin(
                    BinOp::And,
                    bin(BinOp::Gt, name("a"), num(1.0)),
                    bin(BinOp::Lt, name("b"), num(2.0))
                ),
                name("c")
            )
        );
        assert_eq!(
            parse("first .. \" \" .. last").expect("parses"),
            bin(
                BinOp::Concat,
                bin(BinOp::Concat, name("first"), Expr::Lit(Value::text(" "))),
                name("last")
            )
        );
        assert_eq!(
            parse("(1 + 2) * -3").expect("parses"),
            bin(BinOp::Mul, bin(BinOp::Add, num(1.0), num(2.0)), num(-3.0))
        );
        assert_eq!(
            parse("!-x").expect("parses"),
            Expr::Unary(
                UnOp::Not,
                Box::new(Expr::Unary(UnOp::Neg, Box::new(name("x"))))
            )
        );
    }

    #[test]
    fn references_names_and_literals() {
        assert_eq!(parse("B2").expect("parses"), Expr::Cell(Addr::new(1, 1)));
        assert_eq!(
            parse("C9:A2").expect("parses"),
            Expr::Range(Addr::new(1, 0), Addr::new(8, 2)),
            "corners are normalised"
        );
        assert_eq!(
            parse("b2").expect("parses"),
            name("b2"),
            "lowercase is a name"
        );
        assert_eq!(parse("{first name}").expect("parses"), name("first name"));
        assert_eq!(parse("_x1").expect("parses"), name("_x1"));
        assert_eq!(parse("A0").expect("parses"), name("A0"), "rows start at 1");
        assert_eq!(parse("true").expect("parses"), Expr::Lit(Value::Bool(true)));
        assert_eq!(parse(".5e1").expect("parses"), num(5.0));
        assert_eq!(
            parse("1..2").expect("parses"),
            bin(BinOp::Concat, num(1.0), num(2.0))
        );
        assert_eq!(
            parse(r#""a \"q\" \\ \n""#).expect("parses"),
            Expr::Lit(Value::text("a \"q\" \\ \n"))
        );
        assert_eq!(
            parse(r#""\d+\.\w""#).expect("parses"),
            Expr::Lit(Value::text(r"\d+\.\w")),
            "other backslashes are kept for regexes"
        );
    }

    #[test]
    fn calls_check_their_arguments() {
        assert_eq!(
            parse("sum(B2:B9, 1)").expect("parses"),
            Expr::Call(
                Function::Sum,
                vec![Expr::Range(Addr::new(1, 1), Addr::new(8, 1)), num(1.0)]
            )
        );
        assert_eq!(
            parse("if(x, 1)").expect("parses"),
            Expr::Call(Function::If, vec![name("x"), num(1.0)])
        );
        let e = parse("abs(1, 2)").expect_err("too many");
        assert_eq!(e.message, "abs takes 1 argument");
        let e = parse("nope(1)").expect_err("unknown");
        assert_eq!(e.message, "no function called nope");
        assert_eq!(e.at, 0);
    }

    #[test]
    fn errors_say_where() {
        for (src, at, message) in [
            ("1 +", 3, "unexpected end of formula"),
            ("(1", 2, "expected ')'"),
            ("1 2", 2, "expected an operator or the end"),
            ("\"abc", 0, "unclosed string"),
            ("A1:", 3, "expected a cell after ':'"),
            ("1 # 2", 2, "no error called #"),
            ("sum(1,", 6, "unexpected end of formula"),
        ] {
            let e = parse(src).expect_err(src);
            assert_eq!((e.at, e.message.as_str()), (at, message), "{src}");
        }
    }

    #[test]
    fn copying_moves_relative_parts_only() {
        assert_eq!(shift_refs("A1 + $B$1", 1, 0), "A2 + $B$1");
        assert_eq!(
            shift_refs("sum(A1:A3) .. \"B2\"", 2, 1),
            "sum(B3:B5) .. \"B2\""
        );
        assert_eq!(shift_refs("$A1*A$1", 3, 2), "$A4*C$1");
        assert_eq!(
            shift_refs("{A1} + price + log10(B2)", 1, 1),
            "{A1} + price + log10(C3)"
        );
        assert_eq!(shift_refs("A2 - B1", -1, 0), "A1 - #REF");
        assert_eq!(shift_refs("1 + \"unclosed", 1, 1), "1 + \"unclosed");
        assert_eq!(
            parse("$A$1").map_err(|e| e.message),
            Ok(Expr::Cell(Addr {
                row: 0,
                col: 0,
                pin: Pin {
                    row: true,
                    col: true
                },
            }))
        );
        assert!(parse("#NOPE").is_err());
    }
}
