//! Sim Matrix-Lang Parameter Sweep <-> Sim Studio Report Bridge (`IW7-D`).
//!
//! Executes a deterministic parameterized sweep over `matrix_lang::Notebook`,
//! captures scalar/vector output and optional residual statistics at each sweep
//! point, evaluates convergence and trend checks (including
//! `sim_studio::convergence::grid_convergence_index` when configured as a grid
//! refinement study), emits deterministic CSV, JSON, SVG (via
//! `matrix_lang::render_svg_line_plot`), and rasterized PNG (via `vector2d` and
//! `mediaio::export_rgba_png_bytes`) artifacts using atomic writes with
//! rollback on failure, and registers all artifacts with dependency edges in
//! `asset_db::AssetDb`.
//!
//! This module is self-contained (zero `crate::` imports) so it compiles both
//! standalone and when registered in `desktop-studio/src/lib.rs`.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use matrix_lang::{MAX_ELEMENTS, MAX_INPUT_NAME_BYTES, Matrix, Notebook, eval, render_svg_line_plot};
use sim_studio::convergence::{GciReport, RefinementLevel, grid_convergence_index};

/// Schema identifier embedded in emitted JSON sweep reports.
pub const SIM_MATRIX_SWEEP_SCHEMA: &str = "forge.sim_matrix_sweep_bridge.v1";
/// AssetDb URI namespace prefix for matrix-lang parameter sweep artifacts.
pub const SWEEP_URI_PREFIX: &str = "sim://matrix_sweep";
/// Maximum accepted length of `study_name` in bytes.
pub const MAX_STUDY_NAME_LEN: usize = 64;
/// Maximum accepted length of parameter/variable identifiers in bytes.
pub const MAX_PARAM_NAME_LEN: usize = MAX_INPUT_NAME_BYTES;
/// Maximum accepted length of a notebook sweep script in bytes.
pub const MAX_SCRIPT_BYTES: usize = 65_536;
/// Minimum number of steps in a parameter sweep.
pub const MIN_SWEEP_STEPS: usize = 2;
/// Maximum number of steps allowed in a single parameter sweep.
pub const MAX_SWEEP_STEPS: usize = 512;
/// Maximum number of fixed scalar parameters injected into each notebook run.
pub const MAX_FIXED_PARAMS: usize = 32;
/// Default SVG/PNG plot width in pixels.
pub const DEFAULT_PLOT_WIDTH: u32 = 800;
/// Default SVG/PNG plot height in pixels.
pub const DEFAULT_PLOT_HEIGHT: u32 = 360;
/// Minimum accepted plot dimension in pixels.
pub const MIN_PLOT_DIM: u32 = 64;
/// Maximum accepted plot dimension in pixels.
pub const MAX_PLOT_DIM: u32 = 2_048;
/// Default Roache GCI safety factor for three-grid refinement studies.
pub const DEFAULT_GCI_SAFETY_FACTOR: f64 = 1.25;
/// Default notebook element budget per sweep step.
pub const DEFAULT_MAX_ELEMENTS: usize = MAX_ELEMENTS;

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Fail-closed errors returned by [`run_sim_matrix_sweep_bridge`] and validation helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimMatrixSweepError {
    InvalidStudyName(String),
    InvalidOutputPath(String),
    InvalidParameter(String),
    InvalidScript(String),
    Eval(String),
    NonFiniteOutput(String),
    PlotRender(String),
    PngEncode(String),
    AssetDb(String),
    Io(String),
}

impl fmt::Display for SimMatrixSweepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStudyName(msg) => write!(f, "invalid study name: {msg}"),
            Self::InvalidOutputPath(msg) => write!(f, "invalid output path: {msg}"),
            Self::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            Self::InvalidScript(msg) => write!(f, "invalid script: {msg}"),
            Self::Eval(msg) => write!(f, "matrix-lang evaluation error: {msg}"),
            Self::NonFiniteOutput(msg) => write!(f, "non-finite output: {msg}"),
            Self::PlotRender(msg) => write!(f, "SVG plot render error: {msg}"),
            Self::PngEncode(msg) => write!(f, "PNG encoding error: {msg}"),
            Self::AssetDb(msg) => write!(f, "AssetDb error: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SimMatrixSweepError {}

/// Sequence of sweep values assigned to [`SimMatrixSweepSpec::param_name`].
#[derive(Debug, Clone, PartialEq)]
pub enum SweepRange {
    /// Linearly spaced values from `start` to `end` (inclusive) across `steps` points.
    Linspace {
        start: f64,
        end: f64,
        steps: usize,
    },
    /// Caller-specified explicit ordered sequence of sweep values.
    Explicit { values: Vec<f64> },
}

impl SweepRange {
    /// Validate bounds and finiteness, returning the resolved ordered sweep values.
    pub fn resolve(&self) -> Result<Vec<f64>, SimMatrixSweepError> {
        match self {
            Self::Linspace { start, end, steps } => {
                if !start.is_finite() || !end.is_finite() {
                    return Err(SimMatrixSweepError::InvalidParameter(format!(
                        "sweep linspace bounds ({start}, {end}) must be finite"
                    )));
                }
                if !(MIN_SWEEP_STEPS..=MAX_SWEEP_STEPS).contains(steps) {
                    return Err(SimMatrixSweepError::InvalidParameter(format!(
                        "sweep steps ({steps}) must be in {MIN_SWEEP_STEPS}..={MAX_SWEEP_STEPS}"
                    )));
                }
                if *start == *end {
                    return Err(SimMatrixSweepError::InvalidParameter(format!(
                        "sweep linspace start and end must differ (both {start})"
                    )));
                }
                let span = *end - *start;
                if !span.is_finite() {
                    return Err(SimMatrixSweepError::InvalidParameter(format!(
                        "sweep linspace span ({end} - {start}) overflowed"
                    )));
                }
                let denom = (*steps - 1) as f64;
                let mut out = Vec::with_capacity(*steps);
                for i in 0..*steps {
                    let v = if i + 1 == *steps {
                        *end
                    } else {
                        *start + span * (i as f64 / denom)
                    };
                    if !v.is_finite() {
                        return Err(SimMatrixSweepError::InvalidParameter(format!(
                            "sweep value at index {i} is non-finite"
                        )));
                    }
                    out.push(v);
                }
                Ok(out)
            }
            Self::Explicit { values } => {
                if !(MIN_SWEEP_STEPS..=MAX_SWEEP_STEPS).contains(&values.len()) {
                    return Err(SimMatrixSweepError::InvalidParameter(format!(
                        "explicit sweep length ({}) must be in {MIN_SWEEP_STEPS}..={MAX_SWEEP_STEPS}",
                        values.len()
                    )));
                }
                for (i, &v) in values.iter().enumerate() {
                    if !v.is_finite() {
                        return Err(SimMatrixSweepError::InvalidParameter(format!(
                            "explicit sweep value at index {i} ({v}) must be finite"
                        )));
                    }
                }
                Ok(values.clone())
            }
        }
    }
}

/// Scalar reduction applied to vector/matrix notebook outputs for sweep reporting and plotting.
///
/// For a `1x1` scalar output, every reduction except `Norm` returns that exact scalar value
/// (and `Norm` returns its absolute value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputReduction {
    First,
    Last,
    #[default]
    Mean,
    Min,
    Max,
    Norm,
    Sum,
}

impl OutputReduction {
    /// Stable lowercase identifier used in CSV/JSON reports and AssetDb metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Last => "last",
            Self::Mean => "mean",
            Self::Min => "min",
            Self::Max => "max",
            Self::Norm => "norm",
            Self::Sum => "sum",
        }
    }

    fn apply(self, data: &[f64], label: &str) -> Result<f64, SimMatrixSweepError> {
        if data.is_empty() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label} is empty"
            )));
        }
        let val = match self {
            Self::First => data[0],
            Self::Last => data[data.len() - 1],
            Self::Mean => checked_mean(data, label)?,
            Self::Min => data.iter().copied().fold(f64::INFINITY, f64::min),
            Self::Max => data.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            Self::Norm => checked_l2_norm(data, label)?,
            Self::Sum => checked_sum(data, label)?,
        };
        if !val.is_finite() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label} reduction '{}' produced non-finite value {val}",
                self.as_str()
            )));
        }
        Ok(val)
    }
}

/// Convergence and sweep trend criteria evaluated over the sweep results.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvergenceSpec {
    /// When `true`, treat the sweep parameter values as strictly decreasing grid
    /// spacing `h` (coarse to fine) and run `sim_studio::convergence::grid_convergence_index`.
    pub use_sweep_param_as_h: bool,
    /// Safety factor passed to `sim_studio::convergence::grid_convergence_index` (`[1.0, 3.0]`).
    pub gci_safety_factor: f64,
    /// Optional upper bound on the fine-grid GCI relative fraction.
    pub max_gci_fine: Option<f64>,
    /// Optional lower bound on the observed order of accuracy `p`.
    pub min_order: Option<f64>,
    /// Optional tolerance on `|asymptotic_ratio - 1.0|`.
    pub asymptotic_ratio_tol: Option<f64>,
    /// Optional upper bound on the final step's `|residual|` (or `|output_summary|` when
    /// `residual_var` is `None`).
    pub max_final_residual: Option<f64>,
    /// When `true`, verify the residual series (or `|output_summary|`) is monotonically
    /// non-increasing across the sweep.
    pub require_monotonic_residual: bool,
    /// Optional upper bound on the final consecutive relative step change
    /// `|y[n-1] - y[n-2]| / max(|y[n-1]|, 1e-12)`.
    pub max_rel_step_change: Option<f64>,
    /// Optional inclusive bounds `(min, max)` that every step's `output_summary` must lie within.
    pub output_range: Option<(f64, f64)>,
}

impl Default for ConvergenceSpec {
    fn default() -> Self {
        Self {
            use_sweep_param_as_h: false,
            gci_safety_factor: DEFAULT_GCI_SAFETY_FACTOR,
            max_gci_fine: None,
            min_order: None,
            asymptotic_ratio_tol: None,
            max_final_residual: None,
            require_monotonic_residual: false,
            max_rel_step_change: None,
            output_range: None,
        }
    }
}

/// Complete input specification for [`run_sim_matrix_sweep_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct SimMatrixSweepSpec {
    pub study_name: String,
    pub param_name: String,
    pub sweep: SweepRange,
    pub fixed_params: BTreeMap<String, f64>,
    pub script: String,
    pub output_var: String,
    pub residual_var: Option<String>,
    pub reduction: OutputReduction,
    pub max_elements: usize,
    pub plot_width: u32,
    pub plot_height: u32,
    pub convergence: ConvergenceSpec,
}

impl SimMatrixSweepSpec {
    /// Construct a sweep specification with safe defaults for reduction, budget, plot dimensions,
    /// and convergence criteria.
    #[must_use]
    pub fn new(
        study_name: impl Into<String>,
        param_name: impl Into<String>,
        sweep: SweepRange,
        script: impl Into<String>,
        output_var: impl Into<String>,
    ) -> Self {
        Self {
            study_name: study_name.into(),
            param_name: param_name.into(),
            sweep,
            fixed_params: BTreeMap::new(),
            script: script.into(),
            output_var: output_var.into(),
            residual_var: None,
            reduction: OutputReduction::Mean,
            max_elements: DEFAULT_MAX_ELEMENTS,
            plot_width: DEFAULT_PLOT_WIDTH,
            plot_height: DEFAULT_PLOT_HEIGHT,
            convergence: ConvergenceSpec::default(),
        }
    }
}

/// Evaluated metrics captured for one step of the parameter sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepStepResult {
    pub step_index: usize,
    pub param_value: f64,
    pub output_summary: f64,
    pub output_rows: usize,
    pub output_cols: usize,
    pub output_min: f64,
    pub output_max: f64,
    pub output_mean: f64,
    pub output_norm: f64,
    pub residual: Option<f64>,
}

/// Aggregate summary statistics computed across all sweep steps.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepSummaryStats {
    pub step_count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub l2_norm: f64,
    pub residual_min: Option<f64>,
    pub residual_max: Option<f64>,
    pub residual_mean: Option<f64>,
    pub final_residual: Option<f64>,
}

/// Result of a single convergence or sweep trend check.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvergenceCheck {
    pub name: String,
    pub passed: bool,
    pub actual: Option<f64>,
    pub limit: Option<f64>,
    pub detail: String,
}

/// Aggregate convergence evaluation combining `sim_studio::convergence` GCI and trend checks.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvergenceReport {
    pub passed: bool,
    pub gci: Option<GciReport>,
    pub gci_error: Option<String>,
    pub checks: Vec<ConvergenceCheck>,
}

/// Reference to a generated artifact written to disk and registered in `AssetDb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRef {
    pub path: PathBuf,
    pub uri: String,
    pub asset_id: AssetId,
    pub sha256: String,
    pub size_bytes: usize,
}

/// Structured result returned by [`run_sim_matrix_sweep_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct SimMatrixSweepReport {
    pub study_name: String,
    pub param_name: String,
    pub output_var: String,
    pub residual_var: Option<String>,
    pub reduction: OutputReduction,
    pub steps: Vec<SweepStepResult>,
    pub stats: SweepSummaryStats,
    pub convergence: ConvergenceReport,
    pub csv: ArtifactRef,
    pub plot_svg: ArtifactRef,
    pub plot_png: ArtifactRef,
    pub report_json: ArtifactRef,
    pub report_json_text: String,
    pub plot_svg_text: String,
}

/// AssetDb URI prefix for a given validated study name.
#[must_use]
pub fn study_uri_prefix(study_name: &str) -> String {
    format!("{SWEEP_URI_PREFIX}/{study_name}")
}

/// Validate that `study_name` is safe for both AssetDb URIs and cross-platform filenames.
pub fn validate_study_name(name: &str) -> Result<(), SimMatrixSweepError> {
    if name.is_empty() || name.len() > MAX_STUDY_NAME_LEN {
        return Err(SimMatrixSweepError::InvalidStudyName(format!(
            "length {} must be in 1..={MAX_STUDY_NAME_LEN}",
            name.len()
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(SimMatrixSweepError::InvalidStudyName(
            "study name must not contain control characters".to_string(),
        ));
    }
    if Path::new(name).is_absolute()
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
    {
        return Err(SimMatrixSweepError::InvalidStudyName(format!(
            "study name '{name}' must not be absolute, start/end with '.', or contain '..'"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(SimMatrixSweepError::InvalidStudyName(format!(
            "study name '{name}' must use only ASCII letters, digits, '_', '-', or '.'"
        )));
    }
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    let is_reserved_windows_name = matches!(
        upper.as_str(),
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
    );
    if is_reserved_windows_name {
        return Err(SimMatrixSweepError::InvalidStudyName(format!(
            "study name '{name}' uses a reserved device name"
        )));
    }
    Ok(())
}

/// Validate a `matrix-lang` variable identifier (non-builtin, non-`pi`, bounded length).
fn validate_identifier(name: &str, label: &str) -> Result<(), SimMatrixSweepError> {
    if name.is_empty() || name.len() > MAX_PARAM_NAME_LEN {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "{label} length {} must be in 1..={MAX_PARAM_NAME_LEN}",
            name.len()
        )));
    }
    let valid_chars = name
        .bytes()
        .enumerate()
        .all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic() || b == b'_'
            } else {
                b.is_ascii_alphanumeric() || b == b'_'
            }
        });
    if !valid_chars || name == "pi" || eval::is_builtin(name) {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "{label} '{name}' is not a valid matrix-lang variable identifier"
        )));
    }
    Ok(())
}

fn validate_out_dir(out_dir: &Path) -> Result<(), SimMatrixSweepError> {
    if out_dir.as_os_str().is_empty() {
        return Err(SimMatrixSweepError::InvalidOutputPath(
            "output directory path must not be empty".to_string(),
        ));
    }
    let text = out_dir.to_string_lossy();
    if text.chars().any(char::is_control) {
        return Err(SimMatrixSweepError::InvalidOutputPath(
            "output directory path must not contain control characters".to_string(),
        ));
    }
    for component in out_dir.components() {
        if matches!(component, Component::ParentDir) {
            return Err(SimMatrixSweepError::InvalidOutputPath(
                "output directory path must not contain '..' traversal".to_string(),
            ));
        }
    }
    match fs::symlink_metadata(out_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SimMatrixSweepError::InvalidOutputPath(format!(
                    "output directory '{}' must not be a symlink",
                    out_dir.display()
                )));
            }
            if !meta.file_type().is_dir() {
                return Err(SimMatrixSweepError::InvalidOutputPath(format!(
                    "output path '{}' exists and is not a directory",
                    out_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(SimMatrixSweepError::Io(format!(
                "failed to stat output directory '{}': {err}",
                out_dir.display()
            )));
        }
    }
    Ok(())
}

fn safe_artifact_path(out_dir: &Path, filename: &str) -> Result<PathBuf, SimMatrixSweepError> {
    if filename.is_empty()
        || filename.chars().any(char::is_control)
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains(':')
        || filename.contains("..")
        || Path::new(filename).is_absolute()
    {
        return Err(SimMatrixSweepError::InvalidOutputPath(format!(
            "unsafe artifact filename '{filename}'"
        )));
    }
    let mut comps = Path::new(filename).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(SimMatrixSweepError::InvalidOutputPath(format!(
                "artifact filename '{filename}' must be a single path component"
            )));
        }
    }
    let joined = out_dir.join(filename);
    if joined.parent() != Some(out_dir) {
        return Err(SimMatrixSweepError::InvalidOutputPath(format!(
            "artifact path '{filename}' escapes output directory"
        )));
    }
    Ok(joined)
}

fn validate_optional_non_negative(
    label: &str,
    value: Option<f64>,
) -> Result<(), SimMatrixSweepError> {
    if let Some(v) = value
        && (!v.is_finite() || v < 0.0)
    {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "{label} ({v}) must be finite and >= 0"
        )));
    }
    Ok(())
}

fn validate_optional_positive(label: &str, value: Option<f64>) -> Result<(), SimMatrixSweepError> {
    if let Some(v) = value
        && (!v.is_finite() || v <= 0.0)
    {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "{label} ({v}) must be finite and > 0"
        )));
    }
    Ok(())
}

fn validate_spec(
    spec: &SimMatrixSweepSpec,
    out_dir: &Path,
) -> Result<Vec<f64>, SimMatrixSweepError> {
    validate_study_name(&spec.study_name)?;
    validate_out_dir(out_dir)?;
    validate_identifier(&spec.param_name, "param_name")?;
    validate_identifier(&spec.output_var, "output_var")?;
    if let Some(ref res_var) = spec.residual_var {
        validate_identifier(res_var, "residual_var")?;
    }

    if spec.fixed_params.len() > MAX_FIXED_PARAMS {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "fixed_params count ({}) exceeds maximum {MAX_FIXED_PARAMS}",
            spec.fixed_params.len()
        )));
    }
    for (name, &value) in &spec.fixed_params {
        validate_identifier(name, "fixed_params key")?;
        if name == &spec.param_name {
            return Err(SimMatrixSweepError::InvalidParameter(format!(
                "fixed_params must not duplicate sweep param_name '{name}'"
            )));
        }
        if !value.is_finite() {
            return Err(SimMatrixSweepError::InvalidParameter(format!(
                "fixed_params['{name}'] ({value}) must be finite"
            )));
        }
    }

    if spec.script.len() > MAX_SCRIPT_BYTES {
        return Err(SimMatrixSweepError::InvalidScript(format!(
            "script length {} bytes exceeds maximum {MAX_SCRIPT_BYTES}",
            spec.script.len()
        )));
    }
    if spec.script.contains('\0') {
        return Err(SimMatrixSweepError::InvalidScript(
            "script must not contain NUL bytes".to_string(),
        ));
    }
    if eval::statements(&spec.script).next().is_none() {
        return Err(SimMatrixSweepError::InvalidScript(
            "script must contain at least one statement".to_string(),
        ));
    }

    if spec.max_elements == 0 || spec.max_elements > MAX_ELEMENTS {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "max_elements ({}) must be in 1..={MAX_ELEMENTS}",
            spec.max_elements
        )));
    }
    let injected_count = spec.fixed_params.len().saturating_add(1);
    if injected_count > spec.max_elements {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "injected parameter count ({injected_count}) exceeds max_elements ({})",
            spec.max_elements
        )));
    }

    if !(MIN_PLOT_DIM..=MAX_PLOT_DIM).contains(&spec.plot_width)
        || !(MIN_PLOT_DIM..=MAX_PLOT_DIM).contains(&spec.plot_height)
    {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "plot dimensions ({}x{}) must be in {MIN_PLOT_DIM}..={MAX_PLOT_DIM}",
            spec.plot_width, spec.plot_height
        )));
    }

    let c = &spec.convergence;
    if !c.gci_safety_factor.is_finite() || !(1.0..=3.0).contains(&c.gci_safety_factor) {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "gci_safety_factor ({}) must be finite and in [1.0, 3.0]",
            c.gci_safety_factor
        )));
    }
    validate_optional_non_negative("max_gci_fine", c.max_gci_fine)?;
    validate_optional_positive("min_order", c.min_order)?;
    validate_optional_non_negative("asymptotic_ratio_tol", c.asymptotic_ratio_tol)?;
    validate_optional_non_negative("max_final_residual", c.max_final_residual)?;
    validate_optional_non_negative("max_rel_step_change", c.max_rel_step_change)?;
    if let Some((lo, hi)) = c.output_range
        && (!lo.is_finite() || !hi.is_finite() || lo > hi)
    {
        return Err(SimMatrixSweepError::InvalidParameter(format!(
            "output_range ({lo}, {hi}) must be finite with min <= max"
        )));
    }

    let sweep_values = spec.sweep.resolve()?;
    Ok(sweep_values)
}

fn checked_sum(values: &[f64], label: &str) -> Result<f64, SimMatrixSweepError> {
    let mut acc = 0.0_f64;
    for (i, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label}[{i}] is non-finite ({v})"
            )));
        }
        acc += v;
        if !acc.is_finite() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label} sum overflowed at index {i}"
            )));
        }
    }
    Ok(acc)
}

fn checked_mean(values: &[f64], label: &str) -> Result<f64, SimMatrixSweepError> {
    if values.is_empty() {
        return Err(SimMatrixSweepError::NonFiniteOutput(format!(
            "{label} is empty"
        )));
    }
    let inv_n = 1.0 / (values.len() as f64);
    let mut sum = 0.0_f64;
    let mut direct_overflow = false;
    for (i, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label}[{i}] is non-finite ({v})"
            )));
        }
        sum += v;
        if !sum.is_finite() {
            direct_overflow = true;
        }
    }
    let mean = if direct_overflow {
        let mut scaled = 0.0_f64;
        for &v in values {
            scaled += v * inv_n;
        }
        scaled
    } else {
        sum * inv_n
    };
    if !mean.is_finite() {
        return Err(SimMatrixSweepError::NonFiniteOutput(format!(
            "{label} mean overflowed"
        )));
    }
    Ok(mean)
}

fn checked_l2_norm(values: &[f64], label: &str) -> Result<f64, SimMatrixSweepError> {
    let mut scale = 0.0_f64;
    let mut ssq = 1.0_f64;
    for (i, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                "{label}[{i}] is non-finite ({v})"
            )));
        }
        let a = v.abs();
        if a == 0.0 {
            continue;
        }
        if scale < a {
            let r = scale / a;
            ssq = 1.0 + ssq * r * r;
            scale = a;
        } else {
            let r = a / scale;
            ssq += r * r;
        }
    }
    let norm = scale * ssq.sqrt();
    if !norm.is_finite() {
        return Err(SimMatrixSweepError::NonFiniteOutput(format!(
            "{label} L2 norm overflowed"
        )));
    }
    Ok(norm)
}

fn validate_matrix_output<'a>(
    nb: &'a Notebook,
    var_name: &str,
    step_index: usize,
) -> Result<&'a Matrix, SimMatrixSweepError> {
    let m = nb.vars.get(var_name).ok_or_else(|| {
        SimMatrixSweepError::Eval(format!(
            "step {step_index}: output variable '{var_name}' was not defined by script"
        ))
    })?;
    if m.rows == 0 || m.cols == 0 || m.rows.checked_mul(m.cols) != Some(m.data.len()) {
        return Err(SimMatrixSweepError::NonFiniteOutput(format!(
            "step {step_index}: variable '{var_name}' has inconsistent shape {}x{} (len {})",
            m.rows,
            m.cols,
            m.data.len()
        )));
    }
    if let Some((i, &bad)) = m.data.iter().enumerate().find(|(_, v)| !v.is_finite()) {
        return Err(SimMatrixSweepError::NonFiniteOutput(format!(
            "step {step_index}: variable '{var_name}'[{i}] is non-finite ({bad})"
        )));
    }
    Ok(m)
}

fn execute_sweep(
    spec: &SimMatrixSweepSpec,
    sweep_values: &[f64],
) -> Result<Vec<SweepStepResult>, SimMatrixSweepError> {
    let mut steps = Vec::with_capacity(sweep_values.len());
    for (step_index, &param_value) in sweep_values.iter().enumerate() {
        let mut nb = Notebook::new(spec.max_elements);
        for (name, &val) in &spec.fixed_params {
            nb.vars.insert(name.clone(), Matrix::scalar(val));
        }
        nb.vars
            .insert(spec.param_name.clone(), Matrix::scalar(param_value));

        nb.run_cell(&spec.script).map_err(|err| {
            SimMatrixSweepError::Eval(format!(
                "step {step_index} ({}={param_value:e}): {err}",
                spec.param_name
            ))
        })?;

        let out_mat = validate_matrix_output(&nb, &spec.output_var, step_index)?;
        let out_label = format!("step {step_index} '{}'", spec.output_var);
        let output_summary = spec.reduction.apply(&out_mat.data, &out_label)?;
        let output_min = out_mat.data.iter().copied().fold(f64::INFINITY, f64::min);
        let output_max = out_mat
            .data
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let output_mean = checked_mean(&out_mat.data, &out_label)?;
        let output_norm = checked_l2_norm(&out_mat.data, &out_label)?;

        let residual = match &spec.residual_var {
            Some(res_var) => {
                let res_mat = validate_matrix_output(&nb, res_var, step_index)?;
                let res_label = format!("step {step_index} '{res_var}'");
                let val = if res_mat.is_scalar() {
                    res_mat.data[0]
                } else {
                    checked_l2_norm(&res_mat.data, &res_label)?
                };
                if !val.is_finite() {
                    return Err(SimMatrixSweepError::NonFiniteOutput(format!(
                        "{res_label} produced non-finite value {val}"
                    )));
                }
                Some(val)
            }
            None => None,
        };

        steps.push(SweepStepResult {
            step_index,
            param_value,
            output_summary,
            output_rows: out_mat.rows,
            output_cols: out_mat.cols,
            output_min,
            output_max,
            output_mean,
            output_norm,
            residual,
        });
    }
    Ok(steps)
}

fn compute_summary_stats(steps: &[SweepStepResult]) -> Result<SweepSummaryStats, SimMatrixSweepError> {
    let summaries: Vec<f64> = steps.iter().map(|s| s.output_summary).collect();
    let min = summaries.iter().copied().fold(f64::INFINITY, f64::min);
    let max = summaries
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let mean = checked_mean(&summaries, "sweep output_summary")?;
    let l2_norm = checked_l2_norm(&summaries, "sweep output_summary")?;

    let residuals: Vec<f64> = steps.iter().filter_map(|s| s.residual).collect();
    let (residual_min, residual_max, residual_mean, final_residual) = if residuals.len() == steps.len()
    {
        (
            Some(residuals.iter().copied().fold(f64::INFINITY, f64::min)),
            Some(
                residuals
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max),
            ),
            Some(checked_mean(&residuals, "sweep residual")?),
            residuals.last().copied(),
        )
    } else {
        (None, None, None, None)
    };

    Ok(SweepSummaryStats {
        step_count: steps.len(),
        min,
        max,
        mean,
        l2_norm,
        residual_min,
        residual_max,
        residual_mean,
        final_residual,
    })
}

fn evaluate_convergence(
    spec: &ConvergenceSpec,
    steps: &[SweepStepResult],
    stats: &SweepSummaryStats,
) -> ConvergenceReport {
    let mut checks = Vec::new();
    let mut gci = None;
    let mut gci_error = None;

    if spec.use_sweep_param_as_h {
        let levels: Vec<RefinementLevel> = steps
            .iter()
            .map(|s| RefinementLevel {
                h: s.param_value,
                value: s.output_summary,
            })
            .collect();
        match grid_convergence_index(&levels, spec.gci_safety_factor) {
            Ok(report) => {
                gci = Some(report);
                checks.push(ConvergenceCheck {
                    name: "gci_computation".to_string(),
                    passed: true,
                    actual: Some(report.gci_fine),
                    limit: None,
                    detail: format!(
                        "order={:.4}, extrapolated={:.6e}, gci_fine={:.6e}, asymptotic_ratio={:.4}",
                        report.order, report.extrapolated, report.gci_fine, report.asymptotic_ratio
                    ),
                });
            }
            Err(err) => {
                let msg = err.to_string();
                gci_error = Some(msg.clone());
                checks.push(ConvergenceCheck {
                    name: "gci_computation".to_string(),
                    passed: false,
                    actual: None,
                    limit: None,
                    detail: msg,
                });
            }
        }
    }

    if let Some(limit) = spec.max_gci_fine {
        let (passed, actual, detail) = match gci {
            Some(r) if r.gci_fine <= limit => (
                true,
                Some(r.gci_fine),
                format!("gci_fine {:.6e} <= {limit:.6e}", r.gci_fine),
            ),
            Some(r) => (
                false,
                Some(r.gci_fine),
                format!("gci_fine {:.6e} exceeds {limit:.6e}", r.gci_fine),
            ),
            None => (
                false,
                None,
                "GCI was not computed (enable use_sweep_param_as_h with valid refinement levels)"
                    .to_string(),
            ),
        };
        checks.push(ConvergenceCheck {
            name: "max_gci_fine".to_string(),
            passed,
            actual,
            limit: Some(limit),
            detail,
        });
    }

    if let Some(limit) = spec.min_order {
        let (passed, actual, detail) = match gci {
            Some(r) if r.order >= limit => (
                true,
                Some(r.order),
                format!("observed order {:.4} >= {limit:.4}", r.order),
            ),
            Some(r) => (
                false,
                Some(r.order),
                format!("observed order {:.4} below {limit:.4}", r.order),
            ),
            None => (
                false,
                None,
                "observed order unavailable (GCI was not computed)".to_string(),
            ),
        };
        checks.push(ConvergenceCheck {
            name: "min_order".to_string(),
            passed,
            actual,
            limit: Some(limit),
            detail,
        });
    }

    if let Some(tol) = spec.asymptotic_ratio_tol {
        let (passed, actual, detail) = match gci {
            Some(r) => {
                let err = (r.asymptotic_ratio - 1.0).abs();
                let ok = err.is_finite() && err <= tol;
                (
                    ok,
                    Some(err),
                    format!(
                        "|asymptotic_ratio - 1| = {err:.6} {} {tol:.6} (ratio={:.6})",
                        if ok { "<=" } else { "exceeds" },
                        r.asymptotic_ratio
                    ),
                )
            }
            None => (
                false,
                None,
                "asymptotic ratio unavailable (GCI was not computed)".to_string(),
            ),
        };
        checks.push(ConvergenceCheck {
            name: "asymptotic_ratio_tol".to_string(),
            passed,
            actual,
            limit: Some(tol),
            detail,
        });
    }

    let residual_series: Vec<f64> = if steps.iter().all(|s| s.residual.is_some()) {
        steps
            .iter()
            .filter_map(|s| s.residual.map(f64::abs))
            .collect()
    } else {
        steps.iter().map(|s| s.output_summary.abs()).collect()
    };

    if let Some(limit) = spec.max_final_residual {
        let actual = residual_series.last().copied().unwrap_or(f64::NAN);
        let passed = actual.is_finite() && actual <= limit;
        checks.push(ConvergenceCheck {
            name: "max_final_residual".to_string(),
            passed,
            actual: Some(actual),
            limit: Some(limit),
            detail: format!(
                "final |residual| {actual:.6e} {} {limit:.6e}",
                if passed { "<=" } else { "exceeds" }
            ),
        });
    }

    if spec.require_monotonic_residual {
        let mut first_violation = None;
        for w in residual_series.windows(2).enumerate() {
            let (idx, pair) = w;
            let tol = 1e-12 * pair[0].max(1.0);
            if pair[1] > pair[0] + tol {
                first_violation = Some((idx + 1, pair[0], pair[1]));
                break;
            }
        }
        let (passed, detail) = match first_violation {
            None => (
                true,
                format!(
                    "residual sequence is monotonically non-increasing across {} steps",
                    residual_series.len()
                ),
            ),
            Some((step, prev, curr)) => (
                false,
                format!("residual increased at step {step}: {prev:.6e} -> {curr:.6e}"),
            ),
        };
        checks.push(ConvergenceCheck {
            name: "monotonic_residual".to_string(),
            passed,
            actual: residual_series.last().copied(),
            limit: None,
            detail,
        });
    }

    if let Some(limit) = spec.max_rel_step_change {
        let n = steps.len();
        let prev = steps[n - 2].output_summary;
        let curr = steps[n - 1].output_summary;
        let denom = curr.abs().max(1e-12);
        let rel = (curr - prev).abs() / denom;
        let passed = rel.is_finite() && rel <= limit;
        checks.push(ConvergenceCheck {
            name: "max_rel_step_change".to_string(),
            passed,
            actual: Some(rel),
            limit: Some(limit),
            detail: format!(
                "final relative step change {rel:.6e} {} {limit:.6e}",
                if passed { "<=" } else { "exceeds" }
            ),
        });
    }

    if let Some((lo, hi)) = spec.output_range {
        let passed = stats.min >= lo && stats.max <= hi;
        checks.push(ConvergenceCheck {
            name: "output_range".to_string(),
            passed,
            actual: Some(if stats.min < lo { stats.min } else { stats.max }),
            limit: Some(if stats.min < lo { lo } else { hi }),
            detail: format!(
                "output range [{:.6e}, {:.6e}] {} [{lo:.6e}, {hi:.6e}]",
                stats.min,
                stats.max,
                if passed { "within" } else { "outside" }
            ),
        });
    }

    let passed = checks.iter().all(|c| c.passed);
    ConvergenceReport {
        passed,
        gci,
        gci_error,
        checks,
    }
}

/// Deterministic shortest round-trip scientific notation for CSV cells.
fn fmt_csv_f64(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        format!("{v:e}")
    }
}

/// Deterministic RFC 8259 JSON number token (`null` if non-finite).
fn fmt_json_f64(v: f64) -> String {
    if !v.is_finite() {
        "null".to_string()
    } else if v == 0.0 {
        "0.0".to_string()
    } else if v.abs() >= 1e-4 && v.abs() < 1e7 {
        let s = format!("{v}");
        if s.contains('.') {
            s
        } else {
            format!("{s}.0")
        }
    } else {
        format!("{v:e}")
    }
}

fn fmt_json_opt_f64(v: Option<f64>) -> String {
    match v {
        Some(x) => fmt_json_f64(x),
        None => "null".to_string(),
    }
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn build_csv(spec: &SimMatrixSweepSpec, steps: &[SweepStepResult]) -> String {
    let mut csv = String::from(
        "step_index,param_name,param_value,output_summary,output_rows,output_cols,output_min,output_max,output_mean,output_norm,residual\n",
    );
    for s in steps {
        let res_str = s.residual.map_or_else(String::new, fmt_csv_f64);
        let _ = writeln!(
            csv,
            "{},{},{},{},{},{},{},{},{},{},{}",
            s.step_index,
            spec.param_name,
            fmt_csv_f64(s.param_value),
            fmt_csv_f64(s.output_summary),
            s.output_rows,
            s.output_cols,
            fmt_csv_f64(s.output_min),
            fmt_csv_f64(s.output_max),
            fmt_csv_f64(s.output_mean),
            fmt_csv_f64(s.output_norm),
            res_str
        );
    }
    csv
}

#[allow(clippy::too_many_arguments)]
fn build_report_json(
    spec: &SimMatrixSweepSpec,
    steps: &[SweepStepResult],
    stats: &SweepSummaryStats,
    convergence: &ConvergenceReport,
    csv_sha256: &str,
    svg_sha256: &str,
    png_sha256: &str,
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": \"{SIM_MATRIX_SWEEP_SCHEMA}\",");
    let _ = writeln!(
        o,
        "  \"study_name\": \"{}\",",
        json_escape(&spec.study_name)
    );
    let _ = writeln!(
        o,
        "  \"param_name\": \"{}\",",
        json_escape(&spec.param_name)
    );
    let _ = writeln!(
        o,
        "  \"output_var\": \"{}\",",
        json_escape(&spec.output_var)
    );
    match &spec.residual_var {
        Some(rv) => {
            let _ = writeln!(o, "  \"residual_var\": \"{}\",", json_escape(rv));
        }
        None => {
            let _ = writeln!(o, "  \"residual_var\": null,");
        }
    }
    let _ = writeln!(o, "  \"reduction\": \"{}\",", spec.reduction.as_str());
    let _ = writeln!(o, "  \"step_count\": {},", stats.step_count);
    let _ = writeln!(o, "  \"stats\": {{");
    let _ = writeln!(o, "    \"min\": {},", fmt_json_f64(stats.min));
    let _ = writeln!(o, "    \"max\": {},", fmt_json_f64(stats.max));
    let _ = writeln!(o, "    \"mean\": {},", fmt_json_f64(stats.mean));
    let _ = writeln!(o, "    \"l2_norm\": {},", fmt_json_f64(stats.l2_norm));
    let _ = writeln!(
        o,
        "    \"residual_min\": {},",
        fmt_json_opt_f64(stats.residual_min)
    );
    let _ = writeln!(
        o,
        "    \"residual_max\": {},",
        fmt_json_opt_f64(stats.residual_max)
    );
    let _ = writeln!(
        o,
        "    \"residual_mean\": {},",
        fmt_json_opt_f64(stats.residual_mean)
    );
    let _ = writeln!(
        o,
        "    \"final_residual\": {}",
        fmt_json_opt_f64(stats.final_residual)
    );
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"convergence\": {{");
    let _ = writeln!(o, "    \"passed\": {},", convergence.passed);
    if let Some(gci) = convergence.gci {
        let _ = writeln!(o, "    \"gci\": {{");
        let _ = writeln!(o, "      \"order\": {},", fmt_json_f64(gci.order));
        let _ = writeln!(
            o,
            "      \"extrapolated\": {},",
            fmt_json_f64(gci.extrapolated)
        );
        let _ = writeln!(o, "      \"gci_fine\": {},", fmt_json_f64(gci.gci_fine));
        let _ = writeln!(
            o,
            "      \"gci_coarse\": {},",
            fmt_json_f64(gci.gci_coarse)
        );
        let _ = writeln!(
            o,
            "      \"asymptotic_ratio\": {}",
            fmt_json_f64(gci.asymptotic_ratio)
        );
        let _ = writeln!(o, "    }},");
    } else {
        let _ = writeln!(o, "    \"gci\": null,");
    }
    match &convergence.gci_error {
        Some(err) => {
            let _ = writeln!(o, "    \"gci_error\": \"{}\",", json_escape(err));
        }
        None => {
            let _ = writeln!(o, "    \"gci_error\": null,");
        }
    }
    let _ = writeln!(o, "    \"checks\": [");
    for (idx, chk) in convergence.checks.iter().enumerate() {
        let comma = if idx + 1 < convergence.checks.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(
            o,
            "      {{\"name\": \"{}\", \"passed\": {}, \"actual\": {}, \"limit\": {}, \"detail\": \"{}\"}}{comma}",
            json_escape(&chk.name),
            chk.passed,
            fmt_json_opt_f64(chk.actual),
            fmt_json_opt_f64(chk.limit),
            json_escape(&chk.detail)
        );
    }
    let _ = writeln!(o, "    ]");
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"steps\": [");
    for (idx, s) in steps.iter().enumerate() {
        let comma = if idx + 1 < steps.len() { "," } else { "" };
        let _ = writeln!(
            o,
            "    {{\"step_index\": {}, \"param_value\": {}, \"output_summary\": {}, \"output_rows\": {}, \"output_cols\": {}, \"output_min\": {}, \"output_max\": {}, \"output_mean\": {}, \"output_norm\": {}, \"residual\": {}}}{comma}",
            s.step_index,
            fmt_json_f64(s.param_value),
            fmt_json_f64(s.output_summary),
            s.output_rows,
            s.output_cols,
            fmt_json_f64(s.output_min),
            fmt_json_f64(s.output_max),
            fmt_json_f64(s.output_mean),
            fmt_json_f64(s.output_norm),
            fmt_json_opt_f64(s.residual)
        );
    }
    let _ = writeln!(o, "  ],");
    let _ = writeln!(o, "  \"artifacts\": {{");
    let _ = writeln!(o, "    \"csv_sha256\": \"{csv_sha256}\",");
    let _ = writeln!(o, "    \"svg_sha256\": \"{svg_sha256}\",");
    let _ = writeln!(o, "    \"png_sha256\": \"{png_sha256}\",");
    let _ = writeln!(o, "    \"plot_width\": {},", spec.plot_width);
    let _ = writeln!(o, "    \"plot_height\": {}", spec.plot_height);
    let _ = writeln!(o, "  }}");
    o.push_str("}\n");
    o
}

fn render_plot_svg_and_png(
    values: &[f64],
    width: u32,
    height: u32,
) -> Result<(String, Vec<u8>), SimMatrixSweepError> {
    let svg = render_svg_line_plot(values, width as usize, height as usize);
    let scene = vector2d::svg::parse_svg(&svg)
        .map_err(|err| SimMatrixSweepError::PlotRender(format!("parse_svg: {err:?}")))?;
    let image = vector2d::render::render(&scene, width, height)
        .map_err(|err| SimMatrixSweepError::PlotRender(format!("render: {err:?}")))?;
    let png = mediaio::export_rgba_png_bytes(image.width, image.height, &image.data)
        .map_err(SimMatrixSweepError::PngEncode)?;
    Ok((svg, png))
}

struct WriteRollbackGuard<'a> {
    backups: Vec<(&'a Path, Option<Vec<u8>>)>,
    committed: bool,
}

impl WriteRollbackGuard<'_> {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for WriteRollbackGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for (path, prev) in self.backups.drain(..).rev() {
            match prev {
                Some(bytes) => {
                    let _ = fs::write(path, bytes);
                }
                None => {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

fn write_artifacts_atomic<'a>(
    out_dir: &Path,
    files: &[(&'a Path, &[u8])],
) -> Result<WriteRollbackGuard<'a>, SimMatrixSweepError> {
    fs::create_dir_all(out_dir).map_err(|err| {
        SimMatrixSweepError::Io(format!(
            "failed to create output dir '{}': {err}",
            out_dir.display()
        ))
    })?;
    // Re-check after create_dir_all so a raced symlink is rejected before any write.
    validate_out_dir(out_dir)?;

    let mut backups: Vec<(&'a Path, Option<Vec<u8>>)> = Vec::with_capacity(files.len());
    for &(path, _) in files {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SimMatrixSweepError::InvalidOutputPath(format!(
                        "refusing to overwrite symlink '{}'",
                        path.display()
                    )));
                }
                if !meta.file_type().is_file() {
                    return Err(SimMatrixSweepError::InvalidOutputPath(format!(
                        "output target '{}' exists and is not a regular file",
                        path.display()
                    )));
                }
                let prev = fs::read(path).map_err(|err| {
                    SimMatrixSweepError::Io(format!(
                        "failed to snapshot existing '{}': {err}",
                        path.display()
                    ))
                })?;
                backups.push((path, Some(prev)));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                backups.push((path, None));
            }
            Err(err) => {
                return Err(SimMatrixSweepError::Io(format!(
                    "failed to stat '{}': {err}",
                    path.display()
                )));
            }
        }
    }

    let pid = std::process::id();
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut staged: Vec<(PathBuf, &'a Path)> = Vec::with_capacity(files.len());

    for (i, &(final_path, bytes)) in files.iter().enumerate() {
        let mut tmp_name = final_path
            .file_name()
            .ok_or_else(|| {
                SimMatrixSweepError::InvalidOutputPath(format!(
                    "artifact path '{}' missing filename",
                    final_path.display()
                ))
            })?
            .to_os_string();
        tmp_name.push(format!(".tmp.{pid}.{seq}.{i}"));
        let tmp_path = out_dir.join(tmp_name);

        let write_result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            });
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            for (prev_tmp, _) in staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(SimMatrixSweepError::Io(format!(
                "failed to stage '{}': {err}",
                tmp_path.display()
            )));
        }
        staged.push((tmp_path, final_path));
    }

    let mut applied_backups: Vec<(&'a Path, Option<Vec<u8>>)> = Vec::with_capacity(files.len());
    let mut iter = staged.into_iter().zip(backups);
    while let Some(((tmp_path, final_path), backup)) = iter.next() {
        if let Err(err) = fs::rename(&tmp_path, final_path) {
            let _ = fs::remove_file(&tmp_path);
            for ((rem_tmp, _), _) in iter {
                let _ = fs::remove_file(rem_tmp);
            }
            let guard = WriteRollbackGuard {
                backups: applied_backups,
                committed: false,
            };
            drop(guard);
            return Err(SimMatrixSweepError::Io(format!(
                "failed to commit '{}': {err}",
                final_path.display()
            )));
        }
        applied_backups.push(backup);
    }

    Ok(WriteRollbackGuard {
        backups: applied_backups,
        committed: false,
    })
}

struct DbRecordSnapshot {
    uri: String,
    previous: Option<(AssetKind, Vec<u8>, BTreeMap<String, String>)>,
}

fn rollback_db_entries(
    db: &mut AssetDb,
    snapshots: Vec<DbRecordSnapshot>,
    added_edges: &[(AssetId, AssetId)],
) {
    for &(dep, on) in added_edges {
        let _ = db.remove_dependency(dep, on);
    }
    for snap in snapshots {
        if let Some((kind, payload, metadata)) = snap.previous {
            db.upsert(snap.uri, kind, payload, metadata);
        } else {
            let _ = db.remove_by_uri(&snap.uri);
        }
    }
}

/// Run the Sim Matrix-Lang Parameter Sweep <-> Sim Studio Report Bridge.
///
/// Validates all inputs fail-closed before executing any script, runs the
/// parameterized sweep across `matrix_lang::Notebook`, evaluates convergence and
/// sweep trend checks (including `sim_studio::convergence::grid_convergence_index`
/// when configured), emits deterministic CSV, SVG, PNG, and JSON artifacts with
/// atomic writes and rollback on error, and registers all artifacts with
/// dependency edges in `db`.
pub fn run_sim_matrix_sweep_bridge(
    spec: &SimMatrixSweepSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<SimMatrixSweepReport, SimMatrixSweepError> {
    let sweep_values = validate_spec(spec, out_dir)?;
    let steps = execute_sweep(spec, &sweep_values)?;
    let stats = compute_summary_stats(&steps)?;
    let convergence = evaluate_convergence(&spec.convergence, &steps, &stats);

    let plot_values: Vec<f64> = steps.iter().map(|s| s.output_summary).collect();
    let (plot_svg_text, png_bytes) =
        render_plot_svg_and_png(&plot_values, spec.plot_width, spec.plot_height)?;
    let csv_text = build_csv(spec, &steps);

    let csv_bytes = csv_text.as_bytes();
    let svg_bytes = plot_svg_text.as_bytes();
    let csv_sha256 = sha256_hex(csv_bytes);
    let svg_sha256 = sha256_hex(svg_bytes);
    let png_sha256 = sha256_hex(&png_bytes);

    let report_json_text = build_report_json(
        spec,
        &steps,
        &stats,
        &convergence,
        &csv_sha256,
        &svg_sha256,
        &png_sha256,
    );
    let json_bytes = report_json_text.as_bytes();
    let json_sha256 = sha256_hex(json_bytes);

    let csv_path = safe_artifact_path(out_dir, &format!("{}.sweep.csv", spec.study_name))?;
    let svg_path = safe_artifact_path(out_dir, &format!("{}.plot.svg", spec.study_name))?;
    let png_path = safe_artifact_path(out_dir, &format!("{}.plot.png", spec.study_name))?;
    let json_path = safe_artifact_path(out_dir, &format!("{}.report.json", spec.study_name))?;

    let write_guard = write_artifacts_atomic(
        out_dir,
        &[
            (&csv_path, csv_bytes),
            (&svg_path, svg_bytes),
            (&png_path, &png_bytes),
            (&json_path, json_bytes),
        ],
    )?;

    let prefix = study_uri_prefix(&spec.study_name);
    let csv_uri = format!("{prefix}/sweep.csv");
    let svg_uri = format!("{prefix}/plot.svg");
    let png_uri = format!("{prefix}/plot.png");
    let json_uri = format!("{prefix}/report.json");

    let all_uris = [
        csv_uri.as_str(),
        svg_uri.as_str(),
        png_uri.as_str(),
        json_uri.as_str(),
    ];
    let previous_records: Vec<DbRecordSnapshot> = all_uris
        .iter()
        .map(|uri| DbRecordSnapshot {
            uri: (*uri).to_string(),
            previous: db
                .get_by_uri(uri)
                .map(|r| (r.kind, r.payload.as_ref().clone(), r.metadata.clone())),
        })
        .collect();

    let base_meta = |format: &str| {
        let mut m = BTreeMap::new();
        m.insert("format".to_string(), format.to_string());
        m.insert("study".to_string(), spec.study_name.clone());
        m.insert("param_name".to_string(), spec.param_name.clone());
        m.insert("output_var".to_string(), spec.output_var.clone());
        m.insert("reduction".to_string(), spec.reduction.as_str().to_string());
        m.insert(
            "convergence_passed".to_string(),
            convergence.passed.to_string(),
        );
        m
    };

    let mut csv_meta = base_meta("csv");
    csv_meta.insert("step_count".to_string(), steps.len().to_string());
    csv_meta.insert("sha256".to_string(), csv_sha256.clone());
    let csv_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        csv_bytes.to_vec(),
        csv_meta,
    );

    let mut svg_meta = base_meta("svg");
    svg_meta.insert("width".to_string(), spec.plot_width.to_string());
    svg_meta.insert("height".to_string(), spec.plot_height.to_string());
    svg_meta.insert("sha256".to_string(), svg_sha256.clone());
    let svg_id = db.upsert(
        svg_uri.clone(),
        AssetKind::Generic,
        svg_bytes.to_vec(),
        svg_meta,
    );

    let mut png_meta = base_meta("png");
    png_meta.insert("width".to_string(), spec.plot_width.to_string());
    png_meta.insert("height".to_string(), spec.plot_height.to_string());
    png_meta.insert("sha256".to_string(), png_sha256.clone());
    let png_id = db.upsert(
        png_uri.clone(),
        AssetKind::Texture,
        png_bytes.clone(),
        png_meta,
    );

    let mut json_meta = base_meta("json");
    json_meta.insert("schema".to_string(), SIM_MATRIX_SWEEP_SCHEMA.to_string());
    json_meta.insert("csv_sha256".to_string(), csv_sha256.clone());
    json_meta.insert("svg_sha256".to_string(), svg_sha256.clone());
    json_meta.insert("png_sha256".to_string(), png_sha256.clone());
    json_meta.insert("sha256".to_string(), json_sha256.clone());
    let json_id = db.upsert(
        json_uri.clone(),
        AssetKind::Generic,
        json_bytes.to_vec(),
        json_meta,
    );

    // Dependency edges: svg <- csv, png <- svg & csv, json <- csv & svg & png.
    let edges = [
        (svg_id, csv_id),
        (png_id, svg_id),
        (png_id, csv_id),
        (json_id, csv_id),
        (json_id, svg_id),
        (json_id, png_id),
    ];
    let mut added_edges = Vec::with_capacity(edges.len());
    let mut edge_err = None;
    for (dep, on) in edges {
        let already_present = db.dependencies(dep).contains(&on);
        if let Err(err) = db.add_dependency(dep, on) {
            edge_err = Some(err);
            break;
        }
        if !already_present {
            added_edges.push((dep, on));
        }
    }
    if let Some(err) = edge_err {
        rollback_db_entries(db, previous_records, &added_edges);
        return Err(SimMatrixSweepError::AssetDb(err.to_string()));
    }

    write_guard.commit();

    Ok(SimMatrixSweepReport {
        study_name: spec.study_name.clone(),
        param_name: spec.param_name.clone(),
        output_var: spec.output_var.clone(),
        residual_var: spec.residual_var.clone(),
        reduction: spec.reduction,
        steps,
        stats,
        convergence,
        csv: ArtifactRef {
            path: csv_path,
            uri: csv_uri,
            asset_id: csv_id,
            sha256: csv_sha256,
            size_bytes: csv_bytes.len(),
        },
        plot_svg: ArtifactRef {
            path: svg_path,
            uri: svg_uri,
            asset_id: svg_id,
            sha256: svg_sha256,
            size_bytes: svg_bytes.len(),
        },
        plot_png: ArtifactRef {
            path: png_path,
            uri: png_uri,
            asset_id: png_id,
            sha256: png_sha256,
            size_bytes: png_bytes.len(),
        },
        report_json: ArtifactRef {
            path: json_path,
            uri: json_uri,
            asset_id: json_id,
            sha256: json_sha256,
            size_bytes: json_bytes.len(),
        },
        report_json_text,
        plot_svg_text,
    })
}
