//! Cursor motions over the grid.
//!
//! A cell is vim's "character" and a row is vim's "line" (see
//! `docs/ARCHITECTURE.md`). Data-aware motions (`w`, `b`, `{`, `^`) arrive in
//! M1 with real sheet data.

use geisty_core::{Col, Cursor, GridSize, Row};

/// A cursor motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// `h`: one column left.
    Left,
    /// `l`: one column right.
    Right,
    /// `k`: one row up.
    Up,
    /// `j`: one row down.
    Down,
    /// `0`: first column.
    FirstCol,
    /// `$`: last column.
    LastCol,
    /// `gg`: first row, or row `count` when a count is given.
    FirstRow,
    /// `G`: last row, or row `count` when a count is given.
    LastRow,
    /// `<C-d>`: half a page down.
    HalfPageDown,
    /// `<C-u>`: half a page up.
    HalfPageUp,
    /// `<C-f>`: a page down.
    PageDown,
    /// `<C-b>`: a page up.
    PageUp,
}

/// What a motion needs to know about the grid and the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionContext {
    /// Size of the sheet.
    pub size: GridSize,
    /// Number of whole rows visible on screen.
    pub page_rows: u32,
}

/// Applies `motion` `count` times (or with `count` as its argument for
/// `gg`/`G`). `count` is `None` when the user typed no count.
pub fn apply_motion(
    cursor: Cursor,
    motion: Motion,
    count: Option<u32>,
    ctx: MotionContext,
) -> Cursor {
    let n = count.unwrap_or(1);
    let last_row = ctx.size.rows.saturating_sub(1);
    let last_col = ctx.size.cols.saturating_sub(1);
    let half = (ctx.page_rows / 2).max(1);
    let Cursor {
        row: Row(r),
        col: Col(c),
    } = cursor;
    let (r, c) = match motion {
        Motion::Left => (r, c.saturating_sub(n)),
        Motion::Right => (r, c.saturating_add(n)),
        Motion::Up => (r.saturating_sub(n), c),
        Motion::Down => (r.saturating_add(n), c),
        Motion::FirstCol => (r, 0),
        Motion::LastCol => (r, last_col),
        Motion::FirstRow => (count.map_or(0, |n| n.saturating_sub(1)), c),
        Motion::LastRow => (count.map_or(last_row, |n| n.saturating_sub(1)), c),
        Motion::HalfPageDown => (r.saturating_add(half.saturating_mul(n)), c),
        Motion::HalfPageUp => (r.saturating_sub(half.saturating_mul(n)), c),
        Motion::PageDown => (r.saturating_add(ctx.page_rows.saturating_mul(n)), c),
        Motion::PageUp => (r.saturating_sub(ctx.page_rows.saturating_mul(n)), c),
    };
    Cursor::new(r, c).clamped(ctx.size)
}
