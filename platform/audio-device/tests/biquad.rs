use audio_device::biquad::{
    Biquad, BiquadError, Coeffs, FilterKind, design, is_stable, magnitude_at,
};

const FS: f64 = 48_000.0;
const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

fn db(gain: f64) -> f64 {
    20.0 * gain.log10()
}

fn from_db(gain_db: f64) -> f64 {
    10f64.powf(gain_db / 20.0)
}

fn all_kinds(gain_db: f64) -> [FilterKind; 8] {
    [
        FilterKind::LowPass,
        FilterKind::HighPass,
        FilterKind::BandPass,
        FilterKind::Notch,
        FilterKind::AllPass,
        FilterKind::Peaking { gain_db },
        FilterKind::LowShelf { gain_db },
        FilterKind::HighShelf { gain_db },
    ]
}

/// Log-spaced sweep from 10 Hz to just under Nyquist.
fn sweep(sample_rate: f64, points: usize) -> Vec<f64> {
    let lo = 10f64.ln();
    let hi = (sample_rate * 0.4999).ln();
    (0..points)
        .map(|i| (lo + (hi - lo) * i as f64 / (points - 1) as f64).exp())
        .collect()
}

/// Reference direct-form I difference equation in f64.
fn direct_form_reference(c: &Coeffs, input: &[f64]) -> Vec<f64> {
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    input
        .iter()
        .map(|&x| {
            let y = c.b0 * x + c.b1 * x1 + c.b2 * x2 - c.a1 * y1 - c.a2 * y2;
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            y
        })
        .collect()
}

/// Deterministic pseudo-random signal in [-1, 1).
fn noise(len: usize, mut seed: u32) -> Vec<f32> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0) as f32
        })
        .collect()
}

#[test]
fn lowpass_unity_at_dc_and_zero_at_nyquist() {
    let c = design(FilterKind::LowPass, FS, 1_000.0, BUTTERWORTH_Q).unwrap();
    assert!((magnitude_at(&c, 0.0, FS) - 1.0).abs() < 1e-12);
    assert!(magnitude_at(&c, FS / 2.0, FS) < 1e-9);
}

#[test]
fn lowpass_butterworth_is_minus_3db_at_cutoff() {
    for &fc in &[100.0, 1_000.0, 5_000.0, 15_000.0] {
        let c = design(FilterKind::LowPass, FS, fc, BUTTERWORTH_Q).unwrap();
        let g = db(magnitude_at(&c, fc, FS));
        assert!((g + 3.0103).abs() < 1e-3, "fc={fc} gain={g} dB");
    }
}

#[test]
fn highpass_mirrors_lowpass() {
    let c = design(FilterKind::HighPass, FS, 1_000.0, BUTTERWORTH_Q).unwrap();
    assert!(magnitude_at(&c, 0.0, FS) < 1e-12);
    assert!((magnitude_at(&c, FS / 2.0, FS) - 1.0).abs() < 1e-12);
    let g = db(magnitude_at(&c, 1_000.0, FS));
    assert!((g + 3.0103).abs() < 1e-3, "gain={g} dB");
}

#[test]
fn bandpass_peaks_at_unity_at_center() {
    let fc = 2_000.0;
    let c = design(FilterKind::BandPass, FS, fc, 4.0).unwrap();
    let center = magnitude_at(&c, fc, FS);
    assert!((center - 1.0).abs() < 1e-12, "center={center}");
    for f in sweep(FS, 200) {
        assert!(magnitude_at(&c, f, FS) <= center + 1e-12, "f={f}");
    }
    assert!(magnitude_at(&c, 0.0, FS) < 1e-12);
    assert!(magnitude_at(&c, FS / 2.0, FS) < 1e-9);
}

#[test]
fn notch_nulls_at_center_and_passes_elsewhere() {
    let fc = 60.0;
    let c = design(FilterKind::Notch, FS, fc, 10.0).unwrap();
    assert!(magnitude_at(&c, fc, FS) < 1e-9);
    // Exactly 1 analytically; at 60 Hz the DC sums cancel down to 1 - cos(w0) ~ 3e-5, so
    // rounding is amplified by ~1e4 over f64 epsilon.
    assert!((magnitude_at(&c, 0.0, FS) - 1.0).abs() < 1e-9);
    assert!((magnitude_at(&c, FS / 2.0, FS) - 1.0).abs() < 1e-12);
}

#[test]
fn allpass_is_unity_over_sweep() {
    for &q in &[0.1, BUTTERWORTH_Q, 5.0, 100.0] {
        let c = design(FilterKind::AllPass, FS, 3_000.0, q).unwrap();
        for f in sweep(FS, 300) {
            let m = magnitude_at(&c, f, FS);
            assert!((m - 1.0).abs() < 1e-9, "q={q} f={f} |H|={m}");
        }
    }
}

#[test]
fn peaking_boost_hits_plus_6db_at_center() {
    let c = design(FilterKind::Peaking { gain_db: 6.0 }, FS, 1_000.0, 1.0).unwrap();
    let m = magnitude_at(&c, 1_000.0, FS);
    assert!((m - from_db(6.0)).abs() < 1e-9, "|H|={m}");
    assert!((magnitude_at(&c, 0.0, FS) - 1.0).abs() < 1e-12);
}

#[test]
fn peaking_cut_hits_minus_6db_at_center() {
    let c = design(FilterKind::Peaking { gain_db: -6.0 }, FS, 1_000.0, 1.0).unwrap();
    let m = magnitude_at(&c, 1_000.0, FS);
    assert!((m - from_db(-6.0)).abs() < 1e-9, "|H|={m}");
    assert!((magnitude_at(&c, FS / 2.0, FS) - 1.0).abs() < 1e-12);
}

#[test]
fn peaking_zero_gain_is_identity() {
    let c = design(FilterKind::Peaking { gain_db: 0.0 }, FS, 1_000.0, 2.0).unwrap();
    for f in sweep(FS, 50) {
        assert!((magnitude_at(&c, f, FS) - 1.0).abs() < 1e-12);
    }
}

#[test]
fn low_shelf_asymptotes() {
    for &g in &[-12.0, 6.0, 18.0] {
        let c = design(
            FilterKind::LowShelf { gain_db: g },
            FS,
            300.0,
            BUTTERWORTH_Q,
        )
        .unwrap();
        assert!(
            (magnitude_at(&c, 0.0, FS) - from_db(g)).abs() < 1e-9,
            "g={g}"
        );
        assert!((magnitude_at(&c, FS / 2.0, FS) - 1.0).abs() < 1e-9, "g={g}");
        // Shelf midpoint sits at half the gain in dB.
        assert!(
            (db(magnitude_at(&c, 300.0, FS)) - g / 2.0).abs() < 1e-6,
            "g={g}"
        );
    }
}

#[test]
fn high_shelf_asymptotes() {
    for &g in &[-12.0, 6.0, 18.0] {
        let c = design(
            FilterKind::HighShelf { gain_db: g },
            FS,
            5_000.0,
            BUTTERWORTH_Q,
        )
        .unwrap();
        assert!((magnitude_at(&c, 0.0, FS) - 1.0).abs() < 1e-9, "g={g}");
        assert!(
            (magnitude_at(&c, FS / 2.0, FS) - from_db(g)).abs() < 1e-9,
            "g={g}"
        );
        assert!(
            (db(magnitude_at(&c, 5_000.0, FS)) - g / 2.0).abs() < 1e-6,
            "g={g}"
        );
    }
}

#[test]
fn every_kind_is_stable_over_parameter_grid() {
    let rates = [8_000.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0];
    let qs = [1e-3, 0.1, BUTTERWORTH_Q, 1.0, 10.0, 100.0, 1_000.0];
    let gains = [-48.0, -12.0, 0.0, 6.0, 48.0];
    let mut designed = 0usize;
    for &fs in &rates {
        let freqs = [1.0, 20.0, 1_000.0, fs * 0.25, fs * 0.45, fs * 0.4999];
        for &f in &freqs {
            for &q in &qs {
                for &g in &gains {
                    for kind in all_kinds(g) {
                        let c = design(kind, fs, f, q).unwrap_or_else(|e| {
                            panic!("{kind:?} fs={fs} f={f} q={q}: {e}");
                        });
                        assert!(is_stable(&c), "{kind:?} fs={fs} f={f} q={q} {c:?}");
                        designed += 1;
                    }
                }
            }
        }
    }
    assert_eq!(designed, 5 * 6 * 7 * 5 * 8);
}

#[test]
fn extreme_frequencies_are_stable_or_rejected() {
    // Below 1 Hz or within a hair of Nyquist the poles can round onto the unit circle; design
    // must then fail closed rather than return an unstable filter.
    let mut rejected = 0usize;
    for &fs in &[44_100.0, 192_000.0] {
        for &f in &[1e-3, 1e-9, fs * 0.5 * (1.0 - 1e-12)] {
            for &q in &[1e-3, 1.0, 1_000.0] {
                for kind in all_kinds(-48.0).into_iter().chain(all_kinds(48.0)) {
                    match design(kind, fs, f, q) {
                        Ok(c) => assert!(is_stable(&c), "{kind:?} fs={fs} f={f} q={q} {c:?}"),
                        Err(e) => {
                            assert_eq!(e, BiquadError::FreqOutOfRange, "{kind:?} fs={fs} f={f}");
                            rejected += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(
        rejected > 0,
        "grid should reach the numerically degenerate region"
    );
}

#[test]
fn degenerate_frequency_is_rejected_not_unstable() {
    // So close to DC that the poles round onto the unit circle: fail closed instead of
    // returning an unstable filter.
    for kind in all_kinds(6.0) {
        match design(kind, FS, 1e-300, 1.0) {
            Ok(c) => assert!(is_stable(&c), "{kind:?} {c:?}"),
            Err(e) => assert_eq!(e, BiquadError::FreqOutOfRange, "{kind:?}"),
        }
    }
    assert_eq!(
        design(FilterKind::LowPass, FS, 1e-300, 1.0),
        Err(BiquadError::FreqOutOfRange)
    );
}

#[test]
fn is_stable_matches_triangle() {
    let mk = |a1: f64, a2: f64| Coeffs {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1,
        a2,
    };
    assert!(is_stable(&mk(0.0, 0.0)));
    assert!(is_stable(&mk(-1.9, 0.95)));
    assert!(!is_stable(&mk(0.0, 1.0)));
    assert!(!is_stable(&mk(0.0, -1.0)));
    assert!(!is_stable(&mk(1.5, 0.4)));
    assert!(!is_stable(&mk(-1.5, 0.5)));
    assert!(!is_stable(&mk(f64::NAN, 0.0)));
    assert!(!is_stable(&mk(0.0, f64::INFINITY)));
}

#[test]
fn impulse_response_matches_difference_equation() {
    for kind in all_kinds(9.0) {
        let c = design(kind, FS, 2_500.0, 2.0).unwrap();
        let mut input = vec![0.0f64; 256];
        input[0] = 1.0;
        let reference = direct_form_reference(&c, &input);
        let mut bq = Biquad::new(c);
        for (n, (&x, &r)) in input.iter().zip(&reference).enumerate() {
            let y = f64::from(bq.process(x as f32));
            assert!(
                (y - r).abs() < 1e-6 * r.abs().max(1.0),
                "{kind:?} n={n} {y} vs {r}"
            );
        }
    }
}

#[test]
fn noise_response_matches_difference_equation() {
    let c = design(FilterKind::LowPass, FS, 800.0, 3.0).unwrap();
    let input = noise(2_048, 0x1234_5678);
    let reference =
        direct_form_reference(&c, &input.iter().map(|&v| f64::from(v)).collect::<Vec<_>>());
    let mut bq = Biquad::new(c);
    for (&x, &r) in input.iter().zip(&reference) {
        let y = f64::from(bq.process(x));
        assert!((y - r).abs() < 1e-5, "{y} vs {r}");
    }
}

#[test]
fn process_block_equals_per_sample_loop() {
    let c = design(FilterKind::Peaking { gain_db: -4.5 }, FS, 700.0, 1.4).unwrap();
    let input = noise(1_000, 0xDEAD_BEEF);

    let mut per_sample = Biquad::new(c);
    let expected: Vec<f32> = input.iter().map(|&x| per_sample.process(x)).collect();

    let mut block = Biquad::new(c);
    let mut buf = input.clone();
    // Uneven chunks prove state carries across block boundaries.
    let (a, rest) = buf.split_at_mut(37);
    block.process_block(a);
    let (b, rest) = rest.split_at_mut(500);
    block.process_block(b);
    block.process_block(&mut []);
    block.process_block(rest);

    for (i, (&e, &g)) in expected.iter().zip(&buf).enumerate() {
        assert_eq!(e.to_bits(), g.to_bits(), "sample {i}");
    }
    assert_eq!(per_sample, block);
}

#[test]
fn reset_clears_state() {
    let c = design(FilterKind::BandPass, FS, 1_000.0, 2.0).unwrap();
    let mut fresh = Biquad::new(c);
    let mut used = Biquad::new(c);
    let mut warmup = noise(300, 7);
    used.process_block(&mut warmup);
    assert_ne!(used, fresh);
    used.reset();
    assert_eq!(used, fresh);
    assert_eq!(used.coeffs(), &c);
    let input = noise(64, 99);
    for &x in &input {
        assert_eq!(used.process(x).to_bits(), fresh.process(x).to_bits());
    }
}

#[test]
fn long_silence_decays_to_exact_zero() {
    for kind in all_kinds(12.0) {
        let c = design(kind, FS, 50.0, 5.0).unwrap();
        let mut bq = Biquad::new(c);
        bq.process(1.0);
        let mut silence = vec![0.0f32; 400_000];
        bq.process_block(&mut silence);
        let tail = &silence[silence.len() - 1_000..];
        assert!(tail.iter().all(|&v| v == 0.0), "{kind:?} tail not zero");
        assert!(
            silence.iter().all(|v| !v.is_subnormal()),
            "{kind:?} emitted subnormal output"
        );
        // Flushed state means the filter is indistinguishable from a fresh one.
        assert_eq!(bq, Biquad::new(c), "{kind:?} state not flushed");
    }
}

#[test]
fn non_finite_input_sample_does_not_poison_state() {
    let c = design(FilterKind::LowPass, FS, 1_000.0, BUTTERWORTH_Q).unwrap();
    let mut bq = Biquad::new(c);
    let mut reference = Biquad::new(c);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(bq.process(bad), reference.process(0.0));
    }
    let input = noise(32, 5);
    for &x in &input {
        let y = bq.process(x);
        assert!(y.is_finite());
        assert_eq!(y.to_bits(), reference.process(x).to_bits());
    }
}

#[test]
fn error_non_finite() {
    let k = FilterKind::LowPass;
    assert_eq!(design(k, f64::NAN, 1e3, 1.0), Err(BiquadError::NonFinite));
    assert_eq!(
        design(k, f64::INFINITY, 1e3, 1.0),
        Err(BiquadError::NonFinite)
    );
    assert_eq!(design(k, FS, f64::NAN, 1.0), Err(BiquadError::NonFinite));
    assert_eq!(
        design(k, FS, f64::NEG_INFINITY, 1.0),
        Err(BiquadError::NonFinite)
    );
    assert_eq!(design(k, FS, 1e3, f64::NAN), Err(BiquadError::NonFinite));
    assert_eq!(
        design(k, FS, 1e3, f64::INFINITY),
        Err(BiquadError::NonFinite)
    );
    for kind in [
        FilterKind::Peaking { gain_db: f64::NAN },
        FilterKind::LowShelf {
            gain_db: f64::INFINITY,
        },
        FilterKind::HighShelf {
            gain_db: f64::NEG_INFINITY,
        },
    ] {
        assert_eq!(design(kind, FS, 1e3, 1.0), Err(BiquadError::NonFinite));
    }
}

#[test]
fn error_bad_sample_rate() {
    for fs in [0.0, -0.0, -48_000.0] {
        assert_eq!(
            design(FilterKind::HighPass, fs, 1e3, 1.0),
            Err(BiquadError::BadSampleRate),
            "fs={fs}"
        );
    }
}

#[test]
fn error_freq_out_of_range() {
    for f in [0.0, -1.0, FS / 2.0, FS / 2.0 + 1.0, FS * 10.0] {
        assert_eq!(
            design(FilterKind::Notch, FS, f, 1.0),
            Err(BiquadError::FreqOutOfRange),
            "f={f}"
        );
    }
}

#[test]
fn error_bad_q() {
    for q in [0.0, -0.0, -1.0, 1_000.000_001, 1e6] {
        assert_eq!(
            design(FilterKind::BandPass, FS, 1e3, q),
            Err(BiquadError::BadQ),
            "q={q}"
        );
    }
    assert!(design(FilterKind::BandPass, FS, 1e3, 1000.0).is_ok());
    assert!(design(FilterKind::BandPass, FS, 1e3, 1e-6).is_ok());
    // Nominally in range, but alpha = sin(w0) / 2Q is so large that a2 rounds to -1: rejected
    // as a Q problem rather than returning an unstable filter.
    for kind in all_kinds(6.0) {
        assert_eq!(
            design(kind, FS, 1e3, f64::MIN_POSITIVE),
            Err(BiquadError::BadQ),
            "{kind:?}"
        );
    }
}

#[test]
fn error_gain_out_of_range() {
    for g in [48.000_001, -48.5, 100.0] {
        for kind in [
            FilterKind::Peaking { gain_db: g },
            FilterKind::LowShelf { gain_db: g },
            FilterKind::HighShelf { gain_db: g },
        ] {
            assert_eq!(
                design(kind, FS, 1e3, 1.0),
                Err(BiquadError::GainOutOfRange),
                "{kind:?}"
            );
        }
    }
    assert!(design(FilterKind::Peaking { gain_db: 48.0 }, FS, 1e3, 1.0).is_ok());
    assert!(design(FilterKind::LowShelf { gain_db: -48.0 }, FS, 1e3, 1.0).is_ok());
}

#[test]
fn error_display_is_non_empty_and_distinct() {
    let all = [
        BiquadError::NonFinite,
        BiquadError::BadSampleRate,
        BiquadError::FreqOutOfRange,
        BiquadError::BadQ,
        BiquadError::GainOutOfRange,
    ];
    let msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    for (i, m) in msgs.iter().enumerate() {
        assert!(!m.is_empty());
        for other in &msgs[i + 1..] {
            assert_ne!(m, other);
        }
    }
}

#[test]
fn magnitude_at_rejects_bad_inputs_without_panicking() {
    let c = design(FilterKind::LowPass, FS, 1e3, 1.0).unwrap();
    assert!(magnitude_at(&c, 1e3, 0.0).is_nan());
    assert!(magnitude_at(&c, 1e3, -FS).is_nan());
    assert!(magnitude_at(&c, 1e3, f64::NAN).is_nan());
    assert!(magnitude_at(&c, f64::INFINITY, FS).is_nan());
}

#[test]
fn magnitude_at_returns_nan_for_non_finite_coefficients() {
    let base = design(FilterKind::LowPass, FS, 1e3, 1.0).unwrap();
    let setters: [fn(&mut Coeffs, f64); 5] = [
        |c, v| c.b0 = v,
        |c, v| c.b1 = v,
        |c, v| c.b2 = v,
        |c, v| c.a1 = v,
        |c, v| c.a2 = v,
    ];
    for (field, set) in setters.iter().enumerate() {
        for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let mut c = base;
            set(&mut c, bad);
            for freq in [0.0, 1e3, 0.25 * FS] {
                let m = magnitude_at(&c, freq, FS);
                assert!(m.is_nan(), "field {field} = {bad} at {freq} Hz gave {m}");
            }
        }
    }

    // Reviewer cases: an infinite a1 used to collapse to 0, an infinite b0 to INFINITY, and a
    // NaN numerator over a unit-circle pole at DC (den == 0) to INFINITY.
    let a1_inf = Coeffs {
        a1: f64::INFINITY,
        ..base
    };
    assert!(magnitude_at(&a1_inf, 1e3, FS).is_nan());
    let b0_inf = Coeffs {
        b0: f64::INFINITY,
        ..base
    };
    assert!(magnitude_at(&b0_inf, 1e3, FS).is_nan());
    let nan_over_pole = Coeffs {
        b0: f64::NAN,
        b1: 0.0,
        b2: 0.0,
        a1: -1.0,
        a2: 0.0,
    };
    assert!(magnitude_at(&nan_over_pole, 0.0, FS).is_nan());
}

#[test]
fn works_at_44_1_khz() {
    let fs = 44_100.0;
    let lp = design(FilterKind::LowPass, fs, 10_000.0, BUTTERWORTH_Q).unwrap();
    assert!((magnitude_at(&lp, 0.0, fs) - 1.0).abs() < 1e-12);
    assert!((db(magnitude_at(&lp, 10_000.0, fs)) + 3.0103).abs() < 1e-3);
    assert!(magnitude_at(&lp, fs / 2.0, fs) < 1e-9);
    let pk = design(FilterKind::Peaking { gain_db: 3.0 }, fs, 20_000.0, 0.7).unwrap();
    assert!((magnitude_at(&pk, 20_000.0, fs) - from_db(3.0)).abs() < 1e-9);
    let n = design(FilterKind::Notch, fs, 50.0, 30.0).unwrap();
    assert!(magnitude_at(&n, 50.0, fs) < 1e-9);
}

#[test]
fn works_at_192_khz() {
    let fs = 192_000.0;
    let hp = design(FilterKind::HighPass, fs, 20.0, BUTTERWORTH_Q).unwrap();
    assert!(magnitude_at(&hp, 0.0, fs) < 1e-12);
    assert!((db(magnitude_at(&hp, 20.0, fs)) + 3.0103).abs() < 1e-3);
    assert!((magnitude_at(&hp, fs / 2.0, fs) - 1.0).abs() < 1e-12);
    let ap = design(FilterKind::AllPass, fs, 60_000.0, 2.0).unwrap();
    for f in sweep(fs, 100) {
        assert!((magnitude_at(&ap, f, fs) - 1.0).abs() < 1e-9);
    }
    // A 1 kHz sine through a 20 Hz high-pass at 192 kHz keeps its amplitude in steady state.
    let mut bq = Biquad::new(hp);
    let mut peak = 0.0f32;
    for n in 0..192_000 {
        let x = (2.0 * std::f64::consts::PI * 1_000.0 * n as f64 / fs).sin() as f32;
        let y = bq.process(x);
        if n > 96_000 {
            peak = peak.max(y.abs());
        }
    }
    assert!((f64::from(peak) - 1.0).abs() < 1e-3, "peak={peak}");
}
