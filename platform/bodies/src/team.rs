//! The threads that do a step together. Its stages are short, some take a few microseconds, and there are
//! hundreds, so the same threads stay for all of them and wait for each other by looking at one number:
//! waking somebody takes longer than most stages. Follows the design at the top of Box3D's `solver.h`
//! (MIT, © Erin Catto), which follows bepuphysics2.
//!
//! - Work is cut into blocks. A thread begins at a place of its own and takes what is free from there
//!   on, so in stages that go over the same things it mostly gets the blocks that it had before and that
//!   its cache still holds.
//! - Each block remembers the last stage it was done in. Stages have growing numbers, so whoever
//!   comes late finds everything of an old stage done and does nothing twice.
//! - Nobody is waited for but those who have taken a block. The thread that asks can do everything
//!   by itself, and helpers that the pool sends too late find that it is over.

use std::cell::UnsafeCell;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

use threads::Pool;

use crate::shared::Shared;

/// On a cache line of its own, so that those who look at it are not disturbed by others' writes.
#[repr(align(128))]
#[derive(Default)]
struct Alone<T>(T);

/// More threads than this only wait for each other.
const MOST_HELPERS: usize = 31;
/// So many blocks can a stage have for each thread. The solver has the most: a few for each thread in
/// each colour, all in one.
const BLOCKS_EACH: usize = 600;
/// Into so many blocks for each thread work is cut that says nothing else.
const CUT: usize = 16;

/// What a team remembers from one step to the next.
#[derive(Debug, Default)]
pub struct Marks {
    /// The last stage that each block was done in.
    marks: Vec<AtomicU32>,
    number: u32,
}

/// A stage in one number, so that it is read in one piece: which stage it is (32 bits), its first block
/// and how many they are (16 bits each).
#[derive(Clone, Copy)]
struct Ticket(u64);

impl Ticket {
    const OVER: Self = Self(u64::MAX);

    fn new(number: u32, blocks: &Range<usize>) -> Self {
        Self(u64::from(number) << 32 | (blocks.start as u64) << 16 | blocks.len() as u64)
    }

    fn number(self) -> u32 {
        (self.0 >> 32) as u32
    }

    fn blocks(self) -> Range<usize> {
        let start = (self.0 >> 16 & 0xFFFF) as usize;
        start..start + (self.0 & 0xFFFF) as usize
    }
}

/// What is done with each block.
type Work<'a> = &'a (dyn Fn(usize) + Sync);

struct Table<'a> {
    ticket: Alone<AtomicU64>,
    /// Blocks of the current stage that are done.
    done: Alone<AtomicU32>,
    /// Helpers that look at tickets.
    inside: Alone<AtomicU32>,
    /// A helper has panicked, so not all blocks will be done.
    broken: AtomicBool,
    marks: &'a [AtomicU32],
    people: usize,
    /// Of the current stage. It lives as long as the stage.
    work: UnsafeCell<Work<'static>>,
}

// SAFETY: everything but `work` may be used by several threads at once. That one is written by the leader
// alone, before it gives out a ticket, and read only by those who took a block of that ticket, whom the
// leader waits for before it writes again.
unsafe impl Sync for Table<'_> {}

impl Table<'_> {
    /// Does what is still free of a stage. Says how much that was.
    fn help(&self, ticket: Ticket, who: usize) -> u32 {
        let (blocks, number) = (ticket.blocks(), ticket.number());
        let count = blocks.len();
        let mut done = 0;
        // With fewer blocks than people some begin at the same.
        let start = who * count / self.people;
        for i in 0..count {
            let i = start + i;
            let block = blocks.start + if i < count { i } else { i - count };
            let mark = &self.marks[block];
            let last = mark.load(Ordering::Relaxed);
            // Taking a block needs what the thread wrote that had it last, and that comes with the
            // ticket, which is given out after all blocks of the stage before were reported.
            if last < number
                && mark
                    .compare_exchange(last, number, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                // SAFETY: this block is not reported yet, so its stage is not over: `work` is that of
                // the ticket, nobody writes it, and it lives.
                let work = unsafe { *self.work.get() };
                work(block);
                done += 1;
            }
        }
        done
    }

    fn assist(&self, who: usize) {
        /// Reports a panic, and leaves in any case.
        struct Inside<'a>(&'a AtomicU32, &'a AtomicBool);
        impl Drop for Inside<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.1.store(true, Ordering::Relaxed);
                }
                self.0.fetch_sub(1, Ordering::Release);
            }
        }
        self.inside.0.fetch_add(1, Ordering::Relaxed);
        // Either `close` sees this one, or this one sees that it is over.
        fence(Ordering::SeqCst);
        let _inside = Inside(&self.inside.0, &self.broken);
        let mut last = Ticket::new(0, &(0..0));
        loop {
            let mut patience = Patience::default();
            let ticket = loop {
                let ticket = Ticket(self.ticket.0.load(Ordering::Acquire));
                if ticket.0 != last.0 {
                    break ticket;
                }
                if !patience.wait() {
                    return;
                }
            };
            if ticket.0 == Ticket::OVER.0 {
                return;
            }
            let done = self.help(ticket, who);
            if done > 0 {
                self.done.0.fetch_add(done, Ordering::Release);
            }
            last = ticket;
        }
    }
}

/// Waiting for something that comes in a few microseconds, as a rule.
#[derive(Default)]
struct Patience(u32);

impl Patience {
    /// Waits a little. No if it has taken so long that the thread is of more use elsewhere.
    fn wait(&mut self) -> bool {
        self.0 += 1;
        if self.0 < 400 {
            std::hint::spin_loop();
        } else {
            // Somebody else may need the core, perhaps the very one that everybody waits for.
            std::thread::yield_now();
        }
        self.0 < 20_000
    }
}

/// The thread that says what is done next, and through it all that help.
pub struct Team<'a> {
    /// None if it is alone.
    table: Option<&'a Table<'a>>,
    number: u32,
}

impl Team<'_> {
    pub fn alone() -> Self {
        Self {
            table: None,
            number: 0,
        }
    }

    /// How many threads there are, if all of them come.
    pub fn size(&self) -> usize {
        self.table.map_or(1, |table| table.people)
    }

    /// Does `work` for each of these blocks, with whoever helps, and returns when all are done.
    pub fn stage(&mut self, blocks: Range<usize>, work: Work) {
        let count = blocks.len();
        let Some(table) = self.table.filter(|_| count > 1) else {
            // Not worth telling the others.
            return blocks.for_each(work);
        };
        assert!(blocks.end <= table.marks.len(), "too many blocks");
        self.number += 1;
        let ticket = Ticket::new(self.number, &blocks);
        // SAFETY: only its lifetime changes. Whoever looks at it has taken a block of this stage, and this
        // function does not end, not even by a panic, before all those are done: see `Over`.
        let work = unsafe { std::mem::transmute::<Work<'_>, Work<'static>>(work) };
        // SAFETY: all blocks of the stage before were reported, so nobody reads it.
        unsafe { *table.work.get() = work };
        table.done.0.store(0, Ordering::Relaxed);
        table.ticket.0.store(ticket.0, Ordering::Release);

        /// If the leader panics in the middle, nobody may begin a block any more or be in one.
        struct Over<'a>(&'a Table<'a>);
        impl Drop for Over<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.close();
                }
            }
        }
        let _over = Over(table);
        let mine = table.help(ticket, 0);
        let mut patience = Patience::default();
        while mine + table.done.0.load(Ordering::Acquire) < count as u32 {
            patience.wait();
            assert!(
                !table.broken.load(Ordering::Relaxed),
                "a thread of the team panicked"
            );
        }
    }

    /// Does `work` for each number below `count`. Each should take some microseconds.
    pub fn each(&mut self, count: usize, work: impl Fn(usize) + Sync) {
        let most = self.table.map_or(usize::MAX, |table| table.marks.len());
        // As many at once as it takes.
        let size = count.div_ceil(most).max(1);
        self.stage(0..count.div_ceil(size), &|block| {
            (block * size..count.min((block + 1) * size)).for_each(&work);
        });
    }

    /// Does `work` for ranges that make up `0..count`, none shorter than `grain` but the last, and
    /// `beside` in between, once.
    pub fn ranges(
        &mut self,
        count: usize,
        grain: usize,
        beside: Option<&mut (dyn FnMut() + Send)>,
        work: impl Fn(Range<usize>) + Sync,
    ) {
        let size = count.div_ceil(CUT * self.size()).max(grain).max(1);
        // The leader begins with the first block, so what goes on beside comes first.
        let first = usize::from(beside.is_some());
        let beside = Mutex::new(beside);
        self.each(first + count.div_ceil(size), |block| {
            let Some(part) = block.checked_sub(first) else {
                let beside = beside.lock().ok().and_then(|mut beside| beside.take());
                return beside.into_iter().for_each(|work| work());
            };
            work(part * size..count.min((part + 1) * size));
        });
    }

    /// Does `work` with each of them, `grain` at once.
    pub fn change<T: Send + Sync>(
        &mut self,
        items: &mut [T],
        grain: usize,
        work: impl Fn(&mut T) + Sync,
    ) {
        let items = Shared::new(items);
        self.ranges(items.len(), grain, None, |range| {
            // SAFETY: the ranges are parts of the whole that have nothing in common.
            let part = unsafe { items.part(range.start, range.len()) };
            part.iter_mut().for_each(&work);
        });
    }
}

impl Table<'_> {
    /// Gives out nothing any more and waits until all helpers have left.
    fn close(&self) {
        self.ticket.0.store(Ticket::OVER.0, Ordering::Release);
        fence(Ordering::SeqCst);
        let mut patience = Patience::default();
        while self.inside.0.load(Ordering::Acquire) > 0 {
            patience.wait();
        }
    }
}

/// Has `lead` say what is to be done, with a team of the threads of `pool`, or alone if it is not `worth`
/// calling them.
///
/// While it runs it must not ask the pool for anything: all of its threads may be waiting here.
pub fn together<T: Send>(
    pool: &Pool,
    worth: bool,
    marks: &mut Marks,
    lead: impl FnOnce(&mut Team) -> T + Send,
) -> T {
    let helpers = if worth { pool.size() - 1 } else { 0 }.min(MOST_HELPERS);
    if helpers == 0 {
        return lead(&mut Team::alone());
    }
    let people = helpers + 1;
    // If something panics they are gone, as nobody knows then how far they got.
    let Marks {
        marks: mut all,
        number: mut first,
    } = std::mem::take(marks);
    // Long before the numbers run out, which takes days.
    if first > u32::MAX / 2 {
        first = 0;
        all.clear();
    }
    if all.len() < BLOCKS_EACH * people {
        all.resize_with(BLOCKS_EACH * people, AtomicU32::default);
    }
    let table = Table {
        ticket: Alone(AtomicU64::new(Ticket::new(first, &(0..0)).0)),
        done: Alone::default(),
        inside: Alone::default(),
        broken: AtomicBool::new(false),
        marks: &all,
        people,
        work: UnsafeCell::new(&|_| ()),
    };
    let lead = || {
        /// Also when something panics: helpers go home.
        struct Close<'a>(&'a Table<'a>);
        impl Drop for Close<'_> {
            fn drop(&mut self) {
                self.0.close();
            }
        }
        let _close = Close(&table);
        let mut team = Team {
            table: Some(&table),
            number: first,
        };
        let result = lead(&mut team);
        (result, team.number)
    };
    let (result, number) = invite(pool, &table, helpers, lead);
    *marks = Marks { marks: all, number };
    result
}

/// Runs `lead` with so many of the pool's threads at the table. One that does not come before it is over is
/// not waited for, and nothing is allocated.
fn invite<T: Send>(
    pool: &Pool,
    table: &Table,
    helpers: usize,
    lead: impl FnOnce() -> T + Send,
) -> T {
    // A closure in a closure for each would be a type without end.
    let mut result = None;
    let mut lead = Some(lead);
    let mut lead = || result = lead.take().map(|lead| lead());
    fn next(pool: &Pool, table: &Table, helpers: usize, lead: &mut (dyn FnMut() + Send)) {
        if helpers == 0 {
            return lead();
        }
        pool.join(
            || next(pool, table, helpers - 1, lead),
            || table.assist(helpers),
        );
    }
    next(pool, table, helpers, &mut lead);
    result.expect("the leader was there")
}

/// For tests: all threads of a pool, whatever there is to do.
#[cfg(test)]
pub fn with<T: Send>(pool: &Pool, lead: impl FnOnce(&mut Team) -> T + Send) -> T {
    together(pool, true, &mut Marks::default(), lead)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    /// Every block is done once in each stage, and never two stages at once.
    fn check(pool: &Pool, marks: &mut Marks) {
        const BLOCKS: usize = 40;
        let counts: Vec<AtomicU32> = (0..BLOCKS).map(|_| AtomicU32::new(0)).collect();
        together(pool, true, marks, |team| {
            for i in 0..1000 {
                // Blocks above 30 only take part in every second stage.
                let end = if i % 2 == 0 { BLOCKS } else { 30 };
                team.stage(0..end, &|block| {
                    let before = counts[block].fetch_add(1, Ordering::Relaxed);
                    let expected = if block < 30 { before } else { before * 2 };
                    assert_eq!(expected, i);
                });
                let done = |block: usize| counts[block].load(Ordering::Relaxed);
                assert_eq!(done(7), i + 1);
                assert_eq!(done(end - 1), if i % 2 == 0 { i / 2 + 1 } else { i + 1 });
            }
        });
    }

    #[test]
    fn everything_is_done_once_with_any_number_of_threads() {
        let mut marks = Marks::default();
        check(&Pool::one(), &mut marks);
        for threads in [1, 2, 5, 12] {
            let pool = Pool::new(threads);
            for _ in 0..5 {
                check(&pool, &mut marks);
            }
        }
    }

    #[test]
    fn all_numbers_and_what_goes_on_beside_are_done_once() {
        let pool = Pool::new(4);
        with(&pool, |team| {
            for count in [0, 1, 2, 100, 7000] {
                let mut all = vec![0; count];
                team.change(&mut all, 3, |one| *one += 1);
                assert!(all.iter().all(|&one| one == 1));
                let sum = AtomicU64::new(0);
                team.each(count, |i| _ = sum.fetch_add(i as u64, Ordering::Relaxed));
                let expected = (0..count as u64).sum();
                assert_eq!(sum.swap(0, Ordering::Relaxed), expected);
                let mut beside = 0;
                team.ranges(count, 5, Some(&mut || beside += 1), |range| {
                    _ = sum.fetch_add(range.sum::<usize>() as u64, Ordering::Relaxed);
                });
                assert_eq!((beside, sum.into_inner()), (1, expected));
            }
        });
    }

    #[test]
    fn nobody_waits_for_a_pool_that_is_busy() {
        let pool = Pool::new(3);
        let busy = Arc::new(Mutex::new(()));
        let held = busy.lock().unwrap();
        for _ in 0..2 {
            let busy = busy.clone();
            pool.later(move || drop(busy.lock()));
        }
        std::thread::sleep(Duration::from_millis(20));
        // Two threads of the pool are stuck, so the third does it all.
        check(&pool, &mut Marks::default());
        drop(held);
        check(&pool, &mut Marks::default());
    }

    #[test]
    fn a_panic_reaches_the_one_who_asked() {
        let pool = Pool::new(3);
        for leader in [false, true] {
            let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with(&pool, |team| {
                    let me = std::thread::current().id();
                    for _ in 0..100 {
                        team.stage(0..50, &|_| {
                            let mine = std::thread::current().id() == me;
                            assert!(mine != leader, "on purpose");
                            std::thread::sleep(Duration::from_micros(100));
                        });
                    }
                });
            }));
            assert!(asked.is_err());
        }
    }
}
