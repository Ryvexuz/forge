//! Islands: bodies that hold each other, directly or over others, so that they fall asleep and wake
//! together. Follows Box3D's `island.c` and `solver_set.c` (MIT, © Erin Catto).
//!
//! Every dynamic body is in one, alone if it touches nothing that moves. What stands or moves by
//! itself is in none, so two heaps on one floor sleep apart. Islands join as soon as two of their
//! bodies touch. Whether one fell apart is only looked at when something in it could sleep, because
//! that means walking all of it.

use crate::NONE;
use crate::body::Body;

#[derive(Debug, Clone, Default)]
pub struct Island {
    pub bodies: Vec<u32>,
    /// Something in it let go of something else, so it may be several by now.
    pub parted: bool,
    pub awake: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Islands {
    all: Vec<Island>,
    free: Vec<u32>,
    /// Where each body is in the list of its island.
    place: Vec<u32>,
    /// For splitting: the parent of each body in the tree of those that it is held by, and the bodies.
    parents: Vec<u32>,
    walked: Vec<u32>,
}

impl Islands {
    pub fn get(&self, id: u32) -> &Island {
        &self.all[id as usize]
    }

    pub fn set_awake(&mut self, id: u32, awake: bool) {
        self.all[id as usize].awake = awake;
    }

    /// One more than the highest number of an island.
    pub fn end(&self) -> usize {
        self.all.len()
    }

    /// Something in it let go of something else.
    pub fn part(&mut self, id: u32) {
        self.all[id as usize].parted = true;
    }

    /// Those that have bodies.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &Island)> {
        let all = self.all.iter().enumerate();
        all.filter_map(|(id, island)| (!island.bodies.is_empty()).then_some((id as u32, island)))
    }

    /// An island for one body.
    pub fn add(&mut self, body: u32, bodies: &mut [Body], awake: bool) {
        let id = self.new_island(awake);
        self.put(id, body, bodies);
    }

    /// Takes a body out of its island.
    pub fn remove(&mut self, body: u32, bodies: &mut [Body]) {
        let id = std::mem::replace(&mut bodies[body as usize].island, NONE);
        let island = &mut self.all[id as usize];
        let place = self.place[body as usize];
        island.bodies.swap_remove(place as usize);
        if let Some(&moved) = island.bodies.get(place as usize) {
            self.place[moved as usize] = place;
        }
        island.parted = true;
        if island.bodies.is_empty() {
            self.free.push(id);
        }
    }

    /// Makes one of two. Both must be awake, or both asleep.
    pub fn join(&mut self, a: u32, b: u32, bodies: &mut [Body]) {
        if a == b {
            return;
        }
        debug_assert_eq!(self.get(a).awake, self.get(b).awake);
        // The larger one stays, so that fewer bodies move.
        let more = self.get(b).bodies.len() > self.get(a).bodies.len();
        let (stays, goes) = if more { (b, a) } else { (a, b) };
        let mut moving = std::mem::take(&mut self.all[goes as usize].bodies);
        for &body in &moving {
            self.put(stays, body, bodies);
        }
        moving.clear();
        // It keeps its room for the next one.
        self.all[goes as usize].bodies = moving;
        self.all[stays as usize].parted |= self.all[goes as usize].parted;
        self.free.push(goes);
    }

    /// Makes several of one that has fallen apart. `held` calls its second argument with every body
    /// that holds the first; it may name bodies of no island, and each pair once or twice.
    pub fn split(
        &mut self,
        id: u32,
        bodies: &mut [Body],
        held: impl Fn(&[Body], u32, &mut dyn FnMut(u32)),
    ) {
        let island = &mut self.all[id as usize];
        island.parted = false;
        let awake = island.awake;
        self.walked.clear();
        self.walked.append(&mut island.bodies);
        self.parents.clear();
        self.parents.extend(0..self.walked.len() as u32);
        for (i, &body) in self.walked.iter().enumerate() {
            held(bodies, body, &mut |other| {
                if bodies[other as usize].island == id {
                    let a = root(&mut self.parents, i as u32);
                    let b = root(&mut self.parents, self.place[other as usize]);
                    // The first of the list is the root of all it holds.
                    self.parents[a.max(b) as usize] = a.min(b);
                }
            });
        }
        // Roots come before all others that they hold, so they find their island first. Its number is
        // then kept in place of the parent.
        for i in 0..self.walked.len() {
            let parent = self.parents[i];
            let to = match (i, parent as usize == i) {
                (0, _) => id,
                (_, true) => self.new_island(awake),
                _ => self.parents[parent as usize],
            };
            self.parents[i] = to;
            self.put(to, self.walked[i], bodies);
        }
    }

    fn new_island(&mut self, awake: bool) -> u32 {
        let id = self.free.pop().unwrap_or_else(|| {
            self.all.push(Island::default());
            self.all.len() as u32 - 1
        });
        let island = &mut self.all[id as usize];
        (island.parted, island.awake) = (false, awake);
        id
    }

    fn put(&mut self, id: u32, body: u32, bodies: &mut [Body]) {
        let island = &mut self.all[id as usize];
        bodies[body as usize].island = id;
        if self.place.len() <= body as usize {
            self.place.resize(body as usize + 1, NONE);
        }
        self.place[body as usize] = island.bodies.len() as u32;
        island.bodies.push(body);
    }

    /// Panics if something does not fit together, for tests. With `alone` some may rest in an island
    /// that is awake.
    pub fn check(&self, bodies: &[Body], alone: bool) {
        for (id, island) in self.iter() {
            for (place, &body) in island.bodies.iter().enumerate() {
                assert_eq!(bodies[body as usize].island, id);
                assert_eq!(self.place[body as usize] as usize, place);
                let awake = bodies[body as usize].is_awake();
                assert!(awake == island.awake || alone && !awake);
            }
        }
        for &id in &self.free {
            assert!(self.get(id).bodies.is_empty(), "a free island has bodies");
        }
        let empty = self.all.iter().filter(|i| i.bodies.is_empty()).count();
        assert_eq!(empty, self.free.len(), "an empty island is not free");
    }
}

/// The first of the list that holds `i`, with the way there made shorter.
fn root(parents: &mut [u32], mut i: u32) -> u32 {
    while parents[i as usize] != i {
        let above = parents[parents[i as usize] as usize];
        parents[i as usize] = above;
        i = above;
    }
    i
}
