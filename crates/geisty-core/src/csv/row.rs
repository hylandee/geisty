//! Splitting one row into fields, and decoding a field's text.
//!
//! Only rows that are read (in practice, the ones on screen) are split, so
//! this is never a bulk pass over the file.

use memchr::memchr;

use super::dialect::Encoding;

/// Where one field sits in its row's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FieldSpan {
    /// Offset of the field's first byte (its opening quote, if quoted).
    pub(crate) start: usize,
    /// Offset just past the field's last byte.
    pub(crate) end: usize,
    /// Whether the field starts with a quote.
    pub(crate) quoted: bool,
}

impl FieldSpan {
    /// Whether the field's text is empty: no bytes, or just `""`.
    pub(crate) fn is_empty(self) -> bool {
        self.end - self.start == if self.quoted { 2 } else { 0 }
    }
}

/// Strips the row terminator from a row's raw bytes: the newline byte and a
/// `\r` before it. A row ending inside an unterminated quote keeps its bytes.
pub(crate) fn trim_terminator(row: &[u8], newline: u8) -> &[u8] {
    let row = row.strip_suffix(&[newline]).unwrap_or(row);
    if newline == b'\n' {
        row.strip_suffix(b"\r").unwrap_or(row)
    } else {
        row
    }
}

/// Splits `row` (without its terminator) into fields, replacing the contents
/// of `out`. An empty row has one empty field.
pub(crate) fn split_fields(row: &[u8], delimiter: u8, quote: u8, out: &mut Vec<FieldSpan>) {
    out.clear();
    let mut pos = 0;
    loop {
        let start = pos;
        let quoted = row.get(pos) == Some(&quote);
        let mut search_from = pos;
        if quoted {
            // Skip to the closing quote, stepping over `""`.
            let mut i = pos + 1;
            search_from = row.len();
            while let Some(q) = memchr(quote, &row[i..]) {
                let q = i + q;
                if row.get(q + 1) == Some(&quote) {
                    i = q + 2;
                } else {
                    search_from = q + 1;
                    break;
                }
            }
        }
        let end = memchr(delimiter, &row[search_from..]).map_or(row.len(), |i| search_from + i);
        out.push(FieldSpan { start, end, quoted });
        if end == row.len() {
            return;
        }
        pos = end + 1;
    }
}

/// Appends the text of `field` to `out`, unquoting and decoding it.
/// Allocates only if the bytes are invalid UTF-8.
pub(crate) fn write_field(
    row: &[u8],
    field: FieldSpan,
    quote: u8,
    encoding: Encoding,
    out: &mut String,
) {
    let raw = &row[field.start..field.end];
    if !field.quoted {
        decode(raw, encoding, out);
        return;
    }
    // Inside quotes `""` is one quote; the closing quote is dropped and any
    // text after it is kept.
    let mut rest = &raw[1..];
    while let Some(q) = memchr(quote, rest) {
        decode(&rest[..q], encoding, out);
        if rest.get(q + 1) == Some(&quote) {
            out.push(char::from(quote));
            rest = &rest[q + 2..];
        } else {
            rest = &rest[q + 1..];
        }
    }
    decode(rest, encoding, out);
}

/// Decodes bytes in `encoding`, replacing invalid UTF-8 with U+FFFD.
pub(crate) fn decode(bytes: &[u8], encoding: Encoding, out: &mut String) {
    match encoding {
        Encoding::Utf8 => match std::str::from_utf8(bytes) {
            Ok(s) => out.push_str(s),
            Err(_) => out.push_str(&String::from_utf8_lossy(bytes)),
        },
        Encoding::Windows1252 => out.extend(bytes.iter().map(|&b| windows_1252(b))),
    }
}

/// Windows-1252 differs from Latin-1 only in 0x80..=0x9F.
fn windows_1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9F => HIGH[usize::from(b - 0x80)],
        _ => char::from(b),
    }
}

/// Whether `bytes` read as a number: optional sign, digits with at most one
/// decimal point, optional exponent. Surrounding spaces are allowed.
pub(crate) fn looks_numeric(bytes: &[u8]) -> bool {
    let b = bytes.trim_ascii();
    let b = b
        .strip_prefix(b"-")
        .or_else(|| b.strip_prefix(b"+"))
        .unwrap_or(b);
    let (mantissa, exponent) = match b.iter().position(|&c| c == b'e' || c == b'E') {
        Some(i) => (&b[..i], Some(&b[i + 1..])),
        None => (b, None),
    };
    let mut digits = 0;
    let mut dots = 0;
    for &c in mantissa {
        match c {
            b'0'..=b'9' => digits += 1,
            b'.' => dots += 1,
            _ => return false,
        }
    }
    if digits == 0 || dots > 1 {
        return false;
    }
    exponent.is_none_or(|e| {
        let e = e
            .strip_prefix(b"-")
            .or_else(|| e.strip_prefix(b"+"))
            .unwrap_or(e);
        !e.is_empty() && e.iter().all(u8::is_ascii_digit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(row: &str) -> Vec<String> {
        let mut spans = Vec::new();
        split_fields(row.as_bytes(), b',', b'"', &mut spans);
        spans
            .iter()
            .map(|&f| {
                let mut s = String::new();
                write_field(row.as_bytes(), f, b'"', Encoding::Utf8, &mut s);
                s
            })
            .collect()
    }

    #[test]
    fn splits_plain_fields() {
        assert_eq!(fields("a,bb,,c"), ["a", "bb", "", "c"]);
        assert_eq!(fields(""), [""]);
        assert_eq!(fields("a,"), ["a", ""]);
    }

    #[test]
    fn unquotes_quoted_fields() {
        assert_eq!(fields("\"a,b\",c"), ["a,b", "c"]);
        assert_eq!(fields("\"say \"\"hi\"\"\",x"), ["say \"hi\"", "x"]);
        assert_eq!(fields("\"line\nbreak\""), ["line\nbreak"]);
        assert_eq!(fields("\"\""), [""]);
    }

    #[test]
    fn lenient_quoting() {
        assert_eq!(
            fields("5\" pipe,x"),
            ["5\" pipe", "x"],
            "literal quote mid-field"
        );
        assert_eq!(fields("\"a\"b,c"), ["ab", "c"], "text after closing quote");
        assert_eq!(fields("\"open,x"), ["open,x"], "unterminated quote");
    }

    #[test]
    fn empty_fields_are_detected_from_spans() {
        let mut spans = Vec::new();
        split_fields(b"a,,\"\",\"x\"", b',', b'"', &mut spans);
        let empty: Vec<bool> = spans.iter().map(|f| f.is_empty()).collect();
        assert_eq!(empty, [false, true, true, false]);
    }

    #[test]
    fn trims_lf_crlf_and_cr_terminators() {
        assert_eq!(trim_terminator(b"a,b\r\n", b'\n'), b"a,b");
        assert_eq!(trim_terminator(b"a,b\n", b'\n'), b"a,b");
        assert_eq!(trim_terminator(b"a,b", b'\n'), b"a,b");
        assert_eq!(trim_terminator(b"a,b\r", b'\r'), b"a,b");
    }

    #[test]
    fn decodes_invalid_utf8_and_windows_1252() {
        let mut s = String::new();
        decode(b"caf\xE9", Encoding::Utf8, &mut s);
        assert_eq!(s, "caf\u{FFFD}");
        s.clear();
        decode(b"caf\xE9 \x80", Encoding::Windows1252, &mut s);
        assert_eq!(s, "café €");
    }

    #[test]
    fn numeric_detection() {
        for yes in ["1", "-2.5", "+3", ".5", "5.", "1e9", "2.5E-3", " 42 "] {
            assert!(looks_numeric(yes.as_bytes()), "{yes}");
        }
        for no in [
            "", "-", ".", "1.2.3", "1e", "e5", "abc", "12a", "1,000", "0x1F",
        ] {
            assert!(!looks_numeric(no.as_bytes()), "{no}");
        }
    }
}
