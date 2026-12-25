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
fn local_disk(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
        && let Some(disk) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\"))
    {
        return Path::new(disk);
    }
    path
}

/// The folder every studio tool path must stay in.
#[derive(Debug, Clone)]
pub(crate) struct FilePolicy {
    /// The grant as the file system spells it.
    root: PathBuf,
    /// The grant as the caller wrote it. It can be another name for the same
    /// folder, for example with a short Windows name such as `RUNNER~1`.
    given: PathBuf,
}

/// The file system's spelling of `grant`, which the caller trusts. `None` keeps
/// it as written: when a part of it is a link, which every later check must
/// still see and refuse, or when it cannot be looked up.
fn spelled_on_disk(grant: &Path) -> Option<PathBuf> {
    let link = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| is_link(&meta));
    let existing = grant
        .ancestors()
        .find(|path| fs::symlink_metadata(path).is_ok())?;
    if existing.ancestors().any(link) {
        return None;
    }
    let rest = grant.strip_prefix(existing).ok()?;
    let mut spelled = foundation::path::canonicalize(existing).ok()?;
    spelled.extend(rest);
    Some(spelled)
}

impl FilePolicy {
    /// `grant` is absolute. Only the grant is looked up on disk, once; the
    /// paths checked against it are compared as written.
    fn new(grant: PathBuf) -> Self {
        let root = spelled_on_disk(&grant).unwrap_or_else(|| grant.clone());
        Self { root, given: grant }
    }

    /// `path` below the granted folder, under either of its names.
    fn below<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        let path = local_disk(path);
        path.strip_prefix(local_disk(&self.root))
            .or_else(|_| path.strip_prefix(local_disk(&self.given)))
            .ok()
    }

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
            .strip_prefix(&self.root)
            .or_else(|_| given.strip_prefix(&self.given))
            .unwrap_or(given);
        let mut path = self.root.clone();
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
        if path == self.root {
            return Err(denied(format!("path '{shown}' names --out itself")));
        }
        self.refuse_links(&path)?;
        Ok(path)
    }

    /// Recheck the absolute path the caller will actually open. A relative
    /// spelling could be reopened against a different working directory.
    pub(crate) fn check(&self, path: &Path) -> Result<(), String> {
        if self
            .below(path)
            .is_some_and(|rest| rest.as_os_str().is_empty())
        {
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
        // The grant has two names, and the root and the descriptor can each use
        // either one. Compare what is below the grant, as written.
        let inside = matches!(
            (self.below(root), self.below(path)),
            (Some(root), Some(path)) if path.starts_with(root)
        );
        if !inside {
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
        let relative = self
            .below(path)
            .ok_or_else(|| denied(format!("{} is outside --out", path.display())))?;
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
        std::path::absolute(out)
            .map(FilePolicy::new)
            .map_err(|e| denied(format!("--out {}: {e}", out.display())))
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
            let initial = sandbox.root.join(LIBRARY_DIR);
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
            fs::create_dir_all(&sandbox.root)
                .map_err(|e| StudioError::Failed(format!("{}: {e}", sandbox.root.display())))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            // As the system writes it: on Windows this can hold a short name.
            Self(crate::scratch::create_dir(std::env::temp_dir(), "grant"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        // A junction needs no privilege, unlike a symbolic link.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([link, target])
                .status()
                .unwrap()
                .success()
        );
    }

    fn refused(policy: &FilePolicy, path: &Path) {
        assert!(policy.check(path).is_err(), "{} passed", path.display());
    }

    #[test]
    fn both_names_of_the_grant_are_inside_and_nothing_else_is() {
        let scratch = Scratch::new();
        let out = scratch.0.join("out");
        fs::create_dir(&out).unwrap();
        fs::create_dir(scratch.0.join("out2")).unwrap();
        let policy = FilePolicy::new(out.clone());
        let spelled = foundation::path::canonicalize(&out).unwrap();
        for root in [&out, &spelled] {
            policy.check(&root.join("demo.bssession")).unwrap();
            refused(&policy, root);
            refused(&policy, &root.join("..").join("out2").join("x"));
            refused(&policy, &root.join("a").join("..").join("..").join("x"));
        }
        refused(&policy, &scratch.0.join("out2").join("x"));
        refused(&policy, &scratch.0.join("x"));
        for outside in [
            r"\\server\share\x",
            r"\\?\UNC\server\share\x",
            r"\\.\C:\x",
            r"\\.\PhysicalDrive0",
        ] {
            refused(&policy, Path::new(outside));
            assert!(policy.resolve(outside, false).is_err(), "{outside} passed");
        }
        for outside in ["../x", "a/../../x", "."] {
            assert!(policy.resolve(outside, false).is_err(), "{outside} passed");
        }
        assert_eq!(
            policy.resolve("a.txt", false).unwrap(),
            spelled.join("a.txt")
        );
        assert_eq!(
            policy
                .resolve(out.join("a.txt").to_str().unwrap(), false)
                .unwrap(),
            spelled.join("a.txt")
        );
    }

    #[test]
    fn a_source_may_name_the_grant_either_way_but_stays_in_its_root() {
        let scratch = Scratch::new();
        // `..` in the middle gives the grant a second name on every platform.
        fs::create_dir(scratch.0.join("other")).unwrap();
        let out = scratch.0.join("out");
        fs::create_dir(&out).unwrap();
        let given = scratch.0.join("other").join("..").join("out");
        let spelled = foundation::path::canonicalize(&out).unwrap();
        let policy = FilePolicy {
            root: spelled.clone(),
            given: given.clone(),
        };
        for root in [&spelled, &given] {
            for name in [&spelled, &given] {
                let root = root.join("producer");
                policy
                    .check_source(&root, &name.join("producer").join("pixel"))
                    .unwrap();
                for outside in [
                    name.join("pixel"),
                    name.join("producer2").join("pixel"),
                    name.join("producer").join("..").join("pixel"),
                    scratch.0.join("producer").join("pixel"),
                    PathBuf::from(r"\\server\share\pixel"),
                    PathBuf::from(r"\\.\PhysicalDrive0"),
                ] {
                    assert!(
                        policy.check_source(&root, &outside).is_err(),
                        "{} passed",
                        outside.display()
                    );
                }
            }
        }
        // A root outside the grant admits nothing, not even its own files.
        let elsewhere = scratch.0.join("other");
        assert!(
            policy
                .check_source(&elsewhere, &elsewhere.join("pixel"))
                .is_err()
        );
    }

    #[test]
    fn a_grant_that_does_not_exist_yet_is_spelled_from_its_parent() {
        let scratch = Scratch::new();
        let out = scratch.0.join("later").join("out");
        let policy = FilePolicy::new(out.clone());
        let spelled = foundation::path::canonicalize(&scratch.0)
            .unwrap()
            .join("later")
            .join("out");
        policy.check(&out.join("x")).unwrap();
        policy.check(&spelled.join("x")).unwrap();
        refused(&policy, &scratch.0.join("later").join("x"));
    }

    #[test]
    fn links_are_refused_in_the_grant_and_below_it() {
        let scratch = Scratch::new();
        let real = scratch.0.join("real");
        fs::create_dir(&real).unwrap();
        let link = scratch.0.join("link");
        link_dir(&real, &link);

        let through = FilePolicy::new(link.clone());
        refused(&through, &link.join("x"));
        assert!(through.resolve("x", false).is_err());
        // Its target was not granted under that name.
        refused(&through, &real.join("x"));

        let parent = FilePolicy::new(scratch.0.clone());
        parent.check(&real.join("x")).unwrap();
        refused(&parent, &link.join("x"));
    }

    #[cfg(windows)]
    #[test]
    fn a_short_grant_name_admits_the_long_one() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
        }

        let scratch = Scratch::new();
        let out = scratch.0.join("a folder with a long name");
        fs::create_dir(&out).unwrap();
        let wide: Vec<u16> = out.as_os_str().encode_wide().chain([0]).collect();
        let mut buffer = [0u16; 1024];
        // SAFETY: `wide` is NUL terminated and `buffer` has the length passed.
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), 1024) };
        assert!(len > 0 && len < 1024);
        let short = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]));

        let policy = FilePolicy::new(short.clone());
        let long = foundation::path::canonicalize(&out).unwrap();
        policy.check(&long.join("x")).unwrap();
        policy.check(&short.join("x")).unwrap();
        refused(&policy, &scratch.0.join("x"));
    }
}
