//! Values that scripts keep between sessions: one text file per slot in the user's data folder.
//!
//! ```text
//! BSSAVE 1
//! "best_time" 41.5
//! "wins" 1
//! sha256 0f3c...
//! ```
//!
//! After the values come the levels that say `remember`, see [`super::memory`]. A file with such a
//! level begins with `BSSAVE 2`, others stay readable for engines that do not know about it.
//!
//! The hash covers everything above it. A file that does not match is refused, not repaired: the
//! player decides what happens to it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use foundation::json::{JsonValue, parse_json};
use foundation::sha256::{sha256, sha256_hex};
use game_script::ScriptValue;

use super::crew::{Crew, Task};
use super::memory::{Memory, Reader};

const HEADER: &str = "BSSAVE 1";
/// With levels.
const HEADER_LEVELS: &str = "BSSAVE 2";
const HEADER_NAME: &str = "BSSAVE ";
/// Longest file a game may write or read.
const MAX_FILE: usize = 64 * 1024 * 1024;
/// The part of it that values may have.
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_KEYS: usize = 10_000;

/// The folder a game may write to, from the environment `var` reads.
pub fn user_folder(var: impl Fn(&str) -> Option<OsString>, game: &str) -> Result<PathBuf, String> {
    let absolute = |key: &str| var(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let data = if cfg!(windows) {
        absolute("APPDATA")
    } else if cfg!(target_os = "macos") {
        absolute("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        absolute("XDG_DATA_HOME").or_else(|| Some(absolute("HOME")?.join(".local/share")))
    };
    let data = data.ok_or("the system does not say where this user's data belongs")?;
    Ok(data
        .join("broadsword-games")
        .join(file_name(game, "game name")?))
}

/// Checks a name that becomes a file or folder.
pub fn file_name<'a>(name: &'a str, what: &str) -> Result<&'a str, String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let reserved = |name: &str| {
        let name = name.to_ascii_lowercase();
        let numbered = |device: &str| {
            let number = name.strip_prefix(device);
            number.is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        };
        matches!(name.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
    };
    if name.is_empty() || name.len() > 64 || !name.chars().all(plain) || reserved(name) {
        return Err(format!(
            "the {what} `{}` cannot be a file name: use up to 64 letters, digits, `_` and `-`",
            name.escape_debug()
        ));
    }
    Ok(name)
}

#[derive(Debug, Default)]
pub struct Saves {
    /// `None` keeps everything in memory only.
    path: Option<PathBuf>,
    values: Values,
    /// Size of the values in the file.
    bytes: usize,
    /// Levels as they were last seen.
    levels: Levels,
    changed: bool,
    /// The file is being written.
    writing: Option<Task<Result<(), String>>>,
    /// What is in the file, to write only what is new.
    written: Arc<Mutex<Option<[u8; 32]>>>,
}

type Values = BTreeMap<String, ScriptValue>;
type Levels = BTreeMap<String, Arc<Memory>>;

impl Saves {
    /// Forgets everything at the end. For tests and trial runs.
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Opens a slot. A slot without a file is an empty one.
    pub fn open(folder: &Path, slot: &str) -> Result<Self, String> {
        let slot = file_name(slot, "save slot")?;
        let path = folder.join("saves").join(format!("{slot}.bssave"));
        let mut data = Vec::new();
        match fs::File::open(&path) {
            Ok(file) => {
                let mut file = file.take(MAX_FILE as u64 + 1);
                file.read_to_end(&mut data).map_err(|e| shown(&path, &e))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path: Some(path),
                    ..Self::default()
                });
            }
            Err(error) => return Err(shown(&path, &error)),
        }
        let (values, levels) = parse(&data).map_err(|reason| {
            format!(
                "the saved game {} {reason}. Nothing was changed. Move the file away to start over.",
                path.display()
            )
        })?;
        Ok(Self {
            bytes: values
                .iter()
                .filter_map(|(k, v)| line(k, v).ok())
                .map(|l| l.len())
                .sum(),
            path: Some(path),
            values,
            levels,
            ..Self::default()
        })
    }

    pub fn get(&self, key: &str) -> Option<&ScriptValue> {
        self.values.get(key)
    }

    /// Changes a value in memory. [`Self::write`] brings it to the disk.
    pub fn set(&mut self, key: &str, value: Option<ScriptValue>) -> Result<(), String> {
        let new = value.as_ref().map(|value| line(key, value)).transpose()?;
        let new = new.map_or(0, |line| line.len());
        let old = self.values.get(key).map(|old| line(key, old)).transpose()?;
        let bytes = self.bytes - old.map_or(0, |line| line.len()) + new;
        // Room for the first and last line.
        if bytes > MAX_BYTES - 200 {
            return Err(format!("a saved game may have {MAX_BYTES} bytes"));
        }
        if new > 0 && self.values.len() >= MAX_KEYS && !self.values.contains_key(key) {
            return Err(format!("a saved game may have {MAX_KEYS} keys"));
        }
        self.bytes = bytes;
        match value {
            Some(value) => {
                self.changed |= self.values.insert(key.to_owned(), value.clone()) != Some(value)
            }
            None => self.changed |= self.values.remove(key).is_some(),
        }
        Ok(())
    }

    pub fn changed(&self) -> bool {
        self.changed
    }

    /// What a level is like that was left.
    pub fn level(&self, name: &str) -> Option<&Arc<Memory>> {
        self.levels.get(name)
    }

    /// Keeps what a level is like, or forgets it. [`Self::write`] brings it to the disk.
    pub fn keep_level(&mut self, name: &str, memory: Option<Memory>) {
        match memory {
            Some(memory) => {
                self.levels.insert(name.to_owned(), Arc::new(memory));
                self.changed = true;
            }
            None => self.changed |= self.levels.remove(name).is_some(),
        }
    }

    /// Writes the slot if something changed: to a second file first, which then takes the place of
    /// the old one, so that a crash leaves either the old or the new state.
    pub fn write(&mut self) -> Result<(), String> {
        if let Some(task) = self.writing.take()
            && let Err(error) = task.wait().and_then(|result| result)
        {
            self.changed = true;
            // Unless it works now.
            return self.write_now().map_err(|_| error);
        }
        self.write_now()
    }

    fn write_now(&mut self) -> Result<(), String> {
        if let Some(work) = self.work() {
            work()?;
            self.changed = false;
        }
        Ok(())
    }

    /// Like [`Self::write`], but on another thread. [`Self::outcome`] says how it went.
    pub fn write_beside(&mut self, crew: &Crew) {
        if self.writing.is_none()
            && let Some(work) = self.work()
        {
            self.changed = false;
            self.writing = Some(crew.run(work));
        }
    }

    /// What went wrong on the other thread, once. What it should have written is still to do.
    pub fn outcome(&mut self) -> Result<(), String> {
        let Some(result) = self.writing.as_ref().and_then(Task::poll) else {
            return Ok(());
        };
        self.writing = None;
        let result = result.and_then(|result| result);
        self.changed |= result.is_err();
        result
    }

    /// Everything it takes to write the slot, if something changed.
    fn work(&self) -> Option<impl FnOnce() -> Result<(), String> + Send + 'static> {
        let path = self.path.clone().filter(|_| self.changed)?;
        let (values, levels) = (self.values.clone(), self.levels.clone());
        let written = self.written.clone();
        Some(move || {
            let mut written = written.lock().unwrap_or_else(PoisonError::into_inner);
            let text = text(&values, &levels)?;
            let hash = sha256(text.as_bytes());
            if *written != Some(hash) {
                *written = None;
                write(&path, &text)?;
                *written = Some(hash);
            }
            Ok(())
        })
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    let folder = path.parent().ok_or("the saved game has no folder")?;
    fs::create_dir_all(folder).map_err(|e| shown(folder, &e))?;
    let staged = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = fs::File::create(&staged)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&staged, path));
    written.map_err(|error| {
        // The first error is the one to report; the staged file may not exist at all.
        let _ = fs::remove_file(&staged);
        shown(path, &error)
    })
}

fn text(values: &Values, levels: &Levels) -> Result<String, String> {
    let header = if levels.is_empty() {
        HEADER
    } else {
        HEADER_LEVELS
    };
    let mut text = format!("{header}\n");
    for (key, value) in values {
        text += &line(key, value)?;
    }
    for (name, memory) in levels {
        memory.write(name, &mut text)?;
    }
    // Room for the last line.
    if text.len() > MAX_FILE - 100 {
        return Err(format!("a saved game may have {MAX_FILE} bytes"));
    }
    let hash = sha256_hex(text.as_bytes());
    Ok(text + "sha256 " + &hash + "\n")
}

fn shown(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// Both parts are JSON, which has no line breaks of its own.
pub fn line(key: &str, value: &ScriptValue) -> Result<String, String> {
    let key = ScriptValue::Text(key.to_owned()).to_json()?;
    Ok(format!("{key} {}\n", value.to_json()?))
}

fn parse(data: &[u8]) -> Result<(Values, Levels), String> {
    if data.len() > MAX_FILE {
        return Err(format!("is larger than {MAX_FILE} bytes"));
    }
    let text = std::str::from_utf8(data).map_err(|_| "is damaged: it is not text")?;
    let first = text.lines().next().unwrap_or_default();
    if ![HEADER, HEADER_LEVELS].contains(&first) {
        return Err(match first.strip_prefix(HEADER_NAME) {
            Some(version) => format!("was written by another version of the engine ({version})"),
            None => "is damaged: its first line is wrong".to_owned(),
        });
    }
    let end = "is damaged: its end is missing";
    let (body, hash) = text
        .strip_suffix('\n')
        .and_then(|t| t.rsplit_once('\n'))
        .ok_or(end)?;
    let body = &text[..=body.len()];
    let hash = hash.strip_prefix("sha256 ").ok_or(end)?;
    if hash != sha256_hex(body.as_bytes()) {
        return Err("is damaged: its content does not match its hash".to_owned());
    }
    let (mut values, mut levels) = (Values::new(), Levels::new());
    let mut level: Option<(String, Reader)> = None;
    for (number, line) in body.lines().enumerate().skip(1) {
        let wrong = |reason: String| format!("is damaged in line {}: {reason}", number + 1);
        if let Some(rest) = line.strip_prefix("world ") {
            let (name, rest) = split_key(rest).map_err(wrong)?;
            let next = Reader::new(rest).map_err(wrong)?;
            if let Some((name, done)) = level.replace((name, next)) {
                levels.insert(name, Arc::new(done.end()));
            }
        } else if let Some((_, level)) = &mut level {
            level.read(line).map_err(wrong)?;
        } else {
            let (key, value) = read_line(line).map_err(wrong)?;
            if values.insert(key, value).is_some() {
                return Err(wrong("the key is there twice".into()));
            }
        }
    }
    if let Some((name, done)) = level {
        levels.insert(name, Arc::new(done.end()));
    }
    Ok((values, levels))
}

/// The other way round of [`line`].
pub fn read_line(line: &str) -> Result<(String, ScriptValue), String> {
    let (key, value) = split_key(line)?;
    Ok((key, ScriptValue::from_json(value)?))
}

/// The text in quotes that a line begins with, and what follows it.
fn split_key(line: &str) -> Result<(String, &str), String> {
    // The key ends at the first quote that is not escaped.
    let mut escaped = false;
    let end = line.char_indices().skip(1).find(|(_, c)| {
        let ends = *c == '"' && !escaped;
        escaped = *c == '\\' && !escaped;
        ends
    });
    let (end, _) = end.ok_or("the key has no end")?;
    match parse_json(&line[..=end]).map_err(|e| e.to_string())? {
        JsonValue::String(key) => Ok((key, line[end + 1..].trim_start())),
        _ => Err("the key is not text".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("forge-saves-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn number(value: f64) -> Option<ScriptValue> {
        Some(ScriptValue::Number(value))
    }

    #[test]
    fn values_come_back_and_slots_are_separate() {
        let folder = Folder::new("back");
        let mut saves = Saves::open(&folder.0, "one").unwrap();
        saves.write().unwrap();
        assert!(
            !folder.0.exists(),
            "nothing was saved, so nothing is written"
        );
        saves.set("a \"b\" \\", number(1.5)).unwrap();
        saves
            .set(
                "list",
                Some(ScriptValue::List(vec![ScriptValue::Text("x\ny".into())])),
            )
            .unwrap();
        saves.set("gone", number(1.0)).unwrap();
        saves.set("gone", None).unwrap();
        saves.write().unwrap();
        assert!(!saves.changed());

        let again = Saves::open(&folder.0, "one").unwrap();
        assert_eq!(again.values, saves.values);
        assert_eq!(again.bytes, saves.bytes);
        assert_eq!(Saves::open(&folder.0, "two").unwrap().values.len(), 0);
        let files = fs::read_dir(folder.0.join("saves")).unwrap().count();
        assert_eq!(files, 1, "the staged file is gone");
    }

    #[test]
    fn a_damaged_file_is_refused_and_left_alone() {
        let folder = Folder::new("damaged");
        let mut saves = Saves::open(&folder.0, "one").unwrap();
        saves.set("coins", number(12.0)).unwrap();
        saves.write().unwrap();
        let path = saves.path.clone().unwrap();
        let good = fs::read_to_string(&path).unwrap();
        for (text, part) in [
            (good.replace("12", "99"), "does not match its hash"),
            (good[..good.len() - 10].to_owned(), "its end is missing"),
            (good.replace("BSSAVE 1", "BSSAVE 3"), "another version"),
            (String::new(), "first line"),
        ] {
            fs::write(&path, &text).unwrap();
            let error = Saves::open(&folder.0, "one").unwrap_err();
            assert!(error.contains(part), "{error}");
            assert!(error.contains("one.bssave"), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn sizes_and_names_have_limits() {
        let mut saves = Saves::in_memory();
        let text = |n| Some(ScriptValue::Text("x".repeat(n)));
        assert!(
            saves
                .set("big", text(MAX_BYTES))
                .unwrap_err()
                .contains("bytes")
        );
        saves.set("big", text(MAX_BYTES / 2)).unwrap();
        assert!(saves.set("more", text(MAX_BYTES / 2)).is_err());
        saves.set("big", None).unwrap();
        saves.set("more", text(MAX_BYTES / 2)).unwrap();

        for name in ["", "../a", "a/b", "nul", "COM1", "ä"] {
            assert!(Saves::open(Path::new("/nowhere"), name).is_err(), "{name}");
        }
        let home = if cfg!(windows) { "C:\\home" } else { "/home/x" };
        let at = user_folder(|_| Some(home.into()), "key_and_door").unwrap();
        assert!(at.starts_with(home) && at.ends_with("broadsword-games/key_and_door"));
        assert!(user_folder(|_| None, "a").is_err());
    }
}
