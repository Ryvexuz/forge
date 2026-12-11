use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::{PhysicsError, Vec3, validate_finite_f64, validate_non_subnormal_f64};

pub const INITIAL_SETTINGS_MAX_BYTES: usize = 65_536;

pub const REQUIRED_RIGID31_KEYS: [&str; 41] = [
    "rigid31_box_count",
    "rigid31_step_seconds",
    "rigid31_settle_steps",
    "rigid31_observe_steps",
    "rigid31_max_penetration_edges",
    "rigid31_max_centre_drift_edges",
    "rigid31_max_linear_speed",
    "rigid31_max_angular_speed",
    "rigid31_numeric_relative_tolerance",
    "rigid31_numeric_absolute_tolerance",
    "rigid31_fixture_dir",
    "rigid31_artifact_subdir",
    "rigid31_max_root_search_levels",
    "rigid31_max_bodies",
    "rigid31_max_pairs",
    "rigid31_max_joints",
    "rigid31_max_steps",
    "rigid31_max_input_bytes",
    "rigid31_max_output_bytes",
    "rigid31_max_gjk_iterations",
    "rigid31_max_epa_iterations",
    "rigid31_max_epa_faces",
    "rigid31_solver_velocity_iterations",
    "rigid31_solver_position_iterations",
    "rigid31_probe_timeout_seconds",
    "rigid31_mass_min",
    "rigid31_mass_max",
    "rigid31_inertia_min",
    "rigid31_inertia_max",
    "rigid31_extent_min",
    "rigid31_extent_max",
    "rigid31_coord_abs_max",
    "rigid31_vel_abs_max",
    "rigid31_ang_vel_abs_max",
    "rigid31_dt_min",
    "rigid31_dt_max",
    "rigid31_gravity_abs_max",
    "rigid31_restitution_min",
    "rigid31_restitution_max",
    "rigid31_friction_min",
    "rigid31_friction_max",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlValue {
    Str(String),
    Int(i64),
    FloatLiteral(String),
    Bool(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootLayout {
    Projects,
    Worktrees,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRoot {
    pub broadsword_root: PathBuf,
    pub scratch_dir: PathBuf,
    pub artifact_dir: PathBuf,
    pub layout: RootLayout,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rigid31Settings {
    pub rigid31_box_count: usize,
    pub rigid31_step_seconds: f64,
    pub rigid31_settle_steps: u64,
    pub rigid31_observe_steps: u64,
    pub rigid31_max_penetration_edges: f64,
    pub rigid31_max_centre_drift_edges: f64,
    pub rigid31_max_linear_speed: f64,
    pub rigid31_max_angular_speed: f64,
    pub rigid31_numeric_relative_tolerance: f64,
    pub rigid31_numeric_absolute_tolerance: f64,
    pub rigid31_fixture_dir: String,
    pub rigid31_artifact_subdir: String,
    pub rigid31_max_root_search_levels: usize,
    pub rigid31_max_bodies: usize,
    pub rigid31_max_pairs: usize,
    pub rigid31_max_joints: usize,
    pub rigid31_max_steps: u64,
    pub rigid31_max_input_bytes: usize,
    pub rigid31_max_output_bytes: u64,
    pub rigid31_max_gjk_iterations: usize,
    pub rigid31_max_epa_iterations: usize,
    pub rigid31_max_epa_faces: usize,
    pub rigid31_solver_velocity_iterations: usize,
    pub rigid31_solver_position_iterations: usize,
    pub rigid31_probe_timeout_seconds: u64,
    pub rigid31_mass_min: f64,
    pub rigid31_mass_max: f64,
    pub rigid31_inertia_min: f64,
    pub rigid31_inertia_max: f64,
    pub rigid31_extent_min: f64,
    pub rigid31_extent_max: f64,
    pub rigid31_coord_abs_max: f64,
    pub rigid31_vel_abs_max: f64,
    pub rigid31_ang_vel_abs_max: f64,
    pub rigid31_dt_min: f64,
    pub rigid31_dt_max: f64,
    pub rigid31_gravity_abs_max: f64,
    pub rigid31_restitution_min: f64,
    pub rigid31_restitution_max: f64,
    pub rigid31_friction_min: f64,
    pub rigid31_friction_max: f64,
}

fn check_no_forbidden_line_breaks(input: &str, allow_crlf: bool) -> Result<String, PhysicsError> {
    let mut normalized = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    let mut line = 1usize;

    while let Some((_, ch)) = chars.next() {
        match ch {
            '\n' => {
                line += 1;
                normalized.push('\n');
            }
            '\r' => {
                if allow_crlf && matches!(chars.peek(), Some((_, '\n'))) {
                    chars.next();
                    line += 1;
                    normalized.push('\n');
                } else {
                    return Err(PhysicsError::MalformedSyntax {
                        line,
                        detail: "forbidden carriage return line break".to_string(),
                    });
                }
            }
            '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => {
                return Err(PhysicsError::MalformedSyntax {
                    line,
                    detail: format!("forbidden non-LF line break U+{:04X}", ch as u32),
                });
            }
            other => normalized.push(other),
        }
    }
    Ok(normalized)
}

fn strip_comment_outside_quotes(raw_line: &str, line_num: usize) -> Result<&str, PhysicsError> {
    let bytes = raw_line.as_bytes();
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b'#' {
            return Ok(&raw_line[..idx]);
        }
    }

    if in_quotes {
        return Err(PhysicsError::MalformedSyntax {
            line: line_num,
            detail: "unterminated string literal".to_string(),
        });
    }

    Ok(raw_line)
}

fn parse_double_quoted_string(val: &str, line_num: usize) -> Result<String, PhysicsError> {
    let mut chars = val.chars();
    if chars.next() != Some('"') {
        return Err(PhysicsError::MalformedSyntax {
            line: line_num,
            detail: "expected opening '\"'".to_string(),
        });
    }

    let mut out = String::new();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                closed = true;
                break;
            }
            '\\' => {
                let esc = chars.next().ok_or_else(|| PhysicsError::MalformedSyntax {
                    line: line_num,
                    detail: "unterminated escape sequence".to_string(),
                })?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    _ => {
                        return Err(PhysicsError::MalformedSyntax {
                            line: line_num,
                            detail: format!("unsupported string escape '\\{esc}'"),
                        });
                    }
                }
            }
            other => out.push(other),
        }
    }

    if !closed {
        return Err(PhysicsError::MalformedSyntax {
            line: line_num,
            detail: "unterminated double-quoted string".to_string(),
        });
    }

    let remainder: String = chars.collect();
    if !remainder.trim_matches([' ', '\t']).is_empty() {
        return Err(PhysicsError::MalformedSyntax {
            line: line_num,
            detail: "unexpected trailing tokens after closing quote".to_string(),
        });
    }

    Ok(out)
}

fn is_valid_number_syntax(s: &str, allow_float: bool) -> Result<bool, String> {
    if s.is_empty() {
        return Err("empty numeric token".to_string());
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "nan" | "+nan" | "-nan" | "inf" | "+inf" | "-inf" | "infinity" | "+infinity" | "-infinity"
    ) {
        return Err(format!("non-finite numeric token '{s}'"));
    }

    if s.starts_with("++") || s.starts_with("--") || s.starts_with("+-") || s.starts_with("-+") {
        return Err(format!("invalid sign prefix in '{s}'"));
    }

    let bytes = s.as_bytes();
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
        if i >= bytes.len() || !bytes[i].is_ascii_digit() {
            return Err(format!("sign must precede a digit in '{s}'"));
        }
    }

    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return Err(format!("missing integer digits in '{s}'"));
    }

    if i == bytes.len() {
        return Ok(false); // integer
    }

    if !allow_float {
        return Err(format!("invalid integer token '{s}'"));
    }

    if bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return Err(format!("decimal point must be followed by digits in '{s}'"));
        }
    }

    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return Err(format!("exponent missing digits in '{s}'"));
        }
    }

    if i != bytes.len() {
        return Err(format!("unexpected numeric trailing characters in '{s}'"));
    }

    Ok(true) // float
}

fn parse_flat_toml_internal(
    input: &str,
    allow_crlf: bool,
) -> Result<BTreeMap<String, TomlValue>, PhysicsError> {
    if input.trim().is_empty() {
        return Err(PhysicsError::EmptyInput);
    }

    let normalized = check_no_forbidden_line_breaks(input, allow_crlf)?;
    let mut map = BTreeMap::new();
    let mut seen_any = false;

    for (idx, raw_line) in normalized.split('\n').enumerate() {
        let line_num = idx + 1;
        let without_comment = strip_comment_outside_quotes(raw_line, line_num)?;
        let line = without_comment.trim_matches([' ', '\t']);
        if line.is_empty() {
            continue;
        }
        seen_any = true;

        if line.starts_with('[') {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "TOML table headers are not permitted in flat settings".to_string(),
            });
        }

        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "expected 'key = value'".to_string(),
            });
        };

        let key = raw_key.trim_matches([' ', '\t']);
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: format!("invalid key '{key}'"),
            });
        }

        if map.contains_key(key) {
            return Err(PhysicsError::DuplicateKey {
                key: key.to_string(),
            });
        }

        let val = raw_val.trim_matches([' ', '\t']);
        if val.is_empty() {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: format!("empty value for key '{key}'"),
            });
        }

        let parsed = if val.starts_with('"') {
            if val.starts_with("\"\"\"") {
                return Err(PhysicsError::MalformedSyntax {
                    line: line_num,
                    detail: "multiline strings are not permitted".to_string(),
                });
            }
            TomlValue::Str(parse_double_quoted_string(val, line_num)?)
        } else if val == "true" {
            TomlValue::Bool(true)
        } else if val == "false" {
            TomlValue::Bool(false)
        } else {
            match is_valid_number_syntax(val, true) {
                Ok(false) => {
                    let parsed_int =
                        val.parse::<i64>()
                            .map_err(|_| PhysicsError::OutOfBand {
                                field: key.to_string(),
                                detail: format!("integer '{val}' overflows i64"),
                            })?;
                    TomlValue::Int(parsed_int)
                }
                Ok(true) => TomlValue::FloatLiteral(val.to_string()),
                Err(detail) => {
                    if detail.starts_with("non-finite") {
                        return Err(PhysicsError::NonFinite {
                            context: format!("line {line_num} key '{key}': {detail}"),
                        });
                    }
                    return Err(PhysicsError::MalformedSyntax {
                        line: line_num,
                        detail,
                    });
                }
            }
        };

        map.insert(key.to_string(), parsed);
    }

    if !seen_any {
        return Err(PhysicsError::EmptyInput);
    }

    Ok(map)
}

/// Strictly parses a crate-local flat TOML document (LF-only, no duplicate keys).
pub fn parse_strict_toml(input: &str) -> Result<BTreeMap<String, TomlValue>, PhysicsError> {
    parse_flat_toml_internal(input, false)
}

/// Parses a float from a strict decimal/scientific string, rejecting non-finite,
/// invalid signs, and unsupported subnormals.
pub fn parse_strict_f64(raw: &str, field: &str) -> Result<f64, PhysicsError> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("field '{field}': empty or padded float string '{raw}'"),
        });
    }
    match is_valid_number_syntax(raw, true) {
        Ok(_) => {}
        Err(detail) => {
            if detail.starts_with("non-finite") {
                return Err(PhysicsError::NonFinite {
                    context: format!("field '{field}': {detail}"),
                });
            }
            return Err(PhysicsError::MalformedSyntax { line: 0, detail });
        }
    }
    let v = raw.parse::<f64>().map_err(|_| PhysicsError::MalformedSyntax {
        line: 0,
        detail: format!("field '{field}': failed to parse '{raw}' as f64"),
    })?;
    let clean = validate_non_subnormal_f64(v, field)?;
    if clean == 0.0 {
        let mantissa = raw.split(['e', 'E']).next().unwrap_or(raw);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(PhysicsError::OutOfBand {
                field: field.to_string(),
                detail: format!("nonzero decimal literal '{raw}' underflowed to zero"),
            });
        }
    }
    Ok(clean)
}

/// Parses the Broadsword root orchestration `broadsword.toml`, permitting CRLF line
/// endings and unrelated orchestration keys while still rejecting syntax errors,
/// duplicate keys, and missing directory keys (`root`, `scratch_dir`, `projects_dir`, `worktrees_dir`).
pub fn parse_orchestration_root_toml(
    input: &str,
) -> Result<BTreeMap<String, TomlValue>, PhysicsError> {
    let map = parse_flat_toml_internal(input, true)?;
    for req in ["root", "scratch_dir", "projects_dir", "worktrees_dir"] {
        match map.get(req) {
            Some(TomlValue::Str(_)) => {}
            Some(_) => {
                return Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("orchestration key '{req}' must be a string"),
                });
            }
            None => {
                return Err(PhysicsError::MissingSetting {
                    key: req.to_string(),
                });
            }
        }
    }
    Ok(map)
}

pub fn validate_relative_path(raw: &str) -> Result<PathBuf, PhysicsError> {
    if raw.is_empty() {
        return Err(PhysicsError::UnsafePath {
            path: raw.to_string(),
            reason: "empty path".to_string(),
        });
    }
    if raw.contains('\0') {
        return Err(PhysicsError::UnsafePath {
            path: raw.to_string(),
            reason: "NUL byte in path".to_string(),
        });
    }
    if raw.starts_with('/') {
        return Err(PhysicsError::UnsafePath {
            path: raw.to_string(),
            reason: "leading '/' absolute path is forbidden".to_string(),
        });
    }
    if raw.contains('\\') {
        return Err(PhysicsError::UnsafePath {
            path: raw.to_string(),
            reason: "backslashes are forbidden in relative paths".to_string(),
        });
    }
    if raw.contains(':') {
        return Err(PhysicsError::UnsafePath {
            path: raw.to_string(),
            reason: "drive prefixes or colons are forbidden".to_string(),
        });
    }

    let mut out = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(PhysicsError::UnsafePath {
                path: raw.to_string(),
                reason: format!("forbidden path segment '{seg}'"),
            });
        }
        out.push(seg);
    }

    Ok(out)
}

fn ensure_not_symlink(path: &Path, display_path: &str) -> Result<fs::Metadata, PhysicsError> {
    let meta = fs::symlink_metadata(path).map_err(|e| PhysicsError::Io {
        path: display_path.to_string(),
        source: e,
    })?;
    if meta.file_type().is_symlink() {
        return Err(PhysicsError::UnsafePath {
            path: display_path.to_string(),
            reason: "symlink or reparse point is forbidden".to_string(),
        });
    }
    Ok(meta)
}

pub fn read_bounded_no_symlink(path: &Path, max_bytes: usize) -> Result<String, PhysicsError> {
    let display = path.display().to_string();
    let meta = ensure_not_symlink(path, &display)?;
    if !meta.is_file() {
        return Err(PhysicsError::UnsafePath {
            path: display,
            reason: "expected regular file".to_string(),
        });
    }
    if meta.len() > max_bytes as u64 {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "file '{display}' length {} exceeds limit {max_bytes}",
                meta.len()
            ),
        });
    }

    let file = File::open(path).map_err(|e| PhysicsError::Io {
        path: display.clone(),
        source: e,
    })?;
    let fmeta = file.metadata().map_err(|e| PhysicsError::Io {
        path: display.clone(),
        source: e,
    })?;
    if !fmeta.is_file() || fmeta.len() > max_bytes as u64 {
        return Err(PhysicsError::ResourceLimit {
            context: format!("file '{display}' exceeds limit {max_bytes}"),
        });
    }

    let mut buf = Vec::with_capacity(max_bytes.min(65_536));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| PhysicsError::Io {
            path: display.clone(),
            source: e,
        })?;
    if buf.len() > max_bytes {
        return Err(PhysicsError::ResourceLimit {
            context: format!("file '{display}' exceeded byte limit {max_bytes}"),
        });
    }

    String::from_utf8(buf).map_err(|_| PhysicsError::MalformedSyntax {
        line: 0,
        detail: format!("file '{display}' is not valid UTF-8"),
    })
}

pub fn open_safe_under_root(
    root: &Path,
    rel: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, PhysicsError> {
    let rel_buf = validate_relative_path(rel)?;
    let root_meta = ensure_not_symlink(root, &root.display().to_string())?;
    if !root_meta.is_dir() {
        return Err(PhysicsError::UnsafePath {
            path: root.display().to_string(),
            reason: "root is not a directory".to_string(),
        });
    }
    let canon_root = fs::canonicalize(root).map_err(|e| PhysicsError::Io {
        path: root.display().to_string(),
        source: e,
    })?;

    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel_buf.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(PhysicsError::UnsafePath {
                path: rel.to_string(),
                reason: "non-normal path component".to_string(),
            });
        };
        cur.push(seg);
        let cur_disp = cur.display().to_string();
        let meta = ensure_not_symlink(&cur, &cur_disp)?;
        if idx + 1 < comps.len() && !meta.is_dir() {
            return Err(PhysicsError::UnsafePath {
                path: cur_disp,
                reason: "expected directory component".to_string(),
            });
        }
    }

    let file = File::open(&cur).map_err(|e| PhysicsError::Io {
        path: cur.display().to_string(),
        source: e,
    })?;
    let fmeta = file.metadata().map_err(|e| PhysicsError::Io {
        path: cur.display().to_string(),
        source: e,
    })?;
    if !fmeta.is_file() {
        return Err(PhysicsError::UnsafePath {
            path: cur.display().to_string(),
            reason: "target is not a regular file".to_string(),
        });
    }
    if fmeta.len() > max_bytes as u64 {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "file '{rel}' length {} exceeds limit {max_bytes}",
                fmeta.len()
            ),
        });
    }

    let canon_file = fs::canonicalize(&cur).map_err(|e| PhysicsError::Io {
        path: cur.display().to_string(),
        source: e,
    })?;
    if !canon_file.starts_with(&canon_root) {
        return Err(PhysicsError::UnsafePath {
            path: rel.to_string(),
            reason: "resolved path escaped configured root".to_string(),
        });
    }

    let mut buf = Vec::with_capacity(max_bytes.min(65_536));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| PhysicsError::Io {
            path: cur.display().to_string(),
            source: e,
        })?;
    if buf.len() > max_bytes {
        return Err(PhysicsError::ResourceLimit {
            context: format!("file '{rel}' exceeded byte limit {max_bytes}"),
        });
    }

    Ok(buf)
}

pub fn create_exclusive_artifact_file(
    root: &Path,
    rel: &str,
) -> Result<(PathBuf, File), PhysicsError> {
    let rel_buf = validate_relative_path(rel)?;
    let root_meta = ensure_not_symlink(root, &root.display().to_string())?;
    if !root_meta.is_dir() {
        return Err(PhysicsError::UnsafePath {
            path: root.display().to_string(),
            reason: "artifact root is not a directory".to_string(),
        });
    }
    let canon_root = fs::canonicalize(root).map_err(|e| PhysicsError::Io {
        path: root.display().to_string(),
        source: e,
    })?;

    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel_buf.components().collect();
    for comp in &comps[..comps.len().saturating_sub(1)] {
        let Component::Normal(seg) = comp else {
            return Err(PhysicsError::UnsafePath {
                path: rel.to_string(),
                reason: "non-normal directory component".to_string(),
            });
        };
        cur.push(seg);
        let disp = cur.display().to_string();
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(PhysicsError::UnsafePath {
                        path: disp,
                        reason: "ancestor is symlink or non-directory".to_string(),
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|ce| PhysicsError::Io {
                    path: disp.clone(),
                    source: ce,
                })?;
                let meta = ensure_not_symlink(&cur, &disp)?;
                if !meta.is_dir() {
                    return Err(PhysicsError::UnsafePath {
                        path: disp,
                        reason: "created ancestor is not a directory".to_string(),
                    });
                }
            }
            Err(e) => {
                return Err(PhysicsError::Io {
                    path: disp,
                    source: e,
                });
            }
        }
        let canon_dir = fs::canonicalize(&cur).map_err(|e| PhysicsError::Io {
            path: cur.display().to_string(),
            source: e,
        })?;
        if !canon_dir.starts_with(&canon_root) {
            return Err(PhysicsError::UnsafePath {
                path: rel.to_string(),
                reason: "ancestor directory escaped root".to_string(),
            });
        }
    }

    let Some(Component::Normal(file_seg)) = comps.last() else {
        return Err(PhysicsError::UnsafePath {
            path: rel.to_string(),
            reason: "missing file name".to_string(),
        });
    };
    cur.push(file_seg);
    let disp = cur.display().to_string();

    if let Ok(meta) = fs::symlink_metadata(&cur)
        && meta.file_type().is_symlink()
    {
        return Err(PhysicsError::UnsafePath {
            path: disp,
            reason: "target artifact path is a symlink".to_string(),
        });
    }

    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&cur)
        .map_err(|e| PhysicsError::Io {
            path: disp.clone(),
            source: e,
        })?;

    ensure_not_symlink(&cur, &disp)?;
    let canon_target = fs::canonicalize(&cur).map_err(|e| PhysicsError::Io {
        path: disp,
        source: e,
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(PhysicsError::UnsafePath {
            path: rel.to_string(),
            reason: "artifact target escaped root".to_string(),
        });
    }

    Ok((cur, file))
}

fn resolve_rigid_scratch_fallback() -> PathBuf {
    for var in ["FORGE_SCRATCH_DIR", "BROADSWORD_SCRATCH_DIR", "CARGO_TARGET_TMPDIR"] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty()
        {
            let dir = PathBuf::from(val);
            let _ = fs::create_dir_all(&dir);
            return dir;
        }
    }
    let dir = std::env::temp_dir().join("forge-scratch");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn discover_broadsword_root(
    start_dir: &Path,
    max_levels: usize,
    artifact_subdir: &str,
) -> Result<DiscoveredRoot, PhysicsError> {
    let artifact_rel = validate_relative_path(artifact_subdir)?;
    let start_meta = ensure_not_symlink(start_dir, &start_dir.display().to_string())?;
    if !start_meta.is_dir() {
        return Err(PhysicsError::AmbiguousRoot {
            detail: format!("start path '{}' is not a directory", start_dir.display()),
        });
    }
    let canon_start = fs::canonicalize(start_dir).map_err(|e| PhysicsError::Io {
        path: start_dir.display().to_string(),
        source: e,
    })?;

    let allow_harness =
        std::env::var("FORGE_ALLOW_HARNESS_CONFIG").as_deref() == Ok("1");
    let candidates = if allow_harness {
        &["forge.toml", "broadsword.toml"][..]
    } else {
        &["forge.toml"][..]
    };

    let mut cur_dir = Some(canon_start.as_path());
    for _level in 0..=max_levels {
        let Some(dir) = cur_dir else {
            let scratch_dir = resolve_rigid_scratch_fallback();
            let artifact_dir = scratch_dir.join(&artifact_rel);
            return Ok(DiscoveredRoot {
                broadsword_root: canon_start,
                scratch_dir,
                artifact_dir,
                layout: RootLayout::Standalone,
            });
        };
        for fname in candidates {
            let candidate = dir.join(fname);
            match fs::symlink_metadata(&candidate) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(PhysicsError::UnsafePath {
                            path: candidate.display().to_string(),
                            reason: format!("{fname} cannot be a symlink"),
                        });
                    }
                    let text = read_bounded_no_symlink(&candidate, INITIAL_SETTINGS_MAX_BYTES)?;
                    let parsed = parse_flat_toml_internal(&text, true)?;
                    let has_orch_keys = ["root", "scratch_dir", "projects_dir", "worktrees_dir"]
                        .iter()
                        .all(|k| parsed.contains_key(*k));

                    if has_orch_keys {
                        let orch = parse_orchestration_root_toml(&text)?;
                        let get_str = |k: &str| -> Result<String, PhysicsError> {
                            match orch.get(k) {
                                Some(TomlValue::Str(s)) => Ok(s.clone()),
                                _ => Err(PhysicsError::MissingSetting { key: k.to_string() }),
                            }
                        };
                        let root_str = get_str("root")?;
                        let scratch_str = get_str("scratch_dir")?;
                        let projects_str = get_str("projects_dir")?;
                        let worktrees_str = get_str("worktrees_dir")?;

                        let scratch_rel = validate_relative_path(&scratch_str)?;
                        let projects_rel = validate_relative_path(&projects_str)?;
                        let worktrees_rel = validate_relative_path(&worktrees_str)?;

                        let broadsword_root_raw = if root_str == "." {
                            dir.to_path_buf()
                        } else {
                            let root_rel = validate_relative_path(&root_str)?;
                            dir.join(root_rel)
                        };
                        ensure_not_symlink(
                            &broadsword_root_raw,
                            &broadsword_root_raw.display().to_string(),
                        )?;
                        let canon_root =
                            fs::canonicalize(&broadsword_root_raw).map_err(|e| PhysicsError::Io {
                                path: broadsword_root_raw.display().to_string(),
                                source: e,
                            })?;

                        let projects_dir = canon_root.join(&projects_rel);
                        let worktrees_dir = canon_root.join(&worktrees_rel);

                        let in_projects = match fs::symlink_metadata(&projects_dir) {
                            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {
                                let cp = fs::canonicalize(&projects_dir).map_err(|e| PhysicsError::Io {
                                    path: projects_dir.display().to_string(),
                                    source: e,
                                })?;
                                canon_start.starts_with(&cp)
                            }
                            Ok(m) if m.file_type().is_symlink() => {
                                return Err(PhysicsError::UnsafePath {
                                    path: projects_dir.display().to_string(),
                                    reason: "projects_dir cannot be a symlink".to_string(),
                                });
                            }
                            _ => false,
                        };

                        let in_worktrees = match fs::symlink_metadata(&worktrees_dir) {
                            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {
                                let cw =
                                    fs::canonicalize(&worktrees_dir).map_err(|e| PhysicsError::Io {
                                        path: worktrees_dir.display().to_string(),
                                        source: e,
                                    })?;
                                canon_start.starts_with(&cw)
                            }
                            Ok(m) if m.file_type().is_symlink() => {
                                return Err(PhysicsError::UnsafePath {
                                    path: worktrees_dir.display().to_string(),
                                    reason: "worktrees_dir cannot be a symlink".to_string(),
                                });
                            }
                            _ => false,
                        };

                        let layout = match (in_projects, in_worktrees) {
                            (true, false) => RootLayout::Projects,
                            (false, true) => RootLayout::Worktrees,
                            (true, true) => {
                                return Err(PhysicsError::AmbiguousRoot {
                                    detail: "crate directory matches both projects_dir and worktrees_dir"
                                        .to_string(),
                                });
                            }
                            (false, false) => {
                                return Err(PhysicsError::AmbiguousRoot {
                                    detail: format!(
                                        "crate '{}' is not contained in '{}' or '{}'",
                                        canon_start.display(),
                                        projects_dir.display(),
                                        worktrees_dir.display()
                                    ),
                                });
                            }
                        };

                        let scratch_dir = canon_root.join(&scratch_rel);
                        if let Ok(m) = fs::symlink_metadata(&scratch_dir)
                            && m.file_type().is_symlink()
                        {
                            return Err(PhysicsError::UnsafePath {
                                path: scratch_dir.display().to_string(),
                                reason: "scratch_dir cannot be a symlink".to_string(),
                            });
                        }
                        let artifact_dir = scratch_dir.join(artifact_rel);
                        return Ok(DiscoveredRoot {
                            broadsword_root: canon_root,
                            scratch_dir,
                            artifact_dir,
                            layout,
                        });
                    } else if *fname == "forge.toml" {
                        let canon_root = fs::canonicalize(dir).map_err(|e| PhysicsError::Io {
                            path: dir.display().to_string(),
                            source: e,
                        })?;
                        let scratch_dir = resolve_rigid_scratch_fallback();
                        let artifact_dir = scratch_dir.join(&artifact_rel);
                        return Ok(DiscoveredRoot {
                            broadsword_root: canon_root,
                            scratch_dir,
                            artifact_dir,
                            layout: RootLayout::Standalone,
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(PhysicsError::Io {
                        path: candidate.display().to_string(),
                        source: e,
                    });
                }
            }
        }
        cur_dir = dir.parent();
    }

    let scratch_dir = resolve_rigid_scratch_fallback();
    let artifact_dir = scratch_dir.join(&artifact_rel);
    Ok(DiscoveredRoot {
        broadsword_root: canon_start,
        scratch_dir,
        artifact_dir,
        layout: RootLayout::Standalone,
    })
}

impl Rigid31Settings {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, PhysicsError> {
        let toml_path = crate_dir.join("broadsword.toml");
        let text = read_bounded_no_symlink(&toml_path, INITIAL_SETTINGS_MAX_BYTES)?;
        Self::parse_toml(&text)
    }

    pub fn parse_toml(input: &str) -> Result<Self, PhysicsError> {
        let map = parse_strict_toml(input)?;
        let expected: BTreeSet<&str> = REQUIRED_RIGID31_KEYS.into_iter().collect();

        for key in map.keys() {
            if !expected.contains(key.as_str()) {
                return Err(PhysicsError::UnknownSetting { key: key.clone() });
            }
        }
        for key in REQUIRED_RIGID31_KEYS {
            if !map.contains_key(key) {
                return Err(PhysicsError::MissingSetting {
                    key: key.to_string(),
                });
            }
        }

        let get_usize = |key: &str| -> Result<usize, PhysicsError> {
            match map.get(key) {
                Some(TomlValue::Int(v)) => {
                    if *v <= 0 {
                        return Err(PhysicsError::OutOfBand {
                            field: key.to_string(),
                            detail: format!("must be > 0, got {v}"),
                        });
                    }
                    usize::try_from(*v).map_err(|_| PhysicsError::OutOfBand {
                        field: key.to_string(),
                        detail: format!("integer {v} overflows usize"),
                    })
                }
                Some(_) => Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("setting '{key}' must be an integer"),
                }),
                None => Err(PhysicsError::MissingSetting {
                    key: key.to_string(),
                }),
            }
        };

        let get_u64 = |key: &str| -> Result<u64, PhysicsError> {
            match map.get(key) {
                Some(TomlValue::Int(v)) => {
                    if *v <= 0 {
                        return Err(PhysicsError::OutOfBand {
                            field: key.to_string(),
                            detail: format!("must be > 0, got {v}"),
                        });
                    }
                    u64::try_from(*v).map_err(|_| PhysicsError::OutOfBand {
                        field: key.to_string(),
                        detail: format!("integer {v} overflows u64"),
                    })
                }
                Some(_) => Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("setting '{key}' must be an integer"),
                }),
                None => Err(PhysicsError::MissingSetting {
                    key: key.to_string(),
                }),
            }
        };

        let get_str = |key: &str| -> Result<String, PhysicsError> {
            match map.get(key) {
                Some(TomlValue::Str(s)) => Ok(s.clone()),
                Some(_) => Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("setting '{key}' must be a quoted string"),
                }),
                None => Err(PhysicsError::MissingSetting {
                    key: key.to_string(),
                }),
            }
        };

        let get_f64_str = |key: &str| -> Result<f64, PhysicsError> {
            let s = get_str(key)?;
            parse_strict_f64(&s, key)
        };

        let s = Self {
            rigid31_box_count: get_usize("rigid31_box_count")?,
            rigid31_step_seconds: get_f64_str("rigid31_step_seconds")?,
            rigid31_settle_steps: get_u64("rigid31_settle_steps")?,
            rigid31_observe_steps: get_u64("rigid31_observe_steps")?,
            rigid31_max_penetration_edges: get_f64_str("rigid31_max_penetration_edges")?,
            rigid31_max_centre_drift_edges: get_f64_str("rigid31_max_centre_drift_edges")?,
            rigid31_max_linear_speed: get_f64_str("rigid31_max_linear_speed")?,
            rigid31_max_angular_speed: get_f64_str("rigid31_max_angular_speed")?,
            rigid31_numeric_relative_tolerance: get_f64_str("rigid31_numeric_relative_tolerance")?,
            rigid31_numeric_absolute_tolerance: get_f64_str("rigid31_numeric_absolute_tolerance")?,
            rigid31_fixture_dir: get_str("rigid31_fixture_dir")?,
            rigid31_artifact_subdir: get_str("rigid31_artifact_subdir")?,
            rigid31_max_root_search_levels: get_usize("rigid31_max_root_search_levels")?,
            rigid31_max_bodies: get_usize("rigid31_max_bodies")?,
            rigid31_max_pairs: get_usize("rigid31_max_pairs")?,
            rigid31_max_joints: get_usize("rigid31_max_joints")?,
            rigid31_max_steps: get_u64("rigid31_max_steps")?,
            rigid31_max_input_bytes: get_usize("rigid31_max_input_bytes")?,
            rigid31_max_output_bytes: get_u64("rigid31_max_output_bytes")?,
            rigid31_max_gjk_iterations: get_usize("rigid31_max_gjk_iterations")?,
            rigid31_max_epa_iterations: get_usize("rigid31_max_epa_iterations")?,
            rigid31_max_epa_faces: get_usize("rigid31_max_epa_faces")?,
            rigid31_solver_velocity_iterations: get_usize("rigid31_solver_velocity_iterations")?,
            rigid31_solver_position_iterations: get_usize("rigid31_solver_position_iterations")?,
            rigid31_probe_timeout_seconds: get_u64("rigid31_probe_timeout_seconds")?,
            rigid31_mass_min: get_f64_str("rigid31_mass_min")?,
            rigid31_mass_max: get_f64_str("rigid31_mass_max")?,
            rigid31_inertia_min: get_f64_str("rigid31_inertia_min")?,
            rigid31_inertia_max: get_f64_str("rigid31_inertia_max")?,
            rigid31_extent_min: get_f64_str("rigid31_extent_min")?,
            rigid31_extent_max: get_f64_str("rigid31_extent_max")?,
            rigid31_coord_abs_max: get_f64_str("rigid31_coord_abs_max")?,
            rigid31_vel_abs_max: get_f64_str("rigid31_vel_abs_max")?,
            rigid31_ang_vel_abs_max: get_f64_str("rigid31_ang_vel_abs_max")?,
            rigid31_dt_min: get_f64_str("rigid31_dt_min")?,
            rigid31_dt_max: get_f64_str("rigid31_dt_max")?,
            rigid31_gravity_abs_max: get_f64_str("rigid31_gravity_abs_max")?,
            rigid31_restitution_min: get_f64_str("rigid31_restitution_min")?,
            rigid31_restitution_max: get_f64_str("rigid31_restitution_max")?,
            rigid31_friction_min: get_f64_str("rigid31_friction_min")?,
            rigid31_friction_max: get_f64_str("rigid31_friction_max")?,
        };

        s.validate_self()?;
        Ok(s)
    }

    fn validate_self(&self) -> Result<(), PhysicsError> {
        validate_relative_path(&self.rigid31_fixture_dir)?;
        validate_relative_path(&self.rigid31_artifact_subdir)?;

        if self.rigid31_box_count > self.rigid31_max_bodies {
            return Err(PhysicsError::OutOfBand {
                field: "rigid31_box_count".to_string(),
                detail: "exceeds rigid31_max_bodies".to_string(),
            });
        }
        let total_steps = self
            .rigid31_settle_steps
            .checked_add(self.rigid31_observe_steps)
            .ok_or_else(|| PhysicsError::OutOfBand {
                field: "rigid31_observe_steps".to_string(),
                detail: "step count overflow".to_string(),
            })?;
        if total_steps > self.rigid31_max_steps {
            return Err(PhysicsError::OutOfBand {
                field: "rigid31_max_steps".to_string(),
                detail: "settle + observe steps exceed max_steps".to_string(),
            });
        }
        if self.rigid31_max_epa_faces < 4 {
            return Err(PhysicsError::OutOfBand {
                field: "rigid31_max_epa_faces".to_string(),
                detail: "must be >= 4 for a minimal tetrahedron".to_string(),
            });
        }

        let check_pos_band = |min_v: f64, max_v: f64, name: &str| -> Result<(), PhysicsError> {
            if min_v <= 0.0 || min_v > max_v {
                return Err(PhysicsError::OutOfBand {
                    field: name.to_string(),
                    detail: format!("invalid positive band [{min_v:e}, {max_v:e}]"),
                });
            }
            Ok(())
        };

        check_pos_band(self.rigid31_mass_min, self.rigid31_mass_max, "mass")?;
        check_pos_band(self.rigid31_inertia_min, self.rigid31_inertia_max, "inertia")?;
        check_pos_band(self.rigid31_extent_min, self.rigid31_extent_max, "extent")?;
        check_pos_band(self.rigid31_dt_min, self.rigid31_dt_max, "dt")?;

        if !(self.rigid31_dt_min..=self.rigid31_dt_max).contains(&self.rigid31_step_seconds) {
            return Err(PhysicsError::OutOfBand {
                field: "rigid31_step_seconds".to_string(),
                detail: format!(
                    "step_seconds {} outside [{}, {}]",
                    self.rigid31_step_seconds, self.rigid31_dt_min, self.rigid31_dt_max
                ),
            });
        }

        if self.rigid31_coord_abs_max <= 0.0
            || self.rigid31_vel_abs_max <= 0.0
            || self.rigid31_ang_vel_abs_max <= 0.0
            || self.rigid31_gravity_abs_max <= 0.0
            || self.rigid31_max_penetration_edges <= 0.0
            || self.rigid31_max_centre_drift_edges <= 0.0
            || self.rigid31_max_linear_speed <= 0.0
            || self.rigid31_max_angular_speed <= 0.0
            || self.rigid31_numeric_relative_tolerance <= 0.0
            || self.rigid31_numeric_absolute_tolerance <= 0.0
        {
            return Err(PhysicsError::OutOfBand {
                field: "limits".to_string(),
                detail: "all positive tolerances and upper bounds must be > 0".to_string(),
            });
        }

        if self.rigid31_restitution_min < 0.0
            || self.rigid31_restitution_min > self.rigid31_restitution_max
            || self.rigid31_restitution_max > 1.0
        {
            return Err(PhysicsError::OutOfBand {
                field: "restitution".to_string(),
                detail: "restitution band must lie inside [0, 1]".to_string(),
            });
        }

        if self.rigid31_friction_min < 0.0 || self.rigid31_friction_min > self.rigid31_friction_max
        {
            return Err(PhysicsError::OutOfBand {
                field: "friction".to_string(),
                detail: "friction band must satisfy 0 <= min <= max".to_string(),
            });
        }

        Ok(())
    }

    pub fn validate_mass(&self, mass: f64) -> Result<f64, PhysicsError> {
        let m = validate_non_subnormal_f64(mass, "mass")?;
        if !(self.rigid31_mass_min..=self.rigid31_mass_max).contains(&m) {
            return Err(PhysicsError::OutOfBand {
                field: "mass".to_string(),
                detail: format!(
                    "mass {m:e} outside [{:e}, {:e}]",
                    self.rigid31_mass_min, self.rigid31_mass_max
                ),
            });
        }
        Ok(m)
    }

    pub fn validate_inertia_vec(&self, inertia: Vec3) -> Result<Vec3, PhysicsError> {
        let ix = validate_non_subnormal_f64(inertia.x, "inertia.x")?;
        let iy = validate_non_subnormal_f64(inertia.y, "inertia.y")?;
        let iz = validate_non_subnormal_f64(inertia.z, "inertia.z")?;
        for (name, val) in [("inertia.x", ix), ("inertia.y", iy), ("inertia.z", iz)] {
            if !(self.rigid31_inertia_min..=self.rigid31_inertia_max).contains(&val) {
                return Err(PhysicsError::OutOfBand {
                    field: name.to_string(),
                    detail: format!(
                        "{val:e} outside [{:e}, {:e}]",
                        self.rigid31_inertia_min, self.rigid31_inertia_max
                    ),
                });
            }
        }
        Ok(Vec3::new(ix, iy, iz))
    }

    pub fn validate_extent(&self, extent: f64, field: &str) -> Result<f64, PhysicsError> {
        let e = validate_non_subnormal_f64(extent, field)?;
        if !(self.rigid31_extent_min..=self.rigid31_extent_max).contains(&e) {
            return Err(PhysicsError::OutOfBand {
                field: field.to_string(),
                detail: format!(
                    "{e:e} outside [{:e}, {:e}]",
                    self.rigid31_extent_min, self.rigid31_extent_max
                ),
            });
        }
        Ok(e)
    }

    pub fn validate_coord_vec(&self, pos: Vec3, field: &str) -> Result<Vec3, PhysicsError> {
        let x = validate_finite_f64(pos.x, field)?;
        let y = validate_finite_f64(pos.y, field)?;
        let z = validate_finite_f64(pos.z, field)?;
        let limit = self.rigid31_coord_abs_max;
        if x.abs() > limit || y.abs() > limit || z.abs() > limit {
            return Err(PhysicsError::OutOfBand {
                field: field.to_string(),
                detail: format!("coordinate ({x:e}, {y:e}, {z:e}) exceeds |{limit:e}|"),
            });
        }
        Ok(Vec3::new(x, y, z))
    }

    pub fn validate_vel_vec(&self, vel: Vec3, field: &str) -> Result<Vec3, PhysicsError> {
        let x = validate_finite_f64(vel.x, field)?;
        let y = validate_finite_f64(vel.y, field)?;
        let z = validate_finite_f64(vel.z, field)?;
        let limit = self.rigid31_vel_abs_max;
        if x.abs() > limit || y.abs() > limit || z.abs() > limit {
            return Err(PhysicsError::OutOfBand {
                field: field.to_string(),
                detail: format!("velocity ({x:e}, {y:e}, {z:e}) exceeds |{limit:e}|"),
            });
        }
        Ok(Vec3::new(x, y, z))
    }

    pub fn validate_ang_vel_vec(&self, vel: Vec3, field: &str) -> Result<Vec3, PhysicsError> {
        let x = validate_finite_f64(vel.x, field)?;
        let y = validate_finite_f64(vel.y, field)?;
        let z = validate_finite_f64(vel.z, field)?;
        let limit = self.rigid31_ang_vel_abs_max;
        if x.abs() > limit || y.abs() > limit || z.abs() > limit {
            return Err(PhysicsError::OutOfBand {
                field: field.to_string(),
                detail: format!("angular velocity ({x:e}, {y:e}, {z:e}) exceeds |{limit:e}|"),
            });
        }
        Ok(Vec3::new(x, y, z))
    }

    pub fn validate_gravity_vec(&self, g: Vec3) -> Result<Vec3, PhysicsError> {
        let x = validate_finite_f64(g.x, "gravity.x")?;
        let y = validate_finite_f64(g.y, "gravity.y")?;
        let z = validate_finite_f64(g.z, "gravity.z")?;
        let limit = self.rigid31_gravity_abs_max;
        if x.abs() > limit || y.abs() > limit || z.abs() > limit {
            return Err(PhysicsError::OutOfBand {
                field: "gravity".to_string(),
                detail: format!("gravity ({x:e}, {y:e}, {z:e}) exceeds |{limit:e}|"),
            });
        }
        Ok(Vec3::new(x, y, z))
    }

    pub fn validate_restitution(&self, r: f64) -> Result<f64, PhysicsError> {
        let v = validate_finite_f64(r, "restitution")?;
        if !(self.rigid31_restitution_min..=self.rigid31_restitution_max).contains(&v) {
            return Err(PhysicsError::OutOfBand {
                field: "restitution".to_string(),
                detail: format!(
                    "restitution {v} outside [{}, {}]",
                    self.rigid31_restitution_min, self.rigid31_restitution_max
                ),
            });
        }
        Ok(v)
    }

    pub fn validate_friction(&self, f: f64) -> Result<f64, PhysicsError> {
        let v = validate_finite_f64(f, "friction")?;
        if !(self.rigid31_friction_min..=self.rigid31_friction_max).contains(&v) {
            return Err(PhysicsError::OutOfBand {
                field: "friction".to_string(),
                detail: format!(
                    "friction {v} outside [{}, {}]",
                    self.rigid31_friction_min, self.rigid31_friction_max
                ),
            });
        }
        Ok(v)
    }

    pub fn validate_dt(&self, dt: f64) -> Result<f64, PhysicsError> {
        let v = validate_non_subnormal_f64(dt, "dt")?;
        if !(self.rigid31_dt_min..=self.rigid31_dt_max).contains(&v) {
            return Err(PhysicsError::OutOfBand {
                field: "dt".to_string(),
                detail: format!(
                    "dt {v:e} outside [{:e}, {:e}]",
                    self.rigid31_dt_min, self.rigid31_dt_max
                ),
            });
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_toml_rejects_non_lf_and_duplicates() {
        assert!(matches!(
            parse_strict_toml("a = 1\r\nb = 2\n"),
            Err(PhysicsError::MalformedSyntax { .. })
        ));
        assert!(matches!(
            parse_strict_toml("a = 1\u{2028}b = 2\n"),
            Err(PhysicsError::MalformedSyntax { .. })
        ));
        assert!(matches!(
            parse_strict_toml("a = 1\na = 2\n"),
            Err(PhysicsError::DuplicateKey { .. })
        ));
        assert!(matches!(
            parse_strict_toml("a = ++1\n"),
            Err(PhysicsError::MalformedSyntax { .. })
        ));
    }

    #[test]
    fn strict_f64_rejects_underflow_to_zero() {
        assert!(matches!(
            parse_strict_f64("1e-400", "underflow"),
            Err(PhysicsError::OutOfBand { .. })
        ));
        assert!(matches!(
            parse_strict_f64("-0.001e-350", "underflow"),
            Err(PhysicsError::OutOfBand { .. })
        ));
        assert_eq!(parse_strict_f64("0.0", "zero").unwrap(), 0.0);
        assert_eq!(parse_strict_f64("0.0e-400", "zero").unwrap(), 0.0);
    }

    #[test]
    fn validate_relative_path_rejects_hostile_forms() {
        for bad in [
            "",
            "/abs",
            "C:drive",
            "a\\b",
            "\\\\server\\share",
            "../up",
            "a/../b",
            "a//b",
            "./a",
        ] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
        assert!(validate_relative_path("tests/fixtures").is_ok());
    }
}
