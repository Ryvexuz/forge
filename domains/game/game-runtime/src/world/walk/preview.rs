//! The surfaces of a level that is not running, for an editor to show them. It keeps what it
//! built, so that a change to the level builds only the tiles that it touches.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::Mesh;
use game_script::space::place;
use live_link::level_document::{
    Body, Collider, LevelDocument, NavLink, NavSize, NavVolume, ResolvedEntity, Shape, Terrain,
};
use navigation::NavMesh;

use super::super::ground::Ground;
use super::super::state::TERRAIN_ENTITY;
use super::{Change, NavDrawing, apply, areas_of, ground, meshes};

/// Everything about an entity that the surfaces depend on.
#[derive(PartialEq)]
struct Part {
    /// Only if it is something to stand on or walk around.
    collider: Option<Collider>,
    at: Transform,
    /// The model it collides as, to notice when that was read.
    mesh: usize,
    link: Option<NavLink>,
    volume: Option<NavVolume>,
}

/// The walkable surfaces of a level as it is in the editor. Everything that is in it from the
/// start counts, also in a level that is played in parts.
#[derive(Default)]
pub struct NavPreview {
    threads: usize,
    sizes: Vec<NavSize>,
    areas: BTreeMap<String, u8>,
    meshes: Vec<NavMesh>,
    parts: BTreeMap<u64, Part>,
    terrain: Option<Terrain>,
}

impl NavPreview {
    /// `threads` is how many build tiles at a time.
    pub fn new(threads: usize) -> Self {
        Self {
            threads,
            ..Self::default()
        }
    }

    /// The number of each area type of the level, the ordinary ground among them.
    pub fn areas(&self) -> &BTreeMap<String, u8> {
        &self.areas
    }

    pub fn sizes(&self) -> &[NavSize] {
        &self.sizes
    }

    /// Brings the surfaces up to date with `level`. `model` gives the triangles of a model of
    /// the asset table, once they are read.
    pub fn update(
        &mut self,
        level: &LevelDocument,
        model: impl Fn(&str) -> Option<Arc<Mesh>>,
    ) -> Result<(), String> {
        let areas = areas_of(&level.world).0;
        if level.world.navigation != self.sizes || areas != self.areas {
            self.sizes = level.world.navigation.clone();
            self.areas = areas;
            self.meshes = meshes(&self.sizes, self.threads)?;
            self.parts.clear();
            self.terrain = None;
        }
        if self.sizes.is_empty() {
            return Ok(());
        }
        let entities = level.resolve().map_err(|e| format!("navigation: {e}"))?;
        let places = places(&entities);

        if level.terrain != self.terrain {
            let change = level
                .terrain
                .as_ref()
                // The game does not walk on large ground either.
                .filter(|terrain| terrain.file.is_none())
                .map(|terrain| Arc::new(ground::terrain(&Ground::new(terrain), None)));
            apply(&mut self.meshes, &Change::Source(TERRAIN_ENTITY, change))?;
            self.terrain.clone_from(&level.terrain);
        }

        let mut there = BTreeSet::new();
        for entity in &entities {
            let parts = &entity.components;
            let walks = parts.walker.is_some();
            let collider = parts.collider.clone().filter(|collider| {
                !walks && matches!(collider.body, Body::Static | Body::Kinematic)
            });
            if collider.is_none() && parts.nav_link.is_none() && parts.nav_volume.is_none() {
                continue;
            }
            let mesh = match collider.as_ref().map(|collider| &collider.shape) {
                Some(Shape::Mesh(asset)) => model(asset),
                _ => None,
            };
            let part = Part {
                collider,
                at: places.get(&entity.id).copied().unwrap_or(entity.transform),
                mesh: mesh.as_ref().map_or(0, |mesh| Arc::as_ptr(mesh) as usize),
                link: parts.nav_link.clone(),
                volume: parts.nav_volume.clone(),
            };
            there.insert(entity.id);
            let old = self.parts.get(&entity.id);
            if old == Some(&part) {
                continue;
            }
            let id = entity.id;
            let geometry = part
                .collider
                .as_ref()
                .and_then(|collider| ground::solid(collider, part.at, mesh.as_deref()))
                .map(Arc::new);
            let link = part
                .link
                .as_ref()
                .map(|link| ground::link(link, part.at, &self.areas));
            let volume = part
                .volume
                .as_ref()
                .map(|volume| ground::volume(volume, part.at, &self.areas));
            for change in [
                Change::Source(id, geometry),
                Change::Link(id, link),
                Change::Volume(id, volume),
            ] {
                apply(&mut self.meshes, &change)?;
            }
            self.parts.insert(id, part);
        }
        let gone: Vec<u64> = (self.parts.keys().copied())
            .filter(|id| !there.contains(id))
            .collect();
        for id in gone {
            self.parts.remove(&id);
            for change in [
                Change::Source(id, None),
                Change::Link(id, None),
                Change::Volume(id, None),
            ] {
                apply(&mut self.meshes, &change)?;
            }
        }
        for mesh in &mut self.meshes {
            if let Some((_, why)) = mesh.rebuild().failed.first() {
                return Err(format!("navigation: {why}"));
            }
        }
        Ok(())
    }

    /// The surfaces and links of one size. `None` if the level has no such size.
    pub fn drawing(&self, size: usize) -> Option<NavDrawing> {
        let mesh = self.meshes.get(size)?;
        let mut drawing = NavDrawing::default();
        for (_, area, corners) in mesh.polygons() {
            for pair in corners.windows(2).skip(1) {
                drawing
                    .triangles
                    .push(([corners[0], pair[0], pair[1]], area));
            }
        }
        for (&id, part) in &self.parts {
            if let Some(line) = &part.link {
                let link = ground::link(line, part.at, &self.areas);
                let ends: (Vec3, Vec3) = (link.start, link.end);
                drawing
                    .links
                    .push((ends.0, ends.1, mesh.link_is_connected(id)));
            }
        }
        Some(drawing)
    }
}

/// Where every entity is in the level, by the rule of the running game.
fn places(entities: &[ResolvedEntity]) -> BTreeMap<u64, Transform> {
    let by_id: BTreeMap<u64, &ResolvedEntity> =
        entities.iter().map(|entity| (entity.id, entity)).collect();
    let mut places = BTreeMap::new();
    for entity in entities {
        // The chain up to the first one whose place is known already, then down again.
        let mut chain = Vec::new();
        let mut next = Some(entity);
        while let Some(at) = next {
            if places.contains_key(&at.id) || chain.len() > entities.len() {
                break;
            }
            chain.push(at);
            next = at.parent.and_then(|id| by_id.get(&id).copied());
        }
        for at in chain.into_iter().rev() {
            let above = at.parent.and_then(|id| places.get(&id).copied());
            let world = above.map_or(at.transform, |above| place(above, at.transform));
            places.insert(at.id, world);
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use live_link::level_document::{Entity, Terrain};

    use super::*;

    fn level() -> LevelDocument {
        let mut level = LevelDocument::new("Preview");
        level.world.navigation = vec![NavSize {
            name: None,
            radius: 0.4,
            height: 1.8,
            climb: 0.35,
            slope: 50.0,
            cell: None,
        }];
        level.terrain = Some(Terrain::flat(20.0));
        level
    }

    /// The height and area of the surface over a place, if there is one.
    fn under(preview: &NavPreview, x: f32, z: f32) -> Option<(f32, u8)> {
        let drawing = preview.drawing(0)?;
        let mut found: Option<(f32, u8)> = None;
        for ([a, b, c], area) in drawing.triangles {
            let side = |p: Vec3, q: Vec3| (q.x - p.x) * (z - p.z) - (q.z - p.z) * (x - p.x);
            let sides = [side(a, b), side(b, c), side(c, a)];
            if sides.iter().all(|&s| s >= 0.0) || sides.iter().all(|&s| s <= 0.0) {
                let height = a.y.max(b.y).max(c.y);
                if found.is_none_or(|(best, _)| height < best) {
                    found = Some((height, area));
                }
            }
        }
        found
    }

    #[test]
    fn the_surface_follows_the_level_through_changes() {
        let mut level = level();
        let mut preview = NavPreview::new(2);
        let update = |preview: &mut NavPreview, level: &LevelDocument| {
            preview.update(level, |_| None).unwrap();
        };
        update(&mut preview, &level);
        assert!(under(&preview, 0.0, 0.0).is_some());
        assert!(under(&preview, 5.0, 5.0).is_some());

        // A wall in the middle, as high as a walker: no ground there at floor level.
        let mut wall = Entity::new("Wall", Default::default()).at([0.0, 1.5, 0.0]);
        let live_link::level_document::Content::Own(parts) = &mut wall.content else {
            unreachable!()
        };
        parts.collider = Some(Collider::new(Shape::Box([2.0, 3.0, 2.0]), Body::Static));
        level.entities.insert(1, wall);
        update(&mut preview, &level);
        assert!(under(&preview, 0.0, 0.0).is_none_or(|(height, _)| height > 2.0));
        assert!(under(&preview, 5.0, 5.0).is_some());

        // Moved away, the ground comes back there and goes at the new place.
        level.entities.get_mut(&1).unwrap().transform.translation = Vec3::new(5.0, 1.5, 5.0);
        update(&mut preview, &level);
        assert!(under(&preview, 0.0, 0.0).is_some_and(|(height, _)| height < 1.0));
        assert!(under(&preview, 5.0, 5.0).is_none_or(|(height, _)| height > 2.0));

        level.entities.remove(&1);
        update(&mut preview, &level);
        assert!(under(&preview, 5.0, 5.0).is_some_and(|(height, _)| height < 1.0));

        level.world.navigation.clear();
        update(&mut preview, &level);
        assert_eq!(preview.drawing(0), None);
    }
}
