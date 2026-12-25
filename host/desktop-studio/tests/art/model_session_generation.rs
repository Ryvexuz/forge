//! In-place project replacement and legacy settings imports have distinct model semantics.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData, modes_ui::ModeUiAction as Action,
    project_docs::artifact_index, studio_shell::StudioId, win32_host::HostEvent,
};
use std::{fs, path::PathBuf};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "model-session-generation",
        ))
    }

    fn artwork(&self) -> PathBuf {
        let mut other = App::new_cpu_preview();
        other.select_studio(StudioId::ImageTexture);
        other
            .execute_mode_ui_action(Action::ImageApplyProcGraph)
            .unwrap();
        let data = other.capture_project().unwrap();
        assert!(!data.is_settings_only());
        assert!(!data.to_text().contains("schema=model_scene_v1"));
        other
            .save_project_as(&self.0.join("art.bssession"))
            .unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn edited() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_set floors 2")
        .unwrap();
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("schema=model_scene_v1")
    );
    app
}

#[test]
fn loading_artwork_without_geometry_drops_the_saved_scene_and_history() {
    let folder = Folder::new();
    let other = folder.artwork();
    let mut app = edited();
    let saved = app
        .save_project_as(&folder.0.join("building.bssession"))
        .unwrap();
    let original = fs::read(&saved).unwrap();
    app.load_session_from_path(&other).unwrap();
    assert!(
        !app.capture_project()
            .unwrap()
            .to_text()
            .contains("schema=model_scene_v1")
    );
    app.select_studio(StudioId::Dcc);
    let error = app.run_script_text("model_show").unwrap_err();
    assert!(error.contains("no model to show"), "{error}");
    app.save_project().unwrap();
    assert!(
        !fs::read_to_string(&other)
            .unwrap()
            .contains("schema=model_scene_v1")
    );
    assert_eq!(fs::read(&saved).unwrap(), original);
    app.load_session_from_path(&saved).unwrap();
    assert_eq!(
        app.run_script_text("query model").unwrap().queries[0].1,
        "triangles=24 undo=1 redo=0"
    );
}

#[test]
fn loading_artwork_refuses_to_discard_unsaved_geometry() {
    let folder = Folder::new();
    let other = folder.artwork();
    let mut app = edited();
    let saved = app
        .save_project_as(&folder.0.join("building.bssession"))
        .unwrap();
    app.run_script_text("model_set floors 1").unwrap();
    let before = app.capture_project().unwrap().to_text();
    let error = app
        .load_session_from_path(&other)
        .expect_err("unsaved model");
    assert!(error.contains("Save your model"), "{error}");
    assert_eq!(app.project_path(), Some(saved));
    assert_eq!(app.capture_project().unwrap().to_text(), before);
    app.run_script_text("model_undo").unwrap();
    assert_eq!(
        app.run_script_text("query model").unwrap().queries[0].1,
        "triangles=24 undo=1 redo=1"
    );
}

#[test]
fn hidden_unsaved_geometry_blocks_same_path_quick_script_and_direct_install() {
    let folder = Folder::new();
    let other = folder.artwork();
    let mut app = App::new_cpu_preview();
    let artwork = app.load_session_from_path(&other).unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_set floors 2\nmodel_hide")
        .unwrap();
    let before = app.capture_project().unwrap();
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert!(
        app.mode_status.contains("Save your model"),
        "{}",
        app.mode_status
    );
    for error in [
        app.run_script_text(&format!("load_session \"{}\"", other.display()))
            .unwrap_err(),
        app.apply_session(&artwork).unwrap_err(),
    ] {
        assert!(error.contains("Save your model"), "{error}");
    }
    assert_eq!(app.capture_project().unwrap(), before);
    assert!(app.unsaved_documents().contains(&"Model"));
    app.run_script_text("model_show\nmodel_undo").unwrap();
    assert_eq!(
        app.run_script_text("query model").unwrap().queries[0].1,
        "triangles=36 undo=0 redo=1"
    );
}

#[test]
fn late_validation_failure_preserves_a_separately_saved_hidden_model() {
    let folder = Folder::new();
    let artwork = StudioSessionData::load_from_path(&folder.artwork()).unwrap();
    let mut damaged = artwork.clone();
    damaged
        .set_studio_doc(artifact_index::DOC_KEY, "{}".into())
        .unwrap();
    let mut app = edited();
    let path = folder.0.join("building.model");
    app.run_script_text(&format!("model_save {}\nmodel_hide", path.display()))
        .unwrap();
    let original = fs::read(&path).unwrap();
    let before = app.capture_project().unwrap();
    let error = app.apply_session(&damaged).unwrap_err();
    assert!(error.contains("artifact_index"), "{error}");
    assert_eq!(app.capture_project().unwrap(), before);
    assert!(!app.unsaved_documents().contains(&"Model"));
    app.apply_session(&artwork).unwrap();
    assert!(
        !app.capture_project()
            .unwrap()
            .to_text()
            .contains("schema=model_scene_v1")
    );
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn a_settings_import_keeps_the_unsaved_model_and_its_undo_stack() {
    let mut app = edited();
    let settings = App::new_cpu_preview().capture_session();
    assert!(settings.is_settings_only());
    app.apply_session(&settings).unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_show\nmodel_undo").unwrap();
    assert_eq!(
        app.run_script_text("query model").unwrap().queries[0].1,
        "triangles=36 undo=0 redo=1"
    );
    assert!(app.run_script_text("model_new").is_err());
}
