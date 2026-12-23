//! W17-B: MP4 export, game packaging and FEM run on a worker from a copy of
//! their input. A later frame publishes the same result as the synchronous
//! action. A cancelled or failed job leaves files and results alone.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use asset_db::{AssetKind, AssetRecord};
use desktop_studio::background_actions::BackgroundAction;
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::studio_shell::{StudioId, StudioTheme};
use desktop_studio::{DesktopStudioApp, verify_portable_game_package};

const TIMEOUT: Duration = Duration::from_secs(240);
const REEL: &str = "media://deliverables/reel_master.mp4";
const BEAM: &str = "sim://fem/beam_solution.json";

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w17b_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    /// A stand-in for the game executable, which the package only copies.
    fn game(&self) -> PathBuf {
        let path = self.0.join("game-exe");
        fs::write(&path, b"game executable").expect("write game");
        path
    }

    /// The names in the folder. Staging folders would show up here.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .expect("read scratch dir")
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Keeps the pool's only worker busy, so later jobs stay queued.
struct Gate(Sender<()>);

impl Gate {
    fn close(app: &mut DesktopStudioApp) -> Self {
        let (release, wait) = channel();
        app.bg_pool.set_max_concurrent(1);
        app.bg_pool
            .spawn_job("gate", move |_| {
                let _ = wait.recv();
                Ok("open".into())
            })
            .expect("spawn gate");
        Self(release)
    }

    fn open(self) {
        self.0.send(()).expect("gate is waiting");
    }
}

fn wait_for_worker(app: &DesktopStudioApp, job: u64) {
    let deadline = Instant::now() + TIMEOUT;
    while !app.bg_pool.job_info(job).expect("job").completed {
        assert!(Instant::now() < deadline, "job {job} did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits for the worker, then draws the frame that takes the result.
fn finish(app: &mut DesktopStudioApp, job: u64) {
    wait_for_worker(app, job);
    app.step_and_render().expect("render");
}

fn studio(id: StudioId) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(id);
    app
}

/// Every asset with its ID, version, content and metadata.
fn assets(app: &DesktopStudioApp) -> BTreeMap<String, AssetRecord> {
    let db = &app.workspace.context.doc.db;
    db.records().map(|r| (r.uri.clone(), r.clone())).collect()
}

/// Every file below `dir` with its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).expect("read folder") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(dir).unwrap().to_owned();
                found.insert(name, fs::read(&path).expect("read file"));
            }
        }
    }
    found
}

/// The Media view with a theme, a playhead and a muted track of its own.
fn media_app() -> DesktopStudioApp {
    let mut app = studio(StudioId::Media);
    app.set_theme(StudioTheme::DaylightCad);
    app.workspace.interactive.audio.track_muted[0] = true;
    app.workspace.interactive.media.scrub_to(2.0);
    app.sync_timeline_playhead_from_media();
    app
}

#[test]
fn mp4_matches_the_synchronous_export_and_ignores_later_edits() {
    let dir = Scratch::new("mp4");
    let expected = dir.0.join("sync.mp4");
    let mut sync = media_app();
    sync.export_media_mp4(&expected, 2).expect("sync export");

    let path = dir.0.join("reel.mp4");
    let mut app = media_app();
    let gate = Gate::close(&mut app);
    let job = app.start_mp4_export(&path, 2).expect("start");
    assert_eq!(
        app.background_action_job(BackgroundAction::ExportMp4),
        Some(job)
    );
    let error = app.start_mp4_export(&path, 2).unwrap_err();
    assert!(error.contains("already running"), "{error}");

    // The worker has not started, so it would see these if they could reach it.
    app.set_theme(StudioTheme::HighContrast);
    app.workspace.interactive.audio.bpm = 240.0;
    app.workspace.interactive.media.scrub_to(9.0);
    app.sync_timeline_playhead_from_media();
    app.orbit_yaw += 1.0;
    gate.open();
    wait_for_worker(&app, job);
    assert!(!path.exists(), "only a frame publishes the movie");
    assert!(!assets(&app).contains_key(REEL));

    finish(&mut app, job);
    let movie = fs::read(&path).expect("published movie");
    assert!(movie == fs::read(&expected).unwrap());
    assert_eq!(app.mode_status, format!("MP4 exported ({}B)", movie.len()));
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, movie.len());
    assert_eq!(assets(&app)[REEL].metadata, assets(&sync)[REEL].metadata);
    assert!(assets(&app)[REEL].payload == assets(&sync)[REEL].payload);
    assert_eq!(app.workspace.interactive.media.playhead_sec, 9.0);
    assert_eq!(dir.names(), ["reel.mp4", "sync.mp4"]);
}

#[test]
fn a_cancelled_mp4_export_keeps_the_old_movie() {
    let dir = Scratch::new("mp4-cancel");
    let path = dir.0.join("reel.mp4");
    fs::write(&path, b"old movie").unwrap();
    let mut app = media_app();
    assert!(!app.cancel_background_action(BackgroundAction::ExportMp4));

    // Queued, then finished but not published yet.
    let gate = Gate::close(&mut app);
    app.start_mp4_export(&path, 1).expect("start");
    assert!(app.cancel_background_action(BackgroundAction::ExportMp4));
    app.step_and_render().expect("render");
    assert_eq!(app.mode_status, "Cancelled MP4 export");
    gate.open();

    let job = app.start_mp4_export(&path, 1).expect("start again");
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    wait_for_worker(&app, job);
    assert!(app.jobs_panel.cancel_job(job));
    finish(&mut app, job);
    assert_eq!(app.mode_status, "Cancelled MP4 export");

    assert_eq!(fs::read(&path).unwrap(), b"old movie");
    assert!(!assets(&app).contains_key(REEL));
    assert_eq!(dir.names(), ["reel.mp4"]);
    assert_eq!(app.background_action_job(BackgroundAction::ExportMp4), None);
}

#[test]
fn mp4_targets_are_checked_before_and_after_the_export() {
    let dir = Scratch::new("mp4-target");
    let path = dir.0.join("reel.mp4");
    let mut app = media_app();
    assert!(app.start_mp4_export(&path, 0).is_err());
    assert!(app.start_mp4_export(&dir.0, 1).is_err());
    let nested = dir.0.join("missing/reel.mp4");
    assert!(
        app.start_mp4_export_with_options(&nested, 1, false, true)
            .is_err()
    );
    assert_eq!(app.bg_pool.total_count(), 0);

    // The file appears while the export runs, without permission to replace it.
    let job = app
        .start_mp4_export_with_options(&path, 1, false, false)
        .expect("start");
    fs::write(&path, b"someone else's").unwrap();
    finish(&mut app, job);
    let status = &app.mode_status;
    assert!(
        status.starts_with("MP4 export failed: ") && status.contains("refusing to overwrite"),
        "{status}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"someone else's");
    assert!(!assets(&app).contains_key(REEL));
    assert_eq!(dir.names(), ["reel.mp4"]);
}

/// A project with its own picture, audio and level.
fn game_app() -> DesktopStudioApp {
    let mut app = studio(StudioId::Dcc);
    app.workspace.interactive.audio.bpm = 90.0;
    app.workspace.interactive.paint.paint_dab(0.4, 0.6);
    let db = &mut app.workspace.context.doc.db;
    app.workspace
        .interactive
        .paint
        .commit_to_asset_db(db)
        .expect("commit paint");
    app.cycle_biome();
    app
}

#[test]
fn package_matches_the_synchronous_one_and_ignores_later_edits() {
    let dir = Scratch::new("package");
    let game = dir.game();
    let expected = dir.0.join("sync");
    let mut sync = game_app();
    let summary = sync
        .export_portable_game_package(&expected, Some(&game))
        .expect("sync package");

    let out = dir.0.join("async");
    let mut app = game_app();
    let gate = Gate::close(&mut app);
    let job = app.start_game_package(&out, Some(&game)).expect("start");
    app.cycle_biome();
    app.workspace.interactive.audio.bpm = 200.0;
    app.workspace.interactive.paint.paint_dab(0.9, 0.1);
    gate.open();
    wait_for_worker(&app, job);
    assert!(!out.exists(), "only a frame publishes the package");

    finish(&mut app, job);
    assert_eq!(app.mode_status, summary);
    assert!(files(&out) == files(&expected));
    assert!(verify_portable_game_package(&out).is_ok());
    assert_eq!(assets(&app), assets(&sync));
    assert_eq!(
        app.workspace.interactive.audio.last_wav_bytes,
        sync.workspace.interactive.audio.last_wav_bytes
    );
    assert_eq!(app.workspace.interactive.audio.bpm, 200.0);
    assert_eq!(dir.names(), ["async", "game-exe", "sync"]);
}

#[test]
fn a_package_replaces_the_old_one_only_when_it_is_complete() {
    let dir = Scratch::new("package-replace");
    let game = dir.game();
    let out = dir.0.join("pkg");
    let mut app = game_app();
    app.export_portable_game_package(&out, Some(&game))
        .expect("first package");
    fs::write(out.join("notes.txt"), "mine").unwrap();
    let old = files(&out);
    app.cycle_biome();

    let job = app.start_game_package(&out, Some(&game)).expect("start");
    wait_for_worker(&app, job);
    assert!(app.cancel_background_action(BackgroundAction::PackageGame));
    finish(&mut app, job);
    assert_eq!(app.mode_status, "Cancelled Game package");
    assert!(files(&out) == old);

    let missing = dir.0.join("no-such-game");
    let job = app.start_game_package(&out, Some(&missing)).expect("start");
    finish(&mut app, job);
    let status = &app.mode_status;
    assert!(
        status.starts_with("Game package failed: ") && status.contains("no-such-game"),
        "{status}"
    );
    assert!(files(&out) == old);

    let job = app.start_game_package(&out, Some(&game)).expect("start");
    finish(&mut app, job);
    let new = files(&out);
    assert!(new != old, "the biome changed");
    assert_eq!(new[Path::new("notes.txt")], b"mine");
    assert!(verify_portable_game_package(&out).is_ok());

    // A folder from the path prompt must be new or empty.
    assert!(
        app.start_game_package_to_folder(&out, false, Some(&game))
            .is_err()
    );
    let fresh = dir.0.join("fresh");
    let job = app
        .start_game_package_to_folder(&fresh, false, Some(&game))
        .expect("start");
    finish(&mut app, job);
    assert_eq!(
        app.mode_status,
        format!("Exported game to {}", fresh.display())
    );
    assert!(verify_portable_game_package(&fresh).is_ok());
    assert_eq!(dir.names(), ["fresh", "game-exe", "pkg"]);
}

#[test]
fn an_asset_changed_during_packaging_is_not_replaced() {
    const WAV: &str = "audio://studio/pattern_stereo.wav";
    let dir = Scratch::new("package-newer");
    let game = dir.game();
    let mut app = game_app();
    let job = app
        .start_game_package(&dir.0.join("pkg"), Some(&game))
        .expect("start");
    let db = &mut app.workspace.context.doc.db;
    db.upsert(WAV, AssetKind::Audio, b"newer".to_vec(), BTreeMap::new());
    finish(&mut app, job);
    assert!(app.mode_status.starts_with("game_pkg_ok"));
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.get_by_uri(WAV).unwrap().payload.as_slice(), b"newer");
    assert!(db.get_by_uri("dcc://hero/character_rig.glb").is_some());
}

fn sim_state(app: &DesktopStudioApp) -> String {
    format!("{:?}", app.workspace.interactive.sim)
}

#[test]
fn fem_matches_the_synchronous_solve() {
    let mut sync = studio(StudioId::SimAnalysis);
    let mut app = studio(StudioId::SimAnalysis);
    for (button, preset) in [
        (ModeUiAction::SimSolveAndPublish, 0),
        (ModeUiAction::SimSolveAndPublish, 1),
        (ModeUiAction::SimCheckMesh, 1),
        (ModeUiAction::SimSolveAndPublish, 2),
    ] {
        for app in [&mut sync, &mut app] {
            app.workspace.interactive.sim.preset_idx = preset;
        }
        sync.execute_mode_ui_action(button).expect("sync solve");
        let before = assets(&app);
        let job = if button == ModeUiAction::SimCheckMesh {
            app.start_fem_mesh_check().expect("start")
        } else {
            app.start_fem_solve().expect("start")
        };
        wait_for_worker(&app, job);
        assert_eq!(assets(&app), before, "only a frame publishes the result");
        finish(&mut app, job);

        assert_eq!(app.mode_status, sync.mode_status);
        assert_eq!(assets(&app), assets(&sync));
        assert_eq!(sim_state(&app), sim_state(&sync));
        let parts = |app: &DesktopStudioApp| app.workspace.context.doc.snapshot_parts();
        assert_eq!(parts(&app), parts(&sync));
        assert_eq!(
            app.workspace.context.selected_uri,
            sync.workspace.context.selected_uri
        );
        let db = &app.workspace.context.doc.db;
        let beam = db.get_by_uri(BEAM).unwrap().id;
        let part = db.get_by_uri("live://cad/sim_cantilever").unwrap().id;
        assert_eq!(db.dependencies(beam), [part]);
    }
}

#[test]
fn a_fem_result_is_bound_to_assets_added_while_it_ran() {
    let mut app = studio(StudioId::SimAnalysis);
    let mut sync = studio(StudioId::SimAnalysis);
    let job = app.start_fem_solve().expect("start");
    for app in [&mut app, &mut sync] {
        let db = &mut app.workspace.context.doc.db;
        db.upsert("test://a", AssetKind::Generic, vec![1], BTreeMap::new());
        db.upsert("test://b", AssetKind::Generic, vec![2], BTreeMap::new());
    }
    finish(&mut app, job);
    sync.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .expect("sync solve");
    assert_eq!(app.mode_status, sync.mode_status);
    assert_eq!(assets(&app), assets(&sync));
    assert!(app.workspace.context.doc.round_trip_report().failed == 0);
}

#[test]
fn a_fem_result_for_an_edited_beam_is_discarded() {
    let mut app = studio(StudioId::SimAnalysis);
    let job = app.start_fem_solve().expect("start");
    app.execute_mode_ui_action(ModeUiAction::SimAdjustLoad(5.0))
        .expect("edit");
    let (edited, published) = (sim_state(&app), assets(&app));
    finish(&mut app, job);
    assert_eq!(
        app.mode_status,
        "FEM result discarded: the beam was changed meanwhile"
    );
    assert_eq!(sim_state(&app), edited);
    assert_eq!(assets(&app), published);

    // Cancelled, and then failed because the load case does not exist.
    app.start_fem_mesh_check().expect("start");
    assert!(app.cancel_background_action(BackgroundAction::SolveFem));
    app.bg_pool.join_all();
    app.step_and_render().expect("render");
    assert_eq!(app.mode_status, "Cancelled FEM solve");
    assert_eq!(assets(&app), published);

    app.workspace.interactive.sim.preset_idx = 7;
    let job = app.start_fem_solve().expect("start");
    finish(&mut app, job);
    assert_eq!(app.mode_status, "FEM solve failed: unknown FEM load case");
    assert_eq!(assets(&app), published);
}

#[test]
fn a_new_fem_solve_replaces_the_running_one() {
    let mut app = studio(StudioId::SimAnalysis);
    let first = app.start_fem_mesh_check().expect("start");
    let second = app.start_fem_solve().expect("start again");
    assert_eq!(
        app.background_action_job(BackgroundAction::SolveFem),
        Some(second)
    );
    wait_for_worker(&app, first);
    finish(&mut app, second);
    assert!(app.mode_status.starts_with("FEM 3D"), "{}", app.mode_status);
    let part = &app.workspace.context.doc.snapshot_parts()["sim_cantilever"];
    assert_eq!(part.revision, 2, "published once");
}

#[test]
fn buttons_run_in_the_background_once_that_is_on() {
    let mut app = studio(StudioId::SimAnalysis);
    app.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .expect("solve");
    assert_eq!(app.bg_pool.total_count(), 0, "off by default");

    app.set_background_ui_actions(true);
    // The setting outlives the project it was made in.
    app.new_project().expect("new project");
    assert!(app.background_ui_actions());
    for (studio, button, action) in [
        (
            StudioId::SimAnalysis,
            ModeUiAction::SimCheckMesh,
            BackgroundAction::SolveFem,
        ),
        (
            StudioId::Media,
            ModeUiAction::MediaExportMp4,
            BackgroundAction::ExportMp4,
        ),
        (
            StudioId::Geo,
            ModeUiAction::GeoPackageGame,
            BackgroundAction::PackageGame,
        ),
    ] {
        app.select_studio(studio);
        // Queued and cancelled, so no file reaches the shared scratch folder.
        let gate = Gate::close(&mut app);
        app.execute_mode_ui_action(button).expect("button");
        let job = app.background_action_job(action).expect("job started");
        assert_eq!(
            app.mode_status,
            format!("Started {} (job #{job})", action.label())
        );
        assert!(app.cancel_background_action(action));
        app.step_and_render().expect("render");
        assert_eq!(app.background_action_job(action), None);
        gate.open();
        app.bg_pool.join_all();
    }
}

#[test]
fn actions_do_not_reach_a_project_loaded_meanwhile() {
    let dir = Scratch::new("project");
    let project = dir.0.join("demo.bssession");
    let path = dir.0.join("reel.mp4");
    let mut app = media_app();
    app.save_project_as(&project).expect("save");

    // Loading in place, as F7 does.
    let job = app.start_mp4_export(&path, 1).expect("start");
    app.load_session_from_path(&project).expect("load");
    finish(&mut app, job);
    assert_eq!(app.mode_status, "Cancelled MP4 export");

    // Opening replaces the app.
    app.select_studio(StudioId::Media);
    app.start_mp4_export(&path, 1).expect("start");
    app.open_project(&project).expect("open");
    assert_eq!(app.background_action_job(BackgroundAction::ExportMp4), None);
    app.step_and_render().expect("render");
    assert!(!path.exists());
    assert!(!assets(&app).contains_key(REEL));
}
