//! Writing `.geisty` files (see the module docs in `store`).

use std::io::{self, Seek, SeekFrom, Write};

use rayon::prelude::*;

use super::{
    CHUNK_ENTRY, DATA, FORMULAS, Fill, HEADER_LEN, MAGIC, REQUIRED, SHEET, SHEET_HEAD,
    StoredFormula, TABLE_ENTRY, VERSION, VIEW,
};
use crate::formula::{CHUNK_ROWS, Chunk, ValueRef, write_number};

/// A sheet to write, read row by row from any thread.
pub trait RowSource: Sync {
    /// Scratch space one thread reuses from row to row.
    type Scratch: Default + Send;

    /// Number of rows.
    fn rows(&self) -> u32;

    /// Number of columns.
    fn cols(&self) -> u32;

    /// Calls `cell` with each non-empty cell of `row` to store, in any
    /// order, for the columns `wanted` marks (others may be skipped). Formula
    /// cells are left out: they are written as formulas.
    fn row(
        &self,
        row: u32,
        wanted: &[bool],
        scratch: &mut Self::Scratch,
        cell: &mut dyn FnMut(u32, Cell<'_>),
    );

    /// Column `col`'s chunk `k` already compressed in this format, if it can
    /// be copied as it is (from a `.geisty` file, untouched).
    fn raw_chunk(&self, col: u32, k: usize) -> Option<(&[u8], Fill)> {
        let _ = (col, k);
        None
    }
}

/// A cell to store.
#[derive(Clone, Copy, Debug)]
pub enum Cell<'a> {
    /// Its text, as typed or read from a CSV.
    Text(&'a str),
    /// A value read from another `.geisty` file, already in stored form.
    Stored(ValueRef<'a>),
}

/// Everything but the cells.
#[derive(Clone, Debug, Default)]
pub struct Extra {
    /// Whether the first row is a header.
    pub header: bool,
    /// Cursor row and column.
    pub cursor: (u32, u32),
    /// Cell formulas.
    pub formulas: Vec<StoredFormula>,
    /// Column formulas: column position and source.
    pub col_formulas: Vec<(u32, String)>,
}

/// How many 4096-row blocks are compressed in parallel before being
/// written: bounds memory while keeping every core busy.
const BATCH: usize = 64;

/// zstd's fastest regular level: saving runs at about disk speed.
const LEVEL: i32 = 1;

/// A compressed chunk and what it holds.
type Frame = (Vec<u8>, Fill);
/// Writes `src` and `extra` as a `.geisty` file. Returns the bytes written.
pub fn write<S: RowSource, W: Write + Seek>(
    src: &S,
    extra: &Extra,
    out: &mut W,
) -> io::Result<u64> {
    let rows = src.rows();
    let cols = src.cols() as usize;
    let blocks = (rows as usize).div_ceil(CHUNK_ROWS);
    let sections = 4u32;
    let head_len = HEADER_LEN + TABLE_ENTRY * sections as usize;
    let data_start = head_len as u64;

    // Placeholder header and table; rewritten once offsets are known.
    out.write_all(&vec![0; head_len])?;
    let mut pos = data_start;
    // Index entries, block-major as produced: (offset, len, fill).
    let mut index: Vec<(u64, u32, Fill)> = vec![(0, 0, Fill::Empty); blocks * cols];
    for batch in (0..blocks).step_by(BATCH) {
        let end = (batch + BATCH).min(blocks);
        let done: Vec<io::Result<Vec<Frame>>> = (batch..end)
            .into_par_iter()
            .map_init(
                || (S::Scratch::default(), Vec::new(), Vec::new()),
                |(scratch, texts, raw), k| block(src, k, cols, scratch, texts, raw),
            )
            .collect();
        for (k, chunks) in (batch..end).zip(done) {
            for (c, (frame, fill)) in chunks?.into_iter().enumerate() {
                let len = u32::try_from(frame.len())
                    .map_err(|_| io::Error::other("a compressed chunk over 4 GiB"))?;
                out.write_all(&frame)?;
                index[c * blocks + k] = (pos, len, fill);
                pos += u64::from(len);
            }
        }
    }
    let data_len = pos - data_start;

    let mut sheet = Vec::with_capacity(SHEET_HEAD + index.len() * CHUNK_ENTRY);
    put32(&mut sheet, rows);
    put32(&mut sheet, src.cols());
    put32(&mut sheet, crate::formula::CHUNK_ROWS_U32);
    put32(&mut sheet, u32::from(extra.header));
    for &(offset, len, fill) in &index {
        put64(&mut sheet, offset);
        put32(&mut sheet, len);
        put32(&mut sheet, fill as u32);
    }
    let mut formulas = Vec::new();
    put32(&mut formulas, count(extra.formulas.len())?);
    for f in &extra.formulas {
        put32(&mut formulas, f.row);
        put32(&mut formulas, f.col);
        put_text(&mut formulas, &f.source)?;
    }
    put32(&mut formulas, count(extra.col_formulas.len())?);
    for (col, source) in &extra.col_formulas {
        put32(&mut formulas, *col);
        put_text(&mut formulas, source)?;
    }
    let mut view = Vec::new();
    put32(&mut view, extra.cursor.0);
    put32(&mut view, extra.cursor.1);

    let mut table = Vec::with_capacity(head_len);
    table.extend_from_slice(&MAGIC);
    put32(&mut table, VERSION);
    put32(&mut table, sections);
    let mut entry = |kind: u32, flags: u32, offset: u64, len: u64| {
        put32(&mut table, kind);
        put32(&mut table, flags);
        put64(&mut table, offset);
        put64(&mut table, len);
    };
    entry(DATA, REQUIRED, data_start, data_len);
    let mut at = pos;
    for (kind, flags, body) in [
        (SHEET, REQUIRED, &sheet),
        (FORMULAS, REQUIRED, &formulas),
        (VIEW, 0, &view),
    ] {
        entry(kind, flags, at, body.len() as u64);
        out.write_all(body)?;
        at += body.len() as u64;
    }
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&table)?;
    out.seek(SeekFrom::Start(at))?;
    Ok(at)
}

/// Builds and compresses block `k`'s chunk of every column.
fn block<S: RowSource>(
    src: &S,
    k: usize,
    cols: usize,
    scratch: &mut S::Scratch,
    texts: &mut Vec<(String, Option<ValueRef<'static>>)>,
    encoded: &mut Vec<u8>,
) -> io::Result<Vec<(Vec<u8>, Fill)>> {
    let start = k * CHUNK_ROWS;
    let n = (src.rows() as usize - start).min(CHUNK_ROWS);
    let raw: Vec<Option<(&[u8], Fill)>> = (0..cols)
        .map(|c| src.raw_chunk(u32::try_from(c).ok()?, k))
        .collect();
    if raw.iter().all(Option::is_some) {
        return Ok(raw
            .into_iter()
            .flatten()
            .map(|(bytes, fill)| (bytes.to_vec(), fill))
            .collect());
    }
    let wanted: Vec<bool> = raw.iter().map(Option::is_none).collect();
    let mut chunks: Vec<Chunk> = (0..cols)
        .map(|c| Chunk::with_capacity(if wanted[c] { n } else { 0 }))
        .collect();
    let mut filled = vec![0usize; cols];
    texts.resize(cols, (String::new(), None));
    let mut number = String::new();
    for r in start..start + n {
        let row = u32::try_from(r).map_err(|_| io::Error::other("over 2^32 rows"))?;
        for (t, v) in texts.iter_mut() {
            t.clear();
            *v = None;
        }
        src.row(row, &wanted, scratch, &mut |c, value| {
            let Some((text, stored)) = texts.get_mut(c as usize) else {
                return;
            };
            match value {
                // Numbers carry no borrow; text goes through the buffer.
                Cell::Text(t) | Cell::Stored(ValueRef::Text(t)) => text.push_str(t),
                Cell::Stored(ValueRef::Number(x)) => *stored = Some(ValueRef::Number(x)),
                Cell::Stored(_) => {}
            }
        });
        for c in (0..cols).filter(|&c| wanted[c]) {
            let (text, stored) = &texts[c];
            let value = match stored {
                Some(v) => *v,
                None => stored_value(text, &mut number),
            };
            if value != ValueRef::Empty {
                filled[c] += 1;
            }
            chunks[c].push(value);
        }
    }
    chunks
        .iter()
        .zip(filled)
        .zip(raw)
        .map(|((chunk, f), raw_chunk)| {
            if let Some((bytes, fill)) = raw_chunk {
                return Ok((bytes.to_vec(), fill));
            }
            let fill = match f {
                0 => Fill::Empty,
                f if f == n => Fill::Full,
                _ => Fill::Mixed,
            };
            if fill == Fill::Empty {
                return Ok((Vec::new(), fill));
            }
            encoded.clear();
            chunk.encode(encoded);
            Ok((zstd::bulk::compress(encoded, LEVEL)?, fill))
        })
        .collect()
}

/// How a cell's text is stored: a number only when writing that number
/// back gives exactly the text.
fn stored_value<'a>(text: &'a str, scratch: &mut String) -> ValueRef<'a> {
    if plainly_canonical(text)
        && let Ok(x) = text.parse::<f64>()
    {
        return ValueRef::Number(x);
    }
    match ValueRef::from_cell_text(text) {
        ValueRef::Empty => ValueRef::Empty,
        ValueRef::Number(x) => {
            scratch.clear();
            write_number(x, scratch);
            if scratch == text {
                ValueRef::Number(x)
            } else {
                ValueRef::Text(text)
            }
        }
        _ => ValueRef::Text(text),
    }
}

/// Whether `text` is certainly how [`write_number`] writes its number,
/// without formatting it: an optional `-`, an integer part without leading
/// zeros, an optional fraction without trailing zeros, at most 15
/// significant digits (which an `f64` always gives back), and a size that
/// isn't written with an exponent. `false` means "check the slow way".
pub(crate) fn plainly_canonical(text: &str) -> bool {
    let b = text.as_bytes();
    if b == b"0" {
        return true;
    }
    let digits = b.strip_prefix(b"-").unwrap_or(b);
    let (int, frac) = match digits.iter().position(|&c| c == b'.') {
        Some(dot) => (&digits[..dot], Some(&digits[dot + 1..])),
        None => (digits, None),
    };
    if int.is_empty() || !int.iter().all(u8::is_ascii_digit) || (int.len() > 1 && int[0] == b'0') {
        return false;
    }
    let mut significant = if int == b"0" { 0 } else { int.len() };
    if let Some(frac) = frac {
        if frac.is_empty() || !frac.iter().all(u8::is_ascii_digit) || frac.last() == Some(&b'0') {
            return false;
        }
        if significant == 0 {
            let zeros = frac.iter().take_while(|&&c| c == b'0').count();
            // Below 1e-6 is written with an exponent.
            if zeros >= 6 {
                return false;
            }
            significant = frac.len() - zeros;
        } else {
            significant += frac.len();
        }
    } else if int == b"0" {
        return false;
    }
    significant > 0 && significant <= 15
}

fn count(n: usize) -> io::Result<u32> {
    u32::try_from(n).map_err(|_| io::Error::other("too many formulas"))
}

fn put32(out: &mut Vec<u8>, x: u32) {
    out.extend_from_slice(&x.to_le_bytes());
}

fn put64(out: &mut Vec<u8>, x: u64) {
    out.extend_from_slice(&x.to_le_bytes());
}

fn put_text(out: &mut Vec<u8>, s: &str) -> io::Result<()> {
    put32(out, count(s.len())?);
    out.extend_from_slice(s.as_bytes());
    Ok(())
}
