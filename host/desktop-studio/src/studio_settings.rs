//! Per-user studio settings: the active theme, the custom theme file and the
//! shortcut rebinds.
//!
//! Persistence is off unless a caller asks for it, so tests, scripts and agents
//! never touch the user's file. The interactive binary opts in for its main
//! thread with [`enable_user_settings_on_this_thread`]; other callers name a
//! file with [`DesktopStudioApp::enable_user_settings`].
//!
//! A settings file that cannot be read or parsed is left as it is. The studio
//! starts from the defaults, says why, and saves nothing over it.
//!
//! The format is one `key=value` per line. Only the shortcuts that differ from
//! the defaults are stored, so new default shortcuts still reach the user.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use editor_shell::hotkey::Chord;

use crate::DesktopStudioApp;
use crate::studio_shell::{Keymap, StudioTheme};

/// Names the settings file to use instead of the per-user one. Empty turns
/// persistence off.
pub const SETTINGS_PATH_ENV: &str = "BROADSWORD_STUDIO_SETTINGS";

const SCHEMA: &str = "schema=1";
const THEMES: [(StudioTheme, &str); 3] = [
    (StudioTheme::DarkForge, "dark_forge"),
    (StudioTheme::DaylightCad, "daylight_cad"),
    (StudioTheme::HighContrast, "high_contrast"),
];

thread_local! {
    static OPTED_IN: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Makes every studio app on this thread load and save `path`, including the
/// fresh one that New or Open creates.
pub fn enable_user_settings_on_this_thread(path: impl Into<PathBuf>) {
    let path = path.into();
    OPTED_IN.with(|slot| *slot.borrow_mut() = Some(path));
}

fn opted_in() -> Option<PathBuf> {
    OPTED_IN.with(|slot| slot.borrow().clone())
}

/// Where the user's settings belong, from the environment `var` reads.
pub fn default_user_settings_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(path) = var(SETTINGS_PATH_ENV) {
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    let absolute = |key: &str| var(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let config = if cfg!(windows) {
        absolute("APPDATA")?
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?
    };
    Some(config.join("broadsword").join("studio.settings"))
}

/// What the settings file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UserSettings {
    theme: StudioTheme,
    custom_theme: Option<PathBuf>,
    keymap: Keymap,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            theme: StudioTheme::DarkForge,
            custom_theme: None,
            keymap: Keymap::default(),
        }
    }
}

impl UserSettings {
    fn render(&self) -> Result<String, String> {
        let theme = THEMES
            .iter()
            .find(|(theme, _)| *theme == self.theme)
            .map_or("dark_forge", |(_, name)| name);
        let mut text = format!("{SCHEMA}\ntheme={theme}\n");
        if let Some(path) = &self.custom_theme {
            let path = path
                .to_str()
                .filter(|p| !p.contains(['\n', '\r']))
                .ok_or("the custom theme path cannot be written as one line of text")?;
            text.push_str(&format!("custom_theme={path}\n"));
        }
        let defaults = Keymap::default();
        for chord in defaults.bindings.keys() {
            if matches!(self.keymap.resolve(chord), Ok(None)) {
                text.push_str(&format!("unbind={chord}\n"));
            }
        }
        for (chord, action) in &self.keymap.bindings {
            if !matches!(defaults.resolve(chord), Ok(Some(found)) if found == action) {
                text.push_str(&format!("bind={chord}\t{action}\n"));
            }
        }
        Ok(text)
    }

    fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().enumerate();
        if lines.next().map(|(_, line)| line) != Some(SCHEMA) {
            return Err(format!("the first line is not '{SCHEMA}'"));
        }
        let mut settings = Self::default();
        let mut binds = Vec::new();
        let mut bound = BTreeSet::new();
        for (index, line) in lines {
            if line.is_empty() {
                continue;
            }
            let bad = |why: &str| format!("line {}: {why}", index + 1);
            let (key, value) = line.split_once('=').ok_or_else(|| bad("no '='"))?;
            match key {
                "theme" => {
                    settings.theme = THEMES
                        .iter()
                        .find(|(_, name)| *name == value)
                        .map(|(theme, _)| *theme)
                        .ok_or_else(|| bad("unknown theme"))?;
                }
                "custom_theme" if !value.is_empty() => {
                    settings.custom_theme = Some(PathBuf::from(value));
                }
                "unbind" => {
                    settings
                        .keymap
                        .unbind(value)
                        .map_err(|e| bad(&e.to_string()))?;
                }
                "bind" => {
                    let (chord, action) = value.split_once('\t').ok_or_else(|| bad("no action"))?;
                    let parsed = Chord::parse(chord).map_err(|e| bad(&e.to_string()))?;
                    if !bound.insert(parsed) {
                        return Err(bad("this shortcut is bound twice"));
                    }
                    binds.push((index, chord, action));
                }
                _ => return Err(bad("unknown setting")),
            }
        }
        for (index, chord, action) in binds {
            settings
                .keymap
                .bind_overwrite(chord, action)
                .map_err(|e| format!("line {}: {e}", index + 1))?;
        }
        Ok(settings)
    }

    /// `Ok(None)` when there is no file yet.
    fn read(path: &Path) -> Result<Option<Self>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// Replaces `path` in one step, so a crash cannot leave half a file.
fn write_atomically(path: &Path, text: &str) -> io::Result<()> {
    // A symlinked settings file keeps pointing where the user put it.
    let target = foundation::path::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut temp = target.clone().into_os_string();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    let written = std::fs::File::create(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, &target));
    if written.is_err() {
        // The write error is the one to report.
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// The app's side of persistence.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Set once a file has been chosen, so the thread's opt-in is not reapplied.
    attached: bool,
    /// Set only after the file has been applied, so defaults never replace it.
    path: Option<PathBuf>,
    /// What the file held, or would hold, at the last load or save.
    saved: Option<UserSettings>,
    notice: Option<String>,
    queued: Cell<bool>,
}

impl DesktopStudioApp {
    /// Loads `path` into this app and saves later theme and shortcut changes to
    /// it. Returns the message shown to the user if something could not be
    /// loaded.
    pub fn enable_user_settings(&mut self, path: impl Into<PathBuf>) -> Option<String> {
        let path = path.into();
        self.studio_settings.attached = true;
        self.studio_settings.path = None;
        self.studio_settings.notice = None;
        let notice = match UserSettings::read(&path) {
            Ok(None) => None,
            Ok(Some(settings)) => self.apply_user_settings(settings),
            Err(why) => {
                // Falling back cannot fail: the defaults name no theme file.
                let _ = self.apply_user_settings(UserSettings::default());
                Some(format!(
                    "Settings file {} is damaged ({why}). Using defaults; the file was not changed.",
                    path.display()
                ))
            }
        };
        self.studio_settings.saved = Some(self.user_settings_snapshot());
        self.studio_settings.path = Some(path);
        if let Some(message) = &notice {
            self.studio_settings.notice = notice.clone();
            self.report_user_settings(message.clone());
        }
        notice
    }

    /// The settings file this app loads and saves, if persistence is on.
    pub fn user_settings_path(&self) -> Option<&Path> {
        self.studio_settings.path.as_deref()
    }

    /// Why the settings could not be loaded in full, if they could not.
    pub fn user_settings_notice(&self) -> Option<&str> {
        self.studio_settings.notice.as_deref()
    }

    fn report_user_settings(&mut self, message: String) {
        eprintln!("broadsword_studio: {message}");
        self.mode_status = message.clone();
        // Opening a studio clears the status line. Show it again next frame.
        self.live_runs
            .completions()
            .push(move |app| app.mode_status = message);
    }

    fn apply_user_settings(&mut self, settings: UserSettings) -> Option<String> {
        self.set_theme(settings.theme);
        self.adopt_keymap(settings.keymap);
        let path = settings.custom_theme?;
        let why = self.load_theme_file(&path).err()?;
        // Keep the choice: the file may be back next time.
        self.shell_appearance.keep_custom_theme_path(path);
        Some(format!("{why}. Using the built-in theme."))
    }

    fn user_settings_snapshot(&self) -> UserSettings {
        UserSettings {
            theme: self.workspace.theme,
            custom_theme: self
                .shell_appearance
                .custom_theme_path()
                .map(Path::to_owned),
            keymap: Keymap {
                bindings: self.active_bindings().clone(),
            },
        }
    }

    /// Loads the file this thread opted into, if this app has not yet.
    pub(crate) fn attach_pending_user_settings(&mut self) {
        if !self.studio_settings.attached
            && let Some(path) = opted_in()
        {
            self.enable_user_settings(path);
        }
    }

    /// Like [`Self::attach_pending_user_settings`] for callers that only read:
    /// the next frame does the loading.
    pub(crate) fn queue_user_settings_attach(&self) {
        let state = &self.studio_settings;
        if !state.attached && !state.queued.get() && opted_in().is_some() {
            state.queued.set(true);
            self.live_runs
                .completions()
                .push(Self::attach_pending_user_settings);
        }
    }

    /// Saves the theme and shortcuts if they changed since the last save.
    pub(crate) fn persist_user_settings(&mut self) {
        let Some(path) = self.studio_settings.path.clone() else {
            return;
        };
        let current = self.user_settings_snapshot();
        if self.studio_settings.saved.as_ref() == Some(&current) {
            return;
        }
        // Look again: the file may have been damaged since it was loaded.
        let result = UserSettings::read(&path)
            .map_err(|why| format!("the file is damaged ({why}) and was not changed"))
            .and_then(|_| current.render())
            .and_then(|text| write_atomically(&path, &text).map_err(|e| e.to_string()));
        self.studio_settings.saved = Some(current);
        if let Err(why) = result {
            self.report_user_settings(format!("Settings not saved to {}: {why}", path.display()));
        }
    }
}
