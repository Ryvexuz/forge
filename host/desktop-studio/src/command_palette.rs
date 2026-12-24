//! Command palette over the script verb registry (Wave 11).
//!
//! The palette is a keyboard-driven state machine. The host feeds it chords
//! ([`CommandPaletteState::handle_chord`]) and typed text
//! ([`CommandPaletteState::type_text`]), draws [`CommandPaletteState::results`],
//! and runs the script line carried by [`PaletteOutcome::Run`].

use std::collections::BTreeMap;

use editor_shell::fuzzy;
use editor_shell::hotkey::Chord;
use editor_shell::mru::MruList;

use crate::verb_registry::{self, VERBS, VerbSpec};

/// Chord that opens and closes the palette.
pub const TOGGLE_CHORD: &str = "Ctrl+Shift+P";
/// Number of recently run verbs the palette remembers.
pub const RECENT_CAPACITY: usize = 16;
/// Rows moved by PageUp and PageDown.
pub const PAGE_ROWS: usize = 10;
/// Ranking boost of the most recent verb; each older one gets one point less.
const RECENT_BOOST: i32 = 24;

/// One row of the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub name: &'static str,
    pub usage: &'static str,
    pub summary: &'static str,
    /// Canonical text of the chord bound to this verb.
    pub hotkey: Option<String>,
    pub recent: bool,
    /// Arguments the verb cannot run without.
    pub required_args: usize,
    /// Char indices of `name` matched by the query, for highlighting. Empty
    /// when the query is empty or matched an alias.
    pub matched: Vec<usize>,
}

/// What the palette did with an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteOutcome {
    /// Not a palette input; the host should handle it.
    Ignored,
    /// Consumed by the palette.
    Handled,
    /// The palette closed; run this single script line.
    Run(String),
}

/// Argument entry for one chosen verb.
#[derive(Debug, Clone)]
struct Prompt {
    spec: &'static VerbSpec,
    args: String,
    /// A file browser selection belongs to this one editable prompt. Escape,
    /// close and a new argument entry must not bind an unrelated command.
    mesh: Option<crate::msh_study::MeshSelection>,
    /// Set when Enter was pressed with too few arguments.
    incomplete: bool,
}

/// Command palette state.
#[derive(Debug, Clone)]
pub struct CommandPaletteState {
    open: bool,
    query: String,
    selected: usize,
    prompt: Option<Prompt>,
    recent: MruList,
    /// Logical time of the last accepted verb.
    clock: u64,
    /// Verb name to chord text.
    hotkeys: BTreeMap<&'static str, String>,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            selected: 0,
            prompt: None,
            recent: MruList {
                capacity: RECENT_CAPACITY,
                entries: Vec::new(),
            },
            clock: 0,
            hotkeys: BTreeMap::new(),
        }
    }
}

impl CommandPaletteState {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The search text.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Index of the selected row in [`Self::results`].
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The verb whose arguments are being typed, with the text so far.
    pub fn argument_entry(&self) -> Option<(&'static str, &str)> {
        self.prompt
            .as_ref()
            .map(|prompt| (prompt.spec.name, prompt.args.as_str()))
    }

    pub(crate) fn bind_mesh(
        &mut self,
        mesh: crate::msh_study::MeshSelection,
    ) -> Result<(), String> {
        let prompt = self
            .prompt
            .as_mut()
            .filter(|p| p.spec.name == crate::app::script_dispatch::MSH_STUDY_VERB)
            .ok_or("No MSH study prompt is open")?;
        prompt.mesh = Some(mesh);
        Ok(())
    }

    pub(crate) fn selected_mesh(&self) -> Option<&crate::msh_study::MeshSelection> {
        self.prompt.as_ref()?.mesh.as_ref()
    }

    /// Recently run verbs, newest first.
    pub fn recent(&self) -> impl Iterator<Item = &str> {
        self.recent.iter().map(|entry| entry.key.as_str())
    }

    /// Takes the hotkey hints from a chord-to-action table such as the
    /// workspace keymap. Actions that are not verbs and chords that do not
    /// parse are left out. A verb with several chords shows the first one.
    pub fn set_hotkeys(&mut self, bindings: &BTreeMap<String, String>) {
        let mut chords: Vec<(Chord, &'static str)> = bindings
            .iter()
            .filter_map(|(chord, action)| {
                Some((Chord::parse(chord).ok()?, verb_registry::find(action)?.name))
            })
            .collect();
        chords.sort();
        self.hotkeys.clear();
        for (chord, name) in chords {
            self.hotkeys
                .entry(name)
                .or_insert_with(|| chord.to_string());
        }
    }

    /// Opens with an empty search, or closes.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open = true;
        }
    }

    /// Closes and forgets the search. Recent verbs are kept.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
        self.prompt = None;
    }

    /// Appends typed or pasted text to the argument entry or the search.
    /// Control characters are dropped, so the result stays one script line.
    pub fn type_text(&mut self, text: &str) -> PaletteOutcome {
        if !self.open {
            return PaletteOutcome::Ignored;
        }
        let typed = text.chars().filter(|c| !c.is_control());
        match &mut self.prompt {
            Some(prompt) => {
                prompt.args.extend(typed);
                prompt.incomplete = false;
            }
            None => {
                self.query.extend(typed);
                self.selected = 0;
            }
        }
        PaletteOutcome::Handled
    }

    /// Handles a key chord. While open, the palette consumes every chord.
    ///
    /// Printable characters arrive through [`Self::type_text`].
    pub fn handle_chord(&mut self, chord: &Chord) -> PaletteOutcome {
        if Chord::parse(TOGGLE_CHORD).is_ok_and(|toggle| toggle == *chord) {
            self.toggle();
            return PaletteOutcome::Handled;
        }
        if !self.open {
            return PaletteOutcome::Ignored;
        }
        let mods = chord.mods;
        let plain = mods.is_empty();
        let ctrl = mods.ctrl && !mods.alt && !mods.shift && !mods.meta;
        match chord.key.as_str() {
            "ESC" | "ESCAPE" if plain => self.escape(),
            "ENTER" | "RETURN" if plain => return self.accept(),
            "BACKSPACE" | "BS" if plain => self.backspace(),
            "BACKSPACE" | "BS" | "U" if ctrl => self.clear(),
            "UP" | "ARROWUP" if plain => self.select_previous(),
            "DOWN" | "ARROWDOWN" if plain => self.select_next(),
            "PAGEUP" | "PGUP" if plain => self.page_up(),
            "PAGEDOWN" | "PGDN" if plain => self.page_down(),
            "TAB" if plain => self.edit_arguments(),
            _ => {}
        }
        PaletteOutcome::Handled
    }

    /// Verbs matching the search, best first.
    ///
    /// An empty search lists recent verbs newest first, then the rest by name.
    /// Otherwise rows are ordered by fuzzy score plus recency boost, then name.
    pub fn results(&self) -> Vec<PaletteItem> {
        // Names are lowercase with underscores.
        let needle = self.query.trim().to_lowercase().replace(' ', "_");
        let recency: BTreeMap<&str, usize> = self
            .recent()
            .enumerate()
            .map(|(age, name)| (name, age))
            .collect();

        let mut rows: Vec<(i32, usize, &VerbSpec, Vec<usize>)> = VERBS
            .iter()
            .filter_map(|spec| {
                let (score, matched) = best_match(&needle, spec)?;
                let age = recency.get(spec.name).copied();
                if needle.is_empty() {
                    return Some((0, age.unwrap_or(usize::MAX), spec, matched));
                }
                let boost = age.map_or(0, |age| RECENT_BOOST - age as i32);
                Some((score + boost, 0, spec, matched))
            })
            .collect();
        rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(a.1.cmp(&b.1))
                .then(a.2.name.cmp(b.2.name))
        });

        rows.into_iter()
            .map(|(_, _, spec, matched)| PaletteItem {
                name: spec.name,
                usage: spec.usage,
                summary: spec.summary,
                hotkey: self.hotkeys.get(spec.name).cloned(),
                recent: recency.contains_key(spec.name),
                required_args: required_args(spec.usage),
                matched,
            })
            .collect()
    }

    /// Usage line for the argument entry, or for the selected row.
    pub fn usage_hint(&self) -> Option<String> {
        if let Some(prompt) = &self.prompt {
            let lead = if prompt.incomplete {
                "Missing arguments. Usage"
            } else {
                "Usage"
            };
            return Some(format!(
                "{lead}: {} ({})",
                prompt.spec.usage, prompt.spec.summary
            ));
        }
        if !self.open {
            return None;
        }
        self.results()
            .get(self.selected)
            .map(|item| format!("Usage: {} ({})", item.usage, item.summary))
    }

    /// The keys that work in the current state.
    pub fn key_hint(&self) -> String {
        if self.prompt.is_some() {
            "Enter run | Ctrl+U clear | Esc back".to_string()
        } else {
            format!(
                "Up/Down select | Enter run | Tab arguments | Esc close | {TOGGLE_CHORD} toggle"
            )
        }
    }

    fn escape(&mut self) {
        if self.prompt.take().is_none() {
            self.close();
        }
    }

    fn backspace(&mut self) {
        match &mut self.prompt {
            Some(prompt) => {
                prompt.args.pop();
                prompt.incomplete = false;
            }
            None => {
                self.query.pop();
                self.selected = 0;
            }
        }
    }

    fn clear(&mut self) {
        match &mut self.prompt {
            Some(prompt) => {
                prompt.args.clear();
                prompt.incomplete = false;
            }
            None => {
                self.query.clear();
                self.selected = 0;
            }
        }
    }

    /// Row count, or zero during argument entry where rows cannot be selected.
    fn rows(&self) -> usize {
        if self.prompt.is_some() {
            0
        } else {
            self.results().len()
        }
    }

    fn select_previous(&mut self) {
        let rows = self.rows();
        if rows > 0 {
            self.selected = (self.selected + rows - 1) % rows;
        }
    }

    fn select_next(&mut self) {
        let rows = self.rows();
        if rows > 0 {
            self.selected = (self.selected + 1) % rows;
        }
    }

    fn page_up(&mut self) {
        if self.prompt.is_none() {
            self.selected = self.selected.saturating_sub(PAGE_ROWS);
        }
    }

    fn page_down(&mut self) {
        let rows = self.rows();
        if rows > 0 {
            self.selected = (self.selected + PAGE_ROWS).min(rows - 1);
        }
    }

    fn selected_spec(&self) -> Option<&'static VerbSpec> {
        let item = self.results().into_iter().nth(self.selected)?;
        verb_registry::find(item.name)
    }

    /// Starts argument entry for the selected verb if it takes any.
    fn edit_arguments(&mut self) {
        if self.prompt.is_some() {
            return;
        }
        if let Some(spec) = self.selected_spec()
            && spec.usage.contains([' ', '<', '['])
        {
            self.prompt = Some(Prompt {
                spec,
                args: String::new(),
                mesh: None,
                incomplete: false,
            });
        }
    }

    /// Enter: run the verb, or ask for the arguments it still needs.
    fn accept(&mut self) -> PaletteOutcome {
        let Some(prompt) = &mut self.prompt else {
            return match self.selected_spec() {
                Some(spec) if required_args(spec.usage) > 0 => {
                    self.edit_arguments();
                    PaletteOutcome::Handled
                }
                Some(spec) => self.run(spec, ""),
                None => PaletteOutcome::Handled,
            };
        };
        let spec = prompt.spec;
        if prompt.args.split_whitespace().count() < required_args(spec.usage) {
            prompt.incomplete = true;
            return PaletteOutcome::Handled;
        }
        let args = prompt.args.trim().to_string();
        self.run(spec, &args)
    }

    fn run(&mut self, spec: &'static VerbSpec, args: &str) -> PaletteOutcome {
        self.clock += 1;
        // Registry names are short and free of control characters, so the
        // list accepts every one of them.
        let recorded = self.recent.touch(spec.name, spec.summary, self.clock);
        debug_assert!(recorded.is_ok(), "{recorded:?}");
        self.close();
        PaletteOutcome::Run(if args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {args}", spec.name)
        })
    }
}

/// Best fuzzy score over the verb's name and aliases, with the positions
/// matched in the name.
fn best_match(needle: &str, spec: &VerbSpec) -> Option<(i32, Vec<usize>)> {
    let name = fuzzy::score(needle, spec.name).map(|m| (m.score, m.positions));
    spec.aliases
        .iter()
        .filter_map(|alias| fuzzy::score(needle, alias))
        .map(|m| (m.score, Vec::new()))
        .fold(name, |best, alias| match best {
            Some(best) if best.0 >= alias.0 => Some(best),
            _ => Some(alias),
        })
}

/// Counts the `<...>` placeholders of a usage line that are not inside `[...]`.
fn required_args(usage: &str) -> usize {
    let mut optional = 0usize;
    let mut required = 0;
    for c in usage.chars() {
        match c {
            '[' => optional += 1,
            ']' => optional = optional.saturating_sub(1),
            '<' if optional == 0 => required += 1,
            _ => {}
        }
    }
    required
}
