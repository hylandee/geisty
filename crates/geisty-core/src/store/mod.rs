//! The `.geisty` file format: a sheet with its formulas and view state.
//!
//! # Layout (version 1)
//!
//! All numbers are little-endian.
//!
//! ```text
//! header    magic "\x89geisty\n" (8 bytes), version u32, section count u32
//! table     per section: kind u32, flags u32, offset u64, length u64
//! sections  at the offsets the table gives
//! ```
//!
//! A section whose flags have [`REQUIRED`] set must be understood: a reader
//! that doesn't know its kind refuses the file. Others can be skipped, so a
//! later version can add optional sections that older readers ignore.
//!
//! Version 1 sections:
//!
//! - **Sheet** (required): rows u32, columns u32, chunk rows u32 (4096),
//!   header u8 and three bytes of padding; then, column by column, each
//!   chunk's offset u64, compressed length u32, fill u8 (0 all empty, 1 none
//!   empty, 2 mixed) and three bytes of padding.
//! - **Data** (required): the chunks, each a zstd frame of a
//!   [`Chunk`] of cell texts as encoded by
//!   `Chunk::encode`. A cell is a number slot only when the number written
//!   back gives exactly the cell's text, so every cell's text survives.
//!   Formula cells are stored empty; their formulas are in the next section.
//!   A column formula's column stores the cells it hides, which show again
//!   if the formula is removed.
//! - **Formulas**: cell formulas (row u32, column u32, then the source as a
//!   u32 length and UTF-8), then column formulas (column u32 and source). The
//!   sources are as typed, with references written for these positions.
//! - **View**: cursor row u32 and column u32.
//!
//! The file is memory-mapped, and a chunk is decompressed the first time a
//! cell in it is read.
//!
//! Each format version gets its own reader. Older files are read by their
//! version's reader into the current structures, so upgrading is explicit
//! code, and tests read checked-in files of every version.

mod write;

use std::fmt;
use std::fs::File;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::csv::looks_numeric;
use crate::formula::{CHUNK_ROWS, Chunk, ValueRef, write_number};
pub use write::{Cell, Extra, RowSource, write};

/// The first bytes of every `.geisty` file.
pub const MAGIC: [u8; 8] = *b"\x89geisty\n";
/// The format version this code writes.
pub const VERSION: u32 = 1;
/// Section flag: readers must understand this section.
pub const REQUIRED: u32 = 1;

const SHEET: u32 = 1;
const DATA: u32 = 2;
const FORMULAS: u32 = 3;
const VIEW: u32 = 4;

const HEADER_LEN: usize = 16;
const TABLE_ENTRY: usize = 24;
const SHEET_HEAD: usize = 16;
const CHUNK_ENTRY: usize = 16;

/// Why a `.geisty` file can't be opened.
#[derive(Debug)]
pub enum StoreError {
    /// Reading the file failed.
    Io(io::Error),
    /// It isn't a `.geisty` file.
    NotGeisty,
    /// It was written by a newer geisty.
    TooNew(u32),
    /// It is damaged: what was wrong.
    Damaged(&'static str),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::NotGeisty => write!(f, "not a .geisty file"),
            Self::TooNew(v) => write!(
                f,
                "made by a newer geisty (format {v}; this one reads up to {VERSION})"
            ),
            Self::Damaged(what) => write!(f, "damaged .geisty file: {what}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Whether a chunk's cells are all empty, all filled, or mixed: data motions
/// skip whole chunks without decompressing them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// Every cell is empty.
    Empty,
    /// No cell is empty.
    Full,
    /// Some of each.
    Mixed,
}

#[derive(Debug)]
struct StoredChunk {
    offset: u64,
    len: u32,
    fill: Fill,
    data: OnceLock<Chunk>,
}

enum Bytes {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(m) => m,
            Self::Owned(v) => v,
        }
    }
}

/// A cell formula as stored: position and source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFormula {
    /// Row position.
    pub row: u32,
    /// Column position.
    pub col: u32,
    /// The formula as typed, without the `=`.
    pub source: String,
}

/// An opened `.geisty` sheet. Immutable apart from chunks being
/// decompressed on first use, and `Sync`, so it is shared in an `Arc`.
pub struct StoredSheet {
    bytes: Bytes,
    rows: u32,
    cols: u32,
    header: bool,
    chunks_per_col: usize,
    /// Column-major: column `c`'s chunk `k` is at `c * chunks_per_col + k`.
    chunks: Vec<StoredChunk>,
    formulas: Vec<StoredFormula>,
    col_formulas: Vec<(u32, String)>,
    cursor: (u32, u32),
    damaged: AtomicU32,
}

impl fmt::Debug for StoredSheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSheet")
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .field("formulas", &self.formulas.len())
            .finish_non_exhaustive()
    }
}

impl StoredSheet {
    /// Opens the `.geisty` file at `path`, memory-mapped. Reads only the
    /// header, index and formulas; cells are read when first needed.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let file = File::open(path)?;
        // SAFETY: the map is read-only. If another process changes the file
        // in place while it is mapped, reads see the new bytes, and reads past
        // a truncated end fault; the same trade-off as big CSVs (see
        // `CsvTable::open`). Every chunk is checked when decompressed.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Self::load(Bytes::Mapped(map))
    }

    /// Reads a `.geisty` file already in memory.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, StoreError> {
        Self::load(Bytes::Owned(bytes))
    }

    fn load(bytes: Bytes) -> Result<Self, StoreError> {
        if bytes.len() < HEADER_LEN || bytes[..8] != MAGIC {
            return Err(StoreError::NotGeisty);
        }
        let mut r = Reader::at(&bytes, 8);
        let version = r.u32()?;
        match version {
            1 => read_v1(bytes),
            0 => Err(StoreError::Damaged("version 0")),
            v => Err(StoreError::TooNew(v)),
        }
    }

    /// Number of rows.
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Number of columns.
    pub fn cols(&self) -> u32 {
        self.cols
    }

    /// Whether the first row is a header.
    pub fn header(&self) -> bool {
        self.header
    }

    /// Where the cursor was when saved.
    pub fn cursor(&self) -> (u32, u32) {
        self.cursor
    }

    /// The cell formulas.
    pub fn formulas(&self) -> &[StoredFormula] {
        &self.formulas
    }

    /// The column formulas: column position and source.
    pub fn col_formulas(&self) -> &[(u32, String)] {
        &self.col_formulas
    }

    /// How many chunks failed to decompress so far (their cells read as
    /// empty).
    pub fn damaged_chunks(&self) -> u32 {
        self.damaged.load(Ordering::Relaxed)
    }

    fn entry(&self, col: u32, k: usize) -> Option<&StoredChunk> {
        if col >= self.cols || k >= self.chunks_per_col {
            return None;
        }
        self.chunks.get(col as usize * self.chunks_per_col + k)
    }

    /// Rows in chunk `k`.
    fn chunk_len(&self, k: usize) -> usize {
        (self.rows as usize - k * CHUNK_ROWS).min(CHUNK_ROWS)
    }

    /// Column `col`'s chunk `k` (rows `k * 4096..`), decompressed on first
    /// use. A damaged chunk reads as empty and is counted.
    pub fn chunk(&self, col: u32, k: usize) -> Option<&Chunk> {
        let entry = self.entry(col, k)?;
        Some(entry.data.get_or_init(|| {
            let n = self.chunk_len(k);
            if entry.fill == Fill::Empty {
                return Chunk::empty(n);
            }
            let decoded = usize::try_from(entry.offset)
                .ok()
                .and_then(|start| {
                    self.bytes
                        .get(start..start.checked_add(entry.len as usize)?)
                })
                .and_then(|frame| zstd::bulk::decompress(frame, n * 9 + (16 << 20)).ok())
                .and_then(|raw| Chunk::decode_bytes(&raw))
                .filter(|c| c.len() == n);
            decoded.unwrap_or_else(|| {
                self.damaged.fetch_add(1, Ordering::Relaxed);
                Chunk::empty(n)
            })
        }))
    }

    /// The cell at (`row`, `col`) as stored: empty, a number or text.
    pub fn cell(&self, row: u32, col: u32) -> ValueRef<'_> {
        if row >= self.rows {
            return ValueRef::Empty;
        }
        let k = row as usize / CHUNK_ROWS;
        self.chunk(col, k)
            .map_or(ValueRef::Empty, |c| c.get(row as usize % CHUNK_ROWS))
    }

    /// Appends the cell's text exactly as it was saved.
    pub fn write_text(&self, row: u32, col: u32, out: &mut String) {
        write_stored(self.cell(row, col), out);
    }

    /// Whether the cell's text looks like a number (for alignment).
    pub fn is_numeric(&self, row: u32, col: u32) -> bool {
        match self.cell(row, col) {
            ValueRef::Number(_) => true,
            ValueRef::Text(t) => looks_numeric(t.as_bytes()),
            _ => false,
        }
    }

    /// Column `col`'s chunk `k` exactly as stored: its compressed bytes
    /// (empty for an all-empty chunk), fill and row count. Saving copies
    /// untouched chunks this way instead of compressing them again.
    pub fn raw_chunk(&self, col: u32, k: usize) -> Option<(&[u8], Fill, usize)> {
        let entry = self.entry(col, k)?;
        let n = self.chunk_len(k);
        if entry.fill == Fill::Empty {
            return Some((&[], Fill::Empty, n));
        }
        let start = usize::try_from(entry.offset).ok()?;
        let bytes = self
            .bytes
            .get(start..start.checked_add(entry.len as usize)?)?;
        Some((bytes, entry.fill, n))
    }

    /// The fill of the chunk holding `row` in `col`.
    pub fn fill(&self, row: u32, col: u32) -> Option<Fill> {
        self.entry(col, row as usize / CHUNK_ROWS).map(|e| e.fill)
    }
}

/// Writes a stored value as the cell's text.
fn write_stored(v: ValueRef<'_>, out: &mut String) {
    match v {
        ValueRef::Number(x) => write_number(x, out),
        ValueRef::Text(t) => out.push_str(t),
        _ => {}
    }
}

/// Reads a version 1 file.
fn read_v1(bytes: Bytes) -> Result<StoredSheet, StoreError> {
    let mut r = Reader::at(&bytes, 12);
    let count = r.u32()? as usize;
    let mut sections: Vec<(u32, &[u8])> = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let kind = r.u32()?;
        let flags = r.u32()?;
        let offset = r.u64()?;
        let len = r.u64()?;
        let body = usize::try_from(offset)
            .ok()
            .zip(usize::try_from(len).ok())
            .and_then(|(o, l)| bytes.get(o..o.checked_add(l)?))
            .ok_or(StoreError::Damaged("a section is past the end"))?;
        if !matches!(kind, SHEET | DATA | FORMULAS | VIEW) && flags & REQUIRED != 0 {
            return Err(StoreError::Damaged("a required section is unknown"));
        }
        sections.push((kind, body));
    }
    let find = |kind| sections.iter().find(|(k, _)| *k == kind).map(|(_, b)| *b);
    let sheet = find(SHEET).ok_or(StoreError::Damaged("no sheet"))?;
    let mut s = Reader::at(sheet, 0);
    let rows = s.u32()?;
    let cols = s.u32()?;
    if s.u32()? as usize != CHUNK_ROWS {
        return Err(StoreError::Damaged("unexpected chunk size"));
    }
    let header = s.u32()? & 0xFF != 0;
    let chunks_per_col = (rows as usize).div_ceil(CHUNK_ROWS);
    let total = chunks_per_col
        .checked_mul(cols as usize)
        .filter(|&n| {
            n.checked_mul(CHUNK_ENTRY)
                .is_some_and(|b| b + SHEET_HEAD <= sheet.len())
        })
        .ok_or(StoreError::Damaged("the chunk index is short"))?;
    let mut chunks = Vec::with_capacity(total);
    for _ in 0..total {
        let offset = s.u64()?;
        let len = s.u32()?;
        let fill = match s.u32()? & 0xFF {
            0 => Fill::Empty,
            1 => Fill::Full,
            _ => Fill::Mixed,
        };
        chunks.push(StoredChunk {
            offset,
            len,
            fill,
            data: OnceLock::new(),
        });
    }
    let (formulas, col_formulas) = match find(FORMULAS) {
        Some(body) => read_formulas(body)?,
        None => (Vec::new(), Vec::new()),
    };
    let cursor = match find(VIEW) {
        Some(body) => {
            let mut v = Reader::at(body, 0);
            (v.u32()?, v.u32()?)
        }
        None => (0, 0),
    };
    Ok(StoredSheet {
        bytes,
        rows,
        cols,
        header,
        chunks_per_col,
        chunks,
        formulas,
        col_formulas,
        cursor,
        damaged: AtomicU32::new(0),
    })
}

type Formulas = (Vec<StoredFormula>, Vec<(u32, String)>);

fn read_formulas(body: &[u8]) -> Result<Formulas, StoreError> {
    let mut r = Reader::at(body, 0);
    let n = r.u32()?;
    let mut cells = Vec::new();
    for _ in 0..n {
        let row = r.u32()?;
        let col = r.u32()?;
        let source = r.text()?;
        cells.push(StoredFormula { row, col, source });
    }
    let n = r.u32()?;
    let mut cols = Vec::new();
    for _ in 0..n {
        let col = r.u32()?;
        cols.push((col, r.text()?));
    }
    Ok((cells, cols))
}

/// Reads little-endian numbers, failing as a damaged file past the end.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn at(bytes: &'a [u8], at: usize) -> Self {
        Self { bytes, at }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], StoreError> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.bytes.len())
            .ok_or(StoreError::Damaged("ends early"))?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u32(&mut self) -> Result<u32, StoreError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, StoreError> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Ok(lo | (hi << 32))
    }

    fn text(&mut self) -> Result<String, StoreError> {
        let n = self.u32()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| StoreError::Damaged("text isn't UTF-8"))
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
