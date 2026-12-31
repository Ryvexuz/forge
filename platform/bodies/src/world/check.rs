//! Whether everything fits together, for tests.

use super::contacts::near;
use super::*;
use crate::contact::flag as contact;

impl World {
    /// Goes through all lists, islands, colours and trees. Slow.
    ///
    /// # Panics
    /// If something does not fit.
    pub fn check(&self) {
        self.check_bodies();
        self.check_contacts();
        self.check_joints();
        self.check_passing();
        self.islands.check(&self.bodies, self.config.rest_alone);
        for (_, island) in self.islands.iter() {
            // Whatever touches is in one island, whether it still holds together or not.
            for &body in &island.bodies {
                let id = self.bodies[body as usize].island;
                for touched in self.touched(body) {
                    let other = &self.bodies[touched as usize];
                    assert!(other.island == NONE || other.island == id);
                }
            }
        }
    }

    fn touched(&self, body: u32) -> impl Iterator<Item = u32> {
        let contacts = self.bodies[body as usize].contacts.iter();
        let contacts = contacts.map(|&c| &self.contacts[c as usize]);
        let touching = contacts.filter(|c| c.is_touching() && c.flags & contact::SENSOR == 0);
        touching.map(move |c| c.bodies[usize::from(c.bodies[0] == body)])
    }

    fn check_bodies(&self) {
        for (place, &body) in self.awake.iter().enumerate() {
            assert_eq!(self.bodies[body as usize].awake as usize, place);
        }
        let mut awake = 0;
        for (id, body) in self.bodies() {
            awake += usize::from(body.is_awake());
            assert_eq!(body.island != NONE, body.kind == Kind::Dynamic);
            assert!(body.kind != Kind::Static || !body.is_awake());
            assert!(body.pose.at.is_finite() && body.velocity.is_finite() && body.spin.is_finite());
            for &index in &body.colliders {
                let collider = &self.colliders[index as usize];
                assert_eq!(collider.body, id.index);
                assert_eq!(collider.generation % 2, 1);
                assert_eq!(self.broad.area(collider.leaf), collider.fat);
                let is = near(&collider.shape, &body.pose);
                let out = [collider.fat.min - is.min, is.max - collider.fat.max];
                let out = out.iter().fold(0.0f32, |m, d| m.max(d.x).max(d.y).max(d.z));
                // The sides of a box are rounded by as much as the farthest of what they were added up from.
                let far = is.min.abs().max(is.max.abs()).length();
                let rounded = 4.0 * f32::EPSILON * (1.0 + body.pose.at.length().max(far));
                assert!(out <= rounded, "{out} outside of its box in the tree");
                let item = self.broad.tree(body.kind).item(collider.leaf >> 2);
                assert_eq!(item, index, "another collider has its leaf");
            }
        }
        assert_eq!(awake, self.awake.len());
        for &free in &self.free_bodies {
            let body = &self.bodies[free as usize];
            assert_eq!(body.generation % 2, 0);
            assert!(body.contacts.is_empty() && body.colliders.is_empty());
        }
        let leaves: usize = self.broad.trees().iter().map(|tree| tree.len()).sum();
        let colliders = self.colliders.iter().filter(|c| c.generation % 2 == 1);
        assert_eq!(leaves, colliders.count());
    }

    fn check_joints(&self) {
        let mut held = 0;
        for (index, joint) in self.joints.iter().enumerate() {
            if joint.generation % 2 == 0 {
                assert_eq!(joint.colour, NONE);
                continue;
            }
            let mut awake = false;
            let mut islands = Vec::new();
            for (body, place) in joint.bodies.into_iter().zip(joint.in_body) {
                if let Some(body) = self.bodies.get(body as usize) {
                    assert_eq!(body.joints[place as usize] as usize, index);
                    awake |= body.kind == Kind::Dynamic && body.is_awake();
                    islands.extend(Some(body.island).filter(|&island| island != NONE));
                }
            }
            assert!(
                islands.windows(2).all(|two| two[0] == two[1]),
                "a joint across islands"
            );
            assert_eq!(joint.colour != NONE, awake);
            if awake {
                let colour = &self.graph.colours()[joint.colour as usize];
                assert_eq!(colour.joints[joint.place as usize] as usize, index);
                held += 1;
            }
        }
        let all: usize = self.graph.colours().iter().map(|c| c.joints.len()).sum();
        assert_eq!(all, held, "the graph has a joint that is not solved");
    }

    fn check_contacts(&self) {
        let (mut held, mut tied) = (0, 0);
        for (index, one) in self.contacts.iter().enumerate() {
            let index = index as u32;
            if one.colliders[0] == NONE {
                assert!(!self.awake_contacts.has(index) && one.colour == NONE);
                continue;
            }
            assert!(self.broad.tied(one.colliders), "it would be found again");
            assert!(!self.passing.has(one.bodies[0], one.bodies[1]));
            tied += 1;
            for side in 0..2 {
                let owner = &self.bodies[one.bodies[side] as usize];
                assert_eq!(owner.contacts[one.in_body[side] as usize], index);
                let collider = &self.colliders[one.colliders[side] as usize];
                assert_eq!(collider.body, one.bodies[side]);
                assert_eq!(collider.generation % 2, 1);
            }
            let bodies = one.bodies.map(|b| &self.bodies[b as usize]);
            let awake = bodies.iter().any(|b| b.is_awake());
            assert_eq!(self.awake_contacts.has(index), awake);
            let solid = one.is_touching() && one.flags & contact::SENSOR == 0;
            if solid {
                let rests = |b: &Body| self.islands.get(b.island).awake;
                let slept = |b: &Body| b.kind == Kind::Dynamic && !b.is_awake() && !rests(b);
                assert!(
                    !awake || !bodies.iter().any(|b| slept(b)),
                    "touched, yet asleep"
                );
            }
            let solved = solid && awake;
            assert_eq!(one.colour != NONE, solved);
            held += usize::from(solved);
            if solved {
                let colour = &self.graph.colours()[one.colour as usize];
                let place = one.place as usize;
                let lists = [&colour.contacts, &colour.surfaces];
                assert!(lists.iter().any(|l| l.get(place) == Some(&index)));
            }
        }
        let colours = self.graph.colours().iter();
        let all: usize = colours.map(|c| c.contacts.len() + c.surfaces.len()).sum();
        assert_eq!(all, held, "the graph has a contact that is not solved");
        let free = self.contacts.iter().filter(|c| c.colliders[0] == NONE);
        assert_eq!(free.count(), self.free_contacts.len());
        assert_eq!(self.broad.count_tied(), tied, "a pair without a contact");
    }
}
