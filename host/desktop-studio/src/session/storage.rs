//! Shared by normal Studio saves and automatic recovery copies.
//! An observed project is replaceable only at its observed revision.
use super::{MAX_FILE_BYTES, StudioSessionData};
use foundation::sha256::sha256;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

type Digest = [u8; 32];

#[derive(Default)]
pub(crate) struct Projects(RefCell<BTreeMap<PathBuf, Digest>>);

fn key(path: &Path) -> Result<PathBuf, String> {
    let name = path.file_name().ok_or("Missing project name")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize().map_err(|e| e.to_string())?.join(name))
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

pub(super) fn read(path: &Path) -> Result<String, String> {
    File::open(path)
        .and_then(|f| read_text(&f))
        .map_err(|e| format!("failed to read session {}: {e}", path.display()))
}

impl Projects {
    pub(crate) fn remember(&self, path: PathBuf, digest: Digest) {
        self.0.borrow_mut().insert(path, digest);
    }

    /// Opens a project. Linked material groups resolve from the project's
    /// own folder, so a cold open needs no prior library selection.
    pub(crate) fn open(path: &Path) -> Result<(StudioSessionData, PathBuf, Digest), String> {
        let path = key(path)?;
        let text = read(&path)?;
        let folder = path.parent().ok_or("Missing project folder")?;
        let data = StudioSessionData::from_text_in(&text, folder)?;
        Ok((data, path, sha256(text.as_bytes())))
    }

    pub(crate) fn save(&self, path: &Path, data: &StudioSessionData) -> Result<(), String> {
        prepare(path)?;
        let path = key(path)?;
        let expected = self
            .0
            .borrow()
            .get(&path)
            .copied()
            .map_or(Target::Create, Target::Matching);
        let digest = publish(&path, data, expected)?;
        self.remember(path, digest);
        Ok(())
    }

    /// Save the named project. Only the open project (`current`) may be
    /// replaced, at its observed revision. Any other existing file is refused,
    /// even one this session opened or saved earlier.
    pub(crate) fn save_project(
        &self,
        path: &Path,
        current: Option<&Path>,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        prepare(path)?;
        let path = key(path)?;
        let is_current = current
            .and_then(|current| key(current).ok())
            .is_some_and(|current| current == path);
        let expected = match self.0.borrow().get(&path) {
            Some(digest) if is_current => Target::Matching(*digest),
            _ => Target::Create,
        };
        let digest = publish(&path, data, expected)?;
        self.remember(path, digest);
        Ok(())
    }

    /// Replace a Studio-owned slot (the F6 quicksave) whatever it holds.
    pub(crate) fn save_replacing(
        &self,
        path: &Path,
        data: &StudioSessionData,
    ) -> Result<(), String> {
        prepare(path)?;
        let path = key(path)?;
        let digest = publish(&path, data, Target::Replace)?;
        self.remember(path, digest);
        Ok(())
    }
}

pub(super) fn prepare(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create session dir: {e}"))?;
    }
    Ok(())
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
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let text = data.to_text();
    StudioSessionData::from_text(&text)?;
    let digest = sha256(text.as_bytes());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".tmp.session.{}.{seq}", std::process::id()));
    let mut file = File::create_new(&temp).map_err(|e| format!("stage session: {e}"))?;
    let write = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let commit = || -> io::Result<()> {
        write?;
        match guard {
            // Explicit data-only exports retain their existing replace semantics.
            Target::Replace => fs::rename(&temp, path),
            Target::Create => {
                // Publish a complete file without a check-then-overwrite race.
                fs::hard_link(&temp, path).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        io::Error::new(
                            e.kind(),
                            "refusing to overwrite a file that is not the open project. Open it first or choose another name",
                        )
                    } else {
                        e
                    }
                })?;
                fs::remove_file(&temp)
            }
            Target::Matching(previous) => {
                if !path.symlink_metadata()?.is_file() {
                    return Err(io::Error::other("project changed type"));
                }
                let source = File::open(path)?;
                source
                    .try_lock()
                    .map_err(|e| io::Error::other(format!("project busy: {e}")))?;
                if sha256(read_text(&source)?.as_bytes()) != previous {
                    return Err(io::Error::other(
                        "project changed since open or save. Save a copy instead",
                    ));
                }
                fs::rename(&temp, path)
            }
        }
    };
    commit().map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("failed to save session {}: {e}", path.display())
    })?;
    Ok(digest)
}
