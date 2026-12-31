//! Judges walkable surfaces from outside: it knows nothing of how they are built and looks at the
//! triangles alone.
//!
//! The ground is cut into columns of a few centimetres. In each the exact height of every face
//! above its middle says where feet can be, and everything that lies over any part of it says what
//! is in the way there. Feet can go from a column to the next if the step is no higher than the
//! agent climbs. The agent can stand where it has its radius of such ground around it: that is
//! what voxels of any size only come close to, and what every surface here is held against.
//!
//! What it cannot tell: a column is as wide as `step`, so all distances are right to about one of
//! them, and nothing is counted as wrong that could come of that.

#![allow(dead_code, reason = "tests and the example each use a part")]

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use foundation::vec::{Vec2, Vec3};
use navigation::{AgentShape, Filter, Geometry, LOOSE, NavMesh, Survey, Volume};
use threads::Pool;

/// Something over a column: from where to where, and the height of its middle if feet can be there.
#[derive(Clone, Copy)]
struct Piece {
    column: u32,
    low: f32,
    high: f32,
    floor: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Floor {
    pub y: f32,
    top: f32,
    /// How far the closest place is at which there is no such ground, at least.
    pub clear: f32,
    /// The floors beside it, or [`NONE`].
    beside: [u32; 4],
    pub part: u32,
    /// The part for an agent that is slimmer by as much as cannot be told here.
    slim: u32,
}

const NONE: u32 = u32::MAX;
const SIDES: [(i32, i32); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];

/// The ground as it is, in a rectangle.
pub struct Truth {
    pub low: [f32; 2],
    pub step: f32,
    pub width: usize,
    pub depth: usize,
    start: Vec<u32>,
    pub floors: Vec<Floor>,
    shape: AgentShape,
}

/// Keeps the part of a flat face on one side of an upright line.
fn cut(face: &mut Vec<[f64; 3]>, spare: &mut Vec<[f64; 3]>, axis: usize, at: f64, sign: f64) {
    spare.clear();
    for i in 0..face.len() {
        let (a, b) = (face[i], face[(i + 1) % face.len()]);
        let (da, db) = ((a[axis] - at) * sign, (b[axis] - at) * sign);
        if da >= 0.0 {
            spare.push(a);
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            spare.push([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t));
        }
    }
    std::mem::swap(face, spare);
}

impl Truth {
    /// Looks at the rectangle from `low` to `high`, with columns of `step`. What lies further
    /// outside than twice the agent's radius is not looked at.
    pub fn new(
        sources: &[&Geometry],
        volumes: &[&Volume],
        shape: AgentShape,
        low: [f32; 2],
        high: [f32; 2],
        step: f32,
        pool: &Pool,
    ) -> Self {
        let border = (2.0 * shape.radius / step).ceil() + 2.0;
        let low = low.map(|v| ((v / step).floor() - border) * step);
        let width = ((high[0] - low[0]) / step + border).ceil() as usize;
        let depth = ((high[1] - low[1]) / step + border).ceil() as usize;
        const ROWS: usize = 32;
        let strips = pool.each(depth.div_ceil(ROWS), |strip| {
            let first = strip * ROWS;
            let end = (first + ROWS).min(depth);
            strip_floors(sources, volumes, shape, low, step, width, first, end)
        });
        let mut start = vec![0u32];
        let mut floors = Vec::new();
        for (counts, some) in strips {
            for count in counts {
                let last = start[start.len() - 1];
                start.push(last + count);
            }
            floors.extend(some);
        }
        let mut truth = Self {
            low,
            step,
            width,
            depth,
            start,
            floors,
            shape,
        };
        truth.connect();
        truth.measure();
        truth.name_parts();
        truth
    }

    fn column(&self, x: usize, z: usize) -> std::ops::Range<usize> {
        let at = z * self.width + x;
        self.start[at] as usize..self.start[at + 1] as usize
    }

    fn middle(&self, x: usize, z: usize) -> Vec2 {
        Vec2::new(
            self.low[0] + (x as f32 + 0.5) * self.step,
            self.low[1] + (z as f32 + 0.5) * self.step,
        )
    }

    fn connect(&mut self) {
        for z in 0..self.depth {
            for x in 0..self.width {
                for index in self.column(x, z) {
                    let me = self.floors[index];
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        let (nx, nz) = (x as i32 + dx, z as i32 + dz);
                        if nx < 0
                            || nz < 0
                            || nx as usize >= self.width
                            || nz as usize >= self.depth
                        {
                            continue;
                        }
                        let best = self
                            .column(nx as usize, nz as usize)
                            .filter(|&other| {
                                let other = &self.floors[other];
                                (other.y - me.y).abs() <= self.shape.max_climb + 1.0e-3
                                    && other.top.min(me.top) - other.y.max(me.y)
                                        >= self.shape.height - 1.0e-3
                            })
                            .min_by(|&a, &b| {
                                let off = |i: usize| (self.floors[i].y - me.y).abs();
                                off(a).total_cmp(&off(b))
                            });
                        if let Some(best) = best {
                            self.floors[index].beside[side] = best as u32;
                        }
                    }
                }
            }
        }
    }

    /// How far each floor is from the closest end of the ground, over ground that hangs together.
    fn measure(&mut self) {
        let half = 0.5 * self.step;
        let mut sites = vec![[f32::MAX; 2]; self.floors.len()];
        for z in 0..self.depth {
            for x in 0..self.width {
                let at = self.middle(x, z);
                for index in self.column(x, z) {
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        if self.floors[index].beside[side] == NONE {
                            sites[index] = [at.x + dx as f32 * half, at.y + dz as f32 * half];
                            self.floors[index].clear = half;
                        }
                    }
                }
            }
        }
        for round in 0..4 {
            let forward = round % 2 == 0;
            let (first, second) = if forward { (0, 3) } else { (2, 1) };
            for row in 0..self.depth {
                let z = if forward { row } else { self.depth - 1 - row };
                for along in 0..self.width {
                    let x = if forward {
                        along
                    } else {
                        self.width - 1 - along
                    };
                    let at = self.middle(x, z);
                    for index in self.column(x, z) {
                        for (side, then) in [(first, second), (second, (first + 2) % 4)] {
                            let beside = self.floors[index].beside[side];
                            if beside == NONE {
                                continue;
                            }
                            let diagonal = self.floors[beside as usize].beside[then];
                            for other in [beside, diagonal] {
                                if other == NONE || sites[other as usize][0] == f32::MAX {
                                    continue;
                                }
                                let site = sites[other as usize];
                                let away = Vec2::new(site[0], site[1]).distance(at);
                                if away < self.floors[index].clear {
                                    self.floors[index].clear = away;
                                    sites[index] = site;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Numbers the stretches of ground on which the agent can stand and that hang together, and
    /// those for a slimmer one.
    fn name_parts(&mut self) {
        let radius = self.shape.radius;
        for (index, part) in self.parts(radius).into_iter().enumerate() {
            self.floors[index].part = part;
        }
        // Both sides of a gap can look narrower by a column.
        for (index, part) in self.parts(radius - 1.5 * self.step).into_iter().enumerate() {
            self.floors[index].slim = part;
        }
    }

    fn parts(&self, radius: f32) -> Vec<u32> {
        let mut parts = vec![NONE; self.floors.len()];
        let mut next = Vec::new();
        let mut count = 0;
        for first in 0..self.floors.len() {
            if parts[first] != NONE || self.floors[first].clear < radius {
                continue;
            }
            parts[first] = count;
            next.push(first);
            while let Some(index) = next.pop() {
                for beside in self.floors[index].beside {
                    if beside != NONE
                        && parts[beside as usize] == NONE
                        && self.floors[beside as usize].clear >= radius
                    {
                        parts[beside as usize] = count;
                        next.push(beside as usize);
                    }
                }
            }
            count += 1;
        }
        parts
    }

    fn stands(&self, index: usize) -> bool {
        self.floors[index].clear >= self.shape.radius
    }

    /// The columns of each part.
    fn sizes(&self) -> Vec<u32> {
        let mut sizes = Vec::new();
        for floor in &self.floors {
            if floor.part != NONE {
                let part = floor.part as usize;
                if sizes.len() <= part {
                    sizes.resize(part + 1, 0);
                }
                sizes[part] += 1;
            }
        }
        sizes
    }

    /// The floor under or over `at` that is closest to it, if there is one within `reach`.
    pub fn floor_at(&self, at: Vec3, reach: f32) -> Option<&Floor> {
        let x = ((at.x - self.low[0]) / self.step).floor();
        let z = ((at.z - self.low[1]) / self.step).floor();
        if x < 0.0 || z < 0.0 || x as usize >= self.width || z as usize >= self.depth {
            return None;
        }
        self.floors[self.column(x as usize, z as usize)]
            .iter()
            .filter(|floor| (floor.y - at.y).abs() <= reach)
            .min_by(|a, b| (a.y - at.y).abs().total_cmp(&(b.y - at.y).abs()))
    }

    /// The length of the shortest way between two places on the ground.
    pub fn way_between(&self, from: Vec3, to: Vec3) -> Option<f32> {
        let place = |at: Vec3| {
            let x = ((at.x - self.low[0]) / self.step) as usize;
            let z = ((at.z - self.low[1]) / self.step) as usize;
            let index = self
                .column(x, z)
                .find(|&index| (self.floors[index].y - at.y).abs() < 0.1)?;
            Some((x, z, index))
        };
        self.shortest(place(from)?, place(to)?)
    }

    fn inside(&self, at: Vec2, low: [f32; 2], high: [f32; 2]) -> bool {
        at.x >= low[0] && at.x < high[0] && at.y >= low[1] && at.y < high[1]
    }
}

/// The floors of a few rows of columns.
#[allow(clippy::too_many_arguments)]
fn strip_floors(
    sources: &[&Geometry],
    volumes: &[&Volume],
    shape: AgentShape,
    low: [f32; 2],
    step: f32,
    width: usize,
    first: usize,
    end: usize,
) -> (Vec<u32>, Vec<Floor>) {
    let (step, left, front) = (f64::from(step), f64::from(low[0]), f64::from(low[1]));
    let from = front + first as f64 * step;
    let to = front + end as f64 * step;
    let steepest = f64::from(shape.max_slope).cos();
    let mut pieces: Vec<Piece> = Vec::new();
    let (mut face, mut spare) = (Vec::new(), Vec::new());
    for geometry in sources {
        let mut index = 0;
        while index < geometry.triangles.len() {
            // One body, or all that is of none.
            let body = geometry.bodies.get(index).copied().unwrap_or(0);
            let count = geometry.bodies[index.min(geometry.bodies.len())..]
                .iter()
                .take_while(|&&other| other == body)
                .count();
            let last = if count == 0 {
                geometry.triangles.len()
            } else {
                index + count
            };
            let begun = pieces.len();
            for triangle in &geometry.triangles[index..last] {
                let corners = triangle.map(|i| {
                    let at = geometry.vertices[i as usize];
                    [f64::from(at.x), f64::from(at.y), f64::from(at.z)]
                });
                let [a, b, c] = corners;
                let least = |axis: usize| a[axis].min(b[axis]).min(c[axis]);
                let most = |axis: usize| a[axis].max(b[axis]).max(c[axis]);
                if most(2) < from || least(2) > to || most(0) < left {
                    continue;
                }
                let column = |v: f64, low: f64| ((v - low) / step).floor();
                if column(least(0), left) >= width as f64 {
                    continue;
                }
                let columns = column(least(0), left).max(0.0) as usize
                    ..=(column(most(0), left) as usize).min(width - 1);
                let rows = (column(least(2), front).max(first as f64) as usize)
                    ..=(column(most(2), front) as usize).min(end - 1);
                let (u, v) = (
                    [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
                    [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
                );
                let normal = [
                    u[1] * v[2] - u[2] * v[1],
                    u[2] * v[0] - u[0] * v[2],
                    u[0] * v[1] - u[1] * v[0],
                ];
                let length = normal.iter().map(|n| n * n).sum::<f64>().sqrt();
                if length <= 1.0e-14 {
                    continue;
                }
                let up = normal[1] / length;
                for z in rows {
                    let near = front + z as f64 * step;
                    let mut row = corners.to_vec();
                    cut(&mut row, &mut spare, 2, near, 1.0);
                    cut(&mut row, &mut spare, 2, near + step, -1.0);
                    if row.is_empty() {
                        continue;
                    }
                    for x in columns.clone() {
                        let beside = left + x as f64 * step;
                        face.clear();
                        face.extend_from_slice(&row);
                        cut(&mut face, &mut spare, 0, beside, 1.0);
                        cut(&mut face, &mut spare, 0, beside + step, -1.0);
                        if face.is_empty() {
                            continue;
                        }
                        let lowest = face.iter().map(|at| at[1]).fold(f64::MAX, f64::min);
                        let highest = face.iter().map(|at| at[1]).fold(f64::MIN, f64::max);
                        let mut floor = f32::NAN;
                        if up > steepest {
                            let (px, pz) = (beside + 0.5 * step, near + 0.5 * step);
                            let edge = |p: [f64; 3], q: [f64; 3]| {
                                (q[2] - p[2]) * (px - p[0]) - (q[0] - p[0]) * (pz - p[2])
                            };
                            if [edge(a, b), edge(b, c), edge(c, a)]
                                .iter()
                                .all(|&e| e >= -1.0e-9)
                            {
                                let off = normal[0] * (px - a[0]) + normal[2] * (pz - a[2]);
                                floor = (a[1] - off / normal[1]) as f32;
                            }
                        }
                        pieces.push(Piece {
                            column: ((z - first) * width + x) as u32,
                            low: lowest as f32,
                            high: highest as f32,
                            floor,
                        });
                    }
                }
            }
            if geometry.solid && body != LOOSE {
                // Full from the lowest face to the highest.
                let mut whole: Vec<Piece> = pieces[begun..].to_vec();
                whole.sort_by_key(|piece| piece.column);
                for same in whole.chunk_by(|a, b| a.column == b.column) {
                    pieces.push(Piece {
                        column: same[0].column,
                        low: same.iter().map(|p| p.low).fold(f32::MAX, f32::min),
                        high: same.iter().map(|p| p.high).fold(f32::MIN, f32::max),
                        floor: f32::NAN,
                    });
                }
            }
            index = last;
        }
    }
    pieces.sort_by(|a, b| a.column.cmp(&b.column).then(a.low.total_cmp(&b.low)));

    let mut counts = vec![0u32; (end - first) * width];
    let mut floors = Vec::new();
    let mut found: Vec<Floor> = Vec::new();
    let rough = 1.5 * step as f32;
    for same in pieces.chunk_by(|a, b| a.column == b.column) {
        found.clear();
        let (x, z) = (
            same[0].column as usize % width,
            first + same[0].column as usize / width,
        );
        let at = Vec2::new(
            (left + (x as f64 + 0.5) * step) as f32,
            (front + (z as f64 + 0.5) * step) as f32,
        );
        for piece in same.iter().filter(|piece| !piece.floor.is_nan()) {
            // On top of what is lower than a step.
            let mut feet = piece.floor;
            for other in same {
                let over = if other.floor.is_nan() {
                    other.high
                } else {
                    other.floor
                };
                let limit = piece.floor + shape.max_climb + 1.0e-3;
                if over > piece.floor + rough && over <= limit && other.low <= limit {
                    feet = feet.max(over);
                }
            }
            let (knee, head) = (feet + shape.max_climb, feet + shape.height);
            let stuck = same.iter().any(|other| {
                other.high > knee + 1.0e-3 && other.low < head - 1.0e-3 && {
                    // The ground itself, where it is steep.
                    other.floor.is_nan() || (other.floor - feet).abs() > rough
                }
            });
            let blocked = volumes.iter().any(|volume| {
                volume.area.is_none()
                    && feet >= volume.min_y - 0.05
                    && feet <= volume.max_y
                    && within(&volume.outline, at)
            });
            if stuck || blocked {
                continue;
            }
            let top = same
                .iter()
                .map(|other| other.low)
                .filter(|&low| low >= head - 1.0e-3)
                .fold(f32::MAX, f32::min);
            found.push(Floor {
                y: feet,
                top,
                clear: f32::MAX,
                beside: [NONE; 4],
                part: NONE,
                slim: NONE,
            });
        }
        found.sort_by(|a, b| b.y.total_cmp(&a.y));
        found.dedup_by(|low, high| high.y - low.y < 0.02);
        counts[same[0].column as usize] = found.len() as u32;
        floors.extend_from_slice(&found);
    }
    (counts, floors)
}

fn within(outline: &[[f32; 2]], at: Vec2) -> bool {
    let mut sides = [false; 2];
    for i in 0..outline.len() {
        let (a, b) = (outline[i], outline[(i + 1) % outline.len()]);
        let side = (b[0] - a[0]) * (at.y - a[1]) - (b[1] - a[1]) * (at.x - a[0]);
        sides[usize::from(side > 0.0)] |= side != 0.0;
    }
    sides != [true, true]
}

/// How good a surface is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ground {
    /// Places looked at where the agent can stand, and how many of them the surface has.
    pub places: usize,
    pub covered: usize,
    /// The same for places that have a tenth of a metre more room than needed.
    pub roomy: usize,
    pub roomy_covered: usize,
    /// Places of the surface looked at.
    pub claims: usize,
    /// Without any ground, or with the agent's middle in or beyond something.
    pub empty: usize,
    /// Closer to what is in the way than the radius by more than 5 cm, and by more than a quarter
    /// of the radius.
    pub close: usize,
    pub too_close: usize,
    /// By how much at the worst, in metres.
    pub deepest: f32,
    /// How far the surface is off the true height: the sum, and the worst.
    pub off: f64,
    pub worst_off: f32,
    /// Offs of all places, for the 99th percentile.
    pub off_99: f32,
}

impl Ground {
    pub fn share(part: usize, all: usize) -> f64 {
        100.0 * part as f64 / all.max(1) as f64
    }
}

/// Islands smaller than this many square metres are not asked for.
pub fn smallest(mesh: &NavMesh) -> f32 {
    let settings = mesh.settings();
    f32::from(settings.min_region_cells) * settings.cell_size * settings.cell_size
}

/// Holds a surface against the truth in the rectangle from `low` to `high`, at every `every`th
/// column.
pub fn ground(
    truth: &Truth,
    mesh: &NavMesh,
    low: [f32; 2],
    high: [f32; 2],
    every: usize,
    pool: &Pool,
) -> Ground {
    let filter = Filter::default();
    let radius = truth.shape.radius;
    let sizes = truth.sizes();
    let least = (smallest(mesh) / (truth.step * truth.step)) as u32;
    let reach = truth.shape.max_climb.max(0.1) + mesh.settings().cell_height;
    let rows: Vec<(Ground, Vec<f32>)> = pool.each(truth.depth.div_ceil(every), |row| {
        let mut all = Ground::default();
        let mut offs = Vec::new();
        let z = row * every;
        for x in (0..truth.width).step_by(every) {
            let at = truth.middle(x, z);
            if !truth.inside(at, low, high) {
                continue;
            }
            for index in truth.column(x, z) {
                let floor = &truth.floors[index];
                if floor.part == NONE || sizes[floor.part as usize] < least {
                    continue;
                }
                let roomy = floor.clear >= radius + 0.1;
                all.places += 1;
                all.roomy += usize::from(roomy);
                let found = mesh.nearest(
                    Vec3::new(at.x, floor.y, at.y),
                    Vec3::new(1.0e-3, reach, 1.0e-3),
                    &filter,
                );
                if let Some(found) = found {
                    all.covered += 1;
                    all.roomy_covered += usize::from(roomy);
                    offs.push((found.position.y - floor.y).abs());
                }
            }
        }
        (all, offs)
    });
    let mut all = Ground::default();
    let mut offs = Vec::new();
    for (row, mut some) in rows {
        all.places += row.places;
        all.covered += row.covered;
        all.roomy += row.roomy;
        all.roomy_covered += row.roomy_covered;
        offs.append(&mut some);
    }
    offs.sort_by(f32::total_cmp);
    all.off = offs.iter().map(|&off| f64::from(off)).sum::<f64>() / offs.len().max(1) as f64;
    all.worst_off = offs.last().copied().unwrap_or_default();
    all.off_99 = offs.get(offs.len() * 99 / 100).copied().unwrap_or_default();

    // What the surface says, polygon by polygon, on the same raster.
    let spacing = truth.step * every as f32;
    for (_, _, corners) in mesh.polygons() {
        let flat: Vec<Vec2> = corners.iter().map(|at| Vec2::new(at.x, at.z)).collect();
        let (least, most) = flat.iter().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(least, most), &at| (least.min(at), most.max(at)),
        );
        if most.x < low[0] || most.y < low[1] || least.x > high[0] || least.y > high[1] {
            continue;
        }
        let middle =
            corners.iter().fold(Vec3::ZERO, |sum, &at| sum + at) * (1.0 / corners.len() as f32);
        let first = |v: f32| (v / spacing).ceil() as i64;
        let tall = corners
            .iter()
            .map(|at| (at.y - middle.y).abs())
            .fold(0.0, f32::max);
        for z in first(least.y.max(low[1]))..=first(most.y.min(high[1])) {
            for x in first(least.x.max(low[0]))..=first(most.x.min(high[0])) {
                let at = Vec2::new(x as f32 * spacing, z as f32 * spacing);
                let inside = (0..flat.len()).all(|i| {
                    let (a, b) = (flat[i], flat[(i + 1) % flat.len()]);
                    (b - a).perp_dot(at - a) >= 0.0
                });
                if !inside || !truth.inside(at, low, high) {
                    continue;
                }
                let extent = Vec3::new(1.0e-3, tall + 1.0, 1.0e-3);
                let Some(found) = mesh.nearest(Vec3::new(at.x, middle.y, at.y), extent, &filter)
                else {
                    continue;
                };
                all.claims += 1;
                let Some(floor) = truth.floor_at(found.position, reach) else {
                    all.empty += 1;
                    all.deepest = all.deepest.max(radius);
                    continue;
                };
                let deep = radius - (floor.clear + truth.step);
                all.close += usize::from(deep > 0.05);
                all.too_close += usize::from(deep > 0.25 * radius);
                all.deepest = all.deepest.max(deep);
            }
        }
    }
    all
}

/// How good the ways are that a surface gives.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ways {
    /// Pairs of places with a way between them, and how many of them the surface connects.
    pub pairs: usize,
    pub found: usize,
    /// Pairs without a way, even if gaps are wider than they look, and how many of them the surface connects nevertheless.
    pub apart: usize,
    pub wrong: usize,
    /// The length of the ways found against the best: on the average, and the worst.
    pub longer: f64,
    pub longest: f64,
}

/// Two places on the ground, and what is known about the way between them.
struct Pair {
    ends: [Place; 2],
    at: [Vec3; 2],
    joined: bool,
    /// Whether there is no way, even if gaps are wider than they look.
    apart: bool,
}

/// `count` pairs of places with some room around them, on pieces of ground of at least `least`
/// square metres.
fn pairs(truth: &Truth, least: f32, count: usize) -> Vec<Pair> {
    let sizes = truth.sizes();
    let least = (least / (truth.step * truth.step)) as u32;
    let mut places = Vec::new();
    for z in 0..truth.depth {
        for x in 0..truth.width {
            for index in truth.column(x, z) {
                let floor = &truth.floors[index];
                if floor.part != NONE
                    && sizes[floor.part as usize] >= least
                    && floor.clear >= truth.shape.radius + truth.step
                {
                    places.push((x, z, index));
                }
            }
        }
    }
    if places.is_empty() {
        return Vec::new();
    }
    let mut rng = foundation::rng::Rng::from_seed(5);
    let pair = |_| {
        let mut one = || places[rng.gen_range_usize(places.len())];
        let ends = [one(), one()];
        let at = ends.map(|(x, z, index)| {
            let at = truth.middle(x, z);
            Vec3::new(at.x, truth.floors[index].y, at.y)
        });
        let [from, to] = ends.map(|end| &truth.floors[end.2]);
        Pair {
            ends,
            at,
            joined: from.part == to.part,
            apart: from.part != to.part && from.slim != to.slim,
        }
    };
    (0..count).map(pair).collect()
}

/// Asks a rough map of the ground which of `count` pairs of places hang together.
pub fn parts(truth: &Truth, map: &Survey, least: f32, count: usize, whole: bool) -> Ways {
    let reach = truth.shape.radius + 2.0 * truth.step;
    let mut all = Ways::default();
    for pair in pairs(truth, least, count) {
        let [from, to] = pair.at.map(|at| map.part_at(at, reach));
        let found = from.is_some() && from == to;
        if pair.joined {
            all.pairs += 1;
            all.found += usize::from(found);
        } else if pair.apart && whole {
            all.apart += 1;
            all.wrong += usize::from(found);
        }
    }
    all
}

/// Asks for ways between `count` pairs of places and measures the first `measured` of them, for the
/// best way takes long to find. `whole` says that the truth has all of the
/// level, so that no way can lead around outside of it.
pub fn ways(
    truth: &Truth,
    mesh: &NavMesh,
    count: usize,
    measured: usize,
    whole: bool,
    pool: &Pool,
) -> Ways {
    let filter = Filter::default();
    let pairs = pairs(truth, smallest(mesh), count);
    let pairs = pairs.into_iter().enumerate().collect();
    let answers = pool.map(pairs, |(number, pair): (usize, Pair)| {
        let path = mesh.find_path(pair.at[0], pair.at[1], &filter).ok();
        let complete = path.filter(|path| path.complete);
        if !pair.joined {
            return (false, pair.apart, complete.is_some(), None);
        }
        let ratio = complete
            .as_ref()
            .filter(|_| number < measured)
            .and_then(|path| {
                let best = truth.shortest(pair.ends[0], pair.ends[1])?;
                let flat: f32 = path
                    .points
                    .windows(2)
                    .map(|pair| {
                        let way = pair[1].position - pair[0].position;
                        Vec2::new(way.x, way.z).length()
                    })
                    .sum();
                (best > 1.0).then(|| f64::from(flat / best))
            });
        (true, false, complete.is_some(), ratio)
    });
    let mut all = Ways::default();
    let mut ratios = 0;
    for (joined, apart, complete, ratio) in answers {
        if joined {
            all.pairs += 1;
            all.found += usize::from(complete);
        } else if apart && whole {
            all.apart += 1;
            all.wrong += usize::from(complete);
        }
        if let Some(ratio) = ratio {
            ratios += 1;
            all.longer += ratio;
            all.longest = all.longest.max(ratio);
        }
    }
    all.longer /= f64::from(ratios.max(1));
    all
}

struct Next {
    total: f32,
    index: u32,
}

impl PartialEq for Next {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Next {}
impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Next {
    fn cmp(&self, other: &Self) -> Ordering {
        let order = other.total.total_cmp(&self.total);
        order.then(other.index.cmp(&self.index))
    }
}

type Place = (usize, usize, usize);

impl Truth {
    /// The length seen from above of the shortest way between two places, by a search in which
    /// every column is reached in a straight line from the last corner (Lazy Theta*, Nash and
    /// others 2010). It is at most about a hundredth longer than the best there is.
    fn shortest(&self, from: Place, to: Place) -> Option<f32> {
        #[derive(Clone, Copy)]
        struct Seen {
            cost: f32,
            before: u32,
            /// The column from which it was reached.
            by: u32,
            column: [u32; 2],
            done: bool,
        }
        let goal = self.middle(to.0, to.1);
        let middle = |column: [u32; 2]| self.middle(column[0] as usize, column[1] as usize);
        let new = Seen {
            cost: f32::MAX,
            before: NONE,
            by: NONE,
            column: [0; 2],
            done: false,
        };
        let mut seen = vec![new; self.floors.len()];
        let mut open = BinaryHeap::new();
        let first = from.2 as u32;
        seen[from.2] = Seen {
            cost: 0.0,
            before: first,
            by: first,
            column: [from.0 as u32, from.1 as u32],
            done: false,
        };
        open.push(Next {
            total: 0.0,
            index: first,
        });
        while let Some(next) = open.pop() {
            let index = next.index;
            if seen[index as usize].done {
                continue;
            }
            seen[index as usize].done = true;
            let mut me = seen[index as usize];
            let at = middle(me.column);
            let around = self.around(index, me.column);
            let corner = seen[me.before as usize];
            if !self.sees(me.before, corner.column, index, me.column) {
                // It was taken for granted that the corner is in sight. From beside, then.
                me.cost = f32::MAX;
                let by = Some((me.by, seen[me.by as usize].column));
                for &(beside, column) in around.iter().chain([&by]).flatten() {
                    let other = seen[beside as usize];
                    let cost = other.cost + middle(column).distance(at);
                    if other.done && cost < me.cost {
                        me.cost = cost;
                        me.before = beside;
                    }
                }
                seen[index as usize] = me;
            }
            if index as usize == to.2 {
                return Some(me.cost);
            }
            let corner = seen[me.before as usize];
            for &(beside, column) in around.iter().flatten() {
                let cost = corner.cost + middle(corner.column).distance(middle(column));
                let other = &mut seen[beside as usize];
                if !other.done && cost < other.cost {
                    *other = Seen {
                        cost,
                        before: me.before,
                        by: index,
                        column,
                        done: false,
                    };
                    open.push(Next {
                        total: cost + middle(column).distance(goal),
                        index: beside,
                    });
                }
            }
        }
        None
    }

    /// The eight columns around one that one can step to from it.
    fn around(&self, index: u32, column: [u32; 2]) -> [Option<(u32, [u32; 2])>; 8] {
        let mut all = [None; 8];
        let stands = |index: u32| index != NONE && self.stands(index as usize);
        let moved = |column: [u32; 2], side: usize| {
            let (dx, dz) = SIDES[side];
            [
                column[0].wrapping_add_signed(dx),
                column[1].wrapping_add_signed(dz),
            ]
        };
        for side in 0..4 {
            let beside = self.floors[index as usize].beside[side];
            if !stands(beside) {
                continue;
            }
            let there = moved(column, side);
            all[side] = Some((beside, there));
            // The corners on both sides of it, whichever way around they are reached.
            for (then, corner) in [((side + 1) % 4, side), ((side + 3) % 4, (side + 3) % 4)] {
                let slant = self.floors[beside as usize].beside[then];
                if stands(slant) {
                    all[4 + corner] = Some((slant, moved(there, then)));
                }
            }
        }
        all
    }

    /// Whether one can walk from one column to another in a straight line.
    fn sees(&self, from: u32, at: [u32; 2], to: u32, goal: [u32; 2]) -> bool {
        let (dx, dz) = (goal[0] as i32 - at[0] as i32, goal[1] as i32 - at[1] as i32);
        let (sx, sz) = (dx.signum(), dz.signum());
        let (nx, nz) = (i64::from(dx.abs()), i64::from(dz.abs()));
        let mut index = from;
        let (mut ix, mut iz) = (0i64, 0i64);
        while ix < nx || iz < nz {
            let along_x = (1 + 2 * ix) * nz < (1 + 2 * iz) * nx;
            let side = if along_x {
                ix += 1;
                if sx < 0 { 0 } else { 2 }
            } else {
                iz += 1;
                if sz > 0 { 1 } else { 3 }
            };
            index = self.floors[index as usize].beside[side];
            if index == NONE || !self.stands(index as usize) {
                return false;
            }
        }
        index == to
    }
}
