//! Rasterises glyphs with Core Text into one 8-bit coverage bitmap, on
//! demand: printable ASCII up front, any other character the first time a
//! frame needs it. Characters the font lacks come from Core Text's fallback
//! fonts (CJK, symbols, emoji).

use std::ffi::c_void;
use std::ops::Range;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2_app_kit::{NSFont, NSFontWeightRegular};
use objc2_core_foundation::{CFRange, CFRetained, CFString, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGGlyph, CGImageAlphaInfo,
};
use objc2_core_text::{CTFont, CTFontOrientation};

use crate::glyphs::{GlyphInfo, GlyphTable};

const ATLAS_WIDTH: usize = 1024;
/// The atlas never grows past this many rows (16 MB); glyphs that don't fit
/// are drawn as `?`.
const MAX_HEIGHT: usize = 16384;

/// An 8-bit coverage bitmap (one byte per pixel, row-major, top row first)
/// plus the metrics to place each glyph.
pub(crate) struct Atlas {
    pub(crate) pixels: Vec<u8>,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) table: GlyphTable,
    font: Retained<NSFont>,
    shelf: Shelf,
}

/// What changed in the bitmap, so the GPU copy can be updated to match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AtlasChange {
    /// Nothing.
    None,
    /// These rows have new glyphs.
    Rows(Range<usize>),
    /// The bitmap grew; it must be uploaded whole.
    Resized,
}

/// The shelf packer's cursor: glyphs go left to right along a shelf, and a
/// new shelf starts below the tallest glyph when a row is full.
#[derive(Clone, Copy, Debug)]
struct Shelf {
    x: usize,
    y: usize,
    height: usize,
}

/// A glyph to draw: which font, which glyph, where.
struct Placed {
    font: CFRetained<CTFont>,
    glyph: CGGlyph,
    x: usize,
    y: usize,
    h: usize,
    left: CGFloat,
    top: CGFloat,
}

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

impl Atlas {
    /// The system monospaced font (SF Mono) at `size_px` device pixels, with
    /// printable ASCII rasterised. SF Mono isn't installed under a public
    /// name, so it is reached through `NSFont`, which is toll-free bridged to
    /// `CTFont`.
    pub(crate) fn system_mono(size_px: f64) -> Self {
        // SAFETY: reading an immutable AppKit constant.
        let weight = unsafe { NSFontWeightRegular };
        let font = NSFont::monospacedSystemFontOfSize_weight(size_px, weight);
        let ct: &CTFont = AsRef::<CTFont>::as_ref(&*font);
        // SAFETY: plain getter on a valid font.
        let ascent = unsafe { ct.ascent() };
        // SAFETY: plain getter on a valid font.
        let descent = unsafe { ct.descent() };
        let mut atlas = Self {
            pixels: vec![0; ATLAS_WIDTH * 64],
            width: ATLAS_WIDTH,
            height: 64,
            table: GlyphTable::new(f(ascent.ceil()), f(descent.ceil())),
            font,
            shelf: Shelf {
                x: 1,
                y: 1,
                height: 0,
            },
        };
        let ascii: Vec<char> = (' '..='~').collect();
        atlas.add(&ascii);
        atlas
    }

    /// Rasterises `chars` (those not already present) and records them in the
    /// table. A character no font can draw, or that doesn't fit, is recorded
    /// as `?` so it is never requested again.
    pub(crate) fn add(&mut self, chars: &[char]) -> AtlasChange {
        let old_height = self.height;
        let mut placed = Vec::with_capacity(chars.len());
        let (mut top, mut bottom) = (usize::MAX, 0);
        for &ch in chars {
            if !self.table.is_missing(ch) && !(' '..='~').contains(&ch) {
                continue;
            }
            let info = if let Some((info, p)) = self.place(ch) {
                if let Some(p) = p {
                    top = top.min(p.y);
                    bottom = bottom.max(p.y + p.h);
                    placed.push(p);
                }
                info
            } else {
                *self.table.get_or_fallback('?')
            };
            self.table.insert(ch, info);
        }
        if placed.is_empty() {
            return AtlasChange::None;
        }
        self.draw(&placed);
        if self.height == old_height {
            AtlasChange::Rows(top..bottom)
        } else {
            AtlasChange::Resized
        }
    }

    /// Measures `ch` and reserves a slot for it. Returns its glyph info and,
    /// if it has ink, what to draw; `None` if it can't be drawn or placed.
    fn place(&mut self, ch: char) -> Option<(GlyphInfo, Option<Placed>)> {
        let (font, glyph) = self.glyph_for(ch)?;
        let mut bounds = CGRect::default();
        let mut advance = CGSize::default();
        // SAFETY: one glyph in, one rectangle out.
        unsafe {
            font.bounding_rects_for_glyphs(
                CTFontOrientation::Default,
                NonNull::from(&glyph),
                &raw mut bounds,
                1,
            );
        }
        // SAFETY: one glyph in, one advance out.
        unsafe {
            font.advances_for_glyphs(
                CTFontOrientation::Default,
                NonNull::from(&glyph),
                &raw mut advance,
                1,
            );
        }
        let mut info = GlyphInfo {
            advance: f(advance.width),
            ..GlyphInfo::default()
        };
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return Some((info, None)); // a space: advance only
        }
        // The box, rounded out by 1px so antialiasing isn't clipped.
        let left = bounds.origin.x.floor() - 1.0;
        let bottom = bounds.origin.y.floor() - 1.0;
        let right = (bounds.origin.x + bounds.size.width).ceil() + 1.0;
        let top = (bounds.origin.y + bounds.size.height).ceil() + 1.0;
        let (w, h) = (px(right - left), px(top - bottom));
        let (x, y) = self.reserve(w, h)?;
        info.left = f(left);
        info.top = f(top);
        info.size = [f(cg(w)), f(cg(h))];
        info.atlas = [f(cg(x)), f(cg(y))];
        let placed = Placed {
            font,
            glyph,
            x,
            y,
            h,
            left,
            top,
        };
        Some((info, Some(placed)))
    }

    /// The font and glyph that draw `ch`: the base font if it has one,
    /// otherwise Core Text's fallback for it.
    fn glyph_for(&self, ch: char) -> Option<(CFRetained<CTFont>, CGGlyph)> {
        let mut units = [0_u16; 2];
        let units = ch.encode_utf16(&mut units);
        let len = isize::try_from(units.len()).expect("1 or 2 UTF-16 units");
        let base: &CTFont = AsRef::<CTFont>::as_ref(&*self.font);
        let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
        // SAFETY: the range covers exactly the string's UTF-16 units.
        let font = unsafe { base.for_string(&text, CFRange::new(0, len)) };
        let mut glyphs = [0 as CGGlyph; 2];
        // SAFETY: `units` and `glyphs` both hold `len` (at most 2) elements.
        let found = unsafe {
            font.glyphs_for_characters(
                NonNull::from(&*units).cast(),
                NonNull::from(&mut glyphs).cast(),
                len,
            )
        };
        (found && glyphs[0] != 0).then_some((font, glyphs[0]))
    }

    /// Reserves a `w` x `h` slot, growing the bitmap if needed.
    fn reserve(&mut self, w: usize, h: usize) -> Option<(usize, usize)> {
        if w + 2 > self.width {
            return None;
        }
        if self.shelf.x + w + 1 > self.width {
            self.shelf = Shelf {
                x: 1,
                y: self.shelf.y + self.shelf.height + 1,
                height: 0,
            };
        }
        let needed = self.shelf.y + h + 1;
        if needed > self.height {
            let grown = needed.next_power_of_two();
            if grown > MAX_HEIGHT {
                return None;
            }
            self.pixels.resize(self.width * grown, 0);
            self.height = grown;
        }
        let slot = (self.shelf.x, self.shelf.y);
        self.shelf.x += w + 1;
        self.shelf.height = self.shelf.height.max(h);
        Some(slot)
    }

    /// Draws placed glyphs white-on-black into their slots.
    fn draw(&mut self, placed: &[Placed]) {
        let (width, height) = (self.width, self.height);
        let space = CGColorSpace::new_device_gray();
        // SAFETY: `pixels` is width*height bytes, 1 byte per pixel, rows of
        // `width` bytes, and outlives `ctx` (dropped before returning).
        let ctx = unsafe {
            CGBitmapContextCreate(
                self.pixels.as_mut_ptr().cast::<c_void>(),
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
        for p in placed {
            // CG's origin is bottom-left; the slot's top row is `p.y` from the top.
            let slot_bottom = cg(height) - cg(p.y) - cg(p.h);
            let box_bottom = p.top - cg(p.h);
            let position = CGPoint {
                x: cg(p.x) - p.left,
                y: slot_bottom - box_bottom,
            };
            // SAFETY: one glyph and one position.
            unsafe {
                p.font
                    .draw_glyphs(NonNull::from(&p.glyph), NonNull::from(&position), 1, &ctx);
            }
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

    /// Number of bright pixels in `ch`'s slot.
    fn ink(atlas: &Atlas, ch: char) -> usize {
        let g = atlas.table.get(ch).expect("rasterised");
        let (x, y) = (idx(g.atlas[0]), idx(g.atlas[1]));
        let (w, h) = (idx(g.size[0]), idx(g.size[1]));
        (y..y + h)
            .flat_map(|r| atlas.pixels[r * atlas.width + x..r * atlas.width + x + w].iter())
            .filter(|&&p| p > 200)
            .count()
    }

    #[test]
    fn rasterises_printable_ascii_with_ink() {
        let atlas = Atlas::system_mono(26.0);
        assert!(atlas.height.is_power_of_two());
        assert_eq!(atlas.pixels.len(), atlas.width * atlas.height);
        let a = atlas.table.get('A').expect("ASCII is rasterised up front");
        assert!(a.advance > 10.0 && a.size[0] > 0.0, "{a:?}");
        assert_eq!(atlas.table.get(' ').map(|g| g.size), Some([0.0, 0.0]));
        assert!(ink(&atlas, 'A') > 20, "expected solid ink in the 'A' slot");
    }

    #[test]
    fn monospace_font_has_equal_advances() {
        let atlas = Atlas::system_mono(26.0);
        let t = &atlas.table;
        assert_eq!(
            t.get_or_fallback('i').advance,
            t.get_or_fallback('W').advance
        );
    }

    #[test]
    fn non_ascii_characters_are_added_on_demand_with_fallback_fonts() {
        let mut atlas = Atlas::system_mono(26.0);
        assert!(atlas.table.is_missing('é'));
        let change = atlas.add(&['é', '日', '→']);
        assert!(matches!(
            change,
            AtlasChange::Rows(_) | AtlasChange::Resized
        ));
        for ch in ['é', '日', '→'] {
            assert!(ink(&atlas, ch) > 10, "{ch} has ink");
        }
        // CJK comes from a fallback font and is wider than SF Mono's cells.
        assert!(
            atlas.table.get_or_fallback('日').advance > atlas.table.get_or_fallback('a').advance
        );
        assert_eq!(atlas.add(&['é']), AtlasChange::None, "already present");
    }

    #[test]
    fn grows_when_full_and_reports_a_resize() {
        let mut atlas = Atlas::system_mono(26.0);
        let before = atlas.height;
        let many: Vec<char> = ('\u{4E00}'..'\u{4F00}').collect();
        assert_eq!(atlas.add(&many), AtlasChange::Resized);
        assert!(atlas.height > before);
        assert!(ink(&atlas, '\u{4E2D}') > 10, "glyphs drawn after growing");
    }

    #[test]
    fn unrenderable_characters_become_question_marks() {
        let mut atlas = Atlas::system_mono(26.0);
        // A private-use code point no system font covers.
        atlas.add(&['\u{F8FF}', '\u{10FFFD}']);
        assert!(!atlas.table.is_missing('\u{10FFFD}'));
    }
}
