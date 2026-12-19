//! Which part of the grid is on screen, and scrolling.

use std::ops::Range;

use crate::coord::{Col, Cursor, GridSize, Row};
use crate::layout::{ColumnLayout, GridMetrics};

/// The scroll position and size of the cell area (the grid without header
/// and gutter), in device pixels.
///
/// The first `frozen_rows` rows (a header row) are pinned at the top of the
/// cell area; the rest scroll beneath them. `scroll_y` is measured in the
/// scrolling part, from the top of the first unfrozen row.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Viewport {
    /// Horizontal scroll offset from the left edge of column A.
    pub scroll_x: f64,
    /// Vertical scroll offset from the top edge of the first unfrozen row.
    pub scroll_y: f64,
    /// Width of the visible cell area.
    pub width: f64,
    /// Height of the visible cell area, pinned rows included.
    pub height: f64,
    /// Rows pinned at the top.
    pub frozen_rows: u32,
}

/// Rows and columns at least partly visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleRange {
    /// Pinned rows (always visible, drawn at the top).
    pub pinned: Range<u32>,
    /// Visible rows of the scrolling area.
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
        let frozen = self.frozen_rows.min(size.rows);
        let first_row = frozen.saturating_add(to_index(self.scroll_y / metrics.row_height));
        let bottom = (self.scroll_y + self.scroll_height(metrics)) / metrics.row_height;
        let end_row = frozen.saturating_add(to_index(bottom.ceil()));
        let rows = first_row.min(size.rows)..end_row.min(size.rows);

        let cols_len = layout.len().min(size.cols);
        let first_col = layout.col_at(self.scroll_x).map_or(cols_len, |c| c.0);
        let right = self.scroll_x + self.width;
        let end_col = layout.col_at(right).map_or(cols_len, |c| {
            // A column that starts exactly at the right edge is not visible.
            if layout.x(c) < right { c.0 + 1 } else { c.0 }
        });
        VisibleRange {
            pinned: 0..frozen,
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
        let scrolling_rows = size.rows.saturating_sub(self.frozen_rows);
        let content_h = f64::from(scrolling_rows) * metrics.row_height;
        let max_x = (layout.total_width() - self.width).max(0.0);
        let max_y = (content_h - self.scroll_height(metrics)).max(0.0);
        self.scroll_x = (self.scroll_x + dx).clamp(0.0, max_x);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, max_y);
    }

    /// Scrolls the minimum amount needed to show the whole cursor cell.
    pub fn reveal(&mut self, cursor: Cursor, metrics: &GridMetrics, layout: &ColumnLayout) {
        if let Some(scrolled) = cursor.row.0.checked_sub(self.frozen_rows) {
            let top = f64::from(scrolled) * metrics.row_height;
            let bottom = top + metrics.row_height;
            let height = self.scroll_height(metrics);
            if top < self.scroll_y {
                self.scroll_y = top;
            } else if bottom > self.scroll_y + height {
                self.scroll_y = (bottom - height).max(0.0);
            }
        }

        let left = layout.x(cursor.col);
        let right = left + layout.width(cursor.col);
        if left < self.scroll_x || right - left > self.width {
            self.scroll_x = left;
        } else if right > self.scroll_x + self.width {
            self.scroll_x = right - self.width;
        }
    }

    /// Number of whole rows that fit in the scrolling area (at least 1).
    pub fn page_rows(&self, metrics: &GridMetrics) -> u32 {
        to_index(self.scroll_height(metrics) / metrics.row_height).max(1)
    }

    /// The first row of the scrolling area on screen.
    pub fn top_row(&self, metrics: &GridMetrics) -> Row {
        Row(self
            .frozen_rows
            .saturating_add(to_index(self.scroll_y / metrics.row_height)))
    }

    /// Height of the pinned rows.
    pub fn pinned_height(&self, metrics: &GridMetrics) -> f64 {
        f64::from(self.frozen_rows) * metrics.row_height
    }

    /// Height of the scrolling area below the pinned rows.
    pub fn scroll_height(&self, metrics: &GridMetrics) -> f64 {
        (self.height - self.pinned_height(metrics)).max(0.0)
    }

    /// The top of `row` relative to the top of the cell area.
    pub fn row_y(&self, row: Row, metrics: &GridMetrics) -> f64 {
        match row.0.checked_sub(self.frozen_rows) {
            None => f64::from(row.0) * metrics.row_height,
            Some(scrolled) => {
                self.pinned_height(metrics) + f64::from(scrolled) * metrics.row_height
                    - self.scroll_y
            }
        }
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
            frozen_rows: 0,
        }
    }

    #[test]
    fn visible_range_at_origin() {
        let r = vp(0.0, 0.0).visible(&M, &layout(), SIZE);
        assert_eq!(
            r,
            VisibleRange {
                pinned: 0..0,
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
                pinned: 0..0,
                rows: 0..11,
                cols: 0..4
            }
        );
    }

    #[test]
    fn column_starting_exactly_at_right_edge_is_not_visible() {
        let v = Viewport {
            width: 300.0,
            ..vp(0.0, 0.0)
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
                pinned: 0..0,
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

    fn frozen(scroll_y: f64) -> Viewport {
        Viewport {
            frozen_rows: 1,
            ..vp(0.0, scroll_y)
        }
    }

    #[test]
    fn frozen_row_is_pinned_and_rows_scroll_beneath_it() {
        let v = frozen(30.0);
        let r = v.visible(&M, &layout(), SIZE);
        assert_eq!(r.pinned, 0..1);
        // A 180px scrolling area showing pixels 30..210 of the scrolling rows
        // (rows 1, 2, ...): rows 2 to 11, the last one partly.
        assert_eq!(r.rows, 2..12);
        assert_eq!(v.row_y(Row(0), &M), 0.0);
        assert_eq!(v.row_y(Row(2), &M), 20.0 + 20.0 - 30.0);
        assert_eq!(v.top_row(&M), Row(2));
        assert_eq!(v.page_rows(&M), 9);
    }

    #[test]
    fn frozen_rows_never_scroll_and_reveal_ignores_them() {
        let mut v = frozen(0.0);
        v.reveal(Cursor::new(0, 0), &M, &layout());
        assert_eq!(v.scroll_y, 0.0);
        v.reveal(Cursor::new(20, 0), &M, &layout());
        // Row 20 is the 20th scrolling row; its bottom (400) meets the 180px area.
        assert_eq!(v.scroll_y, 400.0 - 180.0);
        v.reveal(Cursor::new(0, 0), &M, &layout());
        assert_eq!(v.scroll_y, 400.0 - 180.0, "pinned row needs no scrolling");
        v.scroll_by(0.0, 1e12, &M, &layout(), SIZE);
        assert_eq!(v.scroll_y, f64::from(SIZE.rows - 1) * 20.0 - 180.0);
    }
}
