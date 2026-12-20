//! Cubic Bézier arc-length reparameterization.
//!
//! [`CubicBezier3`] is a 3D cubic Bézier over plain `[f64; 3]` points.
//! [`ArcLengthTable`] samples its cumulative arc length on a uniform parameter
//! grid (each interval integrated with 5-point Gauss-Legendre) and inverts it,
//! mapping a travelled distance `s` back to the curve parameter `t`. That gives
//! constant-speed motion along the curve.
//!
//! The module uses only `std` and has no dependency on the crate's math types.

use std::fmt;

/// Gauss-Legendre 5-point abscissae on `[-1, 1]`.
const GL_X: [f64; 5] = [
    -0.906_179_845_938_664,
    -0.538_469_310_105_683_1,
    0.0,
    0.538_469_310_105_683_1,
    0.906_179_845_938_664,
];

/// Gauss-Legendre 5-point weights matching [`GL_X`].
const GL_W: [f64; 5] = [
    0.236_926_885_056_189_08,
    0.478_628_670_499_366_47,
    0.568_888_888_888_888_9,
    0.478_628_670_499_366_47,
    0.236_926_885_056_189_08,
];

/// Total lengths below this are treated as a degenerate (point) curve.
const MIN_TOTAL_LENGTH: f64 = 1e-12;

/// Slack allowed outside `[0, 1]` / `[0, L]` before reporting `OutOfRange`.
const RANGE_SLACK: f64 = 1e-12;

/// Maximum safeguarded Newton iterations in [`ArcLengthTable::t_at_distance`].
const MAX_NEWTON_STEPS: usize = 8;

/// Errors from building or querying an arc-length table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArcLengthError {
    /// A control point or query value was NaN or infinite.
    NonFinite,
    /// Too few samples (or points) were requested.
    TooFewSamples { got: usize, min: usize },
    /// The curve has (numerically) zero length or a non-increasing table.
    DegenerateCurve,
    /// A distance or parameter lies outside its valid range.
    OutOfRange { value: f64 },
}

impl fmt::Display for ArcLengthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value"),
            Self::TooFewSamples { got, min } => {
                write!(f, "too few samples: got {got}, need at least {min}")
            }
            Self::DegenerateCurve => write!(f, "degenerate curve with zero arc length"),
            Self::OutOfRange { value } => write!(f, "value {value} out of range"),
        }
    }
}

impl std::error::Error for ArcLengthError {}

fn norm(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// A cubic Bézier curve in 3D with four finite control points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier3 {
    p: [[f64; 3]; 4],
}

impl CubicBezier3 {
    /// Build a curve, rejecting NaN or infinite coordinates.
    pub fn new(p: [[f64; 3]; 4]) -> Result<Self, ArcLengthError> {
        if p.iter().flatten().all(|c| c.is_finite()) {
            Ok(Self { p })
        } else {
            Err(ArcLengthError::NonFinite)
        }
    }

    /// The control points.
    pub fn control_points(&self) -> [[f64; 3]; 4] {
        self.p
    }

    /// Position at parameter `t` (Bernstein form; `t` is not clamped).
    pub fn eval(&self, t: f64) -> [f64; 3] {
        let u = 1.0 - t;
        let b = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        let mut out = [0.0; 3];
        for (k, o) in out.iter_mut().enumerate() {
            *o = b[0] * self.p[0][k]
                + b[1] * self.p[1][k]
                + b[2] * self.p[2][k]
                + b[3] * self.p[3][k];
        }
        out
    }

    /// First derivative `dB/dt` at parameter `t`.
    pub fn derivative(&self, t: f64) -> [f64; 3] {
        let u = 1.0 - t;
        let b = [3.0 * u * u, 6.0 * u * t, 3.0 * t * t];
        let mut out = [0.0; 3];
        for (k, o) in out.iter_mut().enumerate() {
            let d0 = self.p[1][k] - self.p[0][k];
            let d1 = self.p[2][k] - self.p[1][k];
            let d2 = self.p[3][k] - self.p[2][k];
            *o = b[0] * d0 + b[1] * d1 + b[2] * d2;
        }
        out
    }

    /// Speed `|dB/dt|` at parameter `t`.
    pub fn speed(&self, t: f64) -> f64 {
        norm(self.derivative(t))
    }

    /// Arc length between parameters `a` and `b` with one 5-point
    /// Gauss-Legendre panel. Negative when `b < a`.
    fn gauss_panel(&self, a: f64, b: f64) -> f64 {
        let half = 0.5 * (b - a);
        let mid = 0.5 * (a + b);
        let mut sum = 0.0;
        for (x, w) in GL_X.iter().zip(GL_W.iter()) {
            sum += w * self.speed(mid + half * x);
        }
        sum * half
    }

    /// Total arc length using 5-point Gauss-Legendre on `segments` equal
    /// parameter intervals (`0` is treated as `1`).
    pub fn length_gauss(&self, segments: usize) -> f64 {
        let n = segments.max(1);
        let inv = 1.0 / n as f64;
        (0..n)
            .map(|i| {
                let a = i as f64 * inv;
                let b = if i + 1 == n {
                    1.0
                } else {
                    (i + 1) as f64 * inv
                };
                self.gauss_panel(a, b)
            })
            .sum()
    }
}

/// Cumulative arc-length samples of a [`CubicBezier3`] on a uniform `t` grid.
#[derive(Debug, Clone, PartialEq)]
pub struct ArcLengthTable {
    curve: CubicBezier3,
    ts: Vec<f64>,
    lengths: Vec<f64>,
}

impl ArcLengthTable {
    /// Minimum number of table samples.
    pub const MIN_SAMPLES: usize = 2;

    /// Build a table with `samples` evenly spaced parameter values in `[0, 1]`.
    ///
    /// Each interval's length is integrated with 5-point Gauss-Legendre.
    /// Fails with `TooFewSamples` for `samples < 2` and `DegenerateCurve` when
    /// the total length is below `1e-12` or the table is not strictly
    /// increasing.
    pub fn build(curve: CubicBezier3, samples: usize) -> Result<Self, ArcLengthError> {
        if samples < Self::MIN_SAMPLES {
            return Err(ArcLengthError::TooFewSamples {
                got: samples,
                min: Self::MIN_SAMPLES,
            });
        }
        let last = samples - 1;
        let inv = 1.0 / last as f64;
        let ts: Vec<f64> = (0..samples)
            .map(|i| if i == last { 1.0 } else { i as f64 * inv })
            .collect();
        let mut lengths = Vec::with_capacity(samples);
        let mut acc = 0.0;
        lengths.push(acc);
        for w in ts.windows(2) {
            acc += curve.gauss_panel(w[0], w[1]);
            lengths.push(acc);
        }
        if !acc.is_finite() {
            return Err(ArcLengthError::NonFinite);
        }
        if acc < MIN_TOTAL_LENGTH || lengths.windows(2).any(|w| w[1] <= w[0]) {
            return Err(ArcLengthError::DegenerateCurve);
        }
        Ok(Self { curve, ts, lengths })
    }

    /// The curve this table was built from.
    pub fn curve(&self) -> &CubicBezier3 {
        &self.curve
    }

    /// Sampled parameter values (strictly increasing, `0` to `1`).
    pub fn ts(&self) -> &[f64] {
        &self.ts
    }

    /// Cumulative lengths at [`Self::ts`] (strictly increasing from `0`).
    pub fn lengths(&self) -> &[f64] {
        &self.lengths
    }

    /// Total arc length `L`.
    pub fn total_length(&self) -> f64 {
        self.lengths[self.lengths.len() - 1]
    }

    /// Index `i` of the interval `[ts[i], ts[i+1]]` containing `x` in `keys`.
    fn interval(keys: &[f64], x: f64) -> usize {
        let last_interval = keys.len() - 2;
        // partition_point returns the first index with keys[idx] > x.
        keys.partition_point(|&k| k <= x)
            .saturating_sub(1)
            .min(last_interval)
    }

    /// Arc length from `t = 0` to `t`. `t` outside `[0, 1]` by more than
    /// `1e-12` is `OutOfRange`; within the slack it is clamped.
    pub fn distance_at_t(&self, t: f64) -> Result<f64, ArcLengthError> {
        if !t.is_finite() {
            return Err(ArcLengthError::NonFinite);
        }
        if !(-RANGE_SLACK..=1.0 + RANGE_SLACK).contains(&t) {
            return Err(ArcLengthError::OutOfRange { value: t });
        }
        let t = t.clamp(0.0, 1.0);
        if t == 0.0 {
            return Ok(0.0);
        }
        if t == 1.0 {
            return Ok(self.total_length());
        }
        let i = Self::interval(&self.ts, t);
        Ok(self.local_distance(i, t))
    }

    fn local_distance(&self, i: usize, t: f64) -> f64 {
        self.lengths[i] + self.curve.gauss_panel(self.ts[i], t)
    }

    /// Parameter `t` at which the arc length from the start equals `s`.
    ///
    /// Binary search finds the table interval, a linear guess starts the
    /// solve, and up to 8 safeguarded Newton steps refine it while staying in
    /// the interval bracket (bisecting when a step would leave it or the
    /// speed vanishes). `s` outside `[0, L]` by more than `1e-12·max(L, 1)` is
    /// `OutOfRange`.
    pub fn t_at_distance(&self, s: f64) -> Result<f64, ArcLengthError> {
        if !s.is_finite() {
            return Err(ArcLengthError::NonFinite);
        }
        let total = self.total_length();
        let slack = RANGE_SLACK * total.max(1.0);
        if s < -slack || s > total + slack {
            return Err(ArcLengthError::OutOfRange { value: s });
        }
        if s <= 0.0 {
            return Ok(0.0);
        }
        if s >= total {
            return Ok(1.0);
        }
        let i = Self::interval(&self.lengths, s);
        let (mut lo, mut hi) = (self.ts[i], self.ts[i + 1]);
        let (l0, l1) = (self.lengths[i], self.lengths[i + 1]);
        let frac = ((s - l0) / (l1 - l0)).clamp(0.0, 1.0);
        let mut t = lo + frac * (hi - lo);
        let tol = 1e-14 * total.max(1.0);
        for _ in 0..MAX_NEWTON_STEPS {
            let f = self.local_distance(i, t) - s;
            if f.abs() <= tol {
                break;
            }
            if f > 0.0 {
                hi = t;
            } else {
                lo = t;
            }
            let speed = self.curve.speed(t);
            let newton = if speed > 0.0 { t - f / speed } else { f64::NAN };
            t = if newton.is_finite() && newton > lo && newton < hi {
                newton
            } else {
                0.5 * (lo + hi)
            };
        }
        Ok(t.clamp(self.ts[i], self.ts[i + 1]))
    }

    /// `n >= 2` points evenly spaced in arc length, from the start point to the
    /// end point inclusive.
    pub fn uniform_points(&self, n: usize) -> Result<Vec<[f64; 3]>, ArcLengthError> {
        if n < 2 {
            return Err(ArcLengthError::TooFewSamples { got: n, min: 2 });
        }
        let total = self.total_length();
        let last = n - 1;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let t = if k == 0 {
                0.0
            } else if k == last {
                1.0
            } else {
                self.t_at_distance(total * k as f64 / last as f64)?
            };
            out.push(self.curve.eval(t));
        }
        Ok(out)
    }
}
