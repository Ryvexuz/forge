//! Decoupled background compute & offline render worker pool.
//!
//! Worker handles own `Arc`-shared state only and never borrow `Win32Window` (`HWND`)
//! or `SurfacePresenter`, so jobs survive minimizing or closing the viewport window cleanly.
//!
//! # Hardening guarantees
//! - **Bounded concurrency & FIFO queueing:** at most `max_concurrent` worker threads
//!   execute simultaneously (default: [`DEFAULT_MAX_CONCURRENT_JOBS`]). Excess jobs are
//!   queued in strict FIFO order and started as running slots finish.
//! - **Panic capture:** every job closure runs inside
//!   `std::panic::catch_unwind(std::panic::AssertUnwindSafe(...))` so a panic transitions
//!   the job cleanly to a failed state with a descriptive panic message and releases its
//!   concurrency slot.
//! - **Bounded finished-job history:** completed jobs retained in the pool are
//!   automatically pruned in oldest-finished-first order once their count exceeds
//!   `max_finished_jobs` (default: [`DEFAULT_MAX_FINISHED_JOBS`]), while all running and
//!   queued jobs remain visible. Callers can also prune explicitly via
//!   [`BackgroundComputePool::prune_finished`] or
//!   [`BackgroundComputePool::prune_finished_to`].
//! - **Cancel-on-drop policy:** dropping [`BackgroundComputePool`] immediately cancels
//!   all non-taken queued jobs (they never start) and signals cooperative cancellation
//!   (`ctx.is_cancelled() == true`) to all non-taken running jobs without blocking drop
//!   (call [`BackgroundComputePool::join_all`] first if synchronous draining is desired).
//!   Jobs detached beforehand via [`BackgroundComputePool::take_job`] — whether already
//!   running or still queued — are **not** cancelled and continue to completion cleanly
//!   even after the pool or window is dropped.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;

use editor_shell::viewport_state::BackgroundJobInfo;

/// Default maximum number of concurrently executing background worker threads.
pub const DEFAULT_MAX_CONCURRENT_JOBS: usize = 4;

/// Default maximum number of finished job records retained in pool history.
pub const DEFAULT_MAX_FINISHED_JOBS: usize = 64;

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

type JobWork = Box<dyn FnOnce(BackgroundJobContext) -> Result<String, String> + Send + 'static>;

/// A worker result, independent of cancellation requests and any later host
/// publication. A running closure can return success or failure after a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundJobOutcome {
    Succeeded,
    Failed,
    Panicked,
    /// Removed without starting the closure.
    Cancelled,
}

/// Worker phase. No interpretation of the free-form status summary is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundJobPhase {
    Queued,
    Running,
    Finished(BackgroundJobOutcome),
}

/// A coherent progress and phase sample for Studio's jobs panel.
pub(crate) struct JobSnapshot {
    pub(crate) info: BackgroundJobInfo,
    pub(crate) phase: BackgroundJobPhase,
    pub(crate) cancellation_requested: bool,
}

/// Read-only worker status retained across pruning, detachment and pool drop.
/// The observer holds neither the closure nor a reference to the pool.
#[derive(Clone)]
pub struct BackgroundJobObserver {
    shared: Arc<JobShared>,
}

impl BackgroundJobObserver {
    pub(crate) fn snapshot(&self) -> JobSnapshot {
        self.shared.snapshot()
    }

    #[must_use]
    pub fn job_id(&self) -> u64 {
        self.shared.id
    }

    #[must_use]
    pub fn phase(&self) -> BackgroundJobPhase {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase
    }

    #[must_use]
    pub fn cancellation_requested(&self) -> bool {
        self.shared.cancel_flag.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn info(&self) -> BackgroundJobInfo {
        self.shared.info()
    }
}

#[derive(Debug, Clone)]
struct JobProgressState {
    progress: f32,
    phase: BackgroundJobPhase,
    summary: String,
}

impl JobProgressState {
    fn completed(&self) -> bool {
        matches!(self.phase, BackgroundJobPhase::Finished(_))
    }

    fn succeeded(&self) -> bool {
        self.phase == BackgroundJobPhase::Finished(BackgroundJobOutcome::Succeeded)
    }
}

struct JobShared {
    id: u64,
    label: String,
    cancel_flag: AtomicBool,
    state: Mutex<JobProgressState>,
    done_cv: Condvar,
}

impl JobShared {
    fn new(id: u64, label: String, phase: BackgroundJobPhase) -> Self {
        Self {
            id,
            label,
            cancel_flag: AtomicBool::new(false),
            state: Mutex::new(JobProgressState {
                progress: 0.0,
                phase,
                summary: match phase {
                    BackgroundJobPhase::Queued => "queued",
                    BackgroundJobPhase::Running => "running",
                    BackgroundJobPhase::Finished(_) => unreachable!("new worker is not finished"),
                }
                .to_string(),
            }),
            done_cv: Condvar::new(),
        }
    }

    fn info(&self) -> BackgroundJobInfo {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.info_from(&st)
    }

    fn snapshot(&self) -> JobSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        JobSnapshot {
            info: self.info_from(&st),
            phase: st.phase,
            cancellation_requested: self.cancel_flag.load(Ordering::SeqCst),
        }
    }

    fn info_from(&self, st: &JobProgressState) -> BackgroundJobInfo {
        BackgroundJobInfo {
            job_id: self.id,
            label: self.label.clone(),
            progress: st.progress,
            completed: st.completed(),
            succeeded: st.succeeded(),
            summary: st.summary.clone(),
        }
    }

    fn is_finished(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completed()
    }

    fn wait(&self) -> BackgroundJobInfo {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !st.completed() {
            st = self.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        self.info_from(&st)
    }

    fn mark_finished(&self, result: BackgroundJobOutcome, summary: String) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.progress = 1.0;
        st.phase = BackgroundJobPhase::Finished(result);
        st.summary = summary;
    }

    fn mark_running(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.completed() {
            st.phase = BackgroundJobPhase::Running;
            st.summary = "running".to_string();
        }
    }
}

struct PoolJobEntry {
    shared: Arc<JobShared>,
    finished_seq: Option<u64>,
}

struct RunnableJob {
    shared: Arc<JobShared>,
    work: JobWork,
    detached: bool,
}

/// Only a real window has a process-exit waiter. Every worker holds the
/// pool until after its closure, result ownership and final callbacks unwind.
pub(crate) type WindowLifetime = std::sync::mpsc::Sender<std::convert::Infallible>;

struct PoolInner {
    window: Option<WindowLifetime>,
    max_concurrent: usize,
    max_finished_jobs: usize,
    running_workers: usize,
    next_finished_seq: u64,
    jobs: Vec<PoolJobEntry>,
    queue: VecDeque<RunnableJob>,
}

impl PoolInner {
    fn next_finished_seq(&mut self) -> u64 {
        self.next_finished_seq = self.next_finished_seq.saturating_add(1);
        self.next_finished_seq
    }

    fn record_finished(&mut self, job_id: u64) {
        let seq = self.next_finished_seq();
        if let Some(entry) = self.jobs.iter_mut().find(|e| e.shared.id == job_id) {
            entry.finished_seq = Some(seq);
        }
        self.prune_finished_to(self.max_finished_jobs);
    }

    fn prune_finished_to(&mut self, max_keep: usize) -> usize {
        let finished_count = self
            .jobs
            .iter()
            .filter(|e| e.finished_seq.is_some())
            .count();
        if finished_count <= max_keep {
            return 0;
        }
        if max_keep == 0 {
            let before = self.jobs.len();
            self.jobs.retain(|e| e.finished_seq.is_none());
            return before - self.jobs.len();
        }
        let to_remove = finished_count - max_keep;
        let mut seqs: Vec<u64> = self.jobs.iter().filter_map(|e| e.finished_seq).collect();
        seqs.sort_unstable();
        let cutoff = seqs[to_remove - 1];
        let before = self.jobs.len();
        self.jobs
            .retain(|e| e.finished_seq.is_none_or(|seq| seq > cutoff));
        before - self.jobs.len()
    }
}

struct JobOutcome {
    result: BackgroundJobOutcome,
    summary: String,
}

fn panic_payload_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn execute_job(shared: &Arc<JobShared>, work: JobWork) -> JobOutcome {
    let ctx = BackgroundJobContext {
        shared: Arc::clone(shared),
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || work(ctx))) {
        Ok(Ok(summary)) => JobOutcome {
            result: BackgroundJobOutcome::Succeeded,
            summary,
        },
        Ok(Err(err)) => JobOutcome {
            result: BackgroundJobOutcome::Failed,
            summary: format!("error: {err}"),
        },
        Err(payload) => JobOutcome {
            result: BackgroundJobOutcome::Panicked,
            summary: format!("panic: {}", panic_payload_message(payload)),
        },
    }
}

fn pop_next_runnable(
    inner: &mut PoolInner,
    cancelled_queued: &mut Vec<(Arc<JobShared>, JobWork)>,
) -> Option<RunnableJob> {
    if inner.running_workers > inner.max_concurrent {
        return None;
    }
    while let Some(candidate) = inner.queue.pop_front() {
        if candidate.shared.cancel_flag.load(Ordering::SeqCst) {
            inner.record_finished(candidate.shared.id);
            candidate
                .shared
                .mark_finished(BackgroundJobOutcome::Cancelled, "cancelled".to_string());
            cancelled_queued.push((candidate.shared, candidate.work));
            continue;
        }
        candidate.shared.mark_running();
        return Some(candidate);
    }
    None
}

fn drop_and_notify_cancelled(cancelled: Vec<(Arc<JobShared>, JobWork)>) {
    for (shared, work) in cancelled {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(work)));
        shared.done_cv.notify_all();
    }
}

fn claim_first_job(pool: &Arc<Mutex<PoolInner>>) -> Option<RunnableJob> {
    let mut cancelled_queued = Vec::new();
    let next = {
        let mut inner = pool.lock().unwrap_or_else(|e| e.into_inner());
        let job = pop_next_runnable(&mut inner, &mut cancelled_queued);
        if job.is_none() {
            inner.running_workers = inner.running_workers.saturating_sub(1);
        }
        job
    };
    drop_and_notify_cancelled(cancelled_queued);
    next
}

fn finish_and_claim_next(
    pool: &Arc<Mutex<PoolInner>>,
    finished: &Arc<JobShared>,
    outcome: JobOutcome,
) -> Option<RunnableJob> {
    let mut cancelled_queued = Vec::new();
    let next = {
        let mut inner = pool.lock().unwrap_or_else(|e| e.into_inner());
        inner.record_finished(finished.id);
        let next_job = pop_next_runnable(&mut inner, &mut cancelled_queued);
        if next_job.is_none() {
            inner.running_workers = inner.running_workers.saturating_sub(1);
        }
        finished.mark_finished(outcome.result, outcome.summary);
        next_job
    };
    drop_and_notify_cancelled(cancelled_queued);
    next
}

fn worker_loop(pool: Arc<Mutex<PoolInner>>, first: Option<RunnableJob>) {
    let mut current = match first {
        Some(job) => job,
        None => match claim_first_job(&pool) {
            Some(job) => job,
            None => return,
        },
    };
    loop {
        let outcome = execute_job(&current.shared, current.work);
        let next = finish_and_claim_next(&pool, &current.shared, outcome);
        current.shared.done_cv.notify_all();
        match next {
            Some(job) => current = job,
            None => break,
        }
    }
}

/// Handle to a decoupled background render/simulation/cache job.
///
/// Obtained via [`BackgroundComputePool::take_job`]. A taken job is detached from
/// the pool's cancel-on-drop policy and continues to completion even if the pool or
/// viewport window is dropped.
pub struct BackgroundJobHandle {
    pub id: u64,
    pub label: String,
    shared: Arc<JobShared>,
    pool: Weak<Mutex<PoolInner>>,
}

impl BackgroundJobHandle {
    /// Observe completion without taking ownership of the handle.
    #[must_use]
    pub fn observer(&self) -> BackgroundJobObserver {
        BackgroundJobObserver {
            shared: Arc::clone(&self.shared),
        }
    }

    #[must_use]
    pub fn info(&self) -> BackgroundJobInfo {
        self.shared.info()
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.shared.is_finished()
    }

    /// Signals cancellation for this job.
    ///
    /// If the job is still queued (not yet started), it is immediately removed from
    /// the queue and marked cancelled without invoking its closure. If it is already
    /// running, `ctx.is_cancelled()` becomes `true`.
    pub fn request_cancel(&self) {
        self.shared.cancel_flag.store(true, Ordering::SeqCst);
        let mut cancelled_work: Option<JobWork> = None;
        if let Some(pool) = self.pool.upgrade() {
            let mut inner = pool.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = inner.queue.iter().position(|q| q.shared.id == self.id) {
                let job = inner.queue.remove(pos).expect("valid queue index");
                job.shared
                    .mark_finished(BackgroundJobOutcome::Cancelled, "cancelled".to_string());
                cancelled_work = Some(job.work);
            }
        }
        if let Some(work) = cancelled_work {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(work)));
            self.shared.done_cv.notify_all();
        }
    }

    /// Waits for the background worker to complete, returning its final status info.
    pub fn wait(self) -> BackgroundJobInfo {
        self.shared.wait()
    }
}

/// Context passed into background worker closures for reporting progress & checking cancellation.
#[derive(Clone)]
pub struct BackgroundJobContext {
    shared: Arc<JobShared>,
}

impl BackgroundJobContext {
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.shared.cancel_flag.load(Ordering::Relaxed)
    }

    pub fn set_progress(&self, progress: f32, summary: impl Into<String>) {
        let summary = summary.into();
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        // A cloned context can outlive the closure that received it.
        if st.completed() {
            return;
        }
        if progress.is_finite() {
            st.progress = progress.clamp(0.0, 1.0);
        }
        st.summary = summary;
    }
}

/// Bounded worker pool managing decoupled OS background jobs that outlive viewport
/// window minimization/closure.
///
/// # Drop policy
/// Dropping the pool immediately cancels all non-taken queued jobs (dropping their
/// closures without executing them) and sets the cancellation flag on all non-taken
/// running jobs without blocking. Jobs detached via [`Self::take_job`] before drop
/// are unaffected and continue to run to completion.
pub struct BackgroundComputePool {
    inner: Arc<Mutex<PoolInner>>,
}

impl Default for BackgroundComputePool {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundComputePool {
    /// Creates a pool with default limits ([`DEFAULT_MAX_CONCURRENT_JOBS`] concurrent
    /// workers and [`DEFAULT_MAX_FINISHED_JOBS`] retained finished job records).
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_CONCURRENT_JOBS, DEFAULT_MAX_FINISHED_JOBS)
    }

    /// Creates a pool with the specified concurrency cap (clamped to at least 1) and
    /// the default finished-job retention limit ([`DEFAULT_MAX_FINISHED_JOBS`]).
    #[must_use]
    pub fn with_max_concurrent(max_concurrent: usize) -> Self {
        Self::with_limits(max_concurrent, DEFAULT_MAX_FINISHED_JOBS)
    }

    /// Creates a pool with explicit concurrency cap (clamped to at least 1) and
    /// maximum retained finished-job history count.
    #[must_use]
    pub fn with_limits(max_concurrent: usize, max_finished_jobs: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner {
                window: None,
                max_concurrent: max_concurrent.max(1),
                max_finished_jobs,
                running_workers: 0,
                next_finished_seq: 0,
                jobs: Vec::new(),
                queue: VecDeque::new(),
            })),
        }
    }

    pub(crate) fn attach_window(&mut self, window: WindowLifetime) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).window = Some(window);
    }

    /// Project replacement cancels the old pool without waiting on writes.
    /// Both pools belong to the same window until their last worker exits.
    pub(crate) fn inherit_window(&mut self, previous: &Self) {
        let window = previous
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window
            .clone();
        if let Some(window) = window {
            self.attach_window(window);
        }
    }

    /// Returns the maximum number of concurrently executing worker threads.
    #[must_use]
    pub fn max_concurrent(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_concurrent
    }

    /// Updates the concurrency cap (clamped to at least 1). If the cap increases while
    /// jobs are queued, additional workers are spawned immediately up to the new cap.
    pub fn set_max_concurrent(&mut self, max_concurrent: usize) {
        let max_concurrent = max_concurrent.max(1);
        loop {
            let should_spawn = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.max_concurrent = max_concurrent;
                if inner.running_workers < inner.max_concurrent && !inner.queue.is_empty() {
                    inner.running_workers += 1;
                    true
                } else {
                    false
                }
            };
            if !should_spawn {
                break;
            }
            let pool_ref = Arc::clone(&self.inner);
            let spawn_res = thread::Builder::new()
                .name("bs-bg-worker".to_string())
                .spawn(move || worker_loop(pool_ref, None));
            if spawn_res.is_err() {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.running_workers = inner.running_workers.saturating_sub(1);
                break;
            }
        }
    }

    /// Returns the maximum number of finished job records retained in pool history.
    #[must_use]
    pub fn max_finished_jobs(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_finished_jobs
    }

    /// Updates the finished-job retention limit and immediately prunes excess finished records.
    pub fn set_max_finished_jobs(&mut self, max_finished_jobs: usize) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.max_finished_jobs = max_finished_jobs;
        inner.prune_finished_to(max_finished_jobs);
    }

    /// Submits a decoupled background job, returning its [`BackgroundJobHandle`] ID.
    ///
    /// If a concurrency slot is available, a worker thread starts the job immediately;
    /// otherwise the job is queued in FIFO order and started as soon as a slot frees up.
    pub fn spawn_job<F>(&mut self, label: impl Into<String>, work: F) -> Result<u64, String>
    where
        F: FnOnce(BackgroundJobContext) -> Result<String, String> + Send + 'static,
    {
        self.spawn_observed_job(label, work)
            .map(|observer| observer.job_id())
    }

    /// Submit using the same FIFO and limits as [`Self::spawn_job`]. The
    /// returned observer works even for fast jobs with zero history retention.
    pub fn spawn_observed_job<F>(
        &mut self,
        label: impl Into<String>,
        work: F,
    ) -> Result<BackgroundJobObserver, String>
    where
        F: FnOnce(BackgroundJobContext) -> Result<String, String> + Send + 'static,
    {
        let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
        let label = label.into();

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let max_finished = inner.max_finished_jobs;
        inner.prune_finished_to(max_finished);

        let run = inner.running_workers < inner.max_concurrent;
        let phase = if run {
            BackgroundJobPhase::Running
        } else {
            BackgroundJobPhase::Queued
        };
        let shared = Arc::new(JobShared::new(id, label, phase));
        let observer = BackgroundJobObserver {
            shared: Arc::clone(&shared),
        };
        inner.jobs.push(PoolJobEntry {
            shared: Arc::clone(&shared),
            finished_seq: None,
        });
        let runnable = RunnableJob {
            shared,
            work: Box::new(work),
            detached: false,
        };
        if run {
            inner.running_workers += 1;
            drop(inner);

            let pool_ref = Arc::clone(&self.inner);
            let spawn_res = thread::Builder::new()
                .name(format!("bs-bg-job-{id}"))
                .spawn(move || worker_loop(pool_ref, Some(runnable)));

            if let Err(err) = spawn_res {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.running_workers = inner.running_workers.saturating_sub(1);
                inner.jobs.retain(|e| e.shared.id != id);
                return Err(format!(
                    "failed to spawn background job '{}': {err}",
                    observer.shared.label
                ));
            }
        } else {
            inner.queue.push_back(runnable);
        }
        Ok(observer)
    }

    /// Requests cancellation of a pool-owned job by ID.
    ///
    /// Returns `true` if the job was found and still active (running or queued).
    /// Queued jobs are cancelled immediately and never start; running jobs observe
    /// `ctx.is_cancelled() == true`.
    pub fn request_cancel(&self, id: u64) -> bool {
        let mut cancelled_queued: Option<(Arc<JobShared>, JobWork)> = None;
        let found = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = inner.jobs.iter().find(|e| e.shared.id == id) else {
                return false;
            };
            if entry.finished_seq.is_some() {
                return false;
            }
            entry.shared.cancel_flag.store(true, Ordering::SeqCst);
            if let Some(pos) = inner.queue.iter().position(|q| q.shared.id == id) {
                let job = inner.queue.remove(pos).expect("valid queue index");
                inner.record_finished(id);
                job.shared
                    .mark_finished(BackgroundJobOutcome::Cancelled, "cancelled".to_string());
                cancelled_queued = Some((job.shared, job.work));
            }
            true
        };
        if let Some((shared, work)) = cancelled_queued {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(work)));
            shared.done_cv.notify_all();
        }
        found
    }

    /// Number of pool-owned jobs that have not yet completed (running + queued).
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .iter()
            .filter(|e| e.finished_seq.is_none())
            .count()
    }

    /// Number of worker slots currently executing jobs (including detached jobs still
    /// running on this pool's workers).
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running_workers
    }

    /// Number of jobs currently waiting in the FIFO queue for an execution slot.
    #[must_use]
    pub fn queued_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .len()
    }

    /// Number of completed job records currently retained in the pool's history.
    #[must_use]
    pub fn finished_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .iter()
            .filter(|e| e.finished_seq.is_some())
            .count()
    }

    /// Total number of job records currently tracked by the pool (active + retained finished).
    #[must_use]
    pub fn total_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .len()
    }

    /// Observe a retained record without taking it out of the pool.
    #[must_use]
    pub fn observe(&self, id: u64) -> Option<BackgroundJobObserver> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .jobs
            .iter()
            .find(|entry| entry.shared.id == id)
            .map(|entry| BackgroundJobObserver {
                shared: Arc::clone(&entry.shared),
            })
    }

    #[must_use]
    pub fn job_info(&self, id: u64) -> Option<BackgroundJobInfo> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .jobs
            .iter()
            .find(|e| e.shared.id == id)
            .map(|e| e.shared.info())
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<BackgroundJobInfo> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.jobs.iter().map(|e| e.shared.info()).collect()
    }

    pub(crate) fn snapshot_with_phases(&self) -> Vec<JobSnapshot> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .jobs
            .iter()
            .map(|entry| entry.shared.snapshot())
            .collect()
    }

    /// Removes all finished job records from pool history while preserving all running
    /// and queued jobs. Returns the number of pruned records.
    pub fn prune_finished(&mut self) -> usize {
        self.prune_finished_to(0)
    }

    /// Prunes the oldest finished job records so at most `max_keep` finished records
    /// remain, while preserving all running and queued jobs. Returns the number pruned.
    pub fn prune_finished_to(&mut self, max_keep: usize) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.prune_finished_to(max_keep)
    }

    /// Takes ownership of a job handle (for example before dropping the pool or closing
    /// the viewport window) so the caller can wait on it.
    ///
    /// A taken job is detached from the pool's cancel-on-drop policy and runs to
    /// completion cleanly even if the pool is subsequently dropped.
    pub fn take_job(&mut self, id: u64) -> Option<BackgroundJobHandle> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = inner.jobs.iter().position(|e| e.shared.id == id)?;
        let entry = inner.jobs.remove(idx);
        if let Some(queued) = inner.queue.iter_mut().find(|q| q.shared.id == id) {
            queued.detached = true;
        }
        Some(BackgroundJobHandle {
            id: entry.shared.id,
            label: entry.shared.label.clone(),
            shared: entry.shared,
            pool: Arc::downgrade(&self.inner),
        })
    }

    /// Waits for all remaining pool-owned background jobs to finish cleanly.
    pub fn join_all(&mut self) -> Vec<BackgroundJobInfo> {
        let entries = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for queued in &mut inner.queue {
                queued.detached = true;
            }
            std::mem::take(&mut inner.jobs)
        };
        entries.into_iter().map(|e| e.shared.wait()).collect()
    }
}

impl Drop for BackgroundComputePool {
    fn drop(&mut self) {
        let mut cancelled_queued: Vec<(Arc<JobShared>, JobWork)> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

            // Cancel all non-taken queued jobs immediately so they never start.
            // Detached (`take_job`) jobs remain in the queue to run to completion.
            let mut remaining = VecDeque::with_capacity(inner.queue.len());
            while let Some(job) = inner.queue.pop_front() {
                if job.detached {
                    remaining.push_back(job);
                } else {
                    job.shared.cancel_flag.store(true, Ordering::SeqCst);
                    job.shared.mark_finished(
                        BackgroundJobOutcome::Cancelled,
                        "cancelled: pool dropped".to_string(),
                    );
                    cancelled_queued.push((job.shared, job.work));
                }
            }
            inner.queue = remaining;

            // Signal cooperative cancellation to all non-taken running jobs.
            // Taken jobs were removed from `inner.jobs` and are not cancelled.
            for entry in &inner.jobs {
                if entry.finished_seq.is_none() {
                    entry.shared.cancel_flag.store(true, Ordering::SeqCst);
                }
            }
            inner.jobs.clear();
        }

        drop_and_notify_cancelled(cancelled_queued);
    }
}
