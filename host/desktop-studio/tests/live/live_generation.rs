//! Public palette and job-panel probes between worker success and frame adoption.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    jobs_panel::JobStatus,
    modes_ui::{JobsPanelAction, ModeUiAction},
    win32_host::HostEvent,
};
use editor_shell::hotkey::Chord;
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

struct Site(PathBuf);
impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "live-generation",
        ))
    }
    fn app(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.save_project_as(&self.0.join("site.bssession")).unwrap();
        app
    }
    fn assert_unpublished(&self, app: &App) {
        assert!(app.artifact_index().unwrap().is_empty());
        assert!(
            !self.0.join("site_artifacts").exists(),
            "{}",
            app.mode_status
        );
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn launch(app: &mut App, verb: &str, args: &str) -> u64 {
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    assert!(app.command_palette.is_open());
    app.command_palette.type_text(verb);
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(app.command_palette.argument_entry(), Some((verb, "")));
    app.command_palette.type_text(args);
    app.handle_event(HostEvent::TextEnter).unwrap();
    let status = &app.mode_status;
    assert!(status.starts_with("Started live run "), "{status}");
    status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap()
}

fn ready(app: &App, job: u64) {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let info = app.bg_pool.job_info(job).unwrap();
        if info.completed {
            assert!(info.succeeded, "{info:?}");
            break;
        }
        assert!(Instant::now() < deadline, "{info:?}");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn successful_compute_can_still_be_cancelled_from_f9_before_publication() {
    let site = Site::new();
    let mut app = site.app();
    let count = app.workspace.context.doc.db.asset_count();
    let job = launch(&mut app, "geo_live_terrain", "ridge");
    ready(&app, job);
    app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Toggle))
        .unwrap();
    assert!(app.jobs_panel.select_job(job));
    assert!(app.jobs_panel.job(job).unwrap().is_cancellable());
    app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Cancel))
        .unwrap();
    assert_eq!(app.mode_status, format!("cancelled job #{job}"));
    assert!(!app.jobs_panel.cancel_job_in_pool(job, &app.bg_pool));
    app.step_and_render().unwrap();
    assert_eq!(
        app.jobs_panel.job(job).unwrap().status,
        JobStatus::Cancelled
    );
    assert!(
        app.mode_status.starts_with("Cancelled live run"),
        "{}",
        app.mode_status
    );
    assert_eq!(app.workspace.context.doc.db.asset_count(), count);
    site.assert_unpublished(&app);
}

#[test]
fn same_path_f7_and_script_round_trip_retire_ready_results_without_changing_new_status() {
    for quick in [true, false] {
        let site = Site::new();
        let mut app = site.app();
        let a = app.project_path().unwrap();
        let b = site.0.join("other.bssession");
        App::new_cpu_preview().save_project_as(&b).unwrap();
        let job = launch(&mut app, "geo_live_terrain", "ridge");
        ready(&app, job);
        if quick {
            app.handle_event(HostEvent::QuickLoadSession).unwrap();
            assert!(!app.mode_status.contains("failed"), "{}", app.mode_status);
        } else {
            app.run_script_text(&format!(
                "load_session \"{}\"\nload_session \"{}\"",
                b.display(),
                a.display()
            ))
            .unwrap();
        }
        assert_eq!(app.project_path().as_ref(), Some(&a));
        let status = app.mode_status.clone();
        let count = app.workspace.context.doc.db.asset_count();
        app.step_and_render().unwrap();
        assert_eq!(app.mode_status, status);
        assert_eq!(app.workspace.context.doc.db.asset_count(), count);
        site.assert_unpublished(&app);
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        assert!(
            matches!(&app.jobs_panel.job(job).unwrap().status, JobStatus::Failed(reason) if reason.contains("discarded"))
        );
    }
}

#[test]
fn late_live_publication_keeps_a_newer_save_warning_and_the_artifact_notice() {
    let site = Site::new();
    let mut app = site.app();
    let model = site.0.join("original.model");
    app.run_script_text(&format!(
        "model_new\nmodel_save \"{}\"\nmodel_set width 7",
        model.display()
    ))
    .unwrap();
    let original = fs::read(&model).unwrap();
    let job = launch(&mut app, "geo_live_terrain", "ridge");
    ready(&app, job);
    app.save_project().unwrap();
    let warning = app.mode_status.clone();
    assert!(warning.contains("unchanged until model_save"), "{warning}");

    app.step_and_render().unwrap();
    assert!(app.mode_status.starts_with(&warning), "{}", app.mode_status);
    assert!(
        app.mode_status
            .contains("Save the project to keep the new artifact records"),
        "{}",
        app.mode_status
    );
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    assert_eq!(
        app.jobs_panel.job(job).unwrap().status,
        JobStatus::Completed
    );
    assert_eq!(fs::read(model).unwrap(), original);
}

#[test]
fn late_live_discard_and_cancellation_leave_a_failed_save_visible() {
    for cancelled in [true, false] {
        let site = Site::new();
        let mut app = site.app();
        let job = launch(&mut app, "geo_live_terrain", "ridge");
        ready(&app, job);
        if cancelled {
            assert!(app.jobs_panel.cancel_job_in_pool(job, &app.bg_pool));
        } else {
            app.workspace.interactive.geo.seed ^= 31;
        }
        let path = app.project_path().unwrap();
        fs::write(&path, b"another editor's revision").unwrap();
        app.handle_event(HostEvent::QuickSaveSession).unwrap();
        let failure = app.mode_status.clone();
        assert!(failure.starts_with("Project save failed:"), "{failure}");

        app.step_and_render().unwrap();
        // The warning stays first. A lost result is reported after it; a
        // cancellation the person asked for is not.
        let expected = if cancelled {
            failure
        } else {
            format!(
                "{failure}. Live run geo/ridge failed: the live source changed, so its result was discarded"
            )
        };
        assert_eq!(app.mode_status, expected);
        assert_eq!(fs::read(path).unwrap(), b"another editor's revision");
        let status = &app.jobs_panel.job(job).unwrap().status;
        if cancelled {
            assert_eq!(status, &JobStatus::Cancelled);
        } else {
            assert!(matches!(status, JobStatus::Failed(reason) if reason.contains("discarded")));
        }
        site.assert_unpublished(&app);
    }
}

#[test]
fn late_live_publication_can_replace_a_plain_quicksave_confirmation() {
    let site = Site::new();
    let mut app = site.app();
    let job = launch(&mut app, "geo_live_terrain", "ridge");
    ready(&app, job);
    app.handle_event(HostEvent::QuickSaveSession).unwrap();
    assert_eq!(app.mode_status, "Saved project site.bssession (F6)");
    app.step_and_render().unwrap();
    assert!(
        app.mode_status
            .starts_with("Live terrain with synthetic origin · ridge ("),
        "{}",
        app.mode_status
    );
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
}

#[test]
fn editing_the_active_source_after_compute_discards_the_old_result() {
    let site = Site::new();
    let mut app = site.app();
    let job = launch(&mut app, "geo_live_terrain", "ridge");
    ready(&app, job);
    app.workspace.interactive.geo.seed ^= 31;
    let count = app.workspace.context.doc.db.asset_count();
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
    assert_eq!(app.workspace.context.doc.db.asset_count(), count);
    site.assert_unpublished(&app);
    app.run_script_text("geo_live_terrain ridge").unwrap();
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
}

#[test]
fn failed_replacement_and_unrelated_source_edits_do_not_invalidate_the_result() {
    let site = Site::new();
    let mut app = site.app();
    let job = launch(&mut app, "geo_live_terrain", "ridge");
    ready(&app, job);
    let b = site.0.join("other.bssession");
    fs::write(&b, b"damaged project").unwrap();
    assert!(app.load_session_from_path(&b).is_err());
    app.workspace.interactive.sim.load_kn = 53.5;
    app.step_and_render().unwrap();
    assert_eq!(app.workspace.interactive.sim.load_kn, 53.5);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    assert_eq!(
        app.jobs_panel.job(job).unwrap().status,
        JobStatus::Completed
    );
}

#[test]
fn media_delivery_uses_the_edit_and_grade_but_ignores_view_navigation() {
    use desktop_studio::media_workspace::MediaWorkspaceConfig;
    use timeline::view::TimelineView;

    let site = Site::new();
    let mut app = site.app();
    app.select_studio(desktop_studio::studio_shell::StudioId::Media);
    app.open_media_workspace_with(MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 4 << 20,
    })
    .unwrap();
    let job = launch(&mut app, "media_live_delivery", "edit");
    ready(&app, job);
    let media = &mut app.workspace.interactive.media;
    media
        .clips
        .iter_mut()
        .find(|clip| clip.track != 0)
        .unwrap()
        .gain_db -= 1.0;
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
    site.assert_unpublished(&app);

    let job = launch(&mut app, "media_live_delivery", "edit");
    ready(&app, job);
    let ws = app.media_workspace_mut().unwrap();
    let mut grade = ws.grade();
    grade.exposure_stops += 0.5;
    ws.set_grade(grade).unwrap();
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
    site.assert_unpublished(&app);

    let job = launch(&mut app, "media_live_delivery", "edit");
    ready(&app, job);
    let media = &mut app.workspace.interactive.media;
    assert!(media.clips.len() >= 2);
    media.selected_clip_idx = (media.selected_clip_idx + 1) % media.clips.len();
    media.scrub_to(0.25);
    let view = &app.timeline_view;
    app.timeline_view = TimelineView::new(
        view.timeline.clone(),
        view.zoom() + 1,
        view.scroll(),
        view.size(),
    )
    .unwrap();
    app.step_and_render().unwrap();
    assert_eq!(
        app.check_project_artifacts().unwrap().intact,
        4,
        "{}",
        app.mode_status
    );
}

#[test]
fn a_queued_dem_read_rejects_a_replaced_source_before_the_bridge_runs() {
    let site = Site::new();
    let mut app = site.app();
    let path = site.0.join("ridge site.tif");
    let raster = gis_core::facade::GeoRaster::from_dem_grid(
        &gis_core::DemGrid {
            ncols: 7,
            nrows: 5,
            xllcorner: 595_600.0,
            yllcorner: 5_181_050.0,
            cellsize: 30.0,
            nodata: -9999.0,
            data: (0..35).map(|i| 100.0 + f64::from(i)).collect(),
        },
        "EPSG:32610",
    )
    .unwrap();
    raster.write_geotiff(&path).unwrap();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    app.bg_pool.set_max_concurrent(1);
    let gate = app
        .bg_pool
        .spawn_job("hold DEM read", move |_| {
            let _ = wait.recv();
            Ok("released".into())
        })
        .unwrap();
    let args = format!("ridge \"{}\"", path.display());
    let job = launch(&mut app, "geo_live_terrain", &args);
    assert_eq!(app.bg_pool.queued_count(), 1);
    let previous = site.0.join("old.tif");
    fs::rename(&path, &previous).unwrap();
    fs::write(&path, b"not the selected DEM").unwrap();
    drop(release);
    assert!(app.bg_pool.take_job(gate).unwrap().wait().succeeded);
    let worker = app.bg_pool.take_job(job).unwrap().wait();
    assert!(!worker.succeeded, "{worker:?}");
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    site.assert_unpublished(&app);
    fs::remove_file(&path).unwrap();
    fs::rename(previous, &path).unwrap();
    app.run_geo_live_terrain("ridge", Some(&path)).unwrap();
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
}

#[test]
fn msh_publication_rechecks_the_quoted_mesh_input_after_compute() {
    let site = Site::new();
    let mut app = site.app();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../domains/sim/fem/tests/fixtures/l_bracket.msh");
    let path = site.0.join("a bracket's mesh.msh");
    fs::copy(&fixture, &path).unwrap();
    let alias = site.0.join(".").join(path.file_name().unwrap());
    let args = format!(
        "part \"{}\" steel unit=m fix=x_min x_max=0:-250:0",
        alias.display()
    );
    let job = launch(&mut app, "sim_live_msh", &args);
    ready(&app, job);
    fs::write(&path, b"new mesh revision").unwrap();
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
    site.assert_unpublished(&app);
    // The script handler resolves relative paths from the working directory.
    let relative = std::path::Path::new("../../domains/sim/fem/tests/fixtures/l_bracket.msh");
    assert_eq!(relative.canonical().unwrap(), fixture.canonical().unwrap());
    app.run_script_text("sim_live_msh part ../../domains/sim/fem/tests/fixtures/l_bracket.msh steel unit=m fix=x_min x_max=0:-250:0").unwrap();
    assert_eq!(app.check_project_artifacts().unwrap().intact, 2);
}

#[test]
fn pending_publication_survives_pool_pruning_and_detachment_until_the_owner_finishes() {
    for (case, detach, prune_after_selection) in [
        ("pruned", false, false),
        ("selected", false, true),
        ("detached", true, false),
    ] {
        let site = Site::new();
        let mut app = site.app();
        let count = app.workspace.context.doc.db.asset_count();
        let job = launch(&mut app, "geo_live_terrain", "ridge");
        if detach {
            assert!(app.bg_pool.take_job(job).unwrap().wait().succeeded);
        } else {
            ready(&app, job);
            if !prune_after_selection {
                assert_eq!(app.bg_pool.prune_finished(), 1);
            }
        }
        app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Toggle))
            .unwrap();
        assert!(
            app.jobs_panel.select_job(job),
            "{case} pending publication missing"
        );
        if prune_after_selection {
            assert_eq!(app.bg_pool.prune_finished(), 1);
        }
        assert!(app.bg_pool.job_info(job).is_none());
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        let row = app
            .jobs_panel
            .selected_job()
            .expect("pending row stays selected");
        assert_eq!(row.job_id, job);
        assert!(row.is_cancellable(), "{case}: {row:?}");
        app.execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Cancel))
            .unwrap();
        assert_eq!(app.mode_status, format!("cancelled job #{job}"));
        assert!(!app.jobs_panel.cancel_job_in_pool(job, &app.bg_pool));
        app.step_and_render().unwrap();
        assert!(
            app.mode_status.starts_with("Cancelled live run"),
            "{case}: {}",
            app.mode_status
        );
        assert_eq!(app.workspace.context.doc.db.asset_count(), count);
        site.assert_unpublished(&app);
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        assert!(
            app.jobs_panel.job(job).is_none(),
            "pending row leaked past retention"
        );
    }
}

#[test]
fn only_a_successful_session_install_retires_queued_live_work() {
    let site = Site::new();
    let mut app = site.app();
    let current = app.project_path().unwrap();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    app.bg_pool.set_max_concurrent(1);
    let gate = app
        .bg_pool
        .spawn_job("hold worker", move |_| {
            let _ = wait.recv();
            Ok("released".into())
        })
        .unwrap();
    let job = launch(&mut app, "geo_live_terrain", "retired");
    assert_eq!(app.bg_pool.queued_count(), 1);
    assert!(
        app.load_session_from_path(&site.0.join("not-there.bssession"))
            .is_err()
    );
    assert_eq!(app.bg_pool.queued_count(), 1);
    assert!(!app.bg_pool.job_info(job).unwrap().completed);
    app.load_session_from_path(&current).unwrap();
    let notice = app.mode_status.clone();
    assert_eq!(
        app.bg_pool.queued_count(),
        0,
        "retired work must not start on release"
    );
    let worker = app.bg_pool.job_info(job).unwrap();
    assert!(worker.completed && !worker.succeeded, "{worker:?}");
    drop(release);
    assert!(app.bg_pool.take_job(gate).unwrap().wait().succeeded);
    app.step_and_render().unwrap();
    assert_eq!(
        app.jobs_panel.job(job).unwrap().status,
        JobStatus::Cancelled
    );
    assert_eq!(app.mode_status, notice);
    site.assert_unpublished(&app);
}
