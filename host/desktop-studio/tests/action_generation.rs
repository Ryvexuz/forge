//! Final owner-thread checks for queued imports, FEM, movies, and game packages.
mod scratch;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use asset_db::AssetKind;
use desktop_studio::background_actions::{BackgroundAction, MAX_GLB_BYTES, MeshFormat};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::{
    DesktopStudioApp, GAME_EXE_PACKAGE_NAME, resolve_broadsword_game_exe,
    verify_portable_game_package,
};

const TRI: &str = "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n";
const TETRA: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
const REEL: &str = "media://deliverables/reel_master.mp4";
const WAV: &str = "audio://studio/pattern_stereo.wav";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "action-generation",
        ))
    }
    fn file(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }
    fn no_staging(&self) {
        for entry in fs::read_dir(&self.0).unwrap() {
            let path = entry.unwrap().path();
            assert!(
                !path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".studio-"),
                "{}",
                path.display()
            );
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Use the real player on fresh targets too, as in the portable smoke suite.
fn player() -> &'static Path {
    static GAME: OnceLock<PathBuf> = OnceLock::new();
    GAME.get_or_init(|| {
        if let Ok(game) = resolve_broadsword_game_exe(None) {
            return game;
        }
        let profile = Path::new(env!("CARGO_BIN_EXE_broadsword-studio"))
            .parent()
            .unwrap();
        let mut build = Command::new(env!("CARGO"));
        build
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "build",
                "--offline",
                "--locked",
                "-p",
                "game-runtime",
                "--bin",
                "broadsword-game",
            ])
            .env("CARGO_TARGET_DIR", profile.parent().unwrap());
        if profile.ends_with("release") {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success());
        profile.join(GAME_EXE_PACKAGE_NAME)
    })
}

fn ready(app: &mut DesktopStudioApp, job: u64) {
    let info = app.bg_pool.take_job(job).unwrap().wait();
    assert!(info.completed && info.succeeded, "{info:?}");
}

fn scene(app: &DesktopStudioApp) -> String {
    format!("{:?} {:?}", app.vis_scene_source, app.imported_dag)
}

#[test]
fn direct_glb_enforces_the_background_limit_without_disturbing_the_current_scene() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_obj_from_path(&tmp.file("keep.obj", TRI)).unwrap();
    let before = scene(&app);
    let big = tmp.file("large.glb", "glTF");
    fs::OpenOptions::new()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(MAX_GLB_BYTES + 1)
        .unwrap();
    let queued = app.start_mesh_import(MeshFormat::Glb, &big).unwrap_err();
    assert!(queued.contains("128 MiB"), "{queued}");
    assert_eq!(app.load_glb_from_path(&big).unwrap_err(), queued);
    assert_eq!(scene(&app), before);
    assert_eq!(app.bg_pool.total_count(), 0);
}

#[test]
fn a_ready_import_cannot_replace_a_newer_direct_mesh_or_its_status() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("first.obj", TRI))
        .unwrap();
    ready(&mut app, job);
    app.load_obj_from_path(&tmp.file("last.obj", TETRA))
        .unwrap();
    let newer = scene(&app);
    let status = app.mode_status.clone();
    app.step_and_render().unwrap();
    assert_eq!(scene(&app), newer);
    assert_eq!(app.mode_status, status);
    assert_eq!(app.mesh_import_job(), None);
}

#[test]
fn changing_only_an_instance_tint_supersedes_a_ready_import() {
    use adaptive_geom::{ClusterDag, DagScene, SourceMesh};

    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut instances = DagScene::new();
    let mesh = instances.add_mesh("ball", ClusterDag::build(&SourceMesh::icosphere(1, 0.5)));
    instances
        .add_instance_trs(7, mesh, [0.0; 3], 0.0, 1.0, [1.0; 3])
        .unwrap();
    app.load_instanced_scene_to_visbuffer(instances.clone());
    let path = tmp.file("third.obj", TRI);
    let job = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    ready(&mut app, job);
    let tint = [0.4, 0.7, 0.6];
    instances.instances[0].color_tint = tint;
    app.load_instanced_scene_to_visbuffer(instances);
    app.mode_status = "Updated instance".into();
    app.step_and_render().unwrap();
    let current = app.active_instanced_scene.as_ref().expect("newer scene");
    assert_eq!(current.instances[0].color_tint, tint);
    assert_eq!(app.mode_status, "Updated instance");
    assert_eq!(app.mesh_import_job(), None);

    // Accept another request if the owner keeps the same selection.
    let retry = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    ready(&mut app, retry);
    app.step_and_render().unwrap();
    assert!(app.active_instanced_scene.is_none());
    assert_eq!(app.imported_dag.as_ref().unwrap().source_tri_count, 1);
}

#[test]
fn switching_to_another_scene_and_back_does_not_revive_a_ready_import() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.restore_terrain_to_visbuffer();
    let terrain = scene(&app);
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("third.obj", TRI))
        .unwrap();
    ready(&mut app, job);
    app.load_parametric_cad_to_visbuffer().unwrap();
    assert_ne!(scene(&app), terrain);
    app.restore_terrain_to_visbuffer();
    let notice = app.mode_status.clone();
    app.step_and_render().unwrap();
    assert_eq!(scene(&app), terrain);
    assert_eq!(app.mode_status, notice);
    assert_eq!(app.mesh_import_job(), None);
}

#[test]
fn replacing_the_selected_file_after_decode_discards_the_stale_mesh() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let path = tmp.file("same.obj", TRI);
    let job = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    ready(&mut app, job);
    let previous = scene(&app);
    fs::rename(&path, tmp.0.join("old.obj")).unwrap();
    // Scale the vertices without renumbering the face's three indices.
    tmp.file("same.obj", TRI.replace("v 3 0 0", "v 6 0 0"));
    app.step_and_render().unwrap();
    assert_eq!(scene(&app), previous);
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    let retry = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    ready(&mut app, retry);
    app.step_and_render().unwrap();
    assert_ne!(scene(&app), previous);
}

#[test]
fn queued_source_replacement_is_detected_before_import() {
    let tmp = Scratch::new();
    let path = tmp.file("same.obj", TRI);
    let mut app = DesktopStudioApp::new_cpu_preview();
    let previous = scene(&app);
    let (release, hold) = mpsc::channel();
    app.bg_pool.set_max_concurrent(1);
    app.bg_pool
        .spawn_job("hold slot", move |_| {
            hold.recv_timeout(Duration::from_secs(30)).unwrap();
            Ok("released".into())
        })
        .unwrap();
    let pending = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    fs::write(path, TETRA).unwrap();
    release.send(()).unwrap();
    let info = app.bg_pool.take_job(pending).unwrap().wait();
    assert!(
        !info.succeeded && info.summary.contains("changed"),
        "{info:?}"
    );
    app.step_and_render().unwrap();
    assert_eq!(scene(&app), previous);
}

#[test]
fn a_retired_import_preserves_the_graph_recovery_notice_from_the_new_session() {
    let tmp = Scratch::new();
    let project = tmp.0.join("draft.bssession");
    let mut author = DesktopStudioApp::new_cpu_preview();
    author
        .run_script_text("graph_new\ngraph_add image.solid 0 0 0.125")
        .unwrap();
    author.save_project_as(&project).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("old.obj", TRI))
        .unwrap();
    ready(&mut app, job);
    app.load_session_from_path(&project).unwrap();
    let message = app.mode_status.clone();
    assert!(message.contains("Recovered graph draft"), "{message}");
    let loaded = scene(&app);
    app.step_and_render().unwrap();
    assert_eq!(app.mesh_import_job(), None);
    assert_eq!(scene(&app), loaded);
    assert_eq!(app.mode_status, message);
}

#[test]
fn a_successful_import_preserves_a_project_save_warning() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let model = tmp.0.join("original.model");
    app.run_script_text(&format!(
        "model_new\nmodel_save {}\nmodel_set width 7",
        model.display()
    ))
    .unwrap();
    let original = fs::read(&model).unwrap();
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("replacement.obj", TRI))
        .unwrap();
    ready(&mut app, job);
    app.save_project_as(&tmp.0.join("edited.bssession"))
        .unwrap();
    let message = app.mode_status.clone();
    assert!(message.contains("unchanged until model_save"), "{message}");
    app.step_and_render().unwrap();
    assert_eq!(app.mesh_import_job(), None);
    assert_eq!(app.dag().source_tri_count, 1);
    assert_eq!(fs::read(&model).unwrap(), original);
    assert_eq!(app.mode_status, message);
}

#[test]
fn a_successful_import_replaces_a_plain_quicksave_confirmation() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&tmp.0.join("current.bssession"))
        .unwrap();
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("new.obj", TRI))
        .unwrap();
    ready(&mut app, job);
    app.handle_event(desktop_studio::win32_host::HostEvent::QuickSaveSession)
        .unwrap();
    assert_eq!(app.mode_status, "Saved project current.bssession (F6)");
    app.step_and_render().unwrap();
    assert_eq!(app.mesh_import_job(), None);
    assert_eq!(app.mode_status, "obj new.obj (1 tris)");
}

#[test]
fn a_reloaded_session_keeps_newer_status_and_discards_a_ready_solver() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let session = tmp.0.join("a.bssession");
    app.save_project_as(&session).unwrap();
    let pending = app.start_fem_solve().unwrap();
    ready(&mut app, pending);
    app.load_session_from_path(&session).unwrap();
    app.mode_status = "new session notice".into();
    let sim = format!("{:?}", app.workspace.interactive.sim);
    let count = app.workspace.context.doc.db.asset_count();
    app.step_and_render().unwrap();
    assert_eq!(app.mode_status, "new session notice");
    assert_eq!(format!("{:?}", app.workspace.interactive.sim), sim);
    assert_eq!(app.workspace.context.doc.db.asset_count(), count);
    assert_eq!(app.background_action_job(BackgroundAction::SolveFem), None);
}

#[test]
fn an_unchanged_load_does_not_authorize_overwriting_newer_diagnostics_or_selection() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let pending = app.start_fem_solve().unwrap();
    ready(&mut app, pending);
    app.workspace.interactive.sim.solve_fem();
    app.workspace.context.selected_uri = Some("newer://selection".into());
    app.mode_status = "new analytical solution".into();
    let sim = format!("{:?}", app.workspace.interactive.sim);
    let count = app.workspace.context.doc.db.asset_count();
    app.step_and_render().unwrap();
    assert_eq!(format!("{:?}", app.workspace.interactive.sim), sim);
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some("newer://selection")
    );
    assert_eq!(app.workspace.context.doc.db.asset_count(), count);
    assert_eq!(app.mode_status, "new analytical solution");
}

fn movie_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app
}

fn movie_stage(tmp: &Scratch) -> PathBuf {
    fs::read_dir(&tmp.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("reel.mp4").is_file())
        .expect("the worker has a verified movie waiting to publish")
}

#[test]
fn movie_stage_publish_preserves_another_editors_save_as() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.0.join("finished.mp4");
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    let stage = movie_stage(&tmp);
    let project = stage.join("Authoring copy.bssession");
    let mut editor = DesktopStudioApp::new_cpu_preview();
    editor.cycle_biome();
    editor.save_project_as(&project).unwrap();
    let saved = fs::read(&project).unwrap();
    app.step_and_render().unwrap();
    let published = fs::read(dest).unwrap();
    assert_eq!(&published[4..8], b"ftyp");
    let recorded = app.workspace.context.doc.db.get_by_uri(REEL).unwrap();
    assert!(*recorded.payload == published);
    assert!(project.is_file(), "MP4 cleanup deleted another project");
    assert!(fs::read(&project).unwrap() == saved);
    desktop_studio::StudioSessionData::load_from_path(&project).unwrap();
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 1);
    let status = &app.mode_status;
    assert!(
        status.starts_with("MP4 exported")
            && status.contains("cleanup failed")
            && status.contains(&stage.display().to_string()),
        "{status}"
    );
}

#[test]
fn movie_stage_cancel_preserves_an_independent_reel_at_the_worker_path() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.0.join("cancelled.mp4");
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    let stage = movie_stage(&tmp);
    let reel = stage.join("reel.mp4");
    let held = tmp.0.join("worker.mp4");
    fs::rename(&reel, &held).unwrap();
    let mut editor = movie_app();
    editor.export_media_mp4(&reel, 2).unwrap();
    let replacement = fs::read(&reel).unwrap();
    assert!(fs::read(&held).unwrap() != replacement);
    assert!(app.cancel_background_action(BackgroundAction::ExportMp4));
    app.step_and_render().unwrap();
    assert!(!dest.exists());
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    assert!(held.is_file());
    assert!(
        reel.is_file(),
        "cancellation deleted another editor's movie"
    );
    assert!(fs::read(&reel).unwrap() == replacement);
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 1);
}

#[test]
fn movie_stage_ordinary_cancellation_removes_the_worker_files() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.0.join("cancelled.mp4");
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    let stage = movie_stage(&tmp);
    assert!(stage.join("frames.bgra").is_file());
    assert!(stage.join("pattern.wav").is_file());
    assert!(app.cancel_background_action(BackgroundAction::ExportMp4));
    app.step_and_render().unwrap();
    assert!(!dest.exists());
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    tmp.no_staging();
}

fn hold_worker_slot(app: &mut DesktopStudioApp) -> mpsc::Sender<()> {
    let (release, hold) = mpsc::channel();
    app.bg_pool.set_max_concurrent(1);
    app.bg_pool
        .spawn_job("hold export", move |_| {
            hold.recv_timeout(Duration::from_secs(30)).unwrap();
            Ok("released".into())
        })
        .unwrap();
    release
}

#[test]
fn a_queued_movie_does_not_recreate_a_removed_parent_without_permission() {
    let tmp = Scratch::new();
    let parent = tmp.0.join("movies");
    fs::create_dir(&parent).unwrap();
    let movie = parent.join("reel.mp4");
    let mut app = movie_app();
    let release = hold_worker_slot(&mut app);
    let job = app
        .start_mp4_export_with_options(&movie, 1, false, false)
        .unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    fs::remove_dir(&parent).unwrap();
    release.send(()).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    app.step_and_render().unwrap();
    assert!(!parent.exists());
    assert!(
        !info.succeeded && info.summary.contains("changed"),
        "{info:?}"
    );
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());

    let job = app
        .start_mp4_export_with_options(&movie, 1, true, false)
        .unwrap();
    ready(&mut app, job);
    app.step_and_render().unwrap();
    assert_eq!(&fs::read(movie).unwrap()[4..8], b"ftyp");
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_some());
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn a_queued_movie_does_not_follow_a_retargeted_parent_link() {
    use std::os::unix::fs::symlink;
    let tmp = Scratch::new();
    let original = tmp.0.join("original");
    let other = tmp.0.join("other");
    fs::create_dir(&original).unwrap();
    fs::create_dir(&other).unwrap();
    let link = tmp.0.join("selected");
    symlink(&original, &link).unwrap();
    let mut app = movie_app();
    let release = hold_worker_slot(&mut app);
    let job = app.start_mp4_export(&link.join("reel.mp4"), 1).unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    fs::remove_file(&link).unwrap();
    symlink(&other, &link).unwrap();
    release.send(()).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    app.step_and_render().unwrap();
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    assert_eq!(fs::read_dir(original).unwrap().count(), 0);
    assert_eq!(fs::read_link(link).unwrap(), other);
    assert!(
        !info.succeeded && info.summary.contains("changed"),
        "{info:?}"
    );
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
}

#[test]
fn a_ready_movie_does_not_recreate_a_parent_moved_after_encoding() {
    let tmp = Scratch::new();
    let parent = tmp.0.join("movies");
    fs::create_dir(&parent).unwrap();
    let mut app = movie_app();
    let job = app.start_mp4_export(&parent.join("reel.mp4"), 1).unwrap();
    ready(&mut app, job);
    let moved = tmp.0.join("moved");
    fs::rename(&parent, &moved).unwrap();
    app.step_and_render().unwrap();
    assert!(!parent.exists());
    assert!(!moved.join("reel.mp4").exists());
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
}

#[test]
fn allowing_mp4_replacement_does_not_authorize_a_newer_incumbent() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.file("reel.mp4", b"old");
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    fs::write(&dest, b"new owner's movie").unwrap();
    app.step_and_render().unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"new owner's movie");
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    tmp.no_staging();
}

#[test]
fn mp4_recreated_database_record_with_the_same_version_wins_but_the_file_still_exports() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.0.join("reel.mp4");
    let old = app.workspace.context.doc.db.upsert(
        REEL,
        AssetKind::Generic,
        b"old".to_vec(),
        BTreeMap::new(),
    );
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    let db = &mut app.workspace.context.doc.db;
    let dropped = db.remove_by_uri(REEL).unwrap();
    let id = db.upsert(REEL, AssetKind::Generic, b"new".to_vec(), BTreeMap::new());
    assert_ne!(id, old);
    let new = db.get(id).unwrap().clone();
    assert_eq!(new.version, dropped.version);
    app.workspace.interactive.media.last_mp4_bytes = 3;
    app.mode_status = "newer movie selected".into();
    app.step_and_render().unwrap();
    assert_eq!(&fs::read(dest).unwrap()[4..8], b"ftyp");
    assert_eq!(app.workspace.context.doc.db.get(id).unwrap(), &new);
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 3);
    assert_eq!(app.mode_status, "newer movie selected");
    tmp.no_staging();
}

#[test]
fn a_changed_staged_movie_cannot_publish_unchecked_bytes() {
    let tmp = Scratch::new();
    let mut app = movie_app();
    let dest = tmp.0.join("reel.mp4");
    let job = app.start_mp4_export(&dest, 1).unwrap();
    ready(&mut app, job);
    let stage = fs::read_dir(&tmp.0)
        .unwrap()
        .map(|e| e.unwrap().path().join("reel.mp4"))
        .find(|p| p.is_file())
        .unwrap();
    fs::write(stage, b"changed").unwrap();
    app.step_and_render().unwrap();
    assert!(!dest.exists());
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    tmp.no_staging();
}

#[test]
fn a_queued_package_cannot_substitute_a_rebuilt_player() {
    use std::io::Write;

    let tmp = Scratch::new();
    let game = tmp.0.join("game");
    let source = tmp.0.join(GAME_EXE_PACKAGE_NAME);
    fs::copy(player(), &source).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = app.workspace.context.doc.db.asset_count();
    let release = hold_worker_slot(&mut app);
    let job = app.start_game_package(&game, Some(&source)).unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    fs::rename(&source, tmp.0.join("previous-player")).unwrap();
    fs::copy(player(), &source).unwrap();
    fs::File::options()
        .append(true)
        .open(&source)
        .unwrap()
        .write_all(b"rebuilt")
        .unwrap();
    release.send(()).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    app.step_and_render().unwrap();
    assert!(!game.exists(), "published a different player");
    assert!(
        !info.succeeded && info.summary.contains("changed"),
        "{info:?}"
    );
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    tmp.no_staging();

    let retry = app.start_game_package(&game, Some(&source)).unwrap();
    ready(&mut app, retry);
    app.step_and_render().unwrap();
    verify_portable_game_package(&game).unwrap();
    assert!(fs::read(game.join(GAME_EXE_PACKAGE_NAME)).unwrap() == fs::read(source).unwrap());
    tmp.no_staging();
}

#[test]
fn a_ready_package_checks_the_player_before_adopting_export_records() {
    let tmp = Scratch::new();
    let game = tmp.0.join("game");
    let source = tmp.0.join(GAME_EXE_PACKAGE_NAME);
    fs::copy(player(), &source).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = app.workspace.context.doc.db.asset_count();
    let job = app
        .start_game_package_to_folder(&game, false, Some(&source))
        .unwrap();
    ready(&mut app, job);
    fs::rename(&source, tmp.0.join("previous-player")).unwrap();
    app.step_and_render().unwrap();
    assert!(!game.exists(), "published after the selected player moved");
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    tmp.no_staging();
}

#[test]
fn a_queued_package_does_not_recreate_a_removed_parent_without_permission() {
    let tmp = Scratch::new();
    let parent = tmp.0.join("deliveries");
    fs::create_dir(&parent).unwrap();
    let game = parent.join("game");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = app.workspace.context.doc.db.asset_count();
    let exe = player();
    let release = hold_worker_slot(&mut app);
    let job = app
        .start_game_package_to_folder(&game, false, Some(exe))
        .unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    fs::remove_dir(&parent).unwrap();
    release.send(()).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    app.step_and_render().unwrap();
    assert!(!parent.exists());
    assert!(
        !info.succeeded && info.summary.contains("changed"),
        "{info:?}"
    );
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);

    let job = app
        .start_game_package_to_folder(&game, true, Some(exe))
        .unwrap();
    ready(&mut app, job);
    app.step_and_render().unwrap();
    assert!(verify_portable_game_package(&game).unwrap() >= 7);
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
}

#[test]
fn a_ready_package_does_not_replace_another_empty_folder() {
    let tmp = Scratch::new();
    let game = tmp.0.join("game");
    fs::create_dir(&game).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = app.workspace.context.doc.db.asset_count();
    let job = app
        .start_game_package_to_folder(&game, false, Some(player()))
        .unwrap();
    ready(&mut app, job);
    let original = tmp.0.join("original");
    fs::rename(&game, &original).unwrap();
    fs::create_dir(&game).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(fs::read_dir(game).unwrap().count(), 0);
    assert_eq!(fs::read_dir(original).unwrap().count(), 0);
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    tmp.no_staging();
}

#[test]
fn a_ready_package_cannot_publish_from_a_replaced_staging_folder() {
    let tmp = Scratch::new();
    let game = tmp.0.join("game");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = app.workspace.context.doc.db.asset_count();
    let job = app.start_game_package(&game, Some(player())).unwrap();
    ready(&mut app, job);
    let stage = fs::read_dir(&tmp.0)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let detached = tmp.0.join("detached");
    fs::rename(&stage, &detached).unwrap();
    fs::create_dir(&stage).unwrap();
    // Even the exact same verified members do not authorize use of this folder.
    fs::rename(detached.join("new"), stage.join("new")).unwrap();
    fs::write(stage.join("mine"), "keep").unwrap();
    app.step_and_render().unwrap();
    assert!(!game.exists());
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    assert_eq!(fs::read(stage.join("mine")).unwrap(), b"keep");
    assert!(verify_portable_game_package(&stage.join("new")).unwrap() >= 7);
    assert!(
        app.mode_status.contains("staging folder"),
        "{}",
        app.mode_status
    );
}

#[test]
fn a_verified_game_snapshot_does_not_replace_later_asset_diagnostics() {
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    let dest = tmp.0.join("game");
    let job = app.start_game_package(&dest, Some(player())).unwrap();
    ready(&mut app, job);
    app.cycle_biome();
    assert!(app.mode_status.starts_with("biome: "));
    let db = &mut app.workspace.context.doc.db;
    db.upsert(WAV, AssetKind::Audio, b"new".to_vec(), BTreeMap::new());
    let audio = &mut app.workspace.interactive.audio;
    audio.last_wav_bytes = 3;
    audio.last_peak = 0.42;
    audio.spectrum_bands = [0.37; 8];
    app.workspace.interactive.paint.last_png_bytes = 987;
    app.mode_status = "new recording".into();
    app.step_and_render().unwrap();
    assert!(verify_portable_game_package(&dest).unwrap() >= 7);
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.get_by_uri(WAV).unwrap().payload.as_slice(), b"new");
    assert!(db.get_by_uri("dcc://hero/character_rig.glb").is_some());
    assert_eq!(app.workspace.interactive.paint.last_png_bytes, 987);
    let audio = &app.workspace.interactive.audio;
    assert_eq!(
        (audio.last_wav_bytes, audio.last_peak, audio.spectrum_bands),
        (3, 0.42, [0.37; 8])
    );
    assert_eq!(app.mode_status, "new recording");
    tmp.no_staging();
}

#[test]
fn jobs_panel_can_cancel_after_a_finished_worker_is_refreshed() {
    use desktop_studio::jobs_panel::JobStatus;
    let tmp = Scratch::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = scene(&app);
    let job = app
        .start_mesh_import(MeshFormat::Obj, &tmp.file("ready.obj", TRI))
        .unwrap();
    let start = std::time::Instant::now();
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::yield_now();
    }
    assert!(app.bg_pool.job_info(job).unwrap().succeeded);
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    let row = app.jobs_panel.job(job).unwrap();
    assert_eq!(row.status, JobStatus::Running);
    assert_eq!(row.stage, "Awaiting publication");
    assert!(app.jobs_panel.cancel_job_in_pool(job, &app.bg_pool));
    app.step_and_render().unwrap();
    assert_eq!(scene(&app), before);
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    assert_eq!(
        app.jobs_panel.job(job).unwrap().status,
        JobStatus::Cancelled
    );
    assert_eq!(app.mesh_import_job(), None);
}
