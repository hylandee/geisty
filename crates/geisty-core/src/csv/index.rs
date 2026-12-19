//! Finds where every row starts, in parallel.
//!
//! A newline ends a row unless it is inside a quoted field, so a piece of the
//! file can't be indexed without knowing whether it starts inside quotes. Each
//! piece is cut just after a newline, which leaves only two possibilities, and
//! is scanned under both in parallel: "outside quotes" in full, and "inside
//! quotes" only until it reaches a row start the first scan also found (from
//! there the two agree). A cheap sequential pass then picks, piece by piece,
//! the scan whose assumption was true.
//!
//! Quoting follows RFC 4180, leniently: a quote opens a quoted field only at
//! the start of a field, `""` inside one is a literal quote, and anything after
//! a closing quote is kept as text.

use std::ops::{ControlFlow, Range};

use memchr::{memchr, memchr_iter, memchr2};
use rayon::prelude::*;

/// The bytes that structure a CSV.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Syntax {
    /// Field separator, such as `,` or tab.
    pub(crate) delimiter: u8,
    /// Quote character.
    pub(crate) quote: u8,
    /// The byte that ends a row (`\n`, or `\r` for old Mac files). A `\r`
    /// before a `\n` is stripped when fields are split.
    pub(crate) newline: u8,
}

/// Whether the scanner is inside a quoted field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quoting {
    Outside,
    Inside,
}

/// Target size of a piece scanned by one task. Big enough that per-task
/// overhead vanishes, small enough to balance across cores.
const PIECE: usize = 4 << 20;

/// Returns the byte offset of every row start in `bytes[first..]`, in order.
///
/// `first` is where the data starts (after a byte-order mark). A file that
/// ends with a newline has no empty last row. Runs on the rayon pool; memory
/// is 8 bytes per row.
pub(crate) fn index_rows(bytes: &[u8], first: usize, syntax: Syntax) -> Vec<u64> {
    if first >= bytes.len() {
        return Vec::new();
    }
    let bounds = piece_bounds(bytes, first, syntax.newline);
    let pieces: Vec<Piece> = bounds
        .par_windows(2)
        .map(|w| Piece::scan(bytes, w[0], w[1], first, syntax))
        .collect();

    let total = pieces.iter().map(|p| p.outside.len()).sum::<usize>() + 1;
    let mut rows = Vec::with_capacity(total);
    rows.push(first as u64);
    let mut quoting = Quoting::Outside;
    for piece in pieces {
        quoting = piece.append_to(&mut rows, quoting);
    }
    rows
}

/// Piece boundaries: `first`, then a position just after a newline roughly
/// every `PIECE` bytes, then the end of the data.
fn piece_bounds(bytes: &[u8], first: usize, newline: u8) -> Vec<usize> {
    let len = bytes.len();
    let mut bounds = Vec::with_capacity((len - first) / PIECE + 2);
    bounds.push(first);
    let mut nominal = first + PIECE;
    while nominal < len {
        let Some(i) = memchr(newline, &bytes[nominal..]) else {
            break;
        };
        let bound = nominal + i + 1;
        if bound >= len {
            break;
        }
        bounds.push(bound);
        nominal = bound + PIECE;
    }
    bounds.push(len);
    bounds
}

/// The result of scanning one piece under both assumptions.
struct Piece {
    /// Row starts if the piece starts outside quotes.
    outside: Vec<u64>,
    /// The state at the end of the piece under that assumption.
    outside_end: Quoting,
    /// Row starts if the piece starts inside quotes, up to where the two
    /// scans agree.
    inside: Vec<u64>,
    /// How the "inside" scan ended.
    inside_end: InsideEnd,
}

enum InsideEnd {
    /// It reached a row start that `outside[i]` also has; the rest of the
    /// piece matches the "outside" scan from there.
    Joined(usize),
    /// It reached the end of the piece in this state.
    End(Quoting),
}

impl Piece {
    fn scan(bytes: &[u8], from: usize, to: usize, first: usize, syntax: Syntax) -> Self {
        let mut outside = Vec::new();
        let outside_end = if memchr(syntax.quote, &bytes[from..to]).is_none() {
            // Fast path: with no quotes every newline ends a row.
            outside.extend(
                memchr_iter(syntax.newline, &bytes[from..to])
                    .map(|i| from + i + 1)
                    .filter(|&p| p < bytes.len())
                    .map(|p| p as u64),
            );
            Quoting::Outside
        } else {
            let end = scan(bytes, from..to, Quoting::Outside, first, syntax, |p| {
                outside.push(p as u64);
                ControlFlow::Continue(())
            });
            end.expect("the outside scan never stops early")
        };

        let mut inside = Vec::new();
        let mut joined = None;
        let end = scan(bytes, from..to, Quoting::Inside, first, syntax, |p| {
            if let Ok(i) = outside.binary_search(&(p as u64)) {
                joined = Some(i);
                return ControlFlow::Break(());
            }
            inside.push(p as u64);
            ControlFlow::Continue(())
        });
        let inside_end = match (joined, end) {
            (Some(i), _) => InsideEnd::Joined(i),
            (None, Some(state)) => InsideEnd::End(state),
            (None, None) => unreachable!("the inside scan only stops when it joins"),
        };
        Self {
            outside,
            outside_end,
            inside,
            inside_end,
        }
    }

    /// Appends this piece's row starts given the true state at its start, and
    /// returns the true state at its end.
    fn append_to(self, rows: &mut Vec<u64>, start: Quoting) -> Quoting {
        match start {
            Quoting::Outside => {
                rows.extend_from_slice(&self.outside);
                self.outside_end
            }
            Quoting::Inside => {
                rows.extend_from_slice(&self.inside);
                match self.inside_end {
                    InsideEnd::Joined(i) => {
                        rows.extend_from_slice(&self.outside[i..]);
                        self.outside_end
                    }
                    InsideEnd::End(state) => state,
                }
            }
        }
    }
}

/// Scans `bytes[range]` starting in `state`, calling `on_row` with each row
/// start found (the offset after a row-ending newline, if not at the end of
/// the data). Returns the state at `to`, or `None` if `on_row` stopped it.
fn scan(
    bytes: &[u8],
    range: Range<usize>,
    mut state: Quoting,
    first: usize,
    syntax: Syntax,
    mut on_row: impl FnMut(usize) -> ControlFlow<()>,
) -> Option<Quoting> {
    let Syntax {
        delimiter,
        quote,
        newline,
    } = syntax;
    let Range {
        start: mut pos,
        end: to,
    } = range;
    while pos < to {
        match state {
            Quoting::Inside => {
                let Some(i) = memchr(quote, &bytes[pos..to]) else {
                    break;
                };
                let q = pos + i;
                if bytes.get(q + 1) == Some(&quote) {
                    pos = q + 2; // `""` is a literal quote
                } else {
                    pos = q + 1;
                    state = Quoting::Outside;
                }
            }
            Quoting::Outside => {
                let Some(i) = memchr2(newline, quote, &bytes[pos..to]) else {
                    break;
                };
                let p = pos + i;
                pos = p + 1;
                if bytes[p] == newline {
                    if pos < bytes.len() && on_row(pos).is_break() {
                        return None;
                    }
                } else if p == first || bytes[p - 1] == delimiter || bytes[p - 1] == newline {
                    state = Quoting::Inside; // a quote at the start of a field
                }
            }
        }
    }
    Some(state)
}

/// Indexes rows on the calling thread. For small inputs and sniffing.
pub(crate) fn index_rows_sequential(bytes: &[u8], first: usize, syntax: Syntax) -> Vec<u64> {
    if first >= bytes.len() {
        return Vec::new();
    }
    let mut rows = vec![first as u64];
    scan(
        bytes,
        first..bytes.len(),
        Quoting::Outside,
        first,
        syntax,
        |p| {
            rows.push(p as u64);
            ControlFlow::Continue(())
        },
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMA: Syntax = Syntax {
        delimiter: b',',
        quote: b'"',
        newline: b'\n',
    };

    fn rows(text: &str) -> Vec<u64> {
        let seq = index_rows_sequential(text.as_bytes(), 0, COMMA);
        assert_eq!(
            index_rows(text.as_bytes(), 0, COMMA),
            seq,
            "parallel == sequential"
        );
        seq
    }

    #[test]
    fn plain_rows() {
        assert_eq!(rows("a,b\nc,d\n"), vec![0, 4]);
        assert_eq!(rows("a,b\nc,d"), vec![0, 4], "no trailing newline");
        assert_eq!(rows(""), Vec::<u64>::new());
        assert_eq!(rows("\n\n"), vec![0, 1], "blank lines are rows");
    }

    #[test]
    fn newlines_inside_quotes_do_not_end_rows() {
        assert_eq!(rows("a,\"x\ny\"\nb\n"), vec![0, 8]);
    }

    #[test]
    fn escaped_quotes_stay_inside_the_field() {
        assert_eq!(rows("\"a\"\"\nb\"\nc\n"), vec![0, 8]);
    }

    #[test]
    fn quotes_inside_unquoted_fields_are_literal() {
        // `5"` is five inches, not the start of a quoted field.
        assert_eq!(rows("5\",x\ny\n"), vec![0, 5]);
    }

    #[test]
    fn text_after_a_closing_quote_is_kept_in_the_field() {
        assert_eq!(rows("\"a\"b,c\nd\n"), vec![0, 7]);
    }

    #[test]
    fn unterminated_quote_runs_to_the_end() {
        assert_eq!(rows("a\n\"b\nc\nd\n"), vec![0, 2]);
    }

    #[test]
    fn crlf_rows_split_on_lf() {
        assert_eq!(rows("a\r\nb\r\n"), vec![0, 3]);
    }

    #[test]
    fn data_start_after_a_bom() {
        let bytes = b"\xEF\xBB\xBF\"a\nb\",c\nd\n";
        assert_eq!(index_rows(bytes, 3, COMMA), vec![3, 11]);
    }

    /// Builds a file big enough to be split into many pieces, with quoted
    /// newlines placed so some straddle piece boundaries.
    fn big_file() -> (Vec<u8>, usize) {
        let mut out = Vec::new();
        let mut n = 0;
        while out.len() < PIECE * 5 {
            if n % 7 == 0 {
                // A long quoted field full of newlines and escaped quotes.
                out.extend_from_slice(b"1,\"");
                for _ in 0..(n % 5000) {
                    out.extend_from_slice(b"x\n\"\",");
                }
                out.extend_from_slice(b"\"\n");
            } else {
                out.extend_from_slice(format!("{n},plain,{}\n", n * 3).as_bytes());
            }
            n += 1;
        }
        (out, n)
    }

    #[test]
    fn parallel_index_matches_sequential_across_piece_boundaries() {
        let (bytes, n) = big_file();
        let par = index_rows(&bytes, 0, COMMA);
        assert_eq!(par.len(), n);
        assert_eq!(par, index_rows_sequential(&bytes, 0, COMMA));
    }

    #[test]
    fn piece_starting_inside_a_huge_quoted_field_is_resolved() {
        // One quoted field spanning several pieces, with no quotes in the
        // middle pieces at all.
        let mut bytes = b"a\n\"".to_vec();
        bytes.extend(std::iter::repeat_n(b"line\n".as_slice(), PIECE).flatten());
        bytes.extend_from_slice(b"\"\nlast\n");
        let rows = index_rows(&bytes, 0, COMMA);
        assert_eq!(rows.len(), 3, "a, the giant field, last");
        assert_eq!(rows, index_rows_sequential(&bytes, 0, COMMA));
    }
}
