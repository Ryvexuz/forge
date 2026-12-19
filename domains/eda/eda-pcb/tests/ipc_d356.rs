//! GAP17-03 (Node 3.14): IPC-D-356A electrical test netlist export, parser, and verifier.

use std::collections::BTreeSet;

use eda_pcb::{
    DesignRules, EdaError, FabPackageOptions, FootprintPlacement, IpcD356Options,
    IpcD356RecordKind, IpcD356VerificationReport, Layer, MountingHole, NetId, PadDef, PadLayers,
    PadShape, ParsedIpcD356, PcbBoard, PinDirection, PinRef, RouterOptions, Schematic,
    SchematicComponent, SchematicNet, SchematicPin, TraceSegment, Via, compile_netlist,
    export_fab_package, export_ipc_d356, parse_ipc_d356, route_board,
    verify_ipc_d356_against_drills, verify_ipc_d356_round_trip,
};

fn build_passive_component(refdes: &str, footprint: &str, pins: usize) -> SchematicComponent {
    SchematicComponent {
        refdes: refdes.to_string(),
        footprint: footprint.to_string(),
        value: "VAL".to_string(),
        pins: (1..=pins)
            .map(|p| SchematicPin {
                name: p.to_string(),
                direction: PinDirection::Passive,
            })
            .collect(),
    }
}

/// Builds a routed 2-layer board containing:
/// - J1: 2-pin ThroughHole header (Circle pads, 0.9 mm drill)
/// - R1: 2-pin Top SMD resistor (Rect pads, rotated 90 deg)
/// - C1: 2-pin Bottom SMD capacitor (Oblong pads)
/// - U1: 3-pin Top SMD part where pin 3 is unconnected (`include_unconnected_pads`)
/// - 2 NPTH corner mounting holes (3.2 mm drill)
/// - Routed traces with at least one via connecting TopCopper and BottomCopper
fn build_routed_two_layer_board() -> (Schematic, PcbBoard) {
    let mut sch = Schematic::new();
    sch.add_component(build_passive_component("J1", "HDR-1X2", 2))
        .unwrap();
    sch.add_component(build_passive_component("R1", "R_0805", 2))
        .unwrap();
    sch.add_component(build_passive_component("C1", "C_0805", 2))
        .unwrap();
    sch.add_component(build_passive_component("U1", "SOT23", 3))
        .unwrap();

    for (name, pins) in [
        ("VCC", vec![PinRef::new("J1", "1"), PinRef::new("R1", "1")]),
        (
            "GND",
            vec![
                PinRef::new("J1", "2"),
                PinRef::new("C1", "1"),
                PinRef::new("U1", "2"),
            ],
        ),
        (
            "SIG",
            vec![
                PinRef::new("R1", "2"),
                PinRef::new("C1", "2"),
                PinRef::new("U1", "1"),
            ],
        ),
    ] {
        sch.add_net(SchematicNet {
            name: name.to_string(),
            pins,
        })
        .unwrap();
    }

    let netlist = compile_netlist(&sch).unwrap();
    let mut board = PcbBoard::new(50.0, 40.0, netlist).unwrap();
    board.attach_schematic_metadata(&sch);

    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 10.0,
            y_mm: 20.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -2.54,
                    shape: PadShape::Circle { diameter_mm: 1.6 },
                    drill_mm: Some(0.9),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 2.54,
                    shape: PadShape::Circle { diameter_mm: 1.6 },
                    drill_mm: Some(0.9),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 26.0,
            y_mm: 14.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -1.5,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 1.2,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 1.5,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 1.2,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "C1".to_string(),
            x_mm: 26.0,
            y_mm: 28.0,
            rotation_deg: 0.0,
            side: Layer::BottomCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -1.5,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.1,
                        height_mm: 1.4,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 1.5,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.1,
                        height_mm: 1.4,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
            ],
        })
        .unwrap();

    // U1 pin 3 is deliberately unconnected to test include_unconnected_pads.
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 38.0,
            y_mm: 20.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: -2.0,
                    shape: PadShape::Rect {
                        width_mm: 0.9,
                        height_mm: 1.1,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 2.0,
                    shape: PadShape::Rect {
                        width_mm: 0.9,
                        height_mm: 1.1,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "3".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 0.9,
                        height_mm: 1.1,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    for (mx, my) in [(4.0, 4.0), (46.0, 36.0)] {
        board
            .add_mounting_hole(MountingHole {
                x_mm: mx,
                y_mm: my,
                drill_mm: 3.2,
            })
            .unwrap();
    }

    route_board(&mut board, &RouterOptions::default()).expect("board should route cleanly");

    // Guarantee at least one via exists even if router finds a single-layer path.
    if board.vias.is_empty() {
        let sig_id: NetId = board
            .netlist
            .nets
            .iter()
            .find(|n| n.name == "SIG")
            .unwrap()
            .id;
        board.traces.push(TraceSegment {
            net_id: sig_id,
            layer: Layer::TopCopper,
            start: [26.0, 15.5],
            end: [32.0, 15.5],
            width_mm: 0.25,
        });
        board.traces.push(TraceSegment {
            net_id: sig_id,
            layer: Layer::BottomCopper,
            start: [32.0, 15.5],
            end: [27.5, 28.0],
            width_mm: 0.25,
        });
        board.vias.push(Via {
            net_id: sig_id,
            x_mm: 32.0,
            y_mm: 15.5,
            pad_diameter_mm: 0.6,
            drill_mm: 0.3,
        });
    }

    (sch, board)
}

/// Builds a board whose coordinates, pad sizes, and drills are exact multiples of 0.254 mm
/// (10 mil), so even imperial `0.0001 in` quantization has sub-micron error.
fn build_mil_aligned_board() -> PcbBoard {
    let mut sch = Schematic::new();
    sch.add_component(build_passive_component("J1", "HDR-1X2", 2))
        .unwrap();
    sch.add_component(build_passive_component("R1", "R0805", 2))
        .unwrap();
    sch.add_net(SchematicNet {
        name: "NET1".to_string(),
        pins: vec![PinRef::new("J1", "1"), PinRef::new("R1", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "NET2".to_string(),
        pins: vec![PinRef::new("J1", "2"), PinRef::new("R1", "2")],
    })
    .unwrap();

    let netlist = compile_netlist(&sch).unwrap();
    let net1 = netlist.nets.iter().find(|n| n.name == "NET1").unwrap().id;
    let mut board = PcbBoard::new(50.8, 25.4, netlist).unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 12.7,
            y_mm: 12.7,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -2.54,
                    shape: PadShape::Circle { diameter_mm: 1.524 },
                    drill_mm: Some(0.762),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 2.54,
                    shape: PadShape::Circle { diameter_mm: 1.524 },
                    drill_mm: Some(0.762),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 25.4,
            y_mm: 12.7,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -1.27,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.016,
                        height_mm: 1.27,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 1.27,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.016,
                        height_mm: 1.27,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
    board.vias.push(Via {
        net_id: net1,
        x_mm: 19.05,
        y_mm: 10.16,
        pad_diameter_mm: 0.762,
        drill_mm: 0.254,
    });
    board
        .add_mounting_hole(MountingHole {
            x_mm: 38.1,
            y_mm: 12.7,
            drill_mm: 3.048,
        })
        .unwrap();
    board
}

fn default_options(units_metric: bool) -> IpcD356Options {
    IpcD356Options {
        units_metric,
        include_vias: true,
        include_mounting_holes: true,
        include_unconnected_pads: false,
        board_name: "TEST_BOARD".to_string(),
    }
}

fn replace_record_slice(
    ipc_text: &str,
    predicate: impl Fn(&str) -> bool,
    start: usize,
    end: usize,
    replacement: &str,
) -> String {
    assert_eq!(
        replacement.len(),
        end - start,
        "replacement length must match slice width"
    );
    let mut changed = false;
    let mut out = String::with_capacity(ipc_text.len());
    for line in ipc_text.lines() {
        if !changed && predicate(line) {
            let mut mutated = line.to_string();
            mutated.replace_range(start..end, replacement);
            out.push_str(&mutated);
            changed = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    assert!(changed, "mutation predicate matched no record line");
    out
}

fn is_record_line(line: &str) -> bool {
    line.starts_with("317") || line.starts_with("327")
}

#[test]
fn metric_routed_two_layer_board_round_trip() {
    let (_sch, board) = build_routed_two_layer_board();
    let opts = default_options(true);
    let ipc = export_ipc_d356(&board, &opts).expect("metric IPC-D-356A export should succeed");

    let lines: Vec<&str> = ipc.lines().collect();
    assert!(lines.iter().any(|l| l.starts_with("C  ")));
    assert!(lines.contains(&"P  UNITS CUST 0"));
    assert!(lines.contains(&"P  JOB TEST_BOARD"));
    assert!(lines.contains(&"P  CODE 00"));
    assert_eq!(lines.last().copied(), Some("999"));

    for line in lines.iter().filter(|l| is_record_line(l)) {
        assert!(line.is_ascii(), "record must be pure ASCII: {line:?}");
        assert_eq!(line.len(), 80, "record must be 80 chars: {line:?}");
    }

    let parsed: ParsedIpcD356 = parse_ipc_d356(&ipc).expect("parse_ipc_d356 should succeed");
    assert!(parsed.units_metric);
    assert!(!parsed.comments.is_empty());
    let expected_nets: BTreeSet<String> = ["GND", "SIG", "VCC"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(parsed.net_names, expected_nets);

    // Check access side and solder mask side mappings on representative records.
    let j1_1 = parsed
        .records
        .iter()
        .find(|r| r.refdes == "J1" && r.pin == "1")
        .expect("J1-1 record");
    assert_eq!(j1_1.kind, IpcD356RecordKind::ThroughHole);
    assert!(j1_1.plated);
    assert_eq!(j1_1.access_side, PadLayers::ThroughHole);
    assert_eq!(j1_1.solder_mask_side, None);

    let r1_1 = parsed
        .records
        .iter()
        .find(|r| r.refdes == "R1" && r.pin == "1")
        .expect("R1-1 record");
    assert_eq!(r1_1.kind, IpcD356RecordKind::SurfaceMount);
    assert!(r1_1.plated);
    assert_eq!(r1_1.access_side, PadLayers::TopOnly);
    assert_eq!(r1_1.solder_mask_side, Some(Layer::TopCopper));
    assert_eq!(r1_1.drill_mm, None);

    let c1_1 = parsed
        .records
        .iter()
        .find(|r| r.refdes == "C1" && r.pin == "1")
        .expect("C1-1 record");
    assert_eq!(c1_1.kind, IpcD356RecordKind::SurfaceMount);
    assert_eq!(c1_1.access_side, PadLayers::BottomOnly);
    assert_eq!(c1_1.solder_mask_side, Some(Layer::BottomCopper));

    let npth = parsed
        .records
        .iter()
        .find(|r| r.refdes == "NPTH")
        .expect("NPTH record");
    assert_eq!(npth.kind, IpcD356RecordKind::NonPlatedHole);
    assert!(!npth.plated);
    assert_eq!(npth.net_name, "N/C");
    assert_eq!(npth.access_side, PadLayers::ThroughHole);
    assert_eq!(npth.solder_mask_side, None);

    let via = parsed
        .records
        .iter()
        .find(|r| r.refdes == "VIA")
        .expect("VIA record");
    assert_eq!(via.kind, IpcD356RecordKind::ThroughHole);
    assert!(via.plated);
    assert_eq!(via.access_side, PadLayers::ThroughHole);
    assert_eq!(via.solder_mask_side, None);

    let report: IpcD356VerificationReport = verify_ipc_d356_round_trip(&board, &ipc, &opts, 1e-3)
        .expect("metric round-trip verification should pass");
    assert!(report.max_coord_error_mm <= 1e-3);
    assert_eq!(report.net_count, 3);
    assert_eq!(report.tht_pad_count, 2);
    // R1(2) + C1(2) + U1(2 connected; U1.3 omitted) = 6
    assert_eq!(report.smd_pad_count, 6);
    assert_eq!(report.via_count, board.vias.len());
    assert_eq!(report.npth_count, 2);
    assert_eq!(
        report.record_count,
        report.tht_pad_count + report.smd_pad_count + report.via_count + report.npth_count
    );
}

#[test]
fn imperial_routed_two_layer_board_round_trip() {
    let (_sch, board) = build_routed_two_layer_board();
    let opts = default_options(false);
    let ipc = export_ipc_d356(&board, &opts).expect("imperial IPC-D-356A export should succeed");
    assert!(ipc.lines().any(|l| l == "P  UNITS CUST 1"));

    let parsed = parse_ipc_d356(&ipc).expect("imperial parse should succeed");
    assert!(!parsed.units_metric);

    // Standard IPC-D-356A imperial unit is 0.0001 in = 0.00254 mm, so arbitrary mm
    // values have a worst-case quantization half-LSB of 0.00127 mm.
    let report = verify_ipc_d356_round_trip(&board, &ipc, &opts, 1.3e-3)
        .expect("imperial round-trip verification should pass within 0.0001 in half-LSB");
    assert!(
        report.max_coord_error_mm <= 0.00127 + 1e-6,
        "unexpected imperial quantization error: {}",
        report.max_coord_error_mm
    );
    assert_eq!(report.net_count, 3);
    assert_eq!(report.tht_pad_count, 2);
    assert_eq!(report.smd_pad_count, 6);
    assert_eq!(report.via_count, board.vias.len());
    assert_eq!(report.npth_count, 2);
    assert_eq!(
        report.record_count,
        report.tht_pad_count + report.smd_pad_count + report.via_count + report.npth_count
    );

    // On a 10-mil aligned board, imperial round-trip is exact to well under 1e-3 mm.
    let mil_board = build_mil_aligned_board();
    let mil_ipc = export_ipc_d356(&mil_board, &opts).unwrap();
    let mil_report = verify_ipc_d356_round_trip(&mil_board, &mil_ipc, &opts, 1e-3)
        .expect("mil-aligned imperial round-trip should pass <= 1e-3 mm");
    assert!(mil_report.max_coord_error_mm <= 1e-3);
}

#[test]
fn verify_against_fab_package_excellon_drills() {
    let (sch, board) = build_routed_two_layer_board();
    let pkg = export_fab_package(
        &board,
        Some(&sch),
        &DesignRules::fab_ready(),
        &FabPackageOptions::default(),
    )
    .expect("export_fab_package should succeed");

    let metric_opts = default_options(true);
    let ipc_metric = export_ipc_d356(&board, &metric_opts).unwrap();
    let matched = verify_ipc_d356_against_drills(
        &ipc_metric,
        &pkg.pth_drill_excellon,
        Some(&pkg.npth_drill_excellon),
        1e-3,
    )
    .expect("metric IPC-D-356A should match fab package PTH and NPTH Excellon drills");
    assert_eq!(matched, 2 + board.vias.len() + 2);

    // Imperial IPC against metric Excellon drill files within 0.0001 in half-LSB.
    let imperial_ipc = export_ipc_d356(&board, &default_options(false)).unwrap();
    let matched_imp = verify_ipc_d356_against_drills(
        &imperial_ipc,
        &pkg.pth_drill_excellon,
        Some(&pkg.npth_drill_excellon),
        1.3e-3,
    )
    .expect("imperial IPC-D-356A should match fab package drills within 0.0001 in half-LSB");
    assert_eq!(matched_imp, matched);

    // Omitting mounting holes allows npth_drill = None.
    let no_npth_opts = IpcD356Options {
        include_mounting_holes: false,
        ..metric_opts
    };
    let ipc_no_npth = export_ipc_d356(&board, &no_npth_opts).unwrap();
    let matched_pth_only =
        verify_ipc_d356_against_drills(&ipc_no_npth, &pkg.pth_drill_excellon, None, 1e-3)
            .expect("PTH-only IPC should match with npth_drill = None");
    assert_eq!(matched_pth_only, 2 + board.vias.len());

    // NPTH records present with npth_drill = None must fail closed.
    let err = verify_ipc_d356_against_drills(&ipc_metric, &pkg.pth_drill_excellon, None, 1e-3)
        .expect_err("NPTH records without NPTH drill file must fail");
    assert!(
        matches!(err, EdaError::RoundTripMismatch { .. }),
        "expected RoundTripMismatch, got {err:?}"
    );
}

#[test]
fn export_is_byte_identical_deterministic() {
    let (_sch, board) = build_routed_two_layer_board();
    for units_metric in [true, false] {
        let opts = default_options(units_metric);
        let first = export_ipc_d356(&board, &opts).unwrap();
        let second = export_ipc_d356(&board, &opts).unwrap();
        assert_eq!(first, second);
    }

    let empty_name_opts = IpcD356Options {
        board_name: "   ".to_string(),
        ..default_options(true)
    };
    let out = export_ipc_d356(&board, &empty_name_opts).unwrap();
    assert!(out.lines().any(|l| l == "P  JOB BOARD"));
}

#[test]
fn option_toggles_control_unconnected_vias_and_mounting_holes() {
    let (_sch, board) = build_routed_two_layer_board();

    // Unconnected pads omitted by default.
    let base_opts = default_options(true);
    let base_ipc = export_ipc_d356(&board, &base_opts).unwrap();
    let base_parsed = parse_ipc_d356(&base_ipc).unwrap();
    assert!(
        !base_parsed
            .records
            .iter()
            .any(|r| r.refdes == "U1" && r.pin == "3")
    );

    // include_unconnected_pads = true emits U1-3 with net "N/C", excluded from net_names/net_count.
    let nc_opts = IpcD356Options {
        include_unconnected_pads: true,
        ..base_opts.clone()
    };
    let nc_ipc = export_ipc_d356(&board, &nc_opts).unwrap();
    let nc_parsed = parse_ipc_d356(&nc_ipc).unwrap();
    let u1_3 = nc_parsed
        .records
        .iter()
        .find(|r| r.refdes == "U1" && r.pin == "3")
        .expect("U1-3 unconnected pad must be emitted when include_unconnected_pads = true");
    assert_eq!(u1_3.net_name, "N/C");
    assert!(!nc_parsed.net_names.contains("N/C"));
    let nc_report = verify_ipc_d356_round_trip(&board, &nc_ipc, &nc_opts, 1e-3).unwrap();
    assert_eq!(nc_report.net_count, 3);
    assert_eq!(nc_report.smd_pad_count, 7);

    // include_vias = false omits all vias.
    let no_vias_opts = IpcD356Options {
        include_vias: false,
        ..base_opts.clone()
    };
    let no_vias_ipc = export_ipc_d356(&board, &no_vias_opts).unwrap();
    let no_vias_parsed = parse_ipc_d356(&no_vias_ipc).unwrap();
    assert!(!no_vias_parsed.records.iter().any(|r| r.refdes == "VIA"));
    let no_vias_report =
        verify_ipc_d356_round_trip(&board, &no_vias_ipc, &no_vias_opts, 1e-3).unwrap();
    assert_eq!(no_vias_report.via_count, 0);

    // include_mounting_holes = false omits all NPTH holes.
    let no_npth_opts = IpcD356Options {
        include_mounting_holes: false,
        ..base_opts
    };
    let no_npth_ipc = export_ipc_d356(&board, &no_npth_opts).unwrap();
    let no_npth_parsed = parse_ipc_d356(&no_npth_ipc).unwrap();
    assert!(!no_npth_parsed.records.iter().any(|r| r.refdes == "NPTH"));
    let no_npth_report =
        verify_ipc_d356_round_trip(&board, &no_npth_ipc, &no_npth_opts, 1e-3).unwrap();
    assert_eq!(no_npth_report.npth_count, 0);

    // Combined toggle.
    let combo_opts = IpcD356Options {
        units_metric: true,
        include_vias: false,
        include_mounting_holes: false,
        include_unconnected_pads: true,
        board_name: "COMBO".to_string(),
    };
    let combo_ipc = export_ipc_d356(&board, &combo_opts).unwrap();
    let combo_report = verify_ipc_d356_round_trip(&board, &combo_ipc, &combo_opts, 1e-3).unwrap();
    assert_eq!(combo_report.tht_pad_count, 2);
    assert_eq!(combo_report.smd_pad_count, 7);
    assert_eq!(combo_report.via_count, 0);
    assert_eq!(combo_report.npth_count, 0);
    assert_eq!(combo_report.record_count, 9);
}

#[test]
fn parse_rejects_empty_missing_header_missing_eof_and_bad_units() {
    let (_sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();

    for empty in ["", "   \n\t\n"] {
        assert!(parse_ipc_d356(empty).is_err(), "empty input must fail");
    }

    let missing_eof = ipc
        .lines()
        .filter(|l| *l != "999")
        .collect::<Vec<_>>()
        .join("\n");
    assert!(parse_ipc_d356(&missing_eof).is_err());

    let missing_units = ipc
        .lines()
        .filter(|l| !l.starts_with("P  UNITS"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(parse_ipc_d356(&missing_units).is_err());

    for bad_units in [
        "P  UNITS CUST 2",
        "P  UNITS METRIC",
        "P  UNITS CUST 0 EXTRA",
        "P  UNITS CUST",
    ] {
        let mutated = ipc.replace("P  UNITS CUST 0", bad_units);
        assert!(
            parse_ipc_d356(&mutated).is_err(),
            "bad units line {bad_units:?} must fail"
        );
    }
}

#[test]
fn parse_rejects_control_chars_nul_and_non_ascii() {
    let (_sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();

    let with_nul = format!("{ipc}\0");
    assert!(parse_ipc_d356(&with_nul).is_err());

    let with_nul_in_comment = ipc.replace("Generated", "Gen\0erated");
    assert!(parse_ipc_d356(&with_nul_in_comment).is_err());

    let with_bell = ipc.replace("TEST_BOARD", "TEST\x07BOARD");
    assert!(parse_ipc_d356(&with_bell).is_err());

    let with_tab = ipc.replace("TEST_BOARD", "TEST\tBOARD");
    assert!(parse_ipc_d356(&with_tab).is_err());

    let with_non_ascii = replace_record_slice(&ipc, |l| l.starts_with("327"), 3, 6, "éx");
    assert!(parse_ipc_d356(&with_non_ascii).is_err());
}

#[test]
fn parse_rejects_truncated_overlong_and_malformed_columns() {
    let (_sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();

    // Truncated (< 75 chars).
    let truncated = ipc
        .lines()
        .map(|l| if l.starts_with("327") { &l[..60] } else { l })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(parse_ipc_d356(&truncated).is_err());

    // Overlong (> 80 chars).
    let overlong = ipc
        .lines()
        .map(|l| {
            if l.starts_with("327") {
                format!("{l} ")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(parse_ipc_d356(&overlong).is_err());

    // Unknown record code.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 0, 3, "307")).is_err());
    // Non-space in reserved column 17..20.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 17, 20, " X ")).is_err());
    // Missing '-' at col 26.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 26, 27, "_")).is_err());
    // Invalid mid-access flag at col 31.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 31, 32, "Z")).is_err());
    // Invalid plated flag at col 37.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 37, 38, "X")).is_err());
    // 327 SMD with unplated 'U'.
    assert!(
        parse_ipc_d356(&replace_record_slice(
            &ipc,
            |l| l.starts_with("327"),
            37,
            38,
            "U"
        ))
        .is_err()
    );
    // 327 SMD with non-blank drill field.
    assert!(
        parse_ipc_d356(&replace_record_slice(
            &ipc,
            |l| l.starts_with("327"),
            32,
            37,
            "D0500"
        ))
        .is_err()
    );
    // Invalid access side.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 38, 41, "A03")).is_err());
    // Non-space separator at col 41.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 41, 42, "_")).is_err());
    // Missing sign in X coordinate.
    assert!(
        parse_ipc_d356(&replace_record_slice(
            &ipc,
            is_record_line,
            42,
            50,
            "X0010000"
        ))
        .is_err()
    );
    // Invalid rotation.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 68, 72, "R360")).is_err());
    // Non-space separator at col 72.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 72, 73, "_")).is_err());
    // Invalid solder mask side.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 73, 75, "S3")).is_err());
}

#[test]
fn parse_rejects_non_positive_dims_and_bad_drill() {
    let (_sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();

    // Zero and negative drill on 317 record.
    assert!(
        parse_ipc_d356(&replace_record_slice(
            &ipc,
            |l| l.starts_with("317"),
            32,
            37,
            "D0000"
        ))
        .is_err()
    );
    assert!(
        parse_ipc_d356(&replace_record_slice(
            &ipc,
            |l| l.starts_with("317"),
            32,
            37,
            "D-001"
        ))
        .is_err()
    );

    // Zero and negative pad width/height.
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 58, 63, "X0000")).is_err());
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 63, 68, "Y0000")).is_err());
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 58, 63, "X-100")).is_err());
    assert!(parse_ipc_d356(&replace_record_slice(&ipc, is_record_line, 63, 68, "Y-100")).is_err());
}

#[test]
fn parse_rejects_duplicate_and_conflicting_net_refdes_pin() {
    let (_sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();
    let j1_1_line = ipc
        .lines()
        .find(|l| l.contains("J1    -1   "))
        .expect("J1-1 line")
        .to_string();

    // Exact duplicate component (refdes, pin).
    let dup_same_net = ipc.replace("999", &format!("{j1_1_line}\n999"));
    assert!(parse_ipc_d356(&dup_same_net).is_err());

    // Duplicate component (refdes, pin) with conflicting net name.
    let mut conflicting = j1_1_line.clone();
    conflicting.replace_range(3..17, "OTHER_NET     ");
    let dup_conflict = ipc.replace("999", &format!("{conflicting}\n999"));
    assert!(parse_ipc_d356(&dup_conflict).is_err());

    // Multiple VIA or NPTH records sharing (refdes, pin) are allowed by the parser.
    let via_line = ipc
        .lines()
        .find(|l| l.contains("VIA   -"))
        .expect("VIA line")
        .to_string();
    let npth_line = ipc
        .lines()
        .find(|l| l.contains("NPTH  -"))
        .expect("NPTH line")
        .to_string();
    let dup_via_npth = ipc.replace("999", &format!("{via_line}\n{npth_line}\n999"));
    assert!(parse_ipc_d356(&dup_via_npth).is_ok());
}

#[test]
fn round_trip_rejects_swapped_net_shifted_coord_missing_extra_and_unit_mismatch() {
    let (_sch, board) = build_routed_two_layer_board();
    let opts = default_options(true);
    let ipc = export_ipc_d356(&board, &opts).unwrap();

    // Swapped net name on J1-1.
    let swapped = replace_record_slice(
        &ipc,
        |l| l.contains("J1    -1   "),
        3,
        17,
        "GND           ",
    );
    let err = verify_ipc_d356_round_trip(&board, &swapped, &opts, 1e-3).unwrap_err();
    assert!(matches!(err, EdaError::RoundTripMismatch { .. }));

    // Shifted X coordinate beyond tolerance (+0.050 mm on J1-1 at 10.000 mm -> 10.050 mm).
    let shifted = replace_record_slice(&ipc, |l| l.contains("J1    -1   "), 42, 50, "X+010050");
    let err = verify_ipc_d356_round_trip(&board, &shifted, &opts, 1e-3).unwrap_err();
    assert!(matches!(err, EdaError::RoundTripMismatch { .. }));

    // Missing record (drop J1-1).
    let missing = ipc
        .lines()
        .filter(|l| !l.contains("J1    -1   "))
        .collect::<Vec<_>>()
        .join("\n");
    let err = verify_ipc_d356_round_trip(&board, &missing, &opts, 1e-3).unwrap_err();
    assert!(matches!(err, EdaError::RoundTripMismatch { .. }));

    // Extra record.
    let mut extra_line = ipc
        .lines()
        .find(|l| l.contains("R1    -1   "))
        .unwrap()
        .to_string();
    extra_line.replace_range(20..26, "R9    ");
    let extra = ipc.replace("999", &format!("{extra_line}\n999"));
    let err = verify_ipc_d356_round_trip(&board, &extra, &opts, 1e-3).unwrap_err();
    assert!(matches!(err, EdaError::RoundTripMismatch { .. }));

    // Unit mismatch (metric text verified against imperial option).
    let err = verify_ipc_d356_round_trip(&board, &ipc, &default_options(false), 1e-3).unwrap_err();
    assert!(matches!(err, EdaError::RoundTripMismatch { .. }));
}

#[test]
fn verifiers_reject_invalid_tolerance() {
    let (sch, board) = build_routed_two_layer_board();
    let opts = default_options(true);
    let ipc = export_ipc_d356(&board, &opts).unwrap();
    let pkg = export_fab_package(
        &board,
        Some(&sch),
        &DesignRules::fab_ready(),
        &FabPackageOptions::default(),
    )
    .unwrap();

    for bad_tol in [-0.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            verify_ipc_d356_round_trip(&board, &ipc, &opts, bad_tol).is_err(),
            "round-trip verifier must reject tolerance {bad_tol}"
        );
        assert!(
            verify_ipc_d356_against_drills(
                &ipc,
                &pkg.pth_drill_excellon,
                Some(&pkg.npth_drill_excellon),
                bad_tol
            )
            .is_err(),
            "drill verifier must reject tolerance {bad_tol}"
        );
    }
}

#[test]
fn drill_verify_rejects_missing_shifted_and_diameter_mismatched_holes() {
    let (sch, board) = build_routed_two_layer_board();
    let ipc = export_ipc_d356(&board, &default_options(true)).unwrap();
    let pkg = export_fab_package(
        &board,
        Some(&sch),
        &DesignRules::fab_ready(),
        &FabPackageOptions::default(),
    )
    .unwrap();

    // Shifted PTH hole (J1-1 moved +0.050 mm).
    let shifted_pth =
        replace_record_slice(&ipc, |l| l.contains("J1    -1   "), 42, 50, "X+010050");
    assert!(matches!(
        verify_ipc_d356_against_drills(
            &shifted_pth,
            &pkg.pth_drill_excellon,
            Some(&pkg.npth_drill_excellon),
            1e-3,
        ),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Missing PTH hole (drop J1-1).
    let missing_pth = ipc
        .lines()
        .filter(|l| !l.contains("J1    -1   "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(matches!(
        verify_ipc_d356_against_drills(
            &missing_pth,
            &pkg.pth_drill_excellon,
            Some(&pkg.npth_drill_excellon),
            1e-3,
        ),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Shifted NPTH hole (first NPTH moved +0.100 mm).
    let shifted_npth =
        replace_record_slice(&ipc, |l| l.contains("NPTH  -1   "), 42, 50, "X+004100");
    assert!(matches!(
        verify_ipc_d356_against_drills(
            &shifted_npth,
            &pkg.pth_drill_excellon,
            Some(&pkg.npth_drill_excellon),
            1e-3,
        ),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Missing NPTH hole.
    let missing_npth = ipc
        .lines()
        .filter(|l| !l.contains("NPTH  -1   "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(matches!(
        verify_ipc_d356_against_drills(
            &missing_npth,
            &pkg.pth_drill_excellon,
            Some(&pkg.npth_drill_excellon),
            1e-3,
        ),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Drill diameter mismatch (J1-1 changed from D0900 to D1000).
    let bad_diam = replace_record_slice(&ipc, |l| l.contains("J1    -1   "), 32, 37, "D1000");
    assert!(matches!(
        verify_ipc_d356_against_drills(
            &bad_diam,
            &pkg.pth_drill_excellon,
            Some(&pkg.npth_drill_excellon),
            1e-3,
        ),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn export_rejects_invalid_inputs() {
    let (_sch, base_board) = build_routed_two_layer_board();

    // Control char in board_name.
    let bad_name = IpcD356Options {
        board_name: "BAD\x07NAME".to_string(),
        ..default_options(true)
    };
    assert!(export_ipc_d356(&base_board, &bad_name).is_err());

    // Literal "N/C" net name collides with no-connect marker.
    let mut nc_net_board = base_board.clone();
    nc_net_board.netlist.nets[0].name = "N/C".to_string();
    assert!(export_ipc_d356(&nc_net_board, &default_options(true)).is_err());

    // Non-finite via coordinate.
    let mut nan_via_board = base_board.clone();
    nan_via_board.vias[0].x_mm = f64::NAN;
    assert!(export_ipc_d356(&nan_via_board, &default_options(true)).is_err());

    // Negative mounting hole drill.
    let mut neg_drill_board = base_board.clone();
    neg_drill_board.mounting_holes[0].drill_mm = -1.0;
    assert!(export_ipc_d356(&neg_drill_board, &default_options(true)).is_err());

    // Metric drill overflowing D#### (> 9.999 mm).
    let mut huge_drill_board = base_board.clone();
    huge_drill_board.mounting_holes[0].drill_mm = 12.0;
    assert!(export_ipc_d356(&huge_drill_board, &default_options(true)).is_err());

    // Net name wider than 14-char IPC-D-356A field.
    let mut long_net_board = base_board;
    long_net_board.netlist.nets[0].name = "NET_NAME_TOO_LONG".to_string();
    assert!(export_ipc_d356(&long_net_board, &default_options(true)).is_err());
}
