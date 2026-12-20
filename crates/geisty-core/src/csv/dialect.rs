//! Detecting a CSV's dialect from a sample of its first bytes: delimiter,
//! line endings, encoding, byte-order mark and header row.

use super::CsvError;
use super::index::{Syntax, index_rows_sequential};
use super::row::{FieldSpan, looks_numeric, split_fields, trim_terminator};

/// How many bytes from the start of the file are examined.
const SAMPLE: usize = 1 << 20;
/// How many rows of the sample are compared.
const SAMPLE_ROWS: usize = 200;

/// Everything needed to read (and later write back) a CSV exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dialect {
    /// Field separator.
    pub delimiter: u8,
    /// Quote character.
    pub quote: u8,
    /// Line ending.
    pub terminator: Terminator,
    /// Text encoding.
    pub encoding: Encoding,
    /// Byte-order mark at the start of the file.
    pub bom: Bom,
    /// Whether the first row names the columns.
    pub header: HeaderRow,
}

/// A CSV's line ending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminator {
    /// `\n`
    Lf,
    /// `\r\n`
    CrLf,
    /// `\r` (classic Mac OS).
    Cr,
}

impl Terminator {
    /// The byte that ends a row.
    pub(crate) fn newline(self) -> u8 {
        match self {
            Self::Lf | Self::CrLf => b'\n',
            Self::Cr => b'\r',
        }
    }

    /// The line ending's bytes, for writing rows.
    pub(crate) fn bytes(self) -> &'static [u8] {
        match self {
            Self::Lf => b"\n",
            Self::CrLf => b"\r\n",
            Self::Cr => b"\r",
        }
    }
}

/// A CSV's text encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 (including plain ASCII).
    Utf8,
    /// Windows-1252, the usual encoding of non-UTF-8 CSVs from Excel. Every
    /// byte sequence is valid in it.
    Windows1252,
}

/// A byte-order mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bom {
    /// No byte-order mark.
    None,
    /// The UTF-8 byte-order mark `EF BB BF`.
    Utf8,
}

impl Bom {
    /// Length of the mark in bytes.
    pub(crate) fn len(self) -> usize {
        match self {
            Self::None => 0,
            Self::Utf8 => 3,
        }
    }
}

/// Whether a sheet's first row is a header naming its columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderRow {
    /// The first row names the columns.
    Present,
    /// The first row is data.
    Absent,
}

impl Default for Dialect {
    /// A comma-separated, UTF-8, LF file with a header: what new files get.
    fn default() -> Self {
        Self {
            delimiter: b',',
            quote: b'"',
            terminator: Terminator::Lf,
            encoding: Encoding::Utf8,
            bom: Bom::None,
            header: HeaderRow::Present,
        }
    }
}

/// Overrides for detection, from the file name or the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DialectHint {
    /// Use this delimiter instead of detecting one.
    pub delimiter: Option<u8>,
}

impl DialectHint {
    /// The hint implied by a file extension: `.tsv` and `.tab` are tab-separated.
    pub fn from_extension(ext: &str) -> Self {
        let tab = ext.eq_ignore_ascii_case("tsv") || ext.eq_ignore_ascii_case("tab");
        Self {
            delimiter: tab.then_some(b'\t'),
        }
    }
}

/// Detects the dialect of `bytes` from its first megabyte.
pub(crate) fn sniff(bytes: &[u8], hint: DialectHint) -> Result<Dialect, CsvError> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(CsvError::Unsupported("UTF-16 text"));
    }
    let bom = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Bom::Utf8
    } else {
        Bom::None
    };
    let first = bom.len();
    let truncated = bytes.len() > SAMPLE;
    let sample = &bytes[..bytes.len().min(SAMPLE)];
    let body = &sample[first..];

    let encoding = match std::str::from_utf8(body) {
        Ok(_) => Encoding::Utf8,
        // A multi-byte character cut off by the end of the sample is fine.
        Err(e) if truncated && e.error_len().is_none() => Encoding::Utf8,
        Err(_) => Encoding::Windows1252,
    };
    let terminator = detect_terminator(body);
    let quote = b'"';
    let newline = terminator.newline();
    let delimiter = hint
        .delimiter
        .unwrap_or_else(|| detect_delimiter(sample, first, quote, newline, truncated));

    let syntax = Syntax {
        delimiter,
        quote,
        newline,
    };
    let rows = sample_rows(sample, first, syntax, truncated);
    let header = if has_header(&rows) {
        HeaderRow::Present
    } else {
        HeaderRow::Absent
    };
    Ok(Dialect {
        delimiter,
        quote,
        terminator,
        encoding,
        bom,
        header,
    })
}

fn detect_terminator(body: &[u8]) -> Terminator {
    let lf = memchr::memchr_iter(b'\n', body).count();
    let crlf = memchr::memmem::find_iter(body, b"\r\n").count();
    let cr = memchr::memchr_iter(b'\r', body).count();
    if lf == 0 && cr > 0 {
        Terminator::Cr
    } else if crlf > 0 && crlf * 2 >= lf {
        Terminator::CrLf
    } else {
        Terminator::Lf
    }
}

/// Picks the candidate delimiter that splits the sample's rows into the most
/// consistent number of fields (at least two). Ties go to the earlier
/// candidate; with no clear winner the answer is a comma.
fn detect_delimiter(sample: &[u8], first: usize, quote: u8, newline: u8, truncated: bool) -> u8 {
    const CANDIDATES: [u8; 4] = [b',', b'\t', b';', b'|'];
    let mut best = (0.0, b',');
    for delimiter in CANDIDATES {
        let syntax = Syntax {
            delimiter,
            quote,
            newline,
        };
        let rows = sample_rows(sample, first, syntax, truncated);
        let score = consistency(rows.iter().map(Vec::len));
        if score > best.0 {
            best = (score, delimiter);
        }
    }
    best.1
}

/// The share of rows having the most common field count, or 0 when that
/// count is below 2 (a delimiter that never splits says nothing).
fn consistency(counts: impl Iterator<Item = usize>) -> f64 {
    let counts: Vec<usize> = counts.collect();
    let Some(&max) = counts.iter().max() else {
        return 0.0;
    };
    let mut freq = vec![0_u32; max + 1];
    for &c in &counts {
        freq[c] += 1;
    }
    let (mode, &n) = freq
        .iter()
        .enumerate()
        .max_by_key(|&(c, &n)| (n, c))
        .expect("freq has max + 1 >= 1 entries");
    if mode < 2 {
        return 0.0;
    }
    f64::from(n) / f64::from(u32::try_from(counts.len()).unwrap_or(u32::MAX))
}

/// Splits the first rows of the sample into raw field bytes (with outer quotes
/// stripped). A row cut off by the end of the sample is left out.
fn sample_rows(sample: &[u8], first: usize, syntax: Syntax, truncated: bool) -> Vec<Vec<&[u8]>> {
    let starts = index_rows_sequential(sample, first, syntax);
    let complete = if truncated {
        starts.len().saturating_sub(1)
    } else {
        starts.len()
    };
    let mut spans: Vec<FieldSpan> = Vec::new();
    (0..complete.min(SAMPLE_ROWS))
        .map(|i| {
            let start = to_usize(starts[i]);
            let end = starts.get(i + 1).map_or(sample.len(), |&e| to_usize(e));
            let row = trim_terminator(&sample[start..end], syntax.newline);
            split_fields(row, syntax.delimiter, syntax.quote, &mut spans);
            spans
                .iter()
                .map(|f| {
                    let raw = &row[f.start..f.end];
                    if f.quoted {
                        let inner = &raw[1..];
                        inner.strip_suffix(&[syntax.quote]).unwrap_or(inner)
                    } else {
                        raw
                    }
                })
                .collect()
        })
        .collect()
}

pub(crate) fn to_usize(offset: u64) -> usize {
    usize::try_from(offset).expect("file offsets fit in usize on 64-bit macOS")
}

/// Whether the first row looks like column names rather than data.
///
/// Each column votes: a text name above mostly numeric data says "header", a
/// number above numeric data says "data", and a name whose length differs
/// from a column of fixed-length codes says "header". With no votes either
/// way, a first row of distinct, non-empty, non-numeric names is a header:
/// CSVs that programmers handle almost always have one.
fn has_header(rows: &[Vec<&[u8]>]) -> bool {
    let Some((header, data)) = rows.split_first() else {
        return false;
    };
    if data.is_empty() {
        return false;
    }
    let mut votes = 0_i32;
    for (c, name) in header.iter().enumerate() {
        if name.is_empty() {
            continue;
        }
        let values: Vec<&[u8]> = data
            .iter()
            .filter_map(|r| r.get(c).copied())
            .filter(|v| !v.is_empty())
            .collect();
        if values.is_empty() {
            continue;
        }
        let numeric = values.iter().filter(|v| looks_numeric(v)).count();
        let name_numeric = looks_numeric(name);
        if numeric * 5 >= values.len() * 4 {
            votes += if name_numeric { -1 } else { 1 };
        } else if numeric * 5 <= values.len() && !name_numeric && values.len() >= 2 {
            let len = values[0].len();
            if values.iter().all(|v| v.len() == len) && name.len() != len {
                votes += 1;
            }
        }
    }
    match votes {
        1.. => true,
        ..0 => false,
        0 => {
            let mut names: Vec<&[u8]> = header.clone();
            names.sort_unstable();
            names.dedup();
            names.len() == header.len() && header.iter().all(|n| !n.is_empty() && !looks_numeric(n))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialect(text: &str) -> Dialect {
        sniff(text.as_bytes(), DialectHint::default()).expect("sniffable")
    }

    #[test]
    fn detects_common_delimiters() {
        assert_eq!(dialect("a,b,c\n1,2,3\n").delimiter, b',');
        assert_eq!(dialect("a\tb\tc\n1\t2\t3\n").delimiter, b'\t');
        assert_eq!(dialect("a;b;c\n1;2;3\n").delimiter, b';');
        assert_eq!(dialect("a|b\n1|2\n").delimiter, b'|');
    }

    #[test]
    fn semicolon_files_with_decimal_commas() {
        let d = dialect("name;price;qty\nfoo;1,5;3\nbar;2,25;4\n");
        assert_eq!(d.delimiter, b';');
    }

    #[test]
    fn commas_inside_quotes_do_not_confuse_detection() {
        let d = dialect("a\tb\n\"x, y, z\"\t1\n\"p, q\"\t2\n");
        assert_eq!(d.delimiter, b'\t');
    }

    #[test]
    fn single_column_defaults_to_comma() {
        assert_eq!(dialect("one\ntwo\nthree\n").delimiter, b',');
    }

    #[test]
    fn hint_overrides_detection() {
        let d = sniff(
            b"a,b\n1,2\n",
            DialectHint {
                delimiter: Some(b';'),
            },
        )
        .expect("ok");
        assert_eq!(d.delimiter, b';');
        assert_eq!(DialectHint::from_extension("TSV").delimiter, Some(b'\t'));
        assert_eq!(DialectHint::from_extension("csv").delimiter, None);
    }

    #[test]
    fn detects_line_endings() {
        assert_eq!(dialect("a,b\n1,2\n").terminator, Terminator::Lf);
        assert_eq!(dialect("a,b\r\n1,2\r\n").terminator, Terminator::CrLf);
        assert_eq!(dialect("a,b\r1,2\r").terminator, Terminator::Cr);
    }

    #[test]
    fn detects_bom_and_encoding() {
        let d = sniff(b"\xEF\xBB\xBFa,b\n1,2\n", DialectHint::default()).expect("ok");
        assert_eq!((d.bom, d.encoding), (Bom::Utf8, Encoding::Utf8));
        let d = sniff(b"name\ncaf\xE9\n", DialectHint::default()).expect("ok");
        assert_eq!(d.encoding, Encoding::Windows1252);
        assert_eq!(dialect("name\ncafé\n").encoding, Encoding::Utf8);
    }

    #[test]
    fn utf16_is_reported_as_unsupported() {
        assert!(matches!(
            sniff(b"\xFF\xFEa\0", DialectHint::default()),
            Err(CsvError::Unsupported(_))
        ));
    }

    #[test]
    fn header_above_numbers() {
        assert_eq!(
            dialect("id,price\n1,2.5\n2,3.5\n").header,
            HeaderRow::Present
        );
        assert_eq!(dialect("1,2.5\n2,3.5\n3,4.5\n").header, HeaderRow::Absent);
    }

    #[test]
    fn header_above_text() {
        assert_eq!(
            dialect("name,city\nbob,paris\nann,rome\n").header,
            HeaderRow::Present
        );
        assert_eq!(
            dialect("code,city\nAB12,paris\nCD34,rome\n").header,
            HeaderRow::Present
        );
        // A repeated value in the first row is data, not names.
        assert_eq!(dialect("x,x\nbob,paris\n").header, HeaderRow::Absent);
    }

    #[test]
    fn a_single_row_is_data() {
        assert_eq!(dialect("name,city\n").header, HeaderRow::Absent);
    }
}
