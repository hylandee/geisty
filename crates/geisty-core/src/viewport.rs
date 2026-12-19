//! Which part of the grid is on screen, and scrolling.

use std::ops::Range;

use crate::coord::{Col, Cursor, GridSize, Row};
use crate::layout::{ColumnLayout, GridMetrics};

/// The scroll position and size of the cell area (the grid without header
/// and gutter), in device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Viewport {
    /// Horizontal scroll offset from the left edge of column A.
    pub scroll_x: f64,
    /// Vertical scroll offset from the top edge of row 1.
    pub scroll_y: f64,
    /// Width of the visible cell area.
    pub width: f64,
    /// Height of the visible cell area.
    pub height: f64,
}

/// Rows and columns at least partly visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleRange {
    /// Visible rows.
    pub rows: Range<u32>,
    /// Visible columns.
    pub cols: Range<u32>,
}

impl Viewport {
    /// The rows and columns that intersect the viewport.
    pub fn visible(
        &self,
        metrics: &GridMetrics,
        layout: &ColumnLayout,
        size: GridSize,
    ) -> VisibleRange {
        let first_row = to_index(self.scroll_y / metrics.row_height);
        let end_row = to_index(((self.scroll_y + self.height) / metrics.row_height).ceil());
        let rows = first_row.min(size.rows)..end_row.min(size.rows);

        let cols_len = layout.len().min(size.cols);
        let first_col = layout.col_at(self.scroll_x).map_or(cols_len, |c| c.0);
        let right = self.scroll_x + self.width;
        let end_col = layout.col_at(right).map_or(cols_len, |c| {
            // A column that starts exactly at the right edge is not visible.
            if layout.x(c) < right { c.0 + 1 } else { c.0 }
        });
        VisibleRange {
            rows,
            cols: first_col.min(cols_len)..end_col.min(cols_len),
        }
    }

    /// Scrolls by (dx, dy), clamped so the content never scrolls past its ends.
    pub fn scroll_by(
        &mut self,
        dx: f64,
        dy: f64,
        metrics: &GridMetrics,
        layout: &ColumnLayout,
        size: GridSize,
    ) {
        let content_h = f64::from(size.rows) * metrics.row_height;
        let max_x = (layout.total_width() - self.width).max(0.0);
        let max_y = (content_h - self.height).max(0.0);
        self.scroll_x = (self.scroll_x + dx).clamp(0.0, max_x);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, max_y);
    }

    /// Scrolls the minimum amount needed to show the whole cursor cell.
    pub fn reveal(&mut self, cursor: Cursor, metrics: &GridMetrics, layout: &ColumnLayout) {
        let top = f64::from(cursor.row.0) * metrics.row_height;
        let bottom = top + metrics.row_height;
        if top < self.scroll_y {
            self.scroll_y = top;
        } else if bottom > self.scroll_y + self.height {
            self.scroll_y = (bottom - self.height).max(0.0);
        }

        let left = layout.x(cursor.col);
        let right = left + layout.width(cursor.col);
        if left < self.scroll_x || right - left > self.width {
            self.scroll_x = left;
        } else if right > self.scroll_x + self.width {
            self.scroll_x = right - self.width;
        }
    }

    /// Number of whole rows that fit in the viewport (at least 1).
    pub fn page_rows(&self, metrics: &GridMetrics) -> u32 {
        to_index(self.height / metrics.row_height).max(1)
    }

    /// The row at the top of the viewport.
    pub fn top_row(&self, metrics: &GridMetrics) -> Row {
        Row(to_index(self.scroll_y / metrics.row_height))
    }

    /// The column at the left edge of the viewport (if any).
    pub fn left_col(&self, layout: &ColumnLayout) -> Option<Col> {
        layout.col_at(self.scroll_x)
    }
}

/// Converts a non-negative pixel-derived float to an index, saturating.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is clamped to [0, u32::MAX] first; `as` saturates on f64 -> u32"
)]
fn to_index(v: f64) -> u32 {
    v.max(0.0) as u32
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "test values are small integers, exactly representable"
)]
mod tests {
    use super::*;

    const M: GridMetrics = GridMetrics {
        row_height: 20.0,
        header_height: 20.0,
        gutter_width: 50.0,
        cell_padding: 4.0,
    };
    const SIZE: GridSize = GridSize {
        rows: 10_000_000,
        cols: 30,
    };

    fn layout() -> ColumnLayout {
        ColumnLayout::uniform(SIZE.cols, 100.0)
    }

    fn vp(scroll_x: f64, scroll_y: f64) -> Viewport {
        Viewport {
            scroll_x,
            scroll_y,
            width: 350.0,
            height: 200.0,
        }
    }

    #[test]
    fn visible_range_at_origin() {
        let r = vp(0.0, 0.0).visible(&M, &layout(), SIZE);
        assert_eq!(
            r,
            VisibleRange {
                rows: 0..10,
                cols: 0..4
            }
        );
    }

    #[test]
    fn partially_visible_rows_and_columns_are_included() {
        let r = vp(50.0, 10.0).visible(&M, &layout(), SIZE);
        assert_eq!(
            r,
            VisibleRange {
                rows: 0..11,
                cols: 0..4
            }
        );
    }

    #[test]
    fn column_starting_exactly_at_right_edge_is_not_visible() {
        let v = Viewport {
            scroll_x: 0.0,
            scroll_y: 0.0,
            width: 300.0,
            height: 200.0,
        };
        assert_eq!(v.visible(&M, &layout(), SIZE).cols, 0..3);
    }

    #[test]
    fn visible_range_is_clamped_to_grid() {
        let small = GridSize { rows: 3, cols: 2 };
        let r = vp(0.0, 0.0).visible(&M, &ColumnLayout::uniform(2, 100.0), small);
        assert_eq!(
            r,
            VisibleRange {
                rows: 0..3,
                cols: 0..2
            }
        );
    }

    #[test]
    fn deep_rows_are_exact_with_f64() {
        let mut v = vp(0.0, 0.0);
        v.reveal(Cursor::new(9_999_999, 0), &M, &layout());
        let r = v.visible(&M, &layout(), SIZE);
        assert_eq!(r.rows, 9_999_990..10_000_000);
    }

    #[test]
    fn scroll_is_clamped_to_content() {
        let mut v = vp(0.0, 0.0);
        v.scroll_by(-10.0, -10.0, &M, &layout(), SIZE);
        assert_eq!((v.scroll_x, v.scroll_y), (0.0, 0.0));
        v.scroll_by(1e9, 1e12, &M, &layout(), SIZE);
        assert_eq!(v.scroll_x, 3000.0 - 350.0);
        assert_eq!(v.scroll_y, 10_000_000.0 * 20.0 - 200.0);
    }

    #[test]
    fn reveal_scrolls_minimally() {
        let mut v = vp(0.0, 0.0);
        v.reveal(Cursor::new(5, 2), &M, &layout());
        assert_eq!((v.scroll_x, v.scroll_y), (0.0, 0.0), "already visible");
        v.reveal(Cursor::new(10, 3), &M, &layout());
        assert_eq!(v.scroll_y, 20.0, "row 10 bottom aligned to viewport bottom");
        assert_eq!(v.scroll_x, 50.0, "column D right edge aligned");
        v.reveal(Cursor::new(0, 0), &M, &layout());
        assert_eq!((v.scroll_x, v.scroll_y), (0.0, 0.0));
    }

    #[test]
    fn page_rows_counts_whole_rows() {
        assert_eq!(vp(0.0, 0.0).page_rows(&M), 10);
        let tiny = Viewport {
            height: 5.0,
            ..vp(0.0, 0.0)
        };
        assert_eq!(tiny.page_rows(&M), 1);
    }
}
