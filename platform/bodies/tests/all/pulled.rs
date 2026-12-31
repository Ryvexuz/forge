//! Two that spin and fly, held together by a rope, a rod, a pulley, gears or a rack. Nothing drives them and there
//! is no weight, so they can only lose energy.

use crate::common::*;
use bodies::joint::{Distance, Gear, JointKind, Pulley, RackAndPinion};
use bodies::math::{Pose, Vec3};
use bodies::world::{NewBody, NewJoint};

/// The most energy they ever have in three seconds, for each joule at first.
fn most_energy(seed: u64, kind: &str) -> f32 {
    let dice = &mut Dice(seed * 7919 + 1);
    let mut world = world();
    world.set_gravity(Vec3::ZERO).unwrap();
    let within =
        |dice: &mut Dice, low: f32, high: f32| low + (high - low) * (0.5 + 0.5 * dice.side());
    let ids = [-1.0, 1.0].map(|x| {
        let body = NewBody {
            velocity: dice.way() * 2.0,
            spin: dice.way() * within(dice, 0.0, 20.0),
            linear_damping: 0.0,
            angular_damping: 0.0,
            ..dynamic(Pose::new(v(x, 0.0, 0.0), dice.turn()))
        };
        let half = [0; 3].map(|_| within(dice, 0.1, 0.4));
        add(&mut world, &body, cube(Vec3::from_array(half))).0
    });
    let frames = [0; 2].map(|_| Pose::new(dice.way() * 0.5, dice.turn()));
    let ends = [0, 1].map(|i| world.body(ids[i]).unwrap().pose.point(frames[i].at));
    let apart = ends[0].distance(ends[1]);
    let ratio = within(dice, 0.3, 3.0);
    let kind = match kind {
        "rod" => JointKind::Distance(Distance::rod(apart)),
        "rope" => JointKind::Distance(Distance::rope(apart)),
        "pulley" => {
            let up = ends.map(|end| end + Vec3::Y * 2.0);
            let whole = 2.0 + ratio * 2.0;
            JointKind::Pulley(Pulley::new(up[0], up[1], ratio, 0.0, whole))
        }
        "gears" => JointKind::Gear(Gear::new(ratio)),
        _ => JointKind::RackAndPinion(RackAndPinion::new(ratio)),
    };
    let mut joint = NewJoint::new(Some(ids[0]), ids[1], frames, kind);
    joint.collide = false;
    world.add_joint(&joint).unwrap();
    let energy = |world: &bodies::world::World| -> f32 {
        let of = |id| {
            let body = world.body(id).unwrap();
            let spin = body.pose.way_in(body.spin);
            let turns = 0.5 * spin.dot(body.local_inertia * spin);
            0.5 * body.velocity.length_sq() / body.inverse_mass + turns
        };
        of(ids[0]) + of(ids[1])
    };
    let first = energy(&world);
    let mut most = first;
    for _ in 0..180 {
        steps(&mut world, 1);
        most = most.max(energy(&world));
    }
    most / first
}

#[test]
fn whoever_is_pulled_gains_no_energy() {
    for kind in ["rod", "rope", "pulley", "gears", "rack"] {
        for seed in 0..60 {
            let most = most_energy(seed, kind);
            assert!(most < 1.02, "{kind} {seed}: {most} times as much energy");
        }
    }
}
