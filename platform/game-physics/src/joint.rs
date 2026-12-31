//! Joints and ragdolls.

use crate::shape::{finite, pose};
use crate::types::{
    BrokenJoint, Error, Id, Joining, JointDrive, JointId, JointSettings, JointSpec, JointState,
    Muscle, RagdollSpec,
};
use crate::world::World;
use bodies::body::{BodyId, Kind as Moves};
use bodies::events::Event;
use bodies::joint::{
    Ball, Distance, Drive, Fixed, Free, Hinge, Joint as Held, JointKind, Muscle as Pull, Slider,
    SwingTwist, world_body,
};
use bodies::math::{Pose, quat_between};
use bodies::world::{JointId as HeldId, NewJoint};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use std::f32::consts::PI;

/// A pose that changes by less than this many radians does not wake anything up.
const TWITCH: f32 = 2.0e-3;

pub(crate) struct Joint {
    /// What holds the two, if one of them can be pushed.
    held: Option<HeldId>,
    /// Without one there is nothing to hold, but where the two are to each other can still be asked.
    idle: Option<Box<Held>>,
    /// The bodies that it holds on to. `None` is the world.
    ends: [Option<BodyId>; 2],
    /// These hold nothing, but keep all bodies of the one from colliding with those of the other.
    apart: Vec<HeldId>,
    collide: bool,
    a: Option<Id>,
    b: Id,
}

impl Joint {
    pub(crate) fn holds(&self, id: Id) -> bool {
        self.a == Some(id) || self.b == id
    }
}

fn check_settings(spec: &JointSpec, settings: &JointSettings) -> Result<(), Error> {
    let above = |value: f32| value.is_finite() && value > 0.0;
    let breaks = [settings.break_force, settings.break_torque];
    let moves = matches!(spec, JointSpec::Hinge { .. } | JointSpec::Slider { .. });
    let drive = settings.drive.is_none_or(|drive| moves && drive_ok(&drive));
    if drive && breaks.into_iter().flatten().all(above) {
        Ok(())
    } else {
        Err(Error::Invalid("joint settings"))
    }
}

fn drive_ok(drive: &JointDrive) -> bool {
    match *drive {
        JointDrive::Motor { speed, force } => speed.is_finite() && force >= 0.0,
        JointDrive::Spring {
            target,
            hertz,
            damping,
            force,
        } => target.is_finite() && swings(hertz, damping) && force.is_none_or(|force| force >= 0.0),
    }
}

fn swings(hertz: f32, damping: f32) -> bool {
    hertz.is_finite() && hertz > 0.0 && damping.is_finite() && damping >= 0.0
}

/// Endless is not a number to compute with.
fn most(force: f32) -> f32 {
    force.min(f32::MAX)
}

fn drive(drive: &JointDrive) -> Drive {
    match *drive {
        JointDrive::Motor { speed, force } => Drive::Motor {
            speed,
            max_force: most(force),
        },
        JointDrive::Spring {
            target,
            hertz,
            damping,
            force,
        } => Drive::Spring {
            target,
            hertz,
            damping,
            max_force: force.map(most),
        },
    }
}

fn muscle_ok(muscle: &Muscle) -> bool {
    let numbers = [muscle.stiffness, muscle.damping, muscle.torque];
    let turn = |turn: &Quat| (turn.norm() - 1.0).abs() < 1e-3;
    numbers.into_iter().all(|x| x.is_finite() && x >= 0.0)
        && muscle.stiffness + muscle.damping > 0.0
        && muscle.pose.iter().all(turn)
}

/// The angle between two turns.
fn between(a: Quat, b: Quat) -> f32 {
    let turn = a.conjugate() * b;
    2.0 * Vec3::new(turn.x, turn.y, turn.z).length()
}

fn check(spec: &JointSpec) -> Result<(), Error> {
    let range = |[low, high]: [f32; 2]| low.is_finite() && high.is_finite() && low <= high;
    let axis_ok = |a: Vec3| finite(a) && a != Vec3::ZERO;
    let ok = match *spec {
        JointSpec::Fixed { anchor } | JointSpec::Ball { anchor } => finite(anchor),
        JointSpec::SwingTwist {
            anchor,
            axis,
            swing,
            twist,
        } => finite(anchor) && axis_ok(axis) && swing.is_finite() && swing >= 0.0 && range(twist),
        JointSpec::Hinge {
            anchor,
            axis,
            limits,
        }
        | JointSpec::Slider {
            anchor,
            axis,
            limits,
        } => finite(anchor) && axis_ok(axis) && limits.is_none_or(range),
        JointSpec::Rope {
            anchor_a,
            anchor_b,
            length,
        } => finite(anchor_a) && finite(anchor_b) && length.is_finite() && length > 0.0,
        JointSpec::Spring {
            anchor_a,
            anchor_b,
            length,
            hertz,
            damping,
        } => {
            finite(anchor_a)
                && finite(anchor_b)
                && length.is_finite()
                && length >= 0.0
                && swings(hertz, damping)
        }
    };
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid("joint"))
    }
}

/// What a joint does, and where it sits in bodies that stand at these places.
fn build(spec: &JointSpec, places: &[Pose; 2]) -> (JointKind, [Pose; 2]) {
    // The same frame of the world, seen from each body.
    let framed =
        |anchor: Vec3, turn: Quat| places.map(|place| place.seen(&Pose::new(anchor, turn)));
    let straight = |anchor| framed(anchor, Quat::IDENTITY);
    let along = |anchor, axis: Vec3| framed(anchor, quat_between(Vec3::X, axis.normalize()));
    let ends = |a: Vec3, b: Vec3| {
        let [one, other] = places;
        [one.point_in(a), other.point_in(b)].map(|at| Pose::new(at, Quat::IDENTITY))
    };
    match *spec {
        JointSpec::Fixed { anchor } => (JointKind::Fixed(Fixed::new()), straight(anchor)),
        JointSpec::Ball { anchor } => (JointKind::Ball(Ball::new()), straight(anchor)),
        JointSpec::SwingTwist {
            anchor,
            axis,
            swing,
            twist,
        } => {
            let twist = twist.map(|angle| angle.clamp(-PI, PI));
            let kind = SwingTwist::circular(swing.min(PI), twist);
            (JointKind::SwingTwist(kind), along(anchor, axis))
        }
        JointSpec::Hinge {
            anchor,
            axis,
            limits,
        } => {
            let mut hinge = Hinge::new();
            hinge.limits = limits;
            (JointKind::Hinge(hinge), along(anchor, axis))
        }
        JointSpec::Slider {
            anchor,
            axis,
            limits,
        } => {
            let mut slider = Slider::new();
            slider.limits = limits;
            (JointKind::Slider(slider), along(anchor, axis))
        }
        JointSpec::Rope {
            anchor_a,
            anchor_b,
            length,
        } => {
            let kind = JointKind::Distance(Distance::rope(length));
            (kind, ends(anchor_a, anchor_b))
        }
        JointSpec::Spring {
            anchor_a,
            anchor_b,
            length,
            hertz,
            damping,
        } => {
            let kind = JointKind::Distance(Distance::spring(length, hertz, damping));
            (kind, ends(anchor_a, anchor_b))
        }
    }
}

impl World {
    /// Joins two bodies as they stand now. They no longer collide with each
    /// other.
    pub fn add_joint(&mut self, a: Id, b: Id, spec: &JointSpec) -> Result<JointId, Error> {
        self.join(&Joining {
            a: Some(a),
            b,
            spec: *spec,
            settings: JointSettings::default(),
            rest: None,
        })
    }

    /// Joins two bodies, or one to the world.
    pub fn join(&mut self, joining: &Joining) -> Result<JointId, Error> {
        self.join_with(joining, 0.0)
    }

    /// The same, with so much friction in a hinge.
    fn join_with(&mut self, joining: &Joining, friction: f32) -> Result<JointId, Error> {
        let Joining {
            a,
            b,
            spec,
            settings,
            rest,
        } = joining;
        check(spec)?;
        check_settings(spec, settings)?;
        if *a == Some(*b) {
            return Err(Error::Invalid("joint between a body and itself"));
        }
        let first = a.map(|a| self.hold(a)).transpose()?;
        let second = self.hold(*b)?;
        let ends = [first, Some(second)];
        let places = match rest {
            Some(rest) => rest.map(|at| pose(at.translation, at.rotation)),
            None => ends.map(|end| {
                let body = end.and_then(|end| self.engine.body(end));
                body.map_or(Pose::IDENTITY, |body| body.pose)
            }),
        };
        let (mut kind, frames) = build(spec, &places);
        if let JointKind::Hinge(hinge) = &mut kind {
            hinge.friction = friction;
        }
        match (&mut kind, &settings.drive) {
            (JointKind::Hinge(hinge), Some(change)) => hinge.drive = Some(drive(change)),
            (JointKind::Slider(slider), Some(change)) => slider.drive = Some(drive(change)),
            _ => {}
        }
        let id = self.next_joint;
        let mut joint = Joint {
            held: None,
            idle: None,
            ends,
            apart: Vec::new(),
            collide: settings.collide,
            a: *a,
            b: *b,
        };
        if ends.into_iter().flatten().any(|end| self.is_pushed(end)) {
            let new = NewJoint {
                collide: settings.collide,
                break_force: settings.break_force.unwrap_or(f32::INFINITY),
                break_torque: settings.break_torque.unwrap_or(f32::INFINITY),
                user: id,
                ..NewJoint::new(ends[0], second, frames, kind)
            };
            joint.held = Some(self.engine.add_joint(&new)?);
        } else {
            let numbers = [0, 1];
            let idle = Held::new(numbers, frames, kind).map_err(bodies::world::Error::from)?;
            joint.idle = Some(Box::new(idle));
        }
        self.next_joint += 1;
        if let (Some(a), false) = (*a, settings.collide) {
            joint.apart = self.keep_apart(a, *b, &ends)?;
        }
        self.joints.insert(id, joint);
        Ok(JointId(id))
    }

    /// The body that joints of an entity hold on to. One that is more than a body gets another for
    /// that, which goes wherever the entity goes.
    fn hold(&mut self, id: Id) -> Result<BodyId, Error> {
        let entity = self.entities.get(&id).ok_or(Error::Unknown(id))?;
        if entity.is_its_body() {
            return Ok(entity.body);
        }
        if let Some(anchor) = entity.anchor {
            return Ok(anchor);
        }
        let (kind, place) = (entity.kind, self.place(entity));
        let anchor = self.stands(id, kind, place)?;
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.anchor = Some(anchor);
        }
        Ok(anchor)
    }

    fn is_pushed(&self, body: BodyId) -> bool {
        let body = self.engine.body(body);
        body.is_some_and(|body| body.kind == Moves::Dynamic)
    }

    /// All bodies of an entity that can touch something.
    fn solid_bodies(&self, id: Id) -> Vec<BodyId> {
        if let Some(tiles) = self.grounds.get(&id) {
            return tiles.values().flatten().flatten().copied().collect();
        }
        let bodies = self.entities.get(&id).map(|entity| entity.bodies());
        bodies.into_iter().flatten().map(|(body, _)| body).collect()
    }

    /// Keeps two entities from colliding, apart from the two bodies that a joint does that for.
    fn keep_apart(
        &mut self,
        a: Id,
        b: Id,
        but: &[Option<BodyId>; 2],
    ) -> Result<Vec<HeldId>, Error> {
        let (one, other) = (self.solid_bodies(a), self.solid_bodies(b));
        let mut apart = Vec::new();
        for &a in &one {
            for &b in &other {
                let pushed = self.is_pushed(a) || self.is_pushed(b);
                if pushed && [Some(a), Some(b)] != *but {
                    apart.push(self.engine.add_joint(&nothing(a, b))?);
                }
            }
        }
        Ok(apart)
    }

    /// Keeps a new part of the ground from colliding with what is joined to that ground.
    pub(crate) fn part_from_ground(&mut self, ground: Id, body: BodyId) -> Result<(), Error> {
        let joined = self.joints.iter().filter(|(_, joint)| !joint.collide);
        let joined: Vec<(u64, Id)> = joined
            .filter_map(|(&number, joint)| match (joint.a, joint.b) {
                (Some(a), b) if a == ground => Some((number, b)),
                (Some(a), b) if b == ground => Some((number, a)),
                _ => None,
            })
            .collect();
        for (number, other) in joined {
            for other in self.solid_bodies(other) {
                if self.is_pushed(other) {
                    let apart = self.engine.add_joint(&nothing(body, other))?;
                    if let Some(joint) = self.joints.get_mut(&number) {
                        joint.apart.push(apart);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn remove_joint(&mut self, joint: JointId) -> Result<(), Error> {
        let joint = self.joints.remove(&joint.0).ok_or(Error::UnknownJoint)?;
        for held in joint.held.into_iter().chain(joint.apart) {
            // It went already if one of its bodies did.
            let _ = self.engine.remove_joint(held);
        }
        Ok(())
    }

    /// Removes the joints of something that goes away.
    pub(crate) fn part(&mut self, id: Id) {
        let held = self.joints.iter().filter(|(_, joint)| joint.holds(id));
        let held: Vec<u64> = held.map(|(joint, _)| *joint).collect();
        for joint in held {
            // It was found just now.
            let _ = self.remove_joint(JointId(joint));
        }
    }

    /// Sets what moves a hinge or slider from now on, or lets it swing freely.
    pub fn set_joint_drive(
        &mut self,
        joint: JointId,
        change: Option<&JointDrive>,
    ) -> Result<(), Error> {
        if !change.is_none_or(drive_ok) {
            return Err(Error::Invalid("joint settings"));
        }
        let change = change.map(drive);
        self.change_joint(joint, |kind| {
            let old = match kind {
                JointKind::Hinge(hinge) => {
                    hinge.muscle = None;
                    &mut hinge.drive
                }
                JointKind::Slider(slider) => &mut slider.drive,
                _ => return Err(Error::Invalid("joint to move by itself")),
            };
            *old = change;
            Ok(true)
        })
    }

    /// Changes what a joint does, if `change` says that it did.
    fn change_joint(
        &mut self,
        joint: JointId,
        change: impl FnOnce(&mut JointKind) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let joint = self.joints.get_mut(&joint.0).ok_or(Error::UnknownJoint)?;
        if let Some(idle) = &mut joint.idle {
            return change(&mut idle.kind).map(|_| ());
        }
        let held = joint.held.ok_or(Error::UnknownJoint)?;
        let mut kind = self
            .engine
            .joint(held)
            .ok_or(Error::UnknownJoint)?
            .kind
            .clone();
        if change(&mut kind)? {
            self.engine.set_joint(held, kind)?;
        }
        Ok(())
    }

    /// Lets a joint that turns pull itself into a pose from now on, as far as its limits allow, or
    /// hang without strength. A hinge has either this or a drive.
    pub fn set_muscle(&mut self, joint: JointId, muscle: Option<&Muscle>) -> Result<(), Error> {
        if !muscle.is_none_or(muscle_ok) {
            return Err(Error::Invalid("muscle"));
        }
        let frames = self.frames(joint)?;
        let muscle = muscle.map(|muscle| {
            let [a, b] = muscle.pose;
            let [first, second] = frames.map(|frame| frame.turn);
            let numbers = (muscle.stiffness, muscle.damping, muscle.torque);
            Pull::from_poses(a, b, first, second, numbers.0, numbers.1, numbers.2)
        });
        let muscle = muscle.transpose().map_err(bodies::world::Error::from)?;
        self.change_joint(joint, |kind| {
            let old = match kind {
                JointKind::Ball(ball) => &mut ball.muscle,
                JointKind::SwingTwist(limb) => &mut limb.muscle,
                JointKind::Hinge(hinge) => {
                    hinge.drive = None;
                    &mut hinge.muscle
                }
                _ => return Err(Error::Invalid("joint to have muscles")),
            };
            let same = match (&*old, &muscle) {
                (Some(old), Some(new)) => {
                    let numbers = |pull: &Pull| (pull.stiffness, pull.damping, pull.max_torque);
                    numbers(old) == numbers(new) && between(old.target, new.target) <= TWITCH
                }
                (old, new) => old.is_none() && new.is_none(),
            };
            // What sleeps would wake up for nothing.
            if !same {
                *old = muscle;
            }
            Ok(!same)
        })
    }

    /// Where a joint sits in its two bodies.
    fn frames(&self, joint: JointId) -> Result<[Pose; 2], Error> {
        let joint = self.joints.get(&joint.0).ok_or(Error::UnknownJoint)?;
        let held = joint.held.and_then(|held| self.engine.joint(held));
        let found = held.or(joint.idle.as_deref()).ok_or(Error::UnknownJoint)?;
        Ok(found.frames)
    }

    pub fn joint(&self, joint: JointId) -> Option<JointState> {
        let joint = self.joints.get(&joint.0)?;
        let held = joint.held.and_then(|held| self.engine.joint(held));
        let found = held.or(joint.idle.as_deref())?;
        let world = world_body();
        let [a, b] = joint.ends.map(|end| match end {
            Some(end) => self.engine.body(end),
            None => Some(&world),
        });
        let load = joint.held.and_then(|held| self.engine.joint_load(held));
        let (force, torque) = load.unwrap_or((Vec3::ZERO, Vec3::ZERO));
        Some(JointState {
            position: found.position_of(a?, b?),
            force: force.length(),
            torque: torque.length(),
        })
    }

    /// Writes down the joints that held more than they can. The engine has taken them out.
    pub(crate) fn tell_broken_joints(&mut self) {
        self.broken_joints.clear();
        for event in self.engine.events() {
            if let &Event::Broke {
                user,
                force,
                torque,
                ..
            } = event
            {
                let joint = JointId(user);
                self.broken_joints.push(BrokenJoint {
                    joint,
                    force,
                    torque,
                });
            }
        }
        self.broken_joints.sort_by_key(|broken| broken.joint);
        for at in 0..self.broken_joints.len() {
            // It was there until just now.
            let _ = self.remove_joint(self.broken_joints[at].joint);
        }
    }

    /// The joints that gave way in the last step. They are gone.
    pub fn broken_joints(&self) -> &[BrokenJoint] {
        &self.broken_joints
    }

    /// Adds every bone and joint of a ragdoll, or nothing if one is refused.
    pub fn add_ragdoll(&mut self, ragdoll: &RagdollSpec) -> Result<Vec<JointId>, Error> {
        let mut added = Vec::new();
        let result = self.build_ragdoll(ragdoll, &mut added);
        if result.is_err() {
            for id in added {
                self.remove(id)?;
            }
        }
        result
    }

    fn build_ragdoll(
        &mut self,
        ragdoll: &RagdollSpec,
        added: &mut Vec<Id>,
    ) -> Result<Vec<JointId>, Error> {
        for (id, bone) in &ragdoll.bones {
            self.add(*id, bone)?;
            added.push(*id);
        }
        let mine = |id: Id| added.contains(&id);
        let mut joints = Vec::with_capacity(ragdoll.joints.len());
        for joining in &ragdoll.joints {
            if !joining.a.is_some_and(mine) || !mine(joining.b) {
                return Err(Error::Invalid("ragdoll joint between other bodies"));
            }
            // Knees and elbows rub like hips and shoulders do. Without it a shin that hangs down
            // from a heap swings for minutes and keeps everything it touches awake.
            joints.push(self.join_with(joining, SwingTwist::DEFAULT_FRICTION)?);
        }
        for (a, b) in &ragdoll.through {
            self.let_through(*a, *b)?;
        }
        Ok(joints)
    }

    /// Two bodies do not collide with each other from now on, for as long as both exist.
    pub fn let_through(&mut self, a: Id, b: Id) -> Result<(), Error> {
        for id in [a, b] {
            if !self.contains(id) {
                return Err(Error::Unknown(id));
            }
        }
        if a == b {
            return Err(Error::Invalid("joint between a body and itself"));
        }
        let joint = Joint {
            held: None,
            idle: None,
            ends: [None; 2],
            apart: self.keep_apart(a, b, &[None; 2])?,
            collide: false,
            a: Some(a),
            b,
        };
        self.joints.insert(self.next_joint, joint);
        self.next_joint += 1;
        Ok(())
    }
}

/// A joint that holds nothing, but the two do not collide.
fn nothing(a: BodyId, b: BodyId) -> NewJoint {
    let frames = [Pose::IDENTITY; 2];
    let mut joint = NewJoint::new(Some(a), b, frames, JointKind::Free(Box::new(Free::new())));
    joint.user = u64::MAX;
    joint
}
