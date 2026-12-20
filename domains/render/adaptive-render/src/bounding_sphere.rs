//! Exact minimal bounding sphere (iterative move-to-front Welzl) and Ritter approximation.
//!
//! Provides two bounding sphere builders over 3D `f64` point clouds ([`V3`]):
//!
//! - [`ritter`]: Classic two-pass Ritter approximation (farthest-from-first, farthest-from-that,
//!   then grow). Fast linear-time conservative bound.
//! - [`minimal`]: Exact minimal bounding sphere via iterative move-to-front Welzl with boundary
//!   support sets of cardinality `0..=4` and a deterministic LCG Fisher-Yates shuffle
//!   (seed `0x9E37_79B9_7F4A_7C15`). Degenerate support sets (collinear 3-tuples or coplanar
//!   4-tuples) fall back to the tightest valid lower-cardinality sphere.
//! - [`sphere_from`]: Exact circumsphere constructor for 1–4 support points, returning `None`
//!   when the support set is empty, larger than 4, non-finite, or geometrically degenerate.

use std::fmt;

/// Deterministic LCG seed used to shuffle points before running iterative Welzl.
const LCG_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
/// Multiplier for 64-bit Knuth/PCG linear congruential generator.
const LCG_MUL: u64 = 6_364_136_223_846_793_005;
/// Odd increment for 64-bit linear congruential generator.
const LCG_INC: u64 = 1_442_695_040_888_963_407;

/// Collinearity threshold in squared sine units (`sin(theta) <= 1e-12`).
const COLLINEAR_SIN_SQ_EPS: f64 = 1e-24;
/// Coplanarity threshold relative to the product of normalized edge lengths.
const COPLANAR_VOL_EPS: f64 = 1e-12;
/// Relative containment tolerance used inside normalized Welzl iterations.
const WELZL_REL_EPS: f64 = 1e-11;
/// Absolute containment tolerance in normalized `[-1, 1]^3` coordinates.
const WELZL_ABS_EPS: f64 = 1e-13;
/// Post-pass verification threshold above which a Welzl retry is triggered.
const VERIFY_REL_EPS: f64 = 1e-9;
/// Maximum number of self-healing Welzl restarts on pathological floating-point orderings.
const MAX_WELZL_RETRIES: usize = 4;

/// 3D point or vector in double precision.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct V3 {
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// Z coordinate.
    pub z: f64,
}

impl V3 {
    /// Constructs a new 3D vector.
    #[inline]
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// Returns `true` if all coordinates are finite (neither NaN nor infinite).
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    /// Returns the Euclidean distance between `self` and `other`, immune to intermediate overflow.
    #[inline]
    #[must_use]
    pub fn distance(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        let sq = dx * dx + dy * dy + dz * dz;
        if sq.is_finite() && (sq > 0.0 || (dx == 0.0 && dy == 0.0 && dz == 0.0)) {
            return sq.sqrt();
        }
        if dx.is_nan() || dy.is_nan() || dz.is_nan() {
            return f64::NAN;
        }
        // Overflow- and underflow-safe fallback for extreme coordinates.
        let (dx, dy, dz) = if dx.is_finite() && dy.is_finite() && dz.is_finite() {
            (dx, dy, dz)
        } else {
            let half_dx = 0.5 * self.x - 0.5 * other.x;
            let half_dy = 0.5 * self.y - 0.5 * other.y;
            let half_dz = 0.5 * self.z - 0.5 * other.z;
            let scale = half_dx.abs().max(half_dy.abs()).max(half_dz.abs());
            if scale == 0.0 {
                return 0.0;
            }
            if scale.is_infinite() {
                return f64::INFINITY;
            }
            let ux = half_dx / scale;
            let uy = half_dy / scale;
            let uz = half_dz / scale;
            return 2.0 * scale * (ux * ux + uy * uy + uz * uz).sqrt();
        };
        let scale = dx.abs().max(dy.abs()).max(dz.abs());
        if scale == 0.0 {
            return 0.0;
        }
        let ux = dx / scale;
        let uy = dy / scale;
        let uz = dz / scale;
        scale * (ux * ux + uy * uy + uz * uz).sqrt()
    }

    /// Returns the squared Euclidean distance between `self` and `other`.
    #[inline]
    #[must_use]
    pub fn distance_squared(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    #[inline]
    fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
            z: self.z + other.z,
        }
    }

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
            z: self.z - other.z,
        }
    }

    #[inline]
    fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
            z: self.z * s,
        }
    }

    #[inline]
    fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    #[inline]
    fn cross(self, other: Self) -> Self {
        Self {
            x: self.y * other.z - self.z * other.y,
            y: self.z * other.x - self.x * other.z,
            z: self.x * other.y - self.y * other.x,
        }
    }
}

/// 3D bounding sphere defined by center and non-negative radius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    /// Sphere center.
    pub center: V3,
    /// Non-negative sphere radius.
    pub radius: f64,
}

impl Sphere {
    /// Returns `true` if `p` lies inside or within `eps` of the sphere boundary.
    ///
    /// Fails closed (returns `false`) if any coordinate, radius, or `eps` is non-finite,
    /// or if `self.radius < 0.0` or `self.radius + eps < 0.0`.
    #[inline]
    #[must_use]
    pub fn contains(&self, p: V3, eps: f64) -> bool {
        if !self.center.is_finite()
            || !self.radius.is_finite()
            || self.radius < 0.0
            || !p.is_finite()
            || !eps.is_finite()
        {
            return false;
        }
        let limit = self.radius + eps;
        if limit < 0.0 {
            return false;
        }
        self.center.distance(p) <= limit
    }
}

/// Errors returned when constructing a bounding sphere from a point cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SphereError {
    /// The input point slice is empty.
    Empty,
    /// At least one input point contains a NaN or infinite coordinate.
    NonFinite,
}

impl fmt::Display for SphereError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "cannot compute bounding sphere of an empty point set"),
            Self::NonFinite => write!(f, "input point set contains non-finite coordinates"),
        }
    }
}

impl std::error::Error for SphereError {}

/// Axis-aligned normalization frame that maps all input points into `[-1, 1]^3`.
///
/// Using the AABB midpoint and max half-extent is bit-for-bit permutation invariant and
/// eliminates coordinate-scale overflow/underflow in circumsphere and Ritter math.
struct NormFrame {
    mid: V3,
    scale: f64,
}

impl NormFrame {
    fn from_points(points: &[V3]) -> Result<Self, SphereError> {
        if points.is_empty() {
            return Err(SphereError::Empty);
        }
        let first = points[0];
        if !first.is_finite() {
            return Err(SphereError::NonFinite);
        }
        let mut min_x = first.x;
        let mut max_x = first.x;
        let mut min_y = first.y;
        let mut max_y = first.y;
        let mut min_z = first.z;
        let mut max_z = first.z;
        for &p in &points[1..] {
            if !p.is_finite() {
                return Err(SphereError::NonFinite);
            }
            if p.x < min_x {
                min_x = p.x;
            }
            if p.x > max_x {
                max_x = p.x;
            }
            if p.y < min_y {
                min_y = p.y;
            }
            if p.y > max_y {
                max_y = p.y;
            }
            if p.z < min_z {
                min_z = p.z;
            }
            if p.z > max_z {
                max_z = p.z;
            }
        }
        let mid = V3::new(
            mid_f64(min_x, max_x),
            mid_f64(min_y, max_y),
            mid_f64(min_z, max_z),
        );
        let hx = half_span_f64(min_x, max_x);
        let hy = half_span_f64(min_y, max_y);
        let hz = half_span_f64(min_z, max_z);
        let scale = hx.max(hy).max(hz);
        Ok(Self { mid, scale })
    }

    #[inline]
    fn to_norm(&self, p: V3) -> V3 {
        V3::new(
            (p.x - self.mid.x) / self.scale,
            (p.y - self.mid.y) / self.scale,
            (p.z - self.mid.z) / self.scale,
        )
    }

    #[inline]
    fn to_world(&self, q: V3) -> V3 {
        V3::new(
            self.mid.x + q.x * self.scale,
            self.mid.y + q.y * self.scale,
            self.mid.z + q.z * self.scale,
        )
    }
}

#[inline]
fn mid_f64(a: f64, b: f64) -> f64 {
    let diff = b - a;
    if diff.is_finite() {
        a + 0.5 * diff
    } else {
        0.5 * a + 0.5 * b
    }
}

#[inline]
fn half_span_f64(min_v: f64, max_v: f64) -> f64 {
    let diff = max_v - min_v;
    if diff.is_finite() {
        0.5 * diff
    } else {
        0.5 * max_v - 0.5 * min_v
    }
}

#[inline]
fn midpoint(a: V3, b: V3) -> V3 {
    V3::new(mid_f64(a.x, b.x), mid_f64(a.y, b.y), mid_f64(a.z, b.z))
}

/// Computes the exact circumsphere for 1–4 support points.
///
/// - 1 point: sphere centered at that point with radius `0.0`.
/// - 2 points: diameter sphere with midpoint center and half-distance radius.
/// - 3 points: circumcircle sphere lying in the triangle plane (`None` if collinear).
/// - 4 points: circumsphere passing through all four points (`None` if coplanar).
///
/// Returns `None` if `support` has 0 or more than 4 points, contains any non-finite coordinate,
/// or is geometrically degenerate (collinear 3-tuple or coplanar 4-tuple).
#[must_use]
pub fn sphere_from(support: &[V3]) -> Option<Sphere> {
    if support.is_empty() || support.len() > 4 {
        return None;
    }
    if !support.iter().all(|p| p.is_finite()) {
        return None;
    }
    match support.len() {
        1 => Some(Sphere {
            center: support[0],
            radius: 0.0,
        }),
        2 => sphere_from_2(support[0], support[1]),
        3 => sphere_from_3(support[0], support[1], support[2]),
        4 => sphere_from_4(support[0], support[1], support[2], support[3]),
        _ => None,
    }
}

fn sphere_from_2(a: V3, b: V3) -> Option<Sphere> {
    let center = midpoint(a, b);
    let radius = center.distance(a).max(center.distance(b));
    if center.is_finite() && radius.is_finite() {
        Some(Sphere { center, radius })
    } else {
        None
    }
}

fn sphere_from_3(a: V3, b: V3, c: V3) -> Option<Sphere> {
    let frame = NormFrame::from_points(&[a, b, c]).ok()?;
    if frame.scale == 0.0 {
        return None;
    }
    let qa = frame.to_norm(a);
    let qb = frame.to_norm(b);
    let qc = frame.to_norm(c);
    let s = sphere_from_3_norm(qa, qb, qc)?;
    let center = frame.to_world(s.center);
    let radius = center
        .distance(a)
        .max(center.distance(b))
        .max(center.distance(c));
    if center.is_finite() && radius.is_finite() {
        Some(Sphere { center, radius })
    } else {
        None
    }
}

fn sphere_from_4(a: V3, b: V3, c: V3, d: V3) -> Option<Sphere> {
    let frame = NormFrame::from_points(&[a, b, c, d]).ok()?;
    if frame.scale == 0.0 {
        return None;
    }
    let qa = frame.to_norm(a);
    let qb = frame.to_norm(b);
    let qc = frame.to_norm(c);
    let qd = frame.to_norm(d);
    let s = sphere_from_4_norm(qa, qb, qc, qd)?;
    let center = frame.to_world(s.center);
    let radius = center
        .distance(a)
        .max(center.distance(b))
        .max(center.distance(c))
        .max(center.distance(d));
    if center.is_finite() && radius.is_finite() {
        Some(Sphere { center, radius })
    } else {
        None
    }
}

/// Fast 2-point diameter sphere for points already normalized in `[-1, 1]^3`.
#[inline]
fn sphere_from_2_norm(a: V3, b: V3) -> Sphere {
    let center = V3::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y), 0.5 * (a.z + b.z));
    let r_sq = center.distance_squared(a).max(center.distance_squared(b));
    Sphere {
        center,
        radius: r_sq.sqrt(),
    }
}

/// Exact 3-point circumsphere in normalized `[-1, 1]^3` coordinates (`None` if collinear).
fn sphere_from_3_norm(a: V3, b: V3, c: V3) -> Option<Sphere> {
    let u = b.sub(a);
    let v = c.sub(a);
    let uu = u.dot(u);
    let vv = v.dot(v);
    let w = u.cross(v);
    let ww = w.dot(w);
    if uu == 0.0 || vv == 0.0 || ww <= COLLINEAR_SIN_SQ_EPS * uu * vv {
        return None;
    }
    let num = v.scale(uu).sub(u.scale(vv)).cross(w);
    let offset = num.scale(1.0 / (2.0 * ww));
    let center = a.add(offset);
    let r_sq = center
        .distance_squared(a)
        .max(center.distance_squared(b))
        .max(center.distance_squared(c));
    let radius = r_sq.sqrt();
    if center.is_finite() && radius.is_finite() {
        Some(Sphere { center, radius })
    } else {
        None
    }
}

/// Exact 4-point circumsphere in normalized `[-1, 1]^3` coordinates (`None` if coplanar).
fn sphere_from_4_norm(a: V3, b: V3, c: V3, d: V3) -> Option<Sphere> {
    let u = b.sub(a);
    let v = c.sub(a);
    let w = d.sub(a);
    let uu = u.dot(u);
    let vv = v.dot(v);
    let ww = w.dot(w);
    let max_vol_bound = (uu * vv * ww).sqrt();
    if max_vol_bound == 0.0 {
        return None;
    }
    let vw = v.cross(w);
    let det = u.dot(vw);
    if det.abs() <= COPLANAR_VOL_EPS * max_vol_bound {
        return None;
    }
    let wu = w.cross(u);
    let uv = u.cross(v);
    let num = vw.scale(uu).add(wu.scale(vv)).add(uv.scale(ww));
    let offset = num.scale(1.0 / (2.0 * det));
    let center = a.add(offset);
    let r_sq = center
        .distance_squared(a)
        .max(center.distance_squared(b))
        .max(center.distance_squared(c))
        .max(center.distance_squared(d));
    let radius = r_sq.sqrt();
    if center.is_finite() && radius.is_finite() {
        Some(Sphere { center, radius })
    } else {
        None
    }
}

/// Computes the tightest lower-cardinality enclosing sphere for a degenerate 3- or 4-point
/// normalized support set.
fn fallback_support_sphere_norm(support: &[V3]) -> Sphere {
    let n = support.len();
    let mut best_enclosing: Option<Sphere> = None;
    let mut best_fallback: Option<(Sphere, f64)> = None;

    let mut consider = |cand: Sphere| {
        let mut max_d_sq = 0.0_f64;
        for &p in support {
            let d_sq = cand.center.distance_squared(p);
            if d_sq > max_d_sq {
                max_d_sq = d_sq;
            }
        }
        let max_d = max_d_sq.sqrt();
        let limit = cand.radius * (1.0 + WELZL_REL_EPS) + WELZL_ABS_EPS;
        if max_d <= limit {
            let tightened = Sphere {
                center: cand.center,
                radius: cand.radius.max(max_d),
            };
            let replace = match best_enclosing {
                None => true,
                Some(prev) => tightened.radius < prev.radius,
            };
            if replace {
                best_enclosing = Some(tightened);
            }
        }
        let replace_fb = match best_fallback {
            None => true,
            Some((_, prev_d)) => max_d < prev_d,
        };
        if replace_fb {
            best_fallback = Some((
                Sphere {
                    center: cand.center,
                    radius: max_d,
                },
                max_d,
            ));
        }
    };

    // All 2-point diameter spheres.
    for i in 0..n {
        for j in (i + 1)..n {
            consider(sphere_from_2_norm(support[i], support[j]));
        }
    }

    // For a 4-point degenerate (coplanar) support set, also try all 3-point circumspheres.
    if n == 4 {
        const TRIPLES: [[usize; 3]; 4] = [[0, 1, 2], [0, 1, 3], [0, 2, 3], [1, 2, 3]];
        for [i, j, k] in TRIPLES {
            if let Some(s) = sphere_from_3_norm(support[i], support[j], support[k]) {
                consider(s);
            }
        }
    }

    if let Some(s) = best_enclosing {
        s
    } else if let Some((s, _)) = best_fallback {
        s
    } else {
        Sphere {
            center: support[0],
            radius: 0.0,
        }
    }
}

#[inline]
fn sphere_from_3_or_fallback_norm(a: V3, b: V3, c: V3) -> Sphere {
    sphere_from_3_norm(a, b, c).unwrap_or_else(|| fallback_support_sphere_norm(&[a, b, c]))
}

#[inline]
fn sphere_from_4_or_fallback_norm(a: V3, b: V3, c: V3, d: V3) -> Sphere {
    sphere_from_4_norm(a, b, c, d).unwrap_or_else(|| fallback_support_sphere_norm(&[a, b, c, d]))
}

#[inline]
fn contains_norm(sphere: &Sphere, p: V3) -> bool {
    let limit = sphere.radius * (1.0 + WELZL_REL_EPS) + WELZL_ABS_EPS;
    sphere.center.distance_squared(p) <= limit * limit
}

/// Computes a conservative bounding sphere using Ritter's classic two-pass algorithm.
///
/// 1. Find the point `p1` farthest from `points[0]`.
/// 2. Find the point `p2` farthest from `p1` and initialize the sphere with diameter `[p1, p2]`.
/// 3. Scan all points, growing the sphere whenever a point lies outside it.
///
/// # Errors
///
/// - [`SphereError::Empty`] if `points` is empty.
/// - [`SphereError::NonFinite`] if any point has a NaN or infinite coordinate.
pub fn ritter(points: &[V3]) -> Result<Sphere, SphereError> {
    let frame = NormFrame::from_points(points)?;
    if frame.scale == 0.0 {
        return Ok(Sphere {
            center: points[0],
            radius: 0.0,
        });
    }

    // Pass 1: farthest from points[0] (in normalized space for overflow safety).
    let q0 = frame.to_norm(points[0]);
    let mut p1_q = q0;
    let mut max_d1_sq = -1.0_f64;
    for &p in points {
        let q = frame.to_norm(p);
        let d_sq = q0.distance_squared(q);
        if d_sq > max_d1_sq {
            max_d1_sq = d_sq;
            p1_q = q;
        }
    }

    // Pass 2: farthest from p1.
    let mut p2_q = p1_q;
    let mut max_d2_sq = -1.0_f64;
    for &p in points {
        let q = frame.to_norm(p);
        let d_sq = p1_q.distance_squared(q);
        if d_sq > max_d2_sq {
            max_d2_sq = d_sq;
            p2_q = q;
        }
    }

    // Initial diameter sphere from [p1, p2].
    let mut sphere = sphere_from_2_norm(p1_q, p2_q);

    // Grow pass: expand to include every point.
    for &p in points {
        let q = frame.to_norm(p);
        let d_sq = sphere.center.distance_squared(q);
        if d_sq > sphere.radius * sphere.radius {
            let d = d_sq.sqrt();
            let new_radius = 0.5 * (sphere.radius + d);
            let k = (d - sphere.radius) / (2.0 * d);
            sphere.center = sphere.center.add(q.sub(sphere.center).scale(k));
            sphere.radius = new_radius;
        }
    }

    // Un-normalize and guarantee strict containment of all original points.
    let center = frame.to_world(sphere.center);
    let mut radius = sphere.radius * frame.scale;
    for &p in points {
        let d = center.distance(p);
        if d > radius {
            radius = d;
        }
    }
    if !center.is_finite() || !radius.is_finite() {
        return Err(SphereError::NonFinite);
    }
    Ok(Sphere { center, radius })
}

/// Deterministic Fisher-Yates shuffle driven by a fixed 64-bit LCG.
fn deterministic_shuffle(pts: &mut [V3]) {
    let mut state = LCG_SEED;
    for i in (1..pts.len()).rev() {
        state = state.wrapping_mul(LCG_MUL).wrapping_add(LCG_INC);
        let j = ((state >> 32) % (i as u64 + 1)) as usize;
        pts.swap(i, j);
    }
}

/// Runs one pass of iterative move-to-front Welzl over normalized points in `[-1, 1]^3`.
fn welzl_mtf_pass(pts: &mut [V3]) -> Sphere {
    let n = pts.len();
    let mut sphere = Sphere {
        center: pts[0],
        radius: 0.0,
    };

    for i in 1..n {
        if !contains_norm(&sphere, pts[i]) {
            let p_i = pts[i];
            sphere = Sphere {
                center: p_i,
                radius: 0.0,
            };
            for j in 0..i {
                if !contains_norm(&sphere, pts[j]) {
                    let p_j = pts[j];
                    sphere = sphere_from_2_norm(p_i, p_j);
                    for k in 0..j {
                        if !contains_norm(&sphere, pts[k]) {
                            let p_k = pts[k];
                            sphere = sphere_from_3_or_fallback_norm(p_i, p_j, p_k);
                            for &p_l in &pts[..k] {
                                if !contains_norm(&sphere, p_l) {
                                    sphere = sphere_from_4_or_fallback_norm(p_i, p_j, p_k, p_l);
                                }
                            }
                            pts[0..=k].rotate_right(1);
                        }
                    }
                    pts[0..=j].rotate_right(1);
                }
            }
            pts[0..=i].rotate_right(1);
        }
    }

    sphere
}

/// Computes the exact minimal bounding sphere using iterative move-to-front Welzl.
///
/// Points are normalized to `[-1, 1]^3` for numerical stability and shuffled with a fixed
/// deterministic LCG (seed `0x9E37_79B9_7F4A_7C15`), then processed iteratively with
/// boundary support sets of size `0..=4`. Degenerate collinear or coplanar support sets
/// fall back to the smallest enclosing lower-cardinality sphere.
///
/// # Errors
///
/// - [`SphereError::Empty`] if `points` is empty.
/// - [`SphereError::NonFinite`] if any point has a NaN or infinite coordinate.
pub fn minimal(points: &[V3]) -> Result<Sphere, SphereError> {
    let frame = NormFrame::from_points(points)?;
    if frame.scale == 0.0 {
        return Ok(Sphere {
            center: points[0],
            radius: 0.0,
        });
    }

    let mut norm_pts: Vec<V3> = points.iter().map(|&p| frame.to_norm(p)).collect();
    deterministic_shuffle(&mut norm_pts);

    let mut sphere = welzl_mtf_pass(&mut norm_pts);

    // Self-healing verification: if a pathological floating-point ordering left any point
    // outside beyond tolerance, move the worst violator to the front and retry.
    for _ in 0..MAX_WELZL_RETRIES {
        let mut worst_idx = None;
        let mut worst_d_sq = 0.0_f64;
        let verify_limit = sphere.radius * (1.0 + VERIFY_REL_EPS) + WELZL_ABS_EPS;
        let verify_limit_sq = verify_limit * verify_limit;
        for (idx, &p) in norm_pts.iter().enumerate() {
            let d_sq = sphere.center.distance_squared(p);
            if d_sq > verify_limit_sq && d_sq > worst_d_sq {
                worst_d_sq = d_sq;
                worst_idx = Some(idx);
            }
        }
        if let Some(idx) = worst_idx {
            norm_pts[0..=idx].rotate_right(1);
            sphere = welzl_mtf_pass(&mut norm_pts);
        } else {
            break;
        }
    }

    // Un-normalize and clamp radius to cover any sub-ulp rounding across original points.
    let center = frame.to_world(sphere.center);
    let mut radius = sphere.radius * frame.scale;
    for &p in points {
        let d = center.distance(p);
        if d > radius {
            radius = d;
        }
    }
    if !center.is_finite() || !radius.is_finite() {
        return Err(SphereError::NonFinite);
    }
    Ok(Sphere { center, radius })
}
