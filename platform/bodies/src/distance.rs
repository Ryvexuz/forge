//! How far two convex shapes are apart, and where they are closest.
//!
//! The method is GJK, set up like Box3D's `distance.c` (MIT, © Erin Catto): it starts from what the last
//! step ended with, and what lies around the points of a shape (its radius) is taken off at the end.
//! Unlike there everything but the search for corners is done with `f64`, which costs next to nothing
//! and gives right answers for slivers, for shapes that nearly touch and for a pebble on a floor of a
//! kilometre. Which part of the four, three or two corners is closest is found as in Ericson,
//! "Real-Time Collision Detection", 5.1.

use foundation::mat::DMat3;
use foundation::quat::DQuat;
use foundation::vec::DVec3;

use crate::cast::ray_planes;
use crate::hull::{Hull, Large};
use crate::math::{Pose, Quat, Vec3};
use crate::shape::Shape;
use crate::simd::{Wide, on_widest};

/// A pose for exact work.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub at: DVec3,
    pub turn: DMat3,
}

pub(crate) fn exact(turn: Quat) -> DQuat {
    let wide = f64::from;
    DQuat::new(wide(turn.w), wide(turn.x), wide(turn.y), wide(turn.z))
}

impl From<&Pose> for Place {
    fn from(pose: &Pose) -> Self {
        Self {
            at: pose.at.into(),
            turn: exact(pose.turn).to_mat3(),
        }
    }
}

impl Place {
    #[inline]
    pub fn point(&self, p: DVec3) -> DVec3 {
        self.turn.mul_vec3(p) + self.at
    }

    #[inline]
    pub fn point_in(&self, p: DVec3) -> DVec3 {
        self.way_in(p - self.at)
    }

    #[inline]
    pub fn way(&self, v: DVec3) -> DVec3 {
        self.turn.mul_vec3(v)
    }

    #[inline]
    pub fn way_in(&self, v: DVec3) -> DVec3 {
        let [x, y, z] = self.turn.cols;
        DVec3::new(x.dot(v), y.dot(v), z.dot(v))
    }

    /// `other` seen from inside this one.
    #[inline]
    pub fn seen(&self, other: &Self) -> Self {
        Self {
            at: self.way_in(other.at - self.at),
            turn: DMat3 {
                cols: other.turn.cols.map(|c| self.way_in(c)),
            },
        }
    }
}

/// The points that a convex shape is stretched between, and how far around them it goes.
#[derive(Debug, Clone, Copy)]
pub struct Cloud<'a> {
    points: Points<'a>,
    pub radius: f32,
}

#[derive(Debug, Clone, Copy)]
enum Points<'a> {
    Few([Vec3; 3], usize),
    Hull(&'a Hull),
    Large(&'a Large),
}

impl<'a> Cloud<'a> {
    pub fn ball(centre: Vec3, radius: f32) -> Self {
        Self {
            points: Points::Few([centre; 3], 1),
            radius,
        }
    }

    pub fn line(a: Vec3, b: Vec3, radius: f32) -> Self {
        Self {
            points: Points::Few([a, b, b], 2),
            radius,
        }
    }

    pub fn triangle(corners: [Vec3; 3]) -> Self {
        Self {
            points: Points::Few(corners, 3),
            radius: 0.0,
        }
    }

    pub fn hull(hull: &'a Hull) -> Self {
        Self {
            points: Points::Hull(hull),
            radius: 0.0,
        }
    }

    pub fn large(hull: &'a Large) -> Self {
        Self {
            points: Points::Large(hull),
            radius: 0.0,
        }
    }

    /// `None` for a surface: its triangles are clouds, one by one.
    pub fn of(shape: &'a Shape) -> Option<Self> {
        match shape {
            Shape::Sphere(s) => Some(Self::ball(s.centre, s.radius)),
            Shape::Capsule(c) => Some(Self::line(c.a, c.b, c.radius)),
            Shape::Hull(h) => Some(Self::hull(h)),
            Shape::Large(h) => Some(Self::large(h)),
            Shape::Round(r) => Some(Self::hull(&r.hull)),
            Shape::Mesh { .. } | Shape::Height(_) => None,
        }
    }

    pub(crate) fn count(&self) -> usize {
        match &self.points {
            Points::Few(_, count) => *count,
            Points::Hull(hull) => hull.corners.len(),
            Points::Large(hull) => hull.corners.len(),
        }
    }

    #[inline(always)]
    pub(crate) fn point(&self, i: u16) -> DVec3 {
        match &self.points {
            Points::Few(few, _) => few[usize::from(i)].into(),
            Points::Hull(hull) => hull.corners[usize::from(i)].into(),
            Points::Large(hull) => hull.corners[usize::from(i)].into(),
        }
    }

    /// Where a line comes into it from outside, and out of which face. Nothing with less than three
    /// corners has one.
    pub(crate) fn enters(&self, from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
        match &self.points {
            Points::Hull(hull) => ray_planes(&hull.planes, from, way),
            Points::Large(hull) => ray_planes(&hull.planes, from, way),
            Points::Few([a, b, c], 3) => {
                let [a, b, c] = [a, b, c].map(|&p| DVec3::from(p));
                let up = (b - a).cross(c - a);
                let up = up * (1.0 / up.length());
                let speed = way.dot(up);
                if speed >= 0.0 {
                    return None;
                }
                let part = (a - from).dot(up) / speed;
                let p = from + way * part;
                let inside = |a: DVec3, b: DVec3| (b - a).cross(p - a).dot(up) >= 0.0;
                (inside(a, b) && inside(b, c) && inside(c, a)).then_some((part, up))
            }
            Points::Few(..) => None,
        }
    }

    /// Which of its points is farthest along `way`, the first of them if several are.
    #[inline(always)]
    pub(crate) fn farthest<W: Wide>(&self, way: DVec3) -> u16 {
        match &self.points {
            Points::Few(_, 1) => 0,
            Points::Few(few, count) => {
                let first = DVec3::from(few[0]);
                let (mut best, mut most) = (0, 0.0);
                for (i, p) in few[..*count].iter().enumerate().skip(1) {
                    let along = (DVec3::from(*p) - first).dot(way);
                    if along > most {
                        (best, most) = (i as u16, along);
                    }
                }
                best
            }
            Points::Hull(hull) if hull.cube.is_some() => {
                // The numbers of its corners say where they are.
                u16::from(way.x > 0.0) | u16::from(way.y > 0.0) << 1 | u16::from(way.z > 0.0) << 2
            }
            Points::Hull(hull) => farthest_corner::<W>(hull, way),
            Points::Large(hull) => hull.farthest(way) as u16,
        }
    }
}

#[inline(always)]
fn farthest_corner<W: Wide>(hull: &Hull, way: DVec3) -> u16 {
    let way = Vec3::from(way);
    let first = hull.corners[0];
    // Seen from the first corner, which keeps more digits if the hull is far from its zero.
    let [fx, fy, fz] = [first.x, first.y, first.z].map(W::all);
    let [x, y, z] = [way.x, way.y, way.z].map(W::all);
    let (mut most, mut block) = (W::all(f32::NEG_INFINITY), W::zero());
    for (i, corners) in hull.wide_corners.iter().enumerate() {
        let [cx, cy, cz] = corners.map(W::from_array);
        let along = cx.sub(fx).mul(x);
        let along = along.add(cy.sub(fy).mul(y)).add(cz.sub(fz).mul(z));
        let more = most.less(along);
        most = more.pick(along, most);
        block = more.pick(W::all(i as f32), block);
    }
    // Of those that are equally far the one with the lowest number.
    let mut lanes = W::all(most.most()).at_most(most).bits();
    let block = block.to_array();
    let mut best = usize::MAX;
    while lanes != 0 {
        let lane = lanes.trailing_zeros() as usize;
        best = best.min(block[lane] as usize * 8 + lane);
        lanes &= lanes - 1;
    }
    // The last block is filled up with the last corner.
    best.min(hull.corners.len() - 1) as u16
}

/// The corners that the closest points lay between, which makes the next search quicker.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Ends {
    pub(crate) count: u8,
    pub(crate) a: [u16; 4],
    pub(crate) b: [u16; 4],
}

/// Two shapes as seen from the first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Apart {
    /// Between the two surfaces. Negative if they overlap, by no more than their radii: how deep two
    /// hulls are in each other is for `collide` to say.
    pub gap: f32,
    /// Of length one, from the first to the second; zero if they overlap by more than their radii.
    pub normal: Vec3,
    /// The closest points of both surfaces.
    pub a: Vec3,
    pub b: Vec3,
}

/// How far `b`, which stands at `b_in_a`, is from `a`. `ends` makes it quicker if it comes from the
/// same two a moment ago.
pub fn distance(a: &Cloud, b: &Cloud, b_in_a: &Pose, ends: &mut Ends) -> Apart {
    Apart::of(&cores(a, b, &b_in_a.into(), ends, f64::INFINITY), a, b)
}

impl Apart {
    pub(crate) fn of(cores: &Cores, a: &Cloud, b: &Cloud) -> Self {
        let (ra, rb) = (f64::from(a.radius), f64::from(b.radius));
        Self {
            gap: (cores.gap - ra - rb) as f32,
            normal: cores.normal.into(),
            a: (cores.a + cores.normal * ra).into(),
            b: (cores.b - cores.normal * rb).into(),
        }
    }
}

/// [`Apart`] for the points alone, without what is around them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cores {
    /// Zero if they overlap.
    pub gap: f64,
    pub normal: DVec3,
    pub a: DVec3,
    pub b: DVec3,
}

on_widest! {
    /// Where the points of the two are closest. May stop once it is sure that they are farther apart
    /// than `most`; `gap` is then more than that and otherwise means nothing.
    pub(crate) fn cores(a: &Cloud<'_>, b: &Cloud<'_>, b_in_a: &Place, ends: &mut Ends, most: f64) -> Cores = cores_wide;
}

/// A point of one shape as seen from a point of the other.
#[derive(Clone, Copy)]
pub(crate) struct Corner {
    /// From the first to the second.
    pub w: DVec3,
    pub ia: u16,
    pub ib: u16,
}

impl Corner {
    /// No closure in the kernel: the compiler would not put one into the function for wide registers.
    #[inline(always)]
    pub fn of((a, b, b_in_a): (&Cloud, &Cloud, &Place), ia: u16, ib: u16) -> Self {
        let w = b_in_a.point(b.point(ib)) - a.point(ia);
        Self { w, ia, ib }
    }
}

#[derive(Clone, Copy)]
struct Simplex {
    corners: [Corner; 4],
    count: usize,
}

const MOST_ROUNDS: usize = 48;

#[inline(always)]
pub(crate) fn cores_wide<W: Wide>(
    a: &Cloud<'_>,
    b: &Cloud<'_>,
    b_in_a: &Place,
    known: &mut Ends,
    most: f64,
) -> Cores {
    let shapes = (a, b, b_in_a);
    let mut now = Simplex {
        corners: [Corner::of(shapes, 0, 0); 4],
        count: 1,
    };
    let Ends {
        count,
        a: ia,
        b: ib,
    } = *known;
    if (1..=4).contains(&count) {
        // It may come from other shapes. Any corners there are will do to begin with.
        let count = usize::from(count);
        let there = |i: u16, of: &Cloud| usize::from(i) < of.count();
        if (0..count).all(|i| there(ia[i], a) && there(ib[i], b)) {
            for i in 0..count {
                now.corners[i] = Corner::of(shapes, ia[i], ib[i]);
            }
            now.count = count;
        }
    }

    let mut last = now;
    // How much of the closest point each corner is, all of them times the same number.
    let mut parts;
    let mut nearest = f64::INFINITY;
    let mut size = 0.0f64;
    let (mut fresh, mut rounds) = (0, 0);
    let mut overlap = false;
    loop {
        for corner in &now.corners[fresh..now.count] {
            size = size.max(corner.w.dot(corner.w));
        }
        let inside;
        (parts, inside) = now.reduce();
        let v = now.nearest();
        let square = v.dot(v);
        if square >= nearest {
            // As good as it gets with these numbers.
            now = last;
            parts = now.reduce().0;
            break;
        }
        nearest = square;
        if inside || square <= 1e-22 * size {
            overlap = true;
            break;
        }
        rounds += 1;
        if rounds > MOST_ROUNDS {
            break;
        }
        let ends = (a.farthest::<W>(v), b.farthest::<W>(b_in_a.way_in(-v)));
        let next = Corner::of(shapes, ends.0, ends.1);
        // Nothing of the two is closer than this, along `v`.
        let bound = next.w.dot(v);
        if square - bound <= 1e-10 * square {
            break;
        }
        if bound > 0.0 && bound * bound > most * most * square {
            break;
        }
        let known = now.corners[..now.count].iter();
        if known.clone().any(|c| (c.ia, c.ib) == (next.ia, next.ib)) {
            break;
        }
        last = now;
        now.corners[now.count] = next;
        fresh = now.count;
        now.count += 1;
    }

    let mut kept = ([0; 4], [0; 4]);
    for (i, c) in now.corners[..now.count].iter().enumerate() {
        (kept.0[i], kept.1[i]) = (c.ia, c.ib);
    }
    *known = Ends {
        count: now.count as u8,
        a: kept.0,
        b: kept.1,
    };
    let (mut pa, mut pb, mut all) = (DVec3::ZERO, DVec3::ZERO, 0.0);
    for (c, part) in now.corners[..now.count].iter().zip(parts) {
        pa += a.point(c.ia) * part;
        pb += b.point(c.ib) * part;
        all += part;
    }
    let (pa, pb) = (pa * (1.0 / all), b_in_a.point(pb * (1.0 / all)));
    if overlap {
        let middle = (pa + pb) * 0.5;
        return Cores {
            gap: 0.0,
            normal: DVec3::ZERO,
            a: middle,
            b: middle,
        };
    }
    let v = now.exactly();
    let gap = v.length();
    Cores {
        gap,
        normal: v * (1.0 / gap),
        a: pa,
        b: pb,
    }
}

impl Simplex {
    /// The point closest to zero, after [`Simplex::reduce`]: square to the line or the face that it is
    /// on, not put together from its parts. What those are off by would turn the normal if the shapes
    /// nearly touch.
    #[inline(always)]
    fn nearest(&self) -> DVec3 {
        let [a, b, c, _] = self.corners.map(|c| c.w);
        match self.count {
            1 => a,
            2 => {
                let along = b - a;
                a - along * (a.dot(along) / along.dot(along))
            }
            3 => {
                let (ab, ac) = (b - a, c - a);
                let normal = ab.cross(ac);
                let size = normal.dot(normal);
                if size > 1e-20 * ab.length_sq() * ac.length_sq() {
                    normal * (a.dot(normal) / size)
                } else {
                    let [p, q, r] = on_triangle(a, b, c);
                    (a * p + b * q + c * r) * (1.0 / (p + q + r))
                }
            }
            // Zero is inside.
            _ => DVec3::ZERO,
        }
    }

    /// [`Simplex::nearest`] without what is lost where a line begins far away.
    #[inline(always)]
    fn exactly(&self) -> DVec3 {
        let v = self.nearest();
        if self.count != 2 {
            return v;
        }
        let along = self.corners[1].w - self.corners[0].w;
        v - along * (v.dot(along) / along.dot(along))
    }

    /// Keeps the corners that the point closest to zero lies between, and says how much of it each is,
    /// all times the same number, and whether zero is inside of four.
    #[inline(always)]
    fn reduce(&mut self) -> ([f64; 4], bool) {
        let [a, b, c, d] = self.corners.map(|c| c.w);
        let (all, inside) = match self.count {
            1 => return ([1.0, 0.0, 0.0, 0.0], false),
            2 => {
                let [p, q] = on_line(a, b);
                ([p, q, 0.0, 0.0], false)
            }
            3 => {
                let [p, q, r] = on_triangle(a, b, c);
                ([p, q, r, 0.0], false)
            }
            _ => in_four([a, b, c, d]),
        };
        let (mut parts, mut count) = ([0.0; 4], 0);
        for (i, part) in all.into_iter().enumerate().take(self.count) {
            if part > 0.0 {
                self.corners[count] = self.corners[i];
                parts[count] = part;
                count += 1;
            }
        }
        self.count = count;
        (parts, inside)
    }
}

/// How much of `a` and `b` the point between them is that is closest to zero, both times the same number.
#[inline(always)]
fn on_line(a: DVec3, b: DVec3) -> [f64; 2] {
    let along = b - a;
    let (t, all) = (-a.dot(along), along.dot(along));
    if t <= 0.0 {
        [1.0, 0.0]
    } else if t >= all {
        [0.0, 1.0]
    } else {
        [all - t, t]
    }
}

/// The same for three.
#[inline(always)]
pub(crate) fn on_triangle(a: DVec3, b: DVec3, c: DVec3) -> [f64; 3] {
    let (ab, ac) = (b - a, c - a);
    let (ab_a, ac_a) = (-ab.dot(a), -ac.dot(a));
    if ab_a <= 0.0 && ac_a <= 0.0 {
        return [1.0, 0.0, 0.0];
    }
    let (ab_b, ac_b) = (-ab.dot(b), -ac.dot(b));
    if ab_b >= 0.0 && ac_b <= ab_b {
        return [0.0, 1.0, 0.0];
    }
    let on_c = ab_a * ac_b - ab_b * ac_a;
    if on_c <= 0.0 && ab_a >= 0.0 && ab_b <= 0.0 {
        return [-ab_b, ab_a, 0.0];
    }
    let (ab_c, ac_c) = (-ab.dot(c), -ac.dot(c));
    if ac_c >= 0.0 && ab_c <= ac_c {
        return [0.0, 0.0, 1.0];
    }
    let on_b = ab_c * ac_a - ab_a * ac_c;
    if on_b <= 0.0 && ac_a >= 0.0 && ac_c <= 0.0 {
        return [-ac_c, 0.0, ac_a];
    }
    let on_a = ab_b * ac_c - ab_c * ac_b;
    let (from_b, from_c) = (ac_b - ab_b, ab_c - ac_c);
    if on_a <= 0.0 && from_b >= 0.0 && from_c >= 0.0 {
        return [0.0, from_c, from_b];
    }
    [on_a, on_b, on_c]
}

/// The same for four, and whether zero is inside of them.
#[inline(always)]
fn in_four(w: [DVec3; 4]) -> ([f64; 4], bool) {
    const FACES: [[usize; 4]; 4] = [[1, 2, 3, 0], [0, 2, 3, 1], [0, 1, 3, 2], [0, 1, 2, 3]];
    let mut best = ([0.0; 4], f64::INFINITY);
    let mut volumes = [0.0; 4];
    for [i, j, k, other] in FACES {
        let (a, b, c) = (w[i], w[j], w[k]);
        let normal = (b - a).cross(c - a);
        let (zero, height) = (-a.dot(normal), (w[other] - a).dot(normal));
        volumes[other] = zero / height;
        // If the four are flat, no side of a face can be trusted, so all of them are looked at.
        let size = normal.dot(normal) * (w[other] - a).length_sq();
        let flat = height * height <= 1e-20 * size;
        if !flat && zero * height > 0.0 {
            continue;
        }
        let part = on_triangle(a, b, c);
        let v = a * part[0] + b * part[1] + c * part[2];
        let all = part[0] + part[1] + part[2];
        let square = v.dot(v) / (all * all);
        if square < best.1 {
            let mut parts = [0.0; 4];
            (parts[i], parts[j], parts[k]) = (part[0], part[1], part[2]);
            best = (parts, square);
        }
    }
    if best.1 < f64::INFINITY {
        (best.0, false)
    } else {
        (volumes, true)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::math::{Aabb, unit};
    use crate::simd::Plain;
    use crate::tree::tests::Dice;

    pub fn turn(dice: &mut Dice) -> Quat {
        let v = dice.vec(1.0);
        unit(Quat::new(dice.range(0.01, 1.0), v.x, v.y, v.z))
    }

    /// Something with these corners and nothing else that a hull has: enough for whoever asks only for
    /// corners.
    pub fn corners_only(corners: Vec<Vec3>) -> Hull {
        let wide = corners.chunks(8).map(|chunk| {
            let of = |i: usize| chunk[i.min(chunk.len() - 1)].to_array();
            std::array::from_fn(|axis| std::array::from_fn(|i| of(i)[axis]))
        });
        Hull {
            wide_corners: wide.collect(),
            bounds: Aabb::from_points(&corners),
            corners,
            cube: None,
            ..Hull::cube(Vec3::splat(1.0)).expect("a box")
        }
    }

    fn points(cloud: &Cloud, place: &Place) -> Vec<DVec3> {
        let all = 0..cloud.count();
        all.map(|i| place.point(cloud.point(i as u16))).collect()
    }

    /// The largest gap along any axis that could part two sets of points: every plane through three
    /// points, every pair of edges, and for flat ones and lines what is square to those. If it is not
    /// above zero they overlap; otherwise the distance is at least that.
    fn parted(a: &[DVec3], b: &[DVec3]) -> f64 {
        let edges = |p: &[DVec3]| -> Vec<DVec3> {
            let mut all = Vec::new();
            for i in 0..p.len() {
                for j in 0..i {
                    all.push(p[i] - p[j]);
                }
            }
            all
        };
        let (of_a, of_b) = (edges(a), edges(b));
        let mut axes: Vec<DVec3> = Vec::new();
        let all: Vec<_> = of_a.iter().chain(&of_b).copied().collect();
        for (i, x) in all.iter().enumerate() {
            for y in &all[..i] {
                let n = x.cross(*y);
                axes.push(n);
                axes.push(n.cross(*x));
                axes.push(n.cross(*y));
            }
            axes.push(*x);
            let between = a[0] - b[0];
            axes.push(x.cross(between).cross(*x));
            axes.push(between);
        }
        let mut best = f64::NEG_INFINITY;
        for axis in axes {
            let length = axis.length();
            if length < 1e-12 {
                continue;
            }
            let n = axis * (1.0 / length);
            let span = |p: &[DVec3]| {
                p.iter().fold((f64::MAX, f64::MIN), |(l, h), p| {
                    (l.min(p.dot(n)), h.max(p.dot(n)))
                })
            };
            let (a, b) = (span(a), span(b));
            best = best.max(b.0 - a.1).max(a.0 - b.1);
        }
        best
    }

    /// How far two sets of points are apart by looking at each triangle with each point and each edge
    /// with each edge.
    fn slow(a: &[DVec3], b: &[DVec3]) -> f64 {
        let mut best = f64::INFINITY;
        for (a, b) in [(a, b), (b, a)] {
            for &p in a {
                for i in 0..b.len() {
                    for j in 0..=i {
                        for k in 0..=j {
                            let [x, y, z] = [i, j, k].map(|i| b[i] - p);
                            let part = if i == k {
                                [1.0, 0.0, 0.0]
                            } else if i == j || j == k {
                                let [s, t] = on_line(x, z);
                                [s, 0.0, t]
                            } else {
                                on_triangle(x, y, z)
                            };
                            let v = x * part[0] + y * part[1] + z * part[2];
                            best = best.min(v.length() / part.iter().sum::<f64>());
                        }
                    }
                }
            }
        }
        // Edge to edge: back and forth between the two lines until nothing changes.
        for i in 0..a.len() {
            for j in 0..i {
                for k in 0..b.len() {
                    for l in 0..k {
                        best = best.min(between_edges([a[i], a[j]], [b[k], b[l]]));
                    }
                }
            }
        }
        best
    }

    fn between_edges([p, p2]: [DVec3; 2], [q, q2]: [DVec3; 2]) -> f64 {
        let (d, e, r) = (p2 - p, q2 - q, p - q);
        let (dd, ee, de) = (d.dot(d), e.dot(e), d.dot(e));
        let below = dd * ee - de * de;
        if below <= 1e-14 * dd * ee {
            return f64::INFINITY; // Side by side: an end of one of them is as close.
        }
        let s = (de * e.dot(r) - ee * d.dot(r)) / below;
        let t = (dd * e.dot(r) - de * d.dot(r)) / below;
        if (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t) {
            (r + d * s - e * t).length()
        } else {
            f64::INFINITY
        }
    }

    fn cloud<'a>(dice: &mut Dice, hull: &'a mut Hull, cube: &'a Hull, size: f32) -> Cloud<'a> {
        match dice.below(5) {
            0 => Cloud::ball(dice.vec(size), 0.0),
            1 => Cloud::line(dice.vec(size), dice.vec(size), 0.0),
            2 => Cloud::triangle([dice.vec(size), dice.vec(size), dice.vec(size)]),
            3 => Cloud::hull(cube),
            _ => {
                let count = 4 + dice.below(8);
                // Some are flat, some are needles, some have many corners in the same place.
                let shape = Vec3::new(1.0, [1.0, 1e-3][dice.below(2)], [1.0, 0.0][dice.below(2)]);
                let mut corners: Vec<_> = (0..count).map(|_| dice.vec(size) * shape).collect();
                if dice.below(4) == 0 {
                    corners[1] = corners[0];
                }
                *hull = corners_only(corners);
                Cloud::hull(hull)
            }
        }
    }

    /// Every kind of shape against every other, near and far, of like and of very unlike size.
    #[test]
    fn agrees_with_brute_force() {
        let mut dice = Dice::new(3);
        let (mut apart, mut over) = (0, 0);
        for round in 0..4000 {
            let sizes = [[1.0, 1.0], [1.0, 0.01], [1000.0, 0.1], [0.003, 0.003]][round % 4];
            let cubes = sizes.map(|s| {
                let half = Vec3::splat(0.55 * s) + dice.vec(0.5 * s);
                Hull::cube(half.max(Vec3::splat(1e-3))).expect("a box")
            });
            let mut hulls = [
                corners_only(vec![Vec3::ZERO]),
                corners_only(vec![Vec3::ZERO]),
            ];
            let [ha, hb] = &mut hulls;
            let a = cloud(&mut dice, ha, &cubes[0], sizes[0]);
            let b = cloud(&mut dice, hb, &cubes[1], sizes[1]);
            let spread = sizes[0] * dice.range(0.0, 3.0);
            let pose = Pose::new(dice.vec(spread), turn(&mut dice));
            let place = Place::from(&pose);
            let (pa, pb) = (
                points(&a, &Place::from(&Pose::IDENTITY)),
                points(&b, &place),
            );

            let mut ends = Ends::default();
            let found = cores(&a, &b, &place, &mut ends, f64::INFINITY);
            let size = f64::from(sizes[0].max(sizes[1]));
            // Corners of hulls are chosen with seven digits.
            let close = 4e-7 * size;
            let lower = parted(&pa, &pb);
            if found.gap == 0.0 {
                over += 1;
                assert!(lower <= close, "{round}: overlap, but {lower} apart");
                continue;
            }
            apart += 1;
            let expected = slow(&pa, &pb);
            assert!(
                (found.gap - expected).abs() <= close,
                "{round}: {} instead of {expected}, sizes {sizes:?}",
                found.gap
            );
            // The two points are that far apart, and planes through them square to the normal have
            // each shape on its own side: nothing can be closer.
            assert!(((found.b - found.a).length() - found.gap).abs() <= 1e-9 * size);
            assert!((found.normal.length() - 1.0).abs() < 1e-9);
            if found.gap > 100.0 * close {
                for p in &pa {
                    assert!((*p - found.a).dot(found.normal) <= 4.0 * close, "{round}");
                }
                for p in &pb {
                    assert!((*p - found.b).dot(found.normal) >= -4.0 * close, "{round}");
                }
            }

            // From where it ended it finds the same at once, and also after a small move.
            let again = cores(&a, &b, &place, &mut ends, f64::INFINITY);
            assert!((again.gap - found.gap).abs() <= close, "{round}");
            let moved = Pose::new(pose.at + dice.vec(0.01 * sizes[1]), pose.turn);
            let warm = cores(&a, &b, &(&moved).into(), &mut ends, f64::INFINITY);
            let cold = cores(
                &a,
                &b,
                &(&moved).into(),
                &mut Ends::default(),
                f64::INFINITY,
            );
            assert!((warm.gap - cold.gap).abs() <= 2.0 * close, "{round}");

            // The same bits without the wide instructions.
            let plain = cores_wide::<Plain>(&a, &b, &place, &mut Ends::default(), f64::INFINITY);
            assert!(
                plain.gap == found.gap && plain.normal == found.normal,
                "{round}"
            );
            // Told to look no farther than half the way, it still says that they are farther.
            let short = cores(&a, &b, &place, &mut Ends::default(), 0.5 * found.gap);
            assert!(short.gap > 0.5 * found.gap, "{round}");
        }
        assert!(
            apart > 1000 && over > 400,
            "{apart} apart, {over} over each other"
        );
    }

    /// Boxes with faces, edges and corners exactly on each other, with a gap of nothing, a hair and
    /// more.
    #[test]
    fn aligned_boxes() {
        let (one, two) = (Vec3::splat(0.5), Vec3::new(1.0, 0.25, 0.5));
        let [a, b] = [one, two].map(|half| Hull::cube(half).expect("a box"));
        for x in [-1.0f32, 0.0, 1.0] {
            for y in [-1.0f32, 0.0, 1.0] {
                for z in [-1.0f32, 1.0] {
                    for gap in [0.0f32, 1e-6, 1e-3, 1.0] {
                        let away = Vec3::splat(gap);
                        let at = Vec3::new(x, y, z) * (one + two + away);
                        let pose = Pose::new(at, Quat::IDENTITY);
                        let found = distance(
                            &Cloud::hull(&a),
                            &Cloud::hull(&b),
                            &pose,
                            &mut Ends::default(),
                        );
                        // What is left of it after rounding the numbers of the pose.
                        let left = (at.abs() - one - two).max(Vec3::ZERO);
                        assert!((found.gap - left.length()).abs() < 1e-7, "{at:?} {found:?}");
                        if gap > 0.0 {
                            let normal = left * Vec3::new(x, y, z) * (1.0 / left.length());
                            assert!(found.normal.approx_eq(normal, 1e-5), "{at:?} {found:?}");
                        }
                    }
                }
            }
        }
    }

    /// A pebble a hair above a triangle of kilometres, right on its edges and corners too.
    #[test]
    fn a_pebble_over_a_huge_triangle() {
        let corners = [
            Vec3::new(-2000.0, 0.0, -1000.0),
            Vec3::new(2000.0, 0.0, -1000.0),
            Vec3::new(0.0, 0.0, 3000.0),
        ];
        let ground = Cloud::triangle(corners);
        let pebble = Hull::cube(Vec3::splat(0.01)).expect("a box");
        let mut dice = Dice::new(8);
        for round in 0..500 {
            let (s, t) = (dice.range(0.0, 1.0), dice.range(0.0, 1.0));
            let (s, t) = if s + t > 1.0 {
                (1.0 - s, 1.0 - t)
            } else {
                (s, t)
            };
            let (s, t) = [(s, t), (s, 0.0), (0.0, 0.0)][round % 3];
            let at = corners[0] + (corners[1] - corners[0]) * s + (corners[2] - corners[0]) * t;
            let pose = Pose::new(at + Vec3::Y * 0.0101, Quat::IDENTITY);
            let found = distance(&ground, &Cloud::hull(&pebble), &pose, &mut Ends::default());
            assert!((found.gap - 1e-4).abs() < 1e-7, "{round}: {found:?}");
            assert!(found.normal.approx_eq(Vec3::Y, 1e-4), "{round}: {found:?}");
        }
    }

    /// Round shapes overlap by as much as their radii say, and the points are on their surfaces.
    #[test]
    fn radii_are_taken_off() {
        let a = Cloud::ball(Vec3::ZERO, 0.5);
        let b = Cloud::line(Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), 0.25);
        for (up, gap) in [(1.0, 0.25), (0.75, 0.0), (0.5, -0.25)] {
            let pose = Pose::new(Vec3::Y * up, Quat::IDENTITY);
            let found = distance(&a, &b, &pose, &mut Ends::default());
            assert_eq!((found.gap, found.normal), (gap, Vec3::Y));
            assert_eq!((found.a.y, found.b.y), (0.5, up - 0.25));
        }
        let found = distance(&a, &b, &Pose::IDENTITY, &mut Ends::default());
        assert_eq!((found.gap, found.normal), (-0.75, Vec3::ZERO));
    }
}
