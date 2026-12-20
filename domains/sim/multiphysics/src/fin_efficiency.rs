//! Closed-form heat transfer, efficiency, effectiveness, and temperature
//! profiles for uniform cross-section straight and pin fins.
//!
//! All quantities are in SI units:
//! - Thermal conductivity `conductivity` ($k$): W/(m·K)
//! - Convective heat transfer coefficient `h`: W/(m²·K)
//! - Fin length `length` ($L$) and axial position `x`: m
//! - Cross-sectional area `area` ($A_c$): m²
//! - Cross-sectional perimeter `perimeter` ($P$): m
//! - Base excess temperature `theta_base` ($\theta_b = T_b - T_\infty$): K
//! - Heat transfer rate `q`: W
//!
//! For large $mL$ ($mL > 20$), the asymptotic form $\tanh(mL) = 1$ and
//! overflow-free negative-exponential formulations are used so that
//! $\cosh(mL)$ and $\sinh(mL)$ never overflow.

use std::f64::consts::{FRAC_PI_4, PI};
use std::fmt;

/// Threshold of `m * L` above which `tanh(m * L)` is equal to `1.0` in `f64`
/// (since `1.0 - tanh(20.0) < 1e-17 < f64::EPSILON`), avoiding hyperbolic
/// overflow for arbitrarily long fins.
const LARGE_ML_THRESHOLD: f64 = 20.0;

/// Uniform cross-section extended surface (fin) in SI units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fin {
    /// Thermal conductivity $k$ in W/(m·K).
    pub conductivity: f64,
    /// Convective heat transfer coefficient $h$ in W/(m²·K).
    pub h: f64,
    /// Fin length $L$ in m.
    pub length: f64,
    /// Cross-sectional area $A_c$ in m².
    pub area: f64,
    /// Cross-sectional perimeter $P$ in m.
    pub perimeter: f64,
}

/// Boundary condition at the fin tip ($x = L$).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TipCondition {
    /// Insulated (adiabatic) tip: $\left.\frac{d\theta}{dx}\right|_{x=L} = 0$.
    Adiabatic,
    /// Convective tip: $-k \left.\frac{d\theta}{dx}\right|_{x=L} = h\,\theta(L)$.
    Convective,
    /// Infinitely long fin approximation: $\theta(x) \to 0$ as $x \to \infty$.
    Infinite,
}

/// Validation and numerical errors for fin heat transfer calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinError {
    /// An input or intermediate result was `NaN` or infinite.
    NonFinite,
    /// A strictly positive physical parameter was zero or negative.
    NonPositive(&'static str),
    /// Axial coordinate `x` was outside `[0, length]`.
    XOutOfRange,
}

impl fmt::Display for FinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite input or result"),
            Self::NonPositive(field) => write!(f, "field '{field}' must be strictly positive"),
            Self::XOutOfRange => write!(f, "axial coordinate x must lie in [0, length]"),
        }
    }
}

impl std::error::Error for FinError {}

fn validate_positive(value: f64, field: &'static str) -> Result<(), FinError> {
    if !value.is_finite() {
        return Err(FinError::NonFinite);
    }
    if value <= 0.0 {
        return Err(FinError::NonPositive(field));
    }
    Ok(())
}

fn validate_fin(f: &Fin) -> Result<(), FinError> {
    validate_positive(f.conductivity, "conductivity")?;
    validate_positive(f.h, "h")?;
    validate_positive(f.length, "length")?;
    validate_positive(f.area, "area")?;
    validate_positive(f.perimeter, "perimeter")?;
    Ok(())
}

impl Fin {
    /// Construct a straight fin of uniform rectangular cross-section with
    /// thickness `thickness` and width `width` ($A_c = t w$, $P = 2(t + w)$).
    pub fn rectangular(
        k: f64,
        h: f64,
        length: f64,
        thickness: f64,
        width: f64,
    ) -> Result<Fin, FinError> {
        validate_positive(k, "conductivity")?;
        validate_positive(h, "h")?;
        validate_positive(length, "length")?;
        validate_positive(thickness, "thickness")?;
        validate_positive(width, "width")?;

        let area = thickness * width;
        let perimeter = 2.0 * (thickness + width);
        let fin = Fin {
            conductivity: k,
            h,
            length,
            area,
            perimeter,
        };
        validate_fin(&fin)?;
        Ok(fin)
    }

    /// Construct a circular pin fin of diameter `diameter`
    /// ($A_c = \frac{\pi}{4} D^2$, $P = \pi D$).
    pub fn pin(k: f64, h: f64, length: f64, diameter: f64) -> Result<Fin, FinError> {
        validate_positive(k, "conductivity")?;
        validate_positive(h, "h")?;
        validate_positive(length, "length")?;
        validate_positive(diameter, "diameter")?;

        let area = FRAC_PI_4 * diameter * diameter;
        let perimeter = PI * diameter;
        let fin = Fin {
            conductivity: k,
            h,
            length,
            area,
            perimeter,
        };
        validate_fin(&fin)?;
        Ok(fin)
    }
}

/// Fin parameter $m = \sqrt{\frac{h P}{k A_c}}$ in $\text{m}^{-1}$.
pub fn m(f: &Fin) -> f64 {
    ((f.h / f.conductivity) * (f.perimeter / f.area)).sqrt()
}

/// Dimensionless tip-convection ratio $\beta = \frac{h}{m k} = \sqrt{\frac{h A_c}{k P}}$.
fn tip_biot_ratio(f: &Fin) -> f64 {
    ((f.h / f.conductivity) * (f.area / f.perimeter)).sqrt()
}

/// Dimensionless heat-transfer factor multiplying $M \theta_b = \sqrt{h P k A_c}\,\theta_b$.
fn heat_rate_factor(ml: f64, beta: f64, tip: TipCondition) -> f64 {
    match tip {
        TipCondition::Infinite => 1.0,
        TipCondition::Adiabatic => {
            if ml > LARGE_ML_THRESHOLD {
                1.0
            } else {
                ml.tanh()
            }
        }
        TipCondition::Convective => {
            if ml > LARGE_ML_THRESHOLD {
                1.0
            } else {
                let t = ml.tanh();
                (t + beta) / (1.0 + beta * t)
            }
        }
    }
}

/// Validate `f` and compute `(m, mL, beta)`, ensuring all are finite and positive.
fn fin_parameters(f: &Fin) -> Result<(f64, f64, f64), FinError> {
    validate_fin(f)?;
    let m_val = m(f);
    let ml = m_val * f.length;
    let beta = tip_biot_ratio(f);
    if !m_val.is_finite() || !ml.is_finite() || !beta.is_finite() {
        return Err(FinError::NonFinite);
    }
    Ok((m_val, ml, beta))
}

/// Steady-state fin heat transfer rate $q$ in W for a base excess temperature
/// `theta_base` ($\theta_b = T_b - T_\infty$).
///
/// - [`TipCondition::Adiabatic`]: $\sqrt{h P k A_c}\,\theta_b\,\tanh(mL)$
/// - [`TipCondition::Convective`]:
///   $\sqrt{h P k A_c}\,\theta_b\,\frac{\sinh(mL) + (h/mk)\cosh(mL)}{\cosh(mL) + (h/mk)\sinh(mL)}$
/// - [`TipCondition::Infinite`]: $\sqrt{h P k A_c}\,\theta_b$
pub fn heat_rate(f: &Fin, tip: TipCondition, theta_base: f64) -> Result<f64, FinError> {
    if !theta_base.is_finite() {
        return Err(FinError::NonFinite);
    }
    let (_, ml, beta) = fin_parameters(f)?;
    let big_m = (f.h * f.perimeter).sqrt() * (f.conductivity * f.area).sqrt();
    let factor = heat_rate_factor(ml, beta, tip);
    let q = big_m * theta_base * factor;
    if !q.is_finite() {
        return Err(FinError::NonFinite);
    }
    Ok(q)
}

/// Fin efficiency $\eta = \frac{q}{h A_{\text{fin}} \theta_b}$, where
/// $A_{\text{fin}} = P L$ for adiabatic and infinite tips and
/// $A_{\text{fin}} = P L + A_c$ for a convective tip.
pub fn efficiency(f: &Fin, tip: TipCondition) -> Result<f64, FinError> {
    let (_, ml, beta) = fin_parameters(f)?;
    let eta = match tip {
        TipCondition::Adiabatic => {
            if ml > LARGE_ML_THRESHOLD {
                1.0 / ml
            } else if ml == 0.0 {
                1.0
            } else {
                ml.tanh() / ml
            }
        }
        TipCondition::Convective => {
            if ml > LARGE_ML_THRESHOLD {
                1.0 / (ml + beta)
            } else {
                let t = ml.tanh();
                (t + beta) / ((ml + beta) * (1.0 + beta * t))
            }
        }
        TipCondition::Infinite => 1.0 / ml,
    };
    if !eta.is_finite() {
        return Err(FinError::NonFinite);
    }
    Ok(eta)
}

/// Fin effectiveness $\varepsilon = \frac{q}{h A_c \theta_b}$.
pub fn effectiveness(f: &Fin, tip: TipCondition) -> Result<f64, FinError> {
    let (_, ml, beta) = fin_parameters(f)?;
    let factor = heat_rate_factor(ml, beta, tip);
    let eps = factor / beta;
    if !eps.is_finite() {
        return Err(FinError::NonFinite);
    }
    Ok(eps)
}

/// Excess temperature $\theta(x) = T(x) - T_\infty$ along the fin for
/// $x \in [0, L]$.
pub fn temperature_profile(
    f: &Fin,
    tip: TipCondition,
    theta_base: f64,
    x: f64,
) -> Result<f64, FinError> {
    if !theta_base.is_finite() || !x.is_finite() {
        return Err(FinError::NonFinite);
    }
    let (m_val, ml, beta) = fin_parameters(f)?;
    if x < 0.0 || x > f.length {
        return Err(FinError::XOutOfRange);
    }

    let ratio = match tip {
        TipCondition::Infinite => (-m_val * x).exp(),
        TipCondition::Adiabatic => {
            let u_x = m_val * (f.length - x);
            (-m_val * x).exp() * (1.0 + (-2.0 * u_x).exp()) / (1.0 + (-2.0 * ml).exp())
        }
        TipCondition::Convective => {
            let u_x = m_val * (f.length - x);
            let num = (1.0 + (-2.0 * u_x).exp()) + beta * (-(-2.0 * u_x).exp_m1());
            let den = (1.0 + (-2.0 * ml).exp()) + beta * (-(-2.0 * ml).exp_m1());
            (-m_val * x).exp() * (num / den)
        }
    };

    let theta = theta_base * ratio;
    if !theta.is_finite() {
        return Err(FinError::NonFinite);
    }
    Ok(theta)
}
