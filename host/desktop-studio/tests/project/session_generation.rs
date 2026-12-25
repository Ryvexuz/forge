//! Every successful installation separates sessions, even at the same path and digest.
use crate::scratch;

use desktop_studio::DesktopStudioApp as App;
use desktop_studio::document_undo::{
    AudioPatternEdit, CadPanelEdit, DocumentKind, EdaEdit, SimEdit,
};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::HostEvent;
use std::{fs, path::PathBuf};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "session-generation",
        ))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn both_directions(app: &mut App) {
    app.set_all_document_undo_capacities(3).unwrap();
    for value in [0.013, 0.021] {
        assert!(
            app.cad_apply_panel_edit(CadPanelEdit::SetFillet(value))
                .unwrap()
        );
    }
    for _ in 0..2 {
        assert!(app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap());
    }
    for load in [37.5, 49.5] {
        assert!(app.sim_apply_undoable_edit(SimEdit::SetLoad(load)).unwrap());
    }
    for bpm in [151.0, 169.0] {
        assert!(
            app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(bpm))
                .unwrap()
        );
    }
    for kind in DocumentKind::ALL {
        assert!(app.undo_document(kind).unwrap());
        let status = app.document_undo_status(kind);
        assert!(
            status.can_undo && status.can_redo && status.dirty,
            "{status:?}"
        );
    }
}

fn check_empty(app: &mut App, dirty: bool) {
    for kind in DocumentKind::ALL {
        let status = app.document_undo_status(kind);
        assert_eq!(
            (status.undo_len, status.redo_len, status.dropped),
            (0, 0, 0),
            "{status:?}"
        );
        assert_eq!(status.capacity, 3, "{kind:?}");
        assert_eq!(status.dirty, dirty, "{kind:?}");
        assert!(!app.undo_document(kind).unwrap(), "{kind:?}");
        assert!(!app.redo_document(kind).unwrap(), "{kind:?}");
    }
}

#[test]
fn direct_equal_in_memory_install_clears_both_stacks_without_claiming_a_save() {
    let mut app = App::new_cpu_preview();
    both_directions(&mut app);
    let incoming = app.capture_project().unwrap();
    app.apply_session(&incoming).unwrap();
    check_empty(&mut app, true);
    assert!(app.project_path().is_none());
}

#[test]
fn normal_save_preserves_both_stacks_and_same_path_script_reload_drops_them() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    both_directions(&mut app);
    let a = app
        .save_project_as(&folder.0.join("same project.bssession"))
        .unwrap();
    app.save_project().unwrap();
    for kind in DocumentKind::ALL {
        let status = app.document_undo_status(kind);
        assert!(
            status.can_undo && status.can_redo && !status.dirty,
            "{status:?}"
        );
    }
    let saved = app.capture_project().unwrap();
    app.run_script_text(&format!("load_session \"{}\"", a.display()))
        .unwrap();
    check_empty(&mut app, false);
    let loaded = app.capture_project().unwrap();
    for key in ["cad", "eda_board", "sim_analysis", "audio_daw"] {
        assert!(saved.studio_doc(key).is_some(), "{key}");
        assert_eq!(saved.studio_doc(key), loaded.studio_doc(key), "{key}");
    }
}

#[test]
fn unknown_save_points_survive_direct_load_until_f7_and_fresh_open_uses_app_defaults() {
    let folder = Folder::new();
    let mut source = App::new_cpu_preview();
    both_directions(&mut source);
    source.select_studio(StudioId::Audio);
    source
        .open_daw_workspace()
        .unwrap()
        .record_audio_take("Saved", timeline::time::Time(0), &[[117, -431]; 128])
        .unwrap();
    source.select_studio(StudioId::Dcc);
    let a = source
        .save_project_as(&folder.0.join("authored.bssession"))
        .unwrap();
    let mut app = App::new_cpu_preview();
    let defaults = DocumentKind::ALL_WITH_DAW.map(|kind| app.document_undo_status(kind).capacity);
    let default_budget = app.daw_undo_memory_stats().budget_bytes;
    app.set_all_document_undo_capacities(3).unwrap();
    app.set_daw_undo_memory_budget(16384).unwrap();
    app.load_session_from_path(&a).unwrap();
    check_empty(&mut app, true);
    assert_eq!(app.daw_workspace().unwrap().undo_capacity(), 3);
    assert_eq!(
        app.daw_workspace().unwrap().undo_memory_budget_bytes(),
        16384
    );
    app.select_studio(StudioId::Dcc);
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    check_empty(&mut app, false);
    assert_eq!(
        app.daw_workspace().unwrap().undo_memory_budget_bytes(),
        16384
    );
    app.open_project(&a).unwrap();
    let song = app.daw_workspace().unwrap();
    assert_eq!(song.track_names(), ["Saved"]);
    assert_eq!(song.undo_memory_budget_bytes(), default_budget);
    for (kind, expected) in DocumentKind::ALL_WITH_DAW.into_iter().zip(defaults) {
        let status = app.document_undo_status(kind);
        assert_eq!(status.capacity, expected, "{kind:?}");
        assert!(
            !status.can_undo && !status.can_redo && !status.dirty,
            "{status:?}"
        );
    }
}

#[test]
fn a_refused_reload_keeps_live_edits_groups_and_history_even_for_the_same_path() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    both_directions(&mut app);
    app.select_studio(StudioId::Dcc);
    let a = app
        .save_project_as(&folder.0.join("damaged.bssession"))
        .unwrap();
    let saved = fs::read(&a).unwrap();
    app.sim_begin_undo_group("in progress").unwrap();
    app.sim_apply_undoable_edit(SimEdit::SetLoad(75.0)).unwrap();
    let histories = DocumentKind::ALL.map(|kind| app.document_undo_status(kind));
    fs::write(&a, &saved[..saved.len() / 2]).unwrap();
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert!(
        app.mode_status.contains("Reload failed"),
        "{}",
        app.mode_status
    );
    assert!(
        app.run_script_text(&format!("load_session \"{}\"", a.display()))
            .is_err()
    );
    assert_eq!(
        histories,
        DocumentKind::ALL.map(|kind| app.document_undo_status(kind))
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 75.0);
    app.sim_abort_undo_group().unwrap();
    assert_eq!(app.workspace.interactive.sim.load_kn, 37.5);
    fs::write(&a, saved).unwrap();
    app.load_session_from_path(&a).unwrap();
    check_empty(&mut app, false);
}

#[test]
fn unstaged_math_blocks_quick_script_and_open_before_a_damaged_file_is_parsed() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    let a = app
        .save_project_as(&folder.0.join("math.bssession"))
        .unwrap();
    let saved = fs::read(&a).unwrap();
    app.run_script_text(
        "math_graph_new\nmath_graph_add math.constant 2.5\nmath_graph_export area 0",
    )
    .unwrap();
    fs::write(&a, "damaged").unwrap();
    for error in [
        app.open_project(&a).unwrap_err(),
        app.load_session_from_path(&a).unwrap_err(),
        app.run_script_text(&format!("load_session \"{}\"", a.display()))
            .unwrap_err(),
    ] {
        assert!(error.contains("Math graph"), "{error}");
    }
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert!(
        app.mode_status.contains("Math graph"),
        "{}",
        app.mode_status
    );
    assert_eq!(
        app.run_script_text("math_graph_eval").unwrap().queries[0].1,
        "area:2.5"
    );
    fs::write(&a, saved).unwrap();
    app.run_script_text("graph_abort kind=math").unwrap();
    app.load_session_from_path(&a).unwrap();
    assert!(app.run_script_text("query math_graph").is_err());
}
