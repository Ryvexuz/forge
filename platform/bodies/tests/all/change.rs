//! What changes while the world goes on: who passes through whom, and the shape of a collider.

use std::sync::Arc;

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::collider::ColliderId;
use bodies::events::Event;
use bodies::math::{Aabb, Vec3};
use bodies::shape::Shape;
use bodies::surface::Height;
use bodies::world::{Error, NewBody, NewCollider, Weight, World};

/// How many contacts began and ended in so many steps.
fn news(world: &mut World, count: usize) -> [usize; 2] {
    let mut news = [0; 2];
    for _ in 0..count {
        world.step(DT).unwrap();
        world.check();
        for event in world.events() {
            match event {
                Event::Began { .. } => news[0] += 1,
                Event::Ended { .. } => news[1] += 1,
                _ => {}
            }
        }
    }
    news
}

fn awake(world: &World, body: BodyId) -> bool {
    world.body(body).unwrap().is_awake()
}

/// A box on another on the floor, both asleep.
fn two_boxes(world: &mut World) -> [(BodyId, ColliderId); 2] {
    let half = Vec3::splat(0.5);
    let both = [0.5, 1.5].map(|y| add(world, &dynamic(at(0.0, y, 0.0)), cube(half)));
    steps(world, 120);
    assert!(both.iter().all(|&(body, _)| !awake(world, body)));
    both
}

#[test]
fn two_pass_through_each_other_until_told_otherwise() {
    let mut world = world();
    let floor = floor(&mut world);
    let [(low, _), (high, _)] = two_boxes(&mut world);
    world.set_passing(high, low, true).unwrap();
    assert!(world.passes(low, high) && world.passes(high, low) && !world.passes(low, floor));
    // It falls through the other, and the floor still holds both.
    assert_eq!(news(&mut world, 150), [1, 1]);
    assert!((height(&world, high) - 0.5).abs() < 0.01 && (height(&world, low) - 0.5).abs() < 0.01);
    assert!(!awake(&world, high));
    // Asleep in the same place, they find each other and get out.
    world.set_passing(low, high, false).unwrap();
    let [began, _] = news(&mut world, 300);
    let [a, b] = [low, high].map(|body| world.body(body).unwrap().pose.at);
    assert!(began > 0 && (a - b).length() > 0.98, "{a:?} {b:?}");
}

#[test]
fn what_flies_fast_passes_as_well() {
    let mut world = world();
    let wall = NewBody::default();
    let (wall, _) = add(&mut world, &wall, cube(v(0.05, 3.0, 3.0)));
    for (pass, bullet) in [(true, false), (true, true), (false, false), (false, true)] {
        let ball_at = NewBody {
            velocity: v(200.0, 0.0, 0.0),
            gravity_scale: 0.0,
            bullet,
            ..dynamic(at(-2.0, 0.0, 0.0))
        };
        let (thrown, _) = add(&mut world, &ball_at, ball(0.1));
        world.set_passing(thrown, wall, pass).unwrap();
        steps(&mut world, 10);
        let x = world.body(thrown).unwrap().pose.at.x;
        assert_eq!(x > 1.0, pass, "{x}, bullet: {bullet}");
        world.remove_body(thrown).unwrap();
        world.check();
    }
}

#[test]
fn whoever_comes_after_one_that_passed_does_not() {
    let mut world = world();
    let floor = floor(&mut world);
    let first = add(&mut world, &dynamic(at(0.0, 0.5, 0.0)), ball(0.5)).0;
    world.set_passing(floor, first, true).unwrap();
    world.remove_body(first).unwrap();
    let second = add(&mut world, &dynamic(at(0.0, 0.5, 0.0)), ball(0.5)).0;
    assert_eq!(first.index(), second.index());
    assert!(!world.passes(first, floor) && !world.passes(second, floor));
    steps(&mut world, 60);
    assert!((height(&world, second) - 0.5).abs() < 0.01);
    assert_eq!(world.set_passing(first, floor, true), Err(Error::Unknown));
    assert!(world.set_passing(floor, floor, true).is_err());
    world.check();
}

#[test]
fn who_ducks_keeps_the_ground() {
    let mut world = world();
    floor(&mut world);
    for (tall, small) in [
        (cube(v(0.3, 0.9, 0.3)), cube(v(0.3, 0.5, 0.3))),
        (capsule(0.6, 0.3), capsule(0.2, 0.3)),
        (ball(0.9), ball(0.5)),
    ] {
        let (body, collider) = add(&mut world, &dynamic(at(0.0, 0.9, 0.0)), tall.clone());
        // Upright all the time.
        world.set_locked(body, 0b11_1000).unwrap();
        steps(&mut world, 120);
        assert!(!awake(&world, body));
        // The feet stay where they are.
        world
            .set_shape(collider, small, Weight::Mass(80.0))
            .unwrap();
        world.set_pose(body, at(0.0, 0.5, 0.0)).unwrap();
        world.check();
        assert_eq!(news(&mut world, 120), [0, 0], "it lost the ground");
        assert!((height(&world, body) - 0.5).abs() < 0.01);
        assert!((world.body(body).unwrap().inverse_mass * 80.0 - 1.0).abs() < 1e-5);
        // And up again without being told where to be: the ground lifts it.
        world.set_shape(collider, tall, Weight::Mass(80.0)).unwrap();
        assert_eq!(news(&mut world, 240), [0, 0], "it lost the ground");
        let stands = height(&world, body);
        assert!((stands - 0.9).abs() < 0.02, "{stands}");
        assert!(world.collider(collider).is_some());
        world.remove_body(body).unwrap();
    }
}

#[test]
fn what_lies_on_something_that_changes_follows() {
    let mut world = world();
    floor(&mut world);
    let [(low, collider), (high, _)] = two_boxes(&mut world);
    // Half as high: the upper one wakes and comes down.
    let flat = cube(v(0.5, 0.25, 0.5));
    let weight = Weight::Density(1000.0);
    world.set_shape(collider, flat, weight).unwrap();
    news(&mut world, 150);
    assert!((height(&world, low) - 0.25).abs() < 0.01);
    assert!((height(&world, high) - 1.0).abs() < 0.02);
    // Another kind of shape is felt anew, by the same collider.
    let [began, ended] = {
        let ball = ball(0.4);
        world.set_shape(collider, ball, weight).unwrap();
        world.set_velocity(low, Vec3::ZERO, Vec3::ZERO).unwrap();
        news(&mut world, 5)
    };
    assert!(began > 0 && ended == 2, "{began} {ended}");
    assert_eq!(world.owner(collider), Some(low));
}

#[test]
fn ground_changes_under_those_that_sleep() {
    let mut world = world();
    let ground = |height: f32| {
        let heights = [height; 9];
        Shape::Height(Arc::new(
            Height::new(&heights, 3, v(10.0, 1.0, 10.0)).unwrap(),
        ))
    };
    let below = world.add_body(&NewBody::default()).unwrap();
    let new = NewCollider::new(ground(1.0));
    let collider = world.add_collider(below, &new).unwrap();
    let (body, own) = add(
        &mut world,
        &dynamic(at(0.0, 1.5, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    steps(&mut world, 120);
    assert!(!awake(&world, body) && (height(&world, body) - 1.5).abs() < 0.01);
    let weight = Weight::Density(1000.0);
    world.set_shape(collider, ground(0.5), weight).unwrap();
    news(&mut world, 150);
    assert!(!awake(&world, body) && (height(&world, body) - 1.0).abs() < 0.01);
    // What cannot be is an error and changes nothing.
    let before = world.collider(own).unwrap().clone();
    assert!(world.set_shape(own, ground(0.0), weight).is_err());
    assert!(world.set_shape(own, ball(-1.0), weight).is_err());
    assert_eq!(world.collider(own), Some(&before));
    assert!(!awake(&world, body));
    assert_eq!(world.body(below).unwrap().kind, Kind::Static);
}

/// A crate that a hand carried and lets go of flies on, and what pushes it then counts.
#[test]
fn what_is_let_go_after_it_was_carried_flies_on() {
    for speed in [0.3, 3.0, 12.0] {
        for more in [0.0, 10.0] {
            let mut world = world();
            let hand = NewBody {
                kind: Kind::Kinematic,
                ..dynamic(at(0.0, 5.0, 0.0))
            };
            let (body, _) = add(&mut world, &hand, cube(Vec3::splat(0.2)));
            for i in 1..=10 {
                let to = at(speed * DT * i as f32, 5.0, 0.0);
                world.carry(body, to).unwrap();
                steps(&mut world, 1);
            }
            world.set_kind(body, Kind::Dynamic).unwrap();
            let mass = 1.0 / world.body(body).unwrap().inverse_mass;
            world.push(body, Vec3::X * (more * mass), None).unwrap();
            steps(&mut world, 1);
            let now = world.body(body).unwrap().velocity.x;
            let wanted = speed + more;
            assert!(
                (now - wanted).abs() < 1e-3 * wanted,
                "{now} m/s of {wanted}"
            );
        }
    }
}

/// With one thing alone the tree is a single leaf, with nothing next to it.
#[test]
fn whoever_asks_without_end_finds_all() {
    for count in [0, 1, 2, 3, 9] {
        let mut world = world();
        for i in 0..count {
            let place = NewBody {
                pose: at(4.0 * i as f32, 0.0, 0.0),
                ..NewBody::default()
            };
            add(&mut world, &place, cube(Vec3::splat(1.0)));
        }
        steps(&mut world, 1);
        let mut found = Vec::new();
        let small = cube(Vec3::splat(0.1));
        for reach in [f32::INFINITY, f32::MAX, 1e30] {
            let space = world.space();
            space.overlaps(&small, &at(0.0, 5.0, 0.0), reach, |_, _| true, &mut found);
            assert_eq!(found.len(), count, "within {reach} m");
            let near = space.closest(Vec3::Y * 5.0, reach, |_, _| true);
            assert_eq!(near.is_some(), count > 0, "within {reach} m");
        }
        let all = Aabb::new(Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY));
        world.space().in_box(&all, |_, _| true, &mut found);
        assert_eq!(found.len(), count, "in a box without end");
    }
}
