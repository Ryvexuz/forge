//! Runs bridges as background jobs against an isolated worker [`AssetDb`] and
//! merges their records, dependencies and provenance on the main thread.
//!
//! Each spawned [`BridgeJob`] executes its bridge closure on
//! [`BackgroundComputePool`] against a fresh private [`AssetDb::new`]. Nothing
//! touches the caller's target [`AssetDb`] while the worker runs. On the main
//! thread, [`BridgeJob::poll_commit`], [`BridgeJob::wait_and_commit`] or
//! [`BridgeJob::wait_and_commit_timeout`] merges the worker database into the
//! target via [`crate::asset_merge::merge_asset_db`] **only** when the worker
//! succeeded and cancellation was not requested prior to commit. Jobs that
//! supply complete output ancestry can opt into [`BridgeJob::spawn_derived`]
//! to replace only their selected records against a dispatch snapshot.
//!
//! Cancellation works at every stage before commit:
//! - while queued in the pool (closure is dropped without executing),
//! - while running (cooperative [`BridgeJobContext::is_cancelled`] becomes
//!   `true`, and any completed worker database is discarded instead of stored),
//! - after the worker finishes but before commit is called (cancel-before-commit
//!   discards the staged worker database immediately and merges nothing).
//!
//! Failure, worker panic, cancellation or merge failure (such as a dependency
//! cycle with existing target edges) discards private worker state and leaves
//! the target [`AssetDb`] completely untouched.

use std::any::Any;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use asset_db::{AssetDb, AssetDbError, AssetId};

use crate::asset_merge::{AssetIdMap, merge_asset_db, merge_worker_assets};
use crate::background_jobs::{BackgroundComputePool, BackgroundJobContext, BackgroundJobObserver};

/// The bridge's private result and its transfer to the supplied database.
/// Merged does not mean a host action published files or installed a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeJobPhase {
    /// Use [`BridgeJobObserver::worker`] to distinguish queued from running.
    Pending,
    /// The worker supplied an output. It can still be cancelled.
    Ready,
    Merging,
    Merged,
    Cancelled,
    Failed,
    Panicked,
    MergeFailed,
}

/// Only status is shared. Keeping an observer after drop or commit cannot
/// retain a closure, staged output, input snapshot or worker database.
#[derive(Clone)]
pub struct BridgeJobObserver {
    worker: BackgroundJobObserver,
    phase: Arc<Mutex<BridgeJobPhase>>,
    cancelled: Arc<AtomicBool>,
}

impl BridgeJobObserver {
    #[must_use]
    pub fn worker(&self) -> &BackgroundJobObserver {
        &self.worker
    }

    #[must_use]
    pub fn phase(&self) -> BridgeJobPhase {
        let phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        // A pool request may land after readiness but before the worker returns
        // from a completion hook. It still prevents a not-yet-claimed merge.
        if *phase == BridgeJobPhase::Ready && self.worker.cancellation_requested() {
            BridgeJobPhase::Cancelled
        } else {
            *phase
        }
    }

    #[must_use]
    pub fn cancellation_requested(&self) -> bool {
        let phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        match *phase {
            BridgeJobPhase::Cancelled => true,
            BridgeJobPhase::Pending | BridgeJobPhase::Ready => {
                self.cancelled.load(Ordering::SeqCst) || self.worker.cancellation_requested()
            }
            _ => false,
        }
    }
}

/// Outcome returned when a background bridge job succeeds and its worker
/// [`AssetDb`] has been merged into the main-thread target [`AssetDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeJobCommit<T> {
    /// Job identifier assigned by [`BackgroundComputePool`].
    pub job_id: u64,
    /// Value returned by the bridge closure.
    pub output: T,
    /// Mapping from worker-local [`AssetId`]s to committed target [`AssetId`]s.
    pub id_map: AssetIdMap,
}

impl<T> BridgeJobCommit<T> {
    /// Translates a worker-local [`AssetId`] to the corresponding committed
    /// [`AssetId`] in the target [`AssetDb`].
    #[allow(dead_code)]
    #[must_use]
    pub fn remap_id(&self, worker_id: AssetId) -> Option<AssetId> {
        self.id_map.get(&worker_id).copied()
    }
}

/// Fail-closed error returned when spawning or committing a [`BridgeJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeJobError<E> {
    /// Submitting the job to [`BackgroundComputePool`] failed.
    Spawn(String),
    /// The job was cancelled before its worker [`AssetDb`] was committed.
    Cancelled,
    /// The bridge closure returned an error.
    Bridge(E),
    /// The worker panicked while executing the bridge closure.
    Panicked(String),
    /// Merging the worker [`AssetDb`] into the target [`AssetDb`] failed; the
    /// target database was left untouched.
    Merge(AssetDbError),
    /// Commit was attempted on a [`BridgeJob`] that was already consumed.
    AlreadyConsumed,
}

impl<E: fmt::Display> fmt::Display for BridgeJobError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(msg) => write!(f, "failed to spawn bridge job: {msg}"),
            Self::Cancelled => f.write_str("bridge job cancelled before commit"),
            Self::Bridge(err) => write!(f, "bridge execution failed: {err}"),
            Self::Panicked(msg) => write!(f, "bridge worker panicked: {msg}"),
            Self::Merge(err) => write!(f, "failed to merge worker AssetDb: {err}"),
            Self::AlreadyConsumed => f.write_str("bridge job was already consumed"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for BridgeJobError<E> {}

/// Context passed into bridge closures started via
/// [`BridgeJob::spawn_with_context`].
pub struct BridgeJobContext<'a> {
    pool_ctx: &'a BackgroundJobContext,
    cancelled: &'a AtomicBool,
}

impl BridgeJobContext<'_> {
    /// Returns `true` when cancellation has been requested via
    /// [`BridgeJob::cancel`], [`BridgeJob::cancel_in_pool`],
    /// [`BridgeCancelToken::cancel`], [`BackgroundComputePool::request_cancel`]
    /// or pool drop.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || self.pool_ctx.is_cancelled()
    }

    /// Reports normalized `[0.0, 1.0]` progress and a status summary to the
    /// background compute pool.
    pub fn set_progress(&self, progress: f32, summary: impl Into<String>) {
        self.pool_ctx.set_progress(progress, summary);
    }
}

/// Cloneable, thread-safe cancellation handle for a [`BridgeJob`].
///
/// Calling [`Self::cancel`] prevents the job's worker [`AssetDb`] from ever
/// being merged into the target database and immediately drops any uncommitted
/// worker database already staged for commit.
#[derive(Clone)]
pub struct BridgeCancelToken {
    observer: BridgeJobObserver,
    cancel_fn: Arc<dyn Fn() + Send + Sync>,
}

impl BridgeCancelToken {
    /// Requests cancellation before commit and discards any staged worker state.
    pub fn cancel(&self) {
        (self.cancel_fn)();
    }

    /// Returns `true` if cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.observer.cancellation_requested()
    }
}

impl fmt::Debug for BridgeCancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeCancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

struct DerivedMerge {
    base: AssetDb,
    outputs: Vec<AssetId>,
}

enum WorkerOutcome<T, E> {
    Ready {
        output: T,
        worker_db: AssetDb,
        // Only derived jobs need a second database. Ordinary outcomes should
        // not reserve inline space for its base revision and output list.
        derived: Option<Box<DerivedMerge>>,
    },
    Failed(E),
    Cancelled,
    Panicked(String),
}

type FinishHook = Box<dyn FnOnce() + Send>;

struct SharedInner<T, E> {
    outcome: Option<WorkerOutcome<T, E>>,
    /// The owner took the outcome. A concurrent token must not change it now.
    claimed: bool,
    /// Called once, right after `outcome` is first set.
    on_finished: Option<FinishHook>,
}

struct SharedState<T, E> {
    phase: Arc<Mutex<BridgeJobPhase>>,
    cancelled: Arc<AtomicBool>,
    inner: Mutex<SharedInner<T, E>>,
    done_cv: Condvar,
}

impl<T, E> SharedState<T, E> {
    fn new() -> Self {
        Self {
            phase: Arc::new(Mutex::new(BridgeJobPhase::Pending)),
            cancelled: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(SharedInner {
                outcome: None,
                claimed: false,
                on_finished: None,
            }),
            done_cv: Condvar::new(),
        }
    }

    fn set_phase(&self, phase: BridgeJobPhase) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = phase;
    }

    fn cancel(&self) {
        let discarded = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.claimed
                || matches!(
                    inner.outcome,
                    Some(WorkerOutcome::Failed(_) | WorkerOutcome::Panicked(_))
                )
            {
                return;
            }
            self.cancelled.store(true, Ordering::SeqCst);
            if inner.outcome.is_some() {
                self.set_phase(BridgeJobPhase::Cancelled);
                inner.outcome.replace(WorkerOutcome::Cancelled)
            } else {
                None
            }
        };
        // User output (including staging guards) must drop without either lock.
        drop(discarded);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn is_finished(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outcome
            .is_some()
    }

    /// Install a worker outcome and signal readiness once. A finish hook
    /// unwinding before claim invalidates only a still-pending ready result.
    fn finish(&self, outcome: WorkerOutcome<T, E>, pool: Option<&BackgroundJobContext>) -> bool {
        let mut discarded = None;
        let (hook, cancelled, replaced) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.claimed {
                return self.is_cancelled();
            }
            if inner.outcome.is_some()
                && !(matches!(inner.outcome, Some(WorkerOutcome::Ready { .. }))
                    && matches!(outcome, WorkerOutcome::Panicked(_)))
            {
                return self.is_cancelled();
            }
            // A completion hook may unwind after another thread has already
            // observed cancellation of its ready result. Sample the pool flag
            // under the same lock as observers and publication claims.
            let mut visible = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            let outcome =
                if pool.is_some_and(BackgroundJobContext::is_cancelled) || self.is_cancelled() {
                    discarded = Some(outcome);
                    WorkerOutcome::Cancelled
                } else {
                    outcome
                };
            let phase = match &outcome {
                WorkerOutcome::Ready { .. } => BridgeJobPhase::Ready,
                WorkerOutcome::Failed(_) => BridgeJobPhase::Failed,
                WorkerOutcome::Panicked(_) => BridgeJobPhase::Panicked,
                WorkerOutcome::Cancelled => {
                    self.cancelled.store(true, Ordering::SeqCst);
                    BridgeJobPhase::Cancelled
                }
            };
            let replaced = inner.outcome.replace(outcome);
            *visible = phase;
            (
                inner.on_finished.take(),
                phase == BridgeJobPhase::Cancelled,
                replaced,
            )
        };
        // User-defined output destructors must run outside both locks.
        drop(replaced);
        self.done_cv.notify_all();
        if let Some(hook) = hook {
            hook();
        }
        drop(discarded);
        cancelled
    }

    /// All poll and wait paths claim the outcome under the same lock as token
    /// cancellation. The pool flag remains observable after its record is pruned.
    fn claim(
        &self,
        inner: &mut SharedInner<T, E>,
        worker: &BackgroundJobObserver,
    ) -> Option<WorkerOutcome<T, E>> {
        let outcome = inner.outcome.take()?;
        inner.claimed = true;
        if matches!(outcome, WorkerOutcome::Ready { .. }) {
            let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            if worker.cancellation_requested() || self.is_cancelled() {
                self.cancelled.store(true, Ordering::SeqCst);
                *phase = BridgeJobPhase::Cancelled;
            } else {
                *phase = BridgeJobPhase::Merging;
            }
        }
        Some(outcome)
    }
}

/// Ensures [`SharedState`] always reaches a terminal outcome even when the
/// pool drops a queued closure without executing it (cancellation or pool drop)
/// or an unexpected unwind occurs.
struct WorkerGuard<T, E> {
    shared: Arc<SharedState<T, E>>,
    pool: Option<BackgroundJobContext>,
    disarmed: bool,
}

impl<T, E> WorkerGuard<T, E> {
    fn new(shared: Arc<SharedState<T, E>>) -> Self {
        Self {
            shared,
            pool: None,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl<T, E> Drop for WorkerGuard<T, E> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if std::thread::panicking() {
            self.shared.finish(
                WorkerOutcome::Panicked("worker panicked unexpectedly".to_string()),
                self.pool.as_ref(),
            );
        } else {
            self.shared
                .finish(WorkerOutcome::Cancelled, self.pool.as_ref());
        }
    }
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

fn commit_outcome<T, E>(
    job_id: u64,
    shared: &SharedState<T, E>,
    outcome: WorkerOutcome<T, E>,
    target: &mut AssetDb,
) -> Result<BridgeJobCommit<T>, BridgeJobError<E>> {
    if shared.cancelled.load(Ordering::SeqCst) {
        drop(outcome);
        return Err(BridgeJobError::Cancelled);
    }
    match outcome {
        WorkerOutcome::Ready {
            output,
            worker_db,
            derived,
        } => {
            let merge_result = match &derived {
                None => merge_asset_db(target, &worker_db),
                Some(replacement) => merge_worker_assets(
                    target,
                    &worker_db,
                    Some((&replacement.base, &replacement.outputs)),
                ),
            };
            match merge_result {
                Ok(id_map) => {
                    shared.set_phase(BridgeJobPhase::Merged);
                    Ok(BridgeJobCommit {
                        job_id,
                        output,
                        id_map,
                    })
                }
                Err(err) => {
                    shared.set_phase(BridgeJobPhase::MergeFailed);
                    Err(BridgeJobError::Merge(err))
                }
            }
        }
        WorkerOutcome::Failed(err) => Err(BridgeJobError::Bridge(err)),
        WorkerOutcome::Cancelled => Err(BridgeJobError::Cancelled),
        WorkerOutcome::Panicked(msg) => Err(BridgeJobError::Panicked(msg)),
    }
}

/// Handle to a bridge running on [`BackgroundComputePool`] against an isolated
/// private [`AssetDb`].
///
/// Dropping a [`BridgeJob`] before it has been committed cancels it and
/// discards any staged private worker [`AssetDb`] without blocking.
pub struct BridgeJob<T, E> {
    job_id: u64,
    label: String,
    observer: BridgeJobObserver,
    shared: Arc<SharedState<T, E>>,
    consumed: bool,
}

impl<T, E> fmt::Debug for BridgeJob<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeJob")
            .field("job_id", &self.job_id)
            .field("label", &self.label)
            .field("cancelled", &self.is_cancelled())
            .field("finished", &self.is_finished())
            .field("phase", &self.observer.phase())
            .field("consumed", &self.consumed)
            .finish()
    }
}

impl<T, E> Drop for BridgeJob<T, E> {
    fn drop(&mut self) {
        if !self.consumed {
            self.shared.cancel();
        }
    }
}

impl<T, E> BridgeJob<T, E>
where
    T: Send + 'static,
    E: fmt::Display + Send + 'static,
{
    /// Spawns a bridge closure on `pool` against a fresh private [`AssetDb`].
    #[allow(dead_code)]
    pub fn spawn<F>(
        pool: &mut BackgroundComputePool,
        label: impl Into<String>,
        work: F,
    ) -> Result<Self, BridgeJobError<E>>
    where
        F: FnOnce(&mut AssetDb) -> Result<T, E> + Send + 'static,
    {
        Self::spawn_with_context(pool, label, move |_ctx, db| work(db))
    }

    /// Spawns a context-aware bridge closure on `pool` against a fresh private
    /// [`AssetDb`], enabling cooperative cancellation checks and progress
    /// updates inside the worker.
    pub fn spawn_with_context<F>(
        pool: &mut BackgroundComputePool,
        label: impl Into<String>,
        work: F,
    ) -> Result<Self, BridgeJobError<E>>
    where
        F: FnOnce(&BridgeJobContext<'_>, &mut AssetDb) -> Result<T, E> + Send + 'static,
    {
        Self::spawn_inner(pool, label, move |ctx, db| {
            work(ctx, db).map(|out| (out, None))
        })
    }

    /// Stage selected derived outputs with complete dependencies and provenance.
    /// The closure receives the immutable dispatch snapshot and a fresh worker DB.
    /// Return worker IDs to replace. Unselected inputs are checked by URI against
    /// the current target, and unrelated worker records never reach the target.
    #[allow(dead_code)]
    pub fn spawn_derived<F>(
        pool: &mut BackgroundComputePool,
        label: impl Into<String>,
        dispatch: &AssetDb,
        work: F,
    ) -> Result<Self, BridgeJobError<E>>
    where
        F: FnOnce(&BridgeJobContext<'_>, &AssetDb, &mut AssetDb) -> Result<(T, Vec<AssetId>), E>
            + Send
            + 'static,
    {
        let base = dispatch.clone();
        Self::spawn_inner(pool, label, move |ctx, db| {
            let (output, outputs) = work(ctx, &base, db)?;
            Ok((output, Some(DerivedMerge { base, outputs })))
        })
    }

    fn spawn_inner<F>(
        pool: &mut BackgroundComputePool,
        label: impl Into<String>,
        work: F,
    ) -> Result<Self, BridgeJobError<E>>
    where
        F: FnOnce(&BridgeJobContext<'_>, &mut AssetDb) -> Result<(T, Option<DerivedMerge>), E>
            + Send
            + 'static,
    {
        let label = label.into();
        let shared = Arc::new(SharedState::<T, E>::new());
        let worker_shared = Arc::clone(&shared);
        let guard = WorkerGuard::new(Arc::clone(&shared));

        let worker = pool
            .spawn_observed_job(label.clone(), move |pool_ctx| {
                // Capture `guard` by value inside the closure so dropping a
                // queued closure without invoking it still transitions
                // `SharedState` to `Cancelled` and wakes any waiter.
                let mut guard = guard;
                guard.pool = Some(pool_ctx.clone());

                if worker_shared.is_cancelled() || pool_ctx.is_cancelled() {
                    worker_shared.finish(WorkerOutcome::Cancelled, Some(&pool_ctx));
                    guard.disarm();
                    return Err("cancelled".to_string());
                }

                let exec_shared = Arc::clone(&worker_shared);
                let exec_ctx = pool_ctx.clone();
                let exec = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let mut worker_db = AssetDb::new();
                    let bridge_ctx = BridgeJobContext {
                        pool_ctx: &exec_ctx,
                        cancelled: &exec_shared.cancelled,
                    };
                    let result = work(&bridge_ctx, &mut worker_db);
                    (result, worker_db)
                }));

                match exec {
                    Ok((Ok((output, derived)), worker_db)) => {
                        let cancelled = worker_shared.finish(
                            WorkerOutcome::Ready {
                                output,
                                worker_db,
                                derived: derived.map(Box::new),
                            },
                            Some(&pool_ctx),
                        );
                        guard.disarm();
                        if !cancelled {
                            Ok("completed".to_string())
                        } else {
                            Err("cancelled".to_string())
                        }
                    }
                    Ok((Err(err), worker_db)) => {
                        drop(worker_db);
                        let err_summary = err.to_string();
                        let cancelled =
                            worker_shared.finish(WorkerOutcome::Failed(err), Some(&pool_ctx));
                        guard.disarm();
                        if cancelled {
                            Err("cancelled".to_string())
                        } else {
                            Err(err_summary)
                        }
                    }
                    Err(payload) => {
                        let msg = panic_payload_message(payload);
                        let cancelled = worker_shared
                            .finish(WorkerOutcome::Panicked(msg.clone()), Some(&pool_ctx));
                        guard.disarm();
                        if cancelled {
                            Err("cancelled".to_string())
                        } else {
                            Err(format!("panic: {msg}"))
                        }
                    }
                }
            })
            .map_err(BridgeJobError::Spawn)?;

        Ok(Self {
            job_id: worker.job_id(),
            label,
            observer: BridgeJobObserver {
                worker,
                phase: Arc::clone(&shared.phase),
                cancelled: Arc::clone(&shared.cancelled),
            },
            shared,
            consumed: false,
        })
    }

    /// Returns a cloneable, thread-safe cancellation token for this job.
    #[must_use]
    pub fn cancel_token(&self) -> BridgeCancelToken {
        let shared = Arc::downgrade(&self.shared);
        BridgeCancelToken {
            observer: self.observer(),
            cancel_fn: Arc::new(move || {
                if let Some(shared) = shared.upgrade() {
                    shared.cancel();
                }
            }),
        }
    }
}

impl<T, E> BridgeJob<T, E> {
    /// Observe the worker and the separate readiness and merge phases.
    #[must_use]
    pub fn observer(&self) -> BridgeJobObserver {
        self.observer.clone()
    }

    /// Returns the job identifier assigned by [`BackgroundComputePool`].
    #[cfg_attr(test, allow(dead_code))]
    #[must_use]
    pub fn job_id(&self) -> u64 {
        self.job_id
    }

    /// Returns the human-readable job label.
    #[allow(dead_code)]
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns `true` if cancellation has been requested or observed.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.observer.cancellation_requested()
    }

    /// Returns `true` once the worker has finished (or been dropped while
    /// queued) and the job is ready to be polled/committed, or has already been
    /// consumed.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.consumed || self.shared.is_finished()
    }

    /// Returns `true` after a commit or terminal poll has consumed this job.
    #[allow(dead_code)]
    #[must_use]
    pub fn is_consumed(&self) -> bool {
        self.consumed
    }

    /// Cancels this job before commit and immediately discards any staged
    /// worker [`AssetDb`].
    ///
    /// Safe to call whether the job is queued, running, or already finished on
    /// the worker thread. A recorded failure, panic or claimed merge is final.
    pub fn cancel(&self) {
        if !self.consumed {
            self.shared.cancel();
        }
    }

    /// Cancels this job before commit and forwards cancellation to `pool` so
    /// queued jobs are removed from the pool queue immediately without waiting
    /// for a worker slot.
    ///
    /// Returns `true` if the job was still active in `pool`.
    #[allow(dead_code)]
    pub fn cancel_in_pool(&self, pool: &BackgroundComputePool) -> bool {
        if self.consumed {
            return false;
        }
        self.cancel();
        pool.request_cancel(self.job_id)
    }

    /// Calls `hook` once when the job can be polled without blocking, whether it
    /// succeeded, failed, panicked or was cancelled. The hook runs on the thread
    /// that finished the job, before the pool reports the job as completed. It
    /// runs at once if the job has already finished.
    #[cfg_attr(test, allow(dead_code))]
    pub fn on_finished(&self, hook: impl FnOnce() + Send + 'static) {
        if !self.consumed {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.outcome.is_none() {
                inner.on_finished = Some(Box::new(hook));
                return;
            }
        }
        hook();
    }

    /// Non-blocking main-thread poll and commit step.
    ///
    /// - Returns `None` while the worker has not yet terminated.
    /// - When the worker has finished, merges the private worker [`AssetDb`]
    ///   into `target` via [`merge_asset_db`] **only** if the job succeeded and
    ///   was not cancelled before commit.
    /// - Calling again after returning `Some(_)` fails closed with
    ///   `Some(Err(BridgeJobError::AlreadyConsumed))`.
    #[allow(dead_code)]
    pub fn poll_commit(
        &mut self,
        target: &mut AssetDb,
    ) -> Option<Result<BridgeJobCommit<T>, BridgeJobError<E>>> {
        if self.consumed {
            return Some(Err(BridgeJobError::AlreadyConsumed));
        }
        let outcome = {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.claim(&mut inner, self.observer.worker())?
        };
        self.consumed = true;
        Some(commit_outcome(self.job_id, &self.shared, outcome, target))
    }

    /// Blocks until the worker terminates, then commits on the main thread
    /// using the exact same rules as [`Self::poll_commit`].
    pub fn wait_and_commit(
        mut self,
        target: &mut AssetDb,
    ) -> Result<BridgeJobCommit<T>, BridgeJobError<E>> {
        if self.consumed {
            return Err(BridgeJobError::AlreadyConsumed);
        }
        let outcome = {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            while inner.outcome.is_none() {
                inner = self
                    .shared
                    .done_cv
                    .wait(inner)
                    .unwrap_or_else(|e| e.into_inner());
            }
            self.shared
                .claim(&mut inner, self.observer.worker())
                .expect("outcome is populated before condvar wakeup")
        };
        self.consumed = true;
        commit_outcome(self.job_id, &self.shared, outcome, target)
    }

    /// Blocks for at most `timeout` waiting for the worker to terminate, then
    /// commits on the main thread if finished or returns `None` if still
    /// running.
    #[allow(dead_code)]
    pub fn wait_and_commit_timeout(
        &mut self,
        target: &mut AssetDb,
        timeout: Duration,
    ) -> Option<Result<BridgeJobCommit<T>, BridgeJobError<E>>> {
        if self.consumed {
            return Some(Err(BridgeJobError::AlreadyConsumed));
        }
        let deadline = Instant::now() + timeout;
        let outcome = {
            let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            while inner.outcome.is_none() {
                let remaining = deadline.checked_duration_since(Instant::now())?;
                let (guard, wait_res) = self
                    .shared
                    .done_cv
                    .wait_timeout(inner, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                inner = guard;
                if wait_res.timed_out() && inner.outcome.is_none() {
                    return None;
                }
            }
            self.shared
                .claim(&mut inner, self.observer.worker())
                .expect("outcome is populated before condvar wakeup")
        };
        self.consumed = true;
        Some(commit_outcome(self.job_id, &self.shared, outcome, target))
    }
}
