//! Cursor motions over the grid.
//!
//! A cell is vim's "character" and a row is vim's "line" (see
//! `docs/ARCHITECTURE.md`). A run of non-empty cells plays the part of a
//! word, so `w`/`b`/`e` move between runs along a row the way vim moves
//! between words, and `{`/`}` jump to the edges of runs down a column the way
//! Excel's Ctrl+Up/Down do.

use geisty_core::{CellSource, Col, Cursor, Direction, GridSize, Row};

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
    /// `^`: first non-empty cell in the row.
    FirstNonEmpty,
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
    /// `w`: start of the next run of non-empty cells in the row.
    RunStartForward,
    /// `b`: start of this run, or of the previous one.
    RunStartBackward,
    /// `e`: end of this run, or of the next one.
    RunEndForward,
    /// `}`: down to the edge of the data (Excel's Ctrl+Down).
    DataEdgeDown,
    /// `{`: up to the edge of the data (Excel's Ctrl+Up).
    DataEdgeUp,
    /// `H`: top row on screen, or `count` rows below it.
    ScreenTop,
    /// `M`: middle row on screen.
    ScreenMiddle,
    /// `L`: bottom row on screen, or `count` rows above it.
    ScreenBottom,
}

impl Motion {
    /// Whether the motion moves between rows, so an operator with it acts on
    /// whole rows (vim's linewise motions).
    pub fn is_vertical(self) -> bool {
        matches!(
            self,
            Self::Up
                | Self::Down
                | Self::FirstRow
                | Self::LastRow
                | Self::HalfPageDown
                | Self::HalfPageUp
                | Self::PageDown
                | Self::PageUp
                | Self::DataEdgeDown
                | Self::DataEdgeUp
                | Self::ScreenTop
                | Self::ScreenMiddle
                | Self::ScreenBottom
        )
    }

    /// Whether the motion is a jump, remembered for Ctrl-o.
    pub fn is_jump(self) -> bool {
        matches!(
            self,
            Self::FirstRow
                | Self::LastRow
                | Self::DataEdgeDown
                | Self::DataEdgeUp
                | Self::ScreenTop
                | Self::ScreenMiddle
                | Self::ScreenBottom
        )
    }

    /// Whether an operator with this motion includes the cell it lands on
    /// (`e`, `$`), as opposed to stopping before it (`w`, `l`, `0`).
    pub fn is_inclusive(self) -> bool {
        matches!(self, Self::RunEndForward | Self::LastCol)
    }
}

/// What a motion needs to know about the sheet and the screen.
#[derive(Clone, Copy)]
pub struct MotionContext<'a> {
    /// The cells, for data-aware motions.
    pub sheet: &'a dyn CellSource,
    /// The first row of the scrolling area on screen.
    pub top_row: Row,
    /// Number of whole rows visible in the scrolling area.
    pub page_rows: u32,
}

impl std::fmt::Debug for MotionContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MotionContext")
            .field("size", &self.sheet.size())
            .field("top_row", &self.top_row)
            .field("page_rows", &self.page_rows)
            .finish_non_exhaustive()
    }
}

/// The most cells one vertical data motion examines one by one. Data
/// summaries let it skip long uniform runs, so this only matters while a
/// file is still being summarised; past the limit the motion stops early
/// rather than stall the main thread.
const MAX_STEPS: u32 = 100_000;

/// Applies `motion` `count` times (or with `count` as its argument for
/// `gg`/`G`/`H`/`L`). `count` is `None` when the user typed no count.
pub fn apply_motion(
    cursor: Cursor,
    motion: Motion,
    count: Option<u32>,
    ctx: &MotionContext<'_>,
) -> Cursor {
    let size = ctx.sheet.size();
    let n = count.unwrap_or(1);
    let last_row = size.rows.saturating_sub(1);
    let last_col = size.cols.saturating_sub(1);
    let half = (ctx.page_rows / 2).max(1);
    let top = ctx.top_row.0;
    let bottom = top
        .saturating_add(ctx.page_rows.saturating_sub(1))
        .min(last_row);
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
        Motion::FirstNonEmpty => (r, first_non_empty(ctx.sheet, r, size)),
        Motion::LastCol => (r, last_col),
        Motion::FirstRow => (count.map_or(0, |n| n.saturating_sub(1)), c),
        Motion::LastRow => (count.map_or(last_row, |n| n.saturating_sub(1)), c),
        Motion::HalfPageDown => (r.saturating_add(half.saturating_mul(n)), c),
        Motion::HalfPageUp => (r.saturating_sub(half.saturating_mul(n)), c),
        Motion::PageDown => (r.saturating_add(ctx.page_rows.saturating_mul(n)), c),
        Motion::PageUp => (r.saturating_sub(ctx.page_rows.saturating_mul(n)), c),
        Motion::ScreenTop => (top.saturating_add(n - 1).min(bottom), c),
        Motion::ScreenMiddle => (top + (bottom - top.min(bottom)) / 2, c),
        Motion::ScreenBottom => (bottom.saturating_sub(n - 1).max(top), c),
        Motion::RunStartForward
        | Motion::RunStartBackward
        | Motion::RunEndForward
        | Motion::DataEdgeDown
        | Motion::DataEdgeUp => {
            if size.rows == 0 || size.cols == 0 {
                return Cursor::default();
            }
            let mut cur = cursor.clamped(size);
            for _ in 0..n {
                cur = data_motion(ctx.sheet, cur, motion, size);
            }
            (cur.row.0, cur.col.0)
        }
    };
    Cursor::new(r, c).clamped(size)
}

fn first_non_empty(sheet: &dyn CellSource, r: u32, size: GridSize) -> u32 {
    (0..size.cols)
        .find(|&c| !sheet.is_empty(Row(r), Col(c)))
        .unwrap_or(0)
}

fn data_motion(sheet: &dyn CellSource, cur: Cursor, motion: Motion, size: GridSize) -> Cursor {
    let row = cur.row;
    let along_row = |c: u32| !sheet.is_empty(row, Col(c));
    let last_col = size.cols - 1;
    match motion {
        Motion::RunStartForward => {
            // Leave the current run, cross the gap, land on the next run.
            let mut c = cur.col.0;
            while c < last_col && along_row(c) {
                c += 1;
            }
            while c < last_col && !along_row(c) {
                c += 1;
            }
            Cursor { col: Col(c), ..cur }
        }
        Motion::RunEndForward => {
            let mut c = cur.col.0;
            if c < last_col {
                c += 1;
            }
            while c < last_col && !along_row(c) {
                c += 1;
            }
            while c < last_col && along_row(c + 1) {
                c += 1;
            }
            Cursor { col: Col(c), ..cur }
        }
        Motion::RunStartBackward => {
            let mut c = cur.col.0.saturating_sub(1);
            while c > 0 && !along_row(c) {
                c -= 1;
            }
            while c > 0 && along_row(c - 1) {
                c -= 1;
            }
            Cursor { col: Col(c), ..cur }
        }
        Motion::DataEdgeDown => Cursor {
            row: data_edge(sheet, cur, Direction::Forward, size),
            ..cur
        },
        Motion::DataEdgeUp => Cursor {
            row: data_edge(sheet, cur, Direction::Backward, size),
            ..cur
        },
        _ => cur,
    }
}

/// Excel's Ctrl+Down/Up: from inside a run of non-empty cells, go to its far
/// end; otherwise go to the next non-empty cell, or the edge of the sheet.
fn data_edge(sheet: &dyn CellSource, cur: Cursor, dir: Direction, size: GridSize) -> Row {
    let col = cur.col;
    let last = size.rows - 1;
    let step = |r: u32| match dir {
        Direction::Forward => (r < last).then(|| r + 1),
        Direction::Backward => r.checked_sub(1),
    };
    let empty = |r: u32| sheet.is_empty(Row(r), col);
    let r = cur.row.0;
    let Some(next) = step(r) else {
        return cur.row;
    };
    if !empty(r) && !empty(next) {
        return Row(run_end(sheet, next, col, dir, step));
    }
    if !empty(next) {
        return Row(next);
    }
    let gap_end = run_end(sheet, next, col, dir, step);
    Row(step(gap_end).unwrap_or(gap_end))
}

/// The last row of the run (of empty or of non-empty cells) containing `r`,
/// walking in `dir`.
fn run_end(
    sheet: &dyn CellSource,
    mut r: u32,
    col: Col,
    dir: Direction,
    step: impl Fn(u32) -> Option<u32>,
) -> u32 {
    let empty = sheet.is_empty(Row(r), col);
    let mut steps = 0;
    loop {
        let skip = sheet.same_emptiness_until(Row(r), col, dir).0;
        if skip != r {
            r = skip;
            continue;
        }
        match step(r) {
            Some(next) if sheet.is_empty(Row(next), col) == empty && steps < MAX_STEPS => {
                r = next;
                steps += 1;
            }
            _ => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Picture;

    fn ctx(sheet: &Picture) -> MotionContext<'_> {
        MotionContext {
            sheet,
            top_row: Row(0),
            page_rows: 20,
        }
    }

    /// Applies `motion` from `(row, col)` on `picture` and returns the result.
    fn go(picture: &str, from: (u32, u32), motion: Motion) -> (u32, u32) {
        let sheet = Picture::new(picture);
        let c = apply_motion(Cursor::new(from.0, from.1), motion, None, &ctx(&sheet));
        (c.row.0, c.col.0)
    }

    #[test]
    fn w_moves_to_the_start_of_the_next_run() {
        let row = "xx..x.x";
        assert_eq!(go(row, (0, 0), Motion::RunStartForward), (0, 4));
        assert_eq!(
            go(row, (0, 2), Motion::RunStartForward),
            (0, 4),
            "from a gap"
        );
        assert_eq!(go(row, (0, 4), Motion::RunStartForward), (0, 6));
        assert_eq!(
            go(row, (0, 6), Motion::RunStartForward),
            (0, 6),
            "at the end"
        );
        assert_eq!(
            go("xx..", (0, 0), Motion::RunStartForward),
            (0, 3),
            "no next run"
        );
    }

    #[test]
    fn e_moves_to_the_end_of_this_or_the_next_run() {
        let row = "xxx..xx.";
        assert_eq!(go(row, (0, 0), Motion::RunEndForward), (0, 2));
        assert_eq!(go(row, (0, 2), Motion::RunEndForward), (0, 6));
        assert_eq!(go(row, (0, 3), Motion::RunEndForward), (0, 6));
    }

    #[test]
    fn b_moves_to_the_start_of_this_or_the_previous_run() {
        let row = ".xxx..xx";
        assert_eq!(go(row, (0, 7), Motion::RunStartBackward), (0, 6));
        assert_eq!(go(row, (0, 6), Motion::RunStartBackward), (0, 1));
        assert_eq!(go(row, (0, 4), Motion::RunStartBackward), (0, 1));
        assert_eq!(
            go(row, (0, 1), Motion::RunStartBackward),
            (0, 0),
            "nothing before"
        );
    }

    #[test]
    fn braces_jump_like_excel_ctrl_arrows() {
        // One column, rows top to bottom.
        let col = "x\nx\nx\n.\n.\nx\nx\n.";
        assert_eq!(
            go(col, (0, 0), Motion::DataEdgeDown),
            (2, 0),
            "end of the run"
        );
        assert_eq!(
            go(col, (2, 0), Motion::DataEdgeDown),
            (5, 0),
            "start of the next"
        );
        assert_eq!(go(col, (3, 0), Motion::DataEdgeDown), (5, 0), "from a gap");
        assert_eq!(
            go(col, (6, 0), Motion::DataEdgeDown),
            (7, 0),
            "nothing below"
        );
        assert_eq!(go(col, (6, 0), Motion::DataEdgeUp), (5, 0));
        assert_eq!(go(col, (5, 0), Motion::DataEdgeUp), (2, 0));
        assert_eq!(go(col, (0, 0), Motion::DataEdgeUp), (0, 0), "at the top");
    }

    #[test]
    fn caret_goes_to_the_first_non_empty_cell() {
        assert_eq!(go("..x.x", (0, 4), Motion::FirstNonEmpty), (0, 2));
        assert_eq!(
            go(".....", (0, 4), Motion::FirstNonEmpty),
            (0, 0),
            "empty row"
        );
    }

    #[test]
    fn screen_motions_use_the_visible_rows() {
        let sheet = Picture::new(&".\n".repeat(100));
        let ctx = MotionContext {
            sheet: &sheet,
            top_row: Row(40),
            page_rows: 11,
        };
        let at = |m, count| apply_motion(Cursor::new(0, 0), m, count, &ctx).row.0;
        assert_eq!(at(Motion::ScreenTop, None), 40);
        assert_eq!(at(Motion::ScreenTop, Some(3)), 42);
        assert_eq!(at(Motion::ScreenMiddle, None), 45);
        assert_eq!(at(Motion::ScreenBottom, None), 50);
        assert_eq!(at(Motion::ScreenBottom, Some(3)), 48);
    }

    #[test]
    fn data_motions_on_an_empty_sheet_stay_put() {
        assert_eq!(go("", (0, 0), Motion::DataEdgeDown), (0, 0));
        assert_eq!(go("", (0, 0), Motion::RunStartForward), (0, 0));
    }
}
