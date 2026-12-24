//! Game publication keeps the previous package and the editor's export records
//! together, even if a later build or its final move fails.

mod scratch;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use asset_db::AssetRecord;
use desktop_studio::{
    DesktopStudioApp, GAME_EXE_PACKAGE_NAME, StudioDoc, resolve_broadsword_game_exe,
    verify_portable_game_package,
};
use live_link::level::{LevelBiome, PlayableLevel};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "game-transaction",
        ))
    }

    fn stage(&self) -> Option<PathBuf> {
        Self::stage_in(&self.0)
    }

    fn stage_in(parent: &Path) -> Option<PathBuf> {
        fs::read_dir(parent)
            .unwrap()
            .map(Result::unwrap)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".studio-package-")
            })
            .map(|e| e.path())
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

fn assets(app: &DesktopStudioApp) -> BTreeMap<String, AssetRecord> {
    app.workspace
        .context
        .doc
        .db
        .records()
        .map(|record| (record.uri.clone(), record.clone()))
        .collect()
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                pending.push(path);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    files
}

fn wait(app: &DesktopStudioApp, job: u64) {
    let start = Instant::now();
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(
            start.elapsed() < Duration::from_secs(240),
            "job {job} stalled"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn package_stage_cleanup_preserves_another_editors_save_as() {
    let dir = Scratch::new();
    let out = dir.0.join("existing game");
    fs::create_dir(&out).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    let stage = Scratch::stage_in(&out).unwrap();
    let draft = stage.join("Authoring copy.bssession");
    let mut editor = DesktopStudioApp::new_cpu_preview();
    editor.cycle_biome();
    editor.save_project_as(&draft).unwrap();
    let saved = fs::read(&draft).unwrap();
    app.step_and_render().unwrap();
    verify_portable_game_package(&out).unwrap();
    assert!(draft.is_file(), "package cleanup deleted another project");
    assert!(fs::read(&draft).unwrap() == saved);
    desktop_studio::StudioSessionData::load_from_path(&draft).unwrap();
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 1);
    let status = &app.mode_status;
    assert!(
        status.starts_with("game_pkg_ok")
            && status.contains("cleanup failed")
            && status.contains(&stage.display().to_string()),
        "{status}"
    );
}

#[test]
fn package_stage_cancel_preserves_a_replaced_session_and_unrelated_file() {
    use desktop_studio::background_actions::BackgroundAction;

    let dir = Scratch::new();
    let out = dir.0.join("portable");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    let stage = dir.stage().unwrap();
    let draft = stage.join("new/assets/session.bssession");
    let original = dir.0.join("original.bssession");
    fs::rename(&draft, &original).unwrap();
    let mut editor = DesktopStudioApp::new_cpu_preview();
    editor.cycle_biome();
    editor.save_project_as(&draft).unwrap();
    let saved = fs::read(&draft).unwrap();
    let notes = stage.join("new/assets/notes.txt");
    fs::write(&notes, b"work in progress").unwrap();
    assert!(app.cancel_background_action(BackgroundAction::PackageGame));
    app.step_and_render().unwrap();
    assert!(!out.exists());
    assert!(assets(&app) == before);
    assert!(original.is_file());
    assert!(
        draft.is_file(),
        "cancellation deleted a replacement session"
    );
    assert!(fs::read(&draft).unwrap() == saved);
    desktop_studio::StudioSessionData::load_from_path(&draft).unwrap();
    assert_eq!(fs::read(notes).unwrap(), b"work in progress");
    assert_eq!(files(&stage).len(), 2, "owned stage files leaked");
}

#[test]
fn package_stage_ordinary_cancellation_releases_every_owned_file() {
    use desktop_studio::background_actions::BackgroundAction;

    let dir = Scratch::new();
    let out = dir.0.join("portable");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    assert!(
        dir.stage()
            .unwrap()
            .join("new/assets/session.bssession")
            .is_file()
    );
    assert!(app.cancel_background_action(BackgroundAction::PackageGame));
    app.step_and_render().unwrap();
    assert!(!out.exists());
    assert!(dir.stage().is_none());
}

#[test]
fn package_input_guard_keeps_its_reopened_session_until_saved_elsewhere() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let session = out.join("assets/session.bssession");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.open_project(&session).unwrap();
    app.cycle_biome();
    let original = files(&out);
    let before = assets(&app);
    let result = app.run_script_text(&format!("package_game '{}'", out.display()));
    assert!(
        files(&out) == original,
        "the package replaced the open project"
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("open project") && err.contains("session.bssession"),
        "{err}"
    );
    let err = app.start_game_package(&out, Some(player())).unwrap_err();
    assert!(err.contains("open project"), "{err}");
    assert!(dir.stage().is_none());
    assert!(assets(&app) == before);
    assert_eq!(app.project_path(), Some(session.clone()));

    // A real Save As releases the old name. Preserve that editable copy
    // even when it lives in the package folder beside the owned files.
    let editable = out.join("assets/editable.bssession");
    app.save_project_as(&editable).unwrap();
    let copy = fs::read(&editable).unwrap();
    app.export_portable_game_package(&out, Some(player()))
        .unwrap();
    verify_portable_game_package(&out).unwrap();
    assert_ne!(
        fs::read(&session).unwrap(),
        original[Path::new("assets/session.bssession")]
    );
    assert!(fs::read(&editable).unwrap() == copy);
    assert_eq!(app.project_path(), Some(editable));
}

#[test]
fn package_input_guard_keeps_its_reopened_level_until_saved_elsewhere() {
    let dir = Scratch::new();
    let out = dir.0.join("original");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let level = out.join("assets/level.bslevel");
    let original = files(&out);
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_level_from_path(&level).unwrap();
    app.run_script_text("set_biome volcanic").unwrap();
    assert!(app.dirty_documents().contains(&StudioDoc::Terrain));
    let before = assets(&app);
    let result = app.run_script_text(&format!("package_game '{}'", out.display()));
    assert!(
        files(&out) == original,
        "the package replaced the open level"
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("open level") && err.contains("level.bslevel"),
        "{err}"
    );
    let err = app.start_game_package(&out, Some(player())).unwrap_err();
    assert!(err.contains("open level"), "{err}");
    assert!(dir.stage().is_none());
    assert!(Scratch::stage_in(&out).is_none());
    assert!(assets(&app) == before);

    // Another folder receives the edit. That is not a save of the open level.
    let alternate = dir.0.join("alternate");
    app.export_portable_game_package(&alternate, Some(player()))
        .unwrap();
    verify_portable_game_package(&alternate).unwrap();
    let packed = PlayableLevel::load_from_path(&alternate.join("assets/level.bslevel")).unwrap();
    assert_eq!(packed.biome, LevelBiome::Volcanic);
    assert!(files(&out) == original);
    assert!(app.dirty_documents().contains(&StudioDoc::Terrain));

    // Saving the level under another name releases the packaged one.
    let editable = out.join("assets/editable.bslevel");
    app.export_level_to_path(&editable).unwrap();
    let copy = fs::read(&editable).unwrap();
    app.export_portable_game_package(&out, Some(player()))
        .unwrap();
    verify_portable_game_package(&out).unwrap();
    assert_eq!(PlayableLevel::load_from_path(&level).unwrap(), packed);
    assert!(fs::read(&editable).unwrap() == copy);
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
}

#[test]
fn package_input_guard_rechecks_the_open_level_at_final_publication() {
    let dir = Scratch::new();
    let out = dir.0.join("original");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let original = files(&out);
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text("set_biome volcanic").unwrap();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    assert!(app.bg_pool.job_info(job).unwrap().succeeded);
    // The worker is ready, but the main thread has not published it yet.
    app.load_level_from_path(&out.join("assets/level.bslevel"))
        .unwrap();
    let before = assets(&app);
    app.step_and_render().unwrap();
    assert!(
        files(&out) == original,
        "the package replaced the open level"
    );
    assert!(assets(&app) == before);
    assert!(Scratch::stage_in(&out).is_none());
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
}

#[test]
fn package_input_guard_rechecks_the_bound_soundtrack_at_final_publication() {
    use desktop_studio::jobs_panel::{JobPhase, JobsPanelState};

    let dir = Scratch::new();
    let out = dir.0.join("portable");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let original = files(&out);
    let sound = out.join("assets/soundtrack.wav");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text("set_audio_fx lowpass").unwrap();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    assert!(app.bg_pool.job_info(job).unwrap().succeeded);
    let staged = Scratch::stage_in(&out)
        .unwrap()
        .join("new/assets/soundtrack.wav");
    assert!(fs::read(&sound).unwrap() != fs::read(&staged).unwrap());
    app.bind_media_clip(3, &sound).unwrap();
    let before = assets(&app);
    let status = app.mode_status.clone();
    app.step_and_render().unwrap();
    assert!(
        files(&out) == original,
        "the package replaced a clip's audio"
    );
    assert!(assets(&app) == before);
    assert_eq!(app.mode_status, status);
    assert!(dir.stage().is_none());
    assert!(Scratch::stage_in(&out).is_none());
    let mut panel = JobsPanelState::new();
    panel.refresh_from_app(&app).unwrap();
    assert_eq!(panel.job_phase(job), Some(JobPhase::Failed));
    let err = app.start_game_package(&out, Some(player())).unwrap_err();
    assert!(
        err.contains("bound footage") && err.contains("soundtrack.wav"),
        "{err}"
    );
    assert!(files(&out) == original);
    assert!(dir.stage().is_none());
    assert!(Scratch::stage_in(&out).is_none());
}

#[test]
fn late_executable_failure_preserves_old_and_absent_outputs_then_retry_commits() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    fs::write(out.join("notes.txt"), "keep").unwrap();
    fs::write(out.join("assets/source.txt"), "also keep").unwrap();
    let old = files(&out);

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.cycle_biome();
    let before = assets(&app);
    let status = app.mode_status.clone();
    let missing = dir.0.join("missing-player");
    for destination in [&out, &dir.0.join("fresh")] {
        let error = app
            .export_portable_game_package(destination, Some(&missing))
            .unwrap_err();
        assert!(error.contains("missing-player"), "{error}");
        assert!(files(&out) == old, "a failed build changed the old game");
        assert!(!dir.0.join("fresh").exists());
        assert!(assets(&app) == before, "failed export changed the asset DB");
        assert_eq!(app.mode_status, status);
        assert!(dir.stage().is_none());
    }
    app.export_portable_game_package(&out, Some(player()))
        .unwrap();
    verify_portable_game_package(&out).unwrap();
    let new = files(&out);
    assert_ne!(
        new[Path::new("assets/level.bslevel")],
        old[Path::new("assets/level.bslevel")]
    );
    assert_eq!(new[Path::new("notes.txt")], b"keep");
    assert_eq!(new[Path::new("assets/source.txt")], b"also keep");
    assert!(assets(&app).contains_key("dcc://hero/character_rig.glb"));
    assert!(dir.stage().is_none());
}

#[test]
fn cli_and_script_do_not_partially_publish_over_a_directory_member() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    fs::create_dir_all(out.join("export_manifest.json")).unwrap();
    fs::write(out.join("export_manifest.json/my-work"), "keep").unwrap();
    let original = files(&out);
    assert!(player().is_file());
    let run = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .arg("--package-game")
        .arg(&out)
        .output()
        .unwrap();
    assert!(!run.status.success());
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("package-game failed"), "{stderr}");
    assert!(files(&out) == original, "CLI left partial output");

    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    let error = app
        .run_script_text(&format!("package_game \"{}\"", out.display()))
        .unwrap_err();
    assert!(error.contains("export_manifest.json"), "{error}");
    assert!(files(&out) == original, "script left partial output");
    assert!(assets(&app) == before);
    assert!(dir.stage().is_none());
}

#[test]
fn member_directory_created_after_worker_completion_survives_and_prevents_adoption() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    let conflict = out.join("assets/hero_character.glb");
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("do-not-delete"), "independent").unwrap();
    let original = files(&out);
    app.step_and_render().unwrap();
    let status = &app.mode_status;
    assert!(
        status.starts_with("Game package failed: ") && status.contains("hero_character.glb"),
        "{status}"
    );
    assert!(files(&out) == original);
    assert!(assets(&app) == before);
    assert!(dir.stage().is_none());

    fs::rename(conflict, out.join("assets/personal")).unwrap();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.starts_with("game_pkg_ok"),
        "{}",
        app.mode_status
    );
    assert_eq!(
        fs::read(out.join("assets/personal/do-not-delete")).unwrap(),
        b"independent"
    );
    verify_portable_game_package(&out).unwrap();
    assert!(assets(&app).contains_key("dcc://hero/character_rig.glb"));
}

#[test]
fn staging_changes_between_worker_and_frame_do_not_become_live() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    for prompt in [false, true] {
        let job = if prompt {
            app.start_game_package_to_folder(&out, false, Some(player()))
                .unwrap()
        } else {
            app.start_game_package(&out, Some(player())).unwrap()
        };
        wait(&app, job);
        let new = dir
            .stage()
            .expect("verified package waiting for publication")
            .join("new");
        if prompt {
            fs::write(new.join("assets/level.bslevel"), "bad level").unwrap();
        } else {
            fs::rename(
                new.join("assets/hero_albedo.png"),
                new.join("assets/foreign.png"),
            )
            .unwrap();
        }
        app.step_and_render().unwrap();
        assert!(
            app.mode_status.starts_with("Game package failed: "),
            "{}",
            app.mode_status
        );
        assert!(!out.exists());
        assert!(assets(&app) == before);
        assert!(dir.stage().is_none());
    }
}

#[cfg(unix)]
fn edit_without_changing_size_or_modified_time(path: &Path) -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;

    let old = fs::metadata(path).unwrap();
    let mut bytes = fs::read(path).unwrap();
    bytes[0] ^= 1;
    fs::write(path, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old.modified().unwrap())
        .unwrap();
    let new = fs::metadata(path).unwrap();
    assert_eq!((old.dev(), old.ino()), (new.dev(), new.ino()));
    assert_eq!(old.len(), new.len());
    assert_eq!(old.permissions(), new.permissions());
    assert_eq!(old.modified().unwrap(), new.modified().unwrap());
    assert_ne!(
        (old.ctime(), old.ctime_nsec()),
        (new.ctime(), new.ctime_nsec())
    );
    bytes
}

#[cfg(unix)]
#[test]
fn a_restored_mtime_cannot_hide_an_edit_to_the_verified_stage() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    let stage = dir.stage().unwrap().join("new");
    edit_without_changing_size_or_modified_time(&stage.join("assets/level.bslevel"));
    assert!(verify_portable_game_package(&stage).is_err());
    app.step_and_render().unwrap();
    assert!(!out.exists(), "published unverified package bytes");
    assert!(
        app.mode_status.contains("staged game package changed"),
        "{}",
        app.mode_status
    );
    assert!(assets(&app) == before);
    assert!(dir.stage().is_none());
}

#[cfg(unix)]
#[test]
fn a_restored_mtime_cannot_authorize_overwriting_an_edited_destination() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    let level = out.join("assets/level.bslevel");
    let edited = edit_without_changing_size_or_modified_time(&level);
    assert!(verify_portable_game_package(&out).is_err());
    app.step_and_render().unwrap();
    assert!(fs::read(level).unwrap() == edited, "lost the later edit");
    assert!(
        app.mode_status.contains("game package changed"),
        "{}",
        app.mode_status
    );
    assert!(assets(&app) == before);
    assert!(
        !fs::read_dir(out)
            .unwrap()
            .map(Result::unwrap)
            .any(|e| e.file_name().to_string_lossy().starts_with(".studio-"))
    );
}

#[test]
fn stale_or_unowned_member_names_cannot_authorize_replacement() {
    let dir = Scratch::new();
    let out = dir.0.join("portable");
    fs::create_dir_all(out.join("assets")).unwrap();
    let level = out.join("assets/level.bslevel");
    fs::write(&level, "personal draft").unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    for original in [false, true] {
        if original {
            fs::rename(&level, out.join("draft")).unwrap();
            DesktopStudioApp::new_cpu_preview()
                .export_portable_game_package(&out, Some(player()))
                .unwrap();
            fs::write(&level, "modified after export").unwrap();
        }
        let old = files(&out);
        assert!(
            app.export_portable_game_package(&out, Some(player()))
                .is_err()
        );
        assert!(files(&out) == old);
        assert!(assets(&app) == before);
        assert!(dir.stage().is_none());
    }
}

#[cfg(unix)]
#[test]
fn output_links_cannot_redirect_package_writes() {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new();
    let outside = dir.0.join("unrelated");
    fs::create_dir(&outside).unwrap();
    let target = outside.join("draft");
    fs::write(&target, "untouched").unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    let before = assets(&app);
    for (name, child, destination) in [
        ("root", "", &outside),
        ("nested", "assets", &outside),
        ("leaf", "assets/hero_albedo.png", &target),
    ] {
        let out = dir.0.join(name);
        let link = if child.is_empty() {
            out.clone()
        } else {
            out.join(child)
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(destination, &link).unwrap();
        assert!(
            app.export_portable_game_package(&out, Some(player()))
                .is_err()
        );
        assert_eq!(fs::read_link(link).unwrap(), *destination);
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert!(assets(&app) == before);
        assert!(dir.stage().is_none());
    }
}

#[test]
fn folder_prompt_rechecks_emptiness_before_adopting_and_discloses_the_glb_on_retry() {
    use desktop_studio::path_requests::AuthoringPathKind;
    let dir = Scratch::new();
    let out = dir.0.join("user destination");
    let source = dir.0.join("selected.glb");
    let glb = live_link::export_glb_bytes(
        "triangle",
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.5, 0.4, 0.3]; 3],
        &[[0, 1, 2]],
    )
    .unwrap();
    fs::write(&source, &glb).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_glb_from_path(&source).unwrap();
    let before = assets(&app);
    let job = app
        .start_game_package_to_folder(&out, false, Some(player()))
        .unwrap();
    wait(&app, job);
    fs::create_dir(&out).unwrap();
    let note = out.join("my notes");
    fs::write(&note, "foreign").unwrap();
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("not empty"), "{}", app.mode_status);
    assert_eq!(fs::read(&note).unwrap(), b"foreign");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert!(assets(&app) == before);
    assert!(dir.stage().is_none());

    fs::rename(&note, dir.0.join("moved notes")).unwrap();
    app.open_path_request(
        AuthoringPathKind::ExportGamePackage,
        out.display().to_string(),
    );
    app.submit_path_request().unwrap();
    assert!(
        app.mode_status.starts_with("Exported game to "),
        "{}",
        app.mode_status
    );
    assert!(
        app.mode_status.contains("embedded extras"),
        "{}",
        app.mode_status
    );
    assert_eq!(
        fs::read(out.join("assets/hero_character.glb")).unwrap(),
        glb
    );
    assert!(assets(&app).contains_key("dcc://hero/character_rig.glb"));
    verify_portable_game_package(&out).unwrap();
    assert!(dir.stage().is_none());
}

#[cfg(unix)]
#[test]
fn writable_existing_package_needs_no_parent_write_access() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreParent<'a>(&'a Path, fs::Permissions);
    impl Drop for RestoreParent<'_> {
        fn drop(&mut self) {
            fs::set_permissions(self.0, self.1.clone()).unwrap();
        }
    }

    let dir = Scratch::new();
    let out = dir.0.join("writable game");
    fs::create_dir_all(out.join("assets")).unwrap();
    fs::write(out.join("notes"), "keep").unwrap();
    fs::write(out.join("assets/source"), "keep too").unwrap();
    let _restore = RestoreParent(&dir.0, dir.0.metadata().unwrap().permissions());
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o555)).unwrap();

    let check = || {
        verify_portable_game_package(&out).unwrap();
        assert_eq!(fs::read(out.join("notes")).unwrap(), b"keep");
        assert_eq!(fs::read(out.join("assets/source")).unwrap(), b"keep too");
        assert!(dir.stage().is_none());
        assert!(
            fs::read_dir(&out)
                .unwrap()
                .map(Result::unwrap)
                .all(|entry| {
                    !entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".studio-package-")
                })
        );
    };
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.export_portable_game_package(&out, Some(player()))
        .unwrap();
    check();
    let level = out.join("assets/level.bslevel");
    let initial = fs::read(&level).unwrap();
    app.cycle_biome();
    app.run_script_text(&format!("package_game \"{}\"", out.display()))
        .unwrap();
    check();
    assert_ne!(fs::read(&level).unwrap(), initial);

    let run = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .arg("--package-game")
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    check();
    let previous = fs::read(&level).unwrap();
    let job = app.start_game_package(&out, Some(player())).unwrap();
    wait(&app, job);
    assert_eq!(fs::read(&level).unwrap(), previous);
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.starts_with("game_pkg_ok"),
        "{}",
        app.mode_status
    );
    check();
    assert_ne!(fs::read(&level).unwrap(), previous);
}
