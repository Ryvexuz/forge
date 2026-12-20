//! Uniform, centripetal and chordal Catmull-Rom splines in 3D, evaluated with
//! the Barry-Goldman pyramidal recursion.
//!
//! Knots follow `t[j+1] = t[j] + |P[j+1] - P[j]|^alpha` with `alpha` 0
//! (uniform), 0.5 (centripetal) or 1 (chordal). Centripetal parameterization
//! never forms cusps or self-intersections within a segment (Yuksel, Schaefer
//! and Keyser 2011).
//!
//! Segment layout:
//! - **Open** splines need at least 4 points. Segment `i` uses
//!   `P[i]..=P[i+3]` and runs from `P[i+1]` to `P[i+2]`, so the curve
//!   interpolates `P[1]..=P[n-2]` over `n - 3` segments.
//! - **Closed** splines need at least 3 points and have `n` segments. Segment
//!   `i` uses `P[i-1], P[i], P[i+1], P[i+2]` (indices modulo `n`) and runs from
//!   `P[i]` to `P[(i+1) % n]`, so the last segment ends at the first point.
//!
//! Every entry point validates its inputs and fails closed with
//! [`SplineError`]; nothing panics on bad input.
//!
//! Evaluation never forms the unbounded extrapolation ratio
//! `(t - t0) / (t1 - t0)`: the two extrapolating Barry-Goldman steps use the
//! slope-offset form `P + (t - t_k) * slope`, and every other step blends
//! with weights in `[0, 1]`. Segments whose coordinates exceed `2^1000` are
//! evaluated in a frame scaled by an exact power of two so intermediates stay
//! finite. A result that is itself beyond `f64` range is reported as
//! [`SplineError::Overflow`] rather than returned as infinity or NaN.

use std::fmt;

/// Knot spacing rule for a Catmull-Rom spline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parameterization {
    /// `alpha = 0`: unit knot intervals (classic Catmull-Rom).
    Uniform,
    /// `alpha = 0.5`: square root of the chord length.
    Centripetal,
    /// `alpha = 1`: chord length.
    Chordal,
}

impl Parameterization {
    /// Exponent applied to the chord length to get a knot interval.
    #[must_use]
    pub const fn alpha(self) -> f64 {
        match self {
            Self::Uniform => 0.0,
            Self::Centripetal => 0.5,
            Self::Chordal => 1.0,
        }
    }

    fn interval(self, chord: f64) -> f64 {
        match self {
            Self::Uniform => 1.0,
            Self::Centripetal => chord.sqrt(),
            Self::Chordal => chord,
        }
    }
}

/// Errors returned by [`CatmullRom`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplineError {
    /// Fewer than 4 points (open) or 3 points (closed).
    TooFewPoints,
    /// The point at `index` has a NaN or infinite coordinate, or its distance
    /// to the next point overflows.
    NonFinite { index: usize },
    /// Points `index` and the next one (wrapping for closed splines) coincide,
    /// which gives a zero knot interval under centripetal or chordal spacing.
    CoincidentPoints { index: usize },
    /// The knot after point `index` does not strictly exceed the one before it
    /// once accumulated in `f64`. This happens when a tiny chord follows a
    /// huge one (mixed point scales), so the tiny interval rounds away.
    DegenerateKnots { index: usize },
    /// A segment index, local parameter `u` or global parameter `s` is out of
    /// range or NaN, or a sample count is too large to allocate.
    ParamOutOfRange,
    /// The requested point or tangent lies outside the finite `f64` range,
    /// e.g. a tangent of a spline whose control points are near `f64::MAX`.
    Overflow,
}

impl fmt::Display for SplineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewPoints => write!(f, "too few control points"),
            Self::NonFinite { index } => write!(f, "non-finite control point at index {index}"),
            Self::CoincidentPoints { index } => {
                write!(f, "control point {index} coincides with the next point")
            }
            Self::DegenerateKnots { index } => {
                write!(
                    f,
                    "knot interval after control point {index} vanishes in f64"
                )
            }
            Self::ParamOutOfRange => write!(f, "parameter out of range"),
            Self::Overflow => write!(f, "result exceeds the finite f64 range"),
        }
    }
}

impl std::error::Error for SplineError {}

/// A validated Catmull-Rom spline.
#[derive(Debug, Clone, PartialEq)]
pub struct CatmullRom {
    points: Vec<[f64; 3]>,
    /// Open: one knot per point (`knots[0] == 0`). Closed: `n + 3` knots for
    /// the wrapped sequence `P[n-1], P[0], .., P[n-1], P[0], P[1]`.
    knots: Vec<f64>,
    closed: bool,
}

type Vec3 = [f64; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `wa * a + wb * b`.
fn lin(wa: f64, a: Vec3, wb: f64, b: Vec3) -> Vec3 {
    [
        wa * a[0] + wb * b[0],
        wa * a[1] + wb * b[1],
        wa * a[2] + wb * b[2],
    ]
}

fn norm(a: Vec3) -> f64 {
    a[0].hypot(a[1]).hypot(a[2])
}

impl CatmullRom {
    /// Builds a spline through `points`.
    ///
    /// # Errors
    /// [`SplineError::TooFewPoints`], [`SplineError::NonFinite`],
    /// [`SplineError::CoincidentPoints`] (centripetal/chordal only) or
    /// [`SplineError::DegenerateKnots`].
    pub fn new(
        points: Vec<[f64; 3]>,
        param: Parameterization,
        closed: bool,
    ) -> Result<Self, SplineError> {
        let n = points.len();
        let min = if closed { 3 } else { 4 };
        if n < min {
            return Err(SplineError::TooFewPoints);
        }
        if let Some(index) = points.iter().position(|p| p.iter().any(|c| !c.is_finite())) {
            return Err(SplineError::NonFinite { index });
        }

        // Interval between point `i` and its successor (wrapping when closed).
        let pairs = if closed { n } else { n - 1 };
        let mut intervals = Vec::with_capacity(pairs);
        for i in 0..pairs {
            let chord = norm(sub(points[(i + 1) % n], points[i]));
            if !chord.is_finite() {
                return Err(SplineError::NonFinite { index: i });
            }
            let dt = param.interval(chord);
            if dt.is_nan() || dt <= 0.0 {
                return Err(SplineError::CoincidentPoints { index: i });
            }
            intervals.push(dt);
        }

        // Every knot must be finite and strictly above its predecessor:
        // accumulation can overflow, or round a small interval away after a
        // large one, and either would divide by zero during evaluation.
        let mut knots = Vec::with_capacity(n + 3);
        knots.push(0.0);
        let steps = if closed { n + 2 } else { n - 1 };
        for j in 0..steps {
            // Closed: wrapped sequence index j maps to point (j + n - 1) % n.
            let i = if closed { (j + n - 1) % n } else { j };
            let next = knots[j] + intervals[i];
            if !next.is_finite() {
                return Err(SplineError::NonFinite { index: i });
            }
            if next <= knots[j] {
                return Err(SplineError::DegenerateKnots { index: i });
            }
            knots.push(next);
        }

        Ok(Self {
            points,
            knots,
            closed,
        })
    }

    /// Control points as given to [`CatmullRom::new`].
    #[must_use]
    pub fn points(&self) -> &[[f64; 3]] {
        &self.points
    }

    /// Knot vector (see the type-level docs for the closed layout).
    #[must_use]
    pub fn knots(&self) -> &[f64] {
        &self.knots
    }

    /// Whether the spline wraps around.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Number of curve segments: `n - 3` (open) or `n` (closed).
    #[must_use]
    pub fn segment_count(&self) -> usize {
        if self.closed {
            self.points.len()
        } else {
            self.points.len() - 3
        }
    }

    /// Knot-space length of `segment`, i.e. `t2 - t1`. Dividing
    /// [`CatmullRom::tangent`] by this gives the derivative with respect to the
    /// knot parameter, which is continuous across segments.
    ///
    /// # Errors
    /// [`SplineError::ParamOutOfRange`] for a bad segment index.
    pub fn knot_span(&self, segment: usize) -> Result<f64, SplineError> {
        let (_, t) = self.segment_data(segment)?;
        Ok(t[2] - t[1])
    }

    fn segment_data(&self, segment: usize) -> Result<([Vec3; 4], [f64; 4]), SplineError> {
        if segment >= self.segment_count() {
            return Err(SplineError::ParamOutOfRange);
        }
        let n = self.points.len();
        let p = if self.closed {
            [
                self.points[(segment + n - 1) % n],
                self.points[segment],
                self.points[(segment + 1) % n],
                self.points[(segment + 2) % n],
            ]
        } else {
            [
                self.points[segment],
                self.points[segment + 1],
                self.points[segment + 2],
                self.points[segment + 3],
            ]
        };
        let k = &self.knots[segment..segment + 4];
        Ok((p, [k[0], k[1], k[2], k[3]]))
    }

    fn check_u(u: f64) -> Result<(), SplineError> {
        if (0.0..=1.0).contains(&u) {
            Ok(())
        } else {
            Err(SplineError::ParamOutOfRange)
        }
    }

    /// Point on `segment` at local parameter `u` in `[0, 1]`.
    ///
    /// # Errors
    /// [`SplineError::ParamOutOfRange`] for a bad segment index or `u`;
    /// [`SplineError::Overflow`] when the result exceeds the `f64` range.
    pub fn eval(&self, segment: usize, u: f64) -> Result<[f64; 3], SplineError> {
        Self::check_u(u)?;
        let (p, t) = self.segment_data(segment)?;
        finite(eval_segment(&p, &t, u).0)
    }

    /// Derivative of [`CatmullRom::eval`] with respect to `u`.
    ///
    /// # Errors
    /// [`SplineError::ParamOutOfRange`] for a bad segment index or `u`;
    /// [`SplineError::Overflow`] when the result exceeds the `f64` range.
    pub fn tangent(&self, segment: usize, u: f64) -> Result<[f64; 3], SplineError> {
        Self::check_u(u)?;
        let (p, t) = self.segment_data(segment)?;
        finite(eval_segment(&p, &t, u).1)
    }

    /// Point at global parameter `s` in `[0, segment_count]`; segment
    /// `floor(s)` at `u = fract(s)`, with `s == segment_count` mapping to the
    /// end of the last segment.
    ///
    /// # Errors
    /// [`SplineError::ParamOutOfRange`] when `s` is NaN or outside the range;
    /// [`SplineError::Overflow`] when the point exceeds the `f64` range.
    pub fn eval_global(&self, s: f64) -> Result<[f64; 3], SplineError> {
        let count = self.segment_count();
        #[allow(clippy::cast_precision_loss)]
        let max = count as f64;
        if !(0.0..=max).contains(&s) {
            return Err(SplineError::ParamOutOfRange);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let segment = (s.floor() as usize).min(count - 1);
        #[allow(clippy::cast_precision_loss)]
        let u = (s - segment as f64).clamp(0.0, 1.0);
        self.eval(segment, u)
    }

    /// Samples every segment at `u = k / n_per_segment` for
    /// `k in 0..n_per_segment`, then appends the end of the last segment.
    /// Returns `segment_count * n_per_segment + 1` points, or none when
    /// `n_per_segment` is 0. For closed splines the final point equals the
    /// first.
    ///
    /// # Errors
    /// [`SplineError::ParamOutOfRange`] when the point count overflows `usize`
    /// or the output buffer cannot be allocated; [`SplineError::Overflow`]
    /// when a sampled point is outside the finite `f64` range.
    pub fn sample(&self, n_per_segment: usize) -> Result<Vec<[f64; 3]>, SplineError> {
        if n_per_segment == 0 {
            return Ok(Vec::new());
        }
        let count = self.segment_count();
        let total = count
            .checked_mul(n_per_segment)
            .and_then(|c| c.checked_add(1))
            .ok_or(SplineError::ParamOutOfRange)?;
        let mut out = Vec::new();
        out.try_reserve_exact(total)
            .map_err(|_| SplineError::ParamOutOfRange)?;
        #[allow(clippy::cast_precision_loss)]
        let step = 1.0 / n_per_segment as f64;
        for seg in 0..count {
            let (p, t) = self.segment_data(seg)?;
            for k in 0..n_per_segment {
                #[allow(clippy::cast_precision_loss)]
                let u = k as f64 * step;
                out.push(finite(eval_segment(&p, &t, u).0)?);
            }
        }
        let (p, t) = self.segment_data(count - 1)?;
        out.push(finite(eval_segment(&p, &t, 1.0).0)?);
        Ok(out)
    }
}

fn finite(v: Vec3) -> Result<Vec3, SplineError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(v)
    } else {
        Err(SplineError::Overflow)
    }
}

/// Coordinates above this magnitude are evaluated in a scaled frame. With
/// every coordinate at most `2^1000`, chords stay below `4 * 2^1000` and the
/// Barry-Goldman intermediates below `8 * 2^1000`, well inside `f64::MAX`
/// (about `2^1024`).
const SCALE_THRESHOLD_EXP: i32 = 1000;
/// Exact power-of-two shrink applied to large segments.
const SCALE_SHIFT_EXP: i32 = 64;

/// Evaluates one segment at local parameter `u`; returns the point and its
/// derivative with respect to `u`.
///
/// Segments with a coordinate above `2^1000` are shrunk by `2^-64` before the
/// recursion and grown back afterwards. Both factors are powers of two, so
/// the rescaling is exact apart from coordinates below `2^-1010`, which are
/// far beneath the rounding error of such a segment anyway.
///
/// The exact endpoints `u = 0` and `u = 1` return `p[1]` and `p[2]` as the
/// position. The recursion blends two equal points there with weights that
/// round independently, so it can land one ulp past the control point, which
/// overflows when the point sits at `f64::MAX` or flushes a subnormal
/// coordinate in the scaled frame.
fn eval_segment(p: &[Vec3; 4], k: &[f64; 4], u: f64) -> (Vec3, Vec3) {
    let (c, d) = eval_segment_raw(p, k, u);
    if u == 0.0 {
        (p[1], d)
    } else if u == 1.0 {
        (p[2], d)
    } else {
        (c, d)
    }
}

fn eval_segment_raw(p: &[Vec3; 4], k: &[f64; 4], u: f64) -> (Vec3, Vec3) {
    let span = k[2] - k[1];
    let max = p
        .iter()
        .flat_map(|q| q.iter())
        .fold(0.0_f64, |m, c| m.max(c.abs()));
    if max <= 2f64.powi(SCALE_THRESHOLD_EXP) {
        let (c, d_dt) = barry_goldman(p, k, u);
        return (c, scale(span, d_dt));
    }
    let down = 2f64.powi(-SCALE_SHIFT_EXP);
    let up = 2f64.powi(SCALE_SHIFT_EXP);
    let q = p.map(|v| scale(down, v));
    let (c, d_dt) = barry_goldman(&q, k, u);
    (scale(up, c), scale(up, scale(span, d_dt)))
}

/// Barry-Goldman recursion at local parameter `u`; returns the point and its
/// derivative with respect to the knot parameter `t`.
///
/// `t` lies in `[t1, t2]`, so `a2`, `b1`, `b2` and `c` blend with weights in
/// `[0, 1]`. `a1` and `a3` extrapolate the outer chords; they use the
/// slope-offset form `P + (t - t_k) * slope` because the equivalent weights
/// `(t - t0) / (t1 - t0)` and `(t3 - t) / (t3 - t2)` overflow when a tiny knot
/// interval sits next to a huge one. The offsets are bounded by
/// `chord_out^(1 - alpha) * chord_mid^alpha <= max(chord_out, chord_mid)`.
fn barry_goldman(p: &[Vec3; 4], k: &[f64; 4], u: f64) -> (Vec3, Vec3) {
    let [t0, t1, t2, t3] = *k;
    let t = t1 + u * (t2 - t1);

    let da1 = div(sub(p[1], p[0]), t1 - t0);
    let da2 = div(sub(p[2], p[1]), t2 - t1);
    let da3 = div(sub(p[3], p[2]), t3 - t2);
    let a1 = add(p[1], scale(t - t1, da1));
    let a2 = lin((t2 - t) / (t2 - t1), p[1], (t - t1) / (t2 - t1), p[2]);
    let a3 = add(p[2], scale(t - t2, da3));

    let b1 = lin((t2 - t) / (t2 - t0), a1, (t - t0) / (t2 - t0), a2);
    let b2 = lin((t3 - t) / (t3 - t1), a2, (t - t1) / (t3 - t1), a3);
    let db1 = add(
        div(sub(a2, a1), t2 - t0),
        lin((t2 - t) / (t2 - t0), da1, (t - t0) / (t2 - t0), da2),
    );
    let db2 = add(
        div(sub(a3, a2), t3 - t1),
        lin((t3 - t) / (t3 - t1), da2, (t - t1) / (t3 - t1), da3),
    );

    let c = lin((t2 - t) / (t2 - t1), b1, (t - t1) / (t2 - t1), b2);
    let dc = add(
        div(sub(b2, b1), t2 - t1),
        lin((t2 - t) / (t2 - t1), db1, (t - t1) / (t2 - t1), db2),
    );
    (c, dc)
}

/// Component-wise `a / d`. Dividing directly avoids `1.0 / d` overflowing to
/// infinity when `d` is subnormal.
fn div(a: Vec3, d: f64) -> Vec3 {
    [a[0] / d, a[1] / d, a[2] / d]
}

fn scale(s: f64, a: Vec3) -> Vec3 {
    [s * a[0], s * a[1], s * a[2]]
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
