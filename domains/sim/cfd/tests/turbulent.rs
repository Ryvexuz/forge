//! GAP2-08b: coupled eddy-viscosity Navier-Stokes on the MAC grid.
use std::path::PathBuf;

use cfd::{
    CfdConfig, CfdError, FlowBoundary, KEpsilonParams, MacCavity, TurbulenceModel, TurbulentFlow,
    TurbulentFlowConfig, rectangle_mask,
};

fn channel(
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

fn run_to(flow: &mut TurbulentFlow, t_end: f64) -> f64 {
    let mut t = 0.0;
    let mut peak_div = 0.0_f64;
    while t < t_end {
        let dt = 0.9 * flow.max_stable_dt();
        peak_div = peak_div.max(flow.step(dt).unwrap());
        t += dt;
    }
    peak_div
}

/// Max error of the u-column at face `i` against `u_max * 4 y (1 - y)`, relative to `u_max`.
fn parabola_error(flow: &TurbulentFlow, i: usize, u_max: f64) -> f64 {
    let (nx, ny, dy) = (flow.nx(), flow.ny(), flow.dy());
    (0..ny)
        .map(|j| {
            let y = (j as f64 + 0.5) * dy;
            let exact = u_max * 4.0 * y * (1.0 - y);
            (flow.u()[j * (nx + 1) + i] - exact).abs() / u_max
        })
        .fold(0.0, f64::max)
}

fn periodic_poiseuille(turbulence: TurbulenceModel) -> TurbulentFlow {
    // u = G / (2 nu) y (1 - y), u_max = G / (8 nu) = 1.
    let (nu, g) = (0.1, 0.8);
    let cfg = channel(
        4,
        16,
        1.0,
        nu,
        FlowBoundary::periodic_channel(),
        turbulence,
        [g, 0.0],
    );
    let mut flow = TurbulentFlow::new(cfg, vec![false; 64]).unwrap();
    // Slowest mode decays as exp(-pi^2 nu t); t = 12 leaves ~1e-5 of the transient.
    let peak_div = run_to(&mut flow, 12.0);
    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");
    flow
}

#[test]
fn laminar_periodic_poiseuille_matches_analytic_parabola() {
    let flow = periodic_poiseuille(TurbulenceModel::Laminar);
    assert!(flow.nu_t().iter().all(|&x| x == 0.0));
    let err = (0..flow.nx())
        .map(|i| parabola_error(&flow, i, 1.0))
        .fold(0.0, f64::max);
    eprintln!("periodic Poiseuille max rel err {err:e}");
    assert!(err < 0.01, "periodic Poiseuille max rel err {err}");
    let v_max = flow.v().iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    assert!(v_max < 1e-12, "spurious cross-flow {v_max:e}");
}

#[test]
fn k_epsilon_with_vanishing_eddy_viscosity_reduces_to_laminar_poiseuille() {
    let laminar = periodic_poiseuille(TurbulenceModel::Laminar);
    let params = KEpsilonParams {
        max_viscosity_ratio: 1e-9,
        ..KEpsilonParams::from_intensity(1.0, 0.05, 0.1)
    };
    let turbulent = periodic_poiseuille(TurbulenceModel::KEpsilon(params));
    let nu = 0.1;
    for &nu_t in turbulent.nu_t() {
        assert!(nu_t > 0.0 && nu_t <= 1e-9 * nu, "nu_t {nu_t:e}");
    }
    assert!(turbulent.k().iter().all(|&k| k > 0.0 && k.is_finite()));
    assert!(
        turbulent
            .epsilon()
            .iter()
            .all(|&e| e > 0.0 && e.is_finite())
    );
    let diff = laminar
        .u()
        .iter()
        .zip(turbulent.u())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    eprintln!("nu_t -> 0 vs laminar max |du| {diff:e}");
    assert!(
        diff < 1e-6,
        "nu_t -> 0 limit differs from laminar by {diff:e}"
    );
    let err = (0..turbulent.nx())
        .map(|i| parabola_error(&turbulent, i, 1.0))
        .fold(0.0, f64::max);
    assert!(err < 0.01, "nu_t -> 0 Poiseuille max rel err {err}");
}

#[test]
fn laminar_inflow_outflow_channel_keeps_poiseuille_profile_and_pressure_gradient() {
    let (nx, ny, lx, nu, u_max) = (32, 16, 4.0, 0.1, 1.0);
    let inflow = (0..ny)
        .map(|j| {
            let y = (j as f64 + 0.5) / ny as f64;
            u_max * 4.0 * y * (1.0 - y)
        })
        .collect();
    let cfg = channel(
        nx,
        ny,
        lx,
        nu,
        FlowBoundary::inflow_outflow(inflow),
        TurbulenceModel::Laminar,
        [0.0, 0.0],
    );
    let mut flow = TurbulentFlow::new(cfg, vec![false; nx * ny]).unwrap();
    let peak_div = run_to(&mut flow, 12.0);
    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");
    let err = parabola_error(&flow, nx, u_max);
    eprintln!("outflow profile max rel err {err:e}");
    assert!(err < 0.01, "outflow profile max rel err {err}");
    // Fully developed: dp/dx = -8 nu u_max / H^2, measured mid-channel.
    let (i0, i1) = (nx / 2 - 4, nx / 2 + 4);
    let mut grad = 0.0;
    for j in 0..ny {
        grad += (flow.p()[j * nx + i1] - flow.p()[j * nx + i0]) / ((i1 - i0) as f64 * flow.dx());
    }
    grad /= ny as f64;
    let exact = -8.0 * nu * u_max;
    let rel = (grad - exact).abs() / exact.abs();
    eprintln!("dp/dx {grad} exact {exact} rel err {rel:e}");
    assert!(rel < 0.02, "pressure gradient {grad} vs {exact}");
}

#[test]
fn laminar_cavity_re100_matches_mac_cavity_and_ghia() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CfdConfig::load_from_crate_dir(&dir).unwrap();
    let n = 32;
    let mut mac = MacCavity::new(n, n, 1.0, 1.0, 100.0, 1.0, cfg.max_grid).unwrap();
    let mut flow = TurbulentFlow::new(
        TurbulentFlowConfig {
            nx: n,
            ny: n,
            lx: 1.0,
            ly: 1.0,
            nu: 0.01,
            boundary: FlowBoundary::cavity(1.0),
            turbulence: TurbulenceModel::Laminar,
            body_force: [0.0, 0.0],
        },
        vec![false; n * n],
    )
    .unwrap();
    let dt = 0.005;
    let mut peak_div = 0.0_f64;
    for _ in 0..2500 {
        mac.step(dt, cfg.pressure_iters, cfg.sor_omega).unwrap();
        peak_div = peak_div.max(flow.step(dt).unwrap());
    }
    assert!(peak_div < 1e-10, "projection divergence {peak_div:e}");
    let diff = mac
        .u
        .iter()
        .chain(&mac.v)
        .zip(flow.u().iter().chain(flow.v()))
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    eprintln!("cavity max |u_turbulent - u_mac| {diff:e}, peak div {peak_div:e}");
    assert!(
        diff < 1e-8,
        "laminar limit differs from MacCavity by {diff:e}"
    );

    // Ghia, Ghia & Shin (1982) Re = 100 centerline subset (same as tests/cfd.rs),
    // sampled with MacCavity's interpolation on this solver's fields.
    let ghia_u = [
        (0.0000, 0.00000),
        (0.0547, -0.03717),
        (0.1016, -0.06434),
        (0.1719, -0.10150),
        (0.2813, -0.15662),
        (0.4531, -0.21090),
        (0.5000, -0.20581),
        (0.6172, -0.13641),
        (0.7344, 0.00332),
        (0.8516, 0.23151),
        (0.9531, 0.68717),
        (0.9688, 0.78871),
        (1.0000, 1.00000),
    ];
    let ghia_v = [
        (0.0000, 0.00000),
        (0.0625, 0.09233),
        (0.1563, 0.16077),
        (0.2344, 0.17527),
        (0.5000, 0.05454),
        (0.8047, -0.24533),
        (0.8594, -0.22445),
        (0.9063, -0.16914),
        (0.9453, -0.10313),
        (1.0000, 0.00000),
    ];
    let mut probe = MacCavity::new(n, n, 1.0, 1.0, 100.0, 1.0, cfg.max_grid).unwrap();
    probe.u = flow.u().to_vec();
    probe.v = flow.v().to_vec();
    let rms = |pts: &[(f64, f64)], f: &dyn Fn(f64) -> f64| {
        (pts.iter().map(|&(x, r)| (f(x) - r).powi(2)).sum::<f64>() / pts.len() as f64).sqrt()
    };
    let rms_u = rms(&ghia_u, &|y| probe.sample_u_vertical_centerline(y));
    let rms_v = rms(&ghia_v, &|x| probe.sample_v_horizontal_centerline(x));
    eprintln!("Ghia rms u {rms_u:e} v {rms_v:e}");
    assert!(rms_u < cfg.ghia_rms_tol && rms_v < cfg.ghia_rms_tol);
}

fn obstacle_flow(turbulence: TurbulenceModel, nu: f64) -> TurbulentFlow {
    let (nx, ny, lx) = (64, 16, 4.0);
    let inflow = vec![1.0; ny];
    let mask = rectangle_mask(nx, ny, lx, 1.0, [0.75, 1.0], [0.3, 0.7]);
    assert_eq!(mask.iter().filter(|&&s| s).count(), 4 * 6);
    let cfg = channel(
        nx,
        ny,
        lx,
        nu,
        FlowBoundary::inflow_outflow(inflow),
        turbulence,
        [0.0, 0.0],
    );
    TurbulentFlow::new(cfg, mask).unwrap()
}

fn assert_obstacle_faces_closed(flow: &TurbulentFlow) {
    let (nx, ny) = (flow.nx(), flow.ny());
    let mut checked = 0;
    for j in 0..ny {
        for i in 0..=nx {
            let touches = (i > 0 && flow.is_solid(i - 1, j)) || (i < nx && flow.is_solid(i, j));
            if touches {
                assert!(flow.u_face_blocked(i, j));
                assert_eq!(flow.u()[j * (nx + 1) + i], 0.0, "u face ({i}, {j})");
                checked += 1;
            }
        }
    }
    for j in 0..=ny {
        for i in 0..nx {
            let touches = (j > 0 && flow.is_solid(i, j - 1)) || (j < ny && flow.is_solid(i, j));
            if touches {
                assert!(flow.v_face_blocked(i, j));
                assert_eq!(flow.v()[j * nx + i], 0.0, "v face ({i}, {j})");
                checked += 1;
            }
        }
    }
    assert!(checked > 0);
}

fn max_bypass_speed(flow: &TurbulentFlow) -> f64 {
    // u on the face at the obstacle's x-center (x = 0.875 is a cell center, use
    // the downstream face of column 14), outside the obstacle rows.
    let nx = flow.nx();
    (0..flow.ny())
        .filter(|&j| !flow.is_solid(14, j))
        .map(|j| flow.u()[j * (nx + 1) + 14])
        .fold(0.0, f64::max)
}

#[test]
fn laminar_obstacle_projection_is_divergence_free() {
    let mut flow = obstacle_flow(TurbulenceModel::Laminar, 0.01);
    let mut peak_div = 0.0_f64;
    for _ in 0..300 {
        let dt = 0.9 * flow.max_stable_dt();
        let div = flow.step(dt).unwrap();
        assert!((div - flow.max_divergence()).abs() <= 1e-15);
        peak_div = peak_div.max(div);
        assert_obstacle_faces_closed(&flow);
    }
    eprintln!("laminar obstacle peak div {peak_div:e}");
    assert!(peak_div < 1e-6, "obstacle divergence {peak_div:e}");
    // Mass conservation forces acceleration through the 60%-open gap.
    let bypass = max_bypass_speed(&flow);
    assert!(bypass > 1.2, "bypass speed {bypass}");
}

#[test]
fn k_epsilon_obstacle_flow_has_positive_eddy_viscosity_and_zero_divergence() {
    let params = KEpsilonParams::from_intensity(1.0, 0.05, 0.07);
    let nu = 1e-4;
    let inflow_nu_t = params.c_mu * params.initial_k.powi(2) / params.initial_eps;
    let mut flow = obstacle_flow(TurbulenceModel::KEpsilon(params), nu);
    let mut peak_div = 0.0_f64;
    for _ in 0..300 {
        let dt = 0.9 * flow.max_stable_dt();
        peak_div = peak_div.max(flow.step(dt).unwrap());
        assert_obstacle_faces_closed(&flow);
        for c in 0..flow.nx() * flow.ny() {
            let (i, j) = (c % flow.nx(), c / flow.nx());
            let (k, eps, nu_t) = (flow.k()[c], flow.epsilon()[c], flow.nu_t()[c]);
            if flow.is_solid(i, j) {
                assert_eq!((k, eps, nu_t), (0.0, 0.0, 0.0));
            } else {
                // Positivity comes from the scheme, not from the underflow floors.
                assert!(k > params.k_floor && k.is_finite(), "k {k} at ({i}, {j})");
                assert!(
                    eps > params.eps_floor && eps.is_finite(),
                    "eps {eps} at ({i}, {j})"
                );
                assert!(nu_t > 0.0 && nu_t.is_finite(), "nu_t {nu_t} at ({i}, {j})");
            }
        }
    }
    let fluid = || (0..flow.nu_t().len()).filter(|&c| !flow.is_solid(c % flow.nx(), c / flow.nx()));
    let min_nu_t = fluid()
        .map(|c| flow.nu_t()[c])
        .fold(f64::INFINITY, f64::min);
    let max_nu_t = fluid().map(|c| flow.nu_t()[c]).fold(0.0, f64::max);
    eprintln!(
        "k-eps obstacle: peak div {peak_div:e}, nu_t in [{min_nu_t:e}, {max_nu_t:e}], inflow {inflow_nu_t:e}"
    );
    assert!(peak_div < 1e-6, "obstacle divergence {peak_div:e}");
    // Shear production around the obstacle raises nu_t above the inflow level.
    assert!(max_nu_t > 2.0 * inflow_nu_t, "max nu_t {max_nu_t:e}");
    assert!(max_bypass_speed(&flow) > 1.2);
}

#[test]
fn invalid_setups_and_unstable_steps_are_rejected_without_mutation() {
    let base = || {
        channel(
            8,
            8,
            1.0,
            0.01,
            FlowBoundary::cavity(1.0),
            TurbulenceModel::Laminar,
            [0.0, 0.0],
        )
    };
    assert_eq!(
        TurbulentFlow::new(base(), vec![false; 63]).unwrap_err(),
        CfdError::InvalidPhysics(
            "obstacle mask must have nx * ny cells and at least one fluid cell"
        )
    );
    assert_eq!(
        TurbulentFlow::new(TurbulentFlowConfig { nx: 3, ..base() }, vec![false; 24]).unwrap_err(),
        CfdError::InvalidGrid
    );
    // A full-height wall of solid cells cuts the inflow off from the outflow.
    let mut blocked = vec![false; 64];
    for j in 0..8 {
        blocked[j * 8 + 4] = true;
    }
    let open = TurbulentFlowConfig {
        boundary: FlowBoundary::inflow_outflow(vec![1.0; 8]),
        ..base()
    };
    assert_eq!(
        TurbulentFlow::new(open, blocked).unwrap_err(),
        CfdError::InvalidPhysics("fluid region with inflow has no outflow")
    );
    let bad_params = KEpsilonParams {
        sigma_k: 0.0,
        ..KEpsilonParams::default()
    };
    assert!(
        TurbulentFlow::new(
            TurbulentFlowConfig {
                turbulence: TurbulenceModel::KEpsilon(bad_params),
                ..base()
            },
            vec![false; 64]
        )
        .is_err()
    );

    let mut flow = TurbulentFlow::new(base(), vec![false; 64]).unwrap();
    let dt = flow.max_stable_dt();
    for bad in [1.01 * dt, 0.0, -dt, f64::NAN, f64::INFINITY] {
        assert_eq!(flow.step(bad), Err(CfdError::UnstableCfl));
    }
    assert!(flow.u().iter().chain(flow.v()).all(|&x| x == 0.0));
    assert!(flow.step(dt).is_ok());
}
