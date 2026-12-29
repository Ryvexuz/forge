//! Adds up what each zone took, without any program beside this one.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt::Write;
use std::marker::PhantomData;
use std::sync::Mutex;
use std::time::Instant;

use crate::GpuPass;

/// Measures until the end of the block.
#[macro_export]
macro_rules! zone {
    ($name:literal) => {
        let _zone = $crate::open!($name);
    };
}

/// Begins to measure something that ends with [`Zone::end`].
#[macro_export]
macro_rules! open {
    ($name:literal) => {
        $crate::Zone::new($name)
    };
}

/// Draws a number over time.
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {};
}

/// In a program, outside of all functions: follows what memory it takes.
#[macro_export]
macro_rules! follow_memory {
    () => {
        #[global_allocator]
        static MEMORY: $crate::Counted = $crate::Counted;
    };
}

/// Counts what each thread asks for.
pub struct Counted;

// SAFETY: hands everything on to the allocator of the system as it is.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        asked(layout.size());
        // SAFETY: as the caller promises.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: as the caller promises.
        unsafe { System.dealloc(at, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        asked(layout.size());
        // SAFETY: as the caller promises.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        asked(size);
        // SAFETY: as the caller promises.
        unsafe { System.realloc(at, layout, size) }
    }
}

thread_local! {
    /// How often this thread asked for memory, and for how many bytes.
    static ASKED: Cell<[u64; 2]> = const { Cell::new([0; 2]) };
    /// The zone that is open on this thread.
    static OPEN: Cell<usize> = const { Cell::new(0) };
}

fn asked(bytes: usize) {
    // A thread that ends still frees and asks for memory.
    let _ = ASKED.try_with(|asked| {
        let [times, all] = asked.get();
        asked.set([times + 1, all + bytes as u64]);
    });
}

struct Sum {
    name: &'static str,
    /// Those within it.
    within: Vec<usize>,
    times: u64,
    nanos: u64,
    asked: [u64; 2],
}

impl Sum {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            within: Vec::new(),
            times: 0,
            nanos: 0,
            asked: [0; 2],
        }
    }
}

/// The first one has all others in it. They stay where they are: zones that are open have their number.
static SUMS: Mutex<Vec<Sum>> = Mutex::new(Vec::new());

fn sums() -> std::sync::MutexGuard<'static, Vec<Sum>> {
    let mut all = (SUMS.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
    if all.is_empty() {
        all.push(Sum::new(""));
    }
    all
}

/// Those that are open on one thread end in the opposite order.
pub struct Zone {
    at: usize,
    around: usize,
    asked: [u64; 2],
    begun: Instant,
    /// It belongs to its thread.
    here: PhantomData<*const ()>,
}

impl Zone {
    #[doc(hidden)]
    pub fn new(name: &'static str) -> Self {
        let around = OPEN.get();
        let mut all = sums();
        let known = all[around].within.iter().find(|at| all[**at].name == name);
        let at = known.copied().unwrap_or_else(|| {
            let at = all.len();
            all.push(Sum::new(name));
            all[around].within.push(at);
            at
        });
        drop(all);
        OPEN.set(at);
        Self {
            at,
            around,
            asked: ASKED.get(),
            begun: Instant::now(),
            here: PhantomData,
        }
    }

    pub fn end(self) {}
}

impl Drop for Zone {
    fn drop(&mut self) {
        let nanos = self.begun.elapsed().as_nanos() as u64;
        let asked = ASKED.get();
        OPEN.set(self.around);
        let mut all = sums();
        let sum = &mut all[self.at];
        sum.times += 1;
        sum.nanos += nanos;
        for (sum, (now, before)) in sum.asked.iter_mut().zip(asked.into_iter().zip(self.asked)) {
            *sum += now - before;
        }
    }
}

/// Begins to add up from nothing.
pub fn begin() {
    for sum in sums().iter_mut() {
        (sum.times, sum.nanos, sum.asked) = (0, 0, [0; 2]);
    }
}

/// What each zone took since [`begin`], divided by `parts`, with those within it below it. Only with
/// the feature `sums`.
pub fn summed(parts: usize) -> Option<String> {
    let all = sums();
    let mut text = String::new();
    let mut left: Vec<_> = all[0].within.iter().rev().map(|at| (*at, 0)).collect();
    while let Some((at, depth)) = left.pop() {
        let sum = &all[at];
        if sum.times == 0 {
            continue;
        }
        let each = |all: u64| all as f64 / parts.max(1) as f64;
        let _ = writeln!(
            text,
            "{:9.4} ms {:8.2} times {:9.1} asked for {:9.1} KB  {:depth$}{}",
            each(sum.nanos) * 1e-6,
            each(sum.times),
            each(sum.asked[0]),
            each(sum.asked[1]) * 1e-3,
            "",
            sum.name,
            depth = depth * 2
        );
        left.extend(sum.within.iter().rev().map(|at| (*at, depth + 1)));
    }
    Some(text)
}

/// A picture is done.
#[inline(always)]
pub fn frame() {}

/// A step of the game is done.
#[inline(always)]
pub fn step() {}

/// Shows what a GPU does.
#[derive(Default)]
pub struct Gpu(());

impl Gpu {
    /// Does nothing here.
    #[inline(always)]
    pub fn follow<Ask: FnMut() -> Option<u64>>(
        &mut self,
        _: &'static str,
        _: f32,
        _: impl FnOnce() -> Ask,
    ) {
    }

    #[inline(always)]
    pub fn show(&mut self, _: impl FnOnce() -> Vec<GpuPass>) {}
}
