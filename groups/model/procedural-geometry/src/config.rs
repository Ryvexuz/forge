//! Bounded narrow-TOML settings, strict JSON key parser, and safe scratch artifact writer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct ProceduralConfig {
    pub max_config_bytes: usize,
    pub max_asset_bytes: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_vertices: usize,
    pub max_faces: usize,
    pub max_attributes: usize,
    pub max_script_fuel: usize,
    pub max_script_bytes: usize,
    pub max_param_count: usize,
    pub worker_timeout_ms: u64,
    pub coord_abs_max: f64,
    pub dim_min: f64,
    pub dim_max: f64,
    pub floors_min: usize,
    pub floors_max: usize,
    pub transform_atol: f64,
    pub transform_rtol: f64,
    pub artifact_subdir: String,
    pub fixture_building: String,
    pub fixture_invalid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    EmptyInput,
    OversizedInput,
    BareCarriageReturn,
    MalformedLine(usize),
    DuplicateKey(String),
    UnknownKey(String),
    MissingKey(&'static str),
    InvalidValue(&'static str),
    UnsafePath(String),
    ScratchEscape(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::EmptyInput => write!(f, "input is empty"),
            Self::OversizedInput => write!(f, "input exceeds byte limit"),
            Self::BareCarriageReturn => write!(f, "bare CR line break rejected"),
            Self::MalformedLine(l) => write!(f, "malformed config line {l}"),
            Self::DuplicateKey(k) => write!(f, "duplicate key `{k}`"),
            Self::UnknownKey(k) => write!(f, "unknown key `{k}`"),
            Self::MissingKey(k) => write!(f, "missing required key `{k}`"),
            Self::InvalidValue(k) => write!(f, "invalid or out-of-band value for `{k}`"),
            Self::UnsafePath(p) => write!(f, "unsafe relative path `{p}`"),
            Self::ScratchEscape(p) => write!(f, "path `{p}` escapes configured scratch root"),
        }
    }
}

impl std::error::Error for ConfigError {}

const HARD_CFG_CAP: usize = 256 * 1024;

pub fn validate_rel_path(s: &str) -> Result<String, ConfigError> {
    if s.is_empty()
        || s.contains('\\')
        || s.contains(':')
        || s.starts_with('/')
        || s.contains('\0')
    {
        return Err(ConfigError::UnsafePath(s.to_string()));
    }
    for comp in Path::new(s).components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(ConfigError::UnsafePath(s.to_string())),
        }
    }
    Ok(s.to_string())
}

fn check_lines_strict(raw: &[u8], cap: usize) -> Result<Vec<&str>, ConfigError> {
    if raw.is_empty() {
        return Err(ConfigError::EmptyInput);
    }
    if raw.len() > cap {
        return Err(ConfigError::OversizedInput);
    }
    for (i, &b) in raw.iter().enumerate() {
        if b == b'\r' && raw.get(i + 1).copied() != Some(b'\n') {
            return Err(ConfigError::BareCarriageReturn);
        }
    }
    let text = std::str::from_utf8(raw).map_err(|_| ConfigError::MalformedLine(1))?;
    Ok(text.lines().collect())
}

fn parse_scalar(s: &str) -> Option<String> {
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
        None
    } else {
        let bare = s.split('#').next().unwrap_or("").trim();
        if bare.is_empty() || bare.contains(char::is_whitespace) {
            None
        } else {
            Some(bare.to_string())
        }
    }
}

pub fn parse_narrow_toml(raw: &[u8]) -> Result<BTreeMap<String, String>, ConfigError> {
    let lines = check_lines_strict(raw, HARD_CFG_CAP)?;
    let mut map = BTreeMap::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            return Err(ConfigError::MalformedLine(i + 1));
        };
        let key = k.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return Err(ConfigError::MalformedLine(i + 1));
        }
        if map.contains_key(key) {
            return Err(ConfigError::DuplicateKey(key.to_string()));
        }
        let val = parse_scalar(v.trim()).ok_or(ConfigError::MalformedLine(i + 1))?;
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

fn req_usize(m: &BTreeMap<String, String>, k: &'static str, min: usize, max: usize) -> Result<usize, ConfigError> {
    let raw = m.get(k).ok_or(ConfigError::MissingKey(k))?;
    if raw.starts_with('+') {
        return Err(ConfigError::InvalidValue(k));
    }
    let val: usize = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue(k));
    }
    Ok(val)
}

fn req_u64(m: &BTreeMap<String, String>, k: &'static str, min: u64, max: u64) -> Result<u64, ConfigError> {
    let raw = m.get(k).ok_or(ConfigError::MissingKey(k))?;
    if raw.starts_with('+') {
        return Err(ConfigError::InvalidValue(k));
    }
    let val: u64 = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue(k));
    }
    Ok(val)
}

fn req_f64(m: &BTreeMap<String, String>, k: &'static str, min: f64, max: f64) -> Result<f64, ConfigError> {
    let raw = m.get(k).ok_or(ConfigError::MissingKey(k))?;
    let val: f64 = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
    if !val.is_finite() || (val != 0.0 && val.is_subnormal()) || val < min || val > max {
        return Err(ConfigError::InvalidValue(k));
    }
    Ok(val)
}

impl ProceduralConfig {
    pub fn from_bytes(raw: &[u8]) -> Result<Self, ConfigError> {
        let map = parse_narrow_toml(raw)?;
        let allowed: BTreeSet<&str> = [
            "max_config_bytes",
            "max_asset_bytes",
            "max_nodes",
            "max_edges",
            "max_vertices",
            "max_faces",
            "max_attributes",
            "max_script_fuel",
            "max_script_bytes",
            "max_param_count",
            "worker_timeout_ms",
            "coord_abs_max",
            "dim_min",
            "dim_max",
            "floors_min",
            "floors_max",
            "transform_atol",
            "transform_rtol",
            "artifact_subdir",
            "fixture_building",
            "fixture_invalid",
        ]
        .into_iter()
        .collect();
        for k in map.keys() {
            if !allowed.contains(k.as_str()) {
                return Err(ConfigError::UnknownKey(k.clone()));
            }
        }
        let max_config_bytes = req_usize(&map, "max_config_bytes", 128, HARD_CFG_CAP)?;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::OversizedInput);
        }
        let max_asset_bytes = req_usize(&map, "max_asset_bytes", 256, 8 * 1024 * 1024)?;
        let max_nodes = req_usize(&map, "max_nodes", 4, 1_000_000)?;
        let max_edges = req_usize(&map, "max_edges", 4, 4_000_000)?;
        let max_vertices = req_usize(&map, "max_vertices", 24, 10_000_000)?;
        let max_faces = req_usize(&map, "max_faces", 6, 10_000_000)?;
        let max_attributes = req_usize(&map, "max_attributes", 6, 10_000_000)?;
        let max_script_fuel = req_usize(&map, "max_script_fuel", 16, 1_000_000)?;
        let max_script_bytes = req_usize(&map, "max_script_bytes", 16, 262_144)?;
        let max_param_count = req_usize(&map, "max_param_count", 1, 1024)?;
        let worker_timeout_ms = req_u64(&map, "worker_timeout_ms", 100, 120_000)?;
        let coord_abs_max = req_f64(&map, "coord_abs_max", 10.0, 1e9)?;
        let dim_min = req_f64(&map, "dim_min", 1e-4, 100.0)?;
        let dim_max = req_f64(&map, "dim_max", dim_min, coord_abs_max)?;
        let floors_min = req_usize(&map, "floors_min", 1, 1000)?;
        let floors_max = req_usize(&map, "floors_max", floors_min, 10_000)?;
        let transform_atol = req_f64(&map, "transform_atol", 1e-15, 1e-2)?;
        let transform_rtol = req_f64(&map, "transform_rtol", 1e-15, 1e-2)?;

        let artifact_subdir = validate_rel_path(
            map.get("artifact_subdir").ok_or(ConfigError::MissingKey("artifact_subdir"))?,
        )?;
        let fixture_building = validate_rel_path(
            map.get("fixture_building").ok_or(ConfigError::MissingKey("fixture_building"))?,
        )?;
        let fixture_invalid = validate_rel_path(
            map.get("fixture_invalid").ok_or(ConfigError::MissingKey("fixture_invalid"))?,
        )?;

        Ok(Self {
            max_config_bytes,
            max_asset_bytes,
            max_nodes,
            max_edges,
            max_vertices,
            max_faces,
            max_attributes,
            max_script_fuel,
            max_script_bytes,
            max_param_count,
            worker_timeout_ms,
            coord_abs_max,
            dim_min,
            dim_max,
            floors_min,
            floors_max,
            transform_atol,
            transform_rtol,
            artifact_subdir,
            fixture_building,
            fixture_invalid,
        })
    }

    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, ConfigError> {
        let path = crate_dir.join("broadsword.toml");
        let meta = fs::metadata(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        if meta.len() as usize > HARD_CFG_CAP {
            return Err(ConfigError::OversizedInput);
        }
        let bytes = fs::read(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        Self::from_bytes(&bytes)
    }
}

pub fn find_broadsword_scratch_dir(start_dir: &Path) -> Result<PathBuf, ConfigError> {
    let mut cur = fs::canonicalize(start_dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    for _ in 0..8 {
        let candidate = cur.join("broadsword.toml");
        if candidate.is_file() {
            let text = fs::read_to_string(&candidate).map_err(|e| ConfigError::Io(e.to_string()))?;
            if text.contains("scratch_dir") && text.contains("projects_dir") {
                for line in text.lines() {
                    if let Some((k, v)) = line.trim().split_once('=')
                        && k.trim() == "scratch_dir"
                        && let Some(rel) = parse_scalar(v.trim())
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
    let tmp = canon_dir.join(format!("{safe_name}.tmp.{}", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        f.write_all(data).map_err(|e| ConfigError::Io(e.to_string()))?;
        f.flush().map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    fs::rename(&tmp, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        ConfigError::Io(e.to_string())
    })?;
    Ok(final_path)
}
