//! Save the final set of studio documents. A stale payload is not an additional edit.
use crate::scratch;

use daw::project::Project;
use desktop_studio::{
    DesktopStudioApp as App, StudioDoc, StudioSessionData,
    daw_workspace::samples_to_time,
    eda_board_doc::EdaBoardDocument,
    modes_ui::ModeUiAction,
    project_docs::{self, audio_daw, eda_board},
    studio_shell::{ImageDocument, ImageLayer, StudioId},
    win32_host::HostEvent,
};
use raster::{
    layer::BlendMode,
    tile::{TILE_PIXEL_COUNT, Tile},
};
use std::{fs, path::PathBuf, process::Command, time::Instant};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "project-budget"))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn song(seconds: i64) -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    let frames = seconds * 48_000;
    ws.set_duration(samples_to_time(frames).unwrap()).unwrap();
    ws.record_audio_take(
        "take",
        samples_to_time(0).unwrap(),
        &vec![[54, -97]; frames as usize],
    )
    .unwrap();
    app
}

#[test]
fn replacing_at_the_document_and_byte_limits_counts_only_the_result() {
    let mut app = song(9);
    let mut session = app.capture_project().unwrap();
    let old = session.studio_doc(audio_daw::DOC_KEY).unwrap().len();
    assert!(old > 3 << 20);
    app.close_daw_workspace().unwrap();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    assert!(audio_daw::capture(&app).unwrap().is_none());
    // EDA is captured before Audio. The incoming board replaces the old song
    // across distinct keys. No intermediate 65th document should be counted.
    for i in 0..63 {
        session
            .set_studio_doc(&format!("vendor_{i}"), "z".into())
            .unwrap();
    }
    assert_eq!(session.studio_docs().count(), 64);
    let mut full_bytes = session.clone();
    full_bytes.remove_studio_doc("vendor_1").unwrap();
    full_bytes
        .set_studio_doc("vendor_0", "z".repeat((8 << 20) - old - 61))
        .unwrap();
    assert_eq!(
        full_bytes
            .studio_docs()
            .map(|(_, v)| v.len())
            .sum::<usize>(),
        8 << 20
    );
    for mut data in [session, full_bytes] {
        let count = data.studio_docs().count();
        let original_size = data.studio_doc("vendor_0").unwrap().len();
        project_docs::capture_all(&app, &mut data).unwrap();
        assert_eq!(data.studio_docs().count(), count);
        assert_eq!(data.studio_doc("vendor_0").unwrap().len(), original_size);
        assert!(data.studio_doc(audio_daw::DOC_KEY).is_none());
        assert!(data.studio_doc(eda_board::DOC_KEY).is_some());
        let mut reopened = App::new_cpu_preview();
        reopened.apply_session(&data).unwrap();
        assert_eq!(reopened.eda_board_doc(), app.eda_board_doc());
        assert!(reopened.daw_workspace().is_none());
    }
}

#[test]
fn late_capture_failure_leaves_the_callers_snapshot_and_saved_bytes_untouched() {
    let dir = Folder::new();
    let path = dir.0.join("song.bssession");
    let mut app = song(9);
    let start = Instant::now();
    let mut prior = app.capture_project().unwrap();
    let capture = start.elapsed();
    app.save_project_as(&path).unwrap();
    let start = Instant::now();
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    eprintln!(
        "9 s song capture {capture:?}, clean comparison {:?}",
        start.elapsed()
    );
    let bytes = fs::read(&path).unwrap();
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&path).unwrap();
    assert_eq!(
        cold.daw_workspace().unwrap().save_daw_bytes().unwrap(),
        app.daw_workspace().unwrap().save_daw_bytes().unwrap()
    );
    let ws = app.daw_workspace_mut().unwrap();
    ws.record_audio_take(
        "more",
        samples_to_time(0).unwrap(),
        &vec![[88, -60]; 3 * 48_000],
    )
    .unwrap();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    let expected = prior.clone();
    let failure = project_docs::capture_all(&app, &mut prior).unwrap_err();
    assert!(failure.contains("embeddable limit"), "{failure}");
    assert!(
        prior == expected,
        "earlier managed keys changed before Audio failed"
    );
    let error = app.save_project().unwrap_err();
    assert!(error.contains("embeddable limit"), "{error}");
    assert!(fs::read(&path).unwrap() == bytes);
    assert!(app.dirty_documents().contains(&StudioDoc::Daw));
    assert!(app.dirty_documents().contains(&StudioDoc::Eda));
    assert_eq!(app.daw_workspace().unwrap().track_names(), ["take", "more"]);
    let mut long = song(12);
    let refused = dir.0.join("too-long.bssession");
    assert!(
        long.save_project_as(&refused)
            .unwrap_err()
            .contains("embeddable limit")
    );
    assert!(!refused.exists());
    assert!(long.project_is_dirty());
}

#[test]
fn hidden_offline_mix_rejects_an_incoming_song_before_any_state_changes() {
    let dir = Folder::new();
    let mix_path = dir.0.join("input.daw");
    let mut mix = Project::new(samples_to_time(64).unwrap()).unwrap();
    for name in ["KCK", "SNR", "BAS", "LED"] {
        mix.record(name, samples_to_time(0).unwrap(), &[[17, -42]; 24])
            .unwrap();
    }
    fs::write(&mix_path, mix.save().unwrap()).unwrap();
    let mut app = App::new_cpu_preview();
    let original = dir.0.join("before.bssession");
    app.save_project_as(&original).unwrap();
    app.select_studio(StudioId::Audio);
    app.open_mix(&mix_path).unwrap();
    app.select_studio(StudioId::Dcc);
    app.set_project_doc("extension", "unsaved".into()).unwrap();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    let dirty = app.dirty_documents();
    let snapshot = app.capture_project().unwrap();
    let mut incoming = song(1);
    incoming
        .set_project_doc("extension", "elsewhere".into())
        .unwrap();
    let path = dir.0.join("incoming.bssession");
    incoming.save_project_as(&path).unwrap();
    let data = StudioSessionData::load_from_path(&path).unwrap();
    for direct in [true, false] {
        let error = if direct {
            app.apply_session(&data).unwrap_err()
        } else {
            app.load_session_from_path(&path).unwrap_err()
        };
        assert!(error.contains("Offline Mix"), "{error}");
        assert!(app.capture_project().unwrap() == snapshot);
        assert_eq!(app.project_path(), Some(original.clone()));
        assert_eq!(app.dirty_documents(), dirty);
        assert_eq!(app.active_studio, StudioId::Dcc);
        assert!(app.daw_workspace().is_none());
    }
    app.select_studio(StudioId::Audio);
    app.execute_mode_ui_action(ModeUiAction::AudioCloseMix)
        .unwrap();
    app.load_session_from_path(&path).unwrap();
    assert_eq!(app.daw_workspace().unwrap().track_names(), ["take"]);
    assert_eq!(app.project_doc("extension").as_deref(), Some("elsewhere"));
}

const DRAFT: &str = "graph_new\ngraph_add image.solid 0 0 0.125";

#[test]
fn quicksave_and_confirmed_overwrite_keep_the_same_graph_draft_as_explicit_save() {
    const CHILD: &str = "FORGE_TEST_DRAFT_QUICKSAVE";
    let Some(root) = std::env::var_os(CHILD) else {
        let dir = Folder::new();
        let result = Command::new(std::env::current_exe().unwrap())
            .env(CHILD, &dir.0)
            .env("FORGE_SCRATCH_DIR", &dir.0)
            .arg("--exact")
            .arg(crate::child_test::exact(
                module_path!(),
                "quicksave_and_confirmed_overwrite_keep_the_same_graph_draft_as_explicit_save",
            ))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(dir.0.join("confirmed.bssession").is_file());
        return;
    };
    let root = PathBuf::from(root);
    let mut app = App::new_cpu_preview();
    app.set_project_doc("extension", "keep".into()).unwrap();
    app.run_script_text(DRAFT).unwrap();
    let explicit = root.join("explicit.bssession");
    app.save_session_to_path(&explicit).unwrap();
    let bytes = fs::read(&explicit).unwrap();
    app.handle_event(HostEvent::QuickSaveSession).unwrap();
    let quick = root.join("studio_quicksave.bssession");
    assert_eq!(
        app.project_path().as_deref(),
        Some(quick.as_path()),
        "{}",
        app.mode_status
    );
    assert!(fs::read(&quick).unwrap() == bytes);
    app.handle_event(HostEvent::QuickSaveSession).unwrap();
    assert!(
        app.mode_status.contains("Saved project"),
        "{}",
        app.mode_status
    );
    assert!(fs::read(&quick).unwrap() == bytes);
    let confirmed = root.join("confirmed.bssession");
    fs::write(&confirmed, b"foreign").unwrap();
    app.handle_event(HostEvent::SaveProjectAs).unwrap();
    // The named-project prompt starts with the current path, including after F6.
    assert_eq!(app.project_prompt().unwrap().1, quick.to_str().unwrap());
    for _ in quick.to_str().unwrap().chars() {
        app.handle_event(HostEvent::TextBackspace).unwrap();
    }
    assert_eq!(app.project_prompt().unwrap().1, "");
    for c in confirmed.to_str().unwrap().chars() {
        app.handle_event(HostEvent::TextChar(c)).unwrap();
    }
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_confirming_overwrite());
    assert_eq!(fs::read(&confirmed).unwrap(), b"foreign");
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert_eq!(app.project_path().as_deref(), Some(confirmed.as_path()));
    assert!(fs::read(&confirmed).unwrap() == bytes);
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&confirmed).unwrap();
    assert!(cold.capture_project().unwrap_err().contains("draft"));
    assert_eq!(
        cold.run_script_text("query graph").unwrap().queries,
        app.run_script_text("query graph").unwrap().queries
    );
}

#[test]
fn a_real_oversized_glb_is_reported_and_remains_unsaved() {
    let dir = Folder::new();
    let path = dir.0.join("large.glb");
    let mut glb = live_link::export_glb_bytes(
        "triangle",
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.2, 0.3, 0.4]; 3],
        &[[0, 1, 2]],
    )
    .unwrap();
    // The GLB format permits additional, unrecognized chunks. Include one
    // whose authored bytes alone would exceed the embedded base64 budget.
    let bytes = 6_u32 << 20;
    glb.extend(bytes.to_le_bytes());
    glb.extend(b"DATA");
    glb.resize(glb.len() + bytes as usize, 0x5a);
    let len = glb.len() as u32;
    glb[8..12].copy_from_slice(&len.to_le_bytes());
    live_link::import_glb_mesh_bytes(&glb).unwrap();
    fs::write(&path, &glb).unwrap();
    let mut app = App::new_cpu_preview();
    app.load_glb_from_path(&path).unwrap();
    let explicit = dir.0.join("strict.bssession");
    assert!(
        app.save_session_to_path(&explicit)
            .unwrap_err()
            .contains("large.glb was not saved")
    );
    assert!(!explicit.exists());
    let saved = app
        .save_project_as(&dir.0.join("partial.bssession"))
        .unwrap();
    assert!(
        app.mode_status.contains("large.glb was not saved"),
        "{}",
        app.mode_status
    );
    assert!(app.dirty_documents().contains(&StudioDoc::ImportedMesh));
    let reopened = StudioSessionData::load_from_path(&saved).unwrap();
    assert!(reopened.studio_doc("imported_mesh").is_none());
    assert!(fs::read(&path).unwrap() == glb);
}

#[test]
fn incompressible_image_layers_cannot_replace_the_last_good_save() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    let path = app.save_project_as(&dir.0.join("image.bssession")).unwrap();
    let old = fs::read(&path).unwrap();
    let mut layers = Vec::new();
    for index in 0..7 {
        let mut layer = ImageLayer::new(format!("Noisy {index}"), BlendMode::Normal, 1.0).unwrap();
        let pixels = (0..TILE_PIXEL_COUNT)
            .map(|i| {
                let value = (i + index * TILE_PIXEL_COUNT) as f32 / (7 * TILE_PIXEL_COUNT) as f32;
                [value, 0.75, 1.0 - value, 1.0]
            })
            .collect();
        layer
            .tiles
            .write_tile(0, 0, Tile::from_pixels(pixels).unwrap());
        layers.push(layer);
    }
    app.workspace.interactive.image_doc =
        Some(ImageDocument::from_restored_parts(256, 256, layers, 0).unwrap());
    let error = app.save_project().unwrap_err();
    assert!(
        error.contains("image_doc") && error.contains("exceed"),
        "{error}"
    );
    assert!(app.dirty_documents().contains(&StudioDoc::ImageDoc));
    assert_eq!(
        app.workspace
            .interactive
            .image_doc
            .as_ref()
            .unwrap()
            .layer_count(),
        7
    );
    assert!(fs::read(path).unwrap() == old);
}
