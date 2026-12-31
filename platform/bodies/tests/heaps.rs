//! Heaps of hulls that fall from high up: they are not squeezed more than they must be, and once they
//! rest nothing is left deep in something else.

mod common;

use std::sync::Arc;

use bodies::body::BodyId;
use bodies::collide::convex;
use bodies::hull::Hull;
use bodies::manifold::{Cache, LocalManifold};
use bodies::shape::Shape;
use bodies::world::{NewBody, World};
use common::*;

/// Barrels with 24 sides and odd stones, 12 high over 5 by 5, between four walls.
fn heap_of_hulls(world: &mut World, seed: u64) -> Vec<(BodyId, Shape)> {
    let mut dice = Dice(seed);
    floor(world);
    for side in [-3.4, 3.4] {
        for (x, z) in [(side, 0.0), (0.0, side)] {
            let stands = NewBody {
                pose: at(x, 5.0, z),
                ..NewBody::default()
            };
            let half = if x == 0.0 {
                v(3.9, 5.0, 0.5)
            } else {
                v(0.5, 5.0, 3.9)
            };
            add(world, &stands, cube(half));
        }
    }
    let mut shapes = Vec::new();
    for i in 0..10 {
        let size = v(0.35, 0.35, 0.35) + v(dice.side(), dice.side(), dice.side()) * 0.12;
        let hull = if i % 2 == 0 {
            Hull::cylinder(0.75 * size.x, size.y, 24)
        } else {
            let points: Vec<_> = (0..8 + i)
                .map(|_| dice.way().normalize() * size.x)
                .collect();
            Hull::of(&points)
        };
        shapes.push(Shape::Hull(Arc::new(hull.expect("a hull"))));
    }
    let mut all = Vec::new();
    for i in 0..300 {
        let (x, z, y) = (i % 5, i / 5 % 5, i / 25);
        let mut pose = at(x as f32 - 2.0, 0.8 + 1.1 * y as f32, z as f32 - 2.0);
        pose.at += v(dice.side(), 0.0, dice.side()) * 0.05;
        pose.turn = dice.turn();
        let shape = shapes[i % shapes.len()].clone();
        all.push((add(world, &dynamic(pose), shape.clone()).0, shape));
    }
    all
}

/// How deep any two are in each other, for those that are deeper than a centimetre. Found from nothing,
/// so what the contacts remember does not matter.
fn depths(world: &World, all: &[(BodyId, Shape)]) -> Vec<f32> {
    let mut deep = Vec::new();
    for (i, (a, shape_a)) in all.iter().enumerate() {
        let a = world.body(*a).expect("it is there");
        for (b, shape_b) in &all[i + 1..] {
            let b = world.body(*b).expect("it is there");
            if a.centre.distance(b.centre) > a.outer + b.outer {
                continue;
            }
            let mut out = LocalManifold::default();
            let there = a.pose.seen(&b.pose);
            convex(shape_a, shape_b, &there, &mut Cache::Nothing, &mut out);
            let gap = out.points().iter().fold(0f32, |m, p| m.min(p.gap));
            if gap < -0.01 {
                deep.push(-gap);
            }
        }
    }
    deep
}

#[test]
fn a_heap_of_hulls_is_not_squeezed_and_rests_with_nothing_deep_in_it() {
    let (mut squeezed, mut left, mut deepest) = (0, 0, 0f32);
    for seed in 1..=4 {
        let mut world = world();
        let all = heap_of_hulls(&mut world, seed);
        for step in 0..900 {
            steps(&mut world, 1);
            if step < 180 && step % 2 == 0 {
                squeezed += depths(&world, &all).iter().filter(|&&d| d > 0.05).count();
            }
            if world.awake().next().is_none() {
                break;
            }
        }
        assert!(world.awake().next().is_none(), "seed {seed} never rests");
        let deep = depths(&world, &all);
        left += deep.len();
        deepest = deep.iter().fold(deepest, |m, &d| m.max(d));
    }
    println!("{squeezed} squeezed, {left} left deeper than 1 cm, the deepest {deepest}");
    // 1833 when what spins loses its pushes in each substep, and 0.063 when a contact does not notice that
    // its face is no longer where the two touch.
    assert!(squeezed < 1600, "{squeezed}");
    assert!(deepest < 0.04, "{deepest}");
}
