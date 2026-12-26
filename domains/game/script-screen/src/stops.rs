//! The lines at which the scripts of a project stop, by the text that is in their files. That is what
//! a game runs. An editor with changes that are not saved moves them to where the lines are now.

use std::collections::BTreeMap;
use std::path::Path;

use foundation::json::{JsonValue, parse_json, to_json_compact};
pub use game_script::debug::Breakpoint;

#[derive(Default)]
pub struct Stops {
    files: BTreeMap<String, Vec<Breakpoint>>,
    revision: u64,
}

impl Stops {
    /// The breakpoints in a script, in the order of its lines.
    pub fn of(&self, path: &str) -> &[Breakpoint] {
        self.files.get(path).map_or(&[], Vec::as_slice)
    }

    pub fn set(&mut self, path: &str, mut list: Vec<Breakpoint>) {
        list.sort_by_key(|one| one.line);
        list.dedup_by_key(|one| one.line);
        if self.of(path) == list {
            return;
        }
        self.revision += 1;
        if list.is_empty() {
            self.files.remove(path);
        } else {
            self.files.insert(path.to_owned(), list);
        }
    }

    /// Changes one of them, or takes it away if `change` says `false`.
    pub(crate) fn change(
        &mut self,
        path: &str,
        line: u32,
        change: impl FnOnce(&mut Breakpoint) -> bool,
    ) {
        let mut list = self.of(path).to_vec();
        if let Some(at) = list.iter().position(|one| one.line == line) {
            if !change(&mut list[at]) {
                list.remove(at);
            }
            self.set(path, list);
        }
    }

    /// All of them as text, for [`Self::restore`]. It has the lines themselves, too, because the
    /// files may change until then.
    pub fn save(&self, root: &Path) -> String {
        let text = |text: &str| JsonValue::String(text.to_owned());
        let files = self.iter().map(|(path, list)| {
            let file = std::fs::read_to_string(root.join(path)).unwrap_or_default();
            let lines: Vec<&str> = file.lines().collect();
            let list = list.iter().map(|one| {
                let line = lines.get((one.line as usize).saturating_sub(1));
                let mut fields = BTreeMap::from([
                    ("line".to_owned(), JsonValue::Int(one.line.into())),
                    ("text".to_owned(), text(line.map_or("", |line| line.trim()))),
                ]);
                if one.skip > 0 {
                    fields.insert("skip".to_owned(), JsonValue::Int(one.skip.into()));
                }
                if one.off {
                    fields.insert("off".to_owned(), JsonValue::Bool(true));
                }
                for (name, value) in [("condition", &one.condition), ("log", &one.log)] {
                    if let Some(value) = value {
                        fields.insert(name.to_owned(), text(value));
                    }
                }
                JsonValue::Object(fields)
            });
            (path.to_owned(), JsonValue::Array(list.collect()))
        });
        to_json_compact(&JsonValue::Object(files.collect())).unwrap_or_default()
    }

    /// Takes over what [`Self::save`] gave. A line that is somewhere else now is looked for, and
    /// one that is gone has no breakpoint any more.
    pub fn restore(&mut self, root: &Path, saved: &str) -> Result<(), String> {
        let json = parse_json(saved).map_err(|error| error.to_string())?;
        for (path, list) in json.as_object().ok_or("it is no list of files")? {
            let Ok(file) = std::fs::read_to_string(root.join(path)) else {
                continue;
            };
            let lines: Vec<&str> = file.lines().map(str::trim).collect();
            let list = list.as_array().unwrap_or_default().iter();
            let list = list.filter_map(|one| {
                let line = one.get("line")?.as_usize()?;
                let text = one.get("text")?.as_str()?;
                let same = (1..=lines.len()).filter(|at| lines[at - 1] == text);
                let there = same.min_by_key(|at| at.abs_diff(line))?;
                let words = |name| Some(one.get(name)?.as_str()?.to_owned());
                Some(Breakpoint {
                    line: u32::try_from(there).ok()?,
                    condition: words("condition"),
                    skip: one.get("skip").and_then(JsonValue::as_u32).unwrap_or(0),
                    log: words("log"),
                    off: one.get("off").and_then(JsonValue::as_bool).unwrap_or(false),
                })
            });
            self.set(path, list.collect());
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.revision += 1;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[Breakpoint])> {
        let files = self.files.iter();
        files.map(|(path, list)| (path.as_str(), list.as_slice()))
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Changes with them.
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

/// What a breakpoint does, in words, or nothing if it just stops.
pub(crate) fn about(one: &Breakpoint) -> String {
    let mut parts = Vec::new();
    if let Some(condition) = &one.condition {
        parts.push(format!("if {condition}"));
    }
    match one.skip {
        0 => {}
        1 => parts.push("after 1 pass".to_owned()),
        many => parts.push(format!("after {many} passes")),
    }
    if let Some(log) = &one.log {
        parts.push(format!("writes “{log}”"));
    }
    if one.off {
        parts.push("switched off".to_owned());
    }
    parts.join(", ")
}

/// Where a script of the game stands still, for the editor that shows it.
pub struct Standing {
    pub path: String,
    /// Counted from 1, in the text that the game has.
    pub line: u32,
    /// Another number for every stop.
    pub stop: u64,
    /// An expression that somebody points at, and what it is worth once that is known.
    value: Option<(String, Option<Option<String>>)>,
}

impl Standing {
    pub fn new(path: String, line: u32, stop: u64) -> Self {
        Self {
            path,
            line,
            stop,
            value: None,
        }
    }

    /// An editor wants to know what an expression is worth.
    pub(crate) fn point_at(&mut self, text: &str) {
        if self.value.as_ref().is_none_or(|(known, _)| known != text) {
            self.value = Some((text.to_owned(), None));
        }
    }

    /// What somebody has to find out.
    pub fn wanted(&self) -> Option<&str> {
        let (text, known) = self.value.as_ref()?;
        known.is_none().then_some(text)
    }

    /// The answer to that. Nothing, if it is not worth anything here.
    pub fn answer(&mut self, worth: Option<String>) {
        if let Some((_, known)) = &mut self.value {
            *known = Some(worth);
        }
    }

    /// What an expression is worth, if that is known.
    pub(crate) fn worth(&self, text: &str) -> Option<&str> {
        let (known, worth) = self.value.as_ref()?;
        worth.as_ref()?.as_deref().filter(|_| known == text)
    }
}

/// The number that a line of one text has in another one, or `None` for a line that is in the part
/// that is different. Both count from 0.
pub fn carry(from: &str, to: &str, line: usize) -> Option<usize> {
    if from == to {
        return Some(line);
    }
    let (from, to): (Vec<&str>, Vec<&str>) = (from.split('\n').collect(), to.split('\n').collect());
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    if line < same {
        return Some(line);
    }
    let most = from.len().min(to.len()) - same;
    let backwards = from.iter().rev().zip(to.iter().rev());
    let below = backwards.take(most).take_while(|(a, b)| a == b).count();
    (line < from.len() && line + below >= from.len()).then(|| line + to.len() - from.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_keep_their_place_around_what_changed() {
        let (old, new) = ("a\nb\nc\nd", "a\nx\ny\nc\nd");
        assert_eq!(carry(old, new, 0), Some(0));
        assert_eq!(carry(old, new, 1), None);
        assert_eq!(carry(old, new, 2), Some(3));
        assert_eq!(carry(old, new, 3), Some(4));
        assert_eq!(carry(new, old, 4), Some(3));
        assert_eq!(carry(new, old, 2), None);
        assert_eq!(carry(old, old, 2), Some(2));
        // Equal lines on both sides count once.
        assert_eq!(carry("a\na", "a\na\na", 1), Some(1));
        assert_eq!(carry("a", "a\nb", 7), None);
    }

    #[test]
    fn there_is_one_in_a_line() {
        let mut stops = Stops::default();
        let at = |line| Breakpoint {
            line,
            ..Breakpoint::default()
        };
        stops.set("a.luau", vec![at(5), at(2), at(5)]);
        assert_eq!(stops.of("a.luau"), [at(2), at(5)]);
        let before = stops.revision();
        stops.set("a.luau", vec![at(2), at(5)]);
        assert_eq!(stops.revision(), before);
        stops.set("a.luau", Vec::new());
        assert!(stops.is_empty() && stops.revision() > before);
    }

    #[test]
    fn they_are_there_again_and_find_their_lines() {
        let folder = std::env::temp_dir().join(format!("forge-stops-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let write = |text: &str| std::fs::write(folder.join("a.luau"), text).unwrap();
        write("one\n\ttwo\nthree\nfour\n");
        let mut stops = Stops::default();
        let all = Breakpoint {
            line: 2,
            condition: Some("n > \"1\"".to_owned()),
            skip: 3,
            log: Some("n is {n}".to_owned()),
            off: true,
        };
        let plain = |line| Breakpoint {
            line,
            ..Breakpoint::default()
        };
        stops.set("a.luau", vec![all.clone(), plain(3), plain(4)]);
        stops.set("gone.luau", vec![plain(1)]);
        let saved = stops.save(&folder);
        let mut back = Stops::default();
        back.restore(&folder, &saved).unwrap();
        assert_eq!(back.of("a.luau"), stops.of("a.luau"));
        assert_eq!(back.of("gone.luau"), []);

        write("new\none\ntwo\nfour\nfour\n");
        let mut back = Stops::default();
        back.restore(&folder, &saved).unwrap();
        assert_eq!(back.of("a.luau"), [Breakpoint { line: 3, ..all }, plain(4)]);
        assert!(back.restore(&folder, "[").is_err() && back.restore(&folder, "[]").is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
