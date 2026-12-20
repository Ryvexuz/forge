use cam::scallop_height::{
    Cutter, ScallopError, SurfaceKind, scallop_from_stepover, stepover_from_scallop,
};

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected}, got {actual} (tol {tol})"
    );
}

const BALL: Cutter = Cutter::Ball { radius: 5.0 };
const BULL: Cutter = Cutter::BullNose {
    radius: 6.0,
    corner_radius: 1.5,
};
const FLAT_END: Cutter = Cutter::Flat { radius: 4.0 };

fn surfaces() -> [SurfaceKind; 3] {
    [
        SurfaceKind::Flat,
        SurfaceKind::Convex { radius: 20.0 },
        SurfaceKind::Concave { radius: 20.0 },
    ]
}

/// Stepovers strictly inside each rounded cutter's scalloping range.
fn rounded_cases() -> Vec<(Cutter, Vec<f64>)> {
    vec![
        (BALL, vec![0.01, 0.3, 1.0, 2.5, 5.0, 7.5, 9.0, 9.9]),
        (BULL, vec![9.01, 9.3, 10.0, 11.0, 11.9]),
        (
            Cutter::BullNose {
                radius: 3.0,
                corner_radius: 3.0,
            },
            vec![0.2, 1.0, 3.0, 5.5],
        ),
    ]
}

#[test]
fn ball_flat_matches_closed_form_at_several_points() {
    let r: f64 = 5.0;
    for s in [0.1, 1.0, 2.0, 4.0, 6.0, 8.0, 9.5] {
        let expected = r - (r * r - (s / 2.0) * (s / 2.0)).sqrt();
        let h = scallop_from_stepover(BALL, SurfaceKind::Flat, s).unwrap();
        assert_close(h, expected, 1e-12);
    }
}

#[test]
fn ball_flat_known_values() {
    // s = R * sqrt(3): (s/2)^2 = 3R^2/4, h = R - R/2.
    let h = scallop_from_stepover(BALL, SurfaceKind::Flat, 5.0 * 3f64.sqrt()).unwrap();
    assert_close(h, 2.5, 1e-12);
    // 3-4-5 triangle: s/2 = 3 gives h = 5 - 4 = 1.
    let h = scallop_from_stepover(BALL, SurfaceKind::Flat, 6.0).unwrap();
    assert_close(h, 1.0, 1e-14);
}

#[test]
fn ball_flat_inverse_is_closed_form() {
    let s = stepover_from_scallop(BALL, SurfaceKind::Flat, 1.0).unwrap();
    assert_close(s, 6.0, 1e-13);
    let s = stepover_from_scallop(BALL, SurfaceKind::Flat, 2.5).unwrap();
    assert_close(s, 5.0 * 3f64.sqrt(), 1e-13);
}

#[test]
fn round_trip_stepover_scallop_stepover_for_rounded_cutters_on_all_surfaces() {
    for (cutter, stepovers) in rounded_cases() {
        for surface in surfaces() {
            for &s in &stepovers {
                let h = scallop_from_stepover(cutter, surface, s).unwrap();
                assert!(h > 0.0, "{cutter:?} {surface:?} s={s}");
                let back = stepover_from_scallop(cutter, surface, h).unwrap();
                assert_close(back, s, 1e-10);
            }
        }
    }
}

#[test]
fn round_trip_scallop_stepover_scallop_for_rounded_cutters_on_all_surfaces() {
    for (cutter, _) in rounded_cases() {
        for surface in surfaces() {
            for h in [1e-6, 1e-3, 0.01, 0.1, 0.5] {
                let s = stepover_from_scallop(cutter, surface, h).unwrap();
                let back = scallop_from_stepover(cutter, surface, s).unwrap();
                assert_close(back, h, 1e-12 * h.max(1e-3));
            }
        }
    }
}

#[test]
fn flat_end_round_trip_returns_full_width_and_zero_scallop() {
    for surface in surfaces() {
        let s = stepover_from_scallop(FLAT_END, surface, 0.05).unwrap();
        assert_eq!(s, 8.0);
        assert_eq!(scallop_from_stepover(FLAT_END, surface, s).unwrap(), 0.0);
    }
}

#[test]
fn small_stepover_asymptote_is_s_squared_over_8r() {
    let r = 5.0;
    for s in [1e-6, 1e-4, 1e-3] {
        let h = scallop_from_stepover(BALL, SurfaceKind::Flat, s).unwrap();
        let approx = s * s / (8.0 * r);
        assert!((h - approx).abs() <= approx * 1e-5, "s={s} h={h}");
    }
}

#[test]
fn small_stepover_curved_asymptotes_use_effective_radius() {
    let (r, rho, s) = (5.0, 20.0, 1e-4);
    let convex = scallop_from_stepover(BALL, SurfaceKind::Convex { radius: rho }, s).unwrap();
    let concave = scallop_from_stepover(BALL, SurfaceKind::Concave { radius: rho }, s).unwrap();
    let convex_eff = r * (rho + r) / rho;
    let concave_eff = r * (rho - r) / rho;
    assert_close(convex / (s * s / (8.0 * convex_eff)), 1.0, 1e-6);
    assert_close(concave / (s * s / (8.0 * concave_eff)), 1.0, 1e-6);
}

#[test]
fn convex_below_flat_below_concave_at_same_stepover() {
    for (cutter, stepovers) in rounded_cases() {
        for &s in &stepovers {
            let flat = scallop_from_stepover(cutter, SurfaceKind::Flat, s).unwrap();
            let convex =
                scallop_from_stepover(cutter, SurfaceKind::Convex { radius: 20.0 }, s).unwrap();
            let concave =
                scallop_from_stepover(cutter, SurfaceKind::Concave { radius: 20.0 }, s).unwrap();
            assert!(convex < flat && flat < concave, "{cutter:?} s={s}");
        }
    }
}

#[test]
fn curved_surfaces_approach_flat_as_radius_grows() {
    let flat = scallop_from_stepover(BALL, SurfaceKind::Flat, 4.0).unwrap();
    let convex = scallop_from_stepover(BALL, SurfaceKind::Convex { radius: 1e9 }, 4.0).unwrap();
    let concave = scallop_from_stepover(BALL, SurfaceKind::Concave { radius: 1e9 }, 4.0).unwrap();
    assert_close(convex, flat, 1e-8);
    assert_close(concave, flat, 1e-8);
}

#[test]
fn convex_cusp_matches_circle_intersection_geometry() {
    // Cutter centres on a circle of radius D = rho + R about the origin,
    // separated by chord s; the cusp is the inner intersection of the two
    // cutter circles on the bisector.
    let (r, rho, s): (f64, f64, f64) = (5.0, 12.0, 6.0);
    let d = rho + r;
    let alpha = (s / (2.0 * d)).asin();
    let (c1, c2) = (
        (d * alpha.sin(), d * alpha.cos()),
        (-d * alpha.sin(), d * alpha.cos()),
    );
    assert_close(
        ((c1.0 - c2.0).powi(2) + (c1.1 - c2.1).powi(2)).sqrt(),
        s,
        1e-12,
    );
    let cusp_y = c1.1 - (r * r - c1.0 * c1.0).sqrt();
    let h = scallop_from_stepover(BALL, SurfaceKind::Convex { radius: rho }, s).unwrap();
    assert_close(h, cusp_y - rho, 1e-12);
}

#[test]
fn concave_cusp_matches_circle_intersection_geometry() {
    let (r, rho, s): (f64, f64, f64) = (5.0, 12.0, 6.0);
    let d = rho - r;
    let alpha = (s / (2.0 * d)).asin();
    let cusp_y = d * alpha.cos() + (r * r - (d * alpha.sin()).powi(2)).sqrt();
    let h = scallop_from_stepover(BALL, SurfaceKind::Concave { radius: rho }, s).unwrap();
    assert_close(h, rho - cusp_y, 1e-12);
}

#[test]
fn bull_nose_with_full_corner_equals_ball() {
    let bull = Cutter::BullNose {
        radius: 5.0,
        corner_radius: 5.0,
    };
    for surface in surfaces() {
        for s in [0.5, 3.0, 7.0, 9.0] {
            assert_eq!(
                scallop_from_stepover(bull, surface, s).unwrap(),
                scallop_from_stepover(BALL, surface, s).unwrap()
            );
        }
    }
}

#[test]
fn bull_nose_equals_ball_of_corner_radius_past_flat_bottom() {
    // BULL: R = 6, r = 1.5, flat bottom width 2 (R - r) = 9.
    let ball = Cutter::Ball { radius: 1.5 };
    for s_corner in [0.1, 1.0, 2.0, 2.9] {
        let bull = scallop_from_stepover(BULL, SurfaceKind::Flat, 9.0 + s_corner).unwrap();
        let ball = scallop_from_stepover(ball, SurfaceKind::Flat, s_corner).unwrap();
        assert_close(bull, ball, 1e-14);
    }
}

#[test]
fn bull_nose_flat_bottom_region_has_zero_scallop() {
    for surface in surfaces() {
        for s in [0.1, 4.5, 8.999, 9.0] {
            assert_eq!(scallop_from_stepover(BULL, surface, s).unwrap(), 0.0);
        }
        assert!(scallop_from_stepover(BULL, surface, 9.001).unwrap() > 0.0);
    }
}

#[test]
fn flat_end_mill_leaves_zero_scallop_up_to_full_width() {
    for surface in surfaces() {
        for s in [0.01, 1.0, 4.0, 7.99, 8.0] {
            assert_eq!(scallop_from_stepover(FLAT_END, surface, s).unwrap(), 0.0);
        }
        assert_eq!(
            scallop_from_stepover(FLAT_END, surface, 8.0001),
            Err(ScallopError::StepoverTooLarge)
        );
    }
}

#[test]
fn scallop_strictly_increases_with_stepover() {
    for (cutter, _) in rounded_cases() {
        for surface in surfaces() {
            let max = stepover_from_scallop(cutter, surface, 0.9).unwrap();
            let mut prev = 0.0;
            for i in 1..=200 {
                let s = max * f64::from(i) / 200.0;
                let h = scallop_from_stepover(cutter, surface, s).unwrap();
                assert!(h >= prev, "{cutter:?} {surface:?} s={s}");
                prev = h;
            }
        }
    }
    let mut prev = 0.0;
    for i in 1..200 {
        let s = 10.0 * f64::from(i) / 200.0;
        let h = scallop_from_stepover(BALL, SurfaceKind::Flat, s).unwrap();
        assert!(h > prev);
        prev = h;
    }
}

#[test]
fn rejects_non_finite_inputs() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let e = Err(ScallopError::NonFinite);
        assert_eq!(scallop_from_stepover(BALL, SurfaceKind::Flat, bad), e);
        assert_eq!(stepover_from_scallop(BALL, SurfaceKind::Flat, bad), e);
        assert_eq!(
            scallop_from_stepover(Cutter::Ball { radius: bad }, SurfaceKind::Flat, 1.0),
            e
        );
        assert_eq!(
            scallop_from_stepover(
                Cutter::BullNose {
                    radius: 5.0,
                    corner_radius: bad
                },
                SurfaceKind::Flat,
                1.0
            ),
            e
        );
        assert_eq!(
            scallop_from_stepover(Cutter::Flat { radius: bad }, SurfaceKind::Flat, 1.0),
            e
        );
        assert_eq!(
            scallop_from_stepover(BALL, SurfaceKind::Convex { radius: bad }, 1.0),
            e
        );
        assert_eq!(
            stepover_from_scallop(BALL, SurfaceKind::Concave { radius: bad }, 0.1),
            e
        );
    }
}

#[test]
fn rejects_non_positive_inputs() {
    for bad in [0.0, -0.0, -1.0] {
        assert_eq!(
            scallop_from_stepover(Cutter::Ball { radius: bad }, SurfaceKind::Flat, 1.0),
            Err(ScallopError::NonPositive("radius"))
        );
        assert_eq!(
            scallop_from_stepover(
                Cutter::BullNose {
                    radius: 5.0,
                    corner_radius: bad
                },
                SurfaceKind::Flat,
                1.0
            ),
            Err(ScallopError::NonPositive("corner_radius"))
        );
        assert_eq!(
            stepover_from_scallop(Cutter::Flat { radius: bad }, SurfaceKind::Flat, 0.1),
            Err(ScallopError::NonPositive("radius"))
        );
        assert_eq!(
            scallop_from_stepover(BALL, SurfaceKind::Convex { radius: bad }, 1.0),
            Err(ScallopError::NonPositive("surface radius"))
        );
        assert_eq!(
            scallop_from_stepover(BALL, SurfaceKind::Flat, bad),
            Err(ScallopError::NonPositive("stepover"))
        );
        assert_eq!(
            stepover_from_scallop(BALL, SurfaceKind::Flat, bad),
            Err(ScallopError::NonPositive("scallop_height"))
        );
    }
}

#[test]
fn rejects_corner_radius_above_tool_radius() {
    let cutter = Cutter::BullNose {
        radius: 2.0,
        corner_radius: 2.0001,
    };
    assert_eq!(
        scallop_from_stepover(cutter, SurfaceKind::Flat, 1.0),
        Err(ScallopError::CornerExceedsRadius)
    );
    assert_eq!(
        stepover_from_scallop(cutter, SurfaceKind::Flat, 0.1),
        Err(ScallopError::CornerExceedsRadius)
    );
}

#[test]
fn rejects_stepover_at_or_beyond_maximum() {
    for surface in surfaces() {
        for s in [10.0, 10.5, 1e6] {
            assert_eq!(
                scallop_from_stepover(BALL, surface, s),
                Err(ScallopError::StepoverTooLarge)
            );
        }
        assert_eq!(
            scallop_from_stepover(BULL, surface, 12.0),
            Err(ScallopError::StepoverTooLarge)
        );
    }
    // A tight concave surface also caps the stepover at 2 (rho - R).
    let tight = SurfaceKind::Concave { radius: 7.0 };
    assert!(scallop_from_stepover(BALL, tight, 3.9).is_ok());
    assert_eq!(
        scallop_from_stepover(BALL, tight, 4.0),
        Err(ScallopError::StepoverTooLarge)
    );
}

#[test]
fn rejects_scallop_at_or_beyond_reachable_maximum() {
    assert_eq!(
        stepover_from_scallop(BALL, SurfaceKind::Flat, 5.0),
        Err(ScallopError::ScallopTooLarge)
    );
    assert!(stepover_from_scallop(BALL, SurfaceKind::Flat, 4.999).is_ok());
    // Convex supremum is sqrt(rho^2 + 2 rho R) - rho < R.
    let rho = 20.0;
    let sup = (rho * rho + 2.0 * rho * 5.0_f64).sqrt() - rho;
    let convex = SurfaceKind::Convex { radius: rho };
    assert_eq!(
        stepover_from_scallop(BALL, convex, sup + 1e-9),
        Err(ScallopError::ScallopTooLarge)
    );
    assert!(stepover_from_scallop(BALL, convex, sup - 1e-6).is_ok());
    assert_eq!(
        stepover_from_scallop(BULL, SurfaceKind::Flat, 1.5),
        Err(ScallopError::ScallopTooLarge)
    );
    assert_eq!(
        stepover_from_scallop(FLAT_END, SurfaceKind::Flat, 4.0),
        Err(ScallopError::ScallopTooLarge)
    );
}

#[test]
fn rejects_concave_radius_not_above_cutter_radius() {
    for rho in [5.0, 4.0, 0.5] {
        let surface = SurfaceKind::Concave { radius: rho };
        for cutter in [BALL, Cutter::Flat { radius: 5.0 }] {
            assert_eq!(
                scallop_from_stepover(cutter, surface, 1.0),
                Err(ScallopError::ConcaveRadiusTooSmall)
            );
            assert_eq!(
                stepover_from_scallop(cutter, surface, 0.1),
                Err(ScallopError::ConcaveRadiusTooSmall)
            );
        }
    }
    // The bull-nose limit is the tool radius, not the corner radius.
    assert_eq!(
        scallop_from_stepover(BULL, SurfaceKind::Concave { radius: 5.0 }, 10.0),
        Err(ScallopError::ConcaveRadiusTooSmall)
    );
}

#[test]
fn results_are_deterministic() {
    for (cutter, stepovers) in rounded_cases() {
        for surface in surfaces() {
            for &s in &stepovers {
                let a = scallop_from_stepover(cutter, surface, s).unwrap();
                let b = scallop_from_stepover(cutter, surface, s).unwrap();
                assert_eq!(a.to_bits(), b.to_bits());
                let x = stepover_from_scallop(cutter, surface, a).unwrap();
                let y = stepover_from_scallop(cutter, surface, a).unwrap();
                assert_eq!(x.to_bits(), y.to_bits());
            }
        }
    }
}

#[test]
fn doubling_every_length_doubles_the_scallop() {
    let scale = |c: Cutter| match c {
        Cutter::Ball { radius } => Cutter::Ball {
            radius: 2.0 * radius,
        },
        Cutter::BullNose {
            radius,
            corner_radius,
        } => Cutter::BullNose {
            radius: 2.0 * radius,
            corner_radius: 2.0 * corner_radius,
        },
        Cutter::Flat { radius } => Cutter::Flat {
            radius: 2.0 * radius,
        },
    };
    let scale_surface = |s: SurfaceKind| match s {
        SurfaceKind::Flat => SurfaceKind::Flat,
        SurfaceKind::Convex { radius } => SurfaceKind::Convex {
            radius: 2.0 * radius,
        },
        SurfaceKind::Concave { radius } => SurfaceKind::Concave {
            radius: 2.0 * radius,
        },
    };
    for (cutter, stepovers) in rounded_cases() {
        for surface in surfaces() {
            for &s in &stepovers {
                let h = scallop_from_stepover(cutter, surface, s).unwrap();
                let h2 =
                    scallop_from_stepover(scale(cutter), scale_surface(surface), 2.0 * s).unwrap();
                assert_close(h2, 2.0 * h, 1e-14 * h.max(1.0));
                let s2 =
                    stepover_from_scallop(scale(cutter), scale_surface(surface), 2.0 * h).unwrap();
                assert_close(s2, 2.0 * s, 1e-9);
            }
        }
    }
}

#[test]
fn error_display_is_descriptive() {
    assert_eq!(
        ScallopError::NonPositive("stepover").to_string(),
        "stepover must be positive"
    );
    assert!(
        ScallopError::ConcaveRadiusTooSmall
            .to_string()
            .contains("concave")
    );
}

fn scaled_cutter(c: Cutter, k: f64) -> Cutter {
    match c {
        Cutter::Ball { radius } => Cutter::Ball { radius: k * radius },
        Cutter::BullNose {
            radius,
            corner_radius,
        } => Cutter::BullNose {
            radius: k * radius,
            corner_radius: k * corner_radius,
        },
        Cutter::Flat { radius } => Cutter::Flat { radius: k * radius },
    }
}

fn scaled_surface(s: SurfaceKind, k: f64) -> SurfaceKind {
    match s {
        SurfaceKind::Flat => SurfaceKind::Flat,
        SurfaceKind::Convex { radius } => SurfaceKind::Convex { radius: k * radius },
        SurfaceKind::Concave { radius } => SurfaceKind::Concave { radius: k * radius },
    }
}

fn assert_rel(actual: f64, expected: f64, rel: f64) {
    assert!(
        actual.is_finite() && (actual - expected).abs() <= rel * expected.abs(),
        "expected {expected}, got {actual} (rel {rel})"
    );
}

/// HR-G2803 #1: the formulas are homogeneous of degree one, so scaling every
/// length by a power of ten must scale the result, with no overflow to
/// `inf`, NaN collapsed to `0`, or underflow to `0` at extreme magnitudes.
#[test]
fn extreme_scales_neither_overflow_nor_underflow() {
    let cases = [
        (Cutter::Ball { radius: 1.0 }, 1.0),
        (Cutter::Ball { radius: 1.0 }, 1.9),
        (
            Cutter::BullNose {
                radius: 1.0,
                corner_radius: 0.5,
            },
            1.5,
        ),
    ];
    let unit_surfaces = [
        SurfaceKind::Flat,
        SurfaceKind::Convex { radius: 1.0 },
        SurfaceKind::Concave { radius: 3.0 },
    ];
    for k in [1e200, 1e-200, 1e150, 1e-150, 1e-300] {
        for (cutter, s) in cases {
            for surface in unit_surfaces {
                let h1 = scallop_from_stepover(cutter, surface, s).unwrap();
                let (ck, sk) = (scaled_cutter(cutter, k), scaled_surface(surface, k));
                let hk = scallop_from_stepover(ck, sk, k * s).unwrap();
                assert_rel(hk, k * h1, 1e-13);
                let back = stepover_from_scallop(ck, sk, hk).unwrap();
                assert_rel(back, k * s, 1e-9);
                assert!(scallop_from_stepover(ck, sk, back).unwrap() <= hk);
            }
        }
    }
    // Reviewer's examples: R = s = 1e200 must give ~1.34e199 on a flat
    // surface, and a convex surface must not silently report zero.
    let big = Cutter::Ball { radius: 1e200 };
    let flat = scallop_from_stepover(big, SurfaceKind::Flat, 1e200).unwrap();
    assert_rel(flat, 1e200 * (1.0 - 0.75f64.sqrt()), 1e-14);
    let convex = scallop_from_stepover(big, SurfaceKind::Convex { radius: 1e200 }, 1e200).unwrap();
    assert!(convex > 0.0 && convex < flat);
    let tiny = Cutter::Ball { radius: 1e-200 };
    let h = scallop_from_stepover(tiny, SurfaceKind::Flat, 1e-200).unwrap();
    assert_rel(h, 1e-200 * (1.0 - 0.75f64.sqrt()), 1e-14);
    assert!(stepover_from_scallop(tiny, SurfaceKind::Flat, 0.5 * h).unwrap() > 0.0);
}

/// HR-G2803 #1: `rho + R` and the bisection bracket sum overflow near
/// `f64::MAX`; results must stay finite and scale correctly.
#[test]
fn near_f64_max_lengths_stay_finite() {
    let k = 1e308;
    let unit = Cutter::Ball { radius: 1.0 };
    let big = Cutter::Ball { radius: k };
    for surface in [SurfaceKind::Flat, SurfaceKind::Convex { radius: 1.0 }] {
        let h1 = scallop_from_stepover(unit, surface, 1.0).unwrap();
        let sk = scaled_surface(surface, k);
        let hk = scallop_from_stepover(big, sk, k).unwrap();
        assert_rel(hk, k * h1, 1e-13);
        let back = stepover_from_scallop(big, sk, hk).unwrap();
        assert_rel(back, k, 1e-9);
    }
    // A stepover whose true value exceeds f64::MAX fails closed rather than
    // returning infinity.
    let max_ball = Cutter::Ball { radius: f64::MAX };
    assert!(scallop_from_stepover(max_ball, SurfaceKind::Flat, f64::MAX).is_ok());
    assert_eq!(
        stepover_from_scallop(max_ball, SurfaceKind::Flat, 0.9 * f64::MAX),
        Err(ScallopError::StepoverOverflow)
    );
    let max_flat = Cutter::Flat { radius: f64::MAX };
    assert_eq!(
        scallop_from_stepover(max_flat, SurfaceKind::Flat, f64::MAX),
        Ok(0.0)
    );
    assert_eq!(
        stepover_from_scallop(max_flat, SurfaceKind::Flat, 1.0),
        Err(ScallopError::StepoverOverflow)
    );
    let max_bull = Cutter::BullNose {
        radius: f64::MAX,
        corner_radius: 1.0,
    };
    assert_eq!(
        stepover_from_scallop(max_bull, SurfaceKind::Flat, 0.5),
        Err(ScallopError::StepoverOverflow)
    );
    assert!(!ScallopError::StepoverOverflow.to_string().is_empty());
}

/// HR-G2803 #2: a target just below the supremum must yield a stepover that
/// `scallop_from_stepover` accepts, with a cusp not above the target.
#[test]
fn target_just_below_supremum_round_trips_within_bounds() {
    let cases = [
        (BALL, SurfaceKind::Flat),
        (BALL, SurfaceKind::Convex { radius: 20.0 }),
        (BALL, SurfaceKind::Concave { radius: 20.0 }),
        (BALL, SurfaceKind::Concave { radius: 7.0 }),
        (BULL, SurfaceKind::Flat),
        (BULL, SurfaceKind::Convex { radius: 20.0 }),
        (BULL, SurfaceKind::Concave { radius: 20.0 }),
    ];
    for (cutter, surface) in cases {
        // Locate the supremum: the smallest target that is rejected.
        let (mut ok, mut bad) = (1e-6_f64, 100.0_f64);
        assert!(stepover_from_scallop(cutter, surface, bad).is_err());
        while ok.next_up() < bad {
            let mid = ok + 0.5 * (bad - ok);
            if stepover_from_scallop(cutter, surface, mid).is_ok() {
                ok = mid;
            } else {
                bad = mid;
            }
        }
        assert_eq!(
            stepover_from_scallop(cutter, surface, bad),
            Err(ScallopError::ScallopTooLarge)
        );
        for target in [ok, ok.next_down(), ok.next_down().next_down()] {
            let s = stepover_from_scallop(cutter, surface, target).unwrap();
            let h = scallop_from_stepover(cutter, surface, s)
                .unwrap_or_else(|e| panic!("{cutter:?} {surface:?} target={target}: {e}"));
            assert!(h <= target, "{cutter:?} {surface:?} {h} > {target}");
        }
    }
}

/// HR-G2803 #2: across the whole range the returned stepover never exceeds
/// the target when fed back, and the next representable stepover does (or
/// is out of range) for bisection-inverted curved surfaces.
#[test]
fn stepover_never_overshoots_target() {
    for (cutter, _) in rounded_cases() {
        for surface in surfaces() {
            for i in 1..400 {
                let target = 1.4 * f64::from(i) / 400.0;
                let Ok(s) = stepover_from_scallop(cutter, surface, target) else {
                    continue;
                };
                let h = scallop_from_stepover(cutter, surface, s).unwrap();
                assert!(h <= target, "{cutter:?} {surface:?} {h} > {target}");
                if matches!(cutter, Cutter::Ball { .. }) && surface != SurfaceKind::Flat {
                    match scallop_from_stepover(cutter, surface, s.next_up()) {
                        Ok(above) => assert!(above > target, "{cutter:?} {surface:?} {target}"),
                        Err(e) => assert_eq!(e, ScallopError::StepoverTooLarge),
                    }
                }
            }
        }
    }
}
