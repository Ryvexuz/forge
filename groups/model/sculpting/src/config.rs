//! Bounded narrow-TOML settings and safe scratch artifact writer for Node 3.7 Sculpting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct SculptConfig {
    pub max_config_bytes: usize,
    pub max_vertices: usize,
    pub max_faces: usize,
    pub max_triangles: usize,
    pub max_subdiv_levels: usize,
    pub max_dabs: usize,
    pub max_undo_steps: usize,
    pub coord_abs_max: f64,
    pub radius_min: f64,
    pub radius_max: f64,
    pub strength_max: f64,
    pub displacement_atol: f64,
    pub bench_faces: usize,
    pub artifact_subdir: String,
    pub suite_manifest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    EmptyOrOversized,
    BareCr,
    MalformedLine(usize),
    DuplicateKey(String),
    UnknownKey(String),
    MissingKey(&'static str),
    InvalidValue(&'static str),
    UnsafePath(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::EmptyOrOversized => write!(f, "config empty or oversized"),
            Self::BareCr => write!(f, "bare CR rejected"),
            Self::MalformedLine(l) => write!(f, "malformed config line {l}"),
            Self::DuplicateKey(k) => write!(f, "duplicate key `{k}`"),
            Self::UnknownKey(k) => write!(f, "unknown key `{k}`"),
            Self::MissingKey(k) => write!(f, "missing key `{k}`"),
            Self::InvalidValue(k) => write!(f, "invalid value `{k}`"),
            Self::UnsafePath(p) => write!(f, "unsafe path `{p}`"),
        }
    }
}

impl std::error::Error for ConfigError {}

const HARD_CAP: usize = 256 * 1024;

pub fn validate_rel_path(s: &str) -> Result<String, ConfigError> {
    if s.is_empty() || s.contains('\\') || s.contains(':') || s.starts_with('/') || s.contains('\0') {
        return Err(ConfigError::UnsafePath(s.to_string()));
    }
    for c in Path::new(s).components() {
        if !matches!(c, Component::Normal(_)) {
            return Err(ConfigError::UnsafePath(s.to_string()));
        }
    }
    Ok(s.to_string())
}

fn parse_scalar(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix('"') {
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
        let b = raw.split('#').next().unwrap_or("").trim();
        if b.is_empty() || b.contains(char::is_whitespace) {
            None
        } else {
            Some(b.to_string())
        }
    }
}

pub fn parse_narrow_toml(bytes: &[u8]) -> Result<BTreeMap<String, String>, ConfigError> {
    if bytes.is_empty() || bytes.len() > HARD_CAP {
        return Err(ConfigError::EmptyOrOversized);
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(i + 1).copied() != Some(b'\n') {
            return Err(ConfigError::BareCr);
        }
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ConfigError::MalformedLine(1))?;
    let mut map = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            return Err(ConfigError::MalformedLine(idx + 1));
        };
        let key = k.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return Err(ConfigError::MalformedLine(idx + 1));
        }
        if map.contains_key(key) {
            return Err(ConfigError::DuplicateKey(key.to_string()));
        }
        let val = parse_scalar(v.trim()).ok_or(ConfigError::MalformedLine(idx + 1))?;
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

fn req_usize(m: &BTreeMap<String, String>, k: &'static str, min: usize, max: usize) -> Result<usize, ConfigError> {
    let raw = m.get(k).ok_or(ConfigError::MissingKey(k))?;
    if raw.starts_with('+') {
        return Err(ConfigError::InvalidValue(k));
    }
    let v: usize = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
    if v < min || v > max {
        return Err(ConfigError::InvalidValue(k));
    }
    Ok(v)
}

fn req_f64(m: &BTreeMap<String, String>, k: &'static str, min: f64, max: f64) -> Result<f64, ConfigError> {
    let raw = m.get(k).ok_or(ConfigError::MissingKey(k))?;
    let v: f64 = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
    if !v.is_finite() || (v != 0.0 && v.is_subnormal()) || v < min || v > max {
        return Err(ConfigError::InvalidValue(k));
    }
    Ok(v)
}

impl SculptConfig {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ConfigError> {
        let map = parse_narrow_toml(bytes)?;
        let allowed: BTreeSet<&str> = [
            "max_config_bytes",
            "max_vertices",
            "max_faces",
            "max_triangles",
            "max_subdiv_levels",
            "max_dabs",
            "max_undo_steps",
            "coord_abs_max",
            "radius_min",
            "radius_max",
            "strength_max",
            "displacement_atol",
            "bench_faces",
            "artifact_subdir",
            "suite_manifest",
        ]
        .into_iter()
        .collect();
        for k in map.keys() {
            if !allowed.contains(k.as_str()) {
                return Err(ConfigError::UnknownKey(k.clone()));
            }
        }
        let max_config_bytes = req_usize(&map, "max_config_bytes", 128, HARD_CAP)?;
        if bytes.len() > max_config_bytes {
            return Err(ConfigError::EmptyOrOversized);
        }
        let max_vertices = req_usize(&map, "max_vertices", 16, 20_000_000)?;
        let max_faces = req_usize(&map, "max_faces", 8, 40_000_000)?;
        let max_triangles = if map.contains_key("max_triangles") {
            req_usize(&map, "max_triangles", 8, 40_000_000)?
        } else {
            max_faces
        };
        let max_subdiv_levels = if map.contains_key("max_subdiv_levels") {
            req_usize(&map, "max_subdiv_levels", 1, 16)?
        } else {
            8
        };
        let max_dabs = req_usize(&map, "max_dabs", 1, 1_000_000)?;
        let max_undo_steps = req_usize(&map, "max_undo_steps", 1, 8192)?;
        let coord_abs_max = req_f64(&map, "coord_abs_max", 1.0, 1e8)?;
        let radius_min = req_f64(&map, "radius_min", 1e-6, 10.0)?;
        let radius_max = req_f64(&map, "radius_max", radius_min, coord_abs_max)?;
        let strength_max = req_f64(&map, "strength_max", 0.01, 1000.0)?;
        let displacement_atol = req_f64(&map, "displacement_atol", 1e-12, 1e-2)?;
        let bench_faces = req_usize(&map, "bench_faces", 100, max_faces.max(max_triangles))?;
        let artifact_subdir = validate_rel_path(map.get("artifact_subdir").ok_or(ConfigError::MissingKey("artifact_subdir"))?)?;
        let suite_manifest = validate_rel_path(map.get("suite_manifest").ok_or(ConfigError::MissingKey("suite_manifest"))?)?;
        Ok(Self {
            max_config_bytes,
            max_vertices,
            max_faces,
            max_triangles,
            max_subdiv_levels,
            max_dabs,
            max_undo_steps,
            coord_abs_max,
            radius_min,
            radius_max,
            strength_max,
            displacement_atol,
            bench_faces,
            artifact_subdir,
            suite_manifest,
        })
    }

    pub fn load_from_crate_dir(dir: &Path) -> Result<Self, ConfigError> {
        let path = dir.join("broadsword.toml");
        let meta = fs::metadata(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        if meta.len() as usize > HARD_CAP {
            return Err(ConfigError::EmptyOrOversized);
        }
        let bytes = fs::read(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        Self::from_bytes(&bytes)
    }
}

pub fn find_broadsword_scratch_dir(start_dir: &Path) -> Result<PathBuf, ConfigError> {
    let mut cur = fs::canonicalize(start_dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    for _ in 0..8 {
        let cand = cur.join("broadsword.toml");
        if cand.is_file() {
            let text = fs::read_to_string(&cand).map_err(|e| ConfigError::Io(e.to_string()))?;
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
    Err(ConfigError::UnsafePath("broadsword.toml not found".into()))
}

pub fn write_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    data: &[u8],
) -> Result<PathBuf, ConfigError> {
    let sub = validate_rel_path(subdir)?;
    let name = validate_rel_path(filename)?;
    let dir = scratch_root.join(sub);
    fs::create_dir_all(&dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    let canon_root = fs::canonicalize(scratch_root).map_err(|e| ConfigError::Io(e.to_string()))?;
    let canon_dir = fs::canonicalize(&dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    if !canon_dir.starts_with(&canon_root) {
        return Err(ConfigError::UnsafePath(dir.display().to_string()));
    }
    let target = canon_dir.join(&name);
    let tmp = canon_dir.join(format!("{name}.tmp.{}", std::process::id()));
    {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).open(&tmp).map_err(|e| ConfigError::Io(e.to_string()))?;
        f.write_all(data).map_err(|e| ConfigError::Io(e.to_string()))?;
        f.flush().map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        ConfigError::Io(e.to_string())
    })?;
    Ok(target)
}
