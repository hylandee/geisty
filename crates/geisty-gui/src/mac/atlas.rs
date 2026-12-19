//! Rasterises printable ASCII with Core Text into one 8-bit coverage bitmap.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_app_kit::{NSFont, NSFontWeightRegular};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGGlyph, CGImageAlphaInfo,
};
use objc2_core_text::{CTFont, CTFontOrientation};

use crate::glyphs::{GlyphInfo, GlyphTable};

/// An 8-bit coverage bitmap (one byte per pixel, row-major, top row first)
/// plus the metrics to place each glyph.
pub(crate) struct Atlas {
    pub(crate) pixels: Vec<u8>,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) table: GlyphTable,
}

const FIRST: u16 = 32;
const LAST: u16 = 126;
const COUNT: usize = (LAST - FIRST + 1) as usize;
const ATLAS_WIDTH: usize = 1024;

#[expect(
    clippy::cast_possible_truncation,
    reason = "glyph metrics are small pixel values"
)]
fn f(v: CGFloat) -> f32 {
    v as f32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "glyph bitmap sizes are small, non-negative pixel counts"
)]
fn px(v: CGFloat) -> usize {
    v.max(0.0) as usize
}

#[expect(clippy::cast_precision_loss, reason = "atlas coordinates are small")]
fn cg(v: usize) -> CGFloat {
    v as CGFloat
}

/// Per-glyph measurements from Core Text, for the printable ASCII range.
struct Metrics {
    glyphs: [CGGlyph; COUNT],
    bounds: [CGRect; COUNT],
    advances: [CGSize; COUNT],
    ascent: CGFloat,
    descent: CGFloat,
}

/// Where a glyph's bitmap goes in the atlas, and its box in glyph space.
#[derive(Clone, Copy, Default)]
struct Slot {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// Left edge of the box relative to the pen.
    left: CGFloat,
    /// Top edge of the box above the baseline.
    top: CGFloat,
}

fn measure(font: &CTFont) -> Metrics {
    let chars: [u16; COUNT] =
        std::array::from_fn(|i| FIRST + u16::try_from(i).expect("COUNT < u16::MAX"));
    let mut m = Metrics {
        glyphs: [CGGlyph::default(); COUNT],
        bounds: [CGRect::default(); COUNT],
        advances: [CGSize::default(); COUNT],
        ascent: 0.0,
        descent: 0.0,
    };
    let count = isize::try_from(COUNT).expect("COUNT fits isize");
    // SAFETY: `chars` and `glyphs` both hold exactly `count` elements.
    unsafe {
        font.glyphs_for_characters(
            NonNull::from(&chars).cast(),
            NonNull::from(&mut m.glyphs).cast(),
            count,
        );
    }
    // SAFETY: `glyphs` and `bounds` both hold exactly `count` elements.
    unsafe {
        font.bounding_rects_for_glyphs(
            CTFontOrientation::Default,
            NonNull::from(&m.glyphs).cast(),
            m.bounds.as_mut_ptr(),
            count,
        );
    }
    // SAFETY: `glyphs` and `advances` both hold exactly `count` elements.
    unsafe {
        font.advances_for_glyphs(
            CTFontOrientation::Default,
            NonNull::from(&m.glyphs).cast(),
            m.advances.as_mut_ptr(),
            count,
        );
    }
    // SAFETY: plain getters on a valid font.
    m.ascent = unsafe { font.ascent() };
    // SAFETY: plain getter on a valid font.
    m.descent = unsafe { font.descent() };
    m
}

/// Shelf-packs glyph boxes (rounded out by 1px) left to right, top to bottom.
/// Returns the slots and the atlas height (a power of two).
fn pack(bounds: &[CGRect; COUNT]) -> ([Slot; COUNT], usize) {
    let mut slots = [Slot::default(); COUNT];
    let (mut x, mut y, mut shelf_h) = (1usize, 1usize, 0usize);
    for (slot, b) in slots.iter_mut().zip(bounds) {
        let left = b.origin.x.floor() - 1.0;
        let bottom = b.origin.y.floor() - 1.0;
        let right = (b.origin.x + b.size.width).ceil() + 1.0;
        let top = (b.origin.y + b.size.height).ceil() + 1.0;
        let (w, h) = (px(right - left), px(top - bottom));
        if x + w + 1 > ATLAS_WIDTH {
            x = 1;
            y += shelf_h + 1;
            shelf_h = 0;
        }
        *slot = Slot {
            x,
            y,
            w,
            h,
            left,
            top,
        };
        x += w + 1;
        shelf_h = shelf_h.max(h);
    }
    (slots, (y + shelf_h + 1).next_power_of_two())
}

/// Draws every glyph white-on-black into its slot of a `width` x `height`
/// 8-bit buffer.
fn rasterize(
    font: &CTFont,
    glyphs: &[CGGlyph; COUNT],
    slots: &[Slot; COUNT],
    height: usize,
) -> Vec<u8> {
    let width = ATLAS_WIDTH;
    let mut pixels = vec![0u8; width * height];
    let space = CGColorSpace::new_device_gray();
    // SAFETY: `pixels` is width*height bytes, 1 byte per pixel, rows of
    // `width` bytes, and outlives `ctx` (dropped before returning).
    let ctx = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast::<c_void>(),
            width,
            height,
            8,
            width,
            space.as_deref(),
            CGImageAlphaInfo::None.0,
        )
    }
    .expect("creating a gray bitmap context cannot fail for valid sizes");
    CGContext::set_gray_fill_color(Some(&ctx), 1.0, 1.0);
    CGContext::set_should_antialias(Some(&ctx), true);
    CGContext::set_should_subpixel_position_fonts(Some(&ctx), false);

    let mut positions = [CGPoint::default(); COUNT];
    for (pos, s) in positions.iter_mut().zip(slots) {
        // CG's origin is bottom-left; the slot's top row is `s.y` from the top.
        let slot_bottom = cg(height) - cg(s.y) - cg(s.h);
        let box_bottom = s.top - cg(s.h);
        *pos = CGPoint {
            x: cg(s.x) - s.left,
            y: slot_bottom - box_bottom,
        };
    }
    // SAFETY: `glyphs` and `positions` both hold COUNT elements.
    unsafe {
        font.draw_glyphs(
            NonNull::from(glyphs).cast(),
            NonNull::from(&positions).cast(),
            COUNT,
            &ctx,
        );
    }
    drop(ctx);
    pixels
}

impl Atlas {
    /// Rasterises the system monospaced font (SF Mono) at `size_px` device
    /// pixels. SF Mono isn't installed under a public name, so it is reached
    /// through `NSFont`, which is toll-free bridged to `CTFont`.
    pub(crate) fn system_mono(size_px: f64) -> Self {
        // SAFETY: reading an immutable AppKit constant.
        let weight = unsafe { NSFontWeightRegular };
        let font = NSFont::monospacedSystemFontOfSize_weight(size_px, weight);
        Self::from_font(AsRef::<CTFont>::as_ref(&*font))
    }

    fn from_font(font: &CTFont) -> Self {
        let m = measure(font);
        let (slots, height) = pack(&m.bounds);
        let pixels = rasterize(font, &m.glyphs, &slots, height);

        let mut ascii = [GlyphInfo::default(); 128];
        for (i, s) in slots.iter().enumerate() {
            let has_ink = m.bounds[i].size.width > 0.0 && m.bounds[i].size.height > 0.0;
            ascii[usize::from(FIRST) + i] = GlyphInfo {
                advance: f(m.advances[i].width),
                left: f(s.left),
                top: f(s.top),
                size: if has_ink {
                    [f(cg(s.w)), f(cg(s.h))]
                } else {
                    [0.0, 0.0]
                },
                atlas: [f(cg(s.x)), f(cg(s.y))],
            };
        }
        let table = GlyphTable::new(ascii, f(m.ascent.ceil()), f(m.descent.ceil()));
        Self {
            pixels,
            width: ATLAS_WIDTH,
            height,
            table,
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "a glyph with no ink has an exact zero size"
)]
mod tests {
    use super::*;

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "atlas coordinates are small non-negative integers stored as f32"
    )]
    fn idx(v: f32) -> usize {
        v as usize
    }

    #[test]
    fn rasterises_printable_ascii_with_ink() {
        let atlas = Atlas::system_mono(26.0);
        assert!(atlas.height.is_power_of_two());
        assert_eq!(atlas.pixels.len(), atlas.width * atlas.height);
        let a = atlas.table.get('A');
        assert!(
            a.advance > 10.0 && a.size[0] > 0.0 && a.size[1] > 0.0,
            "{a:?}"
        );
        assert_eq!(atlas.table.get(' ').size, [0.0, 0.0], "space has no bitmap");

        // The 'A' slot contains bright pixels (white glyph on black).
        let (x, y) = (idx(a.atlas[0]), idx(a.atlas[1]));
        let (w, h) = (idx(a.size[0]), idx(a.size[1]));
        let ink = (y..y + h)
            .flat_map(|r| atlas.pixels[r * atlas.width + x..r * atlas.width + x + w].iter())
            .filter(|&&p| p > 200)
            .count();
        assert!(
            ink > 20,
            "expected solid ink in the 'A' slot, got {ink} pixels"
        );
    }

    #[test]
    fn monospace_font_has_equal_advances() {
        let atlas = Atlas::system_mono(26.0);
        let t = &atlas.table;
        assert!((t.get('i').advance - t.get('W').advance).abs() < 0.01);
    }
}
