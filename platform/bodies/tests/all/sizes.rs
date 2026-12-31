//! Grains, dice, coins and ships: what a turn weighs goes with the fifth power of the size, so these
//! numbers are very small and very large.

use crate::common::*;
use bodies::joint::{Ball, Fixed, Free, Hinge, JointKind, Slider, SwingTwist};
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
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

fn weighing(shape: bodies::shape::Shape, mass: f32) -> NewCollider {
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
                        let shape = cube(v(0.5, 0.45, 0.42) * size);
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
