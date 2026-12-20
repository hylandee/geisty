//! Builds the GPU instance lists for one frame: everything the renderer
//! draws is either a solid quad or a glyph quad.
//!
//! Pure Rust and platform-independent so it is unit-tested and benchmarked
//! headlessly. Owns its buffers and reuses them: no allocation per frame once
//! warm.

use std::ops::Range;

use geisty_core::{Align, CellSource, Col, ColumnLayout, Cursor, GridMetrics, Row, Viewport};

use geisty_vim::Selection;

use crate::glyphs::GlyphTable;
use crate::theme::{Rgba, Theme};

/// A solid rectangle. Layout matches `struct Quad` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadInstance {
    /// x, y, width, height in device pixels (y down).
    pub rect: [f32; 4],
    /// Fill colour.
    pub color: Rgba,
}

/// A glyph rectangle. Layout matches `struct Glyph` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphInstance {
    /// x, y, width, height in device pixels (y down).
    pub rect: [f32; 4],
    /// Atlas x, y, width, height in pixels.
    pub uv: [f32; 4],
    /// Text colour.
    pub color: Rgba,
}

const _: () = assert!(size_of::<QuadInstance>() == 32);
const _: () = assert!(size_of::<GlyphInstance>() == 48);

/// An axis-aligned rectangle used for clipping, `[x0, y0, x1, y1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Clip([f32; 4]);

impl Clip {
    fn intersect(self, other: Self) -> Self {
        let [a0, a1, a2, a3] = self.0;
        let [b0, b1, b2, b3] = other.0;
        Self([a0.max(b0), a1.max(b1), a2.min(b2), a3.min(b3)])
    }
}

/// Everything that determines a frame.
#[derive(Clone, Debug)]
pub struct FrameInput<'a, S: CellSource> {
    /// The data.
    pub sheet: &'a S,
    /// Column widths.
    pub layout: &'a ColumnLayout,
    /// Row height, header and gutter sizes.
    pub metrics: &'a GridMetrics,
    /// Scroll position and cell-area size.
    pub viewport: &'a Viewport,
    /// The cursor cell.
    pub cursor: Cursor,
    /// Glyph metrics.
    pub glyphs: &'a GlyphTable,
    /// Colours.
    pub theme: &'a Theme,
    /// Drawable size in device pixels.
    pub surface: [f32; 2],
    /// Text for the left side of the status line (cursor, command line).
    pub status_left: &'a str,
    /// Text for the right side of the status line (file, timings).
    pub status_right: &'a str,
    /// The visual selection.
    pub selection: Option<Selection>,
    /// The cell editor, while a cell is being edited.
    pub editor: Option<EditorView<'a>>,
}

/// The cell editor, for drawing.
#[derive(Clone, Copy, Debug)]
pub struct EditorView<'a> {
    /// The cell being edited.
    pub at: Cursor,
    /// Its text.
    pub text: &'a [char],
    /// Caret position, in chars.
    pub caret: usize,
    /// Insert mode (a bar caret) rather than the editor's normal mode (a
    /// block over the character).
    pub insert: bool,
}

/// Where the editor box is on screen: its row and horizontal extent.
#[derive(Clone, Copy)]
struct EditorBox {
    row: u32,
    x0: f32,
    x1: f32,
}

/// The instance lists for one frame.
#[derive(Debug, Default)]
pub struct Scene {
    /// Solid quads, drawn first, in order.
    pub quads: Vec<QuadInstance>,
    /// Glyphs, drawn after all quads.
    pub glyphs: Vec<GlyphInstance>,
    /// Characters drawn as `?` because they have no glyph yet.
    pub missing: Vec<char>,
    scratch: String,
}

/// Height of the status line, which matches the row height.
pub fn status_height(metrics: &GridMetrics) -> f64 {
    metrics.row_height
}

/// The cell-area size for a drawable of `surface` pixels.
pub fn cell_area(metrics: &GridMetrics, surface: [f64; 2]) -> [f64; 2] {
    [
        (surface[0] - metrics.gutter_width).max(0.0),
        (surface[1] - metrics.header_height - status_height(metrics)).max(0.0),
    ]
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "screen-relative pixel values fit f32"
)]
fn f(v: f64) -> f32 {
    v as f32
}

/// Screen geometry shared by the parts of a frame.
#[derive(Clone, Copy)]
struct Bands {
    /// The whole cell area.
    cells: Clip,
    /// Pinned rows at the top of the cell area.
    pinned: Clip,
    /// The scrolling rows below them.
    scrolling: Clip,
    /// Number of pinned rows.
    frozen: u32,
}

impl Bands {
    fn for_row(self, row: u32) -> Clip {
        if row < self.frozen {
            self.pinned
        } else {
            self.scrolling
        }
    }
}

impl Scene {
    /// Rebuilds the instance lists for `input`, reusing existing capacity.
    ///
    /// Characters with no glyph yet are drawn as `?` and listed in
    /// [`Scene::missing`]; rasterise them and build again.
    pub fn build<S: CellSource>(&mut self, input: &FrameInput<'_, S>) {
        self.quads.clear();
        self.glyphs.clear();
        self.missing.clear();
        let m = input.metrics;
        let vp = input.viewport;
        let t = input.theme;
        let [sw, sh] = input.surface;
        let (gx, hy) = (f(m.gutter_width), f(m.header_height));
        let bottom = sh - f(status_height(m));
        let split = (hy + f(vp.pinned_height(m))).min(bottom);
        let bands = Bands {
            cells: Clip([gx, hy, sw, bottom]),
            pinned: Clip([gx, hy, sw, split]),
            scrolling: Clip([gx, split, sw, bottom]),
            frozen: vp.frozen_rows,
        };
        let range = vp.visible(m, input.layout, input.sheet.size());

        // Screen position of a cell's top-left corner.
        let cell_x = |c: u32| f(m.gutter_width + input.layout.x(Col(c)) - vp.scroll_x);
        let cell_y = |r: u32| f(m.header_height + vp.row_y(Row(r), m));
        let rh = f(m.row_height);

        if !range.pinned.is_empty() {
            self.push_quad([gx, hy, sw, split - hy], t.pinned_bg, bands.cells);
        }

        if let Some(sel) = &input.selection {
            self.build_selection(input, sel, &range, bands, (&cell_x, &cell_y));
        }

        // Cursor cell fill.
        let (cur_r, cur_c) = (input.cursor.row.0, input.cursor.col.0);
        let cur_w = f(input.layout.width(input.cursor.col));
        let mut cur_rect = [cell_x(cur_c), cell_y(cur_r), cur_w, rh];
        let cur_clip = bands.for_row(cur_r);
        self.push_quad(cur_rect, t.cursor_fill, cur_clip);
        let editor_box = input.editor.map(|ed| editor_box(input, ed, bands, &cell_x));

        // Grid lines: one per visible column / row boundary, ending at the
        // last row.
        let line = 1.0;
        let data_bottom = range
            .rows
            .clone()
            .last()
            .or_else(|| range.pinned.clone().last())
            .map_or(hy, |r| cell_y(r) + rh);
        for c in range.cols.clone() {
            let x = cell_x(c) + f(input.layout.width(Col(c))) - line;
            self.push_quad([x, hy, line, data_bottom - hy], t.grid_line, bands.cells);
        }
        for r in range.pinned.clone().chain(range.rows.clone()) {
            let y = cell_y(r) + rh - line;
            self.push_quad([gx, y, sw, line], t.grid_line, bands.for_row(r));
        }

        for rows in [range.pinned.clone(), range.rows.clone()] {
            self.build_cells(
                input,
                (rows, range.cols.clone()),
                bands,
                editor_box,
                (&cell_x, &cell_y),
            );
        }
        if !range.pinned.is_empty() {
            self.push_quad([gx, split - 1.0, sw, 1.0], t.pinned_rule, bands.cells);
        }
        if let (Some(ed), Some(b)) = (input.editor, editor_box) {
            self.build_editor(input, ed, b, bands.for_row(b.row), cell_y(b.row));
            cur_rect = [b.x0, cur_rect[1], b.x1 - b.x0, rh];
        }

        // Cursor border (2px), drawn over grid lines and spill masks.
        self.push_border(cur_rect, 2.0, t.cursor_border, cur_clip);

        self.build_headers(input, &range, bands, cell_x, cell_y);
        self.build_status(input);
    }

    /// Cell text. Left-aligned text wider than its cell spills right into
    /// empty neighbours, hiding the grid lines it crosses; numbers never spill.
    ///
    /// In the row being edited, cells under the editor box draw no text, and
    /// text to its left stops at the box.
    fn build_cells<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        (rows, cols): (Range<u32>, Range<u32>),
        bands: Bands,
        editor: Option<EditorBox>,
        (cell_x, cell_y): (&impl Fn(u32) -> f32, &impl Fn(u32) -> f32),
    ) {
        if cols.is_empty() {
            return;
        }
        let m = input.metrics;
        let (pad, rh) = (f(m.cell_padding), f(m.row_height));
        let width = |c: u32| f(input.layout.width(Col(c)));
        for r in rows {
            let (row, y) = (Row(r), cell_y(r));
            let mut band = bands.for_row(r);
            let editing = editor.filter(|e| e.row == r);
            if let Some(e) = editing {
                band = band.intersect(Clip([band.0[0], y, e.x0, y + rh]));
            }
            let mut c = spill_origin(input.sheet, row, cols.start);
            while c < cols.end {
                let mut text = std::mem::take(&mut self.scratch);
                text.clear();
                let align = input.sheet.write_cell(row, Col(c), &mut text);
                let mut next = c + 1;
                let hidden = editing.is_some_and(|e| cell_x(c) + width(c) > e.x0);
                if !text.is_empty() && !hidden {
                    let (x, w) = (cell_x(c), width(c));
                    let mut right = x + w;
                    if align == Align::Left {
                        let needed = x + pad + input.glyphs.measure(&text) + pad;
                        while right < needed
                            && next < cols.end
                            && input.sheet.is_empty(row, Col(next))
                        {
                            let mask = [right - 1.0, y, 1.0, rh - 1.0];
                            let bg = if r < bands.frozen {
                                input.theme.pinned_bg
                            } else {
                                input.theme.background
                            };
                            self.push_quad(mask, bg, band);
                            right += width(next);
                            next += 1;
                        }
                    }
                    let clip = band.intersect(Clip([x + pad / 2.0, y, right - pad / 2.0, y + rh]));
                    self.push_text(&text, align, [x + pad, y, w - 2.0 * pad, rh], input, clip);
                }
                self.scratch = text;
                c = next;
            }
        }
    }

    /// The visual selection: one rectangle per band of rows.
    fn build_selection<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        sel: &Selection,
        range: &geisty_core::VisibleRange,
        bands: Bands,
        (cell_x, cell_y): (&impl Fn(u32) -> f32, &impl Fn(u32) -> f32),
    ) {
        let rh = f(input.metrics.row_height);
        let width = |c: u32| f(input.layout.width(Col(c)));
        for (rows, band) in [
            (range.pinned.clone(), bands.pinned),
            (range.rows.clone(), bands.scrolling),
        ] {
            let (r0, r1) = (rows.start.max(sel.rows.start), rows.end.min(sel.rows.end));
            let (c0, c1) = (
                range.cols.start.max(sel.cols.start),
                range.cols.end.min(sel.cols.end),
            );
            if r0 < r1 && c0 < c1 {
                let (x0, x1) = (cell_x(c0), cell_x(c1 - 1) + width(c1 - 1));
                let (y0, y1) = (cell_y(r0), cell_y(r1 - 1) + rh);
                self.push_quad([x0, y0, x1 - x0, y1 - y0], input.theme.selection_fill, band);
            }
        }
    }

    /// The editor: a box over the cell, widened to fit the text, with the
    /// text scrolled to keep the caret in view.
    fn build_editor<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        ed: EditorView<'_>,
        b: EditorBox,
        band: Clip,
        y: f32,
    ) {
        let m = input.metrics;
        let t = input.theme;
        let (pad, rh) = (f(m.cell_padding), f(m.row_height));
        let g = input.glyphs;
        self.push_quad([b.x0, y, b.x1 - b.x0, rh], t.edit_bg, band);

        let mut text = std::mem::take(&mut self.scratch);
        text.clear();
        text.extend(ed.text.iter().map(|&ch| shown_char(ch)));
        let advance = |ch: char| g.get_or_fallback(ch).advance;
        let caret_x: f32 = text.chars().take(ed.caret).map(advance).sum();
        let char_w = text
            .chars()
            .nth(ed.caret)
            .map_or_else(|| advance('0'), advance);
        let avail = b.x1 - b.x0 - 2.0 * pad - char_w;
        let shift = (caret_x - avail).max(0.0);
        let x = b.x0 + pad - shift;
        let clip = band.intersect(Clip([b.x0 + pad / 2.0, y, b.x1 - pad / 2.0, y + rh]));
        self.push_line(&text, [x, y, rh], input, t.text, clip);
        self.scratch = text;

        let inset = (rh / 6.0).round();
        let caret = if ed.insert {
            [
                x + caret_x,
                y + inset,
                (rh / 12.0).round().max(1.0),
                rh - 2.0 * inset,
            ]
        } else {
            [x + caret_x, y + inset, char_w, rh - 2.0 * inset]
        };
        let color = if ed.insert { t.caret } else { t.caret_block };
        self.push_quad(caret, color, clip);
    }

    fn build_headers<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        range: &geisty_core::VisibleRange,
        bands: Bands,
        cell_x: impl Fn(u32) -> f32,
        cell_y: impl Fn(u32) -> f32,
    ) {
        let m = input.metrics;
        let t = input.theme;
        let [sw, sh] = input.surface;
        let (gx, hy, rh) = (f(m.gutter_width), f(m.header_height), f(m.row_height));
        let status_h = f(status_height(m));
        let header_clip = Clip([gx, 0.0, sw, hy]);
        let gutter = |band: Clip| Clip([0.0, band.0[1], gx, band.0[3]]);
        let everything = Clip([0.0, 0.0, sw, sh]);

        self.push_quad([0.0, 0.0, sw, hy], t.header_bg, everything);
        self.push_quad([0.0, hy, gx, sh - hy - status_h], t.header_bg, everything);
        let (cur_r, cur_c) = (input.cursor.row.0, input.cursor.col.0);
        let cur_w = f(input.layout.width(input.cursor.col));
        self.push_quad(
            [cell_x(cur_c), 0.0, cur_w, hy],
            t.header_active_bg,
            header_clip,
        );
        self.push_quad(
            [0.0, cell_y(cur_r), gx, rh],
            t.header_active_bg,
            gutter(bands.for_row(cur_r)),
        );
        self.push_quad([gx - 1.0, 0.0, 1.0, sh - status_h], t.grid_line, everything);
        self.push_quad([0.0, hy - 1.0, sw, 1.0], t.grid_line, everything);

        let mut text = std::mem::take(&mut self.scratch);
        for c in range.cols.clone() {
            text.clear();
            Col(c).write_name(&mut text);
            let w = f(input.layout.width(Col(c)));
            let tw = input.glyphs.measure(&text);
            let x = cell_x(c) + ((w - tw) / 2.0).round();
            let clip = header_clip.intersect(Clip([cell_x(c), 0.0, cell_x(c) + w, hy]));
            self.push_line(&text, [x, 0.0, hy], input, t.header_text, clip);
        }
        let pad = f(m.cell_padding);
        for r in range.pinned.clone().chain(range.rows.clone()) {
            text.clear();
            Row(r).write_name(&mut text);
            let tw = input.glyphs.measure(&text);
            self.push_line(
                &text,
                [gx - pad - tw, cell_y(r), rh],
                input,
                t.header_text,
                gutter(bands.for_row(r)),
            );
        }
        self.scratch = text;
    }

    fn build_status<S: CellSource>(&mut self, input: &FrameInput<'_, S>) {
        let t = input.theme;
        let m = input.metrics;
        let [sw, sh] = input.surface;
        let h = f(status_height(m));
        let y = sh - h;
        let clip = Clip([0.0, y, sw, sh]);
        let pad = f(m.cell_padding) * 2.0;
        self.push_quad([0.0, y, sw, h], t.status_bg, clip);

        let tw = input.glyphs.measure(input.status_right);
        let right_x = sw - pad - tw;
        self.push_line(
            input.status_right,
            [right_x, y, h],
            input,
            t.status_text,
            clip,
        );
        let left_clip = clip.intersect(Clip([0.0, y, right_x - pad, sh]));
        self.push_line(
            input.status_left,
            [pad, y, h],
            input,
            t.status_text,
            left_clip,
        );
    }

    /// Lays out `text` in `box_` (`x, y, w, h`) with the given alignment.
    fn push_text<S: CellSource>(
        &mut self,
        text: &str,
        align: Align,
        box_: [f32; 4],
        input: &FrameInput<'_, S>,
        clip: Clip,
    ) {
        let [x, y, w, h] = box_;
        let x = match align {
            Align::Left => x,
            Align::Right => x + w - input.glyphs.measure(text),
        };
        self.push_line(text, [x, y, h], input, input.theme.text, clip);
    }

    /// Lays out one line starting at pen x, vertically centred in `[y, y+h)`.
    fn push_line<S: CellSource>(
        &mut self,
        text: &str,
        [x, y, h]: [f32; 3],
        input: &FrameInput<'_, S>,
        color: Rgba,
        clip: Clip,
    ) {
        let g = input.glyphs;
        let baseline = (y + (h - (g.ascent + g.descent)) / 2.0 + g.ascent).round();
        let mut pen = x;
        for ch in text.chars() {
            let info = if let Some(info) = g.get(ch) {
                info
            } else {
                if !self.missing.contains(&ch) {
                    self.missing.push(ch);
                }
                g.get_or_fallback(ch)
            };
            if pen >= clip.0[2] {
                break;
            }
            let gx = (pen + info.left).round();
            let gy = baseline - info.top;
            if info.size[0] > 0.0 {
                let rect = [gx, gy, info.size[0], info.size[1]];
                let uv = [info.atlas[0], info.atlas[1], info.size[0], info.size[1]];
                self.push_glyph(rect, uv, color, clip);
            }
            pen += info.advance;
        }
    }

    fn push_quad(&mut self, rect: [f32; 4], color: Rgba, clip: Clip) {
        if let Some(rect) = clip_rect(rect, clip) {
            self.quads.push(QuadInstance { rect, color });
        }
    }

    fn push_border(&mut self, [x, y, w, h]: [f32; 4], t: f32, color: Rgba, clip: Clip) {
        self.push_quad([x, y, w, t], color, clip);
        self.push_quad([x, y + h - t, w, t], color, clip);
        self.push_quad([x, y + t, t, h - 2.0 * t], color, clip);
        self.push_quad([x + w - t, y + t, t, h - 2.0 * t], color, clip);
    }

    /// Pushes a glyph, cropping both its rectangle and its atlas region to `clip`.
    fn push_glyph(&mut self, rect: [f32; 4], uv: [f32; 4], color: Rgba, clip: Clip) {
        let Some(clipped) = clip_rect(rect, clip) else {
            return;
        };
        let dx = clipped[0] - rect[0];
        let dy = clipped[1] - rect[1];
        let uv = [uv[0] + dx, uv[1] + dy, clipped[2], clipped[3]];
        self.glyphs.push(GlyphInstance {
            rect: clipped,
            uv,
            color,
        });
    }
}

/// Where the editor box goes: over the cell, widened right to fit the text,
/// up to the edge of the screen.
fn editor_box<S: CellSource>(
    input: &FrameInput<'_, S>,
    ed: EditorView<'_>,
    bands: Bands,
    cell_x: &dyn Fn(u32) -> f32,
) -> EditorBox {
    let (r, c) = (ed.at.row.0, ed.at.col.0);
    let x = cell_x(c);
    let w = f(input.layout.width(Col(c)));
    let pad = f(input.metrics.cell_padding);
    let text_w: f32 = ed
        .text
        .iter()
        .map(|&ch| input.glyphs.get_or_fallback(shown_char(ch)).advance)
        .sum();
    let right = bands.for_row(r).0[2];
    let x1 = (x + w).max(x + text_w + 3.0 * pad).min(right.max(x + w));
    EditorBox { row: r, x0: x, x1 }
}

/// How a character in a cell is drawn on one line: line breaks as `↵`,
/// other control characters as spaces.
fn shown_char(ch: char) -> char {
    match ch {
        '\n' => '↵',
        c if c.is_control() => ' ',
        c => c,
    }
}

/// How many columns left of the screen to search for text that spills into
/// view. Text that starts further away than this is not drawn.
const SPILL_LOOKBACK: u32 = 32;

/// The column whose text is drawn first in `row`: `first` itself, or the
/// nearest non-empty cell to its left whose text may spill into view.
fn spill_origin<S: CellSource>(sheet: &S, row: Row, first: u32) -> u32 {
    if !sheet.is_empty(row, Col(first)) {
        return first;
    }
    (first.saturating_sub(SPILL_LOOKBACK)..first)
        .rev()
        .find(|&c| !sheet.is_empty(row, Col(c)))
        .unwrap_or(first)
}

/// Intersects `[x, y, w, h]` with `clip`; `None` if nothing remains.
fn clip_rect([x, y, w, h]: [f32; 4], clip: Clip) -> Option<[f32; 4]> {
    let [cx0, cy0, cx1, cy1] = clip.0;
    let x0 = x.max(cx0);
    let y0 = y.max(cy0);
    let x1 = (x + w).min(cx1);
    let y1 = (y + h).min(cy1);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "test values are small integers, exactly representable"
)]
mod tests {
    use geisty_core::{GridSize, SyntheticSheet};

    use super::*;

    struct Fixture {
        sheet: SyntheticSheet,
        layout: ColumnLayout,
        metrics: GridMetrics,
        viewport: Viewport,
        glyphs: GlyphTable,
    }

    impl Fixture {
        fn new(surface: [f64; 2]) -> Self {
            let metrics = GridMetrics {
                row_height: 20.0,
                header_height: 20.0,
                gutter_width: 40.0,
                cell_padding: 4.0,
            };
            let [w, h] = cell_area(&metrics, surface);
            Self {
                sheet: SyntheticSheet::new(1_000_000, 20),
                layout: ColumnLayout::uniform(20, 100.0),
                metrics,
                viewport: Viewport {
                    width: w,
                    height: h,
                    ..Viewport::default()
                },
                glyphs: GlyphTable::monospace(8.0, 10.0, 4.0),
            }
        }

        fn build(&self, cursor: Cursor, surface: [f32; 2]) -> Scene {
            let mut scene = Scene::default();
            scene.build(&FrameInput {
                sheet: &self.sheet,
                layout: &self.layout,
                metrics: &self.metrics,
                viewport: &self.viewport,
                cursor,
                glyphs: &self.glyphs,
                theme: &Theme::DARK,
                surface,
                status_left: "A1",
                status_right: "ok",
                selection: None,
                editor: None,
            });
            scene
        }
    }

    /// A 4x6 sheet whose non-empty cells are listed explicitly.
    struct Cells(Vec<(u32, u32, &'static str, Align)>);

    impl CellSource for Cells {
        fn size(&self) -> GridSize {
            GridSize { rows: 4, cols: 6 }
        }
        fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
            match self.0.iter().find(|(r, c, ..)| (*r, *c) == (row.0, col.0)) {
                Some(&(.., text, align)) => {
                    out.push_str(text);
                    align
                }
                None => Align::Left,
            }
        }
        fn is_empty(&self, row: Row, col: Col) -> bool {
            !self.0.iter().any(|(r, c, ..)| (*r, *c) == (row.0, col.0))
        }
    }

    /// Builds a frame of `cells` with 100px columns starting at x=40,
    /// 8px glyphs, 4px padding, and the view scrolled right by `scroll_x`.
    fn build_cells(cells: &Cells, scroll_x: f64) -> Scene {
        build_with(cells, scroll_x, None, None)
    }

    fn build_with(
        cells: &Cells,
        scroll_x: f64,
        selection: Option<Selection>,
        editor: Option<EditorView<'_>>,
    ) -> Scene {
        let fx = Fixture::new([640.0, 200.0]);
        let layout = ColumnLayout::uniform(6, 100.0);
        let viewport = Viewport {
            scroll_x,
            ..fx.viewport
        };
        let mut scene = Scene::default();
        scene.build(&FrameInput {
            sheet: cells,
            layout: &layout,
            metrics: &fx.metrics,
            viewport: &viewport,
            cursor: Cursor::new(3, 5),
            glyphs: &fx.glyphs,
            theme: &Theme::DARK,
            surface: [640.0, 200.0],
            status_left: "",
            status_right: "",
            selection,
            editor,
        });
        scene
    }

    #[test]
    fn selection_is_one_rectangle_over_its_cells() {
        let selection = Selection {
            rows: 0..2,
            cols: 1..3,
        };
        let scene = build_with(&Cells(vec![]), 0.0, Some(selection), None);
        let fills: Vec<_> = scene
            .quads
            .iter()
            .filter(|q| q.color == Theme::DARK.selection_fill)
            .map(|q| q.rect)
            .collect();
        assert_eq!(fills, vec![[140.0, 20.0, 200.0, 40.0]]);
    }

    #[test]
    fn the_editor_covers_its_neighbours_and_shows_a_caret() {
        let cells = Cells(vec![
            (0, 0, "old", Align::Left),
            (0, 1, "neighbour", Align::Left),
        ]);
        let text: Vec<char> = LONG.chars().collect();
        let editor = EditorView {
            at: Cursor::new(0, 0),
            text: &text,
            caret: 2,
            insert: true,
        };
        let scene = build_with(&cells, 0.0, None, Some(editor));
        let row0 = scene
            .glyphs
            .iter()
            .filter(|g| g.color == Theme::DARK.text && g.rect[1] < 40.0)
            .count();
        assert_eq!(
            row0,
            LONG.len(),
            "only the editor's text, not old or neighbour"
        );
        let edit_bg: Vec<_> = scene
            .quads
            .iter()
            .filter(|q| q.color == Theme::DARK.edit_bg)
            .map(|q| q.rect)
            .collect();
        assert_eq!(
            edit_bg,
            vec![[40.0, 20.0, 192.0 + 12.0, 20.0]],
            "widened to fit"
        );
        let caret = scene
            .quads
            .iter()
            .find(|q| q.color == Theme::DARK.caret)
            .expect("a caret");
        assert_eq!(caret.rect[0], 44.0 + 2.0 * 8.0);
    }

    /// The x extent `[min, max)` of the cell-text glyphs in row 0 (y in 20..40).
    fn row0_text_extent(scene: &Scene) -> (f32, f32) {
        scene
            .glyphs
            .iter()
            .filter(|g| g.color == Theme::DARK.text && g.rect[1] < 40.0)
            .fold((f32::MAX, f32::MIN), |(lo, hi), g| {
                (lo.min(g.rect[0]), hi.max(g.rect[0] + g.rect[2]))
            })
    }

    // 24 chars x 8px = 192px: needs column A (40..140) plus most of B (140..240).
    const LONG: &str = "abcdefghijklmnopqrstuvwx";

    #[test]
    fn long_text_spills_into_empty_neighbours() {
        let scene = build_cells(&Cells(vec![(0, 0, LONG, Align::Left)]), 0.0);
        assert_eq!(row0_text_extent(&scene), (44.0, 44.0 + 192.0));
    }

    #[test]
    fn spill_hides_the_grid_lines_it_crosses() {
        let scene = build_cells(&Cells(vec![(0, 0, LONG, Align::Left)]), 0.0);
        let masks: Vec<_> = scene
            .quads
            .iter()
            .filter(|q| q.color == Theme::DARK.background)
            .map(|q| q.rect)
            .collect();
        // One mask over A|B's line in row 0 only; B|C's line is not crossed.
        assert_eq!(masks, vec![[139.0, 20.0, 1.0, 19.0]]);
    }

    #[test]
    fn spill_stops_at_a_non_empty_cell() {
        let cells = Cells(vec![(0, 0, LONG, Align::Left), (0, 1, "z", Align::Left)]);
        let scene = build_cells(&cells, 0.0);
        let in_b = scene
            .glyphs
            .iter()
            .filter(|g| g.color == Theme::DARK.text && g.rect[1] < 40.0)
            .filter(|g| g.rect[0] >= 140.0)
            .count();
        assert_eq!(in_b, 1, "only B's own 'z' is drawn in column B");
    }

    #[test]
    fn numbers_never_spill() {
        let cells = Cells(vec![(0, 0, "123456789012345678901234", Align::Right)]);
        let (lo, hi) = row0_text_extent(&build_cells(&cells, 0.0));
        assert!(lo >= 42.0 && hi <= 138.0, "{lo}..{hi}");
    }

    #[test]
    fn text_from_an_off_screen_column_spills_into_view() {
        // Scrolled so column A is entirely off screen and B starts at x=40.
        let scene = build_cells(&Cells(vec![(0, 0, LONG, Align::Left)]), 100.0);
        let (lo, hi) = row0_text_extent(&scene);
        assert_eq!((lo, hi), (40.0, 44.0 + 192.0 - 100.0));
    }

    #[test]
    fn pinned_header_row_stays_on_top_while_rows_scroll() {
        let mut fx = Fixture::new([840.0, 440.0]);
        fx.viewport.frozen_rows = 1;
        fx.viewport.scroll_y = 2000.0; // 100 rows down
        let scene = fx.build(Cursor::new(0, 0), [840.0, 440.0]);
        let text = Theme::DARK.text;
        // Row 0's id "1" is right-aligned in A1 at the top of the cell area...
        let pinned: Vec<_> = scene
            .glyphs
            .iter()
            .filter(|g| g.color == text && g.rect[1] < 40.0)
            .collect();
        assert!(!pinned.is_empty(), "pinned row is drawn");
        assert!(
            pinned.iter().all(|g| g.rect[1] >= 20.0),
            "below the column header"
        );
        // ...and no scrolling row draws over it.
        let overlapping = scene
            .glyphs
            .iter()
            .filter(|g| g.color == text && g.rect[1] < 40.0 && g.rect[1] + g.rect[3] > 40.0)
            .count();
        assert_eq!(overlapping, 0);
        assert!(
            scene
                .quads
                .iter()
                .any(|q| q.color == Theme::DARK.pinned_rule)
        );
    }

    #[test]
    fn missing_glyphs_are_reported_once_and_drawn_as_question_marks() {
        let cells = Cells(vec![(0, 0, "é é", Align::Left), (1, 0, "日", Align::Left)]);
        let scene = build_cells(&cells, 0.0);
        assert_eq!(scene.missing, vec!['é', '日']);
        assert_eq!(
            scene
                .glyphs
                .iter()
                .filter(|g| g.color == Theme::DARK.text)
                .count(),
            4,
            "each is still drawn, as '?' (the test font draws spaces too)"
        );
    }

    #[test]
    fn clip_rect_intersects_and_rejects() {
        let clip = Clip([0.0, 0.0, 10.0, 10.0]);
        assert_eq!(
            clip_rect([5.0, 5.0, 10.0, 10.0], clip),
            Some([5.0, 5.0, 5.0, 5.0])
        );
        assert_eq!(clip_rect([10.0, 0.0, 5.0, 5.0], clip), None);
        assert_eq!(
            clip_rect([-5.0, 2.0, 7.0, 1.0], clip),
            Some([0.0, 2.0, 2.0, 1.0])
        );
    }

    #[test]
    fn clipped_glyph_crops_its_atlas_region_too() {
        let mut scene = Scene::default();
        scene.push_glyph(
            [8.0, 0.0, 8.0, 10.0],
            [100.0, 50.0, 8.0, 10.0],
            [1.0; 4],
            Clip([10.0, 0.0, 14.0, 5.0]),
        );
        assert_eq!(scene.glyphs[0].rect, [10.0, 0.0, 4.0, 5.0]);
        assert_eq!(scene.glyphs[0].uv, [102.0, 50.0, 4.0, 5.0]);
    }

    #[test]
    fn every_instance_stays_inside_the_surface() {
        let fx = Fixture::new([840.0, 440.0]);
        let scene = fx.build(Cursor::new(3, 2), [840.0, 440.0]);
        assert!(!scene.glyphs.is_empty());
        for q in &scene.quads {
            let [x, y, w, h] = q.rect;
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= 840.0 && y + h <= 440.0,
                "{q:?}"
            );
        }
        for g in &scene.glyphs {
            let [x, y, w, h] = g.rect;
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= 840.0 && y + h <= 440.0,
                "{g:?}"
            );
        }
    }

    #[test]
    fn cell_text_never_draws_over_headers_or_status_line() {
        let mut fx = Fixture::new([840.0, 440.0]);
        // Scroll by half a row and half a column so cells are cut by the headers.
        fx.viewport.scroll_x = 50.0;
        fx.viewport.scroll_y = 10.0;
        let scene = fx.build(Cursor::new(0, 0), [840.0, 440.0]);
        let text = Theme::DARK.text;
        for g in scene.glyphs.iter().filter(|g| g.color == text) {
            let [x, y, w, h] = g.rect;
            assert!(
                x >= 40.0 && y >= 20.0 && y + h <= 420.0 && x + w <= 840.0,
                "{g:?}"
            );
        }
    }

    #[test]
    fn right_aligned_numbers_end_at_cell_padding() {
        let fx = Fixture::new([840.0, 440.0]);
        let scene = fx.build(Cursor::new(0, 0), [840.0, 440.0]);
        // Row 1, column A holds "1": one glyph, right-aligned in [40, 140).
        let text = Theme::DARK.text;
        let first = scene
            .glyphs
            .iter()
            .find(|g| g.color == text)
            .expect("cell text");
        assert_eq!(first.rect[0], 140.0 - 4.0 - 8.0);
    }

    #[test]
    fn scene_reuses_its_buffers() {
        let fx = Fixture::new([840.0, 440.0]);
        let mut scene = fx.build(Cursor::new(0, 0), [840.0, 440.0]);
        let (qcap, gcap) = (scene.quads.capacity(), scene.glyphs.capacity());
        let input = FrameInput {
            sheet: &fx.sheet,
            layout: &fx.layout,
            metrics: &fx.metrics,
            viewport: &fx.viewport,
            cursor: Cursor::new(1, 1),
            glyphs: &fx.glyphs,
            theme: &Theme::DARK,
            surface: [840.0, 440.0],
            status_left: "A1",
            status_right: "ok",
            selection: None,
            editor: None,
        };
        scene.build(&input);
        assert_eq!(
            (scene.quads.capacity(), scene.glyphs.capacity()),
            (qcap, gcap)
        );
    }

    #[test]
    fn tiny_surface_produces_no_out_of_bounds_instances() {
        let fx = Fixture::new([10.0, 10.0]);
        let scene = fx.build(Cursor::new(0, 0), [10.0, 10.0]);
        for q in &scene.quads {
            assert!(q.rect[2] > 0.0 && q.rect[3] > 0.0);
        }
        let _ = GridSize::default();
    }
}
