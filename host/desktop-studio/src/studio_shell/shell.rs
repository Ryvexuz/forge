//! Zero-copy Studio UI shell workspace, lazy panel lifecycle, keymaps, and themes (Node 5.4).

use std::collections::BTreeMap;

use agent_api::{AgentSession, BuiltLevel, PolicyBudget};
use live_link::LiveDocument;

use super::interactive::StudioInteractiveState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StudioMode {
    Model,
    Paint,
    Engine,
    Edit,
    Cad,
    Media,
    Audio,
    Sim,
    Dev,
    Eda,
    Geo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioTheme {
    DarkForge,
    DaylightCad,
    HighContrast,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelLifecycle {
    pub mounted: bool,
    pub activations: usize,
    pub deactivations: usize,
}

#[derive(Debug, Clone)]
pub struct Keymap {
    pub bindings: BTreeMap<String, String>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        bindings.insert("F1".into(), "switch_model".into());
        bindings.insert("F2".into(), "switch_paint".into());
        bindings.insert("F3".into(), "switch_engine".into());
        bindings.insert("F4".into(), "switch_edit".into());
        bindings.insert("Ctrl+Z".into(), "undo".into());
        // `save_workspace` is the script alias of `project_save`.
        bindings.insert("Ctrl+S".into(), "save_workspace".into());
        bindings.insert("Ctrl+Shift+S".into(), "project_save_as".into());
        bindings.insert("Ctrl+O".into(), "project_open".into());
        bindings.insert("Ctrl+N".into(), "project_new".into());
        Self { bindings }
    }
}

pub struct SharedCoreContext {
    pub doc: LiveDocument,
    pub camera_pos: [f64; 3],
    pub selected_uri: Option<String>,
    pub core_copies: usize,
}

impl Default for SharedCoreContext {
    fn default() -> Self {
        Self {
            doc: LiveDocument::new(),
            camera_pos: [0.0, 2.5, 8.0],
            selected_uri: None,
            core_copies: 0,
        }
    }
}

pub struct StudioWorkspace {
    pub active_mode: StudioMode,
    pub theme: StudioTheme,
    pub keymap: Keymap,
    pub context: SharedCoreContext,
    pub panels: BTreeMap<StudioMode, PanelLifecycle>,
    pub switch_history: Vec<StudioMode>,
    pub interactive: StudioInteractiveState,
}

impl Default for StudioWorkspace {
    fn default() -> Self {
        Self::new(StudioMode::Model)
    }
}

impl StudioWorkspace {
    pub fn new(initial: StudioMode) -> Self {
        let mut panels = BTreeMap::new();
        panels.insert(
            initial,
            PanelLifecycle {
                mounted: true,
                activations: 1,
                deactivations: 0,
            },
        );
        Self {
            active_mode: initial,
            theme: StudioTheme::DarkForge,
            keymap: Keymap::default(),
            context: SharedCoreContext::default(),
            panels,
            switch_history: vec![initial],
            interactive: StudioInteractiveState::default(),
        }
    }

    /// Switches active mode in place over `SharedCoreContext` with zero core copies.
    pub fn switch_mode(&mut self, next: StudioMode) {
        if self.active_mode == next {
            return;
        }
        if let Some(cur) = self.panels.get_mut(&self.active_mode) {
            cur.mounted = false;
            cur.deactivations += 1;
        }
        let target = self.panels.entry(next).or_insert(PanelLifecycle {
            mounted: false,
            activations: 0,
            deactivations: 0,
        });
        target.mounted = true;
        target.activations += 1;
        self.active_mode = next;
        self.switch_history.push(next);
    }

    pub fn focus_asset(&mut self, uri: impl Into<String>, camera_pos: [f64; 3]) {
        self.context.selected_uri = Some(uri.into());
        self.context.camera_pos = camera_pos;
    }

    pub fn rebind_key(&mut self, key: impl Into<String>, action: impl Into<String>) {
        self.keymap.bindings.insert(key.into(), action.into());
    }

    pub fn set_theme(&mut self, theme: StudioTheme) {
        self.theme = theme;
    }

    pub fn mounted_modes(&self) -> Vec<StudioMode> {
        self.panels
            .iter()
            .filter_map(|(&m, st)| st.mounted.then_some(m))
            .collect()
    }

    pub fn build_level_with_agent(&self, brief: &str) -> Result<BuiltLevel, String> {
        let mut sess = AgentSession::new(PolicyBudget::default());
        sess.build_level_from_brief(brief).map_err(|e| e.to_string())
    }
}
