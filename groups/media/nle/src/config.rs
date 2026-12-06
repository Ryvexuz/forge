//! Inventory configuration parser and validation for Node 3.16.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct NleConfig {
    pub max_config_bytes: usize,
    pub ticks_per_sec: u64,
    pub fps: u64,
    pub width_4k: usize,
    pub height_4k: usize,
    pub width_proxy: usize,
    pub height_proxy: usize,
    pub duration_sec: u64,
    pub max_tracks: usize,
    pub max_clips: usize,
    pub frame_budget_us: u64,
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

impl NleConfig {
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
            let key = k.trim();
            let val = v.trim();
            if key.is_empty() || val.is_empty() {
                return Err(ConfigError::MalformedLine(idx + 1));
            }
            map.insert(key.to_string(), val.to_string());
        }
        let parse_u64 = |k: &'static str| -> Result<u64, ConfigError> {
            let s = map.get(k).ok_or(ConfigError::MissingKey(k))?;
            let n: u64 = s.parse().map_err(|_| ConfigError::InvalidValue(k))?;
            if n == 0 {
                return Err(ConfigError::InvalidValue(k));
            }
            Ok(n)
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

        let max_config_bytes = parse_u64("nle316_max_config_bytes")? as usize;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::ExceedsMaxBytes { len: raw.len(), cap: max_config_bytes });
        }
        let ticks_per_sec = parse_u64("nle316_ticks_per_sec")?;
        let fps = parse_u64("nle316_fps")?;
        if !ticks_per_sec.is_multiple_of(fps) {
            return Err(ConfigError::InvalidValue("nle316_ticks_per_sec"));
        }

        Ok(Self {
            max_config_bytes,
            ticks_per_sec,
            fps,
            width_4k: parse_u64("nle316_4k_width")? as usize,
            height_4k: parse_u64("nle316_4k_height")? as usize,
            width_proxy: parse_u64("nle316_proxy_width")? as usize,
            height_proxy: parse_u64("nle316_proxy_height")? as usize,
            duration_sec: parse_u64("nle316_duration_sec")?,
            max_tracks: parse_u64("nle316_max_tracks")? as usize,
            max_clips: parse_u64("nle316_max_clips")? as usize,
            frame_budget_us: parse_u64("nle316_frame_budget_us")?,
            run_id: parse_str("nle316_run_id")?,
            artifact_subdir: parse_str("nle316_artifact_subdir")?,
        })
    }
}
