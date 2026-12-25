//! Regression tests for cancelling queued background jobs before they start.
//!
//! When a queued job is cancelled in `BackgroundComputePool`, its closure is
//! dropped without running so its result slot stays empty. Both
//! `poll_dev_cargo` and `poll_media_workspace_export` must notice the terminal
//! state, clear their pending handle, report an honest status, and allow a
//! subsequent job to start and complete.

use crate::scratch;

use desktop_studio::{
    DesktopStudioApp, background_jobs::DEFAULT_MAX_CONCURRENT_JOBS,
    media_workspace::MediaWorkspaceConfig, modes_ui::ModeUiAction, studio_shell::StudioId,
};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

const CHILD: &str = "STUDIO_QUEUED_CANCEL_PHASE";
const DEV_TEST: &str = "cancelled_queued_dev_cargo_clears_and_allows_retry";

const TINY_CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 64,
    height: 36,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 1 << 20,
};

const TINY_LIB: &str = r#"pub fn add_one(v: i32) -> i32 {
    v + 1
}
"#;

struct BlockerGate {
    state: Mutex<(usize, bool)>,
    cv: Condvar,
}

impl BlockerGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((0, false)),
            cv: Condvar::new(),
        })
    }

    fn wait_until_running(&self, expected: usize) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while st.0 < expected {
            st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.1 = true;
        self.cv.notify_all();
    }
}

/// Ensures blocker workers are always released and reaped even if an assertion panics.
struct BlockerGuard<'a> {
    app: &'a mut DesktopStudioApp,
    gate: Arc<BlockerGate>,
    ids: Vec<u64>,
    released: bool,
}

impl<'a> BlockerGuard<'a> {
    fn fill_all_workers(app: &'a mut DesktopStudioApp) -> Self {
        let count = app.bg_pool.max_concurrent();
        assert_eq!(count, DEFAULT_MAX_CONCURRENT_JOBS);
        let gate = BlockerGate::new();
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            let g = Arc::clone(&gate);
            let id = app
                .bg_pool
                .spawn_job(format!("blocker-{i}"), move |_| {
                    let mut st = g.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.0 += 1;
                    g.cv.notify_all();
                    while !st.1 {
                        st = g.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    Ok("released".into())
                })
                .expect("spawn blocker");
            ids.push(id);
        }
        gate.wait_until_running(count);
        assert_eq!(app.bg_pool.running_count(), count);
        assert_eq!(app.bg_pool.queued_count(), 0);
        Self {
            app,
            gate,
            ids,
            released: false,
        }
    }

    fn release_and_reap(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        self.gate.release();
        for id in self.ids.drain(..) {
            if let Some(handle) = self.app.bg_pool.take_job(id) {
                let info = handle.wait();
                assert!(info.succeeded, "blocker failed: {}", info.summary);
            }
        }
    }
}

impl Drop for BlockerGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.gate.release();
            for id in self.ids.drain(..) {
                if let Some(handle) = self.app.bg_pool.take_job(id) {
                    let _ = handle.wait();
                }
            }
        }
    }
}

fn wait_for_export(app: &mut DesktopStudioApp, dest: &Path) {
    let start = Instant::now();
    loop {
        if let Some(result) = app.poll_media_workspace_export() {
            let report = result.expect("retry media export must succeed");
            assert_eq!(report.dir, dest);
            assert!(dest.join("manifest.txt").is_file());
            assert!(app.media_workspace_export_job().is_none());
            assert!(
                app.mode_status.starts_with("Exported"),
                "{}",
                app.mode_status
            );
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "retry media export hung"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn media_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(TINY_CONFIG).unwrap();
    app
}

#[test]
fn cancelled_queued_media_export_clears_and_allows_retry() {
    let root = scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "queued-media-cancel",
    );
    let mut app = media_app();

    // Case 1: cancel via pool.request_cancel (Jobs panel path).
    let cancelled_dest = root.join("cancelled-pool");
    let job_id = {
        let guard = BlockerGuard::fill_all_workers(&mut app);
        let id = guard
            .app
            .start_media_workspace_export(&cancelled_dest)
            .unwrap();
        assert_eq!(guard.app.bg_pool.queued_count(), 1);
        assert_eq!(
            guard.app.bg_pool.job_info(id).unwrap().summary,
            "queued",
            "5th job must be queued behind 4 busy workers"
        );
        assert!(
            guard
                .app
                .start_media_workspace_export(&root.join("refused"))
                .unwrap_err()
                .contains("already running")
        );
        assert!(guard.app.bg_pool.request_cancel(id));
        let info = guard.app.bg_pool.job_info(id).expect("cancelled record");
        assert!(info.completed && !info.succeeded);
        assert_eq!(info.summary, "cancelled");

        let outcome = guard
            .app
            .poll_media_workspace_export()
            .expect("poll must clear cancelled queued export");
        let err = outcome.unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(guard.app.media_workspace_export_job().is_none());
        assert!(
            guard.app.bg_pool.job_info(id).is_none(),
            "cancelled export must be reaped"
        );
        assert!(
            guard.app.mode_status.contains("cancelled"),
            "{}",
            guard.app.mode_status
        );
        assert!(guard.app.poll_media_workspace_export().is_none());
        guard.release_and_reap();
        id
    };
    assert!(!cancelled_dest.exists());
    assert!(app.bg_pool.job_info(job_id).is_none());

    // Subsequent export starts and completes cleanly.
    let retry_dest = root.join("retry-after-pool-cancel");
    app.start_media_workspace_export(&retry_dest).unwrap();
    wait_for_export(&mut app, &retry_dest);

    // Case 2: cancel via detached handle (take_job + handle.request_cancel).
    let detached_dest = root.join("cancelled-detached");
    {
        let guard = BlockerGuard::fill_all_workers(&mut app);
        let id = guard
            .app
            .start_media_workspace_export(&detached_dest)
            .unwrap();
        assert_eq!(guard.app.bg_pool.queued_count(), 1);
        let handle = guard.app.bg_pool.take_job(id).expect("take queued export");
        handle.request_cancel();
        assert!(guard.app.bg_pool.job_info(id).is_none());

        let outcome = guard
            .app
            .poll_media_workspace_export()
            .expect("poll must clear detached cancelled queued export");
        let err = outcome.unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(guard.app.media_workspace_export_job().is_none());
        assert!(
            guard.app.mode_status.contains("cancelled"),
            "{}",
            guard.app.mode_status
        );
        guard.release_and_reap();
    }
    assert!(!detached_dest.exists());

    let retry2_dest = root.join("retry-after-detached-cancel");
    app.start_media_workspace_export(&retry2_dest).unwrap();
    wait_for_export(&mut app, &retry2_dest);

    app.close_media_workspace().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cancelled_queued_dev_cargo_clears_and_allows_retry() {
    if env::var_os(CHILD).is_none() {
        let dir = scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "queued-dev-cancel",
        );
        let root = dir.join("projects/forge");
        let pkg = root.join("core/widget");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::create_dir_all(dir.join("build")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"core/widget\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(pkg.join("src/lib.rs"), TINY_LIB).unwrap();

        let status = Command::new(env::current_exe().unwrap())
            .current_dir(&dir)
            .env(CHILD, "run")
            .env("FORGE_SCRATCH_DIR", &dir)
            .env("CARGO_TARGET_DIR", dir.join("build"))
            .env("CARGO_BUILD_JOBS", "2")
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), DEV_TEST),
                "--nocapture",
                "--test-threads=1",
            ])
            .status()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(status.success(), "isolated dev cancel child test failed");
        return;
    }

    run_dev_cargo_cancel_phase();
}

fn find_queued_dev_job(app: &DesktopStudioApp) -> u64 {
    let matches: Vec<_> = app
        .bg_pool
        .snapshot()
        .into_iter()
        .filter(|j| j.label.starts_with("dev cargo check"))
        .collect();
    assert_eq!(matches.len(), 1, "expected one dev cargo job: {matches:?}");
    assert_eq!(matches[0].summary, "queued", "{:?}", matches[0]);
    matches[0].job_id
}

fn wait_for_dev_check(app: &mut DesktopStudioApp) -> String {
    let start = Instant::now();
    while app.dev_cargo_running() {
        app.step_and_render().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "retry dev cargo check hung"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    app.mode_status.clone()
}

fn run_dev_cargo_cancel_phase() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::DevSelfHost);
    assert_eq!(app.workspace.interactive.dev.crates, ["core/widget"]);

    // Case 1: cancel queued Dev Cargo job via pool.request_cancel.
    {
        let guard = BlockerGuard::fill_all_workers(&mut app);
        guard
            .app
            .execute_mode_ui_action(ModeUiAction::DevRunCheck)
            .unwrap();
        assert!(guard.app.dev_cargo_running());
        assert_eq!(guard.app.bg_pool.queued_count(), 1);
        assert!(
            guard
                .app
                .execute_mode_ui_action(ModeUiAction::DevRunCheck)
                .unwrap_err()
                .contains("already running")
        );
        let dev_id = find_queued_dev_job(guard.app);
        assert!(guard.app.bg_pool.request_cancel(dev_id));
        let info = guard
            .app
            .bg_pool
            .job_info(dev_id)
            .expect("cancelled record");
        assert!(info.completed && !info.succeeded);
        assert_eq!(info.summary, "cancelled");

        // Frame tick runs poll_dev_cargo().
        guard.app.step_and_render().unwrap();
        assert!(
            !guard.app.dev_cargo_running(),
            "cancelled queued dev cargo job must clear"
        );
        assert!(
            guard.app.bg_pool.job_info(dev_id).is_none(),
            "cancelled dev cargo job must be reaped"
        );
        assert!(
            guard.app.mode_status.contains("check") && guard.app.mode_status.contains("cancelled"),
            "{}",
            guard.app.mode_status
        );
        guard.release_and_reap();
    }

    // Subsequent Dev Cargo job starts and completes cleanly.
    app.execute_mode_ui_action(ModeUiAction::DevRunCheck)
        .unwrap();
    assert!(app.dev_cargo_running());
    assert_eq!(wait_for_dev_check(&mut app), "check exit 0");

    // Case 2: cancel queued Dev Cargo job via detached handle.
    {
        let guard = BlockerGuard::fill_all_workers(&mut app);
        guard
            .app
            .execute_mode_ui_action(ModeUiAction::DevRunCheck)
            .unwrap();
        assert!(guard.app.dev_cargo_running());
        let dev_id = find_queued_dev_job(guard.app);
        let handle = guard.app.bg_pool.take_job(dev_id).expect("take queued job");
        handle.request_cancel();
        assert!(guard.app.bg_pool.job_info(dev_id).is_none());

        guard.app.step_and_render().unwrap();
        assert!(
            !guard.app.dev_cargo_running(),
            "detached cancelled queued dev cargo job must clear"
        );
        assert!(
            guard.app.mode_status.contains("check") && guard.app.mode_status.contains("cancelled"),
            "{}",
            guard.app.mode_status
        );
        guard.release_and_reap();
    }

    app.execute_mode_ui_action(ModeUiAction::DevRunCheck)
        .unwrap();
    assert!(app.dev_cargo_running());
    assert_eq!(wait_for_dev_check(&mut app), "check exit 0");
}
