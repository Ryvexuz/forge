use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use eda_pcb::board::{
    FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape, PcbBoard, TraceSegment,
    Via,
};
use eda_pcb::config::{
    EdaConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
use eda_pcb::drc::{DesignRules, DrcViolationKind, enforce_drc, run_drc};
use eda_pcb::error::EdaError;
use eda_pcb::fab::{
    FabOutputs, export_fab_files, parse_excellon, parse_gerber_rs274x, verify_fab_round_trip,
};
use eda_pcb::router::{RouterOptions, route_board};
use eda_pcb::schematic::{
    PinDirection, PinRef, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    compile_netlist, run_erc,
};

static FILE_SEQ: AtomicUsize = AtomicUsize::new(0);

struct ScratchFilesGuard {
    paths: Vec<PathBuf>,
}

impl Drop for ScratchFilesGuard {
    fn drop(&mut self) {
        for p in &self.paths {
            let _ = fs::remove_file(p);
        }
    }
}

fn unique_scratch_name(tag: &str, ext: &str) -> String {
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("e2e_{tag}_{}_{seq}.{ext}", std::process::id())
}

fn build_e2e_schematic() -> Schematic {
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

    sch.add_component(SchematicComponent {
        refdes: "R1".to_string(),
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

    sch.add_component(SchematicComponent {
        refdes: "C1".to_string(),
        footprint: "C_0805".to_string(),
        value: "100nF".to_string(),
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
        ],
    })
    .unwrap();

    sch.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![
            PinRef::new("J1", "2"),
            PinRef::new("U1", "2"),
            PinRef::new("C1", "2"),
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
        pins: vec![PinRef::new("U1", "5"), PinRef::new("R1", "2")],
    })
    .unwrap();

    sch.add_net(SchematicNet {
        name: "SIG_D".to_string(),
        pins: vec![PinRef::new("U1", "6"), PinRef::new("C1", "1")],
    })
    .unwrap();

    sch
}

fn build_e2e_board() -> PcbBoard {
    let sch = build_e2e_schematic();
    run_erc(&sch).expect("valid schematic must pass ERC");
    let netlist = compile_netlist(&sch).expect("netlist compilation should succeed");
    assert_eq!(netlist.nets.len(), 6);

    let mut board = PcbBoard::new(50.0, 40.0, netlist).unwrap();

    // J1: 4-pin ThroughHole header
    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 8.0,
            y_mm: 20.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -4.5,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -1.5,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "3".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 1.5,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "4".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 4.5,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .unwrap();

    // U1: 6-pin TopOnly IC
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 18.0,
            y_mm: 20.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -3.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Rect {
                        width_mm: 1.2,
                        height_mm: 1.0,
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
                        height_mm: 1.0,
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
                        height_mm: 1.0,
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
                        height_mm: 1.0,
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
                        height_mm: 1.0,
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
                        height_mm: 1.0,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // R1: rotated 90 deg with Rect pads
    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 36.0,
            y_mm: 28.0,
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

    // C1: rotated 180 deg with Oblong pads
    board
        .add_placement(FootprintPlacement {
            refdes: "C1".to_string(),
            x_mm: 36.0,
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

    // TopCopper-only keepout barrier forcing layer transitions via Vias to BottomCopper
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 26.0,
            min_y_mm: 0.0,
            max_x_mm: 28.0,
            max_y_mm: 40.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();

    board
}

#[test]
fn e2e_schematic_route_drc_and_fab_roundtrip() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = EdaConfig::load_from_crate_dir(crate_dir).expect("broadsword.toml should load");
    cfg.validate().expect("config should validate");

    let mut board = build_e2e_board();

    // Verify pad rotation & dimension swapping on R1 (90 deg) and C1 (180 deg)
    let resolved = board.resolved_pads().expect("resolved pads should succeed");
    let r1_p1 = resolved
        .iter()
        .find(|p| p.pin_ref == PinRef::new("R1", "1"))
        .unwrap();
    assert!((r1_p1.x_mm - 36.0).abs() < 1e-9);
    assert!((r1_p1.y_mm - 26.0).abs() < 1e-9);
    assert_eq!(
        r1_p1.shape,
        PadShape::Rect {
            width_mm: 1.0,
            height_mm: 1.4
        }
    );

    let route_opts = RouterOptions::default();
    let summary = route_board(&mut board, &route_opts).expect("2-layer routing should succeed");
    assert_eq!(summary.routed_nets, 6);
    assert_eq!(summary.total_nets, 6);
    assert!(summary.trace_segment_count > 0);
    assert!(
        summary.via_count >= 2,
        "expected vias across TopCopper keepout barrier, got {}",
        summary.via_count
    );
    assert!(summary.total_wirelength_mm > 0.0);

    let rules = DesignRules::default();
    let drc_report = enforce_drc(&board, &rules).expect("routed board must pass DRC");
    assert!(drc_report.passed);
    assert!(drc_report.violations.is_empty());
    assert_eq!(drc_report.routed_nets, 6);
    assert_eq!(drc_report.total_nets, 6);

    let fab = export_fab_files(&board).expect("Gerber + Excellon export should succeed");
    assert!(fab.top_copper_gbr.contains("%MOMM*%"));
    assert!(fab.bottom_copper_gbr.contains("%MOMM*%"));
    assert!(fab.drill_excellon.contains("METRIC,TZ"));

    let scratch_root = discover_broadsword_scratch_dir(crate_dir, 12)
        .expect("should discover broadsword scratch dir");
    let top_name = unique_scratch_name("top_copper", "gbr");
    let bot_name = unique_scratch_name("bottom_copper", "gbr");
    let drl_name = unique_scratch_name("drill", "drl");

    let p_top = write_scratch_artifact(
        &scratch_root,
        "node314-eda",
        &top_name,
        fab.top_copper_gbr.as_bytes(),
        16 * 1024 * 1024,
    )
    .unwrap();
    let p_bot = write_scratch_artifact(
        &scratch_root,
        "node314-eda",
        &bot_name,
        fab.bottom_copper_gbr.as_bytes(),
        16 * 1024 * 1024,
    )
    .unwrap();
    let p_drl = write_scratch_artifact(
        &scratch_root,
        "node314-eda",
        &drl_name,
        fab.drill_excellon.as_bytes(),
        16 * 1024 * 1024,
    )
    .unwrap();
    let _guard = ScratchFilesGuard {
        paths: vec![p_top, p_bot, p_drl],
    };

    let disk_fab = FabOutputs {
        top_copper_gbr: read_scratch_artifact(
            &scratch_root,
            "node314-eda",
            &top_name,
            16 * 1024 * 1024,
        )
        .unwrap(),
        bottom_copper_gbr: read_scratch_artifact(
            &scratch_root,
            "node314-eda",
            &bot_name,
            16 * 1024 * 1024,
        )
        .unwrap(),
        drill_excellon: read_scratch_artifact(
            &scratch_root,
            "node314-eda",
            &drl_name,
            16 * 1024 * 1024,
        )
        .unwrap(),
    };

    let parsed_top = parse_gerber_rs274x(&disk_fab.top_copper_gbr).unwrap();
    let parsed_bot = parse_gerber_rs274x(&disk_fab.bottom_copper_gbr).unwrap();
    let parsed_drl = parse_excellon(&disk_fab.drill_excellon).unwrap();
    assert!(parsed_top.unit_mm);
    assert!(parsed_bot.unit_mm);
    assert!(parsed_drl.unit_mm);
    assert!(!parsed_top.primitives.is_empty());
    assert!(!parsed_bot.primitives.is_empty());
    assert_eq!(parsed_drl.hits.len(), 4 + board.vias.len());

    let fab_report = verify_fab_round_trip(&board, &disk_fab, 1e-3)
        .expect("fab round-trip verification must succeed");
    assert!(fab_report.max_coord_error_mm <= 1e-3);
    assert!(fab_report.top_draws > 0);
    assert!(fab_report.bottom_draws > 0);
    assert!(fab_report.top_flashes > 0);
    assert!(fab_report.bottom_flashes > 0);
    assert_eq!(fab_report.drill_hits, 4 + board.vias.len());
}

#[test]
fn negative_control_erc_catches_dangling_conflicting_and_unpowered_nets() {
    // 1. Single-pin dangling net
    let mut sch_single = Schematic::new();
    sch_single
        .add_component(SchematicComponent {
            refdes: "R1".to_string(),
            footprint: "R".to_string(),
            value: "1k".to_string(),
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
    sch_single
        .add_net(SchematicNet {
            name: "DANGLING".to_string(),
            pins: vec![PinRef::new("R1", "1")],
        })
        .unwrap();
    assert!(matches!(
        run_erc(&sch_single),
        Err(EdaError::ErcViolation { .. })
    ));

    // 2. Conflicting drivers (two Output pins on same net)
    let mut sch_conflict = Schematic::new();
    sch_conflict
        .add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "IC".to_string(),
            value: "A".to_string(),
            pins: vec![SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Output,
            }],
        })
        .unwrap();
    sch_conflict
        .add_component(SchematicComponent {
            refdes: "U2".to_string(),
            footprint: "IC".to_string(),
            value: "B".to_string(),
            pins: vec![SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Output,
            }],
        })
        .unwrap();
    sch_conflict
        .add_net(SchematicNet {
            name: "SHORTED_DRV".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
        })
        .unwrap();
    assert!(matches!(
        run_erc(&sch_conflict),
        Err(EdaError::ErcViolation { .. })
    ));

    // 3. Unpowered PowerIn net
    let mut sch_unpowered = Schematic::new();
    sch_unpowered
        .add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "IC".to_string(),
            value: "A".to_string(),
            pins: vec![SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::PowerIn,
            }],
        })
        .unwrap();
    sch_unpowered
        .add_component(SchematicComponent {
            refdes: "R1".to_string(),
            footprint: "R".to_string(),
            value: "1k".to_string(),
            pins: vec![SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            }],
        })
        .unwrap();
    sch_unpowered
        .add_net(SchematicNet {
            name: "UNPOWERED_VCC".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("R1", "1")],
        })
        .unwrap();
    assert!(matches!(
        run_erc(&sch_unpowered),
        Err(EdaError::ErcViolation { .. })
    ));
}

#[test]
fn negative_control_drc_catches_short_clearance_width_drill_keepout_and_unrouted() {
    let rules = DesignRules::default();

    // Unrouted board
    let unrouted_board = build_e2e_board();
    let report = run_drc(&unrouted_board, &rules).unwrap();
    assert!(!report.passed);
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::UnroutedNet)
    );
    assert!(matches!(
        enforce_drc(&unrouted_board, &rules),
        Err(EdaError::DrcViolation { .. })
    ));

    // Build a simple 2-net board to inject targeted DRC violations
    let mut sch = Schematic::new();
    for refdes in ["U1", "U2"] {
        sch.add_component(SchematicComponent {
            refdes: refdes.to_string(),
            footprint: "HDR2".to_string(),
            value: "P2".to_string(),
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
        name: "N1".to_string(),
        pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N2".to_string(),
        pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
    })
    .unwrap();
    let netlist = compile_netlist(&sch).unwrap();
    let net1 = *netlist.pin_to_net.get(&PinRef::new("U1", "1")).unwrap();
    let net2 = *netlist.pin_to_net.get(&PinRef::new("U1", "2")).unwrap();
    assert_ne!(net1, net2);

    let make_two_net_board = || {
        let mut b = PcbBoard::new(30.0, 20.0, netlist.clone()).unwrap();
        b.add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 5.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Circle { diameter_mm: 1.2 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Circle { diameter_mm: 1.2 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
        b.add_placement(FootprintPlacement {
            refdes: "U2".to_string(),
            x_mm: 25.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -3.0,
                    shape: PadShape::Circle { diameter_mm: 1.2 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 3.0,
                    shape: PadShape::Circle { diameter_mm: 1.2 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
        b
    };

    // ShortCircuit: trace on N1 crosses directly onto N2's pad
    let mut b_short = make_two_net_board();
    b_short.traces.push(TraceSegment {
        net_id: net1,
        layer: Layer::TopCopper,
        start: [5.0, 7.0],
        end: [5.0, 13.0],
        width_mm: 0.3,
    });
    let r_short = run_drc(&b_short, &rules).unwrap();
    assert!(
        r_short
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::ShortCircuit)
    );

    // CopperClearance + TraceWidth + BoardEdgeClearance + KeepoutViolation
    let mut b_geom = make_two_net_board();
    b_geom
        .add_keepout(KeepoutZone {
            min_x_mm: 14.0,
            min_y_mm: 5.0,
            max_x_mm: 16.0,
            max_y_mm: 15.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();
    // N1 trace goes through keepout and has narrow width (0.10 < 0.25)
    b_geom.traces.push(TraceSegment {
        net_id: net1,
        layer: Layer::TopCopper,
        start: [5.0, 7.0],
        end: [25.0, 7.0],
        width_mm: 0.10,
    });
    // N2 trace runs 0.25 mm away center-to-center (gap = 0.25 - 0.05 - 0.15 = 0.05 < 0.20)
    b_geom.traces.push(TraceSegment {
        net_id: net2,
        layer: Layer::TopCopper,
        start: [5.0, 7.25],
        end: [25.0, 7.25],
        width_mm: 0.30,
    });
    // Extra N2 trace hugging board edge
    b_geom.traces.push(TraceSegment {
        net_id: net2,
        layer: Layer::TopCopper,
        start: [5.0, 0.10],
        end: [25.0, 0.10],
        width_mm: 0.25,
    });
    let r_geom = run_drc(&b_geom, &rules).unwrap();
    assert!(
        r_geom
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::TraceWidth)
    );
    assert!(
        r_geom
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::CopperClearance)
    );
    assert!(
        r_geom
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::KeepoutViolation)
    );
    assert!(
        r_geom
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::BoardEdgeClearance)
    );

    // DrillSize, AnnularRing, and DrillToDrillClearance
    let mut b_drill = make_two_net_board();
    b_drill.vias.push(Via {
        net_id: net1,
        x_mm: 15.0,
        y_mm: 7.0,
        pad_diameter_mm: 0.30,
        drill_mm: 0.20, // < min_drill_mm (0.30) and annular ring 0.05 < 0.15
    });
    b_drill.vias.push(Via {
        net_id: net2,
        x_mm: 15.35,
        y_mm: 7.0,
        pad_diameter_mm: 0.70,
        drill_mm: 0.35, // close to previous drill
    });
    let r_drill = run_drc(&b_drill, &rules).unwrap();
    assert!(
        r_drill
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::DrillSize)
    );
    assert!(
        r_drill
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::AnnularRing)
    );
    assert!(
        r_drill
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::DrillToDrillClearance)
    );

    // RoutingFailed when keepout on BOTH layers completely bisects board
    let mut b_blocked = make_two_net_board();
    b_blocked
        .add_keepout(KeepoutZone {
            min_x_mm: 13.0,
            min_y_mm: 0.0,
            max_x_mm: 17.0,
            max_y_mm: 20.0,
            layer: None,
        })
        .unwrap();
    let route_err = route_board(&mut b_blocked, &RouterOptions::default())
        .expect_err("completely blocked board must fail routing");
    match route_err {
        EdaError::RoutingFailed { unrouted_nets, .. } => {
            assert!(!unrouted_nets.is_empty());
        }
        other => panic!("expected RoutingFailed, got {other:?}"),
    }
}

#[test]
fn negative_control_rejects_malformed_gerber_excellon_and_roundtrip_mismatch() {
    let mut board = build_e2e_board();
    route_board(&mut board, &RouterOptions::default()).unwrap();
    let fab = export_fab_files(&board).unwrap();

    // Truncated Gerber (missing M02*)
    let bad_gbr = fab.top_copper_gbr.replace("M02*", "");
    assert!(matches!(
        parse_gerber_rs274x(&bad_gbr),
        Err(EdaError::GerberFormat { .. })
    ));

    // Malformed Excellon (missing M30)
    let bad_drl = fab.drill_excellon.replace("M30", "");
    assert!(matches!(
        parse_excellon(&bad_drl),
        Err(EdaError::ExcellonFormat { .. })
    ));

    // Round-trip mismatch: perturb first X coordinate in Excellon drill file
    let mut lines: Vec<String> = fab.drill_excellon.lines().map(ToString::to_string).collect();
    let mut modified = false;
    for line in &mut lines {
        if line.starts_with('X')
            && let Some(y_pos) = line.find('Y')
        {
            let x_val: f64 = line[1..y_pos].parse().unwrap();
            *line = format!("X{:.3}{}", x_val + 1.5, &line[y_pos..]);
            modified = true;
            break;
        }
    }
    assert!(modified, "should find drill hit line to perturb");
    let tampered_fab = FabOutputs {
        top_copper_gbr: fab.top_copper_gbr,
        bottom_copper_gbr: fab.bottom_copper_gbr,
        drill_excellon: lines.join("\n") + "\n",
    };
    assert!(matches!(
        verify_fab_round_trip(&board, &tampered_fab, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Strict TOML negative control
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw_toml = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    let crlf_toml = raw_toml.replace('\n', "\r\n");
    assert!(matches!(
        EdaConfig::parse_strict_toml(&crlf_toml),
        Err(EdaError::InvalidSettings { .. })
    ));
}
