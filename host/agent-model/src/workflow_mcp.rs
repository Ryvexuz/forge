//! Fail-closed `forge.workflow.v1` validation, topological wave planning, and plan diffing
//! for agent/MCP responses.
//!
//! This module stays deliberately separate from [`crate::mcp::tools_list`] so the core MCP tool
//! catalog remains untouched and well within its 900-token budget. Callers (CLI, studio bridge,
//! or higher-level orchestrators) can validate untrusted `forge.workflow.v1` manifests from JSON
//! strings or sandboxed relative paths, compute deterministic parallel execution waves, preview
//! compiled `broadsword-studio --script` lines, and diff two validated plans into compact
//! [`agent_api::json::JsonValue`] payloads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agent_api::json::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::{
    MAX_WORKFLOW_BYTES, StudioKind, WorkflowError, WorkflowManifest, WorkflowStep,
};

use crate::diff::{estimate_tokens, to_text};

/// Verb reserved for the top-level studio runner; never allowed inside a workflow manifest.
pub const WORKFLOW_RUN_VERB: &str = "workflow_run";

/// Default maximum payload size in bytes (matches `agent_api::workflow_manifest::MAX_WORKFLOW_BYTES`).
pub const DEFAULT_MAX_BYTES: usize = MAX_WORKFLOW_BYTES;

/// Default maximum number of compiled `--script` command lines included in a compact summary.
pub const DEFAULT_SCRIPT_PREVIEW_LINES: usize = 12;

/// Default maximum character length of each previewed script line (UTF-8 char boundary safe).
pub const DEFAULT_MAX_PREVIEW_LINE_CHARS: usize = 120;

/// Configuration for [`WorkflowPlanInspector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInspectConfig {
    /// Maximum accepted JSON/file payload size in bytes (always clamped to [`MAX_WORKFLOW_BYTES`]).
    pub max_bytes: usize,
    /// Maximum number of compiled `--script` command lines returned in `script_preview`.
    pub max_preview_lines: usize,
    /// Maximum Unicode scalar values per preview line before `"..."` truncation.
    pub max_preview_line_chars: usize,
    /// When `true` (default), enforce per-studio verb namespaces in addition to syntax checks.
    pub strict_studio_verbs: bool,
}

impl Default for WorkflowInspectConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            max_preview_lines: DEFAULT_SCRIPT_PREVIEW_LINES,
            max_preview_line_chars: DEFAULT_MAX_PREVIEW_LINE_CHARS,
            strict_studio_verbs: true,
        }
    }
}

/// Fail-closed validation and inspection errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowInspectError {
    /// Input JSON string or file exceeds the configured byte cap.
    PayloadTooLarge { bytes: u64, limit: usize },
    /// Relative path failed sandbox safety checks (`..`, absolute, drive prefix, control chars, symlink, etc.).
    UnsafePath { path: String, reason: String },
    /// Filesystem read/metadata error.
    Io(String),
    /// File contents were not valid UTF-8.
    InvalidUtf8(String),
    /// Underlying `forge.workflow.v1` manifest validation failure (JSON, schema, cycle, limits, etc.).
    Manifest(WorkflowError),
    /// A step attempted recursive `workflow_run` execution or injection.
    RecursiveWorkflowRun { step: String, detail: String },
    /// A step verb is not allowed for its declared Forge studio.
    InvalidStudioVerb {
        step: String,
        studio: StudioKind,
        verb: String,
        reason: String,
    },
}

impl WorkflowInspectError {
    /// Stable machine-readable error code suitable for MCP structured error responses.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::PayloadTooLarge { .. } => "payload_too_large",
            Self::UnsafePath { .. } => "unsafe_path",
            Self::Io(_) => "io_error",
            Self::InvalidUtf8(_) => "invalid_utf8",
            Self::Manifest(err) => manifest_error_code(err),
            Self::RecursiveWorkflowRun { .. } => "recursive_workflow_run",
            Self::InvalidStudioVerb { .. } => "invalid_studio_verb",
        }
    }

    /// Compact structured JSON representation of this error.
    pub fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            ("ok", JsonValue::Bool(false)),
            ("code", JsonValue::String(self.code().to_owned())),
            ("message", JsonValue::String(self.to_string())),
        ];
        match self {
            Self::PayloadTooLarge { bytes, limit } => {
                if let Ok(b) = i64::try_from(*bytes) {
                    fields.push(("bytes", JsonValue::Int(b)));
                }
                if let Ok(l) = i64::try_from(*limit) {
                    fields.push(("limit", JsonValue::Int(l)));
                }
            }
            Self::UnsafePath { path, .. } => {
                fields.push(("path", JsonValue::String(path.clone())));
            }
            Self::RecursiveWorkflowRun { step, .. } => {
                fields.push(("step", JsonValue::String(step.clone())));
            }
            Self::InvalidStudioVerb {
                step, studio, verb, ..
            } => {
                fields.push(("step", JsonValue::String(step.clone())));
                fields.push(("studio", JsonValue::String(studio.as_str().to_owned())));
                fields.push(("verb", JsonValue::String(verb.clone())));
            }
            Self::Manifest(WorkflowError::Cycle(steps)) => {
                fields.push(("cycle", str_array(steps)));
            }
            Self::Io(_) | Self::InvalidUtf8(_) | Self::Manifest(_) => {}
        }
        json_obj(fields)
    }
}

impl fmt::Display for WorkflowInspectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { bytes, limit } => {
                write!(
                    f,
                    "workflow payload is {bytes} bytes; limit is {limit} bytes"
                )
            }
            Self::UnsafePath { path, reason } => {
                write!(f, "unsafe workflow path '{path}': {reason}")
            }
            Self::Io(msg) => write!(f, "workflow I/O error: {msg}"),
            Self::InvalidUtf8(msg) => write!(f, "workflow file is not valid UTF-8: {msg}"),
            Self::Manifest(err) => write!(f, "{err}"),
            Self::RecursiveWorkflowRun { step, detail } => {
                write!(
                    f,
                    "step '{step}' rejected for recursive workflow execution: {detail}"
                )
            }
            Self::InvalidStudioVerb {
                step,
                studio,
                verb,
                reason,
            } => {
                write!(
                    f,
                    "step '{step}' verb '{verb}' is invalid for studio '{studio}': {reason}"
                )
            }
        }
    }
}

impl std::error::Error for WorkflowInspectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest(err) => Some(err),
            _ => None,
        }
    }
}

const fn manifest_error_code(err: &WorkflowError) -> &'static str {
    match err {
        WorkflowError::TooLarge { .. } => "payload_too_large",
        WorkflowError::Io(_) => "io_error",
        WorkflowError::Symlink(_) | WorkflowError::NotRegularFile(_) => "unsafe_path",
        WorkflowError::InvalidUtf8(_) => "invalid_utf8",
        WorkflowError::Parse(_) => "invalid_json",
        WorkflowError::UnknownField { .. } => "unknown_field",
        WorkflowError::MissingField { .. } => "missing_field",
        WorkflowError::InvalidType { .. } => "invalid_type",
        WorkflowError::WrongSchema(_) => "wrong_schema",
        WorkflowError::InvalidMetadata { .. } => "invalid_metadata",
        WorkflowError::EmptyWorkflow => "empty_workflow",
        WorkflowError::TooManySteps { .. } => "too_many_steps",
        WorkflowError::InvalidStepId(_) => "invalid_step_id",
        WorkflowError::DuplicateStepId(_) => "duplicate_step_id",
        WorkflowError::UnknownStudio { .. } => "unknown_studio",
        WorkflowError::UnsafeVerb { .. } => "unsafe_verb",
        WorkflowError::UnsafeArg { .. } => "unsafe_arg",
        WorkflowError::MissingDependency { .. } => "missing_dependency",
        WorkflowError::SelfDependency(_) => "self_dependency",
        WorkflowError::DuplicateDependency { .. } => "duplicate_dependency",
        WorkflowError::Cycle(_) => "dependency_cycle",
        WorkflowError::InvalidProduces { .. } => "invalid_produces",
        WorkflowError::DuplicateProduces { .. } => "duplicate_produces",
    }
}

/// One topological wave of steps that share the same DAG depth and can run in parallel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionWave {
    /// Zero-based topological depth (`0` = roots with no dependencies).
    pub level: usize,
    /// Sorted step IDs ready in this wave.
    pub step_ids: Vec<String>,
    /// Distinct sorted studio wire names active in this wave.
    pub studios: Vec<String>,
}

impl ExecutionWave {
    /// Compact JSON representation of this wave.
    pub fn to_json(&self) -> JsonValue {
        json_obj(vec![
            ("level", JsonValue::Int(self.level as i64)),
            ("steps", str_array(&self.step_ids)),
            ("studios", str_array(&self.studios)),
        ])
    }
}

/// Compact, deterministic summary of a validated `forge.workflow.v1` plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowPlanSummary {
    pub schema: String,
    pub name: String,
    pub description: Option<String>,
    /// SHA-256 hex digest of the canonicalized DAG plan (invariant to step array ordering).
    pub plan_sha256: String,
    pub step_count: usize,
    /// Deterministic Kahn topological order of step IDs.
    pub execution_order: Vec<String>,
    /// Parallelizable topological execution waves.
    pub waves: Vec<ExecutionWave>,
    /// Number of waves (critical path length in steps).
    pub wave_count: usize,
    /// Peak step concurrency across all waves.
    pub max_parallelism: usize,
    /// Step counts grouped by studio wire name.
    pub studio_counts: BTreeMap<String, usize>,
    /// Total number of declared `produces` URIs.
    pub produced_count: usize,
    /// Sorted list of all declared `produces` URIs.
    pub produced_uris: Vec<String>,
    /// Bounded preview of compiled `--script` command lines (comments excluded).
    pub script_preview: Vec<String>,
    /// Total compiled command line count (equals `step_count`).
    pub script_line_count: usize,
    /// Number of compiled command lines omitted from `script_preview`.
    pub script_preview_truncated: usize,
    /// Estimated BPE token count of the compact MCP JSON payload.
    pub estimated_tokens: usize,
}

impl WorkflowPlanSummary {
    /// Serializes this summary to a token-compact [`JsonValue`] suitable for MCP responses.
    pub fn to_json(&self) -> JsonValue {
        self.build_json(self.estimated_tokens)
    }

    fn build_json(&self, token_estimate: usize) -> JsonValue {
        let mut fields = vec![
            ("ok", JsonValue::Bool(true)),
            ("schema", JsonValue::String(self.schema.clone())),
            ("name", JsonValue::String(self.name.clone())),
        ];
        if let Some(desc) = &self.description {
            fields.push(("description", JsonValue::String(desc.clone())));
        }
        fields.push(("plan_sha256", JsonValue::String(self.plan_sha256.clone())));
        fields.push(("step_count", JsonValue::Int(self.step_count as i64)));
        fields.push(("execution_order", str_array(&self.execution_order)));
        fields.push(("wave_count", JsonValue::Int(self.wave_count as i64)));
        fields.push((
            "max_parallelism",
            JsonValue::Int(self.max_parallelism as i64),
        ));
        fields.push((
            "waves",
            JsonValue::Array(self.waves.iter().map(ExecutionWave::to_json).collect()),
        ));
        let studio_map: BTreeMap<String, JsonValue> = self
            .studio_counts
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::Int(*v as i64)))
            .collect();
        fields.push(("studio_counts", JsonValue::Object(studio_map)));
        fields.push(("produced_count", JsonValue::Int(self.produced_count as i64)));
        fields.push((
            "script_line_count",
            JsonValue::Int(self.script_line_count as i64),
        ));
        fields.push(("script_preview", str_array(&self.script_preview)));
        if self.script_preview_truncated > 0 {
            fields.push((
                "script_preview_truncated",
                JsonValue::Int(self.script_preview_truncated as i64),
            ));
        }
        fields.push(("estimated_tokens", JsonValue::Int(token_estimate as i64)));
        json_obj(fields)
    }
}

/// Per-step modification record inside [`WorkflowPlanDiff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDiff {
    pub id: String,
    pub changed_fields: Vec<String>,
    pub before_wave: usize,
    pub after_wave: usize,
}

impl StepDiff {
    pub fn to_json(&self) -> JsonValue {
        json_obj(vec![
            ("id", JsonValue::String(self.id.clone())),
            ("changed_fields", str_array(&self.changed_fields)),
            ("before_wave", JsonValue::Int(self.before_wave as i64)),
            ("after_wave", JsonValue::Int(self.after_wave as i64)),
        ])
    }
}

/// A step whose definition stayed identical but whose topological wave moved due to upstream edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveShift {
    pub id: String,
    pub before_wave: usize,
    pub after_wave: usize,
}

impl WaveShift {
    pub fn to_json(&self) -> JsonValue {
        json_obj(vec![
            ("id", JsonValue::String(self.id.clone())),
            ("before_wave", JsonValue::Int(self.before_wave as i64)),
            ("after_wave", JsonValue::Int(self.after_wave as i64)),
        ])
    }
}

/// Structured, deterministic diff between two validated `forge.workflow.v1` plans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowPlanDiff {
    pub changed: bool,
    pub before_name: String,
    pub after_name: String,
    pub name_changed: bool,
    pub description_changed: bool,
    pub before_sha256: String,
    pub after_sha256: String,
    pub step_count_before: usize,
    pub step_count_after: usize,
    pub step_count_delta: i64,
    pub wave_count_before: usize,
    pub wave_count_after: usize,
    pub wave_count_delta: i64,
    pub max_parallelism_before: usize,
    pub max_parallelism_after: usize,
    pub max_parallelism_delta: i64,
    pub added_steps: Vec<String>,
    pub removed_steps: Vec<String>,
    pub modified_steps: Vec<StepDiff>,
    pub wave_shifts: Vec<WaveShift>,
    pub studio_deltas: BTreeMap<String, i64>,
    pub added_produces: Vec<String>,
    pub removed_produces: Vec<String>,
    pub order_changed: bool,
    pub waves_changed: bool,
    pub script_changed: bool,
    pub estimated_tokens: usize,
}

impl WorkflowPlanDiff {
    /// Serializes this plan diff to a compact [`JsonValue`] payload.
    pub fn to_json(&self) -> JsonValue {
        self.build_json(self.estimated_tokens)
    }

    fn build_json(&self, token_estimate: usize) -> JsonValue {
        let studio_map: BTreeMap<String, JsonValue> = self
            .studio_deltas
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::Int(*v)))
            .collect();
        json_obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("changed", JsonValue::Bool(self.changed)),
            ("before_name", JsonValue::String(self.before_name.clone())),
            ("after_name", JsonValue::String(self.after_name.clone())),
            ("name_changed", JsonValue::Bool(self.name_changed)),
            (
                "description_changed",
                JsonValue::Bool(self.description_changed),
            ),
            (
                "before_sha256",
                JsonValue::String(self.before_sha256.clone()),
            ),
            ("after_sha256", JsonValue::String(self.after_sha256.clone())),
            (
                "step_count_before",
                JsonValue::Int(self.step_count_before as i64),
            ),
            (
                "step_count_after",
                JsonValue::Int(self.step_count_after as i64),
            ),
            ("step_count_delta", JsonValue::Int(self.step_count_delta)),
            (
                "wave_count_before",
                JsonValue::Int(self.wave_count_before as i64),
            ),
            (
                "wave_count_after",
                JsonValue::Int(self.wave_count_after as i64),
            ),
            ("wave_count_delta", JsonValue::Int(self.wave_count_delta)),
            (
                "max_parallelism_before",
                JsonValue::Int(self.max_parallelism_before as i64),
            ),
            (
                "max_parallelism_after",
                JsonValue::Int(self.max_parallelism_after as i64),
            ),
            (
                "max_parallelism_delta",
                JsonValue::Int(self.max_parallelism_delta),
            ),
            ("added_steps", str_array(&self.added_steps)),
            ("removed_steps", str_array(&self.removed_steps)),
            (
                "modified_steps",
                JsonValue::Array(self.modified_steps.iter().map(StepDiff::to_json).collect()),
            ),
            (
                "wave_shifts",
                JsonValue::Array(self.wave_shifts.iter().map(WaveShift::to_json).collect()),
            ),
            ("studio_deltas", JsonValue::Object(studio_map)),
            ("added_produces", str_array(&self.added_produces)),
            ("removed_produces", str_array(&self.removed_produces)),
            ("order_changed", JsonValue::Bool(self.order_changed)),
            ("waves_changed", JsonValue::Bool(self.waves_changed)),
            ("script_changed", JsonValue::Bool(self.script_changed)),
            ("estimated_tokens", JsonValue::Int(token_estimate as i64)),
        ])
    }
}

/// Fail-closed inspector and planner for `forge.workflow.v1` manifests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowPlanInspector {
    config: WorkflowInspectConfig,
}

impl WorkflowPlanInspector {
    /// Creates an inspector with custom bounds and policy settings.
    pub fn new(config: WorkflowInspectConfig) -> Self {
        Self { config }
    }

    /// Active inspector configuration.
    pub fn config(&self) -> &WorkflowInspectConfig {
        &self.config
    }

    fn effective_max_bytes(&self) -> usize {
        self.config.max_bytes.min(MAX_WORKFLOW_BYTES)
    }

    /// Parses and validates a `forge.workflow.v1` JSON string, failing closed on any policy violation.
    pub fn validate_and_parse_json(
        &self,
        raw: &str,
    ) -> Result<WorkflowManifest, WorkflowInspectError> {
        let limit = self.effective_max_bytes();
        if raw.len() > limit {
            return Err(WorkflowInspectError::PayloadTooLarge {
                bytes: raw.len() as u64,
                limit,
            });
        }
        let manifest = WorkflowManifest::from_json_str(raw).map_err(|err| match err {
            WorkflowError::TooLarge { bytes, limit } => {
                WorkflowInspectError::PayloadTooLarge { bytes, limit }
            }
            other => WorkflowInspectError::Manifest(other),
        })?;
        self.validate_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Validates an already-parsed [`WorkflowManifest`] against structural, recursion, and studio-verb rules.
    pub fn validate_manifest(
        &self,
        manifest: &WorkflowManifest,
    ) -> Result<(), WorkflowInspectError> {
        manifest
            .validate()
            .map_err(WorkflowInspectError::Manifest)?;

        let order = manifest
            .execution_order()
            .map_err(WorkflowInspectError::Manifest)?;

        for step in &order {
            check_no_recursive_workflow_run(step)?;
            if self.config.strict_studio_verbs && !is_valid_studio_verb(step.studio, &step.verb) {
                return Err(WorkflowInspectError::InvalidStudioVerb {
                    step: step.id.clone(),
                    studio: step.studio,
                    verb: step.verb.clone(),
                    reason: studio_verb_hint(step.studio).to_owned(),
                });
            }
        }

        let script = manifest
            .compile_script()
            .map_err(WorkflowInspectError::Manifest)?;
        let cmd_count = compiled_command_lines(&script).len();
        if cmd_count != order.len() {
            return Err(WorkflowInspectError::Manifest(WorkflowError::Parse(
                format!(
                    "compiled {cmd_count} script lines for {} workflow steps",
                    order.len()
                ),
            )));
        }

        Ok(())
    }

    /// Validates a manifest and builds a compact, deterministic [`WorkflowPlanSummary`].
    pub fn summarize_manifest(
        &self,
        manifest: &WorkflowManifest,
    ) -> Result<WorkflowPlanSummary, WorkflowInspectError> {
        self.validate_manifest(manifest)?;
        let order = manifest
            .execution_order()
            .map_err(WorkflowInspectError::Manifest)?;
        let script = manifest
            .compile_script()
            .map_err(WorkflowInspectError::Manifest)?;

        let (waves, _levels) = compute_execution_waves(&manifest.steps)?;
        let wave_count = waves.len();
        let max_parallelism = waves.iter().map(|w| w.step_ids.len()).max().unwrap_or(0);

        let mut studio_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut produced_set: BTreeSet<String> = BTreeSet::new();
        for step in &order {
            *studio_counts
                .entry(step.studio.as_str().to_owned())
                .or_insert(0) += 1;
            for uri in &step.produces {
                produced_set.insert(uri.clone());
            }
        }

        let commands = compiled_command_lines(&script);
        let script_line_count = commands.len();
        let preview_limit = self.config.max_preview_lines;
        let script_preview: Vec<String> = commands
            .iter()
            .take(preview_limit)
            .map(|line| truncate_preview_line(line, self.config.max_preview_line_chars))
            .collect();
        let script_preview_truncated = script_line_count.saturating_sub(script_preview.len());

        let plan_sha256 = canonical_plan_sha256(manifest, &order);
        let execution_order: Vec<String> = order.iter().map(|s| s.id.clone()).collect();
        let produced_uris: Vec<String> = produced_set.into_iter().collect();
        let produced_count = produced_uris.len();

        let mut summary = WorkflowPlanSummary {
            schema: manifest.schema.clone(),
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            plan_sha256,
            step_count: manifest.steps.len(),
            execution_order,
            waves,
            wave_count,
            max_parallelism,
            studio_counts,
            produced_count,
            produced_uris,
            script_preview,
            script_line_count,
            script_preview_truncated,
            estimated_tokens: 0,
        };
        summary.estimated_tokens = stabilize_token_estimate(|n| summary.build_json(n));
        Ok(summary)
    }

    /// Parses, validates, and summarizes a JSON workflow string.
    pub fn summarize_json(&self, raw: &str) -> Result<WorkflowPlanSummary, WorkflowInspectError> {
        let manifest = self.validate_and_parse_json(raw)?;
        self.summarize_manifest(&manifest)
    }

    /// Reads a workflow JSON file from a sandboxed relative path under `root`, enforcing
    /// path safety, no symlinks, regular-file checks, and the byte cap.
    pub fn summarize_file(
        &self,
        root: &Path,
        relative_path: &str,
    ) -> Result<WorkflowPlanSummary, WorkflowInspectError> {
        let raw = self.read_sandboxed_file(root, relative_path)?;
        self.summarize_json(&raw)
    }

    /// Parses, validates, and returns the compact MCP JSON summary payload.
    pub fn inspect_json(&self, raw: &str) -> Result<JsonValue, WorkflowInspectError> {
        Ok(self.summarize_json(raw)?.to_json())
    }

    /// Reads and validates a workflow JSON file under `root` and returns the compact MCP JSON summary.
    pub fn inspect_file(
        &self,
        root: &Path,
        relative_path: &str,
    ) -> Result<JsonValue, WorkflowInspectError> {
        Ok(self.summarize_file(root, relative_path)?.to_json())
    }

    /// Compares two `forge.workflow.v1` JSON plans, failing closed if either manifest is invalid.
    pub fn compare_json(
        &self,
        before_json: &str,
        after_json: &str,
    ) -> Result<WorkflowPlanDiff, WorkflowInspectError> {
        let before_manifest = self.validate_and_parse_json(before_json)?;
        let after_manifest = self.validate_and_parse_json(after_json)?;

        let before_summary = self.summarize_manifest(&before_manifest)?;
        let after_summary = self.summarize_manifest(&after_manifest)?;

        let (_, before_levels) = compute_execution_waves(&before_manifest.steps)?;
        let (_, after_levels) = compute_execution_waves(&after_manifest.steps)?;

        let before_script = before_manifest
            .compile_script()
            .map_err(WorkflowInspectError::Manifest)?;
        let after_script = after_manifest
            .compile_script()
            .map_err(WorkflowInspectError::Manifest)?;

        let before_steps: BTreeMap<&str, &WorkflowStep> = before_manifest
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        let after_steps: BTreeMap<&str, &WorkflowStep> = after_manifest
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();

        let added_steps: Vec<String> = after_steps
            .keys()
            .filter(|id| !before_steps.contains_key(*id))
            .map(|id| (*id).to_owned())
            .collect();
        let removed_steps: Vec<String> = before_steps
            .keys()
            .filter(|id| !after_steps.contains_key(*id))
            .map(|id| (*id).to_owned())
            .collect();

        let mut modified_steps = Vec::new();
        let mut wave_shifts = Vec::new();
        for (id, b_step) in &before_steps {
            let Some(a_step) = after_steps.get(id) else {
                continue;
            };
            let before_wave = before_levels.get(*id).copied().unwrap_or(0);
            let after_wave = after_levels.get(*id).copied().unwrap_or(0);
            let changed_fields = diff_step_fields(b_step, a_step);
            if !changed_fields.is_empty() {
                modified_steps.push(StepDiff {
                    id: (*id).to_owned(),
                    changed_fields,
                    before_wave,
                    after_wave,
                });
            } else if before_wave != after_wave {
                wave_shifts.push(WaveShift {
                    id: (*id).to_owned(),
                    before_wave,
                    after_wave,
                });
            }
        }

        let mut studio_deltas: BTreeMap<String, i64> = BTreeMap::new();
        let all_studios: BTreeSet<&str> = before_summary
            .studio_counts
            .keys()
            .chain(after_summary.studio_counts.keys())
            .map(String::as_str)
            .collect();
        for studio in all_studios {
            let before_n = before_summary
                .studio_counts
                .get(studio)
                .copied()
                .unwrap_or(0) as i64;
            let after_n = after_summary
                .studio_counts
                .get(studio)
                .copied()
                .unwrap_or(0) as i64;
            let delta = after_n - before_n;
            if delta != 0 {
                studio_deltas.insert(studio.to_owned(), delta);
            }
        }

        let before_prod: BTreeSet<&str> = before_summary
            .produced_uris
            .iter()
            .map(String::as_str)
            .collect();
        let after_prod: BTreeSet<&str> = after_summary
            .produced_uris
            .iter()
            .map(String::as_str)
            .collect();
        let added_produces: Vec<String> = after_prod
            .difference(&before_prod)
            .map(|s| (*s).to_owned())
            .collect();
        let removed_produces: Vec<String> = before_prod
            .difference(&after_prod)
            .map(|s| (*s).to_owned())
            .collect();

        let name_changed = before_manifest.name != after_manifest.name;
        let description_changed = before_manifest.description != after_manifest.description;
        let order_changed = before_summary.execution_order != after_summary.execution_order;
        let waves_changed = before_summary.waves != after_summary.waves;
        let script_changed = before_script != after_script;
        let changed = name_changed
            || description_changed
            || !added_steps.is_empty()
            || !removed_steps.is_empty()
            || !modified_steps.is_empty()
            || order_changed
            || waves_changed
            || before_summary.plan_sha256 != after_summary.plan_sha256;

        let mut diff = WorkflowPlanDiff {
            changed,
            before_name: before_manifest.name,
            after_name: after_manifest.name,
            name_changed,
            description_changed,
            before_sha256: before_summary.plan_sha256,
            after_sha256: after_summary.plan_sha256,
            step_count_before: before_summary.step_count,
            step_count_after: after_summary.step_count,
            step_count_delta: after_summary.step_count as i64 - before_summary.step_count as i64,
            wave_count_before: before_summary.wave_count,
            wave_count_after: after_summary.wave_count,
            wave_count_delta: after_summary.wave_count as i64 - before_summary.wave_count as i64,
            max_parallelism_before: before_summary.max_parallelism,
            max_parallelism_after: after_summary.max_parallelism,
            max_parallelism_delta: after_summary.max_parallelism as i64
                - before_summary.max_parallelism as i64,
            added_steps,
            removed_steps,
            modified_steps,
            wave_shifts,
            studio_deltas,
            added_produces,
            removed_produces,
            order_changed,
            waves_changed,
            script_changed,
            estimated_tokens: 0,
        };
        diff.estimated_tokens = stabilize_token_estimate(|n| diff.build_json(n));
        Ok(diff)
    }

    /// Compares two `forge.workflow.v1` JSON plans and returns the compact [`JsonValue`] payload.
    pub fn compare_json_payload(
        &self,
        before_json: &str,
        after_json: &str,
    ) -> Result<JsonValue, WorkflowInspectError> {
        Ok(self.compare_json(before_json, after_json)?.to_json())
    }

    fn read_sandboxed_file(
        &self,
        root: &Path,
        relative_path: &str,
    ) -> Result<String, WorkflowInspectError> {
        let rel = validate_relative_path(relative_path)?;
        let canonical_root = foundation::path::canonicalize(root).map_err(|e| {
            WorkflowInspectError::Io(format!("cannot access root '{}': {e}", root.display()))
        })?;
        if !canonical_root.is_dir() {
            return Err(WorkflowInspectError::UnsafePath {
                path: root.display().to_string(),
                reason: "sandbox root is not a directory".to_owned(),
            });
        }

        // Walk each component explicitly so neither intermediate directory symlinks nor
        // target file symlinks can escape the sandbox root.
        let mut cursor = canonical_root.clone();
        let components: Vec<_> = rel.components().collect();
        for (idx, comp) in components.iter().enumerate() {
            let Component::Normal(seg) = comp else {
                return Err(WorkflowInspectError::UnsafePath {
                    path: relative_path.to_owned(),
                    reason: "unexpected non-normal path component".to_owned(),
                });
            };
            cursor.push(seg);
            let meta = fs::symlink_metadata(&cursor).map_err(|e| {
                WorkflowInspectError::Io(format!("failed to stat '{relative_path}': {e}"))
            })?;
            if meta.file_type().is_symlink() {
                return Err(WorkflowInspectError::UnsafePath {
                    path: relative_path.to_owned(),
                    reason: "symlinks are not allowed".to_owned(),
                });
            }
            let is_last = idx + 1 == components.len();
            if !is_last && !meta.file_type().is_dir() {
                return Err(WorkflowInspectError::UnsafePath {
                    path: relative_path.to_owned(),
                    reason: "intermediate path segment is not a directory".to_owned(),
                });
            }
        }

        let meta = fs::symlink_metadata(&cursor).map_err(|e| {
            WorkflowInspectError::Io(format!("failed to stat '{relative_path}': {e}"))
        })?;
        if meta.file_type().is_symlink() {
            return Err(WorkflowInspectError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "symlinks are not allowed".to_owned(),
            });
        }
        if !meta.file_type().is_file() {
            return Err(WorkflowInspectError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "target must be a regular file".to_owned(),
            });
        }

        let limit = self.effective_max_bytes();
        if meta.len() > limit as u64 {
            return Err(WorkflowInspectError::PayloadTooLarge {
                bytes: meta.len(),
                limit,
            });
        }

        let canonical_target = foundation::path::canonicalize(&cursor).map_err(|e| {
            WorkflowInspectError::Io(format!("failed to resolve '{relative_path}': {e}"))
        })?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(WorkflowInspectError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "resolved path escapes sandbox root".to_owned(),
            });
        }

        let file = File::open(&cursor).map_err(|e| {
            WorkflowInspectError::Io(format!("failed to open '{relative_path}': {e}"))
        })?;
        let opened = file.metadata().map_err(|e| {
            WorkflowInspectError::Io(format!("failed to inspect '{relative_path}': {e}"))
        })?;
        if !opened.file_type().is_file() {
            return Err(WorkflowInspectError::UnsafePath {
                path: relative_path.to_owned(),
                reason: "opened target is not a regular file".to_owned(),
            });
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != opened.dev() || meta.ino() != opened.ino() {
                return Err(WorkflowInspectError::Io(format!(
                    "'{relative_path}' changed while it was being opened"
                )));
            }
        }

        let capacity = usize::try_from(meta.len()).unwrap_or(0).min(limit);
        let mut bytes = Vec::with_capacity(capacity);
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                WorkflowInspectError::Io(format!("failed to read '{relative_path}': {e}"))
            })?;
        if bytes.len() > limit {
            return Err(WorkflowInspectError::PayloadTooLarge {
                bytes: bytes.len() as u64,
                limit,
            });
        }
        String::from_utf8(bytes).map_err(|e| WorkflowInspectError::InvalidUtf8(e.to_string()))
    }
}

/// Fail-closed validation and compact MCP summary for a `forge.workflow.v1` JSON string.
pub fn inspect_workflow_json(raw: &str) -> Result<JsonValue, WorkflowInspectError> {
    WorkflowPlanInspector::default().inspect_json(raw)
}

/// Fail-closed validation and compact MCP summary for a sandboxed relative workflow file under `root`.
pub fn inspect_workflow_file(
    root: &Path,
    relative_path: &str,
) -> Result<JsonValue, WorkflowInspectError> {
    WorkflowPlanInspector::default().inspect_file(root, relative_path)
}

/// Fail-closed comparison of two `forge.workflow.v1` JSON plans into a structured diff payload.
pub fn compare_workflow_plans(
    before_json: &str,
    after_json: &str,
) -> Result<JsonValue, WorkflowInspectError> {
    WorkflowPlanInspector::default().compare_json_payload(before_json, after_json)
}

/// Validates a relative path intended to resolve under a sandbox root.
///
/// Rejects empty paths, control characters, backslashes, absolute paths, Windows drive/UNC
/// prefixes (on every OS), and parent-directory traversal (`..`).
pub fn validate_relative_path(relative_path: &str) -> Result<PathBuf, WorkflowInspectError> {
    let err = |reason: &str| WorkflowInspectError::UnsafePath {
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

/// Returns `true` if `verb` is permitted for `studio` under Forge's strict studio verb policy.
///
/// Always rejects `workflow_run` / recursive workflow triggers and verbs outside the studio's
/// sanctioned prefixes and commands.
pub fn is_valid_studio_verb(studio: StudioKind, verb: &str) -> bool {
    if verb.is_empty() || is_recursive_verb(verb) {
        return false;
    }
    // Enforce the same token syntax as `workflow_manifest` even when called standalone.
    let mut bytes = verb.bytes();
    let syntax_ok = matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    if !syntax_ok {
        return false;
    }

    let (prefixes, exact): (&[&str], &[&str]) = match studio {
        StudioKind::Cad => (&["cad_", "model_", "study_"], &["run_studio", "query"]),
        StudioKind::Dcc => (
            &["dcc_", "physics_", "lookdev_", "asset_gen_", "graph_"],
            &["set_biome", "set_nodegraph", "run_studio", "query"],
        ),
        StudioKind::ImageTexture => (
            &[
                "image_",
                "tex_",
                "texture_",
                "lookdev_",
                "asset_gen_",
                "graph_",
            ],
            &["run_studio", "query"],
        ),
        StudioKind::Media => (&["media_"], &["run_studio", "query"]),
        StudioKind::Audio => (
            &["audio_", "daw_", "mix_"],
            &["set_audio_fx", "run_studio", "query"],
        ),
        StudioKind::SimAnalysis => (
            &["sim_", "physics_", "study_", "math_graph_"],
            &["run_studio", "query"],
        ),
        StudioKind::DevSelfHost => (
            &["dev_", "project_"],
            &[
                "package_game",
                "save_workspace",
                "load_session",
                "save_session",
                "checkpoint_session",
                "switch_mode",
                "run_studio",
                "query",
            ],
        ),
        StudioKind::Eda => (&["eda_"], &["run_studio", "query"]),
        StudioKind::Geo => (&["geo_"], &["run_studio", "query"]),
    };

    if exact.contains(&verb) {
        return true;
    }
    prefixes.iter().any(|prefix| {
        verb.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty())
    })
}

fn studio_verb_hint(studio: StudioKind) -> &'static str {
    match studio {
        StudioKind::Cad => "expected cad_*, model_*, study_*, run_studio, or query",
        StudioKind::Dcc => {
            "expected dcc_*, physics_*, lookdev_*, asset_gen_*, graph_*, set_biome, set_nodegraph, run_studio, or query"
        }
        StudioKind::ImageTexture => {
            "expected image_*, tex_*, texture_*, lookdev_*, asset_gen_*, graph_*, run_studio, or query"
        }
        StudioKind::Media => "expected media_*, run_studio, or query",
        StudioKind::Audio => "expected audio_*, daw_*, mix_*, set_audio_fx, run_studio, or query",
        StudioKind::SimAnalysis => {
            "expected sim_*, physics_*, study_*, math_graph_*, run_studio, or query"
        }
        StudioKind::DevSelfHost => {
            "expected dev_*, project_*, package_game, session/workspace verbs, run_studio, or query"
        }
        StudioKind::Eda => "expected eda_*, run_studio, or query",
        StudioKind::Geo => "expected geo_*, run_studio, or query",
    }
}

fn is_recursive_verb(verb: &str) -> bool {
    let lower = verb.to_ascii_lowercase();
    lower == WORKFLOW_RUN_VERB
        || lower.starts_with("workflow_run_")
        || lower.starts_with("workflow_run.")
        || lower.starts_with("workflow_run-")
        || lower == "run_workflow"
}

fn check_no_recursive_workflow_run(step: &WorkflowStep) -> Result<(), WorkflowInspectError> {
    if is_recursive_verb(&step.verb) {
        return Err(WorkflowInspectError::RecursiveWorkflowRun {
            step: step.id.clone(),
            detail: format!("verb '{}' may not nest {WORKFLOW_RUN_VERB}", step.verb),
        });
    }
    for arg in &step.args {
        let lower = arg.to_ascii_lowercase();
        if lower == WORKFLOW_RUN_VERB
            || lower.starts_with("workflow_run=")
            || lower.ends_with("=workflow_run")
        {
            return Err(WorkflowInspectError::RecursiveWorkflowRun {
                step: step.id.clone(),
                detail: format!("argument '{arg}' references forbidden {WORKFLOW_RUN_VERB}"),
            });
        }
    }
    Ok(())
}

/// Computes deterministic parallelizable execution waves (longest-path DAG depth) using
/// level-by-level Kahn peeling.
fn compute_execution_waves(
    steps: &[WorkflowStep],
) -> Result<(Vec<ExecutionWave>, BTreeMap<&str, usize>), WorkflowInspectError> {
    let by_id: BTreeMap<&str, &WorkflowStep> = steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for step in steps {
        let unique_deps: BTreeSet<&str> = step.depends_on.iter().map(String::as_str).collect();
        indegree.insert(step.id.as_str(), unique_deps.len());
        for dep in unique_deps {
            dependents.entry(dep).or_default().push(step.id.as_str());
        }
    }

    let mut current: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();

    let mut waves = Vec::new();
    let mut levels: BTreeMap<&str, usize> = BTreeMap::new();
    let mut visited = 0usize;

    while !current.is_empty() {
        let level = waves.len();
        let mut next: BTreeSet<&str> = BTreeSet::new();
        let mut step_ids = Vec::with_capacity(current.len());
        let mut studios_set: BTreeSet<String> = BTreeSet::new();

        for id in &current {
            visited += 1;
            levels.insert(*id, level);
            step_ids.push((*id).to_owned());
            if let Some(step) = by_id.get(id) {
                studios_set.insert(step.studio.as_str().to_owned());
            }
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

        waves.push(ExecutionWave {
            level,
            step_ids,
            studios: studios_set.into_iter().collect(),
        });
        current = next;
    }

    if visited != steps.len() {
        let stuck = indegree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(id, _)| id.to_owned())
            .collect();
        return Err(WorkflowInspectError::Manifest(WorkflowError::Cycle(stuck)));
    }

    Ok((waves, levels))
}

fn compiled_command_lines(script: &str) -> Vec<&str> {
    script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

fn truncate_preview_line(line: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_owned();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }
    let mut out: String = line.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Computes a SHA-256 digest over the canonical DAG plan (steps ordered by deterministic
/// `execution_order`, with `depends_on` and `produces` sorted as sets).
fn canonical_plan_sha256(manifest: &WorkflowManifest, order: &[&WorkflowStep]) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(manifest.schema.clone()),
    );
    root.insert("name".to_owned(), JsonValue::String(manifest.name.clone()));
    if let Some(desc) = &manifest.description {
        root.insert("description".to_owned(), JsonValue::String(desc.clone()));
    }
    let steps = order
        .iter()
        .map(|s| {
            let mut deps = s.depends_on.clone();
            deps.sort();
            let mut produces = s.produces.clone();
            produces.sort();
            json_obj(vec![
                ("id", JsonValue::String(s.id.clone())),
                ("studio", JsonValue::String(s.studio.as_str().to_owned())),
                ("verb", JsonValue::String(s.verb.clone())),
                ("args", str_array(&s.args)),
                ("depends_on", str_array(&deps)),
                ("produces", str_array(&produces)),
            ])
        })
        .collect();
    root.insert("steps".to_owned(), JsonValue::Array(steps));
    let canonical = to_text(&JsonValue::Object(root));
    foundation::sha256::sha256_hex(canonical.as_bytes())
}

fn diff_step_fields(before: &WorkflowStep, after: &WorkflowStep) -> Vec<String> {
    let mut fields = Vec::new();
    if before.studio != after.studio {
        fields.push("studio".to_owned());
    }
    if before.verb != after.verb {
        fields.push("verb".to_owned());
    }
    if before.args != after.args {
        fields.push("args".to_owned());
    }
    let b_deps: BTreeSet<&str> = before.depends_on.iter().map(String::as_str).collect();
    let a_deps: BTreeSet<&str> = after.depends_on.iter().map(String::as_str).collect();
    if b_deps != a_deps {
        fields.push("depends_on".to_owned());
    }
    let b_prod: BTreeSet<&str> = before.produces.iter().map(String::as_str).collect();
    let a_prod: BTreeSet<&str> = after.produces.iter().map(String::as_str).collect();
    if b_prod != a_prod {
        fields.push("produces".to_owned());
    }
    fields
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn stabilize_token_estimate<F>(build: F) -> usize
where
    F: Fn(usize) -> JsonValue,
{
    let first = estimate_tokens(&to_text(&build(0)));
    let second = estimate_tokens(&to_text(&build(first)));
    if second == first {
        first
    } else {
        estimate_tokens(&to_text(&build(second)))
    }
}
