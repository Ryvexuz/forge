use eda_pcb::annular_ring::{
    PadDrill, RingError, RingRules, RingViolation, aspect_ratio, check, min_pad_for_drill,
    nominal_ring, worst_case_ring,
};

fn default_rules() -> RingRules {
    RingRules {
        min_annular_ring_mm: 0.10,
        drill_position_tolerance_mm: 0.05,
        max_aspect_ratio: 8.0,
        min_drill_mm: 0.20,
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: actual={actual:.15}, expected={expected:.15}, diff={diff:.3e}, tol={tol:.3e}"
    );
}

#[test]
fn nominal_ring_0_6_over_0_3_is_0_15() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let ring = nominal_ring(&pd).unwrap();
    assert_close(ring, 0.15, 1e-12, "nominal_ring 0.6/0.3");
}

#[test]
fn nominal_ring_scales_across_pad_sizes() {
    let pd = PadDrill {
        pad_diameter_mm: 1.5,
        drill_diameter_mm: 0.9,
        plated: false,
    };
    assert_close(nominal_ring(&pd).unwrap(), 0.30, 1e-12, "1.5/0.9");
}

#[test]
fn worst_case_ring_with_tol_0_05_is_0_10() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let wc = worst_case_ring(&pd, 0.05).unwrap();
    assert_close(wc, 0.10, 1e-12, "worst_case_ring 0.6/0.3 tol 0.05");
}

#[test]
fn worst_case_ring_zero_tolerance_equals_nominal() {
    let pd = PadDrill {
        pad_diameter_mm: 0.8,
        drill_diameter_mm: 0.4,
        plated: true,
    };
    let nom = nominal_ring(&pd).unwrap();
    let wc = worst_case_ring(&pd, 0.0).unwrap();
    assert_eq!(wc, nom);
}

#[test]
fn worst_case_ring_negative_when_tolerance_exceeds_nominal() {
    let pd = PadDrill {
        pad_diameter_mm: 0.4,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let wc = worst_case_ring(&pd, 0.08).unwrap();
    assert_close(wc, -0.03, 1e-12, "negative worst-case ring");
}

#[test]
fn aspect_ratio_1_6_over_0_2_is_8() {
    let ar = aspect_ratio(1.6, 0.2).unwrap();
    assert_close(ar, 8.0, 1e-12, "aspect_ratio 1.6/0.2");
}

#[test]
fn aspect_ratio_additional_values() {
    assert_close(aspect_ratio(0.8, 0.25).unwrap(), 3.2, 1e-12, "0.8/0.25");
    assert_close(aspect_ratio(3.2, 0.4).unwrap(), 8.0, 1e-12, "3.2/0.4");
}

#[test]
fn clean_pad_passes_with_empty_vec() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let violations = check(&pd, 1.6, &default_rules()).unwrap();
    assert!(
        violations.is_empty(),
        "expected no violations: {violations:?}"
    );
}

#[test]
fn exact_at_limit_passes_all_checks() {
    let pd = PadDrill {
        pad_diameter_mm: 0.5,
        drill_diameter_mm: 0.2,
        plated: true,
    };
    let violations = check(&pd, 1.6, &default_rules()).unwrap();
    assert!(
        violations.is_empty(),
        "exact-at-limit should pass: {violations:?}"
    );
}

#[test]
fn within_1e9_tolerance_passes_ring_drill_and_aspect() {
    let rules = default_rules();
    // Ring slightly under 0.10 by 5e-10 mm: pad = 0.2 + 2 * (0.10 + 0.05 - 5e-10)
    let pd_ring = PadDrill {
        pad_diameter_mm: 0.5 - 1e-9,
        drill_diameter_mm: 0.2,
        plated: true,
    };
    assert!(check(&pd_ring, 1.6, &rules).unwrap().is_empty());

    // Drill slightly under 0.20 by 5e-10 mm
    let pd_drill = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.2 - 5e-10,
        plated: true,
    };
    assert!(check(&pd_drill, 1.59, &rules).unwrap().is_empty());

    // Aspect ratio slightly over 8.0 by 5e-10
    let pd_ar = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.2,
        plated: true,
    };
    assert!(check(&pd_ar, 1.6 + 1e-10, &rules).unwrap().is_empty());
}

#[test]
fn just_below_ring_limit_fails() {
    let rules = default_rules();
    // Worst-case ring is 0.10 - 2e-9 mm, outside the 1e-9 mm tolerance.
    let pd = PadDrill {
        pad_diameter_mm: 0.5 - 4e-9,
        drill_diameter_mm: 0.2,
        plated: true,
    };
    let violations = check(&pd, 1.6, &rules).unwrap();
    assert_eq!(violations.len(), 1);
    match violations[0] {
        RingViolation::AnnularRingBelowMin {
            actual_mm,
            required_mm,
        } => {
            assert_close(actual_mm, 0.10 - 2e-9, 1e-12, "actual ring");
            assert_eq!(required_mm, 0.10);
        }
        other => panic!("expected AnnularRingBelowMin, got {other:?}"),
    }
}

#[test]
fn just_below_drill_limit_and_just_above_aspect_fail() {
    let rules = default_rules();
    let pd_drill = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.2 - 2e-9,
        plated: true,
    };
    let v_drill = check(&pd_drill, 1.5, &rules).unwrap();
    assert!(matches!(
        v_drill.as_slice(),
        [RingViolation::DrillBelowMin { .. }]
    ));

    let pd_ar = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.2,
        plated: true,
    };
    // thickness = (8.0 + 2e-9) * 0.2 = 1.6 + 4e-10
    let v_ar = check(&pd_ar, 1.6 + 4e-10, &rules).unwrap();
    assert!(matches!(
        v_ar.as_slice(),
        [RingViolation::AspectRatioExceeded { .. }]
    ));
}

#[test]
fn breakout_detected_when_worst_case_ring_is_negative() {
    let pd = PadDrill {
        pad_diameter_mm: 0.35,
        drill_diameter_mm: 0.30,
        plated: true,
    };
    let rules = RingRules {
        min_annular_ring_mm: 0.10,
        drill_position_tolerance_mm: 0.05,
        max_aspect_ratio: 10.0,
        min_drill_mm: 0.20,
    };
    let violations = check(&pd, 1.6, &rules).unwrap();
    assert_eq!(violations.len(), 2);
    assert!(matches!(
        violations[0],
        RingViolation::AnnularRingBelowMin { .. }
    ));
    match violations[1] {
        RingViolation::Breakout { worst_case_ring_mm } => {
            assert_close(worst_case_ring_mm, -0.025, 1e-12, "breakout ring");
        }
        other => panic!("expected Breakout, got {other:?}"),
    }
}

#[test]
fn zero_worst_case_ring_does_not_trigger_breakout() {
    let pd = PadDrill {
        pad_diameter_mm: 0.4,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let rules = RingRules {
        min_annular_ring_mm: 0.0,
        drill_position_tolerance_mm: 0.05,
        max_aspect_ratio: 10.0,
        min_drill_mm: 0.20,
    };
    assert!(check(&pd, 1.6, &rules).unwrap().is_empty());
}

#[test]
fn unplated_hole_skips_aspect_ratio_check() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.2,
        plated: false,
    };
    let rules = default_rules();
    // Aspect ratio is 10.0 / 0.2 = 50.0, far above max 8.0.
    let violations = check(&pd, 10.0, &rules).unwrap();
    assert!(
        violations.is_empty(),
        "unplated hole must skip aspect ratio check: {violations:?}"
    );
}

#[test]
fn unplated_hole_still_checks_drill_ring_and_breakout() {
    let pd = PadDrill {
        pad_diameter_mm: 0.16,
        drill_diameter_mm: 0.15,
        plated: false,
    };
    let violations = check(&pd, 10.0, &default_rules()).unwrap();
    assert_eq!(violations.len(), 3);
    assert!(matches!(violations[0], RingViolation::DrillBelowMin { .. }));
    assert!(matches!(
        violations[1],
        RingViolation::AnnularRingBelowMin { .. }
    ));
    assert!(matches!(violations[2], RingViolation::Breakout { .. }));
}

#[test]
fn multiple_violations_in_fixed_order() {
    let pd = PadDrill {
        pad_diameter_mm: 0.16,
        drill_diameter_mm: 0.15,
        plated: true,
    };
    let violations = check(&pd, 2.0, &default_rules()).unwrap();
    assert_eq!(violations.len(), 4);
    assert!(matches!(violations[0], RingViolation::DrillBelowMin { .. }));
    assert!(matches!(
        violations[1],
        RingViolation::AnnularRingBelowMin { .. }
    ));
    assert!(matches!(violations[2], RingViolation::Breakout { .. }));
    assert!(matches!(
        violations[3],
        RingViolation::AspectRatioExceeded { .. }
    ));
}

#[test]
fn drill_below_min_violation_fields() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.15,
        plated: true,
    };
    let rules = RingRules {
        min_annular_ring_mm: 0.10,
        drill_position_tolerance_mm: 0.05,
        max_aspect_ratio: 12.0,
        min_drill_mm: 0.25,
    };
    let violations = check(&pd, 1.6, &rules).unwrap();
    assert_eq!(
        violations,
        vec![RingViolation::DrillBelowMin {
            actual_mm: 0.15,
            min_mm: 0.25,
        }]
    );
}

#[test]
fn min_pad_for_drill_formula_and_round_trip() {
    let rules = default_rules();
    let pad = min_pad_for_drill(0.3, &rules).unwrap();
    assert_close(pad, 0.6, 1e-12, "min_pad_for_drill(0.3)");

    for &drill in &[0.2, 0.25, 0.3, 0.45, 0.8, 1.2] {
        for &min_ring in &[0.05, 0.1, 0.127, 0.15, 0.25] {
            for &tol in &[0.0, 0.025, 0.05, 0.075] {
                let r = RingRules {
                    min_annular_ring_mm: min_ring,
                    drill_position_tolerance_mm: tol,
                    max_aspect_ratio: 10.0,
                    min_drill_mm: 0.2,
                };
                let min_pad = min_pad_for_drill(drill, &r).unwrap();
                let pd = PadDrill {
                    pad_diameter_mm: min_pad,
                    drill_diameter_mm: drill,
                    plated: true,
                };
                let violations = check(&pd, 1.6, &r).unwrap();
                assert!(
                    violations.is_empty(),
                    "round-trip failed for drill={drill}, min_ring={min_ring}, tol={tol}: min_pad={min_pad}, violations={violations:?}"
                );
            }
        }
    }
}

#[test]
fn error_non_finite_inputs_and_overflow() {
    let ok_pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let ok_rules = default_rules();

    for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            nominal_ring(&PadDrill {
                pad_diameter_mm: bad,
                ..ok_pd
            }),
            Err(RingError::NonFinite)
        );
        assert_eq!(
            nominal_ring(&PadDrill {
                drill_diameter_mm: bad,
                ..ok_pd
            }),
            Err(RingError::NonFinite)
        );
        assert_eq!(worst_case_ring(&ok_pd, bad), Err(RingError::NonFinite));
        assert_eq!(aspect_ratio(bad, 0.3), Err(RingError::NonFinite));
        assert_eq!(aspect_ratio(1.6, bad), Err(RingError::NonFinite));
        assert_eq!(min_pad_for_drill(bad, &ok_rules), Err(RingError::NonFinite));
        assert_eq!(check(&ok_pd, bad, &ok_rules), Err(RingError::NonFinite));
        assert_eq!(
            check(
                &ok_pd,
                1.6,
                &RingRules {
                    min_annular_ring_mm: bad,
                    ..ok_rules
                }
            ),
            Err(RingError::NonFinite)
        );
        assert_eq!(
            check(
                &ok_pd,
                1.6,
                &RingRules {
                    drill_position_tolerance_mm: bad,
                    ..ok_rules
                }
            ),
            Err(RingError::NonFinite)
        );
        assert_eq!(
            check(
                &ok_pd,
                1.6,
                &RingRules {
                    max_aspect_ratio: bad,
                    ..ok_rules
                }
            ),
            Err(RingError::NonFinite)
        );
        assert_eq!(
            check(
                &ok_pd,
                1.6,
                &RingRules {
                    min_drill_mm: bad,
                    ..ok_rules
                }
            ),
            Err(RingError::NonFinite)
        );
    }

    // Overflow in division and addition must fail closed with NonFinite.
    assert_eq!(aspect_ratio(f64::MAX, 1e-300), Err(RingError::NonFinite));
    assert_eq!(
        min_pad_for_drill(
            f64::MAX,
            &RingRules {
                min_annular_ring_mm: f64::MAX,
                drill_position_tolerance_mm: 0.0,
                max_aspect_ratio: 1.0,
                min_drill_mm: 0.0,
            }
        ),
        Err(RingError::NonFinite)
    );
}

#[test]
fn error_non_positive_reports_field_name() {
    let ok_rules = default_rules();
    let ok_pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };

    for &bad in &[0.0, -0.0, -0.5] {
        assert_eq!(
            nominal_ring(&PadDrill {
                pad_diameter_mm: bad,
                ..ok_pd
            }),
            Err(RingError::NonPositive("pad_diameter_mm"))
        );
        assert_eq!(
            nominal_ring(&PadDrill {
                drill_diameter_mm: bad,
                ..ok_pd
            }),
            Err(RingError::NonPositive("drill_diameter_mm"))
        );
        assert_eq!(
            aspect_ratio(bad, 0.3),
            Err(RingError::NonPositive("board_thickness_mm"))
        );
        assert_eq!(
            aspect_ratio(1.6, bad),
            Err(RingError::NonPositive("drill_diameter_mm"))
        );
        assert_eq!(
            min_pad_for_drill(bad, &ok_rules),
            Err(RingError::NonPositive("drill_diameter_mm"))
        );
        assert_eq!(
            check(&ok_pd, bad, &ok_rules),
            Err(RingError::NonPositive("board_thickness_mm"))
        );
    }

    // Unplated holes still validate board_thickness_mm.
    let unplated = PadDrill {
        plated: false,
        ..ok_pd
    };
    assert_eq!(
        check(&unplated, 0.0, &ok_rules),
        Err(RingError::NonPositive("board_thickness_mm"))
    );
}

#[test]
fn error_drill_not_smaller_than_pad() {
    let rules = default_rules();
    for &(pad, drill) in &[(0.3, 0.3), (0.3, 0.35)] {
        let pd = PadDrill {
            pad_diameter_mm: pad,
            drill_diameter_mm: drill,
            plated: true,
        };
        assert_eq!(nominal_ring(&pd), Err(RingError::DrillNotSmallerThanPad));
        assert_eq!(
            worst_case_ring(&pd, 0.05),
            Err(RingError::DrillNotSmallerThanPad)
        );
        assert_eq!(
            check(&pd, 1.6, &rules),
            Err(RingError::DrillNotSmallerThanPad)
        );
    }
}

#[test]
fn error_negative_rule_and_tolerance_values() {
    let pd = PadDrill {
        pad_diameter_mm: 0.6,
        drill_diameter_mm: 0.3,
        plated: true,
    };
    let ok = default_rules();

    assert_eq!(
        worst_case_ring(&pd, -1e-6),
        Err(RingError::NegativeTolerance)
    );
    assert_eq!(
        check(
            &pd,
            1.6,
            &RingRules {
                min_annular_ring_mm: -0.01,
                ..ok
            }
        ),
        Err(RingError::NegativeTolerance)
    );
    assert_eq!(
        check(
            &pd,
            1.6,
            &RingRules {
                drill_position_tolerance_mm: -0.01,
                ..ok
            }
        ),
        Err(RingError::NegativeTolerance)
    );
    assert_eq!(
        check(
            &pd,
            1.6,
            &RingRules {
                max_aspect_ratio: -0.01,
                ..ok
            }
        ),
        Err(RingError::NegativeTolerance)
    );
    assert_eq!(
        check(
            &pd,
            1.6,
            &RingRules {
                min_drill_mm: -0.01,
                ..ok
            }
        ),
        Err(RingError::NegativeTolerance)
    );
    assert_eq!(
        min_pad_for_drill(
            0.3,
            &RingRules {
                min_annular_ring_mm: -0.01,
                ..ok
            }
        ),
        Err(RingError::NegativeTolerance)
    );
}

#[test]
fn error_display_messages_are_non_empty() {
    let errors = [
        RingError::NonFinite,
        RingError::NonPositive("pad_diameter_mm"),
        RingError::DrillNotSmallerThanPad,
        RingError::NegativeTolerance,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
    }
    assert!(
        RingError::NonPositive("board_thickness_mm")
            .to_string()
            .contains("board_thickness_mm")
    );
}

#[test]
fn check_is_deterministic_across_repeated_runs() {
    let pd = PadDrill {
        pad_diameter_mm: 0.16,
        drill_diameter_mm: 0.15,
        plated: true,
    };
    let rules = default_rules();
    let baseline = check(&pd, 2.0, &rules).unwrap();
    for _ in 0..10 {
        let run = check(&pd, 2.0, &rules).unwrap();
        assert_eq!(run, baseline);
    }
}
