use std::fs;
use std::path::PathBuf;

use eda_pcb::{
    compile_netlist, discover_broadsword_scratch_dir, enforce_drc, export_fab_files,
    parse_excellon, parse_gerber_rs274x, read_scratch_artifact, route_board, run_drc, run_erc,
    verify_fab_round_trip, write_scratch_artifact, DesignRules, DrcViolationKind, EdaConfig,
    EdaError, FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, RouterOptions, Schematic, SchematicComponent, SchematicNet,
    SchematicPin, TraceSegment, Via,
};

fn build_two_net_crossing_board() -> PcbBoard {
    let mut sch = Schematic::new();
    sch.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "DIP4".to_string(),
        value: "IC".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Output,
            },
        ],
    })
    .unwrap();
    sch.add_component(SchematicComponent {
        refdes: "U2".to_string(),
        footprint: "DIP4".to_string(),
        value: "IC".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Input,
            },
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N_A".to_string(),
        pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N_B".to_string(),
        pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
    })
    .unwrap();

    run_erc(&sch).unwrap();
    let netlist = compile_netlist(&sch).unwrap();
    let mut board = PcbBoard::new(30.0, 20.0, netlist).unwrap();

    // U1 on TopOnly at x=6.12 (off-grid!)
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 6.12,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // U2 on TopOnly at x=24.13 (off-grid!), rotated 180 deg so pins cross!
    board
        .add_placement(FootprintPlacement {
            refdes: "U2".to_string(),
            x_mm: 24.13,
            y_mm: 10.0,
            rotation_deg: 180.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // TopCopper keepout bar from y=2..18 forces BottomCopper + Vias
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 14.0,
            min_y_mm: 2.0,
            max_x_mm: 16.0,
            max_y_mm: 18.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();

    board
}

#[test]
fn route_crossing_offgrid_board_with_vias_and_drc_and_fab_roundtrip() {
    let mut board = build_two_net_crossing_board();
    let opts = RouterOptions::default();
    let summary = route_board(&mut board, &opts).expect("routing should succeed");
    assert_eq!(summary.routed_nets, 2);
    assert_eq!(summary.total_nets, 2);
    assert!(summary.via_count >= 2);

    let report = enforce_drc(&board, &DesignRules::default()).expect("DRC should pass");
    assert!(report.passed);
    assert_eq!(report.violations.len(), 0);

    let fab = export_fab_files(&board).expect("fab export should succeed");
    let round_trip = verify_fab_round_trip(&board, &fab, 1e-3).expect("round-trip should pass");
    assert!(round_trip.max_coord_error_mm <= 1e-3);
    assert_eq!(round_trip.drill_hits, summary.via_count);
}

#[test]
fn drc_catches_all_negative_control_violations() {
    let mut base = build_two_net_crossing_board();
    route_board(&mut base, &RouterOptions::default()).unwrap();
    let rules = DesignRules::default();

    // 1. ShortCircuit
    let mut short_board = base.clone();
    short_board.traces.push(TraceSegment {
        net_id: eda_pcb::NetId(0),
        layer: Layer::TopCopper,
        start: [6.12, 13.0],
        end: [6.12, 7.0],
        width_mm: 0.30,
    });
    let r = run_drc(&short_board, &rules).unwrap();
    assert!(!r.passed);
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::ShortCircuit));
    assert!(matches!(
        enforce_drc(&short_board, &rules),
        Err(EdaError::DrcViolation { .. })
    ));

    // 2. TraceWidth
    let mut thin_board = base.clone();
    thin_board.traces[0].width_mm = 0.10;
    let r = run_drc(&thin_board, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::TraceWidth));

    // 3. CopperClearance
    let mut clear_board = base.clone();
    clear_board.traces.push(TraceSegment {
        net_id: eda_pcb::NetId(1),
        layer: Layer::TopCopper,
        start: [6.12, 12.45],
        end: [8.0, 12.45],
        width_mm: 0.25,
    });
    let r = run_drc(&clear_board, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::CopperClearance));

    // 4. DrillSize & AnnularRing
    let mut bad_via = base.clone();
    bad_via.vias.push(Via {
        net_id: eda_pcb::NetId(0),
        x_mm: 10.0,
        y_mm: 4.0,
        pad_diameter_mm: 0.35,
        drill_mm: 0.20,
    });
    let r = run_drc(&bad_via, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillSize));
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::AnnularRing));

    // 5. DrillToDrillClearance
    let mut close_drills = base.clone();
    close_drills.vias.push(Via {
        net_id: eda_pcb::NetId(0),
        x_mm: 10.0,
        y_mm: 4.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    close_drills.vias.push(Via {
        net_id: eda_pcb::NetId(0),
        x_mm: 10.40,
        y_mm: 4.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    let r = run_drc(&close_drills, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillToDrillClearance));

    // 6. KeepoutViolation
    let mut keepout_hit = base.clone();
    keepout_hit.traces.push(TraceSegment {
        net_id: eda_pcb::NetId(0),
        layer: Layer::TopCopper,
        start: [14.5, 10.0],
        end: [15.5, 10.0],
        width_mm: 0.25,
    });
    let r = run_drc(&keepout_hit, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::KeepoutViolation));

    // 7. BoardEdgeClearance
    let mut edge_hit = base.clone();
    edge_hit.traces.push(TraceSegment {
        net_id: eda_pcb::NetId(0),
        layer: Layer::BottomCopper,
        start: [1.0, 0.2],
        end: [5.0, 0.2],
        width_mm: 0.25,
    });
    let r = run_drc(&edge_hit, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::BoardEdgeClearance));

    // 8. UnroutedNet
    let unrouted = build_two_net_crossing_board();
    let r = run_drc(&unrouted, &rules).unwrap();
    assert_eq!(r.routed_nets, 0);
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::UnroutedNet));

    // 9. DrillToCopperClearance (foreign copper within min_drill_to_copper_mm of via drill)
    let mut drill_copper = base.clone();
    drill_copper.vias.push(Via {
        net_id: eda_pcb::NetId(0),
        x_mm: 10.0,
        y_mm: 4.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    drill_copper.traces.push(TraceSegment {
        net_id: eda_pcb::NetId(1),
        layer: Layer::BottomCopper,
        start: [9.0, 4.35],
        end: [11.0, 4.35],
        width_mm: 0.25,
    });
    let r = run_drc(&drill_copper, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillToCopperClearance));
}

#[test]
fn cardinal_routing_and_ripup_reroute_resolve_congested_crossing() {
    let mut sch = Schematic::new();
    sch.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "DIP".to_string(),
        value: "IC".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Output,
            },
        ],
    })
    .unwrap();
    sch.add_component(SchematicComponent {
        refdes: "U2".to_string(),
        footprint: "DIP".to_string(),
        value: "IC".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Input,
            },
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N1".to_string(),
        pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N2".to_string(),
        pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N3".to_string(),
        pins: vec![PinRef::new("U1", "3"), PinRef::new("U2", "3")],
    })
    .unwrap();

    let netlist = compile_netlist(&sch).unwrap();
    let mut board = PcbBoard::new(26.0, 14.0, netlist).unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 5.0,
            y_mm: 7.0,
            rotation_deg: 270.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "3".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "U2".to_string(),
            x_mm: 21.0,
            y_mm: 7.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "3".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 0.8,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    let opts = RouterOptions {
        octilinear: false,
        ..RouterOptions::default()
    };
    let summary = route_board(&mut board, &opts).unwrap();
    assert_eq!(summary.routed_nets, 3);
    let report = enforce_drc(&board, &DesignRules::default()).unwrap();
    assert!(report.passed);
    let fab = export_fab_files(&board).unwrap();
    let rt = verify_fab_round_trip(&board, &fab, 1e-3).unwrap();
    assert!(rt.max_coord_error_mm <= 1e-3);
}

#[test]
fn router_fails_closed_when_pad_completely_walled_off_by_keepout() {
    let mut board = build_two_net_crossing_board();
    // Surround U1 entirely with a keepout on both layers
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 8.5,
            min_y_mm: 0.1,
            max_x_mm: 10.5,
            max_y_mm: 19.9,
            layer: None,
        })
        .unwrap();

    let err = route_board(&mut board, &RouterOptions::default()).unwrap_err();
    assert!(matches!(err, EdaError::RoutingFailed { .. }));
}

#[test]
fn fab_parsers_reject_corrupt_gerber_and_excellon_and_mismatch() {
    assert!(matches!(
        parse_gerber_rs274x("%MOIN*%\nM02*\n"),
        Err(EdaError::GerberFormat { .. })
    ));
    assert!(matches!(
        parse_gerber_rs274x("%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nD99*\nM02*\n"),
        Err(EdaError::GerberFormat { .. })
    ));
    assert!(matches!(
        parse_excellon("M48\nINCH\n%\nG90\nM30\n"),
        Err(EdaError::ExcellonFormat { .. })
    ));
    assert!(matches!(
        parse_excellon("M48\nMETRIC,TZ\nT01C0.300\n%\nG90\nX1.0Y2.0\nM30\n"),
        Err(EdaError::ExcellonFormat { .. })
    ));

    let mut board = build_two_net_crossing_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let mut fab = export_fab_files(&board).unwrap();
    fab.drill_excellon = fab.drill_excellon.replace("M30", "X1.000Y1.000\nM30");
    assert!(matches!(
        verify_fab_round_trip(&board, &fab, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn scratch_artifact_roundtrip_uses_unique_per_test_dir_and_cleans_up() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = EdaConfig::load_from_crate_dir(&crate_dir).unwrap();
    let scratch = discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels).unwrap();
    let test_subdir = format!("node314-eda/test_rt_{}", std::process::id());
    let path = write_scratch_artifact(
        &scratch,
        &test_subdir,
        "sample.gbr",
        b"%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nM02*\n",
        cfg.max_output_bytes,
    )
    .unwrap();
    let read_back =
        read_scratch_artifact(&scratch, &test_subdir, "sample.gbr", cfg.max_input_bytes).unwrap();
    assert!(read_back.contains("M02*"));
    let _ = fs::remove_dir_all(path.parent().unwrap());
}
