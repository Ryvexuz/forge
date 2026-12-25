//! Node 3.7 `sculpt_bench` benchmark & interactive 5M-polygon synchronous off-screen GPU gate.

use std::path::PathBuf;
use std::process;
use std::time::Instant;

use sculpt::brush::{SculptDab, apply_dab, apply_dab_dirty_chunks};
use sculpt::config::SculptConfig;
use sculpt::dyntopo::{collapse_interior_edge_chunked, split_interior_edge_chunked};
use sculpt::gpu_sculpt::{CameraUniforms, GpuSculptRenderer};
use sculpt::mesh::{ChunkGrid, ChunkUndoHistory, SculptMesh};
use sculpt::multires::MultiresStack;

struct BenchArgs {
    interactive_mode: bool,
    faces: usize,
    frames: usize,
    budget_p95_ms: f64,
}

fn parse_args() -> BenchArgs {
    let mut args = std::env::args().skip(1);
    let mut interactive_mode = false;
    let mut faces = 5_000_000_usize;
    let mut frames = 120_usize;
    let mut budget_p95_ms = 33.0_f64;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--interactive" => interactive_mode = true,
            "--faces" => {
                interactive_mode = true;
                let v = args.next().unwrap_or_else(|| {
                    eprintln!("sculpt_bench: --faces requires a value");
                    process::exit(2);
                });
                faces = v.parse().unwrap_or_else(|_| {
                    eprintln!("sculpt_bench: invalid --faces `{v}`");
                    process::exit(2);
                });
            }
            "--frames" => {
                interactive_mode = true;
                let v = args.next().unwrap_or_else(|| {
                    eprintln!("sculpt_bench: --frames requires a value");
                    process::exit(2);
                });
                frames = v.parse().unwrap_or_else(|_| {
                    eprintln!("sculpt_bench: invalid --frames `{v}`");
                    process::exit(2);
                });
            }
            "--budget-p95-ms" => {
                interactive_mode = true;
                let v = args.next().unwrap_or_else(|| {
                    eprintln!("sculpt_bench: --budget-p95-ms requires a value");
                    process::exit(2);
                });
                budget_p95_ms = v.parse().unwrap_or_else(|_| {
                    eprintln!("sculpt_bench: invalid --budget-p95-ms `{v}`");
                    process::exit(2);
                });
            }
            other => {
                eprintln!("sculpt_bench: unknown argument `{other}`");
                process::exit(2);
            }
        }
    }

    BenchArgs {
        interactive_mode,
        faces,
        frames,
        budget_p95_ms,
    }
}

// Compare every coordinate, normal, mask and triangle. Also compare a fixed
// camera readback to catch missed GPU uploads. Keep this outside frame timing.
fn verify_replay(
    label: &str,
    mesh: &SculptMesh,
    reference: &SculptMesh,
    pixels: &[u8],
    expected: &[u8],
) {
    let max_error = mesh
        .positions
        .iter()
        .flatten()
        .zip(reference.positions.iter().flatten())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    let pixel_errors = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    println!("{label} max_coordinate_error={max_error:e} changed_pixels={pixel_errors}");
    assert!(
        mesh == reference,
        "{label} did not restore the complete mesh"
    );
    assert!(pixels == expected, "{label} did not restore the GPU output");
}

fn main() {
    let args = parse_args();
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir).expect("load broadsword.toml");

    if !args.interactive_mode {
        // Default quick check (`250 x 250` = 125k faces) when invoked with no flags.
        let mut mesh = SculptMesh::planar_grid(250, 250, 10.0, &cfg).expect("grid");
        let dab = SculptDab {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            radius: 1.5,
            strength: 0.05,
            pressure: 0.8,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 1000,
        };
        let t0 = Instant::now();
        let touched = apply_dab(&mut mesh, &dab, &cfg).expect("apply dab");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "sculpt_bench: cpu_ok faces={} touched={touched} elapsed_ms={ms:.2}",
            mesh.triangles.len()
        );
        return;
    }

    if args.frames == 0 || !args.budget_p95_ms.is_finite() || args.budget_p95_ms <= 0.0 {
        eprintln!("sculpt_bench: invalid frames or budget_p95_ms");
        process::exit(2);
    }

    // Ensure `2 * nx * nx >= target_faces` and `nx` is even so multires base `nx / 2` matches exact face count.
    let mut nx = ((args.faces as f64 / 2.0).sqrt().ceil() as usize).max(4);
    if !nx.is_multiple_of(2) {
        nx += 1;
    }

    let mut mesh = SculptMesh::planar_grid(nx, nx, 10.0, &cfg).expect("build interactive grid");
    let active_faces = mesh.triangles.len();
    let mut grid = ChunkGrid::from_mesh(&mesh, 32, 32);
    mesh.reserve_extra(1024, 1024);
    grid.reserve_extra_verts(1024);
    let mut undo = ChunkUndoHistory::new(cfg.max_undo_steps);
    let mut gpu = GpuSculptRenderer::new(&mesh, 1024, 1024).expect("init wgpu renderer");
    gpu::require_named_adapter(gpu.adapter_desc()).expect("the adapter named in WGPU_ADAPTER_NAME");

    assert_eq!(gpu.active_triangle_count(), active_faces);
    assert!(active_faces >= args.faces);
    let retained = args.frames.min(cfg.max_undo_steps);
    let reference_camera = CameraUniforms::default_sculpt([0.0; 4]);
    let mut baseline = None;

    // Warm up GPU pipeline before timed stroke frames.
    let warmup_cam = CameraUniforms::default_sculpt([0.0, 0.0, 0.0, 0.45]);
    for _ in 0..3 {
        gpu.render_frame(&warmup_cam, true);
    }

    let mut frame_ms = Vec::with_capacity(args.frames);
    let mut total_uploaded_bytes = 0_usize;
    let mut touched = Vec::with_capacity(args.frames);
    for i in 0..args.frames {
        // Long sessions retain only the final history window.
        if i == args.frames - retained {
            let pixels = gpu
                .render_and_readback(&reference_camera)
                .expect("read before");
            baseline = Some((mesh.clone(), pixels));
        }
        let phase = (i as f64) / (args.frames.max(1) as f64) * std::f64::consts::TAU;
        let dab = SculptDab {
            x: 2.2 * phase.sin(),
            y: 0.0,
            z: 2.2 * (2.0 * phase).sin() * 0.5,
            radius: 0.45,
            strength: 0.03,
            pressure: 0.65 + 0.30 * phase.cos(),
            spacing: 0.12,
            stabilizer: 0.5,
            timestamp_us: 1000 + (i as u64) * 8000,
        };
        let cam = CameraUniforms::orbit(
            0.25 + 0.15 * (phase as f32).sin(),
            0.72,
            10.5,
            [dab.x as f32, dab.y as f32, dab.z as f32, dab.radius as f32],
        );

        let t0 = Instant::now();
        let res = apply_dab_dirty_chunks(&mut mesh, &mut grid, &dab, &cfg).expect("dirty dab");
        undo.push_delta(res.delta);
        total_uploaded_bytes += gpu
            .upload_dirty_spans(&mesh, &res.dirty_vert_spans)
            .expect("upload dirty spans");
        gpu.render_frame(&cam, true);
        frame_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        touched.push(res.touched_verts);
    }

    println!(
        "offscreen adapter={} uploaded_bytes={total_uploaded_bytes}",
        gpu.adapter_desc()
    );
    for (frame, (ms, count)) in frame_ms.iter().zip(&touched).enumerate() {
        println!("frame={frame} ms={ms:.6} touched_vertices={count}");
    }
    frame_ms.sort_by(|a, b| a.total_cmp(b));
    let p95_idx = ((args.frames * 95).div_ceil(100)).saturating_sub(1).min(args.frames - 1);
    let p95_ms = frame_ms[p95_idx];
    let max_ms = *frame_ms.last().unwrap_or(&0.0);

    {
        let (initial, pixels_before) = baseline.expect("missing baseline");
        let edited = mesh.clone();
        let pixels_after = gpu
            .render_and_readback(&reference_camera)
            .expect("read after");
        let moved = mesh
            .positions
            .iter()
            .zip(&initial.positions)
            .filter(|(a, b)| a != b)
            .count();
        let changed = pixels_after
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels_before.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        println!(
            "stroke dabs={} moved_vertices={moved} changed_pixels={changed}",
            undo.undo_len()
        );
        assert_eq!(undo.undo_len(), retained);
        assert!(moved > 0 && changed > 0, "stroke had no visible effect");

        for (label, expected_mesh, expected_pixels) in [
            ("undo", &initial, &pixels_before),
            ("redo", &edited, &pixels_after),
        ] {
            let mut dirty = Vec::new();
            for _ in 0..retained {
                let spans = if label == "undo" {
                    undo.undo(&mut mesh, &mut grid)
                } else {
                    undo.redo(&mut mesh, &mut grid)
                };
                dirty.extend(spans.expect("missing dab in history"));
            }
            let spans = sculpt::mesh::coalesce_spans(dirty);
            gpu.upload_dirty_spans(&mesh, &spans)
                .expect("history upload");
            let pixels = gpu
                .render_and_readback(&reference_camera)
                .expect("read history");
            verify_replay(label, &mesh, expected_mesh, &pixels, expected_pixels);
        }
    }

    // Separate dynamic topology split + collapse benchmark starting at active target face count.
    let center_u = (nx / 2) * (nx + 1) + (nx / 2);
    let center_v = center_u + 1;
    let dyntopo_cam = CameraUniforms::default_sculpt([0.0, 0.0, 0.0, 0.0]);
    let t_dyn = Instant::now();
    let t_split_cpu = Instant::now();
    let split_edit =
        split_interior_edge_chunked(&mut mesh, &mut grid, center_u, center_v, &cfg)
            .expect("dyntopo split");
    let split_cpu_ms = t_split_cpu.elapsed().as_secs_f64() * 1000.0;
    let mid_v = split_edit.new_vertex.expect("split vertex");
    let t_split_gpu = Instant::now();
    gpu.upload_dyntopo_edit(&mesh, &split_edit)
        .expect("upload split");
    gpu.render_frame(&dyntopo_cam, true);
    let split_gpu_ms = t_split_gpu.elapsed().as_secs_f64() * 1000.0;
    let t_col_cpu = Instant::now();
    let collapse_edit =
        collapse_interior_edge_chunked(&mut mesh, &mut grid, center_u, mid_v, &cfg)
            .expect("dyntopo collapse");
    let col_cpu_ms = t_col_cpu.elapsed().as_secs_f64() * 1000.0;
    let t_col_gpu = Instant::now();
    gpu.upload_dyntopo_edit(&mesh, &collapse_edit)
        .expect("upload collapse");
    gpu.render_frame(&dyntopo_cam, true);
    let col_gpu_ms = t_col_gpu.elapsed().as_secs_f64() * 1000.0;
    let dyntopo_ms = t_dyn.elapsed().as_secs_f64() * 1000.0;
    let _ = (split_cpu_ms, split_gpu_ms, col_cpu_ms, col_gpu_ms);
    assert_eq!(mesh.triangles.len(), active_faces);
    assert_eq!(gpu.active_triangle_count(), active_faces);

    // Free main mesh before allocating multires levels to keep peak memory lean.
    drop(grid);
    drop(mesh);
    drop(undo);

    // Separate multiresolution level switch benchmark with top level at `active_faces` triangles.
    let base_nx = (nx / 2).max(2);
    let base = SculptMesh::planar_grid(base_nx, base_nx, 10.0, &cfg).expect("multires base");
    let mut mres = MultiresStack::new(base);
    mres.subdivide(&cfg).expect("multires subdivide");
    assert_eq!(mres.active_mesh().triangles.len(), active_faces);
    // Apply a small coarse-level displacement at level 1 so switch_level(0) performs real detail sync.
    let c_idx = (base_nx / 2) * (base_nx + 1) + (base_nx / 2);
    mres.active_mesh_mut().positions[c_idx][1] += 0.15;

    let t_mres = Instant::now();
    mres.switch_level(0).expect("switch down to level 0");
    mres.switch_level(1).expect("switch up to level 1");
    let multires_ms = t_mres.elapsed().as_secs_f64() * 1000.0;

    let max_budget_ms = 100.0_f64;
    if p95_ms > args.budget_p95_ms
        || max_ms > max_budget_ms
        || dyntopo_ms > args.budget_p95_ms
        || multires_ms > args.budget_p95_ms
    {
        eprintln!(
            "node37 interactive budgets FAILED: faces={active_faces} frames={} p95_ms={p95_ms:.3} (budget={:.3}) max_ms={max_ms:.3} (budget={max_budget_ms:.3}) dyntopo_ms={dyntopo_ms:.3} [split_cpu={split_cpu_ms:.3},split_gpu={split_gpu_ms:.3},col_cpu={col_cpu_ms:.3},col_gpu={col_gpu_ms:.3}] multires_ms={multires_ms:.3} backend={}",
            args.frames,
            args.budget_p95_ms,
            gpu.backend_tag()
        );
        process::exit(1);
    }

    println!(
        "node37 interactive budgets met: faces={active_faces} frames={} p95_ms={p95_ms:.3} max_ms={max_ms:.3} dyntopo_ms={dyntopo_ms:.3} multires_ms={multires_ms:.3} backend={}",
        args.frames,
        gpu.backend_tag()
    );
}
