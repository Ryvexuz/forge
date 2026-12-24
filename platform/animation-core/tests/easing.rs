use animation_core::easing::{
    CubicBezier, DEFAULT_BACK_S, DEFAULT_ELASTIC_PERIOD, Ease, EaseError, SOLVER_TOLERANCE,
    StepPosition,
};

fn all_non_step_eases() -> Vec<Ease> {
    vec![
        Ease::Linear,
        Ease::QuadIn,
        Ease::QuadOut,
        Ease::QuadInOut,
        Ease::CubicIn,
        Ease::CubicOut,
        Ease::CubicInOut,
        Ease::SineIn,
        Ease::SineOut,
        Ease::SineInOut,
        Ease::ExpoIn,
        Ease::ExpoOut,
        Ease::CircIn,
        Ease::CircOut,
        Ease::BackIn { s: DEFAULT_BACK_S },
        Ease::BackOut { s: DEFAULT_BACK_S },
        Ease::ElasticOut {
            period: DEFAULT_ELASTIC_PERIOD,
        },
        Ease::BounceOut,
    ]
}

#[test]
fn endpoints_exact_for_every_non_step_ease() {
    for ease in all_non_step_eases() {
        let v0 = ease.eval(0.0).expect("eval(0.0) should succeed");
        let v_neg0 = ease.eval(-0.0).expect("eval(-0.0) should succeed");
        let v1 = ease.eval(1.0).expect("eval(1.0) should succeed");
        assert_eq!(v0, 0.0, "{ease:?} eval(0.0) must be exactly 0.0");
        assert!(
            v0.is_sign_positive(),
            "{ease:?} eval(0.0) should not be -0.0"
        );
        assert_eq!(v_neg0, 0.0, "{ease:?} eval(-0.0) must be exactly 0.0");
        assert_eq!(v1, 1.0, "{ease:?} eval(1.0) must be exactly 1.0");
    }

    for bez in [
        CubicBezier::LINEAR,
        CubicBezier::EASE,
        CubicBezier::EASE_IN,
        CubicBezier::EASE_OUT,
        CubicBezier::EASE_IN_OUT,
        CubicBezier::new(0.0, 0.0, 0.0, 1.0).unwrap(),
        CubicBezier::new(0.68, -0.6, 0.32, 1.6).unwrap(),
    ] {
        assert_eq!(bez.eval(0.0), Ok(0.0), "{bez:?} eval(0.0) must be 0.0");
        assert_eq!(bez.eval(1.0), Ok(1.0), "{bez:?} eval(1.0) must be 1.0");
    }
}

#[test]
fn polynomial_in_out_variants_monotonic() {
    let variants = [
        Ease::Linear,
        Ease::QuadIn,
        Ease::QuadOut,
        Ease::QuadInOut,
        Ease::CubicIn,
        Ease::CubicOut,
        Ease::CubicInOut,
    ];
    let steps = 1000;
    for ease in variants {
        let mut prev = ease.eval(0.0).unwrap();
        for i in 1..=steps {
            let t = f64::from(i) / f64::from(steps);
            let cur = ease.eval(t).unwrap();
            assert!(
                cur > prev,
                "{ease:?} should be strictly increasing at t={t}: prev={prev}, cur={cur}"
            );
            prev = cur;
        }
    }
}

#[test]
fn transcendental_variants_monotonic() {
    let variants = [
        Ease::SineIn,
        Ease::SineOut,
        Ease::SineInOut,
        Ease::ExpoIn,
        Ease::ExpoOut,
        Ease::CircIn,
        Ease::CircOut,
    ];
    let steps = 500;
    for ease in variants {
        let mut prev = ease.eval(0.0).unwrap();
        for i in 1..=steps {
            let t = f64::from(i) / f64::from(steps);
            let cur = ease.eval(t).unwrap();
            assert!(
                cur > prev,
                "{ease:?} should be strictly increasing at t={t}: prev={prev}, cur={cur}"
            );
            prev = cur;
        }
    }
}

#[test]
fn in_out_variants_are_symmetric() {
    let variants = [Ease::QuadInOut, Ease::CubicInOut, Ease::SineInOut];
    for ease in variants {
        for i in 0..=200 {
            let t = f64::from(i) / 200.0;
            let lhs = ease.eval(1.0 - t).unwrap();
            let rhs = 1.0 - ease.eval(t).unwrap();
            assert!(
                (lhs - rhs).abs() < 1e-12,
                "{ease:?} symmetry violated at t={t}: f(1-t)={lhs}, 1-f(t)={rhs}"
            );
        }
    }

    for i in 0..=200 {
        let t = f64::from(i) / 200.0;
        let lhs = CubicBezier::EASE_IN_OUT.eval(1.0 - t).unwrap();
        let rhs = 1.0 - CubicBezier::EASE_IN_OUT.eval(t).unwrap();
        assert!(
            (lhs - rhs).abs() < 1e-12,
            "EASE_IN_OUT symmetry violated at t={t}: f(1-t)={lhs}, 1-f(t)={rhs}"
        );
    }
}

#[test]
fn in_out_duality_pairs_hold() {
    let pairs = [
        (Ease::QuadIn, Ease::QuadOut),
        (Ease::CubicIn, Ease::CubicOut),
        (Ease::SineIn, Ease::SineOut),
        (Ease::ExpoIn, Ease::ExpoOut),
        (Ease::CircIn, Ease::CircOut),
        (
            Ease::BackIn { s: DEFAULT_BACK_S },
            Ease::BackOut { s: DEFAULT_BACK_S },
        ),
    ];
    for (ease_in, ease_out) in pairs {
        for i in 0..=100 {
            let t = f64::from(i) / 100.0;
            let out_val = ease_out.eval(t).unwrap();
            let dual_val = 1.0 - ease_in.eval(1.0 - t).unwrap();
            assert!(
                (out_val - dual_val).abs() < 1e-12,
                "duality violated for ({ease_in:?}, {ease_out:?}) at t={t}: {out_val} vs {dual_val}"
            );
        }
    }
}

#[test]
fn known_midpoint_values() {
    let cases: &[(Ease, f64)] = &[
        (Ease::Linear, 0.5),
        (Ease::QuadIn, 0.25),
        (Ease::QuadOut, 0.75),
        (Ease::QuadInOut, 0.5),
        (Ease::CubicIn, 0.125),
        (Ease::CubicOut, 0.875),
        (Ease::CubicInOut, 0.5),
        (Ease::SineIn, 1.0 - std::f64::consts::FRAC_1_SQRT_2),
        (Ease::SineOut, std::f64::consts::FRAC_1_SQRT_2),
        (Ease::SineInOut, 0.5),
        (Ease::ExpoIn, 1.0 / 32.0),
        (Ease::ExpoOut, 31.0 / 32.0),
        (Ease::CircIn, 1.0 - 0.75_f64.sqrt()),
        (Ease::CircOut, 0.75_f64.sqrt()),
    ];

    for &(ease, expected) in cases {
        let actual = ease.eval(0.5).unwrap();
        assert!(
            (actual - expected).abs() < 1e-12,
            "{ease:?} at 0.5: expected {expected}, got {actual}"
        );
    }
}

#[test]
fn back_in_overshoots_below_zero() {
    let s = DEFAULT_BACK_S;
    let ease = Ease::BackIn { s };
    // Analytical minimum of (s+1)*t^3 - s*t^2 is at t* = 2s / (3(s+1)).
    let t_min = (2.0 * s) / (3.0 * (s + 1.0));
    let expected_min = -4.0 * s * s * s / (27.0 * (s + 1.0) * (s + 1.0));
    let actual_min = ease.eval(t_min).unwrap();
    assert!(
        actual_min < -0.09,
        "BackIn should overshoot noticeably below 0, got {actual_min}"
    );
    assert!(
        (actual_min - expected_min).abs() < 1e-12,
        "BackIn minimum mismatch: expected {expected_min}, got {actual_min}"
    );
}

#[test]
fn back_out_overshoots_above_one() {
    let s = DEFAULT_BACK_S;
    let ease = Ease::BackOut { s };
    let t_max = 1.0 - (2.0 * s) / (3.0 * (s + 1.0));
    let expected_max = 1.0 + 4.0 * s * s * s / (27.0 * (s + 1.0) * (s + 1.0));
    let actual_max = ease.eval(t_max).unwrap();
    assert!(
        actual_max > 1.09,
        "BackOut should overshoot noticeably above 1, got {actual_max}"
    );
    assert!(
        (actual_max - expected_max).abs() < 1e-12,
        "BackOut maximum mismatch: expected {expected_max}, got {actual_max}"
    );
}

#[test]
fn elastic_out_oscillates_around_one() {
    let period = DEFAULT_ELASTIC_PERIOD;
    let ease = Ease::ElasticOut { period };

    // First crossing of 1.0 at t = period / 4.
    let v_cross = ease.eval(period * 0.25).unwrap();
    assert!(
        (v_cross - 1.0).abs() < 1e-12,
        "expected first crossing at 1.0, got {v_cross}"
    );

    // First overshoot peak above 1.0 at t = period / 2.
    let v_peak = ease.eval(period * 0.5).unwrap();
    let expected_peak = 1.0 + 2.0_f64.powf(-5.0 * period);
    assert!(v_peak > 1.0, "expected elastic overshoot > 1.0");
    assert!((v_peak - expected_peak).abs() < 1e-12);

    // First undershoot below 1.0 at t = period.
    let v_trough = ease.eval(period).unwrap();
    let expected_trough = 1.0 - 2.0_f64.powf(-10.0 * period);
    assert!(v_trough < 1.0, "expected elastic undershoot < 1.0");
    assert!((v_trough - expected_trough).abs() < 1e-12);
}

#[test]
fn bounce_out_known_values() {
    let ease = Ease::BounceOut;
    let known = [
        (0.0, 0.0),
        (2.0 / 11.0, 0.25),      // half-way to first ground impact
        (4.0 / 11.0, 1.0),       // first impact
        (6.0 / 11.0, 0.75),      // first bounce apex
        (8.0 / 11.0, 1.0),       // second impact
        (9.0 / 11.0, 0.9375),    // second bounce apex
        (10.0 / 11.0, 1.0),      // third impact
        (21.0 / 22.0, 0.984375), // third bounce apex
        (1.0, 1.0),
    ];
    for (t, expected) in known {
        let actual = ease.eval(t).unwrap();
        assert!(
            (actual - expected).abs() < 1e-12,
            "BounceOut({t}): expected {expected}, got {actual}"
        );
    }

    // BounceOut never leaves [0, 1].
    for i in 0..=400 {
        let t = f64::from(i) / 400.0;
        let v = ease.eval(t).unwrap();
        assert!(
            (0.0..=1.0).contains(&v),
            "BounceOut({t}) = {v} out of [0,1]"
        );
    }
}

#[test]
fn steps_jump_start_matches_css_table() {
    let ease = Ease::Steps {
        n: 4,
        jump: StepPosition::Start,
    };
    let table = [
        (0.0, 0.25),
        (0.1, 0.25),
        (0.249, 0.25),
        (0.25, 0.50),
        (0.499, 0.50),
        (0.50, 0.75),
        (0.749, 0.75),
        (0.75, 1.00),
        (0.999, 1.00),
        (1.0, 1.00),
    ];
    for (t, expected) in table {
        let v = ease.eval(t).unwrap();
        assert_eq!(v, expected, "steps(4, jump-start) at t={t}");
        let scaled = v * 4.0;
        assert_eq!(scaled, scaled.round(), "output must be a multiple of 1/4");
    }

    // n = 1 (CSS step-start): 1.0 across [0, 1].
    let step_start = Ease::Steps {
        n: 1,
        jump: StepPosition::Start,
    };
    assert_eq!(step_start.eval(0.0), Ok(1.0));
    assert_eq!(step_start.eval(0.5), Ok(1.0));
    assert_eq!(step_start.eval(1.0), Ok(1.0));
}

#[test]
fn steps_jump_end_matches_css_table() {
    let ease = Ease::Steps {
        n: 4,
        jump: StepPosition::End,
    };
    let table = [
        (0.0, 0.00),
        (0.1, 0.00),
        (0.249, 0.00),
        (0.25, 0.25),
        (0.499, 0.25),
        (0.50, 0.50),
        (0.749, 0.50),
        (0.75, 0.75),
        (0.999, 0.75),
        (1.0, 1.00),
    ];
    for (t, expected) in table {
        let v = ease.eval(t).unwrap();
        assert_eq!(v, expected, "steps(4, jump-end) at t={t}");
        let scaled = v * 4.0;
        assert_eq!(scaled, scaled.round(), "output must be a multiple of 1/4");
    }

    // n = 1 (CSS step-end): 0.0 on [0, 1) and 1.0 at 1.0.
    let step_end = Ease::Steps {
        n: 1,
        jump: StepPosition::End,
    };
    assert_eq!(step_end.eval(0.0), Ok(0.0));
    assert_eq!(step_end.eval(0.999), Ok(0.0));
    assert_eq!(step_end.eval(1.0), Ok(1.0));
}

#[test]
fn steps_jump_none_matches_css_table() {
    let ease = Ease::Steps {
        n: 4,
        jump: StepPosition::None,
    };
    let table = [
        (0.0, 0.0),
        (0.249, 0.0),
        (0.25, 1.0 / 3.0),
        (0.499, 1.0 / 3.0),
        (0.50, 2.0 / 3.0),
        (0.749, 2.0 / 3.0),
        (0.75, 1.0),
        (0.999, 1.0),
        (1.0, 1.0),
    ];
    for (t, expected) in table {
        let v = ease.eval(t).unwrap();
        assert!(
            (v - expected).abs() < 1e-15,
            "steps(4, jump-none) at t={t}: expected {expected}, got {v}"
        );
        let scaled = v * 3.0;
        assert!(
            (scaled - scaled.round()).abs() < 1e-12,
            "output must be a multiple of 1/(n-1)"
        );
    }

    // Minimum valid n = 2 for jump-none: 0 on [0, 0.5), 1 on [0.5, 1].
    let ease2 = Ease::Steps {
        n: 2,
        jump: StepPosition::None,
    };
    assert_eq!(ease2.eval(0.0), Ok(0.0));
    assert_eq!(ease2.eval(0.49), Ok(0.0));
    assert_eq!(ease2.eval(0.5), Ok(1.0));
    assert_eq!(ease2.eval(1.0), Ok(1.0));
}

#[test]
fn steps_jump_both_matches_css_table() {
    let ease = Ease::Steps {
        n: 4,
        jump: StepPosition::Both,
    };
    let table = [
        (0.0, 0.2),
        (0.249, 0.2),
        (0.25, 0.4),
        (0.499, 0.4),
        (0.50, 0.6),
        (0.749, 0.6),
        (0.75, 0.8),
        (0.999, 0.8),
        (1.0, 1.0),
    ];
    for (t, expected) in table {
        let v = ease.eval(t).unwrap();
        assert!(
            (v - expected).abs() < 1e-15,
            "steps(4, jump-both) at t={t}: expected {expected}, got {v}"
        );
        let scaled = v * 5.0;
        assert!(
            (scaled - scaled.round()).abs() < 1e-12,
            "output must be a multiple of 1/(n+1)"
        );
    }

    // n = 1 for jump-both: 0.5 on [0, 1), 1.0 at 1.0.
    let ease1 = Ease::Steps {
        n: 1,
        jump: StepPosition::Both,
    };
    assert_eq!(ease1.eval(0.0), Ok(0.5));
    assert_eq!(ease1.eval(0.99), Ok(0.5));
    assert_eq!(ease1.eval(1.0), Ok(1.0));
}

#[test]
fn steps_invalid_parameters_error() {
    for jump in [
        StepPosition::Start,
        StepPosition::End,
        StepPosition::None,
        StepPosition::Both,
    ] {
        let zero = Ease::Steps { n: 0, jump };
        assert_eq!(zero.eval(0.5), Err(EaseError::ZeroSteps));
    }

    let bad_none = Ease::Steps {
        n: 1,
        jump: StepPosition::None,
    };
    assert_eq!(bad_none.eval(0.5), Err(EaseError::BadParameter));
}

#[test]
fn back_and_elastic_invalid_parameters_error() {
    for bad in [0.0, -0.0, -1.0, -1e-9] {
        assert_eq!(
            Ease::BackIn { s: bad }.eval(0.5),
            Err(EaseError::BadParameter)
        );
        assert_eq!(
            Ease::BackOut { s: bad }.eval(0.5),
            Err(EaseError::BadParameter)
        );
        assert_eq!(
            Ease::ElasticOut { period: bad }.eval(0.5),
            Err(EaseError::BadParameter)
        );
    }

    for non_finite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            Ease::BackIn { s: non_finite }.eval(0.5),
            Err(EaseError::NonFinite)
        );
        assert_eq!(
            Ease::BackOut { s: non_finite }.eval(0.5),
            Err(EaseError::NonFinite)
        );
        assert_eq!(
            Ease::ElasticOut { period: non_finite }.eval(0.5),
            Err(EaseError::NonFinite)
        );
    }

    // Subnormal period that would overflow 2*pi/period to infinity fails closed.
    assert_eq!(
        Ease::ElasticOut {
            period: f64::MIN_POSITIVE * 1e-10
        }
        .eval(0.5),
        Err(EaseError::BadParameter)
    );
}

#[test]
fn nan_and_infinite_t_return_non_finite_error() {
    let mut all = all_non_step_eases();
    all.push(Ease::Steps {
        n: 4,
        jump: StepPosition::End,
    });

    for ease in all {
        assert_eq!(ease.eval(f64::NAN), Err(EaseError::NonFinite));
        assert_eq!(ease.eval(f64::INFINITY), Err(EaseError::NonFinite));
        assert_eq!(ease.eval(f64::NEG_INFINITY), Err(EaseError::NonFinite));
    }

    assert_eq!(CubicBezier::EASE.eval(f64::NAN), Err(EaseError::NonFinite));
    assert_eq!(
        CubicBezier::EASE.eval(f64::INFINITY),
        Err(EaseError::NonFinite)
    );
    assert_eq!(
        CubicBezier::EASE.eval(f64::NEG_INFINITY),
        Err(EaseError::NonFinite)
    );
    assert_eq!(
        CubicBezier::EASE.solve_u(f64::NAN),
        Err(EaseError::NonFinite)
    );
}

#[test]
fn t_clamped_below_zero_and_beyond_one() {
    for ease in all_non_step_eases() {
        assert_eq!(ease.eval(-0.001), Ok(0.0), "{ease:?} clamp < 0");
        assert_eq!(ease.eval(-100.0), Ok(0.0), "{ease:?} clamp << 0");
        assert_eq!(ease.eval(1.001), Ok(1.0), "{ease:?} clamp > 1");
        assert_eq!(ease.eval(100.0), Ok(1.0), "{ease:?} clamp >> 1");
    }

    let step_start = Ease::Steps {
        n: 4,
        jump: StepPosition::Start,
    };
    assert_eq!(step_start.eval(-5.0), step_start.eval(0.0));
    assert_eq!(step_start.eval(5.0), step_start.eval(1.0));

    let step_end = Ease::Steps {
        n: 4,
        jump: StepPosition::End,
    };
    assert_eq!(step_end.eval(-5.0), Ok(0.0));
    assert_eq!(step_end.eval(5.0), Ok(1.0));

    assert_eq!(CubicBezier::EASE.eval(-2.0), Ok(0.0));
    assert_eq!(CubicBezier::EASE.eval(2.5), Ok(1.0));
}

#[test]
fn cubic_bezier_linear_matches_identity_within_1e12() {
    let linear = CubicBezier::new(0.0, 0.0, 1.0, 1.0).unwrap();
    let diag = CubicBezier::new(0.25, 0.25, 0.75, 0.75).unwrap();

    for bez in [linear, diag] {
        for i in 0..=1000 {
            let t = f64::from(i) / 1000.0;
            let y = bez.eval(t).unwrap();
            assert!(
                (y - t).abs() < SOLVER_TOLERANCE,
                "{bez:?} at t={t}: expected {t}, got {y} (err={})",
                (y - t).abs()
            );
        }
    }
}

#[test]
fn cubic_bezier_css_ease_preset_reference() {
    let bez = CubicBezier::new(0.25, 0.1, 0.25, 1.0).unwrap();
    assert_eq!(bez, CubicBezier::EASE);
    // High-precision reference values for CSS `ease` = cubic-bezier(0.25, 0.1, 0.25, 1.0).
    let refs = [
        (0.10, 0.094_796_305_716),
        (0.25, 0.408_510_591_355),
        (0.50, 0.802_403_387_585),
        (0.75, 0.960_458_978_349),
        (0.90, 0.994_316_477_485),
    ];
    for (t, expected) in refs {
        let actual = bez.eval(t).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "CSS ease({t}): expected {expected}, got {actual}"
        );
    }
}

#[test]
fn cubic_bezier_css_ease_in_preset_reference() {
    let bez = CubicBezier::new(0.42, 0.0, 1.0, 1.0).unwrap();
    assert_eq!(bez, CubicBezier::EASE_IN);
    let refs = [
        (0.10, 0.017_026_609_652),
        (0.25, 0.093_464_650_719),
        (0.50, 0.315_356_812_573),
        (0.75, 0.621_861_869_175),
        (0.90, 0.839_427_845_762),
    ];
    for (t, expected) in refs {
        let actual = bez.eval(t).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "CSS ease-in({t}): expected {expected}, got {actual}"
        );
    }
}

#[test]
fn cubic_bezier_css_ease_out_preset_reference() {
    let bez = CubicBezier::new(0.0, 0.0, 0.58, 1.0).unwrap();
    assert_eq!(bez, CubicBezier::EASE_OUT);
    let refs = [
        (0.10, 0.160_572_154_238),
        (0.25, 0.378_138_130_825),
        (0.50, 0.684_643_187_427),
        (0.75, 0.906_535_349_281),
        (0.90, 0.982_973_390_348),
    ];
    for (t, expected) in refs {
        let actual = bez.eval(t).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "CSS ease-out({t}): expected {expected}, got {actual}"
        );
        // Duality with ease-in: ease_out(t) == 1 - ease_in(1 - t).
        let dual = 1.0 - CubicBezier::EASE_IN.eval(1.0 - t).unwrap();
        assert!((actual - dual).abs() < 1e-12);
    }
}

#[test]
fn cubic_bezier_css_ease_in_out_preset_reference() {
    let bez = CubicBezier::new(0.42, 0.0, 0.58, 1.0).unwrap();
    assert_eq!(bez, CubicBezier::EASE_IN_OUT);
    let refs = [
        (0.10, 0.019_722_453_548),
        (0.25, 0.129_161_931_047),
        (0.50, 0.500_000_000_000),
        (0.75, 0.870_838_068_953),
        (0.90, 0.980_277_546_452),
    ];
    for (t, expected) in refs {
        let actual = bez.eval(t).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "CSS ease-in-out({t}): expected {expected}, got {actual}"
        );
    }
}

#[test]
fn cubic_bezier_near_vertical_and_inflection_converge() {
    // x1 = x2 = 0 => x(u) = u^3 (zero derivative at u = 0, near-vertical y(x) when y1 > 0).
    let nv1 = CubicBezier::new(0.0, 1.0, 0.0, 1.0).unwrap();
    // x1 = x2 = 1 => x(u) = 1 - (1-u)^3 (zero derivative at u = 1).
    let nv2 = CubicBezier::new(1.0, 0.0, 1.0, 0.0).unwrap();
    // x1 = 1, x2 = 0 => x(u) = 0.5 + 4(u - 0.5)^3 (triple root at u = 0.5).
    let triple = CubicBezier::new(1.0, 0.0, 0.0, 1.0).unwrap();

    let probe_ts = [
        1e-9,
        1e-6,
        1e-3,
        0.05,
        0.25,
        0.5 - 1e-6,
        0.5,
        0.5 + 1e-6,
        0.75,
        0.95,
        1.0 - 1e-3,
        1.0 - 1e-6,
        1.0 - 1e-9,
    ];

    for bez in [nv1, nv2, triple] {
        for &t in &probe_ts {
            let u = bez.solve_u(t).unwrap();
            let residual = (bez.sample_x(u) - t).abs();
            assert!(
                residual < SOLVER_TOLERANCE,
                "{bez:?} failed to converge at t={t}: u={u}, residual={residual}"
            );
            let y = bez.eval(t).unwrap();
            assert!(y.is_finite());
        }
    }

    // Closed-form check for x1 = x2 = 0: u = cbrt(t), y(u) = 1 - (1 - u)^3 when y1 = y2 = 1.
    for t in [1e-6_f64, 0.001, 0.125, 0.5, 0.8] {
        let u_exact = t.cbrt();
        let y_exact = 1.0 - (1.0 - u_exact).powi(3);
        let y_actual = nv1.eval(t).unwrap();
        assert!(
            (y_actual - y_exact).abs() < 1e-9,
            "near-vertical closed-form check at t={t}: expected {y_exact}, got {y_actual}"
        );
    }
}

#[test]
fn cubic_bezier_x_out_of_range_and_non_finite_errors() {
    assert_eq!(
        CubicBezier::new(-0.01, 0.0, 0.5, 1.0),
        Err(EaseError::XOutOfRange)
    );
    assert_eq!(
        CubicBezier::new(1.01, 0.0, 0.5, 1.0),
        Err(EaseError::XOutOfRange)
    );
    assert_eq!(
        CubicBezier::new(0.5, 0.0, -0.01, 1.0),
        Err(EaseError::XOutOfRange)
    );
    assert_eq!(
        CubicBezier::new(0.5, 0.0, 1.01, 1.0),
        Err(EaseError::XOutOfRange)
    );

    assert_eq!(
        CubicBezier::new(f64::NAN, 0.0, 0.5, 1.0),
        Err(EaseError::NonFinite)
    );
    assert_eq!(
        CubicBezier::new(0.5, f64::INFINITY, 0.5, 1.0),
        Err(EaseError::NonFinite)
    );
    assert_eq!(
        CubicBezier::new(0.5, 0.0, f64::NEG_INFINITY, 1.0),
        Err(EaseError::NonFinite)
    );
    assert_eq!(
        CubicBezier::new(0.5, 0.0, 0.5, f64::NAN),
        Err(EaseError::NonFinite)
    );

    // Direct struct literal with invalid fields still fails closed on eval.
    let bad_x = CubicBezier {
        x1: 1.5,
        y1: 0.0,
        x2: 0.5,
        y2: 1.0,
    };
    assert_eq!(bad_x.eval(0.5), Err(EaseError::XOutOfRange));
    let bad_y = CubicBezier {
        x1: 0.5,
        y1: f64::NAN,
        x2: 0.5,
        y2: 1.0,
    };
    assert_eq!(bad_y.eval(0.5), Err(EaseError::NonFinite));
}

#[test]
fn cubic_bezier_allows_y_overshoot_and_undershoot() {
    let springy = CubicBezier::new(0.68, -0.6, 0.32, 1.6).unwrap();
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for i in 0..=200 {
        let t = f64::from(i) / 200.0;
        let y = springy.eval(t).unwrap();
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    assert!(min_y < -0.05, "expected undershoot < 0, got min_y={min_y}");
    assert!(max_y > 1.05, "expected overshoot > 1, got max_y={max_y}");
}

#[test]
fn cubic_bezier_inverse_residual_sweep_below_1e12() {
    let curves = [
        CubicBezier::LINEAR,
        CubicBezier::EASE,
        CubicBezier::EASE_IN,
        CubicBezier::EASE_OUT,
        CubicBezier::EASE_IN_OUT,
        CubicBezier::new(0.0, 0.0, 0.0, 1.0).unwrap(),
        CubicBezier::new(0.0, 1.0, 0.0, 1.0).unwrap(),
        CubicBezier::new(1.0, 0.0, 1.0, 1.0).unwrap(),
        CubicBezier::new(1.0, 0.0, 0.0, 1.0).unwrap(),
        CubicBezier::new(0.0, 1.0, 1.0, 0.0).unwrap(),
        CubicBezier::new(0.1, 0.9, 0.9, 0.1).unwrap(),
        CubicBezier::new(0.95, 0.05, 0.05, 0.95).unwrap(),
        CubicBezier::new(0.68, -0.6, 0.32, 1.6).unwrap(),
        CubicBezier::new(0.001, 0.5, 0.001, 0.5).unwrap(),
        CubicBezier::new(0.999, 0.5, 0.999, 0.5).unwrap(),
    ];

    for bez in curves {
        for i in 0..=500 {
            let t = f64::from(i) / 500.0;
            let u = bez.solve_u(t).unwrap();
            assert!((0.0..=1.0).contains(&u), "u={u} out of [0, 1]");
            let residual = (bez.sample_x(u) - t).abs();
            assert!(
                residual < SOLVER_TOLERANCE,
                "{bez:?} residual at t={t} was {residual} (>= {SOLVER_TOLERANCE})"
            );
        }
    }
}

#[test]
fn ease_error_implements_display_and_std_error() {
    let errors = [
        EaseError::NonFinite,
        EaseError::XOutOfRange,
        EaseError::ZeroSteps,
        EaseError::BadParameter,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let std_err: &dyn std::error::Error = &err;
        assert!(std_err.source().is_none());
    }
}
