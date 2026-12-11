use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::harness::FluidsError;

pub const INITIAL_MAX_CONFIG_BYTES: usize = 65536;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_cells",
    "max_particles",
    "max_frames",
    "max_output_bytes",
    "max_iterations",
    "max_workers",
    "max_substeps",
    "max_config_bytes",
    "max_frame_bytes",
    "max_root_search_levels",
    "fixture_dir",
    "artifact_subdir",
    "coarse_resolution",
    "fine_resolution",
    "sample_times",
    "seed",
    "front_rel_tol",
    "height_l1_tol",
    "mass_rel_tol",
    "divergence_tol",
    "residual_tol",
    "advection_tol",
    "image_tol",
    "spacing_min",
    "spacing_max",
    "dt_min",
    "dt_max",
    "density_min",
    "density_max",
    "velocity_abs_max",
    "temperature_max",
    "fuel_max",
];

#[derive(Debug, Clone, PartialEq)]
pub struct FluidsConfig {
    pub max_cells: usize,
    pub max_particles: usize,
    pub max_frames: usize,
    pub max_output_bytes: u64,
    pub max_iterations: usize,
    pub max_workers: usize,
    pub max_substeps: usize,
    pub max_config_bytes: usize,
    pub max_frame_bytes: usize,
    pub max_root_search_levels: usize,
    pub fixture_dir: String,
    pub artifact_subdir: String,
    pub coarse_resolution: usize,
    pub fine_resolution: usize,
    pub sample_times: Vec<f64>,
    pub seed: u64,
    pub front_rel_tol: f64,
    pub height_l1_tol: f64,
    pub mass_rel_tol: f64,
    pub divergence_tol: f64,
    pub residual_tol: f64,
    pub advection_tol: f64,
    pub image_tol: f64,
    pub spacing_min: f64,
    pub spacing_max: f64,
    pub dt_min: f64,
    pub dt_max: f64,
    pub density_min: f64,
    pub density_max: f64,
    pub velocity_abs_max: f64,
    pub temperature_max: f64,
    pub fuel_max: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationRootConfig {
    pub root: String,
    pub scratch_dir: String,
    pub projects_dir: String,
    pub worktrees_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRoot {
    pub root_dir: PathBuf,
    pub scratch_dir: PathBuf,
    pub projects_dir: String,
    pub worktrees_dir: String,
}

impl FluidsConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, FluidsError> {
        let meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| FluidsError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, FluidsError> {
        let text = read_bounded_utf8(path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, FluidsError> {
        if input.is_empty() {
            return Err(FluidsError::invalid_settings("empty configuration"));
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(FluidsError::resource_limit(format!(
                "configuration {} bytes exceeds limit {INITIAL_MAX_CONFIG_BYTES}",
                input.len()
            )));
        }
        reject_non_lf_line_breaks(input)?;

        let mut kv: BTreeMap<String, String> = BTreeMap::new();
        for (idx, raw_line) in input.split('\n').enumerate() {
            let line_num = idx + 1;
            let stripped = split_comment_outside_quotes(raw_line, line_num)?;
            let trimmed = trim_ascii_ws(stripped);
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: TOML tables are unsupported"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: expected `key = value`"
                )));
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: unknown key `{key}`"
                )));
            }
            if kv.contains_key(key) {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: duplicate key `{key}`"
                )));
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: missing value for `{key}`"
                )));
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(FluidsError::invalid_settings(format!(
                    "line {line_num}: unsupported TOML value construct for `{key}`"
                )));
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(FluidsError::invalid_settings(format!(
                    "missing required setting `{required}`"
                )));
            }
        }

        let max_cells = parse_positive_usize(get_unquoted(&kv, "max_cells")?, "max_cells")?;
        let max_particles =
            parse_positive_usize(get_unquoted(&kv, "max_particles")?, "max_particles")?;
        let max_frames = parse_positive_usize(get_unquoted(&kv, "max_frames")?, "max_frames")?;
        let max_output_bytes =
            parse_positive_u64(get_unquoted(&kv, "max_output_bytes")?, "max_output_bytes")?;
        let max_iterations =
            parse_positive_usize(get_unquoted(&kv, "max_iterations")?, "max_iterations")?;
        let max_workers = parse_positive_usize(get_unquoted(&kv, "max_workers")?, "max_workers")?;
        let max_substeps =
            parse_positive_usize(get_unquoted(&kv, "max_substeps")?, "max_substeps")?;
        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        let max_frame_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_frame_bytes")?, "max_frame_bytes")?;
        let max_root_search_levels = parse_positive_usize(
            get_unquoted(&kv, "max_root_search_levels")?,
            "max_root_search_levels",
        )?;

        if max_workers > 64 {
            return Err(FluidsError::out_of_band(
                "max_workers",
                format!("max_workers={max_workers} exceeds hard ceiling 64"),
            ));
        }
        if input.len() > max_config_bytes {
            return Err(FluidsError::resource_limit(format!(
                "configuration {} bytes exceeds max_config_bytes={max_config_bytes}",
                input.len()
            )));
        }

        let fixture_dir = parse_quoted_str(kv.get("fixture_dir").unwrap(), "fixture_dir")?;
        let _ = validate_relative_path(&fixture_dir)?;
        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let _ = validate_relative_path(&artifact_subdir)?;

        let coarse_resolution = parse_positive_usize(
            get_unquoted(&kv, "coarse_resolution")?,
            "coarse_resolution",
        )?;
        let fine_resolution =
            parse_positive_usize(get_unquoted(&kv, "fine_resolution")?, "fine_resolution")?;
        if fine_resolution < coarse_resolution {
            return Err(FluidsError::out_of_band(
                "fine_resolution",
                format!("fine_resolution={fine_resolution} < coarse_resolution={coarse_resolution}"),
            ));
        }
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let sample_times_str = parse_quoted_str(kv.get("sample_times").unwrap(), "sample_times")?;
        let sample_times = parse_sample_times(&sample_times_str)?;

        let front_rel_tol = parse_quoted_tol(&kv, "front_rel_tol")?;
        let height_l1_tol = parse_quoted_tol(&kv, "height_l1_tol")?;
        let mass_rel_tol = parse_quoted_tol(&kv, "mass_rel_tol")?;
        let divergence_tol = parse_quoted_tol(&kv, "divergence_tol")?;
        let residual_tol = parse_quoted_tol(&kv, "residual_tol")?;
        let advection_tol = parse_quoted_tol(&kv, "advection_tol")?;
        let image_tol = parse_quoted_tol(&kv, "image_tol")?;

        let spacing_min = parse_quoted_pos_f64(&kv, "spacing_min")?;
        let spacing_max = parse_quoted_pos_f64(&kv, "spacing_max")?;
        if spacing_min > spacing_max {
            return Err(FluidsError::out_of_band(
                "spacing_min",
                "spacing_min > spacing_max",
            ));
        }
        let dt_min = parse_quoted_pos_f64(&kv, "dt_min")?;
        let dt_max = parse_quoted_pos_f64(&kv, "dt_max")?;
        if dt_min > dt_max {
            return Err(FluidsError::out_of_band("dt_min", "dt_min > dt_max"));
        }
        let density_min = parse_quoted_pos_f64(&kv, "density_min")?;
        let density_max = parse_quoted_pos_f64(&kv, "density_max")?;
        if density_min > density_max {
            return Err(FluidsError::out_of_band(
                "density_min",
                "density_min > density_max",
            ));
        }
        let velocity_abs_max = parse_quoted_pos_f64(&kv, "velocity_abs_max")?;
        let temperature_max = parse_quoted_pos_f64(&kv, "temperature_max")?;
        let fuel_max = parse_quoted_pos_f64(&kv, "fuel_max")?;

        Ok(Self {
            max_cells,
            max_particles,
            max_frames,
            max_output_bytes,
            max_iterations,
            max_workers,
            max_substeps,
            max_config_bytes,
            max_frame_bytes,
            max_root_search_levels,
            fixture_dir,
            artifact_subdir,
            coarse_resolution,
            fine_resolution,
            sample_times,
            seed,
            front_rel_tol,
            height_l1_tol,
            mass_rel_tol,
            divergence_tol,
            residual_tol,
            advection_tol,
            image_tol,
            spacing_min,
            spacing_max,
            dt_min,
            dt_max,
            density_min,
            density_max,
            velocity_abs_max,
            temperature_max,
            fuel_max,
        })
    }

    pub fn validate_grid_dims(&self, nx: usize, ny: usize, nz: usize) -> Result<usize, FluidsError> {
        if nx == 0 || ny == 0 || nz == 0 {
            return Err(FluidsError::out_of_band(
                "grid_dims",
                format!("grid dimensions ({nx}, {ny}, {nz}) must be positive"),
            ));
        }
        let total = nx
            .checked_mul(ny)
            .and_then(|xy| xy.checked_mul(nz))
            .ok_or_else(|| {
                FluidsError::resource_limit(format!(
                    "grid dimension product ({nx} * {ny} * {nz}) overflows usize"
                ))
            })?;
        if total > self.max_cells {
            return Err(FluidsError::resource_limit(format!(
                "cell count {total} ({nx}x{ny}x{nz}) exceeds max_cells={}",
                self.max_cells
            )));
        }
        Ok(total)
    }

    pub fn validate_particle_count(&self, count: usize) -> Result<(), FluidsError> {
        if count > self.max_particles {
            return Err(FluidsError::resource_limit(format!(
                "particle count {count} exceeds max_particles={}",
                self.max_particles
            )));
        }
        Ok(())
    }

    pub fn validate_spacing(&self, spacing: f64) -> Result<(), FluidsError> {
        validate_physical_f64("spacing", spacing, self.spacing_min, self.spacing_max)
    }

    pub fn validate_dt(&self, dt: f64) -> Result<(), FluidsError> {
        validate_physical_f64("dt", dt, self.dt_min, self.dt_max)
    }

    pub fn validate_density(&self, density: f64) -> Result<(), FluidsError> {
        validate_physical_f64("density", density, self.density_min, self.density_max)
    }

    pub fn validate_temperature(&self, temp: f64, min_temp: f64) -> Result<(), FluidsError> {
        validate_physical_f64("temperature", temp, min_temp, self.temperature_max)
    }

    pub fn validate_fuel(&self, fuel: f64) -> Result<(), FluidsError> {
        validate_physical_f64("fuel", fuel, 0.0, self.fuel_max)
    }

    pub fn resolve_fixture_dir(&self, crate_dir: &Path) -> Result<PathBuf, FluidsError> {
        let rel = validate_relative_path(&self.fixture_dir)?;
        let dir = crate_dir.join(rel);
        let meta = fs::symlink_metadata(&dir)
            .map_err(|err| FluidsError::io(dir.display().to_string(), err))?;
        check_no_reparse_point(&dir, &meta)?;
        let canon_crate = fs::canonicalize(crate_dir)
            .map_err(|err| FluidsError::io(crate_dir.display().to_string(), err))?;
        let canon_dir = fs::canonicalize(&dir)
            .map_err(|err| FluidsError::io(dir.display().to_string(), err))?;
        if !canon_dir.starts_with(&canon_crate) {
            return Err(FluidsError::unsafe_path(
                dir.display().to_string(),
                "fixture_dir escapes crate_dir",
            ));
        }
        Ok(dir)
    }
}

pub fn validate_physical_f64(
    field: &str,
    val: f64,
    min_val: f64,
    max_val: f64,
) -> Result<(), FluidsError> {
    if !val.is_finite() {
        return Err(FluidsError::non_finite(format!(
            "{field} must be finite ({val})"
        )));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(FluidsError::out_of_band(
            field,
            format!("subnormal {field} ({val}) rejected"),
        ));
    }
    if val < min_val || val > max_val {
        return Err(FluidsError::out_of_band(
            field,
            format!("{field}={val} outside [{min_val}, {max_val}]"),
        ));
    }
    Ok(())
}

pub fn reject_non_lf_line_breaks(input: &str) -> Result<(), FluidsError> {
    for (byte_idx, ch) in input.char_indices() {
        if matches!(
            ch,
            '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(FluidsError::invalid_settings(format!(
                "disallowed non-LF line break U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    Ok(())
}

pub fn split_comment_outside_quotes(line: &str, line_num: usize) -> Result<&str, FluidsError> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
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
    if in_quotes || escaped {
        return Err(FluidsError::invalid_settings(format!(
            "line {line_num}: unterminated string literal"
        )));
    }
    Ok(line)
}

pub fn parse_strict_f64(s: &str, field: &str) -> Result<f64, FluidsError> {
    if s.is_empty() {
        return Err(FluidsError::invalid_settings(format!(
            "empty float literal for `{field}`"
        )));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(FluidsError::non_finite(format!(
            "non-finite numeric literal `{s}` for `{field}`"
        )));
    }
    validate_decimal_grammar(s, field)?;
    let v: f64 = s.parse().map_err(|_| {
        FluidsError::invalid_settings(format!("invalid float `{s}` for `{field}`"))
    })?;
    if !v.is_finite() {
        return Err(FluidsError::non_finite(format!(
            "overflowing float `{s}` for `{field}`"
        )));
    }
    if v == 0.0 {
        let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(FluidsError::out_of_band(
                field,
                format!("underflowing non-zero float `{s}` rejected for `{field}`"),
            ));
        }
        return Ok(0.0);
    }
    if v.abs() < f64::MIN_POSITIVE {
        return Err(FluidsError::out_of_band(
            field,
            format!("subnormal float `{s}` ({v}) rejected for `{field}`"),
        ));
    }
    Ok(v)
}

pub fn parse_strict_usize(s: &str, field: &str) -> Result<usize, FluidsError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FluidsError::invalid_settings(format!(
            "invalid unsigned integer `{s}` for `{field}`"
        )));
    }
    s.parse::<usize>().map_err(|_| {
        FluidsError::out_of_band(field, format!("integer `{s}` out of range for `{field}`"))
    })
}

pub fn parse_strict_u64(s: &str, field: &str) -> Result<u64, FluidsError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FluidsError::invalid_settings(format!(
            "invalid unsigned u64 `{s}` for `{field}`"
        )));
    }
    s.parse::<u64>().map_err(|_| {
        FluidsError::out_of_band(field, format!("integer `{s}` out of range for `{field}`"))
    })
}

fn validate_decimal_grammar(s: &str, field: &str) -> Result<(), FluidsError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if i >= bytes.len() {
        return Err(FluidsError::invalid_settings(format!(
            "invalid sign-only float `{s}` for `{field}`"
        )));
    }
    // Reject multiple signs such as ++, --, +-, -+
    if bytes[i] == b'+' || bytes[i] == b'-' {
        return Err(FluidsError::invalid_settings(format!(
            "invalid double sign in `{s}` for `{field}`"
        )));
    }

    let mut digits_before_dot = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits_before_dot += 1;
        i += 1;
    }
    let mut digits_after_dot = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits_after_dot += 1;
            i += 1;
        }
    }
    if digits_before_dot == 0 && digits_after_dot == 0 {
        return Err(FluidsError::invalid_settings(format!(
            "invalid mantissa `{s}` for `{field}`"
        )));
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp_digits += 1;
            i += 1;
        }
        if exp_digits == 0 {
            return Err(FluidsError::invalid_settings(format!(
                "invalid exponent in `{s}` for `{field}`"
            )));
        }
    }
    if i != bytes.len() {
        return Err(FluidsError::invalid_settings(format!(
            "unexpected trailing character in `{s}` for `{field}`"
        )));
    }
    Ok(())
}

pub fn validate_relative_path(rel: &str) -> Result<&Path, FluidsError> {
    if rel.is_empty() {
        return Err(FluidsError::unsafe_path(rel, "empty relative path"));
    }
    if rel.contains('\0') {
        return Err(FluidsError::unsafe_path(rel, "NUL byte in path"));
    }
    if rel.starts_with('/') {
        return Err(FluidsError::unsafe_path(rel, "leading `/` forbidden"));
    }
    if rel.contains('\\') {
        return Err(FluidsError::unsafe_path(
            rel,
            "backslash `\\` forbidden in relative path",
        ));
    }
    if rel.contains(':') {
        return Err(FluidsError::unsafe_path(
            rel,
            "drive letter / colon forbidden in relative path",
        ));
    }
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(FluidsError::unsafe_path(
                rel,
                "empty path segment (trailing or doubled `/`)",
            ));
        }
        if segment == "." || segment == ".." {
            return Err(FluidsError::unsafe_path(
                rel,
                format!("forbidden `{segment}` path traversal segment"),
            ));
        }
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(FluidsError::unsafe_path(rel, "absolute path forbidden"));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(FluidsError::unsafe_path(
                    rel,
                    "non-normal path component forbidden",
                ));
            }
        }
    }
    Ok(path)
}

#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), FluidsError> {
    if is_reparse_point(meta) {
        return Err(FluidsError::unsafe_path(
            path.display().to_string(),
            "symlink or junction forbidden",
        ));
    }
    Ok(())
}

pub fn open_safe_under_root(root: &Path, rel_str: &str) -> Result<File, FluidsError> {
    let rel = validate_relative_path(rel_str)?;
    let root_meta = fs::symlink_metadata(root)
        .map_err(|err| FluidsError::io(root.display().to_string(), err))?;
    check_no_reparse_point(root, &root_meta)?;
    let canon_root = fs::canonicalize(root)
        .map_err(|err| FluidsError::io(root.display().to_string(), err))?;

    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp.as_os_str());
        let meta = fs::symlink_metadata(&cur)
            .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(&cur, &meta)?;
    }

    let canon_target = fs::canonicalize(&cur)
        .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(FluidsError::unsafe_path(
            cur.display().to_string(),
            "resolved path escapes root",
        ));
    }
    File::open(&cur).map_err(|err| FluidsError::io(cur.display().to_string(), err))
}

pub fn parse_orchestration_root_toml(
    input: &str,
) -> Result<Option<OrchestrationRootConfig>, FluidsError> {
    if input.is_empty() {
        return Err(FluidsError::invalid_settings("empty broadsword.toml"));
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(FluidsError::resource_limit(format!(
            "orchestration broadsword.toml {} bytes exceeds {INITIAL_MAX_CONFIG_BYTES}",
            input.len()
        )));
    }
    for (byte_idx, ch) in input.char_indices() {
        if matches!(ch, '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return Err(FluidsError::invalid_settings(format!(
                "disallowed line separator U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err(FluidsError::invalid_settings(format!(
                "bare CR without LF at byte {idx}"
            )));
        }
    }

    let mut seen_keys = BTreeSet::new();
    let mut root_val: Option<String> = None;
    let mut scratch_val: Option<String> = None;
    let mut projects_val: Option<String> = None;
    let mut worktrees_val: Option<String> = None;

    for (idx, raw_line_cr) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let raw_line = raw_line_cr.strip_suffix('\r').unwrap_or(raw_line_cr);
        let stripped = split_comment_outside_quotes(raw_line, line_num)?;
        let trimmed = trim_ascii_ws(stripped);
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(FluidsError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: expected `key = value`"
            )));
        };
        let key = trim_ascii_ws(raw_key);
        validate_toml_key(key, line_num)?;
        if !seen_keys.insert(key.to_string()) {
            return Err(FluidsError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: duplicate key `{key}`"
            )));
        }
        let val = trim_ascii_ws(raw_val);
        if val.is_empty() {
            return Err(FluidsError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: empty value for `{key}`"
            )));
        }
        match key {
            "root" => root_val = Some(parse_quoted_str(val, "root")?),
            "scratch_dir" => scratch_val = Some(parse_quoted_str(val, "scratch_dir")?),
            "projects_dir" => projects_val = Some(parse_quoted_str(val, "projects_dir")?),
            "worktrees_dir" => worktrees_val = Some(parse_quoted_str(val, "worktrees_dir")?),
            _ => {}
        }
    }

    let present_count = [
        root_val.is_some(),
        scratch_val.is_some(),
        projects_val.is_some(),
        worktrees_val.is_some(),
    ]
    .into_iter()
    .filter(|&b| b)
    .count();

    match present_count {
        0 => Ok(None),
        4 => {
            let root = root_val.unwrap();
            let scratch_dir = scratch_val.unwrap();
            let projects_dir = projects_val.unwrap();
            let worktrees_dir = worktrees_val.unwrap();
            if root != "." {
                let _ = validate_relative_path(&root)?;
            }
            let _ = validate_relative_path(&scratch_dir)?;
            let _ = validate_relative_path(&projects_dir)?;
            let _ = validate_relative_path(&worktrees_dir)?;
            Ok(Some(OrchestrationRootConfig {
                root,
                scratch_dir,
                projects_dir,
                worktrees_dir,
            }))
        }
        _ => Err(FluidsError::invalid_settings(
            "incomplete orchestration broadsword.toml: must provide all of root, scratch_dir, projects_dir, worktrees_dir",
        )),
    }
}

fn resolve_fluids_scratch_fallback() -> PathBuf {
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
    crate_dir: &Path,
    max_levels: usize,
) -> Result<DiscoveredRoot, FluidsError> {
    if max_levels == 0 {
        return Err(FluidsError::out_of_band(
            "max_root_search_levels",
            "must be >= 1",
        ));
    }
    let crate_meta = fs::symlink_metadata(crate_dir)
        .map_err(|err| FluidsError::io(crate_dir.display().to_string(), err))?;
    check_no_reparse_point(crate_dir, &crate_meta)?;
    let canon_crate = fs::canonicalize(crate_dir)
        .map_err(|err| FluidsError::io(crate_dir.display().to_string(), err))?;

    let allow_harness =
        std::env::var("FORGE_ALLOW_HARNESS_CONFIG").as_deref() == Ok("1");
    let candidates = if allow_harness {
        &["forge.toml", "broadsword.toml"][..]
    } else {
        &["forge.toml"][..]
    };

    let mut cur_opt: Option<&Path> = Some(canon_crate.as_path());
    for _level in 0..=max_levels {
        let Some(cur) = cur_opt else {
            return Ok(DiscoveredRoot {
                root_dir: canon_crate.clone(),
                scratch_dir: resolve_fluids_scratch_fallback(),
                projects_dir: String::new(),
                worktrees_dir: String::new(),
            });
        };
        let cur_meta = fs::symlink_metadata(cur)
            .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(cur, &cur_meta)?;

        for fname in candidates {
            let candidate = cur.join(fname);
            match fs::symlink_metadata(&candidate) {
                Ok(meta) => {
                    check_no_reparse_point(&candidate, &meta)?;
                    let text = read_bounded_utf8(&candidate, INITIAL_MAX_CONFIG_BYTES)?;
                    if let Some(orch) = parse_orchestration_root_toml(&text)? {
                        let root_dir = if orch.root == "." {
                            cur.to_path_buf()
                        } else {
                            cur.join(&orch.root)
                        };
                        let root_meta = fs::symlink_metadata(&root_dir)
                            .map_err(|err| FluidsError::io(root_dir.display().to_string(), err))?;
                        check_no_reparse_point(&root_dir, &root_meta)?;
                        let canon_root = fs::canonicalize(&root_dir)
                            .map_err(|err| FluidsError::io(root_dir.display().to_string(), err))?;
                        if !canon_crate.starts_with(&canon_root) {
                            return Err(FluidsError::unsafe_path(
                                crate_dir.display().to_string(),
                                "crate_dir is outside orchestration root",
                            ));
                        }

                        let projects_path = root_dir.join(&orch.projects_dir);
                        let worktrees_path = root_dir.join(&orch.worktrees_dir);
                        let in_projects = is_strictly_contained_dir(
                            &canon_crate,
                            &projects_path,
                            &canon_root,
                        )?;
                        let in_worktrees = is_strictly_contained_dir(
                            &canon_crate,
                            &worktrees_path,
                            &canon_root,
                        )?;
                        if !in_projects && !in_worktrees {
                            return Err(FluidsError::unsafe_path(
                                crate_dir.display().to_string(),
                                format!(
                                    "crate_dir is not contained under `{}` or `{}`",
                                    orch.projects_dir, orch.worktrees_dir
                                ),
                            ));
                        }

                        let scratch_path = root_dir.join(&orch.scratch_dir);
                        if let Ok(scratch_meta) = fs::symlink_metadata(&scratch_path) {
                            check_no_reparse_point(&scratch_path, &scratch_meta)?;
                            let canon_scratch = fs::canonicalize(&scratch_path).map_err(|err| {
                                FluidsError::io(scratch_path.display().to_string(), err)
                            })?;
                            if !canon_scratch.starts_with(&canon_root) {
                                return Err(FluidsError::unsafe_path(
                                    scratch_path.display().to_string(),
                                    "scratch_dir escapes root",
                                ));
                            }
                        }

                        return Ok(DiscoveredRoot {
                            root_dir,
                            scratch_dir: scratch_path,
                            projects_dir: orch.projects_dir,
                            worktrees_dir: orch.worktrees_dir,
                        });
                    } else if *fname == "forge.toml" {
                        return Ok(DiscoveredRoot {
                            root_dir: cur.to_path_buf(),
                            scratch_dir: resolve_fluids_scratch_fallback(),
                            projects_dir: String::new(),
                            worktrees_dir: String::new(),
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(FluidsError::io(candidate.display().to_string(), e)),
            }
        }
        cur_opt = cur.parent();
    }

    Err(FluidsError::invalid_settings(format!(
        "no workspace forge.toml found within {max_levels} levels of `{}`",
        crate_dir.display()
    )))
}

fn is_strictly_contained_dir(
    canon_crate: &Path,
    container: &Path,
    canon_root: &Path,
) -> Result<bool, FluidsError> {
    match fs::symlink_metadata(container) {
        Ok(meta) => {
            check_no_reparse_point(container, &meta)?;
            if !meta.is_dir() {
                return Ok(false);
            }
            let canon_container = fs::canonicalize(container)
                .map_err(|err| FluidsError::io(container.display().to_string(), err))?;
            if !canon_container.starts_with(canon_root) {
                return Err(FluidsError::unsafe_path(
                    container.display().to_string(),
                    "container escapes root",
                ));
            }
            Ok(canon_crate.starts_with(&canon_container) && canon_crate != canon_container)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(FluidsError::io(container.display().to_string(), e)),
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, FluidsError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(FluidsError::resource_limit(format!(
            "`{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| FluidsError::invalid_settings(format!("`{}` is not valid UTF-8", path.display())))
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), FluidsError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(FluidsError::invalid_settings(format!(
            "line {line_num}: invalid TOML key `{key}`"
        )));
    }
    Ok(())
}

fn get_unquoted<'a>(kv: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, FluidsError> {
    let raw = kv
        .get(key)
        .ok_or_else(|| FluidsError::invalid_settings(format!("missing `{key}`")))?;
    if raw.starts_with('"') {
        return Err(FluidsError::invalid_settings(format!(
            "`{key}` must be an unquoted integer, got `{raw}`"
        )));
    }
    Ok(raw.as_str())
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, FluidsError> {
    let v = parse_strict_usize(raw, field)?;
    if v == 0 {
        return Err(FluidsError::out_of_band(field, format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, FluidsError> {
    let v = parse_strict_u64(raw, field)?;
    if v == 0 {
        return Err(FluidsError::out_of_band(field, format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, FluidsError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(FluidsError::invalid_settings(format!(
            "`{field}` must be a double-quoted string, got `{raw}`"
        )));
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    return Err(FluidsError::invalid_settings(format!(
                        "unsupported escape `\\{other}` in `{field}`"
                    )));
                }
                None => {
                    return Err(FluidsError::invalid_settings(format!(
                        "trailing backslash in `{field}`"
                    )));
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(FluidsError::invalid_settings(format!(
                "invalid character in `{field}` string"
            )));
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_quoted_pos_f64(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, FluidsError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    if v <= 0.0 {
        return Err(FluidsError::out_of_band(key, format!("{key}={v} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, FluidsError> {
    let v = parse_quoted_pos_f64(kv, key)?;
    if v > 1.0 {
        return Err(FluidsError::out_of_band(
            key,
            format!("tolerance {key}={v} must be <= 1.0"),
        ));
    }
    Ok(v)
}

fn parse_sample_times(s: &str) -> Result<Vec<f64>, FluidsError> {
    if s.is_empty() {
        return Err(FluidsError::invalid_settings("sample_times cannot be empty"));
    }
    let mut out = Vec::new();
    let mut prev = 0.0;
    for part in s.split(',') {
        let t = parse_strict_f64(part.trim(), "sample_times")?;
        if t <= 0.0 {
            return Err(FluidsError::out_of_band(
                "sample_times",
                format!("sample time {t} must be > 0"),
            ));
        }
        if t <= prev {
            return Err(FluidsError::out_of_band(
                "sample_times",
                "sample_times must be strictly increasing",
            ));
        }
        prev = t;
        out.push(t);
    }
    Ok(out)
}
