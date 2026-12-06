use cam::{
    BackplotConfig, CamError, ContourSide, CuttingParams, Operation, PocketStrategy, Polygon2D,
    StockSpec, ToolMove, ToolSpec, export_gcode_rs274, generate_toolpath, parse_gcode_rs274,
    simulate_and_verify_gcode,
};

fn stock_120x100() -> StockSpec {
    StockSpec::new(0.0, 120.0, 0.0, 100.0, 0.0, -25.0).unwrap()
}

fn tool_6mm() -> ToolSpec {
    ToolSpec::new(1, 6.0, 25.0).unwrap()
}

fn params_default() -> CuttingParams {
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
fn non_convex_l_c_u_polygons_inward_outward_pinch_and_miter_bevel() {
    // 1. L-shape inward and outward offsets
    let l_poly = Polygon2D::new(vec![
        [0.0, 0.0],
        [40.0, 0.0],
        [40.0, 14.0],
        [14.0, 14.0],
        [14.0, 40.0],
        [0.0, 40.0],
    ])
    .unwrap();
    let l_in = l_poly.offset(-3.0).unwrap();
    assert_eq!(l_in.len(), 1);
    assert!(l_in[0].signed_area() > 0.0 && l_in[0].signed_area() < l_poly.signed_area());
    let l_out = l_poly.offset(3.0).unwrap();
    assert_eq!(l_out.len(), 1);
    assert!(l_out[0].signed_area() > l_poly.signed_area());

    // 2. C-shape: inward offset splits/shrinks, outward offset pinches mouth shut cleanly
    let c_poly = Polygon2D::new(vec![
        [0.0, 0.0],
        [24.0, 0.0],
        [24.0, 8.0],
        [8.0, 8.0],
        [8.0, 14.0],
        [24.0, 14.0],
        [24.0, 22.0],
        [0.0, 22.0],
    ])
    .unwrap();
    let c_in = c_poly.offset(-2.5).unwrap();
    assert_eq!(c_in.len(), 1);
    assert!(c_in[0].signed_area() > 0.0);
    let c_out_pinch = c_poly.offset(4.0).unwrap();
    assert_eq!(c_out_pinch.len(), 1);
    assert!(c_out_pinch[0].signed_area() > c_poly.signed_area());

    // 3. U-slot with exact pinch-point bridge (bridge width = 4.0 mm, delta = -2.0 mm)
    let u_pinch = Polygon2D::new(vec![
        [0.0, 0.0],
        [24.0, 0.0],
        [24.0, 20.0],
        [14.0, 20.0],
        [14.0, 4.0],
        [10.0, 4.0],
        [10.0, 20.0],
        [0.0, 20.0],
    ])
    .unwrap();
    let u_split = u_pinch.offset(-2.0).unwrap();
    assert_eq!(u_split.len(), 2, "exact 2*delta base must split cleanly into 2 simple polygons");
    for p in &u_split {
        assert!(p.signed_area() > 0.0);
    }

    // 4. Acute reflex miter bevel clipping under inward offset
    let sharp_notch = Polygon2D::new(vec![
        [0.0, 0.0],
        [40.0, 0.0],
        [40.0, 30.0],
        [21.0, 30.0],
        [20.0, 8.0],
        [19.0, 30.0],
        [0.0, 30.0],
    ])
    .unwrap();
    let notch_in = sharp_notch.offset(-2.0).unwrap();
    assert!(!notch_in.is_empty());
    for p in &notch_in {
        let (bmin, bmax) = p.bounds();
        assert!(bmin[0] >= 0.0 && bmax[0] <= 40.0 && bmin[1] >= 0.0 && bmax[1] <= 30.0);
    }
}

#[test]
fn pocket_narrow_channels_above_and_below_tool_diameter_with_multiple_islands() {
    let stock = stock_120x100();
    let tool = tool_6mm();
    let params = params_default();
    let cfg = BackplotConfig::default();

    // Non-convex C-shaped pocket [10..110, 10..90] with notch on right
    let boundary = Polygon2D::new(vec![
        [10.0, 10.0],
        [110.0, 10.0],
        [110.0, 35.0],
        [85.0, 35.0],
        [85.0, 65.0],
        [110.0, 65.0],
        [110.0, 90.0],
        [10.0, 90.0],
    ])
    .unwrap();

    // Case A: Island leaves a 5.9 mm (< 6.0 mm tool diameter) channel to boundary -> ImpossibleToolGeometry
    let isl_too_close_to_wall = Polygon2D::rect(15.9, 22.0, 30.0, 42.0).unwrap();
    for strategy in [PocketStrategy::OffsetContour, PocketStrategy::ZigZag] {
        let res = generate_toolpath(
            &stock,
            &tool,
            &params,
            &[Operation::Pocket2D {
                boundary: boundary.clone(),
                islands: vec![isl_too_close_to_wall.clone()],
                strategy,
                z_top: 0.0,
                z_bottom: -4.0,
            }],
        );
        assert!(
            matches!(res, Err(CamError::ImpossibleToolGeometry { .. })),
            "5.9mm island-to-wall channel must fail for {strategy:?}"
        );
    }

    // Case B: Two islands separated by 5.9 mm (< 6.0 mm) -> ImpossibleToolGeometry
    let isl_a = Polygon2D::rect(20.0, 22.0, 36.0, 78.0).unwrap();
    let isl_b_close = Polygon2D::rect(41.9, 22.0, 58.0, 78.0).unwrap();
    let res_close_islands = generate_toolpath(
        &stock,
        &tool,
        &params,
        &[Operation::Pocket2D {
            boundary: boundary.clone(),
            islands: vec![isl_a.clone(), isl_b_close],
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -4.0,
        }],
    );
    assert!(matches!(
        res_close_islands,
        Err(CamError::ImpossibleToolGeometry { .. })
    ));

    // Case C: Narrow channels JUST ABOVE tool diameter (6.2 mm between wall and island, 6.2 mm between two islands)
    let isl_1 = Polygon2D::rect(16.2, 22.0, 32.0, 78.0).unwrap();
    let isl_2 = Polygon2D::rect(38.2, 22.0, 56.0, 78.0).unwrap();
    for strategy in [PocketStrategy::OffsetContour, PocketStrategy::ZigZag] {
        let ops = vec![Operation::Pocket2D {
            boundary: boundary.clone(),
            islands: vec![isl_1.clone(), isl_2.clone()],
            strategy,
            z_top: 0.0,
            z_bottom: -5.0,
        }];
        let tp = generate_toolpath(&stock, &tool, &params, &ops)
            .unwrap_or_else(|e| panic!("6.2mm navigable channel failed for {strategy:?}: {e}"));
        if strategy == PocketStrategy::OffsetContour {
            assert!(
                tp.moves
                    .iter()
                    .any(|m| matches!(m, ToolMove::ArcCw { .. } | ToolMove::ArcCcw { .. })),
                "expected arc lead-in/out in OffsetContour pocket"
            );
        }
        let nc = export_gcode_rs274(&tp).unwrap();
        let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg)
            .unwrap_or_else(|e| panic!("backplot failed for {strategy:?} with 6.2mm channels: {e}"));
        assert_eq!(rep.gouge_count, 0);
        assert_eq!(rep.rapid_crash_count, 0);
        assert!((rep.max_cut_depth_mm - 5.0).abs() <= cfg.gouge_tol_mm);
    }
}

#[test]
fn deep_multi_stepdown_contours_outer_and_inner_with_arc_lead_ins() {
    let stock = stock_120x100();
    let tool = tool_6mm();
    let params = params_default();
    let cfg = BackplotConfig::default();

    // Non-convex L-shape Outer contour down to z = -9.0 (5 stepdowns: -2, -4, -6, -8, -9)
    let l_outer = Polygon2D::new(vec![
        [15.0, 15.0],
        [105.0, 15.0],
        [105.0, 48.0],
        [58.0, 48.0],
        [58.0, 85.0],
        [15.0, 85.0],
    ])
    .unwrap();
    let outer_ops = vec![Operation::Contour2D {
        profile: l_outer,
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -9.0,
    }];
    let tp_outer = generate_toolpath(&stock, &tool, &params, &outer_ops).unwrap();
    let nc_outer = export_gcode_rs274(&tp_outer).unwrap();
    let parsed_outer = parse_gcode_rs274(&nc_outer).unwrap();
    let has_z_9 = parsed_outer.moves.iter().any(|m| match *m {
        ToolMove::Linear { z, .. } => (z + 9.0).abs() < 1e-6,
        _ => false,
    });
    assert!(has_z_9, "must reach exact final stepdown z=-9.0");
    let rep_outer =
        simulate_and_verify_gcode(&nc_outer, &stock, &tool, &outer_ops, &cfg).unwrap();
    assert_eq!(rep_outer.gouge_count, 0);
    assert_eq!(rep_outer.rapid_crash_count, 0);
    assert!((rep_outer.max_cut_depth_mm - 9.0).abs() <= cfg.gouge_tol_mm);

    // Non-convex U-slot Inner contour down to z = -7.0 with arc lead-in/lead-out transitions
    let u_inner = Polygon2D::new(vec![
        [20.0, 20.0],
        [95.0, 20.0],
        [95.0, 80.0],
        [70.0, 80.0],
        [70.0, 45.0],
        [45.0, 45.0],
        [45.0, 80.0],
        [20.0, 80.0],
    ])
    .unwrap();
    let inner_ops = vec![Operation::Contour2D {
        profile: u_inner,
        side: ContourSide::Inner,
        z_top: 0.0,
        z_bottom: -7.0,
    }];
    let tp_inner = generate_toolpath(&stock, &tool, &params, &inner_ops).unwrap();
    assert!(
        tp_inner
            .moves
            .iter()
            .any(|m| matches!(m, ToolMove::ArcCcw { .. })),
        "Inner contour must emit G03 ArcCcw lead-in/lead-out"
    );
    let nc_inner = export_gcode_rs274(&tp_inner).unwrap();
    let rep_inner =
        simulate_and_verify_gcode(&nc_inner, &stock, &tool, &inner_ops, &cfg).unwrap();
    assert_eq!(rep_inner.gouge_count, 0);
    assert_eq!(rep_inner.rapid_crash_count, 0);
    assert!((rep_inner.max_cut_depth_mm - 7.0).abs() <= cfg.gouge_tol_mm);
}

#[test]
fn adversarial_subtle_gouges_rapid_crashes_and_bad_arcs() {
    let stock = stock_120x100();
    let tool = tool_6mm(); // r = 3.0 mm
    let cfg = BackplotConfig::default(); // cell_mm = 0.25, gouge_tol_mm = 0.05

    let pocket_ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 100.0, 80.0).unwrap(),
        islands: vec![Polygon2D::rect(50.0, 40.0, 70.0, 60.0).unwrap()],
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    // 1. Subtle floor gouge just beyond gouge_tol_mm (-4.06 mm < -4.0 - 0.05) -> GougeDetected
    let floor_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G01 Z-4.06 F200.0
G01 X40.0 Y30.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(floor_gouge_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 2. Subtle island wall gouge: island is [50..70] x [40..60].
    // With cell_mm = 0.25, first cell center inside island is x = 50.125.
    // Tool center at x = 47.20 reaches x = 50.20 (0.20 mm into island, well past 50.125 + xy_tol) -> GougeDetected.
    // Also probe a 0.06 mm wall gouge at finer resolution (cell_mm = 0.05, gouge_tol_mm = 0.05).
    let island_wall_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X47.20 Y50.0 Z5.0
G01 Z-2.0 F200.0
G01 X47.20 Y55.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(island_wall_gouge_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    let fine_stock = StockSpec::new(0.0, 40.0, 0.0, 40.0, 0.0, -10.0).unwrap();
    let fine_ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(5.0, 5.0, 35.0, 35.0).unwrap(),
        islands: vec![Polygon2D::rect(20.0, 15.0, 28.0, 25.0).unwrap()],
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -4.0,
    }];
    let fine_cfg = BackplotConfig {
        cell_mm: 0.05,
        gouge_tol_mm: 0.05,
    };
    let subtle_island_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X17.06 Y20.0 Z5.0
G01 Z-2.0 F200.0
G01 X17.06 Y22.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(subtle_island_gouge_nc, &fine_stock, &tool, &fine_ops, &fine_cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 3. Subtle outer wall gouge: pocket ends at x = 100.0. Tool center at x = 97.20 -> reaches x = 100.20 -> GougeDetected
    let outer_wall_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X97.20 Y30.0 Z5.0
G01 Z-2.0 F200.0
G01 X97.20 Y35.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(outer_wall_gouge_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 3b. Mid-arc gouge into island while arc endpoints are safe (G03 CCW sweeps +X into [50..70] island)
    let arc_island_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X45.0 Y35.0 Z5.0
G01 Z-2.0 F200.0
G03 X45.0 Y65.0 Z-2.0 I0.0 J15.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(arc_island_gouge_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 4. Lateral G00 rapid crash at stock.top_z - 0.1 (-0.1) -> RapidCrashDetected
    let lateral_rapid_crash_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G00 X40.0 Y30.0 Z-0.1
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(lateral_rapid_crash_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // 5. Descending G00 plunge crash into uncut stock -> RapidCrashDetected
    let plunge_rapid_crash_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G00 Z-0.1
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(plunge_rapid_crash_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // 6. Bad arc center (|r_start - r_end| = 0.002 > 1e-3) -> GcodeFormat
    let bad_arc_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G01 Z-1.0 F200.0
G03 X31.0 Y31.002 Z-1.0 I1.0 J0.0 F600.0
M05
M30
%
";
    assert!(matches!(
        parse_gcode_rs274(bad_arc_nc),
        Err(CamError::GcodeFormat { .. })
    ));

    // 7. Zero lead-in radius must fall back cleanly without panicking or gouging
    let mut zero_lead_params = params_default();
    zero_lead_params.lead_in_radius_mm = 0.0;
    let tp_zero_lead = generate_toolpath(&stock, &tool, &zero_lead_params, &pocket_ops).unwrap();
    let nc_zero_lead = export_gcode_rs274(&tp_zero_lead).unwrap();
    let rep_zero_lead =
        simulate_and_verify_gcode(&nc_zero_lead, &stock, &tool, &pocket_ops, &cfg).unwrap();
    assert_eq!(rep_zero_lead.gouge_count, 0);
    assert_eq!(rep_zero_lead.rapid_crash_count, 0);

    // 8. Cut within gouge_tol_mm (-4.02 vs z_bottom = -4.00, tol = 0.05) must NOT trigger GougeDetected
    let within_tol_nc = nc_zero_lead.replace("Z-4.00000", "Z-4.02000");
    let rep_within_tol =
        simulate_and_verify_gcode(&within_tol_nc, &stock, &tool, &pocket_ops, &cfg).unwrap();
    assert_eq!(rep_within_tol.gouge_count, 0);
}

#[test]
fn dumbbell_split_pocket_and_c_shape_outer_contour_pinch_backplot() {
    let stock = stock_120x100();
    let tool = tool_6mm(); // diameter 6.0 mm
    let params = params_default();
    let cfg = BackplotConfig::default();

    // 1. Dumbbell pocket with 5.0 mm neck (< 6.0 mm tool): inward offset splits into 2 disconnected lobes.
    // Both OffsetContour and ZigZag must cut both lobes without rapid crashes or neck-wall gouges.
    let dumbbell = Polygon2D::new(vec![
        [15.0, 20.0],
        [45.0, 20.0],
        [45.0, 47.5],
        [75.0, 47.5],
        [75.0, 20.0],
        [105.0, 20.0],
        [105.0, 80.0],
        [75.0, 80.0],
        [75.0, 52.5],
        [45.0, 52.5],
        [45.0, 80.0],
        [15.0, 80.0],
    ])
    .unwrap();
    for strategy in [PocketStrategy::OffsetContour, PocketStrategy::ZigZag] {
        let ops = vec![Operation::Pocket2D {
            boundary: dumbbell.clone(),
            islands: vec![],
            strategy,
            z_top: 0.0,
            z_bottom: -4.0,
        }];
        let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
        let nc = export_gcode_rs274(&tp).unwrap();
        let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
        assert_eq!(rep.gouge_count, 0);
        assert_eq!(rep.rapid_crash_count, 0);
    }

    // 2. C-shape Outer contour whose mouth is 4.0 mm wide (< 6.0 mm tool): outward offset pinches closed cleanly
    let c_outer = Polygon2D::new(vec![
        [20.0, 20.0],
        [80.0, 20.0],
        [80.0, 48.0],
        [40.0, 48.0],
        [40.0, 52.0],
        [80.0, 52.0],
        [80.0, 80.0],
        [20.0, 80.0],
    ])
    .unwrap();
    let c_ops = vec![Operation::Contour2D {
        profile: c_outer,
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -4.0,
    }];
    let tp_c = generate_toolpath(&stock, &tool, &params, &c_ops).unwrap();
    let nc_c = export_gcode_rs274(&tp_c).unwrap();
    let rep_c = simulate_and_verify_gcode(&nc_c, &stock, &tool, &c_ops, &cfg).unwrap();
    assert_eq!(rep_c.gouge_count, 0);
    assert_eq!(rep_c.rapid_crash_count, 0);
}
