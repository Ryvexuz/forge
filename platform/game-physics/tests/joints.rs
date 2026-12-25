//! What joints do by themselves, what they hold, and when they give way.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::*;

const UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);

/// A door of 20 kg, a metre wide, that hangs on the world at its left edge.
fn door(settings: JointSettings, limits: Option<[f32; 2]>) -> (World, JointId) {
    let mut w = world();
    let panel = dynamic(cube(v(1.0, 2.0, 0.1)), 20.0, v(0.5, 1.0, 0.0));
    w.add(1, &panel).unwrap();
    let joint = w.join(&to_world(hinge(limits), settings)).unwrap();
    (w, joint)
}

fn hinge(limits: Option<[f32; 2]>) -> JointSpec {
    JointSpec::Hinge {
        anchor: Vec3::ZERO,
        axis: UP,
        limits,
    }
}

fn to_world(spec: JointSpec, settings: JointSettings) -> Joining {
    Joining {
        a: None,
        b: 1,
        spec,
        settings,
        rest: None,
    }
}

fn driven(drive: JointDrive) -> JointSettings {
    JointSettings {
        drive: Some(drive),
        ..JointSettings::default()
    }
}

fn position(w: &World, joint: JointId) -> f32 {
    w.joint(joint).unwrap().position
}

fn yaw(w: &World) -> f32 {
    let [_, y, _, qw] = w.body(1).unwrap().transform.rotation.to_xyzw();
    2.0 * (y * qw.signum()).atan2(qw.abs())
}

#[test]
fn a_motor_turns_a_door_at_its_speed_and_the_angle_is_that_of_the_door() {
    let motor = JointDrive::Motor {
        speed: 0.5,
        force: 1.0e4,
    };
    let (mut w, joint) = door(driven(motor), None);
    run(&mut w, 2.0);
    close(position(&w, joint), 1.0, 0.03);
    close(yaw(&w), 1.0, 0.03);
    close(w.body(1).unwrap().angular_velocity.y, 0.5, 0.01);
    w.set_joint_drive(joint, None).unwrap();
    let back = JointDrive::Motor {
        speed: -0.5,
        force: 1.0e4,
    };
    w.set_joint_drive(joint, Some(&back)).unwrap();
    run(&mut w, 4.0);
    close(position(&w, joint), -1.0, 0.05);
}

#[test]
fn a_motor_is_as_strong_as_it_says() {
    // About its edge the door has m (4 a² + b²) / 12 kg m².
    let (torque, inertia) = (3.0, 20.0 * (4.0 + 0.01) / 12.0);
    let motor = JointDrive::Motor {
        speed: 100.0,
        force: torque,
    };
    let (mut w, joint) = door(driven(motor), None);
    run(&mut w, 1.0);
    let angle = 0.5 * torque / inertia;
    close(position(&w, joint), angle, angle * 0.03);
    // A lift that is too weak for its load does not hold it.
    let lift = |force| {
        let mut w = world();
        let load = dynamic(cube(v(1.0, 1.0, 1.0)), 10.0, v(0.0, 5.0, 0.0));
        w.add(1, &load).unwrap();
        let spec = JointSpec::Slider {
            anchor: v(0.0, 5.0, 0.0),
            axis: UP,
            limits: Some([-1.0, 2.0]),
        };
        let motor = JointDrive::Motor { speed: 1.0, force };
        let joint = w.join(&to_world(spec, driven(motor))).unwrap();
        run(&mut w, 1.0);
        let after = position(&w, joint);
        run(&mut w, 4.0);
        (after, position(&w, joint))
    };
    let (after, at_last) = lift(10.0 * G * 1.5);
    close(after, 1.0, 0.1);
    close(at_last, 2.0, 0.02);
    let (after, at_last) = lift(10.0 * G * 0.5);
    assert!(after < -0.9);
    close(at_last, -1.0, 0.02);
}

#[test]
fn a_spring_brings_a_door_to_an_angle() {
    let spring = |damping| JointDrive::Spring {
        target: 0.8,
        hertz: 1.0,
        damping,
        force: None,
    };
    let (mut w, joint) = door(driven(spring(1.0)), None);
    let mut most = 0.0_f32;
    for _ in 0..180 {
        run(&mut w, DT);
        most = most.max(position(&w, joint));
    }
    close(position(&w, joint), 0.8, 0.01);
    assert!(most < 0.82, "{most}");
    // With less damping it swings past it.
    let (mut w, joint) = door(driven(spring(0.1)), None);
    run(&mut w, 0.5);
    assert!(position(&w, joint) > 1.1);
}

#[test]
fn a_body_on_a_spring_swings_as_often_as_it_says() {
    for mass in [1.0, 200.0] {
        let mut w = world();
        let mut load = dynamic(ball(0.2), mass, v(0.0, 3.0, 0.0));
        load.can_sleep = false;
        w.add(1, &load).unwrap();
        let spec = JointSpec::Spring {
            anchor_a: v(0.0, 5.0, 0.0),
            anchor_b: v(0.0, 3.0, 0.0),
            length: 2.0,
            hertz: 1.0,
            damping: 0.0,
        };
        let joint = w.join(&to_world(spec, JointSettings::default())).unwrap();
        // It sinks by g / (2 pi f)² and goes twice as far at most.
        let sag = G / std::f32::consts::TAU.powi(2);
        run(&mut w, 0.5);
        close(position(&w, joint), 2.0 + 2.0 * sag, 0.05);
        run(&mut w, 0.5);
        close(position(&w, joint), 2.0, 0.08);
    }
}

#[test]
fn a_joint_knows_what_it_holds_and_gives_way_above_that() {
    let hang = |break_force| {
        let mut w = world();
        let load = dynamic(ball(0.2), 10.0, v(0.0, 3.0, 0.0));
        w.add(1, &load).unwrap();
        let spec = JointSpec::Ball {
            anchor: v(0.0, 3.2, 0.0),
        };
        let settings = JointSettings {
            break_force,
            ..JointSettings::default()
        };
        let joint = w.join(&to_world(spec, settings)).unwrap();
        let mut broken = Vec::new();
        for _ in 0..60 {
            run(&mut w, DT);
            broken.extend_from_slice(w.broken_joints());
        }
        (w, joint, broken)
    };
    let (w, joint, broken) = hang(Some(120.0));
    assert!(broken.is_empty());
    let state = w.joint(joint).unwrap();
    close(state.force, 10.0 * G, 1.0);
    close(state.torque, 0.0, 0.01);
    let (w, joint, broken) = hang(Some(80.0));
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].joint, joint);
    assert!(broken[0].force > 80.0);
    assert!(w.joint(joint).is_none());
    assert!(w.body(1).unwrap().transform.translation.y < 0.0);

    // A shelf of 1 m that is held at its edge.
    let mut w = world();
    w.add(1, &dynamic(cube(v(1.0, 0.1, 1.0)), 10.0, v(0.5, 3.0, 0.0)))
        .unwrap();
    let spec = JointSpec::Fixed {
        anchor: v(0.0, 3.0, 0.0),
    };
    let joint = w.join(&to_world(spec, JointSettings::default())).unwrap();
    run(&mut w, 1.0);
    let state = w.joint(joint).unwrap();
    close(state.force, 10.0 * G, 1.0);
    close(state.torque, 5.0 * G, 0.5);
}

#[test]
fn joints_know_the_place_they_were_made_for() {
    // The door is open by 0.5 already, but it was hung closed.
    let mut w = world();
    let turn = Quat::from_axis_angle(UP, 0.5);
    let middle = turn.rotate_vec(v(0.5, 0.0, 0.0));
    let mut panel = dynamic(cube(v(1.0, 2.0, 0.1)), 20.0, v(middle.x, 1.0, middle.z));
    panel.transform.rotation = turn;
    w.add(1, &panel).unwrap();
    let closed = Transform::new(v(0.5, 1.0, 0.0), Quat::IDENTITY, v(1.0, 1.0, 1.0));
    let joint = w
        .join(&Joining {
            rest: Some([Transform::IDENTITY, closed]),
            ..to_world(hinge(Some([0.0, 1.0])), JointSettings::default())
        })
        .unwrap();
    close(position(&w, joint), 0.5, 1.0e-3);
    w.set_angular_velocity(1, v(0.0, 3.0, 0.0)).unwrap();
    run(&mut w, 1.0);
    let open = position(&w, joint);
    assert!((0.5..1.05).contains(&open), "{open}");
}

#[test]
fn a_joint_goes_with_its_bodies_and_wakes_what_hung_on_it() {
    let mut w = world();
    w.add(1, &dynamic(ball(0.2), 1.0, v(0.0, 3.0, 0.0)))
        .unwrap();
    w.add(2, &fixed(ball(0.1), v(0.0, 4.0, 0.0))).unwrap();
    let spec = JointSpec::Fixed {
        anchor: v(0.0, 4.0, 0.0),
    };
    let joint = w.add_joint(2, 1, &spec).unwrap();
    run(&mut w, 5.0);
    assert!(w.body(1).unwrap().sleeping);
    w.remove(2).unwrap();
    assert!(w.joint(joint).is_none());
    run(&mut w, 1.0);
    assert!(w.body(1).unwrap().transform.translation.y < 0.0);
    // The same with a joint to the world, which is taken away itself.
    w.teleport(1, v(0.0, 3.0, 0.0), Quat::IDENTITY).unwrap();
    w.set_velocity(1, Vec3::ZERO).unwrap();
    let joint = w.join(&to_world(spec, JointSettings::default())).unwrap();
    run(&mut w, 5.0);
    assert!(w.body(1).unwrap().sleeping);
    w.remove_joint(joint).unwrap();
    assert_eq!(w.remove_joint(joint), Err(Error::UnknownJoint));
    run(&mut w, 1.0);
    assert!(w.body(1).unwrap().transform.translation.y < 0.0);
}

#[test]
fn a_sleeping_body_follows_what_it_hangs_on() {
    let mut w = world();
    let hook = BodySpec::new(ball(0.1), BodyType::Kinematic, v(0.0, 5.0, 0.0));
    w.add(2, &hook).unwrap();
    w.add(1, &dynamic(ball(0.2), 1.0, v(0.0, 4.0, 0.0)))
        .unwrap();
    let anchor = v(0.0, 5.0, 0.0);
    w.add_joint(2, 1, &JointSpec::Ball { anchor }).unwrap();
    run(&mut w, 5.0);
    assert!(w.body(1).unwrap().sleeping);
    w.set_velocity(2, v(0.0, 1.0, 0.0)).unwrap();
    run(&mut w, 2.0);
    close(w.body(1).unwrap().transform.translation.y, 6.0, 0.1);
}

#[test]
fn joined_bodies_touch_each_other_only_if_asked_to() {
    for collide in [false, true] {
        let mut w = world();
        floor(&mut w, 2);
        w.add(1, &dynamic(ball(0.5), 1.0, v(0.0, 1.0, 0.0)))
            .unwrap();
        let rope = JointSpec::Rope {
            anchor_a: Vec3::ZERO,
            anchor_b: v(0.0, 1.0, 0.0),
            length: 3.0,
        };
        let joining = Joining {
            a: Some(2),
            settings: JointSettings {
                collide,
                ..JointSettings::default()
            },
            ..to_world(rope, JointSettings::default())
        };
        w.join(&joining).unwrap();
        run(&mut w, 3.0);
        let y = w.body(1).unwrap().transform.translation.y;
        close(y, if collide { 0.5 } else { -3.0 }, 0.05);
    }
}

#[test]
fn joints_that_make_no_sense_are_refused() {
    let mut w = world();
    w.add(1, &dynamic(ball(0.5), 1.0, Vec3::ZERO)).unwrap();
    let motor = JointDrive::Motor {
        speed: 1.0,
        force: 1.0,
    };
    let ball = JointSpec::Ball { anchor: Vec3::ZERO };
    assert!(w.join(&to_world(ball, driven(motor))).is_err());
    let weak = JointSettings {
        break_force: Some(0.0),
        ..JointSettings::default()
    };
    assert!(w.join(&to_world(ball, weak)).is_err());
    let joint = w.join(&to_world(ball, JointSettings::default())).unwrap();
    assert!(w.set_joint_drive(joint, Some(&motor)).is_err());
    let none = Joining {
        b: 7,
        ..to_world(ball, JointSettings::default())
    };
    assert_eq!(w.join(&none), Err(Error::Unknown(7)));
}
