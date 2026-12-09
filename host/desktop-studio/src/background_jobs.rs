//! Decoupled background compute & offline render worker pool.
//!
//! Worker handles own `Arc`-shared state only and never borrow `Win32Window` (`HWND`)
//! or `SurfacePresenter`, so jobs survive minimizing or closing the viewport window cleanly.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use editor_shell::viewport_state::BackgroundJobInfo;

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct JobProgressState {
    progress: f32,
    completed: bool,
    succeeded: bool,
    summary: String,
}

/// Handle to a decoupled background render/simulation/cache job.
pub struct BackgroundJobHandle {
    pub id: u64,
    pub label: String,
    cancel_flag: Arc<AtomicBool>,
    state: Arc<Mutex<JobProgressState>>,
    join: Option<JoinHandle<()>>,
}

impl BackgroundJobHandle {
    #[must_use]
    pub fn info(&self) -> BackgroundJobInfo {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        BackgroundJobInfo {
            job_id: self.id,
            label: self.label.clone(),
            progress: st.progress,
            completed: st.completed,
            succeeded: st.succeeded,
            summary: st.summary.clone(),
        }
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completed
    }

    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// Waits for the background worker to complete, returning its final status info.
    pub fn wait(mut self) -> BackgroundJobInfo {
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        self.info()
    }
}

/// Context passed into background worker closures for reporting progress & checking cancellation.
#[derive(Clone)]
pub struct BackgroundJobContext {
    cancel_flag: Arc<AtomicBool>,
    state: Arc<Mutex<JobProgressState>>,
}

impl BackgroundJobContext {
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Relaxed)
    }

    pub fn set_progress(&self, progress: f32, summary: impl Into<String>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.progress = progress.clamp(0.0, 1.0);
        st.summary = summary.into();
    }
}

/// Pool managing decoupled OS worker handles that outlive viewport window minimization/closure.
#[derive(Default)]
pub struct BackgroundComputePool {
    jobs: Vec<BackgroundJobHandle>,
}

impl BackgroundComputePool {
    #[must_use]
    pub fn new() -> Self {
        Self { jobs: Vec::new() }
    }

    /// Spawns a decoupled worker thread returning its [`BackgroundJobHandle`] ID.
    pub fn spawn_job<F>(&mut self, label: impl Into<String>, work: F) -> Result<u64, String>
    where
        F: FnOnce(BackgroundJobContext) -> Result<String, String> + Send + 'static,
    {
        let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
        let label = label.into();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(JobProgressState {
            progress: 0.0,
            completed: false,
            succeeded: false,
            summary: "running".to_string(),
        }));

        let ctx = BackgroundJobContext {
            cancel_flag: Arc::clone(&cancel_flag),
            state: Arc::clone(&state),
        };
        let state_done = Arc::clone(&state);

        let join = thread::Builder::new()
            .name(format!("bs-bg-job-{id}"))
            .spawn(move || {
                let res = work(ctx);
                let mut st = state_done.lock().unwrap_or_else(|e| e.into_inner());
                st.progress = 1.0;
                st.completed = true;
                match res {
                    Ok(summary) => {
                        st.succeeded = true;
                        st.summary = summary;
                    }
                    Err(err) => {
                        st.succeeded = false;
                        st.summary = format!("error: {err}");
                    }
                }
            })
            .map_err(|e| format!("failed to spawn background job '{label}': {e}"))?;

        self.jobs.push(BackgroundJobHandle {
            id,
            label,
            cancel_flag,
            state,
            join: Some(join),
        });
        Ok(id)
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.jobs.iter().filter(|j| !j.is_finished()).count()
    }

    #[must_use]
    pub fn total_count(&self) -> usize {
        self.jobs.len()
    }

    #[must_use]
    pub fn job_info(&self, id: u64) -> Option<BackgroundJobInfo> {
        self.jobs.iter().find(|j| j.id == id).map(BackgroundJobHandle::info)
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<BackgroundJobInfo> {
        self.jobs.iter().map(BackgroundJobHandle::info).collect()
    }

    /// Takes ownership of a job handle (for example after viewport window closes) so the caller can wait on it.
    pub fn take_job(&mut self, id: u64) -> Option<BackgroundJobHandle> {
        let idx = self.jobs.iter().position(|j| j.id == id)?;
        Some(self.jobs.remove(idx))
    }

    /// Joins all remaining background jobs cleanly.
    pub fn join_all(&mut self) -> Vec<BackgroundJobInfo> {
        let jobs = std::mem::take(&mut self.jobs);
        jobs.into_iter().map(BackgroundJobHandle::wait).collect()
    }
}
