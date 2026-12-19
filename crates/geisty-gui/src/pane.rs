//! One window's editor state: the sheet, column widths, scroll position,
//! vim state, header row and status line. Platform-independent, so its
//! behaviour is tested headlessly; the Mac view only forwards events to it
//! and draws what it describes.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use geisty_core::csv::{CsvSheet, CsvTable, HeaderRow, Summary};
use geisty_core::{
    Align, CellSource, Col, ColumnLayout, Cursor, Direction, GridMetrics, GridSize, Row,
    SyntheticSheet, Viewport,
};
use geisty_vim::{Effect, ExCommand, Key, MotionContext, Vim};

use crate::load::LoadEvent;
use crate::scene::cell_area;

/// Rows sampled from the top to size columns to their contents.
const WIDTH_SAMPLE_ROWS: u32 = 200;
/// Column widths in characters: the narrowest, widest and default.
const MIN_CHARS: u16 = 3;
const MAX_CHARS: u16 = 40;
const DEFAULT_CHARS: u16 = 12;

/// The sheet shown in a pane. An enum rather than a trait object so the
/// renderer's per-cell calls are statically dispatched.
#[derive(Debug)]
pub enum AnySheet {
    /// Nothing yet (a file is loading, or failed to load).
    Empty,
    /// Generated demo data.
    Synthetic(SyntheticSheet),
    /// A CSV file.
    Csv(CsvSheet),
}

impl CellSource for AnySheet {
    fn size(&self) -> GridSize {
        match self {
            Self::Empty => GridSize::default(),
            Self::Synthetic(s) => s.size(),
            Self::Csv(s) => s.size(),
        }
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        match self {
            Self::Empty => Align::Left,
            Self::Synthetic(s) => s.write_cell(row, col, out),
            Self::Csv(s) => s.write_cell(row, col, out),
        }
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        match self {
            Self::Empty => true,
            Self::Synthetic(s) => s.is_empty(row, col),
            Self::Csv(s) => s.is_empty(row, col),
        }
    }

    fn same_emptiness_until(&self, row: Row, col: Col, direction: Direction) -> Row {
        match self {
            Self::Csv(s) => s.same_emptiness_until(row, col, direction),
            Self::Empty | Self::Synthetic(_) => row,
        }
    }
}

/// How far loading has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    /// Everything is loaded.
    Ready,
    /// Reading the file and finding its rows.
    Indexing,
    /// Rows are shown; reading every row for the exact column count.
    Summarizing,
    /// The file couldn't be loaded.
    Failed,
}

/// What the window must do after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneEffect {
    /// Redraw.
    Redraw,
    /// Close the window.
    Close,
}

/// One window's editor state.
#[derive(Debug)]
pub struct Pane {
    sheet: AnySheet,
    name: String,
    load: LoadState,
    header: HeaderRow,
    /// Width of each column in characters; columns past the end use the default.
    col_chars: Vec<u16>,
    /// Advance of one character in device pixels.
    char_px: f64,
    /// Column widths in device pixels.
    pub layout: ColumnLayout,
    /// Row height, header and gutter sizes in device pixels.
    pub metrics: GridMetrics,
    /// Scroll position and size of the cell area.
    pub viewport: Viewport,
    /// Mode and cursor.
    pub vim: Vim,
    message: Option<String>,
    scale: f64,
    /// When loading started, until the load report has been shown.
    load_started: Option<Instant>,
    /// How long until the sheet could be shown, in milliseconds.
    opened_ms: f64,
}

impl Pane {
    /// A pane named `name` showing `sheet`, at a display `scale` where one
    /// character is `char_px` device pixels wide.
    fn new(sheet: AnySheet, name: String, load: LoadState, scale: f64, char_px: f64) -> Self {
        let mut pane = Self {
            sheet,
            name,
            load,
            header: HeaderRow::Absent,
            col_chars: Vec::new(),
            char_px,
            layout: ColumnLayout::uniform(0, 0.0),
            metrics: GridMetrics::scaled(scale),
            viewport: Viewport::default(),
            vim: Vim::default(),
            message: None,
            scale,
            load_started: None,
            opened_ms: 0.0,
        };
        pane.relayout();
        pane
    }

    /// The demo: 10M rows of generated data.
    pub fn demo(scale: f64, char_px: f64) -> Self {
        let sheet = AnySheet::Synthetic(SyntheticSheet::new(10_000_000, 50));
        Self::new(sheet, "demo".to_owned(), LoadState::Ready, scale, char_px)
    }

    /// An empty pane waiting for `name` to load.
    pub fn loading(name: String, scale: f64, char_px: f64) -> Self {
        let mut pane = Self::new(AnySheet::Empty, name, LoadState::Indexing, scale, char_px);
        pane.load_started = Some(Instant::now());
        pane
    }

    /// The sheet.
    pub fn sheet(&self) -> &AnySheet {
        &self.sheet
    }

    /// The name shown in the title bar.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Loading progress.
    pub fn load_state(&self) -> &LoadState {
        &self.load
    }

    /// Applies progress from the background load.
    pub fn on_load(&mut self, event: LoadEvent) {
        match event {
            LoadEvent::Indexed(table) => self.show_table(table),
            LoadEvent::Summarized(summary) => self.add_summary(summary),
            LoadEvent::Failed(message) => {
                self.load = LoadState::Failed;
                self.message = Some(message);
            }
        }
    }

    fn show_table(&mut self, table: Arc<CsvTable>) {
        let header = table.dialect().header;
        self.sheet = AnySheet::Csv(CsvSheet::new(table));
        self.load = LoadState::Summarizing;
        self.col_chars = sample_widths(&self.sheet);
        self.set_header(header);
        self.vim.cursor = self.vim.cursor.clamped(self.sheet.size());
        self.relayout();
        if let Some(started) = self.load_started {
            self.opened_ms = started.elapsed().as_secs_f64() * 1000.0;
            self.message = Some(format!("opened in {:.0} ms", self.opened_ms));
        }
    }

    fn add_summary(&mut self, summary: Arc<Summary>) {
        if let AnySheet::Csv(sheet) = &mut self.sheet {
            sheet.set_summary(summary);
        }
        self.load = LoadState::Ready;
        self.relayout();
        // Report, unless the user has started typing.
        if let Some(started) = self.load_started.take() {
            let all_ms = started.elapsed().as_secs_f64() * 1000.0;
            self.message = Some(format!(
                "opened in {:.0} ms, all rows read in {all_ms:.0} ms",
                self.opened_ms
            ));
        }
    }

    /// Sets the display scale (Retina is 2) and the character width at it.
    pub fn rescale(&mut self, scale: f64, char_px: f64) {
        let ratio = scale / self.scale;
        self.viewport.scroll_x *= ratio;
        self.viewport.scroll_y *= ratio;
        self.scale = scale;
        self.char_px = char_px;
        self.metrics = GridMetrics::scaled(scale);
        self.relayout();
    }

    /// Sets the drawable size in device pixels.
    pub fn resize(&mut self, surface: [f64; 2]) {
        let [w, h] = cell_area(&self.metrics, surface);
        self.viewport.width = w;
        self.viewport.height = h;
        self.clamp_scroll();
    }

    /// Scrolls by a pixel delta.
    pub fn scroll(&mut self, dx: f64, dy: f64) {
        self.viewport
            .scroll_by(dx, dy, &self.metrics, &self.layout, self.sheet.size());
    }

    /// Handles a key press.
    pub fn key(&mut self, key: Key) -> PaneEffect {
        self.message = None;
        self.load_started = None;
        let ctx = MotionContext {
            sheet: &self.sheet,
            top_row: self.viewport.top_row(&self.metrics),
            page_rows: self.viewport.page_rows(&self.metrics),
        };
        match self.vim.handle(key, &ctx) {
            Effect::Run(ExCommand::Quit) => return PaneEffect::Close,
            Effect::Run(ExCommand::SetHeader(header)) => self.set_header(header),
            Effect::Message(message) => self.message = Some(message),
            Effect::None | Effect::Moved | Effect::CommandLine => {}
        }
        self.viewport
            .reveal(self.vim.cursor, &self.metrics, &self.layout);
        PaneEffect::Redraw
    }

    /// Pins the first row as a header, or unpins it.
    fn set_header(&mut self, header: HeaderRow) {
        self.header = header;
        let rows = self.sheet.size().rows;
        self.viewport.frozen_rows = u32::from(header == HeaderRow::Present && rows > 1);
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        self.scroll(0.0, 0.0);
    }

    /// Rebuilds column widths in pixels from widths in characters.
    fn relayout(&mut self) {
        let cols = self.sheet.size().cols;
        let pad = 2.0 * self.metrics.cell_padding;
        let widths = (0..cols as usize).map(|c| {
            let chars = self.col_chars.get(c).copied().unwrap_or(DEFAULT_CHARS);
            (f64::from(chars) * self.char_px + pad).round()
        });
        self.layout = ColumnLayout::from_widths(widths);
        self.clamp_scroll();
    }

    /// Writes the left side of the status line: the command line, a message,
    /// or the cursor cell (and its column name when there is a header).
    pub fn status_left(&self, out: &mut String) {
        if let Some(line) = self.vim.command_line() {
            out.push(':');
            out.push_str(line);
            out.push('▏');
            return;
        }
        if let Some(message) = &self.message {
            out.push_str(message);
            return;
        }
        let Cursor { row, col } = self.vim.cursor;
        col.write_name(out);
        row.write_name(out);
        if self.header == HeaderRow::Present && self.viewport.frozen_rows > 0 {
            out.push_str("  ");
            self.sheet.write_cell(Row(0), col, out);
        }
    }

    /// Writes the right side of the status line: name, size and progress.
    pub fn status_right(&self, out: &mut String) {
        let size = self.sheet.size();
        let _ = write!(out, "{}  ", self.name);
        match self.load {
            LoadState::Indexing => out.push_str("loading…"),
            LoadState::Failed => out.push_str("failed"),
            LoadState::Ready | LoadState::Summarizing => {
                write_count(out, size.rows);
                out.push_str(" rows × ");
                write_count(out, size.cols);
                out.push_str(" cols");
                if self.load == LoadState::Summarizing {
                    out.push_str("  reading…");
                }
            }
        }
    }
}

/// Writes `n` with thousands separators: 10,000,000. Doesn't allocate (it
/// runs every frame).
fn write_count(out: &mut String, n: u32) {
    let mut digits = [0_u8; 10];
    let mut len = 0;
    let mut rest = n;
    loop {
        digits[len] = b'0' + u8::try_from(rest % 10).expect("a digit");
        len += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    for i in (0..len).rev() {
        out.push(char::from(digits[i]));
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
    }
}

/// Each column's width in characters, from the widest of the first rows,
/// clamped to a readable range.
fn sample_widths(sheet: &AnySheet) -> Vec<u16> {
    let size = sheet.size();
    let mut widths = vec![MIN_CHARS; size.cols as usize];
    let mut text = String::new();
    for r in 0..size.rows.min(WIDTH_SAMPLE_ROWS) {
        for (c, width) in widths.iter_mut().enumerate() {
            text.clear();
            let col = Col(u32::try_from(c).expect("column count is a u32"));
            sheet.write_cell(Row(r), col, &mut text);
            let chars = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
            *width = (*width).max(chars.min(MAX_CHARS));
        }
    }
    widths
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "test widths are small integers, exactly representable"
)]
mod tests {
    use geisty_core::csv::DialectHint;
    use geisty_vim::parse_keys;

    use super::*;

    fn csv_pane(text: &str) -> Pane {
        let mut pane = Pane::loading("t.csv".to_owned(), 1.0, 8.0);
        pane.resize([800.0, 600.0]);
        let table =
            CsvTable::from_bytes(text.as_bytes().to_vec(), DialectHint::default()).expect("loads");
        pane.on_load(LoadEvent::Indexed(Arc::new(table)));
        pane
    }

    fn type_keys(pane: &mut Pane, keys: &str) -> Vec<PaneEffect> {
        parse_keys(keys).into_iter().map(|k| pane.key(k)).collect()
    }

    fn left(pane: &Pane) -> String {
        let mut s = String::new();
        pane.status_left(&mut s);
        s
    }

    fn right(pane: &Pane) -> String {
        let mut s = String::new();
        pane.status_right(&mut s);
        s
    }

    #[test]
    fn detected_header_is_pinned_and_named_in_the_status_line() {
        let mut pane = csv_pane("name,price\nfoo,1.5\nbar,2\n");
        assert_eq!(pane.viewport.frozen_rows, 1);
        type_keys(&mut pane, "jl");
        assert_eq!(left(&pane), "B2  price");
    }

    #[test]
    fn set_noheader_unpins_the_first_row() {
        let mut pane = csv_pane("name,price\nfoo,1.5\nbar,2\n");
        type_keys(&mut pane, ":set noheader<CR>");
        assert_eq!(pane.viewport.frozen_rows, 0);
        assert_eq!(left(&pane), "A1");
        type_keys(&mut pane, ":set header<CR>");
        assert_eq!(pane.viewport.frozen_rows, 1);
    }

    #[test]
    fn quit_closes_the_window() {
        let mut pane = csv_pane("a\n1\n");
        assert_eq!(
            type_keys(&mut pane, ":q<CR>").last(),
            Some(&PaneEffect::Close)
        );
    }

    #[test]
    fn load_time_is_reported_until_the_first_key() {
        let mut pane = csv_pane("a\n1\n");
        assert!(left(&pane).starts_with("opened in "), "{}", left(&pane));
        type_keys(&mut pane, "j");
        assert_eq!(left(&pane), "A2  a");
    }

    #[test]
    fn braces_jump_over_long_runs_using_the_summary() {
        // Column B is empty for 200k rows, then has one value.
        let mut text = String::from("id,b\n");
        for r in 0..200_000 {
            let _ = writeln!(text, "{r},");
        }
        text.push_str("x,found\n");
        let table = Arc::new(
            CsvTable::from_bytes(text.into_bytes(), DialectHint::default()).expect("loads"),
        );
        let mut pane = Pane::loading("t.csv".to_owned(), 1.0, 8.0);
        pane.resize([800.0, 600.0]);
        pane.on_load(LoadEvent::Indexed(Arc::clone(&table)));
        pane.on_load(LoadEvent::Summarized(Arc::new(
            geisty_core::csv::summarize(&table),
        )));
        type_keys(&mut pane, "jl}");
        assert_eq!(pane.vim.cursor, Cursor::new(200_001, 1));
        type_keys(&mut pane, "{");
        assert_eq!(pane.vim.cursor, Cursor::new(0, 1), "back up to the header");
    }

    #[test]
    fn errors_show_until_the_next_key() {
        let mut pane = csv_pane("a\n1\n");
        type_keys(&mut pane, ":nope<CR>");
        assert_eq!(left(&pane), "Not an editor command: nope");
        type_keys(&mut pane, "j");
        assert_eq!(left(&pane), "A2  a");
    }

    #[test]
    fn command_line_shows_in_the_status_line() {
        let mut pane = csv_pane("a\n1\n");
        type_keys(&mut pane, ":se");
        assert_eq!(left(&pane), ":se▏");
    }

    #[test]
    fn columns_are_sized_to_their_contents() {
        let pane = csv_pane("id,description\n1,a fairly long description here\n");
        // 8px characters, 2 x 6px padding: at least MIN_CHARS wide.
        assert_eq!(pane.layout.width(Col(0)), f64::from(MIN_CHARS) * 8.0 + 12.0);
        assert_eq!(pane.layout.width(Col(1)), 30.0 * 8.0 + 12.0);
    }

    #[test]
    fn status_shows_progress_and_size() {
        let mut pane = Pane::loading("big.csv".to_owned(), 1.0, 8.0);
        assert_eq!(right(&pane), "big.csv  loading…");
        let table =
            CsvTable::from_bytes(b"a,b\n1,2\n".to_vec(), DialectHint::default()).expect("loads");
        let table = Arc::new(table);
        pane.on_load(LoadEvent::Indexed(Arc::clone(&table)));
        assert_eq!(right(&pane), "big.csv  2 rows × 2 cols  reading…");
        pane.on_load(LoadEvent::Summarized(Arc::new(
            geisty_core::csv::summarize(&table),
        )));
        assert_eq!(right(&pane), "big.csv  2 rows × 2 cols");
        assert_eq!(pane.load_state(), &LoadState::Ready);
    }

    #[test]
    fn failed_load_shows_the_error() {
        let mut pane = Pane::loading("x.csv".to_owned(), 1.0, 8.0);
        pane.on_load(LoadEvent::Failed("x.csv: no such file".to_owned()));
        assert_eq!(left(&pane), "x.csv: no such file");
        assert_eq!(right(&pane), "x.csv  failed");
    }

    #[test]
    fn counts_get_thousands_separators() {
        let mut s = String::new();
        for n in [0, 999, 1000, 15_553_765] {
            write_count(&mut s, n);
            s.push(' ');
        }
        assert_eq!(s, "0 999 1,000 15,553,765 ");
    }

    #[test]
    fn rescaling_keeps_the_same_rows_on_screen() {
        let mut pane = Pane::demo(1.0, 8.0);
        pane.resize([800.0, 600.0]);
        pane.scroll(0.0, 2200.0);
        let top = pane.viewport.top_row(&pane.metrics);
        pane.rescale(2.0, 16.0);
        pane.resize([1600.0, 1200.0]);
        assert_eq!(pane.viewport.top_row(&pane.metrics), top);
    }
}
