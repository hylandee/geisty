//! Times `.geisty` files on a big CSV: converting, opening, reading a cell,
//! a column formula, and saving again:
//! `cargo run --release -p geisty-core --example native -- in.csv out.geisty`.

use std::sync::Arc;
use std::time::Instant;

use geisty_core::csv::CsvTable;
use geisty_core::doc::{Document, FileId, find_history, keep_history, undo_file};
use geisty_core::store::StoredSheet;
use geisty_core::{CellSource, Col, Cursor, Row};

#[expect(clippy::print_stdout, reason = "an example reports on the terminal")]
#[expect(
    clippy::cast_precision_loss,
    reason = "byte counts shown in MB need no exactness"
)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        return Err("usage: native IN.csv OUT.geisty".into());
    };
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mut doc = Document::from_table(Arc::new(CsvTable::open(input.as_ref())?));
    doc.set_header(true);
    let t = Instant::now();
    let report = doc.snapshot().save(output.as_ref())?;
    let mb = report.bytes as f64 / 1e6;
    let csv_mb = std::fs::metadata(&input)?.len() as f64 / 1e6;
    println!(
        "CSV ({csv_mb:.0} MB) to .geisty ({mb:.0} MB): {:.0} ms",
        ms(t)
    );

    let t = Instant::now();
    let sheet = Arc::new(StoredSheet::open(output.as_ref())?);
    let mut doc = Document::from_stored(&sheet);
    println!(
        "opened .geisty in {:.1} ms ({} rows)",
        ms(t),
        doc.size().rows
    );
    let t = Instant::now();
    let mut s = String::new();
    doc.write_cell(Row(doc.size().rows / 2), Col(3), &mut s);
    println!("first cell from the middle ({s}): {:.2} ms", ms(t));
    let t = Instant::now();
    for r in 0..60 {
        for c in 0..doc.size().cols {
            s.clear();
            doc.write_cell(Row(doc.size().rows / 2 + r), Col(c), &mut s);
        }
    }
    println!("a screen of cells after that: {:.2} ms", ms(t));

    let again = format!("{output}.again.geisty");
    let resave = |doc: &Document, what: &str| -> Result<(), Box<dyn std::error::Error>> {
        let t = Instant::now();
        let report = doc.snapshot().save(again.as_ref())?;
        println!(
            "saved .geisty from .geisty, {what} ({:.0} MB): {:.0} ms",
            report.bytes as f64 / 1e6,
            ms(t)
        );
        Ok(())
    };
    resave(&doc, "untouched")?;
    doc.set_cell(Row(doc.size().rows / 3), Col(1), "9.99");
    resave(&doc, "one edit")?;

    doc.set_column_formula("total", "price * qty", Cursor::default())?;
    let t = Instant::now();
    doc.recalc_now();
    println!("column formula over stored columns: {:.0} ms", ms(t));
    doc.set_column_formula("total2", "price * qty", Cursor::default())?;
    let t = Instant::now();
    doc.recalc_now();
    println!("  again, columns decompressed: {:.0} ms", ms(t));
    resave(&doc, "two formula columns added")?;

    history(&mut doc, &again, &resave)?;
    std::fs::remove_file(&again)?;
    Ok(())
}

type Result<T = (), E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

/// Times keeping the undo history with the file at `again`, after more edits
/// saved with `resave`.
#[expect(clippy::print_stdout, reason = "an example reports on the terminal")]
fn history(doc: &mut Document, again: &str, resave: &dyn Fn(&Document, &str) -> Result) -> Result {
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let undo = std::env::temp_dir().join(format!("geisty-undo-{}", std::process::id()));
    let keep = |doc: &Document, what: &str| -> Result {
        let t = Instant::now();
        let parts = doc.history_parts();
        let copied = ms(t);
        let t = Instant::now();
        let id = FileId::of_file(again.as_ref())?;
        let hashed = ms(t);
        let t = Instant::now();
        let encoded = parts.encode(id, true).map(|b| b.len());
        println!("  hash {hashed:.0} ms, encode {:.0} ms: {encoded:?}", ms(t));
        let t = Instant::now();
        let kept = keep_history(&undo, again.as_ref(), &parts, true);
        let undo_kb =
            std::fs::metadata(undo_file(&undo, again.as_ref())).map_or(0, |m| m.len()) / 1000;
        println!(
            "history, {what}: copy {copied:.1} ms, hash + write {:.0} ms ({undo_kb} kB), {kept:?}",
            ms(t)
        );
        Ok(())
    };
    keep(doc, "edits and formula columns")?;
    let t = Instant::now();
    let found = find_history(&undo, again.as_ref()).is_some();
    println!("  found again on opening ({found}): {:.0} ms", ms(t));
    doc.delete_rows(10..1010);
    resave(doc, "1000 rows deleted")?;
    keep(doc, "1000 rows deleted")?;
    doc.delete_cols(0..1);
    resave(doc, "a column deleted")?;
    keep(doc, "a column deleted")?;
    std::fs::remove_dir_all(&undo)?;
    Ok(())
}
