//! Shared by normal Studio saves and automatic recovery copies.
//! An observed project is replaceable only at its observed revision.
use super::{MAX_FILE_BYTES, StudioSessionData, archive};
use crate::agent_studio_tools::access::{FilePolicy, local_disk};
use foundation::file_id::FileId;
use foundation::sha256::sha256;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

type Digest = [u8; 32];

const CONFLICT: &str = "refusing to overwrite a file that is not the open project. Open it first or choose another name";
const CHANGED: &str = "project changed since open or save. Save a copy instead";

#[derive(Default)]
pub(crate) struct Projects {
    observed: RefCell<BTreeMap<PathBuf, (Digest, FileId)>>,
    /// Process-local authority belongs to the caller. Never deserialize it.
    pub(crate) policy: Option<FilePolicy>,
}

pub(super) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true; // FILE_ATTRIBUTE_REPARSE_POINT, including junctions.
        }
    }
    meta.is_symlink()
}

/// `folder` with every link in it followed. Parts that do not exist yet are
/// kept as typed. Returns `folder` as given when no link is involved.
///
/// Call this once, on a folder the user or Studio has just named, and keep the
/// result. Everything below refuses links, so a link planted or retargeted
/// later is never followed into another folder.
pub(crate) fn real_folder(folder: &Path) -> PathBuf {
    let Ok(absolute) = std::path::absolute(folder) else {
        return folder.to_owned();
    };
    for existing in absolute.ancestors() {
        // Windows junctions and symlinks are both followed here.
        let Ok(mut real) = existing.canonicalize() else {
            // Missing, dangling or unreadable. The strict checks report it.
            continue;
        };
        if let Ok(rest) = absolute.strip_prefix(existing) {
            real.extend(rest.components());
        }
        let real = local_disk(&real);
        // Keep the typed spelling of a network share: its long Windows form
        // is not accepted as a project or output folder.
        if !on_local_disk(real) || real == absolute {
            break;
        }
        return real.to_owned();
    }
    folder.to_owned()
}

/// [`real_folder`] for the folder that holds `path`. The last name is kept,
/// so a link in its place is still judged by the caller's own rule.
pub(crate) fn real_path(path: &Path) -> PathBuf {
    let Ok(absolute) = std::path::absolute(path) else {
        return path.to_owned();
    };
    let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
        return path.to_owned();
    };
    let real = real_folder(parent);
    if real == parent {
        path.to_owned()
    } else {
        real.join(name)
    }
}

fn on_local_disk(path: &Path) -> bool {
    !cfg!(windows)
        || matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))
        )
}

/// Flush a newly published name, so that a power loss cannot undo a save that
/// was already reported. The file is in place by now, and some file systems
/// cannot flush a folder, so a failure is reported without failing the save.
pub(super) fn sync_folder(folder: &Path) {
    // Windows cannot flush a folder through a read-only handle.
    #[cfg(unix)]
    if let Err(e) = File::open(folder).and_then(|folder| folder.sync_all()) {
        eprintln!("could not flush folder {}: {e}", folder.display());
    }
    #[cfg(not(unix))]
    let _ = folder;
}

fn regular_file(path: &Path) -> io::Result<Option<(FileId, Metadata)>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(Some((FileId::from_path(path)?, meta))),
        Ok(_) => Err(io::Error::other(
            "project must be a regular file, links refused",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_text(file: &File) -> io::Result<String> {
    let mut value = String::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_string(&mut value)?;
    if value.len() > MAX_FILE_BYTES {
        return Err(io::Error::other("project exceeds size limit"));
    }
    Ok(value)
}

/// Keep the approved folder and incumbent fixed across validation and publication.
pub(crate) struct ProjectPath {
    path: PathBuf,
    directory: FileId,
    incumbent: Option<(FileId, Metadata)>,
}

impl ProjectPath {
    /// Keep the checked folder and incumbent across library preflight and save.
    pub(crate) fn for_save(input: &Path, needs_library: bool) -> Result<Self, String> {
        // A new directory cannot already contain the required material groups.
        Self::resolve(input, !needs_library)
    }

    pub(crate) fn key(&self) -> &Path {
        &self.path
    }

    fn resolve(input: &Path, create_parents: bool) -> Result<Self, String> {
        crate::audio_mix::local(input)?;
        let name = input.file_name().ok_or("Missing project name")?;
        let resolve = || -> io::Result<Self> {
            let absolute = std::path::absolute(input)?;
            let mut folder = PathBuf::new();
            // Walk from the root. create_dir_all through an unchecked ancestor
            // could create directories outside the requested project folder.
            let parent = absolute
                .parent()
                .ok_or_else(|| io::Error::other("Missing project folder"))?;
            for component in parent.components() {
                folder.push(component);
                if !matches!(component, Component::Normal(_)) {
                    continue;
                }
                let meta = match folder.symlink_metadata() {
                    Err(e) if create_parents && e.kind() == io::ErrorKind::NotFound => {
                        if let Err(e) = fs::create_dir(&folder)
                            && e.kind() != io::ErrorKind::AlreadyExists
                        {
                            return Err(e);
                        }
                        folder.symlink_metadata()?
                    }
                    result => result?,
                };
                if !meta.is_dir() || is_link(&meta) {
                    return Err(io::Error::other(format!(
                        "project folder must be a directory, links refused: {}",
                        folder.display()
                    )));
                }
            }
            let directory = folder.symlink_metadata()?;
            if !directory.is_dir() || is_link(&directory) {
                return Err(io::Error::other("project folder changed or became a link"));
            }
            let directory_id = FileId::from_path(&folder)?;
            let folder = folder.canonicalize()?;
            crate::audio_mix::local(&folder).map_err(io::Error::other)?;
            if directory_id != FileId::from_path(&folder)? {
                return Err(io::Error::other("project folder changed"));
            }
            let path = folder.join(name);
            Ok(Self {
                directory: directory_id,
                incumbent: regular_file(&path)?,
                path,
            })
        };
        resolve().map_err(|e| format!("invalid session path {}: {e}", input.display()))
    }

    fn folder(&self) -> io::Result<&Path> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("Missing project folder"))?;
        let meta = parent.symlink_metadata()?;
        if !meta.is_dir()
            || is_link(&meta)
            || FileId::from_path(parent)? != self.directory
            || parent.canonicalize()? != parent
        {
            return Err(io::Error::other("project folder changed or became a link"));
        }
        Ok(parent)
    }

    fn check_current(&self) -> io::Result<()> {
        self.folder()?;
        match (&self.incumbent, regular_file(&self.path)?) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err(io::Error::new(io::ErrorKind::AlreadyExists, CONFLICT)),
            (Some((old_id, old)), Some((now_id, now)))
                if old_id == &now_id
                    && old.len() == now.len()
                    && old.modified().ok() == now.modified().ok() =>
            {
                Ok(())
            }
            _ => Err(io::Error::other(CHANGED)),
        }
    }

    fn open(&self) -> io::Result<File> {
        let (previous_id, _) = self.incumbent.as_ref().ok_or(io::ErrorKind::NotFound)?;
        self.check_current()?;
        let source = File::open(&self.path)?;
        let opened = source.metadata()?;
        if !opened.is_file() || FileId::from_file(&source)? != *previous_id {
            return Err(io::Error::other(CHANGED));
        }
        Ok(source)
    }

    fn read(&self) -> Result<String, String> {
        self.open()
            .and_then(|source| read_text(&source))
            .and_then(|text| self.check_current().map(|()| text))
            .map_err(|e| format!("failed to read session {}: {e}", self.path.display()))
    }

    fn check_store(&self, policy: &FilePolicy) -> Result<(), String> {
        if archive::selected(&self.path) {
            policy.check(&self.path.with_file_name("assets"))?;
        }
        Ok(())
    }

    /// Both graph drafts and assigned materials can load groups during parsing.
    fn parse(&self, text: &str) -> Result<StudioSessionData, String> {
        let folder = self.folder().map_err(|e| e.to_string())?;
        if archive::selected(&self.path) {
            return archive::decode(&self.path, text);
        }
        StudioSessionData::from_text_in(text, folder)
    }

    /// Validate against the destination's material library before writing,
    /// including when a package owns the outer publication transaction.
    pub(crate) fn checked_text(&self, data: &StudioSessionData) -> Result<String, String> {
        self.check_current().map_err(|e| e.to_string())?;
        let text = if archive::selected(&self.path) {
            archive::encode(&self.path, data)?
        } else {
            data.to_text()
        };
        self.parse(&text)?;
        self.check_current().map_err(|e| e.to_string())?;
        Ok(text)
    }

    fn publish(&self, data: &StudioSessionData, guard: Target) -> Result<Digest, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        match (&guard, &self.incumbent) {
            (Target::Create, Some(_)) => return Err(CONFLICT.into()),
            (Target::Matching(_), None) => return Err(CHANGED.into()),
            _ => {}
        }
        let text = self.checked_text(data)?;
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = self
            .path
            .with_file_name(format!(".tmp.session.{}.{seq}", std::process::id()));
        let mut staged = File::create_new(&temp).map_err(|e| format!("stage session: {e}"))?;
        let exclusive = matches!(guard, Target::Create);
        let result = self.commit(&temp, &mut staged, text.as_bytes(), guard);
        // A successful hard link has already committed the complete project.
        // Never clean up a different file substituted at the staging path.
        if (result.is_err() || exclusive)
            && self.folder().is_ok()
            && still_staged(&temp, &staged).unwrap_or(false)
        {
            drop(staged);
            if let Err(e) = fs::remove_file(&temp) {
                eprintln!(
                    "failed to clean up session staging file {}: {e}",
                    temp.display()
                );
            }
        }
        result.map_err(|e| format!("failed to save session {}: {e}", self.path.display()))?;
        Ok(sha256(text.as_bytes()))
    }

    fn commit(
        &self,
        temp: &Path,
        staged: &mut File,
        bytes: &[u8],
        guard: Target,
    ) -> io::Result<()> {
        staged.write_all(bytes)?;
        staged.sync_all()?;
        let _locked = if let Target::Matching(previous) = guard {
            let source = self.open()?;
            source
                .try_lock()
                .map_err(|e| io::Error::other(format!("project busy: {e}")))?;
            if sha256(read_text(&source)?.as_bytes()) != previous {
                return Err(io::Error::other(CHANGED));
            }
            Some(source)
        } else {
            None
        };
        // The pathname may now refer to a new file even if the locked handle
        // still has exactly the contents we opened. Keep the lock through rename.
        if !still_staged(temp, staged)? {
            return Err(io::Error::other("session staging file changed"));
        }
        self.check_current()?;
        // Explicit replacement (including first use of Studio's quicksave
        // slot) is supported on volumes without hard links. Only create-only
        // requests require a no-clobber operation after the final check.
        if !matches!(guard, Target::Create) {
            fs::rename(temp, &self.path)?;
            self.sync_folder();
            return Ok(());
        }
        // Do not fall back to a truncating copy or expose a partially filled
        // project when the destination filesystem cannot publish exclusively.
        fs::hard_link(temp, &self.path).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(e.kind(), CONFLICT)
            } else {
                io::Error::new(e.kind(), format!(
                    "cannot create project exclusively (hard link failed: {e}). Choose a folder that supports hard links"
                ))
            }
        })?;
        self.sync_folder();
        Ok(())
    }

    fn sync_folder(&self) {
        if let Some(parent) = self.path.parent() {
            sync_folder(parent);
        }
    }
}

fn still_staged(temp: &Path, staged: &File) -> io::Result<bool> {
    let opened = FileId::from_file(staged)?;
    Ok(regular_file(temp)?.is_some_and(|(id, _)| opened == id))
}

pub(super) fn read(path: &Path) -> Result<String, String> {
    ProjectPath::resolve(path, false)?.read()
}

impl Projects {
    pub(crate) fn remember(&self, path: PathBuf, digest: Digest) {
        let mut observed = self.observed.borrow_mut();
        if self
            .policy
            .as_ref()
            .is_none_or(|policy| policy.check(&path).is_ok())
            && let Ok(Some((id, _))) = regular_file(&path)
        {
            observed.insert(path, (digest, id));
        } else {
            observed.remove(&path);
        }
    }

    /// Opens a project. Linked material groups resolve from the project's
    /// own folder, so a cold open needs no prior library selection.
    pub(crate) fn open(path: &Path) -> Result<(StudioSessionData, PathBuf, Digest), String> {
        Self::open_with_policy(path, None)
    }

    pub(crate) fn open_with_policy(
        path: &Path,
        policy: Option<&FilePolicy>,
    ) -> Result<(StudioSessionData, PathBuf, Digest), String> {
        if let Some(policy) = policy {
            policy.check(path)?;
        }
        let project = ProjectPath::resolve(path, false)?;
        if let Some(policy) = policy {
            policy.check_project(&project.path)?;
        }
        let text = project.read()?;
        // Parsing can already resolve a draft or assigned .bsg group.
        if let Some(policy) = policy {
            policy.check(&project.path)?;
            project.check_store(policy)?;
        }
        let mut data = project.parse(&text)?;
        // A named file replaces the previous project's terrain even if the
        // returned snapshot is later applied directly in another workspace.
        data.project_origin = true;
        project.check_current().map_err(|e| e.to_string())?;
        Ok((data, project.path, sha256(text.as_bytes())))
    }

    fn save_observed(
        &self,
        project: ProjectPath,
        data: &StudioSessionData,
        may_replace: bool,
    ) -> Result<(), String> {
        if let Some(policy) = &self.policy {
            policy.check(&project.path)?;
            project.check_store(policy)?;
        }
        let expected = match self.observed.borrow().get(&project.path) {
            Some((digest, previous)) if may_replace => {
                if !project
                    .incumbent
                    .as_ref()
                    .is_some_and(|(now_id, _)| previous == now_id)
                {
                    return Err(CHANGED.into());
                }
                Target::Matching(*digest)
            }
            _ => Target::Create,
        };
        let digest = project.publish(data, expected)?;
        self.remember(project.path, digest);
        Ok(())
    }

    pub(crate) fn save(
        &self,
        project: ProjectPath,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        self.save_observed(project, data, true)
    }

    /// Save the named project. Only the open project (`current`) may be
    /// replaced, at its observed revision. Any other existing file is refused,
    /// even one this session opened or saved earlier.
    pub(crate) fn save_project(
        &self,
        project: ProjectPath,
        current: Option<&Path>,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        let is_current = current
            .and_then(|current| ProjectPath::resolve(current, false).ok())
            .is_some_and(|current| current.path == project.path);
        self.save_observed(project, data, is_current)
    }

    /// Replace a Studio-owned slot or a regular file the user selected for overwrite.
    pub(crate) fn save_replacing(
        &self,
        project: ProjectPath,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        if let Some(policy) = &self.policy {
            policy.check(&project.path)?;
            project.check_store(policy)?;
        }
        let digest = project.publish(data, Target::Replace)?;
        self.remember(project.path, digest);
        Ok(())
    }
}

pub(super) fn prepare(path: &Path) -> Result<(), String> {
    ProjectPath::resolve(path, true).map(|_| ())
}

pub(super) enum Target {
    Replace,
    Create,
    Matching(Digest),
}

pub(super) fn publish(
    path: &Path,
    data: &StudioSessionData,
    guard: Target,
) -> Result<Digest, String> {
    ProjectPath::resolve(path, false)?.publish(data, guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "session-commit",
        )
        .canonicalize()
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_named_path_has_the_links_above_it_followed() {
        let folder = scratch();
        fs::create_dir(folder.join("real")).unwrap();
        std::os::unix::fs::symlink(folder.join("real"), folder.join("via")).unwrap();
        std::os::unix::fs::symlink(folder.join("nowhere"), folder.join("dangling")).unwrap();
        std::os::unix::fs::symlink(folder.join("real"), folder.join("real/last")).unwrap();

        // Missing folders stay as typed below the real one. The last name is
        // never followed.
        assert_eq!(
            real_path(&folder.join("via/new/file")),
            folder.join("real/new/file")
        );
        assert_eq!(
            real_path(&folder.join("via/last")),
            folder.join("real/last")
        );
        // Without a link the caller's own spelling is kept.
        for typed in [folder.join("real/file"), PathBuf::from("relative/file")] {
            assert_eq!(real_path(&typed), typed);
        }
        // A dangling link is not resolved, so the strict walk refuses it.
        let dangling = folder.join("dangling/file");
        assert_eq!(real_path(&dangling), dangling);
        assert!(ProjectPath::resolve(&real_path(&dangling), true).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn explicit_replace_renames_its_stage_even_for_a_new_slot() {
        let folder = scratch();
        let path = folder.join("slot");
        let stage = folder.join("stage");
        for payload in [b"first", b"again"] {
            let project = ProjectPath::resolve(&path, false).unwrap();
            let mut file = File::create_new(&stage).unwrap();
            project
                .commit(&stage, &mut file, payload, Target::Replace)
                .unwrap();
            assert!(!stage.exists());
            assert_eq!(fs::read(&path).unwrap(), payload);
        }
        let vacant = folder.join("other");
        let project = ProjectPath::resolve(&vacant, false).unwrap();
        let mut file = File::create_new(&stage).unwrap();
        fs::write(&vacant, b"unexpected incumbent").unwrap();
        assert!(
            project
                .commit(&stage, &mut file, b"ours", Target::Replace)
                .is_err()
        );
        assert_eq!(fs::read(vacant).unwrap(), b"unexpected incumbent");
        drop(file);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn late_create_and_staging_substitution_leave_other_files_untouched() {
        let folder = scratch();
        let path = folder.join("target");
        let stage = folder.join("stage");
        let project = ProjectPath::resolve(&path, false).unwrap();
        let mut file = File::create_new(&stage).unwrap();
        fs::write(&path, "other writer").unwrap();
        let error = project
            .commit(&stage, &mut file, b"ours", Target::Create)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"other writer");

        let project = ProjectPath::resolve(&path, false).unwrap();
        fs::rename(&stage, folder.join("moved")).unwrap();
        fs::write(&stage, "unrelated").unwrap();
        let error = project
            .commit(&stage, &mut file, b"new", Target::Replace)
            .unwrap_err();
        assert!(
            error.to_string().contains("staging file changed"),
            "{error}"
        );
        assert!(!still_staged(&stage, &file).unwrap());
        assert_eq!(fs::read(&stage).unwrap(), b"unrelated");
        assert_eq!(fs::read(&path).unwrap(), b"other writer");
        drop(file);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_redirected_folder_is_rejected_before_parsing() {
        let root = scratch();
        let folder = root.join("approved");
        let outside = root.join("outside");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&outside).unwrap();
        let project = ProjectPath::resolve(&folder.join("target"), false).unwrap();
        fs::rename(&folder, root.join("moved")).unwrap();
        std::os::unix::fs::symlink(&outside, &folder).unwrap();
        let error = project.parse("malformed session").unwrap_err();
        assert!(error.contains("folder changed"), "{error}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_volume_does_not_publish_or_truncate() {
        let folder = scratch();
        let path = folder.join("target");
        let full = Path::new("/dev/full");
        let mut sink = File::options().write(true).open(full).unwrap();
        let project = ProjectPath::resolve(&path, false).unwrap();
        let error = project
            .commit(full, &mut sink, b"new", Target::Create)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(!path.exists());
        fs::write(&path, "saved project").unwrap();
        let project = ProjectPath::resolve(&path, false).unwrap();
        let error = project
            .commit(full, &mut sink, b"new", Target::Replace)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read(&path).unwrap(), b"saved project");
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unavailable_hard_link_fails_explicitly_without_a_partial_project() {
        use std::os::unix::fs::MetadataExt;
        let folder = scratch();
        let path = folder.join("target");
        let project = ProjectPath::resolve(&path, false).unwrap();
        // A real cross-device link exercises the failure path without requiring
        // a dedicated FAT volume or replacing the filesystem operation.
        let other = [Path::new("/dev/shm"), Path::new("/tmp")]
            .into_iter()
            .find(|dir| {
                dir.metadata()
                    .is_ok_and(|m| m.dev() != folder.metadata().unwrap().dev())
            })
            .expect("a separate temporary filesystem");
        let staging = crate::scratch::create_dir(other, "session-stage");
        let temp = staging.join("file");
        let mut file = File::create_new(&temp).unwrap();
        let error = project
            .commit(&temp, &mut file, b"complete", Target::Create)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        assert!(
            error
                .to_string()
                .contains("cannot create project exclusively"),
            "{error}"
        );
        assert!(!path.exists());
        assert_eq!(fs::read(&temp).unwrap(), b"complete");
        drop(file);
        fs::remove_dir_all(staging).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn equal_creation_times_do_not_alias_replaced_stage_or_project() {
        use std::os::windows::fs::FileTimesExt;
        use std::time::{Duration, SystemTime};

        let folder = scratch();
        let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let times = fs::FileTimes::new()
            .set_created(stamp)
            .set_modified(stamp)
            .set_accessed(stamp);

        let target = folder.join("target");
        let stage = folder.join("stage");
        let moved = folder.join("moved");
        let payload = b"same bytes!";

        let mut original = File::create_new(&target).unwrap();
        original.write_all(payload).unwrap();
        original.set_times(times).unwrap();
        drop(original);

        let projects = Projects::default();
        projects.remember(target.clone(), sha256(payload));

        fs::rename(&target, &moved).unwrap();
        let mut substitute = File::create_new(&target).unwrap();
        substitute.write_all(payload).unwrap();
        substitute.set_times(times).unwrap();
        drop(substitute);

        let project = ProjectPath::resolve(&target, false).unwrap();
        let err = projects
            .save(project, &StudioSessionData::default())
            .unwrap_err();
        assert!(err.contains(CHANGED), "{err}");
        assert_eq!(fs::read(&target).unwrap(), payload);

        let mut staged = File::create_new(&stage).unwrap();
        staged.write_all(payload).unwrap();
        staged.set_times(times).unwrap();
        fs::rename(&stage, folder.join("old-stage")).unwrap();
        let mut replaced_stage = File::create_new(&stage).unwrap();
        replaced_stage.write_all(payload).unwrap();
        replaced_stage.set_times(times).unwrap();
        drop(replaced_stage);

        assert!(!still_staged(&stage, &staged).unwrap());
        let project = ProjectPath::resolve(&target, false).unwrap();
        let err = project
            .commit(&stage, &mut staged, b"new", Target::Replace)
            .unwrap_err();
        assert!(err.to_string().contains("staging file changed"), "{err}");
        assert_eq!(fs::read(&stage).unwrap(), payload);
        drop(staged);
        fs::remove_dir_all(folder).unwrap();
    }
}
