//! Griffith / LEFM fracture and Paris-law fatigue life.

use destruction::griffith_fracture::{
    CrackGeometry, FractureError, ParisLaw, critical_crack_length, cycles_to_failure,
    energy_release_rate, griffith_critical_stress, stress_intensity,
};
use std::f64::consts::PI;

fn rel_err(actual: f64, expected: f64) -> f64 {
    ((actual - expected) / expected).abs()
}

/// Composite trapezoid integration of `dN = da / (C·ΔK^m)` from `a0` to `af`.
fn numeric_cycles(paris: &ParisLaw, delta_sigma: f64, y: f64, a0: f64, af: f64) -> f64 {
    const STEPS: usize = 20_000;
    let h = (af - a0) / STEPS as f64;
    let integrand = |a: f64| {
        let dk = y * delta_sigma * (PI * a).sqrt();
        1.0 / paris.growth_rate(dk).expect("valid delta_k")
    };
    let mut sum = 0.5 * (integrand(a0) + integrand(af));
    for i in 1..STEPS {
        sum += integrand(a0 + h * i as f64);
    }
    sum * h
}

fn steel() -> ParisLaw {
    // MPa·√m units: C = 1e-11, m = 3.
    ParisLaw::new(1e-11, 3.0).expect("valid Paris law")
}

#[test]
fn stress_intensity_reference_value() {
    let crack = CrackGeometry::new(0.01, 1.0).unwrap();
    let k = stress_intensity(100.0, &crack).unwrap();
    assert!((k - 17.725).abs() < 1e-3, "K = {k}");
}

#[test]
fn stress_intensity_scales_with_sqrt_a() {
    let base = stress_intensity(100.0, &CrackGeometry::new(0.01, 1.0).unwrap()).unwrap();
    for factor in [2.0_f64, 4.0, 9.0, 0.25] {
        let crack = CrackGeometry::new(0.01 * factor, 1.0).unwrap();
        let k = stress_intensity(100.0, &crack).unwrap();
        assert!(rel_err(k / base, factor.sqrt()) < 1e-12);
    }
}

#[test]
fn stress_intensity_scales_linearly_with_y_and_stress() {
    let base = stress_intensity(50.0, &CrackGeometry::new(0.002, 1.0).unwrap()).unwrap();
    let y = stress_intensity(50.0, &CrackGeometry::new(0.002, 1.12).unwrap()).unwrap();
    let s = stress_intensity(150.0, &CrackGeometry::new(0.002, 1.0).unwrap()).unwrap();
    assert!(rel_err(y, 1.12 * base) < 1e-12);
    assert!(rel_err(s, 3.0 * base) < 1e-12);
}

#[test]
fn griffith_glass_example() {
    let (e, gamma, a) = (70e9, 1.0, 1e-6);
    let sigma = griffith_critical_stress(e, gamma, a).unwrap();
    let expected = (2.0 * e * gamma / (PI * a)).sqrt();
    assert!(rel_err(sigma, expected) < 1e-14);
    // ~211 MPa for a micron flaw in glass.
    assert!((sigma - 2.111e8).abs() < 1e5, "sigma = {sigma}");
}

#[test]
fn griffith_stress_scales_inverse_sqrt_a() {
    let s1 = griffith_critical_stress(70e9, 1.0, 1e-6).unwrap();
    let s4 = griffith_critical_stress(70e9, 1.0, 4e-6).unwrap();
    assert!(rel_err(s1 / s4, 2.0) < 1e-12);
}

#[test]
fn griffith_matches_energy_release_rate_criterion() {
    // At σ_f the Griffith criterion gives G = 2γ (plane stress, Y = 1).
    let (e, gamma, a) = (70e9, 1.5, 3e-6);
    let sigma = griffith_critical_stress(e, gamma, a).unwrap();
    let k = stress_intensity(sigma, &CrackGeometry::new(a, 1.0).unwrap()).unwrap();
    let g = energy_release_rate(k, e).unwrap();
    assert!(rel_err(g, 2.0 * gamma) < 1e-12);
}

#[test]
fn critical_length_round_trips_with_stress_intensity() {
    let (k_ic, stress, y) = (50.0, 200.0, 1.12);
    let ac = critical_crack_length(k_ic, stress, y).unwrap();
    let k = stress_intensity(stress, &CrackGeometry::new(ac, y).unwrap()).unwrap();
    assert!(rel_err(k, k_ic) < 1e-12);
    let expected = (k_ic / (y * stress)).powi(2) / PI;
    assert!(rel_err(ac, expected) < 1e-14);
}

#[test]
fn energy_release_rate_is_k_squared_over_e() {
    let g = energy_release_rate(30e6, 200e9).unwrap();
    assert!(rel_err(g, 30e6 * 30e6 / 200e9) < 1e-14);
    assert!(rel_err(g, 4500.0) < 1e-12);
}

#[test]
fn paris_growth_rate_power_law() {
    let p = ParisLaw::new(2e-12, 3.5).unwrap();
    let r = p.growth_rate(10.0).unwrap();
    assert!(rel_err(r, 2e-12 * 10.0_f64.powf(3.5)) < 1e-14);
    let r2 = p.growth_rate(20.0).unwrap();
    assert!(rel_err(r2 / r, 2.0_f64.powf(3.5)) < 1e-12);
    assert_eq!(p.c(), 2e-12);
    assert_eq!(p.m(), 3.5);
}

#[test]
fn closed_form_cycles_match_trapezoid_for_m3() {
    let p = steel();
    let (ds, y, a0, af) = (100.0, 1.12, 0.001, 0.01);
    let closed = p.cycles_to_grow(ds, y, a0, af).unwrap();
    let numeric = numeric_cycles(&p, ds, y, a0, af);
    assert!(rel_err(closed, numeric) < 1e-6, "{closed} vs {numeric}");
}

#[test]
fn closed_form_cycles_match_trapezoid_for_non_integer_m() {
    let p = ParisLaw::new(3e-12, 3.7).unwrap();
    let (ds, y, a0, af) = (80.0, 1.0, 0.002, 0.02);
    let closed = p.cycles_to_grow(ds, y, a0, af).unwrap();
    let numeric = numeric_cycles(&p, ds, y, a0, af);
    assert!(rel_err(closed, numeric) < 1e-6, "{closed} vs {numeric}");
}

#[test]
fn log_branch_matches_trapezoid_for_m2() {
    let p = ParisLaw::new(1e-9, 2.0).unwrap();
    let (ds, y, a0, af) = (120.0, 1.0, 0.001, 0.01);
    let closed = p.cycles_to_grow(ds, y, a0, af).unwrap();
    let numeric = numeric_cycles(&p, ds, y, a0, af);
    assert!(rel_err(closed, numeric) < 1e-6, "{closed} vs {numeric}");
    let k = 1e-9 * (y * ds * PI.sqrt()).powi(2);
    assert!(rel_err(closed, (af / a0).ln() / k) < 1e-14);
}

#[test]
fn cycles_continuous_near_m2() {
    let (ds, y, a0, af) = (120.0, 1.0, 0.001, 0.01);
    let log = ParisLaw::new(1e-9, 2.0)
        .unwrap()
        .cycles_to_grow(ds, y, a0, af)
        .unwrap();
    for m in [2.0 - 1e-6, 2.0 + 1e-6, 2.0 - 1e-11, 2.0 + 1e-11] {
        let n = ParisLaw::new(1e-9, m)
            .unwrap()
            .cycles_to_grow(ds, y, a0, af)
            .unwrap();
        assert!(rel_err(n, log) < 1e-4, "m = {m}: {n} vs {log}");
    }
    // Below the branch tolerance the ln branch is used exactly.
    let inside = ParisLaw::new(1e-9, 2.0 + 1e-13)
        .unwrap()
        .cycles_to_grow(ds, y, a0, af)
        .unwrap();
    assert!(rel_err(inside, log) < 1e-10);
}

#[test]
fn cycles_are_additive() {
    for m in [2.0, 3.0, 4.2] {
        let p = ParisLaw::new(1e-11, m).unwrap();
        let (ds, y) = (90.0, 1.05);
        let (a0, a1, a2) = (0.0005, 0.003, 0.012);
        let n01 = p.cycles_to_grow(ds, y, a0, a1).unwrap();
        let n12 = p.cycles_to_grow(ds, y, a1, a2).unwrap();
        let n02 = p.cycles_to_grow(ds, y, a0, a2).unwrap();
        assert!(rel_err(n01 + n12, n02) < 1e-12, "m = {m}");
    }
}

#[test]
fn larger_stress_range_gives_fewer_cycles() {
    let p = steel();
    let low = p.cycles_to_grow(50.0, 1.0, 0.001, 0.01).unwrap();
    let high = p.cycles_to_grow(100.0, 1.0, 0.001, 0.01).unwrap();
    assert!(high < low);
    // N ∝ Δσ^-m.
    assert!(rel_err(low / high, 8.0) < 1e-12);
}

#[test]
fn geometry_factor_scales_cycles() {
    let p = steel();
    let base = p.cycles_to_grow(100.0, 1.0, 0.001, 0.01).unwrap();
    let scaled = p.cycles_to_grow(100.0, 1.5, 0.001, 0.01).unwrap();
    assert!(rel_err(base / scaled, 1.5_f64.powi(3)) < 1e-12);
}

#[test]
fn final_length_not_above_initial_rejected() {
    let p = steel();
    assert_eq!(
        p.cycles_to_grow(100.0, 1.0, 0.01, 0.01),
        Err(FractureError::InvalidRange("af must exceed a0"))
    );
    assert!(matches!(
        p.cycles_to_grow(100.0, 1.0, 0.02, 0.01),
        Err(FractureError::InvalidRange(_))
    ));
}

#[test]
fn cycles_to_failure_grows_to_critical_length() {
    let p = steel();
    let (ds, smax, y, a0, k_ic) = (180.0, 200.0, 1.12, 0.001, 60.0);
    let n = cycles_to_failure(&p, ds, smax, y, a0, k_ic).unwrap();
    let ac = critical_crack_length(k_ic, smax, y).unwrap();
    let direct = p.cycles_to_grow(ds, y, a0, ac).unwrap();
    assert_eq!(n, direct);
    assert!(n > 0.0);
}

#[test]
fn already_critical_rejected() {
    let p = steel();
    let ac = critical_crack_length(60.0, 200.0, 1.12).unwrap();
    for a0 in [ac, ac * 2.0] {
        match cycles_to_failure(&p, 180.0, 200.0, 1.12, a0, 60.0) {
            Err(FractureError::AlreadyCritical {
                a0: got_a0,
                ac: got_ac,
            }) => {
                assert_eq!(got_a0, a0);
                assert_eq!(got_ac, ac);
            }
            other => panic!("expected AlreadyCritical, got {other:?}"),
        }
    }
}

#[test]
fn non_finite_inputs_rejected() {
    let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    let crack = CrackGeometry::new(0.01, 1.0).unwrap();
    let p = steel();
    for v in bad {
        assert!(matches!(
            CrackGeometry::new(v, 1.0),
            Err(FractureError::NonFinite("half_length"))
        ));
        assert!(matches!(
            CrackGeometry::new(0.01, v),
            Err(FractureError::NonFinite("geometry_factor"))
        ));
        assert!(matches!(
            stress_intensity(v, &crack),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            griffith_critical_stress(v, 1.0, 1e-6),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            griffith_critical_stress(70e9, v, 1e-6),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            critical_crack_length(50.0, 100.0, v),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            energy_release_rate(v, 200e9),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            ParisLaw::new(v, 3.0),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            ParisLaw::new(1e-11, v),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(p.growth_rate(v), Err(FractureError::NonFinite(_))));
        assert!(matches!(
            p.cycles_to_grow(100.0, 1.0, v, 0.01),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            p.cycles_to_grow(100.0, 1.0, 0.001, v),
            Err(FractureError::NonFinite(_))
        ));
        assert!(matches!(
            cycles_to_failure(&p, 100.0, 200.0, 1.0, 0.001, v),
            Err(FractureError::NonFinite(_))
        ));
    }
}

#[test]
fn zero_and_negative_inputs_rejected() {
    let crack = CrackGeometry::new(0.01, 1.0).unwrap();
    let p = steel();
    for v in [0.0, -0.0, -1.0, -1e-300] {
        assert!(matches!(
            CrackGeometry::new(v, 1.0),
            Err(FractureError::NonPositive("half_length"))
        ));
        assert!(matches!(
            stress_intensity(v, &crack),
            Err(FractureError::NonPositive("stress"))
        ));
        assert!(matches!(
            griffith_critical_stress(70e9, 1.0, v),
            Err(FractureError::NonPositive("half_length"))
        ));
        assert!(matches!(
            critical_crack_length(v, 100.0, 1.0),
            Err(FractureError::NonPositive("k_ic"))
        ));
        assert!(matches!(
            energy_release_rate(30.0, v),
            Err(FractureError::NonPositive("youngs"))
        ));
        assert!(matches!(
            ParisLaw::new(v, 3.0),
            Err(FractureError::NonPositive("c"))
        ));
        assert!(matches!(
            ParisLaw::new(1e-11, v),
            Err(FractureError::NonPositive("m"))
        ));
        assert!(matches!(
            p.growth_rate(v),
            Err(FractureError::NonPositive("delta_k"))
        ));
        assert!(matches!(
            p.cycles_to_grow(v, 1.0, 0.001, 0.01),
            Err(FractureError::NonPositive("delta_sigma"))
        ));
        assert!(matches!(
            cycles_to_failure(&p, 100.0, v, 1.0, 0.001, 50.0),
            Err(FractureError::NonPositive("stress"))
        ));
    }
}

#[test]
fn overflowing_results_fail_closed() {
    // (YΔσ√π)^m overflows to infinity; the result must be an error, not 0 or NaN.
    let p = ParisLaw::new(1.0, 300.0).unwrap();
    assert!(p.cycles_to_grow(1e3, 1.0, 0.001, 0.01).is_err());
    assert!(p.growth_rate(1e300).is_err());
    assert!(energy_release_rate(1e200, 1e-200).is_err());
}

#[test]
fn deterministic_repeated_evaluation() {
    let run = || {
        let p = ParisLaw::new(4e-12, 3.3).unwrap();
        let crack = CrackGeometry::new(0.004, 1.12).unwrap();
        [
            stress_intensity(140.0, &crack).unwrap().to_bits(),
            griffith_critical_stress(70e9, 1.0, 1e-6).unwrap().to_bits(),
            critical_crack_length(55.0, 210.0, 1.12).unwrap().to_bits(),
            energy_release_rate(55.0, 200e3).unwrap().to_bits(),
            p.growth_rate(12.0).unwrap().to_bits(),
            p.cycles_to_grow(120.0, 1.12, 0.001, 0.01)
                .unwrap()
                .to_bits(),
            cycles_to_failure(&p, 190.0, 210.0, 1.12, 0.001, 55.0)
                .unwrap()
                .to_bits(),
        ]
    };
    let first = run();
    for _ in 0..5 {
        assert_eq!(run(), first);
    }
}

#[test]
fn errors_display_and_accessors() {
    let crack = CrackGeometry::new(0.02, 1.12).unwrap();
    assert_eq!(crack.half_length(), 0.02);
    assert_eq!(crack.geometry_factor(), 1.12);
    let e: Box<dyn std::error::Error> = Box::new(FractureError::NonPositive("stress"));
    assert_eq!(e.to_string(), "`stress` must be positive");
    let crit = FractureError::AlreadyCritical { a0: 0.5, ac: 0.25 };
    assert!(crit.to_string().contains("0.25"));
}
