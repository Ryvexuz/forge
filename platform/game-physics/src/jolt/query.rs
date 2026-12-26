//! Ray casts, shape casts and overlaps.

use super::{Jolt, build, turned, vec3};
use crate::shape::{self, finite, pose, vector};
use crate::types::{Error, Hit, Id, QueryFilter, Shape};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use jolt_bridge::Filter;

/// Further than any world reaches.
const EVERYWHERE: f32 = 1.0e7;

fn unit(direction: Vec3) -> Option<Vec3> {
    let length = direction.length();
    (length.is_finite() && length > 0.0).then(|| direction * (1.0 / length))
}

fn ignored(filter: &QueryFilter<'_>) -> Vec<Id> {
    let mut ignore = filter.ignore.to_vec();
    ignore.sort_unstable();
    ignore
}

fn hit(found: jolt_bridge::Hit) -> Hit {
    Hit {
        id: found.user,
        point: vec3(found.point),
        normal: vec3(found.normal),
        distance: found.distance,
    }
}

impl Jolt {
    pub(crate) fn raycast(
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
        let ignore = ignored(filter);
        let filter = Filter {
            ignore: &ignore,
            layers: filter.layers,
            sensors: filter.sensors,
            fixed_only: false,
        };
        let travel = direction * max_distance.min(EVERYWHERE);
        let found = self
            .jolt
            .cast_ray(origin.to_array(), travel.to_array(), &filter);
        found.map(hit)
    }

    pub(crate) fn raycast_moved(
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
        let (source, offset) = entity.source.as_ref()?;
        // One body alone needs no world: this is the same on both engines.
        let geometry =
            shape::build(source, entity.scale, entity.kind != super::Kind::Dynamic).ok()?;
        let offset = Vec3::new(
            offset.x * entity.scale.x,
            offset.y * entity.scale.y,
            offset.z * entity.scale.z,
        );
        let place = pose(position, turn) * pose(offset, Quat::IDENTITY);
        let ray = rapier3d::prelude::Ray::new(vector(origin), vector(direction));
        let met = geometry.cast_ray_and_get_normal(&place, &ray, max_distance, true)?;
        Some(Hit {
            id,
            point: shape::vec3(ray.point_at(met.time_of_impact)),
            normal: shape::vec3(met.normal),
            distance: met.time_of_impact,
        })
    }

    pub(crate) fn shape_cast(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        direction: Vec3,
        max_distance: f32,
        filter: &QueryFilter<'_>,
    ) -> Result<Option<Hit>, Error> {
        let geometry = build(shape, Vec3::ONE, false)?;
        let direction = unit(direction).ok_or(Error::Invalid("direction"))?;
        if !finite(position) || max_distance.is_nan() || max_distance < 0.0 {
            return Err(Error::Invalid("cast"));
        }
        let ignore = ignored(filter);
        let filter = Filter {
            ignore: &ignore,
            layers: filter.layers,
            sensors: filter.sensors,
            fixed_only: false,
        };
        let travel = direction * max_distance.min(EVERYWHERE);
        let found = self.jolt.cast_shape(
            &geometry,
            position.to_array(),
            turned(turn),
            travel.to_array(),
            &filter,
        );
        Ok(found.map(hit))
    }

    pub(crate) fn near(&self, id: Id, reach: f32) -> Vec<Id> {
        let own = self.entities.get(&id).and_then(super::Entity::body);
        let Some(own) = own.filter(|_| reach.is_finite() && reach >= 0.0) else {
            return Vec::new();
        };
        let [low, high] = self.jolt.bounds(own);
        let mut found = self
            .jolt
            .within(low.map(|x| x - reach), high.map(|x| x + reach));
        found.retain(|&other| other != id);
        found
    }

    pub(crate) fn touching(&self) -> impl Iterator<Item = (Id, Id)> + '_ {
        let pairs = self.touching.iter();
        pairs.filter(|(_, sensor)| !**sensor).map(|(pair, _)| *pair)
    }

    pub(crate) fn overlap(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        filter: &QueryFilter<'_>,
    ) -> Result<Vec<Id>, Error> {
        let geometry = build(shape, Vec3::ONE, false)?;
        if !finite(position) {
            return Err(Error::Invalid("overlap"));
        }
        let ignore = ignored(filter);
        let filter = Filter {
            ignore: &ignore,
            layers: filter.layers,
            sensors: filter.sensors,
            fixed_only: false,
        };
        Ok(self
            .jolt
            .overlap(&geometry, position.to_array(), turned(turn), &filter))
    }
}
