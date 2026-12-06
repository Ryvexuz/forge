use std::path::PathBuf;

use sculpt::brush::{BrushError, SculptDab, apply_dab, parse_dab_stream};
use sculpt::config::{ConfigError, SculptConfig};
use sculpt::dyntopo::{collapse_interior_edge, split_interior_edge};
use sculpt::mesh::{MeshError, SculptHistory, SculptMesh};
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
