//! Milling feeds and speeds with radial chip thinning and material removal rate (MRR).
//!
//! Computes spindle speed (RPM), surface cutting speed (`Vc`), radial chip
//! thinning factor (CTF), adjusted chip load (`fz_adj`), table feed rate, and
//! material removal rate (MRR) in metric units (millimetres, metres per minute,
//! revolutions per minute).
//!
//! # Formulas
//!
//! - Spindle speed: `n = 1000 * Vc / (pi * D)`
//! - Surface speed: `Vc = pi * D * n / 1000`
//! - Radial chip thinning factor (when `0 < ae < D / 2`):
//!   `CTF = D / (2 * sqrt(D * ae - ae^2))`
//!   and `CTF = 1.0` for `D / 2 <= ae <= D`.
//! - Adjusted chip load: `fz_adj = fz * CTF`
//! - Table feed: `F = min(n, max_rpm) * z * fz_adj`
//! - Material removal rate: `MRR = ae * ap * F`

use std::f64::consts::PI;
use std::fmt;

/// Geometry of a rotating milling cutter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cutter {
    /// Cutting diameter `D` in millimetres (must be finite and positive).
    pub diameter_mm: f64,
    /// Number of cutting flutes `z` (must be at least 1).
    pub flutes: u32,
}

/// Milling cut parameters in metric units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CutParams {
    /// Surface cutting speed `Vc` in metres per minute (finite and positive).
    pub surface_speed_m_min: f64,
    /// Nominal chip load per tooth `fz` in millimetres (finite and positive).
    pub chip_load_mm: f64,
    /// Radial depth of cut `ae` (stepover) in millimetres (`0 < ae <= D`).
    pub radial_depth_mm: f64,
    /// Axial depth of cut `ap` in millimetres (finite and positive).
    pub axial_depth_mm: f64,
}

/// Computed spindle speed, feed rate, chip thinning adjustment, and MRR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedResult {
    /// Spindle speed in revolutions per minute (clamped to `max_rpm`).
    pub rpm: f64,
    /// Linear table feed rate in millimetres per minute.
    pub feed_mm_min: f64,
    /// Radial chip thinning factor (`>= 1.0`; equals `1.0` when `ae >= D / 2`).
    pub chip_thinning_factor: f64,
    /// Effective chip load per tooth `fz * chip_thinning_factor` in millimetres.
    pub adjusted_chip_load_mm: f64,
    /// Material removal rate `ae * ap * feed_mm_min` in cubic millimetres per minute.
    pub mrr_mm3_min: f64,
}

/// Validation or numerical errors from feeds and speeds calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedError {
    /// An input parameter or computed result was `NaN` or infinite.
    NonFinite,
    /// A required positive scalar input was zero or negative.
    NonPositive(&'static str),
    /// Cutter flute count was zero.
    ZeroFlutes,
    /// Radial depth of cut `ae` exceeded cutter diameter `D`.
    RadialDepthExceedsDiameter,
    /// Axial depth of cut `ap` was zero or negative.
    AxialDepthNonPositive,
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite value in feeds and speeds calculation"),
            Self::NonPositive(field) => write!(f, "input `{field}` must be strictly positive"),
            Self::ZeroFlutes => write!(f, "cutter flute count must be at least 1"),
            Self::RadialDepthExceedsDiameter => {
                write!(f, "radial depth of cut exceeds cutter diameter")
            }
            Self::AxialDepthNonPositive => {
                write!(f, "axial depth of cut must be strictly positive")
            }
        }
    }
}

impl std::error::Error for FeedError {}

/// Compute spindle speed (RPM) from surface cutting speed `Vc` (m/min) and
/// cutter diameter `D` (mm): `1000 * Vc / (pi * D)`.
pub fn rpm(surface_speed_m_min: f64, diameter_mm: f64) -> Result<f64, FeedError> {
    if !surface_speed_m_min.is_finite() || !diameter_mm.is_finite() {
        return Err(FeedError::NonFinite);
    }
    if surface_speed_m_min <= 0.0 {
        return Err(FeedError::NonPositive("surface_speed_m_min"));
    }
    if diameter_mm <= 0.0 {
        return Err(FeedError::NonPositive("diameter_mm"));
    }

    let mut result = (1000.0 * surface_speed_m_min) / (PI * diameter_mm);
    if !result.is_finite() {
        // Retry in factored order to avoid avoidable intermediate overflow when
        // both inputs are very large and comparable in magnitude.
        result = (surface_speed_m_min / diameter_mm) * (1000.0 / PI);
    }
    if !result.is_finite() {
        return Err(FeedError::NonFinite);
    }
    Ok(result)
}

/// Compute surface cutting speed `Vc` (m/min) from spindle speed (RPM) and
/// cutter diameter `D` (mm): `pi * D * rpm / 1000`.
pub fn surface_speed(rpm: f64, diameter_mm: f64) -> Result<f64, FeedError> {
    if !rpm.is_finite() || !diameter_mm.is_finite() {
        return Err(FeedError::NonFinite);
    }
    if rpm <= 0.0 {
        return Err(FeedError::NonPositive("rpm"));
    }
    if diameter_mm <= 0.0 {
        return Err(FeedError::NonPositive("diameter_mm"));
    }

    let mut result = (PI * diameter_mm * rpm) / 1000.0;
    if !result.is_finite() {
        result = (rpm / 1000.0) * PI * diameter_mm;
    }
    if !result.is_finite() {
        return Err(FeedError::NonFinite);
    }
    Ok(result)
}

/// Compute the radial chip thinning factor (CTF) for cutter diameter `D` (mm)
/// and radial depth of cut `ae` (mm).
///
/// Returns `D / (2 * sqrt(D * ae - ae^2))` when `ae < D / 2`, and `1.0` when
/// `D / 2 <= ae <= D`.
pub fn chip_thinning_factor(diameter_mm: f64, radial_depth_mm: f64) -> Result<f64, FeedError> {
    if !diameter_mm.is_finite() || !radial_depth_mm.is_finite() {
        return Err(FeedError::NonFinite);
    }
    if diameter_mm <= 0.0 {
        return Err(FeedError::NonPositive("diameter_mm"));
    }
    if radial_depth_mm <= 0.0 {
        return Err(FeedError::NonPositive("radial_depth_mm"));
    }
    if radial_depth_mm > diameter_mm {
        return Err(FeedError::RadialDepthExceedsDiameter);
    }

    if radial_depth_mm >= 0.5 * diameter_mm {
        return Ok(1.0);
    }

    // Evaluate via dimensionless engagement ratio r = ae / D in (0, 0.5):
    //   D / (2 * sqrt(D * ae - ae^2)) = 1 / (2 * sqrt(r * (1 - r))).
    // Using 0.25 - (0.5 - r)^2 for r >= 0.25 avoids cancellation near r = 0.5
    // and guarantees monotonicity up to 1.0 at r = 0.5.
    let r = radial_depth_mm / diameter_mm;
    let ctf = if r == 0.0 {
        // Extreme scale separation where ae / D underflows to 0.0 while
        // 0.5 * sqrt(D / ae) may still be finite.
        0.5 * (diameter_mm.sqrt() / radial_depth_mm.sqrt())
    } else if r >= 0.5 {
        1.0
    } else {
        let radicand = if r >= 0.25 {
            let delta = 0.5 - r;
            0.25 - delta * delta
        } else {
            r * (1.0 - r)
        };
        (1.0 / (2.0 * radicand.sqrt())).max(1.0)
    };

    if !ctf.is_finite() {
        return Err(FeedError::NonFinite);
    }
    Ok(ctf)
}

/// Compute full milling feeds, speeds, radial chip thinning adjustment, and MRR,
/// clamping spindle speed to `max_rpm`.
pub fn compute(c: &Cutter, p: &CutParams, max_rpm: f64) -> Result<FeedResult, FeedError> {
    if !c.diameter_mm.is_finite()
        || !p.surface_speed_m_min.is_finite()
        || !p.chip_load_mm.is_finite()
        || !p.radial_depth_mm.is_finite()
        || !p.axial_depth_mm.is_finite()
        || !max_rpm.is_finite()
    {
        return Err(FeedError::NonFinite);
    }
    if c.diameter_mm <= 0.0 {
        return Err(FeedError::NonPositive("diameter_mm"));
    }
    if c.flutes == 0 {
        return Err(FeedError::ZeroFlutes);
    }
    if p.surface_speed_m_min <= 0.0 {
        return Err(FeedError::NonPositive("surface_speed_m_min"));
    }
    if p.chip_load_mm <= 0.0 {
        return Err(FeedError::NonPositive("chip_load_mm"));
    }
    if p.radial_depth_mm <= 0.0 {
        return Err(FeedError::NonPositive("radial_depth_mm"));
    }
    if p.radial_depth_mm > c.diameter_mm {
        return Err(FeedError::RadialDepthExceedsDiameter);
    }
    if p.axial_depth_mm <= 0.0 {
        return Err(FeedError::AxialDepthNonPositive);
    }
    if max_rpm <= 0.0 {
        return Err(FeedError::NonPositive("max_rpm"));
    }

    let raw_rpm = rpm(p.surface_speed_m_min, c.diameter_mm)?;
    let clamped_rpm = raw_rpm.min(max_rpm);
    let ctf = chip_thinning_factor(c.diameter_mm, p.radial_depth_mm)?;
    let adjusted_chip_load_mm = p.chip_load_mm * ctf;
    let feed_mm_min = clamped_rpm * f64::from(c.flutes) * adjusted_chip_load_mm;
    let mrr_mm3_min = p.radial_depth_mm * p.axial_depth_mm * feed_mm_min;

    if !clamped_rpm.is_finite()
        || !ctf.is_finite()
        || !adjusted_chip_load_mm.is_finite()
        || !feed_mm_min.is_finite()
        || !mrr_mm3_min.is_finite()
    {
        return Err(FeedError::NonFinite);
    }

    Ok(FeedResult {
        rpm: clamped_rpm,
        feed_mm_min,
        chip_thinning_factor: ctf,
        adjusted_chip_load_mm,
        mrr_mm3_min,
    })
}
