use assemblies_drawings::tolerance_stack::{
    Contributor, Direction, Distribution, StackResult, StackSpec, ToleranceStackError, check,
    contributions, modified_rss, rss, worst_case,
};

const TOL: f64 = 1e-9;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= TOL * (1.0 + a.abs().max(b.abs()))
}

fn assert_close(a: f64, b: f64) {
    assert!(close(a, b), "expected {b}, got {a}");
}

fn sym(name: &str, nominal: f64, tol: f64, dir: Direction) -> Contributor {
    Contributor::symmetric(name, nominal, tol, dir)
}

fn housing_stack() -> Vec<Contributor> {
    vec![
        sym("housing", 50.0, 0.2, Direction::Positive),
        sym("shaft", 30.0, 0.1, Direction::Negative),
        Contributor::new("spacer", 10.0, 0.05, 0.15, Direction::Negative),
        sym("washer", 2.0, 0.03, Direction::Negative).with_distribution(Distribution::Uniform),
    ]
}

#[test]
fn single_symmetric_worst_case_is_nominal_plus_minus_tol() {
    let r = worst_case(&[sym("a", 10.0, 0.1, Direction::Positive)]).unwrap();
    assert_close(r.nominal, 10.0);
    assert_close(r.mean, 10.0);
    assert_close(r.min, 9.9);
    assert_close(r.max, 10.1);
    assert_eq!(r.sigma, None);
}

#[test]
fn negative_direction_subtracts() {
    let c = [
        sym("bore", 20.0, 0.1, Direction::Positive),
        Contributor::new("pin", 19.0, 0.05, 0.02, Direction::Negative),
    ];
    let r = worst_case(&c).unwrap();
    assert_close(r.nominal, 1.0);
    // Largest gap: bore at max, pin at its minimum.
    assert_close(r.max, 20.1 - 18.98);
    // Smallest gap: bore at min, pin at its maximum.
    assert_close(r.min, 19.9 - 19.05);
}

#[test]
fn worst_case_sums_linearly() {
    let c = [
        sym("a", 1.0, 0.1, Direction::Positive),
        sym("b", 2.0, 0.2, Direction::Positive),
        sym("c", 3.0, 0.3, Direction::Positive),
    ];
    let r = worst_case(&c).unwrap();
    assert_close(r.nominal, 6.0);
    assert_close(r.max - r.nominal, 0.6);
    assert_close(r.nominal - r.min, 0.6);
}

#[test]
fn rss_of_three_equal_contributors() {
    let c = [
        sym("a", 1.0, 0.1, Direction::Positive),
        sym("b", 1.0, 0.1, Direction::Positive),
        sym("c", 1.0, 0.1, Direction::Positive),
    ];
    let r = rss(&c).unwrap();
    let band = 0.1 * 3.0_f64.sqrt();
    assert_close(r.nominal, 3.0);
    assert_close(r.mean, 3.0);
    assert_close(r.max, 3.0 + band);
    assert_close(r.min, 3.0 - band);
    assert_close(r.sigma.unwrap(), band / 3.0);
}

#[test]
fn rss_never_exceeds_worst_case() {
    let sets: Vec<Vec<Contributor>> = vec![
        housing_stack(),
        vec![
            sym("a", 5.0, 0.01, Direction::Positive),
            sym("b", 4.0, 0.5, Direction::Negative),
        ],
        (0..8)
            .map(|i| {
                sym(
                    &format!("p{i}"),
                    f64::from(i),
                    0.01 * f64::from(i + 1),
                    if i % 2 == 0 {
                        Direction::Positive
                    } else {
                        Direction::Negative
                    },
                )
            })
            .collect(),
    ];
    for set in &sets {
        let wc = worst_case(set).unwrap();
        let r = rss(set).unwrap();
        assert!(r.max - r.min <= wc.max - wc.min + TOL);
        assert!(r.min >= wc.min - TOL);
        assert!(r.max <= wc.max + TOL);
    }
}

#[test]
fn single_contributor_rss_equals_worst_case() {
    for c in [
        sym("a", 12.0, 0.25, Direction::Positive),
        Contributor::new("b", 7.0, 0.3, 0.1, Direction::Negative),
    ] {
        let wc = worst_case(std::slice::from_ref(&c)).unwrap();
        let r = rss(std::slice::from_ref(&c)).unwrap();
        assert_close(r.min, wc.min);
        assert_close(r.max, wc.max);
        assert_close(r.mean, wc.mean);
    }
}

#[test]
fn asymmetric_tolerance_shifts_mean() {
    let c = [Contributor::new("a", 10.0, 0.3, 0.1, Direction::Positive)];
    let r = rss(&c).unwrap();
    assert_close(r.nominal, 10.0);
    assert_close(r.mean, 10.1);
    assert_close(r.min, 9.9);
    assert_close(r.max, 10.3);

    let neg = [Contributor::new("a", 10.0, 0.3, 0.1, Direction::Negative)];
    let rn = rss(&neg).unwrap();
    assert_close(rn.mean, -10.1);
}

#[test]
fn uniform_distribution_uses_sqrt3() {
    let c = [sym("u", 0.0, 0.2, Direction::Positive).with_distribution(Distribution::Uniform)];
    let r = rss(&c).unwrap();
    assert_close(r.sigma.unwrap(), 0.2 / 3.0_f64.sqrt());
    assert_close(r.max, 0.2 * 3.0_f64.sqrt());
}

#[test]
fn normal_sigmas_parameter_scales_sigma() {
    let c = [sym("n", 0.0, 0.6, Direction::Positive)
        .with_distribution(Distribution::Normal { sigmas: 6.0 })];
    let r = rss(&c).unwrap();
    assert_close(r.sigma.unwrap(), 0.1);
    assert_close(r.max, 0.3);
}

#[test]
fn modified_rss_scales_band_by_factor() {
    let c = housing_stack();
    let r = rss(&c).unwrap();
    let m = modified_rss(&c, 1.5).unwrap();
    assert_close(m.mean, r.mean);
    assert_close(m.max - m.mean, 1.5 * (r.max - r.mean));
    assert_close(m.mean - m.min, 1.5 * (r.mean - r.min));
    assert_close(m.sigma.unwrap(), 1.5 * r.sigma.unwrap());
}

#[test]
fn modified_rss_rejects_factor_below_one() {
    let c = housing_stack();
    assert!(matches!(
        modified_rss(&c, 0.9),
        Err(ToleranceStackError::InvalidParameter(_))
    ));
    assert!(matches!(
        modified_rss(&c, f64::NAN),
        Err(ToleranceStackError::NonFinite { .. })
    ));
    assert!(modified_rss(&c, 1.0).is_ok());
}

#[test]
fn contributions_sum_to_100() {
    let out = contributions(&housing_stack()).unwrap();
    assert_eq!(out.len(), 4);
    let total: f64 = out.iter().map(|(_, p)| p).sum();
    assert_close(total, 100.0);
    assert_eq!(out[0].0, "housing");
}

#[test]
fn contributions_sorted_with_name_ties() {
    let c = [
        sym("zeta", 0.0, 0.1, Direction::Positive),
        sym("alpha", 0.0, 0.1, Direction::Negative),
        sym("big", 0.0, 0.2, Direction::Positive),
        sym("mid", 0.0, 0.1, Direction::Positive),
    ];
    let out = contributions(&c).unwrap();
    let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["big", "alpha", "mid", "zeta"]);
    // Variances 0.04 vs 0.01 each: total 0.07.
    assert_close(out[0].1, 400.0 / 7.0);
    assert_close(out[1].1, 100.0 / 7.0);
}

#[test]
fn contributions_reject_zero_variance() {
    let c = [sym("a", 1.0, 0.0, Direction::Positive)];
    assert_eq!(contributions(&c), Err(ToleranceStackError::ZeroVariance));
}

#[test]
fn sensitivity_two_doubles_band() {
    let base = [sym("a", 5.0, 0.1, Direction::Positive)];
    let doubled = [sym("a", 5.0, 0.1, Direction::Positive).with_sensitivity(2.0)];
    let wc1 = worst_case(&base).unwrap();
    let wc2 = worst_case(&doubled).unwrap();
    assert_close(wc2.nominal, 10.0);
    assert_close(wc2.max - wc2.min, 2.0 * (wc1.max - wc1.min));
    let r1 = rss(&base).unwrap();
    let r2 = rss(&doubled).unwrap();
    assert_close(r2.sigma.unwrap(), 2.0 * r1.sigma.unwrap());
}

#[test]
fn negative_sensitivity_flips_direction() {
    let flipped = [
        sym("a", 10.0, 0.1, Direction::Positive),
        Contributor::new("b", 4.0, 0.2, 0.05, Direction::Positive).with_sensitivity(-1.0),
    ];
    let negative = [
        sym("a", 10.0, 0.1, Direction::Positive),
        Contributor::new("b", 4.0, 0.2, 0.05, Direction::Negative),
    ];
    let wf = worst_case(&flipped).unwrap();
    let wn = worst_case(&negative).unwrap();
    assert_close(wf.nominal, wn.nominal);
    assert_close(wf.min, wn.min);
    assert_close(wf.max, wn.max);
    let rf = rss(&flipped).unwrap();
    let rn = rss(&negative).unwrap();
    assert_close(rf.mean, rn.mean);
    assert_close(rf.sigma.unwrap(), rn.sigma.unwrap());
}

#[test]
fn duplicate_names_rejected() {
    let c = [
        sym("a", 1.0, 0.1, Direction::Positive),
        sym("a", 2.0, 0.1, Direction::Negative),
    ];
    let expected = Err(ToleranceStackError::DuplicateName("a".to_string()));
    assert_eq!(worst_case(&c), expected);
    assert_eq!(rss(&c), expected);
    assert_eq!(
        contributions(&c).map(|_| ()),
        expected.map(|_: StackResult| ())
    );
}

#[test]
fn empty_list_rejected() {
    assert_eq!(worst_case(&[]), Err(ToleranceStackError::Empty));
    assert_eq!(rss(&[]), Err(ToleranceStackError::Empty));
    assert_eq!(modified_rss(&[], 1.5), Err(ToleranceStackError::Empty));
    assert_eq!(contributions(&[]), Err(ToleranceStackError::Empty));
}

#[test]
fn nan_nominal_rejected() {
    let c = [sym("a", f64::NAN, 0.1, Direction::Positive)];
    assert_eq!(
        worst_case(&c),
        Err(ToleranceStackError::NonFinite {
            context: "a".to_string(),
            field: "nominal",
        })
    );
    let inf = [sym("b", 1.0, f64::INFINITY, Direction::Positive)];
    assert!(matches!(
        rss(&inf),
        Err(ToleranceStackError::NonFinite { field: "plus", .. })
    ));
}

#[test]
fn negative_plus_rejected() {
    let c = [Contributor::new("a", 1.0, -0.1, 0.1, Direction::Positive)];
    assert_eq!(
        worst_case(&c),
        Err(ToleranceStackError::InvalidTolerance {
            name: "a".to_string()
        })
    );
}

#[test]
fn zero_sensitivity_and_bad_sigmas_rejected() {
    let c = [sym("a", 1.0, 0.1, Direction::Positive).with_sensitivity(0.0)];
    assert_eq!(
        rss(&c),
        Err(ToleranceStackError::InvalidSensitivity {
            name: "a".to_string()
        })
    );
    let s = [sym("a", 1.0, 0.1, Direction::Positive)
        .with_distribution(Distribution::Normal { sigmas: 0.0 })];
    assert!(matches!(
        rss(&s),
        Err(ToleranceStackError::InvalidParameter(_))
    ));
}

#[test]
fn check_passes_inside_limits() {
    let r = rss(&housing_stack()).unwrap();
    let spec = StackSpec {
        lower_limit: Some(r.min - 0.1),
        upper_limit: Some(r.max + 0.2),
    };
    let v = check(&r, &spec).unwrap();
    assert!(v.passes);
    assert_close(v.margin_low.unwrap(), 0.1);
    assert_close(v.margin_high.unwrap(), 0.2);
}

#[test]
fn check_fails_outside_limits_with_signed_margins() {
    let r = worst_case(&housing_stack()).unwrap();
    let spec = StackSpec {
        lower_limit: Some(r.min + 0.05),
        upper_limit: Some(r.max + 0.1),
    };
    let v = check(&r, &spec).unwrap();
    assert!(!v.passes);
    assert_close(v.margin_low.unwrap(), -0.05);
    assert_close(v.margin_high.unwrap(), 0.1);

    let upper_only = StackSpec {
        lower_limit: None,
        upper_limit: Some(r.max - 0.02),
    };
    let v2 = check(&r, &upper_only).unwrap();
    assert!(!v2.passes);
    assert_eq!(v2.margin_low, None);
    assert_close(v2.margin_high.unwrap(), -0.02);
}

#[test]
fn cpk_for_rss_and_none_for_worst_case() {
    let c = [sym("a", 10.0, 0.3, Direction::Positive)];
    let spec = StackSpec {
        lower_limit: Some(9.4),
        upper_limit: Some(10.8),
    };
    let r = rss(&c).unwrap(); // sigma = 0.1, mean = 10
    let v = check(&r, &spec).unwrap();
    // Cpk = min((10.8-10)/0.3, (10-9.4)/0.3) = 2.0
    assert_close(v.cpk.unwrap(), 2.0);

    let wc = worst_case(&c).unwrap();
    assert_eq!(check(&wc, &spec).unwrap().cpk, None);
}

#[test]
fn inverted_or_empty_spec_rejected() {
    let r = rss(&housing_stack()).unwrap();
    let inverted = StackSpec {
        lower_limit: Some(5.0),
        upper_limit: Some(4.0),
    };
    assert!(matches!(
        check(&r, &inverted),
        Err(ToleranceStackError::InvalidSpec(_))
    ));
    let equal = StackSpec {
        lower_limit: Some(5.0),
        upper_limit: Some(5.0),
    };
    assert!(matches!(
        check(&r, &equal),
        Err(ToleranceStackError::InvalidSpec(_))
    ));
    assert!(matches!(
        check(&r, &StackSpec::default()),
        Err(ToleranceStackError::InvalidSpec(_))
    ));
    let nan = StackSpec {
        lower_limit: Some(f64::NAN),
        upper_limit: None,
    };
    assert!(matches!(
        check(&r, &nan),
        Err(ToleranceStackError::NonFinite { .. })
    ));
}

#[test]
fn results_are_deterministic() {
    let c = housing_stack();
    for _ in 0..5 {
        assert_eq!(worst_case(&c), worst_case(&c));
        assert_eq!(rss(&c), rss(&c));
        assert_eq!(modified_rss(&c, 1.5), modified_rss(&c, 1.5));
        assert_eq!(contributions(&c), contributions(&c));
    }
    let mut reversed = c.clone();
    reversed.reverse();
    let a = contributions(&c).unwrap();
    let b = contributions(&reversed).unwrap();
    let names_a: Vec<&String> = a.iter().map(|(n, _)| n).collect();
    let names_b: Vec<&String> = b.iter().map(|(n, _)| n).collect();
    assert_eq!(names_a, names_b);
}

#[test]
fn default_distribution_and_errors_display() {
    assert_eq!(
        Distribution::default(),
        Distribution::Normal { sigmas: 3.0 }
    );
    let c = Contributor::new("x", 1.0, 0.1, 0.1, Direction::Positive);
    assert_close(c.sensitivity, 1.0);
    let err: Box<dyn std::error::Error> = Box::new(ToleranceStackError::Empty);
    assert!(err.to_string().contains("no contributors"));
    assert!(
        ToleranceStackError::DuplicateName("q".into())
            .to_string()
            .contains("`q`")
    );
}

fn result(mean: f64, min: f64, max: f64, sigma: Option<f64>) -> StackResult {
    StackResult {
        nominal: mean,
        mean,
        min,
        max,
        sigma,
    }
}

fn spec(lower: Option<f64>, upper: Option<f64>) -> StackSpec {
    StackSpec {
        lower_limit: lower,
        upper_limit: upper,
    }
}

fn is_non_finite(r: Result<impl std::fmt::Debug, ToleranceStackError>) -> bool {
    matches!(r, Err(ToleranceStackError::NonFinite { .. }))
}

#[test]
fn contributions_large_magnitude_does_not_overflow() {
    let c = [sym("a", 0.0, 1e154, Direction::Positive)];
    let out = contributions(&c).unwrap();
    assert_eq!(out.len(), 1);
    assert_close(out[0].1, 100.0);

    let c = [
        sym("a", 0.0, 3e154, Direction::Positive),
        sym("b", 0.0, 4e154, Direction::Negative),
    ];
    let out = contributions(&c).unwrap();
    assert_eq!(out[0].0, "b");
    assert_close(out[0].1, 64.0);
    assert_close(out[1].1, 36.0);
}

#[test]
fn contributions_tiny_magnitude_does_not_underflow() {
    let c = [
        sym("a", 0.0, 3e-170, Direction::Positive),
        sym("b", 0.0, 4e-170, Direction::Positive),
    ];
    let out = contributions(&c).unwrap();
    assert_eq!(out[0].0, "b");
    assert_close(out[0].1, 64.0);
    assert_close(out[1].1, 36.0);
}

#[test]
fn rss_large_and_tiny_sigma_is_exact() {
    // sigma = tol / 3 per contributor, 3-4-5 triangle.
    let big = [
        sym("a", 0.0, 9e200, Direction::Positive),
        sym("b", 0.0, 12e200, Direction::Positive),
    ];
    let r = rss(&big).unwrap();
    assert!((r.sigma.unwrap() / 5e200 - 1.0).abs() < 1e-12);
    assert!((r.max / 15e200 - 1.0).abs() < 1e-12);

    let tiny = [
        sym("a", 0.0, 9e-200, Direction::Positive),
        sym("b", 0.0, 12e-200, Direction::Positive),
    ];
    let r = rss(&tiny).unwrap();
    let sigma = r.sigma.unwrap();
    assert!(sigma > 0.0);
    assert!((sigma / 5e-200 - 1.0).abs() < 1e-12);
}

#[test]
fn rss_overflowing_sigma_fails_closed() {
    let c = [sym("a", 0.0, f64::MAX, Direction::Positive)
        .with_distribution(Distribution::Normal { sigmas: 1e-300 })];
    assert!(is_non_finite(rss(&c)));
    assert!(is_non_finite(contributions(&c)));
}

#[test]
fn check_huge_sigma_cpk_is_not_spuriously_zero() {
    let r = result(0.0, -1.0, 1.0, Some(1e308));
    let v = check(&r, &spec(None, Some(10.0))).unwrap();
    let cpk = v.cpk.unwrap();
    assert!(cpk > 0.0);
    assert!((cpk / (10.0 / 1e308 / 3.0) - 1.0).abs() < 1e-12);
}

#[test]
fn check_nan_cpk_fails_closed() {
    let r = result(-1e308, -1e308, -1e308, Some(1e308));
    assert!(is_non_finite(check(&r, &spec(Some(1e308), None))));
    // Even with an upper limit, the NaN/inf side must not be masked by `min`.
    assert!(is_non_finite(check(&r, &spec(Some(1e308), Some(f64::MAX)))));
}

#[test]
fn check_overflowing_margin_fails_closed() {
    let r = result(-1e308, -1e308, -1e308, None);
    assert!(is_non_finite(check(&r, &spec(Some(1e308), None))));
    let r = result(1e308, 1e308, 1e308, None);
    assert!(is_non_finite(check(&r, &spec(None, Some(-1e308)))));
}

#[test]
fn check_subnormal_sigma_infinite_cpk_fails_closed() {
    let r = result(0.0, 0.0, 0.0, Some(1e-320));
    assert!(is_non_finite(check(&r, &spec(None, Some(1e10)))));
}

#[test]
fn check_rejects_mean_outside_band() {
    let spec = spec(Some(-10.0), Some(10.0));
    for r in [
        result(2.0, -1.0, 1.0, Some(0.1)),
        result(-2.0, -1.0, 1.0, Some(0.1)),
    ] {
        assert!(matches!(
            check(&r, &spec),
            Err(ToleranceStackError::InvalidParameter(_))
        ));
    }
}
