use assemblies_drawings::limit_fit::{FitClass, FitError, Limits, analyze, contains, hole_basis};

const EPS: f64 = 1e-12;

fn assert_close(actual: f64, expected: f64, msg: &str) {
    assert!(
        (actual - expected).abs() <= EPS,
        "{msg}: expected {expected:.15}, got {actual:.15} (diff {:.3e})",
        (actual - expected).abs()
    );
}

#[derive(Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a deterministic value in `[lo, hi]`.
    fn next_range(&mut self, lo: f64, hi: f64) -> f64 {
        let unit = (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64));
        lo + unit * (hi - lo)
    }
}

#[test]
fn h7_g6_25mm_clearance_golden() {
    let hole = Limits::new(25.0, 0.021, 0.0).unwrap();
    let shaft = Limits::new(25.0, -0.007, -0.020).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Clearance);
    assert_close(report.max_clearance, 0.041, "max_clearance");
    assert_close(report.min_clearance, 0.007, "min_clearance");
    assert_close(report.mean_clearance, 0.024, "mean_clearance");
    assert_close(report.fit_tolerance, 0.034, "fit_tolerance");
    assert_close(
        report.max_clearance - report.min_clearance,
        report.fit_tolerance,
        "fit_tolerance identity",
    );
}

#[test]
fn h7_k6_25mm_transition_golden() {
    // ISO 286 at 25 mm (18..30 mm band): H7 (+0.021 / 0), k6 (+0.015 / +0.002).
    let (hole, shaft) = hole_basis(25.0, 0.021, 0.015, 0.002).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Transition);
    assert_close(report.max_clearance, 0.019, "max_clearance");
    assert_close(report.min_clearance, -0.015, "min_clearance");
    assert_close(report.mean_clearance, 0.002, "mean_clearance");
    assert_close(report.fit_tolerance, 0.034, "fit_tolerance");
}

#[test]
fn h7_p6_25mm_interference_golden() {
    // ISO 286 at 25 mm (18..30 mm band): H7 (+0.021 / 0), p6 (+0.035 / +0.022).
    let (hole, shaft) = hole_basis(25.0, 0.021, 0.035, 0.022).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Interference);
    assert_close(report.max_clearance, -0.001, "max_clearance");
    assert_close(report.min_clearance, -0.035, "min_clearance");
    assert_close(report.mean_clearance, -0.018, "mean_clearance");
    assert_close(report.fit_tolerance, 0.034, "fit_tolerance");
}

#[test]
fn exact_boundary_min_zero_is_clearance() {
    // H7/h6 line fit: hole +0.021/0, shaft 0/-0.013 -> min = 0, max = 0.034.
    let (hole, shaft) = hole_basis(25.0, 0.021, 0.0, -0.013).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Clearance);
    assert_close(report.min_clearance, 0.0, "min_clearance");
    assert_close(report.max_clearance, 0.034, "max_clearance");
    assert_close(report.fit_tolerance, 0.034, "fit_tolerance");
}

#[test]
fn exact_boundary_max_zero_is_interference() {
    // Hole +0.021/0, shaft +0.034/+0.021 -> max = 0, min = -0.034.
    let (hole, shaft) = hole_basis(25.0, 0.021, 0.034, 0.021).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Interference);
    assert_close(report.max_clearance, 0.0, "max_clearance");
    assert_close(report.min_clearance, -0.034, "min_clearance");
    assert_close(report.fit_tolerance, 0.034, "fit_tolerance");
}

#[test]
fn zero_tolerance_equal_sizes_is_clearance() {
    let hole = Limits::new(40.0, 0.0, 0.0).unwrap();
    let shaft = Limits::new(40.0, 0.0, 0.0).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_eq!(report.class, FitClass::Clearance);
    assert_close(report.min_clearance, 0.0, "min_clearance");
    assert_close(report.max_clearance, 0.0, "max_clearance");
    assert_close(report.mean_clearance, 0.0, "mean_clearance");
    assert_close(report.fit_tolerance, 0.0, "fit_tolerance");
}

#[test]
fn fit_tolerance_identity_seeded_100_cases() {
    let mut rng = SplitMix64::new(0x2026_1219_0026_1700);
    for i in 0..100 {
        let nominal = rng.next_range(0.5, 500.0);
        let hole_lo = rng.next_range(-0.2, 0.2);
        let hole_hi = hole_lo + rng.next_range(0.0, 0.5);
        let shaft_lo = rng.next_range(-0.2, 0.2);
        let shaft_hi = shaft_lo + rng.next_range(0.0, 0.5);

        let hole = Limits::new(nominal, hole_hi, hole_lo).unwrap();
        let shaft = Limits::new(nominal, shaft_hi, shaft_lo).unwrap();
        let report = analyze(&hole, &shaft).unwrap();

        let label = format!("case {i}");
        assert_close(
            report.max_clearance - report.min_clearance,
            report.fit_tolerance,
            &format!("{label} max - min == fit_tolerance"),
        );
        assert_close(
            report.mean_clearance,
            hole.mid() - shaft.mid(),
            &format!("{label} mean == hole.mid - shaft.mid"),
        );
        assert_close(
            report.mean_clearance,
            0.5 * (report.max_clearance + report.min_clearance),
            &format!("{label} mean == (max + min) / 2"),
        );
        assert!(report.max_clearance >= report.min_clearance);
        assert!(report.fit_tolerance >= 0.0);
    }
}

#[test]
fn mean_clearance_asymmetric_deviations() {
    let hole = Limits::new(50.0, 0.040, -0.010).unwrap();
    let shaft = Limits::new(50.0, 0.012, -0.030).unwrap();
    let report = analyze(&hole, &shaft).unwrap();

    assert_close(
        report.mean_clearance,
        hole.mid() - shaft.mid(),
        "mean vs mids",
    );
    assert_close(report.mean_clearance, 0.024, "expected mean_clearance");
    assert_eq!(report.class, FitClass::Transition);
}

#[test]
fn limits_accessors_max_min_tolerance_mid() {
    let hole = Limits::new(25.0, 0.021, 0.0).unwrap();
    assert_close(hole.max(), 25.021, "hole.max");
    assert_close(hole.min(), 25.0, "hole.min");
    assert_close(hole.tolerance(), 0.021, "hole.tolerance");
    assert_close(hole.mid(), 25.0105, "hole.mid");

    let shaft = Limits::new(25.0, -0.007, -0.020).unwrap();
    assert_close(shaft.max(), 24.993, "shaft.max");
    assert_close(shaft.min(), 24.980, "shaft.min");
    assert_close(shaft.tolerance(), 0.013, "shaft.tolerance");
    assert_close(shaft.mid(), 24.9865, "shaft.mid");

    let straddle = Limits::new(10.0, 0.05, -0.05).unwrap();
    assert_close(straddle.max(), 10.05, "straddle.max");
    assert_close(straddle.min(), 9.95, "straddle.min");
    assert_close(straddle.tolerance(), 0.10, "straddle.tolerance");
    assert_close(straddle.mid(), 10.0, "straddle.mid");
}

#[test]
fn limits_equal_nonzero_deviations() {
    let l = Limits::new(12.0, 0.05, 0.05).unwrap();
    assert_close(l.max(), 12.05, "max");
    assert_close(l.min(), 12.05, "min");
    assert_close(l.mid(), 12.05, "mid");
    assert_close(l.tolerance(), 0.0, "tolerance");
}

#[test]
fn contains_at_exact_bounds() {
    let l = Limits::new(25.0, 0.021, 0.0).unwrap();
    assert_eq!(contains(&l, l.min()), Ok(true));
    assert_eq!(contains(&l, l.max()), Ok(true));
}

#[test]
fn contains_inside_bounds() {
    let l = Limits::new(25.0, 0.021, -0.010).unwrap();
    assert_eq!(contains(&l, 25.0), Ok(true));
    assert_eq!(contains(&l, l.mid()), Ok(true));
    assert_eq!(contains(&l, 24.9901), Ok(true));
    assert_eq!(contains(&l, 25.0209), Ok(true));
}

#[test]
fn contains_epsilon_and_outside_bounds() {
    let l = Limits::new(25.0, 0.021, 0.0).unwrap();
    assert_eq!(contains(&l, l.min() - 0.5e-12), Ok(true));
    assert_eq!(contains(&l, l.max() + 0.5e-12), Ok(true));
    assert_eq!(contains(&l, l.min() - 2.0e-12), Ok(false));
    assert_eq!(contains(&l, l.max() + 2.0e-12), Ok(false));
    assert_eq!(contains(&l, 24.999), Ok(false));
    assert_eq!(contains(&l, 25.022), Ok(false));
}

#[test]
fn contains_rejects_non_finite_and_invalid_limits() {
    let l = Limits::new(25.0, 0.021, 0.0).unwrap();
    assert_eq!(contains(&l, f64::NAN), Err(FitError::NonFinite));
    assert_eq!(contains(&l, f64::INFINITY), Err(FitError::NonFinite));
    assert_eq!(contains(&l, f64::NEG_INFINITY), Err(FitError::NonFinite));

    let bad = Limits {
        nominal: 25.0,
        upper_dev: -0.01,
        lower_dev: 0.01,
    };
    assert_eq!(contains(&bad, 25.0), Err(FitError::InvertedDeviations));
}

#[test]
fn hole_basis_construction_matches_direct_limits() {
    let (hole, shaft) = hole_basis(30.0, 0.021, -0.007, -0.020).unwrap();
    assert_eq!(hole.nominal, 30.0);
    assert_eq!(hole.upper_dev, 0.021);
    assert_eq!(hole.lower_dev, 0.0);
    assert_eq!(shaft.nominal, 30.0);
    assert_eq!(shaft.upper_dev, -0.007);
    assert_eq!(shaft.lower_dev, -0.020);

    let direct_hole = Limits::new(30.0, 0.021, 0.0).unwrap();
    let direct_shaft = Limits::new(30.0, -0.007, -0.020).unwrap();
    assert_eq!(
        analyze(&hole, &shaft).unwrap(),
        analyze(&direct_hole, &direct_shaft).unwrap()
    );
}

#[test]
fn hole_basis_allows_zero_hole_tol() {
    let (hole, shaft) = hole_basis(15.0, 0.0, 0.0, 0.0).unwrap();
    let report = analyze(&hole, &shaft).unwrap();
    assert_eq!(report.class, FitClass::Clearance);
    assert_close(report.fit_tolerance, 0.0, "fit_tolerance");
}

#[test]
fn hole_basis_rejects_negative_hole_tol() {
    assert_eq!(
        hole_basis(25.0, -0.001, -0.007, -0.020),
        Err(FitError::NegativeTolerance)
    );
}

#[test]
fn hole_basis_rejects_invalid_nominal_and_shaft() {
    assert_eq!(
        hole_basis(0.0, 0.021, 0.0, -0.013),
        Err(FitError::NonPositiveNominal)
    );
    assert_eq!(
        hole_basis(-5.0, 0.021, 0.0, -0.013),
        Err(FitError::NonPositiveNominal)
    );
    assert_eq!(
        hole_basis(25.0, 0.021, -0.020, -0.007),
        Err(FitError::InvertedDeviations)
    );
    assert_eq!(
        hole_basis(25.0, f64::NAN, 0.0, -0.013),
        Err(FitError::NonFinite)
    );
    assert_eq!(
        hole_basis(25.0, 0.021, f64::INFINITY, -0.013),
        Err(FitError::NonFinite)
    );
    assert_eq!(
        hole_basis(25.0, 0.021, 0.0, f64::NEG_INFINITY),
        Err(FitError::NonFinite)
    );
}

#[test]
fn limits_new_rejects_inverted_deviations() {
    assert_eq!(
        Limits::new(25.0, 0.0, 0.021),
        Err(FitError::InvertedDeviations)
    );
    assert_eq!(
        Limits::new(25.0, -0.020, -0.007),
        Err(FitError::InvertedDeviations)
    );
}

#[test]
fn analyze_rejects_nominal_mismatch() {
    let hole = Limits::new(25.0, 0.021, 0.0).unwrap();
    let shaft = Limits::new(25.001, -0.007, -0.020).unwrap();
    assert_eq!(
        analyze(&hole, &shaft),
        Err(FitError::NominalMismatch {
            hole: 25.0,
            shaft: 25.001,
        })
    );

    let tiny_mismatch = Limits::new(25.0 + 2e-9, -0.007, -0.020).unwrap();
    assert_eq!(
        analyze(&hole, &tiny_mismatch),
        Err(FitError::NominalMismatch {
            hole: 25.0,
            shaft: 25.0 + 2e-9,
        })
    );
}

#[test]
fn analyze_allows_nominal_within_tolerance() {
    let hole = Limits::new(25.0, 0.021, 0.0).unwrap();
    let shaft = Limits::new(25.0 + 5e-10, -0.007, -0.020).unwrap();
    let report = analyze(&hole, &shaft).unwrap();
    assert_eq!(report.class, FitClass::Clearance);
    assert_close(
        report.max_clearance,
        hole.max() - shaft.min(),
        "max_clearance",
    );
    assert_close(
        report.min_clearance,
        hole.min() - shaft.max(),
        "min_clearance",
    );
    assert_close(
        report.mean_clearance,
        hole.mid() - shaft.mid(),
        "mean_clearance",
    );
    assert_close(
        report.max_clearance - report.min_clearance,
        report.fit_tolerance,
        "fit_tolerance identity",
    );
}

#[test]
fn limits_new_rejects_non_positive_nominal() {
    assert_eq!(
        Limits::new(0.0, 0.01, 0.0),
        Err(FitError::NonPositiveNominal)
    );
    assert_eq!(
        Limits::new(-0.0, 0.01, 0.0),
        Err(FitError::NonPositiveNominal)
    );
    assert_eq!(
        Limits::new(-25.0, 0.01, 0.0),
        Err(FitError::NonPositiveNominal)
    );
}

#[test]
fn limits_new_rejects_nan_and_infinity() {
    assert_eq!(Limits::new(f64::NAN, 0.01, 0.0), Err(FitError::NonFinite));
    assert_eq!(Limits::new(25.0, f64::NAN, 0.0), Err(FitError::NonFinite));
    assert_eq!(Limits::new(25.0, 0.01, f64::NAN), Err(FitError::NonFinite));
    assert_eq!(
        Limits::new(f64::INFINITY, 0.01, 0.0),
        Err(FitError::NonFinite)
    );
    assert_eq!(
        Limits::new(25.0, f64::INFINITY, 0.0),
        Err(FitError::NonFinite)
    );
    assert_eq!(
        Limits::new(25.0, 0.01, f64::NEG_INFINITY),
        Err(FitError::NonFinite)
    );
    assert_eq!(
        Limits::new(f64::MAX, f64::MAX, 0.0),
        Err(FitError::NonFinite)
    );
}

#[test]
fn analyze_rejects_struct_literal_invalid_limits() {
    let valid = Limits::new(25.0, 0.021, 0.0).unwrap();

    let nan_hole = Limits {
        nominal: f64::NAN,
        upper_dev: 0.021,
        lower_dev: 0.0,
    };
    assert_eq!(analyze(&nan_hole, &valid), Err(FitError::NonFinite));

    let neg_shaft = Limits {
        nominal: -10.0,
        upper_dev: 0.0,
        lower_dev: -0.01,
    };
    assert_eq!(
        analyze(&valid, &neg_shaft),
        Err(FitError::NonPositiveNominal)
    );

    let inv_shaft = Limits {
        nominal: 25.0,
        upper_dev: -0.02,
        lower_dev: -0.01,
    };
    assert_eq!(
        analyze(&valid, &inv_shaft),
        Err(FitError::InvertedDeviations)
    );
}

#[test]
fn error_display_messages_are_non_empty() {
    let errors = [
        FitError::NonFinite,
        FitError::NonPositiveNominal,
        FitError::InvertedDeviations,
        FitError::NominalMismatch {
            hole: 25.0,
            shaft: 26.0,
        },
        FitError::NegativeTolerance,
    ];

    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        let _: &dyn std::error::Error = &err;
    }
}
