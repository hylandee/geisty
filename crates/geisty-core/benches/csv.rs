//! CSV loading benchmarks. Budget (docs/PERFORMANCE.md): a 1 GB / 10M-row
//! CSV is scrollable in under 1 s. These measure 100 MB, a tenth of that.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use geisty_core::csv::{CsvTable, DialectHint, summarize};

/// About 100 MB of mixed CSV: ids, prices, words, and every 50th row a quoted
/// field with a comma and an escaped quote.
fn data() -> Vec<u8> {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(110 << 20);
    s.push_str("id,price,qty,name,city,note,a,b,c,d\n");
    let mut i: u64 = 0;
    while s.len() < 100 << 20 {
        let note = if i.is_multiple_of(50) {
            "\"says \"\"hi\"\", ok\""
        } else {
            "plain"
        };
        writeln!(
            s,
            "{i},{}.{:02},{},item{},city{},{note},{},{},{},{}",
            i % 9973,
            i % 100,
            i % 17,
            i % 1000,
            i % 37,
            i * 3,
            i % 11,
            i % 7,
            i ^ 0x5555
        )
        .expect("writing to a String cannot fail");
        i += 1;
    }
    s.into_bytes()
}

fn bench(c: &mut Criterion) {
    let bytes = data();
    let mut group = c.benchmark_group("csv_100mb");
    group.throughput(Throughput::Bytes(bytes.len() as u64));
    group.sample_size(20);
    group.bench_function("index", |b| {
        b.iter_batched(
            || bytes.clone(),
            |v| black_box(CsvTable::from_bytes(v, DialectHint::default()).expect("loads")),
            BatchSize::PerIteration,
        );
    });
    let table =
        Arc::new(CsvTable::from_bytes(bytes.clone(), DialectHint::default()).expect("loads"));
    group.bench_function("summarize", |b| b.iter(|| black_box(summarize(&table))));
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
