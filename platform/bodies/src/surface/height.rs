//! Ground whose heights lie on a grid.
//!
//! The order of the triangles and of their corners is that of Box3D's `height_field.c` (MIT,
//! © Erin Catto), and cells are cut along the same diagonal as those of Forge's terrain.

use super::mesh::keep_near;
use super::ray::{Ray, RayHit};
use crate::math::{Aabb, Vec3};
use crate::shape::ShapeError;
use crate::simd::{Wide, on_widest};

/// Points and cells of a block along a side.
const SIDE: usize = 16;
/// Where nothing is.
const HOLE: u16 = u16::MAX;
/// The largest number for a height.
const TOP: f32 = 65534.0;

/// Ground over a rectangle around the origin, open where it has holes.
///
/// Cell `(column, row)` lies between four points and has the triangles `2 · (row · columns of cells +
/// column)`, which has the corner with the lowest `x` and `z`, and the one after that.
#[derive(Debug, Clone, PartialEq)]
pub struct Height {
    /// Cells along x and along z.
    columns: usize,
    rows: usize,
    /// How long and wide a cell is, and the corner of the ground with the lowest `x` and `z`.
    cell: [f32; 2],
    start: [f32; 2],
    /// Row by row, each within the range of its block. Two bytes are enough: over a block that rises
    /// by ten metres they are 0.15 mm apart.
    heights: Vec<u16>,
    blocks: Vec<Block>,
    /// One bit for each cell, or nothing at all.
    holes: Vec<u64>,
    /// One for each cell, or nothing at all.
    materials: Vec<u16>,
    bounds: Aabb,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Block {
    /// A point of this block has the height `base + step · number`.
    base: f32,
    step: f32,
    /// The cells of this block, which also have points of the next ones, are between these.
    low: f32,
    high: f32,
}

impl Height {
    /// `heights` lie in rows along z with `columns` values along x each. `size` is how long the
    /// ground is along x and z, and what heights are multiplied by. A height that is not a number is
    /// a hole in the triangles around it.
    pub fn new(heights: &[f32], columns: usize, size: Vec3) -> Result<Self, ShapeError> {
        if columns < 2 || heights.len() < 2 * columns || !heights.len().is_multiple_of(columns) {
            return Err(ShapeError::WrongLists);
        }
        if !size.is_finite() || heights.iter().any(|h| (h * size.y).is_infinite()) {
            return Err(ShapeError::NotFinite);
        }
        if size.x <= 0.0 || size.z <= 0.0 || size.y < 0.0 || heights.iter().all(|h| h.is_nan()) {
            return Err(ShapeError::TooThin);
        }
        let (cells, rows) = (columns - 1, heights.len() / columns - 1);
        if cells * rows > (u32::MAX / 4) as usize {
            return Err(ShapeError::WrongLists);
        }
        let mut height = Self {
            columns: cells,
            rows,
            cell: [size.x / cells as f32, size.z / rows as f32],
            start: [-0.5 * size.x, -0.5 * size.z],
            heights: vec![HOLE; heights.len()],
            blocks: Vec::new(),
            holes: Vec::new(),
            materials: Vec::new(),
            bounds: Aabb::EMPTY,
        };
        let across = columns.div_ceil(SIDE);
        for b in 0..across * (rows + 1).div_ceil(SIDE) {
            let (left, top) = (b % across * SIDE, b / across * SIDE);
            let points = (top..(top + SIDE).min(rows + 1))
                .flat_map(|row| (left..(left + SIDE).min(columns)).map(move |c| row * columns + c));
            let known = points.clone().map(|i| heights[i] * size.y);
            let (low, high) = known
                .filter(|h| !h.is_nan())
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), h| {
                    (low.min(h), high.max(h))
                });
            let nothing = low > high;
            let base = if nothing { 0.0 } else { low };
            let step = if nothing { 0.0 } else { (high - low) / TOP };
            if !step.is_finite() {
                return Err(ShapeError::NotFinite);
            }
            for i in points.filter(|&i| !heights[i].is_nan()) {
                let number = (heights[i] * size.y - base) / step.max(f32::MIN_POSITIVE);
                height.heights[i] = number.round().clamp(0.0, TOP) as u16;
            }
            height.blocks.push(Block {
                base,
                step,
                low: f32::INFINITY,
                high: f32::NEG_INFINITY,
            });
        }
        // Points at the border of a block also belong to the cells before them.
        for row in 0..=rows {
            for column in 0..columns {
                let Some(h) = height.at(column, row) else {
                    continue;
                };
                for z in row.saturating_sub(1) / SIDE..=row / SIDE {
                    for x in column.saturating_sub(1) / SIDE..=column / SIDE {
                        let block = &mut height.blocks[z * across + x];
                        block.low = block.low.min(h);
                        block.high = block.high.max(h);
                    }
                }
            }
        }
        let low = height
            .blocks
            .iter()
            .fold(f32::INFINITY, |m, b| m.min(b.low));
        let high = (height.blocks.iter()).fold(f32::NEG_INFINITY, |m, b| m.max(b.high));
        let end = height.place(cells, rows);
        height.bounds = Aabb {
            min: Vec3::new(height.start[0], low, height.start[1]),
            max: Vec3::new(end[0], high, end[1]),
        };
        Ok(height)
    }

    /// Opens the cells for which `open(column, row)` is true.
    pub fn with_holes(mut self, open: impl Fn(usize, usize) -> bool) -> Self {
        self.holes = vec![0; (self.columns * self.rows).div_ceil(64)];
        for i in 0..self.columns * self.rows {
            self.holes[i / 64] |= u64::from(open(i % self.columns, i / self.columns)) << (i % 64);
        }
        if self.holes.iter().all(|&bits| bits == 0) {
            self.holes = Vec::new();
        }
        self
    }

    /// `material(column, row)` says which of the collider's materials a cell is of.
    pub fn with_materials(mut self, material: impl Fn(usize, usize) -> u16) -> Self {
        let cells = 0..self.columns * self.rows;
        self.materials = cells
            .map(|i| material(i % self.columns, i / self.columns))
            .collect();
        self
    }

    pub fn bounds(&self) -> Aabb {
        self.bounds
    }

    /// Those in holes are counted as well.
    pub fn triangles(&self) -> u32 {
        (2 * self.columns * self.rows) as u32
    }

    /// Bytes that it takes.
    pub fn memory(&self) -> usize {
        size_of_val(&self.heights[..])
            + size_of_val(&self.blocks[..])
            + size_of_val(&self.holes[..])
            + size_of_val(&self.materials[..])
    }

    /// Where a point lies along x and z.
    #[inline(always)]
    fn place(&self, column: usize, row: usize) -> [f32; 2] {
        [
            self.start[0] + self.cell[0] * column as f32,
            self.start[1] + self.cell[1] * row as f32,
        ]
    }

    #[inline(always)]
    fn block(&self, column: usize, row: usize) -> &Block {
        &self.blocks[row / SIDE * (self.columns / SIDE + 1) + column / SIDE]
    }

    /// The height of a point.
    #[inline(always)]
    fn at(&self, column: usize, row: usize) -> Option<f32> {
        let number = self.heights[row * (self.columns + 1) + column];
        let block = self.block(column, row);
        (number != HOLE).then(|| block.base + block.step * f32::from(number))
    }

    /// The points at the corners of a triangle.
    #[inline(always)]
    fn points(&self, triangle: u32) -> [(usize, usize); 3] {
        let cell = triangle as usize / 2;
        let (x, z) = (cell % self.columns, cell / self.columns);
        if triangle.is_multiple_of(2) {
            [(x, z), (x, z + 1), (x + 1, z)]
        } else {
            [(x + 1, z + 1), (x + 1, z), (x, z + 1)]
        }
    }

    /// Whether it is not in a hole.
    #[inline]
    pub(super) fn is_there(&self, triangle: u32) -> bool {
        let cell = triangle as usize / 2;
        let open = self
            .holes
            .get(cell / 64)
            .is_some_and(|b| b >> (cell % 64) & 1 != 0);
        let known = |(x, z)| self.heights[z * (self.columns + 1) + x] != HOLE;
        !open && self.points(triangle).into_iter().all(known)
    }

    #[inline]
    pub(super) fn corners(&self, triangle: u32) -> [Vec3; 3] {
        self.points(triangle).map(|(column, row)| {
            let [x, z] = self.place(column, row);
            Vec3::new(x, self.at(column, row).unwrap_or(0.0), z)
        })
    }

    #[inline]
    pub(super) fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        let cell = triangle as usize / 2;
        let (x, z) = (cell % self.columns, cell / self.columns);
        let (inside, away) = match (edge, triangle % 2) {
            (0, 0) => (x > 0, -2),
            (0, _) => (x + 1 < self.columns, 2),
            (1, _) => (true, 0),
            (_, 0) => (z > 0, -2 * self.columns as i32),
            _ => (z + 1 < self.rows, 2 * self.columns as i32),
        };
        // Always one of the other kind, and it has the edge at the same number.
        let other = triangle.wrapping_add_signed(away) ^ 1;
        (inside && self.is_there(other)).then_some((other, edge))
    }

    #[inline]
    pub(super) fn material(&self, triangle: u32) -> u16 {
        let material = self.materials.get(triangle as usize / 2);
        material.copied().unwrap_or(0)
    }

    pub(super) fn has_materials(&self) -> bool {
        !self.materials.is_empty()
    }

    /// The cells along an axis that something between two places is in.
    #[inline(always)]
    fn cells(&self, axis: usize, low: f32, high: f32) -> std::ops::Range<usize> {
        let count = [self.columns, self.rows][axis];
        // What is on the border is in both cells, also when rounding has moved it.
        let more = 1e-6 * count as f32 * self.cell[axis];
        let cell = |v: f32| (v - self.start[axis]) / self.cell[axis];
        let (low, high) = (cell(low - more), cell(high + more));
        if high < 0.0 || low > count as f32 {
            return 0..0;
        }
        // Below zero and above the largest number, `as` stops at these.
        (low as usize).min(count - 1)..(high as usize).min(count - 1) + 1
    }

    pub(super) fn near(&self, area: &Aabb, out: &mut Vec<u32>) {
        let begin = out.len();
        if area.min.y > self.bounds.max.y || area.max.y < self.bounds.min.y {
            return;
        }
        let across = self.cells(0, area.min.x, area.max.x);
        for z in self.cells(1, area.min.z, area.max.z) {
            let mut x = across.start;
            while x < across.end {
                let end = ((x / SIDE + 1) * SIDE).min(across.end);
                let block = self.block(x, z);
                if block.low <= area.max.y && area.min.y <= block.high {
                    let row = 2 * z * self.columns;
                    let triangles = (row + 2 * x) as u32..(row + 2 * end) as u32;
                    out.extend(triangles.filter(|&t| self.is_there(t)));
                }
                x = end;
            }
        }
        only_near(self, area, out, begin);
    }

    pub(super) fn ray(&self, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> {
        let ray = Ray::new(from, way);
        let mut most = most;
        let mut hit = None;
        let whole = [0..self.columns.div_ceil(SIDE), 0..self.rows.div_ceil(SIDE)];
        self.on_the_way(SIDE, whole, from, way, &mut most, |x, z, part, most| {
            let block = self.block(x * SIDE, z * SIDE);
            let (a, b) = (from.y + way.y * part.0, from.y + way.y * part.1);
            let more = 1e-5 * (a.abs() + b.abs());
            if a.min(b) - more > block.high || a.max(b) + more < block.low {
                return;
            }
            let cells = [
                x * SIDE..((x + 1) * SIDE).min(self.columns),
                z * SIDE..((z + 1) * SIDE).min(self.rows),
            ];
            self.on_the_way(1, cells, from, way, most, |x, z, _, most| {
                let first = 2 * (z * self.columns + x) as u32;
                for t in [first, first + 1] {
                    if self.is_there(t) && ray.closer(most, &self.corners(t)) {
                        hit = Some(RayHit::new(*most, t));
                    }
                }
            });
        });
        hit
    }

    /// Calls `each` with those squares of `side` cells that a ray crosses, and with the part of the
    /// way that it needs for that. Those that it only just misses are among them.
    fn on_the_way(
        &self,
        side: usize,
        [across, down]: [std::ops::Range<usize>; 2],
        from: Vec3,
        way: Vec3,
        most: &mut f32,
        mut each: impl FnMut(usize, usize, (f32, f32), &mut f32),
    ) {
        // The part of the way between two lines across an axis.
        let between = |axis: usize, i: usize, (enter, leave): (f32, f32)| {
            let (from, way) = ([from.x, from.z][axis], [way.x, way.z][axis]);
            let cell = self.cell[axis];
            let low = self.start[axis] + cell * (i * side) as f32;
            let far = self.start[axis].abs() + from.abs();
            let more = 1e-3 * cell + 1e-6 * far;
            let (low, high) = (low - more - from, low + cell * side as f32 + more - from);
            if way == 0.0 {
                return (low <= 0.0 && high >= 0.0).then_some((enter, leave));
            }
            let (a, b) = (low / way, high / way);
            let part = (enter.max(a.min(b)), leave.min(a.max(b)));
            (part.0 <= part.1).then_some(part)
        };
        for i in 0..down.len() {
            let z = if way.z < 0.0 {
                down.end - 1 - i
            } else {
                down.start + i
            };
            let Some(row) = between(1, z, (0.0, *most)) else {
                continue;
            };
            // Only the columns that it gets to within this row.
            let squares = |v: f32| (v - self.start[0]) / (self.cell[0] * side as f32);
            let (a, b) = (from.x + way.x * row.0, from.x + way.x * row.1);
            let first = (squares(a.min(b)) - 1.0).max(0.0) as usize;
            let last = (squares(a.max(b)) + 1.0).max(0.0) as usize;
            for x in across.start.max(first)..across.end.min(last.saturating_add(1)) {
                if let Some(part) = between(0, x, row) {
                    each(x, z, part, most);
                }
            }
        }
    }
}

on_widest! {
    fn only_near(height: &Height, area: &Aabb, out: &mut Vec<u32>, begin: usize) = only_near_wide;
}

#[inline(always)]
fn only_near_wide<W: Wide>(height: &Height, area: &Aabb, out: &mut Vec<u32>, begin: usize) {
    keep_near::<W>(area, out, begin, |t| height.corners(t));
}
