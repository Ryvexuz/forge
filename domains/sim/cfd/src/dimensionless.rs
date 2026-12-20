//! Fluid dimensionless numbers, pipe flow regime classification, and classic
//! convection and friction correlations.
//!
//! All dimensional inputs use SI units:
//! - density `rho`: kg/m³
//! - velocity `velocity`: m/s
//! - characteristic length `length`: m
//! - dynamic viscosity `mu`: Pa·s (kg/(m·s))
//! - kinematic viscosity `nu`: m²/s
//! - specific heat capacity `cp`: J/(kg·K)
//! - thermal conductivity `k`: W/(m·K)
//! - gravitational acceleration `g`: m/s²
//! - thermal expansion coefficient `beta`: 1/K
//! - temperature difference `delta_t`: K
//!
//! Every function performs fail-closed validation on inputs and outputs and
//! never panics.

use std::fmt;

/// Error returned when validating inputs or evaluating dimensionless correlations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DimError {
    /// An input or intermediate/final result is `NaN`, `+inf`, or `-inf`.
    NonFinite,
    /// A strictly positive physical property or parameter was zero or negative.
    NonPositive(&'static str),
    /// A parameter lies outside the validity domain of the correlation or regime.
    OutOfValidity {
        /// Name of the out-of-range parameter or dimensionless group.
        what: &'static str,
        /// The offending finite value.
        value: f64,
    },
}

impl fmt::Display for DimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value encountered"),
            Self::NonPositive(name) => write!(f, "parameter `{name}` must be strictly positive"),
            Self::OutOfValidity { what, value } => {
                write!(
                    f,
                    "parameter `{what}` value {value} is outside validity range"
                )
            }
        }
    }
}

impl std::error::Error for DimError {}

/// Pipe flow regime classification based on the Reynolds number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Regime {
    /// Laminar pipe flow: `Re` in `[0, 2300)`.
    Laminar,
    /// Transitional pipe flow: `Re` in `[2300, 4000)`.
    Transitional,
    /// Turbulent pipe flow: `Re` in `[4000, ∞)`.
    Turbulent,
}

impl fmt::Display for Regime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Laminar => write!(f, "laminar"),
            Self::Transitional => write!(f, "transitional"),
            Self::Turbulent => write!(f, "turbulent"),
        }
    }
}

/// Pipe laminar-to-transitional threshold Reynolds number.
const PIPE_LAMINAR_LIMIT: f64 = 2300.0;

/// Pipe transitional-to-turbulent threshold Reynolds number.
const PIPE_TURBULENT_THRESHOLD: f64 = 4000.0;

/// Minimum Reynolds number for Dittus-Boelter validity.
const DITTUS_BOELTER_RE_MIN: f64 = 1e4;

/// Minimum Prandtl number for Dittus-Boelter validity.
const DITTUS_BOELTER_PR_MIN: f64 = 0.6;

/// Maximum Prandtl number for Dittus-Boelter validity.
const DITTUS_BOELTER_PR_MAX: f64 = 160.0;

/// Lower strict bound on `Re * Pr` for Churchill-Bernstein validity.
const CHURCHILL_BERNSTEIN_PE_MIN: f64 = 0.2;

/// Maximum relative roughness `ε/D` for Haaland friction correlation validity.
const HAALAND_ROUGHNESS_MAX: f64 = 0.05;

#[inline]
fn require_finite(values: &[f64]) -> Result<(), DimError> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(DimError::NonFinite)
    }
}

#[inline]
fn require_positive(name: &'static str, value: f64) -> Result<(), DimError> {
    if value > 0.0 {
        Ok(())
    } else {
        Err(DimError::NonPositive(name))
    }
}

#[inline]
fn finish_finite(value: f64) -> Result<f64, DimError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(DimError::NonFinite)
    }
}

/// Computes the Reynolds number `Re = ρ · |V| · L / μ`.
///
/// `velocity` may be negative (reverse flow) or zero; its magnitude `|V|` is used.
/// `rho`, `length`, and `mu` must be strictly positive and finite.
pub fn reynolds(rho: f64, velocity: f64, length: f64, mu: f64) -> Result<f64, DimError> {
    require_finite(&[rho, velocity, length, mu])?;
    require_positive("rho", rho)?;
    require_positive("length", length)?;
    require_positive("mu", mu)?;

    finish_finite((rho * velocity.abs() * length) / mu)
}

/// Computes the Prandtl number `Pr = c_p · μ / k`.
///
/// All three fluid properties (`cp`, `mu`, `k`) must be strictly positive and finite.
pub fn prandtl(cp: f64, mu: f64, k: f64) -> Result<f64, DimError> {
    require_finite(&[cp, mu, k])?;
    require_positive("cp", cp)?;
    require_positive("mu", mu)?;
    require_positive("k", k)?;

    finish_finite((cp * mu) / k)
}

/// Computes the Grashof number `Gr = g · β · |ΔT| · L³ / ν²`.
///
/// `delta_t` may be negative or zero; its magnitude `|ΔT|` is used.
/// `g`, `beta`, `length`, and `nu` must be strictly positive and finite.
pub fn grashof(g: f64, beta: f64, delta_t: f64, length: f64, nu: f64) -> Result<f64, DimError> {
    require_finite(&[g, beta, delta_t, length, nu])?;
    require_positive("g", g)?;
    require_positive("beta", beta)?;
    require_positive("length", length)?;
    require_positive("nu", nu)?;

    let gr = (g * beta * delta_t.abs() * length.powi(3)) / (nu * nu);
    finish_finite(gr)
}

/// Computes the Rayleigh number `Ra = Gr · Pr`.
///
/// Requires finite `gr >= 0` and strictly positive finite `pr > 0`.
pub fn rayleigh(gr: f64, pr: f64) -> Result<f64, DimError> {
    require_finite(&[gr, pr])?;
    if gr < 0.0 {
        return Err(DimError::OutOfValidity {
            what: "gr",
            value: gr,
        });
    }
    require_positive("pr", pr)?;

    if gr == 0.0 {
        Ok(0.0)
    } else {
        finish_finite(gr * pr)
    }
}

/// Computes the Péclet number `Pe = Re · Pr`.
///
/// Requires finite `re >= 0` and strictly positive finite `pr > 0`.
pub fn peclet(re: f64, pr: f64) -> Result<f64, DimError> {
    require_finite(&[re, pr])?;
    if re < 0.0 {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }
    require_positive("pr", pr)?;

    if re == 0.0 {
        Ok(0.0)
    } else {
        finish_finite(re * pr)
    }
}

/// Computes the turbulent pipe Nusselt number using the Dittus-Boelter correlation:
/// `Nu = 0.023 · Re^0.8 · Pr^n`, where `n = 0.4` for heating and `n = 0.3` for cooling.
///
/// Valid for `Re >= 1e4` and `0.6 <= Pr <= 160`. Returns [`DimError::OutOfValidity`]
/// outside those bounds.
pub fn nusselt_dittus_boelter(re: f64, pr: f64, heating: bool) -> Result<f64, DimError> {
    require_finite(&[re, pr])?;
    if re < DITTUS_BOELTER_RE_MIN {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }
    if !(DITTUS_BOELTER_PR_MIN..=DITTUS_BOELTER_PR_MAX).contains(&pr) {
        return Err(DimError::OutOfValidity {
            what: "pr",
            value: pr,
        });
    }

    let n = if heating { 0.4 } else { 0.3 };
    let nu = 0.023 * re.powf(0.8) * pr.powf(n);
    finish_finite(nu)
}

/// Computes the average Nusselt number for a cylinder in crossflow using the
/// Churchill-Bernstein (1977) correlation:
///
/// `Nu = 0.3 + [0.62 · Re^(1/2) · Pr^(1/3) / (1 + (0.4 / Pr)^(2/3))^(1/4)] · [1 + (Re / 282000)^(5/8)]^(4/5)`
///
/// Valid when `Re >= 0`, `Pr > 0`, and `Re · Pr > 0.2`.
pub fn nusselt_churchill_bernstein(re: f64, pr: f64) -> Result<f64, DimError> {
    require_finite(&[re, pr])?;
    require_positive("pr", pr)?;
    if re < 0.0 {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }

    let pe = re * pr;
    if !pe.is_finite() {
        return Err(DimError::NonFinite);
    }
    if pe <= CHURCHILL_BERNSTEIN_PE_MIN {
        return Err(DimError::OutOfValidity {
            what: "re_pr",
            value: pe,
        });
    }

    let pr_denom = (1.0 + (0.4 / pr).powf(2.0 / 3.0)).powf(0.25);
    let re_factor = (1.0 + (re / 282_000.0).powf(5.0 / 8.0)).powf(4.0 / 5.0);
    let nu = 0.3 + (0.62 * re.sqrt() * pr.cbrt() / pr_denom) * re_factor;
    finish_finite(nu)
}

/// Computes the laminar circular-pipe Darcy friction factor `f = 64 / Re`.
///
/// Valid for strictly positive `0 < Re < 2300`.
pub fn darcy_laminar(re: f64) -> Result<f64, DimError> {
    require_finite(&[re])?;
    require_positive("re", re)?;
    if re >= PIPE_LAMINAR_LIMIT {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }

    finish_finite(64.0 / re)
}

/// Classifies internal circular-pipe flow regime from the Reynolds number.
///
/// Uses half-open intervals `[0, 2300)` -> [`Regime::Laminar`],
/// `[2300, 4000)` -> [`Regime::Transitional`], and `[4000, ∞)` -> [`Regime::Turbulent`].
pub fn flow_regime(re: f64) -> Result<Regime, DimError> {
    require_finite(&[re])?;
    if re < 0.0 {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }

    if re < PIPE_LAMINAR_LIMIT {
        Ok(Regime::Laminar)
    } else if re < PIPE_TURBULENT_THRESHOLD {
        Ok(Regime::Transitional)
    } else {
        Ok(Regime::Turbulent)
    }
}

/// Computes the turbulent pipe Darcy friction factor using the explicit
/// Haaland (1983) equation:
///
/// `1 / sqrt(f) = -1.8 · log10((ε / (3.7 · D))^1.11 + 6.9 / Re)`
///
/// Valid for `Re >= 4000` and `0 <= rel_roughness <= 0.05`.
pub fn haaland_friction(re: f64, rel_roughness: f64) -> Result<f64, DimError> {
    require_finite(&[re, rel_roughness])?;
    if re < PIPE_TURBULENT_THRESHOLD {
        return Err(DimError::OutOfValidity {
            what: "re",
            value: re,
        });
    }
    if !(0.0..=HAALAND_ROUGHNESS_MAX).contains(&rel_roughness) {
        return Err(DimError::OutOfValidity {
            what: "rel_roughness",
            value: rel_roughness,
        });
    }

    let rough_term = if rel_roughness == 0.0 {
        0.0
    } else {
        (rel_roughness / 3.7).powf(1.11)
    };
    let arg = rough_term + 6.9 / re;
    if !(arg > 0.0 && arg < 1.0) {
        return Err(DimError::NonFinite);
    }

    let inv_sqrt_f = -1.8 * arg.log10();
    let f = 1.0 / (inv_sqrt_f * inv_sqrt_f);
    finish_finite(f)
}
