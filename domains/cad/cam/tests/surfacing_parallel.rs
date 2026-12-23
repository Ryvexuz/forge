//! Parallel drop-cutter grid sampling parity and determinism tests.

use cam::surfacing::{
    MAX_SURFACING_WORKERS, default_surfacing_workers, effective_surfacing_workers,
    generate_surface_toolpath_with_workers,
};
use cam::{
    CuttingParams, Operation, StockSpec, SurfaceBackplotConfig, SurfaceIndex, SurfaceMesh,
    SurfaceStrategy, ToolMove, ToolSpec, export_gcode_rs274, generate_toolpath,
    simulate_and_verify_surface_gcode,
};

/// Builds a non-symmetric tessellated heightfield on `[x0, x1] x [y0, y1]` with
/// `nx x ny` quads (2 triangles per quad).
fn heightfield(
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    nx: usize,
    ny: usize,
    f: impl Fn(f64, f64) -> f64,
) -> SurfaceMesh {
    let mut vertices = Vec::with_capacity((nx + 1) * (ny + 1));
    for j in 0..=ny {
        let y = y0 + (y1 - y0) * j as f64 / ny as f64;
        for i in 0..=nx {
            let x = x0 + (x1 - x0) * i as f64 / nx as f64;
            vertices.push([x, y, f(x, y)]);
        }
    }
    let w = (nx + 1) as u32;
    let mut triangles = Vec::with_capacity(nx * ny * 2);
    for j in 0..ny as u32 {
        for i in 0..nx as u32 {
            let v00 = j * w + i;
            let v10 = v00 + 1;
            let v01 = v00 + w;
            let v11 = v01 + 1;
            triangles.push([v00, v10, v11]);
            triangles.push([v00, v11, v01]);
        }
    }
    SurfaceMesh::new(vertices, triangles).expect("valid heightfield mesh")
}

/// Smooth asymmetric dome + off-center bump over a flat plate so every row has
/// distinct heights and any row-indexing error is immediately exposed.
fn asymmetric_dome_z(x: f64, y: f64) -> f64 {
    let r_main = (x - 1.2).hypot(y + 0.8);
    let dome = if r_main < 7.5 {
        let t = r_main / 7.5;
        4.5 * (1.0 - t * t).powi(2)
    } else {
        0.0
    };
    let r_bump = (x + 4.0).hypot(y - 3.5);
    let bump = if r_bump < 3.5 {
        let t = r_bump / 3.5;
        2.2 * (1.0 - t * t).powi(2)
    } else {
        0.0
    };
    dome + bump
}

fn linspace(a: f64, b: f64, count: usize) -> Vec<f64> {
    match count {
        0 => Vec::new(),
        1 => vec![0.5 * (a + b)],
        n => (0..n)
            .map(|i| a + (b - a) * i as f64 / (n - 1) as f64)
            .collect(),
    }
}

fn sequential_grid(
    index: &SurfaceIndex,
    tool: &ToolSpec,
    xs: &[f64],
    ys: &[f64],
) -> Vec<Option<f64>> {
    let mut out = Vec::with_capacity(xs.len() * ys.len());
    for &y in ys {
        for &x in xs {
            out.push(index.drop_cutter_tip_z(tool, x, y));
        }
    }
    out
}

fn assert_grid_bit_exact(actual: &[Option<f64>], expected: &[Option<f64>], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
    for (idx, (&a, &b)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a.map(f64::to_bits),
            b.map(f64::to_bits),
            "{label}: cell {idx} bit mismatch ({a:?} vs {b:?})"
        );
    }
}

fn assert_moves_bit_exact(a: &[ToolMove], b: &[ToolMove], label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: move count mismatch");
    for (idx, (ma, mb)) in a.iter().zip(b.iter()).enumerate() {
        match (ma, mb) {
            (
                ToolMove::Rapid {
                    x: ax,
                    y: ay,
                    z: az,
                },
                ToolMove::Rapid {
                    x: bx,
                    y: by,
                    z: bz,
                },
            ) => {
                assert_eq!(
                    (ax.to_bits(), ay.to_bits(), az.to_bits()),
                    (bx.to_bits(), by.to_bits(), bz.to_bits()),
                    "{label}: rapid move {idx} mismatch"
                );
            }
            (
                ToolMove::Linear {
                    x: ax,
                    y: ay,
                    z: az,
                    feed: af,
                },
                ToolMove::Linear {
                    x: bx,
                    y: by,
                    z: bz,
                    feed: bf,
                },
            ) => {
                assert_eq!(
                    (ax.to_bits(), ay.to_bits(), az.to_bits(), af.to_bits()),
                    (bx.to_bits(), by.to_bits(), bz.to_bits(), bf.to_bits()),
                    "{label}: linear move {idx} mismatch"
                );
            }
            _ => assert_eq!(ma, mb, "{label}: move {idx} mismatch"),
        }
    }
}

fn test_stock() -> StockSpec {
    StockSpec::new(-12.0, 12.0, -12.0, 12.0, 8.0, -2.0).unwrap()
}

fn test_ball() -> ToolSpec {
    ToolSpec::ball_nose(1, 4.0, 25.0).unwrap()
}

fn test_params() -> CuttingParams {
    CuttingParams {
        stepover_mm: 2.0,
        stepdown_mm: 1.0,
        safe_z_mm: 15.0,
        feed_xy_mm_min: 1000.0,
        feed_z_mm_min: 250.0,
        spindle_rpm: 12_000,
        lead_in_radius_mm: 0.0,
    }
}

#[test]
fn default_worker_count_is_at_least_one() {
    assert!(default_surfacing_workers() >= 1);
}

#[test]
fn requested_worker_count_is_capped() {
    assert!(default_surfacing_workers() <= MAX_SURFACING_WORKERS);
    for requested in [MAX_SURFACING_WORKERS + 1, 10_000, usize::MAX] {
        assert_eq!(
            effective_surfacing_workers(requested, usize::MAX),
            MAX_SURFACING_WORKERS
        );
    }
    assert_eq!(effective_surfacing_workers(0, 100), 1);
    assert_eq!(effective_surfacing_workers(4, 0), 1);
    assert_eq!(effective_surfacing_workers(4, 100), 4);
    assert_eq!(effective_surfacing_workers(usize::MAX, 3), 3);

    // An absurd request over many rows stays bit-identical to a sequential run.
    let mesh = heightfield(-6.0, 6.0, -6.0, 6.0, 12, 12, asymmetric_dome_z);
    let index = SurfaceIndex::new(&mesh).unwrap();
    let tool = test_ball();
    let xs = linspace(-6.0, 6.0, 5);
    let ys = linspace(-6.0, 6.0, 1000);
    let grid = index.sample_drop_cutter_grid_with_workers(&tool, &xs, &ys, usize::MAX);
    assert_grid_bit_exact(
        &grid,
        &sequential_grid(&index, &tool, &xs, &ys),
        "w=usize::MAX",
    );
}

#[test]
fn empty_and_single_row_and_single_column_grids_match_sequential() {
    let mesh = heightfield(-10.0, 10.0, -10.0, 10.0, 16, 16, asymmetric_dome_z);
    let index = SurfaceIndex::new(&mesh).unwrap();
    let ball = test_ball();
    let flat = ToolSpec::new(2, 4.0, 25.0).unwrap();

    let shapes = [
        ("empty_both", 0, 0),
        ("empty_xs", 0, 5),
        ("empty_ys", 5, 0),
        ("single_cell", 1, 1),
        ("single_row_wide", 19, 1),
        ("single_col_short", 1, 2),
        ("single_col_tall", 1, 13),
        ("two_rows_small", 3, 2),
        ("three_rows_small", 4, 3),
    ];

    for tool in [&ball, &flat] {
        for &(name, nx, ny) in &shapes {
            let xs = linspace(-11.0, 11.0, nx);
            let ys = linspace(-11.0, 11.0, ny);
            let expected = sequential_grid(&index, tool, &xs, &ys);

            let default_grid = index.sample_drop_cutter_grid(tool, &xs, &ys);
            assert_grid_bit_exact(&default_grid, &expected, &format!("{name}/default"));

            for workers in [0, 1, 2, 4, 8] {
                let grid = index.sample_drop_cutter_grid_with_workers(tool, &xs, &ys, workers);
                assert_grid_bit_exact(&grid, &expected, &format!("{name}/w={workers}"));
            }
        }
    }
}

#[test]
fn multi_worker_grid_sampling_parity_with_partial_coverage() {
    let mesh = heightfield(-8.0, 8.0, -8.0, 8.0, 24, 24, asymmetric_dome_z);
    let index = SurfaceIndex::new(&mesh).unwrap();
    let ball = test_ball();
    let flat = ToolSpec::new(2, 4.0, 25.0).unwrap();

    // Sample beyond [-8, 8] so the grid contains both `Some(z)` and `None` cells.
    let xs = linspace(-12.5, 12.5, 37);
    let ys = linspace(-12.5, 12.5, 31);

    for (profile_label, tool) in [("ball", &ball), ("flat", &flat)] {
        let expected = sequential_grid(&index, tool, &xs, &ys);
        let some_count = expected.iter().filter(|z| z.is_some()).count();
        let none_count = expected.len() - some_count;
        assert!(some_count > 0 && none_count > 0, "expected mixed coverage");

        let single = index.sample_drop_cutter_grid_with_workers(tool, &xs, &ys, 1);
        assert_grid_bit_exact(&single, &expected, &format!("{profile_label}/w=1"));

        for workers in [0, 2, 3, 4, 7, 8, 64] {
            let parallel = index.sample_drop_cutter_grid_with_workers(tool, &xs, &ys, workers);
            assert_grid_bit_exact(&parallel, &single, &format!("{profile_label}/w={workers}"));
        }

        let default_grid = index.sample_drop_cutter_grid(tool, &xs, &ys);
        assert_grid_bit_exact(&default_grid, &single, &format!("{profile_label}/default"));
    }
}

#[test]
fn waterline_gcode_is_bit_identical_across_worker_counts() {
    let mesh = heightfield(-10.0, 10.0, -10.0, 10.0, 32, 32, asymmetric_dome_z);
    let stock = test_stock();
    let tool = test_ball();
    let params = test_params();
    let scallop = 0.05;
    let tol = 0.01;

    let tp_single = generate_surface_toolpath_with_workers(
        &stock,
        &tool,
        &params,
        &mesh,
        SurfaceStrategy::Waterline,
        scallop,
        tol,
        1,
    )
    .expect("1-worker waterline toolpath");
    let gcode_single = export_gcode_rs274(&tp_single).expect("1-worker waterline G-code");

    for workers in [0, 2, 4, 8] {
        let tp = generate_surface_toolpath_with_workers(
            &stock,
            &tool,
            &params,
            &mesh,
            SurfaceStrategy::Waterline,
            scallop,
            tol,
            workers,
        )
        .expect("multi-worker waterline toolpath");
        assert_moves_bit_exact(
            &tp.moves,
            &tp_single.moves,
            &format!("waterline/w={workers}"),
        );
        let gcode = export_gcode_rs274(&tp).expect("multi-worker waterline G-code");
        assert_eq!(
            gcode, gcode_single,
            "waterline G-code diverged for workers={workers}"
        );
    }

    let tp_default = generate_toolpath(
        &stock,
        &tool,
        &params,
        &[Operation::Surface3Axis {
            mesh: mesh.clone(),
            strategy: SurfaceStrategy::Waterline,
            scallop_height_mm: scallop,
            tolerance_mm: tol,
        }],
    )
    .expect("default waterline toolpath");
    assert_moves_bit_exact(&tp_default.moves, &tp_single.moves, "waterline/default");
    let gcode_default = export_gcode_rs274(&tp_default).expect("default waterline G-code");
    assert_eq!(gcode_default, gcode_single);

    let cfg = SurfaceBackplotConfig {
        cell_mm: 0.5,
        sample_step_mm: 0.1,
        gouge_tol_mm: 0.02,
        max_surface_error_mm: 0.04,
    };
    let report = simulate_and_verify_surface_gcode(&gcode_default, &stock, &tool, &mesh, &cfg)
        .expect("waterline G-code passes verification");
    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);
    assert!(report.contact_move_count > 0);
}

#[test]
fn parallel_raster_gcode_is_bit_identical_across_worker_counts() {
    let mesh = heightfield(-10.0, 10.0, -10.0, 10.0, 32, 32, asymmetric_dome_z);
    let stock = test_stock();
    let tool = test_ball();
    let params = test_params();
    let scallop = 0.05;
    let tol = 0.01;

    let tp_single = generate_surface_toolpath_with_workers(
        &stock,
        &tool,
        &params,
        &mesh,
        SurfaceStrategy::ParallelRaster,
        scallop,
        tol,
        1,
    )
    .expect("1-worker raster toolpath");
    let gcode_single = export_gcode_rs274(&tp_single).expect("1-worker raster G-code");

    for workers in [0, 2, 4, 8] {
        let tp = generate_surface_toolpath_with_workers(
            &stock,
            &tool,
            &params,
            &mesh,
            SurfaceStrategy::ParallelRaster,
            scallop,
            tol,
            workers,
        )
        .expect("multi-worker raster toolpath");
        assert_moves_bit_exact(&tp.moves, &tp_single.moves, &format!("raster/w={workers}"));
        let gcode = export_gcode_rs274(&tp).expect("multi-worker raster G-code");
        assert_eq!(
            gcode, gcode_single,
            "raster G-code diverged for workers={workers}"
        );
    }

    let tp_default = generate_toolpath(
        &stock,
        &tool,
        &params,
        &[Operation::Surface3Axis {
            mesh: mesh.clone(),
            strategy: SurfaceStrategy::ParallelRaster,
            scallop_height_mm: scallop,
            tolerance_mm: tol,
        }],
    )
    .expect("default raster toolpath");
    assert_moves_bit_exact(&tp_default.moves, &tp_single.moves, "raster/default");
    let gcode_default = export_gcode_rs274(&tp_default).expect("default raster G-code");
    assert_eq!(gcode_default, gcode_single);

    let cfg = SurfaceBackplotConfig {
        cell_mm: 0.5,
        sample_step_mm: 0.1,
        gouge_tol_mm: 0.02,
        max_surface_error_mm: 0.04,
    };
    let report = simulate_and_verify_surface_gcode(&gcode_default, &stock, &tool, &mesh, &cfg)
        .expect("raster G-code passes verification");
    assert_eq!(report.gouge_count, 0);
    assert_eq!(report.rapid_crash_count, 0);
    assert!(report.contact_move_count > 0);
}

#[test]
fn small_region_minimal_grid_and_error_parity_across_workers() {
    // Small 2x2 mesh spanning 2 mm x 2 mm with large tolerance/stepover so the
    // waterline grid is minimal (2x2 nodes) and raster has minimal base rows (2 rows).
    let mesh = heightfield(0.0, 2.0, 0.0, 2.0, 2, 2, |x, y| {
        0.5 * x + 0.25 * y + 0.1 * x * y
    });
    let stock = StockSpec::new(0.0, 2.0, 0.0, 2.0, 4.0, -1.0).unwrap();
    let ball = ToolSpec::ball_nose(1, 4.0, 20.0).unwrap();
    let params = CuttingParams {
        stepover_mm: 4.0,
        stepdown_mm: 0.25,
        safe_z_mm: 10.0,
        feed_xy_mm_min: 800.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 10_000,
        lead_in_radius_mm: 0.0,
    };

    for strategy in [SurfaceStrategy::ParallelRaster, SurfaceStrategy::Waterline] {
        let tp1 = generate_surface_toolpath_with_workers(
            &stock, &ball, &params, &mesh, strategy, 0.5, 0.2, 1,
        )
        .expect("1-worker small-grid toolpath");
        let gc1 = export_gcode_rs274(&tp1).expect("1-worker small-grid G-code");

        for workers in [0, 2, 4, 8] {
            let tp = generate_surface_toolpath_with_workers(
                &stock, &ball, &params, &mesh, strategy, 0.5, 0.2, workers,
            )
            .expect("multi-worker small-grid toolpath");
            assert_moves_bit_exact(&tp.moves, &tp1.moves, &format!("{strategy:?}/w={workers}"));
            let gc = export_gcode_rs274(&tp).expect("multi-worker small-grid G-code");
            assert_eq!(
                gc, gc1,
                "small-grid G-code mismatch for {strategy:?} w={workers}"
            );
        }
    }

    // Flat end mill is rejected identically regardless of worker count.
    let flat = ToolSpec::new(1, 4.0, 20.0).unwrap();
    for workers in [0, 1, 2, 4] {
        let err = generate_surface_toolpath_with_workers(
            &stock,
            &flat,
            &params,
            &mesh,
            SurfaceStrategy::Waterline,
            0.5,
            0.2,
            workers,
        )
        .unwrap_err();
        assert!(
            matches!(err, cam::CamError::InvalidInput { .. }),
            "expected InvalidInput for flat tool with w={workers}, got {err:?}"
        );
    }
}

#[test]
fn repeated_parallel_runs_are_deterministic() {
    let mesh = heightfield(-6.0, 6.0, -6.0, 6.0, 20, 20, asymmetric_dome_z);
    let stock = StockSpec::new(-8.0, 8.0, -8.0, 8.0, 8.0, -2.0).unwrap();
    let tool = test_ball();
    let params = test_params();

    for strategy in [SurfaceStrategy::ParallelRaster, SurfaceStrategy::Waterline] {
        let baseline_tp = generate_surface_toolpath_with_workers(
            &stock, &tool, &params, &mesh, strategy, 0.08, 0.02, 1,
        )
        .expect("baseline toolpath");
        let baseline_gcode = export_gcode_rs274(&baseline_tp).expect("baseline G-code");

        for run in 0..4 {
            let tp = generate_surface_toolpath_with_workers(
                &stock, &tool, &params, &mesh, strategy, 0.08, 0.02, 4,
            )
            .expect("repeated parallel toolpath");
            assert_moves_bit_exact(
                &tp.moves,
                &baseline_tp.moves,
                &format!("{strategy:?}/repeat={run}"),
            );
            let gcode = export_gcode_rs274(&tp).expect("repeated parallel G-code");
            assert_eq!(gcode, baseline_gcode);
        }
    }
}
