//! Grains, dice, coins and ships: what a turn weighs goes with the fifth power of the size, so these
//! numbers are very small and very large.

use std::sync::Arc;

use crate::common::*;
use bodies::joint::{Ball, Fixed, Free, Hinge, JointKind, Slider, SwingTwist};
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
use bodies::round::Round;
use bodies::shape::Shape;
use bodies::surface::{Height, Mesh};
use bodies::tuning::SURFACE_REST;
use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};

/// Edge in metres and mass in kilograms.
const THINGS: [(f32, f32); 9] = [
    (0.0025, 1e-5),
    (0.004, 2e-4),
    (0.016, 0.004),
    (0.05, 0.02),
    (1.0, 1e-6),
    (1.0, 1000.0),
    (20.0, 1e8),
    (100.0, 1e10),
    (200.0, 1e11),
];

fn weighing(shape: Shape, mass: f32) -> NewCollider {
    NewCollider {
        weight: Weight::Mass(mass),
        ..NewCollider::new(shape)
    }
}

/// When their inertia was given up as nothing, dice came down on a corner and stood on it.
#[test]
fn dice_of_any_size_come_to_rest_on_a_face() {
    for (size, mass) in THINGS {
        for start in 0..6 {
            let mut world = world();
            let ground = NewBody {
                pose: at(0.0, -size, 0.0),
                ..NewBody::default()
            };
            add(&mut world, &ground, cube(v(5.0, 1.0, 5.0) * size));
            let axis = v(1.0, 0.1 * start as f32, 0.3).normalize();
            let turn = quat_from_axis_angle(axis, 0.4 + 0.11 * start as f32);
            let body = world
                .add_body(&dynamic(Pose::new(v(0.0, 1.5 * size, 0.0), turn)))
                .unwrap();
            let shape = cube(Vec3::splat(0.5 * size));
            world.add_collider(body, &weighing(shape, mass)).unwrap();
            // Large things fall and tip over as slowly as their size asks for.
            steps(&mut world, 240 + (120.0 * size.sqrt()) as usize);
            let pose = world.body(body).unwrap().pose;
            let faces = [Vec3::X, Vec3::Y, Vec3::Z].map(|side| pose.way(side).y.abs());
            let flat = faces.into_iter().fold(0.0, f32::max);
            assert!(flat > 0.999, "{size} m, {mass} kg, start {start}: {flat}");
        }
    }
}

#[test]
fn a_push_at_its_side_turns_a_thing_of_any_size() {
    for (size, mass) in THINGS {
        let config = Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        };
        let mut world = World::new(config).unwrap();
        let body = world.add_body(&dynamic(Pose::IDENTITY)).unwrap();
        let shape = cube(Vec3::splat(0.5 * size));
        world.add_collider(body, &weighing(shape, mass)).unwrap();
        let push = Vec3::Y * (mass * size);
        let side = Vec3::X * (0.5 * size);
        world.push(body, push, Some(side)).unwrap();
        // The impulse times half the size, by a sixth of mass times size squared.
        let spin = world.body(body).unwrap().spin;
        assert!((spin.z - 3.0).abs() < 1e-4, "{size} m, {mass} kg: {spin:?}");
    }
}

/// How a book turns over in the air does not depend on how large and heavy it is.
#[test]
fn uneven_things_of_any_size_tumble_alike() {
    let turns = |size: f32, mass: f32, start: usize| -> Quat {
        let config = Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        };
        let mut world = World::new(config).unwrap();
        let body = NewBody {
            spin: v(0.1 * start as f32 - 0.3, 6.0, 0.2 + 0.05 * start as f32),
            // A grain that turns is as slow as one that rests.
            may_sleep: false,
            ..dynamic(Pose::IDENTITY)
        };
        let body = world.add_body(&body).unwrap();
        let shape = cube(v(0.5, 0.3, 0.2) * size);
        world.add_collider(body, &weighing(shape, mass)).unwrap();
        steps(&mut world, 120);
        world.body(body).unwrap().pose.turn
    };
    for start in 0..6 {
        let usual = turns(1.0, 10.0, start);
        for (size, mass) in THINGS {
            let off = (turns(size, mass, start).dot(usual).abs() - 1.0).abs();
            assert!(off < 1e-3, "{size} m, {mass} kg, start {start}: {off}");
        }
    }
}

/// Without gravity the same thing in another size and of another mass moves alike.
#[test]
fn joints_hold_things_of_any_size() {
    let mut hinge = Hinge::new();
    hinge.limits = Some([-0.5, 0.5]);
    let kinds = [
        ("fixed", JointKind::Fixed(Fixed::new())),
        ("ball", JointKind::Ball(Ball::new())),
        ("hinge", JointKind::Hinge(hinge)),
        ("slider", JointKind::Slider(Slider::new())),
        (
            "swing",
            JointKind::SwingTwist(SwingTwist::circular(0.4, [-0.3, 0.3])),
        ),
        ("free", JointKind::Free(Box::new(Free::new()))),
    ];
    for (name, kind) in kinds {
        // One pair is solved by itself, and many are solved eight at once.
        for pairs in [1, 9] {
            let run = |size: f32, mass: f32| -> Vec<(Vec3, Quat)> {
                let config = Config {
                    gravity: Vec3::ZERO,
                    ..Config::default()
                };
                let mut world = World::new(config).unwrap();
                let mut all = Vec::new();
                for pair in 0..pairs {
                    let aside = 5.0 * size * pair as f32;
                    let some = 0.1 * pair as f32;
                    let two = [-1.0f32, 1.0].map(|side| {
                        let body = NewBody {
                            velocity: v(0.1 + 0.3 * some, 0.4 * side, 0.1 * side) * size,
                            spin: v(0.4, side * (1.0 + some), 2.0 * side),
                            may_sleep: false,
                            ..dynamic(at(0.6 * side * size, 0.0, aside))
                        };
                        let body = world.add_body(&body).unwrap();
                        let shape = cube(v(0.5, 0.3, 0.2) * size);
                        world.add_collider(body, &weighing(shape, mass)).unwrap();
                        body
                    });
                    let frames = [0.6, -0.6].map(|x| at(x * size, 0.0, 0.0));
                    let joint = NewJoint::new(Some(two[0]), two[1], frames, kind.clone());
                    world.add_joint(&joint).unwrap();
                    all.push((two, aside));
                }
                steps(&mut world, 60);
                let place = |world: &World, id, aside: f32| {
                    let pose = world.body(id).unwrap().pose;
                    ((pose.at - Vec3::Z * aside) * (1.0 / size), pose.turn)
                };
                all.iter()
                    .flat_map(|&(two, aside)| two.map(|id| place(&world, id, aside)))
                    .collect()
            };
            let usual = run(1.0, 10.0);
            for (size, mass) in THINGS {
                for (i, (is, right)) in run(size, mass).iter().zip(&usual).enumerate() {
                    // The friction of a socket is that of one of 2.5 cm, whatever hangs on it.
                    let near = if size < 0.01 { 0.02 } else { 0.01 };
                    let off = is.0.distance(right.0);
                    let turned = (is.1.dot(right.1).abs() - 1.0).abs();
                    assert!(
                        off < near && turned < 0.3 * near,
                        "{name}, {pairs} pairs, {size} m, {mass} kg, body {i}: {off} {turned}"
                    );
                }
            }
        }
    }
}

/// Under a tower or a heap of dice, with its top at zero.
fn table(world: &mut World, kind: usize) {
    const CELLS: usize = 20;
    let (at_y, shape) = match kind {
        0 => (-0.5, cube(v(1.0, 0.5, 1.0))),
        1 => {
            let corner = |i: usize| {
                let (x, z) = (i % (CELLS + 1), i / (CELLS + 1));
                v(0.1 * x as f32 - 1.0, 0.0, 0.1 * z as f32 - 1.0)
            };
            let corners: Vec<Vec3> = (0..(CELLS + 1) * (CELLS + 1)).map(corner).collect();
            let triangles: Vec<[u32; 3]> = (0..CELLS * CELLS)
                .flat_map(|i| {
                    let a = (i / CELLS * (CELLS + 1) + i % CELLS) as u32;
                    let c = a + CELLS as u32 + 1;
                    [[a, c, a + 1], [c + 1, a + 1, c]]
                })
                .collect();
            let mesh = Arc::new(Mesh::new(&corners, &triangles).unwrap());
            let scale = Vec3::ONE;
            (0.0, Shape::Mesh { mesh, scale })
        }
        _ => {
            let heights = [0.0; (CELLS + 1) * (CELLS + 1)];
            let flat = Height::new(&heights, CELLS + 1, v(2.0, 1.0, 2.0)).unwrap();
            (0.0, Shape::Height(Arc::new(flat)))
        }
    };
    let stands = NewBody {
        pose: at(0.0, at_y, 0.0),
        ..NewBody::default()
    };
    add(world, &stands, shape);
}

/// Ten dice on each other, none quite above the next. Box3D and Rapier drop all up to 20 mm, with four substeps
/// and, but for some of 20 mm in Rapier, with eight. Ours of 5 and 10 mm fall with four too: contacts can only
/// be as firm as the substeps are short.
#[test]
fn towers_of_dice_stand() {
    for (size, substeps) in [(0.005, 8), (0.01, 8), (0.016, 4), (0.02, 4), (0.05, 4)] {
        for (mass, kind, start) in each_table() {
            let config = Config {
                substeps,
                ..Config::default()
            };
            let mut world = World::new(config).unwrap();
            table(&mut world, kind);
            let mut dice = Dice(start);
            // Things rest a little above triangles.
            let up = if kind == 0 { 0.0 } else { SURFACE_REST };
            let foot = v(0.03 * dice.side(), up, 0.03 * dice.side());
            let shape = cube(Vec3::splat(0.5 * size));
            let all: Vec<_> = (0..10)
                .map(|i| {
                    let off = v(
                        0.03 * dice.side(),
                        0.5 + 1.01 * i as f32,
                        0.03 * dice.side(),
                    );
                    let turn = quat_from_axis_angle(Vec3::Y, 0.04 * dice.side());
                    let pose = Pose::new(foot + off * size, turn);
                    let body = world.add_body(&dynamic(pose)).unwrap();
                    world
                        .add_collider(body, &weighing(shape.clone(), mass))
                        .unwrap();
                    (body, pose.at)
                })
                .collect();
            steps(&mut world, 120);
            let name = format!("{size} m, {mass} kg, table {kind}, start {start}");
            assert!(world.awake().next().is_none(), "{name} never rests");
            for (body, was) in all {
                let off = world.body(body).unwrap().pose.at.distance(was) / size;
                assert!(off < 0.8, "{name}: moved {off} of its width");
            }
        }
    }
}

#[test]
fn heaps_of_dice_rest_on_what_they_fall_on() {
    for size in [0.005, 0.01, 0.016, 0.02, 0.05] {
        for (mass, kind, start) in each_table() {
            let mut world = world();
            table(&mut world, kind);
            let mut dice = Dice(start);
            let shape = cube(Vec3::splat(0.5 * size));
            let all: Vec<_> = (0..30)
                .map(|i| {
                    let (x, z) = ((i % 3) as f32 - 1.0, (i / 3 % 3) as f32 - 1.0);
                    let (x, z) = (1.6 * x + 0.2 * dice.side(), 1.6 * z + 0.2 * dice.side());
                    let place = v(x, 1.0 + 1.7 * (i / 9) as f32, z) * size;
                    let body = world
                        .add_body(&dynamic(Pose::new(place, dice.turn())))
                        .unwrap();
                    world
                        .add_collider(body, &weighing(shape.clone(), mass))
                        .unwrap();
                    body
                })
                .collect();
            steps(&mut world, 300);
            let name = format!("{size} m, {mass} kg, table {kind}, start {start}");
            assert!(world.awake().next().is_none(), "{name} never rests");
            for body in all {
                let up = height(&world, body) / size;
                assert!(up > 0.4, "{name}: {up} of its width above the table");
            }
        }
    }
}

/// What rolls on over several corners in a step, or is no longer than what two points used to have to be apart.
#[test]
fn grains_of_any_shape_lie_on_what_they_fall_on() {
    let mut dice = Dice(3);
    let round: Vec<Vec3> = (0..300).map(|_| dice.way() * 0.5).collect();
    let mut awake = 0;
    for size in [0.003, 0.005, 0.007, 0.01] {
        let corners: Vec<Vec3> = round.iter().map(|&p| p * size).collect();
        let cone = Round::cone(0.4 * size, 0.5 * size, Pose::IDENTITY).unwrap();
        let shapes = [
            ("stone", Shape::hull(&corners).unwrap()),
            ("cone", Shape::Round(Arc::new(cone))),
            ("capsule", capsule(0.5 * size, 0.2 * size)),
        ];
        for (name, shape) in &shapes {
            for (kind, start) in (0..3).flat_map(|kind| (0..6).map(move |start| (kind, start))) {
                let mut dice = Dice(start);
                let mut world = world();
                table(&mut world, kind);
                let place = v(0.01 * dice.side(), (2.1 + 0.9 * dice.side()) * size, 0.0);
                let spin = v(3.0 * dice.side(), 3.0 * dice.side(), 3.0 * dice.side());
                let thrown = NewBody {
                    spin,
                    ..dynamic(Pose::new(place, dice.turn()))
                };
                let (body, _) = add(&mut world, &thrown, shape.clone());
                steps(&mut world, 360);
                let pose = world.body(body).unwrap().pose;
                let low = shape.bounds_in(&pose).min.y / size;
                assert!(
                    low > -0.25,
                    "{name} of {size} m, table {kind}, start {start}: {low}"
                );
                awake += usize::from(world.awake().next().is_some());
            }
        }
    }
    // A capsule may still be rolling.
    assert!(awake <= 15, "{awake} of 216 do not rest");
}

/// Masses, tables and starts.
fn each_table() -> impl Iterator<Item = (f32, usize, u64)> {
    let masses = [0.001, 0.1].into_iter();
    masses
        .flat_map(|mass| (0..3).flat_map(move |kind| (1..3).map(move |start| (mass, kind, start))))
}
