//! A take too large for `.bssession`, taken through `.bsproject` save,
//! reopen, unsaved-change tracking and portable export.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    daw_workspace::{DAW_SAMPLE_RATE, samples_to_time},
    session::export_portable_project,
    studio_shell::StudioId,
};
use std::{fs, path::Path};

const FRAMES: usize = 12 * DAW_SAMPLE_RATE as usize;

fn song(app: &App) -> Vec<u8> {
    app.daw_workspace()
        .expect("open DAW")
        .save_daw_bytes()
        .unwrap()
}

/// Opens `path` in a fresh Studio and checks it holds `expected`, unchanged.
fn reopen(path: &Path, expected: &[u8]) -> App {
    let mut app = App::new_cpu_preview();
    app.open_project(path).unwrap();
    // Not `assert_eq!`: a failure would print the whole song.
    assert!(song(&app) == expected, "song differs after reopening");
    let ws = app.daw_workspace().unwrap();
    let frames = ws.take_buffer_handle("silence").expect("take").frames();
    assert_eq!(frames.len(), FRAMES);
    assert!(frames.iter().all(|&frame| frame == [0, 0]));
    assert_eq!(app.unsaved_documents(), Vec::<&str>::new());
    app
}

#[test]
fn a_long_take_round_trips_through_bsproject_and_portable_export() {
    let dir = scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "bsproject-audio-take",
    )
    .canonical()
    .unwrap();
    let project = dir.join("song.bsproject");

    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.set_duration(samples_to_time(FRAMES as i64).unwrap())
        .unwrap();
    ws.record_audio_take(
        "silence",
        samples_to_time(0).unwrap(),
        &vec![[0, 0]; FRAMES],
    )
    .unwrap();
    assert!(!app.unsaved_documents().is_empty());

    // The single-file format refuses the take and leaves nothing behind.
    let legacy = dir.join("song.bssession");
    let error = app.save_project_as(&legacy).unwrap_err();
    assert!(error.contains("embeddable limit"), "{error}");
    assert!(!legacy.exists());
    assert_eq!(app.project_path(), None);
    assert!(!app.unsaved_documents().is_empty());

    app.save_project_as(&project).unwrap();
    assert_eq!(app.unsaved_documents(), Vec::<&str>::new());
    let saved = song(&app);
    let mut cold = reopen(&project, &saved);

    // Edits are unsaved until the saved content is back.
    let ws = cold.daw_workspace_mut().unwrap();
    ws.set_master(0.5, false).unwrap();
    assert!(!cold.unsaved_documents().is_empty());
    assert!(cold.daw_workspace_mut().unwrap().undo().unwrap());
    assert_eq!(cold.unsaved_documents(), Vec::<&str>::new());
    cold.daw_workspace_mut().unwrap().set_bpm(136.0).unwrap();
    assert!(!cold.unsaved_documents().is_empty());
    cold.daw_workspace_mut().unwrap().set_bpm(120.0).unwrap();
    assert_eq!(cold.unsaved_documents(), Vec::<&str>::new());

    let folder = dir.join("portable");
    let exported = export_portable_project(&project, &folder).unwrap();
    assert_eq!(exported, folder.join("song.bsproject"));
    fs::remove_file(&project).unwrap();
    fs::remove_dir_all(dir.join("assets")).unwrap();
    reopen(&exported, &saved);

    // Only `.bsproject` sources can be exported.
    let refused = dir.join("refused");
    let error = export_portable_project(&legacy, &refused).unwrap_err();
    assert!(error.contains("Save As .bsproject"), "{error}");
    assert!(!refused.exists());

    fs::remove_dir_all(dir).unwrap();
}
