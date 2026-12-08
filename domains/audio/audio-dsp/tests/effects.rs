use audio_dsp::block::{Block, XorShift64};
use audio_dsp::effect::{BiquadCoeffs, BiquadEffect, DelayEffect, GainEffect};
use audio_dsp::processor::{DspError, Processor};
use core::f64::consts::PI;

#[test]
fn gain_is_exact_for_powers_of_two() {
    let mut rng = XorShift64::new(0xBEEF_0004_1234_5678);
    let mut input = Vec::with_capacity(512 * 2);
    for _ in 0..(512 * 2) {
        input.push(rng.next_f32_nonzero());
    }

    for &gain in &[0.5f32, 0.25f32, 2.0f32] {
        let mut block = Block::from_interleaved(512, 2, 48_000, input.clone()).expect("block");
        let mut fx = GainEffect::new(gain).expect("valid gain");
        fx.prepare(48_000, 512).expect("prepare");
        fx.process(&mut block).expect("process");

        for (i, (&src, &dst)) in input.iter().zip(block.samples().iter()).enumerate() {
            let expected = src * gain;
            assert_eq!(
                dst.to_bits(),
                expected.to_bits(),
                "gain={gain} sample={i} dst={dst} expected={expected}"
            );
        }
    }
}

#[test]
fn delay_is_exact_integer_shift() {
    const DELAY: usize = 17;
    const FRAMES: usize = 128;
    const CHANNELS: usize = 2;

    let mut rng = XorShift64::new(0xD31A_9000_0000_0017);
    let mut input = Vec::with_capacity(FRAMES * CHANNELS);
    for _ in 0..(FRAMES * CHANNELS) {
        input.push(rng.next_f32_signed());
    }

    let mut delay = DelayEffect::with_channels(DELAY, CHANNELS);
    // Calling process before prepare when delay > 0 must return an error.
    let mut uninit = Block::from_interleaved(FRAMES, CHANNELS, 48_000, input.clone()).expect("blk");
    let err = delay.process(&mut uninit).expect_err("unprepared delay");
    assert!(matches!(err, DspError::InvalidConfig(_)));

    delay.prepare(48_000, FRAMES).expect("prepare");
    let mut block = Block::from_interleaved(FRAMES, CHANNELS, 48_000, input.clone()).expect("blk");
    delay.process(&mut block).expect("process");

    for f in 0..FRAMES {
        for ch in 0..CHANNELS {
            let got = block.sample(f, ch).expect("sample");
            let expected = if f < DELAY {
                0.0f32
            } else {
                input[(f - DELAY) * CHANNELS + ch]
            };
            assert_eq!(
                got.to_bits(),
                expected.to_bits(),
                "frame={f} ch={ch} got={got} expected={expected}"
            );
        }
    }

    // Zero-sample delay must be a zero-allocation pass-through without panicking.
    let mut zero_delay = DelayEffect::new(0);
    zero_delay.prepare(48_000, FRAMES).expect("prepare zero");
    let mut pass = Block::from_interleaved(FRAMES, CHANNELS, 48_000, input.clone()).expect("blk");
    zero_delay.process(&mut pass).expect("process zero");
    assert_eq!(pass.samples(), input.as_slice());
}

#[test]
fn biquad_lowpass_matches_rbj_formula() {
    let sr = 48_000.0f64;
    let cutoff = 1_000.0f64;
    let q = core::f64::consts::FRAC_1_SQRT_2;

    let coeffs = BiquadCoeffs::lowpass_rbj(sr, cutoff, q).expect("valid rbj coeffs");

    // Independent closed-form RBJ computation.
    let w0 = 2.0 * PI * cutoff / sr;
    let cos_w0 = w0.cos();
    let alpha = w0.sin() / (2.0 * q);
    let a0 = 1.0 + alpha;
    let exp_b0 = ((1.0 - cos_w0) * 0.5) / a0;
    let exp_b1 = (1.0 - cos_w0) / a0;
    let exp_b2 = exp_b0;
    let exp_a1 = (-2.0 * cos_w0) / a0;
    let exp_a2 = (1.0 - alpha) / a0;

    assert!((coeffs.b0 - exp_b0).abs() <= 1e-12);
    assert!((coeffs.b1 - exp_b1).abs() <= 1e-12);
    assert!((coeffs.b2 - exp_b2).abs() <= 1e-12);
    assert!((coeffs.a1 - exp_a1).abs() <= 1e-12);
    assert!((coeffs.a2 - exp_a2).abs() <= 1e-12);

    assert!((coeffs.dc_gain() - 1.0).abs() <= 1e-12);
    assert!(coeffs.nyquist_gain().abs() <= 1e-12);

    // Filter step response settles to 1.0 at DC.
    let mut fx = BiquadEffect::new(cutoff, q).expect("valid biquad");
    fx.prepare(48_000, 512).expect("prepare");
    let mut dc_block = Block::from_interleaved(512, 1, 48_000, vec![1.0; 512]).expect("dc block");
    fx.process(&mut dc_block).expect("process dc");
    let last = dc_block.sample(511, 0).expect("last sample");
    assert!((last - 1.0).abs() < 1e-4, "DC step settled to {last}");

    assert!(BiquadCoeffs::lowpass_rbj(48_000.0, 24_000.0, q).is_err());
    assert!(BiquadCoeffs::lowpass_rbj(48_000.0, 0.0, q).is_err());
    assert!(BiquadCoeffs::lowpass_rbj(48_000.0, 1000.0, 0.0).is_err());
}
