use std::time::Instant;

use cam::surfacing::{
    SurfaceIndex, SurfaceMesh, SurfaceStrategy, generate_surface_toolpath_with_workers,
};
use cam::toolpath::{CuttingParams, StockSpec, ToolSpec};

fn make_dome_saddle_mesh(nx: usize, ny: usize) -> SurfaceMesh {
    let vx = nx + 1;
    let vy = ny + 1;
    let mut vertices = Vec::with_capacity(vx * vy);
    for iy in 0..vy {
        let y = -40.0 + 80.0 * (iy as f64) / (ny as f64);
        for ix in 0..vx {
            let x = -40.0 + 80.0 * (ix as f64) / (nx as f64);
            let r2 = (x * x + y * y) / (40.0 * 40.0);
            let z = 18.0 * (-1.4 * r2).exp() + 2.5 * (x * 0.12).sin() * (y * 0.12).cos();
            vertices.push([x, y, z]);
        }
    }
    let mut triangles = Vec::with_capacity(nx * ny * 2);
    for iy in 0..ny {
        for ix in 0..nx {
            let a = (iy * vx + ix) as u32;
            let b = a + 1;
            let c = a + vx as u32;
            let d = c + 1;
            triangles.push([a, b, d]);
            triangles.push([a, d, c]);
        }
    }
    SurfaceMesh::new(vertices, triangles).expect("valid surface mesh")
}

fn main() {
    let mesh = make_dome_saddle_mesh(80, 80); // 12,800 triangles
    let tool = ToolSpec::ball_nose(1, 6.0, 24.0).expect("ball nose");

    let t0 = Instant::now();
    let index = SurfaceIndex::new(&mesh).expect("surface index");
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let xs: Vec<f64> = (0..128).map(|i| -36.0 + 72.0 * (i as f64) / 127.0).collect();
    let ys: Vec<f64> = (0..128).map(|i| -36.0 + 72.0 * (i as f64) / 127.0).collect();

    let t0 = Instant::now();
    let grid = index.sample_drop_cutter_grid_with_workers(&tool, &xs, &ys, 1);
    let grid_st_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let grid_mt = index.sample_drop_cutter_grid(&tool, &xs, &ys);
    let grid_mt_ms = t0.elapsed().as_secs_f64() * 1e3;

    let z_sum: f64 = grid.iter().flatten().copied().sum();
    let z_sum_mt: f64 = grid_mt.iter().flatten().copied().sum();
    assert!((z_sum - z_sum_mt).abs() < 1e-12);

    let stock = StockSpec::new(-40.0, 40.0, -40.0, 40.0, 22.0, -2.0).expect("stock");
    let cutting = CuttingParams {
        stepover_mm: 1.5,
        stepdown_mm: 2.0,
        safe_z_mm: 30.0,
        feed_xy_mm_min: 1_500.0,
        feed_z_mm_min: 400.0,
        spindle_rpm: 12_000,
        lead_in_radius_mm: 0.0,
    };

    let t0 = Instant::now();
    let raster = generate_surface_toolpath_with_workers(
        &stock,
        &tool,
        &cutting,
        &mesh,
        SurfaceStrategy::ParallelRaster,
        0.05,
        0.01,
        4,
    )
    .expect("raster toolpath");
    let raster_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let waterline = generate_surface_toolpath_with_workers(
        &stock,
        &tool,
        &cutting,
        &mesh,
        SurfaceStrategy::Waterline,
        0.05,
        0.01,
        4,
    )
    .expect("waterline toolpath");
    let waterline_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "surfacing_bench build_ms={build_ms:.2} grid_128_st_ms={grid_st_ms:.2} grid_128_mt_ms={grid_mt_ms:.2} raster_ms={raster_ms:.2} ({} moves) waterline_ms={waterline_ms:.2} ({} moves) z_sum={z_sum:.6}",
        raster.moves.len(),
        waterline.moves.len(),
    );
}
