//! Reading CSV files.
//!
//! A CSV is not copied into cells. Its bytes are memory-mapped and indexed by
//! the offset where each row starts; a row is split into fields only when
//! something reads it (in practice, the rows on screen). So opening a file is
//! one parallel pass over its bytes, memory is 8 bytes per row, and every
//! untouched byte stays available for writing the file back exactly.
//!
//! A background pass ([`summarize`]) then records which columns are empty in
//! each 4096-row chunk, which gives the exact column count and lets data
//! motions skip runs of rows.

mod dialect;
mod index;
mod row;
mod sheet;
mod summary;

use std::fmt;
use std::fs::File;
use std::ops::Deref;
use std::path::Path;

pub use dialect::{Bom, Dialect, DialectHint, Encoding, HeaderRow, Terminator};
pub(crate) use row::{FieldSpan, looks_numeric};

/// Appends `text` as one field in `dialect`, quoted if needed. Returns how
/// many characters the encoding couldn't represent.
pub(crate) fn write_quoted_field(text: &str, dialect: Dialect, out: &mut Vec<u8>) -> usize {
    row::write_quoted(
        text,
        dialect.delimiter,
        dialect.quote,
        dialect.encoding,
        out,
    )
}
pub use sheet::CsvSheet;
pub(crate) use sheet::make_single_line;
pub use summary::{Summary, summarize};

use crate::coord::Row;
use dialect::to_usize;
use index::Syntax;
use row::{split_fields, trim_terminator};

/// How many rows from the top are split to guess the column count before the
/// summary pass finishes.
const INITIAL_WIDTH_ROWS: u32 = 1000;

/// Why a CSV couldn't be read.
#[derive(Debug)]
pub enum CsvError {
    /// The file couldn't be opened or read.
    Io(std::io::Error),
    /// The file uses something geisty can't read yet.
    Unsupported(&'static str),
    /// More rows than a sheet can hold (`u32::MAX`).
    TooManyRows,
}

impl fmt::Display for CsvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Unsupported(what) => write!(f, "{what} is not supported yet"),
            Self::TooManyRows => write!(f, "too many rows (the limit is {})", u32::MAX),
        }
    }
}

impl std::error::Error for CsvError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for CsvError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// A CSV's bytes: memory-mapped from a file, or owned (read from a pipe).
/// Files up to this size are read into memory when opened, so later
/// changes to the file by other programs can't affect geisty; bigger files
/// are memory-mapped.
pub const COPY_LIMIT: u64 = 256 << 20;

enum CsvBytes {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl Deref for CsvBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(m) => m,
            Self::Owned(v) => v,
        }
    }
}

/// A loaded CSV: its bytes, dialect and row index. Immutable and `Sync`, so
/// it is shared between threads in an `Arc`.
pub struct CsvTable {
    bytes: CsvBytes,
    dialect: Dialect,
    rows: Vec<u64>,
    initial_width: u32,
}

impl fmt::Debug for CsvTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsvTable")
            .field("len", &self.bytes.len())
            .field("rows", &self.rows.len())
            .field("dialect", &self.dialect)
            .finish_non_exhaustive()
    }
}

impl CsvTable {
    /// Reads and indexes the file at `path`. Files up to [`COPY_LIMIT`] are
    /// read into memory; bigger ones are memory-mapped. The extension can
    /// hint the delimiter (`.tsv`). Blocks for one parallel pass over the
    /// file; call it off the main thread.
    pub fn open(path: &Path) -> Result<Self, CsvError> {
        let hint = path
            .extension()
            .and_then(|e| e.to_str())
            .map(DialectHint::from_extension)
            .unwrap_or_default();
        let file = File::open(path)?;
        let bytes = if file.metadata()?.len() <= COPY_LIMIT {
            drop(file);
            CsvBytes::Owned(std::fs::read(path)?)
        } else {
            // SAFETY: the map is read-only. If another process changes the
            // file in place while it is mapped, reads see the new bytes, and
            // reads past a truncated end fault. Files this big are mapped
            // anyway because copying them would cost seconds and gigabytes;
            // `is_mapped` lets the editor refuse to write after such changes.
            CsvBytes::Mapped(unsafe { memmap2::Mmap::map(&file)? })
        };
        Self::load(bytes, hint)
    }

    /// Whether the data is memory-mapped from the file (rather than copied),
    /// so outside changes to the file show through.
    pub fn is_mapped(&self) -> bool {
        matches!(self.bytes, CsvBytes::Mapped(_))
    }

    /// Indexes CSV data already in memory, such as from a pipe.
    pub fn from_bytes(bytes: Vec<u8>, hint: DialectHint) -> Result<Self, CsvError> {
        Self::load(CsvBytes::Owned(bytes), hint)
    }

    fn load(bytes: CsvBytes, hint: DialectHint) -> Result<Self, CsvError> {
        let dialect = dialect::sniff(&bytes, hint)?;
        let rows = index::index_rows(&bytes, dialect.bom.len(), syntax(dialect));
        if u32::try_from(rows.len()).is_err() {
            return Err(CsvError::TooManyRows);
        }
        let mut table = Self {
            bytes,
            dialect,
            rows,
            initial_width: 0,
        };
        let mut spans = Vec::new();
        table.initial_width = (0..table.row_count().min(INITIAL_WIDTH_ROWS))
            .map(|r| {
                table.split_row(Row(r), &mut spans);
                spans.len()
            })
            .max()
            .map_or(0, |w| u32::try_from(w).unwrap_or(u32::MAX));
        Ok(table)
    }

    /// The detected dialect.
    pub fn dialect(&self) -> &Dialect {
        &self.dialect
    }

    /// Number of rows, including a header row.
    pub fn row_count(&self) -> u32 {
        u32::try_from(self.rows.len()).expect("checked when loaded")
    }

    /// The widest row among the first rows, a guess at the column count until
    /// a [`Summary`] gives the exact one.
    pub fn initial_width(&self) -> u32 {
        self.initial_width
    }

    /// Size of the data in bytes.
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// The bytes of rows `rows` exactly as in the file, line endings included.
    pub(crate) fn rows_bytes(&self, rows: std::ops::Range<u32>) -> &[u8] {
        let at = |r: u32| {
            self.rows
                .get(r as usize)
                .map_or(self.bytes.len(), |&o| to_usize(o))
        };
        &self.bytes[at(rows.start)..at(rows.end)]
    }

    /// The bytes of `row` without its line ending. Empty for rows past the end.
    pub(crate) fn row_bytes(&self, row: Row) -> &[u8] {
        let i = row.0 as usize;
        let Some(&start) = self.rows.get(i) else {
            return &[];
        };
        let end = self
            .rows
            .get(i + 1)
            .map_or(self.bytes.len(), |&e| to_usize(e));
        trim_terminator(
            &self.bytes[to_usize(start)..end],
            self.dialect.terminator.newline(),
        )
    }

    /// The line ending after `row` as it is in the file: `\n`, `\r\n`, `\r`,
    /// or nothing for a last row without one.
    pub(crate) fn row_terminator(&self, row: Row) -> &[u8] {
        let i = row.0 as usize;
        let Some(&start) = self.rows.get(i) else {
            return &[];
        };
        let end = self
            .rows
            .get(i + 1)
            .map_or(self.bytes.len(), |&e| to_usize(e));
        let content = self.row_bytes(row).len();
        &self.bytes[to_usize(start) + content..end]
    }

    /// Whether the file's last row ends with a line ending (true when empty).
    pub(crate) fn ends_with_terminator(&self) -> bool {
        self.row_count() == 0 || !self.row_terminator(Row(self.row_count() - 1)).is_empty()
    }

    /// Appends the text of field `col` of `row` (unquoted and decoded), using
    /// `spans` as scratch space. Appends nothing for a missing field.
    pub(crate) fn field_text(
        &self,
        row: Row,
        col: u32,
        spans: &mut Vec<FieldSpan>,
        out: &mut String,
    ) {
        let bytes = self.split_row(row, spans);
        if let Some(&span) = spans.get(col as usize) {
            row::write_field(bytes, span, self.dialect.quote, self.dialect.encoding, out);
        }
    }

    /// Appends the text of one field of a row split by [`CsvTable::split_row`].
    pub(crate) fn write_span(&self, bytes: &[u8], span: FieldSpan, out: &mut String) {
        row::write_field(bytes, span, self.dialect.quote, self.dialect.encoding, out);
    }

    /// Splits `row` into `spans` and returns its bytes.
    pub(crate) fn split_row(&self, row: Row, spans: &mut Vec<FieldSpan>) -> &[u8] {
        let bytes = self.row_bytes(row);
        split_fields(bytes, self.dialect.delimiter, self.dialect.quote, spans);
        bytes
    }
}

fn syntax(d: Dialect) -> Syntax {
    Syntax {
        delimiter: d.delimiter,
        quote: d.quote,
        newline: d.terminator.newline(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> CsvTable {
        CsvTable::from_bytes(text.as_bytes().to_vec(), DialectHint::default()).expect("loads")
    }

    #[test]
    fn rows_exclude_line_endings_and_bom() {
        let t = CsvTable::from_bytes(
            b"\xEF\xBB\xBFa,b\r\nc,d\r\n".to_vec(),
            DialectHint::default(),
        )
        .expect("loads");
        assert_eq!(t.row_count(), 2);
        assert_eq!(t.row_bytes(Row(0)), b"a,b");
        assert_eq!(t.row_bytes(Row(1)), b"c,d");
        assert_eq!(t.row_bytes(Row(2)), b"", "past the end");
    }

    #[test]
    fn terminators_are_kept_per_row() {
        let t = table("a\r\nb\nc");
        assert_eq!(t.row_terminator(Row(0)), b"\r\n");
        assert_eq!(t.row_terminator(Row(1)), b"\n");
        assert_eq!(t.row_terminator(Row(2)), b"");
        assert!(!t.ends_with_terminator());
        assert!(table("a\n").ends_with_terminator());
    }

    #[test]
    fn initial_width_is_the_widest_early_row() {
        assert_eq!(table("a,b\n1,2,3,4\n5\n").initial_width(), 4);
        assert_eq!(table("").initial_width(), 0);
    }

    #[test]
    fn opens_files_from_disk() {
        let dir = std::env::temp_dir().join(format!("geisty-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("data.tsv");
        std::fs::write(&path, "a,b\tc\n1\t2\n").expect("write");
        let t = CsvTable::open(&path).expect("opens");
        assert_eq!(t.dialect().delimiter, b'\t', "extension hint");
        assert_eq!(t.row_count(), 2);
        let empty = dir.join("empty.csv");
        std::fs::write(&empty, "").expect("write");
        assert_eq!(CsvTable::open(&empty).expect("opens").row_count(), 0);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let err = CsvTable::open(Path::new("/nonexistent/geisty.csv")).expect_err("missing");
        assert!(matches!(err, CsvError::Io(_)));
    }
}
