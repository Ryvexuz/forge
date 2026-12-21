//! Sim Control Systems <-> Engineering Telemetry Bridge (`IW6-G`).
//!
//! Builds an open-loop LTI plant or closed-loop PID feedback system using
//! `block_sim::lti` and `block_sim::pid_controller`, evaluates Routh-Hurwitz
//! stability, Bode frequency response, gain/phase stability margins, step
//! response metrics, and tracking-error integrals, validates compliance against
//! engineering specifications, renders a deterministic step-response + Bode
//! summary PNG plot via `mediaio::export_rgba_png_bytes`, exports a
//! deterministic time-series CSV and JSON telemetry report, and registers all
//! three artifacts with dependency edges in `asset_db::AssetDb`.
//!
//! This module is intentionally self-contained (zero `crate::` imports) so it
//! can be compiled both standalone in integration tests and registered as a
//! module in `desktop-studio`.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use block_sim::lti::{
    BodePoint, LtiError, MAX_ORDER, Margins, RouthReport, TransferFunction, bode, c2d_zoh,
    routh_hurwitz, stability_margins, step_response, to_state_space,
};
use block_sim::metrics::{
    StepResponseMetrics, StepResponseSpec, TrackingIntegrals, analyze_step_response,
    tracking_error_integrals,
};
use block_sim::pid_controller::{Pid, PidConfig, PidGains};

/// Schema identifier embedded in emitted JSON telemetry reports.
pub const CONTROL_SIM_SCHEMA: &str = "forge.control_sim_bridge.v1";
/// Maximum accepted length of `study_name` in bytes.
pub const MAX_STUDY_NAME_LEN: usize = 64;
/// Maximum number of simulation steps allowed per run (total rows = steps + 1).
pub const MAX_SAMPLES: usize = 20_000;
/// Maximum number of Bode frequency samples allowed per run.
pub const MAX_BODE_POINTS: usize = 4_096;
/// Default derivative low-pass filter coefficient `N` for filtered PID transfer functions.
pub const DEFAULT_DERIVATIVE_FILTER_N: f64 = 10.0;
/// Default lower frequency bound (rad/s) for Bode and stability-margin analysis.
pub const DEFAULT_BODE_W_MIN: f64 = 1e-2;
/// Default upper frequency bound (rad/s) for Bode and stability-margin analysis.
pub const DEFAULT_BODE_W_MAX: f64 = 1e3;
/// Default number of log-spaced Bode frequency samples.
pub const DEFAULT_BODE_POINTS: usize = 240;
/// Width of the rendered summary PNG plot in pixels.
pub const PLOT_WIDTH: u32 = 800;
/// Height of the rendered summary PNG plot in pixels.
pub const PLOT_HEIGHT: u32 = 520;
/// AssetDb URI namespace prefix for control simulation telemetry artifacts.
pub const CONTROL_STUDY_URI_PREFIX: &str = "sim://control_study";

const REFERENCE_STEP_TARGET: f64 = 1.0;

/// Errors returned by [`run_control_sim_bridge`] and validation helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlSimBridgeError {
    InvalidStudyName(String),
    InvalidOutputPath(String),
    InvalidParameter(String),
    Lti(String),
    Pid(String),
    Metrics(String),
    PngEncode(String),
    AssetDb(String),
    Io(String),
}

impl fmt::Display for ControlSimBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStudyName(msg) => write!(f, "invalid study name: {msg}"),
            Self::InvalidOutputPath(msg) => write!(f, "invalid output path: {msg}"),
            Self::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            Self::Lti(msg) => write!(f, "LTI analysis error: {msg}"),
            Self::Pid(msg) => write!(f, "PID controller error: {msg}"),
            Self::Metrics(msg) => write!(f, "step metrics error: {msg}"),
            Self::PngEncode(msg) => write!(f, "PNG encoding error: {msg}"),
            Self::AssetDb(msg) => write!(f, "AssetDb error: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for ControlSimBridgeError {}

impl From<LtiError> for ControlSimBridgeError {
    fn from(err: LtiError) -> Self {
        Self::Lti(err.to_string())
    }
}

/// Polynomial specification `num(s) / den(s)` with coefficients ordered highest power first.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferFunctionSpec {
    pub num: Vec<f64>,
    pub den: Vec<f64>,
}

impl TransferFunctionSpec {
    /// Construct a transfer function specification from numerator and denominator coefficients.
    #[must_use]
    pub fn new(num: Vec<f64>, den: Vec<f64>) -> Self {
        Self { num, den }
    }

    fn build(&self, label: &str) -> Result<TransferFunction, ControlSimBridgeError> {
        if self.num.is_empty() || self.den.is_empty() {
            return Err(ControlSimBridgeError::InvalidParameter(format!(
                "{label} polynomials must not be empty"
            )));
        }
        if !self.num.iter().all(|c| c.is_finite()) || !self.den.iter().all(|c| c.is_finite()) {
            return Err(ControlSimBridgeError::InvalidParameter(format!(
                "{label} coefficients must all be finite"
            )));
        }
        TransferFunction::new(self.num.clone(), self.den.clone())
            .map_err(|e| ControlSimBridgeError::Lti(format!("{label}: {e}")))
    }
}

/// Control architecture analyzed by the bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMode {
    /// Analyze the plant `G(s)` directly in open loop.
    OpenLoopPlant,
    /// Wrap the plant in feedback with a parallel filtered PID controller
    /// `C(s) = kp + ki/s + (kd * N * s) / (s + N)`.
    ClosedLoopPid {
        gains: PidGains,
        derivative_filter_n: f64,
        /// Summing junction sign: `-1.0` for negative feedback, `+1.0` for positive feedback.
        feedback_sign: f64,
        /// Optional discrete actuator saturation bounds `(min, max)` for the time-domain PID trace.
        output_limits: Option<(f64, f64)>,
    },
}

impl ControlMode {
    /// Stable identifier used in reports, metadata, and JSON output.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::OpenLoopPlant => "open_loop_plant",
            Self::ClosedLoopPid { .. } => "closed_loop_pid",
        }
    }

    /// Construct a standard negative-feedback closed-loop PID mode with default filter `N = 10.0`.
    #[must_use]
    pub const fn closed_loop_pid(kp: f64, ki: f64, kd: f64) -> Self {
        Self::ClosedLoopPid {
            gains: PidGains::new(kp, ki, kd),
            derivative_filter_n: DEFAULT_DERIVATIVE_FILTER_N,
            feedback_sign: -1.0,
            output_limits: None,
        }
    }
}

/// Log-spaced frequency grid specification (rad/s) for Bode plots and stability margins.
#[derive(Debug, Clone, PartialEq)]
pub struct FrequencyGridSpec {
    pub w_min: f64,
    pub w_max: f64,
    pub points: usize,
}

impl Default for FrequencyGridSpec {
    fn default() -> Self {
        Self {
            w_min: DEFAULT_BODE_W_MIN,
            w_max: DEFAULT_BODE_W_MAX,
            points: DEFAULT_BODE_POINTS,
        }
    }
}

/// Engineering specification thresholds evaluated against stability and step-response metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplianceSpec {
    pub require_stable: bool,
    pub settling_band_fraction: f64,
    pub rise_low_fraction: f64,
    pub rise_high_fraction: f64,
    pub max_rise_time_s: Option<f64>,
    pub max_overshoot_pct: Option<f64>,
    pub max_settling_time_s: Option<f64>,
    pub max_steady_state_error: Option<f64>,
    /// Minimum required gain margin in dB. If no `-180°` crossover exists on a stable system,
    /// the gain margin is treated as infinite and passes.
    pub min_gain_margin_db: Option<f64>,
    /// Minimum required phase margin in degrees. If no `0 dB` crossover exists on a stable system,
    /// the phase margin is treated as infinite and passes.
    pub min_phase_margin_deg: Option<f64>,
}

impl Default for ComplianceSpec {
    fn default() -> Self {
        Self {
            require_stable: true,
            settling_band_fraction: 0.02,
            rise_low_fraction: 0.10,
            rise_high_fraction: 0.90,
            max_rise_time_s: None,
            max_overshoot_pct: Some(25.0),
            max_settling_time_s: None,
            max_steady_state_error: Some(0.05),
            min_gain_margin_db: Some(6.0),
            min_phase_margin_deg: Some(30.0),
        }
    }
}

/// Full input specification for [`run_control_sim_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct ControlSimBridgeSpec {
    pub study_name: String,
    pub plant: TransferFunctionSpec,
    /// Optional feedback path `H(s)`. Defaults to unity feedback (`1 / 1`).
    pub feedback: Option<TransferFunctionSpec>,
    pub mode: ControlMode,
    pub dt: f64,
    pub duration_s: f64,
    pub bode_grid: FrequencyGridSpec,
    pub compliance: ComplianceSpec,
}

/// Overall stability classification derived from Routh-Hurwitz analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StabilityStatus {
    Stable,
    Marginal,
    Unstable,
}

impl StabilityStatus {
    /// Stable lowercase identifier used in JSON and AssetDb metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Marginal => "marginal",
            Self::Unstable => "unstable",
        }
    }

    fn from_routh(report: RouthReport) -> Self {
        if report.rhp_roots > 0 {
            Self::Unstable
        } else if report.marginal {
            Self::Marginal
        } else {
            Self::Stable
        }
    }
}

/// Result of a single compliance check against an engineering specification threshold.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplianceCheck {
    pub name: String,
    pub passed: bool,
    pub actual: Option<f64>,
    pub limit: Option<f64>,
    pub detail: String,
}

/// Aggregate specification compliance evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplianceReport {
    pub compliant: bool,
    pub checks: Vec<ComplianceCheck>,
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

/// Complete telemetry output returned by [`run_control_sim_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct ControlSimBridgeReport {
    pub study_name: String,
    pub mode: String,
    pub plant_order: usize,
    pub closed_loop_order: usize,
    pub open_loop_num: Vec<f64>,
    pub open_loop_den: Vec<f64>,
    pub closed_loop_num: Vec<f64>,
    pub closed_loop_den: Vec<f64>,
    pub dc_gain: Option<f64>,
    pub routh: RouthReport,
    pub stability_status: StabilityStatus,
    pub is_stable: bool,
    pub margins: Margins,
    pub step_metrics: StepResponseMetrics,
    pub tracking_integrals: TrackingIntegrals,
    pub discrete_tracking_integrals: Option<TrackingIntegrals>,
    pub compliance: ComplianceReport,
    pub sample_count: usize,
    pub bode_point_count: usize,
    pub csv: ArtifactRef,
    pub plot_png: ArtifactRef,
    pub telemetry_json: ArtifactRef,
    pub telemetry_json_text: String,
}

/// AssetDb URI prefix for a given validated study name.
#[must_use]
pub fn study_uri_prefix(study_name: &str) -> String {
    format!("{CONTROL_STUDY_URI_PREFIX}/{study_name}")
}

/// Validate that `study_name` is safe for both AssetDb URIs and cross-platform filenames.
pub fn validate_study_name(name: &str) -> Result<(), ControlSimBridgeError> {
    if name.is_empty() || name.len() > MAX_STUDY_NAME_LEN {
        return Err(ControlSimBridgeError::InvalidStudyName(format!(
            "length {} must be in 1..={MAX_STUDY_NAME_LEN}",
            name.len()
        )));
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err(ControlSimBridgeError::InvalidStudyName(format!(
            "study name '{name}' must not start/end with '.' or contain '..'"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(ControlSimBridgeError::InvalidStudyName(format!(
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
        return Err(ControlSimBridgeError::InvalidStudyName(format!(
            "study name '{name}' uses a reserved device name"
        )));
    }
    Ok(())
}

fn validate_out_dir(out_dir: &Path) -> Result<(), ControlSimBridgeError> {
    if out_dir.as_os_str().is_empty() {
        return Err(ControlSimBridgeError::InvalidOutputPath(
            "output directory path must not be empty".to_string(),
        ));
    }
    let text = out_dir.to_string_lossy();
    if text.chars().any(|c| c.is_control()) {
        return Err(ControlSimBridgeError::InvalidOutputPath(
            "output directory path must not contain control characters".to_string(),
        ));
    }
    for component in out_dir.components() {
        if matches!(component, Component::ParentDir) {
            return Err(ControlSimBridgeError::InvalidOutputPath(
                "output directory path must not contain '..' traversal".to_string(),
            ));
        }
    }
    Ok(())
}

fn safe_artifact_path(out_dir: &Path, filename: &str) -> Result<PathBuf, ControlSimBridgeError> {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(ControlSimBridgeError::InvalidOutputPath(format!(
            "unsafe artifact filename '{filename}'"
        )));
    }
    let joined = out_dir.join(filename);
    if joined.parent() != Some(out_dir) {
        return Err(ControlSimBridgeError::InvalidOutputPath(format!(
            "artifact path '{filename}' escapes output directory"
        )));
    }
    Ok(joined)
}

fn validate_optional_non_negative(
    label: &str,
    value: Option<f64>,
) -> Result<(), ControlSimBridgeError> {
    if let Some(v) = value
        && (!v.is_finite() || v < 0.0)
    {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "{label} ({v}) must be finite and >= 0"
        )));
    }
    Ok(())
}

fn validate_optional_finite(label: &str, value: Option<f64>) -> Result<(), ControlSimBridgeError> {
    if let Some(v) = value
        && !v.is_finite()
    {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "{label} ({v}) must be finite"
        )));
    }
    Ok(())
}

fn validate_spec(spec: &ControlSimBridgeSpec, out_dir: &Path) -> Result<usize, ControlSimBridgeError> {
    validate_study_name(&spec.study_name)?;
    validate_out_dir(out_dir)?;

    if !spec.dt.is_finite() || spec.dt <= 0.0 {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "dt ({}) must be finite and > 0",
            spec.dt
        )));
    }
    if !spec.duration_s.is_finite() || spec.duration_s <= 0.0 {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "duration_s ({}) must be finite and > 0",
            spec.duration_s
        )));
    }
    let ratio = spec.duration_s / spec.dt;
    if !ratio.is_finite() || ratio < 1.0 {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "duration_s ({}) / dt ({}) must yield at least 1 step",
            spec.duration_s, spec.dt
        )));
    }
    let steps_f = (ratio + 1e-9).floor();
    if !steps_f.is_finite() || steps_f < 1.0 || steps_f > (MAX_SAMPLES as f64) {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "step count {steps_f} must be in 1..={MAX_SAMPLES}"
        )));
    }
    let steps = steps_f as usize;

    let bg = &spec.bode_grid;
    if !bg.w_min.is_finite() || !bg.w_max.is_finite() || bg.w_min <= 0.0 || bg.w_max <= bg.w_min {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "bode_grid requires finite 0 < w_min < w_max (got {}, {})",
            bg.w_min, bg.w_max
        )));
    }
    if !(2..=MAX_BODE_POINTS).contains(&bg.points) {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "bode_grid.points ({}) must be in 2..={MAX_BODE_POINTS}",
            bg.points
        )));
    }

    let c = &spec.compliance;
    if !c.settling_band_fraction.is_finite()
        || c.settling_band_fraction <= 0.0
        || c.settling_band_fraction >= 1.0
    {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "settling_band_fraction ({}) must be finite and in (0, 1)",
            c.settling_band_fraction
        )));
    }
    if !c.rise_low_fraction.is_finite()
        || !c.rise_high_fraction.is_finite()
        || c.rise_low_fraction <= 0.0
        || c.rise_low_fraction >= c.rise_high_fraction
        || c.rise_high_fraction >= 1.0
    {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "rise thresholds ({}, {}) must satisfy 0 < low < high < 1",
            c.rise_low_fraction, c.rise_high_fraction
        )));
    }
    validate_optional_non_negative("max_rise_time_s", c.max_rise_time_s)?;
    validate_optional_non_negative("max_overshoot_pct", c.max_overshoot_pct)?;
    validate_optional_non_negative("max_settling_time_s", c.max_settling_time_s)?;
    validate_optional_non_negative("max_steady_state_error", c.max_steady_state_error)?;
    validate_optional_finite("min_gain_margin_db", c.min_gain_margin_db)?;
    validate_optional_finite("min_phase_margin_deg", c.min_phase_margin_deg)?;

    if let ControlMode::ClosedLoopPid {
        gains,
        derivative_filter_n,
        feedback_sign,
        output_limits,
    } = spec.mode
    {
        gains
            .validate()
            .map_err(|e| ControlSimBridgeError::Pid(e.to_string()))?;
        if !derivative_filter_n.is_finite() || derivative_filter_n <= 0.0 {
            return Err(ControlSimBridgeError::InvalidParameter(format!(
                "derivative_filter_n ({derivative_filter_n}) must be finite and > 0"
            )));
        }
        if !feedback_sign.is_finite() || (feedback_sign != -1.0 && feedback_sign != 1.0) {
            return Err(ControlSimBridgeError::InvalidParameter(format!(
                "feedback_sign ({feedback_sign}) must be -1.0 or +1.0"
            )));
        }
        if let Some((min_u, max_u)) = output_limits
            && (!min_u.is_finite() || !max_u.is_finite() || min_u >= max_u)
        {
            return Err(ControlSimBridgeError::InvalidParameter(format!(
                "output_limits ({min_u}, {max_u}) must be finite with min < max"
            )));
        }
    }

    Ok(steps)
}

/// Build the proper parallel filtered PID transfer function:
/// `C(s) = kp + ki / s + (kd * N * s) / (s + N)`.
fn build_pid_tf(gains: PidGains, filter_n: f64) -> Result<TransferFunction, ControlSimBridgeError> {
    let PidGains { kp, ki, kd } = gains;
    let has_i = ki != 0.0;
    let has_d = kd != 0.0;
    let (num, den) = match (has_i, has_d) {
        (false, false) => (vec![kp], vec![1.0]),
        (true, false) => (vec![kp, ki], vec![1.0, 0.0]),
        (false, true) => (vec![kp + kd * filter_n, kp * filter_n], vec![1.0, filter_n]),
        (true, true) => (
            vec![kp + kd * filter_n, kp * filter_n + ki, ki * filter_n],
            vec![1.0, filter_n, 0.0],
        ),
    };
    if !num.iter().all(|v| v.is_finite()) || !den.iter().all(|v| v.is_finite()) {
        return Err(ControlSimBridgeError::InvalidParameter(
            "PID transfer function coefficients overflowed to non-finite value".to_string(),
        ));
    }
    TransferFunction::new(num, den).map_err(|e| ControlSimBridgeError::Lti(format!("pid: {e}")))
}

fn log_spaced_freqs(grid: &FrequencyGridSpec) -> Vec<f64> {
    let log_min = grid.w_min.ln();
    let log_max = grid.w_max.ln();
    let denom = (grid.points - 1) as f64;
    (0..grid.points)
        .map(|i| {
            if i == grid.points - 1 {
                grid.w_max
            } else {
                (log_min + (log_max - log_min) * (i as f64) / denom).exp()
            }
        })
        .collect()
}

struct DiscretePidTrace {
    u_control: Vec<f64>,
    y_discrete: Vec<f64>,
    integrals: TrackingIntegrals,
}

fn simulate_discrete_pid_loop(
    plant: &TransferFunction,
    gains: PidGains,
    filter_n: f64,
    output_limits: Option<(f64, f64)>,
    dt: f64,
    times: &[f64],
) -> Result<DiscretePidTrace, ControlSimBridgeError> {
    let mut cfg = PidConfig::new(gains, dt).with_derivative_filter_n(filter_n);
    if let Some((min_u, max_u)) = output_limits {
        cfg = cfg.with_output_limits(min_u, max_u);
    }
    let mut pid = Pid::new(cfg).map_err(|e| ControlSimBridgeError::Pid(e.to_string()))?;
    let dss = c2d_zoh(&to_state_space(plant), dt)?;
    let mut state = vec![0.0_f64; dss.n];
    let mut y_prev = 0.0_f64;
    let mut u_control = Vec::with_capacity(times.len());
    let mut y_discrete = Vec::with_capacity(times.len());
    let reference = vec![REFERENCE_STEP_TARGET; times.len()];

    for _ in times {
        let u = pid
            .step(REFERENCE_STEP_TARGET, y_prev)
            .map_err(|e| ControlSimBridgeError::Pid(e.to_string()))?;
        let y = dss.step(&mut state, u)?;
        u_control.push(u);
        y_discrete.push(y);
        y_prev = y;
    }

    let integrals = tracking_error_integrals(times, &reference, &y_discrete)
        .map_err(|e| ControlSimBridgeError::Metrics(e.to_string()))?;
    Ok(DiscretePidTrace {
        u_control,
        y_discrete,
        integrals,
    })
}

fn evaluate_compliance(
    spec: &ComplianceSpec,
    routh: RouthReport,
    stability_status: StabilityStatus,
    margins: Margins,
    metrics: &StepResponseMetrics,
) -> ComplianceReport {
    let is_stable = stability_status == StabilityStatus::Stable;
    let mut checks = Vec::new();

    if spec.require_stable {
        checks.push(ComplianceCheck {
            name: "stability_routh_hurwitz".to_string(),
            passed: is_stable,
            actual: Some(routh.rhp_roots as f64),
            limit: Some(0.0),
            detail: format!(
                "status={}, rhp_roots={}, marginal={}",
                stability_status.as_str(),
                routh.rhp_roots,
                routh.marginal
            ),
        });
    }

    if let Some(limit) = spec.max_rise_time_s {
        let passed = metrics.rise_time.is_some_and(|t| t <= limit);
        let detail = match metrics.rise_time {
            Some(t) if passed => format!("rise_time {t:.6}s <= {limit:.6}s"),
            Some(t) => format!("rise_time {t:.6}s exceeds {limit:.6}s"),
            None => "rise_time was not reached within simulation duration".to_string(),
        };
        checks.push(ComplianceCheck {
            name: "max_rise_time_s".to_string(),
            passed,
            actual: metrics.rise_time,
            limit: Some(limit),
            detail,
        });
    }

    if let Some(limit) = spec.max_overshoot_pct {
        let passed = metrics.percent_overshoot.is_finite() && metrics.percent_overshoot <= limit;
        checks.push(ComplianceCheck {
            name: "max_overshoot_pct".to_string(),
            passed,
            actual: Some(metrics.percent_overshoot),
            limit: Some(limit),
            detail: format!(
                "percent_overshoot {:.4}% {} {limit:.4}%",
                metrics.percent_overshoot,
                if passed { "<=" } else { "exceeds" }
            ),
        });
    }

    if let Some(limit) = spec.max_settling_time_s {
        let passed = metrics.settling_time.is_some_and(|t| t <= limit);
        let detail = match metrics.settling_time {
            Some(t) if passed => format!("settling_time {t:.6}s <= {limit:.6}s"),
            Some(t) => format!("settling_time {t:.6}s exceeds {limit:.6}s"),
            None => "response did not settle within tolerance band before duration end".to_string(),
        };
        checks.push(ComplianceCheck {
            name: "max_settling_time_s".to_string(),
            passed,
            actual: metrics.settling_time,
            limit: Some(limit),
            detail,
        });
    }

    if let Some(limit) = spec.max_steady_state_error {
        let abs_err = metrics.steady_state_error.abs();
        let passed = abs_err.is_finite() && abs_err <= limit;
        checks.push(ComplianceCheck {
            name: "max_steady_state_error".to_string(),
            passed,
            actual: Some(abs_err),
            limit: Some(limit),
            detail: format!(
                "|steady_state_error| {abs_err:.6} {} {limit:.6}",
                if passed { "<=" } else { "exceeds" }
            ),
        });
    }

    if let Some(limit) = spec.min_gain_margin_db {
        let (passed, detail) = match margins.gain_margin_db {
            Some(gm) if gm >= limit => (true, format!("gain_margin {gm:.3} dB >= {limit:.3} dB")),
            Some(gm) => (
                false,
                format!("gain_margin {gm:.3} dB below {limit:.3} dB"),
            ),
            None if is_stable => (
                true,
                "no -180 deg phase crossover in grid (infinite margin for stable system)"
                    .to_string(),
            ),
            None => (
                false,
                "no -180 deg phase crossover in grid and system is not stable".to_string(),
            ),
        };
        checks.push(ComplianceCheck {
            name: "min_gain_margin_db".to_string(),
            passed,
            actual: margins.gain_margin_db,
            limit: Some(limit),
            detail,
        });
    }

    if let Some(limit) = spec.min_phase_margin_deg {
        let (passed, detail) = match margins.phase_margin_deg {
            Some(pm) if pm >= limit => (
                true,
                format!("phase_margin {pm:.3} deg >= {limit:.3} deg"),
            ),
            Some(pm) => (
                false,
                format!("phase_margin {pm:.3} deg below {limit:.3} deg"),
            ),
            None if is_stable => (
                true,
                "no 0 dB gain crossover in grid (infinite margin for stable system)".to_string(),
            ),
            None => (
                false,
                "no 0 dB gain crossover in grid and system is not stable".to_string(),
            ),
        };
        checks.push(ComplianceCheck {
            name: "min_phase_margin_deg".to_string(),
            passed,
            actual: margins.phase_margin_deg,
            limit: Some(limit),
            detail,
        });
    }

    let compliant = checks.iter().all(|c| c.passed);
    ComplianceReport { compliant, checks }
}

/// Format a floating-point number for deterministic CSV round-tripping.
fn fmt_csv_f64(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        format!("{v:e}")
    }
}

/// Format a floating-point number as a valid RFC 8259 JSON token (`null` if non-finite).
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

fn fmt_json_f64_slice(values: &[f64]) -> String {
    let mut out = String::from("[");
    for (i, &v) in values.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&fmt_json_f64(v));
    }
    out.push(']');
    out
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

fn build_timeseries_csv(
    times: &[f64],
    values: &[f64],
    discrete: Option<&DiscretePidTrace>,
) -> String {
    let mut csv = String::from("t,reference,y_step,error,u_control,y_discrete\n");
    for (i, (&t, &y)) in times.iter().zip(values).enumerate() {
        let err = REFERENCE_STEP_TARGET - y;
        let (u_str, yd_str) = match discrete {
            Some(trace) => (
                fmt_csv_f64(trace.u_control[i]),
                fmt_csv_f64(trace.y_discrete[i]),
            ),
            None => (String::new(), String::new()),
        };
        let _ = writeln!(
            csv,
            "{},{},{},{},{},{}",
            fmt_csv_f64(t),
            fmt_csv_f64(REFERENCE_STEP_TARGET),
            fmt_csv_f64(y),
            fmt_csv_f64(err),
            u_str,
            yd_str
        );
    }
    csv
}

#[allow(clippy::too_many_arguments)]
fn build_telemetry_json(
    spec: &ControlSimBridgeSpec,
    plant: &TransferFunction,
    open_loop: &TransferFunction,
    closed_loop: &TransferFunction,
    dc_gain: Option<f64>,
    routh: RouthReport,
    stability_status: StabilityStatus,
    margins: Margins,
    step_metrics: &StepResponseMetrics,
    tracking: &TrackingIntegrals,
    discrete_tracking: Option<&TrackingIntegrals>,
    compliance: &ComplianceReport,
    sample_count: usize,
    csv_sha256: &str,
    png_sha256: &str,
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": \"{CONTROL_SIM_SCHEMA}\",");
    let _ = writeln!(
        o,
        "  \"study_name\": \"{}\",",
        json_escape(&spec.study_name)
    );
    let _ = writeln!(o, "  \"mode\": \"{}\",", spec.mode.as_str());
    let _ = writeln!(o, "  \"dt\": {},", fmt_json_f64(spec.dt));
    let _ = writeln!(o, "  \"duration_s\": {},", fmt_json_f64(spec.duration_s));
    let _ = writeln!(o, "  \"sample_count\": {sample_count},");
    let _ = writeln!(o, "  \"bode_point_count\": {},", spec.bode_grid.points);
    let _ = writeln!(o, "  \"plant\": {{");
    let _ = writeln!(o, "    \"order\": {},", plant.order());
    let _ = writeln!(o, "    \"num\": {},", fmt_json_f64_slice(plant.num()));
    let _ = writeln!(o, "    \"den\": {}", fmt_json_f64_slice(plant.den()));
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"open_loop\": {{");
    let _ = writeln!(o, "    \"order\": {},", open_loop.order());
    let _ = writeln!(o, "    \"num\": {},", fmt_json_f64_slice(open_loop.num()));
    let _ = writeln!(o, "    \"den\": {}", fmt_json_f64_slice(open_loop.den()));
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"closed_loop\": {{");
    let _ = writeln!(o, "    \"order\": {},", closed_loop.order());
    let _ = writeln!(o, "    \"num\": {},", fmt_json_f64_slice(closed_loop.num()));
    let _ = writeln!(o, "    \"den\": {},", fmt_json_f64_slice(closed_loop.den()));
    let _ = writeln!(o, "    \"dc_gain\": {}", fmt_json_opt_f64(dc_gain));
    let _ = writeln!(o, "  }},");
    if let ControlMode::ClosedLoopPid {
        gains,
        derivative_filter_n,
        feedback_sign,
        output_limits,
    } = spec.mode
    {
        let _ = writeln!(o, "  \"pid\": {{");
        let _ = writeln!(o, "    \"kp\": {},", fmt_json_f64(gains.kp));
        let _ = writeln!(o, "    \"ki\": {},", fmt_json_f64(gains.ki));
        let _ = writeln!(o, "    \"kd\": {},", fmt_json_f64(gains.kd));
        let _ = writeln!(
            o,
            "    \"derivative_filter_n\": {},",
            fmt_json_f64(derivative_filter_n)
        );
        let _ = writeln!(
            o,
            "    \"feedback_sign\": {},",
            fmt_json_f64(feedback_sign)
        );
        let limits_json = match output_limits {
            Some((lo, hi)) => format!("[{}, {}]", fmt_json_f64(lo), fmt_json_f64(hi)),
            None => "null".to_string(),
        };
        let _ = writeln!(o, "    \"output_limits\": {limits_json}");
        let _ = writeln!(o, "  }},");
    } else {
        let _ = writeln!(o, "  \"pid\": null,");
    }
    let _ = writeln!(o, "  \"stability\": {{");
    let _ = writeln!(o, "    \"status\": \"{}\",", stability_status.as_str());
    let _ = writeln!(
        o,
        "    \"is_stable\": {},",
        stability_status == StabilityStatus::Stable
    );
    let _ = writeln!(o, "    \"rhp_roots\": {},", routh.rhp_roots);
    let _ = writeln!(o, "    \"marginal\": {}", routh.marginal);
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"margins\": {{");
    let _ = writeln!(
        o,
        "    \"gain_margin_db\": {},",
        fmt_json_opt_f64(margins.gain_margin_db)
    );
    let _ = writeln!(
        o,
        "    \"phase_margin_deg\": {},",
        fmt_json_opt_f64(margins.phase_margin_deg)
    );
    let _ = writeln!(o, "    \"w_gc\": {},", fmt_json_opt_f64(margins.w_gc));
    let _ = writeln!(o, "    \"w_pc\": {}", fmt_json_opt_f64(margins.w_pc));
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"step_metrics\": {{");
    let _ = writeln!(
        o,
        "    \"initial_value\": {},",
        fmt_json_f64(step_metrics.initial_value)
    );
    let _ = writeln!(
        o,
        "    \"target_value\": {},",
        fmt_json_f64(step_metrics.target_value)
    );
    let _ = writeln!(
        o,
        "    \"steady_state_value\": {},",
        fmt_json_f64(step_metrics.steady_state_value)
    );
    let _ = writeln!(
        o,
        "    \"steady_state_error\": {},",
        fmt_json_f64(step_metrics.steady_state_error)
    );
    let _ = writeln!(
        o,
        "    \"peak_value\": {},",
        fmt_json_f64(step_metrics.peak_value)
    );
    let _ = writeln!(
        o,
        "    \"peak_time\": {},",
        fmt_json_f64(step_metrics.peak_time)
    );
    let _ = writeln!(
        o,
        "    \"percent_overshoot\": {},",
        fmt_json_f64(step_metrics.percent_overshoot)
    );
    let _ = writeln!(
        o,
        "    \"rise_time\": {},",
        fmt_json_opt_f64(step_metrics.rise_time)
    );
    let _ = writeln!(
        o,
        "    \"settling_time\": {}",
        fmt_json_opt_f64(step_metrics.settling_time)
    );
    let _ = writeln!(o, "  }},");
    let _ = writeln!(o, "  \"tracking_integrals\": {{");
    let _ = writeln!(o, "    \"iae\": {},", fmt_json_f64(tracking.iae));
    let _ = writeln!(o, "    \"ise\": {},", fmt_json_f64(tracking.ise));
    let _ = writeln!(o, "    \"itae\": {},", fmt_json_f64(tracking.itae));
    let _ = writeln!(o, "    \"duration\": {}", fmt_json_f64(tracking.duration));
    let _ = writeln!(o, "  }},");
    if let Some(dt_int) = discrete_tracking {
        let _ = writeln!(o, "  \"discrete_tracking_integrals\": {{");
        let _ = writeln!(o, "    \"iae\": {},", fmt_json_f64(dt_int.iae));
        let _ = writeln!(o, "    \"ise\": {},", fmt_json_f64(dt_int.ise));
        let _ = writeln!(o, "    \"itae\": {},", fmt_json_f64(dt_int.itae));
        let _ = writeln!(o, "    \"duration\": {}", fmt_json_f64(dt_int.duration));
        let _ = writeln!(o, "  }},");
    } else {
        let _ = writeln!(o, "  \"discrete_tracking_integrals\": null,");
    }
    let _ = writeln!(o, "  \"compliance\": {{");
    let _ = writeln!(o, "    \"compliant\": {},", compliance.compliant);
    let _ = writeln!(o, "    \"checks\": [");
    for (idx, chk) in compliance.checks.iter().enumerate() {
        let comma = if idx + 1 < compliance.checks.len() {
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
    let _ = writeln!(o, "  \"artifacts\": {{");
    let _ = writeln!(o, "    \"csv_sha256\": \"{csv_sha256}\",");
    let _ = writeln!(o, "    \"png_sha256\": \"{png_sha256}\",");
    let _ = writeln!(o, "    \"plot_width\": {PLOT_WIDTH},");
    let _ = writeln!(o, "    \"plot_height\": {PLOT_HEIGHT}");
    let _ = writeln!(o, "  }}");
    o.push_str("}\n");
    o
}

// ---------------------------------------------------------------------------
// Deterministic pure-Rust RGBA8 canvas + minimal 5x7 bitmap font
// ---------------------------------------------------------------------------

struct Canvas {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(width: u32, height: u32, bg: [u8; 4]) -> Self {
        let w = width as usize;
        let h = height as usize;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&bg);
        }
        Self {
            width: w,
            height: h,
            rgba,
        }
    }

    fn set_pixel(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0 || y < 0 {
            return;
        }
        let (ux, uy) = (x as usize, y as usize);
        if ux >= self.width || uy >= self.height {
            return;
        }
        let idx = (uy * self.width + ux) * 4;
        self.rgba[idx..idx + 4].copy_from_slice(&color);
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_pixel(px, py, color);
            }
        }
    }

    fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
    }

    fn draw_hline_dashed(&mut self, x0: i32, x1: i32, y: i32, dash: i32, color: [u8; 4]) {
        let (lo, hi) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
        let period = (dash * 2).max(2);
        for x in lo..=hi {
            if (x - lo) % period < dash {
                self.set_pixel(x, y, color);
            }
        }
    }

    fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4]) {
        let mut x = x0;
        let mut y = y0;
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.set_pixel(x, y, color);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn draw_polyline(&mut self, pts: &[(i32, i32)], color: [u8; 4], thick: bool) {
        for pair in pts.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            self.draw_line(x0, y0, x1, y1, color);
            if thick {
                self.draw_line(x0, y0 + 1, x1, y1 + 1, color);
            }
        }
    }

    fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    self.set_pixel(cx + dx, cy + dy, color);
                }
            }
        }
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, color: [u8; 4], scale: i32) {
        let s = scale.max(1);
        let mut cursor_x = x;
        for ch in text.chars() {
            let rows = glyph_5x7(ch.to_ascii_uppercase());
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if (bits >> (4 - rx)) & 1 == 1 {
                        self.fill_rect(
                            cursor_x + rx * s,
                            y + (ry as i32) * s,
                            s,
                            s,
                            color,
                        );
                    }
                }
            }
            cursor_x += 6 * s;
        }
    }
}

const fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        _ => [0x00; 7],
    }
}

fn map_to_px(v: f64, lo: f64, hi: f64, px_lo: i32, px_hi: i32) -> i32 {
    let span = hi - lo;
    if !v.is_finite() || !span.is_finite() || span <= 0.0 {
        return (px_lo + px_hi) / 2;
    }
    let norm = ((v - lo) / span).clamp(0.0, 1.0);
    let out = px_lo as f64 + norm * (px_hi - px_lo) as f64;
    out.round() as i32
}

#[allow(clippy::too_many_arguments)]
fn render_summary_png(
    study_name: &str,
    stability_status: StabilityStatus,
    compliant: bool,
    times: &[f64],
    values: &[f64],
    discrete_y: Option<&[f64]>,
    bode_pts: &[BodePoint],
    margins: Margins,
    metrics: &StepResponseMetrics,
    settling_band: f64,
) -> Result<Vec<u8>, ControlSimBridgeError> {
    let bg = [18, 22, 30, 255];
    let panel_bg = [26, 32, 44, 255];
    let border = [64, 76, 98, 255];
    let grid = [43, 52, 68, 255];
    let text = [226, 232, 240, 255];
    let muted = [148, 163, 184, 255];
    let cyan = [56, 189, 248, 255];
    let magenta = [192, 132, 252, 255];
    let amber = [251, 191, 36, 255];
    let green = [52, 211, 153, 255];
    let orange = [251, 146, 60, 255];
    let red = [248, 113, 113, 255];
    let band_col = [34, 90, 72, 255];

    let mut cv = Canvas::new(PLOT_WIDTH, PLOT_HEIGHT, bg);

    // Header banner.
    cv.fill_rect(0, 0, PLOT_WIDTH as i32, 42, [22, 27, 38, 255]);
    cv.fill_rect(0, 41, PLOT_WIDTH as i32, 1, border);
    let title: String = study_name.chars().take(28).collect();
    cv.draw_text(18, 14, &title, text, 2);

    let stab_color = match stability_status {
        StabilityStatus::Stable => green,
        StabilityStatus::Marginal => amber,
        StabilityStatus::Unstable => red,
    };
    let stab_label = stability_status.as_str();
    cv.fill_rect(510, 10, 126, 22, stab_color);
    cv.draw_text(522, 14, stab_label, [15, 23, 42, 255], 2);

    let comp_color = if compliant { green } else { red };
    let comp_label = if compliant { "PASS" } else { "FAIL" };
    cv.fill_rect(650, 10, 130, 22, comp_color);
    cv.draw_text(685, 14, comp_label, [15, 23, 42, 255], 2);

    // Left panel: Step response.
    let (sx, sy, sw, sh) = (20, 62, 370, 340);
    cv.fill_rect(sx, sy, sw, sh, panel_bg);
    cv.stroke_rect(sx, sy, sw, sh, border);
    cv.draw_text(sx + 10, sy + 8, "STEP RESPONSE", text, 1);

    let (sp_x0, sp_x1) = (sx + 14, sx + sw - 14);
    let (sp_y0, sp_y1) = (sy + 26, sy + sh - 20);
    for i in 1..4 {
        let gx = sp_x0 + ((sp_x1 - sp_x0) * i) / 4;
        let gy = sp_y0 + ((sp_y1 - sp_y0) * i) / 4;
        cv.draw_line(gx, sp_y0, gx, sp_y1, grid);
        cv.draw_line(sp_x0, gy, sp_x1, gy, grid);
    }

    let t_min = times.first().copied().unwrap_or(0.0);
    let t_max = times.last().copied().unwrap_or(1.0).max(t_min + 1e-9);
    let mut y_lo = 0.0_f64;
    let mut y_hi = REFERENCE_STEP_TARGET * 1.2;
    for &y in values {
        if y.is_finite() {
            y_lo = y_lo.min(y);
            y_hi = y_hi.max(y);
        }
    }
    if let Some(dy) = discrete_y {
        for &y in dy {
            if y.is_finite() {
                y_lo = y_lo.min(y);
                y_hi = y_hi.max(y);
            }
        }
    }
    let y_pad = ((y_hi - y_lo).abs() * 0.08).max(0.05);
    y_lo -= y_pad;
    y_hi += y_pad;

    // Settling band and target line.
    let y_ref_px = map_to_px(REFERENCE_STEP_TARGET, y_lo, y_hi, sp_y1, sp_y0);
    let y_b_hi = map_to_px(
        REFERENCE_STEP_TARGET + settling_band,
        y_lo,
        y_hi,
        sp_y1,
        sp_y0,
    );
    let y_b_lo = map_to_px(
        REFERENCE_STEP_TARGET - settling_band,
        y_lo,
        y_hi,
        sp_y1,
        sp_y0,
    );
    cv.draw_hline_dashed(sp_x0, sp_x1, y_b_hi, 3, band_col);
    cv.draw_hline_dashed(sp_x0, sp_x1, y_b_lo, 3, band_col);
    cv.draw_hline_dashed(sp_x0, sp_x1, y_ref_px, 6, amber);

    // Continuous step response curve.
    let step_pts: Vec<(i32, i32)> = times
        .iter()
        .zip(values)
        .filter(|(_, y)| y.is_finite())
        .map(|(&t, &y)| {
            (
                map_to_px(t, t_min, t_max, sp_x0, sp_x1),
                map_to_px(y, y_lo, y_hi, sp_y1, sp_y0),
            )
        })
        .collect();
    cv.draw_polyline(&step_pts, cyan, true);

    // Discrete PID overlay when present.
    if let Some(dy) = discrete_y {
        let d_pts: Vec<(i32, i32)> = times
            .iter()
            .zip(dy)
            .filter(|(_, y)| y.is_finite())
            .map(|(&t, &y)| {
                (
                    map_to_px(t, t_min, t_max, sp_x0, sp_x1),
                    map_to_px(y, y_lo, y_hi, sp_y1, sp_y0),
                )
            })
            .collect();
        cv.draw_polyline(&d_pts, magenta, false);
    }

    // Bottom metrics strip under left panel.
    cv.fill_rect(20, 416, 370, 84, panel_bg);
    cv.stroke_rect(20, 416, 370, 84, border);
    let tr = metrics
        .rise_time
        .map_or_else(|| "NA".to_string(), |v| format!("{v:.3}S"));
    let ts = metrics
        .settling_time
        .map_or_else(|| "NA".to_string(), |v| format!("{v:.3}S"));
    let gm = margins
        .gain_margin_db
        .map_or_else(|| "INF".to_string(), |v| format!("{v:.1}DB"));
    let pm = margins
        .phase_margin_deg
        .map_or_else(|| "INF".to_string(), |v| format!("{v:.1}DEG"));
    cv.draw_text(
        32,
        428,
        &format!("OS:{:.1}%  SSE:{:.4}", metrics.percent_overshoot, metrics.steady_state_error),
        text,
        1,
    );
    cv.draw_text(32, 448, &format!("TR:{tr}  TS:{ts}"), text, 1);
    cv.draw_text(32, 468, &format!("GM:{gm}  PM:{pm}"), amber, 1);
    cv.draw_text(
        32,
        484,
        &format!("T:{t_min:.2}..{t_max:.2}S  Y:{y_lo:.2}..{y_hi:.2}"),
        muted,
        1,
    );

    // Right top panel: Bode magnitude (dB).
    let (bx, by_m, bw, bh) = (410, 62, 370, 208);
    cv.fill_rect(bx, by_m, bw, bh, panel_bg);
    cv.stroke_rect(bx, by_m, bw, bh, border);
    cv.draw_text(bx + 10, by_m + 8, "BODE MAGNITUDE (DB)", text, 1);

    let (bp_x0, bp_x1) = (bx + 14, bx + bw - 14);
    let (bm_y0, bm_y1) = (by_m + 24, by_m + bh - 16);
    for i in 1..4 {
        let gx = bp_x0 + ((bp_x1 - bp_x0) * i) / 4;
        let gy = bm_y0 + ((bm_y1 - bm_y0) * i) / 4;
        cv.draw_line(gx, bm_y0, gx, bm_y1, grid);
        cv.draw_line(bp_x0, gy, bp_x1, gy, grid);
    }

    let w_min = bode_pts.first().map_or(0.01, |p| p.w);
    let w_max = bode_pts.last().map_or(100.0, |p| p.w).max(w_min * 1.01);
    let lw_min = w_min.log10();
    let lw_max = w_max.log10();

    let (mut m_lo, mut m_hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in bode_pts {
        if p.mag_db.is_finite() {
            m_lo = m_lo.min(p.mag_db);
            m_hi = m_hi.max(p.mag_db);
        }
    }
    if !m_lo.is_finite() || !m_hi.is_finite() || m_hi <= m_lo {
        m_lo = -60.0;
        m_hi = 20.0;
    } else {
        let pad = ((m_hi - m_lo) * 0.1).max(3.0);
        m_lo -= pad;
        m_hi += pad;
    }
    if (m_lo..=m_hi).contains(&0.0) {
        let y0 = map_to_px(0.0, m_lo, m_hi, bm_y1, bm_y0);
        cv.draw_hline_dashed(bp_x0, bp_x1, y0, 5, muted);
    }
    let mag_pts: Vec<(i32, i32)> = bode_pts
        .iter()
        .filter(|p| p.mag_db.is_finite() && p.w > 0.0)
        .map(|p| {
            (
                map_to_px(p.w.log10(), lw_min, lw_max, bp_x0, bp_x1),
                map_to_px(p.mag_db, m_lo, m_hi, bm_y1, bm_y0),
            )
        })
        .collect();
    cv.draw_polyline(&mag_pts, green, true);
    if let Some(w_gc) = margins.w_gc
        && w_gc > 0.0
    {
        let px = map_to_px(w_gc.log10(), lw_min, lw_max, bp_x0, bp_x1);
        let py = map_to_px(0.0, m_lo, m_hi, bm_y1, bm_y0);
        cv.fill_circle(px, py, 4, amber);
    }
    cv.draw_text(
        bx + 14,
        by_m + bh - 12,
        &format!("W:{w_min:.2}..{w_max:.0}  DB:{m_lo:.0}..{m_hi:.0}"),
        muted,
        1,
    );

    // Right bottom panel: Bode phase (deg).
    let by_p = 286;
    let bh_p = 214;
    cv.fill_rect(bx, by_p, bw, bh_p, panel_bg);
    cv.stroke_rect(bx, by_p, bw, bh_p, border);
    cv.draw_text(bx + 10, by_p + 8, "BODE PHASE (DEG)", text, 1);

    let (bp_y0, bp_y1) = (by_p + 24, by_p + bh_p - 16);
    for i in 1..4 {
        let gx = bp_x0 + ((bp_x1 - bp_x0) * i) / 4;
        let gy = bp_y0 + ((bp_y1 - bp_y0) * i) / 4;
        cv.draw_line(gx, bp_y0, gx, bp_y1, grid);
        cv.draw_line(bp_x0, gy, bp_x1, gy, grid);
    }

    let (mut p_lo, mut p_hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in bode_pts {
        if p.phase_deg.is_finite() {
            p_lo = p_lo.min(p.phase_deg);
            p_hi = p_hi.max(p.phase_deg);
        }
    }
    if !p_lo.is_finite() || !p_hi.is_finite() || p_hi <= p_lo {
        p_lo = -180.0;
        p_hi = 0.0;
    } else {
        let pad = ((p_hi - p_lo) * 0.1).max(10.0);
        p_lo -= pad;
        p_hi += pad;
    }
    if (p_lo..=p_hi).contains(&-180.0) {
        let y180 = map_to_px(-180.0, p_lo, p_hi, bp_y1, bp_y0);
        cv.draw_hline_dashed(bp_x0, bp_x1, y180, 5, red);
    }
    let phase_pts: Vec<(i32, i32)> = bode_pts
        .iter()
        .filter(|p| p.phase_deg.is_finite() && p.w > 0.0)
        .map(|p| {
            (
                map_to_px(p.w.log10(), lw_min, lw_max, bp_x0, bp_x1),
                map_to_px(p.phase_deg, p_lo, p_hi, bp_y1, bp_y0),
            )
        })
        .collect();
    cv.draw_polyline(&phase_pts, orange, true);
    if let Some(w_pc) = margins.w_pc
        && w_pc > 0.0
    {
        let px = map_to_px(w_pc.log10(), lw_min, lw_max, bp_x0, bp_x1);
        let py = map_to_px(-180.0, p_lo, p_hi, bp_y1, bp_y0);
        cv.fill_circle(px, py, 4, amber);
    }
    cv.draw_text(
        bx + 14,
        by_p + bh_p - 12,
        &format!("DEG:{p_lo:.0}..{p_hi:.0}"),
        muted,
        1,
    );

    mediaio::export_rgba_png_bytes(PLOT_WIDTH, PLOT_HEIGHT, &cv.rgba)
        .map_err(ControlSimBridgeError::PngEncode)
}

fn write_files_with_rollback(files: &[(&Path, &[u8])]) -> Result<(), ControlSimBridgeError> {
    let mut written: Vec<&Path> = Vec::with_capacity(files.len());
    for &(path, bytes) in files {
        if let Err(err) = fs::write(path, bytes) {
            for prev in written {
                let _ = fs::remove_file(prev);
            }
            return Err(ControlSimBridgeError::Io(format!(
                "failed to write {}: {err}",
                path.display()
            )));
        }
        written.push(path);
    }
    Ok(())
}

/// Run the Control Systems <-> Engineering Telemetry bridge.
///
/// Validates all inputs fail-closed before running any solver, builds the
/// open-loop or closed-loop PID transfer function, evaluates Routh-Hurwitz
/// stability, Bode response, stability margins, step-response metrics, and
/// tracking-error integrals, exports deterministic CSV, PNG, and JSON artifacts
/// into `out_dir`, registers them in `db` with dependency edges, and returns
/// the structured [`ControlSimBridgeReport`].
pub fn run_control_sim_bridge(
    spec: &ControlSimBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<ControlSimBridgeReport, ControlSimBridgeError> {
    let _expected_steps = validate_spec(spec, out_dir)?;
    let plant = spec.plant.build("plant")?;
    let feedback = match &spec.feedback {
        Some(fb) => fb.build("feedback")?,
        None => TransferFunction::new(vec![1.0], vec![1.0])?,
    };
    if plant.order() > MAX_ORDER || feedback.order() > MAX_ORDER {
        return Err(ControlSimBridgeError::InvalidParameter(format!(
            "system order exceeds maximum supported order {MAX_ORDER}"
        )));
    }

    let (open_loop, closed_loop, discrete_cfg) = match spec.mode {
        ControlMode::OpenLoopPlant => (plant.clone(), plant.clone(), None),
        ControlMode::ClosedLoopPid {
            gains,
            derivative_filter_n,
            feedback_sign,
            output_limits,
        } => {
            let controller = build_pid_tf(gains, derivative_filter_n)?;
            let forward = controller.series(&plant)?;
            let ol = forward.series(&feedback)?;
            let cl = forward.feedback(&feedback, feedback_sign)?;
            let disc = if spec.feedback.is_none() && feedback_sign == -1.0 {
                Some((gains, derivative_filter_n, output_limits))
            } else {
                None
            };
            (ol, cl, disc)
        }
    };

    let routh = routh_hurwitz(closed_loop.den())?;
    let stability_status = StabilityStatus::from_routh(routh);
    let is_stable = stability_status == StabilityStatus::Stable;
    let dc_gain = closed_loop.dc_gain().ok();

    let freqs = log_spaced_freqs(&spec.bode_grid);
    let bode_pts = bode(&open_loop, &freqs)?;
    let margins = stability_margins(
        &open_loop,
        spec.bode_grid.w_min,
        spec.bode_grid.w_max,
        spec.bode_grid.points,
    )?;

    let closed_ss = to_state_space(&closed_loop);
    let (times, values) = step_response(&closed_ss, spec.dt, spec.duration_s)?;

    let step_spec = StepResponseSpec {
        initial_value: Some(0.0),
        target_value: REFERENCE_STEP_TARGET,
        settling_band_fraction: spec.compliance.settling_band_fraction,
        rise_low_fraction: spec.compliance.rise_low_fraction,
        rise_high_fraction: spec.compliance.rise_high_fraction,
    };
    let step_metrics = analyze_step_response(&times, &values, &step_spec)
        .map_err(|e| ControlSimBridgeError::Metrics(e.to_string()))?;

    let reference = vec![REFERENCE_STEP_TARGET; times.len()];
    let tracking_integrals = tracking_error_integrals(&times, &reference, &values)
        .map_err(|e| ControlSimBridgeError::Metrics(e.to_string()))?;

    let discrete_trace = match discrete_cfg {
        Some((gains, filter_n, limits)) => Some(simulate_discrete_pid_loop(
            &plant, gains, filter_n, limits, spec.dt, &times,
        )?),
        None => None,
    };

    let compliance = evaluate_compliance(
        &spec.compliance,
        routh,
        stability_status,
        margins,
        &step_metrics,
    );

    let csv_text = build_timeseries_csv(&times, &values, discrete_trace.as_ref());
    let csv_bytes = csv_text.as_bytes();
    let csv_sha256 = sha256_hex(csv_bytes);

    let png_bytes = render_summary_png(
        &spec.study_name,
        stability_status,
        compliance.compliant,
        &times,
        &values,
        discrete_trace.as_ref().map(|t| t.y_discrete.as_slice()),
        &bode_pts,
        margins,
        &step_metrics,
        spec.compliance.settling_band_fraction,
    )?;
    let png_sha256 = sha256_hex(&png_bytes);

    let telemetry_json_text = build_telemetry_json(
        spec,
        &plant,
        &open_loop,
        &closed_loop,
        dc_gain,
        routh,
        stability_status,
        margins,
        &step_metrics,
        &tracking_integrals,
        discrete_trace.as_ref().map(|t| &t.integrals),
        &compliance,
        times.len(),
        &csv_sha256,
        &png_sha256,
    );
    let json_bytes = telemetry_json_text.as_bytes();
    let json_sha256 = sha256_hex(json_bytes);

    let csv_path = safe_artifact_path(out_dir, &format!("{}.timeseries.csv", spec.study_name))?;
    let png_path = safe_artifact_path(out_dir, &format!("{}.summary.png", spec.study_name))?;
    let json_path = safe_artifact_path(out_dir, &format!("{}.telemetry.json", spec.study_name))?;

    fs::create_dir_all(out_dir).map_err(|err| {
        ControlSimBridgeError::Io(format!(
            "failed to create output dir {}: {err}",
            out_dir.display()
        ))
    })?;
    write_files_with_rollback(&[
        (&csv_path, csv_bytes),
        (&png_path, &png_bytes),
        (&json_path, json_bytes),
    ])?;

    let prefix = study_uri_prefix(&spec.study_name);
    let csv_uri = format!("{prefix}/timeseries.csv");
    let png_uri = format!("{prefix}/summary.png");
    let json_uri = format!("{prefix}/telemetry.json");

    let base_meta = |format: &str| {
        let mut m = BTreeMap::new();
        m.insert("format".to_string(), format.to_string());
        m.insert("study".to_string(), spec.study_name.clone());
        m.insert("mode".to_string(), spec.mode.as_str().to_string());
        m.insert(
            "stability".to_string(),
            stability_status.as_str().to_string(),
        );
        m.insert("compliant".to_string(), compliance.compliant.to_string());
        m
    };

    let mut csv_meta = base_meta("csv");
    csv_meta.insert("sample_count".to_string(), times.len().to_string());
    csv_meta.insert("sha256".to_string(), csv_sha256.clone());
    let csv_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        csv_bytes.to_vec(),
        csv_meta,
    );

    let mut png_meta = base_meta("png");
    png_meta.insert("width".to_string(), PLOT_WIDTH.to_string());
    png_meta.insert("height".to_string(), PLOT_HEIGHT.to_string());
    png_meta.insert("sha256".to_string(), png_sha256.clone());
    let png_id = db.upsert(
        png_uri.clone(),
        AssetKind::Texture,
        png_bytes.clone(),
        png_meta,
    );

    let mut json_meta = base_meta("json");
    json_meta.insert("schema".to_string(), CONTROL_SIM_SCHEMA.to_string());
    json_meta.insert("csv_sha256".to_string(), csv_sha256.clone());
    json_meta.insert("png_sha256".to_string(), png_sha256.clone());
    json_meta.insert("sha256".to_string(), json_sha256.clone());
    let json_id = db.upsert(
        json_uri.clone(),
        AssetKind::Generic,
        json_bytes.to_vec(),
        json_meta,
    );

    // Dependency edges: plot depends on timeseries; telemetry report depends on both.
    db.add_dependency(png_id, csv_id)
        .map_err(|e| ControlSimBridgeError::AssetDb(e.to_string()))?;
    db.add_dependency(json_id, csv_id)
        .map_err(|e| ControlSimBridgeError::AssetDb(e.to_string()))?;
    db.add_dependency(json_id, png_id)
        .map_err(|e| ControlSimBridgeError::AssetDb(e.to_string()))?;

    Ok(ControlSimBridgeReport {
        study_name: spec.study_name.clone(),
        mode: spec.mode.as_str().to_string(),
        plant_order: plant.order(),
        closed_loop_order: closed_loop.order(),
        open_loop_num: open_loop.num().to_vec(),
        open_loop_den: open_loop.den().to_vec(),
        closed_loop_num: closed_loop.num().to_vec(),
        closed_loop_den: closed_loop.den().to_vec(),
        dc_gain,
        routh,
        stability_status,
        is_stable,
        margins,
        step_metrics,
        tracking_integrals,
        discrete_tracking_integrals: discrete_trace.map(|t| t.integrals),
        compliance,
        sample_count: times.len(),
        bode_point_count: bode_pts.len(),
        csv: ArtifactRef {
            path: csv_path,
            uri: csv_uri,
            asset_id: csv_id,
            sha256: csv_sha256,
            size_bytes: csv_bytes.len(),
        },
        plot_png: ArtifactRef {
            path: png_path,
            uri: png_uri,
            asset_id: png_id,
            sha256: png_sha256,
            size_bytes: png_bytes.len(),
        },
        telemetry_json: ArtifactRef {
            path: json_path,
            uri: json_uri,
            asset_id: json_id,
            sha256: json_sha256,
            size_bytes: json_bytes.len(),
        },
        telemetry_json_text,
    })
}
