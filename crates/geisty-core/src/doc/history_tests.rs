//! Undo history saved with a file and restored when it is opened again.

use std::io::Cursor as Buf;

use rustc_hash::FxHashMap;

use super::tests::doc;
use super::*;

fn typed(d: &Document) -> Block {
    let size = d.size();
    d.block(0..size.rows, 0..size.cols)
}

/// Values as shown, recalculated.
fn values(d: &mut Document) -> Block {
    d.recalc_now();
    let size = d.size();
    d.value_block(0..size.rows, 0..size.cols)
}

/// Saves `d` as CSV (or `.geisty`) in memory with its history, and opens the
/// result with the history restored.
fn save_and_reopen(d: &Document, native: bool) -> Document {
    let bytes = if native {
        let mut out = Buf::new(Vec::new());
        d.snapshot().write_geisty(&mut out).expect("writes");
        out.into_inner()
    } else {
        let mut out = Vec::new();
        d.snapshot().write_csv(&mut out).expect("writes");
        out
    };
    let id = FileId::of_bytes(&bytes);
    let undo = d.history_parts().encode(id, native).expect("kept");
    let mut back = if native {
        Document::from_stored(&Arc::new(StoredSheet::from_bytes(bytes).expect("opens")))
    } else {
        doc(std::str::from_utf8(&bytes).expect("utf-8"))
    };
    let history = History::decode(&undo, id).expect("decodes");
    let (was, now) = (d.size(), back.size());
    assert!(
        back.restore_history(history),
        "restores: saved {was:?}, reopened {now:?}, {:?}",
        String::from_utf8_lossy(&{
            let mut out = Vec::new();
            d.snapshot().write_csv(&mut out).expect("writes");
            out
        })
    );
    assert!(!back.is_modified());
    back
}

/// Goes to state `n` through the history.
fn go(d: &mut Document, n: usize) {
    let by = i64::try_from(n).expect("small") - i64::try_from(d.state()).expect("small");
    d.travel(by);
    assert_eq!(d.state(), n);
}

#[test]
fn undo_after_reopening_brings_back_deleted_rows_columns_and_edits() {
    let mut d = doc("id,name,city\n1,\"Zoë, M\",Zürich\n2,Bob,Paris\n3,Cy,Rome\n");
    let opened = typed(&d);
    d.set_cell(Row(1), Col(1), "Zoe");
    d.delete_rows(2..3);
    d.delete_cols(2..3);
    d.insert_rows(Row(1), &vec![vec!["new".to_owned()]]);
    let saved = typed(&d);
    let mut back = save_and_reopen(&d, false);
    assert_eq!(typed(&back), saved);
    back.undo();
    back.undo();
    back.undo();
    assert_eq!(
        typed(&back)[2],
        ["2", "Bob", "Paris"],
        "the row and column return"
    );
    back.undo();
    assert_eq!(typed(&back), opened);
    assert_eq!(back.undo(), None, "nothing before the file as first opened");
    back.travel(100);
    assert_eq!(typed(&back), saved);
    assert!(!back.is_modified(), "back at the saved state");
}

#[test]
fn formulas_and_branches_survive() {
    let mut d = doc("a,b\n1,2\n3,4\n");
    d.set_header(true);
    d.set_cell(Row(1), Col(1), "=A2 + A3");
    d.undo();
    d.set_cell(Row(2), Col(1), "=sum(a) * $A$2");
    d.set_column_formula("c", "a * 10", Cursor::default())
        .expect("sets");
    let newest = d.state();
    let mut states = FxHashMap::default();
    for n in 0..=newest {
        go(&mut d, n);
        states.insert(n, typed(&d));
    }
    let mut back = save_and_reopen(&d, true);
    for (&n, block) in &states {
        go(&mut back, n);
        assert_eq!(&typed(&back), block, "state {n}");
    }
    let csv = d.history_parts().encode(FileId::of_bytes(b""), false);
    assert_eq!(csv.err(), Some(NotKept::ColumnFormulas));
}

#[test]
fn a_history_for_other_contents_is_ignored() {
    let mut d = doc("a\n1\n");
    d.set_cell(Row(1), Col(0), "2");
    let undo = d
        .history_parts()
        .encode(FileId::of_bytes(b"a\n2\n"), false)
        .expect("kept");
    assert!(History::decode(&undo, FileId::of_bytes(b"a\n3\n")).is_none());
    assert!(History::decode(&undo[..undo.len() - 1], FileId::of_bytes(b"a\n2\n")).is_none());
    let history = History::decode(&undo, FileId::of_bytes(b"a\n2\n")).expect("matches");
    let mut edited = doc("a\n2\n");
    edited.set_cell(Row(0), Col(0), "x");
    assert!(!edited.restore_history(history), "not over new edits");
}

#[test]
fn too_many_deleted_cells_are_not_kept() {
    let text = "x\n".repeat(MAX_DETACHED + 1);
    let mut d = doc(&text);
    d.insert_cols(Col(0), &vec![vec!["k".to_owned()]]);
    d.delete_cols(1..2);
    let result = d.history_parts().encode(FileId::of_bytes(b""), false);
    assert_eq!(result.err(), Some(NotKept::TooBig));
}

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
fn every_state_is_the_same_after_saving_and_reopening() {
    const VALUES: [&str; 6] = ["1", "two", "", "=A2 + 1", "=sum(B2:B9)", "'=text"];
    for seed in 0..60 {
        let mut rng = Lcg(seed);
        let mut d = doc("a,b,c\n1,2,3\n4,5,6\n");
        // Values, and the text as typed: formulas come back from a CSV's
        // history too.
        let mut states: FxHashMap<usize, (Block, Block)> = FxHashMap::default();
        states.insert(0, (values(&mut d), typed(&d)));
        let native = seed % 2 == 1;
        for step in 0..40 {
            let size = d.size();
            match rng.next(9) {
                0 => d.insert_rows(Row(rng.next(size.rows + 1)), &vec![vec!["r".to_owned()]]),
                1 if size.rows > 1 => {
                    let at = rng.next(size.rows);
                    d.delete_rows(at..at + 1);
                }
                2 => d.insert_cols(Col(rng.next(size.cols + 1)), &vec![vec!["k".to_owned()]]),
                3 if size.cols > 1 => {
                    let at = rng.next(size.cols);
                    d.delete_cols(at..at + 1);
                }
                4 => {
                    d.undo();
                }
                5 => {
                    d.travel(i64::from(rng.next(5)) - 2);
                }
                _ => d.set_cell(
                    Row(rng.next(size.rows + 1)),
                    Col(rng.next(size.cols.max(1))),
                    VALUES[rng.next(6) as usize],
                ),
            }
            states.insert(d.state(), (values(&mut d), typed(&d)));
            if step == 25 {
                d = save_and_reopen(&d, native);
                assert_eq!(
                    values(&mut d),
                    states[&d.state()].0,
                    "seed {seed} at the save"
                );
                assert_eq!(typed(&d), states[&d.state()].1, "seed {seed} formulas back");
            }
        }
        let mut order: Vec<usize> = states.keys().copied().collect();
        order.sort_unstable();
        for n in order.iter().copied().chain(order.iter().rev().copied()) {
            go(&mut d, n);
            assert_eq!(values(&mut d), states[&n].0, "seed {seed}, state {n}");
            assert_eq!(typed(&d), states[&n].1, "seed {seed}, state {n} typed");
        }
    }
}
