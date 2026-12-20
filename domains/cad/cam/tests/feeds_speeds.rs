use std::f64::consts::PI;

use cam::feeds_speeds::{
    CutParams, Cutter, FeedError, chip_thinning_factor, compute, rpm, surface_speed,
};

fn assert_rel_close(got: f64, expected: f64, rel_tol: f64, label: &str) {
    assert!(
        got.is_finite(),
        "{label}: expected finite value near {expected}, got {got}"
    );
    let scale = expected.abs().max(1.0);
    let err = (got - expected).abs();
    assert!(
        err <= rel_tol * scale,
        "{label}: got {got}, expected {expected}, abs_err {err} > tol {}",
        rel_tol * scale
    );
}

fn nominal_cutter() -> Cutter {
    Cutter {
        diameter_mm: 10.0,
        flutes: 4,
    }
}

fn nominal_params() -> CutParams {
    CutParams {
        surface_speed_m_min: 100.0,
        chip_load_mm: 0.05,
        radial_depth_mm: 5.0,
        axial_depth_mm: 2.0,
    }
}

#[test]
fn rpm_golden_100_m_min_10_mm() {
    let n = rpm(100.0, 10.0).expect("valid rpm inputs");
    assert!((n - 3183.0989).abs() < 1e-4, "expected ~3183.0989, got {n}");
    assert_rel_close(n, 10_000.0 / PI, 1e-12, "rpm golden");
}

#[test]
fn surface_speed_golden() {
    let vc = surface_speed(3183.098861837907, 10.0).expect("valid surface speed inputs");
    assert_rel_close(vc, 100.0, 1e-12, "surface_speed from golden rpm");

    let vc2 = surface_speed(1000.0, 20.0).expect("valid surface speed inputs");
    assert_rel_close(vc2, 20.0 * PI, 1e-12, "surface_speed 1000 rpm D=20");
}

#[test]
fn rpm_and_surface_speed_round_trip_inverse() {
    let speeds = [0.5, 12.34, 100.0, 450.0, 2_500.0];
    let diameters = [0.25, 1.0, 6.0, 12.7, 50.0, 250.0];

    for &vc in &speeds {
        for &d in &diameters {
            let n = rpm(vc, d).expect("rpm should succeed");
            let vc_back = surface_speed(n, d).expect("surface_speed should succeed");
            assert_rel_close(vc_back, vc, 1e-12, "surface_speed(rpm(vc, d), d)");
        }
    }

    let rpms = [10.0, 250.0, 3183.0989, 18_000.0, 60_000.0];
    for &n in &rpms {
        for &d in &diameters {
            let vc = surface_speed(n, d).expect("surface_speed should succeed");
            let n_back = rpm(vc, d).expect("rpm should succeed");
            assert_rel_close(n_back, n, 1e-12, "rpm(surface_speed(n, d), d)");
        }
    }
}

#[test]
fn ctf_at_half_diameter_is_one() {
    for d in [1.0, 6.0, 10.0, 12.7, 25.4, 50.0] {
        let ctf = chip_thinning_factor(d, 0.5 * d).expect("ae = D/2 is valid");
        assert_eq!(ctf, 1.0, "CTF at ae = D/2 must be exactly 1.0 for D={d}");
    }
}

#[test]
fn ctf_at_ten_percent_of_diameter_golden() {
    let expected = 5.0 / 3.0; // 1 / (2 * sqrt(0.1 * 0.9)) = 1 / 0.6 = 1.6666666666666667
    for d in [1.0, 6.0, 10.0, 16.0, 50.0] {
        let ctf = chip_thinning_factor(d, 0.1 * d).expect("ae = 10% D is valid");
        assert!(
            (ctf - 1.6667).abs() < 1e-4,
            "expected ~1.6667 for D={d}, got {ctf}"
        );
        assert_rel_close(ctf, expected, 1e-12, "CTF at 10% D");
    }
}

#[test]
fn ctf_monotonicity_sweep_on_zero_to_half_diameter() {
    let d = 12.0;
    let steps = 500;
    let mut prev_ctf = f64::INFINITY;

    for i in 1..=steps {
        let frac = (i as f64) / (steps as f64) * 0.5;
        let ae = d * frac;
        let ctf = chip_thinning_factor(d, ae).expect("valid radial depth");

        assert!(ctf >= 1.0, "CTF must be >= 1.0, got {ctf} at frac={frac}");
        assert!(
            ctf <= prev_ctf,
            "CTF must be monotone decreasing: prev={prev_ctf}, cur={ctf} at frac={frac}"
        );
        if i < steps {
            assert!(
                ctf < prev_ctf,
                "CTF must strictly decrease on (0, D/2): prev={prev_ctf}, cur={ctf} at frac={frac}"
            );
            let direct = d / (2.0 * (d * ae - ae * ae).sqrt());
            assert_rel_close(ctf, direct, 1e-12, "CTF matches direct formula");
        } else {
            assert_eq!(ctf, 1.0);
        }
        prev_ctf = ctf;
    }
}

#[test]
fn ctf_above_half_diameter_is_one() {
    let d = 10.0;
    for frac in [0.500_001, 0.51, 0.6, 0.75, 0.9, 0.999_999, 1.0] {
        let ctf = chip_thinning_factor(d, d * frac).expect("ae in (D/2, D] is valid");
        assert_eq!(ctf, 1.0, "CTF must be 1.0 for ae = {frac}*D");
    }
}

#[test]
fn ctf_tiny_ae_gives_large_finite_value() {
    let d = 10.0;
    let ae = 1e-6 * d;
    let ctf = chip_thinning_factor(d, ae).expect("tiny positive ae is valid");
    assert!(ctf.is_finite(), "CTF must be finite for tiny ae");
    assert!(ctf > 500.0, "expected large CTF > 500, got {ctf}");

    let expected = 1.0 / (2.0 * (1e-6_f64 * (1.0 - 1e-6_f64)).sqrt());
    assert_rel_close(ctf, expected, 1e-12, "tiny ae CTF");

    let mut p = nominal_params();
    p.radial_depth_mm = ae;
    let res = compute(&nominal_cutter(), &p, 20_000.0).expect("compute with tiny ae");
    assert!(res.feed_mm_min.is_finite());
    assert!(res.adjusted_chip_load_mm.is_finite());
    assert!(res.mrr_mm3_min.is_finite());
}

#[test]
fn compute_full_slot_golden() {
    let cutter = Cutter {
        diameter_mm: 10.0,
        flutes: 4,
    };
    let params = CutParams {
        surface_speed_m_min: 100.0,
        chip_load_mm: 0.05,
        radial_depth_mm: 10.0, // full slot: ae = D
        axial_depth_mm: 5.0,
    };
    let res = compute(&cutter, &params, 20_000.0).expect("valid full-slot cut");

    let expected_rpm = 10_000.0 / PI;
    let expected_feed = expected_rpm * 4.0 * 0.05;
    let expected_mrr = 10.0 * 5.0 * expected_feed;

    assert_rel_close(res.rpm, expected_rpm, 1e-12, "full-slot rpm");
    assert_eq!(res.chip_thinning_factor, 1.0);
    assert_rel_close(res.adjusted_chip_load_mm, 0.05, 1e-12, "full-slot fz_adj");
    assert_rel_close(res.feed_mm_min, expected_feed, 1e-12, "full-slot feed");
    assert_rel_close(res.mrr_mm3_min, expected_mrr, 1e-12, "full-slot mrr");
}

#[test]
fn compute_partial_radial_engagement_golden() {
    let cutter = Cutter {
        diameter_mm: 10.0,
        flutes: 3,
    };
    let params = CutParams {
        surface_speed_m_min: 150.0,
        chip_load_mm: 0.06,
        radial_depth_mm: 1.0, // 10% of D => CTF = 5/3
        axial_depth_mm: 12.0,
    };
    let res = compute(&cutter, &params, 24_000.0).expect("valid partial-slot cut");

    let expected_rpm = 15_000.0 / PI;
    let expected_ctf = 5.0 / 3.0;
    let expected_fz_adj = 0.06 * expected_ctf; // 0.10 mm
    let expected_feed = expected_rpm * 3.0 * expected_fz_adj;
    let expected_mrr = 1.0 * 12.0 * expected_feed;

    assert_rel_close(res.rpm, expected_rpm, 1e-12, "partial rpm");
    assert_rel_close(res.chip_thinning_factor, expected_ctf, 1e-12, "partial ctf");
    assert_rel_close(res.adjusted_chip_load_mm, 0.10, 1e-12, "partial fz_adj");
    assert_rel_close(res.feed_mm_min, expected_feed, 1e-12, "partial feed");
    assert_rel_close(res.mrr_mm3_min, expected_mrr, 1e-12, "partial mrr");
}

#[test]
fn compute_max_rpm_clamping_lowers_feed_proportionally() {
    let cutter = Cutter {
        diameter_mm: 6.0,
        flutes: 4,
    };
    let params = CutParams {
        surface_speed_m_min: 300.0,
        chip_load_mm: 0.04,
        radial_depth_mm: 1.2,
        axial_depth_mm: 8.0,
    };
    let unclamped = compute(&cutter, &params, 100_000.0).expect("unclamped compute");
    assert!(unclamped.rpm > 15_000.0);

    for max_rpm in [10_000.0, 5_000.0, 1_000.0] {
        let clamped = compute(&cutter, &params, max_rpm).expect("clamped compute");
        let ratio = max_rpm / unclamped.rpm;

        assert_eq!(clamped.rpm, max_rpm);
        assert_eq!(clamped.chip_thinning_factor, unclamped.chip_thinning_factor);
        assert_eq!(
            clamped.adjusted_chip_load_mm,
            unclamped.adjusted_chip_load_mm
        );
        assert_rel_close(
            clamped.feed_mm_min,
            unclamped.feed_mm_min * ratio,
            1e-12,
            "clamped feed scales proportionally with rpm",
        );
        assert_rel_close(
            clamped.mrr_mm3_min,
            unclamped.mrr_mm3_min * ratio,
            1e-12,
            "clamped mrr scales proportionally with rpm",
        );
    }
}

#[test]
fn compute_feed_and_mrr_linear_in_flutes() {
    let params = CutParams {
        surface_speed_m_min: 120.0,
        chip_load_mm: 0.04,
        radial_depth_mm: 2.0,
        axial_depth_mm: 6.0,
    };
    let base = compute(
        &Cutter {
            diameter_mm: 10.0,
            flutes: 1,
        },
        &params,
        20_000.0,
    )
    .expect("1-flute compute");

    for flutes in [2, 3, 4, 5, 6, 8, 12] {
        let res = compute(
            &Cutter {
                diameter_mm: 10.0,
                flutes,
            },
            &params,
            20_000.0,
        )
        .expect("multi-flute compute");
        let k = f64::from(flutes);

        assert_eq!(res.rpm, base.rpm);
        assert_eq!(res.chip_thinning_factor, base.chip_thinning_factor);
        assert_eq!(res.adjusted_chip_load_mm, base.adjusted_chip_load_mm);
        assert_rel_close(
            res.feed_mm_min,
            base.feed_mm_min * k,
            1e-12,
            "feed linearity",
        );
        assert_rel_close(
            res.mrr_mm3_min,
            base.mrr_mm3_min * k,
            1e-12,
            "mrr linearity",
        );
    }
}

#[test]
fn compute_mrr_golden() {
    // Clamp RPM to an exact integer so feed and MRR have exact closed-form values.
    let cutter = Cutter {
        diameter_mm: 10.0,
        flutes: 4,
    };
    let half_slot = CutParams {
        surface_speed_m_min: 200.0, // raw rpm ~ 6366 > max_rpm
        chip_load_mm: 0.05,
        radial_depth_mm: 5.0, // ae = D/2 => CTF = 1.0
        axial_depth_mm: 2.0,
    };
    let res = compute(&cutter, &half_slot, 1_000.0).expect("mrr golden half slot");
    assert_eq!(res.rpm, 1_000.0);
    assert_eq!(res.chip_thinning_factor, 1.0);
    assert_rel_close(res.feed_mm_min, 200.0, 1e-12, "mrr golden feed");
    assert_rel_close(res.mrr_mm3_min, 2_000.0, 1e-12, "mrr golden half-slot");

    let light_radial = CutParams {
        radial_depth_mm: 1.0, // 10% D => CTF = 5/3
        ..half_slot
    };
    let res2 = compute(&cutter, &light_radial, 1_000.0).expect("mrr golden 10% radial");
    let expected_feed = 1_000.0 * 4.0 * 0.05 * (5.0 / 3.0);
    let expected_mrr = 1.0 * 2.0 * expected_feed;
    assert_rel_close(res2.feed_mm_min, expected_feed, 1e-12, "10% radial feed");
    assert_rel_close(res2.mrr_mm3_min, expected_mrr, 1e-12, "10% radial mrr");
}

#[test]
fn compute_mrr_linear_in_axial_depth() {
    let cutter = nominal_cutter();
    let base_params = CutParams {
        surface_speed_m_min: 180.0,
        chip_load_mm: 0.06,
        radial_depth_mm: 2.5,
        axial_depth_mm: 1.0,
    };
    let base = compute(&cutter, &base_params, 20_000.0).expect("base ap=1 compute");

    for ap in [0.5, 2.0, 4.5, 10.0, 25.0] {
        let p = CutParams {
            axial_depth_mm: ap,
            ..base_params
        };
        let res = compute(&cutter, &p, 20_000.0).expect("scaled ap compute");
        assert_eq!(res.rpm, base.rpm);
        assert_eq!(res.chip_thinning_factor, base.chip_thinning_factor);
        assert_eq!(res.adjusted_chip_load_mm, base.adjusted_chip_load_mm);
        assert_eq!(res.feed_mm_min, base.feed_mm_min);
        assert_rel_close(
            res.mrr_mm3_min,
            base.mrr_mm3_min * ap,
            1e-12,
            "MRR linear in ap",
        );
    }
}

#[test]
fn non_positive_diameter_rejected() {
    for bad in [0.0, -0.0, -0.001, -10.0] {
        assert_eq!(rpm(100.0, bad), Err(FeedError::NonPositive("diameter_mm")));
        assert_eq!(
            surface_speed(1000.0, bad),
            Err(FeedError::NonPositive("diameter_mm"))
        );
        assert_eq!(
            chip_thinning_factor(bad, 1.0),
            Err(FeedError::NonPositive("diameter_mm"))
        );
        let c = Cutter {
            diameter_mm: bad,
            flutes: 4,
        };
        assert_eq!(
            compute(&c, &nominal_params(), 10_000.0),
            Err(FeedError::NonPositive("diameter_mm"))
        );
    }
}

#[test]
fn non_positive_surface_speed_and_rpm_rejected() {
    for bad in [0.0, -0.0, -1.0, -100.0] {
        assert_eq!(
            rpm(bad, 10.0),
            Err(FeedError::NonPositive("surface_speed_m_min"))
        );
        assert_eq!(surface_speed(bad, 10.0), Err(FeedError::NonPositive("rpm")));
        let p = CutParams {
            surface_speed_m_min: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p, 10_000.0),
            Err(FeedError::NonPositive("surface_speed_m_min"))
        );
    }
}

#[test]
fn non_positive_chip_load_rejected() {
    for bad in [0.0, -0.0, -0.05] {
        let p = CutParams {
            chip_load_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p, 10_000.0),
            Err(FeedError::NonPositive("chip_load_mm"))
        );
    }
}

#[test]
fn non_positive_radial_depth_rejected() {
    for bad in [0.0, -0.0, -2.5] {
        assert_eq!(
            chip_thinning_factor(10.0, bad),
            Err(FeedError::NonPositive("radial_depth_mm"))
        );
        let p = CutParams {
            radial_depth_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p, 10_000.0),
            Err(FeedError::NonPositive("radial_depth_mm"))
        );
    }
}

#[test]
fn non_positive_axial_depth_rejected() {
    for bad in [0.0, -0.0, -0.1, -5.0] {
        let p = CutParams {
            axial_depth_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p, 10_000.0),
            Err(FeedError::AxialDepthNonPositive)
        );
    }
}

#[test]
fn non_positive_max_rpm_rejected() {
    for bad in [0.0, -0.0, -1.0, -10_000.0] {
        assert_eq!(
            compute(&nominal_cutter(), &nominal_params(), bad),
            Err(FeedError::NonPositive("max_rpm"))
        );
    }
}

#[test]
fn zero_flutes_rejected() {
    let c = Cutter {
        diameter_mm: 10.0,
        flutes: 0,
    };
    assert_eq!(
        compute(&c, &nominal_params(), 10_000.0),
        Err(FeedError::ZeroFlutes)
    );
}

#[test]
fn radial_depth_exceeding_diameter_rejected() {
    let d = 10.0;
    for bad_ae in [d + 1e-9, 10.01, 20.0] {
        assert_eq!(
            chip_thinning_factor(d, bad_ae),
            Err(FeedError::RadialDepthExceedsDiameter)
        );
        let p = CutParams {
            radial_depth_mm: bad_ae,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p, 10_000.0),
            Err(FeedError::RadialDepthExceedsDiameter)
        );
    }
}

#[test]
fn nan_and_inf_rejected_across_all_functions() {
    let bads = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];

    for &bad in &bads {
        assert_eq!(rpm(bad, 10.0), Err(FeedError::NonFinite));
        assert_eq!(rpm(100.0, bad), Err(FeedError::NonFinite));

        assert_eq!(surface_speed(bad, 10.0), Err(FeedError::NonFinite));
        assert_eq!(surface_speed(1000.0, bad), Err(FeedError::NonFinite));

        assert_eq!(chip_thinning_factor(bad, 1.0), Err(FeedError::NonFinite));
        assert_eq!(chip_thinning_factor(10.0, bad), Err(FeedError::NonFinite));

        let c_bad_d = Cutter {
            diameter_mm: bad,
            flutes: 4,
        };
        assert_eq!(
            compute(&c_bad_d, &nominal_params(), 10_000.0),
            Err(FeedError::NonFinite)
        );

        let p_bad_vc = CutParams {
            surface_speed_m_min: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p_bad_vc, 10_000.0),
            Err(FeedError::NonFinite)
        );

        let p_bad_fz = CutParams {
            chip_load_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p_bad_fz, 10_000.0),
            Err(FeedError::NonFinite)
        );

        let p_bad_ae = CutParams {
            radial_depth_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p_bad_ae, 10_000.0),
            Err(FeedError::NonFinite)
        );

        let p_bad_ap = CutParams {
            axial_depth_mm: bad,
            ..nominal_params()
        };
        assert_eq!(
            compute(&nominal_cutter(), &p_bad_ap, 10_000.0),
            Err(FeedError::NonFinite)
        );

        assert_eq!(
            compute(&nominal_cutter(), &nominal_params(), bad),
            Err(FeedError::NonFinite)
        );
    }
}

#[test]
fn extreme_scales_and_overflow_never_panic() {
    // Overflowing products/quotients must fail closed with NonFinite.
    assert_eq!(rpm(f64::MAX, 1e-10), Err(FeedError::NonFinite));
    assert_eq!(surface_speed(f64::MAX, 1e10), Err(FeedError::NonFinite));

    let huge_params = CutParams {
        surface_speed_m_min: 1e150,
        chip_load_mm: 1e150,
        radial_depth_mm: 10.0,
        axial_depth_mm: 1e150,
    };
    assert_eq!(
        compute(&nominal_cutter(), &huge_params, f64::MAX),
        Err(FeedError::NonFinite)
    );

    // Extreme uniform scaling in CTF should stay accurate without intermediate overflow/underflow.
    let ctf_huge = chip_thinning_factor(1e200, 1e199).expect("huge uniform scale CTF");
    assert_rel_close(ctf_huge, 5.0 / 3.0, 1e-12, "CTF at 1e200 scale");

    let ctf_tiny = chip_thinning_factor(1e-200, 1e-201).expect("tiny uniform scale CTF");
    assert_rel_close(ctf_tiny, 5.0 / 3.0, 1e-12, "CTF at 1e-200 scale");
}

#[test]
fn error_display_and_std_error_impl() {
    let errors: [FeedError; 5] = [
        FeedError::NonFinite,
        FeedError::NonPositive("diameter_mm"),
        FeedError::ZeroFlutes,
        FeedError::RadialDepthExceedsDiameter,
        FeedError::AxialDepthNonPositive,
    ];
    for err in errors {
        let dyn_err: &dyn std::error::Error = &err;
        let msg = dyn_err.to_string();
        assert!(
            !msg.is_empty(),
            "Display output must not be empty for {err:?}"
        );
    }
}
