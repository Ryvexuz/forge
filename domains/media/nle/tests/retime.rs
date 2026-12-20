use nle::retime::{
    FrameBlend, FrameBlendMode, KeyInterp, MAX_SPEED, RetimeCurve, RetimeError, SpeedKey,
};

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{ctx}: expected {expected:.12}, got {actual:.12} (diff {diff:.3e} > tol {tol:.3e})"
    );
}

#[test]
fn identity_constant_speed_one() {
    let curve = RetimeCurve::constant(1.0).expect("valid constant curve");
    assert!(curve.is_strictly_increasing());
    assert_eq!(curve.source_start(), 0.0);
    for &t in &[-100.0, -3.25, 0.0, 1.0, 12.75, 10_000.0] {
        assert_eq!(curve.source_frame(t), t);
        assert_eq!(curve.speed_at(t), 1.0);
        assert_eq!(curve.out_frame(t).expect("invertible"), t);
    }
}

#[test]
fn identity_with_nonzero_source_start() {
    let keys = vec![SpeedKey::new(0.0, 1.0, KeyInterp::Hold)];
    let curve = RetimeCurve::new(keys, 42.5).expect("valid curve");
    assert_eq!(curve.source_frame(0.0), 42.5);
    assert_eq!(curve.source_frame(10.0), 52.5);
    assert_eq!(curve.source_frame(-2.5), 40.0);
    assert_eq!(curve.out_frame(52.5).expect("invertible"), 10.0);
}

#[test]
fn constant_speed_2x() {
    let curve = RetimeCurve::constant(2.0).expect("valid 2x curve");
    for &t in &[-10.0, 0.0, 0.5, 7.25, 250.0] {
        assert_eq!(curve.source_frame(t), 2.0 * t);
        assert_eq!(curve.speed_at(t), 2.0);
        assert_eq!(curve.out_frame(2.0 * t).expect("invertible"), t);
    }
    assert_eq!(curve.output_duration_for(100.0).expect("duration"), 50.0);
}

#[test]
fn constant_speed_half() {
    let curve = RetimeCurve::constant(0.5).expect("valid 0.5x curve");
    for &t in &[-20.0, 0.0, 3.5, 64.0, 512.0] {
        assert_eq!(curve.source_frame(t), 0.5 * t);
        assert_eq!(curve.speed_at(t), 0.5);
        assert_eq!(curve.out_frame(0.5 * t).expect("invertible"), t);
    }
    assert_eq!(curve.output_duration_for(100.0).expect("duration"), 200.0);
}

#[test]
fn constant_slope_invariant_and_tails() {
    let keys = vec![
        SpeedKey::new(10.0, 1.5, KeyInterp::Linear),
        SpeedKey::new(20.0, 3.5, KeyInterp::Smooth),
        SpeedKey::new(30.0, 4.0, KeyInterp::Hold),
    ];
    let curve = RetimeCurve::new(keys, 5.0).expect("valid curve");

    // Before first key: exact slope 1.5 anchored at (10.0, 5.0).
    assert_close(curve.source_frame(0.0), -10.0, 1e-12, "left tail at 0");
    assert_close(curve.source_frame(6.0), -1.0, 1e-12, "left tail at 6");
    assert_eq!(curve.speed_at(-50.0), 1.5);

    // After last key: exact slope 4.0 anchored at (30.0, source_frame(30.0)).
    let s30 = curve.source_frame(30.0);
    assert_close(curve.source_frame(35.0), s30 + 20.0, 1e-12, "right tail +5");
    assert_close(
        curve.source_frame(130.0),
        s30 + 400.0,
        1e-12,
        "right tail +100",
    );
    assert_eq!(curve.speed_at(999.0), 4.0);
}

#[test]
fn hold_freeze_frame() {
    let keys = vec![
        SpeedKey::new(0.0, 1.0, KeyInterp::Hold),
        SpeedKey::new(10.0, 0.0, KeyInterp::Hold),
        SpeedKey::new(25.0, 2.0, KeyInterp::Hold),
    ];
    let curve = RetimeCurve::new(keys, 5.0).expect("freeze curve is valid");
    assert!(!curve.is_strictly_increasing());
    assert_eq!(curve.source_frame(0.0), 5.0);
    assert_eq!(curve.source_frame(10.0), 15.0);

    // Frozen throughout [10.0, 25.0].
    for step in 0..=30 {
        let t = 10.0 + (step as f64) * 0.5;
        assert_eq!(curve.source_frame(t), 15.0);
    }
    assert_eq!(curve.speed_at(17.5), 0.0);

    // Resumes at 2x speed after frame 25.
    assert_eq!(curve.source_frame(30.0), 25.0);
    assert_eq!(curve.out_frame(15.0), Err(RetimeError::NonMonotonic));
    assert_eq!(
        curve.output_duration_for(10.0),
        Err(RetimeError::NonMonotonic)
    );
}

#[test]
fn hold_segments_step_speed_continuous_source() {
    let keys = vec![
        SpeedKey::new(0.0, 1.0, KeyInterp::Hold),
        SpeedKey::new(10.0, 4.0, KeyInterp::Hold),
        SpeedKey::new(15.0, 0.5, KeyInterp::Hold),
        SpeedKey::new(35.0, 2.0, KeyInterp::Hold),
    ];
    let curve = RetimeCurve::new(keys, 0.0).expect("valid hold curve");
    assert_eq!(curve.source_frame(10.0), 10.0);
    assert_eq!(curve.source_frame(12.5), 20.0);
    assert_eq!(curve.source_frame(15.0), 30.0);
    assert_eq!(curve.source_frame(25.0), 35.0);
    assert_eq!(curve.source_frame(35.0), 40.0);
    assert_eq!(curve.source_frame(45.0), 60.0);
}

#[test]
fn linear_ramp_analytic_integral() {
    let v0 = 1.0;
    let v1 = 5.0;
    let dt = 20.0;
    let start = 100.0;
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, v0, KeyInterp::Linear),
            SpeedKey::new(dt, v1, KeyInterp::Hold),
        ],
        start,
    )
    .expect("valid linear ramp");

    for i in 0..=40 {
        let t = (i as f64) * 0.5;
        let expected = start + v0 * t + 0.5 * (v1 - v0) * t * t / dt;
        assert_close(curve.source_frame(t), expected, 1e-12, "linear integral");
        assert_close(
            curve.speed_at(t),
            v0 + (v1 - v0) * (t / dt),
            1e-12,
            "linear speed",
        );
    }
    // Full area is trapezoid (1 + 5) / 2 * 20 = 60.
    assert_close(
        curve.source_frame(dt),
        start + 60.0,
        1e-12,
        "linear endpoint",
    );
}

#[test]
fn linear_ramp_slope_equals_speed_at() {
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 0.25, KeyInterp::Linear),
            SpeedKey::new(10.0, 6.25, KeyInterp::Linear),
            SpeedKey::new(25.0, 1.0, KeyInterp::Hold),
        ],
        0.0,
    )
    .expect("valid curve");

    let h = 1e-6;
    for &t in &[0.5, 2.3, 5.0, 9.7, 12.0, 18.4, 24.5] {
        let deriv = (curve.source_frame(t + h) - curve.source_frame(t - h)) / (2.0 * h);
        assert_close(
            deriv,
            curve.speed_at(t),
            1e-7,
            "linear derivative matches speed",
        );
    }
}

#[test]
fn smooth_ramp_closed_form_matches_simpson() {
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 0.5, KeyInterp::Smooth),
            SpeedKey::new(40.0, 8.0, KeyInterp::Smooth),
            SpeedKey::new(70.0, 1.25, KeyInterp::Hold),
        ],
        12.0,
    )
    .expect("valid smooth curve");

    // Composite Simpson integration of speed_at from 0 to each target frame.
    let simpson = |b: f64, panels: usize| -> f64 {
        let n = panels * 2;
        let h = b / (n as f64);
        let mut sum = curve.speed_at(0.0) + curve.speed_at(b);
        for i in 1..n {
            let w = if i % 2 == 0 { 2.0 } else { 4.0 };
            sum += w * curve.speed_at((i as f64) * h);
        }
        12.0 + sum * h / 3.0
    };

    for &t in &[2.5, 10.0, 20.0, 33.7, 40.0, 52.3, 69.9, 70.0] {
        let numeric = simpson(t, 4_000);
        assert_close(curve.source_frame(t), numeric, 1e-9, "smooth vs simpson");
    }
}

#[test]
fn smooth_ramp_symmetry_and_zero_endpoint_accel() {
    let v0 = 2.0;
    let v1 = 10.0;
    let dt = 30.0;
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, v0, KeyInterp::Smooth),
            SpeedKey::new(dt, v1, KeyInterp::Hold),
        ],
        0.0,
    )
    .expect("valid smooth curve");

    // Midpoint speed equals average speed; total integral equals trapezoid area.
    assert_close(
        curve.speed_at(dt * 0.5),
        0.5 * (v0 + v1),
        1e-12,
        "midpoint speed",
    );
    assert_close(
        curve.source_frame(dt),
        0.5 * (v0 + v1) * dt,
        1e-12,
        "total smooth area",
    );

    // Derivative of speed_at approaches zero at both endpoints.
    let h = 1e-5;
    let accel_start = (curve.speed_at(h) - curve.speed_at(0.0)) / h;
    let accel_end = (curve.speed_at(dt) - curve.speed_at(dt - h)) / h;
    assert_close(accel_start, 0.0, 1e-4, "smooth start accel");
    assert_close(accel_end, 0.0, 1e-4, "smooth end accel");
}

#[test]
fn reverse_playback_helper() {
    let curve = RetimeCurve::reverse(100.0).expect("valid reverse curve");
    assert!(!curve.is_strictly_increasing());
    assert_eq!(curve.source_start(), 100.0);
    assert_eq!(curve.speed_at(0.0), -1.0);
    assert_eq!(curve.source_frame(0.0), 100.0);
    assert_eq!(curve.source_frame(25.0), 75.0);
    assert_eq!(curve.source_frame(100.0), 0.0);
    assert_eq!(curve.source_frame(120.0), -20.0);
    assert_eq!(curve.out_frame(50.0), Err(RetimeError::NonMonotonic));
    assert_eq!(
        curve.output_duration_for(50.0),
        Err(RetimeError::NonMonotonic)
    );
}

#[test]
fn reverse_to_forward_boomerang_curve() {
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 1.0, KeyInterp::Linear),
            SpeedKey::new(20.0, -1.0, KeyInterp::Linear),
            SpeedKey::new(40.0, 1.0, KeyInterp::Hold),
        ],
        0.0,
    )
    .expect("boomerang curve is valid");

    assert!(!curve.is_strictly_increasing());
    // Crosses zero at t = 10 (peak source = 5.0) and t = 30 (trough source = -5.0).
    assert_close(curve.source_frame(0.0), 0.0, 1e-12, "start");
    assert_close(curve.source_frame(10.0), 5.0, 1e-12, "peak");
    assert_close(curve.source_frame(20.0), 0.0, 1e-12, "mid");
    assert_close(curve.source_frame(30.0), -5.0, 1e-12, "trough");
    assert_close(curve.source_frame(40.0), 0.0, 1e-12, "end");
    assert_eq!(curve.out_frame(0.0), Err(RetimeError::NonMonotonic));
    assert_eq!(
        curve.output_duration_for(10.0),
        Err(RetimeError::NonMonotonic)
    );
}

#[test]
fn inverse_round_trip_mixed_interps() {
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 1.0, KeyInterp::Hold),
            SpeedKey::new(10.0, 2.5, KeyInterp::Linear),
            SpeedKey::new(25.0, 0.5, KeyInterp::Smooth),
            SpeedKey::new(45.0, 6.0, KeyInterp::Smooth),
            SpeedKey::new(60.0, 2.0, KeyInterp::Hold),
        ],
        15.0,
    )
    .expect("valid mixed curve");

    let outs = [
        -12.5, 0.0, 4.25, 10.0, 10.001, 17.3, 25.0, 31.8, 44.99, 45.0, 52.5, 60.0, 88.4,
    ];
    for &t in &outs {
        let s = curve.source_frame(t);
        let t_back = curve.out_frame(s).expect("inverse succeeds");
        assert_close(t_back, t, 1e-9, "out -> src -> out");
        let s_back = curve.source_frame(t_back);
        assert_close(s_back, s, 1e-9, "src round trip");
    }
}

#[test]
fn inverse_round_trip_extreme_positive_ratio() {
    let curve = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 0.01, KeyInterp::Smooth),
            SpeedKey::new(100.0, 100.0, KeyInterp::Linear),
            SpeedKey::new(150.0, 0.05, KeyInterp::Hold),
        ],
        0.0,
    )
    .expect("valid wide-range curve");

    for i in 0..=30 {
        let t = (i as f64) * 5.0;
        let s = curve.source_frame(t);
        let back = curve.out_frame(s).expect("invertible");
        assert_close(back, t, 1e-7, "wide dynamic range inverse");
    }
}

#[test]
fn output_duration_for_positive_curves() {
    let c1 = RetimeCurve::constant(1.0).expect("valid");
    assert_eq!(c1.output_duration_for(0.0).expect("zero len"), 0.0);
    assert_eq!(c1.output_duration_for(120.0).expect("duration"), 120.0);

    // Non-zero anchor out_frame and huge source_start preserve exact duration.
    let shifted = RetimeCurve::new(
        vec![
            SpeedKey::new(25.0, 2.0, KeyInterp::Linear),
            SpeedKey::new(45.0, 4.0, KeyInterp::Hold),
        ],
        1e15,
    )
    .expect("valid shifted");
    // Segment [25, 45] consumes (2 + 4)/2 * 20 = 60 source frames.
    assert_close(
        shifted.output_duration_for(60.0).expect("exact segment"),
        20.0,
        1e-9,
        "seg dur",
    );
    // Next 40 source frames run at speed 4 -> 10 more output frames.
    assert_close(
        shifted.output_duration_for(100.0).expect("past end"),
        30.0,
        1e-9,
        "past dur",
    );
}

#[test]
fn blend_weights_nearest_and_fractional() {
    let curve = RetimeCurve::constant(1.0).expect("valid");

    assert_eq!(
        curve.frame_for(3.0, FrameBlendMode::Nearest),
        FrameBlend::Nearest(3)
    );
    assert_eq!(
        curve.frame_for(3.4, FrameBlendMode::Nearest),
        FrameBlend::Nearest(3)
    );
    assert_eq!(
        curve.frame_for(3.6, FrameBlendMode::Nearest),
        FrameBlend::Nearest(4)
    );
    assert_eq!(
        curve.frame_for(3.0, FrameBlendMode::Blend),
        FrameBlend::Nearest(3)
    );

    assert_eq!(
        curve.frame_for(3.25, FrameBlendMode::Blend),
        FrameBlend::Blend {
            a: 3,
            b: 4,
            t: 0.25
        }
    );
    assert_eq!(
        curve.frame_for(3.5, FrameBlendMode::Blend),
        FrameBlend::Blend { a: 3, b: 4, t: 0.5 }
    );
    assert_eq!(
        curve.frame_for(3.75, FrameBlendMode::Blend),
        FrameBlend::Blend {
            a: 3,
            b: 4,
            t: 0.75
        }
    );
    assert_eq!(
        curve.frame_for(-1.25, FrameBlendMode::Blend),
        FrameBlend::Blend {
            a: -2,
            b: -1,
            t: 0.75
        }
    );
}

#[test]
fn blend_weights_extreme_and_non_finite() {
    let curve = RetimeCurve::constant(1.0).expect("valid");

    assert_eq!(
        curve.frame_for(f64::NAN, FrameBlendMode::Nearest),
        FrameBlend::Nearest(0)
    );
    assert_eq!(
        curve.frame_for(f64::NAN, FrameBlendMode::Blend),
        FrameBlend::Nearest(0)
    );
    assert_eq!(
        curve.frame_for(f64::INFINITY, FrameBlendMode::Blend),
        FrameBlend::Nearest(0)
    );
    assert_eq!(
        curve.frame_for(f64::NEG_INFINITY, FrameBlendMode::Blend),
        FrameBlend::Nearest(0)
    );
    assert_eq!(
        curve.frame_for(1e20, FrameBlendMode::Blend),
        FrameBlend::Nearest(i64::MAX)
    );
    assert_eq!(
        curve.frame_for(-1e20, FrameBlendMode::Blend),
        FrameBlend::Nearest(i64::MIN)
    );
    // Fraction too close to 1.0 in f64 rounds to 1.0f32 -> collapses cleanly to Nearest.
    assert_eq!(
        curve.frame_for(10.0 - 1e-12, FrameBlendMode::Blend),
        FrameBlend::Nearest(10)
    );
}

#[test]
fn rejection_empty_and_non_finite_keys() {
    assert_eq!(RetimeCurve::new(vec![], 0.0), Err(RetimeError::EmptyKeys));
    assert_eq!(
        RetimeCurve::new(vec![SpeedKey::new(0.0, 1.0, KeyInterp::Hold)], f64::NAN),
        Err(RetimeError::NonFinite)
    );
    assert_eq!(
        RetimeCurve::new(
            vec![SpeedKey::new(0.0, 1.0, KeyInterp::Hold)],
            f64::INFINITY
        ),
        Err(RetimeError::NonFinite)
    );
    assert_eq!(
        RetimeCurve::new(vec![SpeedKey::new(f64::NAN, 1.0, KeyInterp::Hold)], 0.0),
        Err(RetimeError::NonFinite)
    );
    assert_eq!(
        RetimeCurve::new(
            vec![SpeedKey::new(0.0, f64::NEG_INFINITY, KeyInterp::Hold)],
            0.0
        ),
        Err(RetimeError::NonFinite)
    );
    assert_eq!(RetimeCurve::constant(f64::NAN), Err(RetimeError::NonFinite));
    assert_eq!(
        RetimeCurve::reverse(f64::INFINITY),
        Err(RetimeError::NonFinite)
    );
}

#[test]
fn rejection_unsorted_and_duplicate_keys() {
    let unsorted = vec![
        SpeedKey::new(10.0, 1.0, KeyInterp::Linear),
        SpeedKey::new(5.0, 2.0, KeyInterp::Hold),
    ];
    assert_eq!(
        RetimeCurve::new(unsorted, 0.0),
        Err(RetimeError::UnsortedOrDuplicateKeys)
    );

    let dup = vec![
        SpeedKey::new(10.0, 1.0, KeyInterp::Linear),
        SpeedKey::new(10.0, 2.0, KeyInterp::Hold),
    ];
    assert_eq!(
        RetimeCurve::new(dup, 0.0),
        Err(RetimeError::UnsortedOrDuplicateKeys)
    );

    // Overflowing segment span fails closed instead of storing inf in prefix table.
    let overflow_dt = vec![
        SpeedKey::new(-1e308, 1.0, KeyInterp::Hold),
        SpeedKey::new(1e308, 1.0, KeyInterp::Hold),
    ];
    assert_eq!(
        RetimeCurve::new(overflow_dt, 0.0),
        Err(RetimeError::NonFinite)
    );
}

#[test]
fn rejection_speed_out_of_range() {
    assert!(RetimeCurve::constant(MAX_SPEED).is_ok());
    assert!(RetimeCurve::constant(-MAX_SPEED).is_ok());
    assert_eq!(
        RetimeCurve::constant(MAX_SPEED + 0.001),
        Err(RetimeError::SpeedOutOfRange)
    );
    assert_eq!(
        RetimeCurve::constant(-(MAX_SPEED + 0.001)),
        Err(RetimeError::SpeedOutOfRange)
    );
    assert_eq!(
        RetimeCurve::constant(1000.0),
        Err(RetimeError::SpeedOutOfRange)
    );
}

#[test]
fn rejection_non_monotonic_and_invalid_duration() {
    let zero_curve = RetimeCurve::constant(0.0).expect("zero speed allowed");
    assert_eq!(zero_curve.out_frame(0.0), Err(RetimeError::NonMonotonic));
    assert_eq!(
        zero_curve.output_duration_for(10.0),
        Err(RetimeError::NonMonotonic)
    );

    let neg_key = RetimeCurve::new(
        vec![
            SpeedKey::new(0.0, 2.0, KeyInterp::Linear),
            SpeedKey::new(10.0, -0.1, KeyInterp::Hold),
        ],
        0.0,
    )
    .expect("negative speed allowed");
    assert_eq!(neg_key.out_frame(5.0), Err(RetimeError::NonMonotonic));

    let pos_curve = RetimeCurve::constant(2.0).expect("valid");
    assert_eq!(pos_curve.out_frame(f64::NAN), Err(RetimeError::NonFinite));
    assert_eq!(
        pos_curve.out_frame(f64::INFINITY),
        Err(RetimeError::NonFinite)
    );
    assert_eq!(
        pos_curve.output_duration_for(-1.0),
        Err(RetimeError::InvalidSourceLength)
    );
    assert_eq!(
        pos_curve.output_duration_for(f64::NAN),
        Err(RetimeError::InvalidSourceLength)
    );
    assert_eq!(
        pos_curve.output_duration_for(f64::INFINITY),
        Err(RetimeError::InvalidSourceLength)
    );
}

#[test]
fn continuity_at_all_keyframes() {
    let knots = [0.0, 7.5, 19.25, 31.0, 44.75, 60.0];
    let keys = vec![
        SpeedKey::new(knots[0], 1.0, KeyInterp::Hold),
        SpeedKey::new(knots[1], 3.0, KeyInterp::Linear),
        SpeedKey::new(knots[2], 0.0, KeyInterp::Smooth),
        SpeedKey::new(knots[3], -2.0, KeyInterp::Linear),
        SpeedKey::new(knots[4], 5.0, KeyInterp::Smooth),
        SpeedKey::new(knots[5], 0.5, KeyInterp::Hold),
    ];
    let curve = RetimeCurve::new(keys, -10.0).expect("valid mixed-sign curve");
    let eps = 1e-8;
    for &k in &knots {
        let center = curve.source_frame(k);
        let left = curve.source_frame(k - eps);
        let right = curve.source_frame(k + eps);
        assert_close(left, center, 1e-6, "left continuity at knot");
        assert_close(right, center, 1e-6, "right continuity at knot");
    }
}

#[test]
fn determinism_repeated_and_bit_exact() {
    let build = || {
        RetimeCurve::new(
            vec![
                SpeedKey::new(-0.0, 1.2, KeyInterp::Smooth),
                SpeedKey::new(13.0, 4.7, KeyInterp::Linear),
                SpeedKey::new(29.0, 0.8, KeyInterp::Hold),
                SpeedKey::new(41.0, 2.3, KeyInterp::Smooth),
            ],
            -0.0,
        )
        .expect("valid curve")
    };
    let a = build();
    let b = build();
    assert_eq!(a, b);
    assert_eq!(a.source_start().to_bits(), 0.0_f64.to_bits());
    assert_eq!(a.keys()[0].out_frame.to_bits(), 0.0_f64.to_bits());

    for i in -10..=100 {
        let t = (i as f64) * 0.53;
        assert_eq!(a.source_frame(t).to_bits(), b.source_frame(t).to_bits());
        assert_eq!(a.speed_at(t).to_bits(), b.speed_at(t).to_bits());
        let sa = a.source_frame(t);
        assert_eq!(
            a.out_frame(sa).expect("ok").to_bits(),
            b.out_frame(sa).expect("ok").to_bits()
        );
    }
}

#[test]
fn large_key_count_prefix_search() {
    let n = 10_000;
    let mut keys = Vec::with_capacity(n);
    for i in 0..n {
        let speed = 0.5 + ((i % 10) as f64) * 0.25;
        let interp = match i % 3 {
            0 => KeyInterp::Hold,
            1 => KeyInterp::Linear,
            _ => KeyInterp::Smooth,
        };
        keys.push(SpeedKey::new(i as f64, speed, interp));
    }
    let curve = RetimeCurve::new(keys, 0.0).expect("valid 10k-key curve");
    assert_eq!(curve.keys().len(), n);

    for &t in &[0.0, 123.4, 2_500.0, 5_678.9, 9_998.25, 10_050.0] {
        let s = curve.source_frame(t);
        let back = curve.out_frame(s).expect("invertible");
        assert_close(back, t, 1e-8, "10k-key inverse");
    }
}

#[test]
fn single_key_curve_nonzero_anchor() {
    let curve = RetimeCurve::new(vec![SpeedKey::new(25.0, 3.0, KeyInterp::Smooth)], 100.0)
        .expect("valid single-key curve");
    assert_eq!(curve.source_frame(25.0), 100.0);
    assert_eq!(curve.source_frame(30.0), 115.0);
    assert_eq!(curve.source_frame(15.0), 70.0);
    assert_eq!(curve.out_frame(115.0).expect("invertible"), 30.0);
    assert_eq!(curve.out_frame(70.0).expect("invertible"), 15.0);
    assert_eq!(curve.output_duration_for(30.0).expect("duration"), 10.0);
}
