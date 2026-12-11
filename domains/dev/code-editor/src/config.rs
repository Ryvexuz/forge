use crate::error::EditorError;
use crate::measurement::Budget;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorConfig {
    pub file_bytes: usize,
    pub open_ms: u64,
    pub edit_p99_us: u64,
    pub input_present_p99_us: u64,
    pub max_stall_ms: u64,
    pub measure_edits: usize,
    pub warmup_edits: usize,
    pub peak_bytes: u64,
    pub seed: u64,
    pub request_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
    pub message_bytes: usize,
    pub json_depth: usize,
    pub stderr_bytes: usize,
    pub max_cursors: usize,
    pub max_insert_bytes: usize,
    pub host_frame_bytes: usize,
    pub file_limit_bytes: usize,
    pub header_bytes: usize,
    pub trace_cases: usize,
    pub trace_steps: usize,
    pub fixture_dir: String,
    pub workspace_dir: String,
    pub fixture_manifest: String,
    pub host_exe: Option<String>,
    pub rust_server_exe: Option<String>,
    pub ll_server_exe: Option<String>,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            file_bytes: 100_000_000,
            open_ms: 2_000,
            edit_p99_us: 16_000,
            input_present_p99_us: 50_000,
            max_stall_ms: 100,
            measure_edits: 1_000,
            warmup_edits: 100,
            peak_bytes: 1_000_000_000,
            seed: 0x9E37_79B9_7F4A_7C15,
            request_timeout_ms: 5_000,
            shutdown_timeout_ms: 2_000,
            message_bytes: 4_194_304,
            json_depth: 64,
            stderr_bytes: 65_536,
            max_cursors: 10_000,
            max_insert_bytes: 16_777_216,
            host_frame_bytes: 4_194_304,
            file_limit_bytes: 200_000_000,
            header_bytes: 8_192,
            trace_cases: 32,
            trace_steps: 200,
            fixture_dir: "scratch/node210/fixtures".to_string(),
            workspace_dir: "scratch/node210/workspace".to_string(),
            fixture_manifest: "tests/fixtures/README.md".to_string(),
            host_exe: None,
            rust_server_exe: None,
            ll_server_exe: None,
        }
    }
}

pub const REQUIRED_NUMERIC_KEYS: &[&str] = &[
    "node210_file_bytes",
    "node210_open_ms",
    "node210_edit_p99_us",
    "node210_input_present_p99_us",
    "node210_max_stall_ms",
    "node210_measure_edits",
    "node210_warmup_edits",
    "node210_peak_bytes",
    "node210_seed",
    "node210_request_timeout_ms",
    "node210_shutdown_timeout_ms",
    "node210_message_bytes",
    "node210_json_depth",
    "node210_stderr_bytes",
    "node210_max_cursors",
    "node210_max_insert_bytes",
    "node210_host_frame_bytes",
    "node210_file_limit_bytes",
    "node210_header_bytes",
    "node210_trace_cases",
    "node210_trace_steps",
];

impl EditorConfig {
    pub fn budget(&self) -> Budget {
        Budget {
            open_ms: self.open_ms,
            edit_p99_us: self.edit_p99_us,
            input_present_p99_us: self.input_present_p99_us,
            max_stall_ms: self.max_stall_ms,
            peak_bytes: self.peak_bytes,
        }
    }

    pub fn discover_from_ancestors(start: &Path) -> Result<Self, EditorError> {
        let allow_harness =
            std::env::var("FORGE_ALLOW_HARNESS_CONFIG").as_deref() == Ok("1");
        let mut cur = Some(start);
        while let Some(dir) = cur {
            if dir.join("forge.toml").is_file() {
                return Self::from_file_or_default(&dir.join("forge.toml"));
            }
            if allow_harness && dir.join("broadsword.toml").is_file() {
                return Self::from_file_or_default(&dir.join("broadsword.toml"));
            }
            cur = dir.parent();
        }
        Ok(Self::default())
    }

    pub fn from_broadsword_or_default(root: &Path) -> Result<Self, EditorError> {
        let forge_path = root.join("forge.toml");
        if forge_path.exists() {
            return Self::from_file_or_default(&forge_path);
        }
        if std::env::var("FORGE_ALLOW_HARNESS_CONFIG").as_deref() == Ok("1") {
            let bs_path = root.join("broadsword.toml");
            if bs_path.exists() {
                return Self::from_file_or_default(&bs_path);
            }
        }
        Ok(Self::default())
    }

    fn from_file_or_default(path: &Path) -> Result<Self, EditorError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| EditorError::ConfigError(format!("failed to read {}: {e}", path.display())))?;
        Self::parse_toml_inner(&text, false)
    }

    pub fn from_toml_str_strict(src: &str) -> Result<Self, EditorError> {
        Self::parse_toml_inner(src, true)
    }

    pub fn validate(&self) -> Result<(), EditorError> {
        if self.file_bytes == 0
            || self.open_ms == 0
            || self.edit_p99_us == 0
            || self.input_present_p99_us == 0
            || self.max_stall_ms == 0
            || self.measure_edits == 0
            || self.warmup_edits == 0
            || self.peak_bytes == 0
            || self.seed == 0
            || self.request_timeout_ms == 0
            || self.shutdown_timeout_ms == 0
            || self.message_bytes == 0
            || self.json_depth == 0
            || self.stderr_bytes == 0
            || self.max_cursors == 0
            || self.max_insert_bytes == 0
            || self.host_frame_bytes == 0
            || self.file_limit_bytes == 0
            || self.header_bytes == 0
            || self.trace_cases == 0
            || self.trace_steps == 0
        {
            return Err(EditorError::ConfigError(
                "all numeric node210_* settings must be strictly positive".to_string(),
            ));
        }
        if self.file_limit_bytes < self.file_bytes {
            return Err(EditorError::ConfigError(format!(
                "node210_file_limit_bytes ({}) must be >= node210_file_bytes ({})",
                self.file_limit_bytes, self.file_bytes
            )));
        }
        validate_safe_rel_path(&self.fixture_dir)?;
        validate_safe_rel_path(&self.workspace_dir)?;
        validate_safe_rel_path(&self.fixture_manifest)?;
        if let Some(ref p) = self.host_exe {
            validate_safe_rel_path(p)?;
        }
        if let Some(ref p) = self.rust_server_exe {
            validate_safe_rel_path(p)?;
        }
        if let Some(ref p) = self.ll_server_exe {
            validate_safe_rel_path(p)?;
        }
        Ok(())
    }

    fn parse_toml_inner(src: &str, strict: bool) -> Result<Self, EditorError> {
        if src.bytes().any(|b| b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t') || src.contains('\x7f') {
            return Err(EditorError::ConfigError(
                "control characters are forbidden in config".to_string(),
            ));
        }

        let mut cfg = Self::default();
        let mut seen = BTreeSet::new();

        for (line_idx, raw_line) in src.lines().enumerate() {
            let line_no = line_idx + 1;
            let trimmed = strip_toml_comment(raw_line)?.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') {
                return Err(EditorError::ConfigError(format!(
                    "line {line_no}: TOML tables are not allowed in flat config"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(EditorError::ConfigError(format!(
                    "line {line_no}: expected key = value"
                )));
            };
            let key = raw_key.trim();
            let val = raw_val.trim();
            if key.is_empty() {
                return Err(EditorError::ConfigError(format!("line {line_no}: empty key")));
            }
            if !seen.insert(key.to_string()) {
                return Err(EditorError::ConfigError(format!(
                    "line {line_no}: duplicate key '{key}'"
                )));
            }

            if !key.starts_with("node210_") {
                if strict {
                    return Err(EditorError::ConfigError(format!(
                        "line {line_no}: unknown non-node210 key '{key}'"
                    )));
                }
                continue;
            }

            match key {
                "node210_file_bytes" => cfg.file_bytes = parse_positive_usize(val, key, line_no)?,
                "node210_open_ms" => cfg.open_ms = parse_positive_u64(val, key, line_no)?,
                "node210_edit_p99_us" => cfg.edit_p99_us = parse_positive_u64(val, key, line_no)?,
                "node210_input_present_p99_us" => {
                    cfg.input_present_p99_us = parse_positive_u64(val, key, line_no)?;
                }
                "node210_max_stall_ms" => cfg.max_stall_ms = parse_positive_u64(val, key, line_no)?,
                "node210_measure_edits" => {
                    cfg.measure_edits = parse_positive_usize(val, key, line_no)?;
                }
                "node210_warmup_edits" => {
                    cfg.warmup_edits = parse_positive_usize(val, key, line_no)?;
                }
                "node210_peak_bytes" => cfg.peak_bytes = parse_positive_u64(val, key, line_no)?,
                "node210_seed" => cfg.seed = parse_positive_u64(val, key, line_no)?,
                "node210_request_timeout_ms" => {
                    cfg.request_timeout_ms = parse_positive_u64(val, key, line_no)?;
                }
                "node210_shutdown_timeout_ms" => {
                    cfg.shutdown_timeout_ms = parse_positive_u64(val, key, line_no)?;
                }
                "node210_message_bytes" => {
                    cfg.message_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_json_depth" => cfg.json_depth = parse_positive_usize(val, key, line_no)?,
                "node210_stderr_bytes" => {
                    cfg.stderr_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_max_cursors" => cfg.max_cursors = parse_positive_usize(val, key, line_no)?,
                "node210_max_insert_bytes" => {
                    cfg.max_insert_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_host_frame_bytes" => {
                    cfg.host_frame_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_file_limit_bytes" => {
                    cfg.file_limit_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_header_bytes" => {
                    cfg.header_bytes = parse_positive_usize(val, key, line_no)?;
                }
                "node210_trace_cases" => cfg.trace_cases = parse_positive_usize(val, key, line_no)?,
                "node210_trace_steps" => cfg.trace_steps = parse_positive_usize(val, key, line_no)?,
                "node210_fixture_dir" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.fixture_dir = s;
                }
                "node210_workspace_dir" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.workspace_dir = s;
                }
                "node210_fixture_manifest" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.fixture_manifest = s;
                }
                "node210_host_exe" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.host_exe = Some(s);
                }
                "node210_rust_server_exe" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.rust_server_exe = Some(s);
                }
                "node210_ll_server_exe" => {
                    let s = parse_toml_string(val, key, line_no)?;
                    validate_safe_rel_path(&s)?;
                    cfg.ll_server_exe = Some(s);
                }
                _ => {
                    return Err(EditorError::ConfigError(format!(
                        "line {line_no}: unknown key '{key}'"
                    )));
                }
            }
        }

        if strict {
            for &req in REQUIRED_NUMERIC_KEYS {
                if !seen.contains(req) {
                    return Err(EditorError::ConfigError(format!(
                        "missing required key '{req}'"
                    )));
                }
            }
        }

        cfg.validate()?;
        Ok(cfg)
    }
}

pub fn validate_safe_rel_path(path: &str) -> Result<(), EditorError> {
    if path.is_empty() {
        return Err(EditorError::ConfigError("path setting cannot be empty".to_string()));
    }
    if path.chars().any(|c| c.is_control()) {
        return Err(EditorError::ConfigError(
            "path setting contains control characters".to_string(),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(EditorError::ConfigError(format!(
            "absolute or UNC path rejected: '{path}'"
        )));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(EditorError::ConfigError(format!(
            "drive-letter path rejected: '{path}'"
        )));
    }
    for segment in path.split(['/', '\\']) {
        if segment == ".." {
            return Err(EditorError::ConfigError(format!(
                "parent-escape '..' rejected in path: '{path}'"
            )));
        }
        if segment.contains('\0') {
            return Err(EditorError::ConfigError("NUL byte in path".to_string()));
        }
    }
    Ok(())
}

fn strip_toml_comment(line: &str) -> Result<&str, EditorError> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return Ok(&line[..idx]);
        }
    }
    if in_quotes {
        return Err(EditorError::ConfigError("unterminated string literal".to_string()));
    }
    Ok(line)
}

fn parse_positive_u64(raw: &str, key: &str, line_no: usize) -> Result<u64, EditorError> {
    if raw.starts_with('"') || raw.starts_with('\'') {
        return Err(EditorError::ConfigError(format!(
            "line {line_no}: expected integer for '{key}', found string"
        )));
    }
    if raw.starts_with('-') {
        return Err(EditorError::ConfigError(format!(
            "line {line_no}: negative value rejected for '{key}'"
        )));
    }
    let cleaned: String = raw.chars().filter(|&c| c != '_').collect();
    let v = if let Some(hex) = cleaned.strip_prefix("0x").or_else(|| cleaned.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        cleaned.parse::<u64>()
    }
    .map_err(|e| {
        EditorError::ConfigError(format!(
            "line {line_no}: invalid u64 '{raw}' for '{key}': {e}"
        ))
    })?;
    if v == 0 {
        return Err(EditorError::ConfigError(format!(
            "line {line_no}: zero value rejected for '{key}'"
        )));
    }
    Ok(v)
}

fn parse_positive_usize(raw: &str, key: &str, line_no: usize) -> Result<usize, EditorError> {
    let v = parse_positive_u64(raw, key, line_no)?;
    usize::try_from(v).map_err(|_| {
        EditorError::ConfigError(format!(
            "line {line_no}: value {v} overflows usize for '{key}'"
        ))
    })
}

fn parse_toml_string(raw: &str, key: &str, line_no: usize) -> Result<String, EditorError> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| {
            EditorError::ConfigError(format!(
                "line {line_no}: expected double-quoted string for '{key}'"
            ))
        })?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') | Some('r') | Some('t') => {
                    return Err(EditorError::ConfigError(format!(
                        "line {line_no}: control escape rejected in '{key}'"
                    )));
                }
                _ => {
                    return Err(EditorError::ConfigError(format!(
                        "line {line_no}: invalid escape in '{key}'"
                    )));
                }
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}
