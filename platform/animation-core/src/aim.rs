//! Joints that follow something in the world, whatever clips play: a head that looks at somebody,
//! a trunk and an arm that aim, and a hand that holds on to a handle.

use std::f64::consts::{PI, TAU};

use crate::AnimError;
use crate::feet::bend;
use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::{Pose, Skeleton};

/// Closer to straight up or down than this, a direction has no side. As the level part of it.
const UPRIGHT: f64 = 1e-3;

/// A direction in the space of the figure: how far it is turned to the left of the front and how
/// far up, in radians.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Way {
    pub left: f64,
    pub up: f64,
}

impl Way {
    /// `None` for something that is hardly away at all. Straight up and down keep to the `side`
    /// that is given.
    pub fn to(away: Vec3, side: f64) -> Option<Self> {
        let away = away.try_normalize(1e-6)?;
        let level = away.x.hypot(away.z);
        Some(Self {
            left: if level < UPRIGHT {
                side
            } else {
                away.x.atan2(away.z)
            },
            up: away.y.atan2(level),
        })
    }

    /// What is between two ways, the short way round.
    pub fn since(self, other: Self) -> Self {
        Self {
            left: (self.left - other.left + PI).rem_euclid(TAU) - PI,
            up: self.up - other.up,
        }
    }

    pub fn and(self, turn: Self, part: f64) -> Self {
        Self {
            left: self.left + turn.left * part,
            up: self.up + turn.up * part,
        }
    }

    /// Goes no further to any side than `limit`.
    pub fn within(self, limit: f64) -> Self {
        Self {
            left: self.left.clamp(-limit, limit),
            up: self.up.clamp(-limit, limit),
        }
    }

    /// Turns what goes this way by some more. The head stays upright by that.
    fn turned(self, turn: Self) -> Quat {
        let about = |axis: Vec3, angle: f64| Quat::from_axis_angle(axis, angle);
        let across = Vec3::new(-self.left.cos(), 0.0, self.left.sin());
        about(Vec3::Y, turn.left) * about(across, turn.up)
    }
}

/// Joints that turn together until the last of them points at something.
#[derive(Clone, Debug)]
pub struct Aim {
    joints: Vec<usize>,
    /// What points, in the space of the last joint.
    front: Vec3,
}

/// How everything that hangs on a joint has moved, as one piece.
#[derive(Clone, Copy)]
struct Moved {
    turn: Quat,
    by: Vec3,
}

impl Moved {
    fn point(self, at: Vec3) -> Vec3 {
        self.turn.rotate_vec3(at) + self.by
    }
}

fn places(skeleton: &Skeleton, above: Mat4, pose: &Pose) -> Result<Vec<Mat4>, AnimError> {
    let mut world = skeleton.compute_world_transforms(pose)?;
    for at in &mut world {
        *at = above.mul_mat(*at);
    }
    Ok(world)
}

impl Aim {
    /// `joints` go from the trunk outwards and share the turn. `front` is what points at the thing
    /// in the end, in the space of the figure as it is at rest. `above` is as in
    /// [`crate::feet::Feet::spots`].
    pub fn new(
        skeleton: &Skeleton,
        above: Mat4,
        joints: &[usize],
        front: Vec3,
    ) -> Result<Self, AnimError> {
        let wrong = |what: String| AnimError::InvalidInput(what);
        let Some(&last) = joints.last() else {
            return Err(wrong("it needs a joint that aims".to_owned()));
        };
        let name = |joint: usize| &skeleton.joints[joint].name;
        for pair in joints.windows(2) {
            let mut over = std::iter::successors(Some(pair[1]), |j| skeleton.joints[*j].parent);
            if !over.by_ref().skip(1).any(|joint| joint == pair[0]) {
                return Err(wrong(format!(
                    "the joint `{}` does not hang on `{}`",
                    name(pair[1]),
                    name(pair[0])
                )));
            }
        }
        let front = front
            .try_normalize(1e-6)
            .ok_or_else(|| wrong("its front points nowhere".to_owned()))?;
        let rest = places(skeleton, above, &skeleton.rest_pose())?;
        let turn = rest[last].to_rotation_quat();
        Ok(Self {
            joints: joints.to_vec(),
            front: turn.conjugate().rotate_vec3(front),
        })
    }

    fn last(&self) -> usize {
        self.joints.last().copied().unwrap_or(0)
    }

    /// Where the last joint is in a pose and which way it points.
    pub fn points(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &Pose,
    ) -> Result<(Vec3, Way), AnimError> {
        let world = places(skeleton, above, pose)?;
        let last = world[self.last()];
        let front = last.to_rotation_quat().rotate_vec3(self.front);
        let way = Way::to(front, 0.0).unwrap_or_default();
        Ok((last.translation(), way))
    }

    /// Turns the joints until the last one points `way`, or a `part` of the way there.
    pub fn turn(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &mut Pose,
        way: Way,
        part: f64,
    ) -> Result<(), AnimError> {
        let world = places(skeleton, above, pose)?;
        let mut moved = Moved {
            turn: Quat::IDENTITY,
            by: Vec3::ZERO,
        };
        let front = world[self.last()]
            .to_rotation_quat()
            .rotate_vec3(self.front);
        let mut now = Way::to(front, way.left).unwrap_or(way);
        let way = now.and(way.since(now), part);
        for (at, joint) in self.joints.iter().enumerate() {
            let left = (self.joints.len() - at) as f64;
            let turn = now.turned(Way::default().and(way.since(now), 1.0 / left));
            let over = match skeleton.joints[*joint].parent {
                Some(parent) => world[parent].to_rotation_quat(),
                None => above.to_rotation_quat(),
            };
            let over = moved.turn * over;
            let own = turn * moved.turn * world[*joint].to_rotation_quat();
            pose.locals[*joint].rotation = (over.conjugate() * own).normalized();
            let spot = moved.point(world[*joint].translation());
            moved = Moved {
                turn: (turn * moved.turn).normalized(),
                by: spot + turn.rotate_vec3(moved.by - spot),
            };
            now = Way::to(moved.turn.rotate_vec3(front), way.left).unwrap_or(way);
        }
        Ok(())
    }
}

/// An arm or a leg whose end goes to a place.
#[derive(Clone, Copy, Debug)]
pub struct Reach {
    /// The shoulder, the elbow and the hand.
    joints: [usize; 3],
    /// Where the elbow of a straight arm goes, in the space of the figure.
    side: Vec3,
}

impl Reach {
    /// `end` needs two joints above it that bend. A straight arm bends its elbow to the `side`.
    pub fn new(skeleton: &Skeleton, end: usize, side: Vec3) -> Result<Self, AnimError> {
        let parent = |joint: usize| skeleton.joints.get(joint)?.parent;
        let middle = parent(end);
        let top = middle.and_then(parent);
        match (middle, top) {
            (Some(middle), Some(top)) => Ok(Self {
                joints: [top, middle, end],
                side,
            }),
            _ => Err(AnimError::InvalidInput(format!(
                "the joint `{}` cannot reach for anything: two joints above it have to bend",
                skeleton.joints.get(end).map_or("", |joint| &joint.name)
            ))),
        }
    }

    /// Where the end is in a pose.
    pub fn spot(&self, skeleton: &Skeleton, above: Mat4, pose: &Pose) -> Result<Vec3, AnimError> {
        let world = places(skeleton, above, pose)?;
        Ok(world[self.joints[2]].translation())
    }

    /// How far a place is beyond the straight limb, or 0.
    pub fn lacks(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &Pose,
        to: Vec3,
    ) -> Result<f64, AnimError> {
        let world = places(skeleton, above, pose)?;
        let [top, middle, end] = self.joints.map(|joint| world[joint].translation());
        let limb = (middle - top).length() + (end - middle).length();
        Ok(((to - top).length() - limb).max(0.0))
    }

    /// Brings the end to a place, or as close as the limb gets. With less than 1 it goes a `part` of
    /// the way. `turn` is how the end is turned, and how much of that counts.
    pub fn place(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &mut Pose,
        (to, turn): (Vec3, Option<(Quat, f64)>),
        part: f64,
    ) -> Result<(), AnimError> {
        let world = places(skeleton, above, pose)?;
        let at = |joint: usize| world[joint].translation();
        let turned = |joint: usize| world[joint].to_rotation_quat();
        let [top, middle, end] = self.joints;
        let target = at(end) + (to - at(end)) * part;
        let Some((elbow, hand)) = bend(at(top), at(middle), at(end), target, self.side) else {
            return Ok(());
        };
        let upper = Quat::from_rotation_arc(at(middle) - at(top), elbow - at(top));
        let carried = upper.rotate_vec3(at(end) - at(middle));
        let lower = Quat::from_rotation_arc(carried, hand - elbow);
        let over = match skeleton.joints[top].parent {
            Some(parent) => turned(parent),
            None => above.to_rotation_quat(),
        };
        let top_turn = (upper * turned(top)).normalized();
        let middle_turn = (lower * upper * turned(middle)).normalized();
        let own = (lower * upper * turned(end)).normalized();
        let end_turn = match turn {
            Some((turn, part)) => Quat::slerp(own, turn, part).normalized(),
            None => own,
        };
        pose.locals[top].rotation = (over.conjugate() * top_turn).normalized();
        pose.locals[middle].rotation = (top_turn.conjugate() * middle_turn).normalized();
        pose.locals[end].rotation = (middle_turn.conjugate() * end_turn).normalized();
        Ok(())
    }
}
