//! Strict bounded TOML-subset loader for `audio-device` `broadsword.toml`.
//!
//! Enforces compile-time `SETTINGS_MAX_BYTES` BEFORE reading a full config file,
//! rejects duplicate/unknown keys, quoted lookalike keys, NaN/inf/zero capacities,
//! weakened acceptance bounds (> 10 ms limit, < 3600 s soak, > 0 dropouts),
//! insufficient soak timeout, and unsafe paths (drive letters, UNC, `..`, ADS `:`,
//! Windows reserved device names, or symlinks/reparse points).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;

/// Bootstrap size cap stamped from the reviewed profile (16 KiB).
pub const SETTINGS_MAX_BYTES: usize = 16_384;
/// Acceptance contract floor/ceiling values from Node 1.10 roadmap.
pub const MAX_ALLOWED_ROUND_TRIP_LIMIT_NS: u64 = 10_000_000;
pub const MIN_REQUIRED_SOAK_SECONDS: u64 = 3600;
pub const MAX_ALLOWED_DROPOUTS: u64 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct AudioDeviceConfig {
    pub round_trip_limit_ns: u64,
    pub soak_seconds: u64,
    pub allowed_dropouts: u64,
    pub warmup_seconds: u64,
    pub test_timeout_seconds: u64,
    pub latency_timeout_seconds: u64,
    pub soak_timeout_seconds: u64,
    pub shutdown_grace_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: String,
    pub buffer_frames: u32,
    pub ring_capacity_frames: usize,
    pub probe_seed: u64,
    pub probe_level: f64,
    pub min_probes: u32,
    pub drift_ppm_max: u32,
    pub corr_min_ratio: f64,
    pub telemetry_capacity: usize,
    pub capture_max_bytes: usize,
    pub cpu_ceiling_pct: u32,
    pub fixture_dir: String,
    pub backend: String,
    pub input_endpoint: String,
    pub output_endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    OversizedFile { actual: u64, limit: usize },
    SymlinkOrReparsePoint(String),
    Syntax(String),
    DuplicateKey(String),
    UnknownKey(String),
    MissingKey(String),
    InvalidValue { key: String, detail: String },
    WeakenedProfile(String),
    UnsafePath { key: String, path: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => write!(f, "config I/O error: {m}"),
            Self::OversizedFile { actual, limit } => {
                write!(f, "config size {actual} exceeds bootstrap cap {limit}")
            }
            Self::SymlinkOrReparsePoint(p) => {
                write!(f, "config refuses symlink/reparse point: {p}")
            }
            Self::Syntax(m) => write!(f, "config syntax error: {m}"),
            Self::DuplicateKey(k) => write!(f, "duplicate config key `{k}`"),
            Self::UnknownKey(k) => write!(f, "unknown config key `{k}`"),
            Self::MissingKey(k) => write!(f, "missing required config key `{k}`"),
            Self::InvalidValue { key, detail } => {
                write!(f, "invalid config value for `{key}`: {detail}")
            }
            Self::WeakenedProfile(m) => write!(f, "acceptance profile weakened: {m}"),
            Self::UnsafePath { key, path } => {
                write!(f, "unsafe relative path for `{key}`: `{path}`")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

const EXPECTED_KEYS: [&str; 25] = [
    "audio_device_round_trip_limit_ns",
    "audio_device_soak_seconds",
    "audio_device_allowed_dropouts",
    "audio_device_warmup_seconds",
    "audio_device_test_timeout_seconds",
    "audio_device_latency_timeout_seconds",
    "audio_device_soak_timeout_seconds",
    "audio_device_shutdown_grace_ms",
    "audio_device_sample_rate",
    "audio_device_channels",
    "audio_device_sample_format",
    "audio_device_buffer_frames",
    "audio_device_ring_capacity_frames",
    "audio_device_probe_seed",
    "audio_device_probe_level",
    "audio_device_min_probes",
    "audio_device_drift_ppm_max",
    "audio_device_corr_min_ratio",
    "audio_device_telemetry_capacity",
    "audio_device_capture_max_bytes",
    "audio_device_cpu_ceiling_pct",
    "audio_device_fixture_dir",
    "audio_device_backend",
    "audio_device_input_endpoint",
    "audio_device_output_endpoint",
];

fn strip_comment_outside_quotes(line: &str) -> Result<&str, ConfigError> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && ch == '#' {
            return Ok(&line[..idx]);
        }
    }
    if in_quotes {
        return Err(ConfigError::Syntax("unterminated string literal".into()));
    }
    Ok(line)
}

pub fn validate_safe_relative_path(key: &str, raw: &str) -> Result<(), ConfigError> {
    if raw.is_empty()
        || raw.chars().any(|c| c.is_control() || c == ':')
        || raw.starts_with('/')
        || raw.starts_with('\\')
    {
        return Err(ConfigError::UnsafePath {
            key: key.to_string(),
            path: raw.to_string(),
        });
    }
    for part in raw.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return Err(ConfigError::UnsafePath {
                key: key.to_string(),
                path: raw.to_string(),
            });
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err(ConfigError::UnsafePath {
                key: key.to_string(),
                path: raw.to_string(),
            });
        }
    }
    Ok(())
}

fn check_no_links(path: &Path) -> Result<(), ConfigError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| ConfigError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() {
        return Err(ConfigError::SymlinkOrReparsePoint(
            path.display().to_string(),
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(ConfigError::SymlinkOrReparsePoint(
                path.display().to_string(),
            ));
        }
    }
    if meta.len() > SETTINGS_MAX_BYTES as u64 {
        return Err(ConfigError::OversizedFile {
            actual: meta.len(),
            limit: SETTINGS_MAX_BYTES,
        });
    }
    Ok(())
}

/// Loads `broadsword.toml` enforcing `SETTINGS_MAX_BYTES` before reading.
pub fn load_from_path(path: &Path) -> Result<AudioDeviceConfig, ConfigError> {
    check_no_links(path)?;
    let file = OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| ConfigError::Io(e.to_string()))?;
    let mut buf = Vec::new();
    let read_n = file
        .take((SETTINGS_MAX_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| ConfigError::Io(e.to_string()))?;
    if read_n > SETTINGS_MAX_BYTES {
        return Err(ConfigError::OversizedFile {
            actual: read_n as u64,
            limit: SETTINGS_MAX_BYTES,
        });
    }
    let text = String::from_utf8(buf).map_err(|_| ConfigError::Syntax("non-UTF8 config".into()))?;
    parse_config_str(&text)
}

/// Parses and strictly validates raw config text.
pub fn parse_config_str(text: &str) -> Result<AudioDeviceConfig, ConfigError> {
    if text.len() > SETTINGS_MAX_BYTES {
        return Err(ConfigError::OversizedFile {
            actual: text.len() as u64,
            limit: SETTINGS_MAX_BYTES,
        });
    }
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for raw_line in text.lines() {
        let stripped = strip_comment_outside_quotes(raw_line)?.trim();
        if stripped.is_empty() {
            continue;
        }
        let Some((raw_k, raw_v)) = stripped.split_once('=') else {
            return Err(ConfigError::Syntax(format!(
                "expected key = value, got `{stripped}`"
            )));
        };
        let key = raw_k.trim();
        if key.is_empty()
            || key.contains('"')
            || key.contains('\'')
            || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(ConfigError::Syntax(format!("invalid key token `{key}`")));
        }
        if !EXPECTED_KEYS.contains(&key) {
            return Err(ConfigError::UnknownKey(key.to_string()));
        }
        if map.contains_key(key) {
            return Err(ConfigError::DuplicateKey(key.to_string()));
        }
        let val = raw_v.trim();
        if val.is_empty() {
            return Err(ConfigError::InvalidValue {
                key: key.to_string(),
                detail: "empty value".into(),
            });
        }
        map.insert(key.to_string(), val.to_string());
    }

    for &req in &EXPECTED_KEYS {
        if !map.contains_key(req) {
            return Err(ConfigError::MissingKey(req.to_string()));
        }
    }

    let get_u64 = |k: &str| -> Result<u64, ConfigError> {
        let s = map[k].replace('_', "");
        s.parse::<u64>().map_err(|_| ConfigError::InvalidValue {
            key: k.to_string(),
            detail: format!("expected unsigned integer, got `{}`", map[k]),
        })
    };
    let get_f64 = |k: &str| -> Result<f64, ConfigError> {
        let v: f64 = map[k].parse().map_err(|_| ConfigError::InvalidValue {
            key: k.to_string(),
            detail: format!("expected finite f64, got `{}`", map[k]),
        })?;
        if !v.is_finite() {
            return Err(ConfigError::InvalidValue {
                key: k.to_string(),
                detail: "non-finite f64".into(),
            });
        }
        Ok(v)
    };
    let get_str = |k: &str| -> Result<String, ConfigError> {
        let raw = map[k].as_str();
        if !(raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2) {
            return Err(ConfigError::InvalidValue {
                key: k.to_string(),
                detail: format!("expected quoted string, got `{raw}`"),
            });
        }
        let inner = &raw[1..raw.len() - 1];
        if inner.is_empty() || inner.chars().any(|c| c.is_control()) {
            return Err(ConfigError::InvalidValue {
                key: k.to_string(),
                detail: "empty or control-char string".into(),
            });
        }
        Ok(inner.to_string())
    };

    let round_trip_limit_ns = get_u64("audio_device_round_trip_limit_ns")?;
    let soak_seconds = get_u64("audio_device_soak_seconds")?;
    let allowed_dropouts = get_u64("audio_device_allowed_dropouts")?;
    if round_trip_limit_ns == 0 || round_trip_limit_ns > MAX_ALLOWED_ROUND_TRIP_LIMIT_NS {
        return Err(ConfigError::WeakenedProfile(format!(
            "round_trip_limit_ns={round_trip_limit_ns} violates strict 1..={MAX_ALLOWED_ROUND_TRIP_LIMIT_NS}"
        )));
    }
    if soak_seconds < MIN_REQUIRED_SOAK_SECONDS {
        return Err(ConfigError::WeakenedProfile(format!(
            "soak_seconds={soak_seconds} < {MIN_REQUIRED_SOAK_SECONDS}"
        )));
    }
    if allowed_dropouts > MAX_ALLOWED_DROPOUTS {
        return Err(ConfigError::WeakenedProfile(format!(
            "allowed_dropouts={allowed_dropouts} > {MAX_ALLOWED_DROPOUTS}"
        )));
    }

    let warmup_seconds = get_u64("audio_device_warmup_seconds")?;
    let test_timeout_seconds = get_u64("audio_device_test_timeout_seconds")?;
    let latency_timeout_seconds = get_u64("audio_device_latency_timeout_seconds")?;
    let soak_timeout_seconds = get_u64("audio_device_soak_timeout_seconds")?;
    let shutdown_grace_ms = get_u64("audio_device_shutdown_grace_ms")?;

    let min_soak_timeout = warmup_seconds
        .checked_add(soak_seconds)
        .and_then(|s| s.checked_add(shutdown_grace_ms.div_ceil(1000) + 1))
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_soak_timeout_seconds".into(),
            detail: "duration overflow".into(),
        })?;
    if soak_timeout_seconds < min_soak_timeout {
        return Err(ConfigError::InvalidValue {
            key: "audio_device_soak_timeout_seconds".into(),
            detail: format!(
                "soak_timeout_seconds={soak_timeout_seconds} <= warmup+soak+shutdown={min_soak_timeout}"
            ),
        });
    }
    if test_timeout_seconds == 0 || latency_timeout_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "audio_device_test_timeout_seconds".into(),
            detail: "timeouts must be > 0".into(),
        });
    }

    let sample_rate_u64 = get_u64("audio_device_sample_rate")?;
    let sample_rate = u32::try_from(sample_rate_u64)
        .ok()
        .filter(|&r| r > 0)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_sample_rate".into(),
            detail: "invalid sample rate".into(),
        })?;
    let channels = u16::try_from(get_u64("audio_device_channels")?)
        .ok()
        .filter(|&c| (1..=32).contains(&c))
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_channels".into(),
            detail: "channels must be in 1..=32".into(),
        })?;
    let sample_format = get_str("audio_device_sample_format")?;
    if !matches!(sample_format.as_str(), "f32" | "i16" | "i24" | "i32") {
        return Err(ConfigError::InvalidValue {
            key: "audio_device_sample_format".into(),
            detail: format!("unsupported sample_format `{sample_format}`"),
        });
    }
    let buffer_frames = u32::try_from(get_u64("audio_device_buffer_frames")?)
        .ok()
        .filter(|&b| b > 0)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_buffer_frames".into(),
            detail: "buffer_frames must be > 0".into(),
        })?;
    let ring_capacity_frames = usize::try_from(get_u64("audio_device_ring_capacity_frames")?)
        .ok()
        .filter(|&r| r >= buffer_frames as usize * 2)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_ring_capacity_frames".into(),
            detail: "ring capacity must be >= 2 * buffer_frames".into(),
        })?;
    let probe_seed = get_u64("audio_device_probe_seed")?;
    let probe_level = get_f64("audio_device_probe_level")?;
    if !(0.001..=0.95).contains(&probe_level) {
        return Err(ConfigError::InvalidValue {
            key: "audio_device_probe_level".into(),
            detail: format!("probe_level {probe_level} outside [0.001, 0.95]"),
        });
    }
    let min_probes = u32::try_from(get_u64("audio_device_min_probes")?)
        .ok()
        .filter(|&m| m > 0)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_min_probes".into(),
            detail: "min_probes must be > 0".into(),
        })?;
    let drift_ppm_max = u32::try_from(get_u64("audio_device_drift_ppm_max")?).map_err(|_| {
        ConfigError::InvalidValue {
            key: "audio_device_drift_ppm_max".into(),
            detail: "overflow".into(),
        }
    })?;
    let corr_min_ratio = get_f64("audio_device_corr_min_ratio")?;
    if !(0.1..=1.0).contains(&corr_min_ratio) {
        return Err(ConfigError::InvalidValue {
            key: "audio_device_corr_min_ratio".into(),
            detail: "corr_min_ratio outside [0.1, 1.0]".into(),
        });
    }
    let telemetry_capacity = usize::try_from(get_u64("audio_device_telemetry_capacity")?)
        .ok()
        .filter(|&c| c > 0)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_telemetry_capacity".into(),
            detail: "telemetry_capacity must be > 0".into(),
        })?;
    let capture_max_bytes = usize::try_from(get_u64("audio_device_capture_max_bytes")?)
        .ok()
        .filter(|&c| c > 0)
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_capture_max_bytes".into(),
            detail: "capture_max_bytes must be > 0".into(),
        })?;
    let cpu_ceiling_pct = u32::try_from(get_u64("audio_device_cpu_ceiling_pct")?)
        .ok()
        .filter(|&p| (1..=100).contains(&p))
        .ok_or_else(|| ConfigError::InvalidValue {
            key: "audio_device_cpu_ceiling_pct".into(),
            detail: "cpu_ceiling_pct must be in 1..=100".into(),
        })?;

    let fixture_dir = get_str("audio_device_fixture_dir")?;
    validate_safe_relative_path("audio_device_fixture_dir", &fixture_dir)?;
    let backend = get_str("audio_device_backend")?;
    let input_endpoint = get_str("audio_device_input_endpoint")?;
    let output_endpoint = get_str("audio_device_output_endpoint")?;

    Ok(AudioDeviceConfig {
        round_trip_limit_ns,
        soak_seconds,
        allowed_dropouts,
        warmup_seconds,
        test_timeout_seconds,
        latency_timeout_seconds,
        soak_timeout_seconds,
        shutdown_grace_ms,
        sample_rate,
        channels,
        sample_format,
        buffer_frames,
        ring_capacity_frames,
        probe_seed,
        probe_level,
        min_probes,
        drift_ppm_max,
        corr_min_ratio,
        telemetry_capacity,
        capture_max_bytes,
        cpu_ceiling_pct,
        fixture_dir,
        backend,
        input_endpoint,
        output_endpoint,
    })
}

/// The crate's built-in profile (`broadsword.toml`), as used by
/// `Playback::try_open`. Callers in other crates override the stream format
/// fields they need instead of reading the file by path.
pub fn default_profile() -> Result<AudioDeviceConfig, ConfigError> {
    parse_config_str(include_str!("../broadsword.toml"))
}
