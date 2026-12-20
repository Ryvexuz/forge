//! Griffith / linear-elastic fracture mechanics (LEFM) and Paris-law fatigue life.
//!
//! Conventions and units (any consistent set works; SI is assumed in the docs):
//! - Stresses `σ` and Young's modulus `E` in pascals (or MPa, consistently).
//! - Crack half-length `a` in metres. For a centre crack of total length `2a` the dimensionless
//!   geometry factor is `Y = 1`; edge cracks and finite-width corrections use other `Y` values.
//! - Mode-I stress intensity `K = Y·σ·√(πa)` in `Pa·√m`.
//! - Griffith critical stress (plane stress) `σ_f = √(2Eγ/(πa))`, with surface energy `γ` in
//!   `J/m²`.
//! - Energy release rate (plane stress) `G = K²/E`.
//! - Paris law `da/dN = C·(ΔK)^m`, with `ΔK = Y·Δσ·√(πa)`.
//!
//! The Paris law integrates in closed form because `ΔK^m = (YΔσ√π)^m · a^(m/2)`:
//!
//! - `m ≠ 2`: `N = (a_f^(1-m/2) - a_0^(1-m/2)) / (C·(YΔσ√π)^m·(1-m/2))`
//! - `m = 2`: `N = ln(a_f/a_0) / (C·(YΔσ√π)²)`
//!
//! The `m ≠ 2` branch is evaluated as `a_0^p · expm1(p·ln(a_f/a_0)) / p` with `p = 1 - m/2`. That
//! form is algebraically identical but stays accurate as `p → 0`, so the result is continuous
//! across the `ln` branch, which is selected when `|m - 2| < 1e-12`.
//!
//! Every function validates its inputs and fails closed: non-finite values return
//! [`FractureError::NonFinite`], and quantities that must be positive return
//! [`FractureError::NonPositive`]. Results that overflow or underflow to a non-finite or
//! non-positive value are reported the same way, so no function panics or returns NaN.

use std::f64::consts::PI;
use std::fmt;

/// `|m - 2|` below this selects the logarithmic Paris-law branch.
const LOG_BRANCH_TOLERANCE: f64 = 1e-12;

/// Errors returned by the fracture-mechanics functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FractureError {
    /// The named input, or a derived result, is NaN or infinite.
    NonFinite(&'static str),
    /// The named input, or a derived result, is zero or negative where it must be positive.
    NonPositive(&'static str),
    /// The initial crack `a0` is already at or beyond the critical length `ac`.
    AlreadyCritical {
        /// Initial crack half-length.
        a0: f64,
        /// Critical crack half-length at the peak stress.
        ac: f64,
    },
    /// The named range is empty or inverted (for example `af <= a0`).
    InvalidRange(&'static str),
}

impl fmt::Display for FractureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(name) => write!(f, "`{name}` is not finite"),
            Self::NonPositive(name) => write!(f, "`{name}` must be positive"),
            Self::AlreadyCritical { a0, ac } => write!(
                f,
                "initial crack half-length {a0} is at or beyond the critical length {ac}"
            ),
            Self::InvalidRange(name) => write!(f, "invalid range: {name}"),
        }
    }
}

impl std::error::Error for FractureError {}

/// Rejects NaN and infinities.
fn finite(value: f64, name: &'static str) -> Result<f64, FractureError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(FractureError::NonFinite(name))
    }
}

/// Rejects NaN, infinities, zero and negative values (inputs and computed results).
fn positive(value: f64, name: &'static str) -> Result<f64, FractureError> {
    let value = finite(value, name)?;
    if value > 0.0 {
        Ok(value)
    } else {
        Err(FractureError::NonPositive(name))
    }
}

/// A through crack described by its half-length `a` and geometry factor `Y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrackGeometry {
    half_length: f64,
    geometry_factor: f64,
}

impl CrackGeometry {
    /// Creates a crack with half-length `half_length` (`a`) and geometry factor `geometry_factor`
    /// (`Y`). Both must be finite and positive.
    pub fn new(half_length: f64, geometry_factor: f64) -> Result<Self, FractureError> {
        Ok(Self {
            half_length: positive(half_length, "half_length")?,
            geometry_factor: positive(geometry_factor, "geometry_factor")?,
        })
    }

    /// Crack half-length `a`.
    pub fn half_length(&self) -> f64 {
        self.half_length
    }

    /// Dimensionless geometry factor `Y`.
    pub fn geometry_factor(&self) -> f64 {
        self.geometry_factor
    }
}

/// Mode-I stress intensity `K = Y·σ·√(πa)` for a tensile far-field `stress > 0`.
pub fn stress_intensity(stress: f64, crack: &CrackGeometry) -> Result<f64, FractureError> {
    let stress = positive(stress, "stress")?;
    let y = positive(crack.geometry_factor, "geometry_factor")?;
    let a = positive(crack.half_length, "half_length")?;
    positive(y * stress * (PI * a).sqrt(), "stress_intensity")
}

/// Griffith critical fracture stress in plane stress, `σ_f = √(2Eγ/(πa))`.
pub fn griffith_critical_stress(
    youngs: f64,
    surface_energy: f64,
    half_length: f64,
) -> Result<f64, FractureError> {
    let e = positive(youngs, "youngs")?;
    let gamma = positive(surface_energy, "surface_energy")?;
    let a = positive(half_length, "half_length")?;
    positive(
        (2.0 * e * gamma / (PI * a)).sqrt(),
        "griffith_critical_stress",
    )
}

/// Critical crack half-length `a_c = (1/π)·(K_IC/(Yσ))²` at which `K` reaches `k_ic`.
pub fn critical_crack_length(k_ic: f64, stress: f64, y: f64) -> Result<f64, FractureError> {
    let k_ic = positive(k_ic, "k_ic")?;
    let stress = positive(stress, "stress")?;
    let y = positive(y, "y")?;
    let ratio = k_ic / (y * stress);
    positive(ratio * ratio / PI, "critical_crack_length")
}

/// Plane-stress energy release rate `G = K²/E`.
pub fn energy_release_rate(k: f64, youngs: f64) -> Result<f64, FractureError> {
    let k = positive(k, "k")?;
    let e = positive(youngs, "youngs")?;
    positive(k * k / e, "energy_release_rate")
}

/// Paris-law fatigue crack growth `da/dN = C·(ΔK)^m`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParisLaw {
    c: f64,
    m: f64,
}

impl ParisLaw {
    /// Creates a Paris law with coefficient `c` and exponent `m`. Both must be finite and
    /// positive.
    pub fn new(c: f64, m: f64) -> Result<Self, FractureError> {
        Ok(Self {
            c: positive(c, "c")?,
            m: positive(m, "m")?,
        })
    }

    /// Paris coefficient `C`.
    pub fn c(&self) -> f64 {
        self.c
    }

    /// Paris exponent `m`.
    pub fn m(&self) -> f64 {
        self.m
    }

    /// Crack growth per cycle, `da/dN = C·ΔK^m`, for a stress-intensity range `delta_k > 0`.
    pub fn growth_rate(&self, delta_k: f64) -> Result<f64, FractureError> {
        let delta_k = positive(delta_k, "delta_k")?;
        positive(self.c * delta_k.powf(self.m), "growth_rate")
    }

    /// Closed-form number of cycles to grow a crack from `a0` to `af` under a constant stress
    /// range `delta_sigma` with geometry factor `y`. Requires `af > a0`.
    pub fn cycles_to_grow(
        &self,
        delta_sigma: f64,
        y: f64,
        a0: f64,
        af: f64,
    ) -> Result<f64, FractureError> {
        let delta_sigma = positive(delta_sigma, "delta_sigma")?;
        let y = positive(y, "y")?;
        let a0 = positive(a0, "a0")?;
        let af = positive(af, "af")?;
        if af <= a0 {
            return Err(FractureError::InvalidRange("af must exceed a0"));
        }
        let c = positive(self.c, "c")?;
        let m = positive(self.m, "m")?;

        // da/dN = C·(YΔσ√π)^m · a^(m/2) = k · a^(m/2).
        let k = positive(
            c * (y * delta_sigma * PI.sqrt()).powf(m),
            "growth_coefficient",
        )?;
        let log_ratio = (af / a0).ln();
        let integral = if (m - 2.0).abs() < LOG_BRANCH_TOLERANCE {
            log_ratio
        } else {
            let p = 1.0 - 0.5 * m;
            a0.powf(p) * (p * log_ratio).exp_m1() / p
        };
        positive(integral / k, "cycles")
    }
}

/// Cycles to failure: grows a crack from `a0` to the critical length at the peak stress
/// `sigma_max` (computed from `k_ic` and `y`) under the stress range `delta_sigma`.
///
/// Returns [`FractureError::AlreadyCritical`] when `a0` is already at or beyond that length.
pub fn cycles_to_failure(
    paris: &ParisLaw,
    delta_sigma: f64,
    sigma_max: f64,
    y: f64,
    a0: f64,
    k_ic: f64,
) -> Result<f64, FractureError> {
    let delta_sigma = positive(delta_sigma, "delta_sigma")?;
    let a0 = positive(a0, "a0")?;
    let ac = critical_crack_length(k_ic, sigma_max, y)?;
    if a0 >= ac {
        return Err(FractureError::AlreadyCritical { a0, ac });
    }
    paris.cycles_to_grow(delta_sigma, y, a0, ac)
}
