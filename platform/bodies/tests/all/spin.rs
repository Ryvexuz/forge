//! What spins fast: it rolls as fast as it falls, goes through nothing, and gets no energy from
//! nowhere.

use std::sync::Arc;

use crate::common::*;
use bodies::body::{BodyId, flag};
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::joint::{Hinge, JointKind};
use bodies::math::{Pose, Vec3, outside, quat_from_axis_angle};
use bodies::round::Round;
use bodies::shape::Shape;
use bodies::surface::Mesh;
use bodies::world::{Config, NewBody, NewCollider, NewJoint, World};

/// From along y to along z.
fn on_its_side() -> Pose {
    Pose::new(
        Vec3::ZERO,
        quat_from_axis_angle(Vec3::X, 90f32.to_radians()),
    )
}

fn rough() -> Material {
    Material {
        friction: 0.9,
        ..Material::default()
    }
}

fn restless(gravity: Vec3) -> World {
    World::new(Config {
        gravity,
        sleep: false,
        ..Config::default()
    })
    .expect("a world")
}

fn put(world: &mut World, body: &NewBody, shape: Shape) -> BodyId {
    let id = world.add_body(body).expect("a body");
    let new = NewCollider {
        material: rough(),
        ..NewCollider::new(shape)
    };
    world.add_collider(id, &new).expect("a collider");
    id
}

/// Energy of moving, of turning, and of height.
fn energy(world: &World, id: BodyId, gravity: f32) -> f32 {
    let body = world.body(id).expect("it is there");
    let turning = outside(body.pose.turn, &body.local_inertia).mul_vec3(body.spin);
    let mass = 1.0 / body.inverse_mass;
    let height = gravity * body.centre.y;
    let moving = mass * (0.5 * body.velocity.length_sq() + height);
    moving + 0.5 * turning.dot(body.spin)
}

/// Down a slope of 30 degrees until 40 m/s, where a wheel of 5 cm makes 127 turns in a second.
#[test]
fn balls_and_barrels_roll_as_fast_as_the_slope_makes_them() {
    let lean = 30f32.to_radians();
    let hull = |radius| {
        let hull = Hull::cylinder(radius, 0.2, 24).expect("a barrel");
        let hull = hull.scaled(Vec3::ONE, &on_its_side()).expect("a barrel");
        Shape::Hull(Arc::new(hull))
    };
    let round = |radius| {
        let round = Round::cylinder(radius, 0.2, on_its_side());
        Shape::Round(Arc::new(round.expect("a barrel")))
    };
    let pill = |radius| {
        let (a, b) = (v(0.0, 0.0, -0.2), v(0.0, 0.0, 0.2));
        Shape::Capsule(bodies::shape::Capsule { a, b, radius })
    };
    for radius in [0.4, 0.05] {
        let shapes = [ball(radius), round(radius), hull(radius), pill(radius)];
        for (which, shape) in shapes.into_iter().enumerate() {
            let mut world = restless(v(9.81 * lean.sin(), -9.81 * lean.cos(), 0.0));
            let ground = NewBody {
                pose: at(0.0, -0.5, 0.0),
                ..NewBody::default()
            };
            put(&mut world, &ground, cube(v(500.0, 0.5, 200.0)));
            let id = put(&mut world, &dynamic(at(-300.0, radius, 0.0)), shape);
            let body = world.body(id).expect("it is there");
            let across = body.local_inertia.cols[2].z * body.inverse_mass / (radius * radius);
            let gains = 9.81 * lean.sin() / (1.0 + across);
            let sides = which == 2;
            if sides && radius < 0.1 {
                // One as thin as this comes to 250 radians a second too, but hopping from corner to
                // corner it turns out of its way down after 10 m/s, and then rolls along the slope.
                continue;
            }
            let mut took = (40.0 / gains * 60.0) as usize;
            steps(&mut world, took);
            // At each of its corners a hull loses some, as a real one with 24 sides would, so it needs
            // longer.
            while sides && world.body(id).expect("it is there").velocity.x < 40.0 {
                steps(&mut world, 1);
                took += 1;
                assert!(took < 60 * 60, "it stays slow");
            }
            let body = world.body(id).expect("it is there");
            // Hopping from corner to corner turns a hull a few degrees out of its way.
            let (speed, spin) = (body.velocity.x, body.spin.length() * radius);
            println!("{which} of {radius}: {speed} m/s, turns like {spin}, {took} steps");
            assert!((speed - 40.0).abs() < 1.2, "{which} of {radius}: {speed}");
            let slips = (spin - speed).abs() / speed;
            assert!(slips < if sides { 0.05 } else { 0.02 }, "{which}: {spin}");
            let up = body.pose.at.y - radius;
            assert!(up.abs() < 0.03, "{which} of {radius}: hops {up}");
        }
    }
}

/// Sticks, plates and barrels that tumble as fast as they can are thrown at a wall of one centimetre.
/// No middle ever gets behind it, no end more than a few centimetres, and nobody sticks in it.
#[test]
fn what_tumbles_goes_through_no_wall() {
    let deep = throw_tumblers(&cube(v(0.005, 5.0, 5.0)));
    assert!(deep.iter().all(|&deep| deep < 0.03), "{deep:?}");
}

/// The same with a sheet of two triangles, whose seam is where everything arrives.
#[test]
fn what_tumbles_goes_through_no_sheet() {
    let corners = [(-5.0, -5.0), (5.0, -5.0), (5.0, 5.0), (-5.0, 5.0)];
    let points = corners.map(|(y, z)| v(-0.005, y, z));
    let mesh = Mesh::new(&points, &[[0, 2, 1], [0, 3, 2]]).expect("a sheet");
    let deep = throw_tumblers(&Shape::Mesh {
        mesh: Arc::new(mesh),
        scale: Vec3::splat(1.0),
    });
    assert!(deep.iter().all(|&deep| deep < 0.03), "{deep:?}");
}

/// Throws them and says how far an end of each was behind the wall at most.
fn throw_tumblers(wall_shape: &Shape) -> Vec<f32> {
    let mut dice = Dice(8);
    let (mut met, mut left, mut all) = (0, 0, Vec::new());
    let barrel = Round::cylinder(0.06, 0.4, Pose::IDENTITY).expect("a barrel");
    let shapes = [
        cube(v(0.6, 0.02, 0.02)),
        cube(v(0.3, 0.3, 0.01)),
        cube(v(0.2, 0.05, 0.02)),
        capsule(0.4, 0.03),
        Shape::Round(Arc::new(barrel)),
    ];
    for i in 0..300 {
        let shape = &shapes[i % shapes.len()];
        let fast = [100.0, 250.0, 370.0][i % 3];
        let speed = [3.0, 15.0, 60.0, 200.0][i % 4];
        let mut world = restless(Vec3::ZERO);
        let wall = put(&mut world, &NewBody::default(), wall_shape.clone());
        let body = NewBody {
            velocity: v(speed, dice.side(), dice.side()),
            spin: dice.way().normalize() * fast,
            ..dynamic(Pose::new(
                v(-1.0 - dice.side().abs(), 0.0, 0.0),
                dice.turn(),
            ))
        };
        let id = put(&mut world, &body, shape.clone());
        let (mut touched, mut pokes, mut worst) = (false, 0f32, 0f32);
        for _ in 0..(2.0 / speed * 60.0) as usize + 20 {
            steps(&mut world, 1);
            let body = world.body(id).expect("it is there");
            let behind = shape_reach(shape, &body.pose) - 0.005;
            assert!(body.pose.at.x < 0.0, "{i}: {:?}", body.pose.at);
            pokes = behind;
            worst = worst.max(behind);
            touched |= world.contacts_of(wall).count() > 0 || body.flags & flag::STOPPED != 0;
        }
        met += usize::from(touched);
        left += usize::from(pokes > 0.02);
        all.push(worst);
    }
    let worst = all.iter().copied().fold(0.0, f32::max);
    println!("{met} met it, ends were {worst} behind it, {left} of them at the end");
    assert!(met > 290, "{met} of 300 met it");
    assert_eq!(left, 0, "they still stick in it");
    all
}

/// How far along x it reaches.
fn shape_reach(shape: &Shape, pose: &Pose) -> f32 {
    let far = |points: &[Vec3], radius: f32| {
        let xs = points.iter().map(|&p| pose.point(p).x + radius);
        xs.fold(f32::MIN, f32::max)
    };
    match shape {
        Shape::Hull(hull) => far(&hull.corners, 0.0),
        Shape::Round(round) => far(&round.hull.corners, 0.0),
        Shape::Capsule(c) => far(&[c.a, c.b], c.radius),
        _ => unreachable!("not thrown"),
    }
}

#[test]
fn tumbling_in_the_air_keeps_its_energy() {
    for fast in [6.0, 47.0, 100.0, 300.0] {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            let mut world = restless(Vec3::ZERO);
            let body = NewBody {
                spin: axis * fast + Vec3::splat(0.003 * fast),
                ..dynamic(Pose::IDENTITY)
            };
            let id = put(&mut world, &body, cube(v(0.1, 0.4, 1.0)));
            let before = energy(&world, id, 0.0);
            for _ in 0..300 {
                steps(&mut world, 1);
                let now = energy(&world, id, 0.0) / before;
                assert!(now < 1.0005, "{fast} about {axis:?}: {now}");
                // About the middle axis it turns over, and is then faster than the limit.
                assert!(
                    now > 0.999 || fast == 300.0 && axis == Vec3::Y,
                    "{fast}: {now}"
                );
            }
        }
    }
}

#[test]
fn what_falls_spinning_on_the_floor_gains_nothing() {
    let mut dice = Dice(4);
    let shapes = [
        cube(v(0.6, 0.02, 0.02)),
        cube(v(0.2, 0.2, 0.2)),
        cube(v(0.3, 0.3, 0.02)),
        capsule(0.3, 0.05),
    ];
    let mut worst = 0f32;
    for i in 0..200 {
        let mut world = restless(v(0.0, -9.81, 0.0));
        floor(&mut world);
        let body = NewBody {
            velocity: v(dice.side() * 5.0, -5.0, 0.0),
            spin: dice.way().normalize() * [30.0, 100.0, 370.0][i % 3],
            ..dynamic(Pose::new(v(0.0, 1.0, 0.0), dice.turn()))
        };
        let id = put(&mut world, &body, shapes[i % shapes.len()].clone());
        let begun = energy(&world, id, 9.81);
        let mut least = begun;
        for _ in 0..240 {
            steps(&mut world, 1);
            let now = energy(&world, id, 9.81);
            worst = worst.max((now - least) / begun);
            least = least.min(now);
        }
    }
    println!("gained at most {worst} of what it had");
    // Pushing out an end that got into the floor takes a little.
    assert!(worst < 0.03, "{worst}");
}

/// In a corner two things push at once, and one or two boxes that lie loose are pushed themselves. In a heap
/// pushes are kept from one substep to the next although arms are not what they were, and that must not
/// happen where something falls that spins fast and is nearly alone.
#[test]
fn what_falls_spinning_into_a_corner_or_on_something_loose_gains_little() {
    let mut dice = Dice(5);
    let shapes = [
        cube(v(0.6, 0.02, 0.02)),
        cube(v(0.3, 0.3, 0.02)),
        capsule(0.3, 0.05),
    ];
    let mut worst = [[0f32; 4]; 3];
    for i in 0..720 {
        let (loose, fast) = (i % 3, i / 3 % 4);
        let mut world = restless(v(0.0, -9.81, 0.0));
        floor(&mut world);
        let mut ids = Vec::new();
        if loose > 0 {
            for x in [0.0, 0.36].into_iter().take(loose) {
                let below = dynamic(at(x, 0.15, 0.0));
                ids.push(put(
                    &mut world,
                    &below,
                    cube(v(0.35 / loose as f32, 0.15, 0.5)),
                ));
            }
        } else {
            let wall = NewBody {
                pose: at(-1.0, 1.0, 0.0),
                ..NewBody::default()
            };
            put(&mut world, &wall, cube(v(0.5, 2.0, 5.0)));
        }
        let body = NewBody {
            velocity: v(if loose == 0 { -3.0 } else { 0.0 }, -5.0, 0.0),
            spin: dice.way().normalize() * [24.0, 45.0, 100.0, 370.0][fast],
            ..dynamic(Pose::new(v(0.2, 1.1, 0.0), dice.turn()))
        };
        ids.push(put(&mut world, &body, shapes[i / 12 % 3].clone()));
        let energy = |world: &World| ids.iter().map(|&id| energy(world, id, 9.81)).sum::<f32>();
        let begun = energy(&world);
        let mut least = begun;
        for _ in 0..180 {
            steps(&mut world, 1);
            let now = energy(&world);
            worst[loose][fast] = worst[loose][fast].max((now - least) / begun);
            least = least.min(now);
        }
    }
    println!("gained at most {worst:?} of what it had");
    assert!(worst.as_flattened().iter().all(|&w| w < 0.05), "{worst:?}");
}

/// A wheel on a hinge that makes eighty turns in a second.
#[test]
fn a_wheel_spins_in_its_fork() {
    let mut world = restless(v(0.0, -9.81, 0.0));
    let start = NewBody {
        spin: v(0.0, 0.0, 500.0),
        ..dynamic(at(0.0, 2.0, 0.0))
    };
    let wheel = Round::cylinder(0.3, 0.1, on_its_side()).expect("a wheel");
    let id = put(&mut world, &start, Shape::Round(Arc::new(wheel)));
    // A hinge turns about the x axis of its frames.
    let frame = Pose::new(
        Vec3::ZERO,
        quat_from_axis_angle(Vec3::Y, -90f32.to_radians()),
    );
    let there = Pose::new(v(0.0, 2.0, 0.0), frame.turn);
    let kind = JointKind::Hinge(Hinge::new());
    let joint = NewJoint::new(None, id, [there, frame], kind);
    world.add_joint(&joint).expect("a hinge");
    for _ in 0..300 {
        steps(&mut world, 1);
        let body = world.body(id).expect("it is there");
        let axis = body.pose.way(Vec3::Z);
        assert!(body.pose.at.distance(v(0.0, 2.0, 0.0)) < 1e-3);
        assert!(axis.z > 0.9999, "{axis:?}");
        assert!((body.spin.z - 500.0).abs() < 1.0, "{:?}", body.spin);
    }
}

/// A car runs into one that is parked aside of its way. Which corner is listed first depends on half a
/// thousandth of a turn, and must not tell how much the two spin afterwards.
#[test]
fn a_crash_does_not_hang_on_the_order_of_the_corners() {
    let shape = cube(v(0.9, 0.3, 2.0));
    for (speed, aside) in [(20.0, 0.8), (20.0, 0.5), (14.0, 0.5), (8.0, 0.8)] {
        let mut spins = Vec::new();
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            for turn in [-2.0, -1.0, -0.5, 0.5, 1.0, 2.0] {
                let mut world = restless(Vec3::ZERO);
                let turn = quat_from_axis_angle(axis, turn * 0.001);
                let parked = dynamic(Pose::new(v(aside, 0.03, 0.0), turn));
                add(&mut world, &parked, shape.clone());
                let driven = NewBody {
                    velocity: v(0.0, 0.0, -speed),
                    ..dynamic(at(0.0, 0.0, 6.0))
                };
                let (driven, _) = add(&mut world, &driven, shape.clone());
                steps(&mut world, 60);
                spins.push(world.body(driven).expect("a car").spin.y.abs());
            }
        }
        let least = spins.iter().copied().fold(f32::INFINITY, f32::min);
        let most = spins.iter().copied().fold(0.0, f32::max);
        assert!(least > 0.1, "{speed} m/s, {aside} m aside: spins {spins:?}");
        assert!(
            most < 1.15 * least,
            "{speed} m/s, {aside} m aside: spins {spins:?}"
        );
    }
}
