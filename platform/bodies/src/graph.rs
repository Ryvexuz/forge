//! The constraint graph: every contact and joint of awake bodies gets a colour, so that no two of one
//! colour push the same body and all of a colour can be solved at once. Follows Box3D's
//! `constraint_graph.c` (MIT, © Erin Catto).
//!
//! What stands or moves by itself counts as nobody: any number of one colour may touch it, because
//! nothing is ever written to it.

use crate::NONE;
use crate::body::{Body, Kind};
use crate::contact::{Contact, flag};
use crate::tuning::COLOURS;

/// The last colour takes what fits in no other, and one thread solves it.
pub const OVERFLOW: usize = COLOURS - 1;
/// Colours that two bodies which can both be pushed may have. The rest belongs to what touches
/// something fixed: colours are solved in their order, and whoever is last has the last word, so
/// nothing gets pushed through the ground.
const BETWEEN_TWO: u32 = (1 << (COLOURS - 4)) - 1;
/// What touches something fixed takes any but the first and the overflow, from the back.
const WITH_FIXED: u32 = ((1 << OVERFLOW) - 1) & !1;

const _: () = assert!(COLOURS > 5 && COLOURS <= 32);

/// The lists of a colour that a contact or joint can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    /// Between two convex shapes: one manifold.
    Contacts,
    /// With a surface of triangles: any number of manifolds.
    Surfaces,
    Joints,
}

#[derive(Debug, Clone, Default)]
pub struct Colour {
    /// Indices of contacts.
    pub contacts: Vec<u32>,
    pub surfaces: Vec<u32>,
    pub joints: Vec<u32>,
}

impl Colour {
    pub fn is_empty(&self) -> bool {
        self.contacts.is_empty() && self.surfaces.is_empty() && self.joints.is_empty()
    }

    fn list(&mut self, list: List) -> &mut Vec<u32> {
        match list {
            List::Contacts => &mut self.contacts,
            List::Surfaces => &mut self.surfaces,
            List::Joints => &mut self.joints,
        }
    }
}

/// Depends on nothing but the order in which things came and went.
#[derive(Debug, Clone)]
pub struct Graph {
    colours: [Colour; COLOURS],
    /// For each body, which colours something that pushes it has: bit `i` for colour `i`.
    taken: Vec<u32>,
    /// Incremented whenever the joint lists change (or a joint's kind/settings change), so the
    /// solver only re-groups joints into eights when needed.
    joints_version: u64,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            // With room for a few, for the reason that the solver gives for its colours.
            colours: std::array::from_fn(|_| Colour {
                contacts: Vec::with_capacity(64),
                ..Colour::default()
            }),
            taken: Vec::new(),
            joints_version: 1,
        }
    }
}

impl Graph {
    pub fn colours(&self) -> &[Colour; COLOURS] {
        &self.colours
    }

    /// Changes whenever joints enter, leave, or change in a way that affects grouping.
    pub fn joints_version(&self) -> u64 {
        self.joints_version
    }

    /// Marks the joint grouping stale (for example after changing a joint's kind or body locks).
    pub fn touch_joints(&mut self) {
        self.joints_version = self.joints_version.wrapping_add(1).max(1);
    }

    /// Puts something between two bodies, given as an index or as nobody if it cannot be pushed, into
    /// one of the lists. The result is its colour and its place in the list.
    pub fn add(&mut self, list: List, index: u32, bodies: [Option<u32>; 2]) -> (u32, u32) {
        let mut taken = 0;
        for body in bodies.into_iter().flatten() {
            let body = body as usize;
            if self.taken.len() <= body {
                self.taken.resize(body + 1, 0);
            }
            taken |= self.taken[body];
        }
        let colour = match bodies {
            [Some(_), Some(_)] => (!taken & BETWEEN_TWO).trailing_zeros(),
            _ => (!taken & WITH_FIXED).checked_ilog2().unwrap_or(NONE),
        };
        let colour = colour.min(OVERFLOW as u32);
        if colour != OVERFLOW as u32 {
            for body in bodies.into_iter().flatten() {
                self.taken[body as usize] |= 1 << colour;
            }
        }
        if list == List::Joints {
            self.touch_joints();
        }
        let list = self.colours[colour as usize].list(list);
        list.push(index);
        (colour, list.len() as u32 - 1)
    }

    /// Takes out what is at that place, which is between these bodies. The last of the list moves
    /// there; the result is its index, unless that was the last itself.
    pub fn remove(
        &mut self,
        list: List,
        colour: u32,
        place: u32,
        bodies: [Option<u32>; 2],
    ) -> Option<u32> {
        if colour != OVERFLOW as u32 {
            for body in bodies.into_iter().flatten() {
                self.taken[body as usize] &= !(1 << colour);
            }
        }
        if list == List::Joints {
            self.touch_joints();
        }
        let list = self.colours[colour as usize].list(list);
        list.swap_remove(place as usize);
        list.get(place as usize).copied()
    }

    /// Adds a contact that touches. One between two that cannot be pushed stays out.
    pub fn add_contact(&mut self, contacts: &mut [Contact], index: u32, bodies: &[Body]) {
        let contact = &mut contacts[index as usize];
        debug_assert!(contact.colour == NONE, "it is in the graph already");
        let pushed = pushed(contact.bodies, bodies);
        if pushed != [None, None] {
            (contact.colour, contact.place) = self.add(list_of(contact), index, pushed);
        }
    }

    /// Takes a contact out if it is in. Its bodies must still be of the same kind as when it came.
    pub fn remove_contact(&mut self, contacts: &mut [Contact], index: u32, bodies: &[Body]) {
        let contact = &mut contacts[index as usize];
        if contact.colour == NONE {
            return;
        }
        let (colour, place) = (contact.colour, contact.place);
        (contact.colour, contact.place) = (NONE, NONE);
        let pushed = pushed(contact.bodies, bodies);
        if let Some(moved) = self.remove(list_of(contact), colour, place, pushed) {
            contacts[moved as usize].place = place;
        }
    }
}

fn list_of(contact: &Contact) -> List {
    if contact.flags & flag::SURFACE != 0 {
        List::Surfaces
    } else {
        List::Contacts
    }
}

/// Those of two bodies that can be pushed.
pub fn pushed(pair: [u32; 2], bodies: &[Body]) -> [Option<u32>; 2] {
    pair.map(|i| (bodies[i as usize].kind == Kind::Dynamic).then_some(i))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look random and are the same every time.
    pub struct Dice(pub u64);

    impl Dice {
        pub fn below(&mut self, n: u32) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as u32) % n
        }
    }

    /// No body may be pushed twice in a colour, and every place must be right.
    fn check(graph: &Graph, alive: &[(u32, [Option<u32>; 2], u32, u32)]) {
        for (colour, lists) in graph.colours().iter().enumerate() {
            let mut seen = std::collections::HashSet::new();
            for (place, &index) in lists.contacts.iter().enumerate() {
                let one = alive.iter().find(|a| a.0 == index).unwrap();
                assert_eq!((one.2, one.3), (colour as u32, place as u32));
                if colour != OVERFLOW {
                    for body in one.1.into_iter().flatten() {
                        assert!(seen.insert(body), "body {body} twice in colour {colour}");
                    }
                }
            }
        }
        let all: usize = graph.colours().iter().map(|c| c.contacts.len()).sum();
        assert_eq!(all, alive.len());
    }

    #[test]
    fn no_body_is_pushed_twice_in_a_colour() {
        let (mut graph, mut dice) = (Graph::default(), Dice(7));
        let mut alive = Vec::new();
        for index in 0..4000 {
            if dice.below(3) == 0 && !alive.is_empty() {
                let gone: (u32, _, u32, u32) =
                    alive.swap_remove(dice.below(alive.len() as u32) as usize);
                if let Some(moved) = graph.remove(List::Contacts, gone.2, gone.3, gone.1) {
                    alive.iter_mut().find(|a| a.0 == moved).unwrap().3 = gone.3;
                }
            }
            // Few bodies, so that some have more neighbours than there are colours.
            let a = dice.below(60);
            let b = (a + 1 + dice.below(59)) % 60;
            let bodies = [
                Some(a).filter(|a| a % 5 != 0),
                Some(b).filter(|b| b % 5 != 0),
            ];
            if bodies != [None, None] {
                let (colour, place) = graph.add(List::Contacts, index, bodies);
                alive.push((index, bodies, colour, place));
            }
            if index % 200 == 0 {
                check(&graph, &alive);
            }
        }
        check(&graph, &alive);
        assert!(!graph.colours()[OVERFLOW].contacts.is_empty());
        // Empty again, all colours are free again.
        while let Some(gone) = alive.pop() {
            if let Some(moved) = graph.remove(List::Contacts, gone.2, gone.3, gone.1) {
                alive.iter_mut().find(|a| a.0 == moved).unwrap().3 = gone.3;
            }
        }
        assert!(graph.colours().iter().all(Colour::is_empty));
        assert!(graph.taken.iter().all(|&t| t == 0));
    }

    #[test]
    fn what_touches_the_ground_is_solved_last() {
        let mut graph = Graph::default();
        assert_eq!(graph.add(List::Contacts, 0, [Some(1), Some(2)]), (0, 0));
        assert_eq!(graph.add(List::Joints, 0, [Some(2), Some(3)]), (1, 0));
        let last = OVERFLOW as u32 - 1;
        assert_eq!(graph.add(List::Contacts, 1, [None, Some(1)]), (last, 0));
        assert_eq!(graph.add(List::Surfaces, 2, [None, Some(1)]), (last - 1, 0));
        assert_eq!(graph.add(List::Contacts, 3, [Some(2), None]), (last, 1));
    }
}
