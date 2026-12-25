//! Recovery must capture the same live inputs as Save, without changing dirty state.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    daw_workspace::samples_to_time,
    eda_board_doc::EdaBoardDocument,
    project_docs::{self, artifact_index::ArtifactIndex},
    session::recovery::Recovery,
    studio_shell::StudioId,
};
use std::{fs, path::PathBuf};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "checkpoint-docs"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const DRAFT: &str = "graph_new\ngraph_add image.solid 0 0 0.125";

#[test]
fn draft_recovers_unsaved_board_take_editor_model_and_artifacts_together() {
    let dir = Folder::new();
    let root = &dir.0;
    let project = root.join("work.bssession");
    let src = root.join("core/demo/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        root.join("core/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let input = src.join("lib.rs");
    fs::write(&input, "pub fn example() {}\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.set_project_doc("extension", "keep me".into()).unwrap();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap().set_bpm(93.0).unwrap();
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    // Reload to ensure the cached documents contain an older board and song.
    let mut app = App::new_cpu_preview();
    app.load_session_from_path(&project).unwrap();
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&app).unwrap();
    app.eda_board_doc_mut()
        .unwrap()
        .move_placement("R1", 46.0, 27.0)
        .unwrap();
    let song = app.daw_workspace_mut().unwrap();
    song.set_bpm(132.25).unwrap();
    song.record_audio_take(
        "unsaved",
        samples_to_time(0).unwrap(),
        &[[124, -578]; 4_800],
    )
    .unwrap();
    let song_bytes = song.save_daw_bytes().unwrap();
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(dev.scan_workspace(root).unwrap(), 1);
    dev.toggle_editing();
    dev.insert_char('/');
    assert!(dev.dirty);
    let edits = dev.edit_lines.clone();
    let mut index = ArtifactIndex::new();
    fs::write(root.join("sound.wav"), b"indexed file").unwrap();
    index
        .insert_file(root, "asset://audio/test", "sound.wav")
        .unwrap();
    app.set_artifact_index(index.clone()).unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_set floors 3")
        .unwrap();
    app.run_script_text(DRAFT).unwrap();
    let dirty = app.dirty_documents();
    assert!(!dirty.is_empty());
    let draft = app.run_script_text("query graph").unwrap().queries[0]
        .1
        .clone();
    let model = app.run_script_text("query model").unwrap().queries[0]
        .1
        .clone();

    recovery.checkpoint(&app).unwrap();
    let checkpoint = recovery.path().unwrap();
    assert_eq!(app.dirty_documents(), dirty);
    assert_eq!(app.project_path().as_deref(), Some(project.as_path()));
    assert!(
        app.capture_project().is_err(),
        "draft was assigned or discarded"
    );
    assert_eq!(fs::read(&project).unwrap(), original);
    assert_eq!(fs::read_to_string(input).unwrap(), "pub fn example() {}\n");
    let saved = root.join("explicit.bssession");
    app.save_session_to_path(&saved).unwrap();
    drop(app);

    let mut reopened = App::new_cpu_preview();
    let data = reopened.load_session_from_path(checkpoint).unwrap();
    assert_eq!(
        reopened
            .eda_board_doc()
            .unwrap()
            .placement("R1")
            .unwrap()
            .y_mm,
        27.0
    );
    assert_eq!(
        reopened.daw_workspace().unwrap().save_daw_bytes().unwrap(),
        song_bytes
    );
    assert!(reopened.workspace.interactive.dev.dirty);
    assert_eq!(reopened.workspace.interactive.dev.edit_lines, edits);
    assert_eq!(reopened.artifact_index().unwrap(), index);
    assert_eq!(data.studio_doc("extension"), Some("keep me"));
    assert_eq!(
        reopened.run_script_text("query graph").unwrap().queries[0].1,
        draft
    );
    assert_eq!(
        reopened.run_script_text("query model").unwrap().queries[0].1,
        model
    );
    assert!(
        fs::read(&saved).unwrap() == fs::read(checkpoint).unwrap(),
        "checkpoint differs from an explicit save of the same live state"
    );
}

#[test]
fn clearing_a_saved_document_does_not_resurrect_it_beside_a_draft() {
    let dir = Folder::new();
    let project = dir.0.join("clear.bssession");
    let mut app = App::new_cpu_preview();
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().unwrap(),
    ));
    app.save_project_as(&project).unwrap();
    let key = project_docs::eda_board::DOC_KEY;
    assert!(app.project_doc(key).is_some());
    app.set_eda_board_doc(None);
    app.run_script_text(DRAFT).unwrap();
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&app).unwrap();
    let mut reopened = App::new_cpu_preview();
    let data = reopened
        .load_session_from_path(recovery.path().unwrap())
        .unwrap();
    assert!(data.studio_doc(key).is_none());
    assert!(reopened.eda_board_doc().is_none());
}

#[test]
fn rejected_material_and_over_budget_song_preserve_the_last_good_copy() {
    let dir = Folder::new();
    let project = dir.0.join("bounded.bssession");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap().set_bpm(100.0).unwrap();
    app.run_script_text(DRAFT).unwrap();
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&app).unwrap();
    let checkpoint = recovery.path().unwrap().to_owned();
    let good = fs::read(&checkpoint).unwrap();
    let before = app.workspace.interactive.paint.pixels[0];
    app.workspace.interactive.paint.pixels[0][0] ^= 1;
    let err = recovery.checkpoint(&app).unwrap_err();
    assert!(err.contains("source"), "{err}");
    assert!(fs::read(&checkpoint).unwrap() == good);
    app.workspace.interactive.paint.pixels[0] = before;
    let frames = vec![[123, -456]; 12 * 48_000];
    app.daw_workspace_mut()
        .unwrap()
        .set_duration(samples_to_time(frames.len() as i64).unwrap())
        .unwrap();
    app.daw_workspace_mut()
        .unwrap()
        .record_audio_take("long", samples_to_time(0).unwrap(), &frames)
        .unwrap();
    let err = recovery.checkpoint(&app).unwrap_err();
    assert!(err.contains("exceeds embeddable limit"), "{err}");
    assert_eq!(recovery.path(), Some(checkpoint.as_path()));
    assert!(fs::read(&checkpoint).unwrap() == good);
    assert!(!project.exists());
    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&checkpoint).unwrap();
    assert_eq!(reopened.daw_workspace().unwrap().bpm(), 100.0);
    assert_eq!(app.daw_workspace().unwrap().track_names(), ["long"]);
    app.daw_workspace_mut()
        .unwrap()
        .remove_take("long")
        .unwrap();
    app.daw_workspace_mut().unwrap().set_bpm(136.0).unwrap();
    recovery.checkpoint(&app).unwrap();
    assert!(fs::read(&checkpoint).unwrap() != good);
    let mut after_retry = App::new_cpu_preview();
    after_retry.load_session_from_path(&checkpoint).unwrap();
    assert_eq!(after_retry.daw_workspace().unwrap().bpm(), 136.0);
}

#[cfg(unix)]
#[test]
fn unwritable_folder_keeps_good_copy_until_retry() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.run_script_text(DRAFT).unwrap();
    let mut recovery = Recovery::new(&dir.0.join("project.bssession"));
    recovery.checkpoint(&app).unwrap();
    let path = recovery.path().unwrap().to_owned();
    let good = fs::read(&path).unwrap();
    app.run_script_text("graph_set 0 value 0.875").unwrap();
    // Also hold the checkpoint lock: a privileged user may bypass the directory
    // mode, but still must not commit over a busy recovery slot.
    let held = fs::File::open(&path).unwrap();
    held.try_lock().unwrap();
    let permissions = fs::metadata(&dir.0).unwrap().permissions();
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o500)).unwrap();
    let result = recovery.checkpoint(&app);
    fs::set_permissions(&dir.0, permissions).unwrap();
    drop(held);
    let error = result.unwrap_err();
    assert!(
        error.contains("stage session") || error.contains("project busy"),
        "{error}"
    );
    assert_eq!(fs::read(&path).unwrap(), good);
    recovery.checkpoint(&app).unwrap();
    assert!(
        desktop_studio::StudioSessionData::load_from_path(&path)
            .unwrap()
            .to_text()
            .contains("0.875")
    );
}
