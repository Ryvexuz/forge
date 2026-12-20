//! Named Studio projects: New, Open, Save and Save As from the keyboard and
//! scripts, the in-app typed path prompt, and the per-document dirty tracking
//! behind the close guard.
//!
//! Saving goes through `session::storage::Projects`, so Save As never replaces
//! a file this session did not open, and Save refuses a file that changed on
//! disk since it was opened or last saved.
use crate::{
    DesktopStudioApp,
    dcc_stage::DccStageState,
    modes_ui::{UiRect, draw_button, resolve_scratch_file},
    session::StudioSessionData,
    studio_shell::{CadStudioState, MediaStudioState},
    viewport::rgb,
    win32_host::HostEvent,
};
use foundation::sha256::sha256;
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
}

/// Current project identity and the saved baselines used for dirty tracking.
#[derive(Default)]
pub(crate) struct ProjectState {
    path: RefCell<Option<PathBuf>>,
    material: Cell<Option<Digest>>,
    settings: Cell<Option<Digest>>,
    cad: Cell<Option<(usize, u32)>>,
    dcc: RefCell<Option<DccStageState>>,
    /// Studio documents read from the project. Resaving keeps them, and
    /// later tracks replace entries here before saving.
    docs: RefCell<BTreeMap<String, String>>,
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
        if interactive
            .image_doc
            .as_ref()
            .is_some_and(|doc| doc.stroke_count() > 0 || doc.layer_count() > 1 || doc.has_strokes())
        {
            dirty.push(StudioDoc::ImageDoc);
        }
        if self.daw_ws.as_ref().is_some_and(|daw| daw.dirty()) {
            dirty.push(StudioDoc::Daw);
        }
        if let Some(session) = interactive.dcc.session() {
            let mut saved = state.dcc.borrow_mut();
            if saved.is_none() {
                // Nothing was saved or loaded: compare with a fresh stage.
                *saved = crate::dcc_stage::DccStageSession::new()
                    .ok()
                    .map(|fresh| fresh.state);
            }
            if saved.as_ref() != Some(&session.state) {
                dirty.push(StudioDoc::DccStage);
            }
        }
        let cad = &interactive.cad;
        if state.cad.get() != Some((cad.solid_kind_idx, cad.fillet_r_m.to_bits()))
            || cad.dims_m != CadStudioState::default().dims_m
        {
            dirty.push(StudioDoc::Cad);
        }
        if interactive.media.clips != MediaStudioState::default().clips {
            dirty.push(StudioDoc::Media);
        }
        dirty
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
        let cad = &self.workspace.interactive.cad;
        state
            .cad
            .set(Some((cad.solid_kind_idx, cad.fillet_r_m.to_bits())));
    }

    /// Record a project file as the current one after a load or save.
    pub(crate) fn adopt_project(&self, path: &Path, data: &StudioSessionData) {
        *self.project.path.borrow_mut() = Some(path.to_owned());
        *self.project.docs.borrow_mut() = data.studio_docs.clone();
        self.project_saved_as(data);
    }

    /// After a load: keep the file's studio documents and treat the loaded
    /// state as saved.
    pub(crate) fn adopt_opened_docs(&self, data: &StudioSessionData) {
        *self.project.docs.borrow_mut() = data.studio_docs.clone();
        self.mark_project_saved();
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
    /// project save. Saving validates the size of the whole project.
    pub fn set_project_doc(&mut self, name: &str, text: String) -> Result<(), String> {
        if !crate::session::valid_doc_name(name) {
            return Err(format!("invalid studio document name '{name}'"));
        }
        self.project.docs.borrow_mut().insert(name.to_owned(), text);
        Ok(())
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

    /// The DCC stage now matches a stage file on disk.
    pub(crate) fn mark_dcc_stage_saved(&self) {
        *self.project.dcc.borrow_mut() = self
            .workspace
            .interactive
            .dcc
            .session()
            .map(|session| session.state.clone());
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
    /// that this session did not open is never replaced.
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
        let mut next = Self::init_preview(self.corrupt_mode, self.gpu_vis.is_some());
        next.session_files = std::mem::take(&mut self.session_files);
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
                self.session_files = std::mem::take(&mut next.session_files);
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
        let own_save = self.showing_habit()
            || self.showing_notebook()
            || self.showing_cut()
            || self.showing_mix()
            || self.showing_daw_workspace()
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
        self.project.prompt = Some(Prompt {
            kind,
            text,
            error: None,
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
                    self.project.prompt = Some(Prompt {
                        kind: PromptKind::ConfirmOpen(path),
                        ..prompt
                    });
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
        let names = self.unsaved_documents().join(", ");
        let Some(prompt) = self.project.prompt.clone() else {
            return self.framebuffer.fnv1a_hash();
        };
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
