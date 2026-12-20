use cam::chip_thinning::{
    ChipThinningError, adjusted_feed_per_tooth, ball_nose_effective_diameter,
    ball_nose_effective_rpm, engagement_angle, max_chip_thickness, radial_chip_thinning_factor,
    scallop_height,
};
use std::f64::consts::{FRAC_PI_2, PI};

const BAD: [f64; 5] = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0];

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected}, got {actual} (tol {tol})"
    );
}

fn assert_rejected(result: Result<f64, ChipThinningError>, bad: f64, name: &'static str) {
    let err = result.expect_err("invalid input must be rejected");
    if bad.is_finite() {
        assert_eq!(err, ChipThinningError::NonPositive(name));
    } else {
        assert_eq!(err, ChipThinningError::NonFinite(name));
    }
}

#[test]
fn half_diameter_engagement_gives_factor_exactly_one() {
    assert_eq!(radial_chip_thinning_factor(10.0, 5.0).unwrap(), 1.0);
    assert_eq!(radial_chip_thinning_factor(6.35, 3.175).unwrap(), 1.0);
}

#[test]
fn full_slot_gives_factor_one() {
    assert_eq!(radial_chip_thinning_factor(10.0, 10.0).unwrap(), 1.0);
    assert_eq!(radial_chip_thinning_factor(12.0, 8.0).unwrap(), 1.0);
}

#[test]
fn ten_percent_engagement_factor_matches_closed_form() {
    let expected = 1.0 / 0.8_f64.acos().sin();
    let got = radial_chip_thinning_factor(10.0, 1.0).unwrap();
    assert_close(got, expected, 1e-9);
    assert_close(got, 5.0 / 3.0, 1e-9);
}

#[test]
fn engagement_angle_reference_values() {
    assert_eq!(engagement_angle(10.0, 5.0).unwrap(), FRAC_PI_2);
    assert_eq!(engagement_angle(10.0, 10.0).unwrap(), PI);
    assert_close(engagement_angle(10.0, 1.0).unwrap(), 0.8_f64.acos(), 1e-12);
    assert_close(engagement_angle(10.0, 2.5).unwrap(), PI / 3.0, 1e-12);
}

#[test]
fn engagement_angle_is_increasing_in_ae() {
    let mut prev = 0.0;
    for i in 1..=100 {
        let ae = 10.0 * f64::from(i) / 100.0;
        let phi = engagement_angle(10.0, ae).unwrap();
        assert!(phi > prev, "phi must increase: {phi} <= {prev} at ae {ae}");
        assert!(phi > 0.0 && phi <= PI);
        prev = phi;
    }
}

#[test]
fn adjusted_feed_and_max_chip_round_trip() {
    for &(d, ae) in &[
        (10.0, 0.05),
        (10.0, 1.0),
        (10.0, 4.99),
        (10.0, 5.0),
        (10.0, 9.0),
    ] {
        for &h in &[0.005, 0.02, 0.1] {
            let fz = adjusted_feed_per_tooth(h, d, ae).unwrap();
            let back = max_chip_thickness(fz, d, ae).unwrap();
            assert_close(back, h, 1e-12 * h);
            let chip = max_chip_thickness(h, d, ae).unwrap();
            let fz_back = adjusted_feed_per_tooth(chip, d, ae).unwrap();
            assert_close(fz_back, h, 1e-12 * h);
        }
    }
}

#[test]
fn adjusted_feed_equals_target_times_factor() {
    let factor = radial_chip_thinning_factor(12.0, 0.6).unwrap();
    let fz = adjusted_feed_per_tooth(0.04, 12.0, 0.6).unwrap();
    assert_close(fz, 0.04 * factor, 1e-15);
    assert!(fz > 0.04);
}

#[test]
fn max_chip_is_feed_when_no_thinning() {
    assert_eq!(max_chip_thickness(0.05, 10.0, 5.0).unwrap(), 0.05);
    assert_eq!(max_chip_thickness(0.05, 10.0, 10.0).unwrap(), 0.05);
    assert_eq!(adjusted_feed_per_tooth(0.05, 10.0, 7.0).unwrap(), 0.05);
}

#[test]
fn max_chip_is_fz_sin_phi_for_light_engagement() {
    let phi = engagement_angle(10.0, 1.0).unwrap();
    assert_close(
        max_chip_thickness(0.1, 10.0, 1.0).unwrap(),
        0.1 * phi.sin(),
        1e-12,
    );
    assert_close(max_chip_thickness(0.1, 10.0, 1.0).unwrap(), 0.06, 1e-12);
}

#[test]
fn thinning_factor_is_at_least_one_and_non_increasing() {
    let mut prev = f64::INFINITY;
    for i in 1..=1000 {
        let ae = 10.0 * f64::from(i) / 1000.0;
        let f = radial_chip_thinning_factor(10.0, ae).unwrap();
        assert!(f >= 1.0, "factor {f} < 1 at ae {ae}");
        assert!(f <= prev, "factor rose from {prev} to {f} at ae {ae}");
        prev = f;
    }
}

#[test]
fn thinning_factor_is_continuous_at_half_diameter() {
    let below = radial_chip_thinning_factor(10.0, 5.0 - 1e-9).unwrap();
    assert_close(below, 1.0, 1e-6);
}

#[test]
fn ball_effective_diameter_at_half_depth_equals_diameter() {
    assert_eq!(ball_nose_effective_diameter(10.0, 5.0).unwrap(), 10.0);
    assert_eq!(ball_nose_effective_diameter(10.0, 8.0).unwrap(), 10.0);
    assert_eq!(ball_nose_effective_diameter(10.0, 10.0).unwrap(), 10.0);
}

#[test]
fn ball_effective_diameter_reference_value() {
    assert_close(ball_nose_effective_diameter(10.0, 1.0).unwrap(), 6.0, 1e-12);
    assert_close(
        ball_nose_effective_diameter(8.0, 2.0).unwrap(),
        2.0 * 12.0_f64.sqrt(),
        1e-12,
    );
}

#[test]
fn ball_effective_diameter_continuous_and_bounded() {
    let just_below = ball_nose_effective_diameter(10.0, 5.0 - 1e-10).unwrap();
    assert_close(just_below, 10.0, 1e-8);
    let mut prev = 0.0;
    for i in 1..=200 {
        let ap = 10.0 * f64::from(i) / 200.0;
        let d_eff = ball_nose_effective_diameter(10.0, ap).unwrap();
        assert!(d_eff <= 10.0, "D_eff {d_eff} > D at ap {ap}");
        assert!(d_eff >= prev, "D_eff fell at ap {ap}");
        prev = d_eff;
    }
}

#[test]
fn effective_rpm_exceeds_nominal_for_shallow_depth() {
    let vc = 200.0;
    let nominal = 1000.0 * vc / (PI * 10.0);
    let shallow = ball_nose_effective_rpm(vc, 10.0, 0.5).unwrap();
    assert!(shallow > nominal);
    assert_close(
        ball_nose_effective_rpm(vc, 10.0, 1.0).unwrap(),
        1000.0 * vc / (PI * 6.0),
        1e-9,
    );
    assert_close(
        ball_nose_effective_rpm(vc, 10.0, 5.0).unwrap(),
        nominal,
        1e-9,
    );
}

#[test]
fn scallop_reference_value() {
    let expected = 5.0 - (25.0_f64 - 0.25).sqrt();
    let got = scallop_height(10.0, 1.0).unwrap();
    assert_close(got, expected, 1e-12);
    assert_close(got, 0.025063, 1e-6);
}

#[test]
fn scallop_vanishes_as_stepover_goes_to_zero() {
    let mut prev = f64::INFINITY;
    for &s in &[1.0, 0.1, 1e-3, 1e-6, 1e-9] {
        let h = scallop_height(10.0, s).unwrap();
        assert!(h >= 0.0 && h < prev);
        // Small-stepover asymptote h ~ s^2 / (8 R).
        assert_close(h, s * s / 40.0, 1e-3 * s * s);
        prev = h;
    }
    assert!(scallop_height(10.0, 1e-9).unwrap() < 1e-15);
}

#[test]
fn scallop_stepover_at_or_above_diameter_rejected() {
    assert_eq!(
        scallop_height(10.0, 10.0),
        Err(ChipThinningError::ExceedsDiameter {
            value: 10.0,
            diameter: 10.0
        })
    );
    assert!(matches!(
        scallop_height(10.0, 12.0),
        Err(ChipThinningError::ExceedsDiameter { .. })
    ));
    assert!(scallop_height(10.0, 9.999).unwrap() < 5.0);
}

#[test]
fn radial_and_axial_beyond_diameter_rejected() {
    let exceeds = Err(ChipThinningError::ExceedsDiameter {
        value: 10.5,
        diameter: 10.0,
    });
    assert_eq!(engagement_angle(10.0, 10.5), exceeds);
    assert_eq!(radial_chip_thinning_factor(10.0, 10.5), exceeds);
    assert_eq!(adjusted_feed_per_tooth(0.05, 10.0, 10.5), exceeds);
    assert_eq!(max_chip_thickness(0.05, 10.0, 10.5), exceeds);
    assert_eq!(ball_nose_effective_diameter(10.0, 10.5), exceeds);
    assert_eq!(ball_nose_effective_rpm(200.0, 10.0, 10.5), exceeds);
}

#[test]
fn engagement_and_factor_reject_bad_inputs() {
    for bad in BAD {
        assert_rejected(engagement_angle(bad, 1.0), bad, "tool_dia");
        assert_rejected(engagement_angle(10.0, bad), bad, "radial_woc");
        assert_rejected(radial_chip_thinning_factor(bad, 1.0), bad, "tool_dia");
        assert_rejected(radial_chip_thinning_factor(10.0, bad), bad, "radial_woc");
    }
}

#[test]
fn feed_and_chip_reject_bad_inputs() {
    for bad in BAD {
        assert_rejected(adjusted_feed_per_tooth(bad, 10.0, 1.0), bad, "target_chip");
        assert_rejected(adjusted_feed_per_tooth(0.05, bad, 1.0), bad, "tool_dia");
        assert_rejected(adjusted_feed_per_tooth(0.05, 10.0, bad), bad, "radial_woc");
        assert_rejected(max_chip_thickness(bad, 10.0, 1.0), bad, "fz");
        assert_rejected(max_chip_thickness(0.05, bad, 1.0), bad, "tool_dia");
        assert_rejected(max_chip_thickness(0.05, 10.0, bad), bad, "radial_woc");
    }
}

#[test]
fn ball_functions_reject_bad_inputs() {
    for bad in BAD {
        assert_rejected(ball_nose_effective_diameter(bad, 1.0), bad, "ball_dia");
        assert_rejected(ball_nose_effective_diameter(10.0, bad), bad, "axial_doc");
        assert_rejected(
            ball_nose_effective_rpm(bad, 10.0, 1.0),
            bad,
            "target_sfm_or_vc_m_min",
        );
        assert_rejected(ball_nose_effective_rpm(200.0, bad, 1.0), bad, "ball_dia");
        assert_rejected(ball_nose_effective_rpm(200.0, 10.0, bad), bad, "axial_doc");
        assert_rejected(scallop_height(bad, 1.0), bad, "ball_dia");
        assert_rejected(scallop_height(10.0, bad), bad, "stepover");
    }
}

#[test]
fn outputs_are_deterministic_bit_for_bit() {
    let run = || {
        [
            engagement_angle(9.525, 0.7).unwrap(),
            radial_chip_thinning_factor(9.525, 0.7).unwrap(),
            adjusted_feed_per_tooth(0.03, 9.525, 0.7).unwrap(),
            max_chip_thickness(0.03, 9.525, 0.7).unwrap(),
            ball_nose_effective_diameter(9.525, 0.7).unwrap(),
            ball_nose_effective_rpm(180.0, 9.525, 0.7).unwrap(),
            scallop_height(9.525, 0.7).unwrap(),
        ]
        .map(f64::to_bits)
    };
    let first = run();
    for _ in 0..10 {
        assert_eq!(run(), first);
    }
}

#[test]
fn error_display_is_descriptive() {
    assert_eq!(
        ChipThinningError::NonFinite("fz").to_string(),
        "fz must be finite"
    );
    assert_eq!(
        ChipThinningError::NonPositive("stepover").to_string(),
        "stepover must be greater than zero"
    );
    let msg = ChipThinningError::ExceedsDiameter {
        value: 11.0,
        diameter: 10.0,
    }
    .to_string();
    assert!(msg.contains("11") && msg.contains("10"));
}
