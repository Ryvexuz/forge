//! Takes away the ground that is closer to something in the way than an agent's
//! radius.
//!
//! Recast counts whole voxels: the radius is rounded up to them, and whatever
//! touches a voxel fills it, which together can take more than two voxels from
//! each side of a gap. Here the distance is measured to the real faces, so
//! that only the rounding to the voxel in which an agent stands is left.
//!
//! Where the ground is broken off, the voxels beside the break know what broke
//! it: the faces that stand there, or nothing but a drop. From them the closest
//! one is handed on over ground that is connected, as the voxel distance field
//! of Recast is, so that what cannot be walked around, such as the next steps
//! of a stair, takes nothing away.

use foundation::vec::{Vec2, Vec3};
use rerecast::{AreaType, CompactHeightfield};

use crate::build::{Grid, Triangle};
use crate::geom::{closest_on_segment, cross, flat};
use crate::types::Volume;

/// How far `point` is from a piece of something in the way, seen from above: a
/// convex outline, a line or a point.
fn distance(corners: &[Vec2], point: Vec2) -> f32 {
    let count = corners.len();
    let mut nearest = f32::MAX;
    let (mut left, mut right, mut area) = (false, false, 0.0);
    for i in 0..count {
        let (a, b) = (corners[i], corners[(i + 1) % count]);
        let t = closest_on_segment(a, b, point);
        nearest = nearest.min(a.lerp(b, t).distance(point));
        let side = cross(b - a, point - a);
        left |= side > 0.0;
        right |= side < 0.0;
        area += cross(a - corners[0], b - corners[0]);
    }
    let inside = count > 2 && !(left && right) && area.abs() > 1.0e-6;
    if inside { 0.0 } else { nearest }
}

/// The pieces that some voxel is closest to, one after the other.
struct Shapes {
    /// Shape `i` has `corners[ends[i]..ends[i + 1]]`.
    ends: Vec<u32>,
    corners: Vec<Vec2>,
}

impl Shapes {
    fn get(&self, index: u32) -> &[Vec2] {
        let index = index as usize;
        &self.corners[self.ends[index] as usize..self.ends[index + 1] as usize]
    }
}

/// Columns of voxels and what may stand in each.
struct Columns {
    /// `items[start[column]..start[column + 1]]`.
    start: Vec<u32>,
    items: Vec<u32>,
}

impl Columns {
    /// `spans` gives for every item the columns that its bounds cover.
    fn new(count: usize, width: usize, spans: &[[usize; 4]]) -> Self {
        let each = |visit: &mut dyn FnMut(usize, u32)| {
            for (item, &[left, front, right, back]) in spans.iter().enumerate() {
                for z in front..=back {
                    for x in left..=right {
                        visit(z * width + x, item as u32);
                    }
                }
            }
        };
        let mut start = vec![0u32; count + 1];
        each(&mut |column, _| start[column + 1] += 1);
        for column in 0..count {
            start[column + 1] += start[column];
        }
        let mut next = start.clone();
        let mut items = vec![0u32; start[count] as usize];
        each(&mut |column, item| {
            items[next[column] as usize] = item;
            next[column] += 1;
        });
        Self { start, items }
    }

    fn get(&self, column: usize) -> &[u32] {
        &self.items[self.start[column] as usize..self.start[column + 1] as usize]
    }
}

/// Cuts faces down to a box, with room that is used again for the next one.
#[derive(Default)]
struct Cutter {
    face: Vec<Vec3>,
    cut: Vec<Vec3>,
}

impl Cutter {
    /// Keeps the part of the face where `keep` is not negative.
    fn cut(&mut self, keep: impl Fn(Vec3) -> f32) {
        self.cut.clear();
        for i in 0..self.face.len() {
            let (a, b) = (self.face[i], self.face[(i + 1) % self.face.len()]);
            let (inside_a, inside_b) = (keep(a), keep(b));
            if inside_a >= 0.0 {
                self.cut.push(a);
            }
            if (inside_a >= 0.0) != (inside_b >= 0.0) {
                self.cut.push(a.lerp(b, inside_a / (inside_a - inside_b)));
            }
        }
        std::mem::swap(&mut self.face, &mut self.cut);
    }

    /// Adds to `outline` the part of a face that lies in the box from `low` to
    /// `high`, seen from above, if there is one.
    fn slice(&mut self, corners: &[Vec3; 3], low: Vec3, high: Vec3, outline: &mut Vec<Vec2>) {
        let [a, b, c] = *corners;
        let (least, most) = (a.min(b).min(c), a.max(b).max(c));
        // The bottom is not in it: what an agent steps onto is not in its way.
        // Most faces of a column are nowhere near, which needs no cutting to see.
        if most.y <= low.y
            || least.y > high.y
            || most.x < low.x
            || least.x > high.x
            || most.z < low.z
            || least.z > high.z
        {
            return;
        }
        self.face.clear();
        self.face.extend_from_slice(corners);
        self.cut(|at| at.y - low.y);
        self.cut(|at| high.y - at.y);
        self.cut(|at| at.x - low.x);
        self.cut(|at| high.x - at.x);
        self.cut(|at| at.z - low.z);
        self.cut(|at| high.z - at.z);
        outline.extend(self.face.iter().copied().map(flat));
    }
}

/// The neighbours of a voxel to the side: Recast's directions 0 to 3.
const SIDES: [(i32, i32); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];

/// Marks as not walkable every voxel of `open` in which an agent of `radius`
/// metres could not stand: with its middle within `radius` and half a voxel of
/// something in the way, so that no part of the voxel is within `radius`.
pub(crate) fn erode(
    open: &mut CompactHeightfield,
    grid: &Grid,
    radius: f32,
    triangles: &[Triangle],
    blocked: &[&Volume],
) {
    if radius <= 0.0 {
        return;
    }
    let cell = grid.cell;
    let keep = radius + 0.5 * cell - 1.0e-3;
    let (width, depth) = (usize::from(open.width), usize::from(open.height));
    let min = Vec3::new(open.aabb.min.x, open.aabb.min.y, open.aabb.min.z);
    let column = |at: f32, from: f32, last: usize| {
        (((at - from) / cell).floor().max(0.0) as usize).min(last - 1)
    };
    // A face on the line between two columns fills both of them.
    let spare = Vec2::splat(0.02 * cell);
    let covered = |low: Vec2, high: Vec2| {
        let (low, high) = (low - spare, high + spare);
        [
            column(low.x, min.x, width),
            column(low.y, min.z, depth),
            column(high.x, min.x, width),
            column(high.y, min.z, depth),
        ]
    };
    let faces: Vec<[usize; 4]> = triangles
        .iter()
        .map(|triangle| {
            let [a, b, c] = triangle.corners.map(flat);
            covered(a.min(b).min(c), a.max(b).max(c))
        })
        .collect();
    let volumes: Vec<[usize; 4]> = blocked
        .iter()
        .map(|volume| {
            let outline = volume.outline.iter().map(|&[x, z]| Vec2::new(x, z));
            let (low, high) = outline.fold(
                (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
                |(low, high), at| (low.min(at), high.max(at)),
            );
            covered(low, high)
        })
        .collect();
    let faces = Columns::new(width * depth, width, &faces);
    let volumes = Columns::new(width * depth, width, &volumes);

    let neighbour = |open: &CompactHeightfield, x: usize, z: usize, span: usize, side: u8| {
        let connection = open.spans[span].con(side)?;
        let (dx, dz) = SIDES[usize::from(side)];
        let (x, z) = (x as i32 + dx, z as i32 + dz);
        let cell = open.cells[z as usize * width + x as usize];
        Some((
            x as usize,
            z as usize,
            cell.index() as usize + usize::from(connection),
        ))
    };
    let middle = |x: usize, z: usize| {
        Vec2::new(
            min.x + (x as f32 + 0.5) * cell,
            min.z + (z as f32 + 0.5) * cell,
        )
    };

    let mut shapes = Shapes {
        ends: vec![0],
        corners: Vec::new(),
    };
    // What stands beside one side of one voxel: its corners, and where each
    // piece of it ends.
    let mut standing: Vec<Vec2> = Vec::new();
    let mut ends: Vec<usize> = Vec::new();
    let mut cutter = Cutter::default();
    // For every voxel the closest shape known so far and how far it is.
    let mut closest = vec![(f32::MAX, u32::MAX); open.spans.len()];
    for z in 0..depth {
        for x in 0..width {
            for span in open.cells[z * width + x].index_range() {
                if !open.areas[span].is_walkable() {
                    continue;
                }
                let floor = min.y + f32::from(open.spans[span].y) * grid.cell_height;
                // What an agent here would walk into: above what it steps onto
                // and below its head.
                let low = floor + f32::from(grid.climb) * grid.cell_height;
                let high = floor + f32::from(grid.height) * grid.cell_height;
                let at = middle(x, z);
                for side in 0..4u8 {
                    if neighbour(open, x, z, span, side)
                        .is_some_and(|(_, _, other)| open.areas[other].is_walkable())
                    {
                        continue;
                    }
                    let (dx, dz) = SIDES[usize::from(side)];
                    let (nx, nz) = (x as i32 + dx, z as i32 + dz);
                    if nx >= 0 && nz >= 0 && (nx as usize) < width && (nz as usize) < depth {
                        let other = nz as usize * width + nx as usize;
                        // Only what is in that column: a slope elsewhere on the
                        // same face stands in nobody's way here.
                        let around = Vec3::splat(0.51 * cell);
                        let beside = middle(nx as usize, nz as usize);
                        let beside = Vec3::new(beside.x, 0.0, beside.y);
                        let from = Vec3::new(beside.x - around.x, low, beside.z - around.z);
                        let to = Vec3::new(beside.x + around.x, high, beside.z + around.z);
                        for &face in faces.get(other) {
                            let corners = &triangles[face as usize].corners;
                            let before = standing.len();
                            cutter.slice(corners, from, to, &mut standing);
                            if standing.len() > before {
                                ends.push(standing.len());
                            }
                        }
                        for &volume in volumes.get(other) {
                            let volume = blocked[volume as usize];
                            if floor >= volume.min_y - grid.cell_height && floor <= volume.max_y {
                                let outline = volume.outline.iter();
                                standing.extend(outline.map(|&[x, z]| Vec2::new(x, z)));
                                ends.push(standing.len());
                            }
                        }
                    }
                    if ends.is_empty() {
                        // A drop, or ground too steep to go on: it begins at
                        // the side of the voxel.
                        let towards = Vec2::new(dx as f32, dz as f32) * (0.5 * cell);
                        let along = Vec2::new(-towards.y, towards.x);
                        standing.extend([at + towards - along, at + towards + along]);
                        ends.push(standing.len());
                    }
                    let mut from = 0;
                    for end in ends.drain(..) {
                        let corners = &standing[from..end];
                        from = end;
                        let distance = distance(corners, at);
                        if distance < closest[span].0 {
                            closest[span] = (distance, shapes.ends.len() as u32 - 1);
                            shapes.corners.extend_from_slice(corners);
                            shapes.ends.push(shapes.corners.len() as u32);
                        }
                    }
                    standing.clear();
                }
            }
        }
    }

    // Twice over all voxels, forwards and back, each taking the shape of a
    // neighbour that is closer to it than what it knows.
    for (first, second) in [(0u8, 3u8), (2, 1)] {
        let forward = first == 0;
        for row in 0..depth {
            let z = if forward { row } else { depth - 1 - row };
            for step in 0..width {
                let x = if forward { step } else { width - 1 - step };
                for span in open.cells[z * width + x].index_range() {
                    if !open.areas[span].is_walkable() {
                        continue;
                    }
                    let at = middle(x, z);
                    // The neighbour to one side and the one diagonal to it,
                    // then the same a quarter turn on.
                    for (side, then) in [(first, second), (second, (first + 2) % 4)] {
                        let Some((ax, az, beside)) = neighbour(open, x, z, span, side) else {
                            continue;
                        };
                        let diagonal = neighbour(open, ax, az, beside, then).map(|(_, _, s)| s);
                        // Each with how much closer its shape can be to this voxel.
                        for (other, nearer) in [(Some(beside), 1.001), (diagonal, 1.416)] {
                            let Some(other) = other else {
                                continue;
                            };
                            let (known, shape) = closest[other];
                            let (best, own) = closest[span];
                            if shape == u32::MAX
                                || shape == own
                                || known >= keep + 2.0 * cell
                                || known - nearer * cell >= best
                            {
                                continue;
                            }
                            let distance = distance(shapes.get(shape), at);
                            if distance < best {
                                closest[span] = (distance, shape);
                            }
                        }
                    }
                }
            }
        }
    }

    for (area, (distance, _)) in open.areas.iter_mut().zip(closest) {
        if distance < keep {
            *area = AreaType::NOT_WALKABLE;
        }
    }
}
