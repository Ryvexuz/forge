//! 3D multi-material thermo-elastic coupling on linear tet meshes: closed-form
//! free expansion and restrained thermal stress, a two-layer strip against
//! Timoshenko's bimetallic curvature, and an end-to-end fluid wall-flux ->
//! conduction -> thermal-stress chain with energy and force balance.

use fem::{ElasticMaterial, FemConfig, TetMesh, Vec3};
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem, MultiPhysicsConfig,
    MultiPhysicsError, ThermalGeometry, ThermalMaterial, ThermalSolution, ThermoElasticSolution,
    WallHeatFlux, timoshenko_bimetallic_tip_deflection,
};
use std::path::Path;

const T_REF: f64 = 293.15;

fn configs() -> (FemConfig, MultiPhysicsConfig) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    (
        FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap(),
        MultiPhysicsConfig::load_from_crate_dir(dir).unwrap(),
    )
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

fn nodes_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<usize> {
    (0..mesh.nodes.len())
        .filter(|&i| keep(mesh.nodes[i]))
        .collect()
}

fn node_at(mesh: &TetMesh, p: Vec3) -> usize {
    nodes_where(mesh, |q| (q - p).length() < 1e-12)[0]
}

fn centroid(mesh: &TetMesh, e: usize) -> Vec3 {
    mesh.tets[e]
        .iter()
        .fold(Vec3::ZERO, |a, &n| a + mesh.nodes[n])
        * 0.25
}

const STEEL: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};

/// Box problem with every node held at `temp_k`, solved steady.
fn uniform_temperature(mesh: TetMesh, temp_k: f64) -> (CoupledThermalProblem, ThermalSolution) {
    let n_nodes = mesh.nodes.len();
    let n_tets = mesh.tets.len();
    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![ThermalMaterial::conductive(50.0)],
        vec![0; n_tets],
    );
    for n in 0..n_nodes {
        thermal.fix_temperature(n, temp_k);
    }
    let sol = thermal.solve_steady(&configs().1).unwrap();
    assert!(sol.temperatures_k.iter().all(|&t| t == temp_k));
    (thermal, sol)
}

/// Statically determinate supports at the `x = 0` end of a box of width `ly`
/// and height `lz`: they stop the six rigid modes without resisting any
/// deformation that is zero along the root's `x` motion.
fn root_3_2_1(p: &mut CoupledThermoElasticProblem, ly: f64, lz: f64) {
    let mesh = p.mesh().clone();
    let o = node_at(&mesh, Vec3::ZERO);
    p.clamp_node(o);
    let a = node_at(&mesh, Vec3::new(0.0, ly, 0.0));
    p.fix_displacement(a, 0, 0.0).fix_displacement(a, 2, 0.0);
    let b = node_at(&mesh, Vec3::new(0.0, 0.0, lz));
    p.fix_displacement(b, 0, 0.0);
}

#[test]
fn free_expansion_is_alpha_l_dt_and_stress_free() {
    let (lx, ly, lz) = (0.3, 0.05, 0.04);
    let dt = 120.0;
    let (thermal, temps) =
        uniform_temperature(TetMesh::structured_box(lx, ly, lz, 6, 2, 2), T_REF + dt);
    let mut p = CoupledThermoElasticProblem::new(&thermal, vec![STEEL], T_REF).unwrap();
    root_3_2_1(&mut p, ly, lz);
    let sol = p.solve(&temps, &configs().0).unwrap();
    let eps = STEEL.alpha_per_k * dt;
    for n in nodes_where(p.mesh(), |q| (q.x - lx).abs() < 1e-12) {
        assert!(rel(sol.elastic.displacement(n).x, eps * lx) < 1e-10);
    }
    for (n, x) in p.mesh().nodes.iter().enumerate() {
        assert!((sol.elastic.displacement(n) - *x * eps).length() < 1e-10 * eps * lx);
    }
    let sig = STEEL.youngs_pa * eps;
    for s in &sol.elastic.element_stress_pa {
        assert!(s.iter().all(|c| c.abs() < 1e-10 * sig), "{s:?}");
    }
    assert!(
        sol.elastic
            .reactions
            .iter()
            .all(|r| r.abs() < 1e-10 * sig * ly * lz)
    );
}

#[test]
fn axially_restrained_bar_has_minus_e_alpha_dt_stress() {
    let (lx, ly, lz) = (0.2, 0.04, 0.03);
    let dt = 80.0;
    let (thermal, temps) =
        uniform_temperature(TetMesh::structured_box(lx, ly, lz, 5, 2, 2), T_REF + dt);
    let mut p = CoupledThermoElasticProblem::new(&thermal, vec![STEEL], T_REF).unwrap();
    let mesh = p.mesh().clone();
    let ends = nodes_where(&mesh, |q| q.x.abs() < 1e-12 || (q.x - lx).abs() < 1e-12);
    for &n in &ends {
        p.fix_displacement(n, 0, 0.0);
    }
    let o = node_at(&mesh, Vec3::ZERO);
    p.fix_displacement(o, 1, 0.0).fix_displacement(o, 2, 0.0);
    p.fix_displacement(node_at(&mesh, Vec3::new(0.0, ly, 0.0)), 2, 0.0);
    let sol = p.solve(&temps, &configs().0).unwrap();
    let expected = -STEEL.youngs_pa * STEEL.alpha_per_k * dt;
    for s in &sol.elastic.element_stress_pa {
        assert!(rel(s[0], expected) < 1e-10, "sigma_xx {}", s[0]);
        assert!(s[1..].iter().all(|c| c.abs() < 1e-10 * expected.abs()));
    }
    // The wall at x = L pushes back with sigma_xx * A.
    // Reactions follow support order, so the first `ends.len()` are the x supports.
    let far: f64 = ends
        .iter()
        .zip(&sol.elastic.reactions)
        .filter(|&(&n, _)| (mesh.nodes[n].x - lx).abs() < 1e-12)
        .map(|(_, &r)| r)
        .sum();
    assert!(rel(far, expected * ly * lz) < 1e-10, "{far}");
    assert!(sol.elastic.relative_force_residual < 1e-10);
    assert!(sol.elastic.relative_moment_residual < 1e-10);
}

#[test]
fn fully_restrained_block_has_hydrostatic_thermal_stress() {
    let dt = -40.0;
    let (thermal, temps) = uniform_temperature(
        TetMesh::structured_box(0.05, 0.05, 0.05, 2, 2, 2),
        T_REF + dt,
    );
    let mut p = CoupledThermoElasticProblem::new(&thermal, vec![STEEL], T_REF).unwrap();
    for n in 0..p.mesh().nodes.len() {
        p.clamp_node(n);
    }
    let sol = p.solve(&temps, &configs().0).unwrap();
    let expected = -STEEL.youngs_pa * STEEL.alpha_per_k * dt / (1.0 - 2.0 * STEEL.poisson);
    for s in &sol.elastic.element_stress_pa {
        assert!(s[..3].iter().all(|&c| rel(c, expected) < 1e-10), "{s:?}");
        assert!(s[3..].iter().all(|c| c.abs() < 1e-10 * expected.abs()));
    }
    assert!(sol.elastic.displacements.iter().all(|&u| u == 0.0));
}

/// Two-layer strip: layer 1 (top, `z > t2`) and layer 2 (bottom), uniform
/// `dt`, free with statically determinate root supports. `aspect` is
/// `(length / h, x elements per h per refine, y elements, z elements per
/// refine)`. Returns the curvature `d^2 u_z / dx^2` fitted over the middle
/// half of the strip.
fn bimetallic_curvature(
    refine: usize,
    aspect: (usize, usize, usize, usize),
    m1: ElasticMaterial,
    m2: ElasticMaterial,
    dt: f64,
) -> f64 {
    let (t1, t2) = (0.001, 0.001);
    let h = t1 + t2;
    let (lh, xph, ny, zph) = aspect;
    let (lx, ly) = (lh as f64 * h, h);
    let mesh = TetMesh::structured_box(lx, ly, h, lh * xph * refine, ny, zph * refine);
    let n_tets = mesh.tets.len();
    let layer: Vec<usize> = (0..n_tets)
        .map(|e| usize::from(centroid(&mesh, e).z < t2))
        .collect();
    let n_nodes = mesh.nodes.len();
    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![
            ThermalMaterial::conductive(50.0),
            ThermalMaterial::conductive(120.0),
        ],
        layer,
    );
    for n in 0..n_nodes {
        thermal.fix_temperature(n, T_REF + dt);
    }
    let temps = thermal.solve_steady(&configs().1).unwrap();
    let mut p = CoupledThermoElasticProblem::new(&thermal, vec![m1, m2], T_REF).unwrap();
    root_3_2_1(&mut p, ly, h);
    let sol = p.solve(&temps, &configs().0).unwrap();

    // Least-squares fit u_z = a + b x + c x^2 of every node with x in [L/4, 3L/4].
    let mut ata = [[0.0_f64; 3]; 3];
    let mut atb = [0.0_f64; 3];
    for (n, q) in p.mesh().nodes.iter().enumerate() {
        if q.x < 0.25 * lx - 1e-12 || q.x > 0.75 * lx + 1e-12 {
            continue;
        }
        let xs = (q.x - 0.5 * lx) / lx;
        let row = [1.0, xs, xs * xs];
        let w = sol.elastic.displacement(n).z;
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += row[i] * row[j];
            }
            atb[i] += row[i] * w;
        }
    }
    let c = fem::solve_dense(3, &ata.concat(), &atb).unwrap()[2];
    2.0 * c / (lx * lx)
}

#[test]
fn bimetallic_strip_matches_timoshenko_and_converges_monotonically() {
    // Beam theory (Timoshenko 1925) ignores lateral Poisson coupling, so the
    // 3D comparison uses nu = 0 in both layers.
    let m1 = ElasticMaterial {
        youngs_pa: 200e9,
        poisson: 0.0,
        alpha_per_k: 12e-6,
    };
    let m2 = ElasticMaterial {
        youngs_pa: 70e9,
        poisson: 0.0,
        alpha_per_k: 23e-6,
    };
    let dt = 100.0;
    let exact = 2.0
        * timoshenko_bimetallic_tip_deflection(
            1.0,
            0.001,
            0.001,
            m1.youngs_pa,
            m2.youngs_pa,
            m1.alpha_per_k,
            m2.alpha_per_k,
            dt,
        );
    assert!(
        exact > 0.0,
        "bottom layer expands more, so the strip curves upwards"
    );
    // Strip 6h long, one element across, 4 elements per thickness-length
    // along x; refinement multiplies x and z resolution. The middle-half fit
    // keeps Saint-Venant end effects out of the curvature.
    let mut errors = Vec::new();
    for refine in 1..=5 {
        let kappa = bimetallic_curvature(refine, (6, 4, 1, 2), m1, m2, dt);
        eprintln!(
            "refine {refine}: kappa {kappa:e} 1/m, Timoshenko {exact:e} 1/m, rel {:e}",
            rel(kappa, exact)
        );
        errors.push(rel(kappa, exact));
    }
    assert!(
        errors.windows(2).all(|w| w[1] < w[0]),
        "not monotone: {errors:?}"
    );
    assert!(errors[4] < 0.02, "refined error too large: {errors:?}");
    // Linear tets converge at about second order in h for this smooth field.
    let order = (errors[3] / errors[4]).ln() / (5.0_f64 / 4.0).ln();
    assert!(order > 1.5, "observed order {order}: {errors:?}");
}

struct WallCase {
    thermal: CoupledThermalProblem,
    temps: ThermalSolution,
    lx: f64,
    ly: f64,
    lz: f64,
}

const SPLIT: f64 = 0.06;
const Q_WALL: f64 = 4.0e4;
const H_CONV: f64 = 800.0;
const T_INF: f64 = 300.0;

/// Copper (x < SPLIT) and steel block. A fluid solver hands a non-uniform
/// wall heat flux to the x = 0 face; the x = L face convects to T_INF; the
/// rest is insulated.
fn wall_case() -> WallCase {
    let (lx, ly, lz) = (0.15, 0.03, 0.02);
    let mesh = TetMesh::structured_box(lx, ly, lz, 15, 3, 2);
    let n_tets = mesh.tets.len();
    let mat: Vec<usize> = (0..n_tets)
        .map(|e| usize::from(centroid(&mesh, e).x > SPLIT))
        .collect();
    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![
            ThermalMaterial::conductive(390.0),
            ThermalMaterial::conductive(45.0),
        ],
        mat,
    );
    let inlet = thermal.boundary_faces_where(|p| p.x.abs() < 1e-12);
    let q: Vec<f64> = inlet
        .iter()
        .map(|&f| {
            let BoundaryFace::Triangle(n) = f else {
                unreachable!()
            };
            let y = n
                .iter()
                .map(|&i| thermal.node_position(i).unwrap().y)
                .sum::<f64>()
                / 3.0;
            Q_WALL * (0.5 + y / ly)
        })
        .collect();
    thermal.add_wall_heat_flux(WallHeatFlux {
        faces: inlet,
        q_into_solid_w_m2: q,
    });
    for f in thermal.boundary_faces_where(|p| (p.x - lx).abs() < 1e-12) {
        thermal.add_convection(f, H_CONV, T_INF);
    }
    let temps = thermal.solve_steady(&configs().1).unwrap();
    WallCase {
        thermal,
        temps,
        lx,
        ly,
        lz,
    }
}

const COPPER: ElasticMaterial = ElasticMaterial {
    youngs_pa: 117e9,
    poisson: 0.34,
    alpha_per_k: 16.5e-6,
};

fn solve_wall(
    case: &WallCase,
    materials: Vec<ElasticMaterial>,
    clamp_root: bool,
) -> (CoupledThermoElasticProblem, ThermoElasticSolution) {
    let mut p = CoupledThermoElasticProblem::new(&case.thermal, materials, T_REF).unwrap();
    if clamp_root {
        for n in nodes_where(p.mesh(), |q| q.x.abs() < 1e-12) {
            p.clamp_node(n);
        }
    } else {
        root_3_2_1(&mut p, case.ly, case.lz);
    }
    let sol = p.solve(&case.temps, &configs().0).unwrap();
    (p, sol)
}

#[test]
fn cfd_wall_flux_drives_thermal_stress_with_closed_energy_and_force_balance() {
    let case = wall_case();
    let t = &case.temps;
    // Energy: the wall flux in equals convection out, to round-off.
    assert!(t.energy.relative_residual < 1e-10, "{:?}", t.energy);
    let wall_in: f64 = t.walls[0].heat_in_w.iter().sum();
    let wall_area: f64 = t.walls[0].area_m2.iter().sum();
    assert!(rel(wall_area, case.ly * case.lz) < 1e-12);
    assert!(rel(wall_in, Q_WALL * case.ly * case.lz) < 1e-12);
    let conv: f64 = t.convection_heat_in_w.iter().sum();
    assert!(rel(-conv, wall_in) < 1e-10);
    let t_max = t.temperatures_k.iter().fold(0.0_f64, |m, &x| m.max(x));
    let t_min = t.temperatures_k.iter().fold(f64::MAX, |m, &x| m.min(x));
    assert!(t_min > T_INF && t_max > t_min + 5.0, "{t_min}..{t_max}");

    // Free body (statically determinate supports): thermal loads are
    // self-equilibrated, so the supports carry no force.
    let (p, free) = solve_wall(&case, vec![COPPER, STEEL], false);
    assert_eq!(free.temperatures_k, t.temperatures_k);
    assert_eq!(free.thermal_energy, t.energy);
    let sig_scale = STEEL.youngs_pa * STEEL.alpha_per_k * (t_max - T_REF);
    let f_scale = sig_scale * case.ly * case.lz;
    for &r in &free.elastic.reactions {
        assert!(r.abs() < 1e-9 * f_scale, "reaction {r} on a free body");
    }
    // The hot block grows: the far end moves by about integral(alpha dT dx).
    let far = nodes_where(p.mesh(), |q| (q.x - case.lx).abs() < 1e-12);
    let mean_ux = far
        .iter()
        .map(|&n| free.elastic.displacement(n).x)
        .sum::<f64>()
        / far.len() as f64;
    assert!(mean_ux > 0.0);
    // Non-uniform temperature in two materials causes real stress.
    let vm_max = free
        .elastic
        .element_von_mises_pa
        .iter()
        .fold(0.0_f64, |m, &s| m.max(s));
    assert!(vm_max > 1e-3 * sig_scale, "von Mises {vm_max}");

    // Clamped root: reactions resist the expansion and balance globally.
    let (_, clamped) = solve_wall(&case, vec![COPPER, STEEL], true);
    let reaction_sum: f64 = clamped.elastic.reactions.iter().map(|r| r.abs()).sum();
    assert!(
        reaction_sum > 1e-3 * f_scale,
        "clamp carries load: {reaction_sum}"
    );
    assert!(
        clamped.elastic.relative_force_residual < 1e-9,
        "{:?}",
        clamped.elastic.force_residual
    );
    assert!(
        clamped.elastic.relative_moment_residual < 1e-9,
        "{:?}",
        clamped.elastic.moment_residual
    );
    assert!(clamped.elastic.applied_force.length() == 0.0);
}

#[test]
fn thermal_response_is_proportional_to_alpha() {
    let case = wall_case();
    let (_, base) = solve_wall(&case, vec![COPPER, STEEL], true);
    // Doubling every alpha doubles every displacement and stress.
    let twice = |m: ElasticMaterial| ElasticMaterial {
        alpha_per_k: 2.0 * m.alpha_per_k,
        ..m
    };
    let (_, doubled) = solve_wall(&case, vec![twice(COPPER), twice(STEEL)], true);
    let umax = base
        .elastic
        .displacements
        .iter()
        .fold(0.0_f64, |m, u| m.max(u.abs()));
    assert!(umax > 0.0);
    for (a, b) in base
        .elastic
        .displacements
        .iter()
        .zip(&doubled.elastic.displacements)
    {
        assert!((2.0 * a - b).abs() < 1e-10 * umax);
    }
    let smax = base
        .elastic
        .element_von_mises_pa
        .iter()
        .fold(0.0_f64, |m, &s| m.max(s));
    for (a, b) in base
        .elastic
        .element_stress_pa
        .iter()
        .zip(&doubled.elastic.element_stress_pa)
    {
        for k in 0..6 {
            assert!((2.0 * a[k] - b[k]).abs() < 1e-10 * smax);
        }
    }
    // Raising only steel's alpha by 40% shifts the response by exactly 0.4 x
    // the steel-only response (superposition), a measurable change.
    let no_alpha = |m: ElasticMaterial| ElasticMaterial {
        alpha_per_k: 0.0,
        ..m
    };
    let steel_hot = ElasticMaterial {
        alpha_per_k: 1.4 * STEEL.alpha_per_k,
        ..STEEL
    };
    let (_, shifted) = solve_wall(&case, vec![COPPER, steel_hot], true);
    let (_, steel_only) = solve_wall(&case, vec![no_alpha(COPPER), STEEL], true);
    let mut shift_norm = 0.0_f64;
    for ((s, b), o) in shifted
        .elastic
        .displacements
        .iter()
        .zip(&base.elastic.displacements)
        .zip(&steel_only.elastic.displacements)
    {
        assert!((s - b - 0.4 * o).abs() < 1e-10 * umax);
        shift_norm = shift_norm.max((s - b).abs());
    }
    assert!(
        shift_norm > 0.05 * umax,
        "alpha change must be measurable: {shift_norm} vs {umax}"
    );
}

#[test]
fn coupling_fails_closed_on_bad_inputs() {
    let case = wall_case();
    let fem_cfg = configs().0;

    let bar = CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: vec![0.0, 0.5, 1.0],
            area_m2: 1e-4,
        },
        vec![ThermalMaterial::conductive(10.0)],
        vec![0, 0],
    );
    assert!(matches!(
        CoupledThermoElasticProblem::new(&bar, vec![STEEL], T_REF),
        Err(MultiPhysicsError::InvalidParams(_))
    ));
    // One elastic material per thermal material.
    assert!(CoupledThermoElasticProblem::new(&case.thermal, vec![STEEL], T_REF).is_err());
    for bad in [
        ElasticMaterial {
            youngs_pa: 0.0,
            ..STEEL
        },
        ElasticMaterial {
            poisson: 0.5,
            ..STEEL
        },
        ElasticMaterial {
            alpha_per_k: f64::INFINITY,
            ..STEEL
        },
    ] {
        assert!(CoupledThermoElasticProblem::new(&case.thermal, vec![COPPER, bad], T_REF).is_err());
    }
    for reference in [0.0, -10.0, f64::NAN] {
        assert!(
            CoupledThermoElasticProblem::new(&case.thermal, vec![COPPER, STEEL], reference)
                .is_err()
        );
    }

    let mut p =
        CoupledThermoElasticProblem::new(&case.thermal, vec![COPPER, STEEL], T_REF).unwrap();
    // Unsupported: every rigid mode is free.
    assert_eq!(
        p.solve(&case.temps, &fem_cfg).unwrap_err(),
        MultiPhysicsError::SingularSystem
    );
    root_3_2_1(&mut p, case.ly, case.lz);
    assert!(p.solve(&case.temps, &fem_cfg).is_ok());

    let mut short = case.temps.clone();
    short.temperatures_k.pop();
    assert!(matches!(
        p.solve(&short, &fem_cfg),
        Err(MultiPhysicsError::InvalidParams(_))
    ));
    for bad in [f64::NAN, 0.0, -3.0] {
        let mut t = case.temps.clone();
        t.temperatures_k[7] = bad;
        assert!(matches!(
            p.solve(&t, &fem_cfg),
            Err(MultiPhysicsError::InvalidParams(_))
        ));
    }
    let mut bad_axis = p.clone();
    bad_axis.fix_displacement(0, 3, 0.0);
    assert!(matches!(
        bad_axis.solve(&case.temps, &fem_cfg),
        Err(MultiPhysicsError::InvalidParams(_))
    ));
    let mut bad_node = p.clone();
    bad_node.fix_displacement(usize::MAX, 0, 0.0);
    assert!(matches!(
        bad_node.solve(&case.temps, &fem_cfg),
        Err(MultiPhysicsError::InvalidParams(_))
    ));
    let mut hinge =
        CoupledThermoElasticProblem::new(&case.thermal, vec![COPPER, STEEL], T_REF).unwrap();
    hinge.clamp_node(0);
    assert_eq!(
        hinge.solve(&case.temps, &fem_cfg).unwrap_err(),
        MultiPhysicsError::SingularSystem
    );
}
