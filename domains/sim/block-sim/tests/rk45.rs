use std::f64::consts::PI;

use block_sim::rk45::{OdeError, Rk45Options, Rk45Result, integrate, integrate_at};

fn exp_decay(_t: f64, y: &[f64], dy: &mut [f64]) {
    dy[0] = -y[0];
}

fn harmonic_oscillator(_t: f64, y: &[f64], dy: &mut [f64]) {
    dy[0] = y[1];
    dy[1] = -y[0];
}

fn lotka_volterra(_t: f64, y: &[f64], dy: &mut [f64]) {
    let alpha = 1.5;
    let beta = 1.0;
    let delta = 1.0;
    let gamma = 3.0;
    dy[0] = alpha * y[0] - beta * y[0] * y[1];
    dy[1] = delta * y[0] * y[1] - gamma * y[1];
}

fn van_der_pol(mu: f64) -> impl FnMut(f64, &[f64], &mut [f64]) {
    move |_t, y, dy| {
        dy[0] = y[1];
        dy[1] = mu * (1.0 - y[0] * y[0]) * y[1] - y[0];
    }
}

/// Non-autonomous linear ODE: y' = -y + sin(t), y(0) = 1.
/// Exact solution: y(t) = 1.5 * exp(-t) + 0.5 * (sin(t) - cos(t)).
fn forced_decay(t: f64, y: &[f64], dy: &mut [f64]) {
    dy[0] = -y[0] + t.sin();
}

fn forced_decay_exact(t: f64) -> f64 {
    1.5 * (-t).exp() + 0.5 * (t.sin() - t.cos())
}

#[test]
fn exponential_decay_accuracy_versus_tolerance() {
    let t1 = 5.0_f64;
    let exact = (-t1).exp();
    let tolerances = [1e-4, 1e-6, 1e-8, 1e-10];
    let mut prev_err = f64::INFINITY;

    for &tol in &tolerances {
        let opts = Rk45Options {
            rtol: tol,
            atol: tol * 1e-3,
            ..Rk45Options::default()
        };
        let res = integrate(exp_decay, 0.0, t1, &[1.0], &opts).expect("integration succeeds");
        assert_eq!(*res.t.first().unwrap(), 0.0);
        assert_eq!(*res.t.last().unwrap(), t1);
        let y_end = res.y.last().unwrap()[0];
        let err = (y_end - exact).abs();
        assert!(
            err < tol * 25.0,
            "error {err:e} too large for tolerance {tol:e}"
        );
        assert!(
            err < prev_err,
            "error should decrease as tolerance tightens: {err:e} vs {prev_err:e}"
        );
        prev_err = err;
    }
}

#[test]
fn harmonic_oscillator_energy_drift_bound() {
    let t1 = 20.0 * PI; // 10 full periods
    let opts = Rk45Options {
        rtol: 1e-9,
        atol: 1e-11,
        ..Rk45Options::default()
    };
    let res = integrate(harmonic_oscillator, 0.0, t1, &[1.0, 0.0], &opts)
        .expect("harmonic oscillator integration succeeds");

    let e0 = 0.5;
    let mut max_drift = 0.0_f64;
    for state in &res.y {
        let e = 0.5 * (state[0] * state[0] + state[1] * state[1]);
        max_drift = max_drift.max((e - e0).abs());
    }
    assert!(
        max_drift < 1e-7,
        "energy drift {max_drift:e} exceeded bound over 10 periods"
    );

    let y_end = res.y.last().unwrap();
    assert!((y_end[0] - 1.0).abs() < 1e-6, "x(20pi) = {}", y_end[0]);
    assert!(y_end[1].abs() < 1e-6, "v(20pi) = {}", y_end[1]);
}

#[test]
fn observed_order_of_convergence_is_about_five() {
    let t1 = 4.0;
    let exact = forced_decay_exact(t1);
    let hs = [0.2, 0.1, 0.05, 0.025];
    let mut errors = Vec::with_capacity(hs.len());

    for &h in &hs {
        let opts = Rk45Options {
            rtol: 1.0,
            atol: 1.0,
            h_init: Some(h),
            h_min: h,
            h_max: h,
            max_steps: 10_000,
            dense_output: false,
        };
        let res = integrate(forced_decay, 0.0, t1, &[1.0], &opts)
            .expect("fixed-step convergence run succeeds");
        assert_eq!(res.n_rejected, 0, "fixed-step run should have 0 rejections");
        let err = (res.y.last().unwrap()[0] - exact).abs();
        assert!(err > 0.0);
        errors.push(err);
    }

    for i in 1..errors.len() {
        let order = (errors[i - 1] / errors[i]).log2();
        assert!(
            (4.8..=5.2).contains(&order),
            "observed convergence order at h={} -> {} was {order:.4}, expected ~5.0",
            hs[i - 1],
            hs[i]
        );
    }
}

#[test]
fn fsal_eval_counting_explicit_h_init() {
    let mut external_evals = 0usize;
    let opts = Rk45Options {
        rtol: 1e-7,
        atol: 1e-10,
        h_init: Some(0.25),
        ..Rk45Options::default()
    };
    let res = integrate(
        |t, y, dy| {
            external_evals += 1;
            forced_decay(t, y, dy);
        },
        0.0,
        6.0,
        &[1.0],
        &opts,
    )
    .expect("integration succeeds");

    assert_eq!(res.n_fevals, external_evals);
    // FSAL: 1 initial f(t0, y0) + 6 new stages per step attempt (k1 reused from previous k7).
    let expected = 1 + 6 * (res.n_accepted + res.n_rejected);
    assert_eq!(
        res.n_fevals, expected,
        "FSAL must use 1 + 6*(accepted+rejected) evals"
    );
    assert!(
        res.n_fevals < 7 * (res.n_accepted + res.n_rejected),
        "FSAL must save evals compared to non-FSAL 7-stage RK"
    );
}

#[test]
fn fsal_eval_counting_auto_h_init() {
    let mut external_evals = 0usize;
    let opts = Rk45Options {
        rtol: 1e-7,
        atol: 1e-10,
        h_init: None,
        ..Rk45Options::default()
    };
    let res = integrate(
        |t, y, dy| {
            external_evals += 1;
            lotka_volterra(t, y, dy);
        },
        0.0,
        5.0,
        &[10.0, 5.0],
        &opts,
    )
    .expect("integration succeeds");

    assert_eq!(res.n_fevals, external_evals);
    // Hairer h_init performs 1 extra probe evaluation beyond the initial k1.
    let expected = 2 + 6 * (res.n_accepted + res.n_rejected);
    assert_eq!(res.n_fevals, expected);
    assert!(res.n_accepted >= 5);
}

#[test]
fn dense_output_matches_step_endpoints_exactly() {
    let opts = Rk45Options {
        rtol: 1e-6,
        atol: 1e-9,
        dense_output: true,
        ..Rk45Options::default()
    };
    let res = integrate(harmonic_oscillator, 0.0, 2.0 * PI, &[1.0, 0.0], &opts)
        .expect("dense integration succeeds");
    assert!(res.has_dense_output());
    assert!(res.t.len() > 3);

    for (ti, yi) in res.t.iter().zip(res.y.iter()) {
        let interp = res.eval(*ti).expect("endpoint must be evaluable");
        assert_eq!(
            interp, *yi,
            "dense output at step endpoint t={ti} must match stored state"
        );
    }

    // Out-of-range and non-finite queries return None.
    assert!(res.eval(-0.01).is_none());
    assert!(res.eval(2.0 * PI + 0.01).is_none());
    assert!(res.eval(f64::NAN).is_none());
    assert!(res.eval(f64::INFINITY).is_none());

    // Wrong output slice length in eval_into returns false.
    let mut wrong_buf = [0.0; 1];
    assert!(!res.eval_into(1.0, &mut wrong_buf));
}

#[test]
fn dense_output_fourth_order_accuracy_at_midpoints() {
    // A 4th-order continuous interpolant reproduces degree-4 polynomials exactly
    // (within floating-point roundoff) on a single step, unlike cubic Hermite.
    let poly_opts = Rk45Options {
        rtol: 1e-3,
        atol: 1e-3,
        h_init: Some(2.0),
        h_max: 2.0,
        dense_output: true,
        ..Rk45Options::default()
    };
    let poly_res = integrate(
        |t, _y, dy| {
            dy[0] = 4.0 * t * t * t;
        },
        0.0,
        2.0,
        &[0.0],
        &poly_opts,
    )
    .expect("quartic polynomial run succeeds");
    assert_eq!(poly_res.n_accepted, 1, "single step over [0, 2]");
    for &t_probe in &[0.25, 0.5, 1.0, 1.5, 1.75] {
        let approx = poly_res.eval(t_probe).expect("evaluable")[0];
        let exact = t_probe.powi(4);
        assert!(
            (approx - exact).abs() < 1e-13,
            "4th-order dense output must be exact on t^4 at t={t_probe}: got {approx}, exact {exact}"
        );
    }

    // On a smooth non-polynomial ODE, a 4th-order dense interpolant has O(h^(4+1)) = O(h^5)
    // local interpolation error, matching the 5th-order global error of RK45.
    let t1 = 4.0;
    let hs = [0.2, 0.1, 0.05, 0.025];
    let mut max_mid_errors = Vec::with_capacity(hs.len());

    for &h in &hs {
        let opts = Rk45Options {
            rtol: 1.0,
            atol: 1.0,
            h_init: Some(h),
            h_min: h,
            h_max: h,
            max_steps: 10_000,
            dense_output: true,
        };
        let res = integrate(forced_decay, 0.0, t1, &[1.0], &opts).expect("run succeeds");
        let mut max_err = 0.0_f64;
        for w in res.t.windows(2) {
            for &theta in &[0.25, 0.5, 0.75] {
                let t_eval = w[0] + theta * (w[1] - w[0]);
                let y_eval = res.eval(t_eval).expect("interior point evaluable")[0];
                max_err = max_err.max((y_eval - forced_decay_exact(t_eval)).abs());
            }
        }
        max_mid_errors.push(max_err);
    }

    for i in 1..max_mid_errors.len() {
        let order = (max_mid_errors[i - 1] / max_mid_errors[i]).log2();
        assert!(
            (4.8..=5.2).contains(&order),
            "4th-order dense output local error order was {order:.4}, expected ~5.0 (O(h^5))"
        );
    }
}

#[test]
fn dense_output_disabled_returns_none() {
    let opts = Rk45Options {
        dense_output: false,
        ..Rk45Options::default()
    };
    let res = integrate(exp_decay, 0.0, 2.0, &[1.0], &opts).expect("integration succeeds");
    assert!(!res.has_dense_output());
    assert!(res.eval(0.0).is_none());
    assert!(res.eval(1.0).is_none());
    assert!(res.eval(2.0).is_none());
}

#[test]
fn integrate_at_forward_matches_analytic_solution() {
    let ts: Vec<f64> = (0..=80).map(|i| i as f64 * 0.05).collect();
    let opts = Rk45Options {
        rtol: 1e-8,
        atol: 1e-10,
        ..Rk45Options::default()
    };
    let res = integrate_at(forced_decay, &ts, &[1.0], &opts).expect("integrate_at succeeds");
    assert_eq!(res.t, ts);
    assert_eq!(res.y.len(), ts.len());
    // Adaptive integrator takes far fewer steps than the 80 output samples.
    assert!(res.n_accepted < ts.len());

    for (&t, y) in res.t.iter().zip(res.y.iter()) {
        let exact = forced_decay_exact(t);
        let err = (y[0] - exact).abs();
        assert!(
            err < 1e-7,
            "at t={t}: err={err:e} (got {}, exact {exact})",
            y[0]
        );
    }
}

#[test]
fn integrate_at_backward_recovers_solution() {
    let ts: Vec<f64> = (0..=50).rev().map(|i| i as f64 * 0.08).collect();
    let y_start = [forced_decay_exact(ts[0])];
    let opts = Rk45Options {
        rtol: 1e-8,
        atol: 1e-10,
        dense_output: true,
        ..Rk45Options::default()
    };
    let res =
        integrate_at(forced_decay, &ts, &y_start, &opts).expect("backward integrate_at succeeds");
    assert_eq!(res.t, ts);
    assert_eq!(res.y.len(), ts.len());

    for (&t, y) in res.t.iter().zip(res.y.iter()) {
        let exact = forced_decay_exact(t);
        let err = (y[0] - exact).abs();
        assert!(err < 1e-6, "backward at t={t}: err={err:e}");
    }

    // Dense output stored on backward integrate_at also works at arbitrary interior points.
    let mid = res.eval(1.73).expect("backward dense eval succeeds")[0];
    assert!((mid - forced_decay_exact(1.73)).abs() < 1e-6);
    assert!(res.eval(4.5).is_none());
    assert!(res.eval(-0.1).is_none());
}

#[test]
fn backward_integration_roundtrip_on_nonlinear_system() {
    let y0 = [10.0, 5.0];
    let opts = Rk45Options {
        rtol: 1e-10,
        atol: 1e-12,
        dense_output: true,
        ..Rk45Options::default()
    };

    let fwd = integrate(lotka_volterra, 0.0, 6.0, &y0, &opts).expect("forward succeeds");
    let y_mid = fwd.y.last().unwrap().clone();
    let bwd = integrate(lotka_volterra, 6.0, 0.0, &y_mid, &opts).expect("backward succeeds");

    assert_eq!(*bwd.t.first().unwrap(), 6.0);
    assert_eq!(*bwd.t.last().unwrap(), 0.0);
    for w in bwd.t.windows(2) {
        assert!(w[1] < w[0], "backward step times must strictly decrease");
    }

    let y_back = bwd.y.last().unwrap();
    assert!(
        (y_back[0] - y0[0]).abs() < 1e-7,
        "prey roundtrip: {}",
        y_back[0]
    );
    assert!(
        (y_back[1] - y0[1]).abs() < 1e-7,
        "predator roundtrip: {}",
        y_back[1]
    );

    // Check dense output agreement between forward and backward trajectories at interior times.
    for &t_probe in &[0.5, 1.75, 3.3, 5.1] {
        let yf = fwd.eval(t_probe).unwrap();
        let yb = bwd.eval(t_probe).unwrap();
        assert!((yf[0] - yb[0]).abs() < 1e-6);
        assert!((yf[1] - yb[1]).abs() < 1e-6);
    }
}

#[test]
fn stiff_van_der_pol_reaches_max_steps_without_panicking() {
    let opts = Rk45Options {
        rtol: 1e-6,
        atol: 1e-9,
        max_steps: 200,
        ..Rk45Options::default()
    };
    let err = integrate(van_der_pol(1000.0), 0.0, 3000.0, &[2.0, 0.0], &opts)
        .expect_err("stiff Van der Pol should hit MaxSteps with small budget");
    match err {
        OdeError::MaxSteps { t, steps } => {
            assert_eq!(steps, 200);
            assert!(t.is_finite() && (0.0..3000.0).contains(&t));
        }
        other => panic!("expected MaxSteps, got {other:?}"),
    }
}

#[test]
fn stiff_van_der_pol_reaches_step_too_small_without_panicking() {
    let opts = Rk45Options {
        rtol: 1e-8,
        atol: 1e-10,
        h_min: 1e-2,
        max_steps: 50_000,
        ..Rk45Options::default()
    };
    let err = integrate(van_der_pol(1000.0), 0.0, 50.0, &[2.0, 0.0], &opts)
        .expect_err("stiff Van der Pol with h_min=1e-2 should hit StepTooSmall");
    match err {
        OdeError::StepTooSmall { t, h } => {
            assert!(t.is_finite());
            assert!(h < 1e-2);
        }
        other => panic!("expected StepTooSmall, got {other:?}"),
    }
}

#[test]
fn mild_van_der_pol_recovers_from_rejections() {
    let opts_rough = Rk45Options {
        rtol: 1e-6,
        atol: 1e-9,
        h_init: Some(2.0), // deliberately too large to force rejections
        ..Rk45Options::default()
    };
    let opts_ref = Rk45Options {
        rtol: 1e-11,
        atol: 1e-13,
        ..Rk45Options::default()
    };

    let res = integrate(van_der_pol(5.0), 0.0, 15.0, &[2.0, 0.0], &opts_rough)
        .expect("mild Van der Pol succeeds");
    let reference =
        integrate(van_der_pol(5.0), 0.0, 15.0, &[2.0, 0.0], &opts_ref).expect("reference succeeds");

    assert!(
        res.n_rejected > 0,
        "oversized h_init must trigger rejections"
    );
    let y_res = res.y.last().unwrap();
    let y_ref = reference.y.last().unwrap();
    assert!((y_res[0] - y_ref[0]).abs() < 1e-4);
    assert!((y_res[1] - y_ref[1]).abs() < 1e-4);
}

#[test]
fn validation_rejects_invalid_tolerances() {
    let bad_pairs = [
        (0.0, 1e-9),
        (-1e-6, 1e-9),
        (f64::NAN, 1e-9),
        (f64::INFINITY, 1e-9),
        (1e-6, 0.0),
        (1e-6, -1e-9),
        (1e-6, f64::NAN),
        (1e-6, f64::NEG_INFINITY),
    ];
    for &(rtol, atol) in &bad_pairs {
        let opts = Rk45Options {
            rtol,
            atol,
            ..Rk45Options::default()
        };
        assert!(
            matches!(
                integrate(exp_decay, 0.0, 1.0, &[1.0], &opts),
                Err(OdeError::InvalidTolerance { .. })
            ),
            "expected InvalidTolerance for rtol={rtol}, atol={atol}"
        );
        assert!(matches!(
            integrate_at(exp_decay, &[0.0, 1.0], &[1.0], &opts),
            Err(OdeError::InvalidTolerance { .. })
        ));
    }
}

#[test]
fn validation_rejects_empty_and_non_finite_state_and_times() {
    let opts = Rk45Options::default();

    assert_eq!(
        integrate(exp_decay, 0.0, 1.0, &[], &opts),
        Err(OdeError::EmptyState)
    );
    assert_eq!(
        integrate_at(exp_decay, &[0.0, 1.0], &[], &opts),
        Err(OdeError::EmptyState)
    );

    assert_eq!(
        integrate(exp_decay, 0.0, 1.0, &[f64::NAN], &opts),
        Err(OdeError::NonFiniteInput)
    );
    assert_eq!(
        integrate(exp_decay, 0.0, 1.0, &[f64::INFINITY], &opts),
        Err(OdeError::NonFiniteInput)
    );
    assert_eq!(
        integrate(exp_decay, f64::NAN, 1.0, &[1.0], &opts),
        Err(OdeError::NonFiniteInput)
    );
    assert_eq!(
        integrate(exp_decay, 0.0, f64::INFINITY, &[1.0], &opts),
        Err(OdeError::NonFiniteInput)
    );
    // Overflow in t1 - t0 fails closed.
    assert_eq!(
        integrate(exp_decay, -1e308, 1e308, &[1.0], &opts),
        Err(OdeError::NonFiniteInput)
    );
    assert_eq!(
        integrate_at(exp_decay, &[0.0, f64::NAN, 1.0], &[1.0], &opts),
        Err(OdeError::NonFiniteInput)
    );
}

#[test]
fn validation_rejects_invalid_step_bounds_and_initial_step() {
    let bad_bounds = [
        (0.5, 0.1),                     // h_min > h_max
        (-1e-3, 1.0),                   // h_min < 0
        (f64::NAN, 1.0),                // h_min NaN
        (f64::INFINITY, f64::INFINITY), // h_min Inf
        (0.0, 0.0),                     // h_max <= 0
        (0.0, -1.0),                    // h_max < 0
        (0.0, f64::NAN),                // h_max NaN
        (0.0, f64::NEG_INFINITY),
    ];
    for &(h_min, h_max) in &bad_bounds {
        let opts = Rk45Options {
            h_min,
            h_max,
            ..Rk45Options::default()
        };
        assert!(
            matches!(
                integrate(exp_decay, 0.0, 1.0, &[1.0], &opts),
                Err(OdeError::InvalidStepBounds { .. })
            ),
            "expected InvalidStepBounds for h_min={h_min}, h_max={h_max}"
        );
    }

    for &h_init in &[0.0, -0.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let opts = Rk45Options {
            h_init: Some(h_init),
            ..Rk45Options::default()
        };
        assert!(
            matches!(
                integrate(exp_decay, 0.0, 1.0, &[1.0], &opts),
                Err(OdeError::InvalidInitialStep { .. })
            ),
            "expected InvalidInitialStep for h_init={h_init}"
        );
    }
}

#[test]
fn validation_rejects_empty_and_non_monotonic_ts() {
    let opts = Rk45Options::default();

    assert_eq!(
        integrate_at(exp_decay, &[], &[1.0], &opts),
        Err(OdeError::EmptyTimeGrid)
    );
    assert_eq!(
        integrate_at(exp_decay, &[1.0, 1.0], &[1.0], &opts),
        Err(OdeError::NonMonotonicTimes { index: 1 })
    );
    assert_eq!(
        integrate_at(exp_decay, &[0.0, 1.0, 1.0, 2.0], &[1.0], &opts),
        Err(OdeError::NonMonotonicTimes { index: 2 })
    );
    assert_eq!(
        integrate_at(exp_decay, &[0.0, 1.0, 0.5, 2.0], &[1.0], &opts),
        Err(OdeError::NonMonotonicTimes { index: 2 })
    );
    assert_eq!(
        integrate_at(exp_decay, &[2.0, 1.0, 1.5], &[1.0], &opts),
        Err(OdeError::NonMonotonicTimes { index: 2 })
    );
}

#[test]
fn trivial_interval_t0_eq_t1_and_single_point_ts() {
    let opts = Rk45Options {
        dense_output: true,
        ..Rk45Options::default()
    };
    let mut called = false;
    let res = integrate(
        |_t, _y, _dy| {
            called = true;
        },
        3.5,
        3.5,
        &[1.0, -2.0],
        &opts,
    )
    .expect("t0 == t1 returns trivial result");

    assert!(!called, "trivial interval must not call RHS");
    assert_eq!(res.t, vec![3.5]);
    assert_eq!(res.y, vec![vec![1.0, -2.0]]);
    assert_eq!(res.n_accepted, 0);
    assert_eq!(res.n_rejected, 0);
    assert_eq!(res.n_fevals, 0);
    assert_eq!(res.eval(3.5), Some(vec![1.0, -2.0]));
    assert_eq!(res.eval(3.6), None);

    let res_at = integrate_at(
        |_t, _y, _dy| {
            called = true;
        },
        &[3.5],
        &[1.0, -2.0],
        &opts,
    )
    .expect("single-point ts returns trivial result");
    assert!(!called);
    assert_eq!(res_at, res);

    // Invalid options are still rejected even when t0 == t1.
    let bad_opts = Rk45Options {
        rtol: -1.0,
        ..Rk45Options::default()
    };
    assert!(matches!(
        integrate(exp_decay, 1.0, 1.0, &[1.0], &bad_opts),
        Err(OdeError::InvalidTolerance { .. })
    ));
}

#[test]
fn non_finite_derivative_and_overflow_fail_closed() {
    let opts = Rk45Options::default();

    let err_nan = integrate(
        |t, _y, dy| {
            dy[0] = if t > 0.2 { f64::NAN } else { 1.0 };
        },
        0.0,
        1.0,
        &[0.0],
        &opts,
    )
    .expect_err("NaN derivative must fail closed");
    assert!(matches!(err_nan, OdeError::NonFiniteDerivative { .. }));

    let err_inf = integrate(
        |_t, _y, dy| {
            dy[0] = f64::INFINITY;
        },
        0.0,
        1.0,
        &[1.0],
        &opts,
    )
    .expect_err("Inf derivative must fail closed");
    assert!(matches!(err_inf, OdeError::NonFiniteDerivative { .. }));

    let err_overflow = integrate(
        |_t, y, dy| {
            dy[0] = y[0] * y[0];
        },
        0.0,
        2.0, // finite-time blowup at t = 1.0 for y(0) = 1.0
        &[1.0],
        &Rk45Options {
            max_steps: 5_000,
            ..Rk45Options::default()
        },
    )
    .expect_err("finite-time blowup must fail closed without panicking");
    assert!(matches!(
        err_overflow,
        OdeError::NonFiniteDerivative { .. }
            | OdeError::StepTooSmall { .. }
            | OdeError::MaxSteps { .. }
    ));
}

#[test]
fn max_steps_zero_and_exact_budget_enforcement() {
    let opts_zero = Rk45Options {
        max_steps: 0,
        ..Rk45Options::default()
    };
    assert_eq!(
        integrate(exp_decay, 0.0, 1.0, &[1.0], &opts_zero),
        Err(OdeError::MaxSteps { t: 0.0, steps: 0 })
    );

    let opts_small = Rk45Options {
        h_max: 0.1,
        max_steps: 5,
        ..Rk45Options::default()
    };
    assert!(matches!(
        integrate(exp_decay, 0.0, 2.0, &[1.0], &opts_small),
        Err(OdeError::MaxSteps { steps: 5, .. })
    ));
}

#[test]
fn hairer_auto_initial_step_handles_zero_state_and_derivative() {
    // y' = sin(t), y(0) = 0 => y(0) = 0 AND f(0, y0) = 0. Exact: y(t) = 1 - cos(t).
    let opts = Rk45Options {
        rtol: 1e-8,
        atol: 1e-10,
        h_init: None,
        ..Rk45Options::default()
    };
    let res = integrate(
        |t, _y, dy| {
            dy[0] = t.sin();
        },
        0.0,
        PI,
        &[0.0],
        &opts,
    )
    .expect("zero initial state and derivative must succeed");

    let y_end = res.y.last().unwrap()[0];
    assert!((y_end - 2.0).abs() < 1e-7, "expected 2.0, got {y_end}");
}

#[test]
fn h_max_cap_is_respected_on_every_step() {
    let h_max = 0.25;
    let opts = Rk45Options {
        rtol: 1e-4,
        atol: 1e-7,
        h_max,
        ..Rk45Options::default()
    };
    let res = integrate(exp_decay, 0.0, 5.0, &[1.0], &opts).expect("integration succeeds");
    assert!(res.n_accepted >= 20);
    for w in res.t.windows(2) {
        let dt = w[1] - w[0];
        assert!(
            dt > 0.0 && dt <= h_max + 1e-12,
            "step dt={dt} exceeded h_max={h_max}"
        );
    }
}

#[test]
fn determinism_bit_exact_across_repeated_runs() {
    let opts = Rk45Options {
        rtol: 1e-8,
        atol: 1e-11,
        dense_output: true,
        ..Rk45Options::default()
    };

    let run = || -> Rk45Result {
        integrate(lotka_volterra, 0.0, 8.0, &[10.0, 5.0], &opts).expect("run succeeds")
    };

    let r1 = run();
    let r2 = run();

    assert_eq!(r1.n_accepted, r2.n_accepted);
    assert_eq!(r1.n_rejected, r2.n_rejected);
    assert_eq!(r1.n_fevals, r2.n_fevals);
    assert_eq!(r1.t.len(), r2.t.len());
    for (a, b) in r1.t.iter().zip(r2.t.iter()) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
    for (ya, yb) in r1.y.iter().zip(r2.y.iter()) {
        for (a, b) in ya.iter().zip(yb.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    // Dense evaluation determinism.
    for &tp in &[0.37, 2.5, 5.5, 7.99] {
        let a = r1.eval(tp).unwrap();
        let b = r2.eval(tp).unwrap();
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }
}

#[test]
fn kepler_two_body_conserves_energy_and_angular_momentum() {
    // 4D nonlinear Kepler problem with eccentricity e = 0.6.
    let e = 0.6_f64;
    let y0 = [1.0 - e, 0.0, 0.0, ((1.0 + e) / (1.0 - e)).sqrt()];
    let kepler = |_t: f64, y: &[f64], dy: &mut [f64]| {
        let r2 = y[0] * y[0] + y[1] * y[1];
        let r3 = r2 * r2.sqrt();
        dy[0] = y[2];
        dy[1] = y[3];
        dy[2] = -y[0] / r3;
        dy[3] = -y[1] / r3;
    };

    let opts = Rk45Options {
        rtol: 1e-10,
        atol: 1e-12,
        ..Rk45Options::default()
    };
    let period = 2.0 * PI;
    let res = integrate(kepler, 0.0, 3.0 * period, &y0, &opts).expect("Kepler succeeds");

    let energy = |s: &[f64]| {
        let r = (s[0] * s[0] + s[1] * s[1]).sqrt();
        0.5 * (s[2] * s[2] + s[3] * s[3]) - 1.0 / r
    };
    let ang_mom = |s: &[f64]| s[0] * s[3] - s[1] * s[2];

    let e0 = energy(&y0);
    let l0 = ang_mom(&y0);
    for state in &res.y {
        assert!((energy(state) - e0).abs() < 1e-7);
        assert!((ang_mom(state) - l0).abs() < 1e-7);
    }
    let y_end = res.y.last().unwrap();
    for i in 0..4 {
        assert!(
            (y_end[i] - y0[i]).abs() < 1e-6,
            "Kepler component {i} drift after 3 orbits: {} vs {}",
            y_end[i],
            y0[i]
        );
    }
}
