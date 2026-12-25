//! Pure-std `forge.workflow-report.v1` Cross-Studio Execution Report Generator.
//!
//! Builds deterministic, fail-closed execution reports from a [`WorkflowManifest`] and an
//! optional [`WorkflowRunJournal`], computing:
//! - Per-studio step counts and studio-level execution metrics
//! - Complete step status breakdown (`succeeded`, `cached`, `failed`, `skipped`, `pending`)
//! - Total, per-studio, per-step, and critical-path durations
//! - Deterministic critical-path analysis through the workflow DAG
//! - Sorted artifact inventory with SHA-256 digests
//!
//! Deterministic exporters render the report to canonical JSON ([`WorkflowExecutionReport::render_json`]),
//! safely escaped GitHub-Flavored Markdown ([`WorkflowExecutionReport::render_markdown`]), and
//! status-colored Graphviz DOT with critical-path edge highlighting
//! ([`WorkflowExecutionReport::render_dot`]).
//!
//! Like [`crate::workflow_mcp`], this module stays strictly separate from [`crate::mcp::tools_list`]
//! so the core MCP tool catalog remains within its 900-token budget.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as FmtWrite};
use std::fs::{self, OpenOptions};
use std::io::Write as IoWrite;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use agent_api::json::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::{
    MAX_WORKFLOW_STEPS, StudioKind, WorkflowError, WorkflowManifest, WorkflowStep,
};
use agent_api::workflow_runner::{
    MAX_ARTIFACT_PATH_BYTES, MAX_STEP_ARTIFACTS, MAX_STEP_SUMMARY_BYTES, StepRunRecord, StepStatus,
    WorkflowRunError, WorkflowRunJournal,
};
use foundation::json::to_json_canonical;
use foundation::sha256::sha256_hex;

/// Schema identifier carried by every `forge.workflow-report.v1` execution report.
pub const WORKFLOW_REPORT_SCHEMA: &str = "forge.workflow-report.v1";

/// Hard upper bound on workflow steps accepted by the report generator.
pub const MAX_REPORT_STEPS: usize = MAX_WORKFLOW_STEPS;

/// Hard upper bound on DAG dependency edges (`MAX_REPORT_STEPS * (MAX_REPORT_STEPS - 1) / 2`).
pub const MAX_REPORT_EDGES: usize = MAX_REPORT_STEPS * (MAX_REPORT_STEPS - 1) / 2;

/// Hard upper bound on total artifacts recorded across all steps in one report.
pub const MAX_REPORT_ARTIFACTS: usize = MAX_REPORT_STEPS * MAX_STEP_ARTIFACTS;

/// Default maximum Unicode scalar values emitted for a step summary in Markdown tables.
pub const DEFAULT_MAX_SUMMARY_CHARS: usize = 160;

/// Maximum length in bytes of workflow name / description metadata accepted by the report.
const MAX_REPORT_TEXT_BYTES: usize = 1024;

/// Configuration bounds for [`WorkflowExecutionReport::generate_with_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowReportConfig {
    /// Maximum accepted step count (always clamped to [`MAX_REPORT_STEPS`]).
    pub max_steps: usize,
    /// Maximum accepted DAG dependency edge count (always clamped to [`MAX_REPORT_EDGES`]).
    pub max_edges: usize,
    /// Maximum accepted total artifact count across all steps (always clamped to [`MAX_REPORT_ARTIFACTS`]).
    pub max_artifacts: usize,
}

impl Default for WorkflowReportConfig {
    fn default() -> Self {
        Self {
            max_steps: MAX_REPORT_STEPS,
            max_edges: MAX_REPORT_EDGES,
            max_artifacts: MAX_REPORT_ARTIFACTS,
        }
    }
}

impl WorkflowReportConfig {
    fn effective_max_steps(&self) -> usize {
        self.max_steps.min(MAX_REPORT_STEPS)
    }

    fn effective_max_edges(&self) -> usize {
        self.max_edges.min(MAX_REPORT_EDGES)
    }

    fn effective_max_artifacts(&self) -> usize {
        self.max_artifacts.min(MAX_REPORT_ARTIFACTS)
    }
}

/// Fail-closed validation and export errors for `forge.workflow-report.v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowReportError {
    /// Underlying `forge.workflow.v1` manifest validation or parse failure.
    Manifest(WorkflowError),
    /// Underlying `forge.workflow-run.v1` journal validation or parse failure.
    Journal(WorkflowRunError),
    /// Workflow graph or artifact inventory exceeds configured/hard bounds.
    GraphTooLarge {
        kind: &'static str,
        count: usize,
        limit: usize,
    },
    /// Manifest and journal disagree on workflow identity (`workflow_name` or `manifest_sha256`).
    ManifestJournalMismatch {
        field: &'static str,
        manifest: String,
        journal: String,
    },
    /// Manifest and journal disagree on step IDs or step definitions.
    StepMismatch { step_id: String, reason: String },
    /// A step references a missing dependency or depends on itself.
    InvalidStepReference { step_id: String, dependency: String },
    /// Disallowed control characters were detected in untrusted input.
    InvalidControlChars { context: String, detail: String },
    /// An artifact path or SHA-256 digest failed strict validation.
    InvalidArtifact {
        step_id: String,
        path: String,
        reason: String,
    },
    /// Output path failed sandbox/symlink safety checks.
    UnsafePath { path: String, reason: String },
    /// Filesystem I/O failure while writing a sandboxed report file.
    Io(String),
}

impl WorkflowReportError {
    /// Stable machine-readable error code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Manifest(_) => "invalid_manifest",
            Self::Journal(_) => "invalid_journal",
            Self::GraphTooLarge { .. } => "graph_too_large",
            Self::ManifestJournalMismatch { .. } => "manifest_journal_mismatch",
            Self::StepMismatch { .. } => "step_mismatch",
            Self::InvalidStepReference { .. } => "invalid_step_reference",
            Self::InvalidControlChars { .. } => "invalid_control_chars",
            Self::InvalidArtifact { .. } => "invalid_artifact",
            Self::UnsafePath { .. } => "unsafe_path",
            Self::Io(_) => "io_error",
        }
    }

    /// Compact structured JSON representation of this error.
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields = vec![
            ("ok", JsonValue::Bool(false)),
            ("code", JsonValue::String(self.code().to_owned())),
            ("message", JsonValue::String(self.to_string())),
        ];
        match self {
            Self::GraphTooLarge { kind, count, limit } => {
                fields.push(("kind", JsonValue::String((*kind).to_owned())));
                fields.push(("count", usize_to_json(*count)));
                fields.push(("limit", usize_to_json(*limit)));
            }
            Self::ManifestJournalMismatch {
                field,
                manifest,
                journal,
            } => {
                fields.push(("field", JsonValue::String((*field).to_owned())));
                fields.push(("manifest", JsonValue::String(manifest.clone())));
                fields.push(("journal", JsonValue::String(journal.clone())));
            }
            Self::StepMismatch { step_id, .. } => {
                fields.push(("step_id", JsonValue::String(step_id.clone())));
            }
            Self::InvalidStepReference {
                step_id,
                dependency,
            } => {
                fields.push(("step_id", JsonValue::String(step_id.clone())));
                fields.push(("dependency", JsonValue::String(dependency.clone())));
            }
            Self::InvalidControlChars { context, .. } => {
                fields.push(("context", JsonValue::String(context.clone())));
            }
            Self::InvalidArtifact { step_id, path, .. } => {
                fields.push(("step_id", JsonValue::String(step_id.clone())));
                fields.push(("path", JsonValue::String(path.clone())));
            }
            Self::UnsafePath { path, .. } => {
                fields.push(("path", JsonValue::String(path.clone())));
            }
            Self::Manifest(_) | Self::Journal(_) | Self::Io(_) => {}
        }
        json_obj(fields)
    }
}

impl fmt::Display for WorkflowReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(err) => write!(f, "invalid workflow manifest: {err}"),
            Self::Journal(err) => write!(f, "invalid workflow run journal: {err}"),
            Self::GraphTooLarge { kind, count, limit } => {
                write!(
                    f,
                    "workflow graph {kind} count {count} exceeds limit {limit}"
                )
            }
            Self::ManifestJournalMismatch {
                field,
                manifest,
                journal,
            } => write!(
                f,
                "manifest/journal mismatch on '{field}': manifest has '{manifest}', journal has '{journal}'"
            ),
            Self::StepMismatch { step_id, reason } => {
                write!(f, "manifest/journal mismatch on step '{step_id}': {reason}")
            }
            Self::InvalidStepReference {
                step_id,
                dependency,
            } => write!(
                f,
                "step '{step_id}' has invalid dependency reference '{dependency}'"
            ),
            Self::InvalidControlChars { context, detail } => {
                write!(f, "disallowed control characters in {context}: {detail}")
            }
            Self::InvalidArtifact {
                step_id,
                path,
                reason,
            } => write!(f, "step '{step_id}' artifact '{path}' is invalid: {reason}"),
            Self::UnsafePath { path, reason } => {
                write!(f, "unsafe report export path '{path}': {reason}")
            }
            Self::Io(msg) => write!(f, "report export I/O error: {msg}"),
        }
    }
}

impl std::error::Error for WorkflowReportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest(err) => Some(err),
            Self::Journal(err) => Some(err),
            _ => None,
        }
    }
}

/// Overall execution outcome represented by a [`WorkflowExecutionReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReportOutcome {
    /// No run journal was supplied; report reflects the static workflow plan.
    Planned,
    /// Run journal supplied and every step completed (`Succeeded` or `Cached`).
    Succeeded,
    /// Run journal supplied and at least one step failed.
    Failed,
    /// Run journal supplied with no failures, but at least one step remained `Pending` or `Skipped`.
    Incomplete,
}

impl ReportOutcome {
    /// Stable snake_case wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Incomplete => "incomplete",
        }
    }
}

impl fmt::Display for ReportOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Counts of steps in each of the five [`StepStatus`] states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusBreakdown {
    pub succeeded: usize,
    pub cached: usize,
    pub failed: usize,
    pub skipped: usize,
    pub pending: usize,
}

impl StatusBreakdown {
    /// Increments the counter for `status`.
    fn record(&mut self, status: StepStatus) {
        match status {
            StepStatus::Succeeded => self.succeeded += 1,
            StepStatus::Cached => self.cached += 1,
            StepStatus::Failed => self.failed += 1,
            StepStatus::Skipped => self.skipped += 1,
            StepStatus::Pending => self.pending += 1,
        }
    }

    /// Total steps counted across all statuses.
    pub const fn total(&self) -> usize {
        self.succeeded + self.cached + self.failed + self.skipped + self.pending
    }

    /// Completed steps (`succeeded + cached`).
    pub const fn completed(&self) -> usize {
        self.succeeded + self.cached
    }

    /// Returns the count for one [`StepStatus`].
    pub const fn count(&self, status: StepStatus) -> usize {
        match status {
            StepStatus::Succeeded => self.succeeded,
            StepStatus::Cached => self.cached,
            StepStatus::Failed => self.failed,
            StepStatus::Skipped => self.skipped,
            StepStatus::Pending => self.pending,
        }
    }

    /// Serializes this status breakdown as a canonical [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        json_obj(vec![
            ("succeeded", usize_to_json(self.succeeded)),
            ("cached", usize_to_json(self.cached)),
            ("failed", usize_to_json(self.failed)),
            ("skipped", usize_to_json(self.skipped)),
            ("pending", usize_to_json(self.pending)),
        ])
    }
}

/// Per-studio execution metrics aggregated across all steps belonging to that studio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioMetrics {
    pub studio: String,
    pub step_count: usize,
    pub status_breakdown: StatusBreakdown,
    pub total_duration_ms: u64,
    pub artifact_count: usize,
}

impl StudioMetrics {
    /// Serializes this studio summary as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        json_obj(vec![
            ("studio", JsonValue::String(self.studio.clone())),
            ("step_count", usize_to_json(self.step_count)),
            ("status_breakdown", self.status_breakdown.to_json_value()),
            ("total_duration_ms", u64_to_json(self.total_duration_ms)),
            ("artifact_count", usize_to_json(self.artifact_count)),
        ])
    }
}

/// Per-step execution and DAG telemetry inside a [`WorkflowExecutionReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepReport {
    pub id: String,
    pub studio: StudioKind,
    pub verb: String,
    pub args: Vec<String>,
    /// Upstream dependency step IDs, sorted lexicographically.
    pub depends_on: Vec<String>,
    /// Declared `produces` URIs from the manifest, sorted lexicographically.
    pub produces: Vec<String>,
    /// Zero-based topological execution wave (`0` = root with no dependencies).
    pub wave: usize,
    pub status: StepStatus,
    pub duration_ms: u64,
    pub cache_key: Option<String>,
    pub summary: String,
    /// Relative artifact path to lowercase hex SHA-256 digest.
    pub artifacts: BTreeMap<String, String>,
    pub on_critical_path: bool,
}

impl StepReport {
    /// Serializes this step report as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        let artifacts_map: BTreeMap<String, JsonValue> = self
            .artifacts
            .iter()
            .map(|(path, digest)| (path.clone(), JsonValue::String(digest.clone())))
            .collect();
        json_obj(vec![
            ("id", JsonValue::String(self.id.clone())),
            ("studio", JsonValue::String(self.studio.as_str().to_owned())),
            ("verb", JsonValue::String(self.verb.clone())),
            ("args", str_array(&self.args)),
            ("depends_on", str_array(&self.depends_on)),
            ("produces", str_array(&self.produces)),
            ("wave", usize_to_json(self.wave)),
            ("status", JsonValue::String(self.status.as_str().to_owned())),
            ("duration_ms", u64_to_json(self.duration_ms)),
            (
                "cache_key",
                self.cache_key
                    .as_ref()
                    .map_or(JsonValue::Null, |k| JsonValue::String(k.clone())),
            ),
            ("summary", JsonValue::String(self.summary.clone())),
            ("artifacts", JsonValue::Object(artifacts_map)),
            ("on_critical_path", JsonValue::Bool(self.on_critical_path)),
        ])
    }
}

/// One artifact entry in the report's deterministic artifact inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactInventoryEntry {
    pub path: String,
    pub sha256: String,
    pub step_id: String,
    pub studio: StudioKind,
}

impl ArtifactInventoryEntry {
    /// Serializes this artifact entry as a [`JsonValue`] object.
    pub fn to_json_value(&self) -> JsonValue {
        json_obj(vec![
            ("path", JsonValue::String(self.path.clone())),
            ("sha256", JsonValue::String(self.sha256.clone())),
            ("step_id", JsonValue::String(self.step_id.clone())),
            ("studio", JsonValue::String(self.studio.as_str().to_owned())),
        ])
    }
}

/// Supported file export formats for [`WorkflowExecutionReport::write_to_sandbox`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReportFormat {
    Json,
    Markdown,
    Dot,
}

impl ReportFormat {
    /// Canonical file extension for this format.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Markdown => "md",
            Self::Dot => "dot",
        }
    }
}

/// Metadata returned when a report is written via [`WorkflowExecutionReport::write_to_sandbox`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFileRecord {
    pub path: PathBuf,
    pub format: ReportFormat,
    pub bytes: usize,
    pub sha256: String,
}

/// Deterministic `forge.workflow-report.v1` cross-studio execution report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowExecutionReport {
    pub schema: String,
    pub workflow_name: String,
    pub description: Option<String>,
    /// SHA-256 hex digest of [`WorkflowManifest::to_json`].
    pub manifest_sha256: String,
    /// `true` when constructed with a [`WorkflowRunJournal`]; `false` for manifest-only plans.
    pub has_journal: bool,
    pub outcome: ReportOutcome,
    pub step_count: usize,
    pub edge_count: usize,
    pub wave_count: usize,
    pub max_parallelism: usize,
    pub status_breakdown: StatusBreakdown,
    pub total_duration_ms: u64,
    /// Ordered step IDs along the DAG critical path.
    pub critical_path: Vec<String>,
    /// Sum of `duration_ms` across the steps in [`Self::critical_path`].
    pub critical_path_duration_ms: u64,
    /// Per-studio step counts keyed by studio wire name.
    pub studio_counts: BTreeMap<String, usize>,
    /// Per-studio metrics keyed by studio wire name.
    pub studios: BTreeMap<String, StudioMetrics>,
    /// Steps in deterministic topological execution order.
    pub steps: Vec<StepReport>,
    /// Deterministic artifact inventory sorted by `(path, step_id)`.
    pub artifacts: Vec<ArtifactInventoryEntry>,
}

impl WorkflowExecutionReport {
    /// Builds a validated `forge.workflow-report.v1` report using default bounds.
    pub fn generate(
        manifest: &WorkflowManifest,
        journal: Option<&WorkflowRunJournal>,
    ) -> Result<Self, WorkflowReportError> {
        Self::generate_with_config(manifest, journal, &WorkflowReportConfig::default())
    }

    /// Builds a validated `forge.workflow-report.v1` report using custom graph/artifact bounds.
    pub fn generate_with_config(
        manifest: &WorkflowManifest,
        journal: Option<&WorkflowRunJournal>,
        config: &WorkflowReportConfig,
    ) -> Result<Self, WorkflowReportError> {
        let edge_count = validate_manifest_inputs(manifest, config)?;
        let order = manifest.execution_order().map_err(map_manifest_error)?;

        let manifest_sha256 = sha256_hex(manifest.to_json().as_bytes());
        let journal_by_id: BTreeMap<&str, &StepRunRecord> = match journal {
            Some(j) => {
                validate_journal_and_alignment(manifest, j, &manifest_sha256, config)?;
                j.steps.iter().map(|rec| (rec.id.as_str(), rec)).collect()
            }
            None => BTreeMap::new(),
        };

        let (wave_levels, wave_count, max_parallelism) = compute_wave_levels(&manifest.steps)?;
        let duration_by_id: BTreeMap<&str, u64> = order
            .iter()
            .map(|step| {
                let dur = journal_by_id
                    .get(step.id.as_str())
                    .map_or(0, |rec| rec.duration_ms);
                (step.id.as_str(), dur)
            })
            .collect();

        let (critical_path, critical_path_duration_ms) =
            compute_critical_path(&order, &duration_by_id);
        let critical_set: BTreeSet<&str> = critical_path.iter().map(String::as_str).collect();

        let mut status_breakdown = StatusBreakdown::default();
        let mut studio_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut studios: BTreeMap<String, StudioMetrics> = BTreeMap::new();
        let mut steps = Vec::with_capacity(order.len());
        let mut artifacts = Vec::new();
        let mut total_duration_ms = 0u64;

        for step in &order {
            let rec = journal_by_id.get(step.id.as_str()).copied();
            let status = rec.map_or(StepStatus::Pending, |r| r.status);
            let duration_ms = rec.map_or(0, |r| r.duration_ms);
            let cache_key = rec.and_then(|r| r.cache_key.clone());
            let summary = rec.map_or_else(String::new, |r| r.summary.clone());
            let step_artifacts = rec.map_or_else(BTreeMap::new, |r| r.artifacts.clone());

            status_breakdown.record(status);
            total_duration_ms = total_duration_ms.saturating_add(duration_ms);

            let studio_key = step.studio.as_str().to_owned();
            *studio_counts.entry(studio_key.clone()).or_insert(0) += 1;
            let studio_entry = studios
                .entry(studio_key.clone())
                .or_insert_with(|| StudioMetrics {
                    studio: studio_key,
                    step_count: 0,
                    status_breakdown: StatusBreakdown::default(),
                    total_duration_ms: 0,
                    artifact_count: 0,
                });
            studio_entry.step_count += 1;
            studio_entry.status_breakdown.record(status);
            studio_entry.total_duration_ms =
                studio_entry.total_duration_ms.saturating_add(duration_ms);
            studio_entry.artifact_count += step_artifacts.len();

            for (path, digest) in &step_artifacts {
                artifacts.push(ArtifactInventoryEntry {
                    path: path.clone(),
                    sha256: digest.clone(),
                    step_id: step.id.clone(),
                    studio: step.studio,
                });
            }

            let mut depends_on = step.depends_on.clone();
            depends_on.sort();
            let mut produces = step.produces.clone();
            produces.sort();

            steps.push(StepReport {
                id: step.id.clone(),
                studio: step.studio,
                verb: step.verb.clone(),
                args: step.args.clone(),
                depends_on,
                produces,
                wave: wave_levels.get(step.id.as_str()).copied().unwrap_or(0),
                status,
                duration_ms,
                cache_key,
                summary,
                artifacts: step_artifacts,
                on_critical_path: critical_set.contains(step.id.as_str()),
            });
        }

        artifacts.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.step_id.cmp(&b.step_id)));

        let has_journal = journal.is_some();
        let outcome = if !has_journal {
            ReportOutcome::Planned
        } else if status_breakdown.failed > 0 {
            ReportOutcome::Failed
        } else if status_breakdown.completed() == steps.len() {
            ReportOutcome::Succeeded
        } else {
            ReportOutcome::Incomplete
        };

        Ok(Self {
            schema: WORKFLOW_REPORT_SCHEMA.to_owned(),
            workflow_name: manifest.name.clone(),
            description: manifest.description.clone(),
            manifest_sha256,
            has_journal,
            outcome,
            step_count: steps.len(),
            edge_count,
            wave_count,
            max_parallelism,
            status_breakdown,
            total_duration_ms,
            critical_path,
            critical_path_duration_ms,
            studio_counts,
            studios,
            steps,
            artifacts,
        })
    }

    /// Parses and validates raw JSON manifest and optional JSON journal strings, then builds a report.
    pub fn from_json_inputs(
        manifest_json: &str,
        journal_json: Option<&str>,
    ) -> Result<Self, WorkflowReportError> {
        Self::from_json_inputs_with_config(
            manifest_json,
            journal_json,
            &WorkflowReportConfig::default(),
        )
    }

    /// Parses and validates raw JSON inputs with custom report configuration bounds.
    pub fn from_json_inputs_with_config(
        manifest_json: &str,
        journal_json: Option<&str>,
        config: &WorkflowReportConfig,
    ) -> Result<Self, WorkflowReportError> {
        let manifest =
            WorkflowManifest::from_json_str(manifest_json).map_err(map_manifest_error)?;
        let journal = match journal_json {
            Some(raw) => {
                Some(WorkflowRunJournal::from_json_str(raw).map_err(WorkflowReportError::Journal)?)
            }
            None => None,
        };
        Self::generate_with_config(&manifest, journal.as_ref(), config)
    }

    /// Returns directed dependency edges `(from_step_id, to_step_id)` along [`Self::critical_path`].
    pub fn critical_path_edges(&self) -> Vec<(&str, &str)> {
        self.critical_path
            .windows(2)
            .map(|w| (w[0].as_str(), w[1].as_str()))
            .collect()
    }

    /// Serializes this report into a structured [`JsonValue`].
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields = vec![
            ("schema", JsonValue::String(self.schema.clone())),
            (
                "workflow_name",
                JsonValue::String(self.workflow_name.clone()),
            ),
        ];
        if let Some(desc) = &self.description {
            fields.push(("description", JsonValue::String(desc.clone())));
        }
        fields.push((
            "manifest_sha256",
            JsonValue::String(self.manifest_sha256.clone()),
        ));
        fields.push(("has_journal", JsonValue::Bool(self.has_journal)));
        fields.push((
            "outcome",
            JsonValue::String(self.outcome.as_str().to_owned()),
        ));
        fields.push(("step_count", usize_to_json(self.step_count)));
        fields.push(("edge_count", usize_to_json(self.edge_count)));
        fields.push(("wave_count", usize_to_json(self.wave_count)));
        fields.push(("max_parallelism", usize_to_json(self.max_parallelism)));
        fields.push(("status_breakdown", self.status_breakdown.to_json_value()));
        fields.push(("total_duration_ms", u64_to_json(self.total_duration_ms)));
        fields.push(("critical_path", str_array(&self.critical_path)));
        fields.push((
            "critical_path_duration_ms",
            u64_to_json(self.critical_path_duration_ms),
        ));

        let studio_counts_obj: BTreeMap<String, JsonValue> = self
            .studio_counts
            .iter()
            .map(|(k, v)| (k.clone(), usize_to_json(*v)))
            .collect();
        fields.push(("studio_counts", JsonValue::Object(studio_counts_obj)));

        let studios_obj: BTreeMap<String, JsonValue> = self
            .studios
            .iter()
            .map(|(k, v)| (k.clone(), v.to_json_value()))
            .collect();
        fields.push(("studios", JsonValue::Object(studios_obj)));

        fields.push((
            "steps",
            JsonValue::Array(self.steps.iter().map(StepReport::to_json_value).collect()),
        ));
        fields.push((
            "artifacts",
            JsonValue::Array(
                self.artifacts
                    .iter()
                    .map(ArtifactInventoryEntry::to_json_value)
                    .collect(),
            ),
        ));
        json_obj(fields)
    }

    /// Renders this report as canonical deterministic JSON (sorted keys, compact RFC 8259).
    pub fn render_json(&self) -> String {
        let value = self.to_json_value();
        // Tree contains only strings, booleans, integers, nulls, arrays, and objects (no floats).
        to_json_canonical(&value).expect("workflow execution report JSON always serializes")
    }

    /// Renders this report as clean, deterministic GitHub-Flavored Markdown with safely escaped
    /// table cells and control characters.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# Workflow Execution Report: {}",
            escape_markdown(&self.workflow_name)
        );
        out.push('\n');

        if let Some(desc) = &self.description {
            let _ = writeln!(out, "> {}", escape_markdown(desc));
            out.push('\n');
        }

        let _ = writeln!(out, "- **Schema:** `{}`", escape_markdown(&self.schema));
        let mode = if self.has_journal {
            "Journaled execution"
        } else {
            "Manifest plan only"
        };
        let _ = writeln!(out, "- **Mode:** {mode} (`{}`)", self.outcome.as_str());
        let _ = writeln!(
            out,
            "- **Manifest SHA-256:** `{}`",
            escape_markdown(&self.manifest_sha256)
        );
        let _ = writeln!(
            out,
            "- **Graph:** {} steps, {} edges, {} waves (max parallelism {})",
            self.step_count, self.edge_count, self.wave_count, self.max_parallelism
        );
        let _ = writeln!(
            out,
            "- **Status Breakdown:** succeeded={}, cached={}, failed={}, skipped={}, pending={}",
            self.status_breakdown.succeeded,
            self.status_breakdown.cached,
            self.status_breakdown.failed,
            self.status_breakdown.skipped,
            self.status_breakdown.pending
        );
        let _ = writeln!(out, "- **Total Duration:** {} ms", self.total_duration_ms);
        out.push('\n');

        // Critical Path
        out.push_str("## Critical Path\n\n");
        if self.critical_path.is_empty() {
            out.push_str("_None_\n\n");
        } else {
            let chain: Vec<String> = self
                .critical_path
                .iter()
                .map(|id| format!("`{}`", escape_markdown(id)))
                .collect();
            let _ = writeln!(
                out,
                "- **Steps ({}):** {}",
                self.critical_path.len(),
                chain.join(" -> ")
            );
            let _ = writeln!(
                out,
                "- **Critical Path Duration:** {} ms\n",
                self.critical_path_duration_ms
            );
        }

        // Studio Breakdown Table
        out.push_str("## Studio Breakdown\n\n");
        out.push_str("| Studio | Steps | Succeeded | Cached | Failed | Skipped | Pending | Duration (ms) | Artifacts |\n");
        out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
        for metrics in self.studios.values() {
            let b = &metrics.status_breakdown;
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} |",
                escape_markdown(&metrics.studio),
                metrics.step_count,
                b.succeeded,
                b.cached,
                b.failed,
                b.skipped,
                b.pending,
                metrics.total_duration_ms,
                metrics.artifact_count
            );
        }
        out.push('\n');

        // Step Status Table
        out.push_str("## Step Status\n\n");
        out.push_str("| Step | Studio | Verb | Wave | Status | Duration (ms) | Critical | Depends On | Summary |\n");
        out.push_str("| --- | --- | --- | ---: | --- | ---: | --- | --- | --- |\n");
        for step in &self.steps {
            let deps = if step.depends_on.is_empty() {
                "-".to_owned()
            } else {
                step.depends_on
                    .iter()
                    .map(|d| format!("`{}`", escape_markdown(d)))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let summary_cell = if step.summary.is_empty() {
                "-".to_owned()
            } else {
                escape_markdown(&truncate_chars(&step.summary, DEFAULT_MAX_SUMMARY_CHARS))
            };
            let critical = if step.on_critical_path { "yes" } else { "no" };
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | {} | {} | {} | {} | {} | {} |",
                escape_markdown(&step.id),
                escape_markdown(step.studio.as_str()),
                escape_markdown(&step.verb),
                step.wave,
                step.status.as_str(),
                step.duration_ms,
                critical,
                deps,
                summary_cell
            );
        }
        out.push('\n');

        // Artifact Inventory Table
        out.push_str("## Artifact Inventory\n\n");
        if self.artifacts.is_empty() {
            out.push_str("_No artifacts recorded._\n");
        } else {
            out.push_str("| Path | SHA-256 | Step | Studio |\n");
            out.push_str("| --- | --- | --- | --- |\n");
            for entry in &self.artifacts {
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | `{}` | `{}` |",
                    escape_markdown(&entry.path),
                    escape_markdown(&entry.sha256),
                    escape_markdown(&entry.step_id),
                    escape_markdown(entry.studio.as_str())
                );
            }
        }

        out
    }

    /// Renders the workflow DAG as deterministic Graphviz DOT with status-colored nodes and
    /// highlighted critical-path edges.
    pub fn render_dot(&self) -> String {
        let mut out = String::new();
        out.push_str("digraph \"forge_workflow_report\" {\n");
        out.push_str("  rankdir=LR;\n");
        let graph_label = format!(
            "{} ({}, {} ms)",
            escape_dot_string(&self.workflow_name),
            self.outcome.as_str(),
            self.total_duration_ms
        );
        let _ = writeln!(
            out,
            "  graph [fontname=\"Helvetica\", labelloc=\"t\", label=\"{graph_label}\"];"
        );
        out.push_str(
            "  node [shape=box, style=\"rounded,filled\", fontname=\"Helvetica\", fontsize=10];\n",
        );
        out.push_str("  edge [fontname=\"Helvetica\", fontsize=9];\n\n");

        for step in &self.steps {
            let (fillcolor, default_border) = dot_status_colors(step.status);
            let (border_color, penwidth) = if step.on_critical_path {
                ("#dc2626", "2.5")
            } else {
                (default_border, "1.2")
            };
            let node_id = escape_dot_string(&step.id);
            let label = format!(
                "{}\\n{} :: {}\\n{} ({} ms)",
                escape_dot_string(&step.id),
                escape_dot_string(step.studio.as_str()),
                escape_dot_string(&step.verb),
                step.status.as_str(),
                step.duration_ms
            );
            let _ = writeln!(
                out,
                "  \"{node_id}\" [label=\"{label}\", fillcolor=\"{fillcolor}\", color=\"{border_color}\", penwidth={penwidth}];"
            );
        }

        let critical_edges: BTreeSet<(&str, &str)> =
            self.critical_path_edges().into_iter().collect();

        let mut all_edges: Vec<(&str, &str)> = Vec::with_capacity(self.edge_count);
        for step in &self.steps {
            for dep in &step.depends_on {
                all_edges.push((dep.as_str(), step.id.as_str()));
            }
        }
        all_edges.sort_unstable();

        if !all_edges.is_empty() {
            out.push('\n');
            for (from, to) in all_edges {
                let from_esc = escape_dot_string(from);
                let to_esc = escape_dot_string(to);
                if critical_edges.contains(&(from, to)) {
                    let _ = writeln!(
                        out,
                        "  \"{from_esc}\" -> \"{to_esc}\" [color=\"#dc2626\", penwidth=2.5, style=\"bold\", label=\"critical\"];"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  \"{from_esc}\" -> \"{to_esc}\" [color=\"#64748b\", penwidth=1.0];"
                    );
                }
            }
        }

        out.push_str("}\n");
        out
    }

    /// Renders this report in `format`.
    pub fn render(&self, format: ReportFormat) -> String {
        match format {
            ReportFormat::Json => self.render_json(),
            ReportFormat::Markdown => self.render_markdown(),
            ReportFormat::Dot => self.render_dot(),
        }
    }

    /// Writes the rendered report safely inside `root` at `relative_path`.
    ///
    /// Enforces path safety (rejects `..`, absolute paths, drive prefixes, backslashes, and
    /// control characters), refuses symlinks on `root`, intermediate directories, and target
    /// files via `symlink_metadata` (`lstat`), and writes via an exclusive temporary file
    /// renamed into place.
    pub fn write_to_sandbox(
        &self,
        root: &Path,
        relative_path: &str,
        format: ReportFormat,
    ) -> Result<ReportFileRecord, WorkflowReportError> {
        let rel = validate_sandbox_relative_path(relative_path)?;

        let root_meta = fs::symlink_metadata(root).map_err(|e| {
            WorkflowReportError::Io(format!(
                "cannot stat sandbox root '{}': {e}",
                root.display()
            ))
        })?;
        if root_meta.file_type().is_symlink() {
            return Err(WorkflowReportError::UnsafePath {
                path: root.display().to_string(),
                reason: "sandbox root must not be a symlink".to_owned(),
            });
        }
        if !root_meta.file_type().is_dir() {
            return Err(WorkflowReportError::UnsafePath {
                path: root.display().to_string(),
                reason: "sandbox root is not a directory".to_owned(),
            });
        }

        let canonical_root = foundation::path::canonicalize(root).map_err(|e| {
            WorkflowReportError::Io(format!(
                "cannot canonicalize sandbox root '{}': {e}",
                root.display()
            ))
        })?;

        let components: Vec<_> = rel.components().collect();
        let mut cursor = canonical_root.clone();
        for (idx, comp) in components.iter().enumerate() {
            let Component::Normal(seg) = comp else {
                return Err(WorkflowReportError::UnsafePath {
                    path: relative_path.to_owned(),
                    reason: "unexpected non-normal path component".to_owned(),
                });
            };
            cursor.push(seg);
            let is_last = idx + 1 == components.len();
            if !is_last {
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(WorkflowReportError::UnsafePath {
                                path: relative_path.to_owned(),
                                reason: "intermediate directory must not be a symlink".to_owned(),
                            });
                        }
                        if !meta.file_type().is_dir() {
                            return Err(WorkflowReportError::UnsafePath {
                                path: relative_path.to_owned(),
                                reason: "intermediate path segment is not a directory".to_owned(),
                            });
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        fs::create_dir(&cursor).map_err(|err| {
                            WorkflowReportError::Io(format!(
                                "failed to create directory for '{relative_path}': {err}"
                            ))
                        })?;
                        let created = fs::symlink_metadata(&cursor).map_err(|err| {
                            WorkflowReportError::Io(format!(
                                "failed to stat created directory for '{relative_path}': {err}"
                            ))
                        })?;
                        if created.file_type().is_symlink() || !created.file_type().is_dir() {
                            return Err(WorkflowReportError::UnsafePath {
                                path: relative_path.to_owned(),
                                reason: "created intermediate directory failed safety check"
                                    .to_owned(),
                            });
                        }
                    }
                    Err(e) => {
                        return Err(WorkflowReportError::Io(format!(
                            "failed to stat intermediate directory for '{relative_path}': {e}"
                        )));
                    }
                }
            }
        }

        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(WorkflowReportError::UnsafePath {
                        path: relative_path.to_owned(),
                        reason: "target path must not be a symlink".to_owned(),
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(WorkflowReportError::UnsafePath {
                        path: relative_path.to_owned(),
                        reason: "target path exists and is not a regular file".to_owned(),
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(WorkflowReportError::Io(format!(
                    "failed to stat target '{relative_path}': {e}"
                )));
            }
        }

        let parent = cursor
            .parent()
            .ok_or_else(|| WorkflowReportError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "target path has no parent directory".to_owned(),
            })?;
        let canonical_parent = foundation::path::canonicalize(parent).map_err(|e| {
            WorkflowReportError::Io(format!(
                "failed to canonicalize parent for '{relative_path}': {e}"
            ))
        })?;
        if !canonical_parent.starts_with(&canonical_root) {
            return Err(WorkflowReportError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "resolved target parent escapes sandbox root".to_owned(),
            });
        }

        let rendered = self.render(format);
        let bytes = rendered.as_bytes();
        let sha256 = sha256_hex(bytes);

        static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let tmp_name = format!(
            ".forge-workflow-report-{}-{seq}.{}.tmp",
            std::process::id(),
            format.extension()
        );
        let tmp_path = canonical_parent.join(tmp_name);

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| {
                WorkflowReportError::Io(format!("failed to create temp report file: {e}"))
            })?;
        let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);

        if let Err(e) = write_res.and_then(|()| fs::rename(&tmp_path, &cursor)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(WorkflowReportError::Io(format!(
                "failed to write report '{relative_path}': {e}"
            )));
        }

        Ok(ReportFileRecord {
            path: cursor,
            format,
            bytes: bytes.len(),
            sha256,
        })
    }
}

/// Escapes untrusted text for safe inclusion inside Markdown headings, inline code, and GFM tables.
///
/// Escapes backslashes, table pipes (`|`), backticks, HTML angle brackets (`<`, `>`), and all
/// Unicode control characters so untrusted input can never break table layout or inject raw
/// control sequences.
pub fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '`' => out.push_str("\\`"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Escapes untrusted text for safe inclusion inside a Graphviz DOT double-quoted string.
///
/// Escapes backslashes, double quotes, and all Unicode control characters so arbitrary text
/// cannot break out of a DOT quoted string or inject DOT statements/attributes.
pub fn escape_dot_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

fn dot_status_colors(status: StepStatus) -> (&'static str, &'static str) {
    match status {
        StepStatus::Succeeded => ("#d4edda", "#15803d"),
        StepStatus::Cached => ("#dbeafe", "#1d4ed8"),
        StepStatus::Failed => ("#fee2e2", "#b91c1c"),
        StepStatus::Skipped => ("#fef3c7", "#b45309"),
        StepStatus::Pending => ("#f1f5f9", "#475569"),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }
    let mut out: String = text.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn map_manifest_error(err: WorkflowError) -> WorkflowReportError {
    match err {
        WorkflowError::TooManySteps { count, limit } => WorkflowReportError::GraphTooLarge {
            kind: "steps",
            count,
            limit,
        },
        WorkflowError::MissingDependency { step, dependency } => {
            WorkflowReportError::InvalidStepReference {
                step_id: step,
                dependency,
            }
        }
        WorkflowError::SelfDependency(step) => WorkflowReportError::InvalidStepReference {
            step_id: step.clone(),
            dependency: step,
        },
        WorkflowError::InvalidMetadata { field, reason } if reason.contains("control") => {
            WorkflowReportError::InvalidControlChars {
                context: format!("manifest.{field}"),
                detail: reason,
            }
        }
        WorkflowError::UnsafeArg {
            step,
            index,
            reason,
        } if reason.contains("control") => WorkflowReportError::InvalidControlChars {
            context: format!("step '{step}' args[{index}]"),
            detail: reason,
        },
        WorkflowError::InvalidProduces { step, uri, reason } if reason.contains("control") => {
            WorkflowReportError::InvalidControlChars {
                context: format!("step '{step}' produces '{uri}'"),
                detail: reason,
            }
        }
        other => WorkflowReportError::Manifest(other),
    }
}

fn reject_any_control(text: &str, context: &str) -> Result<(), WorkflowReportError> {
    if let Some(ch) = text.chars().find(|c| c.is_control()) {
        return Err(WorkflowReportError::InvalidControlChars {
            context: context.to_owned(),
            detail: format!("contains control character U+{:04X}", u32::from(ch)),
        });
    }
    Ok(())
}

fn reject_disallowed_summary_control(text: &str, context: &str) -> Result<(), WorkflowReportError> {
    if let Some(ch) = text
        .chars()
        .find(|c| c.is_control() && *c != '\n' && *c != '\t')
    {
        return Err(WorkflowReportError::InvalidControlChars {
            context: context.to_owned(),
            detail: format!("contains control character U+{:04X}", u32::from(ch)),
        });
    }
    Ok(())
}

fn validate_manifest_inputs(
    manifest: &WorkflowManifest,
    config: &WorkflowReportConfig,
) -> Result<usize, WorkflowReportError> {
    let max_steps = config.effective_max_steps();
    let max_edges = config.effective_max_edges();

    if manifest.steps.is_empty() {
        return Err(WorkflowReportError::Manifest(WorkflowError::EmptyWorkflow));
    }
    if manifest.steps.len() > max_steps {
        return Err(WorkflowReportError::GraphTooLarge {
            kind: "steps",
            count: manifest.steps.len(),
            limit: max_steps,
        });
    }

    reject_any_control(&manifest.schema, "manifest.schema")?;
    reject_any_control(&manifest.name, "manifest.name")?;
    if manifest.name.len() > MAX_REPORT_TEXT_BYTES {
        return Err(WorkflowReportError::Manifest(
            WorkflowError::InvalidMetadata {
                field: "name",
                reason: format!("exceeds {MAX_REPORT_TEXT_BYTES} bytes"),
            },
        ));
    }
    if let Some(desc) = &manifest.description {
        reject_any_control(desc, "manifest.description")?;
        if desc.len() > MAX_REPORT_TEXT_BYTES {
            return Err(WorkflowReportError::Manifest(
                WorkflowError::InvalidMetadata {
                    field: "description",
                    reason: format!("exceeds {MAX_REPORT_TEXT_BYTES} bytes"),
                },
            ));
        }
    }

    let mut declared_ids: BTreeSet<&str> = BTreeSet::new();
    for (idx, step) in manifest.steps.iter().enumerate() {
        let step_ctx = format!("manifest.steps[{idx}]");
        reject_any_control(&step.id, &format!("{step_ctx}.id"))?;
        reject_any_control(&step.verb, &format!("{step_ctx}.verb"))?;
        for (arg_idx, arg) in step.args.iter().enumerate() {
            reject_any_control(arg, &format!("{step_ctx}.args[{arg_idx}]"))?;
        }
        for (dep_idx, dep) in step.depends_on.iter().enumerate() {
            reject_any_control(dep, &format!("{step_ctx}.depends_on[{dep_idx}]"))?;
        }
        for (prod_idx, uri) in step.produces.iter().enumerate() {
            reject_any_control(uri, &format!("{step_ctx}.produces[{prod_idx}]"))?;
        }
        if !declared_ids.insert(step.id.as_str()) {
            return Err(WorkflowReportError::Manifest(
                WorkflowError::DuplicateStepId(step.id.clone()),
            ));
        }
    }

    let mut edge_count = 0usize;
    for step in &manifest.steps {
        let mut unique_deps: BTreeSet<&str> = BTreeSet::new();
        for dep in &step.depends_on {
            if dep == &step.id {
                return Err(WorkflowReportError::InvalidStepReference {
                    step_id: step.id.clone(),
                    dependency: dep.clone(),
                });
            }
            if !declared_ids.contains(dep.as_str()) {
                return Err(WorkflowReportError::InvalidStepReference {
                    step_id: step.id.clone(),
                    dependency: dep.clone(),
                });
            }
            if !unique_deps.insert(dep.as_str()) {
                return Err(WorkflowReportError::Manifest(
                    WorkflowError::DuplicateDependency {
                        step: step.id.clone(),
                        dependency: dep.clone(),
                    },
                ));
            }
            edge_count += 1;
            if edge_count > max_edges {
                return Err(WorkflowReportError::GraphTooLarge {
                    kind: "edges",
                    count: edge_count,
                    limit: max_edges,
                });
            }
        }
    }

    manifest.validate().map_err(map_manifest_error)?;
    Ok(edge_count)
}

fn validate_journal_and_alignment(
    manifest: &WorkflowManifest,
    journal: &WorkflowRunJournal,
    expected_manifest_sha256: &str,
    config: &WorkflowReportConfig,
) -> Result<(), WorkflowReportError> {
    let max_steps = config.effective_max_steps();
    let max_artifacts = config.effective_max_artifacts();

    if journal.steps.len() > max_steps {
        return Err(WorkflowReportError::GraphTooLarge {
            kind: "steps",
            count: journal.steps.len(),
            limit: max_steps,
        });
    }

    reject_any_control(&journal.schema, "journal.schema")?;
    reject_any_control(&journal.workflow_name, "journal.workflow_name")?;
    reject_any_control(&journal.manifest_sha256, "journal.manifest_sha256")?;

    let mut total_artifacts = 0usize;
    for (idx, rec) in journal.steps.iter().enumerate() {
        let ctx = format!("journal.steps[{idx}]");
        reject_any_control(&rec.id, &format!("{ctx}.id"))?;
        reject_any_control(&rec.verb, &format!("{ctx}.verb"))?;
        for (dep_idx, dep) in rec.depends_on.iter().enumerate() {
            reject_any_control(dep, &format!("{ctx}.depends_on[{dep_idx}]"))?;
        }
        if let Some(key) = &rec.cache_key {
            reject_any_control(key, &format!("{ctx}.cache_key"))?;
        }
        reject_disallowed_summary_control(&rec.summary, &format!("{ctx}.summary"))?;
        if rec.summary.len() > MAX_STEP_SUMMARY_BYTES {
            return Err(WorkflowReportError::Journal(WorkflowRunError::Invalid {
                context: ctx,
                reason: format!("summary exceeds {MAX_STEP_SUMMARY_BYTES} bytes"),
            }));
        }

        for (path, digest) in &rec.artifacts {
            reject_any_control(path, &format!("{ctx}.artifacts.path"))?;
            reject_any_control(digest, &format!("{ctx}.artifacts.digest"))?;
            validate_artifact_entry(&rec.id, path, digest)?;
            total_artifacts += 1;
            if total_artifacts > max_artifacts {
                return Err(WorkflowReportError::GraphTooLarge {
                    kind: "artifacts",
                    count: total_artifacts,
                    limit: max_artifacts,
                });
            }
        }
    }

    journal.validate().map_err(WorkflowReportError::Journal)?;

    if journal.workflow_name != manifest.name {
        return Err(WorkflowReportError::ManifestJournalMismatch {
            field: "workflow_name",
            manifest: manifest.name.clone(),
            journal: journal.workflow_name.clone(),
        });
    }

    let manifest_by_id: BTreeMap<&str, &WorkflowStep> =
        manifest.steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let journal_by_id: BTreeMap<&str, &StepRunRecord> =
        journal.steps.iter().map(|s| (s.id.as_str(), s)).collect();

    for id in journal_by_id.keys() {
        if !manifest_by_id.contains_key(id) {
            return Err(WorkflowReportError::StepMismatch {
                step_id: (*id).to_owned(),
                reason: "step present in journal is absent from manifest".to_owned(),
            });
        }
    }

    for (id, m_step) in &manifest_by_id {
        let Some(j_step) = journal_by_id.get(id) else {
            return Err(WorkflowReportError::StepMismatch {
                step_id: (*id).to_owned(),
                reason: "step declared in manifest is missing from journal".to_owned(),
            });
        };
        if j_step.studio != m_step.studio {
            return Err(WorkflowReportError::StepMismatch {
                step_id: (*id).to_owned(),
                reason: format!(
                    "studio mismatch: manifest has '{}', journal has '{}'",
                    m_step.studio, j_step.studio
                ),
            });
        }
        if j_step.verb != m_step.verb {
            return Err(WorkflowReportError::StepMismatch {
                step_id: (*id).to_owned(),
                reason: format!(
                    "verb mismatch: manifest has '{}', journal has '{}'",
                    m_step.verb, j_step.verb
                ),
            });
        }
        let m_deps: BTreeSet<&str> = m_step.depends_on.iter().map(String::as_str).collect();
        let j_deps: BTreeSet<&str> = j_step.depends_on.iter().map(String::as_str).collect();
        if m_deps != j_deps {
            return Err(WorkflowReportError::StepMismatch {
                step_id: (*id).to_owned(),
                reason: "dependency set in journal does not match manifest".to_owned(),
            });
        }
    }

    if journal.manifest_sha256 != expected_manifest_sha256 {
        return Err(WorkflowReportError::ManifestJournalMismatch {
            field: "manifest_sha256",
            manifest: expected_manifest_sha256.to_owned(),
            journal: journal.manifest_sha256.clone(),
        });
    }

    Ok(())
}

fn validate_artifact_entry(
    step_id: &str,
    path: &str,
    digest: &str,
) -> Result<(), WorkflowReportError> {
    let bad = |reason: &str| WorkflowReportError::InvalidArtifact {
        step_id: step_id.to_owned(),
        path: path.to_owned(),
        reason: reason.to_owned(),
    };
    if path.is_empty() {
        return Err(bad("artifact path must not be empty"));
    }
    if path.len() > MAX_ARTIFACT_PATH_BYTES {
        return Err(bad("artifact path exceeds maximum length"));
    }
    if path.contains('\\') {
        return Err(bad("artifact path must use '/' separators"));
    }
    if path.contains(':') {
        return Err(bad("artifact path must not contain ':'"));
    }
    if path.starts_with('/') {
        return Err(bad("artifact path must be relative"));
    }
    for seg in path.split('/') {
        match seg {
            "" => return Err(bad("artifact path must not contain empty segments")),
            "." | ".." => return Err(bad("artifact path must not contain '.' or '..'")),
            s if s.trim() != s => {
                return Err(bad(
                    "artifact path segments must not have leading/trailing whitespace",
                ));
            }
            _ => {}
        }
    }
    if !is_sha256_hex(digest) {
        return Err(bad("artifact digest must be 64 lowercase hex characters"));
    }
    Ok(())
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_sandbox_relative_path(relative_path: &str) -> Result<PathBuf, WorkflowReportError> {
    let err = |reason: &str| WorkflowReportError::UnsafePath {
        path: relative_path.to_owned(),
        reason: reason.to_owned(),
    };
    if relative_path.trim().is_empty() {
        return Err(err("path must not be empty"));
    }
    if relative_path.chars().any(char::is_control) {
        return Err(err("path must not contain control characters"));
    }
    if relative_path.starts_with('/') || relative_path.starts_with('\\') {
        return Err(err("absolute paths are not allowed"));
    }
    if relative_path.contains('\\') {
        return Err(err("backslashes are not allowed; use '/' separators"));
    }
    let bytes = relative_path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(err("drive-prefixed paths are not allowed"));
    }

    let path = Path::new(relative_path);
    if path.is_absolute() {
        return Err(err("absolute paths are not allowed"));
    }

    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(err("absolute or prefixed paths are not allowed"));
            }
            Component::ParentDir => {
                return Err(err("parent directory traversal ('..') is not allowed"));
            }
            Component::CurDir => {}
            Component::Normal(seg) => {
                let Some(seg_str) = seg.to_str() else {
                    return Err(err("path segment is not valid UTF-8"));
                };
                if seg_str.is_empty() || seg_str.contains(':') {
                    return Err(err("invalid path segment"));
                }
                clean.push(seg);
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(err("path must name a file"));
    }
    Ok(clean)
}

/// Computes deterministic topological wave depths (`0` = root) plus `(wave_count, max_parallelism)`.
fn compute_wave_levels(
    steps: &[WorkflowStep],
) -> Result<(BTreeMap<&str, usize>, usize, usize), WorkflowReportError> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for step in steps {
        let unique: BTreeSet<&str> = step.depends_on.iter().map(String::as_str).collect();
        indegree.insert(step.id.as_str(), unique.len());
        for dep in unique {
            dependents.entry(dep).or_default().push(step.id.as_str());
        }
    }

    let mut current: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| *id)
        .collect();

    let mut levels: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wave_count = 0usize;
    let mut max_parallelism = 0usize;
    let mut visited = 0usize;

    while !current.is_empty() {
        let level = wave_count;
        wave_count += 1;
        max_parallelism = max_parallelism.max(current.len());

        let mut next: BTreeSet<&str> = BTreeSet::new();
        for id in &current {
            visited += 1;
            levels.insert(*id, level);
            if let Some(children) = dependents.get(id) {
                for child in children {
                    if let Some(deg) = indegree.get_mut(child) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            next.insert(*child);
                        }
                    }
                }
            }
        }
        current = next;
    }

    if visited != steps.len() {
        let stuck = indegree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(id, _)| id.to_owned())
            .collect();
        return Err(WorkflowReportError::Manifest(WorkflowError::Cycle(stuck)));
    }

    Ok((levels, wave_count, max_parallelism))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathScore {
    duration_ms: u128,
    step_count: usize,
    path: Vec<String>,
}

impl PathScore {
    /// Higher duration wins; ties break by longer step chain, then lexicographically smaller path.
    fn is_better_than(&self, other: &Self) -> bool {
        match self.duration_ms.cmp(&other.duration_ms) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => match self.step_count.cmp(&other.step_count) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => self.path < other.path,
            },
        }
    }
}

/// Computes the deterministic DAG critical path over topologically sorted `order`.
///
/// Primary objective is maximum cumulative `duration_ms` (accumulated in `u128` to avoid
/// overflow). When durations tie (including manifest-only reports where every duration is `0`),
/// the longest chain in step count wins; remaining ties break by lexicographically smallest path.
fn compute_critical_path(
    order: &[&WorkflowStep],
    duration_by_id: &BTreeMap<&str, u64>,
) -> (Vec<String>, u64) {
    let mut best_to: BTreeMap<&str, PathScore> = BTreeMap::new();
    let mut overall: Option<PathScore> = None;

    for step in order {
        let own_dur = u128::from(duration_by_id.get(step.id.as_str()).copied().unwrap_or(0));
        let mut best_pred: Option<&PathScore> = None;
        for dep in &step.depends_on {
            if let Some(candidate) = best_to.get(dep.as_str())
                && best_pred.is_none_or(|cur| candidate.is_better_than(cur))
            {
                best_pred = Some(candidate);
            }
        }

        let score = match best_pred {
            Some(pred) => {
                let mut path = Vec::with_capacity(pred.path.len() + 1);
                path.extend(pred.path.iter().cloned());
                path.push(step.id.clone());
                PathScore {
                    duration_ms: pred.duration_ms.saturating_add(own_dur),
                    step_count: pred.step_count + 1,
                    path,
                }
            }
            None => PathScore {
                duration_ms: own_dur,
                step_count: 1,
                path: vec![step.id.clone()],
            },
        };

        if overall.as_ref().is_none_or(|cur| score.is_better_than(cur)) {
            overall = Some(score.clone());
        }
        best_to.insert(step.id.as_str(), score);
    }

    match overall {
        Some(best) => (
            best.path,
            u64::try_from(best.duration_ms).unwrap_or(u64::MAX),
        ),
        None => (Vec::new(), 0),
    }
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn usize_to_json(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn u64_to_json(v: u64) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_markdown_neutralizes_pipes_backticks_html_and_controls() {
        let raw = "a|b\\c`d`<script>\n\r\t\x00\x1b";
        let escaped = escape_markdown(raw);
        assert_eq!(
            escaped,
            "a\\|b\\\\c\\`d\\`&lt;script&gt;\\n\\r\\t\\u{0000}\\u{001b}"
        );
        assert!(!escaped.chars().any(char::is_control));
    }

    #[test]
    fn escape_dot_string_neutralizes_quotes_backslashes_and_controls() {
        let raw = "step \"alpha\" \\ test\n\r\t\x00\x1b";
        let escaped = escape_dot_string(raw);
        assert_eq!(
            escaped,
            "step \\\"alpha\\\" \\\\ test\\n\\r\\t\\u{0000}\\u{001b}"
        );
        assert!(!escaped.chars().any(char::is_control));
    }

    #[test]
    fn truncate_chars_respects_utf8_boundaries() {
        let s = "héllo_世界_🚀_forge";
        let truncated = truncate_chars(s, 10);
        assert_eq!(truncated.chars().count(), 10);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncate_chars(s, 0), "");
        assert_eq!(truncate_chars(s, 2), "..");
    }

    #[test]
    fn sandbox_relative_path_rejects_traversal_and_unsafe_forms() {
        assert!(validate_sandbox_relative_path("reports/run.md").is_ok());
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../escape.md",
            "a/../../escape.md",
            "a\\b.md",
            "C:report.md",
            "C:/report.md",
            "sub/file\0.md",
            "sub/file\n.md",
            ".",
        ] {
            assert!(
                validate_sandbox_relative_path(bad).is_err(),
                "expected path {bad:?} to be rejected"
            );
        }
    }
}
