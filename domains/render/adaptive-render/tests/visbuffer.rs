use std::path::Path;

use adaptive_geom::{CameraView, ClusterDag, CutConfig, CutSelection, SourceMesh, VoxelBrickLod, VoxelGiGrid};
use adaptive_render::{AdaptiveVisRenderer, VisDebugMode};

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / l, v[1] / l, v[2] / l]
}

fn count_diff_bytes(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .filter(|(pa, pb)| pa != pb)
        .count()
}

#[test]
fn adr_0004_manifest_and_structure() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest_text =
        std::fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");

    // Verify ADR 0005: only core/* (adaptive-geom) and strictly allowed external deps.
    assert!(
        !manifest_text.contains("../../../../"),
        "forbidden relative path escaping forge workspace"
    );
    assert!(
        !manifest_text.contains("domains/")
            && !manifest_text.contains("host/")
            && !manifest_text.contains("groups/"),
        "forbidden cross-domain or host dependency in Cargo.toml"
    );
    assert!(
        manifest_text.contains("../../../core/adaptive-geom"),
        "adaptive-geom must reference core/adaptive-geom"
    );
    assert!(
        manifest_text.contains("../../../platform/gpu"),
        "gpu must reference platform/gpu"
    );

    let deps_block = manifest_text
        .split("[dependencies]")
        .nth(1)
        .expect("[dependencies] section must exist");

    let mut dep_names: Vec<String> = deps_block
        .lines()
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split('=').next().map(|k| k.trim().to_owned()))
        .collect();
    dep_names.sort();

    assert_eq!(
        dep_names,
        vec![
            "adaptive-geom".to_owned(),
            "bytemuck".to_owned(),
            "gpu".to_owned(),
            "pollster".to_owned(),
            "wgpu".to_owned(),
        ]
    );

    assert!(manifest_dir.join("shaders/visbuffer.wgsl").is_file());
    assert!(manifest_dir.join("src/lib.rs").is_file());
    assert!(manifest_dir.join("examples/visbuffer_bench.rs").is_file());
}

#[test]
fn visbuffer_modes_produce_distinct_nonempty_frames_and_repeat_determinism() {
    let terrain = SourceMesh::terrain_grid(64, 64, 160.0, 22.0);
    let canopy = SourceMesh::canopy_forest(48, 7);
    let dag = ClusterDag::build_multi(&[&terrain, &canopy]);

    let leaf_bricks: Vec<VoxelBrickLod> = dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| dag.clusters[cid].voxel_brick_idx.map(|bi| dag.voxels[bi].clone()))
        .collect();
    let mut gi = VoxelGiGrid::new(24, 12, 24, [-90.0, -5.0, -90.0], 7.5);
    gi.inject_bricks(&leaf_bricks);
    gi.propagate_sun_sky_bounce([0.55, 0.78, 0.30], [3.5, 3.2, 2.7], [0.45, 0.65, 0.95], 2);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer
        .upload_scene(&dag, Some(&gi))
        .expect("upload scene + GI");

    let width = 320;
    let height = 240;
    let eye = [0.0, 48.0, 115.0];
    let target = [0.0, 12.0, 0.0];
    let view = CameraView {
        eye,
        forward: normalize3([target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 3.5,
        subpixel_cull_px: 0.5,
    };
    let cut = dag.select_cut(&view, &cfg);
    assert!(
        cut.active_tris > 0 || !cut.voxel_bricks.is_empty(),
        "cut must produce visible primitives"
    );

    let f_shaded = renderer
        .render(&view, &cut, VisDebugMode::Shaded, width, height)
        .expect("render Shaded");
    let f_clusters = renderer
        .render(&view, &cut, VisDebugMode::ClusterIds, width, height)
        .expect("render ClusterIds");
    let f_voxels = renderer
        .render(&view, &cut, VisDebugMode::VoxelBricks, width, height)
        .expect("render VoxelBricks");
    let f_gi = renderer
        .render(&view, &cut, VisDebugMode::GiRadiance, width, height)
        .expect("render GiRadiance");

    // Deterministic repeat check on Shaded and ClusterIds.
    let f_shaded_repeat = renderer
        .render(&view, &cut, VisDebugMode::Shaded, width, height)
        .expect("repeat render Shaded");
    assert_eq!(
        f_shaded.pixels, f_shaded_repeat.pixels,
        "Shaded render must be deterministic across repeated calls"
    );

    let f_clusters_repeat = renderer
        .render(&view, &cut, VisDebugMode::ClusterIds, width, height)
        .expect("repeat render ClusterIds");
    assert_eq!(
        f_clusters.pixels, f_clusters_repeat.pixels,
        "ClusterIds render must be deterministic across repeated calls"
    );

    // Every frame must have expected byte length and non-trivial pixel variance (not flat/empty).
    let frames = [&f_shaded, &f_clusters, &f_voxels, &f_gi];
    for (idx, frame) in frames.iter().enumerate() {
        assert_eq!(frame.pixels.len(), (width * height * 4) as usize);
        let first: [u8; 4] = frame.pixels[0..4].try_into().unwrap();
        let varied = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|&&px| px != first)
            .count();
        assert!(
            varied > (width * height / 8) as usize,
            "mode {idx} produced nearly empty/flat frame ({varied} varied pixels)"
        );
    }

    // All 4 modes must be pairwise distinct over substantial screen area.
    let min_diff = (width * height / 10) as usize;
    for i in 0..frames.len() {
        for j in (i + 1)..frames.len() {
            let diff = count_diff_bytes(&frames[i].pixels, &frames[j].pixels);
            assert!(
                diff > min_diff,
                "modes {i} and {j} are not sufficiently distinct (only {diff} differing pixels)"
            );
        }
    }
}

#[test]
fn visbuffer_near_to_far_engages_voxels() {
    let ico = SourceMesh::icosphere(4, 15.0);
    let dag = ClusterDag::build(&ico);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer.upload_scene(&dag, None).expect("upload icosphere");

    let width = 320;
    let height = 240;
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.4,
    };

    // Near camera: geometry routed through triangle clusters, zero voxel bricks.
    let near_view = CameraView {
        eye: [0.0, 0.0, 36.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let near_cut = dag.select_cut(&near_view, &cfg);
    assert!(
        near_cut.active_tris > 0,
        "near camera must engage active triangles"
    );
    assert!(
        near_cut.voxel_bricks.is_empty(),
        "near camera should not use far-field voxel bricks"
    );

    let near_vox_mode = renderer
        .render(&near_view, &near_cut, VisDebugMode::VoxelBricks, width, height)
        .expect("render near VoxelBricks");
    // In VoxelBricks mode when only triangles are present, non-background pixels are muted grayscale (R ~= G ~= B).
    let near_colored_voxels = near_vox_mode
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            let max_c = px[0].max(px[1]).max(px[2]);
            let min_c = px[0].min(px[1]).min(px[2]);
            max_c - min_c > 25
        })
        .count();
    assert_eq!(
        near_colored_voxels, 0,
        "near view should have zero highlighted voxel-brick pixels"
    );

    // Far camera: geometry transitions to VoxelBrickLod splats/rays on GPU.
    let far_view = CameraView {
        eye: [0.0, 0.0, 950.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: false,
    };
    let far_cut = dag.select_cut(&far_view, &cfg);
    assert!(
        !far_cut.voxel_bricks.is_empty(),
        "far camera must engage voxel bricks"
    );
    assert!(
        far_cut.active_tris < near_cut.active_tris,
        "far cut active_tris ({}) must drop below near ({})",
        far_cut.active_tris,
        near_cut.active_tris
    );

    let far_vox_mode = renderer
        .render(&far_view, &far_cut, VisDebugMode::VoxelBricks, width, height)
        .expect("render far VoxelBricks");
    // Far VoxelBricks mode highlights hit voxel bricks in vivid orange/cyan (high chroma).
    let far_colored_voxels = far_vox_mode
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            let max_c = px[0].max(px[1]).max(px[2]);
            let min_c = px[0].min(px[1]).min(px[2]);
            max_c - min_c > 25
        })
        .count();
    assert!(
        far_colored_voxels > 0,
        "far view must render highlighted VoxelBrickLod pixels on GPU"
    );
}

fn make_xy_wall(x0: f32, x1: f32, y0: f32, y1: f32, z: f32, nx: usize, ny: usize) -> SourceMesh {
    let mut positions = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut normals = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut colors = Vec::with_capacity((nx + 1) * (ny + 1));
    for iy in 0..=ny {
        let v = iy as f32 / ny as f32;
        let y = y0 + (y1 - y0) * v;
        for ix in 0..=nx {
            let u = ix as f32 / nx as f32;
            let x = x0 + (x1 - x0) * u;
            positions.push([x, y, z]);
            normals.push([0.0, 0.0, 1.0]);
            colors.push([0.75, 0.72, 0.68]);
        }
    }
    let mut indices = Vec::with_capacity(nx * ny * 2);
    let stride = nx + 1;
    for iy in 0..ny {
        for ix in 0..nx {
            let i00 = (iy * stride + ix) as u32;
            let i10 = (iy * stride + ix + 1) as u32;
            let i01 = ((iy + 1) * stride + ix) as u32;
            let i11 = ((iy + 1) * stride + ix + 1) as u32;
            indices.push([i00, i10, i11]);
            indices.push([i00, i11, i01]);
        }
    }
    SourceMesh {
        positions,
        normals,
        colors,
        indices,
        is_foliage: false,
    }
}

fn translate_mesh(mut mesh: SourceMesh, dx: f32, dy: f32, dz: f32) -> SourceMesh {
    for p in &mut mesh.positions {
        p[0] += dx;
        p[1] += dy;
        p[2] += dz;
    }
    mesh
}

#[test]
fn gpu_frustum_culling_rejects_behind_camera_clusters() {
    let front = translate_mesh(SourceMesh::icosphere(3, 6.0), 0.0, 0.0, 10.0);
    let behind = translate_mesh(SourceMesh::icosphere(3, 6.0), 0.0, 0.0, 120.0);
    let far_left = translate_mesh(SourceMesh::icosphere(3, 6.0), -180.0, 0.0, 10.0);
    let dag = ClusterDag::build_multi(&[&front, &behind, &far_left]);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer.upload_scene(&dag, None).expect("upload scene");

    let view = CameraView {
        eye: [0.0, 0.0, 50.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 320,
        viewport_h: 240,
        enable_frustum: true,
        enable_backface: true,
    };

    let all_ids: Vec<u32> = (0..dag.clusters.len() as u32).collect();
    let (mask, stats) = renderer
        .gpu_cull_clusters(&view, &all_ids, false)
        .expect("gpu frustum cull");

    assert_eq!(stats.total_clusters, all_ids.len() as u32);
    assert!(stats.visible_clusters > 0, "front clusters must remain visible");
    assert!(
        stats.frustum_culled > 0,
        "behind/off-frustum clusters must be culled on GPU"
    );
    assert_eq!(stats.hiz_culled, 0);

    for (&cid, &vis) in all_ids.iter().zip(mask.iter()) {
        let c = &dag.clusters[cid as usize];
        if c.sphere_center[2] > 90.0 {
            assert_eq!(vis, 0, "cluster behind camera at z={} must be culled", c.sphere_center[2]);
        }
        if c.sphere_center[0].abs() < 20.0 && c.sphere_center[2] < 30.0 {
            assert_eq!(vis, 1, "cluster in center frustum must remain visible");
        }
    }
}

#[test]
fn gpu_hiz_occlusion_culls_wall_hidden_clusters_and_preserves_image() {
    let wall = make_xy_wall(-16.0, 16.0, -16.0, 16.0, 10.0, 16, 16);
    let hidden_back = translate_mesh(SourceMesh::icosphere(3, 5.0), 0.0, 0.0, -25.0);
    let visible_side = translate_mesh(SourceMesh::icosphere(2, 3.5), 22.0, 0.0, 10.0);
    let dag = ClusterDag::build_multi(&[&wall, &hidden_back, &visible_side]);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer.upload_scene(&dag, None).expect("upload occluder scene");

    let width = 320;
    let height = 240;
    let view = CameraView {
        eye: [0.0, 0.0, 50.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };

    // Pass 1: render occluder wall + visible side object only -> build Hi-Z depth pyramid.
    let occluder_clusters: Vec<usize> = dag.levels[0]
        .cluster_ids
        .iter()
        .copied()
        .filter(|&cid| dag.clusters[cid].sphere_center[2] >= 0.0)
        .collect();
    assert!(!occluder_clusters.is_empty());
    let wall_cut = CutSelection {
        hw_clusters: occluder_clusters.clone(),
        sw_clusters: Vec::new(),
        voxel_bricks: Vec::new(),
        culled_frustum: 0,
        culled_backface: 0,
        culled_subpixel: 0,
        active_tris: occluder_clusters.iter().map(|&c| dag.clusters[c].tris.len()).sum(),
    };

    let ref_frame = renderer
        .render(&view, &wall_cut, VisDebugMode::Shaded, width, height)
        .expect("render occluder wall");
    renderer.build_hiz_pyramid().expect("build Hi-Z pyramid");
    assert!(renderer.has_valid_hiz());

    // Now test Hi-Z occlusion culling across ALL leaf clusters (wall + hidden_back + visible_side).
    let leaf_ids_u32: Vec<u32> = dag.levels[0].cluster_ids.iter().map(|&id| id as u32).collect();
    let (mask, stats) = renderer
        .gpu_cull_clusters(&view, &leaf_ids_u32, true)
        .expect("gpu Hi-Z cull");

    assert!(
        stats.hiz_culled > 0,
        "hidden sphere behind solid wall must be Hi-Z occluded (stats={stats:?})"
    );
    assert!(
        stats.visible_clusters > 0,
        "wall + side sphere must survive Hi-Z cull (stats={stats:?})"
    );

    let mut seen_side_visible = false;
    for (&cid_u32, &vis) in leaf_ids_u32.iter().zip(mask.iter()) {
        let c = &dag.clusters[cid_u32 as usize];
        if c.sphere_center[2] < -10.0 {
            assert_eq!(vis, 0, "cluster behind solid wall at z={} should be Hi-Z culled", c.sphere_center[2]);
        }
        if c.sphere_center[0] > 17.5 {
            assert_eq!(vis, 1, "side cluster outside wall must remain visible");
            seen_side_visible = true;
        }
    }
    assert!(seen_side_visible, "expected at least one side cluster outside wall");

    // Re-render full leaf cut with render_hiz_occluded (using cached Hi-Z): output must match
    // the reference frame because every Hi-Z culled cluster was genuinely hidden behind the wall.
    let full_leaf_cut = CutSelection {
        hw_clusters: dag.levels[0].cluster_ids.clone(),
        sw_clusters: Vec::new(),
        voxel_bricks: Vec::new(),
        culled_frustum: 0,
        culled_backface: 0,
        culled_subpixel: 0,
        active_tris: dag.levels[0]
            .cluster_ids
            .iter()
            .map(|&c| dag.clusters[c].tris.len())
            .sum(),
    };
    let (hiz_frame, render_stats) = renderer
        .render_hiz_occluded(&view, &full_leaf_cut, VisDebugMode::Shaded, width, height)
        .expect("render_hiz_occluded");
    assert!(render_stats.hiz_culled > 0);
    assert_eq!(
        hiz_frame.pixels, ref_frame.pixels,
        "Hi-Z occluded render must match unoccluded reference frame pixel-for-pixel"
    );
}

#[test]
fn gpu_dag_cut_matches_cpu_select_cut_near_and_far() {
    let terrain = SourceMesh::terrain_grid(64, 64, 160.0, 22.0);
    let canopy = SourceMesh::canopy_forest(48, 7);
    let dag = ClusterDag::build_multi(&[&terrain, &canopy]);
    let leaf_bricks: Vec<VoxelBrickLod> = dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| dag.clusters[cid].voxel_brick_idx.map(|bi| dag.voxels[bi].clone()))
        .collect();
    let mut gi = VoxelGiGrid::new(24, 12, 24, [-90.0, -5.0, -90.0], 7.5);
    gi.inject_bricks(&leaf_bricks);
    gi.propagate_sun_sky_bounce([0.55, 0.78, 0.30], [3.5, 3.2, 2.7], [0.45, 0.65, 0.95], 2);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer
        .upload_scene(&dag, Some(&gi))
        .expect("upload terrain+canopy scene");

    let cfg = CutConfig::default();

    // 1. Exact structural parity between CPU select_cut and GPU select_dag_cut
    //    when frustum culling is disabled (no top-down vs bottom-up parent frustum divergence).
    let near_no_frustum = CameraView {
        eye: [0.0, 38.0, 72.0],
        forward: normalize3([0.0, -0.35, -1.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 640,
        viewport_h: 480,
        enable_frustum: false,
        enable_backface: true,
    };
    let mut cpu_cut = dag.select_cut(&near_no_frustum, &cfg);
    let (mut gpu_cut, gpu_stats) = renderer
        .gpu_select_cut(&near_no_frustum, &cfg, false)
        .expect("gpu_select_cut near");

    cpu_cut.hw_clusters.sort_unstable();
    cpu_cut.sw_clusters.sort_unstable();
    cpu_cut.voxel_bricks.sort_unstable();
    gpu_cut.hw_clusters.sort_unstable();
    gpu_cut.sw_clusters.sort_unstable();
    gpu_cut.voxel_bricks.sort_unstable();

    assert!(gpu_stats.total_on_cut > 0, "GPU cut must select clusters");
    assert_eq!(
        gpu_cut.hw_clusters, cpu_cut.hw_clusters,
        "GPU HW cluster selection must match CPU CutSelection::hw_clusters"
    );
    assert_eq!(
        gpu_cut.sw_clusters, cpu_cut.sw_clusters,
        "GPU SW cluster selection must match CPU CutSelection::sw_clusters"
    );
    assert_eq!(
        gpu_cut.voxel_bricks, cpu_cut.voxel_bricks,
        "GPU voxel brick selection must match CPU CutSelection::voxel_bricks"
    );

    // 2. Near frustum-enabled view selects non-empty triangle clusters,
    //    and far view transitions onto voxel bricks.
    let near_frustum = CameraView {
        enable_frustum: true,
        ..near_no_frustum
    };
    let (near_cut, near_stats) = renderer
        .gpu_select_cut(&near_frustum, &cfg, false)
        .expect("gpu_select_cut near frustum");
    assert!(
        near_cut.active_tris > 0 && near_stats.hw_clusters + near_stats.sw_clusters > 0,
        "near view must select active triangle clusters (stats={near_stats:?})"
    );

    let far_view = CameraView {
        eye: [0.0, 320.0, 620.0],
        forward: normalize3([0.0, -300.0, -620.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 640,
        viewport_h: 480,
        enable_frustum: true,
        enable_backface: true,
    };
    let (far_cut, far_stats) = renderer
        .gpu_select_cut(&far_view, &cfg, false)
        .expect("gpu_select_cut far");
    assert!(
        !far_cut.voxel_bricks.is_empty() && far_stats.voxel_bricks > 0,
        "far view must promote distant coarse DAG clusters to voxel bricks (stats={far_stats:?})"
    );
}

#[test]
fn render_gpu_driven_hiz_end_to_end() {
    let wall = make_xy_wall(-16.0, 16.0, -16.0, 16.0, 10.0, 16, 16);
    let hidden_back = translate_mesh(SourceMesh::icosphere(3, 5.0), 0.0, 0.0, -25.0);
    let visible_side = translate_mesh(SourceMesh::icosphere(2, 3.5), 22.0, 0.0, 10.0);
    let dag = ClusterDag::build_multi(&[&wall, &hidden_back, &visible_side]);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer
        .upload_scene(&dag, None)
        .expect("upload wall/sphere scene");

    let width = 320;
    let height = 240;
    let view = CameraView {
        eye: [0.0, 0.0, 50.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    // Low target error forces leaf clusters so individual hidden clusters behind the wall stay separated.
    let leaf_cfg = CutConfig {
        target_err_px: 0.05,
        ..CutConfig::default()
    };

    // Frame 1: GPU-driven cut + render populates the Hi-Z pyramid for subsequent frames.
    let (frame1, cut1, stats1) = renderer
        .render_gpu_driven(&view, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("render_gpu_driven frame 1");
    assert!(
        cut1.active_tris > 0 && stats1.hw_clusters + stats1.sw_clusters > 0,
        "frame 1 must render active triangles (stats={stats1:?})"
    );
    assert!(renderer.has_valid_hiz(), "render_gpu_driven must refresh Hi-Z pyramid");

    // Frame 2: same view uses previous frame's Hi-Z pyramid directly inside select_dag_cut.
    let (frame2, cut2, stats2) = renderer
        .render_gpu_driven(&view, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("render_gpu_driven frame 2");
    assert!(
        stats2.hiz_culled > 0,
        "frame 2 GPU DAG cut must Hi-Z cull hidden clusters behind the wall (stats={stats2:?})"
    );
    assert!(
        cut2.active_tris > 0 && stats2.hw_clusters + stats2.sw_clusters > 0,
        "frame 2 must still render wall + side object (stats={stats2:?})"
    );
    assert!(
        frame2
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
        "rendered GPU-driven frame must contain non-empty shaded geometry"
    );
    assert_eq!(frame1.pixels.len(), frame2.pixels.len());
}

#[test]
fn gpu_driven_two_pass_recovers_disoccluded_geometry_same_frame() {
    let wall = make_xy_wall(-16.0, 16.0, -16.0, 16.0, 10.0, 16, 16);
    let hidden_back = translate_mesh(SourceMesh::icosphere(3, 5.0), 0.0, 0.0, -25.0);
    let visible_side = translate_mesh(SourceMesh::icosphere(2, 3.5), 22.0, 0.0, 10.0);
    let dag = ClusterDag::build_multi(&[&wall, &hidden_back, &visible_side]);

    let mut renderer = AdaptiveVisRenderer::new().expect("init wgpu renderer");
    renderer
        .upload_scene(&dag, None)
        .expect("upload wall/sphere scene");

    let width = 320;
    let height = 240;
    let view1 = CameraView {
        eye: [0.0, 0.0, 50.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let leaf_cfg = CutConfig {
        target_err_px: 0.05,
        ..CutConfig::default()
    };

    // Frame 1 seeds Hi-Z from wall + visible_side; Frame 2 confirms previous-frame Hi-Z culls hidden_back.
    let (_f1, stats1) = renderer
        .render_gpu_driven_two_pass(&view1, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("two-pass frame 1");
    assert!(stats1.hw_clusters + stats1.sw_clusters > 0);
    let (_f2, stats2) = renderer
        .render_gpu_driven_two_pass(&view1, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("two-pass frame 2");
    assert!(
        stats2.hiz_culled > 0,
        "frame 2 Pass-1 Hi-Z must cull hidden sphere behind wall (stats={stats2:?})"
    );
    assert_eq!(
        stats2.disoccluded_clusters, 0,
        "hidden sphere remains genuinely occluded behind wall in view1"
    );

    // Frame 3 jumps to `view2` (`[70, 0, -25]` looking `-X`): `hidden_back` is at screen center
    // where Frame 2's closer wall (`z_view=40`) still sits in stale prev Hi-Z, while in reality
    // `hidden_back` (`z_view=65..75`) is completely unoccluded! Pass 1 culls it; Pass 2 recovers it.
    let view2 = CameraView {
        eye: [70.0, 0.0, -25.0],
        forward: [-1.0, 0.0, 0.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let (frame3, stats3) = renderer
        .render_gpu_driven_two_pass(&view2, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("two-pass frame 3");
    assert!(
        stats3.hiz_culled > 0,
        "frame 3 Pass-1 stale Hi-Z must tentatively cull hidden sphere (stats={stats3:?})"
    );
    assert!(
        stats3.disoccluded_clusters > 0,
        "frame 3 Pass-2 mid-frame Hi-Z must disocclude hidden sphere in the SAME frame (stats={stats3:?})"
    );

    // Compare Frame 3 pixel-for-pixel against a cold reference renderer with no stale Hi-Z at view2.
    let mut fresh = AdaptiveVisRenderer::new().expect("init fresh renderer");
    fresh.upload_scene(&dag, None).expect("upload scene");
    let (ref_frame, ref_stats) = fresh
        .render_gpu_driven_two_pass(&view2, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("fresh reference frame");
    assert_eq!(ref_stats.hiz_culled, 0);
    assert_eq!(ref_stats.disoccluded_clusters, 0);
    assert_eq!(
        frame3.pixels, ref_frame.pixels,
        "two-pass disoccluded frame must match unoccluded reference frame pixel-for-pixel"
    );
}
