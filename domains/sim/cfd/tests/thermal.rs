//! GAP15-01: passive scalar / thermal advection-diffusion and wall heat flux.
use cfd::{
    CfdError, FlowBoundary, KEpsilonParams, ThermalBoundary, ThermalConfig, ThermalScalar,
    ThermalWallBc, ThermalWallLaw, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig,
    WallFunctionParams, WallTreatment, rectangle_mask,
};

fn flow_cfg(
    nx: usize,
    ny: usize,
    lx: f64,
    nu: f64,
    boundary: FlowBoundary,
    turbulence: TurbulenceModel,
    body_force: [f64; 2],
) -> TurbulentFlowConfig {
    TurbulentFlowConfig {
        nx,
        ny,
        lx,
        ly: 1.0,
        nu,
        boundary,
        turbulence,
        body_force,
    }
}

fn run_flow(flow: &mut TurbulentFlow, t_end: f64) {
    let mut t = 0.0;
    while t < t_end {
        let dt = 0.9 * flow.max_stable_dt();
        flow.step(dt).unwrap();
        t += dt;
    }
}

/// Closed box at rest: 4 x 16 cells on the unit square.
fn still_box(turbulence: TurbulenceModel, nu: f64) -> TurbulentFlow {
    let cfg = flow_cfg(
        4,
        16,
        1.0,
        nu,
        FlowBoundary::cavity(0.0),
        turbulence,
        [0.0, 0.0],
    );
    TurbulentFlow::new(cfg, vec![false; 64]).unwrap()
}

fn thermal(alpha: f64, rho_cp: f64, t0: f64, boundary: ThermalBoundary) -> ThermalConfig {
    ThermalConfig {
        diffusivity: alpha,
        pr_t: 0.85,
        rho_cp,
        initial_t: t0,
        boundary,
        source_w_m3: 0.0,
        use_wall_function: false,
    }
}

fn walls(bottom: ThermalWallBc, top: ThermalWallBc) -> ThermalBoundary {
    ThermalBoundary {
        bottom,
        top,
        ..ThermalBoundary::default()
    }
}

fn energy(th: &ThermalScalar, flow: &TurbulentFlow) -> f64 {
    let cell = flow.dx() * flow.dy() * th.config().rho_cp;
    let nx = flow.nx();
    th.temperature()
        .iter()
        .enumerate()
        .filter(|(c, _)| !flow.is_solid(c % nx, c / nx))
        .map(|(_, t)| t * cell)
        .sum()
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs().max(1e-300)
}

#[test]
fn pure_conduction_matches_linear_profile_and_flux() {
    let flow = still_box(TurbulenceModel::Laminar, 0.1);
    let bc = walls(
        ThermalWallBc::FixedTemperature(400.0),
        ThermalWallBc::FixedTemperature(300.0),
    );
    let (alpha, rho_cp) = (1.0, 1000.0);
    let mut th = ThermalScalar::new(&flow, thermal(alpha, rho_cp, 350.0, bc)).unwrap();
    let (iters, rate) = th.solve_steady(&flow, 200_000, 1e-10).unwrap();
    assert!(rate <= 1e-10, "not converged after {iters}: {rate:e}");
    let dy = flow.dy();
    for (c, &t) in th.temperature().iter().enumerate() {
        let y = ((c / 4) as f64 + 0.5) * dy;
        let exact = 400.0 - 100.0 * y;
        assert!((t - exact).abs() < 1e-8, "T({y}) = {t}, exact {exact}");
    }
    let k = rho_cp * alpha;
    let d = th.wall_heat_diagnostics(&flow);
    assert_eq!(d.samples.len(), 2 * 4 + 2 * 16);
    for s in &d.samples {
        let expected = if s.normal == [0.0, 1.0] {
            k * 100.0
        } else if s.normal == [0.0, -1.0] {
            -k * 100.0
        } else {
            0.0
        };
        assert!(
            (s.q_into_fluid_w_m2 - expected).abs() < 1e-5,
            "sample {s:?} expected {expected}"
        );
        assert_eq!(s.q_into_solid_w_m2, -s.q_into_fluid_w_m2);
        assert!((s.y_p - 0.5 * if s.normal[0] != 0.0 { 0.25 } else { dy }).abs() < 1e-15);
    }
    assert!(d.total_heat_into_fluid_w.abs() < 1e-5);
    assert_eq!(d.total_heat_into_solid_w, -d.total_heat_into_fluid_w);
    assert!(th.global_energy_balance(&flow).abs() < 1e-5);
    assert!(d.min_t_k > 300.0 && d.max_t_k < 400.0);
    assert!((d.mean_t_k - 350.0).abs() < 1e-8);
    assert_eq!(d.bulk_outflow_t_k, None);
    // Nusselt with the channel height and the cold wall as reference: q L / (k dT) = 1.
    let bottom = d.samples.iter().find(|s| s.normal == [0.0, 1.0]).unwrap();
    assert_eq!(bottom.t_wall_k, 400.0);
    let nu = bottom.nusselt(1.0, k, 300.0).unwrap();
    assert!((nu - 1.0).abs() < 1e-8, "Nu = {nu}");
}

#[test]
fn robin_series_resistance_matches_exact_flux() {
    let flow = still_box(TurbulenceModel::Laminar, 0.1);
    let (h, amb) = (2000.0, 500.0);
    let bc = walls(
        ThermalWallBc::Convective {
            h_w_m2_k: h,
            ambient_k: amb,
        },
        ThermalWallBc::FixedTemperature(300.0),
    );
    let (alpha, rho_cp) = (1.0, 1000.0);
    let k = alpha * rho_cp;
    let mut th = ThermalScalar::new(&flow, thermal(alpha, rho_cp, 400.0, bc)).unwrap();
    let (_, rate) = th.solve_steady(&flow, 200_000, 1e-10).unwrap();
    assert!(rate <= 1e-10);
    let q_exact = (amb - 300.0) / (1.0 / h + 1.0 / k);
    let y_p = 0.5 * flow.dy();
    let h_eff = 1.0 / (1.0 / h + y_p / k);
    let d = th.wall_heat_diagnostics(&flow);
    let bottoms: Vec<_> = d
        .samples
        .iter()
        .filter(|s| s.normal == [0.0, 1.0])
        .collect();
    assert_eq!(bottoms.len(), 4);
    for s in bottoms {
        assert!(
            rel(s.q_into_fluid_w_m2, q_exact) < 1e-9,
            "{s:?} vs {q_exact}"
        );
        assert!(rel(s.h_eff_w_m2_k, h_eff) < 1e-12);
        // Film law on the outer side and conduction on the inner side.
        assert!(rel(h * (amb - s.t_wall_k), q_exact) < 1e-9);
        assert!(rel(k / y_p * (s.t_wall_k - s.t_cell_k), q_exact) < 1e-9);
    }
    // h = 0 is adiabatic; negative h is rejected.
    let mut b = th.config().boundary.clone();
    b.bottom = ThermalWallBc::Convective {
        h_w_m2_k: 0.0,
        ambient_k: amb,
    };
    th.set_boundary(b).unwrap();
    let d = th.wall_heat_diagnostics(&flow);
    assert!(
        d.samples
            .iter()
            .filter(|s| s.normal == [0.0, 1.0])
            .all(|s| s.q_into_fluid_w_m2 == 0.0)
    );
}

fn periodic_channel() -> TurbulentFlow {
    let cfg = flow_cfg(
        4,
        16,
        1.0,
        0.1,
        FlowBoundary::periodic_channel(),
        TurbulenceModel::Laminar,
        [0.8, 0.0],
    );
    let mut flow = TurbulentFlow::new(cfg, vec![false; 64]).unwrap();
    run_flow(&mut flow, 2.0);
    assert!(flow.u().iter().any(|&u| u > 0.1));
    flow
}

#[test]
fn periodic_channel_energy_balance_with_heat_flux() {
    let flow = periodic_channel();
    let mut cfg = thermal(
        0.05,
        4.0,
        300.0,
        walls(
            ThermalWallBc::FixedHeatFlux {
                q_into_fluid_w_m2: 5.0,
            },
            ThermalWallBc::Adiabatic,
        ),
    );
    cfg.source_w_m3 = 1.0;
    let mut th = ThermalScalar::new(&flow, cfg).unwrap();
    for _ in 0..50 {
        let balance = th.global_energy_balance(&flow);
        assert!(rel(balance, 5.0 + 1.0) < 1e-12, "balance {balance}");
        let e0 = energy(&th, &flow);
        let dt = 0.9 * th.max_stable_dt(&flow);
        th.step(&flow, dt).unwrap();
        let de = (energy(&th, &flow) - e0) / dt;
        assert!(rel(de, balance) < 1e-8, "dE/dt {de} vs balance {balance}");
    }
    let d = th.wall_heat_diagnostics(&flow);
    assert!(rel(d.total_heat_into_fluid_w, 5.0) < 1e-12);
    assert!(rel(d.total_heat_into_solid_w, -5.0) < 1e-12);

    // Balanced flux and no source: energy is conserved and a steady state exists.
    let mut b = th.config().boundary.clone();
    b.top = ThermalWallBc::FixedHeatFlux {
        q_into_fluid_w_m2: -5.0,
    };
    th.set_boundary(b).unwrap();
    let mut cfg = th.config().clone();
    cfg.source_w_m3 = 0.0;
    let mut th2 = ThermalScalar::new(&flow, cfg).unwrap();
    let e0 = energy(&th2, &flow);
    let (_, rate) = th2.solve_steady(&flow, 400_000, 1e-9).unwrap();
    assert!(rate <= 1e-9);
    assert!(rel(energy(&th2, &flow), e0) < 1e-11);
    assert!(th2.global_energy_balance(&flow).abs() < 1e-9);
    let d = th2.wall_heat_diagnostics(&flow);
    assert!(d.total_heat_into_fluid_w.abs() < 1e-9);
    // Conduction carries q = 5 across: dT/dy = -q / k with k = rho_cp alpha = 0.2.
    let col: Vec<f64> = (0..16).map(|j| th2.temperature()[j * 4]).collect();
    for w in col.windows(2) {
        assert!(rel((w[0] - w[1]) / flow.dy(), 5.0 / 0.2) < 1e-6);
    }
    for s in &d.samples {
        assert_eq!(s.q_into_solid_w_m2, -s.q_into_fluid_w_m2);
    }
}

fn open_channel(solid: Option<([f64; 2], [f64; 2])>) -> TurbulentFlow {
    let (nx, ny, lx) = (16, 8, 4.0);
    let cfg = flow_cfg(
        nx,
        ny,
        lx,
        0.05,
        FlowBoundary::inflow_outflow(vec![1.0; ny]),
        TurbulenceModel::Laminar,
        [0.0, 0.0],
    );
    let mask = solid.map_or(vec![false; nx * ny], |(x, y)| {
        rectangle_mask(nx, ny, lx, 1.0, x, y)
    });
    let mut flow = TurbulentFlow::new(cfg, mask).unwrap();
    run_flow(&mut flow, 4.0);
    assert!(flow.max_divergence() < 1e-10);
    flow
}

#[test]
fn inflow_outflow_bulk_temperature_rise() {
    let flow = open_channel(None);
    let (q, rho_cp, t_in) = (10.0, 2.0, 300.0);
    let mut b = walls(
        ThermalWallBc::FixedHeatFlux {
            q_into_fluid_w_m2: q,
        },
        ThermalWallBc::Adiabatic,
    );
    b.inflow_t = Some(vec![t_in; 8]);
    let mut th = ThermalScalar::new(&flow, thermal(0.01, rho_cp, t_in, b)).unwrap();
    let (iters, rate) = th.solve_steady(&flow, 1_000_000, 1e-10).unwrap();
    assert!(rate <= 1e-10, "not converged after {iters}: {rate:e}");
    let d = th.wall_heat_diagnostics(&flow);
    let bulk = d.bulk_outflow_t_k.unwrap();
    // Volume flux Q = 1 per unit depth: rho c_p Q (T_bulk - T_in) = q lx.
    let rise = q * 4.0 / (rho_cp * 1.0);
    eprintln!("bulk outflow {bulk} (rise {rise}) after {iters} steps");
    assert!(
        rel(bulk - t_in, rise) < 1e-6,
        "bulk {bulk}, expected rise {rise}"
    );
    assert!(th.global_energy_balance(&flow).abs() < 1e-6 * q * 4.0);
    assert!(rel(d.total_heat_into_fluid_w, q * 4.0) < 1e-12);
    assert!(d.min_t_k >= t_in - 1e-9);
}

#[test]
fn obstacle_heated_wall_emits_samples_and_sign_convention() {
    let flow = open_channel(Some(([1.5, 2.0], [0.3, 0.7])));
    let (t_in, t_hot, rho_cp, alpha) = (300.0, 400.0, 3.0, 0.01);
    let b = ThermalBoundary {
        obstacle: ThermalWallBc::FixedTemperature(t_hot),
        inflow_t: Some(vec![t_in; 8]),
        ..ThermalBoundary::default()
    };
    let mut th = ThermalScalar::new(&flow, thermal(alpha, rho_cp, t_in, b)).unwrap();
    let (_, rate) = th.solve_steady(&flow, 1_000_000, 1e-10).unwrap();
    assert!(rate <= 1e-10);
    let d = th.wall_heat_diagnostics(&flow);
    let obstacle: Vec<_> = d
        .samples
        .iter()
        .filter(|s| {
            let (i, j) = s.cell;
            let si = i as isize - s.normal[0] as isize;
            let sj = j as isize - s.normal[1] as isize;
            (0..16).contains(&si) && (0..8).contains(&sj) && flow.is_solid(si as usize, sj as usize)
        })
        .collect();
    // The mask covers 2 x 4 cells: 2 * 2 + 2 * 4 faces.
    assert_eq!(obstacle.len(), 12);
    let mut heat = 0.0;
    for s in &obstacle {
        assert!(!flow.is_solid(s.cell.0, s.cell.1));
        // The sample sits on the face between the cell and the solid, normal into fluid.
        let xc = (s.cell.0 as f64 + 0.5) * flow.dx();
        let yc = (s.cell.1 as f64 + 0.5) * flow.dy();
        assert!((xc - s.x) * s.normal[0] + (yc - s.y) * s.normal[1] > 0.0);
        assert!(rel(s.y_p, (xc - s.x).abs() + (yc - s.y).abs()) < 1e-12);
        assert_eq!(s.t_wall_k, t_hot);
        assert!(s.q_into_fluid_w_m2 > 0.0, "{s:?}");
        assert_eq!(s.q_into_solid_w_m2, -s.q_into_fluid_w_m2);
        let nu = s.nusselt(0.5, rho_cp * alpha, t_in).unwrap();
        assert!(nu > 0.0 && nu.is_finite());
        heat += s.q_into_fluid_w_m2 * s.length;
    }
    // Every other wall is adiabatic.
    assert!(rel(d.total_heat_into_fluid_w, heat) < 1e-12);
    assert!(rel(d.total_heat_into_solid_w, -heat) < 1e-12);
    // Discrete maximum principle and the enthalpy balance of the outflow.
    assert!(d.min_t_k >= t_in - 1e-9 && d.max_t_k <= t_hot + 1e-9);
    let bulk = d.bulk_outflow_t_k.unwrap();
    assert!(bulk > t_in && bulk < t_hot);
    assert!(rel(rho_cp * (bulk - t_in), heat) < 1e-6, "{bulk} vs {heat}");
    assert!(th.global_energy_balance(&flow).abs() < 1e-6 * heat);
}

fn conduction_flux(flow: &TurbulentFlow, alpha: f64, pr_t: f64) -> f64 {
    let bc = walls(
        ThermalWallBc::FixedTemperature(400.0),
        ThermalWallBc::FixedTemperature(300.0),
    );
    let mut cfg = thermal(alpha, 1.0, 350.0, bc);
    cfg.pr_t = pr_t;
    let mut th = ThermalScalar::new(flow, cfg).unwrap();
    let (_, rate) = th.solve_steady(flow, 1_000_000, 1e-11).unwrap();
    assert!(rate <= 1e-11);
    let d = th.wall_heat_diagnostics(flow);
    d.samples
        .iter()
        .filter(|s| s.normal == [0.0, 1.0])
        .map(|s| s.q_into_fluid_w_m2)
        .sum::<f64>()
        / 4.0
}

#[test]
fn turbulent_prandtl_enhances_heat_transfer_vs_laminar() {
    let nu = 1e-3;
    let alpha = nu / 0.7;
    let turb = still_box(TurbulenceModel::KEpsilon(KEpsilonParams::default()), nu);
    let nu_t = turb.nu_t()[0];
    assert!(nu_t > 0.0 && turb.nu_t().iter().all(|&x| x == nu_t));
    let lam = still_box(TurbulenceModel::Laminar, nu);
    let q_lam = conduction_flux(&lam, alpha, 0.85);
    let q_turb = conduction_flux(&turb, alpha, 0.85);
    let q_turb_hi = conduction_flux(&turb, alpha, 1.7);
    // Uniform nu_t: k_eff = rho c_p (alpha + nu_t / Pr_t) and the profile stays linear.
    assert!(rel(q_lam, alpha * 100.0) < 1e-6, "{q_lam}");
    assert!(
        rel(q_turb, (alpha + nu_t / 0.85) * 100.0) < 1e-6,
        "{q_turb}"
    );
    assert!(rel(q_turb_hi, (alpha + nu_t / 1.7) * 100.0) < 1e-6);
    assert!(q_turb > q_turb_hi && q_turb_hi > q_lam);
}

#[test]
fn jayatilleke_wall_function_continuous_and_bounded() {
    let params = WallFunctionParams::default();
    for (pr, pr_t) in [(0.7, 0.85), (7.0, 0.85), (0.02, 0.9), (100.0, 0.85)] {
        let law = ThermalWallLaw::new(params, pr, pr_t).unwrap();
        let c = law.y_plus_t_crit;
        assert!(c.is_finite() && c > 0.0);
        let (lo, hi) = (law.t_plus(c * (1.0 - 1e-10)), law.t_plus(c * (1.0 + 1e-10)));
        assert!(
            (lo - hi).abs() < 1e-6 * lo.max(1.0),
            "jump at {c}: {lo} vs {hi}"
        );
        let mut prev = 0.0;
        for e in -30..=50 {
            let y = 10f64.powf(e as f64 / 10.0);
            let t = law.t_plus(y);
            assert!(
                t.is_finite() && t > 0.0 && t >= prev,
                "Pr {pr}: T+({y}) = {t}"
            );
            prev = t;
        }
    }
    // Pr = Pr_t: P = 0 and the switch is the velocity switch.
    let law = ThermalWallLaw::new(params, 0.85, 0.85).unwrap();
    assert_eq!(law.p, 0.0);
    assert!(rel(law.y_plus_t_crit, params.y_plus_crit().unwrap()) < 1e-12);
    assert!(ThermalWallLaw::new(params, -1.0, 0.85).is_err());

    // In the solver: log-layer cells use h = rho c_p u_tau_k / T+.
    let nu = 1e-5;
    let make = |wall_fn: bool| {
        let flow = still_box(TurbulenceModel::KEpsilon(KEpsilonParams::default()), nu)
            .with_wall_treatment(WallTreatment::LaunderSpalding(params))
            .unwrap();
        let bc = walls(
            ThermalWallBc::FixedTemperature(400.0),
            ThermalWallBc::FixedTemperature(300.0),
        );
        let mut cfg = ThermalConfig::from_prandtl(nu, 0.7, 350.0, bc).unwrap();
        cfg.rho_cp = 1000.0;
        cfg.use_wall_function = wall_fn;
        let th = ThermalScalar::new(&flow, cfg).unwrap();
        (flow, th)
    };
    let (flow, th) = make(true);
    let law = *th.wall_law().unwrap();
    assert!(rel(law.pr, 0.7) < 1e-12);
    let d = th.wall_heat_diagnostics(&flow);
    let k = flow.k()[0];
    let u_tau_k = params.c_mu.powf(0.25) * k.sqrt();
    for s in d.samples.iter().filter(|s| s.normal == [0.0, 1.0]) {
        let y_plus = u_tau_k * s.y_p / nu;
        assert!(y_plus > law.y_plus_t_crit, "y+ {y_plus}");
        let h = 1000.0 * u_tau_k / law.t_plus(y_plus);
        assert!(rel(s.h_eff_w_m2_k, h) < 1e-12);
        assert!(rel(s.q_into_fluid_w_m2, h * 50.0) < 1e-12);
    }
    let (flow2, th2) = make(false);
    assert!(th2.wall_law().is_none());
    let alpha_eff = nu / 0.7 + flow2.nu_t()[0] / 0.85;
    for s in th2.wall_heat_diagnostics(&flow2).samples.iter() {
        if s.normal == [0.0, 1.0] {
            assert!(rel(s.h_eff_w_m2_k, 1000.0 * alpha_eff / s.y_p) < 1e-12);
        }
    }
    // The wall-function solution stays bounded by the wall temperatures.
    let (flow, mut th) = make(true);
    for _ in 0..200 {
        let dt = 0.9 * th.max_stable_dt(&flow);
        th.step(&flow, dt).unwrap();
    }
    let d = th.wall_heat_diagnostics(&flow);
    assert!(d.min_t_k >= 300.0 && d.max_t_k <= 400.0);
}

#[test]
fn invalid_inputs_and_unstable_dt_fail_closed_unchanged() {
    let flow = still_box(TurbulenceModel::Laminar, 0.1);
    let good = thermal(
        1.0,
        1.0,
        300.0,
        walls(
            ThermalWallBc::FixedTemperature(400.0),
            ThermalWallBc::Adiabatic,
        ),
    );
    let bad = |f: &dyn Fn(&mut ThermalConfig)| {
        let mut cfg = good.clone();
        f(&mut cfg);
        ThermalScalar::new(&flow, cfg).unwrap_err()
    };
    for e in [
        bad(&|c| c.diffusivity = 0.0),
        bad(&|c| c.diffusivity = f64::NAN),
        bad(&|c| c.pr_t = -0.85),
        bad(&|c| c.pr_t = f64::INFINITY),
        bad(&|c| c.rho_cp = 0.0),
        bad(&|c| c.initial_t = f64::NAN),
        bad(&|c| c.source_w_m3 = f64::INFINITY),
        bad(&|c| {
            c.boundary.top = ThermalWallBc::Convective {
                h_w_m2_k: -1.0,
                ambient_k: 300.0,
            }
        }),
        bad(&|c| c.boundary.left = ThermalWallBc::FixedTemperature(f64::NAN)),
        bad(&|c| c.boundary.inflow_t = Some(vec![300.0; 3])),
    ] {
        assert!(matches!(e, CfdError::InvalidPhysics(_)), "{e:?}");
    }
    assert!(ThermalConfig::from_prandtl(0.0, 0.7, 300.0, ThermalBoundary::default()).is_err());
    assert!(
        ThermalConfig::from_prandtl(1e-3, f64::NAN, 300.0, ThermalBoundary::default()).is_err()
    );

    let mut th = ThermalScalar::new(&flow, good).unwrap();
    for _ in 0..5 {
        let dt = th.max_stable_dt(&flow);
        th.step(&flow, dt).unwrap();
    }
    let snapshot = th.temperature().to_vec();
    let dt_max = th.max_stable_dt(&flow);
    for dt in [1.01 * dt_max, 0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(th.step(&flow, dt), Err(CfdError::UnstableCfl), "dt {dt}");
        assert_eq!(th.temperature(), snapshot.as_slice());
    }
    // Mismatched flow grid.
    let other = TurbulentFlow::new(
        flow_cfg(
            5,
            16,
            1.0,
            0.1,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; 80],
    )
    .unwrap();
    assert_eq!(th.step(&other, 1e-6), Err(CfdError::InvalidGrid));
    assert_eq!(th.max_stable_dt(&other), 0.0);
    assert!(th.global_energy_balance(&other).is_nan());
    assert_eq!(
        th.solve_steady(&other, 10, 1e-6),
        Err(CfdError::InvalidGrid)
    );
    assert_eq!(th.temperature(), snapshot.as_slice());
    // Bad boundary or steady parameters leave the state and boundary untouched.
    let before = th.config().boundary.clone();
    let mut b = before.clone();
    b.bottom = ThermalWallBc::FixedHeatFlux {
        q_into_fluid_w_m2: f64::NAN,
    };
    assert!(th.set_boundary(b).is_err());
    assert_eq!(th.config().boundary, before);
    assert!(th.solve_steady(&flow, 0, 1e-6).is_err());
    assert!(th.solve_steady(&flow, 10, f64::NAN).is_err());
    assert_eq!(th.temperature(), snapshot.as_slice());
    // Nusselt guards.
    let s = th.wall_heat_diagnostics(&flow).samples[0];
    assert!(s.nusselt(0.0, 1.0, 300.0).is_err());
    assert!(s.nusselt(1.0, -1.0, 300.0).is_err());
    assert!(s.nusselt(1.0, 1.0, s.t_wall_k).is_err());
}
