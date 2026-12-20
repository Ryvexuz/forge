//! American Wire Gauge (AWG) geometry and DC resistance calculations.
//!
//! Gauges follow the ASTM B258 exponential definition:
//!
//! ```text
//! d_mm(n) = 0.127 * 92^((36 - n) / 39)
//! A_mm2(n) = (pi / 4) * d_mm(n)^2
//! ```
//!
//! where `4/0` (`0000`) is `-3`, `3/0` (`000`) is `-2`, `2/0` (`00`) is `-1`,
//! and `0` (`1/0`) is `0`. Valid gauges span `-3..=40`.

use std::f64::consts::PI;
use std::fmt;
use std::str::FromStr;

/// Minimum supported AWG gauge number (`4/0` / `0000`).
pub const MIN_GAUGE: i32 = -3;

/// Maximum supported AWG gauge number (`40`).
pub const MAX_GAUGE: i32 = 40;

/// Absolute zero in degrees Celsius.
const ABSOLUTE_ZERO_C: f64 = -273.15;

/// Reference temperature in degrees Celsius for conductor resistivity tables.
const REF_TEMP_C: f64 = 20.0;

/// Relative tolerance used when resolving geometric/linear midpoint ties in
/// [`nearest_gauge_for_diameter`] so 0.5-ULP rounding in callers' midpoints
/// resolves deterministically toward the thicker gauge.
const TIE_REL_TOL: f64 = 1e-14;

/// American Wire Gauge number (`4/0 = -3`, `3/0 = -2`, `2/0 = -1`, `0 = 0`, `1..=40`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Awg(pub i32);

impl Awg {
    /// Constructs a validated `Awg` gauge within `-3..=40`.
    pub const fn new(gauge: i32) -> Result<Self, AwgError> {
        if gauge < MIN_GAUGE || gauge > MAX_GAUGE {
            Err(AwgError::OutOfRange)
        } else {
            Ok(Self(gauge))
        }
    }

    /// Returns the numeric gauge value (`-3` for `4/0`).
    pub const fn number(self) -> i32 {
        self.0
    }

    /// Returns `true` if the gauge lies within the valid range `-3..=40`.
    pub const fn is_valid(self) -> bool {
        self.0 >= MIN_GAUGE && self.0 <= MAX_GAUGE
    }

    /// Parses an AWG gauge string.
    ///
    /// Leading and trailing ASCII whitespace is trimmed. Accepted forms:
    /// - `"4/0"` or `"0000"` -> `Awg(-3)`
    /// - `"3/0"` or `"000"` -> `Awg(-2)`
    /// - `"2/0"` or `"00"` -> `Awg(-1)`
    /// - `"1/0"` or `"0"` -> `Awg(0)`
    /// - `"1"` through `"40"` (no sign or leading zeros) -> `Awg(1..=40)`
    ///
    /// Positive integer strings larger than `40` return [`AwgError::OutOfRange`];
    /// all other malformed strings return [`AwgError::Parse`].
    pub fn parse(s: &str) -> Result<Self, AwgError> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(AwgError::Parse);
        }

        match trimmed {
            "4/0" | "0000" => return Ok(Self(-3)),
            "3/0" | "000" => return Ok(Self(-2)),
            "2/0" | "00" => return Ok(Self(-1)),
            "1/0" | "0" => return Ok(Self(0)),
            _ => {}
        }

        if !trimmed.bytes().all(|b| b.is_ascii_digit()) || trimmed.starts_with('0') {
            return Err(AwgError::Parse);
        }

        let n = trimmed.parse::<i32>().map_err(|_| AwgError::OutOfRange)?;
        Self::new(n)
    }
}

impl fmt::Display for Awg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            -3 => f.write_str("4/0"),
            -2 => f.write_str("3/0"),
            -1 => f.write_str("2/0"),
            0 => f.write_str("0"),
            n => write!(f, "{n}"),
        }
    }
}

impl FromStr for Awg {
    type Err = AwgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Conductor material with 20 °C electrical resistivity and temperature coefficient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Conductor {
    /// Annealed copper (IACS): `ρ = 1.724e-8 Ω·m`, `α = 0.00393 /K`.
    Copper,
    /// Electrical-grade aluminum: `ρ = 2.82e-8 Ω·m`, `α = 0.00403 /K`.
    Aluminum,
}

impl Conductor {
    /// Electrical resistivity at 20 °C in ohm-meters (`Ω·m`).
    pub const fn resistivity_20c_ohm_m(self) -> f64 {
        match self {
            Self::Copper => 1.724e-8,
            Self::Aluminum => 2.82e-8,
        }
    }

    /// Linear temperature coefficient of resistance at 20 °C in `1/K`.
    pub const fn temp_coeff_per_k(self) -> f64 {
        match self {
            Self::Copper => 0.00393,
            Self::Aluminum => 0.00403,
        }
    }
}

/// Errors returned by AWG parsing and calculation routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AwgError {
    /// Gauge, temperature, or requested area lies outside the supported range.
    OutOfRange,
    /// A floating-point input or computed value was `NaN` or infinite.
    NonFinite,
    /// A diameter or area input was zero or negative.
    NonPositive,
    /// The input string could not be parsed as a valid AWG designation.
    Parse,
}

impl fmt::Display for AwgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange => f.write_str("value is out of range"),
            Self::NonFinite => f.write_str("value must be finite"),
            Self::NonPositive => f.write_str("value must be positive"),
            Self::Parse => f.write_str("invalid AWG gauge string"),
        }
    }
}

impl std::error::Error for AwgError {}

/// Returns the nominal wire diameter in millimeters: `0.127 * 92^((36 - n) / 39)`.
pub fn diameter_mm(g: Awg) -> f64 {
    let exp = (36.0 - g.0 as f64) / 39.0;
    0.127 * 92.0_f64.powf(exp)
}

/// Returns the nominal circular cross-sectional area in square millimeters.
pub fn area_mm2(g: Awg) -> f64 {
    let d = diameter_mm(g);
    0.25 * PI * d * d
}

/// Computes DC resistance per unit length in ohms per meter (`Ω/m`).
///
/// Uses the linear temperature-coefficient model:
/// `R = ρ_20 * (1 + α * (T - 20)) / A`, where `A` is the cross-sectional area
/// in `m²`.
///
/// Note that the linear approximation is only physically valid around normal
/// operating temperatures; it becomes non-positive at cryogenic temperatures
/// below `20 - 1 / α` °C even though temperatures down to `-273.15` °C are
/// accepted by range validation.
pub fn resistance_ohm_per_m(g: Awg, conductor: Conductor, temp_c: f64) -> Result<f64, AwgError> {
    if !g.is_valid() {
        return Err(AwgError::OutOfRange);
    }
    if !temp_c.is_finite() {
        return Err(AwgError::NonFinite);
    }
    if temp_c < ABSOLUTE_ZERO_C {
        return Err(AwgError::OutOfRange);
    }

    let area_m2 = area_mm2(g) * 1e-6;
    if !area_m2.is_finite() || area_m2 <= 0.0 {
        return Err(AwgError::NonPositive);
    }

    let rho = conductor.resistivity_20c_ohm_m()
        * (1.0 + conductor.temp_coeff_per_k() * (temp_c - REF_TEMP_C));
    let r = rho / area_m2;
    if !r.is_finite() {
        return Err(AwgError::NonFinite);
    }
    Ok(r)
}

/// Returns the AWG gauge in `-3..=40` whose diameter is closest to `d_mm`.
///
/// Exact midpoint ties (within floating-point rounding tolerance) resolve
/// toward the thicker gauge (smaller gauge number / larger diameter).
pub fn nearest_gauge_for_diameter(d_mm: f64) -> Result<Awg, AwgError> {
    if !d_mm.is_finite() {
        return Err(AwgError::NonFinite);
    }
    if d_mm <= 0.0 {
        return Err(AwgError::NonPositive);
    }

    let mut best = Awg(MIN_GAUGE);
    let mut best_diff = (diameter_mm(best) - d_mm).abs();

    for n in (MIN_GAUGE + 1)..=MAX_GAUGE {
        let candidate = Awg(n);
        let diff = (diameter_mm(candidate) - d_mm).abs();
        if diff < best_diff * (1.0 - TIE_REL_TOL) {
            best = candidate;
            best_diff = diff;
        }
    }

    Ok(best)
}

/// Returns the thinnest AWG gauge in `-3..=40` whose cross-sectional area is
/// greater than or equal to `area_mm2`.
///
/// Returns [`AwgError::OutOfRange`] if `area_mm2` exceeds the area of `4/0`
/// (`Awg(-3)`).
pub fn min_gauge_for_area(requested_area_mm2: f64) -> Result<Awg, AwgError> {
    if !requested_area_mm2.is_finite() {
        return Err(AwgError::NonFinite);
    }
    if requested_area_mm2 <= 0.0 {
        return Err(AwgError::NonPositive);
    }

    for n in (MIN_GAUGE..=MAX_GAUGE).rev() {
        let g = Awg(n);
        if area_mm2(g) >= requested_area_mm2 {
            return Ok(g);
        }
    }

    Err(AwgError::OutOfRange)
}
