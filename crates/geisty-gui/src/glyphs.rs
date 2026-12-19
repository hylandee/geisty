//! Glyph metrics and atlas locations, independent of how glyphs were
//! rasterised (Core Text in the app, synthetic metrics in tests/benches).

/// Where one glyph's bitmap is and how to place it relative to the pen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphInfo {
    /// Horizontal pen advance in device pixels.
    pub advance: f32,
    /// Bitmap left edge relative to the pen x.
    pub left: f32,
    /// Bitmap top edge above the baseline (positive = up).
    pub top: f32,
    /// Bitmap size in pixels.
    pub size: [f32; 2],
    /// Bitmap top-left in the atlas, in pixels.
    pub atlas: [f32; 2],
}

/// Metrics for printable ASCII; other characters render as `?` until the
/// atlas learns to rasterise glyphs on demand (see REVIEW.md).
#[derive(Clone, Debug)]
pub struct GlyphTable {
    ascii: [GlyphInfo; 128],
    /// Distance from baseline to the top of the tallest glyphs, in pixels.
    pub ascent: f32,
    /// Distance from baseline to the bottom of descenders, in pixels.
    pub descent: f32,
}

impl GlyphTable {
    /// Creates a table from per-ASCII-code glyph info.
    pub fn new(ascii: [GlyphInfo; 128], ascent: f32, descent: f32) -> Self {
        Self {
            ascii,
            ascent,
            descent,
        }
    }

    /// A fake monospace table for tests and benchmarks: every printable
    /// glyph is an `advance`-wide box.
    pub fn monospace(advance: f32, ascent: f32, descent: f32) -> Self {
        let mut ascii = [GlyphInfo::default(); 128];
        for (i, g) in ascii.iter_mut().enumerate().skip(32) {
            let i = f32::from(u8::try_from(i).expect("index < 128"));
            *g = GlyphInfo {
                advance,
                left: 0.0,
                top: ascent,
                size: [advance, ascent + descent],
                atlas: [i * advance, 0.0],
            };
        }
        Self {
            ascii,
            ascent,
            descent,
        }
    }

    /// The glyph for `ch`. Characters outside printable ASCII map to `?`.
    #[inline]
    pub fn get(&self, ch: char) -> &GlyphInfo {
        let code = u32::from(ch);
        let idx = if (32..127).contains(&code) {
            code
        } else {
            u32::from(b'?')
        };
        &self.ascii[usize::try_from(idx).expect("idx < 128")]
    }

    /// Width of `text` when laid out on one line.
    pub fn measure(&self, text: &str) -> f32 {
        text.chars().map(|c| self.get(c).advance).sum()
    }
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "test values are small integers, exactly representable"
)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_falls_back_to_question_mark() {
        let t = GlyphTable::monospace(8.0, 10.0, 3.0);
        assert_eq!(t.get('é'), t.get('?'));
        assert_eq!(t.get('\t'), t.get('?'));
        assert_ne!(t.get('a'), t.get('?'));
    }

    #[test]
    fn measure_sums_advances() {
        let t = GlyphTable::monospace(8.0, 10.0, 3.0);
        assert_eq!(t.measure("hello"), 40.0);
        assert_eq!(t.measure(""), 0.0);
    }
}
