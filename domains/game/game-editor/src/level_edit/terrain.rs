//! Shaping the terrain of a level with brushes.
//!
//! A stroke works like a handle drag: the level shows it as it happens, and
//! [`LevelEditor::finish_stroke`] keeps it as one undo step. Everything is in
//! metres, and the same strokes always give the same ground.

use foundation::intersect::{DRay, DTriangle, dray_triangle};
use foundation::rng::SplitMix64;
use foundation::vec::DVec3;
use live_link::level::TerrainHeightfield;
use live_link::level_document::{MAX_HEIGHTFIELD_SIDE, Terrain};

use super::paint::Painting;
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
        };
        if !numbers.iter().all(|n| n.is_finite()) {
            return refused("the brush settings are not numbers");
        }
        let fits = match *self {
            Self::Raise { .. } | Self::Noise { size: 0.01.., .. } => true,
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
/// Points along a side for ground that had no heights yet.
const PLAIN_SIDE: usize = 257;
/// No ground is higher or lower than this, in metres.
const HIGHEST: f64 = 100_000.0;

pub(super) struct Stroke {
    before: Terrain,
    brush: Brush,
    tool: Tool,
    last: Option<[f64; 2]>,
    rng: SplitMix64,
    seed: u64,
    /// Set for tools that paint and do not shape.
    painting: Option<Painting>,
}

impl LevelEditor {
    /// Start shaping the ground. Follow with [`Self::stroke_to`], then
    /// [`Self::finish_stroke`] or [`Self::cancel_stroke`].
    pub fn begin_stroke(&mut self, brush: Brush, tool: Tool) -> Result<(), EditError> {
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
            Tool::Paint { .. } | Tool::Blend { .. } => Some(Painting::new(terrain, &tool)?),
            _ => {
                settle(terrain);
                None
            }
        };
        // Each step of the history gets its own noise and rain, and redoing
        // the same work gives the same ground.
        let seed = self.next_step;
        self.stroke = Some(Stroke {
            before,
            brush,
            tool,
            last: None,
            rng: SplitMix64::new(seed),
            seed,
            painting,
        });
        Ok(())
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
        if !(at.iter().all(|v| v.is_finite()) && seconds.is_finite() && seconds > 0.0) {
            return None;
        }
        let size = f64::from(terrain.size);
        let mut grid = match stroke.painting {
            Some(_) => None,
            None => Some(Grid::new(terrain.heightfield.as_mut()?, size)),
        };
        if stroke.last.is_none()
            && let Tool::Flatten { height, .. } = &mut stroke.tool
            && let Some(grid) = &grid
        {
            height.get_or_insert(grid.height(at));
        }
        let from = stroke.last.replace(at).unwrap_or(at);
        let way = [at[0] - from[0], at[1] - from[1]];
        let radius = stroke.brush.radius;
        let dabs = (way[0].hypot(way[1]) / (radius * 0.25))
            .ceil()
            .clamp(1.0, 256.0);
        for dab in 1..=dabs as u32 {
            let part = f64::from(dab) / dabs;
            let place = [from[0] + way[0] * part, from[1] + way[1] * part];
            match (&mut grid, &mut stroke.painting) {
                (Some(grid), _) => grid.dab(stroke, place, seconds / dabs),
                (None, Some(painting)) => {
                    painting.dab(&stroke.brush, &stroke.tool, place, seconds / dabs);
                }
                (None, None) => {}
            }
        }
        // Rain and slides move ground between neighbours.
        let cell = match (&grid, &stroke.painting) {
            (Some(grid), _) => grid.points.cell,
            (None, Some(painting)) => {
                painting.write(terrain.mix.as_mut()?, from, at, radius);
                painting.points.cell
            }
            (None, None) => return None,
        };
        let reach = radius + 2.0 * cell[0].max(cell[1]);
        Some([
            [from[0].min(at[0]) - reach, from[1].min(at[1]) - reach],
            [from[0].max(at[0]) + reach, from[1].max(at[1]) + reach],
        ])
    }

    pub fn cancel_stroke(&mut self) {
        if let Some(stroke) = self.stroke.take() {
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
        let after = self.level.terrain.replace(stroke.before);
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
        self.edit("Ramp", |tx| {
            let Some(terrain) = tx.terrain() else {
                return refused("the level has no terrain");
            };
            settle(terrain);
            let size = f64::from(terrain.size);
            let Some(field) = &mut terrain.heightfield else {
                return refused("the level has no terrain");
            };
            let mut grid = Grid::new(field, size);
            for row in 0..grid.rows() {
                for column in 0..grid.columns() {
                    let at = grid.place(column, row);
                    let off = [at[0] - from.x, at[1] - from.z];
                    let along = (off[0] * way[0] + off[1] * way[1]) / (length * length);
                    let part = along.clamp(0.0, 1.0);
                    let aside =
                        (off[0] - way[0] * part).hypot(off[1] - way[1] * part) - width * 0.5;
                    let weight = if aside <= 0.0 {
                        1.0
                    } else if aside < blend {
                        let near = 1.0 - aside / blend;
                        near * near * (3.0 - 2.0 * near)
                    } else {
                        continue;
                    };
                    let height = from.y + (to.y - from.y) * part;
                    let old = grid.get(column, row);
                    grid.set(column, row, old + (height - old) * weight);
                }
            }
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
            settle(terrain);
            if let Some(field) = &mut terrain.heightfield {
                let part = |i: usize| i as f32 / (side - 1) as f32;
                let heights = (0..side * side)
                    .map(|i| field.sample_bilinear(part(i % side), part(i / side)))
                    .collect();
                *field = TerrainHeightfield {
                    ncols: side,
                    nrows: side,
                    heights,
                };
            }
            Ok(())
        })
    }

    /// The ground as the brushes see it, with old strokes worked in.
    pub(super) fn ground<R>(
        &self,
        look: impl FnOnce(&mut TerrainHeightfield, f64) -> R,
    ) -> Option<R> {
        let mut terrain = self.level.terrain.clone()?;
        settle(&mut terrain);
        let size = terrain.size.into();
        terrain.heightfield.as_mut().map(|field| look(field, size))
    }

    /// Where `ray` first meets the ground, from above or below.
    pub fn ground_under(&self, ray: DRay) -> Option<DVec3> {
        let terrain = self.level.terrain.as_ref()?;
        match &terrain.heightfield {
            Some(field) if terrain.stamps.is_empty() => meet(field, terrain.size.into(), ray),
            _ => self.ground(|field, size| meet(field, size, ray))?,
        }
    }

    /// Points on the ground at these `x` and `z`. Outside the terrain they get
    /// the height of its edge.
    pub fn ground_at(&self, places: impl IntoIterator<Item = [f64; 2]>) -> Vec<DVec3> {
        self.ground(|field, size| {
            let grid = Grid::new(field, size);
            (places.into_iter())
                .map(|[x, z]| DVec3::new(x, grid.height([x, z]), z))
                .collect()
        })
        .unwrap_or_default()
    }
}

/// Turn old round strokes into heights, which the brushes work on.
fn settle(terrain: &mut Terrain) {
    let field = terrain
        .heightfield
        .get_or_insert_with(|| TerrainHeightfield {
            ncols: PLAIN_SIDE,
            nrows: PLAIN_SIDE,
            heights: vec![0.0; PLAIN_SIDE * PLAIN_SIDE],
        });
    let mut grid = Grid::new(field, terrain.size.into());
    for stamp in terrain.stamps.drain(..) {
        let centre = [f64::from(stamp.center[0]), f64::from(stamp.center[2])];
        let radius = f64::from(stamp.radius);
        grid.each_near(centre, radius, |old, distance| {
            let near = 1.0 - (distance / radius).powi(2);
            old + f64::from(stamp.delta_y) * near * near
        });
    }
}

/// The heights with their places in the world.
pub(super) struct Grid<'a> {
    field: &'a mut TerrainHeightfield,
    points: Points,
}

/// Where the points of a grid over the whole terrain are.
#[derive(Debug, Clone, Copy)]
pub(super) struct Points {
    pub counts: [usize; 2],
    half: f64,
    /// Metres between two points along `x` and `z`.
    pub cell: [f64; 2],
}

impl Points {
    pub fn new(counts: [usize; 2], size: f64) -> Self {
        Self {
            counts,
            half: size * 0.5,
            cell: counts.map(|n| size / (n - 1) as f64),
        }
    }

    pub fn place(&self, column: usize, row: usize) -> [f64; 2] {
        [
            column as f64 * self.cell[0] - self.half,
            row as f64 * self.cell[1] - self.half,
        ]
    }

    /// The columns and rows within `radius` of `centre`, as ranges.
    pub fn near(&self, centre: [f64; 2], radius: f64) -> [std::ops::Range<usize>; 2] {
        std::array::from_fn(|axis| {
            let along = |v: f64| (v + self.half) / self.cell[axis];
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
            let along = ((at[axis] + self.half) / self.cell[axis]).clamp(0.0, last);
            cell[axis] = (along as usize).min(self.counts[axis] - 2);
            part[axis] = along - cell[axis] as f64;
        }
        (cell, part)
    }
}

impl<'a> Grid<'a> {
    pub fn new(field: &'a mut TerrainHeightfield, size: f64) -> Self {
        let points = Points::new([field.ncols, field.nrows], size);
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

    fn dab(&mut self, stroke: &mut Stroke, at: [f64; 2], seconds: f64) {
        let brush = stroke.brush;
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
            // These have a grid of their own.
            Tool::Paint { .. } | Tool::Blend { .. } => {}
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
        let inside = |at: [f64; 2]| at.iter().all(|v| v.abs() <= self.points.half);
        let half = self.points.half;
        if !inside(start) {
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
            if weight <= 0.0 || next.iter().any(|v| v.abs() > half) {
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

/// Follow `ray` from cell to cell over the ground and test the two triangles
/// of each, the same ones the game draws and collides with.
fn meet(field: &TerrainHeightfield, size: f64, ray: DRay) -> Option<DVec3> {
    let counts = [field.ncols, field.nrows];
    let half = size * 0.5;
    let cell = counts.map(|n| size / (n - 1) as f64);
    let origin = [ray.origin.x, ray.origin.z];
    let dir = [ray.dir.x, ray.dir.z];

    // The part of the ray above the square.
    let (mut enter, mut leave) = (0.0f64, f64::INFINITY);
    for axis in 0..2 {
        if dir[axis].abs() < 1e-15 {
            if origin[axis].abs() > half {
                return None;
            }
            continue;
        }
        let [a, b] = [-half, half].map(|side| (side - origin[axis]) / dir[axis]);
        enter = enter.max(a.min(b));
        leave = leave.min(a.max(b));
    }
    if enter > leave || !enter.is_finite() {
        return None;
    }

    let last = counts.map(|n| n as isize - 2);
    let mut index: [isize; 2] = std::array::from_fn(|axis| {
        let along = (origin[axis] + dir[axis] * enter + half) / cell[axis];
        (along.floor() as isize).clamp(0, last[axis])
    });
    let corner = |x: isize, z: isize| {
        let (x, z) = (x as usize, z as usize);
        DVec3::new(
            x as f64 * cell[0] - half,
            field.heights[z * field.ncols + x].into(),
            z as f64 * cell[1] - half,
        )
    };
    loop {
        let [x, z] = index;
        let [a, b] = [corner(x, z), corner(x + 1, z)];
        let [c, d] = [corner(x, z + 1), corner(x + 1, z + 1)];
        let nearest = [[a, c, b], [b, c, d]]
            .into_iter()
            .filter_map(|[a, b, c]| dray_triangle(ray, DTriangle { a, b, c }))
            .map(|(t, ..)| t)
            .min_by(f64::total_cmp);
        if let Some(t) = nearest {
            return Some(ray.at(t));
        }
        // On to the neighbour behind the side the ray leaves through.
        let exit: [f64; 2] = std::array::from_fn(|axis| {
            if dir[axis].abs() < 1e-15 {
                return f64::INFINITY;
            }
            let side = index[axis] + isize::from(dir[axis] > 0.0);
            (side as f64 * cell[axis] - half - origin[axis]) / dir[axis]
        });
        let axis = usize::from(exit[1] < exit[0]);
        index[axis] += if dir[axis] > 0.0 { 1 } else { -1 };
        if exit[axis] >= leave || !(0..=last[axis]).contains(&index[axis]) {
            return None;
        }
    }
}
