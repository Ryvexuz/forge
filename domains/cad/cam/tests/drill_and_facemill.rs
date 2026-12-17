use cam::{
    BackplotConfig, CamError, ContourSide, CuttingParams, DrillCycle, DrillHole, DrillRetractMode,
    Operation, PocketStrategy, Polygon2D, StockSpec, ToolMove, ToolSpec, export_gcode_rs274,
    generate_toolpath, parse_gcode_rs274, simulate_and_verify_gcode,
};

fn std_stock() -> StockSpec {
    StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0).unwrap()
}

fn std_tool() -> ToolSpec {
    ToolSpec::new(1, 6.0, 25.0).unwrap()
}

fn std_params() -> CuttingParams {
    CuttingParams {
        stepover_mm: 2.5,
        stepdown_mm: 2.0,
        safe_z_mm: 5.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12000,
        lead_in_radius_mm: 1.0,
    }
}

#[test]
fn face_mill_generates_raster_gcode_and_passes_backplot() {
    let stock = std_stock();
    let tool = std_tool();
    let params = std_params();
    let cfg = BackplotConfig::default();

    let ops = vec![Operation::FaceMill {
        boundary: Polygon2D::rect(10.0, 10.0, 90.0, 70.0).unwrap(),
        z_top: 0.0,
        z_bottom: -3.0,
    }];

    let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let nc = export_gcode_rs274(&tp).unwrap();
    let parsed = parse_gcode_rs274(&nc).unwrap();
    assert!(parsed.metric_mm && parsed.absolute_mode && parsed.has_program_end);
    assert!(
        parsed
            .moves
            .iter()
            .filter(|m| matches!(m, ToolMove::Linear { .. }))
            .count()
            >= 20
    );

    let report = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);
    assert!((report.max_cut_depth_mm - 3.0).abs() <= cfg.gouge_tol_mm);
    // 86 mm x 66 mm x 3 mm ≈ 17_028 mm³ (with rounded corners slightly less).
    assert!(report.removed_volume_mm3 > 14_000.0);
}

#[test]
fn drill_g81_standard_and_g83_peck_round_trip_and_backplot() {
    let stock = std_stock();
    let tool = std_tool();
    let params = std_params();
    let cfg = BackplotConfig::default();

    let holes = vec![
        DrillHole::with_diameter(20.0, 20.0, 6.0),
        DrillHole::with_diameter(80.0, 20.0, 6.0),
        DrillHole::with_diameter(80.0, 60.0, 6.0),
        DrillHole::with_diameter(20.0, 60.0, 6.0),
    ];

    // 1. G81 standard drilling cycle + G80 cancel.
    let ops_g81 = vec![Operation::Drill {
        holes: holes.clone(),
        cycle: DrillCycle::Standard,
        z_top: 0.0,
        z_bottom: -8.0,
        retract_z: 2.0,
    }];
    let tp_g81 = generate_toolpath(&stock, &tool, &params, &ops_g81).unwrap();
    let nc_g81 = export_gcode_rs274(&tp_g81).unwrap();
    assert!(nc_g81.contains("G81"), "expected G81 in:\n{nc_g81}");
    assert!(nc_g81.contains("G80"), "expected G80 in:\n{nc_g81}");
    assert!(nc_g81.contains("R2.00000"));
    assert!(nc_g81.contains("Z-8.00000"));

    let parsed_g81 = parse_gcode_rs274(&nc_g81).unwrap();
    let drill_g81_count = parsed_g81
        .moves
        .iter()
        .filter(|m| {
            matches!(
                m,
                ToolMove::DrillStandard {
                    retract_mode: DrillRetractMode::InitialLevel,
                    ..
                }
            )
        })
        .count();
    assert_eq!(drill_g81_count, 4);
    assert!(
        parsed_g81
            .moves
            .iter()
            .any(|m| matches!(m, ToolMove::CycleCancel))
    );

    let rep_g81 = simulate_and_verify_gcode(&nc_g81, &stock, &tool, &ops_g81, &cfg).unwrap();
    assert_eq!(rep_g81.gouge_count, 0);
    assert_eq!(rep_g81.rapid_crash_count, 0);
    assert!((rep_g81.max_cut_depth_mm - 8.0).abs() <= cfg.gouge_tol_mm);
    // 4 holes * pi * 3^2 * 8 ≈ 904.8 mm³.
    assert!(
        (rep_g81.removed_volume_mm3 - 904.8).abs() < 80.0,
        "unexpected G81 removed volume: {}",
        rep_g81.removed_volume_mm3
    );

    // 2. G83 peck drilling cycle + Q + G80 cancel.
    let ops_g83 = vec![Operation::Drill {
        holes,
        cycle: DrillCycle::Peck { peck_depth_mm: 3.0 },
        z_top: 0.0,
        z_bottom: -12.0,
        retract_z: 2.0,
    }];
    let tp_g83 = generate_toolpath(&stock, &tool, &params, &ops_g83).unwrap();
    let nc_g83 = export_gcode_rs274(&tp_g83).unwrap();
    assert!(nc_g83.contains("G83"), "expected G83 in:\n{nc_g83}");
    assert!(nc_g83.contains("Q3.00000"), "expected Q3 in:\n{nc_g83}");
    assert!(nc_g83.contains("G80"), "expected G80 in:\n{nc_g83}");

    let parsed_g83 = parse_gcode_rs274(&nc_g83).unwrap();
    let drill_g83_count = parsed_g83
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::DrillPeck { peck_q, .. } if (*peck_q - 3.0).abs() < 1e-6))
        .count();
    assert_eq!(drill_g83_count, 4);

    let rep_g83 = simulate_and_verify_gcode(&nc_g83, &stock, &tool, &ops_g83, &cfg).unwrap();
    assert_eq!(rep_g83.gouge_count, 0);
    assert_eq!(rep_g83.rapid_crash_count, 0);
    assert!((rep_g83.max_cut_depth_mm - 12.0).abs() <= cfg.gouge_tol_mm);
    // Peck drill performs multiple cut strokes per hole (4 holes * >=4 pecks).
    assert!(rep_g83.cut_move_count >= 16);
}

#[test]
fn combined_face_drill_pocket_contour_program_passes_backplot() {
    let stock = StockSpec::new(0.0, 120.0, 0.0, 90.0, 2.0, -15.0).unwrap();
    let tool = std_tool();
    let params = CuttingParams {
        safe_z_mm: 7.0,
        ..std_params()
    };
    let cfg = BackplotConfig::default();

    let ops = vec![
        Operation::FaceMill {
            boundary: Polygon2D::rect(0.0, 0.0, 120.0, 90.0).unwrap(),
            z_top: 2.0,
            z_bottom: 0.0,
        },
        Operation::Pocket2D {
            boundary: Polygon2D::rect(40.0, 25.0, 80.0, 65.0).unwrap(),
            islands: vec![],
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -6.0,
        },
        Operation::Drill {
            holes: vec![
                DrillHole::with_diameter(22.0, 22.0, 6.0),
                DrillHole::with_diameter(98.0, 22.0, 6.0),
                DrillHole::with_diameter(98.0, 68.0, 6.0),
                DrillHole::with_diameter(22.0, 68.0, 6.0),
            ],
            cycle: DrillCycle::Peck { peck_depth_mm: 3.0 },
            z_top: 0.0,
            z_bottom: -10.0,
            retract_z: 4.0,
        },
        Operation::Contour2D {
            profile: Polygon2D::rect(12.0, 12.0, 108.0, 78.0).unwrap(),
            side: ContourSide::Outer,
            z_top: 0.0,
            z_bottom: -10.0,
        },
    ];

    let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let nc = export_gcode_rs274(&tp).unwrap();
    assert!(nc.contains("G83"));
    assert!(nc.contains("G80"));

    let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
    assert_eq!(rep.gouge_count, 0);
    assert_eq!(rep.rapid_crash_count, 0);
    assert!((rep.max_cut_depth_mm - 12.0).abs() <= cfg.gouge_tol_mm);
}

#[test]
fn drill_and_facemill_negative_controls_detect_errors_gouges_and_rapid_crashes() {
    let stock = std_stock();
    let tool = std_tool();
    let params = std_params();
    let cfg = BackplotConfig::default();

    // Tool larger than hole diameter -> ImpossibleToolGeometry
    let bad_hole = vec![Operation::Drill {
        holes: vec![DrillHole::with_diameter(30.0, 30.0, 4.0)],
        cycle: DrillCycle::Standard,
        z_top: 0.0,
        z_bottom: -5.0,
        retract_z: 2.0,
    }];
    assert!(matches!(
        generate_toolpath(&stock, &tool, &params, &bad_hole),
        Err(CamError::ImpossibleToolGeometry { .. })
    ));

    // Invalid G83 missing Q -> GcodeFormat
    let missing_q =
        "G21\nG90\nM03 S12000\nG00 X20 Y20 Z5\nG83 X20 Y20 Z-10 R2 F200\nG80\nM05\nM30\n";
    assert!(matches!(
        parse_gcode_rs274(missing_q),
        Err(CamError::GcodeFormat { .. })
    ));

    // Drill gouge (drilling at wrong XY outside allowed hole keepout)
    let drill_ops = vec![Operation::Drill {
        holes: vec![DrillHole::with_diameter(20.0, 20.0, 6.0)],
        cycle: DrillCycle::Standard,
        z_top: 0.0,
        z_bottom: -8.0,
        retract_z: 2.0,
    }];
    let wrong_xy_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X50.0 Y50.0 Z5.0
G98 G81 X50.0 Y50.0 Z-8.0 R2.0 F200.0
G80
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(wrong_xy_nc, &stock, &tool, &drill_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // Drill rapid crash: G99 with R=-1.0 below uncut stock top -> RapidCrashDetected
    let rapid_crash_drill_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X20.0 Y20.0 Z5.0
G99 G81 X20.0 Y20.0 Z-8.0 R-1.0 F200.0
G80
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(rapid_crash_drill_nc, &stock, &tool, &drill_ops, &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // FaceMill over-depth gouge -> GougeDetected
    let face_ops = vec![Operation::FaceMill {
        boundary: Polygon2D::rect(10.0, 10.0, 90.0, 70.0).unwrap(),
        z_top: 0.0,
        z_bottom: -2.0,
    }];
    let face_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X10.0 Y10.0 Z5.0
G01 X10.0 Y10.0 Z-2.5 F200.0
G01 X90.0 Y10.0 Z-2.5 F600.0
G00 X90.0 Y10.0 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(face_gouge_nc, &stock, &tool, &face_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));
}
