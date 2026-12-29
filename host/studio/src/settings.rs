//! What Studio remembers between runs.
//!
//! A file that cannot be read is left as it is: Studio says so, starts with the
//! usual settings, and saves nothing over it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use foundation::json::{JsonValue, parse_json, to_json_pretty};

/// Names another settings file. Empty means that nothing is remembered.
pub const PATH_VARIABLE: &str = "FORGE_STUDIO_SETTINGS";

/// Levels on the start page.
const MOST_RECENT: usize = 12;

const VERSION: i64 = 1;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Levels, the last one opened first.
    pub recent: Vec<PathBuf>,
    /// How the panels of the level editor were arranged.
    pub arrangement: Option<String>,
    /// Where scripts stop, by the folder of the project.
    pub breakpoints: BTreeMap<String, String>,
    /// Size of the window in points.
    pub window: Option<[u32; 2]>,
    /// Agents and scripts do not work on the level of an open window.
    pub alone: bool,
}

impl Settings {
    pub fn opened(&mut self, level: &Path) {
        self.forget(level);
        self.recent.insert(0, level.to_owned());
        self.recent.truncate(MOST_RECENT);
    }

    pub fn forget(&mut self, level: &Path) {
        self.recent.retain(|known| known != level);
    }

    /// Keeps the breakpoints of a project, as long as one of its levels is on the start page.
    pub fn set_breakpoints(&mut self, project: &Path, breakpoints: Option<String>) {
        let recent = &self.recent;
        (self.breakpoints)
            .retain(|project, _| recent.iter().any(|level| level.starts_with(project)));
        // As with levels, a path that is not text is not remembered.
        if let Some(project) = project.to_str() {
            match breakpoints {
                Some(breakpoints) => _ = self.breakpoints.insert(project.to_owned(), breakpoints),
                None => _ = self.breakpoints.remove(project),
            }
        }
    }

    fn to_json(&self) -> JsonValue {
        let text = |text: &str| JsonValue::String(text.to_owned());
        // A path that is not text cannot be written, and is not remembered.
        let recent = self.recent.iter().filter_map(|path| path.to_str());
        let mut fields = vec![
            ("version".to_owned(), JsonValue::Int(VERSION)),
            (
                "recent".to_owned(),
                JsonValue::Array(recent.map(text).collect()),
            ),
        ];
        if let Some(arrangement) = &self.arrangement {
            fields.push(("arrangement".to_owned(), text(arrangement)));
        }
        if !self.breakpoints.is_empty() {
            let all = self.breakpoints.iter();
            let all = all.map(|(project, list)| (project.clone(), text(list)));
            fields.push(("breakpoints".to_owned(), JsonValue::Object(all.collect())));
        }
        if let Some(size) = self.window {
            let size = size.map(|side| JsonValue::Int(side.into()));
            fields.push(("window".to_owned(), JsonValue::Array(size.to_vec())));
        }
        if self.alone {
            fields.push(("alone".to_owned(), JsonValue::Bool(true)));
        }
        JsonValue::Object(fields.into_iter().collect())
    }

    fn from_json(json: &JsonValue) -> Result<Self, String> {
        let version = json.get("version").and_then(JsonValue::as_i64);
        if version != Some(VERSION) {
            return Err("it is from another version of Studio".into());
        }
        let list = |name: &str| json.get(name).and_then(JsonValue::as_array);
        let recent = list("recent").ok_or("“recent” is no list")?;
        let recent = recent
            .iter()
            .map(|path| path.as_str().map(PathBuf::from))
            .collect::<Option<Vec<_>>>()
            .ok_or("“recent” has something in it that is no path")?;
        let arrangement = json.get("arrangement").and_then(JsonValue::as_str);
        let window = list("window").and_then(|size| {
            let side = |at: usize| size.get(at)?.as_u32().filter(|side| *side > 0);
            Some([side(0)?, side(1)?])
        });
        let breakpoints = json.get("breakpoints").and_then(JsonValue::as_object);
        let breakpoints = breakpoints
            .into_iter()
            .flatten()
            .filter_map(|(project, list)| Some((project.clone(), list.as_str()?.to_owned())));
        Ok(Self {
            recent,
            breakpoints: breakpoints.collect(),
            arrangement: arrangement.map(str::to_owned),
            window,
            alone: json.get("alone") == Some(&JsonValue::Bool(true)),
        })
    }
}

/// The file with the settings. Dropping it waits for what [`Self::keep`] began.
#[derive(Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
    desk: Arc<Mutex<Desk>>,
    writer: Option<JoinHandle<()>>,
}

/// What the interface and the thread that writes tell each other.
#[derive(Debug, Default)]
struct Desk {
    /// The newest settings, until the thread takes them.
    next: Option<String>,
    /// The thread takes what is put into `next`.
    works: bool,
    problem: Option<String>,
}

fn at_desk<T>(desk: &Mutex<Desk>, work: impl FnOnce(&mut Desk) -> T) -> T {
    work(&mut desk.lock().unwrap_or_else(PoisonError::into_inner))
}

impl Store {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::with(Some(path.into()))
    }

    fn with(path: Option<PathBuf>) -> Self {
        Self {
            path,
            desk: Arc::default(),
            writer: None,
        }
    }

    /// Remembers nothing.
    pub fn none() -> Self {
        Self::default()
    }

    /// The file of the person, found with the environment that `variable` reads.
    pub fn of_user(variable: impl Fn(&str) -> Option<OsString>) -> Self {
        if let Some(path) = variable(PATH_VARIABLE) {
            return Self::with((!path.is_empty()).then(|| path.into()));
        }
        let folder = |name: &str| {
            let path = variable(name).map(PathBuf::from);
            path.filter(|path| path.is_absolute())
        };
        let config = if cfg!(windows) {
            folder("APPDATA")
        } else {
            folder("XDG_CONFIG_HOME").or_else(|| Some(folder("HOME")?.join(".config")))
        };
        Self::with(config.map(|folder| folder.join("broadsword").join("forge-studio.json")))
    }

    /// The settings, or the usual ones if there are none yet. After an error
    /// nothing is saved any more, to keep the file.
    pub fn load(&mut self) -> Result<Settings, String> {
        let Some(path) = self.path.clone() else {
            return Ok(Settings::default());
        };
        let read = match std::fs::read_to_string(&path) {
            Ok(text) => parse_json(&text)
                .map_err(|error| error.to_string())
                .and_then(|json| Settings::from_json(&json)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(error) => Err(error.to_string()),
        };
        read.map_err(|error| {
            let shown = path.display().to_string();
            self.path = None;
            format!("The settings in {shown} cannot be used and stay as they are: {error}")
        })
    }

    /// Writes the settings and waits until the disk has them.
    pub fn save(&mut self, settings: &Settings) -> Result<(), String> {
        // Older ones must not come after these.
        self.wait();
        match &self.path {
            Some(path) => write(path, &text_of(path, settings)?),
            None => Ok(()),
        }
    }

    /// Writes the settings on a thread, for a busy disk takes up to half a second. If that goes
    /// wrong, `wake` is called and [`Self::problem`] says why.
    pub fn keep(&mut self, settings: &Settings, wake: impl Fn() + Send + 'static) {
        let Some(path) = &self.path else {
            return;
        };
        let text = match text_of(path, settings) {
            Ok(text) => text,
            Err(problem) => return at_desk(&self.desk, |desk| desk.problem = Some(problem)),
        };
        let works = at_desk(&self.desk, |desk| {
            desk.next = Some(text);
            std::mem::replace(&mut desk.works, true)
        });
        if works {
            return;
        }
        let (desk, path) = (Arc::clone(&self.desk), path.clone());
        let begun = threads::spawn_beside("settings", move || {
            while let Some(text) = at_desk(&desk, |desk| {
                desk.works = desk.next.is_some();
                desk.next.take()
            }) {
                if let Err(problem) = write(&path, &text) {
                    at_desk(&desk, |desk| desk.problem = Some(problem));
                    wake();
                }
            }
        });
        match begun {
            Ok(writer) => self.writer = Some(writer),
            Err(_) => {
                at_desk(&self.desk, |desk| *desk = Desk::default());
                if let Err(problem) = self.save(settings) {
                    at_desk(&self.desk, |desk| desk.problem = Some(problem));
                }
            }
        }
    }

    /// Why the settings could not be kept, once.
    pub fn problem(&mut self) -> Option<String> {
        at_desk(&self.desk, |desk| desk.problem.take())
    }

    fn wait(&mut self) {
        if let Some(writer) = self.writer.take() {
            // It does not panic, and there is nothing to do if it did.
            let _ = writer.join();
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.wait();
    }
}

fn not_saved(path: &Path, error: impl std::fmt::Display) -> String {
    format!("The settings were not saved in {}: {error}", path.display())
}

fn text_of(path: &Path, settings: &Settings) -> Result<String, String> {
    to_json_pretty(&settings.to_json()).map_err(|error| not_saved(path, error))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    write_whole(path, text).map_err(|error| not_saved(path, error))
}

/// Replaces the file in one step, so a crash cannot leave half of one.
fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    // A link keeps pointing where the person put it.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut beside = path.clone().into_os_string();
    beside.push(format!(".{}.tmp", std::process::id()));
    let written = std::fs::File::create(&beside)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&beside, &path));
    if written.is_err() {
        // The first error is the one to report.
        let _ = std::fs::remove_file(&beside);
    }
    written
}
