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
/// Hard cap on root-isolation bisection steps; f64 has about 2100 binades, so
/// a bracket reaches adjacent floats well before this.
const ROOT_BISECT_MAX_ITERS: usize = 4096;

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
    ///
    /// Operands with a component above `f64::MAX / 4` are first scaled by an
    /// exact 1/4, so neither `d.re + d.im·r` nor the numerator sums (each at
    /// most twice the largest component) can overflow for finite inputs.
    fn div(self, d: Self) -> Self {
        let largest = self
            .re
            .abs()
            .max(self.im.abs())
            .max(d.re.abs())
            .max(d.im.abs());
        let (n, d) = if largest > 0.25 * f64::MAX {
            (
                Self::new(0.25 * self.re, 0.25 * self.im),
                Self::new(0.25 * d.re, 0.25 * d.im),
            )
        } else {
            (self, d)
        };
        if d.re.abs() >= d.im.abs() {
            let r = d.im / d.re;
            let t = d.re + d.im * r;
            Self::new((n.re + n.im * r) / t, (n.im - n.re * r) / t)
        } else {
            let r = d.re / d.im;
            let t = d.re * r + d.im;
            Self::new((n.re * r + n.im) / t, (n.im * r - n.re) / t)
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

/// Horner evaluation of a real polynomial with coefficients in ascending powers.
fn horner_asc(coeffs: &[f64], x: f64) -> f64 {
    coeffs.iter().rev().fold(0.0, |acc, &c| acc * x + c)
}

/// Bisects a strict sign change of `p` on `[lo, hi]` (`flo = p(lo)`) down to
/// adjacent floating-point values. Always terminates: the bracket shrinks every
/// step and the loop stops once the midpoint is no longer strictly inside.
fn bisect_root(p: &[f64], mut lo: f64, mut hi: f64, mut flo: f64) -> f64 {
    for _ in 0..ROOT_BISECT_MAX_ITERS {
        let m = lo + 0.5 * (hi - lo);
        if m <= lo || m >= hi {
            break;
        }
        let fm = horner_asc(p, m);
        if fm == 0.0 {
            return m;
        }
        if (fm < 0.0) == (flo < 0.0) {
            lo = m;
            flo = fm;
        } else {
            hi = m;
        }
    }
    lo + 0.5 * (hi - lo)
}

/// Sign-changing real roots of `p` (ascending coefficients) in the open
/// interval `(a, b)`, in increasing order.
///
/// The real roots of `p'` split `[a, b]` into intervals on which `p` is
/// monotone, so each holds at most one root, found by bisection on a sign
/// change. The derivative's roots are found the same way, recursing on the
/// degree. Coefficients are normalised to a unit maximum at every level so the
/// derivative cannot overflow. A root that `p` only touches (even multiplicity)
/// is reported only if `p` evaluates to exactly zero there; missing it is
/// harmless for quadrant counting because the sign does not change.
fn real_roots_in(p: &[f64], a: f64, b: f64) -> Result<Vec<f64>, FreqError> {
    let len = p.iter().rposition(|&c| c != 0.0).map_or(0, |i| i + 1);
    if len <= 1 {
        return Ok(Vec::new());
    }
    let scale = p[..len].iter().fold(0.0_f64, |m, c| m.max(c.abs()));
    let p: Vec<f64> = p[..len].iter().map(|c| c / scale).collect();
    let dp: Vec<f64> = p[1..]
        .iter()
        .enumerate()
        .map(|(i, &c)| c * (i + 1) as f64)
        .collect();
    let mut knots = vec![a];
    knots.extend(real_roots_in(&dp, a, b)?);
    knots.push(b);
    let last = knots.len() - 1;
    let mut roots = Vec::new();
    let mut lo = a;
    let mut flo = horner_asc(&p, a);
    for (idx, &hi) in knots.iter().enumerate().skip(1) {
        let fhi = horner_asc(&p, hi);
        if flo.is_nan() || fhi.is_nan() {
            return Err(FreqError::NonFinite);
        }
        if flo != 0.0 && fhi != 0.0 && (flo < 0.0) != (fhi < 0.0) {
            roots.push(bisect_root(&p, lo, hi, flo));
        }
        if fhi == 0.0 && idx < last {
            roots.push(hi);
        }
        lo = hi;
        flo = fhi;
    }
    Ok(roots)
}

/// Continuous change of `arg q(jω)` in degrees as ω moves from 0 to `target`.
///
/// Writes `q(jx) = R(x) + j·x·J(x)` with real polynomials `R` and `J` and finds
/// every real root of `R` and `J` in `(0, |target|)`. Between consecutive roots
/// both signs are fixed, so `q(jx)` stays inside one quadrant; sampling `arg q`
/// at the midpoint of every such interval (plus both ends) therefore gives
/// consecutive samples that differ by less than 180°, and summing their
/// wrapped differences is exact regardless of how sharp or how many the phase
/// swings are. No step-size heuristic is involved, so lightly damped or
/// clustered resonances cannot alias the result by ±360°.
///
/// For negative `target`, `q(-jx) = conj(q(jx))` (real coefficients), so the
/// change is the negation of the change up to `|target|`.
fn arg_change_from_zero(q: &[f64], target: f64) -> Result<f64, FreqError> {
    let width = target.abs();
    if width == 0.0 || q.len() <= 1 {
        return Ok(0.0);
    }
    // q(jx) = Σ c_k j^k x^k with j^k cycling 1, j, -1, -j.
    let mut re_poly = vec![0.0; q.len()];
    let mut im_poly = vec![0.0; q.len()];
    for (k, &c) in q.iter().rev().enumerate() {
        let signed = if (k / 2) % 2 == 0 { c } else { -c };
        if k % 2 == 0 {
            re_poly[k] = signed;
        } else {
            im_poly[k - 1] = signed;
        }
    }
    let mut knots = real_roots_in(&re_poly, 0.0, width)?;
    knots.extend(real_roots_in(&im_poly, 0.0, width)?);
    knots.sort_by(f64::total_cmp);
    knots.dedup();
    let arg_at = |x: f64| -> Result<f64, FreqError> {
        let v = horner(q, C64::new(0.0, x));
        if !v.is_finite() {
            return Err(FreqError::NonFinite);
        }
        Ok(v.im.atan2(v.re).to_degrees())
    };
    let mut prev_knot = 0.0_f64;
    let mut prev_arg = arg_at(0.0)?;
    let mut total = 0.0;
    for &k in knots.iter().chain(std::iter::once(&width)) {
        let mid = prev_knot + 0.5 * (k - prev_knot);
        let arg_mid = arg_at(mid)?;
        total += wrap180(arg_mid - prev_arg);
        prev_arg = arg_mid;
        prev_knot = k;
    }
    total += wrap180(arg_at(width)? - prev_arg);
    Ok(if target < 0.0 { -total } else { total })
}

/// Phase of `H(jω)` in degrees, continuous in ω from ω = 0⁺.
///
/// Uses `H(s) = s^(kn-kd) · qn(s)/qd(s)`: the origin roots contribute
/// `±90°·(kn-kd)`, opposite signs of `qn(0)` and `qd(0)` contribute -180°
/// (compared sign-by-sign: the ratio can underflow to `-0.0`), and the rest is
/// the continuous phase change of `qn` minus that of `qd` from ω = 0.
fn continuous_phase(tf: &TransferFn, omega: f64) -> Result<f64, FreqError> {
    let (kn, qn) = split_origin_roots(&tf.num);
    let (kd, qd) = split_origin_roots(&tf.den);
    let quarter = if omega < 0.0 { -90.0 } else { 90.0 };
    let mut phase = quarter * (kn as f64 - kd as f64);
    if let (Some(&n0), Some(&d0)) = (qn.last(), qd.last())
        && (n0 < 0.0) != (d0 < 0.0)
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
