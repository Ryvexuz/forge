//! Backward-Euler transient conduction with Stefan-Boltzmann radiative faces
//! (`solve_transient_nonlinear`): parity with the linear transient solver
//! without radiation, lumped-capacitance radiative cooling against an RK4
//! reference with first-order convergence in `dt`, energy balance with mixed
//! boundary conditions in 1D and 3D, and fail-closed input handling.

use fem::TetMesh;
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, MultiPhysicsConfig, MultiPhysicsError,
    NonlinearThermalOptions, NonlinearThermalSolution, STEFAN_BOLTZMANN_W_M2_K4, ThermalGeometry,
    ThermalMaterial, WallHeatFlux,
};
use std::path::Path;

const SIGMA: f64 = STEFAN_BOLTZMANN_W_M2_K4;

fn limits() -> MultiPhysicsConfig {
    MultiPhysicsConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn material(k: f64, rho: f64, cp: f64) -> ThermalMaterial {
    ThermalMaterial {
        conductivity_w_m_k: k,
        density_kg_m3: rho,
        specific_heat_j_kg_k: cp,
    }
}

fn bar(len: f64, n: usize, area: f64, mat: ThermalMaterial) -> CoupledThermalProblem {
    CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: (0..=n).map(|i| len * i as f64 / n as f64).collect(),
            area_m2: area,
        },
        vec![mat],
        vec![0; n],
    )
}

fn tet_box(
    (lx, ly, lz): (f64, f64, f64),
    (nx, ny, nz): (usize, usize, usize),
    mat: ThermalMaterial,
) -> CoupledThermalProblem {
    let mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
    let n = mesh.tets.len();
    CoupledThermalProblem::new(ThermalGeometry::Tet(mesh), vec![mat], vec![0; n])
}

fn steel() -> ThermalMaterial {
    material(45.0, 7800.0, 480.0)
}

fn invalid_msg(err: MultiPhysicsError) -> &'static str {
    match err {
        MultiPhysicsError::InvalidParams(m) => m,
        other => panic!("expected InvalidParams, got {other:?}"),
    }
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

/// Nodes whose position satisfies `keep`.
fn nodes_where(p: &CoupledThermalProblem, keep: impl Fn(f64, f64, f64) -> bool) -> Vec<usize> {
    (0..p.node_count())
        .filter(|&i| {
            let v = p.node_position(i).unwrap();
            keep(v.x, v.y, v.z)
        })
        .collect()
}

fn assert_parity(p: &CoupledThermalProblem, initial: &[f64], dt: f64, steps: usize) {
    let lim = limits();
    let linear = p.solve_transient(&lim, initial, dt, steps).unwrap();
    let nonlinear = p
        .solve_transient_nonlinear(&lim, initial, dt, steps)
        .unwrap();
    assert_eq!(linear.len(), steps);
    assert_eq!(nonlinear.len(), steps);
    for (l, nl) in linear.iter().zip(&nonlinear) {
        let t = &nl.thermal;
        assert_eq!(t.time_s, l.time_s);
        let d = max_abs_diff(&t.temperatures_k, &l.temperatures_k);
        assert!(d < 1e-12, "temperature parity {d:e} K");
        let dq = max_abs_diff(&t.dirichlet_heat_in_w, &l.dirichlet_heat_in_w);
        let q_scale = 1.0 + l.dirichlet_heat_in_w.iter().map(|q| q.abs()).sum::<f64>();
        assert!(dq < 1e-9 * q_scale, "reaction parity {dq:e} W");
        let ds = (t.energy.storage_rate_w - l.energy.storage_rate_w).abs();
        assert!(
            ds < 1e-9 * (1.0 + l.energy.storage_rate_w.abs()),
            "storage parity {ds:e} W"
        );
        assert_eq!(t.energy.radiation_w, 0.0);
        assert!(nl.radiation_heat_in_w.is_empty());
        assert!(nl.residual_norm_w <= nl.tolerance_w || nl.converged_on_step);
        assert!(t.energy.relative_residual < 1e-9);
    }
}

#[test]
fn zero_radiation_matches_linear_transient_bar() {
    let mut p = bar(0.4, 16, 2e-4, steel());
    p.fix_temperature(0, 420.0)
        .add_convection(BoundaryFace::BarEnd(16), 60.0, 290.0)
        .add_volumetric_source(5, 3e5)
        .add_wall_heat_flux(WallHeatFlux {
            faces: vec![BoundaryFace::BarEnd(16)],
            q_into_solid_w_m2: vec![-1500.0],
        });
    let initial: Vec<f64> = (0..=16).map(|i| 300.0 + 2.0 * i as f64).collect();
    assert_parity(&p, &initial, 15.0, 12);
}

#[test]
fn zero_radiation_matches_linear_transient_unanchored_tet() {
    // Insulated except a wall flux: no Dirichlet, Robin or radiative anchor,
    // which the capacity term C / dt makes solvable.
    let mut p = tet_box((0.08, 0.05, 0.04), (3, 2, 2), steel());
    let hot = p.boundary_faces_where(|c| c.x < 1e-9);
    let n_hot = hot.len();
    p.add_wall_heat_flux(WallHeatFlux {
        faces: hot,
        q_into_solid_w_m2: vec![8000.0; n_hot],
    })
    .add_volumetric_source(0, 1e6);
    let initial = vec![310.0; p.node_count()];
    assert_parity(&p, &initial, 4.0, 10);
}

#[test]
fn linear_transient_still_rejects_radiation() {
    let mut p = bar(0.1, 4, 1e-4, steel());
    p.add_radiation(BoundaryFace::BarEnd(4), 0.8, 300.0)
        .unwrap();
    let err = p
        .solve_transient(&limits(), &[500.0; 5], 1.0, 1)
        .unwrap_err();
    assert!(invalid_msg(err).contains("nonlinear"));
}

/// `rho cp V dT/dt = -eps sigma A (T^4 - T_amb^4)`, integrated by classic
/// RK4 with `substeps` per unit of `dt`, sampled every `dt` for `steps`.
fn lumped_rk4(a: f64, t0: f64, ta: f64, dt: f64, steps: usize, substeps: usize) -> Vec<f64> {
    let f = |t: f64| -a * (t.powi(4) - ta.powi(4));
    let h = dt / substeps as f64;
    let mut t = t0;
    let mut out = Vec::with_capacity(steps);
    for _ in 0..steps {
        for _ in 0..substeps {
            let k1 = f(t);
            let k2 = f(t + 0.5 * h * k1);
            let k3 = f(t + 0.5 * h * k2);
            let k4 = f(t + h * k3);
            t += h / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4);
        }
        out.push(t);
    }
    out
}

/// Mean temperature from the stored heat, K.
fn mean_temperature(p: &CoupledThermalProblem, temps: &[f64], rho_cp_v: f64) -> f64 {
    p.stored_energy_j(temps).unwrap() / rho_cp_v
}

/// Max error of the mean temperature against RK4 over the run, and checks
/// that the history cools monotonically toward `ta` with a nearly uniform
/// (low Biot) temperature field.
fn lumped_error(
    p: &CoupledThermalProblem,
    rho_cp_v: f64,
    a: f64,
    t0: f64,
    ta: f64,
    dt: f64,
    steps: usize,
) -> f64 {
    let initial = vec![t0; p.node_count()];
    let sols = p
        .solve_transient_nonlinear(&limits(), &initial, dt, steps)
        .unwrap();
    let reference = lumped_rk4(a, t0, ta, dt, steps, 2000);
    let mut prev = t0;
    let mut err: f64 = 0.0;
    for (k, (s, r)) in sols.iter().zip(&reference).enumerate() {
        let temps = &s.thermal.temperatures_k;
        assert!((s.thermal.time_s - (k + 1) as f64 * dt).abs() < 1e-9 * dt);
        let hi = temps.iter().copied().fold(f64::MIN, f64::max);
        let lo = temps.iter().copied().fold(f64::MAX, f64::min);
        // Biot number ~1e-5: the conductive spread is millikelvin.
        assert!(hi - lo < 1e-2, "lumped field not uniform: {} K", hi - lo);
        assert!(lo > ta, "overshot the enclosure temperature");
        assert!(hi < prev, "cooling is not monotonic at step {}", k + 1);
        prev = lo;
        assert!(s.thermal.energy.radiation_w < 0.0);
        assert!(s.thermal.energy.storage_rate_w < 0.0);
        // With k = 1e6 the Newton tolerance scale is dominated by the
        // cancelling conduction flows `K_ij T_j`, so the global balance
        // closes to the free-node Newton bound rather than to 1e-9 of the
        // radiative flow (the mixed-condition tests check 1e-9).
        let bound = (temps.len() as f64).sqrt() * s.residual_norm_w.max(s.tolerance_w);
        assert!(s.thermal.energy.residual_w.abs() <= bound);
        err = err.max((mean_temperature(p, temps, rho_cp_v) - r).abs());
    }
    err
}

#[test]
fn lumped_bar_radiative_cooling_converges_first_order_to_rk4() {
    let (len, area, eps, t0, ta) = (0.1, 1e-3, 0.8, 1000.0, 300.0);
    let (rho, cp) = (1000.0, 500.0);
    let n = 8;
    let mut p = bar(len, n, area, material(1e6, rho, cp));
    p.add_radiation(BoundaryFace::BarEnd(n), eps, ta).unwrap();
    let rho_cp_v = rho * cp * area * len;
    let a = eps * SIGMA * area / rho_cp_v;
    let horizon = 400.0;
    let errs: Vec<f64> = [20.0, 10.0, 5.0]
        .iter()
        .map(|&dt| lumped_error(&p, rho_cp_v, a, t0, ta, dt, (horizon / dt) as usize))
        .collect();
    // The run cools by hundreds of kelvin; backward Euler stays within a few.
    assert!(errs[2] < 2.0, "dt = 5 s error {} K", errs[2]);
    for w in errs.windows(2) {
        let ratio = w[0] / w[1];
        assert!(
            (1.8..2.2).contains(&ratio),
            "expected O(dt) convergence, error ratio {ratio} ({errs:?})"
        );
    }
}

#[test]
fn lumped_tet_radiative_cooling_converges_first_order_to_rk4() {
    let (l, eps, t0, ta) = (0.02, 0.6, 900.0, 320.0);
    let (rho, cp) = (2700.0, 900.0);
    let mut p = tet_box((l, l, l), (2, 2, 2), material(1e6, rho, cp));
    let faces = p.boundary_faces();
    let area: f64 = faces.iter().map(|&f| p.face_area(f).unwrap()).sum();
    assert!((area - 6.0 * l * l).abs() < 1e-15);
    for f in faces {
        p.add_radiation(f, eps, ta).unwrap();
    }
    let rho_cp_v = rho * cp * l * l * l;
    let a = eps * SIGMA * area / rho_cp_v;
    let horizon = 240.0;
    let errs: Vec<f64> = [8.0, 4.0, 2.0]
        .iter()
        .map(|&dt| lumped_error(&p, rho_cp_v, a, t0, ta, dt, (horizon / dt) as usize))
        .collect();
    assert!(errs[2] < 2.0, "dt = 2 s error {} K", errs[2]);
    for w in errs.windows(2) {
        let ratio = w[0] / w[1];
        assert!(
            (1.8..2.2).contains(&ratio),
            "expected O(dt) convergence, error ratio {ratio} ({errs:?})"
        );
    }
}

/// Every step closes the global energy balance, and the integrated storage
/// rate equals the change of stored heat.
fn assert_energy(p: &CoupledThermalProblem, initial: &[f64], sols: &[NonlinearThermalSolution]) {
    let dt = sols[0].thermal.time_s;
    let mut stored = p.stored_energy_j(initial).unwrap();
    for s in sols {
        let e = s.thermal.energy;
        assert!(
            e.relative_residual < 1e-9,
            "relative residual {:e} at t = {}",
            e.relative_residual,
            s.thermal.time_s
        );
        assert!(e.radiation_w != 0.0);
        assert_eq!(e.radiation_w, s.radiation_heat_in_w.iter().sum::<f64>());
        let next = p.stored_energy_j(&s.thermal.temperatures_k).unwrap();
        let change = e.storage_rate_w * dt;
        assert!(
            (change - (next - stored)).abs() <= 1e-9 * (next - stored).abs().max(1.0),
            "storage {change} J vs stored heat change {} J",
            next - stored
        );
        stored = next;
    }
}

#[test]
fn bar_with_mixed_conditions_balances_energy() {
    let n = 20;
    let mut p = bar(0.5, n, 4e-4, steel());
    p.add_convection(BoundaryFace::BarEnd(0), 25.0, 290.0)
        .add_wall_heat_flux(WallHeatFlux {
            faces: vec![BoundaryFace::BarEnd(n)],
            q_into_solid_w_m2: vec![-2000.0],
        });
    for e in 0..n {
        p.add_volumetric_source(e, 1e5);
    }
    p.add_radiation(BoundaryFace::BarEnd(n), 0.9, 350.0)
        .unwrap();
    let initial = vec![700.0; n + 1];
    let sols = p
        .solve_transient_nonlinear(&limits(), &initial, 30.0, 20)
        .unwrap();
    assert_eq!(sols.len(), 20);
    for (k, s) in sols.iter().enumerate() {
        assert_eq!(s.thermal.time_s, (k + 1) as f64 * 30.0);
        assert!(s.thermal.energy.convection_w != 0.0);
        assert!(s.thermal.energy.wall_flux_w < 0.0);
        assert!(s.thermal.energy.storage_rate_w != 0.0);
    }
    assert_energy(&p, &initial, &sols);
}

#[test]
fn tet_box_with_mixed_conditions_balances_energy() {
    let (lx, ly, lz) = (0.1, 0.06, 0.05);
    let mut p = tet_box((lx, ly, lz), (3, 2, 2), steel());
    for node in nodes_where(&p, |x, _, _| x < 1e-9) {
        p.fix_temperature(node, 500.0);
    }
    for f in p.boundary_faces_where(|c| c.x > lx - 1e-9) {
        p.add_radiation(f, 0.7, 300.0).unwrap();
    }
    for f in p.boundary_faces_where(|c| c.y < 1e-9) {
        p.add_convection(f, 40.0, 280.0);
    }
    let top = p.boundary_faces_where(|c| c.y > ly - 1e-9);
    let n_top = top.len();
    p.add_wall_heat_flux(WallHeatFlux {
        faces: top,
        q_into_solid_w_m2: vec![5000.0; n_top],
    });
    p.add_volumetric_source(3, 2e6)
        .add_volumetric_source(7, 2e6);
    let initial = vec![350.0; p.node_count()];
    let sols = p
        .solve_transient_nonlinear(&limits(), &initial, 5.0, 10)
        .unwrap();
    for s in &sols {
        let e = s.thermal.energy;
        assert!(e.dirichlet_w != 0.0 && e.convection_w != 0.0);
        assert!(e.wall_flux_w > 0.0 && e.source_w > 0.0);
        assert!(s.iterations >= 1);
    }
    assert_energy(&p, &initial, &sols);
}

#[test]
fn warm_start_takes_no_newton_step_at_radiative_equilibrium() {
    let t = 612.5;
    let mut p = tet_box((0.04, 0.03, 0.02), (2, 1, 1), steel());
    for f in p.boundary_faces() {
        p.add_radiation(f, 0.5, t).unwrap();
    }
    let sols = p
        .solve_transient_nonlinear(&limits(), &vec![t; p.node_count()], 2.0, 3)
        .unwrap();
    for s in &sols {
        assert_eq!(s.iterations, 0);
        assert!(s.thermal.temperatures_k.iter().all(|&x| x == t));
        assert_eq!(s.thermal.energy.storage_rate_w, 0.0);
    }
}

fn radiating_bar() -> CoupledThermalProblem {
    let mut p = bar(0.1, 4, 1e-4, steel());
    p.add_radiation(BoundaryFace::BarEnd(4), 0.8, 300.0)
        .unwrap();
    p
}

#[test]
fn invalid_time_step_and_step_count_fail_closed() {
    let p = radiating_bar();
    let lim = limits();
    let init = [500.0; 5];
    for dt in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let err = p.solve_transient_nonlinear(&lim, &init, dt, 3).unwrap_err();
        assert!(invalid_msg(err).contains("dt > 0"), "dt = {dt}");
    }
    let err = p
        .solve_transient_nonlinear(&lim, &init, 1.0, 0)
        .unwrap_err();
    assert!(invalid_msg(err).contains("at least one step"));
    // 1 / dt overflows for a subnormal step.
    let err = p
        .solve_transient_nonlinear(&lim, &init, 1e-310, 1)
        .unwrap_err();
    assert!(matches!(err, MultiPhysicsError::InvalidParams(_)));
}

#[test]
fn invalid_initial_temperatures_fail_closed() {
    let p = radiating_bar();
    let lim = limits();
    for bad in [0.0, -10.0, f64::NAN, f64::INFINITY] {
        let mut init = vec![500.0; 5];
        init[2] = bad;
        let err = p
            .solve_transient_nonlinear(&lim, &init, 1.0, 2)
            .unwrap_err();
        assert!(invalid_msg(err).contains("positive kelvin"), "T = {bad}");
    }
    let err = p
        .solve_transient_nonlinear(&lim, &[500.0; 4], 1.0, 2)
        .unwrap_err();
    assert!(invalid_msg(err).contains("one temperature per node"));
    let mut fixed = radiating_bar();
    fixed.fix_temperature(0, 0.0);
    let err = fixed
        .solve_transient_nonlinear(&lim, &[500.0; 5], 1.0, 2)
        .unwrap_err();
    assert!(invalid_msg(err).contains("positive kelvin fixed"));
}

#[test]
fn zero_heat_capacity_fails_closed() {
    let lim = limits();
    for mat in [
        ThermalMaterial::conductive(45.0),
        material(45.0, 7800.0, 0.0),
        material(45.0, 0.0, 480.0),
    ] {
        let mut p = bar(0.1, 4, 1e-4, mat);
        p.add_radiation(BoundaryFace::BarEnd(4), 0.8, 300.0)
            .unwrap();
        let err = p
            .solve_transient_nonlinear(&lim, &[500.0; 5], 1.0, 2)
            .unwrap_err();
        assert!(invalid_msg(err).contains("rho * cp > 0"));
    }
}

#[test]
fn overflowing_radiation_fails_closed() {
    let lim = limits();
    let mut p = bar(0.1, 4, 1e-4, steel());
    p.add_radiation(BoundaryFace::BarEnd(4), 0.8, 1e100)
        .unwrap();
    let err = p
        .solve_transient_nonlinear(&lim, &[500.0; 5], 1.0, 2)
        .unwrap_err();
    assert!(invalid_msg(err).contains("not finite"));
    // A finite ambient with an overflowing T^4 start fails the same way.
    let err = radiating_bar()
        .solve_transient_nonlinear(&lim, &[500.0, 500.0, 500.0, 500.0, 1e100], 1.0, 2)
        .unwrap_err();
    assert!(invalid_msg(err).contains("not finite"));
}

#[test]
fn invalid_newton_options_fail_closed() {
    let p = radiating_bar();
    let lim = limits();
    let init = [500.0; 5];
    let opts = NonlinearThermalOptions {
        initial_k: Some(vec![500.0; 5]),
        ..NonlinearThermalOptions::default()
    };
    let err = p
        .solve_transient_nonlinear_with(&lim, &init, 1.0, 2, &opts)
        .unwrap_err();
    assert!(invalid_msg(err).contains("opts.initial_k"));
    let opts = NonlinearThermalOptions {
        max_iterations: 0,
        ..NonlinearThermalOptions::default()
    };
    let err = p
        .solve_transient_nonlinear_with(&lim, &init, 1.0, 2, &opts)
        .unwrap_err();
    assert!(invalid_msg(err).contains("max_iterations"));
    let opts = NonlinearThermalOptions {
        residual_abs_tol_w: 0.0,
        residual_rel_tol: 0.0,
        ..NonlinearThermalOptions::default()
    };
    let err = p
        .solve_transient_nonlinear_with(&lim, &init, 1.0, 2, &opts)
        .unwrap_err();
    assert!(invalid_msg(err).contains("tolerances"));
    let opts = NonlinearThermalOptions {
        max_iterations: 1,
        step_rel_tol: 0.0,
        residual_abs_tol_w: 1e-300,
        residual_rel_tol: 1e-300,
        ..NonlinearThermalOptions::default()
    };
    let err = p
        .solve_transient_nonlinear_with(&lim, &init, 1.0, 2, &opts)
        .unwrap_err();
    assert!(invalid_msg(err).contains("did not converge"));
}
