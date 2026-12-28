//! Shaping the terrain of a level with brushes.
//!
//! A stroke works like a handle drag: the level shows it as it happens, and
//! [`LevelEditor::finish_stroke`] keeps it as one undo step. Everything is in
//! metres, and the same strokes always give the same ground.

use foundation::intersect::{DRay, DTriangle, dray_triangle};
use foundation::rng::SplitMix64;
use foundation::vec::DVec3;
use live_link::level::TerrainHeightfield;
use live_link::level_document::{
    Clearing, MAX_CLEARING, MAX_CLEARINGS, MAX_HEIGHTFIELD_SIDE, Terrain,
};

use super::land::{Window, meet_land};
use super::paint::Painting;
use super::shapes::without_cracks;
use super::{EditError, LevelEditor, refused};

/// How the effect fades from the middle of the brush to its edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Falloff {
    #[default]
    Smooth,
    Linear,
    /// Round like a dome, steep at the edge.
    Dome,
    /// Pointed in the middle.
    Peak,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brush {
    pub radius: f64,
    /// The part of the radius with the full effect, 0 to 1.
    pub hardness: f64,
    pub falloff: Falloff,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            radius: 6.0,
            hardness: 0.0,
            falloff: Falloff::Smooth,
        }
    }
}

impl Brush {
    /// The effect at a distance from the middle, 0 to 1.
    pub fn weight(&self, distance: f64) -> f64 {
        let hard = self.hardness.clamp(0.0, 1.0) * self.radius;
        if distance <= hard {
            return 1.0;
        }
        if distance >= self.radius {
            return 0.0;
        }
        let near = 1.0 - (distance - hard) / (self.radius - hard);
        match self.falloff {
            Falloff::Smooth => near * near * (3.0 - 2.0 * near),
            Falloff::Linear => near,
            Falloff::Dome => (near * (2.0 - near)).sqrt(),
            Falloff::Peak => near * near,
        }
    }
}

/// What a brush does. Rates are for the middle of the brush.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tool {
    /// Metres a second, downwards if negative.
    Raise { rate: f64 },
    /// Evens out bumps. A higher rate works faster.
    Smooth { rate: f64 },
    /// Pulls the ground to a height, or to where the stroke began.
    Flatten { rate: f64, height: Option<f64> },
    /// Adds bumps about `size` metres wide, by up to `rate` metres a second.
    Noise { rate: f64, size: f64 },
    /// Rain that carries ground downhill. `rate` is drops a second on each
    /// square metre.
    Rain { rate: f64 },
    /// Covers the ground with the layer of this index. `amount` is the share it
    /// goes to, so 0 takes the layer away again.
    Paint {
        layer: usize,
        rate: f64,
        amount: f64,
    },
    /// Softens the borders between painted layers.
    Blend { rate: f64 },
    /// Loose ground slides until no slope is steeper than `angle`, in
    /// radians.
    Slide { rate: f64, angle: f64 },
    /// Takes the ground away, or puts it back with `open` false. Only large ground can have holes.
    Hole { open: bool },
    /// Keeps plants away, or lets them grow again. With the index of a kind only those.
    Clear { plant: Option<usize>, grow: bool },
}

impl Tool {
    /// The name of the undo step.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Raise { rate } if *rate < 0.0 => "Lower Ground",
            Self::Raise { .. } => "Raise Ground",
            Self::Smooth { .. } => "Smooth Ground",
            Self::Flatten { .. } => "Flatten Ground",
            Self::Noise { .. } => "Roughen Ground",
            Self::Rain { .. } => "Erode Ground",
            Self::Slide { .. } => "Settle Ground",
            Self::Paint { .. } => "Paint Ground",
            Self::Blend { .. } => "Blend Ground",
            Self::Hole { open: true } => "Cut Hole",
            Self::Hole { open: false } => "Fill Hole",
            Self::Clear { grow: false, .. } => "Clear Plants",
            Self::Clear { grow: true, .. } => "Let Plants Grow",
        }
    }

    fn check(&self) -> Result<(), EditError> {
        let numbers = match *self {
            Self::Raise { rate }
            | Self::Smooth { rate }
            | Self::Rain { rate }
            | Self::Blend { rate } => [rate, 0.0],
            Self::Paint { rate, amount, .. } => [rate, amount],
            Self::Flatten { rate, height } => [rate, height.unwrap_or(0.0)],
            Self::Noise { rate, size } => [rate, size],
            Self::Slide { rate, angle } => [rate, angle],
            Self::Hole { .. } | Self::Clear { .. } => [0.0; 2],
        };
        if !numbers.iter().all(|n| n.is_finite()) {
            return refused("the brush settings are not numbers");
        }
        let fits = match *self {
            Self::Raise { .. }
            | Self::Noise { size: 0.01.., .. }
            | Self::Hole { .. }
            | Self::Clear { .. } => true,
            Self::Noise { .. } => false,
            Self::Slide { rate, angle } => rate >= 0.0 && (0.0..1.55).contains(&angle),
            Self::Paint { rate, amount, .. } => rate >= 0.0 && (0.0..=1.0).contains(&amount),
            Self::Smooth { rate }
            | Self::Flatten { rate, .. }
            | Self::Rain { rate }
            | Self::Blend { rate } => rate >= 0.0,
        };
        if fits {
            Ok(())
        } else {
            refused("the brush settings are out of range")
        }
    }
}

/// Most drops of rain in one step, so a huge brush stays usable.
const MAX_DROPS: f64 = 20_000.0;
/// No ground is higher or lower than this, in metres.
const HIGHEST: f64 = 100_000.0;
pub(super) const NOT_OPEN: &str = "the file of the ground could not be opened";
pub(super) const FIXED: &str = "the number of points of large ground cannot be changed";

fn check_land_tool(terrain: &Terrain, tool: &Tool) -> Result<(), EditError> {
    let layers = terrain.layers.len();
    match tool {
        _ if terrain.land.is_none() => refused(NOT_OPEN),
        Tool::Paint { .. } | Tool::Blend { .. } if layers == 0 => {
            refused("the ground has no layers to paint with")
        }
        Tool::Paint { layer, .. } if *layer >= layers => refused("the ground has no such layer"),
        _ => Ok(()),
    }
}

pub(super) struct Stroke {
    before: Terrain,
    pub brush: Brush,
    pub tool: Tool,
    last: Option<[f64; 2]>,
    rng: SplitMix64,
    seed: u64,
    /// Set for tools that paint and do not shape.
    painting: Option<Painting>,
    /// The part of large ground that the brush works on.
    pub window: Option<Window>,
    /// Why the stroke cannot go on.
    problem: Option<String>,
}

/// The places between two others where a brush touches the ground.
fn dabs(from: [f64; 2], at: [f64; 2], radius: f64) -> Vec<[f64; 2]> {
    let way = [at[0] - from[0], at[1] - from[1]];
    let count = (way[0].hypot(way[1]) / (radius * 0.25))
        .ceil()
        .clamp(1.0, 256.0);
    (1..=count as u32)
        .map(|dab| {
            let part = f64::from(dab) / count;
            [from[0] + way[0] * part, from[1] + way[1] * part]
        })
        .collect()
}

/// Keeps plants away from a place, unless they are already.
fn clear(
    all: &mut Vec<Clearing>,
    at: [f32; 2],
    radius: f32,
    of: Option<&String>,
) -> Result<(), String> {
    let radius = radius.min(MAX_CLEARING);
    // What a brush adds on its way overlaps a lot.
    let known = all.iter().any(|clearing| {
        let away = (clearing.at[0] - at[0]).hypot(clearing.at[1] - at[1]);
        away + radius <= clearing.radius + radius * 0.3
            && (clearing.of.is_none() || clearing.of.as_ref() == of)
    });
    if known {
        return Ok(());
    }
    if all.len() == MAX_CLEARINGS {
        return Err(format!("a level has at most {MAX_CLEARINGS} clearings"));
    }
    let of = of.cloned();
    all.push(Clearing { at, radius, of });
    Ok(())
}

/// Takes the clearings away that have their middle there, and larger ones when the brush
/// is in their inner half.
fn grow_again(all: &mut Vec<Clearing>, at: [f32; 2], radius: f32, of: Option<&String>) {
    all.retain(|clearing| {
        let away = (clearing.at[0] - at[0]).hypot(clearing.at[1] - at[1]);
        away > radius.max(clearing.radius * 0.5) || (of.is_some() && clearing.of.as_ref() != of)
    });
}

impl LevelEditor {
    /// Start shaping the ground. Follow with [`Self::stroke_to`], then
    /// [`Self::finish_stroke`] or [`Self::cancel_stroke`].
    pub fn begin_stroke(&mut self, brush: Brush, tool: Tool) -> Result<(), EditError> {
        // Each step of the history gets its own noise and rain.
        self.begin_stroke_with(brush, tool, self.next_step)
    }

    /// As [`Self::begin_stroke`]. The same seed gives the same noise and rain, and with the same
    /// work the same ground.
    pub fn begin_stroke_with(
        &mut self,
        brush: Brush,
        tool: Tool,
        seed: u64,
    ) -> Result<(), EditError> {
        self.cancel_live();
        tool.check()?;
        if !(brush.radius.is_finite() && brush.radius > 0.0 && brush.hardness.is_finite()) {
            return refused("the brush needs a radius");
        }
        let Some(terrain) = &mut self.level.terrain else {
            return refused("the level has no terrain");
        };
        let before = terrain.clone();
        let painting = match tool {
            Tool::Clear { plant, .. } => {
                if terrain.plants.len() <= plant.unwrap_or(0) {
                    return refused("the ground has no such plants");
                }
                None
            }
            _ if terrain.file.is_some() => {
                check_land_tool(terrain, &tool)?;
                None
            }
            Tool::Hole { .. } => return refused("only large ground can have holes"),
            Tool::Paint { .. } | Tool::Blend { .. } => Some(Painting::new(terrain, &tool)?),
            _ => {
                terrain.settle();
                None
            }
        };
        self.stroke = Some(Stroke {
            before,
            brush,
            tool,
            last: None,
            rng: SplitMix64::new(seed),
            seed,
            painting,
            window: None,
            problem: None,
        });
        self.moment += 1;
        Ok(())
    }

    /// The seed of the stroke that is being made.
    pub fn stroke_seed(&self) -> Option<u64> {
        self.stroke.as_ref().map(|stroke| stroke.seed)
    }

    pub fn stroking(&self) -> bool {
        self.stroke.is_some()
    }

    /// Bring the brush to `x`, `z` over `seconds`. Call it with the same place
    /// while the brush rests there. Returns the ground that may have changed,
    /// from its least to its greatest `x` and `z`.
    pub fn stroke_to(&mut self, at: [f64; 2], seconds: f64) -> Option<[[f64; 2]; 2]> {
        let stroke = self.stroke.as_mut()?;
        let terrain = self.level.terrain.as_mut()?;
        self.moment += 1;
        if !(at.iter().all(|v| v.is_finite()) && seconds.is_finite() && seconds > 0.0) {
            return None;
        }
        let size = f64::from(terrain.size);
        let from = stroke.last.replace(at).unwrap_or(at);
        let radius = stroke.brush.radius;
        let dabs = dabs(from, at, radius);
        let seconds = seconds / dabs.len() as f64;
        let cell = if let Tool::Clear { plant, grow } = stroke.tool {
            let of = plant.and_then(|index| terrain.plants.get(index));
            let of = of.map(|plant| plant.name.clone());
            for place in dabs {
                let place = place.map(|v| v as f32);
                if grow {
                    grow_again(&mut terrain.clearings, place, radius as f32, of.as_ref());
                } else if let Err(problem) =
                    clear(&mut terrain.clearings, place, radius as f32, of.as_ref())
                {
                    stroke.problem = Some(problem);
                }
            }
            [0.0; 2]
        } else if let Some(land) = &mut terrain.land {
            if stroke.problem.is_some() {
                return None;
            }
            let cell = size / land.cells() as f64;
            stroke.problem = Window::stroke(stroke, land, cell, &dabs, seconds).err();
            [cell; 2]
        } else if let Some(mut painting) = stroke.painting.take() {
            for place in dabs {
                painting.dab(&stroke.brush, &stroke.tool, place, seconds);
            }
            painting.write(terrain.mix.as_mut()?, from, at, radius);
            stroke.painting.insert(painting).points.cell
        } else {
            let mut grid = Grid::new(terrain.heightfield.as_mut()?, size);
            for place in dabs {
                grid.dab(stroke, place, seconds);
            }
            grid.points.cell
        };
        // Rain and slides move ground between neighbours.
        let reach = radius + 2.0 * cell[0].max(cell[1]);
        Some([
            [from[0].min(at[0]) - reach, from[1].min(at[1]) - reach],
            [from[0].max(at[0]) + reach, from[1].max(at[1]) + reach],
        ])
    }

    pub fn cancel_stroke(&mut self) {
        if let Some(stroke) = self.stroke.take() {
            self.moment += 1;
            self.level.terrain = Some(stroke.before);
        }
    }

    /// Keep the stroke as one undo step.
    pub fn finish_stroke(&mut self) -> Result<(), EditError> {
        let Some(stroke) = self.stroke.take() else {
            return Ok(());
        };
        let label = stroke.tool.label();
        // A stroke that never touched the ground is no step.
        let touched = stroke.last.is_some();
        self.moment += 1;
        let after = self.level.terrain.replace(stroke.before);
        if let Some(problem) = stroke.problem {
            return refused(problem);
        }
        if !touched {
            return Ok(());
        }
        self.edit(label, |tx| {
            *tx.terrain() = after;
            Ok(())
        })
    }

    /// Lay a straight slope from one point to another. It is `width` metres
    /// wide and blends into the ground over `blend` metres on each side.
    pub fn ramp(
        &mut self,
        from: DVec3,
        to: DVec3,
        width: f64,
        blend: f64,
    ) -> Result<(), EditError> {
        let way = [to.x - from.x, to.z - from.z];
        let length = way[0].hypot(way[1]);
        let sizes_ok = width.is_finite() && width > 0.0 && blend.is_finite() && blend >= 0.0;
        if !(from.is_finite() && to.is_finite() && length > 1e-6 && sizes_ok) {
            return refused("a ramp needs two places and a width");
        }
        let ramp = Ramp {
            from,
            to,
            width,
            blend,
        };
        self.edit("Ramp", |tx| {
            let Some(terrain) = tx.terrain() else {
                return refused("the level has no terrain");
            };
            let size = f64::from(terrain.size);
            if terrain.file.is_some() {
                let Some(land) = &mut terrain.land else {
                    return refused(NOT_OPEN);
                };
                return ramp.lay_on_land(land, size).map_err(EditError::Refused);
            }
            ramp.lay(&mut Grid::new(terrain.settle(), size));
            Ok(())
        })
    }

    /// Change how many points the ground has along each side, keeping its
    /// shape as well as the new points allow.
    pub fn resample_terrain(&mut self, side: usize) -> Result<(), EditError> {
        if !(2..=MAX_HEIGHTFIELD_SIDE).contains(&side) {
            return refused(format!(
                "the ground can have 2 to {MAX_HEIGHTFIELD_SIDE} points along a side"
            ));
        }
        self.edit("Resample Ground", |tx| {
            let Some(terrain) = tx.terrain() else {
                return refused("the level has no terrain");
            };
            if terrain.file.is_some() {
                return refused(FIXED);
            }
            let field = terrain.settle();
            let part = |i: usize| i as f32 / (side - 1) as f32;
            let heights = (0..side * side)
                .map(|i| field.sample_bilinear(part(i % side), part(i / side)))
                .collect();
            *field = TerrainHeightfield {
                ncols: side,
                nrows: side,
                heights,
            };
            Ok(())
        })
    }

    /// The ground as the brushes see it, with old strokes worked in. Not for large ground.
    pub(super) fn ground<R>(
        &self,
        look: impl FnOnce(&mut TerrainHeightfield, f64) -> R,
    ) -> Option<R> {
        settled(self.level.terrain.as_ref()?, look)
    }

    /// Where `ray` first meets the ground, from above or below. Holes let it through. Roads have
    /// shaped it.
    pub fn ground_under(&self, ray: DRay) -> Option<DVec3> {
        meet_terrain(self.shown_ground().as_deref()?, ray, false)
    }

    /// As [`Self::ground_under`] with every hole closed, so that a brush can fill one.
    pub fn brush_under(&self, ray: DRay) -> Option<DVec3> {
        meet_terrain(self.shown_ground().as_deref()?, ray, true)
    }

    /// Where `ray` first meets the ground as it is without roads.
    pub fn stored_ground_under(&self, ray: DRay) -> Option<DVec3> {
        meet_terrain(self.level.terrain.as_ref()?, ray, false)
    }

    /// Points on the ground at these `x` and `z`. Outside the terrain they get
    /// the height of its edge.
    pub fn ground_at(&self, places: impl IntoIterator<Item = [f64; 2]>) -> Vec<DVec3> {
        ground_on(self.shown_ground().as_deref(), 0, places)
    }

    /// As [`Self::ground_at`] for the ground as it is without roads.
    pub fn stored_ground_at(&self, places: impl IntoIterator<Item = [f64; 2]>) -> Vec<DVec3> {
        ground_on(self.level.terrain.as_ref(), 0, places)
    }

    /// As [`Self::ground_at`] for places all over the ground. The heights are rough if it is large.
    pub fn rough_ground_at(&self, places: impl IntoIterator<Item = [f64; 2]>) -> Vec<DVec3> {
        ground_on(self.shown_ground().as_deref(), usize::MAX, places)
    }
}

/// Looks at small ground with old strokes worked in.
fn settled<R>(
    terrain: &Terrain,
    look: impl FnOnce(&mut TerrainHeightfield, f64) -> R,
) -> Option<R> {
    if terrain.file.is_some() {
        return None;
    }
    let mut terrain = terrain.clone();
    let size = terrain.size.into();
    Some(look(terrain.settle(), size))
}

fn meet_terrain(terrain: &Terrain, ray: DRay, closed: bool) -> Option<DVec3> {
    let size = terrain.size.into();
    match (&terrain.land, &terrain.heightfield) {
        (Some(land), _) => meet_land(land, size, ray, closed),
        (None, Some(field)) if terrain.stamps.is_empty() => meet(field, size, ray),
        _ => settled(terrain, |field, size| meet(field, size, ray))?,
    }
}

fn ground_on(
    terrain: Option<&Terrain>,
    level: usize,
    places: impl IntoIterator<Item = [f64; 2]>,
) -> Vec<DVec3> {
    let places = places.into_iter();
    let Some(terrain) = terrain else {
        return Vec::new();
    };
    if let Some(land) = &terrain.land {
        let size = f64::from(terrain.size);
        let point = |v: f64| (v / size + 0.5) * land.cells() as f64;
        let level = level.min(land.levels() - 1);
        return places
            .map(|[x, z]| {
                // A file that cannot be read is said where the ground is drawn.
                let height = land.height_on(level, [point(x), point(z)]);
                DVec3::new(x, height.unwrap_or(0.0), z)
            })
            .collect();
    }
    settled(terrain, |field, size| {
        let grid = Grid::new(field, size);
        places
            .map(|[x, z]| DVec3::new(x, grid.height([x, z]), z))
            .collect()
    })
    .unwrap_or_default()
}

/// A straight slope between two places.
pub(super) struct Ramp {
    pub from: DVec3,
    pub to: DVec3,
    pub width: f64,
    pub blend: f64,
}

impl Ramp {
    /// How far along the ramp a place is, from 0 to 1, and how far beside the middle of it.
    pub fn along(&self, at: [f64; 2]) -> (f64, f64) {
        let way = [self.to.x - self.from.x, self.to.z - self.from.z];
        let off = [at[0] - self.from.x, at[1] - self.from.z];
        let along = off[0] * way[0] + off[1] * way[1];
        let part = (along / (way[0] * way[0] + way[1] * way[1])).clamp(0.0, 1.0);
        let aside = (off[0] - way[0] * part).hypot(off[1] - way[1] * part);
        (part, aside)
    }

    pub fn lay(&self, grid: &mut Grid) {
        for row in 0..grid.rows() {
            for column in 0..grid.columns() {
                let (part, aside) = self.along(grid.place(column, row));
                let aside = aside - self.width * 0.5;
                let weight = if aside <= 0.0 {
                    1.0
                } else if aside < self.blend {
                    let near = 1.0 - aside / self.blend;
                    near * near * (3.0 - 2.0 * near)
                } else {
                    continue;
                };
                let height = self.from.y + (self.to.y - self.from.y) * part;
                let old = grid.get(column, row);
                grid.set(column, row, old + (height - old) * weight);
            }
        }
    }
}

/// The heights with their places in the world.
pub(super) struct Grid<'a> {
    field: &'a mut TerrainHeightfield,
    pub points: Points,
}

/// Where the points of a grid over the terrain, or over a part of it, are.
#[derive(Debug, Clone, Copy)]
pub(super) struct Points {
    pub counts: [usize; 2],
    /// The first point.
    pub start: [f64; 2],
    /// Metres between two points along `x` and `z`.
    pub cell: [f64; 2],
}

impl Points {
    pub fn new(counts: [usize; 2], size: f64) -> Self {
        Self {
            counts,
            start: [size * -0.5; 2],
            cell: counts.map(|n| size / (n - 1) as f64),
        }
    }

    pub fn place(&self, column: usize, row: usize) -> [f64; 2] {
        [
            column as f64 * self.cell[0] + self.start[0],
            row as f64 * self.cell[1] + self.start[1],
        ]
    }

    /// The columns and rows within `radius` of `centre`, as ranges.
    pub fn near(&self, centre: [f64; 2], radius: f64) -> [std::ops::Range<usize>; 2] {
        std::array::from_fn(|axis| {
            let along = |v: f64| (v - self.start[axis]) / self.cell[axis];
            let from = along(centre[axis] - radius).ceil().max(0.0) as usize;
            let to = (along(centre[axis] + radius).floor() + 1.0).max(0.0) as usize;
            let to = to.min(self.counts[axis]);
            from.min(to)..to
        })
    }

    /// The point grid under `at`, kept inside: the cell's first column and
    /// row, and how far into it.
    pub fn cell_at(&self, at: [f64; 2]) -> ([usize; 2], [f64; 2]) {
        let mut cell = [0; 2];
        let mut part = [0.0; 2];
        for axis in 0..2 {
            let last = (self.counts[axis] - 1) as f64;
            let along = ((at[axis] - self.start[axis]) / self.cell[axis]).clamp(0.0, last);
            cell[axis] = (along as usize).min(self.counts[axis] - 2);
            part[axis] = along - cell[axis] as f64;
        }
        (cell, part)
    }

    /// The last point.
    pub fn end(&self) -> [f64; 2] {
        self.place(self.counts[0] - 1, self.counts[1] - 1)
    }

    pub fn holds(&self, at: [f64; 2]) -> bool {
        let end = self.end();
        (0..2).all(|axis| (self.start[axis]..=end[axis]).contains(&at[axis]))
    }

    /// Follows `ray` from cell to cell and returns the first answer of `look`, which gets the
    /// column and the row of the cell and between which distances the ray is above or below it.
    pub fn walk<R>(
        &self,
        ray: DRay,
        mut look: impl FnMut([usize; 2], [f64; 2]) -> Option<R>,
    ) -> Option<R> {
        let origin = [ray.origin.x, ray.origin.z];
        let dir = [ray.dir.x, ray.dir.z];
        let ends = [self.start, self.end()];

        // The part of the ray above the square.
        let (mut enter, mut leave) = (0.0f64, f64::INFINITY);
        for axis in 0..2 {
            if dir[axis].abs() < 1e-15 {
                if !(ends[0][axis]..=ends[1][axis]).contains(&origin[axis]) {
                    return None;
                }
                continue;
            }
            let [a, b] = ends.map(|side| (side[axis] - origin[axis]) / dir[axis]);
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
        if enter > leave || !enter.is_finite() {
            return None;
        }

        let last = self.counts.map(|n| n as isize - 2);
        let mut index: [isize; 2] = std::array::from_fn(|axis| {
            let there = origin[axis] + dir[axis] * enter;
            let along = (there - self.start[axis]) / self.cell[axis];
            (along.floor() as isize).clamp(0, last[axis])
        });
        loop {
            // Behind which side the ray leaves the cell.
            let exit: [f64; 2] = std::array::from_fn(|axis| {
                if dir[axis].abs() < 1e-15 {
                    return f64::INFINITY;
                }
                let side = index[axis] + isize::from(dir[axis] > 0.0);
                (side as f64 * self.cell[axis] + self.start[axis] - origin[axis]) / dir[axis]
            });
            let axis = usize::from(exit[1] < exit[0]);
            let found = look(index.map(|i| i as usize), [enter, exit[axis].min(leave)]);
            if found.is_some() {
                return found;
            }
            enter = exit[axis];
            index[axis] += if dir[axis] > 0.0 { 1 } else { -1 };
            if enter >= leave || !(0..=last[axis]).contains(&index[axis]) {
                return None;
            }
        }
    }

    /// How far along the ray one of the two triangles of a cell is, the same ones that the game
    /// draws and collides with.
    pub fn hit(
        &self,
        ray: DRay,
        [x, z]: [usize; 2],
        height: impl Fn(usize, usize) -> f32,
    ) -> Option<f64> {
        let corner = |x: usize, z: usize| {
            let at = self.place(x, z);
            DVec3::new(at[0], height(x, z).into(), at[1])
        };
        let [a, b] = [corner(x, z), corner(x + 1, z)];
        let [c, d] = [corner(x, z + 1), corner(x + 1, z + 1)];
        [[a, c, b], [b, c, d]]
            .into_iter()
            .filter_map(|[a, b, c]| dray_triangle(ray, DTriangle { a, b, c }))
            .map(|(t, ..)| t)
            .min_by(f64::total_cmp)
    }
}

impl<'a> Grid<'a> {
    pub fn new(field: &'a mut TerrainHeightfield, size: f64) -> Self {
        let points = Points::new([field.ncols, field.nrows], size);
        Self { field, points }
    }

    /// For heights whose points are somewhere else.
    pub const fn at(field: &'a mut TerrainHeightfield, points: Points) -> Self {
        Self { field, points }
    }

    fn columns(&self) -> usize {
        self.field.ncols
    }

    fn rows(&self) -> usize {
        self.field.nrows
    }

    fn place(&self, column: usize, row: usize) -> [f64; 2] {
        self.points.place(column, row)
    }

    fn get(&self, column: usize, row: usize) -> f64 {
        self.field.heights[row * self.field.ncols + column].into()
    }

    fn set(&mut self, column: usize, row: usize, height: f64) {
        self.field.heights[row * self.field.ncols + column] =
            height.clamp(-HIGHEST, HIGHEST) as f32;
    }

    /// The four corners of a cell and their share at `part`.
    pub(super) fn corners([x, z]: [usize; 2], [u, v]: [f64; 2]) -> [([usize; 2], f64); 4] {
        [
            ([x, z], (1.0 - u) * (1.0 - v)),
            ([x + 1, z], u * (1.0 - v)),
            ([x, z + 1], (1.0 - u) * v),
            ([x + 1, z + 1], u * v),
        ]
    }

    pub fn height(&self, at: [f64; 2]) -> f64 {
        let (cell, part) = self.points.cell_at(at);
        Self::corners(cell, part)
            .iter()
            .map(|([x, z], share)| self.get(*x, *z) * share)
            .sum()
    }

    /// Metres of climb for each metre along `x` and `z`.
    pub fn slope(&self, at: [f64; 2]) -> [f64; 2] {
        let ([x, z], [u, v]) = self.points.cell_at(at);
        let [a, b] = [self.get(x, z), self.get(x + 1, z)];
        let [c, d] = [self.get(x, z + 1), self.get(x + 1, z + 1)];
        [
            ((b - a) * (1.0 - v) + (d - c) * v) / self.points.cell[0],
            ((c - a) * (1.0 - u) + (d - b) * u) / self.points.cell[1],
        ]
    }

    /// Add ground at a place, shared between the points around it.
    fn add(&mut self, at: [f64; 2], amount: f64) {
        let (cell, part) = self.points.cell_at(at);
        for ([x, z], share) in Self::corners(cell, part) {
            let old = self.get(x, z);
            self.set(x, z, old + amount * share);
        }
    }

    fn near(&self, centre: [f64; 2], radius: f64) -> [std::ops::Range<usize>; 2] {
        self.points.near(centre, radius)
    }

    /// Give each point within `radius` the height `change` returns for its
    /// old height and its distance.
    fn each_near(&mut self, centre: [f64; 2], radius: f64, change: impl Fn(f64, f64) -> f64) {
        let [columns, rows] = self.near(centre, radius);
        for row in rows {
            for column in columns.clone() {
                let at = self.place(column, row);
                let distance = (at[0] - centre[0]).hypot(at[1] - centre[1]);
                if distance < radius {
                    let old = self.get(column, row);
                    self.set(column, row, change(old, distance));
                }
            }
        }
    }

    pub fn dab(&mut self, stroke: &mut Stroke, at: [f64; 2], seconds: f64) {
        let brush = stroke.brush;
        if let Tool::Flatten { height, .. } = &mut stroke.tool {
            height.get_or_insert_with(|| self.height(at));
        }
        // How much of the way to the goal a brush gets, whatever the frame
        // rate.
        let blend = |rate: f64| 1.0 - (-rate * seconds).exp();
        match stroke.tool {
            Tool::Raise { rate } => self.each_near(at, brush.radius, |old, distance| {
                old + rate * seconds * brush.weight(distance)
            }),
            Tool::Flatten { rate, height } => {
                let (height, blend) = (height.unwrap_or(0.0), blend(rate));
                self.each_near(at, brush.radius, |old, distance| {
                    old + (height - old) * blend * brush.weight(distance)
                });
            }
            Tool::Smooth { rate } => self.smooth(&brush, at, blend(rate)),
            Tool::Noise { rate, size } => {
                let [columns, rows] = self.near(at, brush.radius);
                for row in rows {
                    for column in columns.clone() {
                        let place = self.place(column, row);
                        let distance = (place[0] - at[0]).hypot(place[1] - at[1]);
                        let weight = brush.weight(distance);
                        if weight > 0.0 {
                            let bump = noise(place.map(|v| v / size), stroke.seed);
                            let old = self.get(column, row);
                            self.set(column, row, old + bump * rate * seconds * weight);
                        }
                    }
                }
            }
            Tool::Rain { rate } => {
                let area = std::f64::consts::PI * brush.radius * brush.radius;
                let drops = (rate * seconds * area).min(MAX_DROPS);
                // Part of a drop falls some of the time.
                let drops = drops.floor() + f64::from(stroke.rng.next_f64_unit() < drops.fract());
                for _ in 0..drops as u32 {
                    let turn = stroke.rng.range_f64(0.0, std::f64::consts::TAU);
                    let out = stroke.rng.next_f64_unit().sqrt() * brush.radius;
                    let start = [at[0] + out * turn.cos(), at[1] + out * turn.sin()];
                    self.drop(&brush, at, start);
                }
            }
            Tool::Slide { rate, angle } => self.slide(&brush, at, blend(rate), angle.tan()),
            // These do not change heights.
            Tool::Paint { .. } | Tool::Blend { .. } | Tool::Hole { .. } | Tool::Clear { .. } => {}
        }
    }

    /// Bring each point nearer to the average around it. The average spans an
    /// eighth of the brush, so a large brush evens out large bumps.
    fn smooth(&mut self, brush: &Brush, at: [f64; 2], blend: f64) {
        let [columns, rows] = self.near(at, brush.radius);
        if columns.is_empty() || rows.is_empty() {
            return;
        }
        let reach = self
            .points
            .cell
            .map(|cell| ((brush.radius / 8.0 / cell).round() as usize).clamp(1, 16));
        let around = |i: usize, reach: usize, count: usize| {
            i.saturating_sub(reach)..(i + reach + 1).min(count)
        };
        let wide_rows = rows.start.saturating_sub(reach[1])..(rows.end + reach[1]).min(self.rows());
        let width = columns.len();
        // First along each row, then across the rows.
        let mut along = Vec::with_capacity(width * wide_rows.len());
        for row in wide_rows.clone() {
            for column in columns.clone() {
                let span = around(column, reach[0], self.columns());
                let count = span.len() as f64;
                along.push(span.map(|c| self.get(c, row)).sum::<f64>() / count);
            }
        }
        for row in rows {
            let span = around(row, reach[1], self.rows());
            for column in columns.clone() {
                let place = self.place(column, row);
                let distance = (place[0] - at[0]).hypot(place[1] - at[1]);
                let weight = brush.weight(distance) * blend;
                if weight > 0.0 {
                    let of =
                        |r: usize| along[(r - wide_rows.start) * width + column - columns.start];
                    let mean = span.clone().map(of).sum::<f64>() / span.len() as f64;
                    let old = self.get(column, row);
                    self.set(column, row, old + (mean - old) * weight);
                }
            }
        }
    }

    /// One drop of rain. It runs downhill, takes up ground where it is fast
    /// and leaves it where it slows down. What it carries at the end is left
    /// there, so no ground is lost.
    fn drop(&mut self, brush: &Brush, centre: [f64; 2], start: [f64; 2]) {
        const INERTIA: f64 = 0.1;
        const CAPACITY: f64 = 4.0;
        const LEAST_SLOPE: f64 = 0.01;
        const TAKE: f64 = 0.3;
        const LEAVE: f64 = 0.3;
        const DRYING: f64 = 0.02;
        const GRAVITY: f64 = 4.0;
        const STEPS: usize = 64;

        let step = self.points.cell[0].min(self.points.cell[1]);
        let points = self.points;
        if !points.holds(start) {
            return;
        }
        let mut at = start;
        let mut way = [0.0; 2];
        let (mut speed, mut water, mut load) = (1.0f64, 1.0, 0.0f64);
        for _ in 0..STEPS {
            let slope = self.slope(at);
            for axis in 0..2 {
                way[axis] = way[axis] * INERTIA - slope[axis] * (1.0 - INERTIA);
            }
            let length = way[0].hypot(way[1]);
            if length < 1e-9 {
                break;
            }
            way = way.map(|v| v / length);
            let next = [at[0] + way[0] * step, at[1] + way[1] * step];
            let weight = brush.weight((next[0] - centre[0]).hypot(next[1] - centre[1]));
            if weight <= 0.0 || !points.holds(next) {
                break;
            }
            let fall = self.height(at) - self.height(next);
            // How much it can carry, in metres of height at one point.
            let room = (fall / step).max(LEAST_SLOPE) * speed * water * CAPACITY * step * 0.05;
            if fall < 0.0 {
                // Fill the hollow behind it, but never above the way out.
                let left = load.min(-fall);
                self.add(at, left);
                load -= left;
            } else if load > room {
                let left = (load - room) * LEAVE;
                self.add(at, left);
                load -= left;
            } else {
                // Never dig deeper than the fall, or it makes pits.
                let taken = ((room - load) * TAKE).min(fall) * weight;
                self.add(at, -taken);
                load += taken;
            }
            speed = (speed * speed + fall / step * GRAVITY).max(0.0).sqrt();
            water *= 1.0 - DRYING;
            at = next;
        }
        self.add(at, load);
    }

    /// Move ground from steep points to their lower neighbours. What one point
    /// loses, others gain.
    fn slide(&mut self, brush: &Brush, at: [f64; 2], blend: f64, steepest: f64) {
        let [columns, rows] = self.near(at, brush.radius);
        let diagonal = self.points.cell[0].hypot(self.points.cell[1]);
        let mut moves = Vec::new();
        for row in rows {
            for column in columns.clone() {
                let place = self.place(column, row);
                let weight = brush.weight((place[0] - at[0]).hypot(place[1] - at[1])) * blend;
                if weight <= 0.0 {
                    continue;
                }
                let here = self.get(column, row);
                let mut over = [(0, 0, 0.0); 8];
                let mut count = 0;
                let (mut total, mut most) = (0.0, 0.0f64);
                for (dx, dz) in [
                    (-1, 0),
                    (1, 0),
                    (0, -1),
                    (0, 1),
                    (-1, -1),
                    (1, -1),
                    (-1, 1),
                    (1, 1),
                ] {
                    let (Some(x), Some(z)) =
                        (column.checked_add_signed(dx), row.checked_add_signed(dz))
                    else {
                        continue;
                    };
                    if x >= self.columns() || z >= self.rows() {
                        continue;
                    }
                    let far = match (dx, dz) {
                        (_, 0) => self.points.cell[0],
                        (0, _) => self.points.cell[1],
                        _ => diagonal,
                    };
                    let excess = here - self.get(x, z) - steepest * far;
                    if excess > 0.0 {
                        over[count] = (x, z, excess);
                        count += 1;
                        total += excess;
                        most = most.max(excess);
                    }
                }
                // A quarter of the worst step cannot turn the slope around.
                let gone = most * 0.25 * weight;
                if gone > 0.0 {
                    moves.push((column, row, -gone));
                    for &(x, z, excess) in &over[..count] {
                        moves.push((x, z, gone * excess / total));
                    }
                }
            }
        }
        for (column, row, by) in moves {
            let old = self.get(column, row);
            self.set(column, row, old + by);
        }
    }
}

/// Smooth bumps between -1 and 1, with finer ones on top.
pub(super) fn noise(at: [f64; 2], seed: u64) -> f64 {
    let mut total = 0.0;
    let (mut size, mut strength) = (1.0, 0.5);
    for octave in 0..4 {
        total += strength * bumps(at.map(|v| v * size), seed.wrapping_add(octave));
        size *= 2.03;
        strength *= 0.5;
    }
    total / 0.9375
}

fn bumps(at: [f64; 2], seed: u64) -> f64 {
    let base = at.map(f64::floor);
    let corner = |dx: f64, dz: f64| {
        let [x, z] = [base[0] + dx, base[1] + dz].map(|v| v as i64 as u64);
        let mixed = x.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ z.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        SplitMix64::new(mixed.wrapping_add(seed.wrapping_mul(0x1656_67B1_9E37_79F9)))
            .range_f64(-1.0, 1.0)
    };
    let ease = |v: f64| v * v * v * (v * (v * 6.0 - 15.0) + 10.0);
    let [u, v] = [ease(at[0] - base[0]), ease(at[1] - base[1])];
    let near = corner(0.0, 0.0) * (1.0 - u) + corner(1.0, 0.0) * u;
    let far = corner(0.0, 1.0) * (1.0 - u) + corner(1.0, 1.0) * u;
    near * (1.0 - v) + far * v
}

fn meet(field: &TerrainHeightfield, size: f64, ray: DRay) -> Option<DVec3> {
    let points = Points::new([field.ncols, field.nrows], size);
    let height = |x: usize, z: usize| field.heights[z * field.ncols + x];
    without_cracks(ray, |ray| {
        points.walk(ray, |cell, _| points.hit(ray, cell, height))
    })
    .map(|t| ray.at(t))
}
