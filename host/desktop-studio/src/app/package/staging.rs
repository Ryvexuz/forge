//! Package cleanup follows the worker's files, never everything below a
//! directory name. A second Studio can Save As into a live staging folder.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::{
    FileStamp, FolderRevision, StagingDir, check_folders, entry, file_stamp, io_error, stamp,
};
use crate::session::StudioSessionData;
use crate::session::storage::ProjectPath;

pub(super) struct PackageStage {
    pub(super) folder: StagingDir,
    dirs: BTreeMap<PathBuf, FolderRevision>,
    // Open files pin identity through edits, renames and interrupted writes.
    files: BTreeMap<PathBuf, fs::File>,
    // Only a committed replacement releases its previous files for deletion.
    pub(super) backups: BTreeMap<PathBuf, FileStamp>,
}

impl PackageStage {
    pub(super) fn new(folder: StagingDir) -> Self {
        Self {
            folder,
            dirs: BTreeMap::new(),
            files: BTreeMap::new(),
            backups: BTreeMap::new(),
        }
    }

    pub(super) fn create_tree(&mut self, name: &str) -> Result<PathBuf, String> {
        let root = self.folder.file(name);
        for path in [&root, &root.join("assets")] {
            self.check_dirs()?;
            fs::create_dir(path).map_err(|e| io_error(path, e))?;
            self.dirs
                .insert(path.clone(), FolderRevision::capture(path)?);
        }
        Ok(root)
    }

    fn check_dirs(&self) -> Result<(), String> {
        self.folder.check_owner()?;
        for (path, revision) in &self.dirs {
            check_folders(path)?;
            revision.check()?;
        }
        Ok(())
    }

    pub(super) fn check(&self) -> Result<(), String> {
        self.check_dirs()?;
        for (path, file) in &self.files {
            let meta = file.metadata().map_err(|e| io_error(path, e))?;
            if file_stamp(path)? != Some(stamp(path, &meta)?) {
                return Err(format!("staged game package changed: {}", path.display()));
            }
        }
        Ok(())
    }

    pub(super) fn create(&mut self, path: &Path) -> Result<&mut fs::File, String> {
        self.check_dirs()?;
        let file = fs::File::create_new(path).map_err(|e| io_error(path, e))?;
        Ok(self.files.entry(path.to_owned()).or_insert(file))
    }

    pub(super) fn write(&mut self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        self.create(path)?
            .write_all(bytes)
            .map_err(|e| io_error(path, e))
    }

    pub(super) fn save_session(
        &mut self,
        path: &Path,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        self.check_dirs()?;
        // Create directly in the unpublished tree. Keep session validation
        // and sync without requiring hard-link support on portable volumes.
        let text = ProjectPath::for_save(path, false)?.checked_text(data)?;
        let file = self.create(path)?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| io_error(path, e))
    }

    pub(super) fn published(&mut self) -> Result<(), String> {
        // The new files are now live. Do not look for them in the stage.
        self.files.clear();
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), String> {
        self.folder.cleanup_with(|root| {
            // Assets first, then their parents. A replaced directory (or a
            // missing one after a whole-tree publish) is no longer ours.
            for dir in self.dirs.keys().rev() {
                if check_folders(dir).is_err()
                    || self
                        .dirs
                        .iter()
                        .any(|(p, rev)| dir.starts_with(p) && rev.check().is_err())
                {
                    continue;
                }
                self.files.retain(|path, file| {
                    if path.parent() != Some(dir) {
                        return true;
                    }
                    if let Ok(meta) = file.metadata()
                        && let Ok(owned) = stamp(path, &meta)
                    {
                        remove_payload(path, &owned);
                    }
                    false
                });
                for (path, owned) in &self.backups {
                    if path.parent() == Some(dir)
                        && matches!(file_stamp(path), Ok(Some(now)) if now == *owned)
                    {
                        let _ = fs::remove_file(path);
                    }
                }
                let _ = fs::remove_dir(dir);
            }
            // Unrecognized entries stay. Report any residue to the caller.
            fs::remove_dir(root)
        })
    }
}

fn remove_payload(path: &Path, owned: &FileStamp) {
    let same = |candidate: &Path| matches!(file_stamp(candidate), Ok(Some(now)) if now == *owned);
    if same(path) {
        let _ = fs::remove_file(path);
    } else if matches!(entry(path), Ok(None))
        && let Ok(mut entries) = fs::read_dir(path.parent().unwrap())
        && let Some(renamed) = entries.find_map(|item| {
            let candidate = item.ok()?.path();
            same(&candidate).then_some(candidate)
        })
    {
        // An in-folder rename of our output is still our file. Ignore extra
        // links when the original name survives and never follow symlinks.
        let _ = fs::remove_file(renamed);
    }
}

impl Drop for PackageStage {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}
