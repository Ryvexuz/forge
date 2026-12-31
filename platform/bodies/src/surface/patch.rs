//! A few cells of ground from heights, with all that something on them asks for.
//!
//! What games have most of are small things on such ground. For these it is quicker to work out the cells
//! below them anew in each step than to keep a list of triangles: where a cell is, which way its two
//! triangles look and what is beside them follows from the heights around it.

use std::ops::Range;

use super::height::Height;
use super::seams::Ground;
use super::triangle::Triangle;
use crate::hull::Plane;
use crate::math::{Aabb, Mat3, Vec3};
use crate::simd::{Wide, Wide3};

/// Points along a side. Around the cells that something is over there is one more on each side, for
/// what is beyond their edges and corners.
const POINTS: usize = 8;
/// So something can be over this many along a side.
const MOST_OVER: usize = POINTS - 3;

/// Along each axis of eight points or directions.
type Eight = [[f32; POINTS]; 3];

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
    /// Row by row. Not a number where nothing is.
    points: [Eight; POINTS],
    /// For each row of cells of the lower and of the upper triangles.
    normals: [[Eight; 2]; POINTS],
    /// As bits.
    there: [[u32; 2]; POINTS],
}

impl Patch {
    /// The cells around `area`, measured from `at` and then turned. `None` if there are too many.
    #[inline(always)]
    pub fn new<W: Wide>(
        ground: &Height,
        area: &Aabb,
        at: Vec3,
        turn: Option<&Mat3>,
    ) -> Option<Self> {
        let cells = [
            ground.cells(0, area.min.x, area.max.x),
            ground.cells(1, area.min.z, area.max.z),
        ];
        if cells[0].len().max(cells[1].len()) > MOST_OVER {
            return None;
        }
        let first = [cells[0].start as i64 - 1, cells[1].start as i64 - 1];
        let along = |axis: usize, at: f32| -> [f32; POINTS] {
            std::array::from_fn(|i| ground.along(axis, first[axis] + i as i64) - at)
        };
        let (x, z) = (W::from_array(along(0, at.x)), along(1, at.z));
        let mut patch = Self {
            first,
            columns: ground.sides()[0] as i64,
            over: [1..1 + cells[0].len(), 1..1 + cells[1].len()],
            points: [[[f32::NAN; POINTS]; 3]; POINTS],
            normals: [[[[0.0; POINTS]; 3]; 2]; POINTS],
            there: [[0; 2]; POINTS],
        };
        let [per_x, per_z] = ground.per();
        let (per_x, per_z) = (W::all(per_x), W::all(per_z));
        let one = W::all(1.0);
        let mut back = [0.0; POINTS];
        for row in 0..cells[1].len() + 3 {
            let front = back;
            back = ground
                .eight(first[0], first[1] + row as i64)
                .map(|h| h - at.y);
            let points = Wide3::new(x, W::from_array(back), W::all(z[row]));
            patch.points[row] = turned(turn, points).to_arrays();
            let Some(row) = row.checked_sub(1) else {
                continue;
            };
            let (a, b) = (W::from_array(front), next::<W>(&front));
            let (c, d) = (W::from_array(back), next::<W>(&back));
            let rises = [[b.sub(a), c.sub(a)], [d.sub(c), d.sub(b)]];
            for (half, [x, z]) in rises.into_iter().enumerate() {
                let (x, z) = (x.mul(per_x), z.mul(per_z));
                let up = one.div(one.add(x.mul(x)).add(z.mul(z)).sqrt());
                let normal = Wide3::new(x.neg().mul(up), up, z.neg().mul(up));
                patch.normals[row][half] = turned(turn, normal).to_arrays();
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
    pub fn each_below<W: Wide>(&self, points: [Vec3; 2], most: f32, each: impl FnMut(Triangle)) {
        let points = points.map(Wide3::<W>::all);
        self.each::<W>(
            |_, normal, offset| {
                let [one, two] = points.map(|p| normal.dot(p).sub(offset));
                let near = one.min(two).at_most(W::all(most));
                near.and(W::zero().at_most(one.add(two)))
            },
            each,
        );
    }

    /// Calls `each` with the triangles whose box meets another box, in rising order.
    #[inline(always)]
    pub fn each_in<W: Wide>(&self, area: &Aabb, each: impl FnMut(Triangle)) {
        let (min, max) = (Wide3::<W>::all(area.min), Wide3::<W>::all(area.max));
        let meets = |a: W, b: W, c: W, min: W, max: W| {
            (a.min(b).min(c).at_most(max)).and(min.at_most(a.max(b).max(c)))
        };
        self.each::<W>(
            |[a, b, c], _, _| {
                meets(a.x, b.x, c.x, min.x, max.x)
                    .and(meets(a.y, b.y, c.y, min.y, max.y))
                    .and(meets(a.z, b.z, c.z, min.z, max.z))
            },
            each,
        );
    }

    /// Calls `each` with those for which `is_near` says so. That gets the corners, the normals and the
    /// offsets of the planes of eight at a time.
    #[inline(always)]
    fn each<W: Wide>(
        &self,
        is_near: impl Fn([Wide3<W>; 3], Wide3<W>, W) -> W,
        mut each: impl FnMut(Triangle),
    ) {
        let cells = (1 << self.over[0].end) - (1 << self.over[0].start);
        for row in self.over[1].clone() {
            let (front, back) = (&self.points[row], &self.points[row + 1]);
            let (a, b, c, d) = (
                Wide3::from_arrays(front),
                shifted(front),
                Wide3::from_arrays(back),
                shifted(back),
            );
            let mut offsets = [[0.0; 8]; 2];
            let mut found = [0; 2];
            for (half, corners) in [[a, c, b], [d, b, c]].into_iter().enumerate() {
                let normal = Wide3::<W>::from_arrays(&self.normals[row][half]);
                let offset = normal.dot(corners[0]);
                found[half] =
                    is_near(corners, normal, offset).bits() & self.there[row][half] & cells;
                offsets[half] = offset.to_array();
            }
            let mut left = found[0] | found[1];
            while left != 0 {
                let column = left.trailing_zeros() as usize;
                left &= left - 1;
                let cell =
                    (self.first[1] + row as i64) * self.columns + self.first[0] + column as i64;
                for half in (0..2).filter(|&half| found[half] >> column & 1 != 0) {
                    let here = (2 * (row * POINTS + column) + half) as u32;
                    each(Triangle {
                        in_front: false,
                        number: 2 * cell as u32 + half as u32,
                        here,
                        corners: Ground::corners(&self, here),
                        plane: Plane {
                            normal: Ground::normal(&self, here),
                            offset: offsets[half][column],
                        },
                    });
                }
            }
        }
    }

    #[inline(always)]
    fn point(&self, column: usize, row: usize) -> Vec3 {
        let [x, y, z] = &self.points[row % POINTS];
        let column = column % POINTS;
        Vec3::new(x[column], y[column], z[column])
    }
}

/// Functions and not closures: only these are sure to become part of what has the wide instructions.
#[inline(always)]
fn turned<W: Wide>(turn: Option<&Mat3>, v: Wide3<W>) -> Wide3<W> {
    let Some(turn) = turn else {
        return v;
    };
    let [a, b, c] = &turn.cols;
    Wide3::all(*a) * v.x + Wide3::all(*b) * v.y + Wide3::all(*c) * v.z
}

#[inline(always)]
fn shifted<W: Wide>([x, y, z]: &Eight) -> Wide3<W> {
    Wide3::new(next(x), next(y), next(z))
}

/// The points one farther on.
#[inline(always)]
fn next<W: Wide>(row: &[f32; POINTS]) -> W {
    let [_, b, c, d, e, f, g, h] = *row;
    W::from_array([b, c, d, e, f, g, h, f32::NAN])
}

impl Ground for &Patch {
    #[inline(always)]
    fn corners(&self, triangle: u32) -> [Vec3; 3] {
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
    fn normal(&self, triangle: u32) -> Vec3 {
        let (x, z) = (
            triangle as usize / 2 % POINTS,
            triangle as usize / (2 * POINTS),
        );
        let [nx, ny, nz] = &self.normals[z % POINTS][triangle as usize % 2];
        Vec3::new(nx[x], ny[x], nz[x])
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
