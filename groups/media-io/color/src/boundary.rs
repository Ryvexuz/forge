//! Validated fail-closed color pipeline request boundary.
//!
//! Rejects empty/truncated/oversized buffers & profiles, overflowing `width * height`,
//! duplicate/unknown request keys, invalid UTF-8, CR/LF/control chars in identifiers,
//! NaN/inf pixel values, missing config/view/intent, and hostile LUT paths (drive letters,
//! UNC, `..`, symlinks/reparse points) before allocation or output publication.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::icc::{IccError, IccMatrixProfile, RenderingIntent, parse_icc_profile};
use crate::ocio::{OcioError, OcioViewConfig};

pub const MAX_IMAGE_WIDTH: u32 = 16_384;
pub const MAX_IMAGE_HEIGHT: u32 = 16_384;
pub const MAX_BUFFER_PIXELS: usize = 67_108_864;

#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedColorRequest<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba_f32: &'a [[f32; 4]],
    pub src_profile: IccMatrixProfile,
    pub dst_profile: IccMatrixProfile,
    pub intent: RenderingIntent,
    pub view_cfg: OcioViewConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundaryError {
    InvalidIdentifier(String),
    InvalidDimensions(String),
    NonFiniteSample { pixel: usize, channel: usize },
    UnsafePath(String),
    MalformedRequest(String),
    Icc(IccError),
    Ocio(OcioError),
}

impl fmt::Display for BoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(m) => write!(f, "invalid identifier: {m}"),
            Self::InvalidDimensions(m) => write!(f, "invalid buffer dimensions: {m}"),
            Self::NonFiniteSample { pixel, channel } => {
                write!(f, "non-finite sample at pixel {pixel} channel {channel}")
            }
            Self::UnsafePath(p) => write!(f, "unsafe path rejected: `{p}`"),
            Self::MalformedRequest(m) => write!(f, "malformed color request: {m}"),
            Self::Icc(e) => write!(f, "{e}"),
            Self::Ocio(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BoundaryError {}

pub fn validate_identifier(label: &str, s: &str) -> Result<(), BoundaryError> {
    if s.is_empty()
        || s.len() > 128
        || s.chars()
            .any(|c| c.is_control() || c == '\r' || c == '\n' || c == '\u{2028}' || c == '\u{2029}')
    {
        return Err(BoundaryError::InvalidIdentifier(format!(
            "{label} empty or contains forbidden line separator/control chars"
        )));
    }
    Ok(())
}

pub fn validate_safe_rel_path(raw: &str) -> Result<(), BoundaryError> {
    if raw.is_empty()
        || raw.chars().any(|c| c.is_control() || c == ':')
        || raw.starts_with('/')
        || raw.starts_with('\\')
    {
        return Err(BoundaryError::UnsafePath(raw.to_string()));
    }
    for part in raw.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return Err(BoundaryError::UnsafePath(raw.to_string()));
        }
    }
    Ok(())
}

pub fn check_no_links(path: &Path) -> Result<(), BoundaryError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(BoundaryError::UnsafePath(path.display().to_string()));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(BoundaryError::UnsafePath(path.display().to_string()));
            }
        }
    }
    Ok(())
}

pub fn parse_intent(raw: &str) -> Result<RenderingIntent, BoundaryError> {
    validate_identifier("intent", raw)?;
    match raw {
        "relative_colorimetric" => Ok(RenderingIntent::RelativeColorimetric),
        "absolute_colorimetric" => Ok(RenderingIntent::AbsoluteColorimetric),
        "perceptual" => Ok(RenderingIntent::Perceptual),
        other => Err(BoundaryError::MalformedRequest(format!("unknown rendering intent `{other}`"))),
    }
}

/// Validates key=value color metadata blocks (strict UTF-8, no duplicates/unknown fields).
pub fn parse_metadata_kv(bytes: &[u8], allowed_keys: &[&str]) -> Result<BTreeMap<String, String>, BoundaryError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| BoundaryError::MalformedRequest("invalid UTF-8 in metadata".into()))?;
    if text.is_empty() {
        return Err(BoundaryError::MalformedRequest("empty metadata".into()));
    }
    let mut map = BTreeMap::new();
    for raw_line in text.split('\n') {
        if raw_line.contains('\r') {
            return Err(BoundaryError::MalformedRequest("forbidden CR character in metadata".into()));
        }
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(BoundaryError::MalformedRequest(format!("malformed line `{line}`")));
        };
        let key = k.trim();
        let val = v.trim();
        validate_identifier("key", key)?;
        validate_identifier("value", val)?;
        if !allowed_keys.contains(&key) {
            return Err(BoundaryError::MalformedRequest(format!("unknown field `{key}`")));
        }
        if map.insert(key.to_string(), val.to_string()).is_some() {
            return Err(BoundaryError::MalformedRequest(format!("duplicate field `{key}`")));
        }
    }
    Ok(map)
}

/// Validates every dimension, pixel sample, identifier, ICC profile, and OCIO config upfront.
pub fn validate_request<'a>(
    dims: (u32, u32),
    rgba_f32: &'a [[f32; 4]],
    src_icc_bytes: &[u8],
    dst_icc_bytes: &[u8],
    intent_str: &str,
    view_cfg: OcioViewConfig,
    lut_rel_path: Option<&str>,
) -> Result<ValidatedColorRequest<'a>, BoundaryError> {
    let (width, height) = dims;
    if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
        return Err(BoundaryError::InvalidDimensions(format!("{width}x{height} out of bounds")));
    }
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| BoundaryError::InvalidDimensions("width * height overflow".into()))?;
    if px > MAX_BUFFER_PIXELS || px != rgba_f32.len() {
        return Err(BoundaryError::InvalidDimensions(format!(
            "pixel count {px} != supplied {} (or exceeds {MAX_BUFFER_PIXELS})",
            rgba_f32.len()
        )));
    }
    for (p_idx, px_val) in rgba_f32.iter().enumerate() {
        for (c_idx, &v) in px_val.iter().enumerate() {
            if !v.is_finite() {
                return Err(BoundaryError::NonFiniteSample {
                    pixel: p_idx,
                    channel: c_idx,
                });
            }
        }
    }
    validate_identifier("config_id", &view_cfg.config_id)?;
    if !view_cfg.exposure_stops.is_finite() {
        return Err(BoundaryError::MalformedRequest("non-finite exposure_stops".into()));
    }
    if let Some(lut_path) = lut_rel_path {
        validate_safe_rel_path(lut_path)?;
        check_no_links(Path::new(lut_path))?;
    }

    let intent = parse_intent(intent_str)?;
    let src_profile = parse_icc_profile(src_icc_bytes).map_err(BoundaryError::Icc)?;
    let dst_profile = parse_icc_profile(dst_icc_bytes).map_err(BoundaryError::Icc)?;

    Ok(ValidatedColorRequest {
        width,
        height,
        rgba_f32,
        src_profile,
        dst_profile,
        intent,
        view_cfg,
    })
}
