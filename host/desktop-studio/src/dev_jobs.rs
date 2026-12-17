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
}

/// Copies a finished outcome into the live Dev state exactly as the synchronous path does.
pub fn apply_outcome(dev: &mut DevWorkspaceState, outcome: DevCargoOutcome) {
    dev.last_command = outcome.command;
    dev.last_exit_code = Some(outcome.exit_code);
    dev.last_output_lines = outcome.output;
    dev.output_scroll = dev.last_output_lines.len().saturating_sub(8);
}
