//! How much room there is around each place to stand: the distance to the nearest thing that is
//! in the way, or to where the ground ends.
//!
//! Recast counts voxels. Here the distance is measured to the real faces and edges. Where one
//! cannot step on, the places beside that know why: faces that stand there, or an edge of the
//! ground. From them the closest one is handed on over ground that hangs together, so that what
//! cannot be walked around, such as the next steps of a stair, takes nothing away. This is the
//! distance transform by handing on the nearest place (Danielsson 1980) with real outlines.

use foundation::vec::{Vec2, Vec3};

use crate::build::{Grid, Triangle};
use crate::field::{Field, NONE, SIDES, inside};
use crate::geom::{closest_on_segment, cross};
use crate::types::Volume;

/// Slack for what touches, in metres.
const TOUCH: f32 = 1.0e-3;

/// How much room each place has, and what the closest thing to it is.
pub(crate) struct Room {
    /// By place of the field: metres, `f32::MAX` where nothing is near.
    pub away: Vec<f32>,
    pub nearest: Vec<u32>,
    /// How far from the middle of its column a place is, in [`PARTS`] of a column.
    pub aside: Vec<[i16; 2]>,
    shapes: Shapes,
}

/// Parts of a column in which places are counted.
pub(crate) const PARTS: i32 = 256;

/// Outlines of what is in the way, seen from above: convex, or a line, or a point.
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

    fn add(&mut self, corners: &[Vec2]) -> u32 {
        self.corners.extend_from_slice(corners);
        self.ends.push(self.corners.len() as u32);
        self.ends.len() as u32 - 2
    }
}

/// The point of a shape that is closest to `at`, and how far that is.
fn closest(corners: &[Vec2], at: Vec2) -> (f32, Vec2) {
    let count = corners.len();
    let mut best = (f32::MAX, at);
    let (mut left, mut right, mut area) = (false, false, 0.0);
    let edges = if count == 2 { 1 } else { count };
    for i in 0..edges {
        let (a, b) = (corners[i], corners[(i + 1) % count]);
        let near = a.lerp(b, closest_on_segment(a, b, at));
        let away = (near - at).length_sq();
        if away < best.0 {
            best = (away, near);
        }
        let side = cross(b - a, at - a);
        left |= side > 0.0;
        right |= side < 0.0;
        area += cross(a - corners[0], b - corners[0]);
    }
    if count > 2 && !(left && right) && area.abs() > 1.0e-6 {
        return (0.0, at);
    }
    (best.0.sqrt(), best.1)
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
        if self.face.iter().all(|&at| keep(at) >= 0.0) {
            return;
        }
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

    /// The part of a face that lies in the box from `low` to `high`, seen from above.
    fn slice(&mut self, corners: &[Vec3; 3], low: Vec3, high: Vec3, outline: &mut Vec<Vec2>) {
        self.face.clear();
        self.face.extend_from_slice(corners);
        self.cut(|at| at.y - low.y);
        self.cut(|at| high.y - at.y);
        self.cut(|at| at.x - low.x);
        self.cut(|at| high.x - at.x);
        self.cut(|at| at.z - low.z);
        self.cut(|at| high.z - at.z);
        outline.clear();
        outline.extend(self.face.iter().map(|at| Vec2::new(at.x, at.z)));
    }
}

impl Room {
    /// Measures up to a little more than `reach`. Ground in `blocked` is in the way.
    pub(crate) fn new(
        field: &Field,
        grid: &Grid,
        reach: f32,
        triangles: &[Triangle],
        blocked: &[&Volume],
    ) -> Self {
        let mut room = Self {
            away: vec![f32::MAX; field.spots.len()],
            nearest: vec![NONE; field.spots.len()],
            aside: Vec::new(),
            shapes: Shapes {
                ends: vec![0],
                corners: Vec::new(),
            },
        };
        room.look_beside(field, grid, triangles, blocked);
        room.hand_on(field, reach);
        room.aside = vec![[0; 2]; field.spots.len()];
        room
    }

    /// Finds the way through where it is hardly wider than an agent: the middle of a column may
    /// lie just beside it, but another place in the same column is on it.
    pub(crate) fn squeeze(&mut self, field: &Field, radius: f32) {
        let cell = field.cell;
        let mut found = Vec::new();
        for z in 0..field.width {
            for x in 0..field.width {
                for index in field.column(x, z) {
                    let away = self.away[index];
                    if field.spots[index].area == 0
                        || away >= radius - TOUCH
                        || away <= radius - 0.72 * cell
                    {
                        continue;
                    }
                    let links = field.spots[index].links;
                    let near = [index as u32, links[0], links[1], links[2], links[3]];
                    let middle = field.middle(x, z);
                    let mut at = middle;
                    // Away from what is closest, and then perhaps back from what is there.
                    for _ in 0..4 {
                        let (away, from) = self.from(&near, at);
                        if away >= radius {
                            break;
                        }
                        let off = at - from;
                        if away <= TOUCH {
                            break;
                        }
                        let step = off * ((radius + 0.5 * TOUCH - away) / away);
                        let most = Vec2::splat(0.48 * cell);
                        at = (at + step).max(middle - most).min(middle + most);
                    }
                    // In whole parts, as the outline is.
                    let scale = PARTS as f32 / cell;
                    let aside = [at.x - middle.x, at.y - middle.y];
                    let aside = aside.map(|v| (v * scale).round() as i16);
                    let at = middle
                        + Vec2::new(f32::from(aside[0]), f32::from(aside[1])) * (1.0 / scale);
                    let there = self.from(&near, at).0;
                    // On open ground the places further from the wall are enough.
                    let on = at + (at - middle) * (0.75 * cell / (at - middle).length().max(TOUCH));
                    if there >= radius - 0.5 * TOUCH && self.from(&near, on).0 < radius {
                        found.push((index, aside));
                    }
                }
            }
        }
        for (index, aside) in found {
            self.away[index] = radius;
            self.aside[index] = aside;
        }
    }

    /// How far `at` is from what is closest to one of `spots`.
    pub(crate) fn from(&self, spots: &[u32], at: Vec2) -> (f32, Vec2) {
        let mut best = (f32::MAX, at);
        for (i, &spot) in spots.iter().enumerate() {
            if spot == NONE {
                continue;
            }
            let shape = self.nearest[spot as usize];
            let known = |&other: &u32| other != NONE && self.nearest[other as usize] == shape;
            if shape == NONE || spots[..i].iter().any(known) {
                continue;
            }
            let found = closest(self.shapes.get(shape), at);
            if found.0 < best.0 {
                best = found;
            }
        }
        best
    }

    fn offer(&mut self, spot: usize, at: Vec2, corners: &[Vec2]) {
        let away = closest(corners, at).0;
        if away < self.away[spot] {
            self.away[spot] = away;
            self.nearest[spot] = self.shapes.add(corners);
        }
    }

    /// Finds what is in the way beside each place from which one cannot step on.
    fn look_beside(
        &mut self,
        field: &Field,
        grid: &Grid,
        triangles: &[Triangle],
        blocked: &[&Volume],
    ) {
        let cell = field.cell;
        let half = 0.5 * cell;
        let mut cutter = Cutter::default();
        let mut outline = Vec::new();
        let local = |at: Vec3| Vec3::new(at.x - field.low[0], at.y, at.z - field.low[1]);
        let blocked = blocked
            .iter()
            .map(|&volume| (volume, field.outline(volume)));
        let blocked: Vec<(&Volume, Vec<Vec2>)> = blocked.collect();
        for z in 0..field.width {
            for x in 0..field.width {
                for index in field.column(x, z) {
                    let spot = &field.spots[index];
                    if spot.area == 0 {
                        continue;
                    }
                    let open = |link: u32| link != NONE && field.spots[link as usize].area != 0;
                    if spot.links.iter().all(|&link| open(link)) {
                        continue;
                    }
                    let at = field.middle(x, z);
                    // What someone here would walk into: above what is stepped onto and below
                    // the head.
                    let low = spot.y + grid.max_climb + TOUCH;
                    let high = spot.y + grid.tall - TOUCH;
                    let mut bare = [false; 4];
                    let mut ends = false;
                    let mut end = |room: &mut Self, column: [usize; 2]| {
                        edges_near(field, triangles, grid, column, spot.y, |a, b| {
                            ends = true;
                            room.offer(index, at, &[a, b]);
                        });
                    };
                    end(self, [x, z]);
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        if open(spot.links[side]) {
                            continue;
                        }
                        let (nx, nz) = (x as i32 + dx, z as i32 + dz);
                        let last = field.width as i32;
                        if nx < 0 || nz < 0 || nx >= last || nz >= last {
                            // The end of the field is further away than anybody looks.
                            continue;
                        }
                        let (nx, nz) = (nx as usize, nz as usize);
                        end(self, [nx, nz]);
                        let beside = field.middle(nx, nz);
                        let around = half + TOUCH * cell;
                        let from = Vec3::new(beside.x - around, low, beside.y - around);
                        let to = Vec3::new(beside.x + around, high, beside.y + around);
                        let mut found = false;
                        for piece in field.pieces(nx, nz) {
                            if piece.face == NONE || piece.high <= low || piece.low >= high {
                                continue;
                            }
                            let corners = triangles[piece.face as usize].corners.map(local);
                            cutter.slice(&corners, from, to, &mut outline);
                            if !outline.is_empty() {
                                found = true;
                                self.offer(index, at, &outline);
                            }
                        }
                        for (volume, outline) in &blocked {
                            if spot.y >= volume.min_y - grid.cell_height
                                && spot.y <= volume.max_y + TOUCH
                                && inside(outline, beside)
                            {
                                found = true;
                                self.offer(index, at, outline);
                            }
                        }
                        bare[side] = !found;
                    }
                    // Nothing that is known of stands there.
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        if bare[side] && !ends {
                            let towards = Vec2::new(dx as f32, dz as f32) * half;
                            let along = Vec2::new(-towards.y, towards.x);
                            let middle = at + towards;
                            self.offer(index, at, &[middle - along, middle + along]);
                        }
                    }
                }
            }
        }
    }

    /// Twice over all places, forwards and back, each taking the thing of a neighbour that is
    /// closer to it than what it knows.
    fn hand_on(&mut self, field: &Field, reach: f32) {
        let cell = field.cell;
        let width = field.width;
        for (first, second) in [(0usize, 3usize), (2, 1)] {
            let forward = first == 0;
            for step in 0..width * width {
                let column = if forward {
                    step
                } else {
                    width * width - 1 - step
                };
                let at = field.middle(column % width, column / width);
                for index in field.start[column] as usize..field.start[column + 1] as usize {
                    let spot = &field.spots[index];
                    if spot.area == 0 {
                        continue;
                    }
                    // The neighbour to one side and the one diagonal to it, then the same a
                    // quarter turn on.
                    for (side, then) in [(first, second), (second, (first + 2) % 4)] {
                        let beside = spot.links[side];
                        if beside == NONE {
                            continue;
                        }
                        let diagonal = field.spots[beside as usize].links[then];
                        // Each with how much closer its thing can be to this place.
                        for (other, nearer) in [(beside, 1.001), (diagonal, 1.416)] {
                            if other == NONE {
                                continue;
                            }
                            let known = self.away[other as usize];
                            let shape = self.nearest[other as usize];
                            if shape == NONE
                                || shape == self.nearest[index]
                                || known >= reach + 2.0 * cell
                                || known - nearer * cell >= self.away[index]
                            {
                                continue;
                            }
                            let away = closest(self.shapes.get(shape), at).0;
                            if away < self.away[index] {
                                self.away[index] = away;
                                self.nearest[index] = shape;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The edges in one column of the ground at height `y` beyond which there is none.
fn edges_near(
    field: &Field,
    triangles: &[Triangle],
    grid: &Grid,
    [x, z]: [usize; 2],
    y: f32,
    mut found: impl FnMut(Vec2, Vec2),
) {
    let cell = field.cell;
    let spare = TOUCH * cell;
    let low = Vec2::new(x as f32 * cell - spare, z as f32 * cell - spare);
    let high = low + Vec2::splat(cell + 2.0 * spare);
    let near = |piece: &crate::field::Piece| {
        piece.face != NONE
            && field.faces[piece.face as usize].area != 0
            && piece.low <= y + grid.max_climb
            && piece.high >= y - grid.max_climb
    };
    let corners = |face: u32| {
        triangles[face as usize]
            .corners
            .map(|at| Vec2::new(at.x - field.low[0], at.z - field.low[1]))
    };
    for piece in field.pieces(x, z).iter().filter(|piece| near(piece)) {
        let all = corners(piece.face);
        for i in 0..3 {
            let (a, b) = (all[i], all[(i + 1) % 3]);
            let Some((from, to)) = clip(a, b, low, high) else {
                continue;
            };
            let along = b - a;
            let length = along.length();
            if length <= 1.0e-6 {
                continue;
            }
            // Triangles that face up have their inside on the left of each edge, seen with x to
            // the left. A step outwards:
            let out = Vec2::new(-along.y, along.x) * (2.0 * TOUCH / length);
            let middle = (from + to) * 0.5;
            let out = if cross(all[(i + 2) % 3] - a, along) * cross(out, along) > 0.0 {
                -out
            } else {
                out
            };
            let probe = middle + out;
            let (px, pz) = ((probe.x / cell).floor(), (probe.y / cell).floor());
            if px < 0.0 || pz < 0.0 || px >= field.width as f32 || pz >= field.width as f32 {
                continue;
            }
            let height = field.height(piece.face, middle);
            let goes_on = field.pieces(px as usize, pz as usize).iter().any(|other| {
                near(other)
                    && other.face != piece.face
                    && covers(&corners(other.face), probe)
                    && (field.height(other.face, probe) - height).abs() <= grid.max_climb + TOUCH
            });
            if !goes_on {
                found(from, to);
            }
        }
    }
}

fn covers(corners: &[Vec2; 3], at: Vec2) -> bool {
    let (mut left, mut right) = (false, false);
    for i in 0..3 {
        let (a, b) = (corners[i], corners[(i + 1) % 3]);
        let side = cross(b - a, at - a);
        // Two triangles that share an edge leave no crack.
        let slack = 1.0e-5 * (b - a).length();
        left |= side > slack;
        right |= side < -slack;
    }
    !(left && right)
}

/// The part of a line that is in a box.
fn clip(a: Vec2, b: Vec2, low: Vec2, high: Vec2) -> Option<(Vec2, Vec2)> {
    let way = b - a;
    let (mut from, mut to) = (0.0f32, 1.0f32);
    for (start, along, low, high) in [(a.x, way.x, low.x, high.x), (a.y, way.y, low.y, high.y)] {
        if along.abs() < 1.0e-9 {
            if start < low || start > high {
                return None;
            }
            continue;
        }
        let (mut near, mut far) = ((low - start) / along, (high - start) / along);
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        from = from.max(near);
        to = to.min(far);
    }
    (from <= to).then(|| (a + way * from, a + way * to))
}
