use std::collections::BTreeMap;

use eda_pcb::board::{
    FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape, PcbBoard, TraceSegment,
    Via,
};
use eda_pcb::error::EdaError;
use eda_pcb::router::{RouterOptions, route_board};
use eda_pcb::schematic::{
    NetId, PinDirection, PinRef, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    compile_netlist, run_erc,
};
use eda_pcb::signal_integrity::{
    COPPER_THICKNESS_MM_PER_OZ, CurrentViolation, LengthMatchReport, MM_PER_MIL, NetLength,
    Stackup, check_length_match, check_trace_currents, ipc2221_max_current_a, ipc2221_min_width_mm,
    microstrip_z0_ohms, net_length_report, trace_impedance_report,
};

fn build_named_nets_board(net_names: &[&str]) -> (PcbBoard, BTreeMap<String, NetId>) {
    let mut sch = Schematic::new();
    for (i, name) in net_names.iter().enumerate() {
        let a = format!("A{i}");
        let b = format!("B{i}");
        for refdes in [&a, &b] {
            sch.add_component(SchematicComponent {
                refdes: refdes.clone(),
                footprint: "PAD1".to_string(),
                value: "TP".to_string(),
                pins: vec![SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Passive,
                }],
            })
            .unwrap();
        }
        sch.add_net(SchematicNet {
            name: (*name).to_string(),
            pins: vec![PinRef::new(&a, "1"), PinRef::new(&b, "1")],
        })
        .unwrap();
    }
    let netlist = compile_netlist(&sch).unwrap();
    let mut ids = BTreeMap::new();
    for net in &netlist.nets {
        ids.insert(net.name.clone(), net.id);
    }
    let board = PcbBoard::new(60.0, 40.0, netlist).unwrap();
    (board, ids)
}

fn build_acceptance_e2e_board() -> PcbBoard {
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

    run_erc(&sch).expect("acceptance_e2e schematic must pass ERC");
    let netlist = compile_netlist(&sch).expect("netlist compilation should succeed");
    let mut board = PcbBoard::new(50.0, 40.0, netlist).unwrap();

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
fn crate_root_reexports_match_module_items() {
    let s1 = eda_pcb::Stackup::new([1.0, 1.0], 0.2, 4.5).unwrap();
    let s2 = Stackup::new([1.0, 1.0], 0.2, 4.5).unwrap();
    assert_eq!(s1, s2);
    assert_eq!(eda_pcb::MM_PER_MIL.to_bits(), MM_PER_MIL.to_bits());
    assert_eq!(
        eda_pcb::COPPER_THICKNESS_MM_PER_OZ.to_bits(),
        COPPER_THICKNESS_MM_PER_OZ.to_bits()
    );
}

#[test]
fn microstrip_z0_matches_hand_computed_ipc2141a_reference() {
    // w = 0.3 mm, h = 0.2 mm (w/h = 1.5), 1 oz copper (0.035 mm), FR-4 (er = 4.5).
    // Hand computation of IPC-2141A:
    //   87 / sqrt(4.5 + 1.41) * ln(5.98 * 0.2 / (0.8 * 0.3 + 0.035))
    //   = 87 / sqrt(5.91) * ln(1.196 / 0.275)
    //   = 35.78701796 * 1.46996725 = 52.605730 ohms
    let z0 = microstrip_z0_ohms(0.3, 0.2, 0.035, 4.5).expect("valid microstrip geometry");
    assert!(
        (z0 - 52.60573).abs() < 0.5,
        "expected ~52.61 ohms, got {z0}"
    );
    assert!(
        (z0 - 52.605_729_702_242_41).abs() < 1e-6,
        "expected tight agreement with IPC-2141A formula, got {z0}"
    );

    // Zero copper thickness is permitted (t >= 0) and raises Z0 relative to 1 oz copper.
    let z0_zero_t = microstrip_z0_ohms(0.3, 0.2, 0.0, 4.5).expect("t == 0 should be allowed");
    assert!(z0_zero_t > z0);
}

#[test]
fn microstrip_z0_rejects_out_of_range_and_non_finite_inputs() {
    // w/h <= 0.1
    assert!(matches!(
        microstrip_z0_ohms(0.02, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(0.01, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));

    // w/h >= 2.0
    assert!(matches!(
        microstrip_z0_ohms(0.4, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(0.5, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));

    // er <= 1.0 and er >= 15.0
    for er in [0.5, 1.0, 15.0, 20.0] {
        assert!(
            matches!(
                microstrip_z0_ohms(0.3, 0.2, 0.035, er),
                Err(EdaError::InvalidInput { .. })
            ),
            "expected InvalidInput for er={er}"
        );
    }

    // Non-positive w or h, negative t
    assert!(matches!(
        microstrip_z0_ohms(0.0, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(-0.3, 0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(0.3, 0.0, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(0.3, -0.2, 0.035, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        microstrip_z0_ohms(0.3, 0.2, -0.001, 4.5),
        Err(EdaError::InvalidInput { .. })
    ));

    // Non-finite values on every parameter
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            microstrip_z0_ohms(bad, 0.2, 0.035, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            microstrip_z0_ohms(0.3, bad, 0.035, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            microstrip_z0_ohms(0.3, 0.2, bad, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            microstrip_z0_ohms(0.3, 0.2, 0.035, bad),
            Err(EdaError::NonFinite { .. })
        ));
    }
}

#[test]
fn stackup_validation_accepts_valid_and_rejects_invalid_values() {
    let std_fr4 = Stackup::new([1.0, 1.0], 0.2, 4.5).expect("standard FR-4 stackup");
    std_fr4.validate().unwrap();
    assert!((std_fr4.copper_thickness_mm(Layer::TopCopper) - 0.035).abs() < 1e-12);
    assert!((std_fr4.copper_thickness_mm(Layer::BottomCopper) - 0.035).abs() < 1e-12);

    // Inclusive boundary values
    let low = Stackup::new([0.25, 6.0], 0.05, 1.0).expect("lower boundary stackup");
    assert!((low.copper_thickness_mm(Layer::TopCopper) - 0.25 * 0.035).abs() < 1e-12);
    assert!((low.copper_thickness_mm(Layer::BottomCopper) - 6.0 * 0.035).abs() < 1e-12);
    let high = Stackup::new([6.0, 0.25], 1.6, 15.0).expect("upper boundary stackup");
    high.validate().unwrap();

    // Out-of-range copper_oz
    for oz in [
        [0.24, 1.0],
        [1.0, 0.24],
        [6.01, 1.0],
        [1.0, 6.01],
        [-1.0, 1.0],
    ] {
        assert!(
            matches!(
                Stackup::new(oz, 0.2, 4.5),
                Err(EdaError::InvalidInput { .. })
            ),
            "expected InvalidInput for copper_oz={oz:?}"
        );
    }

    // Out-of-range er
    for er in [0.99, 0.0, -4.5, 15.01] {
        assert!(
            matches!(
                Stackup::new([1.0, 1.0], 0.2, er),
                Err(EdaError::InvalidInput { .. })
            ),
            "expected InvalidInput for er={er}"
        );
    }

    // Non-positive dielectric thickness
    for h in [0.0, -0.2] {
        assert!(
            matches!(
                Stackup::new([1.0, 1.0], h, 4.5),
                Err(EdaError::InvalidInput { .. })
            ),
            "expected InvalidInput for h={h}"
        );
    }

    // NaN / Inf / -Inf in constructor and direct validate()
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            Stackup::new([bad, 1.0], 0.2, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            Stackup::new([1.0, bad], 0.2, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            Stackup::new([1.0, 1.0], bad, 4.5),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            Stackup::new([1.0, 1.0], 0.2, bad),
            Err(EdaError::NonFinite { .. })
        ));

        let direct = Stackup {
            copper_oz: [1.0, 1.0],
            dielectric_thickness_mm: bad,
            er: 4.5,
        };
        assert!(matches!(direct.validate(), Err(EdaError::NonFinite { .. })));
    }
}

#[test]
fn ipc2221_max_current_matches_independent_formula_and_internal_factor() {
    // 10 mil (0.254 mm), 1 oz (0.035 mm), 10 C rise.
    // Independently in IPC-2221 mil units:
    //   area_mil2 = (0.254 / 0.0254) * (0.035 / 0.0254) = 13.779527559...
    //   I_ext = 0.048 * 10^0.44 * area_mil2^0.725 ≈ 0.8855 A (≈ 1.0 A rule of thumb)
    let width_mm: f64 = 0.254;
    let oz: f64 = 1.0;
    let rise_c: f64 = 10.0;

    let area_mil2: f64 = (width_mm / 0.0254) * (oz * 0.035 / 0.0254);
    let expected_ext = 0.048 * rise_c.powf(0.44) * area_mil2.powf(0.725);
    let expected_int = 0.024 * rise_c.powf(0.44) * area_mil2.powf(0.725);

    let i_ext = ipc2221_max_current_a(width_mm, oz, rise_c, true).unwrap();
    let i_int = ipc2221_max_current_a(width_mm, oz, rise_c, false).unwrap();

    assert!(
        (i_ext - expected_ext).abs() < 1e-9,
        "ext mismatch: got {i_ext}, expected {expected_ext}"
    );
    assert!(
        (i_int - expected_int).abs() < 1e-9,
        "int mismatch: got {i_int}, expected {expected_int}"
    );
    assert!(
        (i_ext - 1.0).abs() < 0.15,
        "10 mil / 1 oz / 10 C external should be ≈ 1.0 A, got {i_ext}"
    );
    assert!(i_int < i_ext);
    assert!(
        (i_ext / i_int - 2.0).abs() < 1e-12,
        "external should be exactly 2x internal, got {}",
        i_ext / i_int
    );

    // Monotonicity with width, copper weight, and temperature rise
    let wider = ipc2221_max_current_a(0.5, 1.0, 10.0, true).unwrap();
    let thicker = ipc2221_max_current_a(0.254, 2.0, 10.0, true).unwrap();
    let hotter = ipc2221_max_current_a(0.254, 1.0, 20.0, true).unwrap();
    assert!(wider > i_ext);
    assert!(thicker > i_ext);
    assert!(hotter > i_ext);
}

#[test]
fn ipc2221_min_width_round_trips_within_1e9() {
    let widths = [0.1, 0.254, 0.5, 1.25, 3.0];
    let currents = [0.25, 0.885, 1.5, 3.2, 7.5];
    let oz_values = [0.5, 1.0, 2.0];
    let rises = [5.0, 10.0, 25.0];

    for &oz in &oz_values {
        for &rise in &rises {
            for &external in &[true, false] {
                for &w in &widths {
                    let i = ipc2221_max_current_a(w, oz, rise, external).unwrap();
                    let w_back = ipc2221_min_width_mm(i, oz, rise, external).unwrap();
                    assert!(
                        (w_back - w).abs() < 1e-9,
                        "w->i->w failed for w={w}, oz={oz}, rise={rise}, ext={external}: got {w_back}"
                    );
                }
                for &i in &currents {
                    let w = ipc2221_min_width_mm(i, oz, rise, external).unwrap();
                    let i_back = ipc2221_max_current_a(w, oz, rise, external).unwrap();
                    assert!(
                        (i_back - i).abs() < 1e-9,
                        "i->w->i failed for i={i}, oz={oz}, rise={rise}, ext={external}: got {i_back}"
                    );
                }
            }
        }
    }
}

#[test]
fn ipc2221_rejects_invalid_and_non_finite_inputs() {
    for bad in [0.0, -0.5] {
        assert!(matches!(
            ipc2221_max_current_a(bad, 1.0, 10.0, true),
            Err(EdaError::InvalidInput { .. })
        ));
        assert!(matches!(
            ipc2221_max_current_a(0.254, bad, 10.0, true),
            Err(EdaError::InvalidInput { .. })
        ));
        assert!(matches!(
            ipc2221_max_current_a(0.254, 1.0, bad, true),
            Err(EdaError::InvalidInput { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(bad, 1.0, 10.0, true),
            Err(EdaError::InvalidInput { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(1.0, bad, 10.0, true),
            Err(EdaError::InvalidInput { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(1.0, 1.0, bad, true),
            Err(EdaError::InvalidInput { .. })
        ));
    }

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            ipc2221_max_current_a(bad, 1.0, 10.0, true),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            ipc2221_max_current_a(0.254, bad, 10.0, false),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            ipc2221_max_current_a(0.254, 1.0, bad, true),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(bad, 1.0, 10.0, true),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(1.0, bad, 10.0, false),
            Err(EdaError::NonFinite { .. })
        ));
        assert!(matches!(
            ipc2221_min_width_mm(1.0, 1.0, bad, true),
            Err(EdaError::NonFinite { .. })
        ));
    }
}

#[test]
fn net_length_report_splits_layers_diagonals_and_vias_accurately() {
    let (mut board, ids) = build_named_nets_board(&["MIXED", "BOT_ONLY", "UNROUTED"]);
    let n_mixed = ids["MIXED"];
    let n_bot = ids["BOT_ONLY"];
    let n_unrouted = ids["UNROUTED"];

    // MIXED: Top = horizontal 10.0 + diagonal (3,4 => 5.0) = 15.0; Bottom = vertical 7.5; 2 vias.
    board.traces.push(TraceSegment {
        net_id: n_mixed,
        layer: Layer::TopCopper,
        start: [1.0, 2.0],
        end: [11.0, 2.0],
        width_mm: 0.3,
    });
    board.traces.push(TraceSegment {
        net_id: n_mixed,
        layer: Layer::TopCopper,
        start: [11.0, 2.0],
        end: [14.0, 6.0],
        width_mm: 0.3,
    });
    board.traces.push(TraceSegment {
        net_id: n_mixed,
        layer: Layer::BottomCopper,
        start: [14.0, 6.0],
        end: [14.0, 13.5],
        width_mm: 0.3,
    });
    board.vias.push(Via {
        net_id: n_mixed,
        x_mm: 14.0,
        y_mm: 6.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });
    board.vias.push(Via {
        net_id: n_mixed,
        x_mm: 14.0,
        y_mm: 13.5,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });

    // BOT_ONLY: single diagonal segment (6, 8 => 10.0) on BottomCopper, 1 via.
    board.traces.push(TraceSegment {
        net_id: n_bot,
        layer: Layer::BottomCopper,
        start: [2.0, 3.0],
        end: [8.0, 11.0],
        width_mm: 0.25,
    });
    board.vias.push(Via {
        net_id: n_bot,
        x_mm: 8.0,
        y_mm: 11.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });

    let report: BTreeMap<NetId, NetLength> = net_length_report(&board);
    assert_eq!(report.len(), 3);

    let mixed = report[&n_mixed];
    assert_eq!(mixed.segments, 3);
    assert_eq!(mixed.vias, 2);
    assert!((mixed.per_layer_mm[Layer::TopCopper.index()] - 15.0).abs() < 1e-12);
    assert!((mixed.per_layer_mm[Layer::BottomCopper.index()] - 7.5).abs() < 1e-12);
    assert!((mixed.routed_mm - 22.5).abs() < 1e-12);

    let bot = report[&n_bot];
    assert_eq!(bot.segments, 1);
    assert_eq!(bot.vias, 1);
    assert!((bot.per_layer_mm[Layer::TopCopper.index()]).abs() < 1e-12);
    assert!((bot.per_layer_mm[Layer::BottomCopper.index()] - 10.0).abs() < 1e-12);
    assert!((bot.routed_mm - 10.0).abs() < 1e-12);

    let unrouted = report[&n_unrouted];
    assert_eq!(unrouted, NetLength::default());
}

#[test]
fn check_length_match_skew_boundary_dedup_and_errors() {
    let (mut board, ids) = build_named_nets_board(&["SHORT", "MID", "LONG"]);
    let n_short = ids["SHORT"];
    let n_mid = ids["MID"];
    let n_long = ids["LONG"];

    board.traces.push(TraceSegment {
        net_id: n_short,
        layer: Layer::TopCopper,
        start: [0.0, 0.0],
        end: [10.0, 0.0],
        width_mm: 0.25,
    });
    board.traces.push(TraceSegment {
        net_id: n_mid,
        layer: Layer::TopCopper,
        start: [0.0, 1.0],
        end: [12.0, 1.0],
        width_mm: 0.25,
    });
    board.traces.push(TraceSegment {
        net_id: n_long,
        layer: Layer::TopCopper,
        start: [0.0, 2.0],
        end: [15.0, 2.0],
        width_mm: 0.25,
    });

    // Exact equality: skew_mm (5.0) == tolerance_mm (5.0) => 0 violations.
    let exact: LengthMatchReport =
        check_length_match(&board, &[n_short, n_mid, n_long], 5.0).unwrap();
    assert_eq!(exact.shortest.0, n_short);
    assert!((exact.shortest.1 - 10.0).abs() < 1e-12);
    assert_eq!(exact.longest.0, n_long);
    assert!((exact.longest.1 - 15.0).abs() < 1e-12);
    assert!((exact.skew_mm - 5.0).abs() < 1e-12);
    assert!(exact.violations.is_empty());

    // Slightly looser tolerance passes.
    let looser = check_length_match(&board, &[n_short, n_mid, n_long], 5.0 + 1e-6).unwrap();
    assert!(looser.violations.is_empty());

    // Slightly tighter tolerance flags only LONG.
    let tighter = check_length_match(&board, &[n_short, n_mid, n_long], 5.0 - 1e-6).unwrap();
    assert_eq!(tighter.violations, vec![n_long]);

    // Tighter tolerance (1.5) flags both MID (skew 2.0) and LONG (skew 5.0).
    let both = check_length_match(&board, &[n_long, n_mid, n_short, n_long, n_mid], 1.5).unwrap();
    assert_eq!(both.violations, vec![n_long, n_mid]);

    // Error handling: empty group, unknown net, negative tolerance, NaN/Inf tolerance.
    assert!(matches!(
        check_length_match(&board, &[], 1.0),
        Err(EdaError::InvalidInput { .. })
    ));
    let unknown = NetId(999_999);
    assert!(matches!(
        check_length_match(&board, &[n_short, unknown], 1.0),
        Err(EdaError::InvalidInput { .. })
    ));
    assert!(matches!(
        check_length_match(&board, &[n_short, n_long], -0.1),
        Err(EdaError::InvalidInput { .. })
    ));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            check_length_match(&board, &[n_short, n_long], bad),
            Err(EdaError::NonFinite { .. })
        ));
    }
}

#[test]
fn check_trace_currents_flags_only_undersized_traces_with_accurate_indices() {
    let (mut board, ids) = build_named_nets_board(&["PWR_OK", "PWR_THIN", "SIG_UNLISTED"]);
    let n_ok = ids["PWR_OK"];
    let n_thin = ids["PWR_THIN"];
    let n_sig = ids["SIG_UNLISTED"];

    let stackup = Stackup::new([1.0, 1.0], 0.2, 4.5).unwrap();
    let max_rise_c = 10.0;
    let target_current_a = 1.5;
    let req_width_mm = ipc2221_min_width_mm(target_current_a, 1.0, max_rise_c, true).unwrap();

    // Index 0: unlisted signal net (must be ignored).
    board.traces.push(TraceSegment {
        net_id: n_sig,
        layer: Layer::TopCopper,
        start: [0.0, 0.0],
        end: [5.0, 0.0],
        width_mm: 0.1,
    });
    // Index 1: wide power trace above required width (must pass).
    board.traces.push(TraceSegment {
        net_id: n_ok,
        layer: Layer::TopCopper,
        start: [0.0, 2.0],
        end: [10.0, 2.0],
        width_mm: req_width_mm + 0.2,
    });
    // Index 2: narrow power trace on BottomCopper below required width (must fail).
    board.traces.push(TraceSegment {
        net_id: n_thin,
        layer: Layer::BottomCopper,
        start: [0.0, 4.0],
        end: [10.0, 4.0],
        width_mm: 0.2,
    });

    let mut currents = BTreeMap::new();
    currents.insert(n_ok, target_current_a);
    currents.insert(n_thin, target_current_a);

    let violations: Vec<CurrentViolation> =
        check_trace_currents(&board, &stackup, &currents, max_rise_c);
    assert_eq!(violations.len(), 1);
    let v = violations[0];
    assert_eq!(v.trace_index, 2);
    assert_eq!(v.net, n_thin);
    assert!((v.width_mm - 0.2).abs() < 1e-12);
    assert!((v.required_width_mm - req_width_mm).abs() < 1e-9);
    assert!(v.required_width_mm > v.width_mm);

    // Invalid stackup or max_rise_c yields an empty list instead of panicking.
    let bad_stackup = Stackup {
        copper_oz: [0.1, 1.0],
        dielectric_thickness_mm: 0.2,
        er: 4.5,
    };
    assert!(check_trace_currents(&board, &bad_stackup, &currents, max_rise_c).is_empty());
    assert!(check_trace_currents(&board, &stackup, &currents, 0.0).is_empty());
    assert!(check_trace_currents(&board, &stackup, &currents, f64::NAN).is_empty());

    // Invalid per-net currents are skipped without affecting valid entries.
    currents.insert(n_sig, f64::NAN);
    let violations_with_nan = check_trace_currents(&board, &stackup, &currents, max_rise_c);
    assert_eq!(violations_with_nan, violations);
}

#[test]
fn trace_impedance_report_returns_matching_z0_and_omits_out_of_range_traces() {
    let (mut board, ids) = build_named_nets_board(&["S1", "S2"]);
    let n1 = ids["S1"];
    let n2 = ids["S2"];
    let stackup = Stackup::new([1.0, 2.0], 0.2, 4.5).unwrap();

    // Index 0: valid on TopCopper (w=0.3, h=0.2 => w/h=1.5, 1 oz).
    board.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [0.0, 0.0],
        end: [10.0, 0.0],
        width_mm: 0.3,
    });
    // Index 1: out of range (w=0.5, h=0.2 => w/h=2.5 >= 2.0), must be omitted.
    board.traces.push(TraceSegment {
        net_id: n1,
        layer: Layer::TopCopper,
        start: [10.0, 0.0],
        end: [20.0, 0.0],
        width_mm: 0.5,
    });
    // Index 2: valid on BottomCopper (w=0.25, h=0.2 => w/h=1.25, 2 oz).
    board.traces.push(TraceSegment {
        net_id: n2,
        layer: Layer::BottomCopper,
        start: [0.0, 5.0],
        end: [10.0, 5.0],
        width_mm: 0.25,
    });

    let report = trace_impedance_report(&board, &stackup);
    assert_eq!(report.len(), 2);

    let expected_top = microstrip_z0_ohms(0.3, 0.2, 0.035, 4.5).unwrap();
    let expected_bot = microstrip_z0_ohms(0.25, 0.2, 0.070, 4.5).unwrap();

    assert_eq!(report[0].0, 0);
    assert!((report[0].1 - expected_top).abs() < 1e-9);
    assert_eq!(report[1].0, 2);
    assert!((report[1].1 - expected_bot).abs() < 1e-9);

    let bad_stackup = Stackup {
        copper_oz: [1.0, 1.0],
        dielectric_thickness_mm: -0.2,
        er: 4.5,
    };
    assert!(trace_impedance_report(&board, &bad_stackup).is_empty());
}

#[test]
fn signal_integrity_runs_cleanly_on_acceptance_e2e_routed_board() {
    let mut board = build_acceptance_e2e_board();
    let summary = route_board(&mut board, &RouterOptions::default())
        .expect("acceptance_e2e routing should succeed");
    assert_eq!(summary.routed_nets, 6);
    assert!(summary.trace_segment_count > 0);

    let lengths = net_length_report(&board);
    assert_eq!(lengths.len(), 6);

    let mut total_routed_mm = 0.0;
    let mut total_segments = 0usize;
    let mut total_vias = 0usize;
    for nl in lengths.values() {
        assert!(nl.routed_mm > 0.0);
        assert!(nl.segments > 0);
        assert!(
            (nl.per_layer_mm[Layer::TopCopper.index()]
                + nl.per_layer_mm[Layer::BottomCopper.index()]
                - nl.routed_mm)
                .abs()
                < 1e-9
        );
        total_routed_mm += nl.routed_mm;
        total_segments += nl.segments;
        total_vias += nl.vias;
    }
    assert_eq!(total_segments, board.traces.len());
    assert_eq!(total_vias, board.vias.len());
    assert!((total_routed_mm - summary.total_wirelength_mm).abs() < 1e-6);

    let all_nets: Vec<NetId> = board.netlist.nets.iter().map(|n| n.id).collect();
    let lm_all = check_length_match(&board, &all_nets, 0.0).unwrap();
    assert!(lm_all.longest.1 >= lm_all.shortest.1);
    assert!((lm_all.skew_mm - (lm_all.longest.1 - lm_all.shortest.1)).abs() < 1e-12);
    // Exact skew tolerance passes with zero violations.
    let lm_pass = check_length_match(&board, &all_nets, lm_all.skew_mm).unwrap();
    assert!(lm_pass.violations.is_empty());

    let stackup = Stackup::new([1.0, 1.0], 0.2, 4.5).unwrap();
    let imp = trace_impedance_report(&board, &stackup);
    assert_eq!(
        imp.len(),
        board.traces.len(),
        "default acceptance_e2e trace widths should sit inside IPC-2141A validity range"
    );
    for (idx, z0) in &imp {
        assert!(*idx < board.traces.len());
        assert!(z0.is_finite() && *z0 > 0.0);
    }

    // Power net check with low current passes; high current flags at least one violation.
    let vcc = board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "VCC")
        .unwrap()
        .id;
    let mut low_currents = BTreeMap::new();
    low_currents.insert(vcc, 0.1);
    assert!(check_trace_currents(&board, &stackup, &low_currents, 10.0).is_empty());

    let mut high_currents = BTreeMap::new();
    high_currents.insert(vcc, 5.0);
    let high_violations = check_trace_currents(&board, &stackup, &high_currents, 10.0);
    assert!(!high_violations.is_empty());
    assert!(high_violations.iter().all(|v| v.net == vcc));
}
