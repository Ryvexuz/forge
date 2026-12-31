//! Bodies come, go, touch, sleep and wake.

use std::sync::Arc;

use crate::common::*;
use bodies::body::{BodyId, Kind, flag};
use bodies::cast::Cast;
use bodies::collider::Filter;
use bodies::events::Event;
use bodies::hull::Hull;
use bodies::math::{Pose, Vec3, quat_from_axis_angle};
use bodies::query::Ray;
use bodies::shape::Shape;
use bodies::world::{Config, Error, NewBody, NewCollider, Weight, World};
use threads::Pool;

fn asleep(world: &World, body: BodyId) -> bool {
    !world.body(body).expect("it is there").is_awake()
}

#[test]
fn an_old_id_never_names_something_newer() {
    let mut world = world();
    let (first, collider) = add(&mut world, &dynamic(at(0.0, 1.0, 0.0)), ball(0.5));
    world.remove_body(first).unwrap();
    let (second, _) = add(&mut world, &dynamic(at(0.0, 1.0, 0.0)), ball(0.5));
    assert_eq!(first.index(), second.index(), "its place is used again");
    assert!(world.body(first).is_none() && world.collider(collider).is_none());
    assert_eq!(world.remove_body(first), Err(Error::Unknown));
    assert_eq!(world.push(first, Vec3::X, None), Err(Error::Unknown));
    assert!(world.body(second).is_some());
    world.check();
}

#[test]
fn what_cannot_be_used_is_an_error() {
    let mut world = world();
    let nan = NewBody {
        pose: at(f32::NAN, 0.0, 0.0),
        ..NewBody::default()
    };
    assert!(matches!(world.add_body(&nan), Err(Error::Invalid(_))));
    let body = world.add_body(&dynamic(Pose::IDENTITY)).unwrap();
    assert!(
        world
            .add_collider(body, &NewCollider::new(ball(-1.0)))
            .is_err()
    );
    let heavy = NewCollider {
        weight: Weight::Mass(f32::INFINITY),
        ..NewCollider::new(ball(1.0))
    };
    assert!(world.add_collider(body, &heavy).is_err());
    assert!(world.step(0.0).is_err() && world.step(f32::NAN).is_err());
    assert!(
        world
            .set_velocity(body, Vec3::splat(f32::NAN), Vec3::ZERO)
            .is_err()
    );
    let floor = floor(&mut world);
    assert!(world.push(floor, Vec3::X, None).is_err());
    world.step(DT).unwrap();
    world.check();
}

#[test]
fn several_colliders_weigh_together() {
    let mut world = world();
    let body = world.add_body(&dynamic(Pose::IDENTITY)).unwrap();
    let mut part = NewCollider::new(ball(0.5));
    part.weight = Weight::Mass(1.0);
    let light = world.add_collider(body, &part).unwrap();
    let mut far = NewCollider::new(bodies::shape::Shape::Sphere(bodies::shape::Sphere {
        centre: v(4.0, 0.0, 0.0),
        radius: 0.5,
    }));
    far.weight = Weight::Mass(3.0);
    world.add_collider(body, &far).unwrap();
    let both = world.body(body).unwrap();
    assert!((both.inverse_mass - 0.25).abs() < 1e-6);
    assert!(both.local_centre.approx_eq(v(3.0, 0.0, 0.0), 1e-5));
    // Two balls of 0.4 m r², and 1 kg at 3 m and 3 kg at 1 m from the middle.
    let own = 0.4 * 4.0 * 0.25;
    let [x, y, _] = both.local_inertia.cols;
    assert!((x.x - own).abs() < 1e-4 && (y.y - (own + 12.0)).abs() < 1e-3);
    world.remove_collider(light).unwrap();
    let rest = world.body(body).unwrap();
    assert!(rest.local_centre.approx_eq(v(4.0, 0.0, 0.0), 1e-5));
    world.check();
}

#[test]
fn a_box_falls_lands_and_sleeps() {
    let mut world = world();
    floor(&mut world);
    let (body, _) = add(
        &mut world,
        &dynamic(at(0.0, 2.0, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    let mut began = 0;
    for _ in 0..200 {
        world.step(DT).unwrap();
        world.check();
        for event in world.events() {
            if let Event::Began { pair, blow } = event {
                began += 1;
                assert!(!pair.sensor);
                // It fell 1.5 m.
                assert!((blow.speed - 5.4).abs() < 0.4, "{}", blow.speed);
                assert!(blow.normal.y.abs() > 0.99 && blow.at.length() < 0.05);
                assert!(blow.impulse > 1000.0, "{}", blow.impulse);
            }
        }
    }
    assert_eq!(began, 1);
    assert!(
        (height(&world, body) - 0.5).abs() < 0.01,
        "{}",
        height(&world, body)
    );
    assert!(asleep(&world, body));
    assert_eq!(world.awake().count(), 0);
}

/// A stack that sleeps, with its lowest and highest box.
fn stack(world: &mut World, x: f32, count: usize) -> Vec<BodyId> {
    let place = |i: usize| at(x, 0.5 + i as f32, 0.0);
    (0..count)
        .map(|i| add(world, &dynamic(place(i)), cube(Vec3::splat(0.5))).0)
        .collect()
}

#[test]
fn a_stack_sleeps_as_one_and_wakes_as_one() {
    let mut world = world();
    let floor = floor(&mut world);
    let left = stack(&mut world, -3.0, 4);
    let right = stack(&mut world, 3.0, 4);
    steps(&mut world, 120);
    world.check();
    assert!(left.iter().chain(&right).all(|&b| asleep(&world, b)));
    // A push wakes the whole stack, but not the one beside it.
    world.push(left[3], v(0.0, 1.0, 0.0), None).unwrap();
    world.check();
    assert!(left.iter().all(|&b| !asleep(&world, b)));
    assert!(right.iter().all(|&b| asleep(&world, b)));
    steps(&mut world, 120);
    assert!(left.iter().all(|&b| asleep(&world, b)));
    // So does taking the lowest away, and all that was above comes down.
    world.remove_body(right[0]).unwrap();
    steps(&mut world, 120);
    assert!((height(&world, right[1]) - 0.5).abs() < 0.02);
    assert!(left.iter().all(|&b| asleep(&world, b)));
    // And taking away the ground.
    world.remove_body(floor).unwrap();
    steps(&mut world, 60);
    assert!(left.iter().all(|&b| height(&world, b) < 0.0));
    world.check();
}

#[test]
fn what_lands_on_a_sleeping_stack_wakes_it() {
    let mut world = world();
    floor(&mut world);
    let all = stack(&mut world, 0.0, 3);
    steps(&mut world, 120);
    assert!(all.iter().all(|&b| asleep(&world, b)));
    add(&mut world, &dynamic(at(0.0, 5.0, 0.0)), ball(0.3));
    let mut woken = false;
    for _ in 0..90 {
        world.step(DT).unwrap();
        world.check();
        woken |= all.iter().all(|&b| !asleep(&world, b));
    }
    assert!(woken);
}

#[test]
fn a_heap_that_fell_apart_sleeps_in_parts() {
    let mut world = world();
    floor(&mut world);
    let all = stack(&mut world, 0.0, 2);
    steps(&mut world, 10);
    // The upper one is thrown to the side, and goes on being pushed about there.
    world.set_pose(all[1], at(5.0, 0.5, 0.0)).unwrap();
    for _ in 0..120 {
        world.push(all[1], v(300.0, 0.0, 0.0), None).unwrap();
        world.step(DT).unwrap();
        world.check();
    }
    assert!(asleep(&world, all[0]) && !asleep(&world, all[1]));
}

#[test]
fn a_moving_platform_carries_and_keeps_awake() {
    let mut world = world();
    let platform = NewBody {
        kind: Kind::Kinematic,
        velocity: v(1.0, 0.0, 0.0),
        ..NewBody::default()
    };
    let (platform, _) = add(&mut world, &platform, cube(v(2.0, 0.5, 2.0)));
    let (rider, _) = add(
        &mut world,
        &dynamic(at(0.0, 1.0, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    steps(&mut world, 120);
    world.check();
    let x = |b| world.body(b).unwrap().pose.at.x;
    assert!((x(platform) - 2.0).abs() < 0.01, "{}", x(platform));
    assert!((x(rider) - 2.0).abs() < 0.1, "{}", x(rider));
    assert!(!asleep(&world, rider));
    world
        .set_velocity(platform, Vec3::ZERO, Vec3::ZERO)
        .unwrap();
    steps(&mut world, 120);
    world.check();
    assert!(asleep(&world, rider) && asleep(&world, platform));
    // Off again, it takes along what slept on it.
    world
        .set_velocity(platform, v(0.0, 1.0, 0.0), Vec3::ZERO)
        .unwrap();
    steps(&mut world, 60);
    assert!(
        (height(&world, rider) - 2.0).abs() < 0.05,
        "{}",
        height(&world, rider)
    );
}

#[test]
fn what_is_carried_arrives_exactly_and_then_stands() {
    let mut world = world();
    let mut lift = NewBody {
        kind: Kind::Kinematic,
        ..NewBody::default()
    };
    lift.pose.at = v(100.0, 0.0, 0.0);
    let (lift, _) = add(&mut world, &lift, cube(v(2.0, 0.5, 2.0)));
    let rider = dynamic(at(101.0, 1.0, 0.0));
    let (rider, _) = add(&mut world, &rider, cube(Vec3::splat(0.5)));
    let mut place = at(100.0, 0.0, 0.0);
    for i in 1..=60 {
        let angle = 0.01 * i as f32;
        place.at.y = 0.02 * i as f32;
        place.turn = quat_from_axis_angle(Vec3::Y, angle);
        world.carry(lift, place).unwrap();
        world.step(DT).unwrap();
        world.check();
        assert_eq!(world.body(lift).unwrap().pose, place);
    }
    let body = world.body(lift).unwrap();
    assert!(body.velocity.approx_eq(v(0.0, 1.2, 0.0), 1e-3));
    assert!(body.spin.approx_eq(v(0.0, 0.6, 0.0), 1e-3));
    assert!((height(&world, rider) - 2.2).abs() < 0.02);
    // Nobody tells it to go on, and both come to rest.
    steps(&mut world, 120);
    assert_eq!(world.body(lift).unwrap().pose, place);
    assert!(asleep(&world, lift) && asleep(&world, rider));
    // To be where it is wakes nobody.
    world.carry(lift, place).unwrap();
    steps(&mut world, 2);
    assert!(asleep(&world, rider));
    // The last word counts.
    world.carry(lift, at(0.0, 9.0, 0.0)).unwrap();
    world.set_velocity(lift, Vec3::X, Vec3::ZERO).unwrap();
    steps(&mut world, 60);
    let x = world.body(lift).unwrap().pose.at.x;
    assert!((x - 101.0).abs() < 1e-3, "{x}");
    assert!(world.carry(rider, place).is_err());
}

#[test]
fn what_is_pressed_all_the_time_still_falls_asleep() {
    let mut world = world();
    let (body, _) = add(&mut world, &dynamic(Pose::IDENTITY), ball(0.5));
    let weight = 9.81 / world.body(body).unwrap().inverse_mass;
    for _ in 0..60 {
        world.press(body, Vec3::Y * weight, Vec3::ZERO).unwrap();
        world.step(DT).unwrap();
    }
    assert!(asleep(&world, body));
    assert!(height(&world, body).abs() < 1e-4);
    world.press(body, Vec3::Y * weight, Vec3::ZERO).unwrap();
    assert!(asleep(&world, body));
}

/// Water and the springs of wheels carry what sleeps as well. If they did not in the step in which it
/// is hit, it would fall by a step of free fall and come down on them.
#[test]
fn what_is_pressed_does_not_drop_when_it_is_hit_in_its_sleep() {
    for start in 0..12 {
        let mut world = world();
        let hit = at(0.03 * start as f32, 0.0, 0.0);
        let (body, _) = add(&mut world, &dynamic(hit), cube(Vec3::splat(0.5)));
        let weight = 9.81 / world.body(body).unwrap().inverse_mass;
        let press = |world: &mut World| world.press(body, Vec3::Y * weight, Vec3::ZERO).unwrap();
        for _ in 0..60 {
            press(&mut world);
            world.step(DT).unwrap();
        }
        assert!(asleep(&world, body));
        let bullet = NewBody {
            velocity: v(10.0, 0.0, 0.0),
            gravity_scale: 0.0,
            ..dynamic(at(-3.0, 0.0, 0.0))
        };
        add(&mut world, &bullet, ball(0.3));
        for _ in 0..30 {
            press(&mut world);
            world.step(DT).unwrap();
        }
        let moved = world.body(body).unwrap();
        assert!(moved.velocity.x > 1.0, "{:?}", moved.velocity);
        assert!(moved.velocity.y.abs() < 1e-3, "{:?}", moved.velocity);
        // Somebody else who wakes it does not make it count twice.
        world.sleep(body).unwrap();
        world.wake(body).unwrap();
        press(&mut world);
        world.step(DT).unwrap();
        let after = world.body(body).unwrap().velocity;
        assert!(after.y.abs() < 1e-3, "{after:?}");
    }
}

#[test]
fn a_turn_goes_back_in_bit_for_bit_and_parts_come_at_once() {
    let mut world = world();
    let part = |x: f32| {
        let centre = v(x, 0.0, 0.0);
        NewCollider::new(Shape::Sphere(bodies::shape::Sphere {
            centre,
            radius: 0.5,
        }))
    };
    let body = world.add_body(&dynamic(Pose::IDENTITY)).unwrap();
    world.add_colliders(body, &[part(0.0), part(4.0)]).unwrap();
    assert_eq!(world.colliders_of(body).count(), 2);
    let centre = world.body(body).unwrap().local_centre;
    assert!(centre.approx_eq(v(2.0, 0.0, 0.0), 1e-5));
    assert!(
        world
            .add_colliders(body, &[part(1.0), part(f32::NAN)])
            .is_err()
    );
    assert_eq!(world.colliders_of(body).count(), 2);

    world
        .set_velocity(body, Vec3::ZERO, v(1.0, 2.0, 3.0))
        .unwrap();
    for _ in 0..100 {
        world.step(DT).unwrap();
        let pose = world.body(body).unwrap().pose;
        world.set_pose(body, pose).unwrap();
        assert_eq!(world.body(body).unwrap().pose, pose);
    }
}

/// Many at once are what they are one by one, to the last bit, and none is there if one cannot be used.
#[test]
fn many_at_once_are_the_same_as_one_by_one() {
    let mut dice = Dice(5);
    let rubble: Vec<(NewBody, Vec<NewCollider>)> = (0..300)
        .map(|i| {
            let mut pose = at((i % 7) as f32, 1.0 + (i / 49) as f32, (i / 7 % 7) as f32);
            pose.turn = dice.turn();
            let kind = match i % 50 {
                0 => Kind::Kinematic,
                25 => Kind::Static,
                _ => Kind::Dynamic,
            };
            let body = NewBody {
                kind,
                ..dynamic(pose)
            };
            let shapes = [cube(v(0.3, 0.2, 0.4)), ball(0.3), capsule(0.2, 0.2)];
            let parts = shapes[..1 + i % 3].iter().cloned().map(NewCollider::new);
            (body, parts.collect())
        })
        .collect();
    let mut worlds = [world(), world()];
    worlds.iter_mut().for_each(|world| {
        floor(world);
        heap(world, 40, v(0.0, 8.0, 0.0));
        steps(world, 20);
    });
    let [one_by_one, at_once] = &mut worlds;
    let mut all: Vec<(NewBody, &[NewCollider])> = (rubble.iter())
        .map(|(body, parts)| (body.clone(), &parts[..]))
        .collect();

    let endless = [NewCollider::new(ball(f32::INFINITY))];
    all.push((dynamic(Pose::IDENTITY), &endless));
    let before = at_once.bodies().count();
    assert!(at_once.add_bodies(&all).is_err());
    assert_eq!(at_once.bodies().count(), before);
    all.pop();
    // Those that were taken back leave their places to the next, so the other world has to go through that too.
    *at_once = one_by_one.clone();

    let ids = at_once.add_bodies(&all).unwrap();
    for (&id, (body, parts)) in ids.iter().zip(&rubble) {
        assert_eq!(one_by_one.add_body(body).unwrap(), id);
        for part in parts {
            one_by_one.add_collider(id, part).unwrap();
        }
    }
    for _ in 0..120 {
        let [one, many] = &mut worlds;
        one.step(DT).unwrap();
        many.step(DT).unwrap();
        assert_eq!(hash(one), hash(many));
    }
}

#[test]
fn a_sensor_notices_and_blocks_nothing() {
    let mut world = world();
    floor(&mut world);
    let zone = NewBody {
        pose: at(0.0, 3.0, 0.0),
        user: 7,
        ..NewBody::default()
    };
    let zone = world.add_body(&zone).unwrap();
    let mut sensor = NewCollider::new(cube(Vec3::splat(1.0)));
    sensor.sensor = true;
    let sensor = world.add_collider(zone, &sensor).unwrap();
    let falling = NewBody {
        user: 9,
        ..dynamic(at(0.0, 6.0, 0.0))
    };
    let (body, _) = add(&mut world, &falling, ball(0.25));
    let mut told = Vec::new();
    for _ in 0..120 {
        world.step(DT).unwrap();
        world.check();
        for event in world.events() {
            match event {
                Event::Began { pair, .. } if pair.sensor => {
                    assert_eq!((pair.colliders[0], pair.users), (sensor, [7, 9]));
                    told.push(("in", height(&world, body)));
                }
                Event::Ended { pair } if pair.sensor => told.push(("out", height(&world, body))),
                _ => {}
            }
        }
    }
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[0].0 == "in" && (told[0].1 - 4.2).abs() < 0.3,
        "{told:?}"
    );
    assert!(told[1].0 == "out" && told[1].1 < 1.9, "{told:?}");
    assert!((height(&world, body) - 0.25).abs() < 0.01);
}

/// What sleeps is noticed by a sensor that is put over it, and does not wake for that. Something solid
/// wakes it.
#[test]
fn what_is_moved_by_hand_finds_those_that_sleep() {
    let mut world = world();
    floor(&mut world);
    let (body, _) = add(
        &mut world,
        &dynamic(at(0.0, 0.5, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    let far = |x| NewBody {
        pose: at(x, 0.5, 0.0),
        ..NewBody::default()
    };
    let zone = world.add_body(&far(50.0)).unwrap();
    let mut sensor = NewCollider::new(cube(Vec3::splat(1.0)));
    sensor.sensor = true;
    world.add_collider(zone, &sensor).unwrap();
    let (wall, _) = add(&mut world, &far(-50.0), cube(Vec3::splat(0.5)));
    for _ in 0..90 {
        world.step(DT).unwrap();
    }
    assert!(asleep(&world, body));
    // What the sensor says of it, and whether it sleeps on.
    let told = |world: &mut World, moved: BodyId, x: f32| {
        world.set_pose(moved, at(x, 0.5, 0.0)).unwrap();
        world.step(DT).unwrap();
        world.check();
        let sensors = world.events().iter().filter_map(|event| match event {
            Event::Began { pair, .. } if pair.sensor => Some(true),
            Event::Ended { pair } if pair.sensor => Some(false),
            _ => None,
        });
        (sensors.collect::<Vec<_>>(), asleep(world, body))
    };
    // First so near that the two are a pair but do not touch.
    for near in [50.0, 1.51] {
        assert_eq!(told(&mut world, zone, near), (vec![], true));
        assert_eq!(told(&mut world, zone, 0.0), (vec![true], true));
        assert_eq!(told(&mut world, zone, near), (vec![false], true));
    }
    assert_eq!(told(&mut world, wall, 1.05), (vec![], true));
    assert_eq!(told(&mut world, wall, 0.99), (vec![], false));
}

#[test]
fn a_filter_lets_through_and_takes_effect_at_once() {
    let mut world = world();
    let floor = floor(&mut world);
    let ground = world.colliders_of(floor).next().unwrap();
    let (body, _) = add(
        &mut world,
        &dynamic(at(0.0, 0.5, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    steps(&mut world, 120);
    assert!(asleep(&world, body));
    let nobody = Filter {
        meets: 0,
        ..Filter::default()
    };
    world.set_filter(ground, nobody).unwrap();
    steps(&mut world, 30);
    world.check();
    assert!(height(&world, body) < 0.0);
    world.set_pose(body, at(0.0, 0.6, 0.0)).unwrap();
    world.set_velocity(body, Vec3::ZERO, Vec3::ZERO).unwrap();
    world.set_filter(ground, Filter::default()).unwrap();
    steps(&mut world, 60);
    assert!((height(&world, body) - 0.5).abs() < 0.01);
}

#[test]
fn locked_axes_stay() {
    let mut world = world();
    floor(&mut world);
    let mut upright = dynamic(at(0.0, 3.0, 0.0));
    upright.locked = 1 | 8 | 16 | 32;
    let (body, _) = add(&mut world, &upright, cube(v(0.2, 1.0, 0.2)));
    world
        .push(body, v(500.0, 0.0, 100.0), Some(v(0.0, 4.0, 0.0)))
        .unwrap();
    steps(&mut world, 120);
    let body = world.body(body).unwrap();
    assert_eq!((body.flags & flag::LOCKED, body.pose.at.x), (57, 0.0));
    assert!(body.pose.at.z > 0.1);
    assert!((body.pose.turn.w.abs() - 1.0).abs() < 1e-5);
}

/// A wall a centimetre thick, at x = 0.
fn thin_wall(world: &mut World, kind: Kind) -> BodyId {
    let wall = NewBody {
        kind,
        pose: at(0.0, 2.0, 0.0),
        gravity_scale: 0.0,
        ..NewBody::default()
    };
    add(world, &wall, cube(v(0.005, 2.0, 2.0))).0
}

/// Throws something at the wall and says how far it got, and whether it was told of.
fn thrown(world: &mut World, shape: Shape, bullet: bool) -> (f32, bool) {
    let mut fast = dynamic(at(-3.0, 2.0, 0.0));
    (fast.velocity, fast.bullet) = (v(300.0, 0.0, 0.0), bullet);
    let (id, _) = add(world, &fast, shape);
    let (mut farthest, mut told) = (f32::MIN, false);
    for _ in 0..20 {
        steps(world, 1);
        world.check();
        farthest = farthest.max(world.body(id).expect("it is there").pose.at.x);
        told |= world
            .events()
            .iter()
            .any(|event| matches!(event, Event::Began { blow, .. } if blow.impulse > 0.0));
    }
    (farthest, told)
}

#[test]
fn what_is_fast_does_not_go_through_a_wall() {
    for shape in [ball(0.05), capsule(0.1, 0.04), cube(Vec3::splat(0.05))] {
        let mut world = world();
        thin_wall(&mut world, Kind::Static);
        let (farthest, told) = thrown(&mut world, shape.clone(), false);
        assert!(farthest < 0.0, "{shape:?} got to {farthest}");
        assert!(told, "{shape:?} hit nothing");
    }
    let config = Config {
        sweep: false,
        ..Config::default()
    };
    let mut world = World::new(config).expect("a world");
    thin_wall(&mut world, Kind::Static);
    assert!(
        thrown(&mut world, ball(0.05), false).0 > 10.0,
        "it was not fast enough to show anything"
    );
}

/// The same world with and without it, since a game may want both.
#[test]
fn whether_what_is_fast_is_stopped_can_be_changed() {
    let mut world = world();
    thin_wall(&mut world, Kind::Static);
    for sweep in [false, true, false] {
        world.set_sweep(sweep);
        let farthest = thrown(&mut world, ball(0.05), false).0;
        assert_eq!(farthest < 0.0, sweep, "{sweep}: got to {farthest}");
    }
}

#[test]
fn a_world_says_how_fast_things_may_be() {
    let far = |most_speed, speed| {
        let config = Config {
            most_speed,
            gravity: Vec3::ZERO,
            ..Config::default()
        };
        let mut world = World::new(config).expect("a world");
        let start = NewBody {
            velocity: v(speed, 0.0, 0.0),
            ..dynamic(at(0.0, 0.0, 0.0))
        };
        // Alone, and as one of more than eight, which are moved together.
        let (id, _) = add(&mut world, &start, ball(0.05));
        for i in 1..12 {
            let start = NewBody {
                pose: at(0.0, 0.0, 3.0 * i as f32),
                ..start.clone()
            };
            add(&mut world, &start, ball(0.05));
        }
        steps(&mut world, 60);
        let all: Vec<f32> = (world.awake())
            .map(|id| world.body(id).expect("a body").pose.at.x)
            .collect();
        assert_eq!(all.len(), 12);
        let first = world.body(id).expect("a body").pose.at.x;
        assert!(all.iter().all(|x| *x == first), "{all:?}");
        first
    };
    for (most, speed, want) in [
        (Config::default().most_speed, 3000.0, 400.0),
        (10_000.0, 3000.0, 3000.0),
        (10_000.0, 20_000.0, 10_000.0),
        (5.0, 9.0, 5.0),
    ] {
        let went = far(most, speed);
        assert!((went - want).abs() < 1e-3 * want, "{most}, {speed}: {went}");
    }
    // At three kilometres in a second a wall of a few centimetres still stops it.
    let config = Config {
        most_speed: 10_000.0,
        ..Config::default()
    };
    let mut world = World::new(config).expect("a world");
    thin_wall(&mut world, Kind::Static);
    let mut fast = dynamic(at(-3.0, 2.0, 0.0));
    fast.velocity = v(3000.0, 0.0, 0.0);
    let (id, _) = add(&mut world, &fast, ball(0.05));
    for _ in 0..20 {
        steps(&mut world, 1);
        assert!(world.body(id).expect("a body").pose.at.x < 0.0);
    }
    for wrong in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let config = Config {
            most_speed: wrong,
            ..Config::default()
        };
        assert!(World::new(config).is_err(), "{wrong}");
    }
}

#[test]
fn a_bullet_does_not_go_through_what_moves() {
    let hit = |bullet| {
        let mut world = world();
        let wall = thin_wall(&mut world, Kind::Dynamic);
        world.push(wall, v(0.0, 0.0, 0.01), None).expect("a push");
        let (_, told) = thrown(&mut world, ball(0.05), bullet);
        (told, world.body(wall).expect("it is there").velocity.x)
    };
    let (told, speed) = hit(true);
    assert!(
        told && speed > 0.1,
        "told {told}, the wall moves at {speed}"
    );
    assert!(!hit(false).0, "it was not fast enough to show anything");
}

#[test]
fn a_ray_finds_what_was_moved_a_moment_ago() {
    let mut world = world();
    let (box_, collider) = add(
        &mut world,
        &dynamic(at(0.0, 5.0, 0.0)),
        cube(Vec3::splat(0.5)),
    );
    let down = |world: &World, x: f32| {
        let found = (world.space()).ray(v(x, 20.0, 0.0), v(0.0, -1.0, 0.0), 100.0, |_, _| true);
        found.map(|found| world.collider_id(found.collider))
    };
    assert_eq!(down(&world, 0.0), Some(collider));
    world.set_pose(box_, at(3.0, 5.0, 0.0)).expect("a pose");
    assert_eq!(
        (down(&world, 0.0), down(&world, 3.0)),
        (None, Some(collider))
    );
    world.remove_body(box_).expect("it is there");
    assert_eq!(down(&world, 3.0), None);
}

/// Contacts that hardly move are not worked out anew, but one with another shape is another contact.
#[test]
fn what_gets_another_shape_rests_on_that() {
    let mut world = world();
    floor(&mut world);
    let (body, wide) = add(&mut world, &dynamic(at(0.0, 0.5, 0.0)), ball(0.5));
    steps(&mut world, 60);
    assert!((height(&world, body) - 0.5).abs() < 0.006);
    // The new one takes the place of the old one in all lists, and its centre is where that one was.
    world.remove_collider(wide).unwrap();
    let narrow = NewCollider::new(cube(v(0.4, 0.3, 0.4)));
    let narrow = world.add_collider(body, &narrow).unwrap();
    assert_eq!(narrow.index(), wide.index());
    steps(&mut world, 60);
    assert!((height(&world, body) - 0.3).abs() < 0.006);
    // One more below it moves its centre, and it rests on that.
    let foot = Hull::cube(v(0.4, 0.1, 0.4)).unwrap();
    let foot = foot.scaled(Vec3::ONE, &at(0.0, -0.4, 0.0)).unwrap();
    let foot = NewCollider::new(Shape::Hull(Arc::new(foot)));
    world.add_collider(body, &foot).unwrap();
    world.set_pose(body, at(0.0, 0.51, 0.0)).unwrap();
    steps(&mut world, 60);
    assert!((height(&world, body) - 0.5).abs() < 0.006);
    world.check();
}

/// A second tree for rays is made while the game goes on, when it is ready is up to the threads, and
/// meanwhile things come, go and move. Whoever asks notices nothing of that: a world that was never asked
/// before, one that is asked all the time, and a copy of that one taken on the way give the same answers.
#[test]
fn rays_and_casts_find_the_same_whichever_tree_they_go_through() {
    let mut dice = Dice(77);
    let mut asked = world();
    let shapes = [cube(v(0.6, 0.4, 0.5)), ball(0.5), capsule(0.4, 0.3)];
    let mut stand = Vec::new();
    let place = |dice: &mut Dice| v(dice.side(), dice.side(), dice.side()) * 20.0;
    for i in 0..3000 {
        let at = Pose::new(place(&mut dice), dice.turn());
        let new = NewBody {
            pose: at,
            ..NewBody::default()
        };
        // Some stand twice in the same place, and then the first one is found.
        for _ in 0..1 + usize::from(i % 5 == 0) {
            stand.push(add(&mut asked, &new, shapes[i % 3].clone()).0);
        }
    }
    let mut quiet = asked.clone();
    let mut copy = None;
    let mover = capsule(0.3, 0.2);
    let (mut slow, mut quick) = (0, 0);
    let mut step = 0;
    // Until the second tree has been there for a while.
    while quick < 20 {
        step += 1;
        assert!(step < 100_000, "it is never ready");
        let mut worlds: Vec<&mut World> = vec![&mut asked, &mut quiet];
        worlds.extend(&mut copy);
        let (gone, new) = (dice.below(stand.len()), place(&mut dice));
        let moved = dice.below(stand.len() - 1);
        let gone = stand.swap_remove(gone);
        let new = NewBody {
            pose: Pose::new(new, dice.turn()),
            ..NewBody::default()
        };
        let to = Pose::new(place(&mut dice), dice.turn());
        let mut ids = Vec::new();
        for world in &mut worlds {
            world.remove_body(gone).unwrap();
            ids.push(add(world, &new, shapes[step % 3].clone()).0);
            world.set_pose(stand[moved], to).unwrap();
            world.step(DT).unwrap();
        }
        assert!(ids.iter().all(|id| *id == ids[0]));
        stand.push(ids[0]);
        if asked.space().broad.is_quick_for_rays() {
            quick += 1;
        } else {
            slow += 1;
        }
        // Once a copy was asked, it is no longer one that never was.
        let never = quiet.clone();
        let mut rays = Vec::new();
        for _ in 0..40 {
            let (from, way) = (place(&mut dice) * 1.5, dice.way());
            let ray = |world: &World| world.space().ray(from, way, 60.0, |_, _| true);
            let start = Pose::new(from, dice.turn());
            let cast = Cast::new(way, 60.0);
            let cast = |world: &World| world.space().cast(&mover, &start, &cast, |_, _| true);
            let expected = (ray(&never), cast(&never));
            assert_eq!((ray(&asked), cast(&asked)), expected, "step {step}");
            if let Some(copy) = &copy {
                assert_eq!((ray(copy), cast(copy)), expected, "step {step}, the copy");
            }
            rays.push((Ray::new(from, way, 60.0), expected.0));
        }
        let mut many: Vec<Ray> = rays.iter().map(|one| one.0).collect();
        (asked.space()).rays(&Pool::one(), &mut many, |_, _| true);
        assert!(many.iter().zip(&rays).all(|(ray, one)| ray.found == one.1));
        assert!(!never.space().broad.is_quick_for_rays());
        if step == 2 {
            copy = Some(asked.clone());
        }
    }
    assert!(slow >= 2, "it was there at once");
}
