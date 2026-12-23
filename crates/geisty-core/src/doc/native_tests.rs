//! Documents saved as `.geisty` and opened again.

use std::fmt::Write as _;
use std::io::Cursor as Buf;

use super::tests::doc;
use super::*;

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

fn typed(d: &Document) -> Block {
    let size = d.size();
    d.block(0..size.rows, 0..size.cols)
}

/// Saves `d` as `.geisty` in memory and opens it again, recalculated.
fn reopen(d: &Document) -> Document {
    let mut out = Buf::new(Vec::new());
    d.snapshot()
        .with_cursor(Cursor::new(2, 1))
        .write_geisty(&mut out)
        .expect("writes");
    let sheet = StoredSheet::from_bytes(out.into_inner()).expect("opens");
    assert_eq!(sheet.cursor(), (2, 1));
    let mut d = Document::from_stored(&Arc::new(sheet));
    d.recalc_now();
    d
}

fn csv(d: &Document) -> String {
    let mut out = Vec::new();
    d.snapshot().write_csv(&mut out).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

#[test]
fn cells_formulas_and_header_come_back() {
    let mut d = doc("name,price,qty\na,1250.50,3\nb,2,\n\"multi\nline\",007,1\n");
    d.set_header(true);
    d.set_column_formula("total", "price * qty", Cursor::default())
        .expect("sets");
    d.set_cell(Row(4), Col(1), "=sum(price)");
    d.set_cell(Row(4), Col(0), "'=not a formula");
    d.recalc_now();
    let back = reopen(&d);
    assert!(back.header());
    assert_eq!(typed(&back), typed(&d), "typed forms, formulas included");
    assert_eq!(shown(&back), shown(&d), "values");
    assert_eq!(back.column_formula(Col(3)).as_deref(), Some("price * qty"));
    assert!(!back.is_modified());
}

#[test]
fn edits_and_csv_export_work_on_a_reopened_sheet() {
    let mut d = doc("a,b\n1,x\n2,y\n");
    d.set_cell(Row(1), Col(1), "=A2 + A3");
    let mut back = reopen(&d);
    assert_eq!(csv(&back), "a,b\n1,3\n2,y\n");
    back.set_cell(Row(2), Col(1), "z, with comma");
    back.delete_rows(0..1);
    back.recalc_now();
    assert_eq!(csv(&back), "1,3\n2,\"z, with comma\"\n");
    back.undo();
    back.undo();
    back.recalc_now();
    assert_eq!(csv(&back), "a,b\n1,3\n2,y\n");
}

#[test]
fn a_big_sheet_round_trips_with_motion_shortcuts() {
    let mut text = String::from("n,sparse\n");
    for i in 0..10_000 {
        let s = if i == 9_000 { "x" } else { "" };
        let _ = writeln!(text, "{i},{s}");
    }
    let mut d = doc(&text);
    d.set_header(true);
    d.set_cell(Row(0), Col(2), "=sum(n)");
    let back = reopen(&d);
    let mut s = String::new();
    back.write_cell(Row(0), Col(2), &mut s);
    assert_eq!(s, "49995000");
    assert_eq!(
        back.same_emptiness_until(Row(4200), Col(1), Direction::Forward),
        Row(8191),
        "skips an empty chunk without reading it"
    );
    let expected = text
        .replacen("n,sparse\n", "n,sparse,49995000\n", 1)
        .replace('\n', ",\n")
        .replacen("49995000,\n", "49995000\n", 1);
    assert_eq!(csv(&back), expected, "rows written at the sheet's width");
}

fn geisty_bytes(d: &Document) -> Vec<u8> {
    let mut out = Buf::new(Vec::new());
    d.snapshot().write_geisty(&mut out).expect("writes");
    out.into_inner()
}

#[test]
fn saving_an_untouched_sheet_again_gives_the_same_bytes() {
    let mut text = String::from("a,b\n");
    for i in 0..9_000 {
        let _ = writeln!(text, "{i},x{i}");
    }
    let mut d = doc(&text);
    d.set_header(true);
    d.set_cell(Row(3), Col(1), "=A4 * 2");
    let first = geisty_bytes(&d);
    let back = Document::from_stored(&Arc::new(
        StoredSheet::from_bytes(first.clone()).expect("opens"),
    ));
    assert_eq!(
        geisty_bytes(&back),
        first,
        "chunks copied, formulas the same"
    );
    // An edit in the second chunk rewrites only that chunk; the rest still
    // reads back.
    let mut edited = back;
    edited.set_cell(Row(5000), Col(0), "edited");
    let again = reopen(&edited);
    let mut s = String::new();
    again.write_cell(Row(5000), Col(0), &mut s);
    assert_eq!(s, "edited");
    s.clear();
    again.write_cell(Row(8999), Col(1), &mut s);
    assert_eq!(s, "x8998");
}
