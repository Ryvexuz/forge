//! IEC 60063 E-series preferred value tables and logarithmic snapping.
//!
//! Mantissas are stored as literal integer tables in units of `1/100`
//! (`100` represents `1.00`, `470` represents `4.70`, `988` represents `9.88`).
//! Both the historic coarse series (`E3`–`E24`) and the precision series
//! (`E48`–`E192`, including the official IEC 60063 `9.20` entry in `E192`)
//! are hard-coded rather than derived at runtime.

use std::fmt;

/// Minimum supported positive input value (inclusive).
const MIN_VALUE: f64 = 1e-15;

/// Maximum supported positive input value (inclusive).
const MAX_VALUE: f64 = 1e15;

/// Minimum supported integer decade exponent for [`decade_values`].
const MIN_DECADE_EXP: i32 = -15;

/// Maximum supported integer decade exponent for [`decade_values`].
const MAX_DECADE_EXP: i32 = 15;

/// Relative tolerance used by [`floor_value`] and [`ceil_value`] so values
/// within floating-point rounding of a preferred number snap onto it.
const BOUND_REL_TOL: f64 = 1e-9;

/// Relative tolerance used when detecting exact geometric-mean ties in
/// [`nearest`] so minor floating-point error in callers' midpoints resolves
/// deterministically to the lower preferred value.
const TIE_REL_TOL: f64 = 1e-13;

/// IEC 60063 E3 preferred mantissas (in units of 1/100).
const E3_MANTISSAS: [u16; 3] = [100, 220, 470];

/// IEC 60063 E6 preferred mantissas (in units of 1/100).
const E6_MANTISSAS: [u16; 6] = [100, 150, 220, 330, 470, 680];

/// IEC 60063 E12 preferred mantissas (in units of 1/100).
const E12_MANTISSAS: [u16; 12] = [100, 120, 150, 180, 220, 270, 330, 390, 470, 560, 680, 820];

/// IEC 60063 E24 preferred mantissas (in units of 1/100, historic table).
const E24_MANTISSAS: [u16; 24] = [
    100, 110, 120, 130, 150, 160, 180, 200, 220, 240, 270, 300, 330, 360, 390, 430, 470, 510, 560,
    620, 680, 750, 820, 910,
];

/// IEC 60063 E48 preferred mantissas (in units of 1/100).
const E48_MANTISSAS: [u16; 48] = [
    100, 105, 110, 115, 121, 127, 133, 140, 147, 154, 162, 169, 178, 187, 196, 205, 215, 226, 237,
    249, 261, 274, 287, 301, 316, 332, 348, 365, 383, 402, 422, 442, 464, 487, 511, 536, 562, 590,
    619, 649, 681, 715, 750, 787, 825, 866, 909, 953,
];

/// IEC 60063 E96 preferred mantissas (in units of 1/100).
const E96_MANTISSAS: [u16; 96] = [
    100, 102, 105, 107, 110, 113, 115, 118, 121, 124, 127, 130, 133, 137, 140, 143, 147, 150, 154,
    158, 162, 165, 169, 174, 178, 182, 187, 191, 196, 200, 205, 210, 215, 221, 226, 232, 237, 243,
    249, 255, 261, 267, 274, 280, 287, 294, 301, 309, 316, 324, 332, 340, 348, 357, 365, 374, 383,
    392, 402, 412, 422, 432, 442, 453, 464, 475, 487, 499, 511, 523, 536, 549, 562, 576, 590, 604,
    619, 634, 649, 665, 681, 698, 715, 732, 750, 768, 787, 806, 825, 845, 866, 887, 909, 931, 953,
    976,
];

/// IEC 60063 E192 preferred mantissas (in units of 1/100).
///
/// Note: index 185 is `920` (9.20) per the official IEC 60063 table, rather
/// than the formula-rounded `919`.
const E192_MANTISSAS: [u16; 192] = [
    100, 101, 102, 104, 105, 106, 107, 109, 110, 111, 113, 114, 115, 117, 118, 120, 121, 123, 124,
    126, 127, 129, 130, 132, 133, 135, 137, 138, 140, 142, 143, 145, 147, 149, 150, 152, 154, 156,
    158, 160, 162, 164, 165, 167, 169, 172, 174, 176, 178, 180, 182, 184, 187, 189, 191, 193, 196,
    198, 200, 203, 205, 208, 210, 213, 215, 218, 221, 223, 226, 229, 232, 234, 237, 240, 243, 246,
    249, 252, 255, 258, 261, 264, 267, 271, 274, 277, 280, 284, 287, 291, 294, 298, 301, 305, 309,
    312, 316, 320, 324, 328, 332, 336, 340, 344, 348, 352, 357, 361, 365, 370, 374, 379, 383, 388,
    392, 397, 402, 407, 412, 417, 422, 427, 432, 437, 442, 448, 453, 459, 464, 470, 475, 481, 487,
    493, 499, 505, 511, 517, 523, 530, 536, 542, 549, 556, 562, 569, 576, 583, 590, 597, 604, 612,
    619, 626, 634, 642, 649, 657, 665, 673, 681, 690, 698, 706, 715, 723, 732, 741, 750, 759, 768,
    777, 787, 796, 806, 816, 825, 835, 845, 856, 866, 876, 887, 898, 909, 920, 931, 942, 953, 965,
    976, 988,
];

/// Standard IEC 60063 E-series preferred number sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ESeries {
    /// 3 values per decade (nominal 40% tolerance display convention).
    E3,
    /// 6 values per decade (20% tolerance).
    E6,
    /// 12 values per decade (10% tolerance).
    E12,
    /// 24 values per decade (5% tolerance).
    E24,
    /// 48 values per decade (2% tolerance).
    E48,
    /// 96 values per decade (1% tolerance).
    E96,
    /// 192 values per decade (0.5% tolerance).
    E192,
}

impl ESeries {
    /// Returns the number of preferred values per decade in this series.
    pub const fn count(self) -> usize {
        self.mantissas().len()
    }

    /// Returns the hard-coded IEC 60063 mantissa table in units of `1/100`.
    pub const fn mantissas(self) -> &'static [u16] {
        match self {
            Self::E3 => &E3_MANTISSAS,
            Self::E6 => &E6_MANTISSAS,
            Self::E12 => &E12_MANTISSAS,
            Self::E24 => &E24_MANTISSAS,
            Self::E48 => &E48_MANTISSAS,
            Self::E96 => &E96_MANTISSAS,
            Self::E192 => &E192_MANTISSAS,
        }
    }
}

/// Validation errors returned by E-series snapping and table scaling functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ESeriesError {
    /// The input value was `NaN` or infinite.
    NonFinite,
    /// The input value was zero or negative.
    NonPositive,
    /// The input value (or requested decade scale) fell outside `[1e-15, 1e15]`.
    OutOfRange(f64),
}

impl fmt::Display for ESeriesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "value must be finite"),
            Self::NonPositive => write!(f, "value must be strictly positive"),
            Self::OutOfRange(v) => {
                write!(f, "value {v} is outside supported range [1e-15, 1e15]")
            }
        }
    }
}

impl std::error::Error for ESeriesError {}

fn validate_value(value: f64) -> Result<(), ESeriesError> {
    if !value.is_finite() {
        return Err(ESeriesError::NonFinite);
    }
    if value <= 0.0 {
        return Err(ESeriesError::NonPositive);
    }
    if !(MIN_VALUE..=MAX_VALUE).contains(&value) {
        return Err(ESeriesError::OutOfRange(value));
    }
    Ok(())
}

/// Scales an integer mantissa (`100..=999`, representing `m / 100`) by `10^decade_exp`.
///
/// Because every power of ten from `10^0` through `10^22` is exact in IEEE 754 `f64`
/// (and `m` is an exact small integer), using multiplication for `decade_exp >= 2`
/// and division for `decade_exp < 2` performs at most one rounding step across
/// the full supported exponent range `[-15, 15]`.
fn scale_mantissa(mantissa: u16, decade_exp: i32) -> f64 {
    let m = f64::from(mantissa);
    if decade_exp >= 2 {
        m * 10_f64.powi(decade_exp - 2)
    } else {
        m / 10_f64.powi(2 - decade_exp)
    }
}

/// Computes the integer decade exponent `e` such that `10^e <= value < 10^(e + 1)`.
///
/// Starts from `value.log10().floor()` and corrects in either direction so
/// boundary values like `1000.0` land in the exact decade despite `log10`
/// floating-point rounding.
fn decade_exponent(value: f64) -> i32 {
    let mut exp = value.log10().floor() as i32;
    while value >= scale_mantissa(100, exp + 1) {
        exp += 1;
    }
    while value < scale_mantissa(100, exp) {
        exp -= 1;
    }
    exp
}

/// Returns the adjacent pair `(lo, hi)` of preferred values enclosing `value`,
/// wrapping into the next decade when `value` exceeds the largest mantissa.
fn bracket(series: ESeries, value: f64) -> (f64, f64) {
    let exp = decade_exponent(value);
    let table = series.mantissas();
    for i in 0..table.len() {
        let lo = scale_mantissa(table[i], exp);
        let hi = if i + 1 < table.len() {
            scale_mantissa(table[i + 1], exp)
        } else {
            scale_mantissa(table[0], exp + 1)
        };
        if value <= hi {
            return (lo, hi);
        }
    }
    (
        scale_mantissa(table[table.len() - 1], exp),
        scale_mantissa(table[0], exp + 1),
    )
}

/// Returns the preferred value in `series` closest to `value` in log space.
///
/// Distance is measured by ratio (`|ln(value / candidate)|`), so the decision
/// threshold between adjacent values `lo` and `hi` is their geometric mean
/// `sqrt(lo * hi)`. Exact ties resolve to `lo`. Handles decade wrap (for
/// example, `9.8` in [`ESeries::E12`] returns `10.0`).
pub fn nearest(series: ESeries, value: f64) -> Result<f64, ESeriesError> {
    validate_value(value)?;
    let (lo, hi) = bracket(series, value);
    let geo_mid = (lo * hi).sqrt();
    if value <= geo_mid * (1.0 + TIE_REL_TOL) {
        Ok(lo)
    } else {
        Ok(hi)
    }
}

/// Returns the largest preferred value in `series` that is `<= value`,
/// allowing a relative tolerance of `1e-9` for floating-point rounding.
pub fn floor_value(series: ESeries, value: f64) -> Result<f64, ESeriesError> {
    validate_value(value)?;
    let (lo, hi) = bracket(series, value);
    if hi <= value * (1.0 + BOUND_REL_TOL) {
        Ok(hi)
    } else {
        Ok(lo)
    }
}

/// Returns the smallest preferred value in `series` that is `>= value`,
/// allowing a relative tolerance of `1e-9` for floating-point rounding.
pub fn ceil_value(series: ESeries, value: f64) -> Result<f64, ESeriesError> {
    validate_value(value)?;
    let (lo, hi) = bracket(series, value);
    if lo >= value * (1.0 - BOUND_REL_TOL) {
        Ok(lo)
    } else {
        Ok(hi)
    }
}

/// Returns all preferred values in `series` scaled to the decade `10^decade_exp`.
///
/// `decade_exp` must be in `-15..=15`; values outside that range return
/// [`ESeriesError::OutOfRange`].
pub fn decade_values(series: ESeries, decade_exp: i32) -> Result<Vec<f64>, ESeriesError> {
    if !(MIN_DECADE_EXP..=MAX_DECADE_EXP).contains(&decade_exp) {
        let offending = if decade_exp > 308 {
            f64::INFINITY
        } else if decade_exp < -324 {
            0.0
        } else {
            10_f64.powi(decade_exp)
        };
        return Err(ESeriesError::OutOfRange(offending));
    }
    Ok(series
        .mantissas()
        .iter()
        .map(|&m| scale_mantissa(m, decade_exp))
        .collect())
}

/// Returns the nominal percentage tolerance associated with `series`.
///
/// `E3` returns `40.0` by IEC display convention; the remaining series return
/// `20.0`, `10.0`, `5.0`, `2.0`, `1.0`, and `0.5`.
pub const fn tolerance_percent(series: ESeries) -> f64 {
    match series {
        ESeries::E3 => 40.0,
        ESeries::E6 => 20.0,
        ESeries::E12 => 10.0,
        ESeries::E24 => 5.0,
        ESeries::E48 => 2.0,
        ESeries::E96 => 1.0,
        ESeries::E192 => 0.5,
    }
}
