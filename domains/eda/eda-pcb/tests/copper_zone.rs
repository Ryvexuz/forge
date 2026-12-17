use std::collections::BTreeSet;

use eda_pcb::{
    CopperZone, DesignRules, DrcViolationKind, EdaError, FabPackageOptions, FootprintPlacement,
    KeepoutZone, Layer, MountingHole, NetId, PadDef, PadLayers, PadShape, PcbBoard, PinDirection,
    PinRef, RouterOptions, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    SpokeDirection, TraceSegment, VisualVerifyOptions, compile_netlist, enforce_drc,
    enforce_visual_verification, export_fab_files_with_rules, export_fab_package,
    parse_gerber_rs274x, route_board, run_drc, run_erc, verify_fab_package, verify_fab_round_trip,
};

fn build_routed_six_component_board() -> (Schematic, PcbBoard) {
    let mut sch = Schematic::new();

    sch.add_component(SchematicComponent {
        refdes: "J1".to_string(),
        footprint: "HDR-1X4".to_string(),
        value: "CONN_4".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::PowerOut,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::PowerOut,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "4".to_string(),
                direction: PinDirection::Input,
            },
        ],
    })
    .unwrap();

    sch.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "SOIC-6".to_string(),
        value: "DRV_IC".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::PowerIn,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::PowerIn,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "4".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "5".to_string(),
                direction: PinDirection::Bidirectional,
            },
            SchematicPin {
                name: "6".to_string(),
                direction: PinDirection::Output,
            },
        ],
    })
    .unwrap();

    for refdes in ["R1", "R2"] {
        sch.add_component(SchematicComponent {
            refdes: refdes.to_string(),
            footprint: "R_0805".to_string(),
            value: "10k".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
    }

    sch.add_component(SchematicComponent {
        refdes: "C1".to_string(),
        footprint: "C_0805".to_string(),
        value: "100nF, 25V".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .unwrap();

    sch.add_component(SchematicComponent {
        refdes: "C2".to_string(),
        footprint: "C_0805".to_string(),
        value: "1uF".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .unwrap();

    sch.add_net(SchematicNet {
        name: "VCC".to_string(),
        pins: vec![
            PinRef::new("J1", "1"),
            PinRef::new("U1", "1"),
            PinRef::new("R1", "1"),
            PinRef::new("C2", "1"),
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![
            PinRef::new("J1", "2"),
            PinRef::new("U1", "2"),
            PinRef::new("C1", "2"),
            PinRef::new("C2", "2"),
            PinRef::new("R2", "2"),
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "SIG_A".to_string(),
        pins: vec![PinRef::new("U1", "3"), PinRef::new("J1", "3")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "SIG_B".to_string(),
        pins: vec![PinRef::new("U1", "4"), PinRef::new("J1", "4")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "SIG_C".to_string(),
        pins: vec![
            PinRef::new("U1", "5"),
            PinRef::new("R1", "2"),
            PinRef::new("R2", "1"),
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "SIG_D".to_string(),
        pins: vec![PinRef::new("U1", "6"), PinRef::new("C1", "1")],
    })
    .unwrap();

    run_erc(&sch).unwrap();
    let netlist = compile_netlist(&sch).unwrap();
    let mut board = PcbBoard::new(60.0, 44.0, netlist).unwrap();
    board.attach_schematic_metadata(&sch);

    for (mx, my) in [(4.0, 4.0), (56.0, 4.0), (4.0, 40.0), (56.0, 40.0)] {
        board
            .add_mounting_hole(MountingHole {
                x_mm: mx,
                y_mm: my,
                drill_mm: 3.2,
            })
            .unwrap();
    }

    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 10.0,
            y_mm: 22.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: (0..4)
                .map(|i| PadDef {
                    pin: (i + 1).to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -4.5 + i as f64 * 3.0,
                    shape: PadShape::Circle { diameter_mm: 1.5 },
                    drill_mm: Some(0.8),
                    layers: PadLayers::ThroughHole,
                })
                .collect(),
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 24.0,
            y_mm: 22.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: [
                ("1", -3.0, -3.0),
                ("2", -3.0, 0.0),
                ("3", -3.0, 3.0),
                ("4", 3.0, 3.0),
                ("5", 3.0, 0.0),
                ("6", 3.0, -3.0),
            ]
            .into_iter()
            .map(|(pin, rx, ry)| PadDef {
                pin: pin.to_string(),
                rel_x_mm: rx,
                rel_y_mm: ry,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.9,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            })
            .collect(),
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 44.0,
            y_mm: 31.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: [("-2", -2.0, "1"), ("2", 2.0, "2")]
                .into_iter()
                .map(|(_, rx, pin)| PadDef {
                    pin: pin.to_string(),
                    rel_x_mm: rx,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                })
                .collect(),
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "R2".to_string(),
            x_mm: 44.0,
            y_mm: 22.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: [(-2.0, "1"), (2.0, "2")]
                .into_iter()
                .map(|(rx, pin)| PadDef {
                    pin: pin.to_string(),
                    rel_x_mm: rx,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                })
                .collect(),
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "C1".to_string(),
            x_mm: 44.0,
            y_mm: 12.0,
            rotation_deg: 180.0,
            side: Layer::TopCopper,
            pads: [(-2.0, "1"), (2.0, "2")]
                .into_iter()
                .map(|(rx, pin)| PadDef {
                    pin: pin.to_string(),
                    rel_x_mm: rx,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                })
                .collect(),
        })
        .unwrap();

    board
        .add_placement(FootprintPlacement {
            refdes: "C2".to_string(),
            x_mm: 24.0,
            y_mm: 10.0,
            rotation_deg: 90.0,
            side: Layer::BottomCopper,
            pads: [(-2.0, "1"), (2.0, "2")]
                .into_iter()
                .map(|(rx, pin)| PadDef {
                    pin: pin.to_string(),
                    rel_x_mm: rx,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                })
                .collect(),
        })
        .unwrap();

    board
        .add_keepout(KeepoutZone {
            min_x_mm: 33.0,
            min_y_mm: 2.0,
            max_x_mm: 35.0,
            max_y_mm: 42.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();

    let summary = route_board(&mut board, &RouterOptions::default()).expect("routing should pass");
    assert_eq!(summary.routed_nets, 6);
    (sch, board)
}

fn find_net(board: &PcbBoard, name: &str) -> NetId {
    board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == name)
        .map(|n| n.id)
        .expect("net should exist")
}

#[test]
fn gnd_copper_zone_on_routed_six_component_board_passes_drc_and_emits_g36_g37() {
    let (sch, mut board) = build_routed_six_component_board();
    let gnd = find_net(&board, "GND");

    let clearance_mm = 0.30;
    let zone = CopperZone::rectangle(gnd, Layer::BottomCopper, 0.5, 0.5, 59.5, 43.5)
        .with_clearance(clearance_mm)
        .with_edge_clearance(0.35)
        .with_thermal_relief(0.30, 0.35);
    board.add_copper_zone(zone).unwrap();

    let pour_summary = board.pour_copper_zones().expect("zone pour should succeed");
    assert_eq!(pour_summary.zones_poured, 1);
    assert!(pour_summary.total_regions > 5);
    assert!(
        pour_summary.total_poured_area_mm2 > 1200.0,
        "expected large GND plane area on 60x44 mm board, got {:.2} mm^2",
        pour_summary.total_poured_area_mm2
    );

    let filled = board.copper_zones[0]
        .filled
        .as_ref()
        .expect("zone should be filled");

    // Verify thermal-relief spokes on bottom-layer GND pads J1.2 (TH) and C2.2 (Bottom SMD)
    let j1_gnd = PinRef::new("J1", "2");
    let c2_gnd = PinRef::new("C2", "2");
    assert!(
        filled.connected_pads.contains(&j1_gnd),
        "J1.2 should connect to bottom GND pour"
    );
    assert!(
        filled.connected_pads.contains(&c2_gnd),
        "C2.2 should connect to bottom GND pour"
    );
    assert!(
        filled.spoke_count_for_pad(&j1_gnd) >= 2,
        "expected multiple thermal spokes on J1.2, got {}",
        filled.spoke_count_for_pad(&j1_gnd)
    );
    assert_eq!(
        filled.spoke_count_for_pad(&c2_gnd),
        4,
        "C2.2 has clear perimeter on bottom layer and should receive all 4 cardinal spokes"
    );
    let c2_dirs: BTreeSet<SpokeDirection> = filled
        .thermal_spokes
        .iter()
        .filter(|s| s.pad_pin == c2_gnd)
        .map(|s| s.direction)
        .collect();
    assert_eq!(c2_dirs.len(), 4);

    // Enforce fab-ready DRC with stricter 0.25 mm clearance rule — proves 0.30 mm pullback margin!
    let strict_rules = DesignRules {
        min_clearance_mm: 0.25,
        ..DesignRules::fab_ready()
    };
    let drc = enforce_drc(&board, &strict_rules)
        .expect("board with poured GND zone should pass strict DRC with 0 violations");
    assert!(drc.passed);
    assert_eq!(drc.violations.len(), 0);
    assert_eq!(drc.routed_nets, 6);

    // Export full FabPackage and verify G36*..G37* region emission & round-trip parsing
    let opts = FabPackageOptions::default();
    let pkg = export_fab_package(&board, Some(&sch), &strict_rules, &opts)
        .expect("fab package export with copper zone should succeed");

    let expected_poly_count = filled.gerber_polygons().len();
    assert!(expected_poly_count > 5);
    assert_eq!(
        pkg.bottom_copper_gbl.matches("G36*\n").count(),
        expected_poly_count
    );
    assert_eq!(
        pkg.bottom_copper_gbl.matches("G37*\n").count(),
        expected_poly_count
    );
    assert_eq!(pkg.top_copper_gtl.matches("G36*").count(), 0);

    let parsed_bot = parse_gerber_rs274x(&pkg.bottom_copper_gbl).expect("GBL with G36/G37 parses");
    assert_eq!(parsed_bot.regions.len(), expected_poly_count);

    let fab_report = verify_fab_package(&board, &pkg, &opts, 1e-3)
        .expect("verify_fab_package should verify copper zone regions");
    assert_eq!(fab_report.silk_over_pad_violations, 0);
    assert_eq!(fab_report.mask_bridge_violations, 0);

    // Legacy export also emits G36*/G37* when zones exist and passes round-trip
    let legacy = export_fab_files_with_rules(&board, &strict_rules).unwrap();
    assert_eq!(
        legacy.bottom_copper_gbr.matches("G36*\n").count(),
        expected_poly_count
    );
    verify_fab_round_trip(&board, &legacy, 1e-3).unwrap();

    // Independent visual verifier confirms 100% alignment, 0 silk-over-pad, outline containment
    let vis = enforce_visual_verification(&pkg, &VisualVerifyOptions::default())
        .expect("visual verifier should pass on GND-poured FabPackage");
    assert!(vis.report.passed);
    assert_eq!(vis.report.bottom_copper_regions, expected_poly_count);
    assert_eq!(vis.report.pad_mask_alignment_ratio, 1.0);
    assert_eq!(vis.report.drill_alignment_ratio, 1.0);
    assert_eq!(vis.report.total_silk_over_pad_pixels, 0);
    assert_eq!(vis.report.outside_outline_pixels, 0);
}

#[test]
fn non_rectangular_polygon_zone_on_top_layer_respects_keepout_and_passes_drc() {
    let (sch, mut board) = build_routed_six_component_board();
    let gnd = find_net(&board, "GND");

    // L-shaped polygon on TopCopper wrapping around the left & bottom of the board
    let l_poly = vec![
        [0.6, 0.6],
        [59.4, 0.6],
        [59.4, 18.0],
        [31.0, 18.0],
        [31.0, 43.4],
        [0.6, 43.4],
    ];
    let top_zone = CopperZone::polygon(gnd, Layer::TopCopper, l_poly)
        .with_clearance(0.28)
        .with_edge_clearance(0.35)
        .with_thermal_relief(0.28, 0.32);
    let bot_zone = CopperZone::rectangle(gnd, Layer::BottomCopper, 0.6, 0.6, 59.4, 43.4)
        .with_clearance(0.28)
        .with_edge_clearance(0.35)
        .with_thermal_relief(0.28, 0.32);
    board.add_copper_zone(top_zone).unwrap();
    board.add_copper_zone(bot_zone).unwrap();

    let summary = board.pour_copper_zones().unwrap();
    assert_eq!(summary.zones_poured, 2);
    assert!(summary.total_thermal_spokes >= 6);

    let rules = DesignRules::fab_ready();
    enforce_drc(&board, &rules).expect("dual-layer L-shape + rect GND pours must pass DRC");

    let opts = FabPackageOptions::default();
    let pkg = export_fab_package(&board, Some(&sch), &rules, &opts).unwrap();
    assert!(pkg.top_copper_gtl.contains("G36*\n"));
    assert!(pkg.bottom_copper_gbl.contains("G36*\n"));
    verify_fab_package(&board, &pkg, &opts, 1e-3).unwrap();
    enforce_visual_verification(&pkg, &VisualVerifyOptions::default()).unwrap();
}

#[test]
fn copper_zone_pour_establishes_electrical_connectivity_through_thermal_spokes() {
    let mut sch = Schematic::new();
    for refdes in ["R1", "R2"] {
        sch.add_component(SchematicComponent {
            refdes: refdes.to_string(),
            footprint: "R_0805".to_string(),
            value: "10k".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
    }
    sch.add_net(SchematicNet {
        name: "SIG".to_string(),
        pins: vec![PinRef::new("R1", "1"), PinRef::new("R2", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![PinRef::new("R1", "2"), PinRef::new("R2", "2")],
    })
    .unwrap();
    let nl = compile_netlist(&sch).unwrap();
    let sig = nl.nets.iter().find(|n| n.name == "SIG").unwrap().id;
    let gnd = nl.nets.iter().find(|n| n.name == "GND").unwrap().id;

    let mut board = PcbBoard::new(30.0, 20.0, nl).unwrap();
    for (refdes, x) in [("R1", 8.0), ("R2", 22.0)] {
        board
            .add_placement(FootprintPlacement {
                refdes: refdes.to_string(),
                x_mm: x,
                y_mm: 10.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: vec![
                    PadDef {
                        pin: "1".to_string(),
                        rel_x_mm: 0.0,
                        rel_y_mm: -2.0,
                        shape: PadShape::Rect {
                            width_mm: 1.2,
                            height_mm: 1.0,
                        },
                        drill_mm: None,
                        layers: PadLayers::TopOnly,
                    },
                    PadDef {
                        pin: "2".to_string(),
                        rel_x_mm: 0.0,
                        rel_y_mm: 2.0,
                        shape: PadShape::Rect {
                            width_mm: 1.2,
                            height_mm: 1.0,
                        },
                        drill_mm: None,
                        layers: PadLayers::TopOnly,
                    },
                ],
            })
            .unwrap();
    }
    // Route ONLY SIG; leave GND unrouted by traces
    board.traces.push(TraceSegment {
        net_id: sig,
        layer: Layer::TopCopper,
        start: [8.0, 8.0],
        end: [22.0, 8.0],
        width_mm: 0.30,
    });

    // Without the copper zone, GND is unrouted
    let before = run_drc(&board, &DesignRules::fab_ready()).unwrap();
    assert!(!before.passed);
    assert!(
        before
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::UnroutedNet)
    );

    // Pour a GND zone on TopCopper with 4-spoke thermal reliefs -> connects R1.2 to R2.2!
    let zone = CopperZone::rectangle(gnd, Layer::TopCopper, 1.0, 1.0, 29.0, 19.0)
        .with_clearance(0.30)
        .with_edge_clearance(0.40)
        .with_thermal_relief(0.30, 0.35);
    board.add_copper_zone(zone).unwrap();
    board.pour_copper_zones().unwrap();

    let filled = board.copper_zones[0].filled.as_ref().unwrap();
    assert_eq!(filled.spoke_count_for_pad(&PinRef::new("R1", "2")), 4);
    assert_eq!(filled.spoke_count_for_pad(&PinRef::new("R2", "2")), 4);

    let after = enforce_drc(&board, &DesignRules::fab_ready())
        .expect("GND copper zone should complete electrical connectivity");
    assert!(after.passed);
    assert_eq!(after.routed_nets, 2);
}

#[test]
fn copper_zone_drc_detects_clearance_violation_short_circuit_and_invalid_polygons() {
    let (_sch, mut board) = build_routed_six_component_board();
    let gnd = find_net(&board, "GND");
    let vcc = find_net(&board, "VCC");
    let rules = DesignRules::fab_ready();

    // 1. Insufficient clearance (0.05 mm < 0.20 mm rule) -> CopperClearance violation
    let mut low_clear_board = board.clone();
    low_clear_board
        .add_copper_zone(
            CopperZone::rectangle(gnd, Layer::BottomCopper, 1.0, 1.0, 59.0, 43.0)
                .with_clearance(0.05)
                .with_edge_clearance(0.35),
        )
        .unwrap();
    low_clear_board.pour_copper_zones().unwrap();
    let report = run_drc(&low_clear_board, &rules).unwrap();
    assert!(!report.passed);
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::CopperClearance),
        "expected CopperClearance violation, got {:?}",
        report.violations
    );

    // 2. Zero clearance (touching foreign pads/traces) -> ShortCircuit violation
    let mut short_board = board.clone();
    short_board
        .add_copper_zone(
            CopperZone::rectangle(gnd, Layer::BottomCopper, 1.0, 1.0, 59.0, 43.0)
                .with_clearance(0.0)
                .with_edge_clearance(0.35),
        )
        .unwrap();
    short_board.pour_copper_zones().unwrap();
    let short_report = run_drc(&short_board, &rules).unwrap();
    assert!(!short_report.passed);
    assert!(
        short_report
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::ShortCircuit),
        "expected ShortCircuit violation, got {:?}",
        short_report.violations
    );

    // 3. Stale pour: pour cleanly, then inject a foreign VCC trace across poured copper -> ShortCircuit
    board
        .add_copper_zone(
            CopperZone::rectangle(gnd, Layer::BottomCopper, 1.0, 1.0, 59.0, 43.0)
                .with_clearance(0.30)
                .with_edge_clearance(0.35),
        )
        .unwrap();
    board.pour_copper_zones().unwrap();
    enforce_drc(&board, &rules).unwrap();
    board.traces.push(TraceSegment {
        net_id: vcc,
        layer: Layer::BottomCopper,
        start: [48.0, 10.0],
        end: [54.0, 10.0],
        width_mm: 0.30,
    });
    let stale_report = run_drc(&board, &rules).unwrap();
    assert!(!stale_report.passed);
    assert!(
        stale_report
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::ShortCircuit),
        "expected ShortCircuit when foreign trace crosses cached pour, got {:?}",
        stale_report.violations
    );

    // 4. Reject self-intersecting bowtie polygon and unknown net ID
    let bowtie = vec![[1.0, 1.0], [10.0, 10.0], [10.0, 1.0], [1.0, 10.0]];
    assert!(matches!(
        board.add_copper_zone(CopperZone::polygon(gnd, Layer::TopCopper, bowtie)),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        board.add_copper_zone(CopperZone::rectangle(
            NetId(9999),
            Layer::TopCopper,
            1.0,
            1.0,
            10.0,
            10.0
        )),
        Err(EdaError::InvalidInput { .. })
    ));
}

#[test]
fn multi_zone_priority_and_solid_connection_and_malformed_g36_g37_rejected() {
    let (sch, mut board) = build_routed_six_component_board();
    let gnd = find_net(&board, "GND");
    let vcc = find_net(&board, "VCC");

    // Higher-priority VCC zone on the left half + lower-priority GND zone across the full board
    let vcc_zone = CopperZone::rectangle(vcc, Layer::BottomCopper, 1.0, 1.0, 26.0, 43.0)
        .with_clearance(0.30)
        .with_edge_clearance(0.35)
        .with_solid_connection()
        .with_priority(10);
    let gnd_zone = CopperZone::rectangle(gnd, Layer::BottomCopper, 1.0, 1.0, 59.0, 43.0)
        .with_clearance(0.30)
        .with_edge_clearance(0.35)
        .with_thermal_relief(0.30, 0.35)
        .with_priority(0);

    board.add_copper_zone(gnd_zone).unwrap();
    board.add_copper_zone(vcc_zone).unwrap();
    let summary = board.pour_copper_zones().unwrap();
    assert_eq!(summary.zones_poured, 2);
    assert!(
        board.copper_zones[0]
            .filled
            .as_ref()
            .unwrap()
            .poured_area_mm2
            > 400.0
    );
    assert!(
        board.copper_zones[1]
            .filled
            .as_ref()
            .unwrap()
            .poured_area_mm2
            > 300.0
    );
    // Solid-connection VCC zone generates 0 thermal spokes (connects solidly)
    assert_eq!(
        board.copper_zones[1]
            .filled
            .as_ref()
            .unwrap()
            .thermal_spokes
            .len(),
        0
    );

    let rules = DesignRules::fab_ready();
    enforce_drc(&board, &rules).expect("multi-zone priority pullback must pass DRC with 0 shorts");

    let opts = FabPackageOptions::default();
    let pkg = export_fab_package(&board, Some(&sch), &rules, &opts).unwrap();
    verify_fab_package(&board, &pkg, &opts, 1e-3).unwrap();
    enforce_visual_verification(&pkg, &VisualVerifyOptions::default()).unwrap();

    // Malformed Gerber G36*/G37* region statements must fail closed in parser
    let unclosed_g36 = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nG36*\nX0Y0D02*\nX1000000Y0D01*\nX1000000Y1000000D01*\nX0Y0D01*\nM02*\n";
    assert!(matches!(
        parse_gerber_rs274x(unclosed_g36),
        Err(EdaError::GerberFormat { .. })
    ));
    let unmatched_g37 = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nG37*\nM02*\n";
    assert!(matches!(
        parse_gerber_rs274x(unmatched_g37),
        Err(EdaError::GerberFormat { .. })
    ));
    let flash_in_g36 = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n%ADD10C,1.000000*%\nG01*\nD10*\nG36*\nX0Y0D03*\nG37*\nM02*\n";
    assert!(matches!(
        parse_gerber_rs274x(flash_in_g36),
        Err(EdaError::GerberFormat { .. })
    ));
    let open_contour = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nG36*\nX0Y0D02*\nX1000000Y0D01*\nX1000000Y1000000D01*\nX0Y1000000D01*\nG37*\nM02*\n";
    assert!(matches!(
        parse_gerber_rs274x(open_contour),
        Err(EdaError::GerberFormat { .. })
    ));
}
