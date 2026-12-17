use eda_pcb::{AssemblyVerificationReport, verify_assembly_csvs};
use eda_pcb::{
    DesignRules, DrcViolationKind, EdaError, FabPackageOptions, FootprintPlacement,
    GerberPrimitive, KeepoutZone, Layer, MountingHole, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, RouterOptions, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    TraceSegment, Via, check_solder_mask_bridges, compile_netlist, enforce_drc, export_fab_package,
    parse_excellon, parse_gerber_rs274x, route_board, run_drc, run_erc, verify_fab_package,
};

fn build_mixed_six_component_board() -> (Schematic, PcbBoard) {
    let mut sch = Schematic::new();

    // J1: 4-pin ThroughHole header (power + signals)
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

    // U1: 6-pin Top SMD IC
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

    // R1 & R2: Identical Top SMD resistors (tests BOM grouping qty=2)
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

    // C1: Top SMD capacitor with comma in value (tests CSV quoting)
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

    // C2: Bottom SMD capacitor (exercises GBO, GBS, GBP!)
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

    // 6 nets including multi-pin power/ground trees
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

    run_erc(&sch).expect("mixed schematic should pass ERC");
    let netlist = compile_netlist(&sch).expect("netlist compilation should succeed");
    let mut board = PcbBoard::new(60.0, 44.0, netlist).unwrap();
    board.attach_schematic_metadata(&sch);

    // 4 NPTH corner mounting holes (3.2 mm M3)
    for (mx, my) in [(4.0, 4.0), (56.0, 4.0), (4.0, 40.0), (56.0, 40.0)] {
        board
            .add_mounting_hole(MountingHole {
                x_mm: mx,
                y_mm: my,
                drill_mm: 3.2,
            })
            .unwrap();
    }

    // J1: ThroughHole 4-pin header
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

    // U1: Top SMD IC (Rect pads)
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 24.0,
            y_mm: 22.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -3.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: -3.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "3".to_string(),
                    rel_x_mm: -3.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "4".to_string(),
                    rel_x_mm: 3.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "5".to_string(),
                    rel_x_mm: 3.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "6".to_string(),
                    rel_x_mm: 3.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // R1: Top SMD resistor rotated 90 deg
    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 44.0,
            y_mm: 31.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // R2: Top SMD resistor rotated 0 deg
    board
        .add_placement(FootprintPlacement {
            refdes: "R2".to_string(),
            x_mm: 44.0,
            y_mm: 22.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Rect {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // C1: Top SMD capacitor (Oblong pads, rotated 180 deg)
    board
        .add_placement(FootprintPlacement {
            refdes: "C1".to_string(),
            x_mm: 44.0,
            y_mm: 12.0,
            rotation_deg: 180.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // C2: Bottom SMD capacitor (BottomOnly Oblong pads, rotated 90 deg)
    board
        .add_placement(FootprintPlacement {
            refdes: "C2".to_string(),
            x_mm: 24.0,
            y_mm: 10.0,
            rotation_deg: 90.0,
            side: Layer::BottomCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.4,
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
            ],
        })
        .unwrap();

    // Top-copper keepout bar forcing vias to BottomCopper
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 33.0,
            min_y_mm: 2.0,
            max_x_mm: 35.0,
            max_y_mm: 42.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();

    (sch, board)
}

#[test]
fn fab_package_gerber_x2_full_round_trip_and_headers() {
    let (sch, mut board) = build_mixed_six_component_board();
    let summary = route_board(&mut board, &RouterOptions::default()).expect("routing should pass");
    assert_eq!(summary.routed_nets, 6);
    assert!(summary.via_count >= 2);

    let rules = DesignRules::fab_ready();
    let drc = enforce_drc(&board, &rules).expect("fab_ready DRC should pass with 0 violations");
    assert!(drc.passed);
    assert_eq!(drc.violations.len(), 0);

    let opts = FabPackageOptions::default();
    let pkg = export_fab_package(&board, Some(&sch), &rules, &opts)
        .expect("fab package export should succeed");

    assert_eq!(pkg.named_files().len(), 13);

    // Round-trip parse every Gerber X2 file and check exact %TF.FileFunction*% headers
    let expected_gerbers = [
        (&pkg.top_copper_gtl, "Copper,L1,Top"),
        (&pkg.bottom_copper_gbl, "Copper,L2,Bot"),
        (&pkg.top_solder_mask_gts, "Soldermask,Top"),
        (&pkg.bottom_solder_mask_gbs, "Soldermask,Bot"),
        (&pkg.top_silkscreen_gto, "Legend,Top"),
        (&pkg.bottom_silkscreen_gbo, "Legend,Bot"),
        (&pkg.top_solder_paste_gtp, "Paste,Top"),
        (&pkg.bottom_solder_paste_gbp, "Paste,Bot"),
        (&pkg.board_outline_gko, "Profile,NP"),
    ];
    for (gerber_str, expected_fn) in expected_gerbers {
        let parsed = parse_gerber_rs274x(gerber_str).expect("Gerber X2 should parse cleanly");
        assert!(parsed.unit_mm);
        assert_eq!(parsed.file_function(), Some(expected_fn));
        assert_eq!(
            parsed
                .file_attributes
                .get("GenerationSoftware")
                .map(String::as_str),
            Some("Broadsword,eda-pcb,0.1.0")
        );
        assert_eq!(
            parsed.file_attributes.get("Part").map(String::as_str),
            Some("Single")
        );
    }

    // Round-trip parse PTH and NPTH Excellon drill files with zero cross-contamination
    let pth = parse_excellon(&pkg.pth_drill_excellon).expect("PTH Excellon should parse");
    let npth = parse_excellon(&pkg.npth_drill_excellon).expect("NPTH Excellon should parse");
    assert!(pth.unit_mm);
    assert!(npth.unit_mm);
    assert_eq!(pth.hits.len(), 4 + board.vias.len());
    assert_eq!(npth.hits.len(), 4);
    assert!(
        pth.hits.iter().all(|h| (h.diameter_mm - 3.2).abs() > 0.1),
        "PTH drill file must not contain 3.2 mm NPTH mounting holes"
    );
    assert!(
        npth.hits.iter().all(|h| (h.diameter_mm - 3.2).abs() < 1e-6),
        "NPTH drill file must contain only 3.2 mm mounting holes"
    );

    // Full independent round-trip verifier
    let report =
        verify_fab_package(&board, &pkg, &opts, 1e-3).expect("verify_fab_package should pass");
    assert_eq!(report.silk_over_pad_violations, 0);
    assert_eq!(report.mask_bridge_violations, 0);
    assert!(report.max_coord_error_mm <= 1e-3);
    assert!(
        report.top_silk_primitives > 20,
        "expected non-empty GTO outline + refdes"
    );
    assert!(
        report.bottom_silk_primitives > 4,
        "expected non-empty GBO outline + refdes"
    );
    assert_eq!(report.top_paste_flashes, 12); // U1(6) + R1(2) + R2(2) + C1(2)
    assert_eq!(report.bottom_paste_flashes, 2); // C2(2)
    assert_eq!(report.outline_draws, 4);
    assert_eq!(report.pth_drill_hits, 4 + board.vias.len());
    assert_eq!(report.npth_drill_hits, 4);
    assert_eq!(report.bom_rows, 5); // J1, U1, R1+R2 grouped, C1, C2
    assert_eq!(report.centroid_rows, 6);
}

#[test]
fn solder_mask_expansion_and_bridge_check() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();

    // Verify mask openings = pad + 2 * exp across Circle, Rect, Oblong pads & untented vias
    let exp = 0.075;
    let opts = FabPackageOptions {
        solder_mask_expansion_mm: exp,
        tent_vias: false,
        ..FabPackageOptions::default()
    };
    let pkg = export_fab_package(&board, Some(&sch), &DesignRules::fab_ready(), &opts).unwrap();
    let gts = parse_gerber_rs274x(&pkg.top_solder_mask_gts).unwrap();
    let gbs = parse_gerber_rs274x(&pkg.bottom_solder_mask_gbs).unwrap();

    // Top mask has J1(4 TH) + U1(6) + R1(2) + R2(2) + C1(2) + all untented vias
    assert_eq!(gts.primitives.len(), 16 + board.vias.len());
    // Bottom mask has J1(4 TH) + C2(2) + all untented vias
    assert_eq!(gbs.primitives.len(), 6 + board.vias.len());

    // Check exact dimensions on specific pads:
    // J1.1 Circle 1.5 -> 1.5 + 2*0.075 = 1.65
    let j1_mask = gts
        .primitives
        .iter()
        .find_map(|p| match *p {
            GerberPrimitive::Flash { center, shape }
                if (center[0] - 10.0).abs() < 1e-4 && (center[1] - 17.5).abs() < 1e-4 =>
            {
                Some(shape)
            }
            _ => None,
        })
        .expect("J1.1 mask flash");
    match j1_mask {
        PadShape::Circle { diameter_mm } => assert!((diameter_mm - (1.5 + 2.0 * exp)).abs() < 1e-5),
        other => panic!("expected Circle mask opening, got {other:?}"),
    }

    // U1.1 Rect 1.2x0.9 -> 1.35x1.05
    let u1_mask = gts
        .primitives
        .iter()
        .find_map(|p| match *p {
            GerberPrimitive::Flash { center, shape }
                if (center[0] - 21.0).abs() < 1e-4 && (center[1] - 19.0).abs() < 1e-4 =>
            {
                Some(shape)
            }
            _ => None,
        })
        .expect("U1.1 mask flash");
    match u1_mask {
        PadShape::Rect {
            width_mm,
            height_mm,
        } => {
            assert!((width_mm - (1.2 + 2.0 * exp)).abs() < 1e-5);
            assert!((height_mm - (0.9 + 2.0 * exp)).abs() < 1e-5);
        }
        other => panic!("expected Rect mask opening, got {other:?}"),
    }

    // C2.1 Bottom Oblong (rotated 90 deg -> 1.0x1.4) -> 1.15x1.55
    let c2_mask = gbs
        .primitives
        .iter()
        .find_map(|p| match *p {
            GerberPrimitive::Flash { center, shape }
                if (center[0] - 24.0).abs() < 1e-4 && (center[1] - 8.0).abs() < 1e-4 =>
            {
                Some(shape)
            }
            _ => None,
        })
        .expect("C2.1 mask flash");
    match c2_mask {
        PadShape::Oblong {
            width_mm,
            height_mm,
        } => {
            assert!((width_mm - (1.0 + 2.0 * exp)).abs() < 1e-5);
            assert!((height_mm - (1.4 + 2.0 * exp)).abs() < 1e-5);
        }
        other => panic!("expected Oblong mask opening, got {other:?}"),
    }

    verify_fab_package(&board, &pkg, &opts, 1e-3).unwrap();

    // Tight-pitch board for solder mask bridge check (0.24 mm copper gap between pads)
    let mut tight_sch = Schematic::new();
    for refdes in ["U1", "U2"] {
        tight_sch
            .add_component(SchematicComponent {
                refdes: refdes.to_string(),
                footprint: "FINE2".to_string(),
                value: "IC".to_string(),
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
    tight_sch
        .add_net(SchematicNet {
            name: "N1".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
        })
        .unwrap();
    tight_sch
        .add_net(SchematicNet {
            name: "N2".to_string(),
            pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
        })
        .unwrap();
    let nl = compile_netlist(&tight_sch).unwrap();
    let n1 = nl.nets[0].id;
    let n2 = nl.nets[1].id;
    let mut tight_board = PcbBoard::new(24.0, 14.0, nl).unwrap();
    // Two 0.60 mm tall pads separated by 0.84 mm center-to-center => 0.24 mm copper gap
    for (refdes, x) in [("U1", 6.0), ("U2", 18.0)] {
        tight_board
            .add_placement(FootprintPlacement {
                refdes: refdes.to_string(),
                x_mm: x,
                y_mm: 7.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                pads: vec![
                    PadDef {
                        pin: "1".to_string(),
                        rel_x_mm: 0.0,
                        rel_y_mm: -0.42,
                        shape: PadShape::Rect {
                            width_mm: 0.8,
                            height_mm: 0.6,
                        },
                        drill_mm: None,
                        layers: PadLayers::TopOnly,
                    },
                    PadDef {
                        pin: "2".to_string(),
                        rel_x_mm: 0.0,
                        rel_y_mm: 0.42,
                        shape: PadShape::Rect {
                            width_mm: 0.8,
                            height_mm: 0.6,
                        },
                        drill_mm: None,
                        layers: PadLayers::TopOnly,
                    },
                ],
            })
            .unwrap();
    }
    tight_board.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [6.0, 6.58],
        end: [18.0, 6.58],
        width_mm: 0.25,
    });
    tight_board.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::TopCopper,
        start: [6.0, 7.42],
        end: [18.0, 7.42],
        width_mm: 0.25,
    });

    // With exp=0.05 => bridge = 0.24 - 0.10 = 0.14 mm >= 0.10 mm (PASS)
    let pass_opts = FabPackageOptions {
        solder_mask_expansion_mm: 0.05,
        min_solder_mask_bridge_mm: 0.10,
        ..FabPackageOptions::default()
    };
    assert!(
        check_solder_mask_bridges(&tight_board, &pass_opts)
            .unwrap()
            .is_empty()
    );
    let ok_pkg = export_fab_package(
        &tight_board,
        Some(&tight_sch),
        &DesignRules::fab_ready(),
        &pass_opts,
    )
    .expect("0.14 mm mask bridge should pass");
    verify_fab_package(&tight_board, &ok_pkg, &pass_opts, 1e-3).unwrap();

    // With exp=0.08 => bridge = 0.24 - 0.16 = 0.08 mm < 0.10 mm (FAIL)
    let fail_opts = FabPackageOptions {
        solder_mask_expansion_mm: 0.08,
        min_solder_mask_bridge_mm: 0.10,
        enforce_mask_bridge: true,
        ..FabPackageOptions::default()
    };
    let violations = check_solder_mask_bridges(&tight_board, &fail_opts).unwrap();
    assert_eq!(violations.len(), 2); // U1 pair and U2 pair
    assert!((violations[0].bridge_mm - 0.08).abs() < 1e-5);
    assert!(matches!(
        export_fab_package(
            &tight_board,
            Some(&tight_sch),
            &DesignRules::fab_ready(),
            &fail_opts
        ),
        Err(EdaError::DrcViolation { .. })
    ));

    // With enforce_mask_bridge=false export succeeds while check still reports narrow bridges
    let warn_opts = FabPackageOptions {
        enforce_mask_bridge: false,
        ..fail_opts
    };
    let gang_pkg = export_fab_package(
        &tight_board,
        Some(&tight_sch),
        &DesignRules::fab_ready(),
        &warn_opts,
    )
    .expect("export with enforce_mask_bridge=false should succeed");
    let gang_report = verify_fab_package(&tight_board, &gang_pkg, &warn_opts, 1e-3).unwrap();
    assert_eq!(gang_report.mask_bridge_violations, 2);
}

#[test]
fn silkscreen_zero_over_pad_and_tamper_rejected() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let opts = FabPackageOptions::default();
    let mut pkg = export_fab_package(&board, Some(&sch), &DesignRules::fab_ready(), &opts).unwrap();

    // Baseline has 0 silk-over-pad / mask overlap
    let report = verify_fab_package(&board, &pkg, &opts, 1e-3).unwrap();
    assert_eq!(report.silk_over_pad_violations, 0);
    assert!(report.top_silk_primitives > 0);
    assert!(report.bottom_silk_primitives > 0);

    // Negative test: inject a silkscreen stroke right across pad J1.1 at (10.0, 17.5)
    pkg.top_silkscreen_gto = pkg.top_silkscreen_gto.replace(
        "M02*\n",
        "X9000000Y17500000D02*\nX11000000Y17500000D01*\nM02*\n",
    );
    assert!(matches!(
        verify_fab_package(&board, &pkg, &opts, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn solder_paste_smd_only_and_margin_reduction() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let opts = FabPackageOptions {
        solder_paste_margin_mm: -0.05,
        ..FabPackageOptions::default()
    };
    let pkg = export_fab_package(&board, Some(&sch), &DesignRules::fab_ready(), &opts).unwrap();
    let gtp = parse_gerber_rs274x(&pkg.top_solder_paste_gtp).unwrap();
    let gbp = parse_gerber_rs274x(&pkg.bottom_solder_paste_gbp).unwrap();

    // Top SMD pads only: U1(6) + R1(2) + R2(2) + C1(2) = 12 (J1 4 TH pads & vias excluded)
    assert_eq!(gtp.primitives.len(), 12);
    // Bottom SMD pads only: C2(2) = 2 (J1 4 TH pads & vias excluded)
    assert_eq!(gbp.primitives.len(), 2);

    // Ensure no flash at J1's TH pad coordinates (x = 10.0) on either paste layer
    for parsed in [&gtp, &gbp] {
        for prim in &parsed.primitives {
            if let GerberPrimitive::Flash { center, .. } = *prim {
                assert!(
                    (center[0] - 10.0).abs() > 1.0,
                    "through-hole J1 pad must not appear in solder paste layer"
                );
            }
        }
    }

    // Verify -0.05 mm per-side paste reduction on U1.1 (1.2x0.9 -> 1.1x0.8)
    let u1_paste = gtp
        .primitives
        .iter()
        .find_map(|p| match *p {
            GerberPrimitive::Flash { center, shape }
                if (center[0] - 21.0).abs() < 1e-4 && (center[1] - 19.0).abs() < 1e-4 =>
            {
                Some(shape)
            }
            _ => None,
        })
        .expect("U1.1 paste flash");
    match u1_paste {
        PadShape::Rect {
            width_mm,
            height_mm,
        } => {
            assert!((width_mm - 1.1).abs() < 1e-5);
            assert!((height_mm - 0.8).abs() < 1e-5);
        }
        other => panic!("expected Rect paste opening, got {other:?}"),
    }

    verify_fab_package(&board, &pkg, &opts, 1e-3).unwrap();
}

#[test]
fn bom_and_centroid_csv_content_grouping_and_metadata_fallback() {
    let (_sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let opts = FabPackageOptions::default();

    // Export with schematic=None using PcbBoard::attach_schematic_metadata
    let pkg = export_fab_package(&board, None, &DesignRules::fab_ready(), &opts).unwrap();

    assert!(
        pkg.bom_csv
            .starts_with("Designators,Quantity,Footprint,Value,Layer\n")
    );
    assert!(
        pkg.bom_csv.contains("R1 R2,2,R_0805,10k,Top\n"),
        "expected grouped R1 R2 BOM row, got:\n{}",
        pkg.bom_csv
    );
    assert!(
        pkg.bom_csv.contains("C1,1,C_0805,\"100nF, 25V\",Top\n"),
        "expected RFC-4180 quoted value in BOM, got:\n{}",
        pkg.bom_csv
    );
    assert!(
        pkg.bom_csv.contains("C2,1,C_0805,1uF,Bottom\n"),
        "expected Bottom layer C2 in BOM, got:\n{}",
        pkg.bom_csv
    );

    assert!(
        pkg.centroid_csv
            .starts_with("Designator,Footprint,Value,Mid X (mm),Mid Y (mm),Rotation (deg),Layer\n")
    );
    assert!(
        pkg.centroid_csv
            .contains("C2,C_0805,1uF,24.0000,10.0000,90.0,Bottom\n"),
        "expected C2 centroid row, got:\n{}",
        pkg.centroid_csv
    );
    assert!(
        pkg.centroid_csv
            .contains("U1,SOIC-6,DRV_IC,24.0000,22.0000,0.0,Top\n"),
        "expected U1 centroid row, got:\n{}",
        pkg.centroid_csv
    );

    // Negative: tampered BOM missing a component fails verify_fab_package
    let mut bad_bom = pkg.clone();
    bad_bom.bom_csv = bad_bom.bom_csv.replace("C2,1,C_0805,1uF,Bottom\n", "");
    assert!(matches!(
        verify_fab_package(&board, &bad_bom, &opts, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Negative: tampered Gerber X2 header fails verify_fab_package
    let mut bad_x2 = pkg.clone();
    bad_x2.top_solder_mask_gts = bad_x2
        .top_solder_mask_gts
        .replace("Soldermask,Top", "Soldermask,Bot");
    assert!(matches!(
        verify_fab_package(&board, &bad_x2, &opts, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Negative: NPTH drill cross-contamination fails verify_fab_package
    let mut bad_drill = pkg;
    bad_drill.npth_drill_excellon = bad_drill
        .npth_drill_excellon
        .replace("M30\n", "X10.000Y17.500\nM30\n");
    assert!(matches!(
        verify_fab_package(&board, &bad_drill, &opts, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

fn export_assembly_from_disk(board: &PcbBoard, schematic: Option<&Schematic>) -> (String, String) {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let package = export_fab_package(
        board,
        schematic,
        &DesignRules::fab_ready(),
        &FabPackageOptions::default(),
    )
    .unwrap();

    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "assembly-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    struct AssemblyDir<'a>(&'a std::path::Path);
    impl Drop for AssemblyDir<'_> {
        fn drop(&mut self) {
            let result = fs::remove_dir_all(self.0);
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
    let _cleanup = AssemblyDir(&dir);
    for (name, contents) in package.named_files() {
        fs::write(dir.join(name), contents).unwrap();
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 13);
    let bom = fs::read_to_string(dir.join("bom.csv")).unwrap();
    let centroid = fs::read_to_string(dir.join("centroid.csv")).unwrap();
    (bom, centroid)
}

fn assert_assembly_mismatch(
    result: Result<AssemblyVerificationReport, EdaError>,
    designator: &str,
    field: &str,
) {
    let EdaError::RoundTripMismatch { detail } = result.unwrap_err() else {
        panic!("expected a CSV round-trip mismatch for {designator} {field}");
    };
    assert!(
        detail.contains(designator) && detail.contains(field),
        "{detail}"
    );
}

#[test]
fn assembly_verifies_grouped_and_quoted_rows_in_any_order() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    assert!(bom.lines().any(|line| line == "R1 R2,2,R_0805,10k,Top"));
    assert!(
        bom.lines()
            .any(|line| line == "C1,1,C_0805,\"100nF, 25V\",Top")
    );
    assert!(centroid.contains("C1,C_0805,\"100nF, 25V\","));
    assert!(
        centroid
            .lines()
            .any(|line| line == "C2,C_0805,1uF,24.0000,10.0000,90.0,Bottom")
    );
    let report = verify_assembly_csvs(&board, Some(&sch), &bom, &centroid).unwrap();
    assert_eq!(report.bom_rows, 5);
    assert_eq!(report.centroid_rows, 6);

    fn reverse_rows(csv: &str) -> String {
        let mut rows: Vec<_> = csv.lines().collect();
        rows[1..].reverse();
        rows.join("\r\n")
    }
    let reordered = reverse_rows(&bom).replace("R1 R2", "\"R2 R1\"");
    let reversed = reverse_rows(&centroid);
    assert_eq!(
        verify_assembly_csvs(&board, Some(&sch), &reordered, &reversed).unwrap(),
        report
    );
    // Quoted final fields may end at CRLF or directly at EOF.
    let quoted = reversed
        .replace(",Top", ",\"Top\"")
        .replace(",Bottom", ",\"Bottom\"");
    assert_eq!(
        verify_assembly_csvs(&board, Some(&sch), &bom, &quoted).unwrap(),
        report
    );
}

#[test]
fn assembly_rejects_malformed_bom_quotes() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    verify_assembly_csvs(&board, Some(&sch), &bom, &centroid).unwrap();

    // Stripping the misplaced quotes would leave the expected part data.
    for (from, to, reason) in [
        ("10k", "1\"0\"k", "unquoted field"),
        ("10k", "10\"\"k", "unquoted field"),
        ("10k", "\"10k\" ", "after closing quote"),
        ("R1 R2", "\"R1\" R2", "after closing quote"),
        ("\"100nF, 25V\"", "\"100nF, \"25V", "after closing quote"),
        ("10k", "\"10k", "unterminated"),
    ] {
        let edited = bom.replace(from, to);
        assert_assembly_mismatch(
            verify_assembly_csvs(&board, Some(&sch), &edited, &centroid),
            "bom.csv",
            reason,
        );
    }
}

#[test]
fn assembly_rejects_malformed_centroid_quotes() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    verify_assembly_csvs(&board, Some(&sch), &bom, &centroid).unwrap();
    for (from, to, reason) in [
        ("24.0000", "\"24\".0000", "after closing quote"),
        ("10.0000", "1\"0\".0000", "unquoted field"),
        ("90.0", "\"90.\"0", "after closing quote"),
        ("Bottom", "Bot\"\"tom", "unquoted field"),
        ("Bottom", "\"Bottom", "unterminated"),
    ] {
        let edited = centroid.replace(from, to);
        assert_assembly_mismatch(
            verify_assembly_csvs(&board, Some(&sch), &bom, &edited),
            "centroid.csv",
            reason,
        );
    }
}

#[test]
fn assembly_requires_headers_and_exact_column_counts() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    let check = |bom: &str, centroid: &str| verify_assembly_csvs(&board, Some(&sch), bom, centroid);
    check(&bom, &centroid).unwrap();
    for header in ["", "Wrong"] {
        let edited = bom.replacen(bom.lines().next().unwrap(), header, 1);
        assert_assembly_mismatch(check(&edited, &centroid), "bom.csv", "header");
        let edited = centroid.replacen(centroid.lines().next().unwrap(), header, 1);
        assert_assembly_mismatch(check(&bom, &edited), "centroid.csv", "header");
    }
    assert_assembly_mismatch(check("", &centroid), "bom.csv", "header");
    assert_assembly_mismatch(check(&bom, ""), "centroid.csv", "header");
    for (suffix, columns) in [("", "4 columns"), (",Bottom,", "6 columns")] {
        let edited = bom.replace(",Bottom\n", &format!("{suffix}\n"));
        assert_assembly_mismatch(check(&edited, &centroid), "bom.csv", columns);
    }
    for (suffix, columns) in [("", "6 columns"), (",Bottom,", "8 columns")] {
        let edited = centroid.replace(",Bottom\n", &format!("{suffix}\n"));
        assert_assembly_mismatch(check(&bom, &edited), "centroid.csv", columns);
    }
}

#[test]
fn assembly_rejects_wrong_placement_and_parts_even_when_both_files_agree() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    let check = |bom: &str, centroid: &str| verify_assembly_csvs(&board, Some(&sch), bom, centroid);
    check(&bom, &centroid).unwrap();

    let c2 = "C2,C_0805,1uF,24.0000,10.0000,90.0,Bottom";
    for (from, to, field) in [
        ("24.0000", "25.0000", "Mid X"),
        ("10.0000", "NaN", "Mid Y"),
        ("90.0", "180.0", "rotation"),
        ("90.0", "90.1", "rotation"),
        ("Bottom", "Top", "side"),
        ("C_0805", "C_0603", "footprint"),
    ] {
        let edited = centroid.replace(c2, &c2.replace(from, to));
        assert_assembly_mismatch(check(&bom, &edited), "C2", field);
    }
    for (from, to, field) in [
        ("C2,1,C_0805", "C2,1,C_0603", "footprint"),
        ("1uF,Bottom", "1uF,Top", "side"),
    ] {
        assert_assembly_mismatch(check(&bom.replace(from, to), &centroid), "C2", field);
    }
    let wrong_bom = bom.replace("10k", "47k");
    let wrong_centroid = centroid.replace("10k", "47k");
    assert!(wrong_bom.contains("R1 R2,2,R_0805,47k,Top"));
    for name in ["R1", "R2"] {
        assert!(wrong_centroid.contains(&format!("{name},R_0805,47k,")));
    }
    assert_assembly_mismatch(check(&wrong_bom, &centroid), "R1 R2", "value");
    assert_assembly_mismatch(
        check(&bom, &centroid.replace("R2,R_0805,10k", "R2,R_0805,47k")),
        "R2",
        "value",
    );
    assert_assembly_mismatch(check(&wrong_bom, &wrong_centroid), "R1 R2", "value");
    assert_assembly_mismatch(
        verify_assembly_csvs(&board, None, &wrong_bom, &wrong_centroid),
        "R1 R2",
        "value",
    );
}

#[test]
fn assembly_requires_each_designator_once_and_correct_group_quantities() {
    let (sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    let check = |bom: &str, centroid: &str| verify_assembly_csvs(&board, Some(&sch), bom, centroid);
    for (replacement, name, field) in [
        ("R1 R2,1", "R1 R2", "quantity"),
        ("R1 R2,+2", "R1 R2", "quantity"),
        ("R1 R1,2", "R1", "duplicate"),
        ("R1,1", "R2", "missing"),
        ("R1 R2 R3,3", "R3", "unexpected"),
    ] {
        let edited = bom.replace("R1 R2,2", replacement);
        assert_assembly_mismatch(check(&edited, &centroid), name, field);
    }
    let c2 = centroid.lines().find(|row| row.starts_with("C2,")).unwrap();
    assert_assembly_mismatch(check(&bom, &format!("{centroid}{c2}\n")), "C2", "duplicate");
    assert_assembly_mismatch(check(&bom, &centroid.replace(c2, "")), "C2", "missing");
    let extra = c2.replacen("C2", "C3", 1);
    assert_assembly_mismatch(
        check(&bom, &format!("{centroid}{extra}\n")),
        "C3",
        "unexpected",
    );
}

#[test]
fn assembly_uses_rotated_pad_extents_and_rounds_the_midpoint_to_four_decimals() {
    let (sch, mut board) = build_mixed_six_component_board();
    let c2 = board
        .placements
        .iter_mut()
        .find(|p| p.refdes == "C2")
        .unwrap();
    // At 90 degrees pad 2's width extends along Y. Bounds are 8 - 0.7
    // and 12 + 0.94692, so the midpoint is 10.12346 despite the origin
    // and the mean of the pad centers both remaining at Y = 10.
    c2.pads[1].shape = PadShape::Oblong {
        width_mm: 1.89384,
        height_mm: 1.0,
    };
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    assert!(centroid.contains("C2,C_0805,1uF,24.0000,10.1235,90.0,Bottom"));
    verify_assembly_csvs(&board, Some(&sch), &bom, &centroid).unwrap();
    for wrong_y in ["10.0000", "10.1234"] {
        let edited = centroid.replace("10.1235", wrong_y);
        assert_assembly_mismatch(
            verify_assembly_csvs(&board, Some(&sch), &bom, &edited),
            "C2",
            "Mid Y",
        );
    }
}

#[test]
fn assembly_resolves_schematic_then_board_then_pad_count() {
    let (mut sch, mut board) = build_mixed_six_component_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    board.set_component_metadata("C1", "C_0603", "marked \"A\",\n25V");
    board.component_metadata.remove("C2");
    let (bom, centroid) = export_assembly_from_disk(&board, None);
    assert!(bom.contains("C1,1,C_0603,\"marked \"\"A\"\",\n25V\",Top"));
    assert!(bom.contains("C2,1,FP_2P,,Bottom"));
    verify_assembly_csvs(&board, None, &bom, &centroid).unwrap();
    assert_assembly_mismatch(
        verify_assembly_csvs(&board, Some(&sch), &bom, &centroid),
        "C1",
        "footprint",
    );

    // A partial schematic overrides the stale C1 metadata, leaving the other
    // parts to exercise both fallbacks in the same export.
    sch.components.retain(|part| part.refdes == "C1");
    let (bom, centroid) = export_assembly_from_disk(&board, Some(&sch));
    assert!(bom.contains("C1,1,C_0805,\"100nF, 25V\",Top"));
    assert!(bom.contains("R1 R2,2,R_0805,10k,Top"));
    assert!(bom.contains("C2,1,FP_2P,,Bottom"));
    verify_assembly_csvs(&board, Some(&sch), &bom, &centroid).unwrap();
}

#[test]
fn orphan_trace_drc_catches_floating_and_dangling_stubs_and_passes_valid_boards() {
    let (sch, mut base) = build_mixed_six_component_board();
    route_board(&mut base, &RouterOptions::default()).unwrap();
    let rules = DesignRules::fab_ready();

    // Valid routed multi-pin 2-layer board passes with 0 violations
    let clean = enforce_drc(&base, &rules).expect("valid routed board must have 0 orphan traces");
    assert!(clean.passed);
    assert!(clean.violations.is_empty());

    let net0 = base.netlist.nets[0].id;

    // 1. Floating completely disconnected trace segment
    let mut floating = base.clone();
    floating.traces.push(TraceSegment {
        net_id: net0,
        layer: Layer::BottomCopper,
        start: [50.0, 20.0],
        end: [54.0, 20.0],
        width_mm: 0.25,
    });
    let r_float = run_drc(&floating, &rules).unwrap();
    assert!(!r_float.passed);
    assert!(
        r_float
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::OrphanTrace)
    );
    assert!(matches!(
        export_fab_package(
            &floating,
            Some(&sch),
            &DesignRules::default(),
            &FabPackageOptions::default()
        ),
        Err(EdaError::DrcViolation { .. })
    ));

    // 2. Single-segment dangling dead-end stub attached to an existing routed trace
    let mut stub = base.clone();
    let anchor = stub.traces[0].start;
    stub.traces.push(TraceSegment {
        net_id: stub.traces[0].net_id,
        layer: stub.traces[0].layer,
        start: anchor,
        end: [anchor[0], anchor[1] + 2.0],
        width_mm: 0.25,
    });
    let r_stub = run_drc(&stub, &rules).unwrap();
    assert!(
        r_stub
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::OrphanTrace)
    );

    // 3. Multi-segment L-shaped dangling stub -> both segments caught by leaf peeling
    let mut l_stub = base.clone();
    let anchor = l_stub.traces[0].start;
    let elbow = [anchor[0], anchor[1] + 1.5];
    let tip = [anchor[0] + 1.5, anchor[1] + 1.5];
    let n_id = l_stub.traces[0].net_id;
    let layer = l_stub.traces[0].layer;
    l_stub.traces.push(TraceSegment {
        net_id: n_id,
        layer,
        start: anchor,
        end: elbow,
        width_mm: 0.25,
    });
    l_stub.traces.push(TraceSegment {
        net_id: n_id,
        layer,
        start: elbow,
        end: tip,
        width_mm: 0.25,
    });
    let r_l = run_drc(&l_stub, &rules).unwrap();
    let orphan_count = r_l
        .violations
        .iter()
        .filter(|v| v.kind == DrcViolationKind::OrphanTrace)
        .count();
    assert!(
        orphan_count >= 2,
        "expected both L-stub segments flagged as OrphanTrace, got {orphan_count}"
    );

    // 4. Dead-end trace terminating in an unused via with nothing on the opposite layer
    let mut via_stub = base.clone();
    via_stub.traces.push(TraceSegment {
        net_id: net0,
        layer: Layer::TopCopper,
        start: [10.0, 17.5], // J1.1 pad center
        end: [10.0, 14.0],
        width_mm: 0.25,
    });
    via_stub.vias.push(Via {
        net_id: net0,
        x_mm: 10.0,
        y_mm: 14.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    let r_via_stub = run_drc(&via_stub, &rules).unwrap();
    assert!(
        r_via_stub
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::OrphanTrace)
    );

    // 5. Mounting hole DRC check: NPTH hole encroaching on board edge and copper
    let mut bad_hole = base;
    bad_hole
        .add_mounting_hole(MountingHole {
            x_mm: 1.0,
            y_mm: 22.0,
            drill_mm: 3.0,
        })
        .unwrap();
    let r_hole = run_drc(&bad_hole, &rules).unwrap();
    assert!(
        r_hole
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::BoardEdgeClearance)
    );
}
