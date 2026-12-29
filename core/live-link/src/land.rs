//! Ground that is too large for the text of a level.
//!
//! A land is a square of heights with the shares of its layers and its holes, cut into tiles of
//! [`TILE`] by [`TILE`] cells. Next to the finest there are coarser levels, in which one tile
//! covers four of the level before. Whoever shows or walks on the land reads the tiles they need,
//! each by itself, so its size on the disk does not matter for them.
//!
//! The heights of a coarser level are every second point of the finer one, and no average: where
//! two levels meet, both have the same height at the points they share, and there is no crack.
//!
//! A [`Land`] is also what an editor works on. Tiles that were changed stay in memory, and copies
//! of a land share all tiles they have in common, so each step of an undo history can keep one.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::RangeInclusive;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::groundwork::Groundwork;

/// Cells along a side of a tile.
pub const TILE: usize = 128;
/// Points along a side of what is stored of a tile: one for each corner of its cells, and one more
/// all around, for slopes and for pictures that are blended between points.
pub const TILE_POINTS: usize = TILE + 3;
/// Most tiles along a side of a land.
pub const MAX_LAND_TILES: usize = 256;
/// The coarsest level has at most this many tiles along a side.
pub const ROOT_TILES: usize = 8;
/// No ground is higher or lower than this many metres.
pub const MAX_LAND_HEIGHT: f32 = 16_000.0;
/// Heights are kept in steps of this many metres.
pub const HEIGHT_STEP: f32 = 1.0 / 512.0;
/// Most layers a land can have, as in [`super::level_document::MAX_GROUND_LAYERS`].
const MAX_LAYERS: usize = super::level_document::MAX_GROUND_LAYERS;

const MAGIC: [u8; 8] = *b"BSLAND1\n";
const HEADER_BYTES: u64 = 32;
const ENTRY_BYTES: usize = 20;
const POINTS: usize = TILE_POINTS * TILE_POINTS;
/// Decoded tiles of a file that are kept, in case they are needed again soon.
const KEPT_TILES: usize = 96;

/// Names one tile. Level 0 is the finest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileId {
    pub level: usize,
    pub column: usize,
    pub row: usize,
}

/// Points along columns and rows, both ends included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rect {
    pub columns: RangeInclusive<usize>,
    pub rows: RangeInclusive<usize>,
}

/// What a tile holds, row by row, [`TILE_POINTS`] points to a row. The point `(1, 1)` is the first
/// corner of the tile. Outside of the land the outermost points are repeated.
#[derive(Clone, Debug, PartialEq)]
pub struct LandTile {
    /// In metres.
    pub heights: Vec<f32>,
    /// One byte for every layer at each point, which add up to 255. Empty where the first layer
    /// covers everything.
    pub shares: Vec<u8>,
    /// How much of the cell that begins at a point is missing: 0 or 255 in the finest level.
    /// Empty without any holes.
    pub holes: Vec<u8>,
}

impl LandTile {
    fn flat() -> Self {
        Self {
            heights: vec![0.0; POINTS],
            shares: Vec::new(),
            holes: Vec::new(),
        }
    }

    /// Lowest and highest point of the tile itself.
    #[must_use]
    pub fn span(&self) -> [f32; 2] {
        let (rows, _) = self.heights.as_chunks::<TILE_POINTS>();
        let rows = rows.iter().skip(1).take(TILE + 1);
        let all = rows.flat_map(|row| &row[1..TILE + 2]);
        all.fold([f32::INFINITY, f32::NEG_INFINITY], |[low, high], h| {
            [low.min(*h), high.max(*h)]
        })
    }

    /// Whether a cell of the tile itself is missing.
    #[must_use]
    pub fn is_hole(&self, column: usize, row: usize) -> bool {
        let at = (row + 1) * TILE_POINTS + column + 1;
        self.holes.get(at).is_some_and(|share| *share >= 128)
    }
}

/// A rectangle of the finest points of a land, to look at or to change.
#[derive(Clone, Debug, PartialEq)]
pub struct Patch {
    pub rect: Rect,
    pub heights: Vec<f32>,
    /// One byte for every layer at each point.
    pub shares: Vec<u8>,
    /// Whether the cell that begins at a point is missing.
    pub holes: Vec<bool>,
}

impl Patch {
    #[must_use]
    pub fn columns(&self) -> usize {
        self.rect.columns.end() + 1 - self.rect.columns.start()
    }

    #[must_use]
    pub fn rows(&self) -> usize {
        self.rect.rows.end() + 1 - self.rect.rows.start()
    }
}

/// Large ground. Cloning it is cheap.
#[derive(Clone)]
pub struct Land {
    tiles: usize,
    layers: usize,
    file: Option<Arc<LandFile>>,
    changed: Arc<BTreeMap<TileId, Arc<LandTile>>>,
    /// What roads do to it, for those who look at it and walk on it.
    roads: Option<Arc<Groundwork>>,
}

impl fmt::Debug for Land {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Land")
            .field("tiles", &self.tiles)
            .field("layers", &self.layers)
            .field("changed", &self.changed.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for Land {
    /// Whether both are the same state of the same file. Two files with the same content differ.
    fn eq(&self, other: &Self) -> bool {
        let same_file = match (&self.file, &other.file) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_tiles = || {
            self.changed.len() == other.changed.len()
                && (self.changed.iter().zip(&*other.changed))
                    .all(|((a, x), (b, y))| a == b && Arc::ptr_eq(x, y))
        };
        let same_roads = match (&self.roads, &other.roads) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            (None, None) => true,
            _ => false,
        };
        same_file
            && same_roads
            && (self.tiles, self.layers) == (other.tiles, other.layers)
            && (Arc::ptr_eq(&self.changed, &other.changed) || same_tiles())
    }
}

/// How many levels a land with so many tiles along a side has.
#[must_use]
pub fn levels(tiles: usize) -> usize {
    let mut count = 1;
    while tiles_at(tiles, count - 1) > ROOT_TILES {
        count += 1;
    }
    count
}

const fn tiles_at(tiles: usize, level: usize) -> usize {
    tiles.div_ceil(1 << level)
}

fn check_size(tiles: usize, layers: usize) -> Result<(), String> {
    if !(1..=MAX_LAND_TILES).contains(&tiles) {
        return Err(format!(
            "a land has 1 to {MAX_LAND_TILES} tiles along a side and not {tiles}"
        ));
    }
    if layers > MAX_LAYERS {
        return Err(format!("a land has at most {MAX_LAYERS} layers"));
    }
    Ok(())
}

impl Land {
    /// Flat ground of so many tiles along each side.
    pub fn flat(tiles: usize, layers: usize) -> Result<Self, String> {
        check_size(tiles, layers)?;
        Ok(Self {
            tiles,
            layers,
            file: None,
            changed: Arc::default(),
            roads: None,
        })
    }

    /// Opens a file. Its tiles are read when they are needed.
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = LandFile::open(path)?;
        Ok(Self {
            tiles: file.tiles,
            layers: file.layers,
            file: Some(Arc::new(file)),
            changed: Arc::default(),
            roads: None,
        })
    }

    /// Tiles along a side of the finest level.
    #[must_use]
    pub const fn tiles(&self) -> usize {
        self.tiles
    }

    /// Cells along a side of the finest level. There is one point more.
    #[must_use]
    pub const fn cells(&self) -> usize {
        self.tiles * TILE
    }

    #[must_use]
    pub const fn layers(&self) -> usize {
        self.layers
    }

    #[must_use]
    pub fn levels(&self) -> usize {
        levels(self.tiles)
    }

    /// Tiles along a side of a level.
    #[must_use]
    pub const fn tiles_at(&self, level: usize) -> usize {
        tiles_at(self.tiles, level)
    }

    /// Whether anything differs from the file.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        self.file.is_none() || !self.changed.is_empty()
    }

    /// Roads belong to the level and not into the file.
    fn can_change(&self) -> Result<(), String> {
        match self.roads {
            Some(_) => Err("land with roads in it is only to look at".to_owned()),
            None => Ok(()),
        }
    }

    fn holds(&self, id: TileId) -> bool {
        id.level < self.levels() && id.column.max(id.row) < self.tiles_at(id.level)
    }

    /// The same land with roads in it, to look at and to walk on. It cannot be changed.
    #[must_use]
    pub fn with_roads(&self, roads: Arc<Groundwork>) -> Self {
        Self {
            roads: Some(roads),
            ..self.clone()
        }
    }

    /// The land as it was made, without any roads.
    #[must_use]
    pub fn without_roads(&self) -> Self {
        Self {
            roads: None,
            ..self.clone()
        }
    }

    /// A tile, from memory or from the file. Works on any thread.
    pub fn tile(&self, id: TileId) -> Result<Arc<LandTile>, String> {
        let tile = self.plain_tile(id)?;
        Ok(match &self.roads {
            Some(roads) => roads.tile(id, tile, self.last(id.level), self.layers),
            None => tile,
        })
    }

    fn plain_tile(&self, id: TileId) -> Result<Arc<LandTile>, String> {
        if let Some(tile) = self.changed.get(&id) {
            return Ok(tile.clone());
        }
        if !self.holds(id) {
            return Err(format!("the land has no tile {id:?}"));
        }
        match &self.file {
            Some(file) => file.tile(id),
            None => Ok(Arc::new(LandTile::flat())),
        }
    }

    /// Lowest and highest point of a tile, without reading it. Below roads it may be a little more.
    #[must_use]
    pub fn span(&self, id: TileId) -> [f32; 2] {
        let plain = match (self.changed.get(&id), &self.file) {
            (Some(tile), _) => tile.span(),
            (None, Some(file)) => file.entry(id).map_or([0.0; 2], |entry| entry.span),
            (None, None) => [0.0; 2],
        };
        match &self.roads {
            Some(roads) => roads.span(id, plain),
            None => plain,
        }
    }

    /// The tiles that differ between two states of a land, which have to have the same size.
    #[must_use]
    pub fn differences(&self, other: &Self) -> Vec<TileId> {
        let same_file = match (&self.file, &other.file) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_file || self.tiles != other.tiles || self.layers != other.layers {
            return self.all_tiles().collect();
        }
        let (a, b) = (&self.changed, &other.changed);
        let mut out: Vec<TileId> = (a.iter())
            .filter(|(id, tile)| b.get(id).is_none_or(|other| !Arc::ptr_eq(tile, other)))
            .map(|(id, _)| *id)
            .collect();
        out.extend(b.keys().filter(|id| !a.contains_key(id)));
        let differs = |id: &TileId| match (&self.roads, &other.roads) {
            (Some(a), b) => a.differs(b.as_deref(), *id),
            (None, Some(b)) => b.differs(None, *id),
            (None, None) => false,
        };
        let same_roads = match (&self.roads, &other.roads) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_roads {
            let known: BTreeSet<TileId> = out.iter().copied().collect();
            let more = self.all_tiles().filter(|id| !known.contains(id));
            out.extend(more.filter(differs));
        }
        out
    }

    /// Bytes of memory for the changed tiles that `other` does not share.
    #[must_use]
    pub fn bytes_beside(&self, other: Option<&Self>) -> usize {
        let own = self.changed.iter().filter(|(id, tile)| {
            let shared = other.and_then(|other| other.changed.get(id));
            shared.is_none_or(|other| !Arc::ptr_eq(tile, other))
        });
        own.map(|(_, tile)| tile.heights.len() * 4 + tile.shares.len() + tile.holes.len())
            .sum()
    }

    /// What another program has to know to have the same land, if it has `known` already: the tiles
    /// that differ, or all of them if this is another file or has other layers. `None` if nothing
    /// differs. See [`Self::from_told`].
    #[must_use]
    pub fn tell(&self, known: Option<&Self>) -> Option<Result<Vec<u8>, String>> {
        let (this, known) = (self.without_roads(), known.map(Self::without_roads));
        let known = known.filter(|known| {
            let same_file = match (&this.file, &known.file) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            same_file && (this.tiles, this.layers) == (known.tiles, known.layers)
        });
        if known.as_ref() == Some(&this) {
            return None;
        }
        // What `known` has beside its first file was saved since, so the file on the disk has it.
        // It may have been undone here.
        let ids: BTreeSet<TileId> = match &known {
            Some(known) => (this.changed.keys())
                .chain(known.changed.keys())
                .copied()
                .collect(),
            None => this.all_tiles().collect(),
        };
        let mut out = vec![u8::from(known.is_some()), this.layers as u8];
        out.extend((this.tiles as u32).to_le_bytes());
        for id in ids {
            let tile = match this.plain_tile(id) {
                Ok(tile) => encode(&tile, this.layers),
                Err(problem) => return Some(Err(problem)),
            };
            for number in [id.level, id.column, id.row, tile.len()] {
                out.extend((number as u32).to_le_bytes());
            }
            out.extend(tile);
        }
        Some(Ok(out))
    }

    /// The land that [`Self::tell`] told of. `file` opens the one on the disk, if it is needed.
    pub fn from_told(
        told: &[u8],
        file: impl FnOnce() -> Result<Self, String>,
    ) -> Result<Self, String> {
        let wrong = || "that is no land".to_owned();
        let number = |rest: &mut &[u8]| {
            let (number, after) = rest.split_first_chunk::<4>()?;
            *rest = after;
            Some(u32::from_le_bytes(*number) as usize)
        };
        let (&[changes, layers], mut rest) = told.split_first_chunk::<2>().ok_or_else(wrong)?;
        let layers = usize::from(layers);
        let tiles = number(&mut rest).ok_or_else(wrong)?;
        check_size(tiles, layers)?;
        let mut land = match changes {
            0 => Self::flat(tiles, layers)?,
            _ => file()?,
        };
        if (land.tiles, land.layers) != (tiles, layers) {
            return Err("the file of the land is another one".to_owned());
        }
        let mut changed = BTreeMap::new();
        while !rest.is_empty() {
            let mut next = || number(&mut rest).ok_or_else(wrong);
            let [level, column, row, bytes] = [next()?, next()?, next()?, next()?];
            let (tile, after) = rest.split_at_checked(bytes).ok_or_else(wrong)?;
            rest = after;
            let id = TileId { level, column, row };
            let tile = decode(tile, layers).filter(|_| land.holds(id));
            changed.insert(id, Arc::new(tile.ok_or_else(wrong)?));
        }
        land.changed = Arc::new(changed);
        Ok(land)
    }

    fn all_tiles(&self) -> impl Iterator<Item = TileId> + use<> {
        let tiles = self.tiles;
        (0..levels(tiles)).flat_map(move |level| {
            let side = tiles_at(tiles, level);
            (0..side * side).map(move |i| TileId {
                level,
                column: i % side,
                row: i / side,
            })
        })
    }

    /// The last point of a level along a side.
    const fn last(&self, level: usize) -> usize {
        self.cells() >> level
    }

    /// Copies a rectangle of the finest points.
    pub fn patch(&self, rect: Rect) -> Result<Patch, String> {
        self.check_rect(&rect)?;
        let [columns, rows] = [&rect.columns, &rect.rows].map(|r| [*r.start(), *r.end()]);
        let block = self.block(0, columns, rows)?;
        Ok(Patch {
            heights: block.heights,
            shares: block.shares,
            holes: block.holes.iter().map(|share| *share >= 128).collect(),
            rect,
        })
    }

    fn check_rect(&self, rect: &Rect) -> Result<(), String> {
        let fits = |r: &RangeInclusive<usize>| !r.is_empty() && *r.end() <= self.cells();
        if fits(&rect.columns) && fits(&rect.rows) {
            Ok(())
        } else {
            Err(format!("{rect:?} is not within the land"))
        }
    }

    /// Points of a level, both ends included, as full lists even where a tile leaves them out.
    fn block(&self, level: usize, columns: [usize; 2], rows: [usize; 2]) -> Result<Block, String> {
        let wide = columns[1] + 1 - columns[0];
        let count = wide * (rows[1] + 1 - rows[0]);
        let mut out = Block {
            columns,
            rows,
            heights: vec![0.0; count],
            shares: vec![0; count * self.layers],
            holes: vec![0; count],
        };
        let most = self.tiles_at(level) - 1;
        let of = |point: usize| (point / TILE).min(most);
        for row in of(rows[0])..=of(rows[1]) {
            for column in of(columns[0])..=of(columns[1]) {
                let tile = self.tile(TileId { level, column, row })?;
                // The last tile also has the points at the far edge.
                let part = |[first, last]: [usize; 2], at: usize| {
                    let end = if at == most {
                        last
                    } else {
                        last.min(at * TILE + TILE - 1)
                    };
                    first.max(at * TILE)..=end
                };
                let here = part(columns, column);
                for z in part(rows, row) {
                    let from =
                        (z - row * TILE + 1) * TILE_POINTS + here.start() - column * TILE + 1;
                    let to = (z - rows[0]) * wide + here.start() - columns[0];
                    let n = here.end() + 1 - here.start();
                    out.heights[to..to + n].copy_from_slice(&tile.heights[from..from + n]);
                    if !tile.holes.is_empty() {
                        out.holes[to..to + n].copy_from_slice(&tile.holes[from..from + n]);
                    }
                    let layers = self.layers;
                    let shares = &mut out.shares[to * layers..(to + n) * layers];
                    if tile.shares.is_empty() {
                        shares
                            .iter_mut()
                            .step_by(layers.max(1))
                            .for_each(|s| *s = 255);
                    } else {
                        shares.copy_from_slice(&tile.shares[from * layers..(from + n) * layers]);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Puts changed points into the land and brings the coarser levels up to date. Returns the
    /// tiles that are different now.
    pub fn put(&mut self, patch: &Patch) -> Result<Vec<TileId>, String> {
        self.can_change()?;
        self.check_rect(&patch.rect)?;
        let count = patch.columns() * patch.rows();
        if patch.heights.len() != count
            || patch.shares.len() != count * self.layers
            || patch.holes.len() != count
        {
            return Err("a patch of the land has too few or too many points".to_owned());
        }
        if !patch.heights.iter().all(|h| h.is_finite()) {
            return Err("a height of the land is not a number".to_owned());
        }
        let ends = |r: &RangeInclusive<usize>| [*r.start(), *r.end()];
        let mut block = Block {
            columns: ends(&patch.rect.columns),
            rows: ends(&patch.rect.rows),
            heights: patch.heights.iter().map(|h| rounded(*h)).collect(),
            shares: patch.shares.clone(),
            holes: (patch.holes.iter())
                .map(|hole| if *hole { 255 } else { 0 })
                .collect(),
        };
        let mut done = Vec::new();
        self.put_block(0, &block, &mut done)?;
        for level in 1..self.levels() {
            let last = self.last(level);
            let up = |[first, end]: [usize; 2]| {
                // Shares are blended with the points next to them.
                [
                    first.saturating_sub(1).div_ceil(2),
                    end.div_ceil(2).min(last),
                ]
            };
            block = self.coarser(level, up(block.columns), up(block.rows))?;
            self.put_block(level, &block, &mut done)?;
        }
        Ok(done)
    }

    fn put_block(
        &mut self,
        level: usize,
        block: &Block,
        done: &mut Vec<TileId>,
    ) -> Result<(), String> {
        let (last, most) = (self.last(level), self.tiles_at(level) - 1);
        // A tile holds the points from one before its first to two after its last.
        let tiles = |[first, end]: [usize; 2]| {
            first.saturating_sub(TILE + 1).div_ceil(TILE)..=((end + 1) / TILE).min(most)
        };
        // Where the points along a side of a tile come from, if they are in the block.
        let sources = |tile: usize, [first, end]: [usize; 2]| -> Vec<(usize, usize)> {
            (0..TILE_POINTS)
                .filter_map(|i| {
                    let point = (tile * TILE + i).saturating_sub(1).min(last);
                    (first..=end).contains(&point).then(|| (i, point - first))
                })
                .collect()
        };
        let (wide, layers) = (block.wide(), self.layers);
        for row in tiles(block.rows) {
            let downs = sources(row, block.rows);
            for column in tiles(block.columns) {
                let id = TileId { level, column, row };
                let acrosses = sources(column, block.columns);
                if downs.is_empty() || acrosses.is_empty() {
                    continue;
                }
                let old = self.tile(id)?;
                let tiles = Arc::make_mut(&mut self.changed);
                // Without this copy it would never be the only one, and copied once more.
                drop(tiles.remove(&id));
                let mut tile = Arc::unwrap_or_clone(old);
                for &(z, from_z) in &downs {
                    for &(x, from_x) in &acrosses {
                        let (to, from) = (z * TILE_POINTS + x, from_z * wide + from_x);
                        tile.heights[to] = block.heights[from];
                        let shares = &block.shares[from * layers..(from + 1) * layers];
                        if tile.shares.is_empty() && shares.iter().skip(1).any(|s| *s != 0) {
                            tile.shares = vec![0; POINTS * layers];
                            let first = tile.shares.iter_mut().step_by(layers);
                            first.for_each(|s| *s = 255);
                        }
                        if !tile.shares.is_empty() {
                            tile.shares[to * layers..(to + 1) * layers].copy_from_slice(shares);
                        }
                        let hole = block.holes[from];
                        if tile.holes.is_empty() && hole != 0 {
                            tile.holes = vec![0; POINTS];
                        }
                        if !tile.holes.is_empty() {
                            tile.holes[to] = hole;
                        }
                    }
                }
                tiles.insert(id, Arc::new(tile));
                done.push(id);
            }
        }
        Ok(())
    }

    /// Points of a level made from the finer one.
    fn coarser(
        &self,
        level: usize,
        columns: [usize; 2],
        rows: [usize; 2],
    ) -> Result<Block, String> {
        let last = self.last(level - 1);
        let around =
            |[first, end]: [usize; 2]| [(first * 2).saturating_sub(1), (end * 2 + 1).min(last)];
        let fine = self.block(level - 1, around(columns), around(rows))?;
        Ok(shrink(&fine, last, self.layers, columns, rows))
    }

    /// Height at a place that is given in points of the finest level, on the two triangles of its
    /// cell. The cells are cut between their second and their third corner.
    pub fn height(&self, at: [f64; 2]) -> Result<f64, String> {
        self.height_on(0, at)
    }

    /// As [`Self::height`] on a coarser level, for places that are far apart: fewer tiles are read.
    pub fn height_on(&self, level: usize, at: [f64; 2]) -> Result<f64, String> {
        let cells = self.last(level);
        let scale = (1_u64 << level) as f64;
        let [x, z] = at.map(|v| (v / scale).clamp(0.0, cells as f64));
        let [column, row] = [x, z].map(|v| (v as usize).min(cells - 1));
        let [across, down] = [column, row].map(|v| v / TILE);
        let id = TileId {
            level,
            column: across,
            row: down,
        };
        let tile = self.tile(id)?;
        let first = (row - down * TILE + 1) * TILE_POINTS + column - across * TILE + 1;
        let corner = |x: usize, z: usize| f64::from(tile.heights[first + z * TILE_POINTS + x]);
        Ok(on_cell(
            [corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1)],
            [x - column as f64, z - row as f64],
        ))
    }

    /// Gives the land another number of layers. `change` turns the shares of the old layers at a
    /// point into those of the new ones, which have to add up to 255.
    pub fn change_layers(
        &mut self,
        layers: usize,
        change: impl Fn(&[u8], &mut [u8]),
    ) -> Result<(), String> {
        self.can_change()?;
        check_size(self.tiles, layers)?;
        let old = self.clone();
        let whole = [255, 0, 0, 0, 0, 0, 0, 0];
        let mut plain = [0; MAX_LAYERS];
        if old.layers > 0 && layers > 0 {
            change(&whole[..old.layers], &mut plain[..layers]);
        }
        let stays = layers == 0 || old.layers == 0 || plain[..layers] == whole[..layers];
        let mut changed = BTreeMap::new();
        for id in old.all_tiles() {
            let empty = match (old.changed.get(&id), &old.file) {
                (Some(tile), _) => tile.shares.is_empty(),
                (None, Some(file)) => !file.entry(id).is_some_and(|entry| entry.painted),
                (None, None) => true,
            };
            if empty && stays {
                if let Some(tile) = old.changed.get(&id) {
                    changed.insert(id, tile.clone());
                }
                continue;
            }
            let tile = old.tile(id)?;
            let mut new = LandTile::clone(&tile);
            new.shares = vec![0; POINTS * layers];
            for (i, to) in new.shares.chunks_exact_mut(layers.max(1)).enumerate() {
                let from = tile.shares.get(i * old.layers..(i + 1) * old.layers);
                change(from.unwrap_or(&whole[..old.layers]), to);
            }
            if (new.shares.chunks_exact(layers.max(1))).all(|point| point[0] == 255) {
                new.shares = Vec::new();
            }
            changed.insert(id, Arc::new(new));
        }
        self.layers = layers;
        self.changed = Arc::new(changed);
        Ok(())
    }

    /// Writes all of it to a file. Tiles that did not change are copied as they are. This does not
    /// work in place: `path` must not be the file it was opened from.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.can_change()?;
        let out = File::create(path).map_err(shown)?;
        let mut out = Writer::new(BufWriter::new(out), self.tiles, self.layers)?;
        for id in self.all_tiles() {
            let kept = match (self.changed.get(&id), &self.file) {
                (None, Some(file)) if file.layers == self.layers || !file.is_painted(id) => {
                    Some(file.raw(id)?)
                }
                _ => None,
            };
            match kept {
                Some((bytes, entry)) => out.put(&bytes, entry.span, entry.painted)?,
                None => out.tile(&*self.tile(id)?)?,
            }
        }
        out.finish()?;
        Ok(())
    }

    /// Makes a file of a land that never has to be in memory as a whole. `fill` is asked for the
    /// tiles of the finest level, several at a time, each with the points around it. It gets the
    /// column and row of a point, which is clamped to the land.
    pub fn build(
        path: &Path,
        tiles: usize,
        layers: usize,
        fill: impl Fn(usize, usize, &mut PointOf<'_>) + Sync,
    ) -> Result<Self, String> {
        let last = tiles * TILE;
        Self::build_tiles(path, tiles, layers, |id| {
            let mut tile = LandTile {
                shares: vec![0; POINTS * layers],
                holes: vec![0; POINTS],
                ..LandTile::flat()
            };
            for i in 0..POINTS {
                let mut hole = false;
                let mut to = PointOf {
                    height: &mut tile.heights[i],
                    shares: &mut tile.shares[i * layers..(i + 1) * layers],
                    hole: &mut hole,
                };
                if let Some(first) = to.shares.first_mut() {
                    *first = 255;
                }
                let [column, row] = point_of(id, i).map(|at| at.min(last));
                fill(column, row, &mut to);
                let height = *to.height;
                if !height.is_finite() {
                    return Err("a height of the land is not a number".to_owned());
                }
                if layers > 0 && to.shares.iter().map(|s| u32::from(*s)).sum::<u32>() != 255 {
                    return Err("the shares of a point of the land must add up to 255".to_owned());
                }
                tile.heights[i] = rounded(height);
                tile.holes[i] = if hole { 255 } else { 0 };
            }
            Ok(tile)
        })
    }

    /// The same land with other heights, in a file of its own. `height` gets the column and row of a
    /// point. Like [`Self::build`], this does not need all of it in memory.
    pub fn with_heights(
        &self,
        path: &Path,
        height: impl Fn(usize, usize) -> f32 + Sync,
    ) -> Result<Self, String> {
        let last = self.cells();
        Self::build_tiles(path, self.tiles, self.layers, |id| {
            let mut tile = LandTile::clone(&*self.tile(id)?);
            for (i, to) in tile.heights.iter_mut().enumerate() {
                let [column, row] = point_of(id, i).map(|at| at.min(last));
                let height = height(column, row);
                if !height.is_finite() {
                    return Err("a height of the land is not a number".to_owned());
                }
                *to = rounded(height);
            }
            Ok(tile)
        })
    }

    /// `first` makes the tiles of the finest level.
    fn build_tiles(
        path: &Path,
        tiles: usize,
        layers: usize,
        first: impl Fn(TileId) -> Result<LandTile, String> + Sync,
    ) -> Result<Self, String> {
        check_size(tiles, layers)?;
        let last = tiles * TILE;
        let make = |id: TileId, before: Option<&Self>| -> Result<LandTile, String> {
            let Some(before) = before else {
                return first(id);
            };
            let point = |tile: usize, i: usize| (tile * TILE + i).saturating_sub(1);
            let end = last >> id.level;
            let ends = |tile: usize| [point(tile, 0).min(end), point(tile, TILE + 2).min(end)];
            let block = before.coarser(id.level, ends(id.column), ends(id.row))?;
            Ok(block.tile(id, end, layers))
        };

        let file = File::create(path).map_err(shown)?;
        let mut out = Writer::new(BufWriter::new(file), tiles, layers)?;
        for level in 0..levels(tiles) {
            // What is there so far, to make the next level from.
            let before = match level {
                0 => None,
                _ => {
                    out.out.flush().map_err(shown)?;
                    let mut file = LandFile::new(File::open(path).map_err(shown)?, tiles, layers);
                    file.index.clone_from(&out.index);
                    Some(Self {
                        tiles,
                        layers,
                        file: Some(Arc::new(file)),
                        changed: Arc::default(),
                        roads: None,
                    })
                }
            };
            let side = tiles_at(tiles, level);
            let ids: Vec<TileId> = (0..side * side)
                .map(|i| TileId {
                    level,
                    column: i % side,
                    row: i / side,
                })
                .collect();
            // Only so many at once, so that they need not all be in memory.
            for ids in ids.chunks(64) {
                let done = threads::each(ids.len(), |i| {
                    let made = || {
                        let tile = make(ids[i], before.as_ref())?;
                        Ok((encode(&tile, layers), tile.span(), is_painted(&tile)))
                    };
                    let broken = |_| Err("a tile could not be made".to_owned());
                    catch_unwind(AssertUnwindSafe(made)).unwrap_or_else(broken)
                });
                for tile in done {
                    let (bytes, span, painted) = tile?;
                    out.put(&bytes, span, painted)?;
                }
            }
        }
        out.finish()?;
        Self::open(path)
    }
}

/// One point that [`Land::build`] asks for.
pub struct PointOf<'a> {
    pub height: &'a mut f32,
    /// The first layer has all of it at the start.
    pub shares: &'a mut [u8],
    pub hole: &'a mut bool,
}

/// Column and row in the finest level of a value in the list of a tile there. Beyond the last edge
/// they go on.
fn point_of(id: TileId, i: usize) -> [usize; 2] {
    let point = |tile: usize, i: usize| (tile * TILE + i).saturating_sub(1);
    [
        point(id.column, i % TILE_POINTS),
        point(id.row, i / TILE_POINTS),
    ]
}

/// The height on one of the two triangles of a cell, from its corners at (0, 0), (1, 0), (0, 1)
/// and (1, 1).
pub(crate) fn on_cell([a, b, c, d]: [f64; 4], [x, z]: [f64; 2]) -> f64 {
    if x + z <= 1.0 {
        a + (b - a) * x + (c - a) * z
    } else {
        d + (c - d) * (1.0 - x) + (b - d) * (1.0 - z)
    }
}

fn rounded(height: f32) -> f32 {
    let most = MAX_LAND_HEIGHT;
    (height.clamp(-most, most) / HEIGHT_STEP).round() * HEIGHT_STEP
}

fn shown(error: io::Error) -> String {
    error.to_string()
}

fn is_painted(tile: &LandTile) -> bool {
    !tile.shares.is_empty()
}

/// Points of one level.
struct Block {
    columns: [usize; 2],
    rows: [usize; 2],
    heights: Vec<f32>,
    shares: Vec<u8>,
    holes: Vec<u8>,
}

impl Block {
    const fn wide(&self) -> usize {
        self.columns[1] + 1 - self.columns[0]
    }

    fn at(&self, column: usize, row: usize) -> usize {
        (row - self.rows[0]) * self.wide() + column - self.columns[0]
    }

    /// A tile of which this has all points.
    fn tile(&self, id: TileId, last: usize, layers: usize) -> LandTile {
        let mut tile = LandTile::flat();
        tile.shares = vec![0; POINTS * layers];
        tile.holes = vec![0; POINTS];
        let point = |tile: usize, i: usize| (tile * TILE + i).saturating_sub(1).min(last);
        for i in 0..POINTS {
            let (x, z) = (i % TILE_POINTS, i / TILE_POINTS);
            let from = self.at(point(id.column, x), point(id.row, z));
            tile.heights[i] = self.heights[from];
            tile.holes[i] = self.holes[from];
            tile.shares[i * layers..(i + 1) * layers]
                .copy_from_slice(&self.shares[from * layers..(from + 1) * layers]);
        }
        tile
    }
}

/// Every second point. Heights are taken as they are, shares are blended with the points around
/// them, and holes are the average of the four cells that become one.
fn shrink(
    fine: &Block,
    last: usize,
    layers: usize,
    columns: [usize; 2],
    rows: [usize; 2],
) -> Block {
    let count = (columns[1] + 1 - columns[0]) * (rows[1] + 1 - rows[0]);
    let mut out = Block {
        columns,
        rows,
        heights: Vec::with_capacity(count),
        shares: Vec::with_capacity(count * layers),
        holes: Vec::with_capacity(count),
    };
    let near = |v: usize| [v.saturating_sub(1), v.min(last), (v + 1).min(last)];
    for row in rows[0]..=rows[1] {
        for column in columns[0]..=columns[1] {
            let (x, z) = (near(column * 2), near(row * 2));
            out.heights.push(fine.heights[fine.at(x[1], z[1])]);
            let cells = [(x[1], z[1]), (x[2], z[1]), (x[1], z[2]), (x[2], z[2])];
            let missing = cells.map(|(x, z)| u32::from(fine.holes[fine.at(x, z)]));
            out.holes.push((missing.iter().sum::<u32>() / 4) as u8);
            let mut sums = [0_u32; MAX_LAYERS];
            for (z, down) in z.into_iter().zip([1, 2, 1]) {
                for (x, across) in x.into_iter().zip([1, 2, 1]) {
                    let from = fine.at(x, z) * layers;
                    for (sum, share) in sums.iter_mut().zip(&fine.shares[from..from + layers]) {
                        *sum += down * across * u32::from(*share);
                    }
                }
            }
            out.shares.extend(whole_shares(&sums[..layers]));
        }
    }
    out
}

/// Sixteenths of shares, rounded so that they add up to 255 again.
fn whole_shares(sums: &[u32]) -> impl Iterator<Item = u8> {
    let mut out = [0_u8; MAX_LAYERS];
    let mut left = 255_u32;
    for (to, sum) in out.iter_mut().zip(sums) {
        *to = (sum / 16) as u8;
        left = left.saturating_sub(sum / 16);
    }
    // At most one for each layer. Those that lost most by rounding get it.
    for _ in 0..left.min(sums.len() as u32) {
        let lost = |i: usize| (sums[i] / 16 == u32::from(out[i])).then_some(sums[i] % 16);
        let most = (0..sums.len()).max_by_key(|&i| (lost(i), std::cmp::Reverse(i)));
        if let Some(i) = most {
            out[i] = out[i].saturating_add(1);
        }
    }
    out.into_iter().take(sums.len())
}

// ---------------------------------------------------------------- the file
//
// A header of 32 bytes: the name of the format, the tiles along a side, the layers, where the index
// begins, and eight bytes for later. Then the tiles, each packed by itself, and at the end the
// index: for every tile, level by level and row by row, where it is (8 bytes), how long (4, with
// the highest bit for whether it is painted) and its lowest and highest point (4 each).

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    bytes: u32,
    painted: bool,
    span: [f32; 2],
}

const PAINTED: u32 = 1 << 31;

/// Decoded tiles, those used last at the end.
type Kept = Vec<(TileId, Arc<LandTile>)>;

struct LandFile {
    tiles: usize,
    layers: usize,
    index: Vec<Entry>,
    /// Where each level begins in the index.
    starts: Vec<usize>,
    file: Mutex<File>,
    kept: Mutex<Kept>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LandFile {
    fn new(file: File, tiles: usize, layers: usize) -> Self {
        let mut starts = vec![0];
        for level in 0..levels(tiles) {
            starts.push(starts[level] + tiles_at(tiles, level).pow(2));
        }
        Self {
            tiles,
            layers,
            index: Vec::new(),
            starts,
            file: Mutex::new(file),
            kept: Mutex::default(),
        }
    }

    fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(shown)?;
        let end = file.metadata().map_err(shown)?.len();
        let mut header = [0; HEADER_BYTES as usize];
        (file.read_exact(&mut header)).map_err(|_| "it is no land file".to_owned())?;
        if header[..8] != MAGIC {
            return Err("it is no land file, or one of another version".to_owned());
        }
        let number = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| header[at + i]));
        let (tiles, layers) = (number(8) as usize, number(12) as usize);
        check_size(tiles, layers)?;
        let start = u64::from_le_bytes(std::array::from_fn(|i| header[16 + i]));
        let mut out = Self::new(file, tiles, layers);
        let count = out.starts[out.starts.len() - 1];
        let long = (count * ENTRY_BYTES) as u64;
        let damaged = || "the land file is damaged".to_owned();
        if start < HEADER_BYTES || start.checked_add(long) != Some(end) {
            return Err(damaged());
        }
        let mut index = vec![0; count * ENTRY_BYTES];
        {
            let mut file = locked(&out.file);
            file.seek(SeekFrom::Start(start)).map_err(shown)?;
            file.read_exact(&mut index).map_err(shown)?;
        }
        for entry in index.as_chunks::<ENTRY_BYTES>().0 {
            let four = |at: usize| std::array::from_fn(|i| entry[at + i]);
            let bytes = u32::from_le_bytes(four(8));
            let entry = Entry {
                offset: u64::from_le_bytes(std::array::from_fn(|i| entry[i])),
                bytes: bytes & !PAINTED,
                painted: bytes & PAINTED != 0,
                span: [four(12), four(16)].map(f32::from_le_bytes),
            };
            let inside = entry.offset >= HEADER_BYTES
                && (entry.offset.checked_add(entry.bytes.into())).is_some_and(|e| e <= start);
            let [low, high] = entry.span;
            if !inside || !(low >= -MAX_LAND_HEIGHT && low <= high && high <= MAX_LAND_HEIGHT) {
                return Err(damaged());
            }
            out.index.push(entry);
        }
        Ok(out)
    }

    fn entry(&self, id: TileId) -> Option<&Entry> {
        let side = tiles_at(self.tiles, id.level);
        let start = self.starts.get(id.level)?;
        (id.column.max(id.row) < side)
            .then(|| self.index.get(start + id.row * side + id.column))
            .flatten()
    }

    fn is_painted(&self, id: TileId) -> bool {
        self.entry(id).is_some_and(|entry| entry.painted)
    }

    /// A tile as it is in the file.
    fn raw(&self, id: TileId) -> Result<(Vec<u8>, Entry), String> {
        let entry = *(self.entry(id)).ok_or_else(|| format!("the land has no tile {id:?}"))?;
        let mut bytes = vec![0; entry.bytes as usize];
        let mut file = locked(&self.file);
        file.seek(SeekFrom::Start(entry.offset)).map_err(shown)?;
        file.read_exact(&mut bytes).map_err(shown)?;
        Ok((bytes, entry))
    }

    fn tile(&self, id: TileId) -> Result<Arc<LandTile>, String> {
        {
            let mut kept = locked(&self.kept);
            if let Some(at) = kept.iter().position(|(known, _)| *known == id) {
                let found = kept.remove(at);
                kept.push(found.clone());
                return Ok(found.1);
            }
        }
        let (bytes, _) = self.raw(id)?;
        let tile = decode(&bytes, self.layers)
            .ok_or_else(|| format!("the land file is damaged at {id:?}"))?;
        let tile = Arc::new(tile);
        let mut kept = locked(&self.kept);
        if kept.len() >= KEPT_TILES {
            kept.remove(0);
        }
        kept.push((id, tile.clone()));
        Ok(tile)
    }
}

struct Writer<W: Write + Seek> {
    out: W,
    at: u64,
    index: Vec<Entry>,
}

impl<W: Write + Seek> Writer<W> {
    fn new(mut out: W, tiles: usize, layers: usize) -> Result<Self, String> {
        let mut header = MAGIC.to_vec();
        header.extend((tiles as u32).to_le_bytes());
        header.extend((layers as u32).to_le_bytes());
        header.resize(HEADER_BYTES as usize, 0);
        out.write_all(&header).map_err(shown)?;
        Ok(Self {
            out,
            at: HEADER_BYTES,
            index: Vec::new(),
        })
    }

    fn put(&mut self, bytes: &[u8], span: [f32; 2], painted: bool) -> Result<(), String> {
        self.out.write_all(bytes).map_err(shown)?;
        self.index.push(Entry {
            offset: self.at,
            bytes: bytes.len() as u32,
            painted,
            span,
        });
        self.at += bytes.len() as u64;
        Ok(())
    }

    fn tile(&mut self, tile: &LandTile) -> Result<(), String> {
        // The first layer everywhere is the same as nothing.
        let layers = tile.shares.len() / POINTS;
        let painted = |tile: &LandTile| {
            let mut points = tile.shares.chunks_exact(layers.max(1));
            points.any(|point| point[0] != 255)
        };
        self.put(&encode(tile, layers), tile.span(), painted(tile))
    }

    fn finish(mut self) -> Result<(), String> {
        for entry in &self.index {
            let painted = if entry.painted { PAINTED } else { 0 };
            let mut bytes = entry.offset.to_le_bytes().to_vec();
            bytes.extend((entry.bytes | painted).to_le_bytes());
            bytes.extend(entry.span.iter().flat_map(|h| h.to_le_bytes()));
            self.out.write_all(&bytes).map_err(shown)?;
        }
        self.out.seek(SeekFrom::Start(16)).map_err(shown)?;
        self.out.write_all(&self.at.to_le_bytes()).map_err(shown)?;
        self.out.flush().map_err(shown)
    }
}

/// Packs a tile. Heights are kept as what they differ from the plane through three neighbours,
/// byte by byte apart, because the upper bytes are nearly always zero.
fn encode(tile: &LandTile, layers: usize) -> Vec<u8> {
    let steps: Vec<i32> = (tile.heights.iter())
        .map(|h| (h / HEIGHT_STEP).round() as i32)
        .collect();
    let rests: Vec<u32> = (0..POINTS)
        .map(|i| {
            let rest = steps[i].wrapping_sub(expected(&steps, i));
            // Small numbers of either sign become small ones without.
            (rest.wrapping_shl(1) ^ (rest >> 31)) as u32
        })
        .collect();
    let most = rests.iter().copied().max().unwrap_or(0);
    let planes = (4 - most.leading_zeros() / 8).max(1) as usize;
    let mut raw = vec![planes as u8];
    // Which layers there are at all.
    let used = |layer: &usize| {
        let mut shares = tile.shares.iter().skip(*layer).step_by(layers.max(1));
        shares.any(|share| *share != 0)
    };
    let used: Vec<usize> = (0..layers)
        .filter(|layer| !tile.shares.is_empty() && used(layer))
        .collect();
    let plain = used.is_empty() || used == [0];
    raw.push(if plain {
        0
    } else {
        used.iter().fold(0, |mask, layer| mask | 1 << layer)
    });
    let holed = tile.holes.iter().any(|share| *share != 0);
    raw.push(u8::from(holed));
    for plane in 0..planes {
        raw.extend(rests.iter().map(|rest| (rest >> (plane * 8)) as u8));
    }
    if !plain {
        // The last one is what is left of the others.
        for layer in &used[..used.len() - 1] {
            let mut last = 0;
            for share in tile.shares.iter().skip(*layer).step_by(layers) {
                raw.push(share.wrapping_sub(last));
                last = *share;
            }
        }
    }
    if holed {
        raw.extend(&tile.holes);
    }
    lz4_flex::block::compress_prepend_size(&raw)
}

/// What a height would be if the ground went on like before.
fn expected(steps: &[i32], i: usize) -> i32 {
    let (x, z) = (i % TILE_POINTS, i / TILE_POINTS);
    match (x, z) {
        (0, 0) => 0,
        (_, 0) => steps[i - 1],
        (0, _) => steps[i - TILE_POINTS],
        _ => (steps[i - 1].wrapping_add(steps[i - TILE_POINTS]))
            .wrapping_sub(steps[i - TILE_POINTS - 1]),
    }
}

/// The opposite of [`encode`]. `None` if the bytes make no sense.
fn decode(bytes: &[u8], layers: usize) -> Option<LandTile> {
    let size = u32::from_le_bytes(*bytes.first_chunk()?) as usize;
    if size > 3 + POINTS * (4 + MAX_LAYERS) {
        return None;
    }
    let raw = lz4_flex::block::decompress_size_prepended(bytes).ok()?;
    let ([planes, mask, holed], mut rest) = raw.split_first_chunk::<3>()?;
    let mut take = |count: usize| {
        let (part, after) = rest.split_at_checked(count)?;
        rest = after;
        Some(part)
    };
    let planes = usize::from(*planes);
    if !(1..=4).contains(&planes) || *holed > 1 || u32::from(*mask) >> layers != 0 {
        return None;
    }
    let packed = take(planes * POINTS)?;
    let mut steps = vec![0_i32; POINTS];
    for i in 0..POINTS {
        let bits = (0..planes).fold(0, |bits, p| {
            bits | u32::from(packed[p * POINTS + i]) << (p * 8)
        });
        let step = (bits >> 1) as i32 ^ -((bits & 1) as i32);
        steps[i] = expected(&steps, i).wrapping_add(step);
    }
    let heights: Vec<f32> = steps
        .iter()
        .map(|step| *step as f32 * HEIGHT_STEP)
        .collect();
    if heights.iter().any(|h| h.abs() > MAX_LAND_HEIGHT) {
        return None;
    }
    let mut shares = Vec::new();
    if *mask != 0 {
        shares = vec![0_u8; POINTS * layers];
        let used: Vec<usize> = (0..layers).filter(|layer| mask >> layer & 1 == 1).collect();
        let (last, others) = used.split_last()?;
        for layer in others {
            let mut now = 0_u8;
            for (to, by) in (shares.iter_mut().skip(*layer).step_by(layers)).zip(take(POINTS)?) {
                now = now.wrapping_add(*by);
                *to = now;
            }
        }
        for point in shares.chunks_exact_mut(layers) {
            let sum: u32 = point.iter().map(|share| u32::from(*share)).sum();
            point[*last] = u8::try_from(255_u32.checked_sub(sum)?).ok()?;
        }
    }
    let holes = if *holed == 1 {
        take(POINTS)?.to_vec()
    } else {
        Vec::new()
    };
    rest.is_empty().then_some(LandTile {
        heights,
        shares,
        holes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that is gone after the test.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = format!("forge-land-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn file(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn hill(x: usize, z: usize) -> f32 {
        let (x, z) = (x as f32, z as f32);
        rounded(40.0 * (x / 90.0).sin() * (z / 70.0).cos() + 0.7 * (x * 0.9).sin() + 0.01 * z)
    }

    fn mixed(x: usize, z: usize) -> [u8; 3] {
        let a = ((x * 3 + z) % 256) as u8;
        let b = ((255 - u32::from(a)) * (z as u32 % 5) / 4) as u8;
        [a, b, 255 - a - b]
    }

    fn is_missing(x: usize, z: usize) -> bool {
        (300..305).contains(&x) && (120..135).contains(&z)
    }

    fn fill(x: usize, z: usize, to: &mut PointOf<'_>) {
        *to.height = hill(x, z);
        if x > 200 {
            to.shares.copy_from_slice(&mixed(x, z));
        }
        *to.hole = is_missing(x, z);
    }

    #[test]
    fn a_file_gives_back_what_was_put_in_at_every_level() {
        let folder = Folder::new("build");
        // Eleven tiles, so that the second level ends in the middle of one.
        let land = Land::build(&folder.file("a.land"), 11, 3, fill).unwrap();
        assert_eq!((land.levels(), land.cells()), (2, 1408));
        let whole = 0..=1408;
        let all = land.patch(Rect {
            columns: whole.clone(),
            rows: 100..=400,
        });
        let all = all.unwrap();
        for (i, height) in all.heights.iter().enumerate() {
            let (x, z) = (i % 1409, 100 + i / 1409);
            assert_eq!(*height, hill(x, z), "{x} {z}");
            assert_eq!(all.holes[i], is_missing(x, z), "{x} {z}");
            let want = if x > 200 { mixed(x, z) } else { [255, 0, 0] };
            assert_eq!(all.shares[i * 3..][..3], want, "{x} {z}");
        }
        for id in land.all_tiles() {
            let tile = land.tile(id).unwrap();
            let span = tile.span();
            assert_eq!(land.span(id), span);
            assert!(span[0] < span[1]);
            let step = 1 << id.level;
            for (i, height) in tile.heights.iter().enumerate() {
                let point = |tile: usize, i: usize| {
                    ((tile * TILE + i).saturating_sub(1) * step).min(land.cells())
                };
                let x = point(id.column, i % TILE_POINTS);
                let z = point(id.row, i / TILE_POINTS);
                assert_eq!(*height, hill(x, z), "{id:?} {x} {z}");
            }
            for point in tile.shares.chunks(3) {
                assert_eq!(point.iter().map(|s| u32::from(*s)).sum::<u32>(), 255);
            }
        }
        // Halfway along the diagonal, and on both sides of it.
        let [a, b, c, d] = [(7, 9), (8, 9), (7, 10), (8, 10)].map(|(x, z)| f64::from(hill(x, z)));
        let near = |at: [f64; 2], want: f64| {
            let got = land.height(at).unwrap();
            assert!((got - want).abs() < 1e-6, "{at:?}: {got} for {want}");
        };
        near([7.5, 9.5], 0.5 * (b + c));
        near([7.25, 9.25], a + 0.25 * (b - a) + 0.25 * (c - a));
        near([7.75, 9.75], d + 0.25 * (b - d) + 0.25 * (c - d));
        near([-5.0, 0.0], f64::from(hill(0, 0)));
        near([9999.0, 9999.0], f64::from(hill(1408, 1408)));
    }

    #[test]
    fn changes_reach_every_level_and_the_file() {
        let folder = Folder::new("change");
        let land = Land::build(&folder.file("a.land"), 20, 2, |x, z, to| {
            *to.height = hill(x, z);
        });
        let before = land.unwrap();
        let mut land = before.clone();
        assert!(!land.is_changed() && land == before);
        // Across the borders of four tiles, up to one edge of the land, and a corner.
        let rects = [
            (250..=262, 125..=130),
            (900..=905, 0..=3),
            (2560..=2560, 2560..=2560),
        ];
        for (columns, rows) in rects.clone() {
            let mut patch = land.patch(Rect { columns, rows }).unwrap();
            for (i, height) in patch.heights.iter_mut().enumerate() {
                *height += 5.0 + i as f32;
            }
            patch
                .shares
                .chunks_mut(2)
                .for_each(|s| s.copy_from_slice(&[55, 200]));
            patch.holes.fill(true);
            let done = land.put(&patch).unwrap();
            assert!(done.iter().any(|id| id.level == 1), "{done:?}");
        }
        assert!(land != before);
        let different = land.differences(&before);
        assert!(different.len() > 6 && different.len() < 20, "{different:?}");

        // The same land made at once is the same in every tile, points around it included.
        let moved = |x: usize, z: usize| {
            rects.iter().find_map(|(columns, rows)| {
                let wide = columns.end() + 1 - columns.start();
                (columns.contains(&x) && rows.contains(&z))
                    .then(|| 5.0 + ((z - rows.start()) * wide + x - columns.start()) as f32)
            })
        };
        let at_once = Land::build(&folder.file("b.land"), 20, 2, |x, z, to| {
            *to.height = hill(x, z);
            if let Some(more) = moved(x, z) {
                *to.height += more;
                to.shares.copy_from_slice(&[55, 200]);
                *to.hole = true;
            }
        })
        .unwrap();
        land.save(&folder.file("c.land")).unwrap();
        let again = Land::open(&folder.file("c.land")).unwrap();
        for id in land.all_tiles() {
            let want = at_once.tile(id).unwrap();
            assert_eq!(land.tile(id).unwrap().heights, want.heights, "{id:?}");
            assert_eq!(land.span(id), at_once.span(id), "{id:?}");
            assert_eq!(again.span(id), at_once.span(id), "{id:?}");
            let got = again.tile(id).unwrap();
            assert_eq!(got.heights, want.heights, "{id:?}");
            assert_eq!(got.shares, want.shares, "{id:?}");
            assert_eq!(got.holes, want.holes, "{id:?}");
        }
        // The old state is as it was.
        assert_eq!(
            before.height([256.0, 128.0]).unwrap(),
            f64::from(hill(256, 128))
        );
    }

    #[test]
    fn another_program_is_told_what_differs() {
        let folder = Folder::new("told");
        let path = folder.file("told.land");
        let first = Land::build(&path, 3, 3, fill).unwrap();
        assert!(first.tell(Some(&first)).is_none());
        let dig = |land: &Land, at: usize, depth: f32| {
            let mut land = land.clone();
            let rect = Rect {
                columns: at..=at + 4,
                rows: 10..=14,
            };
            let mut patch = land.patch(rect).unwrap();
            patch.heights.iter_mut().for_each(|height| *height -= depth);
            land.put(&patch).unwrap();
            land
        };
        let same = |a: &Land, b: &Land| {
            assert_eq!((a.tiles(), a.layers()), (b.tiles(), b.layers()));
            for id in a.all_tiles() {
                assert_eq!(a.tile(id).unwrap(), b.tile(id).unwrap(), "{id:?}");
            }
        };
        let again = |told: Vec<u8>| Land::from_told(&told, || Land::open(&path)).unwrap();
        let second = dig(&first, 20, 1.0);
        let told = second.tell(Some(&first)).unwrap().unwrap();
        assert!(told.len() < 100_000, "{}", told.len());
        same(&again(told.clone()), &second);

        // It is saved, and undone after that: the file has a hole that the land has not.
        let part = folder.file("part.land");
        second.save(&part).unwrap();
        std::fs::rename(&part, &path).unwrap();
        same(&again(first.tell(Some(&second)).unwrap().unwrap()), &first);
        let third = dig(&first, 200, 2.0);
        same(&again(third.tell(Some(&second)).unwrap().unwrap()), &third);

        // Another file, or none, is told as a whole.
        same(&again(third.tell(None).unwrap().unwrap()), &third);

        for cut in [0, 1, 5, 6, 9, 30, told.len() - 1] {
            assert_eq!(
                Land::from_told(&told[..cut], || Land::open(&path)).is_ok(),
                cut == 6,
                "{cut}: only the head alone is a land without changes"
            );
        }
        let mut far = told;
        far[10] = 200;
        assert!(Land::from_told(&far, || Land::open(&path)).is_err());
    }

    #[test]
    fn layers_come_and_go() {
        let folder = Folder::new("layers");
        let mut land = Land::build(&folder.file("a.land"), 2, 3, fill).unwrap();
        land.change_layers(2, |old, new| {
            new.copy_from_slice(&[old[0], old[1] + old[2]]);
        })
        .unwrap();
        land.save(&folder.file("b.land")).unwrap();
        let land = Land::open(&folder.file("b.land")).unwrap();
        let point = |x: usize, z: usize| {
            let rect = Rect {
                columns: x..=x,
                rows: z..=z,
            };
            land.patch(rect).unwrap().shares
        };
        let [a, b, c] = mixed(210, 7);
        assert_eq!(point(210, 7), [a, b + c]);
        assert_eq!(point(20, 7), [255, 0]);
        assert_eq!(land.height([20.0, 7.0]).unwrap(), f64::from(hill(20, 7)));
    }

    #[test]
    fn damaged_files_are_refused() {
        let folder = Folder::new("damaged");
        let path = folder.file("a.land");
        Land::build(&path, 2, 3, fill).unwrap();
        let good = std::fs::read(&path).unwrap();
        for length in [0, 7, 31, 40, good.len() - 1] {
            std::fs::write(&path, &good[..length]).unwrap();
            assert!(Land::open(&path).is_err(), "{length}");
        }
        for (at, byte) in [(0, 0), (8, 0), (9, 9), (12, 9), (16, 1), (23, 255)] {
            let mut bad = good.clone();
            bad[at] = byte;
            std::fs::write(&path, &bad).unwrap();
            assert!(Land::open(&path).is_err(), "byte {at}");
        }
        // Whatever is wrong within a tile, reading it ends with an answer.
        let mut refused = 0;
        for at in (32..4000).step_by(37) {
            let mut bad = good.clone();
            bad[at] ^= 0x5a;
            std::fs::write(&path, &bad).unwrap();
            let land = Land::open(&path).unwrap();
            let id = TileId {
                level: 0,
                column: 0,
                row: 0,
            };
            refused += usize::from(land.tile(id).is_err());
        }
        assert!(refused > 0);
        assert!(Land::flat(0, 0).is_err() && Land::flat(257, 0).is_err());
        assert!(Land::flat(1, 9).is_err());
    }

    #[test]
    fn rounding_keeps_shares_whole() {
        for sums in [
            [1360_u32, 1360, 1360],
            [4080, 0, 0],
            [4079, 1, 0],
            [15, 15, 4050],
        ] {
            let shares: Vec<u8> = whole_shares(&sums).collect();
            let sum: u32 = shares.iter().map(|s| u32::from(*s)).sum();
            assert_eq!(sum, 255, "{sums:?} {shares:?}");
        }
    }
}
