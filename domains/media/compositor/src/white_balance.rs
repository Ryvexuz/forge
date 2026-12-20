//! Correlated color temperature (CCT), Duv tint, CIE chromaticity conversions,
//! chromatic adaptation transforms (Bradford, CAT02, Von Kries, XYZ scaling),
//! and linear Rec.709/sRGB white balance.

use std::fmt;

use crate::image::{ImageError, ImageRgba};

/// Minimum valid Kelvin temperature for the Kim et al. (2002) Planckian cubic spline.
pub const PLANCKIAN_MIN_K: f64 = 1667.0;
/// Maximum valid Kelvin temperature for the Kim et al. (2002) Planckian cubic spline.
pub const PLANCKIAN_MAX_K: f64 = 25_000.0;
/// Minimum valid Kelvin temperature for the CIE daylight locus.
pub const DAYLIGHT_MIN_K: f64 = 4_000.0;
/// Maximum valid Kelvin temperature for the CIE daylight locus.
pub const DAYLIGHT_MAX_K: f64 = 25_000.0;

/// CIE 1931 2-degree standard illuminant D65 white point (`Y = 1.0`).
pub const D65_XYZ: [f64; 3] = [0.95047, 1.0, 1.08883];
/// CIE 1931 2-degree standard illuminant D50 white point (`Y = 1.0`).
pub const D50_XYZ: [f64; 3] = [0.96422, 1.0, 0.82521];
/// CIE 1931 2-degree standard illuminant A white point (`Y = 1.0`).
pub const ILLUMINANT_A_XYZ: [f64; 3] = [1.09850, 1.0, 0.35585];

/// Linear Rec.709 / sRGB to CIE 1931 XYZ (D65) matrix derived from the exact
/// primaries `R(0.64, 0.33)`, `G(0.30, 0.60)`, `B(0.15, 0.06)` and `D65_XYZ`.
pub const SRGB_TO_XYZ_D65: [[f64; 3]; 3] = [
    [
        0.412_456_439_089_692_15,
        0.357_576_077_643_908_9,
        0.180_437_483_266_398_9,
    ],
    [
        0.212_672_851_405_622_5,
        0.715_152_155_287_817_8,
        0.072_174_993_306_559_56,
    ],
    [
        0.019_333_895_582_329_3,
        0.119_192_025_881_302_94,
        0.950_304_078_536_367_7,
    ],
];

/// Exact inverse of [`SRGB_TO_XYZ_D65`] mapping CIE 1931 XYZ (D65) to linear Rec.709 / sRGB.
pub const XYZ_TO_SRGB_D65: [[f64; 3]; 3] = [
    [
        3.240_454_162_114_105_4,
        -1.537_138_512_797_716_4,
        -0.498_531_409_556_016_1,
    ],
    [
        -0.969_266_030_505_186_9,
        1.876_010_845_446_694_2,
        0.041_556_017_530_349_84,
    ],
    [
        0.055_643_430_959_114_72,
        -0.204_025_913_516_753_8,
        1.057_225_188_223_179_1,
    ],
];

const DENOM_EPS: f64 = 1e-12;
const CONE_EPS: f64 = 1e-12;
const NEWTON_MAX_ITERS: usize = 32;
const NEWTON_TOL_K: f64 = 1e-6;
const PLANCKIAN_SEAM_K: f64 = 4_000.0;

const BRADFORD_CONE: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

const CAT02_CONE: [[f64; 3]; 3] = [
    [0.7328, 0.4296, -0.1624],
    [-0.7036, 1.6975, 0.0061],
    [0.0030, 0.0136, 0.9834],
];

const VON_KRIES_CONE: [[f64; 3]; 3] = [
    [0.40024, 0.70760, -0.08081],
    [-0.22630, 1.16532, 0.04570],
    [0.00000, 0.00000, 0.91822],
];

const IDENTITY_MAT3: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Reference illuminant locus for converting CCT (and optional Duv) to CIE 1931 `xy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Illuminant {
    /// Kim et al. (2002) cubic spline approximation to the Planckian (blackbody) locus
    /// over `1667..=25000 K`.
    Planckian,
    /// CIE standard daylight locus over `4000..=25000 K`.
    Daylight,
}

impl Illuminant {
    /// Valid inclusive Kelvin range `(min_k, max_k)` for this illuminant locus.
    #[must_use]
    pub const fn kelvin_range(self) -> (f64, f64) {
        match self {
            Self::Planckian => (PLANCKIAN_MIN_K, PLANCKIAN_MAX_K),
            Self::Daylight => (DAYLIGHT_MIN_K, DAYLIGHT_MAX_K),
        }
    }
}

/// Chromatic adaptation transform (CAT) cone-response model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaticAdaptation {
    /// Linearized Bradford transform (Lam 1985 / ICC).
    Bradford,
    /// CIECAM02 CAT02 transform (Moroney et al. 2002).
    Cat02,
    /// Von Kries transform (Hunt-Pointer-Estevez normalized to D65).
    VonKries,
    /// Direct tristimulus XYZ scaling (identity cone matrix).
    XyzScaling,
}

impl ChromaticAdaptation {
    /// Returns the 3x3 cone-response matrix `M_A` mapping CIE XYZ to cone responses.
    #[must_use]
    pub const fn cone_matrix(self) -> [[f64; 3]; 3] {
        match self {
            Self::Bradford => BRADFORD_CONE,
            Self::Cat02 => CAT02_CONE,
            Self::VonKries => VON_KRIES_CONE,
            Self::XyzScaling => IDENTITY_MAT3,
        }
    }

    /// Returns the exact `f64` inverse `M_A^-1` of [`Self::cone_matrix`].
    #[must_use]
    pub fn inverse_cone_matrix(self) -> [[f64; 3]; 3] {
        match self {
            Self::XyzScaling => IDENTITY_MAT3,
            Self::Bradford | Self::Cat02 | Self::VonKries => {
                // All fixed cone matrices are well-conditioned (det >= 0.575).
                invert_mat3(self.cone_matrix()).unwrap_or(IDENTITY_MAT3)
            }
        }
    }
}

/// Errors returned by white balance, chromaticity conversion, and chromatic adaptation routines.
#[derive(Debug, Clone, PartialEq)]
pub enum WhiteBalanceError {
    /// A coordinate, temperature, tint, matrix entry, or pixel component was `NaN` or infinite.
    NonFinite(&'static str),
    /// Kelvin temperature fell outside the valid range for the selected illuminant locus.
    KelvinOutOfRange {
        kelvin: f64,
        illuminant: Illuminant,
        min: f64,
        max: f64,
    },
    /// Chromaticity input violated domain bounds (e.g. `y <= 0` or degenerate projection).
    InvalidChromaticity(&'static str),
    /// White point luminance was non-positive or tristimulus components were invalid.
    InvalidWhitePoint(&'static str),
    /// A white point produced a zero, negative, or non-finite cone response in the chosen CAT.
    DegenerateConeResponse(&'static str),
    /// Image validation failed when applying white balance to an [`ImageRgba`].
    Image(ImageError),
}

impl fmt::Display for WhiteBalanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(field) => write!(f, "non-finite white balance value: {field}"),
            Self::KelvinOutOfRange {
                kelvin,
                illuminant,
                min,
                max,
            } => write!(
                f,
                "kelvin {kelvin} out of range [{min}, {max}] for illuminant {illuminant:?}"
            ),
            Self::InvalidChromaticity(msg) => write!(f, "invalid chromaticity: {msg}"),
            Self::InvalidWhitePoint(msg) => write!(f, "invalid white point: {msg}"),
            Self::DegenerateConeResponse(msg) => write!(f, "degenerate cone response: {msg}"),
            Self::Image(err) => write!(f, "white balance image error: {err}"),
        }
    }
}

impl std::error::Error for WhiteBalanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Image(err) => Some(err),
            Self::NonFinite(_)
            | Self::KelvinOutOfRange { .. }
            | Self::InvalidChromaticity(_)
            | Self::InvalidWhitePoint(_)
            | Self::DegenerateConeResponse(_) => None,
        }
    }
}

impl From<ImageError> for WhiteBalanceError {
    fn from(err: ImageError) -> Self {
        Self::Image(err)
    }
}

/// Multiplies two 3x3 matrices `a * b`.
#[must_use]
pub fn mat3_mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

/// Multiplies a 3x3 matrix `m` by a 3-element column vector `v`.
#[must_use]
pub fn mat3_mul_vec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert_mat3(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];

    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() <= 1e-18 {
        return None;
    }

    let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);

    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];

    let inv_det = 1.0 / det;
    Some([
        [c00 * inv_det, c10 * inv_det, c20 * inv_det],
        [c01 * inv_det, c11 * inv_det, c21 * inv_det],
        [c02 * inv_det, c12 * inv_det, c22 * inv_det],
    ])
}

fn validate_finite(value: f64, name: &'static str) -> Result<(), WhiteBalanceError> {
    if !value.is_finite() {
        return Err(WhiteBalanceError::NonFinite(name));
    }
    Ok(())
}

fn validate_kelvin(kelvin: f64, illuminant: Illuminant) -> Result<(), WhiteBalanceError> {
    validate_finite(kelvin, "kelvin")?;
    let (min, max) = illuminant.kelvin_range();
    if !(min..=max).contains(&kelvin) {
        return Err(WhiteBalanceError::KelvinOutOfRange {
            kelvin,
            illuminant,
            min,
            max,
        });
    }
    Ok(())
}

fn planckian_xy_raw(t: f64, high_branch: bool) -> [f64; 2] {
    let inv_t = 1.0 / t;
    let inv_t2 = inv_t * inv_t;
    let inv_t3 = inv_t2 * inv_t;

    let x = if !high_branch {
        -0.266_123_9e9 * inv_t3 - 0.234_358_9e6 * inv_t2 + 0.877_695_6e3 * inv_t + 0.179_910
    } else {
        -3.025_846_9e9 * inv_t3 + 2.107_037_9e6 * inv_t2 + 0.222_634_7e3 * inv_t + 0.240_390
    };

    let y = if !high_branch && t <= 2222.0 {
        ((-1.106_381_4 * x - 1.348_110_20) * x + 2.185_558_32) * x - 0.202_196_83
    } else if !high_branch {
        ((-0.954_947_6 * x - 1.374_185_93) * x + 2.091_370_15) * x - 0.167_488_67
    } else {
        ((3.081_758_0 * x - 5.873_386_70) * x + 3.751_129_97) * x - 0.370_014_83
    };

    [x, y]
}

fn daylight_xy_raw(t: f64) -> [f64; 2] {
    let inv_t = 1.0 / t;
    let inv_t2 = inv_t * inv_t;
    let inv_t3 = inv_t2 * inv_t;

    let x = if t <= 7_000.0 {
        -4.607_0e9 * inv_t3 + 2.967_8e6 * inv_t2 + 0.099_11e3 * inv_t + 0.244_063
    } else {
        -2.006_4e9 * inv_t3 + 1.901_8e6 * inv_t2 + 0.247_48e3 * inv_t + 0.237_040
    };
    let y = (-3.000 * x + 2.870) * x - 0.275;
    [x, y]
}

/// Evaluates CIE 1960 `(u, v)` and first/second derivatives w.r.t. `T` on the Planckian spline.
fn planckian_uv_derivs(t: f64, high_branch: bool) -> (f64, f64, f64, f64, f64, f64) {
    let inv_t = 1.0 / t;
    let inv_t2 = inv_t * inv_t;
    let inv_t3 = inv_t2 * inv_t;
    let inv_t4 = inv_t3 * inv_t;
    let inv_t5 = inv_t4 * inv_t;

    let (a, b, c, d0) = if !high_branch {
        (-0.266_123_9e9, -0.234_358_9e6, 0.877_695_6e3, 0.179_910)
    } else {
        (-3.025_846_9e9, 2.107_037_9e6, 0.222_634_7e3, 0.240_390)
    };
    let x = a * inv_t3 + b * inv_t2 + c * inv_t + d0;
    let dx = -3.0 * a * inv_t4 - 2.0 * b * inv_t3 - c * inv_t2;
    let d2x = 12.0 * a * inv_t5 + 6.0 * b * inv_t4 + 2.0 * c * inv_t3;

    let (p, q, r, s) = if !high_branch && t <= 2222.0 {
        (-1.106_381_4, -1.348_110_20, 2.185_558_32, -0.202_196_83)
    } else if !high_branch {
        (-0.954_947_6, -1.374_185_93, 2.091_370_15, -0.167_488_67)
    } else {
        (3.081_758_0, -5.873_386_70, 3.751_129_97, -0.370_014_83)
    };
    let y = ((p * x + q) * x + r) * x + s;
    let dy_dx = (3.0 * p * x + 2.0 * q) * x + r;
    let d2y_dx2 = 6.0 * p * x + 2.0 * q;
    let dy = dy_dx * dx;
    let d2y = d2y_dx2 * dx * dx + dy_dx * d2x;

    let denom = -2.0 * x + 12.0 * y + 3.0;
    let ddenom = -2.0 * dx + 12.0 * dy;
    let d2denom = -2.0 * d2x + 12.0 * d2y;

    let u = 4.0 * x / denom;
    let v = 6.0 * y / denom;
    let du = (4.0 * dx * denom - 4.0 * x * ddenom) / (denom * denom);
    let dv = (6.0 * dy * denom - 6.0 * y * ddenom) / (denom * denom);
    let d2u = (4.0 * d2x - 2.0 * du * ddenom - u * d2denom) / denom;
    let d2v = (6.0 * d2y - 2.0 * dv * ddenom - v * d2denom) / denom;

    (u, v, du, dv, d2u, d2v)
}

/// Evaluates CIE 1960 `(u, v)` and tangent `(du/dT, dv/dT)` on the CIE daylight locus.
fn daylight_uv_tangent(t: f64) -> (f64, f64, f64, f64) {
    let inv_t = 1.0 / t;
    let inv_t2 = inv_t * inv_t;
    let inv_t3 = inv_t2 * inv_t;
    let inv_t4 = inv_t3 * inv_t;

    let (a, b, c, d0) = if t <= 7_000.0 {
        (-4.607_0e9, 2.967_8e6, 0.099_11e3, 0.244_063)
    } else {
        (-2.006_4e9, 1.901_8e6, 0.247_48e3, 0.237_040)
    };
    let x = a * inv_t3 + b * inv_t2 + c * inv_t + d0;
    let dx = -3.0 * a * inv_t4 - 2.0 * b * inv_t3 - c * inv_t2;
    let y = (-3.000 * x + 2.870) * x - 0.275;
    let dy = (-6.000 * x + 2.870) * dx;

    let denom = -2.0 * x + 12.0 * y + 3.0;
    let ddenom = -2.0 * dx + 12.0 * dy;
    let u = 4.0 * x / denom;
    let v = 6.0 * y / denom;
    let du = (4.0 * dx * denom - 4.0 * x * ddenom) / (denom * denom);
    let dv = (6.0 * dy * denom - 6.0 * y * ddenom) / (denom * denom);
    (u, v, du, dv)
}

/// Computes the unit normal in CIE 1960 `(u, v)` pointing above the locus (`nv > 0`, toward green).
///
/// Since `du/dT < 0` across both loci, rotating the increasing-temperature tangent `(du, dv)`
/// by -90 degrees to `(dv, -du)` always points toward higher `v` (positive Duv).
fn locus_uv_and_normal(kelvin: f64, illuminant: Illuminant) -> ([f64; 2], [f64; 2]) {
    let (u, v, du, dv) = match illuminant {
        Illuminant::Planckian => {
            let (u, v, du, dv, _, _) = planckian_uv_derivs(kelvin, kelvin > PLANCKIAN_SEAM_K);
            (u, v, du, dv)
        }
        Illuminant::Daylight => daylight_uv_tangent(kelvin),
    };
    let len = du.hypot(dv);
    let normal = [dv / len, -du / len];
    ([u, v], normal)
}

/// Converts CIE 1931 chromaticity `(x, y)` to CIE 1960 UCS `(u, v)`.
pub fn xy_to_uv(x: f64, y: f64) -> Result<[f64; 2], WhiteBalanceError> {
    validate_finite(x, "x")?;
    validate_finite(y, "y")?;
    if y <= 0.0 {
        return Err(WhiteBalanceError::InvalidChromaticity("y must be positive"));
    }
    let denom = -2.0 * x + 12.0 * y + 3.0;
    if !denom.is_finite() || denom <= DENOM_EPS {
        return Err(WhiteBalanceError::InvalidChromaticity(
            "degenerate CIE 1960 uv denominator",
        ));
    }
    Ok([4.0 * x / denom, 6.0 * y / denom])
}

/// Converts CIE 1960 UCS `(u, v)` to CIE 1931 chromaticity `(x, y)`.
pub fn uv_to_xy(u: f64, v: f64) -> Result<[f64; 2], WhiteBalanceError> {
    validate_finite(u, "u")?;
    validate_finite(v, "v")?;
    if v <= 0.0 {
        return Err(WhiteBalanceError::InvalidChromaticity("v must be positive"));
    }
    let denom = 2.0 * u - 8.0 * v + 4.0;
    if !denom.is_finite() || denom <= DENOM_EPS {
        return Err(WhiteBalanceError::InvalidChromaticity(
            "degenerate CIE 1931 xy denominator",
        ));
    }
    let x = 3.0 * u / denom;
    let y = 2.0 * v / denom;
    if !x.is_finite() || !y.is_finite() || y <= 0.0 {
        return Err(WhiteBalanceError::InvalidChromaticity(
            "uv does not map to positive y",
        ));
    }
    Ok([x, y])
}

/// Converts CIE 1931 chromaticity `(x, y)` and positive luminance `Y` to CIE XYZ.
pub fn xy_to_xyz(x: f64, y: f64, luminance: f64) -> Result<[f64; 3], WhiteBalanceError> {
    validate_finite(x, "x")?;
    validate_finite(y, "y")?;
    validate_finite(luminance, "luminance")?;
    if y <= 0.0 {
        return Err(WhiteBalanceError::InvalidChromaticity("y must be positive"));
    }
    if luminance <= 0.0 {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "luminance must be positive",
        ));
    }
    let scale = luminance / y;
    let big_x = x * scale;
    let big_z = (1.0 - x - y) * scale;
    if !big_x.is_finite() || !big_z.is_finite() {
        return Err(WhiteBalanceError::InvalidChromaticity(
            "chromaticity overflowed XYZ",
        ));
    }
    Ok([big_x, luminance, big_z])
}

/// Converts CIE XYZ (with positive luminance `Y`) to CIE 1931 chromaticity `(x, y)`.
pub fn xyz_to_xy(xyz: [f64; 3]) -> Result<[f64; 2], WhiteBalanceError> {
    validate_finite(xyz[0], "X")?;
    validate_finite(xyz[1], "Y")?;
    validate_finite(xyz[2], "Z")?;
    if xyz[1] <= 0.0 {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "white luminance Y must be positive",
        ));
    }
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= DENOM_EPS {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "XYZ sum must be positive",
        ));
    }
    Ok([xyz[0] / sum, xyz[1] / sum])
}

/// Converts CIE XYZ (with positive luminance `Y`) to CIE 1960 UCS `(u, v)`.
pub fn xyz_to_uv(xyz: [f64; 3]) -> Result<[f64; 2], WhiteBalanceError> {
    validate_finite(xyz[0], "X")?;
    validate_finite(xyz[1], "Y")?;
    validate_finite(xyz[2], "Z")?;
    if xyz[1] <= 0.0 {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "white luminance Y must be positive",
        ));
    }
    let denom = xyz[0] + 15.0 * xyz[1] + 3.0 * xyz[2];
    if !denom.is_finite() || denom <= DENOM_EPS {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "degenerate XYZ to uv denominator",
        ));
    }
    Ok([4.0 * xyz[0] / denom, 6.0 * xyz[1] / denom])
}

/// Converts CIE 1960 UCS `(u, v)` and positive luminance `Y` to CIE XYZ.
pub fn uv_to_xyz(u: f64, v: f64, luminance: f64) -> Result<[f64; 3], WhiteBalanceError> {
    let [x, y] = uv_to_xy(u, v)?;
    xy_to_xyz(x, y, luminance)
}

/// Converts correlated color temperature `kelvin` to CIE 1931 `(x, y)` on the chosen locus.
pub fn cct_to_xy(kelvin: f64, illuminant: Illuminant) -> Result<[f64; 2], WhiteBalanceError> {
    validate_kelvin(kelvin, illuminant)?;
    let xy = match illuminant {
        Illuminant::Planckian => planckian_xy_raw(kelvin, kelvin > PLANCKIAN_SEAM_K),
        Illuminant::Daylight => daylight_xy_raw(kelvin),
    };
    Ok(xy)
}

/// Converts correlated color temperature `kelvin` and CIE 1960 `duv` tint offset to CIE 1931 `(x, y)`.
///
/// Positive `duv` shifts chromaticity above the locus in CIE 1960 `(u, v)` (toward green);
/// negative `duv` shifts below the locus (toward magenta).
pub fn cct_duv_to_xy(
    kelvin: f64,
    duv: f64,
    illuminant: Illuminant,
) -> Result<[f64; 2], WhiteBalanceError> {
    validate_kelvin(kelvin, illuminant)?;
    validate_finite(duv, "duv")?;
    if duv == 0.0 {
        return cct_to_xy(kelvin, illuminant);
    }
    let ([u, v], [nu, nv]) = locus_uv_and_normal(kelvin, illuminant);
    uv_to_xy(u + duv * nu, v + duv * nv)
}

/// McCamy's (1992) cubic CCT approximation in Kelvin from CIE 1931 `(x, y)`.
fn mccamy_approx(x: f64, y: f64) -> Option<f64> {
    let denom = 0.1858 - y;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let n = (x - 0.3320) / denom;
    let cct = ((449.0 * n + 3525.0) * n + 6823.3) * n + 5520.33;
    if cct.is_finite() { Some(cct) } else { None }
}

fn planckian_uv_dist2(t: f64, high_branch: bool, u0: f64, v0: f64) -> f64 {
    let [px, py] = planckian_xy_raw(t, high_branch);
    let denom = -2.0 * px + 12.0 * py + 3.0;
    let pu = 4.0 * px / denom;
    let pv = 6.0 * py / denom;
    let du = pu - u0;
    let dv = pv - v0;
    du * du + dv * dv
}

fn refine_cct_newton(mut t: f64, u0: f64, v0: f64, lock_branch: Option<bool>) -> (f64, f64) {
    let (lo, hi) = match lock_branch {
        Some(false) => (PLANCKIAN_MIN_K, PLANCKIAN_SEAM_K),
        Some(true) => (PLANCKIAN_SEAM_K, PLANCKIAN_MAX_K),
        None => (PLANCKIAN_MIN_K, PLANCKIAN_MAX_K),
    };
    t = t.clamp(lo, hi);

    for _ in 0..NEWTON_MAX_ITERS {
        let high = lock_branch.unwrap_or(t > PLANCKIAN_SEAM_K);
        let (u, v, du, dv, d2u, d2v) = planckian_uv_derivs(t, high);
        let f = (u - u0) * du + (v - v0) * dv;
        let grad_sq = du * du + dv * dv;
        if grad_sq <= 1e-30 {
            break;
        }
        let mut fp = grad_sq + (u - u0) * d2u + (v - v0) * d2v;
        if !fp.is_finite() || fp <= 0.25 * grad_sq {
            // Fall back to Gauss-Newton curvature when far off-locus.
            fp = grad_sq;
        }
        let mut step = f / fp;
        if !step.is_finite() {
            break;
        }
        let max_step = 0.5 * t;
        if step.abs() > max_step {
            step = max_step.copysign(step);
        }

        let cur_d = planckian_uv_dist2(t, high, u0, v0);
        let mut alpha = 1.0;
        let mut t_next = (t - step).clamp(lo, hi);
        let mut next_high = lock_branch.unwrap_or(t_next > PLANCKIAN_SEAM_K);
        while planckian_uv_dist2(t_next, next_high, u0, v0) > cur_d && alpha > 1e-4 {
            alpha *= 0.5;
            t_next = (t - alpha * step).clamp(lo, hi);
            next_high = lock_branch.unwrap_or(t_next > PLANCKIAN_SEAM_K);
        }

        let delta = (t_next - t).abs();
        t = t_next;
        if delta < NEWTON_TOL_K {
            break;
        }
    }

    let high = lock_branch.unwrap_or(t > PLANCKIAN_SEAM_K);
    (t, planckian_uv_dist2(t, high, u0, v0))
}

/// Estimates correlated color temperature (Kelvin) and signed `Duv` from CIE 1931 `(x, y)`.
///
/// Uses McCamy's cubic approximation to seed a damped Newton-Raphson solver on the Kim et al.
/// Planckian locus in CIE 1960 `(u, v)`, converging well within 1 K.
/// Positive `Duv` indicates chromaticity above the Planckian locus (greenish);
/// negative `Duv` indicates below the locus (magenta/pinkish).
pub fn xy_to_cct_duv(x: f64, y: f64) -> Result<(f64, f64), WhiteBalanceError> {
    let [u0, v0] = xy_to_uv(x, y)?;

    // Seed with McCamy's approximation, validated against a deterministic coarse grid
    // so extreme off-locus or near-pole inputs cannot trap Newton in a bad starting point.
    let mut best_t = PLANCKIAN_MIN_K;
    let mut best_d = f64::INFINITY;

    if let Some(t_mc) = mccamy_approx(x, y) {
        let clamped = t_mc.clamp(PLANCKIAN_MIN_K, PLANCKIAN_MAX_K);
        let d = planckian_uv_dist2(clamped, clamped > PLANCKIAN_SEAM_K, u0, v0);
        if d < best_d {
            best_d = d;
            best_t = clamped;
        }
    }

    const COARSE_STEPS: usize = 24;
    let log_min = PLANCKIAN_MIN_K.ln();
    let log_max = PLANCKIAN_MAX_K.ln();
    for i in 0..=COARSE_STEPS {
        let frac = i as f64 / COARSE_STEPS as f64;
        let cand = (log_min + frac * (log_max - log_min)).exp();
        let cand = cand.clamp(PLANCKIAN_MIN_K, PLANCKIAN_MAX_K);
        let d = planckian_uv_dist2(cand, cand > PLANCKIAN_SEAM_K, u0, v0);
        if d < best_d {
            best_d = d;
            best_t = cand;
        }
    }

    let (mut t_sol, mut d_sol) = refine_cct_newton(best_t, u0, v0, None);

    // Near the piecewise spline seam at 4000 K, check both branches explicitly.
    if (t_sol - PLANCKIAN_SEAM_K).abs() < 50.0 {
        let (t_lo, d_lo) = refine_cct_newton(t_sol.min(PLANCKIAN_SEAM_K), u0, v0, Some(false));
        let (t_hi, d_hi) = refine_cct_newton(t_sol.max(PLANCKIAN_SEAM_K), u0, v0, Some(true));
        if d_lo < d_sol {
            t_sol = t_lo;
            d_sol = d_lo;
        }
        if d_hi < d_sol {
            t_sol = t_hi;
            d_sol = d_hi;
        }
    }

    let ([u_loc, v_loc], [nu, nv]) = locus_uv_and_normal(t_sol, Illuminant::Planckian);
    let proj = (u0 - u_loc) * nu + (v0 - v_loc) * nv;
    let duv = d_sol.sqrt().copysign(proj);
    // Avoid signed negative zero when exactly on the locus.
    let duv = if duv == 0.0 { 0.0 } else { duv };
    Ok((t_sol, duv))
}

/// Estimates correlated color temperature (Kelvin) from CIE 1931 `(x, y)`.
///
/// Uses McCamy's cubic approximation followed by Newton-Raphson refinement on the
/// Planckian locus in CIE 1960 `(u, v)`.
pub fn xy_to_cct(x: f64, y: f64) -> Result<f64, WhiteBalanceError> {
    let (cct, _) = xy_to_cct_duv(x, y)?;
    Ok(cct)
}

fn validate_white_xyz(xyz: [f64; 3], label: &'static str) -> Result<(), WhiteBalanceError> {
    validate_finite(xyz[0], label)?;
    validate_finite(xyz[1], label)?;
    validate_finite(xyz[2], label)?;
    if xyz[1] <= 0.0 {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "white point luminance Y must be positive",
        ));
    }
    if xyz[0] < 0.0 || xyz[2] < 0.0 {
        return Err(WhiteBalanceError::InvalidWhitePoint(
            "white point X and Z must be non-negative",
        ));
    }
    Ok(())
}

/// Computes the 3x3 CIE XYZ chromatic adaptation matrix mapping `src_white_xyz` to `dst_white_xyz`
/// under the selected [`ChromaticAdaptation`] model.
pub fn adaptation_matrix(
    src_white_xyz: [f64; 3],
    dst_white_xyz: [f64; 3],
    cat: ChromaticAdaptation,
) -> Result<[[f64; 3]; 3], WhiteBalanceError> {
    validate_white_xyz(src_white_xyz, "src_white_xyz")?;
    validate_white_xyz(dst_white_xyz, "dst_white_xyz")?;

    let cone_mat = cat.cone_matrix();
    let src_cone = mat3_mul_vec(cone_mat, src_white_xyz);
    let dst_cone = mat3_mul_vec(cone_mat, dst_white_xyz);

    let mut scale = [0.0; 3];
    for i in 0..3 {
        if !src_cone[i].is_finite() || src_cone[i] <= CONE_EPS {
            return Err(WhiteBalanceError::DegenerateConeResponse(
                "source white point produced non-positive cone response",
            ));
        }
        if !dst_cone[i].is_finite() || dst_cone[i] <= CONE_EPS {
            return Err(WhiteBalanceError::DegenerateConeResponse(
                "destination white point produced non-positive cone response",
            ));
        }
        scale[i] = dst_cone[i] / src_cone[i];
        if !scale[i].is_finite() {
            return Err(WhiteBalanceError::DegenerateConeResponse(
                "non-finite cone adaptation ratio",
            ));
        }
    }

    let diag = [
        [scale[0], 0.0, 0.0],
        [0.0, scale[1], 0.0],
        [0.0, 0.0, scale[2]],
    ];
    let inv_cone = cat.inverse_cone_matrix();
    let mat = mat3_mul(inv_cone, mat3_mul(diag, cone_mat));
    for row in &mat {
        for &v in row {
            if !v.is_finite() {
                return Err(WhiteBalanceError::DegenerateConeResponse(
                    "non-finite adaptation matrix entry",
                ));
            }
        }
    }
    Ok(mat)
}

/// Converts a linear Rec.709 / sRGB triplet to CIE 1931 XYZ (D65).
pub fn linear_srgb_to_xyz(rgb: [f64; 3]) -> Result<[f64; 3], WhiteBalanceError> {
    validate_finite(rgb[0], "r")?;
    validate_finite(rgb[1], "g")?;
    validate_finite(rgb[2], "b")?;
    Ok(mat3_mul_vec(SRGB_TO_XYZ_D65, rgb))
}

/// Converts a CIE 1931 XYZ (D65) triplet to linear Rec.709 / sRGB.
pub fn xyz_to_linear_srgb(xyz: [f64; 3]) -> Result<[f64; 3], WhiteBalanceError> {
    validate_finite(xyz[0], "X")?;
    validate_finite(xyz[1], "Y")?;
    validate_finite(xyz[2], "Z")?;
    Ok(mat3_mul_vec(XYZ_TO_SRGB_D65, xyz))
}

/// Linear Rec.709 / sRGB white balance operator backed by a 3x3 chromatic adaptation matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WhiteBalance {
    /// 3x3 linear Rec.709 / sRGB transform matrix `XYZ_TO_SRGB * M_adapt * SRGB_TO_XYZ`.
    pub matrix: [[f64; 3]; 3],
}

impl WhiteBalance {
    /// Identity white balance transform.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            matrix: IDENTITY_MAT3,
        }
    }

    /// Builds a white balance transform adapting `src_white_xyz` to `dst_white_xyz` in linear Rec.709/sRGB.
    pub fn from_white_points(
        src_white_xyz: [f64; 3],
        dst_white_xyz: [f64; 3],
        cat: ChromaticAdaptation,
    ) -> Result<Self, WhiteBalanceError> {
        let adapt = adaptation_matrix(src_white_xyz, dst_white_xyz, cat)?;
        let matrix = mat3_mul(XYZ_TO_SRGB_D65, mat3_mul(adapt, SRGB_TO_XYZ_D65));
        Ok(Self { matrix })
    }

    /// Builds a white balance transform from source and destination CCT + Duv values on `illuminant`.
    pub fn from_cct_duv(
        src_kelvin: f64,
        src_duv: f64,
        dst_kelvin: f64,
        dst_duv: f64,
        illuminant: Illuminant,
        cat: ChromaticAdaptation,
    ) -> Result<Self, WhiteBalanceError> {
        let [sx, sy] = cct_duv_to_xy(src_kelvin, src_duv, illuminant)?;
        let [dx, dy] = cct_duv_to_xy(dst_kelvin, dst_duv, illuminant)?;
        let src_xyz = xy_to_xyz(sx, sy, 1.0)?;
        let dst_xyz = xy_to_xyz(dx, dy, 1.0)?;
        Self::from_white_points(src_xyz, dst_xyz, cat)
    }

    /// Builds a white balance transform from source and destination CCT values (zero Duv).
    pub fn from_cct(
        src_kelvin: f64,
        dst_kelvin: f64,
        illuminant: Illuminant,
        cat: ChromaticAdaptation,
    ) -> Result<Self, WhiteBalanceError> {
        Self::from_cct_duv(src_kelvin, 0.0, dst_kelvin, 0.0, illuminant, cat)
    }

    /// Builds a white balance transform adapting `(src_kelvin, src_duv)` to standard D65 white.
    pub fn to_d65(
        src_kelvin: f64,
        src_duv: f64,
        illuminant: Illuminant,
        cat: ChromaticAdaptation,
    ) -> Result<Self, WhiteBalanceError> {
        let [sx, sy] = cct_duv_to_xy(src_kelvin, src_duv, illuminant)?;
        let src_xyz = xy_to_xyz(sx, sy, 1.0)?;
        Self::from_white_points(src_xyz, D65_XYZ, cat)
    }

    /// Composes `self` followed by `next`: applies `self`, then `next`.
    #[must_use]
    pub fn compose(self, next: Self) -> Self {
        Self {
            matrix: mat3_mul(next.matrix, self.matrix),
        }
    }

    fn validate_matrix(&self) -> Result<(), WhiteBalanceError> {
        for row in &self.matrix {
            for &v in row {
                validate_finite(v, "matrix")?;
            }
        }
        Ok(())
    }

    /// Applies white balance to a single linear Rec.709 / sRGB `[f64; 3]` pixel.
    pub fn apply_rgb(&self, rgb: [f64; 3]) -> Result<[f64; 3], WhiteBalanceError> {
        self.validate_matrix()?;
        validate_finite(rgb[0], "r")?;
        validate_finite(rgb[1], "g")?;
        validate_finite(rgb[2], "b")?;
        let out = mat3_mul_vec(self.matrix, rgb);
        for v in out {
            validate_finite(v, "output")?;
        }
        Ok(out)
    }

    /// Applies white balance to a single linear Rec.709 / sRGB `[f32; 3]` pixel.
    pub fn apply_rgb_f32(&self, rgb: [f32; 3]) -> Result<[f32; 3], WhiteBalanceError> {
        let out = self.apply_rgb([f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2])])?;
        let out_f32 = [out[0] as f32, out[1] as f32, out[2] as f32];
        for v in out_f32 {
            validate_finite(f64::from(v), "output")?;
        }
        Ok(out_f32)
    }

    /// Applies white balance to a linear Rec.709 / sRGB `[f32; 4]` RGBA pixel, preserving alpha.
    pub fn apply_rgba_f32(&self, rgba: [f32; 4]) -> Result<[f32; 4], WhiteBalanceError> {
        validate_finite(f64::from(rgba[3]), "a")?;
        let rgb = self.apply_rgb_f32([rgba[0], rgba[1], rgba[2]])?;
        Ok([rgb[0], rgb[1], rgb[2], rgba[3]])
    }

    /// Applies white balance to every pixel of a linear [`ImageRgba`], preserving alpha.
    pub fn apply_image(&self, image: &ImageRgba) -> Result<ImageRgba, WhiteBalanceError> {
        self.validate_matrix()?;
        image.validate()?;
        let mut pixels = Vec::with_capacity(image.pixels.len());
        for &px in &image.pixels {
            let rgb = mat3_mul_vec(
                self.matrix,
                [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
            );
            let out = [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32];
            for v in out {
                validate_finite(f64::from(v), "output")?;
            }
            pixels.push([out[0], out[1], out[2], px[3]]);
        }
        Ok(ImageRgba {
            width: image.width,
            height: image.height,
            pixels,
        })
    }
}
