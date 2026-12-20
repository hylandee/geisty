//! Budget: building a full 4K frame's instance lists must take well under a
//! millisecond, so the scene is never what makes keystroke-to-frame miss 8 ms.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use geisty_core::{ColumnLayout, Cursor, GridMetrics, SyntheticSheet, Viewport};
use geisty_gui::glyphs::GlyphTable;
use geisty_gui::scene::{FrameInput, Scene, cell_area};
use geisty_gui::theme::Theme;

fn scene_4k(c: &mut Criterion) {
    let scale = 2.0;
    let surface = [3840.0, 2160.0];
    let metrics = GridMetrics::scaled(scale);
    let sheet = SyntheticSheet::new(10_000_000, 50);
    // Narrow columns = more visible cells = worst case.
    let layout = ColumnLayout::uniform(50, 80.0 * scale);
    let [w, h] = cell_area(&metrics, surface);
    let viewport = Viewport {
        scroll_x: 0.0,
        scroll_y: 5_000_000.0 * metrics.row_height,
        width: w,
        height: h,
        frozen_rows: 1,
    };
    let glyphs = GlyphTable::monospace(16.0, 20.0, 6.0);
    let mut scene = Scene::default();

    c.bench_function("scene_build_4k_10m_rows", |b| {
        b.iter(|| {
            scene.build(&FrameInput {
                sheet: &sheet,
                layout: &layout,
                metrics: &metrics,
                viewport: &viewport,
                cursor: Cursor::new(5_000_010, 3),
                glyphs: &glyphs,
                theme: &Theme::DARK,
                surface: [3840.0, 2160.0],
                status_left: "A1",
                status_right: "build 0.00 ms  encode 0.00 ms",
                selection: None,
                editor: None,
            });
            black_box(scene.glyphs.len())
        });
    });
}

criterion_group!(benches, scene_4k);
criterion_main!(benches);
