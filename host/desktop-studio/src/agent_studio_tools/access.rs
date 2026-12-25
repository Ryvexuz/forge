//! The caller's output grant and the checks repeated at the point of use.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::bridge_support::is_windows_reserved_name;
use crate::path_requests::{PathRequestKind, normalize_request_path};

use super::{
    Step, StudioError, StudioTools, TOOL_SAVE_PROJECT, VerbScope, denied, invalid,
    uses_material_library, writes_beside_project,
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

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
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

// Windows canonicalization adds a verbatim prefix to local drive paths.
// Match that spelling without canonicalizing an untrusted path to prove
// membership. Other namespaces (UNC, device paths) remain distinct.
pub(crate) fn local_disk(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
        && let Some(disk) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\"))
    {
        return Path::new(disk);
    }
    path
}

/// The folder every studio tool path must stay in: its real path, fixed when
/// the session started, and the spelling `--out` was given in.
#[derive(Debug, Clone)]
pub(crate) struct FilePolicy(PathBuf, PathBuf);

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
        let relative = given
            .strip_prefix(&self.0)
            .or_else(|_| given.strip_prefix(&self.1))
            .unwrap_or(given);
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
        if local_disk(path) == local_disk(&self.0) {
            return Err("path names --out itself".into());
        }
        self.check_folder(path)
    }

    /// The project folder itself may be the grant root.
    pub(crate) fn check_folder(&self, path: &Path) -> Result<(), String> {
        self.refuse_links(path).map_err(super::message)
    }

    /// An artifact descriptor is untrusted, including its "saved_path".
    /// Check both lexical boundaries before the importer stats that path.
    pub(crate) fn check_source(&self, root: &Path, path: &Path) -> Result<(), String> {
        if !local_disk(path).starts_with(local_disk(root)) {
            return Err(format!(
                "{} is outside source root {}",
                path.display(),
                root.display()
            ));
        }
        self.check(path)
    }

    pub(crate) fn check_project(&self, path: &Path) -> Result<(), String> {
        self.check(path)?;
        let mut name = path.file_stem().ok_or("Missing project name")?.to_owned();
        name.push("_artifacts");
        self.refuse_links_within(&path.with_file_name(name))
            .map_err(super::message)
    }

    /// Fails when `path` is not below `--out` or reaches it through a link.
    fn refuse_links(&self, path: &Path) -> Result<(), StudioError> {
        let relative = local_disk(path)
            .strip_prefix(local_disk(&self.0))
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
        let mut pending = vec![folder.to_path_buf()];
        while let Some(dir) = pending.pop() {
            self.refuse_links(&dir)?;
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
        let absolute = |path: &Path| {
            std::path::absolute(path).map_err(|e| denied(format!("--out {}: {e}", path.display())))
        };
        Ok(FilePolicy(absolute(out)?, absolute(&self.named_out)?))
    }

    /// Last checks on the current session, then the output folder. Runs right before each
    /// step, because an earlier step can change the project.
    pub(super) fn prepare(&mut self, step: &Step) -> Result<(), StudioError> {
        let read_only = step.spec.permission_scope == VerbScope::ReadOnly;
        if read_only && step.spec.name == "help" && step.paths.is_empty() {
            // Already authorized and answered from registration metadata only.
            return Ok(());
        }
        let library_query = uses_material_library(step.spec);
        if read_only && step.paths.is_empty() && self.out.is_none() {
            if library_query {
                // The interactive thread's scratch/library selection is never
                // authority for an agent, even for a directory listing.
                return Err(denied("no material library granted to this session"));
            }
            return Ok(());
        }
        let sandbox = self.sandbox()?;
        for path in &step.paths {
            sandbox.check(path).map_err(denied)?;
        }
        let writes = step.spec.permission_scope == VerbScope::WriteOutput;
        let app = self.app();
        app.session_files.policy = Some(sandbox.clone());
        let media = sandbox.clone();
        app.media_import.access = crate::media_import::MediaAccess::new(move |p| media.check(p));
        if app.material_panel.folder().is_none() {
            let initial = sandbox.0.join(LIBRARY_DIR);
            sandbox.refuse_links(&initial)?;
            app.set_material_library_dir(&initial);
        }
        if step.spec.name == "media_footage" {
            let bindings = app
                .media_import
                .bindings(&app.workspace.interactive.media.clips);
            for file in bindings.values() {
                sandbox.check(&file.path).map_err(denied)?;
            }
        }
        if read_only && !library_query {
            return Ok(());
        }
        // Never silently switch a selected library after it becomes a link.
        let library = app.material_library_dir();
        sandbox.refuse_links(&library)?;
        if read_only {
            return Ok(());
        }
        sandbox.refuse_links_within(&library.join("asset_gen"))?;
        match app.project_path() {
            Some(project) => sandbox.check_project(&project).map_err(denied)?,
            None if writes_beside_project(step.spec) => {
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
