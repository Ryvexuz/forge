//! Run the writer and each cold reader in isolated Studio processes, including
//! their scratch path, material library and undo state.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData as Data,
    asset_gen::{AssetGenProfileStore, PROFILES_STUDIO_DOC_KEY, ProviderProfile},
    eda_board_doc::EdaBoardDocument,
    modes_ui::ModeUiAction,
    project_docs::{
        PROJECT_DOC_KEYS,
        artifact_index::{self, ArtifactIndex},
    },
    session::recovery::Recovery,
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const NAMED: &str = "full.bssession";
const QUICK: &str = "studio_quicksave.bssession";
const FATAL: &str = "studio-untitled.bssession.recovery-001.bssession";
const SCHEDULED: &str = "full.bssession.recovery-001.bssession";
const UNKNOWN: &str = "raw extension\nΓραφή\ndocs_end\n";
const DRAFT: &str = "graph_new\ngraph_add image.solid 0 0 0.125";

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mixed_projects_survive_cold_opens() {
    if let Ok(phase) = std::env::var("FORGE_MIXED_TEST_PHASE") {
        let root = std::env::current_dir().unwrap();
        match phase.as_str() {
            "author" => author(&root),
            "read" => read_projects(&root),
            "draft" => read_draft(&root),
            "legacy" => legacy_and_level(&root),
            _ => panic!("unexpected test phase {phase}"),
        }
        fs::write(
            root.join(format!("{phase}.done")),
            std::process::id().to_string(),
        )
        .unwrap();
        return;
    }
    let root = Folder(
        scratch::create_dir(std::env::temp_dir(), "mixed sessions")
            .canonical()
            .unwrap(),
    );
    // Any contact remains in the listening socket's pending queue, even if
    // a client has already closed. Loading the portable profile must be inert.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    for phase in ["author", "read", "draft", "legacy"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .current_dir(&root.0)
            .env("FORGE_MIXED_TEST_PHASE", phase)
            .env(
                "FORGE_MIXED_TEST_ADDR",
                listener.local_addr().unwrap().to_string(),
            )
            .env("FORGE_SCRATCH_DIR", &root.0)
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), "mixed_projects_survive_cold_opens"),
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{phase}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            root.0.join(format!("{phase}.done")).is_file(),
            "{phase} did not run"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "unexpected contact in {phase}"
        );
    }
}

fn profiles() -> AssetGenProfileStore {
    AssetGenProfileStore {
        providers: vec![
            ProviderProfile::offline(),
            ProviderProfile::diffusers_http(
                "portable",
                "Untrusted",
                format!("http://{}", std::env::var("FORGE_MIXED_TEST_ADDR").unwrap()),
            ),
        ],
        ..AssetGenProfileStore::offline_default()
    }
}

fn author(root: &Path) {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ModeUiAction::ImageApplyProcGraph)
        .unwrap();
    app.save_session_to_path(&root.join("art.bssession"))
        .unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_set floors 3\nmodel_hide")
        .unwrap();
    app.save_session_to_path(&root.join("model.bssession"))
        .unwrap();

    let files = root.join("core/demo/src");
    fs::create_dir_all(&files).unwrap();
    fs::write(
        root.join("core/demo/Cargo.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::write(files.join("lib.rs"), "pub fn example() {}\n").unwrap();
    let state = &mut app.workspace.interactive;
    state
        .ensure_image_doc(128, 128)
        .unwrap()
        .fill_layer_srgb(0, [32, 66, 108, 255])
        .unwrap();
    state.cad.solid_kind_idx = 2;
    state.cad.dims_m = [0.24, 0.16, 0.09];
    state.cad.fillet_r_m = 0.011;
    state.sim.adjust_load(17.);
    assert_eq!(state.dev.scan_workspace(root).unwrap(), 1);
    state.dev.toggle_editing();
    state.eda.toggle_layer();
    state.audio.bpm = 112.5;
    state.audio.toggle_step(0, 1);
    state.audio.toggle_track_mute(2);
    state.geo.cycle_preset();
    state.geo.adjust_elevation(11.);
    state.geo.seed = 135_786;
    state.media.clips[0].name = "opening_take".into();
    state.media.scrub_to(0.375);
    app.dcc_stage_toggle_foot_ik().unwrap();
    app.dcc_stage_scrub_pose(0.42).unwrap();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    app.select_studio(StudioId::Audio);
    let song = app.open_daw_workspace().unwrap();
    song.set_bpm(129.25).unwrap();
    song.record_audio_take("vocal", timeline::time::Time(0), &[[120, -376]; 4800])
        .unwrap();
    fs::write(root.join("authored.daw"), song.save_daw_bytes().unwrap()).unwrap();
    // The full-screen DAW captures keyboard input. Return to the project
    // shortcuts with the song still open, as in the DAW reload workflow.
    app.select_studio(StudioId::Dcc);
    assert!(app.daw_workspace().is_some());
    let mut index = ArtifactIndex::new();
    index
        .insert_file(root, "asset://audio/master", "authored.daw")
        .unwrap();
    app.set_artifact_index(index).unwrap();
    app.set_project_doc("unmanaged", UNKNOWN.into()).unwrap();
    app.apply_asset_gen_profiles(profiles()).unwrap();
    let expected = app.capture_project().unwrap();
    for key in PROJECT_DOC_KEYS
        .iter()
        .copied()
        .chain([PROFILES_STUDIO_DOC_KEY, "unmanaged"])
    {
        assert!(expected.studio_doc(key).is_some(), "missing {key}");
    }
    assert_eq!(expected.studio_docs().count(), PROJECT_DOC_KEYS.len() + 2);
    assert!(expected.to_text().contains("BSSESSION 4\n"));
    assert!(app.project_path().is_none());
    let dirty = app.dirty_documents();
    let message = app.recover_before_fatal(None, "renderer stopped".into());
    assert!(message.contains(FATAL), "{message}");
    assert!(app.project_path().is_none());
    assert_eq!(app.dirty_documents(), dirty);
    compare(&expected, &Data::load_from_path(&root.join(FATAL)).unwrap());
    app.handle_event(HostEvent::QuickSaveSession).unwrap();
    assert_eq!(
        app.project_path().as_deref(),
        Some(root.join(QUICK).as_path()),
        "{}",
        app.mode_status
    );
    app.save_project_as(&root.join(NAMED)).unwrap();
    app.save_project().unwrap();
    for file in [QUICK, NAMED] {
        compare(&expected, &Data::load_from_path(&root.join(file)).unwrap());
    }
    let mut recovery = Recovery::new(&root.join(NAMED));
    let now = Instant::now();
    recovery.update(&app, now, false).unwrap();
    assert!(recovery.path().is_none());
    recovery.update(&app, now, true).unwrap();
    assert_eq!(recovery.path(), Some(root.join(SCHEDULED).as_path()));
    app.run_script_text(DRAFT).unwrap();
    app.workspace.interactive.geo.seed += 1;
    let dirty = app.dirty_documents();
    recovery
        .update(&app, now + Duration::from_millis(100), true)
        .unwrap();
    compare(
        &expected,
        &Data::load_from_path(&root.join(SCHEDULED)).unwrap(),
    );
    recovery
        .update(&app, now + Duration::from_secs(3), false)
        .unwrap();
    let scheduled = Data::load_from_path(&root.join(SCHEDULED)).unwrap();
    assert!(scheduled.to_text().contains("BSSESSION 5\n"));
    app.save_session_to_path(&root.join("strict.bssession"))
        .unwrap();
    compare(
        &scheduled,
        &Data::load_from_path(&root.join("strict.bssession")).unwrap(),
    );
    assert_eq!(app.dirty_documents(), dirty);
    compare(&expected, &Data::load_from_path(&root.join(NAMED)).unwrap());
}

fn compare(expected: &Data, actual: &Data) {
    assert_eq!(actual.studio_docs().count(), expected.studio_docs().count());
    for (key, text) in expected.studio_docs() {
        assert!(
            actual.studio_doc(key) == Some(text),
            "document {key} drifted"
        );
    }
    assert!(
        expected == actual,
        "base settings, material, model or draft drifted"
    );
}

fn read_projects(root: &Path) {
    let original = fs::read(root.join(NAMED)).unwrap();
    let expected = Data::load_from_path(&root.join(NAMED)).unwrap();
    for file in [FATAL, QUICK, NAMED] {
        let mut app = App::new_cpu_preview();
        assert_eq!(
            app.open_project_checked(&root.join(file)).unwrap().intact,
            1
        );
        assert_eq!(app.asset_gen_profiles(), &profiles());
        assert_eq!(app.project_doc("unmanaged").as_deref(), Some(UNKNOWN));
        assert!(
            app.daw_workspace_mut().unwrap().save_daw_bytes().unwrap()
                == fs::read(root.join("authored.daw")).unwrap()
        );
        assert_eq!(app.workspace.interactive.geo.seed, 135_786);
        assert_eq!(
            app.workspace.interactive.media.clips[0].name,
            "opening_take"
        );
        compare(&expected, &app.capture_project().unwrap());
        app.workspace.interactive.geo.seed += 3;
        app.handle_event(HostEvent::QuickLoadSession).unwrap();
        assert!(app.mode_status.contains("F7"), "{}", app.mode_status);
        compare(&expected, &app.capture_project().unwrap());
    }
    // Damage the last typed member and regenerate a valid envelope. This
    // must run all earlier preparations, not fail on an outer checksum.
    let mut corrupt = expected.clone();
    corrupt
        .set_studio_doc(artifact_index::DOC_KEY, "{}".into())
        .unwrap();
    let path = root.join("corrupt.bssession");
    fs::write(&path, corrupt.to_text()).unwrap();
    assert!(Data::load_from_path(&path).is_ok());
    let mut app = App::new_cpu_preview();
    app.open_project(&root.join(NAMED)).unwrap();
    app.workspace.interactive.geo.seed = 999;
    app.daw_workspace_mut().unwrap().set_bpm(88.).unwrap();
    let before = app.capture_project().unwrap();
    let dirty = app.dirty_documents();
    let error = app.load_session_from_path(&path).unwrap_err();
    assert!(error.contains("artifact_index"), "{error}");
    compare(&before, &app.capture_project().unwrap());
    assert_eq!(app.project_path(), Some(root.join(NAMED)));
    assert_eq!(app.dirty_documents(), dirty);
    assert!(fs::read(root.join(NAMED)).unwrap() == original);
}

fn read_draft(root: &Path) {
    let mut app = App::new_cpu_preview();
    let data = app.load_session_from_path(&root.join(SCHEDULED)).unwrap();
    assert_eq!(app.workspace.interactive.geo.seed, 135_787);
    assert!(app.capture_project().unwrap_err().contains("draft"));
    assert_eq!(app.asset_gen_profiles(), &profiles());
    let path = root.join("draft-copy.bssession");
    app.save_project_as(&path).unwrap();
    compare(&data, &Data::load_from_path(&path).unwrap());
}

fn legacy_and_level(root: &Path) {
    fs::write(
        root.join("settings.bssession"),
        "BSSESSION 1\nstudio=0\naudio_bpm=152\n",
    )
    .unwrap();
    for (file, version) in [
        ("settings.bssession", 1),
        ("art.bssession", 2),
        ("model.bssession", 4),
    ] {
        let mut app = App::new_cpu_preview();
        let path = root.join(file);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with(&format!("BSSESSION {version}\n"))
        );
        let data = app.load_session_from_path(&path).unwrap();
        let captured = app.capture_project().unwrap();
        if version == 1 {
            // A v1 settings file has no typed documents. Its non-default
            // legacy song and elevation become typed records on project save.
            assert_eq!(app.workspace.interactive.audio.bpm, 152.);
            assert_eq!(app.workspace.interactive.geo.elevation_scale, 18.);
            compare(&data, &app.capture_session());
            assert_eq!(
                captured.studio_docs().map(|(k, _)| k).collect::<Vec<_>>(),
                ["audio_daw", "geo_scene"]
            );
            let next = root.join("upgraded.bssession");
            app.save_project_as(&next).unwrap();
            let mut cold = App::new_cpu_preview();
            compare(&captured, &cold.load_session_from_path(&next).unwrap());
            compare(&captured, &cold.capture_project().unwrap());
            assert_eq!(cold.workspace.interactive.audio.bpm, 152.);
            assert_eq!(cold.workspace.interactive.geo.elevation_scale, 18.);
        } else {
            compare(&data, &captured);
        }
    }
    let mut app = App::new_cpu_preview();
    app.place_entity_at_norm(0.5, 0.5, live_link::level::LevelEntityKind::Crystal)
        .unwrap();
    app.save_project_as(&root.join("separate.bssession"))
        .unwrap();
    assert!(app.unsaved_documents().contains(&"Terrain level"));
    let path = root.join("separate.bslevel");
    assert!(!path.exists());
    app.export_level_to_path(&path).unwrap();
    assert!(!app.unsaved_documents().contains(&"Terrain level"));
    live_link::PlayableLevel::load_from_path(&path).unwrap();
}
