//! Live runs in the background, and the queue that brings finished background
//! work back to the frame loop.
//!
//! [`DesktopStudioApp::run_live`] runs a bridge that `live_script` prepared.
//! Scripts and agents wait for the result, because their next step may use it.
//! For a line the UI runs, it returns once the job has started: the jobs panel
//! shows the progress and can cancel it, and a later frame publishes the result.
//!
//! Only the main thread publishes. It reads the artifact index and the `AssetDb`
//! at that point, not when the run starts, so overlapping runs keep each other's
//! entries. A run whose project is no longer the open one is discarded.
//!
//! # Completion queue
//!
//! A background job hands its result to the app by pushing a closure onto the
//! [`CompletionQueue`] from [`State::completions`]. The frame loop runs it on the
//! main thread. Opening or closing a project replaces the app and its queue, so a
//! completion from the old project never runs in the new one.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::DesktopStudioApp;
use crate::bridge_jobs::{BridgeJob, BridgeJobContext};
use crate::geo_real_import::GEO_IMPORTED_TERRAIN_DOC_KEY;
use crate::iw6_script::clean;
pub use crate::live_adapters::sim_case;
use crate::live_script::{BridgeCall, Destination, LIVE_VERBS, LiveOutput, LiveRun, StagedOutput};
use crate::studio_shell::StudioId;

type Completion = Box<dyn FnOnce(&mut DesktopStudioApp) + Send>;

/// Work for the main thread, pushed from any thread and run by the next frame.
#[derive(Clone, Default)]
pub(crate) struct CompletionQueue(Arc<Mutex<VecDeque<Completion>>>);

impl CompletionQueue {
    /// Queues `completion`. It never runs if the project is closed first.
    pub(crate) fn push(&self, completion: impl FnOnce(&mut DesktopStudioApp) + Send + 'static) {
        self.lock().push_back(Box::new(completion));
    }

    fn pop(&self) -> Option<Completion> {
        self.lock().pop_front()
    }

    fn len(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Completion>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the worker hands to the main thread.
struct FinishedRun {
    output: StagedOutput,
    reply: String,
    status: String,
}

/// A live run that has not been published yet.
struct ActiveRun {
    /// The project that was open when the run started.
    project: PathBuf,
    area: &'static str,
    destination: Destination,
    /// `<area>/<name>`, for messages.
    title: String,
    /// The folder the worker writes into.
    staging: PathBuf,
    job: BridgeJob<FinishedRun, String>,
}

/// The app's background live runs.
#[derive(Default)]
pub(crate) struct State {
    completions: CompletionQueue,
    active: Vec<ActiveRun>,
    /// Set while the UI runs a live verb: the run is started, not waited for.
    background: bool,
}

impl State {
    /// A handle that background work uses to reach the main thread.
    pub(crate) fn completions(&self) -> CompletionQueue {
        self.completions.clone()
    }
}

impl Drop for State {
    /// The project is closing. Nothing that is still running gets published.
    fn drop(&mut self) {
        for run in self.active.drain(..) {
            run.job.cancel();
            run.destination.clear_abandoned(&run.staging);
        }
    }
}

/// The worker's part of a run. `output` clears the staging folder if this fails
/// or the result is discarded.
fn run_bridge(
    ctx: &BridgeJobContext<'_>,
    db: &mut asset_db::AssetDb,
    bridge: BridgeCall,
    mut output: StagedOutput,
) -> Result<FinishedRun, String> {
    let LiveOutput {
        files,
        reply,
        status,
    } = bridge(ctx, &output.bridge_dir(), db)?;
    let count = files.len();
    for (index, (uri, staged)) in files.into_iter().enumerate() {
        let checked = index as f32 / count as f32;
        ctx.live_step(
            0.8 + 0.19 * checked,
            format!("checking artifact {} of {count}", index + 1),
        )?;
        output.add_file(&uri, staged, Some(ctx))?;
    }
    ctx.live_step(0.99, format!("checked {count} artifacts"))?;
    Ok(FinishedRun {
        output,
        reply,
        status,
    })
}

/// Thermal results end with a pass/fail verdict. Keep that verdict intact
/// when publishing also needs a save or recovery notice. Other live views
/// identify the completed run by the beginning of the status line.
fn add_publication_notice(status: &mut String, area: &str, notice: &str) {
    if area == "eda" {
        *status = format!("{notice} {status}");
    } else {
        status.push_str(". ");
        status.push_str(notice);
    }
}

impl DesktopStudioApp {
    /// The live verb for the open document and the arguments Studio can fill in.
    /// `true` means the verb still needs input only the user has.
    pub(crate) fn live_document_verb(&self) -> Option<(&'static str, &'static str, bool)> {
        Some(match self.active_studio {
            StudioId::Dcc if self.model_visible => ("dcc_live_lod", "model", false),
            StudioId::Dcc => ("dcc_live_bundle", "level", false),
            StudioId::ImageTexture if self.showing_game() => ("dcc_live_bundle", "level", false),
            StudioId::ImageTexture => ("image_live_pbr", "paint", false),
            StudioId::Audio => ("daw_live_mixdown", "song", false),
            StudioId::Media => ("media_live_delivery", "timeline", false),
            StudioId::Geo if self.has_imported_geo_terrain() => {
                ("geo_live_terrain", "terrain", false)
            }
            StudioId::Geo => ("geo_live_terrain", "terrain ", true),
            StudioId::Eda => ("eda_live_thermal", "board ", true),
            StudioId::Cad => ("cad_live_fem", "part ", true),
            StudioId::SimAnalysis if crate::verb_registry::find("sim_live_case").is_some() => {
                ("sim_live_case", "sim", false)
            }
            StudioId::SimAnalysis | StudioId::DevSelfHost => return None,
        })
    }

    /// Runs `line` through `run`. If its verb is a live one, the run is started
    /// in the background. Any other verb, such as a workflow with live steps,
    /// still waits for the live runs it makes.
    pub(crate) fn with_background_live_runs<T>(
        &mut self,
        line: &str,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let verb = line.split_whitespace().next().unwrap_or_default();
        self.live_runs.background = LIVE_VERBS.contains(&verb) || verb == "sim_live_case";
        let result = run(self);
        self.live_runs.background = false;
        result
    }

    /// Runs a prepared bridge as a background job. The files, the artifact index
    /// and the project's `AssetDb` change together or not at all.
    ///
    /// Waits for the job and returns its reply, or returns the job's number at
    /// once when the UI asked for the run.
    pub(crate) fn run_live(&mut self, run: LiveRun) -> Result<String, String> {
        let run = self.spawn_live(run)?;
        if self.live_runs.background {
            Ok(self.track_live(run))
        } else {
            self.publish_live(run)
        }
    }

    fn spawn_live(&mut self, run: LiveRun) -> Result<ActiveRun, String> {
        let project = self
            .project_path()
            .ok_or("save the project first (project_save_as <path>)")?;
        let destination = Destination::new(&project, run.area, &run.name)?;
        let title = format!("{}/{}", run.area, run.name);
        let target = destination.path();
        if let Some(other) = self
            .live_runs
            .active
            .iter()
            .find(|active| active.destination.path() == target)
        {
            let state = if other.job.is_cancelled() {
                "still stopping"
            } else {
                "already running"
            };
            return Err(format!(
                "live run {title} is {state} (job #{})",
                other.job.job_id()
            ));
        }
        // Publishing reads the index again. A damaged one is refused up front.
        self.artifact_index()?;

        let output = StagedOutput::create(destination.clone())?;
        let staging = output.staging().to_owned();
        let bridge = run.bridge;
        let job = BridgeJob::spawn_with_context(
            &mut self.bg_pool,
            format!("live-{}-{}", run.area, run.name),
            move |ctx, db| run_bridge(ctx, db, bridge, output),
        )
        .map_err(|e| e.to_string())?;
        Ok(ActiveRun {
            project,
            area: run.area,
            destination,
            title,
            staging,
            job,
        })
    }

    /// Leaves `run` to the frame loop and the jobs panel.
    fn track_live(&mut self, run: ActiveRun) -> String {
        let job_id = run.job.job_id();
        // Unlike the pool's flag, the token also stops a finished run that has
        // not been published.
        let token = run.job.cancel_token();
        self.jobs_panel
            .register_cancel_fn(job_id, move || token.cancel());
        let completions = self.live_runs.completions();
        run.job
            .on_finished(move || completions.push(move |app| app.finish_tracked_live(job_id)));
        self.mode_status = format!("Started live run {} (job #{job_id})", run.title);
        self.live_runs.active.push(run);
        format!("job={job_id}")
    }

    fn finish_tracked_live(&mut self, job_id: u64) {
        let active = &mut self.live_runs.active;
        let Some(at) = active.iter().position(|run| run.job.job_id() == job_id) else {
            return;
        };
        let run = active.remove(at);
        self.jobs_panel.unregister_cancel_token(job_id);
        let title = run.title.clone();
        let cancelled = run.job.is_cancelled();
        match self.publish_live(run) {
            Ok(_) => {}
            Err(_) if cancelled => self.mode_status = format!("Cancelled live run {title}"),
            Err(message) => self.show_ui_error(&format!("Live run {title} failed"), &message),
        }
        if self.jobs_panel.is_open()
            && let Err(message) = self.refresh_jobs_panel()
        {
            self.show_ui_error("Jobs panel", &message);
        }
    }

    /// Waits for `run` and publishes its result into the open project.
    fn publish_live(&mut self, run: ActiveRun) -> Result<String, String> {
        if self.project_path().as_ref() != Some(&run.project) {
            return Err("another project is open now, so its result was discarded".into());
        }
        let mut db = self.workspace.context.doc.db.clone();
        let FinishedRun {
            mut output,
            reply,
            status,
        } = run
            .job
            .wait_and_commit(&mut db)
            .map_err(|e| e.to_string())?
            .output;

        let mut index = self.artifact_index()?;
        let old_count = index.len();
        let prev_geo_doc = if run.area == "geo" {
            let prev = self.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY);
            let _ = self.sync_remembered_geo_terrain_doc()?;
            Some(prev)
        } else {
            None
        };
        let publish_result = output.publish(&mut index).and_then(|(files, changed)| {
            let added = index.len() > old_count;
            self.set_artifact_index(index)?;
            Ok((files, changed, added))
        });
        let (files, changed, added) = match publish_result {
            Ok(result) => result,
            Err(err) => {
                if let Some(prev) = prev_geo_doc {
                    match prev {
                        Some(text) => {
                            let _ = self.set_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, text);
                        }
                        None => {
                            let _ = self.remove_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY);
                        }
                    }
                }
                return Err(output.rollback_error(err));
            }
        };
        output.keep();
        self.workspace.context.doc.db = db;
        self.mode_status = status;
        let mut response = format!(
            "{reply};files={files};dir={}",
            clean(run.destination.relative_dir())
        );
        if changed || added {
            let warning = if changed {
                "Older saves may refer to previous live artifacts. Save the project to update its index."
            } else {
                "Save the project to keep the new artifact records. Reopening without saving leaves these files unowned."
            };
            add_publication_notice(&mut self.mode_status, run.area, warning);
            response.push_str(";warning=");
            response.push_str(warning);
        }
        Ok(response)
    }

    /// Runs the completions that are waiting. One that a completion queues runs
    /// in the next frame.
    pub(crate) fn drain_completions(&mut self) {
        for _ in 0..self.live_runs.completions.len() {
            // Taken one at a time from the current app's queue, because a
            // completion may open another project.
            let Some(completion) = self.live_runs.completions.pop() else {
                return;
            };
            completion(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_notices_keep_the_thermal_verdict_and_the_run_name() {
        for verdict in ["pass", "fail"] {
            let summary = format!("Live EDA thermal board: max 98.1 C, {verdict}");
            let mut status = summary.clone();
            add_publication_notice(&mut status, "eda", "Save the project.");
            add_publication_notice(&mut status, "eda", "Backup retained.");
            assert_eq!(
                status,
                format!("Backup retained. Save the project. {summary}")
            );
        }
        let mut status = "Live game bundle level: ready".to_owned();
        add_publication_notice(&mut status, "game", "Save the project.");
        assert_eq!(status, "Live game bundle level: ready. Save the project.");
    }

    #[test]
    fn completions_run_in_order_and_later_ones_wait_a_frame() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let queue = app.live_runs.completions();
        let nested = queue.clone();
        let worker = std::thread::spawn(move || {
            nested.clone().push(move |app| {
                app.mode_status = "first".into();
                nested.push(|app| app.mode_status.push_str(" nested"));
            });
            queue.push(|app| app.mode_status.push_str(" second"));
        });
        worker.join().expect("worker");
        app.drain_completions();
        assert_eq!(app.mode_status, "first second");
        app.drain_completions();
        assert_eq!(app.mode_status, "first second nested");
    }

    #[test]
    fn completions_do_not_cross_into_another_project() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let queue = app.live_runs.completions();
        // One opens another project. The next one belonged to the old project.
        queue.push(|app| app.new_project().expect("new project"));
        queue.push(|app| app.mode_status = "stale".into());
        app.drain_completions();
        queue.push(|app| app.mode_status = "stale".into());
        app.step_and_render().expect("render");
        assert_eq!(app.mode_status, "New untitled project");
    }
}
