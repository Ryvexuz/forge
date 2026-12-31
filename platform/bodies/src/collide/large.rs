//! Large hulls against everything convex.
//!
//! With thousands of faces and edges there is no trying all of them. As in Jolt and Parry the search for the
//! closest points gives the way that parts the two, or the one for the shortest way out once they overlap
//! (`distance.rs`, `depth.rs`), and it begins with the way of the last step. Then the two faces that look
//! along it are held against each other, and as with small hulls what rests on a face gets points all over
//! that instead of the one that is deepest.

use std::cell::RefCell;

use super::axis::Between;
use super::clip::{Points, most_useful};
use super::hulls::{BESIDE, DEEP, Prefer, opposite_face};
use super::{one, round};
use crate::depth::depth;
use crate::distance::{Cloud, Cores, Ends, Place, cores};
use crate::hull::{Hull, Large, MOST_SIDES, Plane};
use crate::manifold::{AxisKind, Cache, Feature, LocalManifold, LocalPoint};
use crate::math::{Pose, Vec3, square};
use crate::simd::{Wide, on_widest};
use crate::tuning::{MOST_HULL, SLOP, SPECULATIVE};

/// Something with flat faces.
#[derive(Debug, Clone, Copy)]
pub enum Solid<'a> {
    Hull(&'a Hull),
    Large(&'a Large),
}

impl<'a> Solid<'a> {
    fn cloud(self) -> Cloud<'a> {
        match self {
            Self::Hull(h) => Cloud::hull(h),
            Self::Large(h) => Cloud::large(h),
        }
    }

    fn centre(self) -> Vec3 {
        match self {
            Self::Hull(h) => h.centre,
            Self::Large(h) => h.centre,
        }
    }

    fn support(self, way: Vec3) -> usize {
        match self {
            Self::Hull(h) => h.support(way),
            Self::Large(h) => h.support(way),
        }
    }

    fn corner(self, i: usize) -> Vec3 {
        match self {
            Self::Hull(h) => h.corners[i],
            Self::Large(h) => h.corners[i],
        }
    }

    fn plane(self, face: usize) -> Option<Plane> {
        match self {
            Self::Hull(h) => h.planes.get(face).copied(),
            Self::Large(h) => h.planes.get(face).copied(),
        }
    }

    /// The face at `corner` that lies most flatly against `normal`.
    fn opposite_face(self, normal: Vec3, corner: usize) -> usize {
        match self {
            Self::Hull(h) => opposite_face(h, normal, corner),
            Self::Large(h) => h.opposite_face(normal, corner),
        }
    }

    /// The corners around a face.
    fn outline(self, face: usize, mut each: impl FnMut(usize)) {
        match self {
            Self::Hull(h) => {
                let around = h.around(h.faces[face]);
                around.for_each(|e| each(h.edges[usize::from(e)].from.into()));
            }
            Self::Large(h) => h.outline(face).iter().for_each(|&i| each(i.into())),
        }
    }
}

/// A corner of a polygon that is cut. It lies between two sides, and these name it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Corner {
    pub at: Vec3,
    /// Above the face that the other polygon is.
    pub gap: f32,
    pub into: Feature,
    pub away: Feature,
}

/// Bit of the names of sides that belong to the second of the two shapes.
pub(crate) const OF_SECOND: Feature = 1 << 16;

/// A polygon, and room to cut it.
#[derive(Debug, Default)]
pub(crate) struct Polygon {
    pub corners: Vec<Corner>,
    cut: Vec<Corner>,
}

impl Polygon {
    /// Begins with a face whose corners have these numbers. A side has the name of the corner where it
    /// starts, together with `of`.
    #[inline]
    pub fn begin(
        &mut self,
        outline: impl FnOnce(&mut dyn FnMut(usize)),
        of: Feature,
        place: impl Fn(usize) -> (Vec3, f32),
    ) {
        // Each side of the other face adds one corner at most. All the room is there from the first time on.
        self.corners.clear();
        self.corners.reserve(2 * MOST_SIDES);
        self.cut.clear();
        self.cut.reserve(2 * MOST_SIDES);
        let mut last = 0;
        outline(&mut |i| {
            let (at, gap) = place(i);
            let away = of | i as Feature;
            self.corners.push(Corner {
                at,
                gap,
                into: last,
                away,
            });
            last = away;
        });
        if let Some(first) = self.corners.first_mut() {
            first.into = last;
        }
    }

    /// Cuts off what of it is outside of the plane through `start` with the normal `outward`, which need not
    /// have the length one. `side` is the name of the edge that does it.
    #[inline]
    pub fn cut(&mut self, start: Vec3, outward: Vec3, side: Feature) {
        let Some(&last) = self.corners.last() else {
            return;
        };
        let outside = |c: &Corner| outward.dot(c.at - start);
        self.cut.clear();
        let (mut last, mut last_out) = (last, outside(&last));
        for this in &self.corners {
            let this_out = outside(this);
            if (last_out > 0.0) != (this_out > 0.0) {
                let part = last_out / (last_out - this_out);
                let leaves = this_out > 0.0;
                self.cut.push(Corner {
                    at: last.at + (this.at - last.at) * part,
                    gap: last.gap + (this.gap - last.gap) * part,
                    into: if leaves { this.into } else { side },
                    away: if leaves { side } else { this.into },
                });
            }
            if this_out <= 0.0 {
                self.cut.push(*this);
            }
            (last, last_out) = (*this, this_out);
        }
        std::mem::swap(&mut self.corners, &mut self.cut);
    }

    /// The same for each side of a face with the normal `normal`, named after the corner where it starts
    /// together with `of`.
    pub fn cut_to(
        &mut self,
        outline: impl FnOnce(&mut dyn FnMut(usize)),
        corner: impl Fn(usize) -> Vec3,
        normal: Vec3,
        of: Feature,
    ) {
        let (mut first, mut last) = (None, None);
        let mut side = |from: usize, to: usize| {
            let (p, q) = (corner(from), corner(to));
            self.cut(p, (q - p).cross(normal), of | from as Feature);
        };
        outline(&mut |i| {
            if let Some(last) = last {
                side(last, i);
            }
            first.get_or_insert(i);
            last = Some(i);
        });
        if let (Some(first), Some(last)) = (first, last) {
            side(last, first);
        }
    }

    pub fn least(&self) -> f32 {
        self.corners.iter().fold(f32::MAX, |m, c| m.min(c.gap))
    }
}

/// The name of a point between two sides. A corner of one of the shapes keeps its own while it goes from
/// face to face.
pub(crate) fn name(into: Feature, away: Feature) -> Feature {
    if (into ^ away) & OF_SECOND == 0 {
        return 1 << 31 | away;
    }
    // The same whichever of the two has the face.
    let (first, second) = (into.min(away), into.max(away));
    let mixed = (first.wrapping_mul(0x85EB_CA6B) ^ second).wrapping_mul(0x9E37_79B1);
    (mixed ^ mixed >> 15) & 0x7FFF_FFFF
}

/// What [`Cache::Large`] says.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Last {
    pub kind: AxisKind,
    pub way: Vec3,
    pub faces: [usize; 2],
    pub gap: f32,
}

impl Last {
    pub fn of(cache: &Cache) -> Option<Self> {
        let Cache::Large {
            kind,
            way,
            a,
            b,
            gap,
        } = *cache
        else {
            return None;
        };
        let way = Vec3::from_array(way.map(f32::from)).normalize();
        Some(Self {
            kind,
            way,
            faces: [a.into(), b.into()],
            gap,
        })
    }

    pub fn keep(&self, cache: &mut Cache) {
        let [a, b] = self.faces.map(|face| face as u16);
        *cache = Cache::Large {
            kind: self.kind,
            way: self.way.to_array().map(|v| (v * 32767.0).round() as i16),
            a,
            b,
            gap: self.gap,
        };
    }
}

/// The two corners that lie farthest towards each other along `way`, to begin the search with.
fn towards(a: &Cloud, b: &Cloud, b_in_a: &Place, way: Vec3) -> (Ends, f64) {
    let way = way.into();
    let ia = a.farthest::<crate::simd::Plain>(way);
    let ib = b.farthest::<crate::simd::Plain>(b_in_a.way_in(-way));
    let between = b_in_a.point(b.point(ib)) - a.point(ia);
    let ends = Ends {
        count: 1,
        a: [ia; 4],
        b: [ib; 4],
    };
    (ends, between.dot(way))
}

/// The way that parts two shapes, or the shortest one out if they overlap; the gap is then below zero.
/// `None` if they are farther apart than `most`, which `cache` then says.
pub(crate) fn parts(
    a: &Cloud,
    b: &Cloud,
    b_in_a: &Place,
    ends: &mut Ends,
    most: f32,
    cache: &mut Cache,
) -> Option<Cores> {
    let found = cores(a, b, b_in_a, ends, most.into());
    if found.gap > most.into() {
        let far = Last {
            kind: AxisKind::Edges,
            way: found.normal.into(),
            faces: [0; 2],
            gap: found.gap as f32,
        };
        far.keep(cache);
        return None;
    }
    if found.gap > 0.0 {
        Some(found)
    } else {
        depth(a, b, b_in_a, ends)
    }
}

/// See [`super::convex`]. At least one of them is large.
pub fn solids(
    a: Solid,
    b: Solid,
    b_in_a: &Pose,
    prefer: Prefer,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    out.count = 0;
    let (cloud_a, cloud_b) = (a.cloud(), b.cloud());
    let place = Place::from(b_in_a);
    let between = Between::new(b_in_a);
    let mut ends = Ends::default();
    if let Some(last) = Last::of(cache) {
        let gap;
        (ends, gap) = towards(&cloud_a, &cloud_b, &place, last.way);
        if gap > SPECULATIVE.into() {
            return;
        }
        if again(a, b, &between, &last, out) {
            return;
        }
        out.count = 0;
    } else if let Some(way) = (between.point(b.centre()) - a.centre()).try_normalize(1e-6) {
        ends = towards(&cloud_a, &cloud_b, &place, way).0;
    }
    *cache = Cache::Nothing;
    let Some(found) = parts(&cloud_a, &cloud_b, &place, &mut ends, SPECULATIVE, cache) else {
        return;
    };
    let (way, gap) = (Vec3::from(found.normal), found.gap as f32);

    // The faces that look most along it.
    let back = between.back.mul_vec3(-way);
    let on_a = a.opposite_face(-way, a.support(way));
    let on_b = b.opposite_face(-back, b.support(back));
    let of_a = face(a, b, &between, on_a);
    let of_b = face(b, a, &between.flipped(), on_b);
    let (kind, along) = if of_a > of_b {
        (AxisKind::FaceA, of_a)
    } else {
        (AxisKind::FaceB, of_b)
    };
    let mut last = Last {
        kind,
        way,
        faces: [on_a, on_b],
        gap,
    };
    let least = points(a, b, &between, &last, out);
    // As in `hulls.rs`.
    let better = match least {
        None => true,
        Some(least) if gap > least + SLOP => true,
        Some(least) => {
            let beside = least >= along + SLOP && gap > along + SLOP;
            beside && (prefer == Prefer::WayOut || least > gap.min(0.0) + SLOP)
        }
    };
    if better {
        let feature = 1 + name(ends.a[0].into(), OF_SECOND | Feature::from(ends.b[0]));
        one(out, way, ((found.a + found.b) * 0.5).into(), gap, feature);
        last.kind = AxisKind::Edges;
    } else {
        (last.way, last.gap) = (out.normal, least.unwrap_or(gap));
    }
    last.keep(cache);
}

/// How far the second is above a face of the first.
fn face(a: Solid, b: Solid, between: &Between, on_a: usize) -> f32 {
    let Some(plane) = a.plane(on_a) else {
        return f32::NEG_INFINITY;
    };
    let corner = b.corner(b.support(between.back.mul_vec3(-plane.normal)));
    plane.distance(between.point(corner))
}

/// Whether the face of the last step still says how they touch, as `hulls::again` does.
fn again(a: Solid, b: Solid, between: &Between, last: &Last, out: &mut LocalManifold) -> bool {
    let along = match last.kind {
        AxisKind::FaceA => face(a, b, between, last.faces[0]),
        AxisKind::FaceB => face(b, a, &between.flipped(), last.faces[1]),
        AxisKind::Edges => return false,
    };
    if along > SPECULATIVE {
        return true;
    }
    points(a, b, between, last, out).is_some_and(|least| {
        (least - last.gap).abs() < SLOP && least > -DEEP && along > least - BESIDE
    })
}

/// The points on the face that `last` names. None if nothing is above it; otherwise the least gap.
fn points(
    a: Solid,
    b: Solid,
    between: &Between,
    last: &Last,
    out: &mut LocalManifold,
) -> Option<f32> {
    if last.kind == AxisKind::FaceB {
        let least = above(b, a, &between.flipped(), last.faces[1], true, out)?;
        out.normal = -between.turn.mul_vec3(out.normal);
        for p in &mut out.points[..out.count] {
            p.at = between.point(p.at);
        }
        Some(least)
    } else {
        above(a, b, between, last.faces[0], false, out)
    }
}

/// The part of the most opposite face of `top` that lies above `face` of `base`.
fn above(
    base: Solid,
    top: Solid,
    between: &Between,
    face: usize,
    flip: bool,
    out: &mut LocalManifold,
) -> Option<f32> {
    thread_local! {
        static POLYGON: RefCell<Polygon> = RefCell::default();
    }
    let plane = base.plane(face)?;
    let into = between.back.mul_vec3(plane.normal);
    let opposite = top.opposite_face(into, top.support(-into));
    let (of_base, of_top) = if flip { (OF_SECOND, 0) } else { (0, OF_SECOND) };
    POLYGON.with_borrow_mut(|polygon| {
        polygon.begin(
            |each| top.outline(opposite, each),
            of_top,
            |i| {
                let at = between.point(top.corner(i));
                (at, plane.distance(at))
            },
        );
        polygon.cut_to(
            |each| base.outline(face, each),
            |i| base.corner(i),
            plane.normal,
            of_base,
        );
        let least = polygon.least();
        if least >= SPECULATIVE {
            return None;
        }
        let (chosen, count) = choose(&polygon.corners, plane.normal);
        (out.normal, out.count) = (plane.normal, count);
        for (point, i) in out.points.iter_mut().zip(chosen).take(count) {
            let corner = polygon.corners[i];
            *point = LocalPoint {
                at: corner.at - plane.normal * (0.5 * corner.gap),
                gap: corner.gap,
                feature: name(corner.into, corner.away),
            };
        }
        Some(least)
    })
}

/// Blocks for as many corners as two faces can have in common.
const BLOCKS: usize = (MOST_HULL + MOST_SIDES).div_ceil(8) + 1;

on_widest! {
    /// Those of the corners that hold best, see [`most_useful`].
    fn choose(corners: &[Corner], normal: Vec3) -> ([usize; 4], usize) = choose_wide;
}

#[inline(always)]
fn choose_wide<W: Wide>(corners: &[Corner], normal: Vec3) -> ([usize; 4], usize) {
    if corners.len() <= 4 {
        return ([0, 1, 2, 3], corners.len());
    }
    let (x, y) = square(normal);
    let mut all = Points::<BLOCKS>::NONE;
    for corner in corners {
        all.push(Vec3::new(x.dot(corner.at), y.dot(corner.at), corner.gap));
    }
    most_useful::<W, BLOCKS>(&all)
}

/// A large hull and a capsule, or a ball if both ends are the same.
pub fn capsule(
    hull: &Large,
    ends: [Vec3; 2],
    radius: f32,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    let own = Cloud::large(hull);
    let line = if ends[0] == ends[1] {
        Cloud::ball(ends[0], 0.0)
    } else {
        Cloud::line(ends[0], ends[1], 0.0)
    };
    let (place, most) = (Place::from(&Pose::IDENTITY), radius + SPECULATIVE);
    let way = match Last::of(cache) {
        Some(last) => last.way,
        None => {
            let way = (ends[0] + ends[1]) * 0.5 - hull.centre;
            way.try_normalize(1e-6).unwrap_or(Vec3::Y)
        }
    };
    let (mut simplex, gap) = towards(&own, &line, &place, way);
    if gap > most.into() {
        return;
    }
    let Some(found) = parts(&own, &line, &place, &mut simplex, most, cache) else {
        return;
    };
    let (way, gap) = (Vec3::from(found.normal), found.gap as f32);
    let last = Last {
        kind: AxisKind::Edges,
        way,
        faces: [0; 2],
        gap,
    };
    last.keep(cache);
    // Lying on a face, with an end beyond its edge or not.
    let face = hull.opposite_face(-way, hull.support(way));
    let plane = hull.planes[face];
    let around = hull.outline(face);
    let next = around.iter().cycle().skip(1);
    let sides = around.iter().zip(next);
    let sides = sides.map(|(&p, &q)| [p, q].map(|i| hull.corners[usize::from(i)]));
    if plane.normal.dot(way) < 0.998
        || !round::lying(&plane, sides, ends, radius, gap - radius + SLOP, out)
    {
        let at = (Vec3::from(found.a) + Vec3::from(found.b) - way * radius) * 0.5;
        one(out, way, at, gap - radius, 0);
    }
}
