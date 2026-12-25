//! Named Studio projects: New, Open, Save and Save As from the keyboard and
//! scripts, the in-app typed path prompt, and the per-document dirty tracking
//! behind the close guard.
//!
//! Saving goes through `session::storage::Projects`: scripted `save_project_as`
//! replaces no existing file other than the open project, the in-app typed Save
//! As prompt requires explicit overwrite confirmation before replacing an
//! existing file, and Save refuses a file that changed on disk since it was
//! opened or last saved.

mod authoring;
mod dirty;
mod level;
mod prompts;
mod save;
mod shortcuts;

use crate::{
    DesktopStudioApp,
    dcc_stage::DccStageState,
    modes_ui::resolve_scratch_file,
    path_requests::display_file_label,
    project_docs,
    session::{IMPORTED_MESH_DOC, StudioSessionData},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
};

type Digest = [u8; 32];

const QUICKSAVE: &str = "studio_quicksave.bssession";

/// A studio document category the close guard reports when it has unsaved edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StudioDoc {
    /// Paint canvas, hero material graph and its parameters.
    Material,
    /// Biome, sun, audio pattern and other project settings.
    Settings,
    /// Multi-layer Image document.
    ImageDoc,
    /// Audio DAW workspace.
    Daw,
    /// DCC stage rig, clip and lookdev state.
    DccStage,
    /// CAD part parameters.
    Cad,
    /// Media timeline clips.
    Media,
    /// CAD Engineering Study project.
    Study,
    /// EDA PCB copper and the `.bspcb2` board document.
    Eda,
    /// Sim motor diagram.
    Motor,
    /// Sim Analysis beam preset and load parameters.
    SimAnalysis,
    /// DevSelfHost crate browser, editor buffer and drafts.
    DevWorkspace,
    /// Geo Studio scene and DEM/vector layer metadata.
    Geo,
    /// Default-view terrain sculpt and placed entities.
    Terrain,
    /// Imported OBJ or GLB mesh.
    ImportedMesh,
}

impl StudioDoc {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Material => "Paint / material",
            Self::Settings => "Project settings",
            Self::ImageDoc => "Image layers",
            Self::Daw => "DAW workspace",
            Self::DccStage => "DCC stage",
            Self::Cad => "CAD workspace",
            Self::Media => "Media workspace",
            Self::Study => "Engineering study",
            Self::Eda => "EDA board",
            Self::Motor => "Motor diagram",
            Self::SimAnalysis => "Sim analysis",
            Self::DevWorkspace => "Dev workspace",
            Self::Geo => "Geo scene",
            Self::Terrain => "Terrain level",
            Self::ImportedMesh => "Imported mesh",
        }
    }

    /// Key for this document in `StudioSessionData::studio_docs`.
    pub const fn doc_name(self) -> &'static str {
        match self {
            Self::Material => "material",
            Self::Settings => "settings",
            Self::ImageDoc => "image_doc",
            Self::Daw => "daw",
            Self::DccStage => "dcc_stage",
            Self::Cad => "cad",
            Self::Media => "media",
            Self::Study => "study",
            Self::Eda => "eda",
            Self::Motor => "motor",
            Self::SimAnalysis => project_docs::sim_analysis::DOC_KEY,
            Self::DevWorkspace => project_docs::dev_workspace::DOC_KEY,
            Self::Geo => project_docs::geo_scene::DOC_KEY,
            Self::Terrain => "terrain",
            Self::ImportedMesh => IMPORTED_MESH_DOC,
        }
    }
}

/// Installation succeeds even when some external dependencies cannot be checked.
pub(crate) struct OpenedProject {
    pub(crate) artifacts: Result<crate::project_docs::artifact_index::ArtifactReport, String>,
}

/// Current project identity and the saved baselines used for dirty tracking.
#[derive(Default)]
pub(crate) struct ProjectState {
    path: RefCell<Option<PathBuf>>,
    material: Cell<Option<Digest>>,
    settings: Cell<Option<Digest>>,
    image_doc: Cell<Option<Digest>>,
    cad: Cell<Option<Digest>>,
    dcc: RefCell<Option<DccStageState>>,
    dcc_scrub_step: Cell<Option<u64>>,
    media: Cell<Option<Option<Digest>>>,
    /// Sim Analysis, DevSelfHost and EDA project documents as last loaded or
    /// saved (`Some(None)` when the studio was at its untouched default).
    sim: Cell<Option<Option<Digest>>>,
    dev: Cell<Option<Option<Digest>>>,
    eda: Cell<Option<Option<Digest>>>,
    /// Audio Studio pattern + DAW v2 and Geo Studio project documents as last
    /// loaded or saved (hex digests; `Some(None)` when untouched).
    audio: RefCell<Option<Option<String>>>,
    geo: RefCell<Option<Option<String>>>,
    /// Import revision of the mesh in the saved project.
    imported_mesh: Cell<Option<u64>>,
    /// Studio documents read from the project. Resaving keeps them, and
    /// later tracks replace entries here before saving. The imported mesh is
    /// left out: the app holds it and adds it to each capture.
    docs: RefCell<BTreeMap<String, String>>,
    /// Changes to retained document text between installations. Recovery can
    /// observe worker publications without encoding the index on every frame.
    docs_revision: u64,
    /// Digest of each studio document as last loaded or saved.
    saved_docs: RefCell<BTreeMap<String, Digest>>,
    doc_digests: RefCell<BTreeMap<String, Digest>>,
    /// Default-view terrain as last loaded or saved as a level.
    level: RefCell<Option<level::SavedLevel>>,
    /// Revision of the `.bspcb2` board document as last opened or saved.
    eda_doc: RefCell<Option<String>>,
    close_names: RefCell<Vec<&'static str>>,
    prompt: Option<prompts::Prompt>,
    /// Set while a Habit level save runs: the material it pins on disk.
    pinning: Cell<bool>,
    pinned: Cell<Option<Digest>>,
}

/// The documents of `data` that [`ProjectState::docs`] keeps.
fn kept_docs(data: &StudioSessionData) -> BTreeMap<String, String> {
    data.studio_docs()
        .filter(|(name, _)| *name != IMPORTED_MESH_DOC)
        .map(|(name, text)| (name.to_owned(), text.to_owned()))
        .collect()
}

fn file_label(path: &Path) -> String {
    display_file_label(path)
}

impl DesktopStudioApp {
    /// These editors and proposals have no project document of their own.
    /// Preview jobs, cancelled requests and old sessions are not edits.
    pub(crate) fn separate_editors(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.mix.as_ref().is_some_and(|mix| mix.dirty()) {
            names.push("Audio mix");
        }
        if self.cut_editor.as_ref().is_some_and(|cut| cut.dirty()) {
            names.push("Media cut");
        }
        if self.notebook.as_ref().is_some_and(|book| book.dirty()) {
            names.push("Sim notebook");
        }
        if self.has_pending_study_edit() {
            names.push("Pending study edit");
        }
        if self.proposed_beam().is_some() {
            names.push("Pending Sim edit");
        }
        names
    }

    pub(crate) fn unsaved_source(&self) -> bool {
        self.project_dev_workspace()
            .require_clean_buffers()
            .is_err()
    }

    /// Keep session omissions distinct from a dirty document that the session
    /// actually stores, such as a song, image layer or unassigned graph.
    /// Do not re-capture the managed documents to build this list.
    fn omitted_session_edits(&self) -> Vec<&'static str> {
        let mut outside = self.separate_editors();
        if self.habit.as_ref().is_some_and(|level| level.dirty()) {
            outside.push("Habit level");
        }
        if let Some(take) = self.recording_notice() {
            outside.push(take);
        }
        if self.study.dirty() {
            outside.push(StudioDoc::Study.label());
        }
        if self.workspace.interactive.motor.dirty() {
            outside.push(StudioDoc::Motor.label());
        }
        outside
    }

    /// A successful session write alone cannot authorize dropping these edits.
    /// A source draft or unassigned graph was captured and can reopen in Studio.
    pub(crate) fn check_session_finish(&self) -> Result<(), String> {
        let mut outside = self.omitted_session_edits();
        if self.level_dirty() {
            outside.push(StudioDoc::Terrain.label());
        }
        if outside.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Saved the session. Keep editing to finish or save {} separately before closing",
            outside.join(", ")
        ))
    }

    /// No new copy exists. A previous copy, if any, cannot be assumed to
    /// describe the current edits. Keep the original error even if inspecting
    /// a damaged document also panics during emergency shutdown.
    pub(crate) fn report_failed_recovery(&self, mut error: String) -> String {
        if let Ok(names) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.unsaved_documents()))
            && !names.is_empty()
        {
            error.push_str(". No new recovery copy for ");
            error.push_str(&names.join(", "));
        }
        error
    }

    /// Describe exactly what this capture can restore. Level geometry has
    /// an independent baseline even when the level is already on disk.
    pub(crate) fn session_notice(&self, data: &StudioSessionData) -> Option<String> {
        use crate::material_graph::MATH_GRAPH_DOC;
        let mut notices = Vec::new();
        let outside = self.omitted_session_edits();
        if !outside.is_empty() {
            notices.push(format!("The session excludes {}", outside.join(", ")));
        }
        if let Some(level) = self.level_omission_notice() {
            notices.push(level.to_owned());
        }
        if self.unsaved_source() {
            notices
                .push("Dev source drafts are in the session. Save source files separately".into());
        }
        if data.graph_draft.is_some() {
            notices.push("Graph draft stored unassigned".into());
        }
        if let Some(math) = data.studio_doc(MATH_GRAPH_DOC)
            && self
                .project
                .docs
                .borrow()
                .get(MATH_GRAPH_DOC)
                .map(String::as_str)
                != Some(math)
        {
            notices.push("Math graph captured for recovery only".into());
        }
        (!notices.is_empty()).then(|| notices.join(". "))
    }

    /// The named project that Save writes, if any.
    pub fn project_path(&self) -> Option<PathBuf> {
        self.project.path.borrow().clone()
    }

    /// A loaded project brings its studio documents with it.
    pub(crate) fn apply_project_docs(&self, data: &StudioSessionData, keep_terrain: bool) {
        let mut docs = kept_docs(data);
        let key = crate::geo_real_import::GEO_IMPORTED_TERRAIN_DOC_KEY;
        if keep_terrain && let Some(terrain) = self.project_doc(key) {
            docs.insert(key.to_owned(), terrain);
        }
        self.replace_retained_docs(docs);
    }

    fn replace_retained_docs(&self, docs: BTreeMap<String, String>) {
        *self.project.doc_digests.borrow_mut() = dirty::docs_digest(&docs);
        *self.project.docs.borrow_mut() = docs;
    }

    /// A path the user or a script just named, with links above its last
    /// name followed once. The open project's path is already resolved and is
    /// kept, so a link that appears in it later is refused, not followed.
    /// Under an agent's grant paths arrive resolved and checked.
    pub(crate) fn named_path(&self, path: &Path) -> PathBuf {
        let absolute = std::path::absolute(path).ok();
        match self.project_path() {
            Some(open) if open == path || absolute.as_ref() == Some(&open) => open,
            _ if self.session_files.policy.is_some() => path.to_owned(),
            _ => crate::session::storage::real_path(path),
        }
    }

    /// Name a project that does not exist yet. Save creates it.
    pub(crate) fn set_project_target(&self, path: &Path) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
        *self.daw_io.sources.current() = self.export_sources();
    }

    pub(crate) fn project_docs(&self) -> BTreeMap<String, String> {
        self.project.docs.borrow().clone()
    }

    /// A studio document stored in the current project, if any.
    pub fn project_doc(&self, name: &str) -> Option<String> {
        self.project.docs.borrow().get(name).cloned()
    }

    pub(crate) fn project_docs_revision(&self) -> u64 {
        self.project.docs_revision
    }

    /// Stage a studio document (see [`StudioDoc::doc_name`]) for the next
    /// project save. Names and the document count and size limits are
    /// checked here, so a rejected document never reaches a save or a
    /// recovery copy.
    pub fn set_project_doc(&mut self, name: &str, text: String) -> Result<(), String> {
        let mut docs = self.project.docs.borrow_mut();
        if self
            .project_path()
            .as_deref()
            .is_some_and(crate::session::archive::selected)
        {
            if !crate::session::valid_doc_name(name) {
                return Err(format!("invalid studio document name '{name}'"));
            }
            crate::session::check_studio_doc_budget(
                docs.len() + usize::from(!docs.contains_key(name)),
                text.len(),
            )?;
        } else {
            crate::session::check_studio_doc(&docs, name, &text)?;
        }
        if docs.get(name) != Some(&text) {
            self.project
                .doc_digests
                .borrow_mut()
                .insert(name.to_owned(), foundation::sha256::sha256(text.as_bytes()));
            docs.insert(name.to_owned(), text);
            self.project.docs_revision = self.project.docs_revision.wrapping_add(1);
        }
        Ok(())
    }

    /// Drop a studio document from the project. The next save omits it.
    pub fn remove_project_doc(&mut self, name: &str) -> Option<String> {
        let removed = self.project.docs.borrow_mut().remove(name)?;
        self.project.doc_digests.borrow_mut().remove(name);
        self.project.docs_revision = self.project.docs_revision.wrapping_add(1);
        Some(removed)
    }

    /// Open a project file in a fresh Studio state. Unsaved work is refused.
    pub fn open_project(&mut self, path: &Path) -> Result<PathBuf, String> {
        self.open_project_with_report(path)?;
        Ok(self.project_path().unwrap_or_else(|| path.to_owned()))
    }

    pub(crate) fn open_project_with_report(
        &mut self,
        path: &Path,
    ) -> Result<OpenedProject, String> {
        self.flush_pending_paint()?;
        self.refuse_unsaved("open another project")?;
        self.install_project(path)
    }

    /// Start an untitled project. Unsaved work is refused.
    pub fn new_project(&mut self) -> Result<(), String> {
        self.flush_pending_paint()?;
        self.refuse_unsaved("start a new project")?;
        self.reset_project();
        Ok(())
    }

    fn refuse_unsaved(&self, action: &str) -> Result<(), String> {
        let names = self.unsaved_documents();
        if names.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Unsaved changes in {}. Save them before you {action}",
            names.join(", ")
        ))
    }

    fn fresh_project(&mut self) -> Self {
        // Overwrite permission never carries into another project: Save As
        // replaces only the project that is open (see `write_project`).
        let mut next = Self::init_preview(self.corrupt_mode, self.gpu_vis.is_some());
        next.bg_pool.inherit_window(&self.bg_pool);
        // The caller's grant still applies during preparation of the new project.
        next.session_files.policy = self.session_files.policy.clone();
        next.paused = self.paused;
        next.hero_anim_playing = self.hero_anim_playing;
        next.use_gpu_two_pass = self.use_gpu_two_pass && next.gpu_vis.is_some();
        next.camera_zoom = self.camera_zoom;
        next.frame_index = self.frame_index;
        next.asset_sync = self.asset_sync.take();
        next.background_actions = self.background_actions.for_next_project();
        next
    }

    fn reset_project(&mut self) {
        let mut next = self.fresh_project();
        next.daw_io.sources = self.daw_io.sources.clone();
        *next.daw_io.sources.current() = next.export_sources();
        *self = next;
        self.mode_status = "New untitled project".into();
    }

    /// Load into a fresh Studio state and only replace this one on success.
    fn open_project_discarding(&mut self, path: &Path) -> Result<(), String> {
        self.install_project(path).map(drop)
    }

    fn install_project(&mut self, path: &Path) -> Result<OpenedProject, String> {
        let path = &self.named_path(path);
        if let Some(policy) = &self.session_files.policy {
            policy.check(path)?;
        }
        if !path.is_file() {
            return Err(format!("No project file at {}", path.display()));
        }
        let mut next = self.fresh_project();
        match next.read_project_file(path) {
            Ok(_) => {
                next.daw_io.sources = self.daw_io.sources.clone();
                *next.daw_io.sources.current() = next.export_sources();
                *self = next;
                self.clear_all_document_histories(true);
                self.mode_status = format!("Opened project {}", file_label(path));
                self.append_glb_notice();
                Ok(OpenedProject {
                    artifacts: self.report_project_dependencies(),
                })
            }
            Err(error) => {
                self.asset_sync = next.asset_sync.take();
                Err(error)
            }
        }
    }

    /// F7: reload the current project from disk, or the quicksave slot.
    pub(crate) fn quick_load(&mut self) -> Result<(), String> {
        use crate::geo_real_import::GEO_IMPORTED_TERRAIN_DOC_KEY as TERRAIN;
        let current = self.project_path();
        let terrain = current.as_ref().and_then(|_| self.project_doc(TERRAIN));
        let path = current.unwrap_or_else(|| resolve_scratch_file(QUICKSAVE));
        if !path.is_file() {
            self.mode_status = "No saved project or quicksave yet".into();
            return Ok(());
        }
        match self.read_project_file(&path) {
            Ok(loaded) => {
                self.remember_terrain_refresh(
                    terrain.filter(|prior| loaded.studio_doc(TERRAIN) == Some(prior.as_str())),
                );
                // The reload happens in place. A document that looks the same
                // in both projects would otherwise keep the old undo entries.
                self.clear_all_document_histories(true);
                if !loaded.is_settings_only() {
                    self.mode_status = format!("Reloaded project {} (F7)", file_label(&path));
                    self.append_glb_notice();
                }
                let _ = self.report_project_dependencies();
            }
            Err(error) => self.mode_status = format!("Reload failed: {error}"),
        }
        Ok(())
    }

    /// `project_*` script verbs. `save_workspace` is the Ctrl+S keymap action.
    pub(crate) fn project_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        let shown = |path: &Path| path.display().to_string();
        match tokens {
            ["project_new"] => {
                self.new_project()?;
                Ok("untitled".into())
            }
            ["project_open", path] => self.open_project(Path::new(path)).map(|p| shown(&p)),
            ["project_save"] | ["save_workspace"] => self.save_project().map(|p| shown(&p)),
            ["project_save_as", path] => self.save_project_as(Path::new(path)).map(|p| shown(&p)),
            ["query", "project"] => Ok(format!(
                "path={};unsaved={}",
                self.project_path()
                    .map_or_else(|| "untitled".into(), |p| shown(&p)),
                self.unsaved_documents().join("+")
            )),
            _ => Err(format!(
                "usage: {} (project_new | project_open <path> | project_save | project_save_as <path>)",
                tokens.join(" ")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::win32_host::HostEvent;
    use crate::{DesktopStudioApp, recovery_after_event, session::recovery::Recovery};
    use std::fs;

    fn scratch(name: &str) -> std::path::PathBuf {
        crate::scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
    }

    #[test]
    fn clean_close_leaves_the_project_file_alone() {
        let dir = scratch("clean-close");
        let path = dir.join("a.bssession");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&path).unwrap();
        let mut recovery = Some(Recovery::new(&path));
        recovery.as_mut().unwrap().checkpoint(&app).unwrap();
        let copy = recovery.as_ref().unwrap().path().unwrap().to_owned();
        // Another program rewrites the file; a clean close must not
        // replace it or fail on it.
        fs::write(&path, "edited elsewhere\n").unwrap();
        let keep_running = app.handle_event(HostEvent::Close).unwrap();
        assert!(!keep_running, "{:?}", app.unsaved_documents());
        recovery_after_event(&mut app, &mut recovery, keep_running).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"edited elsewhere\n");
        assert!(!copy.exists(), "our recovery copy is cleaned up");
    }

    #[test]
    fn recovery_follows_a_project_switch_before_close_in_the_same_batch() {
        let dir = scratch("switch-close");
        let first = dir.join("a.bssession");
        let second = dir.join("b.bssession");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&first).unwrap();
        let kept = fs::read(&first).unwrap();
        let mut recovery = Some(Recovery::new(&first));
        recovery.as_mut().unwrap().checkpoint(&app).unwrap();
        let first_copy = recovery.as_ref().unwrap().path().unwrap().to_owned();

        // One event batch: Ctrl+N, then Ctrl+Shift+S typed as B, then Close.
        let typed = second.display().to_string();
        let batch = [HostEvent::NewProject, HostEvent::SaveProjectAs]
            .into_iter()
            .chain(typed.chars().map(HostEvent::TextChar))
            .chain([HostEvent::TextEnter, HostEvent::Close]);
        let mut closed = false;
        for ev in batch {
            let keep_running = app.handle_event(ev).unwrap();
            recovery_after_event(&mut app, &mut recovery, keep_running).unwrap();
            if !keep_running {
                closed = true;
                break;
            }
        }
        assert!(closed);
        assert_eq!(app.project_path(), Some(second.clone()));
        assert_eq!(
            recovery.as_ref().map(|r| r.project().to_owned()),
            Some(second.clone())
        );
        assert!(!first_copy.exists(), "A's copy retired on the switch");
        assert_eq!(fs::read(&first).unwrap(), kept, "A is never rewritten");
    }
}
