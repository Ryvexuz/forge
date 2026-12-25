use crate::scratch;

use std::collections::BTreeSet;
use std::path::PathBuf;

use desktop_studio::DesktopStudioApp;
use desktop_studio::eda_authoring::{self, BoardEdit, default_pads_for_component, smd_pad, th_pad};
use desktop_studio::eda_board_doc::{EdaBoardDocument, verify_fab_bundle};
use desktop_studio::project_docs::eda_board as project_eda_board;
use desktop_studio::studio_shell::StudioId;
use eda_pcb::{
    DrcViolationKind, FootprintPlacement, KeepoutZone, Layer, MountingHole, NetId, PadDef,
    PadLayers, PadShape, PinDirection, PinRef, RouterOptions, SchematicComponent, SchematicNet,
    SchematicPin, Via,
};

fn scratch_dir(label: &str) -> PathBuf {
    scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        &format!("eda-authoring-{label}"),
    )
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

/// Builds a custom 4-component, 3-net board from scratch using `eda_authoring`.
fn build_authored_led_board() -> EdaBoardDocument {
    let mut doc = eda_authoring::new_board("authored_led_rev1", 50.0, 35.0).unwrap();
    doc.router_options = RouterOptions {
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
    let d1 = make_two_pin_comp(
        "D1",
        "0805",
        "LED_RED",
        ("A", PinDirection::Passive),
        ("K", PinDirection::Passive),
    );
    let c1 = make_two_pin_comp(
        "C1",
        "0805",
        "100nF",
        ("1", PinDirection::Passive),
        ("2", PinDirection::Passive),
    );

    let j1_pads = default_pads_for_component(&j1, Layer::TopCopper).unwrap();
    let r1_pads = default_pads_for_component(&r1, Layer::TopCopper).unwrap();
    let d1_pads = default_pads_for_component(&d1, Layer::TopCopper).unwrap();
    let c1_pads = default_pads_for_component(&c1, Layer::BottomCopper).unwrap();

    eda_authoring::add_component_with_placement(
        &mut doc,
        j1,
        FootprintPlacement {
            refdes: "J1".into(),
            x_mm: 10.0,
            y_mm: 18.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: j1_pads,
        },
    )
    .unwrap();
    eda_authoring::add_component(&mut doc, r1).unwrap();
    eda_authoring::add_placement(
        &mut doc,
        FootprintPlacement {
            refdes: "R1".into(),
            x_mm: 24.0,
            y_mm: 24.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: r1_pads,
        },
    )
    .unwrap();
    eda_authoring::add_component(&mut doc, d1).unwrap();
    eda_authoring::add_placement(
        &mut doc,
        FootprintPlacement {
            refdes: "D1".into(),
            x_mm: 38.0,
            y_mm: 18.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: d1_pads,
        },
    )
    .unwrap();
    eda_authoring::add_component_with_placement(
        &mut doc,
        c1,
        FootprintPlacement {
            refdes: "C1".into(),
            x_mm: 18.0,
            y_mm: 10.0,
            rotation_deg: 180.0,
            side: Layer::BottomCopper,
            pads: c1_pads,
        },
    )
    .unwrap();

    eda_authoring::add_net(
        &mut doc,
        SchematicNet {
            name: "VCC_5V".into(),
            pins: vec![
                PinRef::new("J1", "VCC"),
                PinRef::new("R1", "1"),
                PinRef::new("C1", "1"),
            ],
        },
    )
    .unwrap();
    eda_authoring::add_net(
        &mut doc,
        SchematicNet {
            name: "LED_NODE".into(),
            pins: vec![PinRef::new("R1", "2"), PinRef::new("D1", "A")],
        },
    )
    .unwrap();
    eda_authoring::add_net(
        &mut doc,
        SchematicNet {
            name: "GND".into(),
            pins: vec![
                PinRef::new("J1", "GND"),
                PinRef::new("D1", "K"),
                PinRef::new("C1", "2"),
            ],
        },
    )
    .unwrap();

    eda_authoring::add_keepout(
        &mut doc,
        KeepoutZone {
            min_x_mm: 25.0,
            min_y_mm: 5.0,
            max_x_mm: 32.0,
            max_y_mm: 11.0,
            layer: None,
        },
    )
    .unwrap();
    eda_authoring::add_mounting_hole(
        &mut doc,
        MountingHole {
            x_mm: 4.0,
            y_mm: 4.0,
            drill_mm: 3.2,
        },
    )
    .unwrap();

    doc
}

#[test]
fn new_board_add_component_net_placement_keepout_route_and_drc() {
    let mut doc = build_authored_led_board();
    assert_eq!(doc.name, "authored_led_rev1");
    assert_eq!(doc.width_mm, 50.0);
    assert_eq!(doc.height_mm, 35.0);
    assert_eq!(doc.schematic.components.len(), 4);
    assert_eq!(doc.schematic.nets.len(), 3);
    assert_eq!(doc.board.placements.len(), 4);
    assert_eq!(doc.board.keepouts.len(), 1);
    assert_eq!(doc.board.mounting_holes.len(), 1);
    assert_eq!(doc.board.netlist.nets.len(), 3);

    doc.run_erc().expect("authored board passes ERC");
    let route = doc.route().expect("authored board routes cleanly");
    assert_eq!(route.routed_nets, 3);
    assert_eq!(route.total_nets, 3);
    assert!(route.trace_segment_count > 0);

    let drc = doc.run_drc().expect("run DRC");
    assert!(
        drc.passed && drc.violations.is_empty(),
        "expected 0 DRC violations, got {:?}",
        drc.violations
    );
    assert!(
        !drc.violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::KeepoutViolation)
    );
}

#[test]
fn move_and_rotate_placement_updates_resolved_pads_and_shapes() {
    let mut doc = eda_authoring::new_board("geom_check", 40.0, 30.0).unwrap();
    let u1 = make_two_pin_comp(
        "U1",
        "0805",
        "10k",
        ("1", PinDirection::Passive),
        ("2", PinDirection::Passive),
    );
    eda_authoring::add_component_with_placement(
        &mut doc,
        u1,
        FootprintPlacement {
            refdes: "U1".into(),
            x_mm: 15.0,
            y_mm: 12.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                smd_pad("1", -2.0, 0.0, 1.0, 2.0, Layer::TopCopper),
                smd_pad("2", 2.0, 0.0, 1.0, 2.0, Layer::TopCopper),
            ],
        },
    )
    .unwrap();

    // Absolute move
    eda_authoring::move_placement(&mut doc, "U1", 20.0, 16.0).unwrap();
    let pl = doc.placement("U1").unwrap();
    assert_eq!((pl.x_mm, pl.y_mm, pl.rotation_deg), (20.0, 16.0, 0.0));

    // Relative translate
    eda_authoring::translate_placement(&mut doc, "U1", -3.0, 2.0).unwrap();
    let pl = doc.placement("U1").unwrap();
    assert_eq!((pl.x_mm, pl.y_mm), (17.0, 18.0));

    // Rotate to 90 deg: rel (-2, 0) -> (0, -2), rel (2, 0) -> (0, 2), Rect(1,2) -> Rect(2,1)
    eda_authoring::rotate_placement(&mut doc, "U1", 90.0).unwrap();
    let pads = doc.board.resolved_pads().unwrap();
    let p1 = pads.iter().find(|p| p.pin_ref.pin == "1").unwrap();
    let p2 = pads.iter().find(|p| p.pin_ref.pin == "2").unwrap();
    assert!((p1.x_mm - 17.0).abs() < 1e-9 && (p1.y_mm - 16.0).abs() < 1e-9);
    assert!((p2.x_mm - 17.0).abs() < 1e-9 && (p2.y_mm - 20.0).abs() < 1e-9);
    assert_eq!(
        p1.shape,
        PadShape::Rect {
            width_mm: 2.0,
            height_mm: 1.0
        }
    );

    // Rotate relative by +180 -> 270 deg; then -90 -> 180 deg; then +360 -> 180 deg
    eda_authoring::rotate_placement_by(&mut doc, "U1", 180.0).unwrap();
    assert_eq!(doc.placement("U1").unwrap().rotation_deg, 270.0);
    eda_authoring::rotate_placement_by(&mut doc, "U1", -90.0).unwrap();
    assert_eq!(doc.placement("U1").unwrap().rotation_deg, 180.0);
    eda_authoring::rotate_placement_by(&mut doc, "U1", 360.0).unwrap();
    assert_eq!(doc.placement("U1").unwrap().rotation_deg, 180.0);

    let pads_180 = doc.board.resolved_pads().unwrap();
    let p1_180 = pads_180.iter().find(|p| p.pin_ref.pin == "1").unwrap();
    assert!((p1_180.x_mm - 19.0).abs() < 1e-9 && (p1_180.y_mm - 18.0).abs() < 1e-9);
    assert_eq!(
        p1_180.shape,
        PadShape::Rect {
            width_mm: 1.0,
            height_mm: 2.0
        }
    );
}

#[test]
fn moving_and_rotating_part_clears_stale_routing_only_on_affected_nets() {
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    doc.run_erc().unwrap();
    let initial_route = doc.route().unwrap();
    assert_eq!(initial_route.routed_nets, 7);
    assert!(doc.run_drc().unwrap().passed);

    // Ensure both an affected net (LED_DRV) and an unaffected net (VIN_5V) have vias too,
    // so we test clearing BOTH traces and vias selectively.
    let led_drv_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "LED_DRV")
        .unwrap()
        .id;
    let led_anode_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "LED_ANODE")
        .unwrap()
        .id;
    let vin_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "VIN_5V")
        .unwrap()
        .id;

    // Add a synthetic via on LED_DRV (affected by R1) and check unaffected vias too.
    doc.board.vias.push(Via {
        net_id: led_drv_id,
        x_mm: 40.0,
        y_mm: 22.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    let r1_affected: BTreeSet<NetId> = [led_drv_id, led_anode_id].into_iter().collect();
    assert_eq!(doc.affected_net_ids_for_component("R1"), r1_affected);

    let unaffected_traces_before: Vec<_> = doc
        .board
        .traces
        .iter()
        .filter(|t| !r1_affected.contains(&t.net_id))
        .cloned()
        .collect();
    let unaffected_vias_before: Vec<_> = doc
        .board
        .vias
        .iter()
        .filter(|v| !r1_affected.contains(&v.net_id))
        .cloned()
        .collect();
    let affected_traces_count_before = doc
        .board
        .traces
        .iter()
        .filter(|t| r1_affected.contains(&t.net_id))
        .count();
    let affected_vias_count_before = doc
        .board
        .vias
        .iter()
        .filter(|v| r1_affected.contains(&v.net_id))
        .count();
    assert!(affected_traces_count_before > 0);
    assert!(affected_vias_count_before > 0);
    assert!(!unaffected_traces_before.is_empty());

    // No-op move to the exact current position should NOT clear routing.
    let (r1_x, r1_y) = {
        let p = doc.placement("R1").unwrap();
        (p.x_mm, p.y_mm)
    };
    let noop = eda_authoring::move_placement(&mut doc, "R1", r1_x, r1_y).unwrap();
    assert_eq!(noop.cleared_routing.removed_traces, 0);
    assert_eq!(noop.cleared_routing.removed_vias, 0);
    assert_eq!(
        doc.board
            .traces
            .iter()
            .filter(|t| r1_affected.contains(&t.net_id))
            .count(),
        affected_traces_count_before
    );

    // Move R1 to a new position: clears all traces & vias on LED_DRV and LED_ANODE only.
    let move_out = eda_authoring::move_placement(&mut doc, "R1", 46.0, 27.0).unwrap();
    assert_eq!(
        move_out.cleared_routing.removed_traces,
        affected_traces_count_before
    );
    assert_eq!(
        move_out.cleared_routing.removed_vias,
        affected_vias_count_before
    );
    assert_eq!(
        move_out
            .cleared_routing
            .affected_nets
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>(),
        ["LED_DRV".to_string(), "LED_ANODE".to_string()]
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    assert!(doc.last_route_summary.is_none());
    assert!(doc.last_drc_report.is_none());

    // Affected nets have 0 remaining traces and 0 remaining vias.
    assert!(
        doc.board
            .traces
            .iter()
            .all(|t| !r1_affected.contains(&t.net_id))
    );
    assert!(
        doc.board
            .vias
            .iter()
            .all(|v| !r1_affected.contains(&v.net_id))
    );

    // Unaffected nets kept their EXACT traces and vias intact!
    assert_eq!(doc.board.traces, unaffected_traces_before);
    assert_eq!(doc.board.vias, unaffected_vias_before);
    assert!(doc.board.traces.iter().any(|t| t.net_id == vin_id));

    // Re-routing routes the cleared nets back in while keeping unaffected nets clean,
    // and passes DRC with 0 violations.
    let rerouted = doc.route().expect("re-route after moving R1");
    assert_eq!(rerouted.routed_nets, 7);
    let drc = doc.run_drc().expect("DRC after re-routing moved R1");
    assert!(
        drc.passed && drc.violations.is_empty(),
        "expected 0 DRC violations after moving R1 & re-routing, got {:?}",
        drc.violations
    );

    // Now rotate D1 (connected to LED_ANODE and GND): clears only D1's affected nets!
    let d1_affected = doc.affected_net_ids_for_component("D1");
    assert_eq!(d1_affected.len(), 2);
    let non_d1_traces_before: Vec<_> = doc
        .board
        .traces
        .iter()
        .filter(|t| !d1_affected.contains(&t.net_id))
        .cloned()
        .collect();
    let d1_traces_before = doc
        .board
        .traces
        .iter()
        .filter(|t| d1_affected.contains(&t.net_id))
        .count();
    assert!(d1_traces_before > 0);

    let rot_out = eda_authoring::rotate_placement_by(&mut doc, "D1", 90.0).unwrap();
    assert_eq!(doc.placement("D1").unwrap().rotation_deg, 180.0);
    assert_eq!(rot_out.cleared_routing.removed_traces, d1_traces_before);
    assert!(
        doc.board
            .traces
            .iter()
            .all(|t| !d1_affected.contains(&t.net_id))
    );
    assert_eq!(doc.board.traces, non_d1_traces_before);
    assert!(doc.last_route_summary.is_none());
    assert!(doc.last_drc_report.is_none());

    // Re-route after rotating D1 and verify clean DRC.
    assert_eq!(doc.route().unwrap().routed_nets, 7);
    let drc2 = doc.run_drc().unwrap();
    assert!(
        drc2.passed && drc2.violations.is_empty(),
        "expected 0 DRC violations after rotating D1 & re-routing, got {:?}",
        drc2.violations
    );
}

#[test]
fn invalid_edits_change_nothing_atomic_rollback() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut doc = build_authored_led_board();
    doc.run_erc().unwrap();
    doc.route().unwrap();
    let drc = doc.run_drc().unwrap();
    assert!(drc.passed);
    app.set_eda_board_doc(Some(doc));

    let snapshot = app.eda_board_doc().unwrap().clone();
    let snapshot_rev = snapshot.revision_sha256().unwrap();
    let edit_count_before = app.eda_authoring_edit_count();

    let assert_unchanged = |app: &DesktopStudioApp, label: &str| {
        let cur = app
            .eda_board_doc()
            .expect("active board doc must still exist");
        assert_eq!(cur, &snapshot, "board mutated after invalid edit: {label}");
        assert_eq!(
            cur.revision_sha256().unwrap(),
            snapshot_rev,
            "revision changed after invalid edit: {label}"
        );
        assert_eq!(
            app.eda_authoring_edit_count(),
            edit_count_before,
            "edit count incremented after invalid edit: {label}"
        );
    };

    // 1. Invalid new_board calls preserve existing active board document.
    for (label, name, w, h) in [
        ("empty_name", "", 50.0, 40.0),
        ("blank_name", "   \t ", 50.0, 40.0),
        ("nul_name", "bad\0name", 50.0, 40.0),
        ("zero_width", "ok", 0.0, 40.0),
        ("neg_height", "ok", 50.0, -5.0),
        ("nan_width", "ok", f64::NAN, 40.0),
        ("inf_height", "ok", 50.0, f64::INFINITY),
    ] {
        assert!(
            app.eda_new_board(name, w, h).is_err(),
            "expected error for new_board({label})"
        );
        assert_unchanged(&app, label);
    }

    // 2. Invalid component edits.
    let invalid_comps = [
        (
            "empty_refdes",
            make_two_pin_comp(
                " ",
                "0805",
                "1k",
                ("1", PinDirection::Passive),
                ("2", PinDirection::Passive),
            ),
        ),
        (
            "empty_footprint",
            make_two_pin_comp(
                "R9",
                "",
                "1k",
                ("1", PinDirection::Passive),
                ("2", PinDirection::Passive),
            ),
        ),
        (
            "duplicate_refdes",
            make_two_pin_comp(
                "R1",
                "0805",
                "1k",
                ("1", PinDirection::Passive),
                ("2", PinDirection::Passive),
            ),
        ),
        (
            "no_pins",
            SchematicComponent {
                refdes: "R9".into(),
                footprint: "0805".into(),
                value: "1k".into(),
                pins: vec![],
            },
        ),
        (
            "duplicate_pin",
            make_two_pin_comp(
                "R9",
                "0805",
                "1k",
                ("1", PinDirection::Passive),
                ("1", PinDirection::Passive),
            ),
        ),
        (
            "nul_value",
            make_two_pin_comp(
                "R9",
                "0805",
                "1k\0bad",
                ("1", PinDirection::Passive),
                ("2", PinDirection::Passive),
            ),
        ),
    ];
    for (label, comp) in invalid_comps {
        assert!(
            app.eda_add_component(comp).is_err(),
            "expected error for add_component({label})"
        );
        assert_unchanged(&app, label);
    }

    // 3. Invalid compound add_component_with_placement rolls back component too!
    let valid_r9 = make_two_pin_comp(
        "R9",
        "0805",
        "4.7k",
        ("1", PinDirection::Passive),
        ("2", PinDirection::Passive),
    );
    assert!(
        app.eda_add_component_with_placement(
            valid_r9.clone(),
            FootprintPlacement {
                refdes: "R9".into(),
                x_mm: 49.5, // pad at +1.5 + 0.6 = 51.6 > 50.0!
                y_mm: 15.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: default_pads_for_component(&valid_r9, Layer::TopCopper).unwrap(),
            },
        )
        .is_err()
    );
    assert_unchanged(&app, "compound_pad_out_of_bounds");

    assert!(
        app.eda_add_component_with_placement(
            valid_r9.clone(),
            FootprintPlacement {
                refdes: "R10".into(), // mismatch!
                x_mm: 20.0,
                y_mm: 20.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: default_pads_for_component(&valid_r9, Layer::TopCopper).unwrap(),
            },
        )
        .is_err()
    );
    assert_unchanged(&app, "compound_refdes_mismatch");

    // 4. Invalid placements.
    let invalid_placements = [
        (
            "unknown_comp",
            FootprintPlacement {
                refdes: "U99".into(),
                x_mm: 20.0,
                y_mm: 20.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: vec![smd_pad("1", 0.0, 0.0, 1.0, 1.0, Layer::TopCopper)],
            },
        ),
        (
            "duplicate_placement",
            FootprintPlacement {
                refdes: "R1".into(),
                x_mm: 20.0,
                y_mm: 20.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: vec![
                    smd_pad("1", -1.5, 0.0, 1.2, 1.3, Layer::TopCopper),
                    smd_pad("2", 1.5, 0.0, 1.2, 1.3, Layer::TopCopper),
                ],
            },
        ),
        (
            "non_orthogonal_rotation",
            FootprintPlacement {
                refdes: "R1".into(),
                x_mm: 20.0,
                y_mm: 20.0,
                rotation_deg: 45.0,
                side: Layer::TopCopper,
                pads: vec![smd_pad("1", 0.0, 0.0, 1.2, 1.3, Layer::TopCopper)],
            },
        ),
        (
            "th_missing_drill",
            FootprintPlacement {
                refdes: "R1".into(),
                x_mm: 20.0,
                y_mm: 20.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: vec![PadDef {
                    pin: "1".into(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Circle { diameter_mm: 1.5 },
                    drill_mm: None,
                    layers: PadLayers::ThroughHole,
                }],
            },
        ),
    ];
    for (label, pl) in invalid_placements {
        assert!(
            app.eda_add_placement(pl).is_err(),
            "expected error for add_placement({label})"
        );
        assert_unchanged(&app, label);
    }

    // 5. Invalid nets & pin connections.
    let invalid_nets = [
        (
            "empty_net_name",
            SchematicNet {
                name: "  ".into(),
                pins: vec![PinRef::new("R1", "1"), PinRef::new("R1", "2")],
            },
        ),
        (
            "duplicate_net",
            SchematicNet {
                name: "GND".into(),
                pins: vec![PinRef::new("J1", "VCC"), PinRef::new("R1", "1")],
            },
        ),
        (
            "single_pin_net",
            SchematicNet {
                name: "DANGLING".into(),
                pins: vec![PinRef::new("R1", "1")],
            },
        ),
        (
            "unknown_pin",
            SchematicNet {
                name: "BAD_PIN".into(),
                pins: vec![PinRef::new("R1", "1"), PinRef::new("R1", "99")],
            },
        ),
        (
            "already_assigned_pin",
            SchematicNet {
                name: "REUSED".into(),
                pins: vec![PinRef::new("J1", "VCC"), PinRef::new("D1", "K")],
            },
        ),
    ];
    for (label, net) in invalid_nets {
        assert!(
            app.eda_add_net(net).is_err(),
            "expected error for add_net({label})"
        );
        assert_unchanged(&app, label);
    }
    assert!(
        app.eda_connect_pin_to_net("NO_SUCH_NET", PinRef::new("R1", "1"))
            .is_err()
    );
    assert_unchanged(&app, "connect_unknown_net");
    assert!(
        app.eda_connect_pin_to_net("GND", PinRef::new("J1", "VCC"))
            .is_err()
    );
    assert_unchanged(&app, "connect_already_assigned");

    // 6. Invalid moves and translates leave placement AND routing untouched.
    for (label, refdes, x, y) in [
        ("unknown_move", "NOPE", 20.0, 20.0),
        ("neg_x", "R1", -1.0, 20.0),
        ("over_width", "R1", 55.0, 20.0),
        ("pad_overhang_right", "R1", 49.0, 20.0), // 49.0 + 1.5 + 0.6 = 51.1 > 50.0
        ("pad_overhang_bottom", "D1", 38.0, 1.0), // D1 is rot=90 so pad extends +-2.1 in Y!
        ("nan_x", "R1", f64::NAN, 20.0),
        ("inf_y", "R1", 20.0, f64::INFINITY),
    ] {
        assert!(
            app.eda_move_placement(refdes, x, y).is_err(),
            "expected error for move({label})"
        );
        assert_unchanged(&app, label);
    }
    assert!(app.eda_translate_placement("R1", 100.0, 0.0).is_err());
    assert_unchanged(&app, "translate_out_of_bounds");
    assert!(app.eda_translate_placement("R1", f64::NAN, 0.0).is_err());
    assert_unchanged(&app, "translate_nan");

    // 7. Invalid rotations (including rotation pushing a pad off-board!).
    for (label, refdes, deg) in [
        ("unknown_rot", "NOPE", 90.0),
        ("non_ortho_45", "R1", 45.0),
        ("non_ortho_neg", "R1", -90.0),
        ("non_ortho_360", "R1", 360.0),
        ("nan_rot", "R1", f64::NAN),
    ] {
        assert!(
            app.eda_rotate_placement(refdes, deg).is_err(),
            "expected error for rotate({label})"
        );
        assert_unchanged(&app, label);
    }
    assert!(app.eda_rotate_placement_by("R1", 30.0).is_err());
    assert_unchanged(&app, "rotate_by_30");

    // 8. Invalid keepouts & mounting holes.
    for (label, ko) in [
        (
            "inverted_x",
            KeepoutZone {
                min_x_mm: 20.0,
                min_y_mm: 5.0,
                max_x_mm: 10.0,
                max_y_mm: 10.0,
                layer: None,
            },
        ),
        (
            "zero_height",
            KeepoutZone {
                min_x_mm: 10.0,
                min_y_mm: 10.0,
                max_x_mm: 20.0,
                max_y_mm: 10.0,
                layer: Some(Layer::TopCopper),
            },
        ),
        (
            "outside_left",
            KeepoutZone {
                min_x_mm: -1.0,
                min_y_mm: 5.0,
                max_x_mm: 10.0,
                max_y_mm: 10.0,
                layer: None,
            },
        ),
        (
            "outside_top",
            KeepoutZone {
                min_x_mm: 10.0,
                min_y_mm: 5.0,
                max_x_mm: 20.0,
                max_y_mm: 36.0,
                layer: Some(Layer::BottomCopper),
            },
        ),
        (
            "nan_keepout",
            KeepoutZone {
                min_x_mm: f64::NAN,
                min_y_mm: 5.0,
                max_x_mm: 20.0,
                max_y_mm: 10.0,
                layer: None,
            },
        ),
    ] {
        assert!(
            app.eda_add_keepout(ko).is_err(),
            "expected error for keepout({label})"
        );
        assert_unchanged(&app, label);
    }

    assert!(
        app.eda_add_mounting_hole(MountingHole {
            x_mm: 1.0,
            y_mm: 10.0,
            drill_mm: 3.2, // radius 1.6 overhangs x=0!
        })
        .is_err()
    );
    assert_unchanged(&app, "hole_overhang");

    // 9. Atomic batch rollback: first two edits are valid, third is invalid -> NONE commit!
    let batch_err = app.eda_apply_edits(&[
        BoardEdit::AddComponent(valid_r9),
        BoardEdit::MovePlacement {
            refdes: "R1".into(),
            x_mm: 22.0,
            y_mm: 24.0,
        },
        BoardEdit::AddKeepout(KeepoutZone {
            min_x_mm: 10.0,
            min_y_mm: 10.0,
            max_x_mm: 60.0, // exceeds 50.0!
            max_y_mm: 20.0,
            layer: None,
        }),
    ]);
    assert!(batch_err.is_err());
    assert_unchanged(&app, "atomic_batch_rollback");
}

#[test]
fn rotating_near_edge_that_pushes_pad_out_of_bounds_is_rejected_atomically() {
    let mut doc = eda_authoring::new_board("edge_rot", 30.0, 20.0).unwrap();
    let hdr = SchematicComponent {
        refdes: "J1".into(),
        footprint: "HDR-1x4".into(),
        value: "HDR".into(),
        pins: vec![
            SchematicPin {
                name: "1".into(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".into(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "3".into(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "4".into(),
                direction: PinDirection::Passive,
            },
        ],
    };
    // Vertical header near left edge x=2.5: vertical pads span y in [10-4.5-0.75, 10+4.5+0.75] (valid!),
    // but rotating 90 deg makes pads span x in [2.5-5.25, 2.5+5.25] -> -2.75 < 0 (invalid!).
    eda_authoring::add_component_with_placement(
        &mut doc,
        hdr,
        FootprintPlacement {
            refdes: "J1".into(),
            x_mm: 2.5,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                th_pad("1", 0.0, 4.5, 1.5, 0.8),
                th_pad("2", 0.0, 1.5, 1.5, 0.8),
                th_pad("3", 0.0, -1.5, 1.5, 0.8),
                th_pad("4", 0.0, -4.5, 1.5, 0.8),
            ],
        },
    )
    .unwrap();

    let before = doc.clone();
    assert!(eda_authoring::rotate_placement(&mut doc, "J1", 90.0).is_err());
    assert_eq!(doc, before);
}

#[test]
fn bspcb2_save_load_roundtrip_fidelity_empty_authored_partial_and_fab() {
    let root = scratch_dir("roundtrip");

    // 1. Empty newly created board round-trips cleanly.
    let empty = eda_authoring::new_board("fresh_empty", 42.5, 28.0).unwrap();
    let empty_path = root.join("empty.bspcb2");
    empty.save_new(&empty_path).unwrap();
    let empty_reopened = EdaBoardDocument::open(&empty_path).unwrap();
    assert_eq!(empty_reopened, empty);
    assert_eq!(
        empty_reopened.encode_bspcb2().unwrap(),
        empty.encode_bspcb2().unwrap()
    );

    // 2. Authored unrouted board with SMD (top + bottom), TH, rotations, keepouts (all/top/bottom),
    //    and mounting holes round-trips with exact equality.
    let mut doc = build_authored_led_board();
    eda_authoring::add_keepout(
        &mut doc,
        KeepoutZone {
            min_x_mm: 3.0,
            min_y_mm: 28.0,
            max_x_mm: 10.0,
            max_y_mm: 33.0,
            layer: Some(Layer::TopCopper),
        },
    )
    .unwrap();
    eda_authoring::add_keepout(
        &mut doc,
        KeepoutZone {
            min_x_mm: 39.0,
            min_y_mm: 28.0,
            max_x_mm: 46.0,
            max_y_mm: 33.0,
            layer: Some(Layer::BottomCopper),
        },
    )
    .unwrap();

    let unrouted_path = root.join("authored_unrouted.bspcb2");
    doc.save_new(&unrouted_path).unwrap();
    let reopened_unrouted = EdaBoardDocument::open(&unrouted_path).unwrap();
    assert_eq!(reopened_unrouted.name, doc.name);
    assert_eq!(reopened_unrouted.schematic, doc.schematic);
    assert_eq!(reopened_unrouted.board, doc.board);
    assert_eq!(reopened_unrouted.rules, doc.rules);
    assert_eq!(reopened_unrouted.router_options, doc.router_options);
    assert_eq!(reopened_unrouted.fab_options, doc.fab_options);
    assert_eq!(
        reopened_unrouted.revision_sha256().unwrap(),
        doc.revision_sha256().unwrap()
    );

    // 3. Route, then move R1 (clearing stale routing on VCC_5V & LED_NODE while keeping GND routed),
    //    then save/load partially routed board and verify exact round-trip fidelity!
    doc.route().unwrap();
    let move_outcome = eda_authoring::move_placement(&mut doc, "R1", 26.0, 24.0).unwrap();
    assert!(move_outcome.cleared_routing.removed_traces > 0);
    assert!(!doc.board.traces.is_empty(), "GND traces must remain");

    let partial_path = root.join("authored_partial.bspcb2");
    doc.save_new(&partial_path).unwrap();
    let mut reopened_partial = EdaBoardDocument::open(&partial_path).unwrap();
    assert_eq!(reopened_partial.board, doc.board);
    assert_eq!(reopened_partial.schematic, doc.schematic);
    assert_eq!(
        reopened_partial.encode_bspcb2().unwrap(),
        doc.encode_bspcb2().unwrap()
    );

    // 4. Re-route reopened board, verify DRC=0, export and verify fab bundle!
    let reroute = reopened_partial.route().unwrap();
    assert_eq!(reroute.routed_nets, 3);
    let drc = reopened_partial.run_drc().unwrap();
    assert!(
        drc.passed && drc.violations.is_empty(),
        "expected 0 DRC violations, got {:?}",
        drc.violations
    );

    let final_path = root.join("authored_final.bspcb2");
    reopened_partial.save_new(&final_path).unwrap();
    let mut reopened_final = EdaBoardDocument::open(&final_path).unwrap();
    assert_eq!(reopened_final.board, reopened_partial.board);
    let bundle_dir = root.join("fab_bundle");
    reopened_final.export_fab_bundle(&bundle_dir).unwrap();
    let verified = verify_fab_bundle(&bundle_dir).unwrap();
    assert_eq!(verified.board_name, "authored_led_rev1");
    assert_eq!(verified.drc_violations, 0);

    // 5. Project document persistence (`project_docs::eda_board`) round-trip.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_eda_board_doc(Some(reopened_final.clone()));
    let captured = project_eda_board::capture(&app)
        .unwrap()
        .expect("authored board doc must capture");
    let prepared = project_eda_board::prepare(&captured).unwrap();
    let mut restored_app = DesktopStudioApp::new_cpu_preview();
    project_eda_board::install(&mut restored_app, prepared);
    assert_eq!(
        restored_app
            .eda_board_doc()
            .unwrap()
            .encode_bspcb2()
            .unwrap(),
        reopened_final.encode_bspcb2().unwrap()
    );
}

#[test]
fn studio_script_authoring_workflow_and_guards() {
    let root = scratch_dir("script-workflow");
    let bspcb2_path = root.join("script_authored.bspcb2");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);

    let script = format!(
        "eda_doc_new scripted_rev1 50 35\n\
         eda_doc_add_comp J1 HDR-1x2 PWR_IN VCC:PWR_OUT GND:PASSIVE\n\
         eda_doc_add_comp R1 0805 330R 1:PASSIVE 2:PASSIVE\n\
         eda_doc_add_comp D1 0805 LED_GRN A:PASSIVE K:PASSIVE\n\
         eda_doc_add_comp C1 0805 100nF 1:PASSIVE 2:PASSIVE\n\
         eda_doc_place J1 10 18 0 top\n\
         eda_doc_place R1 24 24 0 top\n\
         eda_doc_place D1 38 18 90 top\n\
         eda_doc_place C1 18 10 180 bottom\n\
         eda_doc_add_net VCC_5V J1.VCC R1.1\n\
         eda_doc_connect_pin VCC_5V C1.1\n\
         eda_doc_add_net LED_NODE R1.2 D1.A\n\
         eda_doc_add_net GND J1.GND D1.K C1.2\n\
         eda_doc_keepout 25 5 32 11 all\n\
         eda_doc_mounting_hole 4 4 3.2\n\
         eda_doc_erc\n\
         eda_doc_route\n\
         eda_doc_drc\n\
         eda_doc_move R1 26 24\n\
         eda_doc_translate R1 -1 0\n\
         eda_doc_rotate D1 180\n\
         eda_doc_rotate_by D1 -90\n\
         eda_doc_route\n\
         eda_doc_drc\n\
         eda_doc_save {}\n\
         eda_doc_clear\n\
         eda_doc_open {}\n\
         eda_doc_drc\n\
         query eda_doc\n",
        bspcb2_path.display(),
        bspcb2_path.display()
    );

    let out = app
        .run_script_text(&script)
        .expect("run EDA board authoring script");
    assert_eq!(out.executed_commands, 29);
    assert_eq!(out.queries.len(), 1);
    assert_eq!(out.queries[0].0, "eda_doc");
    assert!(
        out.queries[0].1.contains("name=scripted_rev1")
            && out.queries[0].1.contains("comps=4 nets=3")
            && out.queries[0].1.contains("placements=4")
            && out.queries[0].1.contains("npth=1")
            && out.queries[0].1.contains("erc=ok")
            && out.queries[0].1.contains("drc=0"),
        "unexpected summary: {}",
        out.queries[0].1
    );

    let doc = app.eda_board_doc().expect("active board doc");
    assert_eq!(doc.board.keepouts.len(), 1);
    assert_eq!(doc.placement("R1").unwrap().x_mm, 25.0);
    assert_eq!(doc.placement("D1").unwrap().rotation_deg, 90.0);

    // Invalid script edit leaves active board untouched.
    let before = doc.clone();
    assert!(app.run_script_text("eda_doc_move R1 999 10").is_err());
    assert!(app.run_script_text("eda_doc_rotate D1 45").is_err());
    assert!(app.run_script_text("eda_doc_keepout 30 10 20 20").is_err());
    assert_eq!(app.eda_board_doc().unwrap(), &before);

    // Unknown eda_doc_* verb still fails cleanly.
    let err = app.run_script_text("eda_doc_bogus").unwrap_err();
    assert!(err.contains("Unknown EDA board document command"));

    // Switching away from EDA studio guards authoring script verbs.
    app.select_studio(StudioId::Cad);
    assert!(app.run_script_text("eda_doc_new blocked 30 20").is_err());
    assert!(app.run_script_text("eda_doc_move R1 20 20").is_err());
}

#[test]
fn erc_failing_edit_blocks_drc_and_roundtrips_with_valid_copper_nets() {
    let root = scratch_dir("erc-failing-roundtrip");

    // Start from a clean, routed, DRC-passing board (3 nets: VCC_5V, LED_NODE, GND).
    let mut doc = build_authored_led_board();
    doc.run_erc().expect("initial ERC passes");
    let route = doc.route().expect("initial route succeeds");
    assert_eq!(route.routed_nets, 3);
    assert!(doc.run_drc().expect("initial DRC").passed);
    assert!(!doc.board.traces.is_empty());

    let traces_before = doc.board.traces.clone();
    let vias_before = doc.board.vias.clone();

    // Add U3 (PowerIn) and R2 (Passive) and connect them on a new net with no PowerOut.
    let u3 = make_two_pin_comp(
        "U3",
        "0805",
        "SENSOR_IC",
        ("VDD", PinDirection::PowerIn),
        ("NC", PinDirection::Passive),
    );
    let r2 = make_two_pin_comp(
        "R2",
        "0805",
        "10k",
        ("1", PinDirection::Passive),
        ("2", PinDirection::Passive),
    );
    let u3_pads = default_pads_for_component(&u3, Layer::TopCopper).unwrap();
    let r2_pads = default_pads_for_component(&r2, Layer::TopCopper).unwrap();

    eda_authoring::add_component_with_placement(
        &mut doc,
        u3,
        FootprintPlacement {
            refdes: "U3".into(),
            x_mm: 10.0,
            y_mm: 29.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: u3_pads,
        },
    )
    .unwrap();
    eda_authoring::add_component_with_placement(
        &mut doc,
        r2,
        FootprintPlacement {
            refdes: "R2".into(),
            x_mm: 24.0,
            y_mm: 29.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: r2_pads,
        },
    )
    .unwrap();
    eda_authoring::add_net(
        &mut doc,
        SchematicNet {
            name: "UNPOWERED_VDD".into(),
            pins: vec![PinRef::new("U3", "VDD"), PinRef::new("R2", "1")],
        },
    )
    .unwrap();

    // Netlist stays structurally in sync with schematic (4 nets, not stale 3-net list),
    // ERC is marked failed, and existing copper net IDs remain valid.
    assert_eq!(doc.last_erc_passed, Some(false));
    assert!(doc.last_drc_report.is_none());
    assert_eq!(doc.board.netlist.nets.len(), 4);
    assert_eq!(doc.board.netlist.nets[3].name, "UNPOWERED_VDD");
    assert_eq!(
        doc.board
            .netlist
            .pin_to_net
            .get(&PinRef::new("U3", "VDD"))
            .copied(),
        Some(NetId(3))
    );
    assert_eq!(doc.board.traces, traces_before);
    assert_eq!(doc.board.vias, vias_before);
    assert!(
        doc.board.resolved_pads().is_ok(),
        "existing copper net IDs must remain valid"
    );

    // DRC MUST NOT pass while ERC fails / schematic cannot compile cleanly.
    let drc_err = doc
        .run_drc()
        .expect_err("DRC must fail when schematic fails ERC");
    assert!(
        drc_err.contains("ERC") || drc_err.contains("PowerIn"),
        "unexpected DRC error: {drc_err}"
    );
    assert!(doc.last_drc_report.is_none());
    assert!(doc.validate_for_fab().is_err());
    assert!(doc.route().is_err());

    // Save and reopen in the ERC-failing state: round-trip preserves schematic,
    // structural netlist, existing copper, and ERC-failing status identically.
    let erc_fail_path = root.join("erc_failing.bspcb2");
    doc.save_new(&erc_fail_path).unwrap();
    let mut reopened = EdaBoardDocument::open(&erc_fail_path).unwrap();
    assert_eq!(reopened.schematic, doc.schematic);
    assert_eq!(reopened.board, doc.board);
    assert_eq!(reopened.last_erc_passed, Some(false));
    assert_eq!(
        reopened.encode_bspcb2().unwrap(),
        doc.encode_bspcb2().unwrap()
    );
    assert!(
        reopened.board.resolved_pads().is_ok(),
        "reopened ERC-failing board must keep valid net IDs for existing copper"
    );
    assert!(
        reopened.run_drc().is_err(),
        "reopened ERC-failing board must still reject DRC"
    );

    // Moving a routed component on the reopened ERC-failing board clears only its
    // affected nets while keeping unaffected copper intact.
    let gnd_id = reopened
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "GND")
        .unwrap()
        .id;
    let gnd_traces_before: Vec<_> = reopened
        .board
        .traces
        .iter()
        .filter(|t| t.net_id == gnd_id)
        .cloned()
        .collect();
    let moved = eda_authoring::move_placement(&mut reopened, "R1", 26.0, 24.0).unwrap();
    assert!(moved.cleared_routing.removed_traces > 0);
    assert_eq!(
        reopened
            .board
            .traces
            .iter()
            .filter(|t| t.net_id == gnd_id)
            .cloned()
            .collect::<Vec<_>>(),
        gnd_traces_before
    );

    // Connecting a PowerOut source to UNPOWERED_VDD resolves ERC, allows DRC to report
    // the unrouted nets honestly, and then route + DRC passes cleanly.
    let u4 = make_two_pin_comp(
        "U4",
        "0805",
        "LDO_AUX",
        ("VOUT", PinDirection::PowerOut),
        ("NC", PinDirection::Passive),
    );
    let u4_pads = default_pads_for_component(&u4, Layer::TopCopper).unwrap();
    eda_authoring::add_component_with_placement(
        &mut reopened,
        u4,
        FootprintPlacement {
            refdes: "U4".into(),
            x_mm: 36.0,
            y_mm: 29.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: u4_pads,
        },
    )
    .unwrap();
    eda_authoring::connect_pin_to_net(&mut reopened, "UNPOWERED_VDD", PinRef::new("U4", "VOUT"))
        .unwrap();
    assert_eq!(reopened.last_erc_passed, Some(true));

    let unrouted_drc = reopened.run_drc().expect("DRC runs once ERC is fixed");
    assert!(
        !unrouted_drc.passed
            && unrouted_drc
                .violations
                .iter()
                .any(|v| v.kind == DrcViolationKind::UnroutedNet),
        "expected UnroutedNet violation before re-routing, got {:?}",
        unrouted_drc.violations
    );

    let rerouted = reopened.route().expect("route after fixing ERC");
    assert_eq!(rerouted.routed_nets, 4);
    let final_drc = reopened.run_drc().expect("final DRC");
    assert!(
        final_drc.passed && final_drc.violations.is_empty(),
        "expected clean DRC after fixing ERC and routing, got {:?}",
        final_drc.violations
    );
}

#[test]
fn set_eda_board_doc_resets_last_cleared_routing_session_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut doc = build_authored_led_board();
    doc.route().unwrap();
    app.set_eda_board_doc(Some(doc));
    assert!(app.eda_last_cleared_routing().is_none());

    let out = app.eda_move_placement("R1", 26.0, 24.0).unwrap();
    assert!(out.cleared_routing.had_cleared_copper());
    assert_eq!(app.eda_last_cleared_routing(), Some(&out.cleared_routing));

    // Switching to another board via set_eda_board_doc must clear stale session state.
    let mut other = build_authored_led_board();
    other.route().unwrap();
    app.set_eda_board_doc(Some(other));
    assert!(app.eda_last_cleared_routing().is_none());

    // Clearing the active board document via set_eda_board_doc(None) also resets it.
    let out2 = app.eda_move_placement("R1", 26.0, 24.0).unwrap();
    assert!(out2.cleared_routing.had_cleared_copper());
    assert!(app.eda_last_cleared_routing().is_some());
    app.set_eda_board_doc(None);
    assert!(app.eda_last_cleared_routing().is_none());
}
