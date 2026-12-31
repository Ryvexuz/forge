//! Heaps of hulls that fall from high up: they are not squeezed more than they must be, and once they
//! rest every contact knows how deep it is.

use std::sync::Arc;

use crate::common::*;
use bodies::body::BodyId;
use bodies::collide::convex;
use bodies::contact::Contact;
use bodies::hull::Hull;
use bodies::manifold::{Cache, LocalManifold};
use bodies::shape::Shape;
use bodies::world::{NewBody, World};
use threads::Pool;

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

/// Which two are deeper than a centimetre in each other, and how deep. Found from nothing, so what the
/// contacts remember does not matter.
fn depths(world: &World, all: &[(BodyId, Shape)]) -> Vec<([BodyId; 2], f32)> {
    let mut deep = Vec::new();
    for (i, (id_a, shape_a)) in all.iter().enumerate() {
        let a = world.body(*id_a).expect("it is there");
        for (id_b, shape_b) in &all[i + 1..] {
            let b = world.body(*id_b).expect("it is there");
            if a.centre.distance(b.centre) > a.outer + b.outer {
                continue;
            }
            let mut out = LocalManifold::default();
            let there = a.pose.seen(&b.pose);
            convex(shape_a, shape_b, &there, &mut Cache::Nothing, &mut out);
            let gap = out.points().iter().fold(0f32, |m, p| m.min(p.gap));
            if gap < -0.01 {
                deep.push(([*id_a, *id_b], -gap));
            }
        }
    }
    deep
}

/// How deep the contact of these two says that they are.
fn known(world: &World, [a, b]: [BodyId; 2]) -> f32 {
    let names = |c: &&Contact| c.bodies.contains(&(b.index() as u32));
    let contact = world.contacts_of(a).find(names).expect("they touch");
    let gaps = contact.manifold.points().iter().map(|p| p.gap);
    -gaps.fold(0f32, f32::min)
}

/// How deep the deepest are at rest is up to the load: a stone of 16 kg under 700 kg of barrels sinks
/// 4 cm into them, as contacts of loose bodies are soft. But what does not know how deep it is
/// never gets out.
#[test]
fn a_heap_of_hulls_is_not_squeezed_and_knows_how_deep_it_is_at_rest() {
    // How the first four are squeezed on their way down, and how all lie in the end.
    const LOOKED_AT: usize = 4;
    let heaps = Pool::new(6).each(16, |i| {
        let seed = i as u64 + 1;
        let (mut squeezed, mut deepest, mut missed) = (0, 0f32, 0f32);
        let mut world = world();
        let all = heap_of_hulls(&mut world, seed);
        for step in 0..900 {
            steps(&mut world, 1);
            if i < LOOKED_AT && step < 180 && step % 2 == 0 {
                squeezed += depths(&world, &all)
                    .iter()
                    .filter(|(_, d)| *d > 0.05)
                    .count();
            }
            if world.awake().next().is_none() {
                break;
            }
        }
        assert!(world.awake().next().is_none(), "seed {seed} never rests");
        let deep = depths(&world, &all);
        for &(pair, depth) in &deep {
            deepest = deepest.max(depth);
            missed = missed.max(depth - known(&world, pair));
        }
        (squeezed, deep.len(), deepest, missed)
    });
    let squeezed: usize = heaps.iter().map(|h| h.0).sum();
    let left: usize = heaps.iter().map(|h| h.1).sum();
    let deepest = heaps.iter().map(|h| h.2).fold(0f32, f32::max);
    let missed =
        |heaps: &[(usize, usize, f32, f32)]| heaps.iter().map(|h| h.3).fold(0f32, f32::max);
    let (missed, worst) = (missed(&heaps[..LOOKED_AT]), missed(&heaps));
    let unaware = heaps.iter().filter(|h| h.3 >= 0.01).count();
    println!(
        "{squeezed} squeezed, {left} left deeper than 1 cm, the deepest {deepest}, {worst} of it unknown"
    );
    // 1833 when what spins loses its pushes in each substep.
    assert!(squeezed < 1600, "{squeezed}");
    assert!(missed < 0.01, "{missed}");
    // Three of 320 heaps are. It was one in five when what creeps kept its points for as long as what
    // falls.
    assert!(unaware <= 1, "{unaware}");
}
