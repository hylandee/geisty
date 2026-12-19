//! Pixel geometry of the grid: row height, column widths, header and gutter.
//!
//! Positions are `f64`: 10M rows × 24 px is 240M px, beyond the range where
//! `f32` can address individual pixels. The renderer converts to `f32` only
//! after subtracting the scroll offset.

use crate::coord::Col;

/// Fixed sizes of grid furniture, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridMetrics {
    /// Height of every row.
    pub row_height: f64,
    /// Height of the column header (A, B, C...).
    pub header_height: f64,
    /// Width of the row-number gutter on the left.
    pub gutter_width: f64,
    /// Horizontal padding inside each cell.
    pub cell_padding: f64,
}

impl GridMetrics {
    /// Default metrics in points, multiplied by the display `scale`.
    pub fn scaled(scale: f64) -> Self {
        Self {
            row_height: (22.0 * scale).round(),
            header_height: (22.0 * scale).round(),
            gutter_width: (64.0 * scale).round(),
            cell_padding: (6.0 * scale).round(),
        }
    }
}

/// Column widths and their prefix sums, for O(1) column x and O(log n) hit tests.
#[derive(Clone, Debug)]
pub struct ColumnLayout {
    /// `starts[c]` is the x of column `c` relative to the first column;
    /// `starts[len]` is the total width.
    starts: Vec<f64>,
}

impl ColumnLayout {
    /// `cols` columns, all `width` pixels wide.
    pub fn uniform(cols: u32, width: f64) -> Self {
        Self::from_widths((0..cols).map(|_| width))
    }

    /// Columns with the given widths.
    pub fn from_widths(widths: impl IntoIterator<Item = f64>) -> Self {
        let widths = widths.into_iter();
        let mut starts = Vec::with_capacity(widths.size_hint().0 + 1);
        let mut x = 0.0;
        starts.push(x);
        for w in widths {
            debug_assert!(w >= 0.0, "column width must not be negative");
            x += w;
            starts.push(x);
        }
        Self { starts }
    }

    /// Number of columns.
    pub fn len(&self) -> u32 {
        u32::try_from(self.starts.len() - 1).expect("column count fits u32")
    }

    /// Whether there are no columns.
    pub fn is_empty(&self) -> bool {
        self.starts.len() == 1
    }

    /// Left edge of `col`. Columns past the end start at the total width.
    pub fn x(&self, col: Col) -> f64 {
        let i =
            usize::try_from(col.0).map_or(self.starts.len() - 1, |i| i.min(self.starts.len() - 1));
        self.starts[i]
    }

    /// Width of `col` (0 past the end).
    pub fn width(&self, col: Col) -> f64 {
        self.x(Col(col.0.saturating_add(1))) - self.x(col)
    }

    /// Total width of all columns.
    pub fn total_width(&self) -> f64 {
        self.starts[self.starts.len() - 1]
    }

    /// The column containing x, or `None` if x is outside all columns.
    pub fn col_at(&self, x: f64) -> Option<Col> {
        if x < 0.0 || x >= self.total_width() {
            return None;
        }
        // First start strictly greater than x, minus one.
        let i = self.starts.partition_point(|&s| s <= x) - 1;
        Some(Col(u32::try_from(i).expect("column index fits u32")))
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
    fn uniform_columns_have_prefix_positions() {
        let l = ColumnLayout::uniform(4, 100.0);
        assert_eq!(l.len(), 4);
        assert_eq!(l.x(Col(0)), 0.0);
        assert_eq!(l.x(Col(3)), 300.0);
        assert_eq!(l.width(Col(2)), 100.0);
        assert_eq!(l.total_width(), 400.0);
    }

    #[test]
    fn hit_test_finds_column_including_edges() {
        let l = ColumnLayout::from_widths([10.0, 20.0, 30.0]);
        assert_eq!(l.col_at(0.0), Some(Col(0)));
        assert_eq!(l.col_at(9.99), Some(Col(0)));
        assert_eq!(l.col_at(10.0), Some(Col(1)));
        assert_eq!(l.col_at(59.9), Some(Col(2)));
        assert_eq!(l.col_at(60.0), None);
        assert_eq!(l.col_at(-1.0), None);
    }

    #[test]
    fn zero_width_columns_are_skipped_by_hit_test() {
        let l = ColumnLayout::from_widths([10.0, 0.0, 10.0]);
        assert_eq!(l.col_at(10.0), Some(Col(2)));
    }

    #[test]
    fn past_the_end_column_is_zero_width_at_total() {
        let l = ColumnLayout::uniform(2, 50.0);
        assert_eq!(l.x(Col(5)), 100.0);
        assert_eq!(l.width(Col(5)), 0.0);
        assert_eq!(l.width(Col(u32::MAX)), 0.0);
    }

    #[test]
    fn empty_layout() {
        let l = ColumnLayout::uniform(0, 50.0);
        assert!(l.is_empty());
        assert_eq!(l.col_at(0.0), None);
    }
}
