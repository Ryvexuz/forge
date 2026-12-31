//! Contacts: from two boxes that overlap to bodies that hold each other, and back.

use super::joints::apart;
use super::*;
use crate::contact::flag;
use crate::events::{Blow, Pair};
use crate::manifold::{Cache, Manifold};
use crate::math::Quat;
use crate::shared::fetch;
use crate::team::Team;

/// The box that a collider needs in the tree: whoever comes that near gets a contact.
pub(super) fn near(shape: &Shape, pose: &Pose) -> Aabb {
    shape.bounds_in(pose).expand(tuning::SPECULATIVE)
}

/// In what [`World::settle`] is told: that a contact began, ended or goes…
pub(super) const NEWS: u8 = 1;
/// …and that its first or second body rests and has to get up.
pub(super) const ROUSED: [u8; 2] = [2, 4];
/// …together with those near it, because something hit it.
const HIT: u8 = 8;
/// Whoever comes to a body that rests more slowly than so many times the speed below which it sleeps, or
/// pushes it less than would give it that speed, wakes only this one.
const GENTLY: f32 = 4.0;

/// What a step finds out about a contact while it works out where that touches.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Seen {
    /// See [`crate::solver::brief`].
    pub brief: u32,
    /// Such as [`NEWS`].
    pub changed: u8,
}

/// Which of its bodies rest although a contact is not what it was when they lay down.
pub(super) fn roused(contact: &Contact, bodies: [&Body; 2], substeps: u32) -> u8 {
    if contact.flags & flag::RESTED == 0 {
        return 0;
    }
    let other = (contact.load(substeps) - contact.rested).length();
    let mut roused = 0;
    for (body, bit) in bodies.into_iter().zip(ROUSED) {
        let speed = other * body.inverse_mass;
        if body.kind == Kind::Dynamic
            && !body.is_awake()
            && speed > tuning::REST_LOAD * body.sleep_speed
        {
            roused |= bit;
            if speed > GENTLY * body.sleep_speed {
                roused |= HIT;
            }
        }
    }
    roused
}

impl World {
    /// Puts a collider into the tree.
    pub(super) fn show(&mut self, index: u32) {
        let (kind, fat) = self.fit(index);
        self.colliders[index as usize].leaf = self.broad.insert(kind, fat, index);
    }

    /// [`World::show`] for many, which is quicker than one by one.
    pub(super) fn show_many(&mut self, all: &[u32]) {
        let fits: Vec<(Kind, Aabb)> = all.iter().map(|&index| self.fit(index)).collect();
        for kind in [Kind::Static, Kind::Kinematic, Kind::Dynamic] {
            let own = all.iter().zip(&fits).filter(|(_, fit)| fit.0 == kind);
            let own: Vec<(u32, Aabb)> = own.map(|(&index, fit)| (index, fit.1)).collect();
            let colliders = &mut self.colliders;
            self.broad.insert_all(kind, &own, |index, leaf| {
                colliders[index as usize].leaf = leaf;
            });
        }
    }

    /// Gives a collider the box that it has in the tree.
    fn fit(&mut self, index: u32) -> (Kind, Aabb) {
        let collider = &mut self.colliders[index as usize];
        let body = &mut self.bodies[collider.body as usize];
        body.boxes_changed();
        let bounds = collider.shape.bounds();
        let size = (bounds.max - bounds.min).length() * 0.5;
        // What stands never moves out of its box. A little is needed for sweeping.
        collider.margin = match body.kind {
            Kind::Static => tuning::SPECULATIVE,
            _ => tuning::BOX_MARGIN.min(tuning::BOX_MARGIN_PART * size),
        };
        collider.fat = near(&collider.shape, &body.pose).expand(collider.margin);
        (body.kind, collider.fat)
    }

    pub(super) fn hide(&mut self, index: u32) {
        let leaf = std::mem::replace(&mut self.colliders[index as usize].leaf, NONE);
        if leaf != NONE {
            self.broad.remove(leaf);
        }
    }

    pub(super) fn show_all(&mut self, body: u32) {
        let all = std::mem::take(&mut self.bodies[body as usize].colliders);
        self.show_many(&all);
        self.bodies[body as usize].colliders = all;
    }

    pub(super) fn hide_all(&mut self, body: u32) {
        for i in 0..self.bodies[body as usize].colliders.len() {
            self.hide(self.bodies[body as usize].colliders[i]);
        }
    }

    /// Another place in the tree for a body that is somewhere else now.
    pub(super) fn show_again(&mut self, body: u32) {
        let body = &mut self.bodies[body as usize];
        body.boxes_changed();
        for &index in &body.colliders {
            let collider = &mut self.colliders[index as usize];
            collider.fat = near(&collider.shape, &body.pose).expand(collider.margin);
            self.broad.set(collider.leaf, collider.fat);
        }
    }

    /// Makes contacts for the pairs that are new. Looks at boxes only.
    pub(super) fn find_pairs(&mut self, team: &mut Team) {
        let (colliders, bodies) = (&self.colliders, &self.bodies);
        let (joints, passing) = (&self.joints, &self.passing);
        let pairs = self.broad.pairs(team, |a, b| {
            let owners = [a, b].map(|c| colliders[c as usize].body);
            wanted(a, b, colliders, bodies) && !apart(owners[0], owners[1], bodies, joints, passing)
        });
        let pairs = pairs.len();
        self.make_room(pairs);
        for i in 0..pairs {
            // All they are made of lies scattered.
            if let Some(&(a, b)) = self.broad.found().get(i + 8) {
                for collider in [a, b] {
                    fetch(&self.colliders[collider as usize], 0..4);
                }
            }
            if let Some(&(a, b)) = self.broad.found().get(i + 4) {
                for collider in [a, b] {
                    let body = self.colliders[collider as usize].body;
                    fetch(&self.bodies[body as usize], 0..6);
                }
            }
            let (a, b) = self.broad.found()[i];
            self.broad.tie([a, b]);
            let mut contact = new_contact(a, b, &self.colliders, &self.bodies);
            if contact.flags & flag::SURFACE != 0 {
                let mut lists = self.spare.pop().unwrap_or_default();
                lists.clear();
                contact.surface = Some(lists);
            }
            let index = match self.free_contacts.pop() {
                Some(index) => {
                    self.contacts[index as usize] = contact;
                    index
                }
                None => {
                    self.contacts.push(contact);
                    self.contacts.len() as u32 - 1
                }
            };
            let contact = &mut self.contacts[index as usize];
            let mut awake = false;
            for (side, body) in contact.bodies.into_iter().enumerate() {
                let body = &mut self.bodies[body as usize];
                contact.in_body[side] = body.contacts.len() as u32;
                // Few have more than four, but in a heap how many it is changes all the time. Those get
                // room for all that can ever be near, so that no later step has to ask for memory.
                if body.contacts.len() == body.contacts.capacity() && !body.contacts.is_empty() {
                    body.contacts.reserve(CROWD);
                }
                body.contacts.push(index);
                awake |= body.is_awake();
            }
            if awake {
                self.awake_contacts.add(index);
            } else {
                self.looked_at.push(index);
            }
        }
        for &index in &self.looked_at {
            if self.contacts[index as usize].colliders[0] != NONE {
                self.awake_contacts.add(index);
            }
        }
    }

    /// Makes room for so many new pairs. Contacts are large, and copying them to a larger place takes longer
    /// than all else in a step. So when the first bodies meet there is room for as many as there will be
    /// if all of them lie in a heap.
    fn make_room(&mut self, pairs: usize) {
        let count = self.contacts.len();
        let need = count + pairs.saturating_sub(self.free_contacts.len());
        if need > self.contacts.capacity() {
            let all = (ROOM * self.awake.len()).max(need + need / 2).max(64);
            self.contacts.reserve_exact(all - count);
            self.broad.make_room(all);
            // And for all to end, so that no later step has to ask for memory.
            self.free_contacts
                .reserve(all.saturating_sub(self.free_contacts.len()));
            self.spare.reserve(all.saturating_sub(self.spare.len()));
        }
    }

    /// Those that only had to be looked at once are left alone again if they woke nobody.
    pub(super) fn looked(&mut self) {
        while let Some(index) = self.looked_at.pop() {
            let bodies = self.contacts[index as usize].bodies;
            if !bodies.iter().any(|&b| self.bodies[b as usize].is_awake()) {
                self.awake_contacts.remove(index);
            }
        }
    }

    /// Ends all contacts of a body that `which` picks, and wakes whom they touched.
    pub(super) fn drop_contacts(&mut self, body: u32, which: impl Fn(&Contact) -> bool) {
        let mut i = self.bodies[body as usize].contacts.len();
        while i > 0 {
            i -= 1;
            let index = self.bodies[body as usize].contacts[i];
            let contact = &self.contacts[index as usize];
            if which(contact) {
                let held = contact.is_touching() && contact.flags & flag::SENSOR == 0;
                let bodies = contact.bodies;
                if let Some(ended) = self.drop_contact(index) {
                    self.waiting.push(ended);
                }
                if held {
                    bodies.into_iter().for_each(|body| self.stir(body));
                }
            }
        }
    }

    /// Ends a contact for good. Wakes nobody.
    pub(super) fn drop_contact(&mut self, index: u32) -> Option<Event> {
        let ended = self.contacts[index as usize].is_touching().then(|| {
            self.part(index);
            Event::Ended {
                pair: self.pair(index),
            }
        });
        let contact = &mut self.contacts[index as usize];
        contact.flags = 0;
        self.spare.extend(contact.surface.take());
        let (bodies, places) = (contact.bodies, contact.in_body);
        self.broad
            .untie(std::mem::replace(&mut contact.colliders, [NONE; 2]));
        for (body, place) in bodies.into_iter().zip(places) {
            let list = &mut self.bodies[body as usize].contacts;
            list.swap_remove(place as usize);
            if let Some(&moved) = list.get(place as usize) {
                let moved = &mut self.contacts[moved as usize];
                let side = usize::from(moved.bodies[0] != body);
                moved.in_body[side] = place;
            }
        }
        self.awake_contacts.remove(index);
        self.free_contacts.push(index);
        ended
    }

    /// The two began to touch: they wake each other, and are one island from now on.
    pub(super) fn join(&mut self, index: u32) {
        let contact = &self.contacts[index as usize];
        if contact.flags & flag::SENSOR != 0 {
            return;
        }
        let bodies = contact.bodies;
        for body in bodies {
            let sleeper = &self.bodies[body as usize];
            if !sleeper.is_awake() && sleeper.kind == Kind::Dynamic {
                let speed = |b: &Body| b.velocity.length() + b.spin.length() * b.outer;
                let [a, b] = bodies.map(|b| speed(&self.bodies[b as usize]));
                // What only leans on it is felt by the others when it gives way.
                let gently = a.max(b) < GENTLY * sleeper.sleep_speed;
                self.rouse(body, if gently { 0 } else { tuning::REST_REACH });
            }
        }
        let [a, b] = bodies.map(|body| self.bodies[body as usize].island);
        if a != NONE && b != NONE {
            self.islands.join(a, b, &mut self.bodies);
        }
        self.hold(index);
    }

    /// The two no longer touch.
    pub(super) fn part(&mut self, index: u32) {
        self.let_go(index);
        self.forget_load(index);
        let contact = &self.contacts[index as usize];
        let [a, b] = contact.bodies.map(|body| self.bodies[body as usize].island);
        if contact.flags & flag::SENSOR == 0 && a != NONE && b != NONE {
            self.islands.part(a);
        }
    }

    /// Gives a contact to the solver, if it touches and is not there.
    pub(super) fn hold(&mut self, index: u32) {
        let contact = &self.contacts[index as usize];
        if contact.is_touching() && contact.flags & flag::SENSOR == 0 && contact.colour == NONE {
            (self.graph).add_contact(&mut self.contacts, index, &self.bodies);
        }
    }

    /// Takes it back.
    pub(super) fn let_go(&mut self, index: u32) {
        (self.graph).remove_contact(&mut self.contacts, index, &self.bodies);
    }

    /// Has all points of a body worked out anew.
    pub(super) fn forget_contacts(&mut self, body: u32) {
        for &contact in &self.bodies[body as usize].contacts {
            self.contacts[contact as usize].flags &= !flag::KNOWN;
        }
    }

    pub(super) fn pair(&self, index: u32) -> Pair {
        let contact = &self.contacts[index as usize];
        let sensor = contact.flags & flag::SENSOR != 0;
        let [a, b] = contact.colliders;
        let second = sensor && !self.colliders[a as usize].sensor;
        let colliders = if second { [b, a] } else { [a, b] };
        Pair {
            colliders: colliders.map(|c| self.collider_id(c)),
            users: colliders.map(|c| {
                let owner = self.colliders[c as usize].body;
                self.bodies[owner as usize].user
            }),
            sensor,
        }
    }

    /// Goes through the contacts of which something changed, in the order of their numbers.
    pub(super) fn settle(&mut self, news: &[(u32, u8)]) {
        self.begun.clear();
        for (i, &(index, changed)) in news.iter().enumerate() {
            // They lie all over the memory, so they are asked for some time before their turn.
            if let Some(&(index, _)) = news.get(i + 12) {
                fetch(&self.contacts[index as usize], 0..CONTACT_LINES);
            }
            if let Some(&(index, _)) = news.get(i + 6) {
                for body in self.contacts[index as usize].bodies {
                    let body = &self.bodies[body as usize];
                    fetch(body, 0..1);
                    fetch(&body.contacts, 0..1);
                }
            }
            let (flags, bodies) = {
                let contact = &self.contacts[index as usize];
                (contact.flags, contact.bodies)
            };
            for (body, bit) in bodies.into_iter().zip(ROUSED) {
                if changed & bit != 0 {
                    let hit = changed & HIT != 0;
                    self.rouse_rested(body, if hit { tuning::REST_REACH } else { 0 });
                }
            }
            if flags & flag::BEGAN != 0 {
                self.join(index);
                self.begun.push((self.events.len() as u32, index));
                let (pair, blow) = (self.pair(index), Blow::default());
                self.events.push(Event::Began { pair, blow });
            } else if flags & flag::ENDED != 0 {
                self.part(index);
                if flags & flag::RESTED != 0 {
                    bodies
                        .into_iter()
                        .for_each(|body| self.rouse_rested(body, 0));
                }
                let pair = self.pair(index);
                self.events.push(Event::Ended { pair });
            }
            if flags & flag::APART != 0 {
                self.drop_contact(index);
            }
        }
    }

    /// Once the solver was there, how hard those met that began to touch.
    pub(super) fn tell_blows(&mut self) {
        for &(event, contact) in &self.begun {
            let contact = &self.contacts[contact as usize];
            if let Event::Began { pair, blow } = &mut self.events[event as usize]
                && !pair.sensor
            {
                *blow = Blow::of(contact, &self.bodies);
            }
        }
    }
}

/// Lines of 64 bytes.
const CONTACT_LINES: usize = size_of::<Contact>().div_ceil(64);

/// Room for contacts is made for so many of each body that is awake. A heap has about four, and what is not
/// used costs next to nothing: the system gives memory only once it is written to.
const ROOM: usize = 6;

/// Room for so many more contacts in the list of a body that has more than a few.
const CROWD: usize = 28;

/// The rank of meshes and ground.
const SURFACE: u8 = 3;

/// Whether two colliders would do anything if they touched.
fn wanted(a: u32, b: u32, colliders: &[Collider], bodies: &[Body]) -> bool {
    let [a, b] = [a, b].map(|c| &colliders[c as usize]);
    let kinds = [a, b].map(|c| bodies[c.body as usize].kind);
    let sensor = a.sensor || b.sensor;
    a.body != b.body
        && !(a.sensor && b.sensor)
        // Two of which neither can be pushed only matter to a sensor.
        && (sensor || kinds.contains(&Kind::Dynamic))
        // Surfaces have no inside that another one could be in.
        && a.shape.rank().min(b.shape.rank()) < SURFACE
        && a.filter.lets(&b.filter)
}

fn new_contact(a: u32, b: u32, colliders: &[Collider], bodies: &[Body]) -> Contact {
    // `a` is the lower one. See `shape.rs` for who is first.
    let ranks = [a, b].map(|c| colliders[c as usize].shape.rank());
    let pair = if ranks[1] > ranks[0] { [b, a] } else { [a, b] };
    let [first, second] = pair.map(|c| &colliders[c as usize]);
    let owners = [first.body, second.body];
    let mut flags = 0;
    if first.shape.rank() == SURFACE {
        flags |= flag::SURFACE;
    }
    if first.sensor || second.sensor {
        flags |= flag::SENSOR;
    }
    if owners
        .iter()
        .any(|&b| bodies[b as usize].kind != Kind::Dynamic)
    {
        flags |= flag::FIXED;
    }
    Contact {
        colliders: pair,
        bodies: owners,
        flags,
        colour: NONE,
        place: NONE,
        brief: 0,
        placed: 0.0,
        in_body: [NONE; 2],
        friction: 0.0,
        bounce: 0.0,
        rolling: 0.0,
        belt: Vec3::ZERO,
        then: Pose::IDENTITY,
        turns: [Quat::IDENTITY; 2],
        cache: Cache::Nothing,
        manifold: Manifold::default(),
        rested: Vec3::ZERO,
        surface: None,
    }
}
