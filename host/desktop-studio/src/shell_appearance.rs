//! Shell appearance settings state: live themes and conflict-checked shortcut bindings (Wave 11).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use editor_shell::hotkey::{Chord, Keymap as EditorKeymap};
use editor_shell::theme::{self, Theme as EditorTheme, ThemeError};

use crate::DesktopStudioApp;
pub use crate::studio_shell::shell::KeymapError;
use crate::studio_shell::{Keymap, StudioTheme};
pub use crate::viewport::{ChromePalette, editor_theme_for_studio_theme};

#[derive(Debug, Clone)]
pub(crate) struct SharedAppearanceTheme {
    pub(crate) palette: ChromePalette,
    pub(crate) editor_theme: EditorTheme,
    pub(crate) revision: u64,
}

impl Default for SharedAppearanceTheme {
    fn default() -> Self {
        Self {
            palette: ChromePalette::dark_forge(),
            editor_theme: editor_theme_for_studio_theme(StudioTheme::DarkForge),
            revision: 0,
        }
    }
}

enum PendingThemeLink {
    Empty,
    Created(Weak<Mutex<SharedAppearanceTheme>>),
    Armed(Weak<Mutex<SharedAppearanceTheme>>),
}

thread_local! {
    static PENDING_THEME_LINK: RefCell<PendingThemeLink> = const { RefCell::new(PendingThemeLink::Empty) };
}

fn register_pending_theme_link(shared: &Arc<Mutex<SharedAppearanceTheme>>) {
    PENDING_THEME_LINK.with(|slot| {
        *slot.borrow_mut() = PendingThemeLink::Created(Arc::downgrade(shared));
    });
}

pub(crate) fn arm_pending_theme_link() {
    PENDING_THEME_LINK.with(|slot| {
        let mut guard = slot.borrow_mut();
        let next = match std::mem::replace(&mut *guard, PendingThemeLink::Empty) {
            PendingThemeLink::Created(weak) if weak.strong_count() > 0 => {
                PendingThemeLink::Armed(weak)
            }
            _ => PendingThemeLink::Empty,
        };
        *guard = next;
    });
}

pub(crate) fn take_armed_theme_link() -> Option<Arc<Mutex<SharedAppearanceTheme>>> {
    PENDING_THEME_LINK.with(|slot| {
        let prev = std::mem::replace(&mut *slot.borrow_mut(), PendingThemeLink::Empty);
        match prev {
            PendingThemeLink::Armed(weak) => weak.upgrade(),
            _ => None,
        }
    })
}

/// The active shell theme selection: either a built-in [`StudioTheme`] preset or a
/// custom `editor_shell::theme::Theme`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTheme {
    Preset(StudioTheme),
    Custom(EditorTheme),
}

impl Default for ActiveTheme {
    fn default() -> Self {
        Self::Preset(StudioTheme::DarkForge)
    }
}

impl ActiveTheme {
    pub fn preset(&self) -> Option<StudioTheme> {
        match self {
            Self::Preset(preset) => Some(*preset),
            Self::Custom(_) => None,
        }
    }

    pub fn editor_theme(&self) -> EditorTheme {
        match self {
            Self::Preset(preset) => editor_theme_for_studio_theme(*preset),
            Self::Custom(theme) => theme.clone(),
        }
    }

    pub fn chrome_palette(&self) -> ChromePalette {
        match self {
            Self::Preset(preset) => ChromePalette::for_studio_theme(*preset),
            Self::Custom(theme) => ChromePalette::from_editor_theme(theme),
        }
    }

    pub fn is_default_dark(&self) -> bool {
        self.chrome_palette().is_default_dark
    }
}

fn build_editor_keymap_lossy(bindings: &BTreeMap<String, String>) -> EditorKeymap {
    let mut out = EditorKeymap::new();
    for (chord, action) in bindings {
        let _ = out.bind(None, chord, action);
    }
    out
}

/// Shell appearance settings held on [`DesktopStudioApp`]: active theme selection and
/// canonical, conflict-checked shortcut bindings.
#[derive(Debug)]
pub struct ShellAppearanceState {
    active_theme: ActiveTheme,
    /// The file the custom theme came from.
    custom_theme_path: Option<PathBuf>,
    synced_workspace_theme: StudioTheme,
    synced_workspace_theme_gen: u64,
    keymap: Keymap,
    editor_keymap: EditorKeymap,
    synced_workspace_bindings: BTreeMap<String, String>,
    last_error: Option<String>,
    linked_theme: Arc<Mutex<SharedAppearanceTheme>>,
}

impl Clone for ShellAppearanceState {
    fn clone(&self) -> Self {
        let shared = Arc::new(Mutex::new(SharedAppearanceTheme {
            palette: self.active_theme.chrome_palette(),
            editor_theme: self.active_theme.editor_theme(),
            revision: 0,
        }));
        Self {
            active_theme: self.active_theme.clone(),
            custom_theme_path: self.custom_theme_path.clone(),
            synced_workspace_theme: self.synced_workspace_theme,
            synced_workspace_theme_gen: self.synced_workspace_theme_gen,
            keymap: self.keymap.clone(),
            editor_keymap: self.editor_keymap.clone(),
            synced_workspace_bindings: self.synced_workspace_bindings.clone(),
            last_error: self.last_error.clone(),
            linked_theme: shared,
        }
    }
}

impl Default for ShellAppearanceState {
    fn default() -> Self {
        let keymap = Keymap::default();
        let editor_keymap = keymap
            .to_editor_keymap()
            .unwrap_or_else(|_| build_editor_keymap_lossy(&keymap.bindings));
        let synced_workspace_bindings = keymap.bindings.clone();
        let linked_theme = Arc::new(Mutex::new(SharedAppearanceTheme::default()));
        register_pending_theme_link(&linked_theme);
        Self {
            active_theme: ActiveTheme::default(),
            custom_theme_path: None,
            synced_workspace_theme: StudioTheme::DarkForge,
            synced_workspace_theme_gen: 0,
            keymap,
            editor_keymap,
            synced_workspace_bindings,
            last_error: None,
            linked_theme,
        }
    }
}

impl ShellAppearanceState {
    pub fn active_theme(&self) -> &ActiveTheme {
        &self.active_theme
    }

    /// The file the custom theme was loaded from, or the one the settings name
    /// but that could not be loaded.
    pub fn custom_theme_path(&self) -> Option<&Path> {
        self.custom_theme_path.as_deref()
    }

    pub(crate) fn keep_custom_theme_path(&mut self, path: PathBuf) {
        self.custom_theme_path = Some(path);
    }

    pub fn preset_theme(&self) -> Option<StudioTheme> {
        self.active_theme.preset()
    }

    pub fn editor_theme(&self) -> EditorTheme {
        self.active_theme.editor_theme()
    }

    pub fn chrome_palette(&self) -> ChromePalette {
        self.active_theme.chrome_palette()
    }

    pub fn is_default_theme(&self) -> bool {
        self.active_theme.is_default_dark()
    }

    fn publish_theme_to_link(&self) {
        let mut guard = self.linked_theme.lock().unwrap_or_else(|e| e.into_inner());
        guard.palette = self.active_theme.chrome_palette();
        guard.editor_theme = self.active_theme.editor_theme();
        guard.revision = guard.revision.wrapping_add(1);
    }

    pub fn set_theme(&mut self, theme: StudioTheme) {
        self.active_theme = ActiveTheme::Preset(theme);
        self.custom_theme_path = None;
        self.last_error = None;
        self.publish_theme_to_link();
    }

    pub fn set_custom_theme(&mut self, theme: EditorTheme) {
        self.active_theme = ActiveTheme::Custom(theme);
        self.custom_theme_path = None;
        self.last_error = None;
        self.publish_theme_to_link();
    }

    pub fn load_theme_text(&mut self, text: &str) -> Result<(), ThemeError> {
        match theme::load(text) {
            Ok(parsed) => {
                self.active_theme = ActiveTheme::Custom(parsed);
                self.custom_theme_path = None;
                self.last_error = None;
                self.publish_theme_to_link();
                Ok(())
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                Err(err)
            }
        }
    }

    pub fn save_theme_text(&self) -> String {
        theme::save(&self.editor_theme())
    }

    pub fn reset_theme(&mut self) {
        self.active_theme = ActiveTheme::Preset(StudioTheme::DarkForge);
        self.custom_theme_path = None;
        self.last_error = None;
        self.publish_theme_to_link();
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn editor_keymap(&self) -> &EditorKeymap {
        &self.editor_keymap
    }

    pub fn bindings(&self) -> &BTreeMap<String, String> {
        &self.keymap.bindings
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Resolves `chord` using `editor_shell::hotkey::Chord` canonicalization.
    pub fn resolve_shortcut(&self, chord: &str) -> Result<Option<&str>, KeymapError> {
        let parsed = Chord::parse(chord).map_err(|err| KeymapError::InvalidChord {
            chord: chord.to_string(),
            reason: err.to_string(),
        })?;
        if let Some(cmd) = self.editor_keymap.resolve(None, &parsed) {
            return Ok(Some(cmd));
        }
        self.keymap.resolve(chord)
    }

    pub fn chord_for_action(&self, action: &str) -> Option<&str> {
        self.keymap.chord_for_action(action)
    }

    /// Binds `chord` to `action`, refusing if `chord` is already bound without mutating state.
    pub fn bind_shortcut(&mut self, chord: &str, action: &str) -> Result<String, KeymapError> {
        let mut next_keymap = self.keymap.clone();
        let canonical = match next_keymap.try_bind(chord, action) {
            Ok(canonical) => canonical,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        let next_editor = match next_keymap.to_editor_keymap() {
            Ok(map) => map,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        self.keymap = next_keymap;
        self.editor_keymap = next_editor;
        self.last_error = None;
        Ok(canonical)
    }

    /// Rebinds `action` to `new_chord` (removing its prior chord), refusing conflicts without
    /// mutating any existing bindings.
    pub fn rebind_action(&mut self, action: &str, new_chord: &str) -> Result<String, KeymapError> {
        let mut next_keymap = self.keymap.clone();
        let canonical = match next_keymap.try_rebind_action(action, new_chord) {
            Ok(canonical) => canonical,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        let next_editor = match next_keymap.to_editor_keymap() {
            Ok(map) => map,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        self.keymap = next_keymap;
        self.editor_keymap = next_editor;
        self.last_error = None;
        Ok(canonical)
    }

    /// Moves whatever action is currently on `old_chord` onto `new_chord`, refusing conflicts
    /// without mutating existing bindings.
    pub fn rebind_key(&mut self, old_chord: &str, new_chord: &str) -> Result<String, KeymapError> {
        let mut next_keymap = self.keymap.clone();
        let canonical = match next_keymap.try_rebind_key(old_chord, new_chord) {
            Ok(canonical) => canonical,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        let next_editor = match next_keymap.to_editor_keymap() {
            Ok(map) => map,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        self.keymap = next_keymap;
        self.editor_keymap = next_editor;
        self.last_error = None;
        Ok(canonical)
    }

    /// Unbinds `chord`, returning the previously bound action if one existed.
    pub fn unbind_shortcut(&mut self, chord: &str) -> Result<Option<String>, KeymapError> {
        let mut next_keymap = self.keymap.clone();
        let removed = match next_keymap.unbind(chord) {
            Ok(removed) => removed,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };
        self.editor_keymap = next_keymap
            .to_editor_keymap()
            .unwrap_or_else(|_| build_editor_keymap_lossy(&next_keymap.bindings));
        self.keymap = next_keymap;
        self.last_error = None;
        Ok(removed)
    }

    /// Restores the default shortcut bindings.
    pub fn reset_shortcuts(&mut self) {
        let keymap = Keymap::default();
        self.editor_keymap = keymap
            .to_editor_keymap()
            .unwrap_or_else(|_| build_editor_keymap_lossy(&keymap.bindings));
        self.keymap = keymap;
        self.last_error = None;
    }

    pub(crate) fn sync_theme_from_workspace(&mut self, ws_theme: StudioTheme, ws_theme_gen: u64) {
        if ws_theme != self.synced_workspace_theme
            || ws_theme_gen != self.synced_workspace_theme_gen
        {
            self.active_theme = ActiveTheme::Preset(ws_theme);
            self.custom_theme_path = None;
            self.synced_workspace_theme = ws_theme;
            self.synced_workspace_theme_gen = ws_theme_gen;
            self.publish_theme_to_link();
        }
    }

    pub(crate) fn sync_bindings_from_workspace(&mut self, ws_bindings: &BTreeMap<String, String>) {
        if ws_bindings != &self.synced_workspace_bindings {
            self.keymap.bindings = ws_bindings.clone();
            self.editor_keymap = self
                .keymap
                .to_editor_keymap()
                .unwrap_or_else(|_| build_editor_keymap_lossy(&self.keymap.bindings));
            self.synced_workspace_bindings = ws_bindings.clone();
        }
    }

    pub(crate) fn sync_from_workspace(
        &mut self,
        ws_theme: StudioTheme,
        ws_theme_gen: u64,
        ws_bindings: &BTreeMap<String, String>,
    ) {
        self.sync_theme_from_workspace(ws_theme, ws_theme_gen);
        self.sync_bindings_from_workspace(ws_bindings);
    }

    pub(crate) fn has_local_keymap_changes(&self) -> bool {
        self.keymap.bindings != self.synced_workspace_bindings
    }

    pub(crate) fn mark_workspace_theme_synced(&mut self, ws_theme: StudioTheme, ws_theme_gen: u64) {
        self.synced_workspace_theme = ws_theme;
        self.synced_workspace_theme_gen = ws_theme_gen;
    }

    pub(crate) fn mark_workspace_bindings_synced(
        &mut self,
        ws_bindings: &BTreeMap<String, String>,
    ) {
        self.synced_workspace_bindings = ws_bindings.clone();
    }
}

impl DesktopStudioApp {
    pub fn active_theme(&self) -> &ActiveTheme {
        self.shell_appearance.active_theme()
    }

    /// Selects a built-in [`StudioTheme`] and updates workspace + rendered framebuffer palette.
    pub fn set_theme(&mut self, theme: StudioTheme) {
        self.attach_pending_user_settings();
        self.workspace.set_theme(theme);
        self.shell_appearance.set_theme(theme);
        self.shell_appearance
            .mark_workspace_theme_synced(theme, self.workspace.theme_generation);
        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
    }

    /// Applies a custom `editor_shell::theme::Theme` directly to shell rendering.
    pub fn set_custom_theme(&mut self, theme: EditorTheme) {
        self.attach_pending_user_settings();
        self.shell_appearance.set_custom_theme(theme);
        self.shell_appearance
            .mark_workspace_theme_synced(self.workspace.theme, self.workspace.theme_generation);
        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
    }

    /// Parses and applies an `editor_shell::theme` v1 document (`schema=1`).
    pub fn load_theme_text(&mut self, text: &str) -> Result<(), ThemeError> {
        self.attach_pending_user_settings();
        self.shell_appearance.load_theme_text(text)?;
        self.shell_appearance
            .mark_workspace_theme_synced(self.workspace.theme, self.workspace.theme_generation);
        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
        Ok(())
    }

    /// Loads a custom theme file and remembers its path in the user settings.
    pub fn load_theme_file(&mut self, path: &Path) -> Result<(), String> {
        self.attach_pending_user_settings();
        let fail = |why: String| format!("Theme file {} not loaded: {why}", path.display());
        let absolute = std::path::absolute(path).map_err(|e| fail(e.to_string()))?;
        let text = std::fs::read_to_string(&absolute).map_err(|e| fail(e.to_string()))?;
        self.shell_appearance
            .load_theme_text(&text)
            .map_err(|e| fail(e.to_string()))?;
        self.shell_appearance.keep_custom_theme_path(absolute);
        self.shell_appearance
            .mark_workspace_theme_synced(self.workspace.theme, self.workspace.theme_generation);
        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
        Ok(())
    }

    /// Serializes the active theme in `editor_shell::theme` v1 format.
    pub fn save_theme_text(&self) -> String {
        self.shell_appearance.save_theme_text()
    }

    /// Resets the shell theme to the default [`StudioTheme::DarkForge`] palette.
    pub fn reset_theme(&mut self) {
        self.set_theme(StudioTheme::DarkForge);
    }

    /// Binds `chord` to `action`, refusing conflicting chords without mutating existing bindings.
    pub fn bind_shortcut(&mut self, chord: &str, action: &str) -> Result<String, KeymapError> {
        self.sync_shell_appearance();
        let canonical = self.shell_appearance.bind_shortcut(chord, action)?;
        self.workspace.keymap = self.shell_appearance.keymap().clone();
        self.shell_appearance
            .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        self.persist_user_settings();
        Ok(canonical)
    }

    /// Rebinds `action` to `new_chord`, clearing `action`'s previous chord and refusing
    /// conflicts with any other bound action without mutating existing bindings.
    pub fn rebind_shortcut(
        &mut self,
        action: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        self.sync_shell_appearance();
        let canonical = self.shell_appearance.rebind_action(action, new_chord)?;
        self.workspace.keymap = self.shell_appearance.keymap().clone();
        self.shell_appearance
            .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        self.persist_user_settings();
        Ok(canonical)
    }

    /// Moves the action currently bound to `old_chord` onto `new_chord`, refusing conflicts
    /// without mutating existing bindings.
    pub fn rebind_shortcut_key(
        &mut self,
        old_chord: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        self.sync_shell_appearance();
        let canonical = self.shell_appearance.rebind_key(old_chord, new_chord)?;
        self.workspace.keymap = self.shell_appearance.keymap().clone();
        self.shell_appearance
            .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        self.persist_user_settings();
        Ok(canonical)
    }

    /// Unbinds `chord`, returning the previously bound action if present.
    pub fn unbind_shortcut(&mut self, chord: &str) -> Result<Option<String>, KeymapError> {
        self.sync_shell_appearance();
        let removed = self.shell_appearance.unbind_shortcut(chord)?;
        self.workspace.keymap = self.shell_appearance.keymap().clone();
        self.shell_appearance
            .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        self.persist_user_settings();
        Ok(removed)
    }

    /// Restores the default shortcut bindings across both appearance state and workspace.
    pub fn reset_shortcuts(&mut self) {
        self.attach_pending_user_settings();
        self.shell_appearance.reset_shortcuts();
        self.workspace.keymap = self.shell_appearance.keymap().clone();
        self.shell_appearance
            .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        self.persist_user_settings();
    }

    /// Puts `keymap` in force on both sides.
    pub(crate) fn adopt_keymap(&mut self, keymap: Keymap) {
        self.shell_appearance.keymap = keymap.clone();
        self.shell_appearance.editor_keymap = keymap
            .to_editor_keymap()
            .unwrap_or_else(|_| build_editor_keymap_lossy(&keymap.bindings));
        self.shell_appearance
            .mark_workspace_bindings_synced(&keymap.bindings);
        self.workspace.keymap = keymap;
    }

    /// Resolves `chord` against the active shortcut keymap.
    pub fn resolve_shortcut(&self, chord: &str) -> Result<Option<String>, KeymapError> {
        if self.shell_appearance.has_local_keymap_changes() {
            return self
                .shell_appearance
                .resolve_shortcut(chord)
                .map(|opt| opt.map(str::to_string));
        }
        self.workspace
            .resolve_key(chord)
            .map(|opt| opt.map(str::to_string))
    }

    /// Reconciles `self.shell_appearance`, `self.workspace`, and `self.framebuffer`.
    pub fn sync_shell_appearance(&mut self) {
        self.attach_pending_user_settings();
        // 1. Reconcile theme: workspace wins only if externally changed since last sync;
        //    otherwise direct mutations on `self.shell_appearance` propagate outward.
        if self.workspace.theme != self.shell_appearance.synced_workspace_theme
            || self.workspace.theme_generation != self.shell_appearance.synced_workspace_theme_gen
        {
            self.shell_appearance
                .sync_theme_from_workspace(self.workspace.theme, self.workspace.theme_generation);
        } else if let Some(preset) = self.shell_appearance.preset_theme()
            && preset != self.workspace.theme
        {
            self.workspace.set_theme(preset);
            self.shell_appearance
                .mark_workspace_theme_synced(preset, self.workspace.theme_generation);
        }

        // 2. Reconcile keymap: local edits on `self.shell_appearance` push into workspace;
        //    external edits on `self.workspace.keymap` (e.g. script `rebind_key`) pull in.
        if self.shell_appearance.has_local_keymap_changes() {
            self.workspace.keymap = self.shell_appearance.keymap().clone();
            self.shell_appearance
                .mark_workspace_bindings_synced(&self.workspace.keymap.bindings);
        } else if self.workspace.keymap.bindings != self.shell_appearance.synced_workspace_bindings
        {
            self.shell_appearance
                .sync_bindings_from_workspace(&self.workspace.keymap.bindings);
        }

        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
    }

    pub(crate) fn sync_shell_appearance_from_workspace(&mut self) {
        self.attach_pending_user_settings();
        self.shell_appearance.sync_from_workspace(
            self.workspace.theme,
            self.workspace.theme_generation,
            &self.workspace.keymap.bindings,
        );
        self.apply_shell_theme_to_framebuffer();
        self.persist_user_settings();
    }

    fn apply_shell_theme_to_framebuffer(&mut self) {
        let palette = self.shell_appearance.chrome_palette();
        let editor_theme = self.shell_appearance.editor_theme();
        self.framebuffer.set_chrome_palette(palette, editor_theme);
    }
}
