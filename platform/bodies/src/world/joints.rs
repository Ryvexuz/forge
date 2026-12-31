//! Joints: adding, removing and changing them, and those that break.

use super::*;
use crate::graph::List;
use crate::joint::{Joint, JointError, JointKind};
use crate::math::some;
use crate::step::Step;
use crate::tuning::{CLOSING_TIME, SLOP};

/// Names a joint for as long as it exists. An old one never names a newer joint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JointId {
    index: u32,
    generation: u32,
}

/// A joint to be added.
#[derive(Debug, Clone, PartialEq)]
pub struct NewJoint {
    /// `None` is the world itself.
    pub a: Option<BodyId>,
    pub b: BodyId,
    /// Where it sits in each of the two. See [`Joint`] for its axes.
    pub frames: [Pose; 2],
    pub kind: JointKind,
    /// Whether the two bodies collide with each other.
    pub collide: bool,
    /// The newtons that pull it apart, and the newton metres that twist it apart. Infinite for never.
    pub break_force: f32,
    pub break_torque: f32,
    /// How often it swings in a second and how quickly it calms down, if it is not to be as stiff as
    /// it can.
    pub softness: Option<(f32, f32)>,
    pub user: u64,
}

impl NewJoint {
    pub fn new(a: Option<BodyId>, b: BodyId, frames: [Pose; 2], kind: JointKind) -> Self {
        Self {
            a,
            b,
            frames,
            kind,
            collide: false,
            break_force: f32::INFINITY,
            break_torque: f32::INFINITY,
            softness: None,
            user: 0,
        }
    }
}

impl From<JointError> for Error {
    fn from(error: JointError) -> Self {
        Self::Joint(error)
    }
}

impl World {
    /// Holds two bodies together from now on, and wakes them.
    pub fn add_joint(&mut self, new: &NewJoint) -> Result<JointId, Error> {
        let a = new.a.map_or(Ok(NONE), |a| self.find_body(a))?;
        let bodies = [a, self.find_body(new.b)?];
        need(
            bodies.iter().any(|&b| self.is_pushed(b)),
            "joint of two that cannot be pushed",
        )?;
        let limits = [new.break_force, new.break_torque];
        need(
            limits.iter().all(|&l| l >= 0.0),
            "force that breaks a joint",
        )?;
        let soft = |(hertz, damping)| some(hertz) && some(damping);
        need(new.softness.is_none_or(soft), "softness of a joint")?;
        let mut joint = Joint::new(bodies, new.frames, new.kind.clone())?;
        joint.collide = new.collide;
        (joint.break_force, joint.break_torque) = (new.break_force, new.break_torque);
        joint.softness = new.softness;
        joint.user = new.user;
        joint.torn = true;
        let old = self.free_joints.last();
        joint.generation = old.map_or(1, |&i| self.joints[i as usize].generation + 1);
        for (side, body) in bodies.into_iter().enumerate() {
            if let Some(body) = self.bodies.get(body as usize) {
                joint.in_body[side] = body.joints.len() as u32;
            }
        }
        let generation = joint.generation;
        let index = place(&mut self.joints, &mut self.free_joints, joint)?;
        for body in bodies {
            if let Some(body) = self.bodies.get_mut(body as usize) {
                body.joints.push(index);
            }
        }
        if !new.collide && a != NONE {
            self.drop_contacts(a, |contact| contact.bodies.contains(&bodies[1]));
        }
        self.torn.push((index, CLOSING_TIME));
        self.tie(index);
        Ok(JointId { index, generation })
    }

    /// The two of a joint are awake and one island from now on.
    pub(super) fn tie(&mut self, index: u32) {
        let bodies = self.joints[index as usize].bodies;
        bodies.into_iter().for_each(|body| self.stir(body));
        let [a, b] = bodies.map(|body| self.island_of(body));
        if a != NONE && b != NONE {
            self.islands.join(a, b, &mut self.bodies);
        }
        self.hold_joint(index);
    }

    pub fn remove_joint(&mut self, id: JointId) -> Result<(), Error> {
        let index = self.find_joint(id)?;
        self.drop_joint(index);
        Ok(())
    }

    pub fn joint(&self, id: JointId) -> Option<&Joint> {
        let joint = self.joints.get(id.index as usize);
        joint.filter(|joint| joint.generation == id.generation)
    }

    /// The newtons and newton metres with which a joint held the second body in the last step.
    pub fn joint_load(&self, id: JointId) -> Option<(Vec3, Vec3)> {
        if self.dt == 0.0 {
            return self.joint(id).map(|_| (Vec3::ZERO, Vec3::ZERO));
        }
        let step = self.told(self.dt);
        self.joint(id).map(|joint| joint.load(&step))
    }

    pub fn joints_of(&self, id: BodyId) -> impl Iterator<Item = JointId> {
        let joints = self.body(id).map_or(&[][..], |body| &body.joints);
        joints.iter().map(|&joint| self.joint_id(joint))
    }

    /// Changes what a joint is or does, such as its limits and motors, and wakes both bodies. What it
    /// pushed so far is what the new kind brings along.
    pub fn set_joint(&mut self, id: JointId, kind: JointKind) -> Result<(), Error> {
        let index = self.find_joint(id)?;
        kind.check()?;
        let ends = self.ends_of(index);
        let open = |kind: &JointKind| kind.open(ends.map(|end| end.at), ends[0].turn).length();
        let joint = &mut self.joints[index as usize];
        // A rope that is all at once much shorter is as if somebody had put its ends apart.
        let tears = !joint.torn && open(&kind) > open(&joint.kind) + 2.0 * SLOP;
        joint.kind = kind;
        if tears {
            joint.torn = true;
            self.torn.push((index, CLOSING_TIME));
        }
        self.graph.touch_joints();
        let bodies = self.joints[index as usize].bodies;
        bodies.into_iter().for_each(|body| self.stir(body));
        Ok(())
    }

    /// Where a joint sits in each of the two now.
    pub(super) fn ends_of(&self, index: u32) -> [Pose; 2] {
        let joint = &self.joints[index as usize];
        [0, 1].map(|i| {
            let body = self.bodies.get(joint.bodies[i] as usize);
            body.map_or(Pose::IDENTITY, |b| b.pose)
                .then(&joint.frames[i])
        })
    }

    fn joint_id(&self, index: u32) -> JointId {
        let generation = self.joints[index as usize].generation;
        JointId { index, generation }
    }

    fn find_joint(&self, id: JointId) -> Result<u32, Error> {
        self.joint(id).map(|_| id.index).ok_or(Error::Unknown)
    }

    /// The bodies wake, and may collide again.
    pub(super) fn drop_joint(&mut self, index: u32) {
        self.let_go_joint(index);
        let joint = &mut self.joints[index as usize];
        joint.generation += 1;
        if joint.generation < u32::MAX - 1 {
            self.free_joints.push(index);
        }
        let (bodies, places) = (joint.bodies, joint.in_body);
        for (body, place) in bodies.into_iter().zip(places) {
            let Some(owner) = self.bodies.get_mut(body as usize) else {
                continue;
            };
            owner.joints.swap_remove(place as usize);
            if let Some(&moved) = owner.joints.get(place as usize) {
                let moved = &mut self.joints[moved as usize];
                let side = usize::from(moved.bodies[0] != body);
                moved.in_body[side] = place;
            }
        }
        bodies.into_iter().for_each(|body| self.stir(body));
        let islands = bodies.map(|body| self.island_of(body));
        if !islands.contains(&NONE) {
            self.islands.part(islands[0]);
        }
        if !joint_collides(&self.joints[index as usize]) {
            for &collider in &self.bodies[bodies[1] as usize].colliders {
                self.broad.again(self.colliders[collider as usize].leaf);
            }
        }
    }

    pub(super) fn drop_joints(&mut self, body: u32) {
        while let Some(&joint) = self.bodies[body as usize].joints.last() {
            self.drop_joint(joint);
        }
    }

    /// Gives a joint to the solver, if it is not there and one of its bodies is awake and can be pushed.
    pub(super) fn hold_joint(&mut self, index: u32) {
        let joint = &self.joints[index as usize];
        let pushed = self.pushed_by(joint);
        let mut pushed_bodies = pushed.iter().flatten();
        if joint.colour == NONE && pushed_bodies.any(|&b| self.bodies[b as usize].is_awake()) {
            let (colour, place) = self.graph.add(List::Joints, index, pushed);
            let joint = &mut self.joints[index as usize];
            (joint.colour, joint.place) = (colour, place);
        }
    }

    /// Takes it back.
    pub(super) fn let_go_joint(&mut self, index: u32) {
        let joint = &self.joints[index as usize];
        if joint.colour == NONE {
            return;
        }
        let (colour, place, pushed) = (joint.colour, joint.place, self.pushed_by(joint));
        if let Some(moved) = self.graph.remove(List::Joints, colour, place, pushed) {
            self.joints[moved as usize].place = place;
        }
        let joint = &mut self.joints[index as usize];
        (joint.colour, joint.place) = (NONE, NONE);
    }

    fn pushed_by(&self, joint: &Joint) -> [Option<u32>; 2] {
        joint
            .bodies
            .map(|body| Some(body).filter(|&body| self.is_pushed(body)))
    }

    fn is_pushed(&self, body: u32) -> bool {
        let body = self.bodies.get(body as usize);
        body.is_some_and(|body| body.kind == Kind::Dynamic)
    }

    fn island_of(&self, body: u32) -> u32 {
        self.bodies
            .get(body as usize)
            .map_or(NONE, |body| body.island)
    }

    /// Removes the joints that held more than they can.
    pub(super) fn break_joints(&mut self, step: &Step) {
        self.broken.clear();
        for colour in self.graph.colours() {
            for &index in &colour.joints {
                let joint = &self.joints[index as usize];
                if joint.break_force.is_finite() || joint.break_torque.is_finite() {
                    let (force, torque) = joint.load(step);
                    // What pushed beyond all numbers is as much as there is.
                    let [force, torque] = [force, torque].map(|v| v.length().min(f32::MAX));
                    if force > joint.break_force || torque > joint.break_torque {
                        self.broken.push((index, force, torque));
                    }
                }
            }
        }
        self.broken.sort_unstable_by_key(|&(index, ..)| index);
        for i in 0..self.broken.len() {
            let (index, force, torque) = self.broken[i];
            let user = self.joints[index as usize].user;
            let joint = self.joint_id(index);
            self.events.push(Event::Broke {
                joint,
                user,
                force,
                torque,
            });
            self.drop_joint(index);
        }
    }
}

fn joint_collides(joint: &Joint) -> bool {
    joint.collide || joint.bodies.contains(&NONE)
}

/// Whether two bodies do not collide because of a joint, or because they pass through each other.
pub(super) fn apart(a: u32, b: u32, bodies: &[Body], joints: &[Joint], passing: &Passing) -> bool {
    let [one, two] = [a, b].map(|body| &bodies[body as usize]);
    if one.flags & two.flags & flag::PASSES != 0 && passing.has(a, b) {
        return true;
    }
    let (one, two) = (&one.joints, &two.joints);
    let fewer = if one.len() < two.len() { one } else { two };
    fewer.iter().any(|&joint| {
        let joint = &joints[joint as usize];
        !joint.collide && joint.bodies.contains(&a) && joint.bodies.contains(&b)
    })
}
