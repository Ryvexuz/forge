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
use crate::field::{Earlier, Field, NONE, SIDES, inside};
use crate::geom::{closest_on_segment, cross, down};
use crate::types::Volume;

/// Faces are seen from heights this far apart, in metres. Which one does not depend on who else
/// looks at them, so that a part of a tile can be built again by itself.
const ALIKE: f32 = 0.02;
/// Slack for what touches, in metres.
const TOUCH: f32 = 1.0e-3;

/// A place that has room beside the middle of its column.
struct Aside {
    index: usize,
    column: [usize; 2],
    aside: [i16; 2],
    /// Whether the way needs it.
    kept: bool,
}

/// A place and the four it is linked to.
fn around(field: &Field, index: usize) -> [u32; 5] {
    let links = field.spots[index].links;
    [index as u32, links[0], links[1], links[2], links[3]]
}

/// How much room each place has, and what the closest thing to it is.
#[derive(Clone)]
pub(crate) struct Room {
    /// By place of the field: metres, `f32::MAX` where nothing is near.
    pub away: Vec<f32>,
    pub nearest: Vec<u32>,
    /// What is closest on the other side, where that may be a narrow way.
    opposite: Vec<u32>,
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
#[derive(Clone)]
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
    // Most are lines.
    if let &[a, b] = corners {
        let near = a.lerp(b, closest_on_segment(a, b, at));
        return ((near - at).length(), near);
    }
    let count = corners.len();
    let mut best = (f32::MAX, at);
    let (mut left, mut right) = (false, false);
    // Asked for so often that the division for the rest of `i + 1` would show.
    let after = |i: usize| corners[if i + 1 == count { 0 } else { i + 1 }];
    for (i, &a) in corners.iter().enumerate() {
        let b = after(i);
        let near = a.lerp(b, closest_on_segment(a, b, at));
        let away = (near - at).length_sq();
        if away < best.0 {
            best = (away, near);
        }
        let side = cross(b - a, at - a);
        left |= side > 0.0;
        right |= side < 0.0;
    }
    if !(left && right) && count > 2 {
        // Within it, unless it is no more than a line.
        let first = corners[0];
        let parts = (0..count).map(|i| cross(corners[i] - first, after(i) - first));
        if parts.sum::<f32>().abs() > 1.0e-6 {
            return (0.0, at);
        }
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
        let above = |y: f32| (y + grid.max_climb + TOUCH, y + grid.tall - TOUCH);
        let (low, high) = above(y);
        let level = (y / ALIKE).round() * ALIKE;
        let middle = field.middle(x, z);
        let around = Vec2::splat((0.5 + TOUCH) * field.cell);
        let (from, to) = (middle - around, middle + around);
        for piece in field.pieces(x, z) {
            if piece.face == NONE || piece.high <= low || piece.low >= high {
                continue;
            }
            let face = piece.face as usize;
            if self.seen[face].y != level {
                let first = self.shapes.count();
                let (low, high) = above(level);
                self.slice(&triangles[face].corners, low, high, field.low);
                if !self.outline.is_empty() {
                    self.shapes.add(&self.outline);
                }
                self.seen[face] = Seen {
                    y: level,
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
        let mut room = Self::beside(field, grid, reach, triangles, blocked, None);
        room.spread(field, reach);
        room
    }

    /// The first part of that: only those beside something know of it. Where nothing changed they
    /// know what they did `earlier`.
    pub(crate) fn beside(
        field: &Field,
        grid: &Grid,
        reach: f32,
        triangles: &[Triangle],
        blocked: &[&Volume],
        earlier: Option<(Earlier, &Self)>,
    ) -> Self {
        let mut room = Self {
            away: vec![f32::MAX; field.spots.len()],
            nearest: vec![NONE; field.spots.len()],
            opposite: vec![NONE; field.spots.len()],
            aside: Vec::new(),
            shapes: Shapes::new(),
        };
        room.look_beside(field, grid, reach, triangles, blocked, earlier);
        room
    }

    /// The second part: they tell those around them.
    pub(crate) fn spread(&mut self, field: &Field, reach: f32) {
        self.hand_on(field, reach + 1.5 * field.cell);
        self.aside = vec![[0; 2]; field.spots.len()];
    }

    /// Finds the way through where it is hardly wider than an agent: the middle of a column may
    /// lie just beside it, but another place in the same column is on it.
    ///
    /// On open ground the places further from the wall are enough, and the ones beside it are left
    /// out, unless `everywhere` is set.
    pub(crate) fn squeeze(&mut self, field: &Field, radius: f32, everywhere: bool) {
        let cell = field.cell;
        // Places in columns side by side stay so close together that no wall fits between them.
        let most = (radius - 0.52 * cell).min(0.48 * cell);
        if most <= 0.0 {
            return;
        }
        // By ascending place.
        let mut found: Vec<Aside> = Vec::new();
        // Places whose middles have room, but perhaps not what is between two of them.
        let mut close = Vec::new();
        let hardly = radius + 0.125 * cell * cell / radius + TOUCH;
        for z in 0..field.width {
            for x in 0..field.width {
                for index in field.column(x, z) {
                    let away = self.away[index];
                    if field.spots[index].area == 0
                        || away >= hardly
                        || away <= radius - 0.72 * cell
                    {
                        continue;
                    }
                    if away >= radius - TOUCH {
                        close.push((index, [x, z]));
                        continue;
                    }
                    let near = around(field, index);
                    let middle = field.middle(x, z);
                    let at = self.push(&near, radius, middle, most);
                    // In whole parts, as the outline is.
                    let scale = PARTS as f32 / cell;
                    let aside = [at.x - middle.x, at.y - middle.y];
                    let aside = aside.map(|v| (v * scale).round() as i16);
                    let at = middle
                        + Vec2::new(f32::from(aside[0]), f32::from(aside[1])) * (1.0 / scale);
                    if self.from(&near, at).0 < radius - 0.5 * TOUCH {
                        continue;
                    }
                    let on = at + (at - middle) * (0.75 * cell / (at - middle).length().max(TOUCH));
                    found.push(Aside {
                        index,
                        column: [x, z],
                        aside,
                        kept: everywhere || self.from(&near, on).0 < radius,
                    });
                }
            }
        }
        if !everywhere {
            self.join(field, radius, &mut found);
        }
        found.retain(|one| one.kept);
        let before: Vec<f32> = found.iter().map(|one| self.away[one.index]).collect();
        for one in &found {
            self.away[one.index] = radius;
            self.aside[one.index] = one.aside;
        }
        if everywhere {
            return;
        }
        // A wall may end between two places that have room, and leave too little there.
        let blocked = |room: &Self, index: usize, column: [usize; 2]| {
            (0..4).any(|side| {
                let to = field.spots[index].links[side];
                to != NONE
                    && field.spots[to as usize].area != 0
                    && (radius - TOUCH..hardly).contains(&room.away[to as usize])
                    && !room.fits(field, radius, column, index, side)
            })
        };
        for (one, before) in found.iter().zip(before) {
            if blocked(self, one.index, one.column) {
                self.away[one.index] = before;
                self.aside[one.index] = [0; 2];
            }
        }
        for (index, column) in close {
            if blocked(self, index, column) {
                self.away[index] = radius - 2.0 * TOUCH;
            }
        }
    }

    /// Keeps also those that no place further from the wall stands in for, and with them what is
    /// narrow hangs together with the open ground at both of its ends.
    fn join(&self, field: &Field, radius: f32, found: &mut [Aside]) {
        let is_open = |to: u32| {
            to != NONE
                && field.spots[to as usize].area != 0
                && self.away[to as usize] >= radius - TOUCH
        };
        let mut next = Vec::new();
        for one in &mut *found {
            one.kept |= !field.spots[one.index].links.into_iter().any(is_open);
            if one.kept {
                next.push(one.index);
            }
        }
        for index in next {
            for link in field.spots[index].links {
                let Ok(at) = found.binary_search_by_key(&(link as usize), |one| one.index) else {
                    continue;
                };
                // All those without open ground beside them were there from the beginning.
                found[at].kept = true;
            }
        }
    }

    /// A place up to `most` metres aside of `middle`, on both axes, that is `radius` away from what
    /// is closest to `spots`, if there is one: goes away from what is closest, and then perhaps
    /// back from what is there.
    fn push(&self, spots: &[u32], radius: f32, middle: Vec2, most: f32) -> Vec2 {
        let most = Vec2::splat(most);
        let mut at = middle;
        for _ in 0..4 {
            let (away, from) = self.from(spots, at);
            if away >= radius || away <= TOUCH {
                break;
            }
            let step = (at - from) * ((radius + 0.5 * TOUCH - away) / away);
            at = (at + step).max(middle - most).min(middle + most);
        }
        at
    }

    /// Whether an agent fits through between a place of a column and the one it is linked to on
    /// a side, if they were moved in their columns: a wall may end between them.
    pub(crate) fn fits(
        &self,
        field: &Field,
        radius: f32,
        [x, z]: [usize; 2],
        from: usize,
        side: usize,
    ) -> bool {
        let to = field.spots[from].links[side] as usize;
        let asides = [self.aside[from], self.aside[to]];
        let part = field.cell / PARTS as f32;
        let place = |[x, z]: [i16; 2]| Vec2::new(f32::from(x), f32::from(z)) * part;
        let way = Vec2::new(SIDES[side].0 as f32, SIDES[side].1 as f32) * field.cell;
        let between = field.middle(x, z) + (place(asides[0]) + way + place(asides[1])) * 0.5;
        let near = [from, to].map(|spot| around(field, spot));
        let near = near.as_flattened();
        // The way may bend around something there.
        let there = self.push(near, radius, between, 0.25 * field.cell);
        self.from(near, there).0 >= radius - TOUCH
    }

    /// How far `at` is from what is closest to one of `spots`.
    pub(crate) fn from(&self, spots: &[u32], at: Vec2) -> (f32, Vec2) {
        let mut best = (f32::MAX, at);
        // Those beside each other mostly know the same.
        let mut last = NONE;
        for &spot in spots.iter().filter(|&&spot| spot != NONE) {
            for shape in [self.nearest[spot as usize], self.opposite[spot as usize]] {
                if shape == NONE || shape == last {
                    continue;
                }
                last = shape;
                let found = closest(self.shapes.get(shape), at);
                if found.0 < best.0 {
                    best = found;
                }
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

    /// The closest of some shapes that is not on the side of a place where the nearest is.
    fn across(&self, spot: usize, at: Vec2, offered: &[std::ops::Range<u32>]) -> u32 {
        let nearest = closest(self.shapes.get(self.nearest[spot]), at).1 - at;
        let mut best = (f32::MAX, NONE);
        for shape in offered.iter().cloned().flatten() {
            let (away, there) = closest(self.shapes.get(shape), at);
            if away < best.0 && (there - at).dot(nearest) <= 0.0 {
                best = (away, shape);
            }
        }
        best.1
    }

    /// Finds what is in the way beside each place from which one cannot step on.
    fn look_beside(
        &mut self,
        field: &Field,
        grid: &Grid,
        reach: f32,
        triangles: &[Triangle],
        blocked: &[&Volume],
        earlier: Option<(Earlier, &Self)>,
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
        let mut offered = Vec::new();
        // By shape that was known earlier: the same one now.
        let mut kept = vec![
            NONE;
            earlier
                .as_ref()
                .map_or(0, |(_, old)| old.shapes.count() as usize)
        ];
        for z in 0..width {
            for x in 0..width {
                if let Some((earlier, old)) = &earlier
                    && !earlier.changed[z * width + x]
                {
                    let from = earlier.start[z * width + x] as usize;
                    for (index, from) in field.column(x, z).zip(from..) {
                        if old.nearest[from] == NONE {
                            continue;
                        }
                        let mut known = |shape: u32| {
                            if shape == NONE {
                                return NONE;
                            }
                            let now = &mut kept[shape as usize];
                            if *now == NONE {
                                *now = self.shapes.add(old.shapes.get(shape));
                            }
                            *now
                        };
                        self.nearest[index] = known(old.nearest[from]);
                        self.opposite[index] = known(old.opposite[from]);
                        self.away[index] = old.away[from];
                    }
                    continue;
                }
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
                    offered.clear();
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
                        seen.shapes.clone()
                    };
                    let edges = end(self, [x, z]);
                    let mut ends_here = !edges.is_empty();
                    offered.push(edges);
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
                        let edges = end(self, [nx, nz]);
                        ends_here |= !edges.is_empty();
                        offered.push(edges);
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
                        offered.push(seen.shapes.clone());
                        let mut found = !seen.shapes.is_empty();
                        for &(volume, shape) in &blocked {
                            if spot.y >= volume.min_y - grid.cell_height
                                && spot.y <= volume.max_y + TOUCH
                                && inside(self.shapes.get(shape), field.middle(nx, nz))
                            {
                                found = true;
                                self.offer(index, at, shape..shape + 1);
                                offered.push(shape..shape + 1);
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
                            offered.push(shape..shape + 1);
                        }
                    }
                    if self.away[index] < reach && self.away[index] > reach - 0.72 * field.cell {
                        self.opposite[index] = self.across(index, at, &offered);
                    }
                }
            }
        }
    }

    /// In rings around all that is in the way, each place gives what is closest to it to those
    /// around it that are further from what they know. Open ground is not looked at.
    fn hand_on(&mut self, field: &Field, reach: f32) {
        let cell = field.cell;
        // Columns as one number each, from which both of theirs are read without a division.
        const ROW: i32 = 1 << 16;
        // By distance, so that a place mostly knows the closest thing when its turn comes.
        let step = 0.25 * cell;
        let ring = |away: f32| (away / step) as usize;
        let mut rings: Vec<Vec<(u32, i32)>> = vec![Vec::new(); ring(reach) + 1];
        for z in 0..field.width {
            for x in 0..field.width {
                for spot in field.column(x, z) {
                    let away = self.away[spot];
                    if away < reach {
                        rings[ring(away)].push((spot as u32, x as i32 + z as i32 * ROW));
                    }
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
                let step = |side: usize| SIDES[side].0 + SIDES[side].1 * ROW;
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
                        let (x, z) = ((there % ROW) as usize, (there / ROW) as usize);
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
    // Each with the box around it. A fine model has many in one column.
    let beside = |face: u32| {
        let all = corners(face);
        let slack = Vec2::splat(TOUCH);
        let (low, high) = (
            all[0].min(all[1]).min(all[2]),
            all[0].max(all[1]).max(all[2]),
        );
        (face, all, low - slack, high + slack)
    };
    let own = field.pieces(x, z).iter().filter(|piece| near(piece));
    let own: Vec<_> = own.map(|piece| beside(piece.face)).collect();
    for &(face, all, ..) in &own {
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
            let (px, pz) = (down(probe.x / cell), down(probe.y / cell));
            if px < 0.0 || pz < 0.0 || px >= field.width as f32 || pz >= field.width as f32 {
                continue;
            }
            let height = field.height(face, middle);
            let is_there = |&(other, ref corners, low, high): &(u32, [Vec2; 3], Vec2, Vec2)| {
                probe.x >= low.x
                    && probe.x <= high.x
                    && probe.y >= low.y
                    && probe.y <= high.y
                    && other != face
                    && (field.height(other, probe) - height).abs() <= grid.max_climb + TOUCH
                    && covers(corners, probe)
            };
            let (px, pz) = (px as usize, pz as usize);
            let goes_on = if (px, pz) == (x, z) {
                own.iter().any(is_there)
            } else {
                let there = field.pieces(px, pz).iter().filter(|piece| near(piece));
                there
                    .map(|piece| beside(piece.face))
                    .any(|other| is_there(&other))
            };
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
