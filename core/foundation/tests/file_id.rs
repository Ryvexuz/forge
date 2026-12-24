use foundation::file_id::FileId;
use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "foundation-file-id-{}-{}-{label}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn identity_is_stable_across_writes_rename_and_hard_link() {
    let dir = TempDir::new("stable");
    let first = dir.path().join("first.bin");
    let renamed = dir.path().join("renamed.bin");
    let linked = dir.path().join("linked.bin");

    let mut file = File::create_new(&first).unwrap();
    let initial_handle = FileId::from_file(&file).unwrap();
    let initial_path = FileId::from_path(&first).unwrap();
    assert_eq!(initial_handle, initial_path);

    file.write_all(b"hello world").unwrap();
    file.sync_all().unwrap();
    assert_eq!(FileId::from_file(&file).unwrap(), initial_handle);
    assert_eq!(FileId::from_path(&first).unwrap(), initial_handle);
    drop(file);

    fs::rename(&first, &renamed).unwrap();
    assert_eq!(FileId::from_path(&renamed).unwrap(), initial_handle);
    assert!(FileId::from_path(&first).is_err());

    fs::hard_link(&renamed, &linked).unwrap();
    assert_eq!(FileId::from_path(&linked).unwrap(), initial_handle);
    assert_eq!(FileId::from_path(&renamed).unwrap(), initial_handle);
}

#[test]
fn identity_differs_for_identical_timestamps_size_and_content() {
    let dir = TempDir::new("distinct");
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let payload = b"same bytes!";

    #[cfg(not(windows))]
    let times = FileTimes::new().set_modified(stamp).set_accessed(stamp);
    #[cfg(windows)]
    let times = {
        use std::os::windows::fs::FileTimesExt;
        FileTimes::new()
            .set_created(stamp)
            .set_modified(stamp)
            .set_accessed(stamp)
    };

    let mut file_a = File::create_new(&a).unwrap();
    file_a.write_all(payload).unwrap();
    file_a.set_times(times).unwrap();

    let mut file_b = File::create_new(&b).unwrap();
    file_b.write_all(payload).unwrap();
    file_b.set_times(times).unwrap();

    let id_a = FileId::from_file(&file_a).unwrap();
    let id_b = FileId::from_file(&file_b).unwrap();
    assert_ne!(id_a, id_b);
    assert_ne!(
        FileId::from_path(&a).unwrap(),
        FileId::from_path(&b).unwrap()
    );
    assert_eq!(FileId::from_path(&a).unwrap(), id_a);
    assert_eq!(FileId::from_path(&b).unwrap(), id_b);
}

#[test]
fn missing_path_returns_error() {
    let dir = TempDir::new("missing");
    let missing = dir.path().join("does-not-exist");
    assert!(FileId::from_path(&missing).is_err());
}

#[test]
fn directory_identity_works_and_differs_from_child() {
    let dir = TempDir::new("dir");
    let child = dir.path().join("child.txt");
    fs::write(&child, b"x").unwrap();
    let dir_id = FileId::from_path(dir.path()).unwrap();
    let child_id = FileId::from_path(&child).unwrap();
    assert_ne!(dir_id, child_id);
}

#[cfg(unix)]
#[test]
fn symlink_is_identified_as_itself() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new("symlink");
    let target = dir.path().join("target.txt");
    let link = dir.path().join("link.txt");
    fs::write(&target, b"target").unwrap();
    symlink(&target, &link).unwrap();

    let target_id = FileId::from_path(&target).unwrap();
    let link_id = FileId::from_path(&link).unwrap();
    assert_ne!(target_id, link_id);

    let opened = File::open(&link).unwrap();
    assert_eq!(FileId::from_file(&opened).unwrap(), target_id);
    assert_ne!(FileId::from_file(&opened).unwrap(), link_id);

    let target_dir = dir.path().join("target_dir");
    let link_dir = dir.path().join("link_dir");
    fs::create_dir(&target_dir).unwrap();
    symlink(&target_dir, &link_dir).unwrap();
    assert_ne!(
        FileId::from_path(&target_dir).unwrap(),
        FileId::from_path(&link_dir).unwrap()
    );
}

#[cfg(windows)]
#[test]
fn junction_is_identified_as_itself() {
    use std::process::Command;
    let dir = TempDir::new("junction");
    let target_dir = dir.path().join("target_dir");
    let junction = dir.path().join("junction_dir");
    fs::create_dir(&target_dir).unwrap();

    let output = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.to_string_lossy(),
            &target_dir.to_string_lossy(),
        ])
        .output()
        .expect("run mklink /J");
    assert!(
        output.status.success(),
        "mklink /J failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let target_id = FileId::from_path(&target_dir).unwrap();
    let junction_id = FileId::from_path(&junction).unwrap();
    assert_ne!(target_id, junction_id);

    // Clean up junction before TempDir drop.
    let _ = fs::remove_dir(&junction);
}
