//! A few cells of ground from heights, with all that something round on them asks for.
//!
//! What games have most of are balls and capsules on such ground. For these it is quicker to work out the
//! cells below them anew in each step than to keep a list of triangles: where a cell is, which way its two
//! triangles look and what is beside them follows from the heights around it.

use std::ops::Range;

use super::height::Height;
use super::seams::Ground;
use super::triangle::Triangle;
use crate::hull::Plane;
use crate::math::{Aabb, Vec3};
use crate::simd::{Wide, Wide3};

/// Points along a side. Around the cells that something is over there is one more on each side, for
/// what is beyond their edges and corners.
const POINTS: usize = 8;
/// So something can be over this many along a side.
const MOST_OVER: usize = POINTS - 3;

/// Places are measured from a point near the cells and so are as exact far from the middle.
///
/// Triangle `16 · row + 2 · column` is the lower one of a cell, and the one after it the upper one.
pub struct Patch {
    /// Column and row in the ground of the first cell, which may be outside of it.
    first: [i64; 2],
    /// Cells in a row of the ground.
    columns: i64,
    /// The cells that something is over.
    over: [Range<usize>; 2],
    x: [f32; POINTS],
    z: [f32; POINTS],
    /// Not a number where nothing is.
    heights: [[f32; POINTS]; POINTS],
    /// For each row of cells of the lower and of the upper triangles.
    normals: [[[[f32; 8]; 3]; 2]; POINTS],
    /// As bits.
    there: [[u32; 2]; POINTS],
}

impl Patch {
    /// The cells around `area`, measured from `at`. `None` if there are too many.
    #[inline(always)]
    pub fn new<W: Wide>(ground: &Height, area: &Aabb, at: Vec3) -> Option<Self> {
        let cells = [
            ground.cells(0, area.min.x, area.max.x),
            ground.cells(1, area.min.z, area.max.z),
        ];
        if cells[0].len().max(cells[1].len()) > MOST_OVER {
            return None;
        }
        let first = [cells[0].start as i64 - 1, cells[1].start as i64 - 1];
        let along = |axis: usize, at: f32| {
            std::array::from_fn(|i| ground.along(axis, first[axis] + i as i64) - at)
        };
        let mut patch = Self {
            first,
            columns: ground.sides()[0] as i64,
            over: [1..1 + cells[0].len(), 1..1 + cells[1].len()],
            x: along(0, at.x),
            z: along(1, at.z),
            heights: [[f32::NAN; POINTS]; POINTS],
            normals: [[[[0.0; 8]; 3]; 2]; POINTS],
            there: [[0; 2]; POINTS],
        };
        let points = cells[1].len() + 3;
        for (row, heights) in patch.heights.iter_mut().enumerate().take(points) {
            *heights = ground
                .eight(first[0], first[1] + row as i64)
                .map(|h| h - at.y);
        }
        let [per_x, per_z] = ground.per().map(W::all);
        let one = W::all(1.0);
        let next = |row: &[f32; POINTS]| {
            let [_, b, c, d, e, f, g, h] = *row;
            W::from_array([b, c, d, e, f, g, h, f32::NAN])
        };
        for row in 0..points - 1 {
            let (front, back) = (&patch.heights[row], &patch.heights[row + 1]);
            let (a, b) = (W::from_array(*front), next(front));
            let (c, d) = (W::from_array(*back), next(back));
            let rises = [[b.sub(a), c.sub(a)], [d.sub(c), d.sub(b)]];
            for (half, [x, z]) in rises.into_iter().enumerate() {
                let (x, z) = (x.mul(per_x), z.mul(per_z));
                let up = one.div(one.add(x.mul(x)).add(z.mul(z)).sqrt());
                patch.normals[row][half] =
                    [x.neg().mul(up), up, z.neg().mul(up)].map(Wide::to_array);
                // What is not a number is not even itself.
                patch.there[row][half] = up.at_most(up).bits();
            }
            if ground.has_holes() {
                let open = (0..POINTS as i64)
                    .filter(|&i| ground.is_open_at(first[0] + i, first[1] + row as i64))
                    .fold(0, |bits, i| bits | 1 << i);
                patch.there[row] = patch.there[row].map(|bits| bits & !open);
            }
        }
        Some(patch)
    }

    /// Calls `each` with the triangles that have one of the points at most `most` above their plane, and
    /// the middle of the two not below it, in rising order.
    #[inline(always)]
    pub fn each_below<W: Wide>(
        &self,
        points: [Vec3; 2],
        most: f32,
        mut each: impl FnMut(Triangle),
    ) {
        let points = points.map(Wide3::<W>::all);
        let x = W::from_array(self.x);
        let mut far = [f32::NAN; 8];
        far[..7].copy_from_slice(&self.x[1..]);
        let far = W::from_array(far);
        let cells = (1 << self.over[0].end) - (1 << self.over[0].start);
        for row in self.over[1].clone() {
            let (near_z, far_z) = (W::all(self.z[row]), W::all(self.z[row + 1]));
            // A corner of each that lies on the edge that the two do not share.
            let mut shifted = [f32::NAN; 8];
            shifted[..7].copy_from_slice(&self.heights[row + 1][1..]);
            let corners = [
                Wide3::new(x, W::from_array(self.heights[row]), near_z),
                Wide3::new(far, W::from_array(shifted), far_z),
            ];
            let mut offsets = [[0.0; 8]; 2];
            let mut found = [0; 2];
            for half in 0..2 {
                let [nx, ny, nz] = self.normals[row][half].map(W::from_array);
                let normal = Wide3::new(nx, ny, nz);
                let offset = normal.dot(corners[half]);
                let [one, two] = points.map(|p| normal.dot(p).sub(offset));
                let near = one.min(two).at_most(W::all(most));
                let above = W::zero().at_most(one.add(two));
                found[half] = near.and(above).bits() & self.there[row][half] & cells;
                offsets[half] = offset.to_array();
            }
            let mut left = found[0] | found[1];
            while left != 0 {
                let column = left.trailing_zeros() as usize;
                left &= left - 1;
                for half in (0..2).filter(|&half| found[half] >> column & 1 != 0) {
                    let here = (2 * (row * POINTS + column) + half) as u32;
                    let cell =
                        (self.first[1] + row as i64) * self.columns + self.first[0] + column as i64;
                    each(Triangle {
                        number: 2 * cell as u32 + half as u32,
                        here,
                        corners: self.corners_of(here),
                        plane: Plane {
                            normal: self.normal_of(here),
                            offset: offsets[half][column],
                        },
                    });
                }
            }
        }
    }

    #[inline(always)]
    fn point(&self, column: usize, row: usize) -> Vec3 {
        let (column, row) = (column % POINTS, row % POINTS);
        Vec3::new(self.x[column], self.heights[row][column], self.z[row])
    }

    #[inline(always)]
    fn corners_of(&self, triangle: u32) -> [Vec3; 3] {
        let (x, z) = (
            triangle as usize / 2 % POINTS,
            triangle as usize / (2 * POINTS),
        );
        let (b, c) = (self.point(x + 1, z), self.point(x, z + 1));
        if triangle.is_multiple_of(2) {
            [self.point(x, z), c, b]
        } else {
            [self.point(x + 1, z + 1), b, c]
        }
    }

    #[inline(always)]
    fn normal_of(&self, triangle: u32) -> Vec3 {
        let (x, z) = (
            triangle as usize / 2 % POINTS,
            triangle as usize / (2 * POINTS),
        );
        let [nx, ny, nz] = &self.normals[z % POINTS][triangle as usize % 2];
        Vec3::new(nx[x], ny[x], nz[x])
    }
}

impl Ground for &Patch {
    #[inline(always)]
    fn corners(&self, triangle: u32) -> [Vec3; 3] {
        self.corners_of(triangle)
    }

    #[inline(always)]
    fn normal(&self, triangle: u32) -> Vec3 {
        self.normal_of(triangle)
    }

    /// As [`Height::beyond`]. Whatever is next to a triangle that something is over is in here.
    #[inline(always)]
    fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        let row = 2 * POINTS as u32;
        let other = match (edge, triangle % 2) {
            (0, 0) => triangle.wrapping_sub(2),
            (0, _) => triangle + 2,
            (1, _) => triangle,
            (_, 0) => triangle.wrapping_sub(row),
            _ => triangle + row,
        } ^ 1;
        let there = self.there.get((other / row) as usize)?;
        (there[other as usize % 2] >> (other % row / 2) & 1 != 0).then_some((other, edge))
    }
}
