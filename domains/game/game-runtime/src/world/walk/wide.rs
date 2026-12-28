//! Large ground among the surfaces. Every tile of it that is there to stand on is cut into pieces
//! beside the game, which go into the surfaces a few at a time, and go away with the tile.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use foundation::vec::Vec3;
use live_link::land::{Land, LandTile, TILE, TILE_POINTS, TileId};
use navigation::{Geometry, Sorter};

use super::super::crew::Task;
use super::super::plants::Area;
use super::super::solid::Key;
use super::{Laid, sort};

/// Pieces along a side of a tile. Sorting a piece into the surfaces is work of the game's own
/// thread, so none is large.
const PIECES: usize = 4;
/// Cells along a side of a piece.
const CELLS: usize = TILE / PIECES;

/// Column and row of a piece on the whole ground.
pub type Piece = [i32; 2];

/// Where the points of large ground are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Raster {
    /// Metres along a side of the ground.
    size: f32,
    /// Tiles along a side.
    tiles: usize,
}

impl Raster {
    pub fn new(land: &Land, size: f32) -> Self {
        let tiles = land.tiles();
        Self { size, tiles }
    }

    /// Metres along a side of a cell.
    fn cell(self) -> f32 {
        self.size / (self.tiles * TILE) as f32
    }

    /// Where a line of points is, counted from the low edge of the ground.
    fn line(self, point: usize) -> f32 {
        point as f32 * self.cell() - self.size * 0.5
    }

    /// The tile that a place is on, unless it is beside the ground.
    pub fn tile_at(self, at: Vec3) -> Option<Key> {
        let side = self.size / self.tiles as f32;
        let [x, z] = [at.x, at.z].map(|v| ((v + self.size * 0.5) / side).floor());
        let on = |v: f32| v >= 0.0 && v < self.tiles as f32;
        (on(x) && on(z)).then_some([x as u32, z as u32])
    }

    /// The pieces that come within `reach` metres of a place.
    pub fn pieces_around(self, at: Vec3, reach: f32) -> Vec<Piece> {
        let side = self.cell() * CELLS as f32;
        let count = (self.tiles * PIECES) as f32;
        let [columns, rows] = [at.x, at.z].map(|v| {
            let end = |v: f32| ((v + self.size * 0.5) / side).clamp(0.0, count);
            end(v - reach).floor() as i32..end(v + reach).ceil() as i32
        });
        let all = rows.flat_map(|row| columns.clone().map(move |column| [column, row]));
        let away = |piece: Piece| {
            let middle = piece.map(|n| (n as f32 + 0.5) * side - self.size * 0.5);
            let out = |v: f32| (v.abs() - side * 0.5).max(0.0);
            out(at.x - middle[0]).hypot(out(at.z - middle[1]))
        };
        all.filter(|&piece| away(piece) <= reach).collect()
    }

    /// The pieces that reach into the rectangle from `low` to `high`, x first, then z.
    pub fn pieces_over(self, low: [f32; 2], high: [f32; 2]) -> impl Iterator<Item = Piece> {
        let side = self.cell() * CELLS as f32;
        let count = (self.tiles * PIECES) as f32;
        let end = |v: f32| ((v + self.size * 0.5) / side).clamp(0.0, count);
        let [columns, rows] =
            [0, 1].map(|axis| end(low[axis]).floor() as i32..end(high[axis]).ceil() as i32);
        rows.flat_map(move |row| columns.clone().map(move |column| [column, row]))
    }

    /// The tile that a piece belongs to.
    pub fn tile_of(self, [column, row]: Piece) -> TileId {
        TileId {
            level: 0,
            column: column as usize / PIECES,
            row: row as usize / PIECES,
        }
    }

    /// The triangles of a piece, without the cells that are missing. Pieces share the points
    /// between them.
    pub fn cut(self, tile: &LandTile, [column, row]: Piece) -> Geometry {
        let first = [column, row].map(|n| n as usize * CELLS);
        let within = first.map(|n| n % TILE);
        let mut geometry = Geometry::default();
        geometry.vertices.reserve((CELLS + 1) * (CELLS + 1));
        for z in 0..=CELLS {
            // The first points of a tile's list are those around it.
            let line = (within[1] + z + 1) * TILE_POINTS + within[0] + 1;
            for (x, height) in tile.heights[line..=line + CELLS].iter().enumerate() {
                let at = Vec3::new(self.line(first[0] + x), *height, self.line(first[1] + z));
                geometry.vertices.push(at);
            }
        }
        geometry.triangles.reserve(2 * CELLS * CELLS);
        let wide = CELLS as u32 + 1;
        for z in 0..CELLS {
            for x in 0..CELLS {
                if tile.is_hole(within[0] + x, within[1] + z) {
                    continue;
                }
                let a = z as u32 * wide + x as u32;
                let [b, c, d] = [a + wide, a + wide + 1, a + 1];
                geometry.triangles.extend([[a, b, d], [b, c, d]]);
            }
        }
        geometry
    }

    /// Where a piece is.
    pub fn area(self, piece: Piece) -> Area {
        let [x, z] = piece.map(|n| {
            [n, n + 1].map(|n| {
                let cells = (self.tiles * TILE) as f64;
                (f64::from(n) * CELLS as f64 / cells - 0.5) * f64::from(self.size)
            })
        });
        Area { x, z }
    }

    /// Height of a tile's ground at a place on it.
    fn height(self, tile: &LandTile, [column, row]: Key, at: Vec3) -> f32 {
        let along = |v: f32, tile: u32| {
            let v = (v + self.size * 0.5) / self.cell() - (tile as usize * TILE) as f32;
            let cell = v.floor().clamp(0.0, (TILE - 1) as f32);
            (cell as usize, (v - cell).clamp(0.0, 1.0))
        };
        let ((x, u), (z, v)) = (along(at.x, column), along(at.z, row));
        let point = |x: usize, z: usize| tile.heights[(z + 1) * TILE_POINTS + x + 1];
        let (b, d) = (point(x, z + 1), point(x + 1, z));
        if u + v <= 1.0 {
            let a = point(x, z);
            a + (d - a) * u + (b - a) * v
        } else {
            let c = point(x + 1, z + 1);
            c + (b - c) * (1.0 - u) + (d - c) * (1.0 - v)
        }
    }
}

/// The ground of a tile, ready to go into the surfaces.
#[derive(Debug)]
pub struct Cut {
    tile: Arc<LandTile>,
    pieces: VecDeque<(Piece, Laid)>,
}

/// All pieces of a tile.
fn pieces_of([column, row]: Key) -> impl Iterator<Item = Piece> {
    let first = [column, row].map(|n| n as i32 * PIECES as i32);
    let all = 0..PIECES as i32;
    all.clone()
        .flat_map(move |z| all.clone().map(move |x| [first[0] + x, first[1] + z]))
}

/// Reads a tile, cuts it and sorts the pieces for all surfaces, on any thread.
fn cut(land: &Land, raster: Raster, key: Key, sorters: &[Sorter]) -> Result<Cut, String> {
    let [column, row] = key.map(|n| n as usize);
    let level = 0;
    let tile = land.tile(TileId { level, column, row })?;
    let mut pieces = VecDeque::new();
    for piece in pieces_of(key) {
        let geometry = raster.cut(&tile, piece);
        if !geometry.triangles.is_empty() {
            pieces.push_back((piece, sort(sorters, geometry)?));
        }
    }
    Ok(Cut { pieces, tile })
}

/// What to do next about large ground.
#[derive(Debug, Default, PartialEq)]
pub struct Next {
    pub gone: Vec<Piece>,
    pub new: Vec<(Piece, Laid)>,
    pub problem: Option<String>,
}

/// The large ground of a level that is played.
pub struct Wide {
    land: Land,
    raster: Raster,
    /// The tiles that are in the surfaces. `None` for one that cannot be read.
    there: BTreeMap<Key, Option<Arc<LandTile>>>,
    cutting: Option<(Key, Task<Result<Cut, String>>)>,
    /// Goes in now.
    going: Option<(Key, Cut)>,
}

impl Wide {
    pub fn new(land: Land, size: f32) -> Self {
        Self {
            raster: Raster::new(&land, size),
            land,
            there: BTreeMap::new(),
            cutting: None,
            going: None,
        }
    }

    pub fn raster(&self) -> Raster {
        self.raster
    }

    /// The pieces that are in the surfaces, or some of which may be.
    pub fn pieces(&self) -> impl Iterator<Item = Piece> {
        let going = self.going.iter().map(|(key, _)| key);
        self.there.keys().chain(going).copied().flat_map(pieces_of)
    }

    /// Whether the surfaces have the ground at a place, or there is none.
    pub fn holds(&self, at: Vec3) -> bool {
        let tile = self.raster.tile_at(at);
        tile.is_none_or(|key| self.there.contains_key(&key))
    }

    /// Height of the ground at a place whose tile is in the surfaces.
    pub fn height(&self, at: Vec3) -> Option<f32> {
        let key = self.raster.tile_at(at)?;
        let tile = self.there.get(&key)?.as_ref()?;
        Some(self.raster.height(tile, key, at))
    }

    /// Takes away one tile that is not in `solid` any more, and brings up to `most` pieces of
    /// those that are. `away` tells how urgent a tile is, and `run` cuts beside the game. Without
    /// it the game waits.
    pub fn follow(
        &mut self,
        solid: &BTreeSet<Key>,
        most: usize,
        away: impl Fn(Key) -> f32,
        sorters: &[Sorter],
        run: Option<&dyn Fn(Work) -> Task<Result<Cut, String>>>,
    ) -> Next {
        let mut next = Next::default();
        let gone = self.there.keys().find(|key| !solid.contains(*key));
        if let Some(gone) = gone.copied() {
            self.there.remove(&gone);
            next.gone.extend(pieces_of(gone));
        }
        if self.going.is_none() {
            let mut done = None;
            if let Some((key, task)) = self.cutting.take() {
                match task.poll() {
                    Some(cut) => done = Some((key, cut.and_then(|cut| cut))),
                    None => self.cutting = Some((key, task)),
                }
            } else {
                let missing = solid.iter().filter(|key| !self.there.contains_key(*key));
                let first = missing
                    .map(|&key| (away(key), key))
                    .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                if let Some((_, key)) = first {
                    let (land, raster) = (self.land.clone(), self.raster);
                    let sorters = sorters.to_vec();
                    let work = move || cut(&land, raster, key, &sorters);
                    match run {
                        Some(run) => self.cutting = Some((key, run(Box::new(work)))),
                        None => done = Some((key, work())),
                    }
                }
            }
            match done {
                Some((key, Ok(cut))) => self.going = Some((key, cut)),
                Some((key, Err(problem))) => {
                    self.there.insert(key, None);
                    next.problem = Some(problem);
                }
                None => {}
            }
        }
        if let Some((key, cut)) = &mut self.going {
            let count = cut.pieces.len().min(most);
            next.new.extend(cut.pieces.drain(..count));
            if cut.pieces.is_empty() {
                self.there.insert(*key, Some(cut.tile.clone()));
                self.going = None;
            }
        }
        next
    }
}

pub type Work = Box<dyn FnOnce() -> Result<Cut, String> + Send>;

#[cfg(test)]
mod tests {
    use live_link::land::Rect;

    use super::*;

    fn hilly() -> Land {
        let mut land = Land::flat(2, 0).unwrap();
        let mut patch = land
            .patch(Rect {
                columns: 0..=256,
                rows: 0..=256,
            })
            .unwrap();
        for (n, height) in patch.heights.iter_mut().enumerate() {
            let (x, z) = ((n % 257) as f32, (n / 257) as f32);
            *height = 0.25 * x + (z * 0.1).sin() * 4.0;
        }
        // The cell from column 130 and row 40 on.
        patch.holes[40 * 257 + 130] = true;
        land.put(&patch).unwrap();
        land
    }

    #[test]
    fn a_place_is_on_the_tile_and_the_pieces_around_it() {
        let raster = Raster::new(&hilly(), 512.0);
        assert_eq!(raster.tile_at(Vec3::new(-1.0, 9.0, 1.0)), Some([0, 1]));
        assert_eq!(raster.tile_at(Vec3::new(-256.0, 0.0, 255.9)), Some([0, 1]));
        assert_eq!(raster.tile_at(Vec3::new(0.0, 0.0, 256.0)), None);
        assert_eq!(raster.tile_at(Vec3::new(-256.1, 0.0, 0.0)), None);
        // Pieces of 64 metres.
        let around = |x, z, reach| raster.pieces_around(Vec3::new(x, 0.0, z), reach);
        assert_eq!(around(10.0, 20.0, 5.0), [[4, 4]]);
        assert_eq!(around(3.0, 20.0, 5.0), [[3, 4], [4, 4]]);
        // Only three of the four at this corner are near enough.
        assert_eq!(around(4.0, 4.0, 5.0), [[4, 3], [3, 4], [4, 4]]);
        assert_eq!(around(-250.0, -250.0, 9.0), [[0, 0]]);
        assert!(around(400.0, 0.0, 9.0).is_empty());
        let tile = raster.tile_of([5, 3]);
        assert_eq!((tile.level, tile.column, tile.row), (0, 1, 0));
    }

    #[test]
    fn the_pieces_of_a_tile_have_its_shape_and_its_holes() {
        let land = hilly();
        let raster = Raster::new(&land, 512.0);
        let tile = land.tile(raster.tile_of([4, 0])).unwrap();
        let mut triangles = 0;
        for piece in pieces_of([1, 0]) {
            let geometry = raster.cut(&tile, piece);
            triangles += geometry.triangles.len();
            for &at in &geometry.vertices {
                assert!((0.0..=256.0).contains(&at.x) && (-256.0..=0.0).contains(&at.z));
                let exact =
                    land.height([f64::from(at.x + 256.0) / 2.0, f64::from(at.z + 256.0) / 2.0]);
                assert!((f64::from(at.y) - exact.unwrap()).abs() < 1e-3, "{at:?}");
            }
            for triangle in &geometry.triangles {
                let [a, b, c] = triangle.map(|i| geometry.vertices[i as usize]);
                assert!((b - a).cross(c - a).y > 0.0, "it faces down");
            }
        }
        assert_eq!(triangles, 2 * TILE * TILE - 2);
        for (x, z) in [(0.0, -256.0), (100.3, -77.7), (255.0, -0.5), (31.0, -30.2)] {
            let at = Vec3::new(x, 0.0, z);
            let height = raster.height(&tile, [1, 0], at);
            let exact = land.height([f64::from(x + 256.0) / 2.0, f64::from(z + 256.0) / 2.0]);
            assert!((f64::from(height) - exact.unwrap()).abs() < 1e-3, "{at:?}");
        }
    }

    #[test]
    fn tiles_go_in_piece_by_piece_the_nearest_first_and_go_again() {
        let mut wide = Wide::new(hilly(), 512.0);
        let mut solid = BTreeSet::from([[0, 0], [1, 1]]);
        let here = Vec3::new(30.0, 0.0, 30.0);
        let away = |key: Key| if key == [1, 1] { 0.0 } else { 80.0 };
        let mut count = 0;
        while !wide.holds(here) {
            let next = wide.follow(&solid, 3, away, &[], None);
            assert!(!next.new.is_empty() && next.new.len() <= 3 && next.gone.is_empty());
            count += next.new.len();
        }
        assert_eq!(count, 16);
        assert!(!wide.holds(Vec3::new(-30.0, 0.0, -30.0)));
        assert!(wide.holds(Vec3::new(-300.0, 0.0, 0.0)), "beside the ground");
        assert!(wide.height(here).is_some());
        assert_eq!(wide.height(-here), None);
        solid.remove(&[1, 1]);
        let next = wide.follow(&solid, 16, away, &[], None);
        assert_eq!((next.gone.len(), next.new.len()), (16, 16));
        assert!(!wide.holds(here) && wide.holds(-here));
        assert_eq!(wide.follow(&solid, 16, away, &[], None), Next::default());
    }
}
