//! A step like the one before asks for no memory. In a file of its own, because the tests of one file
//! run at the same time in one program, and all are counted.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::math::{Pose, Vec3};
use bodies::shape::Shape;
use bodies::surface::{Height, Mesh};
use bodies::world::{NewBody, NewCollider, World};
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

/// Meshes with a height field beside them, all with hills and three materials, and `count` things on it.
fn hills(world: &mut World, count: usize) {
    let height = |x: usize, z: usize| 0.15 * ((x * 7 + z * 5) % 4) as f32;
    let materials = vec![Material::default(); 3];
    let mut stand = |shape, at| {
        let ground = NewBody {
            pose: at,
            ..NewBody::default()
        };
        let ground = world.add_body(&ground).unwrap();
        let new = NewCollider {
            materials: materials.clone(),
            ..NewCollider::new(shape)
        };
        world.add_collider(ground, &new).unwrap();
    };
    let corners: Vec<Vec3> = (0..21 * 21)
        .map(|i| v((i % 21) as f32, height(i % 21, i / 21), (i / 21) as f32))
        .collect();
    let mut triangles = Vec::new();
    for i in (0..20u32).flat_map(|z| (0..20).map(move |x| z * 21 + x)) {
        triangles.extend([[i, i + 21, i + 1], [i + 22, i + 1, i + 21]]);
    }
    let of: Vec<u16> = (0..triangles.len()).map(|i| (i % 3) as u16).collect();
    for (part, of) in triangles.chunks(200).zip(of.chunks(200)) {
        let mesh = Arc::new(Mesh::with_materials(&corners, part, of).unwrap());
        let scale = Vec3::ONE;
        stand(Shape::Mesh { mesh, scale }, at(-20.0, 0.0, -10.0));
    }
    let heights: Vec<f32> = (0..21 * 21).map(|i| height(i % 21, i / 21)).collect();
    let field = Height::new(&heights, 21, v(20.0, 1.0, 20.0)).unwrap();
    let field = field.with_materials(|x, z| ((x + z) % 3) as u16);
    stand(Shape::Height(Arc::new(field)), at(10.0, 0.0, 0.0));
    let mut dice = Dice(5);
    for i in 0..count {
        let shape = match i % 3 {
            0 => ball(0.3),
            1 => capsule(0.4, 0.2),
            _ => cube(v(0.5, 0.2, 0.3)),
        };
        let place = v(15.0 * dice.side(), 1.5, 8.0 * dice.side());
        add(world, &dynamic(Pose::new(place, dice.turn())), shape);
    }
}

/// Lets each thread of the pool find room for what it keeps for itself. While the computer is busy with
/// other things, a helper may come to its first contact only after hundreds of steps.
fn everyone_begins(pool: &Pool) {
    let all_there = Barrier::new(pool.size());
    pool.each(pool.size(), |_| {
        // Nobody goes on before each has one, so nobody takes two.
        all_there.wait();
        let mut world = world_with(Pool::one());
        hills(&mut world, 200);
        steps(&mut world, 60);
    });
}

/// One test for all, because two at once would count each other.
#[test]
fn a_step_like_the_last_asks_for_no_memory() {
    for (threads, on_hills) in [(1, false), (4, false), (1, true), (4, true)] {
        let pool = if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        };
        everyone_begins(&pool);
        let mut world = world_with(pool);
        if on_hills {
            hills(&mut world, 200);
        } else {
            heap(&mut world, 300, Vec3::ZERO);
        }
        // Nothing may sleep, so that it has all its work to do.
        let all: Vec<BodyId> = world.bodies().map(|(id, _)| id).collect();
        for &id in &all {
            world.set_sleep(id, false, 0.05, 0.5).unwrap();
        }
        steps(&mut world, 400);
        // The heap never quite stops, so that one more pair may touch than ever before, and a list that
        // is full grows. With fewer bodies all lists have been longer than they have to be.
        let loose = |id: &&BodyId| world.body(**id).is_some_and(|b| b.kind == Kind::Dynamic);
        let gone: Vec<BodyId> = all.iter().filter(loose).step_by(10).copied().collect();
        for id in gone {
            world.remove_body(id).unwrap();
        }
        steps(&mut world, 100);
        let asked = asked_by(&mut world, 128);
        // Calling a helper of the solver takes three small pieces, and all of them share one. The
        // queue of a pool asks for 63 places at a time. Nothing depends on how much there is to do.
        let helpers = threads - 1;
        let calls = if helpers > 0 {
            128 * (3 * helpers + 1) + 8
        } else {
            0
        };
        assert!(
            asked <= calls,
            "{asked} times on {threads} threads, on hills: {on_hills}"
        );
    }
}
