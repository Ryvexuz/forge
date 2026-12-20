//! Cubic Bézier arc-length reparameterization.
//!
//! [`CubicBezier3`] is a 3D cubic Bézier over plain `[f64; 3]` points.
//! [`ArcLengthTable`] samples its cumulative arc length on a uniform parameter
//! grid (each interval integrated with adaptive 5-point Gauss-Legendre) and
//! inverts it, mapping a travelled distance `s` back to the curve parameter
//! `t`. That gives constant-speed motion along the curve.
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

/// Relative tolerance for adaptive interval integration in [`ArcLengthTable`].
const ADAPTIVE_REL_TOL: f64 = 1e-13;

/// Absolute convergence floor of adaptive integration, as a multiple of
/// `speed_bound · width` (see [`CubicBezier3::speed_bound`]). Evaluating
/// `|B'(t)|` rounds with an absolute error of a few `f64::EPSILON ·
/// speed_bound`, so where the speed is tiny (between close cusps, near-cusp
/// bends) the relative test alone can never pass and every sub-panel would
/// recurse. `64 · EPSILON` sits well above that noise and below
/// [`ADAPTIVE_REL_TOL`] times any non-negligible piece.
const ADAPTIVE_ABS_FLOOR: f64 = 64.0 * f64::EPSILON;

/// Maximum bisection depth of adaptive interval integration.
const ADAPTIVE_MAX_DEPTH: u32 = 24;

/// Maximum number of panel bisections per adaptively integrated piece.
/// Refinement only recurses where the estimate has not converged (cusps,
/// tight bends), which normally takes a few bisections per level; this cap
/// bounds the worst case so it can never approach `2^ADAPTIVE_MAX_DEPTH`.
const ADAPTIVE_MAX_SPLITS: u32 = 4096;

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

    /// Parameters in `(0, 1)` where `|B'(t)|^2` has a critical point, i.e. the
    /// sign changes of the cubic `g(t) = B'(t) · B''(t)`, sorted ascending.
    ///
    /// The speed `|B'|` is smooth except where `B'` vanishes (a cusp), and
    /// every such zero is a minimum of `|B'|^2`, hence one of these points.
    /// Splitting quadrature here puts each kink on a panel endpoint, where
    /// Gauss-Legendre stays accurate; without it a kink just past a panel's
    /// last node is invisible to both a panel and its halves (the integrand
    /// is an exact quadratic up to the kink), so adaptive refinement would
    /// accept a wrong result.
    fn speed_breaks(&self) -> Vec<f64> {
        let mut c = [0.0; 4];
        for k in 0..3 {
            // B'/3 = d0 + 2 e t + q t^2, B''/6 = e + q t.
            let d0 = self.p[1][k] - self.p[0][k];
            let d1 = self.p[2][k] - self.p[1][k];
            let d2 = self.p[3][k] - self.p[2][k];
            let e = d1 - d0;
            let q = d0 - 2.0 * d1 + d2;
            c[0] += d0 * e;
            c[1] += d0 * q + 2.0 * e * e;
            c[2] += 3.0 * e * q;
            c[3] += q * q;
        }
        if !c.iter().all(|v| v.is_finite()) {
            return Vec::new();
        }
        let g = |t: f64| ((c[3] * t + c[2]) * t + c[1]) * t + c[0];
        // Split [0, 1] at the roots of g' = c1 + 2 c2 t + 3 c3 t^2 so g is
        // monotone on each piece, then bisect pieces with a sign change.
        let mut nodes = vec![0.0];
        let (qa, qb, qc) = (3.0 * c[3], 2.0 * c[2], c[1]);
        let mut crit = Vec::new();
        if qa != 0.0 {
            let disc = qb * qb - 4.0 * qa * qc;
            if disc >= 0.0 {
                let r = -0.5 * (qb + qb.signum() * disc.sqrt());
                if r != 0.0 {
                    crit.push(qc / r);
                }
                crit.push(r / qa);
            }
        } else if qb != 0.0 {
            crit.push(-qc / qb);
        }
        crit.retain(|t| t.is_finite() && *t > 0.0 && *t < 1.0);
        crit.sort_by(f64::total_cmp);
        nodes.extend(crit);
        nodes.push(1.0);
        let mut out = Vec::new();
        for w in nodes.windows(2) {
            let (mut lo, mut hi) = (w[0], w[1]);
            let (glo, ghi) = (g(lo), g(hi));
            if glo == 0.0 {
                out.push(lo);
                continue;
            }
            if glo.signum() == ghi.signum() || ghi == 0.0 {
                continue;
            }
            loop {
                let mid = 0.5 * (lo + hi);
                if mid <= lo || mid >= hi {
                    break;
                }
                if g(mid).signum() == glo.signum() {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            out.push(0.5 * (lo + hi));
        }
        out.retain(|t| *t > 0.0 && *t < 1.0);
        out.dedup();
        out
    }

    /// Arc length between `a <= b`, split at the `breaks` inside `(a, b)`
    /// (see [`Self::speed_breaks`]) with each piece integrated adaptively.
    fn split_length(&self, breaks: &[f64], a: f64, b: f64) -> f64 {
        let mut lo = a;
        let mut sum = 0.0;
        for &k in breaks.iter().filter(|k| **k > a && **k < b) {
            sum += self.adaptive_length(lo, k);
            lo = k;
        }
        sum + self.adaptive_length(lo, b)
    }

    /// Upper bound on `|B'(t)|` for `t` in `[0, 1]`: `B'` is a convex
    /// combination of `3 (p[i+1] - p[i])`, so its norm is at most
    /// `3 · max |p[i+1] - p[i]|`.
    fn speed_bound(&self) -> f64 {
        (0..3)
            .map(|i| {
                let d = [
                    self.p[i + 1][0] - self.p[i][0],
                    self.p[i + 1][1] - self.p[i][1],
                    self.p[i + 1][2] - self.p[i][2],
                ];
                3.0 * norm(d)
            })
            .fold(0.0, f64::max)
    }

    /// Arc length between `a <= b` with adaptive 5-point Gauss-Legendre: a
    /// panel is split in half until the two halves agree with the whole to
    /// [`ADAPTIVE_REL_TOL`] relative to the panel length, or to
    /// [`ADAPTIVE_ABS_FLOOR`] relative to `speed_bound · width` (the speed
    /// rounding noise), or until [`ADAPTIVE_MAX_DEPTH`] or
    /// [`ADAPTIVE_MAX_SPLITS`] is reached. The split points depend only on
    /// `a`, `b` and the curve, so results are deterministic.
    fn adaptive_length(&self, a: f64, b: f64) -> f64 {
        self.adaptive_length_counted(a, b).0
    }

    /// [`Self::adaptive_length`] plus the number of bisections it performed.
    fn adaptive_length_counted(&self, a: f64, b: f64) -> (f64, u32) {
        let whole = self.gauss_panel(a, b);
        let mut budget = ADAPTIVE_MAX_SPLITS;
        let floor = ADAPTIVE_ABS_FLOOR * self.speed_bound();
        let len = self.adaptive_step(a, b, whole, ADAPTIVE_MAX_DEPTH, floor, &mut budget);
        (len, ADAPTIVE_MAX_SPLITS - budget)
    }

    fn adaptive_step(
        &self,
        a: f64,
        b: f64,
        whole: f64,
        depth: u32,
        floor: f64,
        budget: &mut u32,
    ) -> f64 {
        let mid = 0.5 * (a + b);
        let left = self.gauss_panel(a, mid);
        let right = self.gauss_panel(mid, b);
        let refined = left + right;
        let tol = (ADAPTIVE_REL_TOL * refined.abs()).max(floor * (b - a));
        if depth == 0
            || *budget == 0
            || !refined.is_finite()
            || (refined - whole).abs() <= tol
            || mid <= a
            || mid >= b
        {
            return refined;
        }
        *budget -= 1;
        self.adaptive_step(a, mid, left, depth - 1, floor, budget)
            + self.adaptive_step(mid, b, right, depth - 1, floor, budget)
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
    /// Speed critical points used to split quadrature (cusps, tight bends).
    breaks: Vec<f64>,
}

impl ArcLengthTable {
    /// Minimum number of table samples.
    pub const MIN_SAMPLES: usize = 2;

    /// Build a table with `samples` evenly spaced parameter values in `[0, 1]`.
    ///
    /// Each interval is split at the critical points of the speed (so cusps
    /// land on panel endpoints) and integrated with adaptive 5-point
    /// Gauss-Legendre (panels are halved until converged), so cusps and tight
    /// bends inside an interval are resolved.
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
        let breaks = curve.speed_breaks();
        let mut lengths = Vec::with_capacity(samples);
        let mut acc = 0.0;
        lengths.push(acc);
        for w in ts.windows(2) {
            acc += curve.split_length(&breaks, w[0], w[1]);
            lengths.push(acc);
        }
        if !acc.is_finite() {
            return Err(ArcLengthError::NonFinite);
        }
        if acc < MIN_TOTAL_LENGTH || lengths.windows(2).any(|w| w[1] <= w[0]) {
            return Err(ArcLengthError::DegenerateCurve);
        }
        Ok(Self {
            curve,
            ts,
            lengths,
            breaks,
        })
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

    /// Arc length to `t` inside interval `i`, bounded to the table bracket
    /// `[lengths[i], lengths[i + 1]]`. The bound keeps `distance_at_t`
    /// monotone across interval boundaries and within `[0, L]` even when the
    /// partial-interval quadrature and the tabulated interval length differ by
    /// rounding or residual quadrature error.
    fn local_distance(&self, i: usize, t: f64) -> f64 {
        let partial = self.curve.split_length(&self.breaks, self.ts[i], t);
        (self.lengths[i] + partial).clamp(self.lengths[i], self.lengths[i + 1])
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

#[cfg(test)]
mod tests {
    use super::*;

    /// HR-G2707-R2 reproducer: cusps at `0.5 ± eps` on the x axis, optionally
    /// lifted into a regular 3D curve by `y`.
    fn close_cusps(eps: f64, y: f64) -> CubicBezier3 {
        let (r1, r2) = (0.5 - eps, 0.5 + eps);
        let d0 = r1 * r2;
        let e = -(r1 + r2) / 2.0;
        let d1 = d0 + e;
        let d2 = 1.0 - d0 + 2.0 * d1;
        CubicBezier3::new([
            [0.0, 0.0, 0.0],
            [d0, 0.0, 0.0],
            [d0 + d1, y, 0.0],
            [d0 + d1 + d2, 2.0 * y, 0.0],
        ])
        .unwrap()
    }

    /// Total bisections over every piece of `[a, b]` split at the breaks.
    fn splits(c: &CubicBezier3, a: f64, b: f64) -> u32 {
        let breaks = c.speed_breaks();
        let mut lo = a;
        let mut n = 0;
        for &k in breaks.iter().filter(|k| **k > a && **k < b) {
            n += c.adaptive_length_counted(lo, k).1;
            lo = k;
        }
        n + c.adaptive_length_counted(lo, b).1
    }

    #[test]
    fn adaptive_refinement_stays_bounded_near_close_cusps() {
        let cases = [
            (1e-3, 0.0),
            (2e-4, 0.0),
            (1e-4, 0.0),
            (5e-5, 0.0),
            (1e-5, 0.0),
            (1e-4, 1e-8),
            (1e-4, 1e-10),
        ];
        for (eps, y) in cases {
            let c = close_cusps(eps, y);
            for (a, b) in [(0.0, 1.0), (0.0, 0.5), (0.25, 0.75)] {
                let n = splits(&c, a, b);
                assert!(n <= 512, "eps={eps} y={y} [{a}, {b}]: {n} bisections");
            }
        }
    }

    #[test]
    fn adaptive_refinement_stays_bounded_on_near_cusp_bend() {
        // `last_interval_cusp(2)` lifted by 1e-6: a regular, very tight bend.
        let t0: f64 = 1.0 - 0.05;
        let a = ((1.0 - t0).powi(2) - t0 * t0) / (2.0 * (1.0 - t0) * t0);
        let c = CubicBezier3::new([
            [0.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [-1.0 + a, 1e-6, 0.0],
            [a, 2e-6, 0.0],
        ])
        .unwrap();
        let n = splits(&c, 0.0, 1.0);
        assert!(n <= 512, "{n} bisections");
    }

    #[test]
    fn split_budget_caps_worst_case() {
        let c = close_cusps(1e-4, 0.0);
        let (len, n) = c.adaptive_length_counted(0.0, 1.0);
        assert!(len.is_finite());
        assert!(n <= ADAPTIVE_MAX_SPLITS);
    }
}
