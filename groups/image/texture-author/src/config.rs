//! Inventory configuration parser and strict validation for Node 3.8.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct TextureAuthorConfig {
    pub max_config_bytes: usize,
    pub max_dim: usize,
    pub max_layers: usize,
    pub bake_padding_px: usize,
    pub cage_distance: f64,
    pub normal_angle_budget_deg: f64,
    pub seam_angle_budget_deg: f64,
    pub curvature_budget: f64,
    pub ao_budget: f64,
    pub thickness_budget: f64,
    pub blend_tol: f64,
    pub ao_samples: usize,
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
            Self::ExceedsMaxBytes { len, cap } => {
                write!(f, "config size {len} exceeds max_config_bytes {cap}")
            }
            Self::MalformedLine(line) => write!(f, "malformed config line {line}"),
            Self::MissingKey(k) => write!(f, "missing config key {k}"),
            Self::InvalidValue(k) => write!(f, "invalid config value for {k}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl TextureAuthorConfig {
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
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                return Err(ConfigError::MalformedLine(idx + 1));
            };
            let key = k.trim();
            let val = v.trim();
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
            let inner = s.trim_matches('"');
            let v: f64 = inner.parse().map_err(|_| ConfigError::InvalidValue(k))?;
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

        let max_config_bytes = parse_usize("tex38_max_config_bytes")?;
        if raw.len() > max_config_bytes {
            return Err(ConfigError::ExceedsMaxBytes {
                len: raw.len(),
                cap: max_config_bytes,
            });
        }
        let max_dim = parse_usize("tex38_max_dim")?;
        let max_layers = parse_usize("tex38_max_layers")?;
        let bake_padding_px = parse_usize("tex38_bake_padding_px")?;
        if max_dim > 4096 || max_layers > 256 || bake_padding_px > 64 {
            return Err(ConfigError::InvalidValue("tex38_max_dim"));
        }

        let cfg = Self {
            max_config_bytes,
            max_dim,
            max_layers,
            bake_padding_px,
            cage_distance: parse_f64("tex38_cage_distance")?,
            normal_angle_budget_deg: parse_f64("tex38_normal_angle_budget_deg")?,
            seam_angle_budget_deg: parse_f64("tex38_seam_angle_budget_deg")?,
            curvature_budget: parse_f64("tex38_curvature_budget")?,
            ao_budget: parse_f64("tex38_ao_budget")?,
            thickness_budget: parse_f64("tex38_thickness_budget")?,
            blend_tol: parse_f64("tex38_blend_tol")?,
            ao_samples: parse_usize("tex38_ao_samples")?,
            run_id: parse_str("tex38_run_id")?,
            artifact_subdir: parse_str("tex38_artifact_subdir")?,
        };
        if cfg.ao_samples > 1024 {
            return Err(ConfigError::InvalidValue("tex38_ao_samples"));
        }
        Ok(cfg)
    }
}
