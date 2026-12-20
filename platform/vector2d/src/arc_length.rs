//! Bezier curve arc length and arc-length reparameterization.
//!
//! Provides module-local `f64` 2D point and quadratic/cubic Bezier types,
//! adaptive 16-point Gauss-Legendre quadrature for arc length, and a monotone
//! cumulative arc-length lookup table with safeguarded Newton-bisection
//! inversion for constant-speed sampling.
//!
//! All math is pure deterministic `f64` on the CPU with no external dependencies.

use std::fmt;
use std::ops::{Add, Sub};

/// Minimum allowed tolerance for arc-length integration and inversion.
pub const MIN_TOL: f64 = 1e-12;

/// Maximum allowed tolerance for arc-length integration and inversion.
pub const MAX_TOL: f64 = 1.0;

/// Default tolerance used by [`ArcLengthTable::build`].
pub const DEFAULT_TOL: f64 = 1e-10;

/// Maximum recursive subdivision depth for adaptive Gauss-Legendre quadrature.
pub const MAX_DEPTH: u32 = 24;

/// Minimum allowed sample count for [`ArcLengthTable::build`].
pub const MIN_SAMPLES: usize = 2;

/// Maximum allowed sample count for [`ArcLengthTable::build`].
pub const MAX_SAMPLES: usize = 65_536;

/// Maximum iterations for safeguarded Newton-bisection inversion.
const MAX_NEWTON_ITERS: usize = 100;

/// Positive half of the 16-point Gauss-Legendre nodes and weights on `[-1, 1]`.
///
/// The full 16-point rule is symmetric: each `(x, w)` pairs with `(-x, w)`.
const GL16_HALF: [(f64, f64); 8] = [
    (9.501_250_983_763_744e-2, 1.894_506_104_550_685e-1),
    (2.816_035_507_792_589e-1, 1.826_034_150_449_236e-1),
    (4.580_167_776_572_274e-1, 1.691_565_193_950_025_4e-1),
    (6.178_762_444_026_438e-1, 1.495_959_888_165_767_4e-1),
    (7.554_044_083_550_03e-1, 1.246_289_712_555_338_8e-1),
    (8.656_312_023_878_318e-1, 9.515_851_168_249_279e-2),
    (9.445_750_230_732_326e-1, 6.225_352_393_864_789e-2),
    (9.894_009_349_916_499e-1, 2.715_245_941_175_409_6e-2),
];

/// Errors returned by arc-length integration and table operations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ArcError {
    /// One or more control points contain NaN or infinite coordinates.
    NonFiniteControlPoint,
    /// Computed arc length overflowed to infinity or became NaN.
    NonFiniteLength,
    /// Tolerance is non-finite or outside `[MIN_TOL, MAX_TOL]`.
    InvalidTolerance(f64),
    /// Sample count is outside `MIN_SAMPLES..=MAX_SAMPLES`.
    InvalidSamples(usize),
    /// Parameter `t` is non-finite, outside `[0.0, 1.0]`, or `t0 > t1`.
    InvalidParameter,
    /// Requested arc length `s` is non-finite or outside `[0.0, length]`.
    LengthOutOfRange { s: f64, length: f64 },
    /// Requested uniform point count is outside `1..=MAX_SAMPLES`.
    InvalidPointCount(usize),
}

impl fmt::Display for ArcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteControlPoint => write!(f, "curve contains a non-finite control point"),
            Self::NonFiniteLength => write!(f, "computed arc length is non-finite"),
            Self::InvalidTolerance(tol) => {
                write!(f, "tolerance {tol} is outside [{MIN_TOL}, {MAX_TOL}]")
            }
            Self::InvalidSamples(n) => {
                write!(
                    f,
                    "sample count {n} is outside [{MIN_SAMPLES}, {MAX_SAMPLES}]"
                )
            }
            Self::InvalidParameter => write!(f, "parameter must be finite and within [0.0, 1.0]"),
            Self::LengthOutOfRange { s, length } => {
                write!(f, "arc length {s} is outside [0.0, {length}]")
            }
            Self::InvalidPointCount(n) => {
                write!(f, "uniform point count {n} is outside [1, {MAX_SAMPLES}]")
            }
        }
    }
}

impl std::error::Error for ArcError {}

/// A 2D point/vector with `f64` precision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    /// Creates a new point `(x, y)`.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Returns `true` if both coordinates are finite (neither NaN nor infinite).
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// Euclidean distance between `self` and `other`.
    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    /// Euclidean length (magnitude) of this vector.
    #[inline]
    pub fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// Dot product of `self` and `other`.
    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    /// Scalar multiplication `self * s`.
    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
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

/// Common interface implemented by quadratic and cubic Bezier curves.
pub trait BezierCurve: Copy {
    /// Evaluates the curve position `B(t)` at parameter `t`.
    fn eval(self, t: f64) -> Pt;

    /// Evaluates the first derivative `B'(t)` at parameter `t`.
    fn derivative(self, t: f64) -> Pt;

    /// Returns `true` if all control points have finite coordinates.
    fn is_finite(self) -> bool;

    /// Returns `true` if all control points are identical (zero-length curve).
    fn is_degenerate(self) -> bool;
}

/// A quadratic Bezier curve defined by three `f64` control points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadBez {
    pub p0: Pt,
    pub p1: Pt,
    pub p2: Pt,
}

impl QuadBez {
    /// Creates a new quadratic Bezier curve.
    #[inline]
    pub const fn new(p0: Pt, p1: Pt, p2: Pt) -> Self {
        Self { p0, p1, p2 }
    }

    /// Evaluates the curve position `B(t)`.
    #[inline]
    pub fn eval(self, t: f64) -> Pt {
        let mt = 1.0 - t;
        let w0 = mt * mt;
        let w1 = 2.0 * mt * t;
        let w2 = t * t;
        Pt {
            x: w0 * self.p0.x + w1 * self.p1.x + w2 * self.p2.x,
            y: w0 * self.p0.y + w1 * self.p1.y + w2 * self.p2.y,
        }
    }

    /// Evaluates the first derivative `B'(t) = 2(1-t)(p1-p0) + 2t(p2-p1)`.
    #[inline]
    pub fn derivative(self, t: f64) -> Pt {
        let mt = 1.0 - t;
        let a = 2.0 * mt;
        let b = 2.0 * t;
        Pt {
            x: a * (self.p1.x - self.p0.x) + b * (self.p2.x - self.p1.x),
            y: a * (self.p1.y - self.p0.y) + b * (self.p2.y - self.p1.y),
        }
    }

    /// Returns `true` if all control points are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.p0.is_finite() && self.p1.is_finite() && self.p2.is_finite()
    }

    /// Returns `true` if all control points are identical.
    #[inline]
    pub fn is_degenerate(self) -> bool {
        self.p0 == self.p1 && self.p1 == self.p2
    }
}

impl BezierCurve for QuadBez {
    #[inline]
    fn eval(self, t: f64) -> Pt {
        QuadBez::eval(self, t)
    }

    #[inline]
    fn derivative(self, t: f64) -> Pt {
        QuadBez::derivative(self, t)
    }

    #[inline]
    fn is_finite(self) -> bool {
        QuadBez::is_finite(self)
    }

    #[inline]
    fn is_degenerate(self) -> bool {
        QuadBez::is_degenerate(self)
    }
}

/// A cubic Bezier curve defined by four `f64` control points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBez {
    pub p0: Pt,
    pub p1: Pt,
    pub p2: Pt,
    pub p3: Pt,
}

impl CubicBez {
    /// Creates a new cubic Bezier curve.
    #[inline]
    pub const fn new(p0: Pt, p1: Pt, p2: Pt, p3: Pt) -> Self {
        Self { p0, p1, p2, p3 }
    }

    /// Evaluates the curve position `B(t)`.
    #[inline]
    pub fn eval(self, t: f64) -> Pt {
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        let w0 = mt2 * mt;
        let w1 = 3.0 * mt2 * t;
        let w2 = 3.0 * mt * t2;
        let w3 = t2 * t;
        Pt {
            x: w0 * self.p0.x + w1 * self.p1.x + w2 * self.p2.x + w3 * self.p3.x,
            y: w0 * self.p0.y + w1 * self.p1.y + w2 * self.p2.y + w3 * self.p3.y,
        }
    }

    /// Evaluates the first derivative `B'(t) = 3(1-t)^2(p1-p0) + 6(1-t)t(p2-p1) + 3t^2(p3-p2)`.
    #[inline]
    pub fn derivative(self, t: f64) -> Pt {
        let mt = 1.0 - t;
        let w0 = 3.0 * mt * mt;
        let w1 = 6.0 * mt * t;
        let w2 = 3.0 * t * t;
        Pt {
            x: w0 * (self.p1.x - self.p0.x)
                + w1 * (self.p2.x - self.p1.x)
                + w2 * (self.p3.x - self.p2.x),
            y: w0 * (self.p1.y - self.p0.y)
                + w1 * (self.p2.y - self.p1.y)
                + w2 * (self.p3.y - self.p2.y),
        }
    }

    /// Returns `true` if all control points are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.p0.is_finite() && self.p1.is_finite() && self.p2.is_finite() && self.p3.is_finite()
    }

    /// Returns `true` if all control points are identical.
    #[inline]
    pub fn is_degenerate(self) -> bool {
        self.p0 == self.p1 && self.p1 == self.p2 && self.p2 == self.p3
    }
}

impl BezierCurve for CubicBez {
    #[inline]
    fn eval(self, t: f64) -> Pt {
        CubicBez::eval(self, t)
    }

    #[inline]
    fn derivative(self, t: f64) -> Pt {
        CubicBez::derivative(self, t)
    }

    #[inline]
    fn is_finite(self) -> bool {
        CubicBez::is_finite(self)
    }

    #[inline]
    fn is_degenerate(self) -> bool {
        CubicBez::is_degenerate(self)
    }
}

fn validate_curve<C: BezierCurve>(curve: C) -> Result<(), ArcError> {
    if !curve.is_finite() {
        return Err(ArcError::NonFiniteControlPoint);
    }
    Ok(())
}

fn validate_tol(tol: f64) -> Result<(), ArcError> {
    if !tol.is_finite() || !(MIN_TOL..=MAX_TOL).contains(&tol) {
        return Err(ArcError::InvalidTolerance(tol));
    }
    Ok(())
}

fn validate_samples(samples: usize) -> Result<(), ArcError> {
    if !(MIN_SAMPLES..=MAX_SAMPLES).contains(&samples) {
        return Err(ArcError::InvalidSamples(samples));
    }
    Ok(())
}

fn validate_param(t: f64) -> Result<(), ArcError> {
    if !t.is_finite() || !(0.0..=1.0).contains(&t) {
        return Err(ArcError::InvalidParameter);
    }
    Ok(())
}

/// Evaluates the 16-point Gauss-Legendre integral of `||B'(t)||` over `[a, b]`.
#[inline]
fn gl16_integrate<C: BezierCurve>(curve: C, a: f64, b: f64) -> f64 {
    let half = 0.5 * (b - a);
    let mid = 0.5 * (a + b);
    let mut sum = 0.0;
    for &(node, weight) in &GL16_HALF {
        let dx = half * node;
        let sp_pos = curve.derivative(mid + dx).norm();
        let sp_neg = curve.derivative(mid - dx).norm();
        sum += weight * (sp_pos + sp_neg);
    }
    half * sum
}

/// Adaptive 16-point Gauss-Legendre quadrature with recursive subdivision.
///
/// Subdivides `[a, b]` until the sum of left and right halves agrees with the
/// whole estimate within `tol` (or floating-point precision floor for large
/// curves), capped at [`MAX_DEPTH`].
fn adaptive_gl16<C: BezierCurve>(
    curve: C,
    a: f64,
    b: f64,
    whole: f64,
    tol: f64,
    depth: u32,
) -> f64 {
    if !whole.is_finite() {
        return whole;
    }
    let mid = 0.5 * (a + b);
    if mid == a || mid == b {
        return whole;
    }
    let left = gl16_integrate(curve, a, mid);
    let right = gl16_integrate(curve, mid, b);
    let sum = left + right;
    if depth >= MAX_DEPTH || !sum.is_finite() {
        return sum;
    }
    let eff_tol = tol.max(8.0 * f64::EPSILON * sum.abs());
    if (sum - whole).abs() <= eff_tol {
        return sum;
    }
    let half_tol = 0.5 * tol;
    adaptive_gl16(curve, a, mid, left, half_tol, depth + 1)
        + adaptive_gl16(curve, mid, b, right, half_tol, depth + 1)
}

#[inline]
fn integrate_range<C: BezierCurve>(curve: C, t0: f64, t1: f64, tol: f64) -> f64 {
    if t1 <= t0 {
        return 0.0;
    }
    let whole = gl16_integrate(curve, t0, t1);
    adaptive_gl16(curve, t0, t1, whole, tol, 0)
}

/// Computes the total arc length of a quadratic or cubic Bezier curve over `[0, 1]`.
///
/// Uses adaptive 16-point Gauss-Legendre quadrature with recursive subdivision
/// up to depth [`MAX_DEPTH`] until adjacent halves agree within `tol`.
pub fn arc_length<C: BezierCurve>(curve: C, tol: f64) -> Result<f64, ArcError> {
    validate_curve(curve)?;
    validate_tol(tol)?;
    if curve.is_degenerate() {
        return Ok(0.0);
    }
    let len = integrate_range(curve, 0.0, 1.0, tol);
    if !len.is_finite() {
        return Err(ArcError::NonFiniteLength);
    }
    Ok(len)
}

/// Computes the arc length of a Bezier curve over the parameter interval `[t0, t1]`.
pub fn arc_length_between<C: BezierCurve>(
    curve: C,
    t0: f64,
    t1: f64,
    tol: f64,
) -> Result<f64, ArcError> {
    validate_curve(curve)?;
    validate_tol(tol)?;
    validate_param(t0)?;
    validate_param(t1)?;
    if t0 > t1 {
        return Err(ArcError::InvalidParameter);
    }
    if curve.is_degenerate() || t0 == t1 {
        return Ok(0.0);
    }
    let len = integrate_range(curve, t0, t1, tol);
    if !len.is_finite() {
        return Err(ArcError::NonFiniteLength);
    }
    Ok(len)
}

/// Monotone cumulative arc-length lookup table for a Bezier curve.
///
/// Supports fast bracketed inversion from arc length `s` to curve parameter `t`
/// using Newton-Raphson on `L(t) - s` with a bisection safeguard.
#[derive(Clone, Debug, PartialEq)]
pub struct ArcLengthTable<C: BezierCurve> {
    curve: C,
    params: Vec<f64>,
    lengths: Vec<f64>,
    tol: f64,
}

impl<C: BezierCurve> ArcLengthTable<C> {
    /// Builds an arc-length table with `samples` entries using [`DEFAULT_TOL`].
    pub fn build(curve: C, samples: usize) -> Result<Self, ArcError> {
        Self::build_with_tol(curve, samples, DEFAULT_TOL)
    }

    /// Builds an arc-length table with `samples` entries and explicit accuracy tolerance `tol`.
    pub fn build_with_tol(curve: C, samples: usize, tol: f64) -> Result<Self, ArcError> {
        validate_curve(curve)?;
        validate_samples(samples)?;
        validate_tol(tol)?;

        let mut params = Vec::with_capacity(samples);
        let mut lengths = Vec::with_capacity(samples);
        let denom = (samples - 1) as f64;

        if curve.is_degenerate() {
            for i in 0..samples {
                let t = if i == samples - 1 {
                    1.0
                } else {
                    i as f64 / denom
                };
                params.push(t);
                lengths.push(0.0);
            }
            return Ok(Self {
                curve,
                params,
                lengths,
                tol,
            });
        }

        let seg_tol = (tol / denom).max(MIN_TOL * 0.1);
        let mut prev_t = 0.0;
        let mut accum = 0.0;
        params.push(0.0);
        lengths.push(0.0);

        for i in 1..samples {
            let t = if i == samples - 1 {
                1.0
            } else {
                i as f64 / denom
            };
            let seg = integrate_range(curve, prev_t, t, seg_tol);
            if !seg.is_finite() {
                return Err(ArcError::NonFiniteLength);
            }
            let next_accum = accum + seg;
            if !next_accum.is_finite() {
                return Err(ArcError::NonFiniteLength);
            }
            // Enforce strict non-decreasing monotonicity against floating-point edge cases.
            accum = next_accum.max(accum);
            params.push(t);
            lengths.push(accum);
            prev_t = t;
        }

        Ok(Self {
            curve,
            params,
            lengths,
            tol,
        })
    }

    /// Returns the underlying curve.
    #[inline]
    pub fn curve(&self) -> C {
        self.curve
    }

    /// Returns the total arc length of the curve (`L(1)`).
    #[inline]
    pub fn total_length(&self) -> f64 {
        self.lengths.last().copied().unwrap_or(0.0)
    }

    /// Returns the tolerance used by this table.
    #[inline]
    pub fn tol(&self) -> f64 {
        self.tol
    }

    /// Returns the number of samples in the table.
    #[inline]
    pub fn sample_count(&self) -> usize {
        self.params.len()
    }

    /// Returns the parameter values `t_i` in `[0, 1]`.
    #[inline]
    pub fn params(&self) -> &[f64] {
        &self.params
    }

    /// Returns the non-decreasing cumulative arc lengths `L(t_i)`.
    #[inline]
    pub fn lengths(&self) -> &[f64] {
        &self.lengths
    }

    /// Solves `L(t) = s` for `t in [0, 1]`, erroring if `s` is non-finite or outside `[0, L]`.
    ///
    /// For zero-length curves, `s == 0.0` (including `-0.0`) returns `Ok(0.0)`.
    pub fn t_at_length(&self, s: f64) -> Result<f64, ArcError> {
        let total = self.total_length();
        if !s.is_finite() || s < 0.0 || s > total {
            return Err(ArcError::LengthOutOfRange { s, length: total });
        }
        if total == 0.0 || s == 0.0 {
            return Ok(0.0);
        }
        if s == total {
            return Ok(1.0);
        }
        Ok(self.solve_t_at_length(s, total))
    }

    /// Solves `L(t) = s` with `s` clamped to `[0, L]`.
    ///
    /// Returns `0.0` for NaN, negative values, or zero-length curves, and `1.0`
    /// for values at or above the total length.
    pub fn t_at_length_clamped(&self, s: f64) -> f64 {
        let total = self.total_length();
        if s.is_nan() || s <= 0.0 || total == 0.0 {
            return 0.0;
        }
        if s >= total {
            return 1.0;
        }
        self.solve_t_at_length(s, total)
    }

    /// Evaluates the point at exact arc length `s`, erroring if `s` is out of `[0, L]`.
    pub fn point_at_length(&self, s: f64) -> Result<Pt, ArcError> {
        let t = self.t_at_length(s)?;
        Ok(self.curve.eval(t))
    }

    /// Evaluates the point at arc length `s`, clamping `s` to `[0, L]`.
    pub fn point_at_length_clamped(&self, s: f64) -> Pt {
        let t = self.t_at_length_clamped(s);
        self.curve.eval(t)
    }

    /// Returns `n` points equally spaced by arc length from `s = 0` to `s = L`.
    ///
    /// Returns `Err(ArcError::InvalidPointCount(n))` when `n == 0` or `n > MAX_SAMPLES`.
    /// When `n == 1`, returns `[B(0)]`.
    pub fn uniform_points(&self, n: usize) -> Result<Vec<Pt>, ArcError> {
        if n == 0 || n > MAX_SAMPLES {
            return Err(ArcError::InvalidPointCount(n));
        }
        let mut pts = Vec::with_capacity(n);
        if n == 1 {
            pts.push(self.curve.eval(0.0));
            return Ok(pts);
        }
        let total = self.total_length();
        if total == 0.0 {
            let p0 = self.curve.eval(0.0);
            pts.resize(n, p0);
            return Ok(pts);
        }
        let denom = (n - 1) as f64;
        for i in 0..n {
            let pt = if i == 0 {
                self.curve.eval(0.0)
            } else if i == n - 1 {
                self.curve.eval(1.0)
            } else {
                let s = total * (i as f64 / denom);
                let t = self.solve_t_at_length(s, total);
                self.curve.eval(t)
            };
            pts.push(pt);
        }
        Ok(pts)
    }

    /// Assumes `0.0 < s < total` and `total > 0.0`.
    fn solve_t_at_length(&self, s: f64, total: f64) -> f64 {
        let hi_idx = self
            .lengths
            .partition_point(|&len| len < s)
            .clamp(1, self.lengths.len() - 1);
        let lo_idx = hi_idx - 1;

        let base_t = self.params[lo_idx];
        let base_l = self.lengths[lo_idx];
        let mut t_lo = base_t;
        let mut t_hi = self.params[hi_idx];
        let l_hi = self.lengths[hi_idx];

        let span = l_hi - base_l;
        let mut t = if span > 0.0 {
            t_lo + (t_hi - t_lo) * ((s - base_l) / span)
        } else {
            return t_lo;
        };
        t = t.clamp(t_lo, t_hi);

        let eval_tol = (self.tol * 0.25).max(MIN_TOL * 0.1);
        let speed_floor = 1e-12 * total;
        let mut prev_abs_err = f64::INFINITY;

        for _ in 0..MAX_NEWTON_ITERS {
            let l_t = base_l + integrate_range(self.curve, base_t, t, eval_tol);
            let err = l_t - s;
            let abs_err = err.abs();
            if abs_err < self.tol {
                return t;
            }

            if err < 0.0 {
                t_lo = t;
            } else {
                t_hi = t;
            }

            let dt_bracket = t_hi - t_lo;
            if dt_bracket <= 1e-15 * t.abs().max(1.0) {
                return 0.5 * (t_lo + t_hi);
            }

            let speed = self.curve.derivative(t).norm();
            let mid = 0.5 * (t_lo + t_hi);
            let next_t = if speed > speed_floor && speed.is_finite() && abs_err < 0.9 * prev_abs_err
            {
                let candidate = t - err / speed;
                if candidate > t_lo && candidate < t_hi {
                    candidate
                } else {
                    mid
                }
            } else {
                // Cusp, near-zero derivative, stalled Newton step, or out-of-bracket step.
                mid
            };

            prev_abs_err = abs_err;
            t = next_t;
        }

        t
    }
}
