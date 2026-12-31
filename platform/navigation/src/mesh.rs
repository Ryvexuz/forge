//! A surface: its inputs, its tiles, and the ways between them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::hash::Fnv1a64Hasher;
use foundation::vec::Vec3;

use crate::again::{Part, Workings};
use crate::build::{Grid, Remembered, Triangle, build_tile};
use crate::changes::{Changes, News};
use crate::kept::{self, TileStore};
use crate::path::Step;
use crate::survey::Surveyor;
use crate::tile::{BORDER, ByPoly, Doors, NO_NEIGHBOR, PolyRef, Tile, TileData};
use crate::types::{
    AREA_COUNT, AgentShape, BuildSettings, Error, Filter, Geometry, LOOSE, Link, MAX_COORDINATE,
    Volume, usable_point,
};

/// The most tiles one triangle may lie over.
const MAX_TILES_PER_TRIANGLE: i64 = 1 << 16;
/// So many tiles that play changes are remembered as they were built, each about half a megabyte.
const MOST_WORKINGS: usize = 8;

/// Which side of a tile a border edge is on, and where the tile behind it is.
const SIDES: [(i32, i32); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Bucket {
    triangles: Vec<u32>,
    hash: u64,
}

/// Geometry sorted into the tiles of a mesh, for [`NavMesh::set_sorted`].
#[derive(Debug, Clone, PartialEq)]
pub struct Sorted {
    grid: Grid,
    geometry: Arc<Geometry>,
    tiles: Arc<BTreeMap<(i32, i32), Bucket>>,
}

impl Sorted {
    pub(crate) fn geometry(&self) -> &Geometry {
        &self.geometry
    }

    /// The triangles of the tiles from column `first` to column `last`, tile by tile. The rows
    /// are for the caller to look at.
    pub(crate) fn within(
        &self,
        first: [i32; 2],
        last: [i32; 2],
    ) -> impl Iterator<Item = ((i32, i32), &[u32])> {
        let range = (first[0], first[1])..=(last[0], last[1]);
        let tiles = self.tiles.range(range);
        tiles.map(|(&coord, bucket)| (coord, bucket.triangles.as_slice()))
    }
}

/// Adds the triangles `indices` of a geometry, in ascending order, to what a tile is built from.
/// `bodies` counts the solid bodies in it.
pub(crate) fn add_triangles(
    geometry: &Geometry,
    indices: impl Iterator<Item = u32>,
    bodies: &mut u32,
    triangles: &mut Vec<Triangle>,
) {
    let mut last = None;
    for index in indices {
        let index = index as usize;
        let body = geometry.bodies.get(index).copied();
        let mut solid = 0;
        if geometry.solid && body != Some(LOOSE) {
            if last != Some(body) {
                last = Some(body);
                *bodies += 1;
            }
            solid = *bodies;
        }
        let corners = geometry.triangles[index].map(|vertex| geometry.vertices[vertex as usize]);
        let area = geometry.areas.get(index).copied().unwrap_or_default();
        triangles.push(Triangle {
            corners,
            area,
            solid,
        });
    }
}

/// Sorts geometry for a mesh on any thread. For a large piece of ground this takes much longer
/// than putting it into the mesh afterwards.
#[derive(Debug, Clone, Copy)]
pub struct Sorter(Grid);

impl Sorter {
    pub fn sort(self, geometry: Arc<Geometry>) -> Result<Sorted, Error> {
        Ok(Sorted {
            grid: self.0,
            tiles: Arc::new(self.tiles(&geometry)?),
            geometry,
        })
    }

    fn tiles(self, geometry: &Geometry) -> Result<BTreeMap<(i32, i32), Bucket>, Error> {
        if !geometry.areas.is_empty() && geometry.areas.len() != geometry.triangles.len() {
            return Err(Error::Invalid("geometry: one area per triangle or none"));
        }
        if geometry.areas.iter().any(|&area| area >= AREA_COUNT) {
            return Err(Error::Invalid("geometry: area type"));
        }
        let several = !geometry.bodies.is_empty();
        if several
            && (geometry.bodies.len() != geometry.triangles.len() || !geometry.bodies.is_sorted())
        {
            return Err(Error::Invalid("geometry: bodies in ascending order"));
        }
        if !geometry.vertices.iter().all(|&at| usable_point(at)) {
            return Err(Error::Invalid(
                "geometry: a vertex is not finite or too far",
            ));
        }
        let size = self.0.tile_size();
        let margin = self.0.margin();
        let mut tiles: BTreeMap<(i32, i32), (Vec<u32>, Fnv1a64Hasher)> = BTreeMap::new();
        for (index, triangle) in geometry.triangles.iter().enumerate() {
            let mut corners = [Vec3::ZERO; 3];
            for (corner, &vertex) in corners.iter_mut().zip(triangle) {
                *corner = *geometry
                    .vertices
                    .get(vertex as usize)
                    .ok_or(Error::Invalid("geometry: index out of range"))?;
            }
            let [a, b, c] = corners;
            let low = a.min(b).min(c);
            let high = a.max(b).max(c);
            // No surface at all: a point or a line.
            let flat_area = (b.x - a.x) * (c.z - a.z) - (b.z - a.z) * (c.x - a.x);
            let up_x = (b.y - a.y) * (c.z - a.z) - (b.z - a.z) * (c.y - a.y);
            let up_z = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
            if flat_area == 0.0 && up_x == 0.0 && up_z == 0.0 {
                continue;
            }
            let first = (
                ((low.x - margin) / size).floor() as i32,
                ((low.z - margin) / size).floor() as i32,
            );
            let last = (
                ((high.x + margin) / size).floor() as i32,
                ((high.z + margin) / size).floor() as i32,
            );
            let spread = i64::from(last.0 - first.0 + 1) * i64::from(last.1 - first.1 + 1);
            if spread > MAX_TILES_PER_TRIANGLE {
                return Err(Error::Invalid("geometry: a triangle covers too many tiles"));
            }
            let area = geometry.areas.get(index).copied().unwrap_or_default();
            let mut record = [0u8; 42];
            let values = [a.x, a.y, a.z, b.x, b.y, b.z, c.x, c.y, c.z];
            for (slot, value) in record.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                *slot = value.to_bits().to_le_bytes();
            }
            record[36] = area;
            record[37] = u8::from(geometry.solid);
            let body = geometry.bodies.get(index).copied().unwrap_or_default();
            record[38..].copy_from_slice(&body.to_le_bytes());
            for x in first.0..=last.0 {
                for z in first.1..=last.1 {
                    let (triangles, hash) = tiles
                        .entry((x, z))
                        .or_insert_with(|| (Vec::new(), Fnv1a64Hasher::new()));
                    triangles.push(index as u32);
                    hash.update(&record);
                }
            }
        }
        Ok(tiles
            .into_iter()
            .map(|(coord, (triangles, hash))| {
                (
                    coord,
                    Bucket {
                        triangles,
                        hash: hash.finish(),
                    },
                )
            })
            .collect())
    }
}

#[derive(Default)]
pub(crate) struct Slot {
    pub version: u16,
    pub tile: Option<Tile>,
}

#[derive(Debug, Clone)]
pub(crate) struct LinkState {
    pub link: Link,
    pub enabled: bool,
    /// The polygon and point at `start` and at `end`, if there is ground there.
    pub ends: [Option<(PolyRef, Vec3)>; 2],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkEnd {
    pub id: u64,
    /// Entered at `start`.
    pub forward: bool,
}

/// Where there was no tile.
static EMPTY: TileData = TileData {
    vertices: Vec::new(),
    polys: Vec::new(),
    details: Vec::new(),
    detail_triangles: Vec::new(),
};

/// What a call of [`NavMesh::rebuild`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildReport {
    pub built: usize,
    /// How many of those were in the [`TileStore`].
    pub found: usize,
    /// Tiles whose inputs turned out to be what they were built from.
    pub unchanged: usize,
    pub removed: usize,
    /// Tiles that could not be built and are now missing, with the reason.
    pub failed: Vec<((i32, i32), String)>,
}

impl BuildReport {
    fn add(&mut self, other: Self) {
        self.built += other.built;
        self.found += other.found;
        self.unchanged += other.unchanged;
        self.removed += other.removed;
        self.failed.extend(other.failed);
    }
}

/// One tile to build away from its mesh, with everything it is built from. See
/// [`NavMesh::take_jobs`].
pub struct TileJob {
    coord: (i32, i32),
    hash: u64,
    grid: Grid,
    settings: BuildSettings,
    triangles: Vec<Triangle>,
    volumes: Vec<Volume>,
    store: Option<Arc<dyn TileStore>>,
    /// Whether the store gets this tile if it does not have it.
    keep: bool,
    /// How many triangles each source has here, and their hash.
    parts: Vec<Part>,
    /// How the tile was built the last time that play changed it.
    workings: Option<Arc<Workings>>,
}

impl TileJob {
    /// The slow part, on whatever thread has time.
    pub fn build(mut self) -> BuiltTile {
        profiler::zone!("walkable tile");
        let volumes: Vec<&Volume> = self.volumes.iter().collect();
        // What play changes once it may change again.
        let mut make = || {
            let remembered = (!self.keep).then_some(Remembered {
                parts: &self.parts,
                workings: &mut self.workings,
            });
            build_tile(
                self.coord,
                &self.grid,
                &self.settings,
                &self.triangles,
                &volumes,
                remembered,
            )
        };
        let mut found = false;
        let data = match &self.store {
            None => make(),
            Some(store) => {
                let name = kept::name(
                    self.coord,
                    &self.grid,
                    &self.settings,
                    &self.triangles,
                    &volumes,
                );
                let there = store.find(&name);
                if let Some(data) = there.and_then(|file| kept::read(&name, &file)) {
                    found = true;
                    Ok(data)
                } else {
                    let data = make();
                    if let (true, Ok(data)) = (self.keep, &data) {
                        store.keep(&name, kept::written(&name, data));
                    }
                    data
                }
            }
        };
        BuiltTile {
            coord: self.coord,
            hash: self.hash,
            data,
            found,
            workings: self.workings.filter(|_| !self.keep),
        }
    }
}

/// A tile that waits to be put into its mesh with [`NavMesh::install_built`].
pub struct BuiltTile {
    coord: (i32, i32),
    hash: u64,
    data: Result<TileData, String>,
    found: bool,
    workings: Option<Arc<Workings>>,
}

/// The walkable surface for one [`AgentShape`].
///
/// Hand it geometry under ids of your choice, call [`NavMesh::rebuild`], then
/// ask it for paths. A change marks the tiles it touches and the next rebuild
/// builds only those.
pub struct NavMesh {
    pub(crate) shape: AgentShape,
    pub(crate) settings: BuildSettings,
    pub(crate) grid: Grid,
    sources: BTreeMap<u64, Sorted>,
    tile_sources: BTreeMap<(i32, i32), BTreeSet<u64>>,
    volumes: BTreeMap<u64, Volume>,
    dirty: BTreeSet<(i32, i32)>,
    store: Option<Arc<dyn TileStore>>,
    /// Whether what changes now is kept, see [`NavMesh::keep_changes`].
    keeping: bool,
    /// Waiting tiles that are only looked up.
    unkept: BTreeSet<(i32, i32)>,
    /// Tiles whose jobs were taken and are not installed yet.
    building: BTreeSet<(i32, i32)>,
    /// How those tiles were built that play changed last, the latest at the end.
    workings: Vec<((i32, i32), Arc<Workings>)>,
    pub(crate) slots: Vec<Slot>,
    pub(crate) coords: BTreeMap<(i32, i32), u32>,
    free: Vec<u32>,
    pub(crate) links: BTreeMap<u64, LinkState>,
    /// Looked up, never walked through: its order is not fixed.
    pub(crate) poly_links: ByPoly<Vec<LinkEnd>>,
    revision: u64,
    changes: Changes,
    pub(crate) regions: crate::regions::Cache,
}

impl NavMesh {
    pub fn new(shape: AgentShape, settings: BuildSettings) -> Result<Self, Error> {
        check(&shape, &settings)?;
        Ok(Self {
            shape,
            grid: Grid::new(&shape, &settings),
            settings,
            sources: BTreeMap::new(),
            tile_sources: BTreeMap::new(),
            volumes: BTreeMap::new(),
            dirty: BTreeSet::new(),
            store: None,
            keeping: true,
            unkept: BTreeSet::new(),
            building: BTreeSet::new(),
            workings: Vec::new(),
            slots: Vec::new(),
            coords: BTreeMap::new(),
            free: Vec::new(),
            links: BTreeMap::new(),
            poly_links: ByPoly::default(),
            revision: 0,
            changes: Changes::default(),
            regions: Default::default(),
        })
    }

    pub fn shape(&self) -> AgentShape {
        self.shape
    }

    pub fn settings(&self) -> &BuildSettings {
        &self.settings
    }

    /// Rises with every change of the tiles or the links.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// What has become of the ground since `revision`, if that is still known.
    pub(crate) fn news(&self, revision: u64) -> Option<News<'_>> {
        self.changes.since(revision)
    }

    /// Width of a tile in metres.
    pub fn tile_size(&self) -> f32 {
        self.grid.tile_size()
    }

    /// Looks tiles up in `store` before building them, and keeps there those that had to be
    /// built.
    pub fn keep_in(&mut self, store: Arc<dyn TileStore>) {
        self.store = Some(store);
    }

    /// Whether the tiles that changes from now on touch are kept, as they are unless said
    /// otherwise. What play makes of a level is looked up but better not kept, for there is no
    /// end of it.
    pub fn keep_changes(&mut self, keep: bool) {
        self.keeping = keep;
    }

    /// Has the tile at `coord` built again.
    fn mark(&mut self, coord: (i32, i32)) {
        self.dirty.insert(coord);
        if self.keeping {
            self.unkept.remove(&coord);
        } else {
            self.unkept.insert(coord);
        }
    }

    /// Adds geometry, or replaces what `id` had before.
    pub fn set_source(&mut self, id: u64, geometry: Arc<Geometry>) -> Result<(), Error> {
        self.set_sorted(id, self.sorter().sort(geometry)?)
    }

    /// Does the slow part of [`NavMesh::set_source`] away from the mesh.
    pub fn sorter(&self) -> Sorter {
        Sorter(self.grid)
    }

    /// What a [`Surveyor`] needs, with the geometry of those sources that `takes` says, and
    /// with all volumes. Ground that `filter` does not allow counts as not there.
    pub fn surveyor(&self, takes: impl Fn(u64) -> bool, filter: Filter) -> Surveyor {
        let sources = self.sources.iter().filter(|(id, _)| takes(**id));
        Surveyor::new(
            self.shape,
            self.settings.clone(),
            self.grid,
            sources.map(|(_, sorted)| sorted.clone()).collect(),
            self.volumes.values().cloned().collect(),
            filter,
        )
    }

    /// The same as [`NavMesh::set_source`], with what a [`Sorter`] of this mesh made, or of one
    /// with the same shape and settings.
    pub fn set_sorted(&mut self, id: u64, sorted: Sorted) -> Result<(), Error> {
        if sorted.grid != self.grid {
            return Err(Error::Invalid("geometry sorted for another surface"));
        }
        let tiles = &sorted.tiles;
        let old = self.sources.remove(&id);
        let old_tiles = old.as_ref().map(|source| &source.tiles);
        for (coord, bucket) in tiles.iter() {
            let before = old_tiles.and_then(|tiles| tiles.get(coord));
            if before.is_none_or(|before| before.hash != bucket.hash) {
                self.mark(*coord);
            }
            self.tile_sources.entry(*coord).or_default().insert(id);
        }
        for coord in old_tiles.into_iter().flat_map(|tiles| tiles.keys()) {
            if !tiles.contains_key(coord) {
                self.forget(*coord, id);
            }
        }
        self.sources.insert(id, sorted);
        Ok(())
    }

    /// Takes the geometry of `id` away. False if there was none.
    pub fn remove_source(&mut self, id: u64) -> bool {
        let Some(source) = self.sources.remove(&id) else {
            return false;
        };
        for coord in source.tiles.keys() {
            self.forget(*coord, id);
        }
        true
    }

    fn forget(&mut self, coord: (i32, i32), id: u64) {
        if let Some(ids) = self.tile_sources.get_mut(&coord) {
            ids.remove(&id);
            if ids.is_empty() {
                self.tile_sources.remove(&coord);
            }
        }
        self.mark(coord);
    }

    /// Adds a volume, or replaces the one of `id`.
    pub fn set_volume(&mut self, id: u64, volume: Volume) -> Result<(), Error> {
        let usable = volume.outline.len() >= 3
            && volume.outline.len() <= 64
            && volume
                .outline
                .iter()
                .all(|&[x, z]| usable_point(Vec3::new(x, 0.0, z)))
            && usable_point(Vec3::new(0.0, volume.min_y, volume.max_y))
            && volume.min_y <= volume.max_y
            && volume.area.is_none_or(|area| area < AREA_COUNT);
        if !usable {
            return Err(Error::Invalid("volume"));
        }
        if let Some(old) = self.volumes.get(&id).cloned() {
            self.mark_volume(&old);
        }
        self.mark_volume(&volume);
        self.volumes.insert(id, volume);
        Ok(())
    }

    pub fn remove_volume(&mut self, id: u64) -> bool {
        let Some(old) = self.volumes.remove(&id) else {
            return false;
        };
        self.mark_volume(&old);
        true
    }

    fn overlaps(&self, volume: &Volume, coord: (i32, i32)) -> bool {
        let size = self.grid.tile_size();
        let margin = self.grid.margin();
        let low = (
            coord.0 as f32 * size - margin,
            coord.1 as f32 * size - margin,
        );
        let high = (low.0 + size + 2.0 * margin, low.1 + size + 2.0 * margin);
        let xs = volume.outline.iter().map(|p| p[0]);
        let zs = volume.outline.iter().map(|p| p[1]);
        xs.clone().fold(f32::MAX, f32::min) <= high.0
            && xs.fold(f32::MIN, f32::max) >= low.0
            && zs.clone().fold(f32::MAX, f32::min) <= high.1
            && zs.fold(f32::MIN, f32::max) >= low.1
    }

    /// Those tiles with geometry that `are` something, from the one with the point `low` to that
    /// with `high` and one further. Goes through whatever is less: all tiles or all places there.
    fn tiles_between(
        &self,
        low: [f32; 2],
        high: [f32; 2],
        are: impl Fn((i32, i32)) -> bool,
    ) -> Vec<(i32, i32)> {
        let size = self.grid.tile_size();
        let first = low.map(|v| (v / size).floor() as i32 - 1);
        let last = high.map(|v| (v / size).floor() as i32 + 1);
        let tiles = &self.tile_sources;
        let wide = |axis: usize| i64::from(last[axis]) - i64::from(first[axis]) + 1;
        if wide(0).saturating_mul(wide(1)) > tiles.len() as i64 {
            return tiles.keys().copied().filter(|&at| are(at)).collect();
        }
        let places = (first[0]..=last[0]).flat_map(|x| (first[1]..=last[1]).map(move |z| (x, z)));
        places
            .filter(|at| tiles.contains_key(at) && are(*at))
            .collect()
    }

    fn mark_volume(&mut self, volume: &Volume) {
        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for at in &volume.outline {
            for axis in 0..2 {
                low[axis] = low[axis].min(at[axis]);
                high[axis] = high[axis].max(at[axis]);
            }
        }
        let margin = self.grid.margin();
        let (first, last) = (low.map(|v| v - margin), high.map(|v| v + margin));
        let touched = self.tiles_between(first, last, |coord| self.overlaps(volume, coord));
        for coord in touched {
            self.mark(coord);
        }
    }

    /// Marks every tile for the next rebuild, which then drops the ones that
    /// no geometry lies over and builds those whose inputs changed. After
    /// [`NavMesh::from_bytes`], add the geometry again and call this.
    pub fn refresh(&mut self) {
        self.dirty.extend(self.tile_sources.keys().copied());
        self.dirty.extend(self.coords.keys().copied());
    }

    /// Tiles that wait to be built, or are being built.
    pub fn pending_tiles(&self) -> usize {
        self.dirty.len() + self.building.len()
    }

    /// Whether one of those has ground in the upright box between two corners. Elsewhere on a
    /// large surface tiles may wait all the time.
    pub fn waits_between(&self, low: Vec3, high: Vec3) -> bool {
        let size = self.grid.tile_size();
        let meets = |low: f32, high: f32, tile: i32| {
            low < (tile + 1) as f32 * size && high >= tile as f32 * size
        };
        let mut waiting = self.dirty.iter().chain(&self.building);
        waiting.any(|&(x, z)| meets(low.x, high.x, x) && meets(low.z, high.z, z))
    }

    /// Builds every tile that a change touched.
    pub fn rebuild(&mut self) -> BuildReport {
        self.rebuild_some(usize::MAX)
    }

    /// Builds at most `limit` of the waiting tiles, in a fixed order, so that a
    /// large change can be spread over several steps of a game.
    pub fn rebuild_some(&mut self, limit: usize) -> BuildReport {
        let mut report = BuildReport::default();
        let mut left = limit;
        // Built in blocks, so that the input of a large world is not all held at once.
        let block = 64 * self.settings.pool.size();
        while left > 0 && self.dirty.iter().any(|at| !self.building.contains(at)) {
            let take = left.min(block);
            left -= take;
            let (jobs, checked) = self.take_jobs(take, &[]);
            report.add(checked);
            let built = self.settings.pool.map(jobs, TileJob::build);
            report.add(self.install_built(built));
        }
        report
    }

    /// Takes at most `limit` of the waiting tiles out to be built elsewhere,
    /// those closest to one of the points `near` first. The report says which
    /// ones needed no building after all. Until a tile has come back through
    /// [`NavMesh::install_built`], another change to it waits, so tiles never
    /// arrive out of order.
    pub fn take_jobs(&mut self, limit: usize, near: &[Vec3]) -> (Vec<TileJob>, BuildReport) {
        let batch = self.next_tiles(&self.dirty, limit, near);
        self.take(batch)
    }

    /// The same for those tiles only that changed while [`NavMesh::keep_changes`] was off: what
    /// play has just opened or closed, which walkers should know at once.
    pub fn take_played_jobs(&mut self, limit: usize, near: &[Vec3]) -> (Vec<TileJob>, BuildReport) {
        let batch = self.next_tiles(&self.unkept, limit, near);
        self.take(batch)
    }

    /// Those of `waiting` that come next.
    fn next_tiles(
        &self,
        waiting: &BTreeSet<(i32, i32)>,
        limit: usize,
        near: &[Vec3],
    ) -> Vec<(i32, i32)> {
        let free = waiting.iter().copied();
        let free = free.filter(|coord| !self.building.contains(coord));
        if near.is_empty() {
            free.take(limit).collect()
        } else {
            closest_first(free, near, self.grid.tile_size(), limit)
        }
    }

    fn take(&mut self, batch: Vec<(i32, i32)>) -> (Vec<TileJob>, BuildReport) {
        let mut report = BuildReport::default();
        let mut jobs = Vec::new();
        let mut removed = BTreeSet::new();
        for coord in batch {
            self.dirty.remove(&coord);
            let keep = !self.unkept.remove(&coord);
            if !self.tile_sources.contains_key(&coord) {
                if self.remove_tile(coord) {
                    report.removed += 1;
                    removed.insert(coord);
                }
                continue;
            }
            let hash = self.input_hash(coord);
            if self.tile(coord).is_some_and(|tile| tile.input_hash == hash) {
                report.unchanged += 1;
                continue;
            }
            let volumes = self
                .volumes
                .values()
                .filter(|volume| self.overlaps(volume, coord))
                .cloned()
                .collect();
            self.building.insert(coord);
            let known = self.workings.iter().find(|(at, _)| *at == coord);
            jobs.push(TileJob {
                parts: self.parts(coord),
                workings: known.map(|(_, workings)| workings.clone()),
                coord,
                hash,
                grid: self.grid,
                settings: self.settings.clone(),
                triangles: self.triangles(coord),
                volumes,
                store: self.store.clone(),
                keep,
            });
        }
        self.tiles_changed(&removed);
        (jobs, report)
    }

    /// Builds jobs in the mesh's pool, for when waiting is fine.
    pub fn build_jobs(&self, jobs: Vec<TileJob>) -> Vec<BuiltTile> {
        self.settings.pool.map(jobs, TileJob::build)
    }

    /// Puts built tiles into the mesh.
    pub fn install_built(&mut self, built: Vec<BuiltTile>) -> BuildReport {
        if built.is_empty() {
            return BuildReport::default();
        }
        profiler::zone!("join walkable tiles");
        let mut report = BuildReport::default();
        let mut changed = BTreeSet::new();
        for BuiltTile {
            coord,
            hash,
            data,
            found,
            workings,
        } in built
        {
            self.building.remove(&coord);
            if let Some(workings) = workings {
                self.workings.retain(|(at, _)| *at != coord);
                self.workings.push((coord, workings));
                let most = self.workings.len().saturating_sub(MOST_WORKINGS);
                self.workings.drain(..most);
            }
            // What lay over it may have been taken away meanwhile.
            let data = self.tile_sources.contains_key(&coord).then_some(data);
            match data {
                Some(Ok(data)) => {
                    self.install(coord, hash, data);
                    report.built += 1;
                    report.found += usize::from(found);
                    changed.insert(coord);
                }
                Some(Err(why)) => {
                    if self.remove_tile(coord) {
                        changed.insert(coord);
                    }
                    report.failed.push((coord, why));
                }
                None => {
                    if self.remove_tile(coord) {
                        report.removed += 1;
                        changed.insert(coord);
                    }
                }
            }
        }
        self.tiles_changed(&changed);
        report
    }

    fn tiles_changed(&mut self, changed: &BTreeSet<(i32, i32)>) {
        if !changed.is_empty() {
            self.reconnect(changed);
            let size = self.grid.tile_size();
            // Only what an end can reach decides where it is.
            self.attach_links(|_, point, reach| {
                let tile = |at: f32| (at / size).floor() as i32;
                let (first, last) = (tile(point.x - reach), tile(point.x + reach));
                let mut near = changed.range((first, i32::MIN)..=(last, i32::MAX));
                let (low, high) = (tile(point.z - reach), tile(point.z + reach));
                near.any(|&(_, z)| (low..=high).contains(&z))
            });
            self.revision += 1;
        }
    }

    fn triangles(&self, coord: (i32, i32)) -> Vec<Triangle> {
        let mut triangles = Vec::new();
        let mut bodies = 0;
        for id in self.tile_sources.get(&coord).into_iter().flatten() {
            let source = &self.sources[id];
            let indices = source.tiles[&coord].triangles.iter().copied();
            add_triangles(&source.geometry, indices, &mut bodies, &mut triangles);
        }
        triangles
    }

    fn parts(&self, coord: (i32, i32)) -> Vec<Part> {
        let ids = self.tile_sources.get(&coord).into_iter().flatten();
        let buckets = ids.map(|id| &self.sources[id].tiles[&coord]);
        let part = |bucket: &Bucket| Part {
            hash: bucket.hash,
            count: bucket.triangles.len(),
        };
        buckets.map(part).collect()
    }

    fn input_hash(&self, coord: (i32, i32)) -> u64 {
        let mut hash = Fnv1a64Hasher::new();
        for id in self.tile_sources.get(&coord).into_iter().flatten() {
            hash.update(&self.sources[id].tiles[&coord].hash.to_le_bytes());
        }
        for volume in self.volumes.values() {
            if self.overlaps(volume, coord) {
                for value in volume
                    .outline
                    .iter()
                    .flatten()
                    .chain([&volume.min_y, &volume.max_y])
                {
                    hash.update(&value.to_bits().to_le_bytes());
                }
                hash.update(&[volume.area.unwrap_or(u8::MAX), 0xa5]);
            }
        }
        hash.finish()
    }

    pub(crate) fn tile(&self, coord: (i32, i32)) -> Option<&Tile> {
        let slot = *self.coords.get(&coord)?;
        self.slots[slot as usize].tile.as_ref()
    }

    /// The tile and number of a polygon that still exists.
    pub(crate) fn poly(&self, reference: PolyRef) -> Option<(&Tile, usize)> {
        let slot = self.slots.get(reference.slot())?;
        let tile = slot.tile.as_ref()?;
        (slot.version == reference.version() && reference.poly() < tile.data.polys.len())
            .then_some((tile, reference.poly()))
    }

    /// Whether the polygon still exists.
    pub fn is_valid(&self, reference: PolyRef) -> bool {
        self.poly(reference).is_some()
    }

    /// Whether all of a way can still be gone: its ground is there and its links are open.
    pub(crate) fn still_there(&self, corridor: &[Step]) -> bool {
        corridor.iter().all(|step| {
            self.is_valid(step.poly)
                && step
                    .hop
                    .is_none_or(|hop| self.links.get(&hop.link).is_some_and(|link| link.enabled))
        })
    }

    pub(crate) fn reference(&self, slot: u32, poly: usize) -> PolyRef {
        PolyRef::new(slot, self.slots[slot as usize].version, poly as u16)
    }

    pub(crate) fn install(&mut self, coord: (i32, i32), hash: u64, data: TileData) {
        let slot = match self.coords.get(&coord) {
            Some(&slot) => slot,
            None => {
                let slot = self.free.pop().unwrap_or_else(|| {
                    self.slots.push(Slot::default());
                    (self.slots.len() - 1) as u32
                });
                self.coords.insert(coord, slot);
                slot
            }
        };
        let entry = &mut self.slots[slot as usize];
        let before = entry.version;
        entry.version = before.wrapping_add(1).max(1);
        let versions = [before, entry.version];
        let old = entry.tile.as_ref().map(|tile| &tile.data);
        let (old, new) = (old.unwrap_or(&EMPTY), Some(&data));
        self.changes
            .replaced(self.revision + 1, slot as usize, versions, old, new);
        entry.tile = Some(Tile::new(coord, hash, data));
    }

    fn remove_tile(&mut self, coord: (i32, i32)) -> bool {
        let Some(slot) = self.coords.remove(&coord) else {
            return false;
        };
        let entry = &mut self.slots[slot as usize];
        if let Some(tile) = entry.tile.take() {
            // The next tile here has another version.
            let versions = [entry.version; 2];
            self.changes
                .replaced(self.revision + 1, slot as usize, versions, &tile.data, None);
        }
        self.free.push(slot);
        true
    }

    /// Works out the portals of the changed tiles and of the tiles beside them.
    pub(crate) fn reconnect(&mut self, changed: &BTreeSet<(i32, i32)>) {
        let mut stale = BTreeSet::new();
        for &(x, z) in changed {
            stale.insert((x, z));
            for (dx, dz) in SIDES {
                stale.insert((x + dx, z + dz));
            }
        }
        for coord in stale {
            self.regions.touch(coord);
            let Some(&slot) = self.coords.get(&coord) else {
                continue;
            };
            let doors = self.doors_of(slot);
            if let Some(tile) = self.slots[slot as usize].tile.as_mut() {
                tile.doors = doors;
            }
        }
    }

    fn doors_of(&self, slot: u32) -> Doors {
        let mut doors = Doors::default();
        let Some(tile) = self.slots[slot as usize].tile.as_ref() else {
            return doors;
        };
        for (index, poly) in tile.data.polys.iter().enumerate() {
            doors.next();
            for (edge, &behind) in poly.neighbors.iter().enumerate().take(poly.count()) {
                if behind == NO_NEIGHBOR {
                    continue;
                }
                if behind & BORDER == 0 {
                    let to = self.reference(slot, usize::from(behind));
                    let area = tile.data.polys[usize::from(behind)].area;
                    let ends = [poly.corners[edge], poly.corners[(edge + 1) % poly.count()]];
                    doors.whole(to, edge, area, ends);
                } else {
                    let ends = tile.edge(index, edge);
                    self.border_doors(tile, usize::from(behind & 3), edge, ends, &mut doors);
                }
            }
        }
        doors.next();
        doors.shrink();
        doors
    }

    /// The ways from one border edge into the tile behind it.
    fn border_doors(
        &self,
        tile: &Tile,
        side: usize,
        edge: usize,
        (a, b): (Vec3, Vec3),
        doors: &mut Doors,
    ) {
        let (dx, dz) = SIDES[side];
        let Some(&slot) = self.coords.get(&(tile.coord.0 + dx, tile.coord.1 + dz)) else {
            return;
        };
        let Some(other) = self.slots[slot as usize].tile.as_ref() else {
            return;
        };
        let facing = BORDER | ((side as u16 + 2) % 4);
        // The coordinate that runs along this side.
        let along = |at: Vec3| if dx != 0 { at.z } else { at.x };
        let at_point = |from: Vec3, to: Vec3, value: f32| {
            let length = along(to) - along(from);
            let t = if length.abs() > 1.0e-6 {
                ((value - along(from)) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            from.lerp(to, t)
        };
        let tolerance = self.shape.max_climb + self.grid.cell_height;
        for (index, poly) in other.data.polys.iter().enumerate() {
            for (their, &behind) in poly.neighbors.iter().enumerate().take(poly.count()) {
                if behind != facing {
                    continue;
                }
                let (c, d) = other.edge(index, their);
                let low = along(a).min(along(b)).max(along(c).min(along(d)));
                let high = along(a).max(along(b)).min(along(c).max(along(d)));
                if high - low < 1.0e-3 {
                    continue;
                }
                let middle = 0.5 * (low + high);
                if (at_point(a, b, middle).y - at_point(c, d, middle).y).abs() > tolerance {
                    continue;
                }
                // The edge runs from the right end to the left end.
                let (first, second) = if along(a) <= along(b) {
                    (low, high)
                } else {
                    (high, low)
                };
                let ends = [at_point(a, b, first), at_point(a, b, second)];
                doors.part(self.reference(slot, index), edge, poly.area, ends);
            }
        }
    }

    /// Adds a link, or replaces the one of `id`. An end with no ground within
    /// reach leaves the link unused until there is some.
    pub fn set_link(&mut self, id: u64, link: Link) -> Result<(), Error> {
        let usable = usable_point(link.start)
            && usable_point(link.end)
            && link.snap_radius > 0.0
            && link.snap_radius <= 100.0
            && link.area < AREA_COUNT
            && link.extra_cost >= 0.0
            && link.extra_cost <= MAX_COORDINATE;
        if !usable {
            return Err(Error::Invalid("link"));
        }
        let enabled = self.links.get(&id).is_none_or(|state| state.enabled);
        self.links.insert(
            id,
            LinkState {
                link,
                enabled,
                ends: [None, None],
            },
        );
        self.attach_links(|other, _, _| other == id);
        self.revision += 1;
        Ok(())
    }

    pub fn remove_link(&mut self, id: u64) -> bool {
        let removed = self.links.remove(&id).is_some();
        if removed {
            self.attach_links(|_, _, _| false);
            self.revision += 1;
        }
        removed
    }

    /// Switches a link off or on again. False if there is no such link.
    pub fn set_link_enabled(&mut self, id: u64, enabled: bool) -> bool {
        let Some(state) = self.links.get_mut(&id) else {
            return false;
        };
        if state.enabled != enabled {
            state.enabled = enabled;
            self.revision += 1;
            if enabled && state.ends.iter().all(Option::is_some) {
                let ends = [state.link.start, state.link.end];
                self.changes.opened(self.revision, ends.into_iter());
            }
        }
        true
    }

    /// Whether both ends of the link are on the surface.
    pub fn link_is_connected(&self, id: u64) -> bool {
        self.links
            .get(&id)
            .is_some_and(|state| state.ends.iter().all(Option::is_some))
    }

    /// Finds the ground at those ends of links that `look`, told the link, the place and how far
    /// from it ground may be, wants looked at.
    fn attach_links(&mut self, look: impl Fn(u64, Vec3, f32) -> bool) {
        let filter = Filter::default();
        let ends: Vec<_> = self
            .links
            .iter()
            .map(|(&id, state)| {
                let link = state.link;
                let is_far = |&end: &Vec3| !look(id, end, link.snap_radius);
                if [link.start, link.end].iter().all(is_far) {
                    return (id, state.ends);
                }
                let extent = Vec3::new(
                    link.snap_radius,
                    link.snap_radius.max(self.shape.max_climb),
                    link.snap_radius,
                );
                let ends = [link.start, link.end].map(|point| {
                    self.nearest(point, extent, &filter)
                        .map(|found| (found.poly, found.position))
                });
                (id, ends)
            })
            .collect();
        self.poly_links.clear();
        for (id, ends) in ends {
            let Some(state) = self.links.get_mut(&id) else {
                continue;
            };
            let was_open = state.ends.iter().all(Option::is_some);
            state.ends = ends;
            let (Some((from, _)), Some((to, _))) = (ends[0], ends[1]) else {
                continue;
            };
            if !was_open && state.enabled {
                // Whoever calls this raises the revision then.
                let ends = [state.link.start, state.link.end];
                self.changes.opened(self.revision + 1, ends.into_iter());
            }
            self.poly_links
                .entry(from)
                .or_default()
                .push(LinkEnd { id, forward: true });
            if state.link.bidirectional {
                self.poly_links
                    .entry(to)
                    .or_default()
                    .push(LinkEnd { id, forward: false });
            }
        }
    }

    /// What it is built from, in the order of the ids.
    pub fn sources(&self) -> impl Iterator<Item = (u64, &Geometry)> {
        let sources = self.sources.iter();
        sources.map(|(&id, sorted)| (id, sorted.geometry()))
    }

    pub fn volumes(&self) -> impl Iterator<Item = (u64, &Volume)> {
        self.volumes.iter().map(|(&id, volume)| (id, volume))
    }

    /// Bytes that the built tiles take.
    pub fn bytes(&self) -> usize {
        let tiles = self.slots.iter().filter_map(|slot| slot.tile.as_ref());
        tiles.map(Tile::bytes).sum()
    }

    pub fn tile_count(&self) -> usize {
        self.coords.len()
    }

    pub fn polygon_count(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|slot| slot.tile.as_ref())
            .map(|tile| tile.data.polys.len())
            .sum()
    }

    /// Every polygon with its area type and corners, tile by tile: for drawing
    /// the surface.
    pub fn polygons(&self) -> impl Iterator<Item = (PolyRef, u8, Vec<Vec3>)> + '_ {
        self.coords.values().flat_map(move |&slot| {
            let tile = self.slots[slot as usize].tile.as_ref();
            tile.into_iter().flat_map(move |tile| {
                tile.data
                    .polys
                    .iter()
                    .enumerate()
                    .map(move |(index, poly)| {
                        let corners = (0..poly.count()).map(|c| tile.corner(index, c)).collect();
                        (self.reference(slot, index), poly.area, corners)
                    })
            })
        })
    }
}

/// The `limit` tiles of `tiles` closest to a tile that holds one of `near`,
/// closest first. A game has hundreds of walkers and a new level thousands of
/// tiles, so this does not measure every tile against every walker.
fn closest_first(
    tiles: impl Iterator<Item = (i32, i32)>,
    near: &[Vec3],
    size: f32,
    limit: usize,
) -> Vec<(i32, i32)> {
    // Saturates far beyond any surface.
    let tile = |at: f32| i64::from((at / size).floor() as i32);
    // Sorted by x, and each once.
    let held: BTreeSet<(i64, i64)> = near.iter().map(|at| (tile(at.x), tile(at.z))).collect();
    let held: Vec<(i64, i64)> = held.into_iter().collect();
    let away = |(x, z): (i32, i32)| {
        let (x, z) = (i64::from(x), i64::from(z));
        let (below, above) = held.split_at(held.partition_point(|at| at.0 < x));
        let mut best = u64::MAX;
        // Outwards in x until x alone is as far as the closest found.
        let mut closer = |&(other_x, other_z): &(i64, i64)| {
            let across = other_x.abs_diff(x).pow(2);
            let worth = across < best;
            if worth {
                best = best.min(across.saturating_add(other_z.abs_diff(z).pow(2)));
            }
            worth
        };
        above.iter().all(&mut closer);
        below.iter().rev().all(&mut closer);
        best
    };
    let mut all: Vec<(u64, (i32, i32))> = tiles.map(|coord| (away(coord), coord)).collect();
    if limit < all.len() {
        all.select_nth_unstable(limit);
        all.truncate(limit);
    }
    all.sort_unstable();
    all.into_iter().map(|(_, coord)| coord).collect()
}

fn check(shape: &AgentShape, settings: &BuildSettings) -> Result<(), Error> {
    let within = |value: f32, low: f32, high: f32| value >= low && value <= high;
    if !within(settings.cell_size, 0.01, 10.0) || !within(settings.cell_height, 0.01, 10.0) {
        return Err(Error::Invalid("voxel size"));
    }
    if !(16..=512).contains(&settings.tile_cells) {
        return Err(Error::Invalid("tile size: 16 to 512 voxels"));
    }
    if !within(shape.radius, 0.0, 64.0 * settings.cell_size) {
        return Err(Error::Invalid("agent radius: at most 64 voxels"));
    }
    if !within(
        shape.height,
        settings.cell_height,
        10_000.0 * settings.cell_height,
    ) {
        return Err(Error::Invalid("agent height"));
    }
    if !within(shape.max_climb, 0.0, shape.height) {
        return Err(Error::Invalid("agent climb: at most its height"));
    }
    if !within(shape.max_slope, 0.0, 89f32.to_radians()) {
        return Err(Error::Invalid("agent slope: 0 to 89 degrees"));
    }
    if !within(settings.max_edge_length, 0.0, 10_000.0)
        || !within(settings.max_simplification_error, 0.0, 100.0)
        || !within(settings.detail_sample_distance, 0.0, 1_000.0)
        || !within(settings.detail_max_error, 0.0, 1_000.0)
    {
        return Err(Error::Invalid("build settings"));
    }
    Ok(())
}
