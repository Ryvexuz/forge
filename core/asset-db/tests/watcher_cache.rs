use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use asset_db::{
    AdvisoryFileLock, AssetDb, AssetDbError, AssetKind, AssetWatcher, CacheHitStatus,
    DerivedCache, DerivedKey, LockPolicy, ProvenanceRecord, WatchChangeKind, WatcherConfig,
    sha256_hex,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "asset_db_w2_{prefix}_{}_{}",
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
fn asset_watcher_detects_changes_verifies_sha256_and_invalidates_transitively() {
    let dir = TempDir::new("watcher");
    let tex_path = dir.path().join("textures/oak.png");
    let mat_path = dir.path().join("materials/oak.mat");
    let mesh_path = dir.path().join("meshes/chair.glb");
    let brep_path = dir.path().join("cad/chair.step");
    let scene_path = dir.path().join("scenes/room.bsscene");

    for p in [&tex_path, &mat_path, &mesh_path, &brep_path, &scene_path] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
    }
    fs::write(&tex_path, b"oak_pixels_v1").unwrap();
    fs::write(&mat_path, b"oak_material_v1").unwrap();
    fs::write(&mesh_path, b"chair_mesh_v1").unwrap();
    fs::write(&brep_path, b"chair_brep_v1").unwrap();
    fs::write(&scene_path, b"room_scene_v1").unwrap();

    let mut db = AssetDb::new();
    let mut watcher = AssetWatcher::new(dir.path());

    // Initial poll discovers all 5 assets with deterministic classification.
    let first = watcher.poll(&mut db).expect("initial poll");
    assert_eq!(first.files_scanned, 5);
    assert_eq!(first.hashes_computed, 5);
    assert_eq!(first.created().count(), 5);
    assert_eq!(
        db.get_by_uri("textures/oak.png").unwrap().kind,
        AssetKind::Texture
    );
    assert_eq!(
        db.get_by_uri("materials/oak.mat").unwrap().kind,
        AssetKind::Material
    );
    assert_eq!(
        db.get_by_uri("meshes/chair.glb").unwrap().kind,
        AssetKind::Mesh
    );
    assert_eq!(
        db.get_by_uri("cad/chair.step").unwrap().kind,
        AssetKind::BrepPart
    );
    assert_eq!(
        db.get_by_uri("scenes/room.bsscene").unwrap().kind,
        AssetKind::Scene
    );

    // Wire DAG: texture -> material -> mesh -> brep -> scene
    let tex_id = db.get_by_uri("textures/oak.png").unwrap().id;
    let mat_id = db.get_by_uri("materials/oak.mat").unwrap().id;
    let mesh_id = db.get_by_uri("meshes/chair.glb").unwrap().id;
    let brep_id = db.get_by_uri("cad/chair.step").unwrap().id;
    let scene_id = db.get_by_uri("scenes/room.bsscene").unwrap().id;
    db.add_dependency(mat_id, tex_id).unwrap();
    db.add_dependency(mesh_id, mat_id).unwrap();
    db.add_dependency(brep_id, mesh_id).unwrap();
    db.add_dependency(scene_id, brep_id).unwrap();

    // Unchanged poll hits mtime+size fast path (0 hashes computed).
    let idle = watcher.poll(&mut db).expect("idle poll");
    assert!(idle.is_empty());
    assert_eq!(idle.hashes_computed, 0);

    // Touch texture with identical bytes after advancing mtime -> SHA-256 verification suppresses false invalidation.
    thread::sleep(Duration::from_millis(25));
    fs::write(&tex_path, b"oak_pixels_v1").unwrap();
    let touch = watcher.poll(&mut db).expect("touch poll");
    assert_eq!(touch.hashes_computed, 1);
    assert!(
        touch.is_empty(),
        "identical content touch must not emit change or invalidation: {touch:?}"
    );

    // Modify texture bytes -> Modified event + 4 transitive downstream invalidations across all studio kinds.
    thread::sleep(Duration::from_millis(25));
    fs::write(&tex_path, b"oak_pixels_v2_edited").unwrap();
    let edited = watcher.poll(&mut db).expect("edit poll");
    assert_eq!(edited.modified().count(), 1);
    assert_eq!(edited.changes[0].uri, "textures/oak.png");
    assert_eq!(edited.changes[0].version, 2);
    assert_eq!(edited.transitive_invalidations.len(), 4);
    let inv_uris: Vec<&str> = edited
        .transitive_invalidations
        .iter()
        .map(|e| e.uri.as_str())
        .collect();
    assert_eq!(
        inv_uris,
        vec![
            "cad/chair.step",
            "materials/oak.mat",
            "meshes/chair.glb",
            "scenes/room.bsscene",
        ]
    );

    // Verify paranoid mode re-hashes unchanged mtime files cleanly.
    let mut strict_watcher = AssetWatcher::with_config(
        dir.path(),
        WatcherConfig {
            verify_unchanged_mtime: true,
            ..WatcherConfig::default()
        },
    );
    let _ = strict_watcher.poll_filesystem().expect("strict seed");
    let strict_again = strict_watcher.poll_filesystem().expect("strict rehash");
    assert_eq!(strict_again.hashes_computed, 5);
    assert!(strict_again.is_empty());

    // Delete material -> emits Deleted and invalidates mesh, brep, scene.
    fs::remove_file(&mat_path).unwrap();
    let deleted = watcher.poll(&mut db).expect("delete poll");
    assert_eq!(deleted.deleted().count(), 1);
    assert_eq!(deleted.changes[0].change, WatchChangeKind::Deleted);
    assert_eq!(deleted.transitive_invalidations.len(), 3);
}

#[test]
fn derived_cache_reuses_and_deduplicates_artifacts_across_domains() {
    let dir = TempDir::new("derived_cache");
    let mut cache = DerivedCache::open(dir.path()).expect("open derived cache");

    let tex_sha = sha256_hex(b"albedo_4k_source_bytes");
    let mesh_sha = sha256_hex(b"hero_mesh_source_bytes");
    let lut_sha = sha256_hex(b"aces_cg_source_lut");

    let mip_key = DerivedKey::from_params(&tex_sha, "mipmap_chain", b"filter=lanczos3;levels=6").unwrap();
    let tan_key = DerivedKey::from_params(&mesh_sha, "mikkt_tangents", b"weld=true").unwrap();
    let bvh_key_render = DerivedKey::from_params(&mesh_sha, "bvh_blob", b"sah_bins=16").unwrap();
    let bvh_key_physics = DerivedKey::from_params(&mesh_sha, "bvh_blob", b"sah_bins=16;domain=physics").unwrap();
    let lut_key = DerivedKey::from_params(&lut_sha, "baked_lut", b"size=33").unwrap();

    let mut params = BTreeMap::new();
    params.insert("filter".into(), "lanczos3".into());
    let prov = ProvenanceRecord::new(
        "image-studio",
        "0.2.0",
        "mipmap_chain",
        vec![tex_sha.clone()],
        params,
    );

    let mut compute_calls = 0usize;
    let (mip_bytes, status1) = cache
        .get_or_compute(mip_key.clone(), prov.clone(), || {
            compute_calls += 1;
            Ok(vec![11u8; 4096])
        })
        .unwrap();
    assert_eq!(status1, CacheHitStatus::MissComputed);
    assert_eq!(compute_calls, 1);

    // Another domain asks for the exact same derived key -> cache hit, 0 recomputes.
    let (mip_bytes_2, status2) = cache
        .get_or_compute(mip_key.clone(), prov, || {
            compute_calls += 1;
            Ok(vec![99u8; 4096])
        })
        .unwrap();
    assert_eq!(status2, CacheHitStatus::Hit);
    assert_eq!(compute_calls, 1);
    assert_eq!(mip_bytes, mip_bytes_2);

    // Identical BVH bytes under two different domain param keys deduplicate physically.
    let shared_bvh = vec![42u8; 8192];
    let prov_bvh = ProvenanceRecord::new(
        "mesh-kernel",
        "0.1.0",
        "bvh_blob",
        vec![mesh_sha.clone()],
        BTreeMap::new(),
    );
    let out1 = cache
        .put(bvh_key_render.clone(), &shared_bvh, prov_bvh.clone())
        .unwrap();
    let out2 = cache
        .put(bvh_key_physics.clone(), &shared_bvh, prov_bvh)
        .unwrap();
    assert!(!out1.blob_deduplicated);
    assert!(out2.blob_deduplicated, "expected physical blob dedup across domains");

    cache
        .put(
            tan_key.clone(),
            &[7u8; 2048],
            ProvenanceRecord::new("mesh-kernel", "0.1.0", "mikkt_tangents", vec![mesh_sha.clone()], BTreeMap::new()),
        )
        .unwrap();
    cache
        .put(
            lut_key.clone(),
            &[3u8; 1024],
            ProvenanceRecord::new("color-ocio", "0.1.0", "baked_lut", vec![lut_sha], BTreeMap::new()),
        )
        .unwrap();

    let stats = cache.stats();
    assert_eq!(stats.entry_count, 5);
    assert_eq!(stats.unique_blob_count, 4);
    assert_eq!(stats.dedup_saved_bytes, 8192);
    drop(cache);

    // Reopen from disk and verify streaming reader + corruption fail-closed.
    let mut reopened = DerivedCache::open(dir.path()).expect("reopen cache");
    assert_eq!(reopened.get_entry(&mip_key).unwrap().unwrap().provenance.creator_tool, "image-studio");
    let mut reader = reopened
        .open_verified_reader(&bvh_key_physics)
        .unwrap()
        .expect("verified stream");
    let mut streamed = Vec::new();
    reader.read_to_end(&mut streamed).unwrap();
    assert_eq!(streamed, shared_bvh);
    drop(reader);

    // Corrupt a blob on disk -> fails closed.
    let corrupt_sha = reopened.get_entry(&lut_key).unwrap().unwrap().artifact_sha256.clone();
    let blob_path = dir.path().join("blobs").join(&corrupt_sha);
    let mut tampered = fs::read(&blob_path).unwrap();
    tampered[0] ^= 0xff;
    fs::write(&blob_path, tampered).unwrap();
    let err = reopened.get_bytes(&lut_key).unwrap_err();
    assert!(matches!(err, AssetDbError::HashMismatch { .. }));

    // Invalidate source mesh -> drops tangent + both BVH entries; GC reclaims unreferenced blobs.
    let removed = reopened.invalidate_source(&mesh_sha).unwrap();
    assert_eq!(removed, 3);
    let gc = reopened.gc_unreferenced_blobs().unwrap();
    assert_eq!(gc.removed_blobs, 2);
}

#[test]
fn asset_db_persists_provenance_records_roundtrip() {
    let dir = TempDir::new("prov_roundtrip");
    let mut db = AssetDb::new();
    let parent_sha = sha256_hex(b"source_step_brep");
    let id = db.upsert("meshes/housing.glb", AssetKind::Mesh, b"glb_bytes".to_vec(), BTreeMap::new());
    let mut params = BTreeMap::new();
    params.insert("chord_tol".into(), "0.01".into());
    let prov = ProvenanceRecord::new(
        "cad-tessellator",
        "1.2.3",
        "brep_to_mesh",
        vec![parent_sha.clone()],
        params,
    );
    db.set_provenance(id, prov.clone()).unwrap();
    db.save_to_dir(dir.path()).unwrap();

    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    let loaded_prov = loaded.provenance(id).expect("loaded provenance");
    assert_eq!(loaded_prov, &prov);
}

#[test]
fn advisory_lock_detects_contention_and_serializes_concurrent_cache_puts() {
    let dir = TempDir::new("lock_conc");
    let lock_path = dir.path().join("custom.lock");
    let guard = AdvisoryFileLock::acquire(&lock_path, "holder-a", LockPolicy::try_once()).unwrap();
    let err = AdvisoryFileLock::acquire(&lock_path, "holder-b", LockPolicy::try_once()).unwrap_err();
    assert!(matches!(err, AssetDbError::LockContention { .. }));
    guard.release().unwrap();
    assert!(!lock_path.exists());

    // Multi-threaded DerivedCache writes coordinate cleanly via cache.lock.
    let cache_root = Arc::new(dir.path().join("shared_cache"));
    let src_sha = Arc::new(sha256_hex(b"concurrent_source"));
    let mut handles = Vec::new();
    for tid in 0..4u32 {
        let root = Arc::clone(&cache_root);
        let src = Arc::clone(&src_sha);
        handles.push(thread::spawn(move || {
            let mut cache = DerivedCache::open(&*root).expect("thread open cache");
            let key = DerivedKey::from_params(&*src, format!("worker_{tid}"), b"p=1").unwrap();
            let payload = vec![(tid as u8) + 1; 4096];
            cache
                .put(
                    key,
                    &payload,
                    ProvenanceRecord::new("worker", "1.0", "test", vec![(*src).clone()], BTreeMap::new()),
                )
                .expect("thread put");
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let mut final_cache = DerivedCache::open(&*cache_root).expect("reopen after concurrent puts");
    assert_eq!(final_cache.stats().entry_count, 4);
    for tid in 0..4u32 {
        let key = DerivedKey::from_params(&*src_sha, format!("worker_{tid}"), b"p=1").unwrap();
        let got = final_cache.get_bytes(&key).unwrap().unwrap();
        assert_eq!(got, vec![(tid as u8) + 1; 4096]);
    }
}

#[test]
fn journal_crash_recovery_rolls_back_uncommitted_and_replays_committed() {
    let dir = TempDir::new("crash_recovery");
    let src_sha = sha256_hex(b"crash_source");

    // Seed one good entry first.
    let good_key = DerivedKey::from_params(&src_sha, "good_mip", b"lvl=0").unwrap();
    {
        let mut cache = DerivedCache::open(dir.path()).unwrap();
        cache
            .put(
                good_key.clone(),
                b"good_mip_bytes",
                ProvenanceRecord::new("studio", "1.0", "good_mip", vec![src_sha.clone()], BTreeMap::new()),
            )
            .unwrap();
    }

    // Case 1: Simulated crash BEFORE COMMIT (uncommitted WAL + stray temp blob).
    let uncommitted_key = DerivedKey::from_params(&src_sha, "uncommitted", b"lvl=1").unwrap();
    let uncommitted_payload = b"partial_uncommitted_bytes";
    let uncommitted_sha = sha256_hex(uncommitted_payload);
    let stray_tmp_name = ".tmp.derived.99999-1";
    fs::write(dir.path().join("blobs").join(stray_tmp_name), uncommitted_payload).unwrap();
    let partial_wal = format!(
        "BEGIN tx=99999-1\nSTAGE_BLOB tx=99999-1 sha256={uncommitted_sha} tmp={stray_tmp_name} size={}\nPUT_ENTRY cache_id={} src={src_sha} transform=uncommitted params_sha={} artifact={uncommitted_sha} size={} tool=studio ver=1.0 prov_transform=uncommitted ts=1 parents={src_sha} prov_params=\n",
        uncommitted_payload.len(),
        uncommitted_key.cache_id(),
        uncommitted_key.params_sha256,
        uncommitted_payload.len(),
    );
    fs::write(dir.path().join("journal.wal"), partial_wal).unwrap();

    {
        let mut recovered = DerivedCache::open(dir.path()).expect("recover from uncommitted crash");
        assert_eq!(recovered.stats().rolled_back_transactions, 1);
        assert_eq!(recovered.stats().recovered_transactions, 0);
        assert_eq!(recovered.get_bytes(&good_key).unwrap().unwrap(), b"good_mip_bytes");
        assert!(recovered.get_bytes(&uncommitted_key).unwrap().is_none());
        assert!(!dir.path().join("blobs").join(stray_tmp_name).exists());
        assert!(!dir.path().join("journal.wal").exists());
    }

    // Case 2: Simulated crash AFTER COMMIT (committed WAL + staged blob not yet promoted to index.txt).
    let committed_key = DerivedKey::from_params(&src_sha, "committed_after_crash", b"lvl=2").unwrap();
    let committed_payload = b"committed_wal_payload_survived_crash";
    let committed_sha = sha256_hex(committed_payload);
    let staged_tmp_name = ".tmp.derived.88888-1";
    fs::write(dir.path().join("blobs").join(staged_tmp_name), committed_payload).unwrap();

    let tx_body = format!(
        "BEGIN tx=88888-1\nSTAGE_BLOB tx=88888-1 sha256={committed_sha} tmp={staged_tmp_name} size={}\nPUT_ENTRY cache_id={} src={src_sha} transform=committed_after_crash params_sha={} artifact={committed_sha} size={} tool=studio ver=1.0 prov_transform=committed_after_crash ts=2 parents={src_sha} prov_params=\n",
        committed_payload.len(),
        committed_key.cache_id(),
        committed_key.params_sha256,
        committed_payload.len(),
    );
    let tx_sha = sha256_hex(tx_body.as_bytes());
    let committed_wal = format!("{tx_body}COMMIT tx=88888-1 tx_sha256={tx_sha}\n");
    fs::write(dir.path().join("journal.wal"), committed_wal).unwrap();

    let mut replayed = DerivedCache::open(dir.path()).expect("replay committed WAL");
    assert_eq!(replayed.stats().recovered_transactions, 1);
    assert_eq!(replayed.stats().rolled_back_transactions, 0);
    assert_eq!(
        replayed.get_bytes(&committed_key).unwrap().unwrap(),
        committed_payload
    );
    assert_eq!(replayed.get_bytes(&good_key).unwrap().unwrap(), b"good_mip_bytes");
    assert!(!dir.path().join("journal.wal").exists());
}

#[test]
fn large_asset_streaming_dedup_reduces_storage_and_rebuild_time() {
    struct PatternStream {
        remaining: usize,
        byte: u8,
    }
    impl Read for PatternStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let n = buf.len().min(self.remaining);
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = self.byte.wrapping_add((i & 0xff) as u8);
            }
            self.remaining -= n;
            Ok(n)
        }
    }

    let dir = TempDir::new("stream_dedup");
    let mut cache = DerivedCache::open(dir.path()).unwrap();
    let blob_bytes = 2 * 1024 * 1024; // 2 MiB per derived artifact
    let src_sha = sha256_hex(b"large_4k_texture_and_mesh_source");

    let domains = ["render-engine", "game-engine", "cad-studio", "image-studio"];
    let mut keys = Vec::new();
    for domain in domains {
        let key = DerivedKey::from_params(&src_sha, "bvh_blob", domain.as_bytes()).unwrap();
        let prov = ProvenanceRecord::new(
            domain,
            "0.2.0",
            "bvh_blob",
            vec![src_sha.clone()],
            BTreeMap::new(),
        );
        let mut stream = PatternStream {
            remaining: blob_bytes,
            byte: 0x3a,
        };
        cache.put_streaming(key.clone(), &mut stream, prov).unwrap();
        keys.push(key);
    }

    let stats = cache.stats();
    assert_eq!(stats.entry_count, 4);
    assert_eq!(stats.unique_blob_count, 1);
    assert_eq!(stats.logical_bytes, 4 * blob_bytes as u64);
    assert_eq!(stats.physical_bytes, blob_bytes as u64);
    assert_eq!(stats.dedup_saved_bytes, 3 * blob_bytes as u64);

    // Verify streaming reader on each domain key returns exact 2 MiB payload.
    let mut sink = [0u8; 64 * 1024];
    for key in &keys {
        let mut reader = cache.open_verified_reader(key).unwrap().unwrap();
        let mut total = 0usize;
        loop {
            let n = reader.read(&mut sink).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        assert_eq!(total, blob_bytes);
    }
}

#[test]
fn age_cannot_steal_a_live_lock_but_can_reclaim_an_abandoned_marker() {
    let dir = TempDir::new("stale");
    let path = dir.path().join("cache.lock");
    let owner = AdvisoryFileLock::acquire(&path, "owner", LockPolicy::try_once()).unwrap();
    let contents = fs::read(&path).unwrap();
    let aggressive = LockPolicy {
        stale_after_ms: Some(0),
        ..LockPolicy::try_once()
    };
    assert!(matches!(
        AdvisoryFileLock::acquire(&path, "contender", aggressive),
        Err(AssetDbError::LockContention { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), contents);
    owner.release().unwrap();
    fs::write(&path, "time_ms=1\nlabel=abandoned\n").unwrap();
    let recovered = AdvisoryFileLock::acquire(&path, "replacement", aggressive).unwrap();
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("label=replacement")
    );
    recovered.release().unwrap();
    assert!(!path.exists());
}

#[test]
fn late_computation_cannot_replace_a_newer_publication_or_undo_invalidation() {
    let dir = TempDir::new("competing_completions");
    let mut old = DerivedCache::open(dir.path()).unwrap();
    let mut newer = DerivedCache::open(dir.path()).unwrap();
    let source = sha256_hex(b"source");
    let key = DerivedKey::from_params(&source, "mip", b"2").unwrap();
    let prov = ProvenanceRecord::new("test", "1", "mip", vec![source.clone()], BTreeMap::new());
    let (bytes, status) = old
        .get_or_compute(key.clone(), prov.clone(), || {
            newer.put(key.clone(), b"winner", prov.clone())?;
            Ok(b"late".to_vec())
        })
        .unwrap();
    assert_eq!(bytes, b"winner");
    assert_eq!(status, CacheHitStatus::Hit);
    assert_eq!(newer.invalidate_source(&source).unwrap(), 1);
    assert!(old.get_bytes(&key).unwrap().is_none());
    let stale = old.get_or_compute(key.clone(), prov.clone(), || {
        assert_eq!(newer.invalidate_source(&source)?, 0);
        Ok(b"withdrawn".to_vec())
    });
    assert!(matches!(stale, Err(AssetDbError::InvalidKey(_))));
    assert!(
        DerivedCache::open(dir.path())
            .unwrap()
            .get_bytes(&key)
            .unwrap()
            .is_none()
    );
    let fresh = old
        .get_or_compute(key.clone(), prov, || {
            newer.invalidate_source(&sha256_hex(b"other"))?;
            Ok(b"fresh".to_vec())
        })
        .unwrap();
    assert_eq!(fresh, (b"fresh".to_vec(), CacheHitStatus::MissComputed));
    assert_eq!(newer.get_bytes(&key).unwrap().unwrap(), b"fresh");
}

#[test]
fn previously_open_handles_observe_replacement_and_removal_before_gc() {
    let dir = TempDir::new("old_handles");
    let mut writer = DerivedCache::open(dir.path()).unwrap();
    let source = sha256_hex(b"source");
    let key = DerivedKey::from_params(&source, "mip", b"2").unwrap();
    let prov = ProvenanceRecord::new("test", "1", "mip", vec![source.clone()], BTreeMap::new());
    writer.put(key.clone(), b"before", prov.clone()).unwrap();
    let mut reader = DerivedCache::open(dir.path()).unwrap();
    writer.put(key.clone(), b"after", prov).unwrap();
    let mut bytes = Vec::new();
    reader
        .open_verified_reader(&key)
        .unwrap()
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"after");
    let snapshot = dir.path().join("latest.bsdc.lz4");
    reader.save_index_rkyv_lz4(&snapshot).unwrap();
    let saved = DerivedCache::load_index_rkyv_lz4(&snapshot, 1024 * 1024).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].artifact_sha256, sha256_hex(b"after"));
    assert_eq!(writer.invalidate_source(&source).unwrap(), 1);
    assert!(reader.open_verified_reader(&key).unwrap().is_none());
    assert!(reader.get_bytes(&key).unwrap().is_none());
    assert_eq!(writer.gc_unreferenced_blobs().unwrap().removed_blobs, 2);
}

#[test]
fn watcher_batches_shared_dependents_and_never_invalidates_a_deleted_asset() {
    let dir = TempDir::new("shared_roots");
    let mut db = AssetDb::new();
    let mut watcher = AssetWatcher::new(dir.path());
    for name in ["a.png", "b.png", "m.mat", "scene.usd", "other.png"] {
        fs::write(dir.path().join(name), name).unwrap();
    }
    watcher.poll(&mut db).unwrap();
    let [a, b, m, scene, other] = ["a.png", "b.png", "m.mat", "scene.usd", "other.png"]
        .map(|uri| db.get_by_uri(uri).unwrap().id);
    let untouched = db.get(other).unwrap().clone();
    db.add_dependency(m, a).unwrap();
    db.add_dependency(m, b).unwrap();
    db.add_dependency(scene, m).unwrap();
    db.add_dependency(scene, a).unwrap();
    let all = db.subscribe("all", None);
    let scenes = db.subscribe("scenes", Some(AssetKind::Scene));
    for name in ["a.png", "b.png"] {
        fs::write(dir.path().join(name), b"new content").unwrap();
    }
    let changes = watcher.poll(&mut db).unwrap();
    assert_eq!(changes.modified().count(), 2);
    assert_eq!(
        changes
            .transitive_invalidations
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>(),
        [m, scene]
    );
    let mut events = db
        .drain_events(all)
        .into_iter()
        .map(|e| e.id)
        .collect::<Vec<_>>();
    events.sort();
    assert_eq!(events, [a, b, m, scene]);
    assert!(watcher.poll(&mut db).unwrap().is_empty());
    assert!(db.drain_events(all).is_empty());
    fs::remove_file(dir.path().join("a.png")).unwrap();
    fs::remove_file(dir.path().join("m.mat")).unwrap();
    let removed = watcher.poll(&mut db).unwrap();
    assert_eq!(removed.deleted().count(), 2);
    assert_eq!(
        removed
            .transitive_invalidations
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>(),
        [scene]
    );
    assert!(db.get(a).is_none() && db.get(m).is_none());
    assert!(db.dependencies(scene).is_empty());
    assert_eq!(db.get(other), Some(&untouched));
    assert_eq!(
        db.drain_events(scenes)
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>(),
        [scene, scene]
    );
    let mut events = db
        .drain_events(all)
        .into_iter()
        .map(|e| (e.id, e.is_transitive))
        .collect::<Vec<_>>();
    events.sort();
    assert_eq!(events, [(a, false), (m, false), (scene, true)]);
}

#[cfg(windows)]
#[test]
fn unreadable_second_file_cannot_publish_a_partial_watcher_batch() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new("atomic_watch");
    let mut db = AssetDb::new();
    let mut watcher = AssetWatcher::new(dir.path());
    let [first, last] = ["a.png", "z.png"].map(|p| dir.path().join(p));
    fs::write(&first, b"old").unwrap();
    fs::write(&last, b"old").unwrap();
    watcher.poll(&mut db).unwrap();
    let sid = db.subscribe("updates", None);
    fs::write(&first, b"new first").unwrap();
    fs::write(&last, b"new last").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&last)
        .unwrap();
    assert!(matches!(watcher.poll(&mut db),Err(AssetDbError::Io{path,..}) if path==last));
    assert_eq!(db.get_by_uri("a.png").unwrap().payload.as_slice(), b"old");
    assert!(db.drain_events(sid).is_empty());
    drop(held);
    assert_eq!(watcher.poll(&mut db).unwrap().modified().count(), 2);
    assert_eq!(
        db.drain_events(sid)
            .into_iter()
            .map(|e| (e.uri, e.version))
            .collect::<Vec<_>>(),
        [("a.png".to_string(), 2), ("z.png".to_string(), 2)]
    );
}

#[cfg(unix)]
#[test]
fn unreadable_second_file_cannot_publish_a_partial_watcher_batch_unix() {
    use std::os::unix::fs::PermissionsExt;

    struct UnixModeGuard {
        path: PathBuf,
        original_mode: u32,
    }

    impl UnixModeGuard {
        fn set(path: &Path, mode: u32) -> Self {
            let original_mode = fs::metadata(path).expect("stat file").permissions().mode();
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .expect("set unix file permissions");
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
        let probe_dir = TempDir::new("atomic_watch_unix_probe");
        let probe_file = probe_dir.path().join("probe");
        fs::write(&probe_file, b"probe").expect("write perm probe");
        let _guard = UnixModeGuard::set(&probe_file, 0o000);
        if fs::read(&probe_file).is_ok() {
            eprintln!(
                "skipping unreadable_second_file_cannot_publish_a_partial_watcher_batch_unix: process bypasses Unix permission bits (e.g. root)"
            );
            return;
        }
    }

    let dir = TempDir::new("atomic_watch_unix");
    let mut db = AssetDb::new();
    let mut watcher = AssetWatcher::new(dir.path());
    let [first, last] = ["a.png", "z.png"].map(|p| dir.path().join(p));
    fs::write(&first, b"old").unwrap();
    fs::write(&last, b"old").unwrap();
    watcher.poll(&mut db).unwrap();
    let sid = db.subscribe("updates", None);
    fs::write(&first, b"new first").unwrap();
    fs::write(&last, b"new last").unwrap();

    {
        let _unreadable = UnixModeGuard::set(&last, 0o000);
        assert!(
            matches!(watcher.poll(&mut db), Err(AssetDbError::Io { path, .. }) if path == last)
        );
        assert_eq!(db.get_by_uri("a.png").unwrap().payload.as_slice(), b"old");
        assert_eq!(db.get_by_uri("z.png").unwrap().payload.as_slice(), b"old");
        assert!(db.drain_events(sid).is_empty());
    }

    assert_eq!(watcher.poll(&mut db).unwrap().modified().count(), 2);
    assert_eq!(
        db.drain_events(sid)
            .into_iter()
            .map(|e| (e.uri, e.version))
            .collect::<Vec<_>>(),
        [("a.png".to_string(), 2), ("z.png".to_string(), 2)]
    );
    assert_eq!(
        db.get_by_uri("a.png").unwrap().payload.as_slice(),
        b"new first"
    );
    assert_eq!(
        db.get_by_uri("z.png").unwrap().payload.as_slice(),
        b"new last"
    );
}

#[test]
fn invalidation_leaves_unrelated_files_and_failed_compute_cleans_its_ticket() {
    let dir = TempDir::new("marker_names");
    let source = sha256_hex(b"pixels");
    let key = DerivedKey::from_params(&source, "mip", b"2").unwrap();
    let prov = ProvenanceRecord::new("test", "1", "mip", vec![source.clone()], BTreeMap::new());
    let mut cache = DerivedCache::open(dir.path()).unwrap();
    let notes =
        ["user-backup", "17.29"].map(|tail| dir.path().join(format!(".pending.{source}.{tail}")));
    for file in &notes {
        fs::write(file, b"keep").unwrap();
    }
    assert_eq!(cache.invalidate_source(&source).unwrap(), 0);
    for file in &notes {
        assert_eq!(fs::read(file).unwrap(), b"keep");
    }
    // The isolated run starts at sequence 1. A crashed ticket using this PID
    // must not be reused by another computation.
    let leftover = dir.path().join(format!(".pending.{source}.{}.1", std::process::id()));
    fs::write(&leftover, b"").unwrap();
    let err = cache
        .get_or_compute(key.clone(), prov, || {
            Err(AssetDbError::NotFound("missing input".into()))
        })
        .unwrap_err();
    assert!(matches!(err, AssetDbError::NotFound(reason) if reason == "missing input"));
    assert!(leftover.is_file());
    let prefix = format!(".pending.{source}.");
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter(|f| f
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(&prefix))
            .count(),
        3
    );
    assert!(cache.get_bytes(&key).unwrap().is_none());
}

#[test]
fn interrupted_stream_never_replaces_the_last_verified_blob() {
    struct Broken<'a> {
        reader: &'a mut DerivedCache,
        key: &'a DerivedKey,
        started: bool,
    }
    impl Read for Broken<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.started {
                buf[..4].copy_from_slice(b"half");
                self.started = true;
                return Ok(4);
            }
            // Until it is complete others get what was there before.
            let bytes = self.reader.get_bytes(self.key).unwrap();
            assert_eq!(bytes.unwrap(), b"last complete");
            Err(std::io::Error::other("source interrupted"))
        }
    }
    let dir = TempDir::new("partial_stream");
    let source = sha256_hex(b"source");
    let key = DerivedKey::from_params(&source, "mip", b"2").unwrap();
    let prov = ProvenanceRecord::new("test", "1", "mip", vec![source], BTreeMap::new());
    let mut cache = DerivedCache::open(dir.path()).unwrap();
    cache
        .put(key.clone(), b"last complete", prov.clone())
        .unwrap();
    let mut reader = DerivedCache::open_with_policy(dir.path(), LockPolicy::try_once()).unwrap();
    let mut stream = Broken {
        reader: &mut reader,
        key: &key,
        started: false,
    };
    assert!(
        matches!(cache.put_streaming(key.clone(),&mut stream,prov),Err(AssetDbError::Io{message,..}) if message=="source interrupted")
    );
    assert_eq!(reader.get_bytes(&key).unwrap().unwrap(), b"last complete");
    assert_eq!(
        DerivedCache::open(dir.path())
            .unwrap()
            .get_bytes(&key)
            .unwrap()
            .unwrap(),
        b"last complete"
    );
    assert!(!dir.path().join("journal.wal").exists());
    assert_eq!(fs::read_dir(dir.path().join("blobs")).unwrap().count(), 1);
}

/// Gives the first half, and the second once everybody else is done.
struct Halves<'a> {
    left: usize,
    half: usize,
    between: &'a mut dyn FnMut(),
}

impl Read for Halves<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == self.half {
            (self.between)();
        }
        let next = if self.left > self.half {
            self.left - self.half
        } else {
            self.left
        };
        let n = next.min(buf.len());
        buf[..n].fill(7);
        self.left -= n;
        Ok(n)
    }
}

#[test]
fn others_use_the_cache_while_something_large_is_written() {
    let dir = TempDir::new("derived_while_written");
    let source = sha256_hex(b"source");
    let key = |name: &[u8]| DerivedKey::from_params(&source, "bake", name).unwrap();
    let made = || ProvenanceRecord::new("tool", "1", "bake", vec![source.clone()], BTreeMap::new());
    let mut writer = DerivedCache::open_with_policy(dir.path(), LockPolicy::try_once()).unwrap();
    writer.put(key(b"old"), b"old", made()).unwrap();
    let blobs = dir.path().join("blobs");
    fs::write(blobs.join(".tmp.derived.from-a-crash"), b"half").unwrap();

    const LARGE: usize = 1 << 20;
    let mut others = || {
        // Nobody waits, and those who clean up leave alone what is being written.
        let policy = LockPolicy::try_once();
        let mut other = DerivedCache::open_with_policy(dir.path(), policy).unwrap();
        assert_eq!(other.get_bytes(&key(b"old")).unwrap().unwrap(), b"old");
        other.put(key(b"new"), b"new", made()).unwrap();
        assert_eq!(other.gc_unreferenced_blobs().unwrap().removed_blobs, 0);
        let names = fs::read_dir(&blobs).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let staged: Vec<String> = names.filter(|name| name.starts_with(".tmp.")).collect();
        assert_eq!(staged.len(), 1, "{staged:?}");
        assert!(!staged[0].contains("crash"));
    };
    let mut halves = Halves {
        left: LARGE,
        half: LARGE / 2,
        between: &mut others,
    };
    writer
        .put_streaming(key(b"large"), &mut halves, made())
        .unwrap();

    let mut after = DerivedCache::open(dir.path()).unwrap();
    assert_eq!(after.entries().count(), 3);
    assert_eq!(
        after.get_bytes(&key(b"large")).unwrap().unwrap(),
        vec![7; LARGE]
    );
    assert_eq!(after.get_bytes(&key(b"new")).unwrap().unwrap(), b"new");
}

#[test]
fn concurrent_derived_cache_contention_never_publishes_partial_or_stale_entries() {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Barrier, Condvar, Mutex, mpsc};

    const WRITERS: usize = 6;
    const READERS: usize = 3;
    const PAYLOAD_LEN: usize = 16 * 1024;
    const RACE_TIMEOUT: Duration = Duration::from_secs(10);

    struct DoneOnDrop(Arc<AtomicBool>);
    impl Drop for DoneOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    struct ReleaseOnDrop(Arc<(Mutex<bool>, Condvar)>);
    impl ReleaseOnDrop {
        fn release_now(&self) {
            let (lock, cvar) = &*self.0;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        }
    }
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.release_now();
        }
    }

    let assert_clean_cache_dir = |root: &Path| {
        assert!(!root.join("journal.wal").exists(), "stray journal.wal");
        for entry in fs::read_dir(root).expect("read cache root") {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            assert!(!name.starts_with(".tmp."), "stray root temp {name}");
            assert!(
                !name.starts_with(".pending."),
                "stray pending ticket {name}"
            );
        }
        let blobs = root.join("blobs");
        if blobs.is_dir() {
            for entry in fs::read_dir(&blobs).expect("read blobs dir") {
                let name = entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned();
                assert!(!name.starts_with(".tmp."), "stray blob temp {name}");
            }
        }
    };

    // Part A: Competing `get_or_compute` writers + concurrent readers on the same key.
    // Exactly one writer wins (`MissComputed`), all other writers observe `Hit` with the
    // exact winning bytes, and readers never observe partial/mixed/corrupt data.
    let dir = TempDir::new("derived_contention");
    let cache_root = Arc::new(dir.path().join("cache"));
    let _seed = DerivedCache::open(&*cache_root).expect("init cache");
    drop(_seed);

    let shared_src = sha256_hex(b"contended_mesh_source");
    let shared_key = DerivedKey::from_params(&shared_src, "bvh_build", b"bins=16").unwrap();
    let start_barrier = Arc::new(Barrier::new(WRITERS + READERS));
    let done = Arc::new(AtomicBool::new(false));
    let done_guard = DoneOnDrop(Arc::clone(&done));

    let mut reader_handles = Vec::with_capacity(READERS);
    for _ in 0..READERS {
        let root = Arc::clone(&cache_root);
        let key = shared_key.clone();
        let barrier = Arc::clone(&start_barrier);
        let stop = Arc::clone(&done);
        reader_handles.push(thread::spawn(move || {
            let mut cache = DerivedCache::open(&*root).expect("reader open");
            let mut observations = 0usize;
            barrier.wait();
            while !stop.load(Ordering::Acquire) || observations == 0 {
                if let Some(bytes) = cache.get_bytes(&key).expect("reader get_bytes") {
                    assert_eq!(
                        bytes.len(),
                        PAYLOAD_LEN,
                        "partial payload observed via get_bytes"
                    );
                    let tag = bytes[0];
                    assert!(
                        (1..=WRITERS as u8).contains(&tag),
                        "unexpected payload tag {tag}"
                    );
                    assert!(
                        bytes.iter().all(|&b| b == tag),
                        "torn payload observed via get_bytes"
                    );
                    observations += 1;
                }
                if let Some(mut reader) = cache
                    .open_verified_reader(&key)
                    .expect("reader open_verified_reader")
                {
                    let mut streamed = Vec::with_capacity(PAYLOAD_LEN);
                    reader.read_to_end(&mut streamed).expect("stream read");
                    assert_eq!(
                        streamed.len(),
                        PAYLOAD_LEN,
                        "partial payload observed via stream"
                    );
                    let tag = streamed[0];
                    assert!(
                        (1..=WRITERS as u8).contains(&tag),
                        "unexpected stream tag {tag}"
                    );
                    assert!(
                        streamed.iter().all(|&b| b == tag),
                        "torn payload observed via stream"
                    );
                    observations += 1;
                }
                if stop.load(Ordering::Acquire) && observations > 0 {
                    break;
                }
                // Brief sleep avoids starving writers that poll the cache lock every 10 ms.
                thread::sleep(Duration::from_millis(1));
            }
            observations
        }));
    }

    let mut writer_handles = Vec::with_capacity(WRITERS);
    for tid in 0..WRITERS {
        let root = Arc::clone(&cache_root);
        let key = shared_key.clone();
        let src = shared_src.clone();
        let barrier = Arc::clone(&start_barrier);
        writer_handles.push(thread::spawn(move || {
            let mut cache = DerivedCache::open(&*root).expect("writer open");
            let prov = ProvenanceRecord::new(
                format!("worker-{tid}"),
                "1.0",
                "bvh_build",
                vec![src],
                BTreeMap::new(),
            );
            let tag = (tid as u8) + 1;
            barrier.wait();
            cache
                .get_or_compute(key, prov, || {
                    thread::sleep(Duration::from_millis((tid % 3) as u64 * 2));
                    Ok(vec![tag; PAYLOAD_LEN])
                })
                .expect("writer get_or_compute")
        }));
    }

    let mut writer_results = Vec::with_capacity(WRITERS);
    for h in writer_handles {
        writer_results.push(h.join().expect("writer thread join"));
    }
    drop(done_guard);
    for h in reader_handles {
        let obs = h.join().expect("reader thread join");
        assert!(obs > 0, "reader must observe published entry at least once");
    }

    let miss_count = writer_results
        .iter()
        .filter(|(_, status)| *status == CacheHitStatus::MissComputed)
        .count();
    let hit_count = writer_results
        .iter()
        .filter(|(_, status)| *status == CacheHitStatus::Hit)
        .count();
    assert_eq!(
        miss_count, 1,
        "expected exactly 1 winning publisher, got {miss_count}"
    );
    assert_eq!(hit_count, WRITERS - 1);

    let winning_bytes = &writer_results[0].0;
    assert_eq!(winning_bytes.len(), PAYLOAD_LEN);
    let winning_tag = winning_bytes[0];
    assert!((1..=WRITERS as u8).contains(&winning_tag));
    assert!(winning_bytes.iter().all(|&b| b == winning_tag));
    for (bytes, _) in &writer_results {
        assert_eq!(
            bytes, winning_bytes,
            "all contenders must observe identical winning bytes"
        );
    }

    let mut reopened = DerivedCache::open(&*cache_root).expect("reopen after Part A");
    assert_eq!(
        reopened.get_bytes(&shared_key).unwrap().as_deref(),
        Some(winning_bytes.as_slice())
    );
    assert_clean_cache_dir(&cache_root);

    // Part B: Concurrent `get_or_compute` vs `invalidate_source` race.
    // Every in-flight computation for the invalidated source must fail closed with
    // `InvalidKey` and never publish a stale entry, while an unrelated source commits cleanly.
    const STALE_WORKERS: usize = 4;
    let stale_src = sha256_hex(b"invalidated_texture_source");
    let stale_key = DerivedKey::from_params(&stale_src, "mipmap_chain", b"levels=4").unwrap();
    let healthy_src = sha256_hex(b"unrelated_healthy_source");
    let healthy_key = DerivedKey::from_params(&healthy_src, "mipmap_chain", b"levels=4").unwrap();
    let healthy_payload = vec![0x5A; 4096];

    let (entered_tx, entered_rx) = mpsc::channel::<usize>();
    let release_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let release_guard = ReleaseOnDrop(Arc::clone(&release_gate));

    let mut stale_handles = Vec::with_capacity(STALE_WORKERS);
    for wid in 0..STALE_WORKERS {
        let root = Arc::clone(&cache_root);
        let key = stale_key.clone();
        let src = stale_src.clone();
        let tx = entered_tx.clone();
        let gate = Arc::clone(&release_gate);
        stale_handles.push(thread::spawn(move || {
            let mut cache = DerivedCache::open(&*root).expect("stale worker open");
            let prov = ProvenanceRecord::new(
                format!("stale-{wid}"),
                "1.0",
                "mipmap_chain",
                vec![src],
                BTreeMap::new(),
            );
            cache.get_or_compute(key, prov, || {
                let _ = tx.send(wid);
                let (lock, cvar) = &*gate;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let (released, timeout) = cvar
                    .wait_timeout_while(guard, RACE_TIMEOUT, |go| !*go)
                    .unwrap_or_else(|e| e.into_inner());
                assert!(
                    *released && !timeout.timed_out(),
                    "stale worker {wid} timed out waiting for release signal"
                );
                Ok(vec![0xEE; 8192])
            })
        }));
    }
    drop(entered_tx);

    // Wait with a bounded timeout so an unexpected worker exit/panic fails instead of hanging.
    for i in 0..STALE_WORKERS {
        entered_rx.recv_timeout(RACE_TIMEOUT).unwrap_or_else(|err| {
            panic!("stale worker {i}/{STALE_WORKERS} did not enter compute closure: {err}")
        });
    }
    assert_eq!(reopened.invalidate_source(&stale_src).unwrap(), 0);
    reopened
        .put(
            healthy_key.clone(),
            &healthy_payload,
            ProvenanceRecord::new(
                "healthy",
                "1.0",
                "mipmap_chain",
                vec![healthy_src],
                BTreeMap::new(),
            ),
        )
        .expect("unrelated put during invalidation");
    release_guard.release_now();

    for h in stale_handles {
        let res = h.join().expect("stale worker join");
        assert!(
            matches!(res, Err(AssetDbError::InvalidKey(_))),
            "stale computation must be rejected after invalidation, got {res:?}"
        );
    }

    let mut final_cache = DerivedCache::open(&*cache_root).expect("final reopen");
    assert!(
        final_cache.get_bytes(&stale_key).unwrap().is_none(),
        "stale entry must never be published"
    );
    assert_eq!(
        final_cache.get_bytes(&healthy_key).unwrap().as_deref(),
        Some(healthy_payload.as_slice())
    );
    assert_clean_cache_dir(&cache_root);
}
