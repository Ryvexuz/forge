//! Hull against hull: the axis, then the points.

use super::axis::{Axis, Between, Found, farthest, search};
use super::one;
use crate::hull::Hull;
use crate::manifold::{AxisKind, Cache, Feature, LocalManifold, LocalPoint};
use crate::math::{Pose, Vec3, square};
use crate::simd::{Wide, on_widest};
use crate::tuning::{PARALLEL_EDGES, POINTS, SLOP, SPECULATIVE};

/// Overlap from which on the best axis is searched in every step.
const DEEP: f32 = 2.0 * SPECULATIVE;

on_widest! {
    pub fn hull_hull(a: &Hull, b: &Hull, b_in_a: &Pose, cache: &mut Cache, out: &mut LocalManifold)
        = hull_hull_wide;
}

#[inline(always)]
fn hull_hull_wide<W: Wide>(
    a: &Hull,
    b: &Hull,
    b_in_a: &Pose,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    let between = Between::new(b_in_a);
    if let Cache::Axis {
        kind,
        a: on_a,
        b: on_b,
        gap,
    } = *cache
        && again::<W>(
            a,
            b,
            &between,
            (kind, on_a as usize, on_b as usize),
            gap,
            out,
        )
    {
        return;
    }
    out.count = 0;
    *cache = Cache::Nothing;
    let (face, edges) = match search::<W>(a, b, &between) {
        Found::Apart(axis) => {
            remember(cache, &axis, axis.gap);
            return;
        }
        Found::Near { face, edges } => (face, edges),
    };
    let mut least = face_points(a, b, &between, &face, out);
    if let Some(gap) = least {
        remember(cache, &face, gap);
    }
    if let Some(edges) = edges
        && edges.gap > least.map_or(face.gap, |least| least + SLOP)
        && let Some(gap) = edge_point(a, b, &between, &edges, out)
    {
        remember(cache, &edges, gap);
        least = Some(gap);
    }
    if least.is_none() && face.gap < 0.0 && edges.is_none_or(|edges| edges.gap < 0.0) {
        // They do overlap, so never let them pass because rounding clipped everything away.
        let corner = match face.kind {
            AxisKind::FaceB => a.corners[face.a] + face.normal * (0.5 * face.gap),
            _ => between.point(b.corners[face.b]) - face.normal * (0.5 * face.gap),
        };
        one(out, face.normal, corner, face.gap, 0);
    }
}

fn remember(cache: &mut Cache, axis: &Axis, gap: f32) {
    *cache = Cache::Axis {
        kind: axis.kind,
        a: axis.a as u8,
        b: axis.b as u8,
        gap,
    };
}

/// Tries the axis of the last step alone. True if that is enough: they are apart along it, or their
/// points on it are about as deep as they were. Deep inside each other they may have come closer to
/// another way out meanwhile, so then it never is.
#[inline(always)]
fn again<W: Wide>(
    a: &Hull,
    b: &Hull,
    between: &Between,
    (kind, on_a, on_b): (AxisKind, usize, usize),
    was: f32,
    out: &mut LocalManifold,
) -> bool {
    let axis = match kind {
        AxisKind::FaceA => {
            let Some(plane) = a.planes.get(on_a) else {
                return false;
            };
            let (corner, far) = farthest::<W>(b, between.back.mul_vec3(-plane.normal));
            Axis {
                kind,
                normal: plane.normal,
                gap: plane.normal.dot(between.at) - plane.offset - far,
                a: on_a,
                b: corner,
            }
        }
        AxisKind::FaceB => {
            let Some(plane) = b.planes.get(on_b) else {
                return false;
            };
            let normal = -between.turn.mul_vec3(plane.normal);
            let (corner, far) = farthest::<W>(a, normal);
            Axis {
                kind,
                normal,
                gap: normal.dot(between.at) - plane.offset - far,
                a: corner,
                b: on_b,
            }
        }
        AxisKind::Edges => match edge_axis(a, b, between, on_a, on_b) {
            Some(axis) => axis,
            None => return false,
        },
    };
    if axis.gap > SPECULATIVE {
        return true;
    }
    let least = if kind == AxisKind::Edges {
        edge_point(a, b, between, &axis, out)
    } else {
        face_points(a, b, between, &axis, out)
    };
    least.is_some_and(|least| (least - was).abs() < SLOP && least > -DEEP)
}

/// The way past two edges, if there still is one.
#[inline(always)]
fn edge_axis(a: &Hull, b: &Hull, between: &Between, on_a: usize, on_b: usize) -> Option<Axis> {
    if on_a + 1 >= a.edges.len() || on_b + 1 >= b.edges.len() {
        return None;
    }
    let normal_a = |e: usize| a.planes[a.edges[e].face as usize].normal;
    let normal_b = |e: usize| {
        between
            .turn
            .mul_vec3(b.planes[b.edges[e].face as usize].normal)
    };
    let (from_a, to_a) = a.ends(on_a);
    let (from_b, to_b) = b.ends(on_b);
    let along_a = to_a - from_a;
    let along_b = between.turn.mul_vec3(to_b - from_b);
    let (c, d) = (-normal_b(on_b), -normal_b(on_b + 1));
    let (cba, dba) = (c.dot(along_a), d.dot(along_a));
    let (adc, bdc) = (
        -normal_a(on_a).dot(along_b),
        -normal_a(on_a + 1).dot(along_b),
    );
    let least = PARALLEL_EDGES * PARALLEL_EDGES * along_a.length_sq();
    if cba * dba >= 0.0
        || adc * bdc >= 0.0
        || cba * bdc >= 0.0
        || (cba * cba).max(dba * dba) <= least
    {
        return None;
    }
    let normal = (c + (d - c) * (cba / (cba - dba))).normalize();
    Some(Axis {
        kind: AxisKind::Edges,
        normal,
        gap: normal.dot(between.point(from_b) - from_a),
        a: on_a,
        b: on_b,
    })
}

/// Where the two edges pass each other. None if they do so beyond their ends.
#[inline(always)]
fn edge_point(
    a: &Hull,
    b: &Hull,
    between: &Between,
    axis: &Axis,
    out: &mut LocalManifold,
) -> Option<f32> {
    let (from_a, to_a) = a.ends(axis.a);
    let (from_b, to_b) = b.ends(axis.b);
    let along_a = to_a - from_a;
    let (from_b, along_b) = (between.point(from_b), between.turn.mul_vec3(to_b - from_b));
    let r = from_a - from_b;
    let (aa, ab, bb) = (
        along_a.length_sq(),
        along_a.dot(along_b),
        along_b.length_sq(),
    );
    let (ar, br) = (along_a.dot(r), along_b.dot(r));
    let under = aa * bb - ab * ab;
    if under <= 0.0 {
        return None;
    }
    let s = (ab * br - ar * bb) / under;
    let t = (aa * br - ab * ar) / under;
    if !(0.0..=1.0).contains(&s) || !(0.0..=1.0).contains(&t) {
        return None;
    }
    let (on_a, on_b) = (from_a + along_a * s, from_b + along_b * t);
    let gap = axis.normal.dot(on_b - on_a);
    // Tells it from the corners of faces, where at least one of the parts belongs to the second.
    let feature = part(false, axis.a) << 16 | part(true, axis.b);
    one(out, axis.normal, (on_a + on_b) * 0.5, gap, feature);
    Some(gap)
}

/// A corner of the polygon that is left of a face. It lies between two edges, each of one of the
/// hulls, and their names together make its feature.
#[derive(Clone, Copy, Default)]
struct Corner {
    at: Vec3,
    gap: f32,
    /// The edges of the polygon that end and begin here, see [`part`].
    into: Feature,
    away: Feature,
}

/// One half of a feature: an edge of the first or the second hull.
#[inline(always)]
fn part(of_second: bool, edge: usize) -> Feature {
    (of_second as u32) << 8 | edge as u32
}

/// The points on a face of one hull: the part of the most opposite face of the other hull that lies
/// above it. None if nothing does; otherwise the least gap.
#[inline(always)]
fn face_points(
    a: &Hull,
    b: &Hull,
    between: &Between,
    axis: &Axis,
    out: &mut LocalManifold,
) -> Option<f32> {
    if axis.kind == AxisKind::FaceB {
        let least = clipped(b, a, &between.flipped(), axis.b, axis.a, true, out)?;
        out.normal = axis.normal;
        for p in &mut out.points[..out.count] {
            p.at = between.point(p.at);
        }
        Some(least)
    } else {
        clipped(a, b, between, axis.a, axis.b, false, out)
    }
}

/// `base` has the face, `top` stands on it with the corner `lowest`. `flip` if `base` is the second
/// of the pair.
#[inline(always)]
fn clipped(
    base: &Hull,
    top: &Hull,
    between: &Between,
    face: usize,
    lowest: usize,
    flip: bool,
    out: &mut LocalManifold,
) -> Option<f32> {
    let normal = base.planes[face].normal;
    let opposite = opposite_face(top, between.back.mul_vec3(normal), lowest);
    let sides = |hull: &Hull, face: usize| {
        let first = hull.faces[face];
        let (mut e, mut n) = (hull.edges[first as usize].next, 1);
        while e != first {
            (e, n) = (hull.edges[e as usize].next, n + 1);
        }
        n
    };
    // Each side of one can add a corner to the other.
    let most = sides(base, face) + sides(top, opposite);
    let faces = (face, opposite);
    if most <= 12 {
        clip::<12>(base, top, between, faces, flip, out)
    } else if most <= 40 {
        clip::<40>(base, top, between, faces, flip, out)
    } else {
        clip::<192>(base, top, between, faces, flip, out)
    }
}

/// The face of `hull` that looks most against `normal`, of those next to the flattest edge at
/// `corner`. A wedge standing on its edge needs that: its steep faces are no less opposite than the
/// one that lies on the ground.
#[inline(always)]
fn opposite_face(hull: &Hull, normal: Vec3, corner: usize) -> usize {
    let first = hull.starts[corner] as usize;
    let from = hull.corners[corner];
    let (mut flattest, mut least) = (first, f32::MAX);
    let mut edge = first;
    loop {
        let along = hull.corners[hull.edges[edge ^ 1].from as usize] - from;
        // The square of the sine of its slope, with its sign lost.
        let up = along.dot(normal);
        let slope = up * up / along.length_sq();
        if slope < least {
            (flattest, least) = (edge, slope);
        }
        edge = hull.edges[edge ^ 1].next as usize;
        if edge == first {
            break;
        }
    }
    let (f, g) = (
        hull.edges[flattest].face as usize,
        hull.edges[flattest ^ 1].face as usize,
    );
    if hull.planes[f].normal.dot(normal) < hull.planes[g].normal.dot(normal) {
        f
    } else {
        g
    }
}

#[inline(always)]
fn clip<const N: usize>(
    base: &Hull,
    top: &Hull,
    between: &Between,
    (face, opposite): (usize, usize),
    flip: bool,
    out: &mut LocalManifold,
) -> Option<f32> {
    let plane = base.planes[face];
    let mut from = [Corner::default(); N];
    let mut to = [Corner::default(); N];
    let mut count = 0;
    let first = top.faces[opposite];
    let mut edge = first;
    loop {
        let next = top.edges[edge as usize].next;
        let at = between.point(top.corners[top.edges[next as usize].from as usize]);
        from[count] = Corner {
            at,
            gap: plane.distance(at),
            into: part(!flip, edge as usize),
            away: part(!flip, next as usize),
        };
        count += 1;
        edge = next;
        if edge == first || count == N {
            break;
        }
    }

    let first = base.faces[face];
    let mut edge = first;
    loop {
        let next = base.edges[edge as usize].next;
        let start = base.corners[base.edges[edge as usize].from as usize];
        let end = base.corners[base.edges[next as usize].from as usize];
        // Not of length one, which only the sign and the ratio of two of them would not notice.
        let outward = (end - start).cross(plane.normal);
        let offset = outward.dot(start);
        let outside = |c: &Corner| outward.dot(c.at) - offset;

        let mut kept = 0;
        let mut last = from[count - 1];
        let mut last_out = outside(&last);
        for this in &from[..count] {
            let this_out = outside(this);
            if last_out * this_out < 0.0 && kept < N {
                // Where the polygon crosses this side of the face.
                let t = last_out / (last_out - this_out);
                let at = last.at + (this.at - last.at) * t;
                let side = part(flip, edge as usize);
                to[kept] = Corner {
                    at,
                    gap: plane.distance(at),
                    // It lies on the edge that ran from the one to the other.
                    into: if this_out > 0.0 { this.into } else { side },
                    away: if this_out > 0.0 { side } else { this.into },
                };
                kept += 1;
            }
            if this_out <= 0.0 && kept < N {
                to[kept] = *this;
                kept += 1;
            }
            (last, last_out) = (*this, this_out);
        }
        std::mem::swap(&mut from, &mut to);
        count = kept;
        if count < 3 {
            return None;
        }
        edge = next;
        if edge == first {
            break;
        }
    }

    let corners = &mut from[..count];
    let least = corners.iter().fold(f32::MAX, |m, c| m.min(c.gap));
    if least >= SPECULATIVE {
        return None;
    }
    let count = if count > POINTS {
        most_useful(corners, plane.normal)
    } else {
        count
    };
    out.normal = plane.normal;
    out.count = count;
    for (point, corner) in out.points.iter_mut().zip(&from[..count]) {
        // The same edge pair must give the same feature whichever hull has the face, and seen from the
        // other one the polygon runs the other way around.
        let (first, second) = if flip {
            (corner.away, corner.into)
        } else {
            (corner.into, corner.away)
        };
        *point = LocalPoint {
            at: corner.at - plane.normal * (0.5 * corner.gap),
            gap: corner.gap,
            feature: 1 << 31 | first << 16 | second,
        };
    }
    Some(least)
}

/// Moves up to [`POINTS`] that hold best to the front and says how many: one that is deep and far
/// out, the one farthest from it, the one that makes the largest triangle with them, and the one that
/// adds most to that. Near ones go before those that are still high above the face.
fn most_useful(all: &mut [Corner], normal: Vec3) -> usize {
    // Those that are about as good must not take turns.
    const CLEARLY: f32 = 0.05;
    let middle = all.iter().fold(Vec3::ZERO, |m, c| m + c.at) * (1.0 / all.len() as f32);
    let size = all
        .iter()
        .fold(0f32, |m, c| m.max((c.at - middle).length_sq()));
    // Squares of lengths, and areas. Closer together they would be of no use.
    let least = (SPECULATIVE * SPECULATIVE).min(0.01 * size);
    let near = |c: &Corner| c.gap <= SPECULATIVE;
    let take = |all: &mut [Corner], at: usize, score: &dyn Fn(&Corner) -> f32| {
        for only_near in [true, false] {
            let (mut best, mut most) = (None, if at == 0 { f32::MIN } else { least });
            for (i, corner) in all.iter().enumerate().skip(at) {
                if near(corner) == only_near {
                    let score = score(corner);
                    if score > most + CLEARLY * most.abs() {
                        (best, most) = (Some(i), score);
                    }
                }
            }
            if let Some(best) = best {
                all.swap(at, best);
                return true;
            }
        }
        false
    };
    let side = square(normal).0;
    let mut count = 0;
    count += usize::from(take(all, 0, &|c| (c.at - middle).dot(side) - c.gap));
    let a = all[0].at;
    if !take(all, 1, &|c| {
        let d = c.at - a;
        let up = d.dot(normal);
        d.length_sq() - up * up + 4.0 * c.gap.min(0.0) * c.gap.min(0.0)
    }) {
        return count;
    }
    count += 1;
    let b = all[1].at;
    let area = |p: Vec3, q: Vec3, r: Vec3| normal.dot((q - p).cross(r - p));
    if !take(all, 2, &|c| area(a, b, c.at).abs()) {
        return count;
    }
    count += 1;
    let c = all[2].at;
    let sign = if area(a, b, c) < 0.0 { -1.0 } else { 1.0 };
    count += usize::from(take(all, 3, &|p| {
        let p = p.at;
        // How much lies outside of each side of the triangle.
        let outside = [area(b, a, p), area(c, b, p), area(a, c, p)];
        outside.iter().fold(f32::MIN, |m, &o| m.max(sign * o))
    }));
    count
}
