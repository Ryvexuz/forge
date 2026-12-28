//! Ground of many tiles that come and go, all under one id.

use crate::cover::{Cover, Laid, Surface};
use crate::rapier::Rapier;
use crate::shape::{positive, vector};
use crate::types::{BodySpec, BodyType, Engine, Error, Id, Shape};
use foundation::vec::Vec3;
use rapier3d::parry::shape::{
    Capsule, HeightField, HeightFieldCellStatus, HeightFieldFlags, SharedShape,
};
use rapier3d::parry::utils::Array2;
use rapier3d::prelude::*;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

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
    grid: Arc<Grid>,
    posts: Vec<Post>,
    rapier: OnceLock<(SharedShape, Option<SharedShape>)>,
    jolt: OnceLock<crate::jolt::Tile>,
    pub(crate) cover: Cover,
}

/// What a tile was made of.
pub(crate) struct Grid {
    pub(crate) heights: Vec<f32>,
    pub(crate) columns: usize,
    pub(crate) size: [f32; 2],
    /// By rows of cells.
    pub(crate) holes: Vec<bool>,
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
        positive(size[0])?;
        positive(size[1])?;
        let holes = (0..rows - 1)
            .flat_map(|row| (0..columns - 1).map(move |column| (column, row)))
            .map(|(column, row)| is_hole(column, row))
            .collect();
        let tile = Self {
            grid: Arc::new(Grid {
                heights: heights.to_vec(),
                columns,
                size,
                holes,
            }),
            posts: Vec::new(),
            rapier: OnceLock::new(),
            jolt: OnceLock::new(),
            cover: Cover::Even(Surface::default()),
        };
        tile.make()?;
        Ok(tile)
    }

    /// Puts these on the tile, at places counted from its middle.
    pub fn with_posts(mut self, posts: &[Post]) -> Result<Self, Error> {
        posts.iter().try_for_each(sound)?;
        self.posts = posts.to_vec();
        (self.rapier, self.jolt) = (OnceLock::new(), OnceLock::new());
        self.make()?;
        Ok(self)
    }

    /// Makes the form of the usual engine now, so that putting the tile into a world is quick.
    fn make(&self) -> Result<(), Error> {
        match Engine::default() {
            Engine::Rapier => drop(self.rapier()?),
            Engine::Jolt => drop(self.jolt()?),
        }
        Ok(())
    }

    /// How far it reaches along x and z.
    pub(crate) fn size(&self) -> [f32; 2] {
        self.grid.size
    }

    pub(crate) fn rapier(&self) -> Result<&(SharedShape, Option<SharedShape>), Error> {
        if let Some(made) = self.rapier.get() {
            return Ok(made);
        }
        let Grid {
            heights,
            columns,
            size,
            holes,
        } = &*self.grid;
        let columns = *columns;
        let rows = heights.len() / columns;
        // Rapier stores the grid column by column.
        let data = (0..columns).flat_map(|c| (0..rows).map(move |r| heights[r * columns + c]));
        let size = Vec3::new(size[0], 1.0, size[1]);
        let mut field = HeightField::with_flags(
            Array2::new(rows, columns, data.collect()),
            vector(size),
            HeightFieldFlags::empty(),
        );
        for row in 0..rows - 1 {
            for column in 0..columns - 1 {
                if holes[row * (columns - 1) + column] {
                    field.set_cell_status(row, column, HeightFieldCellStatus::CELL_REMOVED);
                }
            }
        }
        field.set_flags(HeightFieldFlags::FIX_INTERNAL_EDGES);
        let made = (SharedShape::new(field), upright(&self.posts)?);
        Ok(self.rapier.get_or_init(|| made))
    }

    pub(crate) fn jolt(&self) -> Result<&crate::jolt::Tile, Error> {
        if let Some(made) = self.jolt.get() {
            return Ok(made);
        }
        let made = crate::jolt::Tile::new(&self.grid, &self.posts)?;
        Ok(self.jolt.get_or_init(|| made))
    }

    /// The tile is like this everywhere.
    pub fn with_surface(mut self, surface: Surface) -> Result<Self, Error> {
        surface.check()?;
        self.cover = Cover::Even(surface);
        Ok(self)
    }

    /// The tile is not the same everywhere. `points` reach from edge to edge like the heights, with
    /// `columns` values along x for each row, but there can be fewer or more of them. Between them
    /// it is mixed.
    ///
    /// What touches such a tile costs more: Rapier asks at each contact, and works out all contacts
    /// anew in every step, also of what hardly moves. With 2,000 boxes awake on it, a step took 14 ms
    /// in place of 7 ms on an AMD Ryzen 7 7445HS.
    pub fn with_surfaces(mut self, columns: usize, points: Vec<Surface>) -> Result<Self, Error> {
        self.cover = Cover::new(columns, points)?;
        Ok(self)
    }
}

pub(crate) fn sound(post: &Post) -> Result<(), Error> {
    positive(post.radius)?;
    positive(post.height)?;
    if !crate::shape::finite(post.at) {
        return Err(Error::Invalid("place of a post"));
    }
    Ok(())
}

/// The shape of all of them together.
pub(crate) fn upright(posts: &[Post]) -> Result<Option<SharedShape>, Error> {
    let mut shapes = Vec::with_capacity(posts.len());
    for post in posts {
        sound(post)?;
        let (radius, height) = (post.radius, post.height);
        // It begins below the ground, so that there is no gap around its round end.
        let top = post.at + Vec3::new(0.0, (height - radius).max(0.0), 0.0);
        let shape = Capsule::new(vector(post.at), vector(top), radius);
        shapes.push((Pose::IDENTITY, SharedShape::new(shape)));
    }
    Ok((!shapes.is_empty()).then(|| SharedShape::compound(shapes)))
}

impl Rapier {
    pub fn add_ground(&mut self, id: Id) -> Result<(), Error> {
        if self.contains(id) {
            return Err(Error::Exists(id));
        }
        self.insert_ground(id);
        self.grounds.insert(id, BTreeMap::new());
        Ok(())
    }

    pub fn put_ground_tile(
        &mut self,
        id: Id,
        key: [u32; 2],
        tile: &GroundTile,
        at: Vec3,
    ) -> Result<(), Error> {
        if !crate::shape::finite(at) {
            return Err(Error::Invalid("place of a ground tile"));
        }
        let body = self.ground_body(id)?;
        self.take_ground_tile(id, key)?;
        let (shape, posts) = tile.rapier()?;
        let ground = self.ground_collider(id, body, shape, at, &tile.cover);
        let laid = Laid {
            cover: tile.cover.clone(),
            middle: at,
            size: tile.size(),
        };
        self.covers.insert(ground, laid);
        let usual = Cover::Even(Surface::default());
        let posts = posts.as_ref();
        let posts = posts.map(|shape| self.ground_collider(id, body, shape, at, &usual));
        let colliders = [Some(ground), posts];
        if let Some(tiles) = self.grounds.get_mut(&id) {
            tiles.insert(key, colliders);
        }
        for collider in colliders.into_iter().flatten() {
            self.refresh(collider);
        }
        Ok(())
    }

    pub fn put_posts(
        &mut self,
        id: Id,
        key: [u32; 2],
        posts: &[Post],
        at: Vec3,
    ) -> Result<(), Error> {
        if !crate::shape::finite(at) {
            return Err(Error::Invalid("place of posts"));
        }
        let shape = upright(posts)?;
        let body = self.ground_body(id)?;
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        if let Some(old) = tiles.get_mut(&key).and_then(|tile| tile[1].take()) {
            self.take_ground_collider(id, old);
        }
        let usual = Cover::Even(Surface::default());
        let new = shape.map(|shape| self.ground_collider(id, body, &shape, at, &usual));
        if let Some(tiles) = self.grounds.get_mut(&id) {
            let tile = tiles.entry(key).or_default();
            tile[1] = new;
            if *tile == [None; 2] {
                tiles.remove(&key);
            }
        }
        if let Some(new) = new {
            self.refresh(new);
        }
        Ok(())
    }

    fn ground_collider(
        &mut self,
        id: Id,
        body: RigidBodyHandle,
        shape: &SharedShape,
        at: Vec3,
        cover: &Cover,
    ) -> ColliderHandle {
        let usual = BodySpec::new(Shape::Sphere { radius: 1.0 }, BodyType::Static, Vec3::ZERO);
        let collider = ColliderBuilder::new(shape.clone())
            // Nothing moves it, and Rapier would add its mass up.
            .density(0.0)
            .translation(vector(at))
            .active_events(ActiveEvents::COLLISION_EVENTS)
            .collision_groups(self.groups(usual.layer));
        let collider = cover.onto(collider);
        let collider = self.rapier.insert_collider(collider, Some(body));
        self.owners.insert(collider, id);
        collider
    }

    pub fn take_ground_tile(&mut self, id: Id, key: [u32; 2]) -> Result<bool, Error> {
        let tiles = self.grounds.get_mut(&id).ok_or(Error::Unknown(id))?;
        let Some(tile) = tiles.remove(&key) else {
            return Ok(false);
        };
        for collider in tile.into_iter().flatten() {
            self.take_ground_collider(id, collider);
        }
        Ok(true)
    }

    fn take_ground_collider(&mut self, id: Id, collider: ColliderHandle) {
        self.wake_neighbours(collider);
        // What still touches another tile goes on touching the ground.
        let touched: Vec<Id> = (self.rapier.narrow_phase.contact_pairs_with(collider))
            .filter_map(|pair| {
                let other = if pair.collider1 == collider {
                    pair.collider2
                } else {
                    pair.collider1
                };
                let left = !self.touches_ground(id, other, collider);
                self.owners.get(&other).copied().filter(|_| left)
            })
            .collect();
        for other in touched {
            self.look_again((id, other));
        }
        self.rapier.remove_collider(collider);
        self.owners.remove(&collider);
        self.covers.remove(&collider);
    }

    /// Whether something touches a tile of the ground other than `except`.
    pub(crate) fn touches_ground(
        &self,
        id: Id,
        other: ColliderHandle,
        except: ColliderHandle,
    ) -> bool {
        self.grounds.contains_key(&id)
            && (self.rapier.narrow_phase.contact_pairs_with(other)).any(|pair| {
                let tile = if pair.collider1 == other {
                    pair.collider2
                } else {
                    pair.collider1
                };
                tile != except
                    && pair.has_any_active_contact()
                    && self.owners.get(&tile) == Some(&id)
            })
    }
}
