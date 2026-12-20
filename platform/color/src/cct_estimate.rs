//! Correlated colour temperature (CCT) estimation, Planckian locus chromaticity,
//! CIE 1960 UCS `(u, v)` transforms, and signed `Duv` distance.
//!
//! Implements:
//! - [`xy_to_cct_mccamy`]: McCamy (1992) cubic polynomial approximation from CIE 1931 `(x, y)`.
//! - [`cct_to_xy_kang`]: Kang et al. (2002) piecewise cubic polynomials for the Planckian locus
//!   over `1667–25000 K`.
//! - [`xy_to_uv1960`] and [`uv1960_to_xy`]: CIE 1931 `(x, y)` <-> CIE 1960 UCS `(u, v)`.
//! - [`duv`]: signed Euclidean distance in CIE 1960 `(u, v)` from the Kang Planckian-locus point
//!   at the McCamy CCT (positive above the locus).
//!
//! All calculations are deterministic, use pure `std` `f64` arithmetic, contain no `unsafe`,
//! validate inputs fail-closed, and never panic.

use std::fmt;

/// Minimum valid correlated colour temperature (in Kelvin) for the Kang et al. (2002) model.
pub const KANG_MIN_CCT: f64 = 1_667.0;

/// Maximum valid correlated colour temperature (in Kelvin) for the Kang et al. (2002) model.
pub const KANG_MAX_CCT: f64 = 25_000.0;

/// Threshold below which denominators are treated as singular.
const SINGULAR_EPSILON: f64 = 1e-12;

/// Tolerance for tiny floating-point overshoot on the `x + y = 1` boundary in `uv1960_to_xy`.
const GAMUT_ROUNDTRIP_EPSILON: f64 = 1e-12;

/// Errors returned by CCT estimation, Planckian-locus, and CIE 1960 UCS transforms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CctError {
    /// One or more inputs (or an intermediate result) were `NaN` or `±Inf`.
    NonFinite,
    /// Chromaticity lies outside the valid CIE 1931 triangle (`x > 0`, `y > 0`, `x + y <= 1`).
    OutOfGamut,
    /// Correlated colour temperature lies outside the valid Kang range (`1667–25000 K`).
    CctOutOfRange { cct: f64 },
    /// Encountered a near-zero denominator (McCamy `|0.1858 - y| < 1e-12` or singular `uv` transform).
    Singular,
}

impl fmt::Display for CctError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite chromaticity or temperature input"),
            Self::OutOfGamut => {
                write!(
                    f,
                    "chromaticity out of gamut (requires x > 0, y > 0, x + y <= 1)"
                )
            }
            Self::CctOutOfRange { cct } => write!(
                f,
                "correlated colour temperature {cct} K out of valid range [{KANG_MIN_CCT}, {KANG_MAX_CCT}] K"
            ),
            Self::Singular => write!(f, "singular denominator in chromaticity transform"),
        }
    }
}

impl std::error::Error for CctError {}

#[inline]
fn validate_xy(x: f64, y: f64) -> Result<(), CctError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(CctError::NonFinite);
    }
    if x <= 0.0 || y <= 0.0 || x + y > 1.0 {
        return Err(CctError::OutOfGamut);
    }
    Ok(())
}

/// Evaluates Kang et al. (2002) `(x, y)` along with `(dx/ds, dy/ds)` where `s = 1000 / cct`.
///
/// Because `ds/d(-cct) = 1000 / cct^2 > 0`, `(dx/ds, dy/ds)` points strictly in the direction of
/// decreasing CCT (increasing `x` and increasing CIE 1960 `u`).
#[inline]
fn kang_xy_and_tangent(cct: f64) -> Result<(f64, f64, f64, f64), CctError> {
    if !cct.is_finite() {
        return Err(CctError::NonFinite);
    }
    if !(KANG_MIN_CCT..=KANG_MAX_CCT).contains(&cct) {
        return Err(CctError::CctOutOfRange { cct });
    }

    let s = 1_000.0 / cct;
    let (x, dx_ds) = if cct <= 4_000.0 {
        let x = ((-0.266_123_9 * s - 0.234_358_9) * s + 0.877_695_6) * s + 0.179_910;
        let dx_ds = (-3.0 * 0.266_123_9 * s - 2.0 * 0.234_358_9) * s + 0.877_695_6;
        (x, dx_ds)
    } else {
        let x = ((-3.025_846_9 * s + 2.107_037_9) * s + 0.222_634_7) * s + 0.240_390;
        let dx_ds = (-3.0 * 3.025_846_9 * s + 2.0 * 2.107_037_9) * s + 0.222_634_7;
        (x, dx_ds)
    };

    let (y, dy_dx) = if cct <= 2_222.0 {
        let y = ((-1.106_381_4 * x - 1.348_110_20) * x + 2.185_558_32) * x - 0.202_196_83;
        let dy_dx = (-3.0 * 1.106_381_4 * x - 2.0 * 1.348_110_20) * x + 2.185_558_32;
        (y, dy_dx)
    } else if cct <= 4_000.0 {
        let y = ((-0.954_947_6 * x - 1.374_185_93) * x + 2.091_370_15) * x - 0.167_488_67;
        let dy_dx = (-3.0 * 0.954_947_6 * x - 2.0 * 1.374_185_93) * x + 2.091_370_15;
        (y, dy_dx)
    } else {
        let y = ((3.081_758_0 * x - 5.873_386_70) * x + 3.751_129_97) * x - 0.370_014_83;
        let dy_dx = (3.0 * 3.081_758_0 * x - 2.0 * 5.873_386_70) * x + 3.751_129_97;
        (y, dy_dx)
    };

    let dy_ds = dy_dx * dx_ds;
    Ok((x, y, dx_ds, dy_ds))
}

/// Estimates correlated colour temperature (in Kelvin) from CIE 1931 `(x, y)` chromaticity
/// using McCamy's (1992) cubic polynomial:
///
/// - `n = (x - 0.3320) / (0.1858 - y)`
/// - `CCT = 449 n³ + 3525 n² + 6823.3 n + 5520.33`
///
/// # Errors
/// - [`CctError::NonFinite`] if `x` or `y` is non-finite (or the polynomial overflows).
/// - [`CctError::OutOfGamut`] if `x <= 0`, `y <= 0`, or `x + y > 1`.
/// - [`CctError::Singular`] if `|0.1858 - y| < 1e-12`.
pub fn xy_to_cct_mccamy(x: f64, y: f64) -> Result<f64, CctError> {
    validate_xy(x, y)?;

    let denom = 0.1858 - y;
    if denom.abs() < SINGULAR_EPSILON {
        return Err(CctError::Singular);
    }

    let n = (x - 0.3320) / denom;
    let cct = ((449.0 * n + 3_525.0) * n + 6_823.3) * n + 5_520.33;
    if !cct.is_finite() {
        return Err(CctError::NonFinite);
    }

    Ok(cct)
}

/// Computes CIE 1931 `(x, y)` chromaticity on the Planckian locus for a given correlated
/// colour temperature `cct` (in Kelvin) using the Kang et al. (2002) piecewise cubic polynomials.
///
/// Valid over `1667 K <= cct <= 25000 K`.
///
/// # Errors
/// - [`CctError::NonFinite`] if `cct` is `NaN` or infinite.
/// - [`CctError::CctOutOfRange`] if `cct < 1667.0` or `cct > 25000.0`.
pub fn cct_to_xy_kang(cct: f64) -> Result<(f64, f64), CctError> {
    let (x, y, _, _) = kang_xy_and_tangent(cct)?;
    Ok((x, y))
}

/// Converts CIE 1931 `(x, y)` chromaticity to CIE 1960 UCS `(u, v)`:
///
/// - `u = 4x / (-2x + 12y + 3)`
/// - `v = 6y / (-2x + 12y + 3)`
///
/// # Errors
/// - [`CctError::NonFinite`] if `x` or `y` is non-finite.
/// - [`CctError::OutOfGamut`] if `x <= 0`, `y <= 0`, or `x + y > 1`.
/// - [`CctError::Singular`] if `|-2x + 12y + 3| < 1e-12`.
pub fn xy_to_uv1960(x: f64, y: f64) -> Result<(f64, f64), CctError> {
    validate_xy(x, y)?;

    let denom = -2.0 * x + 12.0 * y + 3.0;
    if denom.abs() < SINGULAR_EPSILON {
        return Err(CctError::Singular);
    }

    let u = (4.0 * x) / denom;
    let v = (6.0 * y) / denom;
    if !u.is_finite() || !v.is_finite() {
        return Err(CctError::NonFinite);
    }

    Ok((u, v))
}

/// Converts CIE 1960 UCS `(u, v)` chromaticity back to CIE 1931 `(x, y)`:
///
/// - `x = 3u / (2u - 8v + 4)`
/// - `y = 2v / (2u - 8v + 4)`
///
/// # Errors
/// - [`CctError::NonFinite`] if `u` or `v` is non-finite.
/// - [`CctError::Singular`] if `|2u - 8v + 4| < 1e-12`.
/// - [`CctError::OutOfGamut`] if the resulting `(x, y)` lies outside `x > 0`, `y > 0`, `x + y <= 1`.
pub fn uv1960_to_xy(u: f64, v: f64) -> Result<(f64, f64), CctError> {
    if !u.is_finite() || !v.is_finite() {
        return Err(CctError::NonFinite);
    }

    let denom = 2.0 * u - 8.0 * v + 4.0;
    if denom.abs() < SINGULAR_EPSILON {
        return Err(CctError::Singular);
    }

    let mut x = (3.0 * u) / denom;
    let mut y = (2.0 * v) / denom;
    if !x.is_finite() || !y.is_finite() {
        return Err(CctError::NonFinite);
    }

    let sum = x + y;
    if x <= 0.0 || y <= 0.0 || sum > 1.0 + GAMUT_ROUNDTRIP_EPSILON {
        return Err(CctError::OutOfGamut);
    }
    if sum > 1.0 {
        x /= sum;
        y = 1.0 - x;
    }

    Ok((x, y))
}

/// Computes signed `Duv`: the Euclidean distance in CIE 1960 UCS `(u, v)` between `(x, y)`
/// and the Kang Planckian-locus point at its McCamy CCT.
///
/// Positive values lie above the Planckian locus (toward green); negative values lie below
/// (toward magenta/purple).
///
/// # Errors
/// - [`CctError::NonFinite`], [`CctError::OutOfGamut`], [`CctError::Singular`], or
///   [`CctError::CctOutOfRange`] propagated from [`xy_to_cct_mccamy`], [`cct_to_xy_kang`],
///   and [`xy_to_uv1960`].
pub fn duv(x: f64, y: f64) -> Result<f64, CctError> {
    let cct = xy_to_cct_mccamy(x, y)?;
    let (locus_x, locus_y, dx_ds, dy_ds) = kang_xy_and_tangent(cct)?;

    let (u, v) = xy_to_uv1960(x, y)?;
    let (u0, v0) = xy_to_uv1960(locus_x, locus_y)?;

    let du = u - u0;
    let dv = v - v0;
    let dist = du.hypot(dv);

    // Tangent vector in CIE 1960 (u, v) along decreasing CCT (increasing u), scaled by D^2 > 0:
    //   du/dx = (48y + 12) / D^2,  du/dy = -48x / D^2
    //   dv/dx = 12y / D^2,         dv/dy = (-12x + 18) / D^2
    // Rotating (tu, tv) by +90° yields the upward normal (-tv, tu) with tu > 0 on [1667, 25000] K.
    let tu = (48.0 * locus_y + 12.0) * dx_ds - 48.0 * locus_x * dy_ds;
    let tv = 12.0 * locus_y * dx_ds + (-12.0 * locus_x + 18.0) * dy_ds;
    let signed_normal_proj = tu * dv - tv * du;

    if signed_normal_proj >= 0.0 {
        Ok(dist)
    } else {
        Ok(-dist)
    }
}
