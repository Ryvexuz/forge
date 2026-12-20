//! Rational transfer-function frequency response with gain and phase margins.
//!
//! A [`TransferFn`] holds `H(s) = num(s) / den(s)` with coefficients in
//! descending powers of `s`. [`eval`] evaluates `H(jω)` by Horner's method on a
//! small std-only complex type, [`bode`] produces magnitude (dB) and unwrapped
//! phase (degrees) over a sweep, and [`margins`] locates the gain and phase
//! crossovers on a logarithmic sweep and refines them by bisection.
//!
//! Every entry point validates its inputs and returns a [`FreqError`] instead of
//! panicking. All results are deterministic: no hashing, no randomness, and a
//! fixed evaluation order.

use std::fmt;

/// Denominator magnitude below which `H(jω)` is treated as a pole on the axis.
const POLE_EPS: f64 = 1e-300;
/// Relative bracket width at which crossover bisection stops.
const BISECT_REL_TOL: f64 = 1e-10;
/// Hard cap on bisection steps (the bracket halves each step, so this is ample).
const BISECT_MAX_ITERS: usize = 256;
/// Largest principal phase step accepted when tracking phase continuously from ω = 0.
const CONT_MAX_STEP_DEG: f64 = 30.0;
/// Step-size scale for the continuous-phase walk, in radians of `|q'/q|·Δω`.
const CONT_STEP_RAD: f64 = 0.2;
/// Smallest relative step width in the continuous-phase walk.
const CONT_MIN_REL_STEP: f64 = 1e-13;
/// Evaluation budget for the continuous-phase walk.
const CONT_MAX_EVALS: usize = 100_000;

/// Errors from building or evaluating a transfer function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FreqError {
    /// A coefficient vector was empty, or the numerator was identically zero.
    EmptyPolynomial,
    /// The denominator was identically zero (no non-zero leading coefficient).
    ZeroLeadingDen,
    /// A coefficient, frequency, or computed value was NaN or infinite, or the
    /// response magnitude was exactly zero (so `mag_db` would be `-inf`).
    NonFinite,
    /// The numerator degree exceeds the denominator degree.
    Improper,
    /// A sweep range was invalid (`lo <= 0`, `lo >= hi`, non-finite, or `n < 2`).
    BadRange,
    /// `|den(jω)| < 1e-300` at this frequency.
    PoleOnAxis {
        /// Frequency (rad/s) at which the pole was hit.
        omega: f64,
    },
}

impl fmt::Display for FreqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPolynomial => write!(f, "empty or identically zero polynomial"),
            Self::ZeroLeadingDen => write!(f, "denominator is identically zero"),
            Self::NonFinite => write!(f, "non-finite coefficient, frequency, or result"),
            Self::Improper => write!(f, "improper transfer function: deg(num) > deg(den)"),
            Self::BadRange => write!(f, "invalid frequency range"),
            Self::PoleOnAxis { omega } => write!(f, "pole on the jω axis at ω = {omega}"),
        }
    }
}

impl std::error::Error for FreqError {}

/// Rational transfer function `num(s) / den(s)`, coefficients in descending powers of `s`.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferFn {
    /// Numerator coefficients, highest power first, leading zeros stripped.
    pub num: Vec<f64>,
    /// Denominator coefficients, highest power first, leading zeros stripped.
    pub den: Vec<f64>,
}

impl TransferFn {
    /// Builds a validated, proper transfer function.
    ///
    /// Leading zero coefficients are stripped. Fails if either vector is empty,
    /// any coefficient is non-finite, the numerator is identically zero, the
    /// denominator is identically zero, or `deg(num) > deg(den)`.
    pub fn new(num: Vec<f64>, den: Vec<f64>) -> Result<Self, FreqError> {
        if num.is_empty() || den.is_empty() {
            return Err(FreqError::EmptyPolynomial);
        }
        if num.iter().chain(den.iter()).any(|c| !c.is_finite()) {
            return Err(FreqError::NonFinite);
        }
        let den = strip_leading_zeros(den).ok_or(FreqError::ZeroLeadingDen)?;
        let num = strip_leading_zeros(num).ok_or(FreqError::EmptyPolynomial)?;
        if num.len() > den.len() {
            return Err(FreqError::Improper);
        }
        Ok(Self { num, den })
    }

    /// Degree of the numerator polynomial.
    pub fn num_degree(&self) -> usize {
        self.num.len().saturating_sub(1)
    }

    /// Degree of the denominator polynomial.
    pub fn den_degree(&self) -> usize {
        self.den.len().saturating_sub(1)
    }
}

/// One point of a Bode sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FreqPoint {
    /// Angular frequency in rad/s.
    pub omega: f64,
    /// Magnitude `20·log10|H(jω)|`.
    pub mag_db: f64,
    /// Unwrapped phase of `H(jω)` in degrees.
    pub phase_deg: f64,
}

/// Classical stability margins of an open-loop transfer function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Margins {
    /// `-mag_db` at the phase crossover (phase = -180°).
    pub gain_margin_db: Option<f64>,
    /// Frequency (rad/s) where the unwrapped phase crosses -180°.
    pub phase_crossover: Option<f64>,
    /// `180 + phase_deg` at the gain crossover (|H| = 0 dB).
    pub phase_margin_deg: Option<f64>,
    /// Frequency (rad/s) where the magnitude crosses 0 dB.
    pub gain_crossover: Option<f64>,
}

/// Minimal std-only complex number used for polynomial evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct C64 {
    re: f64,
    im: f64,
}

impl C64 {
    const ZERO: Self = Self { re: 0.0, im: 0.0 };

    fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }

    fn add_real(self, r: f64) -> Self {
        Self::new(self.re + r, self.im)
    }

    fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }

    fn is_finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }

    /// Smith's algorithm: avoids overflow/underflow of `|d|²`.
    fn div(self, d: Self) -> Self {
        if d.re.abs() >= d.im.abs() {
            let r = d.im / d.re;
            let t = d.re + d.im * r;
            Self::new((self.re + self.im * r) / t, (self.im - self.re * r) / t)
        } else {
            let r = d.re / d.im;
            let t = d.re * r + d.im;
            Self::new((self.re * r + self.im) / t, (self.im * r - self.re) / t)
        }
    }
}

fn strip_leading_zeros(mut coeffs: Vec<f64>) -> Option<Vec<f64>> {
    let first = coeffs.iter().position(|&c| c != 0.0)?;
    coeffs.drain(..first);
    Some(coeffs)
}

/// Horner evaluation of a real-coefficient polynomial at a complex point.
fn horner(coeffs: &[f64], s: C64) -> C64 {
    coeffs
        .iter()
        .fold(C64::ZERO, |acc, &c| acc.mul(s).add_real(c))
}

fn eval_c(tf: &TransferFn, omega: f64) -> Result<C64, FreqError> {
    if !omega.is_finite() {
        return Err(FreqError::NonFinite);
    }
    let s = C64::new(0.0, omega);
    let n = horner(&tf.num, s);
    let d = horner(&tf.den, s);
    if !n.is_finite() || !d.is_finite() {
        return Err(FreqError::NonFinite);
    }
    if d.abs() < POLE_EPS {
        return Err(FreqError::PoleOnAxis { omega });
    }
    let h = n.div(d);
    if !h.is_finite() {
        return Err(FreqError::NonFinite);
    }
    Ok(h)
}

/// Evaluates `H(jω)`, returning `(re, im)`.
///
/// Errors: [`FreqError::NonFinite`] for a non-finite `omega` or overflowing
/// evaluation, [`FreqError::PoleOnAxis`] when `|den(jω)| < 1e-300`.
pub fn eval(tf: &TransferFn, omega: f64) -> Result<(f64, f64), FreqError> {
    eval_c(tf, omega).map(|h| (h.re, h.im))
}

/// Magnitude in dB and principal phase in degrees at `omega`.
fn mag_phase(tf: &TransferFn, omega: f64) -> Result<(f64, f64), FreqError> {
    let h = eval_c(tf, omega)?;
    let mag = h.abs();
    if mag <= 0.0 || !mag.is_finite() {
        return Err(FreqError::NonFinite);
    }
    Ok((20.0 * mag.log10(), h.im.atan2(h.re).to_degrees()))
}

/// Shifts `principal` by a multiple of 360° to lie nearest `reference`.
fn nearest_branch(principal: f64, reference: f64) -> f64 {
    principal + 360.0 * ((reference - principal) / 360.0).round()
}

/// Wraps an angle difference into `[-180, 180]` degrees.
fn wrap180(d: f64) -> f64 {
    d - 360.0 * (d / 360.0).round()
}

/// Splits descending coefficients into `(k, q)` with `p(s) = s^k · q(s)`, `q(0) != 0`.
fn split_origin_roots(coeffs: &[f64]) -> (usize, &[f64]) {
    let keep = coeffs
        .iter()
        .rposition(|&c| c != 0.0)
        .map_or(coeffs.len(), |i| i + 1);
    (coeffs.len() - keep, &coeffs[..keep])
}

/// Continuous change of `arg q(jω)` in degrees as ω moves from 0 to `target`.
///
/// Steps outward from ω = 0 with a step no larger than
/// `CONT_STEP_RAD / |q'(jω) / q(jω)|`. Since `q'/q = Σ 1/(s - rᵢ)`, this keeps
/// each step short relative to the distance to the nearest root, so a fast
/// phase swing (e.g. a lightly damped pair) is walked through rather than
/// aliased by ±360°. A step whose principal change exceeds `CONT_MAX_STEP_DEG`
/// is halved and retried. The walk is bounded by `CONT_MAX_EVALS` and a
/// minimum relative step, so it always terminates deterministically.
fn arg_change_from_zero(q: &[f64], target: f64) -> Result<f64, FreqError> {
    let width = target.abs();
    if width == 0.0 {
        return Ok(0.0);
    }
    let dir = target.signum();
    let dq: Vec<f64> = {
        let deg = q.len().saturating_sub(1);
        q.iter()
            .take(deg)
            .enumerate()
            .map(|(i, &c)| c * (deg - i) as f64)
            .collect()
    };
    // Returns (principal arg in degrees, |q'/q|) at ω = dir·x.
    let probe = |x: f64| -> Result<(f64, f64), FreqError> {
        let s = C64::new(0.0, dir * x);
        let v = horner(q, s);
        let dv = horner(&dq, s);
        if !v.is_finite() || !dv.is_finite() {
            return Err(FreqError::NonFinite);
        }
        let mag = v.abs();
        let rate = if mag > 0.0 {
            dv.abs() / mag
        } else {
            f64::INFINITY
        };
        Ok((v.im.atan2(v.re).to_degrees(), rate))
    };
    let min_step = CONT_MIN_REL_STEP * width;
    let step_for = |rate: f64| -> f64 {
        if rate > 0.0 {
            (CONT_STEP_RAD / rate).max(min_step)
        } else {
            width
        }
    };
    let (mut arg_prev, rate0) = probe(0.0)?;
    let mut x = 0.0_f64;
    let mut h = step_for(rate0).min(width);
    let mut total = 0.0;
    let mut evals = 0usize;
    while x < width {
        let last_resort = evals >= CONT_MAX_EVALS;
        let x_next = if last_resort {
            width
        } else {
            (x + h).min(width)
        };
        let (arg_next, rate_next) = probe(x_next)?;
        evals += 1;
        let d = wrap180(arg_next - arg_prev);
        if d.abs() > CONT_MAX_STEP_DEG && h > min_step && !last_resort {
            h = (0.5 * h).max(min_step);
            continue;
        }
        total += d;
        arg_prev = arg_next;
        let taken = x_next - x;
        x = x_next;
        h = step_for(rate_next).min(2.0 * taken.max(min_step));
    }
    Ok(total)
}

/// Phase of `H(jω)` in degrees, continuous in ω from ω = 0⁺.
///
/// Uses `H(s) = s^(kn-kd) · qn(s)/qd(s)`: the origin roots contribute
/// `±90°·(kn-kd)`, a negative `qn(0)/qd(0)` contributes -180°, and the rest is
/// the continuous phase change of `qn` minus that of `qd` from ω = 0.
fn continuous_phase(tf: &TransferFn, omega: f64) -> Result<f64, FreqError> {
    let (kn, qn) = split_origin_roots(&tf.num);
    let (kd, qd) = split_origin_roots(&tf.den);
    let quarter = if omega < 0.0 { -90.0 } else { 90.0 };
    let mut phase = quarter * (kn as f64 - kd as f64);
    if let (Some(&n0), Some(&d0)) = (qn.last(), qd.last())
        && n0 / d0 < 0.0
    {
        phase -= 180.0;
    }
    Ok(phase + arg_change_from_zero(qn, omega)? - arg_change_from_zero(qd, omega)?)
}

/// Bode sweep over `omegas`, with phase unwrapped to be continuous across the sweep.
///
/// The first point's phase is placed on its true continuous branch measured
/// from ω = 0⁺ (so `1/s²` reports -180°, and `1/(s+1)⁴` at ω = 1 reports
/// -180°, not +180°). Every later point is unwrapped relative to its
/// predecessor, so consecutive phases never differ by more than 180°.
///
/// Errors: any non-finite `omega`, a zero magnitude, or a pole on the axis.
pub fn bode(tf: &TransferFn, omegas: &[f64]) -> Result<Vec<FreqPoint>, FreqError> {
    let mut out = Vec::with_capacity(omegas.len());
    let mut prev: Option<f64> = None;
    for &omega in omegas {
        let (mag_db, principal) = mag_phase(tf, omega)?;
        let reference = match prev {
            Some(p) => p,
            None => continuous_phase(tf, omega)?,
        };
        let phase_deg = nearest_branch(principal, reference);
        prev = Some(phase_deg);
        out.push(FreqPoint {
            omega,
            mag_db,
            phase_deg,
        });
    }
    Ok(out)
}

/// `n` logarithmically spaced frequencies from `lo` to `hi` inclusive.
///
/// The endpoints are exactly `lo` and `hi`. Requires finite `0 < lo < hi` and `n >= 2`.
pub fn logspace(lo: f64, hi: f64, n: usize) -> Result<Vec<f64>, FreqError> {
    if !lo.is_finite() || !hi.is_finite() || lo <= 0.0 || lo >= hi || n < 2 {
        return Err(FreqError::BadRange);
    }
    let (a, b) = (lo.log10(), hi.log10());
    let last = n - 1;
    let step = (b - a) / last as f64;
    let out: Vec<f64> = (0..n)
        .map(|i| {
            if i == 0 {
                lo
            } else if i == last {
                hi
            } else {
                10f64.powf(a + step * i as f64)
            }
        })
        .collect();
    // Guard monotonicity against rounding at the ends (cannot reorder interior points).
    if out.windows(2).any(|w| w[1] <= w[0]) {
        return Err(FreqError::BadRange);
    }
    Ok(out)
}

/// Bisects `[a, b]` (with `fa = f(a)`, sign change guaranteed) until the
/// bracket is narrower than `BISECT_REL_TOL · b`. `f` returns the signed value
/// at a midpoint together with the state to carry forward when the midpoint
/// becomes the new left endpoint.
fn bisect<S: Copy>(
    mut a: f64,
    mut b: f64,
    mut fa: f64,
    mut sa: S,
    mut f: impl FnMut(f64, S) -> Result<(f64, S), FreqError>,
) -> Result<f64, FreqError> {
    for _ in 0..BISECT_MAX_ITERS {
        if b - a <= BISECT_REL_TOL * b {
            break;
        }
        let m = 0.5 * (a + b);
        if m <= a || m >= b {
            break;
        }
        let (fm, sm) = f(m, sa)?;
        if fm == 0.0 {
            return Ok(m);
        }
        if (fm < 0.0) == (fa < 0.0) {
            a = m;
            fa = fm;
            sa = sm;
        } else {
            b = m;
        }
    }
    Ok(0.5 * (a + b))
}

/// Index `i` of the first sweep interval `[i, i+1]` where `g` changes sign
/// (or touches zero), scanning from low to high frequency.
fn first_crossing(values: &[f64]) -> Option<usize> {
    values
        .windows(2)
        .position(|w| w[0] == 0.0 || (w[0] < 0.0) != (w[1] < 0.0) || w[1] == 0.0)
}

/// Gain and phase margins found on an `n`-point log sweep over `[lo, hi]`.
///
/// The lowest-frequency crossing of 0 dB (gain crossover) and of -180° in the
/// unwrapped phase (phase crossover) are located on the sweep and refined by
/// bisection to `1e-10` relative accuracy. A margin is `None` when its crossing
/// does not occur in the range. Phase margin is `180 + phase` at the gain
/// crossover; gain margin is `-mag_db` at the phase crossover.
pub fn margins(tf: &TransferFn, lo: f64, hi: f64, n: usize) -> Result<Margins, FreqError> {
    let omegas = logspace(lo, hi, n)?;
    let pts = bode(tf, &omegas)?;

    let mut out = Margins {
        gain_margin_db: None,
        phase_crossover: None,
        phase_margin_deg: None,
        gain_crossover: None,
    };

    // Gain crossover: mag_db = 0.
    let mags: Vec<f64> = pts.iter().map(|p| p.mag_db).collect();
    if let Some(i) = first_crossing(&mags) {
        let (p0, p1) = (pts[i], pts[i + 1]);
        let wc = if p0.mag_db == 0.0 {
            p0.omega
        } else if p1.mag_db == 0.0 {
            p1.omega
        } else {
            bisect(p0.omega, p1.omega, p0.mag_db, (), |w, ()| {
                mag_phase(tf, w).map(|(m, _)| (m, ()))
            })?
        };
        let (_, principal) = mag_phase(tf, wc)?;
        let phase = nearest_branch(principal, p0.phase_deg);
        out.gain_crossover = Some(wc);
        out.phase_margin_deg = Some(180.0 + phase);
    }

    // Phase crossover: unwrapped phase = -180°.
    let shifted: Vec<f64> = pts.iter().map(|p| p.phase_deg + 180.0).collect();
    if let Some(i) = first_crossing(&shifted) {
        let (p0, p1) = (pts[i], pts[i + 1]);
        let (wpc, mag_db) = if shifted[i] == 0.0 {
            (p0.omega, p0.mag_db)
        } else if shifted[i + 1] == 0.0 {
            (p1.omega, p1.mag_db)
        } else {
            let w = bisect(p0.omega, p1.omega, shifted[i], p0.phase_deg, |w, prev| {
                let (_, principal) = mag_phase(tf, w)?;
                let ph = nearest_branch(principal, prev);
                Ok((ph + 180.0, ph))
            })?;
            (w, mag_phase(tf, w)?.0)
        };
        out.phase_crossover = Some(wpc);
        out.gain_margin_db = Some(-mag_db);
    }

    Ok(out)
}
