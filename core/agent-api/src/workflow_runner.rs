//! Workflow step cache, resumable run journal and run-diff engine (`forge.workflow-run.v1`).
//!
//! [`WorkflowRunner::execute_with`] runs a validated [`WorkflowManifest`] in its deterministic
//! [`WorkflowManifest::execution_order`]. Every step gets a SHA-256 cache key over the manifest
//! schema, the step definition (id, studio, verb, args, dependencies, produced URIs) and the cache
//! keys and output digests of its upstream steps. When a previous [`WorkflowRunJournal`] holds a
//! `Succeeded` or `Cached` record with the same key, the step is not executed again and is
//! recorded as [`StepStatus::Cached`]. A change to any step therefore re-runs that step and, through
//! the chained keys, every step downstream of it.
//!
//! When a step fails, its transitive dependents are recorded as [`StepStatus::Skipped`]. Under
//! [`FailurePolicy::ContinueIndependent`] unrelated steps still run; under
//! [`FailurePolicy::StopOnFirstFailure`] they stay [`StepStatus::Pending`].
//!
//! Journals serialize to canonical JSON with a `journal_sha256` integrity digest over the rest of
//! the document. Parsing is fail-closed: size limit, duplicate keys, unknown fields, wrong schema,
//! digest mismatch, malformed digests, unsafe artifact paths, oversized summaries and inconsistent
//! step states are all refused. The digest detects accidental or naive edits; it is not a
//! signature and does not authenticate the journal's author.
//!
//! [`diff_workflow_runs`] compares two journals step by step.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Instant;

use foundation::json::{
    JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options, to_json_canonical,
};
use foundation::sha256::{Sha256Hasher, sha256_hex};

use crate::workflow_manifest::{
    MAX_WORKFLOW_STEPS, StudioKind, WorkflowError, WorkflowManifest, WorkflowStep,
};

/// Schema tag every run journal carries.
pub const WORKFLOW_RUN_SCHEMA: &str = "forge.workflow-run.v1";

/// Maximum serialized journal size in bytes (2 MiB).
pub const MAX_RUN_JOURNAL_BYTES: usize = 2 * 1024 * 1024;

/// Maximum step summary size in bytes. Longer executor summaries are truncated.
pub const MAX_STEP_SUMMARY_BYTES: usize = 4096;

/// Maximum number of artifacts one step may record.
pub const MAX_STEP_ARTIFACTS: usize = 32;

/// Maximum artifact path length in bytes.
pub const MAX_ARTIFACT_PATH_BYTES: usize = 256;

/// Largest duration that fits the journal's signed 64-bit JSON integers.
pub const MAX_DURATION_MS: u64 = i64::MAX as u64;

const MAX_STEP_ID_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 1024;
const CACHE_KEY_DOMAIN: &[u8] = b"forge.workflow-run.v1/step-cache-key";
const OUTPUT_DIGEST_DOMAIN: &[u8] = b"forge.workflow-run.v1/step-output";

const JOURNAL_FIELDS: &[&str] = &[
    "schema",
    "workflow_name",
    "manifest_sha256",
    "steps",
    "journal_sha256",
];
const STEP_FIELDS: &[&str] = &[
    "id",
    "studio",
    "verb",
    "depends_on",
    "cache_key",
    "status",
    "summary",
    "artifacts",
    "duration_ms",
];

/// Status of one step in a run journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StepStatus {
    /// Not executed (the run stopped before reaching it).
    Pending,
    /// Reused from a previous journal without executing.
    Cached,
    /// Executed and succeeded.
    Succeeded,
    /// Executed and failed (or produced invalid output).
    Failed,
    /// Not executed because an upstream step did not complete.
    Skipped,
}

impl StepStatus {
    /// Every status, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::Cached,
        Self::Succeeded,
        Self::Failed,
        Self::Skipped,
    ];

    /// Stable snake_case wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Cached => "cached",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    /// Parses a wire name exactly.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }

    /// `true` for `Succeeded` and `Cached`: the step's outputs are available downstream.
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Succeeded | Self::Cached)
    }
}

impl fmt::Display for StepStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What to do with steps that do not depend on a failed step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FailurePolicy {
    /// Keep running steps that do not depend on the failure.
    #[default]
    ContinueIndependent,
    /// Execute nothing after the first failure; unrelated steps stay `Pending`.
    StopOnFirstFailure,
}

/// Why a run or journal was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowRunError {
    /// The manifest failed validation.
    Manifest(WorkflowError),
    /// The journal text exceeds [`MAX_RUN_JOURNAL_BYTES`].
    TooLarge { bytes: usize, limit: usize },
    /// JSON syntax error, duplicate key or depth limit.
    Parse(String),
    /// `schema` is not [`WORKFLOW_RUN_SCHEMA`].
    WrongSchema(String),
    /// A field is unknown, missing, mistyped or out of range.
    Invalid { context: String, reason: String },
    /// `journal_sha256` does not match the document.
    Tampered { expected: String, found: String },
}

impl fmt::Display for WorkflowRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(e) => write!(f, "invalid workflow manifest: {e}"),
            Self::TooLarge { bytes, limit } => {
                write!(f, "workflow run journal is {bytes} bytes; limit is {limit}")
            }
            Self::Parse(m) => write!(f, "workflow run journal JSON error: {m}"),
            Self::WrongSchema(s) => write!(
                f,
                "unsupported workflow run schema '{s}'; expected '{WORKFLOW_RUN_SCHEMA}'"
            ),
            Self::Invalid { context, reason } => {
                write!(f, "invalid workflow run journal {context}: {reason}")
            }
            Self::Tampered { expected, found } => write!(
                f,
                "workflow run journal digest mismatch: recorded {found}, computed {expected}"
            ),
        }
    }
}

impl std::error::Error for WorkflowRunError {}

impl From<WorkflowError> for WorkflowRunError {
    fn from(e: WorkflowError) -> Self {
        Self::Manifest(e)
    }
}

fn invalid(context: impl Into<String>, reason: impl Into<String>) -> WorkflowRunError {
    WorkflowRunError::Invalid {
        context: context.into(),
        reason: reason.into(),
    }
}

/// What a step executor reports for a successful step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepExecutionOutput {
    /// Short human-readable result. Truncated to [`MAX_STEP_SUMMARY_BYTES`]; control characters
    /// other than newline and tab are replaced with U+FFFD.
    pub summary: String,
    /// Relative artifact path to lowercase hex SHA-256 digest.
    pub artifacts: BTreeMap<String, String>,
    /// Duration reported by the executor; `None` uses the runner's wall-clock measurement.
    pub duration_ms: Option<u64>,
}

impl StepExecutionOutput {
    /// An output with a summary and no artifacts.
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            ..Self::default()
        }
    }

    /// Records an artifact, hashing `bytes` with SHA-256.
    #[must_use]
    pub fn with_artifact_bytes(mut self, path: impl Into<String>, bytes: &[u8]) -> Self {
        self.artifacts.insert(path.into(), sha256_hex(bytes));
        self
    }

    /// Records an artifact with a precomputed lowercase hex SHA-256 digest.
    #[must_use]
    pub fn with_artifact_digest(
        mut self,
        path: impl Into<String>,
        sha256: impl Into<String>,
    ) -> Self {
        self.artifacts.insert(path.into(), sha256.into());
        self
    }

    /// Sets a fixed duration instead of the measured one.
    #[must_use]
    pub fn with_duration_ms(mut self, duration_ms: u64) -> Self {
        self.duration_ms = Some(duration_ms);
        self
    }
}

/// One step's record in a run journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRunRecord {
    pub id: String,
    pub studio: StudioKind,
    pub verb: String,
    /// Upstream step ids, as declared in the manifest.
    pub depends_on: Vec<String>,
    /// Lowercase hex cache key; `None` when an upstream step did not complete.
    pub cache_key: Option<String>,
    pub status: StepStatus,
    /// Executor summary, failure reason or skip reason.
    pub summary: String,
    /// Relative artifact path to lowercase hex SHA-256 digest.
    pub artifacts: BTreeMap<String, String>,
    pub duration_ms: u64,
}

impl StepRunRecord {
    /// Digest over this step's artifacts (paths and digests), fed into downstream cache keys.
    pub fn output_digest(&self) -> String {
        output_digest(&self.artifacts)
    }
}

/// A `forge.workflow-run.v1` run journal. Records appear in execution order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunJournal {
    pub schema: String,
    pub workflow_name: String,
    /// SHA-256 of [`WorkflowManifest::to_json`] for the manifest that was run.
    pub manifest_sha256: String,
    pub steps: Vec<StepRunRecord>,
}

/// Overall outcome of a journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Every step is `Succeeded` or `Cached`.
    Succeeded,
    /// At least one step failed.
    Failed,
    /// No failure, but some steps did not run.
    Incomplete,
}

/// One upstream input of a step cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamKey<'a> {
    pub step_id: &'a str,
    pub cache_key: &'a str,
    pub output_digest: &'a str,
}

fn hash_field(hasher: &mut Sha256Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_list(hasher: &mut Sha256Hasher, items: &[String]) {
    hasher.update(&(items.len() as u64).to_le_bytes());
    for item in items {
        hash_field(hasher, item.as_bytes());
    }
}

/// Computes a step's deterministic cache key.
///
/// The key is SHA-256 over length-prefixed fields: a domain tag, the manifest schema, the step's
/// id, studio, verb, args, dependency ids and produced URIs, and for each upstream step (sorted
/// by id) its id, cache key and output digest. Upstream order in `upstream` does not matter.
pub fn step_cache_key(
    manifest_schema: &str,
    step: &WorkflowStep,
    upstream: &[UpstreamKey<'_>],
) -> String {
    let mut hasher = Sha256Hasher::new();
    hash_field(&mut hasher, CACHE_KEY_DOMAIN);
    hash_field(&mut hasher, manifest_schema.as_bytes());
    hash_field(&mut hasher, step.id.as_bytes());
    hash_field(&mut hasher, step.studio.as_str().as_bytes());
    hash_field(&mut hasher, step.verb.as_bytes());
    hash_list(&mut hasher, &step.args);
    hash_list(&mut hasher, &step.depends_on);
    hash_list(&mut hasher, &step.produces);
    let mut sorted: Vec<&UpstreamKey<'_>> = upstream.iter().collect();
    sorted.sort_by(|a, b| a.step_id.cmp(b.step_id));
    hasher.update(&(sorted.len() as u64).to_le_bytes());
    for up in sorted {
        hash_field(&mut hasher, up.step_id.as_bytes());
        hash_field(&mut hasher, up.cache_key.as_bytes());
        hash_field(&mut hasher, up.output_digest.as_bytes());
    }
    hasher.finalize_hex()
}

fn output_digest(artifacts: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256Hasher::new();
    hash_field(&mut hasher, OUTPUT_DIGEST_DOMAIN);
    hasher.update(&(artifacts.len() as u64).to_le_bytes());
    for (path, digest) in artifacts {
        hash_field(&mut hasher, path.as_bytes());
        hash_field(&mut hasher, digest.as_bytes());
    }
    hasher.finalize_hex()
}

/// Runs workflow manifests with step caching and failure handling.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkflowRunner {
    policy: FailurePolicy,
}

impl WorkflowRunner {
    /// A runner with [`FailurePolicy::ContinueIndependent`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the failure policy.
    #[must_use]
    pub fn with_failure_policy(mut self, policy: FailurePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The configured failure policy.
    pub fn failure_policy(&self) -> FailurePolicy {
        self.policy
    }

    /// Executes `manifest`, reusing completed steps from `previous` whose cache keys match.
    ///
    /// The manifest and `previous` are validated first. `executor` is called once per step that
    /// is neither cached nor blocked, in [`WorkflowManifest::execution_order`]. An `Err` from the
    /// executor, or an output with an unsafe artifact path or malformed digest, fails the step.
    pub fn execute_with<F>(
        &self,
        manifest: &WorkflowManifest,
        previous: Option<&WorkflowRunJournal>,
        mut executor: F,
    ) -> Result<WorkflowRunJournal, WorkflowRunError>
    where
        F: FnMut(&WorkflowStep) -> Result<StepExecutionOutput, String>,
    {
        manifest.validate()?;
        validate_manifest_journal_fields(manifest)?;
        if let Some(prev) = previous {
            prev.validate()?;
        }
        let order = manifest.execution_order()?;
        let prev_by_id: BTreeMap<&str, &StepRunRecord> = previous
            .map(|p| p.steps.iter().map(|r| (r.id.as_str(), r)).collect())
            .unwrap_or_default();

        let mut records: Vec<StepRunRecord> = Vec::with_capacity(order.len());
        let mut index: BTreeMap<String, usize> = BTreeMap::new();
        let mut stopped = false;

        for step in order {
            let deps: Vec<&StepRunRecord> = step
                .depends_on
                .iter()
                .filter_map(|d| index.get(d).map(|&i| &records[i]))
                .collect();
            let blocked: Vec<&str> = deps
                .iter()
                .filter(|r| !r.status.is_complete())
                .map(|r| r.id.as_str())
                .collect();

            let cache_key = if blocked.is_empty() {
                let digests: Vec<String> = deps.iter().map(|r| r.output_digest()).collect();
                let upstream: Vec<UpstreamKey<'_>> = deps
                    .iter()
                    .zip(&digests)
                    .filter_map(|(r, d)| {
                        r.cache_key.as_deref().map(|k| UpstreamKey {
                            step_id: &r.id,
                            cache_key: k,
                            output_digest: d,
                        })
                    })
                    .collect();
                Some(step_cache_key(&manifest.schema, step, &upstream))
            } else {
                None
            };

            let mut record = StepRunRecord {
                id: step.id.clone(),
                studio: step.studio,
                verb: step.verb.clone(),
                depends_on: step.depends_on.clone(),
                cache_key: cache_key.clone(),
                status: StepStatus::Pending,
                summary: String::new(),
                artifacts: BTreeMap::new(),
                duration_ms: 0,
            };

            if !blocked.is_empty() {
                let mut sorted = blocked;
                sorted.sort_unstable();
                record.status = StepStatus::Skipped;
                record.summary = sanitize_summary(&format!(
                    "upstream step(s) did not complete: {}",
                    sorted.join(", ")
                ));
            } else if stopped {
                record.summary = "not run: workflow stopped after a failure".to_owned();
            } else {
                let cached = cache_key.as_deref().and_then(|key| {
                    prev_by_id
                        .get(step.id.as_str())
                        .filter(|p| p.status.is_complete() && p.cache_key.as_deref() == Some(key))
                });
                if let Some(prev) = cached {
                    record.status = StepStatus::Cached;
                    record.summary = prev.summary.clone();
                    record.artifacts = prev.artifacts.clone();
                } else {
                    let started = Instant::now();
                    let result = executor(step);
                    let measured =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(MAX_DURATION_MS);
                    match result.and_then(|out| checked_output(out, measured)) {
                        Ok((summary, artifacts, duration_ms)) => {
                            record.status = StepStatus::Succeeded;
                            record.summary = summary;
                            record.artifacts = artifacts;
                            record.duration_ms = duration_ms;
                        }
                        Err(reason) => {
                            record.status = StepStatus::Failed;
                            record.summary = sanitize_summary(&reason);
                            record.duration_ms = measured.min(MAX_DURATION_MS);
                            if self.policy == FailurePolicy::StopOnFirstFailure {
                                stopped = true;
                            }
                        }
                    }
                }
            }

            index.insert(record.id.clone(), records.len());
            records.push(record);
        }

        let journal = WorkflowRunJournal {
            schema: WORKFLOW_RUN_SCHEMA.to_owned(),
            workflow_name: manifest.name.clone(),
            manifest_sha256: sha256_hex(manifest.to_json().as_bytes()),
            steps: records,
        };
        journal.validate()?;
        Ok(journal)
    }
}

/// Enforces, before any step runs, the journal invariants that derive from the manifest alone:
/// the workflow name and every step's id and verb must be storable in a valid journal.
fn validate_manifest_journal_fields(manifest: &WorkflowManifest) -> Result<(), WorkflowRunError> {
    validate_workflow_name(&manifest.name)?;
    if manifest.steps.is_empty() {
        return Err(invalid("steps", "must not be empty"));
    }
    if manifest.steps.len() > MAX_WORKFLOW_STEPS {
        return Err(invalid(
            "steps",
            format!(
                "{} steps exceed the limit of {MAX_WORKFLOW_STEPS}",
                manifest.steps.len()
            ),
        ));
    }
    for step in &manifest.steps {
        let ctx = format!("step '{}'", step.id);
        if !validate_step_id(&step.id) {
            return Err(invalid(&ctx, format!("invalid step id {:?}", step.id)));
        }
        if !validate_verb(&step.verb) {
            return Err(invalid(
                &ctx,
                format!("verb must be a safe identifier of at most {MAX_TEXT_BYTES} bytes"),
            ));
        }
    }
    Ok(())
}

fn validate_workflow_name(name: &str) -> Result<(), WorkflowRunError> {
    if name.trim().is_empty() || name.len() > MAX_TEXT_BYTES || name.chars().any(char::is_control) {
        return Err(invalid(
            "workflow_name",
            format!("must be 1-{MAX_TEXT_BYTES} bytes without control characters"),
        ));
    }
    Ok(())
}

type CheckedOutput = (String, BTreeMap<String, String>, u64);

fn checked_output(out: StepExecutionOutput, measured_ms: u64) -> Result<CheckedOutput, String> {
    if out.artifacts.len() > MAX_STEP_ARTIFACTS {
        return Err(format!(
            "invalid executor output: {} artifacts exceed the limit of {MAX_STEP_ARTIFACTS}",
            out.artifacts.len()
        ));
    }
    for (path, digest) in &out.artifacts {
        validate_artifact_path(path)
            .map_err(|r| format!("invalid executor output: artifact path {path:?} {r}"))?;
        if !is_sha256_hex(digest) {
            return Err(format!(
                "invalid executor output: artifact {path:?} digest is not 64 lowercase hex characters"
            ));
        }
    }
    let duration = out.duration_ms.unwrap_or(measured_ms).min(MAX_DURATION_MS);
    Ok((sanitize_summary(&out.summary), out.artifacts, duration))
}

/// Replaces disallowed control characters and truncates at a char boundary.
fn sanitize_summary(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_STEP_SUMMARY_BYTES));
    for c in text.chars() {
        let c = if is_allowed_summary_char(c) {
            c
        } else {
            '\u{FFFD}'
        };
        if out.len() + c.len_utf8() > MAX_STEP_SUMMARY_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

fn is_allowed_summary_char(c: char) -> bool {
    !c.is_control() || c == '\n' || c == '\t'
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Accepts only relative `/`-separated paths with no empty, `.` or `..` components.
fn validate_artifact_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("must not be empty");
    }
    if path.len() > MAX_ARTIFACT_PATH_BYTES {
        return Err("is too long");
    }
    if path.chars().any(char::is_control) {
        return Err("must not contain control characters");
    }
    if path.contains('\\') {
        return Err("must use '/' separators");
    }
    if path.contains(':') {
        return Err("must not contain ':' (drive letters, URIs or streams)");
    }
    if path.starts_with('/') {
        return Err("must be relative");
    }
    for component in path.split('/') {
        match component {
            "" => return Err("must not contain empty components"),
            "." | ".." => return Err("must not contain '.' or '..' components"),
            c if c.trim() != c => return Err("components must not start or end with whitespace"),
            _ => {}
        }
    }
    Ok(())
}

fn validate_step_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_STEP_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn validate_verb(verb: &str) -> bool {
    let mut bytes = verb.bytes();
    verb.len() <= MAX_TEXT_BYTES
        && matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

impl WorkflowRunJournal {
    /// Checks every invariant that [`Self::from_json_str`] enforces except the digest.
    pub fn validate(&self) -> Result<(), WorkflowRunError> {
        if self.schema != WORKFLOW_RUN_SCHEMA {
            return Err(WorkflowRunError::WrongSchema(self.schema.clone()));
        }
        validate_workflow_name(&self.workflow_name)?;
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

        let mut seen: BTreeMap<&str, &StepRunRecord> = BTreeMap::new();
        for (i, rec) in self.steps.iter().enumerate() {
            let ctx = format!("steps[{i}]");
            if !validate_step_id(&rec.id) {
                return Err(invalid(&ctx, format!("invalid step id {:?}", rec.id)));
            }
            if seen.contains_key(rec.id.as_str()) {
                return Err(invalid(&ctx, format!("duplicate step id '{}'", rec.id)));
            }
            if !validate_verb(&rec.verb) {
                return Err(invalid(&ctx, format!("unsafe verb {:?}", rec.verb)));
            }

            let mut dep_ids = BTreeSet::new();
            let mut all_deps_complete = true;
            for dep in &rec.depends_on {
                if !dep_ids.insert(dep.as_str()) {
                    return Err(invalid(&ctx, format!("duplicate dependency '{dep}'")));
                }
                let Some(dep_rec) = seen.get(dep.as_str()) else {
                    return Err(invalid(
                        &ctx,
                        format!("dependency '{dep}' is not an earlier step"),
                    ));
                };
                if !dep_rec.status.is_complete() {
                    all_deps_complete = false;
                }
            }

            match &rec.cache_key {
                Some(key) if !is_sha256_hex(key) => {
                    return Err(invalid(
                        &ctx,
                        "cache_key must be 64 lowercase hex characters",
                    ));
                }
                Some(_) if !all_deps_complete => {
                    return Err(invalid(
                        &ctx,
                        "cache_key must be null when an upstream step did not complete",
                    ));
                }
                None if all_deps_complete => {
                    return Err(invalid(
                        &ctx,
                        "cache_key is required when every upstream step completed",
                    ));
                }
                _ => {}
            }

            match rec.status {
                StepStatus::Skipped if all_deps_complete => {
                    return Err(invalid(
                        &ctx,
                        "skipped step has no incomplete upstream step",
                    ));
                }
                StepStatus::Pending
                | StepStatus::Cached
                | StepStatus::Succeeded
                | StepStatus::Failed
                    if !all_deps_complete =>
                {
                    return Err(invalid(
                        &ctx,
                        format!("{} step has an incomplete upstream step", rec.status),
                    ));
                }
                _ => {}
            }

            if rec.summary.len() > MAX_STEP_SUMMARY_BYTES {
                return Err(invalid(
                    &ctx,
                    format!("summary exceeds {MAX_STEP_SUMMARY_BYTES} bytes"),
                ));
            }
            if !rec.summary.chars().all(is_allowed_summary_char) {
                return Err(invalid(&ctx, "summary contains control characters"));
            }

            if !rec.status.is_complete() && !rec.artifacts.is_empty() {
                return Err(invalid(
                    &ctx,
                    format!("{} step must not record artifacts", rec.status),
                ));
            }
            if rec.artifacts.len() > MAX_STEP_ARTIFACTS {
                return Err(invalid(
                    &ctx,
                    format!("more than {MAX_STEP_ARTIFACTS} artifacts"),
                ));
            }
            for (path, digest) in &rec.artifacts {
                validate_artifact_path(path)
                    .map_err(|r| invalid(&ctx, format!("artifact path {path:?} {r}")))?;
                if !is_sha256_hex(digest) {
                    return Err(invalid(
                        &ctx,
                        format!("artifact {path:?} digest must be 64 lowercase hex characters"),
                    ));
                }
            }

            if rec.duration_ms > MAX_DURATION_MS {
                return Err(invalid(&ctx, "duration_ms is out of range"));
            }
            if matches!(rec.status, StepStatus::Pending | StepStatus::Skipped)
                && rec.duration_ms != 0
            {
                return Err(invalid(
                    &ctx,
                    format!("{} step must have duration_ms 0", rec.status),
                ));
            }

            seen.insert(rec.id.as_str(), rec);
        }
        Ok(())
    }

    /// Looks up a step record by id.
    pub fn step(&self, id: &str) -> Option<&StepRunRecord> {
        self.steps.iter().find(|r| r.id == id)
    }

    /// Number of steps with the given status.
    pub fn count(&self, status: StepStatus) -> usize {
        self.steps.iter().filter(|r| r.status == status).count()
    }

    /// Overall outcome.
    pub fn outcome(&self) -> RunOutcome {
        if self.steps.iter().any(|r| r.status == StepStatus::Failed) {
            RunOutcome::Failed
        } else if self.steps.iter().all(|r| r.status.is_complete()) {
            RunOutcome::Succeeded
        } else {
            RunOutcome::Incomplete
        }
    }

    fn body_json(&self) -> BTreeMap<String, JsonValue> {
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        root.insert(
            "workflow_name".to_owned(),
            JsonValue::String(self.workflow_name.clone()),
        );
        root.insert(
            "manifest_sha256".to_owned(),
            JsonValue::String(self.manifest_sha256.clone()),
        );
        let steps = self.steps.iter().map(step_to_json).collect();
        root.insert("steps".to_owned(), JsonValue::Array(steps));
        root
    }

    /// Serializes the journal to canonical JSON with a `journal_sha256` integrity digest.
    pub fn to_json(&self) -> Result<String, WorkflowRunError> {
        self.validate()?;
        let mut root = self.body_json();
        let digest = body_digest(&root)?;
        root.insert("journal_sha256".to_owned(), JsonValue::String(digest));
        let text = canonical(&JsonValue::Object(root))?;
        if text.len() > MAX_RUN_JOURNAL_BYTES {
            return Err(WorkflowRunError::TooLarge {
                bytes: text.len(),
                limit: MAX_RUN_JOURNAL_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses and fully validates a journal, including its integrity digest.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowRunError> {
        if input.len() > MAX_RUN_JOURNAL_BYTES {
            return Err(WorkflowRunError::TooLarge {
                bytes: input.len(),
                limit: MAX_RUN_JOURNAL_BYTES,
            });
        }
        let value = parse_json_with_options(
            input,
            JsonOptions::strict(MAX_RUN_JOURNAL_BYTES, MAX_JSON_DEPTH),
        )
        .map_err(|e| WorkflowRunError::Parse(e.0))?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("document", "must be a JSON object"))?;
        reject_unknown(obj, JOURNAL_FIELDS, "document")?;

        let schema = req_str(obj, "schema", "document")?;
        if schema != WORKFLOW_RUN_SCHEMA {
            return Err(WorkflowRunError::WrongSchema(schema.to_owned()));
        }
        let found = req_str(obj, "journal_sha256", "document")?;
        if !is_sha256_hex(found) {
            return Err(invalid(
                "journal_sha256",
                "must be 64 lowercase hex characters",
            ));
        }

        let steps_arr = obj
            .get("steps")
            .ok_or_else(|| invalid("document", "missing field 'steps'"))?
            .as_array()
            .ok_or_else(|| invalid("document", "field 'steps' must be an array"))?;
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
            .map(|(i, v)| step_from_json(v, i))
            .collect::<Result<Vec<_>, _>>()?;

        let journal = Self {
            schema: schema.to_owned(),
            workflow_name: req_str(obj, "workflow_name", "document")?.to_owned(),
            manifest_sha256: req_str(obj, "manifest_sha256", "document")?.to_owned(),
            steps,
        };

        let mut body = obj.clone();
        body.remove("journal_sha256");
        let expected = body_digest(&body)?;
        if expected != found {
            return Err(WorkflowRunError::Tampered {
                expected,
                found: found.to_owned(),
            });
        }
        journal.validate()?;
        Ok(journal)
    }
}

fn canonical(value: &JsonValue) -> Result<String, WorkflowRunError> {
    to_json_canonical(value).map_err(|e| WorkflowRunError::Parse(e.0))
}

fn body_digest(body: &BTreeMap<String, JsonValue>) -> Result<String, WorkflowRunError> {
    let text = canonical(&JsonValue::Object(body.clone()))?;
    Ok(sha256_hex(text.as_bytes()))
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn opt_str(value: Option<&String>) -> JsonValue {
    value.map_or(JsonValue::Null, |s| JsonValue::String(s.clone()))
}

fn step_to_json(rec: &StepRunRecord) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("id".to_owned(), JsonValue::String(rec.id.clone()));
    m.insert(
        "studio".to_owned(),
        JsonValue::String(rec.studio.as_str().to_owned()),
    );
    m.insert("verb".to_owned(), JsonValue::String(rec.verb.clone()));
    m.insert("depends_on".to_owned(), str_array(&rec.depends_on));
    m.insert("cache_key".to_owned(), opt_str(rec.cache_key.as_ref()));
    m.insert(
        "status".to_owned(),
        JsonValue::String(rec.status.as_str().to_owned()),
    );
    m.insert("summary".to_owned(), JsonValue::String(rec.summary.clone()));
    let artifacts = rec
        .artifacts
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
        .collect();
    m.insert("artifacts".to_owned(), JsonValue::Object(artifacts));
    let duration = i64::try_from(rec.duration_ms).unwrap_or(i64::MAX);
    m.insert("duration_ms".to_owned(), JsonValue::Int(duration));
    JsonValue::Object(m)
}

fn reject_unknown(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), WorkflowRunError> {
    if let Some(field) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(context, format!("unknown field '{field}'")));
    }
    for field in allowed {
        if !obj.contains_key(*field) {
            return Err(invalid(context, format!("missing field '{field}'")));
        }
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    field: &str,
    context: &str,
) -> Result<&'a str, WorkflowRunError> {
    obj.get(field)
        .ok_or_else(|| invalid(context, format!("missing field '{field}'")))?
        .as_str()
        .ok_or_else(|| invalid(context, format!("field '{field}' must be a string")))
}

fn step_from_json(value: &JsonValue, idx: usize) -> Result<StepRunRecord, WorkflowRunError> {
    let ctx = format!("steps[{idx}]");
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(&ctx, "must be an object"))?;
    reject_unknown(obj, STEP_FIELDS, &ctx)?;

    let studio_name = req_str(obj, "studio", &ctx)?;
    let studio = StudioKind::from_name(studio_name)
        .ok_or_else(|| invalid(&ctx, format!("unknown studio {studio_name:?}")))?;
    let status_name = req_str(obj, "status", &ctx)?;
    let status = StepStatus::from_name(status_name)
        .ok_or_else(|| invalid(&ctx, format!("unknown status {status_name:?}")))?;

    let deps_arr = obj
        .get("depends_on")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| invalid(&ctx, "field 'depends_on' must be an array"))?;
    if deps_arr.len() > MAX_WORKFLOW_STEPS {
        return Err(invalid(&ctx, "too many dependencies"));
    }
    let depends_on = deps_arr
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid(&ctx, "field 'depends_on' must hold strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let cache_key = match obj.get("cache_key") {
        Some(JsonValue::Null) => None,
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => return Err(invalid(&ctx, "field 'cache_key' must be a string or null")),
    };

    let art_obj = obj
        .get("artifacts")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| invalid(&ctx, "field 'artifacts' must be an object"))?;
    if art_obj.len() > MAX_STEP_ARTIFACTS {
        return Err(invalid(
            &ctx,
            format!("more than {MAX_STEP_ARTIFACTS} artifacts"),
        ));
    }
    let mut artifacts = BTreeMap::new();
    for (path, digest) in art_obj {
        let digest = digest
            .as_str()
            .ok_or_else(|| invalid(&ctx, format!("artifact {path:?} digest must be a string")))?;
        artifacts.insert(path.clone(), digest.to_owned());
    }

    let duration_ms = match obj.get("duration_ms") {
        Some(JsonValue::Int(i)) => u64::try_from(*i)
            .map_err(|_| invalid(&ctx, "field 'duration_ms' must not be negative"))?,
        _ => return Err(invalid(&ctx, "field 'duration_ms' must be an integer")),
    };

    Ok(StepRunRecord {
        id: req_str(obj, "id", &ctx)?.to_owned(),
        studio,
        verb: req_str(obj, "verb", &ctx)?.to_owned(),
        depends_on,
        cache_key,
        status,
        summary: req_str(obj, "summary", &ctx)?.to_owned(),
        artifacts,
        duration_ms,
    })
}

/// A step's status before and after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusTransition {
    pub before: StepStatus,
    pub after: StepStatus,
}

/// How one artifact changed between runs. `None` means absent on that side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDiff {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Differences for a step present in both runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDiff {
    pub id: String,
    /// Set when the status changed.
    pub status: Option<StatusTransition>,
    pub cache_key_changed: bool,
    /// Studio, verb or dependencies changed.
    pub definition_changed: bool,
    pub summary_changed: bool,
    /// Sorted by path.
    pub artifacts: Vec<ArtifactDiff>,
}

/// Step-level comparison of two run journals. Durations are ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunDiff {
    pub manifest_changed: bool,
    /// Ids only in `after`, sorted.
    pub added_steps: Vec<String>,
    /// Ids only in `before`, sorted.
    pub removed_steps: Vec<String>,
    /// Steps in both runs that differ, sorted by id.
    pub changed_steps: Vec<StepDiff>,
    pub cache_hits_before: usize,
    pub cache_hits_after: usize,
}

impl WorkflowRunDiff {
    /// `cache_hits_after - cache_hits_before`.
    pub fn cache_hit_delta(&self) -> i64 {
        let after = i64::try_from(self.cache_hits_after).unwrap_or(i64::MAX);
        let before = i64::try_from(self.cache_hits_before).unwrap_or(i64::MAX);
        after.saturating_sub(before)
    }

    /// `true` when nothing but durations or cache-hit counts differ.
    pub fn is_empty(&self) -> bool {
        !self.manifest_changed
            && self.added_steps.is_empty()
            && self.removed_steps.is_empty()
            && self.changed_steps.is_empty()
    }

    /// Deterministic canonical JSON (`forge.workflow-run.v1` diff).
    pub fn to_json(&self) -> String {
        let mut root = BTreeMap::new();
        root.insert(
            "schema".to_owned(),
            JsonValue::String(WORKFLOW_RUN_SCHEMA.to_owned()),
        );
        root.insert("kind".to_owned(), JsonValue::String("diff".to_owned()));
        root.insert(
            "manifest_changed".to_owned(),
            JsonValue::Bool(self.manifest_changed),
        );
        root.insert("added_steps".to_owned(), str_array(&self.added_steps));
        root.insert("removed_steps".to_owned(), str_array(&self.removed_steps));
        let mut hits = BTreeMap::new();
        hits.insert("before".to_owned(), usize_json(self.cache_hits_before));
        hits.insert("after".to_owned(), usize_json(self.cache_hits_after));
        hits.insert("delta".to_owned(), JsonValue::Int(self.cache_hit_delta()));
        root.insert("cache_hits".to_owned(), JsonValue::Object(hits));
        let changed = self.changed_steps.iter().map(step_diff_json).collect();
        root.insert("changed_steps".to_owned(), JsonValue::Array(changed));
        // The tree holds only strings, booleans, integers, arrays and objects, which always
        // serialize; floats are the only failure case of the canonical writer.
        to_json_canonical(&JsonValue::Object(root))
            .expect("workflow run diff JSON holds no floats and always serializes")
    }
}

fn usize_json(n: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn step_diff_json(d: &StepDiff) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("id".to_owned(), JsonValue::String(d.id.clone()));
    let status = match d.status {
        None => JsonValue::Null,
        Some(t) => {
            let mut s = BTreeMap::new();
            s.insert(
                "before".to_owned(),
                JsonValue::String(t.before.as_str().to_owned()),
            );
            s.insert(
                "after".to_owned(),
                JsonValue::String(t.after.as_str().to_owned()),
            );
            JsonValue::Object(s)
        }
    };
    m.insert("status".to_owned(), status);
    m.insert(
        "cache_key_changed".to_owned(),
        JsonValue::Bool(d.cache_key_changed),
    );
    m.insert(
        "definition_changed".to_owned(),
        JsonValue::Bool(d.definition_changed),
    );
    m.insert(
        "summary_changed".to_owned(),
        JsonValue::Bool(d.summary_changed),
    );
    let arts = d
        .artifacts
        .iter()
        .map(|a| {
            let mut o = BTreeMap::new();
            o.insert("path".to_owned(), JsonValue::String(a.path.clone()));
            o.insert("before".to_owned(), opt_str(a.before.as_ref()));
            o.insert("after".to_owned(), opt_str(a.after.as_ref()));
            JsonValue::Object(o)
        })
        .collect();
    m.insert("artifacts".to_owned(), JsonValue::Array(arts));
    JsonValue::Object(m)
}

/// Compares two run journals step by step (matched by id).
pub fn diff_workflow_runs(
    before: &WorkflowRunJournal,
    after: &WorkflowRunJournal,
) -> WorkflowRunDiff {
    let b: BTreeMap<&str, &StepRunRecord> =
        before.steps.iter().map(|r| (r.id.as_str(), r)).collect();
    let a: BTreeMap<&str, &StepRunRecord> =
        after.steps.iter().map(|r| (r.id.as_str(), r)).collect();

    let added_steps = a
        .keys()
        .filter(|id| !b.contains_key(*id))
        .map(|id| (*id).to_owned())
        .collect();
    let removed_steps = b
        .keys()
        .filter(|id| !a.contains_key(*id))
        .map(|id| (*id).to_owned())
        .collect();

    let mut changed_steps = Vec::new();
    for (id, old) in &b {
        let Some(new) = a.get(id) else { continue };
        let paths: BTreeSet<&String> = old.artifacts.keys().chain(new.artifacts.keys()).collect();
        let artifacts: Vec<ArtifactDiff> = paths
            .into_iter()
            .filter_map(|p| {
                let before = old.artifacts.get(p);
                let after = new.artifacts.get(p);
                (before != after).then(|| ArtifactDiff {
                    path: p.clone(),
                    before: before.cloned(),
                    after: after.cloned(),
                })
            })
            .collect();
        let diff = StepDiff {
            id: (*id).to_owned(),
            status: (old.status != new.status).then_some(StatusTransition {
                before: old.status,
                after: new.status,
            }),
            cache_key_changed: old.cache_key != new.cache_key,
            definition_changed: old.studio != new.studio
                || old.verb != new.verb
                || old.depends_on != new.depends_on,
            summary_changed: old.summary != new.summary,
            artifacts,
        };
        if diff.status.is_some()
            || diff.cache_key_changed
            || diff.definition_changed
            || diff.summary_changed
            || !diff.artifacts.is_empty()
        {
            changed_steps.push(diff);
        }
    }

    WorkflowRunDiff {
        manifest_changed: before.manifest_sha256 != after.manifest_sha256,
        added_steps,
        removed_steps,
        changed_steps,
        cache_hits_before: before.count(StepStatus::Cached),
        cache_hits_after: after.count(StepStatus::Cached),
    }
}
