//! Closed-form diffuse radiation view factors (configuration factors).
//!
//! Each function returns the fraction of diffuse radiation leaving surface 1
//! that arrives directly at surface 2. The formulas follow the catalogue of
//! J. R. Howell, *A Catalog of Radiation Heat Transfer Configuration Factors*:
//!
//! - [`parallel_rectangles`]: Howell C-11, two aligned, directly opposed
//!   rectangles.
//! - [`perpendicular_rectangles_common_edge`]: Howell C-14, two rectangles at
//!   90° that share an edge.
//! - [`coaxial_parallel_disks`]: Howell C-41, two coaxial parallel disks.
//! - [`differential_to_parallel_disk`]: a differential area on the axis of a
//!   parallel disk, facing it.
//!
//! Lengths may use any consistent unit, since view factors are
//! dimensionless. Every length must be finite and strictly positive. Every
//! computed factor is checked to lie in `[0, 1 + 1e-12]` and then clamped to
//! `[0, 1]`. The library evaluates closed forms only, using `atan`, `ln` and
//! `sqrt`. It does no numerical integration.

use std::f64::consts::PI;
use std::fmt;

/// Tolerance above 1 that a computed view factor may reach from rounding
/// before it counts as out of range.
const UPPER_SLACK: f64 = 1e-12;

/// Below this side-to-separation ratio [`parallel_rectangles`] uses the
/// slender-rectangle limit, whose `O(ratio²)` relative error is then smaller
/// than `f64` rounding.
const SLENDER: f64 = 1e-8;

/// Validation errors for view factor calculations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewFactorError {
    /// The named input was `NaN` or infinite.
    NonFinite(&'static str),
    /// The named input was zero or negative.
    NonPositive(&'static str),
    /// The row of an enclosure did not sum to 1 within the tolerance.
    SummationViolated {
        /// Sum of the row entries.
        sum: f64,
    },
    /// A view factor (computed or given) was outside `[0, 1 + 1e-12]`.
    OutOfRange {
        /// The offending value.
        value: f64,
    },
}

impl fmt::Display for ViewFactorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(name) => write!(f, "view factor input `{name}` is not finite"),
            Self::NonPositive(name) => {
                write!(f, "view factor input `{name}` must be strictly positive")
            }
            Self::SummationViolated { sum } => {
                write!(f, "enclosure row sums to {sum}, not 1")
            }
            Self::OutOfRange { value } => {
                write!(f, "view factor {value} is outside [0, 1]")
            }
        }
    }
}

impl std::error::Error for ViewFactorError {}

/// Rejects `NaN`, infinities, zero and negative values.
fn positive(value: f64, name: &'static str) -> Result<f64, ViewFactorError> {
    if !value.is_finite() {
        return Err(ViewFactorError::NonFinite(name));
    }
    if value <= 0.0 {
        return Err(ViewFactorError::NonPositive(name));
    }
    Ok(value)
}

/// Checks that `value` lies in `[0, 1 + 1e-12]` and clamps it to `[0, 1]`.
fn checked_factor(value: f64) -> Result<f64, ViewFactorError> {
    if !value.is_finite() || !(0.0..=1.0 + UPPER_SLACK).contains(&value) {
        return Err(ViewFactorError::OutOfRange { value });
    }
    Ok(value.clamp(0.0, 1.0))
}

/// View factor between two aligned, parallel, directly opposed rectangles of
/// size `a × b` separated by distance `c` (Howell C-11).
///
/// With `X = a/c` and `Y = b/c`:
///
/// ```text
/// F = 2/(π X Y) · [ ln √((1+X²)(1+Y²)/(1+X²+Y²))
///                   + X √(1+Y²) atan(X/√(1+Y²))
///                   + Y √(1+X²) atan(Y/√(1+X²))
///                   − X atan X − Y atan Y ]
/// ```
///
/// The result is symmetric in `a` and `b`.
///
/// The textbook form loses all precision in the far field: the logarithm
/// and the `atan` differences each cancel down from `O(X² + Y²)` to
/// `O(X² Y²)`. It is therefore evaluated without cancellation:
///
/// - The logarithm is `½ ln(1 + X² Y² / (1 + X² + Y²))`, computed with
///   `ln_1p`.
/// - With `Sx = √(1+X²)` and `Dx = Sx − 1 = X² / (Sx + 1)`, the `atan`
///   identity `atan p − atan q = atan((p − q)/(1 + p q))` turns
///   `Y Sx atan(Y/Sx) − Y atan Y` into
///   `Y [Dx atan(Y/Sx) − atan(Y Dx / (Sx + Y²))]`, and likewise with `X`
///   and `Y` swapped. Every remaining term is positive.
/// - If the smaller of `X`, `Y` (call it `s`, the larger `t`) is below
///   `1e-8`, the slender-rectangle limit `F = s atan(t) / π` is used. Its
///   relative error is `O(s²)`, below `f64` precision, and it cannot
///   underflow the way the `O(s² t²)` bracket would.
///
/// # Errors
///
/// Returns [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`]
/// for invalid lengths, and [`ViewFactorError::OutOfRange`] if the result is
/// not a valid factor.
pub fn parallel_rectangles(a: f64, b: f64, c: f64) -> Result<f64, ViewFactorError> {
    let a = positive(a, "a")?;
    let b = positive(b, "b")?;
    let c = positive(c, "c")?;
    // Order the sides so the result is exactly symmetric in `a` and `b`.
    let s = a.min(b) / c;
    let t = a.max(b) / c;
    if s < SLENDER {
        return checked_factor(s * t.atan() / PI);
    }
    let s2 = s * s;
    let t2 = t * t;
    let root_s = (1.0 + s2).sqrt();
    let root_t = (1.0 + t2).sqrt();
    let excess_s = s2 / (root_s + 1.0);
    let excess_t = t2 / (root_t + 1.0);
    // X²Y²/(1+X²+Y²) grouped so that the product X²Y² cannot overflow.
    let log_term = 0.5 * (s2 * (t2 / (1.0 + s2 + t2))).ln_1p();
    let s_term = s * (excess_t * (s / root_t).atan() - (s * excess_t / (root_t + s2)).atan());
    let t_term = t * (excess_s * (t / root_s).atan() - (t * excess_s / (root_s + t2)).atan());
    let bracket = log_term + s_term + t_term;
    checked_factor(2.0 / PI * (bracket / s / t))
}

/// View factor from rectangle 1 (`l × w`) to rectangle 2 (`l × h`), where the
/// two rectangles are perpendicular and share the edge of length `l`
/// (Howell C-14).
///
/// With `H = h/l`, `W = w/l`:
///
/// ```text
/// F = 1/(π W) · [ W atan(1/W) + H atan(1/H) − √(H²+W²) atan(1/√(H²+W²))
///                 + ¼ ln{ (1+W²)(1+H²)/(1+W²+H²)
///                         · [W²(1+W²+H²)/((1+W²)(W²+H²))]^(W²)
///                         · [H²(1+W²+H²)/((1+H²)(W²+H²))]^(H²) } ]
/// ```
///
/// The powers are evaluated as products with logarithms, so only `ln`,
/// `atan` and `sqrt` are used.
///
/// # Errors
///
/// Returns [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`]
/// for invalid lengths, and [`ViewFactorError::OutOfRange`] if the result is
/// not a valid factor.
pub fn perpendicular_rectangles_common_edge(
    l: f64,
    w: f64,
    h: f64,
) -> Result<f64, ViewFactorError> {
    let l = positive(l, "l")?;
    let w = positive(w, "w")?;
    let h = positive(h, "h")?;
    let big_w = w / l;
    let big_h = h / l;
    let w2 = big_w * big_w;
    let h2 = big_h * big_h;
    let sum2 = w2 + h2;
    let diag = sum2.sqrt();
    let one_sum = 1.0 + sum2;

    let ln_a = w2.ln_1p() + h2.ln_1p() - sum2.ln_1p();
    let ln_b = w2.ln() + one_sum.ln() - w2.ln_1p() - sum2.ln();
    let ln_c = h2.ln() + one_sum.ln() - h2.ln_1p() - sum2.ln();
    let log_term = 0.25 * (ln_a + w2 * ln_b + h2 * ln_c);

    let bracket = big_w * (1.0 / big_w).atan() + big_h * (1.0 / big_h).atan()
        - diag * (1.0 / diag).atan()
        + log_term;
    checked_factor(bracket / (PI * big_w))
}

/// View factor from disk 1 (radius `r1`) to a coaxial parallel disk 2
/// (radius `r2`) at separation `h` (Howell C-41).
///
/// With `R1 = r1/h`, `R2 = r2/h` and `X = 1 + (1+R2²)/R1²`:
///
/// ```text
/// F = ½ [ X − √(X² − 4 (R2/R1)²) ]
/// ```
///
/// Multiplying through by `R1²` gives the equivalent form
///
/// ```text
/// F = 2 R2² / (R1² + R2² + 1 + √(((R2 − R1)² + 1)((R2 + R1)² + 1)))
/// ```
///
/// which has no cancellation. It is evaluated on `r1`, `r2` and `h` scaled
/// by their maximum, with the square root as a product of two `hypot`
/// factors, so no intermediate can overflow for any finite inputs.
///
/// # Errors
///
/// Returns [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`]
/// for invalid lengths, and [`ViewFactorError::OutOfRange`] if the result is
/// not a valid factor.
pub fn coaxial_parallel_disks(r1: f64, r2: f64, h: f64) -> Result<f64, ViewFactorError> {
    let r1 = positive(r1, "r1")?;
    let r2 = positive(r2, "r2")?;
    let h = positive(h, "h")?;
    let m = r1.max(r2).max(h);
    let (a, b, c) = (r1 / m, r2 / m, h / m);
    let disc = (b - a).hypot(c) * (b + a).hypot(c);
    let denominator = a * a + b * b + c * c + disc;
    checked_factor(2.0 * b * (b / denominator))
}

/// View factor from a differential area to a parallel disk of radius `r`
/// whose axis passes through the area, at distance `h`:
/// `F = r² / (r² + h²)`.
///
/// # Errors
///
/// Returns [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`]
/// for invalid lengths, and [`ViewFactorError::OutOfRange`] if the result is
/// not a valid factor.
pub fn differential_to_parallel_disk(r: f64, h: f64) -> Result<f64, ViewFactorError> {
    let r = positive(r, "r")?;
    let h = positive(h, "h")?;
    // Divide through by r² so that very large lengths cannot overflow.
    let q = h / r;
    checked_factor(1.0 / (1.0 + q * q))
}

/// View factor from an inner sphere to a concentric outer sphere that
/// encloses it. All radiation leaving the convex inner sphere reaches the
/// outer one, so the factor is exactly 1.
#[must_use]
pub const fn concentric_spheres_inner_to_outer() -> f64 {
    1.0
}

/// Returns `F21 = A1 F12 / A2` by the reciprocity relation
/// `A1 F12 = A2 F21`.
///
/// `f12` may be zero; the areas must be strictly positive.
///
/// # Errors
///
/// Returns [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`]
/// for invalid areas, [`ViewFactorError::NonFinite`] for a non-finite `f12`,
/// and [`ViewFactorError::OutOfRange`] if `f12` or the resulting `F21` is not a
/// valid factor.
pub fn reciprocity(a1: f64, f12: f64, a2: f64) -> Result<f64, ViewFactorError> {
    let a1 = positive(a1, "a1")?;
    let a2 = positive(a2, "a2")?;
    if !f12.is_finite() {
        return Err(ViewFactorError::NonFinite("f12"));
    }
    let f12 = checked_factor(f12)?;
    checked_factor(a1 * f12 / a2)
}

/// Checks the summation rule for one row of an enclosure: the view factors
/// from one surface to every surface of the enclosure must sum to 1 within
/// `tol`.
///
/// Entries are summed in the order given, so the result is deterministic.
///
/// # Errors
///
/// - [`ViewFactorError::NonFinite`] or [`ViewFactorError::NonPositive`] for a
///   non-finite or non-positive `tol`.
/// - [`ViewFactorError::NonFinite`] for a non-finite entry.
/// - [`ViewFactorError::OutOfRange`] for an entry outside `[0, 1 + 1e-12]`.
/// - [`ViewFactorError::SummationViolated`] if `|Σ row − 1| > tol`, including
///   an empty row (sum 0).
pub fn enclosure_check(row: &[f64], tol: f64) -> Result<(), ViewFactorError> {
    let tol = positive(tol, "tol")?;
    let mut sum = 0.0;
    for &entry in row {
        if !entry.is_finite() {
            return Err(ViewFactorError::NonFinite("row"));
        }
        checked_factor(entry)?;
        sum += entry;
    }
    if (sum - 1.0).abs() > tol {
        return Err(ViewFactorError::SummationViolated { sum });
    }
    Ok(())
}
