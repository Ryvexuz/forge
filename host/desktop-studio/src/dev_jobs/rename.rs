//! Rename planning off the UI thread, on the Dev job pool. Loading the index
//! and asking rust-analyzer can take tens of seconds.
use crate::background_jobs::{BackgroundComputePool, BackgroundJobObserver, BackgroundJobPhase};
use foundation::sha256::sha256;
use semantic_index::{PlanError, PlanObserver, RustWorkspaceIndex, WorkspaceRename};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// What to plan, copied from the review when the job starts.
pub(crate) struct RenameRequest {
    pub root: PathBuf,
    pub file: String,
    /// Digest of the saved source the cursor offset belongs to.
    pub original: [u8; 32],
    pub offset: usize,
    pub old: String,
    pub new: String,
    /// The explicit choice to match names without rust-analyzer.
    pub syntax_only: bool,
}

/// A plan and the text of the files it edits, for the review. The index is not
/// kept: on a large workspace it costs gigabytes.
pub(crate) struct Planned {
    pub plan: WorkspaceRename,
    pub sources: BTreeMap<String, String>,
}

type Slot = Arc<Mutex<Option<Result<Planned, PlanError>>>>;
type Stage = Arc<Mutex<(f32, String)>>;

/// One planning run. Dropping it, when its review goes away, cancels it.
pub(crate) struct DevRenameJob {
    observer: BackgroundJobObserver,
    cancel: Arc<AtomicBool>,
    stage: Stage,
    slot: Slot,
}

impl std::fmt::Debug for DevRenameJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevRenameJob")
            .field("job_id", &self.observer.job_id())
            .finish_non_exhaustive()
    }
}

impl Drop for DevRenameJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

struct Watch<'a> {
    cancelled: &'a dyn Fn() -> bool,
    report: &'a dyn Fn(f32, &str),
}

impl PlanObserver for Watch<'_> {
    fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    fn progress(&self, fraction: f32, stage: &str) {
        (self.report)(fraction, stage);
    }
}

fn plan(request: &RenameRequest, observer: &Watch<'_>) -> Result<Planned, PlanError> {
    observer.progress(0.02, "reading the workspace");
    let index = RustWorkspaceIndex::load(&request.root).map_err(PlanError::Refused)?;
    let source = index.source(&request.file);
    if source.map(|s| sha256(s.as_bytes())) != Some(request.original) {
        return Err(PlanError::Refused(
            "Selected source changed or is outside the indexed workspace".into(),
        ));
    }
    let name = index
        .identifier_at(&request.file, request.offset)
        .map_err(PlanError::Refused)?;
    if name != request.old {
        return Err(PlanError::Refused(format!(
            "The cursor is on {name}. Enter that name first"
        )));
    }
    if observer.cancelled() {
        return Err(PlanError::Cancelled);
    }
    let (file, offset, new) = (&request.file, request.offset, &request.new);
    let plan = if request.syntax_only {
        index
            .plan_rename_syntax_only(file, offset, new)
            .map_err(PlanError::Refused)?
    } else {
        index.plan_rename_observed(file, offset, new, observer)?
    };
    plan.check_unchanged(&request.root)
        .map_err(PlanError::Refused)?;
    let sources = plan
        .edits
        .keys()
        .filter_map(|rel| Some((rel.clone(), index.source(rel)?.to_owned())))
        .collect();
    Ok(Planned { plan, sources })
}

impl DevRenameJob {
    pub(crate) fn spawn(
        pool: &mut BackgroundComputePool,
        request: RenameRequest,
    ) -> Result<Self, String> {
        let cancel: Arc<AtomicBool> = Arc::default();
        let stage: Stage = Arc::new(Mutex::new((0.0, "waiting for a worker".into())));
        let slot: Slot = Arc::default();
        let (stop, shown, out) = (cancel.clone(), stage.clone(), slot.clone());
        let observer = pool.spawn_observed_job(
            format!("dev rename {} -> {}", request.old, request.new),
            move |ctx| {
                let cancelled = || stop.load(Ordering::SeqCst) || ctx.is_cancelled();
                let report = |fraction: f32, text: &str| {
                    *shown.lock().unwrap_or_else(|e| e.into_inner()) = (fraction, text.into());
                    ctx.set_progress(fraction, text);
                };
                let result = plan(
                    &request,
                    &Watch {
                        cancelled: &cancelled,
                        report: &report,
                    },
                );
                let summary = match &result {
                    Ok(_) => Ok("rename planned".to_string()),
                    Err(e) => Err(e.to_string()),
                };
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                summary
            },
        )?;
        Ok(Self {
            observer,
            cancel,
            stage,
            slot,
        })
    }

    /// Progress from 0 to 1 and what is happening.
    pub(crate) fn stage(&self) -> (f32, String) {
        self.stage.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The result, once the worker has finished.
    pub(crate) fn poll(&self) -> Option<Result<Planned, PlanError>> {
        if !matches!(self.observer.phase(), BackgroundJobPhase::Finished(_)) {
            return None;
        }
        if self.observer.cancellation_requested() {
            return Some(Err(PlanError::Cancelled));
        }
        let result = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        Some(result.unwrap_or_else(|| {
            Err(PlanError::Refused(format!(
                "Rename planning stopped without a result: {}",
                self.observer.info().summary
            )))
        }))
    }
}
