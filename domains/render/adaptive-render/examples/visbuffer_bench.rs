use std::time::Instant;

use adaptive_geom::{
    BiomePropKind, CameraView, ClusterDag, CutConfig, DagScene, SourceMesh, VoxelBrickLod,
    VoxelGiGrid,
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

struct BenchArgs {
    budget_p95_ms: f64,
    instanced_10m: bool,
}

fn parse_args() -> BenchArgs {
    let mut budget_p95_ms = 16.7;
    let mut instanced_10m = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--budget-p95-ms" {
            let val = args
                .next()
                .expect("missing value after --budget-p95-ms")
                .parse::<f64>()
                .expect("invalid float for --budget-p95-ms");
            budget_p95_ms = val;
        } else if let Some(rest) = arg.strip_prefix("--budget-p95-ms=") {
            budget_p95_ms = rest
                .parse::<f64>()
                .expect("invalid float for --budget-p95-ms");
        } else if arg == "--instanced-10m" {
            instanced_10m = true;
        }
    }
    BenchArgs {
        budget_p95_ms,
        instanced_10m,
    }
}

fn build_2m_scene() -> (ClusterDag, VoxelGiGrid) {
    // 4x4 tiled high-detail terrain grids (16 * 250 * 250 * 2 = 2,000,000 micro-tris)
    // plus 512 canopy trees (65,536 tris) => 2,065,536 total source triangles.
    let tile_size = 50.0_f32;
    let mut tiles = Vec::with_capacity(16);
    for tz in 0..4 {
        for tx in 0..4 {
            let mut tile = SourceMesh::terrain_grid(250, 250, tile_size, 14.0);
            let ox = (tx as f32 - 1.5) * tile_size;
            let oz = (tz as f32 - 1.5) * tile_size;
            for p in &mut tile.positions {
                p[0] += ox;
                p[2] += oz;
            }
            tiles.push(tile);
        }
    }
    let canopy = SourceMesh::canopy_forest(512, 42);

    let mut mesh_refs: Vec<&SourceMesh> = tiles.iter().collect();
    mesh_refs.push(&canopy);

    let dag = ClusterDag::build_multi(&mesh_refs);
    assert!(
        dag.source_tri_count >= 2_000_000,
        "expected >= 2,000,000 source tris, got {}",
        dag.source_tri_count
    );

    let bricks: Vec<VoxelBrickLod> = dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| dag.clusters[cid].voxel_brick_idx.map(|bi| dag.voxels[bi].clone()))
        .collect();
    let mut gi = VoxelGiGrid::new(32, 12, 32, [-140.0, -5.0, -140.0], 8.75);
    gi.inject_bricks(&bricks);
    gi.propagate_sun_sky_bounce([0.55, 0.78, 0.30], [3.5, 3.2, 2.7], [0.45, 0.65, 0.95], 2);

    (dag, gi)
}

fn build_10m_instanced_scene() -> (DagScene, VoxelGiGrid) {
    let tile_size = 50.0_f32;
    let tile_mesh = SourceMesh::terrain_grid(250, 250, tile_size, 14.0);
    let canopy_mesh = SourceMesh::canopy_forest(16, 42);
    let prop_mesh = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 7);

    let tile_dag = ClusterDag::build(&tile_mesh);
    let canopy_dag = ClusterDag::build(&canopy_mesh);
    let prop_dag = ClusterDag::build(&prop_mesh);

    let bricks: Vec<VoxelBrickLod> = tile_dag.levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| {
            tile_dag.clusters[cid]
                .voxel_brick_idx
                .map(|bi| tile_dag.voxels[bi].clone())
        })
        .collect();
    let mut gi = VoxelGiGrid::new(32, 12, 32, [-240.0, -5.0, -240.0], 15.0);
    gi.inject_bricks(&bricks);
    gi.propagate_sun_sky_bounce([0.55, 0.78, 0.30], [3.5, 3.2, 2.7], [0.45, 0.65, 0.95], 2);

    let mut scene = DagScene::new();
    let tile_id = scene.add_mesh("terrain_tile", tile_dag);
    let canopy_id = scene.add_mesh("canopy_cluster", canopy_dag);
    let prop_id = scene.add_mesh("alpine_pine", prop_dag);

    let mut inst_id = 1u64;
    // 9x9 = 81 terrain tiles * 125,000 tris = 10,125,000 instanced tris.
    for gz in 0..9 {
        for gx in 0..9 {
            let tx = (gx as f32 - 4.0) * tile_size;
            let tz = (gz as f32 - 4.0) * tile_size;
            let tint = [
                0.88 + 0.12 * ((gx % 3) as f32 * 0.5),
                0.92 + 0.08 * ((gz % 2) as f32),
                0.88,
            ];
            scene
                .add_instance_trs(inst_id, tile_id, [tx, 0.0, tz], 0.0, 1.0, tint)
                .expect("add terrain instance");
            inst_id += 1;
        }
    }
    // 512 instanced canopy clusters.
    for i in 0..512 {
        let gx = (i % 32) as f32 - 15.5;
        let gz = (i / 32) as f32 - 7.5;
        let tx = gx * 13.0;
        let tz = gz * 26.0;
        let yaw = (i as f32) * 0.41;
        let scale = 0.8 + ((i % 5) as f32) * 0.12;
        scene
            .add_instance_trs(inst_id, canopy_id, [tx, 5.0, tz], yaw, scale, [0.9, 1.0, 0.85])
            .expect("add canopy instance");
        inst_id += 1;
    }
    // 256 instanced alpine pine props.
    for i in 0..256 {
        let gx = (i % 16) as f32 - 7.5;
        let gz = (i / 16) as f32 - 7.5;
        let tx = gx * 25.0 + 4.0;
        let tz = gz * 25.0 + 4.0;
        let yaw = (i as f32) * 0.73;
        let scale = 1.0 + ((i % 4) as f32) * 0.2;
        scene
            .add_instance_trs(inst_id, prop_id, [tx, 3.0, tz], yaw, scale, [0.92, 0.98, 0.90])
            .expect("add prop instance");
        inst_id += 1;
    }

    assert!(
        scene.total_instanced_tri_count() >= 10_000_000,
        "expected >= 10,000,000 instanced tris, got {}",
        scene.total_instanced_tri_count()
    );
    (scene, gi)
}

fn run_instanced_10m_bench(budget_p95_ms: f64) {
    let (scene, gi) = build_10m_instanced_scene();
    let mut renderer = AdaptiveVisRenderer::new().expect("failed to init wgpu renderer");
    gpu::require_named_adapter(renderer.adapter_name()).expect("the adapter named in WGPU_ADAPTER_NAME");
    renderer
        .upload_instanced_scene(&scene, Some(&gi))
        .expect("failed to upload 10M-tri instanced scene");

    let width = 1280u32;
    let height = 720u32;
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 1.5,
        subpixel_cull_px: 0.5,
    };

    for w in 0..3 {
        let ang = w as f32 * 0.2;
        let eye = [ang.cos() * 210.0, 68.0, ang.sin() * 210.0];
        let view = CameraView {
            eye,
            forward: normalize3([-eye[0], 12.0 - eye[1], -eye[2]]),
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: width,
            viewport_h: height,
            enable_frustum: true,
            enable_backface: true,
        };
        let _ = renderer
            .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::Shaded, width, height)
            .expect("warmup instanced render failed");
    }

    const FRAMES: usize = 60;
    let mut frame_times_ms = Vec::with_capacity(FRAMES);
    let mut total_active_tris = 0usize;

    for i in 0..FRAMES {
        let t = i as f32 / FRAMES as f32;
        let angle = t * std::f32::consts::TAU;
        let dist = 160.0 + 260.0 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
        let height_eye = 45.0 + 110.0 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
        let eye = [angle.cos() * dist, height_eye, angle.sin() * dist];

        let view = CameraView {
            eye,
            forward: normalize3([-eye[0], 14.0 - eye[1], -eye[2]]),
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: width,
            viewport_h: height,
            enable_frustum: true,
            enable_backface: true,
        };

        let t0 = Instant::now();
        let (frame, stats) = renderer
            .render_instanced_two_pass(&scene, &view, &cfg, VisDebugMode::Shaded, width, height)
            .expect("instanced benchmark render failed");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        frame_times_ms.push(elapsed_ms);

        assert!(
            stats.hw_clusters + stats.sw_clusters + stats.voxel_bricks > 0,
            "instanced frame {i} produced empty cut: {stats:?}"
        );

        let cut = scene.select_cut(&view, &cfg);
        total_active_tris += cut.active_tris;

        let first: [u8; 4] = frame.pixels[0..4].try_into().unwrap();
        let varied = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(16)
            .filter(|&&px| px != first)
            .count();
        if varied == 0 {
            eprintln!("visbuffer_bench_instanced: frame {i} produced uniform/empty pixels");
            std::process::exit(1);
        }
    }

    frame_times_ms.sort_by(|a, b| a.total_cmp(b));
    let p95_idx = ((FRAMES as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(FRAMES - 1);
    let p95_ms = frame_times_ms[p95_idx];

    let unique_tris = scene.unique_source_tri_count();
    let instanced_tris = scene.total_instanced_tri_count();
    let avg_active_tris = total_active_tris / FRAMES;
    let backend_label = format!(
        "{:?}:{}",
        renderer.adapter_backend(),
        renderer.adapter_name()
    )
    .replace(' ', "_");

    if p95_ms > budget_p95_ms {
        eprintln!(
            "visbuffer_bench_instanced: FAIL p95_ms={p95_ms:.3} exceeded budget={budget_p95_ms:.3} \
             (unique_tris={unique_tris} instanced_tris={instanced_tris} instances={} active_tris={avg_active_tris} backend={backend_label})",
            scene.instances.len()
        );
        std::process::exit(1);
    }

    println!(
        "visbuffer_bench_instanced: ok unique_tris={} instanced_tris={} instances={} active_tris={} p95_ms={:.3} backend={}",
        unique_tris,
        instanced_tris,
        scene.instances.len(),
        avg_active_tris,
        p95_ms,
        backend_label
    );
}

fn main() {
    let args = parse_args();
    if args.instanced_10m {
        run_instanced_10m_bench(args.budget_p95_ms);
        return;
    }
    let budget_p95_ms = args.budget_p95_ms;
    let (dag, gi) = build_2m_scene();

    let mut renderer = AdaptiveVisRenderer::new().expect("failed to init wgpu renderer");
    gpu::require_named_adapter(renderer.adapter_name()).expect("the adapter named in WGPU_ADAPTER_NAME");
    renderer
        .upload_scene(&dag, Some(&gi))
        .expect("failed to upload 2M scene");

    let width = 1280u32;
    let height = 720u32;
    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 1.5,
        subpixel_cull_px: 0.5,
    };

    // Warmup 3 frames so GPU pipeline & memory clocks stabilize.
    for w in 0..3 {
        let ang = w as f32 * 0.2;
        let eye = [ang.cos() * 140.0, 52.0, ang.sin() * 140.0];
        let view = CameraView {
            eye,
            forward: normalize3([-eye[0], 10.0 - eye[1], -eye[2]]),
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: width,
            viewport_h: height,
            enable_frustum: true,
            enable_backface: true,
        };
        let cut = dag.select_cut(&view, &cfg);
        let _ = renderer
            .render(&view, &cut, VisDebugMode::Shaded, width, height)
            .expect("warmup render failed");
    }

    const FRAMES: usize = 60;
    let mut frame_times_ms = Vec::with_capacity(FRAMES);
    let mut total_active_tris = 0usize;
    let mut total_voxel_bricks = 0usize;

    for i in 0..FRAMES {
        let t = i as f32 / FRAMES as f32;
        let angle = t * std::f32::consts::TAU;
        let dist = 90.0 + 240.0 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
        let height_eye = 32.0 + 95.0 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
        let eye = [angle.cos() * dist, height_eye, angle.sin() * dist];

        let view = CameraView {
            eye,
            forward: normalize3([-eye[0], 14.0 - eye[1], -eye[2]]),
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: width,
            viewport_h: height,
            enable_frustum: true,
            enable_backface: true,
        };
        let cut = dag.select_cut(&view, &cfg);
        total_active_tris += cut.active_tris;
        total_voxel_bricks += cut.voxel_bricks.len();

        let t0 = Instant::now();
        let frame = renderer
            .render(&view, &cut, VisDebugMode::Shaded, width, height)
            .expect("benchmark render failed");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        frame_times_ms.push(elapsed_ms);

        // Verify non-empty rendered pixels (not uniform / blank).
        let first: [u8; 4] = frame.pixels[0..4].try_into().unwrap();
        let varied = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(16)
            .filter(|&&px| px != first)
            .count();
        if varied == 0 {
            eprintln!("visbuffer_bench: frame {i} produced uniform/empty pixels");
            std::process::exit(1);
        }
    }

    frame_times_ms.sort_by(|a, b| a.total_cmp(b));
    let p95_idx = ((FRAMES as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(FRAMES - 1);
    let p95_ms = frame_times_ms[p95_idx];

    let avg_active_tris = total_active_tris / FRAMES;
    let avg_voxel_bricks = total_voxel_bricks / FRAMES;
    let backend_label = format!(
        "{:?}:{}",
        renderer.adapter_backend(),
        renderer.adapter_name()
    )
    .replace(' ', "_");

    if p95_ms > budget_p95_ms {
        eprintln!(
            "visbuffer_bench: FAIL p95_ms={p95_ms:.3} exceeded budget={budget_p95_ms:.3} \
             (source_tris={} active_tris={avg_active_tris} voxel_bricks={avg_voxel_bricks} backend={backend_label})",
            dag.source_tri_count
        );
        std::process::exit(1);
    }

    let all_cut_clusters: Vec<u32> = {
        let eye0 = [140.0, 52.0, 0.0];
        let v0 = CameraView {
            eye: eye0,
            forward: normalize3([-eye0[0], 14.0 - eye0[1], -eye0[2]]),
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: width,
            viewport_h: height,
            enable_frustum: true,
            enable_backface: true,
        };
        let c0 = dag.select_cut(&v0, &cfg);
        let _ = renderer
            .render(&v0, &c0, VisDebugMode::Shaded, width, height)
            .expect("hiz seed render");
        let t_hiz = Instant::now();
        renderer.build_hiz_pyramid().expect("build Hi-Z pyramid");
        let hiz_build_ms = t_hiz.elapsed().as_secs_f64() * 1000.0;
        let ids: Vec<u32> = c0
            .hw_clusters
            .iter()
            .chain(c0.sw_clusters.iter())
            .map(|&id| id as u32)
            .collect();
        let (_mask, cull_stats) = renderer
            .gpu_cull_clusters(&v0, &ids, true)
            .expect("gpu Hi-Z cull");
        let t_dag_cut = Instant::now();
        let (gpu_cut, gpu_cut_stats) = renderer
            .gpu_select_cut(&v0, &cfg, true)
            .expect("gpu DAG cut");
        let gpu_cut_ms = t_dag_cut.elapsed().as_secs_f64() * 1000.0;
        assert!(
            gpu_cut.hw_clusters.len() + gpu_cut.sw_clusters.len() > 0,
            "gpu_select_cut returned empty triangle cut (stats={gpu_cut_stats:?})"
        );
        // Seed + measure warm zero-readback AG-7 two-pass GPU-driven frame.
        let _ = renderer
            .render_gpu_driven_two_pass(&v0, &cfg, VisDebugMode::Shaded, width, height)
            .expect("gpu two-pass seed");
        let t_gpu_driven = Instant::now();
        let (_gpu_frame, gpu_driven_stats) = renderer
            .render_gpu_driven_two_pass(&v0, &cfg, VisDebugMode::Shaded, width, height)
            .expect("gpu two-pass warm");
        let gpu_driven_ms = t_gpu_driven.elapsed().as_secs_f64() * 1000.0;
        assert!(
            gpu_driven_stats.hw_clusters + gpu_driven_stats.sw_clusters > 0,
            "render_gpu_driven_two_pass produced empty cut (stats={gpu_driven_stats:?})"
        );
        println!(
            "visbuffer_bench: ok source_tris={} active_tris={} voxel_bricks={} frames={} p95_ms={:.3} hiz_build_ms={:.3} gpu_cut_ms={:.3} gpu_driven_ms={:.3} hiz_cull=vis:{}/frustum:{}/occ:{} backend={}",
            dag.source_tri_count,
            avg_active_tris,
            avg_voxel_bricks,
            FRAMES,
            p95_ms,
            hiz_build_ms,
            gpu_cut_ms,
            gpu_driven_ms,
            cull_stats.visible_clusters,
            cull_stats.frustum_culled,
            cull_stats.hiz_culled,
            backend_label
        );
        ids
    };
    let _ = all_cut_clusters;
}
