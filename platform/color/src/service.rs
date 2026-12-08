//! Versioned file-protocol request/response codec and PPM review image writer (`bwcol 1`).

use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::boundary::{BoundaryError, validate_request};
use crate::icc::{transform_rgb_icc};
use crate::linear::linear_to_srgb_u8;
use crate::ocio::{OcioViewConfig, apply_ocio_view};

pub const PROTOCOL_MAGIC: &[u8; 8] = b"BWCOL_v1";

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceResponse {
    pub width: u32,
    pub height: u32,
    pub float_rgb: Vec<[f32; 3]>,
    pub code_rgb: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    Boundary(BoundaryError),
    Codec(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boundary(e) => write!(f, "{e}"),
            Self::Codec(m) => write!(f, "color service codec error: {m}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// Runs one validated end-to-end color service transform:
/// ICC input profile -> linear/PCS -> dst working space -> OCIO view transform + display quantization.
pub fn process_color_request(
    width: u32,
    height: u32,
    rgba_f32: &[[f32; 4]],
    src_icc_bytes: &[u8],
    dst_icc_bytes: &[u8],
    intent_str: &str,
    view_cfg: OcioViewConfig,
) -> Result<ServiceResponse, ServiceError> {
    let req = validate_request(
        (width, height),
        rgba_f32,
        src_icc_bytes,
        dst_icc_bytes,
        intent_str,
        view_cfg,
        None,
    )
    .map_err(ServiceError::Boundary)?;

    let n = req.rgba_f32.len();
    let mut float_rgb = Vec::with_capacity(n);
    let mut code_rgb = Vec::with_capacity(n);

    for &px in req.rgba_f32 {
        let converted = transform_rgb_icc(
            [f64::from(px[0]), f64::from(px[1]), f64::from(px[2])],
            &req.src_profile,
            &req.dst_profile,
            req.intent,
        )
        .map_err(|e| ServiceError::Boundary(BoundaryError::Icc(e)))?;

        // Convert dst profile result to linear scene values via dst TRC, then run OCIO view.
        let lin = [
            req.dst_profile.r_trc.eval_to_linear(converted[0]),
            req.dst_profile.g_trc.eval_to_linear(converted[1]),
            req.dst_profile.b_trc.eval_to_linear(converted[2]),
        ];
        let view_srgb = apply_ocio_view(lin, &req.view_cfg);
        let f_out = [view_srgb[0] as f32, view_srgb[1] as f32, view_srgb[2] as f32];
        let c_out = [
            (view_srgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (view_srgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (view_srgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        float_rgb.push(f_out);
        code_rgb.push(c_out);
    }

    Ok(ServiceResponse {
        width: req.width,
        height: req.height,
        float_rgb,
        code_rgb,
    })
}

/// Encodes a `ServiceResponse` cleanly into `BWCOL_v1` canonical binary bytes.
#[must_use]
pub fn encode_response_v1(resp: &ServiceResponse) -> Vec<u8> {
    let n = resp.float_rgb.len();
    let mut out = Vec::with_capacity(16 + n * 15);
    out.extend_from_slice(PROTOCOL_MAGIC);
    out.extend_from_slice(&resp.width.to_le_bytes());
    out.extend_from_slice(&resp.height.to_le_bytes());
    for i in 0..n {
        for v in resp.float_rgb[i] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&resp.code_rgb[i]);
    }
    out
}

/// Decodes `BWCOL_v1` binary bytes back into a `ServiceResponse` checking bounds first.
pub fn decode_response_v1(bytes: &[u8]) -> Result<ServiceResponse, ServiceError> {
    if bytes.len() < 16 || &bytes[0..8] != PROTOCOL_MAGIC {
        return Err(ServiceError::Codec("bad magic or truncated response header".into()));
    }
    let width = u32::from_le_bytes(bytes[8..12].try_into().map_err(|_| ServiceError::Codec("width".into()))?);
    let height = u32::from_le_bytes(bytes[12..16].try_into().map_err(|_| ServiceError::Codec("height".into()))?);
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ServiceError::Codec("dimension overflow".into()))?;
    let expected = 16_usize
        .checked_add(px.checked_mul(15).ok_or_else(|| ServiceError::Codec("payload overflow".into()))?)
        .ok_or_else(|| ServiceError::Codec("payload overflow".into()))?;
    if bytes.len() != expected {
        return Err(ServiceError::Codec(format!(
            "byte length {} != expected {}",
            bytes.len(),
            expected
        )));
    }
    let mut float_rgb = Vec::with_capacity(px);
    let mut code_rgb = Vec::with_capacity(px);
    for chunk in bytes[16..].as_chunks::<15>().0 {
        let r = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let g = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let b = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        if !(r.is_finite() && g.is_finite() && b.is_finite()) {
            return Err(ServiceError::Codec("non-finite float in response".into()));
        }
        float_rgb.push([r, g, b]);
        code_rgb.push([chunk[12], chunk[13], chunk[14]]);
    }
    Ok(ServiceResponse {
        width,
        height,
        float_rgb,
        code_rgb,
    })
}

/// Writes an 8-bit PPM review image from linear RGB triples using sRGB encoding once.
pub fn write_linear_ppm(path: &Path, width: u32, height: u32, linear_rgb: &[[f32; 3]]) -> std::io::Result<()> {
    let f = File::create(path)?;
    let mut w = BufWriter::new(f);
    writeln!(w, "P6\n{width} {height}\n255")?;
    for px in linear_rgb {
        let bytes = [
            linear_to_srgb_u8(px[0]),
            linear_to_srgb_u8(px[1]),
            linear_to_srgb_u8(px[2]),
        ];
        w.write_all(&bytes)?;
    }
    w.flush()
}
