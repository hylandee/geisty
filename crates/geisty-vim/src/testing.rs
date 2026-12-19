//! Test helpers: a sheet drawn as a picture.

use geisty_core::{Align, CellSource, Col, GridSize, Row};

/// A sheet written as lines of characters, one per cell: `.` is an empty
/// cell and any other character is a cell holding that character.
pub(crate) struct Picture {
    rows: Vec<Vec<char>>,
    cols: u32,
}

impl Picture {
    pub(crate) fn new(picture: &str) -> Self {
        let rows: Vec<Vec<char>> = picture.lines().map(|l| l.chars().collect()).collect();
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        Self {
            rows,
            cols: u32::try_from(cols).expect("small test picture"),
        }
    }

    fn get(&self, row: Row, col: Col) -> Option<char> {
        let c = *self.rows.get(row.0 as usize)?.get(col.0 as usize)?;
        (c != '.').then_some(c)
    }
}

impl CellSource for Picture {
    fn size(&self) -> GridSize {
        GridSize {
            rows: u32::try_from(self.rows.len()).expect("small test picture"),
            cols: self.cols,
        }
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        out.extend(self.get(row, col));
        Align::Left
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        self.get(row, col).is_none()
    }
}
