//! Hole/shaft limit fit classification and clearance analysis.
//!
//! Models ISO-style bilateral dimensional limits for a mating hole and shaft
//! pair and classifies the resulting fit as [`FitClass::Clearance`],
//! [`FitClass::Transition`], or [`FitClass::Interference`].
//!
//! # Boundary rule
//!
//! Classification checks `min_clearance >= 0.0` before `max_clearance <= 0.0`:
//!
//! * `min_clearance >= 0.0` -> [`FitClass::Clearance`] (includes the line-fit
//!   boundary `min_clearance == 0.0` and a zero-tolerance equal-size pair where
//!   `min_clearance == max_clearance == 0.0`).
//! * Otherwise, if `max_clearance <= 0.0` -> [`FitClass::Interference`]
//!   (includes the boundary `max_clearance == 0.0` with `min_clearance < 0.0`).
//! * Otherwise (`min_clearance < 0.0 && max_clearance > 0.0`) ->
//!   [`FitClass::Transition`].
//!
//! All functions are pure, deterministic, and fail closed on invalid input.

use std::fmt;

/// Maximum allowed difference between hole and shaft nominal dimensions.
const NOMINAL_MATCH_EPS: f64 = 1e-9;

/// Absolute epsilon used for inclusive bound checks in [`contains`].
const CONTAINS_EPS: f64 = 1e-12;

/// Errors returned by limit/fit validation and analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FitError {
    /// An input or derived numeric value is NaN or infinite.
    NonFinite,
    /// A nominal dimension is zero or negative.
    NonPositiveNominal,
    /// The upper deviation is strictly less than the lower deviation.
    InvertedDeviations,
    /// Hole and shaft nominal dimensions differ by more than `1e-9`.
    NominalMismatch {
        /// Hole nominal dimension.
        hole: f64,
        /// Shaft nominal dimension.
        shaft: f64,
    },
    /// A tolerance value is negative.
    NegativeTolerance,
}

impl fmt::Display for FitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite numeric value in limit/fit specification"),
            Self::NonPositiveNominal => write!(f, "nominal dimension must be strictly positive"),
            Self::InvertedDeviations => {
                write!(
                    f,
                    "upper deviation must be greater than or equal to lower deviation"
                )
            }
            Self::NominalMismatch { hole, shaft } => {
                write!(
                    f,
                    "hole nominal ({hole}) and shaft nominal ({shaft}) differ by more than {NOMINAL_MATCH_EPS:e}"
                )
            }
            Self::NegativeTolerance => write!(f, "tolerance must be non-negative"),
        }
    }
}

impl std::error::Error for FitError {}

/// Dimensional limits expressed as a nominal size and upper/lower deviations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Nominal (basic) dimension. Must be finite and strictly positive.
    pub nominal: f64,
    /// Upper deviation from nominal (ES for holes, es for shafts).
    pub upper_dev: f64,
    /// Lower deviation from nominal (EI for holes, ei for shafts).
    pub lower_dev: f64,
}

impl Limits {
    /// Creates validated [`Limits`].
    ///
    /// Returns [`FitError::NonFinite`] if any input or derived value is
    /// non-finite, [`FitError::NonPositiveNominal`] if `nominal <= 0.0`, or
    /// [`FitError::InvertedDeviations`] if `upper_dev < lower_dev`.
    pub fn new(nominal: f64, upper_dev: f64, lower_dev: f64) -> Result<Limits, FitError> {
        let limits = Self {
            nominal,
            upper_dev,
            lower_dev,
        };
        validate_limits(&limits)?;
        Ok(limits)
    }

    /// Maximum allowed dimension (`nominal + upper_dev`).
    pub fn max(&self) -> f64 {
        self.nominal + self.upper_dev
    }

    /// Minimum allowed dimension (`nominal + lower_dev`).
    pub fn min(&self) -> f64 {
        self.nominal + self.lower_dev
    }

    /// Total tolerance width (`upper_dev - lower_dev`).
    pub fn tolerance(&self) -> f64 {
        self.upper_dev - self.lower_dev
    }

    /// Midpoint between [`Self::min`] and [`Self::max`].
    pub fn mid(&self) -> f64 {
        self.nominal + (self.upper_dev * 0.5 + self.lower_dev * 0.5)
    }
}

/// Classification of a mating hole/shaft fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitClass {
    /// Minimum clearance is non-negative (`min_clearance >= 0.0`).
    Clearance,
    /// Fit spans zero (`min_clearance < 0.0 && max_clearance > 0.0`).
    Transition,
    /// Maximum clearance is non-positive (`max_clearance <= 0.0` and
    /// `min_clearance < 0.0`).
    Interference,
}

/// Result of analyzing a mating hole/shaft limit pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitReport {
    /// Fit classification according to the clearance extremes.
    pub class: FitClass,
    /// Largest possible gap (`hole.max() - shaft.min()`).
    pub max_clearance: f64,
    /// Smallest possible gap (`hole.min() - shaft.max()`); negative indicates
    /// interference.
    pub min_clearance: f64,
    /// Mean clearance (`hole.mid() - shaft.mid()`).
    pub mean_clearance: f64,
    /// Combined fit tolerance (`hole.tolerance() + shaft.tolerance()`).
    pub fit_tolerance: f64,
}

fn validate_limits(l: &Limits) -> Result<(), FitError> {
    if !l.nominal.is_finite() || !l.upper_dev.is_finite() || !l.lower_dev.is_finite() {
        return Err(FitError::NonFinite);
    }
    if l.nominal <= 0.0 {
        return Err(FitError::NonPositiveNominal);
    }
    if l.upper_dev < l.lower_dev {
        return Err(FitError::InvertedDeviations);
    }
    if !l.max().is_finite()
        || !l.min().is_finite()
        || !l.tolerance().is_finite()
        || !l.mid().is_finite()
    {
        return Err(FitError::NonFinite);
    }
    Ok(())
}

/// Analyzes a mating hole and shaft limit pair.
///
/// Validates both [`Limits`] values and requires their nominal dimensions to
/// match within `1e-9`.
///
/// # Boundary rule
///
/// `min_clearance >= 0.0` is checked first, so a zero-tolerance equal-size
/// pair (`min_clearance == max_clearance == 0.0`) is classified as
/// [`FitClass::Clearance`]. When `min_clearance < 0.0` and
/// `max_clearance <= 0.0`, the fit is [`FitClass::Interference`]. All other
/// pairs are [`FitClass::Transition`].
pub fn analyze(hole: &Limits, shaft: &Limits) -> Result<FitReport, FitError> {
    validate_limits(hole)?;
    validate_limits(shaft)?;

    if (hole.nominal - shaft.nominal).abs() > NOMINAL_MATCH_EPS {
        return Err(FitError::NominalMismatch {
            hole: hole.nominal,
            shaft: shaft.nominal,
        });
    }

    let max_clearance = hole.max() - shaft.min();
    let min_clearance = hole.min() - shaft.max();
    let mean_clearance = hole.mid() - shaft.mid();
    let fit_tolerance = hole.tolerance() + shaft.tolerance();

    if !max_clearance.is_finite()
        || !min_clearance.is_finite()
        || !mean_clearance.is_finite()
        || !fit_tolerance.is_finite()
    {
        return Err(FitError::NonFinite);
    }

    let class = if min_clearance >= 0.0 {
        FitClass::Clearance
    } else if max_clearance <= 0.0 {
        FitClass::Interference
    } else {
        FitClass::Transition
    };

    Ok(FitReport {
        class,
        max_clearance,
        min_clearance,
        mean_clearance,
        fit_tolerance,
    })
}

/// Returns whether `measured` lies within `l` (inclusive, with an absolute
/// tolerance of `1e-12`).
pub fn contains(l: &Limits, measured: f64) -> Result<bool, FitError> {
    validate_limits(l)?;
    if !measured.is_finite() {
        return Err(FitError::NonFinite);
    }

    let lo = l.min() - CONTAINS_EPS;
    let hi = l.max() + CONTAINS_EPS;
    Ok(measured >= lo && measured <= hi)
}

/// Constructs an H-basis `(hole, shaft)` limit pair where the hole's lower
/// deviation is `0.0` and its upper deviation is `hole_tol`.
pub fn hole_basis(
    nominal: f64,
    hole_tol: f64,
    shaft_upper: f64,
    shaft_lower: f64,
) -> Result<(Limits, Limits), FitError> {
    if !nominal.is_finite()
        || !hole_tol.is_finite()
        || !shaft_upper.is_finite()
        || !shaft_lower.is_finite()
    {
        return Err(FitError::NonFinite);
    }
    if nominal <= 0.0 {
        return Err(FitError::NonPositiveNominal);
    }
    if hole_tol < 0.0 {
        return Err(FitError::NegativeTolerance);
    }
    if shaft_upper < shaft_lower {
        return Err(FitError::InvertedDeviations);
    }

    let hole = Limits::new(nominal, hole_tol, 0.0)?;
    let shaft = Limits::new(nominal, shaft_upper, shaft_lower)?;
    Ok((hole, shaft))
}
