use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use eda_pcb::{
    compile_netlist, enforce_drc, export_fab_files, parse_excellon, parse_gerber_rs274x,
    route_board, run_drc, run_erc, verify_fab_round_trip, DesignRules, DrcViolationKind,
    EdaConfig, EdaError, FootprintPlacement, KeepoutZone, Layer, NetId, PadDef, PadLayers,
    PadShape, PcbBoard, PinDirection, PinRef, RouterOptions, Schematic, SchematicComponent,
    SchematicNet, SchematicPin, TraceSegment, Via,
};

fn passive_comp(refdes: &str, pin_names: &[&str]) -> SchematicComponent {
    SchematicComponent {
        refdes: refdes.to_string(),
        footprint: "GENERIC".to_string(),
        value: "VAL".to_string(),
        pins: pin_names
            .iter()
            .map(|p| SchematicPin {
                name: (*p).to_string(),
                direction: PinDirection::Passive,
            })
            .collect(),
    }
}

fn two_net_baseline_board() -> (PcbBoard, NetId, NetId) {
    let mut sch = Schematic::new();
    sch.add_component(passive_comp("U1", &["1", "2"])).unwrap();
    sch.add_component(passive_comp("U2", &["1", "2"])).unwrap();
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
    let n1 = netlist.nets[0].id;
    let n2 = netlist.nets[1].id;

    let mut board = PcbBoard::new(30.0, 20.0, netlist).unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 5.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -4.0,
                    shape: PadShape::Circle { diameter_mm: 1.0 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 4.0,
                    shape: PadShape::Circle { diameter_mm: 1.0 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "U2".to_string(),
            x_mm: 25.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -4.0,
                    shape: PadShape::Circle { diameter_mm: 1.0 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 4.0,
                    shape: PadShape::Circle { diameter_mm: 1.0 },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();
    board.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [5.0, 6.0],
        end: [25.0, 6.0],
        width_mm: 0.25,
    });
    board.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::TopCopper,
        start: [5.0, 14.0],
        end: [25.0, 14.0],
        width_mm: 0.25,
    });

    (board, n1, n2)
}

// Independent segment-to-segment intersection check used as reference oracle.
fn ref_segments_cross(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let on_box = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        r[0] >= p[0].min(q[0]) - 1e-12
            && r[0] <= p[0].max(q[0]) + 1e-12
            && r[1] >= p[1].min(q[1]) - 1e-12
            && r[1] <= p[1].max(q[1]) + 1e-12
    };
    let o1 = orient(a1, a2, b1);
    let o2 = orient(a1, a2, b2);
    let o3 = orient(b1, b2, a1);
    let o4 = orient(b1, b2, a2);
    if ((o1 > 1e-12 && o2 < -1e-12) || (o1 < -1e-12 && o2 > 1e-12))
        && ((o3 > 1e-12 && o4 < -1e-12) || (o3 < -1e-12 && o4 > 1e-12))
    {
        return true;
    }
    (o1.abs() <= 1e-12 && on_box(a1, a2, b1))
        || (o2.abs() <= 1e-12 && on_box(a1, a2, b2))
        || (o3.abs() <= 1e-12 && on_box(b1, b2, a1))
        || (o4.abs() <= 1e-12 && on_box(b1, b2, a2))
}

#[test]
fn dense_multinet_crossing_offgrid_rotated_pads_and_keepouts_route_cleanly() {
    let mut sch = Schematic::new();
    // J1: 6-pin ThroughHole header
    sch.add_component(SchematicComponent {
        refdes: "J1".to_string(),
        footprint: "HDR6".to_string(),
        value: "J6".to_string(),
        pins: (1..=6)
            .map(|i| SchematicPin {
                name: i.to_string(),
                direction: if i == 1 {
                    PinDirection::PowerOut
                } else {
                    PinDirection::Output
                },
            })
            .collect(),
    })
    .unwrap();

    // U1: 6-pin SMD IC (rotated 90 deg)
    sch.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "SOIC6".to_string(),
        value: "IC".to_string(),
        pins: (1..=6)
            .map(|i| SchematicPin {
                name: i.to_string(),
                direction: if i == 1 {
                    PinDirection::PowerIn
                } else {
                    PinDirection::Input
                },
            })
            .collect(),
    })
    .unwrap();

    // R1 (rotated 180 deg) and R2 (rotated 270 deg)
    sch.add_component(passive_comp("R1", &["1", "2"])).unwrap();
    sch.add_component(passive_comp("R2", &["1", "2"])).unwrap();

    // 6 crossing nets: J1 pins reversed/scrambled to U1 + R1/R2 taps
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
        name: "NET_CROSS_1".to_string(),
        pins: vec![PinRef::new("J1", "2"), PinRef::new("U1", "6")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "NET_CROSS_2".to_string(),
        pins: vec![PinRef::new("J1", "3"), PinRef::new("U1", "5")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "NET_CROSS_3".to_string(),
        pins: vec![
            PinRef::new("J1", "4"),
            PinRef::new("U1", "4"),
            PinRef::new("R2", "1"),
        ],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "NET_CROSS_4".to_string(),
        pins: vec![PinRef::new("J1", "5"), PinRef::new("U1", "3")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "NET_CROSS_5".to_string(),
        pins: vec![
            PinRef::new("J1", "6"),
            PinRef::new("U1", "2"),
            PinRef::new("R1", "2"),
            PinRef::new("R2", "2"),
        ],
    })
    .unwrap();

    run_erc(&sch).unwrap();
    let netlist = compile_netlist(&sch).unwrap();

    let mut board = PcbBoard::new(56.0, 42.0, netlist).unwrap();

    // J1: ThroughHole connector at off-grid center (7.13, 21.09)
    let j1_pads = (0..6)
        .map(|i| PadDef {
            pin: (i + 1).to_string(),
            rel_x_mm: 0.0,
            rel_y_mm: -6.25 + (i as f64) * 2.5,
            shape: PadShape::Circle { diameter_mm: 1.5 },
            drill_mm: Some(0.8),
            layers: PadLayers::ThroughHole,
        })
        .collect();
    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 7.13,
            y_mm: 21.09,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: j1_pads,
        })
        .unwrap();

    // U1: Rect SMD pads rotated 90 degrees at off-grid center (29.17, 21.14)
    let mut u1_pads = Vec::new();
    for i in 0..3 {
        u1_pads.push(PadDef {
            pin: (i + 1).to_string(),
            rel_x_mm: -3.0 + (i as f64) * 3.0,
            rel_y_mm: -3.5,
            shape: PadShape::Rect {
                width_mm: 1.4,
                height_mm: 0.9,
            },
            drill_mm: None,
            layers: PadLayers::TopOnly,
        });
        u1_pads.push(PadDef {
            pin: (i + 4).to_string(),
            rel_x_mm: -3.0 + (i as f64) * 3.0,
            rel_y_mm: 3.5,
            shape: PadShape::Rect {
                width_mm: 1.4,
                height_mm: 0.9,
            },
            drill_mm: None,
            layers: PadLayers::TopOnly,
        });
    }
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 29.17,
            y_mm: 21.14,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: u1_pads,
        })
        .unwrap();

    // R1: Oblong SMD pads rotated 180 degrees at off-grid (44.11, 29.07)
    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 44.11,
            y_mm: 29.07,
            rotation_deg: 180.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.5,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.5,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // R2: Oblong BottomOnly SMD pads rotated 270 degrees at off-grid (44.19, 12.12)
    board
        .add_placement(FootprintPlacement {
            refdes: "R2".to_string(),
            x_mm: 44.19,
            y_mm: 12.12,
            rotation_deg: 270.0,
            side: Layer::BottomCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: -2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.5,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 2.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Oblong {
                        width_mm: 1.5,
                        height_mm: 0.9,
                    },
                    drill_mm: None,
                    layers: PadLayers::BottomOnly,
                },
            ],
        })
        .unwrap();

    // Verify 90/180/270 pad transformations explicitly
    let resolved = board.resolved_pads().unwrap();
    let u1_p1 = resolved
        .iter()
        .find(|p| p.pin_ref == PinRef::new("U1", "1"))
        .unwrap();
    assert_eq!(
        u1_p1.shape,
        PadShape::Rect {
            width_mm: 0.9,
            height_mm: 1.4
        }
    );
    assert!((u1_p1.x_mm - (29.17 + 3.5)).abs() < 1e-9);
    assert!((u1_p1.y_mm - (21.14 - 3.0)).abs() < 1e-9);

    let r1_p1 = resolved
        .iter()
        .find(|p| p.pin_ref == PinRef::new("R1", "1"))
        .unwrap();
    assert_eq!(
        r1_p1.shape,
        PadShape::Oblong {
            width_mm: 1.5,
            height_mm: 0.9
        }
    );
    assert!((r1_p1.x_mm - (44.11 + 2.0)).abs() < 1e-9);

    let r2_p1 = resolved
        .iter()
        .find(|p| p.pin_ref == PinRef::new("R2", "1"))
        .unwrap();
    assert_eq!(
        r2_p1.shape,
        PadShape::Oblong {
            width_mm: 0.9,
            height_mm: 1.5
        }
    );
    assert!((r2_p1.y_mm - (12.12 + 2.0)).abs() < 1e-9);

    // Layer-specific TopCopper keepout bar + BottomCopper keepout + dual-layer keepout island
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 17.0,
            min_y_mm: 4.0,
            max_x_mm: 19.0,
            max_y_mm: 38.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 21.0,
            min_y_mm: 10.0,
            max_x_mm: 23.0,
            max_y_mm: 32.0,
            layer: Some(Layer::BottomCopper),
        })
        .unwrap();
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 36.0,
            min_y_mm: 17.0,
            max_x_mm: 39.0,
            max_y_mm: 24.0,
            layer: None,
        })
        .unwrap();

    let summary = route_board(&mut board, &RouterOptions::default()).unwrap();
    assert_eq!(summary.routed_nets, 6);
    assert!(summary.via_count >= 2);

    let drc = enforce_drc(&board, &DesignRules::default()).unwrap();
    assert!(drc.passed);
    assert!(drc.violations.is_empty());

    // Independent reference check: no two foreign-net traces cross on the same layer
    for i in 0..board.traces.len() {
        for j in (i + 1)..board.traces.len() {
            let a = &board.traces[i];
            let b = &board.traces[j];
            if a.net_id != b.net_id && a.layer == b.layer {
                assert!(
                    !ref_segments_cross(a.start, a.end, b.start, b.end),
                    "foreign traces cross on {:?}",
                    a.layer
                );
            }
        }
    }

    let fab = export_fab_files(&board).unwrap();
    let rt = verify_fab_round_trip(&board, &fab, 1e-3).unwrap();
    assert!(rt.max_coord_error_mm <= 1e-3);
    assert_eq!(rt.drill_hits, 6 + board.vias.len());
}

#[test]
fn offgrid_pad_snap_stub_clearance_avoids_adjacent_foreign_pad_and_trace() {
    // Place U1 pads closely at 1.40 mm vertical pitch with off-grid centers,
    // plus a pre-routed foreign trace near one grid snap candidate to verify
    // the router rejects blocked snap stubs and selects a DRC-clean stub.
    let mut sch = Schematic::new();
    sch.add_component(passive_comp("U1", &["1", "2"])).unwrap();
    sch.add_component(passive_comp("U2", &["1", "2"])).unwrap();
    sch.add_net(SchematicNet {
        name: "A".to_string(),
        pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "B".to_string(),
        pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
    })
    .unwrap();
    let nl = compile_netlist(&sch).unwrap();
    let net_a = nl.nets[0].id;
    let net_b = nl.nets[1].id;

    let mut board = PcbBoard::new(24.0, 16.0, nl).unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 5.13,
            y_mm: 8.11,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -0.70,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 0.6,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.70,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 0.6,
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
            x_mm: 18.87,
            y_mm: 8.14,
            rotation_deg: 180.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -0.70,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 0.6,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.70,
                    shape: PadShape::Rect {
                        width_mm: 1.0,
                        height_mm: 0.6,
                    },
                    drill_mm: None,
                    layers: PadLayers::TopOnly,
                },
            ],
        })
        .unwrap();

    // Force rip-up/reroute and crossing on 2-layer board
    assert_ne!(net_a, net_b);
    let summary = route_board(&mut board, &RouterOptions::default()).unwrap();
    assert_eq!(summary.routed_nets, 2);
    enforce_drc(&board, &DesignRules::default()).unwrap();

    // Also probe pre-routed trace blocking the nearest grid point (5.00, 8.00) to an off-grid pad
    // at (5.13, 8.11): net_a is already routed with a trace near (5.00, 7.75); net_b's pad at
    // (5.13, 8.11) must pick an unblocked snap stub (e.g. (5.25, 8.25)) rather than violating clearance.
    let mut sch2 = Schematic::new();
    sch2.add_component(passive_comp("U1", &["1", "2"])).unwrap();
    sch2.add_component(passive_comp("U2", &["1", "2"])).unwrap();
    sch2.add_net(SchematicNet {
        name: "A".to_string(),
        pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
    })
    .unwrap();
    sch2.add_net(SchematicNet {
        name: "B".to_string(),
        pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
    })
    .unwrap();
    let nl2 = compile_netlist(&sch2).unwrap();
    let na = nl2.nets[0].id;
    let mut b2 = PcbBoard::new(24.0, 16.0, nl2).unwrap();
    b2.add_placement(FootprintPlacement {
        refdes: "U1".to_string(),
        x_mm: 5.13,
        y_mm: 8.11,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: -2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Circle { diameter_mm: 0.8 },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 0.0,
                shape: PadShape::Circle { diameter_mm: 0.8 },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
        ],
    })
    .unwrap();
    b2.add_placement(FootprintPlacement {
        refdes: "U2".to_string(),
        x_mm: 18.87,
        y_mm: 8.14,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: -2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Circle { diameter_mm: 0.8 },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 0.0,
                shape: PadShape::Circle { diameter_mm: 0.8 },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
        ],
    })
    .unwrap();
    // Pre-route net A along y=7.65 passing just below U1.2's nearest grid node (5.00, 8.00)
    // Distance from (5.00, 8.00) to (5.00, 7.65) is 0.35 -> copper gap = 0.35 - 0.25 = 0.10 < 0.20 (blocked!),
    // while (5.13, 8.11) to (5.00, 7.65) is 0.478 -> pad edge gap = 0.478 - 0.4 - 0.125 = -0.047? Wait:
    // Put pre-routed net A at y=7.10 with jog up to y=7.55 at x=4.60, then down to y=6.0:
    // Actually keep net A cleanly >= 0.25 mm away from U1.2 pad (center 5.13,8.11, r=0.4 -> min edge y=7.71;
    // trace r=0.125 + clearance 0.20 => trace center y <= 7.385). Put net A at y=7.35!
    // Then snap node (5.00, 7.75) has distance 0.40 -> gap 0.15 < 0.20 (blocked!), while (5.25, 8.25) is clear!
    b2.traces.push(TraceSegment {
        net_id: na,
        layer: Layer::TopCopper,
        start: [3.13, 8.11],
        end: [3.13, 7.35],
        width_mm: 0.25,
    });
    b2.traces.push(TraceSegment {
        net_id: na,
        layer: Layer::TopCopper,
        start: [3.13, 7.35],
        end: [16.87, 7.35],
        width_mm: 0.25,
    });
    b2.traces.push(TraceSegment {
        net_id: na,
        layer: Layer::TopCopper,
        start: [16.87, 7.35],
        end: [16.87, 8.14],
        width_mm: 0.25,
    });
    route_board(&mut b2, &RouterOptions::default()).unwrap();
    enforce_drc(&b2, &DesignRules::default()).unwrap();
}

#[test]
fn drc_reference_differential_borderline_all_violation_kinds() {
    let rules = DesignRules::default();

    // 1. ShortCircuit: crossing 45-degree traces on same layer vs moving one to BottomCopper
    let (mut b_cross, n1, n2) = two_net_baseline_board();
    b_cross.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [14.0, 9.0],
        end: [16.0, 11.0],
        width_mm: 0.25,
    });
    b_cross.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::TopCopper,
        start: [14.0, 11.0],
        end: [16.0, 9.0],
        width_mm: 0.25,
    });
    let r = run_drc(&b_cross, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::ShortCircuit));
    assert!(matches!(
        enforce_drc(&b_cross, &rules),
        Err(EdaError::DrcViolation { .. })
    ));
    b_cross.traces.last_mut().unwrap().layer = Layer::BottomCopper;
    enforce_drc(&b_cross, &rules).unwrap();

    // 2. CopperClearance: borderline trace-to-trace, trace-to-pad, via-pad-to-trace
    // Trace-to-trace: widths 0.25 -> half-widths sum = 0.25.
    // Center distance 0.448 => edge gap = 0.198 < 0.20 (FAIL); 0.452 => edge gap = 0.202 >= 0.20 (PASS).
    let (mut b_tt, _, n2) = two_net_baseline_board();
    b_tt.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::TopCopper,
        start: [10.0, 6.448],
        end: [20.0, 6.448],
        width_mm: 0.25,
    });
    let r = run_drc(&b_tt, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::CopperClearance));
    b_tt.traces.last_mut().unwrap().start[1] = 6.452;
    b_tt.traces.last_mut().unwrap().end[1] = 6.452;
    enforce_drc(&b_tt, &rules).unwrap();

    // Trace-to-pad: U1.1 center=(5.0, 6.0), radius=0.5. Trace width=0.25 (r=0.125).
    // Place n2 trace on the left side of U1.1: x = 5.0 - (0.5 + 0.125 + 0.198) = 4.177 (FAIL), 4.173 (PASS).
    // Distance from x=4.177 to n1 trace starting at x=5.0 is 0.823 - 0.125 - 0.125 = 0.573 >= 0.20.
    let (mut b_tp, _, n2) = two_net_baseline_board();
    b_tp.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::TopCopper,
        start: [3.0, 6.0],
        end: [4.177, 6.0],
        width_mm: 0.25,
    });
    let r = run_drc(&b_tp, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::CopperClearance));
    b_tp.traces.last_mut().unwrap().end[0] = 4.173;
    enforce_drc(&b_tp, &rules).unwrap();

    // Via-pad-to-trace: via at (15.0, 10.0) pad_diam=0.60 (r=0.30), drill=0.30 (r=0.15).
    // Trace width=0.25 (r=0.125). Pad-to-trace edge distance = |y - 10.0| - 0.30 - 0.125.
    // y = 10.623 => gap = 0.198 < 0.20 (FAIL CopperClearance); y = 10.627 => gap = 0.202 (PASS).
    let (mut b_vt, n1, n2) = two_net_baseline_board();
    b_vt.vias.push(Via {
        net_id: n1,
        x_mm: 15.0,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    b_vt.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::BottomCopper,
        start: [12.0, 10.623],
        end: [18.0, 10.623],
        width_mm: 0.25,
    });
    let r = run_drc(&b_vt, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::CopperClearance));
    b_vt.traces.last_mut().unwrap().start[1] = 10.627;
    b_vt.traces.last_mut().unwrap().end[1] = 10.627;
    enforce_drc(&b_vt, &rules).unwrap();

    // 3. TraceWidth: 0.248 < 0.25 (FAIL) vs 0.250 (PASS)
    let (mut b_w, _, _) = two_net_baseline_board();
    b_w.traces[0].width_mm = 0.248;
    let r = run_drc(&b_w, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::TraceWidth));
    b_w.traces[0].width_mm = 0.250;
    enforce_drc(&b_w, &rules).unwrap();

    // 4. DrillSize & AnnularRing: borderline 0.298 < 0.30 and ring 0.148 < 0.15
    let (mut b_d, n1, _) = two_net_baseline_board();
    b_d.vias.push(Via {
        net_id: n1,
        x_mm: 15.0,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.298,
    });
    let r = run_drc(&b_d, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillSize));
    // Now drill = 0.300 (passes DrillSize), pad = 0.596 => ring = 0.148 < 0.15 (FAIL AnnularRing)
    b_d.vias[0].drill_mm = 0.300;
    b_d.vias[0].pad_diameter_mm = 0.596;
    let r = run_drc(&b_d, &rules).unwrap();
    assert!(!r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillSize));
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::AnnularRing));
    b_d.vias[0].pad_diameter_mm = 0.600;
    enforce_drc(&b_d, &rules).unwrap();

    // Also verify ThroughHole pad without drill_mm triggers DrillSize
    let (mut b_nodrill, _, _) = two_net_baseline_board();
    b_nodrill.placements[0].pads[0].layers = PadLayers::ThroughHole;
    let r = run_drc(&b_nodrill, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillSize));

    // 5. DrillToCopperClearance: isolated via custom rule min_drill_to_copper_mm = 0.40
    // Via at (15.0, 10.0), pad_r=0.30, drill_r=0.15; trace n2 (w=0.25, r=0.125) at y=10.673:
    // pad-to-trace = 0.673 - 0.30 - 0.125 = 0.248 >= 0.20 (no CopperClearance)
    // drill-to-trace = 0.673 - 0.15 - 0.125 = 0.398 < 0.40 (FAIL DrillToCopperClearance)
    let mut rules_d2c = rules.clone();
    rules_d2c.min_drill_to_copper_mm = 0.40;
    let (mut b_d2c, n1, n2) = two_net_baseline_board();
    b_d2c.vias.push(Via {
        net_id: n1,
        x_mm: 15.0,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    b_d2c.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::BottomCopper,
        start: [12.0, 10.673],
        end: [18.0, 10.673],
        width_mm: 0.25,
    });
    let r = run_drc(&b_d2c, &rules_d2c).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillToCopperClearance));
    assert!(!r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::CopperClearance));
    b_d2c.traces.last_mut().unwrap().start[1] = 10.677;
    b_d2c.traces.last_mut().unwrap().end[1] = 10.677;
    enforce_drc(&b_d2c, &rules_d2c).unwrap();

    // 6. DrillToDrillClearance: both via-to-via AND via-to-pad drill!
    let (mut b_d2d, n1, _) = two_net_baseline_board();
    b_d2d.vias.push(Via {
        net_id: n1,
        x_mm: 15.0,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    // Center dist = 0.15 + 0.15 + 0.298 = 0.598 (FAIL), 0.602 (PASS)
    b_d2d.vias.push(Via {
        net_id: n1,
        x_mm: 15.598,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    let r = run_drc(&b_d2d, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillToDrillClearance));
    b_d2d.vias[1].x_mm = 15.602;
    enforce_drc(&b_d2d, &rules).unwrap();

    // Via-to-pad drill: ThroughHole pad with drill=0.60 (r=0.30) and via drill=0.30 (r=0.15)
    // Center dist = 0.30 + 0.15 + 0.298 = 0.748 (FAIL) vs 0.752 (PASS)
    let mut sch_th = Schematic::new();
    sch_th.add_component(passive_comp("P1", &["1"])).unwrap();
    sch_th.add_component(passive_comp("P2", &["1"])).unwrap();
    sch_th
        .add_net(SchematicNet {
            name: "NET".to_string(),
            pins: vec![PinRef::new("P1", "1"), PinRef::new("P2", "1")],
        })
        .unwrap();
    let nl_th = compile_netlist(&sch_th).unwrap();
    let net_th = nl_th.nets[0].id;
    let mut b_vp = PcbBoard::new(20.0, 20.0, nl_th).unwrap();
    b_vp.add_placement(FootprintPlacement {
        refdes: "P1".to_string(),
        x_mm: 5.0,
        y_mm: 10.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![PadDef {
            pin: "1".to_string(),
            rel_x_mm: 0.0,
            rel_y_mm: 0.0,
            shape: PadShape::Circle { diameter_mm: 1.0 },
            drill_mm: Some(0.60),
            layers: PadLayers::ThroughHole,
        }],
    })
    .unwrap();
    b_vp.add_placement(FootprintPlacement {
        refdes: "P2".to_string(),
        x_mm: 15.0,
        y_mm: 10.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![PadDef {
            pin: "1".to_string(),
            rel_x_mm: 0.0,
            rel_y_mm: 0.0,
            shape: PadShape::Circle { diameter_mm: 1.0 },
            drill_mm: Some(0.60),
            layers: PadLayers::ThroughHole,
        }],
    })
    .unwrap();
    b_vp.traces.push(TraceSegment {
        net_id: net_th,
        layer: Layer::TopCopper,
        start: [5.0, 10.0],
        end: [15.0, 10.0],
        width_mm: 0.25,
    });
    b_vp.vias.push(Via {
        net_id: net_th,
        x_mm: 5.748,
        y_mm: 10.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    let r = run_drc(&b_vp, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::DrillToDrillClearance));
    b_vp.vias[0].x_mm = 5.752;
    enforce_drc(&b_vp, &rules).unwrap();

    // 7. KeepoutViolation: borderline intrusion vs outside, plus layer-specific exemption
    let (mut b_ko, _, _) = two_net_baseline_board();
    b_ko.add_keepout(KeepoutZone {
        min_x_mm: 10.0,
        min_y_mm: 6.120, // trace top edge is 6.0 + 0.125 = 6.125 -> intrudes by 0.005 mm
        max_x_mm: 12.0,
        max_y_mm: 8.0,
        layer: Some(Layer::TopCopper),
    })
    .unwrap();
    let r = run_drc(&b_ko, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::KeepoutViolation));
    b_ko.keepouts[0].layer = Some(Layer::BottomCopper);
    enforce_drc(&b_ko, &rules).unwrap();
    b_ko.keepouts[0].layer = Some(Layer::TopCopper);
    b_ko.keepouts[0].min_y_mm = 6.127;
    enforce_drc(&b_ko, &rules).unwrap();

    // 8. BoardEdgeClearance: trace edge at 0.298 < 0.30 (FAIL) vs 0.302 (PASS)
    let (mut b_edge, n1, _) = two_net_baseline_board();
    b_edge.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [10.0, 0.423], // 0.423 - 0.125 = 0.298 < 0.30
        end: [20.0, 0.423],
        width_mm: 0.25,
    });
    let r = run_drc(&b_edge, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::BoardEdgeClearance));
    b_edge.traces.last_mut().unwrap().start[1] = 0.427;
    b_edge.traces.last_mut().unwrap().end[1] = 0.427;
    enforce_drc(&b_edge, &rules).unwrap();

    // 9. UnroutedNet: 3-pin net with 2 pins connected and 1 pin disconnected
    let mut sch3 = Schematic::new();
    sch3.add_component(passive_comp("A", &["1"])).unwrap();
    sch3.add_component(passive_comp("B", &["1"])).unwrap();
    sch3.add_component(passive_comp("C", &["1"])).unwrap();
    sch3.add_net(SchematicNet {
        name: "TRI".to_string(),
        pins: vec![
            PinRef::new("A", "1"),
            PinRef::new("B", "1"),
            PinRef::new("C", "1"),
        ],
    })
    .unwrap();
    let nl3 = compile_netlist(&sch3).unwrap();
    let tri_id = nl3.nets[0].id;
    let mut b3 = PcbBoard::new(30.0, 20.0, nl3).unwrap();
    for (refdes, x) in [("A", 5.0), ("B", 15.0), ("C", 25.0)] {
        b3.add_placement(FootprintPlacement {
            refdes: refdes.to_string(),
            x_mm: x,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![PadDef {
                pin: "1".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 0.0,
                shape: PadShape::Circle { diameter_mm: 1.0 },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            }],
        })
        .unwrap();
    }
    b3.traces.push(TraceSegment {
        net_id: tri_id,
        layer: Layer::TopCopper,
        start: [5.0, 10.0],
        end: [15.0, 10.0],
        width_mm: 0.25,
    });
    let r = run_drc(&b3, &rules).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::UnroutedNet));
    b3.traces.push(TraceSegment {
        net_id: tri_id,
        layer: Layer::TopCopper,
        start: [15.0, 10.0],
        end: [25.0, 10.0],
        width_mm: 0.25,
    });
    enforce_drc(&b3, &rules).unwrap();
}

#[test]
fn fab_adversarial_corruption_probes() {
    let mut sch = Schematic::new();
    sch.add_component(passive_comp("J1", &["1", "2"])).unwrap();
    sch.add_component(passive_comp("R1", &["1", "2"])).unwrap();
    sch.add_net(SchematicNet {
        name: "N1".to_string(),
        pins: vec![PinRef::new("J1", "1"), PinRef::new("R1", "1")],
    })
    .unwrap();
    sch.add_net(SchematicNet {
        name: "N2".to_string(),
        pins: vec![PinRef::new("J1", "2"), PinRef::new("R1", "2")],
    })
    .unwrap();
    let nl = compile_netlist(&sch).unwrap();
    let mut board = PcbBoard::new(30.0, 20.0, nl).unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 6.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -2.5,
                    shape: PadShape::Circle { diameter_mm: 1.5 },
                    drill_mm: Some(0.8),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "2".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 2.5,
                    shape: PadShape::Circle { diameter_mm: 1.5 },
                    drill_mm: Some(0.8),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .unwrap();
    board
        .add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 24.0,
            y_mm: 10.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "1".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: -2.5,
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
                    rel_y_mm: 2.5,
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
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 14.0,
            min_y_mm: 2.0,
            max_x_mm: 16.0,
            max_y_mm: 18.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();

    route_board(&mut board, &RouterOptions::default()).unwrap();
    enforce_drc(&board, &DesignRules::default()).unwrap();
    let fab = export_fab_files(&board).unwrap();

    // Baseline passes
    verify_fab_round_trip(&board, &fab, 1e-3).unwrap();

    // 1. Non-metric units in Gerber & Excellon (and missing unit header)
    let g_inch = fab.top_copper_gbr.replace("%MOMM*%", "%MOIN*%");
    assert!(matches!(
        parse_gerber_rs274x(&g_inch),
        Err(EdaError::GerberFormat { .. })
    ));
    let d_inch = fab.drill_excellon.replace("METRIC,TZ", "INCH,TZ");
    assert!(matches!(
        parse_excellon(&d_inch),
        Err(EdaError::ExcellonFormat { .. })
    ));
    let d_no_unit = fab
        .drill_excellon
        .replace("METRIC,TZ\n", "")
        .replace("M71\n", "");
    assert!(matches!(
        parse_excellon(&d_no_unit),
        Err(EdaError::ExcellonFormat { .. })
    ));

    // 2. Missing M02* in Gerber & missing M30 in Excellon
    let g_no_m02 = fab.top_copper_gbr.replace("M02*\n", "");
    assert!(matches!(
        parse_gerber_rs274x(&g_no_m02),
        Err(EdaError::GerberFormat { .. })
    ));
    let d_no_m30 = fab.drill_excellon.replace("M30\n", "");
    assert!(matches!(
        parse_excellon(&d_no_m30),
        Err(EdaError::ExcellonFormat { .. })
    ));

    // 3. Bad aperture ref
    let g_bad_d = fab.top_copper_gbr.replace("D10*\n", "D99*\n");
    assert!(matches!(
        parse_gerber_rs274x(&g_bad_d),
        Err(EdaError::GerberFormat { .. })
    ));

    // 4. Shifted Gerber coordinate: +0.0005 mm passes tol_mm=0.001, +0.002 mm fails
    let mut within_tol_gbr = fab.clone();
    assert!(within_tol_gbr
        .top_copper_gbr
        .contains("X6000000Y7500000D03*"));
    within_tol_gbr.top_copper_gbr = within_tol_gbr
        .top_copper_gbr
        .replacen("X6000000Y7500000D03*", "X6000500Y7500000D03*", 1);
    let rt_ok = verify_fab_round_trip(&board, &within_tol_gbr, 1e-3).unwrap();
    assert!((rt_ok.max_coord_error_mm - 0.0005).abs() < 1e-6);

    let mut shifted_gbr = fab.clone();
    shifted_gbr.top_copper_gbr = shifted_gbr
        .top_copper_gbr
        .replacen("X6000000Y7500000D03*", "X6002000Y7500000D03*", 1);
    assert!(matches!(
        verify_fab_round_trip(&board, &shifted_gbr, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // Shifted Excellon drill coordinate beyond tol_mm (+0.002 mm > 0.001 mm)
    let mut shifted_drl = fab.clone();
    assert!(shifted_drl.drill_excellon.contains("X6.000Y7.500"));
    shifted_drl.drill_excellon = shifted_drl
        .drill_excellon
        .replacen("X6.000Y7.500", "X6.002Y7.500", 1);
    assert!(matches!(
        verify_fab_round_trip(&board, &shifted_drl, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // 5. Missing drill hit
    let mut missing_hit = fab.clone();
    missing_hit.drill_excellon = missing_hit
        .drill_excellon
        .replacen("X6.000Y7.500\n", "", 1);
    assert!(matches!(
        verify_fab_round_trip(&board, &missing_hit, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));

    // 6. Missing bottom-layer flash for ThroughHole/Via
    let mut missing_bot_flash = fab;
    missing_bot_flash.bottom_copper_gbr = missing_bot_flash
        .bottom_copper_gbr
        .replacen("X6000000Y7500000D03*\n", "", 1);
    assert!(matches!(
        verify_fab_round_trip(&board, &missing_bot_flash, 1e-3),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn config_resource_limit_and_independent_connectivity_checks() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = EdaConfig::load_from_crate_dir(&crate_dir).unwrap();
    assert_eq!(cfg.canonical_unit, "mm");

    // Reject CRLF and unknown keys in strict TOML
    let raw = std::fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    assert!(!raw.contains('\r'));
    let crlf = raw.replace('\n', "\r\n");
    assert!(matches!(
        EdaConfig::parse_strict_toml(&crlf),
        Err(EdaError::InvalidSettings { .. })
    ));

    // Router grid resource cap
    let (mut huge, _, _) = two_net_baseline_board();
    huge.width_mm = 1000.0;
    huge.height_mm = 1000.0;
    huge.traces.clear();
    let err = route_board(
        &mut huge,
        &RouterOptions {
            grid_pitch_mm: 0.25,
            ..RouterOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, EdaError::ResourceLimit { .. }));

    // Verify layer-aware connectivity: matching XY on different layers without a Via is UnroutedNet
    let (mut b_via, n1, _) = two_net_baseline_board();
    b_via.traces.retain(|t| t.net_id != n1);
    b_via.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [5.0, 6.0],
        end: [15.0, 6.0],
        width_mm: 0.25,
    });
    b_via.vias.push(Via {
        net_id: n1,
        x_mm: 15.0,
        y_mm: 6.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    b_via.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::BottomCopper,
        start: [15.0, 6.0],
        end: [25.0, 6.0],
        width_mm: 0.25,
    });
    let r = run_drc(&b_via, &DesignRules::default()).unwrap();
    assert!(r
        .violations
        .iter()
        .any(|v| v.kind == DrcViolationKind::UnroutedNet));

    // Add return Via and TopCopper stub to connect to U2.1
    b_via.traces.last_mut().unwrap().end = [23.5, 6.0];
    b_via.vias.push(Via {
        net_id: n1,
        x_mm: 23.5,
        y_mm: 6.0,
        pad_diameter_mm: 0.60,
        drill_mm: 0.30,
    });
    b_via.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [23.5, 6.0],
        end: [25.0, 6.0],
        width_mm: 0.25,
    });
    enforce_drc(&b_via, &DesignRules::default()).unwrap();

    // Independent BFS check across trace/via graph of net n1
    let mut nodes: Vec<(Layer, [f64; 2])> = Vec::new();
    for tr in b_via.traces.iter().filter(|t| t.net_id == n1) {
        nodes.push((tr.layer, tr.start));
        nodes.push((tr.layer, tr.end));
    }
    let mut adj: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for tr in b_via.traces.iter().filter(|t| t.net_id == n1) {
        let i0 = nodes
            .iter()
            .position(|&(l, p)| l == tr.layer && (p[0] - tr.start[0]).abs() < 1e-6 && (p[1] - tr.start[1]).abs() < 1e-6)
            .unwrap();
        let i1 = nodes
            .iter()
            .position(|&(l, p)| l == tr.layer && (p[0] - tr.end[0]).abs() < 1e-6 && (p[1] - tr.end[1]).abs() < 1e-6)
            .unwrap();
        adj.entry(i0).or_default().insert(i1);
        adj.entry(i1).or_default().insert(i0);
    }
    for via in b_via.vias.iter().filter(|v| v.net_id == n1) {
        let it = nodes
            .iter()
            .position(|&(l, p)| l == Layer::TopCopper && (p[0] - via.x_mm).abs() < 1e-6 && (p[1] - via.y_mm).abs() < 1e-6)
            .unwrap();
        let ib = nodes
            .iter()
            .position(|&(l, p)| l == Layer::BottomCopper && (p[0] - via.x_mm).abs() < 1e-6 && (p[1] - via.y_mm).abs() < 1e-6)
            .unwrap();
        adj.entry(it).or_default().insert(ib);
        adj.entry(ib).or_default().insert(it);
    }
    let start_idx = nodes
        .iter()
        .position(|&(l, p)| l == Layer::TopCopper && (p[0] - 5.0).abs() < 1e-6 && (p[1] - 6.0).abs() < 1e-6)
        .unwrap();
    let end_idx = nodes
        .iter()
        .position(|&(l, p)| l == Layer::TopCopper && (p[0] - 25.0).abs() < 1e-6 && (p[1] - 6.0).abs() < 1e-6)
        .unwrap();
    let mut q = VecDeque::from([start_idx]);
    let mut vis = BTreeSet::from([start_idx]);
    while let Some(u) = q.pop_front() {
        if let Some(nbrs) = adj.get(&u) {
            for &v in nbrs {
                if vis.insert(v) {
                    q.push_back(v);
                }
            }
        }
    }
    assert!(vis.contains(&end_idx));
}
