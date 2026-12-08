use std::fs;
use std::path::PathBuf;

use cam::{
    BackplotConfig, CamConfig, CamError, ContourSide, CuttingParams, Operation, PocketStrategy,
    Polygon2D, StockSpec, ToolSpec, discover_broadsword_scratch_dir, export_gcode_rs274,
    generate_toolpath, parse_gcode_rs274, read_scratch_artifact, simulate_and_verify_gcode,
    write_scratch_artifact,
};

fn default_stock() -> StockSpec {
    StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0).unwrap()
}

fn default_tool() -> ToolSpec {
    ToolSpec::new(1, 6.0, 25.0).unwrap()
}

fn default_params() -> CuttingParams {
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
fn contour_outer_and_inner_round_trip_and_backplot() {
    let stock = default_stock();
    let tool = default_tool();
    let params = default_params();
    let cfg = BackplotConfig::default();

    let outer_ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(15.0, 15.0, 85.0, 65.0).unwrap(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -5.0,
    }];
    let tp_out = generate_toolpath(&stock, &tool, &params, &outer_ops).unwrap();
    let nc_out = export_gcode_rs274(&tp_out).unwrap();
    let parsed_out = parse_gcode_rs274(&nc_out).unwrap();
    assert!(parsed_out.metric_mm && parsed_out.absolute_mode && parsed_out.has_program_end);
    let rep_out = simulate_and_verify_gcode(&nc_out, &stock, &tool, &outer_ops, &cfg).unwrap();
    assert_eq!(rep_out.gouge_count, 0);
    assert_eq!(rep_out.rapid_crash_count, 0);
    assert!((rep_out.max_cut_depth_mm - 5.0).abs() <= cfg.gouge_tol_mm);

    let inner_ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(20.0, 20.0, 60.0, 60.0).unwrap(),
        side: ContourSide::Inner,
        z_top: 0.0,
        z_bottom: -4.0,
    }];
    let tp_in = generate_toolpath(&stock, &tool, &params, &inner_ops).unwrap();
    let nc_in = export_gcode_rs274(&tp_in).unwrap();
    let rep_in = simulate_and_verify_gcode(&nc_in, &stock, &tool, &inner_ops, &cfg).unwrap();
    assert_eq!(rep_in.gouge_count, 0);
    assert_eq!(rep_in.rapid_crash_count, 0);
}

#[test]
fn non_convex_l_shape_pocket_both_strategies_with_islands() {
    let stock = default_stock();
    let tool = default_tool();
    let params = default_params();
    let cfg = BackplotConfig::default();

    let l_boundary = Polygon2D::new(vec![
        [10.0, 10.0],
        [90.0, 10.0],
        [90.0, 40.0],
        [50.0, 40.0],
        [50.0, 70.0],
        [10.0, 70.0],
    ])
    .unwrap();
    let island = Polygon2D::rect(22.0, 18.0, 36.0, 30.0).unwrap();

    for strategy in [PocketStrategy::OffsetContour, PocketStrategy::ZigZag] {
        let ops = vec![Operation::Pocket2D {
            boundary: l_boundary.clone(),
            islands: vec![island.clone()],
            strategy,
            z_top: 0.0,
            z_bottom: -4.0,
        }];
        let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
        let nc = export_gcode_rs274(&tp).unwrap();
        let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
        assert_eq!(rep.gouge_count, 0);
        assert_eq!(rep.rapid_crash_count, 0);
        assert!(rep.removed_volume_mm3 > 8000.0);
    }
}

#[test]
fn pocket_with_two_islands_offset_and_zigzag() {
    let stock = default_stock();
    let tool = default_tool();
    let params = default_params();
    let cfg = BackplotConfig::default();

    let boundary = Polygon2D::rect(10.0, 10.0, 90.0, 70.0).unwrap();
    let isl1 = Polygon2D::rect(24.0, 26.0, 38.0, 54.0).unwrap();
    let isl2 = Polygon2D::rect(62.0, 26.0, 76.0, 54.0).unwrap();

    for strategy in [PocketStrategy::OffsetContour, PocketStrategy::ZigZag] {
        let ops = vec![Operation::Pocket2D {
            boundary: boundary.clone(),
            islands: vec![isl1.clone(), isl2.clone()],
            strategy,
            z_top: 0.0,
            z_bottom: -3.5,
        }];
        let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
        let nc = export_gcode_rs274(&tp).unwrap();
        let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
        assert_eq!(rep.gouge_count, 0);
        assert_eq!(rep.rapid_crash_count, 0);
    }
}

#[test]
fn negative_control_detects_gouges_on_outer_inner_and_island() {
    let stock = default_stock();
    let tool = default_tool();
    let cfg = BackplotConfig::default();

    // 1. Over-depth gouge inside pocket
    let pocket_ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 80.0, 60.0).unwrap(),
        islands: vec![Polygon2D::rect(44.0, 34.0, 56.0, 46.0).unwrap()],
        strategy: PocketStrategy::ZigZag,
        z_top: 0.0,
        z_bottom: -4.0,
    }];
    let overdepth_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G01 Z-4.5 F200.0
G01 X70.0 Y30.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(overdepth_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 2. Cutting through pocket island
    let island_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y40.0 Z5.0
G01 Z-2.0 F200.0
G01 X70.0 Y40.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(island_gouge_nc, &stock, &tool, &pocket_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 3. Cutting outside Inner contour keepout
    let inner_ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(20.0, 20.0, 60.0, 60.0).unwrap(),
        side: ContourSide::Inner,
        z_top: 0.0,
        z_bottom: -2.0,
    }];
    let inner_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X23.0 Y23.0 Z5.0
G01 Z-2.0 F200.0
G01 X18.0 Y23.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(inner_gouge_nc, &stock, &tool, &inner_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));

    // 4. Cutting inside Outer contour keepout
    let outer_ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(20.0, 20.0, 80.0, 60.0).unwrap(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -2.0,
    }];
    let outer_gouge_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X50.0 Y40.0 Z5.0
G01 Z-2.0 F200.0
G01 X55.0 Y40.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(outer_gouge_nc, &stock, &tool, &outer_ops, &cfg),
        Err(CamError::GougeDetected { .. })
    ));
}

#[test]
fn negative_control_detects_rapid_crashes_and_allows_vertical_retract() {
    let stock = default_stock();
    let tool = default_tool();
    let cfg = BackplotConfig::default();

    let ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 80.0, 60.0).unwrap(),
        islands: vec![],
        strategy: PocketStrategy::ZigZag,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    // Lateral rapid at z=0.0 across stock -> RapidCrashDetected
    let lateral_crash_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G01 Z-2.0 F200.0
G00 X60.0 Y30.0 Z0.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(lateral_crash_nc, &stock, &tool, &ops, &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // Descending rapid plunge into uncut stock -> RapidCrashDetected
    let plunge_crash_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G00 Z-2.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(plunge_crash_nc, &stock, &tool, &ops, &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // Rapid retract vertically upward from cut depth -> allowed, then rapid across at safe_z -> allowed
    let tp = generate_toolpath(&stock, &tool, &default_params(), &ops).unwrap();
    let nc = export_gcode_rs274(&tp).unwrap();
    let rep = simulate_and_verify_gcode(&nc, &stock, &tool, &ops, &cfg).unwrap();
    assert_eq!(rep.rapid_crash_count, 0);
}

#[test]
fn negative_control_incomplete_cut_fails_bounds_verification() {
    let stock = default_stock();
    let tool = default_tool();
    let cfg = BackplotConfig::default();
    let ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 80.0, 60.0).unwrap(),
        islands: vec![],
        strategy: PocketStrategy::ZigZag,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    // Only cuts a tiny slot in the middle, leaving most of pocket uncut.
    let partial_nc = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X30.0 Y30.0 Z5.0
G01 Z-4.0 F200.0
G01 X40.0 Y30.0 F600.0
G00 Z5.0
M05
M30
%
";
    assert!(matches!(
        simulate_and_verify_gcode(partial_nc, &stock, &tool, &ops, &cfg),
        Err(CamError::VerificationFailed { .. })
    ));
}

#[test]
fn scratch_artifact_roundtrip_and_cleanup() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CamConfig::load_from_crate_dir(&crate_dir).unwrap();
    let scratch_root = discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels).unwrap();

    let unique_file = format!("test_cam_{}/probe.nc", std::process::id());
    let payload = b"%\nG21\nG90\nM30\n%\n";
    let written = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        &unique_file,
        payload,
        cfg.max_output_bytes,
    )
    .unwrap();
    let read_back = read_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        &unique_file,
        cfg.max_input_bytes,
    )
    .unwrap();
    assert_eq!(read_back.as_bytes(), payload);

    // Clean up temporary per-test directory.
    if let Some(parent) = written.parent() {
        let _ = fs::remove_dir_all(parent);
    }

    // Reject path traversal.
    assert!(matches!(
        write_scratch_artifact(&scratch_root, &cfg.artifact_subdir, "../evil.nc", payload, 1024),
        Err(CamError::UnsafePath { .. })
    ));
}

#[test]
fn non_convex_c_shape_outward_pinch_and_u_slot_collapse() {
    // C-shape whose arms pinch closed under +3.0 mm outward offset -> single clean outer CCW loop
    let c_shape = Polygon2D::new(vec![
        [0.0, 0.0],
        [10.0, 0.0],
        [10.0, 3.0],
        [4.0, 3.0],
        [4.0, 7.0],
        [10.0, 7.0],
        [10.0, 10.0],
        [0.0, 10.0],
    ])
    .unwrap();
    let out = c_shape.offset(3.0).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].signed_area() > c_shape.signed_area());

    // U-shape with narrow 2 mm slot and 6 mm base: -1.5 mm inward offset collapses the slot cleanly into 1 polygon
    let u_slot = Polygon2D::new(vec![
        [0.0, 0.0],
        [20.0, 0.0],
        [20.0, 15.0],
        [11.0, 15.0],
        [11.0, 6.0],
        [9.0, 6.0],
        [9.0, 15.0],
        [0.0, 15.0],
    ])
    .unwrap();
    let inset = u_slot.offset(-1.5).unwrap();
    assert_eq!(inset.len(), 1);
    assert!(inset[0].signed_area() > 0.0);

    // U-shape with thin 2 mm base: -1.5 mm inward offset splits into 2 separate arm polygons
    let u_split = Polygon2D::new(vec![
        [0.0, 0.0],
        [20.0, 0.0],
        [20.0, 15.0],
        [11.0, 15.0],
        [11.0, 2.0],
        [9.0, 2.0],
        [9.0, 15.0],
        [0.0, 15.0],
    ])
    .unwrap();
    let split = u_split.offset(-1.5).unwrap();
    assert_eq!(split.len(), 2);
    for p in &split {
        assert!(p.signed_area() > 0.0);
    }
}

#[test]
fn gcode_parser_and_config_negative_controls() {
    assert!(matches!(
        parse_gcode_rs274("G21\nG91\nM03 S1000\nG00 Z5\nM30\n"),
        Err(CamError::GcodeFormat { .. })
    ));
    assert!(matches!(
        parse_gcode_rs274("G21\nG90\nM03 S1000\nG00 Z5\nG01 X10 Y10 F0\nM30\n"),
        Err(CamError::GcodeFormat { .. })
    ));
    assert!(matches!(
        CamConfig::parse_strict_toml("max_config_bytes = 65536\n"),
        Err(CamError::InvalidSettings { .. })
    ));
}

