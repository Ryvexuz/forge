//! Who is awake.
//!
//! Bodies that touch are an island, which sleeps once all in it are still. With
//! [`Config::rest_alone`] single bodies rest before that: they stay where they are, as if they were
//! part of the ground, and are no work until something is different. That is a contact that begins or
//! ends, or one that pushes otherwise than when they lay down ([`tuning::REST_LOAD`]). So whoever rests
//! on something that gives way gets up in the next step, and then whoever rests on that one. A hit goes
//! farther at once ([`tuning::REST_REACH`]), or it would be lost to something that seems to be nailed
//! down.

use super::*;
use crate::contact::flag as contact;
use crate::refresh::follow;

impl World {
    /// Wakes a body and whatever it holds or is held by, or what of that is near if single bodies may
    /// rest.
    pub fn wake(&mut self, id: BodyId) -> Result<(), Error> {
        let index = self.find_body(id)?;
        self.wake_body(index);
        Ok(())
    }

    /// Puts a dynamic body to sleep at once, with everything that it holds or is held by. The next
    /// thing that touches one of them wakes them as [`World::wake`] does. If something that moves by itself touches one
    /// already, nothing happens.
    pub fn sleep(&mut self, id: BodyId) -> Result<(), Error> {
        let index = self.find_body(id)?;
        let island = self.bodies[index as usize].island;
        if island != NONE && self.islands.get(island).awake {
            let bodies = &self.islands.get(island).bodies;
            if !bodies.iter().any(|&body| self.is_carried(body)) {
                self.rest_island(island);
            }
        }
        Ok(())
    }

    /// Whether an awake kinematic body touches or holds it.
    fn is_carried(&self, index: u32) -> bool {
        let body = &self.bodies[index as usize];
        let contacts = body.contacts.iter().map(|&c| &self.contacts[c as usize]);
        let solid = contacts.filter(|c| c.is_solid());
        let joints = body.joints.iter().map(|&j| self.joints[j as usize].bodies);
        let mut pairs = solid.map(|c| c.bodies).chain(joints).flatten();
        pairs.any(|other| {
            let other = self.bodies.get(other as usize);
            other.is_some_and(|other| other.kind == Kind::Kinematic && other.is_awake())
        })
    }

    /// A body that is new, or of a new kind, takes its place among the awake.
    pub(super) fn enter(&mut self, index: u32) {
        let kind = self.bodies[index as usize].kind;
        if kind == Kind::Dynamic {
            self.islands.add(index, &mut self.bodies, true);
        }
        if kind != Kind::Static {
            self.rise(index);
        }
    }

    /// The opposite, for one that has no contacts and joints any more.
    pub(super) fn leave(&mut self, index: u32) {
        if self.bodies[index as usize].island != NONE {
            self.islands.remove(index, &mut self.bodies);
        }
        if self.bodies[index as usize].is_awake() {
            self.lie(index);
        }
    }

    /// Wakes a body and all of its island, or those that are near. Nothing wakes what is static.
    pub(super) fn wake_body(&mut self, index: u32) {
        self.rouse(index, tuning::REST_REACH);
    }

    /// Wakes a body and those up to so many contacts away, or all of its island if none of it may rest
    /// alone.
    pub(super) fn rouse(&mut self, index: u32, reach: usize) {
        let body = &mut self.bodies[index as usize];
        body.still = 0.0;
        if body.is_awake() || body.kind == Kind::Static {
            return;
        }
        if body.kind == Kind::Kinematic {
            // It is about to move, and takes along what touches it.
            self.rise(index);
            self.wake_touching(index);
            return self.wake_contacts(index);
        }
        let island = body.island;
        self.islands.set_awake(island, true);
        let mut rising = std::mem::take(&mut self.rising);
        rising.clear();
        if self.config.rest_alone {
            self.rise(index);
            rising.push(index);
            self.rise_near(&mut rising, reach);
        } else {
            rising.extend(&self.islands.get(island).bodies);
            rising.iter().for_each(|&body| self.rise(body));
        }
        for &body in &rising {
            self.bodies[body as usize].still = 0.0;
            self.wake_contacts(body);
        }
        self.rising = rising;
    }

    /// As [`World::rouse`], for a body that may be awake or static.
    pub(super) fn rouse_rested(&mut self, index: u32, reach: usize) {
        let body = &self.bodies[index as usize];
        if body.kind == Kind::Dynamic && !body.is_awake() {
            self.rouse(index, reach);
        }
    }

    /// Lets those get up that touch the ones in `rising`, then those that touch these, and so on.
    /// Whatever hangs together by joints gets up as one.
    fn rise_near(&mut self, rising: &mut Vec<u32>, reach: usize) {
        let (mut from, mut at) = (0, 0);
        for ring in 0..=reach {
            // Those by joints are of the same ring.
            while at < rising.len() {
                let body = rising[at] as usize;
                at += 1;
                for i in 0..self.bodies[body].joints.len() {
                    let joint = self.bodies[body].joints[i];
                    for other in self.joints[joint as usize].bodies {
                        self.rise_too(other, rising);
                    }
                }
            }
            if ring == reach {
                break;
            }
            for i in from..at {
                let body = rising[i] as usize;
                for i in 0..self.bodies[body].contacts.len() {
                    let one = &self.contacts[self.bodies[body].contacts[i] as usize];
                    if one.is_solid() {
                        let bodies = one.bodies;
                        bodies.into_iter().for_each(|b| self.rise_too(b, rising));
                    }
                }
            }
            from = at;
        }
    }

    fn rise_too(&mut self, index: u32, rising: &mut Vec<u32>) {
        let body = self.bodies.get(index as usize);
        if let Some(body) = body.filter(|b| b.kind == Kind::Dynamic && !b.is_awake()) {
            // A joint that was only just made leads to another island.
            self.islands.set_awake(body.island, true);
            self.rise(index);
            rising.push(index);
        }
    }

    /// Lets a single body rest while others of its island move.
    pub(super) fn rest_alone(&mut self, index: u32) {
        self.lie(index);
        self.rest_contacts(index);
        for i in 0..self.bodies[index as usize].contacts.len() {
            self.note_load(self.bodies[index as usize].contacts[i]);
        }
    }

    /// Writes down what a contact carries when the first of its bodies rests, and forgets it when both
    /// are awake.
    fn note_load(&mut self, index: u32) {
        let one = &mut self.contacts[index as usize];
        let bodies = one.bodies.map(|b| &self.bodies[b as usize]);
        let rests = |body: &Body| body.kind == Kind::Dynamic && !body.is_awake();
        if !one.is_solid() || !bodies.into_iter().any(rests) {
            self.forget_load(index);
        } else if one.flags & contact::RESTED == 0 {
            one.flags |= contact::RESTED;
            one.rested = one.load(self.config.substeps);
            self.rested.add(index);
        }
    }

    pub(super) fn forget_load(&mut self, index: u32) {
        self.contacts[index as usize].flags &= !contact::RESTED;
        self.rested.remove(index);
    }

    /// The bodies that rest beside one that is awake.
    pub(super) fn find_resting(&self, resting: &mut Vec<u32>) {
        resting.clear();
        let held = self.rested.iter().filter(|&c| self.awake_contacts.has(c));
        for contact in held {
            let bodies = self.contacts[contact as usize].bodies;
            resting.extend(bodies.iter().filter(|&&body| {
                let body = &self.bodies[body as usize];
                body.kind == Kind::Dynamic && !body.is_awake()
            }));
        }
        resting.sort_unstable();
        resting.dedup();
    }

    /// Wakes a body if it can be pushed. [`NONE`] is the world.
    pub(super) fn stir(&mut self, index: u32) {
        let body = self.bodies.get(index as usize);
        if body.is_some_and(|body| body.kind == Kind::Dynamic) {
            self.wake_body(index);
        }
    }

    /// Its contacts and joints are looked at again.
    fn wake_contacts(&mut self, body: u32) {
        self.hold_joints(body);
        for i in 0..self.bodies[body as usize].contacts.len() {
            let contact = self.bodies[body as usize].contacts[i];
            self.awake_contacts.add(contact);
            let one = &mut self.contacts[contact as usize];
            if one.flags & contact::RECYCLED != 0 {
                // The bodies moved once more after its gaps were found, and nobody searched since.
                follow(one, one.bodies.map(|b| &self.bodies[b as usize]));
            }
            self.hold(contact);
            self.note_load(contact);
        }
    }

    /// The joints of a body that is awake or of another kind now.
    pub(super) fn hold_joints(&mut self, body: u32) {
        for i in 0..self.bodies[body as usize].joints.len() {
            let joint = self.bodies[body as usize].joints[i];
            self.hold_joint(joint);
        }
    }

    /// Wakes whatever touches a body or hangs on it, but not the body.
    pub(super) fn wake_touching(&mut self, index: u32) {
        for i in 0..self.bodies[index as usize].joints.len() {
            let joint = &self.joints[self.bodies[index as usize].joints[i] as usize];
            self.stir(joint.bodies[usize::from(joint.bodies[0] == index)]);
        }
        for i in 0..self.bodies[index as usize].contacts.len() {
            let contact = &self.contacts[self.bodies[index as usize].contacts[i] as usize];
            if contact.is_solid() {
                self.stir(contact.bodies[usize::from(contact.bodies[0] == index)]);
            }
        }
    }

    /// Puts an island to sleep.
    pub(super) fn rest_island(&mut self, island: u32) {
        self.islands.set_awake(island, false);
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            if self.bodies[body as usize].is_awake() {
                self.lie(body);
            }
        }
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            self.rest_contacts(body);
            for i in 0..self.bodies[body as usize].contacts.len() {
                self.forget_load(self.bodies[body as usize].contacts[i]);
            }
        }
    }

    /// A kinematic body that stands still is no more work than a static one.
    pub(super) fn rest_kinematic(&mut self, index: u32) {
        self.lie(index);
        self.rest_contacts(index);
    }

    /// Nobody looks at its contacts any more, unless the other body is awake.
    fn rest_contacts(&mut self, body: u32) {
        for i in 0..self.bodies[body as usize].joints.len() {
            let joint = self.bodies[body as usize].joints[i];
            let bodies = self.joints[joint as usize].bodies;
            let mut bodies = bodies.iter().filter_map(|&b| self.bodies.get(b as usize));
            if !bodies.any(|b| b.kind == Kind::Dynamic && b.is_awake()) {
                self.let_go_joint(joint);
            }
        }
        for i in 0..self.bodies[body as usize].contacts.len() {
            let index = self.bodies[body as usize].contacts[i];
            let bodies = self.contacts[index as usize].bodies;
            if !bodies.iter().any(|&b| self.bodies[b as usize].is_awake()) {
                self.awake_contacts.remove(index);
                self.let_go(index);
            }
        }
    }

    fn rise(&mut self, index: u32) {
        let body = &mut self.bodies[index as usize];
        debug_assert!(!body.is_awake());
        if !self.stepping {
            // Whoever pressed it will do so again before the next step.
            (body.force, body.torque) = (Vec3::ZERO, Vec3::ZERO);
        }
        body.awake = self.awake.len() as u32;
        self.awake_sorted &= self.awake.last().is_none_or(|&last| last < index);
        self.awake.push(index);
    }

    fn lie(&mut self, index: u32) {
        let body = &mut self.bodies[index as usize];
        (body.velocity, body.spin) = (Vec3::ZERO, Vec3::ZERO);
        (body.force, body.torque) = (Vec3::ZERO, Vec3::ZERO);
        // What carried it goes on. If it is hit it would else fall for the length of a step.
        if body.kind == Kind::Dynamic {
            let id = BodyId {
                index,
                generation: body.generation,
            };
            let from = self.pressed.partition_point(|(one, ..)| *one < id);
            let pressed = self.pressed[from..].iter();
            for (_, force, torque) in pressed.take_while(|(one, ..)| *one == id) {
                body.force += *force;
                body.torque += *torque;
            }
        }
        body.flags &= !(flag::FAST | flag::STOPPED);
        let place = std::mem::replace(&mut body.awake, NONE);
        self.awake.swap_remove(place as usize);
        if let Some(&moved) = self.awake.get(place as usize) {
            self.bodies[moved as usize].awake = place;
            self.awake_sorted = false;
        }
    }

    /// Puts the awake bodies in the order of their numbers, which is how they lie in memory.
    pub(super) fn sort_awake(&mut self) {
        if !std::mem::replace(&mut self.awake_sorted, true) {
            self.awake.sort_unstable();
            for (place, &body) in self.awake.iter().enumerate() {
                self.bodies[body as usize].awake = place as u32;
            }
        }
    }
}
