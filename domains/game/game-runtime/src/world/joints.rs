//! The joints of a level: hinges, lifts, ropes and all else that holds two things together.
//!
//! [`Joints`] knows what is to be joined, by the entity that says so. A joint exists in physics as
//! long as both ends do. When one of them is loaded later, breaks or becomes another kind of body,
//! it is made anew before the next step, always for the places things had when it was at rest.

use std::collections::{BTreeMap, BTreeSet};

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{Joining, JointDrive, JointId, JointSettings, JointSpec, World as Physics};
use game_script::space::place;
use game_script::{
    EntityId, GameHost as _, JointBreak, JointHost, JointReport, LogLevel, Pedals, VehicleReport,
    WheelReport,
};
use live_link::level_document::{Body, Drive, Guide, Joint, JointKind};

use super::bodies::Bodies;
use super::state::World;

/// Where things were when a joint was at rest: the entity that it belongs to, what it holds and
/// what that is fastened to.
pub type Rest = [Transform; 3];

/// A joint that is not as the level has it.
#[derive(Clone, Debug, PartialEq)]
pub enum KeptJoint {
    /// It broke, or a script took it away.
    Gone,
    Other(Box<(Joint, Option<Rest>)>),
}

#[derive(Debug)]
struct Held {
    joint: Joint,
    /// For joints that scripts made. Those of the level are at rest where the level has things.
    rest: Option<Rest>,
    /// A script made or changed it.
    changed: bool,
    made: Option<JointId>,
}

impl Held {
    fn holds(&self, owner: EntityId) -> EntityId {
        self.joint.of.unwrap_or(owner)
    }
}

#[derive(Debug, Default)]
pub struct Joints {
    all: BTreeMap<EntityId, Held>,
    /// The joints that have to do with an entity, by the entity they belong to.
    ends: BTreeMap<EntityId, BTreeSet<EntityId>>,
    /// To make before the next step.
    waiting: BTreeSet<EntityId>,
    /// What gave way in the last step, with newtons and newton metres.
    snapped: Vec<(EntityId, f32, f32)>,
}

impl Joints {
    fn put(&mut self, owner: EntityId, held: Held, physics: &mut Physics) {
        self.take(owner, physics);
        let ends = held.joint.links().chain([owner]);
        for end in ends {
            self.ends.entry(end).or_default().insert(owner);
        }
        self.waiting.insert(owner);
        self.all.insert(owner, held);
    }

    fn take(&mut self, owner: EntityId, physics: &mut Physics) -> Option<Held> {
        let held = self.all.remove(&owner)?;
        self.waiting.remove(&owner);
        for end in held.joint.links().chain([owner]) {
            if let Some(owners) = self.ends.get_mut(&end) {
                owners.remove(&owner);
                if owners.is_empty() {
                    self.ends.remove(&end);
                }
            }
        }
        if let Some(joint) = held.made {
            // Physics may have dropped it with one of its bodies.
            let _ = physics.remove_joint(joint);
        }
        Some(held)
    }

    /// Whether a joint has to do with an entity.
    pub fn hold(&self, id: EntityId) -> bool {
        self.ends.contains_key(&id)
    }

    /// The body of an entity came, went or is another one now.
    pub fn touched(&mut self, id: EntityId) {
        if let Some(owners) = self.ends.get(&id) {
            self.waiting.extend(owners);
        }
    }

    /// Looks for joints that gave way in the last step. `broke` are entities that came apart.
    pub fn after_step(&mut self, physics: &Physics, broke: impl Iterator<Item = EntityId>) {
        let given: BTreeMap<JointId, _> = (physics.broken_joints().iter())
            .map(|broken| (broken.joint, (broken.force, broken.torque)))
            .collect();
        if !given.is_empty() {
            let all = self.all.iter();
            self.snapped.extend(all.filter_map(|(owner, held)| {
                let (force, torque) = *given.get(&held.made?)?;
                Some((*owner, force, torque))
            }));
        }
        for id in broke {
            for owner in self.ends.get(&id).into_iter().flatten() {
                let made = self.all.get(owner).and_then(|held| held.made);
                let lost = made.is_some_and(|made| physics.joint(made).is_none());
                if lost && !self.snapped.iter().any(|(other, ..)| other == owner) {
                    self.snapped.push((*owner, 0.0, 0.0));
                }
            }
        }
    }
}

/// Degrees become radians.
fn drive_of(drive: &Drive, unit: f32) -> JointDrive {
    match *drive {
        Drive::Motor { speed, force } => JointDrive::Motor {
            speed: speed * unit,
            force,
        },
        Drive::Spring {
            target,
            hertz,
            damping,
            force,
        } => JointDrive::Spring {
            target: target * unit,
            hertz,
            damping,
            force,
        },
    }
}

/// One of its own, in radians or metres.
fn unit_of(kind: &JointKind) -> f32 {
    match kind {
        JointKind::Hinge(_) => 1.0_f32.to_radians(),
        _ => 1.0,
    }
}

fn plan(joint: &Joint, rest: &Rest, held: EntityId, to: Option<EntityId>) -> Joining {
    let own = rest[0];
    let anchor = own.transform_point(Vec3::from_array(joint.at));
    let turned = |axis: [f32; 3]| own.rotation.rotate_vec(Vec3::from_array(axis));
    let far = |end: [f32; 3], length: Option<f32>| {
        let end = own.transform_point(Vec3::from_array(end));
        (end, length.unwrap_or_else(|| (end - anchor).length()))
    };
    let unit = unit_of(&joint.kind);
    let limits = |guide: &Guide| guide.limits.map(|limits| limits.map(|limit| limit * unit));
    let mut settings = JointSettings {
        drive: None,
        break_force: joint.break_force,
        break_torque: joint.break_torque,
        collide: joint.touch,
    };
    let spec = match &joint.kind {
        JointKind::Fixed => JointSpec::Fixed { anchor },
        JointKind::Ball(None) => JointSpec::Ball { anchor },
        JointKind::Ball(Some(ball)) => JointSpec::SwingTwist {
            anchor,
            axis: turned(ball.axis),
            swing: ball.swing.to_radians(),
            twist: ball.twist.map(f32::to_radians),
        },
        JointKind::Hinge(guide) => {
            settings.drive = guide.drive.map(|drive| drive_of(&drive, unit));
            JointSpec::Hinge {
                anchor,
                axis: turned(guide.axis),
                limits: limits(guide),
            }
        }
        JointKind::Slider(guide) => {
            settings.drive = guide.drive.map(|drive| drive_of(&drive, unit));
            JointSpec::Slider {
                anchor,
                axis: turned(guide.axis),
                limits: limits(guide),
            }
        }
        // The far end comes first, because angles and ways are those of what is held.
        JointKind::Rope { end, length } => {
            let (end, length) = far(*end, *length);
            JointSpec::Rope {
                anchor_a: end,
                anchor_b: anchor,
                length: length.max(0.001),
            }
        }
        JointKind::Spring {
            end,
            length,
            hertz,
            damping,
        } => {
            let (end, length) = far(*end, *length);
            JointSpec::Spring {
                anchor_a: end,
                anchor_b: anchor,
                length,
                hertz: *hertz,
                damping: *damping,
            }
        }
    };
    Joining {
        a: to,
        b: held,
        spec,
        settings,
        rest: Some([rest[2], rest[1]]),
    }
}

impl World {
    /// Starts the joint of a new entity. What it is fastened to may come later.
    pub(super) fn add_joint(&mut self, id: EntityId, joint: Joint) {
        let held = Held {
            joint,
            rest: None,
            changed: false,
            made: None,
        };
        self.bodies.joints.put(id, held, &mut self.bodies.physics);
    }

    pub(super) fn remove_joint(&mut self, id: EntityId) {
        self.bodies.joints.take(id, &mut self.bodies.physics);
    }

    /// Makes the joints that wait for it.
    pub(super) fn mend_joints(&mut self) {
        for owner in std::mem::take(&mut self.bodies.joints.waiting) {
            let Bodies {
                joints, physics, ..
            } = &mut self.bodies;
            let Some(held) = joints.all.get_mut(&owner) else {
                continue;
            };
            let before = held.made.take();
            if let Some(joint) = before {
                // Physics may have dropped it with one of its bodies.
                let _ = physics.remove_joint(joint);
            }
            match self.make_joint(owner) {
                Ok(made) => {
                    if let Some(held) = self.bodies.joints.all.get_mut(&owner) {
                        held.made = made;
                    }
                }
                // It held until one of the two went, which is no mistake.
                Err(_) if before.is_some() => self.remove_joint(owner),
                Err(why) => {
                    let name = self.entities.get(owner).map(|entity| entity.name.clone());
                    let name = name.unwrap_or_default();
                    self.log(
                        LogLevel::Error,
                        &format!("the joint of entity {owner} `{name}` holds nothing: {why}"),
                    );
                    self.remove_joint(owner);
                }
            }
        }
    }

    /// `None` for a joint that somebody else makes, or that waits for what it holds.
    fn make_joint(&mut self, owner: EntityId) -> Result<Option<JointId>, String> {
        let Some(held) = self.bodies.joints.all.get(&owner) else {
            return Ok(None);
        };
        let (of, to) = (held.holds(owner), held.joint.to);
        if !self.moves_here(of) || (self.entities.get(of).is_none() && self.sleeps(of)) {
            return Ok(None);
        }
        if to == Some(of) {
            return Err("it is fastened to itself".to_owned());
        }
        let solid = |id: EntityId| {
            let name = || self.entities.get(id).map_or("", |entity| &entity.name);
            match self.bodies.kind(id) {
                None if self.entities.get(id).is_none() => {
                    Err(format!("entity {id} does not exist any more"))
                }
                None | Some(Body::Sensor) => Err(format!("`{}` has no solid collider", name())),
                Some(_) if self.bodies.is_broken(id) => Err(format!("`{}` is broken", name())),
                Some(_) if self.is_limp(id) => Err(format!("`{}` is limp", name())),
                Some(body) => Ok(body),
            }
        };
        let body = solid(of)?;
        // Until the other thing is there, the world holds in its place.
        let to = to.filter(|to| self.entities.get(*to).is_some() || !self.sleeps(*to));
        let other = to.map(solid).transpose()?;
        let falls = |body: &Body| matches!(body, Body::Dynamic { .. });
        if !falls(&body) && !other.as_ref().is_some_and(falls) {
            return Err("one of the two has to be dynamic".to_owned());
        }
        let rest = match held.rest {
            Some(rest) => rest,
            None => {
                let rest = |id| self.at_start(id);
                [rest(owner), rest(of), to.map_or(Transform::IDENTITY, rest)]
            }
        };
        // Physics keeps characters upright and does not turn them.
        let stands = |at: Transform, body: Option<&Body>| match body {
            Some(Body::Character { .. }) => Transform {
                rotation: Quat::IDENTITY,
                ..at
            },
            _ => at,
        };
        let last = if to.is_some() {
            stands(rest[2], other.as_ref())
        } else {
            Transform::IDENTITY
        };
        let rest = [rest[0], stands(rest[1], Some(&body)), last];
        let joining = plan(&held.joint, &rest, of, to);
        let made = self.bodies.physics.join(&joining);
        made.map(Some).map_err(|e| e.to_string())
    }

    /// Where the level or prefab has an entity.
    fn at_start(&self, id: EntityId) -> Transform {
        let above = |id: &EntityId| self.entities.get(*id).and_then(|entity| entity.parent);
        let way: Vec<EntityId> = std::iter::successors(Some(id), above).collect();
        let starts = way.iter().rev().filter_map(|id| self.entities.get(*id));
        let starts = starts.map(|entity| entity.start());
        starts.reduce(place).unwrap_or(Transform::IDENTITY)
    }

    /// Lets go of what gave way in the last step, and keeps it for scripts.
    pub(super) fn part_joints(&mut self) {
        for (owner, force, torque) in std::mem::take(&mut self.bodies.joints.snapped) {
            let Some(held) = self.bodies.joints.all.get(&owner) else {
                continue;
            };
            let of = held.holds(owner);
            self.remove_joint(owner);
            let event = JointBreak {
                joint: owner,
                force,
                torque,
            };
            let told = [Some(owner), Some(of).filter(|of| *of != owner)];
            self.joint_breaks
                .extend(told.into_iter().flatten().map(|id| (id, event)));
        }
    }

    /// The joint of an entity, if it is not as the level has it.
    pub(super) fn kept_joint(&self, id: EntityId) -> Option<KeptJoint> {
        match self.bodies.joints.all.get(&id) {
            Some(held) if held.changed => {
                Some(KeptJoint::Other(Box::new((held.joint.clone(), held.rest))))
            }
            Some(_) => None,
            None => {
                let had = self.entities.get(id)?.components.joint.is_some();
                had.then_some(KeptJoint::Gone)
            }
        }
    }

    pub(super) fn restore_joint(&mut self, id: EntityId, kept: &KeptJoint) {
        self.remove_joint(id);
        if let KeptJoint::Other(made) = kept {
            let (joint, rest) = &**made;
            let held = Held {
                joint: joint.clone(),
                rest: *rest,
                changed: true,
                made: None,
            };
            self.bodies.joints.put(id, held, &mut self.bodies.physics);
        }
    }
}

impl JointHost for World {
    fn join(&mut self, entity: EntityId, joint: Joint) -> Result<(), String> {
        let at = |id: EntityId| {
            let found = self.known(id)?;
            if self.bodies.kind(id).is_none() {
                return Err(format!("`{}` has no collider to hold", found.name));
            }
            Ok(found.world())
        };
        let own = self.known(entity)?.world();
        let held = at(joint.of.unwrap_or(entity))?;
        let to = joint.to.map_or(Ok(Transform::IDENTITY), at)?;
        let held = Held {
            joint,
            rest: Some([own, held, to]),
            changed: true,
            made: None,
        };
        (self.bodies.joints).put(entity, held, &mut self.bodies.physics);
        Ok(())
    }

    fn unjoin(&mut self, entity: EntityId) {
        self.remove_joint(entity);
    }

    fn set_drive(&mut self, entity: EntityId, drive: Option<Drive>) -> Result<(), String> {
        let name = self.known(entity)?.name.clone();
        let Bodies {
            joints, physics, ..
        } = &mut self.bodies;
        let Some(held) = joints.all.get_mut(&entity) else {
            // It may have broken a moment ago.
            return Ok(());
        };
        let mut joint = held.joint.clone();
        let (JointKind::Hinge(guide) | JointKind::Slider(guide)) = &mut joint.kind else {
            return Err(format!(
                "the joint of `{name}` cannot move by itself; only a hinge or a slider can"
            ));
        };
        guide.drive = drive;
        joint
            .check(&format!("`{name}`"))
            .map_err(|e| e.to_string())?;
        if let Some(made) = held.made {
            let unit = unit_of(&joint.kind);
            let drive = drive.map(|drive| drive_of(&drive, unit));
            let changed = physics.set_joint_drive(made, drive.as_ref());
            changed.map_err(|e| e.to_string())?;
        }
        held.changed |= held.joint != joint;
        held.joint = joint;
        Ok(())
    }

    fn joint(&self, entity: EntityId) -> Option<JointReport> {
        let held = self.bodies.joints.all.get(&entity)?;
        // Before its first step it is at rest.
        let state = held.made.and_then(|made| self.bodies.physics.joint(made));
        Some(JointReport {
            position: state.map_or(0.0, |state| state.position) / unit_of(&held.joint.kind),
            force: state.map_or(0.0, |state| state.force),
            drive: match &held.joint.kind {
                JointKind::Hinge(guide) | JointKind::Slider(guide) => guide.drive,
                _ => None,
            },
        })
    }

    fn take_joint_breaks(&mut self) -> Vec<(EntityId, JointBreak)> {
        std::mem::take(&mut self.joint_breaks)
    }

    fn drive(&mut self, entity: EntityId, pedals: Pedals) -> Result<(), String> {
        self.steer_vehicle(entity, pedals)
    }

    fn vehicle(&self, entity: EntityId) -> Option<VehicleReport> {
        self.vehicle_report(entity)
    }

    fn wheels(&self, entity: EntityId) -> Option<Vec<WheelReport>> {
        self.wheel_reports(entity)
    }
}
