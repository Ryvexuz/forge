#[path = "../src/bridge_support.rs"]
mod bridge_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bridge_support::{
    BridgeSupportError, PublishStep, publish_staged_dir, publish_staged_dir_with_hook,
};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path =
            std::env::temp_dir().join(format!("forge_bridge_support_publish_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeEntry {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
}

/// Captures a complete recursive snapshot of `root` (without following symlinks),
/// keyed by relative path strings.
fn snapshot_tree(root: &Path) -> BTreeMap<String, TreeEntry> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, TreeEntry>) {
        let mut entries: Vec<_> = fs::read_dir(cur)
            .expect("read_dir")
            .map(|e| e.expect("dir entry"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            let meta = fs::symlink_metadata(&path).expect("lstat");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).expect("read_link");
                out.insert(rel, TreeEntry::Symlink(target));
            } else if meta.is_dir() {
                out.insert(rel, TreeEntry::Dir);
                walk(base, &path, out);
            } else {
                let bytes = fs::read(&path).expect("read file");
                out.insert(rel, TreeEntry::File(bytes));
            }
        }
    }

    let mut out = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut out);
    }
    out
}

fn assert_no_staging_entries(dir: &Path) {
    for rel in snapshot_tree(dir).keys() {
        assert!(
            !rel.contains(".publish-"),
            "unexpected leftover staging entry `{rel}` in {}",
            dir.display()
        );
    }
}

#[test]
fn fresh_publish_creates_nested_parents_and_files_without_staging_leftovers() {
    let tmp = TempDir::new("fresh_ok");
    let target = tmp.path().join("a").join("b").join("job_out");
    let files: &[(&str, &[u8])] = &[
        ("manifest.json", b"{\"ok\":true}\n"),
        ("plots/curve.png", b"\x89PNG\r\n\x1a\npayload"),
        ("meshes/lod/m0.bin", b"\x00\x01\x02\x03"),
        ("empty.dat", b""),
    ];

    let published = publish_staged_dir(&target, files).expect("fresh staged publish");
    assert_eq!(published, target);
    assert!(target.is_dir());

    let mut expected = BTreeMap::new();
    expected.insert("empty.dat".to_string(), TreeEntry::File(Vec::new()));
    expected.insert(
        "manifest.json".to_string(),
        TreeEntry::File(b"{\"ok\":true}\n".to_vec()),
    );
    expected.insert("meshes".to_string(), TreeEntry::Dir);
    expected.insert("meshes/lod".to_string(), TreeEntry::Dir);
    expected.insert(
        "meshes/lod/m0.bin".to_string(),
        TreeEntry::File(b"\x00\x01\x02\x03".to_vec()),
    );
    expected.insert("plots".to_string(), TreeEntry::Dir);
    expected.insert(
        "plots/curve.png".to_string(),
        TreeEntry::File(b"\x89PNG\r\n\x1a\npayload".to_vec()),
    );

    assert_eq!(snapshot_tree(&target), expected);
    assert_no_staging_entries(tmp.path());

    // Empty file list creates an empty directory on fresh publish and is a no-op on existing.
    let empty_target = tmp.path().join("empty_job");
    let empty_files: &[(&str, &[u8])] = &[];
    let res = publish_staged_dir(&empty_target, empty_files).expect("fresh empty publish");
    assert_eq!(res, empty_target);
    assert!(empty_target.is_dir());
    assert!(snapshot_tree(&empty_target).is_empty());

    let res2 = publish_staged_dir(&target, empty_files).expect("existing empty publish");
    assert_eq!(res2, target);
    assert_eq!(snapshot_tree(&target), expected);
    assert_no_staging_entries(tmp.path());
}

#[test]
fn existing_target_publish_overwrites_adds_and_preserves_unrelated_files() {
    let tmp = TempDir::new("existing_ok");
    let target = tmp.path().join("job_existing");
    fs::create_dir_all(target.join("sub")).expect("create sub");
    fs::create_dir_all(target.join("other_dir")).expect("create other_dir");
    fs::write(target.join("report.json"), b"v1-report").expect("write v1 report");
    fs::write(target.join("sub/plot.png"), b"v1-plot").expect("write v1 plot");
    fs::write(target.join("unrelated.txt"), b"keep-me").expect("write unrelated");
    fs::write(target.join("other_dir/keep.txt"), b"also-keep").expect("write other keep");

    let files = vec![
        ("report.json".to_string(), b"v2-report-updated".to_vec()),
        ("sub/plot.png".to_string(), b"v2-plot-updated".to_vec()),
        ("new_file.csv".to_string(), b"a,b\n1,2\n".to_vec()),
        ("new_sub/deep/extra.bin".to_string(), b"deep-bytes".to_vec()),
    ];

    let published = publish_staged_dir(&target, &files).expect("overwrite staged publish");
    assert_eq!(published, target);

    assert_eq!(
        fs::read(target.join("report.json")).expect("read report"),
        b"v2-report-updated"
    );
    assert_eq!(
        fs::read(target.join("sub/plot.png")).expect("read plot"),
        b"v2-plot-updated"
    );
    assert_eq!(
        fs::read(target.join("new_file.csv")).expect("read csv"),
        b"a,b\n1,2\n"
    );
    assert_eq!(
        fs::read(target.join("new_sub/deep/extra.bin")).expect("read deep"),
        b"deep-bytes"
    );
    assert_eq!(
        fs::read(target.join("unrelated.txt")).expect("read unrelated"),
        b"keep-me"
    );
    assert_eq!(
        fs::read(target.join("other_dir/keep.txt")).expect("read other keep"),
        b"also-keep"
    );
    assert_no_staging_entries(tmp.path());
}

#[test]
fn rejects_invalid_targets_and_file_paths_without_mutating_disk() {
    let tmp = TempDir::new("invalid_inputs");
    let valid_files: &[(&str, &[u8])] = &[("ok.txt", b"ok")];

    // Invalid target directories.
    assert!(matches!(
        publish_staged_dir(Path::new(""), valid_files),
        Err(BridgeSupportError::InvalidPath(_))
    ));
    assert!(matches!(
        publish_staged_dir(&tmp.path().join("bad\ndir"), valid_files),
        Err(BridgeSupportError::InvalidPath(_))
    ));
    assert!(matches!(
        publish_staged_dir(&tmp.path().join("..").join("escape"), valid_files),
        Err(BridgeSupportError::InvalidPath(_))
    ));

    let blocking_file = tmp.path().join("not_a_dir");
    fs::write(&blocking_file, b"regular-file").expect("write blocking file");
    assert!(matches!(
        publish_staged_dir(&blocking_file, valid_files),
        Err(BridgeSupportError::InvalidPath(_))
    ));
    assert!(matches!(
        publish_staged_dir(&blocking_file.join("child"), valid_files),
        Err(BridgeSupportError::InvalidPath(_))
    ));
    assert_eq!(
        fs::read(&blocking_file).expect("read blocking file"),
        b"regular-file"
    );

    // Invalid relative file paths on a non-existent nested target must not create parents.
    let missing_nested = tmp.path().join("must_not_exist").join("job");
    let long_seg = "a".repeat(256);
    let abs_path = tmp.path().join("abs.txt");
    let abs_str = abs_path.to_string_lossy().into_owned();
    let bad_rel_paths: Vec<&str> = vec![
        "",
        ".",
        "..",
        "../escape.txt",
        "sub/../escape.txt",
        &abs_str,
        "sub\\file.txt",
        "bad\nfile.txt",
        ".hidden",
        "sub/.hidden",
        "trail.",
        "trail ",
        "a*b.txt",
        "C:evil",
        "CON",
        "nul.json",
        "sub/COM0.bin",
        "sub/LPT\u{b2}.log",
        &long_seg,
    ];
    for bad in bad_rel_paths {
        let res = publish_staged_dir(&missing_nested, &[(bad, b"data".as_slice())]);
        assert!(
            res.is_err(),
            "expected error for invalid relative path {bad:?}"
        );
        assert!(
            !tmp.path().join("must_not_exist").exists(),
            "parent directory was created for invalid path {bad:?}"
        );
    }

    // Duplicate paths (including `./` normalization) and file/directory prefix conflicts.
    let existing = tmp.path().join("existing_for_validation");
    fs::create_dir(&existing).expect("create existing");
    fs::write(existing.join("keep.txt"), b"intact").expect("write keep");
    let before = snapshot_tree(&existing);

    let duplicate_cases: &[&[(&str, &[u8])]] = &[
        &[("a.txt", b"1"), ("a.txt", b"2")],
        &[("./a.txt", b"1"), ("a.txt", b"2")],
        &[("sub/./x.txt", b"1"), ("sub/x.txt", b"2")],
    ];
    for case in duplicate_cases {
        let err = publish_staged_dir(&existing, case).expect_err("duplicate must fail");
        assert!(
            matches!(err, BridgeSupportError::InvalidArgument(_)),
            "expected InvalidArgument, got {err:?}"
        );
        assert_eq!(snapshot_tree(&existing), before);
    }

    let conflict_cases: &[&[(&str, &[u8])]] = &[
        &[("a", b"1"), ("a/b.txt", b"2")],
        &[("a/b.txt", b"2"), ("a", b"1")],
        &[("a/b", b"1"), ("a/b/c/d.txt", b"2")],
        &[("a/b/c/d.txt", b"2"), ("a/b", b"1")],
    ];
    for case in conflict_cases {
        let err = publish_staged_dir(&existing, case).expect_err("prefix conflict must fail");
        assert!(
            matches!(err, BridgeSupportError::InvalidPath(_)),
            "expected InvalidPath, got {err:?}"
        );
        assert_eq!(snapshot_tree(&existing), before);
    }
}

#[test]
fn existing_target_collisions_refuse_and_leave_target_untouched() {
    let tmp = TempDir::new("collisions");
    let target = tmp.path().join("job");
    fs::create_dir_all(&target).expect("create target");
    fs::write(target.join("first.json"), b"old-first").expect("write first");
    fs::create_dir(target.join("second.json")).expect("create blocking dir");
    fs::write(target.join("file_blocking_dir"), b"regular").expect("write blocking file");
    let before = snapshot_tree(&target);

    // Target file is a directory.
    let err = publish_staged_dir(
        &target,
        &[
            ("first.json", b"new-first".as_slice()),
            ("second.json", b"new-second".as_slice()),
        ],
    )
    .expect_err("dir collision must fail");
    assert!(
        matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("second.json")),
        "expected InvalidPath mentioning second.json, got {err:?}"
    );
    assert_eq!(snapshot_tree(&target), before);
    assert_no_staging_entries(tmp.path());

    // Intermediate directory is a regular file.
    let err = publish_staged_dir(
        &target,
        &[
            ("first.json", b"new-first".as_slice()),
            ("file_blocking_dir/child.txt", b"nope".as_slice()),
        ],
    )
    .expect_err("intermediate file collision must fail");
    assert!(
        matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("file_blocking_dir")),
        "expected InvalidPath mentioning file_blocking_dir, got {err:?}"
    );
    assert_eq!(snapshot_tree(&target), before);
    assert_no_staging_entries(tmp.path());
}

#[test]
fn fresh_target_failure_at_every_step_rolls_back_completely() {
    let files: &[(&str, &[u8])] = &[
        ("manifest.json", b"{\"step\":1}"),
        ("plots/curve.png", b"png-bytes"),
        ("nested/deep/data.bin", b"bin-bytes"),
    ];

    // Record the exact step sequence for a fresh publish with missing nested parents.
    let probe_tmp = TempDir::new("fresh_steps_probe");
    let probe_target = probe_tmp.path().join("p1").join("p2").join("job");
    let mut recorded_steps = Vec::new();
    publish_staged_dir_with_hook(&probe_target, files, |step| {
        recorded_steps.push(step);
        Ok(())
    })
    .expect("probe fresh publish");

    // Confirm every fresh-path phase was hit.
    assert!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::CreateParentDir(_)))
            .count()
            == 2
    );
    assert!(
        recorded_steps
            .iter()
            .any(|s| matches!(s, PublishStep::CreateStagingDir(_)))
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::WriteStagedFile { .. }))
            .count(),
        files.len()
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::SyncStagedFile { .. }))
            .count(),
        files.len()
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::RenameFreshTarget(_)))
            .count(),
        1
    );

    // Fail at every single recorded step index and verify 100% rollback.
    for (fail_at, expected_step) in recorded_steps.iter().enumerate() {
        let tmp = TempDir::new("fresh_fail_step");
        let target = tmp.path().join("p1").join("p2").join("job");
        let before_root = snapshot_tree(tmp.path());

        let mut step_idx = 0usize;
        let err = publish_staged_dir_with_hook(&target, files, |step| {
            let current = step_idx;
            step_idx += 1;
            if current == fail_at {
                return Err(BridgeSupportError::Io(format!(
                    "injected failure at fresh step {current}: {step:?}"
                )));
            }
            Ok(())
        })
        .expect_err("injected failure must fail publish");

        assert!(
            matches!(err, BridgeSupportError::Io(ref m) if m.contains("injected failure")),
            "unexpected error at step {fail_at}: {err:?}"
        );
        assert!(
            !target.exists(),
            "target must not exist after failure at step {fail_at} ({expected_step:?})",
        );
        assert_eq!(
            snapshot_tree(tmp.path()),
            before_root,
            "root directory mutated after failure at step {fail_at} ({expected_step:?})",
        );
    }
}

fn populate_existing_baseline(target: &Path) {
    fs::create_dir_all(target.join("sub")).expect("create sub");
    fs::create_dir_all(target.join("existing_sub")).expect("create existing_sub");
    fs::write(target.join("a.json"), b"v1-a-original").expect("write a.json");
    fs::write(target.join("sub/b.bin"), b"v1-b-original").expect("write sub/b.bin");
    fs::write(target.join("unrelated.txt"), b"untouched-unrelated").expect("write unrelated");
    fs::write(target.join("existing_sub/keep.txt"), b"keep-existing-sub").expect("write keep");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(target.join("a.json"), fs::Permissions::from_mode(0o640))
            .expect("set custom mode on a.json");
    }
}

#[test]
fn existing_target_failure_at_every_step_rolls_back_completely() {
    let files: &[(&str, &[u8])] = &[
        ("a.json", b"v2-a-new"),
        ("c_new.txt", b"v2-c-brand-new"),
        ("sub/b.bin", b"v2-b-new"),
        ("fresh_sub/deep/d_new.dat", b"v2-d-nested-new"),
        ("existing_sub/e_new.txt", b"v2-e-in-existing-sub"),
    ];

    // Record the exact step sequence for an existing-target publish.
    let probe_tmp = TempDir::new("existing_steps_probe");
    let probe_target = probe_tmp.path().join("job");
    populate_existing_baseline(&probe_target);

    let mut recorded_steps = Vec::new();
    publish_staged_dir_with_hook(&probe_target, files, |step| {
        recorded_steps.push(step);
        Ok(())
    })
    .expect("probe existing publish");

    assert!(
        recorded_steps
            .iter()
            .any(|s| matches!(s, PublishStep::CreateStagingDir(_)))
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::WriteStagedFile { .. }))
            .count(),
        files.len()
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::SyncStagedFile { .. }))
            .count(),
        files.len()
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::CreateBackupDir(_)))
            .count(),
        1
    );
    // `fresh_sub` and `fresh_sub/deep` are created; `sub` and `existing_sub` already exist.
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::CreateTargetSubdir(_)))
            .count(),
        2
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::BackupTarget { .. }))
            .count(),
        files.len()
    );
    assert_eq!(
        recorded_steps
            .iter()
            .filter(|s| matches!(s, PublishStep::SwapTarget { .. }))
            .count(),
        files.len()
    );

    // Fail at EVERY SINGLE recorded step index and verify 100% rollback!
    for (fail_at, expected_step) in recorded_steps.iter().enumerate() {
        let tmp = TempDir::new("existing_fail_step");
        let target = tmp.path().join("job");
        populate_existing_baseline(&target);
        let before_root = snapshot_tree(tmp.path());

        let mut step_idx = 0usize;
        let err = publish_staged_dir_with_hook(&target, files, |step| {
            let current = step_idx;
            step_idx += 1;
            if current == fail_at {
                return Err(BridgeSupportError::Io(format!(
                    "injected failure at existing step {current}: {step:?}"
                )));
            }
            Ok(())
        })
        .expect_err("injected failure must fail publish");

        assert!(
            matches!(err, BridgeSupportError::Io(ref m) if m.contains("injected failure")),
            "unexpected error at step {fail_at}: {err:?}"
        );
        assert_eq!(
            snapshot_tree(tmp.path()),
            before_root,
            "filesystem not restored after failure at step {fail_at} ({expected_step:?})",
        );
        assert_no_staging_entries(tmp.path());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(target.join("a.json"))
                .expect("stat restored a.json")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o640,
                "original permissions of a.json were lost after rollback at step {fail_at} ({expected_step:?})",
            );
        }
    }
}

#[test]
fn concurrent_midflight_mutations_trigger_detection_and_complete_rollback() {
    // 1. Fresh target appears concurrently right before final rename.
    let tmp_fresh = TempDir::new("toctou_fresh");
    let fresh_target = tmp_fresh.path().join("job");
    let err =
        publish_staged_dir_with_hook(&fresh_target, &[("a.txt", b"staged".as_slice())], |step| {
            if let PublishStep::RenameFreshTarget(ref path) = step {
                fs::create_dir(path).expect("concurrent dir creation");
                fs::write(path.join("winner.txt"), b"concurrent").expect("write concurrent file");
            }
            Ok(())
        })
        .expect_err("concurrent target creation must fail");
    assert!(matches!(err, BridgeSupportError::Io(_)), "got {err:?}");
    assert_eq!(
        fs::read(fresh_target.join("winner.txt")).expect("read winner"),
        b"concurrent"
    );
    assert!(!fresh_target.join("a.txt").exists());
    assert_no_staging_entries(tmp_fresh.path());

    // 2. Existing target: after file 0 is overwritten and file 1 is newly installed,
    //    file 2 turns into a directory mid-flight before backup -> full rollback.
    let tmp_dir = TempDir::new("toctou_dir");
    let target = tmp_dir.path().join("job");
    fs::create_dir(&target).expect("create target");
    fs::write(target.join("a.json"), b"old-a").expect("write old a");
    fs::write(target.join("c.json"), b"old-c").expect("write old c");

    let target_clone = target.clone();
    let err = publish_staged_dir_with_hook(
        &target,
        &[
            ("a.json", b"new-a".as_slice()),
            ("new_sub/b.json", b"new-b".as_slice()),
            ("c.json", b"new-c".as_slice()),
        ],
        |step| {
            if let PublishStep::BackupTarget { index: 2, .. } = step {
                fs::remove_file(target_clone.join("c.json")).expect("remove c");
                fs::create_dir(target_clone.join("c.json")).expect("replace c with dir");
            }
            Ok(())
        },
    )
    .expect_err("mid-flight directory replacement must fail");
    assert!(
        matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("c.json")),
        "got {err:?}"
    );
    assert_eq!(
        fs::read(target.join("a.json")).expect("read rolled-back a"),
        b"old-a"
    );
    assert!(!target.join("new_sub").exists());
    assert!(target.join("c.json").is_dir());
    assert_no_staging_entries(tmp_dir.path());

    // 3. Unix: mid-flight symlink replacement on file 2 rolls back earlier swaps without touching symlink target.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let tmp_sym = TempDir::new("toctou_symlink");
        let victim = tmp_sym.path().join("victim.txt");
        fs::write(&victim, b"precious-secret").expect("write victim");
        let target = tmp_sym.path().join("job");
        fs::create_dir(&target).expect("create target");
        fs::write(target.join("a.json"), b"old-a").expect("write old a");
        fs::write(target.join("c.json"), b"old-c").expect("write old c");

        let target_clone = target.clone();
        let victim_clone = victim.clone();
        let err = publish_staged_dir_with_hook(
            &target,
            &[
                ("a.json", b"new-a".as_slice()),
                ("b_new.json", b"new-b".as_slice()),
                ("c.json", b"new-c".as_slice()),
            ],
            |step| {
                if let PublishStep::BackupTarget { index: 2, .. } = step {
                    fs::remove_file(target_clone.join("c.json")).expect("remove c");
                    symlink(&victim_clone, target_clone.join("c.json"))
                        .expect("replace c with symlink");
                }
                Ok(())
            },
        )
        .expect_err("mid-flight symlink replacement must fail");
        assert!(
            matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("symlink")),
            "got {err:?}"
        );
        assert_eq!(
            fs::read(target.join("a.json")).expect("read rolled-back a"),
            b"old-a"
        );
        assert!(!target.join("b_new.json").exists());
        assert_eq!(fs::read(&victim).expect("read victim"), b"precious-secret");
        assert_no_staging_entries(tmp_sym.path());
    }
}

#[cfg(unix)]
#[test]
fn unix_refuses_symlinks_including_trailing_slash_and_dot_variants() {
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlinks");
    let victim_dir = tmp.path().join("victim_dir");
    fs::create_dir(&victim_dir).expect("create victim_dir");
    fs::write(victim_dir.join("keep.txt"), b"precious").expect("write victim keep");
    let victim_before = snapshot_tree(&victim_dir);

    let link_dir = tmp.path().join("link_dir");
    symlink(&victim_dir, &link_dir).expect("create dir symlink");

    let files: &[(&str, &[u8])] = &[("out.json", b"{\"x\":1}")];

    // Direct symlink target_dir and POSIX trailing slash / dot variants.
    for suffix in ["", "/", "/.", "/./", "//"] {
        let mut raw = OsString::from(link_dir.as_os_str());
        raw.push(suffix);
        let candidate = PathBuf::from(raw);
        let err = publish_staged_dir(&candidate, files).expect_err("symlink target must fail");
        assert!(
            matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("symlink")),
            "suffix {suffix:?}: got {err:?}"
        );
        assert_eq!(snapshot_tree(&victim_dir), victim_before);
    }

    // Non-existent nested target beneath a symlinked parent.
    let err = publish_staged_dir(&link_dir.join("sub").join("job"), files)
        .expect_err("symlinked parent must fail");
    assert!(
        matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("symlink")),
        "got {err:?}"
    );
    assert_eq!(snapshot_tree(&victim_dir), victim_before);

    // Symlink intermediate subdirectory inside an existing real target_dir.
    let real_target = tmp.path().join("real_target");
    fs::create_dir(&real_target).expect("create real_target");
    fs::write(real_target.join("a.json"), b"v1").expect("write a.json");
    symlink(&victim_dir, real_target.join("link_sub")).expect("create link_sub");
    let target_before = snapshot_tree(&real_target);

    let err = publish_staged_dir(
        &real_target,
        &[
            ("a.json", b"v2".as_slice()),
            ("link_sub/evil.txt", b"overwrite".as_slice()),
        ],
    )
    .expect_err("symlinked subdir must fail");
    assert!(
        matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("symlink")),
        "got {err:?}"
    );
    assert_eq!(snapshot_tree(&real_target), target_before);
    assert_eq!(snapshot_tree(&victim_dir), victim_before);

    // Symlink existing target file and dangling/broken symlink target file.
    let victim_file = tmp.path().join("victim_file.txt");
    fs::write(&victim_file, b"secret-file").expect("write victim_file");
    symlink(&victim_file, real_target.join("sym_target.txt")).expect("create file symlink");
    symlink(
        tmp.path().join("does_not_exist"),
        real_target.join("dangling.txt"),
    )
    .expect("create dangling symlink");
    let target_before = snapshot_tree(&real_target);

    for sym_name in ["sym_target.txt", "dangling.txt"] {
        let err = publish_staged_dir(
            &real_target,
            &[
                ("a.json", b"v2".as_slice()),
                (sym_name, b"overwrite".as_slice()),
            ],
        )
        .expect_err("symlink file target must fail");
        assert!(
            matches!(err, BridgeSupportError::InvalidPath(ref m) if m.contains("symlink")),
            "for {sym_name}: got {err:?}"
        );
        assert_eq!(snapshot_tree(&real_target), target_before);
        assert_eq!(fs::read(&victim_file).expect("read victim"), b"secret-file");
    }
    assert_no_staging_entries(tmp.path());
}

#[cfg(unix)]
struct ModeGuard {
    path: PathBuf,
    restore_mode: u32,
}

#[cfg(unix)]
impl ModeGuard {
    fn set(path: &Path, mode: u32, restore_mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set permissions");
        Self {
            path: path.to_path_buf(),
            restore_mode,
        }
    }
}

#[cfg(unix)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.restore_mode));
    }
}

#[cfg(unix)]
fn unix_enforces_dir_readonly(probe_root: &Path) -> bool {
    let probe = probe_root.join("perm_probe");
    fs::create_dir(&probe).expect("create perm probe");
    let _guard = ModeGuard::set(&probe, 0o555, 0o755);
    let write_res = fs::write(probe.join("test"), b"x");
    write_res.is_err()
}

#[cfg(unix)]
#[test]
fn unix_permission_errors_leave_target_untouched_and_rollback_mid_swap() {
    let tmp = TempDir::new("permissions");
    if !unix_enforces_dir_readonly(tmp.path()) {
        // Running as root or under a filesystem that ignores mode 0555.
        return;
    }

    // Case A: Read-only parent for fresh target fails cleanly with no staging dir.
    let ro_parent = tmp.path().join("ro_parent");
    fs::create_dir(&ro_parent).expect("create ro_parent");
    {
        let _guard = ModeGuard::set(&ro_parent, 0o555, 0o755);
        let err = publish_staged_dir(
            &ro_parent.join("fresh_job"),
            &[("a.json", b"v1".as_slice())],
        )
        .expect_err("read-only parent must fail");
        assert!(matches!(err, BridgeSupportError::Io(_)), "got {err:?}");
        assert!(!ro_parent.join("fresh_job").exists());
    }
    assert!(snapshot_tree(&ro_parent).is_empty());

    // Case B: Read-only existing target fails cleanly without modifying existing files.
    let ro_target = tmp.path().join("ro_target");
    fs::create_dir(&ro_target).expect("create ro_target");
    fs::write(ro_target.join("a.json"), b"v1").expect("write a.json");
    let before_ro_target = snapshot_tree(&ro_target);
    {
        let _guard = ModeGuard::set(&ro_target, 0o555, 0o755);
        let err = publish_staged_dir(&ro_target, &[("a.json", b"v2".as_slice())])
            .expect_err("read-only existing target must fail");
        assert!(matches!(err, BridgeSupportError::Io(_)), "got {err:?}");
    }
    assert_eq!(snapshot_tree(&ro_target), before_ro_target);

    // Case C: Read-only parent with WRITABLE existing target SUCCEEDS (staging is inside target).
    let ro_parent_with_rw_child = tmp.path().join("ro_parent_rw_child");
    let rw_target = ro_parent_with_rw_child.join("writable_job");
    fs::create_dir_all(&rw_target).expect("create rw_target");
    fs::write(rw_target.join("a.json"), b"v1").expect("write v1");
    {
        let _guard = ModeGuard::set(&ro_parent_with_rw_child, 0o555, 0o755);
        publish_staged_dir(
            &rw_target,
            &[
                ("a.json", b"v2".as_slice()),
                ("b.json", b"added".as_slice()),
            ],
        )
        .expect("writable existing target under read-only parent must succeed");
    }
    assert_eq!(fs::read(rw_target.join("a.json")).expect("read a"), b"v2");
    assert_eq!(
        fs::read(rw_target.join("b.json")).expect("read b"),
        b"added"
    );
    assert_no_staging_entries(&ro_parent_with_rw_child);

    // Case D: Real mid-swap PermissionDenied in a read-only nested subdirectory rolls back
    // earlier swapped files AND newly created subdirectories cleanly.
    let mid_target = tmp.path().join("mid_swap_ro_subdir");
    fs::create_dir_all(mid_target.join("locked")).expect("create locked subdir");
    fs::write(mid_target.join("a.json"), b"v1-a").expect("write v1-a");
    fs::write(mid_target.join("locked/secret.txt"), b"v1-locked").expect("write v1-locked");
    let before_mid = snapshot_tree(&mid_target);
    {
        let _guard = ModeGuard::set(&mid_target.join("locked"), 0o555, 0o755);
        let err = publish_staged_dir(
            &mid_target,
            &[
                ("a.json", b"v2-a".as_slice()),
                ("new_sub/added.txt", b"v2-added".as_slice()),
                ("locked/secret.txt", b"v2-locked".as_slice()),
            ],
        )
        .expect_err("read-only subdir mid-swap must fail");
        assert!(matches!(err, BridgeSupportError::Io(_)), "got {err:?}");
    }
    assert_eq!(
        snapshot_tree(&mid_target),
        before_mid,
        "mid-swap permission error did not roll back target completely"
    );
    assert_no_staging_entries(&mid_target);
}

#[test]
fn failed_restore_preserves_staging_and_reports_backup_path() {
    // Subcase 1: single file `a.json` moved to backup, then a directory appears
    // at `target/a.json` at `SwapTarget { index: 0 }`; both install and restore
    // fail, and the original bytes must survive at the reported backup path.
    let tmp = TempDir::new("failed_restore_single");
    let target = tmp.path().join("job");
    fs::create_dir(&target).expect("create target");
    fs::write(target.join("a.json"), b"v1-a-precious").expect("write original a.json");
    fs::write(target.join("unrelated.txt"), b"keep-me").expect("write unrelated");

    let target_clone = target.clone();
    let mut staging_dir: Option<PathBuf> = None;
    let mut backup_dir: Option<PathBuf> = None;
    let err = publish_staged_dir_with_hook(
        &target,
        &[("a.json", b"v2-a-replacement".as_slice())],
        |step| {
            match step {
                PublishStep::CreateStagingDir(path) => staging_dir = Some(path),
                PublishStep::CreateBackupDir(path) => backup_dir = Some(path),
                PublishStep::SwapTarget { index: 0, .. } => {
                    fs::create_dir(target_clone.join("a.json"))
                        .expect("block target/a.json with a directory");
                }
                _ => {}
            }
            Ok(())
        },
    )
    .expect_err("install and restore over directory obstacle must fail");

    let staging_dir = staging_dir.expect("staging dir captured");
    let backup_file = backup_dir.expect("backup dir captured").join("a.json");
    let err_msg = err.to_string();
    assert!(
        matches!(err, BridgeSupportError::Io(_)),
        "expected Io error, got {err:?}"
    );
    assert!(
        err_msg.contains(&backup_file.display().to_string()),
        "error must report backup path {}: {err_msg}",
        backup_file.display()
    );
    assert!(
        err_msg.contains(&staging_dir.display().to_string()),
        "error must report preserved staging dir {}: {err_msg}",
        staging_dir.display()
    );
    assert!(
        backup_file.is_file(),
        "backup file {} was deleted despite failed restore",
        backup_file.display()
    );
    assert_eq!(
        fs::read(&backup_file).expect("read preserved backup"),
        b"v1-a-precious"
    );
    assert!(target.join("a.json").is_dir());
    assert_eq!(
        fs::read(target.join("unrelated.txt")).expect("read unrelated"),
        b"keep-me"
    );

    // Subcase 2: multi-file publish where file 0 already swapped and file 1's
    // restore is blocked. File 0 must still be restored to its original bytes
    // while file 1's original bytes survive at the reported backup path.
    let tmp_multi = TempDir::new("failed_restore_multi");
    let multi_target = tmp_multi.path().join("job");
    fs::create_dir(&multi_target).expect("create multi target");
    fs::write(multi_target.join("a.json"), b"v1-a").expect("write a.json");
    fs::write(multi_target.join("b.json"), b"v1-b").expect("write b.json");

    let multi_clone = multi_target.clone();
    let mut multi_backup_dir: Option<PathBuf> = None;
    let err = publish_staged_dir_with_hook(
        &multi_target,
        &[
            ("a.json", b"v2-a".as_slice()),
            ("new_sub/c.json", b"v2-c".as_slice()),
            ("b.json", b"v2-b".as_slice()),
        ],
        |step| {
            match step {
                PublishStep::CreateBackupDir(path) => multi_backup_dir = Some(path),
                PublishStep::SwapTarget { index: 2, .. } => {
                    fs::create_dir(multi_clone.join("b.json"))
                        .expect("block target/b.json with a directory");
                }
                _ => {}
            }
            Ok(())
        },
    )
    .expect_err("multi-file install and restore over directory obstacle must fail");

    let backup_b = multi_backup_dir
        .expect("backup dir captured")
        .join("b.json");
    let err_msg = err.to_string();
    assert!(
        err_msg.contains(&backup_b.display().to_string()),
        "error must report backup path {}: {err_msg}",
        backup_b.display()
    );
    assert_eq!(
        fs::read(multi_target.join("a.json")).expect("read restored a.json"),
        b"v1-a"
    );
    assert!(
        !multi_target.join("new_sub").exists(),
        "newly created subdir must still be removed on partial rollback"
    );
    assert_eq!(
        fs::read(&backup_b).expect("read preserved backup b.json"),
        b"v1-b"
    );
}

#[test]
fn drop_unwind_preserves_staging_when_restore_fails_and_cleans_up_when_restore_succeeds() {
    // Unwind with failed restore: `SwapRollbackGuard::drop` fails to restore
    // `a.json`, disarms `StagingDirGuard`, and the backup survives on disk.
    let tmp_fail = TempDir::new("unwind_failed_restore");
    let target_fail = tmp_fail.path().join("job");
    fs::create_dir(&target_fail).expect("create target");
    fs::write(target_fail.join("a.json"), b"v1-a-unwind-precious").expect("write a.json");

    let mut backup_dir: Option<PathBuf> = None;
    let target_clone = target_fail.clone();
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ =
            publish_staged_dir_with_hook(&target_fail, &[("a.json", b"v2-a".as_slice())], |step| {
                match step {
                    PublishStep::CreateBackupDir(path) => backup_dir = Some(path),
                    PublishStep::SwapTarget { index: 0, .. } => {
                        fs::create_dir(target_clone.join("a.json"))
                            .expect("block target/a.json with a directory");
                        panic!("simulated panic with blocked restore");
                    }
                    _ => {}
                }
                Ok(())
            });
    }));
    assert!(unwind.is_err(), "expected simulated panic to unwind");

    let backup_file = backup_dir.expect("backup dir captured").join("a.json");
    assert!(
        backup_file.is_file(),
        "drop path must preserve staging backup at {}",
        backup_file.display()
    );
    assert_eq!(
        fs::read(&backup_file).expect("read backup after unwind"),
        b"v1-a-unwind-precious"
    );

    // Unwind with successful restore: `SwapRollbackGuard::drop` restores
    // `a.json` and `StagingDirGuard::drop` removes the staging directory.
    let tmp_ok = TempDir::new("unwind_clean_restore");
    let target_ok = tmp_ok.path().join("job");
    fs::create_dir(&target_ok).expect("create target");
    fs::write(target_ok.join("a.json"), b"v1-a-clean").expect("write a.json");
    fs::write(target_ok.join("b.json"), b"v1-b-clean").expect("write b.json");
    let before = snapshot_tree(&target_ok);

    let unwind_ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = publish_staged_dir_with_hook(
            &target_ok,
            &[
                ("a.json", b"v2-a".as_slice()),
                ("b.json", b"v2-b".as_slice()),
            ],
            |step| {
                if let PublishStep::SwapTarget { index: 1, .. } = step {
                    panic!("simulated panic with clean restore");
                }
                Ok(())
            },
        );
    }));
    assert!(unwind_ok.is_err(), "expected simulated panic to unwind");
    assert_eq!(snapshot_tree(&target_ok), before);
    assert_no_staging_entries(tmp_ok.path());
}

#[cfg(unix)]
#[test]
fn unix_reports_staging_cleanup_failure_after_successful_swap() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("cleanup_failure_on_success");
    if !unix_enforces_dir_readonly(tmp.path()) {
        return;
    }

    let target = tmp.path().join("job");
    fs::create_dir(&target).expect("create target");
    fs::write(target.join("a.json"), b"v1-old").expect("write v1");

    let mut staging_dir: Option<PathBuf> = None;
    let res = publish_staged_dir_with_hook(&target, &[("a.json", b"v2-new".as_slice())], |step| {
        match step {
            PublishStep::CreateStagingDir(path) => staging_dir = Some(path),
            PublishStep::SwapTarget { index: 0, .. } => {
                // Make the staging root read-only while `payload/` remains
                // writable so the final rename succeeds, then removing the
                // staging directory fails with PermissionDenied.
                let staging = staging_dir.as_ref().expect("staging dir captured");
                fs::set_permissions(staging, fs::Permissions::from_mode(0o555))
                    .expect("chmod staging dir read-only");
            }
            _ => {}
        }
        Ok(())
    });

    let staging_dir = staging_dir.expect("staging dir captured");
    // Restore write permission immediately so `TempDir::drop` can clean up.
    let _ = fs::set_permissions(&staging_dir, fs::Permissions::from_mode(0o755));

    let err = res.expect_err("persistent staging cleanup failure must be reported");
    let err_msg = err.to_string();
    assert!(
        matches!(err, BridgeSupportError::Io(_)),
        "expected Io error, got {err:?}"
    );
    assert!(
        err_msg.contains(&staging_dir.display().to_string()),
        "error must report leftover staging dir {}: {err_msg}",
        staging_dir.display()
    );
    assert!(
        err_msg.contains("published files"),
        "error should indicate files were published before cleanup failed: {err_msg}"
    );
    assert_eq!(
        fs::read(target.join("a.json")).expect("read published a.json"),
        b"v2-new"
    );
    assert!(
        staging_dir.exists(),
        "staging dir should still exist when cleanup failed"
    );
}
