//! The shapes of the world as `parry` has them, for what Jolt is not asked about: characters walk
//! by sweeping and measuring these, the same way as on Rapier. Each is made when first wanted.

use super::{Entity, Jolt, Kind, vec3};
use crate::ground::{GroundTile, Post, upright};
use crate::shape::{self, pose};
use crate::types::{Id, Layer};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::parry::shape::{Shape, SharedShape};
use rapier3d::prelude::{Aabb, BoundingVolume, Pose};
use std::sync::OnceLock;

/// One shape that a character can meet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meets {
    /// The shape of a body, or one of the parts of a body of parts.
    Part(Id, u32),
    /// A tile of the ground, or what stands on it.
    Tile(Id, [u32; 2], bool),
}

impl Meets {
    pub(super) fn id(self) -> Id {
        match self {
            Self::Part(id, _) | Self::Tile(id, ..) => id,
        }
    }
}

/// The shapes of a body, each at its place in it. A part that would not build is left out.
pub(super) type Outline = Vec<Option<(Pose, SharedShape)>>;

/// The parry side of one tile of ground.
#[derive(Default)]
pub(super) struct Form {
    pub(super) tile: Option<(GroundTile, Vec3)>,
    /// What stands on it, if that was put there on its own.
    pub(super) posts: Option<(Vec<Post>, Vec3)>,
    made: OnceLock<Option<SharedShape>>,
}

impl Form {
    pub(super) fn put_posts(&mut self, posts: &[Post], at: Vec3) {
        self.posts = Some((posts.to_vec(), at));
        self.made = OnceLock::new();
    }

    fn shape(&self, posts: bool) -> Option<(Pose, &SharedShape)> {
        let place = |at: Vec3| pose(at, Quat::IDENTITY);
        match (posts, &self.tile, &self.posts) {
            (false, Some((tile, at)), _) => Some((place(*at), &tile.rapier().ok()?.0)),
            (true, _, Some((posts, at))) => {
                let made = self.made.get_or_init(|| upright(posts).ok().flatten());
                Some((place(*at), made.as_ref()?))
            }
            (true, Some((tile, at)), None) => Some((place(*at), tile.rapier().ok()?.1.as_ref()?)),
            _ => None,
        }
    }
}

impl Jolt {
    /// Whether bodies of these two layers meet.
    pub(super) fn meet(&self, a: Layer, b: Layer) -> bool {
        let row = |l: Layer| self.config.layers.row(l);
        row(a) & b.bit() != 0 && row(b) & a.bit() != 0
    }

    /// The ids of what may reach into `area`, in order.
    pub(super) fn within(&self, area: Aabb) -> Vec<Id> {
        let ends = [area.mins, area.maxs].map(|v| shape::vec3(v).to_array());
        let mut found = self.jolt.within(ends[0], ends[1]);
        found.sort_unstable();
        found.dedup();
        found
    }

    pub(super) fn outline<'a>(&self, id: Id, entity: &'a Entity) -> &'a Outline {
        entity.outline.get_or_init(|| {
            if let Some(character) = self.characters.get(&id) {
                let (capsule, offset) = character.geometry();
                return vec![Some((
                    pose(offset, Quat::IDENTITY),
                    SharedShape::new(capsule),
                ))];
            }
            let Some((source, offset)) = &entity.source else {
                let Some(parts) = &entity.parts else {
                    return Vec::new();
                };
                let made = parts.places.iter().zip(&parts.shapes);
                return made
                    .map(|(&(place, turn), source)| {
                        let shape = shape::build(source, Vec3::ONE, false).ok()?;
                        Some((pose(place, turn), shape))
                    })
                    .collect();
            };
            let scale = entity.scale;
            let offset = Vec3::new(offset.x * scale.x, offset.y * scale.y, offset.z * scale.z);
            let made = shape::build(source, scale, entity.kind != Kind::Dynamic).ok();
            vec![made.map(|shape| (pose(offset, Quat::IDENTITY), shape))]
        })
    }

    /// Where the body that an outline hangs on is.
    fn base(&self, entity: &Entity) -> Option<Pose> {
        if let Some(parts) = &entity.parts {
            return Some(pose(parts.at.0, parts.at.1));
        }
        let state = self.jolt.state(entity.body()?);
        Some(pose(vec3(state.position), Quat::from_xyzw(state.rotation)))
    }

    /// Calls `found` with each shape of `id` that reaches into `area`.
    pub(super) fn shapes_within<'a>(
        &'a self,
        id: Id,
        area: Aabb,
        mut found: impl FnMut(Meets, Pose, &'a dyn Shape, Aabb),
    ) {
        let mut look = |handle, pose: Pose, shape: &'a SharedShape| {
            let bounds = shape.compute_aabb(&pose);
            if bounds.intersects(&area) {
                found(handle, pose, &**shape, bounds);
            }
        };
        if let Some(tiles) = self.grounds.get(&id) {
            for (&key, tile) in tiles {
                for posts in [false, true] {
                    if let Some((pose, shape)) = tile.form.shape(posts) {
                        look(Meets::Tile(id, key, posts), pose, shape);
                    }
                }
            }
            return;
        }
        let Some(entity) = self.entities.get(&id) else {
            return;
        };
        let Some(base) = self.base(entity) else {
            return;
        };
        for (n, part) in self.outline(id, entity).iter().enumerate() {
            let there = entity.bodies.get(n).is_some_and(Option::is_some);
            if let Some((place, shape)) = part.as_ref().filter(|_| there) {
                look(Meets::Part(id, n as u32), base * *place, shape);
            }
        }
    }

    /// Where a shape is now, if it is still there.
    pub(super) fn shape_of(&self, meets: Meets) -> Option<(Pose, &dyn Shape)> {
        match meets {
            Meets::Tile(id, key, posts) => {
                let (pose, shape) = self.grounds.get(&id)?.get(&key)?.form.shape(posts)?;
                Some((pose, &**shape))
            }
            Meets::Part(id, n) => {
                let entity = self.entities.get(&id)?;
                entity.bodies.get(n as usize)?.as_ref()?;
                let (place, shape) = self.outline(id, entity).get(n as usize)?.as_ref()?;
                Some((self.base(entity)? * *place, &**shape))
            }
        }
    }
}
