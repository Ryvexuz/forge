//! Bilinear (Tustin) discretization of 2nd-order continuous transfer functions
//! with optional frequency prewarping.
//!
//! A continuous transfer function
//! `H(s) = (b0 s² + b1 s + b2) / (a0 s² + a1 s + a2)` is mapped to a discrete
//! biquad `H(z) = (b0 + b1 z⁻¹ + b2 z⁻²) / (1 + a1 z⁻¹ + a2 z⁻²)` by the
//! substitution `s = K (z − 1) / (z + 1)`, with `K = 2 / ts`, or
//! `K = ω / tan(ω ts / 2)` when prewarped at `ω = 2π f`.
//!
//! First-order systems are expressed with `a0 = 0` and `b0 = 0`; the common
//! `(z + 1)` factor is then cancelled so the result is a true first-order
//! section (`b[2] = a[2] = 0`) instead of carrying a spurious pole at `z = −1`.
//!
//! Everything is pure `std`, deterministic, and fails closed: non-finite inputs,
//! non-positive sample times, degenerate denominators and out-of-range prewarp
//! frequencies return [`DiscretizeError`] and nothing panics.

use std::f64::consts::PI;
use std::fmt;

/// Errors returned by [`tustin`] and [`Biquad::dc_gain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscretizeError {
    /// A coefficient, sample time, frequency or intermediate result was `NaN` or infinite.
    NonFinite,
    /// The sample time `ts` was not strictly positive.
    NonPositiveSampleTime,
    /// The continuous denominator has `a0 = a1 = 0`, or the discrete leading
    /// denominator coefficient vanished after the transform.
    ZeroLeadingDenominator,
    /// The prewarp frequency was `<= 0` or `>=` the Nyquist frequency `1 / (2 ts)`.
    PrewarpAboveNyquist,
    /// The discrete system has a pole at `z = 1`, so its DC gain is unbounded.
    Unstable,
}

impl fmt::Display for DiscretizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value encountered"),
            Self::NonPositiveSampleTime => write!(f, "sample time must be strictly positive"),
            Self::ZeroLeadingDenominator => write!(f, "leading denominator coefficient is zero"),
            Self::PrewarpAboveNyquist => {
                write!(f, "prewarp frequency must lie strictly inside (0, Nyquist)")
            }
            Self::Unstable => write!(f, "system has a pole at z = 1 (unbounded DC gain)"),
        }
    }
}

impl std::error::Error for DiscretizeError {}

/// Continuous transfer function `(b0 s² + b1 s + b2) / (a0 s² + a1 s + a2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContinuousTf2 {
    /// Numerator coefficients `[b0, b1, b2]` in descending powers of `s`.
    pub b: [f64; 3],
    /// Denominator coefficients `[a0, a1, a2]` in descending powers of `s`.
    pub a: [f64; 3],
}

/// Discrete biquad `(b0 + b1 z⁻¹ + b2 z⁻²) / (a0 + a1 z⁻¹ + a2 z⁻²)` with `a[0] = 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    /// Numerator coefficients `[b0, b1, b2]` in ascending powers of `z⁻¹`.
    pub b: [f64; 3],
    /// Denominator coefficients `[1, a1, a2]` in ascending powers of `z⁻¹`.
    pub a: [f64; 3],
}

#[derive(Debug, Clone, Copy)]
struct Cx {
    re: f64,
    im: f64,
}

impl Cx {
    fn add(self, o: Self) -> Self {
        Self {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }

    fn mul(self, o: Self) -> Self {
        Self {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }

    fn scale(self, k: f64) -> Self {
        Self {
            re: self.re * k,
            im: self.im * k,
        }
    }

    /// Magnitude and phase of `self / den`.
    fn ratio_polar(self, den: Self) -> (f64, f64) {
        let mag = self.re.hypot(self.im) / den.re.hypot(den.im);
        let phase = self.im.atan2(self.re) - den.im.atan2(den.re);
        (mag, wrap_phase(phase))
    }
}

/// Wraps a phase into `(-π, π]`.
fn wrap_phase(p: f64) -> f64 {
    let w = p.sin().atan2(p.cos());
    if w <= -PI { w + 2.0 * PI } else { w }
}

fn all_finite(v: &[f64]) -> bool {
    v.iter().all(|x| x.is_finite())
}

/// Evaluates `c0 x² + c1 x + c2` at complex `x`.
fn poly2(c: &[f64; 3], x: Cx) -> Cx {
    let x2 = x.mul(x);
    x2.scale(c[0])
        .add(x.scale(c[1]))
        .add(Cx { re: c[2], im: 0.0 })
}

impl ContinuousTf2 {
    /// Magnitude and phase (radians, wrapped to `(-π, π]`) of `H(j 2π f_hz)`.
    ///
    /// Non-finite inputs or a denominator zero on the imaginary axis yield
    /// non-finite components rather than a panic.
    #[must_use]
    pub fn freq_response(&self, f_hz: f64) -> (f64, f64) {
        let s = Cx {
            re: 0.0,
            im: 2.0 * PI * f_hz,
        };
        poly2(&self.b, s).ratio_polar(poly2(&self.a, s))
    }
}

impl Biquad {
    /// Magnitude and phase (radians, wrapped to `(-π, π]`) of `H(e^{j 2π f_hz ts})`.
    ///
    /// Non-finite inputs yield non-finite components rather than a panic.
    #[must_use]
    pub fn freq_response(&self, f_hz: f64, ts: f64) -> (f64, f64) {
        let w = 2.0 * PI * f_hz * ts;
        // z⁻¹ = e^{-jw}; evaluate c0 + c1 z⁻¹ + c2 z⁻².
        let z1 = Cx {
            re: w.cos(),
            im: -w.sin(),
        };
        let z2 = Cx {
            re: (2.0 * w).cos(),
            im: -(2.0 * w).sin(),
        };
        let eval = |c: &[f64; 3]| {
            Cx { re: c[0], im: 0.0 }
                .add(z1.scale(c[1]))
                .add(z2.scale(c[2]))
        };
        eval(&self.b).ratio_polar(eval(&self.a))
    }

    /// Unit-step response of length `n` using direct form II transposed,
    /// starting from zero state.
    #[must_use]
    pub fn step(&self, n: usize) -> Vec<f64> {
        let [b0, b1, b2] = self.b;
        let [a0, a1, a2] = self.a;
        let (b0, b1, b2, a1, a2) = (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0);
        let mut s1 = 0.0;
        let mut s2 = 0.0;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let x = 1.0;
            let y = b0 * x + s1;
            s1 = b1 * x - a1 * y + s2;
            s2 = b2 * x - a2 * y;
            out.push(y);
        }
        out
    }

    /// Jury stability test: all poles strictly inside the unit circle.
    ///
    /// For `1 + a1 z⁻¹ + a2 z⁻²` the conditions are `|a2| < 1`,
    /// `1 + a1 + a2 > 0` and `1 − a1 + a2 > 0`. Non-finite or degenerate
    /// coefficients report `false`.
    #[must_use]
    pub fn is_stable(&self) -> bool {
        let [a0, a1, a2] = self.a;
        if !all_finite(&self.a) || a0 == 0.0 {
            return false;
        }
        let (a1, a2) = (a1 / a0, a2 / a0);
        a2.abs() < 1.0 && 1.0 + a1 + a2 > 0.0 && 1.0 - a1 + a2 > 0.0
    }

    /// DC gain `H(z = 1) = Σb / Σa`.
    ///
    /// The transform preserves DC gain exactly in real arithmetic. In `f64` the
    /// sums cancel to roughly `a2 / (a0 K²)` of the coefficient magnitudes, so
    /// the relative error is about `ε · a0 K² / a2`; heavily oversampled
    /// systems (`a2 ≪ a0 K²`) lose digits here.
    ///
    /// # Errors
    /// [`DiscretizeError::NonFinite`] for non-finite coefficients or result;
    /// [`DiscretizeError::Unstable`] when `Σa` vanishes (pole at `z = 1`).
    pub fn dc_gain(&self) -> Result<f64, DiscretizeError> {
        if !all_finite(&self.a) || !all_finite(&self.b) {
            return Err(DiscretizeError::NonFinite);
        }
        let sa: f64 = self.a.iter().sum();
        let scale: f64 = self.a.iter().map(|x| x.abs()).sum();
        if sa.abs() <= 1e-14 * scale {
            return Err(DiscretizeError::Unstable);
        }
        let g = self.b.iter().sum::<f64>() / sa;
        if g.is_finite() {
            Ok(g)
        } else {
            Err(DiscretizeError::NonFinite)
        }
    }
}

/// Discretizes `tf` with the bilinear (Tustin) transform at sample time `ts`,
/// optionally prewarped so the response at `prewarp_hz` is matched exactly.
///
/// # Errors
/// - [`DiscretizeError::NonFinite`]: any coefficient, `ts` or `prewarp_hz` is
///   `NaN`/infinite, or the resulting coefficients are not finite.
/// - [`DiscretizeError::NonPositiveSampleTime`]: `ts <= 0`.
/// - [`DiscretizeError::ZeroLeadingDenominator`]: `a0 = a1 = 0`, or the
///   discrete leading denominator coefficient is zero after the transform.
/// - [`DiscretizeError::PrewarpAboveNyquist`]: `prewarp_hz <= 0` or
///   `prewarp_hz >= 1 / (2 ts)`.
pub fn tustin(
    tf: &ContinuousTf2,
    ts: f64,
    prewarp_hz: Option<f64>,
) -> Result<Biquad, DiscretizeError> {
    if !all_finite(&tf.b) || !all_finite(&tf.a) || !ts.is_finite() {
        return Err(DiscretizeError::NonFinite);
    }
    if ts <= 0.0 {
        return Err(DiscretizeError::NonPositiveSampleTime);
    }
    let [b0, b1, b2] = tf.b;
    let [a0, a1, a2] = tf.a;
    if a0 == 0.0 && a1 == 0.0 {
        return Err(DiscretizeError::ZeroLeadingDenominator);
    }
    let k = match prewarp_hz {
        None => 2.0 / ts,
        Some(f) => {
            if !f.is_finite() {
                return Err(DiscretizeError::NonFinite);
            }
            let nyquist = 0.5 / ts;
            if f <= 0.0 || f >= nyquist {
                return Err(DiscretizeError::PrewarpAboveNyquist);
            }
            let w = 2.0 * PI * f;
            w / (w * ts / 2.0).tan()
        }
    };
    if !k.is_finite() || k <= 0.0 {
        return Err(DiscretizeError::NonFinite);
    }

    let (num, den, den_scale) = if a0 == 0.0 && b0 == 0.0 {
        // First order: both polynomials share a (z + 1) factor; cancel it.
        // N(z) = (b1 K + b2) z + (b2 − b1 K), D(z) = (a1 K + a2) z + (a2 − a1 K).
        (
            [b1 * k + b2, b2 - b1 * k, 0.0],
            [a1 * k + a2, a2 - a1 * k, 0.0],
            a1.abs() * k + a2.abs(),
        )
    } else {
        let k2 = k * k;
        (
            [
                b0 * k2 + b1 * k + b2,
                2.0 * (b2 - b0 * k2),
                b0 * k2 - b1 * k + b2,
            ],
            [
                a0 * k2 + a1 * k + a2,
                2.0 * (a2 - a0 * k2),
                a0 * k2 - a1 * k + a2,
            ],
            a0.abs() * k2 + a1.abs() * k + a2.abs(),
        )
    };
    let d0 = den[0];
    if !d0.is_finite() || !den_scale.is_finite() {
        return Err(DiscretizeError::NonFinite);
    }
    if d0.abs() <= 1e-14 * den_scale {
        return Err(DiscretizeError::ZeroLeadingDenominator);
    }
    let bq = Biquad {
        b: [num[0] / d0, num[1] / d0, num[2] / d0],
        a: [1.0, den[1] / d0, den[2] / d0],
    };
    if all_finite(&bq.b) && all_finite(&bq.a) {
        Ok(bq)
    } else {
        Err(DiscretizeError::NonFinite)
    }
}
