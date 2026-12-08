use std::path::PathBuf;

use cam::{
    BackplotConfig, CamConfig, CamError, ContourSide, CuttingParams, Operation, PocketStrategy,
    Polygon2D, StockSpec, ToolSpec, discover_broadsword_scratch_dir, export_gcode_rs274,
    generate_toolpath, read_scratch_artifact, simulate_and_verify_gcode, write_scratch_artifact,
};

fn main() {
    if let Err(err) = run() {
        eprintln!("cam_gcode_check failed: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), CamError> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CamConfig::load_from_crate_dir(&crate_dir)?;
    let scratch_root = discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels)?;

    let stock = StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0)?;
    let tool = ToolSpec::new(1, 6.0, 25.0)?;
    let params = CuttingParams {
        stepover_mm: 2.5,
        stepdown_mm: 2.0,
        safe_z_mm: 5.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12000,
        lead_in_radius_mm: 1.0,
    };

    let outer_profile = Polygon2D::rect(10.0, 10.0, 90.0, 70.0)?;
    let pocket_boundary = Polygon2D::rect(27.0, 24.0, 73.0, 56.0)?;
    let pocket_island = Polygon2D::rect(44.0, 35.0, 56.0, 45.0)?;

    let operations = vec![
        Operation::Contour2D {
            profile: outer_profile,
            side: ContourSide::Outer,
            z_top: 0.0,
            z_bottom: -6.0,
        },
        Operation::Pocket2D {
            boundary: pocket_boundary,
            islands: vec![pocket_island],
            strategy: PocketStrategy::ZigZag,
            z_top: 0.0,
            z_bottom: -4.0,
        },
    ];

    let toolpath = generate_toolpath(&stock, &tool, &params, &operations)?;
    let gcode_text = export_gcode_rs274(&toolpath)?;

    let out_path = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "part_25d.nc",
        gcode_text.as_bytes(),
        cfg.max_output_bytes,
    )?;

    let disk_gcode = read_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "part_25d.nc",
        cfg.max_input_bytes,
    )?;

    let backplot_cfg = BackplotConfig {
        cell_mm: cfg.backplot_cell_mm,
        gouge_tol_mm: cfg.gouge_tol_mm,
    };
    let report = simulate_and_verify_gcode(&disk_gcode, &stock, &tool, &operations, &backplot_cfg)?;

    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);

    println!("artifact_path={}", out_path.display());
    println!("toolpath_moves={}", toolpath.moves.len());
    println!("gcode_bytes={}", disk_gcode.len());
    println!(
        "cut_min=[{:.3}, {:.3}, {:.3}]",
        report.cut_min[0], report.cut_min[1], report.cut_min[2]
    );
    println!(
        "cut_max=[{:.3}, {:.3}, {:.3}]",
        report.cut_max[0], report.cut_max[1], report.cut_max[2]
    );
    println!("removed_volume_mm3={:.3}", report.removed_volume_mm3);
    println!("max_cut_depth_mm={:.3}", report.max_cut_depth_mm);
    println!("rapid_move_count={}", report.rapid_move_count);
    println!("cut_move_count={}", report.cut_move_count);
    println!("gouge_count={}", report.gouge_count);
    println!("rapid_crash_count={}", report.rapid_crash_count);
    println!("cam-gcode-check: PASS");
    Ok(())
}
