//! GAP12-01: Launder–Spalding log-law wall function and `y+` diagnostics.
use cfd::{
    CfdError, FlowBoundary, KEpsilonParams, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig,
    WallFunctionParams, WallPointInput, WallTreatment, XBoundary, rectangle_mask,
};

fn params() -> WallFunctionParams {
    WallFunctionParams::default()
}

/// `k` that gives `y+_k = y_plus` at distance `y_p`.
fn k_for(p: &WallFunctionParams, y_plus: f64, y_p: f64, nu: f64) -> f64 {
    (y_plus * nu / (y_p * p.c_mu.powf(0.25))).powi(2)
}

#[test]
fn y_plus_crit_is_the_sublayer_log_law_crossing() {
    let p = params();
    assert_eq!((p.kappa, p.e_wall, p.c_mu), (0.41, 9.793, 0.09));
    let y = p.y_plus_crit().unwrap();
    let residual = y - (p.e_wall * y).ln() / p.kappa;
    eprintln!("y+_crit {y:.10} residual {residual:e}");
    assert!(residual.abs() < 1e-12, "residual {residual:e}");
    assert!((y - 11.5279).abs() < 1e-3, "y+_crit {y}");
    // Not the commonly hardcoded 11.225 (which belongs to kappa = 0.4187).
    assert!((y - 11.225).abs() > 0.2);
    // Larger root: the line crosses the log law from below.
    assert!(y > 1.0 / p.kappa);
    let other = WallFunctionParams { kappa: 0.4187, ..p };
    let y2 = other.y_plus_crit().unwrap();
    assert!((y2 - 11.225).abs() < 0.01, "kappa 0.4187 gives {y2}");
}

#[test]
fn invalid_wall_function_parameters_are_rejected() {
    let p = params();
    assert!(p.validate().is_ok());
    let bad = [
        WallFunctionParams { kappa: 0.0, ..p },
        WallFunctionParams { kappa: -0.41, ..p },
        WallFunctionParams {
            kappa: f64::NAN,
            ..p
        },
        WallFunctionParams {
            e_wall: f64::INFINITY,
            ..p
        },
        WallFunctionParams { e_wall: -1.0, ..p },
        WallFunctionParams { c_mu: 0.0, ..p },
        WallFunctionParams {
            c_mu: f64::NAN,
            ..p
        },
        // e_wall <= e * kappa: no crossing above y+ = 1 / kappa.
        WallFunctionParams { e_wall: 1.0, ..p },
        WallFunctionParams {
            e_wall: std::f64::consts::E * p.kappa,
            ..p
        },
    ];
    for b in bad {
        assert!(b.validate().is_err(), "{b:?}");
        assert!(b.y_plus_crit().is_err(), "{b:?}");
        let input = WallPointInput {
            u_rel: 1.0,
            y_p: 0.1,
            k: 0.01,
            nu: 1e-5,
        };
        assert!(b.evaluate(&input).is_err());
        let flow = small_flow(TurbulenceModel::Laminar);
        assert!(matches!(
            flow.with_wall_treatment(WallTreatment::LaunderSpalding(b)),
            Err(CfdError::InvalidPhysics(_))
        ));
    }
    // Just above the threshold is accepted.
    let edge = WallFunctionParams {
        e_wall: std::f64::consts::E * p.kappa * (1.0 + 1e-6),
        ..p
    };
    assert!(edge.y_plus_crit().is_ok());
}

#[test]
fn wall_shear_is_c0_continuous_across_y_plus_crit() {
    let p = params();
    let crit = p.y_plus_crit().unwrap();
    let (nu, y_p, u_rel) = (1e-3, 0.01, 0.5);
    let at = |y_plus: f64| {
        p.evaluate(&WallPointInput {
            u_rel,
            y_p,
            k: k_for(&p, y_plus, y_p, nu),
            nu,
        })
        .unwrap()
    };
    let below = at(crit * (1.0 - 1e-13));
    let above = at(crit * (1.0 + 1e-13));
    assert!(!below.log_layer && above.log_layer);
    let laminar = nu * u_rel / y_p;
    eprintln!(
        "tau below {:e} above {:e} laminar {laminar:e}",
        below.tau_w, above.tau_w
    );
    assert!((below.tau_w - above.tau_w).abs() < 1e-10);
    assert!((below.nu_wall_eff - above.nu_wall_eff).abs() < 1e-10);
    assert!((below.u_plus - above.u_plus).abs() < 1e-10);
    assert!((above.tau_w - laminar).abs() < 1e-10);
    // A hardcoded 11.225 switch would jump by a visible amount.
    let k_old = k_for(&p, 11.225, y_p, nu);
    let log_at_old = p.evaluate_log_reference(u_rel, y_p, k_old, nu);
    assert!((log_at_old - laminar).abs() > 1e-4 * laminar);
}

/// Helper trait: log-law stress without the sublayer switch, for the discontinuity check.
trait LogReference {
    fn evaluate_log_reference(&self, u_rel: f64, y_p: f64, k: f64, nu: f64) -> f64;
}

impl LogReference for WallFunctionParams {
    fn evaluate_log_reference(&self, u_rel: f64, y_p: f64, k: f64, nu: f64) -> f64 {
        let u_tau_k = self.c_mu.powf(0.25) * k.sqrt();
        let y_plus = u_tau_k * y_p / nu;
        u_tau_k * u_rel * self.kappa / (self.e_wall * y_plus).ln()
    }
}

#[test]
fn edge_cases_zero_velocity_zero_k_sign_and_invalid_inputs() {
    let p = params();
    let crit = p.y_plus_crit().unwrap();
    let (nu, y_p) = (1e-5, 0.05);
    for y_plus in [0.5 * crit, 5.0 * crit] {
        let k = k_for(&p, y_plus, y_p, nu);
        let zero = p
            .evaluate(&WallPointInput {
                u_rel: 0.0,
                y_p,
                k,
                nu,
            })
            .unwrap();
        assert_eq!(zero.tau_w, 0.0);
        assert_eq!(zero.u_tau, 0.0);
        assert_eq!(zero.y_plus_tau, 0.0);
        assert_eq!(zero.p_k_wall, 0.0);
        assert!(zero.nu_wall_eff.is_finite() && zero.nu_wall_eff >= nu);
        assert!((zero.y_plus_k - y_plus).abs() < 1e-9 * y_plus);
        for u in [0.3, 2.0, 1e-8] {
            let pos = p
                .evaluate(&WallPointInput {
                    u_rel: u,
                    y_p,
                    k,
                    nu,
                })
                .unwrap();
            let neg = p
                .evaluate(&WallPointInput {
                    u_rel: -u,
                    y_p,
                    k,
                    nu,
                })
                .unwrap();
            assert!(pos.tau_w > 0.0);
            assert_eq!(pos.tau_w, -neg.tau_w);
            assert_eq!(pos.nu_wall_eff, neg.nu_wall_eff);
            assert_eq!(pos.u_tau, neg.u_tau);
            assert_eq!(pos.p_k_wall, neg.p_k_wall);
            assert_eq!(pos.nu_wall_eff, zero.nu_wall_eff);
        }
    }
    // k = 0: no turbulent velocity scale, pure viscous sublayer.
    let r = p
        .evaluate(&WallPointInput {
            u_rel: 2.0,
            y_p,
            k: 0.0,
            nu,
        })
        .unwrap();
    assert!(!r.log_layer);
    assert_eq!(
        (r.u_tau_k, r.y_plus_k, r.u_plus, r.p_k_wall, r.eps_wall),
        (0.0, 0.0, 0.0, 0.0, 0.0)
    );
    assert_eq!(r.nu_wall_eff, nu);
    assert!((r.tau_w - nu * 2.0 / y_p).abs() < 1e-18);
    assert!((r.y_plus_tau - r.u_tau * y_p / nu).abs() < 1e-12);
    let ok = WallPointInput {
        u_rel: 1.0,
        y_p,
        k: 0.01,
        nu,
    };
    for bad in [
        WallPointInput {
            u_rel: f64::NAN,
            ..ok
        },
        WallPointInput {
            u_rel: f64::INFINITY,
            ..ok
        },
        WallPointInput { y_p: 0.0, ..ok },
        WallPointInput { y_p: -1.0, ..ok },
        WallPointInput { k: -1e-12, ..ok },
        WallPointInput { k: f64::NAN, ..ok },
        WallPointInput { nu: 0.0, ..ok },
        WallPointInput {
            nu: f64::INFINITY,
            ..ok
        },
    ] {
        assert!(p.evaluate(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn log_law_equilibrium_production_equals_wall_dissipation() {
    let p = params();
    let (nu, y_p) = (1e-5, 0.02);
    for k in [1e-3, 0.05, 2.0] {
        let u_tau_k = p.c_mu.powf(0.25) * f64::sqrt(k);
        let y_plus = u_tau_k * y_p / nu;
        let u_plus = (p.e_wall * y_plus).ln() / p.kappa;
        let r = p
            .evaluate(&WallPointInput {
                u_rel: u_tau_k * u_plus,
                y_p,
                k,
                nu,
            })
            .unwrap();
        assert!(r.log_layer, "y+ {y_plus}");
        let eps = p.c_mu.powf(0.75) * k.powf(1.5) / (p.kappa * y_p);
        let rel = |a: f64, b: f64| (a - b).abs() / b.abs();
        assert!(rel(r.u_tau_k, u_tau_k) < 1e-14);
        assert!(rel(r.u_plus, u_plus) < 1e-14);
        assert!(rel(r.tau_w, u_tau_k * u_tau_k) < 1e-12);
        assert!(rel(r.u_tau, u_tau_k) < 1e-12);
        assert!(rel(r.y_plus_tau, r.y_plus_k) < 1e-12);
        assert!(rel(r.eps_wall, eps) < 1e-12);
        assert!(
            rel(r.p_k_wall, r.eps_wall) < 1e-12,
            "P {} eps {}",
            r.p_k_wall,
            r.eps_wall
        );
        assert!(rel(r.nu_wall_eff, r.tau_w * y_p / r.u_tau_k / u_plus) < 1e-12);
        assert!(r.nu_wall_eff > nu);
    }
}

fn config(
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

fn small_flow(turbulence: TurbulenceModel) -> TurbulentFlow {
    let cfg = config(
        8,
        8,
        1.0,
        0.01,
        FlowBoundary::cavity(1.0),
        turbulence,
        [0.0, 0.0],
    );
    TurbulentFlow::new(cfg, vec![false; 64]).unwrap()
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

#[test]
fn no_slip_is_default_and_wall_treatment_round_trips() {
    let flow = small_flow(TurbulenceModel::Laminar);
    assert_eq!(flow.wall_treatment(), &WallTreatment::NoSlip);
    assert_eq!(WallTreatment::default(), WallTreatment::NoSlip);
    let ls = WallTreatment::LaunderSpalding(params());
    let flow = flow.with_wall_treatment(ls).unwrap();
    assert_eq!(flow.wall_treatment(), &ls);
    let d = flow.wall_diagnostics();
    assert_eq!(d.treatment, ls);
    assert!((d.y_plus_crit - params().y_plus_crit().unwrap()).abs() < 1e-15);
    // Cavity: 7 active u faces x 2 horizontal walls + 7 active v faces x 2 side walls.
    assert_eq!(d.samples.len(), 4 * 7);
    let flow = flow.with_wall_treatment(WallTreatment::NoSlip).unwrap();
    assert_eq!(flow.wall_treatment(), &WallTreatment::NoSlip);
}

#[test]
fn low_re_poiseuille_matches_no_slip() {
    // u_max = G / (8 nu) = 1. Laminar: k = 0, so the wall function is the sublayer.
    let (nu, g) = (0.1, 0.8);
    let make = |turbulence, wall| {
        let cfg = config(
            4,
            16,
            1.0,
            nu,
            FlowBoundary::periodic_channel(),
            turbulence,
            [g, 0.0],
        );
        TurbulentFlow::new(cfg, vec![false; 64])
            .unwrap()
            .with_wall_treatment(wall)
            .unwrap()
    };
    let ls = WallTreatment::LaunderSpalding(params());
    let mut a = make(TurbulenceModel::Laminar, WallTreatment::NoSlip);
    let mut b = make(TurbulenceModel::Laminar, ls);
    let mut t = 0.0;
    while t < 12.0 {
        let dt = 0.9 * a.max_stable_dt();
        assert_eq!(dt, 0.9 * b.max_stable_dt());
        a.step(dt).unwrap();
        b.step(dt).unwrap();
        t += dt;
    }
    let diff = max_abs_diff(a.u(), b.u()).max(max_abs_diff(a.v(), b.v()));
    eprintln!("laminar Poiseuille NoSlip vs Launder-Spalding max |du| {diff:e}");
    assert!(diff < 1e-12, "parity {diff:e}");
    let (nx, ny) = (b.nx(), b.ny());
    for j in 0..ny {
        let y = (j as f64 + 0.5) / ny as f64;
        let exact = 4.0 * y * (1.0 - y);
        assert!((b.u()[j * (nx + 1)] - exact).abs() < 0.01);
    }
    let d = b.wall_diagnostics();
    assert_eq!(d.log_count, 0);
    assert_eq!(d.viscous_count, d.samples.len());
    assert_eq!(d.samples.len(), 2 * nx);
    // Wall stress nu * du/dy = nu * 4 u_max = 0.4 at both walls, up to the half-cell
    // one-sided difference.
    for s in &d.samples {
        assert!((s.tau_w - 0.4).abs() < 0.03, "tau_w {}", s.tau_w);
    }
    let da = a.wall_diagnostics();
    for (sa, sb) in da.samples.iter().zip(&d.samples) {
        assert!((sa.tau_w - sb.tau_w).abs() < 1e-12);
        assert_eq!((sa.x, sa.y, sa.normal), (sb.x, sb.y, sb.normal));
    }

    // Low-Re k-epsilon: y+ stays in the sublayer and the profile stays laminar.
    let kp = KEpsilonParams {
        max_viscosity_ratio: 1e-9,
        ..KEpsilonParams::from_intensity(1.0, 0.05, 0.1)
    };
    let mut c = make(TurbulenceModel::KEpsilon(kp), ls);
    let mut t = 0.0;
    while t < 12.0 {
        let dt = 0.9 * c.max_stable_dt();
        c.step(dt).unwrap();
        t += dt;
    }
    let dc = c.wall_diagnostics();
    assert_eq!(dc.log_count, 0, "max y+ {}", dc.max_y_plus);
    let diff = max_abs_diff(a.u(), c.u());
    eprintln!("low-Re k-eps + wall function vs laminar NoSlip max |du| {diff:e}");
    assert!(diff < 1e-6, "{diff:e}");
}

#[test]
fn moving_lid_obstacle_and_open_boundaries_are_classified_correctly() {
    let (nx, ny, lx, lid) = (32, 16, 2.0, 0.5);
    let mask = rectangle_mask(nx, ny, lx, 1.0, [0.5, 0.75], [0.3, 0.7]);
    let solid_cells = mask.iter().filter(|&&s| s).count();
    assert_eq!(solid_cells, 4 * 6);
    let kp = KEpsilonParams::from_intensity(1.0, 0.1, 0.05);
    let boundary = FlowBoundary {
        x: XBoundary::InflowOutflow {
            inflow_u: vec![1.0; ny],
        },
        lid_speed: lid,
    };
    let cfg = config(
        nx,
        ny,
        lx,
        1e-5,
        boundary,
        TurbulenceModel::KEpsilon(kp),
        [0.0, 0.0],
    );
    let mut flow = TurbulentFlow::new(cfg, mask)
        .unwrap()
        .with_wall_treatment(WallTreatment::LaunderSpalding(params()))
        .unwrap();
    let mut peak_div = 0.0_f64;
    for _ in 0..200 {
        let dt = 0.9 * flow.max_stable_dt();
        peak_div = peak_div.max(flow.step(dt).unwrap());
    }
    assert!(peak_div < 1e-6, "divergence {peak_div:e}");
    assert!(flow.u().iter().chain(flow.v()).all(|x| x.is_finite()));
    let d = flow.wall_diagnostics();
    let (dx, dy) = (flow.dx(), flow.dy());
    let eps = 1e-12;
    // Open inflow/outflow boundaries carry no wall samples.
    for s in &d.samples {
        assert!(
            !(s.normal[1] == 0.0 && (s.x.abs() < eps || (s.x - lx).abs() < eps)),
            "sample on open boundary {s:?}"
        );
    }
    // Horizontal walls: one sample per active u face (interior faces 1..nx).
    let bottom: Vec<_> = d.samples.iter().filter(|s| s.y.abs() < eps).collect();
    let top: Vec<_> = d
        .samples
        .iter()
        .filter(|s| (s.y - 1.0).abs() < eps)
        .collect();
    assert_eq!(bottom.len(), nx - 1);
    assert_eq!(top.len(), nx - 1);
    let nxp = nx + 1;
    for s in &top {
        assert_eq!(s.normal, [0.0, -1.0]);
        let i = (s.x / dx).round() as usize;
        assert_eq!(
            s.u_rel,
            flow.u()[(ny - 1) * nxp + i] - lid,
            "lid-relative u"
        );
    }
    for s in &bottom {
        assert_eq!(s.normal, [0.0, 1.0]);
        let i = (s.x / dx).round() as usize;
        assert_eq!(s.u_rel, flow.u()[i]);
    }
    // Obstacle x in [0.5, 0.75] -> columns 8..12, y in [0.3, 0.7] -> rows 5..11.
    let (x0, x1, y0, y1) = (8.0 * dx, 12.0 * dx, 5.0 * dy, 11.0 * dy);
    let on = |a: f64, b: f64| (a - b).abs() < eps;
    let left = d
        .samples
        .iter()
        .filter(|s| on(s.x, x0) && s.normal == [-1.0, 0.0])
        .count();
    let right = d
        .samples
        .iter()
        .filter(|s| on(s.x, x1) && s.normal == [1.0, 0.0])
        .count();
    let below = d
        .samples
        .iter()
        .filter(|s| on(s.y, y0) && s.normal == [0.0, -1.0])
        .count();
    let above = d
        .samples
        .iter()
        .filter(|s| on(s.y, y1) && s.normal == [0.0, 1.0])
        .count();
    // Vertical obstacle faces: v faces strictly between the corner rows (5 per side).
    // Horizontal faces: u faces strictly between the corner columns (3 per side).
    assert_eq!((left, right, below, above), (5, 5, 3, 3));
    assert_eq!(d.samples.len(), 2 * (nx - 1) + 16);
    assert_eq!(d.viscous_count + d.log_count, d.samples.len());
    eprintln!(
        "open obstacle: log {} viscous {} y+ [{:.2}, {:.2}]",
        d.log_count, d.viscous_count, d.min_y_plus, d.max_y_plus
    );
    assert!(d.log_count > 0);
    // Wall-adjacent k stays positive and finite with log-law production.
    for c in 0..nx * ny {
        if !flow.is_solid(c % nx, c / nx) {
            assert!(flow.k()[c] > 0.0 && flow.k()[c].is_finite());
            assert!(flow.nu_t()[c] > 0.0 && flow.nu_t()[c].is_finite());
        }
    }
}

#[test]
fn high_re_channel_wall_shear_balances_body_force() {
    // Periodic channel, 2 tau_w = G H. Re_tau = u_tau (H / 2) / nu = 500.
    let (nx, ny, nu, g) = (4, 16, 1e-4, 0.02);
    let kp = KEpsilonParams::from_intensity(1.0, 0.05, 0.1);
    let cfg = config(
        nx,
        ny,
        1.0,
        nu,
        FlowBoundary::periodic_channel(),
        TurbulenceModel::KEpsilon(kp),
        [g, 0.0],
    );
    let mut flow = TurbulentFlow::new(cfg, vec![false; nx * ny])
        .unwrap()
        .with_wall_treatment(WallTreatment::LaunderSpalding(params()))
        .unwrap();
    let mut t = 0.0;
    while t < 1200.0 {
        let dt = 0.9 * flow.max_stable_dt();
        flow.step(dt).unwrap();
        t += dt;
    }
    let d = flow.wall_diagnostics();
    assert_eq!(d.samples.len(), 2 * nx);
    assert_eq!(d.viscous_count + d.log_count, d.samples.len());
    assert_eq!(d.log_count, d.samples.len(), "all walls in the log layer");
    assert!(d.samples.iter().all(|s| s.y_plus_k > d.y_plus_crit));
    assert!(d.min_y_plus > d.y_plus_crit);
    // The walls are symmetric, so the mean may round one ulp above the maximum.
    assert!(d.min_y_plus <= d.mean_y_plus * (1.0 + 1e-12));
    assert!(d.mean_y_plus <= d.max_y_plus * (1.0 + 1e-12));
    let body = g * 1.0 * 1.0;
    let balance = (d.wall_force[0] + body).abs() / body;
    let u_tau_exact = (0.5 * g).sqrt();
    let u_tau_mean = d.samples.iter().map(|s| s.u_tau).sum::<f64>() / d.samples.len() as f64;
    eprintln!(
        "channel: wall force {:?} body {body} imbalance {balance:e}, u_tau {u_tau_mean} \
         (exact {u_tau_exact}), y+ [{:.1}, {:.1}], max nu_wall_eff {:e}",
        d.wall_force, d.min_y_plus, d.max_y_plus, d.max_nu_wall_eff
    );
    assert!(balance < 1e-6, "force imbalance {balance:e}");
    assert!(d.wall_force[1].abs() < 1e-12);
    assert!((u_tau_mean - u_tau_exact).abs() < 1e-6 * u_tau_exact);
    for s in &d.samples {
        assert!((s.tau_w - 0.5 * g).abs() < 1e-6 * g, "tau_w {}", s.tau_w);
        assert!(s.nu_wall_eff > nu);
        assert!((s.y_plus_tau - s.u_tau * s.y_p / nu).abs() < 1e-9);
    }
    // The k-based and stress-based friction velocities agree to the k-epsilon
    // equilibrium level, not exactly.
    let ratio = d.samples[0].y_plus_k / d.samples[0].y_plus_tau;
    assert!((0.5..2.0).contains(&ratio), "y+_k / y+_tau {ratio}");
}

#[test]
fn max_stable_dt_shrinks_when_wall_function_raises_diffusivity() {
    // Large k with tiny nu_t (huge epsilon): y+ is deep in the log layer, so the
    // effective wall viscosity exceeds nu + nu_t.
    let (nx, ny, nu) = (8, 16, 1e-5);
    let kp = KEpsilonParams {
        initial_k: 1.0,
        initial_eps: 1e3,
        ..KEpsilonParams::default()
    };
    let make = |wall| {
        let cfg = config(
            nx,
            ny,
            1.0,
            nu,
            FlowBoundary::periodic_channel(),
            TurbulenceModel::KEpsilon(kp),
            [0.0, 0.0],
        );
        TurbulentFlow::new(cfg, vec![false; nx * ny])
            .unwrap()
            .with_wall_treatment(wall)
            .unwrap()
    };
    let a = make(WallTreatment::NoSlip);
    let mut b = make(WallTreatment::LaunderSpalding(params()));
    let d = b.wall_diagnostics();
    let nu_t_max = b.nu_t().iter().fold(0.0_f64, |m, x| m.max(*x));
    eprintln!(
        "dt NoSlip {:e} wall fn {:e}; nu_wall_eff {:e} nu + nu_t {:e}",
        a.max_stable_dt(),
        b.max_stable_dt(),
        d.max_nu_wall_eff,
        nu + nu_t_max / kp.sigma_eps
    );
    assert!(d.max_nu_wall_eff > nu + nu_t_max / kp.sigma_eps);
    assert!(b.max_stable_dt() < 0.5 * a.max_stable_dt());
    // At rest the bound is purely diffusive: dt = 1 / (4 nu_eff (dx^-2 + dy^-2)).
    let expected = 1.0 / (4.0 * d.max_nu_wall_eff * (b.dx().powi(-2) + b.dy().powi(-2)));
    assert!((b.max_stable_dt() - expected).abs() < 1e-12 * expected);
    // The NoSlip-stable step is rejected under the wall function without mutation.
    let before = b.u().to_vec();
    assert_eq!(b.step(a.max_stable_dt()), Err(CfdError::UnstableCfl));
    assert_eq!(b.u(), &before[..]);
    b.step(b.max_stable_dt()).unwrap();
}
