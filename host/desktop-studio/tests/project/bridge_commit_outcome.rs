//! File publication, DB adoption and staging cleanup are distinct events.
use crate::bridge_support_source as bridge_support;
use crate::scratch;

use bridge_support::{BridgeSupportError, PublishStep, publish_staged_dir_with_hook};
use std::{fs, path::PathBuf};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let root = scratch::create_dir(std::env::temp_dir(), "bridge-outcome");
        fs::write(root.join("original"), b"old").unwrap();
        fs::write(root.join("unrelated"), b"untouched").unwrap();
        Self(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        assert_eq!(fs::read(self.0.join("unrelated")).unwrap(), b"untouched");
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_regular_file_appearing_between_backup_and_swap_is_never_overwritten() {
    for abort in [false, true] {
        let dir = Folder::new();
        let path = dir.0.join("original");
        let mut backup = PathBuf::new();
        let res = publish_staged_dir_with_hook(&dir.0, &[("original", b"new")], |step| {
            match step {
                PublishStep::CreateBackupDir(p) => backup = p.join("original"),
                PublishStep::SwapTarget { .. } => {
                    assert!(!path.exists());
                    fs::write(&path, b"external").unwrap();
                    if abort {
                        return Err(BridgeSupportError::Io("interrupted".into()));
                    }
                }
                _ => {}
            }
            Ok(())
        });
        let err = res.unwrap_err().to_string();
        assert_eq!(fs::read(&path).unwrap(), b"external");
        assert_eq!(fs::read(&backup).unwrap(), b"old");
        assert!(err.contains(&backup.display().to_string()), "{err}");
    }
}

#[test]
fn rollback_after_an_external_edit_protects_both_versions() {
    let dir = Folder::new();
    let mut backup = PathBuf::new();
    let result = publish_staged_dir_with_hook(
        &dir.0,
        &[("original", b"new"), ("extra", b"two"), ("last", b"end")],
        |step| {
            match step {
                PublishStep::CreateBackupDir(p) => backup = p.join("original"),
                PublishStep::SwapTarget { index: 2, .. } => {
                    fs::write(dir.0.join("original"), b"alt").unwrap();
                    fs::write(dir.0.join("extra"), b"xyz").unwrap();
                    return Err(BridgeSupportError::Io("last move failed".into()));
                }
                _ => {}
            }
            Ok(())
        },
    );
    let error = result.unwrap_err().to_string();
    assert_eq!(fs::read(dir.0.join("original")).unwrap(), b"alt");
    assert_eq!(fs::read(dir.0.join("extra")).unwrap(), b"xyz");
    assert_eq!(fs::read(&backup).unwrap(), b"old");
    assert!(error.contains(&backup.display().to_string()), "{error}");
    assert!(!dir.0.join("last").exists());
}

use asset_db::{AssetDb, AssetKind};
use bridge_support::{PublishFailure, publish_staged_dir_with_commit, publish_with_commit_hook};

fn database(payload: &[u8]) -> AssetDb {
    let mut db = AssetDb::new();
    db.upsert(
        "asset://output",
        AssetKind::Generic,
        payload.to_vec(),
        Default::default(),
    );
    db
}

fn assert_versions(dir: &Folder, db: &AssetDb, expected: &[u8]) {
    assert_eq!(fs::read(dir.0.join("original")).unwrap(), expected);
    assert_eq!(
        db.get_by_uri("asset://output").unwrap().payload.as_slice(),
        expected
    );
}

#[test]
fn rejected_and_restored_operations_never_adopt_a_database() {
    let dir = Folder::new();
    let mut current = database(b"old");
    fs::create_dir(dir.0.join("occupied")).unwrap();
    let refused = publish_staged_dir_with_commit(&dir.0, &[("occupied", b"dir")], |_| {
        current = database(b"bad")
    });
    assert!(matches!(refused, Err(PublishFailure::Rejected(_))));
    assert!(dir.0.join("occupied").is_dir());
    assert_versions(&dir, &current, b"old");

    let restored = publish_with_commit_hook(
        &dir.0,
        &[("original", b"new"), ("other", b"add")],
        |step| {
            if let PublishStep::SwapTarget { index: 1, .. } = step {
                fs::write(dir.0.join("other"), b"somebody else").unwrap();
            }
            Ok(())
        },
        |_| current = database(b"bad"),
    );
    assert!(
        matches!(restored, Err(PublishFailure::Restored(_))),
        "{restored:?}"
    );
    assert_versions(&dir, &current, b"old");
    assert_eq!(fs::read(dir.0.join("other")).unwrap(), b"somebody else");
}

#[test]
fn failed_restore_returns_a_typed_backup_path_and_keeps_current_db() {
    let dir = Folder::new();
    let mut current = database(b"old");
    let result = publish_with_commit_hook(
        &dir.0,
        &[("original", b"new")],
        |step| {
            if let PublishStep::SwapTarget { .. } = step {
                fs::create_dir(dir.0.join("original")).unwrap();
            }
            Ok(())
        },
        |_| current = database(b"bad"),
    );
    let Err(PublishFailure::Retained { error, backups }) = result else {
        panic!("expected retained backup: {result:?}");
    };
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read(&backups[0]).unwrap(), b"old");
    assert!(
        error
            .to_string()
            .contains(&backups[0].display().to_string())
    );
    assert!(dir.0.join("original").is_dir());
    assert_eq!(
        current
            .get_by_uri("asset://output")
            .unwrap()
            .payload
            .as_slice(),
        b"old"
    );
}

#[test]
fn fresh_and_existing_publications_adopt_only_after_the_file_is_visible() {
    let dir = Folder::new();
    for target in [dir.0.join("new/target"), dir.0.clone()] {
        let mut current = database(b"old");
        let prepared = database(b"new");
        let result = publish_staged_dir_with_commit(&target, &[("original", b"new")], |path| {
            assert_eq!(path, target);
            assert_eq!(fs::read(path.join("original")).unwrap(), b"new");
            current = prepared;
        })
        .unwrap();
        assert_eq!(result.target, target);
        assert!(result.cleanup_warning.is_none());
        assert_eq!(
            current
                .get_by_uri("asset://output")
                .unwrap()
                .payload
                .as_slice(),
            b"new"
        );
    }
}

#[test]
fn cleanup_failure_reports_commit_without_rolling_back_the_database() {
    use std::cell::RefCell;
    let dir = Folder::new();
    let mut current = database(b"old");
    let prepared = database(b"new");
    let staging = RefCell::new(PathBuf::new());
    let outcome = publish_with_commit_hook(
        &dir.0,
        &[("original", b"new")],
        |step| {
            if let PublishStep::CreateStagingDir(path) = step {
                *staging.borrow_mut() = path;
            }
            Ok(())
        },
        |_| {
            current = prepared;
            // Real post-commit conflict, even as root. Cleanup cannot remove a
            // foreign regular file that has replaced the old staging directory.
            let path = staging.borrow();
            fs::rename(&*path, dir.0.join("moved")).unwrap();
            fs::write(&*path, b"external").unwrap();
        },
    )
    .unwrap();
    let warning = outcome.cleanup_warning.expect("missing cleanup warning");
    assert!(warning.to_string().contains("published files"));
    assert!(
        warning
            .to_string()
            .contains(&staging.borrow().display().to_string())
    );
    assert_eq!(fs::read(staging.into_inner()).unwrap(), b"external");
    assert_versions(&dir, &current, b"new");
}

#[test]
fn unwind_rolls_back_only_before_the_commit_point() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    for after in [false, true] {
        let dir = Folder::new();
        let mut current = database(b"old");
        let prepared = database(b"new");
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = publish_with_commit_hook(
                &dir.0,
                &[("original", b"new"), ("other", b"add")],
                |step| {
                    if !after && matches!(step, PublishStep::SwapTarget { index: 1, .. }) {
                        panic!("before commit");
                    }
                    Ok(())
                },
                |_| {
                    current = prepared;
                    panic!("after commit");
                },
            );
        }))
        .unwrap_err();
        assert_eq!(
            panic.downcast_ref::<&str>().copied(),
            Some(if after {
                "after commit"
            } else {
                "before commit"
            })
        );
        assert_versions(&dir, &current, if after { b"new" } else { b"old" });
        assert_eq!(dir.0.join("other").exists(), after);
        assert_eq!(
            fs::read_dir(&dir.0).unwrap().count(),
            if after { 3 } else { 2 }
        );
    }
}
