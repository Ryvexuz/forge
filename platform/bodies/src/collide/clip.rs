//! The points where a face of one hull and the face of another that stands on it touch: the part they
//! have in common, seen from above.
//!
//! Everything happens in the plane of the lower face, eight edges at a time. A corner of the common
//! part is a corner of the upper face above the lower one, a corner of the lower below the upper one,
//! or a crossing of two sides. The edges of the upper face, cut off at every side of the lower one
//! (Cyrus and Beck), give the first and the last kind.

use super::axis::{Between, Largest};
use crate::hull::Hull;
use crate::manifold::{Feature, LocalManifold, LocalPoint};
use crate::math::{Vec3, square};
use crate::simd::{Wide, Wide3};
use crate::tuning::{MOST_HULL, POINTS, SPECULATIVE};

/// One half of a feature: an edge of the first or the second hull.
#[inline(always)]
pub fn part(of_second: bool, edge: usize) -> Feature {
    (of_second as u32) << 8 | edge as u32
}

/// `base` has the face, `top` stands on it with `opposite`. `flip` if `base` is the second of the
/// pair. None if nothing is left; otherwise the least gap.
#[inline(always)]
pub fn clipped<W: Wide>(
    base: &Hull,
    top: &Hull,
    between: &Between,
    (face, opposite): (usize, usize),
    flip: bool,
    out: &mut LocalManifold,
) -> Option<f32> {
    let sides = |hull: &Hull, face: usize| hull.around(hull.faces[face]).count();
    let (lower, upper) = (sides(base, face), sides(top, opposite));
    let faces = (face, opposite);
    // Each side of one can add a corner to the other, and a polygon needs one more block than it
    // fills.
    if lower.max(upper) <= 8 {
        clip::<W, 2>(base, top, between, faces, flip, out)
    } else if lower.max(upper) <= 40 && lower + upper <= 48 {
        clip::<W, 6>(base, top, between, faces, flip, out)
    } else {
        clip::<W, { 2 * MOST_HULL.div_ceil(8) }>(base, top, between, faces, flip, out)
    }
}

/// Points above the plane of the lower face, in eights.
pub struct Points<const N: usize> {
    /// `x` and `y` in the plane, and the gap above it.
    x: [[f32; 8]; N],
    y: [[f32; 8]; N],
    gap: [[f32; 8]; N],
    count: usize,
}

impl<const N: usize> Points<N> {
    pub const NONE: Self = Self {
        x: [[0.0; 8]; N],
        y: [[0.0; 8]; N],
        gap: [[0.0; 8]; N],
        count: 0,
    };

    #[inline(always)]
    pub fn push(&mut self, p: Vec3) {
        let (block, lane) = (self.count / 8 % N, self.count % 8);
        self.x[block][lane] = p.x;
        self.y[block][lane] = p.y;
        self.gap[block][lane] = p.z;
        self.count += 1;
    }

    #[inline(always)]
    fn get(&self, i: usize) -> Vec3 {
        let (block, lane) = (i / 8 % N, i % 8);
        Vec3::new(
            self.x[block][lane],
            self.y[block][lane],
            self.gap[block][lane],
        )
    }

    /// Eight of them from the `i`th on.
    #[inline(always)]
    fn eight<W: Wide>(&self, i: usize) -> Wide3<W> {
        let at = |all: &[[f32; 8]; N]| {
            let some = all.as_flattened()[i..].first_chunk();
            W::from_array(*some.unwrap_or(&[0.0; 8]))
        };
        Wide3::new(at(&self.x), at(&self.y), at(&self.gap))
    }
}

/// A face seen from above the plane.
struct Polygon<const N: usize> {
    /// Its corners, and the first of them again.
    corners: Points<N>,
    /// The edge that starts at each of them.
    edges: [[u8; 8]; N],
    count: usize,
}

impl<const N: usize> Polygon<N> {
    const NONE: Self = Self {
        corners: Points::NONE,
        edges: [[0; 8]; N],
        count: 0,
    };

    /// `rows` and `at` put a corner above the plane.
    #[inline(always)]
    fn fill(&mut self, hull: &Hull, face: usize, rows: &[Vec3; 3], at: Vec3) {
        let first = hull.faces[face];
        let mut edge = first;
        loop {
            let half = hull.edges[edge as usize];
            let p = hull.corners[half.from as usize];
            self.edges[self.count / 8 % N][self.count % 8] = edge;
            self.count += 1;
            self.corners
                .push(Vec3::new(rows[0].dot(p), rows[1].dot(p), rows[2].dot(p)) + at);
            edge = half.next;
            if edge == first || self.count == 8 * (N - 1) {
                break;
            }
        }
        self.corners.push(self.corners.get(0));
    }

    #[inline(always)]
    fn edge(&self, i: usize) -> usize {
        self.edges[i / 8 % N][i % 8] as usize
    }

    #[inline(always)]
    fn before(&self, i: usize) -> usize {
        self.edge(if i == 0 { self.count - 1 } else { i - 1 })
    }

    /// Where eight edges start and end, and which of the lanes have one.
    #[inline(always)]
    fn sides<W: Wide>(&self, block: usize) -> (Wide3<W>, Wide3<W>, u32) {
        let first = 8 * block;
        let some = 0xff >> (8 - (self.count - first).min(8));
        (
            self.corners.eight(first),
            self.corners.eight(first + 1),
            some,
        )
    }

    /// Whether `p` lies within all sides, seen from above, where the corners of an upper face go
    /// around with the clock.
    #[inline(always)]
    fn covers<W: Wide>(&self, p: Vec3) -> bool {
        let (x, y) = (W::all(p.x), W::all(p.y));
        for block in 0..self.count.div_ceil(8) {
            let (from, to, some) = self.sides::<W>(block);
            let along = to - from;
            let out = along.x.mul(y.sub(from.y)).sub(along.y.mul(x.sub(from.x)));
            if W::zero().at_most(out).bits() & some != 0 {
                return false;
            }
        }
        true
    }
}

/// What the common part of both faces has for corners, and their features.
struct Common<const N: usize> {
    points: Points<N>,
    names: [[Feature; 8]; N],
    flip: bool,
}

impl<const N: usize> Common<N> {
    #[inline(always)]
    fn push(&mut self, p: Vec3, into: Feature, away: Feature) {
        // The same edges must give the same feature whichever hull has the face, and seen from the
        // other one the polygon runs the other way around.
        let (first, second) = if self.flip {
            (away, into)
        } else {
            (into, away)
        };
        let i = self.points.count;
        self.names[i / 8 % N][i % 8] = 1 << 31 | first << 16 | second;
        self.points.push(p);
    }
}

#[inline(always)]
fn clip<W: Wide, const N: usize>(
    base: &Hull,
    top: &Hull,
    between: &Between,
    (face, opposite): (usize, usize),
    flip: bool,
    out: &mut LocalManifold,
) -> Option<f32> {
    let plane = base.planes[face];
    let (x, y) = square(plane.normal);
    let rows = [x, y, plane.normal];
    let below = Vec3::Z * -plane.offset;
    let mut lower = Polygon::<N>::NONE;
    lower.fill(base, face, &rows, below);
    let at = Vec3::new(
        x.dot(between.at),
        y.dot(between.at),
        plane.normal.dot(between.at),
    );
    let back = [
        between.back.mul_vec3(x),
        between.back.mul_vec3(y),
        between.back.mul_vec3(plane.normal),
    ];
    let mut upper = Polygon::<N>::NONE;
    upper.fill(top, opposite, &back, at + below);

    let mut found = Common::<N> {
        points: Points::NONE,
        names: [[0; 8]; N],
        flip,
    };
    let (none, one) = (W::zero(), W::all(1.0));
    for block in 0..upper.count.div_ceil(8) {
        let (from, to, some) = upper.sides::<W>(block);
        // The part of each edge that is above the face, and the side at which it starts and ends if
        // that is not a corner.
        let (mut start, mut end) = (none, one);
        let (mut into, mut away) = (W::all(-1.0), W::all(-1.0));
        for side in 0..lower.count {
            let (p, q) = (lower.corners.get(side), lower.corners.get(side + 1));
            // Not of length one, which only the ratio of two of them would not notice.
            let (nx, ny) = (W::all(q.y - p.y), W::all(p.x - q.x));
            let offset = W::all((q.y - p.y) * p.x + (p.x - q.x) * p.y);
            let out_from = nx.mul(from.x).add(ny.mul(from.y)).sub(offset);
            let out_to = nx.mul(to.x).add(ny.mul(to.y)).sub(offset);
            let (starts_out, ends_out) = (none.less(out_from), none.less(out_to));
            if starts_out.or(ends_out).bits() == 0 {
                continue;
            }
            let t = out_from.div(out_from.sub(out_to));
            let name = W::all(side as f32);
            let enters = starts_out.and(start.at_most(t));
            start = enters.pick(t, start);
            into = enters.pick(name, into);
            let leaves = ends_out.and(t.at_most(end));
            end = leaves.pick(t, end);
            away = leaves.pick(name, away);
            // Nothing of it is above the face.
            end = starts_out.and(ends_out).pick(W::all(-1.0), end);
        }
        let mut left = start.at_most(end).bits() & some;
        if left == 0 {
            continue;
        }
        let way = to - from;
        let (first, last) = (from + way * start, from + way * end);
        let (first, last) = (each(first), each(last));
        let (into, away) = (into.to_array(), away.to_array());
        while left != 0 {
            let lane = left.trailing_zeros() as usize;
            left &= left - 1;
            let i = 8 * block + lane;
            let this = part(!flip, upper.edge(i));
            let before = if into[lane] < 0.0 {
                part(!flip, upper.before(i))
            } else {
                part(flip, lower.edge(into[lane] as usize))
            };
            found.push(one_of(&first, lane), before, this);
            if away[lane] >= 0.0 {
                let after = part(flip, lower.edge(away[lane] as usize));
                found.push(one_of(&last, lane), this, after);
            }
        }
    }

    // Corners of the lower face, where the plane of the upper one is above them.
    let normal = top.planes[opposite].normal;
    let slope = Vec3::new(
        back[0].dot(normal),
        back[1].dot(normal),
        back[2].dot(normal),
    );
    let origin = upper.corners.get(0);
    let (mut low, mut high) = (origin.z, origin.z);
    for i in 1..upper.count {
        let gap = upper.corners.get(i).z;
        (low, high) = (low.min(gap), high.max(gap));
    }
    for i in 0..lower.count {
        let p = lower.corners.get(i);
        if upper.covers::<W>(p) {
            // Never beyond its corners, however steep it is.
            let up = (slope.x * (origin.x - p.x) + slope.y * (origin.y - p.y)) / slope.z;
            let gap = (origin.z + up).max(low).min(high);
            let (into, away) = (lower.edge(i), lower.before(i));
            found.push(Vec3::new(p.x, p.y, gap), part(flip, into), part(flip, away));
        }
    }

    let mut least = f32::MAX;
    for i in 0..found.points.count {
        least = least.min(found.points.get(i).z);
    }
    if least >= SPECULATIVE {
        return None;
    }
    let (chosen, count) = if found.points.count > POINTS {
        most_useful::<W, N>(&found.points)
    } else {
        ([0, 1, 2, 3], found.points.count)
    };
    out.normal = plane.normal;
    out.count = count;
    for (point, i) in out.points.iter_mut().zip(chosen).take(count) {
        let p = found.points.get(i);
        *point = LocalPoint {
            at: x * p.x + y * p.y + plane.normal * (plane.offset + 0.5 * p.z),
            gap: p.z,
            feature: found.names[i / 8 % N][i % 8],
        };
    }
    Some(least)
}

#[inline(always)]
fn each<W: Wide>(v: Wide3<W>) -> [[f32; 8]; 3] {
    [v.x.to_array(), v.y.to_array(), v.z.to_array()]
}

#[inline(always)]
fn one_of(rows: &[[f32; 8]; 3], lane: usize) -> Vec3 {
    Vec3::new(rows[0][lane], rows[1][lane], rows[2][lane])
}

/// Eight points to choose from.
#[derive(Clone, Copy)]
struct Lanes<W> {
    x: W,
    y: W,
    gap: W,
    place: W,
    /// Which lanes have a point at all, and one that is near.
    any: W,
    near: W,
}

impl<W: Wide> Lanes<W> {
    #[inline(always)]
    fn new<const N: usize>(all: &Points<N>, block: usize) -> Self {
        let at = all.eight::<W>(8 * block);
        let place = W::from_array([0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        let place = place.add(W::all(8.0 * block as f32));
        let any = place.less(W::all(all.count as f32));
        Self {
            x: at.x,
            y: at.y,
            gap: at.z,
            place,
            any,
            near: any.and(at.z.at_most(W::all(SPECULATIVE))),
        }
    }

    /// Twice the area of the triangle over the side from `p` to `q`, below zero on its right.
    #[inline(always)]
    fn area(&self, p: Vec3, q: Vec3) -> W {
        let (x, y) = (W::all(q.x - p.x), W::all(q.y - p.y));
        x.mul(self.y.sub(W::all(p.y)))
            .sub(y.mul(self.x.sub(W::all(p.x))))
    }
}

/// Up to [`POINTS`] that hold best: one that is deep and far out, the one farthest from it, the one
/// that makes the largest triangle with them, and the one that adds most to that. Those that are
/// still high above the face are taken only if no other is of use.
#[inline(always)]
pub fn most_useful<W: Wide, const N: usize>(all: &Points<N>) -> ([usize; POINTS], usize) {
    let never = W::all(f32::NEG_INFINITY);
    let mut ends = [never; 4];
    for block in 0..all.count.div_ceil(8).min(N) {
        let l = Lanes::<W>::new(all, block);
        for (end, v) in ends.iter_mut().zip([l.x, l.x.neg(), l.y, l.y.neg()]) {
            *end = end.max(l.any.pick(v, never));
        }
    }
    let wide = ends[0].most() + ends[1].most();
    let long = ends[2].most() + ends[3].most();
    // Squares of lengths, and areas. Closer together they would be of no use.
    let least = (SPECULATIVE * SPECULATIVE).min(0.0025 * (wide * wide + long * long));

    let mut chosen = [0; POINTS];
    let (mut a, mut b, mut c) = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
    for round in 0..POINTS {
        let mut found = false;
        for only_near in [true, false] {
            let mut best = Largest::<W>::new();
            for block in 0..all.count.div_ceil(8).min(N) {
                let l = Lanes::<W>::new(all, block);
                let score = match round {
                    0 => l.x.sub(l.gap),
                    1 => {
                        let (dx, dy) = (l.x.sub(W::all(a.x)), l.y.sub(W::all(a.y)));
                        let square = dx.mul(dx).add(dy.mul(dy));
                        let deep = l.gap.min(W::zero());
                        let score = square.add(W::all(4.0).mul(deep.mul(deep)));
                        // Not the first one again.
                        W::zero().less(square).pick(score, never)
                    }
                    2 => l.area(a, b).abs(),
                    // How much lies outside of each side of the triangle.
                    _ => l.area(b, a).max(l.area(c, b)).max(l.area(a, c)),
                };
                // Those that are about as good must not take turns, so a later one has to be better
                // by a hundredth for each place.
                let score = score.sub(score.abs().mul(l.place).mul(W::all(0.01)));
                let of = if only_near { l.near } else { l.any };
                best.add(block, of.pick(score, never));
            }
            let (which, score) = best.end();
            if score > if round == 0 { f32::NEG_INFINITY } else { least } {
                (chosen[round], found) = (which, true);
                break;
            }
        }
        if !found {
            return (chosen, round);
        }
        let p = all.get(chosen[round]);
        match round {
            0 => a = p,
            1 => b = p,
            _ => {
                let turn = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
                (b, c) = if turn < 0.0 { (p, b) } else { (b, p) };
            }
        }
    }
    (chosen, POINTS)
}
