//! Cubic Bezier fitting of sampled 2D paths (Schneider, "An Algorithm for
//! Automatically Fitting Digitized Curves", Graphics Gems, 1990).
//!
//! [`fit_curve`] turns a polyline of samples into a G1-continuous chain of
//! cubic Bezier segments such that every sample lies within `max_error` of the
//! fitted spline:
//!
//! 1. Consecutive duplicate samples are removed. The path's end tangents are
//!    estimated from a parabola through the first (last) three samples.
//! 2. Each span of samples is given chord-length parameters
//!    ([`chord_length_params`]) and fitted with a cubic whose end tangent
//!    *directions* are fixed; the two tangent magnitudes come from a 2x2
//!    least-squares solve.
//! 3. The parametric error is measured as a true distance (via `hypot`, so it
//!    neither overflows nor underflows at extreme scales) and compared with
//!    `max_error` directly; a non-finite error never passes. If it is too
//!    large, up to [`MAX_REPARAM_ITERATIONS`] Newton-Raphson steps move every
//!    parameter towards the nearest point of the current cubic and the fit is
//!    repeated.
//! 4. If the span still does not fit, it is split at the sample with the
//!    largest error. Both halves share that sample and an exactly opposed
//!    centre tangent, so the joint is G1-continuous.
//!
//! The error is the distance between a sample and the curve *at that sample's
//! parameter*, which is never smaller than the distance to the nearest point
//! of the curve, so the tolerance holds for the true point-to-curve distance.
//!
//! When the least-squares magnitudes are degenerate (non-positive, below
//! `1e-6` of the span chord, or non-finite), the Wu-Barsky heuristic places
//! both handles at a third of the chord along the tangents.
//!
//! Everything validates its inputs and fails closed with [`FitError`];
//! nothing panics on bad input. All arithmetic is plain IEEE-754 `f64` with no
//! fused operations or hashing, so output is identical across platforms.

use std::fmt;
use std::ops::{Add, Mul, Neg, Sub};

/// Newton-Raphson reparametrisation passes tried before a span is split.
pub const MAX_REPARAM_ITERATIONS: usize = 4;

/// Upper bound on the number of segments [`fit_curve`] will emit.
pub const MAX_SEGMENTS: usize = 10_000;

/// A point or vector in the plane.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct P2 {
    pub x: f64,
    pub y: f64,
}

impl P2 {
    /// Builds a point from its coordinates.
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Dot product.
    #[must_use]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    /// Euclidean length, computed without intermediate overflow.
    #[must_use]
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// Euclidean distance to `other`.
    #[must_use]
    pub fn distance(self, other: Self) -> f64 {
        (self - other).length()
    }

    /// `true` when both coordinates are finite.
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// Unit vector in the same direction, or `None` for a zero, subnormal
    /// overflowing or non-finite vector.
    fn normalized(self) -> Option<Self> {
        let len = self.length();
        if len > 0.0 && len.is_finite() {
            let unit = Self::new(self.x / len, self.y / len);
            unit.is_finite().then_some(unit)
        } else {
            None
        }
    }

    /// The vector rotated a quarter turn counter-clockwise.
    fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }
}

impl Add for P2 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl Sub for P2 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl Mul<f64> for P2 {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

impl Neg for P2 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

/// A cubic Bezier segment with control points `p0..p3`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub p0: P2,
    pub p1: P2,
    pub p2: P2,
    pub p3: P2,
}

impl CubicBezier {
    /// Point on the curve at parameter `t` (Bernstein form). `t = 0` returns
    /// `p0` and `t = 1` returns `p3` exactly.
    #[must_use]
    pub fn eval(&self, t: f64) -> P2 {
        let s = 1.0 - t;
        let b0 = s * s * s;
        let b1 = 3.0 * s * s * t;
        let b2 = 3.0 * s * t * t;
        let b3 = t * t * t;
        P2::new(
            b0 * self.p0.x + b1 * self.p1.x + b2 * self.p2.x + b3 * self.p3.x,
            b0 * self.p0.y + b1 * self.p1.y + b2 * self.p2.y + b3 * self.p3.y,
        )
    }

    /// First derivative `dB/dt` at parameter `t`.
    #[must_use]
    pub fn derivative(&self, t: f64) -> P2 {
        let s = 1.0 - t;
        let d0 = (self.p1 - self.p0) * 3.0;
        let d1 = (self.p2 - self.p1) * 3.0;
        let d2 = (self.p3 - self.p2) * 3.0;
        d0 * (s * s) + d1 * (2.0 * s * t) + d2 * (t * t)
    }

    /// Second derivative `d2B/dt2` at parameter `t`.
    #[must_use]
    pub fn second_derivative(&self, t: f64) -> P2 {
        let s = 1.0 - t;
        let e0 = (self.p2 - self.p1 * 2.0 + self.p0) * 6.0;
        let e1 = (self.p3 - self.p2 * 2.0 + self.p1) * 6.0;
        e0 * s + e1 * t
    }

    fn is_finite(&self) -> bool {
        self.p0.is_finite() && self.p1.is_finite() && self.p2.is_finite() && self.p3.is_finite()
    }
}

/// Why [`fit_curve`] refused its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitError {
    /// Fewer than two input points.
    TooFewPoints,
    /// A coordinate or the tolerance is NaN or infinite, or the path is so
    /// large that its lengths or the fitted control points overflow `f64`.
    NonFinite,
    /// `max_error` is zero or negative.
    NonPositiveTolerance,
    /// Every input point is the same point.
    AllCoincident,
    /// Meeting the tolerance would need more than [`MAX_SEGMENTS`] segments.
    TooManySegments,
}

impl fmt::Display for FitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewPoints => write!(f, "bezier fit needs at least two points"),
            Self::NonFinite => write!(f, "bezier fit input is non-finite or overflows"),
            Self::NonPositiveTolerance => write!(f, "bezier fit tolerance must be positive"),
            Self::AllCoincident => write!(f, "bezier fit points are all coincident"),
            Self::TooManySegments => {
                write!(f, "bezier fit would exceed {MAX_SEGMENTS} segments")
            }
        }
    }
}

impl std::error::Error for FitError {}

/// Fits a chain of cubic Bezier segments to `points` so that every point lies
/// within `max_error` of the result.
///
/// Consecutive segments share endpoints exactly and have opposed, collinear
/// handles at each joint. The first segment starts at `points[0]` and the last
/// ends at the last point. Two distinct points yield one straight segment with
/// handles at 1/3 and 2/3 of the chord.
///
/// # Errors
///
/// - [`FitError::TooFewPoints`] for fewer than two points.
/// - [`FitError::NonFinite`] for a NaN or infinite coordinate or tolerance,
///   or a path whose lengths overflow.
/// - [`FitError::NonPositiveTolerance`] for `max_error <= 0`.
/// - [`FitError::AllCoincident`] when no two points differ.
/// - [`FitError::TooManySegments`] when more than [`MAX_SEGMENTS`] would be
///   needed.
pub fn fit_curve(points: &[P2], max_error: f64) -> Result<Vec<CubicBezier>, FitError> {
    if max_error.is_nan() || max_error.is_infinite() {
        return Err(FitError::NonFinite);
    }
    if max_error <= 0.0 {
        return Err(FitError::NonPositiveTolerance);
    }
    if points.len() < 2 {
        return Err(FitError::TooFewPoints);
    }
    if !points.iter().all(|p| p.is_finite()) {
        return Err(FitError::NonFinite);
    }

    let mut pts: Vec<P2> = Vec::with_capacity(points.len());
    for &p in points {
        if pts.last() != Some(&p) {
            pts.push(p);
        }
    }
    if pts.len() < 2 {
        return Err(FitError::AllCoincident);
    }
    let path_length: f64 = pts.windows(2).map(|w| w[0].distance(w[1])).sum();
    if !path_length.is_finite() {
        return Err(FitError::NonFinite);
    }

    let last = pts.len() - 1;
    if last == 1 {
        let (a, b) = (pts[0], pts[1]);
        let d = b - a;
        return Ok(vec![CubicBezier {
            p0: a,
            p1: a + d * (1.0 / 3.0),
            p2: a + d * (2.0 / 3.0),
            p3: b,
        }]);
    }

    let (Some(t_start), Some(t_end)) = (
        end_tangent(pts[0], pts[1], pts[2]),
        end_tangent(pts[last], pts[last - 1], pts[last - 2]),
    ) else {
        return Err(FitError::NonFinite);
    };

    let mut out: Vec<CubicBezier> = Vec::new();
    // Work stack of (first, last, left tangent, right tangent); the left half
    // of a split is pushed last so segments come out in path order.
    let mut stack = vec![(0usize, last, t_start, t_end)];
    while let Some((first, end, t1, t2)) = stack.pop() {
        let span = &pts[first..=end];
        match fit_span(span, t1, t2, max_error) {
            SpanFit::Fitted(curve) => {
                if out.len() == MAX_SEGMENTS {
                    return Err(FitError::TooManySegments);
                }
                if !curve.is_finite() {
                    return Err(FitError::NonFinite);
                }
                out.push(curve);
            }
            SpanFit::Split(local) => {
                let split = first + local;
                let centre = centre_tangent(&pts, split).ok_or(FitError::NonFinite)?;
                stack.push((split, end, -centre, t2));
                stack.push((first, split, t1, centre));
            }
        }
    }
    Ok(out)
}

/// Largest squared distance between `points[i]` and `curve.eval(params[i])`,
/// with the index of the first point attaining it.
///
/// Only the first `min(points.len(), params.len())` pairs are considered.
/// Returns `(0.0, 0)` when there are none. NaN distances are never selected.
#[must_use]
pub fn max_sq_distance(curve: &CubicBezier, points: &[P2], params: &[f64]) -> (f64, usize) {
    let mut max = 0.0;
    let mut index = 0;
    for (i, (&p, &u)) in points.iter().zip(params).enumerate() {
        let d = curve.eval(u) - p;
        let sq = d.dot(d);
        if sq > max {
            max = sq;
            index = i;
        }
    }
    (max, index)
}

/// Chord-length parameters for `points`: `0` at the first point, `1` at the
/// last, and proportional to the cumulative polyline length in between.
///
/// The result is non-decreasing and lies in `[0, 1]`. An empty input yields
/// an empty vector and a single point yields `[0.0]`. When the total length
/// is zero or not finite the parameters fall back to uniform spacing.
#[must_use]
pub fn chord_length_params(points: &[P2]) -> Vec<f64> {
    let n = points.len();
    if n < 2 {
        return vec![0.0; n];
    }
    let mut params = Vec::with_capacity(n);
    params.push(0.0);
    let mut acc = 0.0;
    for w in points.windows(2) {
        acc += w[0].distance(w[1]);
        params.push(acc);
    }
    if acc > 0.0 && acc.is_finite() {
        for u in &mut params {
            *u = (*u / acc).clamp(0.0, 1.0);
        }
    } else {
        let denom = (n - 1) as f64;
        for (i, u) in params.iter_mut().enumerate() {
            *u = i as f64 / denom;
        }
    }
    params
}

/// Largest distance between `points[i]` and `curve.eval(params[i])`, with the
/// index of the first point attaining it.
///
/// Unlike [`max_sq_distance`] this works on unsquared lengths, so it is exact
/// for errors near `f64::MAX` or `f64::MIN_POSITIVE` where squaring would
/// overflow to infinity or underflow to zero. A NaN or infinite distance is
/// reported as `f64::INFINITY` so it can never pass a tolerance check.
fn max_distance(curve: &CubicBezier, points: &[P2], params: &[f64]) -> (f64, usize) {
    let mut max = 0.0;
    let mut index = 0;
    for (i, (&p, &u)) in points.iter().zip(params).enumerate() {
        let mut dist = (curve.eval(u) - p).length();
        if !dist.is_finite() {
            dist = f64::INFINITY;
        }
        if dist > max {
            max = dist;
            index = i;
            if dist == f64::INFINITY {
                break;
            }
        }
    }
    (max, index)
}

enum SpanFit {
    Fitted(CubicBezier),
    /// Split at this index into the span (always interior).
    Split(usize),
}

/// Fits one span with fixed unit end tangents, reparametrising up to
/// [`MAX_REPARAM_ITERATIONS`] times before asking for a split.
fn fit_span(span: &[P2], t1: P2, t2: P2, max_error: f64) -> SpanFit {
    let n = span.len();
    if n == 2 {
        return SpanFit::Fitted(heuristic(span, t1, t2));
    }
    let mut params = chord_length_params(span);
    let mut curve = generate_bezier(span, &params, t1, t2);
    let (mut err, mut split) = max_distance(&curve, span, &params);
    if err <= max_error {
        return SpanFit::Fitted(curve);
    }
    let mut best = (err, split);
    for _ in 0..MAX_REPARAM_ITERATIONS {
        reparameterize(&curve, span, &mut params);
        curve = generate_bezier(span, &params, t1, t2);
        (err, split) = max_distance(&curve, span, &params);
        if err <= max_error {
            return SpanFit::Fitted(curve);
        }
        if err < best.0 {
            best = (err, split);
        }
    }
    SpanFit::Split(best.1.clamp(1, n - 2))
}

/// Least-squares cubic with end points pinned to the span ends and handles
/// along `t1` (at the start) and `t2` (at the end).
fn generate_bezier(span: &[P2], params: &[f64], t1: P2, t2: P2) -> CubicBezier {
    let first = span[0];
    let last = span[span.len() - 1];
    let (mut c00, mut c01, mut c11) = (0.0, 0.0, 0.0);
    let (mut x0, mut x1) = (0.0, 0.0);
    for (&p, &u) in span.iter().zip(params) {
        let s = 1.0 - u;
        let b0 = s * s * s;
        let b1 = 3.0 * s * s * u;
        let b2 = 3.0 * s * u * u;
        let b3 = u * u * u;
        let a1 = t1 * b1;
        let a2 = t2 * b2;
        c00 += a1.dot(a1);
        c01 += a1.dot(a2);
        c11 += a2.dot(a2);
        let tmp = p - (first * (b0 + b1) + last * (b2 + b3));
        x0 += a1.dot(tmp);
        x1 += a2.dot(tmp);
    }
    let det = c00 * c11 - c01 * c01;
    let seg_len = first.distance(last);
    let eps = 1.0e-6 * seg_len;
    if det != 0.0 && det.is_finite() {
        let alpha_l = (x0 * c11 - x1 * c01) / det;
        let alpha_r = (c00 * x1 - c01 * x0) / det;
        if alpha_l.is_finite() && alpha_r.is_finite() && alpha_l > eps && alpha_r > eps {
            return CubicBezier {
                p0: first,
                p1: first + t1 * alpha_l,
                p2: last + t2 * alpha_r,
                p3: last,
            };
        }
    }
    heuristic(span, t1, t2)
}

/// Wu-Barsky fallback: both handles a third of the chord along the tangents.
/// A closed span (chord zero) uses its polyline length instead so the end
/// tangents keep a direction.
fn heuristic(span: &[P2], t1: P2, t2: P2) -> CubicBezier {
    let first = span[0];
    let last = span[span.len() - 1];
    let mut dist = first.distance(last);
    if dist <= 0.0 {
        dist = span.windows(2).map(|w| w[0].distance(w[1])).sum();
    }
    let h = dist / 3.0;
    CubicBezier {
        p0: first,
        p1: first + t1 * h,
        p2: last + t2 * h,
        p3: last,
    }
}

/// One Newton-Raphson step per parameter towards the nearest curve point.
/// End parameters stay pinned at 0 and 1; non-finite or degenerate steps keep
/// the old value and every parameter stays in `[0, 1]`.
fn reparameterize(curve: &CubicBezier, span: &[P2], params: &mut [f64]) {
    let n = params.len();
    for i in 1..n.saturating_sub(1) {
        let u = params[i];
        let d = curve.eval(u) - span[i];
        let q1 = curve.derivative(u);
        let q2 = curve.second_derivative(u);
        let num = d.dot(q1);
        let den = q1.dot(q1) + d.dot(q2);
        if den > 0.0 && den.is_finite() && num.is_finite() {
            let next = u - num / den;
            if next.is_finite() {
                params[i] = next.clamp(0.0, 1.0);
            }
        }
    }
}

/// Unit tangent at `a` pointing into the path `a -> b -> c`: the derivative
/// at `a` of the parabola through the three points under chord-length
/// parametrisation. This is second-order accurate, unlike the chord `b - a`,
/// and always has a positive component along `b - a`. Falls back to the chord
/// direction if the estimate degenerates.
fn end_tangent(a: P2, b: P2, c: P2) -> Option<P2> {
    let d1 = (b - a).normalized()?;
    let la = a.distance(b);
    let lb = b.distance(c);
    let Some(d2) = (c - b).normalized() else {
        return Some(d1);
    };
    let w = la / (la + lb);
    if !w.is_finite() {
        return Some(d1);
    }
    // Newton form: Q'(0) = [a,b] - la * [a,b,c] = d1 + w * (d1 - d2).
    Some((d1 * (1.0 + w) - d2 * w).normalized().unwrap_or(d1))
}

/// Unit tangent at interior point `i`, pointing back towards `pts[i - 1]`.
/// When the neighbours coincide (a hairpin) the perpendicular of the incoming
/// chord is used instead.
fn centre_tangent(pts: &[P2], i: usize) -> Option<P2> {
    (pts[i - 1] - pts[i + 1])
        .normalized()
        .or_else(|| (pts[i] - pts[i - 1]).perp().normalized())
}
