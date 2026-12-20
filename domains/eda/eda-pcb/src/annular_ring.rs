//! Annular ring, drill breakout, and via aspect-ratio DRC checks.

use std::fmt;

/// Comparison tolerance in millimeters so values at or within rounding of a limit pass.
const COMPARISON_TOL_MM: f64 = 1e-9;

/// Geometry and plating specification for a drilled PCB pad or via.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadDrill {
    /// Finished outer pad diameter in millimeters.
    pub pad_diameter_mm: f64,
    /// Finished drill hole diameter in millimeters.
    pub drill_diameter_mm: f64,
    /// Whether the hole barrel is plated through-hole (PTH).
    pub plated: bool,
}

/// Design rules for annular ring, drill size, registration tolerance, and aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingRules {
    /// Minimum required worst-case annular ring width in millimeters.
    pub min_annular_ring_mm: f64,
    /// Drill-to-pad registration position tolerance in millimeters.
    pub drill_position_tolerance_mm: f64,
    /// Maximum allowed board-thickness-to-drill-diameter ratio for plated holes.
    pub max_aspect_ratio: f64,
    /// Minimum allowed drill diameter in millimeters.
    pub min_drill_mm: f64,
}

/// A single annular-ring, breakout, drill-size, or aspect-ratio violation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RingViolation {
    /// Worst-case annular ring is below the required minimum.
    AnnularRingBelowMin {
        /// Calculated worst-case annular ring in millimeters.
        actual_mm: f64,
        /// Required minimum annular ring in millimeters.
        required_mm: f64,
    },
    /// Worst-case annular ring is negative, indicating drill breakout.
    Breakout {
        /// Calculated worst-case annular ring in millimeters (negative).
        worst_case_ring_mm: f64,
    },
    /// Plated hole aspect ratio exceeds the configured maximum.
    AspectRatioExceeded {
        /// Calculated board-thickness-to-drill aspect ratio.
        actual: f64,
        /// Maximum allowed aspect ratio.
        max: f64,
    },
    /// Drill diameter is smaller than the configured minimum.
    DrillBelowMin {
        /// Actual drill diameter in millimeters.
        actual_mm: f64,
        /// Required minimum drill diameter in millimeters.
        min_mm: f64,
    },
}

/// Validation or computation error for annular-ring checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    /// An input or computed value was `NaN` or infinite.
    NonFinite,
    /// A strictly positive dimension was zero or negative.
    NonPositive(&'static str),
    /// The drill diameter was greater than or equal to the pad diameter.
    DrillNotSmallerThanPad,
    /// A rule or tolerance parameter was negative.
    NegativeTolerance,
}

impl fmt::Display for RingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value encountered"),
            Self::NonPositive(field) => write!(f, "{field} must be strictly positive"),
            Self::DrillNotSmallerThanPad => {
                write!(f, "drill diameter must be smaller than pad diameter")
            }
            Self::NegativeTolerance => write!(f, "rule or tolerance value must not be negative"),
        }
    }
}

impl std::error::Error for RingError {}

fn validate_positive_finite(value: f64, field: &'static str) -> Result<f64, RingError> {
    if !value.is_finite() {
        return Err(RingError::NonFinite);
    }
    if value <= 0.0 {
        return Err(RingError::NonPositive(field));
    }
    Ok(value)
}

fn validate_non_negative_finite(value: f64) -> Result<f64, RingError> {
    if !value.is_finite() {
        return Err(RingError::NonFinite);
    }
    if value < 0.0 {
        return Err(RingError::NegativeTolerance);
    }
    Ok(value)
}

fn validate_pad_drill(pd: &PadDrill) -> Result<(), RingError> {
    let pad = validate_positive_finite(pd.pad_diameter_mm, "pad_diameter_mm")?;
    let drill = validate_positive_finite(pd.drill_diameter_mm, "drill_diameter_mm")?;
    if drill >= pad {
        return Err(RingError::DrillNotSmallerThanPad);
    }
    Ok(())
}

fn validate_rules(rules: &RingRules) -> Result<(), RingError> {
    validate_non_negative_finite(rules.min_annular_ring_mm)?;
    validate_non_negative_finite(rules.drill_position_tolerance_mm)?;
    validate_non_negative_finite(rules.max_aspect_ratio)?;
    validate_non_negative_finite(rules.min_drill_mm)?;
    Ok(())
}

/// Compute the nominal annular ring width `(pad - drill) / 2` in millimeters.
pub fn nominal_ring(pd: &PadDrill) -> Result<f64, RingError> {
    validate_pad_drill(pd)?;
    let ring = (pd.pad_diameter_mm - pd.drill_diameter_mm) * 0.5;
    if !ring.is_finite() {
        return Err(RingError::NonFinite);
    }
    Ok(ring)
}

/// Compute the worst-case annular ring width `nominal - tol` in millimeters.
pub fn worst_case_ring(pd: &PadDrill, position_tolerance_mm: f64) -> Result<f64, RingError> {
    let nominal = nominal_ring(pd)?;
    let tol = validate_non_negative_finite(position_tolerance_mm)?;
    let ring = nominal - tol;
    if !ring.is_finite() {
        return Err(RingError::NonFinite);
    }
    Ok(ring)
}

/// Compute the drill aspect ratio `board_thickness_mm / drill_mm`.
pub fn aspect_ratio(board_thickness_mm: f64, drill_mm: f64) -> Result<f64, RingError> {
    let thickness = validate_positive_finite(board_thickness_mm, "board_thickness_mm")?;
    let drill = validate_positive_finite(drill_mm, "drill_diameter_mm")?;
    let ratio = thickness / drill;
    if !ratio.is_finite() {
        return Err(RingError::NonFinite);
    }
    Ok(ratio)
}

/// Compute the minimum pad diameter `drill + 2 * (min_ring + tol)` in millimeters.
pub fn min_pad_for_drill(drill_mm: f64, rules: &RingRules) -> Result<f64, RingError> {
    let drill = validate_positive_finite(drill_mm, "drill_diameter_mm")?;
    validate_rules(rules)?;
    let pad = drill + 2.0 * (rules.min_annular_ring_mm + rules.drill_position_tolerance_mm);
    if !pad.is_finite() {
        return Err(RingError::NonFinite);
    }
    Ok(pad)
}

/// Check a drilled pad against annular-ring, breakout, drill-size, and aspect-ratio rules.
///
/// Violations are returned in a fixed order:
/// `DrillBelowMin`, `AnnularRingBelowMin`, `Breakout`, `AspectRatioExceeded`.
/// The aspect-ratio check applies to plated holes only. An empty `Vec` means the pad passes.
pub fn check(
    pd: &PadDrill,
    board_thickness_mm: f64,
    rules: &RingRules,
) -> Result<Vec<RingViolation>, RingError> {
    validate_pad_drill(pd)?;
    validate_positive_finite(board_thickness_mm, "board_thickness_mm")?;
    validate_rules(rules)?;

    let worst_ring = worst_case_ring(pd, rules.drill_position_tolerance_mm)?;
    let mut violations = Vec::new();

    if pd.drill_diameter_mm + COMPARISON_TOL_MM < rules.min_drill_mm {
        violations.push(RingViolation::DrillBelowMin {
            actual_mm: pd.drill_diameter_mm,
            min_mm: rules.min_drill_mm,
        });
    }

    if worst_ring + COMPARISON_TOL_MM < rules.min_annular_ring_mm {
        violations.push(RingViolation::AnnularRingBelowMin {
            actual_mm: worst_ring,
            required_mm: rules.min_annular_ring_mm,
        });
    }

    if worst_ring + COMPARISON_TOL_MM < 0.0 {
        violations.push(RingViolation::Breakout {
            worst_case_ring_mm: worst_ring,
        });
    }

    if pd.plated {
        let ratio = aspect_ratio(board_thickness_mm, pd.drill_diameter_mm)?;
        if ratio - COMPARISON_TOL_MM > rules.max_aspect_ratio {
            violations.push(RingViolation::AspectRatioExceeded {
                actual: ratio,
                max: rules.max_aspect_ratio,
            });
        }
    }

    Ok(violations)
}
