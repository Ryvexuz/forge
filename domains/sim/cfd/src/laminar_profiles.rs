//! Analytic fully developed laminar flow profiles.
//!
//! - [`ChannelFlow`]: plane Couette-Poiseuille flow between parallel walls at
//!   `y = -h` (fixed) and `y = +h` (moving in `+x` at `wall_speed`), driven by a
//!   constant streamwise pressure gradient `dpdx`.
//! - [`PipeFlow`]: Hagen-Poiseuille flow in a circular pipe of radius `R`.
//!
//! All quantities use SI units: lengths in m, dynamic viscosity in Pa·s,
//! pressure gradient in Pa/m, velocities in m/s and densities in kg/m³.
//! A negative `dpdx` drives flow in `+x`.
//!
//! Shear stresses are reported as `μ ∂u/∂n` evaluated at the wall, where `n`
//! is the coordinate (`y` for the channel, `r` for the pipe), so their sign
//! follows the local velocity slope.
//!
//! Constructors validate every input and every derived quantity, so a
//! successfully built flow only ever yields finite values. Nothing here panics.

use std::f64::consts::PI;
use std::fmt;

/// Relative tolerance on `|y| <= h` accepted by [`ChannelFlow::velocity`].
const CHANNEL_DOMAIN_TOL: f64 = 1e-12;

/// Error returned when building or evaluating a laminar profile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LaminarError {
    /// The named input or derived quantity is `NaN` or infinite.
    NonFinite(&'static str),
    /// The named quantity must be strictly positive.
    NonPositive(&'static str),
    /// The coordinate lies outside the flow domain.
    OutsideDomain {
        /// The offending coordinate.
        coord: f64,
    },
}

impl fmt::Display for LaminarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(name) => write!(f, "`{name}` must be finite"),
            Self::NonPositive(name) => write!(f, "`{name}` must be strictly positive"),
            Self::OutsideDomain { coord } => {
                write!(f, "coordinate {coord} lies outside the flow domain")
            }
        }
    }
}

impl std::error::Error for LaminarError {}

fn finite(value: f64, name: &'static str) -> Result<f64, LaminarError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(LaminarError::NonFinite(name))
    }
}

/// Exact power of two `2^k` for `k` in the normal exponent range.
fn pow2(k: i32) -> f64 {
    debug_assert!((-1022..=1023).contains(&k));
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// Splits a finite `x` into `(m, e)` with `x = m · 2^e` and `|m|` in `[1, 2)`.
/// Zero and non-finite values are returned unchanged with `e = 0`.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (x, adjust) = if x.abs() < f64::MIN_POSITIVE {
        (x * pow2(54), -54)
    } else {
        (x, 0)
    };
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mantissa = f64::from_bits((bits & !(0x7ff_u64 << 52)) | (1023_u64 << 52));
    (mantissa, exp + adjust)
}

/// Returns `m · 2^e`, rounding only in the final step.
fn ldexp(mut m: f64, mut e: i32) -> f64 {
    while e > 1000 {
        m *= pow2(1000);
        e -= 1000;
        if !m.is_finite() {
            return m;
        }
    }
    while e < -1000 {
        m *= pow2(-1000);
        e += 1000;
        if m == 0.0 {
            return m;
        }
    }
    m * pow2(e)
}

/// `Π numerators / Π denominators` evaluated without intermediate overflow or
/// underflow: mantissas and binary exponents are accumulated separately, so
/// the result is infinite or zero only when the true value is out of range.
fn scaled_product(numerators: &[f64], denominators: &[f64]) -> f64 {
    let mut m = 1.0_f64;
    let mut e = 0_i32;
    for &x in numerators {
        let (xm, xe) = frexp(x);
        let (nm, ne) = frexp(m * xm);
        m = nm;
        e = e.saturating_add(xe).saturating_add(ne);
    }
    for &x in denominators {
        let (xm, xe) = frexp(x);
        let (nm, ne) = frexp(m / xm);
        m = nm;
        e = e.saturating_sub(xe).saturating_add(ne);
    }
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    ldexp(m, e)
}

fn positive(value: f64, name: &'static str) -> Result<f64, LaminarError> {
    let value = finite(value, name)?;
    if value > 0.0 {
        Ok(value)
    } else {
        Err(LaminarError::NonPositive(name))
    }
}

/// Plane Couette-Poiseuille channel flow between walls at `y = ±h`.
///
/// The lower wall (`y = -h`) is fixed and the upper wall (`y = +h`) moves at
/// `wall_speed`. The velocity profile is
/// `u(y) = -(dpdx / (2μ)) (h² - y²) + U (y + h) / (2h)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelFlow {
    half_height: f64,
    viscosity: f64,
    dpdx: f64,
    wall_speed: f64,
}

impl ChannelFlow {
    /// Builds a channel flow.
    ///
    /// `half_height` and `viscosity` must be finite and positive; `dpdx` and
    /// `wall_speed` must be finite and may take any sign (including zero).
    /// Combinations whose derived quantities overflow are rejected with
    /// [`LaminarError::NonFinite`].
    pub fn new(
        half_height: f64,
        viscosity: f64,
        dpdx: f64,
        wall_speed: f64,
    ) -> Result<Self, LaminarError> {
        let half_height = positive(half_height, "half_height")?;
        let viscosity = positive(viscosity, "viscosity")?;
        let dpdx = finite(dpdx, "dpdx")?;
        let wall_speed = finite(wall_speed, "wall_speed")?;
        let flow = Self {
            half_height,
            viscosity,
            dpdx,
            wall_speed,
        };
        // Bound on |u| over the domain: |dpdx| h² / (2μ) + |U|.
        let poiseuille_peak = finite(flow.poiseuille_centreline(), "velocity scale")?;
        finite(poiseuille_peak.abs() + wall_speed.abs(), "velocity scale")?;
        finite(flow.flow_rate_per_width(), "flow_rate_per_width")?;
        finite(flow.mean_velocity(), "mean_velocity")?;
        finite(flow.wall_shear_lower(), "wall_shear_lower")?;
        finite(flow.wall_shear_upper(), "wall_shear_upper")?;
        Ok(flow)
    }

    /// Half the wall separation `h` (m).
    pub fn half_height(&self) -> f64 {
        self.half_height
    }

    /// Dynamic viscosity `μ` (Pa·s).
    pub fn viscosity(&self) -> f64 {
        self.viscosity
    }

    /// Streamwise pressure gradient `dp/dx` (Pa/m).
    pub fn dpdx(&self) -> f64 {
        self.dpdx
    }

    /// Upper wall speed `U` (m/s).
    pub fn wall_speed(&self) -> f64 {
        self.wall_speed
    }

    /// Pressure-driven centreline velocity `-dpdx h² / (2μ)` (m/s).
    fn poiseuille_centreline(&self) -> f64 {
        let h = self.half_height;
        scaled_product(&[-0.5, self.dpdx, h, h], &[self.viscosity])
    }

    /// Viscous Couette wall-shear contribution `μ U / (2h)` (Pa).
    fn couette_shear(&self) -> f64 {
        scaled_product(&[0.5, self.viscosity, self.wall_speed], &[self.half_height])
    }

    /// Streamwise velocity at `y`, valid for `|y| <= h (1 + 1e-12)`.
    ///
    /// Coordinates within the tolerance band beyond a wall are evaluated at
    /// the wall itself, so no-slip holds exactly there.
    pub fn velocity(&self, y: f64) -> Result<f64, LaminarError> {
        let y = finite(y, "y")?;
        // Work in the dimensionless coordinate `eta = y / h` so no step can
        // overflow: every factor below is bounded by the validated scales.
        let eta = y / self.half_height;
        if eta.abs() > 1.0 + CHANNEL_DOMAIN_TOL {
            return Err(LaminarError::OutsideDomain { coord: y });
        }
        let eta = eta.clamp(-1.0, 1.0);
        let poiseuille = self.poiseuille_centreline() * ((1.0 - eta) * (1.0 + eta));
        let couette = self.wall_speed * (0.5 * (1.0 + eta));
        Ok(poiseuille + couette)
    }

    /// Volumetric flow rate per unit span, `Q = -2 dpdx h³ / (3μ) + U h` (m²/s).
    pub fn flow_rate_per_width(&self) -> f64 {
        scaled_product(&[2.0, self.half_height, self.mean_velocity()], &[])
    }

    /// Bulk mean velocity `Q / (2h)` (m/s).
    pub fn mean_velocity(&self) -> f64 {
        self.poiseuille_centreline() * (2.0 / 3.0) + 0.5 * self.wall_speed
    }

    /// Shear stress `μ du/dy` at the lower wall `y = -h` (Pa).
    pub fn wall_shear_lower(&self) -> f64 {
        -(self.dpdx * self.half_height) + self.couette_shear()
    }

    /// Shear stress `μ du/dy` at the upper wall `y = +h` (Pa).
    pub fn wall_shear_upper(&self) -> f64 {
        self.dpdx * self.half_height + self.couette_shear()
    }

    /// Location of the velocity extremum (zero shear, `du/dy = 0`).
    ///
    /// This is the velocity maximum for `dpdx < 0` and the extremum of the
    /// reversed (most negative) velocity for `dpdx > 0`. Returns `None` when
    /// `dpdx == 0` (the profile is linear or zero and has no stationary
    /// point) or when the stationary point lies outside `[-h, h]`.
    pub fn max_velocity_location(&self) -> Option<f64> {
        if self.dpdx == 0.0 {
            return None;
        }
        let h = self.half_height;
        let y = scaled_product(&[-0.5, self.viscosity, self.wall_speed], &[h, self.dpdx]);
        (y.is_finite() && y.abs() <= h).then_some(y)
    }
}

/// Hagen-Poiseuille flow in a circular pipe of radius `R`.
///
/// The velocity profile is `u(r) = -(dpdx / (4μ)) (R² - r²)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipeFlow {
    radius: f64,
    viscosity: f64,
    dpdx: f64,
}

impl PipeFlow {
    /// Builds a pipe flow.
    ///
    /// `radius` and `viscosity` must be finite and positive; `dpdx` must be
    /// finite and may take any sign (including zero). Combinations whose
    /// derived quantities overflow are rejected with
    /// [`LaminarError::NonFinite`].
    pub fn new(radius: f64, viscosity: f64, dpdx: f64) -> Result<Self, LaminarError> {
        let radius = positive(radius, "radius")?;
        let viscosity = positive(viscosity, "viscosity")?;
        let dpdx = finite(dpdx, "dpdx")?;
        let flow = Self {
            radius,
            viscosity,
            dpdx,
        };
        finite(flow.centreline_velocity(), "centreline_velocity")?;
        finite(flow.flow_rate(), "flow_rate")?;
        finite(flow.mean_velocity(), "mean_velocity")?;
        finite(flow.wall_shear(), "wall_shear")?;
        Ok(flow)
    }

    /// Pipe radius `R` (m).
    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// Dynamic viscosity `μ` (Pa·s).
    pub fn viscosity(&self) -> f64 {
        self.viscosity
    }

    /// Streamwise pressure gradient `dp/dx` (Pa/m).
    pub fn dpdx(&self) -> f64 {
        self.dpdx
    }

    /// Axial velocity at radius `r`, valid for `0 <= r <= R`.
    pub fn velocity(&self, r: f64) -> Result<f64, LaminarError> {
        let r = finite(r, "r")?;
        if !(0.0..=self.radius).contains(&r) {
            return Err(LaminarError::OutsideDomain { coord: r });
        }
        // Dimensionless radius keeps every factor bounded by the validated
        // centreline velocity.
        let eta = (r / self.radius).min(1.0);
        Ok(self.centreline_velocity() * ((1.0 - eta) * (1.0 + eta)))
    }

    /// Centreline (maximum-magnitude) velocity `-dpdx R² / (4μ)` (m/s).
    pub fn centreline_velocity(&self) -> f64 {
        let r = self.radius;
        scaled_product(&[-0.25, self.dpdx, r, r], &[self.viscosity])
    }

    /// Volumetric flow rate `Q = -π R⁴ dpdx / (8μ)` (m³/s).
    pub fn flow_rate(&self) -> f64 {
        let r = self.radius;
        scaled_product(&[-PI / 8.0, self.dpdx, r, r, r, r], &[self.viscosity])
    }

    /// Bulk mean velocity `Q / (π R²)`, half the centreline velocity (m/s).
    pub fn mean_velocity(&self) -> f64 {
        let r = self.radius;
        scaled_product(&[-0.125, self.dpdx, r, r], &[self.viscosity])
    }

    /// Shear stress `μ du/dr` at the wall `r = R`, equal to `dpdx R / 2` (Pa).
    pub fn wall_shear(&self) -> f64 {
        scaled_product(&[0.5, self.dpdx, self.radius], &[])
    }

    /// Reynolds number `ρ |V̄| D / μ` based on diameter and mean speed.
    pub fn reynolds(&self, density: f64) -> Result<f64, LaminarError> {
        let density = positive(density, "density")?;
        let re = scaled_product(
            &[2.0, density, self.mean_velocity().abs(), self.radius],
            &[self.viscosity],
        );
        finite(re, "reynolds")
    }

    /// Darcy friction factor `8 |τ_w| / (ρ V̄²)`, equal to `64 / Re`.
    ///
    /// Returns [`LaminarError::NonPositive`] when there is no flow (`dpdx == 0`
    /// or a mean speed that underflows to zero), since the factor is then
    /// undefined.
    pub fn darcy_friction(&self, density: f64) -> Result<f64, LaminarError> {
        let density = positive(density, "density")?;
        let mean = self.mean_velocity().abs();
        if mean == 0.0 {
            return Err(LaminarError::NonPositive("mean speed"));
        }
        let friction = scaled_product(&[8.0, self.wall_shear().abs()], &[density, mean, mean]);
        finite(friction, "darcy_friction")
    }
}
