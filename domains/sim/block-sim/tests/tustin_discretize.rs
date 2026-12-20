//! Integration tests for `block_sim::tustin_discretize`.

use block_sim::tustin_discretize::{Biquad, ContinuousTf2, DiscretizeError, tustin};
use std::f64::consts::PI;

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * (1.0 + a.abs().max(b.abs()))
}

fn phase_diff(a: f64, b: f64) -> f64 {
    let d = a - b;
    d.sin().atan2(d.cos()).abs()
}

/// `ω0² / (s² + 2ζω0 s + ω0²)` scaled by `gain`.
fn second_order_lp(f0: f64, zeta: f64, gain: f64) -> ContinuousTf2 {
    let w0 = 2.0 * PI * f0;
    ContinuousTf2 {
        b: [0.0, 0.0, gain * w0 * w0],
        a: [1.0, 2.0 * zeta * w0, w0 * w0],
    }
}

/// Largest pole magnitude of `1 + a1 z⁻¹ + a2 z⁻²`.
fn max_pole_radius(bq: &Biquad) -> f64 {
    let (a1, a2) = (bq.a[1], bq.a[2]);
    let disc = a1 * a1 - 4.0 * a2;
    if disc >= 0.0 {
        let r = disc.sqrt();
        ((-a1 + r) / 2.0).abs().max(((-a1 - r) / 2.0).abs())
    } else {
        a2.abs().sqrt()
    }
}

#[test]
fn first_order_lowpass_known_coefficients() {
    let wc = 2.0 * PI * 100.0;
    let ts = 1.0 / 8000.0;
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, wc],
        a: [0.0, 1.0, wc],
    };
    let bq = tustin(&tf, ts, None).unwrap();
    let k = 2.0 / ts;
    let g = wc / (k + wc);
    let p = (wc - k) / (k + wc);
    assert!(close(bq.b[0], g, 1e-14));
    assert!(close(bq.b[1], g, 1e-14));
    assert_eq!(bq.b[2], 0.0);
    assert_eq!(bq.a[0], 1.0);
    assert!(close(bq.a[1], p, 1e-14));
    assert_eq!(bq.a[2], 0.0);
    assert!(bq.is_stable());
}

#[test]
fn first_order_highpass_known_coefficients() {
    let wc = 2.0 * PI * 50.0;
    let ts = 1e-3;
    let tf = ContinuousTf2 {
        b: [0.0, 1.0, 0.0],
        a: [0.0, 1.0, wc],
    };
    let bq = tustin(&tf, ts, None).unwrap();
    let k = 2.0 / ts;
    assert!(close(bq.b[0], k / (k + wc), 1e-14));
    assert!(close(bq.b[1], -k / (k + wc), 1e-14));
    assert!(close(bq.a[1], (wc - k) / (k + wc), 1e-14));
    assert!(bq.dc_gain().unwrap().abs() < 1e-15);
}

#[test]
fn rbj_lowpass_matches_reference_biquad() {
    let fs = 48_000.0;
    let ts = 1.0 / fs;
    let f0 = 1_000.0;
    let q = 0.707;
    let w0a = 2.0 * PI * f0;
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [1.0 / (w0a * w0a), 1.0 / (q * w0a), 1.0],
    };
    let bq = tustin(&tf, ts, Some(f0)).unwrap();

    let w0 = 2.0 * PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / (2.0 * q);
    let a0 = 1.0 + alpha;
    let rb = [
        (1.0 - cs) / 2.0 / a0,
        (1.0 - cs) / a0,
        (1.0 - cs) / 2.0 / a0,
    ];
    let ra = [1.0, -2.0 * cs / a0, (1.0 - alpha) / a0];
    for i in 0..3 {
        assert!(
            close(bq.b[i], rb[i], 1e-10),
            "b{i}: {} vs {}",
            bq.b[i],
            rb[i]
        );
        assert!(
            close(bq.a[i], ra[i], 1e-10),
            "a{i}: {} vs {}",
            bq.a[i],
            ra[i]
        );
    }
}

#[test]
fn dc_gain_preserved_second_order() {
    let tf = ContinuousTf2 {
        b: [0.3, 4.0, 1200.0],
        a: [1.0, 12.0, 400.0],
    };
    // Sample times keep a2 / (a0 K²) well above f64 epsilon, so Σb and Σa are
    // not dominated by cancellation (see the module docs on conditioning).
    for ts in [0.005, 0.01, 0.05, 0.1] {
        let bq = tustin(&tf, ts, None).unwrap();
        assert!(close(bq.dc_gain().unwrap(), 1200.0 / 400.0, 1e-12));
    }
}

#[test]
fn dc_gain_preserved_with_prewarp() {
    let tf = second_order_lp(20.0, 0.4, 2.75);
    let bq = tustin(&tf, 1e-3, Some(20.0)).unwrap();
    assert!(close(bq.dc_gain().unwrap(), 2.75, 1e-12));
}

#[test]
fn dc_gain_preserved_first_order() {
    let tf = ContinuousTf2 {
        b: [0.0, 2.0, 6.0],
        a: [0.0, 0.5, 3.0],
    };
    let bq = tustin(&tf, 0.02, None).unwrap();
    assert!(close(bq.dc_gain().unwrap(), 2.0, 1e-12));
}

#[test]
fn prewarp_exact_at_cutoff() {
    let ts = 1.0 / 1000.0;
    for (f0, zeta) in [(50.0, 0.707), (200.0, 0.1), (400.0, 1.5)] {
        let tf = second_order_lp(f0, zeta, 1.0);
        let bq = tustin(&tf, ts, Some(f0)).unwrap();
        let (mc, pc) = tf.freq_response(f0);
        let (md, pd) = bq.freq_response(f0, ts);
        assert!(close(mc, md, 1e-9), "mag {mc} vs {md}");
        assert!(phase_diff(pc, pd) < 1e-9, "phase {pc} vs {pd}");
    }
}

#[test]
fn prewarp_exact_at_arbitrary_frequency_general_tf() {
    let tf = ContinuousTf2 {
        b: [1.0, 30.0, 4000.0],
        a: [2.0, 150.0, 90_000.0],
    };
    let ts = 1e-3;
    let fp = 321.0;
    let bq = tustin(&tf, ts, Some(fp)).unwrap();
    let (mc, pc) = tf.freq_response(fp);
    let (md, pd) = bq.freq_response(fp, ts);
    assert!(close(mc, md, 1e-9));
    assert!(phase_diff(pc, pd) < 1e-9);
}

#[test]
fn unprewarped_mismatch_at_high_frequency() {
    // Without prewarping the response at a high frequency is warped.
    let ts = 1e-3;
    let f0 = 300.0;
    let tf = second_order_lp(f0, 0.3, 1.0);
    let bq = tustin(&tf, ts, None).unwrap();
    let (mc, _) = tf.freq_response(f0);
    let (md, _) = bq.freq_response(f0, ts);
    assert!((mc - md).abs() > 1e-3);
}

#[test]
fn nyquist_maps_to_infinite_frequency_gain() {
    let tf = ContinuousTf2 {
        b: [2.0, 1.0, 3.0],
        a: [1.0, 2.0, 5.0],
    };
    let ts = 0.01;
    let bq = tustin(&tf, ts, None).unwrap();
    let (m, _) = bq.freq_response(0.5 / ts, ts);
    assert!(close(m, 2.0, 1e-9), "{m}");
    // Strictly proper lowpass goes to zero at Nyquist.
    let lp = tustin(&second_order_lp(10.0, 0.7, 1.0), ts, None).unwrap();
    let (m_lp, _) = lp.freq_response(0.5 / ts, ts);
    assert!(m_lp < 1e-12);
}

#[test]
fn stable_poles_map_inside_unit_circle() {
    let ts = 1e-3;
    for zeta in [0.01, 0.1, 0.3, 0.707, 1.0, 2.0, 5.0] {
        for f0 in [1.0, 50.0, 400.0] {
            let bq = tustin(&second_order_lp(f0, zeta, 1.0), ts, None).unwrap();
            assert!(bq.is_stable(), "zeta {zeta} f0 {f0}");
            assert!(max_pole_radius(&bq) < 1.0);
        }
    }
}

#[test]
fn pole_mapping_matches_bilinear_formula() {
    // Real continuous poles at -p map to (K - p) / (K + p).
    let ts = 0.01;
    let k = 2.0 / ts;
    let (p1, p2) = (3.0, 40.0);
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [1.0, p1 + p2, p1 * p2],
    };
    let bq = tustin(&tf, ts, None).unwrap();
    let z1 = (k - p1) / (k + p1);
    let z2 = (k - p2) / (k + p2);
    assert!(close(bq.a[1], -(z1 + z2), 1e-12));
    assert!(close(bq.a[2], z1 * z2, 1e-12));
}

#[test]
fn unstable_continuous_pole_is_unstable() {
    let ts = 1e-3;
    for zeta in [-0.05, -0.5, -2.0] {
        let bq = tustin(&second_order_lp(30.0, zeta, 1.0), ts, None).unwrap();
        assert!(!bq.is_stable(), "zeta {zeta}");
        assert!(max_pole_radius(&bq) > 1.0);
    }
    let first = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [0.0, 1.0, -4.0],
    };
    assert!(!tustin(&first, 0.01, None).unwrap().is_stable());
}

#[test]
fn integrator_has_pole_at_one() {
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [0.0, 1.0, 0.0],
    };
    let ts = 0.1;
    let bq = tustin(&tf, ts, None).unwrap();
    assert!(close(bq.b[0], ts / 2.0, 1e-14));
    assert!(close(bq.b[1], ts / 2.0, 1e-14));
    assert!(close(bq.a[1], -1.0, 1e-14));
    assert!(!bq.is_stable());
    assert_eq!(bq.dc_gain(), Err(DiscretizeError::Unstable));
}

#[test]
fn step_response_settles_to_dc_gain() {
    let ts = 1e-3;
    for zeta in [0.2, 0.707, 1.0, 3.0] {
        let tf = second_order_lp(10.0, zeta, 3.0);
        let bq = tustin(&tf, ts, None).unwrap();
        let y = bq.step(20_000);
        assert_eq!(y.len(), 20_000);
        let dc = bq.dc_gain().unwrap();
        assert!(close(dc, 3.0, 1e-12));
        assert!(
            (y[y.len() - 1] - dc).abs() < 1e-6,
            "zeta {zeta}: {}",
            y[y.len() - 1]
        );
    }
}

#[test]
fn step_response_first_sample_is_b0() {
    let bq = tustin(
        &ContinuousTf2 {
            b: [1.0, 2.0, 3.0],
            a: [1.0, 4.0, 9.0],
        },
        0.05,
        None,
    )
    .unwrap();
    let y = bq.step(3);
    assert_eq!(y[0], bq.b[0]);
    // Direct recursion check: y1 = b0 + b1 - a1*y0.
    assert!(close(y[1], bq.b[0] + bq.b[1] - bq.a[1] * y[0], 1e-14));
    assert!(bq.step(0).is_empty());
}

#[test]
fn freq_response_matches_continuous_at_low_frequency() {
    let ts = 1e-3;
    let tf = second_order_lp(100.0, 0.5, 1.5);
    let bq = tustin(&tf, ts, None).unwrap();
    for f in [0.1, 0.5, 1.0, 2.0] {
        let (mc, pc) = tf.freq_response(f);
        let (md, pd) = bq.freq_response(f, ts);
        assert!(close(mc, md, 1e-5), "f {f}: {mc} vs {md}");
        assert!(phase_diff(pc, pd) < 1e-5);
    }
}

#[test]
fn error_non_finite_inputs() {
    let good = second_order_lp(10.0, 0.7, 1.0);
    let mut bad = good;
    bad.b[1] = f64::NAN;
    assert_eq!(tustin(&bad, 1e-3, None), Err(DiscretizeError::NonFinite));
    let mut bad = good;
    bad.a[2] = f64::INFINITY;
    assert_eq!(tustin(&bad, 1e-3, None), Err(DiscretizeError::NonFinite));
    assert_eq!(
        tustin(&good, f64::NAN, None),
        Err(DiscretizeError::NonFinite)
    );
    assert_eq!(
        tustin(&good, f64::INFINITY, None),
        Err(DiscretizeError::NonFinite)
    );
    assert_eq!(
        tustin(&good, 1e-3, Some(f64::NAN)),
        Err(DiscretizeError::NonFinite)
    );
}

#[test]
fn error_non_positive_sample_time() {
    let tf = second_order_lp(10.0, 0.7, 1.0);
    assert_eq!(
        tustin(&tf, 0.0, None),
        Err(DiscretizeError::NonPositiveSampleTime)
    );
    assert_eq!(
        tustin(&tf, -1e-3, None),
        Err(DiscretizeError::NonPositiveSampleTime)
    );
}

#[test]
fn error_zero_leading_denominator() {
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [0.0, 0.0, 1.0],
    };
    assert_eq!(
        tustin(&tf, 1e-3, None),
        Err(DiscretizeError::ZeroLeadingDenominator)
    );
    let zero = ContinuousTf2 {
        b: [1.0, 1.0, 1.0],
        a: [0.0; 3],
    };
    assert_eq!(
        tustin(&zero, 1e-3, None),
        Err(DiscretizeError::ZeroLeadingDenominator)
    );
}

#[test]
fn error_zero_discrete_leading_denominator() {
    // a0 K² + a1 K + a2 = 0 with K = 2/ts = 200.
    let tf = ContinuousTf2 {
        b: [0.0, 0.0, 1.0],
        a: [1.0, 0.0, -40_000.0],
    };
    assert_eq!(
        tustin(&tf, 0.01, None),
        Err(DiscretizeError::ZeroLeadingDenominator)
    );
}

#[test]
fn error_prewarp_out_of_range() {
    let tf = second_order_lp(10.0, 0.7, 1.0);
    let ts = 1e-3;
    for f in [500.0, 600.0, 0.0, -10.0, -0.0] {
        assert_eq!(
            tustin(&tf, ts, Some(f)),
            Err(DiscretizeError::PrewarpAboveNyquist),
            "f {f}"
        );
    }
    assert!(tustin(&tf, ts, Some(499.0)).is_ok());
}

#[test]
fn dc_gain_rejects_non_finite_biquad() {
    let bq = Biquad {
        b: [f64::NAN, 0.0, 0.0],
        a: [1.0, 0.0, 0.0],
    };
    assert_eq!(bq.dc_gain(), Err(DiscretizeError::NonFinite));
    let bad_a = Biquad {
        b: [1.0, 0.0, 0.0],
        a: [1.0, f64::INFINITY, 0.0],
    };
    assert!(!bad_a.is_stable());
    assert_eq!(bad_a.dc_gain(), Err(DiscretizeError::NonFinite));
}

#[test]
fn errors_display_and_no_panic_on_extremes() {
    for e in [
        DiscretizeError::NonFinite,
        DiscretizeError::NonPositiveSampleTime,
        DiscretizeError::ZeroLeadingDenominator,
        DiscretizeError::PrewarpAboveNyquist,
        DiscretizeError::Unstable,
    ] {
        assert!(!e.to_string().is_empty());
    }
    let huge = ContinuousTf2 {
        b: [f64::MAX, f64::MAX, f64::MAX],
        a: [f64::MAX, f64::MAX, f64::MAX],
    };
    // Overflows internally; must fail closed rather than panic.
    assert_eq!(tustin(&huge, 1e-300, None), Err(DiscretizeError::NonFinite));
}

#[test]
fn deterministic_bitwise() {
    let tf = ContinuousTf2 {
        b: [0.1, 2.3, 4.5],
        a: [1.0, 0.77, 123.0],
    };
    let run = || {
        let bq = tustin(&tf, 1.0 / 44_100.0, Some(1234.5)).unwrap();
        let y = bq.step(256);
        let fr = bq.freq_response(777.0, 1.0 / 44_100.0);
        (bq, y, fr)
    };
    let (b1, y1, f1) = run();
    let (b2, y2, f2) = run();
    for i in 0..3 {
        assert_eq!(b1.b[i].to_bits(), b2.b[i].to_bits());
        assert_eq!(b1.a[i].to_bits(), b2.a[i].to_bits());
    }
    assert!(y1.iter().zip(&y2).all(|(a, b)| a.to_bits() == b.to_bits()));
    assert_eq!(f1.0.to_bits(), f2.0.to_bits());
    assert_eq!(f1.1.to_bits(), f2.1.to_bits());
}
