//! Tight axis-aligned bounding boxes and extrema of quadratic and cubic Bézier curves.
//!
//! Computes exact closed-form derivative roots using a numerically stable
//! quadratic solver (Citardauq form with FMA-assisted discriminant) and
//! de Casteljau evaluation/subdivision. Pure deterministic `f64` with no
//! external dependencies.

use std::fmt;
use std::ops::{Add, Sub};

/// Relative epsilon (`1e-12 * scale`) used to classify degenerate coefficients.
pub const REL_EPS: f64 = 1e-12;

/// Tolerance for clamping roots that lie within `1e-12` of `0.0` or `1.0`.
pub const ENDPOINT_EPS: f64 = 1e-12;

/// Tolerance for deduplicating nearly coincident parameter roots.
const DEDUP_EPS: f64 = 1e-12;

/// Relative tolerance on the scaled discriminant for collapsing near-double roots.
const DISC_EPS: f64 = 1e-15;

/// Errors returned when constructing curves or validating inputs for bounds computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundsError {
    /// One or more control point coordinates are `NaN` or infinite.
    NonFinite,
}

impl fmt::Display for BoundsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "control point contains a non-finite coordinate"),
        }
    }
}

impl std::error::Error for BoundsError {}

/// A 2D point or vector with `f64` coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    /// Creates a new 2D point `(x, y)`.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Returns `true` if both coordinates are finite (neither `NaN` nor infinite).
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// Translates this point by `(dx, dy)`.
    #[inline]
    pub fn translate(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }
}

impl Add for Pt {
    type Output = Self;

    #[inline]
    fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }
}

impl Sub for Pt {
    type Output = Self;

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

/// An axis-aligned bounding box defined by its minimum and maximum corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Pt,
    pub max: Pt,
}

impl Aabb {
    /// Creates an `Aabb` from explicit `min` and `max` corners.
    #[inline]
    pub const fn new(min: Pt, max: Pt) -> Self {
        Self { min, max }
    }

    /// Creates a degenerate `Aabb` containing a single point.
    #[inline]
    pub const fn from_point(p: Pt) -> Self {
        Self { min: p, max: p }
    }

    /// Expands `self` in-place to include point `p`.
    #[inline]
    pub fn expand_point(&mut self, p: Pt) {
        self.min.x = self.min.x.min(p.x);
        self.min.y = self.min.y.min(p.y);
        self.max.x = self.max.x.max(p.x);
        self.max.y = self.max.y.max(p.y);
    }

    /// Returns the smallest `Aabb` enclosing both `self` and `other`.
    #[inline]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: Pt {
                x: self.min.x.min(other.min.x),
                y: self.min.y.min(other.min.y),
            },
            max: Pt {
                x: self.max.x.max(other.max.x),
                y: self.max.y.max(other.max.y),
            },
        }
    }

    /// Width of the box (`max.x - min.x`).
    #[inline]
    pub fn width(&self) -> f64 {
        self.max.x - self.min.x
    }

    /// Height of the box (`max.y - min.y`).
    #[inline]
    pub fn height(&self) -> f64 {
        self.max.y - self.min.y
    }

    /// Returns `true` if both `min` and `max` corners are finite.
    #[inline]
    pub fn is_finite(&self) -> bool {
        self.min.is_finite() && self.max.is_finite()
    }

    /// Returns `true` if `p` lies inside or on the boundary of `self`.
    #[inline]
    pub fn contains_point(&self, p: Pt) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }

    /// Returns `true` if `p` lies inside `self` expanded by `eps` on every side.
    #[inline]
    pub fn contains_point_eps(&self, p: Pt, eps: f64) -> bool {
        p.x >= self.min.x - eps
            && p.x <= self.max.x + eps
            && p.y >= self.min.y - eps
            && p.y <= self.max.y + eps
    }

    /// Returns `true` if `inner` lies completely inside or on the boundary of `self`.
    #[inline]
    pub fn contains_aabb(&self, inner: &Self) -> bool {
        inner.min.x >= self.min.x
            && inner.max.x <= self.max.x
            && inner.min.y >= self.min.y
            && inner.max.y <= self.max.y
    }
}

/// Normalizes `-0.0` to `+0.0` for deterministic outputs.
#[inline]
fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Linearly interpolates between `a` and `b` at parameter `t`.
///
/// For finite inputs with `t` in `[0.0, 1.0]`, preserves exact endpoints,
/// exact constant values (`a == b`), and convexity (prevents 1-ulp overshoot
/// outside `[min(a, b), max(a, b)]`).
#[inline]
fn lerp_f64(a: f64, b: f64, t: f64) -> f64 {
    if !t.is_finite() || !a.is_finite() || !b.is_finite() {
        return (1.0 - t) * a + t * b;
    }
    if a == b {
        return a;
    }
    let v = (1.0 - t) * a + t * b;
    if (0.0..=1.0).contains(&t) {
        let lo = a.min(b);
        let hi = a.max(b);
        v.clamp(lo, hi)
    } else {
        v
    }
}

/// Linearly interpolates between two 2D points at parameter `t`.
#[inline]
fn lerp_pt(a: Pt, b: Pt, t: f64) -> Pt {
    Pt {
        x: lerp_f64(a.x, b.x, t),
        y: lerp_f64(a.y, b.y, t),
    }
}

/// Solves the real quadratic equation `a * t^2 + b * t + c = 0`.
///
/// Uses coefficient scaling to avoid overflow/underflow, a relative epsilon
/// (`1e-12 * scale`) to handle linear (`a ≈ 0`) and degenerate (`a ≈ b ≈ 0`)
/// cases, an FMA-assisted discriminant for near-double roots, and the
/// Citardauq form (`q / a`, `c / q`) to avoid catastrophic cancellation when
/// `b^2 >> 4ac`.
///
/// Returned roots are finite, sorted in ascending order, and deduplicated
/// (a double root is reported once). Non-finite inputs return an empty `Vec`.
pub fn solve_quadratic(a: f64, b: f64, c: f64) -> Vec<f64> {
    if !a.is_finite() || !b.is_finite() || !c.is_finite() {
        return Vec::new();
    }

    let scale = a.abs().max(b.abs()).max(c.abs());
    if scale == 0.0 {
        return Vec::new();
    }

    let a = a / scale;
    let b = b / scale;
    let c = c / scale;

    if a.abs() <= REL_EPS {
        if b.abs() <= REL_EPS {
            return Vec::new();
        }
        let r = -c / b;
        return if r.is_finite() {
            vec![clean_zero(r)]
        } else {
            Vec::new()
        };
    }

    // FMA-assisted discriminant: disc = b^2 - 4ac with reduced cancellation near double roots.
    let four_a = 4.0 * a;
    let w = four_a * c;
    let err = four_a.mul_add(c, -w);
    let disc = b.mul_add(b, -w) - err;
    let disc_tol = DISC_EPS * (b * b + w.abs());

    if disc < -disc_tol {
        return Vec::new();
    }

    if disc <= disc_tol {
        let r = -b / (2.0 * a);
        return if r.is_finite() {
            vec![clean_zero(r)]
        } else {
            Vec::new()
        };
    }

    // Citardauq form: choose sign of sqrt(disc) to match b so q never cancels.
    let sqrt_disc = disc.sqrt();
    let q = if b >= 0.0 {
        -0.5 * (b + sqrt_disc)
    } else {
        -0.5 * (b - sqrt_disc)
    };

    let r1 = q / a;
    let r2 = c / q;

    let mut roots = Vec::with_capacity(2);
    if r1.is_finite() {
        roots.push(clean_zero(r1));
    }
    if r2.is_finite() {
        roots.push(clean_zero(r2));
    }
    roots.sort_by(f64::total_cmp);
    if roots.len() == 2 && roots[0] == roots[1] {
        roots.pop();
    }
    roots
}

/// Filters and clamps candidate derivative roots into the open interval `(0.0, 1.0)`.
///
/// Roots within `ENDPOINT_EPS` (`1e-12`) of `0.0` or `1.0` are clamped to the
/// endpoint and therefore excluded from the interior extrema list (endpoints
/// are always evaluated directly in `tight_bounds`). Roots strictly outside
/// `[-ENDPOINT_EPS, 1.0 + ENDPOINT_EPS]` are discarded without clamping.
fn filter_interior_roots(raw_roots: &[f64]) -> Vec<f64> {
    let mut interior = Vec::with_capacity(raw_roots.len());
    for &r in raw_roots {
        if !r.is_finite() {
            continue;
        }
        if r < -ENDPOINT_EPS || r > 1.0 + ENDPOINT_EPS {
            continue;
        }
        let clamped = if r <= ENDPOINT_EPS {
            0.0
        } else if r >= 1.0 - ENDPOINT_EPS {
            1.0
        } else {
            r
        };
        if clamped > 0.0 && clamped < 1.0 {
            interior.push(clamped);
        }
    }

    interior.sort_by(f64::total_cmp);

    let mut deduped: Vec<f64> = Vec::with_capacity(interior.len());
    for t in interior {
        if deduped
            .last()
            .is_none_or(|&prev| (t - prev).abs() > DEDUP_EPS)
        {
            deduped.push(t);
        }
    }
    deduped
}

/// Returns an exact power-of-two scale factor for normalizing a 1D axis whose
/// maximum absolute coordinate is finite and strictly positive.
///
/// Dividing coordinates by a power of two preserves significand bits without
/// introducing rounding error for normal values, while mapping all coordinates
/// into `(-2.0, 2.0)` so derivative finite differences cannot overflow.
#[inline]
fn axis_scale(max_abs: f64) -> f64 {
    let exp_bits = max_abs.to_bits() & 0x7ff0_0000_0000_0000;
    if exp_bits == 0 {
        f64::MIN_POSITIVE
    } else {
        f64::from_bits(exp_bits)
    }
}

/// Computes the 1D derivative roots of a quadratic Bézier axis `(p0, p1, p2)`.
fn quad_axis_extrema(p0: f64, p1: f64, p2: f64) -> Vec<f64> {
    if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
        return Vec::new();
    }
    let max_abs = p0.abs().max(p1.abs()).max(p2.abs());
    if max_abs == 0.0 {
        return Vec::new();
    }
    let scale = axis_scale(max_abs);
    let q0 = p0 / scale;
    let q1 = p1 / scale;
    let q2 = p2 / scale;

    let d0 = q1 - q0;
    let d1 = q2 - q1;
    // B'(t) = 2 * ((d1 - d0) * t + d0) = 0
    solve_quadratic(0.0, d1 - d0, d0)
}

/// Computes the 1D derivative roots of a cubic Bézier axis `(p0, p1, p2, p3)`.
fn cubic_axis_extrema(p0: f64, p1: f64, p2: f64, p3: f64) -> Vec<f64> {
    if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() || !p3.is_finite() {
        return Vec::new();
    }
    let max_abs = p0.abs().max(p1.abs()).max(p2.abs()).max(p3.abs());
    if max_abs == 0.0 {
        return Vec::new();
    }
    let scale = axis_scale(max_abs);
    let q0 = p0 / scale;
    let q1 = p1 / scale;
    let q2 = p2 / scale;
    let q3 = p3 / scale;

    let d0 = q1 - q0;
    let d1 = q2 - q1;
    let d2 = q3 - q2;

    // B'(t) = 3 * ((d0 - 2*d1 + d2) * t^2 + 2*(d1 - d0) * t + d0) = 0
    let a = d0 - 2.0 * d1 + d2;
    let b = 2.0 * (d1 - d0);
    let c = d0;
    solve_quadratic(a, b, c)
}

/// A quadratic Bézier curve defined by three control points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadBez {
    pub p0: Pt,
    pub p1: Pt,
    pub p2: Pt,
}

impl QuadBez {
    /// Creates a new quadratic Bézier curve, rejecting non-finite control points.
    pub fn new(p0: Pt, p1: Pt, p2: Pt) -> Result<Self, BoundsError> {
        if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
            return Err(BoundsError::NonFinite);
        }
        Ok(Self { p0, p1, p2 })
    }

    /// Evaluates the curve position `B(t)` via de Casteljau's algorithm.
    #[inline]
    pub fn eval(&self, t: f64) -> Pt {
        let q0 = lerp_pt(self.p0, self.p1, t);
        let q1 = lerp_pt(self.p1, self.p2, t);
        lerp_pt(q0, q1, t)
    }

    /// Evaluates the first derivative `B'(t) = 2(1-t)(p1 - p0) + 2t(p2 - p1)`.
    #[inline]
    pub fn derivative(&self, t: f64) -> Pt {
        let d0 = self.p1 - self.p0;
        let d1 = self.p2 - self.p1;
        let m = lerp_pt(d0, d1, t);
        Pt {
            x: 2.0 * m.x,
            y: 2.0 * m.y,
        }
    }

    /// Returns the sorted, deduplicated interior parameter values in `(0.0, 1.0)`
    /// where either the `x` or `y` first derivative vanishes.
    pub fn extrema_params(&self) -> Vec<f64> {
        let mut raw = Vec::with_capacity(2);
        raw.extend(quad_axis_extrema(self.p0.x, self.p1.x, self.p2.x));
        raw.extend(quad_axis_extrema(self.p0.y, self.p1.y, self.p2.y));

        filter_interior_roots(&raw)
    }

    /// Returns the tight axis-aligned bounding box of the curve on `[0.0, 1.0]`.
    pub fn tight_bounds(&self) -> Aabb {
        let mut aabb = Aabb::from_point(self.p0);
        aabb.expand_point(self.p2);
        for t in self.extrema_params() {
            aabb.expand_point(self.eval(t));
        }
        aabb
    }

    /// Returns the axis-aligned bounding box of the control polygon `{p0, p1, p2}`.
    pub fn control_bounds(&self) -> Aabb {
        let mut aabb = Aabb::from_point(self.p0);
        aabb.expand_point(self.p1);
        aabb.expand_point(self.p2);
        aabb
    }

    /// Subdivides the curve at parameter `t` using de Casteljau's algorithm.
    #[inline]
    pub fn split(&self, t: f64) -> (Self, Self) {
        let q0 = lerp_pt(self.p0, self.p1, t);
        let q1 = lerp_pt(self.p1, self.p2, t);
        let r0 = lerp_pt(q0, q1, t);
        (
            Self {
                p0: self.p0,
                p1: q0,
                p2: r0,
            },
            Self {
                p0: r0,
                p1: q1,
                p2: self.p2,
            },
        )
    }
}

/// A cubic Bézier curve defined by four control points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBez {
    pub p0: Pt,
    pub p1: Pt,
    pub p2: Pt,
    pub p3: Pt,
}

impl CubicBez {
    /// Creates a new cubic Bézier curve, rejecting non-finite control points.
    pub fn new(p0: Pt, p1: Pt, p2: Pt, p3: Pt) -> Result<Self, BoundsError> {
        if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() || !p3.is_finite() {
            return Err(BoundsError::NonFinite);
        }
        Ok(Self { p0, p1, p2, p3 })
    }

    /// Evaluates the curve position `B(t)` via de Casteljau's algorithm.
    #[inline]
    pub fn eval(&self, t: f64) -> Pt {
        let q0 = lerp_pt(self.p0, self.p1, t);
        let q1 = lerp_pt(self.p1, self.p2, t);
        let q2 = lerp_pt(self.p2, self.p3, t);
        let r0 = lerp_pt(q0, q1, t);
        let r1 = lerp_pt(q1, q2, t);
        lerp_pt(r0, r1, t)
    }

    /// Evaluates the first derivative `B'(t)`.
    #[inline]
    pub fn derivative(&self, t: f64) -> Pt {
        let d0 = self.p1 - self.p0;
        let d1 = self.p2 - self.p1;
        let d2 = self.p3 - self.p2;
        let m0 = lerp_pt(d0, d1, t);
        let m1 = lerp_pt(d1, d2, t);
        let v = lerp_pt(m0, m1, t);
        Pt {
            x: 3.0 * v.x,
            y: 3.0 * v.y,
        }
    }

    /// Returns the sorted, deduplicated interior parameter values in `(0.0, 1.0)`
    /// where either the `x` or `y` first derivative vanishes.
    pub fn extrema_params(&self) -> Vec<f64> {
        let mut raw = Vec::with_capacity(4);
        raw.extend(cubic_axis_extrema(
            self.p0.x, self.p1.x, self.p2.x, self.p3.x,
        ));
        raw.extend(cubic_axis_extrema(
            self.p0.y, self.p1.y, self.p2.y, self.p3.y,
        ));

        filter_interior_roots(&raw)
    }

    /// Returns the tight axis-aligned bounding box of the curve on `[0.0, 1.0]`.
    pub fn tight_bounds(&self) -> Aabb {
        let mut aabb = Aabb::from_point(self.p0);
        aabb.expand_point(self.p3);
        for t in self.extrema_params() {
            aabb.expand_point(self.eval(t));
        }
        aabb
    }

    /// Returns the axis-aligned bounding box of the control polygon `{p0, p1, p2, p3}`.
    pub fn control_bounds(&self) -> Aabb {
        let mut aabb = Aabb::from_point(self.p0);
        aabb.expand_point(self.p1);
        aabb.expand_point(self.p2);
        aabb.expand_point(self.p3);
        aabb
    }

    /// Subdivides the curve at parameter `t` using de Casteljau's algorithm.
    #[inline]
    pub fn split(&self, t: f64) -> (Self, Self) {
        let q0 = lerp_pt(self.p0, self.p1, t);
        let q1 = lerp_pt(self.p1, self.p2, t);
        let q2 = lerp_pt(self.p2, self.p3, t);
        let r0 = lerp_pt(q0, q1, t);
        let r1 = lerp_pt(q1, q2, t);
        let s0 = lerp_pt(r0, r1, t);
        (
            Self {
                p0: self.p0,
                p1: q0,
                p2: r0,
                p3: s0,
            },
            Self {
                p0: s0,
                p1: r1,
                p2: q2,
                p3: self.p3,
            },
        )
    }
}
