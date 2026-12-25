//! A committed file must not be reported as a failed write because cleanup
//! failed. Unrelated occupants at a reused staging name must survive.
use crate::scratch;
use desktop_studio::{
    DesktopStudioApp,
    path_requests::{AuthoringPathKind, write_new_bytes_with_link},
    studio_shell::StudioId,
};
use std::{fs, path::PathBuf};
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "file-commit"))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn publication_does_not_delete_the_next_occupant_of_a_staging_path() {
    let root = Folder::new();
    let target = root.0.join("out");
    let mut reused = PathBuf::new();
    write_new_bytes_with_link(&target, b"published", false, |staged, to| {
        fs::hard_link(staged, to)?;
        reused = staged.to_owned();
        fs::remove_file(staged)?;
        fs::write(staged, b"foreign content")
    })
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"published");
    assert_eq!(fs::read(&reused).unwrap(), b"foreign content");
}

#[test]
fn a_committed_file_survives_a_cleanup_obstruction_as_a_success() {
    let root = Folder::new();
    let target = root.0.join("out");
    let mut reused = PathBuf::new();
    let result = write_new_bytes_with_link(&target, b"published", false, |staged, to| {
        fs::hard_link(staged, to)?;
        reused = staged.to_owned();
        fs::remove_file(staged)?;
        fs::create_dir(staged)?;
        fs::write(staged.join("other"), b"unrelated")
    });
    assert_eq!(fs::read(&target).unwrap(), b"published");
    assert_eq!(fs::read(reused.join("other")).unwrap(), b"unrelated");
    result.unwrap();
}

#[test]
fn a_verified_movie_is_not_recorded_before_the_final_chosen_name_exists() {
    let root = Folder::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.set_background_ui_actions(false);
    let target = root.0.join(format!("{}.mp4", "x".repeat(264)));
    let uri = "media://deliverables/reel_master.mp4";
    let sub = app.workspace.context.doc.db.subscribe("test", None);
    app.open_path_request(
        AuthoringPathKind::ExportMediaMp4,
        target.display().to_string(),
    );
    let error = app.submit_path_request().unwrap_err();
    assert!(error.contains("Failed to write"), "{error}");
    assert!(app.workspace.context.doc.db.get_by_uri(uri).is_none());
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    assert!(app.workspace.context.doc.db.drain_events(sub).is_empty());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    assert!(app.cancel_path_request());
    let retry = root.0.join("reel.mp4");
    app.open_path_request(
        AuthoringPathKind::ExportMediaMp4,
        retry.display().to_string(),
    );
    app.submit_path_request().unwrap();
    let bytes = fs::read(retry).unwrap();
    assert_eq!(&bytes[4..8], b"ftyp");
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, bytes.len());
    let record = app.workspace.context.doc.db.get_by_uri(uri).unwrap();
    assert!(record.payload.as_slice() == bytes);
    assert_eq!(record.metadata["frames"], "30");
    assert_eq!(app.workspace.context.doc.db.drain_events(sub).len(), 1);
}
