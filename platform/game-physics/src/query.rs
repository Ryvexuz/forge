//! Ray casts, shape casts and overlaps.

use crate::shape::{self, around, finite, pose};
use crate::types::{Error, Hit, Id, QueryFilter, Shape};
use crate::world::World;
use bodies::cast::Cast;
use bodies::collider::Collider;
use bodies::math::Aabb;
use foundation::quat::Quat;
use foundation::vec::Vec3;

fn unit(direction: Vec3) -> Option<Vec3> {
    direction.try_normalize(0.0).filter(|way| way.is_finite())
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
    /// Whose collider it is.
    pub(crate) fn owner(&self, collider: &Collider) -> Id {
        self.engine.space().bodies[collider.body as usize].user
    }

    fn allows(&self, filter: &QueryFilter<'_>, collider: &Collider) -> bool {
        collider.filter.is & filter.layers != 0
            && (filter.sensors || !collider.sensor)
            && (filter.ignore.is_empty() || !filter.ignore.contains(&self.owner(collider)))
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
        let space = self.engine.space();
        let found = space.ray(origin, direction, max_distance, |_, collider| {
            self.allows(filter, collider)
        })?;
        Some(Hit {
            id: self.owner(&space.colliders[found.collider as usize]),
            point: found.hit.point,
            normal: side(found.hit.normal, direction),
            distance: found.hit.part,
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
        let place = pose(position, turn);
        let mut first: Option<Hit> = None;
        for (body, shift) in self.entities.get(&id)?.bodies() {
            let place = place.then(&shift);
            let colliders = self.engine.colliders_of(body);
            for collider in colliders.filter_map(|one| self.engine.collider(one)) {
                let most = first.map_or(max_distance, |hit| hit.distance);
                let hit = collider.shape.ray_at(&place, origin, direction, most);
                let hit = hit.map(|hit| Hit {
                    id,
                    point: hit.point,
                    normal: side(hit.normal, direction),
                    distance: hit.part,
                });
                first = hit.or(first);
            }
        }
        first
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
        let (space, place) = (self.engine.space(), pose(position, turn));
        let allowed = |_, collider: &Collider| self.allows(filter, collider);
        let mut first: Option<Hit> = None;
        for part in geometry.0.iter() {
            let most = first.map_or(max_distance, |hit| hit.distance);
            let cast = Cast::new(direction, most);
            let found = space.cast(&part.solid, &place.then(&part.pose), &cast, allowed);
            let hit = found.map(|found| Hit {
                id: self.owner(&space.colliders[found.collider as usize]),
                point: found.hit.point,
                normal: found.hit.normal,
                distance: found.hit.part,
            });
            first = hit.or(first);
        }
        Ok(first)
    }

    /// The box around all of an entity. Ground has none.
    pub(crate) fn around(&self, id: Id) -> Option<Aabb> {
        let bodies = self.entities.get(&id)?.bodies();
        let boxes = bodies.flat_map(|(body, _)| {
            let place = self.engine.body(body).map(|body| body.pose);
            let colliders = self.engine.colliders_of(body);
            let colliders = colliders.filter_map(|one| self.engine.collider(one));
            colliders.filter_map(move |one| Some(around(&one.shape, &place?)))
        });
        boxes.reduce(Aabb::union)
    }

    /// Everything whose bounds come within `reach` of those of a body, by ascending id.
    pub fn near(&self, id: Id, reach: f32) -> Vec<Id> {
        let area = self.around(id);
        let Some(area) = area.filter(|_| reach.is_finite() && reach >= 0.0) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let space = self.engine.space();
        space.in_box(&area.expand(reach), |_, _| true, &mut found);
        let mut found = self.owners(&found);
        found.retain(|&other| other != id);
        found
    }

    /// Whose these colliders are, each once and in rising order.
    fn owners(&self, colliders: &[u32]) -> Vec<Id> {
        let space = self.engine.space();
        let owner = |&index: &u32| self.owner(&space.colliders[index as usize]);
        let mut owners: Vec<Id> = colliders.iter().map(owner).collect();
        owners.sort_unstable();
        owners.dedup();
        owners
    }

    /// All pairs that touch now, without those of sensors.
    pub fn touching(&self) -> impl Iterator<Item = (Id, Id)> + '_ {
        let here = |id| !self.gone.contains(&id);
        let solid = self.touching.iter().filter(|(_, two)| !two.sensor);
        solid
            .map(|(pair, _)| *pair)
            .filter(move |&(a, b)| here(a) && here(b))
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
        let (space, place) = (self.engine.space(), pose(position, turn));
        let (mut all, mut found) = (Vec::new(), Vec::new());
        for part in geometry.0.iter() {
            let allowed = |_, collider: &Collider| self.allows(filter, collider);
            space.overlaps(
                &part.solid,
                &place.then(&part.pose),
                0.0,
                allowed,
                &mut found,
            );
            all.append(&mut found);
        }
        Ok(self.owners(&all))
    }
}
