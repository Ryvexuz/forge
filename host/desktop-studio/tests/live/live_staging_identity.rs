//! Move real, non-link folders while a live job is queued or awaiting a frame.
//! Paths that now belong to another writer must survive both success and abort.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{JobsPanelAction, ModeUiAction},
    win32_host::HostEvent,
};
use editor_shell::hotkey::Chord;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{Sender, channel},
    thread,
    time::{Duration, Instant},
};

const FOREIGN: &[u8] = b"belonging to another writer";

struct Site(PathBuf);
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Run {
    app: App,
    site: Site,
    assets: usize,
    staging: PathBuf,
    job: u64,
}

impl Run {
    fn queued() -> (Self, Sender<()>) {
        let site = Site(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "live-staging",
        ));
        let mut app = App::new_cpu_preview();
        app.save_project_as(&site.0.join("site.bssession")).unwrap();
        let assets = app.workspace.context.doc.db.asset_count();
        let (release, wait) = channel();
        app.bg_pool.set_max_concurrent(1);
        app.bg_pool
            .spawn_job("hold worker", move |_| {
                let _ = wait.recv();
                Ok("released".into())
            })
            .unwrap();

        app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
        app.command_palette.type_text("geo_live_terrain");
        app.command_palette
            .handle_chord(&Chord::parse("Tab").unwrap());
        app.command_palette.type_text("ridge");
        app.handle_event(HostEvent::TextEnter).unwrap();
        let status = &app.mode_status;
        assert!(status.starts_with("Started live run "), "{status}");
        let job = status
            .rsplit_once('#')
            .unwrap()
            .1
            .trim_end_matches(')')
            .parse()
            .unwrap();
        assert_eq!(app.bg_pool.queued_count(), 1);
        let mut entries = fs::read_dir(site.0.join("site_artifacts/live/geo")).unwrap();
        let staging = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        assert!(staging.join("bridge").is_dir());
        assert!(staging.join("replaced").is_dir());
        (
            Self {
                app,
                site,
                assets,
                staging,
                job,
            },
            release,
        )
    }

    fn finish_worker(&self, release: Sender<()>, success: bool) {
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let info = self.app.bg_pool.job_info(self.job).unwrap();
            if info.completed {
                assert_eq!(info.succeeded, success, "{info:?}");
                return;
            }
            assert!(Instant::now() < deadline, "{info:?}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn ready() -> Self {
        let (run, release) = Self::queued();
        run.finish_worker(release, true);
        assert!(run.staging.join("bridge/ridge_metadata.json").is_file());
        run
    }

    fn cancel(&mut self) {
        self.app
            .execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Toggle))
            .unwrap();
        assert!(self.app.jobs_panel.select_job(self.job));
        self.app
            .execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Cancel))
            .unwrap();
        assert_eq!(self.app.mode_status, format!("cancelled job #{}", self.job));
        self.app.step_and_render().unwrap();
        assert!(
            self.app.mode_status.starts_with("Cancelled live run"),
            "{}",
            self.app.mode_status
        );
    }

    fn assert_unpublished(&self) {
        assert!(
            self.app.artifact_index().unwrap().is_empty(),
            "{}",
            self.app.mode_status
        );
        assert_eq!(self.app.workspace.context.doc.db.asset_count(), self.assets);
        assert!(!self.site.0.join("site_artifacts/live/geo/ridge").exists());
    }

    fn swap(&self, path: &Path) -> PathBuf {
        let original = self.site.0.join("moved");
        fs::rename(path, &original).unwrap();
        fs::create_dir(path).unwrap();
        original
    }

    fn swap_staging(&self) -> PathBuf {
        let original = self.swap(&self.staging);
        for name in ["bridge", "replaced"] {
            fs::create_dir(self.staging.join(name)).unwrap();
        }
        fs::write(self.staging.join("bridge/foreign"), FOREIGN).unwrap();
        original
    }
}

#[test]
fn a_queued_worker_does_not_enter_replacement_staging() {
    let (mut run, release) = Run::queued();
    let original = run.swap_staging();
    run.finish_worker(release, false);
    run.app.step_and_render().unwrap();
    assert_eq!(
        fs::read(run.staging.join("bridge/foreign")).unwrap(),
        FOREIGN
    );
    assert_eq!(fs::read_dir(run.staging.join("bridge")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(original.join("bridge")).unwrap().count(), 0);
    run.assert_unpublished();
}

#[test]
fn cancellation_leaves_replacement_staging_alone() {
    let mut run = Run::ready();
    let original = run.swap_staging();
    run.cancel();
    assert_eq!(
        fs::read(run.staging.join("bridge/foreign")).unwrap(),
        FOREIGN
    );
    assert!(run.staging.join("replaced").is_dir());
    assert!(original.join("bridge/ridge_metadata.json").is_file());
    run.assert_unpublished();
}

#[test]
fn refused_publication_preserves_a_replacement_bridge() {
    let mut run = Run::ready();
    let bridge = run.staging.join("bridge");
    let original = run.swap(&bridge);
    fs::write(bridge.join("foreign"), FOREIGN).unwrap();
    run.app.step_and_render().unwrap();
    assert_eq!(fs::read(bridge.join("foreign")).unwrap(), FOREIGN);
    assert!(original.join("ridge_metadata.json").is_file());
    run.assert_unpublished();
}

#[test]
fn a_replacement_backup_folder_cannot_be_adopted_or_erased() {
    let mut run = Run::ready();
    let replaced = run.staging.join("replaced");
    let original = run.swap(&replaced);
    fs::write(replaced.join("foreign"), FOREIGN).unwrap();
    run.app.step_and_render().unwrap();
    assert_eq!(fs::read(replaced.join("foreign")).unwrap(), FOREIGN);
    assert!(original.is_dir());
    run.assert_unpublished();
}

#[test]
fn refusing_a_replaced_artifact_also_preserves_it_after_drop() {
    let mut run = Run::ready();
    let staged = run.staging.join("bridge/ridge_metadata.json");
    let moved = run.site.0.join("saved.json");
    fs::rename(&staged, &moved).unwrap();
    fs::write(&staged, FOREIGN).unwrap();
    run.app.step_and_render().unwrap();
    assert_eq!(fs::read(staged).unwrap(), FOREIGN);
    assert!(moved.is_file());
    run.assert_unpublished();
}

#[test]
fn ordinary_cancellation_removes_staging_and_allows_a_clean_retry() {
    let mut run = Run::ready();
    run.cancel();
    run.assert_unpublished();
    assert!(!run.site.0.join("site_artifacts").exists());
    run.app.run_script_text("geo_live_terrain ridge").unwrap();
    assert_eq!(run.app.check_project_artifacts().unwrap().intact, 4);
    assert_eq!(
        fs::read_dir(run.site.0.join("site_artifacts/live/geo"))
            .unwrap()
            .count(),
        1
    );
}
