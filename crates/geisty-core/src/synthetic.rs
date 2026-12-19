//! Deterministic fake data for M0 rendering and benchmarks.

use std::fmt::Write as _;

use crate::coord::{Col, GridSize, Row};
use crate::sheet::{Align, CellSource};

const WORDS: [&str; 16] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliett",
    "kilo", "lima", "mike", "november", "oscar", "papa",
];

/// A sheet whose cells are computed from their coordinates, so it can be
/// arbitrarily large without using memory.
///
/// Column 0 is a row id, odd columns are numbers, even columns are words (one
/// in sixteen is a phrase long enough to spill into the next cell); some cells
/// are empty so the renderer sees realistic gaps.
#[derive(Clone, Copy, Debug)]
pub struct SyntheticSheet {
    size: GridSize,
}

impl SyntheticSheet {
    /// Creates a synthetic sheet with the given number of rows and columns.
    pub const fn new(rows: u32, cols: u32) -> Self {
        Self {
            size: GridSize { rows, cols },
        }
    }
}

/// A cheap, well-mixed hash of a cell coordinate (splitmix64 finaliser).
const fn mix(row: u32, col: u32) -> u64 {
    let mut z = ((row as u64) << 32 | col as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Whether a word cell with hash `h` holds a several-word phrase.
const fn is_phrase(h: u64) -> bool {
    (h >> 52).is_multiple_of(16)
}

impl CellSource for SyntheticSheet {
    fn size(&self) -> GridSize {
        self.size
    }

    fn write_cell(&self, row: Row, col: Col, out: &mut String) -> Align {
        if row.0 >= self.size.rows || col.0 >= self.size.cols {
            return Align::Left;
        }
        if col.0 == 0 {
            write!(out, "{}", u64::from(row.0) + 1).expect("writing to a String cannot fail");
            return Align::Right;
        }
        if self.is_empty(row, col) {
            return Align::Left;
        }
        let h = mix(row.0, col.0);
        if col.0 % 2 == 1 {
            let cents = h % 10_000_000;
            write!(out, "{}.{:02}", cents / 100, cents % 100)
                .expect("writing to a String cannot fail");
            return Align::Right;
        }
        let words = if is_phrase(h) { 3 + (h >> 48) % 4 } else { 1 };
        for i in 0..words {
            if i > 0 {
                out.push(' ');
            }
            let nibble = (h >> (60 - 4 * i)) & 0xf;
            out.push_str(WORDS[usize::try_from(nibble).expect("4-bit value fits usize")]);
        }
        Align::Left
    }

    fn is_empty(&self, row: Row, col: Col) -> bool {
        if row.0 >= self.size.rows || col.0 >= self.size.cols {
            return true;
        }
        if col.0 == 0 {
            return false;
        }
        if mix(row.0, col.0).is_multiple_of(11) {
            return true;
        }
        // The number after a phrase is left out, so the phrase spills into it.
        col.0 % 2 == 1
            && col.0 > 1
            && !mix(row.0, col.0 - 1).is_multiple_of(11)
            && is_phrase(mix(row.0, col.0 - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(sheet: SyntheticSheet, row: u32, col: u32) -> (String, Align) {
        let mut s = String::new();
        let align = sheet.write_cell(Row(row), Col(col), &mut s);
        (s, align)
    }

    #[test]
    fn first_column_is_a_one_based_row_id() {
        let sheet = SyntheticSheet::new(10_000_000, 20);
        assert_eq!(text(sheet, 0, 0), ("1".to_owned(), Align::Right));
        assert_eq!(
            text(sheet, 9_999_999, 0),
            ("10000000".to_owned(), Align::Right)
        );
    }

    #[test]
    fn cells_are_deterministic() {
        let sheet = SyntheticSheet::new(1000, 20);
        for (r, c) in [(0, 1), (5, 2), (999, 19)] {
            assert_eq!(text(sheet, r, c), text(sheet, r, c));
        }
    }

    #[test]
    fn is_empty_agrees_with_write_cell() {
        let sheet = SyntheticSheet::new(500, 12);
        for r in 0..501 {
            for c in 0..13 {
                assert_eq!(
                    sheet.is_empty(Row(r), Col(c)),
                    text(sheet, r, c).0.is_empty(),
                    "({r}, {c})"
                );
            }
        }
    }

    #[test]
    fn out_of_range_cells_are_empty() {
        let sheet = SyntheticSheet::new(10, 5);
        assert_eq!(text(sheet, 10, 0).0, "");
        assert_eq!(text(sheet, 0, 5).0, "");
    }

    #[test]
    fn data_has_numbers_words_and_gaps() {
        let sheet = SyntheticSheet::new(1000, 10);
        let (mut numbers, mut words, mut empty, mut phrases) = (0, 0, 0, 0);
        for r in 0..1000 {
            for c in 1..10 {
                let (s, align) = text(sheet, r, c);
                match (s.is_empty(), align) {
                    (true, _) => empty += 1,
                    (false, Align::Right) => {
                        assert!(s.parse::<f64>().is_ok(), "{s} should be numeric");
                        numbers += 1;
                    }
                    (false, Align::Left) => {
                        assert!(s.split(' ').all(|w| WORDS.contains(&w)), "{s}");
                        if s.contains(' ') {
                            phrases += 1;
                        }
                        words += 1;
                    }
                }
            }
        }
        assert!(
            numbers > 3000 && words > 3000 && empty > 300 && phrases > 100,
            "{numbers} {words} {empty} {phrases}"
        );
    }
}
