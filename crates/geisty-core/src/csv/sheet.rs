//! A CSV seen as a grid of cells, for the renderer and motions.

use std::cell::RefCell;
use std::sync::Arc;

use super::CsvTable;
use super::row::{FieldSpan, looks_numeric, write_field};
use super::summary::{CHUNK_ROWS, ColRun, Summary};
use crate::coord::{Col, GridSize, Row};
use crate::sheet::{Align, CellSource, Direction};

/// A read-only view of a [`CsvTable`] as cells.
///
/// The renderer reads cells row by row, so the most recently split row is
/// cached: a row is split once per frame, not once per cell. The cache makes
/// this type `!Sync`; each thread that reads cells makes its own view of the
/// shared table.
#[derive(Debug)]
pub struct CsvSheet {
    table: Arc<CsvTable>,
    summary: Option<Arc<Summary>>,
    cols: u32,
    cache: RefCell<RowCache>,
}

#[derive(Debug, Default)]
struct RowCache {
    row: Option<u32>,
    spans: Vec<FieldSpan>,
}

impl CsvSheet {
    /// A view of `table`. Until a summary is attached, the column count is a
    /// guess from the first rows.
    pub fn new(table: Arc<CsvTable>) -> Self {
        let cols = table.initial_width();
        Self {
            table,
            summary: None,
            cols,
            cache: RefCell::default(),
        }
    }

    /// Attaches the background pass's results: the exact column count, and
    /// shortcuts for data motions.
    pub fn set_summary(&mut self, summary: Arc<Summary>) {
        self.cols = self.cols.max(summary.cols());
        self.summary = Some(summary);
    }

    /// Whether the summary pass has finished.
    pub fn has_summary(&self) -> bool {
        self.summary.is_some()
    }

    /// The underlying table.
    pub fn table(&self) -> &Arc<CsvTable> {
        &self.table
    }

    /// Calls `f` with the bytes and field spans of `row`, splitting it only if
    /// it isn't the cached row.
    fn with_row<T>(&self, row: Row, f: impl FnOnce(&[u8], &[FieldSpan]) -> T) -> T {
        let mut cache = self.cache.borrow_mut();
        let cache = &mut *cache;
        let bytes = if cache.row == Some(row.0) {
            self.table.row_bytes(row)
        } else {
            cache.row = Some(row.0);
            self.table.split_row(row, &mut cache.spans)
        };
        f(bytes, &cache.spans)
    }
}

impl CsvSheet {
    /// Appends a cell's text exactly as stored (unquoted and decoded, line
    /// breaks kept), for editing and yanking.
    pub(crate) fn write_raw_text(&self, row: Row, col: Col, out: &mut String) {
        let dialect = *self.table.dialect();
        self.with_row(row, |bytes, spans| {
            if let Some(&span) = spans.get(col.0 as usize) {
                write_field(bytes, span, dialect.quote, dialect.encoding, out);
            }
        });
    }
}

impl CellSource for CsvSheet {
    fn size(&self) -> GridSize {
        GridSize {
            rows: self.table.row_count(),
            cols: self.cols,
        }
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        let dialect = *self.table.dialect();
        self.with_row(row, |bytes, spans| {
            let Some(&span) = spans.get(col.0 as usize) else {
                return Align::Left;
            };
            let start = out.len();
            write_field(bytes, span, dialect.quote, dialect.encoding, out);
            if out.as_bytes()[start..].iter().any(u8::is_ascii_control) {
                make_single_line(out, start);
            }
            if looks_numeric(&out.as_bytes()[start..]) {
                Align::Right
            } else {
                Align::Left
            }
        })
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        self.with_row(row, |_, spans| {
            spans.get(col.0 as usize).is_none_or(|s| s.is_empty())
        })
    }

    fn same_emptiness_until(&self, row: Row, col: Col, direction: Direction) -> Row {
        let Some(summary) = &self.summary else {
            return row;
        };
        let rows = self.table.row_count();
        let target = if self.is_empty(row, col) {
            ColRun::Empty
        } else {
            ColRun::Full
        };
        let mut chunk = row.0 / CHUNK_ROWS;
        if summary.run(chunk as usize, col) != target {
            return row;
        }
        // Extend over neighbouring chunks with the same uniform run.
        match direction {
            Direction::Forward => {
                while chunk + 1 < rows.div_ceil(CHUNK_ROWS)
                    && summary.run(chunk as usize + 1, col) == target
                {
                    chunk += 1;
                }
                Row(((chunk + 1) * CHUNK_ROWS).min(rows) - 1)
            }
            Direction::Backward => {
                while chunk > 0 && summary.run(chunk as usize - 1, col) == target {
                    chunk -= 1;
                }
                Row(chunk * CHUNK_ROWS)
            }
        }
    }
}

/// Rewrites `out[start..]` for one-line display: newlines become `↵`, a `\r`
/// before one is dropped, and other control characters become spaces.
pub(crate) fn make_single_line(out: &mut String, start: usize) {
    let text: String = out[start..].replace("\r\n", "\n");
    out.truncate(start);
    out.extend(text.chars().map(|c| match c {
        '\n' | '\r' => '↵',
        c if c.is_ascii_control() => ' ',
        c => c,
    }));
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::csv::{DialectHint, summarize};

    fn sheet(text: &str) -> CsvSheet {
        let table =
            CsvTable::from_bytes(text.as_bytes().to_vec(), DialectHint::default()).expect("loads");
        CsvSheet::new(Arc::new(table))
    }

    fn cell(s: &CsvSheet, r: u32, c: u32) -> (String, Align) {
        let mut out = String::new();
        let align = s.write_cell(Row(r), Col(c), &mut out);
        (out, align)
    }

    #[test]
    fn reads_cells_with_alignment() {
        let s = sheet("name,qty\n\"a, b\",3\nc,-1.5\n");
        assert_eq!(s.size(), GridSize { rows: 3, cols: 2 });
        assert_eq!(cell(&s, 0, 0), ("name".into(), Align::Left));
        assert_eq!(cell(&s, 1, 0), ("a, b".into(), Align::Left));
        assert_eq!(cell(&s, 1, 1), ("3".into(), Align::Right));
        assert_eq!(cell(&s, 2, 1), ("-1.5".into(), Align::Right));
    }

    #[test]
    fn short_rows_and_out_of_range_cells_are_empty() {
        let s = sheet("a,b,c\nd\n");
        assert_eq!(cell(&s, 1, 2).0, "");
        assert!(s.is_empty(Row(1), Col(2)));
        assert!(s.is_empty(Row(9), Col(0)));
        assert!(!s.is_empty(Row(1), Col(0)));
    }

    #[test]
    fn multi_line_fields_display_on_one_line() {
        let s = sheet("a\n\"one\r\ntwo\tthree\"\n");
        assert_eq!(cell(&s, 1, 0).0, "one↵two three");
    }

    #[test]
    fn writes_append_to_existing_text() {
        let s = sheet("x,42\n");
        let mut out = String::from("> ");
        assert_eq!(s.write_cell(Row(0), Col(1), &mut out), Align::Right);
        assert_eq!(out, "> 42");
    }

    #[test]
    fn summary_widens_the_sheet_and_enables_skips() {
        let mut text = String::new();
        for r in 0..CHUNK_ROWS * 3 {
            let b = if r == CHUNK_ROWS * 2 + 5 { "x" } else { "" };
            writeln!(text, "{r},{b}").expect("writing to a String cannot fail");
        }
        text.push_str("1,2,3,4,5\n"); // wider than anything in the first rows
        let mut s = sheet(&text);
        assert_eq!(s.size().cols, 2, "a guess before the summary");
        assert_eq!(
            s.same_emptiness_until(Row(10), Col(1), Direction::Forward),
            Row(10)
        );

        s.set_summary(Arc::new(summarize(s.table())));
        assert_eq!(s.size().cols, 5);
        // Column B is empty through chunks 0 and 1, then mixed.
        assert_eq!(
            s.same_emptiness_until(Row(10), Col(1), Direction::Forward),
            Row(CHUNK_ROWS * 2 - 1)
        );
        assert_eq!(
            s.same_emptiness_until(Row(CHUNK_ROWS + 3), Col(1), Direction::Backward),
            Row(0)
        );
        // Mixed chunk: no shortcut.
        let mixed = Row(CHUNK_ROWS * 2 + 1);
        assert_eq!(
            s.same_emptiness_until(mixed, Col(1), Direction::Forward),
            mixed
        );
    }
}
