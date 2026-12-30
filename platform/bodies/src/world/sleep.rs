//! Who is awake.

use super::*;
use crate::contact::flag as contact;

impl World {
    /// Wakes a body and whatever it holds or is held by.
    pub fn wake(&mut self, id: BodyId) -> Result<(), Error> {
        let index = self.find_body(id)?;
        self.wake_body(index);
        Ok(())
    }

    /// Puts a dynamic body to sleep at once, with everything that it holds or is held by. The next
    /// thing that touches one of them wakes them all. If something that moves by itself touches one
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
        let solid = contacts.filter(|c| c.is_touching() && c.flags & contact::SENSOR == 0);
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

    /// Wakes a body and all of its island. Nothing wakes what is static.
    pub(super) fn wake_body(&mut self, index: u32) {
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
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            self.bodies[body as usize].still = 0.0;
            self.rise(body);
        }
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            self.wake_contacts(body);
        }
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
            self.hold(contact);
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
            if contact.is_touching() && contact.flags & contact::SENSOR == 0 {
                self.stir(contact.bodies[usize::from(contact.bodies[0] == index)]);
            }
        }
    }

    /// Puts an island to sleep.
    pub(super) fn rest_island(&mut self, island: u32) {
        self.islands.set_awake(island, false);
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            self.lie(body);
        }
        for i in 0..self.islands.get(island).bodies.len() {
            let body = self.islands.get(island).bodies[i];
            self.rest_contacts(body);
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
        body.awake = self.awake.len() as u32;
        self.awake_sorted &= self.awake.last().is_none_or(|&last| last < index);
        self.awake.push(index);
    }

    fn lie(&mut self, index: u32) {
        let body = &mut self.bodies[index as usize];
        (body.velocity, body.spin) = (Vec3::ZERO, Vec3::ZERO);
        (body.force, body.torque) = (Vec3::ZERO, Vec3::ZERO);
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
