use std::f64::consts::PI;

use audio_device::dc_blocker::{DcBlocker, DcBlockerError};

const FS: f32 = 48_000.0;

/// Deterministic xorshift32 pseudo-random signal in `[-1.0, 1.0)`.
fn deterministic_noise(len: usize, mut seed: u32) -> Vec<f32> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0) as f32
        })
        .collect()
}

/// Computes deterministic sequential `f64` RMS over `samples`.
fn rms(samples: &[f32]) -> f64 {
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt()
}

/// Generates a mono sine wave of `len` samples at `freq_hz` and `sample_rate_hz`.
fn sine_wave(len: usize, freq_hz: f64, sample_rate_hz: f64, amplitude: f64) -> Vec<f32> {
    (0..len)
        .map(|n| (amplitude * (2.0 * PI * freq_hz * n as f64 / sample_rate_hz).sin()) as f32)
        .collect()
}

/// Asserts two slices are bitwise identical (including `-0.0` vs `+0.0` and `NaN` payloads).
fn assert_bits_eq(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "slice lengths differ");
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            e.to_bits(),
            "sample mismatch at index {i}: actual={a} ({:#010x}) != expected={e} ({:#010x})",
            a.to_bits(),
            e.to_bits()
        );
    }
}

#[test]
fn pole_value_48khz_20hz() {
    let blocker = DcBlocker::new(FS, 20.0, 1).expect("valid 48kHz / 20Hz config");
    let expected = (-2.0 * PI * 20.0 / f64::from(FS)).exp() as f32;
    let r = blocker.pole();
    assert!(r > 0.0 && r < 1.0, "pole must lie strictly in (0, 1): {r}");
    assert!(
        (r - expected).abs() <= 1e-7,
        "pole {r} differs from expected {expected}"
    );
    assert_eq!(blocker.channels(), 1);
}

#[test]
fn pole_monotonically_decreases_with_cutoff() {
    let cutoffs = [5.0_f32, 20.0, 100.0, 1_000.0, 10_000.0, 20_000.0];
    let mut prev = 1.0_f32;
    for &fc in &cutoffs {
        let blocker = DcBlocker::new(FS, fc, 4).expect("valid cutoff");
        let r = blocker.pole();
        assert!(
            r > 0.0 && r < prev,
            "expected pole({fc}) = {r} to be in (0, {prev})"
        );
        assert_eq!(blocker.channels(), 4);
        prev = r;
    }
}

#[test]
fn dc_removal_on_constant_input() {
    let fc = 20.0_f32;
    let tau = f64::from(FS) / (2.0 * PI * f64::from(fc));
    let n_5tau = (5.0 * tau).ceil() as usize;
    let n_7tau = (7.0 * tau).ceil() as usize;
    let n_10tau = (10.0 * tau).ceil() as usize;

    for &dc in &[1.0_f32, -0.75_f32, 3.25_f32] {
        let mut blocker = DcBlocker::new(FS, fc, 1).unwrap();
        let mut buf = vec![dc; n_10tau + 1];
        blocker.process_interleaved(&mut buf).unwrap();

        // Exact analytical decay: y[n] = r^n * dc.
        // At 5*tau: r^(5*tau) = exp(-5) ≈ 0.006738 (< 1e-2).
        let expected_5tau = f64::from(dc) * (-5.0_f64).exp();
        assert!(
            (f64::from(buf[n_5tau]) - expected_5tau).abs() < 1e-3 * f64::from(dc.abs()),
            "at 5*tau ({n_5tau}): got {}, expected ~{expected_5tau}",
            buf[n_5tau]
        );
        assert!(buf[n_5tau].abs() < 1e-2 * dc.abs());

        // At 7*tau (ln(1000) ≈ 6.91): |y| < 1e-3 * |x|.
        assert!(
            buf[n_7tau].abs() < 1e-3 * dc.abs(),
            "at 7*tau ({n_7tau}): |{}| >= 1e-3 * {}",
            buf[n_7tau],
            dc.abs()
        );

        // At 10*tau: |y| < 1e-4 * |x|.
        assert!(
            buf[n_10tau].abs() < 1e-4 * dc.abs(),
            "at 10*tau ({n_10tau}): |{}| >= 1e-4 * {}",
            buf[n_10tau],
            dc.abs()
        );
    }
}

#[test]
fn step_response_first_sample_equals_step() {
    for &step in &[1.0_f32, -0.5, 0.125, -2.5] {
        let mut blocker = DcBlocker::new(FS, 20.0, 1).unwrap();
        let r = blocker.pole();
        let mut buf = vec![step; 4];
        blocker.process_interleaved(&mut buf).unwrap();

        assert_eq!(buf[0].to_bits(), step.to_bits());
        assert_eq!(buf[1].to_bits(), (r * step).to_bits());
        assert_eq!(buf[2].to_bits(), (r * buf[1]).to_bits());
        assert_eq!(buf[3].to_bits(), (r * buf[2]).to_bits());
    }

    // Stereo with distinct per-channel step sizes.
    let mut stereo = DcBlocker::new(FS, 30.0, 2).unwrap();
    let mut buf = vec![0.8_f32, -0.4, 0.8, -0.4];
    stereo.process_interleaved(&mut buf).unwrap();
    assert_eq!(buf[0].to_bits(), 0.8_f32.to_bits());
    assert_eq!(buf[1].to_bits(), (-0.4_f32).to_bits());
}

#[test]
fn sine_1khz_passes_near_unity_gain() {
    // For fc = 10 Hz at 48 kHz, analytic |H(1 kHz)| ≈ 1.000605 (within ±1e-3 of 1.0).
    for &fc in &[5.0_f32, 10.0_f32] {
        let mut blocker = DcBlocker::new(FS, fc, 1).unwrap();
        // 48 samples per 1 kHz cycle; settle for 2 seconds (96,000 samples), measure over 100 cycles.
        let settle = 96_000;
        let measure = 4_800;
        let input = sine_wave(settle + measure, 1_000.0, f64::from(FS), 0.5);
        let mut output = input.clone();
        blocker.process_interleaved(&mut output).unwrap();

        let in_rms = rms(&input[settle..]);
        let out_rms = rms(&output[settle..]);
        let gain = out_rms / in_rms;
        assert!(
            (gain - 1.0).abs() < 1e-3,
            "fc={fc}: measured 1 kHz gain {gain} outside 1.0 ± 1e-3"
        );
    }

    // Also verify 20 Hz cutoff at 1 kHz matches its analytic magnitude closely.
    let mut blocker_20 = DcBlocker::new(FS, 20.0, 1).unwrap();
    let settle = 48_000;
    let measure = 4_800;
    let input = sine_wave(settle + measure, 1_000.0, f64::from(FS), 0.5);
    let mut output = input.clone();
    blocker_20.process_interleaved(&mut output).unwrap();
    let gain = rms(&output[settle..]) / rms(&input[settle..]);
    let analytic = f64::from(blocker_20.magnitude_at(1_000.0, FS));
    assert!(
        (gain - analytic).abs() < 1e-4,
        "20 Hz cutoff at 1 kHz: measured {gain} vs analytic {analytic}"
    );
}

#[test]
fn analytic_magnitude_matches_measured_rms_ratio() {
    let cases = [
        (
            20.0_f32,
            &[10.0_f64, 20.0, 50.0, 200.0, 1_000.0, 6_000.0, 16_000.0][..],
        ),
        (200.0_f32, &[50.0_f64, 200.0, 500.0, 2_000.0, 12_000.0][..]),
    ];

    for (fc, freqs) in cases {
        let tau = f64::from(FS) / (2.0 * PI * f64::from(fc));
        // Settle for at least 12 time constants so startup transient is < 1e-5.
        let settle = (12.0 * tau).ceil() as usize;

        for &freq in freqs {
            // Measure over an exact integer number of cycles (at least 0.2 s) so RMS has no window leakage.
            let cycles = (freq * 0.2).max(4.0).round();
            let measure = ((cycles * f64::from(FS) / freq).round() as usize).max(48);

            let input = sine_wave(settle + measure, freq, f64::from(FS), 0.5);
            let mut output = input.clone();
            let mut blocker = DcBlocker::new(FS, fc, 1).unwrap();
            blocker.process_interleaved(&mut output).unwrap();

            let measured = rms(&output[settle..]) / rms(&input[settle..]);
            let analytic = f64::from(blocker.magnitude_at(freq as f32, FS));
            assert!(
                (measured - analytic).abs() < 5e-4,
                "fc={fc} freq={freq}: measured RMS ratio {measured} != analytic {analytic}"
            );
        }
    }
}

#[test]
fn dc_gain_is_zero() {
    for &fc in &[5.0_f32, 20.0, 200.0, 5_000.0] {
        let blocker = DcBlocker::new(FS, fc, 2).unwrap();
        assert_eq!(blocker.magnitude_at(0.0, FS), 0.0);
        assert_eq!(blocker.magnitude_at(-0.0, FS), 0.0);
    }
}

#[test]
fn nyquist_gain_equals_two_over_one_plus_r() {
    for &fc in &[5.0_f32, 20.0, 500.0, 5_000.0, 15_000.0] {
        let mut blocker = DcBlocker::new(FS, fc, 1).unwrap();
        let r = blocker.pole();
        let expected = 2.0_f32 / (1.0_f32 + r);
        let analytic = blocker.magnitude_at(FS * 0.5, FS);
        assert!(
            (analytic - expected).abs() < 1e-6,
            "fc={fc}: analytic Nyquist gain {analytic} != 2/(1+r) = {expected}"
        );

        // Verify steady-state time-domain Nyquist response (+1, -1, +1, -1, ...).
        let tau = f64::from(FS) / (2.0 * PI * f64::from(fc));
        let settle = ((15.0 * tau).ceil() as usize).max(256) * 2;
        let mut buf: Vec<f32> = (0..settle + 64)
            .map(|n| if n % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        blocker.process_interleaved(&mut buf).unwrap();
        let tail_amp = buf[settle..].iter().map(|s| s.abs()).sum::<f32>() / 64.0;
        assert!(
            (tail_amp - expected).abs() < 1e-4,
            "fc={fc}: time-domain Nyquist amp {tail_amp} != {expected}"
        );
    }
}

#[test]
fn cutoff_frequency_near_minus_3db() {
    let expected = std::f32::consts::FRAC_1_SQRT_2;
    for &fc in &[10.0_f32, 20.0, 50.0, 100.0] {
        let blocker = DcBlocker::new(FS, fc, 1).unwrap();
        let mag = blocker.magnitude_at(fc, FS);
        assert!(
            (mag - expected).abs() < 5e-3,
            "fc={fc}: magnitude at cutoff {mag} not near 1/sqrt(2) ({expected})"
        );
    }
}

#[test]
fn magnitude_at_invalid_inputs_return_nan() {
    let blocker = DcBlocker::new(FS, 20.0, 1).unwrap();

    assert!(blocker.magnitude_at(f32::NAN, FS).is_nan());
    assert!(blocker.magnitude_at(f32::INFINITY, FS).is_nan());
    assert!(blocker.magnitude_at(f32::NEG_INFINITY, FS).is_nan());

    assert!(blocker.magnitude_at(1_000.0, f32::NAN).is_nan());
    assert!(blocker.magnitude_at(1_000.0, f32::INFINITY).is_nan());
    assert!(blocker.magnitude_at(1_000.0, f32::NEG_INFINITY).is_nan());
    assert!(blocker.magnitude_at(1_000.0, 0.0).is_nan());
    assert!(blocker.magnitude_at(1_000.0, -0.0).is_nan());
    assert!(blocker.magnitude_at(1_000.0, -FS).is_nan());

    // Even symmetry for negative frequencies.
    assert_eq!(
        blocker.magnitude_at(-1_000.0, FS).to_bits(),
        blocker.magnitude_at(1_000.0, FS).to_bits()
    );
}

#[test]
fn channel_independence_stereo_and_multichannel() {
    // Stereo: signal + DC on L, silence on R -> R stays strictly 0.0.
    let mut stereo = DcBlocker::new(FS, 20.0, 2).unwrap();
    let frames = 2_000;
    let l_signal: Vec<f32> = deterministic_noise(frames, 0x1234_5678)
        .into_iter()
        .map(|s| s + 0.5)
        .collect();
    let mut interleaved = vec![0.0_f32; frames * 2];
    for i in 0..frames {
        interleaved[i * 2] = l_signal[i];
        interleaved[i * 2 + 1] = 0.0;
    }
    stereo.process_interleaved(&mut interleaved).unwrap();

    for i in 0..frames {
        assert_eq!(
            interleaved[i * 2 + 1].to_bits(),
            0.0_f32.to_bits(),
            "R channel polluted at frame {i}"
        );
    }

    // 6-channel interleaved matches 6 independent mono blockers bitwise.
    let channels = 6;
    let frames = 512;
    let mut multi = DcBlocker::new(FS, 35.0, channels).unwrap();
    let mut monos: Vec<DcBlocker> = (0..channels)
        .map(|_| DcBlocker::new(FS, 35.0, 1).unwrap())
        .collect();

    let mut per_ch: Vec<Vec<f32>> = (0..channels)
        .map(|ch| {
            deterministic_noise(frames, 0xA000_0001 + ch as u32 * 97)
                .into_iter()
                .map(|s| s + (ch as f32 - 2.5) * 0.3)
                .collect()
        })
        .collect();

    let mut buf = vec![0.0_f32; frames * channels];
    for f in 0..frames {
        for ch in 0..channels {
            buf[f * channels + ch] = per_ch[ch][f];
        }
    }

    multi.process_interleaved(&mut buf).unwrap();
    for ch in 0..channels {
        monos[ch].process_interleaved(&mut per_ch[ch]).unwrap();
    }

    for f in 0..frames {
        for ch in 0..channels {
            assert_eq!(
                buf[f * channels + ch].to_bits(),
                per_ch[ch][f].to_bits(),
                "channel {ch} frame {f} diverged from mono reference"
            );
        }
    }
}

#[test]
fn split_buffer_matches_oneshot_bitwise() {
    let channels = 3;
    let frames = 1_000;
    let input = deterministic_noise(frames * channels, 0xCAFE_BABE);

    let mut oneshot = DcBlocker::new(FS, 25.0, channels).unwrap();
    let mut oneshot_buf = input.clone();
    oneshot.process_interleaved(&mut oneshot_buf).unwrap();

    let mut split = DcBlocker::new(FS, 25.0, channels).unwrap();
    let mut split_buf = input;
    let chunk_frames = [0, 1, 7, 13, 64, 1, 255, 19, 128];
    let mut offset = 0;
    let mut idx = 0;
    while offset < split_buf.len() {
        let f = chunk_frames[idx % chunk_frames.len()];
        idx += 1;
        let len = (f * channels).min(split_buf.len() - offset);
        split
            .process_interleaved(&mut split_buf[offset..offset + len])
            .unwrap();
        offset += len;
    }

    assert_bits_eq(&split_buf, &oneshot_buf);
}

#[test]
fn reset_clears_state_and_restores_fresh_response() {
    let channels = 2;
    let mut blocker = DcBlocker::new(FS, 20.0, channels).unwrap();
    let expected_pole = blocker.pole();

    // Dirty internal state with a large DC + noise burst.
    let mut warmup: Vec<f32> = deterministic_noise(400, 0x9999_0001)
        .into_iter()
        .map(|s| s + 2.0)
        .collect();
    blocker.process_interleaved(&mut warmup).unwrap();

    blocker.reset();
    assert_eq!(blocker.pole().to_bits(), expected_pole.to_bits());
    assert_eq!(blocker.channels(), channels);

    let signal = deterministic_noise(300, 0x4242_1337);
    let mut after_reset = signal.clone();
    blocker.process_interleaved(&mut after_reset).unwrap();

    let mut fresh = DcBlocker::new(FS, 20.0, channels).unwrap();
    let mut fresh_out = signal;
    fresh.process_interleaved(&mut fresh_out).unwrap();

    assert_bits_eq(&after_reset, &fresh_out);
}

#[test]
fn empty_buffer_is_ok_and_preserves_state() {
    let channels = 4;
    let mut a = DcBlocker::new(FS, 20.0, channels).unwrap();
    let mut b = DcBlocker::new(FS, 20.0, channels).unwrap();

    // Empty buffer on fresh filter.
    assert_eq!(a.process_interleaved(&mut []), Ok(()));

    let mut part1_a = deterministic_noise(120, 0x1111_2222);
    let mut part1_b = part1_a.clone();
    a.process_interleaved(&mut part1_a).unwrap();
    b.process_interleaved(&mut part1_b).unwrap();

    // Empty buffer mid-stream must not perturb state.
    assert_eq!(a.process_interleaved(&mut []), Ok(()));

    let mut part2_a = deterministic_noise(120, 0x3333_4444);
    let mut part2_b = part2_a.clone();
    a.process_interleaved(&mut part2_a).unwrap();
    b.process_interleaved(&mut part2_b).unwrap();

    assert_bits_eq(&part1_a, &part1_b);
    assert_bits_eq(&part2_a, &part2_b);
}

#[test]
fn error_non_finite_parameters() {
    let bad_values = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for &bad in &bad_values {
        assert_eq!(DcBlocker::new(bad, 20.0, 2), Err(DcBlockerError::NonFinite));
        assert_eq!(DcBlocker::new(FS, bad, 2), Err(DcBlockerError::NonFinite));
        assert_eq!(DcBlocker::new(bad, bad, 0), Err(DcBlockerError::NonFinite));
    }
}

#[test]
fn error_bad_sample_rate() {
    for &fs in &[0.0_f32, -0.0, -1.0, -48_000.0] {
        assert_eq!(
            DcBlocker::new(fs, 20.0, 2),
            Err(DcBlockerError::BadSampleRate)
        );
    }
}

#[test]
fn error_bad_cutoff() {
    for &fc in &[0.0_f32, -0.0, -20.0, FS * 0.5, FS * 0.5 + 1.0, FS, 1e-12] {
        assert_eq!(
            DcBlocker::new(FS, fc, 2),
            Err(DcBlockerError::BadCutoff),
            "expected BadCutoff for fc={fc}"
        );
    }
}

#[test]
fn error_zero_channels() {
    assert_eq!(
        DcBlocker::new(FS, 20.0, 0),
        Err(DcBlockerError::ZeroChannels)
    );
}

#[test]
fn error_frame_misaligned_leaves_buffer_and_state_unchanged() {
    let channels = 4;
    let mut tested = DcBlocker::new(FS, 20.0, channels).unwrap();
    let mut reference = DcBlocker::new(FS, 20.0, channels).unwrap();

    // Establish non-zero internal state in both filters.
    let mut warmup_a = deterministic_noise(80, 0xDEAD_BEEF);
    let mut warmup_b = warmup_a.clone();
    tested.process_interleaved(&mut warmup_a).unwrap();
    reference.process_interleaved(&mut warmup_b).unwrap();

    // Try several misaligned buffer lengths.
    for &bad_len in &[1_usize, 2, 3, 5, 6, 7, 9] {
        let mut buf = deterministic_noise(bad_len, 0xFACE_0000 + bad_len as u32);
        let before = buf.clone();
        let err = tested.process_interleaved(&mut buf);
        assert_eq!(
            err,
            Err(DcBlockerError::FrameMisaligned {
                len: bad_len,
                channels,
            })
        );
        assert_bits_eq(&buf, &before);
    }

    // Verify internal state was completely untouched by comparing subsequent output bitwise.
    let mut follow_a = deterministic_noise(160, 0x5555_AAAA);
    let mut follow_b = follow_a.clone();
    tested.process_interleaved(&mut follow_a).unwrap();
    reference.process_interleaved(&mut follow_b).unwrap();
    assert_bits_eq(&follow_a, &follow_b);
}

#[test]
fn non_finite_buffer_samples_propagate_without_panic() {
    for &bad_sample in &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut stereo = DcBlocker::new(FS, 20.0, 2).unwrap();
        let mut mono_r = DcBlocker::new(FS, 20.0, 1).unwrap();

        let frames = 16;
        let r_input = deterministic_noise(frames, 0x7777_8888);
        let mut buf = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            buf[i * 2] = if i == 3 { bad_sample } else { 0.25 };
            buf[i * 2 + 1] = r_input[i];
        }

        // Must return Ok(()) and never panic.
        stereo.process_interleaved(&mut buf).unwrap();

        let mut r_expected = r_input;
        mono_r.process_interleaved(&mut r_expected).unwrap();

        // L channel propagates non-finite values from frame 3 onward.
        for i in 0..3 {
            assert!(buf[i * 2].is_finite(), "L frame {i} should still be finite");
        }
        for i in 3..frames {
            assert!(
                !buf[i * 2].is_finite(),
                "L frame {i} should propagate non-finite value for {bad_sample}"
            );
        }

        // R channel is completely unaffected and matches clean mono reference bitwise.
        for i in 0..frames {
            assert_eq!(
                buf[i * 2 + 1].to_bits(),
                r_expected[i].to_bits(),
                "R frame {i} was affected by non-finite sample on L"
            );
        }

        // reset() recovers finite operation on all channels.
        stereo.reset();
        let mut clean = vec![0.5_f32; 8];
        stereo.process_interleaved(&mut clean).unwrap();
        assert!(clean.iter().all(|s| s.is_finite()));
    }
}

#[test]
fn removes_dc_offset_from_sine_wave() {
    let fc = 10.0_f32;
    let dc_offset = 0.6_f64;
    let ac_amp = 0.25_f64;
    let settle = 96_000;
    let measure = 48_000; // exact integer cycles for 440 Hz at 48 kHz (440 cycles)

    let input: Vec<f32> = (0..settle + measure)
        .map(|n| (dc_offset + ac_amp * (2.0 * PI * 440.0 * n as f64 / f64::from(FS)).sin()) as f32)
        .collect();
    let mut output = input.clone();

    let mut blocker = DcBlocker::new(FS, fc, 1).unwrap();
    blocker.process_interleaved(&mut output).unwrap();

    let tail = &output[settle..];
    let mean: f64 = tail.iter().map(|&s| f64::from(s)).sum::<f64>() / tail.len() as f64;
    assert!(mean.abs() < 1e-4, "residual DC mean {mean} too large");

    let expected_ac_rms =
        ac_amp * std::f64::consts::FRAC_1_SQRT_2 * f64::from(blocker.magnitude_at(440.0, FS));
    let measured_rms = rms(tail);
    assert!(
        (measured_rms - expected_ac_rms).abs() < 1e-4,
        "AC RMS {measured_rms} != expected {expected_ac_rms}"
    );
}

#[test]
fn determinism_across_repeated_runs() {
    let channels = 5;
    let input = deterministic_noise(2_500, 0x0BAD_F00D);

    let mut run1 = DcBlocker::new(44_100.0, 18.5, channels).unwrap();
    let mut run2 = DcBlocker::new(44_100.0, 18.5, channels).unwrap();

    assert_eq!(run1.pole().to_bits(), run2.pole().to_bits());
    for &f in &[0.0_f32, 18.5, 100.0, 1_000.0, 10_000.0, 22_050.0] {
        assert_eq!(
            run1.magnitude_at(f, 44_100.0).to_bits(),
            run2.magnitude_at(f, 44_100.0).to_bits()
        );
    }

    let mut out1 = input.clone();
    let mut out2 = input;
    run1.process_interleaved(&mut out1).unwrap();
    run2.process_interleaved(&mut out2).unwrap();
    assert_bits_eq(&out1, &out2);
}

#[test]
fn error_display_and_std_error_impl() {
    let errors = [
        DcBlockerError::NonFinite,
        DcBlockerError::BadSampleRate,
        DcBlockerError::BadCutoff,
        DcBlockerError::ZeroChannels,
        DcBlockerError::FrameMisaligned {
            len: 5,
            channels: 2,
        },
    ];
    for err in errors {
        let dyn_err: &dyn std::error::Error = &err;
        let msg = dyn_err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
    }
    let misaligned_msg = DcBlockerError::FrameMisaligned {
        len: 7,
        channels: 4,
    }
    .to_string();
    assert!(misaligned_msg.contains('7') && misaligned_msg.contains('4'));
}

#[test]
fn exact_difference_equation_reference() {
    let channels = 2;
    let frames = 256;
    let mut blocker = DcBlocker::new(FS, 40.0, channels).unwrap();
    let r = blocker.pole();

    let input = deterministic_noise(frames * channels, 0xABCD_1234);
    let mut actual = input.clone();
    blocker.process_interleaved(&mut actual).unwrap();

    // Direct scalar reference implementation of y[n] = x[n] - x[n-1] + r * y[n-1].
    let mut expected = vec![0.0_f32; frames * channels];
    let mut x1 = [0.0_f32; 2];
    let mut y1 = [0.0_f32; 2];
    for f in 0..frames {
        for ch in 0..channels {
            let idx = f * channels + ch;
            let x = input[idx];
            let y = x - x1[ch] + r * y1[ch];
            x1[ch] = x;
            y1[ch] = y;
            expected[idx] = y;
        }
    }

    assert_bits_eq(&actual, &expected);
}
