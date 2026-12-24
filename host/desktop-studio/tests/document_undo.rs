//! Integration tests for W16-E bounded per-document undo/redo histories covering
//! CAD, EDA, Sim, and Audio patterns, strict active-studio routing (never touching
//! terrain), save-point / dirty tracking, and bounded history caps.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::StudioDoc;
use desktop_studio::cad_workspace::{
    ActiveCadPart, DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD, DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
    DeferredCadPart, OcctBrepPreset, is_occt_available,
};
use desktop_studio::document_undo::{
    AudioPatternEdit, CadPanelEdit, DEFAULT_DOCUMENT_UNDO_CAPACITY, DocumentKind, EdaDocumentState,
    EdaEdit, EdaEditCommand, SimEdit, TrackedHistory, UndoDispatchOutcome,
};
use desktop_studio::eda_authoring::{BoardEdit, default_pads_for_component};
use desktop_studio::eda_board_doc::EdaBoardDocument;
use desktop_studio::studio_shell::{AudioMasterFx, StudioId};
use eda_pcb::{
    FootprintPlacement, KeepoutZone, Layer, MountingHole, PinDirection, PinRef, RouterOptions,
    SchematicComponent, SchematicNet, SchematicPin,
};
use foundation::undo::UndoError;
use live_link::level::LevelEntityKind;
use parametric_cad::occt::{
    FLANGE_SKETCH_ID, FlangedBracketParams, build_flanged_bracket_commands,
};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "forge-w16e-undo-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_two_pin_comp(
    refdes: &str,
    footprint: &str,
    value: &str,
    p1: (&str, PinDirection),
    p2: (&str, PinDirection),
) -> SchematicComponent {
    SchematicComponent {
        refdes: refdes.to_string(),
        footprint: footprint.to_string(),
        value: value.to_string(),
        pins: vec![
            SchematicPin {
                name: p1.0.to_string(),
                direction: p1.1,
            },
            SchematicPin {
                name: p2.0.to_string(),
                direction: p2.1,
            },
        ],
    }
}

fn cad_dim(app: &DesktopStudioApp, key: &str) -> f64 {
    app.cad_part_dimensions()
        .expect("open CAD part dimensions")
        .into_iter()
        .find(|d| d.key == key)
        .unwrap_or_else(|| panic!("missing CAD dimension `{key}`"))
        .value_mm
}

fn cad_volume(app: &DesktopStudioApp) -> f64 {
    app.cad_workspace()
        .expect("live CAD workspace")
        .mass_properties()
        .expect("CAD mass properties")
        .volume_mm3
}

fn close_to(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1.0)
}

fn build_pure_rust_cad_session() -> PartSession {
    let cfg = ParametricConfig::default_config().expect("default parametric config");
    let mut session = PartSession::new(cfg).expect("create PartSession");
    // The first two commands construct the sketch and extruded flange in pure Rust.
    for cmd in build_flanged_bracket_commands(FlangedBracketParams::default())
        .into_iter()
        .take(2)
    {
        session.apply_command(cmd).expect("build extruded flange");
    }
    session
}

fn install_deferred_cad_session(app: &mut DesktopStudioApp, session: &PartSession) {
    let pcad = session.save_to_string().expect("encode PCAD_V1");
    let deferred = DeferredCadPart::from_pcad_str(
        "flanged_bracket",
        Some(OcctBrepPreset::FlangedBracketBrep),
        &pcad,
        DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
        DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
    )
    .expect("validate DeferredCadPart");
    app.set_active_cad_part(Some(ActiveCadPart::deferred(deferred)));
}

#[derive(Clone, PartialEq, Debug)]
struct TerrainSnapshot {
    entities: Vec<live_link::level::LevelEntity>,
    stamps: Vec<live_link::level::SculptStamp>,
    sculpt_undo_len: usize,
    sculpt_redo_len: usize,
    positions: Vec<[f32; 3]>,
}

fn capture_terrain(app: &DesktopStudioApp) -> TerrainSnapshot {
    TerrainSnapshot {
        entities: app.placed_entities.clone(),
        stamps: app.sculpt_stamps.clone(),
        sculpt_undo_len: app.sculpt_undo_len(),
        sculpt_redo_len: app.sculpt_redo_len(),
        positions: app.mutable_grid.mesh.positions.clone(),
    }
}

// ---------------------------------------------------------------------------
// 1. CAD document undo/redo + kernel integration + save points
// ---------------------------------------------------------------------------

#[test]
fn cad_panel_undo_redo_and_save_points() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);

    // Fresh CAD studio is clean and has nothing to undo.
    assert!(!app.document_is_dirty(DocumentKind::Cad));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Cad
        }
    );

    let initial_solid = app.workspace.interactive.cad.solid_kind_idx;
    let initial_fillet = app.workspace.interactive.cad.fillet_r_m;
    let initial_dims = app.workspace.interactive.cad.dims_m;

    // Edit 1: cycle solid preset.
    assert!(app.cad_apply_panel_edit(CadPanelEdit::CycleSolid).unwrap());
    assert_ne!(app.workspace.interactive.cad.solid_kind_idx, initial_solid);
    assert!(app.document_is_dirty(DocumentKind::Cad));
    assert!(app.can_undo_active_document());

    // Undo back to initial save point clears dirty.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert_eq!(app.workspace.interactive.cad.solid_kind_idx, initial_solid);
    assert!(!app.document_is_dirty(DocumentKind::Cad));
    assert!(!app.dirty_documents().contains(&StudioDoc::Cad));

    // Redo restores edit 1 and dirty.
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert!(app.document_is_dirty(DocumentKind::Cad));

    // Mark saved at edit 1 -> clean.
    app.mark_document_saved(DocumentKind::Cad);
    assert!(!app.document_is_dirty(DocumentKind::Cad));

    // Edit 2: group fillet + dims change into a single undoable step.
    app.cad_begin_panel_undo_group("resize_and_fillet").unwrap();
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetDims([0.30, 0.20, 0.12]))
            .unwrap()
    );
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.020))
            .unwrap()
    );
    app.cad_commit_panel_undo_group().unwrap();
    assert!(app.document_is_dirty(DocumentKind::Cad));

    // Invalid edit fails closed and preserves history.
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetSolidKind(99))
            .is_err()
    );
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetFillet(f32::NAN))
            .is_err()
    );
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::SetDims([0.0, 0.2, 0.1]))
            .is_err()
    );

    // Undo grouped edit -> back to save point (clean).
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert_eq!(app.workspace.interactive.cad.dims_m, initial_dims);
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, initial_fillet);
    assert!(!app.document_is_dirty(DocumentKind::Cad));

    // Undo past save point -> dirty.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert!(app.document_is_dirty(DocumentKind::Cad));

    // New edit after undoing past save point invalidates old save point even at same depth.
    assert!(
        app.cad_apply_panel_edit(CadPanelEdit::AdjustFillet(0.004))
            .unwrap()
    );
    assert!(!app.can_redo_document(DocumentKind::Cad));
    assert!(app.document_is_dirty(DocumentKind::Cad));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert!(app.document_is_dirty(DocumentKind::Cad));
    app.mark_document_saved(DocumentKind::Cad);
    assert!(!app.document_is_dirty(DocumentKind::Cad));
}

#[test]
fn cad_kernel_history_and_live_occt_integration() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);

    if is_occt_available() {
        // Full live OCCT kernel undo/redo + save-point + branching test.
        app.create_cad_part(OcctBrepPreset::ChamferedBlock)
            .expect("create ChamferedBlock");
        assert!(app.document_is_dirty(DocumentKind::Cad));
        app.mark_document_saved(DocumentKind::Cad);
        assert!(!app.document_is_dirty(DocumentKind::Cad));

        let h0 = cad_dim(&app, "h");
        let w0 = cad_dim(&app, "w");
        let v0 = cad_volume(&app);

        // Cannot undo past part creation.
        assert!(!app.can_undo_document(DocumentKind::Cad));
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::NothingToApply {
                document: DocumentKind::Cad
            }
        );

        let h1 = h0 * 1.5;
        app.cad_apply_dimension_edit("h", h1).unwrap();
        let v1 = cad_volume(&app);
        assert!(close_to(cad_dim(&app, "h"), h1));
        assert!(!close_to(v1, v0));
        assert!(app.document_is_dirty(DocumentKind::Cad));

        // Undo back to saved state clears dirty even though kernel revision incremented.
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Cad
            }
        );
        assert!(close_to(cad_dim(&app, "h"), h0));
        assert!(close_to(cad_volume(&app), v0));
        assert!(!app.document_is_dirty(DocumentKind::Cad));

        // Redo restores edit 1 and dirty; mark saved at edit 1 -> clean.
        assert_eq!(
            app.dispatch_document_redo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Cad
            }
        );
        assert!(app.document_is_dirty(DocumentKind::Cad));
        app.mark_document_saved(DocumentKind::Cad);
        assert!(!app.document_is_dirty(DocumentKind::Cad));

        // Edit 2 -> undo to save point (clean) -> undo past save point (dirty) -> branch (stays dirty).
        app.cad_apply_dimension_edit("w", w0 * 1.2).unwrap();
        assert!(app.document_is_dirty(DocumentKind::Cad));
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Cad
            }
        );
        assert!(!app.document_is_dirty(DocumentKind::Cad));
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Cad
            }
        );
        assert!(app.document_is_dirty(DocumentKind::Cad));
        assert!(app.cad_apply_dimension_edit("h", -5.0).is_err());
        assert!(app.can_redo_document(DocumentKind::Cad));
        app.cad_apply_dimension_edit("w", w0 * 0.9).unwrap();
        assert!(!app.can_redo_document(DocumentKind::Cad));
        assert!(app.document_is_dirty(DocumentKind::Cad));
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Cad
            }
        );
        assert!(app.document_is_dirty(DocumentKind::Cad));
    } else {
        // Without native OCCT, verify kernel CommandHistory integration through a real
        // parametric-cad PartSession wrapped in ActiveCadPart::Deferred:
        // - construction steps are never undone,
        // - undo_len / redo_len / bounded cap / revision-independent save points stay exact,
        // - attempting to execute undo on a deferred part fails closed with the OCCT error
        //   and never touches terrain.
        let mut session = build_pure_rust_cad_session();
        install_deferred_cad_session(&mut app, &session);

        // Newly installed part is dirty until marked saved; construction steps are not undoable.
        assert!(app.document_is_dirty(DocumentKind::Cad));
        assert!(!app.can_undo_document(DocumentKind::Cad));
        assert_eq!(app.document_undo_status(DocumentKind::Cad).undo_len, 0);
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::NothingToApply {
                document: DocumentKind::Cad
            }
        );

        app.mark_document_saved(DocumentKind::Cad);
        assert!(!app.document_is_dirty(DocumentKind::Cad));

        // Apply a real parametric dimension edit in the CAD kernel -> dirty, undo_len = 1.
        session
            .edit_dimension(FLANGE_SKETCH_ID, "flange_w", 150.0)
            .expect("edit flange_w");
        install_deferred_cad_session(&mut app, &session);
        assert!(app.document_is_dirty(DocumentKind::Cad));
        assert!(app.can_undo_document(DocumentKind::Cad));
        assert_eq!(app.document_undo_status(DocumentKind::Cad).undo_len, 1);

        // Dispatching undo on a DeferredCadPart without OCCT fails closed with a clear message.
        let terrain_before = capture_terrain(&app);
        let err = app.dispatch_document_undo().unwrap_err();
        assert!(
            err.contains("requires the native OCCT library"),
            "unexpected error: {err}"
        );
        assert_eq!(capture_terrain(&app), terrain_before);

        // Undoing in the CAD kernel increments `PartDocument::revision` while restoring the
        // authored document content and cursor -> save-point dirty check clears cleanly!
        session.undo().expect("kernel undo");
        install_deferred_cad_session(&mut app, &session);
        assert!(!app.document_is_dirty(DocumentKind::Cad));
        assert!(!app.can_undo_document(DocumentKind::Cad));
        assert!(app.can_redo_document(DocumentKind::Cad));
        assert_eq!(app.document_undo_status(DocumentKind::Cad).redo_len, 1);

        // Redoing restores dirty; applying a different edit after undo stays dirty at cursor+1.
        session.redo().expect("kernel redo");
        install_deferred_cad_session(&mut app, &session);
        assert!(app.document_is_dirty(DocumentKind::Cad));
        app.mark_document_saved(DocumentKind::Cad);
        assert!(!app.document_is_dirty(DocumentKind::Cad));

        session.undo().expect("undo past save point");
        install_deferred_cad_session(&mut app, &session);
        assert!(app.document_is_dirty(DocumentKind::Cad));

        session
            .edit_dimension(FLANGE_SKETCH_ID, "flange_w", 160.0)
            .expect("branch with new dimension");
        install_deferred_cad_session(&mut app, &session);
        assert!(app.document_is_dirty(DocumentKind::Cad));

        // Bounded cap on CAD kernel history clamps reported undo_len cleanly.
        app.set_document_undo_capacity(DocumentKind::Cad, 2)
            .unwrap();
        for w in [165.0, 170.0, 175.0] {
            session
                .edit_dimension(FLANGE_SKETCH_ID, "flange_w", w)
                .expect("edit flange_w");
        }
        install_deferred_cad_session(&mut app, &session);
        let status = app.document_undo_status(DocumentKind::Cad);
        assert_eq!(status.capacity, 2);
        assert_eq!(status.undo_len, 2);
        assert!(status.dirty);
    }
}

// ---------------------------------------------------------------------------
// 2. EDA document undo/redo (.bspcb2 board + selective routing + 16x10 grid)
// ---------------------------------------------------------------------------

#[test]
fn eda_document_undo_redo_board_routing_and_grid() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // Create a new .bspcb2 board through EDA undo history.
    assert!(
        app.eda_apply_undoable_edit(EdaEdit::NewBoard {
            name: "undo_test_board".into(),
            width_mm: 50.0,
            height_mm: 35.0,
        })
        .unwrap()
    );
    assert!(app.eda_board_doc().is_some());
    assert!(app.document_is_dirty(DocumentKind::Eda));

    // Configure fast deterministic router options and build 2-component net in a batch.
    let mut routed_base = app.eda_board_doc().unwrap().clone();
    routed_base.router_options = RouterOptions {
        grid_pitch_mm: 0.50,
        trace_width_mm: 0.25,
        clearance_mm: 0.20,
        via_pad_mm: 0.60,
        via_drill_mm: 0.30,
        via_cost: 4.0,
        bend_cost: 0.15,
        octilinear: true,
        max_ripup_passes: 8,
    };
    app.eda_apply_undoable_edit(EdaEdit::replace_board(Some(routed_base)))
        .unwrap();

    let j1 = make_two_pin_comp(
        "J1",
        "HDR-1x2",
        "PWR_IN",
        ("VCC", PinDirection::PowerOut),
        ("GND", PinDirection::Passive),
    );
    let r1 = make_two_pin_comp(
        "R1",
        "0805",
        "330R",
        ("1", PinDirection::Passive),
        ("2", PinDirection::Passive),
    );
    let j1_pads = default_pads_for_component(&j1, Layer::TopCopper).unwrap();
    let r1_pads = default_pads_for_component(&r1, Layer::TopCopper).unwrap();

    app.eda_apply_undoable_edit(EdaEdit::BoardBatch(vec![
        BoardEdit::AddComponentWithPlacement {
            component: j1,
            placement: FootprintPlacement {
                refdes: "J1".into(),
                x_mm: 10.0,
                y_mm: 18.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: j1_pads,
            },
        },
        BoardEdit::AddComponentWithPlacement {
            component: r1,
            placement: FootprintPlacement {
                refdes: "R1".into(),
                x_mm: 28.0,
                y_mm: 18.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: r1_pads,
            },
        },
        BoardEdit::AddNet(SchematicNet {
            name: "VCC".into(),
            pins: vec![PinRef::new("J1", "VCC"), PinRef::new("R1", "1")],
        }),
        BoardEdit::AddNet(SchematicNet {
            name: "GND".into(),
            pins: vec![PinRef::new("J1", "GND"), PinRef::new("R1", "2")],
        }),
    ]))
    .unwrap();

    // Route the board and snapshot it into undo history.
    let mut routed = app.eda_board_doc().unwrap().clone();
    let summary = routed.route().expect("route 2-component board");
    assert!(summary.routed_nets >= 2);
    let routed_traces = routed.board.traces.clone();
    assert!(!routed_traces.is_empty());
    app.eda_apply_undoable_edit(EdaEdit::replace_board(Some(routed)))
        .unwrap();
    app.mark_document_saved(DocumentKind::Eda);
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // Move R1 -> clears stale routing on affected nets.
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::MovePlacement {
        refdes: "R1".into(),
        x_mm: 32.0,
        y_mm: 20.0,
    }))
    .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert_eq!(
        app.eda_board_doc().unwrap().placement("R1").unwrap().x_mm,
        32.0
    );
    assert!(app.eda_board_doc().unwrap().board.traces.is_empty());

    // Add a keepout and mounting hole as a single undo group.
    app.eda_begin_undo_group("board_mechanics").unwrap();
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddKeepout(KeepoutZone {
        min_x_mm: 2.0,
        min_y_mm: 2.0,
        max_x_mm: 6.0,
        max_y_mm: 6.0,
        layer: Some(Layer::TopCopper),
    })))
    .unwrap();
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 45.0,
        y_mm: 30.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    app.eda_commit_undo_group().unwrap();
    assert_eq!(app.eda_board_doc().unwrap().board.keepouts.len(), 1);
    assert_eq!(app.eda_board_doc().unwrap().board.mounting_holes.len(), 1);

    // One undo reverts BOTH the keepout and mounting hole together.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert!(app.eda_board_doc().unwrap().board.keepouts.is_empty());
    assert!(app.eda_board_doc().unwrap().board.mounting_holes.is_empty());
    assert!(app.document_is_dirty(DocumentKind::Eda));

    // Second undo reverts the MovePlacement AND restores the exact routed traces!
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.eda_board_doc().unwrap().placement("R1").unwrap().x_mm,
        28.0
    );
    assert_eq!(app.eda_board_doc().unwrap().board.traces, routed_traces);
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // Invalid edit (pad cell on 16x10 grid or missing refdes) fails closed and keeps redo intact.
    assert!(
        app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 2, gy: 2 })
            .is_err()
    );
    assert!(
        app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::MovePlacement {
            refdes: "NO_SUCH".into(),
            x_mm: 10.0,
            y_mm: 10.0,
        }))
        .is_err()
    );
    assert!(!app.document_is_dirty(DocumentKind::Eda));
    assert!(app.can_redo_document(DocumentKind::Eda));

    // Redo re-applies the move and clears traces again.
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.eda_board_doc().unwrap().placement("R1").unwrap().x_mm,
        32.0
    );
    assert!(app.eda_board_doc().unwrap().board.traces.is_empty());
    assert!(app.document_is_dirty(DocumentKind::Eda));

    // Interactive 16x10 grid trace toggle + layer switch + clear traces undo/redo cleanly.
    let before_cell = app.workspace.interactive.eda.top_copper[4 * 16 + 5];
    assert!(
        app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 5, gy: 4 })
            .unwrap()
    );
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 5],
        !before_cell
    );

    assert!(app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);

    assert!(app.eda_apply_undoable_edit(EdaEdit::ClearTraces).unwrap());
    assert!(!app.workspace.interactive.eda.top_copper.iter().any(|&c| c));
    // Clearing already-empty traces is a no-op.
    assert!(!app.eda_apply_undoable_edit(EdaEdit::ClearTraces).unwrap());

    // Undo clear -> undo layer -> undo trace restores grid cell exactly.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 5],
        !before_cell
    );
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 5],
        before_cell
    );
}

// ---------------------------------------------------------------------------
// 3. Sim document undo/redo
// ---------------------------------------------------------------------------

#[test]
fn sim_document_undo_redo_and_groups() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    assert!(!app.document_is_dirty(DocumentKind::Sim));

    let initial_preset = app.workspace.interactive.sim.preset_idx;
    let initial_load = app.workspace.interactive.sim.load_kn;
    let initial_stiffness = app.workspace.interactive.sim.stiffness_gpa;
    let initial_length = app.workspace.interactive.sim.length_m;
    let initial_deflection = app.workspace.interactive.sim.max_deflection_mm;

    assert!(app.sim_apply_undoable_edit(SimEdit::SetLoad(45.0)).unwrap());
    assert_eq!(app.workspace.interactive.sim.load_kn, 45.0);
    assert!(app.workspace.interactive.sim.max_deflection_mm > initial_deflection);
    assert!(app.document_is_dirty(DocumentKind::Sim));

    // No-op edit returns false and does not pollute history.
    assert!(!app.sim_apply_undoable_edit(SimEdit::SetLoad(45.0)).unwrap());
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 1);

    // Invalid edits fail closed without mutating Sim state or history.
    assert!(app.sim_apply_undoable_edit(SimEdit::SetPreset(99)).is_err());
    assert!(
        app.sim_apply_undoable_edit(SimEdit::SetLoad(f32::NAN))
            .is_err()
    );
    assert!(
        app.sim_apply_undoable_edit(SimEdit::SetStiffness(-10.0))
            .is_err()
    );
    assert!(
        app.sim_apply_undoable_edit(SimEdit::SetLength(0.0))
            .is_err()
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 45.0);
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 1);

    // Group multiple parameter edits into one undoable step.
    app.sim_begin_undo_group("beam_setup").unwrap();
    assert!(app.sim_apply_undoable_edit(SimEdit::SetPreset(1)).unwrap());
    assert!(
        app.sim_apply_undoable_edit(SimEdit::ToggleSupportedStrip)
            .unwrap()
    );
    assert!(
        app.sim_apply_undoable_edit(SimEdit::SetStiffness(300.0))
            .unwrap()
    );
    assert!(
        app.sim_apply_undoable_edit(SimEdit::SetLength(3.5))
            .unwrap()
    );
    app.sim_commit_undo_group().unwrap();
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 2);
    assert_eq!(
        app.workspace.interactive.sim.preset_name(),
        "SUPPORTED_STRIP"
    );
    let grouped_deflection = app.workspace.interactive.sim.max_deflection_mm;

    // Aborted group rolls back completely.
    app.sim_begin_undo_group("aborted").unwrap();
    assert!(
        app.sim_apply_undoable_edit(SimEdit::AdjustLoad(10.0))
            .unwrap()
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 55.0);
    app.sim_abort_undo_group().unwrap();
    assert_eq!(app.workspace.interactive.sim.load_kn, 45.0);
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 2);

    // Undo grouped edit, then undo load edit -> exact initial state and clean!
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.preset_idx, initial_preset);
    assert_eq!(
        app.workspace.interactive.sim.stiffness_gpa,
        initial_stiffness
    );
    assert_eq!(app.workspace.interactive.sim.length_m, initial_length);
    assert_eq!(app.workspace.interactive.sim.load_kn, 45.0);
    assert!(app.document_is_dirty(DocumentKind::Sim));

    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, initial_load);
    assert_eq!(
        app.workspace.interactive.sim.max_deflection_mm,
        initial_deflection
    );
    assert!(!app.document_is_dirty(DocumentKind::Sim));
    assert!(!app.dirty_documents().contains(&StudioDoc::SimAnalysis));

    // Redo both steps restores the grouped beam setup identically.
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(
        app.workspace.interactive.sim.preset_name(),
        "SUPPORTED_STRIP"
    );
    assert_eq!(
        app.workspace.interactive.sim.max_deflection_mm,
        grouped_deflection
    );
    assert!(app.document_is_dirty(DocumentKind::Sim));
}

// ---------------------------------------------------------------------------
// 4. Audio pattern document undo/redo (preserving transient playback state)
// ---------------------------------------------------------------------------

#[test]
fn audio_pattern_undo_redo_preserves_live_playback_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    assert!(!app.document_is_dirty(DocumentKind::AudioPattern));

    // Start playback and move playhead to verify undo/redo never clobbers live transport.
    app.workspace.interactive.audio.playing = true;
    app.workspace.interactive.audio.playhead_step = 7;

    let step_before = app.workspace.interactive.audio.steps[0][1];
    let bpm_before = app.workspace.interactive.audio.bpm;
    let fx_before = app.workspace.interactive.audio.master_fx;
    let gain_before = app.workspace.interactive.audio.track_gain[2];

    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStep { track: 0, step: 1 })
            .unwrap()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(142.0))
            .unwrap()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetMasterFx(
            AudioMasterFx::WarmDrive
        ))
        .unwrap()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::AdjustTrackGain {
            track: 2,
            delta: -0.25,
        })
        .unwrap()
    );
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));

    // Invalid edits fail closed without touching pattern or history.
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStep { track: 4, step: 0 })
            .is_err()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStep { track: 0, step: 16 })
            .is_err()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(5.0))
            .is_err()
    );
    assert!(
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetTrackGain {
            track: 0,
            gain: 9.0,
        })
        .is_err()
    );
    assert_eq!(
        app.document_undo_status(DocumentKind::AudioPattern)
            .undo_len,
        4
    );

    // Undo all 4 edits while playback continues at playhead 11.
    app.workspace.interactive.audio.playhead_step = 11;
    for _ in 0..4 {
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::AudioPattern
            }
        );
    }
    assert_eq!(app.workspace.interactive.audio.steps[0][1], step_before);
    assert_eq!(app.workspace.interactive.audio.bpm, bpm_before);
    assert_eq!(app.workspace.interactive.audio.master_fx, fx_before);
    assert_eq!(app.workspace.interactive.audio.track_gain[2], gain_before);
    assert!(app.workspace.interactive.audio.playing);
    assert_eq!(app.workspace.interactive.audio.playhead_step, 11);
    assert!(!app.document_is_dirty(DocumentKind::AudioPattern));
    assert!(!app.dirty_documents().contains(&StudioDoc::Daw));

    // Redo all 4 edits restores every change without touching playback.
    for _ in 0..4 {
        assert_eq!(
            app.dispatch_document_redo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::AudioPattern
            }
        );
    }
    assert_eq!(app.workspace.interactive.audio.steps[0][1], !step_before);
    assert_eq!(app.workspace.interactive.audio.bpm, 142.0);
    assert_eq!(
        app.workspace.interactive.audio.master_fx,
        AudioMasterFx::WarmDrive
    );
    assert!((app.workspace.interactive.audio.track_gain[2] - (gain_before - 0.25)).abs() < 1e-6);
    assert!(app.workspace.interactive.audio.playing);
    assert_eq!(app.workspace.interactive.audio.playhead_step, 11);
}

// ---------------------------------------------------------------------------
// 5. Active-studio isolation: undo changes ONLY active document, NEVER terrain
// ---------------------------------------------------------------------------

#[test]
fn undo_changes_only_active_document_and_never_terrain() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // 1. Make real terrain edits (both sculpt brush AND placed entity) in DCC/Terrain.
    app.select_studio(StudioId::Dcc);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let placed_id = app
        .place_entity_at_norm(0.5, 0.5, LevelEntityKind::Crystal)
        .expect("place crystal on terrain");
    assert_eq!(app.placed_entities.len(), 1);
    assert_eq!(app.placed_entities[0].id, placed_id);
    assert!(app.sculpt_undo_len() >= 1);
    let terrain_before = capture_terrain(&app);

    // 2. Edit ALL FOUR documents.
    app.select_studio(StudioId::Cad);
    let use_live_occt = is_occt_available();
    let (cad_h0, cad_h1) = if use_live_occt {
        app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
        let h0 = cad_dim(&app, "h");
        let h1 = h0 + 10.0;
        app.cad_apply_dimension_edit("h", h1).unwrap();
        (h0, h1)
    } else {
        let f0 = f64::from(app.workspace.interactive.cad.fillet_r_m);
        app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.025))
            .unwrap();
        (f0, 0.025)
    };
    let cad_value = |app: &DesktopStudioApp| -> f64 {
        if use_live_occt {
            cad_dim(app, "h")
        } else {
            f64::from(app.workspace.interactive.cad.fillet_r_m)
        }
    };

    app.select_studio(StudioId::Eda);
    let eda_cell_before = app.workspace.interactive.eda.top_copper[4 * 16 + 6];
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 6, gy: 4 })
        .unwrap();

    app.select_studio(StudioId::SimAnalysis);
    let sim_load0 = app.workspace.interactive.sim.load_kn;
    app.sim_apply_undoable_edit(SimEdit::SetLoad(77.0)).unwrap();

    app.select_studio(StudioId::Audio);
    let audio_bpm0 = app.workspace.interactive.audio.bpm;
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(155.0))
        .unwrap();

    // 3. Undo while Audio is active -> ONLY Audio changes; CAD, EDA, Sim, Terrain untouched.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::AudioPattern
        }
    );
    // Repeated undo past empty still claims Audio and NEVER falls through to terrain!
    let extra = app.dispatch_document_undo().unwrap();
    assert_eq!(
        extra,
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::AudioPattern
        }
    );
    assert!(extra.is_handled());
    assert_eq!(app.workspace.interactive.audio.bpm, audio_bpm0);
    assert!(close_to(cad_value(&app), cad_h1));
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 6],
        !eda_cell_before
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 77.0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // 4. Undo while Sim is active -> ONLY Sim changes; CAD, EDA, Audio, Terrain untouched.
    app.select_studio(StudioId::SimAnalysis);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, sim_load0);
    assert!(close_to(cad_value(&app), cad_h1));
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 6],
        !eda_cell_before
    );
    assert_eq!(app.workspace.interactive.audio.bpm, audio_bpm0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // 5. Undo while EDA is active -> ONLY EDA changes; CAD, Sim, Audio, Terrain untouched.
    app.select_studio(StudioId::Eda);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 6],
        eda_cell_before
    );
    assert!(close_to(cad_value(&app), cad_h1));
    assert_eq!(app.workspace.interactive.sim.load_kn, sim_load0);
    assert_eq!(app.workspace.interactive.audio.bpm, audio_bpm0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // 6. Undo while CAD is active -> ONLY CAD changes; EDA, Sim, Audio, Terrain untouched.
    app.select_studio(StudioId::Cad);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Cad
        }
    );
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Cad
        }
    );
    assert!(close_to(cad_value(&app), cad_h0));
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 6],
        eda_cell_before
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, sim_load0);
    assert_eq!(app.workspace.interactive.audio.bpm, audio_bpm0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // 7. Redo while Sim is active -> ONLY Sim redoes; CAD/EDA/Audio/Terrain untouched.
    app.select_studio(StudioId::SimAnalysis);
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 77.0);
    assert!(close_to(cad_value(&app), cad_h0));
    assert_eq!(
        app.workspace.interactive.eda.top_copper[4 * 16 + 6],
        eda_cell_before
    );
    assert_eq!(app.workspace.interactive.audio.bpm, audio_bpm0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // 8. Non-owned studios return NotOwned and never touch any of the 4 documents or terrain.
    for studio in [
        StudioId::Dcc,
        StudioId::ImageTexture,
        StudioId::Media,
        StudioId::DevSelfHost,
        StudioId::Geo,
    ] {
        app.select_studio(studio);
        let u = app.dispatch_document_undo().unwrap();
        let r = app.dispatch_document_redo().unwrap();
        assert_eq!(u, UndoDispatchOutcome::NotOwned, "{studio:?}");
        assert_eq!(r, UndoDispatchOutcome::NotOwned, "{studio:?}");
        assert!(!u.is_handled());
        assert!(!r.is_handled());
    }
    assert_eq!(app.workspace.interactive.sim.load_kn, 77.0);
    assert_eq!(capture_terrain(&app), terrain_before);
}

// ---------------------------------------------------------------------------
// 6. Save points & dirty state across undo, redo, and new edits after undo
// ---------------------------------------------------------------------------

#[test]
fn save_points_and_dirty_state_across_all_history_backed_documents() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // --- EDA ---
    app.select_studio(StudioId::Eda);
    assert!(!app.document_is_dirty(DocumentKind::Eda));
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 4, gy: 4 })
        .unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 5, gy: 4 })
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Eda));
    app.mark_document_saved(DocumentKind::Eda);
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // Undo past save point -> dirty; redo back -> clean; new edit -> dirty.
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert!(app.redo_document(DocumentKind::Eda).unwrap());
    assert!(!app.document_is_dirty(DocumentKind::Eda));
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 6, gy: 4 })
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Eda));
    // Undo back to save point -> clean.
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(!app.document_is_dirty(DocumentKind::Eda));
    // Undo past save point, then branch with a new edit -> dirty stays true even at same depth!
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.document_is_dirty(DocumentKind::Eda));
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 7, gy: 4 })
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert!(!app.can_redo_document(DocumentKind::Eda));
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.document_is_dirty(DocumentKind::Eda));
    app.mark_document_saved(DocumentKind::Eda);
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // --- Sim ---
    app.select_studio(StudioId::SimAnalysis);
    app.sim_apply_undoable_edit(SimEdit::SetLoad(20.0)).unwrap();
    app.sim_apply_undoable_edit(SimEdit::SetLoad(30.0)).unwrap();
    app.mark_document_saved(DocumentKind::Sim);
    assert!(!app.document_is_dirty(DocumentKind::Sim));
    assert!(app.undo_document(DocumentKind::Sim).unwrap());
    assert!(app.document_is_dirty(DocumentKind::Sim));
    // Branch after undo past save point with a different value (35.0): depth matches old save
    // point (2), yet document MUST remain dirty!
    app.sim_apply_undoable_edit(SimEdit::SetLoad(35.0)).unwrap();
    assert!(app.document_is_dirty(DocumentKind::Sim));
    assert!(app.undo_document(DocumentKind::Sim).unwrap());
    assert!(app.document_is_dirty(DocumentKind::Sim));
    app.mark_document_saved(DocumentKind::Sim);
    assert!(!app.document_is_dirty(DocumentKind::Sim));

    // --- Audio pattern ---
    app.select_studio(StudioId::Audio);
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(110.0))
        .unwrap();
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(130.0))
        .unwrap();
    app.mark_document_saved(DocumentKind::AudioPattern);
    assert!(!app.document_is_dirty(DocumentKind::AudioPattern));
    assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));
    assert!(app.redo_document(DocumentKind::AudioPattern).unwrap());
    assert!(!app.document_is_dirty(DocumentKind::AudioPattern));
    assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(135.0))
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));
    assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));

    app.mark_all_documents_saved();
    assert!(!app.any_document_is_dirty());
}

// ---------------------------------------------------------------------------
// 7. Bounded history limits across all four domains
// ---------------------------------------------------------------------------

#[test]
fn bounded_history_cap_behaves_cleanly_for_all_four_documents() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // Default capacity matches DEFAULT_DOCUMENT_UNDO_CAPACITY and rejects 0.
    for kind in DocumentKind::ALL {
        assert_eq!(
            app.document_undo_status(kind).capacity,
            DEFAULT_DOCUMENT_UNDO_CAPACITY
        );
        assert!(app.set_document_undo_capacity(kind, 0).is_err());
    }
    assert!(app.set_all_document_undo_capacities(0).is_err());

    // Configure a tight cap of 3 across all four documents.
    app.set_all_document_undo_capacities(3).unwrap();

    // --- Sim bounded cap ---
    app.select_studio(StudioId::SimAnalysis);
    app.mark_document_saved(DocumentKind::Sim);
    for i in 1..=6 {
        app.sim_apply_undoable_edit(SimEdit::SetLoad(10.0 + i as f32 * 5.0))
            .unwrap();
    }
    let sim_status = app.document_undo_status(DocumentKind::Sim);
    assert_eq!(sim_status.capacity, 3);
    assert_eq!(sim_status.undo_len, 3);
    assert_eq!(sim_status.redo_len, 0);
    assert_eq!(sim_status.dropped, 3);
    assert!(sim_status.dirty);

    // Can undo exactly 3 times (stopping at edit #3 -> load = 25.0); save point at 0 was evicted.
    for _ in 0..3 {
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Sim
            }
        );
    }
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 25.0);
    assert!(
        app.document_is_dirty(DocumentKind::Sim),
        "evicted save point must not falsely clear dirty"
    );
    // Redo 3 times returns to edit #6 (load = 40.0).
    for _ in 0..3 {
        assert_eq!(
            app.dispatch_document_redo().unwrap(),
            UndoDispatchOutcome::Applied {
                document: DocumentKind::Sim
            }
        );
    }
    assert_eq!(app.workspace.interactive.sim.load_kn, 40.0);

    // --- Audio pattern bounded cap ---
    app.select_studio(StudioId::Audio);
    app.mark_document_saved(DocumentKind::AudioPattern);
    for i in 1..=6 {
        app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(100.0 + i as f32 * 5.0))
            .unwrap();
    }
    let audio_status = app.document_undo_status(DocumentKind::AudioPattern);
    assert_eq!(audio_status.undo_len, 3);
    assert_eq!(audio_status.dropped, 3);
    for _ in 0..3 {
        assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());
    }
    assert!(!app.undo_document(DocumentKind::AudioPattern).unwrap());
    assert_eq!(app.workspace.interactive.audio.bpm, 115.0);
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));

    // --- EDA bounded cap ---
    app.select_studio(StudioId::Eda);
    app.mark_document_saved(DocumentKind::Eda);
    for col in 3..=8 {
        app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: col, gy: 4 })
            .unwrap();
    }
    let eda_status = app.document_undo_status(DocumentKind::Eda);
    assert_eq!(eda_status.undo_len, 3);
    assert_eq!(eda_status.dropped, 3);
    for _ in 0..3 {
        assert!(app.undo_document(DocumentKind::Eda).unwrap());
    }
    assert!(!app.undo_document(DocumentKind::Eda).unwrap());
    // Columns 3..=5 remain toggled (dropped below cap); columns 6..=8 were undone.
    for col in 3..=5 {
        assert!(app.workspace.interactive.eda.top_copper[4 * 16 + col]);
    }
    for col in 6..=8 {
        assert!(!app.workspace.interactive.eda.top_copper[4 * 16 + col]);
    }
    assert!(app.document_is_dirty(DocumentKind::Eda));

    // --- CAD bounded cap ---
    app.select_studio(StudioId::Cad);
    if is_occt_available() {
        app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
        app.mark_document_saved(DocumentKind::Cad);
        let base_h = cad_dim(&app, "h");
        for i in 1..=5 {
            app.cad_apply_dimension_edit("h", base_h + i as f64 * 4.0)
                .unwrap();
        }
        let cad_status = app.document_undo_status(DocumentKind::Cad);
        assert_eq!(cad_status.capacity, 3);
        assert_eq!(cad_status.undo_len, 3);
        assert_eq!(cad_status.dropped, 2);
        assert!(cad_status.dirty);

        for _ in 0..3 {
            assert_eq!(
                app.dispatch_document_undo().unwrap(),
                UndoDispatchOutcome::Applied {
                    document: DocumentKind::Cad
                }
            );
        }
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::NothingToApply {
                document: DocumentKind::Cad
            }
        );
        assert!(close_to(cad_dim(&app, "h"), base_h + 8.0));
        assert!(app.document_is_dirty(DocumentKind::Cad));

        for _ in 0..3 {
            assert_eq!(
                app.dispatch_document_redo().unwrap(),
                UndoDispatchOutcome::Applied {
                    document: DocumentKind::Cad
                }
            );
        }
        assert!(close_to(cad_dim(&app, "h"), base_h + 20.0));
    } else {
        app.mark_document_saved(DocumentKind::Cad);
        for i in 1..=5 {
            app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.004 * i as f32))
                .unwrap();
        }
        let cad_status = app.document_undo_status(DocumentKind::Cad);
        assert_eq!(cad_status.capacity, 3);
        assert_eq!(cad_status.undo_len, 3);
        assert_eq!(cad_status.dropped, 2);
        assert!(cad_status.dirty);

        for _ in 0..3 {
            assert_eq!(
                app.dispatch_document_undo().unwrap(),
                UndoDispatchOutcome::Applied {
                    document: DocumentKind::Cad
                }
            );
        }
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::NothingToApply {
                document: DocumentKind::Cad
            }
        );
        assert!(close_to(
            f64::from(app.workspace.interactive.cad.fillet_r_m),
            0.008
        ));
        assert!(app.document_is_dirty(DocumentKind::Cad));

        for _ in 0..3 {
            assert_eq!(
                app.dispatch_document_redo().unwrap(),
                UndoDispatchOutcome::Applied {
                    document: DocumentKind::Cad
                }
            );
        }
        assert!(close_to(
            f64::from(app.workspace.interactive.cad.fillet_r_m),
            0.020
        ));
    }
}

#[test]
fn tracked_history_standalone_save_point_and_eviction_invariants() {
    let mut doc = EdaDocumentState::default();
    let mut history = TrackedHistory::<EdaDocumentState>::new(2).unwrap();
    assert!(!history.is_dirty());
    assert_eq!(history.logical_pos(), 0);
    assert_eq!(history.saved_pos(), Some(0));

    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleLayer)),
        )
        .unwrap();
    assert_eq!(doc.interactive.active_layer, 1);
    assert!(history.is_dirty());
    history.mark_saved();
    assert!(!history.is_dirty());
    assert_eq!(history.saved_pos(), Some(1));

    // Two more edits push pos from 1 -> 3 with capacity 2 (dropped = 1).
    // Saved pos (1) == dropped (1) is STILL reachable via 2 undos!
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 4, gy: 4 })),
        )
        .unwrap();
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 5, gy: 4 })),
        )
        .unwrap();
    assert_eq!(history.dropped(), 1);
    assert_eq!(history.saved_pos(), Some(1));
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(history.is_dirty());
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(
        !history.is_dirty(),
        "undoing back to dropped == saved_pos restores clean"
    );

    // Redo both, then push one more edit: dropped becomes 2 > saved_pos (1) -> evicted!
    assert!(history.try_redo(&mut doc).unwrap());
    assert!(history.try_redo(&mut doc).unwrap());
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 6, gy: 4 })),
        )
        .unwrap();
    assert_eq!(history.dropped(), 2);
    assert_eq!(history.saved_pos(), None);
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(!history.try_undo(&mut doc).unwrap());
    assert!(history.is_dirty());
}

#[test]
fn sub_editor_and_playtest_guards_protect_documents_and_terrain() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // Seed terrain with an undoable edit so any accidental fallthrough would be visible.
    app.select_studio(StudioId::Dcc);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let terrain_before = capture_terrain(&app);

    // Seed Sim with an undoable edit, then open the Motor sub-tab.
    app.select_studio(StudioId::SimAnalysis);
    app.sim_apply_undoable_edit(SimEdit::SetLoad(62.0)).unwrap();
    assert_eq!(app.active_undo_document(), Some(DocumentKind::Sim));

    app.execute_mode_ui_action(desktop_studio::modes_ui::ModeUiAction::Motor(
        desktop_studio::motor_panel::MotorAction::Toggle,
    ))
    .expect("open Motor sub-tab");
    assert_eq!(app.studio_owns_document_undo(), Some(DocumentKind::Sim));
    assert_eq!(app.active_undo_document(), None);
    let outcome = app.dispatch_document_undo().unwrap();
    assert_eq!(
        outcome,
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert!(outcome.is_handled());
    assert_eq!(app.workspace.interactive.sim.load_kn, 62.0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // Close Motor sub-tab -> Sim document undo works again.
    app.execute_mode_ui_action(desktop_studio::modes_ui::ModeUiAction::Motor(
        desktop_studio::motor_panel::MotorAction::Toggle,
    ))
    .expect("close Motor sub-tab");
    assert_eq!(app.active_undo_document(), Some(DocumentKind::Sim));

    // Open Sim Suite panel -> Sim document undo & redo are blocked without touching Sim or terrain.
    app.execute_mode_ui_action(desktop_studio::modes_ui::ModeUiAction::SimSuite(
        desktop_studio::sim_suite_panel::SimSuiteAction::Toggle,
    ))
    .expect("open Sim Suite panel");
    assert!(app.showing_sim_suite());
    assert_eq!(app.studio_owns_document_undo(), Some(DocumentKind::Sim));
    assert_eq!(app.active_undo_document(), None);
    let suite_undo = app.dispatch_document_undo().unwrap();
    assert_eq!(
        suite_undo,
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert!(suite_undo.is_handled());
    let suite_redo = app.dispatch_document_redo().unwrap();
    assert_eq!(
        suite_redo,
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert!(suite_redo.is_handled());
    assert_eq!(app.workspace.interactive.sim.load_kn, 62.0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // Close Sim Suite panel -> Sim document undo works again.
    app.execute_mode_ui_action(desktop_studio::modes_ui::ModeUiAction::SimSuite(
        desktop_studio::sim_suite_panel::SimSuiteAction::Toggle,
    ))
    .expect("close Sim Suite panel");
    assert!(!app.showing_sim_suite());
    assert_eq!(app.active_undo_document(), Some(DocumentKind::Sim));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_ne!(app.workspace.interactive.sim.load_kn, 62.0);
    assert_eq!(capture_terrain(&app), terrain_before);

    // During playtest in Audio Studio, document undo claims Audio without mutating pattern or terrain.
    app.select_studio(StudioId::Audio);
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(148.0))
        .unwrap();
    assert!(app.toggle_playtest());
    assert_eq!(
        app.studio_owns_document_undo(),
        Some(DocumentKind::AudioPattern)
    );
    assert_eq!(app.active_undo_document(), None);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::AudioPattern
        }
    );
    assert_eq!(app.workspace.interactive.audio.bpm, 148.0);
    assert_eq!(capture_terrain(&app), terrain_before);
}

// ---------------------------------------------------------------------------
// 8. Stale history protection: project load, eda_doc_open / set_eda_board_doc,
//    and direct untracked edits never allow undo to clobber live content
// ---------------------------------------------------------------------------

#[test]
fn project_load_drops_stale_history_and_never_restores_previous_document() {
    let dir = TempTestDir::new("project-load");
    let proj_path = dir.path().join("project_a.bssession");

    // Author Project A across CAD panel, EDA (.bspcb2 + 16x10 grid), Sim, and Audio.
    let mut author = DesktopStudioApp::new_cpu_preview();
    author
        .cad_apply_panel_edit(CadPanelEdit::SetFillet(0.022))
        .unwrap();
    author
        .eda_apply_undoable_edit(EdaEdit::NewBoard {
            name: "project_a_board".into(),
            width_mm: 60.0,
            height_mm: 40.0,
        })
        .unwrap();
    author
        .eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 6, gy: 4 })
        .unwrap();
    author
        .sim_apply_undoable_edit(SimEdit::SetLoad(37.5))
        .unwrap();
    author
        .audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(136.0))
        .unwrap();
    author.save_project_as(&proj_path).expect("save Project A");

    // Build a separate app session with active undo AND redo history in all four domains.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.005))
        .unwrap();
    app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.009))
        .unwrap();
    assert!(app.undo_document(DocumentKind::Cad).unwrap());

    app.eda_apply_undoable_edit(EdaEdit::NewBoard {
        name: "stale_board".into(),
        width_mm: 30.0,
        height_mm: 20.0,
    })
    .unwrap();
    // The authored PCB and scratch grid have independent undo stacks. Leave
    // one undo and one redo on each, with the grid selected at load time.
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 10.0,
        y_mm: 10.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    let pcb = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((pcb.undo_len, pcb.redo_len), (1, 1));
    assert_eq!(app.eda_board_doc().unwrap().name, "stale_board");
    assert!(app.eda_board_doc().unwrap().board.mounting_holes.is_empty());

    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 5, gy: 4 })
        .unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 4, gy: 4 })
        .unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    let grid = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((grid.undo_len, grid.redo_len), (1, 1));
    assert!(app.workspace.interactive.eda.top_copper[4 * 16 + 5]);
    assert!(!app.workspace.interactive.eda.top_copper[4 * 16 + 4]);

    app.sim_apply_undoable_edit(SimEdit::SetLoad(72.0)).unwrap();
    app.sim_apply_undoable_edit(SimEdit::SetLoad(84.0)).unwrap();
    assert!(app.undo_document(DocumentKind::Sim).unwrap());

    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(158.0))
        .unwrap();
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(172.0))
        .unwrap();
    assert!(app.undo_document(DocumentKind::AudioPattern).unwrap());

    for kind in DocumentKind::ALL {
        assert!(app.can_undo_document(kind), "{kind:?} should have undo");
        assert!(app.can_redo_document(kind), "{kind:?} should have redo");
    }

    // Direct in-place loading replaces the documents and both EDA stacks.
    app.load_session_from_path(&proj_path)
        .expect("load Project A into existing session");

    // Old steps must be unavailable on the first status query and dispatch.
    for kind in DocumentKind::ALL {
        let status = app.document_undo_status(kind);
        assert!(!status.can_undo, "{kind:?} stale undo must be hidden");
        assert!(!status.can_redo, "{kind:?} stale redo must be hidden");
        assert_eq!(status.undo_len, 0, "{kind:?}");
        assert_eq!(status.redo_len, 0, "{kind:?}");
        assert!(status.dirty, "{kind:?} save point must be unknown");
        assert!(!app.can_undo_document(kind), "{kind:?}");
        assert!(!app.can_redo_document(kind), "{kind:?}");

        app.select_studio(kind.studio_id());
        assert_eq!(
            app.dispatch_document_undo().unwrap(),
            UndoDispatchOutcome::NothingToApply { document: kind }
        );
        assert_eq!(
            app.dispatch_document_redo().unwrap(),
            UndoDispatchOutcome::NothingToApply { document: kind }
        );
    }

    // Project A's authored documents remain completely intact (never clobbered by stale history).
    assert!(close_to(
        f64::from(app.workspace.interactive.cad.fillet_r_m),
        0.022
    ));
    assert_eq!(
        app.eda_board_doc().expect("Project A board").name,
        "project_a_board"
    );
    assert!(app.workspace.interactive.eda.top_copper[4 * 16 + 6]);
    assert!(!app.workspace.interactive.eda.top_copper[4 * 16 + 5]);
    assert!(!app.workspace.interactive.eda.top_copper[4 * 16 + 4]);
    assert_eq!(app.workspace.interactive.sim.load_kn, 37.5);
    assert_eq!(app.workspace.interactive.audio.bpm, 136.0);

    // The loaded PCB is selected first. Return to the grid and exhaust the
    // new edit to make sure the previous grid history cannot resurface.
    assert!(app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap());
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(!app.undo_document(DocumentKind::Eda).unwrap());
    let grid = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((grid.undo_len, grid.redo_len), (0, 1));
    assert_eq!(
        app.workspace.interactive.eda.top_copper,
        author.workspace.interactive.eda.top_copper
    );
    assert_eq!(app.eda_board_doc(), author.eda_board_doc());

    // Clearing all document histories as a load baseline marks Project A clean with empty stacks.
    app.clear_all_document_histories(true);
    assert!(!app.any_document_is_dirty());

    // Opening Project A into a clean app via `open_project` also never restores default state.
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened
        .open_project(&proj_path)
        .expect("open Project A on fresh app");
    reopened.select_studio(StudioId::SimAnalysis);
    assert_eq!(
        reopened.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(reopened.workspace.interactive.sim.load_kn, 37.5);

    // Even if a caller calls `mark_all_documents_saved()` after replacing documents, stale
    // history is dropped before marking saved so undo still cannot overwrite the loaded content.
    reopened
        .sim_apply_undoable_edit(SimEdit::SetLoad(99.0))
        .unwrap();
    reopened
        .load_session_from_path(&proj_path)
        .expect("reload Project A");
    reopened.select_studio(StudioId::SimAnalysis);
    reopened.mark_all_documents_saved();
    assert!(!reopened.any_document_is_dirty());
    assert!(!reopened.can_undo_document(DocumentKind::Sim));
    assert_eq!(
        reopened.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(reopened.workspace.interactive.sim.load_kn, 37.5);
}

fn eda_history_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app.eda_apply_undoable_edit(EdaEdit::NewBoard {
        name: "old".into(),
        width_mm: 60.0,
        height_mm: 40.0,
    })
    .unwrap();
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 10.0,
        y_mm: 10.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    let pcb = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((pcb.undo_len, pcb.redo_len), (1, 1));
    app
}

fn assert_eda_replaced(app: &mut DesktopStudioApp) {
    let state = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((state.undo_len, state.redo_len), (0, 0));
    assert!(!app.undo_document(DocumentKind::Eda).unwrap());
    assert!(!app.redo_document(DocumentKind::Eda).unwrap());
}

#[test]
fn eda_replacement_reopening_identical_board_drops_both_directions() {
    let dir = TempTestDir::new("same-board");
    let file = dir.path().join("copy.bspcb2");
    let mut app = eda_history_app();
    let board = app.eda_board_doc().unwrap().clone();
    let open = format!("eda_doc_open {}", file.display());
    let prior = app.document_undo_status(DocumentKind::Eda);
    assert!(app.run_script_text(&open).is_err());
    assert_eq!(app.document_undo_status(DocumentKind::Eda), prior);
    board.save_new(&file).unwrap();
    app.run_script_text(&open).unwrap();
    assert_eda_replaced(&mut app);
    assert_eq!(app.eda_board_doc(), Some(&board));
}

#[test]
fn eda_replacement_reopening_identical_grid_preserves_the_pcb_stack_only() {
    let dir = TempTestDir::new("same-grid");
    let file = dir.path().join("copy.bspcb");
    let mut app = eda_history_app();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 5, gy: 4 })
        .unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    let grid = app.document_undo_status(DocumentKind::Eda);
    assert_eq!((grid.undo_len, grid.redo_len), (1, 1));
    let open = format!("eda_open {}", file.display());
    assert!(app.run_script_text(&open).is_err());
    assert_eq!(app.document_undo_status(DocumentKind::Eda), grid);
    app.run_script_text(&format!("eda_save {}", file.display()))
        .unwrap();
    app.run_script_text(&open).unwrap();
    assert_eda_replaced(&mut app);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);

    app.eda_apply_undoable_edit(EdaEdit::NewBoard {
        name: "another".into(),
        width_mm: 45.0,
        height_mm: 35.0,
    })
    .unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert_eq!(app.eda_board_doc().unwrap().name, "old");
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.eda_board_doc().is_none());
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
}

fn palette_open_board(app: &mut DesktopStudioApp, file: &std::path::Path) {
    use desktop_studio::win32_host::HostEvent;
    use editor_shell::hotkey::Chord;
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    app.command_palette.type_text("eda_doc_open");
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(
        app.command_palette.argument_entry(),
        Some(("eda_doc_open", ""))
    );
    app.command_palette.type_text(&file.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
}

#[test]
fn eda_replacement_palette_open_never_undoes_to_previous_file() {
    let dir = TempTestDir::new("palette-board");
    let file = dir.path().join("next.bspcb2");
    let mut app = eda_history_app();
    app.run_script_text(&format!(
        "eda_doc_save {}",
        dir.path().join("old.bspcb2").display()
    ))
    .unwrap();
    let other = EdaBoardDocument::new("next", 55.0, 40.0).unwrap();
    other.save_new(&file).unwrap();
    palette_open_board(&mut app, &file);
    assert!(!app.command_palette.is_open(), "{}", app.mode_status);
    assert_eq!(app.eda_board_doc(), Some(&other));
    assert_eda_replaced(&mut app);
    assert_eq!(app.eda_board_doc(), Some(&other));
}

#[test]
fn eda_replacement_palette_preserves_an_unsaved_board_and_its_history() {
    let dir = TempTestDir::new("palette-unsaved");
    let file = dir.path().join("next.bspcb2");
    EdaBoardDocument::new("next", 55.0, 40.0)
        .unwrap()
        .save_new(&file)
        .unwrap();
    let mut app = eda_history_app();
    let before = app.document_undo_status(DocumentKind::Eda);
    palette_open_board(&mut app, &file);
    assert_eq!(app.eda_board_doc().unwrap().name, "old");
    assert!(
        app.mode_status.contains("Save the board"),
        "{}",
        app.mode_status
    );
    assert_eq!(app.document_undo_status(DocumentKind::Eda), before);
}

#[test]
fn eda_replacement_project_installs_both_sides_of_a_matching_draft() {
    use desktop_studio::project_docs::eda_board;
    let mut app = eda_history_app();
    app.eda_begin_undo_group("two edits").unwrap();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 10.0,
        y_mm: 10.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    let captured = eda_board::capture(&app).unwrap().unwrap();
    eda_board::install(&mut app, eda_board::prepare(&captured).unwrap());
    assert!(app.eda_abort_undo_group().is_err());
    assert_eda_replaced(&mut app);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    assert_eq!(app.eda_board_doc().unwrap().board.mounting_holes.len(), 1);
    assert_eq!(eda_board::capture(&app).unwrap().unwrap(), captured);
}

#[test]
fn eda_replacement_same_value_host_install_drops_only_board_steps() {
    let mut app = eda_history_app();
    let board = app.eda_board_doc().unwrap().clone();
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    app.set_eda_board_doc(Some(board.clone()));
    assert_eda_replaced(&mut app);
    app.eda_apply_undoable_edit(EdaEdit::ToggleLayer).unwrap();
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert!(app.undo_document(DocumentKind::Eda).unwrap());
    assert_eq!(app.workspace.interactive.eda.active_layer, 0);
    assert_eq!(app.eda_board_doc(), Some(&board));
}

#[test]
fn eda_doc_open_and_set_eda_board_doc_invalidate_stale_eda_history() {
    let dir = TempTestDir::new("eda-replace");
    let board_c_path = dir.path().join("board_c.bspcb2");

    let board_c = EdaBoardDocument::new("board_c", 70.0, 45.0).expect("build board_c");
    board_c
        .save_new(&board_c_path)
        .expect("save board_c.bspcb2");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);

    // Create board A via tracked undo history and edit it.
    app.eda_apply_undoable_edit(EdaEdit::NewBoard {
        name: "board_a".into(),
        width_mm: 50.0,
        height_mm: 35.0,
    })
    .unwrap();
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 10.0,
        y_mm: 10.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    app.mark_document_saved(DocumentKind::Eda);
    assert!(app.can_undo_document(DocumentKind::Eda));
    assert!(!app.document_is_dirty(DocumentKind::Eda));

    // Replace board via `set_eda_board_doc` -> stale history must be dropped and dirty = true.
    let board_b = EdaBoardDocument::new("board_b", 55.0, 38.0).expect("build board_b");
    app.set_eda_board_doc(Some(board_b));
    let status = app.document_undo_status(DocumentKind::Eda);
    assert!(!status.can_undo);
    assert!(!status.can_redo);
    assert_eq!(status.undo_len, 0);
    assert!(status.dirty);
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(app.eda_board_doc().unwrap().name, "board_b");

    // Make a tracked edit on board B so undo history is non-empty again, then open board C
    // through `eda_doc_open`.
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 12.0,
        y_mm: 12.0,
        drill_mm: 3.0,
    })))
    .unwrap();
    assert!(app.can_undo_document(DocumentKind::Eda));

    app.run_script_text(&format!("eda_doc_open {}\n", board_c_path.display()))
        .expect("run eda_doc_open");
    assert_eq!(app.eda_board_doc().unwrap().name, "board_c");
    assert!(!app.can_undo_document(DocumentKind::Eda));
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Eda
        }
    );
    assert_eq!(app.eda_board_doc().unwrap().name, "board_c");

    // Clearing the board via `set_eda_board_doc(None)` after tracked edits must not let undo
    // resurrect the closed board.
    app.eda_apply_undoable_edit(EdaEdit::Board(BoardEdit::AddMountingHole(MountingHole {
        x_mm: 20.0,
        y_mm: 20.0,
        drill_mm: 3.2,
    })))
    .unwrap();
    assert!(app.can_undo_document(DocumentKind::Eda));
    app.set_eda_board_doc(None);
    assert!(!app.can_undo_document(DocumentKind::Eda));
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Eda
        }
    );
    assert!(app.eda_board_doc().is_none());
}

#[test]
fn direct_untracked_edit_drops_stale_history_and_preserves_direct_change() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // --- Sim direct untracked edit ---
    app.select_studio(StudioId::SimAnalysis);
    app.sim_apply_undoable_edit(SimEdit::SetLoad(40.0)).unwrap();
    app.mark_document_saved(DocumentKind::Sim);
    assert!(app.can_undo_document(DocumentKind::Sim));
    assert!(!app.document_is_dirty(DocumentKind::Sim));

    // Untracked direct mutation bypasses `document_undo`.
    app.workspace.interactive.sim.load_kn = 91.0;
    app.workspace.interactive.sim.solve_fem();
    assert!(!app.can_undo_document(DocumentKind::Sim));
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 0);
    assert!(app.document_is_dirty(DocumentKind::Sim));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 91.0);

    // Subsequent tracked edit builds on the direct edit; undoing returns to 91.0 (not 40.0),
    // and stays dirty because the save point is unknown.
    app.sim_apply_undoable_edit(SimEdit::SetLoad(110.0))
        .unwrap();
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, 91.0);
    assert!(app.document_is_dirty(DocumentKind::Sim));

    // Direct untracked edit while an undo group is open drops the stale group safely so
    // abort/commit cannot clobber the direct edit.
    app.sim_begin_undo_group("mid_group_direct").unwrap();
    app.sim_apply_undoable_edit(SimEdit::SetLoad(120.0))
        .unwrap();
    app.workspace.interactive.sim.load_kn = 135.0;
    app.workspace.interactive.sim.solve_fem();
    assert!(app.sim_abort_undo_group().is_err());
    assert_eq!(app.workspace.interactive.sim.load_kn, 135.0);

    // --- Audio pattern direct untracked edit ---
    app.select_studio(StudioId::Audio);
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(132.0))
        .unwrap();
    app.workspace.interactive.audio.bpm = 166.0;
    assert!(!app.can_undo_document(DocumentKind::AudioPattern));
    assert!(app.document_is_dirty(DocumentKind::AudioPattern));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::AudioPattern
        }
    );
    assert_eq!(app.workspace.interactive.audio.bpm, 166.0);

    // --- CAD panel direct untracked edit ---
    app.select_studio(StudioId::Cad);
    app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.020))
        .unwrap();
    app.workspace.interactive.cad.fillet_r_m = 0.029;
    assert!(!app.can_undo_document(DocumentKind::Cad));
    assert!(app.document_is_dirty(DocumentKind::Cad));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Cad
        }
    );
    assert!(close_to(
        f64::from(app.workspace.interactive.cad.fillet_r_m),
        0.029
    ));

    // --- EDA grid direct untracked edit ---
    app.select_studio(StudioId::Eda);
    app.eda_apply_undoable_edit(EdaEdit::ToggleTrace { gx: 5, gy: 4 })
        .unwrap();
    let direct_idx = 4 * 16 + 7;
    app.workspace.interactive.eda.top_copper[direct_idx] = true;
    assert!(!app.can_undo_document(DocumentKind::Eda));
    assert!(app.document_is_dirty(DocumentKind::Eda));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Eda
        }
    );
    assert!(app.workspace.interactive.eda.top_copper[direct_idx]);
    assert!(app.workspace.interactive.eda.top_copper[4 * 16 + 5]);
}

// ---------------------------------------------------------------------------
// 9. Open undo groups: immediate dirty state, save during/after group,
//    and refusing capacity changes while a group is open
// ---------------------------------------------------------------------------

#[test]
fn open_undo_group_dirty_save_and_capacity_semantics() {
    // --- Standalone TrackedHistory group dirty / save / capacity checks ---
    let mut doc = EdaDocumentState::default();
    let mut history = TrackedHistory::<EdaDocumentState>::new(8).unwrap();
    assert!(!history.is_dirty());
    assert!(!history.is_group_active());

    // Opening an empty group keeps document clean until an edit executes.
    history.begin_group("g1").unwrap();
    assert!(history.is_group_active());
    assert_eq!(history.open_group_len(), 0);
    assert!(!history.is_dirty());

    // First edit inside open group marks dirty IMMEDIATELY (before commit).
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 4, gy: 4 })),
        )
        .unwrap();
    assert!(history.is_dirty());
    assert_eq!(history.open_group_len(), 1);
    assert_eq!(history.undo_len(), 0);

    // Changing capacity while a group is active is refused and preserves open group steps.
    assert_eq!(history.set_capacity(4), Err(UndoError::GroupActive));
    assert_eq!(history.capacity(), 8);
    assert!(history.is_group_active());
    assert_eq!(history.open_group_len(), 1);
    assert!(history.is_dirty());

    // Aborting rolls back edit 1 and restores cleanliness (save point was before the group).
    history.abort_group(&mut doc).unwrap();
    assert!(!history.is_group_active());
    assert!(!history.is_dirty());
    assert!(!doc.interactive.top_copper[4 * 16 + 4]);

    // Case A: Save during an open group, then commit with no further edits -> stays clean!
    history.begin_group("save_then_commit").unwrap();
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 4, gy: 4 })),
        )
        .unwrap();
    assert!(history.is_dirty());
    history.mark_saved();
    assert!(!history.is_dirty());
    assert_eq!(history.saved_pos(), None);
    history.commit_group().unwrap();
    assert!(!history.is_group_active());
    assert!(!history.is_dirty());
    assert_eq!(history.saved_pos(), Some(1));
    // Undoing the committed group makes it dirty; redoing returns to clean.
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(history.is_dirty());
    assert!(history.try_redo(&mut doc).unwrap());
    assert!(!history.is_dirty());

    // Case B: Save mid-group, then apply another edit in the same group -> dirty immediately,
    // stays dirty after commit AND after undo (because undo skips past the mid-group save).
    history.begin_group("save_mid_group").unwrap();
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 5, gy: 4 })),
        )
        .unwrap();
    assert!(history.is_dirty());
    history.mark_saved();
    assert!(!history.is_dirty());
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 6, gy: 4 })),
        )
        .unwrap();
    assert!(history.is_dirty());
    history.commit_group().unwrap();
    assert!(history.is_dirty());
    assert!(history.try_undo(&mut doc).unwrap());
    assert!(history.is_dirty());
    // Saving after the group marks the current post-undo state clean.
    history.mark_saved();
    assert!(!history.is_dirty());

    // Case C: Save during a group, then abort -> rolls back saved edit, so dirty = true!
    history.begin_group("save_then_abort").unwrap();
    history
        .execute(
            &mut doc,
            Box::new(EdaEditCommand::new(EdaEdit::ToggleTrace { gx: 7, gy: 4 })),
        )
        .unwrap();
    history.mark_saved();
    assert!(!history.is_dirty());
    history.abort_group(&mut doc).unwrap();
    assert!(history.is_dirty());
    assert!(!doc.interactive.top_copper[4 * 16 + 7]);

    // Capacity change succeeds once no group is active.
    history.set_capacity(4).unwrap();
    assert_eq!(history.capacity(), 4);
    assert!(history.is_dirty());
}

#[test]
fn app_level_open_group_dirty_save_and_capacity_guards() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let initial_load = app.workspace.interactive.sim.load_kn;
    let initial_length = app.workspace.interactive.sim.length_m;
    assert!(!app.document_is_dirty(DocumentKind::Sim));

    // Begin group + edit -> dirty immediately before commit.
    app.sim_begin_undo_group("beam_edit").unwrap();
    assert!(!app.document_is_dirty(DocumentKind::Sim));
    app.sim_apply_undoable_edit(SimEdit::SetLoad(52.0)).unwrap();
    assert!(app.document_is_dirty(DocumentKind::Sim));
    assert!(app.document_undo_status(DocumentKind::Sim).dirty);

    // Capacity changes (single-doc and all-docs) are refused while group is active,
    // without modifying ANY document's capacity or discarding open group steps.
    assert!(
        app.set_document_undo_capacity(DocumentKind::Sim, 6)
            .is_err()
    );
    assert!(app.set_all_document_undo_capacities(6).is_err());
    for kind in DocumentKind::ALL {
        assert_eq!(
            app.document_undo_status(kind).capacity,
            DEFAULT_DOCUMENT_UNDO_CAPACITY
        );
    }

    // Save during group, add a second step, commit -> still dirty and both steps survive commit.
    app.mark_document_saved(DocumentKind::Sim);
    assert!(!app.document_is_dirty(DocumentKind::Sim));
    app.sim_apply_undoable_edit(SimEdit::SetLength(4.0))
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Sim));
    app.sim_commit_undo_group().unwrap();
    assert!(app.document_is_dirty(DocumentKind::Sim));
    assert_eq!(app.document_undo_status(DocumentKind::Sim).undo_len, 1);

    // Single undo reverts BOTH grouped edits cleanly.
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Sim
        }
    );
    assert_eq!(app.workspace.interactive.sim.load_kn, initial_load);
    assert_eq!(app.workspace.interactive.sim.length_m, initial_length);
    assert!(app.document_is_dirty(DocumentKind::Sim));

    // Save after group + redo/undo round-trip.
    app.mark_document_saved(DocumentKind::Sim);
    assert!(!app.document_is_dirty(DocumentKind::Sim));

    // After group is closed, capacity change succeeds across all four documents.
    app.set_all_document_undo_capacities(6).unwrap();
    for kind in DocumentKind::ALL {
        assert_eq!(app.document_undo_status(kind).capacity, 6);
    }

    // Also verify CAD panel open group refuses CAD capacity changes atomically.
    app.select_studio(StudioId::Cad);
    app.cad_begin_panel_undo_group("cad_grp").unwrap();
    app.cad_apply_panel_edit(CadPanelEdit::SetFillet(0.018))
        .unwrap();
    assert!(app.document_is_dirty(DocumentKind::Cad));
    assert!(
        app.set_document_undo_capacity(DocumentKind::Cad, 4)
            .is_err()
    );
    assert_eq!(app.document_undo_status(DocumentKind::Cad).capacity, 6);
    app.mark_document_saved(DocumentKind::Cad);
    assert!(!app.document_is_dirty(DocumentKind::Cad));
    app.cad_commit_panel_undo_group().unwrap();
    assert!(!app.document_is_dirty(DocumentKind::Cad));
    app.set_document_undo_capacity(DocumentKind::Cad, 4)
        .unwrap();
    assert_eq!(app.document_undo_status(DocumentKind::Cad).capacity, 4);
}
