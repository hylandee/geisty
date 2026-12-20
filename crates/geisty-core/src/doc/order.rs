//! The order of rows (or columns) in a document, as runs of stable ids.
//!
//! A row keeps its id when rows around it are inserted or deleted, so edits
//! and undo history refer to ids, not positions. A freshly opened file is one
//! run `0..n`; each structural edit splits at most two runs, so the order of a
//! 15M-row file stays small however rows are moved around.

use std::ops::Range;

/// A stable row or column id. Ids below `2^32` are positions in the file as
/// it was opened; rows and columns added later get ids from `2^32` up.
pub type Id = u64;

/// First id given to rows and columns that weren't in the file.
pub(crate) const FIRST_ADDED: Id = 1 << 32;

/// Consecutive ids `first..first + len`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// The first id.
    pub first: Id,
    /// How many ids.
    pub len: u32,
}

/// A sequence of ids stored as runs, with prefix sums for lookup by position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Order {
    runs: Vec<Run>,
    /// `ends[i]` is the position just past run `i`.
    ends: Vec<u32>,
}

impl Order {
    /// The ids `0..n`, as opened from a file.
    pub(crate) fn identity(n: u32) -> Self {
        let mut order = Self::default();
        if n > 0 {
            order.runs.push(Run { first: 0, len: n });
        }
        order.reindex();
        order
    }

    /// Number of ids.
    pub(crate) fn len(&self) -> u32 {
        self.ends.last().copied().unwrap_or(0)
    }

    /// The runs, in order.
    pub(crate) fn runs(&self) -> &[Run] {
        &self.runs
    }

    /// Whether this is still `0..len` (nothing inserted, deleted or moved).
    pub(crate) fn is_identity(&self) -> bool {
        match self.runs.as_slice() {
            [] => true,
            [run] => run.first == 0,
            _ => false,
        }
    }

    /// The id at position `i`. O(log runs).
    pub(crate) fn get(&self, i: u32) -> Option<Id> {
        let r = self.ends.partition_point(|&end| end <= i);
        let run = self.runs.get(r)?;
        let start = if r == 0 { 0 } else { self.ends[r - 1] };
        Some(run.first + u64::from(i - start))
    }

    /// The position of id `id`, if it is in the order. O(runs).
    pub(crate) fn position(&self, id: Id) -> Option<u32> {
        let mut start = 0;
        for run in &self.runs {
            if id >= run.first && id < run.first + u64::from(run.len) {
                let offset = u32::try_from(id - run.first).expect("within a run's u32 length");
                return Some(start + offset);
            }
            start += run.len;
        }
        None
    }

    /// The ids at positions `range` (clamped), as runs in order.
    pub(crate) fn segments(&self, range: Range<u32>) -> impl Iterator<Item = Run> + '_ {
        let end = range.end.min(self.len());
        let first_run = self.ends.partition_point(|&e| e <= range.start);
        let mut pos = range.start;
        self.runs[first_run.min(self.runs.len())..]
            .iter()
            .zip(&self.ends[first_run.min(self.ends.len())..])
            .map_while(move |(run, &run_end)| {
                if pos >= end {
                    return None;
                }
                let run_start = run_end - run.len;
                let skip = pos - run_start;
                let len = run_end.min(end) - pos;
                pos += len;
                Some(Run {
                    first: run.first + u64::from(skip),
                    len,
                })
            })
    }

    /// Inserts `runs` so the first id lands at position `at` (clamped to the end).
    pub(crate) fn insert(&mut self, at: u32, runs: &[Run]) {
        let at = at.min(self.len());
        let idx = self.split(at);
        self.runs
            .splice(idx..idx, runs.iter().copied().filter(|r| r.len > 0));
        self.coalesce();
        self.reindex();
    }

    /// Removes positions `range` (clamped) and returns the removed runs.
    pub(crate) fn remove(&mut self, range: Range<u32>) -> Vec<Run> {
        let end = range.end.min(self.len());
        let start = range.start.min(end);
        if start == end {
            return Vec::new();
        }
        let a = self.split(start);
        let b = self.split(end);
        let removed: Vec<Run> = self.runs.drain(a..b).collect();
        self.coalesce();
        self.reindex();
        removed
    }

    /// Splits the run containing position `at` so a run starts there, and
    /// returns that run's index (`runs.len()` for the end).
    fn split(&mut self, at: u32) -> usize {
        let mut start = 0;
        for (i, run) in self.runs.iter().enumerate() {
            if at == start {
                return i;
            }
            let end = start + run.len;
            if at < end {
                let head = at - start;
                let tail = Run {
                    first: run.first + u64::from(head),
                    len: run.len - head,
                };
                self.runs[i].len = head;
                self.runs.insert(i + 1, tail);
                return i + 1;
            }
            start = end;
        }
        self.runs.len()
    }

    /// Merges neighbouring runs whose ids are consecutive.
    fn coalesce(&mut self) {
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len());
        for run in self.runs.drain(..) {
            match out.last_mut() {
                Some(last) if last.first + u64::from(last.len) == run.first => last.len += run.len,
                _ => out.push(run),
            }
        }
        self.runs = out;
    }

    fn reindex(&mut self) {
        self.ends.clear();
        let mut end = 0_u32;
        for run in &self.runs {
            end += run.len;
            self.ends.push(end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(o: &Order) -> Vec<Id> {
        (0..o.len()).map(|i| o.get(i).expect("in range")).collect()
    }

    const NEW: Id = FIRST_ADDED;

    #[test]
    fn positions_and_segments_agree_with_get() {
        let mut o = Order::identity(10);
        o.remove(2..4);
        o.insert(5, &[Run { first: NEW, len: 3 }]);
        let all = ids(&o);
        for (pos, id) in (0..).zip(&all) {
            assert_eq!(o.position(*id), Some(pos));
        }
        assert_eq!(o.position(2), None, "deleted");
        for start in 0..=o.len() {
            for end in start..=o.len() + 2 {
                let got: Vec<Id> = o
                    .segments(start..end)
                    .flat_map(|r| (0..u64::from(r.len)).map(move |k| r.first + k))
                    .collect();
                let end = end.min(o.len()) as usize;
                assert_eq!(got, all[start as usize..end], "{start}..{end}");
            }
        }
    }

    #[test]
    fn identity_order() {
        let o = Order::identity(4);
        assert_eq!(ids(&o), [0, 1, 2, 3]);
        assert!(o.is_identity());
        assert_eq!(o.get(4), None);
        assert!(Order::identity(0).is_identity());
    }

    #[test]
    fn insert_splits_a_run() {
        let mut o = Order::identity(4);
        o.insert(2, &[Run { first: NEW, len: 2 }]);
        assert_eq!(ids(&o), [0, 1, NEW, NEW + 1, 2, 3]);
        assert!(!o.is_identity());
        o.insert(
            99,
            &[Run {
                first: NEW + 2,
                len: 1,
            }],
        );
        assert_eq!(o.get(6), Some(NEW + 2), "clamped to the end");
    }

    #[test]
    fn remove_returns_what_it_removed_and_insert_puts_it_back() {
        let mut o = Order::identity(6);
        let removed = o.remove(1..4);
        assert_eq!(ids(&o), [0, 4, 5]);
        assert_eq!(removed, [Run { first: 1, len: 3 }]);
        o.insert(1, &removed);
        assert_eq!(ids(&o), [0, 1, 2, 3, 4, 5]);
        assert!(o.is_identity(), "runs merge back into one");
    }

    #[test]
    fn remove_across_several_runs() {
        let mut o = Order::identity(4);
        o.insert(2, &[Run { first: NEW, len: 2 }]);
        let removed = o.remove(1..5);
        assert_eq!(ids(&o), [0, 3]);
        assert_eq!(
            removed,
            [
                Run { first: 1, len: 1 },
                Run { first: NEW, len: 2 },
                Run { first: 2, len: 1 }
            ]
        );
    }

    #[test]
    fn out_of_range_removals_are_clamped() {
        let mut o = Order::identity(3);
        assert!(o.remove(5..9).is_empty());
        assert_eq!(o.remove(2..9), [Run { first: 2, len: 1 }]);
        assert_eq!(ids(&o), [0, 1]);
    }

    #[test]
    fn lookups_stay_fast_on_huge_orders() {
        let mut o = Order::identity(15_000_000);
        o.remove(7_000_000..7_000_001);
        assert_eq!(o.get(7_000_000), Some(7_000_001));
        assert_eq!(o.len(), 14_999_999);
    }
}
