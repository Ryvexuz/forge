use destruction::fragment_distribution::{
    DistError, FragmentSampler, MAX_FRAGMENTS, SizeDistribution, SplitMix64, lanczos_gamma,
};

fn rel_err(actual: f64, expected: f64) -> f64 {
    (actual - expected).abs() / expected.abs().max(1e-30)
}

#[test]
fn lanczos_gamma_known_values() {
    let pi = std::f64::consts::PI;
    assert!(rel_err(lanczos_gamma(0.5), pi.sqrt()) < 1e-13);
    assert!(rel_err(lanczos_gamma(1.0), 1.0) < 1e-13);
    assert!(rel_err(lanczos_gamma(1.5), 0.5 * pi.sqrt()) < 1e-13);
    assert!(rel_err(lanczos_gamma(2.0), 1.0) < 1e-13);
    assert!(rel_err(lanczos_gamma(5.0), 24.0) < 1e-13);
    assert!(rel_err(lanczos_gamma(6.0), 120.0) < 1e-13);
    // Reflection branch (z < 0.5): Γ(0.25) * Γ(0.75) = π / sin(π/4) = π * sqrt(2)
    let prod = lanczos_gamma(0.25) * lanczos_gamma(0.75);
    assert!(rel_err(prod, pi * 2.0_f64.sqrt()) < 1e-13);
    assert!(lanczos_gamma(f64::NAN).is_nan());
    assert!(lanczos_gamma(f64::INFINITY).is_nan());
    assert!(lanczos_gamma(0.0).is_infinite());
}

#[test]
fn weibull_cdf_inverse_round_trip() {
    let cases = [
        SizeDistribution::Weibull {
            scale: 1.0,
            shape: 0.5,
        },
        SizeDistribution::Weibull {
            scale: 2.5,
            shape: 1.0,
        },
        SizeDistribution::Weibull {
            scale: 0.3,
            shape: 2.0,
        },
        SizeDistribution::Weibull {
            scale: 4.2,
            shape: 5.0,
        },
    ];
    let us = [0.0, 1e-9, 1e-4, 0.05, 0.25, 0.5, 0.75, 0.95, 0.999_9];
    for dist in cases {
        for &u in &us {
            let x = dist.inverse_cdf(u).unwrap();
            let u2 = dist.cdf(x).unwrap();
            assert!((u2 - u).abs() < 1e-12, "u={u}, u2={u2}, x={x}");
        }
        assert_eq!(dist.cdf(-1.0).unwrap(), 0.0);
        assert_eq!(dist.pdf(-1.0).unwrap(), 0.0);
    }
}

#[test]
fn power_law_cdf_inverse_round_trip_general() {
    let cases = [
        SizeDistribution::PowerLaw {
            min: 0.01,
            max: 10.0,
            exponent: -2.5,
        },
        SizeDistribution::PowerLaw {
            min: 0.5,
            max: 3.5,
            exponent: 0.0,
        },
        SizeDistribution::PowerLaw {
            min: 0.2,
            max: 5.0,
            exponent: 1.8,
        },
        SizeDistribution::PowerLaw {
            min: 1.0,
            max: 100.0,
            exponent: -0.3,
        },
    ];
    let us = [0.0, 1e-8, 0.01, 0.1, 0.37, 0.5, 0.83, 0.999, 1.0];
    for dist in cases {
        for &u in &us {
            let x = dist.inverse_cdf(u).unwrap();
            let u2 = dist.cdf(x).unwrap();
            assert!(
                (u2 - u).abs() < 1e-12,
                "dist={dist:?}, u={u}, u2={u2}, x={x}"
            );
        }
    }
}

#[test]
fn power_law_cdf_inverse_round_trip_log_case() {
    let dists = [
        SizeDistribution::PowerLaw {
            min: 0.05,
            max: 50.0,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: 0.05,
            max: 50.0,
            exponent: -1.0 + 1e-13,
        },
    ];
    let us = [0.0, 1e-6, 0.05, 0.25, 0.5, 0.75, 0.95, 1.0];
    for dist in dists {
        assert!((dist.inverse_cdf(0.0).unwrap() - 0.05).abs() < 1e-14);
        assert!((dist.inverse_cdf(1.0).unwrap() - 50.0).abs() < 1e-12);
        for &u in &us {
            let x = dist.inverse_cdf(u).unwrap();
            let u2 = dist.cdf(x).unwrap();
            assert!((u2 - u).abs() < 1e-12, "u={u}, u2={u2}, x={x}");
        }
    }
}

#[test]
fn grady_kipp_cdf_inverse_round_trip() {
    let dist = SizeDistribution::GradyKipp {
        energy_density: 1_000.0,
        fracture_toughness: 1.5e6,
        density: 2_500.0,
        sound_speed: 5_000.0,
    };
    for &u in &[0.0, 1e-6, 0.1, 0.5, 0.9, 0.999] {
        let x = dist.inverse_cdf(u).unwrap();
        let u2 = dist.cdf(x).unwrap();
        assert!((u2 - u).abs() < 1e-12);
    }
}

#[test]
fn weibull_sample_mean_matches_gamma_analytic() {
    let cases = [
        (1.5, 2.5, 0xCAFE_BABE_1234_5678),
        (0.75, 1.5, 0xDEAD_BEEF_0000_0001),
    ];
    let n = 200_000;
    for (scale, shape, seed) in cases {
        let dist = SizeDistribution::Weibull { scale, shape };
        let expected_mean = scale * lanczos_gamma(1.0 + 1.0 / shape);
        assert!(rel_err(dist.mean().unwrap(), expected_mean) < 1e-14);

        let mut sampler = FragmentSampler::new(dist, seed).unwrap();
        let sum: f64 = (0..n).map(|_| sampler.sample()).sum();
        let sample_mean = sum / n as f64;
        assert!(
            rel_err(sample_mean, expected_mean) < 0.01,
            "scale={scale} shape={shape}: sample_mean={sample_mean} vs analytic={expected_mean}"
        );
    }
}

#[test]
fn weibull_sample_variance_matches_gamma_analytic() {
    let dist = SizeDistribution::Weibull {
        scale: 2.0,
        shape: 2.2,
    };
    let analytic_mean = dist.mean().unwrap();
    let analytic_var = dist.variance().unwrap();
    let expected_var =
        4.0 * (lanczos_gamma(1.0 + 2.0 / 2.2) - lanczos_gamma(1.0 + 1.0 / 2.2).powi(2));
    assert!(rel_err(analytic_var, expected_var) < 1e-13);

    let n = 200_000;
    let mut sampler = FragmentSampler::new(dist, 42).unwrap();
    let mut m2 = 0.0;
    for _ in 0..n {
        let d = sampler.sample() - analytic_mean;
        m2 += d * d;
    }
    let sample_var = m2 / n as f64;
    assert!(
        rel_err(sample_var, analytic_var) < 0.02,
        "sample_var={sample_var} vs analytic_var={analytic_var}"
    );
}

#[test]
fn power_law_bounds_respected() {
    let configs = [
        (0.01, 2.5, -2.5),
        (0.1, 10.0, -1.0),
        (0.5, 4.0, 0.0),
        (1.0, 3.0, 2.5),
    ];
    for (idx, (min, max, exponent)) in configs.into_iter().enumerate() {
        let dist = SizeDistribution::PowerLaw { min, max, exponent };
        let mut sampler = FragmentSampler::new(dist, 100 + idx as u64).unwrap();
        for _ in 0..20_000 {
            let x = sampler.sample();
            assert!(x.is_finite());
            assert!(x >= min && x <= max, "sample {x} outside [{min}, {max}]");
        }
    }
}

#[test]
fn power_law_neg_one_analytic_and_sample_mean() {
    let a = 0.2_f64;
    let b = 20.0_f64;
    let dist = SizeDistribution::PowerLaw {
        min: a,
        max: b,
        exponent: -1.0,
    };
    let expected_mean = (b - a) / (b / a).ln();
    let expected_m2 = (b * b - a * a) / (2.0 * (b / a).ln());
    let expected_var = expected_m2 - expected_mean * expected_mean;

    assert!(rel_err(dist.mean().unwrap(), expected_mean) < 1e-13);
    assert!(rel_err(dist.variance().unwrap(), expected_var) < 1e-13);
    assert!(rel_err(dist.pdf(2.0).unwrap(), 1.0 / (2.0 * (b / a).ln())) < 1e-13);
    assert!(rel_err(dist.cdf(2.0).unwrap(), (2.0 / a).ln() / (b / a).ln()) < 1e-13);

    let n = 200_000;
    let mut sampler = FragmentSampler::new(dist, 0x1234_5678).unwrap();
    let sample_mean: f64 = (0..n).map(|_| sampler.sample()).sum::<f64>() / n as f64;
    assert!(
        rel_err(sample_mean, expected_mean) < 0.01,
        "sample_mean={sample_mean} vs expected_mean={expected_mean}"
    );
}

#[test]
fn power_law_general_exponent_sample_mean_and_variance() {
    // Uniform case: exponent = 0
    let udist = SizeDistribution::PowerLaw {
        min: 1.0,
        max: 5.0,
        exponent: 0.0,
    };
    assert!(rel_err(udist.mean().unwrap(), 3.0) < 1e-13);
    assert!(rel_err(udist.variance().unwrap(), 16.0 / 12.0) < 1e-13);

    // Negative steep exponent: -2.5 on [0.5, 8.0]
    let pdist = SizeDistribution::PowerLaw {
        min: 0.5,
        max: 8.0,
        exponent: -2.5,
    };
    let analytic_mean = pdist.mean().unwrap();
    let analytic_var = pdist.variance().unwrap();
    let mut sampler = FragmentSampler::new(pdist, 999).unwrap();
    let n = 200_000;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    for _ in 0..n {
        let x = sampler.sample();
        sum += x;
        sum_sq += x * x;
    }
    let sample_mean = sum / n as f64;
    let sample_var = sum_sq / n as f64 - sample_mean * sample_mean;
    assert!(rel_err(sample_mean, analytic_mean) < 0.01);
    assert!(rel_err(sample_var, analytic_var) < 0.02);
}

#[test]
fn power_law_extreme_exponent_no_overflow() {
    let dist = SizeDistribution::PowerLaw {
        min: 1.0,
        max: 100.0,
        exponent: 200.0,
    };
    for &u in &[0.0, 0.01, 0.5, 0.99, 1.0] {
        let x = dist.inverse_cdf(u).unwrap();
        assert!(x.is_finite() && (1.0..=100.0).contains(&x));
    }
    let c = dist.cdf(99.5).unwrap();
    let x = dist.inverse_cdf(c).unwrap();
    assert!(rel_err(x, 99.5) < 1e-11);
    assert!(dist.pdf(100.0).unwrap().is_finite());
    assert!(dist.mean().unwrap().is_finite());

    let neg = SizeDistribution::PowerLaw {
        min: 1.0,
        max: 100.0,
        exponent: -200.0,
    };
    let x_neg = neg.inverse_cdf(0.5).unwrap();
    assert!(x_neg.is_finite() && (1.0..=100.0).contains(&x_neg));
    assert!((neg.cdf(x_neg).unwrap() - 0.5).abs() < 1e-12);
}

#[test]
fn grady_kipp_characteristic_size_closed_form() {
    let eps_dot = 2_500.0;
    let k_ic = 1.2e6;
    let rho = 2_400.0;
    let c = 4_800.0;
    let dist = SizeDistribution::GradyKipp {
        energy_density: eps_dot,
        fracture_toughness: k_ic,
        density: rho,
        sound_speed: c,
    };
    let expected = (24.0_f64.sqrt() * k_ic / (rho * c * eps_dot)).powf(2.0 / 3.0);
    assert!(rel_err(dist.characteristic_size().unwrap(), expected) < 1e-14);
    assert!(rel_err(dist.mean().unwrap(), expected) < 1e-14);
    assert!(rel_err(dist.variance().unwrap(), expected * expected) < 1e-14);
}

#[test]
fn grady_kipp_doubling_strain_rate_scales_by_two_pow_neg_two_thirds() {
    let base = SizeDistribution::GradyKipp {
        energy_density: 1_000.0,
        fracture_toughness: 1.5e6,
        density: 2_500.0,
        sound_speed: 5_000.0,
    };
    let doubled = SizeDistribution::GradyKipp {
        energy_density: 2_000.0,
        fracture_toughness: 1.5e6,
        density: 2_500.0,
        sound_speed: 5_000.0,
    };
    let s1 = base.characteristic_size().unwrap();
    let s2 = doubled.characteristic_size().unwrap();
    let expected_ratio = 2.0_f64.powf(-2.0 / 3.0);
    assert!(rel_err(s2 / s1, expected_ratio) < 1e-14);
}

#[test]
fn grady_kipp_matches_weibull_shape_one() {
    let gk = SizeDistribution::GradyKipp {
        energy_density: 500.0,
        fracture_toughness: 1.0e6,
        density: 2_600.0,
        sound_speed: 5_200.0,
    };
    let s = gk.characteristic_size().unwrap();
    let wb = SizeDistribution::Weibull {
        scale: s,
        shape: 1.0,
    };
    assert_eq!(gk.mean().unwrap().to_bits(), wb.mean().unwrap().to_bits());
    assert!(rel_err(gk.variance().unwrap(), wb.variance().unwrap()) < 1e-14);
    assert_eq!(gk.cdf(s).unwrap().to_bits(), wb.cdf(s).unwrap().to_bits());
    assert_eq!(gk.pdf(s).unwrap().to_bits(), wb.pdf(s).unwrap().to_bits());

    let mut s_gk = FragmentSampler::new(gk, 777).unwrap();
    let mut s_wb = FragmentSampler::new(wb, 777).unwrap();
    for _ in 0..1000 {
        assert_eq!(s_gk.sample().to_bits(), s_wb.sample().to_bits());
    }
}

#[test]
fn pdf_matches_cdf_derivative() {
    let cases = [
        (
            SizeDistribution::Weibull {
                scale: 1.5,
                shape: 2.3,
            },
            1.2,
        ),
        (
            SizeDistribution::PowerLaw {
                min: 0.2,
                max: 5.0,
                exponent: -2.2,
            },
            1.1,
        ),
        (
            SizeDistribution::PowerLaw {
                min: 0.2,
                max: 5.0,
                exponent: -1.0,
            },
            1.5,
        ),
        (
            SizeDistribution::GradyKipp {
                energy_density: 800.0,
                fracture_toughness: 1.0e6,
                density: 2_500.0,
                sound_speed: 5_000.0,
            },
            0.05,
        ),
    ];
    let h = 1e-6;
    for (dist, x) in cases {
        let fd = (dist.cdf(x + h).unwrap() - dist.cdf(x - h).unwrap()) / (2.0 * h);
        let pdf = dist.pdf(x).unwrap();
        assert!(
            rel_err(pdf, fd) < 1e-6,
            "dist={dist:?}, x={x}: pdf={pdf} vs fd={fd}"
        );
    }
}

#[test]
fn mass_budget_sum_exactness_weibull() {
    let dist = SizeDistribution::Weibull {
        scale: 0.25,
        shape: 2.0,
    };
    let budget = 100.0;
    let shape_factor = std::f64::consts::FRAC_PI_6;
    let mut sampler = FragmentSampler::new(dist, 2026).unwrap();
    let frags = sampler.sample_mass_budget(budget, shape_factor).unwrap();
    assert!(frags.len() > 10);
    assert!(frags.len() <= MAX_FRAGMENTS);
    assert!(frags.iter().all(|&v| v.is_finite() && v > 0.0));
    let sum: f64 = frags.iter().sum();
    assert!(
        rel_err(sum, budget) < 1e-12,
        "sum={sum}, budget={budget}, rel_err={}",
        rel_err(sum, budget)
    );
}

#[test]
fn mass_budget_sum_exactness_power_law_and_grady_kipp() {
    let pl = SizeDistribution::PowerLaw {
        min: 0.1,
        max: 1.0,
        exponent: -1.0,
    };
    let mut s_pl = FragmentSampler::new(pl, 55).unwrap();
    let f_pl = s_pl.sample_mass_budget(25.0, 1.0).unwrap();
    let sum_pl: f64 = f_pl.iter().sum();
    assert!(rel_err(sum_pl, 25.0) < 1e-12);
    assert!(f_pl.iter().all(|&v| v > 0.0 && v <= 1.0));

    let gk = SizeDistribution::GradyKipp {
        energy_density: 1_000.0,
        fracture_toughness: 1.5e6,
        density: 2_500.0,
        sound_speed: 5_000.0,
    };
    let mut s_gk = FragmentSampler::new(gk, 56).unwrap();
    let f_gk = s_gk
        .sample_mass_budget(0.05, 4.0 * std::f64::consts::PI / 3.0)
        .unwrap();
    let sum_gk: f64 = f_gk.iter().sum();
    assert!(rel_err(sum_gk, 0.05) < 1e-12);
}

#[test]
fn mass_budget_single_fragment_trimmed_to_budget() {
    let dist = SizeDistribution::PowerLaw {
        min: 2.0,
        max: 4.0,
        exponent: -1.0,
    };
    let mut sampler = FragmentSampler::new(dist, 7).unwrap();
    let frags = sampler.sample_mass_budget(0.5, 1.0).unwrap();
    assert_eq!(frags.len(), 1);
    assert_eq!(frags[0], 0.5);
}

#[test]
fn mass_budget_fragment_count_cap_exceeded() {
    let dist = SizeDistribution::PowerLaw {
        min: 0.01,
        max: 0.02,
        exponent: -1.0,
    };
    let mut sampler = FragmentSampler::new(dist, 123).unwrap();
    let err = sampler.sample_mass_budget(1.0e6, 1.0).unwrap_err();
    assert_eq!(err, DistError::FragmentCountExceeded { cap: MAX_FRAGMENTS });
}

#[test]
fn determinism_same_seed_identical_samples() {
    let dist = SizeDistribution::Weibull {
        scale: 0.8,
        shape: 1.7,
    };
    let mut a = FragmentSampler::new(dist, 0xABCD_EF01_2345_6789).unwrap();
    let mut b = FragmentSampler::new(dist, 0xABCD_EF01_2345_6789).unwrap();
    let sa = a.sample_n(500);
    let sb = b.sample_n(500);
    for (xa, xb) in sa.iter().zip(sb.iter()) {
        assert_eq!(xa.to_bits(), xb.to_bits());
    }

    let ba = a.sample_mass_budget(50.0, 1.0).unwrap();
    let bb = b.sample_mass_budget(50.0, 1.0).unwrap();
    assert_eq!(ba.len(), bb.len());
    for (va, vb) in ba.iter().zip(bb.iter()) {
        assert_eq!(va.to_bits(), vb.to_bits());
    }
}

#[test]
fn different_seeds_produce_different_samples() {
    let dist = SizeDistribution::Weibull {
        scale: 1.0,
        shape: 2.0,
    };
    let mut a = FragmentSampler::new(dist, 1).unwrap();
    let mut b = FragmentSampler::new(dist, 2).unwrap();
    let sa = a.sample_n(32);
    let sb = b.sample_n(32);
    assert!(
        sa.iter()
            .zip(sb.iter())
            .any(|(x, y)| x.to_bits() != y.to_bits())
    );
}

#[test]
fn splitmix64_open_01_strictly_inside_open_interval() {
    let mut rng = SplitMix64::new(0);
    let n = 100_000;
    let mut sum = 0.0;
    for _ in 0..n {
        let u = rng.next_open_01();
        assert!(u.is_finite() && u > 0.0 && u < 1.0, "u={u} not in (0, 1)");
        sum += u;
    }
    let mean = sum / n as f64;
    assert!((mean - 0.5).abs() < 0.005, "mean={mean}");
}

#[test]
fn invalid_params_rejected() {
    let bad_dists = [
        SizeDistribution::Weibull {
            scale: 0.0,
            shape: 1.0,
        },
        SizeDistribution::Weibull {
            scale: -1.0,
            shape: 1.0,
        },
        SizeDistribution::Weibull {
            scale: f64::NAN,
            shape: 1.0,
        },
        SizeDistribution::Weibull {
            scale: f64::INFINITY,
            shape: 1.0,
        },
        SizeDistribution::Weibull {
            scale: 1.0,
            shape: 0.0,
        },
        SizeDistribution::Weibull {
            scale: 1.0,
            shape: -2.0,
        },
        SizeDistribution::Weibull {
            scale: 1.0,
            shape: f64::NAN,
        },
        SizeDistribution::PowerLaw {
            min: 0.0,
            max: 1.0,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: -1.0,
            max: 1.0,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: 2.0,
            max: 2.0,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: 3.0,
            max: 2.0,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: 1.0,
            max: f64::INFINITY,
            exponent: -1.0,
        },
        SizeDistribution::PowerLaw {
            min: 1.0,
            max: 2.0,
            exponent: f64::NAN,
        },
        SizeDistribution::PowerLaw {
            min: 1.0,
            max: 2.0,
            exponent: f64::NEG_INFINITY,
        },
        SizeDistribution::GradyKipp {
            energy_density: 0.0,
            fracture_toughness: 1.0,
            density: 1.0,
            sound_speed: 1.0,
        },
        SizeDistribution::GradyKipp {
            energy_density: 1.0,
            fracture_toughness: -1.0,
            density: 1.0,
            sound_speed: 1.0,
        },
        SizeDistribution::GradyKipp {
            energy_density: 1.0,
            fracture_toughness: 1.0,
            density: f64::NAN,
            sound_speed: 1.0,
        },
        SizeDistribution::GradyKipp {
            energy_density: 1.0,
            fracture_toughness: 1.0,
            density: 1.0,
            sound_speed: f64::INFINITY,
        },
    ];
    for d in bad_dists {
        assert!(d.validate().is_err(), "expected error for {d:?}");
        assert!(FragmentSampler::new(d, 0).is_err());
        assert!(d.mean().is_err());
        assert!(d.variance().is_err());
        assert!(d.cdf(1.0).is_err());
        assert!(d.pdf(1.0).is_err());
        assert!(d.inverse_cdf(0.5).is_err());
    }
}

#[test]
fn invalid_budget_and_domain_inputs_rejected() {
    let wb = SizeDistribution::Weibull {
        scale: 1.0,
        shape: 2.0,
    };
    let mut sampler = FragmentSampler::new(wb, 10).unwrap();
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(sampler.sample_mass_budget(bad, 1.0).is_err());
        assert!(sampler.sample_mass_budget(1.0, bad).is_err());
    }

    assert!(wb.cdf(f64::NAN).is_err());
    assert!(wb.cdf(f64::INFINITY).is_err());
    assert!(wb.pdf(f64::NAN).is_err());
    assert!(wb.inverse_cdf(-0.01).is_err());
    assert!(wb.inverse_cdf(1.0).is_err());
    assert!(wb.inverse_cdf(f64::NAN).is_err());

    let pl = SizeDistribution::PowerLaw {
        min: 1.0,
        max: 2.0,
        exponent: -1.5,
    };
    assert!(pl.inverse_cdf(-1e-6).is_err());
    assert!(pl.inverse_cdf(1.0 + 1e-6).is_err());

    // Mutating pub field to invalid state fails closed without panic.
    sampler.dist = SizeDistribution::Weibull {
        scale: f64::NAN,
        shape: 1.0,
    };
    assert!(sampler.sample().is_nan());
    assert!(sampler.sample_mass_budget(1.0, 1.0).is_err());
}

#[test]
fn display_messages_non_empty() {
    let errs = [
        DistError::InvalidParameter("scale"),
        DistError::InvalidBounds,
        DistError::InvalidBudget("total_volume"),
        DistError::NumericalOverflow("test"),
        DistError::FragmentCountExceeded { cap: MAX_FRAGMENTS },
        DistError::DomainError("u out of range"),
    ];
    for e in errs {
        let msg = e.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &e;
    }
}
