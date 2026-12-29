//! ICC `chad` (chromatic adaptation) tag support, ICC v4.3 Annex E.3 Bradford chromatic adaptation,
//! a precompiled RGB→RGB [`IccTransform`], and D50-adapted wide-gamut built-in profiles (Node 1.11).
//!
//! The `chad` tag (`sf32` type, 9 big-endian `s15Fixed16Number` values, row-major) maps the actual
//! adopted white of the profile's source illuminant to the D50 PCS. [`IccTransform`] folds the
//! source primary matrix, the chromatic adaptation and the inverse destination primary matrix into a
//! single 3×3 matrix once, so per-pixel work is three TRC evaluations and one matrix multiply.

use threads::Pool;
use threads::prelude::*;

use crate::icc::{
    D50_WHITE, IccCurve, IccError, IccMatrixProfile, MAX_ICC_BYTES, RenderingIntent,
    encode_icc_profile,
};

/// CIE D65 white (`x = 0.3127, y = 0.3290`) as XYZ normalised to `Y = 1`.
pub const D65_WHITE: [f64; 3] = [0.950_455_927_051_671_6, 1.0, 1.089_057_750_759_878_4];
/// ACES D60-like white (`x = 0.32168, y = 0.33767`) as XYZ normalised to `Y = 1`.
pub const D60_WHITE: [f64; 3] = [0.952_646_074_569_846_3, 1.0, 1.008_825_184_351_585_9];

/// Bradford cone response matrix (ICC.1:2022 / v4.3 Annex E.3).
const BRADFORD: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// Largest representable `s15Fixed16Number` (`0x7FFF_FFFF / 65536`).
const S15F16_MAX: f64 = 32_767.999_98;
/// Smallest representable `s15Fixed16Number` (`0x8000_0000 / 65536`).
const S15F16_MIN: f64 = -32_768.0;

const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn read_be_u32(b: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    b.get(off..end)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_s15fixed16(b: &[u8], off: usize) -> Option<f64> {
    let end = off.checked_add(4)?;
    b.get(off..end)
        .map(|s| f64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]])) / 65_536.0)
}

fn primary_matrix(p: &IccMatrixProfile) -> [[f64; 3]; 3] {
    [
        [p.r_xyz[0], p.g_xyz[0], p.b_xyz[0]],
        [p.r_xyz[1], p.g_xyz[1], p.b_xyz[1]],
        [p.r_xyz[2], p.g_xyz[2], p.b_xyz[2]],
    ]
}

fn invert_3x3(m: [[f64; 3]; 3]) -> Result<[[f64; 3]; 3], IccError> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() < 1e-12 {
        return Err(IccError::SingularMatrix);
    }
    let inv = 1.0 / det;
    Ok([
        [
            c00 * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            c01 * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            c02 * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ])
}

#[inline]
fn mul3(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn mat_mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0_f64; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, slot) in row.iter_mut().enumerate() {
            *slot = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn validate_white(w: [f64; 3], which: &str) -> Result<(), IccError> {
    if !w.iter().all(|v| v.is_finite()) {
        return Err(IccError::MalformedTag(format!(
            "{which} white point has non-finite component"
        )));
    }
    if w[1] <= 0.0 {
        return Err(IccError::MalformedTag(format!(
            "{which} white point luminance Y must be > 0"
        )));
    }
    Ok(())
}

/// Computes the ICC v4.3 Annex E.3 linear Bradford chromatic adaptation matrix mapping XYZ under
/// `src_white` to XYZ under `dst_white`: `M_BFD^-1 · diag(ρ_dst / ρ_src) · M_BFD`.
///
/// Both white points are normalised to `Y = 1` before adaptation.
///
/// # Errors
/// [`IccError::MalformedTag`] if a white point has non-finite components, `Y <= 0`, or a source cone
/// response with `|ρ| <= 1e-12`.
pub fn bradford_cat_matrix(
    src_white: [f64; 3],
    dst_white: [f64; 3],
) -> Result<[[f64; 3]; 3], IccError> {
    validate_white(src_white, "source")?;
    validate_white(dst_white, "destination")?;
    let src_n = src_white.map(|v| v / src_white[1]);
    let dst_n = dst_white.map(|v| v / dst_white[1]);
    let rho_src = mul3(BRADFORD, src_n);
    let rho_dst = mul3(BRADFORD, dst_n);
    if rho_src.iter().any(|r| r.abs() <= 1e-12) {
        return Err(IccError::MalformedTag(
            "source white cone response is degenerate".into(),
        ));
    }
    let scale = [
        [rho_dst[0] / rho_src[0], 0.0, 0.0],
        [0.0, rho_dst[1] / rho_src[1], 0.0],
        [0.0, 0.0, rho_dst[2] / rho_src[2]],
    ];
    let inv_bfd = invert_3x3(BRADFORD)?;
    let m = mat_mul(inv_bfd, mat_mul(scale, BRADFORD));
    if !m.iter().flatten().all(|v| v.is_finite()) {
        return Err(IccError::MalformedTag(
            "Bradford matrix is non-finite".into(),
        ));
    }
    Ok(m)
}

/// Parses the `chad` (chromatic adaptation, `sf32`) tag from an ICC binary profile.
///
/// Applies the same pre-allocation bounds enforcement as [`crate::icc::parse_icc_profile`].
///
/// # Errors
/// [`IccError::OversizedProfile`], [`IccError::TruncatedOrEmpty`], [`IccError::BadMagic`] for header
/// failures; [`IccError::MalformedTag`] for tag table overruns, a `chad` tag that is not `sf32`, is
/// shorter than 44 bytes, or carries non-finite values.
///
/// Returns `Ok(None)` when the profile has no `chad` tag.
pub fn parse_icc_chad(bytes: &[u8]) -> Result<Option<[[f64; 3]; 3]>, IccError> {
    if bytes.len() > MAX_ICC_BYTES {
        return Err(IccError::OversizedProfile);
    }
    if bytes.len() < 132 {
        return Err(IccError::TruncatedOrEmpty);
    }
    if &bytes[36..40] != b"acsp" {
        return Err(IccError::BadMagic);
    }
    let declared_size = read_be_u32(bytes, 0).ok_or(IccError::TruncatedOrEmpty)? as usize;
    if declared_size > bytes.len() || declared_size < 132 {
        return Err(IccError::TruncatedOrEmpty);
    }
    let tag_count = read_be_u32(bytes, 128).ok_or(IccError::TruncatedOrEmpty)? as usize;
    let table_end = tag_count.checked_mul(12).and_then(|t| t.checked_add(132));
    if tag_count > 1024 || table_end.is_none_or(|e| e > bytes.len()) {
        return Err(IccError::MalformedTag("tag table exceeds buffer".into()));
    }

    let mut found = None;
    for i in 0..tag_count {
        let entry = 132 + i * 12;
        let sig = &bytes[entry..entry + 4];
        let off = read_be_u32(bytes, entry + 4).ok_or(IccError::TruncatedOrEmpty)? as usize;
        let size = read_be_u32(bytes, entry + 8).ok_or(IccError::TruncatedOrEmpty)? as usize;
        if off.checked_add(size).is_none_or(|e| e > bytes.len()) {
            return Err(IccError::MalformedTag("tag span exceeds profile".into()));
        }
        if sig == b"chad" {
            found = Some((off, size));
            break;
        }
    }
    let Some((off, size)) = found else {
        return Ok(None);
    };
    if size < 44 {
        return Err(IccError::MalformedTag("chad tag truncated".into()));
    }
    if &bytes[off..off + 4] != b"sf32" {
        return Err(IccError::MalformedTag("expected sf32 chad tag type".into()));
    }
    let mut m = [[0.0_f64; 3]; 3];
    for (i, slot) in m.iter_mut().flatten().enumerate() {
        let v = read_s15fixed16(bytes, off + 8 + i * 4).ok_or(IccError::TruncatedOrEmpty)?;
        if !v.is_finite() {
            return Err(IccError::MalformedTag("non-finite chad value".into()));
        }
        *slot = v;
    }
    Ok(Some(m))
}

/// Encodes `p` as an ICC v4.3 profile, optionally carrying a `chad` tag (8 tags total).
///
/// With `chad == None` this is exactly [`encode_icc_profile`].
///
/// # Errors
/// [`IccError::MalformedTag`] if a `chad` value is non-finite or outside the `s15Fixed16Number`
/// range `[-32768.0, 32767.99998]`.
pub fn encode_icc_profile_with_chad(
    p: &IccMatrixProfile,
    chad: Option<[[f64; 3]; 3]>,
) -> Result<Vec<u8>, IccError> {
    let Some(chad) = chad else {
        return Ok(encode_icc_profile(p));
    };
    for v in chad.iter().flatten() {
        if !v.is_finite() {
            return Err(IccError::MalformedTag("non-finite chad value".into()));
        }
        if !(S15F16_MIN..=S15F16_MAX).contains(v) {
            return Err(IccError::MalformedTag(
                "chad value outside s15Fixed16Number range".into(),
            ));
        }
    }

    let base = encode_icc_profile(p);
    let base_count = read_be_u32(&base, 128).ok_or(IccError::TruncatedOrEmpty)? as usize;
    let base_table_end = 132 + base_count * 12;
    let body = base
        .get(base_table_end..)
        .ok_or(IccError::TruncatedOrEmpty)?;

    let new_count = base_count + 1;
    let new_table_end = 132 + new_count * 12;
    let chad_off = new_table_end + body.len();
    let total = chad_off + 44;
    let total_u32 = u32::try_from(total).map_err(|_| IccError::OversizedProfile)?;

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&base[..128]);
    out[0..4].copy_from_slice(&total_u32.to_be_bytes());
    // ICC v4.3 header version.
    out[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    out.extend_from_slice(&(new_count as u32).to_be_bytes());
    for i in 0..base_count {
        let entry = 132 + i * 12;
        let off = read_be_u32(&base, entry + 4).ok_or(IccError::TruncatedOrEmpty)?;
        out.extend_from_slice(&base[entry..entry + 4]);
        out.extend_from_slice(&(off + 12).to_be_bytes());
        out.extend_from_slice(&base[entry + 8..entry + 12]);
    }
    out.extend_from_slice(b"chad");
    out.extend_from_slice(&(chad_off as u32).to_be_bytes());
    out.extend_from_slice(&44_u32.to_be_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(b"sf32");
    out.extend_from_slice(&[0_u8; 4]);
    for v in chad.iter().flatten() {
        let fixed = (v * 65_536.0).round() as i32;
        out.extend_from_slice(&fixed.to_be_bytes());
    }
    debug_assert_eq!(out.len(), total);
    Ok(out)
}

/// A precompiled RGB→RGB transform between two ICC Matrix/TRC profiles.
///
/// The linear matrix `M_dst^-1 · M_adapt · M_src` is computed once at compile time.
#[derive(Debug, Clone, PartialEq)]
pub struct IccTransform {
    matrix: [[f64; 3]; 3],
    src_trc: [IccCurve; 3],
    dst_trc: [IccCurve; 3],
    intent: RenderingIntent,
}

impl IccTransform {
    /// Compiles a transform from `src` to `dst`.
    ///
    /// For [`RenderingIntent::AbsoluteColorimetric`], the D50 PCS is un-adapted to the source media
    /// white and re-adapted from the destination media white with Bradford matrices derived from
    /// each profile's `wtpt`. Other intents use the D50 PCS directly.
    ///
    /// # Errors
    /// [`IccError::SingularMatrix`] if the destination primary matrix is singular, or a
    /// [`bradford_cat_matrix`] error for an invalid `wtpt` under absolute intent.
    pub fn compile(
        src: &IccMatrixProfile,
        dst: &IccMatrixProfile,
        intent: RenderingIntent,
    ) -> Result<Self, IccError> {
        Self::compile_with_chad(src, None, dst, None, intent)
    }

    /// Compiles a transform using explicit `chad` matrices (actual white → D50 PCS) for each side.
    ///
    /// For [`RenderingIntent::AbsoluteColorimetric`], `M_adapt = dst_chad · src_chad^-1`; a side
    /// with `None` falls back to the Bradford matrix from that profile's `wtpt` to D50.
    ///
    /// # Errors
    /// [`IccError::SingularMatrix`] if `src_chad` or the destination primary matrix is singular,
    /// [`IccError::MalformedTag`] for non-finite `chad` values or invalid fallback white points.
    pub fn compile_with_chad(
        src: &IccMatrixProfile,
        src_chad: Option<[[f64; 3]; 3]>,
        dst: &IccMatrixProfile,
        dst_chad: Option<[[f64; 3]; 3]>,
        intent: RenderingIntent,
    ) -> Result<Self, IccError> {
        let inv_dst = invert_3x3(primary_matrix(dst))?;
        let adapt = if intent == RenderingIntent::AbsoluteColorimetric {
            let src_c = match src_chad {
                Some(c) => checked_chad(c)?,
                None => bradford_cat_matrix(src.wtpt, D50_WHITE)?,
            };
            let dst_c = match dst_chad {
                Some(c) => checked_chad(c)?,
                None => bradford_cat_matrix(dst.wtpt, D50_WHITE)?,
            };
            // Singularity of dst_chad would make the result non-invertible as well.
            invert_3x3(dst_c)?;
            mat_mul(dst_c, invert_3x3(src_c)?)
        } else {
            for c in [src_chad, dst_chad].into_iter().flatten() {
                invert_3x3(checked_chad(c)?)?;
            }
            IDENTITY
        };
        let matrix = mat_mul(inv_dst, mat_mul(adapt, primary_matrix(src)));
        if !matrix.iter().flatten().all(|v| v.is_finite()) {
            return Err(IccError::SingularMatrix);
        }
        Ok(Self {
            matrix,
            src_trc: [src.r_trc.clone(), src.g_trc.clone(), src.b_trc.clone()],
            dst_trc: [dst.r_trc.clone(), dst.g_trc.clone(), dst.b_trc.clone()],
            intent,
        })
    }

    /// The precompiled linear RGB→RGB matrix.
    #[must_use]
    pub fn linear_matrix(&self) -> [[f64; 3]; 3] {
        self.matrix
    }

    /// The rendering intent this transform was compiled for.
    #[must_use]
    pub fn intent(&self) -> RenderingIntent {
        self.intent
    }

    /// Transforms one encoded RGB sample (output clamped to `[0, 1]` by the destination TRC).
    #[must_use]
    pub fn apply_rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        let lin = [
            self.src_trc[0].eval_to_linear(rgb[0]),
            self.src_trc[1].eval_to_linear(rgb[1]),
            self.src_trc[2].eval_to_linear(rgb[2]),
        ];
        let out = mul3(self.matrix, lin);
        [
            self.dst_trc[0].eval_from_linear(out[0]),
            self.dst_trc[1].eval_from_linear(out[1]),
            self.dst_trc[2].eval_from_linear(out[2]),
        ]
    }

    /// Transforms every RGB sample in place.
    pub fn apply_rgb_slice(&self, pixels: &mut [[f64; 3]]) {
        if pixels.len() >= 16_384 {
            Pool::shared().run(|| {
                pixels.par_chunks_mut(4096).for_each(|chunk| {
                    for px in chunk {
                        *px = self.apply_rgb(*px);
                    }
                });
            });
        } else {
            for px in pixels {
                *px = self.apply_rgb(*px);
            }
        }
    }

    /// Transforms RGB of every RGBA `f32` pixel in place; alpha is preserved bit-identically.
    pub fn apply_rgba_f32_slice(&self, pixels: &mut [[f32; 4]]) {
        if pixels.len() >= 16_384 {
            Pool::shared().run(|| {
                pixels.par_chunks_mut(4096).for_each(|chunk| {
                    for px in chunk {
                        let out =
                            self.apply_rgb([f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]);
                        px[0] = out[0] as f32;
                        px[1] = out[1] as f32;
                        px[2] = out[2] as f32;
                    }
                });
            });
        } else {
            for px in pixels {
                let out = self.apply_rgb([f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]);
                px[0] = out[0] as f32;
                px[1] = out[1] as f32;
                px[2] = out[2] as f32;
            }
        }
    }
}

fn checked_chad(c: [[f64; 3]; 3]) -> Result<[[f64; 3]; 3], IccError> {
    if c.iter().flatten().all(|v| v.is_finite()) {
        Ok(c)
    } else {
        Err(IccError::MalformedTag("non-finite chad value".into()))
    }
}

/// Builds a D50-adapted RGB→XYZ matrix (columns = primaries) from chromaticities and a white point.
fn primaries_to_d50_matrix(
    r: [f64; 2],
    g: [f64; 2],
    b: [f64; 2],
    white: [f64; 3],
) -> [[f64; 3]; 3] {
    let xyz = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
    let (xr, xg, xb) = (xyz(r), xyz(g), xyz(b));
    let p = [
        [xr[0], xg[0], xb[0]],
        [xr[1], xg[1], xb[1]],
        [xr[2], xg[2], xb[2]],
    ];
    // Standard primaries are never collinear; the white-point solve cannot be singular.
    let s = invert_3x3(p).map_or([1.0; 3], |inv| mul3(inv, white));
    let scaled = [
        [p[0][0] * s[0], p[0][1] * s[1], p[0][2] * s[2]],
        [p[1][0] * s[0], p[1][1] * s[1], p[1][2] * s[2]],
        [p[2][0] * s[0], p[2][1] * s[1], p[2][2] * s[2]],
    ];
    mat_mul(bradford_or_identity(white, D50_WHITE), scaled)
}

/// Bradford matrix between constant, validated white points.
fn bradford_or_identity(src: [f64; 3], dst: [f64; 3]) -> [[f64; 3]; 3] {
    bradford_cat_matrix(src, dst).unwrap_or(IDENTITY)
}

fn profile_from(m: [[f64; 3]; 3], trc: IccCurve) -> IccMatrixProfile {
    IccMatrixProfile {
        r_xyz: [m[0][0], m[1][0], m[2][0]],
        g_xyz: [m[0][1], m[1][1], m[2][1]],
        b_xyz: [m[0][2], m[1][2], m[2][2]],
        wtpt: D50_WHITE,
        r_trc: trc.clone(),
        g_trc: trc.clone(),
        b_trc: trc,
    }
}

/// Built-in ITU-R BT.2020 (D65 primaries Bradford-adapted to D50, BT.2020 OETF as `para` type 3).
#[must_use]
pub fn builtin_rec2020_icc() -> IccMatrixProfile {
    const ALPHA: f64 = 1.099_296_826_809_44;
    const BETA: f64 = 0.018_053_968_510_807;
    let trc = IccCurve::Parametric {
        func_type: 3,
        params: [
            1.0 / 0.45,
            1.0 / ALPHA,
            (ALPHA - 1.0) / ALPHA,
            1.0 / 4.5,
            4.5 * BETA,
            0.0,
            0.0,
        ],
    };
    let m = primaries_to_d50_matrix([0.708, 0.292], [0.170, 0.797], [0.131, 0.046], D65_WHITE);
    profile_from(m, trc)
}

/// Built-in Adobe RGB (1998) (D65 primaries Bradford-adapted to D50, gamma 563/256).
#[must_use]
pub fn builtin_adobe_rgb_icc() -> IccMatrixProfile {
    let m = primaries_to_d50_matrix([0.64, 0.33], [0.21, 0.71], [0.15, 0.06], D65_WHITE);
    profile_from(m, IccCurve::Gamma(563.0 / 256.0))
}

/// Built-in ACEScg (AP1 primaries, ACES white Bradford-adapted to D50, linear TRC).
#[must_use]
pub fn builtin_acescg_icc() -> IccMatrixProfile {
    let m = primaries_to_d50_matrix([0.713, 0.293], [0.165, 0.830], [0.128, 0.044], D60_WHITE);
    profile_from(m, IccCurve::Gamma(1.0))
}

/// `chad` matrix for ACEScg: Bradford from the ACES white ([`D60_WHITE`]) to D50.
#[must_use]
pub fn builtin_acescg_chad() -> [[f64; 3]; 3] {
    bradford_or_identity(D60_WHITE, D50_WHITE)
}

/// `chad` matrix for D65-native profiles (sRGB, Display P3, BT.2020, Adobe RGB): Bradford D65→D50.
#[must_use]
pub fn builtin_d65_to_d50_chad() -> [[f64; 3]; 3] {
    bradford_or_identity(D65_WHITE, D50_WHITE)
}
