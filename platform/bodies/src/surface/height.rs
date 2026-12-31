//! Ground whose heights lie on a grid.
//!
//! The order of the triangles and of their corners is that of Box3D's `height_field.c` (MIT,
//! © Erin Catto), and cells are cut along the same diagonal as those of Forge's terrain.

use super::ray::{Ray, RayHit};
use crate::math::{Aabb, Vec3, usable_vec};
use crate::shape::ShapeError;
use crate::tuning::MOST_GIVEN;

/// Points and cells of a block along a side.
const SIDE: usize = 16;
/// Where nothing is.
const HOLE: u16 = u16::MAX;
/// The largest number for a height.
const TOP: f32 = 65534.0;

/// Those of a block in a row, and the first of the next one.
type Heights = [f32; 24];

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
    /// Cells for each metre.
    per: [f32; 2],
    /// Row by row, each within the range of its block. Two bytes are enough: over a block that rises
    /// by ten metres they are 0.15 mm apart.
    heights: Vec<u16>,
    blocks: Vec<Block>,
    /// One bit for each cell, or nothing at all.
    holes: Vec<u64>,
    /// One for each cell or for each of the points of `mixed`, or nothing at all.
    materials: Vec<u16>,
    /// Points along x and along z between which materials are mixed.
    mixed: Option<[usize; 2]>,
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
        if !usable_vec(size) || heights.iter().any(|h| (h * size.y).abs() > MOST_GIVEN) {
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
            per: [cells as f32 / size.x, rows as f32 / size.z],
            heights: vec![HOLE; heights.len()],
            blocks: Vec::new(),
            holes: Vec::new(),
            materials: Vec::new(),
            mixed: None,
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
        self.mixed = None;
        self
    }

    /// Which of the collider's materials the ground is of at points that reach from edge to edge, row
    /// by row with `columns` along x. There can be more or fewer than of the heights. Between them the
    /// materials are mixed.
    pub fn with_mixed_materials(
        mut self,
        columns: usize,
        points: Vec<u16>,
    ) -> Result<Self, ShapeError> {
        let rows = points.len().checked_div(columns).unwrap_or(0);
        if columns < 2 || rows < 2 || rows * columns != points.len() {
            return Err(ShapeError::WrongLists);
        }
        self.mixed = Some([columns, rows]);
        self.materials = points;
        Ok(self)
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
        // There are fewer than 2³¹, and only such numbers become an `f32` without a jump.
        [
            self.start[0] + self.cell[0] * column as i32 as f32,
            self.start[1] + self.cell[1] * row as i32 as f32,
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

    /// The heights at the corners of a cell: the two with the lower `z` first, each with the lower
    /// `x` first. One that is missing is not a number.
    #[inline(always)]
    fn around(&self, column: usize, row: usize) -> [f32; 4] {
        let at = |column, row| self.at(column, row).unwrap_or(f32::NAN);
        if column % SIDE == SIDE - 1 || row % SIDE == SIDE - 1 {
            return [
                at(column, row),
                at(column + 1, row),
                at(column, row + 1),
                at(column + 1, row + 1),
            ];
        }
        let block = self.block(column, row);
        let wide = self.columns + 1;
        let first = &self.heights[row * wide + column..][..2];
        let second = &self.heights[(row + 1) * wide + column..][..2];
        [first[0], first[1], second[0], second[1]].map(|number| {
            if number == HOLE {
                f32::NAN
            } else {
                block.base + block.step * f32::from(number)
            }
        })
    }

    /// Where points with this number lie along x or z, also those before the first one.
    #[inline(always)]
    pub(super) fn along(&self, axis: usize, number: i64) -> f32 {
        self.start[axis] + self.cell[axis] * number as f32
    }

    /// Cells along x and along z.
    pub(super) fn sides(&self) -> [usize; 2] {
        [self.columns, self.rows]
    }

    /// Cells for each metre along x and along z.
    pub(super) fn per(&self) -> [f32; 2] {
        self.per
    }

    pub(super) fn has_holes(&self) -> bool {
        !self.holes.is_empty()
    }

    pub(super) fn is_open_at(&self, column: i64, row: i64) -> bool {
        let inside = |n: i64, count: usize| (0..count as i64).contains(&n);
        inside(column, self.columns)
            && inside(row, self.rows)
            && self.is_open(row as usize * self.columns + column as usize)
    }

    /// The heights of eight points in a row, not a number where none is.
    #[inline(always)]
    pub(super) fn eight(&self, column: i64, row: i64) -> [f32; 8] {
        let wide = self.columns + 1;
        if row < 0 || row > self.rows as i64 {
            return [f32::NAN; 8];
        }
        let row = row as usize;
        // Loops and no closures: within wide instructions each closure can become a call.
        let mut heights = [f32::NAN; 8];
        if column < 0 || column as usize + 8 > wide {
            for (column, height) in (column..).zip(&mut heights) {
                if (0..wide as i64).contains(&column) {
                    *height = self.at(column as usize, row).unwrap_or(f32::NAN);
                }
            }
            return heights;
        }
        let column = column as usize;
        let numbers = self.heights[row * wide + column..].first_chunk::<8>();
        let numbers = numbers.unwrap_or(&[HOLE; 8]);
        let (one, two) = (self.block(column, row), self.block(column + 7, row));
        let here = SIDE - column % SIDE;
        for (i, (height, &number)) in heights.iter_mut().zip(numbers).enumerate() {
            let block = if i < here { one } else { two };
            if number != HOLE {
                *height = block.base + block.step * f32::from(number);
            }
        }
        heights
    }

    #[inline(always)]
    fn is_open(&self, cell: usize) -> bool {
        let bits = self.holes.get(cell / 64);
        bits.is_some_and(|b| b >> (cell % 64) & 1 != 0)
    }

    /// Column and row of a cell.
    #[inline(always)]
    fn cell_at(&self, cell: usize) -> (usize, usize) {
        // Shorter numbers divide faster.
        let (cell, columns) = (cell as u32, self.columns as u32);
        ((cell % columns) as usize, (cell / columns) as usize)
    }

    /// The points at the corners of a triangle.
    #[inline(always)]
    fn points(&self, triangle: u32) -> [(usize, usize); 3] {
        let (x, z) = self.cell_at(triangle as usize / 2);
        if triangle.is_multiple_of(2) {
            [(x, z), (x, z + 1), (x + 1, z)]
        } else {
            [(x + 1, z + 1), (x + 1, z), (x, z + 1)]
        }
    }

    /// Whether it is not in a hole.
    #[inline]
    pub(super) fn is_there(&self, triangle: u32) -> bool {
        let known = |(x, z)| self.heights[z * (self.columns + 1) + x] != HOLE;
        !self.is_open(triangle as usize / 2) && self.points(triangle).into_iter().all(known)
    }

    #[inline]
    pub(super) fn corners(&self, triangle: u32) -> [Vec3; 3] {
        let (x, z) = self.cell_at(triangle as usize / 2);
        let two = self.two(x, z, self.around(x, z));
        // A corner that is missing belongs to no triangle that is there.
        two[triangle as usize % 2].map(|p| {
            if p.y.is_nan() {
                Vec3::new(p.x, 0.0, p.z)
            } else {
                p
            }
        })
    }

    /// Both triangles of a cell.
    #[inline(always)]
    fn two(&self, x: usize, z: usize, [a, b, c, d]: [f32; 4]) -> [[Vec3; 3]; 2] {
        let ([left, front], [right, back]) = (self.place(x, z), self.place(x + 1, z + 1));
        let (b, c) = (Vec3::new(right, b, front), Vec3::new(left, c, back));
        [
            [Vec3::new(left, a, front), c, b],
            [Vec3::new(right, d, back), b, c],
        ]
    }

    #[inline]
    pub(super) fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        let (x, z) = self.cell_at(triangle as usize / 2);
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

    /// The materials at a place on a triangle, and how much of each.
    pub(super) fn materials(&self, triangle: u32, at: Vec3) -> [(u16, f32); 4] {
        let Some(points) = self.mixed else {
            let material = self.materials.get(triangle as usize / 2);
            return [(material.copied().unwrap_or(0), 0.25); 4];
        };
        let [(x, u), (z, v)] = [(0, at.x), (1, at.z)].map(|(axis, at)| {
            let whole = self.cell[axis] * [self.columns, self.rows][axis] as f32;
            let last = (points[axis] - 1) as f32;
            let along = ((at - self.start[axis]) / whole * last).clamp(0.0, last);
            let first = (along as usize).min(points[axis] - 2);
            (first, along - first as f32)
        });
        [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(right, down)| {
            let part = |far: usize, part: f32| if far == 1 { part } else { 1.0 - part };
            let number = self.materials[(z + down) * points[0] + x + right];
            (number, part(right, u) * part(down, v))
        })
    }

    pub(super) fn has_materials(&self) -> bool {
        !self.materials.is_empty()
    }

    /// The cells along an axis that something between two places is in.
    #[inline(always)]
    pub(super) fn cells(&self, axis: usize, low: f32, high: f32) -> std::ops::Range<usize> {
        let count = [self.columns, self.rows][axis];
        // What is on the border is in both cells, also when rounding has moved it.
        let more = 1e-6 * count as f32 * self.cell[axis];
        let cell = |v: f32| (v - self.start[axis]) * self.per[axis];
        let (low, high) = (cell(low - more), cell(high + more));
        if high < 0.0 || low > count as f32 {
            return 0..0;
        }
        // Below zero and above the largest number, `as` stops at these.
        (low as usize).min(count - 1)..(high as usize).min(count - 1) + 1
    }

    /// Adds the numbers of the triangles whose heights meet those of a box that they are under, over
    /// or in, in rising order.
    pub(super) fn near(&self, area: &Aabb, out: &mut Vec<u32>) {
        self.each_cell(area, |x, z, two, _| {
            let first = 2 * (z * self.columns + x) as u32;
            match two {
                [true, true] => out.extend_from_slice(&[first, first + 1]),
                [true, _] => out.push(first),
                _ => out.push(first + 1),
            }
        });
    }

    /// The same with their corners.
    #[inline]
    pub(super) fn each_triangle(&self, area: &Aabb, mut each: impl FnMut(u32, [Vec3; 3])) {
        self.each_cell(area, |x, z, there, heights| {
            let first = 2 * (z * self.columns + x) as u32;
            let [one, two] = self.two(x, z, heights);
            if there[0] {
                each(first, one);
            }
            if there[1] {
                each(first + 1, two);
            }
        });
    }

    /// The heights of the points from `start` to `end` in a row, those that are missing not a number.
    /// Only the last may be in the next block. What comes after them in `out` means nothing.
    #[inline(always)]
    fn unpack(&self, start: usize, end: usize, row: usize, out: &mut Heights) {
        let block = self.block(start, row);
        let from = row * (self.columns + 1) + start;
        let numbers = &self.heights[from..];
        for (k, eight) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            if 8 * k > end - start {
                break;
            }
            let mut last = [HOLE; 8];
            let known = numbers[8 * k..].first_chunk::<8>().unwrap_or_else(|| {
                let left = &numbers[8 * k..];
                last[..left.len()].copy_from_slice(left);
                &last
            });
            *eight = known.map(|number| {
                let height = block.base + block.step * f32::from(number);
                if number == HOLE { f32::NAN } else { height }
            });
        }
        if end.is_multiple_of(SIDE) {
            out[end - start] = self.at(end, row).unwrap_or(f32::NAN);
        }
    }

    /// Calls `each` with column and row of the cells near a box, with which of the two triangles is,
    /// one at least, and with the heights as [`Self::around`] has them.
    #[inline(always)]
    fn each_cell(&self, area: &Aabb, mut each: impl FnMut(usize, usize, [bool; 2], [f32; 4])) {
        let (low, high) = (area.min.y, area.max.y);
        if low > self.bounds.max.y || high < self.bounds.min.y {
            return;
        }
        let across = self.cells(0, area.min.x, area.max.x);
        let within_one = across.start / SIDE == across.end.saturating_sub(1) / SIDE;
        // Of two rows of points, by turns the front and the back of a row of cells, and which was last.
        let mut points = [[0.0; 24]; 2];
        let mut known = usize::MAX;
        for z in self.cells(1, area.min.z, area.max.z) {
            let mut start = across.start;
            while start < across.end {
                let run = start..((start / SIDE + 1) * SIDE).min(across.end);
                start = run.end;
                let block = self.block(run.start, z);
                if block.low > high || low > block.high {
                    continue;
                }
                if !within_one || known != z {
                    self.unpack(run.start, run.end, z, &mut points[z % 2]);
                }
                self.unpack(run.start, run.end, z + 1, &mut points[(z + 1) % 2]);
                known = z + 1;
                let (front, back) = (&points[z % 2], &points[(z + 1) % 2]);
                for (x, (ab, cd)) in run.zip(front.windows(2).zip(back.windows(2))) {
                    let heights @ [a, b, c, d] = [ab[0], ab[1], cd[0], cd[1]];
                    // Most often a point that both triangles have is in the box, and none is missing.
                    let two = if b <= high && b >= low && !(a + c + d).is_nan() {
                        [true; 2]
                    } else {
                        let meets = |one: f32| {
                            let all = [one, b, c];
                            let apart =
                                all.iter().all(|&h| h > high) || all.iter().all(|&h| h < low);
                            !(one + b + c).is_nan() && !apart
                        };
                        [meets(a), meets(d)]
                    };
                    if (two[0] || two[1]) && !self.is_open(z * self.columns + x) {
                        each(x, z, two, heights);
                    }
                }
            }
        }
    }

    /// Walks from cell to cell along the lines of the grid, after Amanatides and Woo, "A Fast Voxel
    /// Traversal Algorithm for Ray Tracing" (1987), first over blocks, and within those that the ray does
    /// not pass above or below.
    pub(super) fn ray(&self, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> {
        let mut walk = Walk::new(self, from, way, most)?;
        let lines = [self.columns as i32, self.rows as i32];
        let mut now = walk.begin;
        let mut block = [0, 1].map(|a| walk.cell(a, now, 0, lines[a]) / SIDE as i32);
        loop {
            let first = block.map(|b| b * SIDE as i32);
            let last = [0, 1].map(|a| (first[a] + SIDE as i32).min(lines[a]));
            let (axis, then) = walk.next([
                if walk.forward[0] { last[0] } else { first[0] },
                if walk.forward[1] { last[1] } else { first[1] },
            ]);
            let here = self.block(first[0] as usize, first[1] as usize);
            if let Some((start, end)) = walk.within(here.low, here.high, (now, then.min(walk.end)))
                && let Some(hit) = walk.through(self, first, last, (start, end))
            {
                return Some(hit);
            }
            if then >= walk.end {
                return None;
            }
            now = then.max(now);
            block[axis] += if walk.forward[axis] { 1 } else { -1 };
            if block[axis] < 0 || block[axis] * SIDE as i32 >= lines[axis] {
                return None;
            }
        }
    }
}

/// A ray that goes over the cells of a grid. Places along x and z are measured in cells.
struct Walk {
    ray: Ray,
    from: Vec3,
    way: Vec3,
    most: f32,
    /// The part of its way over the ground and between its lowest and its highest point.
    begin: f32,
    end: f32,
    /// Where it starts along x and z, how far it goes, and one over that.
    at: [f32; 2],
    goes: [f32; 2],
    per: [f32; 2],
    forward: [bool; 2],
    /// One over how far it goes up.
    per_up: f32,
    /// So much higher or lower still counts, and so near to another cell.
    more_up: f32,
    more: [f32; 2],
}

impl Walk {
    #[inline(always)]
    fn new(ground: &Height, from: Vec3, way: Vec3, most: f32) -> Option<Self> {
        let [x, z] = [(0, from.x, way.x), (1, from.z, way.z)].map(|(a, from, way)| {
            let per = ground.per[a];
            let at = (from - ground.start[a]) * per;
            let more = 1e-4 + 1e-6 * (from.abs() + ground.start[a].abs()) * per;
            (at, way * per, more)
        });
        let bounds = &ground.bounds;
        let goes = [x.1, z.1];
        let mut walk = Self {
            ray: Ray::new(from, way),
            from,
            way,
            most,
            begin: 0.0,
            end: most,
            at: [x.0, z.0],
            goes,
            per: [1.0 / goes[0], 1.0 / goes[1]],
            forward: [goes[0] >= 0.0, goes[1] >= 0.0],
            per_up: 1.0 / way.y,
            more_up: 1e-5 * (from.y.abs() + bounds.min.y.abs() + bounds.max.y.abs()),
            more: [x.2, z.2],
        };
        let mut whole = walk.within(bounds.min.y, bounds.max.y, (0.0, most))?;
        for (a, count) in [ground.columns, ground.rows].into_iter().enumerate() {
            let (low, high) = (-walk.more[a], count as f32 + walk.more[a]);
            whole = part_between(
                low - walk.at[a],
                high - walk.at[a],
                goes[a],
                walk.per[a],
                whole,
            )?;
        }
        (walk.begin, walk.end) = whole;
        Some(walk)
    }

    /// The part of the way between two heights, or a little more.
    #[inline(always)]
    fn within(&self, low: f32, high: f32, part: (f32, f32)) -> Option<(f32, f32)> {
        let (low, high) = (
            low - self.more_up - self.from.y,
            high + self.more_up - self.from.y,
        );
        part_between(low, high, self.way.y, self.per_up, part)
    }

    #[inline(always)]
    fn place(&self, axis: usize, now: f32) -> f32 {
        self.at[axis] + self.goes[axis] * now
    }

    /// The cell that it is in, of those from `first` to before `last`.
    #[inline(always)]
    fn cell(&self, axis: usize, now: f32, first: i32, last: i32) -> i32 {
        (self.place(axis, now) as i32).clamp(first, last - 1)
    }

    /// Which of two lines, one across each axis, it meets first, and when.
    #[inline(always)]
    fn next(&self, lines: [i32; 2]) -> (usize, f32) {
        let when = |a: usize| {
            if self.goes[a] == 0.0 {
                f32::INFINITY
            } else {
                (lines[a] as f32 - self.at[a]) * self.per[a]
            }
        };
        let (x, z) = (when(0), when(1));
        if x < z { (0, x) } else { (1, z) }
    }

    /// Goes over the cells of a block, from `first` to before `last`.
    #[inline(always)]
    fn through(
        &mut self,
        ground: &Height,
        first: [i32; 2],
        last: [i32; 2],
        (start, end): (f32, f32),
    ) -> Option<RayHit> {
        let mut cell = [0, 1].map(|a| self.cell(a, start, first[a], last[a]));
        let ahead = self.forward.map(i32::from);
        let mut now = start;
        if self.is_near(0, now, cell[0]) || self.is_near(1, now, cell[1]) {
            let hit = self.around(ground, now);
            if hit.is_some() {
                return hit;
            }
        }
        loop {
            let (axis, then) = self.next([cell[0] + ahead[0], cell[1] + ahead[1]]);
            let until = then.min(end);
            if let Some(hit) = self.look(ground, cell, (now, until)) {
                return Some(hit);
            }
            let other = 1 - axis;
            let near = self.is_near(other, until, cell[other]);
            if (near || then > end && self.is_near(axis, until, cell[axis]))
                && let Some(hit) = self.around(ground, until)
            {
                return Some(hit);
            }
            if then >= end {
                return None;
            }
            now = then.max(now);
            cell[axis] += 2 * ahead[axis] - 1;
            if cell[axis] < first[axis] || cell[axis] >= last[axis] {
                return None;
            }
        }
    }

    /// Whether it is next to the border of a cell that it is in.
    #[inline(always)]
    fn is_near(&self, axis: usize, now: f32, cell: i32) -> bool {
        let into = self.place(axis, now) - cell as f32;
        !(into >= self.more[axis] && into <= 1.0 - self.more[axis])
    }

    /// Where it passes a corner or runs along a line, rounding decides which cells it is in, so all are
    /// looked at.
    #[cold]
    #[inline(never)]
    fn around(&mut self, ground: &Height, now: f32) -> Option<RayHit> {
        let [across, down] = [(0, ground.columns), (1, ground.rows)].map(|(a, count)| {
            let at = self.place(a, now);
            let cell = |v: f32| (v.floor() as i32).clamp(0, count as i32 - 1);
            cell(at - self.more[a])..=cell(at + self.more[a])
        });
        let mut hit = None;
        for z in down {
            for x in across.clone() {
                hit = self.look(ground, [x, z], (self.begin, self.end)).or(hit);
            }
        }
        hit
    }

    /// Where it meets the triangles of a cell, over which it is in this part of its way.
    #[inline(always)]
    fn look(&mut self, ground: &Height, cell: [i32; 2], part: (f32, f32)) -> Option<RayHit> {
        let [x, z] = cell.map(|c| c as usize);
        let heights @ [a, b, c, d] = ground.around(x, z);
        let (low, high) = (a.min(b).min(c.min(d)), a.max(b).max(c.max(d)));
        let ends = [part.0, part.1].map(|t| self.from.y + self.way.y * t);
        let above = ends[0].min(ends[1]) > high + self.more_up;
        if above || ends[0].max(ends[1]) < low - self.more_up {
            return None;
        }
        let cell = z * ground.columns + x;
        if ground.is_open(cell) {
            return None;
        }
        let mut hit = None;
        for (i, corners) in ground.two(x, z, heights).iter().enumerate() {
            let there = !(corners[0].y + corners[1].y + corners[2].y).is_nan();
            if there && self.ray.closer(&mut self.most, corners) {
                hit = Some(RayHit::new(self.most, (2 * cell + i) as u32));
            }
        }
        hit
    }
}

/// The part of a way that is between `low` and `high`, seen from where it starts, along an axis.
#[inline(always)]
fn part_between(
    low: f32,
    high: f32,
    way: f32,
    per: f32,
    (enter, leave): (f32, f32),
) -> Option<(f32, f32)> {
    if way == 0.0 {
        return (low <= 0.0 && high >= 0.0).then_some((enter, leave));
    }
    let (a, b) = (low * per, high * per);
    let part = (enter.max(a.min(b)), leave.min(a.max(b)));
    (part.0 <= part.1).then_some(part)
}
