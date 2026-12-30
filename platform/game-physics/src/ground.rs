//! Ground of many tiles that come and go, all under one id.

use crate::cover::{Cover, Laid, Surface};
use crate::shape::{capsule, finite, positive};
use crate::types::{Error, Id, Layer};
use crate::world::{Kind, Look, World, material};
use bodies::body::BodyId;
use bodies::collider::Material;
use bodies::math::Pose;
use bodies::shape::{Capsule, Shape as Solid};
use bodies::surface::Height;
use bodies::world::{NewCollider, Weight};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Something upright that stands on a tile, such as the trunk of a tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Post {
    /// Where it comes out of the ground.
    pub at: Vec3,
    pub radius: f32,
    /// To its round top.
    pub height: f32,
}

/// The shape of one tile. Making it takes a while and works on any thread, putting it into a
/// [`World`] is quick. Copies share everything.
#[derive(Clone)]
pub struct GroundTile {
    shape: Arc<Height>,
    size: [f32; 2],
    cover: Cover,
    materials: Arc<[Material]>,
    posts: Arc<[Capsule]>,
}

impl std::fmt::Debug for GroundTile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroundTile").finish_non_exhaustive()
    }
}

impl GroundTile {
    /// `heights` has `columns` values along x for each of the rows along z, and `size` is how far
    /// the tile reaches along both. Its cells are cut as those of [`Shape::Heightfield`].
    /// `is_hole` says for a column and a row of cells whether that cell is missing.
    pub fn new(
        heights: &[f32],
        columns: usize,
        size: [f32; 2],
        is_hole: impl Fn(usize, usize) -> bool,
    ) -> Result<Self, Error> {
        let rows = heights.len().checked_div(columns).unwrap_or(0);
        let sound = rows >= 2 && columns >= 2 && rows * columns == heights.len();
        if !sound || !heights.iter().all(|h| h.is_finite()) {
            return Err(Error::Invalid("ground tile"));
        }
        let size = Vec3::new(positive(size[0])?, 1.0, positive(size[1])?);
        let shape = Height::new(heights, columns, size);
        let shape = shape.map_err(|_| Error::Invalid("ground tile"))?;
        let tile = Self {
            shape: shape.with_holes(is_hole).into(),
            size: [size.x, size.z],
            cover: Cover::Even(Surface::default()),
            materials: Arc::new([]),
            posts: Arc::new([]),
        };
        tile.covered(Cover::Even(Surface::default()))
    }

    fn covered(mut self, cover: Cover) -> Result<Self, Error> {
        let (materials, columns, numbers) = cover.materials();
        let was_even = matches!(self.cover, Cover::Even(_));
        if !(was_even && numbers.is_empty()) {
            let shape = Arc::unwrap_or_clone(self.shape);
            let mixed = if numbers.is_empty() {
                Ok(shape.with_materials(|_, _| 0))
            } else {
                shape.with_mixed_materials(columns, numbers)
            };
            self.shape = mixed.map_err(|_| Error::Invalid("ground surfaces"))?.into();
        }
        self.materials = materials.into();
        self.cover = cover;
        Ok(self)
    }

    /// The tile is like this everywhere.
    pub fn with_surface(self, surface: Surface) -> Result<Self, Error> {
        surface.check()?;
        self.covered(Cover::Even(surface))
    }

    /// The tile is not the same everywhere. `points` reach from edge to edge like the heights, with
    /// `columns` values along x for each row, but there can be fewer or more of them. Between them
    /// it is mixed.
    pub fn with_surfaces(self, columns: usize, points: Vec<Surface>) -> Result<Self, Error> {
        self.covered(Cover::new(columns, points)?)
    }

    /// Puts these on the tile, at places counted from its middle.
    pub fn with_posts(mut self, posts: &[Post]) -> Result<Self, Error> {
        self.posts = upright(posts)?;
        Ok(self)
    }
}

fn upright(posts: &[Post]) -> Result<Arc<[Capsule]>, Error> {
    let each = posts.iter().map(|post| {
        let (radius, height) = (positive(post.radius)?, positive(post.height)?);
        if !finite(post.at) {
            return Err(Error::Invalid("place of a post"));
        }
        // It begins below the ground, so that there is no gap around its round end.
        let top = post.at + Vec3::Y * (height - radius).max(0.0);
        Ok(Capsule {
            a: post.at,
            b: top,
            ..capsule(0.0, radius)
        })
    });
    each.collect()
}

impl World {
    /// Adds fixed ground without any tiles yet.
    pub fn add_ground(&mut self, id: Id) -> Result<(), Error> {
        if self.contains(id) {
            return Err(Error::Exists(id));
        }
        // It has no shape, but joints can hold on to it.
        let body = self.stands(id, Kind::Static, Pose::IDENTITY)?;
        let bodies = vec![(body, Pose::IDENTITY)];
        self.enter(id, Kind::Static, Pose::IDENTITY, bodies);
        self.grounds.insert(id, BTreeMap::new());
        Ok(())
    }

    /// Puts a tile into the ground, with its middle at `at`. `key` is up to the caller. A tile that
    /// has the same one is replaced, and what lies on it stays there if the new one is under it.
    pub fn put_ground_tile(
        &mut self,
        id: Id,
        key: [u32; 2],
        tile: &GroundTile,
        at: Vec3,
    ) -> Result<(), Error> {
        if !finite(at) {
            return Err(Error::Invalid("place of a ground tile"));
        }
        self.take_ground_tile(id, key)?;
        let mut look = self.usual();
        look.material = tile.materials[0];
        let ground = NewCollider {
            materials: tile.materials.to_vec(),
            ..look.on(Solid::Height(tile.shape.clone()), Weight::Density(0.0))
        };
        let ground = self.ground_body(id, at, &[ground])?;
        let laid = Laid {
            cover: tile.cover.clone(),
            middle: at,
            size: tile.size,
        };
        self.covers.insert(ground, laid);
        let posts = self.posts(id, &tile.posts, at)?;
        if let Some(tiles) = self.grounds.get_mut(&id) {
            tiles.insert(key, [Some(ground), posts]);
        }
        Ok(())
    }

    /// Puts other posts on a tile and leaves its ground as it is. There may also be posts under a
    /// key that has no ground.
    pub fn put_posts(
        &mut self,
        id: Id,
        key: [u32; 2],
        posts: &[Post],
        at: Vec3,
    ) -> Result<(), Error> {
        if !finite(at) {
            return Err(Error::Invalid("place of posts"));
        }
        let posts = upright(posts)?;
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        if let Some(old) = tiles.get_mut(&key).and_then(|tile| tile[1].take()) {
            self.engine.remove_body(old)?;
        }
        let new = self.posts(id, &posts, at)?;
        if let Some(tiles) = self.grounds.get_mut(&id) {
            let tile = tiles.entry(key).or_default();
            tile[1] = new;
            if *tile == [None; 2] {
                tiles.remove(&key);
            }
        }
        Ok(())
    }

    /// How things are that say nothing about it.
    fn usual(&self) -> Look {
        let usual = Surface::default();
        Look {
            material: material(usual.friction, usual.bounce),
            filter: self.filter(Layer::default()),
            sensor: false,
        }
    }

    fn posts(&mut self, id: Id, posts: &[Capsule], at: Vec3) -> Result<Option<BodyId>, Error> {
        if posts.is_empty() {
            return Ok(None);
        }
        let look = self.usual();
        let shapes = posts.iter().map(|&post| Solid::Capsule(post));
        let posts = shapes.map(|shape| look.on(shape, Weight::Density(0.0)));
        let posts: Vec<NewCollider> = posts.collect();
        self.ground_body(id, at, &posts).map(Some)
    }

    /// A part of the ground.
    fn ground_body(
        &mut self,
        id: Id,
        at: Vec3,
        colliders: &[NewCollider],
    ) -> Result<BodyId, Error> {
        let body = self.stands(id, Kind::Static, Pose::new(at, Quat::IDENTITY))?;
        if let Err(error) = self.engine.add_colliders(body, colliders) {
            self.engine.remove_body(body)?;
            return Err(error.into());
        }
        self.part_from_ground(id, body)?;
        Ok(body)
    }

    /// Takes a tile out of the ground. Returns whether there was one.
    pub fn take_ground_tile(&mut self, id: Id, key: [u32; 2]) -> Result<bool, Error> {
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        let Some(tile) = tiles.remove(&key) else {
            return Ok(false);
        };
        for body in tile.into_iter().flatten() {
            self.covers.remove(&body);
            self.engine.remove_body(body)?;
        }
        Ok(true)
    }
}
