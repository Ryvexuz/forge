//! Integration tests for step-response metrics and tracking error integrals.

use block_sim::graph_bridge::{self as gb, GraphTrace};
use block_sim::metrics::{
    MetricsError, StepResponseMetrics, StepResponseSpec, TrackingIntegrals, analyze_graph_channel,
    analyze_step_response, graph_channel_integrals, tracking_error_integrals,
};
use nodegraph::graph::{Graph, NodeId, Position};
use nodegraph::kind::KindRegistry;
use nodegraph::value::Value::{self, F64, Text};

fn uniform_times(t0: f64, dt: f64, steps: usize) -> Vec<f64> {
    (0..=steps).map(|i| t0 + i as f64 * dt).collect()
}

fn first_order_step(times: &[f64], t0: f64, tau: f64, y0: f64, y_inf: f64) -> Vec<f64> {
    let delta = y_inf - y0;
    times
        .iter()
        .map(|&t| y0 + delta * (1.0 - (-(t - t0) / tau).exp()))
        .collect()
}

fn underdamped_second_order_step(
    times: &[f64],
    t0: f64,
    omega_n: f64,
    zeta: f64,
    y0: f64,
    y_inf: f64,
) -> Vec<f64> {
    assert!(zeta > 0.0 && zeta < 1.0);
    let beta = (1.0 - zeta * zeta).sqrt();
    let omega_d = omega_n * beta;
    let delta = y_inf - y0;
    times
        .iter()
        .map(|&t| {
            let dt = t - t0;
            let env = (-zeta * omega_n * dt).exp();
            let norm = 1.0 - env * ((omega_d * dt).cos() + (zeta / beta) * (omega_d * dt).sin());
            y0 + delta * norm
        })
        .collect()
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: actual={actual:.12}, expected={expected:.12}, diff={:.3e} > tol={tol:.3e}",
        (actual - expected).abs()
    );
}

#[test]
fn step_response_spec_defaults() {
    let spec = StepResponseSpec::new(42.0);
    assert_eq!(spec.initial_value, None);
    assert_eq!(spec.target_value, 42.0);
    assert_eq!(spec.settling_band_fraction, 0.02);
    assert_eq!(spec.rise_low_fraction, 0.10);
    assert_eq!(spec.rise_high_fraction, 0.90);
}

#[test]
fn first_order_step_matches_analytic_metrics() {
    let tau = 0.5_f64;
    let dt = 0.001_f64;
    let steps = 5000_usize; // T = 5.0 s = 10 * tau
    let t_end = steps as f64 * dt;
    let times = uniform_times(0.0, dt, steps);
    let values = first_order_step(&times, 0.0, tau, 0.0, 1.0);

    let m = analyze_step_response(&times, &values, &StepResponseSpec::new(1.0)).unwrap();

    assert_eq!(m.initial_value, 0.0);
    assert_eq!(m.target_value, 1.0);
    assert_close(m.steady_state_value, 1.0 - (-t_end / tau).exp(), 1e-12, "ss_value");
    assert_close(m.steady_state_error, (-t_end / tau).exp(), 1e-12, "ss_error");
    assert_eq!(m.percent_overshoot, 0.0);
    assert_close(m.peak_value, m.steady_state_value, 1e-12, "peak_value");
    assert_close(m.peak_time, t_end, 1e-12, "peak_time");

    let rise_exact = tau * 9.0_f64.ln();
    let settle_exact = tau * 50.0_f64.ln();
    assert_close(m.rise_time.expect("rise_time"), rise_exact, 1e-4, "rise_time");
    assert_close(
        m.settling_time.expect("settling_time"),
        settle_exact,
        1e-4,
        "settling_time",
    );

    // Custom 5% settling band and 20%-80% rise thresholds.
    let custom = StepResponseSpec {
        initial_value: Some(0.0),
        target_value: 1.0,
        settling_band_fraction: 0.05,
        rise_low_fraction: 0.20,
        rise_high_fraction: 0.80,
    };
    let mc = analyze_step_response(&times, &values, &custom).unwrap();
    assert_close(
        mc.rise_time.expect("custom rise_time"),
        tau * 4.0_f64.ln(),
        1e-4,
        "custom rise_time",
    );
    assert_close(
        mc.settling_time.expect("custom settling_time"),
        tau * 20.0_f64.ln(),
        1e-4,
        "custom settling_time",
    );
}

#[test]
fn underdamped_second_order_step_matches_analytic_metrics() {
    let omega_n = 4.0_f64;
    let zeta = 0.3_f64;
    let beta = (1.0 - zeta * zeta).sqrt();
    let omega_d = omega_n * beta;
    let dt = 0.0005_f64;
    let steps = 12_000_usize; // T = 6.0 s
    let times = uniform_times(0.0, dt, steps);
    let values = underdamped_second_order_step(&times, 0.0, omega_n, zeta, 0.0, 1.0);

    let m = analyze_step_response(&times, &values, &StepResponseSpec::new(1.0)).unwrap();

    let tp_exact = std::f64::consts::PI / omega_d;
    let mp_exact = 100.0 * (-zeta * std::f64::consts::PI / beta).exp();
    let peak_exact = 1.0 + mp_exact / 100.0;

    assert_close(m.peak_time, tp_exact, dt, "peak_time");
    assert_close(m.percent_overshoot, mp_exact, 1e-3, "percent_overshoot");
    assert_close(m.peak_value, peak_exact, 1e-4, "peak_value");

    let tr = m.rise_time.expect("rise_time");
    assert!(tr > 0.0 && tr < tp_exact, "rise_time {tr} must precede peak_time {tp_exact}");

    let ts = m.settling_time.expect("settling_time");
    // Envelope upper bound: exp(-zeta * omega_n * t) / beta <= 0.02.
    let envelope_bound = (1.0 / (0.02 * beta)).ln() / (zeta * omega_n);
    assert!(
        ts > tp_exact && ts <= envelope_bound,
        "settling_time {ts} outside ({tp_exact}, {envelope_bound}]"
    );

    // At the computed settling time, the analytic response is on the 2% band edge
    // and stays within the band for every sample thereafter.
    let y_at_ts = underdamped_second_order_step(&[ts], 0.0, omega_n, zeta, 0.0, 1.0)[0];
    assert_close((y_at_ts - 1.0).abs(), 0.02, 1e-3, "|y(ts) - target|");
    for (&t, &v) in times.iter().zip(&values) {
        if t > ts + dt {
            assert!(
                (v - 1.0).abs() <= 0.02,
                "sample at t={t} exited 2% band after ts={ts}: v={v}"
            );
        }
    }
}

#[test]
fn negative_step_is_symmetric_with_positive_step() {
    let omega_n = 3.5_f64;
    let zeta = 0.25_f64;
    let dt = 0.001_f64;
    let steps = 8000_usize; // T = 8.0 s
    let times = uniform_times(0.0, dt, steps);

    // Positive step 2.0 -> 10.0 vs negative step 10.0 -> 2.0.
    let pos_vals = underdamped_second_order_step(&times, 0.0, omega_n, zeta, 2.0, 10.0);
    let neg_vals = underdamped_second_order_step(&times, 0.0, omega_n, zeta, 10.0, 2.0);

    let pos = analyze_step_response(&times, &pos_vals, &StepResponseSpec::new(10.0)).unwrap();
    let neg = analyze_step_response(&times, &neg_vals, &StepResponseSpec::new(2.0)).unwrap();

    assert_eq!(neg.initial_value, 10.0);
    assert_eq!(neg.target_value, 2.0);
    assert!(
        neg.peak_value < neg.target_value,
        "underdamped negative step should undershoot target: peak={}, target={}",
        neg.peak_value,
        neg.target_value
    );
    assert_close(neg.peak_time, pos.peak_time, 1e-12, "peak_time symmetry");
    assert_close(
        neg.percent_overshoot,
        pos.percent_overshoot,
        1e-10,
        "overshoot symmetry",
    );
    assert_close(
        neg.rise_time.expect("neg rise_time"),
        pos.rise_time.expect("pos rise_time"),
        1e-10,
        "rise_time symmetry",
    );
    assert_close(
        neg.settling_time.expect("neg settling_time"),
        pos.settling_time.expect("pos settling_time"),
        1e-10,
        "settling_time symmetry",
    );
    assert_close(
        neg.steady_state_error,
        -pos.steady_state_error,
        1e-11,
        "ss_error antisymmetry",
    );

    // First-order negative step has zero overshoot and identical rise/settling times.
    let fo_neg = first_order_step(&times, 0.0, 0.4, 10.0, 2.0);
    let fo_m = analyze_step_response(&times, &fo_neg, &StepResponseSpec::new(2.0)).unwrap();
    assert_eq!(fo_m.percent_overshoot, 0.0);
    assert_close(
        fo_m.rise_time.expect("fo_neg rise_time"),
        0.4 * 9.0_f64.ln(),
        1e-4,
        "fo_neg rise_time",
    );
    assert_close(
        fo_m.settling_time.expect("fo_neg settling_time"),
        0.4 * 50.0_f64.ln(),
        1e-4,
        "fo_neg settling_time",
    );
}

#[test]
fn non_settling_and_incomplete_rise_return_none() {
    // Undamped cosine never settles inside the 2% band.
    let times = uniform_times(0.0, 0.01, 2000);
    let osc: Vec<f64> = times.iter().map(|&t| 1.0 - t.cos()).collect();
    let m_osc = analyze_step_response(&times, &osc, &StepResponseSpec::new(1.0)).unwrap();
    assert_eq!(m_osc.settling_time, None);
    assert!(m_osc.rise_time.is_some());

    // First-order step truncated at 50% crosses 10% but neither 90% nor the 2% band.
    let tau = 1.0_f64;
    let short_times = uniform_times(0.0, 0.005, (tau * 2.0_f64.ln() / 0.005) as usize);
    let short_vals = first_order_step(&short_times, 0.0, tau, 0.0, 1.0);
    let m_short =
        analyze_step_response(&short_times, &short_vals, &StepResponseSpec::new(1.0)).unwrap();
    assert_eq!(m_short.rise_time, None);
    assert_eq!(m_short.settling_time, None);
    assert_eq!(m_short.percent_overshoot, 0.0);

    // Constant steady offset below 10% crosses neither rise threshold nor settling band.
    let flat_times = vec![0.0, 1.0, 2.0];
    let flat_vals = vec![0.0, 0.05, 0.05];
    let m_flat = analyze_step_response(&flat_times, &flat_vals, &StepResponseSpec::new(1.0)).unwrap();
    assert_eq!(m_flat.rise_time, None);
    assert_eq!(m_flat.settling_time, None);
    assert_close(m_flat.steady_state_error, 0.95, 1e-12, "flat ss_error");
}

#[test]
fn linear_interpolation_and_nonzero_t0_shift() {
    // Exact piecewise-linear ramp: rises from 0 to 1 over t in [0, 1], then holds.
    let t = vec![0.0, 1.0, 2.0];
    let y = vec![0.0, 1.0, 1.0];
    let m = analyze_step_response(&t, &y, &StepResponseSpec::new(1.0)).unwrap();
    assert_close(m.rise_time.expect("ramp rise"), 0.80, 1e-12, "ramp rise_time");
    assert_close(
        m.settling_time.expect("ramp settle"),
        0.98,
        1e-12,
        "ramp settling_time",
    );
    assert_eq!(m.percent_overshoot, 0.0);

    // Shifting times by t0 = 10.0 yields the exact same elapsed peak/rise/settling times.
    let t0 = 10.0_f64;
    let tau = 0.5_f64;
    let dt = 0.001_f64;
    let steps = 5000_usize;
    let times0 = uniform_times(0.0, dt, steps);
    let times_shifted = uniform_times(t0, dt, steps);
    let values = first_order_step(&times_shifted, t0, tau, 0.0, 1.0);

    let m0 = analyze_step_response(&times0, &values, &StepResponseSpec::new(1.0)).unwrap();
    let ms = analyze_step_response(&times_shifted, &values, &StepResponseSpec::new(1.0)).unwrap();
    assert_close(
        ms.rise_time.expect("shifted rise"),
        m0.rise_time.expect("base rise"),
        1e-12,
        "t0 rise invariance",
    );
    assert_close(
        ms.settling_time.expect("shifted settle"),
        m0.settling_time.expect("base settle"),
        1e-12,
        "t0 settle elapsed invariance",
    );
    assert_close(ms.peak_time, m0.peak_time, 1e-12, "t0 peak elapsed invariance");

    // Explicit initial_value overrides values[0].
    let spec = StepResponseSpec {
        initial_value: Some(0.0),
        target_value: 2.0,
        ..StepResponseSpec::new(2.0)
    };
    let explicit_m = analyze_step_response(&[0.0, 1.0, 2.0], &[0.5, 2.0, 2.0], &spec).unwrap();
    assert_eq!(explicit_m.initial_value, 0.0);
    assert_eq!(explicit_m.target_value, 2.0);
    assert_eq!(explicit_m.percent_overshoot, 0.0);
}

#[test]
fn tracking_integrals_match_analytic_constant_and_ramp_errors() {
    let t0 = 2.0_f64;
    let t_dur = 4.0_f64;
    let dt = 0.001_f64;
    let steps = (t_dur / dt) as usize;
    let times = uniform_times(t0, dt, steps);

    // Zero error.
    let z_ref: Vec<f64> = times.iter().map(|&t| (t * 0.7).sin()).collect();
    let z = tracking_error_integrals(&times, &z_ref, &z_ref).unwrap();
    assert_eq!(z.iae, 0.0);
    assert_eq!(z.ise, 0.0);
    assert_eq!(z.itae, 0.0);
    assert_close(z.duration, t_dur, 1e-12, "zero duration");

    // Constant error e(t) = c (test negative sign to verify |e|).
    let c = -3.0_f64;
    let reference: Vec<f64> = times.iter().map(|&t| 5.0 + 0.2 * t).collect();
    let measured: Vec<f64> = reference.iter().map(|&r| r - c).collect();
    let ic = tracking_error_integrals(&times, &reference, &measured).unwrap();
    assert_close(ic.duration, t_dur, 1e-12, "const duration");
    assert_close(ic.iae, c.abs() * t_dur, 1e-10, "const IAE");
    assert_close(ic.ise, c * c * t_dur, 1e-10, "const ISE");
    assert_close(ic.itae, c.abs() * t_dur * t_dur / 2.0, 1e-10, "const ITAE");

    // Constant error on a non-uniform time grid is still exact for trapezoid rule.
    let irreg_t = vec![1.0, 1.1, 1.7, 2.0, 3.5, 5.0];
    let irreg_dur = 4.0;
    let irreg_ref = vec![2.5; irreg_t.len()];
    let irreg_meas = vec![0.5; irreg_t.len()];
    let ir = tracking_error_integrals(&irreg_t, &irreg_ref, &irreg_meas).unwrap();
    assert_close(ir.duration, irreg_dur, 1e-12, "irreg duration");
    assert_close(ir.iae, 2.0 * irreg_dur, 1e-12, "irreg IAE");
    assert_close(ir.ise, 4.0 * irreg_dur, 1e-12, "irreg ISE");
    assert_close(ir.itae, 2.0 * irreg_dur * irreg_dur / 2.0, 1e-12, "irreg ITAE");

    // Linear ramp error e(t) = a * (t - t0), with negative slope a = -2.5.
    let a = -2.5_f64;
    let ramp_ref = vec![10.0; times.len()];
    let ramp_meas: Vec<f64> = times
        .iter()
        .zip(&ramp_ref)
        .map(|(&t, &r)| r - a * (t - t0))
        .collect();
    let iramp: TrackingIntegrals =
        tracking_error_integrals(&times, &ramp_ref, &ramp_meas).unwrap();
    assert_close(iramp.duration, t_dur, 1e-12, "ramp duration");
    assert_close(iramp.iae, a.abs() * t_dur.powi(2) / 2.0, 1e-10, "ramp IAE");
    assert_close(iramp.ise, a * a * t_dur.powi(3) / 3.0, 1e-4, "ramp ISE");
    assert_close(iramp.itae, a.abs() * t_dur.powi(3) / 3.0, 1e-4, "ramp ITAE");
}

#[test]
fn step_response_error_cases() {
    let valid_t = vec![0.0, 1.0, 2.0];
    let valid_v = vec![0.0, 0.5, 1.0];
    let spec = StepResponseSpec::new(1.0);

    // Length mismatch.
    assert_eq!(
        analyze_step_response(&valid_t, &[0.0, 1.0], &spec),
        Err(MetricsError::LengthMismatch {
            times: 3,
            values: 2
        })
    );

    // Too few samples (0 and 1).
    assert_eq!(
        analyze_step_response(&[], &[], &spec),
        Err(MetricsError::TooFewSamples)
    );
    assert_eq!(
        analyze_step_response(&[0.0], &[0.0], &spec),
        Err(MetricsError::TooFewSamples)
    );

    // Non-monotonic timestamps (duplicate and decreasing).
    assert_eq!(
        analyze_step_response(&[0.0, 1.0, 1.0], &valid_v, &spec),
        Err(MetricsError::NonMonotonicTime { index: 2 })
    );
    assert_eq!(
        analyze_step_response(&[0.0, 2.0, 1.5], &valid_v, &spec),
        Err(MetricsError::NonMonotonicTime { index: 2 })
    );

    // Non-finite times and values.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            analyze_step_response(&[0.0, bad, 2.0], &valid_v, &spec),
            Err(MetricsError::NonFiniteSample { index: 1 })
        );
        assert_eq!(
            analyze_step_response(&valid_t, &[0.0, 0.5, bad], &spec),
            Err(MetricsError::NonFiniteSample { index: 2 })
        );
        assert!(matches!(
            analyze_step_response(&valid_t, &valid_v, &StepResponseSpec::new(bad)),
            Err(MetricsError::NonFiniteSample { .. })
        ));
        let bad_init = StepResponseSpec {
            initial_value: Some(bad),
            ..StepResponseSpec::new(1.0)
        };
        assert!(matches!(
            analyze_step_response(&valid_t, &valid_v, &bad_init),
            Err(MetricsError::NonFiniteSample { .. })
        ));
    }

    // Invalid settling band fractions.
    for bad_band in [0.0, -0.05, 1.0, 1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let s = StepResponseSpec {
            settling_band_fraction: bad_band,
            ..StepResponseSpec::new(1.0)
        };
        let err = analyze_step_response(&valid_t, &valid_v, &s).unwrap_err();
        assert!(
            matches!(err, MetricsError::InvalidBand { .. }),
            "band {bad_band} returned {err:?}"
        );
    }

    // Invalid rise thresholds.
    for (low, high) in [
        (0.5, 0.5),
        (0.8, 0.2),
        (0.0, 0.9),
        (-0.1, 0.9),
        (0.1, 1.0),
        (0.1, 1.2),
        (f64::NAN, 0.9),
        (0.1, f64::NAN),
        (f64::INFINITY, 0.9),
        (0.1, f64::INFINITY),
    ] {
        let s = StepResponseSpec {
            rise_low_fraction: low,
            rise_high_fraction: high,
            ..StepResponseSpec::new(1.0)
        };
        let err = analyze_step_response(&valid_t, &valid_v, &s).unwrap_err();
        assert!(
            matches!(err, MetricsError::InvalidThreshold { .. }),
            "thresholds ({low}, {high}) returned {err:?}"
        );
    }

    // Degenerate step (default initial == target, explicit initial == target, overflow).
    assert_eq!(
        analyze_step_response(&valid_t, &[1.0, 1.0, 1.0], &StepResponseSpec::new(1.0)),
        Err(MetricsError::DegenerateStep)
    );
    let eq_init = StepResponseSpec {
        initial_value: Some(5.0),
        ..StepResponseSpec::new(5.0)
    };
    assert_eq!(
        analyze_step_response(&valid_t, &valid_v, &eq_init),
        Err(MetricsError::DegenerateStep)
    );
    let overflow_step = StepResponseSpec {
        initial_value: Some(-f64::MAX),
        ..StepResponseSpec::new(f64::MAX)
    };
    assert_eq!(
        analyze_step_response(&valid_t, &valid_v, &overflow_step),
        Err(MetricsError::DegenerateStep)
    );
}

#[test]
fn tracking_error_integrals_error_cases() {
    let t = vec![0.0, 1.0, 2.0];
    let r = vec![1.0, 1.0, 1.0];
    let y = vec![0.0, 0.5, 1.0];

    // Mismatched lengths (reference and measured).
    assert_eq!(
        tracking_error_integrals(&t, &[1.0, 1.0], &y),
        Err(MetricsError::LengthMismatch {
            times: 3,
            values: 2
        })
    );
    assert_eq!(
        tracking_error_integrals(&t, &r, &[0.0]),
        Err(MetricsError::LengthMismatch {
            times: 3,
            values: 1
        })
    );

    // Too few samples.
    assert_eq!(
        tracking_error_integrals(&[], &[], &[]),
        Err(MetricsError::TooFewSamples)
    );
    assert_eq!(
        tracking_error_integrals(&[0.0], &[1.0], &[0.0]),
        Err(MetricsError::TooFewSamples)
    );

    // Non-monotonic timestamps.
    assert_eq!(
        tracking_error_integrals(&[0.0, 1.0, 1.0], &r, &y),
        Err(MetricsError::NonMonotonicTime { index: 2 })
    );
    assert_eq!(
        tracking_error_integrals(&[0.0, 1.5, 1.0], &r, &y),
        Err(MetricsError::NonMonotonicTime { index: 2 })
    );

    // Non-finite samples in times, reference, and measured.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            tracking_error_integrals(&[bad, 1.0, 2.0], &r, &y),
            Err(MetricsError::NonFiniteSample { index: 0 })
        );
        assert_eq!(
            tracking_error_integrals(&t, &[1.0, bad, 1.0], &y),
            Err(MetricsError::NonFiniteSample { index: 1 })
        );
        assert_eq!(
            tracking_error_integrals(&t, &r, &[0.0, 0.5, bad]),
            Err(MetricsError::NonFiniteSample { index: 2 })
        );
    }
}

fn simulate_first_order_graph(tau: f64, dt: f64, steps: usize) -> GraphTrace {
    let mut registry = KindRegistry::new();
    gb::register_kinds(&mut registry).unwrap();
    let mut graph = Graph::new();

    let add = |g: &mut Graph, kind: &str, params: Vec<Value>| -> NodeId {
        let x = g.node_count() as f32 * 120.0;
        g.add_node(&registry, kind, params, Position { x, y: 0.0 })
            .unwrap()
    };

    let step = add(&mut graph, gb::STEP, vec![F64(0.0), F64(0.0), F64(1.0)]);
    let lag = add(&mut graph, gb::FIRST_ORDER_LAG, vec![F64(tau), F64(0.0)]);
    let ref_scope = add(&mut graph, gb::SCOPE, vec![Text("ref".into())]);
    let out_scope = add(&mut graph, gb::SCOPE, vec![Text("out".into())]);

    graph.connect(step, "out", lag, "in").unwrap();
    graph.connect(step, "out", ref_scope, "in").unwrap();
    graph.connect(lag, "out", out_scope, "in").unwrap();

    let compiled = gb::compile(&graph, 64).unwrap();
    compiled.simulate_rk4(dt, steps).unwrap()
}

#[test]
fn graph_trace_channel_metrics_and_integrals() {
    let tau = 0.5_f64;
    let dt = 0.002_f64;
    let steps = 2500_usize; // T = 5.0 s = 10 * tau
    let t_end = steps as f64 * dt;
    let trace = simulate_first_order_graph(tau, dt, steps);

    let m: StepResponseMetrics =
        analyze_graph_channel(&trace, "out", &StepResponseSpec::new(1.0)).unwrap();
    assert_eq!(m.initial_value, 0.0);
    assert_eq!(m.target_value, 1.0);
    assert_eq!(m.percent_overshoot, 0.0);
    assert_close(
        m.steady_state_value,
        1.0 - (-t_end / tau).exp(),
        1e-8,
        "graph ss_value",
    );
    assert_close(
        m.rise_time.expect("graph rise_time"),
        tau * 9.0_f64.ln(),
        1e-4,
        "graph rise_time",
    );
    assert_close(
        m.settling_time.expect("graph settling_time"),
        tau * 50.0_f64.ln(),
        1e-4,
        "graph settling_time",
    );

    // Analytic tracking integrals for e(t) = exp(-t / tau) on [0, T].
    let exp_1 = (-t_end / tau).exp();
    let exp_2 = (-2.0 * t_end / tau).exp();
    let iae_exact = tau * (1.0 - exp_1);
    let ise_exact = 0.5 * tau * (1.0 - exp_2);
    let itae_exact = tau * tau * (1.0 - (1.0 + t_end / tau) * exp_1);

    let integrals = graph_channel_integrals(&trace, "ref", "out").unwrap();
    assert_close(integrals.duration, t_end, 1e-12, "graph duration");
    assert_close(integrals.iae, iae_exact, 1e-5, "graph IAE");
    assert_close(integrals.ise, ise_exact, 1e-5, "graph ISE");
    assert_close(integrals.itae, itae_exact, 1e-5, "graph ITAE");

    // Missing channel errors on both graph helpers.
    assert_eq!(
        analyze_graph_channel(&trace, "absent", &StepResponseSpec::new(1.0)),
        Err(MetricsError::MissingChannel {
            label: "absent".into()
        })
    );
    assert_eq!(
        graph_channel_integrals(&trace, "missing_ref", "out"),
        Err(MetricsError::MissingChannel {
            label: "missing_ref".into()
        })
    );
    assert_eq!(
        graph_channel_integrals(&trace, "ref", "missing_out"),
        Err(MetricsError::MissingChannel {
            label: "missing_out".into()
        })
    );
}
