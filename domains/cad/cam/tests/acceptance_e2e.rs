use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use cam::backplot::{BackplotConfig, simulate_and_verify_gcode};
use cam::config::{
    CamConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
use cam::error::CamError;
use cam::gcode::{export_gcode_rs274, parse_gcode_rs274};
use cam::geometry::Polygon2D;
use cam::toolpath::{
    ContourSide, CuttingParams, Operation, PocketStrategy, StockSpec, ToolMove, ToolSpec,
    generate_toolpath,
};

static FILE_SEQ: AtomicUsize = AtomicUsize::new(0);

struct ScratchFileGuard {
    path: PathBuf,
}

impl Drop for ScratchFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn unique_scratch_name(tag: &str, ext: &str) -> String {
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("e2e_{tag}_{}_{seq}.{ext}", std::process::id())
}

fn standard_stock() -> StockSpec {
    StockSpec::new(0.0, 120.0, 0.0, 90.0, 0.0, -20.0).unwrap()
}

fn standard_tool() -> ToolSpec {
    ToolSpec::new(1, 6.0, 25.0).unwrap()
}

fn standard_params() -> CuttingParams {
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
fn e2e_outer_contour_and_offset_pocket_with_island_roundtrip() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = CamConfig::load_from_crate_dir(crate_dir).expect("broadsword.toml should load");
    cfg.validate().expect("config should validate");

    let stock = standard_stock();
    let tool = standard_tool();
    let params = standard_params();
    params.validate(&tool, &stock).expect("params should validate");

    let outer_profile = Polygon2D::rect(10.0, 10.0, 110.0, 80.0).unwrap();
    let pocket_boundary = Polygon2D::rect(25.0, 25.0, 95.0, 65.0).unwrap();
    let island = Polygon2D::rect(52.0, 39.0, 68.0, 51.0).unwrap();

    let ops = vec![
        Operation::Contour2D {
            profile: outer_profile,
            side: ContourSide::Outer,
            z_top: 0.0,
            z_bottom: -6.0,
        },
        Operation::Pocket2D {
            boundary: pocket_boundary,
            islands: vec![island],
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -4.0,
        },
    ];

    let toolpath = generate_toolpath(&stock, &tool, &params, &ops)
        .expect("toolpath generation should succeed");
    assert!(!toolpath.moves.is_empty());
    assert!(
        toolpath
            .moves
            .iter()
            .any(|m| matches!(m, ToolMove::ArcCw { .. } | ToolMove::ArcCcw { .. })),
        "expected arc lead-in/out moves in toolpath"
    );

    let gcode = export_gcode_rs274(&toolpath).expect("RS-274 G-code export should succeed");
    for required_code in ["G21", "G90", "M03", "G00", "G01", "M05", "M30"] {
        assert!(
            gcode.contains(required_code),
            "exported G-code missing {required_code}"
        );
    }
    assert!(
        gcode.contains("G02") || gcode.contains("G03"),
        "expected G02/G03 arc move in exported G-code"
    );

    let scratch_root = discover_broadsword_scratch_dir(crate_dir, 12)
        .expect("should discover broadsword scratch dir");
    let filename = unique_scratch_name("cam_contour_pocket", "nc");
    let written_path = write_scratch_artifact(
        &scratch_root,
        "node313-cam",
        &filename,
        gcode.as_bytes(),
        16 * 1024 * 1024,
    )
    .expect("scratch G-code write should succeed");
    let _guard = ScratchFileGuard { path: written_path };

    let disk_gcode =
        read_scratch_artifact(&scratch_root, "node313-cam", &filename, 16 * 1024 * 1024)
            .expect("scratch G-code read should succeed");

    let parsed = parse_gcode_rs274(&disk_gcode).expect("independent G-code parser should pass");
    assert!(parsed.metric_mm);
    assert!(parsed.absolute_mode);
    assert!(parsed.has_program_end);
    assert_eq!(parsed.spindle_rpm, Some(12000));
    assert!(!parsed.moves.is_empty());

    let backplot_cfg = BackplotConfig::default();
    let report = simulate_and_verify_gcode(&disk_gcode, &stock, &tool, &ops, &backplot_cfg)
        .expect("backplot verification should succeed with 0 gouges and 0 rapid crashes");

    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);
    assert!(report.rapid_move_count > 0);
    assert!(report.cut_move_count > 0);
    assert!(report.removed_volume_mm3 > 0.0);
    assert!((report.max_cut_depth_mm - 6.0).abs() <= backplot_cfg.gouge_tol_mm);

    let tol = backplot_cfg.cell_mm + backplot_cfg.gouge_tol_mm;
    assert!(
        (report.cut_min[0] - 4.0).abs() <= tol && (report.cut_max[0] - 116.0).abs() <= tol,
        "unexpected X machined bounds: [{}, {}]",
        report.cut_min[0],
        report.cut_max[0]
    );
    assert!(
        (report.cut_min[1] - 4.0).abs() <= tol && (report.cut_max[1] - 86.0).abs() <= tol,
        "unexpected Y machined bounds: [{}, {}]",
        report.cut_min[1],
        report.cut_max[1]
    );
    assert!((report.cut_min[2] - (-6.0)).abs() <= backplot_cfg.gouge_tol_mm);
}

#[test]
fn e2e_zigzag_pocket_with_island_and_inner_contour() {
    let stock = standard_stock();
    let tool = standard_tool();
    let params = standard_params();

    // ZigZag pocket with island splitting scanlines
    let pocket_boundary = Polygon2D::rect(20.0, 20.0, 100.0, 70.0).unwrap();
    let island = Polygon2D::rect(50.0, 35.0, 70.0, 55.0).unwrap();
    let zigzag_ops = vec![Operation::Pocket2D {
        boundary: pocket_boundary,
        islands: vec![island],
        strategy: PocketStrategy::ZigZag,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    let zz_tp = generate_toolpath(&stock, &tool, &params, &zigzag_ops)
        .expect("ZigZag pocket with island should generate");
    let zz_gcode = export_gcode_rs274(&zz_tp).expect("ZigZag G-code export should pass");
    let zz_report = simulate_and_verify_gcode(
        &zz_gcode,
        &stock,
        &tool,
        &zigzag_ops,
        &BackplotConfig::default(),
    )
    .expect("ZigZag backplot must have 0 gouges and 0 rapid crashes across island");
    assert_eq!(zz_report.gouge_count, 0);
    assert_eq!(zz_report.rapid_crash_count, 0);
    assert!((zz_report.max_cut_depth_mm - 4.0).abs() <= 0.05);

    // Inner contour on a non-convex L-shaped polygon
    let l_shape = Polygon2D::new(vec![
        [20.0, 20.0],
        [95.0, 20.0],
        [95.0, 45.0],
        [55.0, 45.0],
        [55.0, 75.0],
        [20.0, 75.0],
    ])
    .unwrap();
    assert!(l_shape.signed_area() > 0.0);
    assert!(l_shape.contains_point([35.0, 35.0]));
    assert!(!l_shape.contains_point([75.0, 60.0]));
    assert!(l_shape.min_edge_distance([35.0, 20.0]) < 1e-9);
    let _bounds = l_shape.bounds();
    let inset = l_shape.offset(-tool.radius_mm()).unwrap();
    assert!(!inset.is_empty());

    let inner_ops = vec![Operation::Contour2D {
        profile: l_shape,
        side: ContourSide::Inner,
        z_top: 0.0,
        z_bottom: -3.0,
    }];
    let inner_tp = generate_toolpath(&stock, &tool, &params, &inner_ops)
        .expect("Inner L-shape contour should generate");
    let inner_gcode = export_gcode_rs274(&inner_tp).unwrap();
    let inner_report = simulate_and_verify_gcode(
        &inner_gcode,
        &stock,
        &tool,
        &inner_ops,
        &BackplotConfig::default(),
    )
    .expect("Inner contour backplot should succeed");
    assert_eq!(inner_report.gouge_count, 0);
    assert_eq!(inner_report.rapid_crash_count, 0);
    assert!((inner_report.max_cut_depth_mm - 3.0).abs() <= 0.05);
}

#[test]
fn negative_control_rejects_impossible_tool_geometry() {
    let stock = standard_stock();
    let large_tool = ToolSpec::new(2, 20.0, 30.0).unwrap();
    let params = CuttingParams {
        stepover_mm: 8.0,
        stepdown_mm: 2.0,
        safe_z_mm: 5.0,
        feed_xy_mm_min: 500.0,
        feed_z_mm_min: 150.0,
        spindle_rpm: 8000,
        lead_in_radius_mm: 1.5,
    };

    // Pocket narrower than tool diameter (15 mm wide pocket with 20 mm tool)
    let narrow_pocket = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 35.0, 60.0).unwrap(),
        islands: vec![],
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -4.0,
    }];
    let err1 = generate_toolpath(&stock, &large_tool, &params, &narrow_pocket)
        .expect_err("tool larger than pocket must fail");
    assert!(
        matches!(err1, CamError::ImpossibleToolGeometry { .. }),
        "expected ImpossibleToolGeometry, got {err1:?}"
    );

    // Inner contour smaller than tool diameter
    let small_inner = vec![Operation::Contour2D {
        profile: Polygon2D::rect(30.0, 30.0, 42.0, 42.0).unwrap(),
        side: ContourSide::Inner,
        z_top: 0.0,
        z_bottom: -3.0,
    }];
    let err2 = generate_toolpath(&stock, &large_tool, &params, &small_inner)
        .expect_err("inner contour smaller than tool must fail");
    assert!(
        matches!(err2, CamError::ImpossibleToolGeometry { .. }),
        "expected ImpossibleToolGeometry, got {err2:?}"
    );

    // Pocket with island leaving a channel narrower than tool diameter (6 mm tool, 3 mm channel)
    let tool6 = standard_tool();
    let params6 = standard_params();
    let pinched_pocket = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 80.0, 60.0).unwrap(),
        islands: vec![Polygon2D::rect(23.0, 30.0, 45.0, 50.0).unwrap()],
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -3.0,
    }];
    let err3 = generate_toolpath(&stock, &tool6, &params6, &pinched_pocket)
        .expect_err("island channel narrower than tool diameter must fail");
    assert!(
        matches!(err3, CamError::ImpossibleToolGeometry { .. }),
        "expected ImpossibleToolGeometry, got {err3:?}"
    );
}

#[test]
fn negative_control_rejects_invalid_stepover_stepdown_and_params() {
    let stock = standard_stock();
    let tool = standard_tool();
    let ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(15.0, 15.0, 85.0, 75.0).unwrap(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    for bad_stepover in [0.0, -1.5, 7.0] {
        let mut p = standard_params();
        p.stepover_mm = bad_stepover;
        let err = generate_toolpath(&stock, &tool, &p, &ops)
            .expect_err("invalid stepover must fail");
        assert!(
            matches!(err, CamError::InvalidInput { .. }),
            "stepover={bad_stepover}: expected InvalidInput, got {err:?}"
        );
    }

    for bad_stepdown in [0.0, -0.5] {
        let mut p = standard_params();
        p.stepdown_mm = bad_stepdown;
        let err = generate_toolpath(&stock, &tool, &p, &ops)
            .expect_err("invalid stepdown must fail");
        assert!(
            matches!(err, CamError::InvalidInput { .. }),
            "stepdown={bad_stepdown}: expected InvalidInput, got {err:?}"
        );
    }

    let mut bad_safe_z = standard_params();
    bad_safe_z.safe_z_mm = 0.0;
    assert!(matches!(
        generate_toolpath(&stock, &tool, &bad_safe_z, &ops),
        Err(CamError::InvalidInput { .. })
    ));

    let deep_ops = vec![Operation::Contour2D {
        profile: Polygon2D::rect(15.0, 15.0, 85.0, 75.0).unwrap(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -26.0,
    }];
    assert!(matches!(
        generate_toolpath(&stock, &tool, &standard_params(), &deep_ops),
        Err(CamError::InvalidInput { .. })
    ));
}

#[test]
fn negative_control_catches_injected_gouge_and_rapid_crashes() {
    let stock = standard_stock();
    let tool = standard_tool();
    let params = standard_params();

    let ops = vec![Operation::Pocket2D {
        boundary: Polygon2D::rect(20.0, 20.0, 100.0, 70.0).unwrap(),
        islands: vec![Polygon2D::rect(48.0, 36.0, 72.0, 54.0).unwrap()],
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -4.0,
    }];

    let tp = generate_toolpath(&stock, &tool, &params, &ops).unwrap();
    let clean_gcode = export_gcode_rs274(&tp).unwrap();

    // Inject gouge cutting move directly across protected island [48..72, 36..54]
    let gouge_snippet = "G00 X56.000 Y45.000 Z5.000\nG01 Z-2.000 F200.0\nG01 X66.000 Y45.000 F600.0\nG00 Z5.000\nM05";
    let gouge_gcode = clean_gcode.replacen("M05", gouge_snippet, 1);
    assert_ne!(gouge_gcode, clean_gcode);
    let gouge_err = simulate_and_verify_gcode(
        &gouge_gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig::default(),
    )
    .expect_err("injected island gouge must be caught");
    assert!(
        matches!(gouge_err, CamError::GougeDetected { .. }),
        "expected GougeDetected, got {gouge_err:?}"
    );

    // Inject lateral rapid crash at z <= stock.top_z across stock
    let lateral_crash_snippet =
        "G00 X5.000 Y5.000 Z5.000\nG01 Z0.000 F200.0\nG00 X115.000 Y85.000 Z0.000\nG00 Z5.000\nM05";
    let lateral_crash_gcode = clean_gcode.replacen("M05", lateral_crash_snippet, 1);
    let lat_err = simulate_and_verify_gcode(
        &lateral_crash_gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig::default(),
    )
    .expect_err("lateral rapid crash must be caught");
    assert!(
        matches!(lat_err, CamError::RapidCrashDetected { .. }),
        "expected RapidCrashDetected for lateral rapid, got {lat_err:?}"
    );

    // Inject descending rapid plunge crash into unmachined stock
    let plunge_crash_snippet = "G00 X10.000 Y10.000 Z5.000\nG00 Z-3.000\nG00 Z5.000\nM05";
    let plunge_crash_gcode = clean_gcode.replacen("M05", plunge_crash_snippet, 1);
    let plunge_err = simulate_and_verify_gcode(
        &plunge_crash_gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig::default(),
    )
    .expect_err("descending rapid plunge into stock must be caught");
    assert!(
        matches!(plunge_err, CamError::RapidCrashDetected { .. }),
        "expected RapidCrashDetected for descending rapid, got {plunge_err:?}"
    );

    // Malformed G-code missing M30
    let malformed = clean_gcode.replace("M30", "");
    assert!(matches!(
        parse_gcode_rs274(&malformed),
        Err(CamError::GcodeFormat { .. })
    ));

    // Strict TOML negative control
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw_toml = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    let bad_toml = format!("{raw_toml}\nunknown_extra_key = 42\n");
    assert!(matches!(
        CamConfig::parse_strict_toml(&bad_toml),
        Err(CamError::InvalidSettings { .. })
    ));
}
