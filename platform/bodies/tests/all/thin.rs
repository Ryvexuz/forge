//! Coins, cards, panes and needles: thinner than what contacts let things overlap by.

use std::sync::Arc;

use crate::common::*;
use bodies::body::BodyId;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
use bodies::round::Round;
use bodies::shape::Shape;
use bodies::surface::{Height, Mesh};
use bodies::world::{Config, NewBody, NewCollider, Weight, World};

const STARTS: usize = 8;

/// Half of how thick it is, in metres, and its mass.
fn things() -> [(&'static str, Shape, f32, f32); 5] {
    let coin = |half: f32| {
        Shape::Round(Arc::new(
            Round::cylinder(0.012, half, Pose::IDENTITY).unwrap(),
        ))
    };
    [
        ("coin", coin(0.001), 0.001, 0.005),
        ("thin coin", coin(0.0005), 0.0005, 0.003),
        ("card", cube(v(0.0315, 0.000_15, 0.044)), 0.000_15, 0.002),
        ("pane", cube(v(0.5, 0.0005, 0.5)), 0.0005, 2.5),
        ("needle", cube(v(0.0005, 0.0005, 0.05)), 0.0005, 0.001),
    ]
}

/// Flat ground with its top at zero, 400 m wide.
fn grounds() -> [(&'static str, Shape, Pose); 4] {
    let (mut points, mut triangles) = (Vec::new(), Vec::new());
    for i in 0..21 * 21u32 {
        let (x, z) = (i % 21, i / 21);
        points.push(v(20.0 * x as f32 - 200.0, 0.0, 20.0 * z as f32 - 200.0));
        if x < 20 && z < 20 {
            triangles.extend([[i, i + 21, i + 1], [i + 1, i + 21, i + 22]]);
        }
    }
    let sheet = Shape::Mesh {
        mesh: Arc::new(Mesh::two_sided(&points, &triangles, &[]).unwrap()),
        scale: Vec3::ONE,
    };
    let heights = Height::new(&[0.0; 21 * 21], 21, v(400.0, 1.0, 400.0)).unwrap();
    [
        ("block", cube(v(200.0, 1.0, 200.0)), at(0.0, -1.0, 0.0)),
        ("pane", cube(v(200.0, 0.0005, 200.0)), at(0.0, -0.0005, 0.0)),
        ("sheet", sheet, Pose::IDENTITY),
        ("heights", Shape::Height(Arc::new(heights)), Pose::IDENTITY),
    ]
}

fn turned(start: usize) -> Quat {
    let part = start as f32;
    if start.is_multiple_of(4) {
        return quat_from_axis_angle(Vec3::Y, 0.1 * part);
    }
    quat_from_axis_angle(v(0.4 + 0.2 * part, 0.1, 1.0).normalize(), 0.4 * part)
}

fn put(world: &mut World, body: &NewBody, shape: &Shape, mass: f32) -> bodies::body::BodyId {
    let body = world.add_body(body).unwrap();
    let collider = NewCollider {
        weight: Weight::Mass(mass),
        ..NewCollider::new(shape.clone())
    };
    world.add_collider(body, &collider).unwrap();
    body
}

/// They were refused below two millimetres. Then cards hung a millimetre above the ground, as the sweep
/// kept their middle away from it, and coins stood in a sheet that pushed them from both sides.
#[test]
fn thin_things_fall_on_any_ground_and_lie_there() {
    for (ground, base, pose) in grounds() {
        for (name, shape, half, mass) in things() {
            let mut awake = 0;
            for start in 0..STARTS {
                for down in [0.0, 4.0, 60.0] {
                    let mut world = world();
                    let still = NewBody {
                        pose,
                        ..NewBody::default()
                    };
                    add(&mut world, &still, base.clone());
                    let from = v(0.137 * start as f32, 0.6 + 0.021 * start as f32, 0.3);
                    let body = NewBody {
                        velocity: v(0.3 * f32::min(down, 4.0), -down, 0.2),
                        ..dynamic(Pose::new(from, turned(start)))
                    };
                    let body = put(&mut world, &body, &shape, mass);
                    steps(&mut world, 300);
                    let tell = format!("{name} on {ground}, start {start}, {down} m/s");
                    let body = world.body(body).unwrap();
                    // Its middle, so whatever way it lies it is not in the ground.
                    assert!(body.pose.at.y > 0.0, "{tell}: {:?}", body.pose.at);
                    if body.is_awake() {
                        awake += 1;
                    } else if name != "needle" && body.pose.way(Vec3::Y).y.abs() > 0.99 {
                        let gap = 1000.0 * (body.pose.at.y - half);
                        assert!((-0.2..0.3).contains(&gap), "{tell}: {gap} mm above");
                    }
                }
            }
            // Coins may still roll on their edge.
            assert!(awake <= 6, "{name} on {ground}: {awake} of {}", 3 * STARTS);
        }
    }
}

#[test]
fn nothing_goes_through_a_thin_pane() {
    let bead = ball(0.005);
    let shapes = [
        ball(0.1),
        bead,
        cube(Vec3::splat(0.1)),
        things()[1].1.clone(),
    ];
    for half in [0.0001, 0.0005, 0.002] {
        for speed in [2.0, 20.0, 100.0, 390.0] {
            for (which, shape) in shapes.iter().enumerate() {
                for start in 0..STARTS {
                    let mut world = world();
                    let part = start as f32;
                    add(&mut world, &NewBody::default(), cube(v(200.0, 200.0, half)));
                    let body = NewBody {
                        velocity: v(0.2, 0.0, -speed),
                        gravity_scale: 0.0,
                        ..dynamic(Pose::new(
                            v(0.05 * part, 0.1, 1.0 + 0.137 * part),
                            turned(start),
                        ))
                    };
                    let body = put(&mut world, &body, shape, 0.5);
                    steps(&mut world, 60);
                    let z = world.body(body).unwrap().pose.at.z;
                    assert!(
                        z > 0.0,
                        "{which} at {speed} m/s, {half} m, start {start}: {z}"
                    );
                }
            }
        }
    }
}

/// Points of a slab a tenth of a millimetre thick are a hull.
#[test]
fn a_card_made_of_points_is_a_hull() {
    for start in 0..STARTS {
        let turn = turned(start);
        let side = |i: usize, bit: usize, half: f32| if i & bit > 0 { half } else { -half };
        let corner =
            |i| turn.rotate_vec(v(side(i, 1, 0.03), side(i, 2, 0.000_05), side(i, 4, 0.04)));
        let points: Vec<Vec3> = (0..8).map(corner).collect();
        let hull = Hull::of(&points).unwrap();
        assert_eq!(hull.planes.len(), 6, "start {start}");
        assert!((hull.volume / (8.0 * 0.03 * 0.000_05 * 0.04) - 1.0).abs() < 1e-3);
    }
}

/// A capsule as thin as a pin that hits a sheet begins to whirl, so that where its middle will be a little later
/// may lie beyond. That must not make it belong there: some in a hundred slipped through.
#[test]
fn pins_do_not_slip_through_a_sheet() {
    let corners = [v(0.0, -5.0, -5.0), v(0.0, -5.0, 5.0), v(0.0, 5.0, 0.0)];
    let mesh = Arc::new(Mesh::two_sided(&corners, &[[0, 1, 2]], &[]).unwrap());
    let scale = Vec3::ONE;
    let sheet = Shape::Mesh { mesh, scale };
    for radius in [0.0005, 0.001, 0.004] {
        let mut world = World::new(Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        })
        .unwrap();
        add(&mut world, &NewBody::default(), sheet.clone());
        let mut dice = Dice(5);
        // Far enough from each other.
        let pins: Vec<_> = (0..400)
            .map(|i| {
                let (y, z) = ((i / 20) as f32 * 0.2 - 4.5, (i % 20) as f32 * 0.02 - 0.2);
                let place = v(-0.1 - 0.08 * dice.side().abs(), y, z);
                let thrown = NewBody {
                    velocity: v(5.0, dice.side(), 0.5 * dice.side()),
                    spin: v(dice.side(), dice.side(), dice.side()) * 20.0,
                    ..dynamic(Pose::new(place, dice.turn()))
                };
                let shape = capsule(2.5 * radius, radius);
                add(&mut world, &thrown, shape).0
            })
            .collect();
        steps(&mut world, 12);
        let through = |&&pin: &&BodyId| world.body(pin).unwrap().pose.at.x > 0.0;
        let through = pins.iter().filter(through).count();
        assert_eq!(through, 0, "of 400 pins with a radius of {radius} m");
    }
}
