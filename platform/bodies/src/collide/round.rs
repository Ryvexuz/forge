//! Spheres and capsules, with each other and with hulls. Among themselves as in Box3D's `convex_manifold.c`
//! (MIT, © Erin Catto).

use super::axis::{Largest, heights, three};
use super::{closest_and_cross, closest_of_segments, closest_on_segment, one};
use crate::hull::{Hull, Plane};
use crate::manifold::{AxisKind, Cache, LocalManifold, LocalPoint};
use crate::math::{Vec3, square};
use crate::shape::Capsule;
use crate::simd::{Wide, Wide3, on_widest};
use crate::tuning::{PARALLEL_EDGES, RECYCLE_DISTANCE, SLOP, SPECULATIVE};

/// Closer than this the way between two points says nothing.
const SAME_PLACE: f32 = 1e-6;

/// Capsules side by side have a sine of the angle between them below this, 11°.
const NEARLY_PARALLEL: f32 = 0.2;
/// Where they cross they are held there too if they are so much closer than at both ends.
const BETWEEN: f32 = 0.1 * SLOP;

/// Two spheres, or what is left once the closest points of two capsules are known.
pub fn balls(a: Vec3, radius_a: f32, b: Vec3, radius_b: f32, out: &mut LocalManifold) {
    let (between, radius) = (b - a, radius_a + radius_b);
    let far = between.length_sq();
    if far > (radius + SPECULATIVE) * (radius + SPECULATIVE) {
        return;
    }
    let distance = far.sqrt();
    let normal = if distance > SAME_PLACE * radius {
        between * (1.0 / distance)
    } else {
        Vec3::Y
    };
    let at = (a + normal * radius_a + b - normal * radius_b) * 0.5;
    one(out, normal, at, distance - radius, 0);
}

pub fn capsules(a: &Capsule, b: [Vec3; 2], radius_b: f32, out: &mut LocalManifold) {
    let ((s, t), cross) = closest_and_cross([a.a, a.b], b);
    let (along_a, along_b) = (a.b - a.a, b[1] - b[0]);
    let (on_a, on_b) = (a.a + along_a * s, b[0] + along_b * t);
    let radius = a.radius + radius_b;
    let most = radius + SPECULATIVE;
    let far = (on_b - on_a).length_sq();
    if far > most * most {
        return;
    }
    let (long_a, long_b) = (along_a.length_sq(), along_b.length_sq());
    // Something without length is not parallel to anything.
    let parallel = cross.length_sq() < NEARLY_PARALLEL * NEARLY_PARALLEL * long_a * long_b;

    if far <= SAME_PLACE * radius * radius {
        // The middle lines cross. Out is square to both of them, on the side of the centre.
        let normal = if parallel || cross.length_sq() <= 1e-6 * long_a * long_b {
            let line = if long_a > long_b { along_a } else { along_b };
            line.try_normalize(1e-12).map_or(Vec3::Y, |l| square(l).0)
        } else {
            cross.normalize()
        };
        let centres = (b[0] + b[1] - a.a - a.b).dot(normal);
        let normal = if centres < 0.0 { -normal } else { normal };
        let at = (on_a + on_b + normal * (a.radius - radius_b)) * 0.5;
        one(out, normal, at, far.sqrt() - radius, 0);
        return;
    }

    if parallel {
        // Side by side: hold both ends of what they have in common, as long as both are near. With one point it
        // jumps to and fro: pressed at one end they turn until the other one is closer.
        let mut ends = b;
        let (low, high) = (along_a.dot(a.a), along_a.dot(a.b));
        let inside =
            cut(&mut ends, |p| low - along_a.dot(p)) && cut(&mut ends, |p| along_a.dot(p) - high);
        if inside {
            let on = ends.map(|p| closest_on_segment(a.a, a.b, p));
            let ways = [ends[0] - on[0], ends[1] - on[1]];
            let lengths = ways.map(Vec3::length);
            let least = 0.01 * SLOP;
            if lengths.iter().all(|&l| l <= most && l > least)
                && (ends[1] - ends[0]).length_sq() > too_short(b).min(too_short([a.a, a.b]))
                && let Some(normal) =
                    (ways[0] * (1.0 / lengths[0]) + ways[1] * (1.0 / lengths[1])).try_normalize(0.1)
            {
                out.normal = normal;
                for i in 0..2 {
                    out.points[i] = LocalPoint {
                        at: (on[i] + ends[i] + normal * (a.radius - radius_b)) * 0.5,
                        gap: lengths[i] - radius,
                        feature: 1 + i as u32,
                    };
                }
                out.count = 2;
                let nearest = far.sqrt();
                if nearest < lengths[0].min(lengths[1]) - BETWEEN {
                    let at = (on_a + on_b + normal * (a.radius - radius_b)) * 0.5;
                    out.points[2] = LocalPoint {
                        at,
                        gap: nearest - radius,
                        feature: 3,
                    };
                    out.count = 3;
                }
                return;
            }
        }
    }
    balls(on_a, a.radius, on_b, radius_b, out);
}

/// Two points on a capsule that are nearer to each other than this, squared, hold no better than one. A short
/// capsule has to stand on both of its ends all the same.
fn too_short(ends: [Vec3; 2]) -> f32 {
    (0.25 * (ends[1] - ends[0]).length_sq()).min(SLOP * SLOP)
}

/// Cuts off what of a segment is where `outside` is above zero; false if nothing is left. An end
/// that moves keeps its place, so it stays the same feature.
fn cut(ends: &mut [Vec3; 2], outside: impl Fn(Vec3) -> f32) -> bool {
    let (d0, d1) = (outside(ends[0]), outside(ends[1]));
    if d0 > 0.0 && d1 > 0.0 {
        return false;
    }
    if (d0 > 0.0) != (d1 > 0.0) {
        let t = d0 / (d0 - d1);
        let at = ends[0] + (ends[1] - ends[0]) * t;
        ends[usize::from(d1 > 0.0)] = at;
    }
    true
}

/// The same with all sides of a face of a hull.
fn cut_to_face(
    normal: Vec3,
    mut sides: impl Iterator<Item = [Vec3; 2]>,
    ends: &mut [Vec3; 2],
) -> bool {
    sides.all(|[from, to]| {
        let out = (to - from).cross(normal);
        let offset = out.dot(from);
        cut(ends, |p| out.dot(p) - offset)
    })
}

/// Start and end of each edge of a face.
fn sides(hull: &Hull, face: usize) -> impl Iterator<Item = [Vec3; 2]> + '_ {
    let around = hull.around(hull.faces[face]);
    around.map(|e| hull.ends(e as usize).into())
}

/// Whether the foot of `p` on the plane of a face is inside of it.
fn above(hull: &Hull, face: usize, p: Vec3) -> bool {
    let normal = hull.planes[face].normal;
    sides(hull, face).all(|[from, to]| (to - from).cross(normal).dot(p - from) <= 0.0)
}

/// The face that keeps all of `points` farthest away, and how far.
#[inline(always)]
fn best_face<W: Wide, const N: usize>(hull: &Hull, points: [Vec3; N]) -> (usize, f32) {
    let mut best = Largest::<W>::new();
    for (i, planes) in hull.wide_planes.iter().enumerate() {
        let mut least = heights(planes, Wide3::<W>::all(points[0]));
        for &p in &points[1..] {
            least = least.min(heights(planes, Wide3::all(p)));
        }
        best.add(i, least);
    }
    let (face, far) = best.end();
    (face.min(hull.planes.len() - 1), far)
}

/// The edge of a hull that is closest to a segment outside of it.
#[inline(always)]
fn closest_edge<W: Wide>(hull: &Hull, ends: [Vec3; 2]) -> Nearest {
    let start = Wide3::<W>::all(ends[0]);
    let way = Wide3::<W>::all(ends[1] - ends[0]);
    let none = W::zero();
    let whole = way.dot(way).max(W::all(f32::MIN_POSITIVE));
    let mut best = Largest::<W>::new();
    for (i, edges) in hull.wide_edges.iter().enumerate() {
        let (along, length) = (three::<W>(&edges.along), W::from_array(edges.length));
        let r = three::<W>(&edges.from) - start;
        let (both, on_edge, on_way) = (along.dot(way), along.dot(r), way.dot(r));
        // First where the endless lines are closest, or anywhere if they never cross. Then the best
        // place on the segment for that, and the best on the edge for that one.
        let cross = along.cross(way);
        let across = cross.dot(cross);
        let s = W::all(1e-12)
            .mul(whole)
            .less(across)
            .pick(cross.dot(way.cross(r)).div(across), none)
            .max(none)
            .min(length);
        let t = both.mul_add(s, on_way).div(whole);
        let t = t.max(none).min(W::all(1.0));
        let s = both.mul(t).sub(on_edge).max(none).min(length);
        let apart = r + along * s - way * t;
        best.add(i, apart.dot(apart).neg());
    }
    let edge = (2 * best.end().0).min(hull.edges.len() - 2);
    let (on, off) = between_edge(hull, edge, ends);
    Nearest::Edge(edge, on, off)
}

/// The closest points of one edge and a segment. An end of the edge comes out bit for bit.
fn between_edge(hull: &Hull, edge: usize, ends: [Vec3; 2]) -> (Vec3, Vec3) {
    let (p, q) = hull.ends(edge);
    let (s, t) = closest_of_segments([p, q], ends);
    let on = if s < 1.0 { p + (q - p) * s } else { q };
    (on, ends[0] + (ends[1] - ends[0]) * t)
}

// What is outside of a hull is closest either to the inside of a face or to an edge (whose ends are
// the corners). In the first case the plane of that face keeps it as far away as it is, and no plane
// can keep it farther. So the face is the one that `best_face` finds, and if that one is not below
// it, it is an edge.
//
// Whether a face or an edge is the closest can be told from what is right beside it. So the one of the
// last step is tried first, and if it still is, that is not almost the answer but the answer.

/// What of a hull is closest to something outside of it.
#[derive(Debug, Clone, Copy)]
enum Nearest {
    /// So far below, or apart by at least that much.
    Face(usize, f32),
    /// The points on both that are closest.
    Edge(usize, Vec3, Vec3),
}

/// What was nearest in the last step, if it still is or shows that they are farther apart than `most`.
fn still_nearest(hull: &Hull, ends: [Vec3; 2], most: f32, cache: &Cache) -> Option<Nearest> {
    let Cache::Axis { kind, a, .. } = *cache else {
        return None;
    };
    let i = usize::from(a);
    match kind {
        AxisKind::FaceA if i < hull.planes.len() => {
            let far = ends.map(|p| hull.planes[i].distance(p));
            let lower = usize::from(far[1] < far[0]);
            let is = far[lower] > most || far[lower] > 0.0 && above(hull, i, ends[lower]);
            is.then_some(Nearest::Face(i, far[lower]))
        }
        AxisKind::Edges if i + 1 < hull.edges.len() => {
            let (on, off) = between_edge(hull, i, ends);
            let way = off - on;
            let past = match corner_at(hull, i, on) {
                Some(edge) => past_corner(hull, edge, way),
                None => past_edge(hull, i, way),
            };
            let outside = way.length_sq() > SAME_PLACE * SAME_PLACE;
            (outside && past).then_some(Nearest::Edge(i, on, off))
        }
        _ => None,
    }
}

fn remember(cache: &mut Cache, nearest: Nearest) {
    let (kind, a) = match nearest {
        Nearest::Face(face, _) => (AxisKind::FaceA, face),
        Nearest::Edge(edge, ..) => (AxisKind::Edges, edge),
    };
    *cache = Cache::Axis {
        kind,
        a: a as u8,
        b: 0,
        gap: 0.0,
        lowest: 0.0,
    };
}

/// The half of an edge that starts at `on`, if that is one of its ends.
fn corner_at(hull: &Hull, edge: usize, on: Vec3) -> Option<usize> {
    let (from, to) = hull.ends(edge);
    if on == from {
        Some(edge)
    } else {
        (on == to).then_some(edge ^ 1)
    }
}

/// Whether what lies `way` from the inside of an edge is above neither of the faces beside it.
fn past_edge(hull: &Hull, edge: usize, way: Vec3) -> bool {
    [edge, edge ^ 1].iter().all(|&e| {
        let (from, to) = hull.ends(e);
        hull.normal_beside(e).cross(to - from).dot(way) <= 0.0
    })
}

/// Whether what lies `way` from the corner where `edge` starts is beside none of the edges there.
fn past_corner(hull: &Hull, edge: usize, way: Vec3) -> bool {
    edges_at(hull, edge).all(|e| {
        let (from, to) = hull.ends(e);
        (to - from).dot(way) <= 0.0
    })
}

/// All half-edges that start where this one does.
fn edges_at(hull: &Hull, edge: usize) -> impl Iterator<Item = usize> + '_ {
    let mut next = Some(edge);
    std::iter::from_fn(move || {
        let e = next?;
        let after = usize::from(hull.edges[e ^ 1].next);
        next = (after != edge).then_some(after);
        Some(e)
    })
}

/// The face beside `on`, on an edge, that looks most along `way`.
fn face_beside(hull: &Hull, edge: usize, on: Vec3, way: Vec3) -> usize {
    let mut best = (f32::NEG_INFINITY, 0);
    let mut see = |e: usize| {
        let along = hull.normal_beside(e).dot(way);
        if along > best.0 {
            best = (along, usize::from(hull.edges[e].face));
        }
    };
    match corner_at(hull, edge, on) {
        Some(from) => edges_at(hull, from).for_each(&mut see),
        None => [edge, edge ^ 1].into_iter().for_each(&mut see),
    }
    best.1
}

on_widest! {
    pub fn hull_sphere(
        hull: &Hull, centre: Vec3, radius: f32, cache: &mut Cache, out: &mut LocalManifold,
    ) = hull_sphere_wide;
}

#[inline(always)]
pub fn hull_sphere_wide<W: Wide>(
    hull: &Hull,
    centre: Vec3,
    radius: f32,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    if let Some(half) = hull.cube {
        let on = centre.max(-half).min(half);
        if (centre - on).length_sq() > SAME_PLACE * SAME_PLACE * (1.0 + radius * radius) {
            balls(on, 0.0, centre, radius, out);
            return;
        }
    }
    let most = radius + SPECULATIVE;
    let nearest = still_nearest(hull, [centre; 2], most, cache).unwrap_or_else(|| {
        let (face, far) = best_face::<W, 1>(hull, [centre]);
        let beside = far > 0.0 && far <= most && !above(hull, face, centre);
        let nearest = if beside {
            closest_edge::<W>(hull, [centre; 2])
        } else {
            Nearest::Face(face, far)
        };
        remember(cache, nearest);
        nearest
    });
    let (face, far) = match nearest {
        Nearest::Face(face, far) => (face, far),
        Nearest::Edge(edge, on, _) => {
            if (centre - on).length_sq() > SAME_PLACE * SAME_PLACE {
                balls(on, 0.0, centre, radius, out);
                return;
            }
            (usize::from(hull.edges[edge].face), 0.0)
        }
    };
    if far > most {
        return;
    }
    let normal = hull.planes[face].normal;
    let at = centre - normal * (0.5 * (far + radius));
    one(out, normal, at, far - radius, 0);
}

on_widest! {
    pub fn hull_capsule(
        hull: &Hull, ends: [Vec3; 2], radius: f32, cache: &mut Cache, out: &mut LocalManifold,
    ) = hull_capsule_wide;
}

#[inline(always)]
pub fn hull_capsule_wide<W: Wide>(
    hull: &Hull,
    ends: [Vec3; 2],
    radius: f32,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    let most = radius + SPECULATIVE;
    if let Some(nearest) = still_nearest(hull, ends, most, cache) {
        return beside(hull, ends, radius, nearest, out);
    }
    let (face, far) = best_face::<W, 2>(hull, ends);
    remember(cache, Nearest::Face(face, far));
    if far > most {
        return;
    }
    // Outside of the hull if a plane says so, or one through an edge and along the capsule.
    let (mut normal, mut edge, mut apart) = (hull.planes[face].normal, None, far);
    if far <= 0.0
        && let Some((n, e, gap)) = best_edge::<W>(hull, ends)
        && gap > far + if gap > 0.0 { 0.0 } else { 0.1 * SLOP }
    {
        (normal, edge, apart) = (n, Some(e), gap);
    }
    if apart > most {
        return;
    }
    if apart > 0.0 {
        let far = ends.map(|p| hull.planes[face].distance(p));
        let lower = ends[usize::from(far[1] < far[0])];
        let nearest = if edge.is_some() || !above(hull, face, lower) {
            closest_edge::<W>(hull, ends)
        } else {
            Nearest::Face(face, apart)
        };
        remember(cache, nearest);
        return beside(hull, ends, radius, nearest, out);
    }
    // Its middle line is inside. Out through the face or past the edge, whichever is shorter; through
    // the face if both are about the same, because that gives two points.
    let through_face = on_face(hull, face, ends, radius, SPECULATIVE, out);
    if let Some(edge) = edge {
        let clipped = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
        if !through_face || apart - radius > clipped + SLOP {
            let (on, off) = between_edge(hull, edge, ends);
            one(
                out,
                normal,
                (on + off - normal * radius) * 0.5,
                apart - radius,
                0,
            );
        }
    } else if !through_face {
        let lower = ends[usize::from(normal.dot(ends[1]) < normal.dot(ends[0]))];
        let at = lower - normal * (0.5 * (far + radius));
        one(out, normal, at, far - radius, 0);
    }
}

/// The points of a capsule whose middle line is outside of the hull, once it is known what is nearest.
#[inline(always)]
fn beside(hull: &Hull, ends: [Vec3; 2], radius: f32, nearest: Nearest, out: &mut LocalManifold) {
    let most = radius + SPECULATIVE;
    match nearest {
        Nearest::Face(face, far) => {
            if far > most || on_face(hull, face, ends, radius, SPECULATIVE, out) {
                return;
            }
            // Standing on an end, perhaps so near the side of the face that rounding cut it off.
            let plane = &hull.planes[face];
            let lower = ends[usize::from(plane.distance(ends[1]) < plane.distance(ends[0]))];
            let at = lower - plane.normal * (0.5 * (far + radius));
            one(out, plane.normal, at, far - radius, 0);
        }
        Nearest::Edge(edge, on, off) => {
            let way = off - on;
            let length = way.length();
            if length > most {
                return;
            }
            let normal = if length > SAME_PLACE {
                way * (1.0 / length)
            } else {
                hull.normal_beside(edge)
            };
            // Lying on a face with the end beyond its edge is still lying on it.
            let below = face_beside(hull, edge, on, normal);
            if hull.planes[below].normal.dot(normal) < 0.998
                || !on_face(hull, below, ends, radius, length - radius + SLOP, out)
            {
                let at = (on + off - normal * radius) * 0.5;
                one(out, normal, at, length - radius, 0);
            }
        }
    }
}

/// [`lying`] for a face of a small hull.
fn on_face(
    hull: &Hull,
    face: usize,
    ends: [Vec3; 2],
    radius: f32,
    most: f32,
    out: &mut LocalManifold,
) -> bool {
    let plane = &hull.planes[face];
    lying(plane, sides(hull, face), ends, radius, most, out)
}

/// Two points where the part of a capsule above a face starts and ends. False if one point does as
/// well, or the gap of both is more than `most`.
pub fn lying(
    plane: &Plane,
    sides: impl Iterator<Item = [Vec3; 2]>,
    ends: [Vec3; 2],
    radius: f32,
    most: f32,
    out: &mut LocalManifold,
) -> bool {
    let mut cut = ends;
    if !cut_to_face(plane.normal, sides, &mut cut) {
        return false;
    }
    let gaps = cut.map(|p| plane.distance(p) - radius);
    if gaps[0].min(gaps[1]) > most {
        return false;
    }
    // Standing on one end, the other is of no use before the points are found anew.
    if gaps[0].max(gaps[1]) > SPECULATIVE + RECYCLE_DISTANCE
        || (cut[1] - cut[0]).length_sq() < too_short(ends)
    {
        return false;
    }
    out.normal = plane.normal;
    for i in 0..2 {
        out.points[i] = LocalPoint {
            at: cut[i] - plane.normal * (0.5 * gaps[i] + radius),
            gap: gaps[i],
            feature: 1 + i as u32,
        };
    }
    out.count = 2;
    true
}

/// The edge that keeps a segment farthest away, along a way that is square to both: that way, the
/// edge and how far.
#[inline(always)]
fn best_edge<W: Wide>(hull: &Hull, ends: [Vec3; 2]) -> Option<(Vec3, usize, f32)> {
    let along = ends[1] - ends[0];
    let least = W::all(PARALLEL_EDGES * PARALLEL_EDGES * along.length_sq());
    let (along, start) = (Wide3::<W>::all(along), Wide3::<W>::all(ends[0]));
    let mut best = Largest::<W>::new();
    for (i, edges) in hull.wide_edges.iter().enumerate() {
        let (u, v) = (three::<W>(&edges.left[..3]), three::<W>(&edges.right[..3]));
        let (cu, cv) = (u.dot(along), v.dot(along));
        // Only a way between the normals of the edge's two faces leads out past it.
        let past = cu.mul(cv).less(W::zero());
        let past = past.and(least.less(cu.mul(cu).max(cv.mul(cv))));
        if past.bits() == 0 {
            continue;
        }
        let way = u + (v - u) * cu.div(cu.sub(cv));
        let gap = way.dot(start - three(&edges.from)).div(way.dot(way).sqrt());
        best.add(i, past.pick(gap, W::all(f32::NEG_INFINITY)));
    }
    let (edge, far) = best.end();
    if far == f32::NEG_INFINITY {
        return None;
    }
    let edge = (2 * edge).min(hull.edges.len() - 2);
    let normal = |e: usize| hull.planes[hull.edges[e].face as usize].normal;
    let (u, v) = (normal(edge), normal(edge + 1));
    let along = ends[1] - ends[0];
    let (cu, cv) = (u.dot(along), v.dot(along));
    Some(((u + (v - u) * (cu / (cu - cv))).normalize(), edge, far))
}
