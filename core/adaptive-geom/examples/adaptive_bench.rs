use std::time::Instant;

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, MutableClusterGrid, SourceMesh, VoxelGiGrid,
};

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-8 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 0.0, -1.0]
    }
}

fn look_dir(eye: [f32; 3], target: [f32; 3]) -> [f32; 3] {
    normalize([target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]])
}

fn main() {
    let inject_fault = std::env::args().any(|a| a == "--inject-fault");
    if inject_fault {
        eprintln!("adaptive_bench: fault injected (--inject-fault)");
        std::process::exit(1);
    }

    let t_build = Instant::now();
    let terrain = SourceMesh::terrain_grid(256, 256, 512.0, 48.0);
    let canopy = SourceMesh::canopy_forest(1024, 42);
    let dag = ClusterDag::build_multi(&[&terrain, &canopy]);
    let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(
        dag.source_tri_count, 262_144,
        "expected 262,144 source triangles"
    );

    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.25,
    };

    // Near camera: close to terrain/canopy -> hardware clusters active.
    let near_eye = [0.0, 36.0, 45.0];
    let near_view = CameraView {
        eye: near_eye,
        forward: look_dir(near_eye, [0.0, 22.0, 0.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: true,
    };
    let near_cut = dag.select_cut(&near_view, &cfg);

    // Mid camera: medium range -> software micro-polygon clusters active.
    let mid_eye = [0.0, 220.0, 560.0];
    let mid_view = CameraView {
        eye: mid_eye,
        forward: look_dir(mid_eye, [0.0, 20.0, 0.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: true,
    };
    let mid_cut = dag.select_cut(&mid_view, &cfg);

    // Far camera: far field -> voxel bricks active.
    let far_eye = [0.0, 1200.0, 3200.0];
    let far_view = CameraView {
        eye: far_eye,
        forward: look_dir(far_eye, [0.0, 20.0, 0.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: true,
    };
    let far_cut = dag.select_cut(&far_view, &cfg);

    let near_tris = near_cut.active_tris;
    let mid_sw_tris: usize = mid_cut
        .sw_clusters
        .iter()
        .map(|&cid| dag.clusters[cid].tris.len())
        .sum();
    let far_voxels = far_cut.voxel_bricks.len();

    assert!(
        !near_cut.hw_clusters.is_empty() && near_tris > 0,
        "near view must route geometry to HW clusters"
    );
    assert!(
        !mid_cut.sw_clusters.is_empty() && mid_sw_tris > 0,
        "mid view must route micro-triangles to SW clusters"
    );
    assert!(
        far_voxels > 0,
        "far view must transition far-field clusters to voxel bricks"
    );

    // Voxel GI 2-bounce canopy propagation.
    let mut gi = VoxelGiGrid::new(32, 12, 32, [-256.0, -4.0, -256.0], 16.0);
    let leaf_bricks: Vec<_> = dag
        .levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| dag.clusters[cid].voxel_brick_idx.map(|bi| dag.voxels[bi].clone()))
        .collect();
    gi.inject_bricks(&leaf_bricks);
    gi.propagate_sun_sky_bounce([0.35, 0.90, 0.25], [3.0, 2.8, 2.4], [0.4, 0.6, 0.9], 2);

    let mut gi_sum = 0.0_f32;
    let mut samples = 0usize;
    for iz in -2..=2 {
        for ix in -2..=2 {
            let irr = gi.sample_irradiance([ix as f32 * 32.0, 8.0, iz as f32 * 32.0], [0.0, 1.0, 0.0]);
            gi_sum += (irr[0] + irr[1] + irr[2]) / 3.0;
            samples += 1;
        }
    }
    let gi_avg = gi_sum / samples as f32;
    assert!(gi_avg > 0.0 && gi_avg.is_finite());

    // Benchmark MutableClusterGrid dirty-chunk refit (2 dirty chunks out of 1024) vs full rebuild.
    let mut grid = MutableClusterGrid::new(terrain.clone());
    let mut sculpted_pos = terrain.positions.clone();
    let mut sculpted_norm = terrain.normals.clone();
    for &cid in grid
        .clusters_in_chunk(15, 15)
        .iter()
        .chain(grid.clusters_in_chunk(16, 15).iter())
    {
        for &sv in &grid.dag.clusters[cid].source_vert_indices {
            sculpted_pos[sv as usize][1] += 4.5;
            sculpted_norm[sv as usize] = normalize([0.1, 1.0, 0.05]);
        }
    }

    let t_refit = Instant::now();
    let refit_stats = grid.refit_dirty_chunks(&[[15, 15], [16, 15]], &sculpted_pos, &sculpted_norm);
    let refit_us = t_refit.elapsed().as_secs_f64() * 1e6;

    let t_full = Instant::now();
    let mut full_mesh = terrain;
    full_mesh.positions = sculpted_pos;
    full_mesh.normals = sculpted_norm;
    let _full_grid = MutableClusterGrid::new(full_mesh);
    let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(refit_stats.clusters_updated, 2);
    assert!(refit_stats.verts_updated > 0);

    println!(
        "adaptive_bench: ok source_tris={} near_tris={} mid_sw_tris={} far_voxels={} gi_avg={:.4} refit_clusters={} build_ms={:.2} refit_us={:.1} full_rebuild_ms={:.2}",
        dag.source_tri_count,
        near_tris,
        mid_sw_tris,
        far_voxels,
        gi_avg,
        refit_stats.clusters_updated,
        build_ms,
        refit_us,
        full_ms,
    );
}
