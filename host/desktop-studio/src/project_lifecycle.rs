//! Named Studio projects: New, Open, Save and Save As from the keyboard and
//! scripts, the in-app typed path prompt, and the per-document dirty tracking
//! behind the close guard.
//!
//! Saving goes through `session::storage::Projects`, so Save As replaces no
//! existing file other than the open project, and Save refuses a file that
//! changed on disk since it was opened or last saved.
use crate::{
    DesktopStudioApp,
    dcc_stage::DccStageState,
    modes_ui::{UiRect, draw_button, resolve_scratch_file},
    project_docs,
    session::StudioSessionData,
    viewport::rgb,
    win32_host::HostEvent,
};
use foundation::sha256::sha256;
use live_link::{LevelEntity, SculptStamp};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
};

type Digest = [u8; 32];

const QUICKSAVE: &str = "studio_quicksave.bssession";
const MAX_PATH_CHARS: usize = 1024;
const EXTENSION: &str = "bssession";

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
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum PromptKind {
    SaveAs,
    Open,
    ConfirmOpen(PathBuf),
    ConfirmNew,
}

#[derive(Clone, Debug)]
struct Prompt {
    kind: PromptKind,
    text: String,
    error: Option<String>,
    /// Unsaved documents named by a discard confirmation, listed once when
    /// it opens rather than on every frame.
    unsaved: String,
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
    /// Studio documents read from the project. Resaving keeps them, and
    /// later tracks replace entries here before saving.
    docs: RefCell<BTreeMap<String, String>>,
    /// Digest of each studio document as last loaded or saved.
    saved_docs: RefCell<BTreeMap<String, Digest>>,
    /// Default-view terrain as last loaded or saved as a level.
    level: RefCell<Option<(Vec<SculptStamp>, Vec<LevelEntity>)>>,
    /// Revision of the `.bspcb2` board document as last opened or saved.
    eda_doc: RefCell<Option<String>>,
    close_names: RefCell<Vec<&'static str>>,
    prompt: Option<Prompt>,
    /// Set while a Habit level save runs: the material it pins on disk.
    pinning: Cell<bool>,
    pinned: Cell<Option<Digest>>,
}

fn material_digest(data: &StudioSessionData) -> Digest {
    let text = format!(
        "{:?}|{}|{}",
        data.material, data.nodegraph_blend, data.nodegraph_solid
    );
    sha256(text.as_bytes())
}

/// Settings that matter to the saved project. View state (active tab, media
/// playhead) and fields tracked by other categories are left out.
fn settings_digest(data: &StudioSessionData) -> Digest {
    let mut data = data.clone();
    data.active_studio_idx = 0;
    data.media_playhead_sec = 0.0;
    data.cad_solid_idx = 0;
    data.cad_fillet_r_m = 0.0;
    data.nodegraph_blend = 0.0;
    data.nodegraph_solid = 0.0;
    data.material = None;
    data.model = None;
    data.graph_draft = None;
    data.studio_docs.clear();
    sha256(data.to_text().as_bytes())
}

fn docs_digest(docs: &BTreeMap<String, String>) -> BTreeMap<String, Digest> {
    docs.iter()
        .map(|(name, text)| (name.clone(), sha256(text.as_bytes())))
        .collect()
}

/// Everything an Image document would save: layer order, properties,
/// pixels and masks, whether or not a layer is visible.
fn image_digest(doc: &crate::studio_shell::ImageDocument) -> Digest {
    use raster::tile::TILE_SIZE;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&doc.width().to_le_bytes());
    bytes.extend_from_slice(&doc.height().to_le_bytes());
    let tiles_x = (doc.width() as usize).div_ceil(TILE_SIZE) as i32;
    let tiles_y = (doc.height() as usize).div_ceil(TILE_SIZE) as i32;
    for layer in doc.layers() {
        bytes.extend_from_slice(
            format!(
                "{}|{}|{}|{:?}|{}|{}|{}\n",
                layer.name,
                layer.visible,
                layer.opacity.to_bits(),
                layer.blend_mode,
                layer.default_roughness.to_bits(),
                layer.default_metallic.to_bits(),
                layer.mask.is_some(),
            )
            .as_bytes(),
        );
        let mut tiles: Vec<_> = layer.tiles.tiles().collect();
        tiles.sort_by_key(|(coord, _)| **coord);
        for ((x, y), tile) in tiles {
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
            for px in tile.pixels() {
                for v in px {
                    bytes.extend_from_slice(&v.to_bits().to_le_bytes());
                }
            }
        }
        if let Some(mask) = &layer.mask {
            for y in 0..tiles_y {
                for x in 0..tiles_x {
                    if let Some(values) = mask.tile_at(x, y) {
                        bytes.extend_from_slice(&x.to_le_bytes());
                        bytes.extend_from_slice(&y.to_le_bytes());
                        for v in values {
                            bytes.extend_from_slice(&v.to_bits().to_le_bytes());
                        }
                    }
                }
            }
        }
    }
    sha256(&bytes)
}

/// Digest of the active multilayer Image document plus persisted interactive view settings.
fn current_image_doc_digest(app: &DesktopStudioApp) -> Option<Digest> {
    let interactive = &app.workspace.interactive;
    let doc = interactive.image_doc.as_ref()?;
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&image_digest(doc));
    bytes.extend_from_slice(&(interactive.active_image_layer_index() as u64).to_le_bytes());
    bytes.extend_from_slice(interactive.image_preview_channel.as_key().as_bytes());
    bytes.push(u8::from(interactive.image_stabilize));
    Some(sha256(&bytes))
}

/// Studio adds `.bssession` when the typed name has no extension.
fn project_file(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Type a project path".into());
    }
    let mut path = PathBuf::from(raw);
    if path.file_name().is_none() || raw.ends_with('/') || raw.ends_with('\\') {
        return Err("Type a file name, not a folder".into());
    }
    if path.extension().is_none() {
        path.set_extension(EXTENSION);
    }
    Ok(path)
}

fn file_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    )
}

impl DesktopStudioApp {
    /// The named project that Save writes, if any.
    pub fn project_path(&self) -> Option<PathBuf> {
        self.project.path.borrow().clone()
    }

    /// Title, typed text and error of the open project prompt.
    pub fn project_prompt(&self) -> Option<(&'static str, &str, Option<&str>)> {
        let prompt = self.project.prompt.as_ref()?;
        let title = match prompt.kind {
            PromptKind::SaveAs => "Save project as",
            PromptKind::Open => "Open project",
            PromptKind::ConfirmOpen(_) | PromptKind::ConfirmNew => "Discard unsaved changes",
        };
        Some((title, prompt.text.as_str(), prompt.error.as_deref()))
    }

    pub(crate) fn project_prompt_active(&self) -> bool {
        self.project.prompt.is_some()
    }

    /// Document categories with edits that are not in the saved project.
    pub fn dirty_documents(&self) -> Vec<StudioDoc> {
        let mut dirty = Vec::new();
        let state = &self.project;
        match self.capture_material_project() {
            Ok(data) => {
                if state.material.get() != Some(material_digest(&data)) {
                    dirty.push(StudioDoc::Material);
                }
                if state.settings.get() != Some(settings_digest(&data)) {
                    dirty.push(StudioDoc::Settings);
                }
            }
            // A draft is reported by name. Anything else cannot be saved yet.
            Err(_) if self.graph_draft.is_some() => {}
            Err(_) => dirty.push(StudioDoc::Material),
        }
        let interactive = &self.workspace.interactive;
        match state.image_doc.get() {
            Some(saved) => {
                let dirty_image = match interactive.image_doc.as_ref() {
                    Some(doc) => {
                        doc.has_active_stroke() || current_image_doc_digest(self) != Some(saved)
                    }
                    None => true,
                };
                if dirty_image {
                    dirty.push(StudioDoc::ImageDoc);
                }
            }
            None => {
                if let Some(doc) = interactive.image_doc.as_ref() {
                    // When no Image document was saved yet, a fresh Habit seed is clean;
                    // any fill, stroke, mask, layer, or property edit marks it dirty.
                    let seed = crate::studio_shell::ImageDocument::from_habit_canvas_scaled(
                        &interactive.paint,
                        doc.width(),
                        doc.height(),
                    );
                    if doc.has_active_stroke()
                        || doc.undo_len() > 0
                        || !seed.is_ok_and(|seed| image_digest(&seed) == image_digest(doc))
                    {
                        dirty.push(StudioDoc::ImageDoc);
                    }
                }
            }
        }
        // The `audio_daw` project document holds the step pattern and the
        // whole DAW v2 project, so a project save also saves DAW v2 edits.
        let saved_audio = state.audio.borrow().clone().unwrap_or(None);
        match project_docs::audio_daw::dirty_digest(self) {
            Ok(current) if current == saved_audio => {}
            _ => dirty.push(StudioDoc::Daw),
        }
        let saved_geo = state.geo.borrow().clone().unwrap_or(None);
        match project_docs::geo_scene::dirty_digest(self) {
            Ok(current) if current == saved_geo => {}
            _ => dirty.push(StudioDoc::Geo),
        }
        let saved_scrub_step = state.dcc_scrub_step.get().unwrap_or(0.25_f64.to_bits());
        let dcc_step_dirty = interactive.dcc.scrub_step_sec.to_bits() != saved_scrub_step;
        let dcc_session_dirty = if let Some(session) = interactive.dcc.session() {
            let mut saved = state.dcc.borrow_mut();
            if saved.is_none() {
                // Nothing was saved or loaded: compare with a fresh stage.
                *saved = crate::dcc_stage::DccStageSession::new()
                    .ok()
                    .map(|fresh| fresh.state);
            }
            saved.as_ref() != Some(&session.state)
        } else {
            state.dcc.borrow().is_some()
        };
        if dcc_session_dirty || dcc_step_dirty {
            dirty.push(StudioDoc::DccStage);
        }
        match project_docs::cad_part::state_digest(self) {
            Ok(digest) if state.cad.get() == Some(digest) => {}
            _ => dirty.push(StudioDoc::Cad),
        }
        let saved_media = state.media.get().unwrap_or(None);
        match project_docs::media_ws::dirty_digest(self) {
            Ok(current) if current == saved_media => {}
            _ => dirty.push(StudioDoc::Media),
        }
        if self.study.dirty() {
            dirty.push(StudioDoc::Study);
        }
        if self.eda_dirty() {
            dirty.push(StudioDoc::Eda);
        }
        if interactive.motor.dirty() {
            dirty.push(StudioDoc::Motor);
        }
        let saved_sim = state.sim.get().unwrap_or(None);
        match project_docs::sim_analysis::dirty_digest(self) {
            Ok(current) if current == saved_sim => {}
            _ => dirty.push(StudioDoc::SimAnalysis),
        }
        if self.dev_workspace_dirty() {
            dirty.push(StudioDoc::DevWorkspace);
        }
        let level = state.level.borrow();
        let (stamps, entities) = level
            .as_ref()
            .map_or((&[][..], &[][..]), |(s, e)| (&s[..], &e[..]));
        if self.sculpt_stamps != stamps || self.placed_entities != entities {
            dirty.push(StudioDoc::Terrain);
        }
        if docs_digest(&state.docs.borrow()) != *state.saved_docs.borrow() {
            // Documents from later studios report under their own category.
            for (name, text) in state.docs.borrow().iter() {
                if state.saved_docs.borrow().get(name) != Some(&sha256(text.as_bytes())) {
                    dirty.push(Self::doc_category(name));
                }
            }
            if state
                .saved_docs
                .borrow()
                .keys()
                .any(|name| !state.docs.borrow().contains_key(name))
            {
                dirty.push(StudioDoc::Settings);
            }
        }
        dirty.sort();
        dirty.dedup();
        dirty
    }

    fn doc_category(name: &str) -> StudioDoc {
        use StudioDoc::*;
        [
            Material,
            Settings,
            ImageDoc,
            Daw,
            DccStage,
            Cad,
            Media,
            Study,
            Eda,
            Motor,
            SimAnalysis,
            DevWorkspace,
            Geo,
            Terrain,
        ]
        .into_iter()
        .find(|doc| doc.doc_name() == name)
        .unwrap_or(Settings)
    }

    /// EDA state is saved when it matches the last project save or load (the
    /// `eda_board` project document), or when the copper matches a board file
    /// saved or opened since and the `.bspcb2` board document matches its file.
    fn eda_dirty(&self) -> bool {
        let saved = self.project.eda.get().unwrap_or(None);
        let in_project =
            matches!(project_docs::eda_board::dirty_digest(self), Ok(current) if current == saved);
        let in_files =
            self.saved_copper.is_some() && !self.eda_copper_dirty() && !self.eda_doc_dirty();
        !(in_project || in_files)
    }

    fn dev_workspace_dirty(&self) -> bool {
        let saved = self.project.dev.get().unwrap_or(None);
        !matches!(project_docs::dev_workspace::dirty_digest(self), Ok(current) if current == saved)
    }

    /// Scanning the Forge crates when DevSelfHost first opens is not an edit:
    /// a clean workspace stays clean.
    pub(crate) fn rebaseline_dev_workspace_if(&self, was_clean: bool) {
        if was_clean {
            self.project
                .dev
                .set(project_docs::dev_workspace::dirty_digest(self).ok());
        }
    }

    pub(crate) fn dev_workspace_clean(&self) -> bool {
        !self.dev_workspace_dirty()
    }

    fn eda_doc_dirty(&self) -> bool {
        self.eda_board_doc.as_ref().is_some_and(|doc| {
            doc.revision_sha256().ok().as_ref() != self.project.eda_doc.borrow().as_ref()
        })
    }

    /// The `.bspcb2` board document now matches a file on disk.
    pub(crate) fn mark_eda_doc_saved(&self) {
        *self.project.eda_doc.borrow_mut() = self
            .eda_board_doc
            .as_ref()
            .and_then(|doc| doc.revision_sha256().ok());
    }

    /// The default-view terrain now matches a level file on disk.
    pub(crate) fn mark_level_saved(&self) {
        *self.project.level.borrow_mut() =
            Some((self.sculpt_stamps.clone(), self.placed_entities.clone()));
    }

    /// Startup content (demo dab, demo course, CLI imports) is the clean
    /// baseline for every category.
    pub(crate) fn mark_startup_baseline(&self) {
        self.mark_project_saved();
        self.mark_level_saved();
        self.mark_eda_doc_saved();
    }

    pub fn project_is_dirty(&self) -> bool {
        !self.unsaved_documents().is_empty()
    }

    /// Record the current state as the saved project baseline.
    pub(crate) fn mark_project_saved(&self) {
        if let Ok(data) = self.capture_material_project() {
            self.project_saved_as(&data);
        }
    }

    fn project_saved_as(&self, data: &StudioSessionData) {
        let state = &self.project;
        state.material.set(Some(material_digest(data)));
        state.settings.set(Some(settings_digest(data)));
        state.image_doc.set(current_image_doc_digest(self));
        state
            .cad
            .set(project_docs::cad_part::state_digest(self).ok());
        self.mark_dcc_stage_saved();
        state
            .media
            .set(project_docs::media_ws::dirty_digest(self).ok());
        state
            .sim
            .set(project_docs::sim_analysis::dirty_digest(self).ok());
        state
            .dev
            .set(project_docs::dev_workspace::dirty_digest(self).ok());
        state
            .eda
            .set(project_docs::eda_board::dirty_digest(self).ok());
        *state.audio.borrow_mut() = project_docs::audio_daw::dirty_digest(self).ok();
        *state.geo.borrow_mut() = project_docs::geo_scene::dirty_digest(self).ok();
        *state.saved_docs.borrow_mut() = docs_digest(&data.studio_docs);
    }

    /// Record a project file as the current one after a load or save.
    pub(crate) fn adopt_project(&self, path: &Path, data: &StudioSessionData) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
        *self.project.docs.borrow_mut() = data.studio_docs.clone();
        self.project_saved_as(data);
    }

    /// A loaded project brings its studio documents with it.
    pub(crate) fn apply_project_docs(&self, data: &StudioSessionData) {
        *self.project.docs.borrow_mut() = data.studio_docs.clone();
    }

    /// Name a project that does not exist yet. Save creates it.
    pub(crate) fn set_project_target(&self, path: &Path) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
    }

    pub(crate) fn project_docs(&self) -> BTreeMap<String, String> {
        self.project.docs.borrow().clone()
    }

    /// A studio document stored in the current project, if any.
    pub fn project_doc(&self, name: &str) -> Option<String> {
        self.project.docs.borrow().get(name).cloned()
    }

    /// Stage a studio document (see [`StudioDoc::doc_name`]) for the next
    /// project save. Names and the document count and size limits are
    /// checked here, so a rejected document never reaches a save or a
    /// recovery copy.
    pub fn set_project_doc(&mut self, name: &str, text: String) -> Result<(), String> {
        let mut docs = self.project.docs.borrow_mut();
        crate::session::check_studio_doc(&docs, name, &text)?;
        docs.insert(name.to_owned(), text);
        Ok(())
    }

    /// Drop a studio document from the project. The next save omits it.
    pub fn remove_project_doc(&mut self, name: &str) -> Option<String> {
        self.project.docs.borrow_mut().remove(name)
    }

    pub(crate) fn note_material_capture(&self, data: &StudioSessionData) {
        if self.project.pinning.get() {
            self.project.pinned.set(Some(material_digest(data)));
        }
    }

    /// A Habit level save that creates the level's artwork writes the
    /// captured paint and material into the level file, so that material is
    /// saved. Play keeps its artwork in memory only.
    pub(crate) fn habit_action_tracked(
        &mut self,
        action: crate::habit_editor::Action,
    ) -> Result<(), String> {
        let saving = action == crate::habit_editor::Action::Save;
        self.project.pinning.set(saving);
        self.project.pinned.set(None);
        let result = self.habit_action(action);
        self.project.pinning.set(false);
        if let (Ok(()), Some(digest)) = (&result, self.project.pinned.take()) {
            self.project.material.set(Some(digest));
        }
        result
    }

    /// The DCC stage now matches a stage file or project on disk.
    pub(crate) fn mark_dcc_stage_saved(&self) {
        *self.project.dcc.borrow_mut() = self
            .workspace
            .interactive
            .dcc
            .session()
            .map(|session| session.state.clone());
        self.project.dcc_scrub_step.set(Some(
            self.workspace.interactive.dcc.scrub_step_sec.to_bits(),
        ));
    }

    pub(crate) fn remember_close_names(&self) -> bool {
        let names = self.unsaved_documents();
        let any = !names.is_empty();
        *self.project.close_names.borrow_mut() = names;
        any
    }

    pub(crate) fn close_names(&self) -> Vec<&'static str> {
        self.project.close_names.borrow().clone()
    }

    fn saved_status(&self, path: &Path) -> String {
        let mut status = format!("Saved project {}", file_label(path));
        if let (Some(model), Some((file, saved))) = (&self.model, &self.model_saved)
            && model.serialize() != *saved
        {
            status.push_str(&format!(
                ". Model edits are in the project; {} is unchanged until model_save",
                file_label(file)
            ));
        }
        status
    }

    /// Save to the current project. Unnamed projects need Save As first.
    pub fn save_project(&mut self) -> Result<PathBuf, String> {
        let path = self
            .project_path()
            .ok_or("Untitled project. Use Save As (Ctrl+Shift+S) or project_save_as <path>")?;
        self.save_project_to(&path)?;
        self.mode_status = self.saved_status(&path);
        Ok(path)
    }

    /// Save to a new name and make it the current project. An existing file
    /// other than the open project is never replaced, even one this session
    /// opened or saved earlier.
    pub fn save_project_as(&mut self, path: &Path) -> Result<PathBuf, String> {
        let path = project_file(&path.to_string_lossy())?;
        self.save_project_to(&path)?;
        self.mode_status = self.saved_status(&path);
        Ok(path)
    }

    /// Open a project file in a fresh Studio state. Unsaved work is refused.
    pub fn open_project(&mut self, path: &Path) -> Result<PathBuf, String> {
        self.refuse_unsaved("open another project")?;
        self.open_project_discarding(path)?;
        Ok(path.to_owned())
    }

    /// Start an untitled project. Unsaved work is refused.
    pub fn new_project(&mut self) -> Result<(), String> {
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
        next.paused = self.paused;
        next.hero_anim_playing = self.hero_anim_playing;
        next.use_gpu_two_pass = self.use_gpu_two_pass && next.gpu_vis.is_some();
        next.camera_zoom = self.camera_zoom;
        next.frame_index = self.frame_index;
        next.asset_sync = self.asset_sync.take();
        next
    }

    fn reset_project(&mut self) {
        *self = self.fresh_project();
        self.mode_status = "New untitled project".into();
    }

    /// Load into a fresh Studio state and only replace this one on success.
    fn open_project_discarding(&mut self, path: &Path) -> Result<(), String> {
        if !path.is_file() {
            return Err(format!("No project file at {}", path.display()));
        }
        let mut next = self.fresh_project();
        match next.load_session_from_path(path) {
            Ok(_) => {
                *self = next;
                self.mode_status = format!("Opened project {}", file_label(path));
                Ok(())
            }
            Err(error) => {
                self.asset_sync = next.asset_sync.take();
                Err(error)
            }
        }
    }

    /// F6: save the current project, or the Studio quicksave slot when untitled.
    pub(crate) fn quick_save(&mut self) {
        let result = match self.project_path() {
            Some(_) => self.save_project(),
            None => {
                let path = resolve_scratch_file(QUICKSAVE);
                self.capture_project().and_then(|data| {
                    self.session_files.save_replacing(&path, &data)?;
                    self.project_model_digest
                        .set(data.model.as_ref().map(|(_, text)| sha256(text.as_bytes())));
                    self.adopt_project(&path, &data);
                    Ok(path)
                })
            }
        };
        self.mode_status = match result {
            Ok(path) => format!("{} (F6)", self.saved_status(&path)),
            Err(error) => format!("Project save failed: {error}"),
        };
    }

    /// F7: reload the current project from disk, or the quicksave slot.
    pub(crate) fn quick_load(&mut self) -> Result<(), String> {
        let path = self
            .project_path()
            .unwrap_or_else(|| resolve_scratch_file(QUICKSAVE));
        if !path.is_file() {
            self.mode_status = "No saved project or quicksave yet".into();
            return Ok(());
        }
        match self.load_session_from_path(&path) {
            Ok(loaded) if !loaded.is_settings_only() => {
                self.mode_status = format!("Reloaded project {} (F7)", file_label(&path));
            }
            Ok(_) => {}
            Err(error) => self.mode_status = format!("Reload failed: {error}"),
        }
        Ok(())
    }

    /// Save to `path` and make it the current project.
    pub(crate) fn save_project_to(&self, path: &Path) -> Result<(), String> {
        let data = self.write_project(path)?;
        self.adopt_project(path, &data);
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

    /// Editors with their own document keep Ctrl+S and Ctrl+O.
    fn editor_shortcut(&self, ev: HostEvent) -> Option<HostEvent> {
        // The DAW v2 workspace has no file of its own behind Ctrl+S, so it
        // saves the project like the other studios.
        let own_save = self.showing_habit()
            || self.showing_notebook()
            || self.showing_cut()
            || self.showing_mix()
            || self.showing_eda()
            || self.showing_study();
        let own_open = self.showing_habit() || self.showing_eda() || self.showing_study();
        match ev {
            HostEvent::SaveProject if own_save => Some(HostEvent::SaveLevel),
            HostEvent::SaveProject
                if self.active_studio == crate::studio_shell::StudioId::DevSelfHost =>
            {
                Some(HostEvent::DevSaveFile)
            }
            HostEvent::OpenProject if own_open => Some(HostEvent::LoadLevel),
            _ => None,
        }
    }

    /// Handle project shortcuts and the typed path prompt. `None` passes the
    /// event on to the active studio.
    pub(crate) fn project_event(&mut self, ev: HostEvent) -> Result<Option<bool>, String> {
        if self.project.prompt.is_some() {
            self.prompt_event(ev);
            return Ok(Some(true));
        }
        if !matches!(
            ev,
            HostEvent::SaveProject
                | HostEvent::SaveProjectAs
                | HostEvent::OpenProject
                | HostEvent::NewProject
        ) {
            return Ok(None);
        }
        if let Some(own) = self.editor_shortcut(ev) {
            return self.dispatch_host_event(own).map(Some);
        }
        if self.showing_habit() {
            self.mode_status = "Leave Level Editor before changing the project".into();
            return Ok(Some(true));
        }
        let current = self.project_path();
        match ev {
            HostEvent::SaveProject if current.is_some() => {
                if let Err(error) = self.save_project() {
                    self.mode_status = format!("Project save failed: {error}");
                }
            }
            HostEvent::SaveProject | HostEvent::SaveProjectAs => {
                self.open_prompt(
                    PromptKind::SaveAs,
                    current.map(|p| p.display().to_string()).unwrap_or_default(),
                );
            }
            HostEvent::OpenProject if self.graph_draft.is_some() => {
                self.mode_status = "Assign or discard the graph draft first".into();
            }
            HostEvent::OpenProject => {
                let folder = current
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| format!("{}/", p.display()))
                    .unwrap_or_default();
                self.open_prompt(PromptKind::Open, folder);
            }
            _ if self.project_is_dirty() => self.open_prompt(PromptKind::ConfirmNew, String::new()),
            _ => self.reset_project(),
        }
        Ok(Some(true))
    }

    fn open_prompt(&mut self, kind: PromptKind, text: String) {
        self.cancel_contact();
        let unsaved = match kind {
            PromptKind::ConfirmNew | PromptKind::ConfirmOpen(_) => {
                self.unsaved_documents().join(", ")
            }
            PromptKind::SaveAs | PromptKind::Open => String::new(),
        };
        self.project.prompt = Some(Prompt {
            kind,
            text,
            error: None,
            unsaved,
        });
    }

    fn prompt_event(&mut self, ev: HostEvent) {
        let Some(prompt) = self.project.prompt.as_mut() else {
            return;
        };
        let typing = matches!(prompt.kind, PromptKind::SaveAs | PromptKind::Open);
        match ev {
            HostEvent::TextChar(ch)
                if typing && !ch.is_control() && prompt.text.chars().count() < MAX_PATH_CHARS =>
            {
                prompt.text.push(ch);
                prompt.error = None;
            }
            HostEvent::TextBackspace if typing => {
                prompt.text.pop();
                prompt.error = None;
            }
            HostEvent::TextEscape => {
                self.project.prompt = None;
                self.mode_status = "Cancelled".into();
            }
            HostEvent::TextEnter => self.submit_prompt(),
            _ => {}
        }
    }

    fn submit_prompt(&mut self) {
        let Some(prompt) = self.project.prompt.clone() else {
            return;
        };
        let result = match &prompt.kind {
            PromptKind::SaveAs => {
                project_file(&prompt.text).and_then(|path| self.save_project_as(&path).map(|_| ()))
            }
            PromptKind::Open => match project_file(&prompt.text) {
                Ok(path) if !path.is_file() => {
                    Err(format!("No project file at {}", path.display()))
                }
                Ok(path) if self.project_is_dirty() => {
                    self.open_prompt(PromptKind::ConfirmOpen(path), prompt.text.clone());
                    return;
                }
                Ok(path) => self.open_project_discarding(&path),
                Err(error) => Err(error),
            },
            PromptKind::ConfirmOpen(path) => {
                let path = path.clone();
                self.open_project_discarding(&path).inspect_err(|_| {
                    // Return to the path field so the name can be fixed.
                    self.project.prompt = Some(Prompt {
                        kind: PromptKind::Open,
                        text: prompt.text.clone(),
                        error: None,
                        unsaved: String::new(),
                    });
                })
            }
            PromptKind::ConfirmNew => {
                self.reset_project();
                Ok(())
            }
        };
        match result {
            Ok(()) => self.project.prompt = None,
            Err(error) => {
                if let Some(open) = self.project.prompt.as_mut() {
                    open.error = Some(error);
                }
            }
        }
    }

    /// Draw the prompt over the current frame and return the frame hash.
    pub(crate) fn draw_project_prompt(&mut self) -> u64 {
        let Some(prompt) = self.project.prompt.clone() else {
            return self.framebuffer.fnv1a_hash();
        };
        let names = &prompt.unsaved;
        let (title, _, _) = self.project_prompt().expect("prompt present");
        let fb = &mut self.framebuffer;
        let ink = rgb(237, 242, 250);
        let muted = rgb(173, 195, 221);
        let accent = rgb(255, 188, 63);
        fb.fill_rounded_rect(300, 230, 680, 230, 12, rgb(25, 34, 49));
        fb.stroke_rounded_rect(300, 230, 680, 230, 12, rgb(42, 50, 68));
        fb.draw_text(
            330,
            254,
            1,
            "B R O A D S W O R D    /    P R O J E C T",
            accent,
        );
        fb.draw_text(330, 282, 2, title, ink);
        match &prompt.kind {
            PromptKind::SaveAs | PromptKind::Open => {
                fb.fill_rect(330, 322, 620, 34, rgb(13, 19, 30));
                let shown: String = {
                    let chars: Vec<char> = prompt.text.chars().collect();
                    let tail = chars.len().saturating_sub(84);
                    let mut s: String = chars[tail..].iter().collect();
                    if tail > 0 {
                        s.insert_str(0, "...");
                    }
                    s.push('_');
                    s
                };
                fb.draw_text(342, 334, 1, &shown, ink);
            }
            PromptKind::ConfirmOpen(path) => {
                fb.draw_text(330, 322, 1, &format!("Unsaved: {names}"), muted);
                fb.draw_text(
                    330,
                    342,
                    1,
                    &format!("Open {} and discard them?", file_label(path)),
                    ink,
                );
            }
            PromptKind::ConfirmNew => {
                fb.draw_text(330, 322, 1, &format!("Unsaved: {names}"), muted);
                fb.draw_text(
                    330,
                    342,
                    1,
                    "Start a new untitled project and discard them?",
                    ink,
                );
            }
        }
        if let Some(error) = &prompt.error {
            let error: String = error.chars().take(96).collect();
            fb.draw_text(330, 370, 1, &error, rgb(255, 135, 114));
        }
        draw_button(
            fb,
            UiRect::new(330, 400, 260, 40),
            "CONFIRM  [ENTER]",
            accent,
            true,
        );
        draw_button(
            fb,
            UiRect::new(610, 400, 200, 40),
            "CANCEL  [ESC]",
            muted,
            false,
        );
        fb.fnv1a_hash()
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
