//! What holds for the engine as a whole: the same bits for any number of threads, copies that go on
//! as the original would, and lists that fit together whatever happens.

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::collider::Filter;
use bodies::joint::{Ball, JointKind, Muscle};
use bodies::math::{Pose, Vec3, cos, quat_from_axis_angle, sin};
use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};
use threads::Pool;

#[test]
fn threads_change_nothing() {
    let run = |threads: usize, rest_alone: bool| {
        let config = Config {
            pool: Pool::new(threads),
            rest_alone,
            ..Config::default()
        };
        let mut world = World::new(config).expect("a world");
        heap(&mut world, 500, Vec3::ZERO);
        let mut hashes = Vec::new();
        for _ in 0..12 {
            steps(&mut world, 10);
            hashes.push((hash(&world), world.events().len()));
        }
        world.check();
        hashes
    };
    for alone in [false, true] {
        let one = run(1, alone);
        for threads in [2, 5, 12] {
            assert_eq!(run(threads, alone), one, "{threads} threads");
        }
    }
}

#[test]
fn a_copy_goes_on_as_the_original() {
    let mut world = world();
    heap(&mut world, 200, Vec3::ZERO);
    for _ in 0..4 {
        steps(&mut world, 25);
        let mut copy = world.clone();
        steps(&mut world, 25);
        steps(&mut copy, 25);
        copy.check();
        assert_eq!(hash(&copy), hash(&world));
        assert_eq!(copy.events(), world.events());
        world = copy;
    }
}

#[test]
fn ten_kilometres_away_a_heap_lies_as_well() {
    // How high it lies on average, how fast its fastest is in the last second, and how many are awake.
    // Now and then a ball slips into a gap for a moment, so one look at a single step is luck.
    let run = |many: usize, middle: Vec3| {
        let mut world = world();
        heap(&mut world, many, middle);
        steps(&mut world, 840);
        let mut fastest = 0.0;
        for _ in 0..60 {
            steps(&mut world, 1);
            let speeds = world.bodies().map(|(_, body)| body.velocity.length());
            fastest += speeds.fold(0.0, f32::max) / 60.0;
        }
        world.check();
        let (mut height, mut awake) = (0.0, 0);
        for (_, body) in world.bodies().filter(|(_, b)| b.kind == Kind::Dynamic) {
            let from = body.pose.at - middle;
            assert!(from.x.abs() < 4.0 && from.z.abs() < 4.0, "{from:?}");
            assert!(from.y > 0.1, "{from:?}");
            height += from.y / many as f32;
            awake += usize::from(body.is_awake());
        }
        (height, fastest, awake)
    };
    let heaps = Pool::new(3).each(6, |i| {
        let many = 146 + i;
        let away = v(10_000.0, 0.0, -10_000.0);
        (run(many, Vec3::ZERO), run(many, away))
    });
    // One in 48 of those far away has such a ball just then.
    let mut slips = 0;
    for (near, far) in &heaps {
        assert!((near.0 - far.0).abs() < 0.05, "{near:?} {far:?}");
        assert!(near.1 < 0.5, "{near:?} {far:?}");
        slips += usize::from(far.1 >= 0.5);
    }
    assert!(slips <= 1, "{heaps:?}");
}

/// Anything a game may do between two steps, at random, with everything looked through after each.
#[test]
fn a_thousand_changes_leave_everything_in_order() {
    for rest_alone in [false, true] {
        let config = Config {
            rest_alone,
            ..Config::default()
        };
        a_thousand_changes(World::new(config).expect("a world"));
    }
}

fn a_thousand_changes(mut world: World) {
    let ground = floor(&mut world);
    let mut dice = Dice(3);
    let mut all: Vec<BodyId> = Vec::new();
    for round in 0..1000 {
        let pick = |dice: &mut Dice, all: &[BodyId]| all[dice.below(all.len())];
        match dice.below(19) {
            _ if all.len() < 40 => all.push(random_body(&mut world, &mut dice)),
            0..5 if all.len() < 120 => all.push(random_body(&mut world, &mut dice)),
            5 | 6 => {
                let gone = all.swap_remove(dice.below(all.len()));
                world.remove_body(gone).unwrap();
            }
            7 => {
                let id = pick(&mut dice, &all);
                world.set_pose(id, random_pose(&mut dice)).unwrap();
            }
            8 => {
                let id = pick(&mut dice, &all);
                let kind = [Kind::Static, Kind::Kinematic, Kind::Dynamic][dice.below(3)];
                world.set_kind(id, kind).unwrap();
            }
            9 => {
                let id = pick(&mut dice, &all);
                let extra = NewCollider::new(ball(0.2 + 0.1 * dice.side()));
                world.add_collider(id, &extra).unwrap();
            }
            10 => {
                let id = pick(&mut dice, &all);
                let last = world.colliders_of(id).last();
                if let Some(collider) = last {
                    world.remove_collider(collider).unwrap();
                }
            }
            11 => {
                let id = pick(&mut dice, &all);
                let group = dice.below(3) as u32;
                let filter = Filter {
                    group,
                    ..Filter::default()
                };
                let first = world.colliders_of(id).next();
                if let Some(collider) = first {
                    world.set_filter(collider, filter).unwrap();
                }
            }
            12 => {
                let id = pick(&mut dice, &all);
                world.sleep(id).unwrap();
            }
            13 => {
                let id = pick(&mut dice, &all);
                world.wake(id).unwrap();
            }
            14 | 15 => {
                let (a, b) = (pick(&mut dice, &all), pick(&mut dice, &all));
                let frames = [at(0.0, 0.6, 0.0), at(0.0, -0.6, 0.0)];
                let mut joint = NewJoint::new(Some(a), b, frames, JointKind::Ball(Ball::default()));
                joint.collide = dice.below(2) == 0;
                // Two that cannot be pushed, or one with itself, have none.
                let _ = world.add_joint(&joint);
            }
            16 => {
                let id = pick(&mut dice, &all);
                let last = world.joints_of(id).last();
                if let Some(joint) = last {
                    world.remove_joint(joint).unwrap();
                }
            }
            _ => {
                let id = pick(&mut dice, &all);
                if world.body(id).unwrap().kind != Kind::Static {
                    let (way, spin) = (dice.way() * 4.0, dice.way() * 3.0);
                    world.set_velocity(id, way, spin).unwrap();
                }
            }
        }
        world.check();
        if round % 2 == 0 {
            world.step(DT).unwrap();
            world.check();
        }
    }
    all.into_iter()
        .for_each(|id| world.remove_body(id).unwrap());
    world.remove_body(ground).unwrap();
    world.check();
    world.step(DT).unwrap();
    assert_eq!(world.bodies().count(), 0);
}

fn random_pose(dice: &mut Dice) -> Pose {
    let at = dice.way() * 3.0 + v(0.0, 3.0, 0.0);
    Pose::new(at, dice.turn())
}

fn random_body(world: &mut World, dice: &mut Dice) -> BodyId {
    let shape = match dice.below(3) {
        0 => ball(0.3 + 0.2 * dice.side()),
        1 => capsule(0.3, 0.2),
        _ => cube(v(0.4, 0.3, 0.5)),
    };
    let kind = [Kind::Dynamic, Kind::Dynamic, Kind::Dynamic, Kind::Kinematic][dice.below(4)];
    let new = NewBody {
        kind,
        ..dynamic(random_pose(dice))
    };
    let id = add(world, &new, shape).0;
    if dice.below(8) == 0 {
        let sensor = NewCollider {
            sensor: true,
            ..NewCollider::new(ball(0.8))
        };
        world.add_collider(id, &sensor).unwrap();
    }
    id
}

/// Somebody flies through empty space and presses an arm against their own trunk, or a plate that nobody
/// holds against it. Nothing pushes from outside, so together they go on as they were.
#[test]
fn nobody_stops_themselves_in_the_air() {
    for start in 0..16 {
        let plate = start % 2 == 1;
        let way = std::f32::consts::FRAC_PI_4 * (start / 2) as f32;
        let mut world = World::new(Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        })
        .expect("a world");
        let velocity = v(8.0 * cos(way), 8.0 * sin(way), 0.1);
        let mut part = |place: Vec3, half: Vec3, mass: f32| {
            let body = NewBody {
                velocity,
                bullet: true,
                ..dynamic(at(place.x, place.y, place.z))
            };
            let id = world.add_body(&body).expect("a body");
            let collider = NewCollider {
                weight: Weight::Mass(mass),
                ..NewCollider::new(cube(half))
            };
            world.add_collider(id, &collider).expect("a collider");
            id
        };
        let trunk = part(Vec3::ZERO, v(0.1, 0.4, 0.1), 40.0);
        let upper = part(v(0.3, 0.35, 0.0), v(0.15, 0.04, 0.04), 2.0);
        let lower = part(v(0.45, 0.16, 0.0), v(0.04, 0.19, 0.04), 1.5);
        if plate {
            part(v(0.13, 0.1, 0.0), v(0.02, 0.2, 0.1), 1.0);
        }
        let ends = [
            (trunk, upper, [v(0.15, 0.35, 0.0), v(-0.15, 0.0, 0.0)], 0.0),
            (upper, lower, [v(0.15, 0.0, 0.0), v(0.0, 0.19, 0.0)], -1.3),
        ];
        for (a, b, ends, bent) in ends {
            let frames = ends.map(|end| at(end.x, end.y, end.z));
            let [one, bent] = [0.0, bent].map(|angle| quat_from_axis_angle(Vec3::Z, angle));
            let pull = Muscle::from_poses(one, bent, one, one, 3000.0, 40.0, 400.0);
            let mut ball = Ball::default();
            ball.muscle = Some(pull.expect("a muscle"));
            let joint = NewJoint::new(Some(a), b, frames, JointKind::Ball(ball));
            world.add_joint(&joint).expect("a joint");
        }
        let sum = |world: &World| {
            let all = world.bodies().map(|(_, body)| body);
            all.fold(Vec3::ZERO, |sum, body| {
                sum + body.velocity * (1.0 / body.inverse_mass)
            })
        };
        let before = sum(&world);
        let mut touched = false;
        for step in 0..90 {
            steps(&mut world, 1);
            touched |= world.contacts_of(lower).count() > 0;
            let lost = (sum(&world) - before).length();
            assert!(
                lost < 0.01 * before.length(),
                "{start}, step {step}: {lost}"
            );
        }
        assert!(touched, "{start}");
    }
}
