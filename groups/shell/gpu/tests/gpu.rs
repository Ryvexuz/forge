use bytemuck::cast_slice;
use gpu::reference::{
    COMPUTE_INT_COUNT, MATMUL_DIM, RENDER_SIZE, TriVertex, compare_rgba8, count_u32_mismatches,
    cpu_matmul_256, cpu_prefix_sum_histogram, cpu_raster_triangles, fixed_12_triangles,
    generate_mat_pair, generate_u32_input, max_ulp_diff,
};
use gpu::{BackendKind, GpuDevice, shader_hashes};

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
