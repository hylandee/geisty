//! Formula values, and the compact form they take in columns.
//!
//! A single value is a [`Value`]. Columns of values (the file's columns as
//! numbers, and formula columns' results) are [`Chunk`]s of 4096 rows: one
//! `f64` per row, where numbers are stored as themselves and every other kind
//! of value is a NaN with a tag in its payload. Text lives in one string per
//! chunk. So a numeric column is a plain `[f64]` that arithmetic can run over
//! directly, and no cell allocates.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::csv::looks_numeric;

/// Rows per chunk of a column.
pub const CHUNK_ROWS: usize = 4096;

/// [`CHUNK_ROWS`] as a row count.
pub const CHUNK_ROWS_U32: u32 = 4096;

/// A formula error, shown in the cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// Division by zero.
    Div0,
    /// A value of the wrong kind, such as text in arithmetic.
    Value,
    /// A reference to a deleted row, column or cell.
    Ref,
    /// A name that is no column.
    Name,
    /// A formula that depends on itself.
    Cycle,
    /// A function given the wrong number of arguments.
    Args,
    /// A regular expression that doesn't compile.
    Regex,
    /// A formula that doesn't parse.
    Syntax,
    /// A number that isn't one (NaN or infinite).
    Num,
}

impl ErrorKind {
    const ALL: [Self; 9] = [
        Self::Div0,
        Self::Value,
        Self::Ref,
        Self::Name,
        Self::Cycle,
        Self::Args,
        Self::Regex,
        Self::Syntax,
        Self::Num,
    ];

    /// The error shown as `name` (`#REF`), as written in a formula.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == name)
    }

    /// How the error is shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Div0 => "#DIV/0",
            Self::Value => "#VALUE",
            Self::Ref => "#REF",
            Self::Name => "#NAME",
            Self::Cycle => "#CYCLE",
            Self::Args => "#ARGS",
            Self::Regex => "#REGEX",
            Self::Syntax => "#SYNTAX",
            Self::Num => "#NUM",
        }
    }

    fn code(self) -> u32 {
        Self::ALL
            .iter()
            .position(|&e| e == self)
            .and_then(|i| u32::try_from(i).ok())
            .unwrap_or(0)
    }

    fn from_code(code: u32) -> Self {
        Self::ALL.get(code as usize).copied().unwrap_or(Self::Num)
    }
}

/// One value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// No value: an empty cell.
    Empty,
    /// A number. Never NaN or infinite (those become [`ErrorKind::Num`]).
    Number(f64),
    /// Text.
    Text(Arc<str>),
    /// A truth value.
    Bool(bool),
    /// An error.
    Error(ErrorKind),
}

/// A value borrowed from a chunk or a cell, without allocating.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueRef<'a> {
    /// No value.
    Empty,
    /// A number.
    Number(f64),
    /// Text.
    Text(&'a str),
    /// A truth value.
    Bool(bool),
    /// An error.
    Error(ErrorKind),
}

impl Value {
    /// A number, or [`ErrorKind::Num`] if `x` isn't finite.
    pub fn number(x: f64) -> Self {
        if x.is_finite() {
            Self::Number(x)
        } else {
            Self::Error(ErrorKind::Num)
        }
    }

    /// Text.
    pub fn text(s: &str) -> Self {
        Self::Text(Arc::from(s))
    }

    /// Borrows this value.
    pub fn as_ref(&self) -> ValueRef<'_> {
        match self {
            Self::Empty => ValueRef::Empty,
            Self::Number(x) => ValueRef::Number(*x),
            Self::Text(s) => ValueRef::Text(s),
            Self::Bool(b) => ValueRef::Bool(*b),
            Self::Error(e) => ValueRef::Error(*e),
        }
    }
}

impl<'a> ValueRef<'a> {
    /// The value of a cell holding `text`: empty, a number if it reads as
    /// one, else text. Text from a file never becomes a truth value.
    pub fn from_cell_text(text: &'a str) -> Self {
        if text.is_empty() {
            Self::Empty
        } else if looks_numeric(text.as_bytes()) {
            text.trim()
                .trim_start_matches('+')
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite())
                .map_or(Self::Text(text), Self::Number)
        } else {
            Self::Text(text)
        }
    }

    /// An owned copy.
    pub fn to_value(self) -> Value {
        match self {
            Self::Empty => Value::Empty,
            Self::Number(x) => Value::Number(x),
            Self::Text(s) => Value::text(s),
            Self::Bool(b) => Value::Bool(b),
            Self::Error(e) => Value::Error(e),
        }
    }

    /// Appends how the value is shown in a cell and written to CSV.
    pub fn write_display(self, out: &mut String) {
        match self {
            Self::Empty => {}
            Self::Number(x) => write_number(x, out),
            Self::Text(s) => out.push_str(s),
            Self::Bool(b) => out.push_str(if b { "true" } else { "false" }),
            Self::Error(e) => out.push_str(e.as_str()),
        }
    }
}

/// Appends a number the way geisty shows it: integers in full, other numbers
/// to 15 significant digits with trailing zeros dropped, so `0.1 + 0.2`
/// shows as `0.3`. Very large and very small numbers use an exponent.
pub fn write_number(x: f64, out: &mut String) {
    if x == 0.0 {
        out.push('0');
        return;
    }
    let magnitude = x.abs();
    if !(1e-6..1e15).contains(&magnitude) {
        let start = out.len();
        let _ = write!(out, "{x:.14e}");
        // Trim the mantissa's trailing zeros: "1.50000000000000e20" -> "1.5e20".
        if let Some(e) = out[start..].find('e') {
            let e = start + e;
            let exponent = out[e..].to_owned();
            out.truncate(e);
            trim_fraction(out, start);
            out.push_str(&exponent);
        }
        return;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "log10 of a magnitude in 1e-6..1e15 is a small integer"
    )]
    let digits_before = magnitude.log10().floor() as i32 + 1;
    let decimals = usize::try_from((15 - digits_before).clamp(0, 20)).unwrap_or(0);
    let start = out.len();
    let _ = write!(out, "{x:.decimals$}");
    trim_fraction(out, start);
    if &out[start..] == "-0" {
        out.replace_range(start.., "0");
    }
}

/// Drops trailing zeros after a decimal point, and the point if nothing is
/// left after it.
fn trim_fraction(out: &mut String, start: usize) {
    if out[start..].contains('.') {
        let trimmed = out.trim_end_matches('0').len();
        out.truncate(trimmed);
        if out.ends_with('.') {
            out.pop();
        }
    }
}

// ----- Chunks -----

/// Marks our NaNs: a quiet NaN with this in bits 40..48. Arithmetic never
/// produces it, so a NaN without it is a real NaN (an error).
const MARK: u64 = 0x7FF8_0000_0000_0000 | (0xA5 << 40);
const KIND_SHIFT: u32 = 32;
const EMPTY: u64 = MARK | (1 << KIND_SHIFT);
const TEXT: u64 = MARK | (2 << KIND_SHIFT);
const BOOL: u64 = MARK | (3 << KIND_SHIFT);
const ERROR: u64 = MARK | (4 << KIND_SHIFT);
const KIND_MASK: u64 = 0xFFFF_FFFF_0000_0000;

/// The slot of an empty value.
pub(crate) const EMPTY_SLOT: f64 = f64::from_bits(EMPTY);

/// Up to [`CHUNK_ROWS`] values, one `f64` slot each (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chunk {
    slots: Vec<f64>,
    text: String,
    /// End offset in `text` of each text value, in order.
    ends: Vec<u32>,
}

impl Chunk {
    /// An empty chunk with room for `n` values.
    pub fn with_capacity(n: usize) -> Self {
        Self {
            slots: Vec::with_capacity(n),
            text: String::new(),
            ends: Vec::new(),
        }
    }

    /// A chunk of `n` empty values.
    pub fn empty(n: usize) -> Self {
        Self {
            slots: vec![EMPTY_SLOT; n],
            ..Self::default()
        }
    }

    /// Number of values.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the chunk holds no values.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The raw slots: numbers as themselves, anything else as a tagged NaN.
    pub(crate) fn slots(&self) -> &[f64] {
        &self.slots
    }

    /// Whether every value is a number, so `slots` can be used directly.
    pub(crate) fn all_numbers(&self) -> bool {
        self.slots.iter().all(|x| !x.is_nan())
    }

    /// Appends a value.
    pub fn push(&mut self, value: ValueRef<'_>) {
        let slot = match value {
            ValueRef::Number(x) if x.is_finite() => x,
            ValueRef::Number(_) => tag(ERROR, ErrorKind::Num.code()),
            ValueRef::Empty => EMPTY_SLOT,
            ValueRef::Text(s) => {
                let index = u32::try_from(self.ends.len()).expect("a chunk holds 4096 values");
                self.text.push_str(s);
                self.ends
                    .push(u32::try_from(self.text.len()).expect("chunk text under 4 GiB"));
                tag(TEXT, index)
            }
            ValueRef::Bool(b) => tag(BOOL, u32::from(b)),
            ValueRef::Error(e) => tag(ERROR, e.code()),
        };
        self.slots.push(slot);
    }

    /// Empties the value at `i` (its text, if any, stays unused in the chunk).
    pub(crate) fn set_empty(&mut self, i: usize) {
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = EMPTY_SLOT;
        }
    }

    /// Appends a slot from arithmetic: a number, or NaN for an error.
    pub(crate) fn push_slot(&mut self, x: f64) {
        self.slots.push(x);
    }

    /// The value at `i`.
    pub fn get(&self, i: usize) -> ValueRef<'_> {
        let Some(&slot) = self.slots.get(i) else {
            return ValueRef::Empty;
        };
        self.decode(slot)
    }

    /// Reads a slot of this chunk.
    pub(crate) fn decode(&self, slot: f64) -> ValueRef<'_> {
        if !slot.is_nan() {
            return ValueRef::Number(slot);
        }
        let bits = slot.to_bits();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the payload is the low 32 bits"
        )]
        let payload = bits as u32;
        match bits & KIND_MASK {
            EMPTY => ValueRef::Empty,
            TEXT => {
                let i = payload as usize;
                let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
                ValueRef::Text(&self.text[start..self.ends[i] as usize])
            }
            BOOL => ValueRef::Bool(payload != 0),
            ERROR => ValueRef::Error(ErrorKind::from_code(payload)),
            _ => ValueRef::Error(ErrorKind::Num),
        }
    }
}

impl Chunk {
    /// Appends the chunk's bytes for a `.geisty` file: the count, each slot's
    /// bits, the text and the text ends, all little-endian. The slot tags
    /// above are part of the file format: changing them needs a new format
    /// version.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let count = |n: usize| u32::try_from(n).expect("a chunk holds 4096 values");
        out.extend_from_slice(&count(self.slots.len()).to_le_bytes());
        for slot in &self.slots {
            out.extend_from_slice(&slot.to_bits().to_le_bytes());
        }
        out.extend_from_slice(&count(self.text.len()).to_le_bytes());
        out.extend_from_slice(self.text.as_bytes());
        out.extend_from_slice(&count(self.ends.len()).to_le_bytes());
        for end in &self.ends {
            out.extend_from_slice(&end.to_le_bytes());
        }
    }

    /// Reads [`Chunk::encode`]'s bytes. `None` if they are damaged: anything
    /// that would make reading a value fail is checked here.
    pub(crate) fn decode_bytes(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        let n = r.u32()? as usize;
        if n > CHUNK_ROWS {
            return None;
        }
        let slots: Vec<f64> = (0..n)
            .map(|_| r.u64().map(f64::from_bits))
            .collect::<Option<_>>()?;
        let text_len = r.u32()? as usize;
        let text = std::str::from_utf8(r.take(text_len)?).ok()?.to_owned();
        let ends_len = r.u32()? as usize;
        let ends: Vec<u32> = (0..ends_len).map(|_| r.u32()).collect::<Option<_>>()?;
        if !r.0.is_empty() {
            return None;
        }
        let mut last = 0;
        for &end in &ends {
            if end < last || !text.is_char_boundary(end as usize) {
                return None;
            }
            last = end;
        }
        let texts_ok = slots.iter().all(|&slot| {
            let bits = slot.to_bits();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the payload is the low 32 bits"
            )]
            let payload = bits as u32;
            !slot.is_nan() || bits & KIND_MASK != TEXT || (payload as usize) < ends.len()
        });
        texts_ok.then_some(Self { slots, text, ends })
    }
}

/// Reads little-endian numbers from the front of a slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

fn tag(kind: u64, payload: u32) -> f64 {
    f64::from_bits(kind | u64::from(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(x: f64) -> String {
        let mut s = String::new();
        write_number(x, &mut s);
        s
    }

    #[test]
    fn numbers_show_without_float_noise() {
        assert_eq!(shown(0.1 + 0.2), "0.3");
        assert_eq!(shown(3.0), "3");
        assert_eq!(shown(-42.1), "-42.1");
        assert_eq!(shown(1250.5), "1250.5");
        assert_eq!(shown(1.0 / 3.0), "0.333333333333333");
        assert_eq!(shown(123_456_789_012.0), "123456789012");
        assert_eq!(shown(1.5e20), "1.5e20");
        assert_eq!(shown(2.5e-9), "2.5e-9");
        assert_eq!(shown(-0.0), "0");
        assert_eq!(shown(-1e-20 * 0.0), "0");
    }

    #[test]
    fn cell_text_reads_as_numbers_or_text() {
        assert_eq!(ValueRef::from_cell_text(""), ValueRef::Empty);
        assert_eq!(ValueRef::from_cell_text(" 12.5 "), ValueRef::Number(12.5));
        assert_eq!(ValueRef::from_cell_text("+3"), ValueRef::Number(3.0));
        assert_eq!(ValueRef::from_cell_text("1e3"), ValueRef::Number(1000.0));
        assert_eq!(ValueRef::from_cell_text("true"), ValueRef::Text("true"));
        assert_eq!(ValueRef::from_cell_text("12a"), ValueRef::Text("12a"));
    }

    #[test]
    fn chunks_hold_every_kind_of_value() {
        let mut c = Chunk::with_capacity(8);
        let values = [
            ValueRef::Number(1.5),
            ValueRef::Empty,
            ValueRef::Text("héllo"),
            ValueRef::Bool(true),
            ValueRef::Error(ErrorKind::Div0),
            ValueRef::Text(""),
            ValueRef::Text("x"),
            ValueRef::Number(f64::NAN),
        ];
        for v in values {
            c.push(v);
        }
        for (i, v) in values.iter().enumerate().take(7) {
            assert_eq!(c.get(i), *v);
        }
        assert_eq!(c.get(7), ValueRef::Error(ErrorKind::Num));
        assert!(!c.all_numbers());
        assert_eq!(c.decode(f64::NAN), ValueRef::Error(ErrorKind::Num));
    }

    #[test]
    fn chunks_encode_and_decode() {
        let mut c = Chunk::with_capacity(5);
        for v in [
            ValueRef::Number(1.5),
            ValueRef::Text("héllo"),
            ValueRef::Empty,
            ValueRef::Text(""),
            ValueRef::Error(ErrorKind::Ref),
        ] {
            c.push(v);
        }
        let mut bytes = Vec::new();
        c.encode(&mut bytes);
        let back = Chunk::decode_bytes(&bytes).expect("decodes");
        let mut again = Vec::new();
        back.encode(&mut again);
        assert_eq!(again, bytes);
        assert_eq!(back.get(1), ValueRef::Text("héllo"));
        assert_eq!(back.get(4), ValueRef::Error(ErrorKind::Ref));
        assert_eq!(Chunk::decode_bytes(&bytes[..bytes.len() - 1]), None);
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Chunk::decode_bytes(&longer), None);
        // The tags are part of the .geisty format.
        assert_eq!(EMPTY_SLOT.to_bits(), 0x7FF8_A501_0000_0000);
    }
}
