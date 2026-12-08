//! Inventory configuration parser and validation for Node 3.18.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct DawConfig {
    pub max_config_bytes: usize,
    pub sample_rate: u32,
    pub ticks_per_beat: u32,
    pub max_tracks: usize,
    pub max_buses: usize,
    pub automation_tol: f64,
    pub limiter_ceiling: f64,
    pub run_id: String,
    pub artifact_subdir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    ExceedsMaxBytes { len: usize, cap: usize },
    MalformedLine(usize),
    MissingKey(&'static str),
    InvalidValue(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "config I/O error: {e}"),
            Self::ExceedsMaxBytes { len, cap } => write!(f, "config len {len} exceeds cap {cap}"),
            Self::MalformedLine(line) => write!(f, "malformed config line {line}"),
            Self::MissingKey(k) => write!(f, "missing config key {k}"),
            Self::InvalidValue(k) => write!(f, "invalid config value for {k}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl DawConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml"))
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        Self::parse_toml_str(&raw)
    }

    pub fn parse_toml_str(raw: &str) -> Result<Self, ConfigError> {
        const HARD_CAP: usize = 1_048_576;
        if raw.len() > HARD_CAP {
            return Err(ConfigError::ExceedsMaxBytes { len: raw.len(), cap: HARD_CAP });
        }
        let mut map = BTreeMap::new();
        for (idx, line) in raw.lines().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                return Err(ConfigError::MalformedLine(idx + 1));
            };
            let (key, val) = (k.trim(), v.trim());
            if key.is_empty() || val.is_empty() {
                return Err(ConfigError::MalformedLine(idx + 1));
            }
            map.insert(key.to_string(), val.to_string());
        }
        let parse_usize = |k: &'static str| -> Result<usize, ConfigError> {
            let s = map.get(k).ok_or(ConfigError::MissingKey(k))?;
            let n: usize = s.parse().map_err(|_| ConfigError::InvalidValue(k))?;
            if n == 0 {
                return Err(ConfigError::InvalidValue(k));
            }
            Ok(n)
        };
        let parse_f64 = |k: &'static str| -> Result<f64, ConfigError> {
            let s = map.get(k).ok_or(ConfigError::MissingKey(k))?;
            let v: f64 = s.trim_matches('"').parse().map_err(|_| ConfigError::InvalidValue(k))?;
            if !v.is_finite() || v <= 0.0 {
                return Err(ConfigError::InvalidValue(k));
            }
            Ok(v)
        };
        let parse_str = |k: &'static str| -> Result<String, ConfigError> {
            let s = map.get(k).ok_or(ConfigError::MissingKey(k))?;
            if !(s.starts_with('"') && s.ends_with('"') && s.len() >= 2) {
                return Err(ConfigError::InvalidValue(k));
            }
            let inner = s[1..s.len() - 1].trim().to_string();
            if inner.is_empty() || inner.contains("..") || inner.contains('/') || inner.contains('\\') {
                return Err(ConfigError::InvalidValue(k));
            }
            Ok(inner)
        };

        let max_config_bytes = parse_usize("daw318_max_config_bytes")?;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::ExceedsMaxBytes { len: raw.len(), cap: max_config_bytes });
        }
        let sample_rate = parse_usize("daw318_sample_rate")? as u32;
        if !(8000..=192_000).contains(&sample_rate) {
            return Err(ConfigError::InvalidValue("daw318_sample_rate"));
        }
        Ok(Self {
            max_config_bytes,
            sample_rate,
            ticks_per_beat: parse_usize("daw318_ticks_per_beat")? as u32,
            max_tracks: parse_usize("daw318_max_tracks")?,
            max_buses: parse_usize("daw318_max_buses")?,
            automation_tol: parse_f64("daw318_automation_tol")?,
            limiter_ceiling: parse_f64("daw318_limiter_ceiling")?,
            run_id: parse_str("daw318_run_id")?,
            artifact_subdir: parse_str("daw318_artifact_subdir")?,
        })
    }
}
