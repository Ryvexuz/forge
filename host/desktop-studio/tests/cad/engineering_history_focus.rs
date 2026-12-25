//! Each history follows its edited source, even when two sources share a panel.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    cad_workspace::{ActiveCadPart, DeferredCadPart, OcctBrepPreset as Preset},
    document_undo::{CadPanelEdit, DocumentKind as Doc, EdaEdit},
    eda_authoring::BoardEdit,
    eda_board_doc::EdaBoardDocument,
    modes_ui::{EdaBoardAction, ModeUiAction as Action},
    path_requests::AuthoringPathKind,
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use eda_pcb::{KeepoutZone, MountingHole};

fn select(app: &mut App, studio: StudioId) {
    assert!(app.handle_event(Event::SelectStudio(studio)).unwrap());
}

fn cad(preset: Preset) -> App {
    let mut app = App::new_cpu_preview();
    select(&mut app, StudioId::Cad);
    app.create_cad_part(preset).unwrap();
    app.mark_document_saved(Doc::Cad);
    app
}

fn height(app: &mut App) -> String {
    let out = app.run_script_text("cad_dimensions").unwrap();
    out.queries[0]
        .1
        .split(';')
        .find_map(|s| s.strip_prefix("h="))
        .unwrap()
        .to_owned()
}

fn geometry(app: &App) -> (f64, String) {
    let part = app.cad_workspace().unwrap();
    let step = part.export_step_ap214().unwrap().step_text;
    (
        part.mass_properties().unwrap().volume_mm3,
        step.split_once("DATA;").unwrap().1.to_owned(),
    )
}

fn panel(app: &mut App) -> f32 {
    let old = app.workspace.interactive.cad.fillet_r_m;
    app.execute_mode_ui_action(Action::CadAdjustFillet(0.004))
        .unwrap();
    let now = app.workspace.interactive.cad.fillet_r_m;
    assert!(now > old);
    now
}

#[test]
fn preset_and_part_have_distinct_undo_targets_under_study_and_across_modes() {
    let mut app = cad(Preset::ChamferedBlock);
    let initial = app.workspace.interactive.cad.fillet_r_m;
    app.run_script_text("cad_edit h 160").unwrap();
    let solid = geometry(&app);
    let radius = panel(&mut app);
    let version = app.active_cad_part().unwrap().state_digest().unwrap();
    assert!(app.edit_cad_part_dimension("h", -1.).is_err());
    assert_eq!(
        app.active_cad_part().unwrap().state_digest().unwrap(),
        version
    );
    select(&mut app, StudioId::Eda);
    select(&mut app, StudioId::Cad);
    assert!(app.handle_event(Event::Undo).unwrap());
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, initial);
    assert!(geometry(&app) == solid);
    let status = app.active_document_undo_status().unwrap();
    assert_eq!((status.undo_len, status.redo_len), (0, 1));
    assert!(status.dirty && !status.can_undo && status.can_redo);
    assert!(!app.undo_document(Doc::Cad).unwrap());
    assert!(geometry(&app) == solid);

    app.run_script_text("study_new\nstudy_step 2").unwrap();
    let rail = app.study_project().unwrap().encode().unwrap();
    assert!(app.active_document_undo_status().is_none());
    assert!(!app.dispatch_document_redo().unwrap().did_change());
    assert!(
        app.execute_mode_ui_action(Action::CadAdjustFillet(0.004))
            .is_err()
    );
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, initial);
    app.run_script_text("study_hide").unwrap();
    assert!(app.handle_event(Event::Redo).unwrap());
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, radius);

    app.run_script_text("cad_edit h 170").unwrap();
    assert_eq!(app.active_document_undo_status().unwrap().undo_len, 2);
    assert!(app.handle_event(Event::Undo).unwrap());
    assert_eq!(height(&mut app), "160");
    assert!(geometry(&app) == solid);
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, radius);
    assert!(app.handle_event(Event::Redo).unwrap());
    assert_eq!(height(&mut app), "170");
    assert!(app.study_project().unwrap().encode().unwrap() == rail);

    panel(&mut app);
    app.run_script_text("cad_undo").unwrap();
    assert!(app.can_redo_active_document());
    assert!(app.handle_event(Event::Redo).unwrap());
    assert_eq!(height(&mut app), "170");
    app.close_cad_part().unwrap();
    assert!(app.active_cad_part().is_none());
    assert!(app.handle_event(Event::Undo).unwrap());
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, radius);
}

#[test]
fn exact_readback_keeps_redo_and_nominal_millimetres_are_a_new_edit() {
    let mut app = cad(Preset::ChamferedBlock);
    let exact = height(&mut app);
    assert_eq!(exact.parse::<f64>().unwrap(), f64::from(0.14_f32) * 1_000.);
    assert_ne!(exact, "140");
    app.cad_apply_dimension_edit("h", 160.).unwrap();
    assert!(app.undo_document(Doc::Cad).unwrap());
    assert_eq!(height(&mut app), exact);
    let version = app.active_cad_part().unwrap().state_digest().unwrap();
    app.run_script_text(&format!("cad_edit h {exact}")).unwrap();
    assert_eq!(
        app.active_cad_part().unwrap().state_digest().unwrap(),
        version
    );
    assert!(app.can_redo_active_document());
    assert!(!app.document_is_dirty(Doc::Cad));
    app.run_script_text("cad_edit h 140").unwrap();
    assert_eq!(height(&mut app), "140");
    assert!(!app.can_redo_active_document());
    assert!(app.document_is_dirty(Doc::Cad));
    assert!(app.undo_document(Doc::Cad).unwrap());
    assert_eq!(height(&mut app), exact);
}

#[test]
fn severing_cut_retains_original_live_session_features_and_redo() {
    let mut app = cad(Preset::FlangedBracketBrep);
    let thickness = app
        .cad_part_dimensions()
        .unwrap()
        .into_iter()
        .find(|d| d.key == "flange_t")
        .unwrap();
    app.cad_apply_dimension_edit("flange_t", thickness.value_mm + 5.)
        .unwrap();
    let changed = geometry(&app);
    assert!(app.undo_document(Doc::Cad).unwrap());
    let original = geometry(&app);
    let status = app.document_undo_status(Doc::Cad);
    let part = app.cad_workspace().unwrap();
    let digest = part.state_digest().unwrap();
    let revisions = part.occt_session().feature_revisions().clone();
    // A replacement reconstructed from identical PCAD text would lose the
    // live evaluation cache. Hold the original history allocation's identity.
    let history = part.occt_session().history().entries().as_ptr();
    let error = app.cad_apply_dimension_edit("hole_r", 13.2).unwrap_err();
    assert!(error.contains("pieces"), "{error}");
    let part = app.cad_workspace().unwrap();
    assert_eq!(part.state_digest().unwrap(), digest);
    assert!(geometry(&app) == original);
    assert_eq!(app.document_undo_status(Doc::Cad), status);
    assert_eq!(part.occt_session().history().entries().as_ptr(), history);
    assert_eq!(part.occt_session().feature_revisions(), &revisions);
    assert!(app.redo_document(Doc::Cad).unwrap());
    assert!(geometry(&app) == changed);
}

#[test]
fn deferred_rejection_and_exact_noop_leave_the_part_deferred() {
    let mut app = cad(Preset::ChamferedBlock);
    let exact = height(&mut app);
    let text = app.cad_workspace().unwrap().save_pcad_string().unwrap();
    let part = DeferredCadPart::from_pcad_str("restored", None, &text, 0.1, 0.3).unwrap();
    app.set_active_cad_part(Some(ActiveCadPart::deferred(part)));
    app.mark_document_saved(Doc::Cad);
    let before = app.active_cad_part().unwrap().state_digest().unwrap();
    for cmd in ["cad_undo", "cad_redo", "cad_edit h -1"] {
        assert!(app.run_script_text(cmd).is_err());
        assert!(!app.active_cad_part().unwrap().is_live(), "{cmd}");
        assert_eq!(
            app.active_cad_part().unwrap().state_digest().unwrap(),
            before
        );
    }
    app.run_script_text(&format!("cad_edit h {exact}")).unwrap();
    assert!(!app.active_cad_part().unwrap().is_live());
    app.run_script_text("cad_edit h 165").unwrap();
    assert!(app.active_cad_part().unwrap().is_live());
    assert_eq!(height(&mut app), "165");
    assert!(app.undo_document(Doc::Cad).unwrap());
    assert_eq!(height(&mut app), exact);
    assert!(!app.document_is_dirty(Doc::Cad));
}

#[test]
fn an_aborted_preset_group_keeps_the_prior_target_and_redo() {
    let mut app = cad(Preset::ChamferedBlock);
    panel(&mut app);
    app.cad_apply_dimension_edit("h", 165.).unwrap();
    app.undo_document(Doc::Cad).unwrap();
    let status = app.document_undo_status(Doc::Cad);
    let r = app.workspace.interactive.cad.fillet_r_m;
    app.cad_begin_panel_undo_group("temporary").unwrap();
    panel(&mut app);
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetFillet(f32::NAN))
            .is_err()
    );
    assert!(app.undo_document(Doc::Cad).is_err());
    app.cad_abort_panel_undo_group().unwrap();
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, r);
    assert_eq!(app.document_undo_status(Doc::Cad), status);
    assert!(app.redo_document(Doc::Cad).unwrap());
    assert_eq!(height(&mut app), "165");
}

fn pcb(board: EdaBoardDocument) -> App {
    let mut app = App::new_cpu_preview();
    select(&mut app, StudioId::Eda);
    app.set_eda_board_doc(Some(board));
    app.mark_document_saved(Doc::Eda);
    app
}

fn hole(x_mm: f64) -> EdaEdit {
    EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm,
        y_mm: 10.,
        drill_mm: 3.2,
    }))
}

fn holes(app: &App) -> usize {
    app.eda_board_doc().unwrap().board.mounting_holes.len()
}

#[test]
fn alternating_grid_and_board_edits_never_replay_the_other_document() {
    let mut app = pcb(EdaBoardDocument::new("draft", 50., 35.).unwrap());
    app.execute_mode_ui_action(Action::EdaToggleLayer).unwrap();
    app.eda_apply_undoable_edit(hole(10.)).unwrap();
    let board = app.eda_board_doc().unwrap().encode_bspcb2().unwrap();
    app.execute_mode_ui_action(Action::EdaToggleCell { gx: 5, gy: 4 })
        .unwrap();
    assert_eq!(app.active_document_undo_status().unwrap().undo_len, 2);
    select(&mut app, StudioId::Cad);
    select(&mut app, StudioId::Eda);
    for _ in 0..2 {
        assert!(app.handle_event(Event::Undo).unwrap());
        assert_eq!(app.eda_board_doc().unwrap().encode_bspcb2().unwrap(), board);
    }
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert!(!app.undo_document(Doc::Eda).unwrap());
    assert!(app.document_is_dirty(Doc::Eda));
    assert!(app.redo_document(Doc::Eda).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);

    app.eda_apply_undoable_edit(hole(20.)).unwrap();
    for expected in [1, 0] {
        assert!(app.handle_event(Event::Undo).unwrap());
        assert_eq!(holes(&app), expected);
        assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    }
    assert!(!app.can_undo_active_document());
    assert!(app.can_redo_active_document());
    assert!(app.document_is_dirty(Doc::Eda));
    assert!(app.handle_event(Event::Redo).unwrap());
    assert_eq!(app.eda_board_doc().unwrap().encode_bspcb2().unwrap(), board);
}

#[test]
fn failed_pcb_route_keeps_grid_focus_and_exact_board_data() {
    let mut board = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 12.,
            min_y_mm: 0.1,
            max_x_mm: 14.,
            max_y_mm: 39.9,
            layer: None,
        })
        .unwrap();
    board.router_options.max_ripup_passes = 0;
    let original = board.clone();
    let mut app = pcb(board);
    app.execute_mode_ui_action(Action::EdaToggleLayer).unwrap();
    assert!(app.undo_document(Doc::Eda).unwrap());
    let before = app.document_undo_status(Doc::Eda);
    let error = app
        .execute_mode_ui_action(Action::EdaBoard(EdaBoardAction::Route))
        .unwrap_err();
    assert!(error.contains("VIN_5V"), "{error}");
    assert_eq!(app.document_undo_status(Doc::Eda), before);
    assert_eq!(app.eda_board_doc().unwrap(), &original);
    assert!(app.redo_document(Doc::Eda).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    assert_eq!(app.eda_board_doc().unwrap(), &original);
}

#[test]
fn opening_another_pcb_only_replaces_its_own_history() {
    let dir = scratch::create_dir(std::env::temp_dir(), "history-focus");
    let file = dir.join("next.bspcb2");
    let next = EdaBoardDocument::new("next", 60., 45.).unwrap();
    next.save_new(&file).unwrap();
    let mut app = App::new_cpu_preview();
    select(&mut app, StudioId::Eda);
    app.execute_mode_ui_action(Action::EdaToggleLayer).unwrap();
    app.open_path_request(AuthoringPathKind::OpenEdaBoard, file.display().to_string());
    app.submit_path_request().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(app.eda_board_doc().unwrap().name, "next");
    assert!(!app.can_undo_active_document());
    app.execute_mode_ui_action(Action::EdaToggleCell { gx: 5, gy: 4 })
        .unwrap();
    assert_eq!(app.active_document_undo_status().unwrap().undo_len, 2);
    assert!(app.undo_document(Doc::Eda).unwrap());
    assert!(app.undo_document(Doc::Eda).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert_eq!(
        app.eda_board_doc().unwrap().encode_bspcb2().unwrap(),
        next.encode_bspcb2().unwrap()
    );
}

#[test]
fn mixed_explicit_groups_step_together_and_aborting_changes_neither_redo_tail() {
    let mut app = pcb(EdaBoardDocument::new("paired", 50., 40.).unwrap());
    app.eda_begin_undo_group("pair").unwrap();
    app.eda_apply_undoable_edit(hole(10.)).unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    app.eda_commit_undo_group().unwrap();
    assert_eq!(app.document_undo_status(Doc::Eda).undo_len, 1);
    assert_eq!(holes(&app), 1);
    assert!(app.undo_document(Doc::Eda).unwrap());
    assert_eq!(holes(&app), 0);
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert!(!app.document_is_dirty(Doc::Eda));
    let status = app.document_undo_status(Doc::Eda);
    app.eda_begin_undo_group("temporary").unwrap();
    app.eda_apply_undoable_edit(hole(20.)).unwrap();
    assert!(
        app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 2, gy: 2 })
            .is_err()
    );
    app.eda_abort_undo_group().unwrap();
    assert_eq!(app.document_undo_status(Doc::Eda), status);
    assert!(app.redo_document(Doc::Eda).unwrap());
    assert_eq!(holes(&app), 1);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
}

#[test]
fn a_mixed_step_cannot_overwrite_newer_pcb_work_from_grid_undo() {
    let mut app = pcb(EdaBoardDocument::new("joint", 50., 40.).unwrap());
    app.eda_begin_undo_group("pair").unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    app.eda_apply_undoable_edit(hole(10.)).unwrap();
    app.eda_commit_undo_group().unwrap();
    app.mark_document_saved(Doc::Eda);
    app.eda_apply_undoable_edit(hole(20.)).unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    assert_eq!(app.document_undo_status(Doc::Eda).undo_len, 1);
    assert!(app.undo_document(Doc::Eda).unwrap());
    assert!(!app.can_undo_active_document());
    assert!(!app.undo_document(Doc::Eda).unwrap());
    assert_eq!(holes(&app), 2);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);

    app.eda_apply_undoable_edit(hole(30.)).unwrap();
    for expected in [2, 1, 0] {
        assert!(app.undo_document(Doc::Eda).unwrap());
        assert_eq!(holes(&app), expected);
        assert_eq!(app.document_is_dirty(Doc::Eda), expected != 1);
    }
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert!(app.redo_document(Doc::Eda).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    assert_eq!(holes(&app), 1);
    assert!(!app.document_is_dirty(Doc::Eda));
}

#[test]
fn a_grid_route_is_one_step_and_obeys_an_outer_abort_without_touching_the_pcb() {
    let mut app = pcb(EdaBoardDocument::new("pcb", 50., 40.).unwrap());
    app.eda_apply_undoable_edit(hole(10.)).unwrap();
    let initial = app.workspace.interactive.eda.clone();
    app.eda_begin_undo_group("route").unwrap();
    app.execute_mode_ui_action(Action::EdaProject("eda_route vcc bottom"))
        .unwrap();
    let routed = app.workspace.interactive.eda.clone();
    assert_ne!(initial.bottom_copper, routed.bottom_copper);
    assert!(
        app.execute_mode_ui_action(Action::EdaProject("eda_route wrong top"))
            .is_err()
    );
    app.eda_abort_undo_group().unwrap();
    assert_eq!(
        app.workspace.interactive.eda.active_layer,
        initial.active_layer
    );
    assert_eq!(
        app.workspace.interactive.eda.bottom_copper,
        initial.bottom_copper
    );
    assert_eq!(holes(&app), 1);
    app.execute_mode_ui_action(Action::EdaProject("eda_route vcc bottom"))
        .unwrap();
    assert_eq!(app.document_undo_status(Doc::Eda).undo_len, 1);
    assert!(app.undo_document(Doc::Eda).unwrap());
    assert!(!app.undo_document(Doc::Eda).unwrap());
    assert_eq!(holes(&app), 1);
    assert!(app.redo_document(Doc::Eda).unwrap());
    assert_eq!(
        app.workspace.interactive.eda.bottom_copper,
        routed.bottom_copper
    );
    assert_eq!(
        app.workspace.interactive.eda.drc_summary,
        routed.drc_summary
    );
}

#[test]
fn aborted_panel_group_does_not_replace_the_redo_branch() {
    let mut app = cad(Preset::ChamferedBlock);
    let radius = panel(&mut app);
    assert!(app.undo_document(Doc::Cad).unwrap());
    let saved = app.document_undo_status(Doc::Cad);
    app.cad_begin_panel_undo_group("preview").unwrap();
    app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.008))
        .unwrap();
    assert!(!app.can_undo_active_document());
    app.cad_abort_panel_undo_group().unwrap();
    assert_eq!(app.document_undo_status(Doc::Cad), saved);
    assert!(app.redo_document(Doc::Cad).unwrap());
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, radius);
}
