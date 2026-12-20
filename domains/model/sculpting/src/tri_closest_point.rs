//! Triangle barycentric coordinates, closest-point query, and coplanar containment test.
//!
//! Pure `std`, zero-allocation, deterministic across platforms, and fail-closed on non-finite
//! inputs or degenerate triangles.
//!
//! - [`barycentric`] orthogonally projects a 3D query point onto the triangle's plane and
//!   computes its affine barycentric coordinates `[u, v, w]` (`u + v + w = 1`).
//! - [`closest_point`] implements Christer Ericson's Voronoi-region method
//!   (*Real-Time Collision Detection*, §5.1.5) to find the exact closest point on the triangle,
//!   its non-negative barycentric coordinates, its Voronoi [`TriRegion`], and squared distance.
//! - [`point_in_triangle`] tests coplanar containment using `barycentric` with tolerance `eps`.

use std::fmt;

/// 3D point or vector in double precision.
pub type V3 = [f64; 3];

/// Relative squared-area degeneracy threshold: `|n|² < 1e-24 · scale⁴`.
const DEGENERATE_REL_AREA_SQ: f64 = 1e-24;

/// Voronoi region of the triangle containing the closest point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriRegion {
    /// Interior of the triangle face.
    Face,
    /// Open interior of edge `AB` (or boundary when reached via the `AB` Voronoi test).
    EdgeAB,
    /// Open interior of edge `BC` (or boundary when reached via the `BC` Voronoi test).
    EdgeBC,
    /// Open interior of edge `CA` (or boundary when reached via the `CA` Voronoi test).
    EdgeCA,
    /// Vertex `A`.
    VertexA,
    /// Vertex `B`.
    VertexB,
    /// Vertex `C`.
    VertexC,
}

/// Result of a closest-point query against a triangle `(a, b, c)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClosestPoint {
    /// Closest point on the triangle, equal to `bary[0]*a + bary[1]*b + bary[2]*c`.
    pub point: V3,
    /// Non-negative barycentric coordinates `[u, v, w]` summing to `1`.
    pub bary: [f64; 3],
    /// Voronoi region of the triangle realizing the closest point.
    pub region: TriRegion,
    /// Squared Euclidean distance `|p - point|²`.
    pub dist_sq: f64,
}

/// Errors returned by triangle queries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TriError {
    /// Any input coordinate, tolerance, or intermediate result was `NaN` or infinite.
    NonFinite,
    /// The triangle is degenerate (collinear or coincident vertices): `|n|² < 1e-24 · scale⁴`.
    Degenerate {
        /// Twice the triangle area, `|(b - a) × (c - a)|`.
        area2: f64,
    },
}

impl fmt::Display for TriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite triangle query input or result"),
            Self::Degenerate { area2 } => {
                write!(f, "degenerate triangle (twice area = {area2:e})")
            }
        }
    }
}

impl std::error::Error for TriError {}

#[inline]
fn is_finite_v3(v: V3) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale_v3(v: V3, s: f64) -> V3 {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dist_sq_v3(a: V3, b: V3) -> f64 {
    let d = sub(a, b);
    dot(d, d)
}

#[inline]
fn combine_bary(bary: [f64; 3], a: V3, b: V3, c: V3) -> V3 {
    let [u, v, w] = bary;
    [
        u * a[0] + v * b[0] + w * c[0],
        u * a[1] + v * b[1] + w * c[1],
        u * a[2] + v * b[2] + w * c[2],
    ]
}

/// Pre-validated, scale-normalized triangle edge frame.
struct ValidTri {
    ab_s: V3,
    ac_s: V3,
    n_s: V3,
    n_s_sq: f64,
    inv_scale: f64,
}

fn validate_triangle(p: V3, a: V3, b: V3, c: V3) -> Result<ValidTri, TriError> {
    if !is_finite_v3(p) || !is_finite_v3(a) || !is_finite_v3(b) || !is_finite_v3(c) {
        return Err(TriError::NonFinite);
    }

    let ab = sub(b, a);
    let ac = sub(c, a);
    let bc = sub(c, b);

    if !is_finite_v3(ab) || !is_finite_v3(ac) || !is_finite_v3(bc) {
        return Err(TriError::NonFinite);
    }

    let len_ab_sq = dot(ab, ab);
    let len_ac_sq = dot(ac, ac);
    let len_bc_sq = dot(bc, bc);
    let scale_sq = len_ab_sq.max(len_ac_sq).max(len_bc_sq);

    if !scale_sq.is_finite() {
        return Err(TriError::NonFinite);
    }
    if scale_sq <= 0.0 {
        return Err(TriError::Degenerate { area2: 0.0 });
    }

    let scale = scale_sq.sqrt();
    let inv_scale = 1.0 / scale;
    if !inv_scale.is_finite() {
        return Err(TriError::NonFinite);
    }

    let ab_s = scale_v3(ab, inv_scale);
    let ac_s = scale_v3(ac, inv_scale);
    let n_s = cross(ab_s, ac_s);
    let n_s_sq = dot(n_s, n_s);

    if !n_s_sq.is_finite() {
        return Err(TriError::NonFinite);
    }

    // Equivalent to |n|² < 1e-24 · scale⁴ without overflow/underflow of scale⁴.
    if n_s_sq < DEGENERATE_REL_AREA_SQ {
        let area2 = n_s_sq.sqrt() * scale_sq;
        return Err(TriError::Degenerate { area2 });
    }

    Ok(ValidTri {
        ab_s,
        ac_s,
        n_s,
        n_s_sq,
        inv_scale,
    })
}

/// Computes barycentric coordinates `[u, v, w]` of `p` projected orthogonally onto the plane
/// of triangle `(a, b, c)`.
///
/// The coordinates correspond to vertices `(a, b, c)` respectively and satisfy `u + v + w = 1`
/// (up to floating-point rounding) and `u*a + v*b + w*c = proj_plane(p)`.
///
/// Algebraically equivalent to solving the 2×2 Gram matrix normal equations
/// `[ab·ab, ab·ac; ab·ac, ac·ac] [v; w] = [ap·ab; ap·ac]` via the Binet–Cauchy identity
/// `d11·d20 - d01·d21 = (ap × ac) · (ab × ac)` and `det = |ab × ac|²`, which avoids
/// catastrophic cancellation in `d00·d11 - d01²` on slender triangles.
///
/// # Errors
/// - [`TriError::NonFinite`] if any input coordinate or intermediate computation is non-finite.
/// - [`TriError::Degenerate`] if `|(b - a) × (c - a)|² < 1e-24 · scale⁴`, where `scale` is the
///   maximum edge length of the triangle.
pub fn barycentric(p: V3, a: V3, b: V3, c: V3) -> Result<[f64; 3], TriError> {
    let tri = validate_triangle(p, a, b, c)?;
    barycentric_from_valid(p, a, &tri)
}

fn barycentric_from_valid(p: V3, a: V3, tri: &ValidTri) -> Result<[f64; 3], TriError> {
    let ap = sub(p, a);
    if !is_finite_v3(ap) {
        return Err(TriError::NonFinite);
    }
    let ap_s = scale_v3(ap, tri.inv_scale);
    if !is_finite_v3(ap_s) {
        return Err(TriError::NonFinite);
    }

    let inv_det = 1.0 / tri.n_s_sq;
    let v = dot(cross(ap_s, tri.ac_s), tri.n_s) * inv_det;
    let w = dot(cross(tri.ab_s, ap_s), tri.n_s) * inv_det;
    let u = 1.0 - v - w;

    if !u.is_finite() || !v.is_finite() || !w.is_finite() {
        return Err(TriError::NonFinite);
    }

    Ok([u, v, w])
}

/// Builds a validated [`ClosestPoint`], failing closed if `point` or `dist_sq` is non-finite.
fn make_closest(
    p: V3,
    point: V3,
    bary: [f64; 3],
    region: TriRegion,
) -> Result<ClosestPoint, TriError> {
    let dist_sq = dist_sq_v3(p, point);
    if !is_finite_v3(point)
        || !bary[0].is_finite()
        || !bary[1].is_finite()
        || !bary[2].is_finite()
        || !dist_sq.is_finite()
    {
        return Err(TriError::NonFinite);
    }
    Ok(ClosestPoint {
        point,
        bary,
        region,
        dist_sq,
    })
}

/// Fallback when floating-point cancellation on an extreme slender triangle leaves the Ericson
/// face determinant non-positive or non-finite. Evaluates the orthogonal projection (if inside)
/// and the three boundary edges, selecting the true minimum squared distance.
fn closest_point_fallback(
    p: V3,
    a: V3,
    b: V3,
    c: V3,
    tri: &ValidTri,
) -> Result<ClosestPoint, TriError> {
    if let Ok([u, v, w]) = barycentric_from_valid(p, a, tri)
        && u >= 0.0
        && v >= 0.0
        && w >= 0.0
    {
        let bary = [u, v, w];
        let point = combine_bary(bary, a, b, c);
        return make_closest(p, point, bary, TriRegion::Face);
    }

    // Evaluate all three edges (including vertices at endpoints) and take the minimum distance.
    let cand_ab = closest_on_edge(
        p,
        a,
        b,
        c,
        0,
        1,
        TriRegion::VertexA,
        TriRegion::VertexB,
        TriRegion::EdgeAB,
    )?;
    let cand_bc = closest_on_edge(
        p,
        a,
        b,
        c,
        1,
        2,
        TriRegion::VertexB,
        TriRegion::VertexC,
        TriRegion::EdgeBC,
    )?;
    let cand_ca = closest_on_edge(
        p,
        a,
        b,
        c,
        2,
        0,
        TriRegion::VertexC,
        TriRegion::VertexA,
        TriRegion::EdgeCA,
    )?;

    let mut best = cand_ab;
    if cand_bc.dist_sq < best.dist_sq {
        best = cand_bc;
    }
    if cand_ca.dist_sq < best.dist_sq {
        best = cand_ca;
    }
    Ok(best)
}

#[allow(clippy::too_many_arguments)]
fn closest_on_edge(
    p: V3,
    a: V3,
    b: V3,
    c: V3,
    i0: usize,
    i1: usize,
    reg0: TriRegion,
    reg1: TriRegion,
    reg_edge: TriRegion,
) -> Result<ClosestPoint, TriError> {
    let verts = [a, b, c];
    let v0 = verts[i0];
    let v1 = verts[i1];
    let e = sub(v1, v0);
    let len_sq = dot(e, e);
    let t = if len_sq > 0.0 {
        (dot(sub(p, v0), e) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut bary = [0.0; 3];
    if t <= 0.0 {
        bary[i0] = 1.0;
        make_closest(p, v0, bary, reg0)
    } else if t >= 1.0 {
        bary[i1] = 1.0;
        make_closest(p, v1, bary, reg1)
    } else {
        bary[i0] = 1.0 - t;
        bary[i1] = t;
        let point = combine_bary(bary, a, b, c);
        make_closest(p, point, bary, reg_edge)
    }
}

/// Computes the closest point on triangle `(a, b, c)` to query point `p` using Christer
/// Ericson's Voronoi-region method (*Real-Time Collision Detection*, §5.1.5).
///
/// Guarantees:
/// - `bary[i] >= 0.0` for all `i`, and `bary[0] + bary[1] + bary[2] ≈ 1.0`.
/// - `point` equals `bary[0]*a + bary[1]*b + bary[2]*c` (and exact `a`/`b`/`c` on vertex regions).
/// - `dist_sq` equals `|p - point|²`.
/// - `region` matches Ericson's 7 Voronoi regions.
///
/// # Errors
/// - [`TriError::NonFinite`] if any input coordinate or intermediate computation is non-finite.
/// - [`TriError::Degenerate`] if the triangle is degenerate (fail closed).
pub fn closest_point(p: V3, a: V3, b: V3, c: V3) -> Result<ClosestPoint, TriError> {
    let tri = validate_triangle(p, a, b, c)?;

    let ap = sub(p, a);
    let bp = sub(p, b);
    let cp = sub(p, c);
    if !is_finite_v3(ap) || !is_finite_v3(bp) || !is_finite_v3(cp) {
        return Err(TriError::NonFinite);
    }

    let ab = tri.ab_s;
    let ac = tri.ac_s;
    let ap_s = scale_v3(ap, tri.inv_scale);
    let bp_s = scale_v3(bp, tri.inv_scale);
    let cp_s = scale_v3(cp, tri.inv_scale);

    if !is_finite_v3(ap_s) || !is_finite_v3(bp_s) || !is_finite_v3(cp_s) {
        return Err(TriError::NonFinite);
    }

    // 1. Check if P is in vertex region outside A.
    let d1 = dot(ab, ap_s);
    let d2 = dot(ac, ap_s);
    if d1 <= 0.0 && d2 <= 0.0 {
        return make_closest(p, a, [1.0, 0.0, 0.0], TriRegion::VertexA);
    }

    // 2. Check if P is in vertex region outside B.
    let d3 = dot(ab, bp_s);
    let d4 = dot(ac, bp_s);
    if d3 >= 0.0 && d4 <= d3 {
        return make_closest(p, b, [0.0, 1.0, 0.0], TriRegion::VertexB);
    }

    // 3. Check if P is in edge region of AB; if so, project onto AB.
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let denom = d1 - d3;
        let v = if denom > 0.0 && denom.is_finite() {
            (d1 / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bary = [1.0 - v, v, 0.0];
        let point = combine_bary(bary, a, b, c);
        return make_closest(p, point, bary, TriRegion::EdgeAB);
    }

    // 4. Check if P is in vertex region outside C.
    let d5 = dot(ab, cp_s);
    let d6 = dot(ac, cp_s);
    if d6 >= 0.0 && d5 <= d6 {
        return make_closest(p, c, [0.0, 0.0, 1.0], TriRegion::VertexC);
    }

    // 5. Check if P is in edge region of CA (AC); if so, project onto CA.
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let denom = d2 - d6;
        let w = if denom > 0.0 && denom.is_finite() {
            (d2 / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bary = [1.0 - w, 0.0, w];
        let point = combine_bary(bary, a, b, c);
        return make_closest(p, point, bary, TriRegion::EdgeCA);
    }

    // 6. Check if P is in edge region of BC; if so, project onto BC.
    let va = d3 * d6 - d5 * d4;
    let d4_m_d3 = d4 - d3;
    let d5_m_d6 = d5 - d6;
    if va <= 0.0 && d4_m_d3 >= 0.0 && d5_m_d6 >= 0.0 {
        let denom = d4_m_d3 + d5_m_d6;
        let w = if denom > 0.0 && denom.is_finite() {
            (d4_m_d3 / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bary = [0.0, 1.0 - w, w];
        let point = combine_bary(bary, a, b, c);
        return make_closest(p, point, bary, TriRegion::EdgeBC);
    }

    // 7. P is inside the face region.
    let sum = va + vb + vc;
    if va > 0.0 && vb > 0.0 && vc > 0.0 && sum > 0.0 && sum.is_finite() {
        let inv_sum = 1.0 / sum;
        let u = va * inv_sum;
        let v = vb * inv_sum;
        let w = vc * inv_sum;
        let bary = [u, v, w];
        let point = combine_bary(bary, a, b, c);
        return make_closest(p, point, bary, TriRegion::Face);
    }

    closest_point_fallback(p, a, b, c, &tri)
}

/// Coplanar point-in-triangle test using plane-projected barycentric coordinates.
///
/// Computes `[u, v, w] = barycentric(p, a, b, c)?` and returns `true` iff
/// `u >= -eps && v >= -eps && w >= -eps`.
///
/// # Errors
/// - [`TriError::NonFinite`] if `eps` or any input coordinate is non-finite.
/// - [`TriError::Degenerate`] if the triangle is degenerate.
pub fn point_in_triangle(p: V3, a: V3, b: V3, c: V3, eps: f64) -> Result<bool, TriError> {
    if !eps.is_finite() {
        return Err(TriError::NonFinite);
    }
    let [u, v, w] = barycentric(p, a, b, c)?;
    let neg_eps = -eps;
    Ok(u >= neg_eps && v >= neg_eps && w >= neg_eps)
}
