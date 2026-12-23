//! Writing a document: back as CSV, or as a `.geisty` file.
//!
//! Rows nobody edited are copied byte-for-byte, line ending included. Edited
//! and new rows are written in the file's dialect; within an edited row, the
//! fields nobody edited are still copied exactly as they were (quotes and
//! all). So a one-cell edit to a 1 GB file changes exactly that cell's bytes.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::base::BaseData;
use super::base_index;
use super::calc::ColumnValues;
use super::order::{FIRST_ADDED, Id, Order};
use crate::coord::{Cursor, Row};
use crate::csv::{CsvTable, Dialect, FieldSpan, write_quoted_field};
use crate::formula::CHUNK_ROWS;
use crate::store::{self, Cell, Extra, RowSource, StoredSheet};

/// A consistent copy of a document's contents, for writing on another
/// thread while editing continues.
#[derive(Debug, Clone)]
pub struct Snapshot {
    base: Option<BaseData>,
    rows: Order,
    cols: Order,
    /// The column ids in order, for writing cells by position.
    col_ids: Vec<Id>,
    /// How many columns the file had: fewer now means some were deleted, so
    /// rows can't be copied raw.
    base_cols: u32,
    /// Rows with edited cells, by column, sorted: chunks without any can be
    /// copied from a `.geisty` base as they are.
    edited_by_col: FxHashMap<Id, Vec<Id>>,
    /// Text to write for edited cells (formula cells as their values).
    cells: FxHashMap<(Id, Id), Box<str>>,
    edited_rows: FxHashMap<Id, u32>,
    computed: Computed,
    native: Native,
}

/// What only a `.geisty` file keeps: the formulas themselves and the view.
#[derive(Debug, Clone, Default)]
pub(crate) struct Native {
    /// Cells holding formulas, stored as formulas rather than values.
    pub(crate) formula_cells: FxHashSet<(Id, Id)>,
    /// Header, cursor and formula sources by position.
    pub(crate) extra: Extra,
}

/// Formula values a snapshot writes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Computed {
    /// Column formulas' values, by column.
    pub(crate) columns: FxHashMap<Id, Arc<ColumnValues>>,
    /// The header row, which column formulas skip.
    pub(crate) header_row: Option<Id>,
    /// How many formulas are written as values.
    pub(crate) formulas: usize,
}

/// What a write did that the user should hear about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteReport {
    /// Bytes written.
    pub bytes: u64,
    /// Characters the file's encoding can't represent, written as `?`.
    pub lost_chars: usize,
    /// Formulas written as their values (CSV holds no formulas).
    pub formulas: usize,
}

impl Snapshot {
    #[expect(
        clippy::too_many_arguments,
        reason = "a plain copy of the document's parts, built in one place"
    )]
    pub(super) fn new(
        base: Option<BaseData>,
        rows: Order,
        cols: Order,
        cells: FxHashMap<(Id, Id), Box<str>>,
        edited_rows: FxHashMap<Id, u32>,
        computed: Computed,
        native: Native,
        base_cols: u32,
    ) -> Self {
        let col_ids = (0..cols.len()).filter_map(|c| cols.get(c)).collect();
        let mut edited_by_col: FxHashMap<Id, Vec<Id>> = FxHashMap::default();
        for &(r, c) in cells.keys() {
            edited_by_col.entry(c).or_default().push(r);
        }
        for rows in edited_by_col.values_mut() {
            rows.sort_unstable();
        }
        Self {
            base,
            rows,
            cols,
            col_ids,
            base_cols,
            edited_by_col,
            cells,
            edited_rows,
            computed,
            native,
        }
    }

    /// The snapshot with the cursor to save in a `.geisty` file.
    #[must_use]
    pub fn with_cursor(mut self, cursor: Cursor) -> Self {
        self.native.extra.cursor = (cursor.row.0, cursor.col.0);
        self
    }

    fn table(&self) -> Option<&Arc<CsvTable>> {
        self.base.as_ref().and_then(BaseData::table)
    }

    /// The text to write for a cell that doesn't come from the file: an
    /// edit, or a column formula's value.
    fn written_text<'a>(&'a self, id: Id, cid: Id, buf: &'a mut String) -> Option<&'a str> {
        if Some(id) != self.computed.header_row
            && let Some(values) = self.computed.columns.get(&cid)
        {
            buf.clear();
            if let Some(v) = values.get(id) {
                v.write_display(buf);
            }
            return Some(buf.as_str());
        }
        self.cells.get(&(id, cid)).map(AsRef::as_ref)
    }

    fn dialect(&self) -> Dialect {
        self.table().map_or_else(Dialect::default, |t| *t.dialect())
    }

    /// Writes the document as CSV to `out`.
    ///
    /// Stretches of consecutive untouched rows are copied from the file as
    /// one slice each, so writing a big file with few edits runs at memory
    /// speed rather than paying per row.
    pub fn write_csv(&self, out: &mut impl Write) -> io::Result<WriteReport> {
        let dialect = self.dialect();
        let mut w = RowWriter {
            out,
            report: WriteReport::default(),
            ends_with_newline: self.table().is_none_or(|t| t.ends_with_terminator()),
            total: self.rows.len(),
            pos: 0,
            line: Vec::with_capacity(4096),
            spans: Vec::new(),
        };
        if dialect.bom.len() > 0 {
            w.out.write_all(&[0xEF, 0xBB, 0xBF])?;
            w.report.bytes += 3;
        }
        let mut edited: Vec<Id> = self
            .edited_rows
            .keys()
            .copied()
            .filter(|&id| id < FIRST_ADDED)
            .collect();
        edited.sort_unstable();
        w.report.formulas = self.computed.formulas;
        let raw_ok = self.cols.is_identity()
            && self.cols.len() >= self.base_cols
            && self.computed.columns.is_empty();
        for run in self.rows.runs() {
            let end = run.first + u64::from(run.len);
            let mut id = run.first;
            while id < end {
                if let (Some(table), true) = (self.table(), raw_ok && id < FIRST_ADDED) {
                    let k = edited.partition_point(|&e| e < id);
                    let stop = edited.get(k).copied().filter(|&e| e < end).unwrap_or(end);
                    if stop > id {
                        w.raw(table, base_index(id)..base_index(stop), dialect)?;
                        id = stop;
                        continue;
                    }
                }
                self.write_row(&mut w, id, dialect)?;
                id += 1;
            }
        }
        w.out.flush()?;
        Ok(w.report)
    }

    /// Writes one row that isn't copied raw: edited, new, or with columns
    /// rearranged.
    fn write_row<W: Write>(
        &self,
        w: &mut RowWriter<'_, W>,
        id: Id,
        dialect: Dialect,
    ) -> io::Result<()> {
        w.line.clear();
        let mut terminator: &[u8] = dialect.terminator.bytes();
        let row = Row(base_index(id.min(FIRST_ADDED - 1)));
        let base = match &self.base {
            Some(BaseData::Csv(table)) if id < FIRST_ADDED => {
                let original = table.row_terminator(row);
                if !original.is_empty() {
                    terminator = original;
                }
                RowBase::Csv(table, row)
            }
            Some(BaseData::Stored(s)) if id < FIRST_ADDED => RowBase::Stored(s, row.0),
            _ => RowBase::None,
        };
        w.report.lost_chars += self.serialize(base, id, &mut w.spans, &mut w.line);
        w.pos += 1;
        if w.pos < w.total || w.ends_with_newline {
            w.line.extend_from_slice(terminator);
        }
        w.out.write_all(&w.line)?;
        w.report.bytes += w.line.len() as u64;
        Ok(())
    }

    /// Writes one row's fields. Fields nobody edited are copied raw from the
    /// file. Returns the number of characters the encoding lost.
    fn serialize(
        &self,
        base: RowBase<'_>,
        id: Id,
        spans: &mut Vec<FieldSpan>,
        line: &mut Vec<u8>,
    ) -> usize {
        let dialect = self.dialect();
        let bytes: &[u8] = if let RowBase::Csv(table, row) = base {
            table.split_row(row, spans)
        } else {
            spans.clear();
            &[]
        };
        let original_fields = spans.len();
        let mut buf = String::new();
        let mut stored = String::new();
        // A new row, or one as wide as the file's rows, gets the sheet's full
        // width (so an added column stays aligned). A row that was short in
        // the file keeps its fields, or up to its last non-empty cell.
        let full = match base {
            RowBase::Csv(table, _) => original_fields >= table.initial_width() as usize,
            _ => true,
        };
        let count = if full {
            self.cols.len()
        } else {
            (0..self.cols.len())
                .rev()
                .find(|&c| {
                    let cid = self.cols.get(c).expect("c < len");
                    match self.written_text(id, cid, &mut buf) {
                        Some(text) => !text.is_empty(),
                        None => cid < FIRST_ADDED && (base_index(cid) as usize) < original_fields,
                    }
                })
                .map_or(0, |c| c + 1)
        };
        let mut lost = 0;
        for c in 0..count {
            if c > 0 {
                line.push(dialect.delimiter);
            }
            let cid = self.cols.get(c).expect("c < len");
            if let Some(text) = self.written_text(id, cid, &mut buf) {
                lost += write_quoted_field(text, dialect, line);
            } else if cid >= FIRST_ADDED {
            } else if let RowBase::Stored(s, row) = base {
                stored.clear();
                s.write_text(row, base_index(cid), &mut stored);
                lost += write_quoted_field(&stored, dialect, line);
            } else if let Some(span) = spans.get(base_index(cid) as usize) {
                line.extend_from_slice(&bytes[span.start..span.end]);
            }
        }
        lost
    }

    /// Writes the document to `path` safely: to a temporary file beside it,
    /// flushed to disk, then renamed over `path`, so a crash never leaves a
    /// half-written file. Keeps the original file's permissions.
    pub fn save(&self, path: &Path) -> io::Result<WriteReport> {
        let native = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("geisty"));
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file path"))?;
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(".geisty-tmp");
        let tmp = path.with_file_name(tmp_name);
        let result = (|| {
            let file = File::create(&tmp)?;
            if let Ok(meta) = fs::metadata(path) {
                file.set_permissions(meta.permissions())?;
            }
            let mut out = BufWriter::with_capacity(1 << 20, file);
            let report = if native {
                self.write_geisty(&mut out)?
            } else {
                self.write_csv(&mut out)?
            };
            out.into_inner()
                .map_err(io::IntoInnerError::into_error)?
                .sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(report)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

impl Snapshot {
    /// Writes the document as a `.geisty` file: every cell's text, formulas
    /// as formulas, and the header and cursor.
    pub fn write_geisty<W: Write + io::Seek>(&self, out: &mut W) -> io::Result<WriteReport> {
        let bytes = store::write(self, &self.native.extra, out)?;
        out.flush()?;
        Ok(WriteReport {
            bytes,
            ..WriteReport::default()
        })
    }
}

/// Where an output row's untouched cells come from.
#[derive(Clone, Copy)]
enum RowBase<'a> {
    None,
    Csv(&'a CsvTable, Row),
    Stored(&'a StoredSheet, u32),
}

/// Scratch for reading a row: field spans and a cell's text.
#[derive(Default)]
pub struct RowScratch {
    spans: Vec<FieldSpan>,
    text: String,
}

impl RowSource for Snapshot {
    type Scratch = RowScratch;

    fn rows(&self) -> u32 {
        self.rows.len()
    }

    fn cols(&self) -> u32 {
        self.cols.len()
    }

    fn row(
        &self,
        row: u32,
        wanted: &[bool],
        scratch: &mut RowScratch,
        cell: &mut dyn FnMut(u32, Cell<'_>),
    ) {
        let Some(id) = self.rows.get(row) else { return };
        // Most rows have no edits: skip the lookups for them.
        let edited = self.edited_rows.contains_key(&id);
        let bytes: &[u8] = match &self.base {
            Some(BaseData::Csv(table)) if id < FIRST_ADDED => {
                table.split_row(Row(base_index(id)), &mut scratch.spans)
            }
            _ => {
                scratch.spans.clear();
                &[]
            }
        };
        for (c, &cid) in (0..).zip(&self.col_ids) {
            // Under a column formula, the cells it hides are stored, so
            // removing the formula later shows them again.
            if !wanted.get(c as usize).copied().unwrap_or(true) {
                continue;
            }
            if edited {
                if self.native.formula_cells.contains(&(id, cid)) {
                    continue;
                }
                if let Some(text) = self.cells.get(&(id, cid)) {
                    cell(c, Cell::Text(text));
                    continue;
                }
            }
            if id >= FIRST_ADDED || cid >= FIRST_ADDED {
                continue;
            }
            match &self.base {
                Some(BaseData::Csv(table)) => {
                    if let Some(&span) = scratch.spans.get(base_index(cid) as usize) {
                        scratch.text.clear();
                        table.write_span(bytes, span, &mut scratch.text);
                        cell(c, Cell::Text(&scratch.text));
                    }
                }
                Some(BaseData::Stored(s)) => {
                    cell(c, Cell::Stored(s.cell(base_index(id), base_index(cid))));
                }
                None => {}
            }
        }
    }

    fn raw_chunk(&self, col: u32, k: usize) -> Option<(&[u8], store::Fill)> {
        let Some(BaseData::Stored(s)) = &self.base else {
            return None;
        };
        let cid = *self.col_ids.get(col as usize)?;
        if cid >= FIRST_ADDED {
            return None;
        }
        let (bytes, fill, n) = s.raw_chunk(base_index(cid), k)?;
        // The output chunk must be exactly the stored one: the same rows, in
        // place, none edited in this column.
        let start = u32::try_from(k * CHUNK_ROWS).ok()?;
        let len = u32::try_from(n).ok()?;
        if (self.rows.len() - start).min(crate::formula::CHUNK_ROWS_U32) != len {
            return None;
        }
        let mut runs = self.rows.segments(start..start + len);
        let run = runs.next()?;
        if runs.next().is_some() || run.first != Id::from(start) || run.len != len {
            return None;
        }
        if let Some(rows) = self.edited_by_col.get(&cid) {
            let first = rows.partition_point(|&r| r < Id::from(start));
            if rows.get(first).is_some_and(|&r| r < Id::from(start + len)) {
                return None;
            }
        }
        Some((bytes, fill))
    }
}

/// Output state while writing rows.
struct RowWriter<'a, W: Write> {
    out: &'a mut W,
    report: WriteReport,
    ends_with_newline: bool,
    /// Rows to write in all, and rows written so far.
    total: u32,
    pos: u32,
    line: Vec<u8>,
    spans: Vec<FieldSpan>,
}

impl<W: Write> RowWriter<'_, W> {
    /// Copies file rows `rows` exactly. Fixes up the line ending only where
    /// the order changed what comes last: the file's unterminated last row
    /// gets one if rows now follow it, and a terminated row that is now last
    /// in a file that ended without one loses it.
    fn raw(
        &mut self,
        table: &CsvTable,
        rows: std::ops::Range<u32>,
        dialect: Dialect,
    ) -> io::Result<()> {
        let n = rows.end - rows.start;
        let last = Row(rows.end - 1);
        let mut bytes = table.rows_bytes(rows);
        self.pos += n;
        let is_last = self.pos == self.total;
        let term = table.row_terminator(last);
        if is_last && !self.ends_with_newline {
            bytes = &bytes[..bytes.len() - term.len()];
        }
        self.out.write_all(bytes)?;
        self.report.bytes += bytes.len() as u64;
        if !is_last && term.is_empty() {
            let t = dialect.terminator.bytes();
            self.out.write_all(t)?;
            self.report.bytes += t.len() as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::doc;
    use super::super::{Block, Document};
    use crate::coord::{Col, Row};

    fn written(d: &Document) -> String {
        let mut out = Vec::new();
        d.snapshot().write_csv(&mut out).expect("writes to memory");
        String::from_utf8(out).expect("utf-8")
    }

    fn block(rows: &[&[&str]]) -> Block {
        rows.iter()
            .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
            .collect()
    }

    /// Files with quirks that must survive an unedited round trip exactly.
    const QUIRKY: &[&str] = &[
        "a,b\n1,2\n",
        "a,b\r\n1,2\r\n",
        "a,b\n1,2",
        "\u{FEFF}a,b\n1,2\n",
        "a,\"b\"\"c\",  spaced  \n\"multi\nline\",x\n",
        "ragged,row,here\nshort\n,\nwide,er,than,header\n",
        "mixed\r\nendings\nhere\r",
        "\"unterminated,quote\n",
        "a;b\n1,5;2\n",
        "\n\n\n",
    ];

    #[test]
    fn unedited_files_round_trip_byte_for_byte() {
        for text in QUIRKY {
            assert_eq!(&written(&doc(text)), text, "{text:?}");
        }
    }

    #[test]
    fn an_edit_changes_only_that_field() {
        let mut d = doc("id,\"quoted name\",note\r\n1,\"x\",keep  \r\n2,y,z\r\n");
        d.set_cell(Row(1), Col(2), "new, with comma");
        assert_eq!(
            written(&d),
            "id,\"quoted name\",note\r\n1,\"x\",\"new, with comma\"\r\n2,y,z\r\n"
        );
    }

    #[test]
    fn deleted_and_inserted_rows() {
        let mut d = doc("h\nr1\nr2\n");
        d.delete_rows(1..2);
        d.insert_rows(Row(2), &block(&[&["last \"one\""]]));
        assert_eq!(written(&d), "h\nr2\n\"last \"\"one\"\"\"\n");
    }

    #[test]
    fn reordered_rows_fix_up_line_endings_around_the_old_last_row() {
        // "b" was last without a newline; now a row follows it, and "a" is last.
        let mut d = doc("a\nb");
        d.delete_rows(0..1);
        d.insert_rows(Row(1), &block(&[&["a"]]));
        assert_eq!(written(&d), "b\na");
        let mut d = doc("h\nx\ny\n");
        d.delete_rows(1..2);
        assert_eq!(written(&d), "h\ny\n");
    }

    #[test]
    fn untouched_stretches_around_edits_are_copied_exactly() {
        let mut d = doc("a,b\r\n\"1\",2\r\n3,4\n5,6\r\n7,8");
        d.set_cell(Row(2), Col(0), "x");
        assert_eq!(written(&d), "a,b\r\n\"1\",2\r\nx,4\n5,6\r\n7,8");
    }

    #[test]
    fn a_file_without_a_final_newline_still_ends_without_one() {
        let mut d = doc("a\nb");
        d.insert_rows(Row(2), &block(&[&["c"]]));
        assert_eq!(written(&d), "a\nb\nc");
    }

    #[test]
    fn column_edits_rewrite_rows_but_keep_untouched_fields_raw() {
        let mut d = doc("a,\"b\",c\n1,\"2\",3\n");
        d.delete_cols(0..1);
        assert_eq!(written(&d), "\"b\",c\n\"2\",3\n");
    }

    #[test]
    fn deleting_the_last_column_removes_it_from_untouched_rows() {
        let mut d = doc("a,b,c\n1,2,3\n");
        d.delete_cols(2..3);
        assert_eq!(written(&d), "a,b\n1,2\n");
    }

    #[test]
    fn ragged_rows_keep_their_width_when_edited() {
        let mut d = doc("a,b,c\nshort\n");
        d.set_cell(Row(1), Col(0), "SHORT");
        assert_eq!(written(&d), "a,b,c\nSHORT\n");
        d.set_cell(Row(1), Col(2), "x");
        assert_eq!(written(&d), "a,b,c\nSHORT,,x\n");
    }

    #[test]
    fn new_documents_write_plain_csv() {
        let mut d = Document::empty();
        d.set_cell(Row(1), Col(1), "x");
        assert_eq!(written(&d), ",\n,x\n");
    }

    #[test]
    fn save_replaces_the_file_atomically_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("geisty-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("data.csv");
        std::fs::write(&path, "a\n1\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        let table = crate::csv::CsvTable::open(&path).expect("opens");
        let mut d = Document::from_table(std::sync::Arc::new(table));
        d.set_cell(Row(1), Col(0), "2");
        let report = d.snapshot().save(&path).expect("saves");
        assert_eq!(report.bytes, 4);
        // The memory-mapped original is still readable while the new file
        // replaces it.
        assert_eq!(written(&d), "a\n2\n");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "a\n2\n");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(
            std::fs::read_dir(&dir).expect("dir").count(),
            1,
            "no temp left"
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
