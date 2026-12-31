//! Cylinders and cones in a world: they roll as far as physics says, without steps, and come to rest.

use std::sync::Arc;

use crate::common::{DT, Dice, add, at, ball, cube, dynamic, floor, steps, v, world};
use bodies::body::BodyId;
use bodies::math::{Mat3, Pose, Quat, Vec3, quat_from_axis_angle, unit};
use bodies::round::Round;
use bodies::shape::{Capsule, Mass, Shape};
use bodies::surface::{Height, Mesh};
use bodies::world::{NewBody, NewCollider, Weight, World};
use threads::Pool;

/// With its axis along z.
fn lying(radius: f32, half: f32) -> Shape {
    let pose = Pose::new(
        Vec3::ZERO,
        quat_from_axis_angle(Vec3::X, 90f32.to_radians()),
    );
    Shape::Round(Arc::new(Round::cylinder(radius, half, pose).unwrap()))
}

fn upright(bottom: f32, top: f32, half: f32) -> Shape {
    let round = Round::new(bottom, top, half, Pose::IDENTITY);
    Shape::Round(Arc::new(round.unwrap()))
}

/// Flat ground of triangles with its top at zero.
fn tiles(world: &mut World) -> BodyId {
    let heights = Height::new(&[0.0; 41 * 41], 41, v(40.0, 1.0, 40.0)).unwrap();
    let body = NewBody {
        pose: Pose::IDENTITY,
        ..NewBody::default()
    };
    add(world, &body, Shape::Height(Arc::new(heights))).0
}

fn velocity(world: &World, body: BodyId) -> Vec3 {
    world.body(body).unwrap().velocity
}

/// Gravity leans instead of the ground, so it can be a box or triangles.
#[test]
fn round_things_roll_down_a_slope_as_fast_as_they_should() {
    // How much of the pull goes into moving: the rest turns it.
    let along_z = |half: f32, radius: f32| {
        let (a, b) = (v(0.0, 0.0, -half), v(0.0, 0.0, half));
        Shape::Capsule(Capsule { a, b, radius })
    };
    let mut wrong = 0;
    for (on, ground) in [("box", floor as fn(&mut World) -> BodyId), ("tiles", tiles)] {
        for radius in [0.5, 0.1] {
            for (name, shape, part) in [
                ("cylinder", lying(radius, 0.4), 2.0 / 3.0),
                ("ball", ball(radius), 5.0 / 7.0),
                ("capsule", along_z(0.4, radius), 0.0),
            ] {
                let mut world = world();
                ground(&mut world);
                let lean = 5f32.to_radians();
                let pull = v(9.81 * lean.sin(), -9.81 * lean.cos(), 0.0);
                world.set_gravity(pull).unwrap();
                let part = if part > 0.0 {
                    part
                } else {
                    let m = shape.mass(1.0);
                    m.mass * radius * radius / (m.mass * radius * radius + m.inertia.cols[2].z)
                };
                let start = dynamic(at(-8.0, radius, 0.0));
                let (body, _) = add(&mut world, &start, shape);
                let mut heights = (f32::MAX, f32::MIN);
                for i in 0..120 {
                    steps(&mut world, 1);
                    if i > 30 {
                        let up = world.body(body).unwrap().pose.at.y - radius;
                        heights = (heights.0.min(up), heights.1.max(up));
                    }
                }
                let should = part * 9.81 * lean.sin() * 120.0 * DT;
                let speed = velocity(&world, body);
                let hops = heights.1 - heights.0;
                println!(
                    "{name} {radius} on {on}: {} of {should} m/s, {} aside, hops {hops}",
                    speed.x, speed.z
                );
                // Half a degree aside at most.
                let straight = speed.z.abs() < 0.01 * speed.x;
                let right = (speed.x / should - 1.0).abs() < 0.01 && straight;
                // A hull with 16 sides would hop by 2 % of its radius.
                wrong += usize::from(!right || hops > 0.002);
            }
        }
    }
    assert_eq!(wrong, 0);
}

#[test]
fn a_rolling_cylinder_keeps_its_speed() {
    let mut world = world();
    floor(&mut world);
    let start = NewBody {
        velocity: v(2.0, 0.0, 0.0),
        spin: v(0.0, 0.0, -4.0),
        ..dynamic(at(-10.0, 0.5, 0.0))
    };
    let (body, _) = add(&mut world, &start, lying(0.5, 0.4));
    steps(&mut world, 480);
    let speed = velocity(&world, body);
    println!("{speed:?} after 16 m");
    assert!(
        (speed.x - 2.0).abs() < 0.05 && speed.z.abs() < 0.01,
        "{speed:?}"
    );
}

#[test]
fn what_stands_upright_stays_and_sleeps() {
    for ground in [floor, tiles] {
        for (bottom, top) in [(0.3, 0.3), (0.4, 0.0), (0.2, 0.4)] {
            let mut world = world();
            ground(&mut world);
            let up = Pose::new(v(0.3, 0.41, 0.2), Quat::IDENTITY);
            let (body, _) = add(&mut world, &dynamic(up), upright(bottom, top, 0.4));
            steps(&mut world, 300);
            let now = world.body(body).unwrap();
            assert!(
                now.pose.at.approx_eq(v(0.3, 0.4, 0.2), 0.01),
                "{:?}",
                now.pose
            );
            assert!(now.pose.way(Vec3::Y).y > 0.9999, "{:?}", now.pose);
            assert!(!now.is_awake(), "{bottom} {top}");
        }
    }
}

/// Like a toy that rights itself: it swings as a pendulum, and nothing makes it swing farther. What is
/// between the middle of the ball and the ground stays upright as it leans. When that leant along, and
/// the points of some steps ago were good enough, it swung three times as far after twenty seconds. A
/// capsule does the same across its line. With its points from two steps later it came to rest
/// long before.
#[test]
fn balls_and_capsules_with_a_low_weight_swing_like_a_pendulum() {
    let (radius, low, inertia, lean) = (1.0f32, 0.6f32, 0.4f32, 0.3f32);
    let capsule = Shape::Capsule(Capsule {
        a: Vec3::X * -0.5,
        b: Vec3::X * 0.5,
        radius,
    });
    type Ground = fn(&mut World) -> BodyId;
    for (on, ground, shape) in [
        ("ball on box", floor as Ground, ball(radius)),
        ("ball on tiles", tiles, ball(radius)),
        ("capsule on box", floor, capsule.clone()),
        ("capsule on tiles", tiles, capsule),
    ] {
        let mut world = world();
        ground(&mut world);
        let turn = quat_from_axis_angle(Vec3::X, lean);
        let body = NewBody {
            may_sleep: false,
            linear_damping: 0.0,
            angular_damping: 0.0,
            ..dynamic(Pose::new(v(0.3, radius, 0.3), turn))
        };
        let body = world.add_body(&body).unwrap();
        let weight = Mass {
            mass: 1.0,
            centre: v(0.0, -low, 0.0),
            inertia: Mat3::from_diagonal(Vec3::splat(inertia)),
        };
        let collider = NewCollider {
            weight: Weight::Exact(weight),
            ..NewCollider::new(shape)
        };
        world.add_collider(body, &collider).unwrap();
        let leans = |world: &World| world.body(body).unwrap().pose.way(Vec3::Y).z;
        let (mut before, mut times) = (leans(&world), Vec::new());
        // The farthest in the first five seconds and in the last five of twenty.
        let mut farthest = [0f32; 4];
        for i in 0..1200 {
            steps(&mut world, 1);
            let now = leans(&world);
            if before > 0.0 && now <= 0.0 {
                times.push((i as f32 + before / (before - now)) * DT);
            }
            before = now;
            farthest[i / 300] = farthest[i / 300].max(now.asin().abs());
        }
        let per_second = (times.len() - 1) as f32 / (times[times.len() - 1] - times[0]);
        // The same with steps of a two-thousandth of a second.
        assert!((per_second - 0.5014).abs() < 0.01, "{on}: {per_second}");
        assert!(farthest[0] < 1.01 * lean, "{on}: {farthest:?}");
        assert!(farthest.is_sorted_by(|a, b| a >= b), "{on}: {farthest:?}");
        // At sixty steps per second it loses a little: a fifth on a box and more than a quarter on tiles.
        assert!(farthest[3] > 0.7 * lean, "{on}: {farthest:?}");
    }
}

/// Nobody pushes it. Pushed where it would touch only later, and that twice over, a cone of one metre went from
/// 0.2 to 0.9 metres per second in ten seconds.
#[test]
fn a_cone_that_rolls_on_its_side_gets_no_faster() {
    let lean = 0.4f32.atan();
    let turn = quat_from_axis_angle(Vec3::Z, 90f32.to_radians() + lean);
    for size in [0.1, 0.3, 1.0] {
        for (start, speed) in [0.3, 1.0, 2.0].into_iter().enumerate() {
            let mut world = world();
            floor(&mut world);
            let middle = turn.rotate_vec(v(0.0, -0.5 * size, 0.0));
            let spin = v(speed / size.sqrt(), 0.0, 0.0);
            let thrown = NewBody {
                spin,
                velocity: spin.cross(middle),
                ..dynamic(Pose::new(middle, turn))
            };
            let (body, _) = add(&mut world, &thrown, upright(0.4 * size, 0.0, 0.5 * size));
            let energy = |world: &World| {
                let body = world.body(body).unwrap();
                let spin = body.pose.way_in(body.spin);
                let turning = spin.dot(body.local_inertia.mul_vec3(spin)) * body.inverse_mass;
                0.5 * (body.velocity.length_sq() + turning)
            };
            steps(&mut world, 60);
            let before = energy(&world);
            steps(&mut world, 540);
            let after = energy(&world);
            let name = format!("{size} m, start {start}");
            println!("{name}: {before} {after}");
            assert!(after <= 1.02 * before, "{name}: from {before} to {after}");
            assert!(
                after > 0.3 * before,
                "{name} stopped: from {before} to {after}"
            );
        }
    }
}

/// A cone on its side rolls around its tip.
#[test]
fn a_cone_rolls_in_a_circle() {
    let mut world = world();
    floor(&mut world);
    // Twice as high as wide: its side leans by atan(1/2) from the axis.
    let lean = 0.5f32.atan();
    let turn = quat_from_axis_angle(Vec3::Z, 90f32.to_radians() + lean);
    // The tip at zero: the axis goes from there up to the middle of its wide end.
    let pose = Pose::new(turn.rotate_vec(v(0.0, -0.5, 0.0)), turn);
    let start = NewBody {
        // About the line on which it lies.
        spin: v(3.0, 0.0, 0.0),
        velocity: v(3.0, 0.0, 0.0).cross(pose.at),
        ..dynamic(pose)
    };
    let (body, _) = add(&mut world, &start, upright(0.5, 0.0, 0.5));
    let middle = world.body(body).unwrap().pose.at.length();
    let (mut around, mut last) = (0.0, pose.at);
    for _ in 0..240 {
        steps(&mut world, 1);
        let at = world.body(body).unwrap().pose.at;
        around += last.cross(at).dot(Vec3::Y) / (at.x * at.x + at.z * at.z);
        last = at;
        assert!((at.length() - middle).abs() < 0.12, "{at:?}");
    }
    println!("{around} radians around");
    assert!(around.abs() > 3.0, "{around}");
}

#[test]
fn logs_lie_in_a_pile() {
    let mut world = world();
    floor(&mut world);
    for side in [-1.0, 1.0] {
        let wall = NewBody {
            pose: at(side * 1.6, 1.0, 0.0),
            ..NewBody::default()
        };
        add(&mut world, &wall, cube(v(0.1, 1.0, 2.0)));
    }
    let mut logs = Vec::new();
    for (row, count) in [5, 4, 5, 4].into_iter().enumerate() {
        for i in 0..count {
            let x = 0.6 * (i as f32 - 0.5 * (count as f32 - 1.0));
            let start = dynamic(at(x, 0.3 + 0.53 * row as f32, 0.0));
            logs.push(add(&mut world, &start, lying(0.3, 1.0)).0);
        }
    }
    steps(&mut world, 600);
    for (i, &log) in logs.iter().enumerate() {
        let now = world.body(log).unwrap();
        assert!(now.velocity.length() < 0.02, "{i} {:?}", now.velocity);
        assert!(
            now.pose.at.y > 0.28 && now.pose.at.z.abs() < 0.05,
            "{i} {:?}",
            now.pose
        );
    }
}

#[test]
fn whatever_round_is_thrown_together_comes_to_rest() {
    let mut world = world();
    floor(&mut world);
    for (x, z) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
        let wall = NewBody {
            pose: at(4.0 * x, 3.0, 4.0 * z),
            ..NewBody::default()
        };
        // What lands on a lever can throw a coin over two metres.
        let half = v(0.5 + 3.5 * f32::abs(z), 3.0, 0.5 + 3.5 * f32::abs(x));
        add(&mut world, &wall, cube(half));
    }
    let mut all = Vec::new();
    for i in 0..60 {
        let f = i as f32;
        let turn = quat_from_axis_angle(v(1.0, 0.3 * f, 2.0).normalize(), f);
        let place = v((f * 0.7).cos() * 0.8, 1.0 + 0.5 * f, (f * 0.7).sin() * 0.8);
        let shape = match i % 4 {
            0 => upright(0.3, 0.3, 0.3),
            1 => upright(0.4, 0.0, 0.3),
            2 => upright(0.4, 0.4, 0.06),
            _ => cube(v(0.3, 0.2, 0.25)),
        };
        all.push(add(&mut world, &dynamic(Pose::new(place, turn)), shape).0);
    }
    steps(&mut world, 1500);
    let mut moving = 0;
    for &body in &all {
        let now = world.body(body).unwrap();
        assert!(now.pose.at.y > 0.03, "{:?}", now.pose);
        moving += usize::from(now.velocity.length() > 0.3);
    }
    // One may still roll slowly over the flat floor, where nothing stops it.
    assert_eq!(moving, 0);
}

/// As it lay in a heap: it touches each of two others with one point and swings about the line through
/// them. Nothing may make it swing higher.
#[test]
fn a_barrel_that_rocks_between_two_others_comes_to_rest() {
    let barrel = |radius: f32, half: f32| {
        Shape::Round(Arc::new(
            Round::cylinder(radius, half, Pose::IDENTITY).unwrap(),
        ))
    };
    let mut world = world();
    for (radius, half, at, turn) in [
        (
            0.286,
            0.435,
            v(1.3203, 3.0892, -6.5331),
            [0.14201, -0.17849, 0.49971, -0.83562],
        ),
        (
            0.280,
            0.285,
            v(2.3571, 3.2580, -7.1847),
            [0.14300, -0.72925, 0.53681, 0.39948],
        ),
    ] {
        let [w, x, y, z] = turn;
        let still = NewBody {
            pose: Pose::new(at, unit(Quat::new(w, x, y, z))),
            ..NewBody::default()
        };
        add(&mut world, &still, barrel(radius, half));
    }
    let turn = unit(Quat::new(0.42062, 0.50825, -0.73820, -0.14080));
    let start = NewBody {
        spin: v(1.9547, 0.3265, -1.1761),
        ..dynamic(Pose::new(v(1.7812, 3.3434, -6.8112), turn))
    };
    let (body, _) = add(&mut world, &start, barrel(0.212, 0.2515));
    // Joules for each kilogram.
    let energy = |world: &World| {
        let b = world.body(body).unwrap();
        let inertia = b.inverse_inertia.inverse().unwrap();
        let turns = b.spin.dot(inertia.mul_vec3(b.spin)) * b.inverse_mass;
        0.5 * (b.velocity.length_sq() + turns) + 9.81 * b.centre.y
    };
    let first = energy(&world);
    let (mut most, mut rests) = (f32::MIN, None);
    for i in 0..900 {
        steps(&mut world, 1);
        most = most.max(energy(&world) - first);
        if world.awake().next().is_none() {
            rests = Some(i as f32 * DT);
            break;
        }
    }
    println!("{most} J/kg more at most, at rest after {rests:?} s");
    assert!(most < 0.03, "{most}");
    assert!(rests.is_some());
}

/// How deep the lowest place of a cylinder is below zero.
fn sunk(pose: &Pose, radius: f32, half: f32) -> f32 {
    let up = pose.way(Vec3::Y).y.abs();
    half * up + radius * (1.0 - up * up).max(0.0).sqrt() - pose.at.y
}

/// While a barrel tips over, the rim it stands on goes down as it leans, not only its middle.
#[test]
fn a_barrel_that_tips_over_stays_on_the_floor() {
    let (radius, half) = (0.3, 0.45);
    let mut wrong = 0;
    for (name, ground) in [("box", floor as fn(&mut World) -> BodyId), ("tiles", tiles)] {
        // Any faster and it jumps, and is in the floor by what it falls in a step.
        for spin in [2.0f32, 3.0, 3.5, 4.0] {
            let mut world = world();
            ground(&mut world);
            let start = NewBody {
                spin: v(0.0, 0.0, -spin),
                // It turns about its rim.
                velocity: v(0.0, 0.0, -spin).cross(v(-radius, half, 0.0)),
                ..dynamic(at(0.0, half, 0.0))
            };
            let (body, _) = add(&mut world, &start, upright(radius, radius, half));
            let mut deepest = (0f32, 0, 0.0);
            for i in 0..90 {
                steps(&mut world, 1);
                let pose = world.body(body).unwrap().pose;
                // From here on it falls on its side.
                if pose.way(Vec3::Y).y < 0.1 {
                    break;
                }
                let deep = sunk(&pose, radius, half);
                if deep > deepest.0 {
                    deepest = (deep, i, pose.way(Vec3::Y).y.acos().to_degrees());
                }
            }
            println!("{name} {spin} rad/s: {deepest:?}");
            wrong += usize::from(deepest.0 > 0.005);
        }
    }
    assert_eq!(wrong, 0);
}

/// Two slopes of triangles that meet along z, `steep` in radians.
fn trough(world: &mut World, steep: f32) -> BodyId {
    let (mut places, mut triangles) = (Vec::new(), Vec::new());
    let (out, up) = (4.0 * steep.cos(), 4.0 * steep.sin());
    for i in 0..=8 {
        let z = i as f32 - 4.0;
        places.extend([v(-out, up, z), v(0.0, 0.0, z), v(out, up, z)]);
    }
    for i in 0..8 {
        for side in 0..2 {
            let [a, b] = [3 * i + side, 3 * i + side + 1];
            triangles.extend([[a, a + 3, b], [b, a + 3, b + 3]]);
        }
    }
    // The ends are closed.
    let last = places.len() as u32 - 3;
    triangles.extend([[0, 1, 2], [last, last + 2, last + 1]]);
    let shape = Shape::Mesh {
        mesh: Arc::new(Mesh::new(&places, &triangles).unwrap()),
        scale: Vec3::ONE,
    };
    add(world, &NewBody::default(), shape).0
}

/// When what falls into a trough askew comes to rest there, in seconds, and how much energy it got from
/// nowhere on the way, in joules for each kilogram.
fn rocks(steep: f32, shape: &Shape, half: f32, askew: [f32; 2], off: Vec3) -> (Option<f32>, f32) {
    let mut world = world();
    trough(&mut world, steep);
    let [lean, aside] = askew;
    let turn = quat_from_axis_angle(Vec3::Y, aside)
        * quat_from_axis_angle(Vec3::Z, 90f32.to_radians() + lean);
    let high = half * steep.tan() + 0.45;
    let start = NewBody {
        spin: v(0.8, 0.5, 0.6),
        ..dynamic(Pose::new(v(0.05, high, 0.1) + off, turn))
    };
    let (body, _) = add(&mut world, &start, shape.clone());
    let energy = |world: &World| {
        let b = world.body(body).unwrap();
        let inertia = b.inverse_inertia.inverse().unwrap();
        let turns = b.spin.dot(inertia.mul_vec3(b.spin)) * b.inverse_mass;
        0.5 * (b.velocity.length_sq() + turns) + 9.81 * b.centre.y
    };
    let (mut least, mut gained) = (f32::MAX, 0f32);
    for i in 0..7200 {
        steps(&mut world, 1);
        // Until here it lands, and is pushed out of what it fell into. From some places that takes longer.
        if i >= if off == Vec3::ZERO { 90 } else { 150 } {
            let now = energy(&world);
            gained = gained.max(now - least);
            least = least.min(now);
        }
        if world.awake().next().is_none() {
            return (Some(i as f32 * DT), gained);
        }
    }
    (None, gained)
}

/// Lying across, each end touches one slope with one place, and it swings about the line through these.
/// What falls in askew swings a metre to and fro along the trough, which takes most of a minute to die
/// down, and nearly two from some places. In 5400 starts nothing got a bump at an edge between triangles;
/// one capsule got 7 mJ/kg while it crept, and came to rest all the same.
#[test]
fn what_rocks_in_a_trough_of_triangles_comes_to_rest() {
    let stick = Shape::Capsule(Capsule {
        a: v(0.0, -0.4, 0.0),
        b: v(0.0, 0.4, 0.0),
        radius: 0.2,
    });
    let shapes = [
        ("barrel", upright(0.3, 0.3, 0.45), 0.45),
        ("thin barrel", upright(0.15, 0.15, 0.6), 0.6),
        ("capsule", stick, 0.4),
    ];
    let mut cases = Vec::new();
    let mut dice = Dice(5);
    for steep in [25f32, 40.0, 55.0] {
        for (name, shape, half) in &shapes {
            for askew in [[0.0f32, 0.0f32], [0.3, 0.2], [0.1, 0.7], [0.6, 0.1]] {
                for start in 0..5 {
                    let off = if start == 0 {
                        Vec3::ZERO
                    } else {
                        dice.way() * 0.02
                    };
                    cases.push((steep, *name, shape, *half, askew, off));
                }
            }
        }
    }
    let all = Pool::new(4).each(cases.len(), |i| {
        let (steep, _, shape, half, askew, off) = &cases[i];
        rocks(steep.to_radians(), shape, *half, *askew, *off)
    });
    let wrong: Vec<_> = (cases.iter().zip(&all))
        .filter(|(_, (rests, gained))| rests.is_none() || *gained > 0.002)
        .map(|((steep, name, _, _, askew, off), end)| (steep, name, askew, off, end))
        .collect();
    let slowest = all.iter().filter_map(|a| a.0).fold(0f32, f32::max);
    println!("{} of {}, slowest {slowest} s", wrong.len(), cases.len());
    assert!(wrong.is_empty(), "{wrong:#?}");
}
