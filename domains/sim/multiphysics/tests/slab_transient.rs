//! Tests for the exact plane-wall transient conduction series.

use multiphysics::slab_transient::{
    SlabError, SlabParams, biot, eigenvalues, energy_fraction, fourier, theta_star,
};
use std::f64::consts::PI;

const TERMS: usize = 200;

/// Slab with `L = 1`, `k = 1`, `α = 1`, so `Bi = h` and `Fo = t`.
fn unit_slab(bi: f64) -> SlabParams {
    SlabParams {
        half_thickness_m: 1.0,
        conductivity: 1.0,
        diffusivity: 1.0,
        h_conv: bi,
    }
}

fn steel_plate() -> SlabParams {
    SlabParams {
        half_thickness_m: 0.02,
        conductivity: 40.0,
        diffusivity: 1.1e-5,
        h_conv: 500.0,
    }
}

/// Scaled characteristic residual `(ζ sin ζ - Bi cos ζ) / (ζ + Bi)`.
fn residual(z: f64, bi: f64) -> f64 {
    (z * z.sin() - bi * z.cos()) / (z + bi)
}

fn coeff(z: f64) -> f64 {
    4.0 * z.sin() / (2.0 * z + (2.0 * z).sin())
}

#[test]
fn biot_and_fourier_numbers() {
    let p = steel_plate();
    let bi = biot(&p).unwrap();
    assert!((bi - 500.0 * 0.02 / 40.0).abs() < 1e-15);
    let fo = fourier(&p, 60.0).unwrap();
    assert!((fo - 1.1e-5 * 60.0 / (0.02 * 0.02)).abs() < 1e-12);
    assert_eq!(fourier(&p, 0.0).unwrap(), 0.0);
}

#[test]
fn zeta1_matches_incropera_table() {
    // Incropera, Table 5.1 (plane wall).
    let table = [
        (0.01, 0.0998),
        (0.1, 0.3111),
        (1.0, 0.8603),
        (10.0, 1.4289),
        (100.0, 1.5552),
    ];
    for (bi, expected) in table {
        let z = eigenvalues(bi, 1).unwrap()[0];
        assert!(
            (z - expected).abs() < 1e-4,
            "Bi={bi}: zeta1={z}, table {expected}"
        );
    }
}

#[test]
fn eigenvalues_solve_characteristic_equation() {
    for bi in [1e-6, 0.01, 0.5, 1.0, 7.3, 100.0, 1e4] {
        let zs = eigenvalues(bi, 50).unwrap();
        for (k, &z) in zs.iter().enumerate() {
            let lo = k as f64 * PI;
            assert!(z > lo && z < lo + PI / 2.0, "Bi={bi} root {k} = {z}");
            assert!(residual(z, bi).abs() < 1e-12, "Bi={bi} root {k} residual");
        }
    }
}

#[test]
fn eigenvalues_strictly_increasing() {
    for bi in [1e-4, 0.3, 3.0, 300.0] {
        let zs = eigenvalues(bi, 100).unwrap();
        assert_eq!(zs.len(), 100);
        for w in zs.windows(2) {
            assert!(w[1] > w[0], "Bi={bi}: {} !> {}", w[1], w[0]);
        }
    }
}

#[test]
fn large_biot_approaches_half_odd_multiples_of_pi() {
    let zs = eigenvalues(1e9, 10).unwrap();
    for (k, &z) in zs.iter().enumerate() {
        let n = (k + 1) as f64;
        let limit = (2.0 * n - 1.0) * PI / 2.0;
        assert!((z - limit).abs() < 1e-7, "root {n}: {z} vs {limit}");
    }
}

#[test]
fn small_biot_first_root_is_sqrt_biot() {
    for bi in [1e-8, 1e-6, 1e-4] {
        let z = eigenvalues(bi, 1).unwrap()[0];
        // ζ tan ζ ≈ ζ² (1 + ζ²/3) ⇒ ζ1 ≈ √Bi (1 - Bi/6).
        assert!(((z - bi.sqrt()) / bi.sqrt()).abs() < bi, "Bi={bi}: {z}");
    }
}

#[test]
fn small_biot_higher_roots_approach_multiples_of_pi() {
    let zs = eigenvalues(1e-8, 5).unwrap();
    for (k, &z) in zs.iter().enumerate().skip(1) {
        assert!((z - k as f64 * PI).abs() < 1e-7, "root {k}: {z}");
    }
}

#[test]
fn theta_star_is_one_at_time_zero() {
    let p = steel_plate();
    for x in [0.0, 0.25, 0.5, 1.0] {
        assert_eq!(theta_star(&p, x, 0.0, 1).unwrap(), 1.0);
        assert_eq!(theta_star(&p, x, 0.0, TERMS).unwrap(), 1.0);
    }
}

#[test]
fn energy_fraction_is_zero_at_time_zero() {
    assert_eq!(energy_fraction(&steel_plate(), 0.0, TERMS).unwrap(), 0.0);
    assert_eq!(energy_fraction(&unit_slab(5.0), 0.0, 1).unwrap(), 0.0);
}

#[test]
fn one_term_matches_series_for_fo_above_0_2() {
    for bi in [0.01, 0.1, 1.0, 10.0, 100.0] {
        let p = unit_slab(bi);
        let z1 = eigenvalues(bi, 1).unwrap()[0];
        for fo in [0.21, 0.3, 0.5, 1.0, 2.0, 5.0] {
            // Incropera's criterion: for Fo > 0.2 the one-term centre
            // temperature is within 2 % of the full series.
            let full0 = theta_star(&p, 0.0, fo, TERMS).unwrap();
            let one0 = coeff(z1) * (-z1 * z1 * fo).exp();
            assert!(
                ((one0 - full0) / full0).abs() < 0.02,
                "Bi={bi} Fo={fo} centre: one={one0} full={full0}"
            );
            // Absolute 2e-3 agreement everywhere once the second mode has
            // decayed (at Fo = 0.21, Bi = 10 the surface still differs by
            // 3.2e-3, so this tighter bound is checked from Fo = 0.5).
            for x in [0.0, 0.5, 1.0] {
                let full = theta_star(&p, x, fo, TERMS).unwrap();
                let one = coeff(z1) * (-z1 * z1 * fo).exp() * (z1 * x).cos();
                if fo >= 0.5 {
                    assert!(
                        (one - full).abs() < 2e-3,
                        "Bi={bi} Fo={fo} x={x}: one={one} full={full}"
                    );
                }
            }
        }
    }
}

#[test]
fn one_term_api_call_equals_first_series_term() {
    let p = unit_slab(2.0);
    let z1 = eigenvalues(2.0, 1).unwrap()[0];
    let expected = coeff(z1) * (-z1 * z1 * 0.8).exp() * (z1 * 0.3).cos();
    let got = theta_star(&p, 0.3, 0.8, 1).unwrap();
    assert!((got - expected).abs() < 1e-15);
}

#[test]
fn centre_is_warmer_than_surface() {
    for bi in [0.01, 1.0, 10.0, 100.0] {
        let p = unit_slab(bi);
        for fo in [0.01, 0.05, 0.2, 1.0, 3.0] {
            let centre = theta_star(&p, 0.0, fo, TERMS).unwrap();
            let mid = theta_star(&p, 0.5, fo, TERMS).unwrap();
            let surface = theta_star(&p, 1.0, fo, TERMS).unwrap();
            assert!(centre >= mid && mid >= surface, "Bi={bi} Fo={fo}");
        }
    }
}

#[test]
fn theta_star_is_bounded() {
    for bi in [0.001, 0.1, 1.0, 50.0] {
        let p = unit_slab(bi);
        for fo in [1e-3, 0.01, 0.1, 1.0, 10.0] {
            for i in 0..=10 {
                let x = f64::from(i) / 10.0;
                let th = theta_star(&p, x, fo, TERMS).unwrap();
                assert!(
                    (-1e-9..=1.0 + 1e-9).contains(&th),
                    "Bi={bi} Fo={fo} x={x}: {th}"
                );
            }
        }
    }
}

#[test]
fn theta_star_monotone_in_time() {
    for bi in [0.05, 1.0, 20.0] {
        let p = unit_slab(bi);
        for x in [0.0, 0.5, 0.9, 1.0] {
            let mut prev = theta_star(&p, x, 0.0, TERMS).unwrap();
            for i in 1..=60 {
                let fo = 0.005 * f64::from(i) * f64::from(i);
                let th = theta_star(&p, x, fo, TERMS).unwrap();
                assert!(th <= prev + 1e-12, "Bi={bi} x={x} Fo={fo}: {th} > {prev}");
                prev = th;
            }
        }
    }
}

#[test]
fn energy_fraction_monotone_and_bounded() {
    for bi in [0.05, 1.0, 20.0] {
        let p = unit_slab(bi);
        let mut prev = 0.0;
        for i in 1..=60 {
            let fo = 0.005 * f64::from(i) * f64::from(i);
            let q = energy_fraction(&p, fo, TERMS).unwrap();
            assert!((0.0..=1.0).contains(&q));
            assert!(q >= prev - 1e-12, "Bi={bi} Fo={fo}: {q} < {prev}");
            prev = q;
        }
    }
}

#[test]
fn energy_fraction_approaches_one_at_long_times() {
    let p = unit_slab(1.0);
    let q = energy_fraction(&p, 50.0, TERMS).unwrap();
    assert!(q > 1.0 - 1e-12, "{q}");
    let early = energy_fraction(&p, 1e-4, TERMS).unwrap();
    assert!(early < 0.01, "{early}");
}

#[test]
fn energy_fraction_matches_mean_temperature() {
    // Q/Q0 = 1 - mean θ* over the half-slab; integrate θ* by Simpson's rule.
    let p = unit_slab(3.0);
    for fo in [0.05, 0.3, 1.0] {
        let n = 200;
        let h = 1.0 / n as f64;
        let mut s = 0.0;
        for i in 0..=n {
            let w = if i == 0 || i == n {
                1.0
            } else if i % 2 == 1 {
                4.0
            } else {
                2.0
            };
            s += w * theta_star(&p, i as f64 * h, fo, TERMS).unwrap();
        }
        let mean = s * h / 3.0;
        let q = energy_fraction(&p, fo, TERMS).unwrap();
        assert!(
            (q - (1.0 - mean)).abs() < 1e-8,
            "Fo={fo}: {q} vs {}",
            1.0 - mean
        );
    }
}

#[test]
fn lumped_capacitance_limit_for_tiny_biot() {
    let bi = 0.001;
    let p = unit_slab(bi);
    for fo in [1.0, 10.0, 100.0, 500.0, 1000.0, 3000.0] {
        let lumped = (-bi * fo).exp();
        for x in [0.0, 1.0] {
            let th = theta_star(&p, x, fo, TERMS).unwrap();
            assert!(
                (th - lumped).abs() < 1e-3,
                "Fo={fo} x={x}: {th} vs {lumped}"
            );
        }
        let q = energy_fraction(&p, fo, TERMS).unwrap();
        assert!((q - (1.0 - lumped)).abs() < 1e-3, "Fo={fo}: Q {q}");
    }
}

#[test]
fn series_converges_as_terms_grow() {
    let p = unit_slab(5.0);
    let fo = 0.01;
    let reference = theta_star(&p, 0.9, fo, 2000).unwrap();
    let mut prev_err = f64::INFINITY;
    for terms in [2, 4, 8, 16, 32] {
        let err = (theta_star(&p, 0.9, fo, terms).unwrap() - reference).abs();
        assert!(err <= prev_err, "terms={terms}: {err} > {prev_err}");
        prev_err = err;
    }
    assert!(prev_err < 1e-12, "32-term error {prev_err}");
    let q_ref = energy_fraction(&p, fo, 2000).unwrap();
    let q32 = energy_fraction(&p, fo, 32).unwrap();
    assert!((q32 - q_ref).abs() < 1e-10);
}

#[test]
fn results_are_bitwise_deterministic() {
    let p = steel_plate();
    let a = theta_star(&p, 0.37, 45.0, TERMS).unwrap();
    let b = theta_star(&p.clone(), 0.37, 45.0, TERMS).unwrap();
    assert_eq!(a.to_bits(), b.to_bits());
    let qa = energy_fraction(&p, 45.0, TERMS).unwrap();
    let qb = energy_fraction(&p, 45.0, TERMS).unwrap();
    assert_eq!(qa.to_bits(), qb.to_bits());
    let za = eigenvalues(1.7, 30).unwrap();
    let zb = eigenvalues(1.7, 30).unwrap();
    assert!(za.iter().zip(&zb).all(|(x, y)| x.to_bits() == y.to_bits()));
}

#[test]
fn physical_units_scale_through_biot_and_fourier() {
    // Same Bi and Fo in different units must give the same θ*.
    let p = steel_plate();
    let bi = biot(&p).unwrap();
    let t = 120.0;
    let fo = fourier(&p, t).unwrap();
    let a = theta_star(&p, 0.4, t, TERMS).unwrap();
    let b = theta_star(&unit_slab(bi), 0.4, fo, TERMS).unwrap();
    assert!((a - b).abs() < 1e-12);
}

#[test]
fn error_non_finite_inputs() {
    let mut p = steel_plate();
    p.conductivity = f64::NAN;
    assert_eq!(biot(&p), Err(SlabError::NonFinite("conductivity")));
    let mut p = steel_plate();
    p.h_conv = f64::INFINITY;
    assert_eq!(
        theta_star(&p, 0.0, 1.0, 5),
        Err(SlabError::NonFinite("h_conv"))
    );
    let p = steel_plate();
    assert_eq!(fourier(&p, f64::NAN), Err(SlabError::NonFinite("time")));
    assert_eq!(
        energy_fraction(&p, f64::INFINITY, 5),
        Err(SlabError::NonFinite("time"))
    );
    assert_eq!(
        theta_star(&p, f64::NAN, 1.0, 5),
        Err(SlabError::NonFinite("x_over_l"))
    );
    assert_eq!(eigenvalues(f64::NAN, 3), Err(SlabError::NonFinite("biot")));
    assert_eq!(
        eigenvalues(f64::INFINITY, 3),
        Err(SlabError::NonFinite("biot"))
    );
}

#[test]
fn error_non_positive_inputs() {
    type Mutator = fn(&mut SlabParams);
    let fields: [(Mutator, &str); 4] = [
        (|p| p.half_thickness_m = 0.0, "half_thickness_m"),
        (|p| p.conductivity = -1.0, "conductivity"),
        (|p| p.diffusivity = 0.0, "diffusivity"),
        (|p| p.h_conv = -5.0, "h_conv"),
    ];
    for (mutate, name) in fields {
        let mut p = steel_plate();
        mutate(&mut p);
        assert_eq!(biot(&p), Err(SlabError::NonPositive(name)));
        assert_eq!(
            theta_star(&p, 0.5, 1.0, 3),
            Err(SlabError::NonPositive(name))
        );
        assert_eq!(
            energy_fraction(&p, 1.0, 3),
            Err(SlabError::NonPositive(name))
        );
    }
    let p = steel_plate();
    assert_eq!(fourier(&p, -1.0), Err(SlabError::NonPositive("time")));
    assert_eq!(
        theta_star(&p, 0.5, -1e-9, 3),
        Err(SlabError::NonPositive("time"))
    );
    assert_eq!(eigenvalues(0.0, 3), Err(SlabError::NonPositive("biot")));
    assert_eq!(eigenvalues(-2.0, 3), Err(SlabError::NonPositive("biot")));
}

#[test]
fn error_bad_position() {
    let p = steel_plate();
    for x in [-1e-12, -1.0, 1.0 + 1e-12, 2.0] {
        assert_eq!(theta_star(&p, x, 10.0, 5), Err(SlabError::BadPosition));
        assert_eq!(theta_star(&p, x, 0.0, 5), Err(SlabError::BadPosition));
    }
    assert!(theta_star(&p, f64::NEG_INFINITY, 1.0, 5).is_err());
}

#[test]
fn error_terms_zero() {
    let p = steel_plate();
    assert_eq!(eigenvalues(1.0, 0), Err(SlabError::TermsZero));
    assert_eq!(theta_star(&p, 0.5, 10.0, 0), Err(SlabError::TermsZero));
    assert_eq!(theta_star(&p, 0.5, 0.0, 0), Err(SlabError::TermsZero));
    assert_eq!(energy_fraction(&p, 10.0, 0), Err(SlabError::TermsZero));
}

#[test]
fn derived_overflow_is_reported_not_panicked() {
    let p = SlabParams {
        half_thickness_m: 1e300,
        conductivity: 1e-300,
        diffusivity: 1.0,
        h_conv: 1e300,
    };
    assert_eq!(biot(&p), Err(SlabError::NonFinite("biot")));
    let q = SlabParams {
        half_thickness_m: 1e-200,
        conductivity: 1.0,
        diffusivity: 1e200,
        h_conv: 1.0,
    };
    assert_eq!(fourier(&q, 1e200), Err(SlabError::NonFinite("fourier")));
}

#[test]
fn errors_display_and_are_std_errors() {
    let e: Box<dyn std::error::Error> = Box::new(SlabError::BadPosition);
    assert!(e.to_string().contains("[0, 1]"));
    assert!(SlabError::NonFinite("time").to_string().contains("time"));
}

// Regression tests for HR-G2801: the root solver used to stop on an absolute
// scaled residual of 1e-12, which ended the first-root search near ζ ≈ 7e-13
// for tiny Bi (where the residual ≈ ζ) and stopped ~7e-13 short of (k + ½)π
// for huge Bi.

#[test]
fn tiny_biot_first_root_is_sqrt_biot_to_full_precision() {
    for bi in [
        1e-16,
        1e-22,
        1e-24,
        1e-25,
        1e-30,
        1e-50,
        1e-100,
        1e-200,
        1e-300,
        f64::MIN_POSITIVE,
        f64::from_bits(1), // smallest subnormal
    ] {
        let z = eigenvalues(bi, 1).unwrap()[0];
        // ζ1 = √Bi (1 - Bi/6 + O(Bi²)); the correction is below f64 resolution here.
        let expected = bi.sqrt();
        let rel = ((z - expected) / expected).abs();
        assert!(
            rel <= 4.0 * f64::EPSILON,
            "Bi={bi:e}: ζ1={z:e}, √Bi={expected:e}, rel={rel:e}"
        );
    }
}

#[test]
fn tiny_biot_lumped_decay_at_unit_biot_fourier_product() {
    // At Bi·Fo = 1 the exact solution is θ* = C1·exp(-ζ1²/Bi)·cos(ζ1 x*) plus
    // terms of order Bi·exp(-π²/Bi); for Bi ≤ 1e-16 this is e⁻¹ to f64 precision.
    let e_inv = (-1.0f64).exp();
    for bi in [1e-16, 1e-22, 1e-24, 1e-25, 1e-30, 1e-50, 1e-100] {
        let p = unit_slab(bi);
        let t = 1.0 / bi;
        for x in [0.0, 0.5, 1.0] {
            let th = theta_star(&p, x, t, 5).unwrap();
            assert!(
                (th - e_inv).abs() < 1e-12,
                "Bi={bi:e}, x*={x}: θ*={th}, want {e_inv}"
            );
        }
        let q = energy_fraction(&p, t, 5).unwrap();
        assert!(
            (q - (1.0 - e_inv)).abs() < 1e-12,
            "Bi={bi:e}: Q/Q0={q}, want {}",
            1.0 - e_inv
        );
    }
}

#[test]
fn huge_biot_roots_resolve_to_ulps_of_half_odd_multiples_of_pi() {
    for bi in [1e15, 1e16, 1e18, 1e20, 1e50, 1e300] {
        let zs = eigenvalues(bi, 11).unwrap();
        for (k, &z) in zs.iter().enumerate() {
            let limit = (k as f64 + 0.5) * PI;
            // ζ tan ζ = Bi with ζ = limit - δ gives δ ≈ limit / Bi.
            let expected = limit - limit / bi;
            let err = (z - expected).abs();
            assert!(
                err <= 4.0 * f64::EPSILON * limit,
                "Bi={bi:e}, k={k}: ζ={z}, want {expected}, err={err:e}"
            );
        }
    }
}

#[test]
fn huge_biot_surface_temperature_is_at_fluid_temperature() {
    // For Bi → ∞ the surface sits at T_inf: θ*(1, Fo) = O(1/Bi).
    for bi in [1e15, 1e16, 1e20, 1e50] {
        let th = theta_star(&unit_slab(bi), 1.0, 0.5, TERMS).unwrap();
        assert!(th < 1e-14, "Bi={bi:e}: surface θ*={th:e}");
    }
}
