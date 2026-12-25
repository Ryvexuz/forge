//! Content-addressed asset members beside a versioned project.
//! Each member is `assets/<lowercase SHA-256>`. Members are created once and
//! never replaced or purged, because neighboring projects can share them.
use foundation::path::Canonical as _;
use foundation::sha256::sha256_hex;
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const FOLDER: &str = "assets";

/// Store `bytes` once and return their lowercase SHA-256 key.
pub(super) fn put(project: &Path, bytes: &[u8]) -> Result<String, String> {
    let hash = sha256_hex(bytes);
    Store::open(project, true)
        .and_then(|store| store.put(&hash, bytes))
        .map_err(|e| {
            format!(
                "failed to store asset {hash} for {}: {e}",
                project.display()
            )
        })?;
    Ok(hash)
}

/// Read a member, refusing any size or content other than the recorded one.
pub(super) fn get(project: &Path, hash: &str, len: usize) -> Result<Vec<u8>, String> {
    // The key becomes a file name, so validate it before touching the disk.
    if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("invalid asset key {hash:?}"));
    }
    Store::open(project, false)
        .and_then(|store| {
            let (_, bytes) = store.read(hash, len)?;
            store.assets.check()?;
            Ok(bytes)
        })
        .map_err(|e| format!("failed to read asset {hash} for {}: {e}", project.display()))
}

use super::storage::is_link;
use foundation::file_id::FileId;

/// A checked folder held open for the whole operation.
#[derive(Debug)]
pub(crate) struct Folder {
    path: PathBuf,
    handle: File,
}

impl Folder {
    /// `via` reaches the folder through its already held parent.
    pub(crate) fn open(path: PathBuf, via: &Path) -> io::Result<Self> {
        let seen = via.symlink_metadata()?;
        if !seen.is_dir() || is_link(&seen) {
            return Err(io::Error::other(format!(
                "{} must be a directory, links refused",
                path.display()
            )));
        }
        let seen_id = FileId::from_path(via)?;
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_WRITE: members can be added, but
            // the folder cannot be renamed or deleted while it is held.
            options.share_mode(0x3);
            // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            options.custom_flags(0x0200_0000 | 0x0020_0000);
        }
        let folder = Self {
            handle: options.open(via)?,
            path,
        };
        if seen_id != FileId::from_file(&folder.handle)? {
            return Err(folder.changed());
        }
        #[cfg(target_os = "linux")]
        if !FileId::from_path(&folder.at(".")).is_ok_and(|id| id == seen_id) {
            return Err(io::Error::other("asset storage requires /proc"));
        }
        folder.check()?;
        Ok(folder)
    }

    /// On Linux, names resolve inside the held folder even if its path is
    /// replaced. On Windows, the held handle keeps the path itself fixed.
    pub(crate) fn at(&self, name: &str) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.handle.as_raw_fd())).join(name)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.path.join(name)
        }
    }

    fn changed(&self) -> io::Error {
        io::Error::other(format!(
            "{} changed, became a link or is not a resolved path",
            self.path.display()
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The resolved spelling also exposes a linked ancestor and, on Windows,
    /// a folder whose case differs from the portable name.
    pub(crate) fn check(&self) -> io::Result<()> {
        let now = self.path.symlink_metadata()?;
        if !now.is_dir()
            || is_link(&now)
            || FileId::from_file(&self.handle)? != FileId::from_path(&self.path)?
            || self.path.canonical()? != self.path
        {
            return Err(self.changed());
        }
        Ok(())
    }

    /// Windows cannot flush a directory through this read-only handle.
    pub(crate) fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        self.handle.sync_all()?;
        Ok(())
    }
}

struct Store {
    parent: Folder,
    assets: Folder,
}

impl Store {
    fn open(project: &Path, create: bool) -> io::Result<Self> {
        if !project.is_absolute() || project.file_name().is_none() {
            return Err(io::Error::other("project path must be an absolute file"));
        }
        let folder = project
            .parent()
            .ok_or_else(|| io::Error::other("Missing project folder"))?;
        let parent = Folder::open(folder.to_path_buf(), folder)?;
        let via = parent.at(FOLDER);
        if create
            && let Err(e) = fs::create_dir(&via)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        let assets = Folder::open(folder.join(FOLDER), &via)?;
        Ok(Self { parent, assets })
    }

    fn put(&self, hash: &str, bytes: &[u8]) -> io::Result<()> {
        match self.assets.at(hash).symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.publish(hash, bytes)?,
            Err(e) => return Err(e),
        }
        // New, reused and concurrently created members all pass the same check.
        let (_member, _) = self.read(hash, bytes.len())?;
        // A reused member may come from a writer that never flushed it.
        // Windows cannot flush through a read-only handle.
        #[cfg(unix)]
        _member.sync_all()?;
        self.assets.sync()?;
        self.parent.sync()?;
        self.assets.check()
    }

    fn publish(&self, hash: &str, bytes: &[u8]) -> io::Result<()> {
        let (stage, mut file) = self.stage()?;
        let result = self.commit(&stage, &mut file, hash, bytes);
        // Never clean up a different file substituted at the staging path.
        if self.still_staged(&stage, &file).unwrap_or(false) {
            drop(file);
            if let Err(e) = fs::remove_file(self.assets.at(&stage)) {
                eprintln!(
                    "failed to clean up asset staging file {}: {e}",
                    self.assets.path.join(&stage).display()
                );
            }
        }
        result
    }

    fn stage(&self) -> io::Result<(String, File)> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0x1); // FILE_SHARE_READ: no replacement while held.
        }
        loop {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!(".tmp.asset.{}.{seq}", std::process::id());
            match options.open(self.assets.at(&name)) {
                // A crashed process may have left a stage under a reused PID.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                result => return result.map(|file| (name, file)),
            }
        }
    }

    fn still_staged(&self, stage: &str, file: &File) -> io::Result<bool> {
        let path = self.assets.at(stage);
        let now = path.symlink_metadata()?;
        Ok(
            now.is_file()
                && !is_link(&now)
                && FileId::from_file(file)? == FileId::from_path(&path)?,
        )
    }

    fn commit(&self, stage: &str, file: &mut File, hash: &str, bytes: &[u8]) -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        if !self.still_staged(stage, file)? {
            return Err(io::Error::other("asset staging file changed"));
        }
        self.assets.check()?;
        match fs::hard_link(self.assets.at(stage), self.assets.at(hash)) {
            // Another writer won. The caller verifies what it stored.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            // A rename could overwrite, and a copy could expose partial content.
            result => result.map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "cannot create asset exclusively (hard link failed: {e}). Choose a folder that supports hard links"
                    ),
                )
            }),
        }
    }

    fn read(&self, hash: &str, len: usize) -> io::Result<(File, Vec<u8>)> {
        let path = self.assets.at(hash);
        let regular = || -> io::Result<Metadata> {
            let meta = path.symlink_metadata()?;
            if !meta.is_file() || is_link(&meta) {
                return Err(io::Error::other(
                    "asset must be a regular file, links refused",
                ));
            }
            Ok(meta)
        };
        let _ = regular()?;
        let seen_id = FileId::from_path(&path)?;
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Keep default sharing. A concurrent writer must still be able to
            // remove its staging name for this same file.
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        }
        let file = options.open(&path)?;
        let held = file.metadata()?;
        let held_id = FileId::from_file(&file)?;
        if !held.is_file() || is_link(&held) || seen_id != held_id {
            return Err(io::Error::other("asset changed while it was being opened"));
        }
        let expected = len as u64;
        if held.len() != expected {
            return Err(io::Error::other(format!(
                "asset has {} bytes, expected {len}",
                held.len()
            )));
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(io::Error::other)?;
        (&file)
            .take(expected.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() != len || sha256_hex(&bytes) != hash {
            return Err(io::Error::other("asset content does not match its key"));
        }
        // The resolved name also refuses a case variant on Windows, which
        // would go missing when the project is moved to Linux.
        let _ = regular()?;
        if held_id != FileId::from_path(&path)?
            || path.canonical()? != self.assets.path.join(hash)
        {
            return Err(io::Error::other("asset changed while it was being read"));
        }
        Ok((file, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "session-members",
        )
        .canonical()
        .unwrap()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn members_deduplicate_and_survive_moving_the_project_folder() {
        let root = scratch();
        let folder = root.join("before");
        fs::create_dir(&folder).unwrap();
        let project = folder.join("a.bsproject");
        assert!(get(&project, &sha256_hex(b"abc"), 3).is_err());
        assert!(!folder.join(FOLDER).exists(), "reading creates nothing");

        let hash = put(&project, b"abc").unwrap();
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(put(&folder.join("b.bsproject"), b"abc").unwrap(), hash);
        let empty = put(&project, b"").unwrap();
        let mut expected = vec![hash.clone(), empty.clone()];
        expected.sort();
        assert_eq!(names(&folder.join(FOLDER)), expected);

        let moved = root.join("after");
        fs::rename(&folder, &moved).unwrap();
        let project = moved.join("a.bsproject");
        assert_eq!(get(&project, &hash, 3).unwrap(), b"abc");
        assert_eq!(get(&project, &empty, 0).unwrap(), b"");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn damaged_members_are_refused_and_left_untouched() {
        let folder = scratch();
        let project = folder.join("a.bsproject");
        let hash = put(&project, b"abc").unwrap();
        assert!(get(&project, &hash, 2).is_err());
        assert!(get(&project, &hash, 4).is_err());
        let member = folder.join(FOLDER).join(&hash);
        for damaged in [&b"abd"[..], b"ab", b"abcd"] {
            fs::write(&member, damaged).unwrap();
            assert!(put(&project, b"abc").is_err());
            assert!(get(&project, &hash, 3).is_err());
            assert!(get(&project, &hash, damaged.len()).is_err());
            assert_eq!(fs::read(&member).unwrap(), damaged);
        }
        assert_eq!(names(&folder.join(FOLDER)), [hash]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn invalid_keys_paths_and_objects_are_refused() {
        let folder = scratch();
        let project = folder.join("a.bsproject");
        let hash = sha256_hex(b"abc");
        fs::write(folder.join(FOLDER), "user file").unwrap();
        assert!(put(&project, b"abc").is_err());
        assert_eq!(fs::read(folder.join(FOLDER)).unwrap(), b"user file");
        fs::remove_file(folder.join(FOLDER)).unwrap();

        let member = folder.join(FOLDER).join(&hash);
        fs::create_dir_all(&member).unwrap();
        fs::write(folder.join(FOLDER).join("notes.txt"), "user notes").unwrap();
        assert!(put(&project, b"abc").is_err());
        assert!(get(&project, &hash, 3).is_err());
        assert!(member.is_dir());
        put(&project, b"other").unwrap();
        assert_eq!(
            fs::read(folder.join(FOLDER).join("notes.txt")).unwrap(),
            b"user notes"
        );

        for key in ["", "../a.bsproject", &hash[1..], &hash.to_uppercase()] {
            let error = get(&project, key, 3).unwrap_err();
            assert!(error.contains("invalid asset key"), "{error}");
        }
        assert!(put(Path::new("relative.bsproject"), b"abc").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_late_incumbent_or_replaced_stage_is_never_overwritten() {
        let folder = scratch();
        let store = Store::open(&folder.join("a.bsproject"), true).unwrap();
        let hash = sha256_hex(b"abc");
        let member = store.assets.path.join(&hash);
        let (stage, mut file) = store.stage().unwrap();
        fs::write(&member, "xyz").unwrap();
        store.commit(&stage, &mut file, &hash, b"abc").unwrap();
        assert!(store.read(&hash, 3).is_err());
        assert_eq!(fs::read(&member).unwrap(), b"xyz");
        fs::remove_file(&member).unwrap();
        drop(file);

        // Use default sharing so the replacement can also happen on Windows.
        let stage = "replaced";
        let path = store.assets.path.join(stage);
        let mut file = File::create_new(&path).unwrap();
        fs::rename(&path, folder.join("moved")).unwrap();
        fs::create_dir(&path).unwrap();
        let error = store.commit(stage, &mut file, &hash, b"abc").unwrap_err();
        assert!(
            error.to_string().contains("staging file changed"),
            "{error}"
        );
        assert!(!member.exists());
        assert!(path.is_dir());
        drop(file);
        drop(store);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn concurrent_writers_share_one_complete_member() {
        let folder = scratch();
        let project = folder.join("a.bsproject");
        let bytes = vec![7; 256 * 1024];
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    let hash = put(&project, &bytes).unwrap();
                    assert_eq!(get(&project, &hash, bytes.len()).unwrap(), bytes);
                });
            }
        });
        assert_eq!(names(&folder.join(FOLDER)), [sha256_hex(&bytes)]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn linked_folders_and_members_are_refused() {
        use std::os::unix::fs::symlink;
        let root = scratch();
        let folder = root.join("project");
        let outside = root.join("outside");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&outside).unwrap();
        let project = folder.join("a.bsproject");
        let assets = folder.join(FOLDER);
        symlink(&outside, &assets).unwrap();
        assert!(put(&project, b"abc").is_err());
        assert_eq!(names(&outside), Vec::<String>::new());
        fs::remove_file(&assets).unwrap();

        // Even a link to the right bytes is not a portable member.
        let hash = sha256_hex(b"abc");
        fs::create_dir(&assets).unwrap();
        symlink(outside.join("file"), assets.join(&hash)).unwrap();
        assert!(put(&project, b"abc").is_err());
        assert!(!outside.join("file").exists());
        fs::write(outside.join("file"), "abc").unwrap();
        assert!(put(&project, b"abc").is_err());
        assert!(get(&project, &hash, 3).is_err());

        symlink(&folder, root.join("alias")).unwrap();
        assert!(put(&root.join("alias/b.bsproject"), b"new").is_err());
        assert_eq!(names(&assets), [hash]);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replacing_the_held_folder_redirects_nothing() {
        let folder = scratch();
        let store = Store::open(&folder.join("a.bsproject"), true).unwrap();
        let hash = sha256_hex(b"abc");
        fs::rename(folder.join(FOLDER), folder.join("moved")).unwrap();
        fs::create_dir(folder.join(FOLDER)).unwrap();
        assert!(store.put(&hash, b"abc").is_err());
        assert_eq!(names(&folder.join(FOLDER)), Vec::<String>::new());
        assert_eq!(names(&folder.join("moved")), Vec::<String>::new());
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_volume_publishes_nothing() {
        let folder = scratch();
        let store = Store::open(&folder.join("a.bsproject"), true).unwrap();
        let mut full = File::options().write(true).open("/dev/full").unwrap();
        let error = store
            .commit("unused", &mut full, &sha256_hex(b"abc"), b"abc")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(names(&store.assets.path), Vec::<String>::new());
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn case_variants_that_break_on_linux_are_refused() {
        let folder = scratch();
        let project = folder.join("a.bsproject");
        let hash = sha256_hex(b"abc");
        fs::create_dir(folder.join("Assets")).unwrap();
        assert!(put(&project, b"abc").is_err());
        fs::remove_dir(folder.join("Assets")).unwrap();
        fs::create_dir(folder.join(FOLDER)).unwrap();
        fs::write(folder.join(FOLDER).join(hash.to_uppercase()), "abc").unwrap();
        assert!(put(&project, b"abc").is_err());
        assert!(get(&project, &hash, 3).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn replaced_stage_with_equal_creation_time_is_rejected() {
        use std::os::windows::fs::FileTimesExt;
        use std::time::{Duration, SystemTime};

        let folder = scratch();
        let store = Store::open(&folder.join("a.bsproject"), true).unwrap();
        let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let times = fs::FileTimes::new()
            .set_created(stamp)
            .set_modified(stamp)
            .set_accessed(stamp);

        let hash = sha256_hex(b"abc");
        let stage = "same-time-stage";
        let path = store.assets.path.join(stage);
        let mut file = File::create_new(&path).unwrap();
        file.write_all(b"abc").unwrap();
        file.set_times(times).unwrap();

        fs::rename(&path, folder.join("moved-stage")).unwrap();
        let mut replacement = File::create_new(&path).unwrap();
        replacement.write_all(b"abc").unwrap();
        replacement.set_times(times).unwrap();
        drop(replacement);

        assert!(!store.still_staged(stage, &file).unwrap());
        let err = store.commit(stage, &mut file, &hash, b"abc").unwrap_err();
        assert!(err.to_string().contains("staging file changed"), "{err}");
        assert!(!store.assets.path.join(&hash).exists());
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        drop(file);
        drop(store);
        fs::remove_dir_all(folder).unwrap();
    }
}
