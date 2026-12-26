//! Ground that is too large to be there as a whole: tiles to stand on, around whoever needs them.
//!
//! Tiles come near players and cameras, and under everything that could fall, wherever it is. If
//! one of those is missing, time stands still until it is there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::vec::Vec3;
use game_physics::{GroundTile, Post, Surface};
use live_link::land::{Land, TILE, TILE_POINTS, TileId};
use live_link::level_document::{Body, Terrain};

use super::crew::{Crew, Task};
use super::plants::{Area, Grove};
use super::touch::cover_tile;

/// Tiles that are nearer to a player than this many metres come before they are needed.
const AHEAD: f32 = 160.0;
/// They stay until they are further away than this from everybody, so that nothing comes and goes
/// all the time.
const STAYS: f32 = 224.0;
/// Around things that could fall, in metres.
const MARGIN: f32 = 12.0;
/// Ground this near to one that could fall has to be there.
const UNDER: f32 = 2.0;
/// Tiles that an editor takes per frame.
const TAKES: usize = 4;

/// Column and row of a tile.
pub type Key = [u32; 2];

/// Something that needs ground.
#[derive(Clone, Copy, Debug)]
pub struct Stander {
    pub at: Vec3,
    /// Where it will be soon.
    pub ahead: Vec3,
    /// Players and cameras need more of it than what lies there.
    pub near: Option<f32>,
}

pub struct SolidGround {
    land: Land,
    size: f32,
    /// What stands on it.
    grove: Option<Grove>,
    /// How each of its layers answers to a touch.
    surfaces: Arc<[Surface]>,
    there: BTreeSet<Key>,
    coming: BTreeMap<Key, Task<Result<GroundTile, String>>>,
    /// Those that something stands on already.
    needed: BTreeSet<Key>,
}

impl std::fmt::Debug for SolidGround {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SolidGround")
            .field("there", &self.there.len())
            .field("coming", &self.coming.len())
            .finish_non_exhaustive()
    }
}

/// What to do about tiles that are still on their way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Never,
    /// Only for those that something stands on.
    Needed,
    /// The same input always gives the same game.
    Always,
}

/// Tiles for the physics world, with their middles.
pub type Arrived = Vec<(Key, GroundTile, Vec3)>;

/// Builds the shape of a tile.
fn build(
    land: &Land,
    grove: Option<&Grove>,
    surfaces: &[Surface],
    [column, row]: Key,
    side: f32,
) -> Result<GroundTile, String> {
    let tile = land.tile(TileId {
        level: 0,
        column: column as usize,
        row: row as usize,
    })?;
    let (rows, _) = tile.heights.as_chunks::<TILE_POINTS>();
    let heights: Vec<f32> = (rows.iter().skip(1).take(TILE + 1))
        .flat_map(|row| &row[1..TILE + 2])
        .copied()
        .collect();
    let shape = GroundTile::new(&heights, TILE + 1, [side; 2], |x, z| tile.is_hole(x, z));
    let shape = shape.map_err(|e| e.to_string())?;
    let shape = cover_tile(shape, surfaces, &tile)?;
    let Some(grove) = grove else {
        return Ok(shape);
    };
    let half = land.tiles() as f64 * 0.5;
    let edges = |n: u32| [f64::from(n), f64::from(n + 1)].map(|n| (n - half) * f64::from(side));
    let (x, z) = (edges(column), edges(row));
    let middle = Vec3::new(
        ((x[0] + x[1]) * 0.5) as f32,
        0.0,
        ((z[0] + z[1]) * 0.5) as f32,
    );
    let posts = posts_from(grove, &Area { x, z }, middle)?;
    shape.with_posts(&posts).map_err(|e| e.to_string())
}

/// What stands in an area, with places counted from `middle`.
fn posts_from(grove: &Grove, area: &Area, middle: Vec3) -> Result<Vec<Post>, String> {
    let mut posts = grove.posts(area)?;
    for post in &mut posts {
        post.at -= middle;
    }
    Ok(posts)
}

/// Metres along a side of the squares in which small ground has its posts.
const LOT: f64 = 64.0;

/// The squares of small ground that an area touches: what the physics call each of them, and where it
/// is.
pub fn lots(size: f64, area: &Area) -> impl Iterator<Item = (Key, [i32; 2], Area)> {
    let half = size * 0.5;
    let ends = |[low, high]: [f64; 2]| {
        let (low, high) = (low.clamp(-half, half), high.clamp(-half, half));
        (low / LOT).floor() as i32..=(high / LOT).floor() as i32
    };
    let (columns, rows) = (ends(area.x), ends(area.z));
    rows.flat_map(move |j| columns.clone().map(move |i| [i, j]))
        .map(|lot| {
            let [x, z] = lot.map(|n| [f64::from(n), f64::from(n + 1)].map(|n| n * LOT));
            // Those of the ground itself begin at zero.
            let key = lot.map(|n| n.wrapping_add(1 << 30) as u32);
            (key, lot, Area { x, z })
        })
}

impl SolidGround {
    pub fn new(land: Land, size: f32, grove: Option<Grove>) -> Self {
        Self {
            land,
            size,
            grove,
            surfaces: Arc::default(),
            there: BTreeSet::new(),
            coming: BTreeMap::new(),
            needed: BTreeSet::new(),
        }
    }

    /// The layers of the ground, in the order of its file, are like this to touch.
    pub fn with_surfaces(mut self, surfaces: Vec<Surface>) -> Self {
        self.surfaces = surfaces.into();
        self
    }

    /// Metres along a side of a tile.
    fn side(&self) -> f32 {
        self.size / self.land.tiles() as f32
    }

    fn area(&self, key: Key) -> Area {
        let half = self.land.tiles() as f64 * 0.5;
        let side = f64::from(self.size) / self.land.tiles() as f64;
        let edges = |n: u32| [f64::from(n), f64::from(n + 1)].map(|n| (n - half) * side);
        let [x, z] = key.map(edges);
        Area { x, z }
    }

    /// Goes on with another grove, which differs from the one before in an area. Returns the posts of
    /// the tiles there, with their middles.
    pub fn replant(
        &mut self,
        grove: Grove,
        area: &Area,
        crew: &Crew,
    ) -> Result<Vec<(Key, Vec<Post>, Vec3)>, String> {
        let touches = |key: &&Key| self.area(**key).meets(area);
        let late: Vec<Key> = self.coming.keys().filter(touches).copied().collect();
        let there: Vec<Key> = self.there.iter().filter(touches).copied().collect();
        self.grove = Some(grove.clone());
        for key in late {
            self.coming.remove(&key);
            self.fetch(key, crew);
        }
        let posts = there.into_iter().map(|key| {
            let middle = self.middle(key);
            Ok((key, posts_from(&grove, &self.area(key), middle)?, middle))
        });
        posts.collect()
    }

    fn middle(&self, key: Key) -> Vec3 {
        let [x, z] = key.map(|v| (v as f32 + 0.5) * self.side() - self.size * 0.5);
        Vec3::new(x, 0.0, z)
    }

    /// The tiles within `reach` metres along X and Z.
    pub fn around(&self, at: Vec3, reach: f32) -> impl Iterator<Item = Key> + use<> {
        let last = self.land.tiles() as f32;
        let (side, half) = (self.side(), self.size * 0.5);
        let [columns, rows] = [at.x, at.z].map(|v| {
            let end = |v: f32| (v + half) / side;
            // Nothing for places that are not on the ground at all.
            let (low, high) = (end(v - reach).max(0.0), end(v + reach).min(last));
            low.floor() as u32..(high.ceil().max(0.0) as u32)
        });
        rows.flat_map(move |row| columns.clone().map(move |column| [column, row]))
    }

    /// Metres from a place to a tile, zero on it.
    pub fn away(&self, key: Key, at: Vec3) -> f32 {
        let (middle, half) = (self.middle(key), self.side() * 0.5);
        let out = |v: f32| (v.abs() - half).max(0.0);
        out(at.x - middle.x).hypot(out(at.z - middle.z))
    }

    /// Whether all the ground is there that something at a place needs. If not, it comes.
    pub fn holds(&mut self, at: Vec3, crew: &Crew) -> bool {
        let keys: Vec<_> = self.around(at, UNDER).collect();
        let mut all = true;
        for key in keys {
            if !self.there.contains(&key) {
                all = false;
                self.fetch(key, crew);
            }
        }
        all
    }

    fn fetch(&mut self, key: Key, crew: &Crew) {
        if self.there.contains(&key) || self.coming.contains_key(&key) {
            return;
        }
        let (land, grove, side) = (self.land.clone(), self.grove.clone(), self.side());
        let surfaces = self.surfaces.clone();
        let task = crew.run(move || build(&land, grove.as_ref(), &surfaces, key, side));
        self.coming.insert(key, task);
    }

    /// Finds out what has to come and what may go. `waiting` are things that come as soon as there
    /// is ground for them.
    pub fn look(&mut self, standers: &[Stander], waiting: &[Vec3], crew: &Crew) -> Vec<Key> {
        let mut wanted: BTreeMap<Key, f32> = BTreeMap::new();
        let mut stays = BTreeSet::new();
        self.needed.clear();
        for stander in standers {
            let (comes, kept) = match stander.near {
                Some(_) => (AHEAD, STAYS),
                None => (MARGIN, 2.0 * MARGIN),
            };
            for at in [stander.at, stander.ahead] {
                for key in self.around(at, comes) {
                    let away = self.away(key, stander.at);
                    let least = wanted.entry(key).or_insert(away);
                    *least = least.min(away);
                }
                stays.extend(self.around(at, kept));
            }
            let under = stander.near.unwrap_or(UNDER);
            self.needed.extend(self.around(stander.at, under));
        }
        for at in waiting {
            for key in self.around(*at, UNDER) {
                wanted.insert(key, 0.0);
                stays.insert(key);
            }
        }
        self.coming.retain(|key, _| stays.contains(key));
        let mut order: Vec<_> = wanted.into_iter().collect();
        order.sort_by(|(a, x), (b, y)| x.total_cmp(y).then(a.cmp(b)));
        for (key, _) in order {
            self.fetch(key, crew);
        }
        let gone: Vec<Key> = self.there.difference(&stays).copied().collect();
        for key in &gone {
            self.there.remove(key);
        }
        gone
    }

    /// Takes up to `most` tiles that are ready besides those it waits for. Those that something
    /// stands on come first. One that cannot be read counts as there, and `problems` says why.
    pub fn take(&mut self, most: usize, wait: Wait, problems: &mut Vec<String>) -> Arrived {
        let mut out = Vec::new();
        let mut keys: Vec<Key> = self.coming.keys().copied().collect();
        keys.sort_by_key(|key| !self.needed.contains(key));
        for key in keys {
            let waits = match wait {
                Wait::Never => false,
                Wait::Needed => self.needed.contains(&key),
                Wait::Always => true,
            };
            if out.len() >= most && !waits {
                break;
            }
            let Some(task) = self.coming.remove(&key) else {
                continue;
            };
            let done = if waits {
                task.wait()
            } else if let Some(done) = task.poll() {
                done
            } else {
                self.coming.insert(key, task);
                continue;
            };
            self.there.insert(key);
            match done.and_then(|done| done) {
                Ok(tile) => out.push((key, tile, self.middle(key))),
                Err(problem) => problems.push(problem),
            }
        }
        out
    }

    /// Goes on with another state of the land, which has to have the same size. Tiles that differ
    /// count as missing, so that they come again.
    fn change(&mut self, land: &Land) {
        if *land == self.land {
            return;
        }
        for tile in self.land.differences(land) {
            if tile.level == 0 {
                let key = [tile.column as u32, tile.row as u32];
                self.there.remove(&key);
                self.coming.remove(&key);
            }
        }
        self.land = land.clone();
    }

    /// Whether everything is there that somebody stands on.
    pub fn is_enough(&self) -> bool {
        self.needed.is_subset(&self.there)
    }

    /// The tiles that are there.
    pub fn there(&self) -> &BTreeSet<Key> {
        &self.there
    }

    /// How many tiles are there.
    pub fn len(&self) -> usize {
        self.there.len()
    }
}

/// Large ground around some places, for the particles that an editor shows.
#[derive(Debug, Default)]
pub struct GroundAround {
    crew: Crew,
    solid: Option<SolidGround>,
    tiles: BTreeMap<Key, (GroundTile, Vec3)>,
    revision: u64,
    problems: Vec<String>,
}

impl GroundAround {
    /// Follows the terrain of a level and the places that need its ground. Tiles are read beside
    /// the caller, which never waits. Until one that has changed is there, it stays as it was.
    pub fn follow(&mut self, terrain: Option<&Terrain>, places: &[Vec3]) {
        let land = terrain.and_then(|terrain| Some((terrain.land.as_ref()?, terrain.size)));
        let Some((land, size)) = land else {
            self.revision += u64::from(!self.tiles.is_empty());
            self.solid = None;
            self.tiles.clear();
            return;
        };
        let known = self.solid.take();
        let known = known.filter(|old| old.size == size && old.land.tiles() == land.tiles());
        let mut solid = known.unwrap_or_else(|| {
            self.revision += u64::from(!self.tiles.is_empty());
            self.tiles.clear();
            // Particles go through what grows there.
            SolidGround::new(land.clone(), size, None)
        });
        solid.change(land);
        let standers: Vec<Stander> = (places.iter())
            .map(|&at| Stander {
                at,
                ahead: at,
                near: Some(0.0),
            })
            .collect();
        solid.look(&standers, &[], &self.crew);
        let before = self.tiles.len();
        self.tiles
            .retain(|key, _| solid.there.contains(key) || solid.coming.contains_key(key));
        let new = solid.take(TAKES, Wait::Never, &mut self.problems);
        self.revision += u64::from(self.tiles.len() != before || !new.is_empty());
        self.tiles
            .extend(new.into_iter().map(|(key, tile, at)| (key, (tile, at))));
        self.solid = Some(solid);
    }

    /// Rises whenever there is something else.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn tiles(&self) -> Arrived {
        let tiles = self.tiles.iter();
        tiles
            .map(|(key, (tile, at))| (*key, tile.clone(), *at))
            .collect()
    }

    /// What could not be read since the last call.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }
}

/// Whether a body would fall without ground.
pub const fn could_fall(body: Body) -> bool {
    matches!(body, Body::Dynamic { .. } | Body::Character { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ground() -> SolidGround {
        // 16 by 16 tiles of 64 metres.
        SolidGround::new(Land::flat(16, 0).unwrap(), 1024.0, None)
    }

    fn stander(x: f32, z: f32, near: Option<f32>) -> Stander {
        Stander {
            at: Vec3::new(x, 0.0, z),
            ahead: Vec3::new(x, 0.0, z),
            near,
        }
    }

    #[test]
    fn a_place_belongs_to_the_tiles_around_it() {
        let ground = ground();
        let keys = |x, z, reach| {
            ground
                .around(Vec3::new(x, 0.0, z), reach)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(1.0, 70.0, 0.5), [[8, 9]]);
        assert_eq!(keys(0.0, 70.0, 0.5), [[7, 9], [8, 9]]);
        assert_eq!(keys(-511.0, -511.0, 3.0), [[0, 0]]);
        assert!(keys(600.0, 0.0, 3.0).is_empty());
        assert!(keys(-600.0, 0.0, 3.0).is_empty());
        assert_eq!(ground.middle([8, 9]), Vec3::new(32.0, 0.0, 96.0));
        assert_eq!(ground.away([8, 9], Vec3::new(-3.0, 9.0, 60.0)), 5.0);
    }

    #[test]
    fn tiles_come_for_who_plays_and_for_what_could_fall_and_go_again() {
        let mut ground = ground();
        let crew = Crew::default();
        let player = stander(10.0, 10.0, Some(48.0));
        let crate_ = stander(-450.0, 300.0, None);
        assert!(ground.look(&[player, crate_], &[], &crew).is_empty());
        assert!(!ground.is_enough());
        let mut problems = Vec::new();
        let needed = ground.take(0, Wait::Needed, &mut problems).len();
        assert_eq!(needed, 5, "four around the player and one under the crate");
        assert!(ground.is_enough());
        ground.take(0, Wait::Always, &mut problems);
        assert!(ground.there.contains(&[0, 12]));
        let all = ground.len();
        assert!((36..=49).contains(&all), "{all}");
        // A little further, nothing goes, and far away all but what the crate lies on.
        let near = stander(40.0, 10.0, Some(48.0));
        assert!(ground.look(&[near, crate_], &[], &crew).is_empty());
        ground.take(0, Wait::Always, &mut problems);
        let far = stander(450.0, -450.0, Some(48.0));
        let waits = Vec3::new(450.0, 0.0, 450.0);
        let gone = ground.look(&[far, crate_], &[waits], &crew);
        assert!(gone.len() >= all);
        assert!(!ground.holds(waits, &crew));
        ground.take(0, Wait::Always, &mut problems);
        assert!(ground.holds(waits, &crew));
        assert!(ground.there.contains(&[0, 12]));
        assert!(problems.is_empty(), "{problems:?}");
        // Beside the ground there is nothing to wait for.
        assert!(ground.holds(Vec3::new(2000.0, 0.0, 0.0), &crew));
    }

    #[test]
    fn a_tile_has_the_heights_and_the_holes_of_the_land() {
        use live_link::land::Rect;
        let mut land = Land::flat(2, 0).unwrap();
        let mut patch = land
            .patch(Rect {
                columns: 120..=140,
                rows: 10..=12,
            })
            .unwrap();
        patch.heights.fill(3.0);
        // The cell from column 130 and row 11 on.
        patch.holes[21 + 10] = true;
        land.put(&patch).unwrap();
        let tile = build(&land, None, &[], [1, 0], 128.0).unwrap();
        let mut world = game_physics::World::new(game_physics::Config::default()).unwrap();
        world.add_ground(1).unwrap();
        world
            .put_ground_tile(1, [1, 0], &tile, Vec3::new(64.0, 0.0, -64.0))
            .unwrap();
        let down = |x: f32, z: f32| {
            let filter = game_physics::QueryFilter::default();
            let from = Vec3::new(x, 50.0, z);
            let hit = world.raycast(from, Vec3::new(0.0, -1.0, 0.0), 100.0, &filter);
            hit.map(|hit| hit.point.y)
        };
        // Columns count from -128 and one is a metre wide.
        assert_eq!(down(1.0, -117.0), Some(3.0));
        assert_eq!(down(2.5, -116.5), None);
        assert_eq!(down(60.0, -20.0), Some(0.0));
    }

    #[test]
    fn an_editor_has_the_ground_around_its_places_as_it_is_now() {
        use live_link::land::Rect;
        let mut land = Land::flat(8, 0).unwrap();
        let mut terrain = Terrain::flat(1024.0);
        terrain.file = Some("wide".to_owned());
        terrain.land = Some(land.clone());
        let mut around = GroundAround::default();
        let mut settle = |terrain: Option<&Terrain>, places: &[Vec3]| {
            let begin = std::time::Instant::now();
            loop {
                around.follow(terrain, places);
                let busy = |solid: &SolidGround| !solid.coming.is_empty();
                if !around.solid.as_ref().is_some_and(busy) {
                    break;
                }
                assert!(begin.elapsed().as_secs() < 30);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let mut world = game_physics::World::new(game_physics::Config::default()).unwrap();
            world.add_ground(1).unwrap();
            for (key, tile, at) in around.tiles() {
                world.put_ground_tile(1, key, &tile, at).unwrap();
            }
            let heights = [-400.0, 10.0, 400.0].map(|x| {
                let filter = game_physics::QueryFilter::default();
                let from = Vec3::new(x, 50.0, 10.0);
                let hit = world.raycast(from, Vec3::new(0.0, -1.0, 0.0), 100.0, &filter);
                hit.map(|hit| hit.point.y.round())
            });
            assert_eq!(around.take_problems(), Vec::<String>::new());
            (heights, around.revision())
        };
        let (heights, first) = settle(Some(&terrain), &[Vec3::ZERO]);
        assert_eq!(heights, [None, Some(0.0), None]);
        assert_eq!(settle(Some(&terrain), &[Vec3::ZERO]), (heights, first));
        let mut patch = land
            .patch(Rect {
                columns: 500..=530,
                rows: 500..=530,
            })
            .unwrap();
        patch.heights.fill(7.0);
        land.put(&patch).unwrap();
        terrain.land = Some(land);
        let (heights, second) = settle(Some(&terrain), &[Vec3::ZERO]);
        assert_eq!(heights, [None, Some(7.0), None]);
        assert!(second > first);
        let (heights, third) = settle(Some(&terrain), &[Vec3::new(400.0, 0.0, 0.0)]);
        assert_eq!(heights, [None, None, Some(0.0)]);
        assert!(third > second);
        assert_eq!(settle(None, &[Vec3::ZERO]).0, [None; 3]);
    }
}
