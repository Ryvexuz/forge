//! What was put into something else comes out of it again, but is not shot out.

use crate::common::*;
use bodies::body::BodyId;
use bodies::joint::{Fixed, JointKind};
use bodies::math::Vec3;
use bodies::world::{NewBody, NewJoint, World};

const HALF: Vec3 = Vec3::new(0.2, 0.095, 0.1);

fn post(world: &mut World, x: f32) {
    let post = NewBody {
        pose: at(x, 1.0, 0.0),
        ..NewBody::default()
    };
    add(world, &post, cube(v(0.4, 1.0, 0.4)));
}

/// Half the mass times the speed squared of all, in joules. They hardly turn.
fn moving(world: &World, all: &[BodyId]) -> f32 {
    let one = |&body: &BodyId| {
        let body = world.body(body).expect("a body");
        0.5 * body.velocity.length_sq() / body.inverse_mass
    };
    all.iter().map(one).sum()
}

/// Bricks in a gap that is so much too narrow for them on each side, where nothing pulls or pushes.
fn jammed(too_much: f32) -> (World, Vec<BodyId>) {
    let mut world = world();
    world.set_gravity(Vec3::ZERO).expect("no gravity");
    let count = 9;
    let wide = 2.0 * HALF.x * count as f32;
    for side in [-1.0, 1.0] {
        post(&mut world, side * (0.5 * wide + 0.4 - too_much));
    }
    let bricks = (0..count).map(|i| {
        let x = (i as f32 + 0.5) * 2.0 * HALF.x - 0.5 * wide;
        add(&mut world, &dynamic(at(x, 1.0, 0.0)), cube(HALF)).0
    });
    let bricks = bricks.collect();
    (world, bricks)
}

/// Foundry's walls are 3.4 m wide and stand in gaps of 3.2 m. Once their bricks were loose the pillars drove them
/// together, and a wall burst with a seventh more than the blast had given it.
#[test]
fn bricks_that_are_too_many_for_their_gap_are_not_shot_out_of_it() {
    let (mut world, bricks) = jammed(0.1);
    let mut most = 0.0f32;
    for _ in 0..60 {
        steps(&mut world, 1);
        most = most.max(moving(&world, &bricks));
    }
    println!("{most} J");
    assert!(most < 2.0, "{most} J from nowhere");
}

/// After how many steps a brick is out of a post that it was put 10 cm into, alone or joined to another one.
fn out_after(joined: bool) -> Option<usize> {
    let mut world = world();
    world.set_gravity(Vec3::ZERO).expect("no gravity");
    post(&mut world, 0.0);
    let brick = add(&mut world, &dynamic(at(0.5, 1.0, 0.0)), cube(HALF)).0;
    if joined {
        let other = add(&mut world, &dynamic(at(0.9, 1.0, 0.0)), cube(HALF)).0;
        let ends = [at(HALF.x, 0.0, 0.0), at(-HALF.x, 0.0, 0.0)];
        let joint = NewJoint::new(Some(brick), other, ends, JointKind::Fixed(Fixed::new()));
        world.add_joint(&joint).expect("a joint");
    }
    (0..180).find(|_| {
        steps(&mut world, 1);
        let body = world.body(brick).expect("a brick");
        body.pose.at.x - HALF.x > 0.4 - 0.01
    })
}

#[test]
fn what_was_put_into_a_post_leaves_it_slowly() {
    let out = out_after(false);
    assert!(out.is_some_and(|step| (15..60).contains(&step)), "{out:?}");
}

/// A cape in which limbs appear as somebody falls has to get out from between them at once.
#[test]
fn what_has_joints_is_driven_out_as_fast_as_ever() {
    let out = out_after(true);
    assert!(out.is_some_and(|step| step < 10), "{out:?}");
}

/// What sinks in by its own speed is no such thing: it is driven out as fast as ever.
#[test]
fn what_falls_onto_something_is_not_let_into_it() {
    let mut world = world();
    floor(&mut world);
    let brick = add(&mut world, &dynamic(at(0.0, 3.0, 0.0)), cube(HALF)).0;
    (world.set_velocity(brick, v(0.0, -9.0, 0.0), Vec3::ZERO)).expect("a throw");
    let mut deepest = 0.0f32;
    for _ in 0..60 {
        steps(&mut world, 1);
        deepest = deepest.max(HALF.y - height(&world, brick));
    }
    println!("{deepest} m deep");
    assert!(deepest < 0.01 && (height(&world, brick) - HALF.y).abs() < 0.006);
}
