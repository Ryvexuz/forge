//! Bounded strict narrow-TOML settings, fixture inventory, and safe scratch artifact writer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct PathTracerConfig {
    pub max_pixels: usize,
    pub max_triangles: usize,
    pub max_ray_depth: u32,
    pub max_samples_per_pixel: u32,
    pub max_config_bytes: usize,
    pub cornell_width: u32,
    pub cornell_height: u32,
    pub cornell_low_spp: u32,
    pub cornell_high_spp: u32,
    pub cornell_ref_spp: u32,
    pub swatch_width: u32,
    pub swatch_height: u32,
    pub swatch_spp: u32,
    pub cornell_max_rel_rmse: f64,
    pub cornell_variance_reduction_max: f64,
    pub ref_uncertainty_max_rel_rmse: f64,
    pub parity_max_rel_rmse: f64,
    pub parity_near_black_abs_rmse: f64,
    pub denoiser_const_max_abs: f64,
    pub denoiser_edge_max_rmse: f64,
    pub coord_abs_max: f64,
    pub bvh_dist_atol: f64,
    pub bvh_dist_rtol: f64,
    pub bsdf_quad_tol: f64,
    pub artifact_subdir: String,
    pub fixture_manifest: String,
    pub seeds: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    OversizedConfig,
    EmptyConfig,
    BareCarriageReturn,
    MalformedLine(usize),
    DuplicateKey(String),
    UnknownKey(String),
    MissingKey(&'static str),
    InvalidValue(&'static str),
    UnsafePath(String),
    MissingFixtureCase(String),
    ScratchEscape(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::OversizedConfig => write!(f, "config exceeds max_config_bytes"),
            Self::EmptyConfig => write!(f, "config is empty"),
            Self::BareCarriageReturn => write!(f, "bare CR line break rejected"),
            Self::MalformedLine(line) => write!(f, "malformed config line {line}"),
            Self::DuplicateKey(k) => write!(f, "duplicate config key `{k}`"),
            Self::UnknownKey(k) => write!(f, "unknown config key `{k}`"),
            Self::MissingKey(k) => write!(f, "missing required config key `{k}`"),
            Self::InvalidValue(k) => write!(f, "invalid or out-of-band value for `{k}`"),
            Self::UnsafePath(p) => write!(f, "unsafe relative path `{p}`"),
            Self::MissingFixtureCase(c) => write!(f, "missing required fixture case `{c}`"),
            Self::ScratchEscape(p) => write!(f, "artifact path `{p}` escapes configured scratch root"),
        }
    }
}

impl std::error::Error for ConfigError {}

const HARD_CONFIG_CAP: usize = 256 * 1024;
const REQUIRED_CASES: [&str; 7] = [
    "cornell-diffuse",
    "cornell-glossy",
    "furnace-white",
    "brdf-quadrature",
    "bvh-adversarial",
    "denoise-edge",
    "swatch-parity",
];

fn validate_rel_path(s: &str) -> Result<String, ConfigError> {
    if s.is_empty()
        || s.contains('\\')
        || s.contains(':')
        || s.starts_with('/')
        || s.contains('\0')
    {
        return Err(ConfigError::UnsafePath(s.to_string()));
    }
    let p = Path::new(s);
    for comp in p.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(ConfigError::UnsafePath(s.to_string())),
        }
    }
    Ok(s.to_string())
}

fn split_lines_strict(raw: &[u8]) -> Result<Vec<&str>, ConfigError> {
    if raw.is_empty() {
        return Err(ConfigError::EmptyConfig);
    }
    if raw.len() > HARD_CONFIG_CAP {
        return Err(ConfigError::OversizedConfig);
    }
    for (i, &b) in raw.iter().enumerate() {
        if b == b'\r' && raw.get(i + 1).copied() != Some(b'\n') {
            return Err(ConfigError::BareCarriageReturn);
        }
    }
    let text = std::str::from_utf8(raw).map_err(|_| ConfigError::MalformedLine(1))?;
    Ok(text.lines().collect())
}

/// Parses key/value pairs from a strict TOML subset (no tables, multiline, or duplicate keys).
pub fn parse_narrow_toml(raw: &[u8]) -> Result<BTreeMap<String, String>, ConfigError> {
    let lines = split_lines_strict(raw)?;
    let mut map = BTreeMap::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k_raw, v_raw)) = trimmed.split_once('=') else {
            return Err(ConfigError::MalformedLine(idx + 1));
        };
        let key = k_raw.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return Err(ConfigError::MalformedLine(idx + 1));
        }
        if map.contains_key(key) {
            return Err(ConfigError::DuplicateKey(key.to_string()));
        }
        let val = parse_scalar_value(v_raw.trim()).ok_or(ConfigError::MalformedLine(idx + 1))?;
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

fn parse_scalar_value(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            if c == '"' {
                let tail = chars.as_str().trim();
                if tail.is_empty() || tail.starts_with('#') {
                    return Some(out);
                }
                return None;
            }
            if c == '\\' {
                return None;
            }
            out.push(c);
        }
        return None;
    }
    let bare = match s.split_once('#') {
        Some((before, _)) => before.trim(),
        None => s.trim(),
    };
    if bare.is_empty() || bare.contains(char::is_whitespace) {
        return None;
    }
    Some(bare.to_string())
}

fn req_usize(map: &BTreeMap<String, String>, key: &'static str, min: usize, max: usize) -> Result<usize, ConfigError> {
    let raw = map.get(key).ok_or(ConfigError::MissingKey(key))?;
    if raw.starts_with('+') {
        return Err(ConfigError::InvalidValue(key));
    }
    let val: usize = raw.parse().map_err(|_| ConfigError::InvalidValue(key))?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue(key));
    }
    Ok(val)
}

fn req_u32(map: &BTreeMap<String, String>, key: &'static str, min: u32, max: u32) -> Result<u32, ConfigError> {
    let raw = map.get(key).ok_or(ConfigError::MissingKey(key))?;
    if raw.starts_with('+') {
        return Err(ConfigError::InvalidValue(key));
    }
    let val: u32 = raw.parse().map_err(|_| ConfigError::InvalidValue(key))?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue(key));
    }
    Ok(val)
}

fn req_f64(map: &BTreeMap<String, String>, key: &'static str, min: f64, max: f64) -> Result<f64, ConfigError> {
    let raw = map.get(key).ok_or(ConfigError::MissingKey(key))?;
    let val: f64 = raw.parse().map_err(|_| ConfigError::InvalidValue(key))?;
    if !val.is_finite() || (val != 0.0 && val.is_subnormal()) || val < min || val > max {
        return Err(ConfigError::InvalidValue(key));
    }
    Ok(val)
}

impl PathTracerConfig {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, ConfigError> {
        let map = parse_narrow_toml(raw)?;
        let allowed: BTreeSet<&str> = [
            "max_pixels",
            "max_triangles",
            "max_ray_depth",
            "max_samples_per_pixel",
            "max_config_bytes",
            "cornell_width",
            "cornell_height",
            "cornell_low_spp",
            "cornell_high_spp",
            "cornell_ref_spp",
            "swatch_width",
            "swatch_height",
            "swatch_spp",
            "cornell_max_rel_rmse",
            "cornell_variance_reduction_max",
            "ref_uncertainty_max_rel_rmse",
            "parity_max_rel_rmse",
            "parity_near_black_abs_rmse",
            "denoiser_const_max_abs",
            "denoiser_edge_max_rmse",
            "coord_abs_max",
            "bvh_dist_atol",
            "bvh_dist_rtol",
            "bsdf_quad_tol",
            "artifact_subdir",
            "fixture_manifest",
            "seeds",
        ]
        .into_iter()
        .collect();
        for k in map.keys() {
            if !allowed.contains(k.as_str()) {
                return Err(ConfigError::UnknownKey(k.clone()));
            }
        }

        let max_config_bytes = req_usize(&map, "max_config_bytes", 128, HARD_CONFIG_CAP)?;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::OversizedConfig);
        }
        let max_pixels = req_usize(&map, "max_pixels", 64, 16_777_216)?;
        let max_triangles = req_usize(&map, "max_triangles", 4, 10_000_000)?;
        let max_ray_depth = req_u32(&map, "max_ray_depth", 2, 64)?;
        let max_samples_per_pixel = req_u32(&map, "max_samples_per_pixel", 4, 65_536)?;

        let cornell_width = req_u32(&map, "cornell_width", 16, 4096)?;
        let cornell_height = req_u32(&map, "cornell_height", 16, 4096)?;
        let cornell_px = (cornell_width as usize)
            .checked_mul(cornell_height as usize)
            .ok_or(ConfigError::InvalidValue("cornell_width"))?;
        if cornell_px > max_pixels {
            return Err(ConfigError::InvalidValue("cornell_width"));
        }

        let cornell_low_spp = req_u32(&map, "cornell_low_spp", 1, max_samples_per_pixel)?;
        let cornell_high_spp = req_u32(&map, "cornell_high_spp", cornell_low_spp + 1, max_samples_per_pixel)?;
        let cornell_ref_spp = req_u32(&map, "cornell_ref_spp", cornell_high_spp, max_samples_per_pixel)?;

        let swatch_width = req_u32(&map, "swatch_width", 8, 2048)?;
        let swatch_height = req_u32(&map, "swatch_height", 8, 2048)?;
        let swatch_px = (swatch_width as usize)
            .checked_mul(swatch_height as usize)
            .ok_or(ConfigError::InvalidValue("swatch_width"))?;
        if swatch_px > max_pixels {
            return Err(ConfigError::InvalidValue("swatch_width"));
        }
        let swatch_spp = req_u32(&map, "swatch_spp", 4, max_samples_per_pixel)?;

        let cornell_max_rel_rmse = req_f64(&map, "cornell_max_rel_rmse", 1e-4, 0.5)?;
        let cornell_variance_reduction_max = req_f64(&map, "cornell_variance_reduction_max", 0.05, 0.99)?;
        let ref_uncertainty_max_rel_rmse = req_f64(&map, "ref_uncertainty_max_rel_rmse", 1e-4, cornell_max_rel_rmse)?;
        let parity_max_rel_rmse = req_f64(&map, "parity_max_rel_rmse", 1e-4, 0.5)?;
        let parity_near_black_abs_rmse = req_f64(&map, "parity_near_black_abs_rmse", 1e-6, 0.2)?;
        let denoiser_const_max_abs = req_f64(&map, "denoiser_const_max_abs", 1e-12, 1e-2)?;
        let denoiser_edge_max_rmse = req_f64(&map, "denoiser_edge_max_rmse", 1e-4, 0.5)?;
        let coord_abs_max = req_f64(&map, "coord_abs_max", 10.0, 1e12)?;
        let bvh_dist_atol = req_f64(&map, "bvh_dist_atol", 1e-12, 1e-2)?;
        let bvh_dist_rtol = req_f64(&map, "bvh_dist_rtol", 1e-12, 1e-2)?;
        let bsdf_quad_tol = req_f64(&map, "bsdf_quad_tol", 1e-6, 0.05)?;

        let artifact_subdir = validate_rel_path(
            map.get("artifact_subdir").ok_or(ConfigError::MissingKey("artifact_subdir"))?,
        )?;
        let fixture_manifest = validate_rel_path(
            map.get("fixture_manifest").ok_or(ConfigError::MissingKey("fixture_manifest"))?,
        )?;

        let seeds_raw = map.get("seeds").ok_or(ConfigError::MissingKey("seeds"))?;
        let mut seeds = Vec::new();
        for item in seeds_raw.split(',') {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::InvalidValue("seeds"));
            }
            let s: u64 = trimmed.parse().map_err(|_| ConfigError::InvalidValue("seeds"))?;
            if s == 0 {
                return Err(ConfigError::InvalidValue("seeds"));
            }
            seeds.push(s);
        }
        if seeds.len() < 2 {
            return Err(ConfigError::InvalidValue("seeds"));
        }

        Ok(Self {
            max_pixels,
            max_triangles,
            max_ray_depth,
            max_samples_per_pixel,
            max_config_bytes,
            cornell_width,
            cornell_height,
            cornell_low_spp,
            cornell_high_spp,
            cornell_ref_spp,
            swatch_width,
            swatch_height,
            swatch_spp,
            cornell_max_rel_rmse,
            cornell_variance_reduction_max,
            ref_uncertainty_max_rel_rmse,
            parity_max_rel_rmse,
            parity_near_black_abs_rmse,
            denoiser_const_max_abs,
            denoiser_edge_max_rmse,
            coord_abs_max,
            bvh_dist_atol,
            bvh_dist_rtol,
            bsdf_quad_tol,
            artifact_subdir,
            fixture_manifest,
            seeds,
        })
    }

    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, ConfigError> {
        let cfg_path = crate_dir.join("broadsword.toml");
        let meta = fs::metadata(&cfg_path).map_err(|e| ConfigError::Io(e.to_string()))?;
        if meta.len() as usize > HARD_CONFIG_CAP {
            return Err(ConfigError::OversizedConfig);
        }
        let bytes = fs::read(&cfg_path).map_err(|e| ConfigError::Io(e.to_string()))?;
        Self::from_bytes(&bytes)
    }
}

/// Validates fixture manifest bytes and ensures all 7 required acceptance cases exist.
pub fn validate_fixture_manifest(raw: &[u8]) -> Result<BTreeMap<String, String>, ConfigError> {
    let lines = split_lines_strict(raw)?;
    let mut map = BTreeMap::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(ConfigError::MalformedLine(idx + 1));
        };
        let key = k.trim();
        if key.is_empty() || map.contains_key(key) {
            return Err(ConfigError::DuplicateKey(key.to_string()));
        }
        map.insert(key.to_string(), v.trim().to_string());
    }
    if map.get("schema").map(String::as_str) != Some("fixtures_v1") {
        return Err(ConfigError::InvalidValue("schema"));
    }
    let cases_str = map.get("cases").ok_or(ConfigError::MissingKey("cases"))?;
    let present: BTreeSet<&str> = cases_str
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for req in REQUIRED_CASES {
        if !present.contains(req) {
            return Err(ConfigError::MissingFixtureCase(req.to_string()));
        }
    }
    Ok(map)
}

/// Resolves the Broadsword orchestration root via bounded ancestor search without hardcoded depth.
pub fn find_broadsword_scratch_dir(start_dir: &Path) -> Result<PathBuf, ConfigError> {
    let mut cur = fs::canonicalize(start_dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    for _ in 0..8 {
        let candidate = cur.join("broadsword.toml");
        if candidate.is_file() {
            let text = fs::read_to_string(&candidate).map_err(|e| ConfigError::Io(e.to_string()))?;
            if text.contains("scratch_dir") && text.contains("projects_dir") {
                for line in text.lines() {
                    let t = line.trim();
                    if let Some((k, v)) = t.split_once('=')
                        && k.trim() == "scratch_dir"
                        && let Some(rel) = parse_scalar_value(v.trim())
                    {
                        let safe = validate_rel_path(&rel)?;
                        return Ok(cur.join(safe));
                    }
                }
            }
        }
        if !cur.pop() {
            break;
        }
    }
    Err(ConfigError::ScratchEscape("broadsword.toml not found in ancestors".into()))
}

/// Writes an artifact atomically beneath `<scratch_dir>/<artifact_subdir>/<name>`, refusing symlinks.
pub fn write_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    data: &[u8],
) -> Result<PathBuf, ConfigError> {
    let safe_sub = validate_rel_path(subdir)?;
    let safe_name = validate_rel_path(filename)?;
    let dir = scratch_root.join(safe_sub);
    fs::create_dir_all(&dir).map_err(|e| ConfigError::Io(e.to_string()))?;

    let canon_root = fs::canonicalize(scratch_root).map_err(|e| ConfigError::Io(e.to_string()))?;
    let canon_dir = fs::canonicalize(&dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    if !canon_dir.starts_with(&canon_root) {
        return Err(ConfigError::ScratchEscape(dir.display().to_string()));
    }

    let final_path = canon_dir.join(&safe_name);
    if let Ok(meta) = fs::symlink_metadata(&final_path)
        && meta.file_type().is_symlink()
    {
        return Err(ConfigError::ScratchEscape(final_path.display().to_string()));
    }
    let tmp_path = canon_dir.join(format!("{safe_name}.tmp.{}", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        f.write_all(data).map_err(|e| ConfigError::Io(e.to_string()))?;
        f.flush().map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        ConfigError::Io(e.to_string())
    })?;
    Ok(final_path)
}
