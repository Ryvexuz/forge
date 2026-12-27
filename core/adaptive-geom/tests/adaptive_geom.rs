use std::collections::HashMap;
use std::path::Path;

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, MAX_CLUSTER_TRIS, MAX_CLUSTER_VERTS, MutableClusterGrid,
    SourceMesh, VoxelBrickLod, VoxelGiGrid, clusterize_mesh, compute_scale_inv, decode_oct_normal,
    dequantize_pos, encode_oct_normal, is_cone_backfacing, quantize_pos,
};

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

fn normalize3(a: [f32; 3]) -> [f32; 3] {
    let l = len3(a);
    [a[0] / l, a[1] / l, a[2] / l]
}

#[test]
fn approved_dependencies_manifest() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest_path).expect("read Cargo.toml");
    let deps_section = text
        .split("[dependencies]")
        .nth(1)
        .expect("[dependencies] section must exist");
    let non_empty_lines: Vec<&str> = deps_section
        .lines()
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(
        non_empty_lines,
        [
            "meshopt = { workspace = true }",
            "threads = { path = \"../threads\" }"
        ],
        "adaptive-geom must depend only on the approved meshopt crate and the shared threads"
    );
}

#[test]
fn quantization_and_oct_normal_error_bounds() {
    let min = [-12.5, 4.0, -30.0];
    let extent = [25.0, 16.0, 60.0];
    let scale_inv = compute_scale_inv(extent);

    for i in 0..=20 {
        let t = i as f32 / 20.0;
        let p = [
            min[0] + extent[0] * t,
            min[1] + extent[1] * (1.0 - t),
            min[2] + extent[2] * ((t * 1.7) % 1.0),
        ];
        let q = quantize_pos(p, min, scale_inv);
        let dp = dequantize_pos(q, min, extent);
        for k in 0..3 {
            let err = (dp[k] - p[k]).abs();
            let bound = extent[k] / 65535.0 + 1e-5;
            assert!(
                err <= bound,
                "axis {k} quantization error {err} exceeded {bound}"
            );
        }
    }

    // Test octahedral normal encoding across all octants including z < 0.
    let ico = SourceMesh::icosphere(2, 1.0);
    let mut max_ang_err = 0.0_f32;
    for &n in &ico.normals {
        let q = encode_oct_normal(n);
        let dn = decode_oct_normal(q);
        let cos_ang = dot3(normalize3(n), normalize3(dn)).clamp(-1.0, 1.0);
        let ang = cos_ang.acos();
        if ang > max_ang_err {
            max_ang_err = ang;
        }
    }
    assert!(
        max_ang_err < 1e-3,
        "octahedral max angular error {max_ang_err} exceeded 1e-3 rad"
    );
}

#[test]
fn clusterizer_respects_128_tri_and_vert_limits() {
    let terrain = SourceMesh::terrain_grid(64, 64, 128.0, 16.0);
    let clusters = clusterize_mesh(&terrain);
    assert!(!clusters.is_empty());

    let mut total_tris = 0usize;
    for c in &clusters {
        assert!(
            c.tris.len() <= MAX_CLUSTER_TRIS,
            "cluster {} has {} tris > {}",
            c.id,
            c.tris.len(),
            MAX_CLUSTER_TRIS
        );
        assert!(
            c.verts_q.len() <= MAX_CLUSTER_VERTS,
            "cluster {} has {} verts > {}",
            c.id,
            c.verts_q.len(),
            MAX_CLUSTER_VERTS
        );
        total_tris += c.tris.len();
        for &[a, b, d] in &c.tris {
            assert!((a as usize) < c.verts_q.len());
            assert!((b as usize) < c.verts_q.len());
            assert!((d as usize) < c.verts_q.len());
        }
    }
    assert_eq!(total_tris, terrain.indices.len());

    // Open terrain clusters should report boundary edges.
    assert!(!clusters[0].boundary_edges().is_empty());
}

#[test]
fn dag_monotonic_error_spheres_and_boundary_lock_continuity() {
    let mesh = SourceMesh::terrain_grid(48, 48, 96.0, 12.0);
    let dag = ClusterDag::build(&mesh);

    assert!(dag.levels.len() >= 3, "expected multi-level DAG");
    assert_eq!(dag.source_tri_count, mesh.indices.len());

    // Verify monotonic parent_error >= max(child.parent_error) + step across groups and levels.
    for g in &dag.groups {
        assert!(
            (2..=4).contains(&g.child_clusters.len()),
            "group {} had {} children (expected 2..=4)",
            g.id,
            g.child_clusters.len()
        );
        for &cid in &g.child_clusters {
            let child = &dag.clusters[cid];
            assert!((child.parent_error - g.parent_error).abs() < 1e-6);
            // Merged group sphere must enclose every child sphere.
            let dist = len3([
                child.sphere_center[0] - g.sphere_center[0],
                child.sphere_center[1] - g.sphere_center[1],
                child.sphere_center[2] - g.sphere_center[2],
            ]);
            assert!(
                dist + child.sphere_radius <= g.sphere_radius + 1e-3,
                "group {} sphere failed to enclose child {}",
                g.id,
                cid
            );
        }

        for &pid in &g.parent_clusters {
            let parent = &dag.clusters[pid];
            assert!(
                parent.parent_error > parent.child_error,
                "parent {} error {} not strictly > child_error {}",
                pid,
                parent.parent_error,
                parent.child_error
            );
            for &cid in &g.child_clusters {
                let child = &dag.clusters[cid];
                assert!(
                    parent.parent_error > child.parent_error,
                    "non-monotonic parent_error: parent {} <= child {}",
                    parent.parent_error,
                    child.parent_error
                );
            }
        }
    }

    // Verify locked shared boundary vertices between sibling groups at level 0 remain present
    // in the simplified parent clusters (no boundary cracks).
    let qkey = |p: [f32; 3]| -> [i64; 3] {
        [
            (p[0] * 100.0).round() as i64,
            (p[1] * 100.0).round() as i64,
            (p[2] * 100.0).round() as i64,
        ]
    };

    let lvl0_groups: Vec<&adaptive_geom::ClusterGroup> =
        dag.groups.iter().filter(|g| g.level == 0).collect();
    let mut key_groups: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
    for g in &lvl0_groups {
        for &cid in &g.child_clusters {
            let c = &dag.clusters[cid];
            for vi in 0..c.verts_q.len() {
                let k = qkey(c.decode_vertex_pos(vi));
                let entry = key_groups.entry(k).or_default();
                if !entry.contains(&g.id) {
                    entry.push(g.id);
                }
            }
        }
    }

    for g in &lvl0_groups {
        let mut parent_keys = HashMap::new();
        for &pid in &g.parent_clusters {
            let p = &dag.clusters[pid];
            for vi in 0..p.verts_q.len() {
                parent_keys.insert(qkey(p.decode_vertex_pos(vi)), ());
            }
        }
        // Every shared vertex belonging to both `g` and another group must still exist in `g`'s parent(s).
        for &cid in &g.child_clusters {
            let c = &dag.clusters[cid];
            for vi in 0..c.verts_q.len() {
                let pos = c.decode_vertex_pos(vi);
                let k = qkey(pos);
                if key_groups[&k].len() > 1 {
                    let found = (-1..=1).any(|dx| {
                        (-1..=1).any(|dy| {
                            (-1..=1).any(|dz| {
                                parent_keys.contains_key(&[k[0] + dx, k[1] + dy, k[2] + dz])
                            })
                        })
                    });
                    assert!(
                        found,
                        "shared boundary vertex at {pos:?} in group {} was dropped during simplification",
                        g.id
                    );
                }
            }
        }
    }
}

#[test]
fn dag_cut_transitions_and_frustum_backface_culling() {
    let ico = SourceMesh::icosphere(4, 10.0); // 5,120 tris
    let dag = ClusterDag::build(&ico);

    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.5,
    };

    // Near: HW clusters.
    let near = dag.select_cut(
        &CameraView {
            eye: [0.0, 0.0, 24.0],
            forward: [0.0, 0.0, -1.0],
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: 1920,
            viewport_h: 1080,
            enable_frustum: true,
            enable_backface: true,
        },
        &cfg,
    );
    assert!(!near.hw_clusters.is_empty());
    assert!(near.culled_backface > 0, "far hemisphere of icosphere must backface cull");

    // Mid: SW clusters.
    let mid = dag.select_cut(
        &CameraView {
            eye: [0.0, 0.0, 320.0],
            forward: [0.0, 0.0, -1.0],
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: 1920,
            viewport_h: 1080,
            enable_frustum: true,
            enable_backface: true,
        },
        &cfg,
    );
    assert!(!mid.sw_clusters.is_empty());
    assert!(mid.active_tris <= near.active_tris);

    // Far: voxel bricks.
    let far = dag.select_cut(
        &CameraView {
            eye: [0.0, 0.0, 3000.0],
            forward: [0.0, 0.0, -1.0],
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: 1920,
            viewport_h: 1080,
            enable_frustum: true,
            enable_backface: false,
        },
        &cfg,
    );
    assert!(!far.voxel_bricks.is_empty());

    // Looking completely away: frustum cull drops everything cleanly.
    let away = dag.select_cut(
        &CameraView {
            eye: [0.0, 0.0, 30.0],
            forward: [0.0, 0.0, 1.0],
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: 1920,
            viewport_h: 1080,
            enable_frustum: true,
            enable_backface: false,
        },
        &cfg,
    );
    assert!(away.culled_frustum > 0);
    assert_eq!(away.active_tris, 0);
    assert!(away.voxel_bricks.is_empty());

    // Zero dropped geometry inside frustum when subpixel & backface culling disabled.
    let no_cull_cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 0.0,
        subpixel_cull_px: 0.0,
    };
    let full = dag.select_cut(
        &CameraView {
            eye: [0.0, 0.0, 40.0],
            forward: [0.0, 0.0, -1.0],
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: 1920,
            viewport_h: 1080,
            enable_frustum: true,
            enable_backface: false,
        },
        &no_cull_cfg,
    );
    assert_eq!(full.culled_frustum, 0);
    assert_eq!(full.culled_backface, 0);
    assert_eq!(full.culled_subpixel, 0);
    assert!(full.active_tris > 0);

    // Direct backface cone unit check.
    assert!(is_cone_backfacing(
        [0.0, -20.0, 0.0],
        [0.0, 0.0, 0.0],
        1.0,
        [0.0, 1.0, 0.0],
        0.95
    ));
    assert!(!is_cone_backfacing(
        [0.0, 20.0, 0.0],
        [0.0, 0.0, 0.0],
        1.0,
        [0.0, 1.0, 0.0],
        0.95
    ));
}

#[test]
fn voxel_brick_anisotropic_opacity_and_gi_canopy_attenuation() {
    // Horizontal quad facing +Y.
    let positions = [
        [-2.0, 0.0, -2.0],
        [2.0, 0.0, -2.0],
        [2.0, 0.0, 2.0],
        [-2.0, 0.0, 2.0],
    ];
    let normals = [[0.0, 1.0, 0.0]; 4];
    let colors = [[0.2, 0.6, 0.2]; 4];
    let tris = [[0, 1, 2], [0, 2, 3]];

    let brick = VoxelBrickLod::from_triangles(&positions, &normals, &colors, &tris, false);
    assert!(brick.occupied_count() >= 16);
    // Top face (+Y = idx 2) has full coverage, whereas side (+X = idx 0) and underside (-Y = idx 3) are lower.
    assert!(
        brick.aniso_opacity[2] > brick.aniso_opacity[0],
        "expected +Y opacity ({}) > +X opacity ({})",
        brick.aniso_opacity[2],
        brick.aniso_opacity[0]
    );
    assert!(
        brick.aniso_opacity[2] > brick.aniso_opacity[3],
        "expected +Y opacity ({}) > -Y opacity ({})",
        brick.aniso_opacity[2],
        brick.aniso_opacity[3]
    );

    // Canopy GI attenuation: dense overhead canopy bricks shadow below while 2 bounces add indirect fill.
    let canopy = SourceMesh::canopy_forest(64, 7);
    let dag = ClusterDag::build(&canopy);
    let bricks: Vec<VoxelBrickLod> = dag
        .levels[0]
        .cluster_ids
        .iter()
        .filter_map(|&cid| dag.clusters[cid].voxel_brick_idx.map(|bi| dag.voxels[bi].clone()))
        .collect();

    let mut gi_0 = VoxelGiGrid::new(24, 12, 24, [-60.0, 0.0, -60.0], 5.0);
    gi_0.inject_bricks(&bricks);
    gi_0.propagate_sun_sky_bounce([0.0, 1.0, 0.0], [4.0, 3.8, 3.2], [0.5, 0.7, 1.0], 0);

    let mut gi_2 = VoxelGiGrid::new(24, 12, 24, [-60.0, 0.0, -60.0], 5.0);
    gi_2.inject_bricks(&bricks);
    gi_2.propagate_sun_sky_bounce([0.0, 1.0, 0.0], [4.0, 3.8, 3.2], [0.5, 0.7, 1.0], 2);

    let open_sky = gi_2.sample_irradiance([0.0, 52.0, 0.0], [0.0, 1.0, 0.0]);
    let under_canopy_0 = gi_0.sample_irradiance([0.0, 4.0, 0.0], [0.0, 1.0, 0.0]);
    let under_canopy_2 = gi_2.sample_irradiance([0.0, 4.0, 0.0], [0.0, 1.0, 0.0]);

    let lum = |c: [f32; 3]| (c[0] + c[1] + c[2]) / 3.0;
    assert!(
        lum(under_canopy_2) < lum(open_sky),
        "canopy must attenuate light below: under={} vs open={}",
        lum(under_canopy_2),
        lum(open_sky)
    );
    assert!(
        lum(under_canopy_2) >= lum(under_canopy_0),
        "2-bounce GI ({}) should be >= 0-bounce ({})",
        lum(under_canopy_2),
        lum(under_canopy_0)
    );
}

#[test]
fn mutable_cluster_grid_refit_matches_fresh_build() {
    let terrain = SourceMesh::terrain_grid(64, 64, 128.0, 16.0);
    let mut grid = MutableClusterGrid::new(terrain.clone());

    let mut new_pos = terrain.positions.clone();
    let mut new_norm = terrain.normals.clone();

    let dirty = [[10u32, 12u32], [11u32, 12u32]];
    let mut modified_verts = Vec::new();
    for &[cx, cz] in &dirty {
        for &cid in grid.clusters_in_chunk(cx, cz) {
            for &sv in &grid.dag.clusters[cid].source_vert_indices {
                modified_verts.push(sv as usize);
            }
        }
    }
    modified_verts.sort_unstable();
    modified_verts.dedup();
    assert!(!modified_verts.is_empty());

    for &vi in &modified_verts {
        new_pos[vi][1] += 6.25;
        new_norm[vi] = normalize3([0.15, 0.98, -0.1]);
    }

    let stats = grid.refit_dirty_chunks(&dirty, &new_pos, &new_norm);
    assert!(stats.clusters_updated >= 2);
    assert!(stats.clusters_updated <= 8);

    // Fresh rebuild with only those vertices updated inside the same chunk grid.
    let mut fresh_mesh = terrain;
    fresh_mesh.positions = grid.mesh.positions.clone();
    fresh_mesh.normals = grid.mesh.normals.clone();
    let fresh_grid = MutableClusterGrid::new(fresh_mesh);

    for &[cx, cz] in &dirty {
        let refit_cids = grid.clusters_in_chunk(cx, cz);
        let fresh_cids = fresh_grid.clusters_in_chunk(cx, cz);
        assert_eq!(refit_cids.len(), fresh_cids.len());
        for (&rcid, &fcid) in refit_cids.iter().zip(fresh_cids.iter()) {
            let rc = &grid.dag.clusters[rcid];
            let fc = &fresh_grid.dag.clusters[fcid];
            assert_eq!(rc.verts_q, fc.verts_q);
            assert_eq!(rc.normals_oct, fc.normals_oct);
            for k in 0..3 {
                assert!((rc.origin[k] - fc.origin[k]).abs() < 1e-5);
                assert!((rc.extent[k] - fc.extent[k]).abs() < 1e-5);
                assert!((rc.sphere_center[k] - fc.sphere_center[k]).abs() < 1e-4);
            }
            assert!((rc.sphere_radius - fc.sphere_radius).abs() < 1e-4);
        }
    }
}

#[test]
fn obj_and_heightfield_ingest_into_cluster_dag_and_reject_invalid() {
    let heights = vec![
        0.0, 2.0, 4.0, 2.0, // row 0
        1.0, 6.0, 8.0, 3.0, // row 1
        0.5, 4.0, 5.0, 1.5, // row 2
        0.0, 1.0, 2.0, 0.5, // row 3
    ];
    let hf_mesh = SourceMesh::from_heightfield(4, 4, &heights, 64.0, 10.0)
        .expect("build heightfield SourceMesh");
    assert_eq!(hf_mesh.positions.len(), 16);
    assert_eq!(hf_mesh.indices.len(), 18);
    // A switch back to Alpine must reuse the generated lowland, rock and snow
    // colors. The same high point becomes rock on a steep face.
    assert_eq!(hf_mesh.colors[0], [0.16, 0.38, 0.14]);
    assert_eq!(hf_mesh.colors[5], [0.42, 0.41, 0.44]);
    assert_eq!(hf_mesh.colors[6], [0.88, 0.91, 0.95]);
    assert_eq!(SourceMesh::alpine_color(0.8, 0.5), hf_mesh.colors[5]);
    let hf_dag = ClusterDag::build(&hf_mesh);
    assert_eq!(hf_dag.source_tri_count, 18);

    assert!(SourceMesh::from_heightfield(1, 4, &heights[..4], 64.0, 10.0).is_err());
    assert!(SourceMesh::from_heightfield(4, 4, &[f32::NAN; 16], 64.0, 10.0).is_err());

    let obj = "\
# Simple textured/quad cube snippet
v 0.0 0.0 0.0
v 2.0 0.0 0.0
v 2.0 2.0 0.0
v 0.0 2.0 0.0
v 0.0 0.0 -2.0
v 2.0 0.0 -2.0
v 2.0 2.0 -2.0
v 0.0 2.0 -2.0
f 1/1/1 2/2/1 3/3/1 4/4/1
f 6 5 8 7
f -4 -3 -2 -1
";
    let obj_mesh = SourceMesh::from_obj_str(obj).expect("parse quad + negative index OBJ");
    assert_eq!(obj_mesh.positions.len(), 8);
    assert_eq!(obj_mesh.indices.len(), 6);
    let obj_dag = ClusterDag::build(&obj_mesh);
    assert_eq!(obj_dag.source_tri_count, 6);

    assert!(SourceMesh::from_obj_str("v 0 0 0\nf 1 2 99\n").is_err());
    assert!(SourceMesh::from_obj_str("v NaN 0 0\n").is_err());
    assert!(SourceMesh::from_obj_str("# empty\n").is_err());
}
