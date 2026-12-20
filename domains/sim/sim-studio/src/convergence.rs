//! GAP20-01: grid-convergence verification math for mesh-refinement studies.
//!
//! Implements the procedure of Celik et al. (2008), "Procedure for Estimation
//! and Reporting of Uncertainty Due to Discretization in CFD Applications",
//! J. Fluids Eng. 130(7):
//!
//! - observed order of accuracy `p` from three solutions, using the
//!   fixed-point iteration that handles non-constant refinement ratios;
//! - Richardson extrapolation to the zero-spacing limit;
//! - the Grid Convergence Index (GCI) of Roache for the fine and coarse grid
//!   pairs, and the asymptotic-range ratio `GCI_32 / (r21^p * GCI_21)`, which
//!   is close to 1 when the solutions are in the asymptotic range.
//!
//! Levels are always ordered coarse to fine (`h` strictly decreasing). Input
//! that is not in that order is rejected, never sorted, so that a caller's
//! mislabelled data cannot silently produce a plausible-looking report.

use std::fmt;

/// Maximum number of fixed-point iterations for the observed order.
pub const MAX_ORDER_ITERATIONS: usize = 50;

/// Convergence tolerance for the observed-order fixed-point iteration.
pub const ORDER_TOLERANCE: f64 = 1e-12;

/// One solution of a refinement study: representative grid spacing `h` and
/// the scalar quantity of interest computed on that grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RefinementLevel {
    pub h: f64,
    pub value: f64,
}

/// Reasons a refinement study cannot be evaluated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConvergenceError {
    /// Fewer than three levels were supplied (the count is attached).
    TooFewLevels(usize),
    /// A spacing or value at `index` is NaN or infinite. For
    /// [`richardson_extrapolate`] the index is the argument position
    /// (0 `fine`, 1 `coarse`, 2 `ratio`, 3 `order`).
    NonFinite { index: usize },
    /// The spacing at `index` is zero or negative.
    NonPositiveSpacing { index: usize },
    /// The spacing at `index` is not strictly smaller than the previous one
    /// (levels must be ordered coarse to fine). For
    /// [`richardson_extrapolate`] this means `ratio <= 1` (index 2).
    NotRefining { index: usize },
    /// The solution changes are of opposite sign (ε32·ε21 < 0).
    OscillatoryConvergence,
    /// Two successive solutions are equal, so no order can be observed.
    ZeroDifference,
    /// The safety factor is outside `[1.0, 3.0]` or not finite.
    BadSafetyFactor(f64),
    /// The order is not a finite positive number (an observed order that
    /// degenerates to zero or below, or a bad `order` argument).
    IndeterminateOrder(f64),
    /// The fixed-point iteration for the order did not settle within
    /// [`MAX_ORDER_ITERATIONS`] iterations.
    IterationLimit { iterations: usize },
    /// The fine solution value at `index` is zero, so the relative error the
    /// GCI is built on is undefined.
    ZeroValue { index: usize },
    /// Finite inputs produced a NaN or infinite result (overflow, or division
    /// by a value that underflowed to zero). The study is rejected rather
    /// than reported with non-finite numbers.
    NonFiniteResult,
}

impl fmt::Display for ConvergenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewLevels(n) => write!(f, "need at least 3 refinement levels, got {n}"),
            Self::NonFinite { index } => write!(f, "non-finite input at index {index}"),
            Self::NonPositiveSpacing { index } => {
                write!(f, "grid spacing at index {index} is not positive")
            }
            Self::NotRefining { index } => write!(
                f,
                "grid spacing at index {index} does not refine (levels must be coarse to fine)"
            ),
            Self::OscillatoryConvergence => {
                write!(
                    f,
                    "oscillatory convergence: solution changes differ in sign"
                )
            }
            Self::ZeroDifference => write!(f, "successive solutions are equal"),
            Self::BadSafetyFactor(fs) => {
                write!(f, "safety factor {fs} is outside [1.0, 3.0]")
            }
            Self::IndeterminateOrder(p) => {
                write!(f, "order of accuracy {p} is not a finite positive number")
            }
            Self::IterationLimit { iterations } => write!(
                f,
                "observed-order iteration did not converge in {iterations} iterations"
            ),
            Self::ZeroValue { index } => {
                write!(
                    f,
                    "solution value at index {index} is zero; relative error undefined"
                )
            }
            Self::NonFiniteResult => {
                write!(f, "finite inputs produced a non-finite result")
            }
        }
    }
}

impl std::error::Error for ConvergenceError {}

/// Result of a three-grid GCI study on the finest three levels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GciReport {
    /// Observed order of accuracy `p`.
    pub order: f64,
    /// Richardson-extrapolated zero-spacing value from the two finest grids.
    pub extrapolated: f64,
    /// GCI of the fine pair (finest and middle grid), as a relative fraction.
    pub gci_fine: f64,
    /// GCI of the coarse pair (middle and coarsest grid), as a relative fraction.
    pub gci_coarse: f64,
    /// `gci_coarse / (r21^p * gci_fine)`; close to 1 in the asymptotic range.
    pub asymptotic_ratio: f64,
}

fn validate_levels(levels: &[RefinementLevel]) -> Result<(), ConvergenceError> {
    for (index, level) in levels.iter().enumerate() {
        if !level.h.is_finite() || !level.value.is_finite() {
            return Err(ConvergenceError::NonFinite { index });
        }
        if level.h <= 0.0 {
            return Err(ConvergenceError::NonPositiveSpacing { index });
        }
        if index > 0 && level.h >= levels[index - 1].h {
            return Err(ConvergenceError::NotRefining { index });
        }
    }
    Ok(())
}

/// Observed order with levels already validated (coarse, medium, fine).
fn observed_order_validated(levels: &[RefinementLevel; 3]) -> Result<f64, ConvergenceError> {
    let [coarse, medium, fine] = levels;
    let r21 = medium.h / fine.h;
    let r32 = coarse.h / medium.h;
    let e32 = coarse.value - medium.value;
    let e21 = medium.value - fine.value;
    if e32 == 0.0 || e21 == 0.0 {
        return Err(ConvergenceError::ZeroDifference);
    }
    if (e32 < 0.0) != (e21 < 0.0) {
        return Err(ConvergenceError::OscillatoryConvergence);
    }
    // Monotone convergence: s = sign(e32 / e21) = +1.
    let ln_ratio = (e32 / e21).abs().ln();
    let ln_r21 = r21.ln();
    let q = |p: f64| ((r21.powf(p) - 1.0) / (r32.powf(p) - 1.0)).ln();

    let mut p = (ln_ratio / ln_r21).abs();
    for _ in 0..MAX_ORDER_ITERATIONS {
        if !p.is_finite() || p <= 0.0 {
            return Err(ConvergenceError::IndeterminateOrder(p));
        }
        let next = ((ln_ratio + q(p)) / ln_r21).abs();
        if !next.is_finite() || next <= 0.0 {
            return Err(ConvergenceError::IndeterminateOrder(next));
        }
        if (next - p).abs() <= ORDER_TOLERANCE * p.max(1.0) {
            return Ok(next);
        }
        p = next;
    }
    Err(ConvergenceError::IterationLimit {
        iterations: MAX_ORDER_ITERATIONS,
    })
}

/// Observed order of accuracy from three levels ordered coarse to fine.
///
/// Uses the Celik (2008) fixed-point iteration
/// `p = |ln|ε32/ε21| + q(p)| / ln r21`, `q(p) = ln((r21^p - s)/(r32^p - s))`,
/// with `ε32 = φ3 - φ2`, `ε21 = φ2 - φ1`, `r21 = h2/h1`, `r32 = h3/h2`
/// (index 1 finest). Oscillatory convergence (ε32·ε21 < 0) is rejected.
pub fn observed_order(levels: &[RefinementLevel; 3]) -> Result<f64, ConvergenceError> {
    validate_levels(levels)?;
    observed_order_validated(levels)
}

/// Richardson extrapolation `fine + (fine - coarse) / (ratio^order - 1)`.
///
/// `ratio` is `h_coarse / h_fine` and must exceed 1; `order` must be a finite
/// positive number.
pub fn richardson_extrapolate(
    fine: f64,
    coarse: f64,
    ratio: f64,
    order: f64,
) -> Result<f64, ConvergenceError> {
    for (index, x) in [fine, coarse, ratio, order].into_iter().enumerate() {
        if !x.is_finite() {
            return Err(ConvergenceError::NonFinite { index });
        }
    }
    if ratio <= 1.0 {
        return Err(ConvergenceError::NotRefining { index: 2 });
    }
    if order <= 0.0 {
        return Err(ConvergenceError::IndeterminateOrder(order));
    }
    let denom = ratio.powf(order) - 1.0;
    if !denom.is_finite() || denom <= 0.0 {
        return Err(ConvergenceError::IndeterminateOrder(order));
    }
    let extrapolated = fine + (fine - coarse) / denom;
    if !extrapolated.is_finite() {
        return Err(ConvergenceError::NonFiniteResult);
    }
    Ok(extrapolated)
}

/// Grid Convergence Index study on the three finest levels.
///
/// `levels` are ordered coarse to fine and every level is validated (finite,
/// positive, strictly decreasing `h`); the last three are used.
/// `safety_factor` must lie in `[1.0, 3.0]` (1.25 is customary for three-grid
/// studies, 3.0 for two-grid studies).
pub fn grid_convergence_index(
    levels: &[RefinementLevel],
    safety_factor: f64,
) -> Result<GciReport, ConvergenceError> {
    if levels.len() < 3 {
        return Err(ConvergenceError::TooFewLevels(levels.len()));
    }
    if !(1.0..=3.0).contains(&safety_factor) {
        return Err(ConvergenceError::BadSafetyFactor(safety_factor));
    }
    validate_levels(levels)?;
    let n = levels.len();
    let finest = [levels[n - 3], levels[n - 2], levels[n - 1]];
    let [coarse, medium, fine] = finest;
    if fine.value == 0.0 {
        return Err(ConvergenceError::ZeroValue { index: n - 1 });
    }
    if medium.value == 0.0 {
        return Err(ConvergenceError::ZeroValue { index: n - 2 });
    }

    let order = observed_order_validated(&finest)?;
    let r21 = medium.h / fine.h;
    let r32 = coarse.h / medium.h;
    let extrapolated = richardson_extrapolate(fine.value, medium.value, r21, order)?;

    let r21p = r21.powf(order);
    let r32p = r32.powf(order);
    let r21_denom = r21p - 1.0;
    let r32_denom = r32p - 1.0;
    if !r21_denom.is_finite() || r21_denom <= 0.0 || !r32_denom.is_finite() || r32_denom <= 0.0 {
        return Err(ConvergenceError::IndeterminateOrder(order));
    }
    let e21_rel = ((fine.value - medium.value) / fine.value).abs();
    let e32_rel = ((medium.value - coarse.value) / medium.value).abs();
    let gci_fine = safety_factor * e21_rel / r21_denom;
    let gci_coarse = safety_factor * e32_rel / r32_denom;
    let asymptotic_ratio = gci_coarse / (r21p * gci_fine);
    if !(gci_fine.is_finite() && gci_coarse.is_finite() && asymptotic_ratio.is_finite()) {
        return Err(ConvergenceError::NonFiniteResult);
    }

    Ok(GciReport {
        order,
        extrapolated,
        gci_fine,
        gci_coarse,
        asymptotic_ratio,
    })
}
