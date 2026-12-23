//! Normal store I/O must reject redirections before touching the outside tree.
use asset_db::{AssetDb, AssetDbError, AssetId, AssetKind, AssetRevision, sha256_hex};
#[cfg(unix)]
use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir, symlink_file};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Barrier,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let parent = std::env::temp_dir().canonicalize().unwrap();
        loop {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("store-containment-{}-{n}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    File(Vec<u8>),
    Link(PathBuf),
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Entry> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = path.symlink_metadata().unwrap().file_type();
        let value = if kind.is_symlink() {
            Entry::Link(fs::read_link(&path).unwrap())
        } else if kind.is_dir() {
            entries.extend(snapshot(&path));
            Entry::Directory
        } else {
            Entry::File(fs::read(&path).unwrap())
        };
        entries.insert(path, value);
    }
    entries
}

fn set_source(db: &mut AssetDb, value: &[u8]) -> AssetId {
    db.upsert("src", AssetKind::Texture, value.to_vec(), BTreeMap::new())
}

fn seed(dir: &Path) -> (AssetDb, AssetRevision) {
    let mut db = AssetDb::new();
    let id = set_source(&mut db, b"original");
    let pin = db.save_revision(dir, id).unwrap();
    assert_eq!(set_source(&mut db, b"edited"), id);
    (db, pin)
}

fn verify_original(dir: &Path, pin: &AssetRevision) {
    let active = AssetDb::load_revision(dir, pin).unwrap();
    assert_eq!(active.get(pin.id).unwrap().payload.as_slice(), b"original");
}

#[cfg(any(unix, windows))]
#[test]
fn store_root_and_ancestor_links_never_redirect_io_or_parent_creation() {
    let local = Temp::new();
    let outside = Temp::new();
    let real = outside.0.join("real");
    let (db, pin) = seed(&real);
    let root_link = local.0.join("store");
    let ancestor = local.0.join("parent");
    symlink_dir(&real, &root_link).unwrap();
    symlink_dir(&outside.0, &ancestor).unwrap();
    let before = snapshot(&outside.0);
    for alias in [root_link, ancestor.join("real")] {
        assert!(
            AssetDb::load_from_dir(&alias).is_err(),
            "read {}",
            alias.display()
        );
        assert!(AssetDb::load_revision(&alias, &pin).is_err());
        assert!(db.save_revision(&alias, pin.id).is_err());
        assert!(db.save_to_dir(&alias).is_err());
    }
    assert!(db.save_to_dir(&ancestor.join("new/nested")).is_err());
    assert_eq!(snapshot(&outside.0), before);
    verify_original(&real, &pin);
}

#[cfg(any(unix, windows))]
#[test]
fn redirected_blobs_fail_closed_even_for_an_empty_database() {
    let store = Temp::new();
    let outside = Temp::new();
    let (db, pin) = seed(&store.0);
    let blobs = store.0.join("blobs");
    let moved = outside.0.join("real");
    fs::rename(&blobs, &moved).unwrap();
    symlink_dir(&moved, &blobs).unwrap();
    let before = snapshot(&outside.0);
    let local = snapshot(&store.0);
    assert!(AssetDb::load_revision(&store.0, &pin).is_err());
    assert!(AssetDb::load_from_dir(&store.0).is_err());
    assert!(db.save_revision(&store.0, pin.id).is_err());
    assert!(AssetDb::new().save_to_dir(&store.0).is_err());
    assert_eq!(snapshot(&store.0), local);
    assert_eq!(snapshot(&outside.0), before);
    #[cfg(unix)]
    fs::remove_file(&blobs).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&blobs).unwrap();
    fs::rename(&moved, &blobs).unwrap();
    verify_original(&store.0, &pin);
}

#[cfg(any(unix, windows))]
#[test]
fn manifest_and_blob_links_are_never_followed_or_replaced() {
    for name in [
        "manifest.txt".to_owned(),
        format!("blobs/{}", sha256_hex(b"original")),
    ] {
        let store = Temp::new();
        let outside = Temp::new();
        let (db, pin) = seed(&store.0);
        let path = store.0.join(&name);
        let original = outside.0.join("original");
        fs::rename(&path, &original).unwrap();
        symlink_file(&original, &path).unwrap();
        let before = snapshot(&outside.0);
        let local = snapshot(&store.0);
        assert!(AssetDb::load_revision(&store.0, &pin).is_err());
        assert!(
            db.save_revision(&store.0, pin.id).is_err(),
            "replaced {name}"
        );
        assert_eq!(snapshot(&store.0), local);
        assert_eq!(snapshot(&outside.0), before);
        fs::remove_file(&path).unwrap();
        fs::rename(&original, &path).unwrap();
        verify_original(&store.0, &pin);
    }
}

#[cfg(any(unix, windows))]
#[test]
fn lock_and_guard_links_are_rejected_before_acquisition() {
    for name in ["store.lock", "store.lock.guard"] {
        let store = Temp::new();
        let outside = Temp::new();
        let (db, pin) = seed(&store.0);
        let path = store.0.join(name);
        let external = outside.0.join("other");
        if name == "store.lock" {
            fs::write(&external, "time_ms=0\n").unwrap();
        } else {
            fs::rename(&path, store.0.join("previous-guard")).unwrap();
        }
        symlink_file(&external, &path).unwrap();
        let before = snapshot(&outside.0);
        let local = snapshot(&store.0);
        assert!(
            db.save_revision(&store.0, pin.id).is_err(),
            "followed {name}"
        );
        assert_eq!(snapshot(&outside.0), before);
        assert_eq!(snapshot(&store.0), local);
        verify_original(&store.0, &pin);
    }
}

#[test]
fn damaged_previous_revision_is_preserved_for_recovery() {
    for damage in ["manifest", "changed blob", "missing blob"] {
        let store = Temp::new();
        let (db, pin) = seed(&store.0);
        let manifest = store.0.join("manifest.txt");
        let blob = store.0.join("blobs").join(&pin.payload_sha256);
        let first = fs::read(&manifest).unwrap();
        match damage {
            "manifest" => fs::write(&manifest, b"invalid manifest").unwrap(),
            "changed blob" => fs::write(&blob, b"tampered").unwrap(),
            _ => fs::remove_file(&blob).unwrap(),
        }
        let before = snapshot(&store.0);
        assert!(AssetDb::load_revision(&store.0, &pin).is_err());
        assert!(db.save_revision(&store.0, pin.id).is_err(), "{damage}");
        assert_eq!(snapshot(&store.0), before);
        fs::write(&manifest, first).unwrap();
        fs::write(&blob, b"original").unwrap();
        verify_original(&store.0, &pin);
        let next = db.save_revision(&store.0, pin.id).unwrap();
        assert_eq!(
            AssetDb::load_revision(&store.0, &next)
                .unwrap()
                .get(pin.id)
                .unwrap()
                .payload
                .as_slice(),
            b"edited"
        );
    }
}

#[test]
fn a_foreign_file_at_a_new_digest_is_preserved_with_the_previous_pin() {
    let store = Temp::new();
    let (db, pin) = seed(&store.0);
    let occupied = store.0.join("blobs").join(sha256_hex(b"edited"));
    fs::write(&occupied, b"other!").unwrap();
    let before = snapshot(&store.0);
    assert!(db.save_revision(&store.0, pin.id).is_err());
    assert_eq!(snapshot(&store.0), before);
    verify_original(&store.0, &pin);
}

#[test]
fn competing_writers_return_their_own_commit_and_publish_one_complete_manifest() {
    let store = Temp::new();
    let (_, original) = seed(&store.0);
    let ready = Barrier::new(2);
    let publish = |payload: &[u8]| {
        let mut db = AssetDb::load_revision(&store.0, &original).unwrap();
        let id = set_source(&mut db, payload);
        let expected = db.source_revision(id).unwrap();
        ready.wait();
        let pin = db.save_revision(&store.0, id).unwrap();
        assert_eq!(pin, expected);
        pin
    };
    let revisions = thread::scope(|scope| {
        let first = scope.spawn(|| publish(b"writer one"));
        let second = scope.spawn(|| publish(b"writer two"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let active = AssetDb::load_from_dir(&store.0)
        .unwrap()
        .source_revision(original.id)
        .unwrap();
    assert_eq!(revisions.iter().filter(|pin| **pin == active).count(), 1);
    for pin in revisions {
        let bytes = fs::read(store.0.join("blobs").join(&pin.payload_sha256)).unwrap();
        assert_eq!(sha256_hex(&bytes), pin.payload_sha256);
        let result = AssetDb::load_revision(&store.0, &pin);
        if pin == active {
            assert_eq!(
                result.unwrap().get(pin.id).unwrap().payload.as_slice(),
                bytes
            );
        } else {
            assert!(matches!(result, Err(AssetDbError::RevisionMismatch(_))));
        }
    }
    assert!(!store.0.join("store.lock").exists());
    assert!(store.0.join("store.lock.guard").is_file());
}

#[test]
fn a_preexisting_manifest_staging_name_is_never_removed() {
    // Isolate the process-local staging sequence from the other tests.
    const CHILD: &str = "ASSET_DB_STAGE_COLLISION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_preexisting_manifest_staging_name_is_never_removed",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let dir = Temp::new();
    let stage = dir
        .0
        .join(format!(".tmp.manifest.txt.{}.1", std::process::id()));
    fs::write(&stage, b"other writer").unwrap();
    let err = AssetDb::new().save_to_dir(&dir.0).unwrap_err();
    assert!(matches!(err, AssetDbError::Io { .. }), "{err}");
    assert_eq!(fs::read(&stage).unwrap(), b"other writer");
    assert!(!dir.0.join("manifest.txt").exists());
    assert!(!dir.0.join("store.lock").exists());
}
