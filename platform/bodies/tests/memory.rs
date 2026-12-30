//! A step like the one before asks for no memory. In a file of its own, because the tests of one file
//! run at the same time in one program, and all are counted.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use bodies::body::BodyId;
use bodies::math::Vec3;
use common::*;

/// Counts what is asked for, by all threads.
struct Counting;

static ASKED: AtomicUsize = AtomicUsize::new(0);

// SAFETY: it hands everything on to the system's allocator as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ASKED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller keeps to the rules of `alloc`, which are the same here.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: it came from `System` with this layout.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

#[test]
fn a_step_like_the_last_asks_for_no_memory() {
    let mut world = world();
    heap(&mut world, 300, Vec3::ZERO);
    // Nothing may sleep, so that it has all its work to do.
    let all: Vec<BodyId> = world.bodies().map(|(id, _)| id).collect();
    for id in all {
        world.set_sleep(id, false, 0.05, 0.5).unwrap();
    }
    steps(&mut world, 500);
    let before = ASKED.load(Ordering::Relaxed);
    steps(&mut world, 20);
    let asked = ASKED.load(Ordering::Relaxed) - before;
    assert_eq!(asked, 0);
}
