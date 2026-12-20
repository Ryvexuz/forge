//! ISO metric bolt torque-preload, tensile stress area, and proof-load
//! utilization calculations.
//!
//! Implements the ISO 898-1 tensile stress area formula, the simplified
//! torque-preload relation (`T = K * F * d`), and proof-load / yield strength
//! lookups for metric property classes 8.8, 10.9, and 12.9.
//!
//! # Units
//!
//! - Nominal diameter `d` and thread pitch `P`: millimetres (`mm`).
//! - Tensile stress area `A_s`: square millimetres (`mm²`).
//! - Strength values: megapascals (`MPa` = `N/mm²`).
//! - Torque `T`: newton-metres (`N·m`).
//! - Axial preload / proof load `F`: newtons (`N`).
//! - Nut factor `K` and utilization `u`: dimensionless.
//!
//! # ISO 898-1 property class note
//!
//! Proof stress values (`S_p`) follow ISO 898-1 Table 3:
//! - Class 8.8: `580 MPa` for `d <= 16 mm`, `600 MPa` for `d > 16 mm`.
//! - Class 10.9: `830 MPa`.
//! - Class 12.9: `970 MPa`.
//!
//! Yield stress values (`R_eL` / `R_p0.2`) follow ISO 898-1 Table 3:
//! - Class 8.8: `640 MPa` for `d <= 16 mm`, `660 MPa` for `d > 16 mm`.
//! - Class 10.9: `940 MPa`.
//! - Class 12.9: `1100 MPa`.
//!
//! All functions use pure `f64` arithmetic, are deterministic across platforms,
//! and fail closed on invalid input.

use std::f64::consts::PI;
use std::fmt;

/// ISO metric tensile stress area pitch coefficient (`d - 0.9382 * P`).
const ISO_PITCH_STRESS_COEFF: f64 = 0.9382;

/// Diameter threshold (mm) where ISO 898-1 property class 8.8 steps up.
const CLASS_8_8_SPLIT_D_MM: f64 = 16.0;

/// Minimum physically valid nut factor `K`.
const MIN_NUT_FACTOR: f64 = 0.05;

/// Maximum physically valid nut factor `K`.
const MAX_NUT_FACTOR: f64 = 0.5;

/// Millimetres to metres conversion factor.
const MM_TO_M: f64 = 1e-3;

/// ISO metric thread specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricThread {
    /// Nominal (major) thread diameter in millimetres (`mm`).
    pub nominal_d_mm: f64,
    /// Thread pitch in millimetres (`mm`).
    pub pitch_mm: f64,
}

/// ISO 898-1 steel fastener property class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PropertyClass {
    /// Property class 8.8.
    C8_8,
    /// Property class 10.9.
    C10_9,
    /// Property class 12.9.
    C12_9,
}

impl PropertyClass {
    /// Returns the ISO 898-1 nominal proof load stress (`S_p`) in MPa (`N/mm²`).
    ///
    /// For class 8.8, returns `580 MPa` when `nominal_d_mm <= 16.0` and
    /// `600 MPa` when `nominal_d_mm > 16.0`.
    pub fn proof_strength_mpa(self, nominal_d_mm: f64) -> f64 {
        match self {
            Self::C8_8 => {
                if nominal_d_mm <= CLASS_8_8_SPLIT_D_MM {
                    580.0
                } else {
                    600.0
                }
            }
            Self::C10_9 => 830.0,
            Self::C12_9 => 970.0,
        }
    }

    /// Returns the ISO 898-1 minimum yield strength (`R_eL` / `R_p0.2`) in MPa (`N/mm²`).
    ///
    /// For class 8.8, returns `640 MPa` when `nominal_d_mm <= 16.0` and
    /// `660 MPa` when `nominal_d_mm > 16.0`.
    pub fn yield_strength_mpa(self, nominal_d_mm: f64) -> f64 {
        match self {
            Self::C8_8 => {
                if nominal_d_mm <= CLASS_8_8_SPLIT_D_MM {
                    640.0
                } else {
                    660.0
                }
            }
            Self::C10_9 => 940.0,
            Self::C12_9 => 1100.0,
        }
    }
}

/// Errors returned by bolt preload validation and calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreloadError {
    /// An input or derived numeric value is `NaN` or infinite.
    NonFinite,
    /// A strictly positive input value is zero or negative.
    NonPositive(&'static str),
    /// Thread pitch satisfies `pitch_mm >= nominal_d_mm / 2.0`.
    PitchTooLarge,
    /// Nut factor `K` is outside the closed interval `[0.05, 0.5]`.
    NutFactorOutOfRange,
    /// Proof-load utilization factor is outside the half-open interval `(0.0, 1.0]`.
    UtilizationOutOfRange,
}

impl fmt::Display for PreloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite numeric value in bolt preload calculation"),
            Self::NonPositive(field) => write!(f, "`{field}` must be strictly positive"),
            Self::PitchTooLarge => write!(f, "thread pitch must be strictly less than d / 2"),
            Self::NutFactorOutOfRange => {
                write!(
                    f,
                    "nut factor `k` must be within [{MIN_NUT_FACTOR}, {MAX_NUT_FACTOR}]"
                )
            }
            Self::UtilizationOutOfRange => {
                write!(f, "utilization must be within (0.0, 1.0]")
            }
        }
    }
}

impl std::error::Error for PreloadError {}

fn validate_thread(t: &MetricThread) -> Result<(), PreloadError> {
    if !t.nominal_d_mm.is_finite() || !t.pitch_mm.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if t.nominal_d_mm <= 0.0 {
        return Err(PreloadError::NonPositive("nominal_d_mm"));
    }
    if t.pitch_mm <= 0.0 {
        return Err(PreloadError::NonPositive("pitch_mm"));
    }
    if t.pitch_mm >= t.nominal_d_mm * 0.5 {
        return Err(PreloadError::PitchTooLarge);
    }
    Ok(())
}

fn validate_nut_factor(k: f64) -> Result<(), PreloadError> {
    if !k.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if k <= 0.0 {
        return Err(PreloadError::NonPositive("k"));
    }
    if !(MIN_NUT_FACTOR..=MAX_NUT_FACTOR).contains(&k) {
        return Err(PreloadError::NutFactorOutOfRange);
    }
    Ok(())
}

/// Computes the ISO metric tensile stress area `A_s` in square millimetres (`mm²`).
///
/// Uses `A_s = (π / 4) * (d - 0.9382 * P)²`.
///
/// # Errors
///
/// Returns [`PreloadError::NonFinite`] if either thread dimension or the derived
/// area is non-finite, [`PreloadError::NonPositive`] if `nominal_d_mm <= 0.0`
/// or `pitch_mm <= 0.0` (or if the derived area underflows to zero), or
/// [`PreloadError::PitchTooLarge`] if `pitch_mm >= nominal_d_mm / 2.0`.
pub fn tensile_stress_area_mm2(t: &MetricThread) -> Result<f64, PreloadError> {
    validate_thread(t)?;
    let d_eff = t.nominal_d_mm - ISO_PITCH_STRESS_COEFF * t.pitch_mm;
    if !d_eff.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if d_eff <= 0.0 {
        return Err(PreloadError::PitchTooLarge);
    }
    let area = 0.25 * PI * d_eff * d_eff;
    if !area.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if area <= 0.0 {
        return Err(PreloadError::NonPositive("tensile_stress_area_mm2"));
    }
    Ok(area)
}

/// Computes bolt axial preload in newtons (`N`) from tightening torque (`N·m`).
///
/// Uses `F = T / (K * d)` with `d` converted from millimetres to metres.
///
/// # Errors
///
/// Returns [`PreloadError::NonFinite`] on non-finite input or overflow,
/// [`PreloadError::NonPositive`] if `torque_nm`, `d_mm`, or `k` is `<= 0.0`,
/// or [`PreloadError::NutFactorOutOfRange`] if `k` is outside `[0.05, 0.5]`.
pub fn preload_from_torque(torque_nm: f64, d_mm: f64, k: f64) -> Result<f64, PreloadError> {
    if !torque_nm.is_finite() || !d_mm.is_finite() || !k.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if torque_nm <= 0.0 {
        return Err(PreloadError::NonPositive("torque_nm"));
    }
    if d_mm <= 0.0 {
        return Err(PreloadError::NonPositive("d_mm"));
    }
    validate_nut_factor(k)?;

    let denom = k * (d_mm * MM_TO_M);
    let force_n = torque_nm / denom;
    if !force_n.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    Ok(force_n)
}

/// Computes tightening torque in newton-metres (`N·m`) for a target preload (`N`).
///
/// Uses `T = K * F * d` with `d` converted from millimetres to metres.
///
/// # Errors
///
/// Returns [`PreloadError::NonFinite`] on non-finite input or overflow,
/// [`PreloadError::NonPositive`] if `force_n`, `d_mm`, or `k` is `<= 0.0`,
/// or [`PreloadError::NutFactorOutOfRange`] if `k` is outside `[0.05, 0.5]`.
pub fn torque_from_preload(force_n: f64, d_mm: f64, k: f64) -> Result<f64, PreloadError> {
    if !force_n.is_finite() || !d_mm.is_finite() || !k.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if force_n <= 0.0 {
        return Err(PreloadError::NonPositive("force_n"));
    }
    if d_mm <= 0.0 {
        return Err(PreloadError::NonPositive("d_mm"));
    }
    validate_nut_factor(k)?;

    let torque_nm = k * force_n * (d_mm * MM_TO_M);
    if !torque_nm.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    Ok(torque_nm)
}

/// Computes the ISO 898-1 proof load in newtons (`N`) for a thread and property class.
///
/// Calculated as `tensile_stress_area_mm2(t) * class.proof_strength_mpa(t.nominal_d_mm)`.
///
/// # Errors
///
/// Propagates thread validation errors from [`tensile_stress_area_mm2`], or
/// returns [`PreloadError::NonFinite`] if the resulting proof load overflows.
pub fn proof_load_n(t: &MetricThread, class: PropertyClass) -> Result<f64, PreloadError> {
    let area_mm2 = tensile_stress_area_mm2(t)?;
    let proof_n = area_mm2 * class.proof_strength_mpa(t.nominal_d_mm);
    if !proof_n.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    Ok(proof_n)
}

/// Computes the recommended axial preload in newtons (`N`) at a given proof-load utilization.
///
/// Utilization must lie in `(0.0, 1.0]` (typically `0.75` for reusable joints).
///
/// # Errors
///
/// Returns [`PreloadError::NonFinite`] if `utilization` or a derived value is
/// non-finite, [`PreloadError::UtilizationOutOfRange`] if `utilization` is not
/// in `(0.0, 1.0]`, or propagates errors from [`proof_load_n`].
pub fn recommended_preload_n(
    t: &MetricThread,
    class: PropertyClass,
    utilization: f64,
) -> Result<f64, PreloadError> {
    if !utilization.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    let proof_n = proof_load_n(t, class)?;
    if !(utilization > 0.0 && utilization <= 1.0) {
        return Err(PreloadError::UtilizationOutOfRange);
    }
    let preload_n = proof_n * utilization;
    if !preload_n.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    Ok(preload_n)
}

/// Computes proof-load utilization (`force_n / proof_load_n(t, class)`).
///
/// Values above `1.0` are permitted to allow callers to detect over-tightened bolts.
///
/// # Errors
///
/// Returns [`PreloadError::NonFinite`] if `force_n` or the derived ratio is
/// non-finite, [`PreloadError::NonPositive`] if `force_n <= 0.0`, or
/// propagates errors from [`proof_load_n`].
pub fn utilization(
    force_n: f64,
    t: &MetricThread,
    class: PropertyClass,
) -> Result<f64, PreloadError> {
    if !force_n.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    if force_n <= 0.0 {
        return Err(PreloadError::NonPositive("force_n"));
    }
    let proof_n = proof_load_n(t, class)?;
    let ratio = force_n / proof_n;
    if !ratio.is_finite() {
        return Err(PreloadError::NonFinite);
    }
    Ok(ratio)
}
