use eda_pcb::{
    CompositeSide, CopperZone, DesignRules, EdaError, FabPackage, FabPackageOptions,
    FootprintPlacement, KeepoutZone, Layer, MountingHole, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, RouterOptions, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    VisualDefectKind, VisualVerifyOptions, compile_netlist, enforce_drc,
    enforce_visual_verification, export_fab_package, route_board, run_erc,
    verify_fab_package_visually,
};

fn build_poured_six_component_fab_package() -> (PcbBoard, FabPackage) {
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
    let gnd = netlist.nets.iter().find(|n| n.name == "GND").unwrap().id;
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

    route_board(&mut board, &RouterOptions::default()).unwrap();
    board
        .add_copper_zone(
            CopperZone::rectangle(gnd, Layer::BottomCopper, 0.5, 0.5, 59.5, 43.5)
                .with_clearance(0.30)
                .with_edge_clearance(0.35)
                .with_thermal_relief(0.30, 0.35),
        )
        .unwrap();
    board.pour_copper_zones().unwrap();

    let rules = DesignRules::fab_ready();
    enforce_drc(&board, &rules).unwrap();
    let pkg =
        export_fab_package(&board, Some(&sch), &rules, &FabPackageOptions::default()).unwrap();
    (board, pkg)
}

#[test]
fn visual_verifier_validates_alignment_scale_holes_outline_and_exports_rgba_ppm() {
    let (board, pkg) = build_poured_six_component_fab_package();

    // Test at both 254 DPI (10 px/mm) and 508 DPI (20 px/mm)
    for dpi in [254.0, 508.0] {
        let opts = VisualVerifyOptions {
            dpi,
            ..VisualVerifyOptions::default()
        };
        let res = enforce_visual_verification(&pkg, &opts)
            .expect("clean FabPackage should pass independent visual verifier");
        let r = &res.report;

        assert!(r.passed);
        assert!(r.defects.is_empty());
        assert!((r.board_width_mm - 60.0).abs() < 1e-4);
        assert!((r.board_height_mm - 44.0).abs() < 1e-4);
        assert_eq!(r.top_pads_checked, 16); // J1(4) + U1(6) + R1(2) + R2(2) + C1(2)
        assert_eq!(r.top_pads_aligned, 16);
        assert_eq!(r.bottom_pads_checked, 6); // J1(4) + C2(2)
        assert_eq!(r.bottom_pads_aligned, 6);
        assert_eq!(r.pad_mask_alignment_ratio, 1.0);
        assert!(r.max_pad_mask_offset_mm <= 1e-3);
        assert_eq!(r.pth_drills_checked, 4 + board.vias.len());
        assert_eq!(r.pth_drills_aligned, 4 + board.vias.len());
        assert_eq!(r.npth_drills_checked, 4);
        assert_eq!(r.drill_alignment_ratio, 1.0);
        assert!(r.max_drill_offset_mm <= 1e-3);
        assert_eq!(r.top_silk_over_pad_pixels, 0);
        assert_eq!(r.bottom_silk_over_pad_pixels, 0);
        assert_eq!(r.total_silk_over_pad_pixels, 0);
        assert_eq!(r.outside_outline_pixels, 0);
        assert!(r.bottom_copper_regions > 0);
        assert!(
            res.layers.bottom_copper.lit_pixels() > res.layers.top_copper.lit_pixels(),
            "bottom GND pour should rasterize substantially more copper pixels than top"
        );

        // Render Top & Bottom composite RGBA inspection images and validate PPM P6 encoding
        for side in [CompositeSide::Top, CompositeSide::Bottom] {
            let img = res.render_composite(side);
            assert_eq!(img.width, r.bitmap_width);
            assert_eq!(img.height, r.bitmap_height);
            assert_eq!(img.pixels.len(), img.width * img.height * 4);

            // Corner pixel (outside board outline) is dark slate background
            assert_eq!(img.pixel_at(0, 0), [24, 28, 34, 255]);
            // Verify exposed gold pads, white silkscreen, and dark drill holes are present
            let has_gold = img.pixels.as_chunks::<4>().0.contains(&[224, 186, 78, 255]);
            let has_silk = img
                .pixels
                .as_chunks::<4>()
                .0
                .contains(&[245, 245, 245, 255]);
            let has_drill = img.pixels.as_chunks::<4>().0.contains(&[12, 14, 18, 255]);
            let has_red_defect = img.pixels.as_chunks::<4>().0.contains(&[255, 36, 36, 255]);
            assert!(
                has_gold,
                "{side:?} composite should contain exposed pad gold"
            );
            assert!(
                has_silk,
                "{side:?} composite should contain white silkscreen"
            );
            assert!(
                has_drill,
                "{side:?} composite should contain dark drill holes"
            );
            assert!(
                !has_red_defect,
                "{side:?} clean composite must have 0 red defect pixels"
            );

            let ppm = img.to_ppm_p6();
            let expected_header = format!("P6\n{} {}\n255\n", img.width, img.height);
            assert!(ppm.starts_with(expected_header.as_bytes()));
            assert_eq!(
                ppm.len(),
                expected_header.len() + img.width * img.height * 3
            );
        }
    }
}

#[test]
fn visual_verifier_fails_closed_on_injected_drill_offset_half_mm() {
    let (_board, mut pkg) = build_poured_six_component_fab_package();

    // Offset J1.1 PTH drill hit (10.000, 17.500) by +0.500 mm in raw Excellon text
    assert!(
        pkg.pth_drill_excellon.contains("X10.000Y17.500"),
        "expected J1.1 drill hit at X10.000Y17.500"
    );
    pkg.pth_drill_excellon = pkg
        .pth_drill_excellon
        .replacen("X10.000Y17.500", "X10.500Y17.500", 1);

    let opts = VisualVerifyOptions::default();
    let res = verify_fab_package_visually(&pkg, &opts).unwrap();
    assert!(!res.report.passed);
    assert!(res.report.drill_alignment_ratio < 1.0);
    assert!(
        (res.report.max_drill_offset_mm - 0.5).abs() < 0.01,
        "expected ~0.5 mm measured drill offset, got {:.4}",
        res.report.max_drill_offset_mm
    );
    assert!(
        res.report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::DrillMisalignment),
        "expected DrillMisalignment defect, got {:?}",
        res.report.defects
    );
    assert!(matches!(
        enforce_visual_verification(&pkg, &opts),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn visual_verifier_fails_closed_on_missing_mask_opening() {
    let (_board, mut pkg) = build_poured_six_component_fab_package();

    // Delete J1.1's top solder mask opening flash (X10000000Y17500000D03*)
    let target = "X10000000Y17500000D03*\n";
    assert!(
        pkg.top_solder_mask_gts.contains(target),
        "expected J1.1 mask flash in GTS"
    );
    pkg.top_solder_mask_gts = pkg.top_solder_mask_gts.replacen(target, "", 1);

    let opts = VisualVerifyOptions::default();
    let res = verify_fab_package_visually(&pkg, &opts).unwrap();
    assert!(!res.report.passed);
    assert_eq!(res.report.top_pads_aligned, res.report.top_pads_checked - 1);
    assert!(res.report.pad_mask_alignment_ratio < 1.0);
    assert!(
        res.report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::MissingMaskOpening),
        "expected MissingMaskOpening defect, got {:?}",
        res.report.defects
    );
    assert!(matches!(
        enforce_visual_verification(&pkg, &opts),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn visual_verifier_fails_closed_on_injected_silk_over_pad() {
    let (_board, mut pkg) = build_poured_six_component_fab_package();

    // Inject a silkscreen stroke right across pad J1.1 at (10.0, 17.5) in raw GTO text
    pkg.top_silkscreen_gto = pkg.top_silkscreen_gto.replace(
        "M02*\n",
        "X9000000Y17500000D02*\nX11000000Y17500000D01*\nM02*\n",
    );

    let opts = VisualVerifyOptions::default();
    let res = verify_fab_package_visually(&pkg, &opts).unwrap();
    assert!(!res.report.passed);
    assert!(
        res.report.top_silk_over_pad_pixels > 0,
        "expected >0 silk-over-pad raster pixels"
    );
    assert_eq!(res.report.bottom_silk_over_pad_pixels, 0);
    assert!(
        res.report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::SilkOverPad),
        "expected SilkOverPad defect, got {:?}",
        res.report.defects
    );

    // Composite inspection image highlights silk-over-pad defect in bright red
    let top_img = res.render_composite(CompositeSide::Top);
    assert!(
        top_img
            .pixels
            .as_chunks::<4>()
            .0
            .contains(&[255, 36, 36, 255]),
        "expected bright red defect pixels on composite inspection image"
    );

    assert!(matches!(
        enforce_visual_verification(&pkg, &opts),
        Err(EdaError::RoundTripMismatch { .. })
    ));
}

#[test]
fn visual_verifier_fails_closed_on_outside_outline_open_outline_npth_hit_and_limits() {
    let (_board, pkg) = build_poured_six_component_fab_package();
    let opts = VisualVerifyOptions::default();

    // A. Copper draw extending outside the 60x44 mm board outline
    let mut out_pkg = pkg.clone();
    out_pkg.top_copper_gtl = out_pkg.top_copper_gtl.replace(
        "M02*\n",
        "D10*\nX59500000Y22000000D02*\nX60800000Y22000000D01*\nM02*\n",
    );
    let out_res = verify_fab_package_visually(&out_pkg, &opts).unwrap();
    assert!(!out_res.report.passed);
    assert!(out_res.report.outside_outline_pixels > 0);
    assert!(
        out_res
            .report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::OutsideBoardOutline)
    );

    // B. Broken/open board outline (drop one edge draw)
    let mut open_pkg = pkg.clone();
    open_pkg.board_outline_gko =
        open_pkg
            .board_outline_gko
            .replacen("X60000000Y44000000D01*\n", "", 1);
    let open_res = verify_fab_package_visually(&open_pkg, &opts).unwrap();
    assert!(!open_res.report.passed);
    assert!(
        open_res
            .report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::OpenOrInvalidOutline)
    );

    // C. Copper draw crossing NPTH mounting hole at (4.0, 4.0)
    let mut npth_pkg = pkg.clone();
    npth_pkg.top_copper_gtl = npth_pkg.top_copper_gtl.replace(
        "M02*\n",
        "D10*\nX2500000Y4000000D02*\nX5500000Y4000000D01*\nM02*\n",
    );
    let npth_res = verify_fab_package_visually(&npth_pkg, &opts).unwrap();
    assert!(!npth_res.report.passed);
    assert!(
        npth_res
            .report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::NpthCopperOverlap)
    );

    // D. Resource limit and invalid DPI guardrails
    assert!(matches!(
        verify_fab_package_visually(
            &pkg,
            &VisualVerifyOptions {
                max_pixels: 100,
                ..VisualVerifyOptions::default()
            }
        ),
        Err(EdaError::ResourceLimit { .. })
    ));
    assert!(matches!(
        verify_fab_package_visually(
            &pkg,
            &VisualVerifyOptions {
                dpi: -10.0,
                ..VisualVerifyOptions::default()
            }
        ),
        Err(EdaError::InvalidInput { .. })
    ));
}

#[test]
fn visual_verifier_parses_standalone_gerber_strings_and_writes_ppm_file() {
    use eda_pcb::{GerberLayerSet, verify_gerber_layers};

    // Completely standalone raw Gerber/Excellon strings with zero PcbBoard structs involved.
    let gtl = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
               %TA.AperFunction,ComponentPad*%\n%ADD10C,1.600000*%\n%TD*%\n\
               G01*\nD10*\nX5000000Y5000000D03*\n\
               G36*\nX1000000Y1000000D02*\nX3000000Y1000000D01*\nX3000000Y9000000D01*\nX1000000Y9000000D01*\nX1000000Y1000000D01*\nG37*\n\
               M02*\n";
    let gbl = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
               %TA.AperFunction,ComponentPad*%\n%ADD10C,1.600000*%\n%TD*%\n\
               G01*\nD10*\nX5000000Y5000000D03*\nM02*\n";
    let mask = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                %TA.AperFunction,Material*%\n%ADD10C,1.700000*%\n%TD*%\n\
                G01*\nD10*\nX5000000Y5000000D03*\nM02*\n";
    let silk = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                %TA.AperFunction,Material*%\n%ADD10C,0.150000*%\n%TD*%\n\
                G01*\nD10*\nX7500000Y2000000D02*\nX8500000Y2000000D01*\nM02*\n";
    let empty_layer = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nM02*\n";
    let outline = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                   %TA.AperFunction,Profile*%\n%ADD10C,0.100000*%\n%TD*%\n\
                   G01*\nD10*\n\
                   X0Y0D02*\nX10000000Y0D01*\n\
                   X10000000Y0D02*\nX10000000Y10000000D01*\n\
                   X10000000Y10000000D02*\nX0Y10000000D01*\n\
                   X0Y10000000D02*\nX0Y0D01*\nM02*\n";
    let pth = "M48\nMETRIC,TZ\n;TYPE=PLATED\nT01C0.800\n%\nG90\nM71\nT01\nX5.000Y5.000\nM30\n";
    let npth = "M48\nMETRIC,TZ\n;TYPE=NON_PLATED\n%\nG90\nM71\nM30\n";

    let layers = GerberLayerSet {
        top_copper: gtl,
        bottom_copper: gbl,
        top_mask: mask,
        bottom_mask: mask,
        top_silk: silk,
        bottom_silk: empty_layer,
        top_paste: empty_layer,
        bottom_paste: empty_layer,
        board_outline: outline,
        pth_drill: pth,
        npth_drill: npth,
    };

    let res = verify_gerber_layers(&layers, &VisualVerifyOptions::default()).unwrap();
    assert!(res.report.passed, "defects: {:?}", res.report.defects);
    assert!((res.report.board_width_mm - 10.0).abs() < 1e-6);
    assert!((res.report.board_height_mm - 10.0).abs() < 1e-6);
    assert_eq!(res.report.top_copper_regions, 1);
    assert_eq!(res.report.pad_mask_alignment_ratio, 1.0);
    assert_eq!(res.report.drill_alignment_ratio, 1.0);
    assert_eq!(res.report.total_silk_over_pad_pixels, 0);
    assert_eq!(res.report.outside_outline_pixels, 0);

    let img = res.render_composite(CompositeSide::Top);
    let tmp_path = std::env::temp_dir().join(format!(
        "eda_pcb_gerber_verifier_{}.ppm",
        std::process::id()
    ));
    img.write_ppm_p6(&tmp_path).unwrap();
    let on_disk = std::fs::read(&tmp_path).unwrap();
    let _ = std::fs::remove_file(&tmp_path);
    assert_eq!(on_disk, img.to_ppm_p6());
}

#[test]
fn visual_verifier_pad_to_mask_check_is_aabb_bounded_and_catches_raster_uncovered_pixels() {
    use eda_pcb::{GerberLayerSet, verify_gerber_layers};
    use std::fmt::Write as _;

    // Large 200 x 200 mm board at 254 DPI (~4.1M px per layer) with 256 component pads
    // across Circle, Rect, and Oblong shapes. With per-pad AABB raster checking this runs
    // in bounded time with zero per-pad canvas allocations.
    let mut gtl = String::from(
        "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
         %TA.AperFunction,ComponentPad*%\n\
         %ADD10C,1.400000*%\n\
         %ADD11R,1.600000X1.000000*%\n\
         %ADD12O,1.800000X1.000000*%\n\
         %TD*%\nG01*\n",
    );
    let mut gts = String::from(
        "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
         %TA.AperFunction,Material*%\n\
         %ADD10C,1.560000*%\n\
         %ADD11R,1.760000X1.160000*%\n\
         %ADD12O,1.960000X1.160000*%\n\
         %ADD20C,1.000000*%\n\
         %TD*%\nG01*\n",
    );

    let mut pad_count = 0usize;
    for row in 0..16usize {
        for col in 0..16usize {
            let x_um = (10 + col * 12) * 1_000_000;
            let y_um = (10 + row * 12) * 1_000_000;
            let d_code = 10 + (pad_count % 3);
            let _ = writeln!(gtl, "D{d_code}*\nX{x_um}Y{y_um}D03*");
            let _ = writeln!(gts, "D{d_code}*\nX{x_um}Y{y_um}D03*");
            pad_count += 1;
        }
    }
    gtl.push_str("M02*\n");
    let mut gts_clean = gts.clone();
    gts_clean.push_str("M02*\n");

    let empty = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nM02*\n";
    let outline = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                   %TA.AperFunction,Profile*%\n%ADD10C,0.100000*%\n%TD*%\n\
                   G01*\nD10*\n\
                   X0Y0D02*\nX200000000Y0D01*\n\
                   X200000000Y0D02*\nX200000000Y200000000D01*\n\
                   X200000000Y200000000D02*\nX0Y200000000D01*\n\
                   X0Y200000000D02*\nX0Y0D01*\nM02*\n";
    let drill = "M48\nMETRIC,TZ\n%\nG90\nM71\nM30\n";

    let clean_layers = GerberLayerSet {
        top_copper: &gtl,
        bottom_copper: empty,
        top_mask: &gts_clean,
        bottom_mask: empty,
        top_silk: empty,
        bottom_silk: empty,
        top_paste: empty,
        bottom_paste: empty,
        board_outline: outline,
        pth_drill: drill,
        npth_drill: drill,
    };
    let clean = verify_gerber_layers(&clean_layers, &VisualVerifyOptions::default()).unwrap();
    assert!(clean.report.passed, "defects: {:?}", clean.report.defects);
    assert_eq!(clean.report.top_pads_checked, 256);
    assert_eq!(clean.report.top_pads_aligned, 256);
    assert_eq!(clean.report.pad_mask_alignment_ratio, 1.0);

    // Inject a clear-polarity (%LPC*%) flash inside pad #0 at (10, 10) on the solder mask.
    // The dark mask flash still geometrically covers the pad, so only the AABB raster check
    // catches the uncovered pixels inside pad #0.
    let mut gts_cleared = gts;
    gts_cleared.push_str("%LPC*%\nD20*\nX10000000Y10000000D03*\nM02*\n");
    let bad_layers = GerberLayerSet {
        top_mask: &gts_cleared,
        ..clean_layers
    };
    let bad = verify_gerber_layers(&bad_layers, &VisualVerifyOptions::default()).unwrap();
    assert!(!bad.report.passed);
    assert_eq!(bad.report.top_pads_aligned, 255);
    assert!(
        bad.report
            .defects
            .iter()
            .any(|d| d.kind == VisualDefectKind::MaskUndersized),
        "expected MaskUndersized from AABB raster check, got {:?}",
        bad.report.defects
    );
}

#[test]
fn visual_verifier_rejects_non_finite_excellon_and_unsupported_extended_commands() {
    use eda_pcb::{GerberLayerSet, verify_gerber_layers};

    let base_gtl = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                    %TO.N,GND*%\n\
                    %TA.AperFunction,ComponentPad*%\n%ADD10C,1.600000*%\n%TD*%\n\
                    G01*\nD10*\nX5000000Y5000000D03*\nM02*\n";
    let base_mask = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                     %TA.AperFunction,Material*%\n%ADD10C,1.700000*%\n%TD*%\n\
                     G01*\nD10*\nX5000000Y5000000D03*\nM02*\n";
    let empty = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\nG01*\nM02*\n";
    let outline = "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                   %TA.AperFunction,Profile*%\n%ADD10C,0.100000*%\n%TD*%\n\
                   G01*\nD10*\n\
                   X0Y0D02*\nX10000000Y0D01*\n\
                   X10000000Y0D02*\nX10000000Y10000000D01*\n\
                   X10000000Y10000000D02*\nX0Y10000000D01*\n\
                   X0Y10000000D02*\nX0Y0D01*\nM02*\n";
    let pth_ok = "M48\nMETRIC,TZ\nT01C0.800\n%\nG90\nM71\nT01\nX5.000Y5.000\nM30\n";
    let npth_ok = "M48\nMETRIC,TZ\n%\nG90\nM71\nM30\n";

    let base = GerberLayerSet {
        top_copper: base_gtl,
        bottom_copper: base_gtl,
        top_mask: base_mask,
        bottom_mask: base_mask,
        top_silk: empty,
        bottom_silk: empty,
        top_paste: empty,
        bottom_paste: empty,
        board_outline: outline,
        pth_drill: pth_ok,
        npth_drill: npth_ok,
    };

    // Valid %TO.*% object attribute is accepted cleanly.
    let ok = verify_gerber_layers(&base, &VisualVerifyOptions::default()).unwrap();
    assert!(ok.report.passed, "defects: {:?}", ok.report.defects);

    // Non-finite Excellon coordinates (NaN, inf, -inf) must fail closed in parser.
    for bad_hit in ["XNaNY5.000", "X5.000YNaN", "XinfY5.000", "X5.000Y-inf"] {
        let pth_bad = format!("M48\nMETRIC,TZ\nT01C0.800\n%\nG90\nM71\nT01\n{bad_hit}\nM30\n");
        let layers = GerberLayerSet {
            pth_drill: &pth_bad,
            ..base
        };
        assert!(
            matches!(
                verify_gerber_layers(&layers, &VisualVerifyOptions::default()),
                Err(EdaError::ExcellonFormat { .. })
            ),
            "expected ExcellonFormat error for `{bad_hit}`"
        );
    }

    // Unsupported Gerber extended commands must fail closed rather than silently under-render.
    for bad_ext in [
        "%SRX2Y2I1.0J1.0*%",
        "%LMX*%",
        "%LR90*%",
        "%LS2.0*%",
        "%AMMACRO*1,1,1.0,0,0*%",
        "%AB10*%",
    ] {
        let bad_gtl = format!(
            "%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n{bad_ext}\n%ADD10C,1.600000*%\nG01*\nD10*\nX5000000Y5000000D03*\nM02*\n"
        );
        let layers = GerberLayerSet {
            top_copper: &bad_gtl,
            ..base
        };
        assert!(
            matches!(
                verify_gerber_layers(&layers, &VisualVerifyOptions::default()),
                Err(EdaError::GerberFormat { .. })
            ),
            "expected GerberFormat error for unsupported extended command `{bad_ext}`"
        );
    }
}
