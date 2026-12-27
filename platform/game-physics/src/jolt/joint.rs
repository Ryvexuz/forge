//! Joints and ragdolls. A joint is kept here as two places in two bodies, from their origins;
//! Jolt gets a constraint made from them.

use super::{Jolt, Kind, Passed, vec3};
use crate::joint::{check, check_settings, drive_ok, muscle_ok};
use crate::shape::{self, pose, rotation, vector};
use crate::types::*;
use foundation::vec::Vec3;
use jolt_bridge::{BodyId, Frame, JointKind, Motor, Pose as Posed};
use rapier3d::prelude::{Pose, Rotation, Vector};
use std::f32::consts::{PI, TAU};

/// A pose that changes by less than this many radians does not wake anything up.
const TWITCH: f32 = 2.0e-3;

pub(super) struct Joined {
    pub(super) a: Option<Id>,
    pub(super) b: Id,
    spec: JointSpec,
    /// In the first body and the second, from their origins; the world's from its own.
    places: [Pose; 2],
    /// From the anchor of a fixed joint to where it is held, in the first body.
    lever: Vector,
    /// Nothing for a joint between two that nothing moves.
    made: Option<jolt_bridge::Joint>,
    /// The pairs of bodies that pass through each other because of it.
    passed: Passed,
    collide: bool,
    drive: Option<JointDrive>,
    muscle: Option<Posed>,
    break_force: f32,
    break_torque: f32,
}

impl Joined {
    pub(super) fn holds(&self, id: Id) -> bool {
        self.a == Some(id) || self.b == id
    }

    /// The middle of the limits of a hinge or slider. Jolt wants limits that hold zero, so it is
    /// given them about here.
    fn middle(&self) -> f32 {
        match self.spec {
            JointSpec::Hinge {
                limits: Some([low, high]),
                ..
            }
            | JointSpec::Slider {
                limits: Some([low, high]),
                ..
            } => (low + high) / 2.0,
            _ => 0.0,
        }
    }

    fn turns(&self) -> bool {
        matches!(
            self.spec,
            JointSpec::Ball { .. } | JointSpec::SwingTwist { .. } | JointSpec::Hinge { .. }
        )
    }

    fn moves_itself(&self) -> bool {
        matches!(
            self.spec,
            JointSpec::Hinge { .. } | JointSpec::Slider { .. }
        )
    }

    fn kind(&self) -> JointKind {
        let middle = self.middle();
        let about = |limits: Option<[f32; 2]>, open: f32| match limits {
            Some([low, high]) => [low - middle, high - middle],
            None => [-open, open],
        };
        match self.spec {
            JointSpec::Fixed { .. } => JointKind::Fixed,
            JointSpec::Ball { .. } => JointKind::SwingTwist {
                swing: PI,
                twist: [-PI, PI],
            },
            JointSpec::SwingTwist { swing, twist, .. } => JointKind::SwingTwist {
                swing: swing.min(PI),
                twist: twist.map(|t| t.clamp(-PI, PI)),
            },
            JointSpec::Hinge { limits, .. } => JointKind::Hinge {
                limits: about(limits, PI).map(|a| a.clamp(-PI, PI)),
            },
            JointSpec::Slider { limits, .. } => JointKind::Slider {
                limits: about(limits, f32::MAX),
            },
            JointSpec::Rope { length, .. } => JointKind::Distance {
                range: [0.0, length],
                frequency: 0.0,
                damping: 0.0,
            },
            JointSpec::Spring {
                length,
                hertz,
                damping,
                ..
            } => JointKind::Distance {
                range: [length, length],
                frequency: hertz,
                damping,
            },
        }
    }

    /// `weight` is how hard the joint is to turn, for hinges.
    fn motor(&self, weight: Option<f32>) -> Motor {
        match self.drive {
            None => Motor::Off,
            Some(JointDrive::Motor { speed, force }) => Motor::Velocity { speed, force },
            Some(JointDrive::Spring {
                target,
                hertz,
                damping,
                force,
            }) => {
                let target = target - self.middle();
                let force = force.unwrap_or(f32::MAX);
                // Left to itself Jolt takes a door for one that hangs in its middle.
                match weight {
                    Some(weight) => {
                        let rate = TAU * hertz;
                        Motor::Spring {
                            target,
                            stiffness: rate * rate * weight,
                            damping: 2.0 * damping * rate * weight,
                            force,
                        }
                    }
                    None => Motor::Position {
                        target,
                        frequency: hertz,
                        damping,
                        force,
                    },
                }
            }
        }
    }

    /// How a muscle pulls, for the joint as it is.
    fn flex(&self, muscle: &Muscle) -> Posed {
        let [a, b] = muscle.pose.map(rotation);
        let first = a * self.places[0].rotation;
        let second = b * self.places[1].rotation;
        let turn = (first.inverse() * second).normalize();
        let side = 1_f32.copysign(turn.w);
        let mut angle = 2.0 * (turn.x * side).clamp(-1.0, 1.0).asin();
        if let JointSpec::Hinge {
            limits: Some([low, high]),
            ..
        } = self.spec
        {
            angle = angle.clamp(low, high);
        }
        Posed {
            turn: [turn.x * side, turn.y * side, turn.z * side, turn.w * side],
            angle: angle - self.middle(),
            stiffness: muscle.stiffness,
            damping: muscle.damping,
            torque: muscle.torque,
        }
    }
}

/// The same world frame, seen from each body, and how far a fixed joint holds from its anchor.
fn places(spec: &JointSpec, poses: &[Pose; 2], world: bool) -> ([Pose; 2], Vector) {
    let along = |axis: Vec3| Rotation::from_rotation_arc(Vector::X, vector(axis).normalize());
    let mut lever = Vector::ZERO;
    let (points, turn) = match *spec {
        // Any point holds two bodies together that may not move against each other at all, but
        // Jolt converges badly on one that is far from them, as a game's may be. It is held
        // between the two, and what it holds is told for the anchor.
        JointSpec::Fixed { anchor } => {
            let [a, b] = poses.map(|pose| pose.translation);
            let middle = if world { b } else { (a + b) * 0.5 };
            lever = poses[0].rotation.inverse() * (middle - vector(anchor));
            ([shape::vec3(middle); 2], Rotation::IDENTITY)
        }
        JointSpec::Ball { anchor } => ([anchor; 2], Rotation::IDENTITY),
        JointSpec::SwingTwist { anchor, axis, .. }
        | JointSpec::Hinge { anchor, axis, .. }
        | JointSpec::Slider { anchor, axis, .. } => ([anchor; 2], along(axis)),
        JointSpec::Rope {
            anchor_a, anchor_b, ..
        }
        | JointSpec::Spring {
            anchor_a, anchor_b, ..
        } => ([anchor_a, anchor_b], Rotation::IDENTITY),
    };
    let places = [0, 1].map(|i| {
        Pose::from_parts(
            poses[i].inverse_transform_point(vector(points[i])),
            poses[i].rotation.inverse() * turn,
        )
    });
    (places, lever)
}

impl Jolt {
    /// Where the origin of a body is, or of the world.
    fn origin(&self, id: Option<Id>) -> Result<Pose, Error> {
        let Some(id) = id else {
            return Ok(Pose::IDENTITY);
        };
        let body = self.body(id).ok_or(Error::Unknown(id))?;
        Ok(pose(body.transform.translation, body.transform.rotation))
    }

    /// Makes the constraint for a joint as the bodies are now, and has them pass through each
    /// other if they should.
    fn fasten(&mut self, joint: &mut Joined) -> Result<(), Error> {
        let ids = [joint.a, Some(joint.b)];
        let mut bodies = [None; 2];
        let mut frames = [Frame {
            point: [0.0; 3],
            axis: [1.0, 0.0, 0.0],
            normal: [0.0, 1.0, 0.0],
        }; 2];
        for side in 0..2 {
            let place = self.origin(ids[side])? * joint.places[side];
            let mut point = place.translation;
            let mut axis = place.rotation * Vector::X;
            let mut normal = place.rotation * Vector::Y;
            if let Some(id) = ids[side] {
                let body = self.entity(id)?.body().ok_or(Error::Unknown(id))?;
                let state = self.jolt.state(body);
                let into = pose(
                    Vec3::ZERO,
                    foundation::quat::Quat::from_xyzw(state.rotation),
                )
                .rotation
                .inverse();
                point = into * (point - vector(vec3(state.centre)));
                axis = into * axis;
                normal = into * normal;
                bodies[side] = Some(body);
            }
            frames[side] = Frame {
                point: [point.x, point.y, point.z],
                axis: [axis.x, axis.y, axis.z],
                normal: [normal.x, normal.y, normal.z],
            };
        }
        // Limits are given about their middle.
        let middle = joint.middle();
        match joint.spec {
            JointSpec::Hinge { .. } => {
                let [axis, normal] = [frames[0].axis, frames[0].normal].map(|v| vector(vec3(v)));
                let turned = Rotation::from_axis_angle(axis.normalize(), middle) * normal;
                frames[0].normal = [turned.x, turned.y, turned.z];
            }
            JointSpec::Slider { .. } => {
                for (at, along) in frames[0].point.iter_mut().zip(frames[0].axis) {
                    *at += along * middle;
                }
            }
            _ => {}
        }
        let dynamic = ids.into_iter().flatten().any(|id| {
            self.entities
                .get(&id)
                .is_some_and(|e| e.kind == Kind::Dynamic)
        });
        joint.made = None;
        if dynamic && let Some(second) = bodies[1] {
            let made = self
                .jolt
                .add_joint(bodies[0], second, frames, joint.kind())
                .ok_or(Error::Invalid("joint"))?;
            if joint.moves_itself() {
                let weight = self.weight(joint)?;
                self.jolt.set_motor(&made, joint.motor(weight));
            }
            if let Some(muscle) = joint.muscle {
                self.jolt.set_pose(&made, Some(muscle));
            }
            joint.made = Some(made);
        }
        if !joint.collide
            && let Some(a) = joint.a
        {
            joint.passed = self.pass(a, joint.b);
        }
        Ok(())
    }

    /// How hard it is to turn a hinge. `None` for the others.
    fn weight(&self, joint: &Joined) -> Result<Option<f32>, Error> {
        if !matches!(joint.spec, JointSpec::Hinge { .. }) {
            return Ok(None);
        }
        let mut ease = 0.0;
        for (id, place) in [joint.a, Some(joint.b)].into_iter().zip(joint.places) {
            let Some(body) = id.and_then(|id| self.entities.get(&id)?.body()) else {
                continue;
            };
            let frame = self.origin(id)? * place;
            let (point, axis) = (frame.translation, frame.rotation * Vector::X);
            let inertia = self.jolt.inertia(body, point.to_array(), axis.to_array());
            ease += inertia.recip();
        }
        Ok(Some(if ease > 0.0 { ease.recip() } else { 0.0 }))
    }

    /// Takes the constraint of a joint out again.
    fn unfasten(&mut self, joint: &mut Joined) {
        if let Some(made) = joint.made.take() {
            self.jolt.remove_joint(made);
        }
        for (a, b) in joint.passed.drain(..) {
            self.jolt.ignore(a, b, false);
        }
    }

    /// Has every body of `a` pass through every body of `b`.
    fn pass(&mut self, a: Id, b: Id) -> Passed {
        let of = |id| {
            let bodies = self.entities.get(&id).map(|e| e.bodies.iter().flatten());
            bodies.into_iter().flatten().copied().collect::<Vec<_>>()
        };
        let (first, second) = (of(a), of(b));
        let mut passed = Vec::with_capacity(first.len() * second.len());
        for &a in &first {
            for &b in &second {
                self.jolt.ignore(a, b, true);
                passed.push((a, b));
            }
        }
        passed
    }

    pub(crate) fn add_joint(&mut self, a: Id, b: Id, spec: &JointSpec) -> Result<JointId, Error> {
        self.join(&Joining {
            a: Some(a),
            b,
            spec: *spec,
            settings: JointSettings::default(),
            rest: None,
        })
    }

    pub(crate) fn join(&mut self, joining: &Joining) -> Result<JointId, Error> {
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
        let current = [self.origin(*a)?, self.origin(Some(*b))?];
        let poses = match rest {
            Some(rest) => rest.map(|at| pose(at.translation, at.rotation)),
            None => current,
        };
        let (places, lever) = places(spec, &poses, a.is_none());
        let mut joint = Joined {
            a: *a,
            b: *b,
            spec: *spec,
            places,
            lever,
            made: None,
            passed: Vec::new(),
            collide: settings.collide,
            drive: settings.drive,
            muscle: None,
            break_force: settings.break_force.unwrap_or(f32::INFINITY),
            break_torque: settings.break_torque.unwrap_or(f32::INFINITY),
        };
        self.fasten(&mut joint)?;
        let id = self.next_joint;
        self.next_joint += 1;
        self.joints.insert(id, joint);
        self.stir(&a.iter().copied().chain([*b]).collect::<Vec<_>>());
        Ok(JointId(id))
    }

    pub(crate) fn remove_joint(&mut self, joint: JointId) -> Result<(), Error> {
        let mut joint = self.joints.remove(&joint.0).ok_or(Error::UnknownJoint)?;
        self.unfasten(&mut joint);
        self.stir(&joint.a.into_iter().chain([joint.b]).collect::<Vec<_>>());
        Ok(())
    }

    /// Removes the joints of something that goes away, and what it passed through.
    pub(super) fn part(&mut self, id: Id) {
        let held = self.joints.iter().filter(|(_, joint)| joint.holds(id));
        let held: Vec<u64> = held.map(|(joint, _)| *joint).collect();
        for joint in held {
            // It was found just now.
            let _ = self.remove_joint(JointId(joint));
        }
        let through = std::mem::take(&mut self.through);
        for (pair, passed) in through {
            if pair.0 == id || pair.1 == id {
                for (a, b) in passed {
                    self.jolt.ignore(a, b, false);
                }
            } else {
                self.through.push((pair, passed));
            }
        }
    }

    /// Makes the joints of a body again, after the bodies that it is made of changed.
    pub(super) fn refasten(&mut self, id: Id, gone: impl Fn(&mut Self)) {
        let mut held: Vec<(u64, Joined)> = Vec::new();
        let ids: Vec<u64> = self
            .joints
            .iter()
            .filter(|(_, joint)| joint.holds(id))
            .map(|(&n, _)| n)
            .collect();
        for n in ids {
            if let Some(mut joint) = self.joints.remove(&n) {
                self.unfasten(&mut joint);
                held.push((n, joint));
            }
        }
        gone(self);
        for (n, mut joint) in held {
            // What could be fastened before can be again: its bodies are still there.
            let _ = self.fasten(&mut joint);
            self.joints.insert(n, joint);
        }
    }

    /// The joints of a body learn that its centre of mass moved within it.
    pub(super) fn reshaped(&mut self, id: Id, body: BodyId, by: Vec3) {
        for joint in self.joints.values().filter(|joint| joint.holds(id)) {
            if let Some(made) = &joint.made {
                self.jolt.joint_reshaped(made, body, by.to_array());
            }
        }
    }

    pub(crate) fn set_joint_drive(
        &mut self,
        joint: JointId,
        change: Option<&JointDrive>,
    ) -> Result<(), Error> {
        if !change.is_none_or(drive_ok) {
            return Err(Error::Invalid("joint settings"));
        }
        let found = self.joints.get_mut(&joint.0).ok_or(Error::UnknownJoint)?;
        if !found.moves_itself() {
            return Err(Error::Invalid("joint to move by itself"));
        }
        found.drive = change.copied();
        let found = &self.joints[&joint.0];
        let motor = found.motor(self.weight(found)?);
        if let Some(made) = &found.made {
            self.jolt.set_motor(made, motor);
        }
        let ids: Vec<Id> = found.a.into_iter().chain([found.b]).collect();
        self.stir(&ids);
        Ok(())
    }

    pub(crate) fn set_muscle(
        &mut self,
        joint: JointId,
        muscle: Option<&Muscle>,
    ) -> Result<(), Error> {
        if !muscle.is_none_or(muscle_ok) {
            return Err(Error::Invalid("muscle"));
        }
        let found = self.joints.get_mut(&joint.0).ok_or(Error::UnknownJoint)?;
        if !found.turns() {
            return Err(Error::Invalid("joint to have muscles"));
        }
        let new = muscle.map(|muscle| found.flex(muscle));
        let changed = match (found.muscle, new) {
            (None, None) => false,
            (Some(old), Some(new)) => {
                let [a, b] = [old.turn, new.turn].map(foundation::quat::Quat::from_xyzw);
                a.angular_distance(b) > TWITCH
                    || (old.angle - new.angle).abs() > TWITCH
                    || (old.stiffness, old.damping, old.torque)
                        != (new.stiffness, new.damping, new.torque)
            }
            _ => true,
        };
        // What sleeps would wake up for nothing.
        if !changed {
            return Ok(());
        }
        found.muscle = new;
        if let Some(made) = &found.made {
            self.jolt.set_pose(made, new);
        }
        let ids: Vec<Id> = found.a.into_iter().chain([found.b]).collect();
        self.stir(&ids);
        Ok(())
    }

    pub(crate) fn joint(&self, joint: JointId) -> Option<JointState> {
        let joint = self.joints.get(&joint.0)?;
        let first = self.origin(joint.a).ok()? * joint.places[0];
        let second = self.origin(Some(joint.b)).ok()? * joint.places[1];
        let way = first.inverse_transform_point(second.translation);
        let position = match joint.spec {
            JointSpec::Hinge { .. } => {
                let turn = first.rotation.inverse() * second.rotation;
                let angle = 2.0 * (turn.x * turn.w.signum()).atan2(turn.w.abs());
                // A hinge that may go past a half turn is measured from the middle of its limits.
                let middle = joint.middle();
                middle + (angle - middle + PI).rem_euclid(TAU) - PI
            }
            JointSpec::Slider { .. } => way.x,
            JointSpec::Rope { .. } | JointSpec::Spring { .. } => way.length(),
            _ => 0.0,
        };
        let (force, torque) = self.held(joint);
        Some(JointState {
            position,
            force,
            torque,
        })
    }

    /// Newtons and newton metres that a joint held in the last step.
    fn held(&self, joint: &Joined) -> (f32, f32) {
        joint.made.as_ref().map_or((0.0, 0.0), |made| {
            let [push, twist] = self.jolt.held(made).map(|part| vector(vec3(part)));
            let turned = self.origin(joint.a).map_or(Pose::IDENTITY, |at| at);
            let lever = turned.rotation * joint.lever;
            (
                push.length() / self.dt,
                (twist + lever.cross(push)).length() / self.dt,
            )
        })
    }

    /// Takes the joints out that held more than they can.
    pub(super) fn break_joints(&mut self) {
        self.broken_joints.clear();
        for (&id, joint) in &self.joints {
            if joint.break_force.is_infinite() && joint.break_torque.is_infinite() {
                continue;
            }
            let (force, torque) = self.held(joint);
            if force > joint.break_force || torque > joint.break_torque {
                self.broken_joints.push(BrokenJoint {
                    joint: JointId(id),
                    force,
                    torque,
                });
            }
        }
        for at in 0..self.broken_joints.len() {
            // It was found just now.
            let _ = self.remove_joint(self.broken_joints[at].joint);
        }
    }

    pub(crate) fn broken_joints(&self) -> &[BrokenJoint] {
        &self.broken_joints
    }

    pub(crate) fn add_ragdoll(&mut self, ragdoll: &RagdollSpec) -> Result<Vec<JointId>, Error> {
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
            joints.push(self.join(joining)?);
        }
        for (a, b) in &ragdoll.through {
            self.let_through(*a, *b)?;
        }
        Ok(joints)
    }

    pub(crate) fn let_through(&mut self, a: Id, b: Id) -> Result<(), Error> {
        for id in [a, b] {
            self.entity(id)?;
        }
        if a == b {
            return Err(Error::Invalid("joint between a body and itself"));
        }
        let passed = self.pass(a, b);
        self.through.push(((a, b), passed));
        Ok(())
    }
}
