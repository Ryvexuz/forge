//! GAP20-01: grid-convergence verification (observed order, Richardson, GCI).
use sim_studio::convergence::{
    ConvergenceError, GciReport, MAX_ORDER_ITERATIONS, RefinementLevel, grid_convergence_index,
    observed_order, richardson_extrapolate,
};

/// Levels of the synthetic solution `f(h) = 1 + c * h^p`, coarse to fine.
fn synthetic(hs: &[f64], c: f64, p: f64) -> Vec<RefinementLevel> {
    hs.iter()
        .map(|&h| RefinementLevel {
            h,
            value: 1.0 + c * h.powf(p),
        })
        .collect()
}

fn three(levels: &[RefinementLevel]) -> [RefinementLevel; 3] {
    [levels[0], levels[1], levels[2]]
}

fn lvl(h: f64, value: f64) -> RefinementLevel {
    RefinementLevel { h, value }
}

const CONSTANT: [f64; 3] = [0.4, 0.2, 0.1];
const NON_CONSTANT: [f64; 3] = [0.5, 0.3, 0.13];

#[test]
fn order_two_constant_ratio_recovered() {
    let levels = synthetic(&CONSTANT, 0.5, 2.0);
    let p = observed_order(&three(&levels)).unwrap();
    assert!((p - 2.0).abs() < 1e-9, "p = {p}");
}

#[test]
fn order_two_non_constant_ratio_recovered() {
    let levels = synthetic(&NON_CONSTANT, 0.5, 2.0);
    let p = observed_order(&three(&levels)).unwrap();
    assert!((p - 2.0).abs() < 1e-9, "p = {p}");
}

#[test]
fn order_one_recovered_constant_and_non_constant() {
    for hs in [CONSTANT, NON_CONSTANT] {
        let levels = synthetic(&hs, 0.5, 1.0);
        let p = observed_order(&three(&levels)).unwrap();
        assert!((p - 1.0).abs() < 1e-9, "hs = {hs:?}, p = {p}");
    }
}

#[test]
fn order_three_recovered_constant_and_non_constant() {
    for hs in [CONSTANT, NON_CONSTANT] {
        let levels = synthetic(&hs, 0.5, 3.0);
        let p = observed_order(&three(&levels)).unwrap();
        assert!((p - 3.0).abs() < 1e-9, "hs = {hs:?}, p = {p}");
    }
}

#[test]
fn negative_coefficient_converging_from_below_recovered() {
    let levels = synthetic(&NON_CONSTANT, -0.75, 2.0);
    let p = observed_order(&three(&levels)).unwrap();
    assert!((p - 2.0).abs() < 1e-9, "p = {p}");
}

#[test]
fn richardson_recovers_exact_limit() {
    let fine = 1.0 + 0.5 * 0.1_f64.powi(2);
    let coarse = 1.0 + 0.5 * 0.2_f64.powi(2);
    let x = richardson_extrapolate(fine, coarse, 2.0, 2.0).unwrap();
    assert!((x - 1.0).abs() < 1e-12, "x = {x}");
}

#[test]
fn richardson_rejects_bad_arguments() {
    assert_eq!(
        richardson_extrapolate(f64::NAN, 1.0, 2.0, 2.0),
        Err(ConvergenceError::NonFinite { index: 0 })
    );
    assert_eq!(
        richardson_extrapolate(1.0, f64::INFINITY, 2.0, 2.0),
        Err(ConvergenceError::NonFinite { index: 1 })
    );
    assert_eq!(
        richardson_extrapolate(1.0, 1.1, 1.0, 2.0),
        Err(ConvergenceError::NotRefining { index: 2 })
    );
    assert_eq!(
        richardson_extrapolate(1.0, 1.1, 0.5, 2.0),
        Err(ConvergenceError::NotRefining { index: 2 })
    );
    assert_eq!(
        richardson_extrapolate(1.0, 1.1, 2.0, 0.0),
        Err(ConvergenceError::IndeterminateOrder(0.0))
    );
    assert_eq!(
        richardson_extrapolate(1.0, 1.1, 2.0, f64::NAN).unwrap_err(),
        ConvergenceError::NonFinite { index: 3 }
    );
}

#[test]
fn gci_extrapolated_equals_exact_limit() {
    for (hs, p) in [(CONSTANT, 2.0), (NON_CONSTANT, 2.0), (NON_CONSTANT, 1.0)] {
        let levels = synthetic(&hs, 0.5, p);
        let report = grid_convergence_index(&levels, 1.25).unwrap();
        assert!((report.order - p).abs() < 1e-9, "{report:?}");
        assert!((report.extrapolated - 1.0).abs() < 1e-12, "{report:?}");
    }
}

#[test]
fn gci_asymptotic_ratio_near_one() {
    let levels = synthetic(&[0.04, 0.02, 0.01], 0.5, 2.0);
    let report = grid_convergence_index(&levels, 1.25).unwrap();
    assert!((report.asymptotic_ratio - 1.0).abs() < 1e-3, "{report:?}");
    // Exactly φ1/φ2 for a pure power law.
    let expected = levels[2].value / levels[1].value;
    assert!((report.asymptotic_ratio - expected).abs() < 1e-12);
}

#[test]
fn gci_values_match_hand_computation() {
    let levels = synthetic(&CONSTANT, 0.5, 2.0);
    let report = grid_convergence_index(&levels, 1.25).unwrap();
    let (f3, f2, f1) = (levels[0].value, levels[1].value, levels[2].value);
    let gci_fine = 1.25 * ((f1 - f2) / f1).abs() / (4.0 - 1.0);
    let gci_coarse = 1.25 * ((f2 - f3) / f2).abs() / (4.0 - 1.0);
    assert!((report.gci_fine - gci_fine).abs() < 1e-12, "{report:?}");
    assert!((report.gci_coarse - gci_coarse).abs() < 1e-12, "{report:?}");
    assert!(report.gci_fine > 0.0 && report.gci_coarse > report.gci_fine);
    // The GCI bounds the true fine-grid error with the safety factor margin.
    let true_rel_err = ((f1 - 1.0) / f1).abs();
    assert!(report.gci_fine >= true_rel_err);
}

#[test]
fn gci_uses_three_finest_levels() {
    // A wildly off coarsest level must not affect the result.
    let mut levels = vec![lvl(10.0, 1.0e6)];
    levels.extend(synthetic(&CONSTANT, 0.5, 2.0));
    let with_extra = grid_convergence_index(&levels, 1.25).unwrap();
    let without = grid_convergence_index(&levels[1..], 1.25).unwrap();
    assert_eq!(with_extra, without);
}

#[test]
fn gci_safety_factor_scales_linearly() {
    let levels = synthetic(&CONSTANT, 0.5, 2.0);
    let a = grid_convergence_index(&levels, 1.0).unwrap();
    let b = grid_convergence_index(&levels, 3.0).unwrap();
    assert!((b.gci_fine - 3.0 * a.gci_fine).abs() < 1e-15);
    assert!((b.gci_coarse - 3.0 * a.gci_coarse).abs() < 1e-15);
    assert_eq!(a.order, b.order);
    assert_eq!(a.extrapolated, b.extrapolated);
}

#[test]
fn too_few_levels_rejected() {
    let levels = synthetic(&CONSTANT, 0.5, 2.0);
    for n in 0..3 {
        assert_eq!(
            grid_convergence_index(&levels[..n], 1.25),
            Err(ConvergenceError::TooFewLevels(n))
        );
    }
}

#[test]
fn nan_and_infinite_inputs_rejected() {
    let base = three(&synthetic(&CONSTANT, 0.5, 2.0));
    for index in 0..3 {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut v = base;
            v[index].value = bad;
            assert_eq!(
                observed_order(&v),
                Err(ConvergenceError::NonFinite { index })
            );
            assert_eq!(
                grid_convergence_index(&v, 1.25),
                Err(ConvergenceError::NonFinite { index })
            );
            let mut h = base;
            h[index].h = bad;
            assert_eq!(
                observed_order(&h),
                Err(ConvergenceError::NonFinite { index })
            );
        }
    }
}

#[test]
fn zero_and_negative_spacing_rejected() {
    assert_eq!(
        observed_order(&[lvl(0.4, 1.08), lvl(0.2, 1.02), lvl(0.0, 1.0)]),
        Err(ConvergenceError::NonPositiveSpacing { index: 2 })
    );
    assert_eq!(
        observed_order(&[lvl(-0.4, 1.08), lvl(-0.2, 1.02), lvl(-0.1, 1.005)]),
        Err(ConvergenceError::NonPositiveSpacing { index: 0 })
    );
    assert_eq!(
        grid_convergence_index(&[lvl(0.4, 1.08), lvl(-0.2, 1.02), lvl(0.1, 1.005)], 1.25),
        Err(ConvergenceError::NonPositiveSpacing { index: 1 })
    );
}

#[test]
fn non_decreasing_spacing_rejected() {
    assert_eq!(
        observed_order(&[lvl(0.4, 1.08), lvl(0.4, 1.02), lvl(0.1, 1.005)]),
        Err(ConvergenceError::NotRefining { index: 1 })
    );
    assert_eq!(
        observed_order(&[lvl(0.4, 1.08), lvl(0.2, 1.02), lvl(0.3, 1.005)]),
        Err(ConvergenceError::NotRefining { index: 2 })
    );
}

#[test]
fn unsorted_input_rejected_not_sorted() {
    // Fine to coarse is a valid study in the wrong order: it must be rejected.
    let mut levels = synthetic(&CONSTANT, 0.5, 2.0);
    levels.reverse();
    assert_eq!(
        observed_order(&three(&levels)),
        Err(ConvergenceError::NotRefining { index: 1 })
    );
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::NotRefining { index: 1 })
    );
    // An unsorted coarse level beyond the finest three is still rejected.
    let mut extra = synthetic(&CONSTANT, 0.5, 2.0);
    extra.insert(0, lvl(0.3, 1.045));
    assert_eq!(
        grid_convergence_index(&extra, 1.25),
        Err(ConvergenceError::NotRefining { index: 1 })
    );
}

#[test]
fn oscillatory_convergence_rejected() {
    let levels = [lvl(0.4, 1.1), lvl(0.2, 0.95), lvl(0.1, 1.01)];
    assert_eq!(
        observed_order(&levels),
        Err(ConvergenceError::OscillatoryConvergence)
    );
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::OscillatoryConvergence)
    );
}

#[test]
fn equal_values_give_zero_difference() {
    assert_eq!(
        observed_order(&[lvl(0.4, 1.0), lvl(0.2, 1.0), lvl(0.1, 1.0)]),
        Err(ConvergenceError::ZeroDifference)
    );
    assert_eq!(
        observed_order(&[lvl(0.4, 1.1), lvl(0.2, 1.0), lvl(0.1, 1.0)]),
        Err(ConvergenceError::ZeroDifference)
    );
    assert_eq!(
        grid_convergence_index(&[lvl(0.4, 1.0), lvl(0.2, 1.0), lvl(0.1, 1.1)], 1.25),
        Err(ConvergenceError::ZeroDifference)
    );
}

#[test]
fn equal_differences_with_constant_ratio_are_indeterminate() {
    // ε32 == ε21 exactly with an exact constant ratio means p = 0: no
    // convergence observed. Values are exactly representable in binary.
    assert!(matches!(
        observed_order(&[lvl(0.5, 3.0), lvl(0.25, 2.0), lvl(0.125, 1.0)]),
        Err(ConvergenceError::IndeterminateOrder(_))
    ));
}

#[test]
fn safety_factor_out_of_range_rejected() {
    let levels = synthetic(&CONSTANT, 0.5, 2.0);
    for fs in [0.0, 0.999, 3.001, -1.25, f64::NAN, f64::INFINITY] {
        match grid_convergence_index(&levels, fs) {
            Err(ConvergenceError::BadSafetyFactor(got)) => {
                assert!(got.to_bits() == fs.to_bits(), "fs = {fs}");
            }
            other => panic!("fs = {fs}: expected BadSafetyFactor, got {other:?}"),
        }
    }
    assert!(grid_convergence_index(&levels, 1.0).is_ok());
    assert!(grid_convergence_index(&levels, 3.0).is_ok());
}

#[test]
fn zero_solution_value_rejected_for_relative_gci() {
    // A monotone study whose fine-grid value is exactly zero.
    let levels = [lvl(0.4, 0.06), lvl(0.2, 0.015), lvl(0.1, 0.0)];
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::ZeroValue { index: 2 })
    );
    // The order itself is still well defined.
    assert!(observed_order(&levels).is_ok());
}

#[test]
fn results_deterministic_across_calls() {
    let levels = synthetic(&NON_CONSTANT, 0.5, 2.0);
    let first: GciReport = grid_convergence_index(&levels, 1.25).unwrap();
    let p0 = observed_order(&three(&levels)).unwrap();
    for _ in 0..16 {
        let again = grid_convergence_index(&levels, 1.25).unwrap();
        assert_eq!(first.order.to_bits(), again.order.to_bits());
        assert_eq!(first.extrapolated.to_bits(), again.extrapolated.to_bits());
        assert_eq!(first.gci_fine.to_bits(), again.gci_fine.to_bits());
        assert_eq!(first.gci_coarse.to_bits(), again.gci_coarse.to_bits());
        assert_eq!(
            first.asymptotic_ratio.to_bits(),
            again.asymptotic_ratio.to_bits()
        );
        assert_eq!(
            p0.to_bits(),
            observed_order(&three(&levels)).unwrap().to_bits()
        );
    }
}

#[test]
fn errors_display_and_iteration_bound_exposed() {
    assert_eq!(MAX_ORDER_ITERATIONS, 50);
    let msgs = [
        ConvergenceError::TooFewLevels(2).to_string(),
        ConvergenceError::OscillatoryConvergence.to_string(),
        ConvergenceError::BadSafetyFactor(4.0).to_string(),
        ConvergenceError::NotRefining { index: 1 }.to_string(),
    ];
    assert!(msgs[0].contains('2'));
    assert!(msgs[1].contains("oscillatory"));
    assert!(msgs[2].contains('4'));
    assert!(msgs[3].contains("index 1"));
    let err: Box<dyn std::error::Error> = Box::new(ConvergenceError::ZeroDifference);
    assert!(!err.to_string().is_empty());
}

// HR-G2001 regression: finite inputs that overflow or divide by an underflowed
// value must fail closed instead of returning non-finite numbers inside Ok.

#[test]
fn richardson_overflow_fails_closed() {
    assert_eq!(
        richardson_extrapolate(1e308, -1e308, 2.0, 2.0),
        Err(ConvergenceError::NonFiniteResult)
    );
    assert_eq!(
        richardson_extrapolate(-1e308, 1e308, 2.0, 2.0),
        Err(ConvergenceError::NonFiniteResult)
    );
}

#[test]
fn gci_extrapolation_overflow_fails_closed() {
    let levels = [lvl(4.0, 1e308), lvl(2.0, -1e307), lvl(1.0, -1e308)];
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::NonFiniteResult)
    );
}

#[test]
fn gci_subnormal_medium_value_fails_closed() {
    // gci_coarse and asymptotic_ratio were +inf before the fix.
    let levels = [lvl(4.0, 2.0), lvl(2.0, 1e-310), lvl(1.0, -1.0)];
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::NonFiniteResult)
    );
}

#[test]
fn gci_subnormal_fine_value_fails_closed() {
    // gci_fine was +inf before the fix.
    let levels = [lvl(4.0, 3.0), lvl(2.0, 1.0), lvl(1.0, 1e-310)];
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::NonFiniteResult)
    );
}

#[test]
fn gci_normal_tiny_fine_value_fails_closed() {
    // All inputs are normal f64; gci_fine was +inf before the fix.
    let levels = [lvl(4.0, 1e200), lvl(2.0, 1e100), lvl(1.0, 1e-210)];
    assert_eq!(
        grid_convergence_index(&levels, 1.25),
        Err(ConvergenceError::NonFiniteResult)
    );
}

#[test]
fn gci_ok_reports_are_always_finite() {
    // Sweep magnitudes across the f64 range; every Ok report must be finite.
    let mags = [
        1e-300, 1e-200, 1e-100, 1e-10, 1.0, 1e10, 1e100, 1e200, 1e300,
    ];
    for &a in &mags {
        for &b in &mags {
            for &c in &mags {
                for signs in [(1.0, 1.0, 1.0), (1.0, 1.0, -1.0), (1.0, -1.0, -1.0)] {
                    let levels = [
                        lvl(4.0, signs.0 * a),
                        lvl(2.0, signs.1 * b),
                        lvl(1.0, signs.2 * c),
                    ];
                    if let Ok(r) = grid_convergence_index(&levels, 1.25) {
                        assert!(
                            r.order.is_finite()
                                && r.extrapolated.is_finite()
                                && r.gci_fine.is_finite()
                                && r.gci_coarse.is_finite()
                                && r.asymptotic_ratio.is_finite(),
                            "non-finite Ok report {r:?} for {levels:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn non_finite_result_error_displays() {
    let msg = ConvergenceError::NonFiniteResult.to_string();
    assert!(msg.contains("non-finite"));
}
