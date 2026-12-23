//! Zero-copy Studio UI shell workspace, lazy panel lifecycle, keymaps, and themes (Node 5.4).

use std::collections::BTreeMap;
use std::fmt;

use agent_api::{AgentSession, BuiltLevel, PolicyBudget};
use editor_shell::hotkey::{Chord, HotkeyError, Keymap as EditorKeymap};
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum StudioTheme {
    #[default]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapError {
    InvalidChord {
        chord: String,
        reason: String,
    },
    InvalidAction {
        action: String,
        reason: String,
    },
    Conflict {
        chord: String,
        existing_action: String,
        requested_action: String,
    },
    NotBound {
        chord: String,
    },
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChord { chord, reason } => {
                write!(f, "invalid shortcut chord '{chord}': {reason}")
            }
            Self::InvalidAction { action, reason } => {
                write!(f, "invalid shortcut action '{action}': {reason}")
            }
            Self::Conflict {
                chord,
                existing_action,
                requested_action,
            } => write!(
                f,
                "shortcut conflict: '{chord}' is already bound to '{existing_action}' (cannot bind '{requested_action}')"
            ),
            Self::NotBound { chord } => {
                write!(f, "shortcut '{chord}' is not currently bound")
            }
        }
    }
}

impl std::error::Error for KeymapError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    pub bindings: BTreeMap<String, String>,
}

fn parse_chord(chord: &str) -> Result<Chord, KeymapError> {
    Chord::parse(chord).map_err(|err| KeymapError::InvalidChord {
        chord: chord.to_string(),
        reason: err.to_string(),
    })
}

fn validate_action(action: &str) -> Result<String, KeymapError> {
    let trimmed = action.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(KeymapError::InvalidAction {
            action: action.to_string(),
            reason: "action must be non-empty and contain no control characters".to_string(),
        });
    }
    Ok(trimmed.to_string())
}

fn is_title_case_named_key(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest = chars.as_str();
    !rest.is_empty() && first.is_ascii_uppercase() && rest.chars().all(|c| c.is_ascii_lowercase())
}

fn format_storage_chord(parsed: &Chord, raw: &str) -> String {
    let trimmed = raw.trim();
    if parsed.mods.is_empty()
        && trimmed.eq_ignore_ascii_case(&parsed.key)
        && is_title_case_named_key(trimmed)
    {
        return trimmed.to_string();
    }
    parsed.to_string()
}

impl Keymap {
    pub fn canonicalize_chord(chord: &str) -> Result<String, KeymapError> {
        Ok(parse_chord(chord)?.to_string())
    }

    fn find_chord_entry(&self, target: &Chord) -> Option<(&str, &str)> {
        let canonical = target.to_string();
        if let Some((k, v)) = self.bindings.get_key_value(&canonical) {
            return Some((k.as_str(), v.as_str()));
        }
        self.bindings.iter().find_map(|(k, v)| {
            Chord::parse(k)
                .ok()
                .filter(|parsed| parsed == target)
                .map(|_| (k.as_str(), v.as_str()))
        })
    }

    /// Resolves `chord` (case- and modifier-order-insensitively) to its bound action.
    pub fn resolve(&self, chord: &str) -> Result<Option<&str>, KeymapError> {
        let parsed = parse_chord(chord)?;
        Ok(self.find_chord_entry(&parsed).map(|(_, action)| action))
    }

    /// Returns the first bound chord string for `action`, if any.
    pub fn chord_for_action(&self, action: &str) -> Option<&str> {
        self.bindings
            .iter()
            .find(|(_, bound)| bound.as_str() == action)
            .map(|(key, _)| key.as_str())
    }

    /// Binds `chord` to `action`, refusing if `chord` is already bound (without mutating).
    pub fn try_bind(&mut self, chord: &str, action: &str) -> Result<String, KeymapError> {
        let action = validate_action(action)?;
        let parsed = parse_chord(chord)?;
        let canonical = parsed.to_string();
        if let Some((_, existing)) = self.find_chord_entry(&parsed) {
            return Err(KeymapError::Conflict {
                chord: canonical,
                existing_action: existing.to_string(),
                requested_action: action,
            });
        }
        self.bindings.insert(canonical.clone(), action);
        Ok(canonical)
    }

    /// Canonicalises `chord` and binds it to `action`, overwriting any existing binding
    /// for the same chord while rejecting unparsable chords or invalid action names.
    pub fn bind_overwrite(&mut self, chord: &str, action: &str) -> Result<String, KeymapError> {
        let action = validate_action(action)?;
        let parsed = parse_chord(chord)?;
        let storage_key = format_storage_chord(&parsed, chord);
        self.bindings
            .retain(|k, _| Chord::parse(k).ok().as_ref() != Some(&parsed));
        self.bindings.insert(storage_key.clone(), action);
        Ok(storage_key)
    }

    /// Rebinds `action` onto `new_chord`, clearing `action`'s prior chord(s).
    ///
    /// Refuses with [`KeymapError::Conflict`] without mutating existing bindings if
    /// `new_chord` is already assigned to a different action.
    pub fn try_rebind_action(
        &mut self,
        action: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        let action = validate_action(action)?;
        let parsed = parse_chord(new_chord)?;
        let canonical = parsed.to_string();
        if let Some((existing_key, existing_action)) = self
            .find_chord_entry(&parsed)
            .map(|(k, v)| (k.to_string(), v.to_string()))
        {
            if existing_action != action {
                return Err(KeymapError::Conflict {
                    chord: canonical,
                    existing_action,
                    requested_action: action,
                });
            }
            if existing_key != canonical {
                self.bindings.remove(&existing_key);
                self.bindings.insert(canonical.clone(), action);
            }
            return Ok(canonical);
        }
        self.bindings.retain(|_, bound| bound != &action);
        self.bindings.insert(canonical.clone(), action);
        Ok(canonical)
    }

    /// Moves the action currently bound to `old_chord` onto `new_chord`.
    ///
    /// Refuses without side effects if `old_chord` is unbound or `new_chord` is already
    /// assigned to a different action.
    pub fn try_rebind_key(
        &mut self,
        old_chord: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        let old_parsed = parse_chord(old_chord)?;
        let new_parsed = parse_chord(new_chord)?;
        let Some((old_key, action)) = self
            .find_chord_entry(&old_parsed)
            .map(|(k, v)| (k.to_string(), v.to_string()))
        else {
            return Err(KeymapError::NotBound {
                chord: old_parsed.to_string(),
            });
        };
        let new_canonical = new_parsed.to_string();
        if old_parsed == new_parsed {
            if old_key != new_canonical {
                self.bindings.remove(&old_key);
                self.bindings.insert(new_canonical.clone(), action);
            }
            return Ok(new_canonical);
        }
        if let Some((_, existing_action)) = self.find_chord_entry(&new_parsed) {
            return Err(KeymapError::Conflict {
                chord: new_canonical,
                existing_action: existing_action.to_string(),
                requested_action: action,
            });
        }
        self.bindings.remove(&old_key);
        self.bindings.insert(new_canonical.clone(), action);
        Ok(new_canonical)
    }

    /// Removes the binding for `chord` (if present) and returns the unbound action.
    pub fn unbind(&mut self, chord: &str) -> Result<Option<String>, KeymapError> {
        let parsed = parse_chord(chord)?;
        let Some(existing_key) = self.find_chord_entry(&parsed).map(|(k, _)| k.to_string()) else {
            return Ok(None);
        };
        Ok(self.bindings.remove(&existing_key))
    }

    /// Exports all global bindings into `editor_shell::hotkey::Keymap`, rejecting conflicts.
    pub fn to_editor_keymap(&self) -> Result<EditorKeymap, KeymapError> {
        let mut out = EditorKeymap::new();
        for (chord, action) in &self.bindings {
            out.bind(None, chord, action).map_err(|err| match err {
                HotkeyError::Duplicate { chord, .. } => {
                    let existing = Chord::parse(&chord)
                        .ok()
                        .and_then(|c| out.resolve(None, &c))
                        .unwrap_or("")
                        .to_string();
                    KeymapError::Conflict {
                        chord,
                        existing_action: existing,
                        requested_action: action.clone(),
                    }
                }
                HotkeyError::BadCommand => KeymapError::InvalidAction {
                    action: action.clone(),
                    reason: err.to_string(),
                },
                other => KeymapError::InvalidChord {
                    chord: chord.clone(),
                    reason: other.to_string(),
                },
            })?;
        }
        Ok(out)
    }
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
    pub(crate) theme_generation: u64,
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
        crate::shell_appearance::arm_pending_theme_link();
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
            theme_generation: 0,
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

    /// Binds `key` to `action`. Returns `None` once applied, or the reason it was refused:
    /// an invalid chord or action, or a chord already bound to a different action.
    /// A refusal leaves every binding unchanged.
    pub fn rebind_key(
        &mut self,
        key: impl Into<String>,
        action: impl Into<String>,
    ) -> Option<KeymapError> {
        self.apply_rebind(&key.into(), &action.into()).err()
    }

    fn apply_rebind(&mut self, key: &str, action: &str) -> Result<(), KeymapError> {
        let action = validate_action(action)?;
        if let Some(existing) = self.keymap.resolve(key)?
            && existing != action
        {
            return Err(KeymapError::Conflict {
                chord: Keymap::canonicalize_chord(key)?,
                existing_action: existing.to_string(),
                requested_action: action,
            });
        }
        self.keymap.bind_overwrite(key, &action)?;
        Ok(())
    }

    pub fn try_bind_key(&mut self, chord: &str, action: &str) -> Result<String, KeymapError> {
        self.keymap.try_bind(chord, action)
    }

    pub fn try_rebind_action(
        &mut self,
        action: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        self.keymap.try_rebind_action(action, new_chord)
    }

    pub fn try_rebind_key(
        &mut self,
        old_chord: &str,
        new_chord: &str,
    ) -> Result<String, KeymapError> {
        self.keymap.try_rebind_key(old_chord, new_chord)
    }

    pub fn unbind_key(&mut self, chord: &str) -> Result<Option<String>, KeymapError> {
        self.keymap.unbind(chord)
    }

    pub fn resolve_key(&self, chord: &str) -> Result<Option<&str>, KeymapError> {
        self.keymap.resolve(chord)
    }

    pub fn set_theme(&mut self, theme: StudioTheme) {
        self.theme = theme;
        self.theme_generation = self.theme_generation.wrapping_add(1);
    }

    pub fn mounted_modes(&self) -> Vec<StudioMode> {
        self.panels
            .iter()
            .filter_map(|(&m, st)| st.mounted.then_some(m))
            .collect()
    }

    pub fn build_level_with_agent(&self, brief: &str) -> Result<BuiltLevel, String> {
        let mut sess = AgentSession::new(PolicyBudget::default());
        sess.build_level_from_brief(brief)
            .map_err(|e| e.to_string())
    }
}
