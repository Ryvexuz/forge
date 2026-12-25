//! Collections of files, and searches that people keep.
//!
//! A collection is a label: the files with it, wherever they are. A saved search finds its files
//! again each time. The searches are in a small file beside the labels, which belongs into Git
//! with the project.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use asset_db::AssetDbError;
use asset_db::catalog::{Catalog, FOLDER};
use foundation::json::{JsonValue, parse_json, to_json_pretty};

use crate::kinds::FileKind;
use crate::librarian::{By, Show, Wanted};

const FILE: &str = "searches.json";
const FORMAT: &str = "saved-searches";
const VERSION: i64 = 1;
/// Characters of a name.
const LONGEST: usize = 80;

/// A search with the name that people gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub name: String,
    pub wanted: Wanted,
}

/// Those of a project, in the order of their names.
#[derive(Default)]
pub struct Searches {
    list: Vec<Saved>,
    /// Size and time of the file that the list is from.
    seen: Option<(u64, SystemTime)>,
    /// Why the file cannot be read. It is not written over then, because it is people's work.
    pub problem: Option<String>,
}

impl Searches {
    pub fn list(&self) -> &[Saved] {
        &self.list
    }

    /// Reads the file if another program changed it, such as when those of a colleague arrive.
    /// Returns whether anything is different.
    pub fn look(&mut self, root: &Path) -> bool {
        let path = root.join(FOLDER).join(FILE);
        let about = path.metadata().ok();
        let now = about.and_then(|about| Some((about.len(), about.modified().ok()?)));
        if now == self.seen {
            return false;
        }
        self.seen = now;
        let read = match now {
            None => Ok(Vec::new()),
            Some(_) => fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| from_text(&text)),
        };
        match read {
            Ok(list) => {
                let changed = list != self.list || self.problem.is_some();
                self.list = list;
                self.problem = None;
                changed
            }
            Err(problem) => {
                let problem =
                    format!("The saved searches in {FOLDER}/{FILE} cannot be read: {problem}");
                let changed = self.problem.as_ref() != Some(&problem);
                self.problem = Some(problem);
                changed
            }
        }
    }

    /// Keeps other searches from now on. Returns those that were there before.
    pub fn set(
        &mut self,
        catalog: &Catalog,
        mut list: Vec<Saved>,
    ) -> Result<Vec<Saved>, AssetDbError> {
        self.look(catalog.root());
        if let Some(problem) = &self.problem {
            return Err(AssetDbError::Refused(problem.clone()));
        }
        list.sort_by_cached_key(|it| (it.name.to_lowercase(), it.name.clone()));
        catalog.keep(FILE, to_text(&list)?.as_bytes())?;
        let old = std::mem::replace(&mut self.list, list);
        // Takes over the time of the new file.
        self.look(catalog.root());
        Ok(old)
    }

    /// Searches in a folder that was moved go on in its new place.
    pub fn follow(
        &mut self,
        catalog: &Catalog,
        moved: &[(String, String)],
    ) -> Result<(), AssetDbError> {
        let mut list = self.list.clone();
        for saved in &mut list {
            if let Some(new) = crate::folders::new_place(catalog, &saved.wanted.folder, moved) {
                saved.wanted.folder = new;
            }
        }
        if list != self.list {
            self.set(catalog, list)?;
        }
        Ok(())
    }
}

/// Why something cannot have this name.
pub fn check(name: &str, taken: impl Fn(&str) -> bool) -> Result<(), String> {
    match name {
        "" => Err("It needs a name".to_owned()),
        name if name.chars().count() > LONGEST => Err("The name is too long".to_owned()),
        name if name.chars().any(char::is_control) => {
            Err("The name has characters that cannot be shown".to_owned())
        }
        name if taken(name) => Err(format!("There is already one with the name {name}")),
        _ => Ok(()),
    }
}

fn to_text(list: &[Saved]) -> Result<String, AssetDbError> {
    let text = |text: &str| JsonValue::String(text.to_owned());
    let searches = list.iter().map(|saved| {
        let wanted = &saved.wanted;
        let mut out = BTreeMap::from([("name".to_owned(), text(&saved.name))]);
        let mut put = |key: &str, value: JsonValue| {
            out.insert(key.to_owned(), value);
        };
        // Only what is not as usual.
        if !wanted.folder.is_empty() {
            put("folder", text(&wanted.folder));
        }
        if !wanted.text.is_empty() {
            put("text", text(&wanted.text));
        }
        if let Some(kind) = wanted.kind {
            put("kind", text(kind.name()));
        }
        if let Some(label) = &wanted.label {
            put("label", text(label));
        }
        if wanted.show != Show::All {
            put("show", text(wanted.show.name()));
        }
        if wanted.order != By::default() {
            put("sort", text(wanted.order.name()));
        }
        if wanted.descending {
            put("descending", JsonValue::Bool(true));
        }
        JsonValue::Object(out)
    });
    let all = JsonValue::Object(BTreeMap::from([
        ("format".to_owned(), text(FORMAT)),
        ("version".to_owned(), JsonValue::Int(VERSION)),
        ("searches".to_owned(), JsonValue::Array(searches.collect())),
    ]));
    let mut out = to_json_pretty(&all).map_err(|e| AssetDbError::CorruptStore(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

fn from_text(text: &str) -> Result<Vec<Saved>, String> {
    let all = parse_json(text).map_err(|e| e.to_string())?;
    let format = all.get("format").and_then(JsonValue::as_str);
    if format != Some(FORMAT) {
        return Err("it is another kind of file".to_owned());
    }
    match all.get("version").and_then(JsonValue::as_i64) {
        Some(VERSION) => {}
        Some(1..) => return Err("it is from a newer version".to_owned()),
        _ => return Err("it has no version".to_owned()),
    }
    let searches = all.get("searches").and_then(JsonValue::as_array);
    let mut out: Vec<Saved> = Vec::new();
    for search in searches.ok_or("it has no list of searches")? {
        let text = |key: &str| match search.get(key) {
            None => Ok(None),
            Some(value) => match value.as_str() {
                Some(text) => Ok(Some(text)),
                None => Err(format!("`{key}` is no text")),
            },
        };
        fn known<T: Copy>(all: &[T], name: fn(T) -> &'static str, word: &str) -> Result<T, String> {
            let found = all.iter().copied().find(|it| name(*it) == word);
            found.ok_or_else(|| format!("`{word}` is unknown"))
        }
        let name = text("name")?.ok_or("a search has no name")?;
        check(name, |name| out.iter().any(|it| it.name == name))?;
        let kind = text("kind")?.map(|word| known(&FileKind::ALL, FileKind::name, word));
        let show = text("show")?.map(|word| known(&Show::ALL, Show::name, word));
        let order = text("sort")?.map(|word| known(&By::ALL, By::name, word));
        out.push(Saved {
            name: name.to_owned(),
            wanted: Wanted {
                folder: text("folder")?.unwrap_or_default().to_owned(),
                text: text("text")?.unwrap_or_default().to_owned(),
                kind: kind.transpose()?,
                label: text("label")?.map(str::to_owned),
                show: show.transpose()?.unwrap_or_default(),
                order: order.transpose()?.unwrap_or_default(),
                descending: search.get("descending").and_then(JsonValue::as_bool) == Some(true),
            },
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_comes_back_as_it_was() {
        let full = Saved {
            name: "Große \"Bilder\"".to_owned(),
            wanted: Wanted {
                folder: "art/trees".to_owned(),
                text: "oak size:>1mb".to_owned(),
                kind: Some(FileKind::Picture),
                label: Some("wood".to_owned()),
                show: Show::Unused,
                order: By::Size,
                descending: true,
            },
        };
        let plain = Saved {
            name: "Oak".to_owned(),
            wanted: Wanted {
                text: "oak".to_owned(),
                ..Wanted::default()
            },
        };
        let list = [full, plain];
        let text = to_text(&list).unwrap();
        assert_eq!(from_text(&text).unwrap(), list);
        assert_eq!(text.matches("kind").count(), 1, "{text}");
        for show in Show::ALL {
            for order in By::ALL {
                for kind in FileKind::ALL {
                    let mut one = list[1].clone();
                    (one.wanted.show, one.wanted.order) = (show, order);
                    one.wanted.kind = Some(kind);
                    let text = to_text(std::slice::from_ref(&one)).unwrap();
                    assert_eq!(from_text(&text).unwrap(), [one]);
                }
            }
        }
    }

    #[test]
    fn other_files_are_refused_with_a_reason() {
        let file = |searches: &str| {
            format!(r#"{{"format": "saved-searches", "version": 1, "searches": [{searches}]}}"#)
        };
        assert_eq!(from_text(&file("")).unwrap(), []);
        for (text, reason) in [
            ("{".to_owned(), ""),
            ("{}".to_owned(), "another kind"),
            (file("").replace(": 1", ": 2"), "newer"),
            (file(r#"{"text": "a"}"#), "no name"),
            (
                file(r#"{"name": "a", "kind": "Bread"}"#),
                "`Bread` is unknown",
            ),
            (file(r#"{"name": "a", "text": 5}"#), "`text` is no text"),
            (file(r#"{"name": "a"}, {"name": "a"}"#), "already one"),
        ] {
            let error = from_text(&text).unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
        }
    }
}
