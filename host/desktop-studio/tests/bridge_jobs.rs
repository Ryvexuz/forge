//! W10-K: Background bridge execution against a private `AssetDb` with
//! main-thread merge and cancel-before-commit tests.

use desktop_studio::background_jobs;
use desktop_studio::pbr_texture_bridge;

#[path = "../src/asset_merge.rs"]
mod asset_merge;

#[path = "../src/bridge_jobs.rs"]
mod bridge_jobs;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use asset_db::{AssetDb, AssetDbError, AssetId, AssetKind, ProvenanceRecord, sha256_hex};
use background_jobs::BackgroundComputePool;
use bridge_jobs::{BridgeJob, BridgeJobError};
use pbr_texture_bridge::{
    MANIFEST_FILE_NAME, PbrMapKind, PbrTextureBridgeError, PbrTextureBridgeSpec,
    run_pbr_texture_bridge,
};

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_w10k_bridge_jobs_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Deterministic snapshot of every observable record, dependency edge and
/// provenance entry in an `AssetDb`.
fn db_snapshot(db: &AssetDb) -> Vec<String> {
    let mut entries: Vec<String> = db
        .records()
        .map(|r| {
            format!(
                "{r:?} deps={:?} dependents={:?} prov={:?}",
                db.dependencies(r.id),
                db.dependents(r.id),
                db.provenance(r.id)
            )
        })
        .collect();
    entries.sort();
    entries
}

/// Relative file paths and raw bytes under `root`, sorted for deterministic comparison.
fn artifact_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .expect("strip scratch root")
                    .to_path_buf();
                let bytes = fs::read(&path).expect("read artifact file");
                files.insert(rel, bytes);
            }
        }
    }
    files
}

fn fast_pbr_spec(name: &str) -> PbrTextureBridgeSpec {
    PbrTextureBridgeSpec {
        material_name: name.to_string(),
        width: 16,
        height: 16,
        panels: 2,
        ..PbrTextureBridgeSpec::default()
    }
}

fn sample_provenance(transform: &str, parent_bytes: &[u8]) -> ProvenanceRecord {
    ProvenanceRecord {
        creator_tool: "bridge_jobs_test".to_string(),
        creator_version: "1.0".to_string(),
        parent_hashes: vec![sha256_hex(parent_bytes)],
        params: BTreeMap::from([("mode".to_string(), "async".to_string())]),
        transform_id: transform.to_string(),
        timestamp_unix_ms: 42_000,
    }
}

fn seed_target_db() -> (AssetDb, AssetId) {
    let mut db = AssetDb::new();
    let scene = db.upsert(
        "scene://main",
        AssetKind::Scene,
        b"scene-payload".to_vec(),
        BTreeMap::from([("owner".to_string(), "studio".to_string())]),
    );
    db.set_provenance(scene, sample_provenance("init_scene", b"seed"))
        .expect("set scene provenance");
    (db, scene)
}

#[test]
fn background_pbr_bridge_matches_synchronous_artifacts_and_asset_db() {
    let sync_dir = ScratchDir::new("pbr_sync");
    let async_dir = ScratchDir::new("pbr_async");
    let spec = fast_pbr_spec("brushed_panel");

    // 1. Synchronous baseline.
    let mut sync_db = AssetDb::new();
    let sync_report =
        run_pbr_texture_bridge(&spec, sync_dir.path(), &mut sync_db).expect("sync pbr bridge");

    // 2. Background execution via BridgeJob on BackgroundComputePool.
    let main_thread = thread::current().id();
    let mut pool = BackgroundComputePool::new();
    let async_out = async_dir.path().to_path_buf();
    let spec_bg = spec.clone();

    let job = BridgeJob::spawn(&mut pool, "pbr-brushed-panel", move |worker_db| {
        let worker_thread = thread::current().id();
        let report = run_pbr_texture_bridge(&spec_bg, &async_out, worker_db)?;
        Ok::<_, PbrTextureBridgeError>((worker_thread, report))
    })
    .expect("spawn bridge job");

    assert_eq!(job.label(), "pbr-brushed-panel");
    assert!(!job.is_cancelled());

    let mut async_db = AssetDb::new();
    let commit = job
        .wait_and_commit(&mut async_db)
        .expect("commit background pbr bridge");

    let (worker_thread, async_report) = commit.output;
    assert_ne!(
        worker_thread, main_thread,
        "bridge must execute on a background worker thread"
    );

    // Every generated file on disk must match the synchronous run byte-for-byte.
    let sync_files = artifact_tree(sync_dir.path());
    let async_files = artifact_tree(async_dir.path());
    assert_eq!(async_files.len(), 4, "3 PNG maps + 1 manifest JSON");
    assert_eq!(async_files, sync_files);
    assert!(
        async_dir
            .path()
            .join(&spec.material_name)
            .join(MANIFEST_FILE_NAME)
            .is_file()
    );

    // Report data and merged AssetDb must match the synchronous run identically.
    assert_eq!(async_report.material_name, sync_report.material_name);
    assert_eq!(async_report.layer_names, sync_report.layer_names);
    assert_eq!(async_report.stats, sync_report.stats);
    assert_eq!(async_report.manifest_json, sync_report.manifest_json);
    assert_eq!(async_report.manifest_sha256, sync_report.manifest_sha256);
    assert_eq!(async_report.manifest_uri, sync_report.manifest_uri);
    assert_eq!(async_report.maps.len(), sync_report.maps.len());
    for kind in PbrMapKind::ALL {
        let s = sync_report.map(kind).expect("sync map");
        let a = async_report.map(kind).expect("async map");
        assert_eq!(a.uri, s.uri);
        assert_eq!(a.png_sha256, s.png_sha256);
        assert_eq!(a.pixel_sha256, s.pixel_sha256);
        assert_eq!(a.mip, s.mip);
        assert_eq!(commit.id_map.get(&a.asset_id), Some(&s.asset_id));
    }
    assert_eq!(
        commit.id_map.get(&async_report.manifest_asset_id),
        Some(&sync_report.manifest_asset_id)
    );
    assert_eq!(db_snapshot(&async_db), db_snapshot(&sync_db));
}

#[test]
fn background_bridge_merges_records_dependencies_and_provenance_into_populated_target() {
    let dir = ScratchDir::new("populated_target");
    let spec = fast_pbr_spec("coated_alloy");

    let (mut target_db, scene_id) = seed_target_db();
    let mut pool = BackgroundComputePool::new();
    let out = dir.path().to_path_buf();

    let job = BridgeJob::spawn(&mut pool, "pbr-with-provenance", move |worker_db| {
        let report = run_pbr_texture_bridge(&spec, &out, worker_db)?;
        worker_db
            .set_provenance(
                report.manifest_asset_id,
                sample_provenance("pbr_bake", report.manifest_json.as_bytes()),
            )
            .map_err(|e| PbrTextureBridgeError::AssetDb(e.to_string()))?;
        Ok::<_, PbrTextureBridgeError>(report)
    })
    .expect("spawn job");

    let commit = job
        .wait_and_commit(&mut target_db)
        .expect("commit into populated db");

    // Pre-existing target record and provenance remain intact.
    assert_eq!(target_db.asset_count(), 5);
    assert_eq!(target_db.get(scene_id).unwrap().uri, "scene://main");
    assert_eq!(
        target_db.provenance(scene_id),
        Some(&sample_provenance("init_scene", b"seed"))
    );

    // Worker IDs collided with scene_id (AssetId(1)) and were remapped cleanly.
    let committed_manifest = commit
        .remap_id(commit.output.manifest_asset_id)
        .expect("remapped manifest id");
    assert_ne!(committed_manifest, scene_id);
    assert_eq!(
        target_db.provenance(committed_manifest),
        Some(&sample_provenance(
            "pbr_bake",
            commit.output.manifest_json.as_bytes()
        ))
    );

    let committed_maps: Vec<AssetId> = commit
        .output
        .maps
        .iter()
        .map(|m| commit.remap_id(m.asset_id).expect("remapped map id"))
        .collect();
    assert!(!committed_maps.contains(&scene_id));
    let mut actual_deps = target_db.dependencies(committed_manifest);
    actual_deps.sort();
    let mut expected_deps = committed_maps;
    expected_deps.sort();
    assert_eq!(actual_deps, expected_deps);
}

#[test]
fn cancel_after_worker_finishes_but_before_commit_merges_nothing() {
    let dir = ScratchDir::new("cancel_before_commit");
    let spec = fast_pbr_spec("cancel_post_run");
    let (mut target_db, scene_id) = seed_target_db();
    let events = target_db.subscribe("studio", None);
    let before = db_snapshot(&target_db);

    let mut pool = BackgroundComputePool::new();
    let out = dir.path().to_path_buf();
    let mut job = BridgeJob::spawn(&mut pool, "pbr-cancel-before-commit", move |worker_db| {
        run_pbr_texture_bridge(&spec, &out, worker_db)
    })
    .expect("spawn job");

    // Wait until the background worker has fully completed and staged its worker AssetDb.
    wait_until("worker finishes before cancel", || job.is_finished());

    // Cancel before calling poll_commit.
    job.cancel();
    assert!(job.is_cancelled());

    let res = job
        .poll_commit(&mut target_db)
        .expect("finished cancelled job must resolve immediately");
    assert_eq!(res, Err(BridgeJobError::Cancelled));
    assert!(job.is_consumed());

    // Second poll fails closed.
    assert_eq!(
        job.poll_commit(&mut target_db),
        Some(Err(BridgeJobError::AlreadyConsumed))
    );

    // Target AssetDb is completely untouched (no records, no events, no IDs consumed).
    assert_eq!(db_snapshot(&target_db), before);
    assert!(target_db.drain_events(events).is_empty());
    let next_id = target_db.upsert(
        "scene://next",
        AssetKind::Generic,
        b"x".to_vec(),
        BTreeMap::new(),
    );
    assert_eq!(next_id, AssetId(scene_id.0 + 1));
}

#[test]
fn cancel_while_running_discards_private_worker_db_and_merges_nothing() {
    let (mut target_db, _) = seed_target_db();
    let events = target_db.subscribe("studio", None);
    let before = db_snapshot(&target_db);

    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let saw_cancel_worker = Arc::clone(&saw_cancel);

    let mut pool = BackgroundComputePool::new();
    let job =
        BridgeJob::spawn_with_context(&mut pool, "cooperative-cancel", move |ctx, worker_db| {
            ctx.set_progress(0.25, "staging partial record");
            let id = worker_db.upsert(
                "job://partial",
                AssetKind::Mesh,
                b"partial-mesh".to_vec(),
                BTreeMap::new(),
            );
            worker_db
                .set_provenance(id, sample_provenance("partial", b"partial-mesh"))
                .expect("worker provenance");

            started_tx.send(()).expect("signal started");
            resume_rx.recv().expect("wait resume");

            if ctx.is_cancelled() {
                saw_cancel_worker.store(true, Ordering::SeqCst);
                return Ok::<_, String>("aborted-early");
            }
            Ok("finished")
        })
        .expect("spawn cooperative job");

    started_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker started");

    // Cancel via cloneable cancel token while the worker is paused mid-flight.
    let token = job.cancel_token();
    token.cancel();
    assert!(token.is_cancelled());
    assert!(job.is_cancelled());

    resume_tx.send(()).expect("release worker");

    let err = job
        .wait_and_commit(&mut target_db)
        .expect_err("cancelled running job must not commit");
    assert_eq!(err, BridgeJobError::Cancelled);
    assert!(saw_cancel.load(Ordering::SeqCst));
    assert_eq!(db_snapshot(&target_db), before);
    assert!(target_db.get_by_uri("job://partial").is_none());
    assert!(target_db.drain_events(events).is_empty());
}

#[test]
fn cancel_while_queued_skips_execution_and_merges_nothing() {
    let (mut target_db, _) = seed_target_db();
    let before = db_snapshot(&target_db);

    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
    let (blocker_release_tx, blocker_release_rx) = mpsc::channel();

    let _blocker = pool
        .spawn_job("blocker", move |_ctx| {
            blocker_started_tx.send(()).expect("blocker started");
            blocker_release_rx.recv().expect("blocker release");
            Ok("blocker done".to_string())
        })
        .expect("spawn blocker");

    blocker_started_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("blocker running");

    let ran = Arc::new(AtomicBool::new(false));
    let ran_worker = Arc::clone(&ran);
    let job = BridgeJob::spawn(&mut pool, "queued-bridge", move |worker_db| {
        ran_worker.store(true, Ordering::SeqCst);
        worker_db.upsert(
            "job://never",
            AssetKind::Generic,
            b"never".to_vec(),
            BTreeMap::new(),
        );
        Ok::<_, String>(())
    })
    .expect("spawn queued bridge");

    assert!(job.cancel_in_pool(&pool));

    // Must resolve immediately as Cancelled even while blocker still holds the only slot.
    let err = job
        .wait_and_commit(&mut target_db)
        .expect_err("cancelled queued job must fail with Cancelled");
    assert_eq!(err, BridgeJobError::Cancelled);
    assert!(!ran.load(Ordering::SeqCst), "queued closure must never run");
    assert_eq!(db_snapshot(&target_db), before);

    blocker_release_tx.send(()).expect("release blocker");
    let _ = pool.join_all();
}

#[test]
fn pool_drop_while_queued_resolves_as_cancelled_without_hanging() {
    let (mut target_db, _) = seed_target_db();
    let before = db_snapshot(&target_db);

    let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
    let (blocker_release_tx, blocker_release_rx) = mpsc::channel();

    let job = {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        pool.spawn_job("blocker", move |_ctx| {
            blocker_started_tx.send(()).expect("blocker started");
            let _ = blocker_release_rx.recv();
            Ok("done".to_string())
        })
        .expect("spawn blocker");

        blocker_started_rx
            .recv_timeout(WAIT_TIMEOUT)
            .expect("blocker running");

        BridgeJob::spawn(&mut pool, "queued-on-dropped-pool", move |worker_db| {
            worker_db.upsert(
                "job://dropped-pool",
                AssetKind::Generic,
                b"x".to_vec(),
                BTreeMap::new(),
            );
            Ok::<_, String>(())
        })
        .expect("spawn queued job")
        // Pool drops here, cancelling the queued closure.
    };

    let err = job
        .wait_and_commit(&mut target_db)
        .expect_err("dropped pool must cancel queued bridge job");
    assert_eq!(err, BridgeJobError::Cancelled);
    assert_eq!(db_snapshot(&target_db), before);

    let _ = blocker_release_tx.send(());
}

#[test]
fn failing_bridge_leaves_target_untouched_and_surfaces_typed_error() {
    let dir = ScratchDir::new("failing_bridge");
    let (mut target_db, scene_id) = seed_target_db();
    let events = target_db.subscribe("studio", None);
    let before = db_snapshot(&target_db);

    let mut pool = BackgroundComputePool::new();

    // 1. Real bridge failing validation (zero width).
    let invalid_spec = PbrTextureBridgeSpec {
        width: 0,
        ..fast_pbr_spec("invalid_panel")
    };
    let out = dir.path().to_path_buf();
    let job = BridgeJob::spawn(&mut pool, "pbr-invalid", move |worker_db| {
        run_pbr_texture_bridge(&invalid_spec, &out, worker_db)
    })
    .expect("spawn invalid pbr job");

    let err = job
        .wait_and_commit(&mut target_db)
        .expect_err("invalid bridge must fail");
    assert_eq!(
        err,
        BridgeJobError::Bridge(PbrTextureBridgeError::InvalidDimensions {
            width: 0,
            height: 16,
        })
    );
    assert_eq!(db_snapshot(&target_db), before);
    assert!(target_db.drain_events(events).is_empty());

    // 2. Bridge that mutates its private worker_db before failing must not leak partial state.
    let job_partial = BridgeJob::spawn(&mut pool, "partial-then-fail", move |worker_db| {
        let a = worker_db.upsert(
            "job://leaked_a",
            AssetKind::Mesh,
            b"a".to_vec(),
            BTreeMap::new(),
        );
        let b = worker_db.upsert(
            "job://leaked_b",
            AssetKind::Texture,
            b"b".to_vec(),
            BTreeMap::new(),
        );
        worker_db.add_dependency(a, b).expect("worker edge");
        worker_db
            .set_provenance(a, sample_provenance("partial_fail", b"b"))
            .expect("worker prov");
        Err::<(), String>("downstream write failed".to_string())
    })
    .expect("spawn partial-then-fail job");

    let err = job_partial
        .wait_and_commit(&mut target_db)
        .expect_err("partial-then-fail job must fail");
    assert_eq!(
        err,
        BridgeJobError::Bridge("downstream write failed".to_string())
    );
    assert_eq!(db_snapshot(&target_db), before);
    assert!(target_db.get_by_uri("job://leaked_a").is_none());
    assert!(target_db.get_by_uri("job://leaked_b").is_none());

    let next_id = target_db.upsert(
        "scene://after_fail",
        AssetKind::Generic,
        b"ok".to_vec(),
        BTreeMap::new(),
    );
    assert_eq!(next_id, AssetId(scene_id.0 + 1));
}

#[test]
fn panicking_worker_leaves_target_untouched_and_preserves_pool_capacity() {
    let (mut target_db, _) = seed_target_db();
    let before = db_snapshot(&target_db);

    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let panic_job = BridgeJob::spawn(&mut pool, "panicking-bridge", move |worker_db| {
        worker_db.upsert(
            "job://pre_panic",
            AssetKind::Mesh,
            b"boom".to_vec(),
            BTreeMap::new(),
        );
        panic!("simulated bridge panic");
        #[allow(unreachable_code)]
        Ok::<(), String>(())
    })
    .expect("spawn panicking job");

    let err = panic_job
        .wait_and_commit(&mut target_db)
        .expect_err("panicking job must surface Panicked");
    match err {
        BridgeJobError::Panicked(msg) => assert!(
            msg.contains("simulated bridge panic"),
            "unexpected panic message: {msg}"
        ),
        other => panic!("expected BridgeJobError::Panicked, got {other:?}"),
    }
    assert_eq!(db_snapshot(&target_db), before);

    // Pool slot must be recovered for subsequent jobs.
    let recovery_job = BridgeJob::spawn(&mut pool, "recovery-bridge", move |worker_db| {
        let id = worker_db.upsert(
            "job://recovered",
            AssetKind::Generic,
            b"ok".to_vec(),
            BTreeMap::new(),
        );
        Ok::<AssetId, String>(id)
    })
    .expect("spawn recovery job");

    let commit = recovery_job
        .wait_and_commit(&mut target_db)
        .expect("recovery job commits");
    let committed_id = commit.remap_id(commit.output).expect("remapped id");
    assert_eq!(target_db.get(committed_id).unwrap().uri, "job://recovered");
}

#[test]
fn merge_cycle_fails_closed_and_leaves_target_untouched() {
    let mut target_db = AssetDb::new();
    let texture = target_db.upsert(
        "job://texture",
        AssetKind::Texture,
        b"old-tex".to_vec(),
        BTreeMap::new(),
    );
    let mesh = target_db.upsert(
        "job://mesh",
        AssetKind::Mesh,
        b"old-mesh".to_vec(),
        BTreeMap::new(),
    );
    target_db
        .add_dependency(texture, mesh)
        .expect("target edge texture -> mesh");
    let events = target_db.subscribe("studio", None);
    let before = db_snapshot(&target_db);

    let mut pool = BackgroundComputePool::new();
    let job = BridgeJob::spawn(&mut pool, "cyclic-worker", move |worker_db| {
        let w_mesh = worker_db.upsert(
            "job://mesh",
            AssetKind::Mesh,
            b"new-mesh".to_vec(),
            BTreeMap::new(),
        );
        let w_tex = worker_db.upsert(
            "job://texture",
            AssetKind::Texture,
            b"new-tex".to_vec(),
            BTreeMap::new(),
        );
        let w_extra = worker_db.upsert(
            "job://extra",
            AssetKind::Generic,
            b"extra".to_vec(),
            BTreeMap::new(),
        );
        // Opposite edge of target's texture -> mesh.
        worker_db
            .add_dependency(w_mesh, w_tex)
            .expect("worker edge");
        worker_db
            .add_dependency(w_extra, w_mesh)
            .expect("worker extra edge");
        Ok::<(), String>(())
    })
    .expect("spawn cyclic worker");

    let err = job
        .wait_and_commit(&mut target_db)
        .expect_err("merge cycle must fail closed");
    assert_eq!(
        err,
        BridgeJobError::Merge(AssetDbError::CycleDetected {
            from: mesh,
            to: texture,
        })
    );
    assert_eq!(db_snapshot(&target_db), before);
    assert!(target_db.get_by_uri("job://extra").is_none());
    assert!(target_db.drain_events(events).is_empty());
}

#[test]
fn poll_commit_is_non_blocking_until_ready_and_drop_cancels_uncommitted_state() {
    struct DropTracker(Arc<AtomicBool>);
    impl Drop for DropTracker {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let (mut target_db, _) = seed_target_db();
    let before = db_snapshot(&target_db);

    let (gate_tx, gate_rx) = mpsc::channel();
    let mut pool = BackgroundComputePool::new();
    let mut job = BridgeJob::spawn(&mut pool, "gated-poll", move |worker_db| {
        gate_rx.recv().expect("gate open");
        let id = worker_db.upsert(
            "job://polled",
            AssetKind::Generic,
            b"polled-data".to_vec(),
            BTreeMap::new(),
        );
        Ok::<AssetId, String>(id)
    })
    .expect("spawn gated job");

    // Non-blocking poll and short timeout return None while worker is running.
    assert!(job.poll_commit(&mut target_db).is_none());
    assert!(
        job.wait_and_commit_timeout(&mut target_db, Duration::from_millis(10))
            .is_none()
    );
    assert_eq!(db_snapshot(&target_db), before);

    gate_tx.send(()).expect("open gate");
    let commit = job
        .wait_and_commit_timeout(&mut target_db, WAIT_TIMEOUT)
        .expect("should finish within timeout")
        .expect("commit succeeds");
    assert_eq!(
        target_db
            .get(commit.remap_id(commit.output).expect("remapped"))
            .unwrap()
            .uri,
        "job://polled"
    );

    // Dropping an uncommitted BridgeJob cancels its token and frees staged output immediately.
    let dropped_flag = Arc::new(AtomicBool::new(false));
    let dropped_worker = Arc::clone(&dropped_flag);
    let drop_job = BridgeJob::spawn(&mut pool, "dropped-before-commit", move |worker_db| {
        worker_db.upsert(
            "job://abandoned",
            AssetKind::Generic,
            b"abandoned".to_vec(),
            BTreeMap::new(),
        );
        Ok::<DropTracker, String>(DropTracker(dropped_worker))
    })
    .expect("spawn drop job");

    let token = drop_job.cancel_token();
    wait_until("drop_job finishes", || drop_job.is_finished());
    assert!(!dropped_flag.load(Ordering::SeqCst));
    drop(drop_job);
    assert!(token.is_cancelled());
    assert!(
        dropped_flag.load(Ordering::SeqCst),
        "dropping uncommitted BridgeJob must immediately free staged worker state"
    );
    assert!(target_db.get_by_uri("job://abandoned").is_none());
}
