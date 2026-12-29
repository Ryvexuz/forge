//! Release performance benchmark for `domains/sim/fem`.
//!
//! Covers the primary user-facing entry points:
//! 1. `fem_tet4_assemble_16x8x8_x5`: Tet4 stiffness assembly (5120 tets, 4131 DOFs)
//! 2. `fem_tet4_general_12x6x6_x5`: General Tet4 elasticity solve with traction + thermal
//! 3. `fem_tet10_assemble_8x3x3_x3`: Tet10 modal stiffness+mass assembly (360 tets)
//! 4. `fem_tet10_solve_8x3x3`: Quadratic Tet10 static solve (360 tets)
//! 5. `fem_csr_solve_cg_12x6x6_x3`: Jacobi-PCG solve on assembled Tet4 stiffness

use fem::elasticity::assemble_tet3d_stiffness_with_workers;
use fem::{
    CsrBuilder, ElasticMaterial, FemConfig, SolidMaterial, Tet10Mesh, TetElasticProblem, TetMesh,
    ThermalStrainLoad, TractionFace, Vec3, assemble_solid_tet10, solve_tet3d_elasticity_general,
};
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

fn cfg() -> FemConfig {
    FemConfig {
        max_config_bytes: 65536,
        max_dofs: 200_000,
        cg_max_iters: 5000,
        cg_tol: 1e-8,
        deflection_tol_rel: 1e-3,
        modal_tol_rel: 1e-3,
        run_id: String::new(),
        artifact_subdir: String::new(),
    }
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

fn run_tet4_assemble() -> (f64, f64) {
    let c = cfg();
    let mesh = TetMesh::structured_box(2.0, 0.5, 0.5, 20, 10, 10);
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..5 {
        let mat = assemble_tet3d_stiffness_with_workers(&mesh, 200e9, 0.3, c.max_dofs, 4)
            .expect("assemble");
        check += mat.values.iter().take(64).sum::<f64>();
        black_box(mat);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, check)
}

fn run_tet4_general() -> (f64, f64) {
    let c = cfg();
    let lx = 1.8;
    let mesh = TetMesh::structured_box(lx, 0.3, 0.3, 14, 7, 7);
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
    let elem_mat: Vec<usize> = (0..mesh.tets.len()).map(|e| e % 2).collect();
    let mut dirichlet = Vec::new();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            dirichlet.push((3 * i, 0.0));
            dirichlet.push((3 * i + 1, 0.0));
            dirichlet.push((3 * i + 2, 0.0));
        }
    }
    let tractions: Vec<TractionFace> = boundary_faces_where(&mesh, |p| (p.x - lx).abs() < 1e-12)
        .into_iter()
        .map(|nodes| TractionFace {
            nodes,
            traction_pa: Vec3::new(0.0, -5.0e5, 0.0),
        })
        .collect();
    let temps: Vec<f64> = mesh
        .nodes
        .iter()
        .map(|p| 300.0 + 40.0 * (p.x / lx))
        .collect();
    let problem = TetElasticProblem {
        mesh: &mesh,
        materials: &materials,
        element_material: &elem_mat,
        dirichlet: &dirichlet,
        nodal_forces: &[],
        tractions: &tractions,
        thermal: Some(ThermalStrainLoad {
            temperatures_k: &temps,
            reference_k: 300.0,
        }),
    };

    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..5 {
        let sol = solve_tet3d_elasticity_general(&problem, &c).expect("general");
        check += sol.element_von_mises_pa.iter().copied().fold(0.0, f64::max);
        black_box(sol);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, check)
}

fn run_tet10_assemble() -> (f64, f64) {
    let c = cfg();
    let mesh = TetMesh::structured_box(1.2, 0.2, 0.2, 10, 4, 4);
    let mat = SolidMaterial {
        youngs: 200e9,
        nu: 0.3,
        density: 7850.0,
    };
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..3 {
        let sys = assemble_solid_tet10(&mesh, mat, |p| p.x.abs() < 1e-12, &c).expect("tet10 asm");
        check += sys.stiffness.values.iter().take(64).sum::<f64>();
        black_box(sys);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, check)
}

fn run_tet10_solve() -> (f64, f64) {
    let c = cfg();
    let lx = 1.2;
    let mesh = TetMesh::structured_box(lx, 0.2, 0.2, 10, 4, 4);
    let t10 = Tet10Mesh::from_linear(&mesh, &c).expect("tet10");
    let mut bcs = Vec::new();
    for (i, p) in t10.nodes().iter().enumerate() {
        if p.x.abs() < 1e-12 {
            bcs.push((3 * i, 0.0));
            bcs.push((3 * i + 1, 0.0));
            bcs.push((3 * i + 2, 0.0));
        }
    }
    let forces = t10
        .face_load(|p| {
            if (p.x - lx).abs() < 1e-12 {
                Some(Vec3::new(0.0, -1.0e5, 0.0))
            } else {
                None
            }
        })
        .expect("face load");

    let t0 = Instant::now();
    let sol = t10.solve(200e9, 0.3, &bcs, &forces, &c).expect("tet10 solve");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = sol.max_von_mises_pa + sol.rms_von_mises_pa;
    black_box(&sol);
    (ms, check)
}

fn run_csr_solve_cg() -> (f64, f64) {
    let c = cfg();
    let lx = 1.2;
    let mesh = TetMesh::structured_box(lx, 0.4, 0.4, 16, 8, 8);
    let k_raw = assemble_tet3d_stiffness_with_workers(&mesh, 200e9, 0.3, c.max_dofs, 4)
        .expect("assemble");
    let n = k_raw.n;
    let mut builder = CsrBuilder::new(n, c.max_dofs).expect("builder");
    for r in 0..n {
        for idx in k_raw.row_ptr[r]..k_raw.row_ptr[r + 1] {
            builder.add_entry(r, k_raw.col_idx[idx], k_raw.values[idx]);
        }
    }
    let mut bcs = Vec::new();
    let mut rhs = vec![0.0; n];
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            bcs.push((3 * i, 0.0));
            bcs.push((3 * i + 1, 0.0));
            bcs.push((3 * i + 2, 0.0));
        } else if (p.x - lx).abs() < 1e-12 {
            rhs[3 * i + 1] = -100.0;
        }
    }
    builder.apply_dirichlet(&mut rhs, &bcs).expect("bc");
    let k = builder.finish();

    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..5 {
        let u = k.solve_cg(&rhs, 5000, 1e-8).expect("cg");
        check += u.iter().map(|v| v.abs()).sum::<f64>();
        black_box(u);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, check)
}

type CaseFn = fn() -> (f64, f64);

fn main() {
    let cases: [(&str, CaseFn); 5] = [
        ("fem_tet4_assemble_20x10x10_x5", run_tet4_assemble),
        ("fem_tet4_general_14x7x7_x5", run_tet4_general),
        ("fem_tet10_assemble_10x4x4_x3", run_tet10_assemble),
        ("fem_tet10_solve_10x4x4", run_tet10_solve),
        ("fem_csr_solve_cg_16x8x8_x5", run_csr_solve_cg),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check:.9e})");
    }
}
