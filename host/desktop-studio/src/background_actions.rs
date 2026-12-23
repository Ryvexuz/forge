//! Slow UI actions on the job pool.
//!
//! # Mesh import
//!
//! [`DesktopStudioApp::start_mesh_import`] reads an OBJ or GLB file and builds
//! its cluster DAG on a worker. A later frame installs the finished mesh on the
//! main thread, through the completion queue in `live_runs`. Until then the
//! current scene stays as it is, and it is also kept if the import fails or is
//! cancelled.
//!
//! One import runs at a time: starting another cancels the first, so the scene
//! always ends up showing the file that was picked last. Loading or closing a
//! project cancels the import too.
//!
//! # MP4 export, game package and FEM
//!
//! Each of these [`BackgroundAction`]s copies its input when it starts, so later
//! edits do not reach it. Its worker returns a closure that publishes the result,
//! and a later frame runs that on the main thread. Exported files are built in a
//! [`StagingDir`] until then, so a job that fails or is cancelled leaves the old
//! files alone.
//!
//! One job of each kind runs at a time. A second export is refused. A new FEM
//! solve replaces the running one, and a solve whose beam was edited meanwhile is
//! discarded. Loading or closing a project cancels all of them.

use std::cell::Cell;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use adaptive_geom::{ClusterDag, SourceMesh};
use asset_db::AssetDb;
use foundation::json::{JsonValue, parse_json, to_json_canonical};
use live_link::{LiveDocument, import_glb_mesh_bytes};

use crate::DesktopStudioApp;
use crate::bridge_jobs::{BridgeJob, BridgeJobContext, BridgeJobError};
use crate::capability_pipeline::{self, FemPipelineResult};
use crate::modes_ui::resolve_scratch_file;
use crate::studio_shell::StudioMode;
use crate::studio_shell::interactive::SimStudioState;

/// Largest GLB file Studio imports, the same as for a glTF `.bin` sidecar. OBJ
/// files have their own limit in [`SourceMesh::from_obj_path`].
pub const MAX_GLB_BYTES: u64 = 128 * 1024 * 1024;

/// A GLB is read in pieces of this size, with a cancel check before each.
const READ_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// A mesh file format Studio can import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshFormat {
    /// Wavefront `.obj`.
    Obj,
    /// Binary glTF 2.0, `.glb`.
    Glb,
}

/// What a project package later needs from the imported file.
enum MeshSource {
    Obj(SourceMesh),
    Glb(Vec<u8>),
}

/// A mesh the worker has finished, ready to be shown.
struct ImportedMesh {
    file_name: String,
    source: MeshSource,
    dag: ClusterDag,
    status: String,
}

#[derive(Debug)]
struct ActiveImport {
    file_name: String,
    job: BridgeJob<ImportedMesh, String>,
}

/// A slow UI action other than the mesh import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundAction {
    ExportMp4,
    PackageGame,
    SolveFem,
}

impl BackgroundAction {
    /// The name used in status messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ExportMp4 => "MP4 export",
            Self::PackageGame => "Game package",
            Self::SolveFem => "FEM solve",
        }
    }

    const fn job_label(self) -> &'static str {
        match self {
            Self::ExportMp4 => "export-mp4",
            Self::PackageGame => "package-game",
            Self::SolveFem => "solve-fem",
        }
    }
}

/// Reports progress between two parts of the work. Fails once the job has been
/// cancelled, which ends the work.
pub(crate) type Step<'a> = &'a dyn Fn(f32, &str) -> Result<(), String>;

/// Publishes a finished action on the main thread and returns the status text.
type Publish = Box<dyn FnOnce(&mut DesktopStudioApp) -> Result<String, String> + Send>;

#[derive(Debug)]
struct ActiveAction {
    action: BackgroundAction,
    job: BridgeJob<Publish, String>,
}

/// A private folder for files that are not finished. Removed on drop.
#[derive(Debug)]
pub(crate) struct StagingDir {
    path: PathBuf,
    identity: fs::Metadata,
    keep: Cell<bool>,
}

impl StagingDir {
    /// An unused name beside `target`, so that finished files can be moved there.
    pub(crate) fn path_beside(target: &Path, purpose: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = loop {
            let name = format!(
                ".studio-{purpose}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            // A user can choose any output name, including our next temporary
            // name. A staging guard may never own the destination itself.
            if !target
                .file_name()
                .is_some_and(|leaf| leaf.to_string_lossy().eq_ignore_ascii_case(&name))
            {
                break name;
            }
        };
        match target.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(parent) => parent.join(name),
            None => Path::new(".").join(name),
        }
    }

    /// Creates the folder `path` and any missing parents.
    pub(crate) fn create(path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create output directory {}: {e}", parent.display()))?;
        }
        std::fs::create_dir(&path)
            .map_err(|e| format!("create staging folder {}: {e}", path.display()))?;
        let identity = path
            .symlink_metadata()
            .map_err(|e| format!("inspect staging folder {}: {e}", path.display()))?;
        Ok(Self {
            path,
            identity,
            keep: Cell::new(false),
        })
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// A failed rollback may leave the only copy of a user's file in here.
    pub(crate) fn preserve(&self) {
        self.keep.set(true);
    }

    pub(crate) fn cleanup(&self) -> Result<(), String> {
        if self.keep.replace(true) {
            return Ok(());
        }
        let path = &self.path;
        let failed = |e| format!("remove staging folder {}: {e}", path.display());
        let current = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        #[cfg(unix)]
        let ours = {
            use std::os::unix::fs::MetadataExt;
            self.identity.dev() == current.dev() && self.identity.ino() == current.ino()
        };
        #[cfg(not(unix))]
        let ours = self
            .identity
            .created()
            .is_ok_and(|time| current.created().ok() == Some(time));
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if current.file_attributes() & 0x400 != 0 {
                return Err(format!(
                    "staging folder {} became a reparse point",
                    path.display()
                ));
            }
        }
        if !ours || !current.is_dir() || current.is_symlink() {
            return Err(format!("staging folder {} was replaced", path.display()));
        }
        fs::remove_dir_all(path).map_err(failed)
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// The app's background UI actions. Dropping it cancels them.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Whether imports from the path prompt run in the background.
    background_imports: bool,
    import: Option<ActiveImport>,
    /// Whether the UI buttons start [`BackgroundAction`]s instead of waiting.
    background_buttons: bool,
    actions: Vec<ActiveAction>,
}

impl Drop for State {
    /// Only the worker or its completed publication owns the staging guard.
    /// Cancelling must neither race a write nor remove a name we never acquired.
    fn drop(&mut self) {
        for active in &self.actions {
            active.job.cancel();
        }
    }
}

impl State {
    /// The state for a project that replaces this one: settings, but no work.
    pub(crate) fn for_next_project(&self) -> Self {
        Self {
            background_imports: self.background_imports,
            import: None,
            background_buttons: self.background_buttons,
            actions: Vec::new(),
        }
    }

    /// Stops the running import and every other action, because the project they
    /// belong to is being replaced. The frame loop reports them as cancelled.
    pub(crate) fn cancel_import(&self) {
        if let Some(import) = &self.import {
            import.job.cancel();
        }
        for active in &self.actions {
            active.job.cancel();
        }
    }
}

/// Refuses a file that cannot be imported, without reading it.
fn check_mesh_file(format: MeshFormat, path: &Path) -> Result<(), String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    match format {
        MeshFormat::Obj => Ok(()),
        MeshFormat::Glb => check_glb_size(path, meta.len(), MAX_GLB_BYTES),
    }
}

fn check_glb_size(path: &Path, bytes: u64, max_bytes: u64) -> Result<(), String> {
    if bytes > max_bytes {
        return Err(format!(
            "GLB file {} ({bytes} bytes) exceeds the {} MiB limit",
            path.display(),
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Reads a GLB of at most `max_bytes`, even if the file grows meanwhile.
fn read_glb(
    path: &Path,
    max_bytes: u64,
    is_cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("failed to read GLB {}: {e}", path.display());
    let mut file = File::open(path).map_err(failed)?;
    let expected = file.metadata().map_err(failed)?.len();
    check_glb_size(path, expected, max_bytes)?;
    let mut bytes = Vec::with_capacity(expected as usize);
    loop {
        if is_cancelled() {
            return Err("cancelled".into());
        }
        let read = (&mut file)
            .take(READ_CHUNK_BYTES)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        check_glb_size(path, bytes.len() as u64, max_bytes)?;
        if read == 0 {
            return Ok(bytes);
        }
    }
}

/// The worker's part of an import. It gives the same mesh and status text as
/// `load_obj_from_path` and `load_glb_from_path`.
fn read_mesh(
    ctx: &BridgeJobContext<'_>,
    format: MeshFormat,
    path: &Path,
    file_name: String,
) -> Result<ImportedMesh, String> {
    ctx.set_progress(0.05, "reading the file");
    let (mesh, name, glb) = match format {
        MeshFormat::Obj => (SourceMesh::from_obj_path(path)?, file_name.clone(), None),
        MeshFormat::Glb => {
            let bytes = read_glb(path, MAX_GLB_BYTES, || ctx.is_cancelled())?;
            ctx.set_progress(0.3, "decoding the mesh");
            let decoded = import_glb_mesh_bytes(&bytes)?;
            let mesh = SourceMesh {
                positions: decoded.positions,
                normals: decoded.normals,
                colors: decoded.colors,
                indices: decoded.indices,
                is_foliage: false,
            };
            (mesh, decoded.name, Some(bytes))
        }
    };
    if ctx.is_cancelled() {
        return Err("cancelled".into());
    }
    ctx.set_progress(0.5, "building the mesh");
    let dag = ClusterDag::build(&mesh);
    let tris = mesh.indices.len();
    let (label, source) = match glb {
        Some(bytes) => ("glb", MeshSource::Glb(bytes)),
        None => ("obj", MeshSource::Obj(mesh)),
    };
    Ok(ImportedMesh {
        file_name,
        source,
        dag,
        status: format!("{label} {name} ({tris} tris)"),
    })
}

/// Frames of the reel the Media panel's MP4 button exports.
const BUTTON_MP4_FRAMES: usize = 30;

/// The solver result of the Sim panel's beam.
const BEAM_RESULT_URI: &str = "sim://fem/beam_solution.json";

/// Whether `a` and `b` describe the same beam and load.
fn same_beam(a: &SimStudioState, b: &SimStudioState) -> bool {
    let inputs = |sim: &SimStudioState| {
        (
            sim.preset_idx,
            sim.supported_strip,
            sim.load_kn,
            sim.stiffness_gpa,
            sim.length_m,
        )
    };
    inputs(a) == inputs(b)
}

/// Solves the beam in `sim`, or compares it on a finer mesh.
fn solve_beam(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    check_mesh: bool,
) -> Result<FemPipelineResult, String> {
    if check_mesh {
        capability_pipeline::check_fem_mesh(sim, doc)
    } else {
        capability_pipeline::execute_real_fem_solve(sim, doc)
    }
}

fn beam_status(
    sim: &SimStudioState,
    result: &FemPipelineResult,
    check_mesh: bool,
) -> Result<String, String> {
    if !check_mesh {
        return Ok(format!(
            "FEM 3D {} (d={:.2}mm, {} tets)",
            result.asset_uri, sim.max_deflection_mm, result.tet_count
        ));
    }
    let check = result
        .refinement
        .as_ref()
        .ok_or("missing mesh comparison")?;
    Ok(match (check.peak_change_pct, check.rms_change_pct) {
        (Some(p), Some(r)) => format!("2X MESH PEAK {p:+.1}% RMS {r:+.1}%"),
        _ => "2X MESH ZERO LOAD".into(),
    })
}

/// Publishes the beam that was solved in the worker's document `solved` to
/// `live`, as if it had been solved there. The two documents number their assets
/// and revisions differently, so the result is bound to the part in `live`.
fn publish_beam(live: &mut LiveDocument, solved: &LiveDocument, uri: &str) -> Result<(), String> {
    let (part_id, part) = solved.iter_parts().next().ok_or("missing solved part")?;
    let fem = part.fem.clone().ok_or("missing FEM result")?;
    let study = &part.fem_asset.as_ref().ok_or("missing FEM study")?.metadata;
    let study_field = |key: &str| study.get(key).ok_or(format!("FEM study lacks {key}"));
    let (load_case, modal_model) = (study_field("load_case")?, study_field("modal_model")?);
    let export = solved.db.get_by_uri(uri).ok_or("missing FEM export")?;
    let text = std::str::from_utf8(&export.payload).map_err(|e| format!("FEM export: {e}"))?;
    let Ok(JsonValue::Object(mut fields)) = parse_json(text) else {
        return Err("unreadable FEM export".into());
    };

    live.stage_update(|doc| {
        if let Some(existing) = doc.get_part(part_id) {
            doc.verified_part(part_id).map_err(|e| e.to_string())?;
            if !existing.simulation_owned {
                return Err("CAD and simulation part IDs cannot overlap".to_string());
            }
        }
        if doc.get_part(part_id).is_none_or(|existing| {
            existing.dimensions_m != part.dimensions_m
                || existing.phys.material != part.phys.material
        }) {
            doc.publish_simulation_box(
                part_id,
                part.dimensions_m,
                part.phys.material.clone(),
                part.mesh_vertices,
                part.mesh_triangles,
            )
            .map_err(|e| e.to_string())?;
        }
        let input = doc
            .verified_part(part_id)
            .map_err(|e| e.to_string())?
            .clone();
        if let Some(old) = doc.db.get_by_uri(uri)
            && (old.metadata.get("part_id").map(String::as_str) != Some(part_id)
                || doc.db.dependencies(old.id) != [input.asset_id])
        {
            return Err("FEM export URI already belongs to another asset".into());
        }
        let attached = doc
            .attach_fem_study_at(&input, fem, load_case, modal_model)
            .map_err(|e| e.to_string())?;

        let source = &attached.source;
        for (key, value) in [
            ("part_revision", JsonValue::Int(attached.revision as i64)),
            (
                "geometry_revision",
                JsonValue::Int(attached.geometry_revision as i64),
            ),
            ("source_asset", JsonValue::Int(source.id.0 as i64)),
            ("source_version", JsonValue::Int(source.version as i64)),
            (
                "source_sha256",
                JsonValue::String(source.payload_sha256.clone()),
            ),
            (
                "source_manifest_sha256",
                JsonValue::String(source.manifest_sha256.clone()),
            ),
        ] {
            fields.insert(key.into(), value);
        }
        let payload = to_json_canonical(&JsonValue::Object(fields)).map_err(|e| e.to_string())?;
        capability_pipeline::verify_fem_export(&attached, payload.as_bytes())?;

        let mut meta = export.metadata.clone();
        let origin = meta.get("origin").cloned();
        meta.extend(attached.source_metadata());
        meta.extend(origin.map(|origin| ("origin".to_string(), origin)));
        meta.insert("part_revision".into(), attached.revision.to_string());
        meta.insert(
            "geometry_revision".into(),
            attached.geometry_revision.to_string(),
        );
        let id = doc.db.upsert(uri, export.kind, payload.into_bytes(), meta);
        doc.db
            .add_dependency(id, attached.asset_id)
            .map_err(|e| e.to_string())
    })
}

impl DesktopStudioApp {
    /// Makes the MP4, game package and FEM buttons start a background job. Off
    /// by default, so scripts and headless runs see the result at once. The
    /// setting carries over when another project is opened.
    pub fn set_background_ui_actions(&mut self, on: bool) {
        self.background_actions.background_buttons = on;
    }

    #[must_use]
    pub fn background_ui_actions(&self) -> bool {
        self.background_actions.background_buttons
    }

    /// The job number of `action` if it has been started and not yet published.
    #[must_use]
    pub fn background_action_job(&self, action: BackgroundAction) -> Option<u64> {
        self.active_action(action).map(|active| active.job.job_id())
    }

    /// Cancels `action` and keeps the files and results it would have replaced.
    /// `false` if it is not running.
    pub fn cancel_background_action(&mut self, action: BackgroundAction) -> bool {
        let Some(active) = self.active_action(action) else {
            return false;
        };
        active.job.cancel_in_pool(&self.bg_pool);
        self.mode_status = format!("Cancelling {}", action.label());
        true
    }

    /// Starts solving the Sim panel's beam in the background and returns the job
    /// number. A running solve or mesh check is replaced.
    pub fn start_fem_solve(&mut self) -> Result<u64, String> {
        self.start_beam_job(false)
    }

    /// As [`Self::start_fem_solve`], but also compares the result on a finer mesh.
    pub fn start_fem_mesh_check(&mut self) -> Result<u64, String> {
        self.start_beam_job(true)
    }

    fn start_beam_job(&mut self, check_mesh: bool) -> Result<u64, String> {
        self.workspace.switch_mode(StudioMode::Sim);
        let input = self.workspace.interactive.sim.clone();
        let live_result = |app: &Self| {
            let db = &app.workspace.context.doc.db;
            db.get_by_uri(BEAM_RESULT_URI).cloned()
        };
        let previous = live_result(self);
        self.start_action(BackgroundAction::SolveFem, move |step| {
            step(0.1, "solving")?;
            let mut sim = input.clone();
            let mut solved = LiveDocument::new();
            let result = solve_beam(&mut sim, &mut solved, check_mesh)?;
            let status = beam_status(&sim, &result, check_mesh)?;
            Ok(Box::new(move |app: &mut Self| {
                // Editing the beam solves it again, and that result is newer.
                if !same_beam(&app.workspace.interactive.sim, &input)
                    || live_result(app) != previous
                {
                    return Ok("FEM result discarded: the beam was changed meanwhile".into());
                }
                let context = &mut app.workspace.context;
                publish_beam(&mut context.doc, &solved, &result.asset_uri)?;
                context.selected_uri = Some(result.asset_uri);
                sim.solve_count = app.workspace.interactive.sim.solve_count + 1;
                app.workspace.interactive.sim = sim;
                Ok(status)
            }))
        })
    }

    /// The SOLVE and 2X MESH buttons.
    pub(crate) fn solve_beam_from_ui(&mut self, check_mesh: bool) -> Result<(), String> {
        if self.background_actions.background_buttons {
            return self.start_beam_job(check_mesh).map(drop);
        }
        self.workspace.switch_mode(StudioMode::Sim);
        let sim = &mut self.workspace.interactive.sim;
        let result = solve_beam(sim, &mut self.workspace.context.doc, check_mesh)?;
        let status = beam_status(sim, &result, check_mesh);
        self.workspace.context.selected_uri = Some(result.asset_uri);
        self.mode_status = status?;
        Ok(())
    }

    /// The MP4 button of the Media panel.
    pub(crate) fn export_mp4_from_ui(&mut self) -> Result<(), String> {
        let path = resolve_scratch_file("reel_master.mp4");
        if self.background_actions.background_buttons && self.can_export_mp4_in_background() {
            return self.start_mp4_export(&path, BUTTON_MP4_FRAMES).map(drop);
        }
        let bytes = self.export_media_mp4(&path, BUTTON_MP4_FRAMES)?;
        self.mode_status = format!("MP4 exported ({bytes}B)");
        Ok(())
    }

    /// The PACKAGE GAME button.
    pub(crate) fn package_game_from_ui(&mut self) -> Result<(), String> {
        let dir = resolve_scratch_file("studio_game_pkg");
        if self.background_actions.background_buttons {
            return self.start_game_package(&dir, None).map(drop);
        }
        self.mode_status = self.export_portable_game_package(&dir, None)?;
        Ok(())
    }

    fn active_action(&self, action: BackgroundAction) -> Option<&ActiveAction> {
        let mut actions = self.background_actions.actions.iter();
        actions.find(|active| active.action == action)
    }

    /// Refuses a second `action` while one is running.
    pub(crate) fn check_action_free(&self, action: BackgroundAction) -> Result<(), String> {
        let Some(active) = self.active_action(action) else {
            return Ok(());
        };
        let state = if active.job.is_cancelled() {
            "still stopping"
        } else {
            "already running"
        };
        Err(format!(
            "{} is {state} (job #{})",
            action.label(),
            active.job.job_id()
        ))
    }

    /// Runs `work` on a worker and, in a later frame, the closure it returns on
    /// the main thread. A running job of the same action is replaced. Returns the
    /// job number.
    pub(crate) fn start_action(
        &mut self,
        action: BackgroundAction,
        work: impl FnOnce(Step<'_>) -> Result<Publish, String> + Send + 'static,
    ) -> Result<u64, String> {
        let job =
            BridgeJob::spawn_with_context(&mut self.bg_pool, action.job_label(), |ctx, _db| {
                let step = |progress: f32, summary: &str| {
                    if ctx.is_cancelled() {
                        return Err("cancelled".to_string());
                    }
                    ctx.set_progress(progress, summary);
                    Ok(())
                };
                work(&step)
            })
            .map_err(|e| e.to_string())?;
        let job_id = job.job_id();

        let actions = &mut self.background_actions.actions;
        if let Some(at) = actions.iter().position(|active| active.action == action) {
            let previous = actions.remove(at);
            self.jobs_panel
                .unregister_cancel_token(previous.job.job_id());
            previous.job.cancel_in_pool(&self.bg_pool);
        }
        // As for imports, the token also stops a job that is finished but not
        // published.
        let token = job.cancel_token();
        self.jobs_panel
            .register_cancel_fn(job_id, move || token.cancel());
        let completions = self.live_runs.completions();
        job.on_finished(move || completions.push(move |app| app.finish_action(job_id)));
        self.mode_status = format!("Started {} (job #{job_id})", action.label());
        self.background_actions
            .actions
            .push(ActiveAction { action, job });
        Ok(job_id)
    }

    fn finish_action(&mut self, job_id: u64) {
        let actions = &mut self.background_actions.actions;
        // A newer job may have replaced this one.
        let Some(at) = actions
            .iter()
            .position(|active| active.job.job_id() == job_id)
        else {
            return;
        };
        let ActiveAction { action, job } = actions.remove(at);
        self.jobs_panel.unregister_cancel_token(job_id);
        // The worker's `AssetDb` stays empty. `Publish` records the assets.
        let published = match job.wait_and_commit(&mut AssetDb::new()) {
            Ok(done) => (done.output)(self),
            Err(BridgeJobError::Cancelled) => Ok(format!("Cancelled {}", action.label())),
            Err(BridgeJobError::Bridge(message)) => Err(message),
            Err(other) => Err(other.to_string()),
        };
        match published {
            Ok(status) => self.mode_status = status,
            Err(message) => self.show_ui_error(&format!("{} failed", action.label()), &message),
        }
        if self.jobs_panel.is_open()
            && let Err(message) = self.refresh_jobs_panel()
        {
            self.show_ui_error("Jobs panel", &message);
        }
    }
}

impl DesktopStudioApp {
    /// Makes OBJ and GLB imports from the path prompt run in the background.
    /// Off by default, so scripts and headless runs see the mesh at once. The
    /// setting carries over when another project is opened.
    pub fn set_background_mesh_imports(&mut self, on: bool) {
        self.background_actions.background_imports = on;
    }

    /// The job number of the import that has not been installed yet.
    #[must_use]
    pub fn mesh_import_job(&self) -> Option<u64> {
        let import = self.background_actions.import.as_ref()?;
        Some(import.job.job_id())
    }

    /// Starts importing `path` in the background and returns the job number.
    ///
    /// A missing file or an oversized GLB is refused here, and an import that is
    /// already running then goes on. Later failures are shown in the status line.
    pub fn start_mesh_import(&mut self, format: MeshFormat, path: &Path) -> Result<u64, String> {
        check_mesh_file(format, path)?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(match format {
                MeshFormat::Obj => "mesh.obj",
                MeshFormat::Glb => "asset.glb",
            })
            .to_string();
        let (worker_path, worker_name) = (path.to_owned(), file_name.clone());
        let job = BridgeJob::spawn_with_context(
            &mut self.bg_pool,
            format!("import-{file_name}"),
            move |ctx, _db| read_mesh(ctx, format, &worker_path, worker_name),
        )
        .map_err(|e| e.to_string())?;
        let job_id = job.job_id();

        if let Some(previous) = self.background_actions.import.take() {
            self.jobs_panel
                .unregister_cancel_token(previous.job.job_id());
            previous.job.cancel_in_pool(&self.bg_pool);
        }
        // Unlike the pool's flag, the token also stops a finished import that has
        // not been installed.
        let token = job.cancel_token();
        self.jobs_panel
            .register_cancel_fn(job_id, move || token.cancel());
        let completions = self.live_runs.completions();
        job.on_finished(move || completions.push(move |app| app.finish_mesh_import(job_id)));
        self.mode_status = format!("Importing {file_name} (job #{job_id})");
        self.background_actions.import = Some(ActiveImport { file_name, job });
        Ok(job_id)
    }

    /// Cancels the running import and keeps the current scene. `false` if there
    /// is none.
    pub fn cancel_mesh_import(&mut self) -> bool {
        let Some(import) = &self.background_actions.import else {
            return false;
        };
        import.job.cancel_in_pool(&self.bg_pool);
        self.mode_status = format!("Cancelling import of {}", import.file_name);
        true
    }

    /// Imports a mesh for the path prompt, in the background if that is on.
    pub(crate) fn import_mesh_from_prompt(
        &mut self,
        format: MeshFormat,
        path: &Path,
    ) -> Result<(), String> {
        if self.background_actions.background_imports {
            return self.start_mesh_import(format, path).map(drop);
        }
        check_mesh_file(format, path)?;
        match format {
            MeshFormat::Obj => self.load_obj_from_path(path),
            MeshFormat::Glb => self.load_glb_from_path(path).map(drop),
        }
    }

    fn finish_mesh_import(&mut self, job_id: u64) {
        let import = &mut self.background_actions.import;
        // A newer import may have replaced this one.
        let Some(ActiveImport { file_name, job }) =
            import.take_if(|import| import.job.job_id() == job_id)
        else {
            return;
        };
        self.jobs_panel.unregister_cancel_token(job_id);
        // An import has no asset records, so there is nothing to merge.
        match job.wait_and_commit(&mut AssetDb::new()) {
            Ok(done) => self.install_mesh(done.output),
            Err(BridgeJobError::Cancelled) => {
                self.mode_status = format!("Cancelled import of {file_name}");
            }
            Err(error) => {
                let message = match error {
                    BridgeJobError::Bridge(message) => message,
                    other => other.to_string(),
                };
                self.show_ui_error(&format!("Import of {file_name} failed"), &message);
            }
        }
    }

    fn install_mesh(&mut self, mesh: ImportedMesh) {
        let name = mesh.file_name.clone();
        match mesh.source {
            MeshSource::Obj(source) => {
                self.imported_glb_bytes = None;
                self.imported_mesh_source = Some((mesh.file_name.clone(), source));
                self.cli_obj_input = Some(mesh.file_name);
            }
            MeshSource::Glb(bytes) => {
                self.imported_glb_bytes = Some(bytes);
                self.imported_mesh_source = None;
                self.cli_glb_input = Some(mesh.file_name);
            }
        }
        self.activate_imported_dag(mesh.dag, false, mesh.status);
        self.note_imported_mesh(name, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn scratch(name: &str) -> std::path::PathBuf {
        crate::scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
    }

    fn import(format: MeshFormat, path: &Path) -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let job = app.start_mesh_import(format, path).expect("start");
        app.bg_pool.take_job(job).expect("job").wait();
        app.drain_completions();
        app
    }

    /// The parts of an import that only a project package reads.
    #[test]
    fn package_inputs_match_the_synchronous_import() {
        let dir = scratch("mesh-import-package");
        let obj = dir.join("tri.obj");
        std::fs::write(&obj, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let glb = dir.join("hero.glb");
        let mut sync = DesktopStudioApp::new_cpu_preview();
        sync.export_dcc_hero_glb(&glb).unwrap();

        sync.load_obj_from_path(&obj).unwrap();
        let app = import(MeshFormat::Obj, &obj);
        assert_eq!(app.cli_obj_input, sync.cli_obj_input);
        assert!(app.imported_glb_bytes.is_none());
        assert_eq!(
            format!("{:?}", app.imported_mesh_source),
            format!("{:?}", sync.imported_mesh_source)
        );

        sync.load_glb_from_path(&glb).unwrap();
        let app = import(MeshFormat::Glb, &glb);
        assert_eq!(app.cli_glb_input, sync.cli_glb_input);
        assert!(app.imported_mesh_source.is_none());
        assert!(app.imported_glb_bytes.is_some());
        assert_eq!(app.imported_glb_bytes, sync.imported_glb_bytes);
    }

    #[test]
    fn dropping_project_state_cancels_but_does_not_delete_a_workers_live_folder() {
        use std::sync::mpsc;
        use std::time::Duration;
        let mut app = DesktopStudioApp::new_cpu_preview();
        let root = scratch("staging-lifetime");
        let path = root.join("stage");
        let worker_path = path.clone();
        let (ready, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (reported, observed) = mpsc::channel();
        let job = app
            .start_action(BackgroundAction::PackageGame, move |step| {
                let guard = StagingDir::create(worker_path)?;
                fs::write(guard.file("writing"), "in progress").unwrap();
                ready.send(()).unwrap();
                resume.recv().unwrap();
                let result = step(0.8, "still writing");
                reported.send(result.clone()).unwrap();
                result?;
                Ok(Box::new(|_| Ok("published".into())))
            })
            .unwrap();
        waiting.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(std::mem::take(&mut app.background_actions));
        assert_eq!(fs::read(path.join("writing")).unwrap(), b"in progress");
        release.send(()).unwrap();
        app.bg_pool.take_job(job).unwrap().wait();
        assert_eq!(observed.recv().unwrap(), Err("cancelled".into()));
        assert!(!path.exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn cleanup_never_removes_an_unacquired_or_replaced_staging_directory() {
        let root = scratch("staging-ownership");
        let path = root.join("occupied");
        fs::create_dir(&path).unwrap();
        let sentinel = path.join("mine");
        fs::write(&sentinel, "owned").unwrap();
        assert!(StagingDir::create(path.clone()).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"owned");
        let stage = root.join("stage");
        let guard = StagingDir::create(stage.clone()).unwrap();
        fs::rename(&stage, root.join("moved")).unwrap();
        fs::rename(&path, &stage).unwrap();
        assert!(guard.cleanup().is_err());
        drop(guard);
        assert_eq!(fs::read(stage.join("mine")).unwrap(), b"owned");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_glb_that_grows_or_is_cancelled_stops_being_read() {
        let path = scratch("mesh-import-read").join("growing.glb");
        std::fs::write(&path, [7; 100]).unwrap();
        assert_eq!(read_glb(&path, 100, || false).unwrap(), [7; 100]);
        assert_eq!(read_glb(&path, 100, || true).unwrap_err(), "cancelled");

        // The file grows after its size was checked, before the first read.
        let grown = Cell::new(false);
        let error = read_glb(&path, 100, || {
            if !grown.replace(true) {
                std::fs::write(&path, [7; 101]).unwrap();
            }
            false
        })
        .unwrap_err();
        assert!(error.contains("(101 bytes) exceeds"), "{error}");
    }
}
