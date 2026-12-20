//! Grid coordinates.
//!
//! Internally rows and columns are 0-based `u32` indices wrapped in newtypes so
//! they can never be mixed up. Conversion to the user-facing 1-based / `A1`
//! form happens only at the edges (rendering, formula parsing).

use std::fmt::Write as _;

/// A 0-based row index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Row(pub u32);

/// A 0-based column index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Col(pub u32);

/// The number of rows and columns in a sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridSize {
    /// Number of rows.
    pub rows: u32,
    /// Number of columns.
    pub cols: u32,
}

/// The cell the user's cursor is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// Cursor row.
    pub row: Row,
    /// Cursor column.
    pub col: Col,
}

impl Cursor {
    /// Creates a cursor at `(row, col)`.
    pub const fn new(row: u32, col: u32) -> Self {
        Self {
            row: Row(row),
            col: Col(col),
        }
    }

    /// Returns this cursor moved inside `size` (the last valid cell if outside).
    /// An empty grid clamps to `(0, 0)`.
    #[must_use]
    pub fn clamped(self, size: GridSize) -> Self {
        Self {
            row: Row(self.row.0.min(size.rows.saturating_sub(1))),
            col: Col(self.col.0.min(size.cols.saturating_sub(1))),
        }
    }
}

impl Col {
    /// Appends the spreadsheet-style name of this column (`A`, `B`, ..., `Z`,
    /// `AA`, ...) to `out`. Does not allocate if `out` has capacity.
    pub fn write_name(self, out: &mut String) {
        // Bijective base-26: at most 7 letters for u32::MAX.
        let mut buf = [0u8; 7];
        let mut len = 0;
        let mut n = u64::from(self.0) + 1;
        while n > 0 {
            n -= 1;
            let letter = u8::try_from(n % 26).expect("n % 26 < 26");
            buf[len] = b'A' + letter;
            len += 1;
            n /= 26;
        }
        out.extend(buf[..len].iter().rev().map(|&b| char::from(b)));
    }
}

impl Col {
    /// The column named by uppercase letters (`A`, `AA`, ...), the inverse
    /// of [`Col::write_name`].
    pub fn from_name(name: &str) -> Option<Self> {
        if name.is_empty() || name.len() > 7 || !name.bytes().all(|b| b.is_ascii_uppercase()) {
            return None;
        }
        let n = name
            .bytes()
            .fold(0u64, |n, b| n * 26 + u64::from(b - b'A') + 1);
        u32::try_from(n - 1).ok().map(Col)
    }
}

impl Row {
    /// Appends the 1-based, user-facing number of this row to `out`.
    pub fn write_name(self, out: &mut String) {
        write!(out, "{}", u64::from(self.0) + 1).expect("writing to a String cannot fail");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col_name(c: u32) -> String {
        let mut s = String::new();
        Col(c).write_name(&mut s);
        s
    }

    #[test]
    fn column_names_follow_spreadsheet_convention() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(27), "AB");
        assert_eq!(col_name(51), "AZ");
        assert_eq!(col_name(52), "BA");
        assert_eq!(col_name(701), "ZZ");
        assert_eq!(col_name(702), "AAA");
        assert_eq!(col_name(16_383), "XFD");
    }

    #[test]
    fn column_names_parse_back() {
        for c in [0, 25, 26, 701, 702, 16_383, u32::MAX] {
            assert_eq!(Col::from_name(&col_name(c)), Some(Col(c)));
        }
        assert_eq!(Col::from_name("a"), None);
        assert_eq!(Col::from_name(""), None);
        assert_eq!(Col::from_name("ZZZZZZZ"), None, "past u32");
    }

    #[test]
    fn largest_column_name_fits_buffer() {
        assert_eq!(col_name(u32::MAX), "MWLQKWV");
    }

    #[test]
    fn row_names_are_one_based() {
        let mut s = String::new();
        Row(0).write_name(&mut s);
        assert_eq!(s, "1");
        s.clear();
        Row(9_999_999).write_name(&mut s);
        assert_eq!(s, "10000000");
    }

    #[test]
    fn cursor_clamps_into_grid() {
        let size = GridSize { rows: 10, cols: 3 };
        assert_eq!(Cursor::new(50, 50).clamped(size), Cursor::new(9, 2));
        assert_eq!(Cursor::new(4, 1).clamped(size), Cursor::new(4, 1));
        assert_eq!(
            Cursor::new(4, 1).clamped(GridSize::default()),
            Cursor::new(0, 0)
        );
    }
}
