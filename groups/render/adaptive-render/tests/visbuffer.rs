use std::path::Path;

use adaptive_geom::{CameraView, ClusterDag, CutConfig, SourceMesh, VoxelBrickLod, VoxelGiGrid};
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

    // Verify ADR 0004: only core/* (adaptive-geom) and strictly allowed external deps.
    assert!(
        !manifest_text.contains("../../../../"),
        "forbidden relative path escaping forge workspace"
    );
    assert!(
        !manifest_text.contains("groups/"),
        "forbidden cross-group dependency in Cargo.toml"
    );
    assert!(
        manifest_text.contains("../../../core/adaptive-geom"),
        "adaptive-geom must reference core/adaptive-geom"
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
