//! Dev workspace Cargo runs on the shared [`BackgroundComputePool`].
//!
//! `CHK`, `TEST` and `CLIP` used to block the UI thread for the whole Cargo run.
//! They now run on a pool worker against a snapshot of the Dev selection. The
//! live editor stays responsive and receives the log, command and exit code when
//! the frame loop polls a finished job. One Dev Cargo job runs at a time.
use crate::background_jobs::BackgroundComputePool;
use crate::studio_shell::DevWorkspaceState;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Which Cargo subcommand a Dev job runs. Mirrors the synchronous
/// `DevWorkspaceState::run_*_selected` helpers, which remain available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevCargoKind {
    Check,
    Test,
    Clippy,
}

impl DevCargoKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Test => "test",
            Self::Clippy => "clippy",
        }
    }
}

/// Outcome copied back into the live [`DevWorkspaceState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevCargoOutcome {
    pub kind: DevCargoKind,
    pub exit_code: i32,
    pub command: String,
    pub output: Vec<String>,
}

type Slot = Arc<Mutex<Option<Result<DevCargoOutcome, String>>>>;

/// A pending Dev Cargo run registered with the background pool.
#[derive(Debug)]
pub struct DevCargoJob {
    pub job_id: u64,
    pub kind: DevCargoKind,
    /// Crate selected when the job started. Results always describe this crate.
    pub crate_path: String,
    slot: Slot,
}

/// Result of polling a background job that publishes through a shared slot.
pub(crate) enum JobPoll<T> {
    Pending,
    Ready(T),
    TerminatedWithoutResult(String),
}

/// Polls a result slot alongside the pool's job status.
///
/// Re-checks the slot after observing a terminal pool record so a worker that
/// writes its result and marks itself finished between the first check and
/// `job_info` is never misclassified as missing a result.
pub(crate) fn poll_slot<T>(
    pool: &BackgroundComputePool,
    job_id: u64,
    slot: &Arc<Mutex<Option<T>>>,
) -> JobPoll<T> {
    if let Some(value) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return JobPoll::Ready(value);
    }
    match pool.job_info(job_id) {
        Some(info) if info.completed => {
            if let Some(value) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                return JobPoll::Ready(value);
            }
            JobPoll::TerminatedWithoutResult(terminal_without_result_message(
                info.succeeded,
                &info.summary,
            ))
        }
        Some(_) => JobPoll::Pending,
        None => {
            // Detached via `take_job` or pruned from pool history. Checking the
            // slot and `Arc::strong_count` under the same lock guarantees no
            // worker still holds a handle that could publish.
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(value) = guard.take() {
                return JobPoll::Ready(value);
            }
            if Arc::strong_count(slot) == 1 {
                JobPoll::TerminatedWithoutResult("cancelled or dropped without result".into())
            } else {
                JobPoll::Pending
            }
        }
    }
}

fn terminal_without_result_message(succeeded: bool, summary: &str) -> String {
    let summary = summary.trim();
    if succeeded {
        if summary.is_empty() {
            "completed without result".into()
        } else {
            format!("completed without result ({summary})")
        }
    } else if summary.is_empty() {
        "failed without result".into()
    } else {
        summary.to_owned()
    }
}

impl DevCargoJob {
    /// Snapshots the selection and starts `cargo <kind>` on a pool worker.
    pub fn spawn(
        pool: &mut BackgroundComputePool,
        dev: &DevWorkspaceState,
        repo_root: PathBuf,
        kind: DevCargoKind,
    ) -> Result<Self, String> {
        let crate_path = dev
            .crates
            .get(dev.selected_crate_idx)
            .cloned()
            .ok_or("no crate selected in DevWorkspaceState")?;
        // Only the selection is needed. Never move buffers or drafts to the worker.
        let mut snapshot = DevWorkspaceState::default();
        snapshot.crates = dev.crates.clone();
        snapshot.selected_crate_idx = dev.selected_crate_idx;
        let slot: Slot = Arc::default();
        let out = Arc::clone(&slot);
        let job_id = pool.spawn_job(
            format!("dev cargo {} {crate_path}", kind.label()),
            move |ctx| {
                ctx.set_progress(0.05, format!("cargo {} running", kind.label()));
                let result = match kind {
                    DevCargoKind::Check => snapshot.run_check_selected(&repo_root),
                    DevCargoKind::Test => snapshot.run_test_selected(&repo_root),
                    DevCargoKind::Clippy => snapshot.run_clippy_selected(&repo_root),
                }
                .map(|exit_code| DevCargoOutcome {
                    kind,
                    exit_code,
                    command: std::mem::take(&mut snapshot.last_command),
                    output: std::mem::take(&mut snapshot.last_output_lines),
                });
                let summary = match &result {
                    Ok(o) => Ok(format!("cargo {} exit {}", kind.label(), o.exit_code)),
                    Err(e) => Err(e.clone()),
                };
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                summary
            },
        )?;
        Ok(Self {
            job_id,
            kind,
            crate_path,
            slot,
        })
    }

    /// Returns the outcome once the worker has published it.
    pub fn try_take(&self) -> Option<Result<DevCargoOutcome, String>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Polls the outcome slot together with pool status so terminal jobs
    /// without a published result are reported instead of stalling.
    pub(crate) fn poll(
        &self,
        pool: &BackgroundComputePool,
    ) -> JobPoll<Result<DevCargoOutcome, String>> {
        poll_slot(pool, self.job_id, &self.slot)
    }
}

/// Copies a finished outcome into the live Dev state exactly as the synchronous path does.
pub fn apply_outcome(dev: &mut DevWorkspaceState, outcome: DevCargoOutcome) {
    dev.last_command = outcome.command;
    dev.last_exit_code = Some(outcome.exit_code);
    dev.last_output_lines = outcome.output;
    dev.output_scroll = dev.last_output_lines.len().saturating_sub(8);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn poll_slot_reports_cancelled_queued_job() {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let e = Arc::clone(&entered);
        let r = Arc::clone(&release);
        let blocker = pool
            .spawn_job("blocker", move |_| {
                e.wait();
                r.wait();
                Ok("unblocked".into())
            })
            .unwrap();
        entered.wait();

        let slot: Arc<Mutex<Option<i32>>> = Arc::default();
        let worker_slot = Arc::clone(&slot);
        let queued = pool
            .spawn_job("queued", move |_| {
                *worker_slot.lock().unwrap() = Some(42);
                Ok("done".into())
            })
            .unwrap();

        assert!(matches!(poll_slot(&pool, queued, &slot), JobPoll::Pending));
        assert!(pool.request_cancel(queued));
        assert!(matches!(
            poll_slot(&pool, queued, &slot),
            JobPoll::TerminatedWithoutResult(msg) if msg == "cancelled"
        ));
        if let Some(h) = pool.take_job(queued) {
            h.wait();
        }
        release.wait();
        pool.take_job(blocker).unwrap().wait();
    }

    #[test]
    fn poll_slot_reports_panic_before_publish() {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let slot: Arc<Mutex<Option<i32>>> = Arc::default();
        let worker_slot = Arc::clone(&slot);
        let id = pool
            .spawn_job("panics", move |_| {
                let _keep = worker_slot;
                panic!("boom before slot");
            })
            .unwrap();
        // Wait via a cloned handle? Wait on job_info completion so the pool retains the record.
        while !pool.job_info(id).is_some_and(|i| i.completed) {
            std::thread::yield_now();
        }
        assert!(matches!(
            poll_slot(&pool, id, &slot),
            JobPoll::TerminatedWithoutResult(msg) if msg.contains("panic:") && msg.contains("boom before slot")
        ));
        pool.take_job(id).unwrap().wait();
    }

    #[test]
    fn poll_slot_reports_completed_without_publish() {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let slot: Arc<Mutex<Option<i32>>> = Arc::default();
        let id = pool
            .spawn_job("no-slot-write", |_| Ok("finished ok".into()))
            .unwrap();
        while !pool.job_info(id).is_some_and(|i| i.completed) {
            std::thread::yield_now();
        }
        assert!(matches!(
            poll_slot(&pool, id, &slot),
            JobPoll::TerminatedWithoutResult(msg)
                if msg == "completed without result (finished ok)"
        ));
        pool.take_job(id).unwrap().wait();
    }

    #[test]
    fn poll_slot_keeps_detached_running_job_pending_until_dropped_or_ready() {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let e = Arc::clone(&entered);
        let r = Arc::clone(&release);
        let slot: Arc<Mutex<Option<i32>>> = Arc::default();
        let worker_slot = Arc::clone(&slot);
        let id = pool
            .spawn_job("detached", move |_| {
                e.wait();
                r.wait();
                *worker_slot.lock().unwrap() = Some(7);
                Ok("ok".into())
            })
            .unwrap();
        entered.wait();
        let handle = pool.take_job(id).unwrap();
        assert!(pool.job_info(id).is_none());
        assert!(matches!(poll_slot(&pool, id, &slot), JobPoll::Pending));
        release.wait();
        handle.wait();
        assert!(matches!(poll_slot(&pool, id, &slot), JobPoll::Ready(7)));
    }
}
