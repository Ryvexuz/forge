//! Per-run directory and file ownership. Names alone are reusable between
//! queueing, worker completion, publication and rollback.

use super::{
    Destination, Entry, LiveOutput, io_error, is_link, regular_metadata, same_revision,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Clone)]
struct Directory {
    id: foundation::file_id::FileId,
    // Keep the inode allocated even if the directory is unlinked and another
    // directory immediately created at the same path.
    #[cfg(unix)]
    _pin: std::sync::Arc<fs::File>,
}

#[derive(Clone, Default)]
pub(super) struct Staging {
    pub(super) root: PathBuf,
    dirs: BTreeMap<PathBuf, Directory>,
    files: BTreeMap<PathBuf, Entry>,
    writing: bool,
}

/// Input preparation may be long-running and cancellable. Until the bridge
/// actually requests its path, none of the directory contents are its own.
pub(crate) struct BridgeTarget<'a> {
    staging: &'a mut Staging,
    dest: &'a Destination,
    path: &'a Path,
}

impl<'a> BridgeTarget<'a> {
    pub(crate) fn begin(self) -> Result<&'a Path, String> {
        self.staging.check_empty(self.dest, self.path)?;
        self.staging
            .check_empty(self.dest, &self.staging.root.join("replaced"))?;
        self.staging.writing = true;
        Ok(self.path)
    }
}

impl Staging {
    pub(super) fn remember_dir(&mut self, dest: &Destination, dir: &Path) -> Result<(), String> {
        if self.dirs.contains_key(dir) {
            return self.check_dir(dest, dir);
        }
        dest.check_dirs(dir, None)?;
        if let Some(parent) = dir.parent().filter(|p| p.starts_with(&self.root)) {
            self.check_dir(dest, parent)?;
        }
        let metadata = fs::symlink_metadata(dir).map_err(|e| io_error(dir, &e))?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(format!("{} is not a real folder", dir.display()));
        }
        let id = foundation::file_id::FileId::from_path(dir).map_err(|e| io_error(dir, &e))?;
        #[cfg(unix)]
        let pin = {
            let handle = fs::File::open(dir).map_err(|e| io_error(dir, &e))?;
            if id
                != foundation::file_id::FileId::from_file(&handle)
                    .map_err(|e| io_error(dir, &e))?
            {
                return Err(format!("folder changed: {}", dir.display()));
            }
            std::sync::Arc::new(handle)
        };
        self.dirs.insert(
            dir.to_owned(),
            Directory {
                id,
                #[cfg(unix)]
                _pin: pin,
            },
        );
        Ok(())
    }

    /// Check the target itself and every staging ancestor. A genuine folder
    /// moved inside somebody else's replacement staging is no longer usable.
    pub(super) fn check_dir(&self, dest: &Destination, dir: &Path) -> Result<(), String> {
        dest.check_dirs(dir, None)?;
        for path in dir.ancestors() {
            let current = fs::symlink_metadata(path).map_err(|e| io_error(path, &e))?;
            if !current.is_dir()
                || is_link(&current)
                || !self.dirs.get(path).is_some_and(|original| {
                    foundation::file_id::FileId::from_path(path).is_ok_and(|id| id == original.id)
                })
            {
                return Err(format!("folder changed: {}", path.display()));
            }
            if path == self.root || !path.starts_with(&self.root) {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn check_empty(&self, dest: &Destination, folder: &Path) -> Result<(), String> {
        self.check_dir(dest, folder)?;
        if fs::read_dir(folder)
            .map_err(|e| io_error(folder, &e))?
            .next()
            .is_some()
        {
            return Err(format!("staging folder occupied: {}", folder.display()));
        }
        Ok(())
    }

    pub(super) fn write_bridge(
        &mut self,
        dest: &Destination,
        write: impl FnOnce(BridgeTarget<'_>) -> Result<LiveOutput, String>,
    ) -> Result<LiveOutput, String> {
        let bridge = self.root.join("bridge");
        self.check_empty(dest, &bridge)?;
        self.check_empty(dest, &self.root.join("replaced"))?;
        let output = write(BridgeTarget {
            staging: self,
            dest,
            path: &bridge,
        })?;
        self.writing = false;
        // Record every output before a cancellable hash. Cancellation partway
        // through a set must clean even the files not yet reached by the loop.
        for (_, path) in &output.files {
            self.remember_file(dest, path)?;
        }
        Ok(output)
    }

    pub(super) fn remember_file(
        &mut self,
        dest: &Destination,
        path: &Path,
    ) -> Result<Entry, String> {
        let mut folder = self.root.join("bridge");
        self.check_dir(dest, &folder)?;
        let parent = path
            .parent()
            .and_then(|p| p.strip_prefix(&folder).ok())
            .ok_or_else(|| format!("artifact outside staging: {}", path.display()))?;
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(format!("artifact outside staging: {}", path.display()));
            };
            folder.push(name);
            self.remember_dir(dest, &folder)?;
        }
        let current = regular_metadata(path)?
            .ok_or_else(|| format!("missing artifact {}", path.display()))?;
        let original = self
            .files
            .entry(path.to_owned())
            .or_insert_with(|| current.clone());
        if !same_revision(original, &current) {
            return Err(format!("staged artifact changed: {}", path.display()));
        }
        Ok(current)
    }

    /// Never recurse through a returned bridge, a backup directory or the
    /// staging root. Only the failed writer can have unreported partial files.
    pub(super) fn clear(&self, dest: &Destination) -> Result<(), String> {
        if self.root.as_os_str().is_empty() {
            return Ok(());
        }
        self.check_dir(dest, &self.root)?;
        if self.writing {
            let bridge = self.root.join("bridge");
            self.check_dir(dest, &bridge)?;
            fs::remove_dir_all(&bridge).map_err(|e| io_error(&bridge, &e))?;
        }
        for (path, identity) in &self.files {
            if self
                .check_dir(dest, path.parent().expect("artifact parent"))
                .is_ok()
                && let Ok(Some(current)) = regular_metadata(path)
                && same_revision(identity, &current)
            {
                let _ = fs::remove_file(path);
            }
        }
        // A parent sorts before its children. Keep going on a blocked child
        // so a separate, still-owned subtree can be cleared independently.
        for dir in self.dirs.keys().rev() {
            if dir != &self.root && dir.starts_with(&self.root) && self.check_dir(dest, dir).is_ok()
            {
                let _ = fs::remove_dir(dir);
            }
        }
        self.check_dir(dest, &self.root)?;
        fs::remove_dir(&self.root).map_err(|e| io_error(&self.root, &e))
    }
}
