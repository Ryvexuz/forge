//! A few bodies that joints hold together, hung on the world, at rest, in any place and turned in any way.
//! Nothing drives them, so none may ever have more energy than it started with.

use crate::common::*;
use bodies::body::BodyId;
use bodies::joint::{AxisMotion, Ball, Fixed, Free, Hinge, Joint, JointKind, Slider, SwingTwist};
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
use bodies::world::{NewBody, NewCollider, NewJoint, Weight, World};

type Kind = fn(&mut Dice) -> JointKind;

/// What is made at random.
#[derive(Clone, Copy)]
struct Made {
    bodies: usize,
    /// Masses go from one over this up to this.
    uneven: f32,
    /// Which axes nobody may move along or turn about; any at random if there is no such number.
    locked: Option<u32>,
    kind: Kind,
}

const LIGHT: Made = Made {
    bodies: 4,
    uneven: 1.0,
    locked: Some(0),
    kind: ball,
};

fn ball(_: &mut Dice) -> JointKind {
    JointKind::Ball(Ball::new())
}

fn fixed(_: &mut Dice) -> JointKind {
    JointKind::Fixed(Fixed::new())
}

fn hinge(dice: &mut Dice) -> JointKind {
    let mut hinge = Hinge::new();
    hinge.limits = (dice.below(2) == 0).then_some([-0.5, 0.5]);
    hinge.friction = within(dice, 0.0, 0.6);
    JointKind::Hinge(hinge)
}

fn slider(_: &mut Dice) -> JointKind {
    let mut slider = Slider::new();
    slider.limits = Some([-0.3, 0.3]);
    JointKind::Slider(slider)
}

fn swing_twist(dice: &mut Dice) -> JointKind {
    let twist = [-within(dice, 0.0, 1.0), within(dice, 0.0, 1.0)];
    let [y, z] = [0, 1].map(|_| within(dice, 0.1, 1.5));
    JointKind::SwingTwist(SwingTwist::elliptical(y, z, twist))
}

/// Its ends stay together, and it may turn about each axis freely, not at all or a little.
fn free(dice: &mut Dice) -> JointKind {
    let mut free = Free::new();
    free.linear = [AxisMotion::Locked; 3];
    free.angular = [0; 3].map(|_| match dice.below(3) {
        0 => AxisMotion::Free,
        1 => AxisMotion::Locked,
        _ => AxisMotion::Limited {
            lower: -within(dice, 0.0, 2.0),
            upper: within(dice, 0.0, 2.0),
        },
    });
    JointKind::Free(Box::new(free))
}

const KINDS: [(&str, Kind); 6] = [
    ("ball", ball),
    ("fixed", fixed),
    ("hinge", hinge),
    ("slider", slider),
    ("swing-twist", swing_twist),
    ("free", free),
];

/// Any number from `low` to `high`.
fn within(dice: &mut Dice, low: f32, high: f32) -> f32 {
    low + (high - low) * (0.5 + 0.5 * dice.side())
}

fn anyhow(dice: &mut Dice) -> Quat {
    let axis = v(dice.side(), dice.side(), dice.side()) + v(0.0, 1e-3, 0.0);
    quat_from_axis_angle(axis.normalize(), within(dice, -3.1, 3.1))
}

struct Structure {
    world: World,
    bodies: Vec<BodyId>,
    joints: Vec<Joint>,
}

impl Structure {
    fn new(seed: u64, made: Made) -> Self {
        let dice = &mut Dice(seed * 7919 + 1);
        let mut world = world();
        let (mut bodies, mut poses, mut joints) = (vec![], vec![], vec![]);
        for i in 0..made.bodies {
            let [y, z] = [0, 1].map(|_| within(dice, -0.3, 0.3));
            let pose = Pose::new(v(i as f32, y, z), anyhow(dice));
            let locked = made.locked.unwrap_or_else(|| match dice.below(2) {
                0 => dice.below(64) as u32,
                _ => 0,
            });
            let body = NewBody {
                locked,
                ..dynamic(pose)
            };
            let id = world.add_body(&body).expect("a body");
            let half = [0; 3].map(|_| within(dice, 0.1, 0.4));
            let much = made.uneven.ln();
            let mass = within(dice, -much, much).exp();
            let collider = NewCollider {
                weight: Weight::Mass(mass),
                ..NewCollider::new(cube(Vec3::from_array(half)))
            };
            world.add_collider(id, &collider).expect("a shape");
            let before = i.checked_sub(1);
            let at = before.map_or(pose.at + Vec3::Y * 0.5, |i: usize| {
                (poses[i] + pose.at) * 0.5
            });
            let joint = Pose::new(at, anyhow(dice));
            let inside = |id: BodyId, world: &World| {
                let seen = world.body(id).expect("a body").pose.seen(&joint);
                Pose::new(seen.at, seen.turn.normalize())
            };
            let first = before.map(|i| bodies[i]);
            let ends = [
                first.map_or(joint, |id| inside(id, &world)),
                inside(id, &world),
            ];
            let new = NewJoint::new(first, id, ends, (made.kind)(dice));
            joints.push(world.add_joint(&new).expect("a joint"));
            bodies.push(id);
            poses.push(pose.at);
        }
        let joints = joints
            .iter()
            .map(|&id| world.joint(id).expect("a joint").clone())
            .collect();
        Self {
            world,
            bodies,
            joints,
        }
    }

    /// For each unit of weight, so in metres that all of it would rise.
    fn energy(&self) -> f32 {
        let (mut energy, mut weight) = (0.0, 0.0);
        for &id in &self.bodies {
            let body = self.world.body(id).expect("a body");
            let mass = 1.0 / body.inverse_mass;
            let spin = body.pose.way_in(body.spin);
            energy += 0.5 * mass * body.velocity.length_sq();
            energy += 0.5 * spin.dot(body.local_inertia * spin);
            energy += mass * 9.81 * body.centre.y;
            weight += mass * 9.81;
        }
        energy / weight
    }

    /// How far the ends of the worst joint are apart, across the axis for one that slides.
    fn gap(&self) -> f32 {
        let mut widest = 0.0f32;
        for joint in &self.joints {
            let ends = [0, 1].map(|i| {
                let body = self
                    .bodies
                    .iter()
                    .find(|b| b.index() as u32 == joint.bodies[i]);
                let pose = body.map_or(Pose::IDENTITY, |&id| self.world.body(id).unwrap().pose);
                pose.then(&joint.frames[i])
            });
            let mut apart = ends[1].at - ends[0].at;
            if let JointKind::Slider(_) = joint.kind {
                let axis = ends[0].way(Vec3::X);
                apart -= axis * axis.dot(apart);
            }
            widest = widest.max(apart.length());
        }
        widest
    }

    /// The most energy that it ever had more than at first, and the widest gap that it ever had, in three
    /// seconds.
    fn hang(&mut self) -> [f32; 2] {
        let first = self.energy();
        let (mut more, mut widest) = (0.0f32, 0.0f32);
        for _ in 0..180 {
            self.world.step(DT).expect("a step");
            let (energy, gap) = (self.energy(), self.gap());
            assert!(energy.is_finite() && gap.is_finite(), "no numbers any more");
            more = more.max(energy - first);
            widest = widest.max(gap);
        }
        [more, widest]
    }
}

/// The worst that [`Structure::hang`] says of `count` structures.
fn worst(count: u64, made: Made) -> [f32; 2] {
    (0..count)
        .map(|seed| Structure::new(seed, made).hang())
        .fold([0.0; 2], |worst, now| [0, 1].map(|i| worst[i].max(now[i])))
}

/// Bodies that may not move along or turn about some axes, each others.
#[test]
fn what_is_locked_and_joined_gains_no_energy() {
    for (name, kind) in KINDS {
        for locked in [None, Some(0), Some(0b100), Some(0b01_1100), Some(0b11_0000)] {
            let [more, gap] = worst(
                40,
                Made {
                    locked,
                    kind,
                    ..LIGHT
                },
            );
            assert!(
                more < 0.05 && gap < 0.1,
                "{name} with {locked:?}: {more} m higher, and open by {gap} m"
            );
        }
    }
}

/// Bodies of which some weigh a thousand times as much as others, in any order. No solver of this kind holds the
/// worst of them all the time, but as a rule they hold, and what comes open does not fly about.
#[test]
fn what_is_light_between_heavy_ones_holds_them() {
    const COUNT: u64 = 60;
    for (name, kind) in KINDS {
        let made = Made {
            uneven: 30.0,
            kind,
            ..LIGHT
        };
        let all: Vec<_> = (0..COUNT).map(|i| Structure::new(i, made).hang()).collect();
        let gained = all.iter().filter(|[more, _]| *more > 0.05).count();
        let gap = all.iter().map(|[_, gap]| gap).sum::<f32>() / COUNT as f32;
        assert!(
            gained <= 2 && gap < 0.25,
            "{name}: {gained} gained energy, and they were open by {gap} m"
        );
    }
}
