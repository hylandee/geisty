//! Formulas in documents: entering, recalculating, writing.

use std::fmt::Write as _;

use super::tests::doc;
use super::*;

/// Every cell as shown.
fn shown(d: &Document) -> Vec<Vec<String>> {
    let size = d.size();
    (0..size.rows)
        .map(|r| {
            (0..size.cols)
                .map(|c| {
                    let mut s = String::new();
                    d.write_cell(Row(r), Col(c), &mut s);
                    s
                })
                .collect()
        })
        .collect()
}

fn cell(d: &Document, r: u32, c: u32) -> String {
    let mut s = String::new();
    d.write_cell(Row(r), Col(c), &mut s);
    s
}

fn typed(d: &Document, r: u32, c: u32) -> String {
    let mut s = String::new();
    d.cell_text(Row(r), Col(c), &mut s);
    s
}

fn people() -> Document {
    let mut d = doc("name,price,qty\na,2,3\nb,10,\nc,0.5,4\n");
    d.set_header(true);
    d
}

#[test]
fn a_cell_formula_shows_its_value_and_edits_as_typed() {
    let mut d = people();
    d.set_cell(Row(4), Col(1), "=sum(price)");
    assert_eq!(cell(&d, 4, 1), PENDING, "until recalculated");
    d.recalc_now();
    assert_eq!(cell(&d, 4, 1), "12.5");
    assert_eq!(typed(&d, 4, 1), "=sum(price)");
    d.set_cell(Row(1), Col(1), "4");
    d.recalc_now();
    assert_eq!(cell(&d, 4, 1), "14.5", "follows its inputs");
    d.undo();
    d.recalc_now();
    assert_eq!(cell(&d, 4, 1), "12.5");
}

#[test]
fn references_follow_rows_moved_after_the_formula_was_typed() {
    let mut d = people();
    d.set_cell(Row(1), Col(3), "=B2 * C2");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 3), "6");
    d.insert_rows(Row(0), &vec![vec!["new".to_owned()]]);
    d.recalc_now();
    assert_eq!(typed(&d, 2, 3), "=B3 * C3");
    assert_eq!(cell(&d, 2, 3), "6");
    d.delete_rows(2..3);
    d.recalc_now();
    assert_eq!(d.size().rows, 4, "the formula's row went with it");
}

#[test]
fn a_reference_to_a_deleted_row_is_a_ref_error() {
    let mut d = people();
    d.set_cell(Row(4), Col(0), "=B2 + 1");
    d.delete_rows(1..2);
    d.recalc_now();
    assert_eq!(cell(&d, 3, 0), "#REF");
    assert_eq!(typed(&d, 3, 0), "=#REF + 1");
}

#[test]
fn text_that_looks_like_a_formula_stays_text_behind_a_quote() {
    let mut d = people();
    d.set_cell(Row(1), Col(0), "'=not a formula");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 0), "=not a formula");
    assert_eq!(
        typed(&d, 1, 0),
        "'=not a formula",
        "typing it back keeps it text"
    );
    let mut d = doc("=x,'y\n");
    assert_eq!(typed(&d, 0, 0), "'=x", "file text too");
    assert_eq!(typed(&d, 0, 1), "''y");
    d.set_cell(Row(0), Col(0), "'=x");
    assert!(!d.is_modified(), "the same text, so no change");
}

#[test]
fn bad_formulas_say_why() {
    let mut d = people();
    d.set_cell(Row(1), Col(0), "=1 +");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 0), "#SYNTAX");
    assert_eq!(typed(&d, 1, 0), "=1 +");
    assert_eq!(
        d.formula_error(Row(1), Col(0)).as_deref(),
        Some("unexpected end of formula (at character 4)")
    );
    d.set_cell(Row(1), Col(1), "=1/0");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 1), "#DIV/0");
}

#[test]
fn cycles_are_errors_not_hangs() {
    let mut d = people();
    d.set_cell(Row(1), Col(3), "=D3 + 1");
    d.set_cell(Row(2), Col(3), "=D2 + 1");
    d.set_cell(Row(3), Col(3), "=D2 * 0");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 3), "#CYCLE");
    assert_eq!(cell(&d, 2, 3), "#CYCLE");
    assert_eq!(cell(&d, 3, 3), "#CYCLE", "downstream of a cycle");
    d.set_cell(Row(2), Col(3), "5");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 3), "6");
    assert_eq!(cell(&d, 3, 3), "0");
}

#[test]
fn a_column_formula_fills_its_column_below_the_header() {
    let mut d = people();
    let col = d
        .set_column_formula("total", "price * qty", Cursor::default())
        .expect("sets");
    assert_eq!(col, Col(3), "a new column at the end");
    d.recalc_now();
    assert_eq!(
        shown(&d),
        [
            ["name", "price", "qty", "total"],
            ["a", "2", "3", "6"],
            ["b", "10", "", "0"],
            ["c", "0.5", "4", "2"],
        ]
    );
    assert_eq!(d.column_formula(Col(3)).as_deref(), Some("price * qty"));
    assert!(d.is_computed(Row(1), Col(3)));
    assert!(!d.is_computed(Row(0), Col(3)), "the header is its name");
    d.set_cell(Row(1), Col(3), "99");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 3), "6", "computed cells can't be typed over");
    d.set_cell(Row(2), Col(2), "1");
    d.recalc_now();
    assert_eq!(cell(&d, 2, 3), "10");
    d.undo();
    d.undo();
    d.recalc_now();
    assert_eq!(d.size().cols, 3, "undo removes the column it made");
}

#[test]
fn a_column_formula_over_an_existing_column_hides_and_restores_it() {
    let mut d = people();
    d.set_column_formula("qty", "price * 10", Cursor::default())
        .expect("sets");
    d.recalc_now();
    assert_eq!(cell(&d, 2, 2), "100");
    d.remove_column_formula("qty", Cursor::default())
        .expect("removes");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 2), "3");
    assert_eq!(cell(&d, 2, 2), "", "back to what it held");
    assert!(
        d.remove_column_formula("qty", Cursor::default()).is_err(),
        "no formula now"
    );
}

#[test]
fn column_formulas_need_names_without_a_header() {
    let mut d = doc("1,2\n3,4\n");
    assert!(
        d.set_column_formula("total", "A * 2", Cursor::default())
            .is_err()
    );
    d.set_column_formula("C", "A * B", Cursor::default())
        .expect("by letter");
    d.recalc_now();
    assert_eq!(shown(&d), [["1", "2", "2"], ["3", "4", "12"]]);
    assert!(
        d.set_column_formula("C", "A *", Cursor::default()).is_err(),
        "a formula that doesn't parse isn't set"
    );
}

#[test]
fn column_formulas_can_read_other_formula_columns_and_totals() {
    let mut d = people();
    d.set_column_formula("total", "price * qty", Cursor::default())
        .expect("sets");
    d.set_column_formula(
        "share",
        "round(total / sum(total) * 100)",
        Cursor::default(),
    )
    .expect("sets");
    d.set_cell(Row(4), Col(0), "=sum(total)");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 4), "75");
    assert_eq!(cell(&d, 3, 4), "25");
    assert_eq!(cell(&d, 4, 0), "8");
    d.set_cell(Row(1), Col(2), "1");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 4), "50", "every row's share changed");
    assert_eq!(cell(&d, 4, 0), "4");
}

#[test]
fn a_column_formula_reaching_its_own_column_is_a_cycle() {
    let mut d = people();
    d.set_column_formula("qty", "qty + 1", Cursor::default())
        .expect("sets");
    d.recalc_now();
    assert_eq!(cell(&d, 1, 2), "#CYCLE");
}

#[test]
fn formulas_are_written_as_values() {
    let mut d = people();
    d.set_column_formula("total", "price * qty", Cursor::default())
        .expect("sets");
    d.set_cell(Row(4), Col(1), "=sum(price)");
    d.recalc_now();
    let mut out = Vec::new();
    let report = d.snapshot().write_csv(&mut out).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        "name,price,qty,total\na,2,3,6\nb,10,,0\nc,0.5,4,2\n,12.5,,0\n"
    );
    assert_eq!(report.formulas, 2);
}

#[test]
fn chunks_recompute_only_where_inputs_changed() {
    let mut text = String::from("x\n");
    for i in 0..10_000 {
        let _ = writeln!(text, "{i}");
    }
    let mut d = doc(&text);
    d.set_header(true);
    d.set_column_formula("y", "x * 2", Cursor::default())
        .expect("sets");
    d.set_cell(Row(0), Col(2), "=sum(y)");
    d.recalc_now();
    assert_eq!(cell(&d, 9000, 1), "17998");
    assert_eq!(cell(&d, 0, 2), "99990000");
    d.set_cell(Row(9000), Col(0), "0.5");
    d.recalc_now();
    assert_eq!(cell(&d, 9000, 1), "1");
    assert_eq!(cell(&d, 8999, 1), "17996");
    assert_eq!(cell(&d, 0, 2), "99972003");
    d.insert_rows(Row(5), &vec![vec!["7".to_owned()]]);
    d.recalc_now();
    assert_eq!(cell(&d, 5, 1), "14", "new rows are computed");
    assert_eq!(cell(&d, 0, 2), "99972017");
}

#[test]
fn ranges_fold_past_the_header_and_around_edits() {
    let mut text = String::from("v\n");
    for _ in 0..60_000 {
        text.push_str("1\n");
    }
    let mut d = doc(&text);
    d.set_header(true);
    d.set_cell(Row(30_000), Col(0), "x");
    d.set_cell(Row(40_000), Col(0), "3");
    d.set_cell(Row(0), Col(1), "=sum(A1:A60001)");
    d.set_cell(Row(1), Col(1), "=count(A1:A60001)");
    d.recalc_now();
    assert_eq!(cell(&d, 0, 1), "60001");
    assert_eq!(cell(&d, 1, 1), "60001", "the header and the text count");
}

/// A tiny deterministic generator for the property test.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        u32::try_from((self.0 >> 33) % u64::from(n)).expect("below n")
    }
}

#[test]
fn incremental_recalculation_matches_recalculating_everything() {
    const VALUES: [&str; 12] = [
        "1",
        "2.5",
        "-4",
        "",
        "text",
        "=a * 2",
        "=sum(A2:B6)",
        "=B3 + C2",
        "=count(c)",
        "=if(A2 > 1, b, \"no\")",
        "=E2 + 1",
        "=avg(b) .. \"!\"",
    ];
    for seed in 0..40 {
        let mut rng = Lcg(seed);
        let mut d = doc("a,b,c,d,e\n1,2,3,4,5\n6,7,8,9,10\n11,12,13,14,15\n");
        d.set_header(true);
        for _ in 0..30 {
            let rows = d.size().rows;
            match rng.next(10) {
                0 => d.insert_rows(Row(1 + rng.next(rows)), &vec![vec!["3".to_owned()]]),
                1 if rows > 2 => d.delete_rows(1 + rng.next(rows - 1)..2 + rng.next(rows - 1)),
                2 => {
                    let names = ["c", "d", "e"];
                    let sources = ["a + b", "b * 2", "sum(a) - a", "e + 1", "d .. a"];
                    let _ = d.set_column_formula(
                        names[rng.next(3) as usize],
                        sources[rng.next(5) as usize],
                        Cursor::default(),
                    );
                }
                3 => {
                    let _ = d.remove_column_formula(
                        ["c", "d", "e"][rng.next(3) as usize],
                        Cursor::default(),
                    );
                }
                4 => {
                    d.undo();
                }
                _ => d.set_cell(
                    Row(1 + rng.next(rows + 1)),
                    Col(rng.next(5)),
                    VALUES[rng.next(12) as usize],
                ),
            }
            if rng.next(3) == 0 {
                d.recalc_now();
            }
        }
        d.recalc_now();
        let incremental = shown(&d);
        d.results = Results::default();
        d.dirty.all = true;
        d.recalc_now();
        assert_eq!(incremental, shown(&d), "seed {seed}");
    }
}
