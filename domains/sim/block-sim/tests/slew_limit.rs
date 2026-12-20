//! Integration tests for `block_sim::slew_limit`.

use block_sim::slew_limit::{
    Backlash, BlockError, DeadZone, Quantizer, Saturation, SlewLimiter, run, run_stateless,
};

fn approx_eq(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn slew_first_sample_passes_through() {
    let mut slew = SlewLimiter::new(1.0, 1.0).unwrap();
    assert_eq!(slew.state, None);
    let y0 = slew.step(42.5, 0.1).unwrap();
    assert_eq!(y0, 42.5);
    assert_eq!(slew.state, Some(42.5));
}

#[test]
fn slew_step_response_reaches_target_in_exact_ceil_steps_rising() {
    let rise = 2.0_f64;
    let fall = 5.0_f64;
    let dt = 0.25_f64;
    let start = 1.0_f64;
    let target = 4.2_f64;
    let delta = target - start;
    let expected_steps = (delta / (rise * dt)).ceil() as usize; // ceil(3.2 / 0.5) = 7

    let mut slew = SlewLimiter::new(rise, fall).unwrap();
    assert_eq!(slew.step(start, dt).unwrap(), start);

    let mut reached_at = None;
    let mut prev = start;
    for k in 1..=expected_steps + 2 {
        let y = slew.step(target, dt).unwrap();
        assert!(y.is_finite());
        assert!(y - prev <= rise * dt + 1e-12);
        assert!(y >= prev);
        if reached_at.is_none() && approx_eq(y, target, 1e-12) {
            reached_at = Some(k);
        }
        prev = y;
    }
    assert_eq!(reached_at, Some(expected_steps));
}

#[test]
fn slew_step_response_reaches_target_in_exact_ceil_steps_falling() {
    let rise = 5.0_f64;
    let fall = 1.5_f64;
    let dt = 0.2_f64;
    let start = 2.0_f64;
    let target = -1.7_f64;
    let delta = start - target;
    let expected_steps = (delta / (fall * dt)).ceil() as usize; // ceil(3.7 / 0.3) = 13

    let mut slew = SlewLimiter::new(rise, fall).unwrap();
    assert_eq!(slew.step(start, dt).unwrap(), start);

    let mut reached_at = None;
    let mut prev = start;
    for k in 1..=expected_steps + 2 {
        let y = slew.step(target, dt).unwrap();
        assert!(y.is_finite());
        assert!(prev - y <= fall * dt + 1e-12);
        assert!(y <= prev);
        if reached_at.is_none() && approx_eq(y, target, 1e-12) {
            reached_at = Some(k);
        }
        prev = y;
    }
    assert_eq!(reached_at, Some(expected_steps));
}

#[test]
fn slew_asymmetric_rise_and_fall() {
    let mut slew = SlewLimiter::new(2.0, 6.0).unwrap();
    let dt = 0.5;
    assert_eq!(slew.step(0.0, dt).unwrap(), 0.0);
    // Upward step limited to 2.0 * 0.5 = 1.0
    assert!(approx_eq(slew.step(10.0, dt).unwrap(), 1.0, 1e-12));
    assert!(approx_eq(slew.step(10.0, dt).unwrap(), 2.0, 1e-12));
    // Downward step limited to 6.0 * 0.5 = 3.0
    assert!(approx_eq(slew.step(-10.0, dt).unwrap(), -1.0, 1e-12));
    assert!(approx_eq(slew.step(-10.0, dt).unwrap(), -4.0, 1e-12));
}

#[test]
fn slew_reset_restores_passthrough() {
    let mut slew = SlewLimiter::new(1.0, 1.0).unwrap();
    assert_eq!(slew.step(0.0, 0.1).unwrap(), 0.0);
    assert!(approx_eq(slew.step(5.0, 0.1).unwrap(), 0.1, 1e-12));
    slew.reset();
    assert_eq!(slew.state, None);
    assert_eq!(slew.step(-123.0, 0.1).unwrap(), -123.0);
}

#[test]
fn slew_large_finite_values_do_not_overflow() {
    let mut slew = SlewLimiter::new(f64::MAX, f64::MAX).unwrap();
    assert_eq!(slew.step(-1.0e308, 2.0).unwrap(), -1.0e308);
    let y = slew.step(1.0e308, 2.0).unwrap();
    assert!(y.is_finite());
    assert_eq!(y, 1.0e308);

    // Rate*dt overflows, yet real step limit binds for opposite-signed extremes.
    let mut bounded = SlewLimiter::new(1.0e308, 1.0e308).unwrap();
    assert_eq!(bounded.step(-1.0e308, 1.5).unwrap(), -1.0e308);
    let y2 = bounded.step(1.0e308, 1.5).unwrap();
    assert!(y2.is_finite());
    assert!(y2 > -1.0e308 && y2 < 1.0e308);
    assert!(approx_eq(y2, 0.5e308, 1.0e293));

    // Downward overflow-safe branch.
    let mut down = SlewLimiter::new(1.0e308, 1.0e308).unwrap();
    assert_eq!(down.step(1.0e308, 1.5).unwrap(), 1.0e308);
    let y3 = down.step(-1.0e308, 1.5).unwrap();
    assert!(y3.is_finite());
    assert!(y3 < 1.0e308 && y3 > -1.0e308);
    assert!(approx_eq(y3, -0.5e308, 1.0e293));
}

#[test]
fn slew_invariant_rate_bound_on_random_like_sequence() {
    let rise = 3.2;
    let fall = 1.7;
    let dt = 0.05;
    let mut slew = SlewLimiter::new(rise, fall).unwrap();
    let inputs: Vec<f64> = (0..200)
        .map(|i| ((i as f64) * 0.37).sin() * 5.0 + ((i as f64) * 1.13).cos() * 2.0)
        .collect();
    let outputs = run(&mut slew, &inputs, dt).unwrap();
    assert_eq!(outputs.len(), inputs.len());
    assert_eq!(outputs[0], inputs[0]);
    for w in outputs.windows(2) {
        let dy = w[1] - w[0];
        assert!(w[1].is_finite());
        assert!(dy <= rise * dt + 1e-12, "upward dy={dy} exceeded limit");
        assert!(-dy <= fall * dt + 1e-12, "downward dy={dy} exceeded limit");
    }
}

#[test]
fn saturation_clamps_and_is_idempotent() {
    let sat = Saturation::new(-2.5, 3.0).unwrap();
    let samples = [-100.0, -2.5, -1.0, 0.0, 2.999, 3.0, 50.0];
    let expected = [-2.5, -2.5, -1.0, 0.0, 2.999, 3.0, 3.0];

    for (&u, &exp) in samples.iter().zip(expected.iter()) {
        let y1 = sat.apply(u).unwrap();
        assert_eq!(y1, exp);
        let y2 = sat.apply(y1).unwrap();
        assert_eq!(y2, y1);
    }
}

#[test]
fn saturation_degenerate_equal_bounds() {
    let sat = Saturation::new(4.25, 4.25).unwrap();
    for u in [-1000.0, 0.0, 4.25, 1000.0] {
        assert_eq!(sat.apply(u).unwrap(), 4.25);
    }
}

#[test]
fn dead_zone_values_and_edge_continuity() {
    let lo = -1.5;
    let hi = 2.0;
    let dz = DeadZone::new(lo, hi).unwrap();

    assert_eq!(dz.apply(lo).unwrap(), 0.0);
    assert_eq!(dz.apply(hi).unwrap(), 0.0);
    assert_eq!(dz.apply(0.0).unwrap(), 0.0);
    assert!(approx_eq(dz.apply(3.5).unwrap(), 1.5, 1e-12));
    assert!(approx_eq(dz.apply(-4.0).unwrap(), -2.5, 1e-12));

    for eps in [1e-3, 1e-6, 1e-9, 1e-12] {
        assert!(dz.apply(lo - eps).unwrap().abs() <= eps * 1.1);
        assert_eq!(dz.apply(lo + eps).unwrap(), 0.0);
        assert_eq!(dz.apply(hi - eps).unwrap(), 0.0);
        assert!(dz.apply(hi + eps).unwrap().abs() <= eps * 1.1);
    }
}

#[test]
fn dead_zone_symmetric_is_odd() {
    let dz = DeadZone::new(-1.25, 1.25).unwrap();
    for k in 0..=50 {
        let u = (k as f64) * 0.1;
        let pos = dz.apply(u).unwrap();
        let neg = dz.apply(-u).unwrap();
        assert!(
            approx_eq(neg, -pos, 1e-12),
            "u={u}: f(u)={pos}, f(-u)={neg}"
        );
    }
}

#[test]
fn dead_zone_degenerate_and_overflow_fails_closed() {
    let dz = DeadZone::new(2.0, 2.0).unwrap();
    assert_eq!(dz.apply(2.0).unwrap(), 0.0);
    assert!(approx_eq(dz.apply(5.0).unwrap(), 3.0, 1e-12));
    assert!(approx_eq(dz.apply(-1.0).unwrap(), -3.0, 1e-12));

    let extreme = DeadZone::new(-f64::MAX, -1.0e307).unwrap();
    assert_eq!(extreme.apply(f64::MAX), Err(BlockError::NonFinite));
}

#[test]
fn backlash_reversal_holds_constant_inside_band() {
    let mut bl = Backlash::new(2.0).unwrap(); // half = 1.0, state = 0.0
    let dt = 0.1;
    let inputs = [
        0.0, 0.5, 1.0, 1.5, 3.0, 5.0, // engage upward: y ends at 4.0
        4.5, 4.0, 3.5, 3.0, // reverse inside [3.0, 5.0]: y stays 4.0
        2.5, 1.0, -2.0, // engage downward: y ends at -1.0
        -0.5, 0.0, // reverse inside [-2.0, 0.0]: y stays -1.0
        0.5, // cross upper edge: y becomes -0.5
    ];
    let expected = [
        0.0, 0.0, 0.0, 0.5, 2.0, 4.0, // rising
        4.0, 4.0, 4.0, 4.0, // hold
        3.5, 2.0, -1.0, // falling
        -1.0, -1.0, // hold
        -0.5, // rising again
    ];

    let outputs = run(&mut bl, &inputs, dt).unwrap();
    for (i, (&got, &exp)) in outputs.iter().zip(expected.iter()).enumerate() {
        assert!(
            approx_eq(got, exp, 1e-12),
            "step {i}: got {got}, expected {exp}"
        );
        assert!((inputs[i] - got).abs() <= 1.0 + 1e-12);
    }
}

#[test]
fn backlash_zero_width_equals_identity() {
    let mut bl = Backlash::new(0.0).unwrap();
    let inputs = [0.0, 3.5, -7.25, 100.0, -100.0, 1e-12, 0.0, 42.0];
    let outputs = run(&mut bl, &inputs, 0.01).unwrap();
    assert_eq!(outputs, inputs);
}

#[test]
fn backlash_reset_and_extreme_values() {
    let mut bl = Backlash::new(2.0).unwrap();
    assert_eq!(bl.step(10.0, 0.1).unwrap(), 9.0);
    assert_eq!(bl.state, 9.0);
    bl.reset();
    assert_eq!(bl.state, 0.0);

    let mut huge = Backlash::new(1.0e308).unwrap();
    assert_eq!(huge.step(1.0e308, 0.1).unwrap(), 0.5e308);
    assert!(huge.step(-1.0e308, 0.1).unwrap().is_finite());
}

#[test]
fn quantizer_half_rounding_away_from_zero_and_negatives() {
    let q = Quantizer::new(1.0, 0.0).unwrap();
    assert_eq!(q.apply(0.5).unwrap(), 1.0);
    assert_eq!(q.apply(1.5).unwrap(), 2.0);
    assert_eq!(q.apply(2.5).unwrap(), 3.0);
    assert_eq!(q.apply(-0.5).unwrap(), -1.0);
    assert_eq!(q.apply(-1.5).unwrap(), -2.0);
    assert_eq!(q.apply(-2.5).unwrap(), -3.0);

    let y_neg_zero = q.apply(-0.1).unwrap();
    assert_eq!(y_neg_zero, 0.0);
    assert!(y_neg_zero.is_sign_positive());

    let q_half = Quantizer::new(0.5, 0.0).unwrap();
    assert_eq!(q_half.apply(0.25).unwrap(), 0.5);
    assert_eq!(q_half.apply(-0.25).unwrap(), -0.5);
    assert_eq!(q_half.apply(0.75).unwrap(), 1.0);
    assert_eq!(q_half.apply(-0.75).unwrap(), -1.0);
}

#[test]
fn quantizer_with_offset() {
    let q = Quantizer::new(0.5, 0.25).unwrap();
    assert_eq!(q.apply(0.25).unwrap(), 0.25);
    assert_eq!(q.apply(0.5).unwrap(), 0.75); // (0.5 - 0.25)/0.5 = 0.5 -> 1 -> 0.75
    assert_eq!(q.apply(0.0).unwrap(), -0.25); // (0.0 - 0.25)/0.5 = -0.5 -> -1 -> -0.25
    assert_eq!(q.apply(1.1).unwrap(), 1.25);
    assert_eq!(q.apply(-0.6).unwrap(), -0.75);

    let q_neg = Quantizer::new(2.0, -1.0).unwrap();
    assert_eq!(q_neg.apply(0.0).unwrap(), 1.0); // (0 - (-1))/2 = 0.5 -> 1 -> 1.0
    assert_eq!(q_neg.apply(-2.0).unwrap(), -3.0); // (-2 - (-1))/2 = -0.5 -> -1 -> -3.0
}

#[test]
fn quantizer_is_idempotent() {
    for &(step, offset) in &[(0.25, 0.0), (0.5, 0.125), (0.1, 0.0), (2.0, -0.5)] {
        let q = Quantizer::new(step, offset).unwrap();
        for i in -50..=50 {
            let u = (i as f64) * 0.073;
            let y1 = q.apply(u).unwrap();
            let y2 = q.apply(y1).unwrap();
            assert_eq!(
                y2, y1,
                "step={step}, offset={offset}, u={u}, y1={y1}, y2={y2}"
            );
        }
    }
}

#[test]
fn error_variant_non_finite() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(SlewLimiter::new(bad, 1.0), Err(BlockError::NonFinite));
        assert_eq!(SlewLimiter::new(1.0, bad), Err(BlockError::NonFinite));
        assert_eq!(Saturation::new(bad, 1.0), Err(BlockError::NonFinite));
        assert_eq!(Saturation::new(0.0, bad), Err(BlockError::NonFinite));
        assert_eq!(DeadZone::new(bad, 1.0), Err(BlockError::NonFinite));
        assert_eq!(DeadZone::new(0.0, bad), Err(BlockError::NonFinite));
        assert_eq!(Backlash::new(bad), Err(BlockError::NonFinite));
        assert_eq!(Quantizer::new(bad, 0.0), Err(BlockError::NonFinite));
        assert_eq!(Quantizer::new(1.0, bad), Err(BlockError::NonFinite));
    }

    let mut slew = SlewLimiter::new(1.0, 1.0).unwrap();
    let mut bl = Backlash::new(1.0).unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(slew.step(1.0, bad), Err(BlockError::NonFinite));
        assert_eq!(bl.step(1.0, bad), Err(BlockError::NonFinite));
    }

    let q_tiny = Quantizer::new(1.0e-308, 0.0).unwrap();
    assert_eq!(q_tiny.apply(1.0e308), Err(BlockError::NonFinite));
}

#[test]
fn error_variant_inverted_range() {
    assert_eq!(Saturation::new(2.0, 1.0), Err(BlockError::InvertedRange));
    assert_eq!(DeadZone::new(0.0, -0.001), Err(BlockError::InvertedRange));
}

#[test]
fn error_variant_non_positive_rate() {
    assert_eq!(SlewLimiter::new(0.0, 1.0), Err(BlockError::NonPositiveRate));
    assert_eq!(SlewLimiter::new(1.0, 0.0), Err(BlockError::NonPositiveRate));
    assert_eq!(
        SlewLimiter::new(-1.0, 1.0),
        Err(BlockError::NonPositiveRate)
    );
    assert_eq!(
        SlewLimiter::new(1.0, -0.5),
        Err(BlockError::NonPositiveRate)
    );
}

#[test]
fn error_variant_non_positive_step() {
    assert_eq!(Quantizer::new(0.0, 0.0), Err(BlockError::NonPositiveStep));
    assert_eq!(Quantizer::new(-0.1, 0.0), Err(BlockError::NonPositiveStep));
}

#[test]
fn error_variant_negative_width() {
    assert_eq!(Backlash::new(-1e-12), Err(BlockError::NegativeWidth));
    assert_eq!(Backlash::new(-5.0), Err(BlockError::NegativeWidth));
}

#[test]
fn error_variant_non_positive_dt() {
    let mut slew = SlewLimiter::new(1.0, 1.0).unwrap();
    let mut bl = Backlash::new(1.0).unwrap();
    let mut sat = Saturation::new(-1.0, 1.0).unwrap();

    for bad_dt in [0.0, -0.0, -1.0] {
        assert_eq!(slew.step(1.0, bad_dt), Err(BlockError::NonPositiveDt));
        assert_eq!(bl.step(1.0, bad_dt), Err(BlockError::NonPositiveDt));
        assert_eq!(run(&mut sat, &[], bad_dt), Err(BlockError::NonPositiveDt));
        assert_eq!(
            run(&mut slew, &[1.0], bad_dt),
            Err(BlockError::NonPositiveDt)
        );
    }
}

#[test]
fn nan_input_fails_closed_and_preserves_state() {
    let mut slew = SlewLimiter::new(2.0, 2.0).unwrap();
    assert_eq!(slew.step(3.0, 0.5).unwrap(), 3.0);
    assert_eq!(slew.step(f64::NAN, 0.5), Err(BlockError::NonFinite));
    assert_eq!(slew.state, Some(3.0));
    assert_eq!(slew.step(f64::INFINITY, 0.5), Err(BlockError::NonFinite));
    assert_eq!(slew.state, Some(3.0));

    let mut bl = Backlash::new(2.0).unwrap();
    assert_eq!(bl.step(4.0, 0.5).unwrap(), 3.0);
    assert_eq!(bl.step(f64::NAN, 0.5), Err(BlockError::NonFinite));
    assert_eq!(bl.state, 3.0);
    assert_eq!(bl.step(f64::NEG_INFINITY, 0.5), Err(BlockError::NonFinite));
    assert_eq!(bl.state, 3.0);

    let sat = Saturation::new(-1.0, 1.0).unwrap();
    let dz = DeadZone::new(-1.0, 1.0).unwrap();
    let q = Quantizer::new(0.5, 0.0).unwrap();
    assert_eq!(sat.apply(f64::NAN), Err(BlockError::NonFinite));
    assert_eq!(dz.apply(f64::NAN), Err(BlockError::NonFinite));
    assert_eq!(q.apply(f64::NAN), Err(BlockError::NonFinite));
}

#[test]
fn mutated_invalid_fields_still_fail_closed() {
    let mut sat = Saturation::new(-1.0, 1.0).unwrap();
    sat.lo = 5.0;
    assert_eq!(sat.apply(0.0), Err(BlockError::InvertedRange));

    let mut dz = DeadZone::new(-1.0, 1.0).unwrap();
    dz.hi = f64::NAN;
    assert_eq!(dz.apply(0.0), Err(BlockError::NonFinite));

    let mut slew = SlewLimiter::new(1.0, 1.0).unwrap();
    slew.state = Some(f64::INFINITY);
    assert_eq!(slew.step(0.0, 0.1), Err(BlockError::NonFinite));

    let mut bl = Backlash::new(1.0).unwrap();
    bl.width = -1.0;
    assert_eq!(bl.step(0.0, 0.1), Err(BlockError::NegativeWidth));

    let mut q = Quantizer::new(1.0, 0.0).unwrap();
    q.step = 0.0;
    assert_eq!(q.apply(0.0), Err(BlockError::NonPositiveStep));
}

#[test]
fn error_display_and_std_error_impl() {
    let all = [
        BlockError::NonFinite,
        BlockError::InvertedRange,
        BlockError::NonPositiveRate,
        BlockError::NonPositiveStep,
        BlockError::NegativeWidth,
        BlockError::NonPositiveDt,
    ];
    for err in all {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn determinism_sweep_fixed_sine_input() {
    let dt = 0.05;
    let n = 256;
    let omega = 2.0 * std::f64::consts::PI * 0.5;
    let sine: Vec<f64> = (0..n)
        .map(|k| 3.0 * (omega * (k as f64) * dt).sin())
        .collect();

    let mut slew = SlewLimiter::new(4.0, 2.5).unwrap();
    let slew_a = run(&mut slew, &sine, dt).unwrap();
    slew.reset();
    let slew_b = run(&mut slew, &sine, dt).unwrap();
    assert_eq!(slew_a.len(), n);
    assert!(
        slew_a
            .iter()
            .zip(slew_b.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert!(slew_a.iter().all(|v| v.is_finite()));

    let mut bl = Backlash::new(1.2).unwrap();
    let bl_a = run(&mut bl, &sine, dt).unwrap();
    bl.reset();
    let bl_b = run(&mut bl, &sine, dt).unwrap();
    assert_eq!(bl_a.len(), n);
    assert!(
        bl_a.iter()
            .zip(bl_b.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert!(bl_a.iter().all(|v| v.is_finite()));

    let mut sat = Saturation::new(-2.0, 2.0).unwrap();
    let sat_a = run(&mut sat, &sine, dt).unwrap();
    let sat_b = run_stateless(&sat, &sine).unwrap();
    assert!(
        sat_a
            .iter()
            .zip(sat_b.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert!(
        sat_a
            .iter()
            .all(|&v| v.is_finite() && (-2.0..=2.0).contains(&v))
    );

    let mut dz = DeadZone::new(-0.75, 0.75).unwrap();
    let dz_a = run(&mut dz, &sine, dt).unwrap();
    let dz_b = run_stateless(&dz, &sine).unwrap();
    assert!(
        dz_a.iter()
            .zip(dz_b.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert!(dz_a.iter().all(|v| v.is_finite()));

    let mut q = Quantizer::new(0.25, 0.0).unwrap();
    let q_a = run(&mut q, &sine, dt).unwrap();
    let q_b = run_stateless(&q, &sine).unwrap();
    assert!(
        q_a.iter()
            .zip(q_b.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert!(q_a.iter().all(|v| v.is_finite()));

    // Verify slew rate invariant and backlash tracking invariant across the sweep.
    for w in slew_a.windows(2) {
        let dy = w[1] - w[0];
        assert!(dy <= 4.0 * dt + 1e-12);
        assert!(-dy <= 2.5 * dt + 1e-12);
    }
    for (&u, &y) in sine.iter().zip(bl_a.iter()) {
        assert!((u - y).abs() <= 0.6 + 1e-12);
    }
}
