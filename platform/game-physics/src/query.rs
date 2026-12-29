//! Ray casts, shape casts and overlaps.

use crate::shape::{self, finite, pose, vec3, vector};
use crate::types::{Error, Hit, Id, QueryFilter, Shape};
use crate::world::{Kind, World};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::parry::bounding_volume::BoundingVolume as _;
use rapier3d::parry::query::ShapeCastOptions;
use rapier3d::prelude::{Collider, ColliderHandle, QueryFilter as RapierFilter, Ray};

fn unit(direction: Vec3) -> Option<Vec3> {
    let length =
        (direction.x * direction.x + direction.y * direction.y + direction.z * direction.z).sqrt();
    (length.is_finite() && length > 0.0).then(|| {
        Vec3::new(
            direction.x / length,
            direction.y / length,
            direction.z / length,
        )
    })
}

/// The side of a thing that a ray along `direction` meets. Whatever it starts within has none there, and then it is
/// the side towards the start.
fn side(normal: Vec3, direction: Vec3) -> Vec3 {
    if normal == Vec3::ZERO {
        -direction
    } else {
        normal
    }
}

impl World {
    fn allows(
        &self,
        filter: &QueryFilter<'_>,
        handle: ColliderHandle,
        collider: &Collider,
    ) -> bool {
        let Some(&id) = self.owners.get(&handle) else {
            return false;
        };
        !filter.ignore.contains(&id)
            && collider.collision_groups().memberships.bits() & filter.layers != 0
            && (filter.sensors
                || self
                    .entities
                    .get(&id)
                    .is_some_and(|e| e.kind != Kind::Sensor))
    }

    /// The first thing a ray meets within `max_distance`. A ray starting inside
    /// a solid hits it at distance zero, with a normal that points back along the ray.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        filter: &QueryFilter<'_>,
    ) -> Option<Hit> {
        let direction = unit(direction)?;
        if !finite(origin) || max_distance.is_nan() || max_distance < 0.0 {
            return None;
        }
        let allowed = |handle, collider: &Collider| self.allows(filter, handle, collider);
        let pipeline = self
            .rapier
            .query_pipeline_with_filter(RapierFilter::default().predicate(&allowed));
        let ray = Ray::new(vector(origin), vector(direction));
        let (handle, hit) = pipeline.cast_ray_and_get_normal(&ray, max_distance, true)?;
        Some(Hit {
            id: *self.owners.get(&handle)?,
            point: vec3(ray.point_at(hit.time_of_impact)),
            normal: side(vec3(hit.normal), direction),
            distance: hit.time_of_impact,
        })
    }

    /// Where a ray would meet a single body if it were somewhere else, such as where it was a moment
    /// ago. Nothing else is looked at.
    pub fn raycast_moved(
        &self,
        id: Id,
        (position, turn): (Vec3, Quat),
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
    ) -> Option<Hit> {
        let direction = unit(direction)?;
        if !finite(origin) || !finite(position) || max_distance.is_nan() || max_distance < 0.0 {
            return None;
        }
        let entity = self.entities.get(&id)?;
        let collider = self.rapier.colliders.get(entity.collider)?;
        let offset = collider.position_wrt_parent().copied().unwrap_or_default();
        let place = pose(position, turn) * offset;
        let ray = Ray::new(vector(origin), vector(direction));
        let shape = collider.shape();
        let hit = shape.cast_ray_and_get_normal(&place, &ray, max_distance, true)?;
        Some(Hit {
            id,
            point: vec3(ray.point_at(hit.time_of_impact)),
            normal: side(vec3(hit.normal), direction),
            distance: hit.time_of_impact,
        })
    }

    /// The first thing a shape meets when swept without turning.
    pub fn shape_cast(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        direction: Vec3,
        max_distance: f32,
        filter: &QueryFilter<'_>,
    ) -> Result<Option<Hit>, Error> {
        let geometry = shape::build(shape, Vec3::ONE, false)?;
        let direction = unit(direction).ok_or(Error::Invalid("direction"))?;
        if !finite(position) || max_distance.is_nan() || max_distance < 0.0 {
            return Err(Error::Invalid("cast"));
        }
        let allowed = |handle, collider: &Collider| self.allows(filter, handle, collider);
        let pipeline = self
            .rapier
            .query_pipeline_with_filter(RapierFilter::default().predicate(&allowed));
        let options = ShapeCastOptions {
            max_time_of_impact: max_distance,
            target_distance: 0.0,
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
        };
        Ok(pipeline
            .cast_shape(
                &pose(position, turn),
                vector(direction),
                &*geometry,
                options,
            )
            .and_then(|(handle, hit)| {
                Some(Hit {
                    id: *self.owners.get(&handle)?,
                    point: vec3(hit.witness1),
                    normal: vec3(hit.normal1),
                    distance: hit.time_of_impact,
                })
            }))
    }

    /// Everything whose bounds come within `reach` of those of a body, by ascending id.
    pub fn near(&self, id: Id, reach: f32) -> Vec<Id> {
        let entity = self.entities.get(&id);
        let own = entity.and_then(|entity| self.rapier.colliders.get(entity.collider));
        let Some(own) = own.filter(|_| reach.is_finite() && reach >= 0.0) else {
            return Vec::new();
        };
        let area = own.compute_aabb().loosened(reach);
        let queries = self.rapier.query_pipeline();
        let near = queries.intersect_aabb_conservative(area);
        // The tree keeps wider bounds than those of now.
        let near = near.filter(|(_, collider)| collider.compute_aabb().intersects(&area));
        let mut found: Vec<Id> = near
            .filter_map(|(handle, _)| self.owners.get(&handle).copied())
            .filter(|other| *other != id)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    /// All pairs that touch now, without those of sensors.
    pub fn touching(&self) -> impl Iterator<Item = (Id, Id)> + '_ {
        let here = |id| !self.gone.contains(&id);
        let pairs = self.touching.iter();
        let solid = pairs.filter(move |&(&(a, b), &sensor)| !sensor && here(a) && here(b));
        solid.map(|(pair, _)| *pair)
    }

    /// Everything a shape placed here overlaps, by ascending id.
    pub fn overlap(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        filter: &QueryFilter<'_>,
    ) -> Result<Vec<Id>, Error> {
        let geometry = shape::build(shape, Vec3::ONE, false)?;
        if !finite(position) {
            return Err(Error::Invalid("overlap"));
        }
        let allowed = |handle, collider: &Collider| self.allows(filter, handle, collider);
        let pipeline = self
            .rapier
            .query_pipeline_with_filter(RapierFilter::default().predicate(&allowed));
        let mut found: Vec<Id> = pipeline
            .intersect_shape(pose(position, turn), &*geometry)
            .filter_map(|(handle, _)| self.owners.get(&handle).copied())
            .collect();
        found.sort_unstable();
        // Once, however many of its parts or tiles overlap.
        found.dedup();
        Ok(found)
    }
}
