//! One window's editor state: the document, column widths, scroll position,
//! vim state, header row, saving and the status line. Platform-independent,
//! so its behaviour is tested headlessly; the Mac view only forwards events
//! to it and draws what it describes.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use geisty_core::csv::{CsvTable, HeaderRow, Summary};
use geisty_core::doc::{
    Document, HistoryParts, NotKept, RecalcDone, RecalcJob, Snapshot, WriteReport, keep_history,
};
use geisty_core::store::StoredSheet;
use geisty_core::{
    Align, CellSource, Col, ColumnLayout, Cursor, Direction, GridMetrics, GridSize, Row, Viewport,
};
use geisty_vim::{Clipboard, EditMode, Effect, Env, ExCommand, Key, Selection, Vim};

use crate::load::LoadEvent;
use crate::scene::{EditorView, cell_area};

/// Rows sampled from the top to size columns to their contents.
const WIDTH_SAMPLE_ROWS: u32 = 200;
/// Column widths in characters: the narrowest, widest and default.
const MIN_CHARS: u16 = 3;
const MAX_CHARS: u16 = 40;
const DEFAULT_CHARS: u16 = 12;

/// The document as drawn: grown to include the cursor, which may sit one
/// past the last row or column (after Enter or Tab), or on the first cell of
/// an empty sheet.
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
    doc: &'a Document,
    size: GridSize,
}

impl CellSource for Shown<'_> {
    fn size(&self) -> GridSize {
        self.size
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        self.doc.write_cell(row, col, out)
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        self.doc.is_empty(row, col)
    }

    fn same_emptiness_until(&self, row: Row, col: Col, direction: Direction) -> Row {
        self.doc.same_emptiness_until(row, col, direction)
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
#[derive(Debug)]
pub enum PaneEffect {
    /// Redraw.
    Redraw,
    /// Close the window.
    Close,
    /// Write a file in the background, then pass the result to
    /// [`Pane::on_saved`].
    Save(Box<SaveJob>),
}

/// Identity, size and modification time of a file, to notice outside
/// changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    inode: u64,
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            inode: meta.ino(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// A save to run off the main thread.
#[derive(Debug)]
pub struct SaveJob {
    snapshot: Snapshot,
    path: PathBuf,
    state: usize,
    rows: u32,
    quit: bool,
    /// Whether this writes the document's own file (rather than a copy).
    own: bool,
    /// The undo history to keep with the file, and the folder to keep it in.
    history: Option<(PathBuf, HistoryParts)>,
}

impl SaveJob {
    /// Writes the file, then its undo history. Blocks for as long as the
    /// writes take.
    pub fn run(self: Box<Self>) -> SaveDone {
        let result = self.snapshot.save(&self.path);
        let history = match (&result, &self.history) {
            (Ok(_), Some((dir, parts))) => {
                keep_history(dir, &self.path, parts, crate::load::is_native(&self.path)).err()
            }
            _ => None,
        };
        SaveDone {
            job: self,
            result,
            history,
        }
    }
}

/// A finished save.
#[derive(Debug)]
pub struct SaveDone {
    job: Box<SaveJob>,
    result: io::Result<WriteReport>,
    /// Why the undo history wasn't kept, if it wasn't.
    history: Option<NotKept>,
}

/// One window's editor state.
#[derive(Debug)]
pub struct Pane {
    doc: Document,
    /// The file the document was opened from or last saved as.
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
    name: String,
    load: LoadState,
    header: HeaderRow,
    /// Width of each column in characters; columns past the end use the default.
    col_chars: Vec<u16>,
    /// Columns `col_chars` was sampled for.
    sampled_cols: u32,
    /// Advance of one character in device pixels.
    char_px: f64,
    /// Column widths in device pixels.
    pub layout: ColumnLayout,
    laid_out_cols: u32,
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
    saving: bool,
    /// When the running recalculation started, if one is running.
    recalculating: Option<Instant>,
    /// A `:w` waiting for formulas to finish: path, force, quit.
    write_after_recalc: Option<(Option<String>, bool, bool)>,
    /// Where undo histories are kept; none: they aren't.
    undo_dir: Option<PathBuf>,
}

impl Pane {
    /// A pane named `name` for the file at `path` (if any), at a display
    /// `scale` where one character is `char_px` device pixels wide.
    fn new(name: String, path: Option<PathBuf>, load: LoadState, scale: f64, char_px: f64) -> Self {
        let mut pane = Self {
            doc: Document::empty(),
            path,
            stamp: None,
            name,
            load,
            header: HeaderRow::Absent,
            col_chars: Vec::new(),
            sampled_cols: 0,
            char_px,
            layout: ColumnLayout::uniform(0, 0.0),
            laid_out_cols: 0,
            metrics: GridMetrics::scaled(scale),
            viewport: Viewport::default(),
            vim: Vim::default(),
            message: None,
            scale,
            load_started: None,
            opened_ms: 0.0,
            saving: false,
            recalculating: None,
            write_after_recalc: None,
            undo_dir: None,
        };
        pane.relayout();
        pane
    }

    /// The same pane, keeping undo histories in `dir`.
    #[must_use]
    pub fn with_undo_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.undo_dir = dir;
        self
    }

    /// An empty, unnamed sheet.
    pub fn untitled(scale: f64, char_px: f64) -> Self {
        Self::new(
            "untitled".to_owned(),
            None,
            LoadState::Ready,
            scale,
            char_px,
        )
    }

    /// An empty pane waiting for `name` to load, from `path` if it is a file.
    pub fn loading(name: String, path: Option<PathBuf>, scale: f64, char_px: f64) -> Self {
        let mut pane = Self::new(name, path, LoadState::Indexing, scale, char_px);
        pane.load_started = Some(Instant::now());
        pane
    }

    /// The document.
    pub fn doc(&self) -> &Document {
        &self.doc
    }

    /// The document as drawn, grown to include the cursor.
    pub fn shown(&self) -> Shown<'_> {
        let size = self.doc.size();
        let cursor = self.vim.cursor;
        Shown {
            doc: &self.doc,
            size: GridSize {
                rows: size.rows.max(cursor.row.0.saturating_add(1)),
                cols: size.cols.max(cursor.col.0.saturating_add(1)),
            },
        }
    }

    /// The visual selection, for drawing.
    pub fn selection(&self) -> Option<Selection> {
        self.vim.selection(self.shown().size)
    }

    /// The cell editor, for drawing.
    pub fn editor_view(&self) -> Option<EditorView<'_>> {
        self.vim.editing().map(|(at, editor)| EditorView {
            at,
            text: editor.chars(),
            caret: editor.caret(),
            insert: editor.mode() == EditMode::Insert,
        })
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
            LoadEvent::Stored(sheet) => self.show_stored(&sheet),
            LoadEvent::History(history) => {
                self.doc.restore_history(*history);
            }
            LoadEvent::NewFile => {
                self.load = LoadState::Ready;
                self.load_started = None;
                self.message = Some(format!("\"{}\" [New]", self.name));
            }
            LoadEvent::Failed(message) => {
                self.load = LoadState::Failed;
                self.message = Some(message);
            }
        }
    }

    fn show_table(&mut self, table: Arc<CsvTable>) {
        let header = table.dialect().header;
        self.doc = Document::from_table(table);
        self.stamp = self.path.as_deref().and_then(FileStamp::of);
        self.load = LoadState::Summarizing;
        self.set_header(header);
        self.vim.cursor = self.vim.cursor.clamped(self.doc.size());
        self.relayout();
        if let Some(started) = self.load_started {
            self.opened_ms = started.elapsed().as_secs_f64() * 1000.0;
            self.message = Some(format!("opened in {:.0} ms", self.opened_ms));
        }
    }

    fn show_stored(&mut self, sheet: &Arc<StoredSheet>) {
        self.doc = Document::from_stored(sheet);
        self.stamp = self.path.as_deref().and_then(FileStamp::of);
        self.load = LoadState::Ready;
        let header = if sheet.header() {
            HeaderRow::Present
        } else {
            HeaderRow::Absent
        };
        self.set_header(header);
        let (row, col) = sheet.cursor();
        self.vim.cursor = Cursor::new(row, col).clamped(self.doc.size());
        self.relayout();
        self.viewport
            .reveal(self.vim.cursor, &self.metrics, &self.layout);
        if let Some(started) = self.load_started.take() {
            self.opened_ms = started.elapsed().as_secs_f64() * 1000.0;
            self.message = Some(format!("opened in {:.0} ms", self.opened_ms));
        }
    }

    fn add_summary(&mut self, summary: Arc<Summary>) {
        self.doc.set_summary(summary);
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
        self.laid_out_cols = u32::MAX;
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
        let size = self.shown().size;
        self.viewport
            .scroll_by(dx, dy, &self.metrics, &self.layout, size);
    }

    /// Handles a key press. `clipboard` is the system clipboard.
    pub fn key(&mut self, key: Key, clipboard: &mut dyn Clipboard) -> PaneEffect {
        self.message = None;
        self.load_started = None;
        if self.load == LoadState::Indexing
            && self.vim.command_line().is_none()
            && key != Key::Char(':')
        {
            self.message = Some("Still loading: only : commands work yet".to_owned());
            return PaneEffect::Redraw;
        }
        let rows_before = self.doc.size().rows;
        let mut env = Env {
            doc: &mut self.doc,
            clipboard,
            top_row: self.viewport.top_row(&self.metrics),
            page_rows: self.viewport.page_rows(&self.metrics),
        };
        let effect = match self.vim.handle(key, &mut env) {
            Effect::Run(ExCommand::Quit) => return PaneEffect::Close,
            Effect::Run(ExCommand::SetHeader(header)) => {
                self.set_header(header);
                PaneEffect::Redraw
            }
            Effect::Run(ExCommand::Write { path, force, quit }) => self.write(path, force, quit),
            Effect::Message(message) => {
                self.message = Some(message);
                PaneEffect::Redraw
            }
            Effect::None | Effect::Moved | Effect::Changed | Effect::CommandLine => {
                PaneEffect::Redraw
            }
        };
        if self.doc.size().rows != rows_before {
            self.set_header(self.header);
        }
        self.relayout();
        self.viewport
            .reveal(self.vim.cursor, &self.metrics, &self.layout);
        effect
    }

    /// The recalculation formulas need, if any and none is running. Run it
    /// off the main thread and pass the result to [`Pane::recalc_done`].
    pub fn take_recalc(&mut self) -> Option<RecalcJob> {
        if self.recalculating.is_some() {
            return None;
        }
        let job = self.doc.recalc_job()?;
        self.recalculating = Some(Instant::now());
        Some(job)
    }

    /// Takes a finished recalculation's values. A `:w` that was waiting for
    /// them starts now.
    pub fn recalc_done(&mut self, done: RecalcDone) -> PaneEffect {
        self.doc.finish_recalc(done);
        self.recalculating = None;
        if !self.doc.needs_recalc()
            && let Some((path, force, quit)) = self.write_after_recalc.take()
        {
            return self.write(path, force, quit);
        }
        PaneEffect::Redraw
    }

    /// Notes that a recalculation couldn't be started.
    pub fn recalc_failed(&mut self) {
        self.recalculating = None;
        self.message = Some("Couldn't start calculating formulas".to_owned());
    }

    /// Starts `:w`: checks the target, then hands a snapshot to a
    /// background save. Waits for formulas first, so their values are
    /// current.
    fn write(&mut self, path: Option<String>, force: bool, quit: bool) -> PaneEffect {
        let fail = |pane: &mut Self, message: &str| {
            pane.message = Some(message.to_owned());
            PaneEffect::Redraw
        };
        if self.saving {
            return fail(self, "Still writing the last save");
        }
        if self.recalculating.is_some() || self.doc.needs_recalc() {
            self.write_after_recalc = Some((path, force, quit));
            return fail(self, "Calculating; writing when done…");
        }
        if self.load == LoadState::Indexing {
            return fail(self, "Can't write while the file is loading");
        }
        let target = match (path, &self.path) {
            (Some(p), _) => expand_home(&p),
            (None, Some(own)) => own.clone(),
            (None, None) => return fail(self, "E32: No file name"),
        };
        let own = self.path.as_ref().is_none_or(|p| *p == target);
        let exists = target.exists();
        if own
            && !force
            && let Some(stamp) = self.stamp
            && FileStamp::of(&target) != Some(stamp)
        {
            return fail(
                self,
                "WARNING: The file has changed since geisty read it (add ! to write anyway)",
            );
        }
        if exists && !force && (!own || self.stamp.is_none()) {
            return fail(self, "E13: File exists (add ! to override)");
        }
        if own && self.path.is_none() {
            self.name = display_name(&target);
            self.path = Some(target.clone());
        }
        self.saving = true;
        self.message = Some(format!("writing \"{}\"…", display_name(&target)));
        let history = self
            .undo_dir
            .clone()
            .filter(|_| own && self.doc.has_history())
            .map(|dir| (dir, self.doc.history_parts()));
        PaneEffect::Save(Box::new(SaveJob {
            history,
            snapshot: self.doc.snapshot().with_cursor(self.vim.cursor),
            path: target,
            state: self.doc.state(),
            rows: self.doc.size().rows,
            quit,
            own,
        }))
    }

    /// Applies the result of a background save.
    pub fn on_saved(&mut self, done: SaveDone) -> PaneEffect {
        self.saving = false;
        let SaveDone {
            job,
            result,
            history,
        } = done;
        match result {
            Ok(report) => {
                if job.own {
                    self.doc.mark_saved_at(job.state);
                    self.stamp = FileStamp::of(&job.path);
                }
                let mut message = format!(
                    "\"{}\" {}L, {}B written",
                    display_name(&job.path),
                    job.rows,
                    report.bytes
                );
                if report.formulas > 0 {
                    let _ = write!(
                        message,
                        " ({} formula{} written as values: :w {}.geisty keeps them)",
                        report.formulas,
                        if report.formulas == 1 { "" } else { "s" },
                        job.path
                            .file_stem()
                            .map_or_else(|| "name".into(), |s| s.to_string_lossy().into_owned())
                    );
                }
                if let Some(why) = history {
                    let _ = write!(message, " (undo history not kept: {why})");
                }
                if report.lost_chars > 0 {
                    let _ = write!(
                        message,
                        " ({} characters not in the file's encoding were written as ?)",
                        report.lost_chars
                    );
                }
                self.message = Some(message);
                if job.quit {
                    return PaneEffect::Close;
                }
            }
            Err(e) => {
                self.message = Some(format!("E212: Can't write \"{}\": {e}", job.path.display()));
            }
        }
        PaneEffect::Redraw
    }

    /// Reports a save that couldn't be started.
    pub fn save_failed(&mut self, error: &io::Error) {
        self.saving = false;
        self.message = Some(format!("E212: Can't start writing: {error}"));
    }

    /// Whether the window may close (closing it or quitting the app): only
    /// without unsaved changes. Otherwise explains in the status line.
    pub fn may_close(&mut self) -> bool {
        if self.doc.is_modified() {
            self.message =
                Some("E37: No write since last change (:w to write, :q! to discard)".to_owned());
            return false;
        }
        true
    }

    /// Whether there are unsaved changes.
    pub fn is_modified(&self) -> bool {
        self.doc.is_modified()
    }

    /// Pins the first row as a header, or unpins it.
    fn set_header(&mut self, header: HeaderRow) {
        self.header = header;
        self.doc.set_header(header == HeaderRow::Present);
        let rows = self.doc.size().rows;
        self.viewport.frozen_rows = u32::from(header == HeaderRow::Present && rows > 1);
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        self.scroll(0.0, 0.0);
    }

    /// Rebuilds column widths when the number of columns changed: resamples
    /// widths in characters if the document's columns changed, then converts
    /// them to pixels.
    fn relayout(&mut self) {
        let doc_cols = self.doc.size().cols;
        if doc_cols != self.sampled_cols {
            self.col_chars = sample_widths(&self.doc);
            self.sampled_cols = doc_cols;
            self.laid_out_cols = u32::MAX;
        }
        let cols = self.shown().size.cols;
        if cols == self.laid_out_cols {
            return;
        }
        self.laid_out_cols = cols;
        let pad = 2.0 * self.metrics.cell_padding;
        let widths = (0..cols as usize).map(|c| {
            let chars = self.col_chars.get(c).copied().unwrap_or(DEFAULT_CHARS);
            (f64::from(chars) * self.char_px + pad).round()
        });
        self.layout = ColumnLayout::from_widths(widths);
        self.clamp_scroll();
    }

    /// Writes the left side of the status line: the command line, or the
    /// mode and a message or the cursor cell (and its column name when there
    /// is a header).
    pub fn status_left(&self, out: &mut String) {
        if let Some(line) = self.vim.command_line() {
            out.push(':');
            out.push_str(line);
            out.push('▏');
            return;
        }
        let mode = self.vim.mode_label();
        if !mode.is_empty() {
            out.push_str(mode);
            out.push_str("  ");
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
            self.doc.write_cell(Row(0), col, out);
        }
    }

    /// Writes the right side of the status line: name, size and progress.
    pub fn status_right(&self, out: &mut String) {
        let size = self.doc.size();
        out.push_str(&self.name);
        if self.doc.is_modified() {
            out.push_str(" [+]");
        }
        out.push_str("  ");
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
                // Only recalculations long enough to notice.
                if self
                    .recalculating
                    .is_some_and(|t| t.elapsed() > Duration::from_millis(100))
                {
                    out.push_str("  calculating…");
                }
            }
        }
    }
}

/// `~/x` to the home directory.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// A file's name for messages.
fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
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
fn sample_widths(sheet: &Document) -> Vec<u16> {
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
    use geisty_vim::{MemoryClipboard, parse_keys};

    use super::*;

    fn csv_pane(text: &str) -> Pane {
        let mut pane = Pane::loading("t.csv".to_owned(), None, 1.0, 8.0);
        pane.resize([800.0, 600.0]);
        let table =
            CsvTable::from_bytes(text.as_bytes().to_vec(), DialectHint::default()).expect("loads");
        pane.on_load(LoadEvent::Indexed(Arc::new(table)));
        pane
    }

    fn type_keys(pane: &mut Pane, keys: &str) -> Vec<PaneEffect> {
        let mut clip = MemoryClipboard::default();
        parse_keys(keys)
            .into_iter()
            .map(|k| pane.key(k, &mut clip))
            .collect()
    }

    /// Types `keys`, which must end in a write, and runs the save.
    fn save(pane: &mut Pane, keys: &str) -> PaneEffect {
        match type_keys(pane, keys).pop() {
            Some(PaneEffect::Save(job)) => pane.on_saved(job.run()),
            other => panic!("expected a save, got {other:?}; status {}", left(pane)),
        }
    }

    /// A temporary directory removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("geisty-pane-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).expect("write test file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open(path: &Path) -> Pane {
        let mut pane = Pane::loading(display_name(path), Some(path.to_owned()), 1.0, 8.0);
        pane.resize([800.0, 600.0]);
        let table = CsvTable::open(path).expect("opens");
        pane.on_load(LoadEvent::Indexed(Arc::new(table)));
        pane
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
        assert!(matches!(
            type_keys(&mut pane, ":q<CR>").last(),
            Some(PaneEffect::Close)
        ));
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
        let mut pane = Pane::loading("t.csv".to_owned(), None, 1.0, 8.0);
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
        let mut pane = Pane::loading("big.csv".to_owned(), None, 1.0, 8.0);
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
        let mut pane = Pane::loading("x.csv".to_owned(), None, 1.0, 8.0);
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
        let mut pane = csv_pane(&"x\n".repeat(1000));
        pane.scroll(0.0, 2200.0);
        let top = pane.viewport.top_row(&pane.metrics);
        pane.rescale(2.0, 16.0);
        pane.resize([1600.0, 1200.0]);
        assert_eq!(pane.viewport.top_row(&pane.metrics), top);
    }

    #[test]
    fn edits_show_the_mode_and_mark_the_file_modified() {
        let mut pane = csv_pane("a,b\n1,2\n");
        type_keys(&mut pane, "jix");
        assert_eq!(left(&pane), "-- INSERT --  A2  a");
        type_keys(&mut pane, "<Esc>");
        assert_eq!(left(&pane), "-- EDIT --  A2  a");
        type_keys(&mut pane, "<Esc>");
        assert_eq!(left(&pane), "A2  a");
        assert_eq!(right(&pane), "t.csv [+]  2 rows × 2 cols  reading…");
        let editor = pane.editor_view();
        assert!(editor.is_none());
    }

    #[test]
    fn closing_with_unsaved_changes_is_refused() {
        let mut pane = csv_pane("a\n1\n");
        assert!(pane.may_close());
        type_keys(&mut pane, "x");
        assert!(!pane.may_close());
        assert_eq!(
            left(&pane),
            "E37: No write since last change (:w to write, :q! to discard)"
        );
        type_keys(&mut pane, "u");
        assert!(pane.may_close());
    }

    #[test]
    fn keys_wait_for_the_file_to_load() {
        let mut pane = Pane::loading("big.csv".to_owned(), None, 1.0, 8.0);
        type_keys(&mut pane, "x");
        assert_eq!(left(&pane), "Still loading: only : commands work yet");
        assert!(matches!(
            type_keys(&mut pane, ":q<CR>").last(),
            Some(PaneEffect::Close)
        ));
    }

    #[test]
    fn write_saves_the_file_and_clears_modified() {
        let dir = TempDir::new("write");
        let path = dir.file("data.csv", "name,n\r\nfoo,1\r\nbar,2\r\n");
        let mut pane = open(&path);
        type_keys(&mut pane, "jla0<Esc><Esc>");
        assert!(pane.is_modified());
        assert!(matches!(save(&mut pane, ":w<CR>"), PaneEffect::Redraw));
        assert_eq!(left(&pane), "\"data.csv\" 3L, 23B written");
        assert!(!pane.is_modified());
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "name,n\r\nfoo,10\r\nbar,2\r\n"
        );
    }

    #[test]
    fn write_waits_for_formulas_and_writes_their_values() {
        let dir = TempDir::new("formulas");
        let path = dir.file("data.csv", "price,qty\n2,3\n4,5\n");
        let mut pane = open(&path);
        type_keys(&mut pane, ":col total = price * qty<CR>");
        let effects = type_keys(&mut pane, ":w<CR>");
        assert!(matches!(effects.last(), Some(PaneEffect::Redraw)));
        assert_eq!(left(&pane), "Calculating; writing when done…");
        let job = pane.take_recalc().expect("formulas to compute");
        assert!(pane.take_recalc().is_none(), "one at a time");
        let PaneEffect::Save(save) = pane.recalc_done(job.run()) else {
            panic!("the waiting write starts");
        };
        pane.on_saved(save.run());
        assert_eq!(
            left(&pane),
            "\"data.csv\" 3L, 29B written (1 formula written as values: :w data.geisty keeps them)"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "price,qty,total\n2,3,6\n4,5,20\n"
        );
    }

    #[test]
    fn geisty_files_keep_formulas_and_the_cursor() {
        let dir = TempDir::new("native");
        let csv = dir.file("data.csv", "price,qty\n2,3\n4,5\n");
        let mut pane = open(&csv);
        type_keys(&mut pane, ":col total = price * qty<CR>j");
        let job = pane.take_recalc().expect("formulas");
        assert!(matches!(pane.recalc_done(job.run()), PaneEffect::Redraw));
        let native = dir.0.join("data.geisty");
        let keys = format!(":w {}<CR>", native.display());
        let PaneEffect::Save(save) = type_keys(&mut pane, &keys).pop().expect("an effect") else {
            panic!("saves; status {}", left(&pane));
        };
        pane.on_saved(save.run());
        assert!(
            left(&pane).starts_with("\"data.geisty\""),
            "{}",
            left(&pane)
        );

        let mut back = Pane::loading("data.geisty".into(), Some(native.clone()), 1.0, 8.0);
        back.resize([800.0, 600.0]);
        let events = std::cell::RefCell::new(Vec::new());
        crate::load::load(&crate::load::Source::File(native), None, |e| {
            events.borrow_mut().push(e);
        });
        for e in events.into_inner() {
            back.on_load(e);
        }
        let job = back.take_recalc().expect("formulas recalculate on open");
        back.recalc_done(job.run());
        assert_eq!(back.vim.cursor, Cursor::new(1, 2), "the cursor as saved");
        assert_eq!(
            back.doc.column_formula(Col(2)).as_deref(),
            Some("price * qty")
        );
        let mut s = String::new();
        back.doc.write_cell(Row(2), Col(2), &mut s);
        assert_eq!(s, "20");
    }

    /// Opens `path` the way the app does, keeping histories in `undo`.
    fn open_with_history(path: &Path, undo: &Path) -> Pane {
        let mut pane = Pane::loading(display_name(path), Some(path.to_owned()), 1.0, 8.0)
            .with_undo_dir(Some(undo.to_owned()));
        pane.resize([800.0, 600.0]);
        let events = std::cell::RefCell::new(Vec::new());
        let source = crate::load::Source::File(path.to_owned());
        crate::load::load(&source, Some(undo), |e| events.borrow_mut().push(e));
        for e in events.into_inner() {
            pane.on_load(e);
        }
        pane
    }

    #[test]
    fn undo_reaches_past_a_save_after_reopening() {
        for name in ["data.csv", "data.geisty"] {
            let dir = TempDir::new(&format!("undofile-{name}"));
            let undo = dir.0.join("undo");
            let csv = dir.file("data.csv", "a,b\n1,2\n3,4\n");
            let path = dir.0.join(name);
            if name == "data.geisty" {
                let mut convert = open(&csv);
                let keys = format!(":w {}<CR>", path.display());
                let PaneEffect::Save(job) = type_keys(&mut convert, &keys).pop().expect("saves")
                else {
                    panic!("saves; status {}", left(&convert));
                };
                convert.on_saved(job.run());
            }
            let mut pane = open_with_history(&path, &undo);
            type_keys(&mut pane, "xjdd");
            let PaneEffect::Save(job) = type_keys(&mut pane, ":w<CR>").pop().expect("an effect")
            else {
                panic!("saves; status {}", left(&pane));
            };
            pane.on_saved(job.run());
            assert!(!left(&pane).contains("not kept"), "{}", left(&pane));
            assert!(
                undo.read_dir().expect("undo folder").count() == 1,
                "one undo file"
            );

            let grid = |p: &Pane| {
                let size = p.doc.size();
                p.doc.block(0..size.rows, 0..size.cols)
            };
            let saved = grid(&pane);
            type_keys(&mut pane, "u");
            let before = grid(&pane);
            type_keys(&mut pane, "u");
            let first = grid(&pane);
            assert_ne!(before, saved);

            let mut back = open_with_history(&path, &undo);
            assert_eq!(grid(&back), saved, "{name}");
            assert!(!back.doc.is_modified());
            type_keys(&mut back, "u");
            assert_eq!(grid(&back), before, "{name}: undone past the save");
            type_keys(&mut back, "u");
            assert_eq!(grid(&back), first, "{name}");
            type_keys(&mut back, "<C-r><C-r>");
            assert_eq!(grid(&back), saved);
            assert!(!back.doc.is_modified(), "back at the saved state");

            // Changed elsewhere: the history no longer fits, so isn't used.
            if name == "data.csv" {
                fs::write(&path, "other\n").expect("write");
                let mut other = open_with_history(&path, &undo);
                type_keys(&mut other, "u");
                assert_eq!(grid(&other), [["other"]]);
                assert!(!other.doc.is_modified(), "nothing to undo");
            }
        }
    }

    #[test]
    fn wq_closes_after_writing() {
        let dir = TempDir::new("wq");
        let path = dir.file("data.csv", "a\n");
        let mut pane = open(&path);
        type_keys(&mut pane, "x");
        assert!(matches!(save(&mut pane, ":wq<CR>"), PaneEffect::Close));
        assert_eq!(fs::read_to_string(&path).expect("read"), "\n");
    }

    #[test]
    fn outside_changes_need_a_bang_to_overwrite() {
        let dir = TempDir::new("outside");
        let path = dir.file("data.csv", "a\n");
        let mut pane = open(&path);
        fs::write(&path, "changed elsewhere, and longer\n").expect("write");
        type_keys(&mut pane, "x:w<CR>");
        assert_eq!(
            left(&pane),
            "WARNING: The file has changed since geisty read it (add ! to write anyway)"
        );
        save(&mut pane, ":w!<CR>");
        assert_eq!(fs::read_to_string(&path).expect("read"), "\n");
    }

    #[test]
    fn writing_a_copy_keeps_the_original_name() {
        let dir = TempDir::new("copy");
        let path = dir.file("data.csv", "a\n");
        let other = dir.file("other.csv", "old\n");
        let mut pane = open(&path);
        type_keys(&mut pane, "x");
        let copy = format!(":w {}<CR>", other.display());
        type_keys(&mut pane, &copy);
        assert_eq!(left(&pane), "E13: File exists (add ! to override)");
        save(&mut pane, &copy.replacen(":w", ":w!", 1));
        assert_eq!(fs::read_to_string(&other).expect("read"), "\n");
        assert_eq!(fs::read_to_string(&path).expect("read"), "a\n");
        assert_eq!(pane.name(), "data.csv");
        assert!(pane.is_modified(), "the document's own file is unchanged");
    }

    #[test]
    fn untitled_sheets_need_a_name_and_take_it() {
        let dir = TempDir::new("untitled");
        let mut pane = Pane::untitled(1.0, 8.0);
        pane.resize([800.0, 600.0]);
        type_keys(&mut pane, "iname<Tab>iage<CR>");
        type_keys(&mut pane, ":w<CR>");
        assert_eq!(left(&pane), "E32: No file name");
        let path = dir.0.join("people.csv");
        save(&mut pane, &format!(":w {}<CR>", path.display()));
        assert_eq!(pane.name(), "people.csv");
        assert!(!pane.is_modified());
        assert_eq!(fs::read_to_string(&path).expect("read"), "name,age\n");
    }

    #[test]
    fn the_cursor_may_sit_just_past_the_data() {
        let mut pane = Pane::untitled(1.0, 8.0);
        pane.resize([800.0, 600.0]);
        assert_eq!(pane.shown().size, GridSize { rows: 1, cols: 1 });
        type_keys(&mut pane, "ia<Tab>");
        assert_eq!(pane.shown().size, GridSize { rows: 1, cols: 2 });
        assert!(pane.layout.width(Col(1)) > 0.0, "the new column is drawn");
    }

    #[test]
    fn new_columns_are_sized_again() {
        let mut pane = csv_pane("id,description\n1,a fairly long description here\n");
        type_keys(&mut pane, "ycP");
        assert_eq!(pane.layout.width(Col(1)), f64::from(MIN_CHARS) * 8.0 + 12.0);
        assert_eq!(pane.layout.width(Col(2)), 30.0 * 8.0 + 12.0);
    }
}
