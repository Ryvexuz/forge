//! The domain router deliberately returns partial copper for diagnostics.
//! An editor command must commit that copper only when the whole route succeeds.
use desktop_studio::{
    DesktopStudioApp,
    document_undo::DocumentKind,
    eda_board_doc::EdaBoardDocument,
    modes_ui::{EdaBoardAction, ModeUiAction},
    studio_shell::StudioId,
};
use eda_pcb::{EdaError, KeepoutZone, route_board};

fn barrier() -> KeepoutZone {
    // Separate J1 from the regulator on both layers. The short LED nets
    // on the other side can still route normally.
    KeepoutZone {
        min_x_mm: 12.0,
        min_y_mm: 0.1,
        max_x_mm: 14.0,
        max_y_mm: 39.9,
        layer: None,
    }
}

fn board_with_barrier() -> EdaBoardDocument {
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    doc.add_keepout(barrier()).unwrap();
    doc.router_options.max_ripup_passes = 0;
    let report = doc.run_drc().unwrap();
    assert!(!report.passed);
    assert!(doc.board.traces.is_empty());
    doc
}

fn studio(doc: EdaBoardDocument) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app.set_eda_board_doc(Some(doc));
    app.mark_document_saved(DocumentKind::Eda);
    app
}

fn route_button(app: &mut DesktopStudioApp) -> Result<(), String> {
    app.execute_mode_ui_action(ModeUiAction::EdaBoard(EdaBoardAction::Route))
}

#[test]
fn partial_diagnostics_are_available_to_the_domain_but_never_committed_by_the_editor() {
    let original = board_with_barrier();
    let mut diagnostic = original.board.clone();
    let error = route_board(&mut diagnostic, &original.router_options).unwrap_err();
    let EdaError::RoutingFailed { unrouted_nets, .. } = &error else {
        panic!("{error}")
    };
    assert!(unrouted_nets.iter().any(|n| n == "VIN_5V"));
    assert!(unrouted_nets.len() < original.schematic.nets.len());
    assert!(!diagnostic.traces.is_empty());
    let expected = original.revision_sha256().unwrap();
    let bytes = original.encode_bspcb2().unwrap();
    let expected_refusal = original.clone().validate_for_fab().unwrap_err();
    for ui in [true, false] {
        let mut app = studio(original.clone());
        let history = app.document_undo_status(DocumentKind::Eda);
        let dirty = app.dirty_documents();
        let message = if ui {
            route_button(&mut app).unwrap_err()
        } else {
            app.run_script_text("eda_doc_route")
                .err()
                .expect("script accepted partial route")
        };
        assert!(message.contains(&error.to_string()), "{message}");
        app.step_and_render().unwrap();
        let after = app.eda_board_doc().unwrap();
        assert_eq!(after.revision_sha256().unwrap(), expected, "ui={ui}");
        assert_eq!(after.encode_bspcb2().unwrap(), bytes);
        assert_eq!(after.summary_line(), original.summary_line());
        assert_eq!(after, &original);
        assert_eq!(app.document_undo_status(DocumentKind::Eda), history);
        assert_eq!(app.dirty_documents(), dirty);
        assert_eq!(
            app.eda_board_doc_mut()
                .unwrap()
                .validate_for_fab()
                .unwrap_err(),
            expected_refusal
        );
    }
}

#[test]
fn failed_reroute_keeps_existing_copper_and_reports() {
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    doc.route().unwrap();
    assert!(!doc.board.traces.is_empty());
    // Existing traces count as fixed routes. Rip up the obstructed
    // connector and an unobstructed part, leaving other copper in place.
    let mut ripup = doc.affected_net_ids_for_component("J1");
    ripup.extend(doc.affected_net_ids_for_component("R1"));
    doc.clear_routing_for_nets(&ripup);
    assert!(!doc.board.traces.is_empty());
    doc.add_keepout(barrier()).unwrap();
    doc.router_options.max_ripup_passes = 0;
    assert!(!doc.run_drc().unwrap().passed);
    let before = doc.clone();
    let mut diagnostic = doc.board.clone();
    let err = route_board(&mut diagnostic, &doc.router_options).unwrap_err();
    assert_ne!(diagnostic.traces, doc.board.traces);
    assert_eq!(doc.route().unwrap_err(), err.to_string());
    assert_eq!(doc, before);
}

#[test]
fn successful_ui_route_is_exactly_one_undoable_edit() {
    let mut app = studio(EdaBoardDocument::reference_regulator_sensor_board().unwrap());
    let before = app.eda_board_doc().unwrap().clone();
    route_button(&mut app).unwrap();
    let routed = app.eda_board_doc().unwrap().clone();
    assert_eq!(routed.last_route_summary.as_ref().unwrap().routed_nets, 7);
    assert!(routed.last_drc_report.is_none());
    assert!(!routed.board.traces.is_empty());
    assert_eq!(app.document_undo_status(DocumentKind::Eda).undo_len, 1);
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert_eq!(app.eda_board_doc(), Some(&before));
    assert!(!app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.redo_document(DocumentKind::Eda).unwrap());
    assert_eq!(app.eda_board_doc(), Some(&routed));
}
