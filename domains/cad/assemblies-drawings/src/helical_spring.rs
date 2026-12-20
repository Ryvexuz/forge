//! Helical compression spring rate, Wahl shear stress, solid length, and
//! buckling stability calculations.
//!
//! Implements standard Shigley's Mechanical Engineering Design formulas for
//! round-wire helical compression springs:
//!
//! - Spring index: `C = D / d` (valid range `[3, 16]`).
//! - Spring rate: `k = G · d⁴ / (8 · D³ · Na)`.
//! - Wahl curvature correction factor: `K_w = (4C - 1) / (4C - 4) + 0.615 / C`.
//! - Total coils `Nt` and solid length `Ls` per Shigley Table 10-1:
//!   - [`EndType::Plain`]: `Nt = Na`, `Ls = d · (Nt + 1)`
//!   - [`EndType::PlainGround`]: `Nt = Na + 1`, `Ls = d · Nt`
//!   - [`EndType::SquaredClosed`]: `Nt = Na + 2`, `Ls = d · (Nt + 1)`
//!   - [`EndType::SquaredGround`]: `Nt = Na + 2`, `Ls = d · Nt`
//! - Corrected shear stress: `τ = K_w · 8 · F · D / (π · d³)`.
//! - Buckling stability criterion: `L0 < 2.63 · D / α` with `α = 0.5` for
//!   fixed ends and `α = 1.0` for pinned ends.
//!
//! # Units
//!
//! - Wire diameter `d`, mean coil diameter `D`, free length `L0`, solid length
//!   `Ls`, and deflection `x`: millimetres (`mm`).
//! - Shear modulus `G` and shear stress `τ`: megapascals (`MPa` = `N/mm²`).
//! - Force `F`: newtons (`N`).
//! - Spring rate `k`: `N/mm`.
//! - `C`, `K_w`, `Na`, `Nt`, and slenderness `L0 / D`: dimensionless.
//!
//! All calculations use pure `f64` arithmetic, are deterministic across
//! platforms, and fail closed on invalid input.

use std::f64::consts::PI;
use std::fmt;

/// Minimum allowed spring index `C = D / d`.
const MIN_SPRING_INDEX: f64 = 3.0;

/// Maximum allowed spring index `C = D / d`.
const MAX_SPRING_INDEX: f64 = 16.0;

/// Buckling stability constant `2.63` in `L0 < 2.63 * D / α`.
const BUCKLING_CONSTANT: f64 = 2.63;

/// End-condition factor `α` for fixed (squared/clamped) spring ends.
const ALPHA_FIXED_ENDS: f64 = 0.5;

/// End-condition factor `α` for pinned (pivoted) spring ends.
const ALPHA_PINNED_ENDS: f64 = 1.0;

/// Helical compression spring end geometry per Shigley Table 10-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EndType {
    /// Plain ends (`Nt = Na`, `Ls = d * (Nt + 1)`).
    Plain,
    /// Plain and ground ends (`Nt = Na + 1`, `Ls = d * Nt`).
    PlainGround,
    /// Squared or closed ends (`Nt = Na + 2`, `Ls = d * (Nt + 1)`).
    SquaredClosed,
    /// Squared and ground ends (`Nt = Na + 2`, `Ls = d * Nt`).
    SquaredGround,
}

/// Input parameters defining a round-wire helical compression spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringInput {
    /// Wire diameter `d` in millimetres (`mm`).
    pub wire_d_mm: f64,
    /// Mean coil diameter `D` in millimetres (`mm`).
    pub mean_d_mm: f64,
    /// Number of active coils `Na`.
    pub active_coils: f64,
    /// Unloaded free length `L0` in millimetres (`mm`).
    pub free_length_mm: f64,
    /// Shear modulus of elasticity `G` in megapascals (`MPa`).
    pub shear_modulus_mpa: f64,
    /// Spring end condition per Shigley Table 10-1.
    pub end_type: EndType,
}

/// Derived geometry, stiffness, and stress correction metrics for a spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringReport {
    /// Spring index `C = D / d`.
    pub index: f64,
    /// Spring rate `k` in `N/mm`.
    pub rate_n_per_mm: f64,
    /// Wahl curvature and direct-shear correction factor `K_w`.
    pub wahl_factor: f64,
    /// Total number of coils `Nt` per Shigley Table 10-1.
    pub total_coils: f64,
    /// Solid (shut) length `Ls` in millimetres (`mm`) per Shigley Table 10-1.
    pub solid_length_mm: f64,
    /// Maximum deflection to solid height (`L0 - Ls`) in millimetres (`mm`).
    pub max_deflection_mm: f64,
    /// Slenderness ratio `L0 / D`.
    pub slenderness: f64,
}

/// Errors returned by helical compression spring validation and calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpringError {
    /// An input or derived numeric value is `NaN` or infinite.
    NonFinite,
    /// A required positive input is zero or negative (or a force/deflection is negative).
    NonPositive,
    /// Spring index `C = D / d` is outside the closed interval `[3, 16]`.
    IndexOutOfRange,
    /// Free length is at or below solid length, or deflection exceeds maximum deflection.
    FreeLengthTooShort,
}

impl fmt::Display for SpringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite numeric value in helical spring calculation"),
            Self::NonPositive => write!(f, "invalid non-positive value in helical spring input"),
            Self::IndexOutOfRange => {
                write!(
                    f,
                    "spring index C = D/d must be within [{MIN_SPRING_INDEX}, {MAX_SPRING_INDEX}]"
                )
            }
            Self::FreeLengthTooShort => {
                write!(
                    f,
                    "free length must exceed solid length and deflection must not exceed max deflection"
                )
            }
        }
    }
}

impl std::error::Error for SpringError {}

fn total_coils_and_solid_length(
    wire_d_mm: f64,
    active_coils: f64,
    end_type: EndType,
) -> (f64, f64) {
    match end_type {
        EndType::Plain => {
            let nt = active_coils;
            (nt, wire_d_mm * (nt + 1.0))
        }
        EndType::PlainGround => {
            let nt = active_coils + 1.0;
            (nt, wire_d_mm * nt)
        }
        EndType::SquaredClosed => {
            let nt = active_coils + 2.0;
            (nt, wire_d_mm * (nt + 1.0))
        }
        EndType::SquaredGround => {
            let nt = active_coils + 2.0;
            (nt, wire_d_mm * nt)
        }
    }
}

/// Analyzes a helical compression spring and returns its [`SpringReport`].
///
/// # Errors
///
/// - [`SpringError::NonFinite`] if any input or derived value is `NaN` or infinite.
/// - [`SpringError::NonPositive`] if `wire_d_mm`, `mean_d_mm`, `active_coils`,
///   `free_length_mm`, or `shear_modulus_mpa` is `<= 0.0` (or if the derived
///   spring rate underflows to zero).
/// - [`SpringError::IndexOutOfRange`] if `C = D / d` is outside `[3, 16]`.
/// - [`SpringError::FreeLengthTooShort`] if `free_length_mm <= solid_length_mm`.
pub fn analyze(input: &SpringInput) -> Result<SpringReport, SpringError> {
    if !input.wire_d_mm.is_finite()
        || !input.mean_d_mm.is_finite()
        || !input.active_coils.is_finite()
        || !input.free_length_mm.is_finite()
        || !input.shear_modulus_mpa.is_finite()
    {
        return Err(SpringError::NonFinite);
    }

    if input.wire_d_mm <= 0.0
        || input.mean_d_mm <= 0.0
        || input.active_coils <= 0.0
        || input.free_length_mm <= 0.0
        || input.shear_modulus_mpa <= 0.0
    {
        return Err(SpringError::NonPositive);
    }

    let index = input.mean_d_mm / input.wire_d_mm;
    if !index.is_finite() {
        return Err(SpringError::NonFinite);
    }
    if !(MIN_SPRING_INDEX..=MAX_SPRING_INDEX).contains(&index) {
        return Err(SpringError::IndexOutOfRange);
    }

    let (total_coils, solid_length_mm) =
        total_coils_and_solid_length(input.wire_d_mm, input.active_coils, input.end_type);
    if !total_coils.is_finite() || !solid_length_mm.is_finite() {
        return Err(SpringError::NonFinite);
    }

    if input.free_length_mm <= solid_length_mm {
        return Err(SpringError::FreeLengthTooShort);
    }

    let max_deflection_mm = input.free_length_mm - solid_length_mm;
    if !max_deflection_mm.is_finite() {
        return Err(SpringError::NonFinite);
    }
    if max_deflection_mm <= 0.0 {
        return Err(SpringError::FreeLengthTooShort);
    }

    let wahl_factor = (4.0 * index - 1.0) / (4.0 * index - 4.0) + 0.615 / index;
    if !wahl_factor.is_finite() {
        return Err(SpringError::NonFinite);
    }

    // Equivalent to G * d^4 / (8 * D^3 * Na), rewritten via C = D / d to avoid
    // unnecessary intermediate overflow/underflow on large or tiny diameters.
    let index_cubed = index * index * index;
    let rate_n_per_mm =
        input.shear_modulus_mpa * input.wire_d_mm / (8.0 * index_cubed * input.active_coils);
    if !rate_n_per_mm.is_finite() {
        return Err(SpringError::NonFinite);
    }
    if rate_n_per_mm <= 0.0 {
        return Err(SpringError::NonPositive);
    }

    let slenderness = input.free_length_mm / input.mean_d_mm;
    if !slenderness.is_finite() {
        return Err(SpringError::NonFinite);
    }

    Ok(SpringReport {
        index,
        rate_n_per_mm,
        wahl_factor,
        total_coils,
        solid_length_mm,
        max_deflection_mm,
        slenderness,
    })
}

/// Computes Wahl-corrected torsional shear stress in megapascals (`MPa`).
///
/// Uses `τ = K_w · 8 · F · D / (π · d³)`. A zero axial force returns `Ok(0.0)`.
///
/// # Errors
///
/// - [`SpringError::NonFinite`] if `force_n` or the derived stress is non-finite.
/// - [`SpringError::NonPositive`] if `force_n < 0.0`.
/// - Propagates all spring validation errors from [`analyze`].
pub fn shear_stress_mpa(input: &SpringInput, force_n: f64) -> Result<f64, SpringError> {
    if !force_n.is_finite() {
        return Err(SpringError::NonFinite);
    }
    let report = analyze(input)?;
    if force_n < 0.0 {
        return Err(SpringError::NonPositive);
    }
    if force_n == 0.0 {
        return Ok(0.0);
    }

    // Equivalent to K_w * 8 * F * D / (pi * d^3), rewritten via C = D / d.
    let stress_mpa = report.wahl_factor * 8.0 * force_n * report.index
        / (PI * input.wire_d_mm * input.wire_d_mm);
    if !stress_mpa.is_finite() {
        return Err(SpringError::NonFinite);
    }
    Ok(stress_mpa)
}

/// Computes axial spring force in newtons (`N`) at deflection `x_mm` (`F = k · x`).
///
/// A zero deflection returns `Ok(0.0)`.
///
/// # Errors
///
/// - [`SpringError::NonFinite`] if `report.rate_n_per_mm`, `report.max_deflection_mm`,
///   `x_mm`, or the derived force is non-finite.
/// - [`SpringError::NonPositive`] if `report.rate_n_per_mm <= 0.0`,
///   `report.max_deflection_mm <= 0.0`, or `x_mm < 0.0`.
/// - [`SpringError::FreeLengthTooShort`] if `x_mm > report.max_deflection_mm`.
pub fn force_at_deflection(report: &SpringReport, x_mm: f64) -> Result<f64, SpringError> {
    if !report.rate_n_per_mm.is_finite()
        || !report.max_deflection_mm.is_finite()
        || !x_mm.is_finite()
    {
        return Err(SpringError::NonFinite);
    }
    if report.rate_n_per_mm <= 0.0 || report.max_deflection_mm <= 0.0 {
        return Err(SpringError::NonPositive);
    }
    if x_mm < 0.0 {
        return Err(SpringError::NonPositive);
    }
    if x_mm > report.max_deflection_mm {
        return Err(SpringError::FreeLengthTooShort);
    }
    if x_mm == 0.0 {
        return Ok(0.0);
    }

    let force_n = report.rate_n_per_mm * x_mm;
    if !force_n.is_finite() {
        return Err(SpringError::NonFinite);
    }
    Ok(force_n)
}

/// Evaluates whether the spring is stable against buckling under compression.
///
/// Uses the critical free-length criterion `L0 < 2.63 · D / α`, where
/// `α = 0.5` when `fixed_ends` is `true` and `α = 1.0` when `fixed_ends` is
/// `false` (pinned ends).
///
/// # Errors
///
/// Propagates validation errors from [`analyze`], or returns
/// [`SpringError::NonFinite`] if the critical length overflows.
pub fn is_buckling_stable(input: &SpringInput, fixed_ends: bool) -> Result<bool, SpringError> {
    let _report = analyze(input)?;
    let alpha = if fixed_ends {
        ALPHA_FIXED_ENDS
    } else {
        ALPHA_PINNED_ENDS
    };
    let critical_length_mm = BUCKLING_CONSTANT * input.mean_d_mm / alpha;
    if !critical_length_mm.is_finite() {
        return Err(SpringError::NonFinite);
    }
    Ok(input.free_length_mm < critical_length_mm)
}
