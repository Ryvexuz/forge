//! Bit-identicality and edge-case tests for parallel FEM element stiffness
//! computation and deterministic global assembly.

use fem::elasticity::{
    PARALLEL_ELEMENT_THRESHOLD, assemble_tet3d_stiffness_with_workers,
    solve_tet3d_elasticity_general_with_workers, solve_tet3d_elasticity_with_workers,
};
use fem::{
    CsrMatrix, ElasticMaterial, FemConfig, SolverError, TetElasticProblem, TetElasticSolution,
    TetMesh, ThermalStrainLoad, TractionFace, Vec3, solve_tet3d_elasticity,
    solve_tet3d_elasticity_general,
};
use std::collections::HashMap;
use std::path::Path;

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn assert_f64_slice_bit_eq(a: &[f64], b: &[f64], label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: length mismatch");
    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
        assert_eq!(
            x.to_bits(),
            y.to_bits(),
            "{label}[{i}]: bit mismatch ({x:e} vs {y:e})"
        );
    }
}

fn assert_vec3_bit_eq(a: Vec3, b: Vec3, label: &str) {
    assert_eq!(a.x.to_bits(), b.x.to_bits(), "{label}.x bit mismatch");
    assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}.y bit mismatch");
    assert_eq!(a.z.to_bits(), b.z.to_bits(), "{label}.z bit mismatch");
}

fn assert_csr_bit_eq(a: &CsrMatrix, b: &CsrMatrix, label: &str) {
    assert_eq!(a.n, b.n, "{label}: matrix dimension mismatch");
    assert_eq!(a.row_ptr, b.row_ptr, "{label}: row_ptr mismatch");
    assert_eq!(a.col_idx, b.col_idx, "{label}: col_idx mismatch");
    assert_f64_slice_bit_eq(&a.values, &b.values, &format!("{label}.values"));
}

fn assert_solution_bit_eq(a: &TetElasticSolution, b: &TetElasticSolution, label: &str) {
    assert_f64_slice_bit_eq(
        &a.displacements,
        &b.displacements,
        &format!("{label}.displacements"),
    );
    assert_f64_slice_bit_eq(&a.reactions, &b.reactions, &format!("{label}.reactions"));
    assert_vec3_bit_eq(
        a.applied_force,
        b.applied_force,
        &format!("{label}.applied_force"),
    );
    assert_vec3_bit_eq(
        a.reaction_force,
        b.reaction_force,
        &format!("{label}.reaction_force"),
    );
    assert_vec3_bit_eq(
        a.force_residual,
        b.force_residual,
        &format!("{label}.force_residual"),
    );
    assert_vec3_bit_eq(
        a.moment_residual,
        b.moment_residual,
        &format!("{label}.moment_residual"),
    );
    assert_eq!(
        a.relative_force_residual.to_bits(),
        b.relative_force_residual.to_bits(),
        "{label}.relative_force_residual bit mismatch"
    );
    assert_eq!(
        a.relative_moment_residual.to_bits(),
        b.relative_moment_residual.to_bits(),
        "{label}.relative_moment_residual bit mismatch"
    );
    assert_eq!(
        a.element_stress_pa.len(),
        b.element_stress_pa.len(),
        "{label}.element_stress_pa len mismatch"
    );
    for (e, (sa, sb)) in a
        .element_stress_pa
        .iter()
        .zip(b.element_stress_pa.iter())
        .enumerate()
    {
        assert_f64_slice_bit_eq(sa, sb, &format!("{label}.element_stress_pa[{e}]"));
    }
    assert_f64_slice_bit_eq(
        &a.element_von_mises_pa,
        &b.element_von_mises_pa,
        &format!("{label}.element_von_mises_pa"),
    );
}

fn boundary_faces_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<[usize; 3]> {
    let mut faces: HashMap<[usize; 3], ([usize; 3], u32)> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for f in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            let mut key = f;
            key.sort_unstable();
            faces.entry(key).or_insert((f, 0)).1 += 1;
        }
    }
    let mut out: Vec<[usize; 3]> = faces
        .into_values()
        .filter(|&(f, n)| n == 1 && f.iter().all(|&i| keep(mesh.nodes[i])))
        .map(|(f, _)| f)
        .collect();
    out.sort_unstable();
    out
}

type DirichletBcs = Vec<(usize, f64)>;
type NodalForces = Vec<(usize, Vec3)>;

fn cantilever_bcs_and_loads(mesh: &TetMesh, lx: f64) -> (DirichletBcs, NodalForces) {
    let mut bcs = Vec::new();
    let mut forces = Vec::new();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            bcs.push((3 * i, 0.0));
            bcs.push((3 * i + 1, 0.0));
            bcs.push((3 * i + 2, 0.0));
        } else if (p.x - lx).abs() < 1e-12 {
            // Combined axial, bending, and torsional load to exercise all DOF couplings.
            forces.push((i, Vec3::new(120.0, -350.0, 45.0 * (p.y - 0.15))));
        }
    }
    (bcs, forces)
}

#[test]
fn global_stiffness_matrix_is_bit_identical_across_worker_counts() {
    let cfg = config();
    // 8 * 4 * 4 * 5 = 640 tets, well above PARALLEL_ELEMENT_THRESHOLD (256).
    let mesh = TetMesh::structured_box(1.6, 0.3, 0.25, 8, 4, 4);
    assert!(
        mesh.tets.len() > PARALLEL_ELEMENT_THRESHOLD,
        "test mesh must exceed parallel threshold"
    );

    let youngs = 207e9_f64;
    let poisson = 0.29_f64;

    let seq = assemble_tet3d_stiffness_with_workers(&mesh, youngs, poisson, cfg.max_dofs, 1)
        .expect("single-worker stiffness assembly must succeed");
    assert_eq!(seq.n, mesh.nodes.len() * 3);
    assert!(!seq.values.is_empty());

    for workers in [0, 2, 3, 4, 8, 64] {
        let par =
            assemble_tet3d_stiffness_with_workers(&mesh, youngs, poisson, cfg.max_dofs, workers)
                .expect("multi-worker stiffness assembly must succeed");
        assert_csr_bit_eq(&seq, &par, &format!("stiffness_workers_{workers}"));
    }
}

#[test]
fn solve_tet3d_elasticity_is_bit_identical_across_worker_counts() {
    let cfg = config();
    let lx = 2.0;
    // 10 * 4 * 4 * 5 = 800 tets, above PARALLEL_ELEMENT_THRESHOLD.
    let mesh = TetMesh::structured_box(lx, 0.3, 0.3, 10, 4, 4);
    assert!(mesh.tets.len() > PARALLEL_ELEMENT_THRESHOLD);

    let (bcs, forces) = cantilever_bcs_and_loads(&mesh, lx);
    let youngs = 70e9_f64;
    let poisson = 0.33_f64;

    let u_seq = solve_tet3d_elasticity_with_workers(&mesh, youngs, poisson, &bcs, &forces, &cfg, 1)
        .expect("single-worker solve must succeed");
    assert!(
        u_seq.iter().any(|&v| v.abs() > 1e-12),
        "displacements must be non-trivial"
    );

    for workers in [2, 3, 4, 8] {
        let u_par = solve_tet3d_elasticity_with_workers(
            &mesh, youngs, poisson, &bcs, &forces, &cfg, workers,
        )
        .expect("multi-worker solve must succeed");
        assert_f64_slice_bit_eq(&u_seq, &u_par, &format!("u_workers_{workers}"));
    }

    let u_default = solve_tet3d_elasticity(&mesh, youngs, poisson, &bcs, &forces, &cfg)
        .expect("default-worker solve must succeed");
    assert_f64_slice_bit_eq(&u_seq, &u_default, "u_default_workers");
}

#[test]
fn solve_tet3d_elasticity_general_is_bit_identical_across_worker_counts() {
    let cfg = config();
    let lx = 1.2;
    let ly = 0.24;
    let lz = 0.24;
    // 8 * 4 * 4 * 5 = 640 tets, above PARALLEL_ELEMENT_THRESHOLD.
    let mesh = TetMesh::structured_box(lx, ly, lz, 8, 4, 4);
    assert!(mesh.tets.len() > PARALLEL_ELEMENT_THRESHOLD);

    let materials = [
        ElasticMaterial {
            youngs_pa: 200e9,
            poisson: 0.30,
            alpha_per_k: 12e-6,
        },
        ElasticMaterial {
            youngs_pa: 70e9,
            poisson: 0.33,
            alpha_per_k: 23e-6,
        },
    ];
    let element_material: Vec<usize> = (0..mesh.tets.len()).map(|e| e % 2).collect();
    let (dirichlet, nodal_forces) = cantilever_bcs_and_loads(&mesh, lx);
    let tractions: Vec<TractionFace> = boundary_faces_where(&mesh, |p| (p.x - lx).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(1.5e6, -2.5e5, 1.0e5),
        })
        .collect();
    assert!(!tractions.is_empty());

    // Spatially varying temperature field so thermal RHS assembly is non-trivial.
    let temperatures_k: Vec<f64> = mesh
        .nodes
        .iter()
        .map(|p| 293.15 + 45.0 * (p.x / lx) + 12.0 * (p.y / ly) - 8.0 * (p.z / lz))
        .collect();

    let problem = TetElasticProblem {
        mesh: &mesh,
        materials: &materials,
        element_material: &element_material,
        dirichlet: &dirichlet,
        nodal_forces: &nodal_forces,
        tractions: &tractions,
        thermal: Some(ThermalStrainLoad {
            temperatures_k: &temperatures_k,
            reference_k: 293.15,
        }),
    };

    let sol_seq = solve_tet3d_elasticity_general_with_workers(&problem, &cfg, 1)
        .expect("single-worker general solve must succeed");
    assert!(sol_seq.relative_force_residual < 1e-10);
    assert!(sol_seq.relative_moment_residual < 1e-10);

    for workers in [2, 3, 4, 8] {
        let sol_par = solve_tet3d_elasticity_general_with_workers(&problem, &cfg, workers)
            .expect("multi-worker general solve must succeed");
        assert_solution_bit_eq(&sol_seq, &sol_par, &format!("general_workers_{workers}"));
    }

    let sol_default = solve_tet3d_elasticity_general(&problem, &cfg)
        .expect("default-worker general solve must succeed");
    assert_solution_bit_eq(&sol_seq, &sol_default, "general_default_workers");
}

#[test]
fn small_mesh_below_threshold_matches_across_workers() {
    let cfg = config();
    let lx = 1.0;
    // 2 * 2 * 2 * 5 = 40 tets, strictly below PARALLEL_ELEMENT_THRESHOLD.
    let mesh = TetMesh::structured_box(lx, 0.2, 0.2, 2, 2, 2);
    assert!(mesh.tets.len() < PARALLEL_ELEMENT_THRESHOLD);

    let (bcs, forces) = cantilever_bcs_and_loads(&mesh, lx);
    let mat_seq = assemble_tet3d_stiffness_with_workers(&mesh, 70e9, 0.3, cfg.max_dofs, 1).unwrap();
    let u_seq =
        solve_tet3d_elasticity_with_workers(&mesh, 70e9, 0.3, &bcs, &forces, &cfg, 1).unwrap();

    let materials = [ElasticMaterial {
        youngs_pa: 70e9,
        poisson: 0.3,
        alpha_per_k: 23e-6,
    }];
    let elem_mat = vec![0; mesh.tets.len()];
    let problem = TetElasticProblem {
        mesh: &mesh,
        materials: &materials,
        element_material: &elem_mat,
        dirichlet: &bcs,
        nodal_forces: &forces,
        tractions: &[],
        thermal: None,
    };
    let gen_seq = solve_tet3d_elasticity_general_with_workers(&problem, &cfg, 1).unwrap();

    for workers in [0, 2, 4, 8] {
        let mat_par =
            assemble_tet3d_stiffness_with_workers(&mesh, 70e9, 0.3, cfg.max_dofs, workers).unwrap();
        assert_csr_bit_eq(&mat_seq, &mat_par, &format!("small_mat_w{workers}"));

        let u_par =
            solve_tet3d_elasticity_with_workers(&mesh, 70e9, 0.3, &bcs, &forces, &cfg, workers)
                .unwrap();
        assert_f64_slice_bit_eq(&u_seq, &u_par, &format!("small_u_w{workers}"));

        let gen_par = solve_tet3d_elasticity_general_with_workers(&problem, &cfg, workers).unwrap();
        assert_solution_bit_eq(&gen_seq, &gen_par, &format!("small_gen_w{workers}"));
    }
}

#[test]
fn empty_degenerate_inverted_and_nan_meshes_fail_deterministically() {
    let cfg = config();
    let steel = [ElasticMaterial {
        youngs_pa: 200e9,
        poisson: 0.3,
        alpha_per_k: 12e-6,
    }];

    // 1. Empty meshes
    let empty_both = TetMesh {
        nodes: Vec::new(),
        tets: Vec::new(),
    };
    let empty_tets = TetMesh {
        nodes: vec![Vec3::ZERO; 4],
        tets: Vec::new(),
    };
    for empty in [&empty_both, &empty_tets] {
        for workers in [1, 4] {
            assert_eq!(
                assemble_tet3d_stiffness_with_workers(empty, 200e9, 0.3, cfg.max_dofs, workers)
                    .unwrap_err(),
                SolverError::InvalidInput("empty tet mesh")
            );
            assert_eq!(
                solve_tet3d_elasticity_with_workers(empty, 200e9, 0.3, &[], &[], &cfg, workers),
                Err(SolverError::InvalidInput("empty tet mesh"))
            );
            let problem = TetElasticProblem {
                mesh: empty,
                materials: &steel,
                element_material: &[],
                dirichlet: &[],
                nodal_forces: &[],
                tractions: &[],
                thermal: None,
            };
            assert_eq!(
                solve_tet3d_elasticity_general_with_workers(&problem, &cfg, workers),
                Err(SolverError::InvalidInput("empty tet mesh"))
            );
        }
    }

    // 2. Degenerate tet in a mesh above PARALLEL_ELEMENT_THRESHOLD
    let mut degen_mesh = TetMesh::structured_box(1.0, 0.3, 0.3, 8, 4, 4);
    assert!(degen_mesh.tets.len() > PARALLEL_ELEMENT_THRESHOLD);
    let mid = degen_mesh.tets.len() / 2;
    degen_mesh.tets[mid][3] = degen_mesh.tets[mid][0]; // repeated vertex -> zero volume
    let (bcs, forces) = cantilever_bcs_and_loads(&degen_mesh, 1.0);
    let elem_mat = vec![0; degen_mesh.tets.len()];

    let degen_problem = TetElasticProblem {
        mesh: &degen_mesh,
        materials: &steel,
        element_material: &elem_mat,
        dirichlet: &bcs,
        nodal_forces: &forces,
        tractions: &[],
        thermal: None,
    };
    for workers in [1, 4] {
        assert_eq!(
            assemble_tet3d_stiffness_with_workers(&degen_mesh, 200e9, 0.3, cfg.max_dofs, workers)
                .unwrap_err(),
            SolverError::InvalidInput("degenerate or inverted tetrahedron")
        );
        assert_eq!(
            solve_tet3d_elasticity_with_workers(
                &degen_mesh,
                200e9,
                0.3,
                &bcs,
                &forces,
                &cfg,
                workers
            ),
            Err(SolverError::InvalidInput(
                "degenerate or inverted tetrahedron"
            ))
        );
        assert_eq!(
            solve_tet3d_elasticity_general_with_workers(&degen_problem, &cfg, workers),
            Err(SolverError::InvalidInput(
                "degenerate tetrahedron (zero volume)"
            ))
        );
    }

    // 3. Deterministic error precedence across chunks: inverted tet in chunk 0,
    //    degenerate tet in a later chunk -> lowest element index error wins.
    let mut mixed_bad = TetMesh::structured_box(1.0, 0.3, 0.3, 8, 4, 4);
    mixed_bad.tets[2].swap(2, 3); // negative Jacobian in first chunk
    let last = mixed_bad.tets.len() - 1;
    mixed_bad.tets[last][3] = mixed_bad.tets[last][0]; // zero volume in last chunk
    let mixed_problem = TetElasticProblem {
        mesh: &mixed_bad,
        materials: &steel,
        element_material: &elem_mat,
        dirichlet: &bcs,
        nodal_forces: &forces,
        tractions: &[],
        thermal: None,
    };
    for workers in [1, 2, 4, 8] {
        assert_eq!(
            solve_tet3d_elasticity_general_with_workers(&mixed_problem, &cfg, workers),
            Err(SolverError::InvalidInput(
                "inverted tetrahedron (negative Jacobian)"
            ))
        );
    }

    // 4. NaN node coordinate in a large mesh
    let mut nan_mesh = TetMesh::structured_box(1.0, 0.3, 0.3, 8, 4, 4);
    let mid_node = nan_mesh.nodes.len() / 2;
    nan_mesh.nodes[mid_node].y = f64::NAN;
    for workers in [1, 4] {
        assert!(matches!(
            assemble_tet3d_stiffness_with_workers(&nan_mesh, 200e9, 0.3, cfg.max_dofs, workers),
            Err(SolverError::InvalidInput(_))
        ));
        assert!(matches!(
            solve_tet3d_elasticity_with_workers(
                &nan_mesh, 200e9, 0.3, &bcs, &forces, &cfg, workers
            ),
            Err(SolverError::InvalidInput(_))
        ));
    }

    // 5. Out-of-range node index in a large mesh
    let mut oob_mesh = TetMesh::structured_box(1.0, 0.3, 0.3, 8, 4, 4);
    let n_nodes = oob_mesh.nodes.len();
    oob_mesh.tets[300][2] = n_nodes + 5;
    for workers in [1, 4] {
        assert_eq!(
            assemble_tet3d_stiffness_with_workers(&oob_mesh, 200e9, 0.3, cfg.max_dofs, workers)
                .unwrap_err(),
            SolverError::InvalidInput("tet references out-of-range node")
        );
    }
}

#[test]
fn huge_worker_counts_do_not_overflow_chunk_sizing() {
    let mesh = TetMesh::structured_box(1.0, 0.3, 0.3, 8, 4, 4);
    assert!(mesh.tets.len() > PARALLEL_ELEMENT_THRESHOLD);
    let max_dofs = config().max_dofs;
    let seq = assemble_tet3d_stiffness_with_workers(&mesh, 70e9, 0.3, max_dofs, 1).unwrap();

    // `workers * 2` overflows for both of these.
    for workers in [usize::MAX / 2 + 1, usize::MAX] {
        let par =
            assemble_tet3d_stiffness_with_workers(&mesh, 70e9, 0.3, max_dofs, workers).unwrap();
        assert_csr_bit_eq(&seq, &par, &format!("huge_workers_{workers}"));
    }
}
