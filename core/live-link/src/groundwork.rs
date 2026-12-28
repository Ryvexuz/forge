//! What roads and rivers do to the ground below them.
//!
//! The ground of a level stays as it was made. Whoever shows it or walks on it asks for it with the
//! roads in it, and so a road can move and the ground closes behind it. Large ground is worked on
//! tile by tile, when somebody needs one.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use foundation::transform::Transform;

use crate::curve::Way;
use crate::land::{LandTile, TILE, TILE_POINTS, TileId};
use crate::level::TerrainHeightfield;
use crate::level_document::{
    LayerMix, Lies, MAX_HEIGHTFIELD_SIDE, Path, Terrain, Water, WaterKind,
};
use crate::water;

/// Metres that the ground lies below the surface of a road, so that it never comes through.
const SUNK: f64 = 0.06;
/// Metres that the banks of a river are above its water at its sides.
const BANK: f64 = 0.1;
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
/// Places on a road are rounded to so many parts of a metre. When one point of a path moves, the
/// places beyond its neighbours are then the very same as before.
const FINEST: f64 = (1 << 20) as f64;

/// Smallest and largest x and z.
type Area = [[f64; 2]; 2];

/// A path that may change the ground.
#[derive(Clone, Copy, Debug)]
pub struct GroundPath<'a> {
    pub path: &'a Path,
    /// What flows along it.
    pub water: Option<&'a Water>,
    pub place: Transform,
}

/// One road or river as the ground knows it.
struct Lane {
    /// What it was made from.
    path: Path,
    place: Transform,
    steps: Vec<Step>,
    /// Smallest and largest x and z of every [`BUNCH`] of steps, with all that they reach.
    boxes: Vec<Area>,
    shapes: Option<Shapes>,
    /// Index of a layer, and metres beyond the sides of the road.
    paints: Option<(usize, f64)>,
}

#[derive(PartialEq)]
struct Shapes {
    /// Metres beyond the sides that go with the road, and metres after that back to the ground.
    full: f64,
    fade: f64,
    /// Metres below the road.
    sunk: f64,
    /// Metres that the middle of a river is deep. Towards its sides it gets shallow.
    deep: Option<f64>,
}

/// From one place on a road to the next.
#[derive(Clone, Copy, PartialEq)]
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
            && self.shapes == other.shapes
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

fn rounded(value: f64) -> f64 {
    (value * FINEST).round() / FINEST
}

fn mix([from, to]: [f64; 2], part: f64) -> f64 {
    from + (to - from) * part
}

/// Whether an area, with `more` metres around it, has any place between these.
fn meets([from, to]: &Area, low: [f64; 2], high: [f64; 2], more: f64) -> bool {
    (0..2).all(|axis| from[axis] - more <= high[axis] && to[axis] + more >= low[axis])
}

/// Every triangle of the ground that is partly below a road goes with it as a whole. It reaches so
/// far.
fn beside(cell: f64) -> f64 {
    cell * std::f64::consts::SQRT_2
}

/// Where two lists begin and end to differ, in each of them.
fn differ<T: PartialEq>(a: &[T], b: &[T]) -> ([usize; 2], [usize; 2]) {
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let ends = a[same..].iter().rev().zip(b[same..].iter().rev());
    let ends = ends.take_while(|(a, b)| a == b).count();
    ([same, a.len() - ends], [same, b.len() - ends])
}

/// The points from `low` to `high`, and one more at each end.
fn within(points: &[f64], low: f64, high: f64) -> Range<usize> {
    let first = points.partition_point(|at| *at < low).saturating_sub(1);
    let last = points.partition_point(|at| *at <= high) + 1;
    first..last.min(points.len())
}

impl Lane {
    /// `None` for a path without a road, or with one that leaves the ground alone.
    fn road(path: &Path, place: Transform, terrain: &Terrain, cell: f64) -> Option<Self> {
        let road = path.road.as_ref()?;
        let wider = f64::from(road.wider);
        let beside = beside(cell);
        let shapes = match road.lies {
            Lies::Shape(fade) => Some(Shapes {
                full: wider + beside,
                fade: f64::from(fade),
                sunk: if road.surface.is_some() { SUNK } else { 0.0 },
                deep: None,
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
                let [x, y, z] = spot.at.to_array().map(rounded);
                let half = rounded(spot.width * 0.5 * level);
                ([x, z], y, half, rounded(right.y / level))
            })
            .collect();
        Some(Self::along(path, place, &spots, shapes, paints))
    }

    /// The bed of a river. `None` for water that leaves the ground alone.
    fn bed(path: &Path, water: &Water, place: Transform, cell: f64) -> Option<Self> {
        let WaterKind::River { bed: Some(fade) } = water.kind else {
            return None;
        };
        let banks = water::Basin::banks(path, place, LONGEST);
        let spots: Vec<_> = (banks.into_iter())
            .map(|bank| {
                let [x, y, z] = bank.at.to_array().map(rounded);
                ([x, z], y, rounded(bank.half), 0.0)
            })
            .collect();
        let shapes = Shapes {
            full: beside(cell),
            fade: f64::from(fade),
            sunk: 0.0,
            deep: Some(f64::from(water.deep)),
        };
        Some(Self::along(path, place, &spots, Some(shapes), None))
    }

    /// `spots` are places by x and z, how high they are, half of the width and the tilt there.
    fn along(
        path: &Path,
        place: Transform,
        spots: &[([f64; 2], f64, f64, f64)],
        shapes: Option<Shapes>,
        paints: Option<(usize, f64)>,
    ) -> Self {
        let steps: Vec<Step> = (spots.windows(2))
            .map(|ends| {
                let [(a, low, half_a, tilt_a), (b, high, half_b, tilt_b)] = [ends[0], ends[1]];
                Step {
                    from: a,
                    way: [b[0] - a[0], b[1] - a[1]],
                    height: [low, high],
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
        lane.boxes = lane.boxes_of(&lane.steps);
        lane
    }

    /// What some of the steps reach, for every [`BUNCH`] of them.
    fn boxes_of(&self, steps: &[Step]) -> Vec<Area> {
        let most = self.beyond();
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
        steps.chunks(BUNCH).map(boxed).collect()
    }

    /// Where the ground may differ if this road is there instead of another one.
    fn changes(&self, old: &Self, out: &mut Vec<Area>) {
        if self.shapes != old.shapes || self.paints != old.paints {
            out.extend(self.boxes.iter().chain(&old.boxes));
            return;
        }
        let (new, old_steps) = (&self.steps, &old.steps);
        let ([before, after], [_, after_old]) = differ(new, old_steps);
        out.extend(self.boxes_of(&new[before..after]));
        out.extend(old.boxes_of(&old_steps[before..after_old]));
    }

    /// Metres beyond the sides of the road that anything changes.
    fn beyond(&self) -> f64 {
        let shapes = self.shapes.as_ref().map_or(0.0, |s| s.full + s.fade);
        // Points far from each other share what lies between them.
        shapes.max(self.paints.map_or(0.0, |(_, wider)| wider + 1.0))
    }

    /// Whether anything between these places may change. `more` is added around it.
    fn touches(&self, low: [f64; 2], high: [f64; 2], more: f64) -> bool {
        self.boxes.iter().any(|area| meets(area, low, high, more))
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
            let to = match shapes.deep {
                Some(deep) => {
                    let side = (away / half.max(1e-6)).min(1.0);
                    height + BANK - (deep + BANK) * (1.0 - side * side)
                }
                None => height - shapes.sunk,
            };
            let old = f64::from(heights[index]);
            heights[index] = (old + (to - old) * share) as f32;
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
        let shapes = self.shapes.as_ref()?;
        let (more, full) = (self.beyond(), shapes.full);
        let (below, above) = match shapes.deep {
            Some(deep) => (deep, BANK),
            None => (SUNK, 0.0),
        };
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
            let least = step.height[0].min(step.height[1]) - lean - below;
            let most = step.height[0].max(step.height[1]) + lean + above;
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
        paths: impl IntoIterator<Item = GroundPath<'a>>,
    ) -> Option<Self> {
        let size = f64::from(terrain.size);
        let paths: Vec<_> = paths.into_iter().collect();
        let cell = match (&terrain.file, &terrain.land) {
            (_, Some(land)) => size / land.cells() as f64,
            (Some(_), None) => return None,
            (None, None) => {
                let factor = factor_for(terrain, &paths);
                size / (coarsest(terrain) * factor) as f64
            }
        };
        let mut lanes = Vec::new();
        for GroundPath { path, water, place } in paths {
            lanes.extend(water.and_then(|water| Lane::bed(path, water, place, cell)));
            lanes.extend(Lane::road(path, place, terrain, cell));
        }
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
            let field = out.settle();
            *field = finer(field, self.factor(terrain));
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
            let mut mix = match &terrain.mix {
                Some(mix) => finer_mix(mix, self.mix_side()),
                None => plain(self.mix_side(), layers),
            };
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

    /// How many times finer the ground has to be than it is stored.
    fn factor(&self, terrain: &Terrain) -> usize {
        (self.size / (self.cell * coarsest(terrain) as f64)).round() as usize
    }

    /// Points of the mix along a side at least, unless that is too many.
    fn mix_side(&self) -> usize {
        ((self.size / MIX_STEP).ceil() as usize + 1).min(MAX_HEIGHTFIELD_SIDE)
    }

    /// Where the ground may differ if these roads are there instead of others.
    fn changes(&self, old: &Self) -> Vec<Area> {
        let mut out = Vec::new();
        if self.lanes.len() == old.lanes.len() {
            for (new, old) in self.lanes.iter().zip(&old.lanes) {
                new.changes(old, &mut out);
            }
            return out;
        }
        let ([first, last], [_, last_old]) = differ(&self.lanes, &old.lanes);
        let changed = self.lanes[first..last].iter();
        for lane in changed.chain(&old.lanes[first..last_old]) {
            out.extend(&lane.boxes);
        }
        out
    }

    /// As [`Self::lay`], but quicker when little has changed: `shown` is what other roads made of
    /// the very same ground.
    pub fn lay_again(self: &Arc<Self>, terrain: &Terrain, old: &Self, shown: &Terrain) -> Terrain {
        let does = |work: &Self| {
            let shapes = work.lanes.iter().any(|lane| lane.shapes.is_some());
            let paints = work.lanes.iter().any(|lane| lane.paints.is_some());
            (shapes, paints)
        };
        let same = (self.size, self.cell, does(self)) == (old.size, old.cell, does(old));
        if terrain.land.is_some() || !same {
            return self.lay(terrain);
        }
        let mut out = shown.clone();
        let areas = self.changes(old);
        if let (true, Some(field)) = (does(self).0, &mut out.heightfield) {
            let stored = settled(terrain);
            let factor = self.factor(terrain);
            let axes = [field.ncols, field.nrows].map(|count| self.even(count));
            for [low, high] in &areas {
                let columns = within(&axes[0], low[0], high[0]);
                let rows = within(&axes[1], low[1], high[1]);
                let points = Points {
                    x: &axes[0][columns.clone()],
                    z: &axes[1][rows.clone()],
                };
                let mut part = finer_part(&stored, factor, columns.clone(), rows.clone());
                for lane in &self.lanes {
                    lane.shape(&points, &mut part);
                }
                put_back(&mut field.heights, field.ncols, &part, columns, rows, 1);
            }
        }
        let layers = out.layers.len();
        if let (true, Some(mix)) = (layers > 1 && does(self).1, &mut out.mix) {
            let axes = [mix.ncols, mix.nrows].map(|count| self.even(count));
            let cell = self.size / (mix.ncols - 1) as f64;
            for [low, high] in &areas {
                let columns = within(&axes[0], low[0] - cell, high[0] + cell);
                let rows = within(&axes[1], low[1] - cell, high[1] + cell);
                let points = Points {
                    x: &axes[0][columns.clone()],
                    z: &axes[1][rows.clone()],
                };
                let mut part = match &terrain.mix {
                    Some(stored) => {
                        let factors = mix_factors(stored, self.mix_side());
                        finer_mix_part(stored, factors, columns.clone(), rows.clone())
                    }
                    None => first_layer(columns.len() * rows.len(), layers),
                };
                for lane in &self.lanes {
                    lane.paint(&points, cell, layers, &mut part);
                }
                put_back(&mut mix.shares, mix.ncols, &part, columns, rows, layers);
            }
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
        self.changes(other)
            .iter()
            .any(|area| meets(area, low, high, more))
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

/// How many times finer the ground has to be for these roads and rivers.
fn factor_for(terrain: &Terrain, paths: &[GroundPath<'_>]) -> usize {
    let narrow = |path: &Path| {
        let widths = path.points.iter().map(|point| point.width);
        let widths = widths.map(|width| width.unwrap_or(path.width));
        f64::from(widths.fold(f32::INFINITY, f32::min))
    };
    let roads = paths.iter().filter_map(|GroundPath { path, .. }| {
        let Lies::Shape(fade) = path.road.as_ref()?.lies else {
            return None;
        };
        Some((narrow(path) * 0.5 + f64::from(fade)) * 0.5)
    });
    // A river needs a few points across to be round.
    let rivers = paths.iter().filter(|p| p.water.is_some_and(Water::digs));
    let rivers = rivers.map(|river| narrow(river.path) * 0.25);
    let needs = roads.chain(rivers);
    let need = needs.fold(2.0, f64::min).max(0.5);
    let field = terrain.heightfield.as_ref();
    let most = field.map_or(Terrain::PLAIN_SIDE, |field| field.ncols.max(field.nrows));
    let room = (MAX_HEIGHTFIELD_SIDE - 1) / most.saturating_sub(1).max(1);
    let factor = f64::from(terrain.size) / coarsest(terrain) as f64 / need;
    (factor.ceil() as usize).clamp(1, room.max(1))
}

/// The stored heights, with the round strokes in them.
fn settled(terrain: &Terrain) -> Cow<'_, TerrainHeightfield> {
    match &terrain.heightfield {
        Some(field) if terrain.stamps.is_empty() => Cow::Borrowed(field),
        _ => Cow::Owned(terrain.clone().settle().clone()),
    }
}

/// Puts a part of a grid back to where it belongs. Each point has so many values.
fn put_back<T: Copy>(
    grid: &mut [T],
    ncols: usize,
    part: &[T],
    columns: Range<usize>,
    rows: Range<usize>,
    values: usize,
) {
    let wide = columns.len() * values;
    for (row, part) in rows.zip(part.chunks_exact(wide.max(1))) {
        let first = (row * ncols + columns.start) * values;
        grid[first..first + wide].copy_from_slice(part);
    }
}

/// The same ground with every cell cut into `factor` by `factor` of them. The new points are on the
/// two triangles of the old cell, so that nothing changes.
fn finer(field: &TerrainHeightfield, factor: usize) -> TerrainHeightfield {
    if factor < 2 {
        return field.clone();
    }
    let [ncols, nrows] = [field.ncols, field.nrows].map(|count| (count - 1) * factor + 1);
    TerrainHeightfield {
        ncols,
        nrows,
        heights: finer_part(field, factor, 0..ncols, 0..nrows),
    }
}

/// Some columns and rows of [`finer`].
fn finer_part(
    field: &TerrainHeightfield,
    factor: usize,
    columns: Range<usize>,
    rows: Range<usize>,
) -> Vec<f32> {
    let mut heights = Vec::with_capacity(columns.len() * rows.len());
    for row in rows {
        if factor < 2 {
            let first = row * field.ncols;
            heights.extend(&field.heights[first + columns.start..first + columns.end]);
            continue;
        }
        let down = (row / factor).min(field.nrows - 2);
        let v = (row - down * factor) as f32 / factor as f32;
        for column in columns.clone() {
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
    heights
}

/// So many points that are all of the first layer.
fn first_layer(points: usize, layers: usize) -> Vec<u8> {
    let mut shares = vec![0; points * layers];
    shares.iter_mut().step_by(layers).for_each(|s| *s = 255);
    shares
}

/// A mix that is all of the first layer.
fn plain(side: usize, layers: usize) -> LayerMix {
    LayerMix {
        ncols: side,
        nrows: side,
        shares: first_layer(side * side, layers),
    }
}

/// How many times finer a mix has to be, across and down, for at least so many points along a side.
fn mix_factors(mix: &LayerMix, side: usize) -> [usize; 2] {
    [mix.ncols, mix.nrows].map(|count| {
        let cells = (count - 1).max(1);
        let room = (MAX_HEIGHTFIELD_SIDE - 1) / cells;
        (side - 1).div_ceil(cells).clamp(1, room.max(1))
    })
}

/// A mix with at least so many points along a side, unless it cannot have them.
fn finer_mix(mix: &LayerMix, side: usize) -> LayerMix {
    let factors = mix_factors(mix, side);
    if factors == [1, 1] {
        return mix.clone();
    }
    let ncols = (mix.ncols - 1) * factors[0] + 1;
    let nrows = (mix.nrows - 1) * factors[1] + 1;
    LayerMix {
        ncols,
        nrows,
        shares: finer_mix_part(mix, factors, 0..ncols, 0..nrows),
    }
}

/// Some columns and rows of [`finer_mix`].
fn finer_mix_part(
    mix: &LayerMix,
    [fx, fz]: [usize; 2],
    columns: Range<usize>,
    rows: Range<usize>,
) -> Vec<u8> {
    let layers = mix.shares.len() / (mix.ncols * mix.nrows);
    let mut shares = Vec::with_capacity(columns.len() * rows.len() * layers);
    for row in rows {
        if [fx, fz] == [1, 1] {
            let first = row * mix.ncols;
            let [from, to] = [columns.start, columns.end].map(|column| (first + column) * layers);
            shares.extend(&mix.shares[from..to]);
            continue;
        }
        let down = (row / fz).min(mix.nrows - 2);
        let v = row - down * fz;
        for column in columns.clone() {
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
    shares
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

    fn of(path: &Path) -> GroundPath<'_> {
        GroundPath {
            path,
            water: None,
            place: Transform::IDENTITY,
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
        let work = Groundwork::new(terrain, [of(path)]).unwrap();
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
    fn a_river_lies_in_a_bed_between_its_banks() {
        let terrain = hills(65, 128.0);
        let path = Path {
            road: None,
            width: 12.0,
            ..road(Lies::Free, &[[-50.0, 3.0, 0.0], [50.0, 1.0, 0.0]])
        };
        let mut water = Water::new(WaterKind::River { bed: Some(5.0) });
        water.deep = 2.5;
        let laid = |water: &Water| {
            let river = GroundPath {
                water: Some(water),
                ..of(&path)
            };
            Some(Arc::new(Groundwork::new(&terrain, [river])?).lay(&terrain))
        };
        let after = laid(&water).unwrap();
        let height = |terrain: &Terrain, x: f32, z: f32| {
            let field = terrain.heightfield.as_ref().unwrap();
            let count = (field.ncols - 1) as f32;
            let [column, row] = [x, z].map(|v| ((v / 128.0 + 0.5) * count).round() as usize);
            field.heights[row * field.ncols + column]
        };
        for x in [-32.0, 0.0, 16.0, 40.0] {
            let surface = 2.0 - x * 0.02;
            assert!(
                (height(&after, x, 0.0) - (surface - 2.5)).abs() < 0.02,
                "{x}"
            );
            // From one bank to the other it is round.
            for z in [-4.0_f32, -2.0, 2.0, 4.0] {
                let deep = surface - height(&after, x, z);
                let round = 2.6 * (1.0 - (z / 6.0).powi(2)) - 0.1;
                assert!((deep - round).abs() < 0.02, "{x} {z}: {deep}");
            }
            // The banks keep the water in, and what is far away stays.
            for z in [-6.0, 6.0] {
                let above = height(&after, x, z) - surface;
                assert!((above - 0.1).abs() < 0.02, "{x} {z}: {above}");
            }
            for z in [-24.0, 24.0] {
                assert_eq!(height(&after, x, z), height(&terrain, x, z), "{x} {z}");
            }
        }
        water.kind = WaterKind::River { bed: None };
        assert!(laid(&water).is_none());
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
        let fine = finer_mix(&mix, 9);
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
        let work =
            Arc::new(Groundwork::new(&terrain, [GroundPath { place, ..of(&path) }]).unwrap());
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
        let same = Groundwork::new(&terrain, [GroundPath { place, ..of(&path) }]).unwrap();
        assert_eq!(*work, same);
        assert!(
            shaped
                .differences(&Arc::new(same).lay(&terrain).land.unwrap())
                .is_empty()
        );
    }

    #[test]
    fn only_what_a_moved_point_reaches_is_laid_again() {
        let mut terrain = hills(65, 512.0);
        let long: Vec<[f32; 3]> = (0..12)
            .map(|i| [i as f32 * 40.0 - 220.0, 5.0, (i % 3) as f32 * 15.0])
            .collect();
        let across = [[30.0, 8.0, -200.0], [35.0, 4.0, 0.0], [20.0, 6.0, 200.0]];
        let paths = [
            road(Lies::Shape(6.0), &long),
            road(Lies::Shape(3.0), &across),
        ];
        let work = |terrain: &Terrain, paths: &[Path]| {
            Arc::new(Groundwork::new(terrain, paths.iter().map(of)).unwrap())
        };
        let mut moved = paths.clone();
        moved[0].points[5].at = [-15.0, 9.0, 40.0];
        let mut wide = paths.clone();
        wide[1].width = 9.0;
        let mut leveled = paths.clone();
        leveled[0].points.remove(3);
        let fewer = paths[..1].to_vec();
        let mut more = moved.to_vec();
        more.insert(
            1,
            road(Lies::Shape(6.0), &[[-90.0, 1.0, -90.0], [90.0, 2.0, 90.0]]),
        );
        // With heights as fine as the road needs them, without, and with a mix of its own.
        for painted in [false, true] {
            if painted {
                let shares =
                    (0..33 * 33).flat_map(|i| [(i % 200) as u8, 55, 200 - (i % 200) as u8]);
                terrain.mix = Some(LayerMix {
                    ncols: 33,
                    nrows: 33,
                    shares: shares.collect(),
                });
            }
            let old = work(&terrain, &paths);
            let shown = old.lay(&terrain);
            let all = [&moved[..], &wide, &leveled, &fewer, &more];
            for (n, paths) in all.into_iter().enumerate() {
                let new = work(&terrain, paths);
                let fresh = new.lay(&terrain);
                assert!(fresh != shown, "{painted} {n}");
                assert!(
                    new.lay_again(&terrain, &old, &shown) == fresh,
                    "{painted} {n}"
                );
            }
            // The rest of the road is not touched.
            let changes = work(&terrain, &moved).changes(&old);
            let least = changes.iter().map(|[from, _]| from[0]).fold(0.0, f64::min);
            let most = changes.iter().map(|[_, to]| to[0]).fold(0.0, f64::max);
            assert!((-130.0..-90.0).contains(&least), "{least}");
            assert!((60.0..105.0).contains(&most), "{most}");
        }
    }
}
