//! Broken things in a game of several players: what the server says about them, and how the
//! computers of players show the same.

use std::collections::{BTreeMap, BTreeSet};

use destruction_kit::{Marks, Told};
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{BodyState, Id, World as Physics};
use game_script::EntityId;

use super::Breaking;

/// Parts of one thing that everybody sees in the same place. Those beyond it fall on every computer
/// by themselves, like crumbs.
const MOST_PARTS: usize = 100;

/// An explosion that reached something broken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blast {
    /// Tells it from others.
    pub count: u32,
    pub at: Vec3,
    pub radius: f32,
    pub speed: f32,
}

/// How something broken is, for others.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    /// Joints that have given way.
    pub joints: Marks,
    /// Pieces that are not there any more.
    pub gone: Marks,
    /// The part that counts as the entity, by its first piece.
    pub main: Option<usize>,
    /// The turns and middles of large loose parts, by their first pieces.
    pub parts: Vec<(usize, Transform)>,
    pub blast: Option<Blast>,
    /// Something gave way or was thrown since the last time.
    pub fresh: bool,
}

/// What a server said about something broken.
#[derive(Clone, Copy, Debug)]
pub struct News<'a> {
    pub joints: &'a Marks,
    pub gone: &'a Marks,
    pub main: Option<usize>,
    /// Loose parts that go where the server says.
    pub guided: &'a BTreeSet<usize>,
    /// An explosion that has not been seen here.
    pub blast: Option<Blast>,
    /// It is not news any more, only found like that.
    pub old: bool,
}

impl Breaking {
    /// How an entity is, or `None` while it is whole. `carried` says whether the entity goes where
    /// its main part goes.
    pub fn outline(&mut self, id: EntityId, carried: bool, physics: &Physics) -> Option<Outline> {
        let broken = self.broken.get(&id)?;
        let mut main = None;
        let mut parts = Vec::new();
        for part in self.destruction.clusters(physics) {
            if part.object != id {
                continue;
            }
            let is_main = broken.main == Some(part.body);
            if is_main {
                main = Some(part.chunk);
            }
            let Some(mass) = self.destruction.mass_of(part.body) else {
                continue;
            };
            let followed = is_main && carried;
            if part.anchored || followed || part.opacity < 1.0 || mass.volume < self.crumb() {
                continue;
            }
            let (at, middle) = (part.transform, DVec3::from_array(mass.centroid));
            let middle = Vec3::new(middle.x as f32, middle.y as f32, middle.z as f32);
            let middle = at.translation + at.rotation.rotate_vec(middle);
            let there = Transform::new(middle, at.rotation, Vec3::ONE);
            parts.push((mass.volume, part.chunk, there));
        }
        parts.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        parts.truncate(MOST_PARTS);
        Some(Outline {
            joints: self.destruction.broken_joints(id)?,
            gone: self.destruction.gone_chunks(id)?,
            main,
            parts: (parts.into_iter())
                .map(|(_, piece, there)| (piece, there))
                .collect(),
            blast: self.blasts.get(&id).copied(),
            fresh: self.fresh.remove(&id),
        })
    }

    /// Broken entities with parts that move or vanish.
    pub fn stirring(&self, physics: &Physics) -> BTreeSet<EntityId> {
        let awake = |body: Id| physics.body(body).is_some_and(|state| !state.sleeping);
        let parts = self.destruction.clusters(physics);
        let gone = self.destruction.removed().iter();
        parts
            .filter(|p| !p.anchored && (p.opacity < 1.0 || awake(p.body)))
            .map(|p| p.object)
            .chain(gone.map(|(object, _)| *object))
            .collect()
    }

    /// Breaks an entity like the server did.
    pub fn follow(
        &mut self,
        id: EntityId,
        news: News<'_>,
        physics: &mut Physics,
    ) -> Result<(), String> {
        self.crack(id, physics)?;
        let told = Told {
            joints: news.joints,
            gone: news.gone,
            guided: news.guided,
            old: news.old,
        };
        let wrong = |e: game_physics::Error| format!("entity {id} cannot break: {e}");
        self.destruction.follow(physics, id, told).map_err(wrong)?;
        self.report();
        let main = {
            let mut parts = self.destruction.clusters(physics);
            let main = parts.find(|p| p.object == id && Some(p.chunk) == news.main);
            main.map(|p| p.body)
        };
        if let Some(broken) = self.broken.get_mut(&id) {
            broken.main = main;
        }
        if let Some(blast) = news.blast.filter(|_| !news.old) {
            let (at, radius, speed) = (blast.at, blast.radius, blast.speed);
            let thrown = self.destruction.throw(physics, id, at, radius, speed);
            thrown.map_err(wrong)?;
        }
        Ok(())
    }

    /// Sends the parts that the server moves on their way: where their middles are, how they are
    /// turned, and whether they jump there.
    pub fn guide(
        &mut self,
        id: EntityId,
        parts: &BTreeMap<usize, (Transform, bool)>,
        physics: &mut Physics,
    ) -> Result<(), String> {
        let guided = self.destruction.guide(physics, id, parts);
        guided.map_err(|e| format!("the parts of entity {id}: {e}"))
    }

    /// How crumbs move that fall here by themselves, to put them back later.
    pub fn loose(&self, physics: &Physics) -> Vec<(Id, BodyState)> {
        let parts = self.destruction.clusters(physics);
        parts
            .filter(|p| !p.anchored && !p.guided && self.is_led(p.object))
            .filter_map(|p| Some((p.body, physics.body(p.body)?)))
            .collect()
    }
}
