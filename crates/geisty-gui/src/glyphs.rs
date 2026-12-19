//! Glyph metrics and atlas locations, independent of how glyphs were
//! rasterised (Core Text in the app, synthetic metrics in tests and benches).
//!
//! The table starts with printable ASCII and grows: the scene builder reports
//! characters it has no glyph for, the app rasterises them into the atlas and
//! inserts them here, and the frame is rebuilt.

use rustc_hash::FxHashMap;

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

/// Glyph metrics by character: an array for ASCII, a map for the rest.
#[derive(Clone, Debug)]
pub struct GlyphTable {
    ascii: [GlyphInfo; 128],
    other: FxHashMap<char, GlyphInfo>,
    /// Distance from baseline to the top of the tallest glyphs, in pixels.
    pub ascent: f32,
    /// Distance from baseline to the bottom of descenders, in pixels.
    pub descent: f32,
}

impl GlyphTable {
    /// An empty table for a font with the given vertical metrics.
    pub fn new(ascent: f32, descent: f32) -> Self {
        Self {
            ascii: [GlyphInfo::default(); 128],
            other: FxHashMap::default(),
            ascent,
            descent,
        }
    }

    /// A fake monospace table for tests and benchmarks: every printable
    /// ASCII glyph is an `advance`-wide box. Other characters are missing.
    pub fn monospace(advance: f32, ascent: f32, descent: f32) -> Self {
        let mut table = Self::new(ascent, descent);
        for (i, ch) in (' '..='~').enumerate() {
            let i = f32::from(u8::try_from(i).expect("fewer than 256 ASCII glyphs"));
            table.insert(
                ch,
                GlyphInfo {
                    advance,
                    left: 0.0,
                    top: ascent,
                    size: [advance, ascent + descent],
                    atlas: [i * advance, 0.0],
                },
            );
        }
        table
    }

    /// Records the glyph for `ch`.
    pub fn insert(&mut self, ch: char, info: GlyphInfo) {
        match ascii_index(ch) {
            Some(i) => self.ascii[i] = info,
            None => {
                self.other.insert(ch, info);
            }
        }
    }

    /// The glyph for `ch`, or `None` if it hasn't been rasterised yet.
    /// Control characters have no glyph and are drawn as `?`.
    #[inline]
    pub fn get(&self, ch: char) -> Option<&GlyphInfo> {
        match ascii_index(ch) {
            Some(i) => Some(&self.ascii[i]),
            None if ch.is_control() => Some(self.fallback()),
            None => self.other.get(&ch),
        }
    }

    /// Whether `ch` needs rasterising before it can be drawn.
    pub fn is_missing(&self, ch: char) -> bool {
        self.get(ch).is_none()
    }

    /// The glyph for `ch`, or `?` until it is rasterised.
    #[inline]
    pub fn get_or_fallback(&self, ch: char) -> &GlyphInfo {
        self.get(ch).unwrap_or_else(|| self.fallback())
    }

    fn fallback(&self) -> &GlyphInfo {
        &self.ascii[usize::from(b'?')]
    }

    /// Width of `text` when laid out on one line.
    pub fn measure(&self, text: &str) -> f32 {
        text.chars().map(|c| self.get_or_fallback(c).advance).sum()
    }
}

fn ascii_index(ch: char) -> Option<usize> {
    (' '..='~').contains(&ch).then_some(ch as usize)
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "test values are small integers, exactly representable"
)]
mod tests {
    use super::*;

    #[test]
    fn missing_characters_fall_back_to_question_mark_until_inserted() {
        let mut t = GlyphTable::monospace(8.0, 10.0, 3.0);
        assert!(t.is_missing('é'));
        assert_eq!(t.get_or_fallback('é'), t.get_or_fallback('?'));
        let e = GlyphInfo {
            advance: 9.0,
            ..GlyphInfo::default()
        };
        t.insert('é', e);
        assert_eq!(t.get('é'), Some(&e));
        assert_eq!(t.measure("é?"), 17.0);
    }

    #[test]
    fn control_characters_are_never_missing() {
        let t = GlyphTable::monospace(8.0, 10.0, 3.0);
        assert!(!t.is_missing('\t'));
        assert_eq!(t.get('\t'), t.get('?'));
    }

    #[test]
    fn measure_sums_advances() {
        let t = GlyphTable::monospace(8.0, 10.0, 3.0);
        assert_eq!(t.measure("hello"), 40.0);
        assert_eq!(t.measure(""), 0.0);
    }
}
