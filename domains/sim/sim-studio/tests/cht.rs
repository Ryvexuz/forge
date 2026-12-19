//! GAP16-01: coupled CFD-wall to multiphysics conjugate heat transfer Picard study.
use cfd::{
    FlowBoundary, ThermalBoundary, ThermalConfig, ThermalWallBc, TurbulenceModel, TurbulentFlow,
    TurbulentFlowConfig,
};
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, MultiPhysicsConfig, ThermalGeometry, ThermalMaterial,
};
use sim_studio::{ChtConfig, ChtWall, FaultTarget, StudioError, solve_cht_picard};

const T_COLD: f64 = 300.0;
const T_HOT: f64 = 400.0;

fn limits() -> MultiPhysicsConfig {
    MultiPhysicsConfig {
        max_config_bytes: 65536,
        max_elems: 8192,
        poisson_tol: 1e-6,
        thermal_tol: 1e-6,
        bimetallic_tol_rel: 0.01,
        run_id: "sim-studio-cht".to_string(),
        artifact_subdir: "sim-studio".to_string(),
    }
}

fn flow_cfg(nx: usize, ny: usize, lx: f64, boundary: FlowBoundary) -> TurbulentFlowConfig {
    TurbulentFlowConfig {
        nx,
        ny,
        lx,
        ly: 1.0,
        nu: 0.05,
        boundary,
        turbulence: TurbulenceModel::Laminar,
        body_force: [0.0, 0.0],
    }
}

/// Closed 4 x 16 box on the unit square, fluid at rest.
fn still_box() -> TurbulentFlow {
    TurbulentFlow::new(
        flow_cfg(4, 16, 1.0, FlowBoundary::cavity(0.0)),
        vec![false; 64],
    )
    .unwrap()
}

/// 16 x 8 inflow/outflow channel of length 4 with unit inflow velocity, developed.
fn open_channel() -> TurbulentFlow {
    let (nx, ny) = (16, 8);
    let mut flow = TurbulentFlow::new(
        flow_cfg(nx, ny, 4.0, FlowBoundary::inflow_outflow(vec![1.0; ny])),
        vec![false; nx * ny],
    )
    .unwrap();
    let mut t = 0.0;
    while t < 4.0 {
        let dt = 0.9 * flow.max_stable_dt();
        flow.step(dt).unwrap();
        t += dt;
    }
    assert!(flow.max_divergence() < 1e-10);
    flow
}

/// Fluid with conductivity `k = rho_cp * alpha`; the top wall is held at `top`.
fn fluid(alpha: f64, rho_cp: f64, top: ThermalWallBc) -> ThermalConfig {
    ThermalConfig {
        diffusivity: alpha,
        pr_t: 0.85,
        rho_cp,
        initial_t: T_COLD,
        boundary: ThermalBoundary {
            top,
            ..ThermalBoundary::default()
        },
        source_w_m3: 0.0,
        use_wall_function: false,
    }
}

/// 1D solid bar of length `l`, conductivity `k` and cross-section `area` with node 0
/// held at `t_far`. Returns the problem and its free end (the interface face).
fn slab(l: f64, k: f64, area: f64, t_far: f64) -> (CoupledThermalProblem, BoundaryFace) {
    let n = 9;
    let x_m: Vec<f64> = (0..n).map(|i| l * i as f64 / (n - 1) as f64).collect();
    let mut p = CoupledThermalProblem::new(
        ThermalGeometry::Bar { x_m, area_m2: area },
        vec![ThermalMaterial::conductive(k)],
        vec![0; n - 1],
    );
    p.fix_temperature(0, t_far);
    (p, BoundaryFace::BarEnd(n - 1))
}

fn cht_cfg(wall: ChtWall, omega: f64) -> ChtConfig {
    ChtConfig {
        wall,
        initial_wall_t_k: 350.0,
        under_relaxation: omega,
        max_picard_iters: 200,
        temp_tol_k: 1e-8,
        flux_tol_rel: 1e-8,
        max_fluid_iters: 2_000_000,
        fluid_rate_tol: 1e-10,
        solid_limits: limits(),
    }
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs().max(1e-300)
}

#[test]
fn cht_series_conduction_matches_analytic_interface_and_energy_balance() {
    // Fluid layer: k_f = 1, L_f = 1 (R_f = 1), top at T_HOT.
    // Solid slab: k_s = 4, L_s = 1 (R_s = 0.25), far end at T_COLD.
    let flow = still_box();
    let (k_f, l_f, k_s, l_s) = (1.0, 1.0, 4.0, 1.0);
    let (solid, face) = slab(l_s, k_s, 1.0, T_COLD);
    let cfg = cht_cfg(ChtWall::Bottom, 1.0);
    let fluid_cfg = fluid(1.0, k_f, ThermalWallBc::FixedTemperature(T_HOT));
    let report = solve_cht_picard(&flow, fluid_cfg, &solid, &[face], &cfg).unwrap();

    let q = (T_HOT - T_COLD) / (l_f / k_f + l_s / k_s);
    let t_i = T_COLD + q * l_s / k_s;
    assert!(report.converged);
    assert!(report.history.len() > 1);
    assert!(
        (report.wall_temperature_k - t_i).abs() < 1e-7,
        "T_i = {}, exact {t_i}",
        report.wall_temperature_k
    );
    assert!(
        (report.q_into_solid_w_m2 - q).abs() < 1e-7,
        "q = {}, exact {q}",
        report.q_into_solid_w_m2
    );
    assert!((report.interface_length_m - 1.0).abs() < 1e-15);

    // Linear fluid profile from T_i at y = 0 to T_HOT at y = 1.
    let dy = flow.dy();
    assert_eq!(report.fluid_temperatures_k.len(), 64);
    for (c, &t) in report.fluid_temperatures_k.iter().enumerate() {
        let y = ((c / 4) as f64 + 0.5) * dy;
        let exact = t_i + (T_HOT - t_i) * y / l_f;
        assert!(
            (t - exact).abs() < 1e-7,
            "fluid T({y}) = {t}, exact {exact}"
        );
    }
    // Linear solid profile from T_COLD at x = 0 to T_i at x = L_s.
    let sol = &report.solid_solution;
    let ThermalGeometry::Bar { x_m, .. } = solid.geometry() else {
        unreachable!()
    };
    for (x, &t) in x_m.iter().zip(&sol.temperatures_k) {
        let exact = T_COLD + q * x / k_s;
        assert!(
            (t - exact).abs() < 1e-7,
            "solid T({x}) = {t}, exact {exact}"
        );
    }
    // Solid: the interface heat leaves through the cold end.
    let wall = sol.walls.last().unwrap();
    assert!(rel(wall.heat_in_w[0], q) < 1e-9);
    assert!(rel(sol.dirichlet_heat_in_w[0], -q) < 1e-9);
    assert!(sol.energy.residual_w.abs() < 1e-9);

    let last = report.history.last().unwrap();
    assert!(last.delta_t_k <= cfg.temp_tol_k);
    assert!(last.fluid_rate <= cfg.fluid_rate_tol);
    assert!(last.fluid_energy_residual_w.abs() < 1e-8);
    assert!(last.solid_energy_residual_w.abs() < 1e-9);
    assert!(last.interface_heat_mismatch_w.abs() < 1e-6);
    // omega = 1 with R_s / R_f = 0.25: the interface residual contracts every iteration.
    for w in report.history.windows(2) {
        assert_eq!(w[1].iter, w[0].iter + 1);
        assert!(w[1].delta_t_k < w[0].delta_t_k || w[1].delta_t_k <= 1e-9);
    }
}

#[test]
fn cht_convective_channel_couples_advection_and_solid_slab() {
    // Cold inflow over a bottom wall heated through a solid slab from T_HOT.
    let flow = open_channel();
    assert!(flow.u().iter().any(|&u| u > 0.5));
    let (alpha, rho_cp, t_in) = (0.01, 2.0, T_COLD);
    let mut fluid_cfg = fluid(alpha, rho_cp, ThermalWallBc::Adiabatic);
    fluid_cfg.boundary.inflow_t = Some(vec![t_in; 8]);
    let length = 4.0;
    let (k_s, l_s) = (1.0, 0.1);
    let (solid, face) = slab(l_s, k_s, length, T_HOT);
    let mut cfg = cht_cfg(ChtWall::Bottom, 0.8);
    cfg.fluid_rate_tol = 1e-9;
    let report = solve_cht_picard(&flow, fluid_cfg, &solid, &[face], &cfg).unwrap();

    assert!(report.converged);
    let q = report.q_into_solid_w_m2;
    assert!(
        q < 0.0,
        "heat must flow from the slab into the fluid, q = {q}"
    );
    assert!((report.interface_length_m - length).abs() < 1e-12);
    let t_w = report.wall_temperature_k;
    assert!(t_in < t_w && t_w < T_HOT, "T_w = {t_w}");
    // Solid: linear conduction carries -q from the hot end to the interface.
    assert!((t_w - (T_HOT + q * l_s / k_s)).abs() < 1e-7);
    let sol = &report.solid_solution;
    assert!(rel(sol.dirichlet_heat_in_w[0], -q * length) < 1e-8);
    assert!(sol.energy.residual_w.abs() < 1e-8);

    // Fluid: the wall heat leaves with the outflow enthalpy (unit volume flux).
    let heat_w = -q * report.interface_length_m;
    let last = report.history.last().unwrap();
    assert!(last.fluid_energy_residual_w.abs() < 1e-5 * heat_w);
    let nx = flow.nx();
    let mean_out: f64 = (0..8)
        .map(|j| report.fluid_temperatures_k[j * nx + nx - 1])
        .sum::<f64>()
        / 8.0;
    assert!(mean_out > t_in);
    // Advection carries the heat downstream: the near-wall row warms along x.
    let row: Vec<f64> = report.fluid_temperatures_k[..nx].to_vec();
    for w in row.windows(2) {
        assert!(w[1] > w[0], "near-wall row not increasing: {row:?}");
    }
    // The coupled fixed point is self-consistent: the flux at the final wall temperature
    // matches the solid within the Picard tolerance.
    assert!(last.delta_t_k <= cfg.temp_tol_k);
    assert!(last.interface_heat_mismatch_w.abs() < 1e-5);
}

#[test]
fn cht_under_relaxation_converges_for_high_resistance_ratio() {
    // R_f = 1, R_s = L_s / k_s = 4: omega = 1 violates omega < 2 / (1 + 4) = 0.4.
    let flow = still_box();
    let (k_f, l_f, k_s, l_s) = (1.0, 1.0, 0.25, 1.0);
    let ratio = (l_s / k_s) / (l_f / k_f);
    assert!(ratio > 1.0);
    let (solid, face) = slab(l_s, k_s, 1.0, T_COLD);
    let fluid_cfg = fluid(1.0, k_f, ThermalWallBc::FixedTemperature(T_HOT));
    let omega = 0.25;
    assert!(omega < 2.0 / (1.0 + ratio));
    let cfg = cht_cfg(ChtWall::Bottom, omega);
    let report = solve_cht_picard(&flow, fluid_cfg.clone(), &solid, &[face], &cfg).unwrap();

    let q = (T_HOT - T_COLD) / (l_f / k_f + l_s / k_s);
    let t_i = T_COLD + q * l_s / k_s;
    assert!(report.converged);
    assert!((report.wall_temperature_k - t_i).abs() < 1e-7);
    assert!((report.q_into_solid_w_m2 - q).abs() < 1e-7);
    // Linear contraction factor |1 - omega (1 + R_s / R_f)| = 0.25.
    let factor = (1.0 - omega * (1.0 + ratio)).abs();
    for w in report.history.windows(2).take(5) {
        let observed = w[1].delta_t_k / w[0].delta_t_k;
        assert!(
            (observed - factor).abs() < 1e-6,
            "contraction {observed}, expected {factor}"
        );
    }

    // Unrelaxed coupling oscillates with growing amplitude and fails closed.
    let mut unstable = cht_cfg(ChtWall::Bottom, 1.0);
    unstable.max_picard_iters = 6;
    unstable.fluid_rate_tol = 1e-7;
    let err = solve_cht_picard(&flow, fluid_cfg, &solid, &[face], &unstable).unwrap_err();
    assert_eq!(err.target(), Some(FaultTarget::Multiphysics), "{err}");
    assert!(err.to_string().contains("did not converge"), "{err}");
}

#[test]
fn cht_fails_closed_on_invalid_inputs_and_non_convergence() {
    let flow = still_box();
    let (solid, face) = slab(1.0, 4.0, 1.0, T_COLD);
    let fluid_cfg = fluid(1.0, 1.0, ThermalWallBc::FixedTemperature(T_HOT));
    let run = |cfg: &ChtConfig, faces: &[BoundaryFace]| {
        solve_cht_picard(&flow, fluid_cfg.clone(), &solid, faces, cfg)
    };
    let validation = |err: StudioError| {
        assert!(
            matches!(
                err,
                StudioError::ValidationFailure {
                    target: FaultTarget::Multiphysics,
                    ..
                }
            ),
            "{err:?}"
        );
    };

    for omega in [0.0, 1.5, f64::NAN, -0.5, f64::INFINITY] {
        validation(run(&cht_cfg(ChtWall::Bottom, omega), &[face]).unwrap_err());
    }
    let base = cht_cfg(ChtWall::Bottom, 1.0);
    let bad: [fn(&mut ChtConfig); 8] = [
        |c| c.initial_wall_t_k = f64::NAN,
        |c| c.max_picard_iters = 0,
        |c| c.temp_tol_k = -1.0,
        |c| c.temp_tol_k = f64::NAN,
        |c| c.flux_tol_rel = f64::INFINITY,
        |c| c.max_fluid_iters = 0,
        |c| c.fluid_rate_tol = -1e-9,
        |c| c.fluid_rate_tol = f64::NAN,
    ];
    for f in bad {
        let mut cfg = base.clone();
        f(&mut cfg);
        validation(run(&cfg, &[face]).unwrap_err());
    }
    validation(run(&base, &[]).unwrap_err());

    // Invalid fluid configuration is rejected by the thermal solver.
    let mut bad_fluid = fluid_cfg.clone();
    bad_fluid.rho_cp = -1.0;
    let err = solve_cht_picard(&flow, bad_fluid, &solid, &[face], &base).unwrap_err();
    assert!(
        matches!(
            err,
            StudioError::SolverFailure {
                target: FaultTarget::Cfd,
                ..
            }
        ),
        "{err:?}"
    );

    // No obstacle in the box: the obstacle wall group has no samples.
    validation(run(&cht_cfg(ChtWall::Obstacle, 1.0), &[face]).unwrap_err());

    // A fluid solve that cannot reach its rate tolerance fails closed.
    let mut starved = base.clone();
    starved.max_fluid_iters = 1;
    let err = run(&starved, &[face]).unwrap_err();
    assert!(
        matches!(
            err,
            StudioError::ValidationFailure {
                target: FaultTarget::Cfd,
                ..
            }
        ),
        "{err:?}"
    );

    // A face the solid does not have fails in the solid solver.
    let err = run(&base, &[BoundaryFace::BarEnd(99)]).unwrap_err();
    assert!(
        matches!(
            err,
            StudioError::SolverFailure {
                target: FaultTarget::Multiphysics,
                ..
            }
        ),
        "{err:?}"
    );

    // One Picard iteration cannot measure a flux change, so it never converges.
    let mut once = base.clone();
    once.max_picard_iters = 1;
    let err = run(&once, &[face]).unwrap_err();
    assert!(err.to_string().contains("did not converge"), "{err}");
    validation(err);

    // The same problem converges when given enough iterations.
    assert!(run(&base, &[face]).unwrap().converged);
}
