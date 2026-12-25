//! A worker can publish on a frame with no input, long after the last autosave.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData, background_actions::MeshFormat,
    modes_ui::ModeUiAction, project_docs::artifact_index, session::recovery::Recovery,
    studio_shell::StudioId, win32_host::HostEvent,
};
use editor_shell::hotkey::Chord;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "worker-checkpoint",
        ))
    }
    fn project(&self) -> PathBuf {
        self.0.join("scene.bssession")
    }
    fn named(&self) -> (App, Recovery) {
        let mut app = App::new_cpu_preview();
        app.save_project_as(&self.project()).unwrap();
        (app, Recovery::new(&self.project()))
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ready(app: &mut App, id: u64) {
    // Deliberately detach the worker. Recovery must observe the installed
    // document, independently of worker history and the panel.
    let info = app.bg_pool.take_job(id).unwrap().wait();
    assert!(info.completed && info.succeeded, "{info:?}");
}

fn import(app: &mut App, dir: &Path) {
    let path = dir.join("part.obj");
    fs::write(
        &path,
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n",
    )
    .unwrap();
    let job = app.start_mesh_import(MeshFormat::Obj, &path).unwrap();
    ready(app, job);
    app.step_and_render().unwrap();
    assert_eq!(app.mesh_import_job(), None);
    assert_eq!(app.dag().source_tri_count, 4);
    fs::remove_file(path).unwrap();
}

#[test]
fn worker_publication_is_coalesced_then_recovered_without_more_input() {
    let dir = Site::new();
    let (mut app, mut recovery) = dir.named();
    let original = fs::read(dir.project()).unwrap();
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    app.command_palette.type_text("geo_live_terrain");
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    app.command_palette.type_text("ridge");
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        app.mode_status.starts_with("Started live run "),
        "{}",
        app.mode_status
    );
    let id = app
        .mode_status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap();
    ready(&mut app, id);
    let now = Instant::now();
    recovery.update(&app, now, true).unwrap();
    let copy = recovery.path().unwrap().to_owned();
    let prior = fs::read(&copy).unwrap();
    assert!(app.artifact_index().unwrap().is_empty());
    app.step_and_render().unwrap();
    let index = app.artifact_index().unwrap();
    assert!(!index.is_empty());
    let dirty = app.dirty_documents();
    assert!(!dirty.is_empty());
    recovery
        .update(&app, now + Duration::from_millis(100), false)
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), prior);
    recovery
        .update(&app, now + Duration::from_secs(2), false)
        .unwrap();
    let mut reopened = App::new_cpu_preview();
    let data = reopened.load_session_from_path(&copy).unwrap();
    assert_eq!(
        data.studio_doc(artifact_index::DOC_KEY),
        app.project_doc(artifact_index::DOC_KEY).as_deref()
    );
    assert_eq!(reopened.artifact_index().unwrap(), index);
    assert!(reopened.check_project_artifacts().unwrap().is_clean());
    assert_eq!(app.dirty_documents(), dirty);
    assert_eq!(fs::read(dir.project()).unwrap(), original);
}

#[test]
fn close_prompt_protects_a_late_import_before_an_interruption() {
    const CHILD: &str = "STUDIO_WORKER_CHECKPOINT_CHILD";
    if let Some(project) = std::env::var_os(CHILD) {
        let project = PathBuf::from(project);
        let mut app = App::new_cpu_preview();
        app.load_session_from_path(&project).unwrap();
        let mut recovery = Recovery::new(&project);
        let now = Instant::now();
        recovery.update(&app, now, true).unwrap();
        import(&mut app, project.parent().unwrap());
        recovery
            .update(&app, now + Duration::from_millis(50), false)
            .unwrap();
        assert!(app.handle_event(HostEvent::Close).unwrap());
        app.step_and_render().unwrap();
        recovery
            .update(&app, now + Duration::from_millis(100), false)
            .unwrap();
        // Interrupt while the unsaved-work prompt is open. No destructors,
        // explicit Save, fatal rescue or extra user input can help us here.
        std::process::exit(73);
    }
    let dir = Site::new();
    App::new_cpu_preview()
        .save_project_as(&dir.project())
        .unwrap();
    let original = fs::read(dir.project()).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(
                module_path!(),
                "close_prompt_protects_a_late_import_before_an_interruption",
            ),
            "--nocapture",
        ])
        .env(CHILD, dir.project())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    assert_eq!(fs::read(dir.project()).unwrap(), original);
    let copy = dir.0.join("scene.bssession.recovery-001.bssession");
    let mut reopened = App::new_cpu_preview();
    let data = reopened.load_session_from_path(&copy).unwrap();
    assert!(data.studio_doc("imported_mesh").is_some());
    assert_eq!(reopened.dag().source_tri_count, 4);
}

#[test]
fn idle_update_observes_a_flushed_stroke_without_saving_half_a_stroke() {
    let dir = Site::new();
    let (mut app, mut recovery) = dir.named();
    app.select_studio(StudioId::ImageTexture);
    let now = Instant::now();
    recovery.update(&app, now, true).unwrap();
    let copy = recovery.path().unwrap().to_owned();
    let prior = fs::read(&copy).unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.25, v: 0.4 })
        .unwrap();
    assert!(app.workspace.interactive.paint.has_pending_commit());
    let due = now + Duration::from_secs(3);
    recovery.update(&app, due, false).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), prior);
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    app.step_and_render().unwrap();
    let dirty = app.dirty_documents();
    recovery.update(&app, due, false).unwrap();
    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&copy).unwrap();
    assert_eq!(reopened.workspace.interactive.paint.stroke_count, 1);
    assert_eq!(
        reopened.workspace.interactive.paint.pixels,
        app.workspace.interactive.paint.pixels
    );
    assert!(!dirty.is_empty());
    assert_eq!(app.dirty_documents(), dirty);
}

#[test]
fn idle_frames_skip_contested_storage_and_real_edits_retry_after_a_conflict() {
    let dir = Site::new();
    let (mut app, mut recovery) = dir.named();
    app.set_project_doc("extension", "old".into()).unwrap();
    let now = Instant::now();
    recovery.update(&app, now, true).unwrap();
    let path = recovery.path().unwrap().to_owned();
    let old = fs::read(&path).unwrap();
    // A real competing writer makes even a same-digest checkpoint fail.
    let foreign = fs::read(dir.project()).unwrap();
    assert_ne!(foreign, old);
    fs::write(&path, &foreign).unwrap();
    for second in [3, 6, 9] {
        app.mode_status = format!("frame {second}");
        app.step_and_render().unwrap();
        app.set_project_doc("extension", "old".into()).unwrap();
        assert!(app.remove_project_doc("absent").is_none());
        recovery
            .update(&app, now + Duration::from_secs(second), false)
            .unwrap();
    }
    app.set_project_doc("extension", "new".into()).unwrap();
    let due = now + Duration::from_secs(12);
    let err = recovery.update(&app, due, false).unwrap_err();
    assert!(err.contains("changed"), "{err}");
    assert_eq!(fs::read(&path).unwrap(), foreign);
    fs::write(&path, &old).unwrap();
    recovery
        .update(&app, due + Duration::from_millis(50), false)
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), old);
    recovery
        .update(&app, due + Duration::from_secs(2), false)
        .unwrap();
    let data = StudioSessionData::load_from_path(&path).unwrap();
    assert_eq!(data.studio_doc("extension"), Some("new"));
    assert!(app.project_is_dirty());
}

#[test]
fn same_path_replacement_invalidates_the_last_observed_revision() {
    let dir = Site::new();
    let (mut app, mut recovery) = dir.named();
    let now = Instant::now();
    recovery.update(&app, now, true).unwrap();
    let mut next = App::new_cpu_preview();
    next.set_project_doc("other", "incoming".into()).unwrap();
    let other = next
        .save_project_as(&dir.0.join("other.bssession"))
        .unwrap();
    fs::copy(&other, dir.project()).unwrap();
    app.load_session_from_path(&dir.project()).unwrap();
    recovery
        .update(&app, now + Duration::from_secs(3), false)
        .unwrap();
    let data = StudioSessionData::load_from_path(recovery.path().unwrap()).unwrap();
    assert_eq!(data.studio_doc("other"), Some("incoming"));
    assert!(!app.project_is_dirty());
}

#[test]
fn fatal_copy_reports_a_mesh_omission_and_keeps_the_previous_complete_checkpoint() {
    let dir = Site::new();
    let (mut app, mut recovery) = dir.named();
    import(&mut app, &dir.0);
    recovery.checkpoint(&app).unwrap();
    let complete = recovery.path().unwrap().to_owned();
    let preserved = fs::read(&complete).unwrap();
    // Fill the real document table so there is no slot for the mesh.
    for i in 0..64 {
        app.set_project_doc(&format!("note{i}"), "authored".into())
            .unwrap();
    }
    let message = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    assert!(message.contains("presentation failed"), "{message}");
    assert!(message.contains("part.obj was not saved"), "{message}");
    let partial = recovery.path().unwrap();
    assert_ne!(partial, complete);
    assert!(
        message.contains(&partial.display().to_string()),
        "{message}"
    );
    let recovered = StudioSessionData::load_from_path(partial).unwrap();
    assert_eq!(recovered.studio_doc("note63"), Some("authored"));
    assert!(recovered.studio_doc("imported_mesh").is_none());
    assert_eq!(fs::read(&complete).unwrap(), preserved);
    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&complete).unwrap();
    assert_eq!(reopened.dag().source_tri_count, 4);
    assert!(app.project_is_dirty());
}
