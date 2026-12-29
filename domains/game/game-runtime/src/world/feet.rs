//! Looks for the ground under the feet of figures, so that they stand on steps and slopes. This is
//! only for the eye: where a figure is does not depend on it.

use animation_core::feet::Footing;
use foundation::vec::Vec3;
use game_script::{EntityId, GameHost as _, Ray};
use live_link::level_document::{Body, Shape};

use super::bodies::Bodies;
use super::entities::Entities;
use super::models::Animation;
use super::state::{STEP, World};

/// Figures that one thread does at once.
const TOGETHER: usize = 4;
/// How much of the way to new ground is left after a second, as a power of e.
const FOLLOW: f32 = 14.0;
/// A figure whose soles are further above everything under it is in the air, in metres.
const AIR: f32 = 0.12;
/// The steepest ground that a foot lies flat on, as the upright part of its normal.
const STEEP: f32 = 0.6;
/// How far above its soles one looks for the ground that somebody is in, for a figure of size 1.
const KNEES: f32 = 0.9;
/// Somebody whose soles are deeper than this is in the ground, in metres.
const SUNK: f32 = 0.1;

impl World {
    /// Follows the ground by one step, after everything has moved.
    pub(super) fn step_feet(&mut self) {
        profiler::zone!("feet");
        if !self.party.side.shows {
            return;
        }
        let part = f64::from(1.0 - (-FOLLOW * STEP as f32).exp());
        let ids: Vec<EntityId> = (self.animations.iter())
            .filter(|(_, animation)| animation.has_feet())
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.watch_depth(id);
        }
        let under = Under {
            entities: &self.entities,
            bodies: &self.bodies,
        };
        let all = self.animations.iter_mut();
        let mut all: Vec<_> = all.filter(|(_, animation)| animation.has_feet()).collect();
        self.pool.change(&mut all, TOGETHER, |(id, animation)| {
            let ground = under.ground_of(**id, animation);
            animation.follow_ground(&ground, part);
        });
    }

    /// See [`Under::stands`].
    pub(super) fn stands(&self, id: EntityId) -> (EntityId, f32) {
        let (entities, bodies) = (&self.entities, &self.bodies);
        Under { entities, bodies }.stands(id)
    }

    /// How deep a figure is in the ground, if each of its feet is.
    pub(super) fn sunk(&self, id: EntityId) -> Option<f32> {
        let (entity, animation) = (self.entities.get(id)?, self.animations.get(&id)?);
        let at = entity.world();
        // Somebody who lies there does not stand on anything.
        if at.rotation.rotate_vec(Vec3::Y).y < 0.95 {
            return None;
        }
        let (body, soles) = self.stands(id);
        let mut least = None;
        for (spot, _) in animation.feet() {
            let place = at.translation + at.rotation.rotate_vec(spot * at.scale);
            let above = KNEES * at.scale.y;
            let hit = self.raycast(Ray {
                origin: Vec3::new(place.x, soles + above, place.z),
                direction: Vec3::Y * -1.0,
                max_distance: above,
                ignore: Some(body),
            })?;
            let stands = matches!(self.bodies.kind(hit.entity), Some(Body::Character { .. }));
            let deep = hit.point.y - soles;
            if stands || hit.distance <= 0.0 || deep < SUNK {
                return None;
            }
            least = Some(least.map_or(deep, |least: f32| least.min(deep)));
        }
        least
    }
}

/// What feet ask the world, on any thread.
#[derive(Clone, Copy)]
struct Under<'a> {
    entities: &'a Entities,
    bodies: &'a Bodies,
}

impl Under<'_> {
    /// The character that a figure belongs to, or else the figure itself, and how high the ground
    /// is that it stands on when that is level: at the lower end of the character, or else where
    /// the figure is.
    fn stands(self, id: EntityId) -> (EntityId, f32) {
        let above = |id: &EntityId| self.entities.get(*id).and_then(|entity| entity.parent);
        let character = |id: EntityId| {
            let entity = self.entities.get(id)?;
            let collider = entity.components.collider.as_ref()?;
            let (Body::Character { .. }, Shape::Capsule { height, .. }) =
                (collider.body, &collider.shape)
            else {
                return None;
            };
            let at = entity.world();
            let down = (collider.offset[1] - height * 0.5) * at.scale.y;
            Some((id, at.translation.y + down))
        };
        let own = self.entities.get(id);
        let own = own.map_or(0.0, |entity| entity.world().translation.y);
        let mut line = std::iter::successors(Some(id), above);
        line.find_map(character).unwrap_or((id, own))
    }

    /// What is under each foot, or nothing at all in the air.
    fn ground_of(self, id: EntityId, animation: &Animation) -> Vec<Footing> {
        let Some(entity) = self.entities.get(id) else {
            return Vec::new();
        };
        let at = entity.world();
        let (body, soles) = self.stands(id);
        let base = Vec3::new(at.translation.x, soles, at.translation.z);
        let up = at.rotation.rotate_vec(Vec3::Y);
        let (size, spots) = (at.scale.y, animation.feet());
        if up.y < 0.95 || size <= 0.0 {
            return Vec::new();
        }
        let own = self.entities.own_things(body);
        let below = |spot: Vec3, reach: f32| {
            let ray = Ray {
                origin: Vec3::new(spot.x, base.y + reach, spot.z),
                direction: Vec3::Y * -1.0,
                max_distance: 2.0 * reach,
                ignore: None,
            };
            let hit = self.bodies.raycast(ray, &own)?;
            let stands = matches!(self.bodies.kind(hit.entity), Some(Body::Character { .. }));
            (!stands && hit.distance > 0.0).then_some(hit)
        };
        let most = spots.iter().map(|(_, reach)| *reach).fold(0.0, f32::max);
        let mut highest = below(base, most * size).map(|hit| hit.point.y);
        let feet: Vec<_> = (spots.iter())
            .map(|(spot, reach)| {
                let place = at.translation + at.rotation.rotate_vec(*spot * at.scale);
                let hit = below(place, reach * size)?;
                highest = Some(highest.map_or(hit.point.y, |y| y.max(hit.point.y)));
                Some(hit)
            })
            .collect();
        if highest.is_none_or(|y| y < base.y - AIR) {
            return Vec::new();
        }
        let back = at.rotation.conjugate();
        let footing = |hit: Option<game_script::RayHit>| {
            let Some(hit) = hit else {
                return Footing::LEVEL;
            };
            let normal = if hit.normal.y > STEEP {
                back.rotate_vec(hit.normal).to_array().map(f64::from)
            } else {
                [0.0, 1.0, 0.0]
            };
            Footing {
                lift: f64::from((hit.point.y - base.y) / size),
                normal: animation_core::math::Vec3::from_array(normal),
            }
        };
        feet.into_iter().map(footing).collect()
    }
}
