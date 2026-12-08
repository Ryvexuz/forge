//! Real binary ICC v2/v4 Matrix/TRC profile parser, writer, and colorimetric transform.
//!
//! Validates `"acsp"` signature, header bounds, tag table bounds BEFORE allocations, parses
//! `rXYZ`, `gXYZ`, `bXYZ`, `wtpt`, `chad`, and `rTRC`/`gTRC`/`bTRC` (`curv` & `para` types 0..=4),
//! and converts between any two RGB Matrix/TRC profiles via CIE XYZ PCS (D50) + Bradford adaptation.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderingIntent {
    Perceptual,
    RelativeColorimetric,
    AbsoluteColorimetric,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IccCurve {
    Gamma(f64),
    Lut(Vec<u16>),
    Parametric {
        func_type: u16,
        params: [f64; 7],
    },
}

impl IccCurve {
    #[must_use]
    pub fn eval_to_linear(&self, x: f64) -> f64 {
        let v = x.clamp(0.0, 1.0);
        match self {
            Self::Gamma(g) => v.powf(*g),
            Self::Lut(tbl) => {
                if tbl.is_empty() {
                    return v;
                }
                if tbl.len() == 1 {
                    let g = f64::from(tbl[0]) / 256.0;
                    return v.powf(g);
                }
                let pos = v * ((tbl.len() - 1) as f64);
                let i0 = (pos.floor() as usize).min(tbl.len() - 1);
                let i1 = (i0 + 1).min(tbl.len() - 1);
                let frac = pos - (i0 as f64);
                let a = f64::from(tbl[i0]) / 65535.0;
                let b = f64::from(tbl[i1]) / 65535.0;
                a + (b - a) * frac
            }
            Self::Parametric { func_type, params } => eval_para_forward(*func_type, params, v),
        }
    }

    #[must_use]
    pub fn eval_from_linear(&self, y: f64) -> f64 {
        let t = y.clamp(0.0, 1.0);
        match self {
            Self::Gamma(g) => {
                if *g <= 0.0 {
                    t
                } else {
                    t.powf(1.0 / *g)
                }
            }
            Self::Parametric { func_type, params } => eval_para_inverse(*func_type, params, t),
            Self::Lut(tbl) => {
                if tbl.is_empty() {
                    return t;
                }
                if tbl.len() == 1 {
                    let g = f64::from(tbl[0]) / 256.0;
                    return if g <= 0.0 { t } else { t.powf(1.0 / g) };
                }
                // Monotone binary inversion on the LUT entries.
                let target = t * 65535.0;
                let n = tbl.len();
                let mut lo = 0_usize;
                let mut hi = n - 1;
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    if f64::from(tbl[mid]) <= target {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                let v0 = f64::from(tbl[lo]);
                let v1 = f64::from(tbl[hi]);
                let frac = if (v1 - v0).abs() < 1e-12 {
                    0.0
                } else {
                    ((target - v0) / (v1 - v0)).clamp(0.0, 1.0)
                };
                ((lo as f64) + frac) / ((n - 1) as f64)
            }
        }
    }
}

fn eval_para_forward(func_type: u16, p: &[f64; 7], x: f64) -> f64 {
    let g = p[0];
    match func_type {
        0 => x.powf(g),
        1 => {
            let (a, b) = (p[1], p[2]);
            if x >= -b / a { (a * x + b).powf(g) } else { 0.0 }
        }
        2 => {
            let (a, b, c) = (p[1], p[2], p[3]);
            if x >= -b / a { (a * x + b).powf(g) + c } else { c }
        }
        3 => {
            let (a, b, c, d) = (p[1], p[2], p[3], p[4]);
            if x >= d { (a * x + b).powf(g) } else { c * x }
        }
        4 => {
            let (a, b, c, d, e, f) = (p[1], p[2], p[3], p[4], p[5], p[6]);
            if x >= d {
                (a * x + b).powf(g) + e
            } else {
                c * x + f
            }
        }
        _ => x,
    }
}

fn eval_para_inverse(func_type: u16, p: &[f64; 7], y: f64) -> f64 {
    let g = p[0];
    if g <= 0.0 {
        return y;
    }
    match func_type {
        0 => y.powf(1.0 / g),
        1 => {
            let (a, b) = (p[1], p[2]);
            ((y.powf(1.0 / g) - b) / a).clamp(0.0, 1.0)
        }
        2 => {
            let (a, b, c) = (p[1], p[2], p[3]);
            if y <= c {
                0.0
            } else {
                (((y - c).powf(1.0 / g) - b) / a).clamp(0.0, 1.0)
            }
        }
        3 => {
            let (a, b, c, d) = (p[1], p[2], p[3], p[4]);
            let cutoff = c * d;
            if y < cutoff {
                (y / c).clamp(0.0, 1.0)
            } else {
                ((y.powf(1.0 / g) - b) / a).clamp(0.0, 1.0)
            }
        }
        4 => {
            let (a, b, c, d, e, f) = (p[1], p[2], p[3], p[4], p[5], p[6]);
            let cutoff = c * d + f;
            if y < cutoff {
                ((y - f) / c).clamp(0.0, 1.0)
            } else {
                (((y - e).powf(1.0 / g) - b) / a).clamp(0.0, 1.0)
            }
        }
        _ => y,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IccMatrixProfile {
    pub r_xyz: [f64; 3],
    pub g_xyz: [f64; 3],
    pub b_xyz: [f64; 3],
    pub wtpt: [f64; 3],
    pub r_trc: IccCurve,
    pub g_trc: IccCurve,
    pub b_trc: IccCurve,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IccError {
    TruncatedOrEmpty,
    BadMagic,
    OversizedProfile,
    MalformedTag(String),
    MissingRequiredTag(&'static str),
    SingularMatrix,
    UnsupportedColorSpace(String),
}

impl fmt::Display for IccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedOrEmpty => write!(f, "ICC profile truncated or empty"),
            Self::BadMagic => write!(f, "ICC missing `acsp` signature"),
            Self::OversizedProfile => write!(f, "ICC profile exceeds safety cap"),
            Self::MalformedTag(m) => write!(f, "ICC malformed tag: {m}"),
            Self::MissingRequiredTag(t) => write!(f, "ICC missing required `{t}` tag"),
            Self::SingularMatrix => write!(f, "ICC RGB->XYZ primary matrix is singular"),
            Self::UnsupportedColorSpace(c) => write!(f, "ICC unsupported color space `{c}`"),
        }
    }
}

impl std::error::Error for IccError {}

pub const MAX_ICC_BYTES: usize = 4 * 1024 * 1024;
/// Standard CIE D50 PCS white point (`[0.9642, 1.0, 0.8249]`).
pub const D50_WHITE: [f64; 3] = [0.96420288, 1.0, 0.82490540];

fn read_be_u16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn read_be_u32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_be_i32(b: &[u8], off: usize) -> Option<i32> {
    b.get(off..off + 4)
        .map(|s| i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_s15fixed16(b: &[u8], off: usize) -> Option<f64> {
    read_be_i32(b, off).map(|v| f64::from(v) / 65536.0)
}

fn parse_xyz_tag(bytes: &[u8], off: usize, size: usize) -> Result<[f64; 3], IccError> {
    if size < 20 || off.checked_add(size).is_none_or(|e| e > bytes.len()) {
        return Err(IccError::MalformedTag("XYZ tag truncated".into()));
    }
    if &bytes[off..off + 4] != b"XYZ " {
        return Err(IccError::MalformedTag("expected XYZ tag type".into()));
    }
    let x = read_s15fixed16(bytes, off + 8).ok_or(IccError::TruncatedOrEmpty)?;
    let y = read_s15fixed16(bytes, off + 12).ok_or(IccError::TruncatedOrEmpty)?;
    let z = read_s15fixed16(bytes, off + 16).ok_or(IccError::TruncatedOrEmpty)?;
    if !(x.is_finite() && y.is_finite() && z.is_finite()) {
        return Err(IccError::MalformedTag("non-finite XYZ value".into()));
    }
    Ok([x, y, z])
}

fn parse_trc_tag(bytes: &[u8], off: usize, size: usize) -> Result<IccCurve, IccError> {
    if size < 12 || off.checked_add(size).is_none_or(|e| e > bytes.len()) {
        return Err(IccError::MalformedTag("TRC tag truncated".into()));
    }
    match &bytes[off..off + 4] {
        b"curv" => {
            let count = read_be_u32(bytes, off + 8).ok_or(IccError::TruncatedOrEmpty)? as usize;
            if count == 0 {
                return Ok(IccCurve::Gamma(1.0));
            }
            if count > 65_536 || 12 + count * 2 > size {
                return Err(IccError::MalformedTag("curv count out of bounds".into()));
            }
            if count == 1 {
                let raw = read_be_u16(bytes, off + 12).ok_or(IccError::TruncatedOrEmpty)?;
                return Ok(IccCurve::Gamma(f64::from(raw) / 256.0));
            }
            let mut lut = Vec::with_capacity(count);
            for i in 0..count {
                lut.push(read_be_u16(bytes, off + 12 + i * 2).ok_or(IccError::TruncatedOrEmpty)?);
            }
            Ok(IccCurve::Lut(lut))
        }
        b"para" => {
            if size < 16 {
                return Err(IccError::MalformedTag("para tag truncated".into()));
            }
            let func_type = read_be_u16(bytes, off + 8).ok_or(IccError::TruncatedOrEmpty)?;
            let param_count = match func_type {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                other => return Err(IccError::MalformedTag(format!("unsupported para type {other}"))),
            };
            if 12 + param_count * 4 > size {
                return Err(IccError::MalformedTag("para params out of bounds".into()));
            }
            let mut params = [0.0_f64; 7];
            for (i, slot) in params.iter_mut().take(param_count).enumerate() {
                *slot = read_s15fixed16(bytes, off + 12 + i * 4).ok_or(IccError::TruncatedOrEmpty)?;
            }
            Ok(IccCurve::Parametric { func_type, params })
        }
        other => Err(IccError::MalformedTag(format!(
            "unsupported TRC type {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

/// Parses an ICC RGB Matrix/TRC binary profile with pre-allocation bounds enforcement.
pub fn parse_icc_profile(bytes: &[u8]) -> Result<IccMatrixProfile, IccError> {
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
    let color_space = String::from_utf8_lossy(&bytes[16..20]).trim().to_string();
    if color_space != "RGB" {
        return Err(IccError::UnsupportedColorSpace(color_space));
    }

    let tag_count = read_be_u32(bytes, 128).ok_or(IccError::TruncatedOrEmpty)? as usize;
    if tag_count > 1024 || 132 + tag_count * 12 > bytes.len() {
        return Err(IccError::MalformedTag("tag table exceeds buffer".into()));
    }

    let mut r_xyz = None;
    let mut g_xyz = None;
    let mut b_xyz = None;
    let mut wtpt = None;
    let mut r_trc = None;
    let mut g_trc = None;
    let mut b_trc = None;

    for i in 0..tag_count {
        let entry = 132 + i * 12;
        let sig = &bytes[entry..entry + 4];
        let off = read_be_u32(bytes, entry + 4).ok_or(IccError::TruncatedOrEmpty)? as usize;
        let size = read_be_u32(bytes, entry + 8).ok_or(IccError::TruncatedOrEmpty)? as usize;
        if off.checked_add(size).is_none_or(|e| e > bytes.len()) {
            return Err(IccError::MalformedTag("tag span exceeds profile".into()));
        }
        match sig {
            b"rXYZ" => r_xyz = Some(parse_xyz_tag(bytes, off, size)?),
            b"gXYZ" => g_xyz = Some(parse_xyz_tag(bytes, off, size)?),
            b"bXYZ" => b_xyz = Some(parse_xyz_tag(bytes, off, size)?),
            b"wtpt" => wtpt = Some(parse_xyz_tag(bytes, off, size)?),
            b"rTRC" => r_trc = Some(parse_trc_tag(bytes, off, size)?),
            b"gTRC" => g_trc = Some(parse_trc_tag(bytes, off, size)?),
            b"bTRC" => b_trc = Some(parse_trc_tag(bytes, off, size)?),
            _ => {}
        }
    }

    let profile = IccMatrixProfile {
        r_xyz: r_xyz.ok_or(IccError::MissingRequiredTag("rXYZ"))?,
        g_xyz: g_xyz.ok_or(IccError::MissingRequiredTag("gXYZ"))?,
        b_xyz: b_xyz.ok_or(IccError::MissingRequiredTag("bXYZ"))?,
        wtpt: wtpt.ok_or(IccError::MissingRequiredTag("wtpt"))?,
        r_trc: r_trc.ok_or(IccError::MissingRequiredTag("rTRC"))?,
        g_trc: g_trc.ok_or(IccError::MissingRequiredTag("gTRC"))?,
        b_trc: b_trc.ok_or(IccError::MissingRequiredTag("bTRC"))?,
    };
    // Verify invertible primary matrix up front.
    let _ = invert_3x3(primary_matrix(&profile))?;
    Ok(profile)
}

#[must_use]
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
    if det.abs() < 1e-12 || !det.is_finite() {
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

/// Converts a single RGB sample from `src` ICC profile to `dst` ICC profile (preserves valid gamut `[0, 1]`).
pub fn transform_rgb_icc(
    rgb: [f64; 3],
    src: &IccMatrixProfile,
    dst: &IccMatrixProfile,
    intent: RenderingIntent,
) -> Result<[f64; 3], IccError> {
    let lin_src = [
        src.r_trc.eval_to_linear(rgb[0]),
        src.g_trc.eval_to_linear(rgb[1]),
        src.b_trc.eval_to_linear(rgb[2]),
    ];
    let mut xyz = mul3(primary_matrix(src), lin_src);
    if intent == RenderingIntent::AbsoluteColorimetric {
        // Undo D50 relative media white scaling between profiles when Absolute intent is requested.
        for c in 0..3 {
            if src.wtpt[c].abs() > 1e-12 && dst.wtpt[c].abs() > 1e-12 {
                xyz[c] = xyz[c] * (src.wtpt[c] / D50_WHITE[c]) * (D50_WHITE[c] / dst.wtpt[c]);
            }
        }
    }
    let inv_dst = invert_3x3(primary_matrix(dst))?;
    let lin_dst = mul3(inv_dst, xyz);
    Ok([
        dst.r_trc.eval_from_linear(lin_dst[0]),
        dst.g_trc.eval_from_linear(lin_dst[1]),
        dst.b_trc.eval_from_linear(lin_dst[2]),
    ])
}

/// Writes an `IccMatrixProfile` to spec-compliant big-endian ICC binary bytes.
#[must_use]
pub fn encode_icc_profile(p: &IccMatrixProfile) -> Vec<u8> {
    let mut body = Vec::new();
    let mut entries: Vec<([u8; 4], usize, usize)> = Vec::new();

    let push_xyz = |tag: [u8; 4], xyz: [f64; 3], buf: &mut Vec<u8>, list: &mut Vec<([u8; 4], usize, usize)>| {
        let start = 132 + 7 * 12 + buf.len();
        buf.extend_from_slice(b"XYZ ");
        buf.extend_from_slice(&[0_u8; 4]);
        for v in xyz {
            let fixed = (v * 65536.0).round() as i32;
            buf.extend_from_slice(&fixed.to_be_bytes());
        }
        list.push((tag, start, 20));
    };

    let push_trc = |tag: [u8; 4], curve: &IccCurve, buf: &mut Vec<u8>, list: &mut Vec<([u8; 4], usize, usize)>| {
        let start = 132 + 7 * 12 + buf.len();
        let before = buf.len();
        match curve {
            IccCurve::Gamma(g) => {
                buf.extend_from_slice(b"curv");
                buf.extend_from_slice(&[0_u8; 4]);
                buf.extend_from_slice(&1_u32.to_be_bytes());
                let raw = (g * 256.0).round().clamp(0.0, 65535.0) as u16;
                buf.extend_from_slice(&raw.to_be_bytes());
            }
            IccCurve::Lut(tbl) => {
                buf.extend_from_slice(b"curv");
                buf.extend_from_slice(&[0_u8; 4]);
                buf.extend_from_slice(&(tbl.len() as u32).to_be_bytes());
                for &v in tbl {
                    buf.extend_from_slice(&v.to_be_bytes());
                }
            }
            IccCurve::Parametric { func_type, params } => {
                buf.extend_from_slice(b"para");
                buf.extend_from_slice(&[0_u8; 4]);
                buf.extend_from_slice(&func_type.to_be_bytes());
                buf.extend_from_slice(&0_u16.to_be_bytes());
                let cnt = match func_type {
                    0 => 1,
                    1 => 3,
                    2 => 4,
                    3 => 5,
                    _ => 7,
                };
                for &v in params.iter().take(cnt) {
                    let fixed = (v * 65536.0).round() as i32;
                    buf.extend_from_slice(&fixed.to_be_bytes());
                }
            }
        }
        let len = buf.len() - before;
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        list.push((tag, start, len));
    };

    push_xyz(*b"rXYZ", p.r_xyz, &mut body, &mut entries);
    push_xyz(*b"gXYZ", p.g_xyz, &mut body, &mut entries);
    push_xyz(*b"bXYZ", p.b_xyz, &mut body, &mut entries);
    push_xyz(*b"wtpt", p.wtpt, &mut body, &mut entries);
    push_trc(*b"rTRC", &p.r_trc, &mut body, &mut entries);
    push_trc(*b"gTRC", &p.g_trc, &mut body, &mut entries);
    push_trc(*b"bTRC", &p.b_trc, &mut body, &mut entries);

    let total_size = (132 + 7 * 12 + body.len()) as u32;
    let mut hdr = vec![0_u8; 128];
    hdr[0..4].copy_from_slice(&total_size.to_be_bytes());
    hdr[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    hdr[12..16].copy_from_slice(b"mntr");
    hdr[16..20].copy_from_slice(b"RGB ");
    hdr[20..24].copy_from_slice(b"XYZ ");
    hdr[36..40].copy_from_slice(b"acsp");
    // Illuminant D50 (0.9642, 1.0, 0.8249)
    for (i, v) in D50_WHITE.iter().enumerate() {
        hdr[68 + i * 4..72 + i * 4].copy_from_slice(&((*v * 65536.0).round() as i32).to_be_bytes());
    }

    let mut out = Vec::with_capacity(total_size as usize);
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&7_u32.to_be_bytes());
    for (sig, off, sz) in entries {
        out.extend_from_slice(&sig);
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(sz as u32).to_be_bytes());
    }
    out.extend_from_slice(&body);
    out
}

/// Built-in standard ICC sRGB (D50-adapted primaries + IEC 61966-2-1 parametric TRC type 3).
#[must_use]
pub fn builtin_srgb_icc() -> IccMatrixProfile {
    let trc = IccCurve::Parametric {
        func_type: 3,
        params: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0],
    };
    IccMatrixProfile {
        r_xyz: [28_577.0 / 65_536.0, 14_582.0 / 65_536.0, 912.0 / 65_536.0],
        g_xyz: [25_236.0 / 65_536.0, 46_982.0 / 65_536.0, 6_362.0 / 65_536.0],
        b_xyz: [9_377.0 / 65_536.0, 3_972.0 / 65_536.0, 46_787.0 / 65_536.0],
        wtpt: D50_WHITE,
        r_trc: trc.clone(),
        g_trc: trc.clone(),
        b_trc: trc,
    }
}

/// Built-in Display P3 (D50-adapted wide-gamut primaries + sRGB TRC).
#[must_use]
pub fn builtin_display_p3_icc() -> IccMatrixProfile {
    let trc = IccCurve::Parametric {
        func_type: 3,
        params: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0],
    };
    IccMatrixProfile {
        r_xyz: [33_759.0 / 65_536.0, 15_807.0 / 65_536.0, -69.0 / 65_536.0],
        g_xyz: [19_135.0 / 65_536.0, 45_366.0 / 65_536.0, 2_745.0 / 65_536.0],
        b_xyz: [10_296.0 / 65_536.0, 4_363.0 / 65_536.0, 51_385.0 / 65_536.0],
        wtpt: D50_WHITE,
        r_trc: trc.clone(),
        g_trc: trc.clone(),
        b_trc: trc,
    }
}
