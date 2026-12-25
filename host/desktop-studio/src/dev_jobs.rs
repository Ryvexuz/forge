//! Dev workspace Cargo runs on the shared [`BackgroundComputePool`].
//!
//! `CHK`, `TEST` and `CLIP` used to block the UI thread for the whole Cargo run.
//! They now run on a pool worker against a snapshot of the Dev selection. The
//! live editor stays responsive and receives the log, command and exit code when
//! the frame loop polls a finished job. One Dev Cargo job runs at a time.
use foundation::path::Canonical as _;
mod dead_code;
mod output;
mod process;
mod rename;

pub(crate) use output::publish as publish_log;
pub(crate) use rename::{DevRenameJob, Planned, RenameRequest};

use crate::SessionIdentity;
use crate::background_jobs::{BackgroundComputePool, BackgroundJobObserver, BackgroundJobPhase};
use crate::studio_shell::DevWorkspaceState;
use foundation::sha256::Sha256Hasher;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// Which Cargo subcommand a Dev job runs. Mirrors the synchronous
/// `DevWorkspaceState::run_*_selected` helpers, which remain available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevCargoKind {
    Check,
    Test,
    Clippy,
    /// Compiler-reported unused items across the whole workspace.
    DeadCode,
}

impl DevCargoKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Test => "test",
            Self::Clippy => "clippy",
            Self::DeadCode => "dead code",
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
pub struct DevCargoJob {
    pub job_id: u64,
    pub kind: DevCargoKind,
    /// Crate selected when the job started. Results always describe this crate.
    pub crate_path: String,
    slot: Slot,
    observer: BackgroundJobObserver,
    owner: Owner,
    input: Box<Input>,
}

impl std::fmt::Debug for DevCargoJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevCargoJob")
            .field("job_id", &self.job_id)
            .field("kind", &self.kind)
            .field("crate_path", &self.crate_path)
            .finish_non_exhaustive()
    }
}

/// The host owns the child even when someone else takes the pool handle.
struct Owner(Arc<process::Process>);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.stop();
    }
}

struct Input {
    session: Option<SessionIdentity>,
    revision: Weak<()>,
    selection: (usize, usize),
    file: Option<String>,
    repo: PathBuf,
    content: [u8; 32],
}

impl Input {
    // Direct API clients can also mutate public edit/log fields without going
    // through the editor. Check those at the two boundaries, never per frame.
    fn content(dev: &DevWorkspaceState) -> [u8; 32] {
        let mut hash = Sha256Hasher::new();
        for lines in [&dev.edit_lines, &dev.last_output_lines] {
            hash.update(&lines.len().to_le_bytes());
            for line in lines {
                hash.update(&line.len().to_le_bytes());
                hash.update(line.as_bytes());
            }
        }
        hash.update(&[u8::from(dev.dirty), u8::from(dev.last_exit_code.is_some())]);
        hash.update(&dev.last_exit_code.unwrap_or_default().to_le_bytes());
        hash.update(dev.last_command.as_bytes());
        hash.finalize()
    }

    fn capture(dev: &DevWorkspaceState, repo: PathBuf, session: Option<SessionIdentity>) -> Self {
        Self {
            session,
            revision: Arc::downgrade(&dev.code.source_revision),
            selection: (dev.selected_crate_idx, dev.selected_file_idx),
            file: dev.files.get(dev.selected_file_idx).cloned(),
            repo,
            content: Self::content(dev),
        }
    }

    /// Compare the saved bytes, including line endings, without reading more
    /// than the editor's original length plus an EOF check. Never follow a
    /// persisted loaded path into an unrelated checkout.
    fn current_source(&self, dev: &DevWorkspaceState, package: &str) -> bool {
        let Some((loaded, original)) = dev.loaded() else {
            return true;
        };
        let Some(file) = &self.file else { return false };
        let relative = Path::new(package).join(file);
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return false;
        }
        let nested = self.repo.join("projects/forge");
        let root = if nested.join("Cargo.toml").is_file() {
            &nested
        } else {
            &self.repo
        };
        let path = root.join(&relative);
        if loaded != path
            || !path.is_file()
            || !root
                .canonical()
                .is_ok_and(|root| path.canonical().is_ok_and(|p| p.starts_with(root)))
        {
            return false;
        }
        let Ok(mut source) = std::fs::File::open(&path) else {
            return false;
        };
        let mut bytes = [0u8; 8192];
        for chunk in original.as_bytes().chunks(bytes.len()) {
            if source.read_exact(&mut bytes[..chunk.len()]).is_err()
                || chunk != &bytes[..chunk.len()]
            {
                return false;
            }
        }
        matches!(source.read(&mut bytes[..1]), Ok(0))
    }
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
        Self::start(pool, dev, repo_root, kind, None)
    }

    pub(crate) fn start(
        pool: &mut BackgroundComputePool,
        dev: &DevWorkspaceState,
        repo_root: PathBuf,
        kind: DevCargoKind,
        session: Option<SessionIdentity>,
    ) -> Result<Self, String> {
        let crate_path = dev
            .crates
            .get(dev.selected_crate_idx)
            .cloned()
            .ok_or("no crate selected in DevWorkspaceState")?;
        // Only the selection is needed. Never move buffers or drafts to the worker.
        let input = Box::new(Input::capture(dev, repo_root.clone(), session));
        // Studio's command belongs to the open editor. Its worker also notices
        // supersession while waiting in the queue, before the next frame.
        // A standalone caller can still launch from a temporary selection.
        let revision = input.session.as_ref().map(|_| input.revision.clone());
        let mut snapshot = DevWorkspaceState::default();
        snapshot.crates.push(crate_path.clone());
        let slot: Slot = Arc::default();
        let out = Arc::clone(&slot);
        let owner = Owner(Arc::default());
        let process = Arc::clone(&owner.0);
        let observer = pool.spawn_observed_job(
            format!("dev cargo {} {crate_path}", kind.label()),
            move |ctx| {
                ctx.set_progress(0.05, format!("cargo {} running", kind.label()));
                let result = run_command(&snapshot, &repo_root, kind, &process, || {
                    ctx.is_cancelled() || revision.as_ref().is_some_and(|r| r.strong_count() == 0)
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
            job_id: observer.job_id(),
            kind,
            crate_path,
            slot,
            observer,
            owner,
            input,
        })
    }

    pub(crate) fn still_selected(
        &self,
        dev: &DevWorkspaceState,
        session: &SessionIdentity,
    ) -> bool {
        self.input.session.as_ref() == Some(session)
            && self
                .input
                .revision
                .ptr_eq(&Arc::downgrade(&dev.code.source_revision))
            && self.input.selection == (dev.selected_crate_idx, dev.selected_file_idx)
            && dev.crates.get(dev.selected_crate_idx) == Some(&self.crate_path)
            && dev.files.get(dev.selected_file_idx) == self.input.file.as_ref()
    }

    pub(crate) fn current_content(&self, dev: &DevWorkspaceState) -> bool {
        self.input.content == Input::content(dev)
            && self.input.current_source(dev, &self.crate_path)
    }

    pub(crate) fn stop(&self) {
        self.owner.0.stop();
    }

    /// Returns the outcome once the worker has published it.
    pub fn try_take(&self) -> Option<Result<DevCargoOutcome, String>> {
        let result = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(if self.observer.cancellation_requested() {
            Err(format!("{} cancelled", self.kind.label()))
        } else {
            result
        })
    }

    /// Polls the outcome slot together with pool status so terminal jobs
    /// without a published result are reported instead of stalling.
    pub(crate) fn poll(&self) -> JobPoll<Result<DevCargoOutcome, String>> {
        if !matches!(self.observer.phase(), BackgroundJobPhase::Finished(_)) {
            return JobPoll::Pending;
        }
        if self.observer.cancellation_requested() {
            return JobPoll::TerminatedWithoutResult("cancelled".into());
        }
        if let Some(outcome) = self.try_take() {
            return JobPoll::Ready(outcome);
        }
        let info = self.observer.info();
        JobPoll::TerminatedWithoutResult(terminal_without_result_message(
            info.succeeded,
            &info.summary,
        ))
    }
}

fn run_command(
    dev: &DevWorkspaceState,
    repo_root: &Path,
    kind: DevCargoKind,
    process: &process::Process,
    cancelled: impl Fn() -> bool,
) -> Result<DevCargoOutcome, String> {
    if kind == DevCargoKind::DeadCode {
        return dead_code::run(repo_root, process, cancelled);
    }
    let (mut command, description) = dev.cargo_command(repo_root, kind.label())?;
    let mut log = output::Log::cargo();
    let status = process.run(&mut command, cancelled, |stream, bytes| {
        log.push(stream, bytes);
        Ok(())
    })?;
    Ok(DevCargoOutcome {
        kind,
        exit_code: status.code().unwrap_or(-1),
        command: description,
        output: log.finish(),
    })
}

/// Explicit foreground Dev actions use the same child owner and drainers.
/// Keep protocol stdout separate from the bounded human-readable stderr.
pub(crate) fn foreground(
    command: &mut std::process::Command,
    mut stdout: impl FnMut(&[u8]),
) -> Result<(std::process::ExitStatus, output::Log), String> {
    let mut log = output::Log::workspace();
    let status = process::Process::default().run(
        command,
        || false,
        |stream, bytes| {
            match stream {
                process::Stream::Stdout => stdout(bytes),
                process::Stream::Stderr => log.push(stream, bytes),
            }
            Ok(())
        },
    )?;
    Ok((status, log))
}

pub(crate) fn git_output(command: &mut std::process::Command) -> Result<Vec<String>, String> {
    let mut output = output::Log::workspace();
    let mut utf8 = output::Utf8::default();
    let (status, errors) = foreground(command, |bytes| {
        utf8.feed(bytes);
        output.push(process::Stream::Stdout, bytes);
    })?;
    if !status.success() {
        return Err(errors.finish().join("\n"));
    }
    utf8.finish()?;
    Ok(output.finish())
}

pub(crate) fn run_selected(
    dev: &mut DevWorkspaceState,
    repo_root: &Path,
    kind: DevCargoKind,
) -> Result<i32, String> {
    let result = run_command(dev, repo_root, kind, &process::Process::default(), || false)?;
    publish(dev, result)
}

pub(crate) fn publish(
    dev: &mut DevWorkspaceState,
    outcome: DevCargoOutcome,
) -> Result<i32, String> {
    let code = outcome.exit_code;
    output::publish(dev, outcome.command, Some(code), outcome.output)?;
    Ok(code)
}

/// Applies an explicit caller-owned result. If no log can fit in the document,
/// leave the previous diagnostics intact.
pub fn apply_outcome(dev: &mut DevWorkspaceState, outcome: DevCargoOutcome) {
    let _ = publish(dev, outcome);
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
