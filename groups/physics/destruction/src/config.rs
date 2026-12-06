//! Bounded flat settings parser and safe scratch writer for Node 3.4 Destruction.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct DestructionConfig {
    pub max_config_bytes: usize,
    pub max_seeds: usize,
    pub max_vertices: usize,
    pub max_joints: usize,
    pub reference_error: f64,
    pub momentum_error: f64,
    pub step_seconds: f64,
    pub settle_steps: usize,
    pub observe_steps: usize,
    pub max_speed: f64,
    pub max_angular_speed: f64,
    pub max_penetration: f64,
    pub max_drift: f64,
    pub coord_abs_max: f64,
    pub density: f64,
    pub gravity: f64,
    pub restitution: f64,
    pub friction: f64,
    pub run_id: String,
    pub artifact_subdir: String,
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
            Self::MissingKey(k) => write!(f, "missing required key `{k}`"),
            Self::InvalidValue(k) => write!(f, "invalid value for `{k}`"),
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
    let val: usize = raw.parse().map_err(|_| ConfigError::InvalidValue(k))?;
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

impl DestructionConfig {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ConfigError> {
        let map = parse_narrow_toml(bytes)?;
        let allowed: BTreeSet<&str> = [
            "destruct34_max_config_bytes",
            "destruct34_max_seeds",
            "destruct34_max_vertices",
            "destruct34_max_joints",
            "destruct34_reference_error",
            "destruct34_momentum_error",
            "destruct34_step_seconds",
            "destruct34_settle_steps",
            "destruct34_observe_steps",
            "destruct34_max_speed",
            "destruct34_max_angular_speed",
            "destruct34_max_penetration",
            "destruct34_max_drift",
            "destruct34_coord_abs_max",
            "destruct34_density",
            "destruct34_gravity",
            "destruct34_restitution",
            "destruct34_friction",
            "destruct34_run_id",
            "destruct34_artifact_subdir",
        ]
        .into_iter()
        .collect();
        for k in map.keys() {
            if !allowed.contains(k.as_str()) {
                return Err(ConfigError::UnknownKey(k.clone()));
            }
        }
        let max_config_bytes = req_usize(&map, "destruct34_max_config_bytes", 128, HARD_CAP)?;
        if bytes.len() > max_config_bytes {
            return Err(ConfigError::EmptyOrOversized);
        }
        let max_seeds = req_usize(&map, "destruct34_max_seeds", 2, 4096)?;
        let max_vertices = req_usize(&map, "destruct34_max_vertices", 16, 2_000_000)?;
        let max_joints = req_usize(&map, "destruct34_max_joints", 1, 100_000)?;
        let reference_error = req_f64(&map, "destruct34_reference_error", 1e-13, 1e-3)?;
        let momentum_error = req_f64(&map, "destruct34_momentum_error", 1e-13, 1e-3)?;
        let step_seconds = req_f64(&map, "destruct34_step_seconds", 1e-5, 0.05)?;
        let settle_steps = req_usize(&map, "destruct34_settle_steps", 10, 50_000)?;
        let observe_steps = req_usize(&map, "destruct34_observe_steps", 10, 50_000)?;
        let max_speed = req_f64(&map, "destruct34_max_speed", 1e-6, 1.0)?;
        let max_angular_speed = req_f64(&map, "destruct34_max_angular_speed", 1e-6, 1.0)?;
        let max_penetration = req_f64(&map, "destruct34_max_penetration", 1e-6, 0.1)?;
        let max_drift = req_f64(&map, "destruct34_max_drift", 1e-6, 0.1)?;
        let coord_abs_max = req_f64(&map, "destruct34_coord_abs_max", 10.0, 1e8)?;
        let density = req_f64(&map, "destruct34_density", 1.0, 100_000.0)?;
        let gravity = req_f64(&map, "destruct34_gravity", 0.0, 100.0)?;
        let restitution = req_f64(&map, "destruct34_restitution", 0.0, 1.0)?;
        let friction = req_f64(&map, "destruct34_friction", 0.0, 5.0)?;
        let run_id = map.get("destruct34_run_id").ok_or(ConfigError::MissingKey("destruct34_run_id"))?.clone();
        if run_id.is_empty() || !run_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(ConfigError::InvalidValue("destruct34_run_id"));
        }
        let artifact_subdir = validate_rel_path(
            map.get("destruct34_artifact_subdir")
                .ok_or(ConfigError::MissingKey("destruct34_artifact_subdir"))?,
        )?;

        Ok(Self {
            max_config_bytes,
            max_seeds,
            max_vertices,
            max_joints,
            reference_error,
            momentum_error,
            step_seconds,
            settle_steps,
            observe_steps,
            max_speed,
            max_angular_speed,
            max_penetration,
            max_drift,
            coord_abs_max,
            density,
            gravity,
            restitution,
            friction,
            run_id,
            artifact_subdir,
        })
    }

    pub fn load_from_crate_dir(dir: &Path) -> Result<Self, ConfigError> {
        let p = dir.join("broadsword.toml");
        let meta = fs::metadata(&p).map_err(|e| ConfigError::Io(e.to_string()))?;
        if meta.len() as usize > HARD_CAP {
            return Err(ConfigError::EmptyOrOversized);
        }
        let bytes = fs::read(&p).map_err(|e| ConfigError::Io(e.to_string()))?;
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
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        f.write_all(data).map_err(|e| ConfigError::Io(e.to_string()))?;
        f.flush().map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        ConfigError::Io(e.to_string())
    })?;
    Ok(target)
}
