//! Integration tests for `sculpt::falloff_curve`.

use sculpt::falloff_curve::{Falloff, FalloffError, SIGMA_MAX, SIGMA_MIN};

fn custom_sample() -> Falloff {
    Falloff::Custom(vec![
        (0.0, 1.0),
        (0.25, 0.9),
        (0.5, 0.4),
        (0.8, 0.1),
        (1.0, 0.0),
    ])
}

/// Every variant, including several Gaussian widths and custom curves.
fn all_variants() -> Vec<Falloff> {
    vec![
        Falloff::Constant,
        Falloff::Linear,
        Falloff::Smooth,
        Falloff::Smoother,
        Falloff::Sphere,
        Falloff::Root,
        Falloff::Sharp,
        Falloff::InverseSquare,
        Falloff::Gaussian { sigma: SIGMA_MIN },
        Falloff::Gaussian { sigma: 0.3 },
        Falloff::Gaussian { sigma: 1.0 },
        Falloff::Gaussian { sigma: SIGMA_MAX },
        Falloff::Custom(vec![(0.0, 1.0), (1.0, 0.0)]),
        custom_sample(),
    ]
}

fn builtins() -> Vec<Falloff> {
    all_variants()
        .into_iter()
        .filter(|f| !matches!(f, Falloff::Custom(_)))
        .collect()
}

fn w(f: &Falloff, t: f64) -> f64 {
    f.weight(t).expect("valid falloff and finite t")
}

/// Composite Simpson of `f` on `[a, b]` with `n` (even) intervals.
fn simpson(f: impl Fn(f64) -> f64, a: f64, b: f64, n: usize) -> f64 {
    assert!(n.is_multiple_of(2));
    let h = (b - a) / n as f64;
    let mut sum = f(a) + f(b);
    for i in 1..n {
        let x = a + h * i as f64;
        sum += if i % 2 == 1 { 4.0 } else { 2.0 } * f(x);
    }
    sum * h / 3.0
}

/// Simpson reference for `∫₀¹ w(t)·2t dt`.
///
/// Built-ins are integrated after the substitution `t = v²(3 - 2v)`, whose vanishing
/// derivative at both ends removes the `sqrt` endpoint singularities of `Sphere` and `Root`.
/// Custom curves are integrated segment by segment so their kinks never fall inside a panel.
fn simpson_radial(f: &Falloff) -> f64 {
    match f {
        Falloff::Custom(knots) => knots
            .windows(2)
            .map(|s| simpson(|t| w(f, t) * 2.0 * t, s[0].0, s[1].0, 200))
            .sum(),
        _ => simpson(
            |v| {
                let t = v * v * (3.0 - 2.0 * v);
                let dt = 6.0 * v * (1.0 - v);
                let wt = if t >= 1.0 { 0.0 } else { w(f, t) };
                wt * 2.0 * t * dt
            },
            0.0,
            1.0,
            20_000,
        ),
    }
}

#[test]
fn endpoints_are_exact_for_every_variant() {
    for f in all_variants() {
        assert_eq!(w(&f, 0.0), 1.0, "{f:?} at 0");
        assert_eq!(w(&f, 1.0), 0.0, "{f:?} at 1");
    }
}

#[test]
fn constant_is_one_below_one_and_zero_at_one() {
    let f = Falloff::Constant;
    for t in [0.0, 1e-12, 0.5, 0.999_999, 1.0 - f64::EPSILON] {
        assert_eq!(w(&f, t), 1.0, "t={t}");
    }
    assert_eq!(w(&f, 1.0), 0.0);
}

#[test]
fn monotone_non_increasing_over_1001_samples() {
    for f in builtins().into_iter().chain([custom_sample()]) {
        let mut prev = w(&f, 0.0);
        for i in 1..=1000 {
            let t = i as f64 / 1000.0;
            let cur = w(&f, t);
            assert!(cur <= prev, "{f:?} increases at t={t}: {prev} -> {cur}");
            prev = cur;
        }
    }
}

#[test]
fn outputs_stay_in_unit_interval() {
    for f in all_variants() {
        for i in -100..=1100 {
            let t = i as f64 / 1000.0;
            let v = w(&f, t);
            assert!((0.0..=1.0).contains(&v), "{f:?} at t={t} gave {v}");
        }
    }
}

#[test]
fn closed_form_matches_known_values() {
    let cases = [
        (Falloff::Linear, 0.3, 0.7),
        (Falloff::Smooth, 0.5, 0.5),
        (Falloff::Smoother, 0.5, 0.5),
        (Falloff::Sphere, 0.6, 0.8),
        (Falloff::Root, 0.25, 0.5),
        (Falloff::Sharp, 0.25, 0.5625),
        (Falloff::InverseSquare, 0.5, 0.5625),
    ];
    for (f, t, expected) in cases {
        assert!((w(&f, t) - expected).abs() < 1e-15, "{f:?} at {t}");
    }
    let g = Falloff::Gaussian { sigma: 0.5 };
    let e1 = (-2.0f64).exp();
    let expected = ((-0.5f64).exp() - e1) / (1.0 - e1);
    assert!((w(&g, 0.5) - expected).abs() < 1e-15);
}

#[test]
fn radial_integrals_match_simpson_reference() {
    for f in all_variants() {
        let closed = f.radial_integral().unwrap();
        let reference = simpson_radial(&f);
        assert!(
            (closed - reference).abs() < 1e-9,
            "{f:?}: closed {closed} vs simpson {reference}"
        );
    }
}

#[test]
fn radial_integrals_exact_rationals() {
    let cases = [
        (Falloff::Constant, 1.0),
        (Falloff::Linear, 1.0 / 3.0),
        (Falloff::Smooth, 0.3),
        (Falloff::Smoother, 2.0 / 7.0),
        (Falloff::Sphere, 2.0 / 3.0),
        (Falloff::Root, 0.2),
        (Falloff::Sharp, 1.0 / 6.0),
        (Falloff::InverseSquare, 1.0 / 3.0),
        (Falloff::Custom(vec![(0.0, 1.0), (1.0, 0.0)]), 1.0 / 3.0),
    ];
    for (f, expected) in cases {
        assert!(
            (f.radial_integral().unwrap() - expected).abs() < 1e-15,
            "{f:?}"
        );
    }
}

#[test]
fn gaussian_integral_tends_to_inverse_square_limit_for_wide_sigma() {
    // As sigma grows the normalized Gaussian approaches 1 - t², whose integral is 1/2.
    let wide = Falloff::Gaussian { sigma: SIGMA_MAX }
        .radial_integral()
        .unwrap();
    assert!((wide - 0.5).abs() < 1e-3, "{wide}");
    // A narrow Gaussian concentrates near the center: integral ≈ 2σ².
    let narrow = Falloff::Gaussian { sigma: SIGMA_MIN }
        .radial_integral()
        .unwrap();
    assert!(
        (narrow - 2.0 * SIGMA_MIN * SIGMA_MIN).abs() < 1e-15,
        "{narrow}"
    );
}

#[test]
fn derivative_matches_central_difference() {
    let h = 1e-6;
    for f in all_variants() {
        for i in 1..20 {
            let t = i as f64 / 20.0 + 0.013; // avoid custom knots
            if t >= 1.0 - 2.0 * h {
                continue;
            }
            let fd = (w(&f, t + h) - w(&f, t - h)) / (2.0 * h);
            let d = f.derivative(t).unwrap();
            let tol = 1e-6 * (1.0 + d.abs());
            assert!((d - fd).abs() < tol, "{f:?} at t={t}: {d} vs fd {fd}");
        }
    }
}

#[test]
fn derivative_is_non_positive_for_builtins() {
    for f in builtins() {
        for i in 0..=1000 {
            let t = i as f64 / 1000.0;
            let d = f.derivative(t).unwrap();
            assert!(d <= 0.0, "{f:?} at t={t}: {d}");
        }
    }
}

#[test]
fn derivative_is_zero_outside_unit_interval_and_singular_ends_are_infinite() {
    for f in all_variants() {
        assert_eq!(f.derivative(-0.5).unwrap(), 0.0, "{f:?}");
        assert_eq!(f.derivative(1.5).unwrap(), 0.0, "{f:?}");
    }
    assert_eq!(Falloff::Sphere.derivative(1.0).unwrap(), f64::NEG_INFINITY);
    assert_eq!(Falloff::Root.derivative(0.0).unwrap(), f64::NEG_INFINITY);
    assert_eq!(Falloff::Linear.derivative(0.0).unwrap(), -1.0);
    assert_eq!(Falloff::Constant.derivative(0.5).unwrap(), 0.0);
}

#[test]
fn smooth_and_smoother_are_c1_at_boundaries() {
    for f in [Falloff::Smooth, Falloff::Smoother] {
        // The clamped regions have zero slope, so C1 continuity requires w'(0) = w'(1) = 0.
        assert_eq!(f.derivative(0.0).unwrap(), 0.0, "{f:?}");
        assert_eq!(f.derivative(1.0).unwrap(), 0.0, "{f:?}");
        // Values approach the clamped constants continuously from inside.
        let eps = 1e-6;
        assert!((w(&f, eps) - 1.0).abs() < 1e-10, "{f:?}");
        assert!(w(&f, 1.0 - eps).abs() < 1e-10, "{f:?}");
        // One-sided difference quotients vanish at both boundaries.
        assert!(((w(&f, eps) - w(&f, 0.0)) / eps).abs() < 1e-5, "{f:?}");
        assert!(
            ((w(&f, 1.0) - w(&f, 1.0 - eps)) / eps).abs() < 1e-5,
            "{f:?}"
        );
        assert!(f.derivative(eps).unwrap().abs() < 1e-5, "{f:?}");
        assert!(f.derivative(1.0 - eps).unwrap().abs() < 1e-5, "{f:?}");
    }
}

#[test]
fn smoother_has_zero_second_derivative_at_boundaries() {
    let f = Falloff::Smoother;
    let h = 1e-4;
    let d2_0 = (f.derivative(h).unwrap() - f.derivative(0.0).unwrap()) / h;
    let d2_1 = (f.derivative(1.0).unwrap() - f.derivative(1.0 - h).unwrap()) / h;
    assert!(d2_0.abs() < 1e-2 && d2_1.abs() < 1e-2, "{d2_0} {d2_1}");
}

#[test]
fn clamps_below_zero_and_above_one() {
    for f in all_variants() {
        for t in [-1e300, -5.0, -1e-12] {
            assert_eq!(w(&f, t), 1.0, "{f:?} at {t}");
        }
        for t in [1.0 + 1e-12, 2.0, 1e300] {
            assert_eq!(w(&f, t), 0.0, "{f:?} at {t}");
        }
    }
}

#[test]
fn nan_and_infinite_t_are_errors() {
    for f in all_variants() {
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(f.weight(t), Err(FalloffError::NonFinite), "{f:?}");
            assert_eq!(f.derivative(t), Err(FalloffError::NonFinite), "{f:?}");
        }
    }
}

#[test]
fn weight_at_scales_by_radius() {
    let f = Falloff::Smooth;
    assert_eq!(f.weight_at(1.0, 4.0).unwrap(), w(&f, 0.25));
    assert_eq!(f.weight_at(0.0, 2.0).unwrap(), 1.0);
    assert_eq!(f.weight_at(2.0, 2.0).unwrap(), 0.0);
    assert_eq!(f.weight_at(5.0, 2.0).unwrap(), 0.0);
    assert_eq!(f.weight_at(-3.0, 2.0).unwrap(), 1.0);
    // Quotient overflow with finite inputs still clamps instead of erroring.
    assert_eq!(f.weight_at(1e300, 1e-300).unwrap(), 0.0);
    assert_eq!(f.weight_at(-1e300, 1e-300).unwrap(), 1.0);
}

#[test]
fn weight_at_rejects_zero_negative_and_non_finite_radius() {
    let f = Falloff::Linear;
    assert_eq!(f.weight_at(0.5, 0.0), Err(FalloffError::ValueOutOfRange));
    assert_eq!(f.weight_at(0.5, -0.0), Err(FalloffError::ValueOutOfRange));
    assert_eq!(f.weight_at(0.5, -1.0), Err(FalloffError::ValueOutOfRange));
    assert_eq!(f.weight_at(0.5, f64::NAN), Err(FalloffError::NonFinite));
    assert_eq!(
        f.weight_at(0.5, f64::INFINITY),
        Err(FalloffError::NonFinite)
    );
    assert_eq!(f.weight_at(f64::NAN, 1.0), Err(FalloffError::NonFinite));
    assert_eq!(
        f.weight_at(f64::INFINITY, 1.0),
        Err(FalloffError::NonFinite)
    );
}

#[test]
fn gaussian_sigma_out_of_range_is_rejected() {
    for sigma in [0.0, -1.0, SIGMA_MIN * 0.5, SIGMA_MAX * 1.01, 1e9] {
        let f = Falloff::Gaussian { sigma };
        assert_eq!(f.validate(), Err(FalloffError::SigmaOutOfRange), "{sigma}");
        assert_eq!(f.weight(0.5), Err(FalloffError::SigmaOutOfRange));
        assert_eq!(f.weight_at(0.5, 1.0), Err(FalloffError::SigmaOutOfRange));
        assert_eq!(f.derivative(0.5), Err(FalloffError::SigmaOutOfRange));
        assert_eq!(f.radial_integral(), Err(FalloffError::SigmaOutOfRange));
    }
    for sigma in [f64::NAN, f64::INFINITY] {
        let f = Falloff::Gaussian { sigma };
        assert_eq!(f.validate(), Err(FalloffError::NonFinite));
    }
    assert_eq!(Falloff::Gaussian { sigma: SIGMA_MIN }.validate(), Ok(()));
    assert_eq!(Falloff::Gaussian { sigma: SIGMA_MAX }.validate(), Ok(()));
}

#[test]
fn custom_too_few_points() {
    for knots in [vec![], vec![(0.0, 1.0)]] {
        let f = Falloff::Custom(knots);
        assert_eq!(f.validate(), Err(FalloffError::TooFewPoints));
        assert_eq!(f.weight(0.5), Err(FalloffError::TooFewPoints));
        assert_eq!(f.radial_integral(), Err(FalloffError::TooFewPoints));
    }
}

#[test]
fn custom_non_finite_knots() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let f = Falloff::Custom(vec![(0.0, 1.0), (bad, 0.5), (1.0, 0.0)]);
        assert_eq!(f.validate(), Err(FalloffError::NonFinite));
        let f = Falloff::Custom(vec![(0.0, 1.0), (0.5, bad), (1.0, 0.0)]);
        assert_eq!(f.validate(), Err(FalloffError::NonFinite));
    }
}

#[test]
fn custom_endpoint_mismatch() {
    let cases = [
        vec![(0.1, 1.0), (1.0, 0.0)],
        vec![(0.0, 0.9), (1.0, 0.0)],
        vec![(0.0, 1.0), (0.9, 0.0)],
        vec![(0.0, 1.0), (1.0, 0.1)],
    ];
    for knots in cases {
        let f = Falloff::Custom(knots);
        assert_eq!(f.validate(), Err(FalloffError::EndpointMismatch), "{f:?}");
    }
}

#[test]
fn custom_unsorted_knots() {
    let cases = [
        vec![(0.0, 1.0), (0.6, 0.5), (0.4, 0.3), (1.0, 0.0)],
        vec![(0.0, 1.0), (0.5, 0.5), (0.5, 0.4), (1.0, 0.0)],
        vec![(0.0, 1.0), (1.5, 0.5), (1.0, 0.0)],
    ];
    for knots in cases {
        let f = Falloff::Custom(knots);
        assert_eq!(f.validate(), Err(FalloffError::UnsortedKnots), "{f:?}");
    }
}

#[test]
fn custom_value_out_of_range() {
    for y in [-0.1, 1.1] {
        let f = Falloff::Custom(vec![(0.0, 1.0), (0.5, y), (1.0, 0.0)]);
        assert_eq!(f.validate(), Err(FalloffError::ValueOutOfRange), "{y}");
        assert_eq!(f.weight(0.5), Err(FalloffError::ValueOutOfRange));
    }
}

#[test]
fn custom_linear_interpolation() {
    let f = custom_sample();
    // Exact at knots.
    for (x, y) in [(0.25, 0.9), (0.5, 0.4), (0.8, 0.1)] {
        assert!((w(&f, x) - y).abs() < 1e-15, "knot {x}");
    }
    // Midpoints of each segment.
    let mids = [(0.125, 0.95), (0.375, 0.65), (0.65, 0.25), (0.9, 0.05)];
    for (x, y) in mids {
        assert!((w(&f, x) - y).abs() < 1e-15, "mid {x}: {}", w(&f, x));
    }
    // Segment slopes.
    assert!((f.derivative(0.1).unwrap() - (-0.4)).abs() < 1e-12);
    assert!((f.derivative(0.3).unwrap() - (-2.0)).abs() < 1e-12);
    assert!((f.derivative(0.6).unwrap() - (-1.0)).abs() < 1e-12);
    assert!((f.derivative(0.9).unwrap() - (-0.5)).abs() < 1e-12);
    assert!((f.derivative(1.0).unwrap() - (-0.5)).abs() < 1e-12);
    // Two-knot custom is identical to Linear.
    let lin = Falloff::Custom(vec![(0.0, 1.0), (1.0, 0.0)]);
    for i in 0..=100 {
        let t = i as f64 / 100.0;
        assert!((w(&lin, t) - w(&Falloff::Linear, t)).abs() < 1e-15);
    }
}

#[test]
fn custom_non_monotone_curve_is_allowed_and_integrated_exactly() {
    // A bump: valid knots, not monotone; integral by hand.
    let f = Falloff::Custom(vec![(0.0, 1.0), (0.5, 0.0), (0.75, 1.0), (1.0, 0.0)]);
    assert_eq!(f.validate(), Ok(()));
    assert!((w(&f, 0.625) - 0.5).abs() < 1e-15);
    // Segments: ∫(b-a)/3·(ya(2a+b) + yb(a+2b)).
    let expected = 0.5 / 3.0 * 0.5 + 0.25 / 3.0 * (0.5 + 1.5) + 0.25 / 3.0 * (1.0 * 2.5);
    assert!((f.radial_integral().unwrap() - expected).abs() < 1e-15);
    assert!((f.radial_integral().unwrap() - simpson_radial(&f)).abs() < 1e-12);
}

#[test]
fn errors_display_and_builtins_validate() {
    for f in builtins() {
        assert_eq!(f.validate(), Ok(()), "{f:?}");
    }
    let errs = [
        FalloffError::NonFinite,
        FalloffError::SigmaOutOfRange,
        FalloffError::TooFewPoints,
        FalloffError::UnsortedKnots,
        FalloffError::ValueOutOfRange,
        FalloffError::EndpointMismatch,
    ];
    let mut msgs: Vec<String> = errs.iter().map(ToString::to_string).collect();
    assert!(msgs.iter().all(|m| !m.is_empty()));
    msgs.sort();
    msgs.dedup();
    assert_eq!(msgs.len(), errs.len());
}

#[test]
fn evaluation_is_deterministic() {
    for f in all_variants() {
        let a: Vec<u64> = (0..=256)
            .map(|i| w(&f, i as f64 / 256.0).to_bits())
            .collect();
        let b: Vec<u64> = (0..=256)
            .map(|i| f.clone().weight(i as f64 / 256.0).unwrap().to_bits())
            .collect();
        assert_eq!(a, b, "{f:?}");
    }
}
