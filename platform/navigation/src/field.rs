//! The ground over a square as columns: where in each of them feet can be, how much room there is
//! above, and from which column one can step to which.
//!
//! Columns of voxels are Recast's way to walkable ground (Mikko Mononen, zlib licence). Here only
//! the two flat directions are cut into squares. Heights stay as exact as the triangles are, and
//! each place to stand knows the face that it is on. A step from one column to the next is
//! therefore measured where they meet, which a slope of any steepness passes, and ceilings are
//! not rounded.

use foundation::vec::{Vec2, Vec3};

use crate::build::{Grid, Triangle};
use crate::geom::{cross, down, up};
use crate::types::Volume;

pub(crate) const NONE: u32 = u32::MAX;
/// The neighbours of a column to the side.
pub(crate) const SIDES: [(i32, i32); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];
/// Heights closer than this are the same, in metres.
const SAME: f32 = 1.0e-3;
/// Something that reaches less than this share of a column into it does not count as in it.
const SPARE: f32 = 1.0e-3;

/// What a triangle is to someone who walks.
#[derive(Clone, Copy)]
pub(crate) struct Face {
    /// 0 if it cannot be walked on, or its area type and 1.
    pub area: u8,
    /// Whether it faces up but is too steep, and rises further than one steps up.
    bank: bool,
    /// Height at the low corner of the field, and how it rises per metre. No number for upright
    /// ones.
    level: f32,
    rise: [f32; 2],
}

impl Face {
    fn height(&self, at: Vec2) -> f32 {
        self.level + self.rise[0] * at.x + self.rise[1] * at.y
    }
}

/// The part of a face, or of a full body, that is in one column.
#[derive(Clone, Copy)]
pub(crate) struct Piece {
    column: u32,
    pub low: f32,
    pub high: f32,
    /// Height of the face in the middle of the column, if it is there and faces up.
    middle: f32,
    /// [`NONE`] for the inside of a solid body.
    pub face: u32,
}

/// A place to stand.
#[derive(Clone, Copy)]
pub(crate) struct Spot {
    pub y: f32,
    /// The lowest thing above.
    pub top: f32,
    /// How the ground rises per metre.
    pub rise: [f32; 2],
    /// Where one can step to from here on each side.
    pub links: [u32; 4],
    /// 0 where one cannot stand after all, or the area type and 1.
    pub area: u8,
}

/// Triangles cut into their parts over each column.
pub(crate) struct Cut {
    faces: Vec<Face>,
    /// With the number of the face among these triangles.
    pieces: Vec<Piece>,
}

/// What a field was before a change, and the columns in which it is not so any more.
pub(crate) struct Earlier<'a> {
    pub start: &'a [u32],
    pub spots: &'a [Spot],
    pub changed: &'a [bool],
}

pub(crate) struct Field {
    /// Columns along each side.
    pub width: usize,
    pub low: [f32; 2],
    pub cell: f32,
    /// `spots[start[column]..start[column + 1]]`, from the lowest on.
    pub start: Vec<u32>,
    pub spots: Vec<Spot>,
    /// Whether there is more than one place in any column.
    pub stacked: bool,
    pub faces: Vec<Face>,
    piece_start: Vec<u32>,
    pieces: Vec<Piece>,
}

impl Cut {
    /// Cuts every triangle into its parts over each column of a field.
    pub(crate) fn new(low: [f32; 2], width: usize, grid: &Grid, triangles: &[Triangle]) -> Self {
        let mut faces = Vec::with_capacity(triangles.len());
        let far = width as f32 * grid.cell;
        // About as many as there will be: one for each column below them, and those at their edges.
        let corners = triangles.iter().flat_map(|triangle| triangle.corners);
        let nothing = (Vec2::splat(far), Vec2::ZERO);
        let (from, to) = corners.fold(nothing, |(from, to), at| {
            let at = Vec2::new(at.x - low[0], at.z - low[1]);
            let at = at.max(Vec2::ZERO).min(Vec2::splat(far));
            (from.min(at), to.max(at))
        });
        let across = (to - from).max(Vec2::ZERO) * (1.0 / grid.cell);
        let below = (across.x + 1.0) * (across.y + 1.0);
        let mut pieces = Vec::with_capacity(2 * (below as usize + triangles.len()));
        let mut cutter = Cutter::new(width);
        let missed = Face {
            area: 0,
            bank: false,
            level: f32::NAN,
            rise: [0.0; 2],
        };
        for body in triangles.chunk_by(|a, b| a.solid == b.solid) {
            let begun = pieces.len();
            for triangle in body {
                let index = faces.len() as u32;
                let corners = triangle
                    .corners
                    .map(|at| Vec3::new(at.x - low[0], at.y, at.z - low[1]));
                let [a, b, c] = corners;
                let (from, to) = (a.min(b).min(c), a.max(b).max(c));
                if to.x < 0.0 || to.z < 0.0 || from.x > far || from.z > far {
                    faces.push(missed);
                    continue;
                }
                let face = face_of(corners, triangle.area, grid);
                faces.push(face);
                cutter.cut(corners, index, &face, grid.cell, &mut pieces);
            }
            // The faces of a solid body leave its inside open, where the ground that it stands
            // on would stay. Each column is full from its lowest face to its highest.
            if body[0].solid != 0 {
                cutter.fill(begun, &mut pieces);
            }
        }
        Self { faces, pieces }
    }

    /// Marks the columns that it lies over.
    pub(crate) fn touch(&self, columns: &mut [bool]) {
        for piece in &self.pieces {
            columns[piece.column as usize] = true;
        }
    }
}

impl Field {
    /// The ground over a square of `width` columns a side whose low corner is at `low`.
    pub(crate) fn new(
        low: [f32; 2],
        width: usize,
        grid: &Grid,
        triangles: &[Triangle],
        volumes: &[&Volume],
    ) -> Self {
        let cut = Cut::new(low, width, grid, triangles);
        let mut field = Self::of(low, width, grid, &[&cut], None);
        field.join(grid, triangles, volumes);
        field
    }

    /// The places to stand over triangles that are cut up, not joined yet: `cuts` in the order of
    /// their triangles. Where nothing changed the places are taken from `earlier`.
    pub(crate) fn of(
        low: [f32; 2],
        width: usize,
        grid: &Grid,
        cuts: &[&Cut],
        earlier: Option<&Earlier>,
    ) -> Self {
        let mut field = Self {
            width,
            low,
            cell: grid.cell,
            start: Vec::new(),
            spots: Vec::new(),
            stacked: false,
            faces: Vec::with_capacity(cuts.iter().map(|cut| cut.faces.len()).sum()),
            piece_start: Vec::new(),
            pieces: Vec::new(),
        };
        field.lay_out(cuts);
        field.find_spots(grid, earlier);
        field
    }

    /// Finds the ways between the places, and takes away those in volumes that block.
    pub(crate) fn join(&mut self, grid: &Grid, triangles: &[Triangle], volumes: &[&Volume]) {
        self.link(grid, triangles);
        for volume in volumes.iter().filter(|volume| volume.area.is_none()) {
            self.mark(volume, 0, grid);
        }
    }

    pub(crate) fn column(&self, x: usize, z: usize) -> std::ops::Range<usize> {
        let at = z * self.width + x;
        self.start[at] as usize..self.start[at + 1] as usize
    }

    pub(crate) fn pieces(&self, x: usize, z: usize) -> &[Piece] {
        let at = z * self.width + x;
        &self.pieces[self.piece_start[at] as usize..self.piece_start[at + 1] as usize]
    }

    /// Middle of a column, from the low corner of the field, in metres.
    pub(crate) fn middle(&self, x: usize, z: usize) -> Vec2 {
        Vec2::new((x as f32 + 0.5) * self.cell, (z as f32 + 0.5) * self.cell)
    }

    /// Height of the plane of a face at a place counted from the low corner of the field.
    pub(crate) fn height(&self, face: u32, at: Vec2) -> f32 {
        self.faces[face as usize].height(at)
    }

    /// Outline of a volume, from the low corner of the field.
    pub(crate) fn outline(&self, volume: &Volume) -> Vec<Vec2> {
        let corners = volume.outline.iter();
        corners
            .map(|at| Vec2::new(at[0] - self.low[0], at[1] - self.low[1]))
            .collect()
    }

    /// Sorts the pieces of all triangles by column.
    fn lay_out(&mut self, cuts: &[&Cut]) {
        // By column.
        let columns = self.width * self.width;
        let mut start = vec![0u32; columns + 1];
        for piece in cuts.iter().flat_map(|cut| &cut.pieces) {
            start[piece.column as usize + 1] += 1;
        }
        for column in 0..columns {
            start[column + 1] += start[column];
        }
        let empty = Piece {
            column: 0,
            low: 0.0,
            high: 0.0,
            middle: 0.0,
            face: NONE,
        };
        let count = cuts.iter().map(|cut| cut.pieces.len()).sum();
        let mut sorted = vec![empty; count];
        let mut next = start.clone();
        for cut in cuts {
            let first = self.faces.len() as u32;
            self.faces.extend_from_slice(&cut.faces);
            for piece in &cut.pieces {
                let at = &mut next[piece.column as usize];
                let place = &mut sorted[*at as usize];
                *place = *piece;
                if piece.face != NONE {
                    place.face += first;
                }
                *at += 1;
            }
        }
        self.pieces = sorted;
        self.piece_start = start;
    }

    /// Finds where in each column one can stand.
    fn find_spots(&mut self, grid: &Grid, earlier: Option<&Earlier>) {
        let columns = self.width * self.width;
        self.start.reserve(columns + 1);
        self.spots.reserve(columns + columns / 4);
        self.start.push(0);
        let across = (0..self.width).flat_map(|z| (0..self.width).map(move |x| (x, z)));
        for (column, (x, z)) in across.enumerate() {
            let range = self.piece_start[column] as usize..self.piece_start[column + 1] as usize;
            let pieces = &mut self.pieces[range];
            let before = self.spots.len();
            // Most columns are nothing but a piece of one face.
            if let [only] = pieces
                && !only.middle.is_nan()
                && self.faces[only.face as usize].area != 0
            {
                let face = &self.faces[only.face as usize];
                self.spots.push(Spot {
                    y: only.middle,
                    top: f32::MAX,
                    rise: face.rise,
                    links: [NONE; 4],
                    area: face.area,
                });
                self.start.push(before as u32 + 1);
                continue;
            }
            if pieces.len() > 1 {
                pieces.sort_unstable_by_key(|piece| {
                    let height = u64::from(rank(piece.low)) << 32 | u64::from(rank(piece.high));
                    (height, piece.face)
                });
            }
            if let Some(earlier) = earlier.filter(|earlier| !earlier.changed[column]) {
                let range = earlier.start[column] as usize..earlier.start[column + 1] as usize;
                self.spots.extend_from_slice(&earlier.spots[range]);
                self.stacked |= self.spots.len() > before + 1;
                self.start.push(self.spots.len() as u32);
                continue;
            }
            let middle = Vec2::new((x as f32 + 0.5) * self.cell, (z as f32 + 0.5) * self.cell);
            // The ground just below, if one could stand on it but for what lies on it.
            let mut below: Option<(f32, u32)> = None;
            let mut first = 0;
            while first < pieces.len() {
                // All that touches or overlaps is one body.
                let mut high = pieces[first].high;
                let mut end = first + 1;
                while end < pieces.len() && pieces[end].low <= high + SAME {
                    high = high.max(pieces[end].high);
                    end += 1;
                }
                let top = pieces.get(end).map_or(f32::MAX, |piece| piece.low);
                let on = stand(&pieces[first..end], high, &self.faces, middle, grid);
                // What is hardly higher than the ground below is stepped over.
                let over = below.filter(|_| on.is_none());
                let over = over.filter(|&(y, _)| high - y <= grid.max_climb + SAME);
                below = on;
                if let Some((y, face)) = on.or(over) {
                    let face = &self.faces[face as usize];
                    // On top of what is stepped over it is as good as flat.
                    let (y, rise) = if on.is_some() {
                        (y, face.rise)
                    } else {
                        (high, [0.0; 2])
                    };
                    let slack = 0.5 * self.cell * (rise[0].abs() + rise[1].abs());
                    let feet = if high > y + slack + SAME { high } else { y };
                    if top - feet >= grid.tall - SAME {
                        self.spots.push(Spot {
                            y,
                            top,
                            rise,
                            links: [NONE; 4],
                            area: face.area,
                        });
                    }
                }
                first = end;
            }
            self.stacked |= self.spots.len() > before + 1;
            self.start.push(self.spots.len() as u32);
        }
    }

    /// Joins the places from one of which one can step to the other.
    fn link(&mut self, grid: &Grid, triangles: &[Triangle]) {
        let half = 0.5 * self.cell;
        let (climb, tall) = (grid.max_climb + SAME, grid.tall - SAME);
        for (side, across, along) in [(2usize, 1usize, 0usize), (1, self.width, 1)] {
            // How high the step is from one place to the other, if one can take it.
            let step = |from: &Spot, to: &Spot| {
                let edge = from.y + from.rise[along] * half;
                let beside = to.y - to.rise[along] * half;
                let step = (edge - beside).abs().min((from.y - to.y).abs());
                let room = from.top.min(to.top) - edge.max(beside);
                (step <= climb && room >= tall).then_some(step)
            };
            let back = (side + 2) % 4;
            let last = self.width - usize::from(side == 2);
            for z in 0..self.width - usize::from(side == 1) {
                for column in z * self.width..z * self.width + last {
                    let other = column + across;
                    let here = self.start[column] as usize..self.start[column + 1] as usize;
                    let there = self.start[other] as usize..self.start[other + 1] as usize;
                    if here.len() == 1 && there.len() == 1 {
                        let (a, b) = (here.start, there.start);
                        let is_near = step(&self.spots[a], &self.spots[b]).is_some();
                        if is_near {
                            self.spots[a].links[side] = b as u32;
                            self.spots[b].links[back] = a as u32;
                        }
                        if is_near || !grid.coarse {
                            continue;
                        }
                    }
                    for a in here {
                        let from = self.spots[a];
                        let mut best = (f32::MAX, NONE);
                        for b in there.clone() {
                            let to = &self.spots[b];
                            if to.links[back] != NONE {
                                continue;
                            }
                            let step = step(&from, to).or_else(|| {
                                let ends = [(column, from.y), (other, to.y)];
                                (grid.coarse && self.climbs(ends, grid, triangles))
                                    .then_some((from.y - to.y).abs())
                            });
                            if let Some(step) = step
                                && step < best.0
                            {
                                best = (step, b as u32);
                            }
                        }
                        if best.1 != NONE {
                            self.spots[a].links[side] = best.1;
                            self.spots[best.1 as usize].links[back] = a as u32;
                        }
                    }
                }
            }
        }
    }

    /// Whether one can walk from the middle of a column to that of the one beside it, by smaller
    /// steps than the columns are apart: goes along the line between them.
    fn climbs(&self, ends: [(usize, f32); 2], grid: &Grid, triangles: &[Triangle]) -> bool {
        /// More than there are steps in two columns.
        const STRIDES: usize = 12;
        let [from, to] = if ends[0].1 <= ends[1].1 {
            ends
        } else {
            [ends[1], ends[0]]
        };
        // Steeper than any stair.
        if to.1 - from.1 > 1.6 * self.cell + grid.max_climb {
            return false;
        }
        let middle = |column: usize| self.middle(column % self.width, column / self.width);
        let (start, way) = (middle(from.0), middle(to.0) - middle(from.0));
        let mut y = from.1;
        for stride in 1..=STRIDES {
            let share = stride as f32 / STRIDES as f32;
            let at = start + way * share;
            let column = if share < 0.5 { from.0 } else { to.0 };
            let range = self.piece_start[column] as usize..self.piece_start[column + 1] as usize;
            // What is here at one place, not in all of the column.
            let heights = self.pieces[range].iter().filter_map(|piece| {
                let face = self.faces.get(piece.face as usize)?;
                let corners = triangles[piece.face as usize]
                    .corners
                    .map(|corner| Vec2::new(corner.x - self.low[0], corner.z - self.low[1]));
                (!face.level.is_nan() && inside(&corners, at)).then(|| (face.height(at), face.area))
            });
            let near = |&(height, area): &(f32, u8)| {
                area != 0 && (height - y).abs() <= grid.max_climb + SAME
            };
            let Some((next, _)) = heights
                .clone()
                .filter(near)
                .max_by(|a, b| a.0.total_cmp(&b.0))
            else {
                return false;
            };
            let is_free =
                |(height, _): (f32, u8)| height <= next + SAME || height >= next + grid.tall - SAME;
            if !heights.clone().all(is_free) {
                return false;
            }
            y = next;
        }
        (y - to.1).abs() <= grid.max_climb + SAME
    }

    /// Gives the ground in a volume another area.
    pub(crate) fn mark(&mut self, volume: &Volume, area: u8, grid: &Grid) {
        let outline = self.outline(volume);
        let (least, most) = outline.iter().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(least, most), &at| (least.min(at), most.max(at)),
        );
        let first = [least.x, least.y].map(|v| ((v / self.cell - 0.5).ceil().max(0.0)) as usize);
        let end = [most.x, most.y]
            .map(|v| ((v / self.cell + 0.5).floor().max(0.0) as usize).min(self.width));
        for z in first[1]..end[1] {
            for x in first[0]..end[0] {
                if !inside(&outline, self.middle(x, z)) {
                    continue;
                }
                for spot in self.column(x, z) {
                    let spot = &mut self.spots[spot];
                    if spot.area != 0
                        && spot.y >= volume.min_y - grid.cell_height
                        && spot.y <= volume.max_y + SAME
                    {
                        spot.area = area;
                    }
                }
            }
        }
    }
}

/// Whether a point is in a convex outline that runs either way.
pub(crate) fn inside(outline: &[Vec2], at: Vec2) -> bool {
    let (mut left, mut right) = (false, false);
    for (i, &a) in outline.iter().enumerate() {
        let side = cross(outline[(i + 1) % outline.len()] - a, at - a);
        left |= side > 0.0;
        right |= side < 0.0;
    }
    !(left && right)
}

fn face_of(corners: [Vec3; 3], area: u8, grid: &Grid) -> Face {
    let [a, b, c] = corners;
    let normal = (b - a).cross(c - a);
    let length = normal.length();
    // Upright ones have no height of their own at a place.
    if length <= 1.0e-12 || normal.y.abs() / length <= 0.01 {
        return Face {
            area: 0,
            bank: false,
            level: f32::NAN,
            rise: [0.0; 2],
        };
    }
    let rise = [-normal.x / normal.y, -normal.z / normal.y];
    let walked = normal.y / length > grid.min_slope_normal;
    let tall = a.y.max(b.y).max(c.y) - a.y.min(b.y).min(c.y);
    Face {
        area: if walked { area + 1 } else { 0 },
        bank: normal.y > 0.0 && !walked && tall > grid.max_climb + SAME,
        level: a.y - rise[0] * a.x - rise[1] * a.z,
        rise,
    }
}

/// A number that is larger for a larger `v`.
fn rank(v: f32) -> u32 {
    let bits = v.to_bits();
    bits ^ if bits >> 31 == 0 { 1 << 31 } else { u32::MAX }
}

/// Where one stands on a body that ends at `high`: how high, and on which face. `None` if nothing
/// of it that is near its top can be walked on.
fn stand(
    pieces: &[Piece],
    high: f32,
    faces: &[Face],
    middle: Vec2,
    grid: &Grid,
) -> Option<(f32, u32)> {
    let least = high - grid.max_climb - SAME;
    let mut best: Option<(f32, u32)> = None;
    let mut bank = f32::MIN;
    // On the highest face that is under the middle.
    for piece in pieces {
        let near = piece.middle >= least || piece.high >= high - SAME;
        if !near || piece.middle.is_nan() {
            continue;
        }
        if faces[piece.face as usize].bank {
            bank = bank.max(piece.middle);
        } else if best.is_none_or(|(y, _)| piece.middle > y) {
            best = Some((piece.middle, piece.face));
        }
    }
    if bank > best.map_or(f32::MIN, |(y, _)| y + SAME) {
        return None;
    }
    if best.is_some() {
        return best;
    }
    // Or on what of the highest face is closest to the middle.
    let walked = pieces.iter().filter(|piece| {
        piece.face != NONE && faces[piece.face as usize].area != 0 && piece.high >= least
    });
    let piece = walked.max_by(|a, b| a.high.total_cmp(&b.high).then(b.face.cmp(&a.face)))?;
    let face = &faces[piece.face as usize];
    Some((face.height(middle).clamp(piece.low, piece.high), piece.face))
}

/// Cuts triangles into columns, with room that is used again for the next one.
struct Cutter {
    width: usize,
    /// For bodies: the lowest and highest of each column, and which columns there are.
    full: Vec<[f32; 2]>,
    touched: Vec<u32>,
}

/// One face over one row of columns.
struct Row {
    /// The first column of the row.
    start: usize,
    face: u32,
    /// From where to where the face lies over the middle of the row.
    across: [f32; 2],
    /// Height of the face there at the first line between columns, and its rise per column.
    level: f32,
    rise: f32,
    is_ground: bool,
}

/// A piece of the outline of what is over a row, from left to right.
#[derive(Clone, Copy, Default)]
struct Way {
    from: [f32; 2],
    to: [f32; 2],
    /// Its height at the first line between columns, and its rise per column. Not a number if it
    /// goes along such a line.
    level: f32,
    rise: f32,
}

impl Way {
    fn new(p: [f32; 2], q: [f32; 2]) -> Self {
        let (from, to) = if p[0] <= q[0] { (p, q) } else { (q, p) };
        let (level, rise) = if to[0] > from[0] {
            let rise = (to[1] - from[1]) / (to[0] - from[0]);
            (from[1] - from[0] * rise, rise)
        } else {
            (f32::NAN, 0.0)
        };
        Self {
            from,
            to,
            level,
            rise,
        }
    }
}

/// Adds what is over some columns of a row, from the outline of all that is over the row.
fn cut_columns(ways: &[Way], first: usize, last: usize, row: &Row, pieces: &mut Vec<Piece>) {
    for column in first..=last {
        let x = column as f32;
        // Points just outside of the columns count as on their side, those further out not.
        let left = if column == first { x - 2.0 * SPARE } else { x };
        let right = x + 1.0;
        let is_in =
            |at: f32| at >= left && (at < right || (column == last && at <= right + 2.0 * SPARE));
        let mut range = NOTHING;
        for way in ways {
            for end in [way.from, way.to] {
                if is_in(end[0]) {
                    widen(&mut range, end[1]);
                }
            }
            for line in [x, right] {
                if way.from[0] <= line && line <= way.to[0] {
                    widen(&mut range, way.level + way.rise * line);
                }
            }
        }
        let [low, high] = range;
        if low > high {
            continue;
        }
        let place = x + 0.5;
        let under =
            row.is_ground && place >= row.across[0] - SPARE && place <= row.across[1] + SPARE;
        pieces.push(Piece {
            column: (row.start + column) as u32,
            low,
            high,
            middle: if under {
                (row.level + row.rise * place).clamp(low, high)
            } else {
                f32::NAN
            },
            face: row.face,
        });
    }
}

const NOTHING: [f32; 2] = [f32::MAX, f32::MIN];

#[inline]
fn widen(range: &mut [f32; 2], y: f32) {
    range[0] = range[0].min(y);
    range[1] = range[1].max(y);
}

/// Keeps the leftmost and the rightmost point.
#[inline]
fn outermost(ends: &mut [[f32; 2]; 2], point: [f32; 2]) {
    if point[0] < ends[0][0] {
        ends[0] = point;
    }
    if point[0] > ends[1][0] {
        ends[1] = point;
    }
}

/// The columns or rows that something from `low` to `high` lies over.
fn span(low: f32, high: f32) -> (f32, f32) {
    let first = down(low + SPARE);
    (first, first.max(up(high - SPARE) - 1.0))
}

impl Cutter {
    fn new(width: usize) -> Self {
        Self {
            width,
            full: Vec::new(),
            touched: Vec::new(),
        }
    }

    fn cut(
        &mut self,
        corners: [Vec3; 3],
        index: u32,
        face: &Face,
        cell: f32,
        pieces: &mut Vec<Piece>,
    ) {
        // Flat directions in columns, heights in metres.
        let scale = 1.0 / cell;
        let corners = corners.map(|at| [at.x * scale, at.y, at.z * scale]);
        let [a, b, c] = corners;
        let last_line = self.width as f32 - 1.0;
        let (left, right) = span(a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
        let (front, back) = span(a[2].min(b[2]).min(c[2]), a[2].max(b[2]).max(c[2]));
        if right < 0.0 || back < 0.0 || left > last_line || front > last_line {
            return;
        }
        if left == right && front == back {
            pieces.push(self.whole(corners, index, face, [left, front], cell));
            return;
        }
        // Each edge from its near end to its far one, and how it goes on per row.
        let edges = [(a, b), (b, c), (c, a)].map(|(p, q)| {
            let (p, q) = if p[2] <= q[2] { (p, q) } else { (q, p) };
            let share = if q[2] > p[2] {
                1.0 / (q[2] - p[2])
            } else {
                0.0
            };
            (p, q, [(q[0] - p[0]) * share, (q[1] - p[1]) * share])
        });
        let slack = 0.5 * cell * (face.rise[0].abs() + face.rise[1].abs());
        let is_ground = face.area != 0 || face.bank;
        for row in front.max(0.0) as usize..=back.min(last_line) as usize {
            let (near, far) = (row as f32, row as f32 + 1.0);
            // The outline of what is over this row.
            let mut ways = [Way::default(); 5];
            let mut count = 0;
            // Where the triangle crosses the two ends of the row, from left to right.
            let mut ends = [[[f32::MAX, 0.0], [f32::MIN, 0.0]]; 2];
            // And its middle.
            let mut across = NOTHING;
            let mut reach = NOTHING;
            for (p, q, way) in edges {
                if q[2] < near - 2.0 * SPARE || p[2] > far + 2.0 * SPARE {
                    continue;
                }
                let at = |z: f32| [p[0] + way[0] * (z - p[2]), p[1] + way[1] * (z - p[2])];
                // An edge along the end of the row may lie just outside of it by rounding, and is
                // in it nevertheless, from one end to the other.
                let begin = if q[2] > near {
                    near
                } else {
                    near - 2.0 * SPARE
                };
                let stop = if p[2] < far { far } else { far + 2.0 * SPARE };
                let from = if p[2] < begin {
                    at(begin)
                } else {
                    [p[0], p[1]]
                };
                let to = if q[2] > stop { at(stop) } else { [q[0], q[1]] };
                let way = Way::new(from, to);
                ways[count] = way;
                count += 1;
                reach = [reach[0].min(way.from[0]), reach[1].max(way.to[0])];
                if p[2] <= near {
                    outermost(&mut ends[0], from);
                }
                if q[2] == near {
                    outermost(&mut ends[0], to);
                }
                if p[2] == far {
                    outermost(&mut ends[1], from);
                }
                if q[2] >= far {
                    outermost(&mut ends[1], to);
                }
                let half = near + 0.5;
                if p[2] <= half && q[2] >= half && q[2] > p[2] {
                    widen(&mut across, at(half)[0]);
                }
            }
            for [from, to] in ends {
                if from[0] < to[0] {
                    ways[count] = Way::new(from, to);
                    count += 1;
                }
            }
            let (first, last) = span(reach[0], reach[1]);
            if last < 0.0 || first > last_line || count == 0 {
                continue;
            }
            let (first, last) = (first.max(0.0) as usize, last.min(last_line) as usize);
            let ways = &ways[..count];
            let row_of = Row {
                start: row * self.width,
                face: index,
                across,
                level: face.level + face.rise[1] * (near + 0.5) * cell,
                rise: face.rise[0] * cell,
                is_ground,
            };
            // The columns that are full from end to end need nothing but the height of the face.
            let inner = up(ends[0][0][0].max(ends[1][0][0])).max(first as f32);
            let stop = down(ends[0][1][0].min(ends[1][1][0]));
            let stop = stop.min(last as f32 + 1.0);
            if stop < inner + 1.0 || face.level.is_nan() {
                cut_columns(ways, first, last, &row_of, pieces);
                continue;
            }
            let (inner, stop) = (inner as usize, stop as usize);
            if first < inner {
                cut_columns(ways, first, inner - 1, &row_of, pieces);
            }
            pieces.extend((inner..stop).map(|x| {
                let y = row_of.level + row_of.rise * (x as f32 + 0.5);
                Piece {
                    column: (row_of.start + x) as u32,
                    low: y - slack,
                    high: y + slack,
                    middle: if is_ground { y } else { f32::NAN },
                    face: index,
                }
            }));
            if stop <= last {
                cut_columns(ways, stop, last, &row_of, pieces);
            }
        }
    }

    /// The piece of a triangle that is over one column only, as those of fine models are.
    fn whole(
        &self,
        [a, b, c]: [[f32; 3]; 3],
        index: u32,
        face: &Face,
        [x, z]: [f32; 2],
        cell: f32,
    ) -> Piece {
        let low = a[1].min(b[1]).min(c[1]);
        let high = a[1].max(b[1]).max(c[1]);
        let mut middle = f32::NAN;
        if face.area != 0 || face.bank {
            // From where to where it lies over the middle of the row.
            let half = z + 0.5;
            let mut across = NOTHING;
            for (p, q) in [(a, b), (b, c), (c, a)] {
                let (p, q) = if p[2] <= q[2] { (p, q) } else { (q, p) };
                if p[2] <= half && q[2] >= half && q[2] > p[2] {
                    let share = (half - p[2]) / (q[2] - p[2]);
                    widen(&mut across, p[0] + (q[0] - p[0]) * share);
                }
            }
            let place = x + 0.5;
            if place >= across[0] - SPARE && place <= across[1] + SPARE {
                let at = Vec2::new(place * cell, half * cell);
                middle = face.height(at).clamp(low, high);
            }
        }
        Piece {
            column: (z as usize * self.width + x as usize) as u32,
            low,
            high,
            middle,
            face: index,
        }
    }

    /// Fills the body whose pieces begin at `begun`.
    fn fill(&mut self, begun: usize, pieces: &mut Vec<Piece>) {
        self.full.resize(self.width * self.width, NOTHING);
        for piece in &pieces[begun..] {
            let range = &mut self.full[piece.column as usize];
            if *range == NOTHING {
                self.touched.push(piece.column);
            }
            widen(range, piece.low);
            widen(range, piece.high);
        }
        for column in self.touched.drain(..) {
            let [low, high] = std::mem::replace(&mut self.full[column as usize], NOTHING);
            pieces.push(Piece {
                column,
                low,
                high,
                middle: f32::NAN,
                face: NONE,
            });
        }
    }
}
