//! The files of a project for commands, which wait for the answer. The screen asks its librarian
//! instead, so that it never stands still.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::catalog::{Catalog, Entry, Fact, Query, Sort};

use crate::OpenFile;
use crate::dialogs::blocked;
use crate::foreign::Translated;
use crate::formats::formats;
use crate::kinds::FileKind;
use crate::librarian::{is_in, now};
use crate::sources::counted;

/// A file, and what is known about it without opening it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub kind: &'static str,
    pub bytes: u64,
    /// Such as "1200 triangles, 2 materials".
    pub about: String,
}

impl Found {
    /// One that nobody has looked into.
    pub fn new(path: String, bytes: u64) -> Self {
        Self {
            kind: FileKind::of(&path).name(),
            path,
            bytes,
            about: String::new(),
        }
    }

    fn of(entry: &Entry) -> Self {
        let said = entry.facts.iter().filter_map(|(name, fact)| match fact {
            Fact::Number(0.0) => None,
            Fact::Number(value) => Some(format!("{} {name}", (value * 100.0).round() / 100.0)),
            Fact::Text(text) => Some(format!("{name} {text}")),
        });
        let mut about: Vec<String> = said.collect();
        about.extend(entry.problem.as_ref().map(|why| format!("unusable: {why}")));
        Self {
            about: about.join(", "),
            ..Self::new(entry.path.clone(), entry.bytes)
        }
    }
}

/// Files of a project by the words that the search of the screen knows, the best first. Without
/// words it is all of them, by their paths.
pub fn find(root: &Path, words: &str) -> Result<Vec<Found>, String> {
    let shown = |e: asset_db::AssetDbError| e.to_string();
    let query: Query = words.parse().map_err(|e| format!("{e}"))?;
    let mut catalog = Catalog::open(root, formats(root)).map_err(shown)?;
    catalog.refresh().map_err(shown)?;
    let sort = match words.trim() {
        "" => Sort::Path,
        _ => Sort::Best,
    };
    let found = catalog.search(&query, &sort, now());
    Ok(found.iter().map(|entry| Found::of(entry)).collect())
}

/// Deletes files and whole folders that nothing else needs, neither on the disk nor in what is `open`.
/// They go to the deleted files of the project, which the screen can bring back. Returns how many
/// files that were.
pub fn delete(root: &Path, paths: &[String], open: &[OpenFile]) -> Result<u64, String> {
    let shown = |e: asset_db::AssetDbError| e.to_string();
    let mut catalog = Catalog::open(root, formats(root)).map_err(shown)?;
    catalog.refresh().map_err(shown)?;
    let mut why = blocked(open, &[], paths);
    let mut files = BTreeSet::new();
    for path in paths {
        match catalog.get(path) {
            Some(entry) => _ = files.insert(entry.path.clone()),
            None => files.extend(catalog.inside(path).iter().map(|entry| entry.path.clone())),
        }
    }
    for file in &files {
        let users = catalog.used_by(file).into_iter().map(|user| &user.path);
        let open = open.iter().filter(|open| open.uses.contains(file));
        let mut users: Vec<&String> = users.chain(open.map(|open| &open.path)).collect();
        users.retain(|user| !is_in(user, paths));
        users.sort_unstable();
        users.dedup();
        if let Some(first) = users.first() {
            let more = match users.len() {
                1 => String::new(),
                all => format!(" and {}", counted(all - 1, "other file", "other files")),
            };
            why.push(format!("{file} is needed by {first}{more}"));
        }
    }
    if !why.is_empty() {
        return Err(why.join("\n"));
    }
    let list: Vec<&str> = paths.iter().map(String::as_str).collect();
    catalog.remove(&list).map_err(shown)?;
    Ok(files.len() as u64)
}

/// What came into a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Brought {
    /// Where the new files are. The first ones are those that were asked for.
    pub files: Vec<String>,
    /// What is different from the files that came, or did not work.
    pub notes: Vec<String>,
}

/// Brings files and folders from anywhere on the disk into a folder of the project, which is made
/// if it is not there. What they need comes along, and models of other programs become GLB files.
pub fn bring_in(root: &Path, paths: &[PathBuf], into: &str) -> Result<Brought, String> {
    let shown = |e: asset_db::AssetDbError| e.to_string();
    let mut catalog = Catalog::open(root, formats(root)).map_err(shown)?;
    catalog.refresh().map_err(shown)?;
    let into = into.trim_matches('/');
    if !into.is_empty() && !catalog.has_folder(into) {
        // It checks that this is a folder of the project.
        catalog.plan_folder(into).map_err(shown)?;
        std::fs::create_dir_all(root.join(into)).map_err(|e| format!("{into}: {e}"))?;
        catalog.refresh().map_err(shown)?;
    }
    // Its files are needed until they are in the project.
    let mut new = Translated::new(paths);
    let mut plan = catalog.plan_import(&new.paths, into).map_err(shown)?;
    new.tell(&mut plan);
    let mut notes = Vec::new();
    let mut tell = |list: &[(String, String)], words: &str| {
        notes.extend((list.iter()).map(|(one, other)| format!("{one} {words} {other}")));
    };
    tell(&plan.renamed, "is called now");
    tell(&plan.same, "is there already as");
    tell(&plan.brought, "needs and brought");
    tell(&plan.missing, "misses");
    tell(&plan.skipped, "did not come:");
    tell(&plan.damaged, "is damaged:");
    tell(&new.notes, "changed:");
    if plan.files().len() == 0 && plan.same.is_empty() && !plan.skipped.is_empty() {
        return Err(notes.join("\n"));
    }
    let files = match plan.is_empty() {
        true => Vec::new(),
        false => {
            let all: Vec<String> = plan.files().map(str::to_owned).collect();
            catalog.add(plan).map_err(shown)?;
            all
        }
    };
    Ok(Brought { files, notes })
}
