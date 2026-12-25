//! Works out where the plants of a level stand.
//!
//! Every kind has a grid of its own, as fine as its plants are apart, with at most one plant in
//! each square. All about a plant follows from the name of its kind and the number of its square,
//! so every computer has the same ones, any part of the ground can be worked out by itself, and
//! what grows in one place does not depend on another.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::rng::SplitMix64;
use foundation::vec::Vec3;
use game_physics::Post;
use gpu::scene::Region;
use live_link::land::{Land, LandTile, TILE, TILE_POINTS, TileId};
use live_link::level_document::{LayerMix, Plant, Terrain};

use super::floor::change;
use super::ground::Ground;

/// Column and row of a plant in the grid of its kind.
pub type Spot = [i32; 2];

/// One plant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grown {
    pub spot: Spot,
    /// Where it touches the ground.
    pub at: Vec3,
    pub size: f32,
    /// Part of a full turn around the axis up, 0 to 1.
    pub turn: f32,
    /// The way it grows.
    pub up: Vec3,
    /// What its colour is multiplied with.
    pub shade: f32,
    /// A number from 0 to 1 that nothing else depends on, such as for who disappears first.
    pub luck: f32,
}

/// A rectangle on the ground: smallest and largest x, then z.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: [f64; 2],
    pub z: [f64; 2],
}

impl Area {
    /// All the ground there is.
    pub const ALL: Self = Self {
        x: [f64::NEG_INFINITY, f64::INFINITY],
        z: [f64::NEG_INFINITY, f64::INFINITY],
    };

    /// Whether they have any place in common.
    pub fn meets(&self, other: &Self) -> bool {
        let both = |a: [f64; 2], b: [f64; 2]| a[0] <= b[1] && b[0] <= a[1];
        both(self.x, other.x) && both(self.z, other.z)
    }
}

/// What plants need to know about the ground. Copies share everything.
#[derive(Clone)]
pub enum Soil {
    Grid(Arc<Bed>),
    Wide {
        land: Land,
        size: f64,
        layers: Arc<[String]>,
    },
}

/// Ground that is there as a whole.
pub struct Bed {
    ground: Ground,
    mix: Option<LayerMix>,
    layers: Vec<String>,
}

/// The ground at one place.
struct Sample {
    height: f32,
    /// How much it rises along x and z.
    rise: [f32; 2],
    /// Out of 255, of the layer that was asked for.
    share: f32,
}

/// Looks up the ground around one place after another.
struct Digger<'a> {
    soil: &'a Soil,
    /// Which layer counts. `None` for any.
    layer: Option<usize>,
    tiles: BTreeMap<[usize; 2], Arc<LandTile>>,
}

/// The cell of a grid that a place is in, and where in it.
fn cell_of(at: f64, size: f64, cells: usize) -> (usize, f32) {
    let along = (at / size + 0.5) * cells as f64;
    let cell = along.floor().clamp(0.0, (cells - 1) as f64);
    (cell as usize, (along - cell).clamp(0.0, 1.0) as f32)
}

/// Height on the triangles that physics and the picture have, with a slope that has no edges
/// between them.
fn surface([a, b, c, d]: [f32; 4], u: f32, v: f32, cell: [f32; 2]) -> (f32, [f32; 2]) {
    // a and d are in the first row, b and c in the next.
    let height = if u + v <= 1.0 {
        a + (d - a) * u + (b - a) * v
    } else {
        c + (b - c) * (1.0 - u) + (d - c) * (1.0 - v)
    };
    let along_x = (d - a) + ((c - b) - (d - a)) * v;
    let along_z = (b - a) + ((c - d) - (b - a)) * u;
    (height, [along_x / cell[0], along_z / cell[1]])
}

fn blend([a, b, c, d]: [f32; 4], u: f32, v: f32) -> f32 {
    let (first, next) = (a + (d - a) * u, b + (c - b) * u);
    first + (next - first) * v
}

impl Soil {
    /// `None` while the file of large ground is not open.
    ///
    /// A game keeps what it has opened beside its level, as `land`.
    pub fn new(terrain: &Terrain, land: Option<&Land>) -> Option<Self> {
        let layers = terrain.layers.iter().map(|layer| layer.name.clone());
        if let Some(land) = land.or(terrain.land.as_ref()) {
            return Some(Self::Wide {
                land: land.clone(),
                size: f64::from(terrain.size),
                layers: layers.collect(),
            });
        }
        terrain.file.is_none().then(|| {
            Self::Grid(Arc::new(Bed {
                ground: Ground::new(terrain),
                mix: terrain.mix.clone(),
                layers: layers.collect(),
            }))
        })
    }

    /// Where other plants may stand on the new ground. `None` when that is everywhere.
    pub fn changes(&self, new: &Self) -> Option<Vec<Area>> {
        // More places than this are not worth telling apart.
        const MOST: usize = 256;
        match (self, new) {
            (Self::Grid(old), Self::Grid(new)) => {
                let size = f64::from(old.ground.size);
                let mixes = |bed: &Bed| bed.mix.as_ref().map(|mix| (mix.ncols, mix.nrows));
                if (old.ground.size, old.ground.columns, old.ground.rows)
                    != (new.ground.size, new.ground.columns, new.ground.rows)
                    || (mixes(old), &old.layers) != (mixes(new), &new.layers)
                {
                    return None;
                }
                let area = |region: Region, columns: usize, rows: usize| {
                    let ends = |first: u32, count: u32, points: usize| {
                        let place = |point: f64| (point / (points - 1) as f64 - 0.5) * size;
                        // A point counts as far as its neighbours.
                        [
                            place(f64::from(first) - 1.0),
                            place(f64::from(first + count)),
                        ]
                    };
                    Area {
                        x: ends(region.column, region.columns, columns),
                        z: ends(region.row, region.rows, rows),
                    }
                };
                let ground = &new.ground;
                let heights = change(&old.ground.heights, &ground.heights, ground.columns, 1);
                let mut out: Vec<Area> = (heights.into_iter())
                    .map(|region| area(region, ground.columns, ground.rows))
                    .collect();
                if let (Some(old), Some(mix)) = (&old.mix, &new.mix) {
                    let shares = change(&old.shares, &mix.shares, mix.ncols, new.layers.len());
                    out.extend(shares.map(|region| area(region, mix.ncols, mix.nrows)));
                }
                Some(out)
            }
            (
                Self::Wide { land, size, layers },
                Self::Wide {
                    land: other,
                    size: wide,
                    layers: names,
                },
            ) if size == wide && layers == names && land.tiles() == other.tiles() => {
                let tiles = land.differences(other);
                let tiles = tiles.iter().filter(|tile| tile.level == 0);
                let side = size / land.tiles() as f64;
                let ends = |n: usize| [n as f64, (n + 1) as f64].map(|n| n * side - size * 0.5);
                let out: Vec<Area> = tiles
                    .take(MOST + 1)
                    .map(|tile| Area {
                        x: ends(tile.column),
                        z: ends(tile.row),
                    })
                    .collect();
                (out.len() <= MOST).then_some(out)
            }
            _ => None,
        }
    }

    pub fn size(&self) -> f64 {
        match self {
            Self::Grid(bed) => f64::from(bed.ground.size),
            Self::Wide { size, .. } => *size,
        }
    }

    fn layer(&self, name: &str) -> Option<usize> {
        let layers = match self {
            Self::Grid(bed) => &bed.layers[..],
            Self::Wide { layers, .. } => layers,
        };
        layers.iter().position(|layer| layer == name)
    }
}

impl Digger<'_> {
    /// `None` in a hole.
    fn sample(&mut self, x: f64, z: f64) -> Result<Option<Sample>, String> {
        match self.soil {
            Soil::Grid(bed) => {
                let (size, ground) = (self.soil.size(), &bed.ground);
                let (across, down) = (ground.columns, ground.rows);
                let ((i, u), (j, v)) = (cell_of(x, size, across - 1), cell_of(z, size, down - 1));
                let height = |i: usize, j: usize| ground.heights[j * across + i];
                let corners = [
                    height(i, j),
                    height(i, j + 1),
                    height(i + 1, j + 1),
                    height(i + 1, j),
                ];
                let cell = [across, down].map(|n| ground.size / (n - 1) as f32);
                let (height, rise) = surface(corners, u, v, cell);
                let share = match (&bed.mix, self.layer) {
                    (_, None) | (None, Some(0)) => 255.0,
                    (None, Some(_)) => 0.0,
                    (Some(mix), Some(layer)) => {
                        let each = bed.layers.len();
                        let (i, u) = cell_of(x, size, mix.ncols - 1);
                        let (j, v) = cell_of(z, size, mix.nrows - 1);
                        let share = |i: usize, j: usize| {
                            f32::from(mix.shares[(j * mix.ncols + i) * each + layer])
                        };
                        let corners = [
                            share(i, j),
                            share(i, j + 1),
                            share(i + 1, j + 1),
                            share(i + 1, j),
                        ];
                        blend(corners, u, v)
                    }
                };
                Ok(Some(Sample {
                    height,
                    rise,
                    share,
                }))
            }
            Soil::Wide { land, size, layers } => {
                let cells = land.tiles() * TILE;
                let ((i, u), (j, v)) = (cell_of(x, *size, cells), cell_of(z, *size, cells));
                let key = [i / TILE, j / TILE];
                if !self.tiles.contains_key(&key) {
                    let [column, row] = key;
                    let tile = land.tile(TileId {
                        level: 0,
                        column,
                        row,
                    })?;
                    self.tiles.insert(key, tile);
                }
                let tile = &self.tiles[&key];
                let (i, j) = (i % TILE, j % TILE);
                if tile.is_hole(i, j) {
                    return Ok(None);
                }
                // The first points of a tile's list are those around it.
                let first = (j + 1) * TILE_POINTS + i + 1;
                let points = [
                    first,
                    first + TILE_POINTS,
                    first + TILE_POINTS + 1,
                    first + 1,
                ];
                let cell = (*size / cells as f64) as f32;
                let (height, rise) =
                    surface(points.map(|point| tile.heights[point]), u, v, [cell; 2]);
                let share = match self.layer {
                    None => 255.0,
                    // The first layer covers everything where nothing is painted.
                    Some(layer) if tile.shares.is_empty() => 255.0 * f32::from(layer == 0),
                    Some(layer) => {
                        let each = layers.len();
                        let share = |point: usize| f32::from(tile.shares[point * each + layer]);
                        blend(points.map(share), u, v)
                    }
                };
                Ok(Some(Sample {
                    height,
                    rise,
                    share,
                }))
            }
        }
    }
}

/// Spreads the bits of a number, as SplitMix64 does at its end.
const fn spread(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A number that belongs to a square of a grid.
const fn number_of(seed: u64, [i, j]: Spot) -> u64 {
    let place = ((i as u32 as u64) << 32) | j as u32 as u64;
    spread(seed ^ spread(place.wrapping_add(0x9E37_79B9_7F4A_7C15)))
}

fn seed_of(name: &str) -> u64 {
    // FNV-1a, which stays the same on every computer and in every version.
    name.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
    })
}

/// Hills and hollows about `wide` metres across. As many places are below a value from 0 to 1 as
/// that value says.
fn groups(seed: u64, x: f64, z: f64, wide: f64) -> f64 {
    let layer = |seed: u64, wide: f64| {
        let (x, z) = (x / wide, z / wide);
        let (i, j) = (x.floor(), z.floor());
        let ease = |t: f64| t * t * (3.0 - 2.0 * t);
        let (u, v) = (ease(x - i), ease(z - j));
        let corner = |di: i32, dj: i32| {
            let number = number_of(seed, [i as i32 + di, j as i32 + dj]);
            (number >> 11) as f64 / (1_u64 << 53) as f64
        };
        let (a, b) = (corner(0, 0), corner(0, 1));
        let (first, next) = (a + (corner(1, 0) - a) * u, b + (corner(1, 1) - b) * u);
        first + (next - first) * v
    };
    let sum = layer(seed ^ 1, wide) + 0.5 * layer(seed ^ 2, wide * 0.43);
    // The sum is close to a bell curve. This is its area up to a value, close enough.
    let away = (sum - 0.75) / 0.238;
    1.0 / (1.0 + (-away * (1.5976 + 0.070_56 * away * away)).exp())
}

/// Squares of the grid of a kind that lie at least partly in an area of the ground.
fn spots(plant: &Plant, area: &Area, half: f64) -> [std::ops::Range<i32>; 2] {
    let every = f64::from(plant.every);
    [area.x, area.z].map(|ends| {
        let [low, high] = ends.map(|end| end.clamp(-half, half));
        (low / every).floor() as i32..((high / every).ceil() as i32).max((low / every) as i32)
    })
}

/// Everything of a kind that stands in an area, borders on the low side included.
pub fn grow(plant: &Plant, soil: &Soil, area: &Area) -> Result<Vec<Grown>, String> {
    let mut out = Vec::new();
    let layer = plant.on.as_ref().map(|name| soil.layer(name));
    if layer == Some(None) {
        return Ok(out);
    }
    let mut digger = Digger {
        soil,
        layer: layer.flatten(),
        tiles: BTreeMap::new(),
    };
    let half = soil.size() * 0.5;
    let [columns, rows] = spots(plant, area, half);
    let seed = seed_of(&plant.name);
    let every = f64::from(plant.every);
    // Compared as how much the ground rises on a metre, which saves an angle for every plant.
    let steep = |degrees: f32| {
        if degrees >= 90.0 {
            f64::INFINITY
        } else {
            f64::from(degrees).to_radians().tan()
        }
    };
    let slope = plant.slope.map(steep);
    let between = |[low, high]: [f32; 2], part: f64| low + (high - low) * part as f32;
    let inside = |v: f64, [low, high]: [f64; 2]| v >= low && v < high && v.abs() <= half;
    for row in rows {
        for column in columns.clone() {
            let spot = [column, row];
            // Always the same number of draws in the same order, so that one that is turned away
            // for its slope is the same plant again once the ground has changed.
            let mut dice = SplitMix64::new(number_of(seed, spot));
            let [x, z] = spot.map(|n| (f64::from(n) + dice.range_f64(0.06, 0.94)) * every);
            let [size, turn, shade, luck, chance, group, edge] =
                std::array::from_fn(|_| dice.next_f64_unit());
            if !inside(x, area.x) || !inside(z, area.z) {
                continue;
            }
            if plant.gaps > 0.0 {
                let wide = f64::from(plant.groups.max(plant.every * 2.0));
                let here = groups(seed, x, z, wide);
                // The border of a group is loose.
                if here < f64::from(plant.gaps) + (group - 0.5) * 0.16 {
                    continue;
                }
            }
            let Some(ground) = digger.sample(x, z)? else {
                continue;
            };
            if chance * 255.0 >= f64::from(ground.share) {
                continue;
            }
            let [along_x, along_z] = ground.rise;
            let rise = f64::from(along_x.hypot(along_z)) * (0.92 + 0.16 * edge);
            if rise < slope[0] || rise > slope[1] {
                continue;
            }
            if (plant.heights).is_some_and(|[low, high]| !(low..=high).contains(&ground.height)) {
                continue;
            }
            let size = between(plant.size, size);
            let lean = plant.leans;
            let up = Vec3::new(-along_x * lean, 1.0, -along_z * lean);
            out.push(Grown {
                spot,
                at: Vec3::new(x as f32, ground.height - plant.sink * size, z as f32),
                size,
                turn: turn as f32,
                up: up * (1.0 / up.dot(up).sqrt()),
                shade: 1.0 - plant.varied * shade as f32,
                luck: luck as f32,
            });
        }
    }
    Ok(out)
}

/// The plants of a level that something can run into. Copies share everything.
#[derive(Clone)]
pub struct Grove {
    soil: Soil,
    plants: Arc<[Plant]>,
}

impl Grove {
    /// `None` when nothing is in the way, or the file of large ground is not open.
    pub fn new(terrain: &Terrain, land: Option<&Land>) -> Option<Self> {
        let solid = terrain.plants.iter().filter(|plant| plant.solid.is_some());
        let plants: Arc<[Plant]> = solid.cloned().collect();
        let soil = (!plants.is_empty()).then(|| Soil::new(terrain, land))??;
        Some(Self { soil, plants })
    }

    /// The trunks in an area.
    pub fn posts(&self, area: &Area) -> Result<Vec<Post>, String> {
        let mut out = Vec::new();
        for plant in self.plants.iter() {
            let Some(trunk) = plant.solid else { continue };
            let all = grow(plant, &self.soil, area)?;
            out.extend(all.into_iter().map(|grown| Post {
                at: grown.at,
                radius: trunk.radius * grown.size,
                height: trunk.height * grown.size,
            }));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use live_link::land::Rect;
    use live_link::level_document::GroundLayer;

    use super::*;

    const ALL: Area = Area {
        x: [-100.0, 100.0],
        z: [-100.0, 100.0],
    };

    fn meadow() -> Terrain {
        let mut terrain = Terrain::flat(200.0);
        terrain.layers = ["Grass", "Rock"].map(GroundLayer::new).to_vec();
        terrain
    }

    fn bush() -> Plant {
        Plant {
            every: 2.0,
            ..Plant::of("Bush", "bush")
        }
    }

    fn grown(plant: &Plant, terrain: &Terrain, area: Area) -> Vec<Grown> {
        grow(plant, &Soil::new(terrain, None).unwrap(), &area).unwrap()
    }

    #[test]
    fn the_same_plants_stand_there_however_the_ground_is_cut() {
        let (plant, terrain) = (bush(), meadow());
        let all = grown(&plant, &terrain, ALL);
        assert_eq!(all.len(), 100 * 100, "one in each square of flat ground");
        let mut parts = Vec::new();
        for x in [-100.0, -37.3, 11.0] {
            for z in [-100.0, 3.7] {
                let next = |v: f64, borders: &[f64]| {
                    borders.iter().copied().find(|b| *b > v).unwrap_or(100.0)
                };
                parts.extend(grown(
                    &plant,
                    &terrain,
                    Area {
                        x: [x, next(x, &[-37.3, 11.0])],
                        z: [z, next(z, &[3.7])],
                    },
                ));
            }
        }
        parts.sort_by_key(|p| [p.spot[1], p.spot[0]]);
        assert_eq!(parts, all);
        // Another kind stands elsewhere.
        let other = Plant {
            name: "Fern".into(),
            ..bush()
        };
        assert_ne!(grown(&other, &terrain, ALL)[0].at, all[0].at);
        let sizes = all.iter().map(|p| p.size);
        assert!(sizes.clone().all(|s| (0.8..=1.25).contains(&s)));
        assert!(sizes.clone().any(|s| s < 0.85) && sizes.clone().any(|s| s > 1.2));
    }

    #[test]
    fn plants_keep_to_their_layer_their_slope_and_their_height() {
        let mut terrain = meadow();
        // Rock to the right of the middle, with a border of 50 m in which both are mixed.
        terrain.mix = Some(LayerMix {
            ncols: 5,
            nrows: 2,
            shares: [[255, 0], [255, 0], [255, 0], [0, 255], [0, 255]]
                .repeat(2)
                .concat(),
        });
        let on = |layer: &str| Plant {
            on: Some(layer.into()),
            ..bush()
        };
        let grass = grown(&on("Grass"), &terrain, ALL);
        let count = |from: f32, to: f32| {
            let within = grass.iter().filter(|p| p.at.x >= from && p.at.x < to);
            within.count()
        };
        assert_eq!(count(-100.0, 0.0), 5_000);
        let border = count(0.0, 50.0);
        assert!((1_100..1_400).contains(&border), "{border} of 2500");
        assert_eq!(count(50.0, 100.0), 0);
        let rock = grown(&on("Rock"), &terrain, ALL);
        assert!(rock.iter().all(|p| p.at.x > 0.0));
        assert!(grown(&on("Sand"), &terrain, ALL).is_empty());

        // A valley: 45 degrees on the left, flat on the right.
        let field = terrain.settle();
        let columns = field.ncols;
        for (i, height) in field.heights.iter_mut().enumerate() {
            let x = (i % columns) as f32 / (columns - 1) as f32 * 200.0 - 100.0;
            *height = (-x).max(0.0);
        }
        let flat = Plant {
            slope: [0.0, 20.0],
            ..bush()
        };
        let steep = Plant {
            slope: [35.0, 60.0],
            leans: 1.0,
            ..bush()
        };
        assert!(grown(&flat, &terrain, ALL).iter().all(|p| p.at.x > -1.0));
        let slope = grown(&steep, &terrain, ALL);
        assert!((4_900..=5_000).contains(&slope.len()), "{}", slope.len());
        assert!(slope.iter().all(|p| (p.at.y + p.at.x).abs() < 1e-3));
        assert!((slope[40].up.x - 0.5_f32.sqrt()).abs() < 1e-3);
        let high = Plant {
            slope: [0.0, 90.0],
            heights: Some([50.0, 200.0]),
            ..bush()
        };
        let high = grown(&high, &terrain, ALL);
        assert!(high.len() > 2_400 && high.iter().all(|p| p.at.x < -49.9));
    }

    #[test]
    fn groups_leave_as_much_ground_empty_as_they_should() {
        let mut terrain = Terrain::flat(2_000.0);
        terrain.layers.clear();
        let all = Area {
            x: [-1_000.0, 1_000.0],
            z: [-1_000.0, 1_000.0],
        };
        for gaps in [0.2_f32, 0.5, 0.8] {
            let plant = Plant {
                every: 10.0,
                groups: 40.0,
                gaps,
                ..bush()
            };
            let part = grown(&plant, &terrain, all).len() as f32 / 40_000.0;
            assert!((part - (1.0 - gaps)).abs() < 0.05, "{gaps}: {part}");
        }
    }

    #[test]
    fn large_ground_has_the_same_plants_as_small_ground_of_the_same_shape() {
        let mut land = Land::flat(2, 2).unwrap();
        let all = Rect {
            columns: 0..=256,
            rows: 0..=256,
        };
        let mut patch = land.patch(all).unwrap();
        for (i, height) in patch.heights.iter_mut().enumerate() {
            let (x, z) = (i % 257, i / 257);
            *height = ((x * 7 + z * 3) % 32) as f32 / 32.0;
        }
        let heights = patch.heights.clone();
        land.put(&patch).unwrap();
        let mut wide = meadow();
        wide.size = 256.0;
        let mut small = wide.clone();
        wide.file = Some("ground".into());
        assert!(Soil::new(&wide, None).is_none(), "nobody has opened it yet");
        wide.land = Some(land);
        *small.settle() = live_link::level::TerrainHeightfield {
            ncols: 257,
            nrows: 257,
            heights,
        };
        let plant = Plant {
            on: Some("Grass".into()),
            slope: [0.0, 90.0],
            ..bush()
        };
        let area = Area {
            x: [-40.0, 90.0],
            z: [-128.0, 10.0],
        };
        let (a, b) = (grown(&plant, &wide, area), grown(&plant, &small, area));
        assert_eq!(a.len(), b.len());
        assert!(a.len() > 4_000);
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a.spot, b.spot);
            assert!((a.at.y - b.at.y).abs() < 1e-3, "{a:?} {b:?}");
        }
    }
}
