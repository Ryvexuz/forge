//! Cylinders and cones against everything else.
//!
//! A round thing looks the same however it is turned about its axis, so a hull that stands in for it
//! may be turned freely. Against a flat face it is one with a corner line right where the round thing
//! is lowest. Against an edge, a corner or another round thing it is one with a side that touches the
//! round thing from outside along exactly that line. Both are then as good as the round thing itself.
//! Where that line has to be is known once it has been tried, so it is tried until it stays.

use std::cell::RefCell;

use super::large::{self, Solid};
use super::{closest_and_cross, hulls, one, round};
use crate::contact::SurfaceContact;
use crate::hull::Hull;
use crate::manifold::{AxisKind, Cache, LocalManifold, LocalPoint};
use crate::math::{Pose, Quat, Vec3, square};
use crate::round::Round;
use crate::shape::Shape;
use crate::surface::{self, Surface};
use crate::tuning::{SLOP, SPECULATIVE};

/// How often the line is moved at most.
const TRIES: usize = 3;
/// Closer than this to parallel is parallel.
const FLAT: f32 = 0.9999;

/// Which hull stands in for a round thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hulls {
    /// Its corners lie on the round thing.
    Inner,
    /// Its sides touch it from outside.
    Outer,
}

/// Which hull it is and how it is turned.
#[derive(Debug, Clone, Copy)]
struct Look {
    hulls: Hulls,
    /// The cosine and sine, as `x` and `z`, of where its first side or corner line is.
    way: [f32; 2],
}

impl Look {
    /// Has all of the round thing inside, so nothing is missed.
    const FIRST: Self = Self {
        hulls: Hulls::Outer,
        way: [1.0, 0.0],
    };

    /// Unlike any other.
    const NONE: Self = Self {
        hulls: Hulls::Outer,
        way: [9.0, 9.0],
    };

    fn turn(&self) -> Quat {
        let [cos, sin] = [self.way[0], -self.way[1]];
        // Whichever half is the larger one is exact.
        if cos > 0.0 {
            let w = (0.5 * (1.0 + cos)).sqrt();
            Quat::new(w, 0.0, 0.5 * sin / w, 0.0)
        } else {
            let y = (0.5 * (1.0 - cos)).sqrt();
            Quat::new(0.5 * sin / y, 0.0, y, 0.0)
        }
    }

    fn differs(&self, other: &Self) -> bool {
        let [x, z] = [self.way[0] - other.way[0], self.way[1] - other.way[1]];
        self.hulls != other.hulls || x * x + z * z > 1e-6
    }

    /// The cosine of the turn between this one and another.
    fn like(&self, other: &Self) -> f32 {
        self.way[0] * other.way[0] + self.way[1] * other.way[1]
    }

    /// The sine of the turn from this one to another.
    fn to(&self, other: &Self) -> f32 {
        self.way[0] * other.way[1] - self.way[1] * other.way[0]
    }

    /// Where the line would be right, going by how far off the last two were: along a rim that runs
    /// almost beside an edge a small turn moves the place where they touch by a lot.
    fn sooner(self, last: &Self, off: f32, was: &Self, was_off: f32) -> Self {
        let change = off - was_off;
        let same = [self.hulls, last.hulls, was.hulls] == [Hulls::Outer; 3];
        if !same || off.abs() > 0.5 || change.abs() < 1e-6 {
            return self;
        }
        let turn = (-off * was.to(last) / change).clamp(-0.4, 0.4);
        let [x, z] = last.way;
        let (x, z) = (x - z * turn, z + x * turn);
        let long = (x * x + z * z).sqrt();
        let way = [x / long, z / long];
        Self { way, ..self }
    }

    fn hull<'a>(&self, round: &'a Round) -> (&'a Hull, Pose) {
        let hull = match self.hulls {
            Hulls::Inner => &round.inner,
            Hulls::Outer => &round.outer,
        };
        (hull, round.pose.then(&Pose::new(Vec3::ZERO, self.turn())))
    }
}

/// The hull that stands in for a shape, and where it is in the space of that.
fn hull_of(shape: &Shape, look: Look) -> Option<(Solid<'_>, Pose)> {
    match shape {
        Shape::Round(round) => {
            let (hull, pose) = look.hull(round);
            Some((Solid::Hull(hull), pose))
        }
        Shape::Hull(hull) => Some((Solid::Hull(hull), Pose::IDENTITY)),
        Shape::Large(hull) => Some((Solid::Large(hull), Pose::IDENTITY)),
        _ => None,
    }
}

/// Two of which at least one is round; neither is a sphere or a surface.
pub fn rolling(a: &Shape, b: &Shape, b_in_a: &Pose, cache: &mut Cache, out: &mut LocalManifold) {
    if let Some((way, was)) = remembered(cache) {
        if again(a, b, b_in_a, way, was, cache, out) {
            return;
        }
        *cache = Cache::Nothing;
    }
    let axis = search(a, b, b_in_a, cache, out);
    if out.count > 0 {
        *cache = Cache::Nothing;
        remember(cache, &axis, out.normal, least_gap(out));
    }
}

fn least_gap(out: &LocalManifold) -> f32 {
    out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap))
}

/// `axis` is what the hulls touched with.
fn remember(cache: &mut Cache, axis: &Cache, normal: Vec3, gap: f32) {
    let (kind, a, b) = match *axis {
        Cache::Axis { kind, a, b, .. } => (kind, a, b),
        // Names nothing that there is.
        _ => (AxisKind::Edges, u8::MAX, u8::MAX),
    };
    *cache = Cache::Rolling {
        kind,
        a,
        b,
        way: normal.to_array().map(|v| (v * 32767.0).round() as i16),
        gap,
    };
}

fn remembered(cache: &Cache) -> Option<(Vec3, f32)> {
    match *cache {
        Cache::Rolling { way, gap, .. } => {
            Some((Vec3::from_array(way.map(f32::from)).normalize(), gap))
        }
        _ => None,
    }
}

/// Goes on from the way out of the last step. True if that is still about as good as it was; as with
/// hulls that is not asked when they are deep in each other.
fn again(
    a: &Shape,
    b: &Shape,
    b_in_a: &Pose,
    mut way: Vec3,
    was: f32,
    cache: &mut Cache,
    out: &mut LocalManifold,
) -> bool {
    let good = |gap: f32| (gap - was).abs() < SLOP && gap > -2.0 * SPECULATIVE;
    // Against flat sides the hulls are quicker and exact, and the far corners of a large one move too
    // much with each turn of the way out to climb there.
    if let (Shape::Round(_), Shape::Round(_)) = (a, b)
        && one_point(a, b, b_in_a, way) != [false; 2]
    {
        way = climb(a, b, b_in_a, way, 0.02);
        let (gap, on_a, on_b) = apart(a, b, b_in_a, way);
        if gap > SPECULATIVE {
            return true;
        }
        let at = match one_point(a, b, b_in_a, way) {
            [true, true] => Some((on_a + on_b) * 0.5),
            [true, false] => Some(on_a + way * (0.5 * gap)),
            [false, true] => Some(on_b - way * (0.5 * gap)),
            _ => None,
        };
        if let Some(at) = at
            && good(gap)
        {
            one(out, way, at, gap, 3);
            remember(cache, &Cache::Nothing, way, was);
            return true;
        }
    }
    let Cache::Rolling {
        kind, a: i, b: j, ..
    } = *cache
    else {
        return false;
    };
    let mut axis = Cache::Axis {
        kind,
        a: i,
        b: j,
        gap: was,
        lowest: f32::INFINITY,
    };
    let a_in_b = b_in_a.seen(&Pose::IDENTITY);
    let mut looks = [Look::NONE; 2];
    for _ in 0..3 {
        let next = [
            look(a, b, &Pose::IDENTITY, b_in_a, way, looks[0], out),
            look(b, a, &a_in_b, &a_in_b, -way, looks[1], out),
        ];
        if !next[0].differs(&looks[0]) && !next[1].differs(&looks[1]) {
            round_off(a, b, b_in_a, looks, out);
            let (_, off) = judge(a, b, b_in_a, out);
            if off.abs() < 0.1 * SLOP && good(least_gap(out)) {
                remember(cache, &axis, out.normal, was);
                return true;
            }
            return false;
        }
        looks = next;
        touch(a, b, b_in_a, looks, &mut axis, out);
        if out.count == 0 {
            // The hulls that stand in for them may only just miss each other where they are cut off.
            return false;
        }
        way = out.normal;
    }
    false
}

/// Which of the two are round and have one point that is nearest if `way` is about the way out: they
/// neither lie on their side nor stand on an end. Then that point is where they touch, whatever the
/// other one has there.
fn one_point(a: &Shape, b: &Shape, b_in_a: &Pose, way: Vec3) -> [bool; 2] {
    [(a, way), (b, b_in_a.way_in(-way))].map(|(shape, way)| {
        let Shape::Round(round) = shape else {
            return false;
        };
        let out_of = round.pose.way_in(way);
        let aside = (out_of.x * out_of.x + out_of.z * out_of.z).sqrt();
        let (_, slope, lean) = round.side(0.0);
        out_of.y.abs() < 0.99 && (aside - out_of.y * slope) * lean < 0.99
    })
}

/// Looks for the way out from nothing, or from what the hulls touched with when they looked as in the
/// first try. Returns what they touched with in the last one.
fn search(
    a: &Shape,
    b: &Shape,
    b_in_a: &Pose,
    cache: &mut Cache,
    out: &mut LocalManifold,
) -> Cache {
    let mut looks = [Look::FIRST; 2];
    // Only the first try can go on from the last step, because it always looks the same way.
    touch(a, b, b_in_a, looks, cache, out);
    let mut axis = *cache;
    if out.count == 0 {
        return axis;
    }
    let a_in_b = b_in_a.seen(&Pose::IDENTITY);
    // Now and then two ways out are about as good, and each is the better one with the line at the
    // other. So keep the best, by what the shapes themselves say.
    let mut best = (f32::NEG_INFINITY, *out);
    // The last look of each and how far off it was.
    let mut before: [Option<(Look, f32)>; 2] = [None; 2];
    for _ in 0..TRIES {
        if out.count == 0 {
            break;
        }
        let mut next = [
            look(a, b, &Pose::IDENTITY, b_in_a, out.normal, looks[0], out),
            look(b, a, &a_in_b, &a_in_b, -out.normal, looks[1], out),
        ];
        if !next[0].differs(&looks[0]) && !next[1].differs(&looks[1]) {
            break;
        }
        for i in 0..2 {
            let off = looks[i].to(&next[i]);
            if let Some((was, was_off)) = before[i] {
                next[i] = next[i].sooner(&looks[i], off, &was, was_off);
            }
            before[i] = Some((looks[i], off));
        }
        looks = next;
        let mut touched = Cache::Nothing;
        touch(a, b, b_in_a, looks, &mut touched, out);
        let mut this = *out;
        round_off(a, b, b_in_a, looks, &mut this);
        let (good, _) = judge(a, b, b_in_a, &this);
        if good > best.0 {
            best = (good, this);
            axis = touched;
        }
    }
    *out = best.1;
    let (_, off) = judge(a, b, b_in_a, out);
    let sure = off.abs() < 0.1 * SLOP;
    let known = if sure { best.0 + 0.1 * SLOP } else { best.0 };
    // Two rims across each other have more than one way out that is better than all that are near it.
    let rims = match (a, b) {
        (Shape::Round(a), Shape::Round(b)) => {
            let flat = looks.iter().any(|l| l.hulls == Hulls::Inner);
            (!flat && between_cylinders(a, b, b_in_a).is_none())
                .then(|| b_in_a.point(b.hull.centre) - a.hull.centre)
        }
        _ => None,
    };
    // Or a corner is beside a face.
    if !sure || rims.is_some() {
        look_closer(a, b, b_in_a, known, rims, out);
    }
    axis
}

/// Looks for the best way out by what the shapes themselves say, around the normal and around `other`,
/// and takes it if it is better than `known`.
fn look_closer(
    a: &Shape,
    b: &Shape,
    b_in_a: &Pose,
    known: f32,
    other: Option<Vec3>,
    out: &mut LocalManifold,
) {
    let mut normal = climb(a, b, b_in_a, out.normal, 0.1);
    if let Some(other) = other.and_then(|v| v.try_normalize(1e-6)) {
        let other = climb(a, b, b_in_a, other, 0.1);
        if apart(a, b, b_in_a, other).0 > apart(a, b, b_in_a, normal).0 {
            normal = other;
        }
    }
    let (gap, on_a, on_b) = apart(a, b, b_in_a, normal);
    let beside = (on_b - on_a - normal * gap).length_sq();
    if gap <= known {
        return;
    }
    if beside < SPECULATIVE * SPECULATIVE {
        one(out, normal, (on_a + on_b) * 0.5, gap, 3);
        return;
    }
    // Along a line of one of them, so these are not the points where it is. Those from before are near
    // it, only not as deep as they should be.
    let least = least_gap(out);
    out.normal = normal;
    for p in &mut out.points[..out.count] {
        p.gap += gap - least;
    }
}

/// From `normal` to the best way out nearby, in smaller steps than the first of `size` the nearer it is.
fn climb(a: &Shape, b: &Shape, b_in_a: &Pose, mut normal: Vec3, mut size: f32) -> Vec3 {
    let (mut most, on_a, on_b) = apart(a, b, b_in_a, normal);
    // Along no way are they farther apart than any two of their points are, so those found last rule
    // out most ways without a look at the shapes. What is better by a millionth of a metre is not.
    const BETTER: f32 = 1e-6;
    const ENDS: f32 = 2e-3;
    let mut own = on_b - on_a;
    let mut seen = [own; 8];
    let mut looks = 0;
    while size > ENDS {
        let (x, y) = square(normal);
        // Where two pairs of points say the same the ground falls off to both sides, and the way up may
        // lie between any of the eight: along the ridge.
        let mut other = (f32::MAX, own);
        for &between in &seen {
            let gap = between.dot(normal);
            if gap < other.0 && (between - own).length_sq() > 1e-10 {
                other = (gap, between);
            }
        }
        let ridge = normal.cross(own - other.1).try_normalize(1e-6);
        let ridge = ridge.into_iter().flat_map(|way| [way, -way]);
        let around = AROUND.map(|(i, j)| x * i + y * j);
        let shorter = 1.0 / (1.0 + size * size).sqrt();
        let mut better = (normal, own);
        for aside in ridge.chain(around) {
            let way = (normal + aside * size) * shorter;
            if seen.iter().any(|between| between.dot(way) <= most + BETTER) {
                continue;
            }
            let (gap, on_a, on_b) = apart(a, b, b_in_a, way);
            looks += 1;
            seen[looks % seen.len()] = on_b - on_a;
            if gap > most + BETTER {
                (better, most) = ((way, on_b - on_a), gap);
            }
        }
        size *= if better.0 == normal { 0.4 } else { 1.6 };
        (normal, own) = (better.0.normalize(), better.1);
    }
    peak(a, b, b_in_a, (normal, most), seen)
}

/// The best way out near one that is almost it. What the pairs of points in `seen` leave as the best
/// one can be worked out, and a look there either agrees or brings a pair that says more. So sharp
/// ridges end in the same place wherever the climb began.
fn peak(
    a: &Shape,
    b: &Shape,
    b_in_a: &Pose,
    (mut normal, mut most): (Vec3, f32),
    mut seen: [Vec3; 8],
) -> Vec3 {
    const NEAR: f32 = 0.995;
    // Of this much more, in metres, nobody notices anything.
    const MORE: f32 = 1e-5;
    const MOST: usize = 6;
    for _ in 0..8 {
        // Those that say the least here are what the best way lies between.
        seen.sort_unstable_by(|p, q| p.dot(normal).total_cmp(&q.dot(normal)));
        let least = |way: Vec3| seen.iter().fold(f32::MAX, |m, d| m.min(d.dot(way)));
        let mut best = (normal, most + MORE);
        let mut try_way = |way: Vec3| {
            let (long, along) = (way.length_sq(), way.dot(normal));
            if long > 1e-14 && along > 0.0 && along * along > NEAR * NEAR * long {
                let way = way * (1.0 / long.sqrt());
                let gap = least(way);
                if gap > best.1 {
                    best = (way, gap);
                }
            }
        };
        let (mut first, mut count) = ([Vec3::ZERO; MOST], 0);
        for &p in &seen {
            let new = first[..count].iter().all(|q| (p - *q).length_sq() > 1e-10);
            if new && count < MOST {
                first[count] = p;
                count += 1;
            }
        }
        let first = &first[..count];
        for (i, &p) in first.iter().enumerate() {
            try_way(p);
            for (j, &q) in first.iter().enumerate().skip(i + 1) {
                let along = q - p;
                try_way(p - along * (p.dot(along) / along.length_sq()));
                for &r in &first[j + 1..] {
                    let way = along.cross(r - p);
                    try_way(if way.dot(normal) < 0.0 { -way } else { way });
                }
            }
        }
        if best.0 == normal {
            break;
        }
        let (gap, on_a, on_b) = apart(a, b, b_in_a, best.0);
        seen[7] = on_b - on_a;
        if gap > most {
            (normal, most) = (best.0, gap);
        }
    }
    normal
}

/// Eight ways around, each of length one.
const AROUND: [(f32, f32); 8] = {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    [
        (1.0, 0.0),
        (HALF, HALF),
        (0.0, 1.0),
        (-HALF, HALF),
        (-1.0, 0.0),
        (-HALF, -HALF),
        (0.0, -1.0),
        (HALF, -HALF),
    ]
};

/// How good a way out is, by what the shapes themselves say, and how much farther they are apart along
/// it than the points say.
fn judge(a: &Shape, b: &Shape, b_in_a: &Pose, out: &LocalManifold) -> (f32, f32) {
    if out.count == 0 {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }
    let least = least_gap(out);
    let (gap, ..) = apart(a, b, b_in_a, out.normal);
    (gap - (gap - least).abs(), gap - least)
}

/// How far they are apart along `way`, which leads from the first to the second, and which points of
/// both say so.
fn apart(a: &Shape, b: &Shape, b_in_a: &Pose, way: Vec3) -> (f32, Vec3, Vec3) {
    let farthest = |shape: &Shape, way: Vec3| match shape {
        Shape::Round(r) => r.support(way),
        Shape::Hull(h) => h.corners[h.support(way)],
        Shape::Large(h) => h.corners[h.support(way)],
        Shape::Capsule(c) => {
            let end = if c.a.dot(way) > c.b.dot(way) {
                c.a
            } else {
                c.b
            };
            end + way * c.radius
        }
        _ => Vec3::ZERO,
    };
    let on_a = farthest(a, way);
    let on_b = b_in_a.point(farthest(b, b_in_a.way_in(-way)));
    ((on_b - on_a).dot(way), on_a, on_b)
}

/// Where the hulls that stand in for them touch, in the space of `a`.
fn touch(
    a: &Shape,
    b: &Shape,
    b_in_a: &Pose,
    looks: [Look; 2],
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    out.count = 0;
    let Some((hull, pose)) = hull_of(a, looks[0]) else {
        return;
    };
    let b_in_hull = pose.seen(b_in_a);
    if let (Solid::Hull(hull), Shape::Capsule(b)) = (hull, b) {
        let ends = [b_in_hull.point(b.a), b_in_hull.point(b.b)];
        round::hull_capsule(hull, ends, b.radius, cache, out);
    } else if let Some((other, place)) = hull_of(b, looks[1]) {
        let (place, prefer) = (b_in_hull.then(&place), hulls::Prefer::WayOut);
        if let (Solid::Hull(hull), Solid::Hull(other)) = (hull, other) {
            hulls::hull_hull(hull, other, &place, prefer, cache, out);
        } else {
            large::solids(hull, other, &place, prefer, cache, out);
        }
    }
    out.normal = pose.way(out.normal);
    for p in &mut out.points[..out.count] {
        p.at = pose.point(p.at);
    }
}

/// How `shape` should be turned, going by where `out` says that it touches `other`. `a_in_shape` leads
/// there from the space of `out`, and `other_in_shape` from that of the other. `normal` points out of
/// `shape`.
fn look(
    shape: &Shape,
    other: &Shape,
    a_in_shape: &Pose,
    other_in_shape: &Pose,
    normal: Vec3,
    was: Look,
    out: &LocalManifold,
) -> Look {
    let Shape::Round(this) = shape else {
        return was;
    };
    let normal = a_in_shape.way(normal);
    let out_of = this.pose.way_in(normal);
    let lies_on = match other {
        Shape::Hull(hull) => {
            let back = other_in_shape.way_in(-normal);
            let face = hull.support_face(back);
            hull.planes[face].normal.dot(back) > FLAT
        }
        Shape::Large(hull) => {
            let back = other_in_shape.way_in(-normal);
            let face = hull.opposite_face(-back, hull.support(back));
            hull.planes[face].normal.dot(back) > FLAT
        }
        // On one of its ends.
        Shape::Round(round) => {
            let up = other_in_shape.way(round.pose.way(Vec3::Y));
            up.dot(normal).abs() > FLAT
        }
        _ => false,
    };
    if lies_on || out_of.y.abs() > FLAT {
        return on_a_face(out_of);
    }
    if let Shape::Round(round) = other
        && let Some(way) = between_cylinders(this, round, other_in_shape)
    {
        return Look {
            hulls: Hulls::Outer,
            way,
        };
    }
    // The line is right below where the normal leads. Out of the side or across the rim that is there
    // already, the normal says no more, and it is where they touch: at more than one point only along a
    // line.
    if let Some(way) = aside(out_of, 0.0) {
        let look = Look {
            hulls: Hulls::Outer,
            way,
        };
        if look.differs(&was) {
            return look;
        }
    }
    let least = least_gap(out);
    let (mut middle, mut count) = (Vec3::ZERO, 0.0);
    for p in out.points().iter().filter(|p| p.gap < least + 0.1 * SLOP) {
        middle += p.at;
        count += 1.0;
    }
    let middle = this.pose.point_in(a_in_shape.point(middle * (1.0 / count)));
    let tip = 1e-3 * this.bottom.max(this.top);
    let way = aside(middle, tip).or_else(|| aside(out_of, 0.0));
    Look {
        hulls: Hulls::Outer,
        way: way.unwrap_or(was.way),
    }
}

/// With a corner line towards `out_of`, or resting on an end.
fn on_a_face(out_of: Vec3) -> Look {
    // This near to upright it does not matter where the lowest corner is, only that it stays there.
    let way = aside(out_of, 0.01).unwrap_or([1.0, 0.0]);
    Look {
        hulls: Hulls::Inner,
        way,
    }
}

/// The way from the axis to `p`, unless it is no farther than `least` from it.
fn aside(p: Vec3, least: f32) -> Option<[f32; 2]> {
    let length = (p.x * p.x + p.z * p.z).sqrt();
    (length > least).then(|| [p.x / length, p.z / length])
}

/// Two cylinders side by side or across each other touch where their axes are closest.
fn between_cylinders(this: &Round, other: &Round, other_in_shape: &Pose) -> Option<[f32; 2]> {
    if this.top != this.bottom || other.top != other.bottom {
        return None;
    }
    let place = this.pose.seen(&other_in_shape.then(&other.pose));
    let ends = |half: f32| [Vec3::Y * -half, Vec3::Y * half];
    let own = ends(this.half_height);
    let far = ends(other.half_height).map(|p| place.point(p));
    let ((s, t), _) = closest_and_cross(own, far);
    let up = place.way(Vec3::Y).y.abs();
    let within = |v: f32| v > 0.0 && v < 1.0;
    // At their ends the rims touch, not the sides.
    if up < FLAT && !(within(s) && within(t)) {
        return None;
    }
    let between = far[0] + (far[1] - far[0]) * t - (own[0] + (own[1] - own[0]) * s);
    aside(between, 1e-3 * this.bottom)
}

/// An outer hull and the round thing itself have only the line in common where they touch, so what
/// lies on both sides of it touches on it, and what lies beside it is farther away than it seems.
fn round_off(a: &Shape, b: &Shape, b_in_a: &Pose, looks: [Look; 2], out: &mut LocalManifold) {
    let to_b = b_in_a.seen(&Pose::IDENTITY);
    for (shape, look, place, sign) in [
        (a, looks[0], Pose::IDENTITY, 1.0),
        (b, looks[1], to_b, -1.0),
    ] {
        let Shape::Round(round) = shape else { continue };
        if look.hulls == Hulls::Inner {
            only_the_line(round, look, &place, sign, out);
            continue;
        }
        if out.count == 0 {
            continue;
        }
        let normal = out.normal * sign;
        let out_of = round.pose.way_in(place.way(normal));
        let across = |v: Vec3| (v.x * v.x + v.z * v.z).sqrt();
        // The points on the other shape, and how far each is on one side of the line.
        let seen = |p: &LocalPoint| {
            let on = p.at + normal * (0.5 * p.gap);
            let on = round.pose.point_in(place.point(on));
            (on, look.way[0] * on.z - look.way[1] * on.x)
        };
        let near = 1e-3 * round.bottom.max(round.top);
        let count = out.count;
        let mut line: [Option<(f32, LocalPoint)>; 2] = [None; 2];
        let mut both = false;
        for i in 0..count {
            let (on, side) = seen(&out.points[i]);
            for j in i..count {
                let (other, far) = seen(&out.points[j]);
                let crosses = side.min(far) < -near && side.max(far) > near;
                if !crosses && (i != j || side.abs() > near) {
                    continue;
                }
                both |= crosses;
                let part = if crosses { side / (side - far) } else { 0.0 };
                let (p, q) = (out.points[i], out.points[j]);
                let up = on.y + (other.y - on.y) * part;
                let point = LocalPoint {
                    at: p.at + (q.at - p.at) * part,
                    gap: p.gap + (q.gap - p.gap) * part,
                    feature: 0,
                };
                // The lowest and the highest place on the line.
                if line[0].is_none_or(|(low, _)| up < low) {
                    line[0] = Some((up, point));
                }
                if line[1].is_none_or(|(high, _)| up > high) {
                    line[1] = Some((up, point));
                }
            }
        }
        if both && let [Some((low, first)), Some((high, last))] = line {
            out.points[0] = LocalPoint {
                feature: 1,
                ..first
            };
            out.points[1] = LocalPoint { feature: 2, ..last };
            let short = SLOP.min(0.5 * round.half_height);
            out.count = if high - low > short { 2 } else { 1 };
            continue;
        }
        for point in &mut out.points[..count] {
            let (on, _) = seen(point);
            let beside = across(on) - (on.x * look.way[0] + on.z * look.way[1]);
            let farther = beside.max(0.0) * across(out_of);
            point.gap += farther;
            point.at -= normal * (0.5 * farther);
        }
    }
    let mut kept = 0;
    for i in 0..out.count {
        if out.points[i].gap < SPECULATIVE {
            out.points[kept] = out.points[i];
            kept += 1;
        }
    }
    out.count = kept;
}

/// Leaves out what a hull with corners on the round thing has beside the line on which that rolls: the
/// next corners would brake it, though it never comes down on them. Standing on an end it needs them.
fn only_the_line(round: &Round, look: Look, place: &Pose, sign: f32, out: &mut LocalManifold) {
    let out_of = round.pose.way_in(place.way(out.normal * sign));
    if out_of.y.abs() > 0.97 {
        return;
    }
    let near = 0.01 * round.bottom.max(round.top);
    // How far up a point on the line is.
    let place_of = |p: &LocalPoint| {
        let on = round.pose.point_in(place.point(p.at));
        let beside = look.way[0] * on.z - look.way[1] * on.x;
        (beside.abs() < near).then_some(on.y)
    };
    if out.points().iter().all(|p| place_of(p).is_none()) {
        return;
    }
    let mut kept = 0;
    for i in 0..out.count {
        if let Some(up) = place_of(&out.points[i]) {
            // Either side next to the line may have been the one it lies on, but the ends of the line
            // are the same.
            let feature = 1 + u32::from(up > 0.0);
            out.points[kept] = LocalPoint {
                feature,
                ..out.points[i]
            };
            kept += 1;
        }
    }
    out.count = kept;
    if kept == 2 && out.points[0].feature == out.points[1].feature {
        out.points[1].feature = 3;
    }
}

/// A round thing and a sphere.
pub fn round_sphere(round: &Round, centre: Vec3, radius: f32, out: &mut LocalManifold) {
    let (on, normal, far) = round.closest(centre);
    let gap = far - radius;
    if gap < SPECULATIVE {
        one(out, normal, on + normal * (0.5 * gap), gap, 0);
    }
}

/// So many ways to turn the hull are tried on one surface. More places are looked at as the nearest of them.
const MOST_WAYS: usize = 4;

/// What all looks found: the manifolds, and the materials with their parts.
type Together = (Vec<LocalManifold>, Vec<(u16, f32)>);

/// See [`surface::collide`]; `turn` is how the surface lies in the world. A hull has its line right for one
/// slope only, so in a trough each side gets a hull of its own. With one for both, the place on the other
/// side would jump from corner to corner, and a barrel would rock between them for ever.
///
/// Which ways the slopes look is mostly known from the last step.
pub fn on_surface(
    surface: &Surface,
    round: &Round,
    b_in_a: &Pose,
    turn: Quat,
    seen: &mut SurfaceContact,
    out: &mut Vec<LocalManifold>,
) {
    thread_local! {
        static KEPT: RefCell<Together> = RefCell::default();
    }
    let look_at = |normal: Vec3| on_a_face(round.pose.way_in(b_in_a.way_in(-normal)));
    let mut looks = Looks::default();
    let back = turn.conjugate();
    for old in &seen.manifolds {
        looks.add(look_at(back.rotate_vec(old.normal)));
    }
    let find = |look: Look, out: &mut Vec<LocalManifold>, seen: &mut SurfaceContact| {
        let hull = match look.hulls {
            Hulls::Inner => &round.inner,
            Hulls::Outer => &round.outer,
        };
        let place = round.pose.then(&Pose::new(Vec3::ZERO, look.turn()));
        let shape = Shape::Hull(hull.clone());
        surface::collide(surface, &shape, &b_in_a.then(&place), seen, out);
    };
    if looks.count == 0 {
        find(Look::FIRST, out, seen);
        out.sort_by(|a, b| least_gap(a).total_cmp(&least_gap(b)));
        for one in out.iter() {
            looks.add(look_at(one.normal));
        }
    }
    let a_in_b = b_in_a.seen(&Pose::IDENTITY);
    KEPT.with_borrow_mut(|(kept, materials)| {
        kept.clear();
        materials.clear();
        let mut i = 0;
        while i < looks.count {
            let look = looks.all[i];
            find(look, out, seen);
            for &(number, part) in &seen.materials {
                surface::add_material(materials, number, part);
            }
            for one in out.iter_mut() {
                // What is right for another look is left to that, which may be one to come.
                if looks.add(look_at(one.normal)) == i {
                    only_the_line(round, look, &a_in_b, -1.0, one);
                    kept.push(*one);
                }
            }
            i += 1;
        }
        std::mem::swap(kept, out);
        std::mem::swap(materials, &mut seen.materials);
        surface::keep_the_best_of(out);
    });
}

/// Ways to turn the hull, no two the same.
#[derive(Debug)]
struct Looks {
    all: [Look; MOST_WAYS],
    count: usize,
}

impl Default for Looks {
    fn default() -> Self {
        Self {
            all: [Look::NONE; MOST_WAYS],
            count: 0,
        }
    }
}

impl Looks {
    /// Adds a look unless there is one like it, or no room. Returns which one is the nearest to it now.
    fn add(&mut self, look: Look) -> usize {
        let mut best = (0, f32::MIN);
        for (i, one) in self.all[..self.count].iter().enumerate() {
            let like = one.like(&look);
            if like > best.1 {
                best = (i, like);
            }
        }
        if best.1 < FLAT && self.count < MOST_WAYS {
            (self.all[self.count], best.0) = (look, self.count);
            self.count += 1;
        }
        best.0
    }
}
