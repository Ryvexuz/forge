//! Deleting files so that they can come back.
//!
//! A deleted file only moves into a folder of its own below [`FOLDER`], on the same disk and in one
//! go with everything that was deleted together. It takes its labels along. Nothing leaves the
//! disk before someone calls [`Catalog::give_up`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use foundation::json::{JsonValue, parse_json, to_json_pretty};

use super::moves::{Content, change_files, lock, refused};
use super::{Catalog, FOLDER, LABELS, Labels, labels_text, own_folder};
use crate::AssetDbError;
use crate::store::{atomic_write_file, io_err};

/// Inside [`FOLDER`].
const DELETED: &str = "deleted";
/// Inside the folder of one deletion.
const ABOUT: &str = "deleted.json";
const FILES: &str = "files";

/// What was deleted in one go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    /// For [`Catalog::restore`] and [`Catalog::give_up`].
    pub id: String,
    /// Nanoseconds since 1970.
    pub time: u64,
    /// The files with their sizes, by the paths they had.
    pub files: Vec<(String, u64)>,
    pub folders: Vec<String>,
    labels: Labels,
}

impl Removed {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, bytes)| bytes).sum()
    }
}

fn place(id: &str, path: &str) -> String {
    format!("{FOLDER}/{DELETED}/{id}/{FILES}/{path}")
}

impl Catalog {
    /// Deletes files and whole folders. Either all of them go or none. Returns the id under which
    /// [`Self::restore`] brings them back.
    ///
    /// This does not ask who still needs them. [`Self::used_by`] says that before.
    pub fn remove(&mut self, paths: &[&str]) -> Result<String, AssetDbError> {
        let mut files = BTreeSet::new();
        let mut folders = BTreeSet::new();
        for &path in paths {
            if let Some(entry) = self.get(path) {
                files.insert(entry.path.clone());
            } else if !path.is_empty() && self.has_folder(path) {
                files.extend(self.inside(path).iter().map(|entry| entry.path.clone()));
                folders.insert(path.to_owned());
                folders.extend(self.folders_inside(path).iter().cloned());
            } else {
                return Err(AssetDbError::NotFound(path.to_owned()));
            }
        }
        if files.is_empty() && folders.is_empty() {
            return refused("there is nothing to delete".to_owned());
        }
        let _lock = lock(&self.root)?;
        for path in &files {
            if !self.root.join(path).is_file() {
                return Err(AssetDbError::NotFound(path.clone()));
            }
        }
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let deleted = own_folder(&self.root)?.join(DELETED);
        // Ids sort by time, and two deletions in the same nanosecond still differ.
        let id = (time..)
            .map(|n| format!("{n:020}"))
            .find(|id| !deleted.join(id).exists())
            .unwrap_or_default();

        let mut labels = Labels::clone(&self.labels);
        let taken: Labels = (files.iter())
            .filter_map(|path| labels.remove_entry(path))
            .collect();
        let own = deleted.join(&id);
        fs::create_dir_all(own.join(FILES)).map_err(|e| io_err(&own, e))?;
        let text = |s: &String| JsonValue::String(s.clone());
        let about = JsonValue::Object(BTreeMap::from([
            ("time".to_owned(), JsonValue::String(time.to_string())),
            (
                "folders".to_owned(),
                JsonValue::Array(folders.iter().map(text).collect()),
            ),
            (
                "labels".to_owned(),
                parse_json(&labels_text(&taken)?)
                    .map_err(|e| AssetDbError::CorruptStore(e.to_string()))?,
            ),
        ]));
        let about =
            to_json_pretty(&about).map_err(|e| AssetDbError::CorruptStore(e.to_string()))?;
        atomic_write_file(&own.join(ABOUT), about.as_bytes())?;

        let moves: Vec<(&String, String)> =
            files.iter().map(|path| (path, place(&id, path))).collect();
        let done = self.put(
            moves.iter().map(|(from, to)| (from.as_str(), to.as_str())),
            labels,
        );
        if let Err(error) = done {
            let _ = fs::remove_dir_all(&own);
            return Err(error);
        }
        let deepest_first: Vec<String> = folders.into_iter().rev().collect();
        self.remove_empty(&deepest_first);
        self.refresh()?;
        Ok(id)
    }

    /// Moves files and saves the labels in one step.
    fn put<'a>(
        &mut self,
        moves: impl Iterator<Item = (&'a str, &'a str)>,
        labels: Labels,
    ) -> Result<(), AssetDbError> {
        let mut files: BTreeMap<&str, (&str, Content<'_>)> = moves
            .map(|(from, to)| (from, (to, Content::Moved)))
            .collect();
        let labels_path = format!("{FOLDER}/{LABELS}");
        let text = labels_text(&labels)?;
        if labels != *self.labels {
            files.insert(
                &labels_path,
                (&labels_path, Content::Changed(text.as_bytes())),
            );
        }
        change_files(&self.root, &files)?;
        self.labels = Arc::new(labels);
        Ok(())
    }

    /// Everything that was deleted and can still come back, the newest first.
    pub fn removed(&self) -> Result<Vec<Removed>, AssetDbError> {
        let deleted = self.root.join(FOLDER).join(DELETED);
        let list = match fs::read_dir(&deleted) {
            Ok(list) => list,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&deleted, e)),
        };
        let mut out = Vec::new();
        for item in list {
            let item = item.map_err(|e| io_err(&deleted, e))?;
            let Some(id) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if is_id(&id) {
                let one = self.read_removed(&id)?;
                // A deletion that a crash cut short was undone and left only its note.
                if !one.files.is_empty() || !one.folders.is_empty() {
                    out.push(one);
                }
            }
        }
        out.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(out)
    }

    fn read_removed(&self, id: &str) -> Result<Removed, AssetDbError> {
        let own = self.removed_folder(id)?;
        let mut files = Vec::new();
        let mut open = vec![(own.join(FILES), String::new())];
        while let Some((folder, prefix)) = open.pop() {
            let list = match fs::read_dir(&folder) {
                Ok(list) => list,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io_err(&folder, e)),
            };
            for item in list {
                let item = item.map_err(|e| io_err(&folder, e))?;
                let meta = item.metadata().map_err(|e| io_err(&item.path(), e))?;
                let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let path = format!("{prefix}{name}");
                if meta.is_dir() {
                    open.push((item.path(), format!("{path}/")));
                } else {
                    files.push((path, meta.len()));
                }
            }
        }
        files.sort_unstable();
        // Without its note the files can come back all the same, only not their labels.
        let about = (fs::read_to_string(own.join(ABOUT)).ok())
            .and_then(|text| parse_json(&text).ok())
            .unwrap_or(JsonValue::Null);
        let texts = |value: &JsonValue| -> Vec<String> {
            let list = value.as_array().unwrap_or(&[]).iter();
            list.filter_map(|text| Some(text.as_str()?.to_owned()))
                .collect()
        };
        let time = about.get("time").and_then(JsonValue::as_str);
        let labels = about.get("labels").and_then(JsonValue::as_object);
        Ok(Removed {
            id: id.to_owned(),
            time: (time.or(Some(id)).and_then(|time| time.parse().ok())).unwrap_or(0),
            files,
            folders: about.get("folders").map(texts).unwrap_or_default(),
            labels: (labels.into_iter().flatten())
                .map(|(path, of_file)| (path.clone(), texts(of_file).into_iter().collect()))
                .collect(),
        })
    }

    fn removed_folder(&self, id: &str) -> Result<PathBuf, AssetDbError> {
        let own = self.root.join(FOLDER).join(DELETED).join(id);
        if is_id(id) && own.is_dir() {
            Ok(own)
        } else {
            Err(AssetDbError::NotFound(format!("deleted files `{id}`")))
        }
    }

    /// Puts deleted files back where they were. Nothing changes if one of the places is taken.
    pub fn restore(&mut self, id: &str) -> Result<(), AssetDbError> {
        let _lock = lock(&self.root)?;
        let own = self.removed_folder(id)?;
        let back = self.read_removed(id)?;
        for (path, _) in &back.files {
            if self.root.join(path).symlink_metadata().is_ok() {
                return refused(format!("there is already a file `{path}`"));
            }
        }
        let mut labels = Labels::clone(&self.labels);
        for (path, of_file) in &back.labels {
            labels
                .entry(path.clone())
                .or_default()
                .extend(of_file.iter().cloned());
        }
        let moves: Vec<(String, &String)> = (back.files.iter())
            .map(|(path, _)| (place(id, path), path))
            .collect();
        let folders = moves.iter().map(|(_, to)| super::folder_of(to));
        let new_folders = self.new_folders(folders);
        let done = self.put(
            moves.iter().map(|(from, to)| (from.as_str(), to.as_str())),
            labels,
        );
        if let Err(error) = done {
            self.remove_empty(&new_folders);
            return Err(error);
        }
        for folder in &back.folders {
            let full = self.root.join(folder);
            fs::create_dir_all(&full).map_err(|e| io_err(&full, e))?;
        }
        fs::remove_dir_all(&own).map_err(|e| io_err(&own, e))?;
        self.refresh()?;
        Ok(())
    }

    /// Deletes files for good that were deleted before. This cannot be undone.
    pub fn give_up(&mut self, id: &str) -> Result<(), AssetDbError> {
        let _lock = lock(&self.root)?;
        let own = self.removed_folder(id)?;
        fs::remove_dir_all(&own).map_err(|e| io_err(&own, e))
    }
}

/// So that nothing else in the folder can be named.
fn is_id(id: &str) -> bool {
    id.len() == 20 && id.bytes().all(|b| b.is_ascii_digit())
}
