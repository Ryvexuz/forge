//! Background jobs and saved project artifacts panel state (Wave 11).
//!
//! Aligns with:
//! - W9-C decoupled background jobs (`crate::background_jobs::BackgroundComputePool`
//!   and `editor_shell::viewport_state::BackgroundJobInfo`, plus cooperative
//!   cancellation callbacks compatible with `crate::bridge_jobs::BridgeCancelToken`).
//! - W10-L project artifact index (`crate::project_docs::artifact_index`).
//!
//! All state transitions and cancellation actions are UI-framework agnostic so
//! `W11-wire` can bind them directly to panel controls.

use foundation::path::Canonical as _;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use editor_shell::viewport_state::BackgroundJobInfo;
use foundation::native::resolve_under_root;

use crate::DesktopStudioApp;
use crate::background_jobs::{
    BackgroundComputePool, BackgroundJobOutcome, BackgroundJobPhase, JobSnapshot,
};
use crate::bridge_jobs::{BridgeJob, BridgeJobObserver, BridgeJobPhase};
use crate::project_docs::artifact_index::{
    self, ArtifactIndex, ArtifactProblem, ArtifactRecord, ArtifactReport,
};

/// Active tab within the Jobs & Artifacts panel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum JobsPanelTab {
    #[default]
    Jobs,
    Artifacts,
}

/// Stable identifier for the currently selected panel row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelSelection {
    Job(u64),
    Artifact(String),
}

/// Normalized lifecycle status for a background job row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    /// Queued or actively executing on a background worker.
    Running,
    /// Finished successfully.
    Completed,
    /// Terminated with an error or panic message.
    Failed(String),
    /// Cancelled before completion (or cooperatively observed cancellation).
    Cancelled,
}

impl JobStatus {
    /// Returns `true` when the job is no longer executing or queued.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }

    /// Returns `true` while the job is queued or actively running.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    /// Short human-readable label suitable for badges and summaries.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed(_) => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    /// Returns the failure detail when this status is [`Self::Failed`].
    #[must_use]
    pub fn failure_message(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
}

/// The phase displayed in F9, including the owner's work after computation.
/// `JobStatus` stays compatible with callers that only need a terminal result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobPhase {
    Queued,
    Running,
    Cancelling,
    /// Computation succeeded. The owner has yet to claim the result.
    Ready,
    /// The owner has claimed the result. Cancellation is no longer possible.
    Publishing,
    /// A worker with no owner publication completed.
    Completed,
    Published,
    Failed,
    Discarded,
    Cancelled,
}

impl JobPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Cancelling => "Cancelling",
            Self::Ready => "Ready",
            Self::Publishing => "Publishing",
            Self::Completed => "Completed",
            Self::Published => "Published",
            Self::Failed => "Failed",
            Self::Discarded => "Discarded",
            Self::Cancelled => "Cancelled",
        }
    }

    fn from_status(status: &JobStatus) -> Self {
        match status {
            JobStatus::Running => Self::Running,
            JobStatus::Completed => Self::Completed,
            JobStatus::Failed(_) => Self::Failed,
            JobStatus::Cancelled => Self::Cancelled,
        }
    }
}

/// Cloneable, thread-safe, idempotent cancellation token for a tracked job.
///
/// Can wrap a `crate::bridge_jobs::BridgeCancelToken` closure or any other
/// cooperative cancellation handle. Calling [`Self::cancel`] triggers the
/// underlying callback at most once.
#[derive(Clone)]
pub struct JobCancelToken {
    cancelled: Arc<AtomicBool>,
    cancel_fn: Arc<dyn Fn() + Send + Sync>,
}

impl JobCancelToken {
    /// Creates a token that invokes `cancel_fn` at most once.
    pub fn new(cancel_fn: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_fn: Arc::new(cancel_fn),
        }
    }

    /// Creates a token that flips `flag` to `true` on the first cancel call.
    #[must_use]
    pub fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self::new(move || flag.store(true, Ordering::SeqCst))
    }

    /// Triggers cancellation if it has not already been triggered.
    ///
    /// Returns `true` on the first call and `false` on subsequent calls.
    pub fn cancel(&self) -> bool {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return false;
        }
        (self.cancel_fn)();
        true
    }

    /// Returns `true` once cancellation has been requested through this token.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl fmt::Debug for JobCancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobCancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// View-model row for one background job tracked in the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRow {
    pub job_id: u64,
    pub label: String,
    /// Normalized progress in `0.0..=1.0`.
    pub progress: f32,
    /// Current stage or terminal summary reported by the worker.
    pub stage: String,
    pub status: JobStatus,
    /// Whether the panel, bridge, or worker pool has received a cancel request.
    pub cancel_requested: bool,
}

impl JobRow {
    /// Builds a normalized row from a [`BackgroundJobInfo`] snapshot.
    #[must_use]
    pub fn from_info(info: &BackgroundJobInfo, cancel_requested: bool) -> Self {
        Self::with_status(info, cancel_requested, classify_job_status(info))
    }

    fn with_status(info: &BackgroundJobInfo, cancel_requested: bool, status: JobStatus) -> Self {
        let progress = normalize_progress(info.progress);
        Self {
            job_id: info.job_id,
            label: info.label.clone(),
            progress,
            stage: info.summary.clone(),
            status,
            cancel_requested,
        }
    }

    fn observed(worker: &JobSnapshot, requested: bool) -> (Self, JobPhase) {
        use BackgroundJobOutcome as Outcome;
        use BackgroundJobPhase as Worker;
        let info = &worker.info;
        let (status, phase) = match worker.phase {
            Worker::Queued => (JobStatus::Running, JobPhase::Queued),
            Worker::Running => (JobStatus::Running, JobPhase::Running),
            Worker::Finished(Outcome::Succeeded) => (JobStatus::Completed, JobPhase::Completed),
            Worker::Finished(Outcome::Cancelled) => (JobStatus::Cancelled, JobPhase::Cancelled),
            Worker::Finished(Outcome::Failed | Outcome::Panicked) => {
                // A plain pool closure returning Err is a typed worker failure.
                // Legacy JobStatus callers also recognize a cooperative cancel
                // reply following an actual request. It cannot set the phase.
                let status = if worker.cancellation_requested {
                    classify_job_status(info)
                } else {
                    JobStatus::Failed(info.summary.clone())
                };
                (status, JobPhase::Failed)
            }
        };
        (Self::with_status(info, requested, status), phase)
    }

    fn apply_publication(&mut self, publication: &Publication, worker: JobPhase) -> JobPhase {
        let (phase, status, detail) = match publication {
            Publication::Pending(observer) => match observer.phase() {
                BridgeJobPhase::Ready => {
                    (JobPhase::Ready, JobStatus::Running, "Awaiting publication")
                }
                BridgeJobPhase::Merging | BridgeJobPhase::Merged => {
                    (JobPhase::Publishing, JobStatus::Running, "Applying result")
                }
                BridgeJobPhase::Cancelled if self.status.is_terminal() => {
                    (JobPhase::Cancelled, JobStatus::Cancelled, "Cancelled")
                }
                _ => return worker,
            },
            Publication::Finished(outcome) => match outcome {
                PublicationOutcome::Published => {
                    (JobPhase::Published, JobStatus::Completed, "Published")
                }
                // Superseding an import or solve closes publication immediately.
                // Its worker may still be inside a call or cleaning up staging.
                PublicationOutcome::Cancelled if self.status.is_running() => return worker,
                PublicationOutcome::Cancelled => {
                    (JobPhase::Cancelled, JobStatus::Cancelled, "Cancelled")
                }
                PublicationOutcome::Failed(reason) => (
                    JobPhase::Failed,
                    JobStatus::Failed(reason.clone()),
                    reason.as_str(),
                ),
                PublicationOutcome::Discarded(reason) => (
                    JobPhase::Discarded,
                    JobStatus::Failed(reason.clone()),
                    reason.as_str(),
                ),
            },
        };
        self.status = status;
        self.stage = detail.to_owned();
        phase
    }

    /// Returns progress rounded to an integer percentage in `0..=100`.
    #[must_use]
    pub fn progress_percent(&self) -> u8 {
        (normalize_progress(self.progress) * 100.0).round() as u8
    }

    /// Whether this row is active with no cancellation request. The panel also
    /// guards the short, non-cancellable [`JobPhase::Publishing`] interval.
    #[must_use]
    pub const fn is_cancellable(&self) -> bool {
        self.status.is_running() && !self.cancel_requested
    }
}

/// On-disk resolution state for a saved project artifact row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactDiskStatus {
    /// File exists on disk as a regular file matching indexed metadata (and hash when verified).
    Present,
    /// File exists on disk, but its byte size or SHA-256 differs from the index.
    Changed {
        expected_bytes: u64,
        actual_bytes: u64,
    },
    /// File no longer exists on disk at its resolved project path.
    Missing,
    /// File cannot be read or safely resolved (e.g. non-regular file or escaping symlink).
    Unreadable(String),
    /// Project has no directory on disk yet, so relative paths cannot be resolved.
    Unresolved,
}

impl ArtifactDiskStatus {
    /// Returns `true` when the artifact is present and matches its record.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        matches!(self, Self::Present)
    }

    /// Returns `true` when the artifact file is missing from disk.
    #[must_use]
    pub const fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    /// Short human-readable label suitable for badges and summaries.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Present => "Present",
            Self::Changed { .. } => "Changed",
            Self::Missing => "Missing",
            Self::Unreadable(_) => "Unreadable",
            Self::Unresolved => "Unresolved",
        }
    }
}

/// View-model row for one indexed project artifact resolved against disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRow {
    pub uri: String,
    /// Portable project-relative path (forward slashes).
    pub path: String,
    /// Lowercase file extension or `"file"` when extensionless.
    pub kind: String,
    /// Byte size recorded in the project's artifact index.
    pub expected_bytes: u64,
    /// Actual byte size observed on disk, if readable.
    pub disk_bytes: Option<u64>,
    /// Recorded SHA-256 digest (64 lowercase hex digits).
    pub sha256: String,
    pub status: ArtifactDiskStatus,
    /// `true` when `status` was produced by full SHA-256 verification.
    pub verified_hash: bool,
}

impl ArtifactRow {
    /// Returns the on-disk size if known, otherwise the indexed size.
    #[must_use]
    pub fn display_bytes(&self) -> u64 {
        self.disk_bytes.unwrap_or(self.expected_bytes)
    }

    /// Returns `true` when the artifact is present and matches its record.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        self.status.is_present()
    }

    /// Returns `true` when the artifact file is missing from disk.
    #[must_use]
    pub const fn is_missing(&self) -> bool {
        self.status.is_missing()
    }
}

/// Aggregate counts across tracked background jobs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct JobsSummary {
    pub total: usize,
    pub running: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub cancellable: usize,
    pub cancel_requested: usize,
}

/// Aggregate counts and byte totals across saved project artifacts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactsSummary {
    pub total: usize,
    pub present: usize,
    pub changed: usize,
    pub missing: usize,
    pub unreadable: usize,
    pub unresolved: usize,
    pub total_indexed_bytes: u64,
    pub total_disk_bytes: u64,
}

/// Supplied by the owner after accepting, refusing or rolling back a result.
#[derive(Debug, Clone)]
pub(crate) enum PublicationOutcome {
    Published,
    Failed(String),
    Discarded(String),
    Cancelled,
}

/// A worker can leave pool history while its owner still holds staged output.
/// The observer retains only progress and cancellation state.
#[derive(Clone)]
enum Publication {
    Pending(BridgeJobObserver),
    Finished(PublicationOutcome),
}

impl fmt::Debug for Publication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending(observer) => observer.phase().fmt(f),
            Self::Finished(outcome) => outcome.fmt(f),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundSetting {
    Off,
    On,
    ImportsOnly,
    ActionsOnly,
}

/// UI-agnostic state for the background jobs and saved project artifacts panel.
#[derive(Debug, Default, Clone)]
pub struct JobsPanelState {
    open: bool,
    active_tab: JobsPanelTab,
    jobs: Vec<JobRow>,
    phases: BTreeMap<u64, JobPhase>,
    background: Option<BackgroundSetting>,
    artifacts: Vec<ArtifactRow>,
    selected: Option<PanelSelection>,
    cancel_tokens: BTreeMap<u64, JobCancelToken>,
    /// Only for jobs that require an owner-thread publication after compute.
    publications: BTreeMap<u64, Publication>,
    cancel_requested_ids: BTreeSet<u64>,
    last_status: Option<String>,
}

impl JobsPanelState {
    /// Creates a closed, empty panel state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the panel is currently open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the panel.
    pub fn open(&mut self) {
        self.open = true;
    }

    /// Closes the panel.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Toggles panel visibility and returns the new open state.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    /// Explicitly sets panel visibility.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    /// Returns the currently active tab.
    #[must_use]
    pub const fn active_tab(&self) -> JobsPanelTab {
        self.active_tab
    }

    /// Switches the active tab.
    pub fn set_active_tab(&mut self, tab: JobsPanelTab) {
        self.active_tab = tab;
    }

    /// Returns the latest status message produced by panel actions or refreshes.
    #[must_use]
    pub fn last_status(&self) -> Option<&str> {
        self.last_status.as_deref()
    }

    fn cancellation_receipt(job_id: u64) -> String {
        format!("cancelled job #{job_id}")
    }

    /// The action receipt confirms a publication veto. Only replace that
    /// exact receipt while the corresponding worker is still active.
    pub(crate) fn cancelling_publication(&self, status: &str) -> Option<u64> {
        self.cancel_requested_ids.iter().copied().find(|&id| {
            self.job_phase(id) == Some(JobPhase::Cancelling)
                && self.publications.contains_key(&id)
                && status == Self::cancellation_receipt(id)
        })
    }

    /// Returns all currently displayed job rows.
    #[must_use]
    pub fn jobs(&self) -> &[JobRow] {
        &self.jobs
    }

    /// Looks up a job row by ID.
    #[must_use]
    pub fn job(&self, job_id: u64) -> Option<&JobRow> {
        self.jobs.iter().find(|row| row.job_id == job_id)
    }

    /// The last observed phase of a job still present in the panel.
    #[must_use]
    pub fn job_phase(&self, job_id: u64) -> Option<JobPhase> {
        let phase = *self.phases.get(&job_id)?;
        if self.cancel_requested_ids.contains(&job_id)
            && matches!(
                phase,
                JobPhase::Queued | JobPhase::Running | JobPhase::Ready
            )
        {
            Some(JobPhase::Cancelling)
        } else {
            Some(phase)
        }
    }

    // A standalone renderer can still have a Ready row after the owner has
    // claimed it. The shared bridge observer outlives both the worker's pool
    // entry and the owner handle, so it can close that cancellation window.
    fn publication_accepts_cancel(&self, job_id: u64) -> bool {
        match self.publications.get(&job_id) {
            None => true,
            Some(Publication::Finished(_)) => false,
            Some(Publication::Pending(observer)) => {
                !observer.cancellation_requested()
                    && matches!(
                        observer.phase(),
                        BridgeJobPhase::Pending | BridgeJobPhase::Ready
                    )
            }
        }
    }

    fn can_cancel(&self, row: &JobRow) -> bool {
        row.is_cancellable()
            && self.job_phase(row.job_id) != Some(JobPhase::Publishing)
            && self.publication_accepts_cancel(row.job_id)
    }

    pub(crate) fn can_cancel_selected(&self) -> bool {
        self.active_tab == JobsPanelTab::Jobs
            && self.selected_job().is_some_and(|row| self.can_cancel(row))
    }

    pub(crate) fn set_background(&mut self, actions: bool, imports: bool) {
        self.background = Some(match (actions, imports) {
            (false, false) => BackgroundSetting::Off,
            (true, true) => BackgroundSetting::On,
            (false, true) => BackgroundSetting::ImportsOnly,
            (true, false) => BackgroundSetting::ActionsOnly,
        });
    }

    pub(crate) fn background(&self) -> Option<BackgroundSetting> {
        self.background
    }

    /// Returns all currently displayed artifact rows.
    #[must_use]
    pub fn artifacts(&self) -> &[ArtifactRow] {
        &self.artifacts
    }

    /// Looks up an artifact row by URI.
    #[must_use]
    pub fn artifact(&self, uri: &str) -> Option<&ArtifactRow> {
        self.artifacts.iter().find(|row| row.uri == uri)
    }

    /// Returns the active selection, if any.
    #[must_use]
    pub fn selected(&self) -> Option<&PanelSelection> {
        self.selected.as_ref()
    }

    /// Returns the selected job ID when a job row is selected.
    #[must_use]
    pub const fn selected_job_id(&self) -> Option<u64> {
        match self.selected {
            Some(PanelSelection::Job(id)) => Some(id),
            _ => None,
        }
    }

    /// Returns the selected job row when a job row is selected.
    #[must_use]
    pub fn selected_job(&self) -> Option<&JobRow> {
        self.selected_job_id().and_then(|id| self.job(id))
    }

    /// Returns the selected artifact URI when an artifact row is selected.
    #[must_use]
    pub fn selected_artifact_uri(&self) -> Option<&str> {
        match &self.selected {
            Some(PanelSelection::Artifact(uri)) => Some(uri.as_str()),
            _ => None,
        }
    }

    /// Returns the selected artifact row when an artifact row is selected.
    #[must_use]
    pub fn selected_artifact(&self) -> Option<&ArtifactRow> {
        self.selected_artifact_uri()
            .and_then(|uri| self.artifact(uri))
    }

    /// Selects a job row if present and focuses the Jobs tab.
    pub fn select_job(&mut self, job_id: u64) -> bool {
        if self.job(job_id).is_some() {
            self.selected = Some(PanelSelection::Job(job_id));
            self.active_tab = JobsPanelTab::Jobs;
            true
        } else {
            false
        }
    }

    /// Selects an artifact row by URI if present and focuses the Artifacts tab.
    pub fn select_artifact(&mut self, uri: &str) -> bool {
        if self.artifact(uri).is_some() {
            self.selected = Some(PanelSelection::Artifact(uri.to_owned()));
            self.active_tab = JobsPanelTab::Artifacts;
            true
        } else {
            false
        }
    }

    /// Clears the current row selection.
    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Registers a cooperative cancel token for `job_id`.
    pub fn register_cancel_token(&mut self, job_id: u64, token: JobCancelToken) {
        if token.is_cancelled() {
            self.cancel_requested_ids.insert(job_id);
        }
        self.cancel_tokens.insert(job_id, token);
        if let Some(row) = self.jobs.iter_mut().find(|r| r.job_id == job_id)
            && self.cancel_requested_ids.contains(&job_id)
        {
            row.cancel_requested = true;
        }
    }

    /// Registers a cooperative cancellation closure for `job_id`.
    pub fn register_cancel_fn(
        &mut self,
        job_id: u64,
        cancel_fn: impl Fn() + Send + Sync + 'static,
    ) {
        self.register_cancel_token(job_id, JobCancelToken::new(cancel_fn));
    }

    /// Until the owner publishes, a successful worker can still be cancelled.
    pub(crate) fn register_publication<T, E>(&mut self, job: &BridgeJob<T, E>) -> JobCancelToken
    where
        T: Send + 'static,
        E: fmt::Display + Send + 'static,
    {
        let job_id = job.job_id();
        let token = job.cancel_token();
        let cancel = JobCancelToken::new(move || token.cancel());
        self.register_cancel_token(job_id, cancel.clone());
        self.publications
            .insert(job_id, Publication::Pending(job.observer()));
        cancel
    }

    /// Preserve the owner's outcome across worker refreshes, until pruning.
    pub(crate) fn finish_publication(
        &mut self,
        job_id: u64,
        status: PublicationOutcome,
        pool: &BackgroundComputePool,
    ) {
        self.cancel_tokens.remove(&job_id);
        self.publications
            .insert(job_id, Publication::Finished(status));
        // Respect the pool's retention even when the panel stays closed.
        self.refresh_jobs(pool);
    }

    /// Removes and returns any registered cancel token for `job_id`.
    pub fn unregister_cancel_token(&mut self, job_id: u64) -> Option<JobCancelToken> {
        if matches!(
            self.publications.get(&job_id),
            Some(Publication::Pending(_))
        ) {
            self.publications.remove(&job_id);
        }
        self.cancel_tokens.remove(&job_id)
    }

    /// Rebuilds job rows from raw [`BackgroundJobInfo`] snapshots.
    ///
    /// Preserves selection when the selected job is still present and releases
    /// cancel tokens for jobs that have reached a terminal status or are no
    /// longer present in `infos`. An unfinished owner publication remains
    /// selectable even if its worker has already been pruned or detached.
    pub fn refresh_jobs_from_infos(&mut self, infos: &[BackgroundJobInfo]) {
        self.refresh_rows(infos.iter().map(|info| (info, None)));
    }

    fn refresh_rows<'a>(
        &mut self,
        workers: impl Iterator<Item = (&'a BackgroundJobInfo, Option<&'a JobSnapshot>)>,
    ) {
        let mut live_ids = BTreeSet::new();
        self.jobs.clear();
        self.phases.clear();
        for (info, worker) in workers {
            live_ids.insert(info.job_id);
            self.add_row(info, worker);
        }
        let missing: Vec<_> = self
            .publications
            .iter()
            .filter_map(|(&id, publication)| {
                if let Publication::Pending(observer) = publication
                    && live_ids.insert(id)
                {
                    Some(observer.worker().snapshot())
                } else {
                    None
                }
            })
            .collect();
        if !missing.is_empty() {
            for worker in &missing {
                self.add_row(&worker.info, Some(worker));
            }
            self.jobs.sort_by_key(|row| row.job_id);
        }

        self.publications.retain(|id, _| live_ids.contains(id));
        self.cancel_tokens.retain(|id, _| live_ids.contains(id));
        self.cancel_requested_ids.retain(|id| live_ids.contains(id));

        if let Some(PanelSelection::Job(selected_id)) = self.selected
            && !live_ids.contains(&selected_id)
        {
            self.selected = None;
        }
    }

    fn add_row(&mut self, info: &BackgroundJobInfo, worker: Option<&JobSnapshot>) {
        let id = info.job_id;
        let publication = self.publications.get(&id);
        if worker.is_some_and(|worker| worker.cancellation_requested)
            || (!info.completed
                && matches!(
                    publication,
                    Some(Publication::Finished(PublicationOutcome::Cancelled))
                ))
            || self
                .cancel_tokens
                .get(&id)
                .is_some_and(JobCancelToken::is_cancelled)
            || matches!(publication, Some(Publication::Pending(observer)) if observer.cancellation_requested())
        {
            self.cancel_requested_ids.insert(id);
        }
        let requested = self.cancel_requested_ids.contains(&id);
        let (mut row, mut phase) = match worker {
            Some(worker) => JobRow::observed(worker, requested),
            None => {
                // Raw snapshots have no phase information. Preserve the
                // compatibility classification used by external renderers.
                let row = JobRow::from_info(info, requested);
                let phase = JobPhase::from_status(&row.status);
                (row, phase)
            }
        };
        if let Some(publication) = publication {
            phase = row.apply_publication(publication, phase);
        }
        if row.status.is_terminal() {
            self.cancel_tokens.remove(&id);
        }
        self.phases.insert(id, phase);
        self.jobs.push(row);
    }

    /// Rebuilds job rows from a live [`BackgroundComputePool`].
    pub fn refresh_jobs(&mut self, pool: &BackgroundComputePool) {
        let snapshot = pool.snapshot_with_phases();
        self.refresh_rows(snapshot.iter().map(|worker| (&worker.info, Some(worker))));
    }

    /// Rebuilds artifact rows from `index` using fast metadata checks under `project_root`.
    ///
    /// When `project_root` is `None` (for example before a project is saved),
    /// rows are reported as [`ArtifactDiskStatus::Unresolved`].
    pub fn refresh_artifacts(&mut self, index: &ArtifactIndex, project_root: Option<&Path>) {
        let rows = match project_root {
            None => index
                .records()
                .map(|record| {
                    build_artifact_row(record, ArtifactDiskStatus::Unresolved, None, false)
                })
                .collect(),
            Some(root) => resolve_artifacts_metadata(index, root),
        };
        self.install_artifact_rows(rows);
        let summary = self.artifacts_summary();
        self.last_status = Some(format!(
            "artifacts: {} present, {} changed, {} missing, {} unreadable, {} unresolved",
            summary.present,
            summary.changed,
            summary.missing,
            summary.unreadable,
            summary.unresolved
        ));
    }

    /// Performs full SHA-256 verification of `index` against `project_root` and
    /// updates every artifact row with the verified status.
    ///
    /// Clears stale artifact rows (and any artifact selection) if verification fails.
    pub fn verify_artifacts(
        &mut self,
        index: &ArtifactIndex,
        project_root: &Path,
    ) -> Result<ArtifactReport, String> {
        let report = match index.verify(project_root) {
            Ok(report) => report,
            Err(error) => {
                self.install_artifact_rows(Vec::new());
                self.last_status = Some(format!("artifact verification failed: {error}"));
                return Err(error);
            }
        };
        let issues: BTreeMap<&str, &ArtifactProblem> = report
            .issues
            .iter()
            .map(|issue| (issue.record.uri(), &issue.problem))
            .collect();
        let rows = index
            .records()
            .map(|record| match issues.get(record.uri()) {
                None => build_artifact_row(
                    record,
                    ArtifactDiskStatus::Present,
                    Some(record.bytes()),
                    true,
                ),
                Some(ArtifactProblem::Missing) => {
                    build_artifact_row(record, ArtifactDiskStatus::Missing, None, true)
                }
                Some(ArtifactProblem::Changed { bytes, .. }) => build_artifact_row(
                    record,
                    ArtifactDiskStatus::Changed {
                        expected_bytes: record.bytes(),
                        actual_bytes: *bytes,
                    },
                    Some(*bytes),
                    true,
                ),
                Some(ArtifactProblem::Unreadable(reason)) => build_artifact_row(
                    record,
                    ArtifactDiskStatus::Unreadable(reason.clone()),
                    None,
                    true,
                ),
            })
            .collect();
        self.install_artifact_rows(rows);
        self.last_status = Some(report.to_string());
        Ok(report)
    }

    /// Refreshes both background job rows and artifact rows.
    pub fn refresh(
        &mut self,
        pool: &BackgroundComputePool,
        index: &ArtifactIndex,
        project_root: Option<&Path>,
    ) {
        self.refresh_jobs(pool);
        self.refresh_artifacts(index, project_root);
        self.set_combined_status();
    }

    /// Refreshes both jobs and artifacts directly from `app`.
    ///
    /// Jobs are refreshed before loading the artifact index so an invalid
    /// artifact index does not skip job refresh.
    pub fn refresh_from_app(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        // A standalone renderer needs the owner's decision as well as the
        // worker snapshot. Release any handles retained from an older owner.
        for id in self.publications.keys() {
            self.cancel_tokens.remove(id);
            self.cancel_requested_ids.remove(id);
        }
        self.publications.clone_from(&app.jobs_panel.publications);
        for id in self.publications.keys() {
            if let Some(token) = app.jobs_panel.cancel_tokens.get(id) {
                self.cancel_tokens.insert(*id, token.clone());
            }
            if app.jobs_panel.cancel_requested_ids.contains(id) {
                self.cancel_requested_ids.insert(*id);
            }
        }
        self.refresh_owned(app)
    }

    /// Studio has temporarily moved its own panel out of the app for refresh.
    pub(crate) fn refresh_owned(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        self.set_background(app.background_ui_actions(), app.background_mesh_imports());
        self.refresh_jobs(&app.bg_pool);
        let index = app.artifact_index()?;
        let root: Option<PathBuf> = app.project_path().map(|p| {
            p.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        });
        self.refresh_artifacts(&index, root.as_deref());
        self.set_combined_status();
        Ok(())
    }

    /// Requests cancellation of `job_id` using any registered [`JobCancelToken`].
    ///
    /// Idempotent: returns `true` only the first time an active job is cancelled.
    /// Returns `false` if the job is already finished, already cancel-requested,
    /// or has no cancel token registered.
    pub fn cancel_job(&mut self, job_id: u64) -> bool {
        self.cancel_job_inner(job_id, None)
    }

    /// Requests cancellation of `job_id` via both any registered [`JobCancelToken`]
    /// and `pool`, refreshing job rows from `pool` afterward.
    ///
    /// Idempotent: returns `true` only the first time an active job is cancelled.
    pub fn cancel_job_in_pool(&mut self, job_id: u64, pool: &BackgroundComputePool) -> bool {
        self.cancel_job_inner(job_id, Some(pool))
    }

    /// Requests cancellation of the currently selected job via its registered token.
    pub fn cancel_selected(&mut self) -> bool {
        let Some(job_id) = self
            .selected_job_id()
            .filter(|_| self.active_tab == JobsPanelTab::Jobs)
        else {
            self.last_status = Some("no job selected".to_string());
            return false;
        };
        self.cancel_job(job_id)
    }

    /// Requests cancellation of the currently selected job via both its registered
    /// token and `pool`, refreshing job rows from `pool` afterward.
    pub fn cancel_selected_in_pool(&mut self, pool: &BackgroundComputePool) -> bool {
        let Some(job_id) = self
            .selected_job_id()
            .filter(|_| self.active_tab == JobsPanelTab::Jobs)
        else {
            self.last_status = Some("no job selected".to_string());
            return false;
        };
        self.cancel_job_in_pool(job_id, pool)
    }

    /// Returns aggregate counts across the current job rows.
    #[must_use]
    pub fn jobs_summary(&self) -> JobsSummary {
        let mut summary = JobsSummary {
            total: self.jobs.len(),
            ..JobsSummary::default()
        };
        for row in &self.jobs {
            if row.cancel_requested {
                summary.cancel_requested += 1;
            }
            if self.can_cancel(row) {
                summary.cancellable += 1;
            }
            match row.status {
                JobStatus::Running => summary.running += 1,
                JobStatus::Completed => summary.completed += 1,
                JobStatus::Failed(_) => summary.failed += 1,
                JobStatus::Cancelled => summary.cancelled += 1,
            }
        }
        summary
    }

    /// Returns aggregate counts and byte totals across the current artifact rows.
    #[must_use]
    pub fn artifacts_summary(&self) -> ArtifactsSummary {
        let mut summary = ArtifactsSummary {
            total: self.artifacts.len(),
            ..ArtifactsSummary::default()
        };
        for row in &self.artifacts {
            summary.total_indexed_bytes = summary
                .total_indexed_bytes
                .saturating_add(row.expected_bytes);
            if let Some(bytes) = row.disk_bytes {
                summary.total_disk_bytes = summary.total_disk_bytes.saturating_add(bytes);
            }
            match row.status {
                ArtifactDiskStatus::Present => summary.present += 1,
                ArtifactDiskStatus::Changed { .. } => summary.changed += 1,
                ArtifactDiskStatus::Missing => summary.missing += 1,
                ArtifactDiskStatus::Unreadable(_) => summary.unreadable += 1,
                ArtifactDiskStatus::Unresolved => summary.unresolved += 1,
            }
        }
        summary
    }

    fn install_artifact_rows(&mut self, rows: Vec<ArtifactRow>) {
        self.artifacts = rows;
        if let Some(PanelSelection::Artifact(ref selected_uri)) = self.selected
            && !self.artifacts.iter().any(|row| row.uri == *selected_uri)
        {
            self.selected = None;
        }
    }

    fn set_combined_status(&mut self) {
        let jobs = self.jobs_summary();
        let artifacts = self.artifacts_summary();
        self.last_status = Some(format!(
            "{} jobs ({} running), {} artifacts ({} missing)",
            jobs.total, jobs.running, artifacts.total, artifacts.missing
        ));
    }

    fn cancel_job_inner(&mut self, job_id: u64, pool: Option<&BackgroundComputePool>) -> bool {
        if let Some(p) = pool {
            self.refresh_jobs(p);
        }

        if let Some(row) = self.jobs.iter().find(|r| r.job_id == job_id)
            && row.status.is_terminal()
        {
            self.last_status = Some(format!("job #{job_id} already {}", row.status.as_str()));
            return false;
        }

        if self.job_phase(job_id) == Some(JobPhase::Publishing) {
            self.last_status = Some(format!("job #{job_id} is publishing"));
            return false;
        }
        if self.cancel_requested_ids.contains(&job_id) {
            self.last_status = Some(format!("cancel already requested for job #{job_id}"));
            return false;
        }

        let token_already_cancelled = self
            .cancel_tokens
            .get(&job_id)
            .is_some_and(JobCancelToken::is_cancelled);
        if token_already_cancelled {
            self.cancel_requested_ids.insert(job_id);
            if let Some(row) = self.jobs.iter_mut().find(|r| r.job_id == job_id) {
                row.cancel_requested = true;
            }
            self.last_status = Some(format!("cancel already requested for job #{job_id}"));
            return false;
        }

        if !self.publication_accepts_cancel(job_id) {
            self.last_status = Some(format!("job #{job_id} cannot be cancelled"));
            return false;
        }

        let pool_cancelled = if let Some(p) = pool {
            let accepted = p.request_cancel(job_id);
            if !accepted {
                self.refresh_jobs(p);
            }
            // A finished worker cannot acknowledge a pool request. Its
            // pending publication has a separate, still-effective token.
            if !accepted
                && !(matches!(
                    self.publications.get(&job_id),
                    Some(Publication::Pending(_))
                ) && self.job(job_id).is_some_and(|row| self.can_cancel(row)))
            {
                self.last_status = match self.job(job_id) {
                    Some(row) if row.status.is_terminal() => {
                        Some(format!("job #{job_id} already {}", row.status.as_str()))
                    }
                    Some(_) => Some(format!("job #{job_id} cannot be cancelled")),
                    None => Some(format!("job #{job_id} not found")),
                };
                return false;
            }
            accepted
        } else {
            false
        };

        let token_cancelled = self
            .cancel_tokens
            .get(&job_id)
            .is_some_and(JobCancelToken::cancel);

        if !token_cancelled && !pool_cancelled {
            self.last_status = if self.job(job_id).is_some() {
                Some(format!("job #{job_id} cannot be cancelled"))
            } else {
                Some(format!("job #{job_id} not found"))
            };
            return false;
        }

        self.cancel_requested_ids.insert(job_id);
        if let Some(row) = self.jobs.iter_mut().find(|r| r.job_id == job_id) {
            row.cancel_requested = true;
        }
        if let Some(p) = pool {
            self.refresh_jobs(p);
        }
        self.last_status = Some(
            if self.job_phase(job_id) == Some(JobPhase::Cancelling)
                && !self.publications.contains_key(&job_id)
            {
                // An ordinary worker can ignore a request and complete normally.
                format!("cancel requested for job #{job_id}")
            } else {
                Self::cancellation_receipt(job_id)
            },
        );
        true
    }
}

fn normalize_progress(progress: f32) -> f32 {
    if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn classify_job_status(info: &BackgroundJobInfo) -> JobStatus {
    if !info.completed {
        return JobStatus::Running;
    }
    if is_cancelled_summary(&info.summary) {
        return JobStatus::Cancelled;
    }
    if info.succeeded {
        JobStatus::Completed
    } else {
        let message = if info.summary.trim().is_empty() {
            "failed".to_string()
        } else {
            info.summary.clone()
        };
        JobStatus::Failed(message)
    }
}

fn is_cancelled_summary(summary: &str) -> bool {
    let trimmed = summary.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix("error: ").unwrap_or(&trimmed);
    const EXACT_FORMS: &[&str] = &[
        "cancelled",
        "canceled",
        "export cancelled",
        "export canceled",
        "job cancelled",
        "job canceled",
        "bridge job cancelled before commit",
        "model command cancelled",
    ];
    EXACT_FORMS.contains(&stripped)
        || stripped.starts_with("cancelled:")
        || stripped.starts_with("canceled:")
        || stripped.starts_with("export cancelled:")
        || stripped.starts_with("export canceled:")
        || stripped.starts_with("job cancelled:")
        || stripped.starts_with("job canceled:")
}

fn artifact_kind(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .map_or_else(|| "file".to_string(), str::to_ascii_lowercase)
}

fn build_artifact_row(
    record: &ArtifactRecord,
    status: ArtifactDiskStatus,
    disk_bytes: Option<u64>,
    verified_hash: bool,
) -> ArtifactRow {
    ArtifactRow {
        uri: record.uri().to_owned(),
        path: record.path().to_owned(),
        kind: artifact_kind(record.path()),
        expected_bytes: record.bytes(),
        disk_bytes,
        sha256: record.sha256().to_owned(),
        status,
        verified_hash,
    }
}

fn resolve_artifacts_metadata(index: &ArtifactIndex, project_root: &Path) -> Vec<ArtifactRow> {
    if index.is_empty() {
        return Vec::new();
    }
    let canon_root = match project_root.canonical() {
        Ok(root) => root,
        Err(error) => {
            let status = match error.kind() {
                ErrorKind::NotFound | ErrorKind::NotADirectory => ArtifactDiskStatus::Missing,
                _ => ArtifactDiskStatus::Unreadable(format!(
                    "project folder {}: {error}",
                    project_root.display()
                )),
            };
            return index
                .records()
                .map(|record| build_artifact_row(record, status.clone(), None, false))
                .collect();
        }
    };

    index
        .records()
        .map(|record| {
            let (status, disk_bytes) = inspect_artifact_metadata(&canon_root, record);
            build_artifact_row(record, status, disk_bytes, false)
        })
        .collect()
}

fn inspect_artifact_metadata(
    root: &Path,
    record: &ArtifactRecord,
) -> (ArtifactDiskStatus, Option<u64>) {
    let resolved = match resolve_under_root(root, artifact_index::DOC_KEY, record.path()) {
        Ok(path) => path,
        Err(error) => return (ArtifactDiskStatus::Unreadable(error.to_string()), None),
    };
    match fs::metadata(&resolved) {
        Ok(meta) if meta.is_file() => {
            let actual_bytes = meta.len();
            if actual_bytes == record.bytes() {
                (ArtifactDiskStatus::Present, Some(actual_bytes))
            } else {
                (
                    ArtifactDiskStatus::Changed {
                        expected_bytes: record.bytes(),
                        actual_bytes,
                    },
                    Some(actual_bytes),
                )
            }
        }
        Ok(_) => (
            ArtifactDiskStatus::Unreadable("not a regular file".to_string()),
            None,
        ),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            (ArtifactDiskStatus::Missing, None)
        }
        Err(error) => (ArtifactDiskStatus::Unreadable(error.to_string()), None),
    }
}
