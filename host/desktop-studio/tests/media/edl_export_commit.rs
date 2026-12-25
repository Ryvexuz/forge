//! Chosen-path and scratch exports share one EDL publishing boundary.
use crate::scratch;
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction,
    path_requests::{AuthoringPathKind, PathRequestOutcome},
    studio_shell::StudioId,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
const URI: &str = "media://timelines/master.edl";
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "edl-export"))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(app: &mut App, path: &Path) -> Result<PathRequestOutcome, String> {
    app.open_path_request(
        AuthoringPathKind::ExportMediaEdl,
        path.display().to_string(),
    );
    app.submit_path_request()
}

fn inspect(app: &App, path: &Path) {
    let file = fs::read_to_string(path).unwrap();
    assert!(file.starts_with("TITLE: BROADSWORD_MEDIA_TIMELINE\nFCM: NON-DROP FRAME\n"));
    let entries: Vec<_> = file
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
        .collect();
    assert_eq!(entries.len(), app.workspace.interactive.media.clips.len());
    assert_eq!(
        entries[0].split_whitespace().collect::<Vec<_>>(),
        [
            "001",
            "REEL001",
            "V",
            "C",
            "00:00:00:00",
            "00:00:02:15",
            "00:00:01:00",
            "00:00:03:15"
        ]
    );
    assert!(file.contains("* FROM CLIP NAME: custom first shot\n* GAIN DB: -2.25\n"));
    assert!(file.contains("* FROM CLIP NAME: AMBIENT_BED"));
    assert_eq!(app.workspace.interactive.media.last_edl_bytes, file.len());
    assert_eq!(app.workspace.context.selected_uri.as_deref(), Some(URI));
    let live = app.workspace.context.doc.db.get_by_uri(URI).unwrap();
    assert_eq!(live.payload.as_slice(), file.as_bytes());
    assert_eq!(live.metadata["format"], "cmx3600_edl");
    assert_eq!(live.metadata["clips"], entries.len().to_string());
}

fn edit(app: &mut App) {
    let clip = &mut app.workspace.interactive.media.clips[0];
    clip.name = "custom first shot".into();
    clip.start_sec = 1.;
    clip.duration_sec = 2.5;
    clip.gain_db = -2.25;
    app.workspace.context.selected_uri = Some("asset://other".into());
}

#[test]
fn a_late_publication_failure_preserves_the_old_revision_and_the_edited_timeline() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let prior = dir.0.join("cut.edl");
    request(&mut app, &prior).unwrap();
    let old = fs::read(&prior).unwrap();
    let record = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(URI)
        .unwrap()
        .clone();
    assert_eq!(old, record.payload.as_slice());
    let subscriber = app.workspace.context.doc.db.subscribe("observer", None);
    edit(&mut app);
    let edited = app.workspace.interactive.media.clips.clone();
    // Staging uses a short sibling name. The target component only fails when
    // the complete edit list is published on the supported filesystems.
    let long = dir.0.join(format!("{}.edl", "x".repeat(265)));
    let error = request(&mut app, &long).unwrap_err();
    assert!(error.contains("Failed to write"), "{error}");
    assert_eq!(app.workspace.interactive.media.last_edl_bytes, old.len());
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some("asset://other")
    );
    assert_eq!(app.workspace.context.doc.db.get_by_uri(URI), Some(&record));
    assert!(
        app.workspace
            .context
            .doc
            .db
            .drain_events(subscriber)
            .is_empty()
    );
    assert_eq!(app.workspace.interactive.media.clips, edited);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    assert!(app.cancel_path_request());
    assert!(matches!(
        request(&mut app, &prior).unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    assert_eq!(fs::read(&prior).unwrap(), old);
    app.submit_path_request().unwrap();
    inspect(&app, &prior);
    let next = app.workspace.context.doc.db.get_by_uri(URI).unwrap();
    assert_eq!((next.id, next.version), (record.id, record.version + 1));
    assert_eq!(
        app.workspace.context.doc.db.drain_events(subscriber).len(),
        1
    );
    assert_eq!(app.workspace.interactive.media.clips, edited);
}

#[test]
fn editor_source_at_the_chosen_edl_name_survives_overwrite_confirmation() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let path = dir.0.join("cut.edl");
    let source: &[u8] =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
    fs::write(&path, source).unwrap();
    app.bind_media_clip(3, &path).unwrap();
    let selected = app.workspace.context.selected_uri.clone();
    assert!(matches!(
        request(&mut app, &path).unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    let result = app.confirm_path_overwrite();
    assert!(fs::read(&path).unwrap() == source);
    let err = result.unwrap_err();
    assert!(
        err.contains("bound footage") && err.contains("cut.edl"),
        "{err}"
    );
    assert_eq!(app.workspace.interactive.media.last_edl_bytes, 0);
    assert_eq!(app.workspace.context.selected_uri, selected);
    assert!(app.workspace.context.doc.db.get_by_uri(URI).is_none());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn editor_source_open_at_the_scratch_edl_name_survives_a_button_export() {
    let Some(dir) = std::env::var_os("FORGE_EDL_PROJECT_TEST_ROOT") else {
        let root = Folder::new();
        let out = Command::new(std::env::current_exe().unwrap())
            .env("FORGE_EDL_PROJECT_TEST_ROOT", &root.0)
            .env("FORGE_SCRATCH_DIR", &root.0)
            .args([
                "--exact",
                &crate::child_test::exact(
                    module_path!(),
                    "editor_source_open_at_the_scratch_edl_name_survives_a_button_export",
                ),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        App::new_cpu_preview()
            .open_project(&root.0.join("media-master.edl"))
            .unwrap();
        return;
    };
    let path = PathBuf::from(dir).join("media-master.edl");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.save_project_as(&path).unwrap();
    let saved = fs::read(&path).unwrap();
    edit(&mut app);
    let result = app.execute_mode_ui_action(ModeUiAction::MediaExportEdl);
    assert!(fs::read(&path).unwrap() == saved);
    let err = result.unwrap_err();
    assert!(
        err.contains("open project") && err.contains("media-master.edl"),
        "{err}"
    );
    assert_eq!(app.workspace.interactive.media.last_edl_bytes, 0);
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some("asset://other")
    );
    assert!(app.workspace.context.doc.db.get_by_uri(URI).is_none());
}

#[test]
fn scratch_failure_cannot_mark_a_never_written_timeline_as_published() {
    let Some(dir) = std::env::var_os("FORGE_EDL_TEST_ROOT") else {
        let root = Folder::new();
        let out = Command::new(std::env::current_exe().unwrap())
            .env("FORGE_EDL_TEST_ROOT", &root.0)
            .env("FORGE_SCRATCH_DIR", &root.0)
            .args([
                "--exact",
                &crate::child_test::exact(
                    module_path!(),
                    "scratch_failure_cannot_mark_a_never_written_timeline_as_published",
                ),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(root.0.join("media-master.edl").is_file());
        return;
    };
    let path = PathBuf::from(dir).join("media-master.edl");
    fs::create_dir(&path).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    edit(&mut app);
    assert!(
        app.execute_mode_ui_action(ModeUiAction::MediaExportEdl)
            .is_err()
    );
    assert_eq!(app.workspace.interactive.media.last_edl_bytes, 0);
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some("asset://other")
    );
    assert!(app.workspace.context.doc.db.get_by_uri(URI).is_none());
    fs::remove_dir(&path).unwrap();
    app.execute_mode_ui_action(ModeUiAction::MediaExportEdl)
        .unwrap();
    inspect(&app, &path);
}
