//! Hull against hull: the axis, then the points.

use super::axis::{Axis, Between, Found, edge_axis, face_axis, search};
use super::clip::{clipped, part};
use super::one;
use crate::hull::Hull;
use crate::manifold::{AxisKind, Cache, LocalManifold};
use crate::math::{Pose, Vec3};
use crate::simd::{Wide, on_widest};
use crate::tuning::{SLOP, SPECULATIVE};

/// Overlap from which on the best axis is searched in every step.
pub const DEEP: f32 = 2.0 * SPECULATIVE;

/// A corner that lies this much deeper than the points, but beside the face they are on, shows that a face
/// of the last step is no longer where the two touch: they tip over its edge.
pub const BESIDE: f32 = 2.0 * SLOP;

/// What to do where the deepest corner lies beside the face, so that the points on it are not quite as
/// deep as the hulls are in each other between two edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    /// The points, unless they are much less deep: what rests on four stands better than on one.
    Points,
    /// The edges: the hulls stand in for something round, which is turned by the way out.
    WayOut,
}

on_widest! {
    pub fn hull_hull(
        a: &Hull, b: &Hull, b_in_a: &Pose, prefer: Prefer, cache: &mut Cache, out: &mut LocalManifold,
    ) = hull_hull_wide;
}

#[inline(always)]
pub fn hull_hull_wide<W: Wide>(
    a: &Hull,
    b: &Hull,
    b_in_a: &Pose,
    prefer: Prefer,
    cache: &mut Cache,
    out: &mut LocalManifold,
) {
    let between = Between::new(b_in_a);
    if let Cache::Axis {
        kind,
        a: on_a,
        b: on_b,
        gap,
        ..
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
    let mut least = face_points::<W>(a, b, &between, &face, out);
    if let Some(gap) = least {
        remember(cache, &face, gap);
    }
    // Points on a face are better than one between two edges as long as they are about as deep.
    let better = |edges: &Axis| match least {
        None => edges.gap > face.gap,
        Some(least) if edges.gap > least + SLOP => true,
        Some(least) => {
            let beside = least >= face.gap + SLOP && edges.gap > face.gap + SLOP;
            beside && (prefer == Prefer::WayOut || least > edges.gap.min(0.0) + SLOP)
        }
    };
    if let Some(edges) = edges
        && better(&edges)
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
        lowest: axis.gap,
    };
}

/// Tries the axis of the last step alone. True if that is enough: they are apart along it, or their
/// points on it are about as deep as they were. Deep inside each other they may have come closer to
/// another way out meanwhile, so then it never is.
///
/// The points alone do not tell how deep that is. What tips over the edge of a face has points at the
/// edge that stay as they were, while a corner beside the face goes down and down. Box3D does not ask
/// for that, and has things resting 0.2 m in each other in heaps.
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
        AxisKind::FaceA if on_a < a.planes.len() => face_axis::<W>(a, b, between, on_a),
        AxisKind::FaceB if on_b < b.planes.len() => {
            let axis = face_axis::<W>(b, a, &between.flipped(), on_b);
            Axis {
                kind,
                normal: -between.turn.mul_vec3(axis.normal),
                gap: axis.gap,
                a: axis.b,
                b: on_b,
            }
        }
        AxisKind::Edges => match edge_axis(a, b, between, on_a, on_b) {
            Some(axis) => axis,
            None => return false,
        },
        // Of another shape than this one has become.
        _ => return false,
    };
    if axis.gap > SPECULATIVE {
        return true;
    }
    let least = if kind == AxisKind::Edges {
        edge_point(a, b, between, &axis, out)
    } else {
        face_points::<W>(a, b, between, &axis, out)
    };
    least.is_some_and(|least| {
        (least - was).abs() < SLOP && least > -DEEP && axis.gap > least - BESIDE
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
    let cross = along_a.cross(along_b);
    let across = cross.length_sq();
    if across <= 0.0 {
        return None;
    }
    let s = cross.dot(along_b.cross(r)) / across;
    let t = cross.dot(along_a.cross(r)) / across;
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

/// The points on a face of one hull: the part of the most opposite face of the other hull that lies
/// above it. None if nothing does; otherwise the least gap.
#[inline(always)]
fn face_points<W: Wide>(
    a: &Hull,
    b: &Hull,
    between: &Between,
    axis: &Axis,
    out: &mut LocalManifold,
) -> Option<f32> {
    if axis.kind == AxisKind::FaceB {
        let flipped = between.flipped();
        let faces = (axis.b, opposite_face(a, -axis.normal, axis.a));
        let least = clipped::<W>(b, a, &flipped, faces, true, out)?;
        out.normal = axis.normal;
        for p in &mut out.points[..out.count] {
            p.at = between.point(p.at);
        }
        Some(least)
    } else {
        let normal = between.back.mul_vec3(axis.normal);
        let faces = (axis.a, opposite_face(b, normal, axis.b));
        clipped::<W>(a, b, between, faces, false, out)
    }
}

/// The face of `hull` that looks most against `normal`, of those next to the flattest edge at
/// `corner`. A wedge standing on its edge needs that: its steep faces are no less opposite than the
/// one that lies on the ground.
#[inline(always)]
pub(crate) fn opposite_face(hull: &Hull, normal: Vec3, corner: usize) -> usize {
    if hull.cube.is_some() {
        // Of a box it is the one that looks most against it.
        let size = normal.abs();
        let axis = if size.x >= size.y && size.x >= size.z {
            0
        } else {
            1 + usize::from(size.y < size.z)
        };
        return 2 * axis + usize::from(normal.to_array()[axis] < 0.0);
    }
    let first = hull.starts[corner] as usize;
    let from = hull.corners[corner];
    // The square of the sine of each slope as a fraction: how far up, over how long.
    let (mut flattest, mut least) = (first, (f32::MAX, 1.0));
    let mut edge = first;
    loop {
        let along = hull.corners[hull.edges[edge ^ 1].from as usize] - from;
        let up = along.dot(normal);
        let slope = (up * up, along.length_sq());
        if slope.0 * least.1 < least.0 * slope.1 {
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
