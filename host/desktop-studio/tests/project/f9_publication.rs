//! F9 must show what actually ran and what Studio adopted. Drive keys and
//! clicks as well as the public renderer between worker and owner completion.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, VisBufferSceneSource,
    background_actions::MeshFormat,
    background_jobs::{BackgroundComputePool, BackgroundJobPhase},
    jobs_panel::{JobPhase, JobStatus, JobsPanelState, JobsPanelTab},
    modes_ui::{
        ARTIFACTS_TAB_BTN, JOBS_CANCEL_BTN, JOBS_TAB_BTN, UiRect, jobs_panel_buttons,
        jobs_panel_row_rect, render_jobs_panel,
    },
    studio_shell::StudioId,
    viewport::{StudioFramebuffer, rgb},
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use editor_shell::hotkey::Chord;
use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
    time::{Duration, Instant},
};
use window_input::latency::FakeClock;

const OBJ: &str = "v 0 0 0\nv 2 0 0\nv 0 3 0\nv 0 0 4\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
const TIMEOUT: Duration = Duration::from_secs(120);

struct Site(PathBuf);
impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "f9-publication",
        ))
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_for(pool: &BackgroundComputePool, job: u64) {
    let end = Instant::now() + TIMEOUT;
    while !pool.job_info(job).unwrap().completed {
        assert!(Instant::now() < end, "job #{job} timed out");
        thread::sleep(Duration::from_millis(2));
    }
}

/// A worker at zero progress with a deliberately misleading summary.
fn gate(pool: &mut BackgroundComputePool) -> (u64, Sender<()>) {
    let (entered, running) = channel();
    let (release, wait) = channel();
    pool.set_max_concurrent(1);
    let job = pool
        .spawn_job("held", move |ctx| {
            ctx.set_progress(0.0, "queued");
            entered.send(()).unwrap();
            wait.recv_timeout(TIMEOUT).map_err(|e| e.to_string())?;
            Ok("done".into())
        })
        .unwrap();
    running.recv_timeout(TIMEOUT).unwrap();
    (job, release)
}

fn draw(panel: &JobsPanelState) -> StudioFramebuffer {
    let mut fb = StudioFramebuffer::new(1280, 720);
    render_jobs_panel(&mut fb, panel, StudioId::Dcc, None, "");
    fb
}

fn pixels(fb: &StudioFramebuffer, rect: UiRect) -> Vec<u32> {
    (rect.y..rect.y + rect.h)
        .flat_map(|y| {
            let start = y as usize * fb.width() + rect.x as usize;
            fb.pixels()[start..start + rect.w as usize].iter().copied()
        })
        .collect()
}

fn edge(fb: &StudioFramebuffer, rect: UiRect) -> u32 {
    fb.pixels()[rect.y as usize * fb.width() + (rect.x + rect.w / 2) as usize]
}

fn button(on: bool) -> UiRect {
    let label = if on {
        "BACKGROUND ON"
    } else {
        "BACKGROUND OFF"
    };
    jobs_panel_buttons(StudioId::Dcc)
        .find(|b| b.label == label)
        .unwrap()
        .rect
}

struct Host {
    app: App,
    clock: FakeClock,
}
impl Host {
    fn new() -> Self {
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Dcc);
        Self {
            app,
            clock: FakeClock::new(1_000),
        }
    }

    fn send(&mut self, event: HostEvent) {
        assert!(self.app.handle_window_event(event, &self.clock).0);
    }

    fn f9(&mut self) {
        let captured = self.app.jobs_panel.is_open();
        let event = translate_key_down(HostKey {
            vk: 0x78,
            captured,
            ..HostKey::default()
        })
        .unwrap();
        self.send(event);
        assert_ne!(self.app.jobs_panel.is_open(), captured);
    }

    fn click(&mut self, rect: UiRect) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift: false,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    // Compare the actual badge with the expected text in the public
    // renderer, independent of the worker's progress or free-form summary.
    fn check_phase(&self, job: u64, expected: JobPhase) {
        let current = &self.app.jobs_panel;
        assert_eq!(current.selected_job_id(), Some(job));
        assert_eq!(current.job_phase(job), Some(expected));
        let mut standalone = JobsPanelState::new();
        standalone.refresh_from_app(&self.app).unwrap();
        assert_eq!(standalone.job_phase(job), Some(expected));
        assert!(standalone.select_job(job));
        let direct = draw(&standalone);
        let index = current.jobs().iter().position(|j| j.job_id == job).unwrap();
        let row = jobs_panel_row_rect(index);
        let badge = UiRect::new(row.x + 330, row.y, 88, row.h);
        let actual = pixels(&direct, badge);
        assert_eq!(actual, pixels(&draw(current), badge));
        let mut reference = StudioFramebuffer::new(1280, 720);
        reference.fill_rect(badge.x, badge.y, badge.w, badge.h, edge(&direct, badge));
        let color = if expected == JobPhase::Failed {
            rgb(255, 135, 114)
        } else {
            edge(&direct, JOBS_TAB_BTN)
        };
        let text = if expected == JobPhase::Running {
            format!("Running {}%", current.job(job).unwrap().progress_percent())
        } else {
            expected.as_str().to_owned()
        };
        reference.draw_text(badge.x, badge.y + 6, 1, &text, color);
        assert!(actual == pixels(&reference, badge), "missing {text} badge");
    }

    fn check_setting(&mut self, expected: Option<bool>) -> Vec<u32> {
        self.app.step_and_render().unwrap();
        let mut panel = JobsPanelState::new();
        panel.refresh_from_app(&self.app).unwrap();
        let direct = draw(&panel);
        for fb in [&direct, self.app.framebuffer()] {
            let selected = edge(fb, JOBS_TAB_BTN);
            assert_ne!(selected, edge(fb, ARTIFACTS_TAB_BTN));
            for on in [true, false] {
                assert_eq!(
                    edge(fb, button(on)) == selected,
                    expected == Some(on),
                    "BACKGROUND {on} selection, expected {expected:?}"
                );
            }
        }
        let title = UiRect::new(600, 132, 350, 26);
        let visible = pixels(self.app.framebuffer(), title);
        assert!(
            visible == pixels(&direct, title),
            "standalone panel lost the setting"
        );
        visible
    }
}

#[test]
fn on_off_and_partial_settings_follow_the_actual_app_in_both_render_paths() {
    let mut host = Host::new();
    host.f9();
    host.check_setting(Some(false));
    host.click(button(true));
    host.check_setting(Some(true));

    host.app.set_background_mesh_imports(false);
    let actions_only = host.check_setting(None);
    host.app.set_background_ui_actions(false);
    host.check_setting(Some(false));
    host.app.set_background_mesh_imports(true);
    let imports_only = host.check_setting(None);
    assert!(
        imports_only != actions_only,
        "partial settings must be distinguishable"
    );
    host.click(button(false));
    host.check_setting(Some(false));
}

#[test]
fn a_hidden_or_terminal_job_cannot_be_cancelled_by_mouse_or_keyboard() {
    let mut host = Host::new();
    let (job, release) = gate(&mut host.app.bg_pool);
    let worker = host.app.bg_pool.observe(job).unwrap();
    host.f9();
    assert_eq!(host.app.jobs_panel.selected_job_id(), Some(job));
    host.click(ARTIFACTS_TAB_BTN);
    assert_eq!(host.app.jobs_panel.active_tab(), JobsPanelTab::Artifacts);
    let previous = host.app.mode_status.clone();
    host.send(HostEvent::TextChar('c'));
    assert!(!worker.cancellation_requested());
    host.click(JOBS_CANCEL_BTN);
    assert!(!worker.cancellation_requested());
    assert_eq!(host.app.mode_status, previous);

    host.click(JOBS_TAB_BTN);
    assert_eq!(host.app.jobs_panel.selected_job_id(), Some(job));
    release.send(()).unwrap();
    wait_for(&host.app.bg_pool, job);
    host.send(HostEvent::TextChar('r'));
    assert_eq!(
        host.app.jobs_panel.selected_job().unwrap().status,
        JobStatus::Completed
    );
    let previous = host.app.mode_status.clone();
    host.send(HostEvent::TextChar('c'));
    host.click(JOBS_CANCEL_BTN);
    assert_eq!(host.app.mode_status, previous);
}

#[test]
fn a_workers_summary_cannot_invent_cancellation() {
    let mut pool = BackgroundComputePool::new();
    let ok = pool.spawn_job("ok", |_| Ok("cancelled".into())).unwrap();
    let failed = pool
        .spawn_job("failed", |_| Err("job cancelled".into()))
        .unwrap();
    wait_for(&pool, ok);
    wait_for(&pool, failed);
    let mut panel = JobsPanelState::new();
    panel.refresh_jobs(&pool);
    assert_eq!(panel.job(ok).unwrap().status, JobStatus::Completed);
    assert_eq!(
        panel.job(failed).unwrap().status,
        JobStatus::Failed("error: job cancelled".into())
    );
}

#[test]
fn a_queued_row_and_zero_progress_worker_have_distinct_visible_states() {
    let mut pool = BackgroundComputePool::new();
    let (running, release) = gate(&mut pool);
    let queued = pool.spawn_job("next", |_| Ok("done".into())).unwrap();
    assert_eq!(
        pool.observe(running).unwrap().phase(),
        BackgroundJobPhase::Running
    );
    assert_eq!(
        pool.observe(queued).unwrap().phase(),
        BackgroundJobPhase::Queued
    );
    let mut panel = JobsPanelState::new();
    panel.refresh_jobs(&pool);
    let fb = draw(&panel);
    let state = |index| {
        let rect = jobs_panel_row_rect(index);
        pixels(&fb, UiRect::new(rect.x + 330, rect.y, 88, rect.h))
    };
    assert!(state(0) != state(1), "both say 0% despite distinct phases");
    release.send(()).unwrap();
    wait_for(&pool, queued);
}

#[test]
fn a_successful_package_worker_can_still_fail_in_the_window() {
    let site = Site::new();
    let target = site.0.join("game");
    let mut host = Host::new();
    let before = host.app.workspace.context.doc.db.asset_count();
    let job = host.app.start_game_package(&target, None).unwrap();
    wait_for(&host.app.bg_pool, job);
    assert!(host.app.bg_pool.job_info(job).unwrap().succeeded);
    host.f9();
    let row = host.app.jobs_panel.job(job).unwrap();
    assert!(row.is_cancellable());
    assert_eq!(row.stage, "Awaiting publication");
    host.check_phase(job, JobPhase::Ready);
    fs::create_dir_all(target.join("assets/hero_character.glb")).unwrap();
    let other = target.join("assets/hero_character.glb/notes");
    fs::write(&other, b"independent").unwrap();
    host.app.step_and_render().unwrap();
    let failed = host.app.jobs_panel.job(job).unwrap();
    assert!(
        matches!(&failed.status, JobStatus::Failed(reason) if reason.contains("hero_character.glb")),
        "{failed:?}"
    );
    assert!(!failed.is_cancellable());
    host.check_phase(job, JobPhase::Failed);
    assert_eq!(host.app.workspace.context.doc.db.asset_count(), before);
    assert_eq!(fs::read(other).unwrap(), b"independent");
    assert!(!target.join("export_manifest.json").exists());
    host.send(HostEvent::TextChar('r'));
    assert!(matches!(
        host.app.jobs_panel.job(job).unwrap().status,
        JobStatus::Failed(_)
    ));
    host.check_phase(job, JobPhase::Failed);
}

#[test]
fn f9_cancels_the_selected_queued_import_and_reports_a_worker_that_finishes_anyway() {
    let site = Site::new();
    let file = site.0.join("queued.obj");
    fs::write(&file, OBJ).unwrap();
    let mut host = Host::new();
    let scene = host.app.vis_scene_source;
    let (running, release) = gate(&mut host.app.bg_pool);
    let queued = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    host.f9();
    host.check_phase(running, JobPhase::Running);
    host.click(jobs_panel_row_rect(1));
    host.check_phase(queued, JobPhase::Queued);
    host.click(JOBS_CANCEL_BTN);
    host.check_phase(queued, JobPhase::Cancelled);
    assert!(
        !host
            .app
            .bg_pool
            .observe(running)
            .unwrap()
            .cancellation_requested()
    );
    host.send(HostEvent::TextCursorMove(-1));
    host.check_phase(running, JobPhase::Running);
    host.send(HostEvent::TextChar('c'));
    host.check_phase(running, JobPhase::Cancelling);
    assert_eq!(
        host.app.mode_status,
        format!("cancel requested for job #{running}")
    );
    assert_eq!(host.app.jobs_panel.jobs_summary().cancellable, 0);
    release.send(()).unwrap();
    wait_for(&host.app.bg_pool, running);
    host.app.step_and_render().unwrap();
    host.check_phase(running, JobPhase::Completed);
    assert!(host.app.bg_pool.job_info(running).unwrap().succeeded);
    assert_eq!(
        host.app.jobs_panel.job_phase(queued),
        Some(JobPhase::Cancelled)
    );
    assert_eq!(host.app.mesh_import_job(), None);
    assert_eq!(host.app.vis_scene_source, scene);
}

#[test]
fn a_ready_import_survives_history_pruning_until_the_owner_consumes_cancellation() {
    let site = Site::new();
    let file = site.0.join("ready.obj");
    fs::write(&file, OBJ).unwrap();
    let mut host = Host::new();
    let scene = host.app.vis_scene_source;
    let job = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    wait_for(&host.app.bg_pool, job);
    assert!(host.app.bg_pool.job_info(job).unwrap().succeeded);
    host.f9();
    host.check_phase(job, JobPhase::Ready);
    assert_eq!(host.app.bg_pool.prune_finished(), 1);
    host.send(HostEvent::TextChar('r'));
    host.check_phase(job, JobPhase::Ready);
    host.send(HostEvent::TextChar('c'));
    host.check_phase(job, JobPhase::Cancelled);
    host.app.step_and_render().unwrap();
    assert_eq!(host.app.mesh_import_job(), None);
    assert_eq!(host.app.vis_scene_source, scene);
    assert_eq!(host.app.jobs_panel.selected_job_id(), None);
    assert!(host.app.jobs_panel.job(job).is_none());
    assert_eq!(host.app.jobs_panel.job_phase(job), None);
}

#[test]
fn detached_panel_cancels_a_ready_import_even_after_worker_pruning() {
    let site = Site::new();
    let file = site.0.join("ready.obj");
    fs::write(&file, OBJ).unwrap();
    let mut host = Host::new();
    let scene = host.app.vis_scene_source;
    let job = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    wait_for(&host.app.bg_pool, job);
    let mut panel = JobsPanelState::new();
    panel.refresh_from_app(&host.app).unwrap();
    assert!(panel.select_job(job));
    assert_eq!(panel.job_phase(job), Some(JobPhase::Ready));
    assert_eq!(host.app.bg_pool.prune_finished(), 1);
    assert!(panel.cancel_selected());
    assert!(!panel.cancel_job(job));
    host.app.step_and_render().unwrap();
    assert_eq!(host.app.vis_scene_source, scene);
    assert_eq!(host.app.mesh_import_job(), None);
    panel.refresh_from_app(&host.app).unwrap();
    assert_eq!(panel.job_phase(job), None);
}

#[test]
fn detached_panel_cannot_cancel_an_import_the_owner_already_installed() {
    let site = Site::new();
    let file = site.0.join("installed.obj");
    fs::write(&file, OBJ).unwrap();
    let mut host = Host::new();
    let job = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    wait_for(&host.app.bg_pool, job);
    let mut panel = JobsPanelState::new();
    panel.refresh_from_app(&host.app).unwrap();
    assert!(panel.select_job(job));
    assert_eq!(panel.job_phase(job), Some(JobPhase::Ready));
    let receipt = panel.clone().unregister_cancel_token(job).unwrap();
    let active = edge(&draw(&panel), JOBS_CANCEL_BTN);
    host.app.step_and_render().unwrap();
    assert_eq!(
        host.app.jobs_panel.job_phase(job),
        Some(JobPhase::Published)
    );
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    // No app refresh and no pool reference. A stale selected row must not
    // acknowledge a cancellation or signal the old token after publication.
    assert!(!panel.cancel_selected());
    assert!(!receipt.is_cancelled());
    assert_eq!(panel.jobs_summary().cancellable, 0);
    assert_ne!(edge(&draw(&panel), JOBS_CANCEL_BTN), active);
    panel.refresh_from_app(&host.app).unwrap();
    assert_eq!(panel.job_phase(job), Some(JobPhase::Published));
    assert!(!panel.job(job).unwrap().cancel_requested);
}

#[test]
fn source_changed_after_success_is_discarded_and_the_next_import_can_publish() {
    let site = Site::new();
    let file = site.0.join("changed.obj");
    fs::write(&file, OBJ).unwrap();
    let mut host = Host::new();
    let scene = host.app.vis_scene_source;
    let first = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    wait_for(&host.app.bg_pool, first);
    host.f9();
    host.check_phase(first, JobPhase::Ready);
    fs::write(&file, format!("{OBJ}# changed by another editor\n")).unwrap();
    host.app.step_and_render().unwrap();
    host.check_phase(first, JobPhase::Discarded);
    assert!(matches!(
        &host.app.jobs_panel.job(first).unwrap().status,
        JobStatus::Failed(reason) if reason.contains("import source changed")
    ));
    assert_eq!(host.app.vis_scene_source, scene);

    let next = host.app.start_mesh_import(MeshFormat::Obj, &file).unwrap();
    wait_for(&host.app.bg_pool, next);
    host.send(HostEvent::TextChar('r'));
    host.check_phase(first, JobPhase::Discarded);
    host.send(HostEvent::TextCursorMove(1));
    host.check_phase(next, JobPhase::Ready);
    host.app.step_and_render().unwrap();
    host.check_phase(next, JobPhase::Published);
    assert_eq!(
        host.app.jobs_panel.job(next).unwrap().status,
        JobStatus::Completed
    );
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    assert_eq!(host.app.bg_pool.prune_finished_to(1), 1);
    host.send(HostEvent::TextChar('r'));
    assert_eq!(host.app.jobs_panel.job_phase(first), None);
    host.check_phase(next, JobPhase::Published);
}

#[test]
fn same_path_reload_preserves_the_new_status_and_prunes_the_discarded_live_result() {
    let site = Site::new();
    let project = site.0.join("same.bssession");
    let mut host = Host::new();
    host.app.save_project_as(&project).unwrap();
    host.f9();
    host.click(button(true));
    host.f9();
    host.send(HostEvent::ToggleCommandPalette);
    host.app.command_palette.type_text("geo_live_terrain");
    host.app
        .command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(
        host.app.command_palette.argument_entry(),
        Some(("geo_live_terrain", ""))
    );
    host.app.command_palette.type_text("ridge");
    host.send(HostEvent::TextEnter);
    assert!(
        host.app.mode_status.starts_with("Started live run "),
        "{}",
        host.app.mode_status
    );
    let job = host
        .app
        .mode_status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap();
    wait_for(&host.app.bg_pool, job);
    host.f9();
    host.check_phase(job, JobPhase::Ready);
    host.f9();
    host.send(HostEvent::QuickLoadSession);
    assert!(
        !host.app.mode_status.contains("failed"),
        "{}",
        host.app.mode_status
    );
    assert_eq!(host.app.project_path(), Some(project));
    let loaded = host.app.mode_status.clone();
    host.app.step_and_render().unwrap();
    assert_eq!(host.app.mode_status, loaded);
    assert!(host.app.artifact_index().unwrap().is_empty());
    host.f9();
    host.check_phase(job, JobPhase::Discarded);
    assert!(matches!(
        &host.app.jobs_panel.selected_job().unwrap().status,
        JobStatus::Failed(reason) if reason.contains("discarded")
    ));
    host.send(HostEvent::TextChar('r'));
    host.check_phase(job, JobPhase::Discarded);
    assert_eq!(host.app.bg_pool.prune_finished(), 1);
    host.send(HostEvent::TextChar('r'));
    assert_eq!(host.app.jobs_panel.job_phase(job), None);
    assert_eq!(host.app.jobs_panel.selected_job_id(), None);
    host.f9();
    host.app.new_project().unwrap();
    host.f9();
    assert!(host.app.jobs_panel.jobs().is_empty());
    host.check_setting(Some(true));
}
