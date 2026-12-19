//! 3-way coupled electric-thermal-mechanical Joule heating verification suite.
//!
//! Benchmarks:
//! 1. 3D resistive copper busbar against closed-form potential, resistance,
//!    current, E-field, current density, Joule power, Kirchhoff and Poynting
//!    conservation (< 1e-12 relative error).
//! 2. 1D parabolic temperature profile under uniform Joule heating with fixed
//!    end temperatures and mesh-refinement convergence.
//! 3. Convectively cooled busbar analytic steady temperature and exact global
//!    energy balance.
//! 4. 3-way Electric -> Thermal -> Mechanical free axial expansion and axially
//!    restrained thermal stress.
//! 5. Two-material series conductor voltage divider with interface potential,
//!    current continuity, per-segment power, and Kirchhoff/Poynting balance.
//! 6. Two-way temperature-dependent conductivity `sigma(T)` Picard convergence
//!    against closed-form quadratic (constant-voltage) and rational
//!    (constant-current Neumann) analytical equilibria.
//! 7. Neumann inward current-flux boundary condition with grounded end.
//! 8. Radiative cooling coupling path via `solve_steady_nonlinear`.
//! 9. Fail-closed negative controls (ungrounded potential, disconnected mesh,
//!    non-positive conductivity, NaN/Inf inputs, resistivity denominator <= 0,
//!    invalid coupling options, mesh mismatches, out-of-bounds indices, and
//!    Picard non-convergence).

use fem::{ElasticMaterial, FemConfig, SolverError, TetMesh, Vec3};
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem, ElectricalMaterial,
    JouleCouplingOptions, JouleHeatingProblem, MultiPhysicsConfig, STEFAN_BOLTZMANN_W_M2_K4,
    ThermalGeometry, ThermalMaterial,
};
use std::path::Path;

const T_REF: f64 = 293.15;
const CU_SIGMA_0: f64 = 5.96e7;
const CU_ALPHA_R: f64 = 0.0039;
const CU_K: f64 = 400.0;

const COPPER_ELASTIC: ElasticMaterial = ElasticMaterial {
    youngs_pa: 117e9,
    poisson: 0.34,
    alpha_per_k: 16.5e-6,
};

fn configs() -> (FemConfig, MultiPhysicsConfig) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    (
        FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap(),
        MultiPhysicsConfig::load_from_crate_dir(dir).unwrap(),
    )
}

fn limits() -> MultiPhysicsConfig {
    configs().1
}

fn rel_err(actual: f64, expected: f64) -> f64 {
    (actual - expected).abs() / expected.abs()
}

fn nodes_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<usize> {
    (0..mesh.nodes.len())
        .filter(|&i| keep(mesh.nodes[i]))
        .collect()
}

fn node_at(mesh: &TetMesh, p: Vec3) -> usize {
    nodes_where(mesh, |q| (q - p).length() < 1e-12)[0]
}

fn tet_centroid(mesh: &TetMesh, e: usize) -> Vec3 {
    mesh.tets[e]
        .iter()
        .fold(Vec3::ZERO, |acc, &n| acc + mesh.nodes[n])
        * 0.25
}

fn tet_volume(mesh: &TetMesh, e: usize) -> f64 {
    fem::tet_det6(&mesh.nodes, mesh.tets[e]) / 6.0
}

/// Statically determinate 3-2-1 supports on the `x = 0` plane of a box
/// `[0, lx] x [0, ly] x [0, lz]`.
fn root_3_2_1(p: &mut CoupledThermoElasticProblem, ly: f64, lz: f64) {
    let mesh = p.mesh().clone();
    let o = node_at(&mesh, Vec3::ZERO);
    p.clamp_node(o);
    let a = node_at(&mesh, Vec3::new(0.0, ly, 0.0));
    p.fix_displacement(a, 0, 0.0).fix_displacement(a, 2, 0.0);
    let b = node_at(&mesh, Vec3::new(0.0, 0.0, lz));
    p.fix_displacement(b, 0, 0.0);
}

/// Fixes potential `v_left` on `x = 0` and `v_right` on `x = lx`.
fn fix_end_voltages(p: &mut JouleHeatingProblem, lx: f64, v_left: f64, v_right: f64) {
    let mesh = p.mesh().clone();
    for n in nodes_where(&mesh, |q| q.x.abs() < 1e-12) {
        p.fix_voltage(n, v_left);
    }
    for n in nodes_where(&mesh, |q| (q.x - lx).abs() < 1e-12) {
        p.fix_voltage(n, v_right);
    }
}

/// Adds lateral convection (`y = 0, ly` and `z = 0, lz`) to a box thermal problem.
fn add_lateral_convection(
    thermal: &mut CoupledThermalProblem,
    lx: f64,
    h_w_m2_k: f64,
    ambient_k: f64,
) -> Vec<BoundaryFace> {
    let lateral = thermal.boundary_faces_where(|c| c.x > 1e-12 && c.x < lx - 1e-12);
    assert!(!lateral.is_empty());
    for &face in &lateral {
        thermal.add_convection(face, h_w_m2_k, ambient_k);
    }
    lateral
}

#[test]
fn copper_busbar_3d_matches_analytic_electrical_solution_to_machine_precision() {
    let (lx, ly, lz) = (0.20, 0.02, 0.01);
    let area = ly * lz;
    let vol = lx * area;
    let v0 = 0.05;

    let mesh = TetMesh::structured_box(lx, ly, lz, 10, 2, 2);
    let mut problem =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    fix_end_voltages(&mut problem, lx, v0, 0.0);

    let sol = problem.solve_electrical(None, &limits()).unwrap();

    let r_exact = lx / (CU_SIGMA_0 * area);
    let i_exact = v0 / r_exact;
    let e_exact = v0 / lx;
    let j_exact = CU_SIGMA_0 * e_exact;
    let q_exact = CU_SIGMA_0 * e_exact * e_exact;
    let p_exact = v0 * v0 / r_exact;
    assert!(rel_err(q_exact * vol, p_exact) < 1e-15);

    // Nodal potential V(x) = V0 * (1 - x / L) is linear -> exact on Tet4.
    for (n, pos) in mesh.nodes.iter().enumerate() {
        let v_exact = v0 * (1.0 - pos.x / lx);
        assert!(
            (sol.potentials_v[n] - v_exact).abs() < 1e-12 * v0,
            "node {n} at x={}: got {}, expected {v_exact}",
            pos.x,
            sol.potentials_v[n]
        );
    }

    // Total current entering x = 0 and leaving x = L.
    let i_in_left: f64 = sol
        .dirichlet_current_in_a
        .iter()
        .filter(|&&(n, _)| mesh.nodes[n].x.abs() < 1e-12)
        .map(|&(_, i)| i)
        .sum();
    let i_in_right: f64 = sol
        .dirichlet_current_in_a
        .iter()
        .filter(|&&(n, _)| (mesh.nodes[n].x - lx).abs() < 1e-12)
        .map(|&(_, i)| i)
        .sum();
    assert!(
        rel_err(i_in_left, i_exact) < 1e-12,
        "I_left={i_in_left}, exact={i_exact}"
    );
    assert!(
        rel_err(i_in_right, -i_exact) < 1e-12,
        "I_right={i_in_right}, exact={}",
        -i_exact
    );
    let r_computed = v0 / i_in_left;
    assert!(
        rel_err(r_computed, r_exact) < 1e-12,
        "R={r_computed}, exact={r_exact}"
    );

    // Per-element E-field, current density J, and volumetric Joule heat q.
    assert_eq!(sol.element_e_field_v_m.len(), mesh.tets.len());
    assert_eq!(sol.element_current_density_a_m2.len(), mesh.tets.len());
    assert_eq!(sol.element_joule_heat_w_m3.len(), mesh.tets.len());
    for e in 0..mesh.tets.len() {
        let ef = sol.element_e_field_v_m[e];
        assert!(rel_err(ef[0], e_exact) < 1e-12, "tet {e} E={ef:?}");
        assert!(
            ef[1].abs() < 1e-12 * e_exact && ef[2].abs() < 1e-12 * e_exact,
            "tet {e} transverse E={ef:?}"
        );

        let jf = sol.element_current_density_a_m2[e];
        assert!(rel_err(jf[0], j_exact) < 1e-12, "tet {e} J={jf:?}");
        assert!(
            jf[1].abs() < 1e-12 * j_exact && jf[2].abs() < 1e-12 * j_exact,
            "tet {e} transverse J={jf:?}"
        );

        let qe = sol.element_joule_heat_w_m3[e];
        assert!(
            rel_err(qe, q_exact) < 1e-12,
            "tet {e} q={qe}, exact={q_exact}"
        );
    }

    assert!(
        rel_err(sol.total_joule_power_w, p_exact) < 1e-12,
        "P={}, exact={p_exact}",
        sol.total_joule_power_w
    );

    // Discrete Kirchhoff current balance and Poynting power balance.
    assert!(
        sol.current_balance_residual_a.abs() < 1e-12 * i_exact,
        "Kirchhoff residual {} A vs I={i_exact} A",
        sol.current_balance_residual_a
    );
    assert!(
        sol.power_balance_residual_w.abs() < 1e-12 * p_exact,
        "Poynting residual {} W vs P={p_exact} W",
        sol.power_balance_residual_w
    );
}

#[test]
fn joule_heating_1d_parabolic_temperature_profile_matches_exact_and_converges() {
    let (lx, ly, lz) = (0.20_f64, 0.02_f64, 0.01_f64);
    let v0: f64 = 0.05;
    let t0 = 300.0;
    let q_exact = CU_SIGMA_0 * (v0 / lx).powi(2);
    let dt_peak_exact = q_exact * lx * lx / (8.0 * CU_K);
    let p_exact = q_exact * lx * ly * lz;
    let t_exact = |x: f64| t0 + q_exact / (2.0 * CU_K) * x * (lx - x);

    let run_mesh = |nx: usize, ny: usize, nz: usize| {
        let mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
        let n_tets = mesh.tets.len();
        let mut elec =
            JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
        fix_end_voltages(&mut elec, lx, v0, 0.0);

        let mut thermal = CoupledThermalProblem::new(
            ThermalGeometry::Tet(mesh.clone()),
            vec![ThermalMaterial::conductive(CU_K)],
            vec![0; n_tets],
        );
        for n in nodes_where(&mesh, |q| q.x.abs() < 1e-12 || (q.x - lx).abs() < 1e-12) {
            thermal.fix_temperature(n, t0);
        }

        let sol = elec
            .solve_coupled_thermal(&thermal, &limits(), &JouleCouplingOptions::default())
            .unwrap();
        assert_eq!(sol.picard_iterations, 1);
        assert_eq!(sol.max_temp_delta_k, 0.0);

        let max_rel_err = mesh
            .nodes
            .iter()
            .enumerate()
            .map(|(n, p)| (sol.thermal.temperatures_k[n] - t_exact(p.x)).abs() / dt_peak_exact)
            .fold(0.0_f64, f64::max);

        // Exact global energy balance regardless of mesh resolution.
        assert!(rel_err(sol.electrical.total_joule_power_w, p_exact) < 1e-12);
        assert!(rel_err(sol.thermal.energy.source_w, p_exact) < 1e-12);
        assert!(rel_err(sol.thermal.energy.dirichlet_w, -p_exact) < 1e-11);
        assert!(
            sol.thermal.energy.relative_residual < 1e-11,
            "{:?}",
            sol.thermal.energy
        );
        max_rel_err
    };

    let err_coarse = run_mesh(8, 2, 2);
    let err_fine = run_mesh(24, 2, 2);
    assert!(
        err_fine < err_coarse,
        "expected refinement to reduce error: coarse={err_coarse:e}, fine={err_fine:e}"
    );
    assert!(
        err_fine < 1e-3,
        "parabolic temperature error too large on nx=24 mesh: {err_fine:e}"
    );
}

#[test]
fn convectively_cooled_busbar_matches_analytic_steady_temperature() {
    let (lx, ly, lz) = (0.10, 0.002, 0.002);
    let vol = lx * ly * lz;
    let a_conv = 2.0 * (ly + lz) * lx;
    let h_conv = 2.0;
    let t_inf = T_REF;
    // Target 50 K steady rise in the low-Biot regime (Bi = h*(ly/2)/k = 5e-6).
    let dt_target = 50.0;
    let q_target = h_conv * a_conv * dt_target / vol;
    let v0 = lx * (q_target / CU_SIGMA_0).sqrt();

    let mesh = TetMesh::structured_box(lx, ly, lz, 8, 2, 2);
    let n_tets = mesh.tets.len();
    let mut elec =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    fix_end_voltages(&mut elec, lx, v0, 0.0);

    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    let lateral_faces = add_lateral_convection(&mut thermal, lx, h_conv, t_inf);

    let sol = elec
        .solve_coupled_thermal(&thermal, &limits(), &JouleCouplingOptions::default())
        .unwrap();
    assert_eq!(sol.picard_iterations, 1);
    assert_eq!(sol.max_temp_delta_k, 0.0);

    let t_ss_exact = t_inf + q_target * vol / (h_conv * a_conv);
    let p_exact = q_target * vol;

    // Area-weighted surface mean temperature equals T_ss_exact to machine precision.
    let mut total_area = 0.0;
    let mut weighted_t_surf = 0.0;
    for &face in &lateral_faces {
        let area = thermal.face_area(face).unwrap();
        let BoundaryFace::Triangle(tri) = face else {
            unreachable!()
        };
        let t_face = (sol.thermal.temperatures_k[tri[0]]
            + sol.thermal.temperatures_k[tri[1]]
            + sol.thermal.temperatures_k[tri[2]])
            / 3.0;
        total_area += area;
        weighted_t_surf += area * t_face;
    }
    let t_surf_mean = weighted_t_surf / total_area;
    assert!(rel_err(total_area, a_conv) < 1e-12);
    assert!(
        rel_err(t_surf_mean, t_ss_exact) < 1e-9,
        "surface mean {t_surf_mean} vs exact {t_ss_exact} (rel={:e})",
        rel_err(t_surf_mean, t_ss_exact)
    );

    // Every nodal temperature matches T_ss_exact within the tiny Biot bound.
    for (n, &t) in sol.thermal.temperatures_k.iter().enumerate() {
        assert!(
            (t - t_ss_exact).abs() < 1e-5 * dt_target,
            "node {n}: T={t} vs T_ss={t_ss_exact}"
        );
    }

    assert!(rel_err(sol.electrical.total_joule_power_w, p_exact) < 1e-12);
    assert!(rel_err(-sol.thermal.energy.convection_w, p_exact) < 1e-9);
    assert!(sol.thermal.energy.relative_residual < 1e-9);
}

#[test]
fn three_way_joule_thermal_mechanical_free_expansion_and_restrained_stress() {
    let (lx, ly, lz) = (0.10, 0.002, 0.002);
    let vol = lx * ly * lz;
    let a_conv = 2.0 * (ly + lz) * lx;
    let h_conv = 2.0;
    let dt_target = 60.0;
    let q_target = h_conv * a_conv * dt_target / vol;
    let v0 = lx * (q_target / CU_SIGMA_0).sqrt();

    let mesh = TetMesh::structured_box(lx, ly, lz, 8, 2, 2);
    let n_tets = mesh.tets.len();
    let mut elec =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    fix_end_voltages(&mut elec, lx, v0, 0.0);

    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    add_lateral_convection(&mut thermal, lx, h_conv, T_REF);

    let (fem_cfg, mp_cfg) = configs();
    let opts = JouleCouplingOptions::default();

    // Case 1: Free thermal expansion with statically determinate 3-2-1 supports.
    let mut free_elastic =
        CoupledThermoElasticProblem::new(&thermal, vec![COPPER_ELASTIC], T_REF).unwrap();
    root_3_2_1(&mut free_elastic, ly, lz);

    let free_sol = elec
        .solve_coupled_thermo_elastic(&thermal, &free_elastic, &mp_cfg, &fem_cfg, &opts)
        .unwrap();

    let t_ss = T_REF + dt_target;
    let eps_th = COPPER_ELASTIC.alpha_per_k * (t_ss - T_REF);
    let ux_expected = eps_th * lx;
    let sig_scale = COPPER_ELASTIC.youngs_pa * eps_th;

    for n in nodes_where(&mesh, |q| (q.x - lx).abs() < 1e-12) {
        let ux = free_sol.elastic.elastic.displacement(n).x;
        assert!(
            rel_err(ux, ux_expected) < 1e-5,
            "free end node {n}: u_x={ux} vs exact {ux_expected}"
        );
    }
    for (n, pos) in mesh.nodes.iter().enumerate() {
        let u = free_sol.elastic.elastic.displacement(n);
        assert!(
            (u - *pos * eps_th).length() < 1e-5 * ux_expected,
            "node {n}: u={u:?}, expected {:?}",
            *pos * eps_th
        );
    }
    // Unconstrained thermal expansion is stress-free (bounded only by O(Bi) gradient)
    // and reactions vanish to machine precision.
    for (e, s) in free_sol
        .elastic
        .elastic
        .element_stress_pa
        .iter()
        .enumerate()
    {
        assert!(
            s.iter().all(|c| c.abs() < 1e-5 * sig_scale),
            "tet {e} non-zero free thermal stress: {s:?}"
        );
    }
    for &r in &free_sol.elastic.elastic.reactions {
        assert!(
            r.abs() < 1e-9 * sig_scale * ly * lz,
            "non-zero support reaction on free bar: {r}"
        );
    }

    // Case 2: Axially restrained bar (`u_x = 0` on both ends) -> sigma_xx = -E * alpha * dT.
    let mut clamped_elastic =
        CoupledThermoElasticProblem::new(&thermal, vec![COPPER_ELASTIC], T_REF).unwrap();
    let end_nodes = nodes_where(&mesh, |q| q.x.abs() < 1e-12 || (q.x - lx).abs() < 1e-12);
    for &n in &end_nodes {
        clamped_elastic.fix_displacement(n, 0, 0.0);
    }
    let o = node_at(&mesh, Vec3::ZERO);
    clamped_elastic
        .fix_displacement(o, 1, 0.0)
        .fix_displacement(o, 2, 0.0);
    clamped_elastic.fix_displacement(node_at(&mesh, Vec3::new(0.0, ly, 0.0)), 2, 0.0);

    let clamped_sol = elec
        .solve_coupled_thermo_elastic(&thermal, &clamped_elastic, &mp_cfg, &fem_cfg, &opts)
        .unwrap();

    let sigma_xx_expected = -COPPER_ELASTIC.youngs_pa * COPPER_ELASTIC.alpha_per_k * dt_target;
    for (e, s) in clamped_sol
        .elastic
        .elastic
        .element_stress_pa
        .iter()
        .enumerate()
    {
        assert!(
            rel_err(s[0], sigma_xx_expected) < 1e-5,
            "tet {e}: sigma_xx={} vs expected {sigma_xx_expected}",
            s[0]
        );
        assert!(
            s[1..].iter().all(|c| c.abs() < 1e-5 * sigma_xx_expected.abs()),
            "tet {e}: off-axial stress {s:?}"
        );
    }
    let far_reaction: f64 = end_nodes
        .iter()
        .zip(&clamped_sol.elastic.elastic.reactions)
        .filter(|&(&n, _)| (mesh.nodes[n].x - lx).abs() < 1e-12)
        .map(|(_, &r)| r)
        .sum();
    assert!(
        rel_err(far_reaction, sigma_xx_expected * ly * lz) < 1e-5,
        "far reaction {far_reaction} vs {}",
        sigma_xx_expected * ly * lz
    );
    assert!(clamped_sol.elastic.elastic.relative_force_residual < 1e-10);
    assert!(clamped_sol.elastic.elastic.relative_moment_residual < 1e-10);
}

#[test]
fn two_material_series_conductor_voltage_divider() {
    let (l1, l2) = (0.08, 0.12);
    let lx = l1 + l2;
    let (ly, lz) = (0.02, 0.01);
    let area = ly * lz;
    let sigma1 = 5.96e7; // copper
    let sigma2 = 1.45e6; // stainless steel
    let v0 = 1.0;

    // nx = 10 -> dx = 0.02 m, so x = l1 = 0.08 m is an exact mesh plane (i = 4).
    let mesh = TetMesh::structured_box(lx, ly, lz, 10, 2, 2);
    let elem_mats: Vec<usize> = (0..mesh.tets.len())
        .map(|e| usize::from(tet_centroid(&mesh, e).x > l1))
        .collect();

    let mut problem = JouleHeatingProblem::new(
        mesh.clone(),
        vec![
            ElectricalMaterial::constant(sigma1),
            ElectricalMaterial::constant(sigma2),
        ],
        elem_mats.clone(),
    );
    fix_end_voltages(&mut problem, lx, v0, 0.0);

    let sol = problem.solve_electrical(None, &limits()).unwrap();

    let r1 = l1 / (sigma1 * area);
    let r2 = l2 / (sigma2 * area);
    let r_tot = r1 + r2;
    let i_exact = v0 / r_tot;
    let j_exact = i_exact / area;
    let v_mid = v0 * r2 / r_tot;
    let p1_exact = i_exact * i_exact * r1;
    let p2_exact = i_exact * i_exact * r2;
    let p_tot_exact = p1_exact + p2_exact;

    // Exact interface voltage V_mid at x = l1.
    let mid_nodes = nodes_where(&mesh, |q| (q.x - l1).abs() < 1e-12);
    assert!(!mid_nodes.is_empty());
    for n in mid_nodes {
        assert!(
            rel_err(sol.potentials_v[n], v_mid) < 1e-12,
            "interface node {n}: V={} vs V_mid={v_mid}",
            sol.potentials_v[n]
        );
    }

    // Piecewise-linear nodal potential everywhere.
    for (n, pos) in mesh.nodes.iter().enumerate() {
        let v_exact = if pos.x <= l1 {
            v0 - (v0 - v_mid) * (pos.x / l1)
        } else {
            v_mid * (lx - pos.x) / l2
        };
        assert!(
            (sol.potentials_v[n] - v_exact).abs() < 1e-12 * v0,
            "node {n} at x={}: V={} vs {v_exact}",
            pos.x,
            sol.potentials_v[n]
        );
    }

    // Continuity of current density across both segments and exact per-segment power.
    // Note: segment 1 has 41x higher conductivity than segment 2, so its element-wise
    // voltage drop is ~0.4% of V0 (giving ~1e-12 IEEE-754 cancellation in grad V).
    let mut p1_sum = 0.0;
    let mut p2_sum = 0.0;
    for (e, &mat_idx) in elem_mats.iter().enumerate() {
        let jf = sol.element_current_density_a_m2[e];
        assert!(
            rel_err(jf[0], j_exact) < 1e-11,
            "tet {e} (mat {mat_idx}) J_x={} vs {j_exact}",
            jf[0]
        );
        assert!(
            jf[1].abs() < 1e-11 * j_exact && jf[2].abs() < 1e-11 * j_exact,
            "tet {e} transverse J={jf:?}"
        );

        let pe = tet_volume(&mesh, e) * sol.element_joule_heat_w_m3[e];
        if mat_idx == 0 {
            p1_sum += pe;
        } else {
            p2_sum += pe;
        }
    }

    assert!(rel_err(p1_sum, p1_exact) < 1e-11, "P1={p1_sum} vs {p1_exact}");
    assert!(rel_err(p2_sum, p2_exact) < 1e-12, "P2={p2_sum} vs {p2_exact}");
    assert!(rel_err(sol.total_joule_power_w, p_tot_exact) < 1e-12);
    assert!(
        sol.current_balance_residual_a.abs() < 1e-11 * i_exact,
        "Kirchhoff residual {} A vs I={i_exact} A (rel={:e})",
        sol.current_balance_residual_a,
        sol.current_balance_residual_a.abs() / i_exact
    );
    assert!(
        sol.power_balance_residual_w.abs() < 1e-11 * p_tot_exact,
        "Poynting residual {} W vs P={p_tot_exact} W (rel={:e})",
        sol.power_balance_residual_w,
        sol.power_balance_residual_w.abs() / p_tot_exact
    );
}

#[test]
fn two_way_sigma_t_picard_converges_to_exact_quadratic_solution() {
    let (lx, ly, lz) = (0.10, 0.002, 0.002);
    let vol = lx * ly * lz;
    let a_conv = 2.0 * (ly + lz) * lx;
    let h_conv = 2.0;

    // Choose V0 so that 1-way temperature rise is dT_0 = 100 K.
    // With alpha_R = 0.0039 / K:
    //   dT = dT_0 / (1 + alpha_R * dT)
    //   alpha_R * dT^2 + dT - dT_0 = 0
    //   1 + 4 * alpha_R * dT_0 = 2.56 -> sqrt = 1.6 -> dT_exact = 0.6 / 0.0078 K.
    let dt_1way = 100.0;
    let q_0 = h_conv * a_conv * dt_1way / vol;
    let v0 = lx * (q_0 / CU_SIGMA_0).sqrt();

    let dt_exact = (-1.0 + (1.0 + 4.0 * CU_ALPHA_R * dt_1way).sqrt()) / (2.0 * CU_ALPHA_R);
    let t_exact = T_REF + dt_exact;
    let sigma_exact = CU_SIGMA_0 / (1.0 + CU_ALPHA_R * dt_exact);
    let i_exact = sigma_exact * (ly * lz) * v0 / lx;
    let p_exact = sigma_exact * (v0 / lx).powi(2) * vol;

    let mesh = TetMesh::structured_box(lx, ly, lz, 6, 2, 2);
    let n_tets = mesh.tets.len();
    let cu_temp_dep = ElectricalMaterial {
        conductivity_s_m: CU_SIGMA_0,
        temp_coeff_per_k: CU_ALPHA_R,
        ref_temp_k: T_REF,
    };
    let mut elec = JouleHeatingProblem::uniform(mesh.clone(), cu_temp_dep);
    fix_end_voltages(&mut elec, lx, v0, 0.0);

    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    add_lateral_convection(&mut thermal, lx, h_conv, T_REF);

    let opts = JouleCouplingOptions {
        max_picard_iters: 50,
        temp_tol_k: 1e-10,
        relaxation: 1.0,
    };
    let sol = elec
        .solve_coupled_thermal(&thermal, &limits(), &opts)
        .unwrap();

    assert!(
        sol.picard_iterations > 1,
        "expected multi-iteration Picard solve, got {}",
        sol.picard_iterations
    );
    assert!(
        sol.max_temp_delta_k <= opts.temp_tol_k,
        "max_temp_delta_k={} > tol={}",
        sol.max_temp_delta_k,
        opts.temp_tol_k
    );

    // Every node matches the closed-form 2-way quadratic equilibrium (within tiny Biot bound).
    for (n, &t) in sol.thermal.temperatures_k.iter().enumerate() {
        assert!(
            (t - t_exact).abs() < 1e-4 * dt_exact,
            "node {n}: T={t} vs exact coupled T={t_exact} (1-way would be {})",
            T_REF + dt_1way
        );
    }

    assert!(rel_err(sol.electrical.total_joule_power_w, p_exact) < 1e-4);
    assert!(rel_err(-sol.thermal.energy.convection_w, sol.electrical.total_joule_power_w) < 1e-10);
    assert!(sol.thermal.energy.relative_residual < 1e-10);
    assert!(sol.electrical.current_balance_residual_a.abs() < 1e-11 * i_exact);
    assert!(sol.electrical.power_balance_residual_w.abs() < 1e-11 * p_exact);

    // Under-relaxed Picard (omega = 0.7) converges to the exact same solution.
    let relaxed_opts = JouleCouplingOptions {
        max_picard_iters: 100,
        temp_tol_k: 1e-10,
        relaxation: 0.7,
    };
    let relaxed = elec
        .solve_coupled_thermal(&thermal, &limits(), &relaxed_opts)
        .unwrap();
    assert!(relaxed.picard_iterations > 1);
    assert!(relaxed.max_temp_delta_k <= relaxed_opts.temp_tol_k);
    for (a, b) in sol
        .thermal
        .temperatures_k
        .iter()
        .zip(&relaxed.thermal.temperatures_k)
    {
        assert!((a - b).abs() < 1e-8, "undamped {a} vs relaxed {b}");
    }

    // Too few iterations fails closed with SolverError::DidNotConverge.
    let too_few = JouleCouplingOptions {
        max_picard_iters: 2,
        temp_tol_k: 1e-10,
        relaxation: 1.0,
    };
    assert_eq!(
        elec.solve_coupled_thermal(&thermal, &limits(), &too_few)
            .unwrap_err(),
        SolverError::DidNotConverge
    );
}

#[test]
fn neumann_current_flux_bc_standalone_and_two_way_coupled() {
    let (lx, ly, lz) = (0.10, 0.002, 0.002);
    let area = ly * lz;
    let vol = lx * area;
    let a_conv = 2.0 * (ly + lz) * lx;
    let h_conv = 2.0;

    // Constant-current 1-way rise dT_0 = 50 K -> positive feedback with alpha_R > 0:
    //   dT = dT_0 * (1 + alpha_R * dT)  =>  dT_exact = dT_0 / (1 - alpha_R * dT_0).
    let dt_1way = 50.0;
    let q_0 = h_conv * a_conv * dt_1way / vol;
    let j_in = (q_0 * CU_SIGMA_0).sqrt();
    let i_exact = j_in * area;

    let mesh = TetMesh::structured_box(lx, ly, lz, 6, 2, 2);
    let n_tets = mesh.tets.len();
    let cu_temp_dep = ElectricalMaterial {
        conductivity_s_m: CU_SIGMA_0,
        temp_coeff_per_k: CU_ALPHA_R,
        ref_temp_k: T_REF,
    };
    let mut elec = JouleHeatingProblem::uniform(mesh.clone(), cu_temp_dep);

    // Ground x = L and inject uniform current density j_in at x = 0.
    for n in nodes_where(&mesh, |q| (q.x - lx).abs() < 1e-12) {
        elec.fix_voltage(n, 0.0);
    }
    let left_faces = elec.boundary_faces_where(|c| c.x.abs() < 1e-12);
    assert!(!left_faces.is_empty());
    for face in left_faces {
        elec.add_current_flux(face, j_in);
    }

    // 1. Standalone electrical solve at T_ref (sigma = sigma_0).
    let sol_e = elec.solve_electrical(None, &limits()).unwrap();
    let e_0 = j_in / CU_SIGMA_0;
    let p_0 = q_0 * vol;
    for (n, pos) in mesh.nodes.iter().enumerate() {
        let v_exact = e_0 * (lx - pos.x);
        assert!(
            (sol_e.potentials_v[n] - v_exact).abs() < 1e-12 * e_0 * lx,
            "node {n}: V={} vs {v_exact}",
            sol_e.potentials_v[n]
        );
    }
    let ground_current_in: f64 = sol_e.dirichlet_current_in_a.iter().map(|&(_, i)| i).sum();
    assert!(rel_err(ground_current_in, -i_exact) < 1e-12);
    assert!(rel_err(sol_e.total_joule_power_w, p_0) < 1e-12);
    assert!(sol_e.current_balance_residual_a.abs() < 1e-12 * i_exact);
    assert!(sol_e.power_balance_residual_w.abs() < 1e-12 * p_0);

    // 2. Two-way coupled solve with lateral convection (positive electro-thermal feedback).
    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    add_lateral_convection(&mut thermal, lx, h_conv, T_REF);

    let opts = JouleCouplingOptions {
        max_picard_iters: 50,
        temp_tol_k: 1e-10,
        relaxation: 1.0,
    };
    let coupled = elec
        .solve_coupled_thermal(&thermal, &limits(), &opts)
        .unwrap();

    let dt_exact = dt_1way / (1.0 - CU_ALPHA_R * dt_1way);
    let t_exact = T_REF + dt_exact;
    let p_exact = h_conv * a_conv * dt_exact;

    assert!(coupled.picard_iterations > 1);
    assert!(coupled.max_temp_delta_k <= opts.temp_tol_k);
    for (n, &t) in coupled.thermal.temperatures_k.iter().enumerate() {
        assert!(
            (t - t_exact).abs() < 1e-4 * dt_exact,
            "node {n}: T={t} vs exact constant-current coupled T={t_exact}"
        );
    }
    assert!(rel_err(coupled.electrical.total_joule_power_w, p_exact) < 1e-4);
    assert!(coupled.electrical.current_balance_residual_a.abs() < 1e-11 * i_exact);
    assert!(coupled.electrical.power_balance_residual_w.abs() < 1e-11 * p_exact);
    assert!(coupled.thermal.energy.relative_residual < 1e-10);
}

#[test]
fn radiative_cooling_two_way_joule_heating_matches_nonlinear_equilibrium() {
    let (lx, ly, lz) = (0.10, 0.002, 0.002);
    let vol = lx * ly * lz;
    let a_rad = 2.0 * (ly + lz) * lx;
    let eps = 0.85_f64;
    let t_amb = 300.0_f64;
    let cu_mat = ElectricalMaterial {
        conductivity_s_m: CU_SIGMA_0,
        temp_coeff_per_k: CU_ALPHA_R,
        ref_temp_k: t_amb,
    };

    // Choose V0 so that exact equilibrium sits near 600 K.
    let t_design = 600.0_f64;
    let p_design = eps * STEFAN_BOLTZMANN_W_M2_K4 * a_rad * (t_design.powi(4) - t_amb.powi(4));
    let sigma_design = cu_mat.conductivity_at(t_design).unwrap();
    let v0 = lx * (p_design / (sigma_design * vol)).sqrt();

    // Exact bisection check for eps * sigma_SB * A * (T^4 - T_amb^4) = sigma(T) * (V0/L)^2 * Vol.
    let f_bal = |t: f64| {
        let q_rad = eps * STEFAN_BOLTZMANN_W_M2_K4 * a_rad * (t.powi(4) - t_amb.powi(4));
        let q_joule = (CU_SIGMA_0 / (1.0 + CU_ALPHA_R * (t - t_amb))) * (v0 / lx).powi(2) * vol;
        q_rad - q_joule
    };
    let (mut lo, mut hi) = (t_amb, 1200.0);
    assert!(f_bal(lo) < 0.0 && f_bal(hi) > 0.0);
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if f_bal(mid) < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let t_exact = 0.5 * (lo + hi);
    assert!(rel_err(t_exact, t_design) < 1e-12);

    let mesh = TetMesh::structured_box(lx, ly, lz, 6, 2, 2);
    let n_tets = mesh.tets.len();
    let mut elec = JouleHeatingProblem::uniform(mesh.clone(), cu_mat);
    fix_end_voltages(&mut elec, lx, v0, 0.0);

    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    let lateral = thermal.boundary_faces_where(|c| c.x > 1e-12 && c.x < lx - 1e-12);
    assert!(!lateral.is_empty());
    for face in lateral {
        thermal.add_radiation(face, eps, t_amb).unwrap();
    }

    let opts = JouleCouplingOptions {
        max_picard_iters: 50,
        temp_tol_k: 1e-9,
        relaxation: 1.0,
    };
    let sol = elec
        .solve_coupled_thermal(&thermal, &limits(), &opts)
        .unwrap();

    assert!(sol.picard_iterations > 1);
    assert!(sol.max_temp_delta_k <= opts.temp_tol_k);
    for (n, &t) in sol.thermal.temperatures_k.iter().enumerate() {
        assert!(
            (t - t_exact).abs() < 1e-3 * (t_exact - t_amb),
            "node {n}: T={t} vs exact radiative equilibrium {t_exact}"
        );
    }

    let p = sol.electrical.total_joule_power_w;
    let i_est = p / v0;
    assert!(sol.thermal.energy.radiation_w < 0.0);
    // NonlinearThermalOptions::default() stops at residual_rel_tol = 1e-13 of sum(|K_ij T_j|),
    // which for high-conductivity copper (k = 400, Bi ~ 1e-4) is ~1e-7 W (~6e-8 relative to P).
    assert!(
        rel_err(-sol.thermal.energy.radiation_w, p) < 1e-7,
        "radiation_w={} vs -p={}, rel={:e}, energy={:?}",
        sol.thermal.energy.radiation_w,
        -p,
        rel_err(-sol.thermal.energy.radiation_w, p),
        sol.thermal.energy
    );
    assert!(
        sol.thermal.energy.relative_residual < 1e-7,
        "{:?}",
        sol.thermal.energy
    );
    assert!(sol.electrical.current_balance_residual_a.abs() < 1e-11 * i_est);
    assert!(sol.electrical.power_balance_residual_w.abs() < 1e-11 * p);
}

#[test]
fn fail_closed_negative_controls() {
    let (fem_cfg, mp_cfg) = configs();
    let mesh = TetMesh::structured_box(0.1, 0.02, 0.01, 2, 1, 1);
    let n_nodes = mesh.nodes.len();
    let n_tets = mesh.tets.len();

    // 1. Ungrounded potential -> SingularSystem.
    let ungrounded =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    assert_eq!(
        ungrounded.solve_electrical(None, &mp_cfg).unwrap_err(),
        SolverError::SingularSystem
    );

    // Disconnected two-box mesh with only one box grounded -> SingularSystem.
    let box_a = TetMesh::structured_box(0.05, 0.02, 0.01, 1, 1, 1);
    let offset = box_a.nodes.len();
    let mut disconnected_nodes = box_a.nodes.clone();
    disconnected_nodes.extend(
        box_a
            .nodes
            .iter()
            .map(|&p| Vec3::new(p.x + 0.10, p.y, p.z)),
    );
    let mut disconnected_tets = box_a.tets.clone();
    disconnected_tets.extend(box_a.tets.iter().map(|t| t.map(|n| n + offset)));
    let disconnected = TetMesh {
        nodes: disconnected_nodes,
        tets: disconnected_tets,
    };
    let mut partial_ground =
        JouleHeatingProblem::uniform(disconnected, ElectricalMaterial::constant(CU_SIGMA_0));
    partial_ground.fix_voltage(0, 0.0);
    assert_eq!(
        partial_ground.solve_electrical(None, &mp_cfg).unwrap_err(),
        SolverError::SingularSystem
    );

    // 2. Non-positive and non-finite electrical conductivity.
    for bad_sigma in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mat = ElectricalMaterial::constant(bad_sigma);
        assert!(matches!(
            mat.conductivity_at(T_REF),
            Err(SolverError::InvalidInput(_))
        ));
        let mut p = JouleHeatingProblem::uniform(mesh.clone(), mat);
        fix_end_voltages(&mut p, 0.1, 1.0, 0.0);
        assert!(matches!(
            p.solve_electrical(None, &mp_cfg),
            Err(SolverError::InvalidInput(_))
        ));
    }

    // 3. NaN / infinite temp_coeff_per_k, ref_temp_k, and evaluated temperature.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_alpha = ElectricalMaterial {
            conductivity_s_m: CU_SIGMA_0,
            temp_coeff_per_k: bad,
            ref_temp_k: T_REF,
        };
        assert!(matches!(
            bad_alpha.conductivity_at(T_REF),
            Err(SolverError::InvalidInput(_))
        ));

        let bad_tref = ElectricalMaterial {
            conductivity_s_m: CU_SIGMA_0,
            temp_coeff_per_k: CU_ALPHA_R,
            ref_temp_k: bad,
        };
        assert!(matches!(
            bad_tref.conductivity_at(T_REF),
            Err(SolverError::InvalidInput(_))
        ));

        let good = ElectricalMaterial {
            conductivity_s_m: CU_SIGMA_0,
            temp_coeff_per_k: CU_ALPHA_R,
            ref_temp_k: T_REF,
        };
        assert!(matches!(
            good.conductivity_at(bad),
            Err(SolverError::InvalidInput(_))
        ));
        let mut p = JouleHeatingProblem::uniform(mesh.clone(), good);
        fix_end_voltages(&mut p, 0.1, 1.0, 0.0);
        let temps = vec![bad; n_tets];
        assert!(matches!(
            p.solve_electrical(Some(&temps), &mp_cfg),
            Err(SolverError::InvalidInput(_))
        ));
    }

    // 4. Resistivity denominator <= 0: 1 + alpha_R * (T - T_ref) <= 0.
    let mat_denom = ElectricalMaterial {
        conductivity_s_m: CU_SIGMA_0,
        temp_coeff_per_k: 0.01,
        ref_temp_k: 300.0,
    };
    for bad_t in [200.0, 150.0] {
        assert!(matches!(
            mat_denom.conductivity_at(bad_t),
            Err(SolverError::InvalidInput(_))
        ));
        let mut p = JouleHeatingProblem::uniform(mesh.clone(), mat_denom);
        fix_end_voltages(&mut p, 0.1, 1.0, 0.0);
        let temps = vec![bad_t; n_tets];
        assert!(matches!(
            p.solve_electrical(Some(&temps), &mp_cfg),
            Err(SolverError::InvalidInput(_))
        ));
    }

    // 5. NaN / infinite voltage and current flux BCs.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut p_v =
            JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
        p_v.fix_voltage(0, bad);
        assert!(matches!(
            p_v.solve_electrical(None, &mp_cfg),
            Err(SolverError::InvalidInput(_))
        ));

        let mut p_j =
            JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
        p_j.fix_voltage(0, 0.0);
        let face = p_j.boundary_faces()[0];
        p_j.add_current_flux(face, bad);
        assert!(matches!(
            p_j.solve_electrical(None, &mp_cfg),
            Err(SolverError::InvalidInput(_))
        ));
    }

    // 6. Invalid JouleCouplingOptions.
    let mut valid_elec =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    fix_end_voltages(&mut valid_elec, 0.1, 0.01, 0.0);

    let mut valid_thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; n_tets],
    );
    valid_thermal.fix_temperature(0, T_REF);

    let bad_opts = [
        JouleCouplingOptions {
            max_picard_iters: 0,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            temp_tol_k: 0.0,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            temp_tol_k: -1e-6,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            temp_tol_k: f64::NAN,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            temp_tol_k: f64::INFINITY,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            relaxation: 0.0,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            relaxation: -0.5,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            relaxation: 1.05,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            relaxation: f64::NAN,
            ..JouleCouplingOptions::default()
        },
        JouleCouplingOptions {
            relaxation: f64::INFINITY,
            ..JouleCouplingOptions::default()
        },
    ];
    for opt in bad_opts {
        assert!(
            matches!(
                valid_elec.solve_coupled_thermal(&valid_thermal, &mp_cfg, &opt),
                Err(SolverError::InvalidInput(_))
            ),
            "expected InvalidInput for {opt:?}"
        );
    }

    // 7. Out-of-bounds node indices, duplicate fixed voltage, invalid faces, dimension mismatch.
    let mut oob_v =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    oob_v.fix_voltage(n_nodes, 0.0);
    assert!(matches!(
        oob_v.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    let mut dup_v =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    dup_v.fix_voltage(0, 0.0).fix_voltage(0, 1.0);
    assert!(matches!(
        dup_v.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    let mut oob_face =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    oob_face
        .fix_voltage(0, 0.0)
        .add_current_flux(BoundaryFace::Triangle([0, 1, n_nodes]), 10.0);
    assert!(matches!(
        oob_face.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    let mut bar_face =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    bar_face
        .fix_voltage(0, 0.0)
        .add_current_flux(BoundaryFace::BarEnd(0), 10.0);
    assert!(matches!(
        bar_face.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    // Interior face (from the central 5th tet of a hex cell) must be rejected.
    let interior_tet = mesh.tets[4];
    let mut interior_face =
        JouleHeatingProblem::uniform(mesh.clone(), ElectricalMaterial::constant(CU_SIGMA_0));
    interior_face
        .fix_voltage(0, 0.0)
        .add_current_flux(
            BoundaryFace::Triangle([interior_tet[0], interior_tet[1], interior_tet[2]]),
            10.0,
        );
    assert!(matches!(
        interior_face.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    assert_eq!(
        valid_elec
            .solve_electrical(Some(&vec![T_REF; n_tets - 1]), &mp_cfg)
            .unwrap_err(),
        SolverError::DimensionMismatch
    );

    let mut bad_mat_len = JouleHeatingProblem::new(
        mesh.clone(),
        vec![ElectricalMaterial::constant(CU_SIGMA_0)],
        vec![0; n_tets - 1],
    );
    bad_mat_len.fix_voltage(0, 0.0);
    assert_eq!(
        bad_mat_len.solve_electrical(None, &mp_cfg).unwrap_err(),
        SolverError::DimensionMismatch
    );

    let mut bad_mat_idx = JouleHeatingProblem::new(
        mesh.clone(),
        vec![ElectricalMaterial::constant(CU_SIGMA_0)],
        vec![1; n_tets],
    );
    bad_mat_idx.fix_voltage(0, 0.0);
    assert!(matches!(
        bad_mat_idx.solve_electrical(None, &mp_cfg),
        Err(SolverError::InvalidInput(_))
    ));

    // 8. Mesh mismatches on thermal_base (wrong TetMesh, Bar geometry) and elastic_problem.
    let other_mesh = TetMesh::structured_box(0.2, 0.02, 0.01, 2, 1, 1);
    let other_n_tets = other_mesh.tets.len();
    let mut wrong_thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(other_mesh),
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0; other_n_tets],
    );
    wrong_thermal.fix_temperature(0, T_REF);
    assert!(matches!(
        valid_elec.solve_coupled_thermal(
            &wrong_thermal,
            &mp_cfg,
            &JouleCouplingOptions::default()
        ),
        Err(SolverError::InvalidInput(_))
    ));

    let mut bar_thermal = CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: vec![0.0, 0.05, 0.1],
            area_m2: 2e-4,
        },
        vec![ThermalMaterial::conductive(CU_K)],
        vec![0, 0],
    );
    bar_thermal.fix_temperature(0, T_REF);
    assert!(matches!(
        valid_elec.solve_coupled_thermal(
            &bar_thermal,
            &mp_cfg,
            &JouleCouplingOptions::default()
        ),
        Err(SolverError::InvalidInput(_))
    ));

    let wrong_elastic =
        CoupledThermoElasticProblem::new(&wrong_thermal, vec![COPPER_ELASTIC], T_REF).unwrap();
    assert!(matches!(
        valid_elec.solve_coupled_thermo_elastic(
            &valid_thermal,
            &wrong_elastic,
            &mp_cfg,
            &fem_cfg,
            &JouleCouplingOptions::default()
        ),
        Err(SolverError::InvalidInput(_))
    ));
}
