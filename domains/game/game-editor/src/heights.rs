//! The heights of the ground as a picture, to take them to other programs and back.
//!
//! Such a picture has one 16-bit number for each point, as a grey PNG file or as nothing but the
//! numbers (`.r16`, `.raw`, the lower byte first). Unreal, World Machine, Gaea and others read and write
//! both. What black and white mean in metres is not in the file.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use live_link::land::{Land, MAX_LAND_TILES, Rect, TILE, TileId};
use live_link::level::TerrainHeightfield;
use live_link::level_document::{LayerMix, MAX_HEIGHTFIELD_SIDE, Terrain};
use mediaio::grey16;

/// Metres of black and of white.
pub type Range = [f32; 2];

/// What Unreal makes of a height map at its usual scale of 100.
pub const UNREAL: Range = [-256.0, 255.992_19];

/// Most points along a side.
const MOST: usize = MAX_LAND_TILES * TILE + 1;

fn name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
}

fn shown(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", name(path))
}

/// Whether the file is only numbers, by its ending.
fn is_raw(path: &Path) -> Result<bool, String> {
    let ending = path.extension().and_then(|ending| ending.to_str());
    match ending.map(str::to_ascii_lowercase).as_deref() {
        Some("png") => Ok(false),
        Some("r16" | "raw") => Ok(true),
        _ => Err(shown(path, "heights are in .png, .r16 or .raw files")),
    }
}

fn check([black, white]: Range) -> Result<(), String> {
    if black.is_finite() && white.is_finite() && black < white {
        Ok(())
    } else {
        Err("white has to be higher than black".to_owned())
    }
}

struct Picture {
    side: usize,
    values: Vec<u16>,
    coarse: bool,
}

impl Picture {
    fn read(path: &Path) -> Result<Self, String> {
        let raw = is_raw(path)?;
        let file = File::open(path).map_err(|e| shown(path, e))?;
        let square = |[width, height]: [usize; 2]| {
            if width == height && width >= 2 {
                Ok(width)
            } else {
                let why = format!("{width} x {height} points are no square, and the ground is one");
                Err(shown(path, why))
            }
        };
        if !raw {
            let picture = grey16::read_png(BufReader::new(file), MOST);
            let picture = picture.map_err(|e| shown(path, e))?;
            return Ok(Self {
                side: square([picture.width, picture.height])?,
                values: picture.values,
                coarse: picture.coarse,
            });
        }
        let bytes = file.metadata().map_err(|e| shown(path, e))?.len();
        let points = bytes / 2;
        let side = points.isqrt() as usize;
        if bytes % 2 != 0 || (side as u64).pow(2) != points {
            let why =
                format!("{bytes} bytes are no square of 16-bit numbers, and the ground is one");
            return Err(shown(path, why));
        }
        square([side; 2])?;
        if side > MOST {
            let why = format!("{side} points are more than {MOST} along a side");
            return Err(shown(path, why));
        }
        let mut values = Vec::with_capacity(side * side);
        let mut file = BufReader::new(file);
        let mut row = vec![0; side * 2];
        for _ in 0..side {
            file.read_exact(&mut row).map_err(|e| shown(path, e))?;
            let (pairs, _) = row.as_chunks::<2>();
            values.extend(pairs.iter().map(|pair| u16::from_le_bytes(*pair)));
        }
        Ok(Self {
            side,
            values,
            coarse: false,
        })
    }

    /// The value at a place in points. It goes evenly through all of them, so finer ground gets no
    /// edges, and beyond the outermost ones as it comes, so slopes do not flatten there.
    fn at(&self, x: f64, y: f64) -> f64 {
        let last = self.side as i64 - 1;
        let [(column, u), (row, v)] = [x, y].map(|at| {
            let cell = at.floor();
            (cell as i64, at - cell)
        });
        let value = |column: i64, row: i64| {
            let [column, row] = [column, row].map(|at| at.clamp(0, last) as usize);
            f64::from(self.values[row * self.side + column])
        };
        if u == 0.0 && v == 0.0 {
            return value(column, row);
        }
        // Four values around a cell, of which the outer two may not be there.
        let four = |cell: i64, value: &dyn Fn(i64) -> f64| {
            let [mut a, b, c, mut d] = [-1, 0, 1, 2].map(|i| value(cell + i));
            if cell == 0 {
                a = 2.0 * b - c;
            }
            if cell + 1 >= last {
                d = 2.0 * c - b;
            }
            [a, b, c, d]
        };
        let along = |row: i64| curve(four(column, &|column| value(column, row)), u);
        curve(four(row, &along), v)
    }
}

/// Goes from the second to the third value, in the direction that all four have.
fn curve([a, b, c, d]: [f64; 4], at: f64) -> f64 {
    let slope = c - a;
    let bend = 2.0 * a - 5.0 * b + 4.0 * c - d;
    let turn = 3.0 * (b - c) + d - a;
    b + 0.5 * at * (slope + at * (bend + at * turn))
}

/// Lowest and highest point of the ground. `None` if its file is not open.
pub fn span(terrain: &Terrain) -> Option<Range> {
    let wider = |[low, high]: Range, [a, b]: Range| [low.min(a), high.max(b)];
    let nothing = [f32::INFINITY, f32::NEG_INFINITY];
    if let Some(land) = &terrain.land {
        let tiles = land.tiles();
        let ids = (0..tiles * tiles).map(|i| TileId {
            level: 0,
            column: i % tiles,
            row: i / tiles,
        });
        return Some(ids.map(|id| land.span(id)).fold(nothing, wider));
    }
    if terrain.file.is_some() {
        return None;
    }
    let field = settled(terrain);
    let heights = field.heights.iter().map(|height| [*height; 2]);
    Some(heights.fold(nothing, wider))
}

/// The grid of small ground, with the strokes of older levels in it.
fn settled(terrain: &Terrain) -> TerrainHeightfield {
    if let (Some(field), true) = (&terrain.heightfield, terrain.stamps.is_empty()) {
        return field.clone();
    }
    terrain.clone().settle().clone()
}

/// Heights that wait to be read. Reading takes a while and works on any thread.
pub struct Import {
    pub(crate) picture: PathBuf,
    pub(crate) range: Range,
    pub(crate) terrain: Option<Terrain>,
    /// A place for large ground until the level is saved. Nothing stays there.
    pub(crate) scratch: PathBuf,
    /// The state of the level that this is for.
    pub(crate) revision: u64,
}

/// Ground with other heights, for [`crate::session::Session::take_heights`].
pub struct Imported {
    pub(crate) terrain: Terrain,
    pub(crate) revision: u64,
    /// What there is to say about it.
    pub note: String,
}

impl Import {
    pub fn run(mut self) -> Result<Imported, String> {
        check(self.range)?;
        let picture = Picture::read(&self.picture)?;
        let [black, white] = self.range.map(f64::from);
        let height = |value: f64| (black + (white - black) * value / 65_535.0) as f32;
        let side = picture.side;
        let mut note = format!("{side} x {side} points from {}", name(&self.picture));
        if picture.coarse {
            note += ". It has only 8 bits, so the ground has steps. Smooth it, or take 16 bits";
        }
        let terrain = self.terrain.take();
        let mut terrain = terrain.unwrap_or_else(|| Terrain::flat((side - 1) as f32));
        if terrain.file.is_some() && terrain.land.is_none() {
            return Err("the file of the ground is not open".to_owned());
        }
        if terrain.land.is_none() && side <= MAX_HEIGHTFIELD_SIDE {
            terrain.stamps.clear();
            let heights = picture.values.iter().map(|value| height((*value).into()));
            terrain.heightfield = Some(TerrainHeightfield {
                ncols: side,
                nrows: side,
                heights: heights.collect(),
            });
        } else {
            let tiles = match &terrain.land {
                Some(land) => land.tiles(),
                None => (side - 1).div_ceil(TILE),
            };
            let cells = tiles * TILE;
            let step = (side - 1) as f64 / cells as f64;
            if side != cells + 1 {
                note += &format!(", spread over the {} of this ground", cells + 1);
            }
            let height = |column: usize, row: usize| {
                height(picture.at(column as f64 * step, row as f64 * step))
            };
            let made = self.make(&terrain, tiles, height);
            // It is gone at once, or as soon as nobody has it open any more.
            let _ = std::fs::remove_file(&self.scratch);
            terrain.land = Some(made?);
            terrain.heightfield = None;
            terrain.mix = None;
            terrain.stamps.clear();
        }
        Ok(Imported {
            terrain,
            revision: self.revision,
            note,
        })
    }

    fn make(
        &self,
        terrain: &Terrain,
        tiles: usize,
        height: impl Fn(usize, usize) -> f32 + Sync,
    ) -> Result<Land, String> {
        if let Some(folder) = self.scratch.parent() {
            std::fs::create_dir_all(folder).map_err(|e| shown(folder, e))?;
        }
        let threads = std::thread::available_parallelism().map_or(1, |all| (all.get() / 2).max(1));
        if let Some(land) = &terrain.land {
            return land.with_heights(&self.scratch, threads, height);
        }
        let layers = terrain.layers.len();
        let cells = (tiles * TILE) as f64;
        Land::build(&self.scratch, tiles, layers, threads, |column, row, to| {
            *to.height = height(column, row);
            if let Some(mix) = &terrain.mix {
                let place = [column, row].map(|at| at as f64 / cells);
                shares(mix, layers, place, to.shares);
            }
        })
    }
}

/// The shares of the layers at a place, given as parts of the ground. They add up to 255.
fn shares(mix: &LayerMix, layers: usize, [x, z]: [f64; 2], to: &mut [u8]) {
    let cell = |at: f64, points: usize| {
        let along = at * (points - 1) as f64;
        let cell = (along as usize).min(points - 2);
        (cell, along - cell as f64)
    };
    let ((i, u), (j, v)) = (cell(x, mix.ncols), cell(z, mix.nrows));
    let share = |column: usize, row: usize, layer: usize| {
        f64::from(mix.shares[(row * mix.ncols + column) * layers + layer])
    };
    let mut left = 255_u8;
    let mut most = 0;
    for layer in 0..layers {
        let row = |j: usize| share(i, j, layer) * (1.0 - u) + share(i + 1, j, layer) * u;
        let value = (row(j) * (1.0 - v) + row(j + 1) * v).round() as u8;
        to[layer] = value.min(left);
        left -= to[layer];
        if to[layer] > to[most] {
            most = layer;
        }
    }
    // What rounding left over.
    to[most] += left;
}

/// Heights that wait to be written, as they are now.
pub struct Export {
    pub(crate) picture: PathBuf,
    pub(crate) range: Range,
    pub(crate) terrain: Terrain,
}

impl Export {
    /// Returns what there is to say about it.
    pub fn run(self) -> Result<String, String> {
        check(self.range)?;
        let raw = is_raw(&self.picture)?;
        let [black, white] = self.range;
        let [low, high] = span(&self.terrain).ok_or("the file of the ground is not open")?;
        let step = (white - black) / 65_535.0;
        if low < black - step || high > white + step {
            return Err(format!(
                "the ground goes from {low} m to {high} m, which is more than from black to white"
            ));
        }
        let value = |height: f32| {
            let part = f64::from(height - black) / f64::from(white - black);
            (part * 65_535.0).round() as u16
        };
        let mut rows = Rows::new(&self.terrain);
        let (columns, count) = (rows.columns, rows.count);
        // The old file stays until there is a whole new one.
        let mut part = self.picture.clone().into_os_string();
        part.push(".part");
        let part = PathBuf::from(part);
        let written = File::create(&part)
            .map_err(|e| e.to_string())
            .and_then(|file| {
                let mut out = BufWriter::new(file);
                let mut fill = |row: usize, to: &mut [u16]| {
                    let heights = rows.row(row)?;
                    for (to, height) in to.iter_mut().zip(heights) {
                        *to = value(*height);
                    }
                    Ok(())
                };
                if raw {
                    let mut line = vec![0; columns];
                    for row in 0..count {
                        fill(row, &mut line)?;
                        let bytes: Vec<u8> = line.iter().flat_map(|v| v.to_le_bytes()).collect();
                        out.write_all(&bytes).map_err(|e| e.to_string())?;
                    }
                } else {
                    grey16::write_png(&mut out, columns, count, fill)?;
                }
                out.flush().map_err(|e| e.to_string())
            })
            .and_then(|()| std::fs::rename(&part, &self.picture).map_err(|e| e.to_string()));
        if let Err(error) = written {
            // Nothing to do if this fails as well.
            let _ = std::fs::remove_file(&part);
            return Err(shown(&self.picture, error));
        }
        let name = name(&self.picture);
        Ok(format!(
            "{name}: {columns} x {count} points, black is {black} m and white {white} m"
        ))
    }
}

/// The heights of the ground, one row after the other.
struct Rows {
    columns: usize,
    count: usize,
    from: From,
    /// The rows that are in `heights`.
    first: usize,
    heights: Vec<f32>,
}

enum From {
    Memory,
    Land(Land),
}

impl Rows {
    fn new(terrain: &Terrain) -> Self {
        if let Some(land) = &terrain.land {
            let side = land.cells() + 1;
            return Self {
                columns: side,
                count: side,
                from: From::Land(land.clone()),
                first: 0,
                heights: Vec::new(),
            };
        }
        let field = settled(terrain);
        Self {
            columns: field.ncols,
            count: field.nrows,
            from: From::Memory,
            first: 0,
            heights: field.heights,
        }
    }

    fn row(&mut self, row: usize) -> Result<&[f32], String> {
        let there = self.first..self.first + self.heights.len() / self.columns;
        if let (From::Land(land), false) = (&self.from, there.contains(&row)) {
            // As many as one row of tiles has.
            self.first = row / TILE * TILE;
            let last = (self.first + TILE - 1).min(self.count - 1);
            let patch = land.patch(Rect {
                columns: 0..=self.columns - 1,
                rows: self.first..=last,
            })?;
            self.heights = patch.heights;
        }
        let start = (row - self.first) * self.columns;
        let row = self.heights.get(start..start + self.columns);
        row.ok_or_else(|| "a row of the ground is missing".to_owned())
    }
}
