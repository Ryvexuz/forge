//! IPC-2221 PCB trace current capacity (ampacity), required width, DC resistance,
//! and voltage drop calculations.

use std::fmt;

/// Copper foil thickness in mils per oz/ft² (`1 oz/ft² = 1.378 mil`).
pub const MIL_PER_OZ: f64 = 1.378;

/// Exact millimeter-to-mil conversion factor (`1 mil = 0.0254 mm`).
const MM_PER_MIL: f64 = 0.0254;

/// IPC-2221 empirical constant `k` for external (outer) copper layers.
const K_EXTERNAL: f64 = 0.048;

/// IPC-2221 empirical constant `k` for internal (inner) copper layers.
const K_INTERNAL: f64 = 0.024;

/// IPC-2221 temperature-rise exponent (`ΔT^0.44`).
const TEMP_RISE_EXP: f64 = 0.44;

/// IPC-2221 cross-sectional area exponent (`A^0.725`).
const AREA_EXP: f64 = 0.725;

/// Minimum temperature rise within IPC-2221 validity range (°C).
const MIN_TEMP_RISE_C: f64 = 10.0;

/// Maximum temperature rise within IPC-2221 validity range (°C).
const MAX_TEMP_RISE_C: f64 = 100.0;

/// Maximum current within IPC-2221 validity range (A).
const MAX_CURRENT_A: f64 = 35.0;

/// Minimum copper weight within IPC-2221 validity range (oz/ft²).
const MIN_THICKNESS_OZ: f64 = 0.5;

/// Maximum copper weight within IPC-2221 validity range (oz/ft²).
const MAX_THICKNESS_OZ: f64 = 3.0;

/// Minimum allowed conductor temperature for DC resistance (°C).
const MIN_TEMP_C: f64 = -55.0;

/// Maximum allowed conductor temperature for DC resistance (°C).
const MAX_TEMP_C: f64 = 200.0;

/// Reference resistivity of annealed copper at 20 °C (Ω·m).
const COPPER_RESISTIVITY_20C_OHM_M: f64 = 1.724e-8;

/// Linear temperature coefficient of resistivity for annealed copper at 20 °C (1/°C).
const COPPER_TEMP_COEFF_PER_C: f64 = 0.00393;

/// Reference temperature for copper resistivity (°C).
const REF_TEMP_C: f64 = 20.0;

/// PCB copper layer position for IPC-2221 ampacity calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Outer layer exposed to ambient air (`k = 0.048`).
    External,
    /// Inner layer embedded in dielectric (`k = 0.024`).
    Internal,
}

impl Layer {
    fn ipc2221_k(self) -> f64 {
        match self {
            Self::External => K_EXTERNAL,
            Self::Internal => K_INTERNAL,
        }
    }
}

/// Geometry of a uniform rectangular PCB copper trace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trace {
    /// Trace width in mils (`0.001 in`).
    pub width_mil: f64,
    /// Copper weight in oz/ft².
    pub thickness_oz: f64,
    /// Trace length in millimeters.
    pub length_mm: f64,
}

/// Errors returned by IPC-2221 ampacity, resistance, and voltage-drop calculations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AmpacityError {
    /// An input or computed intermediate/result value was `NaN` or infinite.
    NonFinite,
    /// A strictly positive parameter was zero or negative.
    NonPositive(&'static str),
    /// A parameter or derived value fell outside the valid domain.
    OutOfValidity {
        /// Name of the out-of-range quantity.
        what: &'static str,
        /// The offending value.
        value: f64,
    },
}

impl fmt::Display for AmpacityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value encountered"),
            Self::NonPositive(what) => write!(f, "{what} must be strictly positive"),
            Self::OutOfValidity { what, value } => {
                write!(f, "{what} value {value} is outside the validity range")
            }
        }
    }
}

impl std::error::Error for AmpacityError {}

fn check_pos_finite(value: f64, what: &'static str) -> Result<(), AmpacityError> {
    if !value.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    if value <= 0.0 {
        return Err(AmpacityError::NonPositive(what));
    }
    Ok(())
}

fn check_thickness_oz(thickness_oz: f64) -> Result<(), AmpacityError> {
    check_pos_finite(thickness_oz, "thickness_oz")?;
    if !(MIN_THICKNESS_OZ..=MAX_THICKNESS_OZ).contains(&thickness_oz) {
        return Err(AmpacityError::OutOfValidity {
            what: "thickness_oz",
            value: thickness_oz,
        });
    }
    Ok(())
}

fn check_temp_rise_c(temp_rise_c: f64) -> Result<(), AmpacityError> {
    check_pos_finite(temp_rise_c, "temp_rise_c")?;
    if !(MIN_TEMP_RISE_C..=MAX_TEMP_RISE_C).contains(&temp_rise_c) {
        return Err(AmpacityError::OutOfValidity {
            what: "temp_rise_c",
            value: temp_rise_c,
        });
    }
    Ok(())
}

fn check_temp_c(temp_c: f64) -> Result<(), AmpacityError> {
    if !temp_c.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    if !(MIN_TEMP_C..=MAX_TEMP_C).contains(&temp_c) {
        return Err(AmpacityError::OutOfValidity {
            what: "temp_c",
            value: temp_c,
        });
    }
    Ok(())
}

/// Converts mils (`0.001 in`) to millimeters using the exact factor `0.0254`.
pub fn mil_to_mm(mil: f64) -> f64 {
    mil * MM_PER_MIL
}

/// Converts millimeters to mils (`0.001 in`) using the exact factor `0.0254`.
pub fn mm_to_mil(mm: f64) -> f64 {
    mm / MM_PER_MIL
}

/// Computes the maximum allowable DC current in amperes per IPC-2221:
/// `I = k * ΔT^0.44 * A^0.725`, with `A = width_mil * (thickness_oz * MIL_PER_OZ)` in mil².
///
/// Enforces finite positive inputs, `thickness_oz` in `[0.5, 3.0]` oz/ft²,
/// `temp_rise_c` in `[10.0, 100.0]` °C, and resulting current `<= 35.0` A.
pub fn max_current(
    layer: Layer,
    width_mil: f64,
    thickness_oz: f64,
    temp_rise_c: f64,
) -> Result<f64, AmpacityError> {
    check_pos_finite(width_mil, "width_mil")?;
    check_thickness_oz(thickness_oz)?;
    check_temp_rise_c(temp_rise_c)?;

    let thickness_mil = thickness_oz * MIL_PER_OZ;
    let area_mil2 = width_mil * thickness_mil;
    if !area_mil2.is_finite() {
        return Err(AmpacityError::NonFinite);
    }

    let current_a = layer.ipc2221_k() * temp_rise_c.powf(TEMP_RISE_EXP) * area_mil2.powf(AREA_EXP);
    if !current_a.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    if current_a > MAX_CURRENT_A {
        return Err(AmpacityError::OutOfValidity {
            what: "current_a",
            value: current_a,
        });
    }
    Ok(current_a)
}

/// Computes the required trace width in mils for `current_a` per IPC-2221.
///
/// Exact algebraic inverse of [`max_current`]. Enforces finite positive inputs,
/// `current_a <= 35.0` A, `thickness_oz` in `[0.5, 3.0]` oz/ft², and
/// `temp_rise_c` in `[10.0, 100.0]` °C.
pub fn required_width_mil(
    layer: Layer,
    current_a: f64,
    thickness_oz: f64,
    temp_rise_c: f64,
) -> Result<f64, AmpacityError> {
    check_pos_finite(current_a, "current_a")?;
    if current_a > MAX_CURRENT_A {
        return Err(AmpacityError::OutOfValidity {
            what: "current_a",
            value: current_a,
        });
    }
    check_thickness_oz(thickness_oz)?;
    check_temp_rise_c(temp_rise_c)?;

    let denom = layer.ipc2221_k() * temp_rise_c.powf(TEMP_RISE_EXP);
    let area_mil2 = (current_a / denom).powf(1.0 / AREA_EXP);
    let width_mil = area_mil2 / (thickness_oz * MIL_PER_OZ);
    if !width_mil.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    Ok(width_mil)
}

/// Computes the DC resistance in ohms of copper trace `t` at temperature `temp_c` (°C).
///
/// Uses annealed copper resistivity `ρ = 1.724e-8 Ω·m` at 20 °C and linear temperature
/// coefficient `α = 0.00393 /°C`. Enforces finite positive trace dimensions,
/// `thickness_oz` in `[0.5, 3.0]` oz/ft², and `temp_c` in `[-55.0, 200.0]` °C.
pub fn dc_resistance_ohm(t: &Trace, temp_c: f64) -> Result<f64, AmpacityError> {
    check_pos_finite(t.width_mil, "width_mil")?;
    check_thickness_oz(t.thickness_oz)?;
    check_pos_finite(t.length_mm, "length_mm")?;
    check_temp_c(temp_c)?;

    let length_m = t.length_mm * 1e-3;
    let width_m = mil_to_mm(t.width_mil) * 1e-3;
    let thickness_m = mil_to_mm(t.thickness_oz * MIL_PER_OZ) * 1e-3;
    let area_m2 = width_m * thickness_m;
    if !area_m2.is_finite() || area_m2 <= 0.0 {
        return Err(AmpacityError::NonFinite);
    }

    let resistivity =
        COPPER_RESISTIVITY_20C_OHM_M * (1.0 + COPPER_TEMP_COEFF_PER_C * (temp_c - REF_TEMP_C));
    let resistance = resistivity * (length_m / area_m2);
    if !resistance.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    Ok(resistance)
}

/// Computes the DC voltage drop `V = I * R` in volts across copper trace `t`
/// carrying `current_a` amperes at temperature `temp_c` (°C).
///
/// Enforces finite positive `current_a` and all [`dc_resistance_ohm`] constraints.
pub fn voltage_drop(t: &Trace, current_a: f64, temp_c: f64) -> Result<f64, AmpacityError> {
    check_pos_finite(current_a, "current_a")?;
    let resistance_ohm = dc_resistance_ohm(t, temp_c)?;
    let drop_v = current_a * resistance_ohm;
    if !drop_v.is_finite() {
        return Err(AmpacityError::NonFinite);
    }
    Ok(drop_v)
}
