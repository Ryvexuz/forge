//! What somebody who looks on would notice: heights, speeds, slopes, stacks.

mod same;
mod toy;

use crate::body::flag;
use crate::math::{Quat, Vec3};
use toy::{
    Form::{Ball, Block},
    Toy,
};

const G: f32 = 10.0;

#[test]
fn a_thing_falls_as_physics_says() {
    let mut toy = Toy::new(60.0);
    let ball = toy.add(Ball(0.5), Vec3::new(0.0, 100.0, 0.0), 2.0);
    toy.bodies[ball].velocity = Vec3::new(3.0, 0.0, 0.0);
    toy.run(1.0);
    let body = &toy.bodies[ball];
    assert!((body.centre.y - 95.0).abs() < 0.03, "{:?}", body.centre);
    assert!((body.centre.x - 3.0).abs() < 1e-3);
    assert!((body.velocity.y + G).abs() < 1e-3);
    // A second later it has been where it says it was.
    assert!((body.last_centre.y - body.centre.y - G / 60.0).abs() < 0.01);
}

#[test]
fn damping_slows_and_locks_hold() {
    let mut toy = Toy::new(60.0);
    toy.gravity = Vec3::ZERO;
    let slow = toy.add(Ball(0.5), Vec3::new(0.0, 5.0, 0.0), 1.0);
    toy.bodies[slow].velocity = Vec3::X;
    toy.bodies[slow].spin = Vec3::Y;
    toy.bodies[slow].linear_damping = 1.0;
    toy.bodies[slow].angular_damping = 2.0;
    let locked = toy.add(Ball(0.5), Vec3::new(9.0, 5.0, 0.0), 1.0);
    toy.bodies[locked].velocity = Vec3::new(1.0, 2.0, 3.0);
    toy.bodies[locked].spin = Vec3::new(1.0, 2.0, 3.0);
    toy.bodies[locked].flags |= 0b010_001;
    toy.run(1.0);
    let e = std::f32::consts::E;
    assert!((toy.bodies[slow].velocity.x - 1.0 / e).abs() < 0.01);
    assert!((toy.bodies[slow].spin.y - 1.0 / (e * e)).abs() < 0.01);
    assert_eq!(toy.bodies[locked].velocity, Vec3::new(0.0, 2.0, 3.0));
    assert_eq!(toy.bodies[locked].spin, Vec3::new(1.0, 0.0, 3.0));
    assert_eq!(toy.bodies[locked].centre.x, 9.0);
}

#[test]
fn force_and_torque_work_for_one_step() {
    let mut toy = Toy::new(60.0);
    toy.gravity = Vec3::ZERO;
    let ball = toy.add(Ball(1.0), Vec3::new(0.0, 5.0, 0.0), 2.0);
    toy.bodies[ball].force = Vec3::new(120.0, 0.0, 0.0);
    toy.bodies[ball].torque = Vec3::new(0.0, 48.0, 0.0);
    toy.run(0.5);
    // 120 N for 1/60 s on 2 kg, and 48 Nm on 0.8 kg m².
    assert!((toy.bodies[ball].velocity.x - 1.0).abs() < 1e-5);
    assert!((toy.bodies[ball].spin.y - 1.0).abs() < 1e-5);
}

#[test]
fn a_block_lies_still_for_a_minute() {
    let mut toy = Toy::new(60.0);
    toy.floor(0.5, 0.0);
    let block = toy.add(Block(Vec3::splat(0.5)), Vec3::new(0.0, 0.5, 0.0), 1.0);
    toy.run(1.0);
    let before = toy.bodies[block].pose;
    toy.run(60.0);
    let after = toy.bodies[block].pose;
    assert!(after.at.distance(before.at) < 1e-4, "{before:?} {after:?}");
    assert!((after.at.y - 0.5).abs() < 0.006);
    // It carries its own weight: mass times gravity times the length of the step.
    let load: f32 = toy.contacts[0]
        .manifold
        .points()
        .iter()
        .map(|p| p.total)
        .sum();
    let load = load / 4.0; // The sum over the four substeps, each a quarter of a step.
    assert!((load - G / 60.0 / 4.0).abs() < 1e-3, "{load}");
}

#[test]
fn friction_gives_way_at_its_angle() {
    for (friction, slides) in [(0.52, false), (0.48, true)] {
        let mut toy = Toy::new(60.0);
        toy.floor(friction, 0.0);
        // Instead of tilting the floor, gravity pulls to the side: tan = 0.5.
        toy.gravity = Vec3::new(G * 0.5, -G, 0.0);
        let block = toy.add(
            Block(Vec3::new(0.5, 0.1, 0.5)),
            Vec3::new(0.0, 0.1, 0.0),
            3.0,
        );
        toy.run(4.0);
        let x = toy.bodies[block].centre.x;
        if slides {
            // Half of a t², a being what friction leaves of the pull.
            let far = 0.5 * G * (0.5 - friction) * 16.0;
            assert!((x - far).abs() < 0.1 * far, "slid {x}, not {far}");
        } else {
            assert!(x.abs() < 2e-3, "crept {x}");
        }
    }
}

#[test]
fn a_ball_bounces_as_high_as_it_should() {
    for (bounce, height) in [(0.0, 0.0), (0.5, 0.25), (0.8, 0.64), (1.0, 1.0)] {
        let mut toy = Toy::new(60.0);
        toy.floor(0.0, bounce);
        let ball = toy.add(Ball(0.25), Vec3::new(0.0, 4.25, 0.0), 1.0);
        // Down in 0.89 s, up in at most as long.
        let mut top = 0f32;
        for step in 0..120 {
            toy.step();
            if step > 56 && toy.bodies[ball].velocity.y >= 0.0 {
                top = top.max(toy.bodies[ball].centre.y - 0.25);
            }
        }
        let far = top - 4.0 * height;
        assert!((-0.5..0.1).contains(&far), "bounce {bounce}: {top} m high");
    }
}

#[test]
fn balls_that_meet_keep_their_momentum() {
    let mut toy = Toy::new(60.0);
    toy.gravity = Vec3::ZERO;
    toy.friction = 0.7;
    toy.bounce = 0.6;
    toy.add(Ball(0.5), Vec3::new(-2.0, 0.3, 0.0), 1.0);
    toy.add(Ball(0.5), Vec3::new(2.0, -0.2, 0.1), 3.0);
    toy.add(Ball(0.5), Vec3::new(0.1, 0.1, 0.4), 0.5);
    toy.bodies[0].velocity = Vec3::new(6.0, 0.0, 0.0);
    toy.bodies[1].velocity = Vec3::new(-4.0, 0.5, 0.0);
    toy.bodies[0].spin = Vec3::new(0.0, 0.0, 5.0);
    let (push, turn, energy) = toy.motion();
    toy.run(2.0);
    let (push_after, turn_after, energy_after) = toy.motion();
    assert!(push.approx_eq(push_after, 1e-3), "{push:?} {push_after:?}");
    assert!(turn.approx_eq(turn_after, 0.12), "{turn:?} {turn_after:?}");
    assert!(energy_after < 0.9 * energy);
    assert!(toy.hits > 1);
}

#[test]
fn what_moves_by_itself_carries_and_is_never_pushed() {
    let mut toy = Toy::new(60.0);
    toy.friction = 0.8;
    let lift = toy.add(
        Block(Vec3::new(3.0, 0.5, 3.0)),
        Vec3::new(0.0, -0.5, 0.0),
        0.0,
    );
    toy.bodies[lift].kind = crate::body::Kind::Kinematic;
    toy.bodies[lift].velocity = Vec3::new(0.0, 1.0, 0.0);
    let crate_ = toy.add(Block(Vec3::splat(0.5)), Vec3::new(1.0, 0.5, 0.0), 50.0);
    toy.run(1.0);
    assert!((toy.bodies[lift].centre.y - 0.5).abs() < 1e-4);
    assert_eq!(toy.bodies[lift].velocity, Vec3::new(0.0, 1.0, 0.0));
    assert!((toy.bodies[crate_].centre.y - 1.5).abs() < 0.01);
    // Then it drives sideways, and what lies on it comes along.
    toy.bodies[lift].velocity = Vec3::new(2.0, 0.0, 0.0);
    toy.run(2.0);
    assert!((toy.bodies[crate_].velocity.x - 2.0).abs() < 0.01);
}

#[test]
fn a_belt_takes_things_along() {
    let mut toy = Toy::new(60.0);
    let floor = toy.floor(0.5, 0.0);
    toy.belts[floor] = Vec3::new(0.0, 0.0, 1.5);
    let block = toy.add(Block(Vec3::splat(0.5)), Vec3::new(0.0, 0.5, 0.0), 1.0);
    toy.run(2.0);
    let v = toy.bodies[block].velocity;
    assert!(v.approx_eq(Vec3::new(0.0, 0.0, 1.5), 0.01), "{v:?}");
}

#[test]
fn a_rolling_ball_comes_to_rest_only_with_resistance() {
    for rolling in [0.0, 0.05] {
        let mut toy = Toy::new(60.0);
        toy.floor(0.6, 0.0);
        toy.rolling = rolling;
        let ball = toy.add(Ball(0.5), Vec3::new(0.0, 0.5, 0.0), 1.0);
        toy.bodies[ball].velocity = Vec3::new(2.0, 0.0, 0.0);
        toy.bodies[ball].spin = Vec3::new(0.0, 0.0, -4.0);
        toy.run(4.0);
        let speed = toy.bodies[ball].velocity.length();
        if rolling == 0.0 {
            assert!((speed - 2.0).abs() < 0.02, "{speed}");
        } else {
            assert!(speed < 1e-3, "{speed}");
        }
    }
}

/// A flat thing spun about its middle axis turns over again and again, and one spun about another
/// does not. Its turning stays the same through all of it.
#[test]
fn a_spinning_block_turns_over() {
    let half = Vec3::new(0.1, 0.4, 1.0);
    for (axis, tumbles) in [(Vec3::Y, true), (Vec3::X, false), (Vec3::Z, false)] {
        let mut toy = Toy::new(60.0);
        toy.gravity = Vec3::ZERO;
        let block = toy.add(Block(half), Vec3::new(0.0, 5.0, 0.0), 2.0);
        toy.bodies[block].flags |= flag::GYROSCOPIC;
        toy.bodies[block].spin = axis * 6.0 + Vec3::new(0.02, 0.02, 0.02);
        let before = toy.motion();
        let mut least = 1f32;
        for _ in 0..600 {
            toy.step();
            least = least.min(toy.bodies[block].pose.way(axis).dot(axis));
        }
        let after = toy.motion();
        assert_eq!(least < -0.8, tumbles, "about {axis:?}: {least}");
        assert!(
            (after.1.length() / before.1.length() - 1.0).abs() < 0.05,
            "{before:?} {after:?}"
        );
        assert!(after.2 <= 1.001 * before.2);
    }
}

#[test]
fn nothing_overlaps_for_long() {
    let mut toy = Toy::new(60.0);
    toy.floor(0.5, 0.0);
    let block = toy.add(Block(Vec3::splat(0.5)), Vec3::new(0.0, 0.2, 0.0), 1.0);
    let mut fastest = 0f32;
    for _ in 0..60 {
        toy.step();
        fastest = fastest.max(toy.bodies[block].velocity.y);
    }
    let y = toy.bodies[block].centre.y;
    assert!((y - 0.5).abs() < 0.01, "{y}");
    // It was put in its place, not thrown.
    assert!(fastest < 0.5, "{fastest}");
}

#[test]
fn a_body_off_its_middle_stays_where_its_shape_is() {
    let mut toy = Toy::new(60.0);
    toy.gravity = Vec3::ZERO;
    let ball = toy.add(Ball(0.5), Vec3::new(0.0, 5.0, 0.0), 1.0);
    let body = &mut toy.bodies[ball];
    body.local_centre = Vec3::new(1.0, 0.0, 0.0);
    body.centre = body.pose.point(body.local_centre);
    body.spin = Vec3::new(0.0, 0.0, 3.0);
    let centre = body.centre;
    toy.run(1.0);
    let body = &toy.bodies[ball];
    assert!(body.centre.distance(centre) < 1e-5);
    assert!(body.pose.point(body.local_centre).distance(centre) < 1e-5);
    let turned = Quat::from_axis_angle(Vec3::Z, 3.0);
    assert!(body.pose.turn.dot(turned).abs() > 0.9999);
}

#[test]
fn a_stack_of_twenty_stands() {
    let mut toy = Toy::new(60.0);
    toy.floor(0.5, 0.0);
    let blocks: Vec<_> = (0..20)
        .map(|i| {
            toy.add(
                Block(Vec3::splat(0.5)),
                Vec3::new(0.0, 0.5 + i as f32, 0.0),
                1.0,
            )
        })
        .collect();
    toy.run(20.0);
    // The same as in Box3D: the load presses the lowest two blocks 10.5 mm into each other (for a
    // gravity of 9.81), the uppermost not at all, and that one sways by a centimetre.
    let mut below = -0.5;
    for (i, &b) in blocks.iter().enumerate() {
        let at = toy.bodies[b].centre;
        let sunk = below + 1.0 - at.y;
        assert!((-0.001..0.011).contains(&sunk), "block {i} sank {sunk}");
        assert!(
            at.x.abs() < 0.02 && at.z.abs() < 0.02,
            "block {i} at {at:?}"
        );
        assert!(toy.bodies[b].velocity.length() < 0.01);
        below = at.y;
    }
}
