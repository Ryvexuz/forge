//! GAP18-06: Boussinesq natural convection, obstacle aerodynamic force integration,
//! and flow-field diagnostics on the `TurbulentFlow` MAC grid.

use cfd::{
    BoussinesqConfig, BuoyantFlow, CfdError, FlowBoundary, KEpsilonParams, ThermalBoundary,
    ThermalConfig, ThermalScalar, ThermalWallBc, TurbulenceModel, TurbulentFlow,
    TurbulentFlowConfig, WallFunctionParams, WallTreatment, compute_flow_diagnostics,
    compute_obstacle_forces, rectangle_mask,
};

fn make_flow_cfg(
    grid: (usize, usize),
    size: (f64, f64),
    nu: f64,
    boundary: FlowBoundary,
    turbulence: TurbulenceModel,
    body_force: [f64; 2],
) -> TurbulentFlowConfig {
    let (nx, ny) = grid;
    let (lx, ly) = size;
    TurbulentFlowConfig {
        nx,
        ny,
        lx,
        ly,
        nu,
        boundary,
        turbulence,
        body_force,
    }
}

fn run_flow_to(flow: &mut TurbulentFlow, t_end: f64) -> f64 {
    let mut t = 0.0;
    let mut peak_div = 0.0_f64;
    while t < t_end {
        let dt = (0.9 * flow.max_stable_dt()).min(t_end - t);
        if dt <= 0.0 {
            break;
        }
        peak_div = peak_div.max(flow.step(dt).unwrap());
        t += dt;
    }
    peak_div
}

fn l2_norm(xs: &[f64]) -> f64 {
    xs.iter().map(|x| x * x).sum::<f64>().sqrt()
}

fn rel_err(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs().max(1e-300)
}

#[test]
fn isothermal_cavity_at_t_ref_stays_identically_at_rest() {
    let (nx, ny) = (12, 12);
    let t_ref = 300.0;
    let nu = 0.05;
    let pr = 0.71;
    let (buoyancy, alpha) =
        BoussinesqConfig::from_rayleigh(1_000.0, pr, nu, 1.0, 10.0, t_ref).unwrap();

    let flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (1.0, 1.0),
            nu,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();

    let boundary = ThermalBoundary {
        left: ThermalWallBc::FixedTemperature(t_ref),
        right: ThermalWallBc::FixedTemperature(t_ref),
        bottom: ThermalWallBc::Adiabatic,
        top: ThermalWallBc::Adiabatic,
        ..ThermalBoundary::default()
    };
    let thermal = ThermalScalar::new(
        &flow,
        ThermalConfig {
            diffusivity: alpha,
            pr_t: 0.85,
            rho_cp: 1.0,
            initial_t: t_ref,
            boundary,
            source_w_m3: 0.0,
            use_wall_function: false,
        },
    )
    .unwrap();

    let mut buoyant = BuoyantFlow::new(flow, thermal, buoyancy).unwrap();
    for _ in 0..100 {
        let dt = 0.9 * buoyant.max_stable_dt();
        assert!(dt.is_finite() && dt > 0.0);
        let max_div = buoyant.step(dt).unwrap();
        assert_eq!(max_div, 0.0);
        assert_eq!(l2_norm(buoyant.flow.u()), 0.0);
        assert_eq!(l2_norm(buoyant.flow.v()), 0.0);
        assert!(buoyant.thermal.temperature().iter().all(|&t| t == t_ref));
    }
}

#[test]
fn differentially_heated_cavity_ra1000_matches_de_vahl_davis_benchmark() {
    // Classic de Vahl Davis (1983) square cavity benchmark: Ra = 10^3, Pr = 0.71 -> Nu ≈ 1.118.
    // Choose alpha = 1.0 so thermal diffusion time L^2 / alpha = 1.0 and convergence is fast.
    let (nx, ny) = (24, 24);
    let (ra, pr, alpha, length, delta_t, t_ref) = (1_000.0, 0.71, 1.0, 1.0, 1.0, 300.0);
    let nu = pr * alpha;
    let t_hot = t_ref + 0.5 * delta_t;
    let t_cold = t_ref - 0.5 * delta_t;

    let (buoyancy, alpha_out) =
        BoussinesqConfig::from_rayleigh(ra, pr, nu, length, delta_t, t_ref).unwrap();
    assert!(rel_err(alpha_out, alpha) < 1e-14);

    let flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (length, length),
            nu,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();

    let boundary = ThermalBoundary {
        left: ThermalWallBc::FixedTemperature(t_hot),
        right: ThermalWallBc::FixedTemperature(t_cold),
        bottom: ThermalWallBc::Adiabatic,
        top: ThermalWallBc::Adiabatic,
        ..ThermalBoundary::default()
    };
    let thermal = ThermalScalar::new(
        &flow,
        ThermalConfig {
            diffusivity: alpha_out,
            pr_t: 0.85,
            rho_cp: 1.0,
            initial_t: t_ref,
            boundary,
            source_w_m3: 0.0,
            use_wall_function: false,
        },
    )
    .unwrap();

    let mut buoyant = BuoyantFlow::new(flow, thermal, buoyancy).unwrap();
    let mut t = 0.0;
    let mut peak_div = 0.0_f64;
    let mut steps = 0_usize;
    let t_end = 1.6;
    while t < t_end {
        let dt = 0.85 * buoyant.max_stable_dt();
        let div = buoyant.step(dt).unwrap();
        peak_div = peak_div.max(div);
        t += dt;
        steps += 1;
    }

    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");

    // Verify clockwise circulation:
    // - Hot left wall rises (v > 0 in left half at mid-height).
    // - Cold right wall sinks (v < 0 in right half at mid-height).
    // - Upper half moves right (u > 0 at mid-width, upper half).
    // - Lower half moves left (u < 0 at mid-width, lower half).
    let mid_j = ny / 2;
    let mid_i = nx / 2;
    let v_left_max = (0..nx / 2)
        .map(|i| buoyant.flow.v()[mid_j * nx + i])
        .fold(f64::NEG_INFINITY, f64::max);
    let v_right_min = (nx / 2..nx)
        .map(|i| buoyant.flow.v()[mid_j * nx + i])
        .fold(f64::INFINITY, f64::min);
    let u_top_max = (ny / 2..ny)
        .map(|j| buoyant.flow.u()[j * (nx + 1) + mid_i])
        .fold(f64::NEG_INFINITY, f64::max);
    let u_bot_min = (0..ny / 2)
        .map(|j| buoyant.flow.u()[j * (nx + 1) + mid_i])
        .fold(f64::INFINITY, f64::min);

    assert!(v_left_max > 0.5, "hot left wall should rise: {v_left_max}");
    assert!(
        v_right_min < -0.5,
        "cold right wall should sink: {v_right_min}"
    );
    assert!(u_top_max > 0.5, "top flow should move right: {u_top_max}");
    assert!(
        u_bot_min < -0.5,
        "bottom flow should move left: {u_bot_min}"
    );
    // Centrosymmetry of Boussinesq cavity: v_left_max ≈ -v_right_min, u_top_max ≈ -u_bot_min.
    assert!(
        rel_err(v_left_max, -v_right_min) < 1e-4,
        "vertical symmetry mismatch: {v_left_max} vs {v_right_min}"
    );
    assert!(
        rel_err(u_top_max, -u_bot_min) < 1e-4,
        "horizontal symmetry mismatch: {u_top_max} vs {u_bot_min}"
    );

    // Center vorticity is negative for clockwise circulation (omega = dv/dx - du/dy < 0).
    let diag = compute_flow_diagnostics(&buoyant.flow);
    let center_omega = 0.25
        * (diag.vorticity[(mid_j - 1) * nx + (mid_i - 1)]
            + diag.vorticity[(mid_j - 1) * nx + mid_i]
            + diag.vorticity[mid_j * nx + (mid_i - 1)]
            + diag.vorticity[mid_j * nx + mid_i]);
    assert!(
        center_omega < -1.0,
        "clockwise cavity must have negative center vorticity, got {center_omega}"
    );

    // Energy balance and de Vahl Davis Nusselt benchmark (Nu ≈ 1.118).
    let (nu_hot, nu_cold, nu_mean) = buoyant.wall_nusselt_summary().unwrap();
    eprintln!(
        "Ra=1e3 Pr=0.71 ({steps} steps, t={t:.3}): Nu_hot={nu_hot:.5}, Nu_cold={nu_cold:.5}, Nu_mean={nu_mean:.5}, peak_div={peak_div:e}"
    );
    assert!(
        rel_err(nu_hot, nu_cold) < 1e-3,
        "energy balance mismatch: Nu_hot={nu_hot} vs Nu_cold={nu_cold}"
    );
    assert!(
        (nu_mean - 0.5 * (nu_hot + nu_cold)).abs() < 1e-14,
        "nu_mean must be the average of nu_hot and nu_cold"
    );
    assert!(
        (1.05..1.20).contains(&nu_mean),
        "de Vahl Davis Ra=1e3 Nu_mean={nu_mean} outside (1.05, 1.20)"
    );
    // Thermal maximum principle: all fluid temperatures stay within [t_cold, t_hot].
    for &temp in buoyant.thermal.temperature() {
        assert!(
            temp >= t_cold - 1e-12 && temp <= t_hot + 1e-12,
            "temperature {temp} out of [{t_cold}, {t_hot}]"
        );
    }
}

#[test]
fn buoyant_flow_with_obstacle_keeps_solid_faces_blocked_and_divergence_free() {
    let (nx, ny) = (16, 16);
    let (buoyancy, alpha) =
        BoussinesqConfig::from_rayleigh(500.0, 0.71, 0.71, 1.0, 1.0, 300.0).unwrap();
    let mask = rectangle_mask(nx, ny, 1.0, 1.0, [0.375, 0.625], [0.375, 0.625]);
    assert_eq!(mask.iter().filter(|&&s| s).count(), 16);

    let flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (1.0, 1.0),
            0.71,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        mask,
    )
    .unwrap();
    let boundary = ThermalBoundary {
        left: ThermalWallBc::FixedTemperature(300.5),
        right: ThermalWallBc::FixedTemperature(299.5),
        bottom: ThermalWallBc::Adiabatic,
        top: ThermalWallBc::Adiabatic,
        obstacle: ThermalWallBc::Adiabatic,
        inflow_t: None,
    };
    let thermal = ThermalScalar::new(
        &flow,
        ThermalConfig {
            diffusivity: alpha,
            pr_t: 0.85,
            rho_cp: 1.0,
            initial_t: 300.0,
            boundary,
            source_w_m3: 0.0,
            use_wall_function: false,
        },
    )
    .unwrap();

    let mut buoyant = BuoyantFlow::new(flow, thermal, buoyancy).unwrap();
    for _ in 0..80 {
        let dt = 0.85 * buoyant.max_stable_dt();
        let div = buoyant.step(dt).unwrap();
        assert!(div < 1e-10, "div {div:e}");
    }
    // Every v-face touching a solid cell remains identically zero.
    for j in 0..=ny {
        for i in 0..nx {
            if buoyant.flow.v_face_blocked(i, j) {
                assert_eq!(buoyant.flow.v()[j * nx + i], 0.0);
            }
        }
    }
    // Fluid circulates around the obstacle.
    assert!(l2_norm(buoyant.flow.v()) > 1e-3);
}

#[test]
fn boussinesq_config_from_rayleigh_and_buoyant_flow_reject_invalid_inputs() {
    // BoussinesqConfig::validate guards.
    for bad in [
        BoussinesqConfig {
            gravity_m_s2: 0.0,
            beta_per_k: 1e-3,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: -9.81,
            beta_per_k: 1e-3,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: f64::NAN,
            beta_per_k: 1e-3,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: f64::INFINITY,
            beta_per_k: 1e-3,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: 0.0,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: -1e-3,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: f64::NAN,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: f64::INFINITY,
            t_ref_k: 300.0,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: 1e-3,
            t_ref_k: f64::NAN,
        },
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: 1e-3,
            t_ref_k: f64::NEG_INFINITY,
        },
        BoussinesqConfig {
            gravity_m_s2: 1e200,
            beta_per_k: 1e200,
            t_ref_k: 300.0,
        },
    ] {
        assert!(matches!(bad.validate(), Err(CfdError::InvalidPhysics(_))));
    }

    // Valid dimensionless t_ref_k = 0.0 or negative is accepted.
    assert!(
        BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: 1e-3,
            t_ref_k: 0.0,
        }
        .validate()
        .is_ok()
    );

    // from_rayleigh exact reconstruction and invalid parameter rejection.
    let (cfg, alpha) =
        BoussinesqConfig::from_rayleigh(1_000.0, 0.71, 0.02, 0.5, 5.0, 300.0).unwrap();
    let ra_check = cfg.gravity_m_s2 * cfg.beta_per_k * 5.0 * 0.5_f64.powi(3) / (0.02 * alpha);
    assert!(rel_err(ra_check, 1_000.0) < 1e-13);
    assert!(rel_err(0.02 / alpha, 0.71) < 1e-14);

    let invalid_rayleigh_cases = [
        (0.0, 0.71, 0.01, 1.0, 1.0, 300.0),
        (-100.0, 0.71, 0.01, 1.0, 1.0, 300.0),
        (f64::NAN, 0.71, 0.01, 1.0, 1.0, 300.0),
        (f64::INFINITY, 0.71, 0.01, 1.0, 1.0, 300.0),
        (1000.0, 0.0, 0.01, 1.0, 1.0, 300.0),
        (1000.0, -0.71, 0.01, 1.0, 1.0, 300.0),
        (1000.0, f64::NAN, 0.01, 1.0, 1.0, 300.0),
        (1000.0, 0.71, 0.0, 1.0, 1.0, 300.0),
        (1000.0, 0.71, -0.01, 1.0, 1.0, 300.0),
        (1000.0, 0.71, f64::INFINITY, 1.0, 1.0, 300.0),
        (1000.0, 0.71, 0.01, 0.0, 1.0, 300.0),
        (1000.0, 0.71, 0.01, -1.0, 1.0, 300.0),
        (1000.0, 0.71, 0.01, f64::NAN, 1.0, 300.0),
        (1000.0, 0.71, 0.01, 1.0, 0.0, 300.0),
        (1000.0, 0.71, 0.01, 1.0, -2.0, 300.0),
        (1000.0, 0.71, 0.01, 1.0, f64::INFINITY, 300.0),
        (1000.0, 0.71, 0.01, 1.0, 1.0, f64::NAN),
        (1000.0, 0.71, 0.01, 1.0, 1.0, f64::INFINITY),
    ];
    for (ra, pr, nu, l, dt, t_ref) in invalid_rayleigh_cases {
        assert!(
            matches!(
                BoussinesqConfig::from_rayleigh(ra, pr, nu, l, dt, t_ref),
                Err(CfdError::InvalidPhysics(_))
            ),
            "expected error for ({ra}, {pr}, {nu}, {l}, {dt}, {t_ref})"
        );
    }

    // Helper to build a simple flow + thermal pair.
    let make_flow = |nx: usize, ny: usize| {
        TurbulentFlow::new(
            make_flow_cfg(
                (nx, ny),
                (1.0, 1.0),
                0.05,
                FlowBoundary::cavity(0.0),
                TurbulenceModel::Laminar,
                [0.0, 0.0],
            ),
            vec![false; nx * ny],
        )
        .unwrap()
    };
    let make_thermal = |flow: &TurbulentFlow| {
        ThermalScalar::new(
            flow,
            ThermalConfig::from_prandtl(0.05, 0.71, 300.0, ThermalBoundary::default()).unwrap(),
        )
        .unwrap()
    };

    let good_buoyancy = BoussinesqConfig {
        gravity_m_s2: 9.81,
        beta_per_k: 1e-3,
        t_ref_k: 300.0,
    };

    // Rejects invalid BoussinesqConfig in BuoyantFlow::new.
    let f8x8 = make_flow(8, 8);
    let t8x8 = make_thermal(&f8x8);
    assert!(matches!(
        BuoyantFlow::new(
            f8x8,
            t8x8,
            BoussinesqConfig {
                gravity_m_s2: -1.0,
                ..good_buoyancy
            }
        ),
        Err(CfdError::InvalidPhysics(_))
    ));

    // Rejects different cell count (8x8 vs 6x8).
    let f8x8 = make_flow(8, 8);
    let f6x8 = make_flow(6, 8);
    let t6x8 = make_thermal(&f6x8);
    assert_eq!(
        BuoyantFlow::new(f8x8, t6x8, good_buoyancy).unwrap_err(),
        CfdError::InvalidGrid
    );

    // Rejects transposed dimensions with equal cell count (8x6 vs 6x8).
    let f8x6 = make_flow(8, 6);
    let f6x8 = make_flow(6, 8);
    let t6x8 = make_thermal(&f6x8);
    assert_eq!(
        BuoyantFlow::new(f8x6, t6x8, good_buoyancy).unwrap_err(),
        CfdError::InvalidGrid
    );

    // Rejects mismatched wall-law treatment between thermal and flow.
    let f_wf = TurbulentFlow::new(
        make_flow_cfg(
            (8, 8),
            (1.0, 1.0),
            1e-4,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::KEpsilon(KEpsilonParams::default()),
            [0.0, 0.0],
        ),
        vec![false; 64],
    )
    .unwrap()
    .with_wall_treatment(WallTreatment::LaunderSpalding(WallFunctionParams::default()))
    .unwrap();
    let mut t_wf_cfg =
        ThermalConfig::from_prandtl(1e-4, 0.71, 300.0, ThermalBoundary::default()).unwrap();
    t_wf_cfg.use_wall_function = true;
    let t_wf = ThermalScalar::new(&f_wf, t_wf_cfg).unwrap();
    let f_noslip = make_flow(8, 8);
    assert!(matches!(
        BuoyantFlow::new(f_noslip, t_wf, good_buoyancy),
        Err(CfdError::InvalidPhysics(_))
    ));

    // Rejects unstable/non-positive/non-finite dt in BuoyantFlow::step without mutating state,
    // and wall_nusselt_summary rejects adiabatic walls.
    let f8x8 = make_flow(8, 8);
    let t8x8 = make_thermal(&f8x8);
    let mut bf = BuoyantFlow::new(f8x8, t8x8, good_buoyancy).unwrap();
    assert!(matches!(
        bf.wall_nusselt_summary(),
        Err(CfdError::InvalidPhysics(_))
    ));
    let dt_max = bf.max_stable_dt();
    for bad_dt in [0.0, -dt_max, f64::NAN, f64::INFINITY, 1.5 * dt_max] {
        assert_eq!(bf.step(bad_dt), Err(CfdError::UnstableCfl));
        assert_eq!(l2_norm(bf.flow.u()), 0.0);
        assert_eq!(l2_norm(bf.flow.v()), 0.0);
    }
}

#[test]
fn couette_flow_diagnostics_match_exact_analytic_vorticity_ke_and_enstrophy() {
    // Periodic channel, top wall moving at U_lid, bottom wall stationary -> linear u(y) = U * y / H.
    let (nx, ny) = (8, 16);
    let (lx, ly, nu, u_lid) = (2.0, 1.0, 0.2, 1.5);
    let mut flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            nu,
            FlowBoundary {
                x: cfd::XBoundary::Periodic,
                lid_speed: u_lid,
            },
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();

    // Slowest mode decays as exp(-pi^2 * nu * t); at t = 12, exp(-23.7) ~ 5e-11.
    let peak_div = run_flow_to(&mut flow, 12.0);
    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");

    let diag = compute_flow_diagnostics(&flow);
    assert_eq!(diag.vorticity.len(), nx * ny);
    assert_eq!(diag.cell_speed.len(), nx * ny);

    let omega_exact = -u_lid / ly;
    let dy = flow.dy();
    for j in 0..ny {
        let y = (j as f64 + 0.5) * dy;
        let u_exact = u_lid * y / ly;
        for i in 0..nx {
            let c = j * nx + i;
            assert!(
                (diag.vorticity[c] - omega_exact).abs() < 1e-7,
                "Couette vorticity at ({i},{j}): got {}, exact {omega_exact}",
                diag.vorticity[c]
            );
            assert!(
                (diag.cell_speed[c] - u_exact).abs() < 1e-7,
                "Couette speed at ({i},{j}): got {}, exact {u_exact}",
                diag.cell_speed[c]
            );
        }
    }

    assert!(rel_err(diag.max_vorticity, omega_exact.abs()) < 1e-7);

    // Continuous KE = (1/6) * lx * ly * U^2; exact midpoint-sum KE accounts for O(dy^2) quadrature:
    // sum_{j=0}^{ny-1} ((j + 0.5) / ny)^2 / ny = (1/3) * (1 - 1 / (4 * ny^2)).
    let ke_continuous = (lx * ly * u_lid * u_lid) / 6.0;
    let ke_midpoint = ke_continuous * (1.0 - 0.25 / (ny as f64).powi(2));
    assert!(
        rel_err(diag.kinetic_energy_per_m, ke_midpoint) < 1e-7,
        "Couette KE {} vs exact midpoint {ke_midpoint}",
        diag.kinetic_energy_per_m
    );
    assert!(
        rel_err(diag.kinetic_energy_per_m, ke_continuous) < 5e-3,
        "Couette KE {} vs continuous {ke_continuous}",
        diag.kinetic_energy_per_m
    );

    // Enstrophy = 0.5 * omega^2 * lx * ly (exact for constant vorticity).
    let enstrophy_exact = 0.5 * omega_exact * omega_exact * lx * ly;
    assert!(
        rel_err(diag.enstrophy_per_m, enstrophy_exact) < 1e-7,
        "Couette enstrophy {} vs exact {enstrophy_exact}",
        diag.enstrophy_per_m
    );

    // Periodic mass flux conservation: inlet == outlet == 0.5 * U * H.
    let flux_exact = 0.5 * u_lid * ly;
    assert!(rel_err(diag.inlet_mass_flux, flux_exact) < 1e-7);
    assert!((diag.inlet_mass_flux - diag.outlet_mass_flux).abs() < 1e-12);
}

#[test]
fn poiseuille_flow_diagnostics_match_exact_analytic_vorticity_ke_and_enstrophy() {
    // Periodic channel driven by uniform body force f_x:
    // u(y) = A * y * (H - y), A = f_x / (2 nu), u_max = A * H^2 / 4,
    // omega(y) = -du/dy = A * (2 y - H).
    let (nx, ny) = (6, 20);
    let (lx, ly, nu, fx) = (1.5, 1.0, 0.2, 1.6);
    let a = fx / (2.0 * nu);
    let u_max = a * ly * ly / 4.0;

    let mut flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            nu,
            FlowBoundary::periodic_channel(),
            TurbulenceModel::Laminar,
            [fx, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();

    let peak_div = run_flow_to(&mut flow, 12.0);
    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");

    let diag = compute_flow_diagnostics(&flow);
    let dy = flow.dy();
    for j in 0..ny {
        let y = (j as f64 + 0.5) * dy;
        let omega_exact = a * (2.0 * y - ly);
        for i in 0..nx {
            let c = j * nx + i;
            assert!(
                (diag.vorticity[c] - omega_exact).abs() < 1e-6,
                "Poiseuille vorticity at ({i},{j}): got {}, exact {omega_exact}",
                diag.vorticity[c]
            );
        }
    }

    let max_omega_exact = a * (ly - dy);
    assert!(
        rel_err(diag.max_vorticity, max_omega_exact) < 1e-6,
        "max_vorticity {} vs {max_omega_exact}",
        diag.max_vorticity
    );

    // Continuous KE = (4/15) * lx * ly * u_max^2; continuous enstrophy = (1/6) * A^2 * lx * ly^3.
    let ke_exact = (4.0 / 15.0) * lx * ly * u_max * u_max;
    let enstrophy_exact = (a * a * lx * ly.powi(3)) / 6.0;
    assert!(
        rel_err(diag.kinetic_energy_per_m, ke_exact) < 1e-2,
        "Poiseuille KE {} vs analytic {ke_exact}",
        diag.kinetic_energy_per_m
    );
    assert!(
        rel_err(diag.enstrophy_per_m, enstrophy_exact) < 1e-2,
        "Poiseuille enstrophy {} vs analytic {enstrophy_exact}",
        diag.enstrophy_per_m
    );
    assert!((diag.inlet_mass_flux - diag.outlet_mass_flux).abs() < 1e-12);
}

#[test]
fn open_channel_inflow_outflow_conserves_mass_flux_within_1e_10() {
    let (nx, ny, lx, ly) = (24, 12, 4.0, 1.0);
    let u_in = 1.25;
    let inflow: Vec<f64> = (0..ny)
        .map(|j| {
            let y = (j as f64 + 0.5) / ny as f64;
            u_in * 6.0 * y * (1.0 - y)
        })
        .collect();
    let expected_flux: f64 = inflow.iter().map(|u| u * (ly / ny as f64)).sum();

    // Case 1: unobstructed channel.
    let mut open = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            0.05,
            FlowBoundary::inflow_outflow(inflow.clone()),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();
    let peak_div = run_flow_to(&mut open, 1.5);
    assert!(peak_div < 1e-10);
    let diag = compute_flow_diagnostics(&open);
    assert!(
        (diag.inlet_mass_flux - expected_flux).abs() < 1e-12,
        "inlet flux {} vs expected {expected_flux}",
        diag.inlet_mass_flux
    );
    assert!(
        (diag.inlet_mass_flux - diag.outlet_mass_flux).abs() < 1e-10,
        "mass flux mismatch: inlet {} vs outlet {}",
        diag.inlet_mass_flux,
        diag.outlet_mass_flux
    );

    // Case 2: open channel with an internal obstacle.
    let mask = rectangle_mask(nx, ny, lx, ly, [1.5, 2.0], [0.25, 0.75]);
    let mut with_obs = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            0.05,
            FlowBoundary::inflow_outflow(inflow),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        mask,
    )
    .unwrap();
    let peak_div_obs = run_flow_to(&mut with_obs, 1.0);
    assert!(peak_div_obs < 1e-10);
    let diag_obs = compute_flow_diagnostics(&with_obs);
    assert!(
        (diag_obs.inlet_mass_flux - diag_obs.outlet_mass_flux).abs() < 1e-10,
        "obstacle channel mass flux mismatch: inlet {} vs outlet {}",
        diag_obs.inlet_mass_flux,
        diag_obs.outlet_mass_flux
    );
    // Solid cells must report zero vorticity and zero cell speed.
    for j in 0..ny {
        for i in 0..nx {
            if with_obs.is_solid(i, j) {
                let c = j * nx + i;
                assert_eq!(diag_obs.vorticity[c], 0.0);
                assert_eq!(diag_obs.cell_speed[c], 0.0);
            }
        }
    }
}

#[test]
fn centered_square_obstacle_forces_are_symmetric_consistent_and_exact_perimeter() {
    // 40 x 20 grid on [0, 4] x [0, 2] -> dx = dy = 0.1.
    // Square obstacle covering [1.0, 1.4] x [0.8, 1.2] -> 4 x 4 solid cells centered at y = 1.0.
    // Exact side length = 0.4 m, exact wetted perimeter = 1.6 m.
    let (nx, ny) = (40, 20);
    let (lx, ly) = (4.0, 2.0);
    let side = 0.4;
    let mask = rectangle_mask(nx, ny, lx, ly, [1.0, 1.4], [0.8, 1.2]);
    assert_eq!(mask.iter().filter(|&&s| s).count(), 16);

    let u_ref = 1.0;
    let mut flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            0.05,
            FlowBoundary::inflow_outflow(vec![u_ref; ny]),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        mask,
    )
    .unwrap();

    for _ in 0..200 {
        let dt = 0.85 * flow.max_stable_dt();
        let div = flow.step(dt).unwrap();
        assert!(div < 1e-10);
    }

    let rho = 1.225;
    let forces = compute_obstacle_forces(&flow, rho, u_ref, side).unwrap();
    let q_inf = 0.5 * rho * u_ref * u_ref * side;

    assert!(
        forces.lift_force_n_per_m.abs() < 1e-10,
        "symmetric square obstacle must have ~0 lift, got {:e}",
        forces.lift_force_n_per_m
    );
    assert!(
        forces.cl.abs() < 1e-10,
        "symmetric square obstacle must have ~0 Cl, got {:e}",
        forces.cl
    );
    assert!(
        forces.drag_force_n_per_m > 0.0,
        "drag must be positive, got {}",
        forces.drag_force_n_per_m
    );
    assert!(forces.cd > 0.0, "Cd must be positive, got {}", forces.cd);
    assert!(
        forces.pressure_drag > 0.0 && forces.viscous_drag > 0.0,
        "expected positive pressure ({}) and viscous ({}) drag",
        forces.pressure_drag,
        forces.viscous_drag
    );
    assert_eq!(
        forces.drag_force_n_per_m,
        forces.pressure_drag + forces.viscous_drag
    );
    assert_eq!(
        forces.lift_force_n_per_m,
        forces.pressure_lift + forces.viscous_lift
    );
    assert!(rel_err(forces.cd, forces.drag_force_n_per_m / q_inf) < 1e-14);
    assert!((forces.cl - forces.lift_force_n_per_m / q_inf).abs() < 1e-14);
    assert!(
        (forces.wetted_perimeter_m - 4.0 * side).abs() < 1e-12,
        "wetted perimeter {} vs exact {}",
        forces.wetted_perimeter_m,
        4.0 * side
    );

    // Density scaling: doubling rho doubles all forces and leaves Cd, Cl, perimeter invariant.
    let forces_2rho = compute_obstacle_forces(&flow, 2.0 * rho, u_ref, side).unwrap();
    assert!(
        rel_err(
            forces_2rho.drag_force_n_per_m,
            2.0 * forces.drag_force_n_per_m
        ) < 1e-14
    );
    assert!(rel_err(forces_2rho.pressure_drag, 2.0 * forces.pressure_drag) < 1e-14);
    assert!(rel_err(forces_2rho.viscous_drag, 2.0 * forces.viscous_drag) < 1e-14);
    assert!(rel_err(forces_2rho.cd, forces.cd) < 1e-14);
    assert!((forces_2rho.cl - forces.cl).abs() < 1e-14);
    assert_eq!(forces_2rho.wetted_perimeter_m, forces.wetted_perimeter_m);

    // Open-channel mass conservation around the centered obstacle.
    let diag = compute_flow_diagnostics(&flow);
    assert!((diag.inlet_mass_flux - diag.outlet_mass_flux).abs() < 1e-10);
}

#[test]
fn obstacle_forces_with_turbulent_wall_function_remain_symmetric_and_positive_drag() {
    let (nx, ny) = (32, 16);
    let (lx, ly) = (4.0, 2.0);
    let side = 0.5;
    let mask = rectangle_mask(nx, ny, lx, ly, [1.0, 1.5], [0.75, 1.25]);
    assert_eq!(mask.iter().filter(|&&s| s).count(), 16);

    let params = KEpsilonParams::from_intensity(1.0, 0.05, 0.1);
    let mut flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (lx, ly),
            1e-3,
            FlowBoundary::inflow_outflow(vec![1.0; ny]),
            TurbulenceModel::KEpsilon(params),
            [0.0, 0.0],
        ),
        mask,
    )
    .unwrap()
    .with_wall_treatment(WallTreatment::LaunderSpalding(WallFunctionParams::default()))
    .unwrap();

    for _ in 0..80 {
        let dt = 0.85 * flow.max_stable_dt();
        let div = flow.step(dt).unwrap();
        assert!(div < 1e-8);
    }

    let forces = compute_obstacle_forces(&flow, 1.225, 1.0, side).unwrap();
    assert!(forces.lift_force_n_per_m.abs() < 1e-10);
    assert!(forces.cl.abs() < 1e-10);
    assert!(forces.drag_force_n_per_m > 0.0);
    assert!(forces.cd > 0.0);
    assert_eq!(
        forces.drag_force_n_per_m,
        forces.pressure_drag + forces.viscous_drag
    );
    assert!((forces.wetted_perimeter_m - 4.0 * side).abs() < 1e-12);
}

#[test]
fn compute_obstacle_forces_fails_closed_on_invalid_inputs_and_empty_mask() {
    let (nx, ny) = (16, 8);
    let mask = rectangle_mask(nx, ny, 2.0, 1.0, [0.75, 1.0], [0.25, 0.75]);
    let with_obs = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (2.0, 1.0),
            0.05,
            FlowBoundary::inflow_outflow(vec![1.0; ny]),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        mask,
    )
    .unwrap();

    for (rho, u_ref, l_ref) in [
        (0.0, 1.0, 0.5),
        (-1.2, 1.0, 0.5),
        (f64::NAN, 1.0, 0.5),
        (f64::INFINITY, 1.0, 0.5),
        (1.2, 0.0, 0.5),
        (1.2, -1.0, 0.5),
        (1.2, f64::NAN, 0.5),
        (1.2, f64::INFINITY, 0.5),
        (1.2, 1.0, 0.0),
        (1.2, 1.0, -0.5),
        (1.2, 1.0, f64::NAN),
        (1.2, 1.0, f64::INFINITY),
        (1.2, 1e200, 1.0),
    ] {
        assert!(
            matches!(
                compute_obstacle_forces(&with_obs, rho, u_ref, l_ref),
                Err(CfdError::InvalidPhysics(_))
            ),
            "expected failure for rho={rho}, u_ref={u_ref}, l_ref={l_ref}"
        );
    }

    // Empty obstacle mask (all fluid cells) must fail closed.
    let no_obs = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (2.0, 1.0),
            0.05,
            FlowBoundary::inflow_outflow(vec![1.0; ny]),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();
    assert!(matches!(
        compute_obstacle_forces(&no_obs, 1.225, 1.0, 0.5),
        Err(CfdError::InvalidPhysics(_))
    ));
}

#[test]
fn turbulent_flow_step_regression_is_deterministic_and_divergence_free() {
    let make = || {
        TurbulentFlow::new(
            make_flow_cfg(
                (16, 16),
                (1.0, 1.0),
                0.01,
                FlowBoundary::cavity(1.0),
                TurbulenceModel::Laminar,
                [0.0, 0.0],
            ),
            vec![false; 256],
        )
        .unwrap()
    };

    let mut a = make();
    let mut b = make();
    for _ in 0..150 {
        let dt = 0.85 * a.max_stable_dt();
        let div_a = a.step(dt).unwrap();
        let div_b = b.step(dt).unwrap();
        assert!(div_a < 1e-10, "divergence {div_a:e}");
        assert_eq!(div_a, div_b);
    }
    assert_eq!(a.u(), b.u());
    assert_eq!(a.v(), b.v());
    assert_eq!(a.p(), b.p());

    let diag = compute_flow_diagnostics(&a);
    assert!(diag.kinetic_energy_per_m > 0.0);
    assert!(diag.enstrophy_per_m > 0.0);
    assert!(diag.max_vorticity > 0.0);
    assert_eq!(diag.inlet_mass_flux, 0.0);
    assert_eq!(diag.outlet_mass_flux, 0.0);
}

#[test]
fn stably_stratified_top_hot_cavity_remains_quiescent_with_unit_nusselt() {
    // Heated from above (T_top > T_bottom) is hydrostatically stable -> pure 1D conduction, Nu = 1.
    let (nx, ny) = (8, 12);
    let (nu, pr, alpha, t_ref) = (0.71, 0.71, 1.0, 300.0);
    let (buoyancy, alpha_out) =
        BoussinesqConfig::from_rayleigh(1_000.0, pr, nu, 1.0, 1.0, t_ref).unwrap();
    assert!(rel_err(alpha_out, alpha) < 1e-14);

    let flow = TurbulentFlow::new(
        make_flow_cfg(
            (nx, ny),
            (1.0, 1.0),
            nu,
            FlowBoundary::cavity(0.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        ),
        vec![false; nx * ny],
    )
    .unwrap();
    let boundary = ThermalBoundary {
        bottom: ThermalWallBc::FixedTemperature(t_ref - 0.5),
        top: ThermalWallBc::FixedTemperature(t_ref + 0.5),
        left: ThermalWallBc::Adiabatic,
        right: ThermalWallBc::Adiabatic,
        ..ThermalBoundary::default()
    };
    let thermal = ThermalScalar::new(
        &flow,
        ThermalConfig {
            diffusivity: alpha_out,
            pr_t: 0.85,
            rho_cp: 1.0,
            initial_t: t_ref,
            boundary,
            source_w_m3: 0.0,
            use_wall_function: false,
        },
    )
    .unwrap();

    let mut buoyant = BuoyantFlow::new(flow, thermal, buoyancy).unwrap();
    let mut t = 0.0;
    while t < 1.5 {
        let dt = 0.85 * buoyant.max_stable_dt();
        let div = buoyant.step(dt).unwrap();
        assert!(div < 1e-10);
        t += dt;
    }

    assert!(l2_norm(buoyant.flow.u()) < 1e-10);
    assert!(l2_norm(buoyant.flow.v()) < 1e-10);
    let (nu_hot, nu_cold, nu_mean) = buoyant.wall_nusselt_summary().unwrap();
    assert!(rel_err(nu_hot, 1.0) < 1e-5, "nu_hot = {nu_hot}");
    assert!(rel_err(nu_cold, 1.0) < 1e-5, "nu_cold = {nu_cold}");
    assert!(rel_err(nu_mean, 1.0) < 1e-5, "nu_mean = {nu_mean}");
}

#[derive(Debug, PartialEq, Eq)]
struct BuoyantBitsSnapshot {
    u: Vec<u64>,
    v: Vec<u64>,
    p: Vec<u64>,
    k: Vec<u64>,
    eps: Vec<u64>,
    nu_t: Vec<u64>,
    temperature: Vec<u64>,
}

fn snapshot_buoyant_bits(buoyant: &BuoyantFlow) -> BuoyantBitsSnapshot {
    let to_bits = |slice: &[f64]| slice.iter().map(|x| x.to_bits()).collect();
    BuoyantBitsSnapshot {
        u: to_bits(buoyant.flow.u()),
        v: to_bits(buoyant.flow.v()),
        p: to_bits(buoyant.flow.p()),
        k: to_bits(buoyant.flow.k()),
        eps: to_bits(buoyant.flow.epsilon()),
        nu_t: to_bits(buoyant.flow.nu_t()),
        temperature: to_bits(buoyant.thermal.temperature()),
    }
}

#[test]
fn buoyant_step_rolls_back_laminar_state_on_post_flow_thermal_cfl_failure() {
    let build = || {
        let (nx, ny) = (8, 8);
        let (ra, pr, nu, length, delta_t, t_ref) = (1.0e5, 0.5, 0.5, 1.0, 10.0, 300.0);
        let (buoyancy, alpha) =
            BoussinesqConfig::from_rayleigh(ra, pr, nu, length, delta_t, t_ref).unwrap();
        let flow = TurbulentFlow::new(
            make_flow_cfg(
                (nx, ny),
                (length, length),
                nu,
                FlowBoundary::cavity(0.0),
                TurbulenceModel::Laminar,
                [0.0, 0.0],
            ),
            vec![false; nx * ny],
        )
        .unwrap();
        let boundary = ThermalBoundary {
            left: ThermalWallBc::FixedTemperature(t_ref + 0.5 * delta_t),
            right: ThermalWallBc::FixedTemperature(t_ref - 0.5 * delta_t),
            bottom: ThermalWallBc::Adiabatic,
            top: ThermalWallBc::Adiabatic,
            ..ThermalBoundary::default()
        };
        let thermal = ThermalScalar::new(
            &flow,
            ThermalConfig {
                diffusivity: alpha,
                pr_t: 0.85,
                rho_cp: 1.0,
                initial_t: t_ref,
                boundary,
                source_w_m3: 0.0,
                use_wall_function: false,
            },
        )
        .unwrap();
        BuoyantFlow::new(flow, thermal, buoyancy).unwrap()
    };

    let mut buoyant = build();
    let mut twin = build();

    // Advance a few valid steps so u, v, p, and temperature are all non-trivial before rejection.
    for _ in 0..3 {
        let dt_warm = 0.5 * buoyant.max_stable_dt();
        buoyant.step(dt_warm).unwrap();
        twin.step(dt_warm).unwrap();
    }
    assert!(l2_norm(buoyant.flow.u()) > 0.0);
    assert!(l2_norm(buoyant.flow.v()) > 0.0);
    assert!(l2_norm(buoyant.flow.p()) > 0.0);
    assert!(
        buoyant
            .thermal
            .temperature()
            .iter()
            .any(|&t| (t - 300.0).abs() > 1e-6)
    );

    let dt_flow = buoyant.flow.max_stable_dt();
    let dt_thermal_pre = buoyant.thermal.max_stable_dt(&buoyant.flow);
    let dt_reject = 0.99 * dt_flow.min(dt_thermal_pre);
    // Strictly below both the flow stability limit and the pre-flow thermal limit, so the flow
    // step itself succeeds and rejection happens specifically in the post-flow thermal step.
    assert!(dt_reject < dt_flow);
    assert!(dt_reject < dt_thermal_pre);

    let before = snapshot_buoyant_bits(&buoyant);
    assert_eq!(buoyant.step(dt_reject), Err(CfdError::UnstableCfl));
    let after = snapshot_buoyant_bits(&buoyant);
    assert_eq!(
        after, before,
        "rejected BuoyantFlow::step must leave flow and temperature bit-for-bit unchanged"
    );

    // Subsequent valid step must match an untouched twin bit-for-bit.
    let dt_safe = 0.5 * buoyant.max_stable_dt();
    assert_eq!(
        buoyant.step(dt_safe).unwrap().to_bits(),
        twin.step(dt_safe).unwrap().to_bits()
    );
    assert_eq!(
        snapshot_buoyant_bits(&buoyant),
        snapshot_buoyant_bits(&twin)
    );
}

#[test]
fn buoyant_step_rolls_back_turbulent_wall_law_state_on_post_flow_thermal_cfl_failure() {
    let build = || {
        let (nx, ny) = (8, 8);
        let nu = 1.0e-2;
        let pr = 0.25;
        let alpha = nu / pr;
        let t_ref = 300.0;
        let buoyancy = BoussinesqConfig {
            gravity_m_s2: 9.81,
            beta_per_k: 1.0e-4,
            t_ref_k: t_ref,
        };
        // Start with initial_eps above the near-wall equilibrium value so advance_k_epsilon
        // lowers wall-adjacent epsilon and raises eddy viscosity nu_t during the flow step,
        // tightening the post-flow thermal stability limit even for dt < buoyant.max_stable_dt().
        let ke = KEpsilonParams {
            initial_k: 1.0,
            initial_eps: 40.0,
            ..KEpsilonParams::default()
        };
        let flow = TurbulentFlow::new(
            make_flow_cfg(
                (nx, ny),
                (1.0, 1.0),
                nu,
                FlowBoundary::cavity(0.05),
                TurbulenceModel::KEpsilon(ke),
                [0.0, 0.0],
            ),
            vec![false; nx * ny],
        )
        .unwrap()
        .with_wall_treatment(WallTreatment::LaunderSpalding(WallFunctionParams::default()))
        .unwrap();
        let boundary = ThermalBoundary {
            left: ThermalWallBc::FixedTemperature(t_ref + 2.0),
            right: ThermalWallBc::FixedTemperature(t_ref - 2.0),
            bottom: ThermalWallBc::Adiabatic,
            top: ThermalWallBc::Adiabatic,
            ..ThermalBoundary::default()
        };
        let thermal = ThermalScalar::new(
            &flow,
            ThermalConfig {
                diffusivity: alpha,
                pr_t: 0.85,
                rho_cp: 1.0,
                initial_t: t_ref,
                boundary,
                source_w_m3: 0.0,
                use_wall_function: true,
            },
        )
        .unwrap();
        BuoyantFlow::new(flow, thermal, buoyancy).unwrap()
    };

    let mut buoyant = build();
    let mut twin = build();

    // Even a step strictly below max_stable_dt() (hence below dt_flow, dt_thermal_pre, and
    // dt_coupled) fails in the post-flow thermal check once the flow step updates u, v, p, k,
    // eps, and nu_t.
    let dt_coupled = buoyant.max_stable_dt();
    let dt_flow = buoyant.flow.max_stable_dt();
    let dt_thermal_pre = buoyant.thermal.max_stable_dt(&buoyant.flow);
    let dt_reject = 0.95 * dt_coupled;
    assert!(dt_reject < dt_coupled);
    assert!(dt_reject < dt_flow);
    assert!(dt_reject < dt_thermal_pre);

    let before = snapshot_buoyant_bits(&buoyant);
    assert_eq!(buoyant.step(dt_reject), Err(CfdError::UnstableCfl));
    let after = snapshot_buoyant_bits(&buoyant);
    assert_eq!(
        after, before,
        "rejected turbulent BuoyantFlow::step must leave u, v, p, k, eps, nu_t, and T bit-for-bit unchanged"
    );

    // Advance both with a smaller valid step so u, v, p, k, eps, nu_t, and T all evolve, and
    // confirm bit-for-bit parity with the untouched twin.
    let dt_safe = 0.25 * buoyant.max_stable_dt();
    assert_eq!(
        buoyant.step(dt_safe).unwrap().to_bits(),
        twin.step(dt_safe).unwrap().to_bits()
    );
    assert!(l2_norm(buoyant.flow.u()) > 0.0);
    assert!(l2_norm(buoyant.flow.v()) > 0.0);
    assert!(l2_norm(buoyant.flow.p()) > 0.0);
    assert!(l2_norm(buoyant.flow.k()) > 0.0);
    assert!(l2_norm(buoyant.flow.epsilon()) > 0.0);
    assert!(l2_norm(buoyant.flow.nu_t()) > 0.0);
    assert!(
        buoyant
            .thermal
            .temperature()
            .iter()
            .any(|&t| (t - 300.0).abs() > 1e-6)
    );
    assert_eq!(
        snapshot_buoyant_bits(&buoyant),
        snapshot_buoyant_bits(&twin)
    );
}
