//! Times opening a CSV the way the app does: `cargo run --release --example
//! load -- file.csv`. Prints the dialect, row and column counts, and timings.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use geisty_core::csv::{CsvTable, summarize};

#[expect(clippy::print_stdout, reason = "a command-line timing tool")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path: PathBuf = std::env::args_os()
        .nth(1)
        .ok_or("usage: load FILE.csv")?
        .into();
    let t0 = Instant::now();
    let table = Arc::new(CsvTable::open(&path)?);
    let indexed = t0.elapsed();
    let summary = summarize(&table);
    let total = t0.elapsed();
    println!("{:?}", table.dialect());
    println!(
        "{} bytes, {} rows, {} columns",
        table.byte_len(),
        table.row_count(),
        summary.cols()
    );
    println!("indexed (scrollable) in {indexed:.1?}, summarized in {total:.1?}");
    Ok(())
}
