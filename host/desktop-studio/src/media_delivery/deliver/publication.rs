//! Publish verified files in their destination directories. Retire an old
//! manifest first, install the new one last, and never remove a recovery copy
//! on a failed restore. The files may live on different filesystems.
use super::{
    DELIVERY_STAGING_SUFFIX, DeliveryError, DeliveryPhase, NEXT_DELIVER_STAGE, STAGING_ATTEMPTS,
    is_link, sha256_file, sha256_file_cancellable, validate_output_path,
};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

type Result<T> = std::result::Result<T, DeliveryError>;

fn io(path: &Path, error: impl std::fmt::Display) -> DeliveryError {
    DeliveryError::Io(format!("{}: {error}", path.display()))
}

fn check_cancel(token: &AtomicBool, frames_rendered: u64) -> Result<()> {
    if token.load(Ordering::Acquire) {
        return Err(DeliveryError::Cancelled {
            phase: DeliveryPhase::VerifyManifest,
            frames_rendered,
        });
    }
    Ok(())
}

#[derive(Clone)]
struct Entry {
    id: foundation::file_id::FileId,
    meta: Metadata,
}

impl Entry {
    fn from_path(path: &Path, meta: Metadata) -> Result<Self> {
        let id = foundation::file_id::FileId::from_path(path).map_err(|e| io(path, e))?;
        Ok(Self { id, meta })
    }

    fn from_file(path: &Path, file: &File) -> Result<Self> {
        let meta = file.metadata().map_err(|e| io(path, e))?;
        let id = foundation::file_id::FileId::from_file(file).map_err(|e| io(path, e))?;
        Ok(Self { id, meta })
    }
}

fn same_object(old: &Entry, now: &Entry) -> bool {
    old.id == now.id
}

fn same_revision(old: &Entry, now: &Entry) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (old.meta.ctime(), old.meta.ctime_nsec()) != (now.meta.ctime(), now.meta.ctime_nsec()) {
            return false;
        }
    }
    same_after_move(old, now)
}

fn same_after_move(old: &Entry, now: &Entry) -> bool {
    same_object(old, now)
        && old.meta.len() == now.meta.len()
        && matches!((old.meta.modified(), now.meta.modified()), (Ok(a), Ok(b)) if a == b)
}

fn same_name(a: &Path, b: &Path) -> bool {
    a == b
        || cfg!(windows) && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

pub(super) fn conflict(a: &Path, b: &Path) -> bool {
    if let (Ok(first), Ok(second)) = (
        foundation::file_id::FileId::from_path(a),
        foundation::file_id::FileId::from_path(b),
    ) && first == second
    {
        return true;
    }
    same_name(a, b)
}

fn inspect(path: &Path) -> Result<Option<Entry>> {
    validate_output_path(path)?;
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !is_link(&m) => Ok(Some(Entry::from_path(path, m)?)),
        Ok(_) => Err(io(path, "expected a regular file")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path, e)),
    }
}

/// Storage without hard-link support still gets the original rename semantics.
/// Recheck both ends after the failed link. As with any path-based rename,
/// another process can race the final check on these filesystems.
fn checked_rename(source: &Path, dest: &Path, expected: &Entry) -> Result<()> {
    if !inspect(source)?.is_some_and(|m| same_revision(expected, &m)) {
        return Err(io(source, "move source changed"));
    }
    if inspect(dest)?.is_some() {
        return Err(io(dest, "move destination occupied"));
    }
    fs::rename(source, dest).map_err(|e| io(dest, e))
}

/// Backups, installs and restores all expect an empty destination. Use an
/// exclusive directory entry creation wherever the filesystem supports it.
fn move_new(source: &Path, dest: &Path, expected: &Entry) -> Result<()> {
    if !inspect(source)?.is_some_and(|m| same_revision(expected, &m)) {
        return Err(io(source, "move source changed"));
    }
    if let Err(e) = fs::hard_link(source, dest) {
        if e.kind() == ErrorKind::AlreadyExists {
            return Err(io(dest, e));
        }
        return checked_rename(source, dest, expected);
    }
    // Linking updates ctime on Unix. Only unlink a name if the same original
    // is still present under both names. Otherwise retain the recovery path.
    let both_names = || {
        for path in [source, dest] {
            if !inspect(path)?.is_some_and(|m| same_after_move(expected, &m)) {
                return Err(io(path, "delivery file changed during move"));
            }
        }
        Ok(())
    };
    both_names().map_err(|e| io(dest, format!("check linked delivery file: {e}")))?;
    if let Err(e) = fs::remove_file(source) {
        if both_names().is_err() || fs::remove_file(dest).is_err() {
            return Err(io(
                dest,
                format!(
                    "retained link after failing to unlink {}: {e}",
                    source.display()
                ),
            ));
        }
        return Err(io(source, e));
    }
    Ok(())
}

fn directory(path: &Path) -> Result<Entry> {
    let m = fs::symlink_metadata(path).map_err(|e| io(path, e))?;
    if !m.is_dir() || is_link(&m) {
        return Err(io(path, "expected a real directory"));
    }
    Entry::from_path(path, m)
}

/// The destination as observed before rendering, including absence.
pub(super) struct Target {
    path: PathBuf,
    role: &'static str,
    parent: Entry,
    original: Option<Entry>,
}

impl Target {
    pub(super) fn capture(path: &Path, role: &'static str) -> Result<Self> {
        let original = inspect(path)?;
        let parent = directory(path.parent().ok_or_else(|| io(path, "missing parent"))?)?;
        Ok(Self {
            path: path.to_owned(),
            role,
            parent,
            original,
        })
    }

    fn check_parent(&self) -> Result<()> {
        let path = self.path.parent().expect("validated parent");
        if !same_object(&self.parent, &directory(path)?) {
            return Err(io(path, "delivery directory changed"));
        }
        Ok(())
    }

    fn check(&self, expected: Option<&Entry>) -> Result<()> {
        self.check_parent()?;
        match (expected, inspect(&self.path)?) {
            (Some(old), Some(now)) if same_revision(old, &now) => Ok(()),
            (None, None) => Ok(()),
            _ => Err(io(&self.path, "delivery destination changed")),
        }
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let id = NEXT_DELIVER_STAGE.fetch_add(1, Ordering::Relaxed);
        self.path.with_file_name(format!(
            ".forge-deliver-{}-{id}-{}{suffix}{DELIVERY_STAGING_SUFFIX}",
            std::process::id(),
            self.role
        ))
    }

    pub(super) fn reserve(self, names: &[&Path]) -> Result<Staged> {
        self.check(self.original.as_ref())?;
        for _ in 0..STAGING_ATTEMPTS {
            let path = self.sibling("");
            if names.iter().any(|name| same_name(name, &path)) {
                continue;
            }
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    let revision = Entry::from_file(&path, &file)?;
                    return Ok(Staged {
                        target: self,
                        path,
                        handle: Some(file),
                        revision,
                        digest: None,
                        backup: None,
                        installed: false,
                    });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(&path, e)),
            }
        }
        Err(io(&self.path, "no free delivery staging file name"))
    }

    pub(super) fn stage_bytes(
        self,
        names: &[&Path],
        bytes: &[u8],
        token: &AtomicBool,
        frames: u64,
    ) -> Result<Staged> {
        check_cancel(token, frames)?;
        let mut stage = self.reserve(names)?;
        let mut file = stage.writer()?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| io(&stage.path, e))?;
        drop(file);
        stage.verify(Some(&foundation::sha256::sha256_hex(bytes)), token, frames)?;
        Ok(stage)
    }
}

pub(super) struct Staged {
    target: Target,
    pub(super) path: PathBuf,
    handle: Option<File>,
    revision: Entry,
    digest: Option<String>,
    backup: Option<Backup>,
    installed: bool,
}

impl Staged {
    pub(super) fn writer(&self) -> Result<File> {
        self.handle
            .as_ref()
            .expect("reserved staging file")
            .try_clone()
            .map_err(|e| io(&self.path, e))
    }

    fn owned(&self, path: &Path) -> Result<Entry> {
        self.target.check_parent()?;
        let current = inspect(path)?
            .filter(|m| same_object(&self.revision, m))
            .ok_or_else(|| io(path, "delivery file disappeared or was replaced"))?;
        if let Some(handle) = &self.handle
            && !same_revision(&Entry::from_file(path, handle)?, &current)
        {
            return Err(io(path, "delivery name no longer matches the open file"));
        }
        Ok(current)
    }

    /// The sink publishes its own muxed file over our empty reservation.
    pub(super) fn release_reservation(&mut self) -> Result<()> {
        if !same_revision(&self.revision, &self.owned(&self.path)?) {
            return Err(io(&self.path, "movie reservation changed"));
        }
        self.handle = None;
        Ok(())
    }

    pub(super) fn adopt_movie(&mut self, expected_bytes: u64) -> Result<()> {
        self.target.check_parent()?;
        let current = inspect(&self.path)?.ok_or_else(|| io(&self.path, "missing muxed movie"))?;
        let file = File::open(&self.path).map_err(|e| io(&self.path, e))?;
        if current.meta.len() != expected_bytes
            || !same_revision(&current, &Entry::from_file(&self.path, &file)?)
        {
            return Err(DeliveryError::Verification("muxed movie changed".into()));
        }
        self.revision = current;
        self.handle = Some(file);
        Ok(())
    }

    pub(super) fn verify(
        &mut self,
        expected: Option<&str>,
        token: &AtomicBool,
        frames: u64,
    ) -> Result<(u64, String)> {
        check_cancel(token, frames)?;
        let before = self.owned(&self.path)?;
        let (bytes, digest) = sha256_file_cancellable(&self.path, token, frames)?;
        if bytes == 0
            || bytes != before.meta.len()
            || !same_revision(&before, &self.owned(&self.path)?)
            || expected.map_or_else(
                || !same_revision(&self.revision, &before),
                |value| value != digest,
            )
        {
            return Err(DeliveryError::Verification(format!(
                "staged {} changed: {}",
                self.target.role,
                self.path.display()
            )));
        }
        self.revision = before;
        self.digest = Some(digest.clone());
        Ok((bytes, digest))
    }

    fn check_verified(&self) -> Result<()> {
        let path = if self.installed {
            &self.target.path
        } else {
            &self.path
        };
        if self.digest.is_none() || !same_revision(&self.revision, &self.owned(path)?) {
            return Err(io(path, "verified delivery file changed"));
        }
        Ok(())
    }

    fn install(
        &mut self,
        token: &AtomicBool,
        frames: u64,
        single: bool,
        observe: &mut Observe<'_>,
    ) -> Result<()> {
        self.check_verified()?;
        self.target.check(if single {
            self.target.original.as_ref()
        } else {
            None
        })?;
        observe(Boundary::Install, self);
        check_cancel(token, frames)?;
        if single && self.target.original.is_some() {
            // The standalone rename bypasses move_new's source check. Recheck
            // both names before replacing the incumbent in one atomic move.
            self.check_verified()?;
            self.target.check(self.target.original.as_ref())?;
            fs::rename(&self.path, &self.target.path).map_err(|e| io(&self.target.path, e))?;
        } else {
            move_new(&self.path, &self.target.path, &self.revision)?;
        }
        self.installed = true;
        // A rename may change ctime. Refresh from the same open object rather
        // than an unrelated replacement at the destination.
        if !single {
            let file = self.handle.as_ref().expect("verified stage");
            let moved = Entry::from_file(&self.target.path, file)?;
            if moved.meta.len() != self.revision.meta.len()
                || moved.meta.modified().ok() != self.revision.meta.modified().ok()
            {
                return Err(io(&self.target.path, "file changed during install"));
            }
            self.revision = moved;
            self.check_verified()?;
        }
        Ok(())
    }

    fn remove_install(&mut self) -> Result<()> {
        let destination = &self.target.path;
        self.target.check_parent()?;
        if inspect(destination)?.is_none() {
            return Ok(());
        }
        self.check_verified()?;
        let (_, digest) = sha256_file(destination)?;
        if self.digest.as_ref() != Some(&digest) {
            return Err(io(destination, "cannot undo a changed output"));
        }
        self.check_verified()?;
        self.handle = None;
        fs::remove_file(destination).map_err(|e| io(destination, e))
    }
}

/// Keep the exact original leaf name in a newly created sibling directory.
/// An interrupted process leaves identifiable originals, even when the three
/// destinations have different parents. Drop never recursively deletes it.
struct Backup {
    folder: PathBuf,
    identity: Entry,
    path: PathBuf,
    revision: Entry,
}

impl Backup {
    fn create(target: &Target, original: &Entry, names: &[PathBuf]) -> Result<Self> {
        for _ in 0..STAGING_ATTEMPTS {
            let folder = target.sibling("-previous");
            if names.iter().any(|name| same_name(name, &folder)) {
                continue;
            }
            match fs::create_dir(&folder) {
                Ok(()) => {
                    return Ok(Self {
                        identity: directory(&folder)?,
                        path: folder.join(target.path.file_name().expect("validated destination")),
                        folder,
                        revision: original.clone(),
                    });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io(&folder, e)),
            }
        }
        Err(io(&target.path, "no free delivery backup directory"))
    }

    fn check_folder(&self) -> Result<()> {
        if !same_object(&self.identity, &directory(&self.folder)?) {
            return Err(io(&self.folder, "backup directory changed"));
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        self.check_folder()?;
        if !inspect(&self.path)?.is_some_and(|m| same_revision(&self.revision, &m)) {
            return Err(io(&self.path, "backup disappeared or changed"));
        }
        Ok(())
    }

    fn restore(&self, file: &Staged, observe: &mut Observe<'_>) -> Result<()> {
        self.check()?;
        file.target.check(None)?;
        observe(Boundary::RestoreMove, file);
        move_new(&self.path, &file.target.path, &self.revision)
    }

    fn discard(&self) -> Result<()> {
        self.check()?;
        fs::remove_file(&self.path).map_err(|e| io(&self.path, e))
    }
}

impl Drop for Backup {
    fn drop(&mut self) {
        if self.check_folder().is_ok() && validate_output_path(&self.path).is_ok() {
            // Only succeeds for an empty directory. A blocked restoration or
            // a foreign file must leave the recovery directory intact.
            let _ = fs::remove_dir(&self.folder);
        }
    }
}

impl Staged {
    fn back_up(&mut self, names: &[PathBuf], token: &AtomicBool, frames: u64) -> Result<()> {
        let Some(original) = self.target.original.as_ref() else {
            return self.target.check(None);
        };
        self.target.check(Some(original))?;
        let backup = Backup::create(&self.target, original, names)?;
        backup.check_folder()?;
        if inspect(&backup.path)?.is_some() {
            return Err(io(&backup.path, "backup path occupied"));
        }
        self.target.check(Some(original))?;
        check_cancel(token, frames)?;
        move_new(&self.target.path, &backup.path, original)?;
        // Register the move before the first fallible operation, then account
        // for ctime changing on rename before any install can begin.
        let backup = self.backup.insert(backup);
        let moved = inspect(&backup.path)?.ok_or_else(|| io(&backup.path, "missing backup"))?;
        if !same_after_move(original, &moved) {
            return Err(io(&backup.path, "original changed while moving it"));
        }
        backup.revision = moved;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    Backup,
    Install,
    Installed,
    Restore,
    RestoreMove,
}

type Observe<'a> = dyn FnMut(Boundary, &Staged) + 'a;

struct Publication {
    files: Vec<Staged>,
    active: bool,
}

impl Publication {
    fn install(
        &mut self,
        token: &AtomicBool,
        frames: u64,
        observe: &mut Observe<'_>,
    ) -> Result<()> {
        let names: Vec<_> = self.files.iter().map(|f| f.target.path.clone()).collect();
        for file in &self.files {
            check_cancel(token, frames)?;
            file.target.check(file.target.original.as_ref())?;
            file.check_verified()?;
        }
        // The manifest advertises the set. Take it down first and put it
        // back only after both content files have reached their final names.
        for file in self.files.iter_mut().rev() {
            observe(Boundary::Backup, file);
            file.back_up(&names, token, frames)?;
        }
        for index in 0..self.files.len() {
            let (installed, pending) = self.files.split_at_mut(index);
            for earlier in installed {
                earlier.check_verified()?;
            }
            let file = &mut pending[0];
            file.install(token, frames, false, observe)?;
            observe(Boundary::Installed, file);
            check_cancel(token, frames)?;
        }
        for file in &self.files {
            file.check_verified()?;
        }
        check_cancel(token, frames)
    }

    fn rollback(&mut self, observe: &mut Observe<'_>) -> Vec<String> {
        let mut problems = Vec::new();
        for file in self.files.iter_mut().rev() {
            if file.installed
                && let Err(e) = file.remove_install()
            {
                problems.push(format!("undo failed: {e}"));
            }
        }
        for file in &self.files {
            let Some(backup) = &file.backup else { continue };
            if file.target.role == "manifest" && !problems.is_empty() {
                problems.push(format!(
                    "previous manifest retained at {}",
                    backup.path.display()
                ));
                continue;
            }
            observe(Boundary::Restore, file);
            if let Err(e) = backup.restore(file, observe) {
                problems.push(format!(
                    "restore failed: {e}. Recovery backup: {}",
                    backup.path.display()
                ));
            }
        }
        self.active = false;
        problems
    }

    fn commit(mut self, token: &AtomicBool, frames: u64, observe: &mut Observe<'_>) -> Result<()> {
        if let Err(failure) = self.install(token, frames, observe) {
            let problems = self.rollback(observe);
            return if problems.is_empty() {
                Err(failure)
            } else {
                Err(DeliveryError::Io(format!(
                    "{failure}. {}",
                    problems.join(". ")
                )))
            };
        }
        self.active = false;
        // Publication has succeeded. A cleanup failure must not turn that
        // committed result into a retry that overwrites good outputs.
        for file in &self.files {
            if let Some(backup) = &file.backup
                && let Err(error) = backup.discard()
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "delivery committed, backup cleanup failed: {error}"
                );
            }
        }
        Ok(())
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        if self.active {
            for issue in self.rollback(&mut |_, _| {}) {
                let _ = writeln!(std::io::stderr(), "interrupted delivery: {issue}");
            }
        }
    }
}

pub(super) fn publish(mut files: Vec<Staged>, token: &AtomicBool, frames: u64) -> Result<()> {
    if let [file] = files.as_mut_slice() {
        // Preserve the single visibility change for a standalone manifest/movie.
        return file.install(token, frames, true, &mut |_, _| {});
    }
    Publication {
        files,
        active: true,
    }
    .commit(token, frames, &mut |_, _| {})
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.installed && self.owned(&self.path).is_ok() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundation::path::Canonical as _;

    const ROLES: [&str; 3] = ["movie", "wav", "manifest"];

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Scratch {
        fn new(previous: bool) -> Self {
            let path = std::env::temp_dir().join(format!(
                "movie-set-{}-{}",
                std::process::id(),
                NEXT_DELIVER_STAGE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            let path = path.canonical().unwrap();
            if previous {
                for role in ROLES {
                    fs::write(path.join(role), format!("old {role}")).unwrap();
                }
            }
            Self(path)
        }

        fn stage(&self) -> Publication {
            let names = ROLES.map(|role| self.0.join(role));
            let paths: Vec<_> = names.iter().map(PathBuf::as_path).collect();
            let files = ROLES
                .into_iter()
                .zip(paths.iter())
                .map(|(role, path)| {
                    Target::capture(path, role)
                        .unwrap()
                        .stage_bytes(
                            &paths,
                            format!("new {role}").as_bytes(),
                            &AtomicBool::new(false),
                            2,
                        )
                        .unwrap()
                })
                .collect();
            Publication {
                files,
                active: true,
            }
        }

        fn assert_set(&self, generation: &str) {
            let contents: Vec<_> = fs::read_dir(&self.0).unwrap().collect();
            if generation.is_empty() {
                assert!(contents.is_empty(), "{contents:?}");
                return;
            }
            assert_eq!(contents.len(), ROLES.len(), "{contents:?}");
            for role in ROLES {
                assert_eq!(
                    fs::read_to_string(self.0.join(role)).unwrap(),
                    format!("{generation} {role}")
                );
            }
        }

        fn retry(&self) {
            self.stage()
                .commit(&AtomicBool::new(false), 2, &mut |_, _| {})
                .unwrap();
            self.assert_set("new");
        }
    }

    #[test]
    fn no_clobber_includes_private_backups_and_the_rename_fallback() {
        let dir = Scratch::new(true);
        let source = dir.0.join("movie");
        let target = Target::capture(&source, "movie").unwrap();
        let original = target.original.as_ref().unwrap();
        let backup = Backup::create(&target, original, &[]).unwrap();
        fs::write(&backup.path, b"another writer").unwrap();
        assert!(move_new(&source, &backup.path, original).is_err());
        assert!(checked_rename(&source, &backup.path, original).is_err());
        assert_eq!(fs::read(&backup.path).unwrap(), b"another writer");
        assert_eq!(fs::read(&source).unwrap(), b"old movie");
        fs::remove_file(&backup.path).unwrap();
        checked_rename(&source, &backup.path, original).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&backup.path).unwrap(), b"old movie");
    }

    #[test]
    fn an_ordinary_file_arriving_after_each_install_check_wins() {
        for role in ROLES {
            let dir = Scratch::new(false);
            let failure = dir
                .stage()
                .commit(&AtomicBool::new(false), 2, &mut |step, file| {
                    if step == Boundary::Install && file.target.role == role {
                        fs::write(&file.target.path, b"late writer").unwrap();
                    }
                })
                .unwrap_err();
            let path = dir.0.join(role);
            assert!(
                failure.to_string().contains(&path.display().to_string()),
                "{failure}"
            );
            assert_eq!(fs::read(&path).unwrap(), b"late writer");
            fs::remove_file(path).unwrap();
            dir.assert_set("");
        }
    }

    #[test]
    fn losing_each_stage_after_backup_restores_previous_or_absent_targets() {
        for prior in [false, true] {
            for role in ROLES {
                let dir = Scratch::new(prior);
                let mut reached = false;
                let error = dir
                    .stage()
                    .commit(&AtomicBool::new(false), 2, &mut |step, file| {
                        if step == Boundary::Install && file.target.role == role {
                            reached = true;
                            fs::remove_file(&file.path).unwrap();
                        }
                    })
                    .unwrap_err();
                assert!(reached && matches!(error, DeliveryError::Io(_)), "{error}");
                dir.assert_set(if prior { "old" } else { "" });
                dir.retry();
            }
        }
    }

    #[test]
    fn cancellation_immediately_after_each_install_undoes_the_entire_set() {
        for role in ROLES {
            let dir = Scratch::new(true);
            let cancel = AtomicBool::new(false);
            let mut order = Vec::new();
            let error = dir
                .stage()
                .commit(&cancel, 2, &mut |step, file| {
                    if step == Boundary::Installed {
                        order.push(file.target.role);
                        if file.target.role == role {
                            cancel.store(true, Ordering::Release);
                        }
                    }
                })
                .unwrap_err();
            assert_eq!(
                error,
                DeliveryError::Cancelled {
                    phase: DeliveryPhase::VerifyManifest,
                    frames_rendered: 2
                }
            );
            assert_eq!(order, ROLES[..order.len()]);
            dir.assert_set("old");
        }
    }

    #[test]
    fn a_directory_appearing_at_each_backup_boundary_is_not_replaced() {
        for role in ROLES {
            let dir = Scratch::new(true);
            let target = dir.0.join(role);
            let held = dir.0.join("held");
            dir.stage()
                .commit(&AtomicBool::new(false), 2, &mut |step, file| {
                    if step == Boundary::Backup && file.target.role == role {
                        fs::rename(&target, &held).unwrap();
                        fs::create_dir(&target).unwrap();
                        fs::write(target.join("mine"), b"external").unwrap();
                    }
                })
                .unwrap_err();
            assert_eq!(fs::read(target.join("mine")).unwrap(), b"external");
            fs::remove_file(target.join("mine")).unwrap();
            fs::remove_dir(&target).unwrap();
            fs::rename(held, target).unwrap();
            dir.assert_set("old");
        }
    }

    #[test]
    fn each_obstructed_restore_preserves_the_writer_and_reports_recoverable_originals() {
        for (obstruction, directory) in [
            (Boundary::Restore, false),
            (Boundary::RestoreMove, false),
            (Boundary::RestoreMove, true),
        ] {
            for role in ROLES {
                let dir = Scratch::new(true);
                let cancel = AtomicBool::new(false);
                let mut recoveries = Vec::new();
                let error = dir
                    .stage()
                    .commit(&cancel, 2, &mut |step, file| {
                        if step == Boundary::Installed && file.target.role == "manifest" {
                            cancel.store(true, Ordering::Release);
                        }
                        if step == obstruction && file.target.role == role {
                            if directory {
                                // After validation, force a real file-to-directory move failure.
                                fs::create_dir(&file.target.path).unwrap();
                                fs::write(file.target.path.join("mine"), b"foreign file").unwrap();
                            } else {
                                fs::write(&file.target.path, b"foreign file").unwrap();
                            }
                        }
                        if step == Boundary::Install
                            && [role, "manifest"].contains(&file.target.role)
                        {
                            recoveries.push((
                                file.target.role,
                                file.backup.as_ref().unwrap().path.clone(),
                            ));
                        }
                    })
                    .unwrap_err();
                let message = error.to_string();
                assert!(
                    message.contains("cancelled") && message.contains("restore failed"),
                    "{message}"
                );
                let conflict = dir.0.join(role);
                let external = if directory {
                    conflict.join("mine")
                } else {
                    conflict.clone()
                };
                assert_eq!(fs::read(&external).unwrap(), b"foreign file");
                if role != "manifest" {
                    assert!(
                        !dir.0.join("manifest").exists(),
                        "stale manifest advertised a partial set"
                    );
                }
                fs::remove_file(external).unwrap();
                if directory {
                    fs::remove_dir(conflict).unwrap();
                }
                for (member, saved) in recoveries {
                    assert!(message.contains(&saved.display().to_string()), "{message}");
                    assert_eq!(fs::read_to_string(&saved).unwrap(), format!("old {member}"));
                    fs::rename(&saved, dir.0.join(member)).unwrap();
                    fs::remove_dir(saved.parent().unwrap()).unwrap();
                }
                dir.assert_set("old");
                dir.retry();
            }
        }
    }

    #[test]
    fn a_replacement_at_a_staging_path_is_neither_published_nor_deleted() {
        let dir = Scratch::new(true);
        let publication = dir.stage();
        let wav = publication.files[1].path.clone();
        let held = dir.0.join("held");
        fs::rename(&wav, &held).unwrap();
        fs::write(&wav, b"foreign").unwrap();
        let error = publication
            .commit(&AtomicBool::new(false), 2, &mut |_, _| {})
            .unwrap_err();
        assert!(
            error.to_string().contains(&wav.display().to_string()),
            "{error}"
        );
        assert_eq!(fs::read(&wav).unwrap(), b"foreign");
        assert_eq!(fs::read(&held).unwrap(), b"new wav");
        fs::remove_file(&wav).unwrap();
        fs::remove_file(held).unwrap();
        dir.assert_set("old");
    }

    fn replace_verified_stage_at_install(role: &'static str, previous: bool, standalone: bool) {
        let dir = Scratch::new(previous);
        let token = AtomicBool::new(false);
        let output = dir.0.join(role);
        let held = dir.0.join("held");
        let expected = format!("new {role}");
        let foreign = format!("bad {role}");
        let mut replaced = None;
        let mut observe = |step: Boundary, file: &Staged| {
            if step == Boundary::Install && file.target.role == role {
                assert!(replaced.is_none());
                fs::rename(&file.path, &held).unwrap();
                fs::write(&file.path, &foreign).unwrap();
                replaced = Some(file.path.clone());
            }
        };
        let stage_one = || {
            Target::capture(&output, role)
                .unwrap()
                .stage_bytes(&[&output], expected.as_bytes(), &token, 2)
                .unwrap()
        };
        let result = if standalone {
            stage_one().install(&token, 2, true, &mut observe)
        } else {
            dir.stage().commit(&token, 2, &mut observe)
        };

        let path = replaced.expect("reached the verified file's install boundary");
        if previous {
            assert_eq!(fs::read_to_string(&output).unwrap(), format!("old {role}"));
        } else {
            assert!(!output.try_exists().unwrap());
        }
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
        assert_eq!(fs::read_to_string(&held).unwrap(), expected);
        fs::remove_file(path).unwrap();
        fs::remove_file(held).unwrap();
        dir.assert_set(if previous { "old" } else { "" });
        if standalone {
            publish(vec![stage_one()], &token, 2).unwrap();
            assert_eq!(fs::read_to_string(output).unwrap(), expected);
        } else {
            dir.retry();
        }
    }

    #[test]
    fn a_stage_swap_at_install_preserves_the_standalone_incumbent() {
        for role in ["movie", "manifest"] {
            replace_verified_stage_at_install(role, true, true);
        }
    }

    #[test]
    fn a_stage_swap_at_install_preserves_an_absent_standalone_target() {
        for role in ["movie", "manifest"] {
            replace_verified_stage_at_install(role, false, true);
        }
    }

    #[test]
    fn a_stage_swap_at_install_rolls_back_the_entire_set() {
        for previous in [true, false] {
            for role in ROLES {
                replace_verified_stage_at_install(role, previous, false);
            }
        }
    }

    #[test]
    fn an_external_edit_to_an_installed_member_survives_undo() {
        let dir = Scratch::new(true);
        let cancel = AtomicBool::new(false);
        let mut previous = None;
        let error = dir
            .stage()
            .commit(&cancel, 2, &mut |step, file| {
                if step == Boundary::Installed && file.target.role == "wav" {
                    previous = Some(file.backup.as_ref().unwrap().path.clone());
                    fs::write(&file.target.path, b"foreign wave").unwrap();
                    cancel.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        let saved = previous.unwrap();
        assert!(
            error.to_string().contains(&saved.display().to_string()),
            "{error}"
        );
        assert_eq!(fs::read(saved).unwrap(), b"old wav");
        assert_eq!(fs::read(dir.0.join("wav")).unwrap(), b"foreign wave");
        assert_eq!(fs::read(dir.0.join("movie")).unwrap(), b"old movie");
        assert!(!dir.0.join("manifest").exists());
    }

    #[test]
    fn a_reused_staging_name_is_never_cleaned_up_as_ours() {
        let dir = Scratch::new(true);
        let mut foreign = None;
        dir.stage()
            .commit(&AtomicBool::new(false), 2, &mut |step, file| {
                if step == Boundary::Installed && file.target.role == "movie" {
                    fs::write(&file.path, "external").unwrap();
                    foreign = Some(file.path.clone());
                }
            })
            .unwrap();
        let path = foreign.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"external");
        fs::remove_file(path).unwrap();
        dir.assert_set("new");
    }

    #[test]
    fn interruption_while_installing_unwinds_real_moves() {
        let dir = Scratch::new(true);
        let result = std::panic::catch_unwind(|| {
            dir.stage()
                .commit(&AtomicBool::new(false), 2, &mut |step, file| {
                    if step == Boundary::Installed && file.target.role == "wav" {
                        panic!("interrupted after two real installs");
                    }
                })
        });
        assert!(result.is_err());
        dir.assert_set("old");
    }
}
