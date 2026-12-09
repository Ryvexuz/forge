use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use foundation::native::{NativeError, NativeLib, NativeLocator, parse_flat_toml};

use crate::error::CadError;

pub const INITIAL_MAX_CONFIG_BYTES: usize = 65536;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_config_bytes",
    "max_input_bytes",
    "max_output_bytes",
    "max_entities",
    "max_faces",
    "max_edges",
    "max_vertices",
    "max_nurbs_degree",
    "max_nurbs_poles",
    "max_root_search_levels",
    "fixture_dir",
    "artifact_subdir",
    "approved_schema",
    "canonical_unit",
    "primary_box_a_mm",
    "primary_box_b_mm",
    "primary_box_l_mm",
    "primary_fillet_radius_mm",
    "seed",
    "coord_abs_max_mm",
    "length_min_mm",
    "length_max_mm",
    "radius_min_mm",
    "radius_max_mm",
    "weight_min",
    "weight_max",
    "length_tol_mm",
    "normal_tol",
    "volume_abs_tol_mm3",
    "volume_rel_tol",
    "area_abs_tol_mm2",
    "area_rel_tol",
];

#[derive(Debug, Clone, PartialEq)]
pub struct BrepLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_entities: usize,
    pub max_faces: usize,
    pub max_edges: usize,
    pub max_vertices: usize,
    pub max_nurbs_degree: usize,
    pub max_nurbs_poles: usize,
    pub coord_abs_max_mm: f64,
    pub length_min_mm: f64,
    pub length_max_mm: f64,
    pub radius_min_mm: f64,
    pub radius_max_mm: f64,
    pub weight_min: f64,
    pub weight_max: f64,
    pub length_tol_mm: f64,
    pub normal_tol: f64,
    pub volume_abs_tol_mm3: f64,
    pub volume_rel_tol: f64,
    pub area_abs_tol_mm2: f64,
    pub area_rel_tol: f64,
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrepConfig {
    pub max_config_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_entities: usize,
    pub max_faces: usize,
    pub max_edges: usize,
    pub max_vertices: usize,
    pub max_nurbs_degree: usize,
    pub max_nurbs_poles: usize,
    pub max_root_search_levels: usize,
    pub fixture_dir: String,
    pub artifact_subdir: String,
    pub approved_schema: String,
    pub canonical_unit: String,
    pub primary_box_a_mm: f64,
    pub primary_box_b_mm: f64,
    pub primary_box_l_mm: f64,
    pub primary_fillet_radius_mm: f64,
    pub seed: u64,
    pub coord_abs_max_mm: f64,
    pub length_min_mm: f64,
    pub length_max_mm: f64,
    pub radius_min_mm: f64,
    pub radius_max_mm: f64,
    pub weight_min: f64,
    pub weight_max: f64,
    pub length_tol_mm: f64,
    pub normal_tol: f64,
    pub volume_abs_tol_mm3: f64,
    pub volume_rel_tol: f64,
    pub area_abs_tol_mm2: f64,
    pub area_rel_tol: f64,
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

impl BrepConfig {
    pub fn from_limits(limits: BrepLimits) -> Result<Self, CadError> {
        let cfg = Self {
            max_config_bytes: INITIAL_MAX_CONFIG_BYTES,
            max_input_bytes: limits.max_input_bytes,
            max_output_bytes: limits.max_output_bytes,
            max_entities: limits.max_entities,
            max_faces: limits.max_faces,
            max_edges: limits.max_edges,
            max_vertices: limits.max_vertices,
            max_nurbs_degree: limits.max_nurbs_degree,
            max_nurbs_poles: limits.max_nurbs_poles,
            max_root_search_levels: 12,
            fixture_dir: "tests/fixtures".to_string(),
            artifact_subdir: "node310-cad".to_string(),
            approved_schema: "AUTOMOTIVE_DESIGN".to_string(),
            canonical_unit: "mm".to_string(),
            primary_box_a_mm: 20.0,
            primary_box_b_mm: 30.0,
            primary_box_l_mm: 40.0,
            primary_fillet_radius_mm: 2.0,
            seed: limits.seed,
            coord_abs_max_mm: limits.coord_abs_max_mm,
            length_min_mm: limits.length_min_mm,
            length_max_mm: limits.length_max_mm,
            radius_min_mm: limits.radius_min_mm,
            radius_max_mm: limits.radius_max_mm,
            weight_min: limits.weight_min,
            weight_max: limits.weight_max,
            length_tol_mm: limits.length_tol_mm,
            normal_tol: limits.normal_tol,
            volume_abs_tol_mm3: limits.volume_abs_tol_mm3,
            volume_rel_tol: limits.volume_rel_tol,
            area_abs_tol_mm2: limits.area_abs_tol_mm2,
            area_rel_tol: limits.area_rel_tol,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), CadError> {
        if self.max_config_bytes == 0
            || self.max_input_bytes == 0
            || self.max_output_bytes == 0
            || self.max_entities == 0
            || self.max_faces == 0
            || self.max_edges == 0
            || self.max_vertices == 0
            || self.max_nurbs_degree == 0
            || self.max_nurbs_poles == 0
            || self.max_root_search_levels == 0
            || self.seed == 0
        {
            return Err(CadError::out_of_band(
                "limits",
                "all resource limits and seed must be > 0",
            ));
        }
        if self.max_nurbs_poles <= self.max_nurbs_degree {
            return Err(CadError::out_of_band(
                "max_nurbs_poles",
                "max_nurbs_poles must exceed max_nurbs_degree",
            ));
        }
        let _ = validate_relative_path(&self.fixture_dir)?;
        let _ = validate_relative_path(&self.artifact_subdir)?;
        if self.approved_schema.is_empty()
            || !self
                .approved_schema
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(CadError::invalid_settings(format!(
                "invalid approved_schema `{}`",
                self.approved_schema
            )));
        }
        if self.canonical_unit != "mm" {
            return Err(CadError::invalid_settings(format!(
                "canonical_unit must be `mm`, got `{}`",
                self.canonical_unit
            )));
        }

        validate_pos_finite("coord_abs_max_mm", self.coord_abs_max_mm)?;
        validate_pos_finite("length_min_mm", self.length_min_mm)?;
        validate_pos_finite("length_max_mm", self.length_max_mm)?;
        if self.length_min_mm > self.length_max_mm {
            return Err(CadError::out_of_band(
                "length_min_mm",
                "length_min_mm > length_max_mm",
            ));
        }
        if self.length_max_mm > self.coord_abs_max_mm {
            return Err(CadError::out_of_band(
                "length_max_mm",
                "length_max_mm > coord_abs_max_mm",
            ));
        }

        validate_pos_finite("radius_min_mm", self.radius_min_mm)?;
        validate_pos_finite("radius_max_mm", self.radius_max_mm)?;
        if self.radius_min_mm > self.radius_max_mm {
            return Err(CadError::out_of_band(
                "radius_min_mm",
                "radius_min_mm > radius_max_mm",
            ));
        }

        validate_pos_finite("weight_min", self.weight_min)?;
        validate_pos_finite("weight_max", self.weight_max)?;
        if self.weight_min > self.weight_max {
            return Err(CadError::out_of_band(
                "weight_min",
                "weight_min > weight_max",
            ));
        }

        validate_physical_f64("length_tol_mm", self.length_tol_mm, 0.0, 1.0)?;
        if self.length_tol_mm <= 0.0 {
            return Err(CadError::out_of_band(
                "length_tol_mm",
                "length_tol_mm must be > 0",
            ));
        }
        validate_physical_f64("normal_tol", self.normal_tol, 0.0, 1.0)?;
        if self.normal_tol <= 0.0 {
            return Err(CadError::out_of_band("normal_tol", "normal_tol must be > 0"));
        }
        validate_physical_f64("volume_abs_tol_mm3", self.volume_abs_tol_mm3, 0.0, 1.0)?;
        if self.volume_abs_tol_mm3 <= 0.0 {
            return Err(CadError::out_of_band(
                "volume_abs_tol_mm3",
                "volume_abs_tol_mm3 must be > 0",
            ));
        }
        validate_physical_f64("volume_rel_tol", self.volume_rel_tol, 0.0, 1.0)?;
        if self.volume_rel_tol <= 0.0 {
            return Err(CadError::out_of_band(
                "volume_rel_tol",
                "volume_rel_tol must be > 0",
            ));
        }
        validate_physical_f64("area_abs_tol_mm2", self.area_abs_tol_mm2, 0.0, 1.0)?;
        if self.area_abs_tol_mm2 <= 0.0 {
            return Err(CadError::out_of_band(
                "area_abs_tol_mm2",
                "area_abs_tol_mm2 must be > 0",
            ));
        }
        validate_physical_f64("area_rel_tol", self.area_rel_tol, 0.0, 1.0)?;
        if self.area_rel_tol <= 0.0 {
            return Err(CadError::out_of_band(
                "area_rel_tol",
                "area_rel_tol must be > 0",
            ));
        }

        validate_physical_f64(
            "primary_box_a_mm",
            self.primary_box_a_mm,
            self.length_min_mm,
            self.length_max_mm,
        )?;
        validate_physical_f64(
            "primary_box_b_mm",
            self.primary_box_b_mm,
            self.length_min_mm,
            self.length_max_mm,
        )?;
        validate_physical_f64(
            "primary_box_l_mm",
            self.primary_box_l_mm,
            self.length_min_mm,
            self.length_max_mm,
        )?;
        validate_physical_f64(
            "primary_fillet_radius_mm",
            self.primary_fillet_radius_mm,
            self.radius_min_mm,
            self.radius_max_mm,
        )?;

        Ok(())
    }

    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, CadError> {
        let meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| CadError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, CadError> {
        let text = read_bounded_utf8(path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, CadError> {
        if input.is_empty() {
            return Err(CadError::invalid_settings("empty configuration"));
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(CadError::resource_limit(format!(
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
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: TOML tables are unsupported"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: expected `key = value`"
                )));
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: unknown key `{key}`"
                )));
            }
            if kv.contains_key(key) {
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: duplicate key `{key}`"
                )));
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: missing value for `{key}`"
                )));
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(CadError::invalid_settings(format!(
                    "line {line_num}: unsupported TOML value construct for `{key}`"
                )));
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(CadError::invalid_settings(format!(
                    "missing required setting `{required}`"
                )));
            }
        }

        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        if input.len() > max_config_bytes {
            return Err(CadError::resource_limit(format!(
                "configuration {} bytes exceeds max_config_bytes={max_config_bytes}",
                input.len()
            )));
        }
        let max_input_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_input_bytes")?, "max_input_bytes")?;
        let max_output_bytes =
            parse_positive_u64(get_unquoted(&kv, "max_output_bytes")?, "max_output_bytes")?;
        let max_entities =
            parse_positive_usize(get_unquoted(&kv, "max_entities")?, "max_entities")?;
        let max_faces = parse_positive_usize(get_unquoted(&kv, "max_faces")?, "max_faces")?;
        let max_edges = parse_positive_usize(get_unquoted(&kv, "max_edges")?, "max_edges")?;
        let max_vertices =
            parse_positive_usize(get_unquoted(&kv, "max_vertices")?, "max_vertices")?;
        let max_nurbs_degree =
            parse_positive_usize(get_unquoted(&kv, "max_nurbs_degree")?, "max_nurbs_degree")?;
        let max_nurbs_poles =
            parse_positive_usize(get_unquoted(&kv, "max_nurbs_poles")?, "max_nurbs_poles")?;
        let max_root_search_levels = parse_positive_usize(
            get_unquoted(&kv, "max_root_search_levels")?,
            "max_root_search_levels",
        )?;

        let fixture_dir = parse_quoted_str(kv.get("fixture_dir").unwrap(), "fixture_dir")?;
        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let approved_schema =
            parse_quoted_str(kv.get("approved_schema").unwrap(), "approved_schema")?;
        let canonical_unit =
            parse_quoted_str(kv.get("canonical_unit").unwrap(), "canonical_unit")?;

        let primary_box_a_mm = parse_quoted_pos_f64(&kv, "primary_box_a_mm")?;
        let primary_box_b_mm = parse_quoted_pos_f64(&kv, "primary_box_b_mm")?;
        let primary_box_l_mm = parse_quoted_pos_f64(&kv, "primary_box_l_mm")?;
        let primary_fillet_radius_mm = parse_quoted_pos_f64(&kv, "primary_fillet_radius_mm")?;
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let coord_abs_max_mm = parse_quoted_pos_f64(&kv, "coord_abs_max_mm")?;
        let length_min_mm = parse_quoted_pos_f64(&kv, "length_min_mm")?;
        let length_max_mm = parse_quoted_pos_f64(&kv, "length_max_mm")?;
        let radius_min_mm = parse_quoted_pos_f64(&kv, "radius_min_mm")?;
        let radius_max_mm = parse_quoted_pos_f64(&kv, "radius_max_mm")?;
        let weight_min = parse_quoted_pos_f64(&kv, "weight_min")?;
        let weight_max = parse_quoted_pos_f64(&kv, "weight_max")?;

        let length_tol_mm = parse_quoted_tol(&kv, "length_tol_mm")?;
        let normal_tol = parse_quoted_tol(&kv, "normal_tol")?;
        let volume_abs_tol_mm3 = parse_quoted_tol(&kv, "volume_abs_tol_mm3")?;
        let volume_rel_tol = parse_quoted_tol(&kv, "volume_rel_tol")?;
        let area_abs_tol_mm2 = parse_quoted_tol(&kv, "area_abs_tol_mm2")?;
        let area_rel_tol = parse_quoted_tol(&kv, "area_rel_tol")?;

        let cfg = Self {
            max_config_bytes,
            max_input_bytes,
            max_output_bytes,
            max_entities,
            max_faces,
            max_edges,
            max_vertices,
            max_nurbs_degree,
            max_nurbs_poles,
            max_root_search_levels,
            fixture_dir,
            artifact_subdir,
            approved_schema,
            canonical_unit,
            primary_box_a_mm,
            primary_box_b_mm,
            primary_box_l_mm,
            primary_fillet_radius_mm,
            seed,
            coord_abs_max_mm,
            length_min_mm,
            length_max_mm,
            radius_min_mm,
            radius_max_mm,
            weight_min,
            weight_max,
            length_tol_mm,
            normal_tol,
            volume_abs_tol_mm3,
            volume_rel_tol,
            area_abs_tol_mm2,
            area_rel_tol,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn resolve_fixture_dir(&self, crate_dir: &Path) -> Result<PathBuf, CadError> {
        let rel = validate_relative_path(&self.fixture_dir)?;
        let crate_meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| CadError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &crate_meta)?;
        let canon_crate = fs::canonicalize(crate_dir)
            .map_err(|err| CadError::io(crate_dir.display().to_string(), err))?;

        let mut cur = crate_dir.to_path_buf();
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            let meta = fs::symlink_metadata(&cur)
                .map_err(|err| CadError::io(cur.display().to_string(), err))?;
            check_no_reparse_point(&cur, &meta)?;
        }
        let canon_dir = fs::canonicalize(&cur)
            .map_err(|err| CadError::io(cur.display().to_string(), err))?;
        if !canon_dir.starts_with(&canon_crate) {
            return Err(CadError::unsafe_path(
                cur.display().to_string(),
                "fixture_dir escapes crate_dir",
            ));
        }
        Ok(cur)
    }

    pub fn validate_coord(&self, v: f64, context: &str) -> Result<f64, CadError> {
        validate_physical_f64(context, v, -self.coord_abs_max_mm, self.coord_abs_max_mm)?;
        Ok(if v == 0.0 { 0.0 } else { v })
    }

    pub fn validate_length(&self, v: f64, context: &str) -> Result<f64, CadError> {
        validate_physical_f64(context, v, self.length_min_mm, self.length_max_mm)?;
        Ok(v)
    }

    pub fn validate_radius(&self, v: f64, context: &str) -> Result<f64, CadError> {
        validate_physical_f64(context, v, self.radius_min_mm, self.radius_max_mm)?;
        Ok(v)
    }

    pub fn validate_weight(&self, v: f64, context: &str) -> Result<f64, CadError> {
        validate_physical_f64(context, v, self.weight_min, self.weight_max)?;
        Ok(v)
    }
}

fn validate_pos_finite(field: &str, val: f64) -> Result<(), CadError> {
    if !val.is_finite() {
        return Err(CadError::non_finite(format!(
            "{field} must be finite ({val})"
        )));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(CadError::out_of_band(
            field,
            format!("subnormal {field} ({val}) rejected"),
        ));
    }
    if val <= 0.0 {
        return Err(CadError::out_of_band(
            field,
            format!("{field}={val} must be > 0"),
        ));
    }
    Ok(())
}

pub fn validate_physical_f64(
    field: &str,
    val: f64,
    min_val: f64,
    max_val: f64,
) -> Result<(), CadError> {
    if !val.is_finite() {
        return Err(CadError::non_finite(format!(
            "{field} must be finite ({val})"
        )));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(CadError::out_of_band(
            field,
            format!("subnormal {field} ({val}) rejected"),
        ));
    }
    if val < min_val || val > max_val {
        return Err(CadError::out_of_band(
            field,
            format!("{field}={val} outside [{min_val}, {max_val}]"),
        ));
    }
    Ok(())
}

pub fn reject_non_lf_line_breaks(input: &str) -> Result<(), CadError> {
    for (byte_idx, ch) in input.char_indices() {
        if matches!(
            ch,
            '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(CadError::invalid_settings(format!(
                "disallowed non-LF line break U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    Ok(())
}

pub fn split_comment_outside_quotes(line: &str, line_num: usize) -> Result<&str, CadError> {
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
        return Err(CadError::invalid_settings(format!(
            "line {line_num}: unterminated string literal"
        )));
    }
    Ok(line)
}

pub fn parse_strict_f64(s: &str, field: &str) -> Result<f64, CadError> {
    if s.is_empty() {
        return Err(CadError::invalid_settings(format!(
            "empty float literal for `{field}`"
        )));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(CadError::non_finite(format!(
            "non-finite numeric literal `{s}` for `{field}`"
        )));
    }
    validate_decimal_grammar(s, field)?;
    let v: f64 = s.parse().map_err(|_| {
        CadError::invalid_settings(format!("invalid float `{s}` for `{field}`"))
    })?;
    if !v.is_finite() {
        return Err(CadError::non_finite(format!(
            "overflowing float `{s}` for `{field}`"
        )));
    }
    if v == 0.0 {
        let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(CadError::out_of_band(
                field,
                format!("underflowing non-zero float `{s}` rejected for `{field}`"),
            ));
        }
        return Ok(0.0);
    }
    if v.abs() < f64::MIN_POSITIVE {
        return Err(CadError::out_of_band(
            field,
            format!("subnormal float `{s}` ({v}) rejected for `{field}`"),
        ));
    }
    Ok(v)
}

pub fn parse_strict_usize(s: &str, field: &str) -> Result<usize, CadError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CadError::invalid_settings(format!(
            "invalid unsigned integer `{s}` for `{field}`"
        )));
    }
    s.parse::<usize>().map_err(|_| {
        CadError::out_of_band(field, format!("integer `{s}` out of range for `{field}`"))
    })
}

pub fn parse_strict_u64(s: &str, field: &str) -> Result<u64, CadError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CadError::invalid_settings(format!(
            "invalid unsigned u64 `{s}` for `{field}`"
        )));
    }
    s.parse::<u64>().map_err(|_| {
        CadError::out_of_band(field, format!("integer `{s}` out of range for `{field}`"))
    })
}

fn validate_decimal_grammar(s: &str, field: &str) -> Result<(), CadError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if i >= bytes.len() {
        return Err(CadError::invalid_settings(format!(
            "invalid sign-only float `{s}` for `{field}`"
        )));
    }
    if bytes[i] == b'+' || bytes[i] == b'-' {
        return Err(CadError::invalid_settings(format!(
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
        return Err(CadError::invalid_settings(format!(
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
            return Err(CadError::invalid_settings(format!(
                "invalid exponent in `{s}` for `{field}`"
            )));
        }
    }
    if i != bytes.len() {
        return Err(CadError::invalid_settings(format!(
            "unexpected trailing character in `{s}` for `{field}`"
        )));
    }
    Ok(())
}

pub fn validate_relative_path(rel: &str) -> Result<&Path, CadError> {
    if rel.is_empty() {
        return Err(CadError::unsafe_path(rel, "empty relative path"));
    }
    if rel.contains('\0') {
        return Err(CadError::unsafe_path(rel, "NUL byte in path"));
    }
    if rel.starts_with('/') {
        return Err(CadError::unsafe_path(rel, "leading `/` forbidden"));
    }
    if rel.contains('\\') {
        return Err(CadError::unsafe_path(
            rel,
            "backslash `\\` forbidden in relative path",
        ));
    }
    if rel.contains(':') {
        return Err(CadError::unsafe_path(
            rel,
            "drive letter / colon forbidden in relative path",
        ));
    }
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(CadError::unsafe_path(
                rel,
                "empty path segment (trailing or doubled `/`)",
            ));
        }
        if segment == "." || segment == ".." {
            return Err(CadError::unsafe_path(
                rel,
                format!("forbidden `{segment}` path traversal segment"),
            ));
        }
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(CadError::unsafe_path(rel, "absolute path forbidden"));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(CadError::unsafe_path(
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

pub fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), CadError> {
    if is_reparse_point(meta) {
        return Err(CadError::unsafe_path(
            path.display().to_string(),
            "symlink or junction forbidden",
        ));
    }
    Ok(())
}

pub fn open_safe_under_root(root: &Path, rel_str: &str) -> Result<File, CadError> {
    let rel = validate_relative_path(rel_str)?;
    let root_meta = fs::symlink_metadata(root)
        .map_err(|err| CadError::io(root.display().to_string(), err))?;
    check_no_reparse_point(root, &root_meta)?;
    let canon_root = fs::canonicalize(root)
        .map_err(|err| CadError::io(root.display().to_string(), err))?;

    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp.as_os_str());
        let meta = fs::symlink_metadata(&cur)
            .map_err(|err| CadError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(&cur, &meta)?;
    }

    let canon_target = fs::canonicalize(&cur)
        .map_err(|err| CadError::io(cur.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(CadError::unsafe_path(
            cur.display().to_string(),
            "resolved path escapes root",
        ));
    }
    File::open(&cur).map_err(|err| CadError::io(cur.display().to_string(), err))
}

pub fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, CadError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| CadError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| CadError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| CadError::io(path.display().to_string(), err))?;
    if buf.len() > max_bytes {
        return Err(CadError::resource_limit(format!(
            "file `{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(buf)
}

pub fn read_bounded_utf8_under_root(
    root: &Path,
    rel_str: &str,
    max_bytes: usize,
) -> Result<String, CadError> {
    let file = open_safe_under_root(root, rel_str)?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| CadError::io(rel_str.to_string(), err))?;
    if buf.len() > max_bytes {
        return Err(CadError::resource_limit(format!(
            "file `{rel_str}` exceeds {max_bytes} bytes"
        )));
    }
    String::from_utf8(buf)
        .map_err(|_| CadError::invalid_input(rel_str, "file is not valid UTF-8"))
}

pub fn parse_orchestration_root_toml(
    input: &str,
) -> Result<Option<OrchestrationRootConfig>, CadError> {
    if input.is_empty() {
        return Err(CadError::invalid_settings("empty broadsword.toml"));
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(CadError::resource_limit(format!(
            "orchestration broadsword.toml {} bytes exceeds {INITIAL_MAX_CONFIG_BYTES}",
            input.len()
        )));
    }
    for (byte_idx, ch) in input.char_indices() {
        if matches!(ch, '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return Err(CadError::invalid_settings(format!(
                "disallowed line separator U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err(CadError::invalid_settings(format!(
                "bare CR without LF at byte {idx}"
            )));
        }
    }

    let entries = parse_flat_toml(input, Path::new("broadsword.toml")).map_err(native_err_to_cad)?;
    orchestration_config_from_entries(|k| entries.get(k).map(String::as_str))
}

fn orchestration_config_from_entries<'a>(
    mut get: impl FnMut(&str) -> Option<&'a str>,
) -> Result<Option<OrchestrationRootConfig>, CadError> {
    let root_val = get("root").map(str::to_string);
    let scratch_val = get("scratch_dir").map(str::to_string);
    let projects_val = get("projects_dir").map(str::to_string);
    let worktrees_val = get("worktrees_dir").map(str::to_string);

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
        _ => Err(CadError::invalid_settings(
            "incomplete orchestration broadsword.toml: must provide all of root, scratch_dir, projects_dir, worktrees_dir",
        )),
    }
}

fn native_err_to_cad(err: NativeError) -> CadError {
    match err {
        NativeError::Io { path, message } => {
            CadError::io(path.display().to_string(), std::io::Error::other(message))
        }
        NativeError::InvalidRelativePath { value, reason, .. } => {
            CadError::unsafe_path(value, reason)
        }
        NativeError::PathEscapesRoot { resolved, .. } => {
            CadError::unsafe_path(resolved.display().to_string(), "path escapes root")
        }
        other => CadError::invalid_settings(other.to_string()),
    }
}

/// Discover the orchestration `NativeLocator`, skipping crate-local `broadsword.toml` files
/// that do not declare workspace root or native library keys.
pub fn discover_native_locator(start_dir: &Path) -> Result<NativeLocator, CadError> {
    let anchored = if start_dir.is_relative() {
        std::env::current_dir()
            .map_err(|e| CadError::io(start_dir.display().to_string(), e))?
            .join(start_dir)
    } else {
        start_dir.to_path_buf()
    };
    let search_start = if anchored.is_file() {
        anchored.parent().unwrap_or(anchored.as_path())
    } else {
        anchored.as_path()
    };
    for ancestor in search_start.ancestors() {
        let candidate = ancestor.join(foundation::native::CONFIG_FILE);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                check_no_reparse_point(&candidate, &meta)?;
                let locator =
                    NativeLocator::from_config_file(&candidate).map_err(native_err_to_cad)?;
                if locator.raw_entry("root").is_some()
                    || locator.raw_entry(NativeLib::Base.config_key()).is_some()
                    || locator.raw_entry(NativeLib::Occt.config_key()).is_some()
                {
                    return Ok(locator);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CadError::io(candidate.display().to_string(), e)),
        }
    }
    Err(CadError::invalid_settings(format!(
        "no workspace orchestration broadsword.toml found above `{}`",
        start_dir.display()
    )))
}

pub fn discover_broadsword_root(
    crate_dir: &Path,
    max_levels: usize,
) -> Result<DiscoveredRoot, CadError> {
    if max_levels == 0 {
        return Err(CadError::out_of_band(
            "max_root_search_levels",
            "must be >= 1",
        ));
    }
    let crate_meta = fs::symlink_metadata(crate_dir)
        .map_err(|err| CadError::io(crate_dir.display().to_string(), err))?;
    check_no_reparse_point(crate_dir, &crate_meta)?;
    let canon_crate = fs::canonicalize(crate_dir)
        .map_err(|err| CadError::io(crate_dir.display().to_string(), err))?;

    let mut cur_opt: Option<&Path> = Some(canon_crate.as_path());
    for _level in 0..=max_levels {
        let Some(cur) = cur_opt else {
            break;
        };
        let cur_meta = fs::symlink_metadata(cur)
            .map_err(|err| CadError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(cur, &cur_meta)?;

        let candidate = cur.join(foundation::native::CONFIG_FILE);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                check_no_reparse_point(&candidate, &meta)?;
                let text = read_bounded_utf8(&candidate, INITIAL_MAX_CONFIG_BYTES)?;
                if let Some(orch) = parse_orchestration_root_toml(&text)? {
                    let locator =
                        NativeLocator::from_config_file(&candidate).map_err(native_err_to_cad)?;
                    let root_dir = if orch.root == "." {
                        locator.root().to_path_buf()
                    } else {
                        locator.resolve_config_key("root").map_err(native_err_to_cad)?
                    };
                    let root_meta = fs::symlink_metadata(&root_dir)
                        .map_err(|err| CadError::io(root_dir.display().to_string(), err))?;
                    check_no_reparse_point(&root_dir, &root_meta)?;
                    let canon_root = fs::canonicalize(&root_dir)
                        .map_err(|err| CadError::io(root_dir.display().to_string(), err))?;
                    if !canon_crate.starts_with(&canon_root) {
                        return Err(CadError::unsafe_path(
                            crate_dir.display().to_string(),
                            "crate_dir is outside orchestration root",
                        ));
                    }

                    let projects_path = locator
                        .resolve_config_key("projects_dir")
                        .map_err(native_err_to_cad)?;
                    let worktrees_path = locator
                        .resolve_config_key("worktrees_dir")
                        .map_err(native_err_to_cad)?;
                    let in_projects =
                        is_strictly_contained_dir(&canon_crate, &projects_path, &canon_root)?;
                    let in_worktrees =
                        is_strictly_contained_dir(&canon_crate, &worktrees_path, &canon_root)?;
                    if !in_projects && !in_worktrees {
                        return Err(CadError::unsafe_path(
                            crate_dir.display().to_string(),
                            format!(
                                "crate_dir is not contained under `{}` or `{}`",
                                orch.projects_dir, orch.worktrees_dir
                            ),
                        ));
                    }

                    let scratch_path = locator
                        .resolve_config_key("scratch_dir")
                        .map_err(native_err_to_cad)?;
                    if let Ok(scratch_meta) = fs::symlink_metadata(&scratch_path) {
                        check_no_reparse_point(&scratch_path, &scratch_meta)?;
                        let canon_scratch = fs::canonicalize(&scratch_path).map_err(|err| {
                            CadError::io(scratch_path.display().to_string(), err)
                        })?;
                        if !canon_scratch.starts_with(&canon_root) {
                            return Err(CadError::unsafe_path(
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
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CadError::io(candidate.display().to_string(), e)),
        }
        cur_opt = cur.parent();
    }

    Err(CadError::invalid_settings(format!(
        "no orchestration broadsword.toml found within {max_levels} levels of `{}`",
        crate_dir.display()
    )))
}

#[derive(Debug)]
pub struct RunArtifactWriter {
    run_dir: PathBuf,
    canon_run_dir: PathBuf,
    max_output_bytes: u64,
    bytes_written: u64,
    finalized: bool,
}

impl RunArtifactWriter {
    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn is_finalized(&self) -> bool {
        self.finalized
    }

    pub fn write_exclusive_file(
        &mut self,
        rel_path: &str,
        data: &[u8],
    ) -> Result<PathBuf, CadError> {
        if rel_path == "manifest.toml" {
            return Err(CadError::incomplete_artifact(
                "`manifest.toml` is reserved for publish_manifest_last",
            ));
        }
        self.write_exclusive_file_inner(rel_path, data)
    }

    fn write_exclusive_file_inner(
        &mut self,
        rel_path: &str,
        data: &[u8],
    ) -> Result<PathBuf, CadError> {
        if self.finalized {
            return Err(CadError::incomplete_artifact(
                "cannot write artifact after manifest publication",
            ));
        }
        let rel = validate_relative_path(rel_path)?;
        let next_bytes = self
            .bytes_written
            .checked_add(data.len() as u64)
            .ok_or_else(|| CadError::resource_limit("artifact output byte counter overflow"))?;
        if next_bytes > self.max_output_bytes {
            return Err(CadError::resource_limit(format!(
                "artifact output {next_bytes} bytes exceeds max_output_bytes={}",
                self.max_output_bytes
            )));
        }

        let mut cur = self.run_dir.clone();
        let components: Vec<_> = rel.components().collect();
        if components.is_empty() {
            return Err(CadError::unsafe_path(rel_path, "empty relative path"));
        }
        for comp in &components[..components.len() - 1] {
            cur.push(comp.as_os_str());
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    check_no_reparse_point(&cur, &meta)?;
                    if !meta.is_dir() {
                        return Err(CadError::unsafe_path(
                            cur.display().to_string(),
                            "expected directory component",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cur)
                        .map_err(|err| CadError::io(cur.display().to_string(), err))?;
                    let meta = fs::symlink_metadata(&cur)
                        .map_err(|err| CadError::io(cur.display().to_string(), err))?;
                    check_no_reparse_point(&cur, &meta)?;
                }
                Err(e) => return Err(CadError::io(cur.display().to_string(), e)),
            }
            let canon_cur = fs::canonicalize(&cur)
                .map_err(|err| CadError::io(cur.display().to_string(), err))?;
            if !canon_cur.starts_with(&self.canon_run_dir) {
                return Err(CadError::unsafe_path(
                    cur.display().to_string(),
                    "escaped run directory during creation",
                ));
            }
        }

        let target = self.run_dir.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            check_no_reparse_point(&target, &meta)?;
        }

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|err| CadError::io(target.display().to_string(), err))?;
        if let Err(write_err) = file.write_all(data) {
            return Err(CadError::io(target.display().to_string(), write_err));
        }
        if let Err(flush_err) = file.flush() {
            return Err(CadError::io(target.display().to_string(), flush_err));
        }

        let canon_parent = target
            .parent()
            .ok_or_else(|| CadError::unsafe_path(rel_path, "missing parent"))
            .and_then(|p| {
                fs::canonicalize(p).map_err(|err| CadError::io(p.display().to_string(), err))
            })?;
        if !canon_parent.starts_with(&self.canon_run_dir) {
            return Err(CadError::unsafe_path(
                target.display().to_string(),
                "parent escaped run directory",
            ));
        }

        self.bytes_written = next_bytes;
        Ok(target)
    }

    pub fn publish_manifest_last(&mut self, manifest_toml: &str) -> Result<PathBuf, CadError> {
        if self.finalized {
            return Err(CadError::incomplete_artifact(
                "manifest already published",
            ));
        }
        let path = self.write_exclusive_file_inner("manifest.toml", manifest_toml.as_bytes())?;
        self.finalized = true;
        Ok(path)
    }
}

pub fn create_exclusive_run_dir(
    scratch_root: &Path,
    artifact_subdir: &str,
    run_id: &str,
    max_output_bytes: u64,
) -> Result<RunArtifactWriter, CadError> {
    if max_output_bytes == 0 {
        return Err(CadError::resource_limit("max_output_bytes must be > 0"));
    }
    let subdir_rel = validate_relative_path(artifact_subdir)?;
    let run_rel = validate_relative_path(run_id)?;
    if run_rel.components().count() != 1 {
        return Err(CadError::unsafe_path(
            run_id,
            "run_id must be a single path segment",
        ));
    }

    let scratch_meta = fs::symlink_metadata(scratch_root)
        .map_err(|err| CadError::io(scratch_root.display().to_string(), err))?;
    check_no_reparse_point(scratch_root, &scratch_meta)?;
    if !scratch_meta.is_dir() {
        return Err(CadError::unsafe_path(
            scratch_root.display().to_string(),
            "scratch_root is not a directory",
        ));
    }
    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| CadError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components() {
        cur.push(comp.as_os_str());
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                check_no_reparse_point(&cur, &meta)?;
                if !meta.is_dir() {
                    return Err(CadError::unsafe_path(
                        cur.display().to_string(),
                        "artifact_subdir component is not a directory",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur)
                    .map_err(|err| CadError::io(cur.display().to_string(), err))?;
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|err| CadError::io(cur.display().to_string(), err))?;
                check_no_reparse_point(&cur, &meta)?;
            }
            Err(e) => return Err(CadError::io(cur.display().to_string(), e)),
        }
        let canon_cur = fs::canonicalize(&cur)
            .map_err(|err| CadError::io(cur.display().to_string(), err))?;
        if !canon_cur.starts_with(&canon_scratch) {
            return Err(CadError::unsafe_path(
                cur.display().to_string(),
                "artifact_subdir escaped scratch_root",
            ));
        }
    }

    let run_dir = cur.join(run_rel);
    fs::create_dir(&run_dir)
        .map_err(|err| CadError::io(run_dir.display().to_string(), err))?;
    let run_meta = fs::symlink_metadata(&run_dir)
        .map_err(|err| CadError::io(run_dir.display().to_string(), err))?;
    check_no_reparse_point(&run_dir, &run_meta)?;
    let canon_run_dir = fs::canonicalize(&run_dir)
        .map_err(|err| CadError::io(run_dir.display().to_string(), err))?;
    if !canon_run_dir.starts_with(&canon_scratch) {
        return Err(CadError::unsafe_path(
            run_dir.display().to_string(),
            "run_dir escaped scratch_root",
        ));
    }

    Ok(RunArtifactWriter {
        run_dir,
        canon_run_dir,
        max_output_bytes,
        bytes_written: 0,
        finalized: false,
    })
}

fn is_strictly_contained_dir(
    canon_crate: &Path,
    container: &Path,
    canon_root: &Path,
) -> Result<bool, CadError> {
    match fs::symlink_metadata(container) {
        Ok(meta) => {
            check_no_reparse_point(container, &meta)?;
            if !meta.is_dir() {
                return Ok(false);
            }
            let canon_container = fs::canonicalize(container)
                .map_err(|err| CadError::io(container.display().to_string(), err))?;
            if !canon_container.starts_with(canon_root) {
                return Err(CadError::unsafe_path(
                    container.display().to_string(),
                    "container escapes root",
                ));
            }
            Ok(canon_crate.starts_with(&canon_container) && canon_crate != canon_container)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CadError::io(container.display().to_string(), e)),
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, CadError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| CadError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| CadError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| CadError::io(path.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(CadError::resource_limit(format!(
            "`{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| CadError::invalid_settings(format!("`{}` is not valid UTF-8", path.display())))
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), CadError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(CadError::invalid_settings(format!(
            "line {line_num}: invalid TOML key `{key}`"
        )));
    }
    Ok(())
}

fn get_unquoted<'a>(kv: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, CadError> {
    let raw = kv
        .get(key)
        .ok_or_else(|| CadError::invalid_settings(format!("missing `{key}`")))?;
    if raw.starts_with('"') {
        return Err(CadError::invalid_settings(format!(
            "`{key}` must be an unquoted integer, got `{raw}`"
        )));
    }
    Ok(raw.as_str())
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, CadError> {
    let v = parse_strict_usize(raw, field)?;
    if v == 0 {
        return Err(CadError::out_of_band(field, format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, CadError> {
    let v = parse_strict_u64(raw, field)?;
    if v == 0 {
        return Err(CadError::out_of_band(field, format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, CadError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(CadError::invalid_settings(format!(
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
                    return Err(CadError::invalid_settings(format!(
                        "unsupported escape `\\{other}` in `{field}`"
                    )));
                }
                None => {
                    return Err(CadError::invalid_settings(format!(
                        "trailing backslash in `{field}`"
                    )));
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(CadError::invalid_settings(format!(
                "invalid character in `{field}` string"
            )));
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_quoted_pos_f64(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, CadError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    if v <= 0.0 {
        return Err(CadError::out_of_band(key, format!("{key}={v} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, CadError> {
    let v = parse_quoted_pos_f64(kv, key)?;
    if v > 1.0 {
        return Err(CadError::out_of_band(
            key,
            format!("tolerance {key}={v} must be <= 1.0"),
        ));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_broadsword_toml_loads_cleanly() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg = BrepConfig::load_from_crate_dir(&crate_dir).expect("broadsword.toml should load");
        assert_eq!(cfg.canonical_unit, "mm");
        assert_eq!(cfg.approved_schema, "AUTOMOTIVE_DESIGN");
        assert_eq!(cfg.primary_box_a_mm, 20.0);
        assert_eq!(cfg.primary_fillet_radius_mm, 2.0);
    }

    #[test]
    fn reject_crlf_and_unknown_key() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
        let crlf = raw.replace('\n', "\r\n");
        assert!(matches!(
            BrepConfig::parse_strict_toml(&crlf),
            Err(CadError::InvalidSettings { .. })
        ));
        let mut extra = raw.clone();
        extra.push_str("\nunknown_key = 1\n");
        assert!(matches!(
            BrepConfig::parse_strict_toml(&extra),
            Err(CadError::InvalidSettings { .. })
        ));
    }

    #[test]
    fn validate_relative_path_rejects_traversal_and_windows_paths() {
        assert!(validate_relative_path("tests/fixtures").is_ok());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("C:foo").is_err());
        assert!(validate_relative_path("a\\b").is_err());
        assert!(validate_relative_path("/abs").is_err());
    }
}
