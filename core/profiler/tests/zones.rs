//! The same code works with the feature and without it.

use std::cell::Cell;

use profiler::{Gpu, GpuPass};

profiler::follow_memory!();

fn work(depth: u32) -> u32 {
    profiler::zone!("work");
    profiler::plot!("depth", depth);
    let inner = profiler::open!("inner");
    let below = if depth == 0 { 0 } else { work(depth - 1) };
    inner.end();
    below + 1
}

#[test]
fn zones_go_into_each_other_on_any_thread() {
    let one = || {
        let steps = (0..10).map(|_| {
            let done = work(5);
            profiler::step();
            done
        });
        steps.sum::<u32>()
    };
    std::thread::scope(|scope| {
        let all: Vec<_> = (0..4).map(|_| scope.spawn(one)).collect();
        for thread in all {
            assert_eq!(thread.join().unwrap(), 60);
        }
    });
    profiler::frame();
}

/// Reading the times of a GPU back costs time, so nobody does while nobody looks.
#[test]
fn passes_are_only_asked_for_while_the_profiler_is_connected() {
    let asked = Cell::new(0);
    let passes = || {
        asked.set(asked.get() + 1);
        let pass = |name, begin, end| GpuPass { name, begin, end };
        vec![pass("depth", 10, 20), pass("solid", 15, 40)]
    };
    let mut gpu = Gpu::default();
    let clock = || {
        asked.set(asked.get() + 1);
        || Some(5)
    };
    gpu.follow("test", 1.0, clock);
    gpu.show(passes);
    assert_eq!(asked.get(), 0);
}

#[cfg(all(feature = "sums", not(feature = "tracy")))]
#[test]
fn sums_have_those_within_them() {
    fn outer() {
        profiler::zone!("outer of sums");
        let inner = profiler::open!("inner of sums");
        std::hint::black_box(vec![1_u8; 3000]);
        inner.end();
    }
    (0..4).for_each(|_| outer());
    let text = profiler::summed(2).unwrap();
    let at = |name: &str| text.lines().position(|line| line.ends_with(name)).unwrap();
    assert_eq!(at("  outer of sums") + 1, at("    inner of sums"));
    let inner = text.lines().nth(at("inner of sums")).unwrap();
    assert!(
        inner.contains("2.00 times") && inner.contains("2.0 asked for"),
        "{text}"
    );
}

#[cfg(not(any(feature = "sums", feature = "tracy")))]
#[test]
fn nothing_is_left_without_the_feature() {
    assert_eq!(size_of::<profiler::Zone>() + size_of::<Gpu>(), 0);
    let once = Cell::new(0);
    #[allow(unused)]
    let count = || {
        once.set(once.get() + 1);
        once.get()
    };
    profiler::plot!("never worked out", count());
    assert_eq!(once.get(), 0);
}
