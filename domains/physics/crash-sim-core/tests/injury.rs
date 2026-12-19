//! Tests for `crash_sim_core::injury`: HIC15 / HIC36, the 3 ms clip and the EN 1317 ASI.

use std::f64::consts::PI;

use crash_sim_core::injury::{
    asi, clip_3ms, hic, hic15, hic36, HicResult, InjuryError, ASI_LIMIT_Y_G, ASI_LIMIT_Z_G,
};
use crash_sim_core::pulse::PulseError;

fn rel_close(got: f64, want: f64, tol: f64) -> bool {
    ((got - want) / want).abs() <= tol
}

/// `steps + 1` samples of `level` g: a plateau lasting `steps * dt`.
fn constant(level: f64, steps: usize) -> Vec<f64> {
    vec![level; steps + 1]
}

/// Half-sine `amp * sin(pi t / dur)` sampled at `t = i * dt` for `i = 0..=steps`.
fn half_sine(amp: f64, steps: usize, dt: f64) -> Vec<f64> {
    let dur = steps as f64 * dt;
    (0..=steps)
        .map(|i| amp * (PI * i as f64 * dt / dur).sin())
        .collect()
}

/// Closed-form HIC of a centred window of length `tau` on a half-sine of amplitude `amp`
/// and duration `dur`: `tau * [(2 amp dur / (pi tau)) sin(pi tau / (2 dur))]^2.5`.
fn half_sine_hic_of_tau(amp: f64, dur: f64, tau: f64) -> f64 {
    let mean = 2.0 * amp * dur / (PI * tau) * (PI * tau / (2.0 * dur)).sin();
    tau * mean.powf(2.5)
}

/// Reference HIC for a half-sine: the best centred window (optimal for a symmetric
/// unimodal pulse) with length up to `min(dur, window)`, found by a dense scan then a
/// golden-section refinement of the closed form.
fn half_sine_hic_reference(amp: f64, dur: f64, window: f64) -> f64 {
    let hi = dur.min(window);
    let f = |tau: f64| half_sine_hic_of_tau(amp, dur, tau);
    let samples = 100_000;
    let mut best_k = 1;
    for k in 1..=samples {
        if f(hi * k as f64 / samples as f64) > f(hi * best_k as f64 / samples as f64) {
            best_k = k;
        }
    }
    let mut a = hi * (best_k as f64 - 1.0).max(1e-9) / samples as f64;
    let mut b = (hi * (best_k as f64 + 1.0) / samples as f64).min(hi);
    let g = (5f64.sqrt() - 1.0) / 2.0;
    for _ in 0..200 {
        let c = b - g * (b - a);
        let d = a + g * (b - a);
        if f(c) > f(d) {
            b = d;
        } else {
            a = c;
        }
    }
    f(hi).max(f(0.5 * (a + b)))
}

// ---- HIC ----

#[test]
fn hic15_constant_60g_for_20ms_matches_closed_form() {
    let dt = 1e-4;
    let a = constant(60.0, 200);
    let r = hic15(&a, dt).unwrap();
    let want = 15e-3 * 60f64.powf(2.5);
    assert!(rel_close(r.hic, want, 1e-6), "hic15 {} vs {want}", r.hic);
    assert!(
        rel_close(r.t2 - r.t1, 0.015, 1e-9),
        "window {}..{}",
        r.t1,
        r.t2
    );
}

#[test]
fn hic36_window_is_limited_to_the_pulse_length() {
    let dt = 1e-4;
    let a = constant(60.0, 200);
    let r = hic36(&a, dt).unwrap();
    let want = 20e-3 * 60f64.powf(2.5);
    assert!(rel_close(r.hic, want, 1e-6), "hic36 {} vs {want}", r.hic);
    assert_eq!(r.t1, 0.0);
    assert!(rel_close(r.t2, 0.020, 1e-9), "t2 {}", r.t2);
}

#[test]
fn hic_huge_window_is_limited_to_the_pulse_length() {
    let dt = 1e-4;
    let a = constant(50.0, 100);
    let r = hic(&a, dt, 1e300).unwrap();
    let want = 10e-3 * 50f64.powf(2.5);
    assert!(rel_close(r.hic, want, 1e-6), "hic {} vs {want}", r.hic);
}

#[test]
fn hic15_half_sine_matches_closed_form_reference() {
    let dt = 1e-5;
    let amp = 80.0;
    let steps = 3000; // 30 ms
    let dur = steps as f64 * dt;
    let r = hic15(&half_sine(amp, steps, dt), dt).unwrap();
    let want = half_sine_hic_reference(amp, dur, 0.015);
    assert!(rel_close(r.hic, want, 1e-4), "hic15 {} vs {want}", r.hic);
    // The best window is centred on the peak.
    assert!(((r.t1 + r.t2) / 2.0 - dur / 2.0).abs() <= 1.0 * dt, "{r:?}");
}

#[test]
fn hic36_half_sine_matches_closed_form_reference() {
    let dt = 1e-5;
    let amp = 60.0;
    let steps = 3000; // 30 ms, shorter than 36 ms
    let dur = steps as f64 * dt;
    let r = hic36(&half_sine(amp, steps, dt), dt).unwrap();
    let want = half_sine_hic_reference(amp, dur, 0.036);
    assert!(rel_close(r.hic, want, 1e-4), "hic36 {} vs {want}", r.hic);
}

#[test]
fn hic36_is_at_least_hic15() {
    let dt = 1e-4;
    let signals = [
        half_sine(70.0, 400, dt),
        constant(40.0, 300),
        (0..500)
            .map(|i| 30.0 + 20.0 * (i as f64 * 0.05).sin() - 10.0 * (i as f64 * 0.013).cos())
            .collect(),
    ];
    for a in &signals {
        let h15 = hic15(a, dt).unwrap().hic;
        let h36 = hic36(a, dt).unwrap().hic;
        assert!(h36 >= h15, "hic36 {h36} < hic15 {h15}");
    }
}

#[test]
fn hic_window_never_exceeds_the_limit() {
    let dt = 1e-4;
    let a = half_sine(100.0, 800, dt);
    let r = hic15(&a, dt).unwrap();
    assert!(r.t2 - r.t1 <= 0.015 + 1e-12, "{r:?}");
    assert!(r.t1 >= 0.0 && r.t2 <= 800.0 * dt + 1e-12, "{r:?}");
}

#[test]
fn hic_is_invariant_under_sign_flip() {
    let dt = 1e-4;
    let a = half_sine(75.0, 300, dt);
    let neg: Vec<f64> = a.iter().map(|v| -v).collect();
    assert_eq!(hic15(&a, dt).unwrap(), hic15(&neg, dt).unwrap());
    assert_eq!(hic36(&a, dt).unwrap(), hic36(&neg, dt).unwrap());
}

#[test]
fn hic_of_zero_signal_is_zero() {
    let r = hic15(&[0.0; 50], 1e-4).unwrap();
    assert_eq!(
        r,
        HicResult {
            hic: 0.0,
            t1: 0.0,
            t2: 1e-4
        }
    );
}

#[test]
fn hic_rejects_empty_input() {
    assert_eq!(hic15(&[], 1e-4), Err(InjuryError::Pulse(PulseError::Empty)));
}

#[test]
fn hic_reports_the_nan_index() {
    let mut a = constant(20.0, 100);
    a[37] = f64::NAN;
    assert_eq!(
        hic15(&a, 1e-4),
        Err(InjuryError::Pulse(PulseError::NonFinite { index: 37 }))
    );
}

#[test]
fn hic_rejects_bad_dt() {
    let a = constant(20.0, 100);
    for dt in [0.0, -1e-4, f64::NAN, f64::INFINITY] {
        match hic15(&a, dt) {
            Err(InjuryError::Pulse(PulseError::BadDt(_))) => {}
            other => panic!("dt {dt}: {other:?}"),
        }
    }
}

#[test]
fn hic_rejects_window_under_two_steps() {
    let a = constant(20.0, 100);
    assert_eq!(
        hic(&a, 1e-3, 1.5e-3),
        Err(InjuryError::WindowTooShort {
            window_s: 1.5e-3,
            dt: 1e-3
        })
    );
    // Exactly two steps is allowed.
    assert!(hic(&a, 1e-3, 2e-3).is_ok());
}

#[test]
fn hic_rejects_bad_window_limit() {
    let a = constant(20.0, 100);
    for w in [0.0, -0.015, f64::NAN, f64::INFINITY] {
        match hic(&a, 1e-4, w) {
            Err(InjuryError::BadLimit(_)) => {}
            other => panic!("window {w}: {other:?}"),
        }
    }
}

#[test]
fn hic_rejects_a_single_sample() {
    assert!(matches!(
        hic15(&[50.0], 1e-4),
        Err(InjuryError::Pulse(PulseError::BadArgument(_)))
    ));
}

// ---- 3 ms clip ----

#[test]
fn clip_3ms_on_stepped_pulse_ignores_a_short_spike() {
    let dt = 1e-4;
    // 10 ms at 40 g, then a 2 ms spike at 80 g, then 10 ms at 10 g.
    let mut a = vec![40.0; 100];
    a.extend(vec![80.0; 20]);
    a.extend(vec![10.0; 100]);
    assert_eq!(clip_3ms(&a, dt).unwrap(), 40.0);
}

#[test]
fn clip_3ms_on_stepped_pulse_keeps_a_3ms_plateau() {
    let dt = 1e-4;
    // 3 ms (30 samples) at 80 g is just enough.
    let mut a = vec![40.0; 100];
    a.extend(vec![80.0; 30]);
    a.extend(vec![10.0; 100]);
    assert_eq!(clip_3ms(&a, dt).unwrap(), 80.0);
}

#[test]
fn clip_3ms_is_cumulative_over_separate_excursions() {
    let dt = 1e-4;
    // Two 1.5 ms excursions at 90 g separated by 20 g: 3 ms cumulative at 90 g.
    let mut a = vec![20.0; 50];
    a.extend(vec![90.0; 15]);
    a.extend(vec![20.0; 50]);
    a.extend(vec![-90.0; 15]);
    a.extend(vec![20.0; 50]);
    assert_eq!(clip_3ms(&a, dt).unwrap(), 90.0);
}

#[test]
fn clip_3ms_is_invariant_under_sign_flip() {
    let dt = 1e-4;
    let a = half_sine(65.0, 250, dt);
    let neg: Vec<f64> = a.iter().map(|v| -v).collect();
    assert_eq!(clip_3ms(&a, dt).unwrap(), clip_3ms(&neg, dt).unwrap());
}

#[test]
fn clip_3ms_errors() {
    assert_eq!(
        clip_3ms(&[], 1e-4),
        Err(InjuryError::Pulse(PulseError::Empty))
    );
    assert_eq!(
        clip_3ms(&[1.0, f64::NAN], 1e-4),
        Err(InjuryError::Pulse(PulseError::NonFinite { index: 1 }))
    );
    assert!(matches!(
        clip_3ms(&[1.0; 50], -1.0),
        Err(InjuryError::Pulse(PulseError::BadDt(_)))
    ));
    assert_eq!(
        clip_3ms(&[1.0; 50], 2e-3),
        Err(InjuryError::WindowTooShort {
            window_s: 0.003,
            dt: 2e-3
        })
    );
    // 29 samples at 0.1 ms is 2.9 ms of signal.
    assert!(matches!(
        clip_3ms(&[1.0; 29], 1e-4),
        Err(InjuryError::Pulse(PulseError::BadArgument(_)))
    ));
}

// ---- ASI ----

#[test]
fn asi_is_one_for_sustained_12g_longitudinal() {
    let dt = 1e-4;
    let n = 1001; // 100 ms
    let ax = vec![12.0; n];
    let zero = vec![0.0; n];
    let v = asi(&ax, &zero, &zero, dt).unwrap();
    assert!((v - 1.0).abs() <= 1e-12, "asi {v}");
}

#[test]
fn asi_is_one_at_each_axis_limit() {
    let dt = 1e-4;
    let n = 1001;
    let zero = vec![0.0; n];
    let ay = vec![ASI_LIMIT_Y_G; n];
    let az = vec![ASI_LIMIT_Z_G; n];
    assert!((asi(&zero, &ay, &zero, dt).unwrap() - 1.0).abs() <= 1e-12);
    assert!((asi(&zero, &zero, &az, dt).unwrap() - 1.0).abs() <= 1e-12);
}

#[test]
fn asi_combines_axes_in_quadrature() {
    let dt = 1e-4;
    let n = 801;
    let ax = vec![12.0; n];
    let ay = vec![9.0; n];
    let az = vec![10.0; n];
    let v = asi(&ax, &ay, &az, dt).unwrap();
    assert!((v - 3f64.sqrt()).abs() <= 1e-12, "asi {v}");
}

#[test]
fn asi_averages_a_short_spike_over_50ms() {
    let dt = 1e-4;
    // 10 ms of 24 g inside a long zero signal: the best 50 ms window holds all of it,
    // so the mean is 24 * 10 / 50 = 4.8 g (trapezoid edges add one half-step each side
    // that the plateau does not reach; samples are sharp steps).
    let mut ax = vec![0.0; 300];
    ax.extend(vec![24.0; 101]);
    ax.extend(vec![0.0; 300]);
    let zero = vec![0.0; ax.len()];
    let v = asi(&ax, &zero, &zero, dt).unwrap();
    // Integral of the stepped plateau: 100 steps at 24 g plus two half-steps at 12 g.
    let want = (24.0 * 100.0 * dt + 2.0 * 12.0 * dt) / 0.05 / 12.0;
    assert!(rel_close(v, want, 1e-9), "asi {v} vs {want}");
}

#[test]
fn asi_is_invariant_under_sign_flip() {
    let dt = 1e-4;
    let ax = half_sine(15.0, 900, dt);
    let ay: Vec<f64> = ax.iter().map(|v| 0.4 * v).collect();
    let az: Vec<f64> = ax.iter().map(|v| -0.2 * v).collect();
    let neg = |s: &[f64]| s.iter().map(|v| -v).collect::<Vec<f64>>();
    let a = asi(&ax, &ay, &az, dt).unwrap();
    let b = asi(&neg(&ax), &neg(&ay), &az, dt).unwrap();
    let c = asi(&neg(&ax), &neg(&ay), &neg(&az), dt).unwrap();
    assert!((a - b).abs() <= 1e-12 * a, "{a} vs {b}");
    assert!((a - c).abs() <= 1e-12 * a, "{a} vs {c}");
}

#[test]
fn asi_rejects_length_mismatch() {
    let a = vec![1.0; 1000];
    let b = vec![1.0; 999];
    assert!(matches!(
        asi(&a, &b, &a, 1e-4),
        Err(InjuryError::Pulse(PulseError::BadArgument(_)))
    ));
    assert!(matches!(
        asi(&a, &a, &b, 1e-4),
        Err(InjuryError::Pulse(PulseError::BadArgument(_)))
    ));
}

#[test]
fn asi_errors() {
    let a = vec![1.0; 1000];
    assert_eq!(
        asi(&[], &[], &[], 1e-4),
        Err(InjuryError::Pulse(PulseError::Empty))
    );
    let mut bad = a.clone();
    bad[5] = f64::INFINITY;
    assert_eq!(
        asi(&a, &bad, &a, 1e-4),
        Err(InjuryError::Pulse(PulseError::NonFinite { index: 5 }))
    );
    assert!(matches!(
        asi(&a, &a, &a, 0.0),
        Err(InjuryError::Pulse(PulseError::BadDt(_)))
    ));
    assert_eq!(
        asi(&a, &a, &a, 0.03),
        Err(InjuryError::WindowTooShort {
            window_s: 0.05,
            dt: 0.03
        })
    );
    // 400 samples at 0.1 ms is under 50 ms.
    let short = vec![1.0; 400];
    assert!(matches!(
        asi(&short, &short, &short, 1e-4),
        Err(InjuryError::Pulse(PulseError::BadArgument(_)))
    ));
}

#[test]
fn injury_error_wraps_pulse_error_and_displays() {
    let e: InjuryError = PulseError::Empty.into();
    assert_eq!(e, InjuryError::Pulse(PulseError::Empty));
    assert_eq!(e.to_string(), "no samples");
    assert!(std::error::Error::source(&e).is_some());
    let w = InjuryError::WindowTooShort {
        window_s: 0.001,
        dt: 0.001,
    };
    assert!(w.to_string().contains("window"));
    assert!(std::error::Error::source(&w).is_none());
    assert!(InjuryError::BadLimit("x").to_string().contains("x"));
}
