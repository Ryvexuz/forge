//! A step like the one before asks for no memory. In a file of its own, because the tests of one file
//! run at the same time in one program, and all are counted.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use bodies::body::BodyId;
use bodies::math::Vec3;
use bodies::world::World;
use common::*;
use threads::Pool;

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

fn asked_by(world: &mut World, count: usize) -> usize {
    let before = ASKED.load(Ordering::Relaxed);
    steps(world, count);
    ASKED.load(Ordering::Relaxed) - before
}

/// One test for all, because two at once would count each other.
#[test]
fn a_step_like_the_last_asks_for_no_memory() {
    for threads in [1, 4] {
        let mut world = world_with(if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        });
        heap(&mut world, 300, Vec3::ZERO);
        // Nothing may sleep, so that it has all its work to do.
        let all: Vec<BodyId> = world.bodies().map(|(id, _)| id).collect();
        for id in all {
            world.set_sleep(id, false, 0.05, 0.5).unwrap();
        }
        steps(&mut world, 500);
        let asked = asked_by(&mut world, 128);
        // Calling a helper of the solver takes three small pieces, and all of them share one. The
        // queue of a pool asks for 63 places at a time. Nothing depends on how much there is to do.
        let helpers = threads - 1;
        let calls = if helpers > 0 {
            128 * (3 * helpers + 1) + 8
        } else {
            0
        };
        assert!(asked <= calls, "{asked} times on {threads} threads");
    }
}
