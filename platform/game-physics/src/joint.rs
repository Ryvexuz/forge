//! Joints and ragdolls.

use crate::shape::{finite, vector};
use crate::types::{Error, Id, JointId, JointSpec, RagdollSpec};
use crate::world::World;
use foundation::vec::Vec3;
use rapier3d::prelude::*;

pub(crate) struct Joint {
    handle: ImpulseJointHandle,
    pub(crate) a: Id,
    pub(crate) b: Id,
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
        } => finite(anchor) && axis_ok(axis) && limits.is_none_or(range),
        JointSpec::Rope {
            anchor_a,
            anchor_b,
            length,
        } => finite(anchor_a) && finite(anchor_b) && length.is_finite() && length > 0.0,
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
        JointSpec::Rope {
            anchor_a,
            anchor_b,
            length,
        } => RopeJointBuilder::new(length)
            .local_anchor1(a.inverse_transform_point(vector(anchor_a)))
            .local_anchor2(b.inverse_transform_point(vector(anchor_b)))
            .build()
            .into(),
    };
    joint.set_contacts_enabled(false);
    joint
}

impl World {
    /// Joins two bodies as they stand now.
    pub fn add_joint(&mut self, a: Id, b: Id, spec: &JointSpec) -> Result<JointId, Error> {
        check(spec)?;
        if a == b {
            return Err(Error::Invalid("joint between a body and itself"));
        }
        let first = self.entities.get(&a).ok_or(Error::Unknown(a))?.body;
        let second = self.entities.get(&b).ok_or(Error::Unknown(b))?.body;
        let pose_of = |handle| self.rapier.bodies.get(handle).map(|body| *body.position());
        let (Some(first_pose), Some(second_pose)) = (pose_of(first), pose_of(second)) else {
            return Err(Error::Unknown(a));
        };
        let handle =
            self.rapier
                .insert_impulse_joint(first, second, build(spec, &first_pose, &second_pose));
        let id = self.next_joint;
        self.next_joint += 1;
        self.joints.insert(id, Joint { handle, a, b });
        Ok(JointId(id))
    }

    pub fn remove_joint(&mut self, joint: JointId) -> Result<(), Error> {
        let joint = self.joints.remove(&joint.0).ok_or(Error::UnknownJoint)?;
        self.rapier.remove_impulse_joint(joint.handle);
        Ok(())
    }

    /// Adds every bone and joint of a ragdoll, or nothing if one is refused.
    pub fn add_ragdoll(&mut self, ragdoll: &RagdollSpec) -> Result<Vec<JointId>, Error> {
        let mut added = Vec::new();
        let mut result = Ok(Vec::new());
        for (id, bone) in &ragdoll.bones {
            if let Err(error) = self.add(*id, bone) {
                result = Err(error);
                break;
            }
            added.push(*id);
        }
        if let Ok(joints) = &mut result {
            for (a, b, spec) in &ragdoll.joints {
                let joined = if added.contains(a) && added.contains(b) {
                    self.add_joint(*a, *b, spec)
                } else {
                    Err(Error::Invalid("ragdoll joint between other bodies"))
                };
                match joined {
                    Ok(joint) => joints.push(joint),
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
        }
        if result.is_err() {
            for id in added {
                self.remove(id)?;
            }
        }
        result
    }
}
