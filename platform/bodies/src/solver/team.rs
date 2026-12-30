//! The threads that solve together. The stages of a step are short, some take a few microseconds, and
//! there are hundreds, so the same threads stay for all of them and wait for each other by looking at
//! one number. Follows the design at the top of Box3D's `solver.h` (MIT, © Erin Catto), which
//! follows bepuphysics2.
//!
//! - Work is cut into blocks, the same ones in every stage that goes over the same things. A thread
//!   begins at a place of its own and takes what is free from there on, so that it mostly gets the
//!   blocks that it had before and that its cache still holds.
//! - Each block remembers the last stage it was done in. Stages have growing numbers, so whoever
//!   comes late finds everything of an old stage done and does nothing twice.
//! - Nobody is waited for but those who have taken a block. The thread that asks can do everything
//!   by itself, and helpers that the pool sends too late find the door closed.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use threads::Pool;

/// On a cache line of its own, so that those who look at it are not disturbed by others' writes.
#[repr(align(128))]
#[derive(Default)]
struct Alone<T>(T);

/// The last stage that a block was done in.
#[derive(Debug, Default)]
pub struct Mark(AtomicU32);

/// A stage in one number, so that it is read in one piece: which stage it is (24 bits), what kind (8
/// bits), and its blocks, the first (16 bits) and how many (16 bits).
#[derive(Clone, Copy)]
struct Ticket(u64);

impl Ticket {
    const OVER: Self = Self(u64::MAX);

    fn new(number: u32, kind: u8, blocks: &Range<usize>) -> Self {
        debug_assert!(number < 1 << 24 && blocks.end <= MOST_BLOCKS);
        Self(
            u64::from(number) << 40
                | u64::from(kind) << 32
                | (blocks.start as u64) << 16
                | blocks.len() as u64,
        )
    }

    fn number(self) -> u32 {
        (self.0 >> 40) as u32
    }

    fn kind(self) -> u8 {
        (self.0 >> 32) as u8
    }

    fn blocks(self) -> Range<usize> {
        let start = (self.0 >> 16 & 0xFFFF) as usize;
        start..start + (self.0 & 0xFFFF) as usize
    }
}

/// More blocks than this cannot be named.
pub const MOST_BLOCKS: usize = 0xFFFF;

/// What a block of a kind of stage is, done by somebody.
type Work<'a> = &'a (dyn Fn(u8, usize) + Sync);

struct Table<'a> {
    ticket: Alone<AtomicU64>,
    /// Blocks of the current stage that are done.
    done: Alone<AtomicU32>,
    /// A helper has panicked, so not all blocks will be done.
    broken: AtomicBool,
    marks: &'a [Mark],
    people: usize,
    work: Work<'a>,
}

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
            let mark = &self.marks[block].0;
            let last = mark.load(Ordering::Relaxed);
            // Taking a block needs what the thread wrote that had it last, and that comes with the
            // ticket, which is given out after all blocks of the stage before were reported.
            if last < number
                && mark
                    .compare_exchange(last, number, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                (self.work)(ticket.kind(), block);
                done += 1;
            }
        }
        done
    }

    fn assist(&self, who: usize) {
        let mut last = Ticket::new(0, 0, &(0..0));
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

/// Who is in the room: twice the number, and one more once the door is closed.
#[derive(Default)]
struct Door(Alone<AtomicU32>);

impl Door {
    fn enter(&self) -> bool {
        let entered = self.0.0.fetch_add(2, Ordering::Acquire);
        if entered & 1 != 0 {
            self.leave();
        }
        entered & 1 == 0
    }

    fn leave(&self) {
        self.0.0.fetch_sub(2, Ordering::Release);
    }

    /// Lets nobody in any more and waits until all are out.
    fn close(&self) {
        self.0.0.fetch_or(1, Ordering::AcqRel);
        let mut patience = Patience::default();
        while self.0.0.load(Ordering::Acquire) > 1 {
            patience.wait();
        }
    }
}

/// The table, for helpers that may outlive it.
struct Seat(*const Table<'static>);
// SAFETY: the table may be used by several threads at once, and who has a seat only looks at it
// between entering through the door and leaving.
unsafe impl Send for Seat {}

/// The thread that says what is done next.
pub struct Lead<'a> {
    table: &'a Table<'a>,
    /// None if nobody was asked to come.
    door: Option<Arc<Door>>,
    number: u32,
}

impl Lead<'_> {
    /// Does these blocks, with whoever helps, and returns when all are done.
    pub fn stage(&mut self, kind: u8, blocks: Range<usize>) {
        let table = self.table;
        let count = blocks.len();
        if count <= 1 || table.people == 1 {
            // Not worth telling the others.
            blocks.for_each(|block| (table.work)(kind, block));
            return;
        }
        self.number += 1;
        let ticket = Ticket::new(self.number, kind, &blocks);
        table.done.0.store(0, Ordering::Relaxed);
        table.ticket.0.store(ticket.0, Ordering::Release);
        let mine = table.help(ticket, 0);
        let mut patience = Patience::default();
        while mine + table.done.0.load(Ordering::Acquire) < count as u32 {
            patience.wait();
            assert!(
                !table.broken.load(Ordering::Relaxed),
                "a thread of the solver panicked"
            );
        }
    }
}

impl Drop for Lead<'_> {
    /// Also when something panics: nobody may look at the table after this.
    fn drop(&mut self) {
        self.table.ticket.0.store(Ticket::OVER.0, Ordering::Release);
        if let Some(door) = &self.door {
            door.close();
        }
    }
}

/// Lets `lead` give out stages, whose blocks `work` does by the kind of the stage and the number of
/// the block. `helpers` threads of the pool are asked to come. There is a mark for each block.
pub fn together<T>(
    pool: &Pool,
    helpers: usize,
    marks: &mut [Mark],
    work: Work,
    lead: impl FnOnce(&mut Lead) -> T,
) -> T {
    for mark in marks.iter_mut() {
        *mark.0.get_mut() = 0;
    }
    let table = Table {
        ticket: Alone(AtomicU64::new(0)),
        done: Alone::default(),
        broken: AtomicBool::new(false),
        marks,
        people: helpers + 1,
        work,
    };
    let door = (helpers > 0).then(|| Arc::new(Door::default()));
    // Closes the door when it goes, before the table does.
    let mut leader = Lead {
        table: &table,
        door: door.clone(),
        number: 0,
    };
    for (who, door) in (1..=helpers).zip(door.iter().cycle()) {
        let door = door.clone();
        let seat = Seat(std::ptr::from_ref(&table).cast());
        pool.later(move || {
            let seat = seat;
            if door.enter() {
                /// Reports a panic, and leaves in any case.
                struct Inside<'a>(&'a Door, &'a AtomicBool);
                impl Drop for Inside<'_> {
                    fn drop(&mut self) {
                        if std::thread::panicking() {
                            self.1.store(true, Ordering::Relaxed);
                        }
                        self.0.leave();
                    }
                }
                // SAFETY: the table stays until the door is closed and everybody has left, and this
                // one is inside.
                let table = unsafe { &*seat.0 };
                let _inside = Inside(&door, &table.broken);
                table.assist(who);
            }
        });
    }
    lead(&mut leader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Every block is done once in each stage, and never two stages at once.
    fn check(pool: &Pool, helpers: usize) {
        const BLOCKS: usize = 40;
        let mut marks: Vec<Mark> = (0..BLOCKS).map(|_| Mark::default()).collect();
        let counts: Vec<AtomicU32> = (0..BLOCKS).map(|_| AtomicU32::new(0)).collect();
        let work = |kind: u8, block: usize| {
            let before = counts[block].fetch_add(1, Ordering::Relaxed);
            // Blocks above 30 only take part in every second stage.
            let expected = if block < 30 { before } else { before * 2 };
            assert_eq!(expected % 200, u32::from(kind));
        };
        together(pool, helpers, &mut marks, &work, |lead| {
            for i in 0..1000 {
                let end = if i % 2 == 0 { BLOCKS } else { 30 };
                lead.stage((i % 200) as u8, 0..end);
                assert_eq!(counts[7].load(Ordering::Relaxed), i + 1);
                assert_eq!(
                    counts[end - 1].load(Ordering::Relaxed),
                    if i % 2 == 0 { i / 2 + 1 } else { i + 1 }
                );
            }
        });
    }

    #[test]
    fn everything_is_done_once_with_any_number_of_threads() {
        check(&Pool::one(), 0);
        for threads in [1, 2, 5, 12] {
            let pool = Pool::new(threads);
            for _ in 0..5 {
                check(&pool, threads);
            }
        }
    }

    #[test]
    fn nobody_waits_for_a_pool_that_is_busy() {
        let pool = Pool::new(2);
        let busy = Arc::new(Mutex::new(()));
        let held = busy.lock().unwrap();
        for _ in 0..2 {
            let busy = busy.clone();
            pool.later(move || drop(busy.lock()));
        }
        std::thread::sleep(Duration::from_millis(20));
        // Both threads of the pool are stuck, so this one does it all, and in no time.
        check(&pool, 2);
        drop(held);
        // They come now, to a table that is gone, and must leave it alone.
        std::thread::sleep(Duration::from_millis(20));
        check(&pool, 2);
    }

    #[test]
    fn a_panic_of_a_helper_reaches_the_one_who_asked() {
        let pool = Pool::new(3);
        let me = std::thread::current().id();
        let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut marks: Vec<Mark> = (0..50).map(|_| Mark::default()).collect();
            let work = |_: u8, _: usize| {
                assert!(std::thread::current().id() == me, "on purpose");
                std::thread::sleep(Duration::from_millis(1));
            };
            together(&pool, 3, &mut marks, &work, |lead| lead.stage(0, 0..50));
        }));
        assert!(asked.is_err());
    }
}
