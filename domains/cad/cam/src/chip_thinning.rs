//! Radial chip thinning and ball-nose effective diameter.
//!
//! These are the closed-form relations published in common tooling-vendor
//! machining handbooks (for example the Sandvik Coromant and Harvey Tool
//! application guides). All functions are pure `f64` maths with no lookup
//! tables, and every input is validated fail-closed.
//!
//! **Radial engagement.** For a tool of diameter `D` cutting a radial width of
//! cut `ae`, the angle swept by a tooth while it is in the material is
//!
//! ```text
//! phi = acos(1 - 2 ae / D)
//! ```
//!
//! When `ae < D / 2` the tooth never reaches the point of maximum radial
//! thickness, so the largest chip is thinner than the feed per tooth:
//!
//! ```text
//! h_max = fz * sin(phi)            (ae <  D/2)
//! h_max = fz                       (ae >= D/2)
//! ```
//!
//! The radial chip thinning factor `RCTF = 1 / sin(phi)` (or `1` once
//! `ae >= D/2`) scales a target chip thickness back up to the feed per tooth
//! to program: `fz = h_target * RCTF`.
//!
//! **Ball-nose tools.** At an axial depth `ap` a ball of diameter `D` only
//! cuts on the circle of diameter
//!
//! ```text
//! D_eff = 2 sqrt(ap (D - ap))      (ap <  D/2)
//! D_eff = D                        (ap >= D/2)
//! ```
//!
//! and the spindle speed for a cutting speed `vc` (m/min, `D` in mm) is
//! `n = 1000 vc / (pi D_eff)`. Adjacent passes with stepover `s` leave a cusp
//! of height `h = R - sqrt(R^2 - (s/2)^2)` with `R = D / 2`.

use std::f64::consts::{FRAC_PI_2, PI};
use std::fmt;

/// Validation failure for a chip thinning computation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChipThinningError {
    /// The named input was NaN or infinite.
    NonFinite(&'static str),
    /// The named input was zero or negative.
    NonPositive(&'static str),
    /// A width, depth or stepover exceeded the allowed limit for the tool
    /// diameter.
    ExceedsDiameter {
        /// The rejected value.
        value: f64,
        /// The tool diameter it was compared against.
        diameter: f64,
    },
}

impl fmt::Display for ChipThinningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(name) => write!(f, "{name} must be finite"),
            Self::NonPositive(name) => write!(f, "{name} must be greater than zero"),
            Self::ExceedsDiameter { value, diameter } => {
                write!(f, "value {value} exceeds the tool diameter {diameter}")
            }
        }
    }
}

impl std::error::Error for ChipThinningError {}

fn positive(value: f64, name: &'static str) -> Result<f64, ChipThinningError> {
    if !value.is_finite() {
        return Err(ChipThinningError::NonFinite(name));
    }
    if value <= 0.0 {
        return Err(ChipThinningError::NonPositive(name));
    }
    Ok(value)
}

/// Validates a diameter and a length that must not exceed it.
fn within_diameter(
    diameter: f64,
    diameter_name: &'static str,
    value: f64,
    value_name: &'static str,
) -> Result<(f64, f64), ChipThinningError> {
    let diameter = positive(diameter, diameter_name)?;
    let value = positive(value, value_name)?;
    if value > diameter {
        return Err(ChipThinningError::ExceedsDiameter { value, diameter });
    }
    Ok((diameter, value))
}

/// Rejects a computed result that overflowed or became NaN.
fn finite_output(value: f64, name: &'static str) -> Result<f64, ChipThinningError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(ChipThinningError::NonFinite(name))
    }
}

/// `sqrt(num / den)` for `0 < num <= den`, without losing the result when
/// the ratio underflows below the normal range (extreme scale separation).
fn sqrt_ratio(num: f64, den: f64) -> f64 {
    let q = num / den;
    if q >= f64::MIN_POSITIVE {
        q.sqrt()
    } else {
        num.sqrt() / den.sqrt()
    }
}

/// Returns `sin(phi)` for the radial engagement, or `None` once `ae >= D/2`
/// (no thinning).
fn thinning_sine(tool_dia: f64, radial_woc: f64) -> Option<f64> {
    // sin(acos(1 - 2r)) = 2 sqrt(r (1 - r)) with the dimensionless ratio
    // r = ae / D, so no intermediate product of lengths can overflow or
    // underflow.
    let r = radial_woc / tool_dia;
    if r >= 0.5 {
        return None;
    }
    Some(2.0 * sqrt_ratio(radial_woc, tool_dia) * (1.0 - r).sqrt())
}

/// Tooth engagement angle `phi = acos(1 - 2 ae / D)` in radians.
///
/// `phi` is `pi / 2` at half-diameter engagement and `pi` in a full slot.
pub fn engagement_angle(tool_dia: f64, radial_woc: f64) -> Result<f64, ChipThinningError> {
    let (d, ae) = within_diameter(tool_dia, "tool_dia", radial_woc, "radial_woc")?;
    if ae == 0.5 * d {
        return Ok(FRAC_PI_2);
    }
    if ae == d {
        return Ok(PI);
    }
    // Half-angle form: sin(phi / 2) = sqrt(ae / D) and cos(phi / 2) =
    // sqrt((D - ae) / D). Both avoid the cancellation in 1 - 2 ae / D for
    // small engagements and the overflow of 2 ae for huge diameters.
    let r = ae / d;
    let phi = if r <= 0.5 {
        2.0 * sqrt_ratio(ae, d).clamp(0.0, 1.0).asin()
    } else {
        PI - 2.0 * sqrt_ratio(d - ae, d).clamp(0.0, 1.0).asin()
    };
    finite_output(phi, "engagement_angle")
}

/// Radial chip thinning factor: `1 / sin(phi)` for `ae < D/2`, else `1`.
///
/// The factor is always `>= 1` and non-increasing in `ae`.
pub fn radial_chip_thinning_factor(
    tool_dia: f64,
    radial_woc: f64,
) -> Result<f64, ChipThinningError> {
    let (d, ae) = within_diameter(tool_dia, "tool_dia", radial_woc, "radial_woc")?;
    let factor = match thinning_sine(d, ae) {
        Some(s) => (1.0 / s).max(1.0),
        None => 1.0,
    };
    finite_output(factor, "radial_chip_thinning_factor")
}

/// Feed per tooth to program so the maximum chip equals `target_chip`:
/// `fz = h_target / sin(phi)` for `ae < D/2`, else `h_target`.
///
/// This is the inverse of [`max_chip_thickness`].
pub fn adjusted_feed_per_tooth(
    target_chip: f64,
    tool_dia: f64,
    radial_woc: f64,
) -> Result<f64, ChipThinningError> {
    let h = positive(target_chip, "target_chip")?;
    let (d, ae) = within_diameter(tool_dia, "tool_dia", radial_woc, "radial_woc")?;
    let fz = match thinning_sine(d, ae) {
        Some(s) => h / s,
        None => h,
    };
    finite_output(fz, "feed_per_tooth")
}

/// Maximum chip thickness for feed per tooth `fz`:
/// `fz * sin(phi)` for `ae < D/2`, else `fz`.
///
/// This is the inverse of [`adjusted_feed_per_tooth`].
pub fn max_chip_thickness(
    fz: f64,
    tool_dia: f64,
    radial_woc: f64,
) -> Result<f64, ChipThinningError> {
    let fz = positive(fz, "fz")?;
    let (d, ae) = within_diameter(tool_dia, "tool_dia", radial_woc, "radial_woc")?;
    let h_max = match thinning_sine(d, ae) {
        Some(s) => fz * s,
        None => fz,
    };
    finite_output(h_max, "max_chip_thickness")
}

/// Effective cutting diameter of a ball-nose tool at axial depth `ap`:
/// `2 sqrt(ap (D - ap))` for `ap < D/2`, else `D`.
///
/// The result never exceeds `D` and is continuous at `ap = D/2`.
pub fn ball_nose_effective_diameter(
    ball_dia: f64,
    axial_doc: f64,
) -> Result<f64, ChipThinningError> {
    let (d, ap) = within_diameter(ball_dia, "ball_dia", axial_doc, "axial_doc")?;
    if ap >= 0.5 * d {
        return Ok(d);
    }
    // 2 sqrt(ap) sqrt(D - ap) keeps every intermediate within half the
    // exponent range of the inputs, so it neither overflows nor underflows.
    let d_eff = (2.0 * ap.sqrt() * (d - ap).sqrt()).min(d);
    finite_output(d_eff, "effective_diameter")
}

/// Spindle speed (rev/min) that gives cutting speed `vc` (m/min) on the
/// effective diameter of a ball of diameter `ball_dia` (mm) at axial depth
/// `axial_doc` (mm): `n = 1000 vc / (pi D_eff)`.
pub fn ball_nose_effective_rpm(
    target_sfm_or_vc_m_min: f64,
    ball_dia: f64,
    axial_doc: f64,
) -> Result<f64, ChipThinningError> {
    let vc = positive(target_sfm_or_vc_m_min, "target_sfm_or_vc_m_min")?;
    let d_eff = ball_nose_effective_diameter(ball_dia, axial_doc)?;
    let num = 1000.0 * vc;
    let den = PI * d_eff;
    // An overflowed intermediate must never reach the quotient: an infinite
    // denominator alone would silently yield 0 rpm, which looks finite.
    let rpm = if num.is_finite() && den.is_finite() {
        num / den
    } else {
        let k = 1000.0 / PI;
        let scaled = vc * k;
        if scaled.is_finite() {
            // Only D_eff is huge: divide last so a small quotient stays normal.
            scaled / d_eff
        } else {
            // vc is huge too: divide first so nothing overflows.
            (vc / d_eff) * k
        }
    };
    finite_output(rpm, "rpm")
}

/// Cusp height left between adjacent ball-nose passes:
/// `h = R - sqrt(R^2 - (s/2)^2)` with `R = D/2`.
///
/// The stepover must be strictly less than the ball diameter.
pub fn scallop_height(ball_dia: f64, stepover: f64) -> Result<f64, ChipThinningError> {
    let d = positive(ball_dia, "ball_dia")?;
    let s = positive(stepover, "stepover")?;
    if s >= d {
        return Err(ChipThinningError::ExceedsDiameter {
            value: s,
            diameter: d,
        });
    }
    // With t = s / D: R - sqrt(R^2 - (s/2)^2) == R t^2 / (1 + sqrt(1 - t^2)).
    // This is free of cancellation for small stepovers and never squares a
    // length, so it neither overflows nor underflows for extreme scales.
    let r = 0.5 * d;
    let t = s / d;
    let root = ((1.0 - t) * (1.0 + t)).sqrt();
    let h = (r * t) * t / (1.0 + root);
    finite_output(h, "scallop_height")
}
