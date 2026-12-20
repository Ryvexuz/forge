//! Darcy friction factor for fully developed pipe flow.
//!
//! Provides the laminar Hagen-Poiseuille law `f = 64/Re`, the implicit
//! Colebrook-White equation (solved by Newton iteration in `x = 1/sqrt(f)`),
//! the explicit Swamee-Jain and Haaland approximations, a regime-aware
//! [`darcy`] dispatcher, and the Darcy-Weisbach head loss.
//!
//! `rel_rough` is the relative roughness `ε/D` (dimensionless). Every function
//! validates its inputs fail-closed, returns an error instead of a non-finite
//! or unconverged value, and never panics.

use std::f64::consts::LN_10;
use std::fmt;

/// Upper bound of the laminar regime (exclusive).
pub const RE_LAMINAR_MAX: f64 = 2300.0;
/// Lower bound of the turbulent regime (exclusive).
pub const RE_TURBULENT_MIN: f64 = 4000.0;
/// Largest accepted relative roughness `ε/D`.
pub const MAX_REL_ROUGHNESS: f64 = 0.05;
/// Relative Newton step tolerance on `x = 1/sqrt(f)` for [`colebrook`]
/// (`|Δx| <= tol * x`), also used as the residual tolerance
/// `|g(x)| <= tol * (1 + x)` checked on the updated iterate.
pub const COLEBROOK_TOL: f64 = 1e-12;
/// Newton iteration limit for [`colebrook`].
pub const COLEBROOK_MAX_ITER: u32 = 50;

/// Pipe flow regime by Reynolds number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowRegime {
    /// `Re < 2300`.
    Laminar,
    /// `2300 <= Re <= 4000`.
    Transitional,
    /// `Re > 4000`.
    Turbulent,
}

/// Turbulent friction-factor model used by [`darcy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrictionModel {
    /// Implicit Colebrook-White equation (reference).
    Colebrook,
    /// Explicit Swamee-Jain (1976) approximation.
    SwameeJain,
    /// Explicit Haaland (1983) approximation.
    Haaland,
}

/// Error from friction-factor and head-loss evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrictionError {
    /// An input or result is `NaN` or infinite.
    NonFinite,
    /// The Reynolds number is zero or negative.
    NonPositiveReynolds,
    /// The relative roughness `ε/D` is negative.
    NegativeRoughness,
    /// The relative roughness `ε/D` exceeds [`MAX_REL_ROUGHNESS`].
    RoughnessTooLarge,
    /// The Colebrook Newton iteration did not converge.
    NoConvergence,
    /// A head-loss argument (`f`, length, diameter, velocity, `g`) is zero or negative.
    NonPositiveArgument,
}

impl fmt::Display for FrictionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "non-finite input or result",
            Self::NonPositiveReynolds => "Reynolds number must be strictly positive",
            Self::NegativeRoughness => "relative roughness must not be negative",
            Self::RoughnessTooLarge => "relative roughness exceeds 0.05",
            Self::NoConvergence => "Colebrook iteration did not converge",
            Self::NonPositiveArgument => "head-loss argument must be strictly positive",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for FrictionError {}

fn check_re(re: f64) -> Result<(), FrictionError> {
    if !re.is_finite() {
        Err(FrictionError::NonFinite)
    } else if re <= 0.0 {
        Err(FrictionError::NonPositiveReynolds)
    } else {
        Ok(())
    }
}

fn check_rough(rel_rough: f64) -> Result<(), FrictionError> {
    if !rel_rough.is_finite() {
        Err(FrictionError::NonFinite)
    } else if rel_rough < 0.0 {
        Err(FrictionError::NegativeRoughness)
    } else if rel_rough > MAX_REL_ROUGHNESS {
        Err(FrictionError::RoughnessTooLarge)
    } else {
        Ok(())
    }
}

fn check_turbulent_inputs(re: f64, rel_rough: f64) -> Result<(), FrictionError> {
    check_re(re)?;
    check_rough(rel_rough)
}

fn finite_positive(value: f64) -> Result<f64, FrictionError> {
    // A non-positive result means the formula left its domain; report it as
    // an undefined (non-finite) output rather than returning it.
    if !(value.is_finite() && value > 0.0) {
        Err(FrictionError::NonFinite)
    } else {
        Ok(value)
    }
}

/// Classifies the flow regime: laminar below 2300, turbulent above 4000.
pub fn regime(re: f64) -> Result<FlowRegime, FrictionError> {
    check_re(re)?;
    Ok(if re < RE_LAMINAR_MAX {
        FlowRegime::Laminar
    } else if re > RE_TURBULENT_MIN {
        FlowRegime::Turbulent
    } else {
        FlowRegime::Transitional
    })
}

/// Laminar Darcy friction factor `f = 64/Re`.
pub fn laminar(re: f64) -> Result<f64, FrictionError> {
    check_re(re)?;
    finite_positive(64.0 / re)
}

/// Swamee-Jain explicit approximation
/// `f = 0.25 / log10(ε/(3.7 D) + 5.74/Re^0.9)^2`.
///
/// The formula implies `1/sqrt(f) = -2 log10(...)`, so it is only defined
/// while the logarithm is negative. When `ε/(3.7 D) + 5.74/Re^0.9 >= 1`
/// (`Re <~ 7`) it returns [`FrictionError::NonFinite`] instead of the
/// unphysical branch.
pub fn swamee_jain(re: f64, rel_rough: f64) -> Result<f64, FrictionError> {
    check_turbulent_inputs(re, rel_rough)?;
    let log = (rel_rough / 3.7 + 5.74 / re.powf(0.9)).log10();
    if !(log.is_finite() && log < 0.0) {
        return Err(FrictionError::NonFinite);
    }
    finite_positive(0.25 / (log * log))
}

/// Haaland explicit approximation
/// `1/sqrt(f) = -1.8 log10((ε/(3.7 D))^1.11 + 6.9/Re)`.
pub fn haaland(re: f64, rel_rough: f64) -> Result<f64, FrictionError> {
    check_turbulent_inputs(re, rel_rough)?;
    let inv_sqrt_f = -1.8 * ((rel_rough / 3.7).powf(1.11) + 6.9 / re).log10();
    if !inv_sqrt_f.is_finite() || inv_sqrt_f <= 0.0 {
        return Err(FrictionError::NonFinite);
    }
    finite_positive(1.0 / (inv_sqrt_f * inv_sqrt_f))
}

/// Colebrook-White friction factor
/// `1/sqrt(f) = -2 log10(ε/(3.7 D) + 2.51/(Re sqrt(f)))`, solved by Newton
/// iteration in `x = 1/sqrt(f)` from a seed left of the root until the
/// relative step `|Δx| <= 1e-12 x` and the residual at the new iterate is
/// at most `1e-12 (1 + x)`, with at most 50 iterations.
pub fn colebrook(re: f64, rel_rough: f64) -> Result<f64, FrictionError> {
    colebrook_with_max_iterations(re, rel_rough, COLEBROOK_MAX_ITER)
}

/// Colebrook residual `g(x) = x + 2 log10(a + b x)` with `a = ε/(3.7 D)` and
/// `b = 2.51/Re`, or `None` if the logarithm argument left its domain.
fn colebrook_g(a: f64, b: f64, x: f64) -> Option<(f64, f64)> {
    let arg = a + b * x;
    if !(arg.is_finite() && arg > 0.0) {
        return None;
    }
    Some((x + 2.0 * arg.log10(), arg))
}

/// Newton seed for [`colebrook`].
///
/// `g` is increasing and concave with `g(0+) < 0`, so Newton started at or
/// left of the root climbs to it monotonically without overshoot.
/// `x_safe = min(1, Re/25.1)` is always at or left of the root: it gives
/// `x_safe <= 1` and `b x_safe <= 0.1`, so `a + b x_safe <= 0.0135 + 0.1`
/// and `-2 log10(a + b x_safe) >= 1.89 > x_safe`, i.e. `g(x_safe) < 0`.
/// The Swamee-Jain estimate is used instead only where it is defined and
/// larger, so a near-pole Swamee-Jain value (huge `f`, tiny `x`) never
/// becomes the seed.
fn colebrook_seed(re: f64, rel_rough: f64) -> f64 {
    let safe = (re / 25.1).min(1.0);
    match swamee_jain(re, rel_rough) {
        Ok(f) => {
            let x = 1.0 / f.sqrt();
            if x.is_finite() && x > safe { x } else { safe }
        }
        Err(_) => safe,
    }
}

/// [`colebrook`] with an explicit Newton iteration limit. Returns
/// [`FrictionError::NoConvergence`] if the step and residual tolerances
/// are not both met within `max_iter` steps (so `max_iter = 0` always
/// fails).
pub fn colebrook_with_max_iterations(
    re: f64,
    rel_rough: f64,
    max_iter: u32,
) -> Result<f64, FrictionError> {
    check_turbulent_inputs(re, rel_rough)?;
    let a = rel_rough / 3.7;
    let b = 2.51 / re;
    let mut x = colebrook_seed(re, rel_rough);
    for _ in 0..max_iter {
        let Some((g, arg)) = colebrook_g(a, b, x) else {
            return Err(FrictionError::NoConvergence);
        };
        // g'(x) = 1 + 2 b / (ln10 (a + b x)).
        let dg = 1.0 + 2.0 * b / (LN_10 * arg);
        let dx = g / dg;
        if !dx.is_finite() {
            return Err(FrictionError::NoConvergence);
        }
        let next = x - dx;
        if !(next.is_finite() && next > 0.0) {
            // A full Newton step from right of the root lands left of it and
            // can leave the domain x > 0 if the seed overshot the root.
            // Halving x moves towards the root side where plain Newton then
            // climbs monotonically to the root without overshoot.
            x *= 0.5;
            continue;
        }
        x = next;
        // A relative (not absolute) step test: near x -> 0, g' ~ 1/x is huge,
        // so an absolute |Δx| can be tiny while g is still far from zero.
        // Since x g'(x) <= x + 2/ln10, |Δx| <= tol x bounds the residual;
        // it is also checked directly on the updated iterate.
        if dx.abs() <= COLEBROOK_TOL * x {
            let Some((g_next, _)) = colebrook_g(a, b, x) else {
                return Err(FrictionError::NoConvergence);
            };
            if g_next.abs() <= COLEBROOK_TOL * (1.0 + x) {
                return finite_positive(1.0 / (x * x));
            }
        }
    }
    Err(FrictionError::NoConvergence)
}

fn turbulent(re: f64, rel_rough: f64, model: FrictionModel) -> Result<f64, FrictionError> {
    match model {
        FrictionModel::Colebrook => colebrook(re, rel_rough),
        FrictionModel::SwameeJain => swamee_jain(re, rel_rough),
        FrictionModel::Haaland => haaland(re, rel_rough),
    }
}

/// Regime-aware Darcy friction factor.
///
/// Below `Re = 2300` returns `64/Re`; above `Re = 4000` returns `model`;
/// in between, interpolates linearly in `Re` from `64/2300` to the model
/// value at `Re = 4000`, so the result is continuous at both boundaries.
/// `rel_rough` is validated in every regime.
pub fn darcy(re: f64, rel_rough: f64, model: FrictionModel) -> Result<f64, FrictionError> {
    check_turbulent_inputs(re, rel_rough)?;
    match regime(re)? {
        FlowRegime::Laminar => laminar(re),
        FlowRegime::Turbulent => turbulent(re, rel_rough, model),
        FlowRegime::Transitional => {
            let f_lo = laminar(RE_LAMINAR_MAX)?;
            let f_hi = turbulent(RE_TURBULENT_MIN, rel_rough, model)?;
            let t = (re - RE_LAMINAR_MAX) / (RE_TURBULENT_MIN - RE_LAMINAR_MAX);
            finite_positive(f_lo + (f_hi - f_lo) * t)
        }
    }
}

/// Darcy-Weisbach head loss `h_f = f (L/D) v² / (2 g)` in metres.
///
/// Every argument must be finite and strictly positive.
pub fn head_loss(
    f: f64,
    length_m: f64,
    diameter_m: f64,
    velocity_mps: f64,
    g: f64,
) -> Result<f64, FrictionError> {
    let args = [f, length_m, diameter_m, velocity_mps, g];
    if args.iter().any(|v| !v.is_finite()) {
        return Err(FrictionError::NonFinite);
    }
    if args.iter().any(|&v| v <= 0.0) {
        return Err(FrictionError::NonPositiveArgument);
    }
    let h = f * (length_m / diameter_m) * velocity_mps * velocity_mps / (2.0 * g);
    if h.is_finite() {
        Ok(h)
    } else {
        Err(FrictionError::NonFinite)
    }
}
