//! Integration tests for W11-B `jobs_panel`: background job states,
//! idempotent cancellation wiring, and project artifact on-disk resolution.

use crate::scratch;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use desktop_studio::DesktopStudioApp;
use desktop_studio::background_jobs::BackgroundComputePool;
use desktop_studio::jobs_panel::{
    ArtifactDiskStatus, JobCancelToken, JobRow, JobStatus, JobsPanelState, JobsPanelTab,
    PanelSelection,
};
use desktop_studio::project_docs::artifact_index::{self, ArtifactIndex, ArtifactRecord};
use editor_shell::viewport_state::BackgroundJobInfo;
use foundation::sha256::sha256_hex;

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

fn test_dir(name: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
}

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn make_info(
    job_id: u64,
    label: &str,
    progress: f32,
    completed: bool,
    succeeded: bool,
    summary: &str,
) -> BackgroundJobInfo {
    BackgroundJobInfo {
        job_id,
        label: label.to_string(),
        progress,
        completed,
        succeeded,
        summary: summary.to_string(),
    }
}

#[test]
fn panel_visibility_tab_clone_and_debug() {
    let mut panel = JobsPanelState::default();
    assert!(!panel.is_open());
    assert_eq!(panel.active_tab(), JobsPanelTab::Jobs);
    assert!(panel.jobs().is_empty());
    assert!(panel.artifacts().is_empty());
    assert!(panel.selected().is_none());
    assert!(panel.last_status().is_none());

    panel.open();
    assert!(panel.is_open());
    assert!(!panel.toggle());
    assert!(!panel.is_open());
    panel.set_open(true);
    assert!(panel.is_open());

    panel.set_active_tab(JobsPanelTab::Artifacts);
    assert_eq!(panel.active_tab(), JobsPanelTab::Artifacts);

    let cloned = panel.clone();
    assert!(cloned.is_open());
    assert_eq!(cloned.active_tab(), JobsPanelTab::Artifacts);
    assert!(format!("{cloned:?}").contains("JobsPanelState"));

    panel.close();
    assert!(!panel.is_open());
}

#[test]
fn classifies_all_job_statuses_and_clamps_progress() {
    let infos = vec![
        make_info(1, "mesh-bake", 0.42, false, false, "baking AO"),
        make_info(2, "queued-sim", f32::NAN, false, false, "queued"),
        make_info(3, "lightmap", 1.5, true, true, "done"),
        make_info(4, "export-err", 1.0, true, false, "error: disk full"),
        make_info(5, "empty-err", -0.2, true, false, "   "),
        make_info(
            6,
            "pool-cancel",
            1.0,
            true,
            false,
            "cancelled: pool dropped",
        ),
        make_info(7, "bridge-cancel", 1.0, true, false, "error: cancelled"),
        make_info(8, "sim-cancel", 1.0, true, true, "cancelled"),
    ];

    let mut panel = JobsPanelState::new();
    panel.refresh_jobs_from_infos(&infos);

    let j1 = panel.job(1).expect("job 1");
    assert_eq!(j1.status, JobStatus::Running);
    assert_eq!(j1.stage, "baking AO");
    assert_eq!(j1.progress_percent(), 42);
    assert!(j1.is_cancellable());

    let j2 = panel.job(2).expect("job 2");
    assert_eq!(j2.status, JobStatus::Running);
    assert_eq!(j2.progress, 0.0);
    assert_eq!(j2.progress_percent(), 0);
    assert!(j2.is_cancellable());

    let j3 = panel.job(3).expect("job 3");
    assert_eq!(j3.status, JobStatus::Completed);
    assert_eq!(j3.progress, 1.0);
    assert_eq!(j3.progress_percent(), 100);
    assert!(!j3.is_cancellable());

    let j4 = panel.job(4).expect("job 4");
    assert_eq!(j4.status, JobStatus::Failed("error: disk full".to_string()));
    assert_eq!(j4.status.failure_message(), Some("error: disk full"));
    assert!(!j4.is_cancellable());

    let j5 = panel.job(5).expect("job 5");
    assert_eq!(j5.status, JobStatus::Failed("failed".to_string()));
    assert_eq!(j5.progress, 0.0);

    for id in [6, 7, 8] {
        let row = panel.job(id).expect("cancelled job");
        assert_eq!(row.status, JobStatus::Cancelled, "job {id}");
        assert!(!row.is_cancellable());
        assert!(row.status.is_terminal());
    }

    let summary = panel.jobs_summary();
    assert_eq!(summary.total, 8);
    assert_eq!(summary.running, 2);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.failed, 2);
    assert_eq!(summary.cancelled, 3);
    assert_eq!(summary.cancellable, 2);
    assert_eq!(summary.cancel_requested, 0);

    let direct = JobRow::from_info(&infos[0], true);
    assert!(direct.cancel_requested);
    assert!(!direct.is_cancellable());
}

#[test]
fn cancel_token_and_panel_actions_are_idempotent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let token = JobCancelToken::new(move || {
        calls_cb.fetch_add(1, Ordering::SeqCst);
    });

    let mut panel = JobsPanelState::new();
    panel.register_cancel_token(10, token.clone());
    panel.refresh_jobs_from_infos(&[
        make_info(10, "running", 0.3, false, false, "step 3/10"),
        make_info(11, "unwired", 0.1, false, false, "running"),
        make_info(12, "finished", 1.0, true, true, "ok"),
    ]);

    // No selection yet.
    assert!(!panel.cancel_selected());
    assert_eq!(panel.last_status(), Some("no job selected"));

    // Job without a cancel token cannot be cancelled without a pool.
    assert!(!panel.cancel_job(11));
    assert!(!panel.job(11).unwrap().cancel_requested);

    // Terminal job cannot be cancelled.
    assert!(!panel.cancel_job(12));

    // Unknown job cannot be cancelled.
    assert!(!panel.cancel_job(999));

    // First cancel succeeds and invokes token callback exactly once.
    assert!(panel.select_job(10));
    assert_eq!(panel.selected(), Some(&PanelSelection::Job(10)));
    assert_eq!(panel.selected_job_id(), Some(10));
    let mut cloned_panel = panel.clone();

    assert!(panel.cancel_selected());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(token.is_cancelled());
    assert!(panel.job(10).unwrap().cancel_requested);
    assert!(!panel.job(10).unwrap().is_cancellable());
    assert_eq!(panel.jobs_summary().cancel_requested, 1);
    assert_eq!(panel.jobs_summary().cancellable, 1);

    // Second cancel on the same panel is a no-op.
    assert!(!panel.cancel_job(10));
    assert!(!panel.cancel_selected());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Cancel on a cloned panel sharing the token is also idempotent.
    assert!(!cloned_panel.cancel_job(10));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // External token cancellation before cancel_job is respected and idempotent.
    let ext_flag = Arc::new(AtomicBool::new(false));
    let ext_token = JobCancelToken::from_flag(Arc::clone(&ext_flag));
    assert!(ext_token.cancel());
    assert!(ext_flag.load(Ordering::SeqCst));
    assert!(!ext_token.cancel());
    panel.register_cancel_token(11, ext_token);
    assert!(panel.job(11).unwrap().cancel_requested);
    assert!(!panel.cancel_job(11));

    // Once job completes and refreshes, selection stays but token is released.
    panel.refresh_jobs_from_infos(&[make_info(10, "running", 1.0, true, false, "cancelled")]);
    assert_eq!(panel.selected_job_id(), Some(10));
    assert_eq!(panel.job(10).unwrap().status, JobStatus::Cancelled);
    assert!(panel.unregister_cancel_token(10).is_none());

    // Refresh without job 10 clears dangling selection.
    panel.refresh_jobs_from_infos(&[]);
    assert!(panel.selected().is_none());
}

#[test]
fn live_pool_running_queued_completed_failed_and_cancelled_jobs() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let started = Arc::new(Barrier::new(2));
    let started_worker = Arc::clone(&started);
    let release = Arc::new(AtomicBool::new(false));
    let release_worker = Arc::clone(&release);
    let queued_ran = Arc::new(AtomicBool::new(false));
    let queued_ran_worker = Arc::clone(&queued_ran);

    let running_id = pool
        .spawn_job("worker-cancel", move |ctx| {
            ctx.set_progress(0.25, "waiting");
            started_worker.wait();
            while !ctx.is_cancelled() && !release_worker.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(2));
            }
            if ctx.is_cancelled() {
                Err("cancelled".to_string())
            } else {
                Ok("completed".to_string())
            }
        })
        .expect("spawn running job");

    let queued_id = pool
        .spawn_job("queued-cancel", move |_ctx| {
            queued_ran_worker.store(true, Ordering::SeqCst);
            Ok("should not run".to_string())
        })
        .expect("spawn queued job");

    started.wait();

    let mut panel = JobsPanelState::new();
    let custom_cancel_hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&custom_cancel_hits);
    panel.register_cancel_fn(running_id, move || {
        hits_cb.fetch_add(1, Ordering::SeqCst);
    });

    panel.refresh_jobs(&pool);
    assert_eq!(panel.job(running_id).unwrap().status, JobStatus::Running);
    assert_eq!(panel.job(running_id).unwrap().progress_percent(), 25);
    assert_eq!(panel.job(queued_id).unwrap().status, JobStatus::Running);
    assert_eq!(panel.job(queued_id).unwrap().stage, "queued");

    // Cancel queued job synchronously; it never runs.
    assert!(panel.select_job(queued_id));
    assert!(panel.cancel_selected_in_pool(&pool));
    assert!(!panel.cancel_job_in_pool(queued_id, &pool));
    assert_eq!(panel.job(queued_id).unwrap().status, JobStatus::Cancelled);
    assert!(!queued_ran.load(Ordering::SeqCst));

    // Cancel running job via pool; idempotent on repeated calls.
    assert!(panel.cancel_job_in_pool(running_id, &pool));
    assert!(!panel.cancel_job_in_pool(running_id, &pool));
    assert_eq!(custom_cancel_hits.load(Ordering::SeqCst), 1);

    wait_until("running job cancelled", || pool.active_count() == 0);
    release.store(true, Ordering::SeqCst);

    let ok_id = pool
        .spawn_job("ok-job", |ctx| {
            ctx.set_progress(1.0, "finishing");
            Ok("finished cleanly".to_string())
        })
        .expect("spawn ok job");
    let fail_id = pool
        .spawn_job("fail-job", |_ctx| Err("bad input".to_string()))
        .expect("spawn fail job");
    wait_until("all jobs finished", || pool.active_count() == 0);

    panel.refresh_jobs(&pool);
    assert_eq!(panel.job(running_id).unwrap().status, JobStatus::Cancelled);
    assert_eq!(panel.job(queued_id).unwrap().status, JobStatus::Cancelled);
    assert_eq!(panel.job(ok_id).unwrap().status, JobStatus::Completed);
    assert_eq!(
        panel.job(fail_id).unwrap().status,
        JobStatus::Failed("error: bad input".to_string())
    );
    assert!(!panel.cancel_job_in_pool(ok_id, &pool));
    assert!(!panel.cancel_job_in_pool(fail_id, &pool));

    let summary = panel.jobs_summary();
    assert_eq!(summary.total, 4);
    assert_eq!(summary.running, 0);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.cancelled, 2);
}

#[test]
fn artifacts_report_present_missing_changed_unresolved_and_verify() {
    let dir = test_dir("jobs-panel-artifacts");
    let present_path = dir.join("exports/mesh.glb");
    let changed_path = dir.join("terrain/height.tif");
    let missing_path = dir.join("audio/theme.wav");
    let extensionless_path = dir.join("notes/README");
    let dir_collision_path = dir.join("cache/blob.bin");

    for path in [
        &present_path,
        &changed_path,
        &missing_path,
        &extensionless_path,
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    fs::write(&present_path, b"glb-bytes-123").unwrap();
    fs::write(&changed_path, b"height-v1").unwrap();
    fs::write(&missing_path, b"wav-audio").unwrap();
    fs::write(&extensionless_path, b"hello").unwrap();

    fs::create_dir_all(&dir_collision_path).unwrap();

    let mut index = ArtifactIndex::new();
    index
        .insert_file(&dir, "asset://mesh", "exports/mesh.glb")
        .unwrap();
    index
        .insert_file(&dir, "asset://dem", "terrain/height.tif")
        .unwrap();
    index
        .insert_file(&dir, "asset://audio", "audio/theme.wav")
        .unwrap();
    index
        .insert_file(&dir, "asset://readme", "notes/README")
        .unwrap();
    index
        .insert(ArtifactRecord::new("asset://dir", "cache/blob.bin", &sha256_hex(b"x"), 1).unwrap())
        .unwrap();

    // Unsaved project root -> Unresolved.
    let mut panel = JobsPanelState::new();
    panel.refresh_artifacts(&index, None);
    let unresolved = panel.artifacts_summary();
    assert_eq!(unresolved.total, 5);
    assert_eq!(unresolved.unresolved, 5);
    assert_eq!(
        panel.artifact("asset://mesh").unwrap().status,
        ArtifactDiskStatus::Unresolved
    );

    // Mutate disk: remove audio file, overwrite height.tif with different size.
    fs::remove_file(&missing_path).unwrap();
    fs::write(&changed_path, b"height-v2-longer").unwrap();

    panel.refresh_artifacts(&index, Some(&dir));

    let mesh = panel.artifact("asset://mesh").unwrap();
    assert_eq!(mesh.status, ArtifactDiskStatus::Present);
    assert_eq!(mesh.kind, "glb");
    assert_eq!(mesh.expected_bytes, 13);
    assert_eq!(mesh.disk_bytes, Some(13));
    assert_eq!(mesh.display_bytes(), 13);
    assert!(!mesh.verified_hash);
    assert!(mesh.is_present());
    assert!(!mesh.is_missing());

    let dem = panel.artifact("asset://dem").unwrap();
    assert_eq!(
        dem.status,
        ArtifactDiskStatus::Changed {
            expected_bytes: 9,
            actual_bytes: 16,
        }
    );
    assert_eq!(dem.kind, "tif");
    assert_eq!(dem.display_bytes(), 16);

    let audio = panel.artifact("asset://audio").unwrap();
    assert_eq!(audio.status, ArtifactDiskStatus::Missing);
    assert_eq!(audio.kind, "wav");
    assert_eq!(audio.disk_bytes, None);
    assert_eq!(audio.display_bytes(), 9);
    assert!(audio.is_missing());

    let readme = panel.artifact("asset://readme").unwrap();
    assert_eq!(readme.status, ArtifactDiskStatus::Present);
    assert_eq!(readme.kind, "file");

    let blob = panel.artifact("asset://dir").unwrap();
    assert!(matches!(blob.status, ArtifactDiskStatus::Unreadable(_)));

    let summary = panel.artifacts_summary();
    assert_eq!(summary.total, 5);
    assert_eq!(summary.present, 2);
    assert_eq!(summary.changed, 1);
    assert_eq!(summary.missing, 1);
    assert_eq!(summary.unreadable, 1);
    assert_eq!(summary.unresolved, 0);
    assert_eq!(summary.total_indexed_bytes, 13 + 9 + 9 + 5 + 1);
    assert_eq!(summary.total_disk_bytes, 13 + 16 + 5);

    // Selection switches to Artifacts tab and clears if removed.
    assert!(panel.select_artifact("asset://audio"));
    assert_eq!(panel.active_tab(), JobsPanelTab::Artifacts);
    assert_eq!(panel.selected_artifact_uri(), Some("asset://audio"));
    assert_eq!(
        panel.selected_artifact().unwrap().status,
        ArtifactDiskStatus::Missing
    );

    // Same-size content change: fast metadata sees Present, full verify catches Changed.
    fs::write(&present_path, b"GLB-BYTES-999").unwrap();
    panel.refresh_artifacts(&index, Some(&dir));
    assert_eq!(
        panel.artifact("asset://mesh").unwrap().status,
        ArtifactDiskStatus::Present
    );

    let report = panel.verify_artifacts(&index, &dir).unwrap();
    assert_eq!(report.intact, 1);
    let mesh_verified = panel.artifact("asset://mesh").unwrap();
    assert!(mesh_verified.verified_hash);
    assert_eq!(
        mesh_verified.status,
        ArtifactDiskStatus::Changed {
            expected_bytes: 13,
            actual_bytes: 13,
        }
    );

    // Missing project folder marks all records Missing.
    let missing_root = dir.join("does-not-exist");
    panel.refresh_artifacts(&index, Some(&missing_root));
    assert_eq!(panel.artifacts_summary().missing, 5);

    // Removing selected artifact clears selection.
    panel.refresh_artifacts(&ArtifactIndex::new(), Some(&dir));
    assert!(panel.selected().is_none());
}

#[cfg(unix)]
#[test]
fn escaping_symlink_artifact_is_reported_unreadable() {
    use std::os::unix::fs::symlink;

    let dir = test_dir("jobs-panel-symlink");
    let project_root = dir.join("project");
    let outside = dir.join("secret.txt");
    fs::create_dir_all(&project_root).unwrap();
    fs::write(&outside, b"secret").unwrap();
    symlink(&outside, project_root.join("escape.txt")).unwrap();

    let mut index = ArtifactIndex::new();
    index
        .insert(
            ArtifactRecord::new("asset://escape", "escape.txt", &sha256_hex(b"secret"), 6).unwrap(),
        )
        .unwrap();

    let mut panel = JobsPanelState::new();
    panel.refresh_artifacts(&index, Some(&project_root));
    let row = panel.artifact("asset://escape").unwrap();
    assert!(
        matches!(row.status, ArtifactDiskStatus::Unreadable(_)),
        "expected Unreadable for escaping symlink, got {:?}",
        row.status
    );
}

#[test]
fn refresh_from_app_reads_bg_pool_and_saved_artifact_index() {
    let dir = test_dir("jobs-panel-app");
    let keep = dir.join("exports/keep.glb");
    let gone = dir.join("exports/gone.glb");
    fs::create_dir_all(keep.parent().unwrap()).unwrap();
    fs::write(&keep, b"keep-data").unwrap();
    fs::write(&gone, b"gone-data").unwrap();

    let mut index = ArtifactIndex::new();
    index
        .insert_file(&dir, "asset://keep", "exports/keep.glb")
        .unwrap();
    index
        .insert_file(&dir, "asset://gone", "exports/gone.glb")
        .unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_artifact_index(index).unwrap();
    app.save_project_as(&dir.join("scene.bssession")).unwrap();

    fs::remove_file(&gone).unwrap();

    let job_id = app
        .bg_pool
        .spawn_job("app-bg-job", |_ctx| Ok("all good".to_string()))
        .unwrap();
    wait_until("app bg job done", || app.bg_pool.active_count() == 0);

    let mut panel = JobsPanelState::new();
    panel.refresh_from_app(&app).unwrap();

    assert_eq!(panel.job(job_id).unwrap().status, JobStatus::Completed);
    assert_eq!(
        panel.artifact("asset://keep").unwrap().status,
        ArtifactDiskStatus::Present
    );
    assert_eq!(
        panel.artifact("asset://gone").unwrap().status,
        ArtifactDiskStatus::Missing
    );
    assert_eq!(panel.jobs_summary().completed, 1);
    assert_eq!(panel.artifacts_summary().present, 1);
    assert_eq!(panel.artifacts_summary().missing, 1);
    assert!(panel.last_status().unwrap().contains("1 missing"));
}

#[test]
fn classifies_cancellation_variants_without_false_positives() {
    let cancelled_summaries = [
        "cancelled",
        "canceled",
        "error: cancelled",
        "error: canceled",
        "ERROR: cancelled",
        "cancelled: pool dropped",
        "canceled: shutdown",
        "export cancelled",
        "export canceled",
        "error: export cancelled",
        "error: export canceled",
        "ERROR: Export Cancelled",
        "export cancelled: user abort",
        "export canceled: stage 2",
        "job cancelled",
        "job canceled",
        "job cancelled: timeout",
        "job canceled: timeout",
        "bridge job cancelled before commit",
        "model command cancelled",
    ];
    let failed_summaries = [
        "error: failed to cancel export",
        "cannot cancel job",
        "error: disk full while cancelling",
        "cancellation token poisoned",
        "export failed: user tried to cancel",
        "error: export cancelled_flag unexpected",
    ];

    let mut infos = Vec::new();
    let mut next_id = 1_u64;
    for summary in cancelled_summaries {
        infos.push(make_info(next_id, "cancel-case", 1.0, true, false, summary));
        next_id += 1;
    }
    let first_failed_id = next_id;
    for summary in failed_summaries {
        infos.push(make_info(next_id, "fail-case", 1.0, true, false, summary));
        next_id += 1;
    }

    let mut panel = JobsPanelState::new();
    panel.refresh_jobs_from_infos(&infos);

    for (idx, summary) in cancelled_summaries.iter().enumerate() {
        let id = idx as u64 + 1;
        assert_eq!(
            panel.job(id).unwrap().status,
            JobStatus::Cancelled,
            "expected Cancelled for summary {summary:?}"
        );
    }
    for (idx, summary) in failed_summaries.iter().enumerate() {
        let id = first_failed_id + idx as u64;
        assert_eq!(
            panel.job(id).unwrap().status,
            JobStatus::Failed((*summary).to_string()),
            "expected Failed for summary {summary:?}"
        );
    }
}

#[test]
fn cancel_job_in_pool_rejects_job_that_finished_after_last_refresh() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let started = Arc::new(Barrier::new(2));
    let started_worker = Arc::clone(&started);
    let release = Arc::new(AtomicBool::new(false));
    let release_worker = Arc::clone(&release);

    let job_id = pool
        .spawn_job("finishes-before-cancel", move |_ctx| {
            started_worker.wait();
            while !release_worker.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(2));
            }
            Ok("done".to_string())
        })
        .expect("spawn job");

    started.wait();

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    let token = JobCancelToken::new(move || {
        hits_cb.fetch_add(1, Ordering::SeqCst);
    });

    let mut panel = JobsPanelState::new();
    panel.register_cancel_token(job_id, token.clone());
    panel.refresh_jobs(&pool);
    assert_eq!(panel.job(job_id).unwrap().status, JobStatus::Running);

    // Let the job finish without refreshing the panel first.
    release.store(true, Ordering::SeqCst);
    wait_until("job completed", || pool.active_count() == 0);

    assert!(!panel.cancel_job_in_pool(job_id, &pool));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(!token.is_cancelled());
    let row = panel.job(job_id).expect("refreshed job row");
    assert_eq!(row.status, JobStatus::Completed);
    assert!(!row.cancel_requested);
    assert_eq!(
        panel.last_status(),
        Some(format!("job #{job_id} already Completed").as_str())
    );
    assert!(panel.unregister_cancel_token(job_id).is_none());
}

#[test]
fn refresh_jobs_prunes_orphaned_cancel_tokens() {
    let mut panel = JobsPanelState::new();
    let live_token = JobCancelToken::new(|| {});
    let orphan_active_token = JobCancelToken::new(|| {});
    let orphan_cancelled_token = JobCancelToken::new(|| {});
    assert!(orphan_cancelled_token.cancel());

    panel.register_cancel_token(1, live_token);
    panel.register_cancel_token(2, orphan_active_token);
    panel.register_cancel_token(3, orphan_cancelled_token);

    // Refresh contains only job 1; tokens for jobs 2 and 3 must be pruned.
    panel.refresh_jobs_from_infos(&[make_info(1, "live", 0.5, false, false, "running")]);
    assert!(panel.unregister_cancel_token(2).is_none());
    assert!(panel.unregister_cancel_token(3).is_none());
    assert!(panel.unregister_cancel_token(1).is_some());

    // If job 3's ID later reappears, stale cancel_requested state must not linger.
    panel.refresh_jobs_from_infos(&[make_info(3, "reused", 0.1, false, false, "starting")]);
    assert!(!panel.job(3).unwrap().cancel_requested);
}

#[test]
fn verify_artifacts_clears_stale_rows_on_error() {
    let dir = test_dir("jobs-panel-verify-error");
    let file = dir.join("exports/mesh.glb");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"mesh-data").unwrap();

    let mut index = ArtifactIndex::new();
    index
        .insert_file(&dir, "asset://mesh", "exports/mesh.glb")
        .unwrap();

    let mut panel = JobsPanelState::new();
    panel.refresh_artifacts(&index, Some(&dir));
    assert_eq!(
        panel.artifact("asset://mesh").unwrap().status,
        ArtifactDiskStatus::Present
    );
    assert!(panel.select_artifact("asset://mesh"));

    let missing_root = dir.join("project-gone");
    assert!(panel.verify_artifacts(&index, &missing_root).is_err());
    assert!(panel.artifacts().is_empty());
    assert!(panel.selected().is_none());
    assert!(
        panel
            .last_status()
            .is_some_and(|s| s.contains("artifact verification failed"))
    );
}

#[test]
fn refresh_from_app_refreshes_jobs_even_when_artifact_index_is_invalid() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_project_doc(artifact_index::DOC_KEY, "{not-valid-json".to_string())
        .unwrap();

    let job_id = app
        .bg_pool
        .spawn_job("survives-bad-index", |_ctx| Ok("ok".to_string()))
        .unwrap();
    wait_until("app job done", || app.bg_pool.active_count() == 0);

    let mut panel = JobsPanelState::new();
    assert!(panel.refresh_from_app(&app).is_err());
    assert_eq!(panel.job(job_id).unwrap().status, JobStatus::Completed);
}
