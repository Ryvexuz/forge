//! Locking rotation, resizing while running, and moving a character up and
//! down.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;

const HERO: Id = 5;

fn at(w: &World, id: Id) -> Vec3 {
    w.body(id).unwrap().transform.translation
}

/// Where the body's own x, y and z axes point.
fn axes(w: &World, id: Id) -> [Vec3; 3] {
    let turn = w.body(id).unwrap().transform.rotation;
    [v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0)].map(|axis| turn.rotate_vec(axis))
}

#[test]
fn a_locked_axis_does_not_turn() {
    let mut w = World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap();
    let mut spec = dynamic(cube(v(1.0, 1.0, 1.0)), 2.0, Vec3::ZERO);
    spec.locked_rotation = [true, false, true];
    spec.angular_velocity = v(3.0, 2.0, 4.0);
    w.add(1, &spec).unwrap();
    // Struck off centre, which would tumble it.
    let mut shot = dynamic(ball(0.2), 5.0, v(-3.0, 0.45, 0.4));
    shot.velocity = v(10.0, 0.0, 0.0);
    w.add(2, &shot).unwrap();
    run(&mut w, 1.0);
    let [_, up, _] = axes(&w, 1);
    close(up.y, 1.0, 1e-4);
    let spin = w.body(1).unwrap().angular_velocity;
    close(spin.x, 0.0, 1e-4);
    close(spin.z, 0.0, 1e-4);
    assert!(spin.y.abs() > 0.5, "{spin:?}");

    w.set_rotation_lock(1, [false, true, false]).unwrap();
    assert_eq!(w.body(1).unwrap().angular_velocity.y, 0.0);
    w.set_angular_velocity(1, v(2.0, 2.0, 0.0)).unwrap();
    run(&mut w, 0.5);
    let [_, up, _] = axes(&w, 1);
    assert!(up.y < 0.9, "it may tip again: {up:?}");
    assert_eq!(w.set_rotation_lock(9, [true; 3]), Err(Error::Unknown(9)));
}

#[test]
fn a_resized_body_keeps_its_mass_and_takes_up_its_new_room() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &dynamic(cube(v(1.0, 1.0, 1.0)), 4.0, v(0.0, 0.5, 0.0)))
        .unwrap();
    run(&mut w, 3.0);
    w.set_scale(2, v(2.0, 2.0, 2.0)).unwrap();
    assert_eq!(w.body(2).unwrap().transform.scale, v(2.0, 2.0, 2.0));
    let all = QueryFilter::default();
    let ray = |w: &World| {
        w.raycast(v(0.9, 9.0, 0.9), v(0.0, -1.0, 0.0), 20.0, &all)
            .unwrap()
            .id
    };
    assert_eq!(ray(&w), 2, "queries see the new size at once");
    run(&mut w, 2.0);
    close(at(&w, 2).y, 1.0, 0.02);
    // The mass is the same: an impulse moves it as fast as before.
    w.apply_impulse(2, v(0.0, 8.0, 0.0)).unwrap();
    close(w.velocity(2).unwrap().y, 2.0, 0.05);
    run(&mut w, 3.0);
    w.set_scale(2, v(0.5, 0.5, 0.5)).unwrap();
    run(&mut w, 3.0);
    close(at(&w, 2).y, 0.25, 0.01);
    assert!(w.set_scale(2, v(0.0, 1.0, 1.0)).is_err());
}

#[test]
fn a_resized_wall_and_character_keep_their_place() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &fixed(cube(v(1.0, 2.0, 4.0)), v(3.0, 1.0, 0.0)))
        .unwrap();
    w.add_character(HERO, &CharacterSpec::default(), v(0.0, 0.91, 0.0))
        .unwrap();
    run(&mut w, 0.5);
    w.set_scale(HERO, v(0.5, 0.5, 0.5)).unwrap();
    // Half as tall, on the same feet.
    close(at(&w, HERO).y, 0.46, 1e-3);
    run(&mut w, 0.5);
    close(at(&w, HERO).y, 0.46, 1e-3);
    w.set_scale(2, v(3.0, 1.0, 1.0)).unwrap();
    w.walk(HERO, v(3.0, 0.0, 0.0)).unwrap();
    run(&mut w, 2.0);
    // The wall now reaches from x = 1.5; the radius is 0.15.
    close(at(&w, HERO).x, 1.5 - 0.16, 5e-3);
    w.walk(HERO, Vec3::ZERO).unwrap();
    w.set_scale(HERO, v(1.0, 1.0, 1.0)).unwrap();
    run(&mut w, 0.5);
    close(at(&w, HERO).y, 0.91, 1e-3);
    assert!(w.character(HERO).unwrap().grounded);
}

#[test]
fn resizing_reports_only_the_touches_it_changes() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &dynamic(cube(v(1.0, 1.0, 1.0)), 4.0, v(0.0, 0.5, 0.0)))
        .unwrap();
    let zone = BodySpec::new(cube(v(1.0, 1.0, 1.0)), BodyType::Sensor, v(0.0, 3.0, 0.0));
    w.add(3, &zone).unwrap();
    run(&mut w, 1.0);
    let mut seen = Vec::new();
    let mut step = |w: &mut World, seconds: f32| {
        for _ in 0..(seconds / DT).round() as usize {
            w.step(DT).unwrap();
            seen.extend_from_slice(w.events());
        }
        std::mem::take(&mut seen)
    };
    // Still on the floor: nothing to report.
    w.set_scale(2, v(1.2, 1.2, 1.2)).unwrap();
    assert_eq!(step(&mut w, 1.0), []);
    // Grown into the zone above, then shrunk out of it again.
    w.set_scale(3, v(1.0, 5.0, 1.0)).unwrap();
    let grown = step(&mut w, 0.5);
    assert!(
        matches!(
            grown[..],
            [ContactEvent::Begin {
                a: 3,
                b: 2,
                sensor: true,
                ..
            }]
        ),
        "{grown:?}"
    );
    w.set_scale(3, v(1.0, 1.0, 1.0)).unwrap();
    assert_eq!(
        step(&mut w, 0.5),
        [ContactEvent::End {
            a: 3,
            b: 2,
            sensor: true
        }]
    );
}

fn standing() -> World {
    let mut w = world();
    floor(&mut w, 1);
    w.add_character(HERO, &CharacterSpec::default(), v(0.0, 0.91, 0.0))
        .unwrap();
    run(&mut w, 0.5);
    w
}

#[test]
fn a_jump_pad_throws_a_character_to_the_height_its_speed_gives() {
    let mut w = standing();
    let start = at(&w, HERO).y;
    w.set_velocity(HERO, v(0.0, 7.0, 0.0)).unwrap();
    let mut top = start;
    for _ in 0..120 {
        w.step(DT).unwrap();
        top = top.max(at(&w, HERO).y);
    }
    close(top - start, 49.0 / (2.0 * G), 0.1);
    assert!(w.character(HERO).unwrap().grounded);
}

#[test]
fn a_ladder_holds_and_moves_a_character_at_the_speed_asked_for() {
    let mut w = standing();
    let start = at(&w, HERO).y;
    for (speed, steps) in [(2.0, 60), (0.0, 60), (-1.0, 30)] {
        let before = at(&w, HERO).y;
        for _ in 0..steps {
            w.set_velocity(HERO, v(0.0, speed, 0.0)).unwrap();
            w.step(DT).unwrap();
        }
        close(at(&w, HERO).y - before, speed * steps as f32 * DT, 1e-3);
    }
    close(at(&w, HERO).y - start, 1.5, 1e-3);
    // Letting go, it falls back.
    run(&mut w, 2.0);
    close(at(&w, HERO).y, start, 1e-3);
}

/// Handing a character its own velocity back changes nothing, whatever it is
/// doing: scripts do this to set only the part across.
#[test]
fn handing_back_its_velocity_changes_nothing() {
    let scene = |echo: bool| {
        let mut w = world();
        floor(&mut w, 1);
        let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), -0.3);
        let mut ramp = fixed(cube(v(3.0, 0.4, 3.0)), v(0.0, 0.2, 2.5));
        ramp.transform.rotation = turn;
        w.add(2, &ramp).unwrap();
        let mut platform = BodySpec::new(
            cube(v(20.0, 0.5, 20.0)),
            BodyType::Kinematic,
            v(30.0, 3.0, 0.0),
        );
        platform.velocity = v(1.0, 0.0, 0.0);
        w.add(3, &platform).unwrap();
        w.add_character(HERO, &CharacterSpec::default(), v(0.0, 2.0, 0.0))
            .unwrap();
        w.add_character(6, &CharacterSpec::default(), v(30.0, 4.2, 0.0))
            .unwrap();
        for id in [HERO, 6] {
            w.walk(id, v(0.0, 0.0, 2.0)).unwrap();
        }
        let mut path = Vec::new();
        for step in 0..300 {
            if echo && step > 0 {
                for id in [HERO, 6] {
                    let own = w.velocity(id).unwrap();
                    w.set_velocity(id, own).unwrap();
                }
            }
            w.step(DT).unwrap();
            path.push((at(&w, HERO), at(&w, 6)));
        }
        path
    };
    for (step, (plain, echoed)) in scene(false).into_iter().zip(scene(true)).enumerate() {
        for (a, b) in [(plain.0, echoed.0), (plain.1, echoed.1)] {
            let apart = ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt();
            assert!(apart < 2e-3, "step {step}: {a:?} and {b:?}");
        }
    }
}

/// A given mass frame is what moves: the centre of mass drifts straight while
/// the rest turns about it.
#[test]
fn a_body_with_a_mass_frame_turns_about_its_given_centre() {
    let mut w = World::new(Config {
        gravity: v(0.0, 0.0, 0.0),
        ..Config::default()
    })
    .unwrap();
    let mut spec = dynamic(cube(v(1.0, 1.0, 1.0)), 2.0, v(0.0, 0.0, 0.0));
    spec.mass_frame = Some(MassFrame {
        centre: v(1.0, 0.0, 0.0),
        moments: v(1.0, 1.0, 1.0),
        axes: Quat::IDENTITY,
    });
    spec.velocity = v(0.0, 0.0, 3.0);
    spec.angular_velocity = v(0.0, 2.0, 0.0);
    spec.can_sleep = false;
    w.add(1, &spec).unwrap();
    for _ in 0..60 {
        w.step(DT).unwrap();
    }
    let t = w.body(1).unwrap().transform;
    let centre = t.rotation.rotate_vec(v(1.0, 0.0, 0.0));
    close(t.translation.x + centre.x, 1.0, 1e-4);
    close(t.translation.z + centre.z, 3.0, 1e-4);
    close(w.velocity(1).unwrap().z, 3.0, 1e-5);
    // The origin went round the centre: two radians in a second.
    close(centre.x, 2.0_f32.cos(), 2e-2);
}

#[test]
fn points_in_a_line_are_not_a_usable_shape() {
    let line: Vec<Vec3> = (0..4).map(|i| v(i as f32, 0.0, 0.0)).collect();
    assert!(!Shape::ConvexHull(line.clone()).is_usable());
    let mut pyramid = line;
    pyramid.extend([v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0)]);
    assert!(Shape::ConvexHull(pyramid).is_usable());
}
