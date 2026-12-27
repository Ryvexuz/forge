//! Moving and renaming files together with every reference to them.
//!
//! A move either happens completely or not at all. New contents are written first, and the plan is
//! on disk before the first file changes, so a crash halfway is undone at the next start.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use foundation::file_id::FileId;
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::native::resolve_under_root;

use super::origins::{NewVersion, ORIGINS, Origin, Origins, origins_text};
use super::{
    Catalog, FOLDER, LABELS, Labels, check_path, extension_of, folder_of, follow, labels_text,
    own_folder,
};
use crate::lock::{AdvisoryFileLock, LockPolicy};
use crate::store::{atomic_write_file, io_err};
use crate::{AssetDbError, sha256_hex};

/// Inside [`FOLDER`]. Gone when no move is under way.
const WORK: &str = "moving";
const PLAN: &str = "plan.json";
/// Exists once every file has gone aside.
const ASIDE: &str = "aside";
const LOCK: &str = "moving.lock";

/// What became of a file, for [`super::Format::relink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewFile {
    pub path: String,
    /// Set if the file's own references were rewritten.
    pub content: Option<NewContent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewContent {
    /// SHA-256 in lowercase hexadecimal.
    pub before: String,
    pub after: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rewrite {
    from: String,
    to: String,
    /// Hash of the content that `data` replaces.
    before: String,
    data: Vec<u8>,
}

/// A planned move. Show it to the user, then give it to [`Catalog::carry_out`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moves {
    renames: Vec<(String, String)>,
    rewrites: Vec<Rewrite>,
    /// Files that need a moved one and cannot be changed, with the reason. They will break.
    pub refused: Vec<(String, String)>,
    /// Folders that go away once nothing is left in them, the deepest first.
    emptied: Vec<String>,
    /// Folders that are there afterwards, even without a file.
    made: Vec<String>,
    /// Where files with new content came from, by their new path.
    pub(super) origins: Vec<(String, Option<Origin>)>,
}

/// Puts everything back when given to [`Catalog::carry_out`].
pub type Undo = Moves;

impl Moves {
    /// Files that move, old path first.
    pub fn renames(&self) -> &[(String, String)] {
        &self.renames
    }

    /// Files whose references or content are updated, by their old path.
    pub fn updated(&self) -> impl Iterator<Item = &str> {
        self.rewrites.iter().map(|r| r.from.as_str())
    }

    /// Folders that are there afterwards, even without a file.
    pub fn folders(&self) -> &[String] {
        &self.made
    }

    pub fn is_empty(&self) -> bool {
        let no_folders = self.emptied.is_empty() && self.made.is_empty();
        let same = self.rewrites.is_empty() && self.origins.is_empty();
        self.renames.is_empty() && same && no_folders
    }
}

pub(super) fn refused<T>(message: String) -> Result<T, AssetDbError> {
    Err(AssetDbError::Refused(message))
}

impl Catalog {
    /// Plans moving or renaming files and whole folders, old path first. The list should be fresh,
    /// so call [`Self::refresh`] before.
    pub fn plan_move(&self, moves: &[(&str, &str)]) -> Result<Moves, AssetDbError> {
        let mut renames = BTreeMap::new();
        let mut emptied = BTreeSet::new();
        let mut made = BTreeSet::new();
        for &(from, to) in moves {
            visible_path(to)?;
            if from == to {
                continue;
            }
            if let Some(entry) = self.get(from) {
                renames.insert(entry.path.clone(), to.to_owned());
                continue;
            }
            if from.is_empty() || !self.has_folder(from) {
                return Err(AssetDbError::NotFound(from.to_owned()));
            }
            if to.starts_with(&format!("{from}/")) {
                return refused(format!("`{from}` cannot be moved into itself"));
            }
            for entry in self.inside(from) {
                let to = format!("{to}{}", &entry.path[from.len()..]);
                check_path(&to).map_err(AssetDbError::Refused)?;
                renames.insert(entry.path.clone(), to);
            }
            let below = self.folders_inside(from).iter().map(String::as_str);
            for folder in std::iter::once(from).chain(below) {
                emptied.insert(folder.to_owned());
                made.insert(format!("{to}{}", &folder[from.len()..]));
            }
        }
        for to in renames.values() {
            if self.has_folder(to) && !emptied.contains(to) {
                return refused(format!("there is already a folder `{to}`"));
            }
        }
        self.check_folders(&made, &emptied)?;
        // Windows and macOS see `Oak.png` and `oak.png` as one file.
        let mut taken: HashSet<String> = self
            .listing
            .entries
            .iter()
            .filter(|entry| !renames.contains_key(&entry.path))
            .map(|entry| entry.lower.clone())
            .collect();
        for to in renames.values() {
            if !taken.insert(to.to_lowercase()) {
                return refused(format!("there is already a file `{to}`"));
            }
        }
        let mut plan = self.plan(renames.into_iter().collect(), &[], &[])?;
        plan.emptied = emptied.into_iter().rev().collect();
        plan.made = made.into_iter().collect();
        Ok(plan)
    }

    /// Plans a new folder, with those above it that are not there yet.
    pub fn plan_folder(&self, path: &str) -> Result<Moves, AssetDbError> {
        visible_path(path)?;
        if self.has_folder(path) {
            return refused(format!("there is already a folder `{path}`"));
        }
        self.check_folders(&BTreeSet::from([path.to_owned()]), &BTreeSet::new())?;
        Ok(Moves {
            made: vec![path.to_owned()],
            ..Moves::default()
        })
    }

    /// Refuses a folder where a file is, or whose name differs from an existing one only in upper
    /// and lower case: Windows and macOS see these as one. `gone` ones are no problem.
    fn check_folders(
        &self,
        made: &BTreeSet<String>,
        gone: &BTreeSet<String>,
    ) -> Result<(), AssetDbError> {
        if made.is_empty() {
            return Ok(());
        }
        let stay = (self.listing.folders.iter()).filter(|folder| !gone.contains(*folder));
        let folders: HashMap<String, &String> =
            stay.map(|folder| (folder.to_lowercase(), folder)).collect();
        let files: HashSet<&str> = (self.listing.entries.iter())
            .map(|entry| entry.lower.as_str())
            .collect();
        for path in made {
            let lower = path.to_lowercase();
            if let Some(folder) = folders.get(&lower).filter(|folder| **folder != path) {
                return refused(format!("there is already a folder `{folder}`"));
            }
            if files.contains(lower.as_str()) {
                return refused(format!("there is already a file `{path}`"));
            }
        }
        Ok(())
    }

    /// Plans pointing everything that needs a missing file at an existing one, missing path first.
    pub fn plan_repair(&self, repairs: &[(&str, &str)]) -> Result<Moves, AssetDbError> {
        for &(missing, found) in repairs {
            if self.get(missing).is_some() {
                return refused(format!("`{missing}` is not missing"));
            }
            if self.get(found).is_none() {
                return Err(AssetDbError::NotFound(found.to_owned()));
            }
        }
        self.plan(Vec::new(), repairs, &[])
    }

    pub(super) fn plan(
        &self,
        renames: Vec<(String, String)>,
        repairs: &[(&str, &str)],
        versions: &[NewVersion],
    ) -> Result<Moves, AssetDbError> {
        let new_paths: HashMap<&str, &str> = renames
            .iter()
            .map(|(from, to)| (from.as_str(), to.as_str()))
            .chain(repairs.iter().copied())
            .collect();
        let replaced = versions.iter().map(|version| version.path.as_str());
        let mut touched: Vec<&str> = new_paths.keys().copied().chain(replaced).collect();
        touched.sort_unstable();
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let users = self.everything_using(&touched);
        for path in touched
            .iter()
            .copied()
            .chain(users.iter().map(|e| e.path.as_str()))
        {
            self.uses_first(path, &mut seen, &mut order);
        }

        let mut contents: HashMap<&str, NewContent> = HashMap::new();
        let mut rewrites = Vec::new();
        let mut cannot = Vec::new();
        for version in versions {
            let full = self.root.join(&version.path);
            let before = fs::read(&full).map_err(|e| io_err(&full, e))?;
            if before == version.data {
                continue;
            }
            let content = NewContent {
                before: sha256_hex(&before),
                after: sha256_hex(&version.data),
                bytes: version.data.len() as u64,
            };
            rewrites.push(Rewrite {
                from: version.path.clone(),
                to: version.path.clone(),
                before: content.before.clone(),
                data: version.data.clone(),
            });
            contents.insert(&version.path, content);
        }
        for path in order {
            // New versions come as they are.
            let entry = self.get(path).filter(|_| !contents.contains_key(path));
            let Some(entry) = entry else {
                continue;
            };
            let to = new_paths.get(path).copied().unwrap_or(path);
            let new_uses = entry
                .uses
                .iter()
                .any(|u| new_paths.contains_key(u.as_str()) || contents.contains_key(u.as_str()));
            let new_folder = !entry.uses.is_empty() && folder_of(path) != folder_of(to);
            if !new_uses && !new_folder {
                continue;
            }
            let full = self.root.join(path);
            let data = fs::read(&full).map_err(|e| io_err(&full, e))?;
            let files = |old: &str| {
                let content = contents.get(old).cloned();
                let new = new_paths.get(old).copied();
                (new.is_some() || content.is_some()).then(|| NewFile {
                    path: new.unwrap_or(old).to_owned(),
                    content,
                })
            };
            let result = match self.formats.get(extension_of(&entry.lower)) {
                Some(format) => format.relink(path, to, &data, &files),
                None => Err("references in this kind of file cannot be changed".to_owned()),
            };
            match result {
                Ok(Some(new)) if new == data => {}
                Ok(None) => {}
                Ok(Some(new)) => {
                    let before = sha256_hex(&data);
                    contents.insert(
                        path,
                        NewContent {
                            before: before.clone(),
                            after: sha256_hex(&new),
                            bytes: new.len() as u64,
                        },
                    );
                    rewrites.push(Rewrite {
                        from: path.to_owned(),
                        to: to.to_owned(),
                        before,
                        data: new,
                    });
                }
                Err(reason) => cannot.push((path.to_owned(), reason)),
            }
        }
        Ok(Moves {
            renames,
            rewrites,
            refused: cannot,
            ..Moves::default()
        })
    }

    /// Lists `path` after everything it uses, because a level may hold the hash of its models.
    fn uses_first<'a>(
        &'a self,
        path: &'a str,
        seen: &mut HashSet<&'a str>,
        out: &mut Vec<&'a str>,
    ) {
        let mut stack = vec![(path, false)];
        while let Some((path, done)) = stack.pop() {
            if done {
                out.push(path);
            } else if seen.insert(path) {
                stack.push((path, true));
                stack.extend(self.uses(path).iter().map(|used| (used.as_str(), false)));
            }
        }
    }

    /// Carries out a plan and refreshes the list. Nothing changes if any part of it fails.
    /// The result undoes it, also with this function.
    pub fn carry_out(&mut self, plan: Moves) -> Result<Undo, AssetDbError> {
        let _lock = lock(&self.root)?;
        let mut undo = Undo {
            renames: plan
                .renames
                .iter()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect(),
            ..Undo::default()
        };
        // From, to, and new content.
        let mut files: BTreeMap<&str, (&str, Content<'_>)> = plan
            .renames
            .iter()
            .map(|(from, to)| (from.as_str(), (to.as_str(), Content::Moved)))
            .collect();
        for rewrite in &plan.rewrites {
            let full = self.root.join(&rewrite.from);
            let data = fs::read(&full).map_err(|e| io_err(&full, e))?;
            if sha256_hex(&data) != rewrite.before {
                return refused(format!("`{}` was changed in the meantime", rewrite.from));
            }
            undo.rewrites.push(Rewrite {
                from: rewrite.to.clone(),
                to: rewrite.from.clone(),
                before: sha256_hex(&rewrite.data),
                data,
            });
            files.insert(
                &rewrite.from,
                (&rewrite.to, Content::Changed(&rewrite.data)),
            );
        }
        for (&from, &(to, _)) in &files {
            let find = |path| {
                resolve_under_root(&self.root, "move", path)
                    .map_err(|e| AssetDbError::Refused(e.to_string()))
            };
            let (source, target) = (find(from)?, find(to)?);
            if !source.is_file() {
                return Err(AssetDbError::NotFound(from.to_owned()));
            }
            // Windows and macOS find a file under any spelling of its name, so
            // the target may be this file, or one that the plan is moving away.
            let same = |other: &Path| {
                FileId::from_path(other)
                    .and_then(|a| FileId::from_path(&target).map(|b| a == b))
                    .unwrap_or(false)
            };
            let moves_away = || {
                let name = to.to_lowercase();
                files
                    .keys()
                    .filter(|old| old.to_lowercase() == name)
                    .any(|old| find(old).is_ok_and(|old| same(&old)))
            };
            if from != to
                && !files.contains_key(to)
                && target.symlink_metadata().is_ok()
                && !same(&source)
                && !moves_away()
            {
                return refused(format!("there is already a file `{to}`"));
            }
        }

        let mut labels = Labels::clone(&self.labels);
        let moved: Vec<_> = plan
            .renames
            .iter()
            .filter_map(|(from, to)| Some((to, labels.remove(from)?)))
            .collect();
        for (to, of_file) in moved {
            labels.entry(to.clone()).or_default().extend(of_file);
        }
        let labels_path = format!("{FOLDER}/{LABELS}");
        let new_labels = labels_text(&labels)?;
        if labels != *self.labels {
            files.insert(
                &labels_path,
                (&labels_path, Content::Changed(new_labels.as_bytes())),
            );
        }

        let mut origins = Origins::clone(&self.origins);
        follow(&mut origins, &plan.renames);
        for (path, origin) in plan.origins {
            let old = match origin {
                Some(origin) => origins.insert(path.clone(), origin),
                None => origins.remove(&path),
            };
            undo.origins.push((path, old));
        }
        let origins_path = format!("{FOLDER}/{ORIGINS}");
        let new_origins = origins_text(&self.root, &origins)?;
        if origins != *self.origins {
            let content = self.own_file(&origins_path, &new_origins);
            files.insert(&origins_path, (&origins_path, content));
        }

        let new_folders = self.new_folders(
            (plan.made.iter().map(String::as_str))
                .chain(files.values().map(|(to, _)| folder_of(to))),
        );
        let make = || {
            plan.made.iter().try_for_each(|folder| {
                let full = self.root.join(folder);
                fs::create_dir_all(&full).map_err(|e| io_err(&full, e))
            })
        };
        if let Err(error) = make().and_then(|()| change_files(&self.root, &files)) {
            self.remove_empty(&new_folders);
            return Err(error);
        }
        self.labels = Arc::new(labels);
        self.origins = Arc::new(origins);
        self.remove_empty(&plan.emptied);
        // On Windows a new spelling of an empty folder went with the old one.
        make()?;
        undo.made = (plan.emptied.iter())
            .filter(|folder| !self.root.join(folder).is_dir())
            .cloned()
            .collect();
        undo.emptied = new_folders;
        self.refresh()?;
        Ok(undo)
    }

    /// The new content of a file of the catalogue, which may not be there yet.
    pub(super) fn own_file<'a>(&self, path: &str, text: &'a str) -> Content<'a> {
        match self.root.join(path).exists() {
            true => Content::Changed(text.as_bytes()),
            false => Content::Added(text.as_bytes()),
        }
    }

    /// Those of `folders`, and of the ones above them, that are not there yet, the deepest first.
    pub(super) fn new_folders<'a>(&self, folders: impl Iterator<Item = &'a str>) -> Vec<String> {
        let mut new = BTreeSet::new();
        for mut folder in folders {
            while !folder.is_empty() && !new.contains(folder) && !self.root.join(folder).is_dir() {
                new.insert(folder.to_owned());
                folder = folder_of(folder);
            }
        }
        new.into_iter().rev().collect()
    }

    /// Leaves out folders that still have anything in them.
    pub(super) fn remove_empty(&self, folders: &[String]) {
        for folder in folders {
            let _ = fs::remove_dir(self.root.join(folder));
        }
    }
}

/// A path that every system takes and that the list shows.
pub(super) fn visible_path(path: &str) -> Result<(), AssetDbError> {
    check_path(path).map_err(AssetDbError::Refused)?;
    if path.split('/').any(|part| part.starts_with('.')) {
        return refused(format!("`{path}` would be hidden from the list"));
    }
    Ok(())
}

pub(super) fn lock(root: &Path) -> Result<AdvisoryFileLock, AssetDbError> {
    let path = own_folder(root)?.join(LOCK);
    AdvisoryFileLock::acquire(path, "move files", LockPolicy::default())
}

/// What a file holds after [`change_files`].
#[derive(Clone, Copy)]
pub(super) enum Content<'a> {
    /// The same as before.
    Moved,
    /// This, instead of what it was.
    Changed(&'a [u8]),
    /// There was no such file.
    Added(&'a [u8]),
    /// There was none either, and it becomes the same as this one, which stays.
    Copied(&'a Path),
}

/// Every file first goes aside and then to its new place, so two files can also trade names.
/// New ones are written completely before anything else happens.
pub(super) fn change_files(
    root: &Path,
    files: &BTreeMap<&str, (&str, Content<'_>)>,
) -> Result<(), AssetDbError> {
    if files.is_empty() {
        return Ok(());
    }
    let work = own_folder(root)?.join(WORK);
    // Whatever is here belongs to a move that ended. An unfinished one was undone when opening.
    remove_work(&work)?;
    fs::create_dir(&work).map_err(|e| io_err(&work, e))?;
    let mut steps: Vec<(String, String)> = Vec::new();
    let mut into_place = Vec::new();
    for (i, (from, (to, data))) in files.iter().enumerate() {
        let aside = format!("{FOLDER}/{WORK}/old-{i}");
        let new = format!("{FOLDER}/{WORK}/new-{i}");
        match data {
            Content::Moved => {}
            Content::Changed(data) | Content::Added(data) => {
                atomic_write_file(&root.join(&new), data)?;
            }
            Content::Copied(source) => {
                // Not with the permissions, or a write-protected one stays so forever.
                let full = root.join(&new);
                let mut from = File::open(source).map_err(|e| io_err(source, e))?;
                let mut file = File::create(&full).map_err(|e| io_err(&full, e))?;
                std::io::copy(&mut from, &mut file).map_err(|e| io_err(&full, e))?;
                file.sync_all().map_err(|e| io_err(&full, e))?;
            }
        }
        let (first, source) = match data {
            Content::Moved => ((*from).to_owned(), aside.clone()),
            Content::Changed(_) => ((*from).to_owned(), new),
            Content::Added(_) | Content::Copied(_) => (new, aside.clone()),
        };
        steps.push((first, aside));
        if let Some(folder) = root.join(to).parent() {
            fs::create_dir_all(folder).map_err(|e| io_err(folder, e))?;
        }
        into_place.push((source, (*to).to_owned()));
    }
    steps.append(&mut into_place);
    let text = |s: &String| JsonValue::String(s.clone());
    let plan = JsonValue::Array(
        steps
            .iter()
            .map(|(from, to)| JsonValue::Array(vec![text(from), text(to)]))
            .collect(),
    );
    let plan = to_json_compact(&plan).map_err(|e| AssetDbError::CorruptStore(e.to_string()))?;
    atomic_write_file(&work.join(PLAN), plan.as_bytes())?;

    if let Err(error) = take_steps(root, &work, &steps) {
        // If this fails too, the plan stays and the next start tries again.
        undo_steps(root, &work, &steps)?;
        remove_work(&work)?;
        return Err(error);
    }
    // From here on the move counts as done.
    let done = work.join(PLAN);
    fs::remove_file(&done).map_err(|e| io_err(&done, e))?;
    let _ = remove_work(&work);
    Ok(())
}

/// The first half of `steps` puts files aside, the second half puts them in place.
fn take_steps(root: &Path, work: &Path, steps: &[(String, String)]) -> Result<(), AssetDbError> {
    let take = |steps: &[(String, String)]| {
        steps.iter().try_for_each(|(from, to)| {
            let from = root.join(from);
            fs::rename(&from, root.join(to)).map_err(|e| io_err(&from, e))
        })
    };
    let (aside, into_place) = steps.split_at(steps.len() / 2);
    take(aside)?;
    atomic_write_file(&work.join(ASIDE), b"")?;
    take(into_place)
}

fn undo_steps(root: &Path, work: &Path, steps: &[(String, String)]) -> Result<(), AssetDbError> {
    let undo = |steps: &[(String, String)]| {
        for (from, to) in steps.iter().rev() {
            let (from, to) = (root.join(from), root.join(to));
            // Only steps that were taken have the file at the end and nothing at the start.
            if to.symlink_metadata().is_ok() && from.symlink_metadata().is_err() {
                fs::rename(&to, &from).map_err(|e| io_err(&to, e))?;
            }
        }
        Ok(())
    };
    let (aside, into_place) = steps.split_at(steps.len() / 2);
    let marker = work.join(ASIDE);
    // Without the marker, a file at the end of a second step may be one that never moved.
    if marker.exists() {
        undo(into_place)?;
        fs::remove_file(&marker).map_err(|e| io_err(&marker, e))?;
    }
    undo(aside)
}

fn remove_work(work: &Path) -> Result<(), AssetDbError> {
    match fs::remove_dir_all(work) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_err(work, e)),
        _ => Ok(()),
    }
}

/// Undoes a move that a crash interrupted.
pub(super) fn recover(root: &Path) -> Result<(), AssetDbError> {
    let work: PathBuf = root.join(FOLDER).join(WORK);
    let path = work.join(PLAN);
    if !path.exists() {
        return Ok(());
    }
    // Waits for a move that another program is in the middle of.
    let _lock = lock(root)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(&path, e)),
    };
    let bad = || AssetDbError::JournalCorrupt(path.display().to_string());
    let json = parse_json(&text).map_err(|_| bad())?;
    let mut steps = Vec::new();
    for step in json.as_array().ok_or_else(bad)? {
        let [from, to] = step.as_array().ok_or_else(bad)? else {
            return Err(bad());
        };
        let safe = |v: &JsonValue| {
            let path = v.as_str()?;
            resolve_under_root(root, "move", path).ok()?;
            Some(path.to_owned())
        };
        steps.push((safe(from).ok_or_else(bad)?, safe(to).ok_or_else(bad)?));
    }
    undo_steps(root, &work, &steps)?;
    remove_work(&work)
}
