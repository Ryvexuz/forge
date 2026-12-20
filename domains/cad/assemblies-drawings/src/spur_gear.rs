//! Metric involute spur gear geometry and contact ratio analysis.
//!
//! Models standard (unshifted) external metric spur gears parameterized by
//! module `m`, tooth count `z`, pressure angle `α` (degrees), addendum
//! coefficient `h_a`, and dedendum coefficient `h_f`.
//!
//! # Scope
//!
//! This module supports **standard (unshifted) external metric spur gears
//! only**. Profile shift (addendum modification coefficient `x`), internal
//! gears, helical gears, and backlash allowances are out of scope.
//!
//! All calculations use pure `f64` arithmetic, are deterministic across
//! platforms, and fail closed on invalid input.

use std::f64::consts::PI;
use std::fmt;

/// Minimum allowed tooth count for a valid [`SpurGear`].
const MIN_TEETH: u32 = 3;

/// Standard metric pressure angle in degrees.
const STANDARD_PRESSURE_ANGLE_DEG: f64 = 20.0;

/// Standard metric addendum coefficient (`h_a`).
const STANDARD_ADDENDUM_COEFF: f64 = 1.0;

/// Standard metric dedendum coefficient (`h_f`).
const STANDARD_DEDENDUM_COEFF: f64 = 1.25;

/// Exclusive upper bound for pressure angle in degrees.
const MAX_PRESSURE_ANGLE_DEG: f64 = 45.0;

/// Maximum allowed relative mismatch between pinion and gear modules.
const MODULE_REL_TOL: f64 = 1e-12;

/// Errors returned by spur gear validation and meshing checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GearError {
    /// An input or derived value is `NaN` or infinite.
    NonFinite(&'static str),
    /// A strictly positive input value is zero or negative.
    NonPositive(&'static str),
    /// The tooth count is below the allowed minimum.
    TooFewTeeth {
        /// Supplied tooth count.
        teeth: u32,
        /// Minimum allowed tooth count.
        min: u32,
    },
    /// Pressure angle in degrees is outside the open interval `(0°, 45°)`.
    PressureAngleOutOfRange(f64),
    /// Pinion and gear modules differ by more than `1e-12` relative.
    ModuleMismatch,
    /// Pinion and gear pressure angles are not equal.
    PressureAngleMismatch,
    /// A gear has fewer teeth than required to avoid undercut interference.
    Interference {
        /// Actual tooth count of the gear.
        teeth: u32,
        /// Minimum tooth count required to avoid undercut.
        min_teeth: u32,
    },
}

impl fmt::Display for GearError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(field) => write!(f, "non-finite value for `{field}`"),
            Self::NonPositive(field) => write!(f, "`{field}` must be strictly positive"),
            Self::TooFewTeeth { teeth, min } => {
                write!(f, "tooth count {teeth} is below minimum {min}")
            }
            Self::PressureAngleOutOfRange(angle) => {
                write!(f, "pressure angle {angle} deg is outside (0, 45)")
            }
            Self::ModuleMismatch => {
                write!(
                    f,
                    "pinion and gear modules differ by more than {MODULE_REL_TOL:e} relative"
                )
            }
            Self::PressureAngleMismatch => {
                write!(f, "pinion and gear pressure angles do not match")
            }
            Self::Interference { teeth, min_teeth } => {
                write!(
                    f,
                    "undercut interference: {teeth} teeth is below minimum {min_teeth}"
                )
            }
        }
    }
}

impl std::error::Error for GearError {}

/// Validated specification for a standard (unshifted) metric spur gear.
///
/// Profile shift (addendum modification) is out of scope.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpurGear {
    module: f64,
    teeth: u32,
    pressure_angle_deg: f64,
    addendum_coeff: f64,
    dedendum_coeff: f64,
}

impl SpurGear {
    /// Creates a validated metric spur gear.
    ///
    /// Validation rules:
    /// - `module`, `pressure_angle_deg`, `addendum_coeff`, and `dedendum_coeff`
    ///   must be finite.
    /// - `module`, `addendum_coeff`, and `dedendum_coeff` must be strictly
    ///   positive.
    /// - `teeth` must be at least `3`.
    /// - `pressure_angle_deg` must lie strictly within `(0.0, 45.0)`.
    /// - Derived pitch and tip diameters must be finite, and the derived root
    ///   diameter must be finite and strictly positive.
    pub fn new(
        module: f64,
        teeth: u32,
        pressure_angle_deg: f64,
        addendum_coeff: f64,
        dedendum_coeff: f64,
    ) -> Result<Self, GearError> {
        validate_positive_finite(module, "module")?;
        if teeth < MIN_TEETH {
            return Err(GearError::TooFewTeeth {
                teeth,
                min: MIN_TEETH,
            });
        }
        if !pressure_angle_deg.is_finite() {
            return Err(GearError::NonFinite("pressure_angle_deg"));
        }
        if pressure_angle_deg <= 0.0 || pressure_angle_deg >= MAX_PRESSURE_ANGLE_DEG {
            return Err(GearError::PressureAngleOutOfRange(pressure_angle_deg));
        }
        validate_positive_finite(addendum_coeff, "addendum_coeff")?;
        validate_positive_finite(dedendum_coeff, "dedendum_coeff")?;

        let gear = Self {
            module,
            teeth,
            pressure_angle_deg,
            addendum_coeff,
            dedendum_coeff,
        };

        if !gear.pitch_diameter().is_finite() {
            return Err(GearError::NonFinite("pitch_diameter"));
        }
        if !gear.tip_diameter().is_finite() {
            return Err(GearError::NonFinite("tip_diameter"));
        }
        if !gear.root_diameter().is_finite() {
            return Err(GearError::NonFinite("root_diameter"));
        }
        if gear.root_diameter() <= 0.0 {
            return Err(GearError::NonPositive("root_diameter"));
        }

        Ok(gear)
    }

    /// Creates a standard ISO metric spur gear (`α = 20°`, `h_a = 1.0`, `h_f = 1.25`).
    pub fn standard(module: f64, teeth: u32) -> Result<Self, GearError> {
        Self::new(
            module,
            teeth,
            STANDARD_PRESSURE_ANGLE_DEG,
            STANDARD_ADDENDUM_COEFF,
            STANDARD_DEDENDUM_COEFF,
        )
    }

    /// Gear module `m` (mm).
    pub fn module(&self) -> f64 {
        self.module
    }

    /// Number of teeth `z`.
    pub fn teeth(&self) -> u32 {
        self.teeth
    }

    /// Pressure angle `α` (degrees).
    pub fn pressure_angle_deg(&self) -> f64 {
        self.pressure_angle_deg
    }

    /// Addendum coefficient `h_a`.
    pub fn addendum_coeff(&self) -> f64 {
        self.addendum_coeff
    }

    /// Dedendum coefficient `h_f`.
    pub fn dedendum_coeff(&self) -> f64 {
        self.dedendum_coeff
    }

    /// Pitch circle diameter `d = m · z`.
    pub fn pitch_diameter(&self) -> f64 {
        self.module * f64::from(self.teeth)
    }

    /// Base circle diameter `d_b = d · cos(α)`.
    pub fn base_diameter(&self) -> f64 {
        self.pitch_diameter() * self.pressure_angle_deg.to_radians().cos()
    }

    /// Tip (addendum) circle diameter `d_a = d + 2 · h_a · m`.
    pub fn tip_diameter(&self) -> f64 {
        self.pitch_diameter() + 2.0 * self.addendum_coeff * self.module
    }

    /// Root (dedendum) circle diameter `d_f = d - 2 · h_f · m`.
    pub fn root_diameter(&self) -> f64 {
        self.pitch_diameter() - 2.0 * self.dedendum_coeff * self.module
    }

    /// Circular pitch `p = π · m`.
    pub fn circular_pitch(&self) -> f64 {
        PI * self.module
    }

    /// Base pitch `p_b = π · m · cos(α)`.
    pub fn base_pitch(&self) -> f64 {
        PI * self.module * self.pressure_angle_deg.to_radians().cos()
    }

    /// Circular tooth thickness on the pitch circle `s = π · m / 2`.
    pub fn tooth_thickness_pitch(&self) -> f64 {
        PI * self.module * 0.5
    }

    /// Minimum number of teeth required to avoid undercut interference when
    /// meshing with a standard rack: `ceil(2 · h_a / sin²(α))`.
    pub fn min_teeth_no_undercut(&self) -> u32 {
        let sin_a = self.pressure_angle_deg.to_radians().sin();
        (2.0 * self.addendum_coeff / (sin_a * sin_a)).ceil() as u32
    }
}

/// A validated meshing pair of unshifted external metric spur gears.
///
/// Profile shift is out of scope; center distance is the standard nominal
/// distance `m · (z_1 + z_2) / 2`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GearPair {
    pinion: SpurGear,
    gear: SpurGear,
}

impl GearPair {
    /// Creates a validated meshing pair from a pinion and mating gear.
    ///
    /// Modules must agree within `1e-12` relative, pressure angles must be
    /// equal, and the derived center distance and contact ratio must be finite.
    pub fn new(pinion: SpurGear, gear: SpurGear) -> Result<Self, GearError> {
        let max_mod = pinion.module.max(gear.module);
        if (pinion.module - gear.module).abs() > MODULE_REL_TOL * max_mod {
            return Err(GearError::ModuleMismatch);
        }
        if pinion.pressure_angle_deg != gear.pressure_angle_deg {
            return Err(GearError::PressureAngleMismatch);
        }

        let pair = Self { pinion, gear };
        if !pair.center_distance().is_finite() {
            return Err(GearError::NonFinite("center_distance"));
        }
        if !pair.contact_ratio().is_finite() {
            return Err(GearError::NonFinite("contact_ratio"));
        }
        Ok(pair)
    }

    /// Reference to the pinion (first gear).
    pub fn pinion(&self) -> &SpurGear {
        &self.pinion
    }

    /// Reference to the mating gear (second gear).
    pub fn gear(&self) -> &SpurGear {
        &self.gear
    }

    /// Standard center distance `a = m · (z_1 + z_2) / 2`.
    pub fn center_distance(&self) -> f64 {
        let m = self.effective_module();
        let z_sum = f64::from(self.pinion.teeth) + f64::from(self.gear.teeth);
        m * z_sum * 0.5
    }

    /// Gear ratio `u = z_2 / z_1`.
    pub fn ratio(&self) -> f64 {
        f64::from(self.gear.teeth) / f64::from(self.pinion.teeth)
    }

    /// Transverse contact ratio:
    ///
    /// `ε_α = [sqrt(r_a1² - r_b1²) + sqrt(r_a2² - r_b2²) - a · sin(α)] / (π · m · cos(α))`
    ///
    /// Evaluated in algebraically rationalized, module-normalized form to avoid
    /// catastrophic cancellation for very large tooth counts (rack limit) and
    /// overflow at extreme module scales.
    pub fn contact_ratio(&self) -> f64 {
        let alpha = self.pinion.pressure_angle_deg.to_radians();
        let sin_a = alpha.sin();
        let cos_a = alpha.cos();
        let m_eff = self.effective_module();

        let pinion_term =
            approach_recess_normalized(&self.pinion, sin_a, cos_a) * (self.pinion.module / m_eff);
        let gear_term =
            approach_recess_normalized(&self.gear, sin_a, cos_a) * (self.gear.module / m_eff);

        (pinion_term + gear_term) / (PI * cos_a)
    }

    /// Checks both gears for undercut interference against their minimum
    /// undercut-free tooth count.
    ///
    /// Returns [`GearError::Interference`] for the pinion first if it fails,
    /// otherwise for the gear if it fails.
    pub fn check_undercut(&self) -> Result<(), GearError> {
        let pinion_min = self.pinion.min_teeth_no_undercut();
        if self.pinion.teeth < pinion_min {
            return Err(GearError::Interference {
                teeth: self.pinion.teeth,
                min_teeth: pinion_min,
            });
        }
        let gear_min = self.gear.min_teeth_no_undercut();
        if self.gear.teeth < gear_min {
            return Err(GearError::Interference {
                teeth: self.gear.teeth,
                min_teeth: gear_min,
            });
        }
        Ok(())
    }

    fn effective_module(&self) -> f64 {
        if self.pinion.module == self.gear.module {
            self.pinion.module
        } else {
            0.5 * self.pinion.module + 0.5 * self.gear.module
        }
    }
}

fn validate_positive_finite(value: f64, field: &'static str) -> Result<(), GearError> {
    if !value.is_finite() {
        return Err(GearError::NonFinite(field));
    }
    if value <= 0.0 {
        return Err(GearError::NonPositive(field));
    }
    Ok(())
}

/// Computes `(sqrt(r_a² - r_b²) - r · sin(α)) / m` in rationalized form:
/// `h_a · (z + h_a) / (sqrt((r_a/m - r_b/m) · (r_a/m + r_b/m)) + (r/m) · sin(α))`.
fn approach_recess_normalized(gear: &SpurGear, sin_a: f64, cos_a: f64) -> f64 {
    let z = f64::from(gear.teeth);
    let ha = gear.addendum_coeff;
    let r = 0.5 * z;
    let ra = r + ha;
    let rb = r * cos_a;
    let rad = ((ra - rb) * (ra + rb)).max(0.0).sqrt();
    (ha * (z + ha)) / (rad + r * sin_a)
}
