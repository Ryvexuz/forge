//! A replacement song starts a new history under the receiving Studio's limits.

use crate::scratch;

use desktop_studio::DesktopStudioApp;
use desktop_studio::document_undo::{AudioPatternEdit, DocumentKind};
use desktop_studio::project_docs::audio_daw;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::HostEvent;
use std::fs;
use std::path::{Path, PathBuf};
use timeline::time::Time;

const CAPACITY: usize = 2;
const BUDGET: usize = 16 * 1024;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "daw-reload",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn configured_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_document_undo_capacity(DocumentKind::Daw, CAPACITY)
        .unwrap();
    app.set_daw_undo_memory_budget(BUDGET).unwrap();
    app
}

fn author_song(app: &mut DesktopStudioApp) {
    app.select_studio(StudioId::Audio);
    for bpm in [137.0, 149.0] {
        assert!(
            app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(bpm))
                .unwrap()
        );
    }
    assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());
    let ws = app.open_daw_workspace().unwrap();
    ws.record_audio_take("Lead", Time(0), &[[317, -628]; 512])
        .unwrap();
    ws.set_strip_gain("Lead", 0.25).unwrap();
    assert!(app.undo_document(DocumentKind::Daw).unwrap());
    for kind in [DocumentKind::Daw, DocumentKind::AudioPattern] {
        assert!(app.can_undo_document(kind));
        assert!(app.can_redo_document(kind));
    }
}

fn load_script(app: &mut DesktopStudioApp, path: &Path) -> Result<(), String> {
    app.run_script_text(&format!("load_session \"{}\"", path.display()))
        .map(drop)
}

fn assert_fresh_history(app: &mut DesktopStudioApp) {
    let status = app.document_undo_status(DocumentKind::Daw);
    assert_eq!(status.capacity, CAPACITY);
    assert_eq!(
        (status.undo_len, status.redo_len, status.dropped),
        (0, 0, 0)
    );
    assert!(!status.dirty);
    let stats = app.daw_undo_memory_stats();
    assert_eq!(stats.budget_bytes, BUDGET);
    assert_eq!(
        (
            stats.total_bytes,
            stats.memory_evictions,
            stats.dropped_entries
        ),
        (0, 0, 0)
    );
    for kind in [DocumentKind::Daw, DocumentKind::AudioPattern] {
        assert!(!app.undo_document(kind).unwrap(), "stale {kind:?} undo");
        assert!(!app.redo_document(kind).unwrap(), "stale {kind:?} redo");
    }
}

#[test]
fn script_load_into_empty_slot_enforces_both_limits() {
    let dir = Scratch::new();
    let mut author = DesktopStudioApp::new_cpu_preview();
    author_song(&mut author);
    let path = author
        .save_project_as(&dir.0.join("lead take.bssession"))
        .unwrap();
    let mut app = configured_app();
    assert!(app.daw_workspace().is_none());
    load_script(&mut app, &path).unwrap();
    assert_fresh_history(&mut app);
    assert_eq!(
        audio_daw::capture(&app).unwrap(),
        audio_daw::capture(&author).unwrap()
    );
    // Direct load has no known pattern save point, unlike the F7 route.
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));

    for gain in [0.25, 0.5, 0.75, 1.25] {
        app.daw_workspace_mut()
            .unwrap()
            .set_strip_gain("Lead", gain)
            .unwrap();
    }
    let status = app.document_undo_status(DocumentKind::Daw);
    assert_eq!(status.undo_len, CAPACITY);
    assert_eq!(status.dropped, 2);
    assert_eq!(app.daw_undo_memory_stats().memory_evictions, 0);
    assert!(app.undo_document(DocumentKind::Daw).unwrap());
    assert!(app.undo_document(DocumentKind::Daw).unwrap());
    assert!(!app.undo_document(DocumentKind::Daw).unwrap());
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Lead").unwrap(),
        Some(0.5)
    );

    // Each stereo PCM16 take needs 12 KiB. The capacity allows two but the
    // receiving Studio's byte budget can keep only the most recent one.
    for name in ["First", "Second"] {
        app.daw_workspace_mut()
            .unwrap()
            .record_audio_take(name, Time(0), &[[410, -229]; 3072])
            .unwrap();
    }
    let stats = app.daw_undo_memory_stats();
    assert_eq!(stats.audio_bytes, 12 * 1024);
    assert_eq!(stats.shared_buffer_count, 1);
    assert_eq!(stats.memory_evictions, 1);
    assert_eq!(stats.dropped_entries, 3);
    assert!(stats.total_bytes <= BUDGET);
    assert!(app.undo_document(DocumentKind::Daw).unwrap());
    assert!(!app.undo_document(DocumentKind::Daw).unwrap());
    assert_eq!(
        app.daw_workspace().unwrap().track_names(),
        ["Lead", "First"]
    );
}

#[test]
fn identical_song_replacement_loses_old_history_and_matches_f7() {
    let dir = Scratch::new();
    let mut app = configured_app();
    author_song(&mut app);
    let expected = audio_daw::capture(&app).unwrap().unwrap();
    let path = app.save_project_as(&dir.0.join("same.bssession")).unwrap();
    for kind in [DocumentKind::Daw, DocumentKind::AudioPattern] {
        assert!(app.can_undo_document(kind));
        assert!(app.can_redo_document(kind));
    }
    load_script(&mut app, &path).unwrap();
    assert_fresh_history(&mut app);
    assert_eq!(audio_daw::capture(&app).unwrap().unwrap(), expected);

    app.daw_workspace_mut()
        .unwrap()
        .set_strip_gain("Lead", 0.375)
        .unwrap();
    app.select_studio(StudioId::Dcc);
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    let saved = desktop_studio::StudioSessionData::load_from_path(&path).unwrap();
    if saved.is_settings_only() {
        assert!(
            app.mode_status.starts_with("settings only imported"),
            "{}",
            app.mode_status
        );
    } else {
        assert!(app.mode_status.contains("(F7)"), "{}", app.mode_status);
    }
    assert_fresh_history(&mut app);
    assert!(!app.document_is_dirty(DocumentKind::AudioPattern));
    assert_eq!(audio_daw::capture(&app).unwrap().unwrap(), expected);
}

#[test]
fn legacy_session_keeps_header_pattern_but_forgets_the_previous_song_and_edits() {
    let mut app = configured_app();
    author_song(&mut app);
    // Session headers predate the managed audio document. The current pattern
    // matches these values exactly, so comparing digests alone cannot detect a load.
    let legacy = app.capture_session();
    assert!(legacy.studio_doc(audio_daw::DOC_KEY).is_none());
    app.apply_session(&legacy).unwrap();
    assert!(app.daw_workspace().is_none());
    assert_fresh_history(&mut app);
    assert_eq!(app.capture_session().audio_bpm, 137.0);
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    assert_eq!(ws.undo_capacity(), CAPACITY);
    assert_eq!(ws.undo_memory_budget_bytes(), BUDGET);
    assert!(ws.track_names().is_empty());
}

#[test]
fn invalid_project_preserves_song_histories_and_memory_accounting() {
    let dir = Scratch::new();
    let mut app = configured_app();
    author_song(&mut app);
    let expected = audio_daw::capture(&app).unwrap();
    let history = |app: &DesktopStudioApp| {
        (
            app.document_undo_status(DocumentKind::Daw),
            app.document_undo_status(DocumentKind::AudioPattern),
            app.daw_undo_memory_stats(),
        )
    };
    let before = history(&app);
    let path = dir.0.join("invalid.bssession");
    let mut invalid = app.capture_session();
    invalid
        .set_studio_doc(audio_daw::DOC_KEY, "{}".into())
        .unwrap();
    invalid.save_to_path(&path).unwrap();
    let error = load_script(&mut app, &path).unwrap_err();
    assert!(error.contains(audio_daw::DOC_KEY), "{error}");
    assert_eq!(history(&app), before);
    assert_eq!(audio_daw::capture(&app).unwrap(), expected);
    assert!(app.redo_document(DocumentKind::Daw).unwrap());
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Lead").unwrap(),
        Some(0.25)
    );
    assert!(app.undo_document(DocumentKind::Daw).unwrap());
    assert_eq!(audio_daw::capture(&app).unwrap(), expected);
}

#[test]
fn direct_install_pattern_only_and_reset_do_not_carry_history() {
    let mut app = configured_app();
    author_song(&mut app);
    let payload = audio_daw::capture(&app).unwrap().unwrap();
    audio_daw::install(&mut app, audio_daw::prepare(&payload).unwrap());
    assert_fresh_history(&mut app);
    assert_eq!(audio_daw::capture(&app).unwrap().unwrap(), payload);

    let mut pattern_only = DesktopStudioApp::new_cpu_preview();
    for target in [&mut app, &mut pattern_only] {
        target
            .audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(146.0))
            .unwrap();
    }
    let pattern = audio_daw::capture(&pattern_only).unwrap().unwrap();
    audio_daw::install(&mut app, audio_daw::prepare(&pattern).unwrap());
    assert!(app.daw_workspace().is_none());
    assert_fresh_history(&mut app);
    assert_eq!(audio_daw::capture(&app).unwrap().unwrap(), pattern);

    author_song(&mut app);
    audio_daw::reset(&mut app);
    assert!(app.daw_workspace().is_none());
    assert_fresh_history(&mut app);
    assert!(audio_daw::capture(&app).unwrap().is_none());
    let ws = app.open_daw_workspace().unwrap();
    assert_eq!(ws.undo_capacity(), CAPACITY);
    assert_eq!(ws.undo_memory_budget_bytes(), BUDGET);
}
