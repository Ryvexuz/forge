//! Spheres and capsules, with each other and with hulls.

use super::{closest_of_segments, closest_on_segment, one};
use crate::hull::Hull;
use crate::manifold::{LocalManifold, LocalPoint};
use crate::math::{Vec3, square};
use crate::shape::Capsule;
use crate::tuning::{PARALLEL_EDGES, RECYCLE_DISTANCE, SLOP, SPECULATIVE};

/// Closer than this the way between two points says nothing.
const SAME_PLACE: f32 = 1e-6;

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
    let (s, t) = closest_of_segments([a.a, a.b], b);
    let (along_a, along_b) = (a.b - a.a, b[1] - b[0]);
    let (on_a, on_b) = (a.a + along_a * s, b[0] + along_b * t);
    let radius = a.radius + radius_b;
    let most = radius + SPECULATIVE;
    let far = (on_b - on_a).length_sq();
    if far > most * most {
        return;
    }
    let (long_a, long_b) = (along_a.length_sq(), along_b.length_sq());
    let cross = along_a.cross(along_b);
    // Below 3°. Something without length is not parallel to anything.
    let parallel = cross.length_sq() < 0.0025 * long_a * long_b;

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
        // Side by side: hold both ends of what they have in common.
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
                && (ends[1] - ends[0]).length_sq() > SLOP * SLOP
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
                return;
            }
        }
    }
    balls(on_a, a.radius, on_b, radius_b, out);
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
fn cut_to_face(hull: &Hull, face: usize, ends: &mut [Vec3; 2]) -> bool {
    let normal = hull.planes[face].normal;
    sides(hull, face).all(|(from, to)| {
        let out = (to - from).cross(normal);
        let offset = out.dot(from);
        cut(ends, |p| out.dot(p) - offset)
    })
}

/// Start and end of each edge of a face.
fn sides(hull: &Hull, face: usize) -> impl Iterator<Item = (Vec3, Vec3)> {
    let first = hull.faces[face];
    let mut edge = Some(first);
    std::iter::from_fn(move || {
        let e = edge?;
        let next = hull.edges[e as usize].next;
        edge = (next != first).then_some(next);
        Some(hull.ends(e as usize))
    })
}

/// Whether the foot of `p` on the plane of a face is inside of it.
fn above(hull: &Hull, face: usize, p: Vec3) -> bool {
    let normal = hull.planes[face].normal;
    sides(hull, face).all(|(from, to)| (to - from).cross(normal).dot(p - from) <= 0.0)
}

/// The face that keeps all of `points` farthest away, and how far.
fn best_face<const N: usize>(hull: &Hull, points: [Vec3; N]) -> (usize, f32) {
    let (mut best, mut far) = (0, f32::MIN);
    for (i, plane) in hull.planes.iter().enumerate() {
        let least = points
            .iter()
            .fold(f32::MAX, |least, &p| least.min(plane.distance(p)));
        if least > far {
            (best, far) = (i, least);
        }
    }
    (best, far)
}

/// The closest points of a hull's edges and a segment outside of it.
fn closest_edge(hull: &Hull, ends: [Vec3; 2]) -> (Vec3, Vec3) {
    let mut best = (Vec3::ZERO, Vec3::ZERO);
    let mut least = f32::MAX;
    for edge in (0..hull.edges.len()).step_by(2) {
        let (p, q) = hull.ends(edge);
        let (s, t) = closest_of_segments([p, q], ends);
        let (on, off) = (p + (q - p) * s, ends[0] + (ends[1] - ends[0]) * t);
        let far = (off - on).length_sq();
        if far < least {
            (best, least) = ((on, off), far);
        }
    }
    best
}

// What is outside of a hull is closest either to the inside of a face or to an edge (whose ends are
// the corners). In the first case the plane of that face keeps it as far away as it is, and no plane
// can keep it farther. So the face is the one that `best_face` finds, and if that one is not below
// it, it is an edge.

pub fn hull_sphere(hull: &Hull, centre: Vec3, radius: f32, out: &mut LocalManifold) {
    let (face, far) = best_face(hull, [centre]);
    if far > radius + SPECULATIVE {
        return;
    }
    let normal = hull.planes[face].normal;
    if far > 0.0 && !above(hull, face, centre) {
        let (on, _) = closest_edge(hull, [centre; 2]);
        let way = centre - on;
        if way.length_sq() > SAME_PLACE * SAME_PLACE {
            balls(on, 0.0, centre, radius, out);
            return;
        }
    }
    let at = centre - normal * (0.5 * (far + radius));
    one(out, normal, at, far - radius, 0);
}

pub fn hull_capsule(hull: &Hull, ends: [Vec3; 2], radius: f32, out: &mut LocalManifold) {
    let most = radius + SPECULATIVE;
    let (face, far) = best_face(hull, ends);
    if far > most {
        return;
    }
    // Outside of the hull if a plane says so, or one through an edge and along the capsule.
    let (mut normal, mut edge, mut apart) = (hull.planes[face].normal, None, far);
    if far <= 0.0
        && let Some((n, e, gap)) = best_edge(hull, ends)
        && gap > far + if gap > 0.0 { 0.0 } else { 0.1 * SLOP }
    {
        (normal, edge, apart) = (n, Some(e), gap);
    }
    if apart > 0.0 {
        let lower = ends[usize::from(
            hull.planes[face].distance(ends[1]) < hull.planes[face].distance(ends[0]),
        )];
        if edge.is_some() || !above(hull, face, lower) {
            let (on, off) = closest_edge(hull, ends);
            let way = off - on;
            let length = way.length();
            if length > most {
                return;
            }
            if length > SAME_PLACE {
                normal = way * (1.0 / length);
            }
            // Lying on a face with the end beyond its edge is still lying on it.
            let below = hull.support_face(normal);
            if hull.planes[below].normal.dot(normal) < 0.998
                || !lying(hull, below, ends, radius, length - radius + SLOP, out)
            {
                one(
                    out,
                    normal,
                    (on + off - normal * radius) * 0.5,
                    length - radius,
                    0,
                );
            }
            return;
        }
        if lying(hull, face, ends, radius, SPECULATIVE, out) {
            return;
        }
        // Standing on an end so near the side of the face that rounding cut it off.
        let at = lower - normal * (0.5 * (apart + radius));
        one(out, normal, at, apart - radius, 0);
        return;
    }
    // Its middle line is inside. Out through the face or past the edge, whichever is shorter; through
    // the face if both are about the same, because that gives two points.
    let through_face = lying(hull, face, ends, radius, SPECULATIVE, out);
    if let Some(edge) = edge {
        let clipped = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
        if !through_face || apart - radius > clipped + SLOP {
            let (p, q) = hull.ends(edge);
            let (s, t) = closest_of_segments([p, q], ends);
            let on = p + (q - p) * s;
            let off = ends[0] + (ends[1] - ends[0]) * t;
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

/// Two points where the part of a capsule above a face starts and ends. False if there is none, or
/// the gap of both is more than `most`.
fn lying(
    hull: &Hull,
    face: usize,
    ends: [Vec3; 2],
    radius: f32,
    most: f32,
    out: &mut LocalManifold,
) -> bool {
    let mut cut = ends;
    if !cut_to_face(hull, face, &mut cut) {
        return false;
    }
    let plane = hull.planes[face];
    let gaps = cut.map(|p| plane.distance(p) - radius);
    if gaps[0].min(gaps[1]) > most {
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
    // Standing on one end, the other is of no use before the points are found anew.
    let lower = usize::from(gaps[1] < gaps[0]);
    if gaps[1 - lower] > SPECULATIVE + RECYCLE_DISTANCE
        || (cut[1] - cut[0]).length_sq() < SLOP * SLOP
    {
        out.points[0] = out.points[lower];
        out.count = 1;
    }
    true
}

/// The edge that keeps a segment farthest away, along a way that is square to both: that way, the
/// edge and how far.
fn best_edge(hull: &Hull, ends: [Vec3; 2]) -> Option<(Vec3, usize, f32)> {
    let along = ends[1] - ends[0];
    let least = PARALLEL_EDGES * PARALLEL_EDGES * along.length_sq();
    let mut best = None;
    let mut far = f32::MIN;
    for edge in (0..hull.edges.len()).step_by(2) {
        let normal = |e: usize| hull.planes[hull.edges[e].face as usize].normal;
        let (u, v) = (normal(edge), normal(edge + 1));
        let (cu, cv) = (u.dot(along), v.dot(along));
        // Only a way between the normals of the edge's two faces leads out past it.
        if cu * cv >= 0.0 || (cu * cu).max(cv * cv) <= least {
            continue;
        }
        let way = (u + (v - u) * (cu / (cu - cv))).normalize();
        let gap = way.dot(ends[0] - hull.ends(edge).0);
        if gap > far {
            (best, far) = (Some((way, edge, gap)), gap);
        }
    }
    best
}
