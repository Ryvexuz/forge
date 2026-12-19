//! Keyboard chord parsing, canonical formatting, and mode-scoped keymap bindings.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;

/// Errors returned when parsing a chord or mutating a [`Keymap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    /// The chord string was empty or contained only whitespace.
    Empty,
    /// A modifier token was not recognized.
    UnknownModifier(String),
    /// The same modifier (or an alias for it) appeared more than once.
    DuplicateModifier(String),
    /// The chord had no non-modifier key token.
    MissingKey,
    /// The chord contained more than one non-modifier key token.
    MultipleKeys,
    /// The chord is already bound in the target scope.
    Duplicate { scope: String, chord: String },
    /// The command identifier was empty, whitespace-only, or contained control characters.
    BadCommand,
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("hotkey chord cannot be empty"),
            Self::UnknownModifier(m) => write!(f, "unknown modifier '{m}'"),
            Self::DuplicateModifier(m) => write!(f, "duplicate modifier '{m}'"),
            Self::MissingKey => f.write_str("hotkey chord is missing a key"),
            Self::MultipleKeys => f.write_str("hotkey chord must contain exactly one key"),
            Self::Duplicate { scope, chord } => {
                write!(f, "chord '{chord}' is already bound in scope '{scope}'")
            }
            Self::BadCommand => {
                f.write_str("command must be non-empty and contain no control characters")
            }
        }
    }
}

impl std::error::Error for HotkeyError {}

/// Modifier flags for a keyboard [`Chord`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    /// Returns a `Modifiers` value with no modifier flags set.
    pub const fn none() -> Self {
        Self {
            ctrl: false,
            shift: false,
            alt: false,
            meta: false,
        }
    }

    /// Returns `true` when no modifier flags are set.
    pub const fn is_empty(self) -> bool {
        !self.ctrl && !self.shift && !self.alt && !self.meta
    }

    const fn canonical_tuple(self) -> (bool, bool, bool, bool) {
        (!self.ctrl, !self.alt, !self.shift, !self.meta)
    }
}

impl Ord for Modifiers {
    fn cmp(&self, other: &Self) -> Ordering {
        self.canonical_tuple().cmp(&other.canonical_tuple())
    }
}

impl PartialOrd for Modifiers {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Canonical keyboard chord consisting of modifiers and a single uppercase key token.
///
/// [`fmt::Display`] formats chords in the platform-independent canonical order
/// `Ctrl+Alt+Shift+Meta+KEY`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Chord {
    pub mods: Modifiers,
    pub key: String,
}

impl Chord {
    /// Parses a chord string case-insensitively with optional whitespace around `+`.
    ///
    /// Accepted modifier aliases:
    /// - `Control` -> `Ctrl`
    /// - `Option` -> `Alt`
    /// - `Cmd` / `Super` / `Win` -> `Meta`
    pub fn parse(input: &str) -> Result<Self, HotkeyError> {
        if input.trim().is_empty() {
            return Err(HotkeyError::Empty);
        }

        let parts: Vec<&str> = input.split('+').map(str::trim).collect();
        let last_idx = parts.len() - 1;

        let mut mods = Modifiers::none();
        let mut key: Option<String> = None;

        for (idx, part) in parts.iter().enumerate() {
            if part.is_empty() {
                return Err(HotkeyError::MissingKey);
            }

            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => {
                    if mods.ctrl {
                        return Err(HotkeyError::DuplicateModifier("Ctrl".to_string()));
                    }
                    mods.ctrl = true;
                }
                "alt" | "option" => {
                    if mods.alt {
                        return Err(HotkeyError::DuplicateModifier("Alt".to_string()));
                    }
                    mods.alt = true;
                }
                "shift" => {
                    if mods.shift {
                        return Err(HotkeyError::DuplicateModifier("Shift".to_string()));
                    }
                    mods.shift = true;
                }
                "meta" | "cmd" | "super" | "win" => {
                    if mods.meta {
                        return Err(HotkeyError::DuplicateModifier("Meta".to_string()));
                    }
                    mods.meta = true;
                }
                _ => {
                    if is_key_token(part, &lower) || idx == last_idx {
                        if key.is_some() {
                            return Err(HotkeyError::MultipleKeys);
                        }
                        key = Some(part.to_uppercase());
                    } else {
                        return Err(HotkeyError::UnknownModifier((*part).to_string()));
                    }
                }
            }
        }

        let Some(key) = key else {
            return Err(HotkeyError::MissingKey);
        };

        Ok(Self { mods, key })
    }
}

impl FromStr for Chord {
    type Err = HotkeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.mods.alt {
            f.write_str("Alt+")?;
        }
        if self.mods.shift {
            f.write_str("Shift+")?;
        }
        if self.mods.meta {
            f.write_str("Meta+")?;
        }
        f.write_str(&self.key)
    }
}

fn is_key_token(raw: &str, lower: &str) -> bool {
    if raw.chars().count() == 1 {
        return true;
    }
    if let Some(num) = lower.strip_prefix('f')
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        if let Ok(n) = num.parse::<u8>() {
            return (1..=24).contains(&n);
        }
        return false;
    }
    if let Some(num) = lower
        .strip_prefix("numpad")
        .or_else(|| lower.strip_prefix("num"))
        && num.len() == 1
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    matches!(
        lower,
        "esc"
            | "escape"
            | "enter"
            | "return"
            | "tab"
            | "space"
            | "backspace"
            | "bs"
            | "delete"
            | "del"
            | "insert"
            | "ins"
            | "home"
            | "end"
            | "pageup"
            | "pgup"
            | "pagedown"
            | "pgdn"
            | "up"
            | "down"
            | "left"
            | "right"
            | "arrowup"
            | "arrowdown"
            | "arrowleft"
            | "arrowright"
            | "plus"
            | "minus"
            | "equal"
            | "equals"
            | "comma"
            | "period"
            | "slash"
            | "backslash"
            | "semicolon"
            | "quote"
            | "apostrophe"
            | "backtick"
            | "grave"
            | "bracketleft"
            | "bracketright"
            | "capslock"
            | "numlock"
            | "scrolllock"
            | "printscreen"
            | "pause"
            | "menu"
            | "contextmenu"
    )
}

fn scope_label(scope: Option<&str>) -> String {
    scope.unwrap_or("global").to_string()
}

/// Deterministic, mode-scoped hotkey table backed by [`BTreeMap`].
///
/// Global bindings (`scope = None`) act as fallbacks when the active mode has no
/// binding for the same [`Chord`]. Mode scopes are stored separately from global
/// bindings so a mode literally named `"global"` cannot collide with `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keymap {
    global: BTreeMap<Chord, String>,
    scopes: BTreeMap<String, BTreeMap<Chord, String>>,
}

impl Keymap {
    /// Creates an empty keymap.
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `chord` to `command` in `scope` (`None` for global, `Some(mode)` for a mode).
    ///
    /// Rejects duplicate bindings for the same canonical chord within the same scope.
    pub fn bind(
        &mut self,
        scope: Option<&str>,
        chord: &str,
        command: &str,
    ) -> Result<(), HotkeyError> {
        let trimmed_cmd = command.trim();
        if trimmed_cmd.is_empty() || trimmed_cmd.chars().any(char::is_control) {
            return Err(HotkeyError::BadCommand);
        }

        let parsed = Chord::parse(chord)?;
        let exists = match scope {
            None => self.global.contains_key(&parsed),
            Some(mode) => self
                .scopes
                .get(mode)
                .is_some_and(|m| m.contains_key(&parsed)),
        };
        if exists {
            return Err(HotkeyError::Duplicate {
                scope: scope_label(scope),
                chord: parsed.to_string(),
            });
        }

        let target = match scope {
            None => &mut self.global,
            Some(mode) => self.scopes.entry(mode.to_string()).or_default(),
        };
        target.insert(parsed, trimmed_cmd.to_string());
        Ok(())
    }

    /// Removes the binding for `chord` in `scope`.
    ///
    /// Returns the removed command when present, or `Ok(None)` when not bound.
    pub fn unbind(
        &mut self,
        scope: Option<&str>,
        chord: &str,
    ) -> Result<Option<String>, HotkeyError> {
        let parsed = Chord::parse(chord)?;
        match scope {
            None => Ok(self.global.remove(&parsed)),
            Some(mode) => {
                let mut remove_scope = false;
                let removed = if let Some(map) = self.scopes.get_mut(mode) {
                    let r = map.remove(&parsed);
                    remove_scope = map.is_empty();
                    r
                } else {
                    None
                };
                if remove_scope {
                    self.scopes.remove(mode);
                }
                Ok(removed)
            }
        }
    }

    /// Resolves `chord` for `active_mode`, preferring the mode binding over the global fallback.
    pub fn resolve(&self, active_mode: Option<&str>, chord: &Chord) -> Option<&str> {
        if let Some(mode) = active_mode
            && let Some(cmd) = self.scopes.get(mode).and_then(|m| m.get(chord))
        {
            return Some(cmd.as_str());
        }
        self.global.get(chord).map(String::as_str)
    }

    /// Lists all global bindings shadowed by one or more mode-scoped bindings.
    ///
    /// Each entry is `(canonical_chord, scope, command)`, where `scope` is `"global"` for the
    /// global binding or the mode identifier for the overriding binding. The returned list is
    /// sorted lexicographically for deterministic output.
    pub fn conflicts(&self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for (chord, global_cmd) in &self.global {
            let mut shadowed = false;
            for (mode, map) in &self.scopes {
                if let Some(mode_cmd) = map.get(chord) {
                    if !shadowed {
                        out.push((chord.to_string(), "global".to_string(), global_cmd.clone()));
                        shadowed = true;
                    }
                    out.push((chord.to_string(), mode.clone(), mode_cmd.clone()));
                }
            }
        }
        out.sort();
        out
    }

    /// Returns the total number of bindings across global and all mode scopes.
    pub fn len(&self) -> usize {
        self.global.len() + self.scopes.values().map(BTreeMap::len).sum::<usize>()
    }

    /// Returns `true` when no bindings are registered.
    pub fn is_empty(&self) -> bool {
        self.global.is_empty() && self.scopes.values().all(BTreeMap::is_empty)
    }
}
