//! Joints and ragdolls.

use crate::load::{held, inertia};
use crate::shape::{finite, pose, vector};
use crate::types::{
    BrokenJoint, Error, Id, Joining, JointDrive, JointId, JointSettings, JointSpec, JointState,
    RagdollSpec,
};
use crate::world::World;
use foundation::vec::Vec3;
use rapier3d::prelude::*;
use std::f32::consts::TAU;

/// How firmly a motor keeps its speed as long as its force allows it.
const FIRM: f32 = 1.0e5;

pub(crate) struct Joint {
    handle: ImpulseJointHandle,
    a: Option<Id>,
    b: Id,
    /// A body without a shape that stands for the world.
    world: Option<RigidBodyHandle>,
    /// What can move by itself, and what `JointState::position` is about.
    free: Option<JointAxis>,
    break_force: f32,
    break_torque: f32,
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

/// Stiffness and damping per kilogram.
fn per_mass(hertz: f32, damping: f32) -> (f32, f32) {
    let rate = TAU * hertz;
    (rate * rate, 2.0 * damping * rate)
}

/// `weight` is how hard the joint is to turn, for hinges.
fn drive(
    joint: &mut GenericJoint,
    axis: JointAxis,
    drive: Option<&JointDrive>,
    weight: Option<f32>,
) {
    joint.motor_axes = JointAxesMask::empty();
    match drive {
        None => {}
        Some(&JointDrive::Motor { speed, force }) => {
            joint.set_motor(axis, 0.0, speed, 0.0, FIRM);
            joint.set_motor_max_force(axis, force);
            joint.set_motor_model(axis, MotorModel::AccelerationBased);
        }
        Some(&JointDrive::Spring {
            target,
            hertz,
            damping,
            force,
        }) => {
            let (stiffness, damping) = per_mass(hertz, damping);
            // Left to itself Rapier takes a door for one that hangs in its middle.
            let (model, weight) = match weight {
                Some(weight) => (MotorModel::ForceBased, weight),
                None => (MotorModel::AccelerationBased, 1.0),
            };
            joint.set_motor(axis, target, 0.0, stiffness * weight, damping * weight);
            joint.set_motor_model(axis, model);
            joint.set_motor_max_force(axis, force.unwrap_or(f32::MAX));
        }
    }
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

/// Builds the joint as seen by bodies standing at `a` and `b`.
fn build(spec: &JointSpec, a: &Pose, b: &Pose) -> GenericJoint {
    // The same world frame, expressed in each body.
    let local = |body: &Pose, anchor: Vec3, turn: Rotation| {
        Pose::from_parts(
            body.inverse_transform_point(vector(anchor)),
            body.rotation.inverse() * turn,
        )
    };
    let along = |axis: Vec3| Rotation::from_rotation_arc(Vector::X, vector(axis).normalize());
    let framed = |mask, anchor, turn| {
        GenericJointBuilder::new(mask)
            .local_frame1(local(a, anchor, turn))
            .local_frame2(local(b, anchor, turn))
    };
    let mut joint: GenericJoint = match *spec {
        JointSpec::Fixed { anchor } => {
            framed(JointAxesMask::LOCKED_FIXED_AXES, anchor, Rotation::IDENTITY).build()
        }
        JointSpec::Ball { anchor } => framed(
            JointAxesMask::LOCKED_SPHERICAL_AXES,
            anchor,
            Rotation::IDENTITY,
        )
        .build(),
        // Swing is limited separately about the two axes across the bone,
        // which makes a rounded-square cone.
        JointSpec::SwingTwist {
            anchor,
            axis,
            swing,
            twist,
        } => framed(JointAxesMask::LOCKED_SPHERICAL_AXES, anchor, along(axis))
            .limits(JointAxis::AngX, twist)
            .limits(JointAxis::AngY, [-swing, swing])
            .limits(JointAxis::AngZ, [-swing, swing])
            .build(),
        JointSpec::Hinge {
            anchor,
            axis,
            limits,
        } => {
            let mut joint = framed(JointAxesMask::LOCKED_REVOLUTE_AXES, anchor, along(axis));
            if let Some(limits) = limits {
                joint = joint.limits(JointAxis::AngX, limits);
            }
            joint.build()
        }
        JointSpec::Slider {
            anchor,
            axis,
            limits,
        } => {
            let mut joint = framed(JointAxesMask::LOCKED_PRISMATIC_AXES, anchor, along(axis));
            if let Some(limits) = limits {
                joint = joint.limits(JointAxis::LinX, limits);
            }
            joint.build()
        }
        JointSpec::Rope {
            anchor_a,
            anchor_b,
            length,
        } => RopeJointBuilder::new(length)
            .local_anchor1(a.inverse_transform_point(vector(anchor_a)))
            .local_anchor2(b.inverse_transform_point(vector(anchor_b)))
            .build()
            .into(),
        JointSpec::Spring {
            anchor_a,
            anchor_b,
            length,
            hertz,
            damping,
        } => {
            let (stiffness, damping) = per_mass(hertz, damping);
            let mut joint: GenericJoint = SpringJointBuilder::new(length, stiffness, damping)
                .local_anchor1(a.inverse_transform_point(vector(anchor_a)))
                .local_anchor2(b.inverse_transform_point(vector(anchor_b)))
                .build()
                .into();
            joint.set_motor_model(JointAxis::LinX, MotorModel::AccelerationBased);
            joint
        }
    };
    joint.set_contacts_enabled(false);
    joint
}

/// What can move along or about the first axis of a joint.
fn free(spec: &JointSpec) -> Option<JointAxis> {
    match spec {
        JointSpec::Hinge { .. } => Some(JointAxis::AngX),
        JointSpec::Slider { .. } | JointSpec::Rope { .. } | JointSpec::Spring { .. } => {
            Some(JointAxis::LinX)
        }
        JointSpec::Fixed { .. } | JointSpec::Ball { .. } | JointSpec::SwingTwist { .. } => None,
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
        let find = |id: Id| {
            let body = self.entities.get(&id).ok_or(Error::Unknown(id))?.body;
            let place = self.rapier.bodies.get(body).ok_or(Error::Unknown(id))?;
            Ok((body, *place.position()))
        };
        let first = a.map(find).transpose()?;
        let (second, second_pose) = find(*b)?;
        let first_pose = first.map_or(Pose::IDENTITY, |(_, pose)| pose);
        let poses = match rest {
            Some(rest) => rest.map(|at| pose(at.translation, at.rotation)),
            None => [first_pose, second_pose],
        };
        let mut data = build(spec, &poses[0], &poses[1]);
        data.set_contacts_enabled(settings.collide);
        let free = free(spec);
        let world = first
            .is_none()
            .then(|| self.rapier.insert_body(RigidBodyBuilder::fixed()));
        let Some(first) = first.map(|(body, _)| body).or(world) else {
            return Err(Error::Invalid("joint"));
        };
        if let (Some(axis), Some(settings)) = (free, &settings.drive) {
            let weight = self.weight(&data, first, second);
            drive(&mut data, axis, Some(settings), weight);
        }
        let handle = self.rapier.insert_impulse_joint(first, second, data);
        let id = self.next_joint;
        self.next_joint += 1;
        let joint = Joint {
            handle,
            a: *a,
            b: *b,
            world,
            free,
            break_force: settings.break_force.unwrap_or(f32::INFINITY),
            break_torque: settings.break_torque.unwrap_or(f32::INFINITY),
        };
        self.joints.insert(id, joint);
        Ok(JointId(id))
    }

    pub fn remove_joint(&mut self, joint: JointId) -> Result<(), Error> {
        let joint = self.joints.remove(&joint.0).ok_or(Error::UnknownJoint)?;
        self.rapier.remove_impulse_joint(joint.handle);
        if let Some(world) = joint.world {
            self.rapier.remove_body(world);
        }
        for id in joint.a.into_iter().chain([joint.b]) {
            if let Some(entity) = self.entities.get(&id) {
                self.rapier.wake_up(entity.body, true);
            }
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
        let joint = self.joints.get(&joint.0).ok_or(Error::UnknownJoint)?;
        let found = self.rapier.impulse_joints.get(joint.handle);
        let found = found.ok_or(Error::UnknownJoint)?;
        let moves = [
            JointAxesMask::LOCKED_REVOLUTE_AXES,
            JointAxesMask::LOCKED_PRISMATIC_AXES,
        ];
        let Some(axis) = joint
            .free
            .filter(|_| moves.contains(&found.data.locked_axes))
        else {
            return Err(Error::Invalid("joint to move by itself"));
        };
        let weight = self.weight(&found.data, found.body1(), found.body2());
        if let Some(found) = self.rapier.impulse_joints.get_mut(joint.handle, true) {
            drive(&mut found.data, axis, change, weight);
        }
        for id in joint.a.into_iter().chain([joint.b]) {
            if let Some(entity) = self.entities.get(&id) {
                self.rapier.wake_up(entity.body, true);
            }
        }
        Ok(())
    }

    pub fn joint(&self, joint: JointId) -> Option<JointState> {
        let joint = self.joints.get(&joint.0)?;
        let found = self.rapier.impulse_joints.get(joint.handle)?;
        let place = |body| self.rapier.bodies.get(body).map(|body| *body.position());
        let first = place(found.body1())? * found.data.local_frame1;
        let second = place(found.body2())? * found.data.local_frame2;
        let way = first.inverse_transform_point(second.translation);
        let position = match joint.free {
            Some(JointAxis::AngX) => {
                let turn = first.rotation.inverse() * second.rotation;
                2.0 * (turn.x * turn.w.signum()).atan2(turn.w.abs())
            }
            Some(_) if found.data.locked_axes.is_empty() => way.length(),
            Some(_) => way.x,
            None => 0.0,
        };
        let (force, torque) = self.load(found);
        Some(JointState {
            position,
            force,
            torque,
        })
    }

    /// How hard it is to turn a hinge. `None` for the others.
    fn weight(
        &self,
        joint: &GenericJoint,
        first: RigidBodyHandle,
        second: RigidBodyHandle,
    ) -> Option<f32> {
        if joint.locked_axes != JointAxesMask::LOCKED_REVOLUTE_AXES {
            return None;
        }
        let ease = |body, frame: Pose| {
            let body = self.rapier.bodies.get(body)?;
            let frame = *body.position() * frame;
            let axis = frame.rotation * Vector::X;
            Some(inertia(body, frame.translation, axis).recip())
        };
        let ease = ease(first, joint.local_frame1)? + ease(second, joint.local_frame2)?;
        Some(if ease > 0.0 { ease.recip() } else { 0.0 })
    }

    /// Newtons and newton metres that a joint held in the last step.
    fn load(&self, joint: &ImpulseJoint) -> (f32, f32) {
        let body = |body| self.rapier.bodies.get(body);
        let (Some(first), Some(second)) = (body(joint.body1()), body(joint.body2())) else {
            return (0.0, 0.0);
        };
        // Rapier keeps what the last of its substeps needed.
        let parameters = &self.rapier.integration_parameters;
        let rate = parameters.num_solver_iterations as f32 / parameters.dt;
        let [force, torque] = held(joint, first, second).map(|part| part.length() * rate);
        (force, torque)
    }

    /// Takes the joints out that held more than they can.
    pub(crate) fn break_joints(&mut self) {
        self.broken_joints.clear();
        for (&id, joint) in &self.joints {
            if joint.break_force.is_infinite() && joint.break_torque.is_infinite() {
                continue;
            }
            let Some(found) = self.rapier.impulse_joints.get(joint.handle) else {
                continue;
            };
            let (force, torque) = self.load(found);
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
            joints.push(self.join(joining)?);
        }
        for (a, b) in &ragdoll.through {
            self.let_through(*a, *b)?;
        }
        Ok(joints)
    }

    /// Two bodies do not collide with each other from now on, for as long as both exist.
    pub fn let_through(&mut self, a: Id, b: Id) -> Result<(), Error> {
        let body = |id: Id| Ok(self.entities.get(&id).ok_or(Error::Unknown(id))?.body);
        let (first, second) = (body(a)?, body(b)?);
        if a == b {
            return Err(Error::Invalid("joint between a body and itself"));
        }
        // It holds nothing.
        let mut data = GenericJoint::default();
        data.set_contacts_enabled(false);
        self.rapier.insert_impulse_joint(first, second, data);
        Ok(())
    }
}
