//! Saved-run comparison, regression/drift diffing and replay verification
//! (`forge.workflow-run-snapshot.v1` / `forge.workflow-diff.v1`).
//!
//! A [`RunSnapshot`] is a saved workflow run: its run id, the manifest digest, every step's
//! status, cache key, duration and artifact digests, plus named scalar metrics (frame time, peak
//! stress, file size, ...). Snapshots are built from a [`WorkflowRunJournal`] with
//! [`RunSnapshot::from_journal`] and serialize to canonical JSON with a `snapshot_sha256`
//! integrity digest.
//!
//! [`diff_workflow_runs`] compares two snapshots under [`DiffOptions`] and returns a
//! [`WorkflowDiff`]: a flat, sorted list of [`StepDrift`], [`ArtifactDrift`] and [`MetricDrift`]
//! entries, each graded with a [`DiffSeverity`]. Metrics are compared with an absolute plus
//! relative tolerance and an optional direction, so a slower frame time is a regression while a
//! faster one is only informational.
//!
//! [`verify_replay_equivalence`] checks that a replayed run reproduced the original: same
//! manifest, same steps and statuses (`succeeded` and `cached` count as equal), same cache keys,
//! byte-identical artifacts and metrics within tolerance. Durations are ignored.
//!
//! Every entry point is fail-closed: NaN or infinite tolerances and metric values, unsupported or
//! mismatched schemas, empty or unsafe run ids, unknown or missing JSON fields, unsorted or
//! duplicate entries, inconsistent severities and digest mismatches are all refused. The digest
//! detects accidental or naive edits; it is not a signature.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use foundation::json::{
    JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options, to_json_canonical,
};
use foundation::sha256::sha256_hex;

use crate::workflow_manifest::MAX_WORKFLOW_STEPS;
use crate::workflow_runner::{StepStatus, WorkflowRunJournal};

/// Schema tag every run snapshot carries.
pub const RUN_SNAPSHOT_SCHEMA: &str = "forge.workflow-run-snapshot.v1";

/// Schema tag of diff and replay-check documents.
pub const WORKFLOW_DIFF_SCHEMA: &str = "forge.workflow-diff.v1";

/// Maximum serialized snapshot size in bytes (2 MiB).
pub const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum serialized diff or replay-check size in bytes (4 MiB).
pub const MAX_DIFF_BYTES: usize = 4 * 1024 * 1024;

/// Maximum run id length in bytes.
pub const MAX_RUN_ID_BYTES: usize = 128;

/// Maximum number of metrics one snapshot may record.
pub const MAX_METRICS: usize = 256;

/// Maximum metric name length in bytes.
pub const MAX_METRIC_NAME_BYTES: usize = 128;

/// Maximum number of artifacts one step may record.
pub const MAX_SNAPSHOT_STEP_ARTIFACTS: usize = 32;

/// Maximum number of per-metric policies in [`DiffOptions`].
pub const MAX_METRIC_POLICIES: usize = 256;

const MAX_STEP_ID_BYTES: usize = 128;
const MAX_ARTIFACT_PATH_BYTES: usize = 256;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_DURATION_MS: u64 = i64::MAX as u64;
const MAX_REASON_BYTES: usize = 2048;

const SNAPSHOT_FIELDS: &[&str] = &[
    "schema",
    "run_id",
    "workflow_name",
    "manifest_sha256",
    "steps",
    "metrics",
    "snapshot_sha256",
];
const SNAPSHOT_STEP_FIELDS: &[&str] = &["id", "status", "cache_key", "duration_ms", "artifacts"];
const DIFF_FIELDS: &[&str] = &[
    "schema",
    "kind",
    "before_run_id",
    "after_run_id",
    "workflow_name_changed",
    "manifest_changed",
    "severity",
    "steps",
    "artifacts",
    "metrics",
];
const STEP_DRIFT_FIELDS: &[&str] = &["id", "kind", "before", "after", "severity"];
const ARTIFACT_DRIFT_FIELDS: &[&str] = &["step_id", "path", "before", "after", "severity"];
const METRIC_DRIFT_FIELDS: &[&str] = &["name", "before", "after", "severity"];
const REPLAY_FIELDS: &[&str] = &[
    "schema",
    "kind",
    "original_run_id",
    "replay_run_id",
    "equivalent",
    "mismatches",
    "diff",
];

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

/// Why a snapshot, diff, replay check or set of options was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowDiffError {
    /// The document text exceeds its size limit.
    TooLarge { bytes: usize, limit: usize },
    /// JSON syntax error, duplicate key or depth limit.
    Parse(String),
    /// `schema` is not the supported tag.
    WrongSchema { found: String, expected: String },
    /// The two snapshots being compared carry different schema tags.
    SchemaMismatch { before: String, after: String },
    /// A tolerance, ratio or metric value is NaN or infinite.
    NonFinite { context: String },
    /// A field is unknown, missing, mistyped or out of range.
    Invalid { context: String, reason: String },
    /// `snapshot_sha256` does not match the document.
    Tampered { expected: String, found: String },
}

impl fmt::Display for WorkflowDiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "workflow diff document is {bytes} bytes; limit is {limit}"
                )
            }
            Self::Parse(m) => write!(f, "workflow diff JSON error: {m}"),
            Self::WrongSchema { found, expected } => {
                write!(f, "unsupported schema '{found}'; expected '{expected}'")
            }
            Self::SchemaMismatch { before, after } => write!(
                f,
                "cannot compare runs with different schemas: '{before}' vs '{after}'"
            ),
            Self::NonFinite { context } => write!(f, "{context} must be a finite number"),
            Self::Invalid { context, reason } => write!(f, "invalid {context}: {reason}"),
            Self::Tampered { expected, found } => write!(
                f,
                "run snapshot digest mismatch: recorded {found}, computed {expected}"
            ),
        }
    }
}

impl std::error::Error for WorkflowDiffError {}

fn invalid(context: impl Into<String>, reason: impl Into<String>) -> WorkflowDiffError {
    WorkflowDiffError::Invalid {
        context: context.into(),
        reason: reason.into(),
    }
}

fn non_finite(context: impl Into<String>) -> WorkflowDiffError {
    WorkflowDiffError::NonFinite {
        context: context.into(),
    }
}

// ---------------------------------------------------------------------------------------------
// Severity
// ---------------------------------------------------------------------------------------------

/// How serious a difference is. Ordered from harmless to blocking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DiffSeverity {
    /// No difference (or only differences within tolerance).
    #[default]
    Equivalent,
    /// Expected or beneficial change (new artifact, improved metric, cache hit).
    Info,
    /// Change that needs a look but is not necessarily wrong (neutral drift, slower step).
    Warning,
    /// Something got worse or went missing.
    Regression,
}

impl DiffSeverity {
    /// Every severity, in ascending order.
    pub const ALL: [Self; 4] = [
        Self::Equivalent,
        Self::Info,
        Self::Warning,
        Self::Regression,
    ];

    /// Stable snake_case wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Equivalent => "equivalent",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Regression => "regression",
        }
    }

    /// Parses a wire name exactly.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }
}

impl fmt::Display for DiffSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------------------------

/// One step of a saved run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSnapshot {
    pub id: String,
    pub status: StepStatus,
    /// Lowercase hex cache key; `None` when an upstream step did not complete.
    pub cache_key: Option<String>,
    pub duration_ms: u64,
    /// Relative artifact path to lowercase hex SHA-256 digest.
    pub artifacts: BTreeMap<String, String>,
}

/// A saved workflow run that can be compared against another one.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSnapshot {
    pub schema: String,
    /// Caller-chosen identifier, e.g. `nightly-2026-12-21` or a commit SHA.
    pub run_id: String,
    pub workflow_name: String,
    pub manifest_sha256: String,
    /// Steps in execution order.
    pub steps: Vec<StepSnapshot>,
    /// Named scalar measurements. Values must be finite.
    pub metrics: BTreeMap<String, f64>,
}

impl RunSnapshot {
    /// Captures a validated run journal under `run_id` with the given metrics.
    pub fn from_journal(
        run_id: &str,
        journal: &WorkflowRunJournal,
        metrics: BTreeMap<String, f64>,
    ) -> Result<Self, WorkflowDiffError> {
        journal
            .validate()
            .map_err(|e| invalid("journal", e.to_string()))?;
        let snapshot = Self {
            schema: RUN_SNAPSHOT_SCHEMA.to_owned(),
            run_id: run_id.to_owned(),
            workflow_name: journal.workflow_name.clone(),
            manifest_sha256: journal.manifest_sha256.clone(),
            steps: journal
                .steps
                .iter()
                .map(|r| StepSnapshot {
                    id: r.id.clone(),
                    status: r.status,
                    cache_key: r.cache_key.clone(),
                    duration_ms: r.duration_ms,
                    artifacts: r.artifacts.clone(),
                })
                .collect(),
            metrics,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Looks up a step by id.
    pub fn step(&self, id: &str) -> Option<&StepSnapshot> {
        self.steps.iter().find(|s| s.id == id)
    }

    /// Checks every invariant that [`Self::from_json_str`] enforces except the digest.
    pub fn validate(&self) -> Result<(), WorkflowDiffError> {
        if self.schema != RUN_SNAPSHOT_SCHEMA {
            return Err(WorkflowDiffError::WrongSchema {
                found: self.schema.clone(),
                expected: RUN_SNAPSHOT_SCHEMA.to_owned(),
            });
        }
        validate_run_id(&self.run_id, "run_id")?;
        validate_text(&self.workflow_name, "workflow_name")?;
        if !is_sha256_hex(&self.manifest_sha256) {
            return Err(invalid(
                "manifest_sha256",
                "must be 64 lowercase hex characters",
            ));
        }
        if self.steps.is_empty() {
            return Err(invalid("steps", "must not be empty"));
        }
        if self.steps.len() > MAX_WORKFLOW_STEPS {
            return Err(invalid(
                "steps",
                format!(
                    "{} steps exceed the limit of {MAX_WORKFLOW_STEPS}",
                    self.steps.len()
                ),
            ));
        }
        let mut seen = BTreeSet::new();
        for (i, step) in self.steps.iter().enumerate() {
            let ctx = format!("steps[{i}]");
            if !is_safe_id(&step.id, MAX_STEP_ID_BYTES) {
                return Err(invalid(&ctx, format!("invalid step id {:?}", step.id)));
            }
            if !seen.insert(step.id.as_str()) {
                return Err(invalid(&ctx, format!("duplicate step id '{}'", step.id)));
            }
            if let Some(key) = &step.cache_key
                && !is_sha256_hex(key)
            {
                return Err(invalid(
                    &ctx,
                    "cache_key must be 64 lowercase hex characters",
                ));
            }
            if step.duration_ms > MAX_DURATION_MS {
                return Err(invalid(&ctx, "duration_ms is out of range"));
            }
            if matches!(step.status, StepStatus::Pending | StepStatus::Skipped)
                && step.duration_ms != 0
            {
                return Err(invalid(
                    &ctx,
                    format!("{} step must have duration_ms 0", step.status),
                ));
            }
            if !step.status.is_complete() && !step.artifacts.is_empty() {
                return Err(invalid(
                    &ctx,
                    format!("{} step must not record artifacts", step.status),
                ));
            }
            if step.artifacts.len() > MAX_SNAPSHOT_STEP_ARTIFACTS {
                return Err(invalid(
                    &ctx,
                    format!("more than {MAX_SNAPSHOT_STEP_ARTIFACTS} artifacts"),
                ));
            }
            for (path, digest) in &step.artifacts {
                validate_artifact_path(path)
                    .map_err(|r| invalid(&ctx, format!("artifact path {path:?} {r}")))?;
                if !is_sha256_hex(digest) {
                    return Err(invalid(
                        &ctx,
                        format!("artifact {path:?} digest must be 64 lowercase hex characters"),
                    ));
                }
            }
        }
        if self.metrics.len() > MAX_METRICS {
            return Err(invalid(
                "metrics",
                format!("more than {MAX_METRICS} metrics"),
            ));
        }
        for (name, value) in &self.metrics {
            validate_metric_name(name, "metrics")?;
            if !value.is_finite() {
                return Err(non_finite(format!("metric '{name}'")));
            }
        }
        Ok(())
    }

    fn body_json(&self) -> BTreeMap<String, JsonValue> {
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        root.insert("run_id".to_owned(), JsonValue::String(self.run_id.clone()));
        root.insert(
            "workflow_name".to_owned(),
            JsonValue::String(self.workflow_name.clone()),
        );
        root.insert(
            "manifest_sha256".to_owned(),
            JsonValue::String(self.manifest_sha256.clone()),
        );
        let steps = self.steps.iter().map(step_snapshot_json).collect();
        root.insert("steps".to_owned(), JsonValue::Array(steps));
        let metrics = self
            .metrics
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::Float(*v)))
            .collect();
        root.insert("metrics".to_owned(), JsonValue::Object(metrics));
        root
    }

    /// Serializes the snapshot to canonical JSON with a `snapshot_sha256` integrity digest.
    pub fn to_json(&self) -> Result<String, WorkflowDiffError> {
        self.validate()?;
        let mut root = self.body_json();
        let digest = body_digest(&root)?;
        root.insert("snapshot_sha256".to_owned(), JsonValue::String(digest));
        let text = canonical(&JsonValue::Object(root))?;
        check_size(text.len(), MAX_SNAPSHOT_BYTES)?;
        Ok(text)
    }

    /// Parses and fully validates a snapshot, including its integrity digest.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowDiffError> {
        let value = parse_strict(input, MAX_SNAPSHOT_BYTES)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("document", "must be a JSON object"))?;
        // Check the schema before the field set so a future version reports WrongSchema.
        let schema = req_str(obj, "schema", "document")?;
        if schema != RUN_SNAPSHOT_SCHEMA {
            return Err(WorkflowDiffError::WrongSchema {
                found: schema.to_owned(),
                expected: RUN_SNAPSHOT_SCHEMA.to_owned(),
            });
        }
        reject_unknown(obj, SNAPSHOT_FIELDS, "document")?;
        let found = req_str(obj, "snapshot_sha256", "document")?;
        if !is_sha256_hex(found) {
            return Err(invalid(
                "snapshot_sha256",
                "must be 64 lowercase hex characters",
            ));
        }

        let steps_arr = req_arr(obj, "steps", "document")?;
        if steps_arr.len() > MAX_WORKFLOW_STEPS {
            return Err(invalid(
                "steps",
                format!(
                    "{} steps exceed the limit of {MAX_WORKFLOW_STEPS}",
                    steps_arr.len()
                ),
            ));
        }
        let steps = steps_arr
            .iter()
            .enumerate()
            .map(|(i, v)| step_snapshot_from_json(v, i))
            .collect::<Result<Vec<_>, _>>()?;

        let metrics_obj = req_obj(obj, "metrics", "document")?;
        if metrics_obj.len() > MAX_METRICS {
            return Err(invalid(
                "metrics",
                format!("more than {MAX_METRICS} metrics"),
            ));
        }
        let mut metrics = BTreeMap::new();
        for (name, value) in metrics_obj {
            metrics.insert(name.clone(), json_f64(value, &format!("metric '{name}'"))?);
        }

        let snapshot = Self {
            schema: schema.to_owned(),
            run_id: req_str(obj, "run_id", "document")?.to_owned(),
            workflow_name: req_str(obj, "workflow_name", "document")?.to_owned(),
            manifest_sha256: req_str(obj, "manifest_sha256", "document")?.to_owned(),
            steps,
            metrics,
        };

        let mut body = obj.clone();
        body.remove("snapshot_sha256");
        let expected = body_digest(&body)?;
        if expected != found {
            return Err(WorkflowDiffError::Tampered {
                expected,
                found: found.to_owned(),
            });
        }
        snapshot.validate()?;
        Ok(snapshot)
    }
}

fn step_snapshot_json(step: &StepSnapshot) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("id".to_owned(), JsonValue::String(step.id.clone()));
    m.insert(
        "status".to_owned(),
        JsonValue::String(step.status.as_str().to_owned()),
    );
    m.insert("cache_key".to_owned(), opt_str(step.cache_key.as_ref()));
    m.insert("duration_ms".to_owned(), u64_json(step.duration_ms));
    let artifacts = step
        .artifacts
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
        .collect();
    m.insert("artifacts".to_owned(), JsonValue::Object(artifacts));
    JsonValue::Object(m)
}

fn step_snapshot_from_json(
    value: &JsonValue,
    idx: usize,
) -> Result<StepSnapshot, WorkflowDiffError> {
    let ctx = format!("steps[{idx}]");
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(&ctx, "must be an object"))?;
    reject_unknown(obj, SNAPSHOT_STEP_FIELDS, &ctx)?;
    let status = parse_status(req_str(obj, "status", &ctx)?, &ctx)?;
    let cache_key = opt_str_field(obj, "cache_key", &ctx)?;
    let duration_ms = req_u64(obj, "duration_ms", &ctx)?;
    let art_obj = req_obj(obj, "artifacts", &ctx)?;
    if art_obj.len() > MAX_SNAPSHOT_STEP_ARTIFACTS {
        return Err(invalid(
            &ctx,
            format!("more than {MAX_SNAPSHOT_STEP_ARTIFACTS} artifacts"),
        ));
    }
    let mut artifacts = BTreeMap::new();
    for (path, digest) in art_obj {
        let digest = digest
            .as_str()
            .ok_or_else(|| invalid(&ctx, format!("artifact {path:?} digest must be a string")))?;
        artifacts.insert(path.clone(), digest.to_owned());
    }
    Ok(StepSnapshot {
        id: req_str(obj, "id", &ctx)?.to_owned(),
        status,
        cache_key,
        duration_ms,
        artifacts,
    })
}

// ---------------------------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------------------------

/// Which direction of change is bad for a metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MetricDirection {
    /// Any out-of-tolerance change is a [`DiffSeverity::Warning`].
    #[default]
    Neutral,
    /// An increase is a regression (frame time, memory, error).
    LowerIsBetter,
    /// A decrease is a regression (throughput, safety factor, score).
    HigherIsBetter,
}

/// Tolerance and direction for one metric.
///
/// Two values `a` and `b` match when `|a - b| <= abs_tolerance + rel_tolerance * max(|a|, |b|)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricPolicy {
    pub abs_tolerance: f64,
    pub rel_tolerance: f64,
    pub direction: MetricDirection,
}

impl Default for MetricPolicy {
    fn default() -> Self {
        Self {
            abs_tolerance: 0.0,
            rel_tolerance: 0.0,
            direction: MetricDirection::Neutral,
        }
    }
}

impl MetricPolicy {
    fn validate(&self, ctx: &str) -> Result<(), WorkflowDiffError> {
        check_tolerance(self.abs_tolerance, &format!("{ctx} abs_tolerance"))?;
        check_tolerance(self.rel_tolerance, &format!("{ctx} rel_tolerance"))
    }

    /// `true` when `before` and `after` match within this policy.
    pub fn within(&self, before: f64, after: f64) -> bool {
        if before == after {
            return true;
        }
        let diff = (after - before).abs();
        let scale = before.abs().max(after.abs());
        diff <= self.abs_tolerance + self.rel_tolerance * scale
    }
}

/// When a slower step counts as a duration regression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DurationPolicy {
    /// Flag when `after > before * (1 + max_slowdown_ratio)`.
    pub max_slowdown_ratio: f64,
    /// ...and `after - before >= min_delta_ms`, which keeps millisecond jitter quiet.
    pub min_delta_ms: u64,
}

impl Default for DurationPolicy {
    fn default() -> Self {
        Self {
            max_slowdown_ratio: 0.5,
            min_delta_ms: 250,
        }
    }
}

/// How [`diff_workflow_runs`] grades differences.
///
/// The default compares metrics exactly with a neutral direction and flags steps that got more
/// than 50% and at least 250 ms slower.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffOptions {
    /// Policy for metrics without an entry in `metric_policies`.
    pub default_metric: MetricPolicy,
    /// Per-metric overrides.
    pub metric_policies: BTreeMap<String, MetricPolicy>,
    /// Step duration regression detection; `None` ignores durations.
    pub duration: Option<DurationPolicy>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            default_metric: MetricPolicy::default(),
            metric_policies: BTreeMap::new(),
            duration: Some(DurationPolicy::default()),
        }
    }
}

impl DiffOptions {
    /// Rejects NaN, infinite or negative tolerances and invalid metric names.
    pub fn validate(&self) -> Result<(), WorkflowDiffError> {
        self.default_metric.validate("default_metric")?;
        if self.metric_policies.len() > MAX_METRIC_POLICIES {
            return Err(invalid(
                "metric_policies",
                format!("more than {MAX_METRIC_POLICIES} policies"),
            ));
        }
        for (name, policy) in &self.metric_policies {
            validate_metric_name(name, "metric_policies")?;
            policy.validate(&format!("metric_policies['{name}']"))?;
        }
        if let Some(d) = &self.duration {
            check_tolerance(d.max_slowdown_ratio, "duration max_slowdown_ratio")?;
            if d.min_delta_ms > MAX_DURATION_MS {
                return Err(invalid("duration", "min_delta_ms is out of range"));
            }
        }
        Ok(())
    }

    /// Policy that applies to `metric`.
    pub fn policy_for(&self, metric: &str) -> &MetricPolicy {
        self.metric_policies
            .get(metric)
            .unwrap_or(&self.default_metric)
    }
}

fn check_tolerance(value: f64, ctx: &str) -> Result<(), WorkflowDiffError> {
    if !value.is_finite() {
        return Err(non_finite(ctx));
    }
    if value < 0.0 {
        return Err(invalid(ctx, "must not be negative"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Diff entries
// ---------------------------------------------------------------------------------------------

/// What changed about a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepDriftKind {
    /// Step only in the `after` run.
    Added,
    /// Step only in the `before` run.
    Removed,
    /// Status changed.
    StatusChanged {
        before: StepStatus,
        after: StepStatus,
    },
    /// Cache key changed (the step's inputs differ).
    CacheKeyChanged,
    /// The step got slower than [`DurationPolicy`] allows.
    DurationRegressed { before_ms: u64, after_ms: u64 },
}

impl StepDriftKind {
    /// Stable snake_case wire name.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::StatusChanged { .. } => "status_changed",
            Self::CacheKeyChanged => "cache_key_changed",
            Self::DurationRegressed { .. } => "duration_regressed",
        }
    }

    const fn rank(&self) -> u8 {
        match self {
            Self::Added => 0,
            Self::Removed => 1,
            Self::StatusChanged { .. } => 2,
            Self::CacheKeyChanged => 3,
            Self::DurationRegressed { .. } => 4,
        }
    }

    /// Severity this kind of drift always carries.
    pub fn severity(&self) -> DiffSeverity {
        match *self {
            Self::Added => DiffSeverity::Warning,
            Self::Removed => DiffSeverity::Regression,
            Self::StatusChanged { before, after } => {
                match (before.is_complete(), after.is_complete()) {
                    (true, false) => DiffSeverity::Regression,
                    (false, true) | (true, true) => DiffSeverity::Info,
                    (false, false) => DiffSeverity::Warning,
                }
            }
            Self::CacheKeyChanged => DiffSeverity::Info,
            Self::DurationRegressed { .. } => DiffSeverity::Warning,
        }
    }
}

/// One step-level difference. `severity` always equals [`StepDriftKind::severity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDrift {
    pub id: String,
    pub kind: StepDriftKind,
    pub severity: DiffSeverity,
}

/// Artifact digest difference for a step present in both runs. `None` means absent on that side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDrift {
    pub step_id: String,
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    /// `Info` when added, `Regression` when removed or when the content changed although the
    /// step's cache key (its inputs) did not, `Warning` when the content changed with new inputs.
    pub severity: DiffSeverity,
}

/// Out-of-tolerance metric difference. `None` means absent on that side.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricDrift {
    pub name: String,
    pub before: Option<f64>,
    pub after: Option<f64>,
    pub severity: DiffSeverity,
}

impl MetricDrift {
    /// `after - before` when both sides exist and the difference is finite.
    pub fn delta(&self) -> Option<f64> {
        let d = self.after? - self.before?;
        d.is_finite().then_some(d)
    }
}

/// Graded comparison of two saved runs.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowDiff {
    pub before_run_id: String,
    pub after_run_id: String,
    pub workflow_name_changed: bool,
    pub manifest_changed: bool,
    /// Sorted by step id, then kind (added, removed, status, cache key, duration).
    pub steps: Vec<StepDrift>,
    /// Sorted by step id, then path.
    pub artifacts: Vec<ArtifactDrift>,
    /// Sorted by name.
    pub metrics: Vec<MetricDrift>,
}

impl WorkflowDiff {
    /// Highest severity of any entry. A changed manifest is `Info`, a renamed workflow `Warning`.
    pub fn severity(&self) -> DiffSeverity {
        let header = [
            (self.manifest_changed, DiffSeverity::Info),
            (self.workflow_name_changed, DiffSeverity::Warning),
        ]
        .into_iter()
        .filter_map(|(on, s)| on.then_some(s));
        header
            .chain(self.steps.iter().map(|s| s.severity))
            .chain(self.artifacts.iter().map(|a| a.severity))
            .chain(self.metrics.iter().map(|m| m.severity))
            .max()
            .unwrap_or(DiffSeverity::Equivalent)
    }

    /// `true` when no difference was found.
    pub fn is_empty(&self) -> bool {
        !self.workflow_name_changed
            && !self.manifest_changed
            && self.steps.is_empty()
            && self.artifacts.is_empty()
            && self.metrics.is_empty()
    }

    /// `true` when any entry is a [`DiffSeverity::Regression`].
    pub fn has_regressions(&self) -> bool {
        self.severity() == DiffSeverity::Regression
    }

    /// Number of entries (steps, artifacts and metrics) at `severity`.
    pub fn count(&self, severity: DiffSeverity) -> usize {
        self.steps.iter().filter(|s| s.severity == severity).count()
            + self
                .artifacts
                .iter()
                .filter(|a| a.severity == severity)
                .count()
            + self
                .metrics
                .iter()
                .filter(|m| m.severity == severity)
                .count()
    }

    /// Checks ids, sort order, uniqueness, value ranges and severity consistency.
    pub fn validate(&self) -> Result<(), WorkflowDiffError> {
        validate_run_id(&self.before_run_id, "before_run_id")?;
        validate_run_id(&self.after_run_id, "after_run_id")?;
        let total = self.steps.len() + self.artifacts.len() + self.metrics.len();
        let limit = MAX_WORKFLOW_STEPS * (5 + 2 * MAX_SNAPSHOT_STEP_ARTIFACTS) + 2 * MAX_METRICS;
        if total > limit {
            return Err(invalid("diff", format!("more than {limit} entries")));
        }

        for (i, s) in self.steps.iter().enumerate() {
            let ctx = format!("steps[{i}]");
            if !is_safe_id(&s.id, MAX_STEP_ID_BYTES) {
                return Err(invalid(&ctx, format!("invalid step id {:?}", s.id)));
            }
            match s.kind {
                StepDriftKind::StatusChanged { before, after } if before == after => {
                    return Err(invalid(&ctx, "status_changed with equal statuses"));
                }
                StepDriftKind::DurationRegressed {
                    before_ms,
                    after_ms,
                } if after_ms <= before_ms
                    || before_ms > MAX_DURATION_MS
                    || after_ms > MAX_DURATION_MS =>
                {
                    return Err(invalid(&ctx, "duration_regressed must increase"));
                }
                _ => {}
            }
            if s.severity != s.kind.severity() {
                return Err(invalid(
                    &ctx,
                    format!(
                        "{} drift must have severity '{}'",
                        s.kind.as_str(),
                        s.kind.severity()
                    ),
                ));
            }
            if i > 0 {
                let prev = &self.steps[i - 1];
                if (prev.id.as_str(), prev.kind.rank()) >= (s.id.as_str(), s.kind.rank()) {
                    return Err(invalid(&ctx, "step drifts must be sorted and unique"));
                }
            }
        }

        for (i, a) in self.artifacts.iter().enumerate() {
            let ctx = format!("artifacts[{i}]");
            if !is_safe_id(&a.step_id, MAX_STEP_ID_BYTES) {
                return Err(invalid(&ctx, format!("invalid step id {:?}", a.step_id)));
            }
            validate_artifact_path(&a.path)
                .map_err(|r| invalid(&ctx, format!("artifact path {:?} {r}", a.path)))?;
            for d in [&a.before, &a.after].into_iter().flatten() {
                if !is_sha256_hex(d) {
                    return Err(invalid(&ctx, "digest must be 64 lowercase hex characters"));
                }
            }
            let allowed: &[DiffSeverity] = match (&a.before, &a.after) {
                (None, None) => return Err(invalid(&ctx, "before and after are both null")),
                (Some(b), Some(n)) if b == n => {
                    return Err(invalid(&ctx, "before and after digests are equal"));
                }
                (None, Some(_)) => &[DiffSeverity::Info],
                (Some(_), None) => &[DiffSeverity::Regression],
                (Some(_), Some(_)) => &[DiffSeverity::Warning, DiffSeverity::Regression],
            };
            if !allowed.contains(&a.severity) {
                return Err(invalid(
                    &ctx,
                    format!("severity '{}' does not fit this change", a.severity),
                ));
            }
            if i > 0 {
                let prev = &self.artifacts[i - 1];
                if (prev.step_id.as_str(), prev.path.as_str())
                    >= (a.step_id.as_str(), a.path.as_str())
                {
                    return Err(invalid(&ctx, "artifact drifts must be sorted and unique"));
                }
            }
        }

        for (i, m) in self.metrics.iter().enumerate() {
            let ctx = format!("metrics[{i}]");
            validate_metric_name(&m.name, &ctx)?;
            for v in [m.before, m.after].into_iter().flatten() {
                if !v.is_finite() {
                    return Err(non_finite(format!("{ctx} value")));
                }
            }
            let allowed: &[DiffSeverity] = match (m.before, m.after) {
                (None, None) => return Err(invalid(&ctx, "before and after are both null")),
                (None, Some(_)) => &[DiffSeverity::Info],
                (Some(_), None) => &[DiffSeverity::Regression],
                (Some(b), Some(n)) if b == n => {
                    return Err(invalid(&ctx, "before and after values are equal"));
                }
                (Some(_), Some(_)) => &[
                    DiffSeverity::Info,
                    DiffSeverity::Warning,
                    DiffSeverity::Regression,
                ],
            };
            if !allowed.contains(&m.severity) {
                return Err(invalid(
                    &ctx,
                    format!("severity '{}' does not fit this change", m.severity),
                ));
            }
            if i > 0 && self.metrics[i - 1].name >= m.name {
                return Err(invalid(&ctx, "metric drifts must be sorted and unique"));
            }
        }
        Ok(())
    }

    fn to_value(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert(
            "schema".to_owned(),
            JsonValue::String(WORKFLOW_DIFF_SCHEMA.to_owned()),
        );
        root.insert("kind".to_owned(), JsonValue::String("diff".to_owned()));
        root.insert(
            "before_run_id".to_owned(),
            JsonValue::String(self.before_run_id.clone()),
        );
        root.insert(
            "after_run_id".to_owned(),
            JsonValue::String(self.after_run_id.clone()),
        );
        root.insert(
            "workflow_name_changed".to_owned(),
            JsonValue::Bool(self.workflow_name_changed),
        );
        root.insert(
            "manifest_changed".to_owned(),
            JsonValue::Bool(self.manifest_changed),
        );
        root.insert(
            "severity".to_owned(),
            JsonValue::String(self.severity().as_str().to_owned()),
        );
        let steps = self.steps.iter().map(step_drift_json).collect();
        root.insert("steps".to_owned(), JsonValue::Array(steps));
        let arts = self.artifacts.iter().map(artifact_drift_json).collect();
        root.insert("artifacts".to_owned(), JsonValue::Array(arts));
        let metrics = self.metrics.iter().map(metric_drift_json).collect();
        root.insert("metrics".to_owned(), JsonValue::Array(metrics));
        JsonValue::Object(root)
    }

    /// Serializes the diff to canonical JSON (`forge.workflow-diff.v1`, kind `diff`).
    pub fn to_json(&self) -> Result<String, WorkflowDiffError> {
        self.validate()?;
        let text = canonical(&self.to_value())?;
        check_size(text.len(), MAX_DIFF_BYTES)?;
        Ok(text)
    }

    /// Parses and fully validates a diff document.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowDiffError> {
        let value = parse_strict(input, MAX_DIFF_BYTES)?;
        Self::from_value(&value, "document")
    }

    fn from_value(value: &JsonValue, ctx: &str) -> Result<Self, WorkflowDiffError> {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(ctx, "must be a JSON object"))?;
        check_diff_schema(obj, ctx, "diff")?;
        reject_unknown(obj, DIFF_FIELDS, ctx)?;

        let steps = req_arr(obj, "steps", ctx)?
            .iter()
            .enumerate()
            .map(|(i, v)| step_drift_from_json(v, &format!("{ctx}.steps[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        let artifacts = req_arr(obj, "artifacts", ctx)?
            .iter()
            .enumerate()
            .map(|(i, v)| artifact_drift_from_json(v, &format!("{ctx}.artifacts[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        let metrics = req_arr(obj, "metrics", ctx)?
            .iter()
            .enumerate()
            .map(|(i, v)| metric_drift_from_json(v, &format!("{ctx}.metrics[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;

        let diff = Self {
            before_run_id: req_str(obj, "before_run_id", ctx)?.to_owned(),
            after_run_id: req_str(obj, "after_run_id", ctx)?.to_owned(),
            workflow_name_changed: req_bool(obj, "workflow_name_changed", ctx)?,
            manifest_changed: req_bool(obj, "manifest_changed", ctx)?,
            steps,
            artifacts,
            metrics,
        };
        diff.validate()?;

        let recorded = parse_severity(req_str(obj, "severity", ctx)?, ctx)?;
        let computed = diff.severity();
        if recorded != computed {
            return Err(invalid(
                ctx,
                format!("recorded severity '{recorded}' but entries give '{computed}'"),
            ));
        }
        Ok(diff)
    }
}

fn step_drift_json(s: &StepDrift) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("id".to_owned(), JsonValue::String(s.id.clone()));
    m.insert(
        "kind".to_owned(),
        JsonValue::String(s.kind.as_str().to_owned()),
    );
    let (before, after) = match s.kind {
        StepDriftKind::StatusChanged { before, after } => (
            JsonValue::String(before.as_str().to_owned()),
            JsonValue::String(after.as_str().to_owned()),
        ),
        StepDriftKind::DurationRegressed {
            before_ms,
            after_ms,
        } => (u64_json(before_ms), u64_json(after_ms)),
        StepDriftKind::Added | StepDriftKind::Removed | StepDriftKind::CacheKeyChanged => {
            (JsonValue::Null, JsonValue::Null)
        }
    };
    m.insert("before".to_owned(), before);
    m.insert("after".to_owned(), after);
    m.insert(
        "severity".to_owned(),
        JsonValue::String(s.severity.as_str().to_owned()),
    );
    JsonValue::Object(m)
}

fn step_drift_from_json(value: &JsonValue, ctx: &str) -> Result<StepDrift, WorkflowDiffError> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(ctx, "must be an object"))?;
    reject_unknown(obj, STEP_DRIFT_FIELDS, ctx)?;
    let before = field(obj, "before", ctx)?;
    let after = field(obj, "after", ctx)?;
    let both_null = || -> Result<(), WorkflowDiffError> {
        if matches!((before, after), (JsonValue::Null, JsonValue::Null)) {
            Ok(())
        } else {
            Err(invalid(ctx, "before and after must be null for this kind"))
        }
    };
    let kind = match req_str(obj, "kind", ctx)? {
        "added" => {
            both_null()?;
            StepDriftKind::Added
        }
        "removed" => {
            both_null()?;
            StepDriftKind::Removed
        }
        "cache_key_changed" => {
            both_null()?;
            StepDriftKind::CacheKeyChanged
        }
        "status_changed" => {
            let name = |v: &JsonValue, side: &str| {
                v.as_str()
                    .ok_or_else(|| invalid(ctx, format!("field '{side}' must be a status")))
                    .and_then(|s| parse_status(s, ctx))
            };
            StepDriftKind::StatusChanged {
                before: name(before, "before")?,
                after: name(after, "after")?,
            }
        }
        "duration_regressed" => StepDriftKind::DurationRegressed {
            before_ms: json_u64(before, &format!("{ctx} before"))?,
            after_ms: json_u64(after, &format!("{ctx} after"))?,
        },
        other => return Err(invalid(ctx, format!("unknown drift kind {other:?}"))),
    };
    Ok(StepDrift {
        id: req_str(obj, "id", ctx)?.to_owned(),
        kind,
        severity: parse_severity(req_str(obj, "severity", ctx)?, ctx)?,
    })
}

fn artifact_drift_json(a: &ArtifactDrift) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("step_id".to_owned(), JsonValue::String(a.step_id.clone()));
    m.insert("path".to_owned(), JsonValue::String(a.path.clone()));
    m.insert("before".to_owned(), opt_str(a.before.as_ref()));
    m.insert("after".to_owned(), opt_str(a.after.as_ref()));
    m.insert(
        "severity".to_owned(),
        JsonValue::String(a.severity.as_str().to_owned()),
    );
    JsonValue::Object(m)
}

fn artifact_drift_from_json(
    value: &JsonValue,
    ctx: &str,
) -> Result<ArtifactDrift, WorkflowDiffError> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(ctx, "must be an object"))?;
    reject_unknown(obj, ARTIFACT_DRIFT_FIELDS, ctx)?;
    Ok(ArtifactDrift {
        step_id: req_str(obj, "step_id", ctx)?.to_owned(),
        path: req_str(obj, "path", ctx)?.to_owned(),
        before: opt_str_field(obj, "before", ctx)?,
        after: opt_str_field(obj, "after", ctx)?,
        severity: parse_severity(req_str(obj, "severity", ctx)?, ctx)?,
    })
}

fn metric_drift_json(m: &MetricDrift) -> JsonValue {
    let mut o = BTreeMap::new();
    o.insert("name".to_owned(), JsonValue::String(m.name.clone()));
    o.insert(
        "before".to_owned(),
        m.before.map_or(JsonValue::Null, JsonValue::Float),
    );
    o.insert(
        "after".to_owned(),
        m.after.map_or(JsonValue::Null, JsonValue::Float),
    );
    o.insert(
        "severity".to_owned(),
        JsonValue::String(m.severity.as_str().to_owned()),
    );
    JsonValue::Object(o)
}

fn metric_drift_from_json(value: &JsonValue, ctx: &str) -> Result<MetricDrift, WorkflowDiffError> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(ctx, "must be an object"))?;
    reject_unknown(obj, METRIC_DRIFT_FIELDS, ctx)?;
    let opt = |name: &str| -> Result<Option<f64>, WorkflowDiffError> {
        match field(obj, name, ctx)? {
            JsonValue::Null => Ok(None),
            v => json_f64(v, &format!("{ctx} {name}")).map(Some),
        }
    };
    Ok(MetricDrift {
        name: req_str(obj, "name", ctx)?.to_owned(),
        before: opt("before")?,
        after: opt("after")?,
        severity: parse_severity(req_str(obj, "severity", ctx)?, ctx)?,
    })
}

// ---------------------------------------------------------------------------------------------
// Diff engine
// ---------------------------------------------------------------------------------------------

/// Compares two saved runs. Steps and artifacts are matched by id and path; durations are only
/// considered when [`DiffOptions::duration`] is set. Artifacts of added or removed steps are not
/// listed separately: the step drift already covers them.
pub fn diff_workflow_runs(
    before: &RunSnapshot,
    after: &RunSnapshot,
    options: &DiffOptions,
) -> Result<WorkflowDiff, WorkflowDiffError> {
    if before.schema != after.schema {
        return Err(WorkflowDiffError::SchemaMismatch {
            before: before.schema.clone(),
            after: after.schema.clone(),
        });
    }
    before.validate()?;
    after.validate()?;
    options.validate()?;

    let b: BTreeMap<&str, &StepSnapshot> =
        before.steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let a: BTreeMap<&str, &StepSnapshot> = after.steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let ids: BTreeSet<&str> = b.keys().chain(a.keys()).copied().collect();

    let mut steps = Vec::new();
    let mut artifacts = Vec::new();
    for id in ids {
        let mut push = |kind: StepDriftKind| {
            steps.push(StepDrift {
                id: id.to_owned(),
                kind,
                severity: kind.severity(),
            });
        };
        let (old, new) = match (b.get(id), a.get(id)) {
            (Some(old), Some(new)) => (*old, *new),
            (None, Some(_)) => {
                push(StepDriftKind::Added);
                continue;
            }
            (Some(_), None) => {
                push(StepDriftKind::Removed);
                continue;
            }
            (None, None) => continue,
        };
        if old.status != new.status {
            push(StepDriftKind::StatusChanged {
                before: old.status,
                after: new.status,
            });
        }
        if old.cache_key != new.cache_key {
            push(StepDriftKind::CacheKeyChanged);
        }
        if let Some(policy) = &options.duration
            && duration_regressed(policy, old.duration_ms, new.duration_ms)
        {
            push(StepDriftKind::DurationRegressed {
                before_ms: old.duration_ms,
                after_ms: new.duration_ms,
            });
        }

        let same_inputs = old.cache_key.is_some() && old.cache_key == new.cache_key;
        let paths: BTreeSet<&String> = old.artifacts.keys().chain(new.artifacts.keys()).collect();
        for path in paths {
            let was = old.artifacts.get(path);
            let now = new.artifacts.get(path);
            let severity = match (was, now) {
                (Some(x), Some(y)) if x == y => continue,
                (None, None) => continue,
                (None, Some(_)) => DiffSeverity::Info,
                (Some(_), None) => DiffSeverity::Regression,
                (Some(_), Some(_)) if same_inputs => DiffSeverity::Regression,
                (Some(_), Some(_)) => DiffSeverity::Warning,
            };
            artifacts.push(ArtifactDrift {
                step_id: id.to_owned(),
                path: path.clone(),
                before: was.cloned(),
                after: now.cloned(),
                severity,
            });
        }
    }

    let names: BTreeSet<&String> = before.metrics.keys().chain(after.metrics.keys()).collect();
    let mut metrics = Vec::new();
    for name in names {
        let was = before.metrics.get(name).copied();
        let now = after.metrics.get(name).copied();
        let severity = match (was, now) {
            (None, None) => continue,
            (None, Some(_)) => DiffSeverity::Info,
            (Some(_), None) => DiffSeverity::Regression,
            (Some(x), Some(y)) => {
                let policy = options.policy_for(name);
                if policy.within(x, y) {
                    continue;
                }
                metric_severity(policy.direction, x, y)
            }
        };
        metrics.push(MetricDrift {
            name: name.clone(),
            before: was,
            after: now,
            severity,
        });
    }

    let diff = WorkflowDiff {
        before_run_id: before.run_id.clone(),
        after_run_id: after.run_id.clone(),
        workflow_name_changed: before.workflow_name != after.workflow_name,
        manifest_changed: before.manifest_sha256 != after.manifest_sha256,
        steps,
        artifacts,
        metrics,
    };
    debug_assert!(diff.validate().is_ok());
    Ok(diff)
}

fn duration_regressed(policy: &DurationPolicy, before_ms: u64, after_ms: u64) -> bool {
    if after_ms <= before_ms || after_ms - before_ms < policy.min_delta_ms {
        return false;
    }
    // Exact for durations below 2^53 ms (~285k years); the ratio is a threshold, not a total.
    after_ms as f64 > before_ms as f64 * (1.0 + policy.max_slowdown_ratio)
}

fn metric_severity(direction: MetricDirection, before: f64, after: f64) -> DiffSeverity {
    match (direction, after.partial_cmp(&before)) {
        (MetricDirection::Neutral, _) => DiffSeverity::Warning,
        (MetricDirection::LowerIsBetter, Some(Ordering::Greater))
        | (MetricDirection::HigherIsBetter, Some(Ordering::Less)) => DiffSeverity::Regression,
        _ => DiffSeverity::Info,
    }
}

// ---------------------------------------------------------------------------------------------
// Replay verification
// ---------------------------------------------------------------------------------------------

/// Outcome of [`verify_replay_equivalence`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayCheck {
    pub original_run_id: String,
    pub replay_run_id: String,
    /// `true` when `mismatches` is empty.
    pub equivalent: bool,
    /// Human-readable reasons, in diff order.
    pub mismatches: Vec<String>,
    /// Full graded diff from the original to the replay.
    pub diff: WorkflowDiff,
}

impl ReplayCheck {
    /// Checks the run ids, the embedded diff and that `equivalent` and `mismatches` agree with it.
    pub fn validate(&self) -> Result<(), WorkflowDiffError> {
        validate_run_id(&self.original_run_id, "original_run_id")?;
        validate_run_id(&self.replay_run_id, "replay_run_id")?;
        if self.original_run_id == self.replay_run_id {
            return Err(invalid("replay_run_id", "must differ from original_run_id"));
        }
        self.diff.validate()?;
        if self.diff.before_run_id != self.original_run_id
            || self.diff.after_run_id != self.replay_run_id
        {
            return Err(invalid("diff", "run ids do not match the replay check"));
        }
        let expected = replay_mismatches(&self.diff);
        if self.mismatches != expected {
            return Err(invalid("mismatches", "do not match the embedded diff"));
        }
        if self.equivalent != self.mismatches.is_empty() {
            return Err(invalid(
                "equivalent",
                "must be true exactly when there are no mismatches",
            ));
        }
        Ok(())
    }

    /// Serializes the check to canonical JSON (`forge.workflow-diff.v1`, kind `replay_check`).
    pub fn to_json(&self) -> Result<String, WorkflowDiffError> {
        self.validate()?;
        let mut root = BTreeMap::new();
        root.insert(
            "schema".to_owned(),
            JsonValue::String(WORKFLOW_DIFF_SCHEMA.to_owned()),
        );
        root.insert(
            "kind".to_owned(),
            JsonValue::String("replay_check".to_owned()),
        );
        root.insert(
            "original_run_id".to_owned(),
            JsonValue::String(self.original_run_id.clone()),
        );
        root.insert(
            "replay_run_id".to_owned(),
            JsonValue::String(self.replay_run_id.clone()),
        );
        root.insert("equivalent".to_owned(), JsonValue::Bool(self.equivalent));
        root.insert(
            "mismatches".to_owned(),
            JsonValue::Array(
                self.mismatches
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
        root.insert("diff".to_owned(), self.diff.to_value());
        let text = canonical(&JsonValue::Object(root))?;
        check_size(text.len(), MAX_DIFF_BYTES)?;
        Ok(text)
    }

    /// Parses and fully validates a replay check, including its embedded diff.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowDiffError> {
        let value = parse_strict(input, MAX_DIFF_BYTES)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("document", "must be a JSON object"))?;
        check_diff_schema(obj, "document", "replay_check")?;
        reject_unknown(obj, REPLAY_FIELDS, "document")?;
        let mismatches_arr = req_arr(obj, "mismatches", "document")?;
        let mut mismatches = Vec::with_capacity(mismatches_arr.len());
        for v in mismatches_arr {
            let s = v
                .as_str()
                .ok_or_else(|| invalid("mismatches", "must hold strings"))?;
            if s.len() > MAX_REASON_BYTES {
                return Err(invalid("mismatches", "entry is too long"));
            }
            mismatches.push(s.to_owned());
        }
        let check = Self {
            original_run_id: req_str(obj, "original_run_id", "document")?.to_owned(),
            replay_run_id: req_str(obj, "replay_run_id", "document")?.to_owned(),
            equivalent: req_bool(obj, "equivalent", "document")?,
            mismatches,
            diff: WorkflowDiff::from_value(field(obj, "diff", "document")?, "diff")?,
        };
        check.validate()?;
        Ok(check)
    }
}

/// Checks that `replay` reproduced `original`: same workflow and manifest, the same steps with
/// the same cache keys and outcomes (`succeeded` and `cached` are interchangeable), identical
/// artifact digests and every metric within the tolerance of `options`. Durations are ignored.
///
/// Fails closed when the snapshots or options are invalid or both runs carry the same run id.
pub fn verify_replay_equivalence(
    original: &RunSnapshot,
    replay: &RunSnapshot,
    options: &DiffOptions,
) -> Result<ReplayCheck, WorkflowDiffError> {
    if original.schema != replay.schema {
        return Err(WorkflowDiffError::SchemaMismatch {
            before: original.schema.clone(),
            after: replay.schema.clone(),
        });
    }
    original.validate()?;
    replay.validate()?;
    if original.run_id == replay.run_id {
        return Err(invalid("replay_run_id", "must differ from original_run_id"));
    }
    let options = DiffOptions {
        duration: None,
        ..options.clone()
    };
    let diff = diff_workflow_runs(original, replay, &options)?;
    let mismatches = replay_mismatches(&diff);
    Ok(ReplayCheck {
        original_run_id: original.run_id.clone(),
        replay_run_id: replay.run_id.clone(),
        equivalent: mismatches.is_empty(),
        mismatches,
        diff,
    })
}

fn replay_mismatches(diff: &WorkflowDiff) -> Vec<String> {
    let mut out = Vec::new();
    if diff.workflow_name_changed {
        out.push("workflow name differs".to_owned());
    }
    if diff.manifest_changed {
        out.push("manifest_sha256 differs".to_owned());
    }
    for s in &diff.steps {
        let reason = match s.kind {
            StepDriftKind::Added => "only in replay".to_owned(),
            StepDriftKind::Removed => "missing from replay".to_owned(),
            StepDriftKind::StatusChanged { before, after } => {
                if before.is_complete() && after.is_complete() {
                    continue;
                }
                format!("status {before} -> {after}")
            }
            StepDriftKind::CacheKeyChanged => "cache key differs".to_owned(),
            StepDriftKind::DurationRegressed { .. } => continue,
        };
        out.push(format!("step '{}': {reason}", s.id));
    }
    for a in &diff.artifacts {
        let reason = match (&a.before, &a.after) {
            (None, _) => "only in replay",
            (_, None) => "missing from replay",
            _ => "digest differs",
        };
        out.push(format!(
            "artifact '{}' of step '{}': {reason}",
            a.path, a.step_id
        ));
    }
    for m in &diff.metrics {
        let reason = match (m.before, m.after) {
            (Some(b), Some(a)) => format!("{b} -> {a} exceeds tolerance"),
            (None, _) => "only in replay".to_owned(),
            (_, None) => "missing from replay".to_owned(),
        };
        out.push(format!("metric '{}': {reason}", m.name));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------------------------

fn validate_run_id(id: &str, ctx: &str) -> Result<(), WorkflowDiffError> {
    if id.is_empty() {
        return Err(invalid(ctx, "run id must not be empty"));
    }
    if id.len() > MAX_RUN_ID_BYTES {
        return Err(invalid(
            ctx,
            format!("run id exceeds {MAX_RUN_ID_BYTES} bytes"),
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'+'))
    {
        return Err(invalid(
            ctx,
            format!("run id {id:?} may only hold ASCII letters, digits and - _ . : +"),
        ));
    }
    Ok(())
}

fn validate_text(text: &str, ctx: &str) -> Result<(), WorkflowDiffError> {
    if text.trim().is_empty() {
        return Err(invalid(ctx, "must not be empty"));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(invalid(ctx, format!("exceeds {MAX_TEXT_BYTES} bytes")));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(ctx, "contains control characters"));
    }
    Ok(())
}

fn validate_metric_name(name: &str, ctx: &str) -> Result<(), WorkflowDiffError> {
    let ok = !name.is_empty()
        && name.len() <= MAX_METRIC_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'));
    if ok {
        Ok(())
    } else {
        Err(invalid(ctx, format!("invalid metric name {name:?}")))
    }
}

fn is_safe_id(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_artifact_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("is empty");
    }
    if path.len() > MAX_ARTIFACT_PATH_BYTES {
        return Err("is too long");
    }
    if path.chars().any(char::is_control) || path.contains('\\') {
        return Err("contains control characters or backslashes");
    }
    if path.starts_with('/') || path.contains(':') {
        return Err("must be relative");
    }
    if path
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err("has an empty, '.' or '..' segment");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------------------------

fn check_size(bytes: usize, limit: usize) -> Result<(), WorkflowDiffError> {
    if bytes > limit {
        return Err(WorkflowDiffError::TooLarge { bytes, limit });
    }
    Ok(())
}

fn parse_strict(input: &str, limit: usize) -> Result<JsonValue, WorkflowDiffError> {
    check_size(input.len(), limit)?;
    parse_json_with_options(input, JsonOptions::strict(limit, MAX_JSON_DEPTH))
        .map_err(|e| WorkflowDiffError::Parse(e.0))
}

fn canonical(value: &JsonValue) -> Result<String, WorkflowDiffError> {
    to_json_canonical(value).map_err(|e| WorkflowDiffError::Parse(e.0))
}

fn body_digest(body: &BTreeMap<String, JsonValue>) -> Result<String, WorkflowDiffError> {
    let text = canonical(&JsonValue::Object(body.clone()))?;
    Ok(sha256_hex(text.as_bytes()))
}

fn check_diff_schema(
    obj: &BTreeMap<String, JsonValue>,
    ctx: &str,
    kind: &str,
) -> Result<(), WorkflowDiffError> {
    let schema = req_str(obj, "schema", ctx)?;
    if schema != WORKFLOW_DIFF_SCHEMA {
        return Err(WorkflowDiffError::WrongSchema {
            found: schema.to_owned(),
            expected: WORKFLOW_DIFF_SCHEMA.to_owned(),
        });
    }
    let found = req_str(obj, "kind", ctx)?;
    if found != kind {
        return Err(invalid(
            ctx,
            format!("kind must be '{kind}', found {found:?}"),
        ));
    }
    Ok(())
}

fn opt_str(value: Option<&String>) -> JsonValue {
    value.map_or(JsonValue::Null, |s| JsonValue::String(s.clone()))
}

fn u64_json(n: u64) -> JsonValue {
    JsonValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn parse_status(name: &str, ctx: &str) -> Result<StepStatus, WorkflowDiffError> {
    StepStatus::from_name(name).ok_or_else(|| invalid(ctx, format!("unknown status {name:?}")))
}

fn parse_severity(name: &str, ctx: &str) -> Result<DiffSeverity, WorkflowDiffError> {
    DiffSeverity::from_name(name).ok_or_else(|| invalid(ctx, format!("unknown severity {name:?}")))
}

fn json_f64(value: &JsonValue, ctx: &str) -> Result<f64, WorkflowDiffError> {
    match value {
        JsonValue::Float(v) if v.is_finite() => Ok(*v),
        JsonValue::Float(_) => Err(non_finite(ctx)),
        // Integers are accepted only where f64 represents them exactly.
        JsonValue::Int(i) if i.unsigned_abs() <= 1 << 53 => Ok(*i as f64),
        JsonValue::Int(_) => Err(invalid(ctx, "integer is not exactly representable")),
        _ => Err(invalid(ctx, "must be a number")),
    }
}

fn json_u64(value: &JsonValue, ctx: &str) -> Result<u64, WorkflowDiffError> {
    match value {
        JsonValue::Int(i) => u64::try_from(*i).map_err(|_| invalid(ctx, "must not be negative")),
        _ => Err(invalid(ctx, "must be an integer")),
    }
}

fn reject_unknown(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), WorkflowDiffError> {
    if let Some(field) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(context, format!("unknown field '{field}'")));
    }
    if let Some(field) = allowed.iter().find(|f| !obj.contains_key(**f)) {
        return Err(invalid(context, format!("missing field '{field}'")));
    }
    Ok(())
}

fn field<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a JsonValue, WorkflowDiffError> {
    obj.get(name)
        .ok_or_else(|| invalid(context, format!("missing field '{name}'")))
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a str, WorkflowDiffError> {
    field(obj, name, context)?
        .as_str()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be a string")))
}

fn req_bool(
    obj: &BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<bool, WorkflowDiffError> {
    field(obj, name, context)?
        .as_bool()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be a boolean")))
}

fn req_arr<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a [JsonValue], WorkflowDiffError> {
    field(obj, name, context)?
        .as_array()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be an array")))
}

fn req_obj<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, WorkflowDiffError> {
    field(obj, name, context)?
        .as_object()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be an object")))
}

fn req_u64(
    obj: &BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<u64, WorkflowDiffError> {
    json_u64(
        field(obj, name, context)?,
        &format!("{context} field '{name}'"),
    )
}

fn opt_str_field(
    obj: &BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<Option<String>, WorkflowDiffError> {
    match field(obj, name, context)? {
        JsonValue::Null => Ok(None),
        JsonValue::String(s) => Ok(Some(s.clone())),
        _ => Err(invalid(
            context,
            format!("field '{name}' must be a string or null"),
        )),
    }
}
