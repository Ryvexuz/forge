//! The caller's output grant and the checks repeated at the point of use.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::bridge_support::is_windows_reserved_name;
use crate::path_requests::{PathRequestKind, normalize_request_path};

use super::{
    ArgumentRole, Step, StudioError, StudioTools, TOOL_SAVE_PROJECT, VerbArea, VerbScope, denied,
    invalid,
};

/// Material library used until a project under `--out` brings its own folder.
const LIBRARY_DIR: &str = "material_library";
const MAX_PATH_BYTES: usize = 1024;

fn unsafe_name(name: &str) -> bool {
    name.contains(['\\', ':'])
        || name.contains(char::is_control)
        || name.ends_with(['.', ' '])
        || is_windows_reserved_name(name)
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// The folder every studio tool path must stay in.
#[derive(Debug, Clone)]
pub(crate) struct FilePolicy(PathBuf);

impl FilePolicy {
    /// `raw` as an absolute path below `--out`. Accepts a relative path, or an absolute one
    /// that already starts with `--out`.
    pub(super) fn resolve(&self, raw: &str, project_save_as: bool) -> Result<PathBuf, StudioError> {
        let shown = raw.escape_debug();
        if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
            return Err(invalid(format!("path must be 1-{MAX_PATH_BYTES} bytes")));
        }
        let normalized;
        let given = if project_save_as {
            // Preserve the agent's rejection of Windows aliases even when
            // appending an extension would hide a trailing dot or space.
            if raw.ends_with(['.', ' ']) {
                return Err(denied(format!("path '{shown}' has an unsafe name")));
            }
            // Plan, check links and dispatch the same name as save_project_as.
            // For example, "part v1.2" is saved as "part v1.2.bssession".
            normalized =
                normalize_request_path(PathRequestKind::ProjectSaveAs, raw).map_err(invalid)?;
            normalized.as_path()
        } else {
            Path::new(raw)
        };
        let relative = given.strip_prefix(&self.0).unwrap_or(given);
        let mut path = self.0.clone();
        for part in relative.components() {
            let name = match part {
                Component::CurDir => continue,
                Component::Normal(name) => name.to_str().unwrap_or_default(),
                _ => return Err(denied(format!("path '{shown}' is outside --out"))),
            };
            // Windows gives these names another meaning: separators, streams, devices, and
            // trailing dots or spaces that it drops.
            if unsafe_name(name) {
                return Err(denied(format!("path '{shown}' has an unsafe name")));
            }
            path.push(name);
        }
        if path == self.0 {
            return Err(denied(format!("path '{shown}' names --out itself")));
        }
        self.refuse_links(&path)?;
        Ok(path)
    }

    /// Recheck the absolute path the caller will actually open. A relative
    /// spelling could be reopened against a different working directory.
    pub(crate) fn check(&self, path: &Path) -> Result<(), String> {
        if path == self.0 {
            return Err("path names --out itself".into());
        }
        self.refuse_links(path).map_err(super::message)
    }

    /// Fails when `path` is not below `--out` or reaches it through a link.
    fn refuse_links(&self, path: &Path) -> Result<(), StudioError> {
        let relative = path
            .strip_prefix(&self.0)
            .map_err(|_| denied(format!("{} is outside --out", path.display())))?;
        for part in relative.components() {
            if !matches!(part, Component::Normal(name) if name.to_str().is_some_and(|s| !unsafe_name(s)))
            {
                return Err(denied(format!(
                    "{} is outside --out or has an unsafe name",
                    path.display()
                )));
            }
        }
        // Check the granted folder as well. It may have changed since planning.
        let mut current = PathBuf::new();
        for part in path.components() {
            current.push(part);
            if matches!(part, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            match fs::symlink_metadata(&current) {
                Ok(meta) if is_link(&meta) => {
                    return Err(denied(format!("{} is a link", current.display())));
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) => return Err(denied(format!("{}: {e}", current.display()))),
            }
        }
        Ok(())
    }

    /// Like [`Self::refuse_links`], and also refuses links anywhere inside `folder`.
    fn refuse_links_within(&self, folder: &Path) -> Result<(), StudioError> {
        self.refuse_links(folder)?;
        let mut pending = vec![folder.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    continue;
                }
                Err(e) => return Err(denied(format!("{}: {e}", dir.display()))),
            };
            for entry in entries {
                let entry = entry.map_err(|e| denied(format!("{}: {e}", dir.display())))?;
                let meta = entry
                    .metadata()
                    .map_err(|e| denied(format!("{}: {e}", entry.path().display())))?;
                if is_link(&meta) {
                    return Err(denied(format!("{} is a link", entry.path().display())));
                }
                if meta.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        Ok(())
    }
}

impl StudioTools {
    pub(super) fn sandbox(&self) -> Result<FilePolicy, StudioError> {
        let out = self
            .out
            .as_ref()
            .ok_or_else(|| denied("no output directory granted (start with --out <dir>)"))?;
        std::path::absolute(out)
            .map(FilePolicy)
            .map_err(|e| denied(format!("--out {}: {e}", out.display())))
    }

    /// Last checks on the current session, then the output folder. Runs right before each
    /// step, because an earlier step can change the project.
    pub(super) fn prepare(&mut self, step: &Step) -> Result<(), StudioError> {
        if step.spec.permission_scope == VerbScope::ReadOnly && step.paths.is_empty() {
            return Ok(());
        }
        let sandbox = self.sandbox()?;
        for path in &step.paths {
            sandbox.check(path).map_err(denied)?;
        }
        if step.spec.permission_scope == VerbScope::ReadOnly {
            return Ok(());
        }
        let writes = step.spec.permission_scope == VerbScope::WriteOutput;
        let named = step.spec.roles.contains(&ArgumentRole::Destination);
        let app = self.app();
        // Saved materials and imported assets go to the library folder, whatever the scope.
        if sandbox.refuse_links(&app.material_library_dir()).is_err() {
            app.set_material_library_dir(&sandbox.0.join(LIBRARY_DIR));
        }
        // Imported assets are staged in subfolders of the library.
        sandbox.refuse_links_within(&app.material_library_dir().join("asset_gen"))?;
        match app.project_path() {
            Some(project) => {
                sandbox.refuse_links(&project)?;
                if let (Some(folder), Some(stem)) = (project.parent(), project.file_stem()) {
                    let mut name = stem.to_owned();
                    name.push("_artifacts");
                    sandbox.refuse_links_within(&folder.join(name))?;
                }
            }
            None if writes && !named && step.spec.area != VerbArea::MaterialGraph => {
                return Err(StudioError::Failed(format!(
                    "{} writes beside the project; save the project first with {TOOL_SAVE_PROJECT}",
                    step.spec.name
                )));
            }
            None => {}
        }
        if writes {
            fs::create_dir_all(&sandbox.0)
                .map_err(|e| StudioError::Failed(format!("{}: {e}", sandbox.0.display())))?;
        }
        Ok(())
    }
}
