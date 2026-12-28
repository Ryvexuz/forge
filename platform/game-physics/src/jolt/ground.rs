//! Ground of many tiles that come and go, all under one id.

use super::outline::Form;
use super::shape::{Made, upright};
use super::{Entity, Jolt, Kind};
use crate::cover::{Laid, Surface};
use crate::ground::{GroundTile, Post};
use crate::shape::finite;
use crate::types::{BodySpec, BodyType, Error, Id, Shape};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use jolt_bridge::{ALL_DOFS, BodyDesc, BodyId, GROUND, Motion, object_layer};
use std::collections::BTreeMap;

/// A tile of ground: the ground's body and that of what stands on it.
#[derive(Default)]
pub(crate) struct Tiled {
    pub(super) bodies: [Option<BodyId>; 2],
    pub(super) form: Form,
}

impl Jolt {
    pub(crate) fn add_ground(&mut self, id: Id) -> Result<(), Error> {
        if self.contains(id) {
            return Err(Error::Exists(id));
        }
        let usual = BodySpec::new(Shape::Sphere { radius: 1.0 }, BodyType::Static, Vec3::ZERO);
        self.insert(id, Entity::new(Kind::Static, usual.layer, Vec3::ONE));
        self.grounds.insert(id, BTreeMap::new());
        Ok(())
    }

    fn ground_body(
        &mut self,
        id: Id,
        shape: &Made,
        at: Vec3,
        ground: u16,
        surface: Surface,
    ) -> Result<BodyId, Error> {
        let usual = BodySpec::new(Shape::Sphere { radius: 1.0 }, BodyType::Static, Vec3::ZERO);
        self.jolt
            .add(&BodyDesc {
                shape,
                position: at.to_array(),
                rotation: Quat::IDENTITY.to_xyzw(),
                velocity: [0.0; 3],
                spin: [0.0; 3],
                friction: surface.friction,
                restitution: surface.bounce,
                gravity: 0.0,
                linear_damping: 0.0,
                angular_damping: 0.0,
                mass: 1.0,
                inertia: [0.0; 9],
                user: id,
                layer: object_layer(usual.layer.0, Motion::Fixed, false) | ground,
                motion: Motion::Fixed,
                dofs: ALL_DOFS,
                ccd: false,
            })
            .ok_or(Error::Invalid("no room in the Jolt world"))
    }

    pub(crate) fn put_ground_tile(
        &mut self,
        id: Id,
        key: [u32; 2],
        tile: &GroundTile,
        at: Vec3,
    ) -> Result<(), Error> {
        if !finite(at) {
            return Err(Error::Invalid("place of a ground tile"));
        }
        if !self.grounds.contains_key(&id) {
            return Err(Error::Unknown(id));
        }
        self.take_ground_tile(id, key)?;
        let made = tile.jolt()?;
        let mut bodies = [None; 2];
        let shapes = [
            (&made.ground, GROUND, tile.cover.base()),
            (&made.posts, 0, Surface::default()),
        ];
        for (body, (shape, ground, surface)) in bodies.iter_mut().zip(shapes) {
            if let Some(shape) = shape {
                *body = Some(self.ground_body(id, shape, at, ground, surface)?);
            }
        }
        if let Some(body) = bodies[0] {
            self.lay(body, tile, at);
        }
        self.surfaces += usize::from(bodies[0].is_some());
        if let Some(tiles) = self.grounds.get_mut(&id) {
            let mut form = Form::default();
            form.tile = Some((tile.clone(), at));
            tiles.insert(key, Tiled { bodies, form });
        }
        Ok(())
    }

    /// Keeps what the ground of a tile is like, for the tyres, and tells Jolt where it is not
    /// the same everywhere.
    fn lay(&mut self, body: BodyId, tile: &GroundTile, at: Vec3) {
        let size = tile.size();
        if let Some((columns, points)) = tile.cover.grid() {
            let friction: Vec<f32> = points.iter().map(|point| point.friction).collect();
            let bounce: Vec<f32> = points.iter().map(|point| point.bounce).collect();
            self.jolt
                .cover(body, [at.x, at.z], size, columns, &friction, &bounce);
        }
        let cover = tile.cover.clone();
        let laid = Laid {
            cover,
            middle: at,
            size,
        };
        self.covers.insert(body, laid);
    }

    pub(crate) fn put_posts(
        &mut self,
        id: Id,
        key: [u32; 2],
        posts: &[Post],
        at: Vec3,
    ) -> Result<(), Error> {
        if !finite(at) {
            return Err(Error::Invalid("place of posts"));
        }
        let shape = upright(posts)?;
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        if let Some(old) = tiles.get_mut(&key).and_then(|tile| tile.bodies[1].take()) {
            self.wake_neighbours(id);
            self.jolt.remove(old);
        }
        let new = match shape {
            Some(shape) => Some(self.ground_body(id, &shape, at, 0, Surface::default())?),
            None => None,
        };
        if let Some(tiles) = self.grounds.get_mut(&id) {
            let tile = tiles.entry(key).or_default();
            tile.bodies[1] = new;
            tile.form.put_posts(posts, at);
            if tile.bodies == [None; 2] {
                tiles.remove(&key);
            }
        }
        Ok(())
    }

    pub(crate) fn take_ground_tile(&mut self, id: Id, key: [u32; 2]) -> Result<bool, Error> {
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        let Some(tile) = tiles.remove(&key) else {
            return Ok(false);
        };
        self.surfaces -= usize::from(tile.bodies[0].is_some());
        // Those that still touch another tile are seen to in the next step.
        self.wake_neighbours(id);
        for body in tile.bodies.into_iter().flatten() {
            self.covers.remove(&body);
            self.jolt.remove(body);
        }
        Ok(true)
    }
}
