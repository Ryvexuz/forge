use adaptive_geom::{BiomePropKind, ClusterDag, SceneryPropKind, SourceMesh};

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

fn assert_scenery_mesh_invariants(mesh: &SourceMesh, label: &str) {
    assert!(!mesh.positions.is_empty(), "{label}: positions empty");
    assert!(!mesh.indices.is_empty(), "{label}: indices empty");
    assert_eq!(
        mesh.positions.len(),
        mesh.normals.len(),
        "{label}: pos/normal len mismatch"
    );
    assert_eq!(
        mesh.positions.len(),
        mesh.colors.len(),
        "{label}: pos/color len mismatch"
    );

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
            "{label}: non-unit normal at {i}: len={l} ({n:?})"
        );
    }
    for (i, &c) in mesh.colors.iter().enumerate() {
        for ch in c {
            assert!(
                ch.is_finite() && (0.0..=1.0).contains(&ch),
                "{label}: out-of-range vertex color at {i}: {c:?}"
            );
        }
    }

    let vcount = mesh.positions.len() as u32;
    let mut signed_volume_x6 = 0.0_f64;
    for (ti, &[a, b, c]) in mesh.indices.iter().enumerate() {
        assert!(
            a < vcount && b < vcount && c < vcount,
            "{label}: tri {ti} index out of bounds"
        );
        assert!(
            a != b && b != c && c != a,
            "{label}: tri {ti} duplicate vertex index"
        );
        let pa = mesh.positions[a as usize];
        let pb = mesh.positions[b as usize];
        let pc = mesh.positions[c as usize];
        let fn_raw = cross3(sub3(pb, pa), sub3(pc, pa));
        let area2 = len3(fn_raw);
        assert!(
            area2 > 1e-6 && area2.is_finite(),
            "{label}: tri {ti} degenerate (2*area={area2})"
        );
        let face_n = [fn_raw[0] / area2, fn_raw[1] / area2, fn_raw[2] / area2];
        let avg_n = [
            mesh.normals[a as usize][0] + mesh.normals[b as usize][0] + mesh.normals[c as usize][0],
            mesh.normals[a as usize][1] + mesh.normals[b as usize][1] + mesh.normals[c as usize][1],
            mesh.normals[a as usize][2] + mesh.normals[b as usize][2] + mesh.normals[c as usize][2],
        ];
        assert!(
            dot3(face_n, avg_n) > 0.0,
            "{label}: tri {ti} winding disagrees with vertex normals: face_n={face_n:?}, avg_n={avg_n:?}"
        );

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
}

#[test]
fn scenery_props_are_deterministic_varied_and_outward_wound() {
    for kind in SceneryPropKind::ALL {
        let label = format!("{kind:?}");
        let m1 = SourceMesh::scenery_prop(kind, 101);
        let m2 = SourceMesh::scenery_prop(kind, 101);
        let m3 = SourceMesh::scenery_prop(kind, 202);
        let m4 = SourceMesh::scenery_prop(kind, 303);

        assert_scenery_mesh_invariants(&m1, &format!("{label}_101"));
        assert_scenery_mesh_invariants(&m3, &format!("{label}_202"));
        assert_scenery_mesh_invariants(&m4, &format!("{label}_303"));

        assert_eq!(
            m1.positions, m2.positions,
            "{label}: positions not deterministic"
        );
        assert_eq!(m1.normals, m2.normals, "{label}: normals not deterministic");
        assert_eq!(m1.colors, m2.colors, "{label}: colors not deterministic");
        assert_eq!(m1.indices, m2.indices, "{label}: indices not deterministic");

        assert_ne!(
            m1.positions, m3.positions,
            "{label}: seeds 101 and 202 must vary"
        );
        assert_ne!(
            m1.colors, m3.colors,
            "{label}: tints should vary across seeds"
        );

        let dag = ClusterDag::build(&m1);
        assert_eq!(dag.source_tri_count, m1.indices.len());
        assert!(!dag.clusters.is_empty());
    }
}

#[test]
fn biome_scenery_mapping_leaves_legacy_biome_prop_intact() {
    for kind in [
        BiomePropKind::AlpinePine,
        BiomePropKind::RedwoodTrunkCanopy,
        BiomePropKind::BasaltPillar,
    ] {
        let legacy = SourceMesh::biome_prop(kind, 42);
        let scenery = SourceMesh::scenery_prop_for_biome(kind, 42);
        assert_scenery_mesh_invariants(&scenery, &format!("biome_{kind:?}"));
        assert_ne!(
            legacy.positions, scenery.positions,
            "new scenery builder should produce improved geometry distinct from legacy biome_prop"
        );
    }
}
