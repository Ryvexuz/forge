//! Faults a player notices in how characters move and what they touch.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;
use threads::Pool;

const HERO: Id = 5;

fn hero(w: &mut World, at: Vec3) {
    w.add_character(HERO, &CharacterSpec::default(), at)
        .unwrap();
}

fn position(w: &World, id: Id) -> Vec3 {
    w.body(id).unwrap().transform.translation
}

/// Walks one second in each of several directions and at two speeds, and
/// lists every way the distance covered was wrong.
fn walk_everywhere(ground: impl Fn(&mut World), start: impl Fn(f32, f32) -> Vec3) -> Vec<String> {
    let mut wrong = Vec::new();
    for speed in [2.0f32, 6.0] {
        for (n, degrees) in [0.0f32, 37.0, 90.0, 143.0, 180.0, 251.0, 270.0, 319.0]
            .into_iter()
            .enumerate()
        {
            let mut w = world();
            ground(&mut w);
            hero(&mut w, start(0.13 * n as f32, 0.07 * n as f32));
            run(&mut w, 0.5);
            let way = v(degrees.to_radians().sin(), 0.0, degrees.to_radians().cos());
            w.walk(HERO, v(way.x * speed, 0.0, way.z * speed)).unwrap();
            let wanted = speed * DT;
            let mut last = position(&w, HERO);
            let (mut total, mut least) = (0.0, f32::MAX);
            for _ in 0..60 {
                w.step(DT).unwrap();
                let now = position(&w, HERO);
                let moved = (now.x - last.x) * way.x + (now.z - last.z) * way.z;
                least = least.min(moved);
                total += moved;
                last = now;
            }
            let distance = 60.0 * wanted;
            if (total - distance).abs() > 0.005 * distance || least < 0.95 * wanted {
                wrong.push(format!(
                    "{speed} m/s at {degrees}°: covered {total} of {distance}, shortest step {} of {wanted}",
                    least
                ));
            }
        }
    }
    wrong
}

#[test]
fn walking_on_flat_ground_does_not_stutter() {
    let wrong = walk_everywhere(|w| floor(w, 1), |x, z| v(x, 0.95, z));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn walking_on_a_twenty_degree_slope_does_not_stutter() {
    let angle = 20f32.to_radians();
    let slope = |w: &mut World| {
        let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), -angle);
        let down = turn.rotate_vec(v(0.0, -0.5, 0.0));
        let mut slab = fixed(cube(v(60.0, 1.0, 60.0)), down);
        slab.transform.rotation = turn;
        w.add(1, &slab).unwrap();
    };
    let wrong = walk_everywhere(slope, |x, z| v(x, z * angle.tan() + 1.0, z));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Gently rolling ground, at most about 11 degrees.
fn rolling(x: f32, z: f32) -> f32 {
    0.2 * (x * 0.9).sin() * (z * 0.7).sin()
}

const CELLS: usize = 80;
const HALF: f32 = 20.0;

fn grid(i: usize) -> f32 {
    -HALF + 2.0 * HALF * i as f32 / CELLS as f32
}

#[test]
fn walking_over_a_triangle_mesh_does_not_stutter() {
    for height in [|_, _| 0.0, rolling] as [fn(f32, f32) -> f32; 2] {
        let mesh = |w: &mut World| {
            let mut vertices = Vec::new();
            let mut indices = Vec::new();
            for iz in 0..=CELLS {
                for ix in 0..=CELLS {
                    vertices.push(v(grid(ix), height(grid(ix), grid(iz)), grid(iz)));
                }
            }
            let side = CELLS as u32 + 1;
            for iz in 0..CELLS as u32 {
                for ix in 0..CELLS as u32 {
                    let i = iz * side + ix;
                    indices.push([i, i + side, i + 1]);
                    indices.push([i + 1, i + side, i + side + 1]);
                }
            }
            let shape = Shape::TriMesh { vertices, indices };
            w.add(1, &fixed(shape, Vec3::ZERO)).unwrap();
        };
        let wrong = walk_everywhere(mesh, |x, z| v(x, height(x, z) + 1.0, z));
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}

#[test]
fn walking_over_a_heightfield_does_not_stutter() {
    let field = |w: &mut World| {
        let heights = (0..=CELLS)
            .flat_map(|iz| (0..=CELLS).map(move |ix| rolling(grid(ix), grid(iz))))
            .collect();
        let shape = Shape::Heightfield {
            heights,
            columns: CELLS + 1,
            size: v(2.0 * HALF, 1.0, 2.0 * HALF),
        };
        w.add(1, &fixed(shape, Vec3::ZERO)).unwrap();
    };
    let wrong = walk_everywhere(field, |x, z| v(x, rolling(x, z) + 1.0, z));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_heightfield_is_where_its_heights_say() {
    let mut w = world();
    let columns = 5;
    // Rises along x, and by ten times as much along z.
    let heights = (0..3)
        .flat_map(|z| (0..columns).map(move |x| x as f32 + 10.0 * z as f32))
        .collect();
    let shape = Shape::Heightfield {
        heights,
        columns,
        size: v(8.0, 0.5, 4.0),
    };
    w.add(1, &fixed(shape, Vec3::ZERO)).unwrap();
    let down = v(0.0, -1.0, 0.0);
    for (x, z, height) in [(-3.9, -1.9, 0.0), (3.9, -1.9, 2.0), (-3.9, 1.9, 10.0)] {
        let hit = w
            .raycast(v(x, 50.0, z), down, 100.0, &QueryFilter::default())
            .unwrap();
        close(hit.point.y, height, 0.3);
    }
}

#[test]
fn walking_over_the_seams_between_boxes_does_not_stutter() {
    let tiles = |w: &mut World| {
        for x in 0..24 {
            for z in 0..24 {
                let at = v(x as f32 - 11.5, -0.5, z as f32 - 11.5);
                w.add(100 + x * 24 + z, &fixed(cube(v(1.0, 1.0, 1.0)), at))
                    .unwrap();
            }
        }
    };
    let wrong = walk_everywhere(tiles, |x, z| v(x, 0.95, z));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A platform that rests, goes one way, stops, comes back and stops, moved by
/// `pose` of the distance it has travelled. The rider must stay on its spot.
fn ride(by_velocity: Option<Vec3>, pose: impl Fn(f32) -> (Vec3, Quat), speed: f32) {
    let (start, turn) = pose(0.0);
    let mut platform = BodySpec::new(cube(v(8.0, 0.5, 8.0)), BodyType::Kinematic, start);
    platform.transform.rotation = turn;
    let mut travelled = 0.0;
    stays_put(&platform, |w, direction| {
        if let Some(velocity) = by_velocity {
            let v_now = v(
                velocity.x * direction,
                velocity.y * direction,
                velocity.z * direction,
            );
            w.set_velocity(2, v_now).unwrap();
        } else {
            travelled += direction * speed * DT;
            let (to, turn) = pose(travelled);
            w.set_transform(2, to, turn).unwrap();
        }
    });
}

/// Puts a rider on `platform`, which `drive` then sets going one way, stops,
/// brings back and stops. The rider must stay on its spot.
fn stays_put(platform: &BodySpec, mut drive: impl FnMut(&mut World, f32)) {
    let mut w = world();
    let start = platform.transform.translation;
    w.add(2, platform).unwrap();
    hero(&mut w, v(2.0, start.y + 0.25 + 0.91, 0.5));
    run(&mut w, 0.5);
    let spot = |w: &World| {
        let platform = w.body(2).unwrap().transform;
        let rider = position(w, HERO);
        platform.rotation.conjugate().rotate_vec(v(
            rider.x - platform.translation.x,
            rider.y - platform.translation.y,
            rider.z - platform.translation.z,
        ))
    };
    let home = spot(&w);
    let mut worst = 0.0f32;
    let mut when = 0;
    for step in 0..300 {
        let direction = match step / 60 {
            1 => 1.0,
            3 => -1.0,
            _ => 0.0,
        };
        drive(&mut w, direction);
        w.step(DT).unwrap();
        let now = spot(&w);
        let off =
            ((now.x - home.x).powi(2) + (now.y - home.y).powi(2) + (now.z - home.z).powi(2)).sqrt();
        if off > worst {
            (worst, when) = (off, step);
        }
        assert_eq!(w.character(HERO).unwrap().ground, Some(2), "step {step}");
    }
    assert!(worst < 1e-3, "{worst} m from its spot at step {when}");
}

#[test]
fn a_rider_stays_put_on_a_sliding_platform() {
    let slide = |d| (v(d, 2.0, 0.0), Quat::IDENTITY);
    ride(None, slide, 2.0);
    ride(None, slide, 8.0);
    ride(Some(v(3.0, 0.0, 1.0)), slide, 0.0);
}

#[test]
fn a_rider_stays_put_on_a_lift() {
    let lift = |d| (v(0.0, 2.0 + d, 0.0), Quat::IDENTITY);
    ride(None, lift, 1.0);
    ride(None, lift, 5.0);
    ride(Some(v(0.0, 3.0, 0.0)), lift, 0.0);
}

#[test]
fn a_rider_stays_put_on_a_turning_platform() {
    let turn = |d| (v(0.0, 2.0, 0.0), Quat::from_axis_angle(v(0.0, 1.0, 0.0), d));
    ride(None, turn, 1.0);
    ride(None, turn, 3.0);
}

#[test]
fn a_rider_stays_put_on_a_platform_turning_by_angular_velocity() {
    let kinematic = BodySpec::new(
        cube(v(8.0, 0.5, 8.0)),
        BodyType::Kinematic,
        v(0.0, 2.0, 0.0),
    );
    // A turntable of its own, heavy enough not to mind the rider.
    let mut dynamic = BodySpec::new(
        cube(v(8.0, 0.5, 8.0)),
        BodyType::Dynamic { mass: 1.0e6 },
        v(0.0, 2.0, 0.0),
    );
    dynamic.gravity_scale = 0.0;
    dynamic.locked_rotation = [true, false, true];
    dynamic.can_sleep = false;
    for platform in [kinematic, dynamic] {
        for spin in [1.0, 3.0] {
            stays_put(&platform, |w, direction| {
                w.set_angular_velocity(2, v(0.0, spin * direction, 0.0))
                    .unwrap();
            });
        }
    }
}

#[test]
fn a_kinematic_body_turns_and_travels_by_its_velocities() {
    let mut w = world();
    let mut spec = BodySpec::new(
        cube(v(1.0, 1.0, 1.0)),
        BodyType::Kinematic,
        v(0.0, 2.0, 0.0),
    );
    // Given with the body, as a level gives them.
    spec.velocity = v(1.0, 0.0, 0.0);
    spec.angular_velocity = v(0.0, 1.5, 0.0);
    w.add(1, &spec).unwrap();
    run(&mut w, 1.0);
    let state = w.body(1).unwrap();
    assert_eq!(state.velocity, v(1.0, 0.0, 0.0));
    assert_eq!(state.angular_velocity, v(0.0, 1.5, 0.0));
    let ahead = state.transform.rotation.rotate_vec(v(1.0, 0.0, 0.0));
    assert!((state.transform.translation.x - 1.0).abs() < 1e-4);
    assert!((ahead.x - 1.5f32.cos()).abs() < 1e-4, "{ahead:?}");
    assert!((ahead.z + 1.5f32.sin()).abs() < 1e-4, "{ahead:?}");
}

/// The begin (true) and end (false) events of one pair over some steps.
fn touches(w: &mut World, seen: &mut Vec<bool>, pair: (Id, Id), steps: usize) {
    for _ in 0..steps {
        w.step(DT).unwrap();
        for event in w.events() {
            if event.pair() == pair {
                seen.push(matches!(event, ContactEvent::Begin { .. }));
            }
        }
    }
}

#[test]
fn a_character_touching_a_wall_reports_it_once_and_its_leaving() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &fixed(cube(v(1.0, 4.0, 8.0)), v(3.0, 2.0, 0.0)))
        .unwrap();
    hero(&mut w, v(0.0, 0.95, 0.0));
    let (mut ground, mut wall) = (Vec::new(), Vec::new());
    w.walk(HERO, v(3.0, 0.0, 0.0)).unwrap();
    for _ in 0..90 {
        w.step(DT).unwrap();
        for event in w.events() {
            match *event {
                ContactEvent::Begin { a: 1, b: HERO, .. } => ground.push(true),
                ContactEvent::End { a: 1, b: HERO, .. } => ground.push(false),
                ContactEvent::Begin {
                    a: 2,
                    b: HERO,
                    sensor,
                    normal,
                    point,
                    impulse,
                    closing,
                } => {
                    assert!(!sensor);
                    // From the wall towards the character.
                    assert!(normal.x < -0.99, "{normal:?}");
                    close(point.x, 2.5, 0.05);
                    // 75 kg arriving at 3 m/s.
                    close(closing, 3.0, 0.1);
                    close(impulse, 225.0, 25.0);
                    wall.push(true);
                }
                ContactEvent::End { a: 2, b: HERO, .. } => wall.push(false),
                _ => {}
            }
        }
    }
    assert_eq!((ground, wall.clone()), (vec![true], vec![true]));
    w.walk(HERO, v(-3.0, 0.0, 0.0)).unwrap();
    touches(&mut w, &mut wall, (2, HERO), 30);
    assert_eq!(wall, [true, false]);
}

#[test]
fn a_character_notices_moving_things_and_other_characters() {
    let mut w = world();
    floor(&mut w, 1);
    hero(&mut w, v(0.0, 0.95, 0.0));
    w.add(
        3,
        &BodySpec::new(
            cube(v(0.5, 2.0, 2.0)),
            BodyType::Kinematic,
            v(2.0, 1.0, 0.0),
        ),
    )
    .unwrap();
    w.add_character(7, &CharacterSpec::default(), v(-2.0, 0.95, 0.0))
        .unwrap();
    let mut mover = Vec::new();
    touches(&mut w, &mut mover, (3, HERO), 30);
    assert!(mover.is_empty());
    // The mover comes up to the character, stays, and leaves.
    w.set_velocity(3, v(-1.45, 0.0, 0.0)).unwrap();
    touches(&mut w, &mut mover, (3, HERO), 60);
    w.set_velocity(3, Vec3::ZERO).unwrap();
    touches(&mut w, &mut mover, (3, HERO), 60);
    w.set_velocity(3, v(2.0, 0.0, 0.0)).unwrap();
    touches(&mut w, &mut mover, (3, HERO), 60);
    assert_eq!(mover, [true, false]);

    let mut friend = Vec::new();
    w.walk(7, v(2.0, 0.0, 0.0)).unwrap();
    touches(&mut w, &mut friend, (HERO, 7), 90);
    assert_eq!(
        friend,
        [true],
        "{:?} {:?}",
        position(&w, HERO),
        position(&w, 7)
    );
    w.remove(7).unwrap();
    touches(&mut w, &mut friend, (HERO, 7), 1);
    assert_eq!(friend, [true, false]);
}

/// Six steps of 0.2 m, each 0.4 m deep, up to a landing.
fn stairs(w: &mut World) {
    floor(w, 1);
    for n in 0..6 {
        let top = 0.2 * (n + 1) as f32;
        let depth = if n == 5 { 6.0 } else { 0.4 };
        let at = v(0.0, top / 2.0, 1.0 + 0.4 * n as f32 + depth / 2.0);
        w.add(10 + n, &fixed(cube(v(4.0, top, depth)), at)).unwrap();
    }
}

#[test]
fn stairs_are_walked_up_and_down_at_full_speed_on_the_ground() {
    let mut w = world();
    stairs(&mut w);
    hero(&mut w, v(0.0, 0.91, 0.0));
    run(&mut w, 0.5);
    for (speed, height) in [(2.0, 2.11), (-2.0, 0.91)] {
        w.walk(HERO, v(0.0, 0.0, speed)).unwrap();
        let mut last = position(&w, HERO).z;
        for step in 0..120 {
            w.step(DT).unwrap();
            let now = position(&w, HERO);
            assert!(
                (now.z - last) / (speed * DT) > 0.95,
                "step {step} at {now:?}: {}",
                now.z - last
            );
            assert!(
                w.character(HERO).unwrap().grounded,
                "step {step} at {now:?}"
            );
            last = now.z;
        }
        close(position(&w, HERO).y, height, 0.01);
    }
}

#[test]
fn stairs_of_every_usual_size_are_walked_at_every_speed() {
    let sizes = [
        (0.15, 0.35),
        (0.17, 0.29),
        (0.2, 0.3),
        (0.2, 0.26),
        (0.3, 0.3),
    ];
    for (high, deep) in sizes {
        for speed in [0.5, 1.0, 2.0, 3.0, 4.0, 6.0] {
            let mut w = world();
            floor(&mut w, 1);
            for n in 0..8 {
                let (top, front) = (high * (n + 1) as f32, 1.0 + deep * n as f32);
                let long = if n == 7 { 20.0 } else { deep };
                let at = v(0.0, top / 2.0, front + long / 2.0);
                w.add(10 + n, &fixed(cube(v(4.0, top, long)), at)).unwrap();
            }
            hero(&mut w, v(0.0, 0.91, 0.0));
            run(&mut w, 0.5);
            // All the way up, and back down.
            let way = 2.0 + 8.0 * deep;
            for (speed, height) in [(speed, 8.0 * high + 0.91), (-speed, 0.91)] {
                w.walk(HERO, v(0.0, 0.0, speed)).unwrap();
                run(&mut w, way / speed.abs());
                let at = position(&w, HERO);
                let end = if speed > 0.0 { way } else { 0.0 };
                close(at.z, end, 0.05 * way + 0.1);
                close(at.y, height, 0.01);
            }
        }
    }
}

const SPEEDS: [f32; 9] = [0.05, 0.1, 0.2, 0.3, 0.5, 1.0, 2.0, 4.0, 6.0];

/// How high the feet are of somebody who walked half a metre towards a ledge that they stood `near` to,
/// `degrees` off the straight way.
fn after_ledge(high: f32, speed: f32, degrees: f32, near: f32) -> f32 {
    let mut w = world();
    floor(&mut w, 1);
    let angle = degrees.to_radians();
    let turn = Quat::from_axis_angle(Vec3::Y, angle);
    let at = turn.rotate_vec(v(0.0, high / 2.0, 4.0));
    let mut ledge = fixed(cube(v(20.0, high, 8.0)), at);
    ledge.transform.rotation = turn;
    w.add(2, &ledge).unwrap();
    hero(&mut w, turn.rotate_vec(v(0.0, 0.91, -0.3 - near)));
    run(&mut w, 0.2);
    w.walk(HERO, v(0.0, 0.0, speed)).unwrap();
    run(&mut w, 0.5 / (speed * angle.cos()) + 0.3);
    position(&w, HERO).y - 0.91
}

#[test]
fn a_ledge_is_climbed_at_every_speed_if_it_is_no_higher_than_a_step() {
    // Below 0.4 m/s nobody got onto one of 0.15 m or more: they went up its edge little by little, and
    // slid back halfway.
    let step = CharacterSpec::default().step_height;
    std::thread::scope(|all| {
        for high in [0.01, 0.05, 0.1, 0.15, 0.2, 0.25, 0.3, step, 0.38, 0.45, 0.6] {
            all.spawn(move || {
                for speed in SPEEDS {
                    for degrees in [0.0, 35.0, 65.0] {
                        for near in [0.012, 0.021, 0.034] {
                            let up = after_ledge(high, speed, degrees, near);
                            let end = if high <= step { high } else { 0.0 };
                            assert!(
                                (up - end).abs() < 0.005,
                                "{high} m at {speed} m/s, {degrees} degrees, {near} m away: {up}"
                            );
                        }
                    }
                }
            });
        }
    });
}

#[test]
fn nobody_creeps_up_a_slope_that_is_too_steep() {
    for degrees in [52.0f32, 60.0, 75.0] {
        for speed in SPEEDS {
            let mut w = world();
            floor(&mut w, 1);
            let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), -degrees.to_radians());
            // Its face goes through the edge of the floor at z = 1.
            let at = v(0.0, 0.0, 1.0) + turn.rotate_vec(v(0.0, -0.5, 0.0));
            let mut slope = fixed(cube(v(10.0, 1.0, 20.0)), at);
            slope.transform.rotation = turn;
            w.add(2, &slope).unwrap();
            hero(&mut w, v(0.0, 0.91, 0.4));
            run(&mut w, 0.2);
            w.walk(HERO, v(0.3 * speed, 0.0, speed)).unwrap();
            run(&mut w, 1.0 / speed + 1.0);
            let up = position(&w, HERO).y - 0.91;
            assert!(up < 0.1, "{degrees} degrees at {speed} m/s: {up}");
        }
    }
}

/// A slab rising toward +z through the origin, and how high it is at `z`.
fn slab(w: &mut World, degrees: f32) -> impl Fn(f32) -> f32 + use<> {
    let angle = degrees.to_radians();
    let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), -angle);
    let mut spec = fixed(cube(v(20.0, 1.0, 40.0)), turn.rotate_vec(v(0.0, -0.5, 0.0)));
    spec.transform.rotation = turn;
    w.add(1, &spec).unwrap();
    move |z| z * angle.tan()
}

#[test]
fn a_character_stands_still_on_a_walkable_slope_and_slides_down_a_steep_one() {
    for (degrees, slides) in [(20.0f32, false), (45.0, false), (60.0, true)] {
        let mut w = world();
        let height = slab(&mut w, degrees);
        let start = v(0.0, height(3.0) + 1.6, 3.0);
        hero(&mut w, start);
        run(&mut w, 1.0);
        let settled = position(&w, HERO);
        run(&mut w, 3.0);
        let end = position(&w, HERO);
        let moved = ((end.y - settled.y).powi(2) + (end.z - settled.z).powi(2)).sqrt();
        if slides {
            assert!(moved > 2.0 && end.y < settled.y, "{degrees}°: {moved}");
        } else {
            assert!(moved < 1e-3, "{degrees}°: {moved}");
            assert!(w.character(HERO).unwrap().grounded);
        }
    }
}

#[test]
fn walking_into_a_wall_at_an_angle_slides_along_it_without_trembling() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &fixed(cube(v(1.0, 4.0, 40.0)), v(2.0, 2.0, 0.0)))
        .unwrap();
    hero(&mut w, v(0.0, 0.91, 0.0));
    run(&mut w, 0.5);
    w.walk(HERO, v(2.0, 0.0, 1.0)).unwrap();
    run(&mut w, 1.5);
    let mut last = position(&w, HERO);
    for _ in 0..120 {
        w.step(DT).unwrap();
        let now = position(&w, HERO);
        // The wall face is at 1.5 and the radius 0.3.
        close(now.x, 1.19, 2e-3);
        close(now.z - last.z, DT, 1e-4);
        close(now.y, 0.91, 1e-3);
        last = now;
    }
}

#[test]
fn a_low_ceiling_lets_a_character_walk_under_it_and_stops_its_jump() {
    let mut w = world();
    floor(&mut w, 1);
    // 1.9 m of room for a character 1.8 m tall.
    w.add(2, &fixed(cube(v(4.0, 1.0, 4.0)), v(0.0, 2.4, 3.0)))
        .unwrap();
    hero(&mut w, v(0.0, 0.91, 0.0));
    run(&mut w, 0.5);
    w.walk(HERO, v(0.0, 0.0, 2.0)).unwrap();
    run(&mut w, 1.5);
    close(position(&w, HERO).z, 3.0, 0.02);
    close(position(&w, HERO).y, 0.91, 1e-3);
    w.walk(HERO, Vec3::ZERO).unwrap();
    w.jump(HERO, 5.0).unwrap();
    let mut top = 0.0f32;
    for _ in 0..60 {
        w.step(DT).unwrap();
        top = top.max(position(&w, HERO).y);
    }
    assert!((0.92..1.01).contains(&top), "{top}");
    close(position(&w, HERO).y, 0.91, 1e-3);
}

#[test]
fn characters_that_appear_in_the_same_place_step_apart() {
    let mut w = world();
    w.add(1, &fixed(cube(v(40.0, 1.0, 40.0)), v(0.0, -0.5, 0.0)))
        .unwrap();
    for id in [2, 3] {
        let spec = CharacterSpec::default();
        w.add_character(id, &spec, v(0.0, 0.95, 0.0)).unwrap();
    }
    for _ in 0..60 {
        w.step(1.0 / 60.0).unwrap();
    }
    let [a, b] = [2, 3].map(|id| w.body(id).unwrap().transform.translation);
    let radii = 2.0 * CharacterSpec::default().radius;
    // Each gets out by itself, as if the other stayed.
    let apart = (a - b).length();
    assert!((radii - 0.01..2.0 * radii).contains(&apart), "{a:?} {b:?}");
    assert!((a + b).length() < 2.0, "{a:?} {b:?}");
}

/// Another one that comes to be in it from above, as when the way of a player is worked out anew over
/// the net, pushes it aside and not into the floor.
#[test]
fn nobody_is_pressed_into_the_floor_by_another() {
    for up in [0.2, 0.8, 1.1, 1.4, 1.7] {
        for aside in [0.0, 0.05, 0.2, 0.4] {
            let mut w = world();
            floor(&mut w, 1);
            w.add(2, &fixed(cube(v(1.0, 4.0, 40.0)), v(0.92, 2.0, 0.0)))
                .unwrap();
            hero(&mut w, v(0.0, 0.91, 0.0));
            run(&mut w, 0.1);
            let there = position(&w, HERO) + v(-aside, up, 0.0);
            let spec = CharacterSpec::default();
            w.add_character(HERO + 1, &spec, there).unwrap();
            for step in 0..60 {
                if step < 8 {
                    w.teleport(HERO + 1, there, Quat::IDENTITY).unwrap();
                }
                w.walk(HERO, v(2.0, 0.0, 0.5)).unwrap();
                w.step(DT).unwrap();
                let at = position(&w, HERO);
                assert!(at.y > 0.9, "{at:?} in step {step}, {up} up, {aside} aside");
            }
        }
    }
}

#[test]
fn two_characters_walking_into_each_other_stop_without_passing() {
    let mut w = world();
    floor(&mut w, 1);
    hero(&mut w, v(-1.5, 0.91, 0.0));
    w.add_character(7, &CharacterSpec::default(), v(1.5, 0.91, 0.0))
        .unwrap();
    run(&mut w, 0.5);
    w.walk(HERO, v(2.0, 0.0, 0.0)).unwrap();
    w.walk(7, v(-2.0, 0.0, 0.0)).unwrap();
    run(&mut w, 2.0);
    let held = (position(&w, HERO).x, position(&w, 7).x);
    for _ in 0..60 {
        w.step(DT).unwrap();
        let (a, b) = (position(&w, HERO), position(&w, 7));
        // Two radii apart, give or take a step's overlap.
        assert!((0.55..0.66).contains(&(b.x - a.x)), "{} apart", b.x - a.x);
        close(a.x, held.0, 0.02);
        close(a.y, 0.91, 0.01);
    }
}

/// Sixty characters pressing into each other, crates and a moving platform:
/// with enough of them they are planned on several threads.
#[test]
fn a_crowd_does_the_same_on_any_number_of_threads() {
    let crowd = |threads: usize| {
        let mut w = World::new(Config {
            pool: Pool::new(threads),
            ..Config::default()
        })
        .unwrap();
        floor(&mut w, 1);
        for n in 0..10 {
            let at = v(n as f32 * 0.9 - 4.0, 0.3, 0.0);
            w.add(100 + n, &dynamic(cube(v(0.6, 0.6, 0.6)), 10.0, at))
                .unwrap();
        }
        let mut platform = BodySpec::new(
            cube(v(6.0, 0.4, 2.0)),
            BodyType::Kinematic,
            v(0.0, 0.0, -5.0),
        );
        platform.velocity = v(0.4, 0.0, 0.0);
        w.add(2, &platform).unwrap();
        for n in 0..60_u64 {
            let at = v(
                (n % 10) as f32 * 0.7 - 3.0,
                1.2,
                (n / 10) as f32 * 1.1 - 4.0,
            );
            w.add_character(1000 + n, &CharacterSpec::default(), at)
                .unwrap();
            // Everyone heads for the middle.
            w.walk(1000 + n, v(-at.x * 0.5, 0.0, -at.z * 0.5)).unwrap();
        }
        let mut seen = Vec::new();
        for _ in 0..180 {
            w.step(DT).unwrap();
            seen.push(w.events().to_vec());
        }
        (w.state_hash(), seen)
    };
    let (hash, events) = crowd(1);
    assert!(events.iter().any(|step| !step.is_empty()));
    for threads in [2, 6] {
        let (other, seen) = crowd(threads);
        assert_eq!(other, hash, "{threads} threads");
        assert_eq!(seen, events, "{threads} threads");
    }
}

/// Walks, jumps and falls over a step, on a platform that goes up and down and against a wall.
fn course(steps: std::ops::Range<usize>, w: &mut World, seen: &mut Vec<Vec3>) {
    for step in steps {
        let angle = step as f32 * 0.05;
        let up = if step % 100 == 50 {
            4.0
        } else {
            w.velocity(HERO).unwrap().y
        };
        w.set_velocity(HERO, v(4.0 * angle.cos(), up, 4.0 * angle.sin()))
            .unwrap();
        let height = 0.2 * (step as f32 * 0.04).sin() - 0.1;
        w.set_transform(3, v(1.6, height, 1.3), Quat::IDENTITY)
            .unwrap();
        w.step(DT).unwrap();
        seen.push(position(w, HERO));
    }
}

fn course_world() -> World {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &fixed(cube(v(1.0, 0.5, 1.0)), v(0.0, 0.25, 3.0)))
        .unwrap();
    let lift = BodySpec::new(
        cube(v(2.0, 0.5, 2.0)),
        BodyType::Kinematic,
        v(1.6, -0.1, 1.3),
    );
    w.add(3, &lift).unwrap();
    hero(&mut w, v(0.0, 0.95, 0.0));
    w
}

#[test]
fn a_character_goes_on_exactly_from_a_motion_that_was_kept() {
    let mut w = course_world();
    let mut first = Vec::new();
    let mut kept = Vec::new();
    for step in 0..300 {
        kept.push((w.motion(HERO).unwrap(), position(&w, 3)));
        course(step..step + 1, &mut w, &mut first);
    }
    let grounded = kept.iter().filter(|(m, _)| m.grounded).count();
    let riding = kept.iter().filter(|(m, _)| m.ground == Some(3)).count();
    assert!(
        (50..290).contains(&grounded) && riding > 10,
        "{grounded} {riding}"
    );

    // From every step the same way again, in the same world and in a new one.
    for back in (0..280).step_by(7) {
        let mut other = course_world();
        for w in [&mut w, &mut other] {
            let (motion, lift) = kept[back];
            w.teleport(3, lift, Quat::IDENTITY).unwrap();
            w.set_motion(HERO, &motion).unwrap();
            assert_eq!(w.motion(HERO), Some(motion));
            let mut again = Vec::new();
            course(back..back + 20, w, &mut again);
            assert_eq!(again, first[back..back + 20], "from step {back}");
        }
    }

    let broken = CharacterMotion {
        rise: f32::NAN,
        ..kept[0].0
    };
    assert!(w.set_motion(HERO, &broken).is_err());
    assert_eq!(w.set_motion(99, &kept[0].0), Err(Error::Unknown(99)));
    assert_eq!(w.motion(1), None);
}

#[test]
fn a_ray_can_meet_a_body_where_it_was() {
    let mut w = world();
    let spec = CharacterSpec {
        offset: v(0.0, 0.9, 0.0),
        ..CharacterSpec::default()
    };
    w.add_character(HERO, &spec, v(50.0, 0.0, 0.0)).unwrap();
    let cast = |at: Vec3, height: f32| {
        let (from, way) = (v(0.0, height, -5.0), v(0.0, 0.0, 3.0));
        w.raycast_moved(HERO, (at, Quat::IDENTITY), from, way, 10.0)
    };
    let hit = cast(Vec3::ZERO, 0.9).unwrap();
    assert_eq!(hit.id, HERO);
    close(hit.distance, 4.7, 1e-4);
    close(hit.point.z, -0.3, 1e-4);
    close(hit.normal.z, -1.0, 1e-4);
    // Over its head, beside it, behind the end of the ray, and nobody at all.
    assert_eq!(cast(Vec3::ZERO, 1.9), None);
    assert_eq!(cast(v(0.4, 0.0, 0.0), 0.9), None);
    assert_eq!(cast(v(0.0, 0.0, 6.0), 0.9), None);
    let (from, way) = (v(0.0, 0.9, -5.0), v(0.0, 0.0, 1.0));
    let nobody = w.raycast_moved(7, (Vec3::ZERO, Quat::IDENTITY), from, way, 10.0);
    assert_eq!(nobody, None);
    // It is still where it was.
    assert_eq!(position(&w, HERO), v(50.0, 0.0, 0.0));
}
