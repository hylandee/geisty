//! What a document starts from: a CSV file, or a sheet saved as `.geisty`.

use std::sync::Arc;

use rayon::prelude::*;

use super::calc::BaseColumn;
use crate::coord::{Col, GridSize, Row};
use crate::csv::{CsvSheet, CsvTable, FieldSpan, Summary};
use crate::formula::{CHUNK_ROWS, Chunk, ValueRef};
use crate::sheet::{Align, CellSource, Direction};
use crate::store::{Fill, StoredSheet};

/// The base's data, shared with other threads (recalculation, saving).
#[derive(Clone, Debug)]
pub(crate) enum BaseData {
    Csv(Arc<CsvTable>),
    Stored(Arc<StoredSheet>),
}

impl BaseData {
    pub(crate) fn rows(&self) -> u32 {
        match self {
            Self::Csv(t) => t.row_count(),
            Self::Stored(s) => s.rows(),
        }
    }

    /// The CSV underneath, if it is one.
    pub(crate) fn table(&self) -> Option<&Arc<CsvTable>> {
        match self {
            Self::Csv(t) => Some(t),
            Self::Stored(_) => None,
        }
    }

    /// Appends a cell's text as stored (unquoted and decoded). `spans` is
    /// scratch space.
    pub(crate) fn field_text(
        &self,
        row: u32,
        col: u32,
        spans: &mut Vec<FieldSpan>,
        out: &mut String,
    ) {
        match self {
            Self::Csv(t) => t.field_text(Row(row), col, spans, out),
            Self::Stored(s) => s.write_text(row, col, out),
        }
    }

    /// The cell's value for formulas: numbers from text that looks like one.
    pub(crate) fn value_chunks(&self, wanted: &[u32]) -> Vec<BaseColumn> {
        match self {
            Self::Csv(t) => csv_columns(t, wanted),
            Self::Stored(s) => wanted.iter().map(|&c| stored_column(s, c)).collect(),
        }
    }
}

/// Parses the CSV's columns `wanted` into value chunks, all in one pass over
/// the rows, in parallel.
fn csv_columns(table: &CsvTable, wanted: &[u32]) -> Vec<BaseColumn> {
    let total = table.row_count() as usize;
    let per_chunk: Vec<Vec<Chunk>> = (0..total.div_ceil(CHUNK_ROWS))
        .into_par_iter()
        .map_init(
            || (Vec::<FieldSpan>::new(), String::new()),
            |(spans, text), k| {
                let start = k * CHUNK_ROWS;
                let n = (total - start).min(CHUNK_ROWS);
                let mut chunks: Vec<Chunk> =
                    wanted.iter().map(|_| Chunk::with_capacity(n)).collect();
                for r in start..start + n {
                    let row = Row(u32::try_from(r).expect("rows fit in u32"));
                    let bytes = table.split_row(row, spans);
                    for (chunk, &c) in chunks.iter_mut().zip(wanted) {
                        text.clear();
                        if let Some(&span) = spans.get(c as usize) {
                            table.write_span(bytes, span, text);
                        }
                        chunk.push(ValueRef::from_cell_text(text));
                    }
                }
                chunks
            },
        )
        .collect();
    let mut columns: Vec<BaseColumn> = wanted
        .iter()
        .map(|_| Vec::with_capacity(per_chunk.len()))
        .collect();
    for chunks in per_chunk {
        for (column, chunk) in columns.iter_mut().zip(chunks) {
            column.push(Arc::new(chunk));
        }
    }
    columns
}

/// A stored column's chunks as values: decompressed in parallel, and text
/// that looks like a number read as one (`1250.50` is stored as text to
/// keep its zero).
fn stored_column(s: &StoredSheet, col: u32) -> BaseColumn {
    let chunks = (s.rows() as usize).div_ceil(CHUNK_ROWS);
    (0..chunks)
        .into_par_iter()
        .map(|k| {
            let Some(chunk) = s.chunk(col, k) else {
                return Arc::new(Chunk::empty(0));
            };
            let has_text = (0..chunk.len()).any(|i| matches!(chunk.get(i), ValueRef::Text(_)));
            if !has_text {
                return Arc::new(chunk.clone());
            }
            let mut out = Chunk::with_capacity(chunk.len());
            for i in 0..chunk.len() {
                out.push(match chunk.get(i) {
                    ValueRef::Text(t) => ValueRef::from_cell_text(t),
                    v => v,
                });
            }
            Arc::new(out)
        })
        .collect()
}

/// The base as cells, for drawing and editing.
#[derive(Debug)]
pub(crate) enum Base {
    Csv(CsvSheet),
    Stored(Arc<StoredSheet>),
}

impl Base {
    pub(crate) fn data(&self) -> BaseData {
        match self {
            Self::Csv(s) => BaseData::Csv(Arc::clone(s.table())),
            Self::Stored(s) => BaseData::Stored(Arc::clone(s)),
        }
    }

    pub(crate) fn set_summary(&mut self, summary: Arc<Summary>) {
        if let Self::Csv(s) = self {
            s.set_summary(summary);
        }
    }

    pub(crate) fn has_summary(&self) -> bool {
        match self {
            Self::Csv(s) => s.has_summary(),
            Self::Stored(_) => true,
        }
    }

    /// Appends a cell's text as stored, for editing and yanking.
    pub(crate) fn write_raw_text(&self, row: Row, col: Col, out: &mut String) {
        match self {
            Self::Csv(s) => s.write_raw_text(row, col, out),
            Self::Stored(s) => s.write_text(row.0, col.0, out),
        }
    }
}

impl CellSource for Base {
    fn size(&self) -> GridSize {
        match self {
            Self::Csv(s) => s.size(),
            Self::Stored(s) => GridSize {
                rows: s.rows(),
                cols: s.cols(),
            },
        }
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        match self {
            Self::Csv(s) => s.write_cell(row, col, out),
            Self::Stored(s) => {
                let start = out.len();
                s.write_text(row.0, col.0, out);
                if out.as_bytes()[start..].iter().any(u8::is_ascii_control) {
                    crate::csv::make_single_line(out, start);
                }
                if s.is_numeric(row.0, col.0) {
                    Align::Right
                } else {
                    Align::Left
                }
            }
        }
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        match self {
            Self::Csv(s) => s.is_empty(row, col),
            Self::Stored(s) => s.cell(row.0, col.0) == ValueRef::Empty,
        }
    }

    fn same_emptiness_until(&self, row: Row, col: Col, direction: Direction) -> Row {
        let s = match self {
            Self::Csv(s) => return s.same_emptiness_until(row, col, direction),
            Self::Stored(s) => s,
        };
        let target = if self.is_empty(row, col) {
            Fill::Empty
        } else {
            Fill::Full
        };
        let chunk_rows = crate::formula::CHUNK_ROWS_U32;
        let chunks = s.rows().div_ceil(chunk_rows);
        let mut k = row.0 / chunk_rows;
        if s.fill(k * chunk_rows, col.0) != Some(target) {
            return row;
        }
        match direction {
            Direction::Forward => {
                while k + 1 < chunks && s.fill((k + 1) * chunk_rows, col.0) == Some(target) {
                    k += 1;
                }
                Row(((k + 1) * chunk_rows).min(s.rows()) - 1)
            }
            Direction::Backward => {
                while k > 0 && s.fill((k - 1) * chunk_rows, col.0) == Some(target) {
                    k -= 1;
                }
                Row(k * chunk_rows)
            }
        }
    }
}
