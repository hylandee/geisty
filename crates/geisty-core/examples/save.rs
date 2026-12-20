//! Times opening a CSV, editing one cell and writing it to another file:
//! `cargo run --release -p geisty-core --example save -- in.csv out.csv`.

use std::sync::Arc;
use std::time::Instant;

use geisty_core::csv::CsvTable;
use geisty_core::doc::Document;
use geisty_core::{Col, Row};

#[expect(clippy::print_stdout, reason = "an example reports on the terminal")]
#[expect(
    clippy::cast_precision_loss,
    reason = "byte counts shown in MB need no exactness"
)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        return Err("usage: save IN.csv OUT.csv".into());
    };
    let t0 = Instant::now();
    let mut doc = Document::from_table(Arc::new(CsvTable::open(input.as_ref())?));
    let t1 = Instant::now();
    doc.set_cell(Row(1), Col(0), "edited");
    let report = doc.snapshot().save(output.as_ref())?;
    let t2 = Instant::now();
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    let mb = report.bytes as f64 / 1e6;
    println!(
        "opened in {:.0} ms; wrote {mb:.0} MB in {:.0} ms ({:.1} GB/s)",
        ms(t1 - t0),
        ms(t2 - t1),
        mb / 1000.0 / (t2 - t1).as_secs_f64()
    );
    Ok(())
}
