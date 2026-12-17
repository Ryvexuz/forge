use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

use brep_kernel::config::{
    self as bk_cfg, BrepConfig, BrepLimits, DiscoveredRoot, INITIAL_MAX_CONFIG_BYTES,
    RunArtifactWriter,
};
use brep_kernel::error::CadError;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_config_bytes",
    "max_input_bytes",
    "max_output_bytes",
    "max_features",
    "max_history_entries",
    "max_sketch_entities",
    "max_sketch_iterations",
    "max_root_search_levels",
    "fixture_dir",
    "artifact_subdir",
    "doc_format_version",
    "canonical_unit",
    "coord_abs_max_mm",
    "dim_min_mm",
    "dim_max_mm",
    "radius_min_mm",
    "radius_max_mm",
    "chamfer_min_mm",
    "chamfer_max_mm",
    "angle_min_deg",
    "angle_max_deg",
    "sketch_residual_tol",
    "sketch_rank_tol",
    "length_tol_mm",
    "area_tol_mm2",
    "volume_abs_tol_mm3",
    "volume_rel_tol",
    "normal_tol",
    "seed",
];

#[derive(Debug)]
pub enum ParametricError {
    InvalidSettings {
        detail: String,
    },
    UnsupportedFormat {
        detail: String,
    },
    InvalidInput {
        context: String,
        detail: String,
    },
    OutOfBand {
        field: String,
        detail: String,
    },
    NonFinite {
        context: String,
    },
    ResourceLimit {
        context: String,
    },
    UnsafePath {
        path: String,
        reason: String,
    },
    CycleDetected {
        feature_id: u64,
    },
    DanglingDependency {
        feature_id: u64,
        missing_parent: u64,
    },
    DuplicateId {
        kind: String,
        id: String,
    },
    SketchSolveFailed {
        detail: String,
    },
    MissingReference {
        feature_id: u64,
        target: String,
    },
    AmbiguousReference {
        feature_id: u64,
        target: String,
        matches: usize,
    },
    GeometryError {
        detail: String,
    },
    HistoryError {
        detail: String,
    },
    Io {
        path: String,
        source: std::io::Error,
    },
}

impl ParametricError {
    pub fn invalid_settings(detail: impl Into<String>) -> Self {
        Self::InvalidSettings {
            detail: detail.into(),
        }
    }

    pub fn unsupported_format(detail: impl Into<String>) -> Self {
        Self::UnsupportedFormat {
            detail: detail.into(),
        }
    }

    pub fn invalid_input(context: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::InvalidInput {
            context: context.into(),
            detail: detail.into(),
        }
    }

    pub fn out_of_band(field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::OutOfBand {
            field: field.into(),
            detail: detail.into(),
        }
    }

    pub fn non_finite(context: impl Into<String>) -> Self {
        Self::NonFinite {
            context: context.into(),
        }
    }

    pub fn resource_limit(context: impl Into<String>) -> Self {
        Self::ResourceLimit {
            context: context.into(),
        }
    }

    pub fn unsafe_path(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::UnsafePath {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub fn duplicate_id(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self::DuplicateId {
            kind: kind.into(),
            id: id.into(),
        }
    }

    pub fn sketch_solve_failed(detail: impl Into<String>) -> Self {
        Self::SketchSolveFailed {
            detail: detail.into(),
        }
    }

    pub fn missing_reference(feature_id: u64, target: impl Into<String>) -> Self {
        Self::MissingReference {
            feature_id,
            target: target.into(),
        }
    }

    pub fn ambiguous_reference(feature_id: u64, target: impl Into<String>, matches: usize) -> Self {
        Self::AmbiguousReference {
            feature_id,
            target: target.into(),
            matches,
        }
    }

    pub fn geometry(detail: impl Into<String>) -> Self {
        Self::GeometryError {
            detail: detail.into(),
        }
    }

    pub fn history(detail: impl Into<String>) -> Self {
        Self::HistoryError {
            detail: detail.into(),
        }
    }

    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for ParametricError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::UnsupportedFormat { detail } => write!(f, "unsupported format: {detail}"),
            Self::InvalidInput { context, detail } => {
                write!(f, "invalid input ({context}): {detail}")
            }
            Self::OutOfBand { field, detail } => write!(f, "out-of-band `{field}`: {detail}"),
            Self::NonFinite { context } => write!(f, "non-finite value: {context}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::CycleDetected { feature_id } => {
                write!(f, "dependency cycle detected at feature {feature_id}")
            }
            Self::DanglingDependency {
                feature_id,
                missing_parent,
            } => write!(
                f,
                "feature {feature_id} depends on missing parent feature {missing_parent}"
            ),
            Self::DuplicateId { kind, id } => write!(f, "duplicate {kind} id `{id}`"),
            Self::SketchSolveFailed { detail } => write!(f, "sketch solve failed: {detail}"),
            Self::MissingReference { feature_id, target } => {
                write!(f, "feature {feature_id}: missing reference `{target}`")
            }
            Self::AmbiguousReference {
                feature_id,
                target,
                matches,
            } => write!(
                f,
                "feature {feature_id}: ambiguous reference `{target}` ({matches} matches)"
            ),
            Self::GeometryError { detail } => write!(f, "geometry error: {detail}"),
            Self::HistoryError { detail } => write!(f, "history error: {detail}"),
            Self::Io { path, source } => write!(f, "I/O error at `{path}`: {source}"),
        }
    }
}

impl std::error::Error for ParametricError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<CadError> for ParametricError {
    fn from(err: CadError) -> Self {
        match err {
            CadError::InvalidSettings { detail } => Self::InvalidSettings { detail },
            CadError::UnsupportedFormat { detail } => Self::UnsupportedFormat { detail },
            CadError::InvalidInput { context, detail } => Self::InvalidInput { context, detail },
            CadError::OutOfBand { field, detail } => Self::OutOfBand { field, detail },
            CadError::NonFinite { context } => Self::NonFinite { context },
            CadError::ResourceLimit { context } => Self::ResourceLimit { context },
            CadError::UnsafePath { path, reason } => Self::UnsafePath { path, reason },
            CadError::TopologyError { detail } => Self::GeometryError {
                detail: format!("topology error: {detail}"),
            },
            CadError::SelectionError { detail } => Self::GeometryError {
                detail: format!("selection error: {detail}"),
            },
            CadError::FilletError { detail } => Self::GeometryError {
                detail: format!("fillet/chamfer error: {detail}"),
            },
            CadError::IncompleteArtifact { detail } => Self::GeometryError {
                detail: format!("incomplete artifact: {detail}"),
            },
            CadError::Io { path, source } => Self::Io { path, source },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParametricConfig {
    pub max_config_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_features: usize,
    pub max_history_entries: usize,
    pub max_sketch_entities: usize,
    pub max_sketch_iterations: usize,
    pub max_root_search_levels: usize,
    pub fixture_dir: String,
    pub artifact_subdir: String,
    pub doc_format_version: u32,
    pub canonical_unit: String,
    pub coord_abs_max_mm: f64,
    pub dim_min_mm: f64,
    pub dim_max_mm: f64,
    pub radius_min_mm: f64,
    pub radius_max_mm: f64,
    pub chamfer_min_mm: f64,
    pub chamfer_max_mm: f64,
    pub angle_min_deg: f64,
    pub angle_max_deg: f64,
    pub sketch_residual_tol: f64,
    pub sketch_rank_tol: f64,
    pub length_tol_mm: f64,
    pub area_tol_mm2: f64,
    pub volume_abs_tol_mm3: f64,
    pub volume_rel_tol: f64,
    pub normal_tol: f64,
    pub seed: u64,
}

impl ParametricConfig {
    pub fn validate(&self) -> Result<(), ParametricError> {
        if self.max_config_bytes == 0
            || self.max_input_bytes == 0
            || self.max_output_bytes == 0
            || self.max_features == 0
            || self.max_history_entries == 0
            || self.max_sketch_entities == 0
            || self.max_sketch_iterations == 0
            || self.max_root_search_levels == 0
            || self.seed == 0
        {
            return Err(ParametricError::out_of_band(
                "limits",
                "all resource limits and seed must be > 0",
            ));
        }
        if self.max_sketch_entities < 3 {
            return Err(ParametricError::out_of_band(
                "max_sketch_entities",
                "max_sketch_entities must be >= 3",
            ));
        }
        let _ = validate_relative_path(&self.fixture_dir)?;
        let _ = validate_relative_path(&self.artifact_subdir)?;

        if self.doc_format_version != 1 {
            return Err(ParametricError::unsupported_format(format!(
                "unsupported doc_format_version {}, expected 1",
                self.doc_format_version
            )));
        }
        if self.canonical_unit != "mm" {
            return Err(ParametricError::invalid_settings(format!(
                "canonical_unit must be `mm`, got `{}`",
                self.canonical_unit
            )));
        }

        validate_pos_finite("coord_abs_max_mm", self.coord_abs_max_mm)?;
        validate_band(
            "dim_min_mm",
            self.dim_min_mm,
            "dim_max_mm",
            self.dim_max_mm,
            self.coord_abs_max_mm,
        )?;
        validate_band(
            "radius_min_mm",
            self.radius_min_mm,
            "radius_max_mm",
            self.radius_max_mm,
            self.coord_abs_max_mm,
        )?;
        validate_band(
            "chamfer_min_mm",
            self.chamfer_min_mm,
            "chamfer_max_mm",
            self.chamfer_max_mm,
            self.coord_abs_max_mm,
        )?;
        validate_pos_finite("angle_min_deg", self.angle_min_deg)?;
        validate_pos_finite("angle_max_deg", self.angle_max_deg)?;
        if self.angle_min_deg > self.angle_max_deg || self.angle_max_deg > 360.0 {
            return Err(ParametricError::out_of_band(
                "angle_deg",
                format!(
                    "angle band [{}, {}] must satisfy 0 < min <= max <= 360",
                    self.angle_min_deg, self.angle_max_deg
                ),
            ));
        }

        validate_tol("sketch_residual_tol", self.sketch_residual_tol)?;
        validate_tol("sketch_rank_tol", self.sketch_rank_tol)?;
        validate_tol("length_tol_mm", self.length_tol_mm)?;
        validate_tol("area_tol_mm2", self.area_tol_mm2)?;
        validate_tol("volume_abs_tol_mm3", self.volume_abs_tol_mm3)?;
        validate_tol("volume_rel_tol", self.volume_rel_tol)?;
        validate_tol("normal_tol", self.normal_tol)?;

        Ok(())
    }

    pub fn to_brep_config(&self) -> Result<BrepConfig, ParametricError> {
        self.validate()?;
        let limits = BrepLimits {
            max_input_bytes: self.max_input_bytes,
            max_output_bytes: self.max_output_bytes,
            max_entities: self.max_features.saturating_mul(256).max(65_536),
            max_faces: self.max_features.saturating_mul(16).max(4_096),
            max_edges: self.max_features.saturating_mul(64).max(16_384),
            max_vertices: self.max_features.saturating_mul(64).max(16_384),
            max_nurbs_degree: 12,
            max_nurbs_poles: 256,
            coord_abs_max_mm: self.coord_abs_max_mm,
            length_min_mm: self.dim_min_mm.min(self.chamfer_min_mm).min(1e-4),
            length_max_mm: self.dim_max_mm.max(self.chamfer_max_mm).max(40.0),
            radius_min_mm: self.radius_min_mm.min(2.0),
            radius_max_mm: self.radius_max_mm.max(2.0),
            weight_min: 1e-6,
            weight_max: 1e6,
            length_tol_mm: self.length_tol_mm,
            normal_tol: self.normal_tol,
            volume_abs_tol_mm3: self.volume_abs_tol_mm3,
            volume_rel_tol: self.volume_rel_tol,
            area_abs_tol_mm2: self.area_tol_mm2,
            area_rel_tol: 1e-8,
            seed: self.seed,
        };
        BrepConfig::from_limits(limits).map_err(ParametricError::from)
    }

    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, ParametricError> {
        let meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| ParametricError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        Self::load_from_path(&path)
    }

    /// Loads the crate's embedded canonical `broadsword.toml` configuration.
    pub fn default_config() -> Result<Self, ParametricError> {
        Self::parse_strict_toml(include_str!("../broadsword.toml"))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ParametricError> {
        let text = read_bounded_utf8_file(path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, ParametricError> {
        if input.is_empty() {
            return Err(ParametricError::invalid_settings("empty configuration"));
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(ParametricError::resource_limit(format!(
                "configuration {} bytes exceeds limit {INITIAL_MAX_CONFIG_BYTES}",
                input.len()
            )));
        }
        reject_non_lf_line_breaks(input)?;

        let mut kv: BTreeMap<String, String> = BTreeMap::new();
        for (idx, raw_line) in input.split('\n').enumerate() {
            let line_num = idx + 1;
            let stripped = bk_cfg::split_comment_outside_quotes(raw_line, line_num)
                .map_err(ParametricError::from)?;
            let trimmed = trim_ascii_ws(stripped);
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: TOML tables are unsupported"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: expected `key = value`"
                )));
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: unknown key `{key}`"
                )));
            }
            if kv.contains_key(key) {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: duplicate key `{key}`"
                )));
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: missing value for `{key}`"
                )));
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(ParametricError::invalid_settings(format!(
                    "line {line_num}: unsupported TOML value construct for `{key}`"
                )));
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(ParametricError::invalid_settings(format!(
                    "missing required setting `{required}`"
                )));
            }
        }

        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        if input.len() > max_config_bytes {
            return Err(ParametricError::resource_limit(format!(
                "configuration {} bytes exceeds max_config_bytes={max_config_bytes}",
                input.len()
            )));
        }
        let max_input_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_input_bytes")?, "max_input_bytes")?;
        let max_output_bytes =
            parse_positive_u64(get_unquoted(&kv, "max_output_bytes")?, "max_output_bytes")?;
        let max_features =
            parse_positive_usize(get_unquoted(&kv, "max_features")?, "max_features")?;
        let max_history_entries = parse_positive_usize(
            get_unquoted(&kv, "max_history_entries")?,
            "max_history_entries",
        )?;
        let max_sketch_entities = parse_positive_usize(
            get_unquoted(&kv, "max_sketch_entities")?,
            "max_sketch_entities",
        )?;
        let max_sketch_iterations = parse_positive_usize(
            get_unquoted(&kv, "max_sketch_iterations")?,
            "max_sketch_iterations",
        )?;
        let max_root_search_levels = parse_positive_usize(
            get_unquoted(&kv, "max_root_search_levels")?,
            "max_root_search_levels",
        )?;

        let fixture_dir = parse_quoted_str(kv.get("fixture_dir").unwrap(), "fixture_dir")?;
        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let doc_format_version_u64 = parse_positive_u64(
            get_unquoted(&kv, "doc_format_version")?,
            "doc_format_version",
        )?;
        let doc_format_version = u32::try_from(doc_format_version_u64)
            .map_err(|_| ParametricError::unsupported_format("doc_format_version exceeds u32"))?;
        let canonical_unit = parse_quoted_str(kv.get("canonical_unit").unwrap(), "canonical_unit")?;

        let coord_abs_max_mm = parse_quoted_pos_f64(&kv, "coord_abs_max_mm")?;
        let dim_min_mm = parse_quoted_pos_f64(&kv, "dim_min_mm")?;
        let dim_max_mm = parse_quoted_pos_f64(&kv, "dim_max_mm")?;
        let radius_min_mm = parse_quoted_pos_f64(&kv, "radius_min_mm")?;
        let radius_max_mm = parse_quoted_pos_f64(&kv, "radius_max_mm")?;
        let chamfer_min_mm = parse_quoted_pos_f64(&kv, "chamfer_min_mm")?;
        let chamfer_max_mm = parse_quoted_pos_f64(&kv, "chamfer_max_mm")?;
        let angle_min_deg = parse_quoted_pos_f64(&kv, "angle_min_deg")?;
        let angle_max_deg = parse_quoted_pos_f64(&kv, "angle_max_deg")?;

        let sketch_residual_tol = parse_quoted_tol(&kv, "sketch_residual_tol")?;
        let sketch_rank_tol = parse_quoted_tol(&kv, "sketch_rank_tol")?;
        let length_tol_mm = parse_quoted_tol(&kv, "length_tol_mm")?;
        let area_tol_mm2 = parse_quoted_tol(&kv, "area_tol_mm2")?;
        let volume_abs_tol_mm3 = parse_quoted_tol(&kv, "volume_abs_tol_mm3")?;
        let volume_rel_tol = parse_quoted_tol(&kv, "volume_rel_tol")?;
        let normal_tol = parse_quoted_tol(&kv, "normal_tol")?;
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let cfg = Self {
            max_config_bytes,
            max_input_bytes,
            max_output_bytes,
            max_features,
            max_history_entries,
            max_sketch_entities,
            max_sketch_iterations,
            max_root_search_levels,
            fixture_dir,
            artifact_subdir,
            doc_format_version,
            canonical_unit,
            coord_abs_max_mm,
            dim_min_mm,
            dim_max_mm,
            radius_min_mm,
            radius_max_mm,
            chamfer_min_mm,
            chamfer_max_mm,
            angle_min_deg,
            angle_max_deg,
            sketch_residual_tol,
            sketch_rank_tol,
            length_tol_mm,
            area_tol_mm2,
            volume_abs_tol_mm3,
            volume_rel_tol,
            normal_tol,
            seed,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn resolve_fixture_dir(&self, crate_dir: &Path) -> Result<PathBuf, ParametricError> {
        let rel = validate_relative_path(&self.fixture_dir)?;
        let crate_meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| ParametricError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &crate_meta)?;
        let canon_crate = fs::canonicalize(crate_dir)
            .map_err(|err| ParametricError::io(crate_dir.display().to_string(), err))?;

        let mut cur = crate_dir.to_path_buf();
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            let meta = fs::symlink_metadata(&cur)
                .map_err(|err| ParametricError::io(cur.display().to_string(), err))?;
            check_no_reparse_point(&cur, &meta)?;
        }
        let canon_dir = fs::canonicalize(&cur)
            .map_err(|err| ParametricError::io(cur.display().to_string(), err))?;
        if !canon_dir.starts_with(&canon_crate) {
            return Err(ParametricError::unsafe_path(
                cur.display().to_string(),
                "fixture_dir escapes crate_dir",
            ));
        }
        Ok(cur)
    }

    pub fn validate_coord(&self, v: f64, context: &str) -> Result<f64, ParametricError> {
        validate_physical_f64(context, v, -self.coord_abs_max_mm, self.coord_abs_max_mm)?;
        Ok(if v == 0.0 { 0.0 } else { v })
    }

    pub fn validate_dim(&self, v: f64, context: &str) -> Result<f64, ParametricError> {
        validate_physical_f64(context, v, self.dim_min_mm, self.dim_max_mm)
    }

    pub fn validate_radius(&self, v: f64, context: &str) -> Result<f64, ParametricError> {
        validate_physical_f64(context, v, self.radius_min_mm, self.radius_max_mm)
    }

    pub fn validate_chamfer(&self, v: f64, context: &str) -> Result<f64, ParametricError> {
        validate_physical_f64(context, v, self.chamfer_min_mm, self.chamfer_max_mm)
    }

    pub fn validate_angle_deg(&self, v: f64, context: &str) -> Result<f64, ParametricError> {
        validate_physical_f64(context, v, self.angle_min_deg, self.angle_max_deg)
    }
}

pub fn discover_broadsword_root(
    crate_dir: &Path,
    max_levels: usize,
) -> Result<DiscoveredRoot, ParametricError> {
    bk_cfg::discover_broadsword_root(crate_dir, max_levels).map_err(ParametricError::from)
}

pub fn validate_relative_path(rel: &str) -> Result<&Path, ParametricError> {
    bk_cfg::validate_relative_path(rel).map_err(ParametricError::from)
}

pub fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), ParametricError> {
    bk_cfg::check_no_reparse_point(path, meta).map_err(ParametricError::from)
}

pub fn open_safe_under_root(root: &Path, rel_str: &str) -> Result<File, ParametricError> {
    bk_cfg::open_safe_under_root(root, rel_str).map_err(ParametricError::from)
}

pub fn create_exclusive_run_dir(
    scratch_root: &Path,
    artifact_subdir: &str,
    run_id: &str,
    max_output_bytes: u64,
) -> Result<RunArtifactWriter, ParametricError> {
    bk_cfg::create_exclusive_run_dir(scratch_root, artifact_subdir, run_id, max_output_bytes)
        .map_err(ParametricError::from)
}

pub fn read_bounded_utf8_under_root(
    root: &Path,
    rel_str: &str,
    max_bytes: usize,
) -> Result<String, ParametricError> {
    bk_cfg::read_bounded_utf8_under_root(root, rel_str, max_bytes).map_err(ParametricError::from)
}

pub fn reject_non_lf_line_breaks(input: &str) -> Result<(), ParametricError> {
    bk_cfg::reject_non_lf_line_breaks(input).map_err(ParametricError::from)
}

pub fn parse_strict_f64(s: &str, field: &str) -> Result<f64, ParametricError> {
    bk_cfg::parse_strict_f64(s, field).map_err(ParametricError::from)
}

pub fn parse_strict_u64(s: &str, field: &str) -> Result<u64, ParametricError> {
    bk_cfg::parse_strict_u64(s, field).map_err(ParametricError::from)
}

pub fn parse_strict_usize(s: &str, field: &str) -> Result<usize, ParametricError> {
    bk_cfg::parse_strict_usize(s, field).map_err(ParametricError::from)
}

pub fn validate_physical_f64(
    field: &str,
    val: f64,
    min_val: f64,
    max_val: f64,
) -> Result<f64, ParametricError> {
    bk_cfg::validate_physical_f64(field, val, min_val, max_val).map_err(ParametricError::from)?;
    Ok(if val == 0.0 { 0.0 } else { val })
}

fn read_bounded_utf8_file(path: &Path, max_bytes: usize) -> Result<String, ParametricError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| ParametricError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file =
        File::open(path).map_err(|err| ParametricError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| ParametricError::io(path.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(ParametricError::resource_limit(format!(
            "`{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        ParametricError::invalid_settings(format!("`{}` is not valid UTF-8", path.display()))
    })
}

fn validate_pos_finite(field: &str, val: f64) -> Result<(), ParametricError> {
    if !val.is_finite() {
        return Err(ParametricError::non_finite(format!(
            "{field} must be finite ({val})"
        )));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(ParametricError::out_of_band(
            field,
            format!("subnormal {field} ({val}) rejected"),
        ));
    }
    if val <= 0.0 {
        return Err(ParametricError::out_of_band(
            field,
            format!("{field}={val} must be > 0"),
        ));
    }
    Ok(())
}

fn validate_band(
    min_name: &str,
    min_val: f64,
    max_name: &str,
    max_val: f64,
    coord_abs_max_mm: f64,
) -> Result<(), ParametricError> {
    validate_pos_finite(min_name, min_val)?;
    validate_pos_finite(max_name, max_val)?;
    if min_val > max_val {
        return Err(ParametricError::out_of_band(
            min_name,
            format!("{min_name}={min_val} > {max_name}={max_val}"),
        ));
    }
    if max_val > coord_abs_max_mm {
        return Err(ParametricError::out_of_band(
            max_name,
            format!("{max_name}={max_val} > coord_abs_max_mm={coord_abs_max_mm}"),
        ));
    }
    Ok(())
}

fn validate_tol(field: &str, val: f64) -> Result<(), ParametricError> {
    validate_physical_f64(field, val, 0.0, 1.0)?;
    if val <= 0.0 {
        return Err(ParametricError::out_of_band(
            field,
            format!("{field} must be > 0"),
        ));
    }
    Ok(())
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), ParametricError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(ParametricError::invalid_settings(format!(
            "line {line_num}: invalid TOML key `{key}`"
        )));
    }
    Ok(())
}

fn get_unquoted<'a>(
    kv: &'a BTreeMap<String, String>,
    key: &str,
) -> Result<&'a str, ParametricError> {
    let raw = kv
        .get(key)
        .ok_or_else(|| ParametricError::invalid_settings(format!("missing `{key}`")))?;
    if raw.starts_with('"') {
        return Err(ParametricError::invalid_settings(format!(
            "`{key}` must be an unquoted integer, got `{raw}`"
        )));
    }
    Ok(raw.as_str())
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, ParametricError> {
    let v = parse_strict_usize(raw, field)?;
    if v == 0 {
        return Err(ParametricError::out_of_band(
            field,
            format!("{field} must be > 0"),
        ));
    }
    Ok(v)
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, ParametricError> {
    let v = parse_strict_u64(raw, field)?;
    if v == 0 {
        return Err(ParametricError::out_of_band(
            field,
            format!("{field} must be > 0"),
        ));
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, ParametricError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(ParametricError::invalid_settings(format!(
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
                    return Err(ParametricError::invalid_settings(format!(
                        "unsupported escape `\\{other}` in `{field}`"
                    )));
                }
                None => {
                    return Err(ParametricError::invalid_settings(format!(
                        "trailing backslash in `{field}`"
                    )));
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(ParametricError::invalid_settings(format!(
                "invalid character in `{field}` string"
            )));
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_quoted_pos_f64(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, ParametricError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    if v <= 0.0 {
        return Err(ParametricError::out_of_band(
            key,
            format!("{key}={v} must be > 0"),
        ));
    }
    Ok(v)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, ParametricError> {
    let v = parse_quoted_pos_f64(kv, key)?;
    if v > 1.0 {
        return Err(ParametricError::out_of_band(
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
    fn crate_broadsword_toml_loads_and_bridges_to_brep_config() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg =
            ParametricConfig::load_from_crate_dir(&crate_dir).expect("broadsword.toml should load");
        assert_eq!(cfg.canonical_unit, "mm");
        assert_eq!(cfg.doc_format_version, 1);
        assert_eq!(cfg.max_history_entries, 128);
        let brep = cfg
            .to_brep_config()
            .expect("BrepConfig bridge must succeed");
        assert_eq!(brep.canonical_unit, "mm");
        assert_eq!(brep.length_tol_mm, cfg.length_tol_mm);
    }

    #[test]
    fn strict_toml_rejects_crlf_unknown_missing_duplicate_and_subnormal() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();

        let crlf = raw.replace('\n', "\r\n");
        assert!(matches!(
            ParametricConfig::parse_strict_toml(&crlf),
            Err(ParametricError::InvalidSettings { .. })
        ));

        let mut extra = raw.clone();
        extra.push_str("unknown_key = 1\n");
        assert!(matches!(
            ParametricConfig::parse_strict_toml(&extra),
            Err(ParametricError::InvalidSettings { .. })
        ));

        let mut dup = raw.clone();
        dup.push_str("seed = 123\n");
        assert!(matches!(
            ParametricConfig::parse_strict_toml(&dup),
            Err(ParametricError::InvalidSettings { .. })
        ));

        let missing = raw.replace("seed = 20261206\n", "");
        assert!(matches!(
            ParametricConfig::parse_strict_toml(&missing),
            Err(ParametricError::InvalidSettings { .. })
        ));

        let subnormal = raw.replace("dim_min_mm = \"0.1\"", "dim_min_mm = \"1e-310\"");
        assert!(matches!(
            ParametricConfig::parse_strict_toml(&subnormal),
            Err(ParametricError::OutOfBand { .. })
        ));
    }

    #[test]
    fn root_discovery_and_path_confinement_checks() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg = ParametricConfig::load_from_crate_dir(&crate_dir).unwrap();
        let root = discover_broadsword_root(&crate_dir, cfg.max_root_search_levels).unwrap();
        assert!(root.root_dir.exists());
        assert!(validate_relative_path("tests/fixtures").is_ok());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("C:evil").is_err());
        assert!(validate_relative_path("a\\b").is_err());
    }
}
