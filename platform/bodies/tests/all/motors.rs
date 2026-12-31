//! Motors against the limits of their joints: the limits always win.

use crate::common::*;
use bodies::body::BodyId;
use bodies::joint::{AxisMotion, Distance, Drive, Free, Hinge, JointKind, Slider, SwingTwist};
use bodies::math::{Pose, Vec3, atan2};
use bodies::world::{NewJoint, World};

const SPEED: f32 = 6.0;
/// How far every joint here may go, from where it is made at zero; metres or radians.
const LIMITS: [f32; 2] = [-0.4, 0.7];

/// What is measured of the two frames, and turns or slides by the motor.
type Way = fn(&Pose) -> f32;

fn along_x(between: &Pose) -> f32 {
    between.at.x
}

fn about_x(between: &Pose) -> f32 {
    let turn = between.turn;
    let sign = if turn.w < 0.0 { -1.0 } else { 1.0 };
    2.0 * atan2(turn.x * sign, turn.w * sign)
}

fn about_y(between: &Pose) -> f32 {
    let turn = between.turn;
    let sign = if turn.w < 0.0 { -1.0 } else { 1.0 };
    2.0 * atan2(turn.y * sign, turn.w * sign)
}

/// How long a rod of one metre is more than that.
fn longer(between: &Pose) -> f32 {
    between.at.length() - 1.0
}

/// Every kind of joint that has a motor and limits, with a motor of this speed and force.
fn all(speed: f32, max_force: f32) -> Vec<(&'static str, JointKind, Way)> {
    let motor = Some(Drive::Motor { speed, max_force });
    let [lower, upper] = LIMITS;
    let mut slider = Slider::new();
    (slider.limits, slider.drive) = (Some(LIMITS), motor);
    let mut hinge = Hinge::new();
    (hinge.limits, hinge.drive) = (Some(LIMITS), motor);
    let mut rod = Distance::rod(1.0);
    rod.limits = Some([1.0 + lower, 1.0 + upper]);
    rod.motor = Some((speed, max_force));
    let limited = AxisMotion::Limited { lower, upper };
    let mut slides = Free::new();
    slides.linear = [limited, AxisMotion::Locked, AxisMotion::Locked];
    slides.angular = [AxisMotion::Locked; 3];
    slides.linear_drive[0] = motor;
    let mut turns = Free::new();
    turns.linear = [AxisMotion::Locked; 3];
    turns.angular = [AxisMotion::Locked, limited, AxisMotion::Locked];
    turns.angular_drive[1] = motor;
    let mut twists = SwingTwist::elliptical(0.5, 0.5, LIMITS);
    (twists.motor_velocity, twists.max_motor_torque) = (Vec3::X * speed, max_force);
    let half = 0.5 * (upper - lower);
    let mut swings = SwingTwist::elliptical(half, 0.0, [0.0, 0.0]);
    (swings.motor_velocity, swings.max_motor_torque) = (Vec3::Y * speed, max_force);
    vec![
        ("slider", JointKind::Slider(slider), along_x),
        ("hinge", JointKind::Hinge(hinge), about_x),
        ("rod", JointKind::Distance(rod), longer),
        (
            "free that slides",
            JointKind::Free(Box::new(slides)),
            along_x,
        ),
        ("free that turns", JointKind::Free(Box::new(turns)), about_y),
        ("twisting", JointKind::SwingTwist(twists), about_x),
        ("swinging", JointKind::SwingTwist(swings), about_y),
    ]
}

struct Driven {
    world: World,
    ends: [BodyId; 2],
}

impl Driven {
    /// One body beside another that stands or, half of the times, is loose.
    fn new(start: u64, kind: &JointKind) -> Self {
        let mut dice = Dice(start + 1);
        let mut world = world();
        let turn = dice.turn();
        let mut base = dynamic(Pose::new(v(0.0, 5.0, 0.0), turn));
        if start.is_multiple_of(2) {
            base.kind = bodies::body::Kind::Static;
        }
        let half = v(0.2, 0.1 + 0.05 * dice.side(), 0.15);
        let (a, _) = add(&mut world, &base, cube(half));
        let place = Pose::new(base.pose.point(v(1.0, 0.0, 0.0)), turn);
        let (b, _) = add(
            &mut world,
            &dynamic(place),
            cube(half * (1.0 + 0.5 * dice.side())),
        );
        // A rod begins one metre long, the others where they are at zero.
        let ends = match kind {
            JointKind::Distance(_) => [Pose::IDENTITY; 2],
            _ => [at(1.0, 0.0, 0.0), at(0.0, 0.0, 0.0)],
        };
        let joint = NewJoint::new(Some(a), b, ends, kind.clone());
        world.add_joint(&joint).expect("a joint");
        Self {
            world,
            ends: [a, b],
        }
    }

    fn between(&self, kind: &JointKind) -> Pose {
        let [a, b] = self
            .ends
            .map(|id| self.world.body(id).expect("a body").pose);
        let first = match kind {
            JointKind::Distance(_) => a,
            _ => Pose::new(a.point(v(1.0, 0.0, 0.0)), a.turn),
        };
        first.seen(&b)
    }
}

/// With any force, however absurd: games say "without a limit" with the largest number there is.
#[test]
fn no_motor_gets_through_its_limit() {
    for (speed, force) in [SPEED, -SPEED]
        .into_iter()
        .flat_map(|speed| [30.0, 1e5, f32::MAX].map(|force| (speed, force)))
    {
        for (name, kind, way) in all(speed, force) {
            for start in 0..6 {
                let mut driven = Driven::new(start, &kind);
                let [mut least, mut most] = [0.0f32; 2];
                for _ in 0..240 {
                    steps(&mut driven.world, 1);
                    let at = way(&driven.between(&kind));
                    assert!(at.is_finite(), "{name} {speed} {force} {start}");
                    (least, most) = (least.min(at), most.max(at));
                }
                let mut limits = LIMITS;
                if name == "swinging" {
                    limits = [-0.55, 0.55];
                }
                let what = format!("{name} {speed} {force} {start}: {least} to {most}");
                assert!(
                    least > limits[0] - 0.02 && most < limits[1] + 0.02,
                    "{what}"
                );
            }
        }
    }
}
