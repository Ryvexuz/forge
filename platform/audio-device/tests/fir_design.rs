use std::f64::consts::PI;

use audio_device::fir_design::{
    Fir, FirError, FirKind, MAX_TAPS, MIN_TAPS, Window, bessel_i0, design, magnitude_at, window,
};

fn db(mag: f64) -> f64 {
    20.0 * mag.max(1e-30).log10()
}

fn direct_convolve(taps: &[f64], input: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0_f32; input.len()];
    for (n, dst) in out.iter_mut().enumerate() {
        let mut acc = 0.0_f64;
        for (k, &h) in taps.iter().enumerate() {
            if n >= k {
                acc += h * f64::from(input[n - k]);
            }
        }
        *dst = acc as f32;
    }
    out
}

#[test]
fn window_rectangular_all_ones() {
    let w = window(Window::Rectangular, 31).expect("rectangular window");
    assert_eq!(w.len(), 31);
    for &v in &w {
        assert_eq!(v, 1.0);
    }
}

#[test]
fn window_hann_endpoints_center_and_symmetry() {
    let n = 51;
    let w = window(Window::Hann, n).expect("hann window");
    assert_eq!(w.len(), n);
    assert!(w[0].abs() <= 1e-15, "start={}", w[0]);
    assert!(w[n - 1].abs() <= 1e-15, "end={}", w[n - 1]);
    assert!((w[n / 2] - 1.0).abs() <= 1e-15, "center={}", w[n / 2]);
    for i in 0..n {
        assert!((w[i] - w[n - 1 - i]).abs() <= 1e-15);
    }
}

#[test]
fn window_hamming_endpoints_center_and_symmetry() {
    let n = 51;
    let w = window(Window::Hamming, n).expect("hamming window");
    assert_eq!(w.len(), n);
    assert!((w[0] - 0.08).abs() <= 1e-15, "start={}", w[0]);
    assert!((w[n - 1] - 0.08).abs() <= 1e-15, "end={}", w[n - 1]);
    assert!((w[n / 2] - 1.0).abs() <= 1e-15, "center={}", w[n / 2]);
    for i in 0..n {
        assert!((w[i] - w[n - 1 - i]).abs() <= 1e-15);
    }
}

#[test]
fn window_blackman_endpoints_center_and_symmetry() {
    let n = 51;
    let w = window(Window::Blackman, n).expect("blackman window");
    assert_eq!(w.len(), n);
    assert!(w[0].abs() <= 1e-14, "start={}", w[0]);
    assert!(w[n - 1].abs() <= 1e-14, "end={}", w[n - 1]);
    assert!((w[n / 2] - 1.0).abs() <= 1e-15, "center={}", w[n / 2]);
    for i in 0..n {
        assert!((w[i] - w[n - 1 - i]).abs() <= 1e-15);
    }
}

#[test]
fn window_kaiser_beta_zero_equals_rectangular() {
    let n = 65;
    let rect = window(Window::Rectangular, n).expect("rectangular");
    let kaiser0 = window(Window::Kaiser { beta: 0.0 }, n).expect("kaiser beta=0");
    assert_eq!(rect.len(), kaiser0.len());
    for (r, k) in rect.iter().zip(kaiser0.iter()) {
        assert!((r - k).abs() <= 1e-15);
    }
}

#[test]
fn window_kaiser_positive_beta_shape_and_symmetry() {
    for &beta in &[3.0, 5.0, 8.6] {
        let n = 61;
        let w = window(Window::Kaiser { beta }, n).expect("kaiser window");
        let expected_end = 1.0 / bessel_i0(beta);
        assert!(
            (w[0] - expected_end).abs() <= 1e-15,
            "beta={beta} start={} expected={expected_end}",
            w[0]
        );
        assert!(
            (w[n - 1] - expected_end).abs() <= 1e-15,
            "beta={beta} end={} expected={expected_end}",
            w[n - 1]
        );
        assert!(
            (w[n / 2] - 1.0).abs() <= 1e-15,
            "beta={beta} center={}",
            w[n / 2]
        );
        for i in 0..n {
            assert!((w[i] - w[n - 1 - i]).abs() <= 1e-15);
        }
        // Monotonically non-decreasing from left edge to center.
        for i in 0..(n / 2) {
            assert!(w[i] <= w[i + 1]);
        }
    }
}

#[test]
fn window_single_sample_returns_one() {
    let windows = [
        Window::Rectangular,
        Window::Hann,
        Window::Hamming,
        Window::Blackman,
        Window::Kaiser { beta: 6.0 },
    ];
    for win in windows {
        let w = window(win, 1).expect("n=1 window");
        assert_eq!(w, vec![1.0]);
    }
}

#[test]
fn bessel_i0_known_values_and_parity() {
    // Reference values from Abramowitz & Stegun / high-precision mpmath.
    let cases = [
        (0.0, 1.0_f64),
        (1.0, 1.266_065_877_752_008_4_f64),
        (2.0, 2.279_585_302_336_067_3_f64),
        (5.0, 27.239_871_823_604_442_f64),
        (10.0, 2_815.716_628_466_254_4_f64),
    ];
    for (x, expected) in cases {
        let got = bessel_i0(x);
        let rel_err = (got - expected).abs() / expected;
        assert!(
            rel_err <= 1e-14,
            "I0({x}) = {got}, expected {expected}, rel_err={rel_err}"
        );
        let neg = bessel_i0(-x);
        assert_eq!(got, neg, "I0 must be even at x={x}");
    }
    assert!(bessel_i0(f64::NAN).is_nan());
    assert!(bessel_i0(f64::INFINITY).is_nan());
}

#[test]
fn design_symmetry_all_kinds_and_windows() {
    let sr = 48_000.0;
    let kinds = [
        FirKind::LowPass { cutoff_hz: 4_000.0 },
        FirKind::HighPass { cutoff_hz: 4_000.0 },
        FirKind::BandPass {
            low_hz: 2_000.0,
            high_hz: 8_000.0,
        },
        FirKind::BandStop {
            low_hz: 2_000.0,
            high_hz: 8_000.0,
        },
    ];
    let windows = [
        Window::Rectangular,
        Window::Hann,
        Window::Hamming,
        Window::Blackman,
        Window::Kaiser { beta: 7.0 },
    ];
    for kind in kinds {
        for win in windows {
            let taps = design(kind, 101, sr, win).expect("valid design");
            assert_eq!(taps.len(), 101);
            for i in 0..taps.len() {
                assert!(
                    (taps[i] - taps[taps.len() - 1 - i]).abs() <= 1e-15,
                    "asymmetry for {kind:?} / {win:?} at {i}"
                );
            }
        }
    }
}

#[test]
fn lowpass_dc_gain_unity() {
    let sr = 48_000.0;
    let windows = [
        Window::Rectangular,
        Window::Hann,
        Window::Hamming,
        Window::Blackman,
        Window::Kaiser { beta: 6.5 },
    ];
    for &num_taps in &[3, 15, 101, 511] {
        for win in windows {
            let taps = design(FirKind::LowPass { cutoff_hz: 3_000.0 }, num_taps, sr, win)
                .expect("lowpass design");
            let sum: f64 = taps.iter().sum();
            let mag = magnitude_at(&taps, 0.0, sr);
            assert!(
                (sum - 1.0).abs() <= 1e-12,
                "sum={sum} taps={num_taps} win={win:?}"
            );
            assert!(
                (mag - 1.0).abs() <= 1e-12,
                "mag={mag} taps={num_taps} win={win:?}"
            );
        }
    }
}

#[test]
fn lowpass_blackman_stopband_attenuation_ge_50db() {
    let sr = 48_000.0;
    let cutoff = 4_000.0;
    let taps = design(
        FirKind::LowPass { cutoff_hz: cutoff },
        101,
        sr,
        Window::Blackman,
    )
    .expect("blackman lowpass");

    let dc = magnitude_at(&taps, 0.0, sr);
    let pass = magnitude_at(&taps, cutoff * 0.5, sr);
    let stop = magnitude_at(&taps, cutoff * 2.0, sr);

    assert!((dc - 1.0).abs() <= 1e-12);
    assert!((pass - 1.0).abs() <= 0.02, "passband gain={pass}");
    let stop_db = db(stop);
    assert!(
        stop_db <= -50.0,
        "expected >= 50 dB stopband attenuation at 2*cutoff, got {stop_db:.2} dB"
    );
}

#[test]
fn highpass_dc_rejection_and_nyquist_unity() {
    let sr = 48_000.0;
    let taps = design(
        FirKind::HighPass { cutoff_hz: 6_000.0 },
        101,
        sr,
        Window::Blackman,
    )
    .expect("blackman highpass");

    let dc = magnitude_at(&taps, 0.0, sr);
    let nyq = magnitude_at(&taps, sr * 0.5, sr);
    let pass = magnitude_at(&taps, 16_000.0, sr);

    assert!((nyq - 1.0).abs() <= 1e-12, "nyquist gain={nyq}");
    assert!(
        dc <= 1e-3,
        "expected DC near zero, got {dc} ({:.2} dB)",
        db(dc)
    );
    assert!((pass - 1.0).abs() <= 0.02, "passband gain={pass}");
}

#[test]
fn bandpass_center_unity_and_dc_nyquist_rejection() {
    let sr = 48_000.0;
    let low = 3_000.0;
    let high = 9_000.0;
    let center = 0.5 * (low + high);
    let taps = design(
        FirKind::BandPass {
            low_hz: low,
            high_hz: high,
        },
        101,
        sr,
        Window::Blackman,
    )
    .expect("bandpass");

    let center_mag = magnitude_at(&taps, center, sr);
    let dc_mag = magnitude_at(&taps, 0.0, sr);
    let nyq_mag = magnitude_at(&taps, sr * 0.5, sr);

    assert!((center_mag - 1.0).abs() <= 1e-12, "center={center_mag}");
    assert!(dc_mag <= 1e-3, "dc={dc_mag}");
    assert!(nyq_mag <= 1e-3, "nyq={nyq_mag}");
}

#[test]
fn bandstop_dc_unity_and_center_attenuation() {
    let sr = 48_000.0;
    let low = 4_000.0;
    let high = 10_000.0;
    let center = 0.5 * (low + high);
    let taps = design(
        FirKind::BandStop {
            low_hz: low,
            high_hz: high,
        },
        101,
        sr,
        Window::Blackman,
    )
    .expect("bandstop");

    let dc_mag = magnitude_at(&taps, 0.0, sr);
    let center_mag = magnitude_at(&taps, center, sr);
    let nyq_mag = magnitude_at(&taps, sr * 0.5, sr);

    assert!((dc_mag - 1.0).abs() <= 1e-12, "dc={dc_mag}");
    assert!((nyq_mag - 1.0).abs() <= 0.02, "nyq={nyq_mag}");
    let center_db = db(center_mag);
    assert!(
        center_db <= -45.0,
        "expected strong bandstop center attenuation, got {center_db:.2} dB"
    );
}

#[test]
fn kaiser_higher_beta_improves_stopband_attenuation() {
    let sr = 48_000.0;
    let cutoff = 4_000.0;
    let low_beta = design(
        FirKind::LowPass { cutoff_hz: cutoff },
        101,
        sr,
        Window::Kaiser { beta: 2.0 },
    )
    .expect("kaiser low beta");
    let high_beta = design(
        FirKind::LowPass { cutoff_hz: cutoff },
        101,
        sr,
        Window::Kaiser { beta: 8.6 },
    )
    .expect("kaiser high beta");

    let stop_low = magnitude_at(&low_beta, 12_000.0, sr);
    let stop_high = magnitude_at(&high_beta, 12_000.0, sr);
    assert!(
        stop_high < stop_low,
        "expected beta=8.6 ({:.2} dB) deeper than beta=2.0 ({:.2} dB)",
        db(stop_high),
        db(stop_low)
    );
    assert!(db(stop_high) <= -60.0);
}

#[test]
fn fir_impulse_response_equals_taps() {
    let taps = design(
        FirKind::LowPass { cutoff_hz: 5_000.0 },
        31,
        48_000.0,
        Window::Hamming,
    )
    .expect("design");
    let mut fir = Fir::new(taps.clone());
    assert_eq!(fir.taps(), taps.as_slice());

    for (k, &expected) in taps.iter().enumerate() {
        let x = if k == 0 { 1.0 } else { 0.0 };
        let y = fir.process_sample(x);
        assert!(
            (y - expected).abs() <= 1e-15,
            "impulse mismatch at k={k}: got {y}, expected {expected}"
        );
    }
    // Tail after N samples is strictly zero.
    for _ in 0..16 {
        assert_eq!(fir.process_sample(0.0), 0.0);
    }
}

#[test]
fn fir_block_split_invariance() {
    let sr = 48_000.0;
    let taps = design(
        FirKind::BandPass {
            low_hz: 1_000.0,
            high_hz: 6_000.0,
        },
        63,
        sr,
        Window::Hann,
    )
    .expect("bandpass");

    let input: Vec<f32> = (0..512)
        .map(|i| {
            let t = (i as f64) / sr;
            ((2.0 * PI * 440.0 * t).sin() * 0.4
                + (2.0 * PI * 3_500.0 * t).sin() * 0.5
                + (2.0 * PI * 14_000.0 * t).sin() * 0.3) as f32
        })
        .collect();

    let reference = direct_convolve(&taps, &input);

    for &block_size in &[1_usize, 7, 64, input.len()] {
        let mut fir = Fir::new(taps.clone());
        let mut out = vec![0.0_f32; input.len()];
        let mut offset = 0;
        while offset < input.len() {
            let end = (offset + block_size).min(input.len());
            fir.process_block(&input[offset..end], &mut out[offset..end]);
            offset = end;
        }
        assert_eq!(
            out.len(),
            reference.len(),
            "length mismatch for block_size={block_size}"
        );
        for (i, (&got, &want)) in out.iter().zip(reference.iter()).enumerate() {
            assert!(
                (got - want).abs() <= 1e-6,
                "block_size={block_size} sample {i}: got {got}, want {want}"
            );
        }
    }

    // All block splits must be bit-identical to full-block streaming through Fir.
    let mut full_fir = Fir::new(taps.clone());
    let mut full_out = vec![0.0_f32; input.len()];
    full_fir.process_block(&input, &mut full_out);

    for &block_size in &[1_usize, 7, 64] {
        let mut fir = Fir::new(taps.clone());
        let mut out = vec![0.0_f32; input.len()];
        let mut offset = 0;
        while offset < input.len() {
            let end = (offset + block_size).min(input.len());
            fir.process_block(&input[offset..end], &mut out[offset..end]);
            offset = end;
        }
        for (i, (&a, &b)) in out.iter().zip(full_out.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "bit mismatch for block_size={block_size} at sample {i}"
            );
        }
    }
}

#[test]
fn fir_reset_clears_state() {
    let taps = design(
        FirKind::LowPass { cutoff_hz: 3_000.0 },
        35,
        48_000.0,
        Window::Hamming,
    )
    .expect("design");
    let mut fir = Fir::new(taps.clone());

    // Prime with non-zero signal.
    for i in 0..100 {
        fir.process_sample((i as f64 * 0.13).sin());
    }
    fir.reset();

    // Impulse response after reset must exactly match taps again.
    let mut fresh = Fir::new(taps);
    for i in 0..64 {
        let x = if i == 0 { 1.0 } else { (i as f64 * 0.25).cos() };
        assert_eq!(
            fir.process_sample(x).to_bits(),
            fresh.process_sample(x).to_bits()
        );
    }
}

#[test]
fn fir_sine_passthrough_and_stopband_rejection() {
    let sr = 48_000.0;
    let cutoff = 4_000.0;
    let taps = design(
        FirKind::LowPass { cutoff_hz: cutoff },
        101,
        sr,
        Window::Blackman,
    )
    .expect("lowpass");

    // Passband sine at 1 kHz.
    let mut fir_pass = Fir::new(taps.clone());
    let mut peak_pass = 0.0_f64;
    for n in 0..600 {
        let x = (2.0 * PI * 1_000.0 * (n as f64) / sr).sin();
        let y = fir_pass.process_sample(x);
        if n >= 200 {
            peak_pass = peak_pass.max(y.abs());
        }
    }
    assert!(
        (peak_pass - 1.0).abs() <= 0.01,
        "passband sine peak={peak_pass}"
    );

    // Stopband sine at 10 kHz.
    let mut fir_stop = Fir::new(taps);
    let mut peak_stop = 0.0_f64;
    for n in 0..600 {
        let x = (2.0 * PI * 10_000.0 * (n as f64) / sr).sin();
        let y = fir_stop.process_sample(x);
        if n >= 200 {
            peak_stop = peak_stop.max(y.abs());
        }
    }
    assert!(
        db(peak_stop) <= -50.0,
        "stopband sine attenuation={:.2} dB",
        db(peak_stop)
    );
}

#[test]
fn fir_mismatched_block_lengths_no_panic() {
    let taps = design(
        FirKind::LowPass { cutoff_hz: 4_000.0 },
        15,
        48_000.0,
        Window::Hann,
    )
    .expect("design");
    let mut fir = Fir::new(taps.clone());

    // input shorter than output: only input.len() samples written, sentinel untouched.
    let short_in = [1.0_f32, 0.5, -0.25];
    let mut long_out = [99.0_f32; 6];
    fir.process_block(&short_in, &mut long_out);
    assert_eq!(long_out[3], 99.0);
    assert_eq!(long_out[4], 99.0);
    assert_eq!(long_out[5], 99.0);
    assert!((long_out[0] - taps[0] as f32).abs() <= 1e-6);

    // input longer than output: only output.len() samples processed.
    fir.reset();
    let long_in = [1.0_f32, 0.0, 0.0, 0.0, 0.0];
    let mut short_out = [0.0_f32; 2];
    fir.process_block(&long_in, &mut short_out);
    assert!((short_out[0] - taps[0] as f32).abs() <= 1e-6);
    assert!((short_out[1] - taps[1] as f32).abs() <= 1e-6);

    // Empty slices do not panic.
    fir.process_block(&[], &mut short_out);
    fir.process_block(&long_in, &mut []);
}

#[test]
fn fir_empty_taps_and_non_finite_input_safe() {
    let mut empty = Fir::new(Vec::new());
    assert_eq!(empty.process_sample(1.0), 0.0);
    let mut out = [42.0_f32; 4];
    empty.process_block(&[1.0, 2.0, 3.0, 4.0], &mut out);
    assert_eq!(out, [0.0; 4]);
    empty.reset();

    let taps = design(
        FirKind::LowPass { cutoff_hz: 2_000.0 },
        11,
        48_000.0,
        Window::Hamming,
    )
    .expect("design");
    let mut fir = Fir::new(taps);
    assert!(fir.process_sample(f64::NAN).is_finite());
    assert!(fir.process_sample(f64::INFINITY).is_finite());
    assert!(fir.process_sample(f64::NEG_INFINITY).is_finite());
    for _ in 0..20 {
        assert!(fir.process_sample(0.5).is_finite());
    }
}

#[test]
fn error_invalid_sample_rate() {
    let bad_rates = [
        0.0,
        -1.0,
        -48_000.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for sr in bad_rates {
        let err = design(
            FirKind::LowPass { cutoff_hz: 1_000.0 },
            31,
            sr,
            Window::Hann,
        )
        .unwrap_err();
        assert_eq!(err, FirError::InvalidSampleRate, "sr={sr}");
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn error_invalid_taps() {
    assert_eq!(window(Window::Hann, 0).unwrap_err(), FirError::InvalidTaps);

    for bad_taps in [0, 1, 2, 4, 100, MAX_TAPS + 1, MAX_TAPS + 2] {
        let err = design(
            FirKind::LowPass { cutoff_hz: 1_000.0 },
            bad_taps,
            48_000.0,
            Window::Hann,
        )
        .unwrap_err();
        assert_eq!(err, FirError::InvalidTaps, "taps={bad_taps}");
    }
    assert!(!FirError::InvalidTaps.to_string().is_empty());
}

#[test]
fn error_cutoff_out_of_range() {
    let sr = 48_000.0;
    let nyq = sr * 0.5;
    let bad_kinds = [
        FirKind::LowPass { cutoff_hz: 0.0 },
        FirKind::LowPass { cutoff_hz: -100.0 },
        FirKind::LowPass { cutoff_hz: nyq },
        FirKind::LowPass {
            cutoff_hz: nyq + 1.0,
        },
        FirKind::HighPass { cutoff_hz: 0.0 },
        FirKind::HighPass { cutoff_hz: nyq },
        FirKind::BandPass {
            low_hz: 0.0,
            high_hz: 4_000.0,
        },
        FirKind::BandPass {
            low_hz: 1_000.0,
            high_hz: nyq,
        },
        FirKind::BandStop {
            low_hz: -10.0,
            high_hz: 4_000.0,
        },
        FirKind::BandStop {
            low_hz: 1_000.0,
            high_hz: nyq + 100.0,
        },
    ];
    for kind in bad_kinds {
        let err = design(kind, 31, sr, Window::Hann).unwrap_err();
        assert_eq!(err, FirError::CutoffOutOfRange, "kind={kind:?}");
    }
    assert!(!FirError::CutoffOutOfRange.to_string().is_empty());
}

#[test]
fn error_band_order() {
    let sr = 48_000.0;
    let bad_kinds = [
        FirKind::BandPass {
            low_hz: 4_000.0,
            high_hz: 4_000.0,
        },
        FirKind::BandPass {
            low_hz: 6_000.0,
            high_hz: 4_000.0,
        },
        FirKind::BandStop {
            low_hz: 4_000.0,
            high_hz: 4_000.0,
        },
        FirKind::BandStop {
            low_hz: 8_000.0,
            high_hz: 2_000.0,
        },
    ];
    for kind in bad_kinds {
        let err = design(kind, 31, sr, Window::Hann).unwrap_err();
        assert_eq!(err, FirError::BandOrder, "kind={kind:?}");
    }
    assert!(!FirError::BandOrder.to_string().is_empty());
}

#[test]
fn error_non_finite_and_negative_kaiser_beta() {
    let sr = 48_000.0;

    for beta in [
        -0.001,
        -5.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1000.0,
    ] {
        assert_eq!(
            window(Window::Kaiser { beta }, 31).unwrap_err(),
            FirError::NonFinite,
            "window beta={beta}"
        );
        assert_eq!(
            design(
                FirKind::LowPass { cutoff_hz: 2_000.0 },
                31,
                sr,
                Window::Kaiser { beta },
            )
            .unwrap_err(),
            FirError::NonFinite,
            "design beta={beta}"
        );
    }

    let nan_kinds = [
        FirKind::LowPass {
            cutoff_hz: f64::NAN,
        },
        FirKind::HighPass {
            cutoff_hz: f64::INFINITY,
        },
        FirKind::BandPass {
            low_hz: f64::NAN,
            high_hz: 4_000.0,
        },
        FirKind::BandStop {
            low_hz: 1_000.0,
            high_hz: f64::NEG_INFINITY,
        },
    ];
    for kind in nan_kinds {
        assert_eq!(
            design(kind, 31, sr, Window::Hann).unwrap_err(),
            FirError::NonFinite,
            "kind={kind:?}"
        );
    }
    assert!(!FirError::NonFinite.to_string().is_empty());
}

#[test]
fn magnitude_at_edge_cases() {
    assert_eq!(magnitude_at(&[], 1_000.0, 48_000.0), 0.0);
    assert!(magnitude_at(&[1.0], 1_000.0, 0.0).is_nan());
    assert!(magnitude_at(&[1.0], 1_000.0, -48_000.0).is_nan());
    assert!(magnitude_at(&[1.0], 1_000.0, f64::NAN).is_nan());
    assert!(magnitude_at(&[1.0], f64::INFINITY, 48_000.0).is_nan());
    assert!(magnitude_at(&[1.0, f64::NAN], 1_000.0, 48_000.0).is_nan());
}

#[test]
fn boundary_tap_counts_min_and_max() {
    let sr = 48_000.0;
    for &n in &[MIN_TAPS, MAX_TAPS] {
        let lp = design(
            FirKind::LowPass { cutoff_hz: 6_000.0 },
            n,
            sr,
            Window::Kaiser { beta: 5.0 },
        )
        .expect("boundary tap count lowpass");
        assert_eq!(lp.len(), n);
        assert!((magnitude_at(&lp, 0.0, sr) - 1.0).abs() <= 1e-12);
        for i in 0..n {
            assert!((lp[i] - lp[n - 1 - i]).abs() <= 1e-15);
        }

        let hp = design(
            FirKind::HighPass { cutoff_hz: 6_000.0 },
            n,
            sr,
            Window::Blackman,
        )
        .expect("boundary tap count highpass");
        assert_eq!(hp.len(), n);
        assert!((magnitude_at(&hp, sr * 0.5, sr) - 1.0).abs() <= 1e-12);
    }
}

#[test]
fn determinism_across_repeated_calls() {
    let sr = 48_000.0;
    let kind = FirKind::BandPass {
        low_hz: 1_500.0,
        high_hz: 7_500.0,
    };
    let win = Window::Kaiser { beta: 6.2 };

    let w1 = window(win, 101).expect("w1");
    let w2 = window(win, 101).expect("w2");
    assert_eq!(
        w1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        w2.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );

    let t1 = design(kind, 101, sr, win).expect("t1");
    let t2 = design(kind, 101, sr, win).expect("t2");
    assert_eq!(
        t1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        t2.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );

    let m1 = magnitude_at(&t1, 4_500.0, sr);
    let m2 = magnitude_at(&t2, 4_500.0, sr);
    assert_eq!(m1.to_bits(), m2.to_bits());

    let input: Vec<f32> = (0..128).map(|i| ((i as f32) * 0.17).sin()).collect();
    let mut out1 = vec![0.0_f32; 128];
    let mut out2 = vec![0.0_f32; 128];
    Fir::new(t1).process_block(&input, &mut out1);
    Fir::new(t2).process_block(&input, &mut out2);
    assert_eq!(
        out1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        out2.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );
}
