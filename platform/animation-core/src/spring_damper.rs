//! Exact closed-form damped spring for secondary motion.
//!
//! The spring obeys `m·y'' + c·y' + k·y = 0` with `y = x - target`. [`step`]
//! evaluates the analytic solution of that ODE for the requested time step
//! instead of integrating it numerically, so the result is unconditionally
//! stable for any `dt >= 0` and composing steps gives the same state as one
//! long step (the semigroup property), up to floating-point rounding.
//!
//! All three regimes share one form. With `α = c / 2m` and `ω0² = k / m`:
//!
//! ```text
//! y(t) = y0·C(t) + (v0 + α·y0)·S(t)
//! v(t) = v0·C(t) - (ω0²·y0 + α·v0)·S(t)
//! ```
//!
//! where `C` and `S` are, per regime (`ωd = ω0·√(1-ζ²)`, `β = ω0·√(ζ²-1)`):
//!
//! - underdamped: `C = e^{-αt}·cos(ωd·t)`, `S = e^{-αt}·sin(ωd·t)/ωd`
//! - critical: `C = e^{-αt}`, `S = t·e^{-αt}`
//! - overdamped: `C = e^{-αt}·cosh(β·t)`, `S = e^{-αt}·sinh(β·t)/β`
//!
//! The overdamped terms are evaluated from the two decaying exponentials so that
//! very large `t` underflows to zero rather than producing `inf · 0`.

use std::f64::consts::PI;
use std::fmt;

/// Half-width of the damping-ratio band treated as critically damped.
pub const CRITICAL_EPSILON: f64 = 1e-9;

/// Errors returned by spring operations. Every invalid input fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpringError {
    /// An input, or a value derived from the inputs, was NaN or infinite.
    NonFinite,
    /// Stiffness (or frequency) was zero or negative.
    NonPositiveStiffness,
    /// Damping (or damping ratio) was negative.
    NegativeDamping,
    /// Mass was zero or negative.
    NonPositiveMass,
    /// The time step was negative.
    NegativeDt,
    /// The settle tolerance was not in the open interval `(0, 1)`.
    BadTolerance,
}

impl fmt::Display for SpringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "non-finite spring input or result",
            Self::NonPositiveStiffness => "spring stiffness must be positive",
            Self::NegativeDamping => "spring damping must be non-negative",
            Self::NonPositiveMass => "spring mass must be positive",
            Self::NegativeDt => "time step must be non-negative",
            Self::BadTolerance => "settle tolerance must be in (0, 1)",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for SpringError {}

/// Damping regime of a spring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    /// `ζ < 1`: oscillates with a decaying envelope.
    Underdamped,
    /// `|ζ - 1| < 1e-9`: fastest approach without overshoot.
    Critical,
    /// `ζ > 1`: no oscillation; crosses the target at most once.
    Overdamped,
}

/// Physical spring parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    /// Spring constant `k` (> 0).
    pub stiffness: f64,
    /// Damping coefficient `c` (>= 0).
    pub damping: f64,
    /// Mass `m` (> 0).
    pub mass: f64,
}

impl SpringParams {
    /// Builds a unit-mass spring with the given natural frequency in hertz and
    /// damping ratio `ζ`.
    pub fn from_frequency(freq_hz: f64, damping_ratio: f64) -> Result<SpringParams, SpringError> {
        if !freq_hz.is_finite() || !damping_ratio.is_finite() {
            return Err(SpringError::NonFinite);
        }
        if freq_hz <= 0.0 {
            return Err(SpringError::NonPositiveStiffness);
        }
        if damping_ratio < 0.0 {
            return Err(SpringError::NegativeDamping);
        }
        let omega = 2.0 * PI * freq_hz;
        let params = SpringParams {
            stiffness: omega * omega,
            damping: 2.0 * damping_ratio * omega,
            mass: 1.0,
        };
        params.validate()?;
        Ok(params)
    }

    /// Damping ratio `ζ = c / (2·√(k·m))`, evaluated as `α / ω0` so that
    /// neither `k·m` nor `2·m` can overflow or underflow.
    pub fn damping_ratio(&self) -> f64 {
        self.decay_rate() / self.natural_frequency()
    }

    /// Undamped natural angular frequency `ω0 = √(k/m)` in radians per second,
    /// evaluated as `√k / √m` so that `k / m` cannot overflow or underflow.
    pub fn natural_frequency(&self) -> f64 {
        self.stiffness.sqrt() / self.mass.sqrt()
    }

    /// Envelope decay rate `α = c / 2m`, evaluated as `(c/m)·0.5` so that
    /// `2·m` cannot overflow.
    fn decay_rate(&self) -> f64 {
        (self.damping / self.mass) * 0.5
    }

    /// Damping regime; critical when `|ζ - 1| < 1e-9`.
    pub fn regime(&self) -> Regime {
        regime_of(self.damping_ratio())
    }

    /// Checks the parameters and returns the derived `(α, ω0, ζ)`.
    fn validate(&self) -> Result<Derived, SpringError> {
        if !self.stiffness.is_finite() || !self.damping.is_finite() || !self.mass.is_finite() {
            return Err(SpringError::NonFinite);
        }
        if self.stiffness <= 0.0 {
            return Err(SpringError::NonPositiveStiffness);
        }
        if self.damping < 0.0 {
            return Err(SpringError::NegativeDamping);
        }
        if self.mass <= 0.0 {
            return Err(SpringError::NonPositiveMass);
        }
        let alpha = self.decay_rate();
        let omega0 = self.natural_frequency();
        if !alpha.is_finite() || !omega0.is_finite() || omega0 <= 0.0 {
            return Err(SpringError::NonFinite);
        }
        // A positive damping whose decay rate underflowed to zero would
        // silently simulate an undamped spring.
        if self.damping > 0.0 && alpha == 0.0 {
            return Err(SpringError::NonFinite);
        }
        let zeta = alpha / omega0;
        if !zeta.is_finite() {
            return Err(SpringError::NonFinite);
        }
        Ok(Derived {
            alpha,
            omega0,
            zeta,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Derived {
    alpha: f64,
    omega0: f64,
    zeta: f64,
}

/// Overdamped roots without squaring `ζ`, `α` or `ω0`: returns `(β/α, σ)`
/// where `β = √(α² - ω0²)` and `σ = ω0²/(α + β)` is the slow decay rate.
/// Both are bounded (`β/α ∈ (0, 1)`, `σ <= ω0`), so they cannot overflow.
fn overdamped_roots(d: Derived) -> (f64, f64) {
    let r = d.omega0 / d.alpha;
    let beta_over_alpha = if d.zeta < 2.0 {
        // (ζ - 1)(ζ + 1) keeps precision near ζ = 1 and cannot overflow here.
        ((d.zeta - 1.0) * (d.zeta + 1.0)).sqrt() / d.zeta
    } else {
        ((1.0 - r) * (1.0 + r)).sqrt()
    };
    let sigma = d.omega0 * r / (1.0 + beta_over_alpha);
    (beta_over_alpha, sigma)
}

fn regime_of(zeta: f64) -> Regime {
    if (zeta - 1.0).abs() < CRITICAL_EPSILON {
        Regime::Critical
    } else if zeta < 1.0 {
        Regime::Underdamped
    } else {
        Regime::Overdamped
    }
}

/// Returns `(C(t), S(t))` for the regime of `d` (see module docs).
fn basis(d: Derived, t: f64) -> (f64, f64) {
    match regime_of(d.zeta) {
        Regime::Underdamped => {
            // (1 - ζ)(1 + ζ) avoids cancellation in 1 - ζ² near ζ = 1.
            let wd = d.omega0 * ((1.0 - d.zeta) * (1.0 + d.zeta)).sqrt();
            let decay = (-d.alpha * t).exp();
            let (sin, cos) = (wd * t).sin_cos();
            (decay * cos, decay * sin / wd)
        }
        Regime::Critical => {
            let decay = (-d.alpha * t).exp();
            (decay, t * decay)
        }
        Regime::Overdamped => {
            // Slow root r1 = -α + β written as -ω0²/(α + β) to avoid cancellation.
            let (beta_over_alpha, slow) = overdamped_roots(d);
            let beta = d.alpha * beta_over_alpha;
            let alpha_t = d.alpha * t;
            let e_slow = (-slow * t).exp();
            // Fast rate α + β = α·(1 + β/α); an overflowing exponent is the
            // exact limit e^{-∞} = 0, never inf · 0.
            let e_fast = (-alpha_t * (1.0 + beta_over_alpha)).exp();
            let two_beta_t = 2.0 * beta_over_alpha * alpha_t;
            let diff = if two_beta_t < 1.0 {
                e_fast * two_beta_t.exp_m1()
            } else {
                e_slow - e_fast
            };
            // 0.5/β instead of 1/(2β): 2β may overflow while β cannot.
            (0.5 * (e_slow + e_fast), diff * (0.5 / beta))
        }
    }
}

/// Advances a 1-D spring at position `x` and velocity `v` towards `target` by
/// `dt` seconds using the exact analytic solution. `dt = 0` returns the input.
pub fn step(
    p: &SpringParams,
    x: f64,
    v: f64,
    target: f64,
    dt: f64,
) -> Result<(f64, f64), SpringError> {
    let d = p.validate()?;
    if !x.is_finite() || !v.is_finite() || !target.is_finite() || !dt.is_finite() {
        return Err(SpringError::NonFinite);
    }
    if dt < 0.0 {
        return Err(SpringError::NegativeDt);
    }
    if dt == 0.0 {
        return Ok((x, v));
    }
    let y0 = x - target;
    if !y0.is_finite() {
        return Err(SpringError::NonFinite);
    }
    let (c, s) = basis(d, dt);
    if !c.is_finite() || !s.is_finite() {
        return Err(SpringError::NonFinite);
    }
    // α·S and ω0·S are bounded where α or ω0² alone may overflow.
    let alpha_s = d.alpha * s;
    let y = y0 * (c + alpha_s) + v * s;
    let v_new = v * (c - alpha_s) - d.omega0 * (d.omega0 * s) * y0;
    let x_new = target + y;
    if !x_new.is_finite() || !v_new.is_finite() {
        return Err(SpringError::NonFinite);
    }
    Ok((x_new, v_new))
}

/// Applies [`step`] independently to each of the three axes.
pub fn step3(
    p: &SpringParams,
    x: [f64; 3],
    v: [f64; 3],
    target: [f64; 3],
    dt: f64,
) -> Result<([f64; 3], [f64; 3]), SpringError> {
    let mut xo = [0.0; 3];
    let mut vo = [0.0; 3];
    for i in 0..3 {
        let (xi, vi) = step(p, x[i], v[i], target[i], dt)?;
        xo[i] = xi;
        vo[i] = vi;
    }
    Ok((xo, vo))
}

/// Envelope-based settle time: the time after which `|x - target|` is
/// guaranteed below `tolerance · |x0 - target|` for a spring released from
/// rest at `x0`.
///
/// The bound used is `|y(t)/y0| <= e^{-σt}·(1 + αt)`, where `σ` is the slowest
/// decay rate (`α` for under- and critically damped springs, `ω0²/(α + β)` for
/// overdamped ones). It holds in every regime, is continuous across `ζ = 1`
/// and makes the settle time strictly decreasing in `ζ` for `ζ < 1`.
///
/// An undamped spring never settles and returns `f64::INFINITY`.
pub fn settle_time(p: &SpringParams, tolerance: f64) -> Result<f64, SpringError> {
    let d = p.validate()?;
    if !tolerance.is_finite() || tolerance <= 0.0 || tolerance >= 1.0 {
        return Err(SpringError::BadTolerance);
    }
    if d.alpha == 0.0 {
        return Ok(f64::INFINITY);
    }
    let sigma = match regime_of(d.zeta) {
        Regime::Underdamped | Regime::Critical => d.alpha,
        Regime::Overdamped => overdamped_roots(d).1,
    };
    // Solve g(t) = σ·t - ln(1 + αt) - L = 0 with σ <= α and L = -ln(tol) > 0.
    // g is convex with g(0) = -L < 0, so the root is unique. Working in t
    // (not αt) keeps the bracket finite when σ/α is tiny; ln(1 + αt) falls
    // back to ln α + ln t where αt itself would overflow.
    let alpha = d.alpha;
    let sigma = sigma.min(alpha);
    let l = -tolerance.ln();
    let g = |t: f64| {
        let at = alpha * t;
        let log_term = if at.is_finite() {
            at.ln_1p()
        } else {
            alpha.ln() + t.ln()
        };
        sigma * t - log_term - l
    };
    let mut lo = 0.0_f64;
    let mut hi = (l + 1.0) / sigma;
    if !hi.is_finite() {
        return Err(SpringError::NonFinite);
    }
    let mut guard = 0;
    while g(hi) <= 0.0 {
        lo = hi;
        hi *= 2.0;
        guard += 1;
        if guard > 2048 || !hi.is_finite() {
            return Err(SpringError::NonFinite);
        }
    }
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if mid <= lo || mid >= hi {
            break;
        }
        if g(mid) <= 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok(hi)
}
