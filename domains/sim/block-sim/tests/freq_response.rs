//! Integration tests for `block_sim::freq_response`.

use block_sim::freq_response::{FreqError, FreqPoint, TransferFn, bode, eval, logspace, margins};

fn tf(num: &[f64], den: &[f64]) -> TransferFn {
    TransferFn::new(num.to_vec(), den.to_vec()).expect("valid transfer function")
}

fn point(t: &TransferFn, omega: f64) -> FreqPoint {
    bode(t, &[omega]).expect("bode")[0]
}

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected}, got {actual} (tol {tol})"
    );
}

/// K / (s (s+1) (s+2)) = K / (s^3 + 3 s^2 + 2 s).
fn type1_plant(k: f64) -> TransferFn {
    tf(&[k], &[1.0, 3.0, 2.0, 0.0])
}

#[test]
fn first_order_lowpass_at_corner() {
    let p = point(&tf(&[1.0], &[1.0, 1.0]), 1.0);
    assert_close(p.mag_db, -3.010_299_956_639_812, 1e-12);
    assert_close(p.phase_deg, -45.0, 1e-12);
    assert_close(p.omega, 1.0, 0.0);
}

#[test]
fn eval_first_order_lowpass_complex_value() {
    // 1/(j+1) = (1 - j)/2
    let (re, im) = eval(&tf(&[1.0], &[1.0, 1.0]), 1.0).unwrap();
    assert_close(re, 0.5, 1e-15);
    assert_close(im, -0.5, 1e-15);
}

#[test]
fn integrator_slope_and_phase() {
    let t = tf(&[1.0], &[1.0, 0.0]);
    let pts = bode(&t, &[0.1, 1.0, 10.0, 100.0]).unwrap();
    for w in pts.windows(2) {
        assert_close(w[1].mag_db - w[0].mag_db, -20.0, 1e-9);
    }
    assert_close(pts[1].mag_db, 0.0, 1e-12);
    for p in &pts {
        assert_close(p.phase_deg, -90.0, 1e-12);
    }
}

#[test]
fn double_integrator_reports_minus_180_not_plus_180() {
    let pts = bode(&tf(&[1.0], &[1.0, 0.0, 0.0]), &[0.5, 1.0, 2.0]).unwrap();
    for p in &pts {
        assert_close(p.phase_deg, -180.0, 1e-12);
    }
    assert_close(pts[1].mag_db, 0.0, 1e-12);
}

#[test]
fn second_order_resonance_magnitude_is_q_at_natural_frequency() {
    let (wn, zeta) = (1.0_f64, 0.1_f64);
    let t = tf(&[wn * wn], &[1.0, 2.0 * zeta * wn, wn * wn]);
    let q = 1.0 / (2.0 * zeta);
    let p = point(&t, wn);
    assert_close(p.mag_db, 20.0 * q.log10(), 1e-12);
    assert_close(p.phase_deg, -90.0, 1e-12);
}

#[test]
fn second_order_resonance_peak_location_and_height() {
    let zeta = 0.1_f64;
    let t = tf(&[1.0], &[1.0, 2.0 * zeta, 1.0]);
    let omegas = logspace(0.5, 2.0, 20_001).unwrap();
    let pts = bode(&t, &omegas).unwrap();
    let peak = pts.iter().copied().fold(
        pts[0],
        |best, p| if p.mag_db > best.mag_db { p } else { best },
    );
    let wr = (1.0 - 2.0 * zeta * zeta).sqrt();
    let mr_db = 20.0 * (1.0 / (2.0 * zeta * (1.0 - zeta * zeta).sqrt())).log10();
    assert_close(peak.omega, wr, 1e-3);
    assert_close(peak.mag_db, mr_db, 1e-6);
    // Peak sits just above Q (resonance at ωn) for light damping.
    assert!(peak.mag_db > 20.0 * (1.0 / (2.0 * zeta)).log10());
}

#[test]
fn pure_gain_is_flat() {
    let t = tf(&[10.0], &[1.0]);
    let pts = bode(&t, &logspace(1e-3, 1e3, 13).unwrap()).unwrap();
    for p in &pts {
        assert_close(p.mag_db, 20.0, 1e-12);
        assert_close(p.phase_deg, 0.0, 0.0);
    }
}

#[test]
fn negative_gain_phase_is_minus_180() {
    let p = point(&tf(&[-2.0], &[1.0]), 3.0);
    assert_close(p.phase_deg, -180.0, 1e-12);
    assert_close(p.mag_db, 20.0 * 2f64.log10(), 1e-12);
}

#[test]
fn lead_compensator_has_positive_phase() {
    // (s + 1) / (s + 10): max lead at sqrt(10).
    let t = tf(&[1.0, 1.0], &[1.0, 10.0]);
    let w = 10f64.sqrt();
    let p = point(&t, w);
    let expected = (w.atan() - (w / 10.0).atan()).to_degrees();
    assert!(p.phase_deg > 0.0);
    assert_close(p.phase_deg, expected, 1e-12);
}

#[test]
fn lag_compensator_has_negative_phase() {
    // (s + 1) / (s + 0.1)
    let t = tf(&[1.0, 1.0], &[1.0, 0.1]);
    let w = 0.1f64.sqrt();
    let p = point(&t, w);
    let expected = (w.atan() - (w / 0.1).atan()).to_degrees();
    assert!(p.phase_deg < 0.0);
    assert_close(p.phase_deg, expected, 1e-12);
}

#[test]
fn fourth_order_lag_unwraps_to_minus_360_without_jump() {
    // 1/(s+1)^4
    let t = tf(&[1.0], &[1.0, 4.0, 6.0, 4.0, 1.0]);
    let omegas = logspace(1e-3, 1e3, 601).unwrap();
    let pts = bode(&t, &omegas).unwrap();
    for w in pts.windows(2) {
        let d = w[1].phase_deg - w[0].phase_deg;
        assert!(d <= 0.0 && d > -5.0, "phase jump {d} at ω = {}", w[1].omega);
    }
    assert_close(pts[0].phase_deg, -4.0 * 1e-3f64.atan().to_degrees(), 1e-9);
    assert!(pts.last().unwrap().phase_deg < -359.0);
    assert!(pts.last().unwrap().phase_deg > -360.0);
    // Exactly -180° at ω = 1 (each factor contributes -45°).
    assert_close(point(&t, 1.0).phase_deg, -180.0, 1e-9);
    let at_one = pts.iter().find(|p| p.omega == 1.0).unwrap();
    assert_close(at_one.phase_deg, -180.0, 1e-9);
}

#[test]
fn known_margins_type1_third_order() {
    let m = margins(&type1_plant(2.0), 1e-3, 1e3, 400).unwrap();
    let wpc = m.phase_crossover.unwrap();
    assert_close(wpc, 2f64.sqrt(), 1e-9);
    assert_close(m.gain_margin_db.unwrap(), 20.0 * 3f64.log10(), 1e-8);

    let wgc = m.gain_crossover.unwrap();
    assert_close(wgc, 0.749_368_275_822_262_5, 1e-9);
    let expected_pm = 90.0 - (wgc.atan() + (wgc / 2.0).atan()).to_degrees();
    assert_close(m.phase_margin_deg.unwrap(), expected_pm, 1e-9);
    assert_close(m.phase_margin_deg.unwrap(), 32.613_097_047_774_42, 1e-7);
}

#[test]
fn margins_bisection_reaches_relative_accuracy() {
    let t = type1_plant(2.0);
    let m = margins(&t, 1e-2, 1e2, 50).unwrap();
    let wpc = m.phase_crossover.unwrap();
    assert!((wpc - 2f64.sqrt()).abs() <= 2e-10 * 2f64.sqrt());
    // |H| = 1 at the gain crossover.
    let p = point(&t, m.gain_crossover.unwrap());
    assert_close(p.mag_db, 0.0, 1e-8);
}

#[test]
fn margins_phase_margin_is_180_plus_phase_at_gain_crossover() {
    let t = type1_plant(2.0);
    let m = margins(&t, 1e-3, 1e3, 200).unwrap();
    let p = point(&t, m.gain_crossover.unwrap());
    assert_close(m.phase_margin_deg.unwrap(), 180.0 + p.phase_deg, 1e-9);
}

#[test]
fn unstable_gain_gives_negative_margins() {
    // K = 10 > 6 (the critical gain): closed loop unstable.
    let m = margins(&type1_plant(10.0), 1e-3, 1e3, 400).unwrap();
    assert_close(
        m.gain_margin_db.unwrap(),
        -20.0 * (10.0f64 / 6.0).log10(),
        1e-8,
    );
    assert!(m.phase_margin_deg.unwrap() < 0.0);
}

#[test]
fn no_gain_crossover_gives_none() {
    // 0.5 / (s + 1): magnitude below 0 dB everywhere, phase never reaches -180°.
    let m = margins(&tf(&[0.5], &[1.0, 1.0]), 1e-3, 1e3, 200).unwrap();
    assert_eq!(m.gain_crossover, None);
    assert_eq!(m.phase_margin_deg, None);
    assert_eq!(m.phase_crossover, None);
    assert_eq!(m.gain_margin_db, None);
}

#[test]
fn first_order_has_gain_crossover_but_no_phase_crossover() {
    // 10 / (s + 1): crossover at sqrt(99).
    let m = margins(&tf(&[10.0], &[1.0, 1.0]), 1e-2, 1e3, 100).unwrap();
    let wgc = m.gain_crossover.unwrap();
    assert_close(wgc, 99f64.sqrt(), 1e-8);
    assert_close(
        m.phase_margin_deg.unwrap(),
        180.0 - wgc.atan().to_degrees(),
        1e-8,
    );
    assert_eq!(m.phase_crossover, None);
    assert_eq!(m.gain_margin_db, None);
}

#[test]
fn margins_are_deterministic() {
    let t = type1_plant(2.0);
    let a = margins(&t, 1e-3, 1e3, 333).unwrap();
    let b = margins(&t, 1e-3, 1e3, 333).unwrap();
    assert_eq!(a, b);
}

#[test]
fn leading_zeros_are_stripped() {
    let t = TransferFn::new(vec![0.0, 0.0, 2.0], vec![0.0, 1.0, 1.0]).unwrap();
    assert_eq!(t.num, vec![2.0]);
    assert_eq!(t.den, vec![1.0, 1.0]);
    assert_eq!(t.num_degree(), 0);
    assert_eq!(t.den_degree(), 1);
    // Stripping makes a nominally improper input proper.
    let t = TransferFn::new(vec![0.0, 1.0, 0.0], vec![1.0, 1.0]).unwrap();
    assert_eq!(t.num, vec![1.0, 0.0]);
}

#[test]
fn improper_rejected() {
    assert_eq!(
        TransferFn::new(vec![1.0, 0.0, 0.0], vec![1.0, 1.0]),
        Err(FreqError::Improper)
    );
}

#[test]
fn zero_denominator_rejected() {
    assert_eq!(
        TransferFn::new(vec![1.0], vec![0.0, 0.0]),
        Err(FreqError::ZeroLeadingDen)
    );
}

#[test]
fn empty_polynomials_rejected() {
    assert_eq!(
        TransferFn::new(vec![], vec![1.0]),
        Err(FreqError::EmptyPolynomial)
    );
    assert_eq!(
        TransferFn::new(vec![1.0], vec![]),
        Err(FreqError::EmptyPolynomial)
    );
    assert_eq!(
        TransferFn::new(vec![0.0, 0.0], vec![1.0]),
        Err(FreqError::EmptyPolynomial)
    );
}

#[test]
fn non_finite_coefficients_rejected() {
    assert_eq!(
        TransferFn::new(vec![f64::NAN], vec![1.0, 1.0]),
        Err(FreqError::NonFinite)
    );
    assert_eq!(
        TransferFn::new(vec![1.0], vec![1.0, f64::INFINITY]),
        Err(FreqError::NonFinite)
    );
}

#[test]
fn non_finite_frequency_rejected() {
    let t = tf(&[1.0], &[1.0, 1.0]);
    assert_eq!(eval(&t, f64::NAN), Err(FreqError::NonFinite));
    assert_eq!(bode(&t, &[1.0, f64::INFINITY]), Err(FreqError::NonFinite));
}

#[test]
fn zero_magnitude_is_non_finite_in_bode() {
    // s/(s+1) at ω = 0 has |H| = 0, so mag_db would be -inf.
    let t = tf(&[1.0, 0.0], &[1.0, 1.0]);
    assert_eq!(eval(&t, 0.0), Ok((0.0, 0.0)));
    assert_eq!(bode(&t, &[0.0]), Err(FreqError::NonFinite));
}

#[test]
fn pole_on_axis_detected() {
    let t = tf(&[1.0], &[1.0, 0.0, 1.0]);
    assert_eq!(eval(&t, 1.0), Err(FreqError::PoleOnAxis { omega: 1.0 }));
    assert_eq!(
        bode(&t, &[0.5, 1.0, 2.0]),
        Err(FreqError::PoleOnAxis { omega: 1.0 })
    );
    assert_eq!(
        margins(&t, 0.1, 10.0, 3),
        Err(FreqError::PoleOnAxis { omega: 1.0 })
    );
    // Off the pole it evaluates fine: 1/(1 - 4) at ω = 2.
    let (re, im) = eval(&t, 2.0).unwrap();
    assert_close(re, -1.0 / 3.0, 1e-15);
    assert_close(im, 0.0, 1e-15);
}

#[test]
fn integrator_pole_at_zero_frequency() {
    let t = tf(&[1.0], &[1.0, 0.0]);
    assert_eq!(eval(&t, 0.0), Err(FreqError::PoleOnAxis { omega: 0.0 }));
}

#[test]
fn logspace_endpoints_and_count() {
    let w = logspace(1e-2, 1e3, 6).unwrap();
    assert_eq!(w.len(), 6);
    assert_eq!(w[0], 1e-2);
    assert_eq!(w[5], 1e3);
    for (i, &x) in w.iter().enumerate() {
        assert_close(x.log10(), -2.0 + i as f64, 1e-12);
    }
    let w = logspace(0.3, 7.0, 2).unwrap();
    assert_eq!(w, vec![0.3, 7.0]);
    let w = logspace(1e-6, 1e6, 1000).unwrap();
    assert!(w.windows(2).all(|p| p[1] > p[0]));
}

#[test]
fn logspace_bad_ranges() {
    assert_eq!(logspace(0.0, 1.0, 10), Err(FreqError::BadRange));
    assert_eq!(logspace(-1.0, 1.0, 10), Err(FreqError::BadRange));
    assert_eq!(logspace(1.0, 1.0, 10), Err(FreqError::BadRange));
    assert_eq!(logspace(2.0, 1.0, 10), Err(FreqError::BadRange));
    assert_eq!(logspace(1.0, 10.0, 1), Err(FreqError::BadRange));
    assert_eq!(logspace(1.0, 10.0, 0), Err(FreqError::BadRange));
    assert_eq!(logspace(f64::NAN, 10.0, 5), Err(FreqError::BadRange));
    assert_eq!(logspace(1.0, f64::INFINITY, 5), Err(FreqError::BadRange));
}

#[test]
fn margins_bad_range_propagates() {
    let t = type1_plant(2.0);
    assert_eq!(margins(&t, 0.0, 10.0, 100), Err(FreqError::BadRange));
    assert_eq!(margins(&t, 1.0, 10.0, 1), Err(FreqError::BadRange));
}

#[test]
fn bode_empty_sweep_is_empty() {
    assert_eq!(bode(&tf(&[1.0], &[1.0, 1.0]), &[]), Ok(vec![]));
}

#[test]
fn error_display_is_informative() {
    let s = FreqError::PoleOnAxis { omega: 1.5 }.to_string();
    assert!(s.contains("1.5"), "{s}");
    assert!(FreqError::Improper.to_string().contains("improper"));
}

#[test]
fn first_point_phase_is_on_true_continuous_branch() {
    // 1/(s+1)^4 sampled alone at ω = 10: true phase -4·atan(10) ≈ -336°, not +24°.
    let t = tf(&[1.0], &[1.0, 4.0, 6.0, 4.0, 1.0]);
    assert_close(
        point(&t, 10.0).phase_deg,
        -4.0 * 10f64.atan().to_degrees(),
        1e-9,
    );
    // Non-minimum-phase (1-s)^2/(1+s)^2: phase -4·atan(ω).
    let nmp = tf(&[1.0, -2.0, 1.0], &[1.0, 2.0, 1.0]);
    assert_close(
        point(&nmp, 10.0).phase_deg,
        -4.0 * 10f64.atan().to_degrees(),
        1e-9,
    );
}

#[test]
fn first_point_tracks_lightly_damped_pair() {
    // 1/((s^2 + 0.002 s + 1)(s + 1)) at ω = 3: the pair has swung to ~-180°.
    let t = tf(&[1.0], &[1.0, 1.002, 1.002, 1.0]);
    let w = 3.0_f64;
    let pair = (0.002 * w).atan2(1.0 - w * w).to_degrees();
    let expected = -pair - w.atan().to_degrees();
    assert!(expected < -250.0);
    assert_close(point(&t, w).phase_deg, expected, 1e-9);
}

#[test]
fn margins_found_when_sweep_starts_above_low_frequency_region() {
    // Start the sweep at ω = 1 (phase already ≈ -161.6°).
    let m = margins(&type1_plant(2.0), 1.0, 10.0, 20).unwrap();
    assert_close(m.phase_crossover.unwrap(), 2f64.sqrt(), 1e-9);
    assert_close(m.gain_margin_db.unwrap(), 20.0 * 3f64.log10(), 1e-8);
    // Gain crossover (≈ 0.749) lies below the range.
    assert_eq!(m.gain_crossover, None);
}

// ---- HR-G2607 regression tests ----

/// Continuous phase (degrees) of `1 / (s² + 2ζωₙ s + ωₙ²)` at `omega`, measured
/// from ω = 0: `-atan2(2ζωₙω, ωₙ² - ω²)`. Valid for either sign of ζ.
fn pair_phase(zeta: f64, wn: f64, omega: f64) -> f64 {
    -(2.0 * zeta * wn * omega)
        .atan2(wn * wn - omega * omega)
        .to_degrees()
}

/// Descending coefficients of the product of two polynomials.
fn poly_mul(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = vec![0.0; a.len() + b.len() - 1];
    for (i, &x) in a.iter().enumerate() {
        for (j, &y) in b.iter().enumerate() {
            out[i + j] += x * y;
        }
    }
    out
}

fn pair(zeta: f64, wn: f64) -> Vec<f64> {
    vec![1.0, 2.0 * zeta * wn, wn * wn]
}

#[test]
fn cascaded_lightly_damped_pairs_first_point_is_not_wrapped_by_360() {
    for zeta in [0.04, 0.01, 1e-4] {
        let den = poly_mul(&pair(zeta, 1.0), &pair(zeta, 1.0));
        let t = tf(&[1.0], &den);
        for omega in [2.0, 5.0, 10.0] {
            let expected = 2.0 * pair_phase(zeta, 1.0, omega);
            assert!(expected < -340.0);
            assert_close(point(&t, omega).phase_deg, expected, 1e-9);
        }
    }
}

#[test]
fn reviewer_reported_cascade_values() {
    let t = tf(&[1.0], &poly_mul(&pair(0.04, 1.0), &pair(0.04, 1.0)));
    assert_close(point(&t, 2.0).phase_deg, -353.894_2, 1e-4);
    let t = tf(&[1.0], &poly_mul(&pair(0.01, 1.0), &pair(0.01, 1.0)));
    assert_close(point(&t, 2.0).phase_deg, -358.472_2, 1e-4);
    let t = tf(&[1.0], &poly_mul(&pair(0.01, 1.0), &pair(0.01, 1.1)));
    assert_close(point(&t, 2.0).phase_deg, -358.332_6, 1e-4);
}

#[test]
fn closely_spaced_lightly_damped_modes_sweep_starting_above_resonance() {
    let (z, w1, w2) = (0.01, 1.0, 1.1);
    let t = tf(&[1.0], &poly_mul(&pair(z, w1), &pair(z, w2)));
    let omegas = logspace(2.0, 100.0, 40).unwrap();
    for p in bode(&t, &omegas).unwrap() {
        let expected = pair_phase(z, w1, p.omega) + pair_phase(z, w2, p.omega);
        assert_close(p.phase_deg, expected, 1e-9);
    }
}

#[test]
fn non_minimum_phase_cascade_first_point_is_on_true_branch() {
    // 1/(s² - 0.02 s + 1)²: unstable pair, phase climbs towards +360°.
    let t = tf(&[1.0], &poly_mul(&pair(-0.01, 1.0), &pair(-0.01, 1.0)));
    for omega in [2.0, 5.0, 10.0] {
        let expected = 2.0 * pair_phase(-0.01, 1.0, omega);
        assert!(expected > 340.0);
        assert_close(point(&t, omega).phase_deg, expected, 1e-9);
    }
}

#[test]
fn three_cascaded_resonances_match_per_factor_phase_everywhere() {
    let modes = [(0.005, 1.0), (0.002, 1.05), (0.01, 3.0)];
    let den = modes
        .iter()
        .fold(vec![1.0], |acc, &(z, w)| poly_mul(&acc, &pair(z, w)));
    let t = tf(&[1.0], &den);
    for omega in [0.5, 1.02, 1.5, 2.9, 3.5, 20.0] {
        let expected: f64 = modes.iter().map(|&(z, w)| pair_phase(z, w, omega)).sum();
        assert_close(point(&t, omega).phase_deg, expected, 1e-9);
    }
}

#[test]
fn margins_with_sweep_starting_above_two_resonances() {
    // Phase is already near -360° at ω = 2, so there is no -180° crossing above it.
    let t = tf(&[1.0], &poly_mul(&pair(0.01, 1.0), &pair(0.01, 1.0)));
    let m = margins(&t, 2.0, 100.0, 200).unwrap();
    assert_eq!(m.phase_crossover, None);
    assert_eq!(m.gain_margin_db, None);
}

#[test]
fn sign_offset_survives_underflowing_dc_ratio() {
    // qn(0)/qd(0) = 1e-200 / -1e160 underflows to -0.0, but the signs differ.
    let t = tf(&[1e-100, 1e-200], &[1e-100, -1e160]);
    let p = point(&t, 1.0);
    assert!(p.mag_db.is_finite());
    assert_close(p.mag_db, -5200.0, 1e-6);
    assert_close(p.phase_deg, -90.0, 1e-9);
}

#[test]
fn division_near_f64_max_does_not_silently_return_zero() {
    let t = tf(&[1.5e308], &[1.5e308, 1.5e308]);
    let (re, im) = eval(&t, 1.0).unwrap();
    assert_close(re, 0.5, 1e-15);
    assert_close(im, -0.5, 1e-15);
    let p = point(&t, 1.0);
    assert_close(p.mag_db, -3.010_299_956_639_812, 1e-12);
    assert_close(p.phase_deg, -45.0, 1e-12);
}

#[test]
fn division_near_f64_max_with_dominant_imaginary_denominator() {
    // d = 1e308 + 1.5e308 j: Smith's t = d.re·r + d.im would overflow unscaled.
    // H = 1.5 / (1 + 1.5 j) = 1.5 (1 - 1.5 j) / 3.25.
    let t = tf(&[1.5e308], &[1.5e308, 1e308]);
    let (re, im) = eval(&t, 1.0).unwrap();
    assert_close(re, 1.5 / 3.25, 1e-15);
    assert_close(im, -2.25 / 3.25, 1e-15);
}
