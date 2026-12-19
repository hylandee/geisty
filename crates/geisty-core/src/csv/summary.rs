//! A background pass over every row: the exact column count, and which
//! columns are empty, full or mixed in each 4096-row chunk.
//!
//! Data motions (`{`, `}`) use the chunk flags to jump over long runs of
//! empty or full cells without reading every row.

use rayon::prelude::*;

use super::CsvTable;
use crate::coord::{Col, Row};

/// Rows per chunk, the unit of parallel work everywhere in geisty.
pub(crate) const CHUNK_ROWS: u32 = 4096;

/// What one column holds across one chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColRun {
    /// Every cell is empty.
    Empty,
    /// Every cell has text.
    Full,
    /// Some of each.
    Mixed,
}

/// The result of [`summarize`].
#[derive(Debug)]
pub struct Summary {
    cols: u32,
    /// Per chunk, per column; columns past a chunk's widest row are empty.
    chunks: Vec<Vec<ColRun>>,
}

impl Summary {
    /// The number of fields in the widest row.
    pub fn cols(&self) -> u32 {
        self.cols
    }

    /// What `col` holds across chunk `chunk`.
    pub(crate) fn run(&self, chunk: usize, col: Col) -> ColRun {
        self.chunks
            .get(chunk)
            .and_then(|c| c.get(col.0 as usize))
            .copied()
            .unwrap_or(ColRun::Empty)
    }
}

/// Splits every row of `table`, in parallel by chunk. Takes about as long as
/// reading the file once; run it off the main thread.
pub fn summarize(table: &CsvTable) -> Summary {
    let rows = table.row_count();
    let chunks: Vec<Vec<ColRun>> = (0..rows.div_ceil(CHUNK_ROWS))
        .into_par_iter()
        .map(|chunk| {
            let start = chunk * CHUNK_ROWS;
            let end = start.saturating_add(CHUNK_ROWS).min(rows);
            summarize_chunk(table, start, end)
        })
        .collect();
    let cols = chunks.iter().map(Vec::len).max().unwrap_or(0);
    Summary {
        cols: u32::try_from(cols).unwrap_or(u32::MAX),
        chunks,
    }
}

fn summarize_chunk(table: &CsvTable, start: u32, end: u32) -> Vec<ColRun> {
    let mut spans = Vec::new();
    // Count of rows with text, per column.
    let mut full: Vec<u32> = Vec::new();
    for r in start..end {
        table.split_row(Row(r), &mut spans);
        if full.len() < spans.len() {
            full.resize(spans.len(), 0);
        }
        for (count, span) in full.iter_mut().zip(&spans) {
            *count += u32::from(!span.is_empty());
        }
    }
    let n = end - start;
    full.iter()
        .map(|&f| match f {
            0 => ColRun::Empty,
            f if f == n => ColRun::Full,
            _ => ColRun::Mixed,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::csv::DialectHint;

    #[test]
    fn counts_columns_and_classifies_chunks() {
        let mut text = String::new();
        for r in 0..(CHUNK_ROWS * 2 + 10) {
            // Column 0 always full; column 1 empty in chunk 0, mixed in 1;
            // the last rows have a fourth column.
            let b = if r >= CHUNK_ROWS && r % 2 == 0 {
                "x"
            } else {
                ""
            };
            let d = if r >= CHUNK_ROWS * 2 { ",,d" } else { "" };
            writeln!(text, "{r},{b}{d}").expect("writing to a String cannot fail");
        }
        let table = CsvTable::from_bytes(text.into_bytes(), DialectHint::default()).expect("loads");
        let s = summarize(&table);
        assert_eq!(s.cols(), 4);
        assert_eq!(s.run(0, Col(0)), ColRun::Full);
        assert_eq!(s.run(0, Col(1)), ColRun::Empty);
        assert_eq!(s.run(1, Col(1)), ColRun::Mixed);
        assert_eq!(
            s.run(0, Col(3)),
            ColRun::Empty,
            "past the chunk's widest row"
        );
        assert_eq!(s.run(2, Col(3)), ColRun::Full);
        assert_eq!(s.run(99, Col(0)), ColRun::Empty, "past the last chunk");
    }
}
