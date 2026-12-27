use bytemuck::cast_slice;
use gpu::reference::{
    COMPUTE_INT_COUNT, MATMUL_DIM, RENDER_SIZE, TriVertex, compare_rgba8, count_u32_mismatches,
    cpu_matmul_256, cpu_prefix_sum_histogram, cpu_raster_triangles, fixed_12_triangles,
    generate_mat_pair, generate_u32_input, max_ulp_diff,
};
use gpu::{BackendKind, GpuDevice, all_shader_hashes, shader_hashes};

fn hardware_backends() -> Vec<BackendKind> {
    let mut found = Vec::new();
    for b in [BackendKind::Vulkan, BackendKind::Dx12] {
        if GpuDevice::new(b).is_ok() {
            found.push(b);
        }
    }
    assert!(
        !found.is_empty(),
        "expected at least one hardware wgpu backend (vulkan or dx12)"
    );
    found
}

#[test]
fn backend_names_parse() {
    assert_eq!("vulkan".parse::<BackendKind>().unwrap(), BackendKind::Vulkan);
    assert_eq!("DX12".parse::<BackendKind>().unwrap(), BackendKind::Dx12);
    assert_eq!("gl".parse::<BackendKind>().unwrap(), BackendKind::Gl);
    assert!("metal".parse::<BackendKind>().is_err());
}

#[test]
fn buffer_layout_sizes() {
    assert_eq!(std::mem::size_of::<TriVertex>(), 28);
    assert_eq!(std::mem::align_of::<TriVertex>(), 4);
}

#[test]
fn buffer_roundtrip() {
    for backend in hardware_backends() {
        let dev = GpuDevice::new(backend).unwrap();
        let payload: Vec<u8> = (0..4096_u32).flat_map(|i| i.to_le_bytes()).collect();
        let back = dev.buffer_roundtrip(&payload).unwrap();
        assert_eq!(back, payload, "buffer roundtrip mismatch on {backend}");
    }
}

#[test]
fn cpu_reference_prefix_sum_known_values() {
    let mut input = vec![1_u32; 512];
    for (i, item) in input.iter_mut().enumerate() {
        *item = (i as u32) % 16;
    }
    let (scanned, hist) = cpu_prefix_sum_histogram(&input);
    // First block sums 0..=15 repeated 16 times -> 16 * 120 = 1920 at index 255.
    assert_eq!(scanned[0], 0);
    assert_eq!(scanned[15], 120);
    assert_eq!(scanned[255], 1920);
    // Second block resets local scan at index 256.
    assert_eq!(scanned[256], 0);
    assert_eq!(scanned[511], 1920);
    assert_eq!(hist, [32_u32; 16]);
}

#[test]
fn cpu_reference_matmul_known_values() {
    // 2x2: [[1, 2], [3, 4]] * [[5, 6], [7, 8]] = [[19, 22], [43, 50]]
    let a = [1.0_f32, 2.0, 3.0, 4.0];
    let b = [5.0_f32, 6.0, 7.0, 8.0];
    let c = cpu_matmul_256(&a, &b, 2);
    assert_eq!(c, vec![19.0, 22.0, 43.0, 50.0]);
}

#[test]
fn cpu_reference_raster_known_pixels() {
    let verts = fixed_12_triangles();
    let img = cpu_raster_triangles(RENDER_SIZE, &verts);
    assert_eq!(img.len(), (RENDER_SIZE as usize) * (RENDER_SIZE as usize) * 4);
    // Corner pixel (0, 0) lies outside all 12 centered triangles -> clear color (16, 20, 28, 255).
    assert_eq!(&img[0..4], &[16, 20, 28, 255]);
    let hashes = shader_hashes();
    assert_ne!(hashes[0].1, 0);
    assert_ne!(hashes[1].1, 0);
    assert_ne!(hashes[2].1, 0);
    assert_ne!(hashes[3].1, 0);
}

#[test]
fn every_wgsl_file_validates() {
    let all_hashes = all_shader_hashes();
    assert_eq!(all_hashes.len(), 7);
    for (name, h) in all_hashes {
        assert_ne!(h, 0, "shader {name} had zero hash");
    }
    for backend in hardware_backends() {
        let dev = GpuDevice::new(backend).unwrap();
        dev.validate_wgsl_sources().unwrap();
    }
}

#[test]
fn compute_matches_cpu() {
    let int_in = generate_u32_input(COMPUTE_INT_COUNT);
    let (cpu_scan, cpu_hist) = cpu_prefix_sum_histogram(&int_in);
    let (mat_a, mat_b) = generate_mat_pair(MATMUL_DIM);
    let cpu_mat = cpu_matmul_256(&mat_a, &mat_b, MATMUL_DIM);

    for backend in hardware_backends() {
        let dev = GpuDevice::new(backend).unwrap();
        let (gpu_scan, gpu_hist) = dev.run_compute_int(&int_in).unwrap();
        assert_eq!(
            count_u32_mismatches(&gpu_scan, &cpu_scan),
            0,
            "prefix sum mismatch on {backend}"
        );
        assert_eq!(gpu_hist, cpu_hist, "histogram mismatch on {backend}");

        let gpu_mat = dev
            .run_compute_float(&mat_a, &mat_b, MATMUL_DIM as u32)
            .unwrap();
        let ulp = max_ulp_diff(&gpu_mat, &cpu_mat);
        assert!(
            ulp <= 16,
            "matmul max ULP diff {ulp} exceeded 16 on {backend}"
        );
    }
}

#[test]
fn render_matches_cpu() {
    let verts = fixed_12_triangles();
    let cpu_img = cpu_raster_triangles(RENDER_SIZE, &verts);
    let total_px = (RENDER_SIZE as usize) * (RENDER_SIZE as usize);

    for backend in hardware_backends() {
        let dev = GpuDevice::new(backend).unwrap();
        let gpu_img = dev.run_render_triangles(&verts, RENDER_SIZE).unwrap();
        let (bad_px, worst) = compare_rgba8(&gpu_img, &cpu_img, 2);
        let bad_frac = (bad_px as f64) / (total_px as f64);
        assert!(
            bad_frac <= 0.001,
            "render parity failed on {backend}: bad_px={bad_px}/{total_px} ({bad_frac:.6}), worst_channel_diff={worst}"
        );
    }
}

#[test]
fn parity_compare_detects_one_flipped_value() {
    let mut a = vec![1.0_f32; 16];
    let b = a.clone();
    assert_eq!(max_ulp_diff(&a, &b), 0);
    a[7] = f32::from_bits(a[7].to_bits() + 1);
    assert_eq!(max_ulp_diff(&a, &b), 1);

    let mut rgba_a = vec![100_u8; 64];
    let rgba_b = rgba_a.clone();
    rgba_a[17] = 104;
    let (bad, worst) = compare_rgba8(&rgba_a, &rgba_b, 2);
    assert_eq!(bad, 1);
    assert_eq!(worst, 4);
    assert_eq!(cast_slice::<TriVertex, u8>(&fixed_12_triangles()).len(), 36 * 28);
}

#[test]
fn visbuffer_renders_and_partial_dirty_cluster_update_changes_pixels() {
    use adaptive_geom::{
        CameraView, CutConfig, MutableClusterGrid, SourceMesh, VoxelBrickLod, VoxelGiGrid,
    };
    use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

    let terrain = SourceMesh::terrain_grid(64, 64, 96.0, 14.0);
    let mut grid = MutableClusterGrid::with_chunks(terrain, 16, 16);

    let leaf_bricks: Vec<VoxelBrickLod> = grid.dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| {
            grid.dag.clusters[cid]
                .voxel_brick_idx
                .map(|bi| grid.dag.voxels[bi].clone())
        })
        .collect();
    let mut gi = VoxelGiGrid::new(16, 8, 16, [-52.0, -2.0, -52.0], 6.8);
    gi.inject_bricks(&leaf_bricks);
    gi.propagate_sun_sky_bounce([0.45, 0.85, 0.30], [2.4, 2.25, 1.95], [0.45, 0.65, 0.95], 2);

    let mut renderer = GpuVisBufferRenderer::new().expect("init GpuVisBufferRenderer");
    assert!(!renderer.adapter_name().is_empty());
    renderer.upload_scene(&grid.dag, Some(&gi));

    let width = 320;
    let height = 240;
    let eye = [0.0_f32, 22.0, 28.0];
    let target = [0.0_f32, 7.0, 0.0];
    let dx = target[0] - eye[0];
    let dy = target[1] - eye[1];
    let dz = target[2] - eye[2];
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let view = CameraView {
        eye,
        forward: [dx / len, dy / len, dz / len],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 0.01,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.4,
    };

    let cut_before = grid.dag.select_cut(&view, &cfg);
    assert!(cut_before.active_tris > 0);

    let px_shaded = renderer
        .render(&view, &cut_before, VisDebugMode::Shaded, width, height)
        .expect("render Shaded");
    let px_clusters = renderer
        .render(&view, &cut_before, VisDebugMode::ClusterIds, width, height)
        .expect("render ClusterIds");
    let px_gi = renderer
        .render(&view, &cut_before, VisDebugMode::GiRadiance, width, height)
        .expect("render GiRadiance");

    assert_eq!(px_shaded.len(), (width * height * 4) as usize);
    assert_ne!(px_shaded, px_clusters);
    assert_ne!(px_shaded, px_gi);

    let first_cl: [u8; 4] = px_clusters[0..4].try_into().unwrap();
    let varied_cl = px_clusters
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&px| px != first_cl)
        .count();
    assert!(
        varied_cl > (width * height / 8) as usize,
        "expected ClusterIds mode to rasterize non-empty triangles, got {varied_cl} varied pixels"
    );

    let first_px: [u8; 4] = px_shaded[0..4].try_into().unwrap();
    let varied = px_shaded
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&px| px != first_px)
        .count();
    assert!(
        varied > (width * height / 8) as usize,
        "expected non-empty rendered frame, got {varied} varied pixels"
    );

    // Sculpt a localized hill near the center of the terrain and partially upload ONLY dirty clusters.
    let mut new_positions = grid.mesh.positions.clone();
    let mut new_normals = grid.mesh.normals.clone();
    for (p, n) in new_positions.iter_mut().zip(new_normals.iter_mut()) {
        let r2 = p[0] * p[0] + p[2] * p[2];
        if r2 < 64.0 {
            let w = (1.0 - r2 / 64.0).powi(2);
            p[1] += 10.0 * w;
            *n = [0.25, 0.92, 0.25];
        }
    }
    let dirty_chunks = [[7, 7], [8, 7], [7, 8], [8, 8]];
    let stats = grid.refit_dirty_chunks(&dirty_chunks, &new_positions, &new_normals);
    assert!(stats.clusters_updated > 0);

    let mut dirty_cluster_ids = Vec::new();
    for &[cx, cz] in &dirty_chunks {
        dirty_cluster_ids.extend_from_slice(grid.clusters_in_chunk(cx, cz));
    }
    renderer.update_dirty_clusters(&grid.dag, &dirty_cluster_ids);
    assert_eq!(renderer.partial_upload_count(), 1);
    assert!(renderer.last_partial_upload_bytes() > 0);

    let cut_after = grid.dag.select_cut(&view, &cfg);
    let px_after = renderer
        .render(&view, &cut_after, VisDebugMode::Shaded, width, height)
        .expect("render Shaded after dirty refit");
    let changed_pixels = px_shaded
        .as_chunks::<4>()
        .0
        .iter()
        .zip(px_after.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed_pixels > 50,
        "expected partial dirty cluster update to visibly change rendered pixels (changed={changed_pixels})"
    );
}

#[test]
fn visbuffer_two_pass_gpu_cut_and_dirty_refit_work() {
    use adaptive_geom::{
        CameraView, CutConfig, MutableClusterGrid, SourceMesh, VoxelBrickLod, VoxelGiGrid,
    };
    use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

    let terrain = SourceMesh::terrain_grid(64, 64, 96.0, 14.0);
    let mut grid = MutableClusterGrid::with_chunks(terrain, 16, 16);

    let leaf_bricks: Vec<VoxelBrickLod> = grid.dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| {
            grid.dag.clusters[cid]
                .voxel_brick_idx
                .map(|bi| grid.dag.voxels[bi].clone())
        })
        .collect();
    let mut gi = VoxelGiGrid::new(16, 8, 16, [-52.0, -2.0, -52.0], 6.8);
    gi.inject_bricks(&leaf_bricks);
    gi.propagate_sun_sky_bounce([0.45, 0.85, 0.30], [2.4, 2.25, 1.95], [0.45, 0.65, 0.95], 2);

    let mut renderer = GpuVisBufferRenderer::new().expect("init GpuVisBufferRenderer");
    assert!(renderer.last_dag_cut_stats().is_none());
    renderer.upload_scene(&grid.dag, Some(&gi));

    let width = 320;
    let height = 240;
    let eye = [0.0_f32, 22.0, 28.0];
    let target = [0.0_f32, 7.0, 0.0];
    let dx = target[0] - eye[0];
    let dy = target[1] - eye[1];
    let dz = target[2] - eye[2];
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let view = CameraView {
        eye,
        forward: [dx / len, dy / len, dz / len],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 0.5,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.4,
    };

    let (px_frame1, stats1) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, width, height)
        .expect("render_gpu_driven_two_pass frame 1");
    assert_eq!(px_frame1.len(), (width * height * 4) as usize);
    assert_eq!(renderer.last_dag_cut_stats(), Some(stats1));
    assert!(
        stats1.total_on_cut > 0,
        "expected non-zero GPU DAG cut clusters, got {stats1:?}"
    );
    assert!(
        stats1.hw_clusters + stats1.sw_clusters + stats1.voxel_bricks > 0,
        "expected surviving routed primitives on GPU cut, got {stats1:?}"
    );

    let first_px: [u8; 4] = px_frame1[0..4].try_into().unwrap();
    let varied1 = px_frame1
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&px| px != first_px)
        .count();
    assert!(
        varied1 > (width * height / 8) as usize,
        "expected two-pass render to draw non-empty pixels, got {varied1}"
    );

    // Second frame reuses cached Hi-Z pyramid from frame 1.
    let (px_frame2, stats2) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::ClusterIds, width, height)
        .expect("render_gpu_driven_two_pass frame 2");
    assert_eq!(renderer.last_dag_cut_stats(), Some(stats2));
    assert_ne!(px_frame1, px_frame2);

    // Sculpt a pronounced peak at the center and verify two-pass reflects it immediately.
    let mut new_positions = grid.mesh.positions.clone();
    let mut new_normals = grid.mesh.normals.clone();
    for (p, n) in new_positions.iter_mut().zip(new_normals.iter_mut()) {
        let r2 = p[0] * p[0] + p[2] * p[2];
        if r2 < 64.0 {
            let w = (1.0 - r2 / 64.0).powi(2);
            p[1] += 12.0 * w;
            *n = [0.25, 0.92, 0.25];
        }
    }
    let dirty_chunks = [[7, 7], [8, 7], [7, 8], [8, 8]];
    let refit = grid.refit_dirty_chunks(&dirty_chunks, &new_positions, &new_normals);
    assert!(refit.clusters_updated > 0);
    let mut dirty_cluster_ids = Vec::new();
    for &[cx, cz] in &dirty_chunks {
        dirty_cluster_ids.extend_from_slice(grid.clusters_in_chunk(cx, cz));
    }
    renderer.update_dirty_clusters(&grid.dag, &dirty_cluster_ids);
    assert!(renderer.last_partial_upload_bytes() > 0);

    let (px_after, stats_after) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, width, height)
        .expect("render_gpu_driven_two_pass after dirty refit");
    assert!(stats_after.total_on_cut > 0);
    let changed_pixels = px_frame1
        .as_chunks::<4>()
        .0
        .iter()
        .zip(px_after.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed_pixels > 50,
        "expected dirty cluster sync to update two-pass pixels immediately (changed={changed_pixels})"
    );
}

#[test]
fn visbuffer_instanced_scene_renders_multiple_instances() {
    use adaptive_geom::{
        BiomePropKind, CameraView, ClusterDag, CutConfig, DagScene, ParametricSolidKind,
        SourceMesh,
    };
    use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

    let solid = SourceMesh::parametric_solid(
        ParametricSolidKind::FilletedBracket,
        [2.4, 2.0, 2.4],
        0.25,
        4,
    )
    .expect("parametric solid");
    let prop = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 42);

    let solid_dag = ClusterDag::build(&solid);
    let prop_dag = ClusterDag::build(&prop);

    let mut scene = DagScene::new();
    let solid_id = scene.add_mesh("bracket", solid_dag);
    let prop_id = scene.add_mesh("pine", prop_dag);

    // Place 6 rotated, scaled, and color-tinted instances sharing 2 unique DAGs.
    scene
        .add_instance_trs(1, solid_id, [-5.0, 0.0, 0.0], 0.25, 1.4, [0.95, 0.30, 0.25])
        .unwrap();
    scene
        .add_instance_trs(2, solid_id, [0.0, 0.0, -2.0], 1.1, 1.2, [0.25, 0.85, 0.35])
        .unwrap();
    scene
        .add_instance_trs(3, solid_id, [5.0, 0.0, 0.5], 2.0, 1.5, [0.25, 0.45, 0.95])
        .unwrap();
    scene
        .add_instance_trs(4, prop_id, [-3.0, 0.0, 4.0], 0.5, 1.1, [0.90, 0.90, 0.40])
        .unwrap();
    scene
        .add_instance_trs(5, prop_id, [3.0, 0.0, 4.0], 1.7, 1.3, [0.85, 0.55, 0.95])
        .unwrap();
    scene
        .add_instance_trs(6, prop_id, [0.0, 0.0, 5.5], 2.5, 1.0, [0.95, 0.95, 0.95])
        .unwrap();

    assert!(scene.total_instanced_tri_count() > scene.unique_source_tri_count());

    let mut renderer = GpuVisBufferRenderer::new().expect("init GpuVisBufferRenderer");
    renderer.upload_instanced_scene(&scene, None);

    let width = 320;
    let height = 240;
    let eye = [0.0_f32, 9.0, 18.0];
    let target = [0.0_f32, 1.0, 1.0];
    let dx = target[0] - eye[0];
    let dy = target[1] - eye[1];
    let dz = target[2] - eye[2];
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let view = CameraView {
        eye,
        forward: [dx / len, dy / len, dz / len],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 0.8,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 1.5,
        subpixel_cull_px: 0.4,
    };

    let (px_shaded, stats1) = renderer
        .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::Shaded, width, height)
        .expect("render_instanced_two_pass Shaded");
    assert_eq!(px_shaded.len(), (width * height * 4) as usize);
    assert_eq!(renderer.last_dag_cut_stats(), Some(stats1));
    assert!(
        stats1.total_on_cut >= 6,
        "expected cut clusters across all 6 visible instances, got {stats1:?}"
    );
    assert!(
        stats1.hw_clusters + stats1.sw_clusters + stats1.voxel_bricks > 0,
        "expected routed primitives across instanced scene, got {stats1:?}"
    );

    let first_px: [u8; 4] = px_shaded[0..4].try_into().unwrap();
    let varied_shaded = px_shaded
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&px| px != first_px)
        .count();
    assert!(
        varied_shaded > (width * height / 16) as usize,
        "expected instanced scene to cover significant screen pixels, got {varied_shaded}"
    );

    // Second pass with Hi-Z active and ClusterIds debug mode.
    let (px_ids, stats2) = renderer
        .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::ClusterIds, width, height)
        .expect("render_instanced_two_pass ClusterIds");
    assert_eq!(renderer.last_dag_cut_stats(), Some(stats2));
    assert_ne!(px_shaded, px_ids);

    // Verify voxel-brick mode also renders cleanly when zoomed far out.
    let far_view = CameraView {
        eye: [0.0, 90.0, 180.0],
        forward: [0.0, -90.0 / (90.0_f32.hypot(180.0)), -180.0 / (90.0_f32.hypot(180.0))],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let (px_far, stats_far) = renderer
        .render_instanced_two_pass(&scene, &far_view, &cfg, VisDebugMode::VoxelBricks, width, height)
        .expect("render_instanced_two_pass far VoxelBricks");
    assert_eq!(px_far.len(), (width * height * 4) as usize);
    assert!(stats_far.total_on_cut > 0);
}

#[test]
fn visbuffer_single_instance_multi_mesh_does_not_render_unreferenced_mesh0() {
    use adaptive_geom::{
        CameraView, ClusterDag, CutConfig, DagScene, ParametricSolidKind, SourceMesh,
    };
    use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

    let mesh0 = SourceMesh::parametric_solid(
        ParametricSolidKind::ChamferedBlock,
        [8.0, 8.0, 8.0],
        0.5,
        3,
    )
    .expect("mesh0");
    let mesh1 = SourceMesh::icosphere(2, 2.0);
    let dag0 = ClusterDag::build(&mesh0);
    let dag1 = ClusterDag::build(&mesh1);
    let mesh1_clusters = dag1.clusters.len() as u32;

    // Scene A: mesh 0 + mesh 1 registered, 1 instance referencing mesh 1 only.
    let mut scene_multi = DagScene::new();
    let _id0 = scene_multi.add_mesh("block0", dag0);
    let id1 = scene_multi.add_mesh("sphere1", dag1.clone());
    scene_multi
        .add_instance_trs(1, id1, [0.0, 0.0, 0.0], 0.0, 1.0, [0.2, 0.6, 1.0])
        .expect("add mesh1 instance");

    // Reference Scene B: only mesh 1 registered, 1 identical instance.
    let mut scene_ref = DagScene::new();
    let ref_id = scene_ref.add_mesh("sphere1", dag1);
    scene_ref
        .add_instance_trs(1, ref_id, [0.0, 0.0, 0.0], 0.0, 1.0, [0.2, 0.6, 1.0])
        .expect("add ref instance");

    let view = CameraView {
        eye: [0.0, 0.0, 12.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: 160,
        viewport_h: 120,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 0.05,
        ..CutConfig::default()
    };

    let mut r_multi = GpuVisBufferRenderer::new().expect("init multi renderer");
    r_multi.upload_instanced_scene(&scene_multi, None);
    let (px_multi, stats_multi) = r_multi
        .render_instanced_two_pass(&scene_multi, &view, &cfg, VisDebugMode::Shaded, 160, 120)
        .expect("render multi");

    let mut r_ref = GpuVisBufferRenderer::new().expect("init ref renderer");
    r_ref.upload_instanced_scene(&scene_ref, None);
    let (px_ref, stats_ref) = r_ref
        .render_instanced_two_pass(&scene_ref, &view, &cfg, VisDebugMode::Shaded, 160, 120)
        .expect("render ref");

    assert!(
        stats_multi.total_on_cut <= mesh1_clusters,
        "unreferenced mesh 0 clusters evaluated spuriously: total_on_cut={} > mesh1_clusters={mesh1_clusters} (multi={stats_multi:?}, ref={stats_ref:?})",
        stats_multi.total_on_cut
    );
    assert_eq!(stats_multi, stats_ref);
    assert_eq!(px_multi, px_ref);
}

#[test]
fn visbuffer_live_albedo_texture_and_sun_direction_change_pixels() {
    use adaptive_geom::{CameraView, ClusterDag, CutConfig, SourceMesh, VoxelGiGrid};
    use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};

    let sphere = SourceMesh::icosphere(2, 2.5);
    let dag = ClusterDag::build(&sphere);
    let mut gi = VoxelGiGrid::new(8, 8, 8, [-4.0, -4.0, -4.0], 1.2);
    gi.propagate_sun_sky_bounce([0.45, 0.85, 0.30], [2.4, 2.25, 1.95], [0.45, 0.65, 0.95], 2);

    let mut renderer = GpuVisBufferRenderer::new().expect("init renderer");
    renderer.upload_scene(&dag, Some(&gi));

    let view = CameraView {
        eye: [0.0, 0.0, 7.5],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 55.0_f32.to_radians(),
        viewport_w: 160,
        viewport_h: 120,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 0.2,
        ..CutConfig::default()
    };

    let (px_base, _) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, 160, 120)
        .expect("render baseline");

    // Non-256-aligned 64x64 RGBA8 texture upload
    let mut tex = vec![0_u8; 64 * 64 * 4];
    for y in 0..64 {
        for x in 0..64 {
            let idx = (y * 64 + x) * 4;
            let checker = ((x / 8) + (y / 8)) % 2 == 0;
            tex[idx] = if checker { 240 } else { 30 };
            tex[idx + 1] = if checker { 60 } else { 220 };
            tex[idx + 2] = 40;
            tex[idx + 3] = 255;
        }
    }
    renderer
        .set_albedo_texture_rgba8(64, 64, &tex, 0.85, 0.35)
        .expect("upload 64x64 RGBA8 texture");
    let (px_tex, _) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, 160, 120)
        .expect("render with live albedo texture");
    assert_ne!(px_base, px_tex, "albedo texture upload must visibly alter pixels");

    renderer.set_sun_direction([-0.8, 0.2, -0.5]);
    gi.propagate_sun_sky_bounce([-0.8, 0.2, -0.5], [2.4, 1.4, 0.9], [0.35, 0.45, 0.75], 2);
    renderer.update_gi_grid(&gi);
    let (px_sun, _) = renderer
        .render_gpu_driven_two_pass(&view, &cfg, VisDebugMode::Shaded, 160, 120)
        .expect("render with updated sun & GI");
    assert_ne!(px_tex, px_sun, "sun direction & GI update must visibly alter pixels");
}

#[test]
fn surface_blit_wgsl_validates_and_rejects_null_hwnd() {
    use gpu::{SURFACE_BLIT_WGSL, SurfacePresenter};

    assert!(SURFACE_BLIT_WGSL.contains("vs_main"));
    assert!(SURFACE_BLIT_WGSL.contains("fs_main"));
    assert!(SurfacePresenter::from_win32_hwnd(0, 0, 320, 240).is_err());

    for backend in hardware_backends() {
        let dev = GpuDevice::new(backend).unwrap();
        dev.validate_wgsl_sources().unwrap();
    }
}

#[cfg(windows)]
#[test]
fn surface_presenter_presents_rgba8_to_offscreen_win32_hwnd() {
    use gpu::SurfacePresenter;
    use std::ffi::c_void;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        wnd_proc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
        cls_extra: i32,
        wnd_extra: i32,
        instance: isize,
        icon: isize,
        cursor: isize,
        background: isize,
        menu_name: *const u16,
        class_name: *const u16,
        icon_sm: isize,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: *mut c_void,
        ) -> isize;
        fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        fn DestroyWindow(hwnd: isize) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    let cls: Vec<u16> = "BroadswordGpuSurfaceTestWnd\0".encode_utf16().collect();
    let title: Vec<u16> = "GpuSurfaceTest\0".encode_utf16().collect();
    // SAFETY: Passing null returns the HINSTANCE of the current executable module.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WndClassExW {
        cb_size: std::mem::size_of::<WndClassExW>() as u32,
        style: 0,
        wnd_proc: Some(DefWindowProcW),
        cls_extra: 0,
        wnd_extra: 0,
        instance,
        icon: 0,
        cursor: 0,
        background: 0,
        menu_name: std::ptr::null(),
        class_name: cls.as_ptr(),
        icon_sm: 0,
    };
    // SAFETY: `wc` is fully initialized with valid static UTF-16 `cls` and `DefWindowProcW` callback.
    unsafe {
        let _ = RegisterClassExW(&wc);
    }
    // SAFETY: `cls` and `title` are NUL-terminated UTF-16 strings and `instance` is valid.
    let hwnd = unsafe {
        CreateWindowExW(
            0x0800_0080, // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
            cls.as_ptr(),
            title.as_ptr(),
            0x00C0_0000, // WS_CAPTION
            -32000,
            -32000,
            160,
            120,
            0,
            0,
            instance,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(hwnd, 0);
    // SAFETY: `hwnd` was just created and verified non-null.
    unsafe {
        ShowWindow(hwnd, 4); // SW_SHOWNOACTIVATE
    }

    let res = SurfacePresenter::from_win32_hwnd(hwnd, instance, 160, 120);
    match res {
        Ok(mut presenter) => {
            let mut rgba = vec![0_u8; 160 * 120 * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [32, 96, 192, 255];
            }
            presenter
                .present_rgba8(&rgba, 160, 120)
                .expect("present 160x120 rgba8");
            presenter.resize(200, 150).expect("resize surface");
            let rgba2 = vec![128_u8; 200 * 150 * 4];
            presenter
                .present_rgba8(&rgba2, 200, 150)
                .expect("present resized 200x150 rgba8");
            assert_eq!(presenter.size(), (200, 150));
            println!(
                "surface_presenter ok backend={} adapter={} format={:?}",
                presenter.backend(),
                presenter.adapter_name(),
                presenter.surface_format()
            );
        }
        Err(e) => {
            panic!("SurfacePresenter failed on offscreen Win32 HWND: {e}");
        }
    }

    // SAFETY: `hwnd` is a valid window owned by this thread and `SurfacePresenter` was dropped or finishes cleanly.
    unsafe {
        DestroyWindow(hwnd);
    }
}

#[test]
fn dx12_compiler_discovery_honors_choice_and_finds_paired_dlls() {
    assert!(matches!(
        gpu::discover_dx12_compiler_from_choice(Some("fxc")),
        wgpu::Dx12Compiler::Fxc
    ));
    assert!(matches!(
        gpu::discover_dx12_compiler_from_choice(Some("unknown-value")),
        wgpu::Dx12Compiler::Fxc
    ));
    assert!(matches!(
        gpu::discover_dx12_compiler_from_choice(Some("staticdxc")),
        wgpu::Dx12Compiler::StaticDxc | wgpu::Dx12Compiler::Fxc
    ));
    match gpu::discover_dx12_compiler_from_choice(Some("dynamicdxc")) {
        wgpu::Dx12Compiler::DynamicDxc { dxc_path } => {
            let dxc = std::path::Path::new(&dxc_path);
            assert!(dxc.is_file(), "missing {dxc_path}");
            assert!(dxc.with_file_name("dxil.dll").is_file(), "no dxil.dll beside {dxc_path}");
        }
        wgpu::Dx12Compiler::Fxc => {}
        other => panic!("unexpected compiler variant: {other:?}"),
    }
}

#[test]
fn a_dx12_software_adapter_gets_fxc_unless_a_compiler_was_asked_for() {
    use wgpu::{Backend, DeviceType};
    let warp = "Microsoft Basic Render Driver";
    let needs = gpu::dx12_needs_fxc;
    assert!(needs(Backend::Dx12, DeviceType::Cpu, warp, None));
    assert!(needs(Backend::Dx12, DeviceType::Cpu, warp, Some("")));
    assert!(!needs(Backend::Dx12, DeviceType::Cpu, warp, Some("dxc")));
    let card = "NVIDIA GeForce RTX 4050 Laptop GPU";
    assert!(!needs(Backend::Dx12, DeviceType::DiscreteGpu, card, None));
    assert!(!needs(Backend::Vulkan, DeviceType::Cpu, "llvmpipe (LLVM 19.1.1)", None));
}

#[test]
fn shared_context_is_reused_across_render_and_compute_subsystems() {
    use gpu::compute_rt::GpuPathTracer;
    use gpu::nedo_compute::{NedoComputeTier, NedoGpuContext};
    use gpu::ray_query::RayQueryService;
    use gpu::rt_types::RayTracingBackend;
    use gpu::visbuffer::GpuVisBufferRenderer;
    use std::sync::Arc;

    let ctx = gpu::shared_context().expect("shared_context");
    let vis = GpuVisBufferRenderer::new().expect("GpuVisBufferRenderer::new");
    let pt = GpuPathTracer::new().expect("GpuPathTracer::new");
    let rq = RayQueryService::new(RayTracingBackend::Auto).expect("RayQueryService::new");
    let nedo = NedoGpuContext::new(NedoComputeTier::Auto).expect("NedoGpuContext::new");

    assert!(Arc::ptr_eq(&ctx, vis.context()), "VisBufferRenderer should reuse shared GpuContext");
    assert!(Arc::ptr_eq(&ctx, pt.context()), "GpuPathTracer should reuse shared GpuContext");
    assert!(Arc::ptr_eq(&ctx, rq.context()), "RayQueryService should reuse shared GpuContext");
    assert!(Arc::ptr_eq(&ctx, &nedo.context), "NedoGpuContext should reuse shared GpuContext");
    assert_eq!(vis.is_software_fallback(), ctx.is_software_fallback());
    assert_eq!(pt.backend_label(), ctx.backend_label());
    assert_eq!(rq.backend_label(), ctx.backend_label());
}

#[test]
fn software_fallback_detection_labels_and_hardware_guard_fail_closed() {
    use gpu::{AdapterSummary, BackendKind, GpuContext, GpuContextOptions, GpuError};

    let backend = if cfg!(windows) {
        BackendKind::Dx12
    } else {
        BackendKind::Vulkan
    };
    if std::env::var_os("BROAD_GPU_WARP_FAIL_CLOSED_PROBE").is_some() {
        let res = GpuContext::new(GpuContextOptions {
            preferred_backend: Some(backend),
            required_features: wgpu::Features::empty(),
            require_hardware: true,
        });
        match res {
            Err(GpuError::HardwareAdapterRequired { found }) => {
                assert_eq!(found.backend, backend);
                assert_eq!(found.name, std::env::var("WGPU_ADAPTER_NAME").unwrap());
                assert!(found.is_software_fallback);
                assert!(
                    found.backend_label().contains("software-emulation"),
                    "expected explicit software-emulation label, got {}",
                    found.backend_label()
                );
                return;
            }
            Err(other) => {
                panic!("expected HardwareAdapterRequired on {backend} probe, got Err({other})")
            }
            Ok(ctx) => panic!(
                "expected HardwareAdapterRequired when probing {backend} with require_hardware=true, got Ok({})",
                ctx.backend_label()
            ),
        }
    }

    assert!(gpu::is_software_adapter_info(
        wgpu::DeviceType::Cpu,
        "Unknown CPU"
    ));
    assert!(gpu::is_software_adapter_info(
        wgpu::DeviceType::Other,
        "Microsoft Basic Render Driver"
    ));
    assert!(gpu::is_software_adapter_info(
        wgpu::DeviceType::Other,
        "llvmpipe (LLVM 15.0.7, 256 bits)"
    ));
    assert!(gpu::is_software_adapter_info(
        wgpu::DeviceType::Other,
        "SwiftShader Device (Subzero)"
    ));
    assert!(!gpu::is_software_adapter_info(
        wgpu::DeviceType::DiscreteGpu,
        "NVIDIA GeForce RTX 4050 Laptop GPU"
    ));

    let sw_summary = AdapterSummary {
        backend: BackendKind::Dx12,
        name: "Microsoft Basic Render Driver".into(),
        device_type: "Cpu".into(),
        vendor: 0x1414,
        device: 0x8c,
        driver: "WARP".into(),
        is_software_fallback: true,
    };
    assert!(sw_summary.backend_label().contains("software-emulation"));

    let hw_summary = AdapterSummary {
        backend: BackendKind::Vulkan,
        name: "NVIDIA GeForce RTX 4050 Laptop GPU".into(),
        device_type: "DiscreteGpu".into(),
        vendor: 0x10de,
        device: 0x28e1,
        driver: "NVIDIA".into(),
        is_software_fallback: false,
    };
    assert!(!hw_summary.backend_label().contains("software-emulation"));

    let adapter = if cfg!(windows) {
        "Microsoft Basic Render Driver".to_owned()
    } else {
        gpu::list_backends()
            .into_iter()
            .find(|a| a.backend == backend && a.is_software_fallback)
            .expect("software Vulkan adapter for the hardware rejection probe")
            .name
    };
    let exe = std::env::current_exe().expect("current_exe");
    let status = std::process::Command::new(exe)
        .arg("--exact")
        .arg("software_fallback_detection_labels_and_hardware_guard_fail_closed")
        .env("BROAD_GPU_WARP_FAIL_CLOSED_PROBE", "1")
        .env("WGPU_BACKEND", backend.as_str())
        .env("WGPU_ADAPTER_NAME", adapter)
        .status()
        .expect("spawn child software adapter probe");
    assert!(
        status.success(),
        "child {backend} require_hardware=true fail-closed probe failed: {status:?}"
    );
}
