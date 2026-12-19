//! Builds the GPU instance lists for one frame: everything the renderer
//! draws is either a solid quad or a glyph quad.
//!
//! Pure Rust and platform-independent so it is unit-tested and benchmarked
//! headlessly. Owns its buffers and reuses them: no allocation per frame once
//! warm.

use geisty_core::{Align, CellSource, Col, ColumnLayout, Cursor, GridMetrics, Row, Viewport};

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
#[derive(Clone, Copy, Debug)]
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
    /// Text for the right side of the status line (timings, pending keys).
    pub status_right: &'a str,
}

/// The instance lists for one frame.
#[derive(Debug, Default)]
pub struct Scene {
    /// Solid quads, drawn first, in order.
    pub quads: Vec<QuadInstance>,
    /// Glyphs, drawn after all quads.
    pub glyphs: Vec<GlyphInstance>,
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

impl Scene {
    /// Rebuilds the instance lists for `input`, reusing existing capacity.
    pub fn build<S: CellSource>(&mut self, input: &FrameInput<'_, S>) {
        self.quads.clear();
        self.glyphs.clear();
        let m = input.metrics;
        let [sw, sh] = input.surface;
        let (gx, hy) = (f(m.gutter_width), f(m.header_height));
        let status_h = f(status_height(m));
        let cells_clip = Clip([gx, hy, sw, sh - status_h]);
        let range = input.viewport.visible(m, input.layout, input.sheet.size());

        // Screen position of a cell's top-left corner.
        let cell_x = |c: u32| f(m.gutter_width + input.layout.x(Col(c)) - input.viewport.scroll_x);
        let cell_y =
            |r: u32| f(m.header_height + f64::from(r) * m.row_height - input.viewport.scroll_y);
        let rh = f(m.row_height);

        // Cursor cell fill.
        let (cur_r, cur_c) = (input.cursor.row.0, input.cursor.col.0);
        let cur_w = f(input.layout.width(input.cursor.col));
        let cur_rect = [cell_x(cur_c), cell_y(cur_r), cur_w, rh];
        self.push_quad(cur_rect, input.theme.cursor_fill, cells_clip);

        // Grid lines: one per visible column / row boundary.
        let line = 1.0;
        for c in range.cols.clone() {
            let x = cell_x(c) + f(input.layout.width(Col(c))) - line;
            self.push_quad([x, hy, line, sh], input.theme.grid_line, cells_clip);
        }
        for r in range.rows.clone() {
            let y = cell_y(r) + rh - line;
            self.push_quad([gx, y, sw, line], input.theme.grid_line, cells_clip);
        }

        self.build_cells(input, &range, cells_clip, cell_x, cell_y);

        // Cursor border (2px), drawn over grid lines and spill masks.
        self.push_border(cur_rect, 2.0, input.theme.cursor_border, cells_clip);

        self.build_headers(input, &range, cell_x, cell_y);
        self.build_status(input);
    }

    /// Cell text. Left-aligned text wider than its cell spills right into
    /// empty neighbours, hiding the grid lines it crosses; numbers never spill.
    fn build_cells<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        range: &geisty_core::VisibleRange,
        cells_clip: Clip,
        cell_x: impl Fn(u32) -> f32,
        cell_y: impl Fn(u32) -> f32,
    ) {
        if range.cols.is_empty() {
            return;
        }
        let m = input.metrics;
        let (pad, rh) = (f(m.cell_padding), f(m.row_height));
        let width = |c: u32| f(input.layout.width(Col(c)));
        for r in range.rows.clone() {
            let (row, y) = (Row(r), cell_y(r));
            let mut c = spill_origin(input.sheet, row, range.cols.start);
            while c < range.cols.end {
                let mut text = std::mem::take(&mut self.scratch);
                text.clear();
                let align = input.sheet.write_cell(row, Col(c), &mut text);
                let mut next = c + 1;
                if !text.is_empty() {
                    let (x, w) = (cell_x(c), width(c));
                    let mut right = x + w;
                    if align == Align::Left {
                        let needed = x + pad + input.glyphs.measure(&text) + pad;
                        while right < needed
                            && next < range.cols.end
                            && input.sheet.is_empty(row, Col(next))
                        {
                            let mask = [right - 1.0, y, 1.0, rh - 1.0];
                            self.push_quad(mask, input.theme.background, cells_clip);
                            right += width(next);
                            next += 1;
                        }
                    }
                    let clip =
                        cells_clip.intersect(Clip([x + pad / 2.0, y, right - pad / 2.0, y + rh]));
                    self.push_text(&text, align, [x + pad, y, w - 2.0 * pad, rh], input, clip);
                }
                self.scratch = text;
                c = next;
            }
        }
    }

    fn build_headers<S: CellSource>(
        &mut self,
        input: &FrameInput<'_, S>,
        range: &geisty_core::VisibleRange,
        cell_x: impl Fn(u32) -> f32,
        cell_y: impl Fn(u32) -> f32,
    ) {
        let m = input.metrics;
        let t = input.theme;
        let [sw, sh] = input.surface;
        let (gx, hy, rh) = (f(m.gutter_width), f(m.header_height), f(m.row_height));
        let status_h = f(status_height(m));
        let header_clip = Clip([gx, 0.0, sw, hy]);
        let gutter_clip = Clip([0.0, hy, gx, sh - status_h]);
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
            gutter_clip,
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
        for r in range.rows.clone() {
            text.clear();
            Row(r).write_name(&mut text);
            let tw = input.glyphs.measure(&text);
            self.push_line(
                &text,
                [gx - pad - tw, cell_y(r), rh],
                input,
                t.header_text,
                gutter_clip,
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

        let mut text = std::mem::take(&mut self.scratch);
        text.clear();
        input.cursor.col.write_name(&mut text);
        input.cursor.row.write_name(&mut text);
        self.push_line(&text, [pad, y, h], input, t.status_text, clip);
        let tw = input.glyphs.measure(input.status_right);
        self.push_line(
            input.status_right,
            [sw - pad - tw, y, h],
            input,
            t.status_text,
            clip,
        );
        self.scratch = text;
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
            let info = g.get(ch);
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
                    scroll_x: 0.0,
                    scroll_y: 0.0,
                    width: w,
                    height: h,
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
                status_right: "ok",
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
            status_right: "",
        });
        scene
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
            status_right: "ok",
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
