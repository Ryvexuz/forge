//! Inventory configuration parser and validation for Node 3.20.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct CfdConfig {
    pub max_config_bytes: usize,
    pub max_grid: usize,
    pub pressure_iters: usize,
    pub sor_omega: f64,
    pub div_tol: f64,
    pub ghia_rms_tol: f64,
    pub poiseuille_tol: f64,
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

impl CfdConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml"))
            .map_err(|e| ConfigError::Io(e.to_string()))?;
        Self::parse_toml_str(&raw)
    }

    pub fn parse_toml_str(raw: &str) -> Result<Self, ConfigError> {
        const HARD_CAP: usize = 1_048_576;
        if raw.len() > HARD_CAP {
            return Err(ConfigError::ExceedsMaxBytes {
                len: raw.len(),
                cap: HARD_CAP,
            });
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
            let v: f64 = s
                .trim_matches('"')
                .parse()
                .map_err(|_| ConfigError::InvalidValue(k))?;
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
            if inner.is_empty()
                || inner.contains("..")
                || inner.contains('/')
                || inner.contains('\\')
            {
                return Err(ConfigError::InvalidValue(k));
            }
            Ok(inner)
        };

        let max_config_bytes = parse_usize("cfd320_max_config_bytes")?;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::ExceedsMaxBytes {
                len: raw.len(),
                cap: max_config_bytes,
            });
        }
        let sor_omega = parse_f64("cfd320_sor_omega")?;
        if !(0.1..1.99).contains(&sor_omega) {
            return Err(ConfigError::InvalidValue("cfd320_sor_omega"));
        }
        Ok(Self {
            max_config_bytes,
            max_grid: parse_usize("cfd320_max_grid")?,
            pressure_iters: parse_usize("cfd320_pressure_iters")?,
            sor_omega,
            div_tol: parse_f64("cfd320_div_tol")?,
            ghia_rms_tol: parse_f64("cfd320_ghia_rms_tol")?,
            poiseuille_tol: parse_f64("cfd320_poiseuille_tol")?,
            run_id: parse_str("cfd320_run_id")?,
            artifact_subdir: parse_str("cfd320_artifact_subdir")?,
        })
    }
}
