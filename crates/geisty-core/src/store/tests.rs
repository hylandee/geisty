use std::io::Cursor;

use super::*;
use crate::formula::write_number;

/// A sheet held as rows of texts.
struct Grid(Vec<Vec<String>>);

impl RowSource for Grid {
    type Scratch = ();

    fn rows(&self) -> u32 {
        u32::try_from(self.0.len()).expect("small")
    }

    fn cols(&self) -> u32 {
        self.0
            .iter()
            .map(|r| u32::try_from(r.len()).expect("small"))
            .max()
            .unwrap_or(0)
    }

    fn row(&self, row: u32, _: &[bool], (): &mut (), cell: &mut dyn FnMut(u32, Cell<'_>)) {
        for (c, text) in (0..).zip(&self.0[row as usize]) {
            cell(c, Cell::Text(text));
        }
    }
}

fn grid(rows: &[&[&str]]) -> Grid {
    Grid(
        rows.iter()
            .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
            .collect(),
    )
}

fn save(g: &Grid, extra: &Extra) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let n = write(g, extra, &mut out).expect("writes");
    let bytes = out.into_inner();
    assert_eq!(n, bytes.len() as u64);
    bytes
}

fn text(s: &StoredSheet, r: u32, c: u32) -> String {
    let mut out = String::new();
    s.write_text(r, c, &mut out);
    out
}

#[test]
fn every_cell_text_survives() {
    let cells: &[&[&str]] = &[
        &["name", "price", "note"],
        &["a", "1250.50", "007"],
        &["b", "-0", "line\nbreak"],
        &["", "1e3", "  spaced "],
        &["ünïcode ✓", "2", ""],
    ];
    let g = grid(cells);
    let s = StoredSheet::from_bytes(save(&g, &Extra::default())).expect("opens");
    assert_eq!((s.rows(), s.cols()), (5, 3));
    for (r, row) in (0..).zip(cells) {
        for (c, cell) in (0..).zip(row.iter()) {
            assert_eq!(text(&s, r, c), *cell, "({r}, {c})");
        }
    }
    assert_eq!(
        s.cell(4, 1),
        ValueRef::Number(2.0),
        "canonical numbers are numbers"
    );
    assert_eq!(
        s.cell(1, 1),
        ValueRef::Text("1250.50"),
        "others keep their text"
    );
    assert_eq!(s.cell(9, 0), ValueRef::Empty);
}

#[test]
fn formulas_and_view_are_kept() {
    let g = grid(&[&["a", "b"], &["1", ""]]);
    let extra = Extra {
        header: true,
        cursor: (1, 1),
        formulas: vec![StoredFormula {
            row: 1,
            col: 1,
            source: "A2 * 2".into(),
        }],
        col_formulas: vec![(0, "b + 1".into())],
    };
    let s = StoredSheet::from_bytes(save(&g, &extra)).expect("opens");
    assert!(s.header());
    assert_eq!(s.cursor(), (1, 1));
    assert_eq!(s.formulas(), extra.formulas.as_slice());
    assert_eq!(s.col_formulas(), extra.col_formulas.as_slice());
}

#[test]
fn many_rows_span_chunks_with_fills() {
    let n = CHUNK_ROWS * 2 + 10;
    let g = Grid(
        (0..n)
            .map(|i| {
                let sparse = if i == CHUNK_ROWS + 3 { "x" } else { "" };
                vec![i.to_string(), sparse.to_owned()]
            })
            .collect(),
    );
    let s = StoredSheet::from_bytes(save(&g, &Extra::default())).expect("opens");
    assert_eq!(s.fill(0, 0), Some(Fill::Full));
    assert_eq!(s.fill(0, 1), Some(Fill::Empty));
    assert_eq!(
        s.fill(u32::try_from(CHUNK_ROWS).expect("small"), 1),
        Some(Fill::Mixed)
    );
    let last = u32::try_from(n - 1).expect("small");
    assert_eq!(text(&s, last, 0), (n - 1).to_string());
    assert_eq!(
        text(&s, u32::try_from(CHUNK_ROWS + 3).expect("small"), 1),
        "x"
    );
    assert_eq!(s.damaged_chunks(), 0);
}

#[test]
fn bad_files_are_refused_or_contained() {
    assert!(matches!(
        StoredSheet::from_bytes(b"name,price\n".to_vec()),
        Err(StoreError::NotGeisty)
    ));
    let mut bytes = save(&grid(&[&["a"]]), &Extra::default());
    bytes[8] = 9;
    assert!(matches!(
        StoredSheet::from_bytes(bytes.clone()),
        Err(StoreError::TooNew(9))
    ));
    bytes[8] = 1;
    let truncated = bytes[..bytes.len() - 3].to_vec();
    assert!(matches!(
        StoredSheet::from_bytes(truncated),
        Err(StoreError::Damaged(_))
    ));
    // Corrupt the one data chunk: its cells read as empty, and it's counted.
    bytes[HEADER_LEN + TABLE_ENTRY * 4 + 2] ^= 0xFF;
    let s = StoredSheet::from_bytes(bytes).expect("the index is fine");
    assert_eq!(text(&s, 0, 0), "");
    assert_eq!(s.damaged_chunks(), 1);
}

/// The version 1 fixture's contents. Never change this or the fixture: a
/// later format must still read it. `GEISTY_WRITE_FIXTURES=1` recreates the
/// file (only for a new version's fixture, under a new name).
fn v1_fixture() -> (Grid, Extra) {
    let g = grid(&[
        &["name", "price", "note"],
        &["Zoë", "1250.50", "line\nbreak"],
        &["b", "2", ""],
    ]);
    let extra = Extra {
        header: true,
        cursor: (2, 1),
        formulas: vec![StoredFormula {
            row: 2,
            col: 2,
            source: "sum(price) .. \"!\"".into(),
        }],
        col_formulas: vec![(3, "price * 2".into())],
    };
    (g, extra)
}

#[test]
fn reads_the_checked_in_version_1_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1.geisty");
    let (g, extra) = v1_fixture();
    if std::env::var_os("GEISTY_WRITE_FIXTURES").is_some() && !path.exists() {
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("dir");
        std::fs::write(&path, save(&g, &extra)).expect("writes the fixture");
    }
    let s = StoredSheet::open(&path).expect("the version 1 fixture opens");
    assert_eq!((s.rows(), s.cols()), (3, 3));
    for (r, row) in (0..).zip(&g.0) {
        for (c, cell) in (0..).zip(row) {
            assert_eq!(&text(&s, r, c), cell);
        }
    }
    assert!(s.header());
    assert_eq!(s.cursor(), extra.cursor);
    assert_eq!(s.formulas(), extra.formulas.as_slice());
    assert_eq!(s.col_formulas(), extra.col_formulas.as_slice());
}

#[test]
fn the_quick_number_check_never_disagrees_with_formatting() {
    let mut cases: Vec<String> = [
        "0",
        "-0",
        "1",
        "-1",
        "10",
        "007",
        "1.5",
        "1.50",
        "0.5",
        ".5",
        "1.",
        "-0.25",
        "0.000001",
        "0.0000001",
        "123456789012345",
        "1234567890123456",
        "999999999999999",
        "1000000000000000",
        "0.1",
        "0.30000000000000004",
        "1e3",
        "+1",
        " 1",
        "12.345678901234",
        "1.23456789012345",
        "9.99999999999999",
        "0.000123",
        "100.25",
        "-999.5",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    // A deterministic spread of numbers: integers and decimals of all sizes.
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..20_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let digits = u32::try_from(x % 17).expect("small") + 1;
        let int = (x >> 8) % 10u64.pow(digits.min(15));
        let frac = (x >> 20) % 1000;
        cases.push(int.to_string());
        cases.push(format!("{int}.{frac}"));
        cases.push(format!("0.{:0>width$}", frac, width = (x % 9) as usize));
        cases.push(format!("-{int}.{frac}5"));
    }
    let mut out = String::new();
    for text in &cases {
        if write::plainly_canonical(text) {
            let ValueRef::Number(n) = ValueRef::from_cell_text(text) else {
                panic!("{text} is a number");
            };
            out.clear();
            write_number(n, &mut out);
            assert_eq!(&out, text, "the quick check accepted {text}");
        }
    }
}
