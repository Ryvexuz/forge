use std::path::PathBuf;

use sculpt::brush::{BrushError, SculptDab, apply_dab, apply_dab_dirty_chunks, parse_dab_stream};
use sculpt::config::{ConfigError, SculptConfig};
use sculpt::dyntopo::{
    collapse_interior_edge, collapse_interior_edge_chunked, split_interior_edge,
    split_interior_edge_chunked,
};
use sculpt::gpu_sculpt::{CameraUniforms, GpuSculptRenderer};
use sculpt::mesh::{ChunkGrid, ChunkUndoHistory, MeshError, SculptHistory, SculptMesh};
use sculpt::multires::MultiresStack;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn fixture_inventory_and_settings() {
    let dir = crate_dir();
    let cfg = SculptConfig::load_from_crate_dir(&dir).unwrap();
    let suite = std::fs::read_to_string(dir.join(&cfg.suite_manifest)).unwrap();
    for req in [
        "fixture_inventory_and_settings",
        "invalid_edit_preserves_state",
        "brush_replay_matches_contract",
        "topology_and_multires_reference",
    ] {
        assert!(suite.contains(req), "missing {req} in reference/SUITE.md");
    }
    let grid = SculptMesh::planar_grid(8, 8, 4.0, &cfg).unwrap();
    assert_eq!(grid.positions.len(), 81);
    assert_eq!(grid.triangles.len(), 128);
    assert_eq!(grid.boundary_edge_count().unwrap(), 32);
}

#[test]
fn invalid_edit_preserves_state() {
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(SculptConfig::from_bytes(b""), Err(ConfigError::EmptyOrOversized));
    assert_eq!(
        SculptConfig::from_bytes(b"max_dabs = 10\rmax_faces = 10\n"),
        Err(ConfigError::BareCr)
    );

    let mut mesh = SculptMesh::planar_grid(4, 4, 2.0, &cfg).unwrap();
    let snap = mesh.canonical_bytes();

    // Hostile out-of-band dabs fail before mutating mesh
    let bad_dab = SculptDab {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        radius: 0.0,
        strength: 0.5,
        pressure: 1.0,
        spacing: 0.1,
        stabilizer: 0.5,
        timestamp_us: 100,
    };
    assert_eq!(apply_dab(&mut mesh, &bad_dab, &cfg), Err(BrushError::OutOfBandDab("radius")));
    assert_eq!(mesh.canonical_bytes(), snap);

    let non_monotone = "schema=dab_stream_v1\n0,0,0,0.5,0.2,0.5,0.1,0.5,200\n0,0,0,0.5,0.2,0.5,0.1,0.5,100\n";
    assert_eq!(
        parse_dab_stream(non_monotone, &cfg),
        Err(BrushError::OutOfBandDab("timestamp_monotonic"))
    );
    assert!(matches!(
        SculptMesh::from_parts(vec![[f64::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], vec![1.0; 3], vec![[0, 1, 2]], &cfg),
        Err(MeshError::NonFiniteCoordinate)
    ));
}

#[test]
fn brush_replay_matches_contract() {
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut mesh = SculptMesh::planar_grid(16, 16, 4.0, &cfg).unwrap();
    let stream = "\
schema=dab_stream_v1
0.0, 0.0, 0.0, 1.2, 0.25, 0.80, 0.15, 0.65, 1000
0.25, 0.0, 0.0, 1.2, 0.25, 0.60, 0.15, 0.65, 2000
";
    let dabs = parse_dab_stream(stream, &cfg).unwrap();
    assert_eq!(dabs.len(), 2);
    assert!((dabs[0].pressure - 0.80).abs() < 1e-12);
    assert!((dabs[0].spacing - 0.15).abs() < 1e-12);
    assert!((dabs[0].stabilizer - 0.65).abs() < 1e-12);

    // Analytic check on first dab at center vertex (0, 0, 0) where d = 0 -> exact y_disp = strength * pressure:
    let touched0 = apply_dab(&mut mesh, &dabs[0], &cfg).unwrap();
    assert!(touched0 > 10);
    let center_idx = 8 * 17 + 8;
    let expected_center_y = 0.25 * 0.80;
    assert!((mesh.positions[center_idx][1] - expected_center_y).abs() <= cfg.displacement_atol);

    let touched1 = apply_dab(&mut mesh, &dabs[1], &cfg).unwrap();
    assert!(touched1 > 10);
}

#[test]
fn topology_and_multires_reference() {
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut mesh = SculptMesh::planar_grid(4, 4, 4.0, &cfg).unwrap();
    mesh.vert_masks[12] = 0.25; // interior vertex at (2, 2)
    let before_open = mesh.boundary_edge_count().unwrap();
    let mut hist = SculptHistory::new(cfg.max_undo_steps);
    let snap0 = mesh.canonical_bytes();

    // Pick interior edge shared by triangles around vertex 12 (center vertex `(2, 2)` and vertex `7 = (2, 1)` -> interior edge `(7, 12)`)
    hist.push_before(&mesh);
    let mid_idx = split_interior_edge(&mut mesh, 7, 12, &cfg).unwrap();
    assert_eq!(mesh.triangles.len(), 34);
    assert_eq!(mesh.boundary_edge_count().unwrap(), before_open);
    assert!((mesh.vert_masks[mid_idx] - 0.625).abs() < 1e-12);

    // Boundary edge `(0, 1)` MUST be refused for collapse to preserve boundary invariance:
    assert!(collapse_interior_edge(&mut mesh, 0, 1, &cfg).is_err());

    // Collapse interior edge `(7, mid_idx)` cleanly while preserving boundary count and manifoldness:
    collapse_interior_edge(&mut mesh, 7, mid_idx, &cfg).unwrap();
    assert_eq!(mesh.triangles.len(), 32);
    assert_eq!(mesh.boundary_edge_count().unwrap(), before_open);

    // Undo restores exact canonical bytes:
    assert!(hist.undo(&mut mesh));
    assert_eq!(mesh.canonical_bytes(), snap0);

    // Multiresolution subdivide -> displace top level -> coarsen -> return to level 1 preserves fine detail
    let base = SculptMesh::planar_grid(4, 4, 4.0, &cfg).unwrap();
    let mut mres = MultiresStack::new(base);
    let lvl1 = mres.subdivide(&cfg).unwrap();
    assert_eq!(lvl1, 1);
    assert_eq!(mres.active_mesh().triangles.len(), 128);
    let mut detail_idx = mres.active_mesh().positions.len() - 1;
    for (i, p) in mres.active_mesh().positions.iter().enumerate() {
        if p[0].abs() < 1e-12 && p[2].abs() < 1e-12 {
            detail_idx = i;
            break;
        }
    }
    let dab = SculptDab {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        radius: 1.0,
        strength: 0.4,
        pressure: 1.0,
        spacing: 0.1,
        stabilizer: 0.5,
        timestamp_us: 100,
    };
    let _ = apply_dab(mres.active_mesh_mut(), &dab, &cfg).unwrap();
    let peak_y = mres.active_mesh().positions[detail_idx][1];
    assert!((peak_y - 0.4).abs() <= cfg.displacement_atol);

    mres.switch_level(0).unwrap();
    assert_eq!(mres.active_level, 0);
    mres.switch_level(1).unwrap();
    assert!((mres.active_mesh().positions[detail_idx][1] - peak_y).abs() <= cfg.displacement_atol);
}

#[test]
fn dirty_chunk_dab_matches_full_dab_and_chunked_dyntopo() {
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut full_mesh = SculptMesh::planar_grid(32, 32, 8.0, &cfg).unwrap();
    let mut chunked_mesh = full_mesh.clone();
    let mut grid = ChunkGrid::from_mesh(&chunked_mesh, 8, 8);

    let dabs = [
        SculptDab {
            x: -0.4,
            y: 0.0,
            z: 0.3,
            radius: 1.4,
            strength: 0.25,
            pressure: 0.9,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 100,
        },
        SculptDab {
            x: 0.5,
            y: 0.0,
            z: -0.2,
            radius: 1.1,
            strength: 0.18,
            pressure: 0.75,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 200,
        },
    ];

    for dab in &dabs {
        let t_full = apply_dab(&mut full_mesh, dab, &cfg).unwrap();
        let res = apply_dab_dirty_chunks(&mut chunked_mesh, &mut grid, dab, &cfg).unwrap();
        assert_eq!(res.touched_verts, t_full);
    }

    assert_eq!(chunked_mesh.canonical_bytes(), full_mesh.canonical_bytes());
    for (nc, nf) in chunked_mesh.normals.iter().zip(&full_mesh.normals) {
        for k in 0..3 {
            assert!((nc[k] - nf[k]).abs() <= 1e-12);
        }
    }

    // Chunked dyntopo split & collapse preserve boundary count and manifoldness
    let before_open = chunked_mesh.boundary_edge_count().unwrap();
    let u = 16 * 33 + 16;
    let v = u + 1;
    let split = split_interior_edge_chunked(&mut chunked_mesh, &mut grid, u, v, &cfg).unwrap();
    let mid = split.new_vertex.unwrap();
    assert_eq!(chunked_mesh.triangles.len(), 32 * 32 * 2 + 2);
    assert_eq!(chunked_mesh.boundary_edge_count().unwrap(), before_open);

    collapse_interior_edge_chunked(&mut chunked_mesh, &mut grid, u, mid, &cfg).unwrap();
    assert_eq!(chunked_mesh.triangles.len(), 32 * 32 * 2);
    assert_eq!(chunked_mesh.boundary_edge_count().unwrap(), before_open);
}

#[test]
fn gpu_stroke_render_and_exact_undo_rollback() {
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut mesh = SculptMesh::planar_grid(64, 64, 8.0, &cfg).unwrap();
    let mut grid = ChunkGrid::from_mesh(&mesh, 8, 8);
    let mut undo = ChunkUndoHistory::new(cfg.max_undo_steps);
    let snap0 = mesh.canonical_bytes();

    let mut gpu = GpuSculptRenderer::new(&mesh, 64, 64).expect("hardware wgpu renderer");
    let cam = CameraUniforms::default_sculpt([0.0, 0.0, 0.0, 0.0]);
    let pixels_before = gpu.render_and_readback(&cam).expect("render before stroke");
    assert_eq!(pixels_before.len(), 512 * 512 * 4);

    // Non-empty lit shaded mesh: must have many non-background pixels
    let bg = [pixels_before[0], pixels_before[1], pixels_before[2], pixels_before[3]];
    let lit_pixels = pixels_before
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != bg)
        .count();
    assert!(lit_pixels > 50_000, "expected lit mesh pixels, got {lit_pixels}");

    // Apply multi-dab stroke using localized chunk upload
    let stroke = [
        SculptDab {
            x: -0.6,
            y: 0.0,
            z: 0.0,
            radius: 1.5,
            strength: 0.65,
            pressure: 1.0,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 1000,
        },
        SculptDab {
            x: 0.0,
            y: 0.0,
            z: 0.2,
            radius: 1.5,
            strength: 0.75,
            pressure: 1.0,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 2000,
        },
        SculptDab {
            x: 0.6,
            y: 0.0,
            z: -0.2,
            radius: 1.5,
            strength: 0.65,
            pressure: 1.0,
            spacing: 0.1,
            stabilizer: 0.5,
            timestamp_us: 3000,
        },
    ];

    for dab in &stroke {
        let res = apply_dab_dirty_chunks(&mut mesh, &mut grid, dab, &cfg).unwrap();
        assert!(res.touched_verts > 100);
        assert!(!res.dirty_vert_spans.is_empty());
        undo.push_delta(res.delta);
        let uploaded = gpu.upload_dirty_spans(&mesh, &res.dirty_vert_spans).unwrap();
        assert!(uploaded > 0);
    }

    let pixels_after = gpu.render_and_readback(&cam).expect("render after stroke");
    let changed_pixels = pixels_before
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels_after.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed_pixels > 500,
        "expected visible shaded pixel changes after sculpt stroke, got {changed_pixels}"
    );

    // Exact undo rollback restores both canonical mesh bytes AND rendered GPU pixels
    while let Some(spans) = undo.undo(&mut mesh, &mut grid) {
        gpu.upload_dirty_spans(&mesh, &spans).unwrap();
    }
    assert_eq!(mesh.canonical_bytes(), snap0);
    let pixels_undone = gpu.render_and_readback(&cam).expect("render after undo");
    assert_eq!(pixels_undone, pixels_before);

    // Redo restores sculpted pixels cleanly
    while let Some(spans) = undo.redo(&mut mesh, &mut grid) {
        gpu.upload_dirty_spans(&mesh, &spans).unwrap();
    }
    let pixels_redone = gpu.render_and_readback(&cam).expect("render after redo");
    assert_eq!(pixels_redone, pixels_after);
}
