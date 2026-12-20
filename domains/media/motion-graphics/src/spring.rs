//! Closed-form damped harmonic oscillator (physically based spring easing).
//!
//! Solves the second-order linear ODE:
//!
//! `m * x''(t) + c * x'(t) + k * (x(t) - to) = 0`
//!
//! with initial conditions `x(0) = from`, `x'(0) = v0`, using analytic closed-form
//! solutions for all three damping regimes (underdamped, critically damped, and
//! overdamped).

use std::f64::consts::{E, PI};
use std::fmt;

/// Relative tolerance around `zeta = 1.0` used to classify a spring as critically damped.
const CRITICAL_ZETA_TOL: f64 = 1e-9;

/// Grid resolution (in seconds) used to refine [`Spring::settle_time`].
const SETTLE_GRID_STEP_S: f64 = 1e-3;

/// Exponent threshold beyond which `exp(-u)` underflows to `0.0` in IEEE-754 `f64`.
const EXP_UNDERFLOW_LIMIT: f64 = 745.0;

/// Errors returned by spring parameter validation, evaluation, and sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpringError {
    /// Invalid physical parameters, initial state, or response specification.
    InvalidParams,
    /// Query time is negative or non-finite.
    InvalidTime,
    /// Settle tolerance `epsilon` is non-positive or non-finite.
    InvalidEpsilon,
    /// Sampling rate `fps` is non-positive/non-finite or `frames == 0`.
    InvalidSampling,
    /// Spring has zero damping (or numerically zero decay rate) and never settles.
    NeverSettles,
}

impl fmt::Display for SpringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParams => {
                write!(
                    f,
                    "spring parameters and initial state must be finite and valid"
                )
            }
            Self::InvalidTime => write!(f, "spring evaluation time must be finite and >= 0"),
            Self::InvalidEpsilon => write!(f, "settle epsilon must be finite and > 0"),
            Self::InvalidSampling => {
                write!(f, "spring sampling requires finite fps > 0 and frames > 0")
            }
            Self::NeverSettles => write!(f, "undamped spring never settles"),
        }
    }
}

impl std::error::Error for SpringError {}

/// Damping regime of a second-order spring system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    /// Underdamped (`zeta < 1 - 1e-9`): oscillates with exponential decay (or perpetually if `zeta == 0`).
    Under,
    /// Critically damped (`|zeta - 1| <= 1e-9`): fastest non-oscillatory convergence when `v0 == 0`.
    Critical,
    /// Overdamped (`zeta > 1 + 1e-9`): sluggish non-oscillatory decay governed by two real exponential modes.
    Over,
}

/// Physical parameters of a linear damped spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    /// Hooke spring stiffness `k > 0`.
    pub stiffness: f64,
    /// Viscous damping coefficient `c >= 0`.
    pub damping: f64,
    /// Inertial mass `m > 0`.
    pub mass: f64,
}

impl SpringParams {
    /// Creates and validates spring parameters.
    pub fn new(stiffness: f64, damping: f64, mass: f64) -> Result<Self, SpringError> {
        let params = Self {
            stiffness,
            damping,
            mass,
        };
        params.validate()?;
        Ok(params)
    }

    /// Soft, low-stiffness spring preset.
    #[must_use]
    pub fn gentle() -> Self {
        Self {
            stiffness: 120.0,
            damping: 14.0,
            mass: 1.0,
        }
    }

    /// Bouncy, underdamped spring preset.
    #[must_use]
    pub fn wobbly() -> Self {
        Self {
            stiffness: 180.0,
            damping: 12.0,
            mass: 1.0,
        }
    }

    /// Fast, responsive high-stiffness spring preset.
    #[must_use]
    pub fn stiff() -> Self {
        Self {
            stiffness: 210.0,
            damping: 20.0,
            mass: 1.0,
        }
    }

    /// Constructs spring parameters from a SwiftUI-style perceptual `duration_s` and `bounce`.
    ///
    /// Mapping (with `mass = 1.0`):
    /// - `omega = 2 * pi / duration_s`
    /// - `zeta = 1 - bounce` for `bounce >= 0`, else `1 / (1 + bounce)`
    /// - `stiffness = omega^2`, `damping = 2 * zeta * omega`
    ///
    /// Requires finite `duration_s > 0` and finite `bounce` in `[-1, 1)` (with `bounce = -1`
    /// rejected because `1 / (1 + bounce)` diverges).
    pub fn from_response(duration_s: f64, bounce: f64) -> Result<Self, SpringError> {
        if !duration_s.is_finite()
            || duration_s <= 0.0
            || !bounce.is_finite()
            || !(-1.0..1.0).contains(&bounce)
            || bounce == -1.0
        {
            return Err(SpringError::InvalidParams);
        }

        let omega = (2.0 * PI) / duration_s;
        let zeta = if bounce >= 0.0 {
            1.0 - bounce
        } else {
            1.0 / (1.0 + bounce)
        };
        let stiffness = omega * omega;
        let damping = 2.0 * zeta * omega;
        Self::new(stiffness, damping, 1.0)
    }

    /// Returns the dimensionless damping ratio `zeta = c / (2 * sqrt(k * m))`.
    #[must_use]
    pub fn damping_ratio(&self) -> f64 {
        let denom = 2.0 * self.stiffness.sqrt() * self.mass.sqrt();
        self.damping / denom
    }

    /// Returns the undamped natural angular frequency `omega0 = sqrt(k / m)`.
    #[must_use]
    pub fn natural_frequency(&self) -> f64 {
        self.stiffness.sqrt() / self.mass.sqrt()
    }

    /// Classifies the spring into its damping [`Regime`].
    ///
    /// Uses a relative tolerance of `1e-9` around `zeta = 1.0` for [`Regime::Critical`].
    #[must_use]
    pub fn regime(&self) -> Regime {
        classify_regime(self.damping_ratio())
    }

    fn validate(&self) -> Result<(f64, f64), SpringError> {
        if !self.stiffness.is_finite()
            || self.stiffness <= 0.0
            || !self.damping.is_finite()
            || self.damping < 0.0
            || !self.mass.is_finite()
            || self.mass <= 0.0
        {
            return Err(SpringError::InvalidParams);
        }

        let sqrt_k = self.stiffness.sqrt();
        let sqrt_m = self.mass.sqrt();
        let omega0 = sqrt_k / sqrt_m;
        let c_crit = 2.0 * sqrt_k * sqrt_m;
        let zeta = self.damping / c_crit;

        if !omega0.is_finite()
            || omega0 <= 0.0
            || !c_crit.is_finite()
            || c_crit <= 0.0
            || !zeta.is_finite()
        {
            return Err(SpringError::InvalidParams);
        }

        Ok((omega0, zeta))
    }
}

fn classify_regime(zeta: f64) -> Regime {
    if (zeta - 1.0).abs() <= CRITICAL_ZETA_TOL {
        Regime::Critical
    } else if zeta < 1.0 {
        Regime::Under
    } else {
        Regime::Over
    }
}

/// Precomputed closed-form solution coefficients for a validated [`Spring`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum SolverCoeffs {
    Under {
        alpha: f64,
        omega_d: f64,
        a: f64,
        b: f64,
        v_cos: f64,
        v_sin: f64,
        a_cos: f64,
        a_sin: f64,
    },
    Critical {
        omega0: f64,
        a: f64,
        b: f64,
    },
    Over {
        r1: f64,
        r2: f64,
        c1: f64,
        c2: f64,
    },
}

/// Closed-form analytic scalar spring evaluator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    params: SpringParams,
    from: f64,
    to: f64,
    v0: f64,
    regime: Regime,
    coeffs: SolverCoeffs,
}

impl Spring {
    /// Creates a new spring moving from `from` to `to` with initial velocity `v0`.
    pub fn new(params: SpringParams, from: f64, to: f64, v0: f64) -> Result<Self, SpringError> {
        let (omega0, zeta) = params.validate()?;
        if !from.is_finite() || !to.is_finite() || !v0.is_finite() {
            return Err(SpringError::InvalidParams);
        }

        let y0 = from - to;
        if !y0.is_finite() {
            return Err(SpringError::InvalidParams);
        }

        let regime = classify_regime(zeta);
        let coeffs = match regime {
            Regime::Under => {
                let alpha = zeta * omega0;
                let omega_d = omega0 * ((1.0 - zeta) * (1.0 + zeta)).sqrt();
                let a = y0;
                let b = (v0 + alpha * y0) / omega_d;
                let v_cos = v0;
                let v_sin = -(alpha * v0 + omega0 * omega0 * y0) / omega_d;
                let a_cos = -alpha * v_cos + omega_d * v_sin;
                let a_sin = -alpha * v_sin - omega_d * v_cos;

                if ![alpha, omega_d, a, b, v_cos, v_sin, a_cos, a_sin]
                    .iter()
                    .all(|v| v.is_finite())
                    || omega_d <= 0.0
                {
                    return Err(SpringError::InvalidParams);
                }

                SolverCoeffs::Under {
                    alpha,
                    omega_d,
                    a,
                    b,
                    v_cos,
                    v_sin,
                    a_cos,
                    a_sin,
                }
            }
            Regime::Critical => {
                let a = y0;
                let b = v0 + omega0 * y0;
                if !b.is_finite() || !(omega0 * b).is_finite() {
                    return Err(SpringError::InvalidParams);
                }
                SolverCoeffs::Critical { omega0, a, b }
            }
            Regime::Over => {
                let disc = ((zeta - 1.0) * (zeta + 1.0)).sqrt();
                let s = zeta + disc;
                let r2 = -omega0 * s;
                let r1 = -omega0 / s;
                let diff = 2.0 * omega0 * disc;
                let c1 = (v0 - r2 * y0) / diff;
                let c2 = (r1 * y0 - v0) / diff;

                if ![r1, r2, c1, c2, c1 * r1, c2 * r2]
                    .iter()
                    .all(|v| v.is_finite())
                    || r1 >= 0.0
                    || r2 >= r1
                    || diff <= 0.0
                {
                    return Err(SpringError::InvalidParams);
                }

                SolverCoeffs::Over { r1, r2, c1, c2 }
            }
        };

        Ok(Self {
            params,
            from,
            to,
            v0,
            regime,
            coeffs,
        })
    }

    /// Returns the spring's physical parameters.
    #[must_use]
    pub fn params(&self) -> SpringParams {
        self.params
    }

    /// Returns the initial position `x(0)`.
    #[must_use]
    pub fn from(&self) -> f64 {
        self.from
    }

    /// Returns the target equilibrium position.
    #[must_use]
    pub fn to(&self) -> f64 {
        self.to
    }

    /// Returns the initial velocity `x'(0)`.
    #[must_use]
    pub fn v0(&self) -> f64 {
        self.v0
    }

    /// Returns the damping [`Regime`] of this spring.
    #[must_use]
    pub fn regime(&self) -> Regime {
        self.regime
    }

    /// Evaluates the spring position `x(t)` at time `t >= 0`.
    pub fn value(&self, t: f64) -> Result<f64, SpringError> {
        validate_time(t)?;
        if t == 0.0 {
            return Ok(self.from);
        }
        if self.is_stationary() {
            return Ok(self.to);
        }
        Ok(self.to + self.displacement_unchecked(t)?)
    }

    /// Evaluates the spring velocity `x'(t)` at time `t >= 0`.
    pub fn velocity(&self, t: f64) -> Result<f64, SpringError> {
        validate_time(t)?;
        if t == 0.0 {
            return Ok(self.v0);
        }
        if self.is_stationary() {
            return Ok(0.0);
        }
        self.velocity_unchecked(t)
    }

    /// Computes the earliest time `t >= 0` (refined on a 1 ms grid via bisection from an
    /// analytic envelope upper bound) such that `|x(s) - to| < epsilon` and `|v(s)| < epsilon`
    /// for all `s >= t`.
    pub fn settle_time(&self, epsilon: f64) -> Result<f64, SpringError> {
        if !epsilon.is_finite() || epsilon <= 0.0 {
            return Err(SpringError::InvalidEpsilon);
        }
        if self.params.damping == 0.0 {
            return Err(SpringError::NeverSettles);
        }
        if self.is_stationary() {
            return Ok(0.0);
        }
        if self.is_settled_from(0.0, epsilon)? {
            return Ok(0.0);
        }

        let mut hi = self.analytic_envelope_bound(epsilon)?;
        if !hi.is_finite() {
            return Err(SpringError::NeverSettles);
        }

        // Guard against 1-ulp rounding right on the analytic envelope boundary.
        let mut guard_iters = 0;
        while !self.is_settled_from(hi, epsilon)? {
            hi = (hi + SETTLE_GRID_STEP_S) * 1.5;
            guard_iters += 1;
            if !hi.is_finite() || guard_iters > 64 {
                return Err(SpringError::NeverSettles);
            }
        }

        // Exact integer millisecond grid bisection when representable without precision loss.
        let max_grid_s = 1e12_f64;
        if hi <= max_grid_s {
            let mut lo_ms: u64 = 0;
            let mut hi_ms: u64 = (hi / SETTLE_GRID_STEP_S).ceil() as u64;
            if hi_ms == 0 {
                return Ok(0.0);
            }
            while !self.is_settled_from((hi_ms as f64) * SETTLE_GRID_STEP_S, epsilon)? {
                hi_ms = hi_ms.saturating_add(1);
            }

            while lo_ms + 1 < hi_ms {
                let mid_ms = lo_ms + (hi_ms - lo_ms) / 2;
                let t_mid = (mid_ms as f64) * SETTLE_GRID_STEP_S;
                if self.is_settled_from(t_mid, epsilon)? {
                    hi_ms = mid_ms;
                } else {
                    lo_ms = mid_ms;
                }
            }
            return Ok((hi_ms as f64) * SETTLE_GRID_STEP_S);
        }

        // Fallback bisection for astronomical settle horizons (> 10^12 s).
        let mut lo = 0.0_f64;
        for _ in 0..100 {
            if hi - lo <= SETTLE_GRID_STEP_S {
                break;
            }
            let mid = lo + 0.5 * (hi - lo);
            if self.is_settled_from(mid, epsilon)? {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Ok(hi)
    }

    /// Samples `frames` positions at frame rate `fps` (`t = frame / fps` for `frame in 0..frames`).
    pub fn sample(&self, fps: f64, frames: usize) -> Result<Vec<f64>, SpringError> {
        if !fps.is_finite() || fps <= 0.0 || frames == 0 {
            return Err(SpringError::InvalidSampling);
        }
        let max_t = ((frames - 1) as f64) / fps;
        if !max_t.is_finite() {
            return Err(SpringError::InvalidSampling);
        }

        let mut out = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = (i as f64) / fps;
            out.push(self.value(t)?);
        }
        Ok(out)
    }

    #[inline]
    fn is_stationary(&self) -> bool {
        self.from == self.to && self.v0 == 0.0
    }

    fn displacement_unchecked(&self, t: f64) -> Result<f64, SpringError> {
        match self.coeffs {
            SolverCoeffs::Under {
                alpha,
                omega_d,
                a,
                b,
                ..
            } => {
                if alpha > 0.0 && alpha * t > EXP_UNDERFLOW_LIMIT {
                    return Ok(0.0);
                }
                let phase = omega_d * t;
                if !phase.is_finite() {
                    return Err(SpringError::InvalidTime);
                }
                let decay = (-alpha * t).exp();
                let (sin_p, cos_p) = phase.sin_cos();
                Ok(decay * (a * cos_p + b * sin_p))
            }
            SolverCoeffs::Critical { omega0, a, b } => {
                let u = omega0 * t;
                if u > EXP_UNDERFLOW_LIMIT {
                    return Ok(0.0);
                }
                let decay = (-u).exp();
                Ok(decay * (a + b * t))
            }
            SolverCoeffs::Over { r1, r2, c1, c2 } => {
                let term1 = if -r1 * t > EXP_UNDERFLOW_LIMIT {
                    0.0
                } else {
                    c1 * (r1 * t).exp()
                };
                let term2 = if -r2 * t > EXP_UNDERFLOW_LIMIT {
                    0.0
                } else {
                    c2 * (r2 * t).exp()
                };
                Ok(term1 + term2)
            }
        }
    }

    fn velocity_unchecked(&self, t: f64) -> Result<f64, SpringError> {
        match self.coeffs {
            SolverCoeffs::Under {
                alpha,
                omega_d,
                v_cos,
                v_sin,
                ..
            } => {
                if alpha > 0.0 && alpha * t > EXP_UNDERFLOW_LIMIT {
                    return Ok(0.0);
                }
                let phase = omega_d * t;
                if !phase.is_finite() {
                    return Err(SpringError::InvalidTime);
                }
                let decay = (-alpha * t).exp();
                let (sin_p, cos_p) = phase.sin_cos();
                Ok(decay * (v_cos * cos_p + v_sin * sin_p))
            }
            SolverCoeffs::Critical { omega0, b, .. } => {
                let u = omega0 * t;
                if u > EXP_UNDERFLOW_LIMIT {
                    return Ok(0.0);
                }
                let decay = (-u).exp();
                Ok(decay * (self.v0 - omega0 * b * t))
            }
            SolverCoeffs::Over { r1, r2, c1, c2 } => {
                let term1 = if -r1 * t > EXP_UNDERFLOW_LIMIT {
                    0.0
                } else {
                    c1 * r1 * (r1 * t).exp()
                };
                let term2 = if -r2 * t > EXP_UNDERFLOW_LIMIT {
                    0.0
                } else {
                    c2 * r2 * (r2 * t).exp()
                };
                Ok(term1 + term2)
            }
        }
    }

    /// Computes a provable analytic upper bound `T_env >= 0` such that
    /// `|y(t)| < epsilon` and `|v(t)| < epsilon` for all `t >= T_env`.
    fn analytic_envelope_bound(&self, epsilon: f64) -> Result<f64, SpringError> {
        match self.coeffs {
            SolverCoeffs::Under {
                alpha,
                a,
                b,
                v_cos,
                v_sin,
                ..
            } => {
                if alpha <= 0.0 {
                    return Err(SpringError::NeverSettles);
                }
                let r_x = a.hypot(b);
                let r_v = v_cos.hypot(v_sin);
                let r = r_x.max(r_v);
                if r < epsilon {
                    return Ok(0.0);
                }
                Ok((r / epsilon).ln() / alpha + SETTLE_GRID_STEP_S)
            }
            SolverCoeffs::Critical { omega0, a, b } => {
                // Uses u * exp(-u/2) <= 2/e for u = omega0 * t >= 0:
                // |y(t)| <= (|a| + 2|b|/(e*omega0)) * exp(-omega0 * t / 2)
                // |v(t)| <= (|v0| + 2|b|/e) * exp(-omega0 * t / 2)
                let r_x = a.abs() + (2.0 * b.abs()) / (E * omega0);
                let r_v = self.v0.abs() + (2.0 * b.abs()) / E;
                let r = r_x.max(r_v);
                if r < epsilon {
                    return Ok(0.0);
                }
                Ok(2.0 * (r / epsilon).ln() / omega0 + SETTLE_GRID_STEP_S)
            }
            SolverCoeffs::Over { r1, r2, c1, c2 } => {
                let lambda = -r1;
                if lambda <= 0.0 {
                    return Err(SpringError::NeverSettles);
                }
                let r_x = c1.abs() + c2.abs();
                let r_v = (c1 * r1).abs() + (c2 * r2).abs();
                let r = r_x.max(r_v);
                if r < epsilon {
                    return Ok(0.0);
                }
                Ok((r / epsilon).ln() / lambda + SETTLE_GRID_STEP_S)
            }
        }
    }

    /// Exact test for whether `|y(s)| < epsilon` and `|v(s)| < epsilon` holds for ALL `s >= t`.
    fn is_settled_from(&self, t: f64, epsilon: f64) -> Result<bool, SpringError> {
        let y_t = if t == 0.0 {
            self.from - self.to
        } else {
            self.displacement_unchecked(t)?
        };
        let v_t = if t == 0.0 {
            self.v0
        } else {
            self.velocity_unchecked(t)?
        };
        if y_t.abs() >= epsilon || v_t.abs() >= epsilon {
            return Ok(false);
        }

        match self.coeffs {
            SolverCoeffs::Under {
                omega_d,
                v_cos,
                v_sin,
                a_cos,
                a_sin,
                ..
            } => {
                // Extrema of y(s) occur at roots of v(s) = 0, spaced by pi / omega_d with
                // strictly decreasing amplitude; thus the first extremum after t maximizes |y(s)|
                // on (t, inf). Likewise for v(s) at roots of v'(s) = 0.
                if let Some(s_y) = next_trig_zero(v_cos, v_sin, omega_d, t)
                    && self.displacement_unchecked(s_y)?.abs() >= epsilon
                {
                    return Ok(false);
                }
                if let Some(s_v) = next_trig_zero(a_cos, a_sin, omega_d, t)
                    && self.velocity_unchecked(s_v)?.abs() >= epsilon
                {
                    return Ok(false);
                }
                Ok(true)
            }
            SolverCoeffs::Critical { omega0, b, .. } => {
                // At most one interior extremum for y(s) and at most one for v(s).
                if b != 0.0 {
                    let s_y = self.v0 / (omega0 * b);
                    if s_y.is_finite()
                        && s_y > t
                        && self.displacement_unchecked(s_y)?.abs() >= epsilon
                    {
                        return Ok(false);
                    }
                    let s_v = (self.v0 + b) / (omega0 * b);
                    if s_v.is_finite() && s_v > t && self.velocity_unchecked(s_v)?.abs() >= epsilon
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            SolverCoeffs::Over { r1, r2, c1, c2 } => {
                // At most one interior extremum for y(s) and at most one for v(s).
                if c1 != 0.0 && c2 != 0.0 {
                    let diff = r1 - r2;
                    let ratio_y = -(c2 * r2) / (c1 * r1);
                    if ratio_y.is_finite() && ratio_y > 0.0 {
                        let s_y = ratio_y.ln() / diff;
                        if s_y.is_finite()
                            && s_y > t
                            && self.displacement_unchecked(s_y)?.abs() >= epsilon
                        {
                            return Ok(false);
                        }
                    }
                    let ratio_v = -(c2 * r2 * r2) / (c1 * r1 * r1);
                    if ratio_v.is_finite() && ratio_v > 0.0 {
                        let s_v = ratio_v.ln() / diff;
                        if s_v.is_finite()
                            && s_v > t
                            && self.velocity_unchecked(s_v)?.abs() >= epsilon
                        {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
        }
    }
}

/// Evaluates an N-dimensional spring component-wise with zero initial velocity.
pub fn spring_vec<const N: usize>(
    params: SpringParams,
    from: [f64; N],
    to: [f64; N],
    t: f64,
) -> Result<[f64; N], SpringError> {
    params.validate()?;
    validate_time(t)?;

    let mut out = [0.0_f64; N];
    for i in 0..N {
        let spring = Spring::new(params, from[i], to[i], 0.0)?;
        out[i] = spring.value(t)?;
    }
    Ok(out)
}

fn validate_time(t: f64) -> Result<(), SpringError> {
    if !t.is_finite() || t < 0.0 {
        return Err(SpringError::InvalidTime);
    }
    Ok(())
}

/// Returns the smallest `s > t` satisfying `p * cos(omega_d * s) + q * sin(omega_d * s) = 0`.
fn next_trig_zero(p: f64, q: f64, omega_d: f64, t: f64) -> Option<f64> {
    if p == 0.0 && q == 0.0 {
        return None;
    }
    let theta0 = (-p).atan2(q);
    let u = omega_d * t;
    if !u.is_finite() {
        return None;
    }
    let k = ((u - theta0) / PI).floor() + 1.0;
    let half_period = PI / omega_d;
    let mut s = (theta0 + k * PI) / omega_d;
    if s <= t {
        s += half_period;
    } else {
        let prev = s - half_period;
        if prev > t {
            s = prev;
        }
    }
    s.is_finite().then_some(s)
}
