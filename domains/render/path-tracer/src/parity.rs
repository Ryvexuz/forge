//! Versioned material capture manifest & strict real-time vs path-tracer parity judge.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::hash::sha256_hex;
use crate::integrator::image_error_metrics;
use crate::math::Vec3;

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialCapture {
    pub schema: String,
    pub renderer_id: String,
    pub case_id: String,
    pub material_rev: String,
    pub scene_rev: String,
    pub camera_rev: String,
    pub light_rev: String,
    pub color_space: String,
    pub width: u32,
    pub height: u32,
    pub roughness: f64,
    pub metallic: f64,
    pub linear_rgb: Vec<Vec3>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParityError {
    MissingCapture(&'static str),
    InvalidSchema(String),
    DuplicateField(String),
    NonFinitePixels,
    ProvenanceMismatch(&'static str),
    DimensionMismatch,
    ColorSpaceMismatch(String),
    PixelShaMismatch,
    Io(String),
    ToleranceExceeded {
        rel_rmse: String,
        abs_rmse: String,
        ref_rms: String,
    },
}

impl fmt::Display for ParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCapture(r) => write!(f, "missing material capture for `{r}`"),
            Self::InvalidSchema(s) => write!(f, "invalid capture schema `{s}`"),
            Self::DuplicateField(k) => write!(f, "duplicate capture field `{k}`"),
            Self::NonFinitePixels => write!(f, "capture contains NaN or Inf pixels"),
            Self::ProvenanceMismatch(field) => write!(f, "capture provenance mismatch on `{field}`"),
            Self::DimensionMismatch => write!(f, "capture dimensions mismatch"),
            Self::ColorSpaceMismatch(c) => write!(f, "color space `{c}` is not linear_rec709"),
            Self::PixelShaMismatch => write!(f, "capture pixel_sha256 does not match payload"),
            Self::Io(e) => write!(f, "capture I/O error: {e}"),
            Self::ToleranceExceeded {
                rel_rmse,
                abs_rmse,
                ref_rms,
            } => write!(
                f,
                "material parity exceeded budget: rel_rmse={rel_rmse} abs_rmse={abs_rmse} ref_rms={ref_rms}"
            ),
        }
    }
}

impl std::error::Error for ParityError {}

impl MaterialCapture {
    #[must_use]
    pub fn to_manifest_text(&self) -> String {
        let mut bytes = Vec::with_capacity(self.linear_rgb.len() * 24);
        for px in &self.linear_rgb {
            bytes.extend_from_slice(&px.x.to_bits().to_le_bytes());
            bytes.extend_from_slice(&px.y.to_bits().to_le_bytes());
            bytes.extend_from_slice(&px.z.to_bits().to_le_bytes());
        }
        let pixel_sha256 = sha256_hex(&bytes);
        format!(
            "schema={}\nrenderer_id={}\ncase_id={}\nmaterial_rev={}\nscene_rev={}\ncamera_rev={}\nlight_rev={}\ncolor_space={}\nwidth={}\nheight={}\nroughness={:.6}\nmetallic={:.6}\npixel_sha256={pixel_sha256}\n",
            self.schema,
            self.renderer_id,
            self.case_id,
            self.material_rev,
            self.scene_rev,
            self.camera_rev,
            self.light_rev,
            self.color_space,
            self.width,
            self.height,
            self.roughness,
            self.metallic
        )
    }
}

pub fn validate_manifest_metadata(text: &str) -> Result<BTreeMap<String, String>, ParityError> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(ParityError::InvalidSchema(trimmed.to_string()));
        };
        let key = k.trim().to_string();
        if map.contains_key(&key) {
            return Err(ParityError::DuplicateField(key));
        }
        map.insert(key, v.trim().to_string());
    }
    if map.get("schema").map(String::as_str) != Some("capture_v1") {
        return Err(ParityError::InvalidSchema(
            map.get("schema").cloned().unwrap_or_default(),
        ));
    }
    Ok(map)
}

const MAX_CAPTURE_PIXELS: usize = 16_777_216;

/// Returns `<scratch_root>/path-tracer/realtime_25_captures`.
#[must_use]
pub fn realtime_capture_dir(scratch_root: &Path) -> PathBuf {
    scratch_root
        .join("path-tracer")
        .join("realtime_25_captures")
}

fn req_field<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, ParityError> {
    map.get(key)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParityError::InvalidSchema(format!("missing `{key}`")))
}

fn is_safe_case_id(case_id: &str) -> bool {
    !case_id.is_empty()
        && case_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Loads `<case_id>.meta.txt` and `<case_id>.f64rgb` from `dir`, verifying schema, SHA-256,
/// dimensions, `linear_rec709` color space, and finite f64 RGB pixels.
pub fn load_material_capture(dir: &Path, case_id: &str) -> Result<MaterialCapture, ParityError> {
    if !is_safe_case_id(case_id) {
        return Err(ParityError::InvalidSchema(format!("unsafe case_id `{case_id}`")));
    }
    let meta_path = dir.join(format!("{case_id}.meta.txt"));
    let meta_text = fs::read_to_string(&meta_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ParityError::MissingCapture("realtime_2.5")
        } else {
            ParityError::Io(format!("{}: {e}", meta_path.display()))
        }
    })?;
    let map = validate_manifest_metadata(&meta_text)?;

    let renderer_id = req_field(&map, "renderer_id")?.to_string();
    let manifest_case = req_field(&map, "case_id")?;
    if manifest_case != case_id {
        return Err(ParityError::ProvenanceMismatch("case_id"));
    }
    let material_rev = req_field(&map, "material_rev")?.to_string();
    let scene_rev = req_field(&map, "scene_rev")?.to_string();
    let camera_rev = req_field(&map, "camera_rev")?.to_string();
    let light_rev = req_field(&map, "light_rev")?.to_string();
    let color_space = req_field(&map, "color_space")?.to_string();
    if color_space != "linear_rec709" {
        return Err(ParityError::ColorSpaceMismatch(color_space));
    }

    let width: u32 = req_field(&map, "width")?
        .parse()
        .map_err(|_| ParityError::DimensionMismatch)?;
    let height: u32 = req_field(&map, "height")?
        .parse()
        .map_err(|_| ParityError::DimensionMismatch)?;
    if width == 0 || height == 0 {
        return Err(ParityError::DimensionMismatch);
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&n| n <= MAX_CAPTURE_PIXELS)
        .ok_or(ParityError::DimensionMismatch)?;
    let expected_bytes = pixel_count
        .checked_mul(24)
        .ok_or(ParityError::DimensionMismatch)?;

    let roughness: f64 = req_field(&map, "roughness")?
        .parse()
        .map_err(|_| ParityError::InvalidSchema("roughness".into()))?;
    let metallic: f64 = req_field(&map, "metallic")?
        .parse()
        .map_err(|_| ParityError::InvalidSchema("metallic".into()))?;
    if !roughness.is_finite()
        || !(0.0..=1.0).contains(&roughness)
        || !metallic.is_finite()
        || !(0.0..=1.0).contains(&metallic)
    {
        return Err(ParityError::InvalidSchema("roughness/metallic out of range".into()));
    }

    let expected_sha = req_field(&map, "pixel_sha256")?;
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(ParityError::InvalidSchema("pixel_sha256".into()));
    }

    let payload_path = dir.join(format!("{case_id}.f64rgb"));
    let payload = fs::read(&payload_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ParityError::MissingCapture("realtime_2.5")
        } else {
            ParityError::Io(format!("{}: {e}", payload_path.display()))
        }
    })?;
    if payload.len() != expected_bytes {
        return Err(ParityError::DimensionMismatch);
    }
    if sha256_hex(&payload) != expected_sha {
        return Err(ParityError::PixelShaMismatch);
    }

    let mut linear_rgb = Vec::with_capacity(pixel_count);
    let (chunks, _) = payload.as_chunks::<24>();
    for chunk in chunks {
        let x = f64::from_le_bytes(chunk[0..8].try_into().expect("8 bytes"));
        let y = f64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes"));
        let z = f64::from_le_bytes(chunk[16..24].try_into().expect("8 bytes"));
        let px = Vec3::new(x, y, z);
        if !px.is_finite() {
            return Err(ParityError::NonFinitePixels);
        }
        linear_rgb.push(px);
    }

    Ok(MaterialCapture {
        schema: "capture_v1".into(),
        renderer_id,
        case_id: case_id.to_string(),
        material_rev,
        scene_rev,
        camera_rev,
        light_rev,
        color_space,
        width,
        height,
        roughness,
        metallic,
        linear_rgb,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParityReport {
    pub rel_rmse: f64,
    pub abs_rmse: f64,
    pub ref_rms: f64,
}

/// Strictly compares a Node 2.5 real-time capture against a Node 3.5 path-traced swatch capture.
pub fn judge_material_parity(
    rt: Option<&MaterialCapture>,
    pt: Option<&MaterialCapture>,
    max_rel_rmse: f64,
    near_black_abs_rmse: f64,
) -> Result<ParityReport, ParityError> {
    let rt = rt.ok_or(ParityError::MissingCapture("realtime_2.5"))?;
    let pt = pt.ok_or(ParityError::MissingCapture("path_tracer_3.5"))?;
    if rt.schema != "capture_v1" || pt.schema != "capture_v1" {
        return Err(ParityError::InvalidSchema(rt.schema.clone()));
    }
    if rt.color_space != "linear_rec709" {
        return Err(ParityError::ColorSpaceMismatch(rt.color_space.clone()));
    }
    if pt.color_space != "linear_rec709" {
        return Err(ParityError::ColorSpaceMismatch(pt.color_space.clone()));
    }
    if rt.width != pt.width
        || rt.height != pt.height
        || rt.linear_rgb.len() != pt.linear_rgb.len()
        || rt.linear_rgb.len() != (rt.width as usize) * (rt.height as usize)
    {
        return Err(ParityError::DimensionMismatch);
    }
    if rt.case_id != pt.case_id {
        return Err(ParityError::ProvenanceMismatch("case_id"));
    }
    if rt.material_rev != pt.material_rev || (rt.roughness - pt.roughness).abs() > 1e-9 || (rt.metallic - pt.metallic).abs() > 1e-9 {
        return Err(ParityError::ProvenanceMismatch("material_rev"));
    }
    if rt.scene_rev != pt.scene_rev {
        return Err(ParityError::ProvenanceMismatch("scene_rev"));
    }
    if rt.camera_rev != pt.camera_rev {
        return Err(ParityError::ProvenanceMismatch("camera_rev"));
    }
    if rt.light_rev != pt.light_rev {
        return Err(ParityError::ProvenanceMismatch("light_rev"));
    }
    if rt.linear_rgb.iter().any(|p| !p.is_finite()) || pt.linear_rgb.iter().any(|p| !p.is_finite()) {
        return Err(ParityError::NonFinitePixels);
    }

    let (rel_rmse, _mse, abs_rmse, ref_rms) = image_error_metrics(&rt.linear_rgb, &pt.linear_rgb);
    let pass = if ref_rms < near_black_abs_rmse {
        abs_rmse <= near_black_abs_rmse
    } else {
        rel_rmse <= max_rel_rmse
    };
    if !pass {
        return Err(ParityError::ToleranceExceeded {
            rel_rmse: format!("{rel_rmse:.6}"),
            abs_rmse: format!("{abs_rmse:.6}"),
            ref_rms: format!("{ref_rms:.6}"),
        });
    }
    Ok(ParityReport {
        rel_rmse,
        abs_rmse,
        ref_rms,
    })
}
