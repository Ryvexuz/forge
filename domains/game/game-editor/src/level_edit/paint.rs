//! Painting what the ground is made of: grass here, rock on the slopes.
//!
//! Every point of a grid has a share of each layer, and the shares always add
//! up to the whole. Painting one layer takes from the others evenly.

use live_link::level_document::{
    GroundLayer, LayerMix, MAX_GROUND_LAYERS, MAX_HEIGHTFIELD_SIDE, Plant, Terrain,
};

use super::land;
use super::terrain::{Brush, FIXED, Grid, NOT_OPEN, Points, Tool, noise};
use super::{EditError, LevelEditor, refused};

/// A new mix gets a point for each half metre, up to this many along a side.
const MIX_SIDE: usize = 513;

/// Where [`LevelEditor::paint_by_shape`] puts a layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeRule {
    /// Steepness in radians, least and most. Flat ground is 0.
    pub slope: [f64; 2],
    /// Radians over which the layer fades out beyond that.
    pub slope_fade: f64,
    /// Height in metres, least and most.
    pub height: [f64; 2],
    pub height_fade: f64,
    /// Moves the height limits up and down by as much as this many metres from
    /// place to place, so that a snow line is no straight line.
    pub wobble: f64,
    /// The share of the layer where the rule holds, 0 to 1.
    pub amount: f64,
}

impl Default for ShapeRule {
    fn default() -> Self {
        Self {
            slope: [0.0, f64::INFINITY],
            slope_fade: 0.1,
            height: [f64::NEG_INFINITY, f64::INFINITY],
            height_fade: 2.0,
            wobble: 0.0,
            amount: 1.0,
        }
    }
}

/// 1 between the limits, down to 0 at `fade` beyond them.
fn band(value: f64, [least, most]: [f64; 2], fade: f64) -> f64 {
    let beyond = (least - value).max(value - most);
    if beyond <= 0.0 {
        1.0
    } else if beyond < fade {
        let near = 1.0 - beyond / fade;
        near * near * (3.0 - 2.0 * near)
    } else {
        0.0
    }
}

/// The mix while a stroke works on it, finer than the bytes it is kept in.
/// Otherwise a slow brush would never get over the first step.
pub(super) struct Painting {
    pub points: Points,
    pub layers: usize,
    pub shares: Vec<f32>,
}

impl Painting {
    pub fn new(terrain: &mut Terrain, tool: &Tool) -> Result<Self, EditError> {
        let layers = terrain.layers.len();
        if layers == 0 {
            return refused("the ground has no layers to paint with");
        }
        if matches!(tool, Tool::Paint { layer, .. } if *layer >= layers) {
            return refused("the ground has no such layer");
        }
        let size = f64::from(terrain.size);
        let mix = mix_of(terrain);
        Ok(Self {
            points: Points::new([mix.ncols, mix.nrows], size),
            layers,
            shares: mix.shares.iter().map(|&s| f32::from(s) / 255.0).collect(),
        })
    }

    fn at(&self, column: usize, row: usize) -> usize {
        (row * self.points.counts[0] + column) * self.layers
    }

    pub fn dab(&mut self, brush: &Brush, tool: &Tool, at: [f64; 2], seconds: f64) {
        let [columns, rows] = self.points.near(at, brush.radius);
        // Blending looks at the neighbours as they were, one row further.
        let first = self.at(0, rows.start.saturating_sub(1));
        let end = self.at(0, (rows.end + 1).min(self.points.counts[1]));
        let old = match tool {
            Tool::Blend { .. } => self.shares[first..end].to_vec(),
            _ => Vec::new(),
        };
        for row in rows {
            for column in columns.clone() {
                let place = self.points.place(column, row);
                let distance = (place[0] - at[0]).hypot(place[1] - at[1]);
                let weight = brush.weight(distance);
                if weight <= 0.0 {
                    continue;
                }
                let blend = |rate: f64| ((1.0 - (-rate * seconds).exp()) * weight) as f32;
                let start = self.at(column, row);
                match *tool {
                    Tool::Paint {
                        layer,
                        rate,
                        amount,
                    } => {
                        let point = &mut self.shares[start..start + self.layers];
                        let goal = point[layer] + (amount as f32 - point[layer]) * blend(rate);
                        set_share(point, layer, goal);
                    }
                    Tool::Blend { rate } => {
                        let [last_column, last_row] = self.points.counts.map(|n| n - 1);
                        let around = [
                            (column.saturating_sub(1), row),
                            ((column + 1).min(last_column), row),
                            (column, row.saturating_sub(1)),
                            (column, (row + 1).min(last_row)),
                        ]
                        .map(|(column, row)| self.at(column, row) - first);
                        let blend = blend(rate);
                        for layer in 0..self.layers {
                            let mean = around.iter().map(|i| old[i + layer]).sum::<f32>() / 4.0;
                            let share = &mut self.shares[start + layer];
                            *share += (mean - *share) * blend;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Bring what a brush did on its way between two places into the level.
    pub fn write(&self, mix: &mut LayerMix, from: [f64; 2], to: [f64; 2], radius: f64) {
        let [a, b] = [self.points.near(from, radius), self.points.near(to, radius)];
        let [columns, rows] = [0, 1].map(|i| a[i].start.min(b[i].start)..a[i].end.max(b[i].end));
        for row in rows {
            for column in columns.clone() {
                let i = self.at(column, row);
                let point = i..i + self.layers;
                to_bytes(&self.shares[point.clone()], &mut mix.shares[point]);
            }
        }
    }
}

/// Give one layer a share and let the others make room, or fill the gap, in
/// proportion.
fn set_share(point: &mut [f32], layer: usize, share: f32) {
    let share = share.clamp(0.0, 1.0);
    let others: f32 = 1.0 - point[layer];
    if others > 1e-6 {
        let scale = (1.0 - share) / others;
        point.iter_mut().for_each(|s| *s *= scale);
        point[layer] = share;
    } else if point.len() > 1 {
        // Nothing else is here to fill the gap, so the first other layer does.
        point[layer] = share;
        point[usize::from(layer == 0)] = 1.0 - share;
    }
}

/// Rounds shares so that they add up to exactly 255.
pub(super) fn to_bytes(shares: &[f32], out: &mut [u8]) {
    let sum: f32 = shares.iter().sum();
    let mut parts = [0.0; MAX_GROUND_LAYERS];
    let mut left = 255_u32;
    for (i, &share) in shares.iter().enumerate() {
        let exact = if sum > 0.0 {
            (share.max(0.0) / sum * 255.0).min(255.0)
        } else {
            0.0
        };
        out[i] = exact as u8;
        parts[i] = exact - exact.floor();
        left = left.saturating_sub(u32::from(out[i]));
    }
    // The largest remainders get what is left over, at most one each.
    for _ in 0..left.min(shares.len() as u32) {
        let mut best = 0;
        for i in 1..shares.len() {
            if parts[i] > parts[best] {
                best = i;
            }
        }
        parts[best] = -1.0;
        out[best] += 1;
    }
    let total: u32 = out.iter().map(|&s| u32::from(s)).sum();
    if total != 255 {
        // Only if there was nothing at all.
        out.fill(0);
        out[0] = 255;
    }
}

/// The mix of the terrain, made if there was none.
fn mix_of(terrain: &mut Terrain) -> &mut LayerMix {
    let layers = terrain.layers.len();
    let side = ((terrain.size * 2.0).ceil() as usize + 1).clamp(2, MIX_SIDE);
    terrain.mix.get_or_insert_with(|| {
        let mut shares = vec![0; side * side * layers];
        shares.iter_mut().step_by(layers).for_each(|s| *s = 255);
        LayerMix {
            ncols: side,
            nrows: side,
            shares,
        }
    })
}

/// Rebuild every point of the mix, or of large ground, with another number of layers.
fn change_points(
    terrain: &mut Terrain,
    layers: usize,
    change: impl Fn(&[u8]) -> Vec<f32>,
) -> Result<(), EditError> {
    if let Some(land) = &mut terrain.land {
        let to = |old: &[u8], new: &mut [u8]| to_bytes(&change(old), new);
        land.change_layers(layers, to).map_err(EditError::Refused)?;
    }
    if let Some(mix) = &mut terrain.mix {
        let mut shares = vec![0; mix.ncols * mix.nrows * layers];
        let old = mix
            .shares
            .chunks(mix.shares.len() / (mix.ncols * mix.nrows));
        for (old, new) in old.zip(shares.chunks_mut(layers)) {
            to_bytes(&change(old), new);
        }
        mix.shares = shares;
    }
    Ok(())
}

/// The indices of a rectangle of points, row by row.
fn rectangle(
    first: [u64; 2],
    columns: Option<u64>,
    count: usize,
    sides: [usize; 2],
) -> Result<impl Iterator<Item = usize>, EditError> {
    let sides = sides.map(|side| side as u64);
    let columns = columns.unwrap_or(sides[0]);
    let inside = |from: u64, count: u64, side: u64| {
        let end = from.checked_add(count);
        from >= 1 && count >= 1 && end.is_some_and(|end| end <= side + 1)
    };
    if !inside(first[0], columns, sides[0]) {
        let [side, from] = [sides[0], first[0]];
        return refused(format!(
            "{columns} points from {from} on do not fit into the {side} along x"
        ));
    }
    let count = count as u64;
    if !count.is_multiple_of(columns) || count == 0 {
        return refused(format!("{count} points are no whole rows of {columns}"));
    }
    let rows = count / columns;
    if !inside(first[1], rows, sides[1]) {
        let [side, from] = [sides[1], first[1]];
        return refused(format!(
            "{rows} rows from {from} on do not fit into the {side} along z"
        ));
    }
    let start = (first[1] - 1) * sides[0] + first[0] - 1;
    let all = (0..count).map(move |i| start + i / columns * sides[0] + i % columns);
    Ok(all.map(|at| at as usize))
}

impl LevelEditor {
    /// Change the ground's layers or mix in one undo step.
    fn edit_ground<R>(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut Terrain) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.edit(label, |tx| match tx.terrain() {
            Some(terrain) if terrain.file.is_some() && terrain.land.is_none() => refused(NOT_OPEN),
            Some(terrain) => change(terrain),
            None => refused("the level has no terrain"),
        })
    }

    /// Add a layer above the others and return its index. The first one covers
    /// everything, and later ones are nowhere until they are painted.
    pub fn add_ground_layer(&mut self, layer: GroundLayer) -> Result<usize, EditError> {
        self.edit_ground("Add Ground Layer", |terrain| {
            let layers = terrain.layers.len();
            if layers == MAX_GROUND_LAYERS {
                return refused(format!("the ground has at most {MAX_GROUND_LAYERS} layers"));
            }
            change_points(terrain, layers + 1, |point| {
                let old = point.iter().map(|&s| f32::from(s));
                old.chain([0.0]).collect()
            })?;
            terrain.layers.push(layer);
            Ok(layers)
        })
    }

    /// Change the look or name of a layer. Where it is painted stays.
    pub fn set_ground_layer(&mut self, index: usize, layer: GroundLayer) -> Result<(), EditError> {
        self.edit_ground("Change Ground Layer", |terrain| {
            match terrain.layers.get_mut(index) {
                Some(old) => *old = layer,
                None => return refused("the ground has no such layer"),
            }
            Ok(())
        })
    }

    /// Remove a layer. The others fill the ground it covered, and what grew only there goes with it.
    pub fn remove_ground_layer(&mut self, index: usize) -> Result<(), EditError> {
        self.edit_ground("Remove Ground Layer", |terrain| {
            let layers = terrain.layers.len();
            if index >= layers {
                return refused("the ground has no such layer");
            }
            let layer = terrain.layers.remove(index);
            (terrain.plants).retain(|plant| plant.on.as_ref() != Some(&layer.name));
            let plants = &terrain.plants;
            let there = |of: &String| plants.iter().any(|plant| plant.name == *of);
            (terrain.clearings).retain(|clearing| clearing.of.as_ref().is_none_or(there));
            if layers == 1 {
                terrain.mix = None;
            }
            change_points(terrain, layers - 1, |point| {
                let mut point: Vec<f32> = point.iter().map(|&s| f32::from(s)).collect();
                point.remove(index);
                point
            })
        })
    }

    /// Let another kind of plant grow on the ground and return its index.
    pub fn add_plant(&mut self, plant: Plant) -> Result<usize, EditError> {
        self.edit_ground("Add Plants", |terrain| {
            terrain.plants.push(plant);
            Ok(terrain.plants.len() - 1)
        })
    }

    pub fn remove_plant(&mut self, index: usize) -> Result<(), EditError> {
        self.edit_ground("Remove Plants", |terrain| {
            if index >= terrain.plants.len() {
                return refused("the ground has no such plants");
            }
            let plant = terrain.plants.remove(index);
            (terrain.clearings).retain(|clearing| clearing.of.as_ref() != Some(&plant.name));
            Ok(())
        })
    }

    /// Paint a layer over the whole terrain wherever its shape fits a rule,
    /// such as rock on everything steeper than 35 degrees.
    pub fn paint_by_shape(&mut self, layer: usize, rule: &ShapeRule) -> Result<(), EditError> {
        let limits = [rule.slope, rule.height].concat();
        let numbers = [rule.slope_fade, rule.height_fade, rule.wobble];
        if limits.iter().any(|v| v.is_nan())
            || !numbers.iter().all(|v| v.is_finite() && *v >= 0.0)
            || !(0.0..=1.0).contains(&rule.amount)
        {
            return refused("the rule is out of range");
        }
        let seed = self.next_step;
        let fits = |grid: &Grid, at: [f64; 2]| {
            let [x, z] = grid.slope(at);
            let wobble = rule.wobble * noise(at.map(|v| v / 8.0), seed);
            band(x.hypot(z).atan(), rule.slope, rule.slope_fade)
                * band(grid.height(at) + wobble, rule.height, rule.height_fade)
        };
        if self
            .level
            .terrain
            .as_ref()
            .is_some_and(|t| t.file.is_some())
        {
            return self.edit_ground("Paint by Shape", |terrain| {
                if layer >= terrain.layers.len() {
                    return refused("the ground has no such layer");
                }
                let size = f64::from(terrain.size);
                let Some(land) = &mut terrain.land else {
                    return refused(NOT_OPEN);
                };
                land::paint(land, size, |grid, at, point| {
                    let fits = fits(grid, at) as f32;
                    let goal = point[layer] + (rule.amount as f32 - point[layer]) * fits;
                    set_share(point, layer, goal);
                })
                .map_err(EditError::Refused)
            });
        }
        // Slopes come from the ground's own points, half a cell apart at most.
        let shape = |points: &Points, places: &mut dyn FnMut(usize, usize, f64)| {
            self.ground(|field, size| {
                let grid = Grid::new(field, size);
                for row in 0..points.counts[1] {
                    for column in 0..points.counts[0] {
                        places(column, row, fits(&grid, points.place(column, row)));
                    }
                }
            })
        };
        let Some(mut terrain) = self.level.terrain.clone() else {
            return refused("the level has no terrain");
        };
        let tool = Tool::Paint {
            layer,
            rate: 0.0,
            amount: rule.amount,
        };
        let mut painting = Painting::new(&mut terrain, &tool)?;
        let points = painting.points;
        shape(&points, &mut |column, row, fits| {
            let start = painting.at(column, row);
            let point = &mut painting.shares[start..start + painting.layers];
            let goal = point[layer] + (rule.amount as f32 - point[layer]) * fits as f32;
            set_share(point, layer, goal);
        });
        if let Some(mix) = &mut terrain.mix {
            for (shares, out) in (painting.shares.chunks(painting.layers))
                .zip(mix.shares.chunks_mut(painting.layers))
            {
                to_bytes(shares, out);
            }
        }
        self.edit_ground("Paint by Shape", |old| {
            old.mix = terrain.mix;
            Ok(())
        })
    }

    /// Change how many points the mix has along each side.
    pub fn resample_mix(&mut self, side: usize) -> Result<(), EditError> {
        if !(2..=MAX_HEIGHTFIELD_SIDE).contains(&side) {
            return refused(format!(
                "the mix can have 2 to {MAX_HEIGHTFIELD_SIDE} points along a side"
            ));
        }
        self.edit_ground("Resample Mix", |terrain| {
            let layers = terrain.layers.len();
            if terrain.file.is_some() {
                return refused(FIXED);
            }
            if layers == 0 {
                return refused("the ground has no layers");
            }
            let size = f64::from(terrain.size);
            let points = Points::new([side; 2], size);
            let old = mix_of(terrain);
            let mut shares = vec![0; side * side * layers];
            for (i, out) in shares.chunks_mut(layers).enumerate() {
                let at = points.place(i % side, i / side);
                to_bytes(&shares_at(old, layers, size, at), out);
            }
            *old = LayerMix {
                ncols: side,
                nrows: side,
                shares,
            };
            Ok(())
        })
    }

    /// Set the heights of a rectangle of points, from `first` on, which counts from 1.
    pub fn set_heights(
        &mut self,
        first: [u64; 2],
        columns: Option<u64>,
        heights: &[f64],
    ) -> Result<(), EditError> {
        self.edit_ground("Set Heights", |terrain| {
            if terrain.file.is_some() {
                return refused(FIXED);
            }
            let field = terrain.settle();
            let counts = [field.ncols, field.nrows];
            let places = rectangle(first, columns, heights.len(), counts)?;
            for (at, &height) in places.zip(heights) {
                field.heights[at] = height as f32;
            }
            Ok(())
        })
    }

    /// As [`Self::set_heights`], with a number for every layer at each point.
    pub fn set_shares(
        &mut self,
        first: [u64; 2],
        columns: Option<u64>,
        shares: &[f64],
    ) -> Result<(), EditError> {
        self.edit_ground("Set Layer Shares", |terrain| {
            let layers = terrain.layers.len();
            if terrain.file.is_some() {
                return refused(FIXED);
            }
            if layers == 0 {
                return refused("the ground has no layers");
            }
            if !shares.len().is_multiple_of(layers) {
                return refused(format!(
                    "each point needs {layers} numbers, one for each layer"
                ));
            }
            let mix = mix_of(terrain);
            let counts = [mix.ncols, mix.nrows];
            let places = rectangle(first, columns, shares.len() / layers, counts)?;
            for (at, new) in places.zip(shares.chunks_exact(layers)) {
                let new: Vec<f32> = new.iter().map(|&share| share as f32).collect();
                if new.iter().sum::<f32>() <= 0.0 {
                    return refused("a point has nothing of any layer");
                }
                to_bytes(&new, &mut mix.shares[at * layers..][..layers]);
            }
            Ok(())
        })
    }

    /// The share of every layer at a place, 0 to 1. Empty without layers.
    pub fn ground_shares(&self, at: [f64; 2]) -> Vec<f32> {
        let Some(terrain) = &self.level.terrain else {
            return Vec::new();
        };
        let layers = terrain.layers.len();
        if let Some(land) = &terrain.land {
            return land::shares_at(land, terrain.size.into(), at).unwrap_or_default();
        }
        match &terrain.mix {
            Some(mix) => shares_at(mix, layers, terrain.size.into(), at),
            None => (0..layers).map(|i| f32::from(u8::from(i == 0))).collect(),
        }
    }
}

fn shares_at(mix: &LayerMix, layers: usize, size: f64, at: [f64; 2]) -> Vec<f32> {
    let (cell, part) = Points::new([mix.ncols, mix.nrows], size).cell_at(at);
    let mut out = vec![0.0; layers];
    for ([x, z], share) in Grid::corners(cell, part) {
        let start = (z * mix.ncols + x) * layers;
        for (sum, &byte) in out.iter_mut().zip(&mix.shares[start..]) {
            *sum += share as f32 * f32::from(byte) / 255.0;
        }
    }
    out
}
