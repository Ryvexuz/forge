use std::collections::HashMap;

use adaptive_geom::{
    BiomePropKind, CameraView, ClusterDag, CutConfig, DagInstance, DagScene, ParametricSolidKind,
    SourceMesh,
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

fn assert_valid_mesh_invariants(mesh: &SourceMesh, label: &str) {
    assert!(!mesh.positions.is_empty(), "{label}: positions empty");
    assert!(!mesh.indices.is_empty(), "{label}: indices empty");
    assert_eq!(mesh.positions.len(), mesh.normals.len(), "{label}: pos/norm mismatch");
    assert_eq!(mesh.positions.len(), mesh.colors.len(), "{label}: pos/color mismatch");

    for (i, &p) in mesh.positions.iter().enumerate() {
        assert!(
            p[0].is_finite() && p[1].is_finite() && p[2].is_finite(),
            "{label}: non-finite position at {i}: {p:?}"
        );
    }
    for (i, &n) in mesh.normals.iter().enumerate() {
        assert!(
            n[0].is_finite() && n[1].is_finite() && n[2].is_finite(),
            "{label}: non-finite normal at {i}: {n:?}"
        );
        let l = len3(n);
        assert!(
            (l - 1.0).abs() < 1e-4,
            "{label}: non-unit normal at {i}: len={l}"
        );
    }
    let vcount = mesh.positions.len() as u32;
    for (ti, &[a, b, c]) in mesh.indices.iter().enumerate() {
        assert!(
            a < vcount && b < vcount && c < vcount,
            "{label}: tri {ti} index out of bounds: [{a}, {b}, {c}] vs {vcount}"
        );
        assert!(
            a != b && b != c && c != a,
            "{label}: tri {ti} degenerate indices: [{a}, {b}, {c}]"
        );
    }
}

fn assert_watertight_manifold(mesh: &SourceMesh, label: &str) {
    assert_valid_mesh_invariants(mesh, label);

    let mut undirected_counts: HashMap<(u32, u32), u32> = HashMap::new();
    let mut directed_counts: HashMap<(u32, u32), u32> = HashMap::new();
    let mut signed_volume_x6 = 0.0_f64;

    for &[a, b, c] in &mesh.indices {
        for &(u, v) in &[(a, b), (b, c), (c, a)] {
            let key = if u < v { (u, v) } else { (v, u) };
            *undirected_counts.entry(key).or_insert(0) += 1;
            *directed_counts.entry((u, v)).or_insert(0) += 1;
        }
        let pa = mesh.positions[a as usize];
        let pb = mesh.positions[b as usize];
        let pc = mesh.positions[c as usize];
        let pa64 = [pa[0] as f64, pa[1] as f64, pa[2] as f64];
        let pb64 = [pb[0] as f64, pb[1] as f64, pb[2] as f64];
        let pc64 = [pc[0] as f64, pc[1] as f64, pc[2] as f64];
        let cx = pb64[1] * pc64[2] - pb64[2] * pc64[1];
        let cy = pb64[2] * pc64[0] - pb64[0] * pc64[2];
        let cz = pb64[0] * pc64[1] - pb64[1] * pc64[0];
        signed_volume_x6 += pa64[0] * cx + pa64[1] * cy + pa64[2] * cz;
    }

    assert!(
        signed_volume_x6 > 0.0,
        "{label}: expected positive outward signed volume, got {signed_volume_x6}"
    );
    for (&edge, &count) in &undirected_counts {
        assert_eq!(
            count, 2,
            "{label}: undirected edge {edge:?} has degree {count} != 2 (not watertight)"
        );
    }
    for (&(u, v), &count) in &directed_counts {
        assert_eq!(count, 1, "{label}: duplicate directed half-edge ({u}, {v})");
        assert_eq!(
            directed_counts.get(&(v, u)).copied().unwrap_or(0),
            1,
            "{label}: missing opposite half-edge for ({u}, {v})"
        );
    }

    // Closed genus-0 topological 2-manifold Euler check: V - E + F == 2.
    let v = mesh.positions.len() as isize;
    let e = undirected_counts.len() as isize;
    let f = mesh.indices.len() as isize;
    assert_eq!(
        v - e + f,
        2,
        "{label}: expected Euler characteristic V({v})-E({e})+F({f}) == 2"
    );
}

#[test]
fn parametric_solids_watertight_manifold_and_validation() {
    let variants = [
        ("FilletedBracket", ParametricSolidKind::FilletedBracket),
        ("FlangedPlate", ParametricSolidKind::FlangedPlate),
        ("ChamferedBlock", ParametricSolidKind::ChamferedBlock),
    ];

    for (name, kind) in variants {
        // Filleted version
        let solid = SourceMesh::parametric_solid(kind, [1.2, 0.8, 0.6], 0.08, 4)
            .unwrap_or_else(|e| panic!("{name} filleted failed: {e}"));
        assert_watertight_manifold(&solid, &format!("{name}_filleted"));

        let dag = ClusterDag::build(&solid);
        assert_eq!(dag.source_tri_count, solid.indices.len());
        assert!(!dag.clusters.is_empty());
        assert!(!dag.voxels.is_empty());

        // Verify welded leaf clusters from ClusterDag::build have zero open global boundary edges.
        let mut leaf_edge_counts: HashMap<([i64; 3], [i64; 3]), u32> = HashMap::new();
        let qk = |p: [f32; 3]| -> [i64; 3] {
            [
                (p[0] * 1000.0).round() as i64,
                (p[1] * 1000.0).round() as i64,
                (p[2] * 1000.0).round() as i64,
            ]
        };
        for &cid in &dag.levels[0].cluster_ids {
            let c = &dag.clusters[cid];
            for &[a, b, d] in &c.tris {
                let pa = qk(c.decode_vertex_pos(a as usize));
                let pb = qk(c.decode_vertex_pos(b as usize));
                let pd = qk(c.decode_vertex_pos(d as usize));
                for (u, v) in [(pa, pb), (pb, pd), (pd, pa)] {
                    let key = if u < v { (u, v) } else { (v, u) };
                    *leaf_edge_counts.entry(key).or_insert(0) += 1;
                }
            }
        }
        assert!(
            leaf_edge_counts.values().all(|&cnt| cnt == 2),
            "{name}: leaf ClusterDag clusters must remain globally watertight"
        );

        // Sharp-edged version (fillet_r == 0.0)
        let sharp = SourceMesh::parametric_solid(kind, [1.0, 0.7, 0.5], 0.0, 2)
            .unwrap_or_else(|e| panic!("{name} sharp failed: {e}"));
        assert_watertight_manifold(&sharp, &format!("{name}_sharp"));
    }

    // Invalid input checks
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::ChamferedBlock, [0.0, 1.0, 1.0], 0.05, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::ChamferedBlock, [1.0, -0.5, 1.0], 0.05, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::FilletedBracket, [f32::NAN, 1.0, 1.0], 0.05, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::FlangedPlate, [1.0, f32::INFINITY, 1.0], 0.05, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::ChamferedBlock, [1.0, 1.0, 1.0], -0.1, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::ChamferedBlock, [1.0, 1.0, 1.0], f32::NAN, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::ChamferedBlock, [1.0, 1.0, 1.0], 0.5, 3).is_err());
    assert!(SourceMesh::parametric_solid(ParametricSolidKind::FilletedBracket, [1.0, 1.0, 1.0], 0.1, 1).is_err());
}

#[test]
fn biome_props_all_variants_and_cluster_dag() {
    let kinds = [
        ("AlpinePine", BiomePropKind::AlpinePine),
        ("RedwoodTrunkCanopy", BiomePropKind::RedwoodTrunkCanopy),
        ("BasaltPillar", BiomePropKind::BasaltPillar),
    ];

    for (name, kind) in kinds {
        let m1 = SourceMesh::biome_prop(kind, 42);
        let m2 = SourceMesh::biome_prop(kind, 42);
        let m3 = SourceMesh::biome_prop(kind, 999);

        assert_valid_mesh_invariants(&m1, name);
        assert_eq!(m1.positions, m2.positions, "{name}: same seed must be deterministic");
        assert_ne!(m1.positions, m3.positions, "{name}: different seeds should vary");

        let dag = ClusterDag::build(&m1);
        assert_eq!(dag.source_tri_count, m1.indices.len());
        assert!(!dag.clusters.is_empty());
        assert!(!dag.voxels.is_empty());
        assert!(dag.levels.len() >= 2, "{name}: expected multi-level DAG");
    }
}

#[test]
fn dag_scene_zero_duplication_and_validation() {
    let pine = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 11);
    let basalt = SourceMesh::biome_prop(BiomePropKind::BasaltPillar, 22);
    let pine_tris = pine.indices.len();
    let basalt_tris = basalt.indices.len();

    let mut scene = DagScene::new();
    let pine_id = scene.add_mesh("pine", ClusterDag::build(&pine));
    let basalt_id = scene.add_mesh("basalt", ClusterDag::build(&basalt));

    for i in 0..24u64 {
        let mesh_id = if i % 2 == 0 { pine_id } else { basalt_id };
        let x = (i % 6) as f32 * 18.0 - 45.0;
        let z = (i / 6) as f32 * 18.0 - 27.0;
        scene
            .add_instance_trs(i + 1, mesh_id, [x, 0.0, z], i as f32 * 0.35, 1.0 + (i % 3) as f32 * 0.25, [1.0, 1.0, 1.0])
            .expect("valid instance TRS");
    }

    assert_eq!(scene.meshes.len(), 2);
    assert_eq!(scene.instances.len(), 24);
    let unique_tris = scene.unique_source_tri_count();
    let total_tris = scene.total_instanced_tri_count();
    assert_eq!(unique_tris, pine_tris + basalt_tris);
    assert_eq!(total_tris, 12 * pine_tris + 12 * basalt_tris);
    assert!(
        total_tris >= 10 * unique_tris,
        "expected >= 10x instancing amplification: total={total_tris} vs unique={unique_tris}"
    );

    // Invalid TRS and mesh_id errors
    assert!(scene.add_instance_trs(99, pine_id, [0.0, 0.0, 0.0], 0.0, 0.0, [1.0; 3]).is_err());
    assert!(scene.add_instance_trs(99, pine_id, [0.0, 0.0, 0.0], 0.0, -1.5, [1.0; 3]).is_err());
    assert!(scene.add_instance_trs(99, pine_id, [0.0, 0.0, 0.0], 0.0, f32::NAN, [1.0; 3]).is_err());
    assert!(scene.add_instance_trs(99, pine_id, [f32::INFINITY, 0.0, 0.0], 0.0, 1.0, [1.0; 3]).is_err());
    assert!(scene.add_instance_trs(99, 999, [0.0, 0.0, 0.0], 0.0, 1.0, [1.0; 3]).is_err());
    assert!(DagInstance::from_trs(1, 0, [0.0; 3], 0.0, 1.0, [1.0; 3], [0.0; 3], -1.0).is_err());

    // Verify model_matrix * inv_model_matrix == Identity
    let inst = &scene.instances[3];
    let m = inst.model_matrix;
    let inv = inst.inv_model_matrix;
    for (c, inv_col) in inv.iter().enumerate() {
        let prod_col = [
            m[0][0] * inv_col[0] + m[1][0] * inv_col[1] + m[2][0] * inv_col[2] + m[3][0] * inv_col[3],
            m[0][1] * inv_col[0] + m[1][1] * inv_col[1] + m[2][1] * inv_col[2] + m[3][1] * inv_col[3],
            m[0][2] * inv_col[0] + m[1][2] * inv_col[1] + m[2][2] * inv_col[2] + m[3][2] * inv_col[3],
            m[0][3] * inv_col[0] + m[1][3] * inv_col[1] + m[2][3] * inv_col[2] + m[3][3] * inv_col[3],
        ];
        for (r, &val) in prod_col.iter().enumerate() {
            let expected = if r == c { 1.0 } else { 0.0 };
            assert!(
                (val - expected).abs() < 1e-5,
                "M * M^-1 mismatch at ({r},{c}): {val} vs {expected}"
            );
        }
    }
}

#[test]
fn dag_scene_frustum_culling_and_uninstanced_cut_parity() {
    let ico = SourceMesh::icosphere(4, 10.0); // 5,120 tris
    let local_dag = ClusterDag::build(&ico);

    let translation = [45.0_f32, -12.0, -30.0];
    let yaw = 0.72_f32;
    let scale = 2.5_f32;

    // Build an un-instanced translated/rotated/scaled bake for direct parity comparison.
    let mut scene = DagScene::new();
    let mesh_id = scene.add_mesh("ico", local_dag);
    scene
        .add_instance_trs(1, mesh_id, translation, yaw, scale, [1.0, 1.0, 1.0])
        .expect("add inst");
    let m = scene.instances[0].model_matrix;

    let mut baked = ico.clone();
    for p in &mut baked.positions {
        *p = [
            m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
            m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
            m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
        ];
    }
    for n in &mut baked.normals {
        *n = normalize3([
            m[0][0] * n[0] + m[1][0] * n[1] + m[2][0] * n[2],
            m[0][1] * n[0] + m[1][1] * n[1] + m[2][1] * n[2],
            m[0][2] * n[0] + m[1][2] * n[1] + m[2][2] * n[2],
        ]);
    }
    let baked_dag = ClusterDag::build(&baked);

    let cfg = CutConfig {
        target_err_px: 1.0,
        sw_threshold_px: 8.0,
        voxel_crossover_px: 2.0,
        subpixel_cull_px: 0.5,
    };

    // Near: HW cut parity
    let near_view = CameraView {
        eye: [translation[0], translation[1], translation[2] + 60.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: true,
    };
    let inst_near = scene.select_cut(&near_view, &cfg);
    let bake_near = baked_dag.select_cut(&near_view, &cfg);
    assert_eq!(inst_near.visible_instances, 1);
    assert_eq!(inst_near.culled_instances, 0);
    assert!(!inst_near.hw_items.is_empty());
    assert!(!bake_near.hw_clusters.is_empty());
    let near_diff = (inst_near.active_tris as isize - bake_near.active_tris as isize).unsigned_abs();
    assert!(
        near_diff <= 256,
        "near active_tris parity: inst={} vs bake={}",
        inst_near.active_tris,
        bake_near.active_tris
    );

    // Mid: SW cut parity
    let mid_view = CameraView {
        eye: [translation[0], translation[1], translation[2] + 800.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: true,
    };
    let inst_mid = scene.select_cut(&mid_view, &cfg);
    let bake_mid = baked_dag.select_cut(&mid_view, &cfg);
    assert!(!inst_mid.sw_items.is_empty());
    assert!(!bake_mid.sw_clusters.is_empty());
    assert!(inst_mid.active_tris <= inst_near.active_tris);
    let mid_diff = (inst_mid.active_tris as isize - bake_mid.active_tris as isize).unsigned_abs();
    assert!(
        mid_diff <= 256,
        "mid active_tris parity: inst={} vs bake={}",
        inst_mid.active_tris,
        bake_mid.active_tris
    );

    // Far: voxel cut parity
    let far_view = CameraView {
        eye: [translation[0], translation[1], translation[2] + 7500.0],
        forward: [0.0, 0.0, -1.0],
        fov_y_rad: 60.0_f32.to_radians(),
        viewport_w: 1920,
        viewport_h: 1080,
        enable_frustum: true,
        enable_backface: false,
    };
    let inst_far = scene.select_cut(&far_view, &cfg);
    let bake_far = baked_dag.select_cut(&far_view, &cfg);
    assert!(!inst_far.voxel_items.is_empty());
    assert!(!bake_far.voxel_bricks.is_empty());

    // Add a second instance behind the camera to verify instance-level frustum culling.
    scene
        .add_instance_trs(2, mesh_id, [translation[0], translation[1], translation[2] + 500.0], 0.0, 1.0, [0.5, 0.5, 0.5])
        .expect("add behind-camera instance");
    let mixed = scene.select_cut(&near_view, &cfg);
    assert_eq!(mixed.visible_instances, 1);
    assert_eq!(mixed.culled_instances, 1);
}

#[test]
fn parametric_solid_small_valid_dims_remains_watertight_manifold() {
    for (name, kind) in [
        ("FilletedBracket", ParametricSolidKind::FilletedBracket),
        ("FlangedPlate", ParametricSolidKind::FlangedPlate),
        ("ChamferedBlock", ParametricSolidKind::ChamferedBlock),
    ] {
        let mesh = SourceMesh::parametric_solid(kind, [0.0002, 0.0002, 0.0002], 0.00004, 2)
            .unwrap_or_else(|e| panic!("{name} small valid dims failed: {e}"));
        assert_watertight_manifold(&mesh, &format!("{name}_small_valid"));
    }
}
