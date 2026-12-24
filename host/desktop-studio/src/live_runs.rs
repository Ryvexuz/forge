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
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::agent_studio_tools::access::FilePolicy;
use crate::bridge_jobs::{BridgeJob, BridgeJobContext, BridgeJobError};
use crate::game_bundle_bridge::LEVEL_FILE;
use crate::geo_real_import::{
    self, GEO_IMPORTED_TERRAIN_DOC_KEY, LAST_IMPORTED_TERRAIN_GRID_URI, LAST_IMPORTED_TERRAIN_URI,
    TerrainReference,
};
use crate::iw6_script::clean;
use crate::jobs_panel::{JobCancelToken, PublicationOutcome};
pub use crate::live_adapters::sim_case;
use crate::live_script::{BridgeCall, Destination, LIVE_VERBS, LiveOutput, LiveRun, StagedOutput};
use crate::project_docs::artifact_index::ArtifactIndex;
use crate::studio_shell::StudioId;
use crate::{DesktopStudioApp, SessionIdentity, project_docs};
use asset_db::AssetRecord;
use foundation::sha256::sha256;

/// The script reports the same diagnostic in either case. F9 also distinguishes
/// a stale result from a failure to compute or install a current result.
enum LiveFailure {
    Failed(String),
    Discarded(String),
    Cancelled,
}

impl From<String> for LiveFailure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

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

/// The owner rechecks only this run's inputs. Editing a different studio,
/// adding another run's artifacts or moving the playhead need not block it.
type SourceCheck = Box<dyn FnOnce(&DesktopStudioApp) -> Result<bool, String> + Send>;

fn watch_source<T: PartialEq + Send + 'static>(
    app: &DesktopStudioApp,
    read: impl Fn(&DesktopStudioApp) -> Result<T, String> + Send + 'static,
) -> Result<SourceCheck, String> {
    let initial = read(app)?;
    Ok(Box::new(move |app| Ok(initial == read(app)?)))
}

/// Compare file identity and revision without rereading large movies or meshes
/// on the frame thread. This is a stale-input check, not a filesystem lock.
#[derive(PartialEq)]
struct InputFile {
    path: PathBuf,
    id: foundation::file_id::FileId,
    bytes: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

fn input_file(app: &DesktopStudioApp, path: &Path) -> Result<InputFile, String> {
    file_revision(app.session_files.policy.as_ref(), path)
}

fn file_revision(policy: Option<&FilePolicy>, path: &Path) -> Result<InputFile, String> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let failed = |e| format!("cannot check {}: {e}", path.display());
    let path = std::path::absolute(path).map_err(failed)?;
    if let Some(policy) = policy {
        policy.check(&path)?;
    }
    // Checked before opening: opening a pipe would block.
    if !path.metadata().map_err(failed)?.is_file() {
        return Err(format!("{} is no longer a file", path.display()));
    }
    let file = std::fs::File::open(&path).map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    let id = foundation::file_id::FileId::from_file(&file).map_err(failed)?;
    Ok(InputFile {
        path,
        id,
        bytes: meta.len(),
        modified: meta.modified().map_err(failed)?,
        #[cfg(unix)]
        ctime: (meta.ctime(), meta.ctime_nsec()),
        #[cfg(not(unix))]
        created: meta.created().ok(),
    })
}

/// Pin a user's file choice before handing a read to the pool. In particular
/// a DEM may be replaced while waiting in the queue or during a long warp.
pub(crate) struct LiveFile {
    selected: InputFile,
    policy: Option<FilePolicy>,
}

impl LiveFile {
    pub(crate) fn capture(app: &DesktopStudioApp, path: &Path) -> Result<Self, String> {
        Ok(Self {
            selected: input_file(app, path)?,
            policy: app.session_files.policy.clone(),
        })
    }

    pub(crate) fn read<T>(
        self,
        load: impl FnOnce(&Path) -> Result<T, String>,
    ) -> Result<T, String> {
        let path = &self.selected.path;
        let check = || {
            if file_revision(self.policy.as_ref(), path)? != self.selected {
                return Err(format!("live source changed: {}", path.display()));
            }
            Ok(())
        };
        check()?;
        let result = load(path);
        check()?;
        result
    }

    /// Reuse the F7 choice only for this exact document and file revision.
    /// Concurrent live workers must agree on the first observed grid.
    pub(crate) fn terrain_refresh(
        &self,
        app: &DesktopStudioApp,
    ) -> Option<Arc<OnceLock<TerrainReference>>> {
        let refresh = app.live_runs.terrain_refresh.as_ref()?;
        (refresh.session == app.session_identity
            && self.selected == refresh.file
            && app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).as_ref() == Some(&refresh.document))
        .then(|| refresh.observed.clone())
    }
}

struct TerrainRefresh {
    session: SessionIdentity,
    document: String,
    file: InputFile,
    observed: Arc<OnceLock<TerrainReference>>,
}

#[derive(PartialEq)]
struct TerrainSource {
    // A successful live publication also updates this project document.
    document: Option<String>,
    imported: Option<AssetRecord>,
    grid: Option<AssetRecord>,
    file: Option<InputFile>,
    preset: Option<(String, u32, u64)>,
}

fn terrain_source(
    app: &DesktopStudioApp,
    explicit: Option<&Path>,
) -> Result<TerrainSource, String> {
    let doc = &app.workspace.context.doc;
    let mut source = TerrainSource {
        document: app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY),
        imported: doc.db.get_by_uri(LAST_IMPORTED_TERRAIN_URI).cloned(),
        grid: None,
        file: None,
        preset: None,
    };
    if let Some(path) = explicit {
        source.file = Some(input_file(app, path)?);
    } else if let Some(info) = app.remembered_geo_terrain()? {
        // Match the bridge's actual input. A cached warp remains usable even
        // when the original raster is offline.
        if geo_real_import::last_imported_terrain_grid(doc)?
            .is_some_and(|grid| grid.asset_name == info.name)
        {
            source.grid = doc.db.get_by_uri(LAST_IMPORTED_TERRAIN_GRID_URI).cloned();
        } else {
            source.file = Some(input_file(app, &info.dem_path)?);
        }
    } else {
        let geo = &app.workspace.interactive.geo;
        source.preset = Some((
            geo.preset_name().to_owned(),
            geo.elevation_scale.to_bits(),
            geo.seed,
        ));
    }
    Ok(source)
}

fn watch_live_inputs(
    app: &DesktopStudioApp,
    run: &LiveRun,
    input: Option<&Path>,
) -> Result<SourceCheck, String> {
    // A blocking script holds exclusive access to all documents throughout
    // computation. File-backed sources can still change independently.
    // Both Sim paths also validate preexisting dependencies before dispatch.
    if !app.live_runs.background && !matches!(run.area, "msh" | "geo" | "media" | "daw" | "sim") {
        return Ok(Box::new(|_| Ok(true)));
    }
    match run.area {
        "game" => {
            let name = run.name.clone();
            watch_source(app, move |app| Ok(app.export_playable_level(&name)))
        }
        "dcc" => watch_source(app, |app| {
            Ok(app.model.as_ref().map(|m| sha256(m.serialize().as_bytes())))
        }),
        "image" => watch_source(app, |app| {
            let canvas = &app.workspace.interactive.paint;
            Ok(match app.image_layer_digest() {
                Some(digest) => (Some(digest), None),
                None => (
                    None,
                    Some((
                        canvas.width,
                        canvas.height,
                        sha256(canvas.pixels.as_flattened()),
                    )),
                ),
            })
        }),
        "eda" => watch_source(app, |app| {
            app.eda_board_doc()
                .map(|board| board.revision_sha256())
                .transpose()
        }),
        "cad" => watch_source(app, |app| {
            app.active_cad_part()
                .map(|part| Ok((part.revision(), part.state_digest()?)))
                .transpose()
        }),
        "sim" => {
            let name = run.name.clone();
            watch_source(app, move |app| {
                sim_case::check_manifest_edges(&app.workspace.context.doc.db, &name)?;
                project_docs::sim_analysis::dirty_digest(app)
            })
        }
        "geo" => {
            let file = input.map(Path::to_owned);
            let mut initial = terrain_source(app, file.as_deref())?;
            Ok(Box::new(move |app| {
                let current = terrain_source(app, file.as_deref())?;
                // A sibling run may have synced the imported terrain while
                // we were queued. Accept exactly that document, still checking
                // the import record, grid and any external source revision.
                if initial.document != current.document
                    && let Some(info) =
                        geo_real_import::last_imported_terrain(&app.workspace.context.doc)?
                {
                    initial.document = Some(geo_real_import::encode_remembered_terrain(&info)?);
                }
                Ok(initial == current)
            }))
        }
        "msh" => {
            let path = input.ok_or("missing MSH source path")?.to_owned();
            watch_source(app, move |app| input_file(app, &path))
        }
        "daw" => {
            use crate::live_adapters::daw_mixdown::capture_inserts;

            let ws = app.daw_workspace().ok_or("no DAW song is open")?;
            // Keep allocation identity, not the PCM owned by a cancelled or
            // finished render. This weak reference also prevents Arc::get_mut
            // from editing a ready result's source in place before adoption.
            let project = Arc::downgrade(&ws.project_snapshot());
            let bpm = ws.bpm().to_bits();
            let plugins = capture_inserts(ws).map_err(|e| e.to_string())?;
            Ok(Box::new(move |app| {
                let Some(ws) = app.daw_workspace() else {
                    return Ok(false);
                };
                // Master controls live outside Project. Normalization absorbs
                // positive gain, but a muted master cannot be delivered.
                Ok(project.ptr_eq(&Arc::downgrade(&ws.project_snapshot()))
                    && bpm == ws.bpm().to_bits()
                    && !ws.master_mute()
                    && ws.master_gain() != 0.0
                    && plugins == capture_inserts(ws).map_err(|e| e.to_string())?)
            }))
        }
        "media" => watch_source(app, |app| {
            let clips = &app.workspace.interactive.media.clips;
            let bound = app.media_import.bindings(clips);
            let mut files = Vec::with_capacity(bound.len());
            for binding in bound.values() {
                app.media_import.access.check(&binding.path)?;
                files.push(input_file(app, &binding.path)?);
            }
            Ok((project_docs::media_ws::delivery_digest(app, &bound)?, files))
        }),
        area => Err(format!("unknown live source {area}")),
    }
}

/// A live run that has not been published yet.
struct ActiveRun {
    /// The project that was open when the run started.
    project: PathBuf,
    session: SessionIdentity,
    source: SourceCheck,
    index: ArtifactIndex,
    area: &'static str,
    destination: Destination,
    /// `<area>/<name>`, for messages.
    title: String,
    job: BridgeJob<FinishedRun, String>,
    // The generic bridge claim only merges into our private DB clone. Keep
    // the host token live through validation of the public file set.
    cancel: Option<JobCancelToken>,
}

/// The app's background live runs.
#[derive(Default)]
pub(crate) struct State {
    completions: CompletionQueue,
    active: Vec<ActiveRun>,
    terrain_refresh: Option<TerrainRefresh>,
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
        // The queued closure, running writer or completed result owns its
        // StagedOutput until it stops. Never race that owner to delete files.
        for run in &self.active {
            run.job.cancel();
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
    } = output.write_bridge(|dir| bridge(ctx, dir, db))?;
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
    /// Only a user's reload of the same named project and identical authored
    /// terrain can refresh an existing selection. Ordinary Open, a settings
    /// import or a document supplied by the replacement cannot authorize it.
    pub(crate) fn remember_terrain_refresh(&mut self, prior: Option<String>) {
        self.live_runs.terrain_refresh = None;
        let Some(document) = prior else { return };
        if self.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).as_ref() != Some(&document) {
            return;
        }
        let Ok(info) = geo_real_import::decode_remembered_terrain(&document) else {
            return;
        };
        if info.source.is_none() || info.adapter_error.is_some() {
            return;
        }
        // Check permission and record only file metadata here. The DEM is
        // opened, hashed and checked on the subsequent live worker.
        let Ok(file) = input_file(self, &info.dem_path) else {
            return;
        };
        self.live_runs.terrain_refresh = Some(TerrainRefresh {
            session: self.session_identity.clone(),
            document,
            file,
            observed: Arc::default(),
        });
    }

    /// Called only after a replacement was validated and installed. Queued
    /// jobs must not start reading files or loading plug-ins from the retired
    /// session. Finished jobs still report their discarded results on drain.
    pub(crate) fn retire_session_live_runs(&self) {
        for run in &self.live_runs.active {
            if run.session == self.session_identity && !run.job.is_finished() {
                run.job.cancel_in_pool(&self.bg_pool);
            }
        }
    }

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
        self.run_live_with_file(run, None)
    }

    pub(crate) fn run_live_with_file(
        &mut self,
        run: LiveRun,
        input: Option<&Path>,
    ) -> Result<String, String> {
        let run = self.spawn_live(run, input)?;
        if self.live_runs.background {
            Ok(self.track_live(run))
        } else {
            self.publish_live(run).map_err(|error| match error {
                LiveFailure::Failed(message) | LiveFailure::Discarded(message) => message,
                LiveFailure::Cancelled => BridgeJobError::<String>::Cancelled.to_string(),
            })
        }
    }

    fn spawn_live(&mut self, run: LiveRun, input: Option<&Path>) -> Result<ActiveRun, String> {
        let project = self
            .project_path()
            .ok_or("save the project first (project_save_as <path>)")?;
        let destination = Destination::new(&project, run.area, &run.name)?;
        let title = format!("{}/{}", run.area, run.name);
        let target = destination.path();
        if let Some(other) = self.live_runs.active.iter().find(|active| {
            active.session == self.session_identity && active.destination.path() == target
        }) {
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
        // An indexed bundle can itself supply the open level. Edits to it are
        // saved explicitly, never by exporting over it.
        if run.area == "game" {
            self.open_level_source()
                .check_outputs([target.join(LEVEL_FILE).as_path()])?;
        }
        // Publishing reads the index again. A damaged one is refused up front.
        let index = self.artifact_index()?;
        let source = watch_live_inputs(self, &run, input)?;
        let output = StagedOutput::create(destination.clone())?;
        let bridge = run.bridge;
        let job = BridgeJob::spawn_derived(
            &mut self.bg_pool,
            format!("live-{}-{}", run.area, run.name),
            &self.workspace.context.doc.db,
            move |ctx, _, db| {
                let result = run_bridge(ctx, db, bridge, output)?;
                // The bridge owns every record in its initially empty DB,
                // including dependencies with no corresponding file.
                let records = db.records().map(|record| record.id).collect();
                Ok((result, records))
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(ActiveRun {
            project,
            session: self.session_identity.clone(),
            source,
            index,
            area: run.area,
            destination,
            title,
            job,
            cancel: None,
        })
    }

    /// Leaves `run` to the frame loop and the jobs panel.
    fn track_live(&mut self, mut run: ActiveRun) -> String {
        let job_id = run.job.job_id();
        // Unlike the pool's flag, the token also stops a finished run that has
        // not been published.
        run.cancel = Some(self.jobs_panel.register_publication(&run.job));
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
        let title = run.title.clone();
        // Tracking displayed a start notice, so a visible save warning must
        // be newer. Keep it first, along with any new artifact or cleanup advice.
        let save_notice = self
            .showing_project_save_warning()
            .then(|| self.mode_status.clone());
        let same_session = run.session == self.session_identity;
        let report = same_session && save_notice.is_none();
        let status = match self.publish_live(run) {
            Ok(_) => {
                if let Some(notice) = &save_notice {
                    self.mode_status = format!("{notice}. {}", self.mode_status);
                }
                PublicationOutcome::Published
            }
            Err(LiveFailure::Cancelled) => {
                if report {
                    self.mode_status = format!("Cancelled live run {title}");
                }
                PublicationOutcome::Cancelled
            }
            Err(LiveFailure::Discarded(message)) => PublicationOutcome::Discarded(message),
            Err(LiveFailure::Failed(message)) => PublicationOutcome::Failed(message),
        };
        // Losing a result is worth saying even next to a save warning.
        if same_session
            && let PublicationOutcome::Failed(message) | PublicationOutcome::Discarded(message) =
                &status
        {
            self.show_ui_error(&format!("Live run {title} failed"), message);
            if let Some(notice) = &save_notice {
                self.mode_status = format!("{notice}. {}", self.mode_status);
            }
        }
        self.jobs_panel
            .finish_publication(job_id, status, &self.bg_pool);
        if self.jobs_panel.is_open()
            && let Err(message) = self.refresh_jobs_panel()
            && report
        {
            self.show_ui_error("Jobs panel", &message);
        }
    }

    /// Waits for `run` and publishes its result into the open project.
    fn publish_live(&mut self, run: ActiveRun) -> Result<String, LiveFailure> {
        if run.job.is_cancelled() {
            return Err(LiveFailure::Cancelled);
        }
        if self.session_identity != run.session
            || self.project_path().as_ref() != Some(&run.project)
        {
            return Err(LiveFailure::Discarded(
                "another project is open now, so its result was discarded".into(),
            ));
        }
        let mut db = self.workspace.context.doc.db.clone();
        let FinishedRun {
            mut output,
            reply,
            status,
        } = run
            .job
            .wait_and_commit(&mut db)
            .map_err(|err| match err {
                BridgeJobError::Cancelled => LiveFailure::Cancelled,
                other => LiveFailure::Failed(other.to_string()),
            })?
            .output;

        let mut index = self.artifact_index()?;
        output
            .check_destination(&run.index, &index)
            .map_err(LiveFailure::Discarded)?;
        let old_count = index.len();
        let mut prev_geo_doc = None;
        // A clip can refer to a previous movie delivery, a DAW master or an
        // individual stem. The open level can come from a previous game bundle.
        // Resolve the current binding or level at the last owner check.
        let guarded_targets =
            matches!(run.area, "media" | "daw" | "game").then(|| output.target_paths());
        let before_install = || {
            // Hashing the old destinations may itself take long enough for a
            // source to change or for a detached panel token to be cancelled.
            let cancelled = || {
                run.cancel
                    .as_ref()
                    .is_some_and(JobCancelToken::is_cancelled)
            };
            if cancelled() {
                return Err(LiveFailure::Cancelled);
            }
            let current = (run.source)(self).and_then(|current| {
                // A previously indexed mix may itself be a clip in this edit. A
                // bundled level may have been opened since the run started.
                if current && let Some(targets) = &guarded_targets {
                    let sources = if run.area == "game" {
                        self.open_level_source()
                    } else {
                        self.export_sources()
                    };
                    sources.check_outputs(targets.iter().map(PathBuf::as_path))?;
                }
                Ok(current)
            });
            if cancelled() {
                return Err(LiveFailure::Cancelled);
            }
            if !current.map_err(|err| {
                LiveFailure::Discarded(format!(
                    "source check failed, so the result was discarded: {err}"
                ))
            })? {
                return Err(LiveFailure::Discarded(
                    "the live source changed, so its result was discarded".into(),
                ));
            }
            if run.area == "geo" {
                let prev = self.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY);
                self.sync_remembered_geo_terrain_doc()?;
                prev_geo_doc = Some(prev);
            }
            Ok(())
        };
        let publish_result =
            output
                .publish_checked(&mut index, before_install)
                .and_then(|(files, changed)| {
                    let added = index.len() > old_count;
                    self.set_artifact_index(index)?;
                    Ok((files, changed, added))
                });
        let (files, changed, added) = match publish_result {
            Ok(result) => result,
            Err(LiveFailure::Failed(mut err)) => {
                if let Some(prev) = prev_geo_doc {
                    match prev {
                        Some(text) => {
                            if let Err(restore) =
                                self.set_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, text)
                            {
                                err.push_str(&format!(
                                    "; failed to restore terrain document: {restore}"
                                ));
                            }
                        }
                        None => {
                            let _ = self.remove_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY);
                        }
                    }
                }
                return Err(LiveFailure::Failed(output.rollback_error(err)));
            }
            // The final guard failed before any install or document mutation.
            Err(error) => return Err(error),
        };
        let cleanup = output.keep();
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
        if let Some(warning) = cleanup {
            add_publication_notice(&mut self.mode_status, run.area, &warning);
            response.push_str(";cleanup_warning=");
            response.push_str(&clean(&warning));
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

#[cfg(test)]
mod live_generation {
    use super::*;
    use std::fs;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    #[test]
    fn dropping_the_app_cannot_remove_a_running_writers_staging_directory() {
        let root = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "live-shutdown",
        );
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&root.join("late.bssession")).unwrap();
        let (started, ready) = channel();
        let (release, wait) = channel();
        let (written, outcome) = channel();
        let run = LiveRun {
            area: "geo",
            name: "late".into(),
            bridge: Box::new(move |ctx, dir, _| {
                ctx.live_step(0.1, "writing")?;
                let dir = dir.begin()?;
                fs::write(dir.join("first.bin"), [17; 200]).unwrap();
                started.send(dir.to_owned()).unwrap();
                wait.recv_timeout(Duration::from_secs(30)).unwrap();
                // A native write can complete before its next cancellation point.
                written
                    .send(fs::write(dir.join("last.bin"), [42; 200]))
                    .unwrap();
                ctx.live_step(0.8, "finished writing")?;
                Err("expected cancellation on close".into())
            }),
        };
        app.with_background_live_runs("geo_live_terrain late", |app| app.run_live(run))
            .unwrap();
        let dir = ready.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(app);
        let first = fs::read(dir.join("first.bin"));
        release.send(()).unwrap();
        outcome
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();
        assert_eq!(first.unwrap(), [17; 200]);
        let deadline = Instant::now() + Duration::from_secs(30);
        while root.join("late_artifacts").exists() {
            assert!(
                Instant::now() < deadline,
                "worker staging survived shutdown"
            );
            std::thread::sleep(Duration::from_millis(3));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
