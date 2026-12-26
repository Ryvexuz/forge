//! What roads do to the ground below them.
//!
//! The ground of a level stays as it was made. Whoever shows it or walks on it asks for it with the
//! roads in it, and so a road can move and the ground closes behind it. Large ground is worked on
//! tile by tile, when somebody needs one.

use std::sync::{Arc, Mutex, PoisonError};

use foundation::transform::Transform;

use crate::curve::Way;
use crate::land::{LandTile, TILE, TILE_POINTS, TileId};
use crate::level::TerrainHeightfield;
use crate::level_document::{LayerMix, Lies, MAX_HEIGHTFIELD_SIDE, Path, Terrain};

/// Metres that the ground lies below the surface of a road, so that it never comes through.
const SUNK: f64 = 0.06;
/// Metres between two places along a road at most, and how far it may be from the straight lines
/// between them.
const LONGEST: f64 = 4.0;
const OFF: f64 = 0.02;
/// Steps that share a box.
const BUNCH: usize = 16;
/// Tiles with roads in them that are kept, in case they are needed again soon.
const KEPT_TILES: usize = 64;
/// Points of the mix are at most so many metres apart where a road is painted.
const MIX_STEP: f64 = 0.5;

/// One road as the ground knows it.
struct Lane {
    /// What it was made from.
    path: Path,
    place: Transform,
    steps: Vec<Step>,
    /// Smallest and largest x and z of every [`BUNCH`] of steps, with all that they reach.
    boxes: Vec<[[f64; 2]; 2]>,
    shapes: Option<Shapes>,
    /// Index of a layer, and metres beyond the sides of the road.
    paints: Option<(usize, f64)>,
}

struct Shapes {
    /// Metres beyond the sides that go with the road, and metres after that back to the ground.
    full: f64,
    fade: f64,
    /// Metres below the road.
    sunk: f64,
}

/// From one place on a road to the next.
#[derive(Clone, Copy)]
struct Step {
    from: [f64; 2],
    way: [f64; 2],
    height: [f64; 2],
    half: [f64; 2],
    /// Metres that it goes up for each to the right.
    tilt: [f64; 2],
}

/// The part of a road that is nearest to a point of the ground.
#[derive(Clone, Copy)]
struct Near {
    square: f64,
    step: u32,
    part: f32,
}

/// Columns and rows of points, by their x and their z.
struct Points<'a> {
    x: &'a [f64],
    z: &'a [f64],
}

/// All roads that change the ground.
pub struct Groundwork {
    lanes: Vec<Lane>,
    /// Metres along a side of the ground, and between two of its finest points.
    size: f64,
    cell: f64,
    kept: Mutex<Vec<Kept>>,
}

/// A tile with roads in it, and the one it was made from.
struct Kept {
    id: TileId,
    before: Arc<LandTile>,
    after: Arc<LandTile>,
}

impl std::fmt::Debug for Groundwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Groundwork")
            .field("roads", &self.lanes.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for Lane {
    fn eq(&self, other: &Self) -> bool {
        self.place == other.place
            && self.path.points == other.path.points
            && self.path.closed == other.path.closed
            && self.path.width == other.path.width
            && self.path.road == other.path.road
            && self.paints.map(|(layer, _)| layer) == other.paints.map(|(layer, _)| layer)
    }
}

impl PartialEq for Groundwork {
    fn eq(&self, other: &Self) -> bool {
        (self.size, self.cell) == (other.size, other.cell) && self.lanes == other.lanes
    }
}

fn smooth(share: f64) -> f64 {
    let share = share.clamp(0.0, 1.0);
    share * share * (3.0 - 2.0 * share)
}

fn mix([from, to]: [f64; 2], part: f64) -> f64 {
    from + (to - from) * part
}

impl Lane {
    /// `None` for a path that leaves the ground alone.
    fn new(path: &Path, place: Transform, terrain: &Terrain, cell: f64) -> Option<Self> {
        let road = path.road.as_ref()?;
        let wider = f64::from(road.wider);
        // Every triangle of the ground that is partly below the road goes with it as a whole.
        let beside = cell * std::f64::consts::SQRT_2;
        let shapes = match road.lies {
            Lies::Shape(fade) => Some(Shapes {
                full: wider + beside,
                fade: f64::from(fade),
                sunk: if road.surface.is_some() { SUNK } else { 0.0 },
            }),
            Lies::Follow | Lies::Free => None,
        };
        let layer = road.paint.as_ref().and_then(|name| {
            let mut layers = terrain.layers.iter();
            layers.position(|layer| layer.name == *name)
        });
        let paints = layer.map(|layer| (layer, wider));
        if shapes.is_none() && paints.is_none() {
            return None;
        }
        let way = Way::new(path, place);
        let spots = way.spots(0.0, way.length(), LONGEST, OFF);
        let spots: Vec<_> = (spots.into_iter())
            .map(|spot| {
                let right = spot.right;
                let level = right.x.hypot(right.z).max(0.1);
                (spot.at, spot.width * 0.5 * level, right.y / level)
            })
            .collect();
        let steps: Vec<Step> = (spots.windows(2))
            .map(|ends| {
                let [(a, half_a, tilt_a), (b, half_b, tilt_b)] = [ends[0], ends[1]];
                Step {
                    from: [a.x, a.z],
                    way: [b.x - a.x, b.z - a.z],
                    height: [a.y, b.y],
                    half: [half_a, half_b],
                    tilt: [tilt_a, tilt_b],
                }
            })
            .collect();
        let mut lane = Self {
            path: path.clone(),
            place,
            steps,
            boxes: Vec::new(),
            shapes,
            paints,
        };
        let most = lane.beyond();
        let boxed = |steps: &[Step]| {
            let mut out = [[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]];
            for step in steps {
                let around = step.half[0].max(step.half[1]) + most;
                for axis in 0..2 {
                    let ends = [step.from[axis], step.from[axis] + step.way[axis]];
                    out[0][axis] = out[0][axis].min(ends[0].min(ends[1]) - around);
                    out[1][axis] = out[1][axis].max(ends[0].max(ends[1]) + around);
                }
            }
            out
        };
        lane.boxes = lane.steps.chunks(BUNCH).map(boxed).collect();
        Some(lane)
    }

    /// Metres beyond the sides of the road that anything changes.
    fn beyond(&self) -> f64 {
        let shapes = self.shapes.as_ref().map_or(0.0, |s| s.full + s.fade);
        // Points far from each other share what lies between them.
        shapes.max(self.paints.map_or(0.0, |(_, wider)| wider + 1.0))
    }

    /// Whether anything between these places may change. `more` is added around it.
    fn touches(&self, low: [f64; 2], high: [f64; 2], more: f64) -> bool {
        self.boxes.iter().any(|[from, to]| {
            (0..2).all(|axis| from[axis] - more <= high[axis] && to[axis] + more >= low[axis])
        })
    }

    /// Calls `with` for every point that is within so many metres of the sides of the road: the
    /// index of the point, how far it is from the middle, half of the width there, and the height
    /// of the road at the point.
    fn each(&self, points: &Points<'_>, more: f64, mut with: impl FnMut(usize, f64, f64, f64)) {
        let (Some(&x0), Some(&x1)) = (points.x.first(), points.x.last()) else {
            return;
        };
        let (Some(&z0), Some(&z1)) = (points.z.first(), points.z.last()) else {
            return;
        };
        let columns = points.x.len();
        let mut near: Vec<Option<Near>> = Vec::new();
        for (bunch, [from, to]) in self.boxes.iter().enumerate() {
            let wide = (more - self.beyond()).max(0.0);
            if from[0] - wide > x1 || to[0] + wide < x0 || from[1] - wide > z1 || to[1] + wide < z0
            {
                continue;
            }
            near.resize(columns * points.z.len(), None);
            let first = bunch * BUNCH;
            let last = (first + BUNCH).min(self.steps.len());
            for (index, step) in self.steps[first..last].iter().enumerate() {
                let reach = step.half[0].max(step.half[1]) + more;
                let range = |list: &[f64], axis: usize| {
                    let ends = [step.from[axis], step.from[axis] + step.way[axis]];
                    let (low, high) = (ends[0].min(ends[1]) - reach, ends[0].max(ends[1]) + reach);
                    list.partition_point(|v| *v < low)..list.partition_point(|v| *v <= high)
                };
                let square = step.way[0] * step.way[0] + step.way[1] * step.way[1];
                let across = range(points.x, 0);
                for row in range(points.z, 1) {
                    for column in across.clone() {
                        let to = [
                            points.x[column] - step.from[0],
                            points.z[row] - step.from[1],
                        ];
                        let along = to[0] * step.way[0] + to[1] * step.way[1];
                        let part = if square > 0.0 {
                            (along / square).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let off = [to[0] - step.way[0] * part, to[1] - step.way[1] * part];
                        let square = off[0] * off[0] + off[1] * off[1];
                        let slot = &mut near[row * columns + column];
                        if square <= reach * reach && slot.is_none_or(|near| square < near.square) {
                            *slot = Some(Near {
                                square,
                                step: (first + index) as u32,
                                part: part as f32,
                            });
                        }
                    }
                }
            }
        }
        for (index, near) in near.into_iter().enumerate() {
            let Some(near) = near else { continue };
            let step = &self.steps[near.step as usize];
            let part = f64::from(near.part);
            let (away, half) = (near.square.sqrt(), mix(step.half, part));
            let point = [
                points.x[index % columns] - step.from[0],
                points.z[index / columns] - step.from[1],
            ];
            let length = step.way[0].hypot(step.way[1]).max(1e-9);
            // Right of -Z is +X.
            let side = (point[1] * step.way[0] - point[0] * step.way[1]) / length;
            let edge = half + more;
            let height = mix(step.height, part) + mix(step.tilt, part) * side.clamp(-edge, edge);
            with(index, away, half, height);
        }
    }

    /// Moves heights to where the road wants them.
    fn shape(&self, points: &Points<'_>, heights: &mut [f32]) {
        let Some(shapes) = &self.shapes else { return };
        let more = shapes.full + shapes.fade;
        self.each(points, more, |index, away, half, height| {
            let beyond = away - half - shapes.full;
            let share = if beyond <= 0.0 {
                1.0
            } else if shapes.fade > 0.0 {
                1.0 - smooth(beyond / shapes.fade)
            } else {
                0.0
            };
            let old = f64::from(heights[index]);
            heights[index] = (old + (height - shapes.sunk - old) * share) as f32;
        });
    }

    /// Covers the points below the road with its layer. `cell` is how far they are apart. No shares
    /// at all are the same as the first layer everywhere.
    fn paint(&self, points: &Points<'_>, cell: f64, layers: usize, shares: &mut Vec<u8>) {
        let Some((layer, wider)) = self.paints.filter(|(layer, _)| *layer < layers) else {
            return;
        };
        let count = points.x.len() * points.z.len();
        self.each(points, wider + cell, |index, away, half, _| {
            // Where the points are far apart, a narrow road covers a part of each.
            let edge = half + wider;
            let full = edge.max(cell * 0.5);
            let covers = (edge / full) * ((full - away) / cell + 0.5).clamp(0.0, 1.0);
            if covers <= 0.0 {
                return;
            }
            if shares.is_empty() {
                if layer == 0 {
                    return;
                }
                *shares = vec![0; count * layers];
                shares.iter_mut().step_by(layers).for_each(|s| *s = 255);
            }
            let point = &mut shares[index * layers..(index + 1) * layers];
            let mut left = 255;
            for (at, share) in point.iter_mut().enumerate() {
                if at != layer {
                    *share = (f64::from(*share) * (1.0 - covers)).round() as u8;
                    *share = (*share).min(left);
                    left -= *share;
                }
            }
            point[layer] = left;
        });
    }

    /// Lowest and highest place of the road between these places.
    fn span(&self, low: [f64; 2], high: [f64; 2]) -> Option<[f32; 2]> {
        let mut out: Option<[f32; 2]> = None;
        let (more, full) = (self.beyond(), self.shapes.as_ref()?.full);
        for step in &self.steps {
            let half = step.half[0].max(step.half[1]);
            let inside = (0..2).all(|axis| {
                let ends = [step.from[axis], step.from[axis] + step.way[axis]];
                ends[0].min(ends[1]) - half - more <= high[axis]
                    && ends[0].max(ends[1]) + half + more >= low[axis]
            });
            if !inside {
                continue;
            }
            let lean = step.tilt[0].abs().max(step.tilt[1].abs()) * (half + full);
            let least = step.height[0].min(step.height[1]) - lean - SUNK;
            let most = step.height[0].max(step.height[1]) + lean;
            let old = out.unwrap_or([f32::INFINITY, f32::NEG_INFINITY]);
            out = Some([old[0].min(least as f32), old[1].max(most as f32)]);
        }
        out
    }
}

impl Groundwork {
    /// What these paths do to the ground. `None` if that is nothing.
    pub fn new<'a>(
        terrain: &Terrain,
        paths: impl IntoIterator<Item = (&'a Path, Transform)>,
    ) -> Option<Self> {
        let size = f64::from(terrain.size);
        let paths: Vec<_> = paths.into_iter().collect();
        let cell = match (&terrain.file, &terrain.land) {
            (_, Some(land)) => size / land.cells() as f64,
            (Some(_), None) => return None,
            (None, None) => {
                let factor = factor_for(terrain, paths.iter().map(|(path, _)| *path));
                size / (coarsest(terrain) * factor) as f64
            }
        };
        let lanes = paths.into_iter();
        let lanes = lanes.filter_map(|(path, place)| Lane::new(path, place, terrain, cell));
        let lanes: Vec<Lane> = lanes.collect();
        (!lanes.is_empty()).then(|| Self {
            lanes,
            size,
            cell,
            kept: Mutex::default(),
        })
    }

    /// Where the points along a side are.
    fn even(&self, count: usize) -> Vec<f64> {
        let step = self.size / (count - 1).max(1) as f64;
        (0..count)
            .map(|i| i as f64 * step - self.size * 0.5)
            .collect()
    }

    /// The ground with the roads in it. Only for looking at it and walking on it.
    pub fn lay(self: &Arc<Self>, terrain: &Terrain) -> Terrain {
        let mut out = terrain.clone();
        if let Some(land) = &mut out.land {
            *land = land.with_roads(self.clone());
            return out;
        }
        if self.lanes.iter().any(|lane| lane.shapes.is_some()) {
            let factor = self.size / (self.cell * coarsest(terrain) as f64);
            let field = out.settle();
            *field = finer(field, factor.round() as usize);
            let axes = [field.ncols, field.nrows].map(|count| self.even(count));
            let points = Points {
                x: &axes[0],
                z: &axes[1],
            };
            for lane in &self.lanes {
                lane.shape(&points, &mut field.heights);
            }
        }
        let layers = out.layers.len();
        if layers > 1 && self.lanes.iter().any(|lane| lane.paints.is_some()) {
            let most = ((self.size / MIX_STEP).ceil() as usize + 1).min(MAX_HEIGHTFIELD_SIDE);
            let mix = out.mix.take();
            let mut mix = mix.map_or_else(|| plain(most, layers), |mix| finer_mix(mix, most));
            let axes = [mix.ncols, mix.nrows].map(|count| self.even(count));
            let points = Points {
                x: &axes[0],
                z: &axes[1],
            };
            let cell = self.size / (mix.ncols - 1) as f64;
            for lane in &self.lanes {
                lane.paint(&points, cell, layers, &mut mix.shares);
            }
            out.mix = Some(mix);
        }
        out
    }

    /// The corners of a tile, with the points around it.
    fn corners(&self, id: TileId) -> [[f64; 2]; 2] {
        let step = self.cell * (1_u64 << id.level) as f64;
        let at = |tile: usize, more: f64| ((tile * TILE) as f64 + more) * step - self.size * 0.5;
        [
            [at(id.column, -1.0), at(id.row, -1.0)],
            [
                at(id.column, TILE as f64 + 1.0),
                at(id.row, TILE as f64 + 1.0),
            ],
        ]
    }

    /// How far beyond a road the points of a level can see it.
    fn blur(&self, level: usize) -> f64 {
        self.cell * (1_u64 << level) as f64
    }

    fn touches(&self, id: TileId) -> bool {
        let [low, high] = self.corners(id);
        let more = self.blur(id.level);
        self.lanes.iter().any(|lane| lane.touches(low, high, more))
    }

    /// Whether a tile looks different with other roads.
    pub(crate) fn differs(&self, other: Option<&Self>, id: TileId) -> bool {
        let Some(other) = other else {
            return self.touches(id);
        };
        let [low, high] = self.corners(id);
        let more = self.blur(id.level);
        let near = |work: &Self| -> Vec<usize> {
            let lanes = work.lanes.iter().enumerate();
            let near = lanes.filter(|(_, lane)| lane.touches(low, high, more));
            near.map(|(index, _)| index).collect()
        };
        let (mine, theirs) = (near(self), near(other));
        mine.len() != theirs.len()
            || (mine.iter().zip(&theirs)).any(|(a, b)| self.lanes[*a] != other.lanes[*b])
    }

    /// Lowest and highest point of a tile with the roads in it, or a little more.
    pub(crate) fn span(&self, id: TileId, before: [f32; 2]) -> [f32; 2] {
        let [low, high] = self.corners(id);
        let lanes = self.lanes.iter().filter_map(|lane| lane.span(low, high));
        lanes.fold(before, |[low, high], [least, most]| {
            [low.min(least), high.max(most)]
        })
    }

    /// A tile of large ground with the roads in it. `last` is the last point of its level.
    pub(crate) fn tile(
        &self,
        id: TileId,
        before: Arc<LandTile>,
        last: usize,
        layers: usize,
    ) -> Arc<LandTile> {
        if !self.touches(id) {
            return before;
        }
        let kept = || self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let known = |kept: &Kept| kept.id == id && Arc::ptr_eq(&kept.before, &before);
        if let Some(known) = kept().iter().find(|kept| known(kept)) {
            return known.after.clone();
        }
        let step = self.cell * (1_u64 << id.level) as f64;
        let axis = |tile: usize| -> Vec<f64> {
            let point = |i: usize| (tile * TILE + i).saturating_sub(1).min(last);
            (0..TILE_POINTS)
                .map(|i| point(i) as f64 * step - self.size * 0.5)
                .collect()
        };
        let (x, z) = (axis(id.column), axis(id.row));
        let points = Points { x: &x, z: &z };
        let mut tile = LandTile::clone(&before);
        for lane in &self.lanes {
            lane.shape(&points, &mut tile.heights);
        }
        for lane in &self.lanes {
            lane.paint(&points, step, layers, &mut tile.shares);
        }
        let after = Arc::new(tile);
        let mut kept = kept();
        kept.retain(|kept| kept.id != id);
        if kept.len() >= KEPT_TILES {
            kept.remove(0);
        }
        kept.push(Kept {
            id,
            before,
            after: after.clone(),
        });
        after
    }
}

/// Cells along the side of the ground that has fewer.
fn coarsest(terrain: &Terrain) -> usize {
    let field = terrain.heightfield.as_ref();
    let cells = field.map_or(Terrain::PLAIN_SIDE, |field| field.ncols.min(field.nrows));
    cells.saturating_sub(1).max(1)
}

/// How many times finer the ground has to be for these roads.
fn factor_for<'a>(terrain: &Terrain, paths: impl Iterator<Item = &'a Path>) -> usize {
    let needs = paths.filter_map(|path| match path.road.as_ref()?.lies {
        Lies::Shape(fade) => {
            let widths = path.points.iter().map(|point| point.width);
            let widths = widths.map(|width| width.unwrap_or(path.width));
            let narrow = widths.fold(f32::INFINITY, f32::min);
            Some(f64::from(narrow * 0.5 + fade) * 0.5)
        }
        _ => None,
    });
    let need = needs.fold(2.0, f64::min).max(0.5);
    let field = terrain.heightfield.as_ref();
    let most = field.map_or(Terrain::PLAIN_SIDE, |field| field.ncols.max(field.nrows));
    let room = (MAX_HEIGHTFIELD_SIDE - 1) / most.saturating_sub(1).max(1);
    let factor = f64::from(terrain.size) / coarsest(terrain) as f64 / need;
    (factor.ceil() as usize).clamp(1, room.max(1))
}

/// The same ground with every cell cut into `factor` by `factor` of them. The new points are on the
/// two triangles of the old cell, so that nothing changes.
fn finer(field: &TerrainHeightfield, factor: usize) -> TerrainHeightfield {
    if factor < 2 {
        return field.clone();
    }
    let [ncols, nrows] = [field.ncols, field.nrows].map(|count| (count - 1) * factor + 1);
    let mut heights = Vec::with_capacity(ncols * nrows);
    for row in 0..nrows {
        let down = (row / factor).min(field.nrows - 2);
        let v = (row - down * factor) as f32 / factor as f32;
        for column in 0..ncols {
            let across = (column / factor).min(field.ncols - 2);
            let u = (column - across * factor) as f32 / factor as f32;
            let corner = |x: usize, z: usize| field.heights[(down + z) * field.ncols + across + x];
            heights.push(if u + v <= 1.0 {
                let at = corner(0, 0);
                at + (corner(1, 0) - at) * u + (corner(0, 1) - at) * v
            } else {
                let at = corner(1, 1);
                at + (corner(0, 1) - at) * (1.0 - u) + (corner(1, 0) - at) * (1.0 - v)
            });
        }
    }
    TerrainHeightfield {
        ncols,
        nrows,
        heights,
    }
}

/// A mix that is all of the first layer.
fn plain(side: usize, layers: usize) -> LayerMix {
    let mut shares = vec![0; side * side * layers];
    shares.iter_mut().step_by(layers).for_each(|s| *s = 255);
    LayerMix {
        ncols: side,
        nrows: side,
        shares,
    }
}

/// A mix with at least so many points along a side, unless it cannot have them.
fn finer_mix(mix: LayerMix, side: usize) -> LayerMix {
    let layers = mix.shares.len() / (mix.ncols * mix.nrows);
    let factor = |count: usize| {
        let cells = (count - 1).max(1);
        let room = (MAX_HEIGHTFIELD_SIDE - 1) / cells;
        (side - 1).div_ceil(cells).clamp(1, room.max(1))
    };
    let [fx, fz] = [factor(mix.ncols), factor(mix.nrows)];
    if fx == 1 && fz == 1 {
        return mix;
    }
    let (ncols, nrows) = ((mix.ncols - 1) * fx + 1, (mix.nrows - 1) * fz + 1);
    let mut shares = Vec::with_capacity(ncols * nrows * layers);
    for row in 0..nrows {
        let down = (row / fz).min(mix.nrows - 2);
        let v = row - down * fz;
        for column in 0..ncols {
            let across = (column / fx).min(mix.ncols - 2);
            let u = column - across * fx;
            let first = shares.len();
            let mut left = 255_usize;
            for layer in 0..layers {
                let corner = |x: usize, z: usize| {
                    let point = (down + z) * mix.ncols + across + x;
                    usize::from(mix.shares[point * layers + layer])
                };
                let above = corner(0, 0) * (fx - u) + corner(1, 0) * u;
                let below = corner(0, 1) * (fx - u) + corner(1, 1) * u;
                let share = ((above * (fz - v) + below * v) / (fx * fz)).min(left);
                left -= share;
                shares.push(share as u8);
            }
            // What rounding left over goes to the largest one.
            let point = &mut shares[first..];
            if let Some(largest) = point.iter_mut().max() {
                *largest += left as u8;
            }
        }
    }
    LayerMix {
        ncols,
        nrows,
        shares,
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;
    use foundation::vec::{DVec3, Vec3};

    use super::*;
    use crate::curve::Curve;
    use crate::land::Land;
    use crate::level_document::{GroundLayer, PathPoint, Road};

    fn road(lies: Lies, points: &[[f32; 3]]) -> Path {
        Path {
            points: points.iter().map(|at| PathPoint::new(*at)).collect(),
            road: Some(Road {
                paint: Some("Gravel".to_owned()),
                ..Road::new(lies)
            }),
            ..Path::default()
        }
    }

    fn hills(side: usize, size: f32) -> Terrain {
        let mut terrain = Terrain::flat(size);
        terrain.layers = ["Grass", "Gravel", "Rock"].map(GroundLayer::new).to_vec();
        let height = |i: usize| {
            let (x, z) = ((i % side) as f32, (i / side) as f32);
            3.0 * (x * 0.7).sin() + 2.0 * (z * 0.5).cos()
        };
        terrain.heightfield = Some(TerrainHeightfield {
            ncols: side,
            nrows: side,
            heights: (0..side * side).map(height).collect(),
        });
        terrain
    }

    fn laid(terrain: &Terrain, path: &Path) -> Terrain {
        let work = Groundwork::new(terrain, [(path, Transform::IDENTITY)]).unwrap();
        Arc::new(work).lay(terrain)
    }

    /// Height and shares at a point of the grid that is nearest to a place.
    fn at(terrain: &Terrain, x: f32, z: f32) -> (f32, Vec<u8>) {
        let field = terrain.heightfield.as_ref().unwrap();
        let mix = terrain.mix.as_ref().unwrap();
        let index =
            |count: usize, v: f32| ((v / terrain.size + 0.5) * (count - 1) as f32).round() as usize;
        let height = field.heights[index(field.nrows, z) * field.ncols + index(field.ncols, x)];
        let point = index(mix.nrows, z) * mix.ncols + index(mix.ncols, x);
        let layers = terrain.layers.len();
        (
            height,
            mix.shares[point * layers..(point + 1) * layers].to_vec(),
        )
    }

    #[test]
    fn ground_goes_where_the_road_is_and_stays_where_it_is_not() {
        let terrain = hills(65, 128.0);
        let path = road(Lies::Shape(6.0), &[[-50.0, 10.0, 0.0], [50.0, 20.0, 0.0]]);
        let after = laid(&terrain, &path);
        let sunk = SUNK as f32;
        for x in [-40.0_f32, -8.0, 0.0, 32.0] {
            let want = 15.0 + x * 0.1 - sunk;
            for z in [-2.0, 0.0, 2.0] {
                let (height, shares) = at(&after, x, z);
                assert!((height - want).abs() < 0.02, "{x} {z}: {height} {want}");
                if z == 0.0 {
                    assert_eq!(shares, [0, 255, 0], "{x} {z}");
                }
            }
            for z in [-24.0, 16.0, 40.0] {
                let (height, shares) = at(&after, x, z);
                let (old, _) = at(
                    &laid(&terrain, &road(Lies::Follow, &[[0.0; 3], [1.0; 3]])),
                    x,
                    z,
                );
                let field = terrain.heightfield.as_ref().unwrap();
                let index = |v: f32| ((v / 128.0 + 0.5) * 64.0).round() as usize;
                assert_eq!(height, field.heights[index(z) * 65 + index(x)]);
                assert_eq!(height, old);
                assert_eq!(shares, [255, 0, 0]);
            }
        }
        // The level itself knows nothing of it.
        assert_eq!(terrain, hills(65, 128.0));
    }

    #[test]
    fn a_road_that_follows_only_paints() {
        let terrain = hills(65, 128.0);
        let path = road(Lies::Follow, &[[-50.0, 90.0, -50.0], [50.0, 90.0, 50.0]]);
        let after = laid(&terrain, &path);
        assert_eq!(after.heightfield, terrain.heightfield);
        assert_eq!(at(&after, 10.0, 10.0).1, [0, 255, 0]);
        assert_eq!(at(&after, 10.0, 16.0).1, [255, 0, 0]);
        let mix = after.mix.unwrap();
        let sums = mix.shares.chunks(3);
        let sums = sums.map(|point| point.iter().map(|&s| u32::from(s)).sum::<u32>());
        assert!(sums.into_iter().all(|sum| sum == 255));
    }

    #[test]
    fn finer_ground_is_the_same_ground() {
        let terrain = hills(9, 40.0);
        let field = terrain.heightfield.unwrap();
        let finer = finer(&field, 4);
        assert_eq!((finer.ncols, finer.nrows), (33, 33));
        for row in 0..9 {
            for column in 0..9 {
                assert_eq!(
                    finer.heights[row * 4 * 33 + column * 4],
                    field.heights[row * 9 + column]
                );
            }
        }
        // The cells are cut from their second to their third corner.
        let [b, c] = [field.heights[1], field.heights[9]];
        assert!((finer.heights[2 * 33 + 2] - (b + c) * 0.5).abs() < 1e-5);

        let mix = LayerMix {
            ncols: 3,
            nrows: 2,
            shares: vec![255, 0, 0, 255, 100, 155, 0, 255, 128, 127, 1, 254],
        };
        let fine = finer_mix(mix.clone(), 9);
        assert_eq!((fine.ncols, fine.nrows), (9, 9));
        assert_eq!(fine.shares[..2], mix.shares[..2]);
        assert_eq!(fine.shares[8 * 2..9 * 2], mix.shares[4..6]);
        let mut sums = fine
            .shares
            .chunks(2)
            .map(|p| u32::from(p[0]) + u32::from(p[1]));
        assert!(sums.all(|sum| sum == 255));
    }

    #[test]
    fn large_ground_has_the_same_road_in_every_tile() {
        let mut terrain = Terrain::flat(1024.0);
        terrain.layers = ["Grass", "Gravel"].map(GroundLayer::new).to_vec();
        terrain.file = Some("hills".to_owned());
        assert!(
            Groundwork::new(&terrain, []).is_none(),
            "nobody has opened it"
        );
        let land = Land::flat(16, 2).unwrap();
        terrain.land = Some(land.clone());
        let path = road(
            Lies::Shape(4.0),
            &[[-300.0, 6.0, 10.0], [0.0, 9.0, -20.0], [300.0, 2.0, 40.0]],
        );
        let place = Transform::new(Vec3::new(5.0, 1.0, 0.0), Quat::IDENTITY, Vec3::ONE);
        let work = Arc::new(Groundwork::new(&terrain, [(&path, place)]).unwrap());
        let shaped = work.lay(&terrain).land.unwrap();
        assert_ne!(shaped, land);
        let curve = Curve::new(&path, DVec3::ONE);
        let points = |v: f64| (v + 512.0) * 2.0;
        for step in 0..40 {
            let at = curve.spot(curve.length() * f64::from(step) / 40.0).at
                + DVec3::from(place.translation);
            let height = shaped.height([points(at.x), points(at.z)]).unwrap();
            assert!((height - (at.y - SUNK)).abs() < 0.02, "{at:?} {height}");
            assert_eq!(land.height([points(at.x), points(at.z)]).unwrap(), 0.0);
        }
        // Tiles share the points at their borders, and so do levels.
        let tile = |level, column, row| shaped.tile(TileId { level, column, row }).unwrap();
        let (left, right) = (tile(0, 7, 7), tile(0, 8, 7));
        let mut moved = 0;
        for row in 0..TILE_POINTS {
            let ends = [TILE + 1, 1].map(|column| row * TILE_POINTS + column);
            assert_eq!(left.heights[ends[0]], right.heights[ends[1]]);
            moved += usize::from(left.heights[ends[0]] != 0.0);
        }
        assert!(moved > 5, "{moved}");
        let coarse = tile(1, 3, 3);
        for i in 0..=TILE / 2 {
            // The lower half of it.
            let [far, near] = [2 * i, TILE / 2 + i].map(|row| (row + 1) * TILE_POINTS);
            let (far, near) = (far + 1 + TILE, near + 1 + TILE);
            assert_eq!(left.heights[far], coarse.heights[near], "{i}");
        }
        // A narrow road is still there from far away, but weaker.
        let far = tile(1, 3, 3);
        assert!(
            far.shares
                .iter()
                .skip(1)
                .step_by(2)
                .any(|share| *share > 100)
        );

        // Another road changes only the tiles below it.
        let changed = shaped.differences(&land);
        assert!(
            !changed.is_empty() && changed.len() < 60,
            "{}",
            changed.len()
        );
        for id in &changed {
            let [low, high] = shaped.span(*id);
            let tile = shaped.tile(*id).unwrap();
            let span = tile.span();
            assert!(low <= span[0] && high >= span[1], "{id:?}");
        }
        assert!(shaped.differences(&shaped.clone()).is_empty());
        let same = Groundwork::new(&terrain, [(&path, place)]).unwrap();
        assert_eq!(*work, same);
        assert!(
            shaped
                .differences(&Arc::new(same).lay(&terrain).land.unwrap())
                .is_empty()
        );
    }
}
