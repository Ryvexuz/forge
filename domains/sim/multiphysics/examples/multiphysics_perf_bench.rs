//! Release performance benchmark for `domains/sim/multiphysics`.
//!
//! Covers the primary user-facing entry points:
//! 1. `mp_steady_3d_convection`: 10x10x10 box (5000 tets) boundary face selection + steady conduction
//! 2. `mp_transient_3d_50steps`: 8x8x8 box (2560 tets) 50-step backward-Euler transient conduction
//! 3. `mp_thermo_elastic_transient_25steps`: 6x6x6 box (1080 tets) 25-step coupled thermo-elastic transient
//! 4. `mp_steady_radiation_3d`: 8x8x8 box (2560 tets) nonlinear steady conduction with radiation

use fem::{ElasticMaterial, FemConfig, TetMesh, Vec3};
use multiphysics::{
    CoupledThermalProblem, CoupledThermoElasticProblem, MultiPhysicsConfig, ThermalGeometry,
    ThermalMaterial,
};
use std::hint::black_box;
use std::time::Instant;

fn mp_cfg() -> MultiPhysicsConfig {
    MultiPhysicsConfig {
        max_config_bytes: 65536,
        max_elems: 200_000,
        poisson_tol: 1e-6,
        thermal_tol: 1e-6,
        bimetallic_tol_rel: 1e-3,
        run_id: String::new(),
        artifact_subdir: String::new(),
    }
}

fn fem_cfg() -> FemConfig {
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

fn run_steady_3d_convection() -> (f64, f64) {
    let cfg = mp_cfg();
    let mesh = TetMesh::structured_box(1.0, 0.5, 0.5, 16, 12, 12);
    let mat = ThermalMaterial {
        conductivity_w_m_k: 45.0,
        density_kg_m3: 7850.0,
        specific_heat_j_kg_k: 460.0,
    };
    let n_tets = mesh.tets.len();

    let t0 = Instant::now();
    let mut prob = CoupledThermalProblem::new(ThermalGeometry::Tet(mesh.clone()), vec![mat], vec![0; n_tets]);
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            prob.fix_temperature(i, 300.0);
        }
    }
    let conv_faces = prob.boundary_faces_where(|c| (c.x - 1.0).abs() < 1e-9);
    for f in conv_faces {
        prob.add_convection(f, 120.0, 420.0);
    }
    let flux_faces = prob.boundary_faces_where(|c| (c.y - 0.5).abs() < 1e-9);
    for f in flux_faces {
        prob.add_heat_flux(f, 5000.0);
    }
    let sol = prob.solve_steady(&cfg).expect("steady solve");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let sum: f64 = sol.temperatures_k.iter().sum();
    black_box(sum);
    (ms, sum)
}

fn run_transient_3d() -> (f64, f64) {
    let cfg = mp_cfg();
    let mesh = TetMesh::structured_box(0.8, 0.4, 0.4, 10, 10, 10);
    let mat = ThermalMaterial {
        conductivity_w_m_k: 45.0,
        density_kg_m3: 7850.0,
        specific_heat_j_kg_k: 460.0,
    };
    let n_tets = mesh.tets.len();
    let n_nodes = mesh.nodes.len();
    let mut prob = CoupledThermalProblem::new(ThermalGeometry::Tet(mesh.clone()), vec![mat], vec![0; n_tets]);
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            prob.fix_temperature(i, 300.0);
        }
    }
    let conv_faces = prob.boundary_faces_where(|c| (c.x - 0.8).abs() < 1e-9);
    for f in conv_faces {
        prob.add_convection(f, 150.0, 500.0);
    }
    let init = vec![300.0; n_nodes];

    let t0 = Instant::now();
    let states = prob.solve_transient(&cfg, &init, 5.0, 60).expect("transient solve");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let last = states.last().unwrap();
    let sum: f64 = last.temperatures_k.iter().sum();
    black_box(sum);
    (ms, sum)
}

fn run_thermo_elastic_transient() -> (f64, f64) {
    let mcfg = mp_cfg();
    let fcfg = fem_cfg();
    let mesh = TetMesh::structured_box(0.6, 0.2, 0.2, 8, 6, 6);
    let tmat = ThermalMaterial {
        conductivity_w_m_k: 50.0,
        density_kg_m3: 7850.0,
        specific_heat_j_kg_k: 460.0,
    };
    let emat = ElasticMaterial {
        youngs_pa: 200e9,
        poisson: 0.3,
        alpha_per_k: 12e-6,
    };
    let n_tets = mesh.tets.len();
    let n_nodes = mesh.nodes.len();
    let mut thermal = CoupledThermalProblem::new(ThermalGeometry::Tet(mesh.clone()), vec![tmat], vec![0; n_tets]);
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            thermal.fix_temperature(i, 300.0);
        }
    }
    for f in thermal.boundary_faces_where(|c| (c.x - 0.6).abs() < 1e-9) {
        thermal.add_convection(f, 200.0, 550.0);
    }
    let mut te = CoupledThermoElasticProblem::new(&thermal, vec![emat], 300.0).expect("te new");
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            te.clamp_node(i);
        }
    }
    for f in thermal.boundary_faces_where(|c| (c.x - 0.6).abs() < 1e-9) {
        if let multiphysics::BoundaryFace::Triangle(tri) = f {
            te.add_traction(tri, Vec3::new(0.0, -1.0e5, 0.0));
        }
    }
    let init = vec![300.0; n_nodes];

    let t0 = Instant::now();
    let hist = te
        .solve_transient(&thermal, &mcfg, &fcfg, &init, 5.0, 30)
        .expect("te transient");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = hist.peak_von_mises_pa + hist.peak_displacement_m * 1e9;
    black_box(check);
    (ms, check)
}

fn run_steady_radiation_3d() -> (f64, f64) {
    let cfg = mp_cfg();
    let mesh = TetMesh::structured_box(0.8, 0.4, 0.4, 14, 10, 10);
    let mat = ThermalMaterial::conductive(40.0);
    let n_tets = mesh.tets.len();
    let mut prob = CoupledThermalProblem::new(ThermalGeometry::Tet(mesh.clone()), vec![mat], vec![0; n_tets]);
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-12 {
            prob.fix_temperature(i, 320.0);
        }
    }
    for f in prob.boundary_faces_where(|c| (c.x - 0.8).abs() < 1e-9) {
        prob.add_radiation(f, 0.85, 900.0).expect("add rad");
    }

    let t0 = Instant::now();
    let sol = prob.solve_steady_nonlinear(&cfg).expect("steady nl");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let sum: f64 = sol.thermal.temperatures_k.iter().sum();
    black_box(sum);
    (ms, sum)
}

type CaseFn = fn() -> (f64, f64);

fn main() {
    let cases: [(&str, CaseFn); 4] = [
        ("mp_steady_3d_convection_11520tets", run_steady_3d_convection),
        ("mp_transient_3d_5000tets_60steps", run_transient_3d),
        ("mp_thermo_elastic_transient_1440tets_30steps", run_thermo_elastic_transient),
        ("mp_steady_radiation_3d_7000tets", run_steady_radiation_3d),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check:.9e})");
    }
}
