use std::f64::consts::PI;

use assemblies_drawings::spur_gear::{GearError, GearPair, SpurGear};

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected}, got {actual} (diff {:.3e} > tol {tol:.3e})",
        (actual - expected).abs()
    );
}

#[test]
fn standard_m2_z20_diameters() {
    let g = SpurGear::standard(2.0, 20).expect("valid standard gear");
    assert_close(g.pitch_diameter(), 40.0, 1e-12, "pitch_diameter");
    assert_close(g.base_diameter(), 37.5877, 1e-4, "base_diameter");
    assert_close(g.tip_diameter(), 44.0, 1e-12, "tip_diameter");
    assert_close(g.root_diameter(), 35.0, 1e-12, "root_diameter");
    assert_eq!(g.module(), 2.0);
    assert_eq!(g.teeth(), 20);
    assert_eq!(g.pressure_angle_deg(), 20.0);
    assert_eq!(g.addendum_coeff(), 1.0);
    assert_eq!(g.dedendum_coeff(), 1.25);
}

#[test]
fn circular_pitch_is_pi_times_module() {
    for m in [0.5, 1.0, 2.0, 3.5, 8.0] {
        let g = SpurGear::standard(m, 24).expect("valid gear");
        assert_close(g.circular_pitch(), PI * m, 1e-13, "circular_pitch");
    }
}

#[test]
fn base_pitch_matches_circular_pitch_times_cos_alpha() {
    let g = SpurGear::standard(2.0, 20).expect("valid gear");
    let expected = PI * 2.0 * 20.0_f64.to_radians().cos();
    assert_close(g.base_pitch(), expected, 1e-13, "base_pitch");
    assert_close(
        g.base_pitch(),
        g.circular_pitch() * g.pressure_angle_deg().to_radians().cos(),
        1e-13,
        "base_pitch vs circular_pitch",
    );
}

#[test]
fn tooth_thickness_at_pitch_circle_is_half_circular_pitch() {
    let g = SpurGear::standard(2.5, 30).expect("valid gear");
    assert_close(
        g.tooth_thickness_pitch(),
        PI * 2.5 / 2.0,
        1e-13,
        "tooth_thickness_pitch",
    );
    assert_close(
        g.tooth_thickness_pitch(),
        0.5 * g.circular_pitch(),
        1e-13,
        "half circular pitch",
    );
}

#[test]
fn min_teeth_no_undercut_at_20_deg_is_18() {
    let g = SpurGear::standard(2.0, 20).expect("valid gear");
    assert_eq!(g.min_teeth_no_undercut(), 18);
}

#[test]
fn min_teeth_no_undercut_at_14_5_deg_is_32() {
    let g = SpurGear::new(2.0, 32, 14.5, 1.0, 1.25).expect("valid gear");
    assert_eq!(g.min_teeth_no_undercut(), 32);
}

#[test]
fn center_distance_m2_20_40_is_60() {
    let p = SpurGear::standard(2.0, 20).expect("valid pinion");
    let g = SpurGear::standard(2.0, 40).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");
    assert_close(pair.center_distance(), 60.0, 1e-12, "center_distance");
}

#[test]
fn gear_ratio_20_40_is_2() {
    let p = SpurGear::standard(2.0, 20).expect("valid pinion");
    let g = SpurGear::standard(2.0, 40).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");
    assert_close(pair.ratio(), 2.0, 1e-12, "ratio");

    let rev = GearPair::new(g, p).expect("valid reversed pair");
    assert_close(rev.ratio(), 0.5, 1e-12, "reversed ratio");
}

#[test]
fn contact_ratio_m2_20_40_at_20_deg_matches_exact_formula() {
    let p = SpurGear::standard(2.0, 20).expect("valid pinion");
    let g = SpurGear::standard(2.0, 40).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");

    let ra1 = p.tip_diameter() * 0.5;
    let rb1 = p.base_diameter() * 0.5;
    let ra2 = g.tip_diameter() * 0.5;
    let rb2 = g.base_diameter() * 0.5;
    let a = pair.center_distance();
    let alpha = 20.0_f64.to_radians();
    let direct = ((ra1 * ra1 - rb1 * rb1).sqrt() + (ra2 * ra2 - rb2 * rb2).sqrt()
        - a * alpha.sin())
        / (PI * 2.0 * alpha.cos());

    // Exact analytical value for m=2, z1=20, z2=40, alpha=20 deg, ha=1.0 is ~1.635186.
    assert_close(
        pair.contact_ratio(),
        direct,
        1e-12,
        "matches direct formula",
    );
    assert_close(
        pair.contact_ratio(),
        1.635_186,
        1e-6,
        "exact analytical value",
    );
}

#[test]
fn contact_ratio_exceeds_one_for_typical_pairs() {
    let cases = [(18, 18), (18, 36), (20, 40), (24, 72), (30, 60)];
    for (z1, z2) in cases {
        let p = SpurGear::standard(2.0, z1).expect("valid pinion");
        let g = SpurGear::standard(2.0, z2).expect("valid gear");
        let pair = GearPair::new(p, g).expect("valid pair");
        let cr = pair.contact_ratio();
        assert!(
            cr > 1.2 && cr < 2.0,
            "unexpected contact ratio {cr} for {z1}/{z2}"
        );
    }
}

#[test]
fn contact_ratio_grows_with_tooth_count() {
    let counts = [18_u32, 20, 28, 40, 60, 100];
    let mut prev = 0.0;
    for z in counts {
        let p = SpurGear::standard(2.0, z).expect("valid pinion");
        let g = SpurGear::standard(2.0, z).expect("valid gear");
        let cr = GearPair::new(p, g).expect("valid pair").contact_ratio();
        assert!(
            cr > prev,
            "expected contact ratio to increase at z={z}: {cr} <= {prev}"
        );
        prev = cr;
    }
}

#[test]
fn contact_ratio_approaches_rack_limit_for_large_gear() {
    let z1 = 20_u32;
    let alpha = 20.0_f64.to_radians();
    let ha = 1.0_f64;
    let pinion_part = ((f64::from(z1) + 2.0 * ha).powi(2) - (f64::from(z1) * alpha.cos()).powi(2))
        .sqrt()
        - f64::from(z1) * alpha.sin();
    let rack_limit = (pinion_part + 2.0 * ha / alpha.sin()) / (2.0 * PI * alpha.cos());

    let p = SpurGear::standard(2.0, z1).expect("valid pinion");
    let g_small = SpurGear::standard(2.0, 1_000).expect("valid gear");
    let g_large = SpurGear::standard(2.0, 1_000_000).expect("valid gear");

    let cr_small = GearPair::new(p, g_small)
        .expect("valid pair")
        .contact_ratio();
    let cr_large = GearPair::new(p, g_large)
        .expect("valid pair")
        .contact_ratio();

    assert!(cr_small < cr_large);
    assert!(cr_large < rack_limit);
    assert_close(cr_large, rack_limit, 1e-5, "rack limit convergence");
}

#[test]
fn module_mismatch_rejected() {
    let p = SpurGear::standard(2.0, 20).expect("valid pinion");
    let g = SpurGear::standard(2.5, 40).expect("valid gear");
    assert_eq!(GearPair::new(p, g), Err(GearError::ModuleMismatch));

    let g_tiny = SpurGear::standard(2.0 * (1.0 + 1e-9), 40).expect("valid gear");
    assert_eq!(GearPair::new(p, g_tiny), Err(GearError::ModuleMismatch));
}

#[test]
fn module_within_relative_tolerance_accepted() {
    let p = SpurGear::standard(2.0, 20).expect("valid pinion");
    let g = SpurGear::standard(2.0 * (1.0 + 5e-13), 40).expect("valid gear");
    let pair = GearPair::new(p, g).expect("within 1e-12 relative tolerance");
    assert_close(pair.center_distance(), 60.0, 1e-10, "center_distance");

    // Symmetric ordering must also succeed.
    assert!(GearPair::new(g, p).is_ok());
}

#[test]
fn pressure_angle_mismatch_rejected() {
    let p = SpurGear::new(2.0, 20, 20.0, 1.0, 1.25).expect("valid pinion");
    let g = SpurGear::new(2.0, 40, 14.5, 1.0, 1.25).expect("valid gear");
    assert_eq!(GearPair::new(p, g), Err(GearError::PressureAngleMismatch));

    let g_close = SpurGear::new(2.0, 40, 20.0001, 1.0, 1.25).expect("valid gear");
    assert_eq!(
        GearPair::new(p, g_close),
        Err(GearError::PressureAngleMismatch)
    );
}

#[test]
fn teeth_below_three_rejected() {
    for z in [0, 1, 2] {
        assert_eq!(
            SpurGear::standard(2.0, z),
            Err(GearError::TooFewTeeth { teeth: z, min: 3 })
        );
    }
    assert!(SpurGear::standard(2.0, 3).is_ok());
}

#[test]
fn pressure_angle_out_of_range_rejected() {
    for angle in [-10.0, -0.0, 0.0, 45.0, 60.0] {
        assert_eq!(
            SpurGear::new(2.0, 20, angle, 1.0, 1.25),
            Err(GearError::PressureAngleOutOfRange(angle))
        );
    }
    for angle in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            SpurGear::new(2.0, 20, angle, 1.0, 1.25),
            Err(GearError::NonFinite("pressure_angle_deg"))
        );
    }
}

#[test]
fn invalid_module_rejected() {
    for m in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            SpurGear::standard(m, 20),
            Err(GearError::NonFinite("module"))
        );
    }
    for m in [0.0, -0.0, -2.0] {
        assert_eq!(
            SpurGear::standard(m, 20),
            Err(GearError::NonPositive("module"))
        );
    }
}

#[test]
fn invalid_coefficients_rejected() {
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, 0.0, 1.25),
        Err(GearError::NonPositive("addendum_coeff"))
    );
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, -1.0, 1.25),
        Err(GearError::NonPositive("addendum_coeff"))
    );
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, f64::NAN, 1.25),
        Err(GearError::NonFinite("addendum_coeff"))
    );
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, 1.0, 0.0),
        Err(GearError::NonPositive("dedendum_coeff"))
    );
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, 1.0, -1.25),
        Err(GearError::NonPositive("dedendum_coeff"))
    );
    assert_eq!(
        SpurGear::new(2.0, 20, 20.0, 1.0, f64::INFINITY),
        Err(GearError::NonFinite("dedendum_coeff"))
    );
}

#[test]
fn undercut_detected_for_z12_at_20_deg() {
    let p = SpurGear::standard(2.0, 12).expect("valid pinion");
    let g = SpurGear::standard(2.0, 40).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");
    assert_eq!(
        pair.check_undercut(),
        Err(GearError::Interference {
            teeth: 12,
            min_teeth: 18,
        })
    );
}

#[test]
fn undercut_detected_on_second_gear() {
    let p = SpurGear::standard(2.0, 24).expect("valid pinion");
    let g = SpurGear::standard(2.0, 14).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");
    assert_eq!(
        pair.check_undercut(),
        Err(GearError::Interference {
            teeth: 14,
            min_teeth: 18,
        })
    );
}

#[test]
fn z18_passes_undercut_check_at_20_deg() {
    let p = SpurGear::standard(2.0, 18).expect("valid pinion");
    let g = SpurGear::standard(2.0, 18).expect("valid gear");
    let pair = GearPair::new(p, g).expect("valid pair");
    assert_eq!(pair.check_undercut(), Ok(()));

    let p17 = SpurGear::standard(2.0, 17).expect("valid pinion");
    assert_eq!(
        GearPair::new(p17, g).expect("valid pair").check_undercut(),
        Err(GearError::Interference {
            teeth: 17,
            min_teeth: 18,
        })
    );
}

#[test]
fn geometry_scales_linearly_with_module_and_contact_ratio_is_invariant() {
    let k = 3.5;
    let p1 = SpurGear::standard(1.0, 20).expect("valid pinion");
    let g1 = SpurGear::standard(1.0, 40).expect("valid gear");
    let pair1 = GearPair::new(p1, g1).expect("valid pair");

    let pk = SpurGear::standard(k, 20).expect("valid pinion");
    let gk = SpurGear::standard(k, 40).expect("valid gear");
    let pairk = GearPair::new(pk, gk).expect("valid pair");

    assert_close(pk.pitch_diameter(), k * p1.pitch_diameter(), 1e-12, "d");
    assert_close(pk.base_diameter(), k * p1.base_diameter(), 1e-12, "db");
    assert_close(pk.tip_diameter(), k * p1.tip_diameter(), 1e-12, "da");
    assert_close(pk.root_diameter(), k * p1.root_diameter(), 1e-12, "df");
    assert_close(pk.circular_pitch(), k * p1.circular_pitch(), 1e-12, "p");
    assert_close(pk.base_pitch(), k * p1.base_pitch(), 1e-12, "pb");
    assert_close(
        pk.tooth_thickness_pitch(),
        k * p1.tooth_thickness_pitch(),
        1e-12,
        "s",
    );
    assert_close(
        pairk.center_distance(),
        k * pair1.center_distance(),
        1e-12,
        "a",
    );
    assert_close(pairk.ratio(), pair1.ratio(), 1e-15, "ratio");
    assert_close(
        pairk.contact_ratio(),
        pair1.contact_ratio(),
        1e-14,
        "contact_ratio",
    );
}

#[test]
fn calculations_are_deterministic_bitwise() {
    let run = || {
        let p = SpurGear::standard(2.25, 21).expect("valid pinion");
        let g = SpurGear::standard(2.25, 47).expect("valid gear");
        let pair = GearPair::new(p, g).expect("valid pair");
        [
            p.pitch_diameter().to_bits(),
            p.base_diameter().to_bits(),
            p.tip_diameter().to_bits(),
            p.root_diameter().to_bits(),
            p.circular_pitch().to_bits(),
            p.base_pitch().to_bits(),
            p.tooth_thickness_pitch().to_bits(),
            pair.center_distance().to_bits(),
            pair.ratio().to_bits(),
            pair.contact_ratio().to_bits(),
        ]
    };

    let first = run();
    for _ in 0..8 {
        assert_eq!(run(), first);
    }
}

#[test]
fn non_positive_root_diameter_rejected() {
    // Negative root diameter: d = 3, 2 * h_f * m = 10 -> d_f = -7.
    assert_eq!(
        SpurGear::new(1.0, 3, 20.0, 1.0, 5.0),
        Err(GearError::NonPositive("root_diameter"))
    );
    // Zero root diameter: d = 3, 2 * h_f * m = 3 -> d_f = 0.
    assert_eq!(
        SpurGear::new(1.0, 3, 20.0, 1.0, 1.5),
        Err(GearError::NonPositive("root_diameter"))
    );
    // Strictly positive root diameter still accepted.
    assert!(SpurGear::new(1.0, 3, 20.0, 1.0, 1.25).is_ok());
}

#[test]
fn extreme_addendum_non_finite_contact_ratio_rejected() {
    // Tip and root diameters are finite and positive, but contact_ratio overflows to inf/inf = NaN.
    let extreme = SpurGear::new(1e-170, 20, 20.0, 1e160, 1.25).expect("diameters finite");
    assert_eq!(
        GearPair::new(extreme, extreme),
        Err(GearError::NonFinite("contact_ratio"))
    );

    // Also rejected when only one gear in the pair has an extreme addendum coefficient.
    let normal = SpurGear::standard(1e-170, 20).expect("valid normal gear");
    assert_eq!(
        GearPair::new(extreme, normal),
        Err(GearError::NonFinite("contact_ratio"))
    );
    assert_eq!(
        GearPair::new(normal, extreme),
        Err(GearError::NonFinite("contact_ratio"))
    );
}

#[test]
fn extreme_module_overflow_fails_closed() {
    assert_eq!(
        SpurGear::standard(f64::MAX, 20),
        Err(GearError::NonFinite("pitch_diameter"))
    );

    let p = SpurGear::standard(f64::MAX / 20.0, 10).expect("valid pinion");
    let g = SpurGear::standard(f64::MAX / 20.0, 12).expect("valid gear");
    assert_eq!(
        GearPair::new(p, g),
        Err(GearError::NonFinite("center_distance"))
    );
}

#[test]
fn custom_coefficients_and_error_display() {
    // Stub tooth gear (h_a = 0.8, h_f = 1.0) at 20 deg:
    // min_teeth = ceil(2 * 0.8 / sin^2(20 deg)) = ceil(13.6778) = 14.
    let stub = SpurGear::new(3.0, 20, 20.0, 0.8, 1.0).expect("valid stub gear");
    assert_close(stub.tip_diameter(), 60.0 + 4.8, 1e-12, "stub tip diameter");
    assert_close(
        stub.root_diameter(),
        60.0 - 6.0,
        1e-12,
        "stub root diameter",
    );
    assert_eq!(stub.min_teeth_no_undercut(), 14);

    let err = GearError::Interference {
        teeth: 12,
        min_teeth: 18,
    };
    let msg = err.to_string();
    assert!(msg.contains("12") && msg.contains("18"));
    let _: &dyn std::error::Error = &err;
}
