//! Chromatic adaptation transforms (XYZ Scaling, Von Kries, Bradford, and CAT02).
//!
//! Maps CIE 1931 XYZ tristimulus values from a source adopted white point to a destination
//! adopted white point via the linear diagonal cone-response transform:
//!
//! `M_adapt = M⁻¹ · diag(ρ_dst / ρ_src) · M`
//!
//! where `ρ_src = M · src_white`, `ρ_dst = M · dst_white`, and `M` is the 3×3 cone response
//! matrix selected by [`CatMethod`]. Cone matrices are taken verbatim from Bruce Lindbloom
//! (XYZ Scaling, Von Kries, Bradford) and CIE 159:2004 (CAT02).
//!
//! All calculations are deterministic, use pure `std` `f64` arithmetic, contain no `unsafe`,
//! validate inputs fail-closed, and never panic.

use std::fmt;

/// Row-major 3×3 matrix of `f64` values.
pub type Mat3 = [[f64; 3]; 3];

/// CIE 1931 XYZ tristimulus triple `[X, Y, Z]`.
pub type Xyz = [f64; 3];

/// CIE standard illuminant D65 (2° observer, normalised to `Y = 1`).
pub const D65: Xyz = [0.95047, 1.0, 1.08883];

/// CIE standard illuminant D50 (2° observer, normalised to `Y = 1`).
pub const D50: Xyz = [0.96422, 1.0, 0.82521];

/// CIE standard illuminant A (2° observer, normalised to `Y = 1`).
pub const ILLUM_A: Xyz = [1.09850, 1.0, 0.35585];

/// Threshold below which a 3×3 matrix determinant is treated as singular.
const SINGULAR_DET_EPSILON: f64 = 1e-14;

/// XYZ Scaling cone matrix (identity, Lindbloom).
const XYZ_SCALING_MATRIX: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Von Kries cone response matrix (Hunt–Pointer–Estevez normalised to D65, Lindbloom).
const VON_KRIES_MATRIX: Mat3 = [
    [0.4002400, 0.7076000, -0.0808100],
    [-0.2263000, 1.1653200, 0.0457000],
    [0.0000000, 0.0000000, 0.9182200],
];

/// Bradford sharpened cone response matrix (Lindbloom / ICC v4).
const BRADFORD_MATRIX: Mat3 = [
    [0.8951000, 0.2664000, -0.1614000],
    [-0.7502000, 1.7135000, 0.0367000],
    [0.0389000, -0.0685000, 1.0296000],
];

/// CAT02 chromatic adaptation cone response matrix (CIE 159:2004 / CIECAM02).
const CAT02_MATRIX: Mat3 = [
    [0.7328, 0.4296, -0.1624],
    [-0.7036, 1.6975, 0.0061],
    [0.0030, 0.0136, 0.9834],
];

/// Chromatic adaptation transform method selecting the 3×3 cone response matrix `M`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatMethod {
    /// Direct component-wise XYZ scaling (`M = I`).
    XyzScaling,
    /// Von Kries transform (Lindbloom cone matrix).
    VonKries,
    /// Linear Bradford transform (Lindbloom / ICC v4).
    Bradford,
    /// CIECAM02 CAT02 transform (CIE 159:2004).
    Cat02,
}

/// Errors returned by chromatic adaptation and 3×3 matrix inversion routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatError {
    /// An input or intermediate value was `NaN` or `±Inf`.
    NonFinite,
    /// A white point had a component `<= 0` (including `Y <= 0`) or produced a cone response `<= 0`.
    NonPositiveWhite,
    /// A 3×3 matrix is singular (`|det| < 1e-14`) and cannot be inverted.
    Singular,
}

impl fmt::Display for CatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite input or intermediate value"),
            Self::NonPositiveWhite => {
                write!(
                    f,
                    "white point and its cone responses must be strictly positive"
                )
            }
            Self::Singular => write!(f, "singular 3x3 matrix (|det| < 1e-14)"),
        }
    }
}

impl std::error::Error for CatError {}

/// Returns the 3×3 cone response matrix `M` for the given chromatic adaptation `method`.
#[must_use]
pub const fn cone_matrix(method: CatMethod) -> Mat3 {
    match method {
        CatMethod::XyzScaling => XYZ_SCALING_MATRIX,
        CatMethod::VonKries => VON_KRIES_MATRIX,
        CatMethod::Bradford => BRADFORD_MATRIX,
        CatMethod::Cat02 => CAT02_MATRIX,
    }
}

#[inline]
fn is_xyz_finite(v: Xyz) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn is_mat_finite(m: &Mat3) -> bool {
    m.iter().flatten().all(|v| v.is_finite())
}

#[inline]
fn mat_vec(m: &Mat3, v: Xyz) -> Xyz {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[inline]
fn mat_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0_f64; 3]; 3];
    for (r, out_row) in out.iter_mut().enumerate() {
        for (c, slot) in out_row.iter_mut().enumerate() {
            *slot = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

/// Inverts a row-major 3×3 matrix using the cofactor / adjugate method.
///
/// # Errors
/// - [`CatError::NonFinite`] if any entry of `m` or any intermediate/result value is non-finite.
/// - [`CatError::Singular`] if `|det(m)| < 1e-14`.
pub fn invert3(m: &Mat3) -> Result<Mat3, CatError> {
    if !is_mat_finite(m) {
        return Err(CatError::NonFinite);
    }

    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];

    let c10 = m[0][2] * m[2][1] - m[0][1] * m[2][2];
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = m[0][1] * m[2][0] - m[0][0] * m[2][1];

    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = m[0][2] * m[1][0] - m[0][0] * m[1][2];
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];

    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() {
        return Err(CatError::NonFinite);
    }
    if det.abs() < SINGULAR_DET_EPSILON {
        return Err(CatError::Singular);
    }

    let inv = [
        [c00 / det, c10 / det, c20 / det],
        [c01 / det, c11 / det, c21 / det],
        [c02 / det, c12 / det, c22 / det],
    ];
    if !is_mat_finite(&inv) {
        return Err(CatError::NonFinite);
    }
    Ok(inv)
}

/// Computes the 3×3 chromatic adaptation matrix `M⁻¹ · diag(ρ_dst / ρ_src) · M`
/// mapping CIE XYZ values adapted to `src_white` into CIE XYZ values adapted to `dst_white`.
///
/// # Errors
/// - [`CatError::NonFinite`] if either white point or an intermediate/output value is non-finite.
/// - [`CatError::NonPositiveWhite`] if any component of `src_white` or `dst_white` is `<= 0`,
///   or if any resulting cone response `ρ_src` or `ρ_dst` is `<= 0`.
/// - [`CatError::Singular`] if the cone matrix cannot be inverted.
pub fn adaptation_matrix(
    method: CatMethod,
    src_white: Xyz,
    dst_white: Xyz,
) -> Result<Mat3, CatError> {
    if !is_xyz_finite(src_white) || !is_xyz_finite(dst_white) {
        return Err(CatError::NonFinite);
    }
    if src_white[0] <= 0.0
        || src_white[1] <= 0.0
        || src_white[2] <= 0.0
        || dst_white[0] <= 0.0
        || dst_white[1] <= 0.0
        || dst_white[2] <= 0.0
    {
        return Err(CatError::NonPositiveWhite);
    }

    let m = cone_matrix(method);
    let rho_src = mat_vec(&m, src_white);
    let rho_dst = mat_vec(&m, dst_white);

    if !is_xyz_finite(rho_src) || !is_xyz_finite(rho_dst) {
        return Err(CatError::NonFinite);
    }
    if rho_src[0] <= 0.0
        || rho_src[1] <= 0.0
        || rho_src[2] <= 0.0
        || rho_dst[0] <= 0.0
        || rho_dst[1] <= 0.0
        || rho_dst[2] <= 0.0
    {
        return Err(CatError::NonPositiveWhite);
    }

    let scale = [
        rho_dst[0] / rho_src[0],
        rho_dst[1] / rho_src[1],
        rho_dst[2] / rho_src[2],
    ];
    if !is_xyz_finite(scale) {
        return Err(CatError::NonFinite);
    }

    let m_inv = invert3(&m)?;
    let scaled_m = [
        [scale[0] * m[0][0], scale[0] * m[0][1], scale[0] * m[0][2]],
        [scale[1] * m[1][0], scale[1] * m[1][1], scale[1] * m[1][2]],
        [scale[2] * m[2][0], scale[2] * m[2][1], scale[2] * m[2][2]],
    ];
    let result = mat_mul(&m_inv, &scaled_m);
    if !is_mat_finite(&result) {
        return Err(CatError::NonFinite);
    }
    Ok(result)
}

/// Applies a 3×3 chromatic adaptation matrix `m` to a CIE XYZ tristimulus triple.
///
/// Negative XYZ components are permitted (e.g. wide-gamut or out-of-gamut linear values);
/// all inputs, matrix entries, and outputs must be finite.
///
/// # Errors
/// - [`CatError::NonFinite`] if `xyz`, `m`, or the transformed result contains `NaN` or `±Inf`.
pub fn adapt(xyz: Xyz, m: &Mat3) -> Result<Xyz, CatError> {
    if !is_xyz_finite(xyz) || !is_mat_finite(m) {
        return Err(CatError::NonFinite);
    }
    let out = mat_vec(m, xyz);
    if !is_xyz_finite(out) {
        return Err(CatError::NonFinite);
    }
    Ok(out)
}
