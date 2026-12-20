//! Times formulas on a big CSV with `price` and `qty` columns:
//! `cargo run --release -p geisty-core --example formula -- big.csv`.

use std::sync::Arc;
use std::time::Instant;

use geisty_core::csv::CsvTable;
use geisty_core::doc::Document;
use geisty_core::{Col, Cursor, Row};

#[expect(clippy::print_stdout, reason = "an example reports on the terminal")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: formula FILE.csv")?;
    let mut doc = Document::from_table(Arc::new(CsvTable::open(path.as_ref())?));
    doc.set_header(true);
    let rows = doc_rows(&doc);
    let step = |doc: &mut Document, what: &str, f: &dyn Fn(&mut Document)| {
        f(doc);
        let t = Instant::now();
        doc.recalc_now();
        println!("{what}: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    };
    println!("{rows} rows");
    let here = Cursor::default();
    step(
        &mut doc,
        "`:col total = price * qty`, columns parsed first",
        &|d| {
            d.set_column_formula("total", "price * qty", here)
                .map(drop)
                .ok();
        },
    );
    step(
        &mut doc,
        "`:col total = price * qty + 1`, columns already parsed",
        &|d| {
            d.set_column_formula("total", "price * qty + 1", here)
                .map(drop)
                .ok();
        },
    );
    step(
        &mut doc,
        "`:col label = city .. \"-\" .. qty` (text)",
        &|d| {
            d.set_column_formula("label", "city .. \"-\" .. qty", here)
                .map(drop)
                .ok();
        },
    );
    step(&mut doc, "edit one qty (total updates)", &|d| {
        d.set_cell(Row(4_000_000), Col(2), "9");
    });
    step(&mut doc, "`=sum(total)` in a cell", &|d| {
        d.set_cell(Row(1), Col(12 + 2), "=sum(total)");
    });
    step(&mut doc, "edit one qty (total and sum update)", &|d| {
        d.set_cell(Row(5_000_000), Col(2), "7");
    });
    step(&mut doc, "edit one name (nothing reads it)", &|d| {
        d.set_cell(Row(5_000_000), Col(3), "x");
    });
    if std::env::var_os("GEISTY_LOOP").is_some() {
        // For profiling: repeat the edit that updates a total.
        for i in 0..2000u32 {
            doc.set_cell(Row(5_000_000), Col(2), &(i % 7).to_string());
            doc.recalc_now();
        }
    }
    let mut out = String::new();
    doc.cell_value_text(Row(1), Col(14), &mut out);
    println!("sum(total) = {out}");
    Ok(())
}

fn doc_rows(doc: &Document) -> u32 {
    use geisty_core::sheet::CellSource;
    doc.size().rows
}
