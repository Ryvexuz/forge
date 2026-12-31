//! What hangs on something that is put somewhere else at once, or is shaken harder than anything real.

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::joint::{Ball, Fixed, Hinge, JointKind, SwingTwist};
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
use bodies::world::{NewBody, NewCollider, NewJoint, Weight, World};

const STARTS: usize = 6;

fn kinds() -> [(&'static str, JointKind); 4] {
    [
        ("ball", JointKind::Ball(Ball::new())),
        ("fixed", JointKind::Fixed(Fixed::new())),
        ("hinge", JointKind::Hinge(Hinge::new())),
        (
            "swing",
            JointKind::SwingTwist(SwingTwist::circular(0.8, [-0.4, 0.4])),
        ),
    ]
}

/// Links of a chain from a holder on, along `way`, and maybe a second holder at the other end.
struct Chain {
    world: World,
    holder: BodyId,
    links: Vec<BodyId>,
    /// From the middle of a link to its end.
    half: Vec3,
}

const TOP: Vec3 = Vec3::new(0.0, 9.0, 0.0);

impl Chain {
    fn new(kind: &JointKind, size: f32, count: usize, bridge: bool) -> Self {
        let mut world = world();
        let half = if bridge { Vec3::X } else { -Vec3::Y } * (0.5 * size);
        let holder_at = |at: Vec3| NewBody {
            kind: Kind::Kinematic,
            pose: Pose::new(at, Quat::IDENTITY),
            ..NewBody::default()
        };
        let small = || cube(Vec3::splat(0.1 * size));
        let holder = add(&mut world, &holder_at(TOP), small()).0;
        let mut links = Vec::new();
        let mut last = (holder, Vec3::ZERO);
        let tie = |world: &mut World, (a, end): (BodyId, Vec3), b, start: Vec3| {
            // The axis of a hinge goes across, that of a socket along.
            let turn = match kind {
                JointKind::SwingTwist(_) if !bridge => {
                    quat_from_axis_angle(Vec3::Z, -std::f32::consts::FRAC_PI_2)
                }
                JointKind::Hinge(_) => quat_from_axis_angle(Vec3::Y, -std::f32::consts::FRAC_PI_2),
                _ => Quat::IDENTITY,
            };
            let frames = [end, start].map(|at| Pose::new(at, turn));
            let joint = NewJoint::new(Some(a), b, frames, kind.clone());
            world.add_joint(&joint).expect("a joint");
        };
        for i in 0..count {
            let at = TOP + half * (1.0 + 2.0 * i as f32);
            let link = world
                .add_body(&dynamic(Pose::new(at, Quat::IDENTITY)))
                .expect("a body");
            let shape = cube(half.abs() * 0.8 + (Vec3::splat(0.1 * size) - half.abs() * 0.2));
            let weight = Weight::Mass(5.0 * size * size * size);
            let collider = NewCollider {
                weight,
                ..NewCollider::new(shape)
            };
            world.add_collider(link, &collider).expect("a collider");
            tie(&mut world, last, link, -half);
            last = (link, half);
            links.push(link);
        }
        if bridge {
            let end = TOP + half * (2.0 * count as f32);
            let other = add(&mut world, &holder_at(end), small()).0;
            tie(&mut world, last, other, Vec3::ZERO);
        }
        steps(&mut world, 60);
        Self {
            world,
            holder,
            links,
            half,
        }
    }

    fn pose(&self, body: BodyId) -> Pose {
        self.world.body(body).expect("a body").pose
    }

    /// How far the worst joint is open.
    fn open(&self) -> f32 {
        let mut end = self.pose(self.holder).at;
        let mut most = 0.0f32;
        for &link in &self.links {
            let pose = self.pose(link);
            most = most.max((pose.point(-self.half) - end).length());
            end = pose.point(self.half);
        }
        most
    }

    fn fastest(&self) -> f32 {
        let speed = |&link: &BodyId| self.world.body(link).expect("a body").velocity.length();
        self.links.iter().map(speed).fold(0.0, f32::max)
    }
}

/// The joints pulled it over, which gave it a speed that nothing took away again: a lamp whose holder
/// went three metres aside circled at 339 m/s for ever, seven metres from it.
#[test]
fn what_hangs_goes_along_with_what_jumps() {
    for (name, kind) in kinds() {
        for (size, count) in [(1.0, 1), (0.1, 1), (1.0, 4)] {
            for far in [0.5f32, 3.0, 20.0, 1000.0] {
                for start in 0..STARTS {
                    let carried = start % 2 == 1;
                    let mut chain = Chain::new(&kind, size, count, false);
                    let some = 0.017 * start as f32;
                    let to = Pose::new(TOP + v(far + some, -some, 2.0 * some), Quat::IDENTITY);
                    if carried {
                        chain.world.carry(chain.holder, to).unwrap();
                    } else {
                        chain.world.set_pose(chain.holder, to).unwrap();
                    }
                    let what = format!("{name} {count} of {size} m, {far} m, start {start}");
                    for _ in 0..120 {
                        steps(&mut chain.world, 1);
                        let open = chain.open();
                        assert!(
                            open < 0.02 * size.max(0.25 * far.min(3.0)),
                            "{what}: {open}"
                        );
                    }
                    let fast = chain.fastest();
                    assert!(fast < 0.1, "{what}: still {fast} m/s");
                    chain.world.check();
                }
            }
        }
    }
}

/// Whoever puts all of it somewhere, one after the other, finds it there.
#[test]
fn the_order_in_which_a_chain_is_put_somewhere_does_not_matter() {
    for (name, kind) in kinds() {
        for start in 0..STARTS {
            let mut chain = Chain::new(&kind, 1.0, 3, false);
            let by = v(5.0 + start as f32, 1.0, -2.0);
            let mut all: Vec<_> = (chain.links.iter().copied())
                .chain([chain.holder])
                .collect();
            all.rotate_left(start % 4);
            if start > 3 {
                all.reverse();
            }
            let wanted: Vec<_> = all.iter().map(|&b| (b, chain.pose(b).at + by)).collect();
            for &(body, at) in &wanted {
                let turn = chain.pose(body).turn;
                chain.world.set_pose(body, Pose::new(at, turn)).unwrap();
            }
            steps(&mut chain.world, 30);
            for &(body, at) in &wanted {
                let off = chain.pose(body).at.distance(at);
                assert!(off < 0.01, "{name}, start {start}: {off}");
            }
        }
    }
}

/// What a holder that turns round takes along is turned as well, if its joint says so.
#[test]
fn what_is_fixed_turns_along() {
    for start in 0..STARTS {
        let mut chain = Chain::new(&JointKind::Fixed(Fixed::new()), 1.0, 2, false);
        let axis = v(0.3, 0.2 * start as f32, 1.0).normalize();
        let turn = quat_from_axis_angle(axis, 1.0 + 0.4 * start as f32);
        let to = Pose::new(TOP + v(4.0, 0.0, 0.0), turn);
        if start % 2 == 0 {
            chain.world.set_pose(chain.holder, to).unwrap();
        } else {
            chain.world.carry(chain.holder, to).unwrap();
        }
        for _ in 0..60 {
            steps(&mut chain.world, 1);
            for (i, &link) in chain.links.iter().enumerate() {
                let is = chain.pose(link);
                let right = to.point(chain.half * (1.0 + 2.0 * i as f32));
                let off = is.at.distance(right);
                assert!(off < 0.02, "start {start}, link {i}: {off}");
            }
        }
    }
}

/// Holders that go to and fro faster than anything real, and bridges of which one end was away for a second.
/// Small ones went on at 400 m/s for ever, also in the engine before this one.
#[test]
fn shaken_chains_calm_down() {
    for (name, kind) in kinds() {
        for (size, count, bridge) in [
            (1.0, 1, false),
            (0.1, 1, false),
            (0.1, 4, false),
            (1.0, 6, true),
            (0.1, 6, true),
        ] {
            for start in 0..STARTS {
                let mut chain = Chain::new(&kind, size, count, bridge);
                let some = 0.021 * start as f32;
                let go = |chain: &mut Chain, by: Vec3| {
                    let to = Pose::new(TOP + by, Quat::IDENTITY);
                    chain.world.carry(chain.holder, to).unwrap();
                    steps(&mut chain.world, 1);
                };
                for i in 0..60 {
                    let side = if i % 2 == 0 { 1.0 } else { -1.0 };
                    let by = v(0.1 + some, some, 0.1 * (0.7 * i as f32).sin()) * side;
                    go(&mut chain, if bridge { v(some, 5.0, 0.1) } else { by });
                }
                go(&mut chain, Vec3::ZERO);
                steps(&mut chain.world, 180);
                let (open, fast) = (chain.open(), chain.fastest());
                let what = format!("{name} {count} of {size} m, start {start}");
                assert!(open < 0.03, "{what}: open by {open} m");
                // The holder itself went at 12 m/s.
                assert!(fast < 12.0, "{what}: {fast} m/s");
            }
        }
    }
}

/// Ten centimetres at 10 m/s are a hundred radians in a second. They were turned less than half as far,
/// so the joint came open and pulled, and a small lamp whose holder was pushed by a hand's breadth got up
/// to 58 m/s from that and kept them.
#[test]
fn small_things_whirl_about_their_joints() {
    for start in 0..4 * STARTS {
        let mut world = world();
        let holder = NewBody {
            kind: Kind::Kinematic,
            pose: Pose::new(TOP, Quat::IDENTITY),
            ..NewBody::default()
        };
        let holder = add(&mut world, &holder, cube(Vec3::splat(0.05))).0;
        let arm = v(0.0, 0.1, 0.0);
        let lamp = dynamic(Pose::new(TOP - arm, Quat::IDENTITY));
        let lamp = add(&mut world, &lamp, cube(Vec3::splat(0.025))).0;
        let frames = [Vec3::ZERO, arm].map(|at| Pose::new(at, Quat::IDENTITY));
        let joint = NewJoint::new(Some(holder), lamp, frames, JointKind::Ball(Ball::new()));
        world.add_joint(&joint).unwrap();
        steps(&mut world, 60);
        let some = 0.01 * start as f32;
        let to = TOP + v(0.05 + some, 0.02 * some, 0.01 + 0.1 * some);
        world.carry(holder, Pose::new(to, Quat::IDENTITY)).unwrap();
        steps(&mut world, 60);
        for _ in 0..180 {
            steps(&mut world, 1);
            let lamp = world.body(lamp).unwrap();
            let (open, fast) = (lamp.pose.point(arm).distance(to), lamp.velocity.length());
            assert!(open < 0.02, "start {start}: open by {open} m");
            assert!(fast < 6.0, "start {start}: {fast} m/s");
        }
    }
}
