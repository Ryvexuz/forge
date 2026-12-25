//! Sorting very long tables without holding up the interface.
//!
//! The rows are borrowed from the application for one frame at a time, so a
//! background thread cannot read them. Instead each frame does a few
//! milliseconds of work with all the processor's threads and leaves the rest
//! for the next one.
//!
//! The work is cut into small tasks of [`PART`] rows. First each part is sorted
//! on its own. Then sorted runs are merged in pairs until one is left. Every
//! part of a merged run can be worked out alone: a binary search finds which
//! rows of the two runs belong to it. So even the last merge uses all threads
//! and can stop after any part.

use std::cmp::Ordering;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering as Atomic};
use std::time::Instant;

/// Rows in one task. Comparing text takes up to half a microsecond, so a task
/// stays below a millisecond.
const PART: usize = 256;
/// Fewer rows than this are not worth starting threads for.
const ALONE: usize = 2_000;

/// A sort that is under way.
#[derive(Clone, Debug)]
pub(crate) struct Sorting {
    /// The rows after the last finished round.
    from: Vec<u32>,
    /// The rows of the round under way.
    to: Vec<u32>,
    /// Length of the sorted runs in `from`. 0 before the first round.
    run: usize,
    /// Tasks of this round that are finished.
    done: usize,
}

impl Sorting {
    pub(crate) fn new(rows: usize) -> Self {
        Self {
            from: (0..rows as u32).collect(),
            to: vec![0; rows],
            run: 0,
            done: 0,
        }
    }

    /// How many rows it sorts.
    pub(crate) fn rows(&self) -> usize {
        self.to.len()
    }

    /// How much is done, from 0 to 1.
    pub(crate) fn progress(&self) -> f32 {
        let rounds = |run: usize| run.div_ceil(PART).max(1).next_power_of_two().ilog2() + 1;
        let all = rounds(self.from.len());
        let finished = if self.run == 0 { 0 } else { rounds(self.run) };
        let part = self.done as f32 * PART as f32 / self.from.len().max(1) as f32;
        ((finished as f32 + part) / all as f32).min(1.0)
    }

    /// Works until the time is up. Gives the sorted rows once they are ready.
    ///
    /// Rows that compare equal keep their order. `compare` has to give the same
    /// answers as in the calls before.
    pub(crate) fn work(
        &mut self,
        until: Option<Instant>,
        compare: impl Fn(&u32, &u32) -> Ordering + Sync,
    ) -> Option<Vec<u32>> {
        let rows = self.from.len();
        let threads = if rows < ALONE {
            1
        } else {
            std::thread::available_parallelism().map_or(1, usize::from)
        };
        loop {
            if self.run >= rows.max(1) {
                return Some(std::mem::take(&mut self.from));
            }
            let time_is_up = || until.is_some_and(|until| Instant::now() >= until);
            let (from, run) = (&self.from, self.run);
            let parts = self.to.chunks_mut(PART).enumerate();
            let finished = AtomicUsize::new(self.done);
            // Handed out in order and always finished, so what is done is
            // everything up to some part.
            let mut parts = parts;
            if self.done > 0 {
                parts.nth(self.done - 1);
            }
            let parts = Mutex::new(parts);
            let worker = || {
                while !time_is_up() {
                    let next = match parts.lock() {
                        Ok(mut parts) => parts.next(),
                        // Another thread panicked, which ends the sort anyway.
                        Err(_) => return,
                    };
                    let Some((index, part)) = next else {
                        return;
                    };
                    let start = index * PART;
                    if run == 0 {
                        part.copy_from_slice(&from[start..start + part.len()]);
                        part.sort_by(&compare);
                    } else {
                        let pair = start - start % (2 * run);
                        let runs = &from[pair..rows.min(pair + 2 * run)];
                        merge_part(runs, run, start - pair, part, &compare);
                    }
                    finished.fetch_add(1, Atomic::Relaxed);
                }
            };
            if threads == 1 {
                worker();
            } else {
                std::thread::scope(|scope| {
                    for _ in 1..threads {
                        scope.spawn(worker);
                    }
                    worker();
                });
            }
            self.done = finished.into_inner();
            if self.done < rows.div_ceil(PART) {
                return None;
            }
            std::mem::swap(&mut self.from, &mut self.to);
            self.run = if self.run == 0 { PART } else { self.run * 2 };
            self.done = 0;
        }
    }
}

/// Fills `out` with what two sorted runs give together from place `start` on.
/// The first run ends at `split`.
fn merge_part(
    runs: &[u32],
    split: usize,
    start: usize,
    out: &mut [u32],
    compare: impl Fn(&u32, &u32) -> Ordering,
) {
    let (left, right) = runs.split_at(split.min(runs.len()));
    // How many of the first `start` rows come from the left run. Rows that are
    // equal come from the left one first.
    let mut low = start.saturating_sub(right.len());
    let mut high = start.min(left.len());
    while low < high {
        let middle = (low + high) / 2;
        if compare(&left[middle], &right[start - middle - 1]) == Ordering::Greater {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let (mut left, mut right) = (&left[low..], &right[start - low..]);
    for slot in out {
        let take_right = match (left.first(), right.first()) {
            (Some(a), Some(b)) => compare(a, b) == Ordering::Greater,
            (None, _) => true,
            (_, None) => false,
        };
        let side = if take_right { &mut right } else { &mut left };
        *slot = side[0];
        *side = &side[1..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn numbers(rows: usize, different: u32) -> Vec<u32> {
        let mut seed = 1u32;
        (0..rows)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) % different
            })
            .collect()
    }

    #[test]
    fn sorting_in_parts_is_the_same_as_at_once_and_stable() {
        for rows in [0, 1, 2, 255, 256, 257, 1_999, 2_000, 20_001, 100_003] {
            let values = numbers(rows, 500);
            let mut expected: Vec<u32> = (0..rows as u32).collect();
            expected.sort_by_key(|&row| values[row as usize]);
            let compare = |a: &u32, b: &u32| values[*a as usize].cmp(&values[*b as usize]);
            let at_once = Sorting::new(rows).work(None, compare);
            assert_eq!(at_once.as_ref(), Some(&expected), "{rows} rows");

            // Almost no time at all, again and again.
            let mut sorting = Sorting::new(rows);
            let mut progress = 0.0;
            let in_parts = loop {
                let until = Instant::now() + Duration::from_micros(200);
                if let Some(order) = sorting.work(Some(until), compare) {
                    break order;
                }
                assert!(sorting.progress() >= progress, "it never goes back");
                progress = sorting.progress();
                assert!(progress <= 1.0);
            };
            assert_eq!(in_parts, expected, "{rows} rows in parts");
        }
    }

    #[test]
    fn no_time_means_no_work() {
        let mut sorting = Sorting::new(10_000);
        let compare = |a: &u32, b: &u32| b.cmp(a);
        assert!(sorting.work(Some(Instant::now()), compare).is_none());
        assert_eq!(sorting.progress(), 0.0);
        assert_eq!(sorting.done, 0);
    }
}
