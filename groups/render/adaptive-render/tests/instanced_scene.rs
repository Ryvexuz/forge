use adaptive_geom::{
    BiomePropKind, CameraView, ClusterDag, CutConfig, DagScene, ParametricSolidKind, SourceMesh,
    VoxelBrickLod, VoxelGiGrid,
};
use adaptive_render::{AdaptiveVisRenderer, VisDebugMode};

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 0.0, -1.0]
    }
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

#[test]
fn instanced_single_instance_matches_single_mesh_two_pass() {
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

    let mut scene = DagScene::new();
    let mesh_id = scene.add_mesh("terrain+canopy", dag.clone());
    scene
        .add_instance_trs(1, mesh_id, [0.0, 0.0, 0.0], 0.0, 1.0, [1.0, 1.0, 1.0])
        .expect("add identity instance");

    let mut single_r = AdaptiveVisRenderer::new().expect("init single renderer");
    single_r
        .upload_scene(&dag, Some(&gi))
        .expect("upload single scene");

    let mut inst_r = AdaptiveVisRenderer::new().expect("init instanced renderer");
    inst_r
        .upload_instanced_scene(&scene, Some(&gi))
        .expect("upload instanced scene");

    let width = 320;
    let height = 240;
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 3.5,
        subpixel_cull_px: 0.5,
    };
    let near_view = CameraView {
        eye: [0.0, 48.0, 115.0],
        forward: normalize3([0.0, -36.0, -115.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let far_view = CameraView {
        eye: [0.0, 320.0, 620.0],
        forward: normalize3([0.0, -300.0, -620.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };

    for mode in [
        VisDebugMode::Shaded,
        VisDebugMode::ClusterIds,
        VisDebugMode::GiRadiance,
    ] {
        let (f_single, s_single) = single_r
            .render_gpu_driven_two_pass(&near_view, &cfg, mode, width, height)
            .expect("single near render");
        let (f_inst, s_inst) = inst_r
            .render_instanced_two_pass(&scene, &near_view, &cfg, mode, width, height)
            .expect("instanced near render");
        assert_eq!(
            s_inst, s_single,
            "near stats mismatch for {mode:?}: {s_inst:?} vs {s_single:?}"
        );
        assert_eq!(
            f_inst.pixels, f_single.pixels,
            "near pixels must match single-mesh parity for {mode:?}"
        );
    }

    let (f_single_far, s_single_far) = single_r
        .render_gpu_driven_two_pass(&far_view, &cfg, VisDebugMode::VoxelBricks, width, height)
        .expect("single far render");
    let (f_inst_far, s_inst_far) = inst_r
        .render_instanced_two_pass(&scene, &far_view, &cfg, VisDebugMode::VoxelBricks, width, height)
        .expect("instanced far render");
    assert_eq!(s_inst_far, s_single_far);
    assert!(s_inst_far.voxel_bricks > 0, "far view should engage voxel bricks");
    assert_eq!(f_inst_far.pixels, f_single_far.pixels);
}

#[test]
fn instanced_multi_mesh_transforms_tints_culling_and_disocclusion() {
    let wall_mesh = make_xy_wall(-16.0, 16.0, -16.0, 16.0, 0.0, 16, 16);
    let sphere_mesh = SourceMesh::icosphere(3, 5.0);
    let bracket_mesh =
        SourceMesh::parametric_solid(ParametricSolidKind::FilletedBracket, [4.0, 4.0, 4.0], 0.4, 4)
            .expect("parametric bracket");

    let wall_dag = ClusterDag::build(&wall_mesh);
    let sphere_dag = ClusterDag::build(&sphere_mesh);
    let bracket_dag = ClusterDag::build(&bracket_mesh);

    let mut scene = DagScene::new();
    let wall_id = scene.add_mesh("wall", wall_dag);
    let sphere_id = scene.add_mesh("sphere", sphere_dag);
    let bracket_id = scene.add_mesh("bracket", bracket_dag);

    // 0: occluder wall at z=10
    scene
        .add_instance_trs(10, wall_id, [0.0, 0.0, 10.0], 0.0, 1.0, [0.85, 0.85, 0.85])
        .unwrap();
    // 1: sphere hidden behind wall at z=-25
    scene
        .add_instance_trs(11, sphere_id, [0.0, 0.0, -25.0], 0.0, 1.0, [0.25, 0.95, 0.35])
        .unwrap();
    // 2: visible left sphere with strong red tint
    scene
        .add_instance_trs(12, sphere_id, [-23.0, 0.0, 10.0], 0.4, 0.85, [1.0, 0.12, 0.12])
        .unwrap();
    // 3: visible right bracket with strong blue tint and yaw + scale
    scene
        .add_instance_trs(13, bracket_id, [23.0, 0.0, 10.0], 0.65, 1.35, [0.12, 0.25, 1.0])
        .unwrap();
    // 4: offscreen instance behind camera
    scene
        .add_instance_trs(14, sphere_id, [0.0, 0.0, 140.0], 0.0, 1.0, [1.0, 1.0, 0.0])
        .unwrap();

    let mut renderer = AdaptiveVisRenderer::new().expect("init renderer");
    renderer
        .upload_instanced_scene(&scene, None)
        .expect("upload multi-mesh DagScene");

    let width = 320u32;
    let height = 240u32;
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

    // Frame 1: seeds Hi-Z, culls offscreen instance, renders tinted left/right instances.
    let (frame1, stats1) = renderer
        .render_instanced_two_pass(&scene, &view1, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("instanced frame 1");
    assert!(
        stats1.frustum_culled > 0,
        "behind-camera instance must be frustum culled (stats={stats1:?})"
    );
    assert!(stats1.hw_clusters + stats1.sw_clusters > 0);

    let mut left_red_pixels = 0usize;
    let mut right_blue_pixels = 0usize;
    for y in (height / 4)..(3 * height / 4) {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let r = frame1.pixels[idx];
            let g = frame1.pixels[idx + 1];
            let b = frame1.pixels[idx + 2];
            if x < width / 4 && r > b.saturating_add(35) && r > g.saturating_add(25) {
                left_red_pixels += 1;
            }
            if x > (3 * width) / 4 && b > r.saturating_add(35) && b > g.saturating_add(15) {
                right_blue_pixels += 1;
            }
        }
    }
    assert!(
        left_red_pixels > 40,
        "left red-tinted sphere instance should appear on left screen side (got {left_red_pixels})"
    );
    assert!(
        right_blue_pixels > 40,
        "right blue-tinted bracket instance should appear on right screen side (got {right_blue_pixels})"
    );

    // Frame 2: same view culls hidden sphere behind wall via Hi-Z.
    let (_frame2, stats2) = renderer
        .render_instanced_two_pass(&scene, &view1, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("instanced frame 2");
    assert!(
        stats2.hiz_culled > 0,
        "frame 2 Pass-1 Hi-Z must occlude hidden sphere behind wall (stats={stats2:?})"
    );
    assert_eq!(stats2.disoccluded_clusters, 0);

    // Frame 3: camera jumps to view2 looking -X at the hidden sphere; Pass 2 must disocclude it.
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
        .render_instanced_two_pass(&scene, &view2, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("instanced frame 3");
    assert!(
        stats3.hiz_culled > 0,
        "frame 3 Pass-1 stale Hi-Z must tentatively cull hidden sphere (stats={stats3:?})"
    );
    assert!(
        stats3.disoccluded_clusters > 0,
        "frame 3 Pass-2 must disocclude hidden sphere in same frame (stats={stats3:?})"
    );

    let mut fresh = AdaptiveVisRenderer::new().expect("init fresh renderer");
    fresh
        .upload_instanced_scene(&scene, None)
        .expect("upload fresh scene");
    let (ref_frame, ref_stats) = fresh
        .render_instanced_two_pass(&scene, &view2, &leaf_cfg, VisDebugMode::Shaded, width, height)
        .expect("fresh reference frame");
    assert_eq!(ref_stats.hiz_culled, 0);
    assert_eq!(ref_stats.disoccluded_clusters, 0);
    assert_eq!(
        frame3.pixels, ref_frame.pixels,
        "disoccluded instanced frame must match unoccluded reference frame pixel-for-pixel"
    );
}

#[test]
fn instanced_far_voxel_bricks_transform_and_tint() {
    let ico = SourceMesh::icosphere(4, 15.0);
    let dag = ClusterDag::build(&ico);

    let mut scene = DagScene::new();
    let mesh_id = scene.add_mesh("ico", dag);
    scene
        .add_instance_trs(1, mesh_id, [-90.0, 0.0, 0.0], 0.3, 1.2, [1.0, 0.4, 0.2])
        .unwrap();
    scene
        .add_instance_trs(2, mesh_id, [90.0, 0.0, 0.0], -0.4, 1.5, [0.2, 0.6, 1.0])
        .unwrap();

    let mut renderer = AdaptiveVisRenderer::new().expect("init renderer");
    renderer
        .upload_instanced_scene(&scene, None)
        .expect("upload scene");

    let width = 320u32;
    let height = 240u32;
    let far_view = CameraView {
        eye: [0.0, 0.0, 950.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: false,
    };
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.4,
    };

    let (frame, stats) = renderer
        .render_instanced_two_pass(
            &scene,
            &far_view,
            &cfg,
            VisDebugMode::VoxelBricks,
            width,
            height,
        )
        .expect("render far instanced voxels");
    assert!(
        stats.voxel_bricks > 0,
        "far instanced scene must engage voxel bricks (stats={stats:?})"
    );

    let mut left_colored = 0usize;
    let mut right_colored = 0usize;
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let px = &frame.pixels[idx..idx + 4];
            let max_c = px[0].max(px[1]).max(px[2]);
            let min_c = px[0].min(px[1]).min(px[2]);
            if max_c - min_c > 25 {
                if x < width / 2 {
                    left_colored += 1;
                } else {
                    right_colored += 1;
                }
            }
        }
    }
    assert!(
        left_colored > 0 && right_colored > 0,
        "both left and right instanced voxel-brick clusters must render (left={left_colored}, right={right_colored})"
    );
}

#[test]
fn instanced_10m_tris_uploads_and_renders_without_duplication_or_truncation() {
    let tile_size = 50.0_f32;
    let tile_mesh = SourceMesh::terrain_grid(250, 250, tile_size, 14.0);
    let pine_mesh = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 42);

    let tile_dag = ClusterDag::build(&tile_mesh);
    let pine_dag = ClusterDag::build(&pine_mesh);

    let mut scene = DagScene::new();
    let tile_id = scene.add_mesh("terrain_tile", tile_dag);
    let pine_id = scene.add_mesh("alpine_pine", pine_dag);

    let mut inst_id = 1u64;
    // 9x9 = 81 instances of 125,000-tri terrain tile => 10,125,000 instanced tris.
    for gz in 0..9 {
        for gx in 0..9 {
            let tx = (gx as f32 - 4.0) * tile_size;
            let tz = (gz as f32 - 4.0) * tile_size;
            let tint = [
                0.85 + 0.15 * ((gx % 3) as f32 * 0.5),
                0.90 + 0.10 * ((gz % 2) as f32),
                0.85,
            ];
            scene
                .add_instance_trs(inst_id, tile_id, [tx, 0.0, tz], 0.0, 1.0, tint)
                .unwrap();
            inst_id += 1;
        }
    }
    for i in 0..64 {
        let fx = ((i % 8) as f32 - 3.5) * 45.0;
        let fz = ((i / 8) as f32 - 3.5) * 45.0;
        scene
            .add_instance_trs(inst_id, pine_id, [fx, 4.0, fz], i as f32 * 0.37, 1.4, [0.9, 1.0, 0.9])
            .unwrap();
        inst_id += 1;
    }

    let unique_tris = scene.unique_source_tri_count();
    let instanced_tris = scene.total_instanced_tri_count();
    assert!(
        unique_tris < 200_000,
        "unique source tris must stay small (no duplication), got {unique_tris}"
    );
    assert!(
        instanced_tris >= 10_000_000,
        "expected >= 10,000,000 instanced tris, got {instanced_tris}"
    );

    let mut renderer = AdaptiveVisRenderer::new().expect("init renderer");
    renderer
        .upload_instanced_scene(&scene, None)
        .expect("upload 10M-tri instanced scene");

    let width = 640u32;
    let height = 360u32;
    let view = CameraView {
        eye: [160.0, 75.0, 180.0],
        forward: normalize3([-160.0, -55.0, -180.0]),
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: width,
        viewport_h: height,
        enable_frustum: true,
        enable_backface: true,
    };
    let cfg = CutConfig {
        target_err_px: 1.5,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 1.5,
        subpixel_cull_px: 0.5,
    };

    let (frame, stats) = renderer
        .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::Shaded, width, height)
        .expect("render 10M-tri instanced scene");
    assert!(
        stats.hw_clusters + stats.sw_clusters + stats.voxel_bricks > 0,
        "10M-tri render produced empty cut: {stats:?}"
    );
    let first: [u8; 4] = frame.pixels[0..4].try_into().unwrap();
    let varied = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&px| px != first)
        .count();
    assert!(
        varied > (width * height / 6) as usize,
        "10M-tri render produced mostly uniform/empty frame ({varied} varied pixels)"
    );
}
