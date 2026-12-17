use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{
    AssetDb, AssetDbError, AssetId, AssetKind, migrate_manifest_v1_to_v2, sha256_hex,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "asset_db_test_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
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

#[test]
fn live_texture_edit_notifies_engine_and_dcc_subscribers() {
    let mut db = AssetDb::new();
    let engine_sub = db.subscribe("game-engine", None);
    let dcc_sub = db.subscribe("dcc-viewport", Some(AssetKind::Texture));

    let albedo_id = db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![255, 0, 0, 255],
        BTreeMap::new(),
    );

    assert_eq!(db.drain_events(engine_sub).len(), 1);
    assert_eq!(db.drain_events(dcc_sub).len(), 1);

    // Identical write should be deduplicated without bumping version.
    db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![255, 0, 0, 255],
        BTreeMap::new(),
    );
    assert!(db.drain_events(engine_sub).is_empty());

    // Edit texture in Image Studio -> propagates live to Engine & DCC subscribers.
    db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![0, 255, 128, 255],
        BTreeMap::new(),
    );

    let eng_events = db.drain_events(engine_sub);
    let dcc_events = db.drain_events(dcc_sub);
    assert_eq!(eng_events.len(), 1);
    assert_eq!(dcc_events.len(), 1);
    assert_eq!(eng_events[0].id, albedo_id);
    assert_eq!(eng_events[0].version, 2);
    assert_eq!(dcc_events[0].content_hash, eng_events[0].content_hash);
    assert_eq!(db.get(albedo_id).unwrap().payload.as_slice(), &[0, 255, 128, 255]);
}

#[test]
fn dependency_graph_propagates_and_rejects_cycles() {
    let mut db = AssetDb::new();
    let tex = db.upsert("tex/metal.png", AssetKind::Texture, vec![1, 2], BTreeMap::new());
    let mat = db.upsert("mat/steel.mat", AssetKind::Material, vec![3, 4], BTreeMap::new());
    let mesh = db.upsert("mesh/bracket.msh", AssetKind::Mesh, vec![5, 6], BTreeMap::new());

    db.add_dependency(mat, tex).expect("mat -> tex");
    db.add_dependency(mesh, mat).expect("mesh -> mat");

    let sub = db.subscribe("renderer", None);
    let _ = db.drain_events(sub);

    // Editing root texture emits primary event + transitive invalidations for mat & mesh.
    db.upsert("tex/metal.png", AssetKind::Texture, vec![9, 9], BTreeMap::new());
    let events = db.drain_events(sub);
    assert_eq!(events.len(), 3);
    assert!(!events[0].is_transitive);
    assert!(events[1].is_transitive && events[2].is_transitive);

    // Adding back-edge tex -> mesh forms cycle mesh -> mat -> tex -> mesh.
    let err = db.add_dependency(tex, mesh).unwrap_err();
    assert!(matches!(err, AssetDbError::CycleDetected { .. }));
}

#[test]
fn schema_v1_to_v2_migration_deterministic_and_idempotent() {
    let v1 = "schema=v1\nmesh/hull.msh | Mesh | 3\ntex/albedo.png | Texture | 1\n";
    let v2 = migrate_manifest_v1_to_v2(v1).expect("v1 migration");
    assert!(v2.starts_with("schema=v2\n"));
    let al_pos = v2.find("tex/albedo.png").unwrap();
    let hu_pos = v2.find("mesh/hull.msh").unwrap();
    assert!(hu_pos < al_pos, "expected lexicographical URI ordering");
    assert!(v2.contains("checksum="));

    let v2_again = migrate_manifest_v1_to_v2(&v2).expect("idempotent");
    assert_eq!(v2_again, v2);
}

#[test]
fn missing_dependency_target_rejected() {
    let mut db = AssetDb::new();
    let tex = db.upsert("tex/a.png", AssetKind::Texture, vec![1], BTreeMap::new());
    let err = db.add_dependency(tex, asset_db::AssetId(999)).unwrap_err();
    assert!(matches!(err, AssetDbError::NotFound(_)));
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

fn check_store_ids(mut db: AssetDb, count: u8) {
    let dir = TempDir::new("constructor");
    for i in 0..count {
        db.upsert(
            format!("tex/{i}"),
            AssetKind::Texture,
            vec![i, 2, 3, 255],
            BTreeMap::new(),
        );
    }
    db.save_to_dir(dir.path()).unwrap();
    let mut loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    assert_eq!(loaded.asset_count(), usize::from(count));
    let next = loaded.upsert("tex/next", AssetKind::Texture, vec![42], BTreeMap::new());
    assert_eq!(next, AssetId(u64::from(count) + 1));
    for i in 0..count {
        let record = loaded.get_by_uri(&format!("tex/{i}")).unwrap();
        assert_eq!(record.id, AssetId(u64::from(i) + 1));
        assert_eq!(record.payload.as_slice(), [i, 2, 3, 255]);
    }
}

#[test]
fn empty_stores_allocate_one_after_reload() {
    check_store_ids(AssetDb::new(), 0);
    check_store_ids(AssetDb::default(), 0);
}

#[test]
fn populated_stores_preserve_ids_and_advance_after_reload() {
    for count in [1, 3] {
        check_store_ids(AssetDb::new(), count);
        check_store_ids(AssetDb::default(), count);
    }
}

#[test]
fn pinned_revision_rejects_stale_fields_and_stale_store() {
    let dir = TempDir::new("revision");
    let mut db = AssetDb::new();
    let uri = "textures://hero/painted_albedo.png";
    let bytes = vec![3, 4, 5, 255];
    let mut meta = BTreeMap::from([
        ("format".into(), "rgba8".into()),
        ("width".into(), "1".into()),
        ("height".into(), "1".into()),
        ("space".into(), "sRGB".into()),
    ]);
    let id = db.upsert(uri, AssetKind::Texture, bytes.clone(), meta.clone());
    let pin = db.save_revision(dir.path(), id).unwrap();
    assert_eq!((pin.id, pin.version, pin.kind), (id, 1, AssetKind::Texture));
    assert_eq!(pin.uri, uri);
    assert_eq!(pin.metadata, meta);
    assert_eq!(pin.format(), Some("rgba8"));
    assert_eq!(pin.payload_sha256, sha256_hex(&bytes));
    let manifest = fs::read_to_string(dir.path().join("manifest.txt")).unwrap();
    let (body, _) = manifest.split_once("manifest_sha256=").unwrap();
    assert_eq!(pin.manifest_sha256, sha256_hex(body.as_bytes()));
    let restored = AssetDb::load_revision(dir.path(), &pin).unwrap();
    assert_eq!(restored.get(id).unwrap().payload.as_slice(), bytes);

    // A session can carry stale binding fields even if its manifest hash is current.
    let wrong = |edit: fn(&mut asset_db::AssetRevision)| {
        let mut stale = pin.clone();
        edit(&mut stale);
        assert!(matches!(
            AssetDb::load_revision(dir.path(), &stale),
            Err(AssetDbError::RevisionMismatch(_))
        ));
    };
    wrong(|r| r.version += 1);
    wrong(|r| r.id = AssetId(0));
    wrong(|r| r.uri.push_str(".copy"));
    wrong(|r| r.kind = AssetKind::Mesh);
    wrong(|r| r.payload_sha256 = sha256_hex(b"stale"));
    wrong(|r| *r.metadata.get_mut("format").unwrap() = "png".into());
    wrong(|r| *r.metadata.get_mut("space").unwrap() = "linear".into());

    // Same source, different surrounding store. Only the manifest digest distinguishes them.
    db.upsert("scene", AssetKind::Scene, vec![42], BTreeMap::new());
    db.save_to_dir(dir.path()).unwrap();
    assert!(matches!(
        AssetDb::load_revision(dir.path(), &pin),
        Err(AssetDbError::RevisionMismatch(_))
    ));
    meta.insert("space".into(), "linear".into());
    assert_eq!(db.upsert(uri, AssetKind::Texture, bytes, meta), id);
    let current = db.save_revision(dir.path(), id).unwrap();
    assert_eq!(current.version, 2);
    assert_eq!(current.payload_sha256, pin.payload_sha256);
    assert_ne!(current.metadata, pin.metadata);
    assert_ne!(current.manifest_sha256, pin.manifest_sha256);
    let loaded = AssetDb::load_revision(dir.path(), &current).unwrap();
    assert_eq!(loaded.get(id).unwrap().metadata["space"], "linear");
}

#[test]
fn failed_blob_stage_keeps_prior_manifest_and_rejects_bad_inputs() {
    let dir = TempDir::new("stage");
    let mut db = AssetDb::new();
    let source = db.upsert("src", AssetKind::Texture, vec![1], BTreeMap::new());
    let old = db.save_revision(dir.path(), source).unwrap();
    let manifest = dir.path().join("manifest.txt");
    let committed = fs::read_to_string(&manifest).unwrap();
    db.upsert("src", AssetKind::Texture, vec![2], BTreeMap::new());
    db.upsert("other", AssetKind::Mesh, vec![3], BTreeMap::new());
    let blobs = dir.path().join("blobs");
    let staged = blobs.join(sha256_hex(&[2]));
    assert!(matches!(
        db.save_revision(dir.path(), AssetId(99)),
        Err(AssetDbError::NotFound(_))
    ));
    assert!(!staged.exists());
    // The first new blob succeeds. Block the second with a directory at its final path.
    let blocker = blobs.join(sha256_hex(&[3]));
    fs::create_dir(&blocker).unwrap();
    assert!(matches!(db.save_revision(dir.path(), source), Err(AssetDbError::Io { .. })));
    assert_eq!(fs::read(&staged).unwrap(), [2]);
    assert_eq!(fs::read_to_string(&manifest).unwrap(), committed);
    let active = AssetDb::load_revision(dir.path(), &old).unwrap();
    assert_eq!(active.asset_count(), 1);
    assert_eq!(active.get(source).unwrap().payload.as_slice(), [1]);

    fs::remove_dir(&blocker).unwrap();
    let new = db.save_revision(dir.path(), source).unwrap();
    assert_eq!(AssetDb::load_revision(dir.path(), &new).unwrap().asset_count(), 2);
    fs::write(&staged, [9]).unwrap();
    assert!(matches!(
        AssetDb::load_revision(dir.path(), &new),
        Err(AssetDbError::HashMismatch { .. })
    ));
    fs::remove_file(&staged).unwrap();
    assert!(matches!(AssetDb::load_revision(dir.path(), &new), Err(AssetDbError::Io { .. })));
    assert_eq!(active.get(source).unwrap().payload.as_slice(), [1]);
}

#[cfg(windows)]
#[test]
fn sharing_violation_at_manifest_commit_keeps_old_revision() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new("busy");
    let mut db = AssetDb::new();
    let id = db.upsert("src", AssetKind::Texture, vec![1], BTreeMap::new());
    let old = db.save_revision(dir.path(), id).unwrap();
    let path = dir.path().join("manifest.txt");
    // Allow readers but deny replacement of the committed manifest.
    let reader = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    db.upsert("src", AssetKind::Texture, vec![2], BTreeMap::new());
    assert!(matches!(db.save_revision(dir.path(), id), Err(AssetDbError::Io { path: p, .. }) if p == path));
    assert_eq!(fs::read(dir.path().join("blobs").join(sha256_hex(&[2]))).unwrap(), [2]);
    assert_eq!(AssetDb::load_revision(dir.path(), &old).unwrap().get(id).unwrap().version, 1);
    drop(reader);
    let new = db.save_revision(dir.path(), id).unwrap();
    assert_eq!(AssetDb::load_revision(dir.path(), &new).unwrap().get(id).unwrap().version, 2);
}

#[cfg(unix)]
fn sorted_dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
#[test]
fn read_only_store_permissions_fail_before_commit_and_keep_old_revision() {
    use std::os::unix::fs::PermissionsExt;

    struct UnixModeGuard {
        path: PathBuf,
        original_mode: u32,
    }

    impl UnixModeGuard {
        fn set(path: &Path, mode: u32) -> Self {
            let original_mode = fs::metadata(path).expect("stat path").permissions().mode();
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .expect("set unix permissions");
            Self {
                path: path.to_path_buf(),
                original_mode,
            }
        }
    }

    impl Drop for UnixModeGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.original_mode));
        }
    }

    // Running as root (or with CAP_DAC_OVERRIDE) bypasses Unix mode bits.
    {
        let probe_dir = TempDir::new("unix_ro_probe");
        let probe_file = probe_dir.path().join("probe");
        fs::write(&probe_file, b"probe").expect("write perm probe");
        let _guard = UnixModeGuard::set(&probe_file, 0o000);
        if fs::read(&probe_file).is_ok() {
            eprintln!(
                "skipping read_only_store_permissions_fail_before_commit_and_keep_old_revision: process bypasses Unix permission bits (e.g. root)"
            );
            return;
        }
    }

    let dir = TempDir::new("unix_ro");
    let mut db = AssetDb::new();
    let id = db.upsert("src", AssetKind::Texture, vec![1], BTreeMap::new());
    let old = db.save_revision(dir.path(), id).unwrap();
    let manifest_path = dir.path().join("manifest.txt");
    let lock_path = dir.path().join("store.lock");
    let committed_manifest = fs::read(&manifest_path).unwrap();
    let blobs_dir = dir.path().join("blobs");
    let v1_sha = sha256_hex(&[1]);
    let v2_sha = sha256_hex(&[2]);
    let v2_blob_path = blobs_dir.join(&v2_sha);

    db.upsert("src", AssetKind::Texture, vec![2], BTreeMap::new());

    // 1. Read-only blobs/ fails at pre-commit blob staging (`blobs/<v2_sha>`) while keeping v1 intact.
    {
        let _blobs_ro = UnixModeGuard::set(&blobs_dir, 0o555);
        let err = db.save_revision(dir.path(), id).unwrap_err();
        assert!(
            matches!(err, AssetDbError::Io { ref path, .. } if path == &v2_blob_path),
            "expected Io error at {}, got {err:?}",
            v2_blob_path.display()
        );
        assert_eq!(fs::read(&manifest_path).unwrap(), committed_manifest);
        assert_eq!(
            sorted_dir_entries(dir.path()),
            vec!["blobs", "manifest.txt", "store.lock.guard"]
        );
        assert_eq!(sorted_dir_entries(&blobs_dir), vec![v1_sha.clone()]);
        let active = AssetDb::load_revision(dir.path(), &old).unwrap();
        assert_eq!(active.get(id).unwrap().version, 1);
        assert_eq!(active.get(id).unwrap().payload.as_slice(), [1]);
    }

    // 2. Read-only store root fails pre-commit at `store.lock` acquisition before blob staging,
    //    while readers still load the committed v1 revision.
    {
        let _dir_ro = UnixModeGuard::set(dir.path(), 0o555);
        let err = db.save_revision(dir.path(), id).unwrap_err();
        assert!(
            matches!(err, AssetDbError::Io { ref path, .. } if path == &lock_path),
            "expected Io error at {}, got {err:?}",
            lock_path.display()
        );
        assert_eq!(fs::read(&manifest_path).unwrap(), committed_manifest);
        assert_eq!(
            sorted_dir_entries(dir.path()),
            vec!["blobs", "manifest.txt", "store.lock.guard"]
        );
        assert_eq!(sorted_dir_entries(&blobs_dir), vec![v1_sha.clone()]);
        let active = AssetDb::load_revision(dir.path(), &old).unwrap();
        assert_eq!(active.get(id).unwrap().version, 1);
        assert_eq!(active.get(id).unwrap().payload.as_slice(), [1]);
    }

    // 3. After permissions are restored, committing version 2 succeeds cleanly.
    let new = db.save_revision(dir.path(), id).unwrap();
    assert_eq!(
        sorted_dir_entries(dir.path()),
        vec!["blobs", "manifest.txt", "store.lock.guard"]
    );
    let mut expected_blobs = vec![v1_sha, v2_sha];
    expected_blobs.sort();
    assert_eq!(sorted_dir_entries(&blobs_dir), expected_blobs);
    let loaded = AssetDb::load_revision(dir.path(), &new).unwrap();
    assert_eq!(loaded.get(id).unwrap().version, 2);
    assert_eq!(loaded.get(id).unwrap().payload.as_slice(), [2]);
}

#[cfg(unix)]
#[test]
fn manifest_rename_blocked_by_directory_stages_blobs_and_cleans_manifest_temp() {
    // Probe the exact OS error string for renaming a file over an existing directory (`EISDIR`)
    // so the assertion proves `fs::rename` itself failed at the manifest commit step.
    let expected_eisdir_msg = {
        let probe = TempDir::new("unix_eisdir_probe");
        let src = probe.path().join("src_file");
        let dst = probe.path().join("dst_dir");
        fs::write(&src, b"probe").unwrap();
        fs::create_dir(&dst).unwrap();
        fs::rename(&src, &dst)
            .expect_err("renaming file over directory must fail on Unix")
            .to_string()
    };

    let dir = TempDir::new("unix_manifest_eisdir");
    let backup_dir = TempDir::new("unix_manifest_backup");
    let mut db = AssetDb::new();
    let id = db.upsert("src", AssetKind::Texture, vec![1], BTreeMap::new());
    let old = db.save_revision(dir.path(), id).unwrap();

    let manifest_path = dir.path().join("manifest.txt");
    let backup_manifest = backup_dir.path().join("manifest.txt");
    let blobs_dir = dir.path().join("blobs");
    let v1_sha = sha256_hex(&[1]);
    let v2_sha = sha256_hex(&[2]);

    db.upsert("src", AssetKind::Texture, vec![2], BTreeMap::new());

    // Replace manifest.txt with a directory so `store.lock` acquisition, v2 blob staging,
    // and `.tmp.manifest.txt.*` creation/write/sync all succeed, and `fs::rename` fails
    // with `EISDIR` at the manifest commit point (`store.rs` `atomic_write_file`).
    fs::rename(&manifest_path, &backup_manifest).unwrap();
    fs::create_dir(&manifest_path).unwrap();

    let err = db.save_revision(dir.path(), id).unwrap_err();
    assert!(
        matches!(
            err,
            AssetDbError::Io { ref path, ref message }
                if path == &manifest_path && message == &expected_eisdir_msg
        ),
        "expected EISDIR Io error at {}, got {err:?}",
        manifest_path.display()
    );

    // Blob staging completed before manifest commit, and no `.tmp.manifest.txt.*` or `store.lock`
    // remains on disk (temp creation and cleanup are directly proven by the `store` unit test).
    assert_eq!(fs::read(blobs_dir.join(&v2_sha)).unwrap(), [2]);
    assert_eq!(
        sorted_dir_entries(dir.path()),
        vec!["blobs", "manifest.txt", "store.lock.guard"]
    );
    let mut expected_blobs = vec![v1_sha, v2_sha];
    expected_blobs.sort();
    assert_eq!(sorted_dir_entries(&blobs_dir), expected_blobs);

    // Removing the directory blocker restores v1 readability and lets v2 commit cleanly.
    fs::remove_dir(&manifest_path).unwrap();
    fs::rename(&backup_manifest, &manifest_path).unwrap();
    let active = AssetDb::load_revision(dir.path(), &old).unwrap();
    assert_eq!(active.get(id).unwrap().version, 1);
    assert_eq!(active.get(id).unwrap().payload.as_slice(), [1]);

    let new = db.save_revision(dir.path(), id).unwrap();
    assert_eq!(
        sorted_dir_entries(dir.path()),
        vec!["blobs", "manifest.txt", "store.lock.guard"]
    );
    assert_eq!(sorted_dir_entries(&blobs_dir), expected_blobs);
    let loaded = AssetDb::load_revision(dir.path(), &new).unwrap();
    assert_eq!(loaded.get(id).unwrap().version, 2);
    assert_eq!(loaded.get(id).unwrap().payload.as_slice(), [2]);
}

#[test]
fn persistent_store_roundtrip_dedup_and_deterministic_manifest() {
    let dir_a = TempDir::new("roundtrip_a");
    let dir_b = TempDir::new("roundtrip_b");

    let empty = AssetDb::new();
    let empty_dir = TempDir::new("empty");
    empty.save_to_dir(empty_dir.path()).expect("save empty db");
    let mut loaded_empty = AssetDb::load_from_dir(empty_dir.path()).expect("load empty db");
    assert_eq!(loaded_empty.asset_count(), 0);
    let first_id = loaded_empty.upsert("tex/first.png", AssetKind::Texture, vec![42], BTreeMap::new());
    assert_eq!(first_id, AssetId(1));

    let mut db = AssetDb::new();
    let mut tex_meta = BTreeMap::new();
    tex_meta.insert("format".to_string(), "rgba8".to_string());
    tex_meta.insert("note with spaces=and;chars\n".to_string(), "100% ok \u{00e9}".to_string());

    let shared_bytes = vec![10, 20, 30, 40, 50];
    let tex1 = db.upsert("textures/hero albedo.png", AssetKind::Texture, shared_bytes.clone(), tex_meta.clone());
    let tex2 = db.upsert("textures/hero_albedo_alias.png", AssetKind::Texture, shared_bytes.clone(), BTreeMap::new());
    // Bump tex1 version to 2
    db.upsert("textures/hero albedo.png", AssetKind::Texture, vec![99, 88, 77], tex_meta.clone());
    let mat = db.upsert("materials/hero.mat", AssetKind::Material, b"shader=pbr".to_vec(), BTreeMap::new());
    let mesh = db.upsert("meshes/bracket.msh", AssetKind::Mesh, b"v 0 0 0".to_vec(), BTreeMap::new());
    let brep = db.upsert("cad/bracket.step", AssetKind::BrepPart, b"ISO-10303-21;".to_vec(), BTreeMap::new());
    let scene = db.upsert("scenes/assembly.bsscene", AssetKind::Scene, b"scene_v1".to_vec(), BTreeMap::new());

    db.add_dependency(mat, tex1).unwrap();
    db.add_dependency(mesh, mat).unwrap();
    db.add_dependency(brep, mesh).unwrap();
    db.add_dependency(scene, brep).unwrap();
    db.add_dependency(scene, tex2).unwrap();

    db.save_to_dir(dir_a.path()).expect("save dir_a");
    db.save_to_dir(dir_b.path()).expect("save dir_b");

    // Deterministic manifest output across independent saves.
    let man_a = fs::read(dir_a.path().join("manifest.txt")).unwrap();
    let man_b = fs::read(dir_b.path().join("manifest.txt")).unwrap();
    assert_eq!(man_a, man_b);

    // No temp files remain after atomic write-temp+rename.
    for d in [dir_a.path(), &dir_a.path().join("blobs")] {
        for entry in fs::read_dir(d).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".tmp."), "stray temp file {name}");
        }
    }

    // Content-addressed blob filenames match SHA-256 hex, and identical payloads deduplicate.
    let shared_sha = sha256_hex(&shared_bytes);
    assert!(dir_a.path().join("blobs").join(&shared_sha).is_file());
    let blob_count = fs::read_dir(dir_a.path().join("blobs")).unwrap().count();
    assert_eq!(blob_count, 6);

    // Edit tex2 to match tex1's updated payload -> saving again deduplicates on disk and in memory on load.
    db.upsert("textures/hero_albedo_alias.png", AssetKind::Texture, vec![99, 88, 77], BTreeMap::new());
    db.save_to_dir(dir_a.path()).expect("re-save dir_a");

    let mut loaded = AssetDb::load_from_dir(dir_a.path()).expect("load dir_a");
    assert_eq!(loaded.asset_count(), db.asset_count());
    let r_tex1 = loaded.get(tex1).unwrap();
    let r_tex2 = loaded.get(tex2).unwrap();
    assert_eq!(r_tex1.version, 2);
    assert_eq!(r_tex1.metadata, tex_meta);
    assert_eq!(r_tex1.payload.as_slice(), &[99, 88, 77]);
    assert!(Arc::ptr_eq(&r_tex1.payload, &r_tex2.payload), "expected deduplicated Arc on load");
    assert_eq!(loaded.get_by_uri("cad/bracket.step").unwrap().kind, AssetKind::BrepPart);
    assert_eq!(loaded.dependencies(scene), vec![tex2, brep]);

    // Inserting a new asset after load must allocate a fresh non-colliding AssetId.
    let new_id = loaded.upsert("scripts/init.lua", AssetKind::Script, b"print(1)".to_vec(), BTreeMap::new());
    assert_eq!(new_id.0, scene.0 + 1);
}

#[test]
fn persistent_store_fails_closed_on_blob_or_manifest_corruption() {
    let dir = TempDir::new("corrupt");
    let mut db = AssetDb::new();
    let payload = b"important binary texture bytes".to_vec();
    let _tex = db.upsert("textures/wall.png", AssetKind::Texture, payload.clone(), BTreeMap::new());
    db.save_to_dir(dir.path()).expect("save store");

    let blob_path = dir.path().join("blobs").join(sha256_hex(&payload));
    let original_blob = fs::read(&blob_path).unwrap();

    // 1. Single-bit / single-byte corruption of blob file (same length) fails closed.
    let mut tampered = original_blob.clone();
    tampered[0] ^= 0x01;
    fs::write(&blob_path, &tampered).unwrap();
    let err = AssetDb::load_from_dir(dir.path()).err().expect("corrupt blob must fail");
    assert!(matches!(err, AssetDbError::HashMismatch { .. }), "unexpected err: {err:?}");

    // 2. Truncated blob file fails closed.
    fs::write(&blob_path, &original_blob[..4]).unwrap();
    let err = AssetDb::load_from_dir(dir.path()).err().expect("truncated blob must fail");
    assert!(matches!(err, AssetDbError::HashMismatch { .. }), "unexpected err: {err:?}");

    // 3. Missing blob file fails closed.
    fs::remove_file(&blob_path).unwrap();
    let err = AssetDb::load_from_dir(dir.path()).err().expect("missing blob must fail");
    assert!(matches!(err, AssetDbError::Io { .. }), "unexpected err: {err:?}");

    // Restore blob, then corrupt manifest.txt.
    fs::write(&blob_path, &original_blob).unwrap();
    let manifest_path = dir.path().join("manifest.txt");
    let manifest_orig = fs::read_to_string(&manifest_path).unwrap();

    let tampered_manifest = manifest_orig.replace("version=1", "version=9");
    fs::write(&manifest_path, &tampered_manifest).unwrap();
    let err = AssetDb::load_from_dir(dir.path()).err().expect("tampered manifest must fail");
    assert!(matches!(err, AssetDbError::HashMismatch { .. }), "unexpected err: {err:?}");

    // A valid checksum must not make a zero counter or record ID loadable.
    let body = manifest_orig.split_once("manifest_sha256=").unwrap().0;
    let schema = body.lines().next().unwrap();
    for invalid in [
        format!("{schema}\nnext_id=0\n"),
        body.replace("record id=1 ", "record id=0 "),
    ] {
        let hash = sha256_hex(invalid.as_bytes());
        fs::write(&manifest_path, format!("{invalid}manifest_sha256={hash}\n")).unwrap();
        let result = AssetDb::load_from_dir(dir.path());
        assert!(matches!(result, Err(AssetDbError::CorruptStore(_))));
    }

    // Crafted manifest with valid manifest_sha256 containing a dependency cycle must still fail closed.
    let mut cycle_body = manifest_orig
        .lines()
        .filter(|l| !l.starts_with("manifest_sha256="))
        .collect::<Vec<_>>()
        .join("\n");
    cycle_body.push_str("\ndep from=1 to=1\n");
    let cycle_sha = sha256_hex(cycle_body.as_bytes());
    let cycle_manifest = format!("{cycle_body}manifest_sha256={cycle_sha}\n");
    fs::write(&manifest_path, &cycle_manifest).unwrap();
    let err = AssetDb::load_from_dir(dir.path()).err().expect("cyclic manifest must fail");
    assert!(matches!(err, AssetDbError::CycleDetected { .. }), "unexpected err: {err:?}");
}

#[test]
fn persisted_dependency_graph_invalidates_transitively_across_studio_kinds() {
    let dir = TempDir::new("dep_invalidation");
    let mut db = AssetDb::new();

    let tex = db.upsert("textures/wood_albedo.png", AssetKind::Texture, b"wood_v1".to_vec(), BTreeMap::new());
    let mat = db.upsert("materials/oak.mat", AssetKind::Material, b"oak_pbr".to_vec(), BTreeMap::new());
    let mesh = db.upsert("meshes/table_leg.msh", AssetKind::Mesh, b"leg_tris".to_vec(), BTreeMap::new());
    let brep = db.upsert("cad/table_top.step", AssetKind::BrepPart, b"top_brep".to_vec(), BTreeMap::new());
    let scene = db.upsert("scenes/dining.bsscene", AssetKind::Scene, b"dining_root".to_vec(), BTreeMap::new());

    // Diamond + multi-hop dependency graph across Texture -> Material -> Mesh -> BrepPart -> Scene.
    db.add_dependency(mat, tex).unwrap();
    db.add_dependency(mesh, mat).unwrap();
    db.add_dependency(brep, mat).unwrap();
    db.add_dependency(brep, mesh).unwrap();
    db.add_dependency(scene, brep).unwrap();
    db.add_dependency(scene, mesh).unwrap();

    db.save_to_dir(dir.path()).expect("save dependency graph");
    let mut loaded = AssetDb::load_from_dir(dir.path()).expect("load dependency graph");

    let all_sub = loaded.subscribe("studio-coordinator", None);
    let scene_sub = loaded.subscribe("scene-viewport", Some(AssetKind::Scene));

    // Edit root Texture after reload -> invalidates Texture (primary) + Material, Mesh, BrepPart, Scene (transitive).
    loaded.upsert("textures/wood_albedo.png", AssetKind::Texture, b"wood_v2".to_vec(), BTreeMap::new());

    let events = loaded.drain_events(all_sub);
    assert_eq!(events.len(), 5, "expected 1 primary + 4 unique transitive events, got {events:?}");
    assert_eq!(events[0].id, tex);
    assert_eq!(events[0].version, 2);
    assert!(!events[0].is_transitive);

    let transitive_ids: Vec<AssetId> = events[1..].iter().map(|e| e.id).collect();
    assert_eq!(transitive_ids, vec![mat, mesh, brep, scene]);
    assert!(events[1..].iter().all(|e| e.is_transitive));

    let scene_events = loaded.drain_events(scene_sub);
    assert_eq!(scene_events.len(), 1);
    assert_eq!(scene_events[0].id, scene);
    assert!(scene_events[0].is_transitive);

    // Cycle check remains enforced on the reloaded DAG.
    let err = loaded.add_dependency(tex, scene).unwrap_err();
    assert!(matches!(err, AssetDbError::CycleDetected { from, to } if from == tex && to == scene));
}

#[test]
fn asset_db_is_send_and_sync_and_snapshot_matches_packed_overlay_parity() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AssetDb>();
    assert_send_sync::<asset_db::PackedCsrGraph>();
    assert_send_sync::<asset_db::EpochMark>();

    let mut db = AssetDb::new();
    let a = db.upsert("a.tex", AssetKind::Texture, vec![1], BTreeMap::new());
    let b = db.upsert("b.mat", AssetKind::Material, vec![2], BTreeMap::new());
    let c = db.upsert("c.msh", AssetKind::Mesh, vec![3], BTreeMap::new());
    let d = db.upsert("d.scn", AssetKind::Scene, vec![4], BTreeMap::new());
    let temp = db.upsert("tmp.bin", AssetKind::Generic, vec![5], BTreeMap::new());

    db.add_dependency(b, a).unwrap();
    db.add_dependency(c, b).unwrap();
    db.add_dependency(d, c).unwrap();
    db.add_dependency(temp, a).unwrap();

    // Remove `tmp.bin` to exercise tombstone + generational slot reuse on next upsert.
    assert!(db.remove_by_uri("tmp.bin").is_some());
    assert!(db.get(temp).is_none());
    let e = db.upsert("e.scn", AssetKind::Scene, vec![6], BTreeMap::new());
    db.add_dependency(e, b).unwrap();
    assert_eq!(db.asset_count(), 5);

    let snap = db.snapshot_packed_graph();
    assert_eq!(snap.node_count(), 5);
    assert!(!snap.contains(temp));

    let mut scratch = asset_db::EpochMark::new(8);
    assert_eq!(snap.transitive_dependents(a, &mut scratch), db.transitive_dependents(a));
    assert_eq!(snap.dependencies(e), db.dependencies(e));
    assert_eq!(snap.dependents(b), db.dependents(b));

    let mut branch = snap.fork();
    assert_eq!(branch.transitive_dependents(a, &mut scratch), db.transitive_dependents(a));

    // Counterfactual branch adds/removes without mutating db or base snapshot.
    branch.add_dependency(e, a, &mut scratch).unwrap();
    assert!(branch.remove_dependency(d, c));
    assert_eq!(branch.transitive_dependents(a, &mut scratch), vec![b, c, e]);
    assert_eq!(snap.transitive_dependents(a, &mut scratch), vec![b, c, d, e]);

    // Atomic batch rollback on cycle.
    let before_entries = branch.overlay_entry_count();
    let err = branch
        .add_dependency_batch_atomic(&[(d, a), (a, e)], &mut scratch)
        .unwrap_err();
    assert!(matches!(err, AssetDbError::CycleDetected { .. }));
    assert_eq!(branch.overlay_entry_count(), before_entries);

    // Compacted snapshot preserves exact overlay state.
    let compacted = branch.compact();
    assert_eq!(
        compacted.transitive_dependents(a, &mut scratch),
        branch.transitive_dependents(a, &mut scratch)
    );
}

#[test]
fn star_hub_10k_and_kahn_load_parity() {
    let mut db = AssetDb::new();
    let hub = db.upsert("shaders/master.wgsl", AssetKind::Script, vec![1], BTreeMap::new());
    let mut deps = Vec::with_capacity(10_000);
    for i in 0..10_000_u32 {
        let m = db.upsert(
            format!("mats/m_{i}.mat"),
            AssetKind::Material,
            vec![(i & 0xff) as u8],
            BTreeMap::new(),
        );
        db.add_dependency(m, hub).unwrap();
        deps.push(m);
    }
    assert_eq!(db.dependents(hub).len(), 10_000);

    let snap = db.snapshot_packed_graph();
    let mut branch = snap.fork();
    for &m in &deps[..2_500] {
        assert!(branch.remove_dependency(m, hub));
        assert!(db.remove_dependency(m, hub));
    }
    let mut scratch = asset_db::EpochMark::new(10_005);
    let db_td = db.transitive_dependents(hub);
    let br_td = branch.transitive_dependents(hub, &mut scratch);
    assert_eq!(db_td.len(), 7_500);
    assert_eq!(db_td, br_td);

    // Verify O(V+E) Kahn load roundtrip on a 2000-node chain.
    let dir = TempDir::new("kahn_chain");
    let mut chain_db = AssetDb::new();
    let mut prev = chain_db.upsert("chain/0", AssetKind::Generic, vec![0], BTreeMap::new());
    for i in 1..2_000_u32 {
        let cur = chain_db.upsert(format!("chain/{i}"), AssetKind::Generic, vec![1], BTreeMap::new());
        chain_db.add_dependency(cur, prev).unwrap();
        prev = cur;
    }
    chain_db.save_to_dir(dir.path()).unwrap();
    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    assert_eq!(loaded.asset_count(), 2_000);
    assert_eq!(
        loaded.transitive_dependents(AssetId(1)).len(),
        1_999
    );
}

#[test]
fn embedded_source_matches_single_record_store_and_restores_without_losing_dependents() {
    let dir = TempDir::new("embedded");
    let mut db = AssetDb::new();
    let meta = BTreeMap::from([("format".to_string(), "rgba8".to_string())]);
    let id = db.upsert("paint", AssetKind::Texture, vec![1, 2, 3, 4], meta.clone());
    let pin = db.source_revision(id).unwrap();
    assert_eq!(pin, db.save_revision(dir.path(), id).unwrap());
    let consumer = db.upsert("consumer", AssetKind::Mesh, vec![9], BTreeMap::new());
    db.add_dependency(consumer, id).unwrap();
    assert!(db.source_revision(consumer).is_err());
    db.upsert("paint", AssetKind::Texture, vec![4, 3, 2, 1], meta);
    let sid = db.subscribe("watch", None);
    db.restore_source(&pin, vec![1, 2, 3, 4]).unwrap();
    assert_eq!(db.source_revision(id).unwrap(), pin);
    assert_eq!(db.dependencies(consumer), vec![id]);
    let events = db.drain_events(sid);
    assert_eq!(events.len(), 2);
    assert_eq!((events[0].id, events[0].version), (id, 1));
    assert_eq!(events[1].id, consumer);
    assert!(events[1].is_transitive);
    let mut fresh = AssetDb::new();
    fresh.restore_source(&pin, vec![1, 2, 3, 4]).unwrap();
    assert_eq!(fresh.get(id), db.get(id));
    assert_ne!(
        fresh.upsert("next", AssetKind::Mesh, vec![], BTreeMap::new()),
        id
    );
}

#[test]
fn embedded_source_refuses_tampering_and_identity_conflicts_before_any_notification() {
    let mut source = AssetDb::new();
    let id = source.upsert("paint", AssetKind::Texture, vec![7], BTreeMap::new());
    let pin = source.source_revision(id).unwrap();
    let sid = source.subscribe("watch", None);
    assert!(source.restore_source(&pin, vec![9]).is_err());
    for change in 0..5 {
        let mut bad = pin.clone();
        match change {
            0 => bad.id = AssetId(0),
            1 => bad.version += 1,
            2 => bad.manifest_sha256.clear(),
            3 => bad.payload_sha256.clear(),
            _ => bad.kind = AssetKind::Mesh,
        }
        assert!(source.restore_source(&bad, vec![7]).is_err());
    }
    assert_eq!(source.source_revision(id).unwrap(), pin);
    assert!(source.drain_events(sid).is_empty());
    let mut other = AssetDb::new();
    let keep = other.upsert("unrelated", AssetKind::Texture, vec![8], BTreeMap::new());
    assert!(other.restore_source(&pin, vec![7]).is_err());
    assert_eq!(&**other.get(keep).unwrap().payload, &[8]);
    let existing = other.upsert("paint", AssetKind::Texture, vec![6], BTreeMap::new());
    other.remove_by_uri("unrelated").unwrap();
    assert!(other.restore_source(&pin, vec![7]).is_err());
    assert_eq!(&**other.get(existing).unwrap().payload, &[6]);
}
