//! Batch scheduler, parameter-matrix expander and artifact verification policy
//! (`forge.workflow-schedule.v1`).
//!
//! A [`WorkflowSchedule`] wraps a template [`WorkflowManifest`] with:
//!
//! * a parameter matrix (`axis -> values`) whose Cartesian product is expanded into
//!   [`MatrixCase`]s. The product is computed with saturating arithmetic and refused before any
//!   expansion when it exceeds [`MAX_MATRIX_CASES`] or when `cases x steps` exceeds
//!   [`MAX_PLANNED_STEPS`], so a small document cannot request a combinatorial explosion;
//! * a wave width limit (`max_parallel_per_wave`);
//! * per-step [`ArtifactPolicy`]s listing the relative artifact paths a step must produce, their
//!   byte bounds and optional SHA-256 digests.
//!
//! Step arguments, `produces` URIs and artifact paths may contain `${axis}` placeholders.
//! [`WorkflowSchedule::plan`] substitutes every case's values, re-validates the resolved steps,
//! and batches all case steps into [`ScheduledWave`]s: a step enters a wave only once every
//! dependency ran in an earlier wave, and each wave holds at most `max_parallel_per_wave` steps.
//! Ready steps are taken in `(case index, step id)` order, so the plan does not depend on how
//! steps or axes are listed. Planned step IDs are `<case id>.<step id>` with case IDs
//! `case-NNNN`.
//!
//! Matrix values are restricted to `[A-Za-z0-9_.+=,-]`, must not start with `-` or `.`, and must
//! not contain `..`; shell metacharacters (`;`, `|`, `&`, `$`, quotes), whitespace, control
//! characters and path separators are therefore refused before substitution. Stray `$`,
//! unterminated `${`, and placeholders naming no axis are refused too, as are axes no template
//! field references.
//!
//! [`verify_step_artifacts`] is fail-closed: the artifact root must be a real directory, every
//! path component is checked with [`fs::symlink_metadata`] (no symlinks anywhere below the root),
//! the opened file must be the inspected regular file, its size must be within bounds, and its
//! SHA-256 (via `asset_db`) must match when a digest is given. The first violation is returned as
//! an error.
//!
//! [`WorkflowSchedule`] and [`SchedulePlan`] serialize to canonical JSON (sorted keys, compact)
//! and parse fail-closed: size limit, duplicate keys, unknown or missing fields, wrong schema and
//! every structural invariant are checked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use foundation::json::{
    JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options, to_json_canonical,
};

use crate::workflow_manifest::{
    MAX_WORKFLOW_STEPS, StudioKind, WorkflowError, WorkflowManifest, WorkflowStep,
};

/// Schema tag every workflow schedule carries.
pub const WORKFLOW_SCHEDULE_SCHEMA: &str = "forge.workflow-schedule.v1";

/// Schema tag every schedule plan carries.
pub const SCHEDULE_PLAN_SCHEMA: &str = "forge.workflow-schedule-plan.v1";

/// Maximum serialized schedule size in bytes (512 KiB).
pub const MAX_SCHEDULE_BYTES: usize = 512 * 1024;

/// Maximum serialized plan size in bytes (8 MiB).
pub const MAX_PLAN_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of matrix axes.
pub const MAX_MATRIX_AXES: usize = 8;

/// Maximum number of values on one matrix axis.
pub const MAX_AXIS_VALUES: usize = 64;

/// Maximum number of expanded matrix cases (the Cartesian product of all axes).
pub const MAX_MATRIX_CASES: usize = 256;

/// Maximum number of planned steps (`cases x template steps`).
pub const MAX_PLANNED_STEPS: usize = 4096;

/// Largest allowed `max_parallel_per_wave`.
pub const MAX_PARALLEL_PER_WAVE: usize = 64;

/// Maximum number of artifacts one policy may require.
pub const MAX_POLICY_ARTIFACTS: usize = 32;

/// Largest allowed artifact `max_bytes` (1 TiB).
pub const MAX_ARTIFACT_BYTES: u64 = 1 << 40;

/// Maximum artifact path length in bytes (after substitution).
pub const MAX_ARTIFACT_PATH_BYTES: usize = 256;

/// Maximum matrix value length in bytes.
pub const MAX_PARAM_VALUE_BYTES: usize = 64;

/// Maximum matrix axis name length in bytes.
pub const MAX_AXIS_NAME_BYTES: usize = 32;

const MAX_STEP_ID_BYTES: usize = 128;
const MAX_PLANNED_ID_BYTES: usize = 160;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_FIELD_BYTES: usize = 1024;

const SCHEDULE_FIELDS: &[&str] = &[
    "schema",
    "name",
    "base",
    "matrix",
    "max_parallel_per_wave",
    "artifact_policies",
];
const POLICY_FIELDS: &[&str] = &["artifacts"];
const REQUIREMENT_FIELDS: &[&str] = &["path", "min_bytes", "max_bytes", "sha256"];
const PLAN_FIELDS: &[&str] = &[
    "schema",
    "schedule_name",
    "schedule_sha256",
    "max_parallel_per_wave",
    "cases",
    "waves",
];
const CASE_FIELDS: &[&str] = &["id", "index", "params"];
const WAVE_FIELDS: &[&str] = &["index", "steps"];
const PLANNED_STEP_FIELDS: &[&str] = &[
    "id",
    "case_id",
    "step_id",
    "studio",
    "verb",
    "args",
    "depends_on",
    "produces",
    "artifacts",
];

/// Why an artifact failed verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactFailure {
    /// The artifact (or a parent directory) does not exist.
    Missing,
    /// The artifact or one of its parent components is a symlink.
    Symlink,
    /// The artifact is not a regular file, or a parent component is not a directory.
    NotRegularFile,
    /// The resolved artifact lies outside the artifact root.
    OutsideRoot,
    /// The artifact size is outside `[min, max]`.
    SizeOutOfBounds { bytes: u64, min: u64, max: u64 },
    /// The artifact SHA-256 does not match the policy.
    DigestMismatch { expected: String, found: String },
    /// The file changed between inspection and opening.
    Changed,
    /// Filesystem access failed.
    Io(String),
}

impl fmt::Display for ArtifactFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("artifact is missing"),
            Self::Symlink => f.write_str("symlinks are not allowed"),
            Self::NotRegularFile => f.write_str("path is not a regular file below directories"),
            Self::OutsideRoot => f.write_str("path resolves outside the artifact root"),
            Self::SizeOutOfBounds { bytes, min, max } => {
                write!(f, "size {bytes} bytes is outside [{min}, {max}]")
            }
            Self::DigestMismatch { expected, found } => {
                write!(f, "SHA-256 mismatch: expected {expected}, found {found}")
            }
            Self::Changed => f.write_str("file changed while it was being verified"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
        }
    }
}

/// Why a schedule, plan or artifact verification was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowScheduleError {
    /// The template manifest (or a resolved case manifest) failed validation.
    Manifest(WorkflowError),
    /// Input text exceeds the size limit.
    TooLarge { bytes: usize, limit: usize },
    /// JSON syntax error, duplicate key or depth limit.
    Parse(String),
    /// `schema` is not the expected tag.
    WrongSchema {
        expected: &'static str,
        found: String,
    },
    /// A field is unknown, missing, mistyped or out of range.
    Invalid { context: String, reason: String },
    /// The matrix axes or values are malformed.
    InvalidMatrix(String),
    /// A matrix value is unsafe to substitute.
    UnsafeParameter {
        axis: String,
        value: String,
        reason: String,
    },
    /// The Cartesian product exceeds [`MAX_MATRIX_CASES`] (saturating count).
    MatrixTooLarge { cases: u64, limit: usize },
    /// `cases x steps` exceeds [`MAX_PLANNED_STEPS`] (saturating count).
    PlanTooLarge { steps: u64, limit: usize },
    /// A template field contains a malformed or unknown placeholder.
    UnresolvedPlaceholder { context: String, detail: String },
    /// An artifact policy is malformed.
    InvalidPolicy { context: String, reason: String },
    /// The planned DAG has a cycle; lists the steps that could not be scheduled.
    Cycle(Vec<String>),
    /// Two planned steps produce the same URI.
    DuplicateProduces {
        uri: String,
        first: String,
        second: String,
    },
    /// An artifact failed verification.
    Artifact {
        path: String,
        failure: ArtifactFailure,
    },
}

impl fmt::Display for WorkflowScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(e) => write!(f, "invalid workflow schedule manifest: {e}"),
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "workflow schedule input is {bytes} bytes; limit is {limit}"
                )
            }
            Self::Parse(m) => write!(f, "workflow schedule JSON error: {m}"),
            Self::WrongSchema { expected, found } => {
                write!(f, "unsupported schema '{found}'; expected '{expected}'")
            }
            Self::Invalid { context, reason } => {
                write!(f, "invalid workflow schedule {context}: {reason}")
            }
            Self::InvalidMatrix(m) => write!(f, "invalid parameter matrix: {m}"),
            Self::UnsafeParameter {
                axis,
                value,
                reason,
            } => write!(
                f,
                "matrix axis '{axis}' value {value:?} is unsafe: {reason}"
            ),
            Self::MatrixTooLarge { cases, limit } => {
                write!(
                    f,
                    "parameter matrix expands to {cases} cases; limit is {limit}"
                )
            }
            Self::PlanTooLarge { steps, limit } => {
                write!(
                    f,
                    "schedule plan would hold {steps} steps; limit is {limit}"
                )
            }
            Self::UnresolvedPlaceholder { context, detail } => {
                write!(f, "unresolved placeholder in {context}: {detail}")
            }
            Self::InvalidPolicy { context, reason } => {
                write!(f, "invalid artifact policy {context}: {reason}")
            }
            Self::Cycle(steps) => {
                write!(f, "schedule dependency cycle among: {}", steps.join(", "))
            }
            Self::DuplicateProduces { uri, first, second } => write!(
                f,
                "URI '{uri}' is produced by both planned step '{first}' and '{second}'"
            ),
            Self::Artifact { path, failure } => {
                write!(f, "artifact '{path}' failed verification: {failure}")
            }
        }
    }
}

impl std::error::Error for WorkflowScheduleError {}

impl From<WorkflowError> for WorkflowScheduleError {
    fn from(e: WorkflowError) -> Self {
        match e {
            WorkflowError::Cycle(steps) => Self::Cycle(steps),
            other => Self::Manifest(other),
        }
    }
}

fn invalid(context: impl Into<String>, reason: impl Into<String>) -> WorkflowScheduleError {
    WorkflowScheduleError::Invalid {
        context: context.into(),
        reason: reason.into(),
    }
}

fn invalid_policy(context: impl Into<String>, reason: impl Into<String>) -> WorkflowScheduleError {
    WorkflowScheduleError::InvalidPolicy {
        context: context.into(),
        reason: reason.into(),
    }
}

/// One artifact a step must produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRequirement {
    /// Relative `/`-separated path below the artifact root. May hold `${axis}` placeholders in a
    /// schedule template; must be fully resolved for verification.
    pub path: String,
    /// Minimum size in bytes (inclusive).
    pub min_bytes: u64,
    /// Maximum size in bytes (inclusive), at most [`MAX_ARTIFACT_BYTES`].
    pub max_bytes: u64,
    /// Expected lowercase hex SHA-256, if pinned.
    pub sha256: Option<String>,
}

impl ArtifactRequirement {
    /// Requirement with size bounds and no digest.
    pub fn new(path: impl Into<String>, min_bytes: u64, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            min_bytes,
            max_bytes,
            sha256: None,
        }
    }

    /// Pins the expected SHA-256 digest.
    #[must_use]
    pub fn with_sha256(mut self, digest: impl Into<String>) -> Self {
        self.sha256 = Some(digest.into());
        self
    }
}

/// Artifacts one step must produce.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtifactPolicy {
    pub artifacts: Vec<ArtifactRequirement>,
}

impl ArtifactPolicy {
    /// Policy requiring the given artifacts.
    pub fn new(artifacts: Vec<ArtifactRequirement>) -> Self {
        Self { artifacts }
    }

    /// Validates a fully resolved policy (no placeholders).
    pub fn validate(&self) -> Result<(), WorkflowScheduleError> {
        self.validate_with(&BTreeSet::new(), "policy")
    }

    /// Validates paths, bounds and digests. Placeholders must name an axis in `axes`.
    fn validate_with(&self, axes: &BTreeSet<&str>, ctx: &str) -> Result<(), WorkflowScheduleError> {
        if self.artifacts.len() > MAX_POLICY_ARTIFACTS {
            return Err(invalid_policy(
                ctx,
                format!(
                    "{} artifacts exceed the limit of {MAX_POLICY_ARTIFACTS}",
                    self.artifacts.len()
                ),
            ));
        }
        let mut seen = BTreeSet::new();
        for (i, req) in self.artifacts.iter().enumerate() {
            let actx = format!("{ctx} artifacts[{i}]");
            let refs = placeholders(&req.path, &actx)?;
            check_refs(&refs, axes, &actx)?;
            // Placeholder values are restricted to path-safe characters, so validating the
            // template text catches every structural problem a resolved path could have.
            validate_artifact_path(&req.path).map_err(|r| invalid_policy(&actx, r))?;
            if !seen.insert(req.path.as_str()) {
                return Err(invalid_policy(
                    &actx,
                    format!("duplicate artifact path '{}'", req.path),
                ));
            }
            if req.max_bytes > MAX_ARTIFACT_BYTES {
                return Err(invalid_policy(
                    &actx,
                    format!("max_bytes exceeds the limit of {MAX_ARTIFACT_BYTES}"),
                ));
            }
            if req.min_bytes > req.max_bytes {
                return Err(invalid_policy(&actx, "min_bytes exceeds max_bytes"));
            }
            if let Some(d) = &req.sha256
                && !is_sha256_hex(d)
            {
                return Err(invalid_policy(
                    &actx,
                    "sha256 must be 64 lowercase hex characters",
                ));
            }
        }
        Ok(())
    }

    fn resolve(
        &self,
        params: &BTreeMap<String, String>,
        ctx: &str,
    ) -> Result<Self, WorkflowScheduleError> {
        let artifacts = self
            .artifacts
            .iter()
            .enumerate()
            .map(|(i, req)| {
                Ok(ArtifactRequirement {
                    path: substitute(&req.path, params, &format!("{ctx} artifacts[{i}]"))?,
                    ..req.clone()
                })
            })
            .collect::<Result<Vec<_>, WorkflowScheduleError>>()?;
        let resolved = Self { artifacts };
        resolved.validate_with(&BTreeSet::new(), ctx)?;
        Ok(resolved)
    }
}

/// A validated `forge.workflow-schedule.v1` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowSchedule {
    pub schema: String,
    pub name: String,
    /// Template workflow; args, `produces` and policy paths may contain `${axis}` placeholders.
    pub base: WorkflowManifest,
    /// Parameter axes. Values keep their declared order; axes iterate in key order.
    pub matrix: BTreeMap<String, Vec<String>>,
    /// Maximum steps per wave, `1..=MAX_PARALLEL_PER_WAVE`.
    pub max_parallel_per_wave: usize,
    /// Artifact policies keyed by template step id.
    pub artifact_policies: BTreeMap<String, ArtifactPolicy>,
}

/// One expanded matrix case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixCase {
    /// `case-NNNN`.
    pub id: String,
    pub index: usize,
    pub params: BTreeMap<String, String>,
}

/// One resolved step instance in a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledStep {
    /// `<case id>.<step id>`.
    pub id: String,
    pub case_id: String,
    pub step_id: String,
    pub studio: StudioKind,
    pub verb: String,
    pub args: Vec<String>,
    /// Planned IDs of dependencies, sorted.
    pub depends_on: Vec<String>,
    pub produces: Vec<String>,
    /// Resolved artifact policy (empty when the step has none).
    pub artifacts: ArtifactPolicy,
}

/// A batch of steps that may run in parallel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledWave {
    pub index: usize,
    pub steps: Vec<ScheduledStep>,
}

/// Deterministic wave plan for a schedule (`forge.workflow-schedule-plan.v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulePlan {
    pub schema: String,
    pub schedule_name: String,
    /// SHA-256 of the schedule's canonical JSON.
    pub schedule_sha256: String,
    pub max_parallel_per_wave: usize,
    pub cases: Vec<MatrixCase>,
    pub waves: Vec<ScheduledWave>,
}

impl SchedulePlan {
    /// Total planned steps across all waves.
    pub fn step_count(&self) -> usize {
        self.waves.iter().map(|w| w.steps.len()).sum()
    }

    /// Finds a planned step by id.
    pub fn step(&self, id: &str) -> Option<&ScheduledStep> {
        self.waves
            .iter()
            .flat_map(|w| w.steps.iter())
            .find(|s| s.id == id)
    }

    /// Index of the wave holding `id`.
    pub fn wave_of(&self, id: &str) -> Option<usize> {
        self.waves
            .iter()
            .find(|w| w.steps.iter().any(|s| s.id == id))
            .map(|w| w.index)
    }
}

fn case_id(index: usize) -> String {
    format!("case-{index:04}")
}

impl WorkflowSchedule {
    /// Builds and validates a schedule.
    pub fn new(
        name: impl Into<String>,
        base: WorkflowManifest,
        matrix: BTreeMap<String, Vec<String>>,
        max_parallel_per_wave: usize,
        artifact_policies: BTreeMap<String, ArtifactPolicy>,
    ) -> Result<Self, WorkflowScheduleError> {
        let schedule = Self {
            schema: WORKFLOW_SCHEDULE_SCHEMA.to_owned(),
            name: name.into(),
            base,
            matrix,
            max_parallel_per_wave,
            artifact_policies,
        };
        schedule.validate()?;
        Ok(schedule)
    }

    /// Checks every invariant [`Self::from_json`] enforces, including the size caps.
    pub fn validate(&self) -> Result<(), WorkflowScheduleError> {
        if self.schema != WORKFLOW_SCHEDULE_SCHEMA {
            return Err(WorkflowScheduleError::WrongSchema {
                expected: WORKFLOW_SCHEDULE_SCHEMA,
                found: self.schema.clone(),
            });
        }
        validate_text(&self.name).map_err(|r| invalid("name", r))?;
        if self.max_parallel_per_wave == 0 || self.max_parallel_per_wave > MAX_PARALLEL_PER_WAVE {
            return Err(invalid(
                "max_parallel_per_wave",
                format!("must be in 1..={MAX_PARALLEL_PER_WAVE}"),
            ));
        }
        self.base.validate()?;
        validate_matrix(&self.matrix)?;
        let cases = self.case_count()?;
        let steps = (cases as u64).saturating_mul(self.base.steps.len() as u64);
        if steps > MAX_PLANNED_STEPS as u64 {
            return Err(WorkflowScheduleError::PlanTooLarge {
                steps,
                limit: MAX_PLANNED_STEPS,
            });
        }

        let axes: BTreeSet<&str> = self.matrix.keys().map(String::as_str).collect();
        let mut used: BTreeSet<String> = BTreeSet::new();
        for step in &self.base.steps {
            let ctx = format!("step '{}'", step.id);
            if step.verb.len() > MAX_TEXT_BYTES {
                return Err(invalid(&ctx, "verb is too long"));
            }
            if step.args.len() > MAX_FIELD_BYTES || step.produces.len() > MAX_FIELD_BYTES {
                return Err(invalid(&ctx, "too many args or produces entries"));
            }
            for (i, arg) in step.args.iter().enumerate() {
                let ctx = format!("step '{}' args[{i}]", step.id);
                let refs = placeholders(arg, &ctx)?;
                check_refs(&refs, &axes, &ctx)?;
                used.extend(refs);
            }
            for (i, uri) in step.produces.iter().enumerate() {
                let ctx = format!("step '{}' produces[{i}]", step.id);
                let refs = placeholders(uri, &ctx)?;
                check_refs(&refs, &axes, &ctx)?;
                used.extend(refs);
            }
        }
        if self.artifact_policies.len() > MAX_WORKFLOW_STEPS {
            return Err(invalid_policy("artifact_policies", "too many policies"));
        }
        for (step_id, policy) in &self.artifact_policies {
            let ctx = format!("for step '{step_id}'");
            if !self.base.steps.iter().any(|s| s.id == *step_id) {
                return Err(invalid_policy(&ctx, "names no template step"));
            }
            policy.validate_with(&axes, &ctx)?;
            for req in &policy.artifacts {
                used.extend(placeholders(&req.path, &ctx)?);
            }
        }
        if let Some(axis) = axes.iter().find(|a| !used.contains(**a)) {
            return Err(WorkflowScheduleError::InvalidMatrix(format!(
                "axis '{axis}' is never referenced by a ${{{axis}}} placeholder"
            )));
        }
        Ok(())
    }

    /// Number of matrix cases, refused before expansion when above [`MAX_MATRIX_CASES`].
    pub fn case_count(&self) -> Result<usize, WorkflowScheduleError> {
        if self.matrix.len() > MAX_MATRIX_AXES {
            return Err(WorkflowScheduleError::InvalidMatrix(format!(
                "{} axes exceed the limit of {MAX_MATRIX_AXES}",
                self.matrix.len()
            )));
        }
        let cases = self
            .matrix
            .values()
            .fold(1u64, |acc, v| acc.saturating_mul(v.len() as u64));
        if cases > MAX_MATRIX_CASES as u64 {
            return Err(WorkflowScheduleError::MatrixTooLarge {
                cases,
                limit: MAX_MATRIX_CASES,
            });
        }
        // `cases <= MAX_MATRIX_CASES`, so the conversion cannot fail.
        usize::try_from(cases).map_err(|_| WorkflowScheduleError::MatrixTooLarge {
            cases,
            limit: MAX_MATRIX_CASES,
        })
    }

    /// Expands the matrix into cases. The last axis (in key order) varies fastest; values keep
    /// their declared order. An empty matrix yields one case with no parameters.
    pub fn expand_matrix(&self) -> Result<Vec<MatrixCase>, WorkflowScheduleError> {
        validate_matrix(&self.matrix)?;
        let count = self.case_count()?;
        let axes: Vec<(&String, &Vec<String>)> = self.matrix.iter().collect();
        let mut cases = Vec::with_capacity(count);
        for index in 0..count {
            let mut rem = index;
            let mut params = BTreeMap::new();
            for (axis, values) in axes.iter().rev() {
                // validate_matrix guarantees every axis is non-empty.
                let n = values.len();
                params.insert((*axis).clone(), values[rem % n].clone());
                rem /= n;
            }
            cases.push(MatrixCase {
                id: case_id(index),
                index,
                params,
            });
        }
        Ok(cases)
    }

    /// Validates, expands and batches the schedule into deterministic waves.
    pub fn plan(&self) -> Result<SchedulePlan, WorkflowScheduleError> {
        self.plan_sized().map(|(plan, _)| plan)
    }

    /// [`Self::plan`] plus the exact canonical JSON size charged by the plan budget.
    fn plan_sized(&self) -> Result<(SchedulePlan, usize), WorkflowScheduleError> {
        self.validate()?;
        let schedule_sha256 = asset_db::sha256_hex(self.to_json()?.as_bytes());
        let cases = self.expand_matrix()?;

        // Resolve every case into a validated manifest plus resolved policies.
        let mut nodes: BTreeMap<(usize, String), ScheduledStep> = BTreeMap::new();
        let mut producers: BTreeMap<String, String> = BTreeMap::new();
        // Exact running size of the plan's canonical JSON. A plan past MAX_PLAN_BYTES can never
        // be serialized, so refuse as soon as the budget is exceeded instead of after expansion.
        let mut budget = PlanBudget::default();
        budget.charge_root(&self.name, &schedule_sha256, self.max_parallel_per_wave)?;
        for (position, case) in cases.iter().enumerate() {
            budget.charge_case(position, case)?;
        }
        for case in &cases {
            let mut resolved = self.base.clone();
            for step in &mut resolved.steps {
                for (i, arg) in step.args.iter_mut().enumerate() {
                    let ctx = format!("{} step '{}' args[{i}]", case.id, step.id);
                    *arg = substitute(arg, &case.params, &ctx)?;
                    validate_resolved_token(arg, true).map_err(|r| invalid(&ctx, r))?;
                    budget.charge_element(i, arg)?;
                }
                for (i, uri) in step.produces.iter_mut().enumerate() {
                    let ctx = format!("{} step '{}' produces[{i}]", case.id, step.id);
                    *uri = substitute(uri, &case.params, &ctx)?;
                    validate_resolved_token(uri, false).map_err(|r| invalid(&ctx, r))?;
                    budget.charge_element(i, uri)?;
                }
            }
            resolved.validate()?;
            for step in &resolved.steps {
                let artifacts = match self.artifact_policies.get(&step.id) {
                    Some(p) => p.resolve(&case.params, &format!("for {}.{}", case.id, step.id))?,
                    None => ArtifactPolicy::default(),
                };
                let id = format!("{}.{}", case.id, step.id);
                for uri in &step.produces {
                    if let Some(first) = producers.insert(uri.clone(), id.clone()) {
                        return Err(WorkflowScheduleError::DuplicateProduces {
                            uri: uri.clone(),
                            first,
                            second: id,
                        });
                    }
                }
                let mut depends_on: Vec<String> = step
                    .depends_on
                    .iter()
                    .map(|d| format!("{}.{d}", case.id))
                    .collect();
                depends_on.sort();
                budget.charge_step(&id, &case.id, step, &depends_on, &artifacts)?;
                nodes.insert(
                    (case.index, step.id.clone()),
                    ScheduledStep {
                        id,
                        case_id: case.id.clone(),
                        step_id: step.id.clone(),
                        studio: step.studio,
                        verb: step.verb.clone(),
                        args: step.args.clone(),
                        depends_on,
                        produces: step.produces.clone(),
                        artifacts,
                    },
                );
            }
        }

        let waves = batch_waves(nodes, self.max_parallel_per_wave)?;
        for (position, wave) in waves.iter().enumerate() {
            budget.charge_wave(position, wave)?;
        }
        let plan = SchedulePlan {
            schema: SCHEDULE_PLAN_SCHEMA.to_owned(),
            schedule_name: self.name.clone(),
            schedule_sha256,
            max_parallel_per_wave: self.max_parallel_per_wave,
            cases,
            waves,
        };
        plan.validate()?;
        Ok((plan, budget.0))
    }

    fn to_value(&self) -> Result<JsonValue, WorkflowScheduleError> {
        let base = parse_strict(&self.base.to_json(), MAX_SCHEDULE_BYTES)?;
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        root.insert("name".to_owned(), JsonValue::String(self.name.clone()));
        root.insert("base".to_owned(), base);
        let matrix = self
            .matrix
            .iter()
            .map(|(k, v)| (k.clone(), str_array(v)))
            .collect();
        root.insert("matrix".to_owned(), JsonValue::Object(matrix));
        root.insert(
            "max_parallel_per_wave".to_owned(),
            usize_json(self.max_parallel_per_wave),
        );
        let policies = self
            .artifact_policies
            .iter()
            .map(|(k, p)| (k.clone(), policy_to_json(p)))
            .collect();
        root.insert("artifact_policies".to_owned(), JsonValue::Object(policies));
        Ok(JsonValue::Object(root))
    }

    /// Serializes the validated schedule to canonical JSON.
    pub fn to_json(&self) -> Result<String, WorkflowScheduleError> {
        self.validate()?;
        let text = canonical(&self.to_value()?)?;
        if text.len() > MAX_SCHEDULE_BYTES {
            return Err(WorkflowScheduleError::TooLarge {
                bytes: text.len(),
                limit: MAX_SCHEDULE_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses and fully validates a schedule.
    pub fn from_json(input: &str) -> Result<Self, WorkflowScheduleError> {
        let value = parse_strict(input, MAX_SCHEDULE_BYTES)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("document", "must be a JSON object"))?;
        reject_unknown(obj, SCHEDULE_FIELDS, "document")?;
        let schema = req_str(obj, "schema", "document")?;
        if schema != WORKFLOW_SCHEDULE_SCHEMA {
            return Err(WorkflowScheduleError::WrongSchema {
                expected: WORKFLOW_SCHEDULE_SCHEMA,
                found: schema.to_owned(),
            });
        }
        let base_val = obj
            .get("base")
            .ok_or_else(|| invalid("document", "missing field 'base'"))?;
        if base_val.as_object().is_none() {
            return Err(invalid("document", "field 'base' must be an object"));
        }
        let base = WorkflowManifest::from_json_str(&canonical(base_val)?)?;

        let matrix_obj = req_obj(obj, "matrix", "document")?;
        if matrix_obj.len() > MAX_MATRIX_AXES {
            return Err(WorkflowScheduleError::InvalidMatrix(format!(
                "{} axes exceed the limit of {MAX_MATRIX_AXES}",
                matrix_obj.len()
            )));
        }
        let mut matrix = BTreeMap::new();
        for (axis, values) in matrix_obj {
            let ctx = format!("matrix.{axis}");
            let arr = values
                .as_array()
                .ok_or_else(|| invalid(&ctx, "must be an array of strings"))?;
            if arr.len() > MAX_AXIS_VALUES {
                return Err(WorkflowScheduleError::InvalidMatrix(format!(
                    "axis '{axis}' has {} values; limit is {MAX_AXIS_VALUES}",
                    arr.len()
                )));
            }
            matrix.insert(axis.clone(), str_vec(arr, &ctx)?);
        }

        let policies_obj = req_obj(obj, "artifact_policies", "document")?;
        if policies_obj.len() > MAX_WORKFLOW_STEPS {
            return Err(invalid_policy("artifact_policies", "too many policies"));
        }
        let mut artifact_policies = BTreeMap::new();
        for (step, p) in policies_obj {
            artifact_policies.insert(
                step.clone(),
                policy_from_json(p, &format!("artifact_policies.{step}"))?,
            );
        }

        let schedule = Self {
            schema: schema.to_owned(),
            name: req_str(obj, "name", "document")?.to_owned(),
            base,
            matrix,
            max_parallel_per_wave: req_usize(obj, "max_parallel_per_wave", "document")?,
            artifact_policies,
        };
        schedule.validate()?;
        Ok(schedule)
    }
}

/// Kahn batching over all case steps: each wave takes up to `width` ready steps in
/// `(case index, step id)` order; dependents become ready only after the wave completes.
fn batch_waves(
    nodes: BTreeMap<(usize, String), ScheduledStep>,
    width: usize,
) -> Result<Vec<ScheduledWave>, WorkflowScheduleError> {
    let key_of: BTreeMap<String, (usize, String)> = nodes
        .iter()
        .map(|(k, s)| (s.id.clone(), k.clone()))
        .collect();
    let mut indegree: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut dependents: BTreeMap<(usize, String), Vec<(usize, String)>> = BTreeMap::new();
    for (key, step) in &nodes {
        indegree.insert(key.clone(), step.depends_on.len());
        for dep in &step.depends_on {
            let dep_key = key_of
                .get(dep)
                .ok_or_else(|| invalid(&step.id, format!("unknown dependency '{dep}'")))?;
            dependents
                .entry(dep_key.clone())
                .or_default()
                .push(key.clone());
        }
    }
    let mut ready: BTreeSet<(usize, String)> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut nodes = nodes;
    let mut waves = Vec::new();
    while !ready.is_empty() {
        let mut batch = Vec::with_capacity(width.min(ready.len()));
        while batch.len() < width {
            match ready.pop_first() {
                Some(k) => batch.push(k),
                None => break,
            }
        }
        let mut steps = Vec::with_capacity(batch.len());
        for key in &batch {
            if let Some(children) = dependents.get(key) {
                for child in children {
                    if let Some(d) = indegree.get_mut(child) {
                        *d = d.saturating_sub(1);
                        if *d == 0 {
                            ready.insert(child.clone());
                        }
                    }
                }
            }
            if let Some(step) = nodes.remove(key) {
                steps.push(step);
            }
        }
        waves.push(ScheduledWave {
            index: waves.len(),
            steps,
        });
    }
    if !nodes.is_empty() {
        return Err(WorkflowScheduleError::Cycle(
            nodes.into_values().map(|s| s.id).collect(),
        ));
    }
    Ok(waves)
}

impl SchedulePlan {
    /// Checks every structural invariant [`Self::from_json`] enforces.
    pub fn validate(&self) -> Result<(), WorkflowScheduleError> {
        if self.schema != SCHEDULE_PLAN_SCHEMA {
            return Err(WorkflowScheduleError::WrongSchema {
                expected: SCHEDULE_PLAN_SCHEMA,
                found: self.schema.clone(),
            });
        }
        validate_text(&self.schedule_name).map_err(|r| invalid("schedule_name", r))?;
        if !is_sha256_hex(&self.schedule_sha256) {
            return Err(invalid(
                "schedule_sha256",
                "must be 64 lowercase hex characters",
            ));
        }
        if self.max_parallel_per_wave == 0 || self.max_parallel_per_wave > MAX_PARALLEL_PER_WAVE {
            return Err(invalid(
                "max_parallel_per_wave",
                format!("must be in 1..={MAX_PARALLEL_PER_WAVE}"),
            ));
        }
        if self.cases.is_empty() || self.cases.len() > MAX_MATRIX_CASES {
            return Err(invalid(
                "cases",
                format!("must hold 1..={MAX_MATRIX_CASES} cases"),
            ));
        }
        let axes: Option<BTreeSet<&String>> = self.cases.first().map(|c| c.params.keys().collect());
        for (i, case) in self.cases.iter().enumerate() {
            let ctx = format!("cases[{i}]");
            if case.index != i || case.id != case_id(i) {
                return Err(invalid(&ctx, "id/index must be sequential case-NNNN"));
            }
            if axes.as_ref() != Some(&case.params.keys().collect()) {
                return Err(invalid(&ctx, "every case must bind the same axes"));
            }
            if case.params.len() > MAX_MATRIX_AXES {
                return Err(invalid(&ctx, "too many parameters"));
            }
            for (axis, value) in &case.params {
                validate_axis_name(axis)?;
                validate_param_value(axis, value)?;
            }
        }

        if self.step_count() > MAX_PLANNED_STEPS {
            return Err(WorkflowScheduleError::PlanTooLarge {
                steps: self.step_count() as u64,
                limit: MAX_PLANNED_STEPS,
            });
        }
        if self.waves.is_empty() {
            return Err(invalid("waves", "must hold at least one wave"));
        }
        let case_ids: BTreeSet<&str> = self.cases.iter().map(|c| c.id.as_str()).collect();
        let mut done: BTreeMap<&str, &str> = BTreeMap::new();
        let mut producers: BTreeMap<&str, &str> = BTreeMap::new();
        for (wi, wave) in self.waves.iter().enumerate() {
            let wctx = format!("waves[{wi}]");
            if wave.index != wi {
                return Err(invalid(&wctx, "index must be sequential"));
            }
            if wave.steps.is_empty() || wave.steps.len() > self.max_parallel_per_wave {
                return Err(invalid(
                    &wctx,
                    format!("must hold 1..={} steps", self.max_parallel_per_wave),
                ));
            }
            for (si, step) in wave.steps.iter().enumerate() {
                let ctx = format!("{wctx}.steps[{si}]");
                validate_planned_step(step, &ctx)?;
                if !case_ids.contains(step.case_id.as_str()) {
                    return Err(invalid(&ctx, format!("unknown case '{}'", step.case_id)));
                }
                for dep in &step.depends_on {
                    match done.get(dep.as_str()) {
                        Some(dep_case) if *dep_case == step.case_id => {}
                        Some(_) => return Err(invalid(&ctx, "dependency crosses cases")),
                        None => {
                            return Err(invalid(
                                &ctx,
                                format!("dependency '{dep}' is not in an earlier wave"),
                            ));
                        }
                    }
                }
                for uri in &step.produces {
                    if let Some(first) = producers.insert(uri.as_str(), step.id.as_str()) {
                        return Err(WorkflowScheduleError::DuplicateProduces {
                            uri: uri.clone(),
                            first: first.to_owned(),
                            second: step.id.clone(),
                        });
                    }
                }
            }
            for step in &wave.steps {
                if done
                    .insert(step.id.as_str(), step.case_id.as_str())
                    .is_some()
                {
                    return Err(invalid(&wctx, format!("duplicate step id '{}'", step.id)));
                }
            }
        }
        let scheduled: BTreeSet<&str> = done.values().copied().collect();
        if let Some(case) = self
            .cases
            .iter()
            .find(|c| !scheduled.contains(c.id.as_str()))
        {
            return Err(invalid(
                "waves",
                format!("case '{}' has no scheduled steps", case.id),
            ));
        }
        Ok(())
    }

    /// Serializes the validated plan to canonical JSON.
    pub fn to_json(&self) -> Result<String, WorkflowScheduleError> {
        self.validate()?;
        let mut root = BTreeMap::new();
        root.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        root.insert(
            "schedule_name".to_owned(),
            JsonValue::String(self.schedule_name.clone()),
        );
        root.insert(
            "schedule_sha256".to_owned(),
            JsonValue::String(self.schedule_sha256.clone()),
        );
        root.insert(
            "max_parallel_per_wave".to_owned(),
            usize_json(self.max_parallel_per_wave),
        );
        let cases = self
            .cases
            .iter()
            .map(|c| {
                let mut m = BTreeMap::new();
                m.insert("id".to_owned(), JsonValue::String(c.id.clone()));
                m.insert("index".to_owned(), usize_json(c.index));
                let params = c
                    .params
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                    .collect();
                m.insert("params".to_owned(), JsonValue::Object(params));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("cases".to_owned(), JsonValue::Array(cases));
        let waves = self
            .waves
            .iter()
            .map(|w| {
                let mut m = BTreeMap::new();
                m.insert("index".to_owned(), usize_json(w.index));
                m.insert(
                    "steps".to_owned(),
                    JsonValue::Array(w.steps.iter().map(planned_step_to_json).collect()),
                );
                JsonValue::Object(m)
            })
            .collect();
        root.insert("waves".to_owned(), JsonValue::Array(waves));
        let text = canonical(&JsonValue::Object(root))?;
        if text.len() > MAX_PLAN_BYTES {
            return Err(WorkflowScheduleError::TooLarge {
                bytes: text.len(),
                limit: MAX_PLAN_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses and fully validates a plan.
    pub fn from_json(input: &str) -> Result<Self, WorkflowScheduleError> {
        let value = parse_strict(input, MAX_PLAN_BYTES)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("document", "must be a JSON object"))?;
        reject_unknown(obj, PLAN_FIELDS, "document")?;
        let schema = req_str(obj, "schema", "document")?;
        if schema != SCHEDULE_PLAN_SCHEMA {
            return Err(WorkflowScheduleError::WrongSchema {
                expected: SCHEDULE_PLAN_SCHEMA,
                found: schema.to_owned(),
            });
        }
        let cases_arr = req_arr(obj, "cases", "document")?;
        if cases_arr.len() > MAX_MATRIX_CASES {
            return Err(invalid("cases", "too many cases"));
        }
        let mut cases = Vec::with_capacity(cases_arr.len());
        for (i, c) in cases_arr.iter().enumerate() {
            let ctx = format!("cases[{i}]");
            let o = c
                .as_object()
                .ok_or_else(|| invalid(&ctx, "must be an object"))?;
            reject_unknown(o, CASE_FIELDS, &ctx)?;
            let params_obj = req_obj(o, "params", &ctx)?;
            if params_obj.len() > MAX_MATRIX_AXES {
                return Err(invalid(&ctx, "too many parameters"));
            }
            let mut params = BTreeMap::new();
            for (k, v) in params_obj {
                let s = v
                    .as_str()
                    .ok_or_else(|| invalid(&ctx, format!("param '{k}' must be a string")))?;
                params.insert(k.clone(), s.to_owned());
            }
            cases.push(MatrixCase {
                id: req_str(o, "id", &ctx)?.to_owned(),
                index: req_usize(o, "index", &ctx)?,
                params,
            });
        }
        let waves_arr = req_arr(obj, "waves", "document")?;
        if waves_arr.len() > MAX_PLANNED_STEPS {
            return Err(invalid("waves", "too many waves"));
        }
        let mut waves = Vec::with_capacity(waves_arr.len());
        let mut total = 0usize;
        for (i, w) in waves_arr.iter().enumerate() {
            let ctx = format!("waves[{i}]");
            let o = w
                .as_object()
                .ok_or_else(|| invalid(&ctx, "must be an object"))?;
            reject_unknown(o, WAVE_FIELDS, &ctx)?;
            let steps_arr = req_arr(o, "steps", &ctx)?;
            total = total.saturating_add(steps_arr.len());
            if total > MAX_PLANNED_STEPS {
                return Err(WorkflowScheduleError::PlanTooLarge {
                    steps: total as u64,
                    limit: MAX_PLANNED_STEPS,
                });
            }
            let steps = steps_arr
                .iter()
                .enumerate()
                .map(|(si, s)| planned_step_from_json(s, &format!("{ctx}.steps[{si}]")))
                .collect::<Result<Vec<_>, _>>()?;
            waves.push(ScheduledWave {
                index: req_usize(o, "index", &ctx)?,
                steps,
            });
        }
        let plan = Self {
            schema: schema.to_owned(),
            schedule_name: req_str(obj, "schedule_name", "document")?.to_owned(),
            schedule_sha256: req_str(obj, "schedule_sha256", "document")?.to_owned(),
            max_parallel_per_wave: req_usize(obj, "max_parallel_per_wave", "document")?,
            cases,
            waves,
        };
        plan.validate()?;
        Ok(plan)
    }
}

fn validate_planned_step(step: &ScheduledStep, ctx: &str) -> Result<(), WorkflowScheduleError> {
    if !is_safe_id(&step.step_id, MAX_STEP_ID_BYTES) {
        return Err(invalid(ctx, "invalid step_id"));
    }
    if !is_safe_id(&step.id, MAX_PLANNED_ID_BYTES)
        || step.id != format!("{}.{}", step.case_id, step.step_id)
    {
        return Err(invalid(ctx, "id must be '<case_id>.<step_id>'"));
    }
    if !is_safe_verb(&step.verb) {
        return Err(invalid(ctx, format!("unsafe verb {:?}", step.verb)));
    }
    if step.args.len() > MAX_FIELD_BYTES || step.produces.len() > MAX_FIELD_BYTES {
        return Err(invalid(ctx, "too many args or produces entries"));
    }
    for (i, arg) in step.args.iter().enumerate() {
        validate_resolved_token(arg, true).map_err(|r| invalid(ctx, format!("args[{i}] {r}")))?;
    }
    for (i, uri) in step.produces.iter().enumerate() {
        validate_resolved_token(uri, false)
            .map_err(|r| invalid(ctx, format!("produces[{i}] {r}")))?;
    }
    if step.depends_on.len() > MAX_WORKFLOW_STEPS {
        return Err(invalid(ctx, "too many dependencies"));
    }
    let mut seen = BTreeSet::new();
    for dep in &step.depends_on {
        if !seen.insert(dep.as_str()) {
            return Err(invalid(ctx, format!("duplicate dependency '{dep}'")));
        }
        if *dep == step.id {
            return Err(invalid(ctx, "step depends on itself"));
        }
    }
    step.artifacts.validate_with(&BTreeSet::new(), ctx)
}

/// Resolved args/URIs: non-empty, bounded, no whitespace/control characters or `$`; args also
/// must not start with `#`.
fn validate_resolved_token(s: &str, is_arg: bool) -> Result<(), &'static str> {
    if s.is_empty() {
        Err("must not be empty")
    } else if s.len() > MAX_FIELD_BYTES {
        Err("is too long")
    } else if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        Err("must not contain whitespace or control characters")
    } else if s.contains('$') {
        Err("must not contain unresolved '$' placeholders")
    } else if is_arg && s.starts_with('#') {
        Err("must not start with '#'")
    } else {
        Ok(())
    }
}

/// Verifies that every artifact required by `policy` exists below `artifact_root` and matches its
/// bounds and digest. Fail-closed: the first violation is returned as an error.
pub fn verify_step_artifacts(
    policy: &ArtifactPolicy,
    artifact_root: &Path,
) -> Result<ArtifactVerificationReport, WorkflowScheduleError> {
    policy.validate()?;
    let root_shown = artifact_root.display().to_string();
    let root_err = |failure| WorkflowScheduleError::Artifact {
        path: root_shown.clone(),
        failure,
    };
    let root_meta = fs::symlink_metadata(artifact_root).map_err(|e| root_err(io_failure(&e)))?;
    if root_meta.file_type().is_symlink() {
        return Err(root_err(ArtifactFailure::Symlink));
    }
    if !root_meta.is_dir() {
        return Err(root_err(ArtifactFailure::NotRegularFile));
    }
    let canon_root = fs::canonicalize(artifact_root).map_err(|e| root_err(io_failure(&e)))?;

    let mut artifacts = Vec::with_capacity(policy.artifacts.len());
    for req in &policy.artifacts {
        let fail = |failure| WorkflowScheduleError::Artifact {
            path: req.path.clone(),
            failure,
        };
        let (bytes, sha256) = verify_one(req, artifact_root, &canon_root).map_err(fail)?;
        artifacts.push(VerifiedArtifact {
            path: req.path.clone(),
            bytes,
            sha256,
        });
    }
    let total_bytes = artifacts
        .iter()
        .fold(0u64, |a, v| a.saturating_add(v.bytes));
    Ok(ArtifactVerificationReport {
        artifacts,
        total_bytes,
    })
}

fn io_failure(e: &std::io::Error) -> ArtifactFailure {
    if e.kind() == std::io::ErrorKind::NotFound {
        ArtifactFailure::Missing
    } else {
        ArtifactFailure::Io(e.to_string())
    }
}

fn verify_one(
    req: &ArtifactRequirement,
    root: &Path,
    canon_root: &Path,
) -> Result<(u64, String), ArtifactFailure> {
    // Walk every component with lstat so no symlink anywhere below the root is followed.
    let components: Vec<&str> = req.path.split('/').collect();
    let mut current = PathBuf::from(root);
    let last = components.len().saturating_sub(1);
    let mut file_meta = None;
    for (i, comp) in components.iter().enumerate() {
        current.push(comp);
        let meta = fs::symlink_metadata(&current).map_err(|e| io_failure(&e))?;
        if meta.file_type().is_symlink() {
            return Err(ArtifactFailure::Symlink);
        }
        if i < last {
            if !meta.is_dir() {
                return Err(ArtifactFailure::NotRegularFile);
            }
        } else if !meta.file_type().is_file() {
            return Err(ArtifactFailure::NotRegularFile);
        } else {
            file_meta = Some(meta);
        }
    }
    let meta = file_meta.ok_or(ArtifactFailure::NotRegularFile)?;

    let canon = fs::canonicalize(&current).map_err(|e| io_failure(&e))?;
    if !canon.starts_with(canon_root) {
        return Err(ArtifactFailure::OutsideRoot);
    }

    let file = File::open(&current).map_err(|e| io_failure(&e))?;
    let opened = file.metadata().map_err(|e| io_failure(&e))?;
    if !opened.file_type().is_file() {
        return Err(ArtifactFailure::NotRegularFile);
    }
    if opened.len() != meta.len() {
        return Err(ArtifactFailure::Changed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != opened.dev() || meta.ino() != opened.ino() {
            return Err(ArtifactFailure::Changed);
        }
    }

    let size = opened.len();
    if size < req.min_bytes || size > req.max_bytes {
        return Err(ArtifactFailure::SizeOutOfBounds {
            bytes: size,
            min: req.min_bytes,
            max: req.max_bytes,
        });
    }
    let mut limited = file.take(req.max_bytes.saturating_add(1));
    let (read, digest) =
        asset_db::sha256_reader(&mut limited).map_err(|e| ArtifactFailure::Io(e.to_string()))?;
    if read != size {
        return Err(ArtifactFailure::Changed);
    }
    if let Some(expected) = &req.sha256
        && *expected != digest
    {
        return Err(ArtifactFailure::DigestMismatch {
            expected: expected.clone(),
            found: digest,
        });
    }
    Ok((size, digest))
}

/// One verified artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArtifact {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Result of a successful [`verify_step_artifacts`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactVerificationReport {
    /// Verified artifacts in policy order.
    pub artifacts: Vec<VerifiedArtifact>,
    /// Sum of artifact sizes (saturating).
    pub total_bytes: u64,
}

// ---------------------------------------------------------------------------------------------
// Placeholders and validation helpers
// ---------------------------------------------------------------------------------------------

/// Returns the axis names referenced by `${axis}` placeholders in `text`.
fn placeholders(text: &str, ctx: &str) -> Result<BTreeSet<String>, WorkflowScheduleError> {
    let unresolved = |detail: String| WorkflowScheduleError::UnresolvedPlaceholder {
        context: ctx.to_owned(),
        detail,
    };
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find('$') {
        let after = &rest[pos + 1..];
        let Some(body) = after.strip_prefix('{') else {
            return Err(unresolved(
                "'$' must start a ${axis} placeholder".to_owned(),
            ));
        };
        let Some(end) = body.find('}') else {
            return Err(unresolved("unterminated '${' placeholder".to_owned()));
        };
        let name = &body[..end];
        if validate_axis_name(name).is_err() {
            return Err(unresolved(format!("invalid placeholder name {name:?}")));
        }
        out.insert(name.to_owned());
        rest = &body[end + 1..];
    }
    Ok(out)
}

fn check_refs(
    refs: &BTreeSet<String>,
    axes: &BTreeSet<&str>,
    ctx: &str,
) -> Result<(), WorkflowScheduleError> {
    match refs.iter().find(|r| !axes.contains(r.as_str())) {
        Some(r) => Err(WorkflowScheduleError::UnresolvedPlaceholder {
            context: ctx.to_owned(),
            detail: format!("no matrix axis named '{r}'"),
        }),
        None => Ok(()),
    }
}

/// Replaces every `${axis}` in `text` with its value in a single pass. Every placeholder must
/// resolve, and the result is refused as soon as it would exceed [`MAX_FIELD_BYTES`], so a short
/// template cannot allocate an oversized expansion.
fn substitute(
    text: &str,
    params: &BTreeMap<String, String>,
    ctx: &str,
) -> Result<String, WorkflowScheduleError> {
    let unresolved = |detail: String| WorkflowScheduleError::UnresolvedPlaceholder {
        context: ctx.to_owned(),
        detail,
    };
    let too_long = || {
        invalid(
            ctx,
            format!("resolves to more than {MAX_FIELD_BYTES} bytes"),
        )
    };
    let mut out = String::with_capacity(text.len().min(MAX_FIELD_BYTES));
    let push = |out: &mut String, piece: &str| {
        if out.len() + piece.len() > MAX_FIELD_BYTES {
            return Err(too_long());
        }
        out.push_str(piece);
        Ok(())
    };
    let mut rest = text;
    while let Some(pos) = rest.find('$') {
        push(&mut out, &rest[..pos])?;
        let Some(body) = rest[pos + 1..].strip_prefix('{') else {
            return Err(unresolved(
                "'$' must start a ${axis} placeholder".to_owned(),
            ));
        };
        let Some(end) = body.find('}') else {
            return Err(unresolved("unterminated '${' placeholder".to_owned()));
        };
        let name = &body[..end];
        if validate_axis_name(name).is_err() {
            return Err(unresolved(format!("invalid placeholder name {name:?}")));
        }
        let value = params
            .get(name)
            .ok_or_else(|| unresolved(format!("no value for '{name}'")))?;
        validate_param_value(name, value)?;
        push(&mut out, value)?;
        rest = &body[end + 1..];
    }
    push(&mut out, rest)?;
    Ok(out)
}

/// Canonical JSON bytes of an object key: its quoted, escaped text plus the colon.
fn key_len(key: &str) -> usize {
    json_str_len(key) + 1
}

/// Canonical JSON bytes of a string literal: its escaped contents plus the two quotes, matching
/// `foundation::json::write_escaped_str_contents` (`"` and `\\` and the named control escapes
/// take two bytes, other control characters six).
fn json_str_len(s: &str) -> usize {
    let escaped: usize = s
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum();
    escaped + 2
}

/// Canonical JSON bytes of a non-negative integer as written by [`u64_json`] / [`usize_json`]
/// (clamped to `i64::MAX`).
fn json_uint_len(n: u64) -> usize {
    n.min(i64::MAX.unsigned_abs())
        .checked_ilog10()
        .map_or(1, |d| d as usize + 1)
}

fn json_usize_len(n: usize) -> usize {
    json_uint_len(u64::try_from(n).unwrap_or(u64::MAX))
}

/// Separator before element `index` of a JSON array or object member list.
fn sep(index: usize) -> usize {
    usize::from(index > 0)
}

/// Exact running size of a plan's canonical JSON, charged field by field as the plan is built so
/// an oversized plan is refused before it is fully expanded. Once every part has been charged
/// the total equals `SchedulePlan::to_json().len()`.
#[derive(Default)]
struct PlanBudget(usize);

impl PlanBudget {
    /// Charges the plan root object: its six keys, braces, separators, the `cases` and `waves`
    /// array brackets and the scalar values. Cases and waves are charged separately.
    fn charge_root(
        &mut self,
        schedule_name: &str,
        schedule_sha256: &str,
        max_parallel_per_wave: usize,
    ) -> Result<(), WorkflowScheduleError> {
        let keys = [
            "cases",
            "max_parallel_per_wave",
            "schedule_name",
            "schedule_sha256",
            "schema",
            "waves",
        ];
        self.add(keys.iter().map(|k| key_len(k)).sum::<usize>() + 2 + (keys.len() - 1) + 4)?;
        self.add(json_usize_len(max_parallel_per_wave))?;
        self.add(json_str_len(schedule_name))?;
        self.add(json_str_len(schedule_sha256))?;
        self.add(json_str_len(SCHEDULE_PLAN_SCHEMA))
    }

    /// Charges element `position` of the `cases` array.
    fn charge_case(
        &mut self,
        position: usize,
        case: &MatrixCase,
    ) -> Result<(), WorkflowScheduleError> {
        // Separator, braces, three keys, two separators and the params braces.
        self.add(sep(position) + 2 + key_len("id") + key_len("index") + key_len("params") + 2 + 2)?;
        self.add(json_str_len(&case.id))?;
        self.add(json_usize_len(case.index))?;
        for (i, (k, v)) in case.params.iter().enumerate() {
            self.add(sep(i) + key_len(k) + json_str_len(v))?;
        }
        Ok(())
    }

    /// Charges element `index` of a step's `args` or `produces` string array (the brackets are
    /// charged by [`Self::charge_step`]).
    fn charge_element(&mut self, index: usize, token: &str) -> Result<(), WorkflowScheduleError> {
        self.add(sep(index) + json_str_len(token))
    }

    /// Charges every field of a planned step not already charged during substitution (`args`
    /// and `produces` elements are charged as they resolve). The separator between steps of a
    /// wave is charged by [`Self::charge_wave`].
    fn charge_step(
        &mut self,
        id: &str,
        case_id: &str,
        step: &WorkflowStep,
        depends_on: &[String],
        artifacts: &ArtifactPolicy,
    ) -> Result<(), WorkflowScheduleError> {
        let keys = [
            "args",
            "artifacts",
            "case_id",
            "depends_on",
            "id",
            "produces",
            "step_id",
            "studio",
            "verb",
        ];
        // Keys, braces, separators and the brackets of the four arrays.
        self.add(keys.iter().map(|k| key_len(k)).sum::<usize>() + 2 + (keys.len() - 1) + 4 * 2)?;
        self.add(json_str_len(id))?;
        self.add(json_str_len(case_id))?;
        self.add(json_str_len(&step.id))?;
        self.add(json_str_len(step.studio.as_str()))?;
        self.add(json_str_len(&step.verb))?;
        for (i, dep) in depends_on.iter().enumerate() {
            self.charge_element(i, dep)?;
        }
        for (i, req) in artifacts.artifacts.iter().enumerate() {
            let keys = ["max_bytes", "min_bytes", "path", "sha256"];
            self.add(
                sep(i) + keys.iter().map(|k| key_len(k)).sum::<usize>() + 2 + (keys.len() - 1),
            )?;
            self.add(json_uint_len(req.min_bytes) + json_uint_len(req.max_bytes))?;
            self.add(json_str_len(&req.path))?;
            match &req.sha256 {
                Some(d) => self.add(json_str_len(d))?,
                None => self.add("null".len())?,
            }
        }
        Ok(())
    }

    /// Charges the framing of wave `position` holding `steps` steps (whose contents were charged
    /// by [`Self::charge_step`]): separator, braces, keys, separator, the `steps` brackets, the
    /// index and the separators between steps.
    fn charge_wave(
        &mut self,
        position: usize,
        wave: &ScheduledWave,
    ) -> Result<(), WorkflowScheduleError> {
        self.add(sep(position) + 2 + key_len("index") + key_len("steps") + 1 + 2)?;
        self.add(json_usize_len(wave.index))?;
        self.add(wave.steps.len().saturating_sub(1))
    }

    fn add(&mut self, bytes: usize) -> Result<(), WorkflowScheduleError> {
        self.0 = self.0.saturating_add(bytes);
        if self.0 > MAX_PLAN_BYTES {
            return Err(WorkflowScheduleError::TooLarge {
                bytes: self.0,
                limit: MAX_PLAN_BYTES,
            });
        }
        Ok(())
    }
}

fn validate_matrix(matrix: &BTreeMap<String, Vec<String>>) -> Result<(), WorkflowScheduleError> {
    if matrix.len() > MAX_MATRIX_AXES {
        return Err(WorkflowScheduleError::InvalidMatrix(format!(
            "{} axes exceed the limit of {MAX_MATRIX_AXES}",
            matrix.len()
        )));
    }
    for (axis, values) in matrix {
        validate_axis_name(axis)?;
        if values.is_empty() {
            return Err(WorkflowScheduleError::InvalidMatrix(format!(
                "axis '{axis}' has no values"
            )));
        }
        if values.len() > MAX_AXIS_VALUES {
            return Err(WorkflowScheduleError::InvalidMatrix(format!(
                "axis '{axis}' has {} values; limit is {MAX_AXIS_VALUES}",
                values.len()
            )));
        }
        let mut seen = BTreeSet::new();
        for v in values {
            validate_param_value(axis, v)?;
            if !seen.insert(v.as_str()) {
                return Err(WorkflowScheduleError::InvalidMatrix(format!(
                    "axis '{axis}' lists value '{v}' twice"
                )));
            }
        }
    }
    Ok(())
}

/// Axis names: `[a-z][a-z0-9_]*`, at most [`MAX_AXIS_NAME_BYTES`].
fn validate_axis_name(name: &str) -> Result<(), WorkflowScheduleError> {
    let mut bytes = name.bytes();
    let ok = name.len() <= MAX_AXIS_NAME_BYTES
        && matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'));
    if ok {
        Ok(())
    } else {
        Err(WorkflowScheduleError::InvalidMatrix(format!(
            "invalid axis name {name:?}: use [a-z][a-z0-9_]* up to {MAX_AXIS_NAME_BYTES} bytes"
        )))
    }
}

/// Matrix values: `[A-Za-z0-9_.+=,-]`, no leading `-`/`.`, no `..`.
fn validate_param_value(axis: &str, value: &str) -> Result<(), WorkflowScheduleError> {
    let reason = if value.is_empty() {
        Some("must not be empty")
    } else if value.len() > MAX_PARAM_VALUE_BYTES {
        Some("is too long")
    } else if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'=' | b',' | b'-'))
    {
        Some("may only contain [A-Za-z0-9_.+=,-] (no shell, path or control characters)")
    } else if value.starts_with('-') {
        Some("must not start with '-' (option injection)")
    } else if value.starts_with('.') {
        Some("must not start with '.'")
    } else if value.contains("..") {
        Some("must not contain '..'")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(WorkflowScheduleError::UnsafeParameter {
            axis: axis.to_owned(),
            value: value.to_owned(),
            reason: reason.to_owned(),
        }),
        None => Ok(()),
    }
}

/// Accepts only relative `/`-separated paths with no empty, `.` or `..` components.
fn validate_artifact_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("path must not be empty");
    }
    if path.len() > MAX_ARTIFACT_PATH_BYTES {
        return Err("path is too long");
    }
    if path.chars().any(char::is_control) {
        return Err("path must not contain control characters");
    }
    if path.contains('\\') {
        return Err("path must use '/' separators");
    }
    if path.contains(':') {
        return Err("path must not contain ':' (drive letters, URIs or streams)");
    }
    if path.starts_with('/') {
        return Err("path must be relative");
    }
    for component in path.split('/') {
        match component {
            "" => return Err("path must not contain empty components"),
            "." | ".." => return Err("path must not contain '.' or '..' components"),
            c if c.trim() != c => {
                return Err("path components must not start or end with whitespace");
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_text(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty() {
        Err("must not be blank")
    } else if text.len() > MAX_TEXT_BYTES {
        Err("is too long")
    } else if text.chars().any(char::is_control) {
        Err("must not contain control characters")
    } else {
        Ok(())
    }
}

fn is_safe_id(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_safe_verb(verb: &str) -> bool {
    let mut bytes = verb.bytes();
    verb.len() <= MAX_TEXT_BYTES
        && matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------------------------

fn parse_strict(input: &str, limit: usize) -> Result<JsonValue, WorkflowScheduleError> {
    if input.len() > limit {
        return Err(WorkflowScheduleError::TooLarge {
            bytes: input.len(),
            limit,
        });
    }
    parse_json_with_options(input, JsonOptions::strict(limit, MAX_JSON_DEPTH))
        .map_err(|e| WorkflowScheduleError::Parse(e.0))
}

fn canonical(value: &JsonValue) -> Result<String, WorkflowScheduleError> {
    to_json_canonical(value).map_err(|e| WorkflowScheduleError::Parse(e.0))
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn usize_json(n: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn u64_json(n: u64) -> JsonValue {
    JsonValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn policy_to_json(policy: &ArtifactPolicy) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("artifacts".to_owned(), artifacts_to_json(policy));
    JsonValue::Object(m)
}

fn artifacts_to_json(policy: &ArtifactPolicy) -> JsonValue {
    JsonValue::Array(
        policy
            .artifacts
            .iter()
            .map(|r| {
                let mut m = BTreeMap::new();
                m.insert("path".to_owned(), JsonValue::String(r.path.clone()));
                m.insert("min_bytes".to_owned(), u64_json(r.min_bytes));
                m.insert("max_bytes".to_owned(), u64_json(r.max_bytes));
                m.insert(
                    "sha256".to_owned(),
                    r.sha256
                        .as_ref()
                        .map_or(JsonValue::Null, |d| JsonValue::String(d.clone())),
                );
                JsonValue::Object(m)
            })
            .collect(),
    )
}

fn policy_from_json(value: &JsonValue, ctx: &str) -> Result<ArtifactPolicy, WorkflowScheduleError> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(ctx, "must be an object"))?;
    reject_unknown(obj, POLICY_FIELDS, ctx)?;
    artifacts_from_json(req_arr(obj, "artifacts", ctx)?, ctx)
}

fn artifacts_from_json(
    arr: &[JsonValue],
    ctx: &str,
) -> Result<ArtifactPolicy, WorkflowScheduleError> {
    if arr.len() > MAX_POLICY_ARTIFACTS {
        return Err(invalid_policy(ctx, "too many artifacts"));
    }
    let mut artifacts = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let actx = format!("{ctx}.artifacts[{i}]");
        let o = item
            .as_object()
            .ok_or_else(|| invalid(&actx, "must be an object"))?;
        reject_unknown(o, REQUIREMENT_FIELDS, &actx)?;
        let sha256 = match o.get("sha256") {
            Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(s.clone()),
            _ => return Err(invalid(&actx, "field 'sha256' must be a string or null")),
        };
        artifacts.push(ArtifactRequirement {
            path: req_str(o, "path", &actx)?.to_owned(),
            min_bytes: req_u64(o, "min_bytes", &actx)?,
            max_bytes: req_u64(o, "max_bytes", &actx)?,
            sha256,
        });
    }
    Ok(ArtifactPolicy { artifacts })
}

fn planned_step_to_json(s: &ScheduledStep) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("id".to_owned(), JsonValue::String(s.id.clone()));
    m.insert("case_id".to_owned(), JsonValue::String(s.case_id.clone()));
    m.insert("step_id".to_owned(), JsonValue::String(s.step_id.clone()));
    m.insert(
        "studio".to_owned(),
        JsonValue::String(s.studio.as_str().to_owned()),
    );
    m.insert("verb".to_owned(), JsonValue::String(s.verb.clone()));
    m.insert("args".to_owned(), str_array(&s.args));
    m.insert("depends_on".to_owned(), str_array(&s.depends_on));
    m.insert("produces".to_owned(), str_array(&s.produces));
    m.insert("artifacts".to_owned(), artifacts_to_json(&s.artifacts));
    JsonValue::Object(m)
}

fn planned_step_from_json(
    value: &JsonValue,
    ctx: &str,
) -> Result<ScheduledStep, WorkflowScheduleError> {
    let o = value
        .as_object()
        .ok_or_else(|| invalid(ctx, "must be an object"))?;
    reject_unknown(o, PLANNED_STEP_FIELDS, ctx)?;
    let studio_name = req_str(o, "studio", ctx)?;
    let studio = StudioKind::from_name(studio_name)
        .ok_or_else(|| invalid(ctx, format!("unknown studio {studio_name:?}")))?;
    Ok(ScheduledStep {
        id: req_str(o, "id", ctx)?.to_owned(),
        case_id: req_str(o, "case_id", ctx)?.to_owned(),
        step_id: req_str(o, "step_id", ctx)?.to_owned(),
        studio,
        verb: req_str(o, "verb", ctx)?.to_owned(),
        args: str_vec(req_arr(o, "args", ctx)?, ctx)?,
        depends_on: str_vec(req_arr(o, "depends_on", ctx)?, ctx)?,
        produces: str_vec(req_arr(o, "produces", ctx)?, ctx)?,
        artifacts: artifacts_from_json(req_arr(o, "artifacts", ctx)?, ctx)?,
    })
}

fn reject_unknown(
    obj: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
    context: &str,
) -> Result<(), WorkflowScheduleError> {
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
) -> Result<&'a JsonValue, WorkflowScheduleError> {
    obj.get(name)
        .ok_or_else(|| invalid(context, format!("missing field '{name}'")))
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a str, WorkflowScheduleError> {
    field(obj, name, context)?
        .as_str()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be a string")))
}

fn req_arr<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a [JsonValue], WorkflowScheduleError> {
    field(obj, name, context)?
        .as_array()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be an array")))
}

fn req_obj<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, WorkflowScheduleError> {
    field(obj, name, context)?
        .as_object()
        .ok_or_else(|| invalid(context, format!("field '{name}' must be an object")))
}

fn req_u64(
    obj: &BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<u64, WorkflowScheduleError> {
    match field(obj, name, context)? {
        JsonValue::Int(i) => u64::try_from(*i)
            .map_err(|_| invalid(context, format!("field '{name}' must be non-negative"))),
        _ => Err(invalid(
            context,
            format!("field '{name}' must be a non-negative integer"),
        )),
    }
}

fn req_usize(
    obj: &BTreeMap<String, JsonValue>,
    name: &str,
    context: &str,
) -> Result<usize, WorkflowScheduleError> {
    let n = req_u64(obj, name, context)?;
    usize::try_from(n).map_err(|_| invalid(context, format!("field '{name}' is out of range")))
}

fn str_vec(arr: &[JsonValue], ctx: &str) -> Result<Vec<String>, WorkflowScheduleError> {
    if arr.len() > MAX_FIELD_BYTES {
        return Err(invalid(ctx, "array is too long"));
    }
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid(ctx, "expected an array of strings"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_manifest::{WORKFLOW_SCHEMA, WorkflowManifest, WorkflowStep};

    fn step(id: &str, args: &[&str], deps: &[&str], produces: &[&str]) -> WorkflowStep {
        WorkflowStep {
            id: id.to_owned(),
            studio: StudioKind::Dcc,
            verb: "run".to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            produces: produces.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn assert_budget_exact(schedule: &WorkflowSchedule) {
        let (plan, charged) = schedule.plan_sized().unwrap();
        assert_eq!(charged, plan.to_json().unwrap().len());
    }

    #[test]
    fn json_lengths_match_canonical_writer() {
        for s in [
            "",
            "a",
            "\"",
            "\\",
            "\"\\\"",
            "\u{1}\n\t",
            "é€😀",
            "a\"b\\c",
        ] {
            let written = foundation::json::to_json_canonical(&JsonValue::String(s.to_owned()))
                .unwrap()
                .len();
            assert_eq!(json_str_len(s), written, "{s:?}");
        }
        for n in [0, 1, 9, 10, 99, 100, 1 << 40, u64::MAX] {
            let written = foundation::json::to_json_canonical(&u64_json(n))
                .unwrap()
                .len();
            assert_eq!(json_uint_len(n), written, "{n}");
        }
    }

    #[test]
    fn plan_budget_equals_serialized_size() {
        let steps = vec![
            step(
                "a",
                &["--q=\"${x}\"", "C:\\${y}\\\"", "plain"],
                &[],
                &["asset://a/${x}-${y}"],
            ),
            step("b", &[], &[], &[]),
            step(
                "c",
                &["--x=${x}"],
                &["a", "b"],
                &["asset://c/${x}-${y}", "asset://c2/${x}-${y}"],
            ),
            step("d", &["\\\\"], &["c"], &[]),
        ];
        let manifest = WorkflowManifest {
            schema: WORKFLOW_SCHEMA.to_owned(),
            name: "exact \"budget\"".to_owned(),
            description: None,
            steps,
        };
        let mut matrix = BTreeMap::new();
        matrix.insert(
            "x".to_owned(),
            vec!["1".to_owned(), "22".to_owned(), "333".to_owned()],
        );
        matrix.insert("y".to_owned(), vec!["p".to_owned(), "q".to_owned()]);
        let mut policies = BTreeMap::new();
        policies.insert(
            "a".to_owned(),
            ArtifactPolicy::new(vec![
                ArtifactRequirement::new("out/${x}/a.bin", 0, MAX_ARTIFACT_BYTES),
                ArtifactRequirement::new("out/${x}/${y}.bin", 12_345, 1 << 33)
                    .with_sha256("0".repeat(64)),
            ]),
        );
        policies.insert(
            "c".to_owned(),
            ArtifactPolicy::new(vec![ArtifactRequirement::new("c.bin", 7, 7)]),
        );
        for width in [1, 2, 64] {
            let schedule = WorkflowSchedule::new(
                "exact \"budget\" \\ name",
                manifest.clone(),
                matrix.clone(),
                width,
                policies.clone(),
            )
            .unwrap();
            assert_budget_exact(&schedule);
        }
    }
}
