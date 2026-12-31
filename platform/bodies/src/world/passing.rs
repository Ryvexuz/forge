//! Pairs of bodies that pass through each other although nothing holds them together.

use std::collections::BTreeSet;

use super::*;

/// Each pair is in there both ways, so that all partners of a body stand in a row.
#[derive(Debug, Clone, Default)]
pub(super) struct Passing(BTreeSet<(u32, u32)>);

impl Passing {
    pub fn has(&self, a: u32, b: u32) -> bool {
        self.0.contains(&(a, b))
    }

    fn first_of(&self, body: u32) -> Option<u32> {
        let all = self.0.range((body, 0)..=(body, NONE));
        all.map(|&(_, other)| other).next()
    }
}

impl World {
    /// Lets two bodies pass through each other from now on, or no longer: the limbs of a figure that would
    /// be in each other's way, a thrower and what was thrown. Contacts between them end, and whoever lay on
    /// the other wakes. Two that no longer pass and are inside of each other are pushed apart.
    ///
    /// It is over when one of them is removed.
    pub fn set_passing(&mut self, a: BodyId, b: BodyId, pass: bool) -> Result<(), Error> {
        let (a, b) = (self.find_body(a)?, self.find_body(b)?);
        need(a != b, "body that passes through itself")?;
        if pass == self.passing.has(a, b) {
            return Ok(());
        }
        if pass {
            self.passing.0.extend([(a, b), (b, a)]);
            for body in [a, b] {
                self.bodies[body as usize].flags |= flag::PASSES;
            }
            self.drop_contacts(a, |contact| contact.bodies.contains(&b));
        } else {
            self.pass_no_more(a, b);
            for &collider in &self.bodies[b as usize].colliders {
                self.broad.again(self.colliders[collider as usize].leaf);
            }
        }
        Ok(())
    }

    /// Whether two bodies pass through each other because of [`World::set_passing`].
    pub fn passes(&self, a: BodyId, b: BodyId) -> bool {
        self.body(a).is_some() && self.body(b).is_some() && self.passing.has(a.index, b.index)
    }

    fn pass_no_more(&mut self, a: u32, b: u32) {
        for (one, other) in [(a, b), (b, a)] {
            self.passing.0.remove(&(one, other));
            if self.passing.first_of(one).is_none() {
                self.bodies[one as usize].flags &= !flag::PASSES;
            }
        }
    }

    pub(super) fn pass_none(&mut self, body: u32) {
        while let Some(other) = self.passing.first_of(body) {
            self.pass_no_more(body, other);
        }
    }

    pub(super) fn check_passing(&self) {
        for (id, body) in self.bodies() {
            let first = self.passing.first_of(id.index);
            assert_eq!(first.is_some(), body.flags & flag::PASSES != 0);
        }
        for &(a, b) in &self.passing.0 {
            assert!(self.passing.has(b, a));
            for body in [a, b] {
                assert_eq!(self.bodies[body as usize].generation % 2, 1);
            }
        }
    }
}
