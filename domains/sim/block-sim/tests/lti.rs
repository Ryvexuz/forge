//! Integration tests for continuous/discrete LTI analysis (`block_sim::lti`).

use std::f64::consts::PI;

use block_sim::lti::{
    BodePoint, C64, DiscreteStateSpace, LtiError, MAX_ORDER, Margins, RouthReport, StateSpace,
    TransferFunction, bode, c2d_zoh, routh_hurwitz, stability_margins, step_response,
    to_state_space,
};
use block_sim::metrics::{StepResponseSpec, analyze_step_response};
use block_sim::sim::{BlockDiagram, BlockKind};

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: actual={actual:.15}, expected={expected:.15}, diff={diff:.3e} > tol={tol:.3e}"
    );
}

fn solve_omega_gc_triple_pole(k: f64) -> f64 {
    // Solve |K / (j*w * (j*w + 1) * (j*w + 2))| = 1
    // => w^2 * (w^2 + 1) * (w^2 + 4) = K^2
    // Let x = w^2 > 0 => x^3 + 5*x^2 + 4*x - K^2 = 0.
    let k2 = k * k;
    let mut x = 1.0_f64;
    for _ in 0..64 {
        let f = ((x + 5.0) * x + 4.0) * x - k2;
        let df = (3.0 * x + 10.0) * x + 4.0;
        let step = f / df;
        x -= step;
        if step.abs() <= 1e-15 * x.abs().max(1.0) {
            break;
        }
    }
    x.sqrt()
}

#[test]
fn first_order_lag_zoh_step_and_bode() {
    let tau = 0.5_f64;
    let tf = TransferFunction::new(vec![1.0], vec![tau, 1.0]).expect("valid first-order lag");
    let ss = to_state_space(&tf);
    assert_eq!(ss.order(), 1);

    let dt = 0.05_f64;
    let t_end = 5.0_f64;
    let dss = c2d_zoh(&ss, dt).expect("c2d_zoh");
    let exact_ad = (-dt / tau).exp();
    assert_close(dss.ad[0], exact_ad, 1e-12, "first-order ad");
    assert_close(
        dss.bd[0] * dss.c[0],
        1.0 - exact_ad,
        1e-12,
        "first-order bd*c",
    );
    assert_close(dss.d, 0.0, 1e-15, "first-order d");

    let (times, values) = step_response(&ss, dt, t_end).expect("step_response");
    assert_eq!(times.len(), values.len());
    assert!(times.len() >= 100);
    for (i, (&t, &y)) in times.iter().zip(&values).enumerate() {
        let exact = 1.0 - (-t / tau).exp();
        assert_close(y, exact, 1e-12, &format!("first-order step[{i}] at t={t}"));
    }

    let w_c = 1.0 / tau;
    let pts: Vec<BodePoint> = bode(&tf, &[w_c]).expect("bode at cutoff");
    assert_eq!(pts.len(), 1);
    assert_close(pts[0].w, w_c, 1e-15, "bode w");
    let exact_db = -20.0 * 2.0_f64.sqrt().log10(); // -3.010299956639812 dB
    assert_close(pts[0].mag_db, exact_db, 1e-12, "bode mag_db exact");
    assert_close(pts[0].mag_db, -3.0103, 1e-4, "bode mag_db -3.0103");
    assert_close(pts[0].phase_deg, -45.0, 1e-12, "bode phase_deg");
}

#[test]
fn second_order_underdamped_overshoot_and_zoh_exactness() {
    let wn = 2.0_f64;
    let zeta = 0.5_f64;
    let tf = TransferFunction::new(vec![wn * wn], vec![1.0, 2.0 * zeta * wn, wn * wn])
        .expect("valid second-order TF");
    let ss = to_state_space(&tf);
    assert_eq!(ss.order(), 2);

    let dt = 0.001_f64;
    let t_end = 10.0_f64;
    let (times, values) = step_response(&ss, dt, t_end).expect("step_response");

    // Verify ZOH matches the exact analytical underdamped step response.
    let beta = (1.0 - zeta * zeta).sqrt();
    let wd = wn * beta;
    for i in (0..times.len()).step_by(250) {
        let t = times[i];
        let exact =
            1.0 - (-zeta * wn * t).exp() * ((wd * t).cos() + (zeta / beta) * (wd * t).sin());
        assert_close(
            values[i],
            exact,
            1e-11,
            &format!("2nd-order analytic step at t={t}"),
        );
    }

    let metrics =
        analyze_step_response(&times, &values, &StepResponseSpec::new(1.0)).expect("step metrics");
    let expected_overshoot_ratio = (-PI * zeta / beta).exp();
    let actual_overshoot_ratio = metrics.percent_overshoot / 100.0;
    assert_close(
        actual_overshoot_ratio,
        expected_overshoot_ratio,
        1e-3,
        "underdamped zeta=0.5 overshoot ratio",
    );
    assert_close(
        metrics.peak_time,
        PI / wd,
        2.0 * dt,
        "underdamped peak_time",
    );
    assert_close(
        metrics.steady_state_value,
        1.0,
        1e-3,
        "underdamped steady_state",
    );
}

#[test]
fn stability_margins_triple_pole_k2() {
    // G(s) = 2 / (s (s + 1) (s + 2)) = 2 / (s^3 + 3 s^2 + 2 s)
    let k = 2.0_f64;
    let tf = TransferFunction::new(vec![k], vec![1.0, 3.0, 2.0, 0.0]).expect("valid open-loop TF");
    let m: Margins = stability_margins(&tf, 1e-3, 1e3, 4096).expect("margins");

    let expected_w_pc = 2.0_f64.sqrt();
    let expected_gm_db = 20.0 * 3.0_f64.log10(); // |G(j*sqrt(2))| = 2 / (sqrt(2)*sqrt(3)*sqrt(6)) = 1/3
    let expected_w_gc = solve_omega_gc_triple_pole(k);
    let expected_pm_deg = 180.0
        - (90.0 + expected_w_gc.atan().to_degrees() + (expected_w_gc / 2.0).atan().to_degrees());

    assert_close(m.w_pc.expect("w_pc"), expected_w_pc, 1e-6, "w_pc");
    assert_close(
        m.gain_margin_db.expect("gain_margin_db"),
        expected_gm_db,
        1e-6,
        "gain_margin_db",
    );
    assert_close(m.w_gc.expect("w_gc"), expected_w_gc, 1e-6, "w_gc");
    assert_close(
        m.phase_margin_deg.expect("phase_margin_deg"),
        expected_pm_deg,
        1e-4,
        "phase_margin_deg",
    );
}

#[test]
fn stability_margins_none_when_no_crossover() {
    // |G(jw)| <= 0.5 and phase in (-90, 0): neither crossover exists.
    let low_gain = TransferFunction::new(vec![0.5], vec![1.0, 1.0]).expect("low gain lag");
    let m = stability_margins(&low_gain, 1e-3, 1e3, 1024).expect("margins low gain");
    assert_eq!(m.gain_margin_db, None);
    assert_eq!(m.w_pc, None);
    assert_eq!(m.phase_margin_deg, None);
    assert_eq!(m.w_gc, None);

    // G(s) = 2 / (s + 1): gain crossover at w = sqrt(3), phase stays > -90 (no phase crossover).
    let high_gain = TransferFunction::new(vec![2.0], vec![1.0, 1.0]).expect("high gain lag");
    let m = stability_margins(&high_gain, 1e-3, 1e3, 1024).expect("margins high gain");
    assert_eq!(m.gain_margin_db, None);
    assert_eq!(m.w_pc, None);
    assert_close(m.w_gc.expect("w_gc"), 3.0_f64.sqrt(), 1e-6, "lag w_gc");
    assert_close(
        m.phase_margin_deg.expect("phase_margin_deg"),
        120.0,
        1e-4,
        "lag phase margin",
    );

    // Pure integrator G(s) = 1 / s: w_gc = 1, PM = 90 deg, no phase crossover.
    let integrator = TransferFunction::new(vec![1.0], vec![1.0, 0.0]).expect("integrator");
    let m = stability_margins(&integrator, 1e-3, 1e3, 1024).expect("margins integrator");
    assert_eq!(m.gain_margin_db, None);
    assert_eq!(m.w_pc, None);
    assert_close(m.w_gc.expect("w_gc"), 1.0, 1e-6, "integrator w_gc");
    assert_close(
        m.phase_margin_deg.expect("phase_margin_deg"),
        90.0,
        1e-4,
        "integrator phase margin",
    );

    // Zero TF: no crossings.
    let zero_tf = TransferFunction::new(vec![0.0], vec![1.0, 1.0]).expect("zero tf");
    let m = stability_margins(&zero_tf, 1e-3, 1e3, 512).expect("margins zero tf");
    assert_eq!(m.gain_margin_db, None);
    assert_eq!(m.phase_margin_deg, None);
    assert_eq!(m.w_gc, None);
    assert_eq!(m.w_pc, None);
}

#[test]
fn routh_hurwitz_stable_unstable_zero_row_and_epsilon_row() {
    // Hurwitz stable polynomials.
    let stable_cases: &[&[f64]] = &[
        &[1.0, 5.0],                   // s + 5
        &[1.0, 3.0, 2.0],              // (s+1)(s+2)
        &[1.0, 6.0, 11.0, 6.0],        // (s+1)(s+2)(s+3)
        &[1.0, 5.0, 13.0, 19.0, 10.0], // (s+1)(s+2)(s^2+2s+5)
        &[-1.0, -3.0, -2.0],           // -(s+1)(s+2)
    ];
    for den in stable_cases {
        let rep = routh_hurwitz(den).expect("stable routh");
        assert_eq!(
            rep,
            RouthReport {
                rhp_roots: 0,
                marginal: false,
            },
            "expected Hurwitz stable for {den:?}"
        );
    }

    // Unstable polynomials with known RHP root counts.
    let unstable_cases: &[(&[f64], usize)] = &[
        (&[1.0, -1.0], 1),            // s - 1
        (&[-1.0, 1.0], 1),            // -(s - 1)
        (&[1.0, 1.0, -2.0], 1),       // (s-1)(s+2)
        (&[1.0, 0.0, -7.0, 6.0], 2),  // (s-1)(s-2)(s+3)
        (&[1.0, -3.0, 7.0, -5.0], 3), // (s-1)(s^2-2s+5)
        (&[1.0, 4.0, 1.0, -6.0], 1),  // (s-1)(s+2)(s+3)
    ];
    for &(den, expected_rhp) in unstable_cases {
        let rep = routh_hurwitz(den).expect("unstable routh");
        assert_eq!(
            rep,
            RouthReport {
                rhp_roots: expected_rhp,
                marginal: false,
            },
            "expected {expected_rhp} RHP roots for {den:?}"
        );
    }

    // Zero-row auxiliary polynomial and origin-root cases.
    let zero_row_cases: &[(&[f64], usize)] = &[
        (&[1.0, 1.0, 1.0, 1.0], 0),        // (s^2+1)(s+1)
        (&[1.0, 4.0, 7.0, 16.0, 12.0], 0), // (s^2+4)(s+1)(s+3)
        (&[1.0, -2.0, 1.0, -2.0], 1),      // (s^2+1)(s-2)
        (&[1.0, 0.0, 0.0, 0.0, -1.0], 1),  // s^4 - 1 = (s-1)(s+1)(s^2+1)
        (&[1.0, 0.0, 0.0, 0.0, -16.0], 1), // s^4 - 16 = (s-2)(s+2)(s^2+4)
        (&[1.0, 0.0, 2.0, 0.0, 1.0], 0),   // (s^2+1)^2 repeated jw roots
        (&[1.0, 3.0, 2.0, 0.0], 0),        // s(s+1)(s+2)
        (&[1.0, 1.0, -2.0, 0.0], 1),       // s(s-1)(s+2)
        (&[1.0, 2.0, -1.0, -2.0], 1),      // (s^2-1)(s+2) symmetric ±1 roots -> zero row
    ];
    for &(den, expected_rhp) in zero_row_cases {
        let rep = routh_hurwitz(den).expect("zero-row routh");
        assert_eq!(
            rep,
            RouthReport {
                rhp_roots: expected_rhp,
                marginal: true,
            },
            "expected ({expected_rhp} RHP, marginal=true) for {den:?}"
        );
    }

    // Epsilon-row cases (leading entry zero, row non-zero).
    let epsilon_cases: &[(&[f64], usize)] = &[
        (&[1.0, 0.0, 1.0, 10.0], 2),            // (s+2)(s^2-2s+5)
        (&[1.0, 1.0, 5.0, 5.0, 12.0], 2),       // (s^2+2s+3)(s^2-s+4)
        (&[1.0, 1.0, 1.0, 1.0, 2.0], 2),        // s^4+s^3+s^2+s+2
        (&[1.0, 2.0, 2.0, 4.0, 11.0, 10.0], 2), // s^5+2s^4+2s^3+4s^2+11s+10
        (&[1.0, 0.0, 0.0, 1.0], 2),             // s^3 + 1 = (s+1)(s^2-s+1)
    ];
    for &(den, expected_rhp) in epsilon_cases {
        let rep = routh_hurwitz(den).expect("epsilon-row routh");
        assert_eq!(
            rep,
            RouthReport {
                rhp_roots: expected_rhp,
                marginal: false,
            },
            "expected ({expected_rhp} RHP, marginal=false) for epsilon case {den:?}"
        );
    }
}

#[test]
fn canonical_state_space_matches_rk4_block_diagram_first_order_lag() {
    let tau = 0.5_f64;
    let dt = 0.01_f64;
    let steps = 400_usize;
    let t_end = steps as f64 * dt;

    let mut diagram = BlockDiagram::new(8);
    let step_blk = diagram
        .add_block(BlockKind::Step {
            t_step: 0.0,
            low: 0.0,
            high: 1.0,
        })
        .expect("step block");
    let lag_blk = diagram
        .add_block(BlockKind::FirstOrderLag {
            input: step_blk,
            tau,
            init: 0.0,
        })
        .expect("lag block");
    let _scope = diagram
        .add_block(BlockKind::Scope { input: lag_blk })
        .expect("scope block");

    let trace = diagram.simulate_rk4(dt, steps).expect("rk4 sim");
    let tf = TransferFunction::new(vec![1.0], vec![tau, 1.0]).expect("lag tf");
    let ss = to_state_space(&tf);
    let (lti_times, lti_values) = step_response(&ss, dt, t_end).expect("lti step_response");

    assert_eq!(trace.times.len(), lti_times.len());
    let mut max_err = 0.0_f64;
    for (i, ((&t_rk4, &(_, y_rk4)), (&t_lti, &y_lti))) in trace
        .times
        .iter()
        .zip(&trace.scope_samples[0])
        .zip(lti_times.iter().zip(&lti_values))
        .enumerate()
    {
        assert_close(t_rk4, t_lti, 1e-12, &format!("time[{i}]"));
        let err = (y_rk4 - y_lti).abs();
        if err > max_err {
            max_err = err;
        }
    }
    // For h = dt / tau = 0.02, global RK4 error is ~O(h^4) ≈ 1e-9.
    assert!(
        max_err < 1e-7,
        "RK4 vs canonical SS max error {max_err:.3e} exceeded 1e-7"
    );
}

#[test]
fn algebraic_interconnections_dc_gain_and_eval() {
    let g1 = TransferFunction::new(vec![1.0], vec![1.0, 1.0]).expect("g1");
    let g2 = TransferFunction::new(vec![2.0], vec![1.0, 3.0]).expect("g2");

    // series: 2 / ((s+1)(s+3)) = 2 / (s^2 + 4s + 3)
    let ser = g1.series(&g2).expect("series");
    assert_close(ser.num()[0], 2.0, 1e-15, "series num");
    assert_close(ser.den()[0], 1.0, 1e-15, "series den0");
    assert_close(ser.den()[1], 4.0, 1e-15, "series den1");
    assert_close(ser.den()[2], 3.0, 1e-15, "series den2");

    // parallel: (3s + 5) / (s^2 + 4s + 3)
    let par = g1.parallel(&g2).expect("parallel");
    assert_close(par.num()[0], 3.0, 1e-15, "parallel num0");
    assert_close(par.num()[1], 5.0, 1e-15, "parallel num1");
    assert_close(par.den()[1], 4.0, 1e-15, "parallel den1");
    assert_close(par.den()[2], 3.0, 1e-15, "parallel den2");

    // negative feedback: G/(1 + GH)
    let h = TransferFunction::new(vec![3.0], vec![1.0, 4.0]).expect("h");
    let g = TransferFunction::new(vec![2.0], vec![1.0, 1.0]).expect("g");
    let neg_fb = g.feedback(&h, -1.0).expect("negative feedback");
    // Expected: (2s + 8) / (s^2 + 5s + 10)
    assert_close(neg_fb.num()[0], 2.0, 1e-15, "neg fb num0");
    assert_close(neg_fb.num()[1], 8.0, 1e-15, "neg fb num1");
    assert_close(neg_fb.den()[0], 1.0, 1e-15, "neg fb den0");
    assert_close(neg_fb.den()[1], 5.0, 1e-15, "neg fb den1");
    assert_close(neg_fb.den()[2], 10.0, 1e-15, "neg fb den2");

    // positive feedback: G/(1 - GH) for G = 1/(s+2), H = 1 -> 1/(s+1)
    let gp = TransferFunction::new(vec![1.0], vec![1.0, 2.0]).expect("gp");
    let one = TransferFunction::new(vec![1.0], vec![1.0]).expect("unity");
    let pos_fb = gp.feedback(&one, 1.0).expect("positive feedback");
    assert_close(pos_fb.num()[0], 1.0, 1e-15, "pos fb num");
    assert_close(pos_fb.den()[0], 1.0, 1e-15, "pos fb den0");
    assert_close(pos_fb.den()[1], 1.0, 1e-15, "pos fb den1");

    // static feedthrough feedback: 2 / (1 + 2*0.5) = 1
    let g_static = TransferFunction::new(vec![2.0], vec![1.0]).expect("g_static");
    let h_static = TransferFunction::new(vec![0.5], vec![1.0]).expect("h_static");
    let static_fb = g_static.feedback(&h_static, -1.0).expect("static fb");
    assert_close(
        static_fb.dc_gain().expect("dc gain"),
        1.0,
        1e-15,
        "static fb dc gain",
    );

    // dc_gain regular, static, zero, and integrator.
    let tf_dc = TransferFunction::new(vec![3.0], vec![2.0, 6.0]).expect("tf_dc");
    assert_close(
        tf_dc.dc_gain().expect("regular dc gain"),
        0.5,
        1e-15,
        "regular dc gain",
    );
    let tf_zero = TransferFunction::new(vec![0.0], vec![1.0, 2.0]).expect("tf_zero");
    assert_close(
        tf_zero.dc_gain().expect("zero dc gain"),
        0.0,
        1e-15,
        "zero dc gain",
    );
    let tf_int = TransferFunction::new(vec![1.0], vec![1.0, 0.0]).expect("tf_int");
    assert_eq!(tf_int.dc_gain(), Err(LtiError::NoDcGain));

    // eval at complex s: for G(s) = (s + 2)/(s + 4) at s = 1 + 2j:
    // (3 + 2j)/(5 + 2j) = (19 + 4j)/29
    let tf_eval = TransferFunction::new(vec![1.0, 2.0], vec![1.0, 4.0]).expect("tf_eval");
    let val = tf_eval.eval(C64::new(1.0, 2.0));
    assert_close(val.re, 19.0 / 29.0, 1e-15, "eval re");
    assert_close(val.im, 4.0 / 29.0, 1e-15, "eval im");
    assert_close(val.abs(), (19.0_f64.hypot(4.0)) / 29.0, 1e-15, "eval abs");
    assert_close(val.arg(), 4.0_f64.atan2(19.0), 1e-15, "eval arg");
}

#[test]
fn c2d_zoh_static_gain_and_integrator() {
    // Static gain n == 0.
    let k_tf = TransferFunction::new(vec![3.5], vec![1.0]).expect("static gain");
    let k_ss = to_state_space(&k_tf);
    assert_eq!(k_ss.order(), 0);
    let k_dss = c2d_zoh(&k_ss, 0.1).expect("static c2d");
    assert_eq!(k_dss.order(), 0);
    assert_close(k_dss.d, 3.5, 1e-15, "static d");
    let (times, values) = step_response(&k_ss, 0.1, 0.5).expect("static step");
    assert_eq!(times.len(), values.len());
    for &y in &values {
        assert_close(y, 3.5, 1e-15, "static step value");
    }

    // Pure integrator 1/s: ad = [1], bd*c = [dt], step response = t.
    let int_tf = TransferFunction::new(vec![1.0], vec![1.0, 0.0]).expect("integrator");
    let int_ss = to_state_space(&int_tf);
    let dt = 0.05_f64;
    let int_dss = c2d_zoh(&int_ss, dt).expect("integrator c2d");
    assert_close(int_dss.ad[0], 1.0, 1e-14, "integrator ad");
    assert_close(int_dss.bd[0] * int_dss.c[0], dt, 1e-14, "integrator bd*c");
    let (times, values) = step_response(&int_ss, dt, 1.0).expect("integrator step");
    for (&t, &y) in times.iter().zip(&values) {
        assert_close(y, t, 1e-12, "integrator step y == t");
    }
}

#[test]
fn bode_phase_unwraps_continuously_and_handles_zero_magnitude() {
    // 1 / (s + 1)^3: phase decreases monotonically from ~0 deg toward -270 deg.
    let tf = TransferFunction::new(vec![1.0], vec![1.0, 3.0, 3.0, 1.0]).expect("triple lag");
    let n = 400_usize;
    let log_min = -2.0_f64;
    let log_max = 3.0_f64;
    let freqs: Vec<f64> = (0..n)
        .map(|i| 10.0_f64.powf(log_min + (log_max - log_min) * (i as f64) / ((n - 1) as f64)))
        .collect();

    let pts = bode(&tf, &freqs).expect("bode triple lag");
    assert_eq!(pts.len(), n);
    assert!(pts[0].phase_deg > -2.0 && pts[0].phase_deg < 0.0);
    assert!(pts[n - 1].phase_deg < -269.0 && pts[n - 1].phase_deg > -271.0);
    for w in pts.windows(2) {
        let delta = w[1].phase_deg - w[0].phase_deg;
        assert!(
            delta <= 0.0,
            "expected monotonically decreasing phase, got delta={delta}"
        );
        assert!(
            delta.abs() < 20.0,
            "unexpected phase jump across adjacent samples: {delta} deg"
        );
    }

    // Notch filter (s^2 + 1) / (s^2 + s + 1) has exact transmission zero at w = 1.0.
    let notch = TransferFunction::new(vec![1.0, 0.0, 1.0], vec![1.0, 1.0, 1.0]).expect("notch");
    let pts = bode(&notch, &[0.5, 1.0, 2.0]).expect("bode notch");
    assert!(pts[1].mag_db.is_infinite() && pts[1].mag_db.is_sign_negative());
    assert!(pts[1].phase_deg.is_finite());
}

#[test]
fn complex_arithmetic_and_smith_division() {
    let a = C64::new(3.0, 4.0);
    let b = C64::new(1.0, -2.0);
    assert_eq!(a + b, C64::new(4.0, 2.0));
    assert_eq!(a - b, C64::new(2.0, 6.0));
    assert_eq!(a * b, C64::new(11.0, -2.0));
    assert_eq!(a.conj(), C64::new(3.0, -4.0));
    assert_close(a.abs(), 5.0, 1e-15, "C64 abs");

    let q = a / b; // (3+4j)(1+2j)/5 = (-5+10j)/5 = -1+2j
    assert_close(q.re, -1.0, 1e-15, "C64 div re");
    assert_close(q.im, 2.0, 1e-15, "C64 div im");

    // Large magnitude ratio where naive formula would overflow f64.
    let big_num = C64::new(1e200, 1e200);
    let big_den = C64::new(1e200, -1e200);
    let big_q = big_num / big_den;
    assert!(big_q.is_finite());
    assert_close(big_q.re, 0.0, 1e-14, "smith div re");
    assert_close(big_q.im, 1.0, 1e-14, "smith div im");
}

#[test]
fn invalid_inputs_are_rejected() {
    // Improper transfer functions.
    assert!(matches!(
        TransferFunction::new(vec![1.0, 0.0], vec![1.0]),
        Err(LtiError::ImproperTransferFunction { .. })
    ));
    assert!(matches!(
        TransferFunction::new(vec![1.0, 2.0, 3.0], vec![1.0, 1.0]),
        Err(LtiError::ImproperTransferFunction { .. })
    ));

    // NaN / infinite coefficients.
    assert_eq!(
        TransferFunction::new(vec![f64::NAN], vec![1.0, 1.0]),
        Err(LtiError::NonFiniteCoefficient)
    );
    assert_eq!(
        TransferFunction::new(vec![1.0], vec![1.0, f64::INFINITY]),
        Err(LtiError::NonFiniteCoefficient)
    );
    assert_eq!(
        TransferFunction::new(vec![f64::NEG_INFINITY], vec![1.0]),
        Err(LtiError::NonFiniteCoefficient)
    );

    // Zero-leading denominator.
    assert_eq!(
        TransferFunction::new(vec![1.0], vec![0.0, 1.0]),
        Err(LtiError::ZeroLeadingDenominator)
    );
    assert_eq!(
        TransferFunction::new(vec![1.0], vec![0.0]),
        Err(LtiError::ZeroLeadingDenominator)
    );

    // Empty polynomials.
    assert_eq!(
        TransferFunction::new(vec![], vec![1.0]),
        Err(LtiError::EmptyPolynomial)
    );
    assert_eq!(
        TransferFunction::new(vec![1.0], vec![]),
        Err(LtiError::EmptyPolynomial)
    );

    // Degree > MAX_ORDER (16).
    let mut too_high = vec![0.0; MAX_ORDER + 2];
    too_high[0] = 1.0;
    too_high[MAX_ORDER + 1] = 1.0;
    assert_eq!(
        TransferFunction::new(vec![1.0], too_high.clone()),
        Err(LtiError::DegreeExceeded {
            degree: MAX_ORDER + 1,
            max: MAX_ORDER,
        })
    );
    assert_eq!(
        routh_hurwitz(&too_high),
        Err(LtiError::DegreeExceeded {
            degree: MAX_ORDER + 1,
            max: MAX_ORDER,
        })
    );

    // Routh-Hurwitz invalid inputs.
    assert_eq!(routh_hurwitz(&[]), Err(LtiError::EmptyPolynomial));
    assert_eq!(
        routh_hurwitz(&[0.0, 1.0]),
        Err(LtiError::ZeroLeadingDenominator)
    );
    assert_eq!(
        routh_hurwitz(&[1.0, f64::NAN, 1.0]),
        Err(LtiError::NonFiniteCoefficient)
    );

    // Order overflow through series composition.
    let mut order_9_den = vec![0.0; 10];
    order_9_den[0] = 1.0;
    order_9_den[9] = 1.0;
    let tf9 = TransferFunction::new(vec![1.0], order_9_den).expect("order 9");
    assert!(matches!(
        tf9.series(&tf9),
        Err(LtiError::DegreeExceeded { .. })
    ));

    // Feedback invalid sign and algebraic loop.
    let one = TransferFunction::new(vec![1.0], vec![1.0]).expect("one");
    assert!(matches!(
        one.feedback(&one, 0.0),
        Err(LtiError::InvalidFeedbackSign { .. })
    ));
    assert_eq!(one.feedback(&one, 1.0), Err(LtiError::AlgebraicLoop));

    // StateSpace / c2d_zoh / step_response invalid inputs.
    assert!(matches!(
        StateSpace::new(vec![1.0, 2.0], vec![1.0], vec![1.0], 0.0, 1),
        Err(LtiError::InvalidDimension { .. })
    ));
    assert_eq!(
        StateSpace::new(vec![f64::NAN], vec![1.0], vec![1.0], 0.0, 1),
        Err(LtiError::NonFiniteCoefficient)
    );
    let lag = TransferFunction::new(vec![1.0], vec![1.0, 1.0]).expect("lag");
    let ss = to_state_space(&lag);
    for bad_dt in [0.0, -0.01, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            c2d_zoh(&ss, bad_dt),
            Err(LtiError::InvalidTimeStep { .. })
        ));
        assert!(matches!(
            step_response(&ss, bad_dt, 1.0),
            Err(LtiError::InvalidTimeStep { .. })
        ));
    }
    for bad_t_end in [0.0, -1.0, 0.05, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            step_response(&ss, 0.1, bad_t_end),
            Err(LtiError::InvalidDuration { .. })
        ));
    }

    // DiscreteStateSpace::step validation.
    let dss = c2d_zoh(&ss, 0.1).expect("dss");
    assert!(matches!(
        dss.step(&mut [], 1.0),
        Err(LtiError::InvalidDimension { .. })
    ));
    assert_eq!(
        dss.step(&mut [0.0], f64::NAN),
        Err(LtiError::NonFiniteCoefficient)
    );

    // Bode and stability_margins invalid frequencies / grid.
    for bad_w in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            bode(&lag, &[bad_w]),
            Err(LtiError::InvalidFrequency { .. })
        ));
    }
    assert!(matches!(
        stability_margins(&lag, 0.0, 10.0, 100),
        Err(LtiError::InvalidFrequencyGrid { .. })
    ));
    assert!(matches!(
        stability_margins(&lag, 10.0, 1.0, 100),
        Err(LtiError::InvalidFrequencyGrid { .. })
    ));
    assert!(matches!(
        stability_margins(&lag, 0.1, 10.0, 1),
        Err(LtiError::InvalidFrequencyGrid { .. })
    ));
    assert!(matches!(
        stability_margins(&lag, f64::NAN, 10.0, 100),
        Err(LtiError::InvalidFrequencyGrid { .. })
    ));

    // LtiError Display works cleanly.
    let msg = LtiError::ZeroLeadingDenominator.to_string();
    assert!(!msg.is_empty());
}

#[test]
fn discrete_state_space_step_validates_dimensions_and_finiteness() {
    // Exact repro from review: empty matrices with n = 2 must return InvalidDimension, not panic.
    let empty_n2 = DiscreteStateSpace {
        n: 2,
        ad: vec![],
        bd: vec![],
        c: vec![],
        d: 0.0,
        dt: 0.1,
    };
    let mut state = [1.0, 2.0];
    assert_eq!(
        empty_n2.step(&mut state, 1.0),
        Err(LtiError::InvalidDimension {
            expected: 4,
            got: 0,
        })
    );
    assert_eq!(state, [1.0, 2.0]);

    // Mismatched ad length (shorter and longer).
    for (bad_ad, got) in [(vec![1.0, 0.0, 0.0], 3), (vec![0.0; 5], 5)] {
        let dss = DiscreteStateSpace {
            n: 2,
            ad: bad_ad,
            bd: vec![0.0, 1.0],
            c: vec![1.0, 0.0],
            d: 0.0,
            dt: 0.1,
        };
        let mut s = [0.5, -0.5];
        assert_eq!(
            dss.step(&mut s, 1.0),
            Err(LtiError::InvalidDimension { expected: 4, got })
        );
        assert_eq!(s, [0.5, -0.5]);
    }

    // Mismatched bd length (shorter and longer).
    for (bad_bd, got) in [(vec![1.0], 1), (vec![1.0, 2.0, 3.0], 3)] {
        let dss = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, 0.0, 1.0],
            bd: bad_bd,
            c: vec![1.0, 0.0],
            d: 0.0,
            dt: 0.1,
        };
        let mut s = [0.5, -0.5];
        assert_eq!(
            dss.step(&mut s, 1.0),
            Err(LtiError::InvalidDimension { expected: 2, got })
        );
        assert_eq!(s, [0.5, -0.5]);
    }

    // Mismatched c length (shorter and longer must both fail instead of silently zipping).
    for (bad_c, got) in [(vec![1.0], 1), (vec![1.0, 2.0, 3.0], 3)] {
        let dss = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, 0.0, 1.0],
            bd: vec![0.0, 1.0],
            c: bad_c,
            d: 0.0,
            dt: 0.1,
        };
        let mut s = [0.5, -0.5];
        assert_eq!(
            dss.step(&mut s, 1.0),
            Err(LtiError::InvalidDimension { expected: 2, got })
        );
        assert_eq!(s, [0.5, -0.5]);
    }

    // n == 0 with non-empty matrix/vector fields.
    assert_eq!(
        DiscreteStateSpace {
            n: 0,
            ad: vec![0.0],
            bd: vec![],
            c: vec![],
            d: 1.0,
            dt: 0.1,
        }
        .step(&mut [], 1.0),
        Err(LtiError::InvalidDimension {
            expected: 0,
            got: 1,
        })
    );
    assert_eq!(
        DiscreteStateSpace {
            n: 0,
            ad: vec![],
            bd: vec![0.0],
            c: vec![],
            d: 1.0,
            dt: 0.1,
        }
        .step(&mut [], 1.0),
        Err(LtiError::InvalidDimension {
            expected: 0,
            got: 1,
        })
    );
    assert_eq!(
        DiscreteStateSpace {
            n: 0,
            ad: vec![],
            bd: vec![],
            c: vec![0.0],
            d: 1.0,
            dt: 0.1,
        }
        .step(&mut [], 1.0),
        Err(LtiError::InvalidDimension {
            expected: 0,
            got: 1,
        })
    );

    // checked_mul overflow on n * n.
    for huge_n in [usize::MAX, 1usize << (usize::BITS / 2)] {
        let dss = DiscreteStateSpace {
            n: huge_n,
            ad: vec![],
            bd: vec![],
            c: vec![],
            d: 0.0,
            dt: 0.1,
        };
        assert_eq!(dss.step(&mut [], 1.0), Err(LtiError::NumericalOverflow));
    }

    // Non-finite ad, bd, c, d entries.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut s = [1.0, 2.0];
        let bad_ad = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, bad, 1.0],
            bd: vec![0.0, 1.0],
            c: vec![1.0, 0.0],
            d: 0.0,
            dt: 0.1,
        };
        assert_eq!(
            bad_ad.step(&mut s, 0.0),
            Err(LtiError::NonFiniteCoefficient)
        );
        assert_eq!(s, [1.0, 2.0]);

        let bad_bd = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, 0.0, 1.0],
            bd: vec![0.0, bad],
            c: vec![1.0, 0.0],
            d: 0.0,
            dt: 0.1,
        };
        assert_eq!(
            bad_bd.step(&mut s, 0.0),
            Err(LtiError::NonFiniteCoefficient)
        );
        assert_eq!(s, [1.0, 2.0]);

        let bad_c = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, 0.0, 1.0],
            bd: vec![0.0, 1.0],
            c: vec![1.0, bad],
            d: 0.0,
            dt: 0.1,
        };
        assert_eq!(bad_c.step(&mut s, 0.0), Err(LtiError::NonFiniteCoefficient));
        assert_eq!(s, [1.0, 2.0]);

        let bad_d = DiscreteStateSpace {
            n: 2,
            ad: vec![1.0, 0.0, 0.0, 1.0],
            bd: vec![0.0, 1.0],
            c: vec![1.0, 0.0],
            d: bad,
            dt: 0.1,
        };
        assert_eq!(bad_d.step(&mut s, 0.0), Err(LtiError::NonFiniteCoefficient));
        assert_eq!(s, [1.0, 2.0]);
    }

    // Valid hand-constructed model still steps accurately.
    let valid = DiscreteStateSpace {
        n: 2,
        ad: vec![1.0, 0.5, 0.0, 1.0],
        bd: vec![0.25, 0.5],
        c: vec![2.0, -1.0],
        d: 3.0,
        dt: 0.1,
    };
    let mut s = [1.0, 2.0];
    let y = valid.step(&mut s, 2.0).expect("valid step");
    assert_close(y, 6.0, 1e-15, "valid dss y");
    assert_close(s[0], 2.5, 1e-15, "valid dss x0");
    assert_close(s[1], 3.0, 1e-15, "valid dss x1");
}
