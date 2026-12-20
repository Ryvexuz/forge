//! Meshlet normal-cone bounds and conservative backface cone culling.
//!
//! [`build_cone`] summarises the facing directions of a meshlet as a [`NormalCone`]: a unit
//! `axis`, the cosine of the half-angle that contains every triangle normal, and an `apex`
//! that lies behind (or on) every triangle plane. [`is_backfacing`] then rejects a meshlet
//! when the eye sits inside the "anti-cone" behind the apex, which guarantees that every
//! triangle in the meshlet faces away from the eye.
//!
//! All intermediate math runs in `f64` and the stored `f32` values are rounded in the
//! conservative direction (the cosine is rounded down and the apex is pushed back along the
//! axis until the stored `f32` apex itself is verified behind every plane), so a `true` result is never contradicted by any triangle. Cones whose spread is at
//! least a hemisphere are stored as never cullable (`cos_half_angle == -1.0`).

use std::fmt;

/// Squared cross-product length below which a triangle is treated as zero-area.
const DEGENERATE_EPS_SQ: f64 = 1e-12;
/// Mean-normal length (relative to the triangle count) below which the axis is undefined.
const ZERO_MEAN_REL: f64 = 1e-6;
/// Cosines this close to one are snapped to exactly one.
const COS_ONE_SNAP: f64 = 1e-12;
/// Extra angular slack (in sine units) required by [`is_backfacing`].
const ANGULAR_SLACK: f64 = 1e-5;
/// Backward apex offset relative to the coordinate magnitude, covering `f32` rounding.
const APEX_MARGIN_REL: f64 = 1e-6;
/// Maximum number of times the rounded apex is pushed back before giving up.
const APEX_MAX_PUSHES: usize = 16;
/// Relative `f64` error allowance when checking the rounded apex against a plane.
const PLANE_EVAL_REL: f64 = 8.0 * f64::EPSILON;

/// Cosine stored for cones that can never be backface culled.
pub const NEVER_CULLABLE_COS: f32 = -1.0;

/// Normal-cone bound of a meshlet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalCone {
    /// Unit cone axis (normalized mean of the triangle unit normals).
    pub axis: [f32; 3],
    /// Cosine of the half-angle containing every triangle normal; `-1.0` when never cullable.
    pub cos_half_angle: f32,
    /// Point lying behind or on every triangle plane of the meshlet.
    pub apex: [f32; 3],
}

impl NormalCone {
    /// Builds a validated cone from raw parts.
    ///
    /// The axis is renormalized, the cosine is clamped to `[-1, 1]` and a non-positive cosine
    /// is stored as [`NEVER_CULLABLE_COS`].
    ///
    /// # Errors
    ///
    /// [`ConeError::NonFinite`] with index 0 (axis), 1 (cosine) or 2 (apex) for NaN/Inf input,
    /// and [`ConeError::ZeroAxis`] when the axis has (near) zero length.
    pub fn new(axis: [f32; 3], cos_half_angle: f32, apex: [f32; 3]) -> Result<Self, ConeError> {
        if !all_finite(axis) {
            return Err(ConeError::NonFinite { index: 0 });
        }
        if !cos_half_angle.is_finite() {
            return Err(ConeError::NonFinite { index: 1 });
        }
        if !all_finite(apex) {
            return Err(ConeError::NonFinite { index: 2 });
        }
        let axis = normalize(to_f64(axis)).ok_or(ConeError::ZeroAxis)?;
        let cos = cos_half_angle.clamp(-1.0, 1.0);
        Ok(Self {
            axis: to_f32(axis),
            cos_half_angle: if cos > 0.0 { cos } else { NEVER_CULLABLE_COS },
            apex,
        })
    }

    /// Returns `true` when the cone is narrow enough (`cos_half_angle > 0`) to ever be culled.
    #[must_use]
    pub fn is_cullable(&self) -> bool {
        self.cos_half_angle > 0.0 && self.cos_half_angle <= 1.0
    }
}

/// Errors reported while building or validating a [`NormalCone`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConeError {
    /// The triangle list is empty.
    Empty,
    /// A position (or cone field for [`NormalCone::new`]) contains NaN or infinity.
    NonFinite {
        /// Offending position index.
        index: usize,
    },
    /// Every triangle is degenerate; `index` is the first degenerate triangle.
    DegenerateTriangle {
        /// Offending triangle index.
        index: usize,
    },
    /// A triangle references a vertex past `positions.len()`.
    IndexOutOfRange {
        /// Offending triangle index.
        index: usize,
    },
    /// The cone axis has zero length.
    ZeroAxis,
}

impl fmt::Display for ConeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "meshlet has no triangles"),
            Self::NonFinite { index } => write!(f, "non-finite value at index {index}"),
            Self::DegenerateTriangle { index } => {
                write!(f, "all triangles are degenerate (first at {index})")
            }
            Self::IndexOutOfRange { index } => {
                write!(f, "triangle {index} references a vertex out of range")
            }
            Self::ZeroAxis => write!(f, "cone axis has zero length"),
        }
    }
}

impl std::error::Error for ConeError {}

/// Unit normal of the counter-clockwise triangle `(a, b, c)`.
///
/// Returns `None` for non-finite input or when the squared length of the edge cross product
/// is below `1e-12` (zero area).
#[must_use]
pub fn triangle_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<[f32; 3]> {
    if !(all_finite(a) && all_finite(b) && all_finite(c)) {
        return None;
    }
    normal_f64(to_f64(a), to_f64(b), to_f64(c)).map(to_f32)
}

/// Builds the normal cone of a meshlet.
///
/// The axis is the normalized mean of the unit normals of the non-degenerate triangles, the
/// half-angle cosine is the minimum dot product between the axis and those normals, and the
/// apex is placed along the axis from the centre of the triangle-centroid bounds, pushed back
/// only as far as needed to lie behind or on every triangle plane. Degenerate triangles are
/// skipped. When the normals span a hemisphere or more (or their mean is near zero) the cone
/// is returned with `cos_half_angle == -1.0` and is never culled.
///
/// # Errors
///
/// [`ConeError::Empty`] for no triangles, [`ConeError::NonFinite`] for NaN/Inf positions,
/// [`ConeError::IndexOutOfRange`] for indices past `positions.len()` and
/// [`ConeError::DegenerateTriangle`] when every triangle is degenerate.
pub fn build_cone(positions: &[[f32; 3]], triangles: &[[u32; 3]]) -> Result<NormalCone, ConeError> {
    if triangles.is_empty() {
        return Err(ConeError::Empty);
    }
    if let Some(index) = positions.iter().position(|p| !all_finite(*p)) {
        return Err(ConeError::NonFinite { index });
    }

    // (vertices, unit normal) of each non-degenerate triangle, in input order.
    let mut valid: Vec<([[f64; 3]; 3], [f64; 3])> = Vec::with_capacity(triangles.len());
    for (ti, tri) in triangles.iter().enumerate() {
        let mut verts = [[0.0f64; 3]; 3];
        for (slot, &vi) in verts.iter_mut().zip(tri.iter()) {
            let p = usize::try_from(vi)
                .ok()
                .and_then(|i| positions.get(i))
                .ok_or(ConeError::IndexOutOfRange { index: ti })?;
            *slot = to_f64(*p);
        }
        if let Some(n) = normal_f64(verts[0], verts[1], verts[2]) {
            valid.push((verts, n));
        }
    }
    let Some(&(_, first_normal)) = valid.first() else {
        return Err(ConeError::DegenerateTriangle { index: 0 });
    };

    // Centre of the triangle-centroid bounds (independent of triangle order).
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut max_abs = 0.0f64;
    for (verts, _) in &valid {
        let centroid = scale(add(add(verts[0], verts[1]), verts[2]), 1.0 / 3.0);
        for k in 0..3 {
            lo[k] = lo[k].min(centroid[k]);
            hi[k] = hi[k].max(centroid[k]);
        }
        for v in verts {
            for c in v {
                max_abs = max_abs.max(c.abs());
            }
        }
    }
    let center = scale(add(lo, hi), 0.5);

    let mut sum = [0.0f64; 3];
    for (_, n) in &valid {
        sum = add(sum, *n);
    }
    let sum_len = length(sum);
    // Normals are finite unit vectors, so these comparisons never see NaN.
    if sum_len <= ZERO_MEAN_REL * valid.len() as f64 {
        return Ok(never_cullable(first_normal, center));
    }
    let axis = scale(sum, 1.0 / sum_len);

    let mut min_dot = 1.0f64;
    for (_, n) in &valid {
        min_dot = min_dot.min(dot(axis, *n));
    }
    if min_dot <= 0.0 {
        return Ok(never_cullable(axis, center));
    }
    let cos = if min_dot >= 1.0 - COS_ONE_SNAP {
        1.0
    } else {
        min_dot
    };

    // Smallest offset t such that apex = center - axis * t is behind or on every plane:
    // dot(n, center - v) - t * dot(n, axis) <= 0 for every vertex v of every triangle.
    let mut t = f64::NEG_INFINITY;
    for (verts, n) in &valid {
        let along = dot(*n, axis).max(min_dot);
        for v in verts {
            t = t.max(dot(*n, sub(center, *v)) / along);
        }
    }
    // Rounding the apex to `f32` moves it by up to half an ulp of its own magnitude, which
    // for wide cones (small `min_dot`, large `t`) far exceeds the coordinate scale. Verify the
    // stored `f32` apex against every plane and push it back until it is strictly behind all
    // of them, giving up (never cullable) if that does not converge.
    let mut margin = APEX_MARGIN_REL * max_abs / min_dot;
    let mut apex32 = None;
    for _ in 0..APEX_MAX_PUSHES {
        let apex = sub(center, scale(axis, t + margin));
        let candidate = to_f32(apex);
        if !all_finite(candidate) {
            break;
        }
        let rounding = rounding_bound(candidate);
        let worst = worst_plane_violation(&valid, to_f64(candidate));
        if !worst.is_finite() {
            break;
        }
        if worst <= 0.0 {
            apex32 = Some(candidate);
            break;
        }
        // Moving back by `delta` along the axis lowers every plane distance by at least
        // `delta * min_dot`; also cover the rounding of the next candidate.
        margin += 2.0 * (worst + rounding) / min_dot;
    }
    let Some(apex32) = apex32 else {
        return Ok(never_cullable(axis, center));
    };

    Ok(NormalCone {
        axis: to_f32(axis),
        cos_half_angle: round_down_f32(cos),
        apex: apex32,
    })
}

/// Conservative backface test of a whole meshlet.
///
/// Returns `true` only when the eye is guaranteed to be behind every triangle plane of the
/// meshlet the cone was built from. Never-cullable cones, invalid cones and non-finite eyes
/// always return `false`.
#[must_use]
pub fn is_backfacing(cone: &NormalCone, eye: [f32; 3]) -> bool {
    if !cone.is_cullable() || !all_finite(eye) || !all_finite(cone.apex) {
        return false;
    }
    if !all_finite(cone.axis) {
        return false;
    }
    let Some(axis) = normalize(to_f64(cone.axis)) else {
        return false;
    };
    let d = sub(to_f64(eye), to_f64(cone.apex));
    let d_len = length(d);
    if !(d_len > 0.0 && d_len.is_finite()) {
        return false;
    }
    let c = f64::from(cone.cos_half_angle);
    let sin = (1.0 - c * c).max(0.0).sqrt();
    -dot(d, axis) > (sin + ANGULAR_SLACK) * d_len
}

/// Largest signed plane distance `dot(n, apex - v)` over every vertex of every triangle,
/// padded by a bound on the `f64` evaluation error, so `<= 0.0` proves `apex` is behind or on
/// every plane.
fn worst_plane_violation(valid: &[([[f64; 3]; 3], [f64; 3])], apex: [f64; 3]) -> f64 {
    let mut worst = f64::NEG_INFINITY;
    for (verts, n) in valid {
        for v in verts {
            let d = sub(apex, *v);
            let err = PLANE_EVAL_REL * (d[0].abs() + d[1].abs() + d[2].abs() + 1.0);
            worst = worst.max(dot(*n, d) + err);
        }
    }
    worst
}

/// Upper bound on the displacement (along any unit direction) caused by rounding an `f64`
/// point to the `f32` value `p`.
fn rounding_bound(p: [f32; 3]) -> f64 {
    let m = p.iter().fold(0.0f64, |m, c| m.max(f64::from(c.abs())));
    3.0f64.sqrt() * f64::from(f32::EPSILON) * m + f64::from(f32::MIN_POSITIVE)
}

fn never_cullable(axis: [f64; 3], center: [f64; 3]) -> NormalCone {
    NormalCone {
        axis: to_f32(axis),
        cos_half_angle: NEVER_CULLABLE_COS,
        apex: to_f32(center),
    }
}

/// Largest `f32` not greater than `x`, for `x` in `(0, 1]`.
fn round_down_f32(x: f64) -> f32 {
    let f = x as f32;
    if f64::from(f) > x && f > 0.0 {
        f32::from_bits(f.to_bits() - 1)
    } else {
        f
    }
}

fn normal_f64(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Option<[f64; 3]> {
    let n = cross(sub(b, a), sub(c, a));
    let len_sq = dot(n, n);
    if !(len_sq >= DEGENERATE_EPS_SQ && len_sq.is_finite()) {
        return None;
    }
    Some(scale(n, 1.0 / len_sq.sqrt()))
}

fn all_finite(v: [f32; 3]) -> bool {
    v.iter().all(|c| c.is_finite())
}

fn to_f64(v: [f32; 3]) -> [f64; 3] {
    [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])]
}

fn to_f32(v: [f64; 3]) -> [f32; 3] {
    [v[0] as f32, v[1] as f32, v[2] as f32]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn normalize(a: [f64; 3]) -> Option<[f64; 3]> {
    let len = length(a);
    if len > 1e-6 && len.is_finite() {
        Some(scale(a, 1.0 / len))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_down_never_exceeds_input() {
        for &x in &[0.1, 0.5, std::f64::consts::FRAC_1_SQRT_2, 0.999_999_99, 1.0] {
            assert!(f64::from(round_down_f32(x)) <= x);
        }
    }
}
