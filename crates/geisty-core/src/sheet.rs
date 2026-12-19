//! The read interface the renderer uses to get cell text.
//!
//! M0 only has synthetic data; M1 replaces it with real columnar storage
//! behind the same trait.

use crate::coord::{Col, GridSize, Row};

/// How a cell's text is aligned within its cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    /// Left-aligned (text).
    Left,
    /// Right-aligned (numbers).
    Right,
}

/// Something that can produce display text for cells.
///
/// Implementations must be cheap: the renderer calls `write_cell` for every
/// visible cell on every frame that changes.
pub trait CellSource {
    /// The size of the grid.
    fn size(&self) -> GridSize;

    /// Appends the display text of the cell at `(row, col)` to `out` and returns
    /// its alignment. Writes nothing for an empty cell. Must not allocate
    /// beyond growing `out`.
    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align;

    /// Whether the cell at `(row, col)` has no text. Must be cheaper than
    /// `write_cell`: the renderer asks it of the cells that text spills into.
    fn is_empty(&self, row: Row, col: Col) -> bool;
}
