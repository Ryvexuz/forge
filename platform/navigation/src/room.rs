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

/// From heights closer than this a face looks the same, in metres.
const ALIKE: f32 = 0.02;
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

/// The shapes that a face or a column has for someone at a height of `y`.
#[derive(Clone)]
struct Seen {
    y: f32,
    shapes: std::ops::Range<u32>,
}

/// Outlines of what is in the way, seen from above: convex, or a line, or a point.
struct Shapes {
    /// Shape `i` has `corners[ends[i]..ends[i + 1]]`.
    ends: Vec<u32>,
    corners: Vec<Vec2>,
}

impl Shapes {
    fn new() -> Self {
        Self {
            ends: vec![0],
            corners: Vec::new(),
        }
    }

    fn get(&self, index: u32) -> &[Vec2] {
        let index = index as usize;
        &self.corners[self.ends[index] as usize..self.ends[index + 1] as usize]
    }

    fn count(&self) -> u32 {
        self.ends.len() as u32 - 1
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

/// Finds the part of faces that is in a column and between two heights.
struct Faces {
    /// By face: its part between the heights that were asked for last, as one of the shapes.
    seen: Vec<Seen>,
    shapes: Shapes,
    face: Vec<Vec3>,
    spare: Vec<Vec3>,
    outline: Vec<Vec2>,
    cut: Vec<Vec2>,
}

/// Keeps the part of an outline where `keep` is not negative.
fn cut<P: Copy>(
    outline: &mut Vec<P>,
    spare: &mut Vec<P>,
    keep: impl Fn(P) -> f32,
    between: impl Fn(P, P, f32) -> P,
) {
    if outline.iter().all(|&at| keep(at) >= 0.0) {
        return;
    }
    spare.clear();
    for i in 0..outline.len() {
        let (a, b) = (outline[i], outline[(i + 1) % outline.len()]);
        let (inside_a, inside_b) = (keep(a), keep(b));
        if inside_a >= 0.0 {
            spare.push(a);
        }
        if (inside_a >= 0.0) != (inside_b >= 0.0) {
            spare.push(between(a, b, inside_a / (inside_a - inside_b)));
        }
    }
    std::mem::swap(outline, spare);
}

impl Faces {
    fn new(count: usize) -> Self {
        let unseen = Seen {
            y: f32::NAN,
            shapes: 0..0,
        };
        Self {
            seen: vec![unseen; count],
            shapes: Shapes::new(),
            face: Vec::new(),
            spare: Vec::new(),
            outline: Vec::new(),
            cut: Vec::new(),
        }
    }

    /// Adds what someone at a height of `y` would walk into in a column: above what is stepped
    /// onto and below the head.
    fn near(
        &mut self,
        field: &Field,
        grid: &Grid,
        triangles: &[Triangle],
        [x, z]: [usize; 2],
        y: f32,
        shapes: &mut Shapes,
    ) {
        let (low, high) = (y + grid.max_climb + TOUCH, y + grid.tall - TOUCH);
        let middle = field.middle(x, z);
        let around = Vec2::splat((0.5 + TOUCH) * field.cell);
        let (from, to) = (middle - around, middle + around);
        for piece in field.pieces(x, z) {
            if piece.face == NONE || piece.high <= low || piece.low >= high {
                continue;
            }
            let face = piece.face as usize;
            let known = &self.seen[face];
            if known.y.is_nan() || (known.y - y).abs() > ALIKE {
                let first = self.shapes.count();
                self.slice(&triangles[face].corners, low, high, field.low);
                if !self.outline.is_empty() {
                    self.shapes.add(&self.outline);
                }
                self.seen[face] = Seen {
                    y,
                    shapes: first..self.shapes.count(),
                };
            }
            for shape in self.seen[face].shapes.clone() {
                let whole = self.shapes.get(shape);
                if let &[a, b] = whole {
                    if let Some((a, b)) = clip(a, b, from, to) {
                        shapes.add(&[a, b]);
                    }
                    continue;
                }
                self.outline.clear();
                self.outline.extend_from_slice(whole);
                let (outline, spare) = (&mut self.outline, &mut self.cut);
                let between = |a: Vec2, b: Vec2, t: f32| a.lerp(b, t);
                cut(outline, spare, |at| at.x - from.x, between);
                cut(outline, spare, |at| to.x - at.x, between);
                cut(outline, spare, |at| at.y - from.y, between);
                cut(outline, spare, |at| to.y - at.y, between);
                if !outline.is_empty() {
                    shapes.add(outline);
                }
            }
        }
    }

    /// Leaves the outline of the part of a face from the height `low` to `high`, seen from above
    /// and counted from `origin`: a line for an upright face.
    fn slice(&mut self, corners: &[Vec3; 3], low: f32, high: f32, origin: [f32; 2]) {
        self.face.clear();
        self.face.extend_from_slice(corners);
        let between = |a: Vec3, b: Vec3, t: f32| a.lerp(b, t);
        cut(&mut self.face, &mut self.spare, |at| at.y - low, between);
        cut(&mut self.face, &mut self.spare, |at| high - at.y, between);
        self.outline.clear();
        let flat = |at: &Vec3| Vec2::new(at.x - origin[0], at.z - origin[1]);
        self.outline.extend(self.face.iter().map(flat));
        let Some(&first) = self.outline.first() else {
            return;
        };
        // The two that are furthest apart, if all the others are on the line between them.
        let furthest = |from: Vec2| {
            let away = |at: &Vec2| (*at - from).length_sq();
            let all = self.outline.iter().copied();
            all.max_by(|a, b| away(a).total_cmp(&away(b)))
                .unwrap_or(from)
        };
        let one = furthest(first);
        let two = furthest(one);
        let way = two - one;
        let slack = 1.0e-4 * way.length();
        if self
            .outline
            .iter()
            .all(|&at| cross(way, at - one).abs() <= slack)
        {
            self.outline.clear();
            self.outline.extend([one, two]);
        }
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
            shapes: Shapes::new(),
        };
        room.look_beside(field, grid, triangles, blocked);
        room.hand_on(field, reach + 1.5 * field.cell);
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

    fn offer(&mut self, spot: usize, at: Vec2, shapes: std::ops::Range<u32>) {
        for shape in shapes {
            let away = closest(self.shapes.get(shape), at).0;
            if away < self.away[spot] {
                self.away[spot] = away;
                self.nearest[spot] = shape;
            }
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
        let width = field.width;
        let half = 0.5 * field.cell;
        let blocked = blocked.iter().map(|&volume| {
            let shape = self.shapes.add(&field.outline(volume));
            (volume, shape)
        });
        let blocked: Vec<(&Volume, u32)> = blocked.collect();
        // Several places ask for the same face or the same column, mostly from the same height.
        let unseen = Seen {
            y: f32::NAN,
            shapes: 0..0,
        };
        let mut faces = Faces::new(field.faces.len());
        let mut beside = vec![unseen.clone(); width * width];
        let mut ends = vec![unseen; width * width];
        for z in 0..width {
            for x in 0..width {
                for index in field.column(x, z) {
                    let spot = &field.spots[index];
                    if spot.area == 0 {
                        continue;
                    }
                    let open = |link: u32| {
                        // Only volumes take away ground that is there.
                        link != NONE && (blocked.is_empty() || field.spots[link as usize].area != 0)
                    };
                    if spot.links.iter().all(|&link| open(link)) {
                        continue;
                    }
                    let at = field.middle(x, z);
                    let mut bare = [false; 4];
                    let mut end = |room: &mut Self, column: [usize; 2]| {
                        let seen = &mut ends[column[1] * width + column[0]];
                        if seen.y != spot.y {
                            let first = room.shapes.count();
                            edges_near(field, triangles, grid, column, spot.y, |a, b| {
                                room.shapes.add(&[a, b]);
                            });
                            *seen = Seen {
                                y: spot.y,
                                shapes: first..room.shapes.count(),
                            };
                        }
                        room.offer(index, at, seen.shapes.clone());
                        !seen.shapes.is_empty()
                    };
                    let mut ends_here = end(self, [x, z]);
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        if open(spot.links[side]) {
                            continue;
                        }
                        let (nx, nz) = (x as i32 + dx, z as i32 + dz);
                        let last = width as i32;
                        if nx < 0 || nz < 0 || nx >= last || nz >= last {
                            // The end of the field is further away than anybody looks.
                            continue;
                        }
                        let (nx, nz) = (nx as usize, nz as usize);
                        ends_here |= end(self, [nx, nz]);
                        let seen = &mut beside[nz * width + nx];
                        if seen.y != spot.y {
                            let first = self.shapes.count();
                            let column = [nx, nz];
                            faces.near(field, grid, triangles, column, spot.y, &mut self.shapes);
                            *seen = Seen {
                                y: spot.y,
                                shapes: first..self.shapes.count(),
                            };
                        }
                        self.offer(index, at, seen.shapes.clone());
                        let mut found = !seen.shapes.is_empty();
                        for &(volume, shape) in &blocked {
                            if spot.y >= volume.min_y - grid.cell_height
                                && spot.y <= volume.max_y + TOUCH
                                && inside(self.shapes.get(shape), field.middle(nx, nz))
                            {
                                found = true;
                                self.offer(index, at, shape..shape + 1);
                            }
                        }
                        bare[side] = !found;
                    }
                    // Nothing that is known of stands there.
                    for (side, (dx, dz)) in SIDES.into_iter().enumerate() {
                        if bare[side] && !ends_here {
                            let towards = Vec2::new(dx as f32, dz as f32) * half;
                            let along = Vec2::new(-towards.y, towards.x);
                            let middle = at + towards;
                            let shape = self.shapes.add(&[middle - along, middle + along]);
                            self.offer(index, at, shape..shape + 1);
                        }
                    }
                }
            }
        }
    }

    /// In rings around all that is in the way, each place gives what is closest to it to those
    /// around it that are further from what they know. Open ground is not looked at.
    fn hand_on(&mut self, field: &Field, reach: f32) {
        let cell = field.cell;
        let width = field.width as i32;
        // By distance, so that a place mostly knows the closest thing when its turn comes.
        let step = 0.25 * cell;
        let ring = |away: f32| (away / step) as usize;
        let mut rings: Vec<Vec<(u32, i32)>> = vec![Vec::new(); ring(reach) + 1];
        for (column, range) in field.start.windows(2).enumerate() {
            for spot in range[0]..range[1] {
                let away = self.away[spot as usize];
                if away < reach {
                    rings[ring(away)].push((spot, column as i32));
                }
            }
        }
        let (mut now, mut next) = (0, 0);
        while now < rings.len() {
            let Some(&(from, column)) = rings[now].get(next) else {
                (now, next) = (now + 1, 0);
                continue;
            };
            next += 1;
            let from = from as usize;
            let (known, shape) = (self.away[from], self.nearest[from]);
            if ring(known) < now {
                // Something closer was found, and it had its turn with that.
                continue;
            }
            let links = field.spots[from].links;
            let after = |spot: u32, side: usize| match spot {
                NONE => NONE,
                spot => field.spots[spot as usize].links[side],
            };
            for side in 0..4 {
                let turn = (side + 1) % 4;
                let slant = match after(links[side], turn) {
                    NONE => after(links[turn], side),
                    slant => slant,
                };
                let step = |side: usize| SIDES[side].0 + SIDES[side].1 * width;
                let (one, two) = (column + step(side), column + step(side) + step(turn));
                // Each with how much closer the thing can be to it.
                for (to, there, nearer) in [(links[side], one, 1.001), (slant, two, 1.416)] {
                    if to == NONE {
                        continue;
                    }
                    let to = to as usize;
                    if self.nearest[to] == shape
                        || field.spots[to].area == 0
                        || known - nearer * cell >= self.away[to]
                    {
                        continue;
                    }
                    let away = {
                        let (x, z) = ((there % width) as usize, (there / width) as usize);
                        closest(self.shapes.get(shape), field.middle(x, z)).0
                    };
                    if away < self.away[to] {
                        self.away[to] = away;
                        self.nearest[to] = shape;
                        if away < reach {
                            // Never before the ring that is being looked at.
                            rings[ring(away).max(now)].push((to as u32, there));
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
