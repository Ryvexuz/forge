use audio_dsp::block::{Block, XorShift64};
use audio_dsp::effect::{BiquadCoeffs, BiquadEffect};
use audio_dsp::filters::{EqChain, FilterEffect, MAX_EQ_BANDS, RbjKind, magnitude_at, rbj_coeffs};
use audio_dsp::processor::{DspError, Processor};
use core::f64::consts::PI;

const SR: f64 = 48_000.0;

/// Independent cookbook transcription: returns raw (b0, b1, b2, a0, a1, a2).
fn cookbook_raw(kind: RbjKind, sr: f64, f0: f64, q: f64) -> [f64; 6] {
    let w0 = 2.0 * PI * f0 / sr;
    let cs = w0.cos();
    let sn = w0.sin();
    let al = sn / (2.0 * q);
    match kind {
        RbjKind::LowPass => [
            (1.0 - cs) / 2.0,
            1.0 - cs,
            (1.0 - cs) / 2.0,
            1.0 + al,
            -2.0 * cs,
            1.0 - al,
        ],
        RbjKind::HighPass => [
            (1.0 + cs) / 2.0,
            -(1.0 + cs),
            (1.0 + cs) / 2.0,
            1.0 + al,
            -2.0 * cs,
            1.0 - al,
        ],
        RbjKind::BandPassConstantPeak => [al, 0.0, -al, 1.0 + al, -2.0 * cs, 1.0 - al],
        RbjKind::Notch => [1.0, -2.0 * cs, 1.0, 1.0 + al, -2.0 * cs, 1.0 - al],
        RbjKind::AllPass => [1.0 - al, -2.0 * cs, 1.0 + al, 1.0 + al, -2.0 * cs, 1.0 - al],
        RbjKind::Peaking { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            [
                1.0 + al * a,
                -2.0 * cs,
                1.0 - al * a,
                1.0 + al / a,
                -2.0 * cs,
                1.0 - al / a,
            ]
        }
        RbjKind::LowShelf { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            let sq = 2.0 * a.sqrt() * al;
            [
                a * ((a + 1.0) - (a - 1.0) * cs + sq),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
                a * ((a + 1.0) - (a - 1.0) * cs - sq),
                (a + 1.0) + (a - 1.0) * cs + sq,
                -2.0 * ((a - 1.0) + (a + 1.0) * cs),
                (a + 1.0) + (a - 1.0) * cs - sq,
            ]
        }
        RbjKind::HighShelf { gain_db } => {
            let a = 10f64.powf(gain_db / 40.0);
            let sq = 2.0 * a.sqrt() * al;
            [
                a * ((a + 1.0) + (a - 1.0) * cs + sq),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
                a * ((a + 1.0) + (a - 1.0) * cs - sq),
                (a + 1.0) - (a - 1.0) * cs + sq,
                2.0 * ((a - 1.0) - (a + 1.0) * cs),
                (a + 1.0) - (a - 1.0) * cs - sq,
            ]
        }
    }
}

fn all_kinds(gain_db: f64) -> Vec<RbjKind> {
    vec![
        RbjKind::LowPass,
        RbjKind::HighPass,
        RbjKind::BandPassConstantPeak,
        RbjKind::Notch,
        RbjKind::AllPass,
        RbjKind::Peaking { gain_db },
        RbjKind::LowShelf { gain_db },
        RbjKind::HighShelf { gain_db },
    ]
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn assert_invalid<T: core::fmt::Debug>(r: Result<T, DspError>, what: &str) {
    match r {
        Err(DspError::InvalidConfig(_)) => {}
        other => panic!("{what}: expected InvalidConfig, got {other:?}"),
    }
}

#[test]
fn every_kind_matches_cookbook_closed_form() {
    let cases = [
        (44_100.0, 1_000.0, 0.707, 6.0),
        (48_000.0, 60.0, 0.5, -12.0),
        (96_000.0, 15_000.0, 4.0, 18.0),
        (48_000.0, 23_000.0, 1.0, -48.0),
    ];
    for &(sr, f0, q, g) in &cases {
        for kind in all_kinds(g) {
            let c = rbj_coeffs(kind, sr, f0, q).expect("valid coeffs");
            let r = cookbook_raw(kind, sr, f0, q);
            let expect = [
                r[0] / r[3],
                r[1] / r[3],
                r[2] / r[3],
                r[4] / r[3],
                r[5] / r[3],
            ];
            let got = [c.b0, c.b1, c.b2, c.a1, c.a2];
            for (i, (g_, e)) in got.iter().zip(expect.iter()).enumerate() {
                assert!(
                    (g_ - e).abs() <= 1e-12,
                    "{kind:?} sr={sr} f0={f0} q={q} coeff {i}: {g_} vs {e}"
                );
            }
        }
    }
}

#[test]
fn lowpass_kind_equals_existing_biquad_lowpass() {
    let a = rbj_coeffs(RbjKind::LowPass, SR, 2_500.0, 0.9).expect("coeffs");
    let b = BiquadCoeffs::lowpass_rbj(SR, 2_500.0, 0.9).expect("coeffs");
    assert_eq!(a, b);
}

#[test]
fn highpass_blocks_dc_and_passes_nyquist() {
    for &(f0, q) in &[(20.0, 0.707), (1_000.0, 2.0), (12_000.0, 0.5)] {
        let c = rbj_coeffs(RbjKind::HighPass, SR, f0, q).expect("coeffs");
        assert!(c.dc_gain().abs() <= 1e-12, "dc {}", c.dc_gain());
        assert!(magnitude_at(&c, 0.0, SR) <= 1e-12);
        assert!((c.nyquist_gain() - 1.0).abs() <= 1e-12);
        assert!((magnitude_at(&c, SR / 2.0, SR) - 1.0).abs() <= 1e-12);
    }
}

#[test]
fn notch_zero_at_center_and_bandpass_unity_peak() {
    for &(f0, q) in &[(50.0, 10.0), (1_000.0, 0.707), (18_000.0, 3.0)] {
        let n = rbj_coeffs(RbjKind::Notch, SR, f0, q).expect("notch");
        assert!(magnitude_at(&n, f0, SR) <= 1e-9, "notch |H(f0)|");
        // At DC both numerator and denominator are O(1 - cos w0) (~2e-5 at
        // 50 Hz), so cancellation costs ~5 digits: 1e-9 is the honest bound.
        assert!((magnitude_at(&n, 0.0, SR) - 1.0).abs() <= 1e-9);
        let bp = rbj_coeffs(RbjKind::BandPassConstantPeak, SR, f0, q).expect("bp");
        assert!((magnitude_at(&bp, f0, SR) - 1.0).abs() <= 1e-9, "bp peak");
        assert!(magnitude_at(&bp, 0.0, SR) <= 1e-12);
    }
}

#[test]
fn allpass_has_unit_magnitude_everywhere() {
    for &(f0, q) in &[(100.0, 0.3), (3_000.0, 0.707), (20_000.0, 8.0)] {
        let c = rbj_coeffs(RbjKind::AllPass, SR, f0, q).expect("ap");
        for i in 0..64 {
            let f = (i as f64 + 0.5) / 64.0 * (SR / 2.0);
            let m = magnitude_at(&c, f, SR);
            assert!((m - 1.0).abs() <= 1e-12, "f={f} |H|={m}");
        }
    }
}

#[test]
fn peaking_and_shelves_hit_db_targets() {
    for &g in &[-48.0, -12.5, -3.0, 0.0, 6.0, 24.0, 48.0] {
        for &(f0, q) in &[(80.0, 0.707), (2_000.0, 1.5), (10_000.0, 0.4)] {
            let pk = rbj_coeffs(RbjKind::Peaking { gain_db: g }, SR, f0, q).expect("pk");
            assert!(
                (db(magnitude_at(&pk, f0, SR)) - g).abs() <= 1e-9,
                "peak g={g}"
            );

            let ls = rbj_coeffs(RbjKind::LowShelf { gain_db: g }, SR, f0, q).expect("ls");
            assert!((db(magnitude_at(&ls, 0.0, SR)) - g).abs() <= 1e-9, "ls dc");
            assert!(db(magnitude_at(&ls, SR / 2.0, SR)).abs() <= 1e-9, "ls nyq");
            assert!(
                (db(magnitude_at(&ls, f0, SR)) - g / 2.0).abs() <= 1e-9,
                "ls mid"
            );

            let hs = rbj_coeffs(RbjKind::HighShelf { gain_db: g }, SR, f0, q).expect("hs");
            assert!(
                (db(magnitude_at(&hs, SR / 2.0, SR)) - g).abs() <= 1e-9,
                "hs nyq"
            );
            assert!(db(magnitude_at(&hs, 0.0, SR)).abs() <= 1e-9, "hs dc");
            assert!(
                (db(magnitude_at(&hs, f0, SR)) - g / 2.0).abs() <= 1e-9,
                "hs mid"
            );
        }
    }
}

#[test]
fn invalid_parameters_are_rejected() {
    let ok = RbjKind::Peaking { gain_db: 3.0 };
    assert_invalid(rbj_coeffs(ok, SR, 0.0, 1.0), "f0 = 0");
    assert_invalid(rbj_coeffs(ok, SR, -5.0, 1.0), "f0 < 0");
    assert_invalid(rbj_coeffs(ok, SR, SR / 2.0, 1.0), "f0 = nyquist");
    assert_invalid(rbj_coeffs(ok, SR, f64::NAN, 1.0), "f0 NaN");
    assert_invalid(rbj_coeffs(ok, SR, 1_000.0, 0.0), "q = 0");
    assert_invalid(rbj_coeffs(ok, SR, 1_000.0, f64::INFINITY), "q inf");
    assert_invalid(rbj_coeffs(ok, 0.0, 1_000.0, 1.0), "sr = 0");
    assert_invalid(rbj_coeffs(ok, f64::NAN, 1_000.0, 1.0), "sr NaN");
    for bad in [48.000_001, -48.5, f64::NAN, f64::INFINITY] {
        for kind in [
            RbjKind::Peaking { gain_db: bad },
            RbjKind::LowShelf { gain_db: bad },
            RbjKind::HighShelf { gain_db: bad },
        ] {
            assert_invalid(rbj_coeffs(kind, SR, 1_000.0, 1.0), "gain");
            assert_invalid(FilterEffect::new(kind, 1_000.0, 1.0), "effect gain");
        }
    }
    assert_invalid(FilterEffect::new(RbjKind::Notch, 0.0, 1.0), "effect f0");
    assert_invalid(FilterEffect::new(RbjKind::Notch, 100.0, -1.0), "effect q");
    assert_invalid(
        FilterEffect::with_channels(RbjKind::Notch, 100.0, 1.0, 0),
        "zero channels",
    );
    // f0 above Nyquist is only known at prepare time.
    let mut fx = FilterEffect::new(RbjKind::LowPass, 30_000.0, 0.7).expect("new");
    assert_invalid(fx.prepare(48_000, 256), "prepare f0 > nyquist");
}

#[test]
fn process_before_prepare_is_an_error() {
    let mut fx = FilterEffect::new(RbjKind::HighPass, 100.0, 0.7).expect("new");
    let mut block = Block::new(64, 2, 48_000).expect("block");
    assert_invalid(fx.process(&mut block), "filter");
    let mut eq = EqChain::new(vec![fx]).expect("eq");
    assert_invalid(eq.process(&mut block), "eq");
    let mut empty = EqChain::default();
    assert_invalid(empty.process(&mut block), "empty eq");
}

fn noise(frames: usize, channels: usize, seed: u64) -> Vec<f32> {
    let mut rng = XorShift64::new(seed);
    (0..frames * channels)
        .map(|_| rng.next_f32_signed())
        .collect()
}

#[test]
fn lowpass_filter_effect_is_bit_identical_to_biquad_effect() {
    let input = noise(1024, 2, 0x5EED_0001);
    let mut a = FilterEffect::new(RbjKind::LowPass, 3_000.0, 0.8).expect("fx");
    let mut b = BiquadEffect::new(3_000.0, 0.8).expect("bq");
    a.prepare(48_000, 256).expect("prep");
    b.prepare(48_000, 256).expect("prep");
    for chunk in input.chunks(256 * 2) {
        let mut ba = Block::from_interleaved(256, 2, 48_000, chunk.to_vec()).expect("blk");
        let mut bb = ba.clone();
        a.process(&mut ba).expect("a");
        b.process(&mut bb).expect("b");
        for (x, y) in ba.samples().iter().zip(bb.samples()) {
            assert_eq!(x.to_bits(), y.to_bits());
        }
    }
}

#[test]
fn steady_state_sine_gain_matches_magnitude_response() {
    let kind = RbjKind::Peaking { gain_db: 9.0 };
    let mut fx = FilterEffect::with_channels(kind, 1_000.0, 1.2, 1).expect("fx");
    fx.prepare(48_000, 4_800).expect("prep");
    let f = 1_500.0;
    let frames = 48_000;
    let samples: Vec<f32> = (0..frames)
        .map(|n| (0.25 * (2.0 * PI * f * n as f64 / SR).sin()) as f32)
        .collect();
    let mut block = Block::from_interleaved(frames, 1, 48_000, samples).expect("blk");
    fx.process(&mut block).expect("process");
    // RMS over the last 0.5 s (750 whole cycles).
    let tail = &block.samples()[frames / 2..];
    let rms = (tail.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
    let expect = 0.25 / 2f64.sqrt() * fx.magnitude_at(f).expect("prepared");
    assert!(
        (db(rms) - db(expect)).abs() < 0.01,
        "{} vs {}",
        db(rms),
        db(expect)
    );
}

#[test]
fn non_finite_input_is_rejected_without_touching_state() {
    let input = noise(256, 2, 0x5EED_0002);
    let mut fx = FilterEffect::new(RbjKind::Peaking { gain_db: 6.0 }, 500.0, 1.0).expect("fx");
    let mut twin = fx.clone();
    fx.prepare(48_000, 256).expect("prep");
    twin.prepare(48_000, 256).expect("prep");

    let mut b1 = Block::from_interleaved(256, 2, 48_000, input.clone()).expect("blk");
    let mut t1 = b1.clone();
    fx.process(&mut b1).expect("ok");
    twin.process(&mut t1).expect("ok");

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut poisoned = input.clone();
        poisoned[77] = bad;
        let mut bb = Block::from_interleaved(256, 2, 48_000, poisoned.clone()).expect("blk");
        assert_invalid(fx.process(&mut bb), "non-finite");
        // Block untouched.
        for (x, y) in bb.samples().iter().zip(poisoned.iter()) {
            assert_eq!(x.to_bits(), y.to_bits());
        }
    }

    // State unchanged: continues identically to the twin that never saw NaN.
    let mut b2 = Block::from_interleaved(256, 2, 48_000, input.clone()).expect("blk");
    let mut t2 = b2.clone();
    fx.process(&mut b2).expect("ok");
    twin.process(&mut t2).expect("ok");
    assert_eq!(b2, t2);
}

#[test]
fn channel_and_rate_mismatch_are_block_mismatch() {
    let mut fx = FilterEffect::new(RbjKind::AllPass, 500.0, 1.0).expect("fx");
    fx.prepare(48_000, 64).expect("prep");
    let mut mono = Block::new(64, 1, 48_000).expect("blk");
    assert!(matches!(
        fx.process(&mut mono),
        Err(DspError::BlockMismatch(_))
    ));
    let mut wrong_sr = Block::new(64, 2, 44_100).expect("blk");
    assert!(matches!(
        fx.process(&mut wrong_sr),
        Err(DspError::BlockMismatch(_))
    ));
}

#[test]
fn eq_chain_equals_serial_bands_and_enforces_band_limit() {
    let bands = vec![
        FilterEffect::new(RbjKind::HighPass, 40.0, 0.707).expect("b"),
        FilterEffect::new(RbjKind::LowShelf { gain_db: 3.0 }, 120.0, 0.707).expect("b"),
        FilterEffect::new(RbjKind::Peaking { gain_db: -4.0 }, 900.0, 2.0).expect("b"),
        FilterEffect::new(RbjKind::HighShelf { gain_db: 2.5 }, 8_000.0, 0.707).expect("b"),
    ];
    let mut serial = bands.clone();
    let mut eq = EqChain::new(bands).expect("eq");
    eq.prepare(48_000, 512).expect("prep");
    for b in &mut serial {
        b.prepare(48_000, 512).expect("prep");
    }
    let input = noise(512, 2, 0x5EED_0003);
    let mut be = Block::from_interleaved(512, 2, 48_000, input.clone()).expect("blk");
    let mut bs = be.clone();
    eq.process(&mut be).expect("eq");
    for b in &mut serial {
        b.process(&mut bs).expect("band");
    }
    assert_eq!(be, bs);

    // Combined response is the product of band responses.
    for &f in &[30.0, 120.0, 900.0, 8_000.0, 20_000.0] {
        let prod: f64 = serial
            .iter()
            .map(|b| b.magnitude_at(f).expect("m"))
            .product();
        assert!((eq.magnitude_at(f).expect("m") - prod).abs() <= 1e-12);
    }

    let many: Vec<FilterEffect> = (0..=MAX_EQ_BANDS)
        .map(|i| FilterEffect::new(RbjKind::Peaking { gain_db: 1.0 }, 100.0 + i as f64, 1.0))
        .collect::<Result<_, _>>()
        .expect("bands");
    assert_invalid(EqChain::new(many.clone()), "too many bands");
    let mut full = EqChain::new(many[..MAX_EQ_BANDS].to_vec()).expect("32 bands ok");
    assert_eq!(full.len(), MAX_EQ_BANDS);
    assert_invalid(full.push_band(many[0].clone()), "push past limit");

    let mixed = vec![
        FilterEffect::with_channels(RbjKind::Notch, 50.0, 4.0, 1).expect("b"),
        FilterEffect::with_channels(RbjKind::Notch, 60.0, 4.0, 2).expect("b"),
    ];
    assert_invalid(EqChain::new(mixed), "mixed channels");
}

#[test]
fn set_params_retunes_prepared_filter() {
    let mut fx = FilterEffect::new(RbjKind::LowPass, 1_000.0, 0.707).expect("fx");
    fx.prepare(48_000, 64).expect("prep");
    fx.set_params(RbjKind::Notch, 2_000.0, 5.0).expect("retune");
    let c = fx.coeffs().expect("coeffs");
    assert_eq!(c, rbj_coeffs(RbjKind::Notch, SR, 2_000.0, 5.0).expect("c"));
    // Out-of-range for the prepared rate: rejected, previous params kept.
    assert_invalid(fx.set_params(RbjKind::Notch, 30_000.0, 5.0), "f0 > nyq");
    assert_eq!(fx.f0(), 2_000.0);
    assert_eq!(fx.coeffs(), Some(c));
}

// ---------------------------------------------------------------------------
// HR-G1902 regressions
// ---------------------------------------------------------------------------

/// A tiny but finite positive `q` makes `alpha = sin(w0) / (2q)` overflow to
/// `inf` (`inf / inf = NaN` coefficients) or become so large that `a2` rounds
/// to exactly `-1` (a pole outside the unit circle). Both used to come back as
/// `Ok`; every kind must now reject them with `InvalidConfig`.
#[test]
fn rbj_rejects_tiny_q_that_overflows_alpha() {
    for &q in &[1e-309, f64::MIN_POSITIVE, 5e-324] {
        for kind in all_kinds(6.0) {
            assert_invalid(
                rbj_coeffs(kind, SR, 1000.0, q),
                &format!("{kind:?} q = {q:e}"),
            );
        }
    }
}

/// Any `Ok` result over a sweep of extreme-but-finite `q` (including values
/// just above the overflow edge) and gains has only finite coefficients and
/// strictly stable poles (inside the stability triangle).
#[test]
fn rbj_ok_results_are_always_finite_for_extreme_q() {
    let qs = [
        1e-300,
        1e-200,
        1e-100,
        1e-20,
        1e-3,
        1e3,
        1e100,
        1e300,
        f64::MAX,
    ];
    for &q in &qs {
        for &gain_db in &[-48.0, 0.0, 48.0] {
            for kind in all_kinds(gain_db) {
                for &f0 in &[1e-3, 20.0, 1000.0, 23_999.0] {
                    if let Ok(c) = rbj_coeffs(kind, SR, f0, q) {
                        for (name, v) in [
                            ("b0", c.b0),
                            ("b1", c.b1),
                            ("b2", c.b2),
                            ("a1", c.a1),
                            ("a2", c.a2),
                        ] {
                            assert!(v.is_finite(), "{kind:?} f0={f0} q={q:e}: {name} = {v}");
                        }
                        assert!(
                            c.a2.abs() < 1.0 && c.a1.abs() < 1.0 + c.a2,
                            "{kind:?} f0={f0} q={q:e}: unstable a1={} a2={}",
                            c.a1,
                            c.a2
                        );
                    }
                }
            }
        }
    }
}

/// `FilterEffect` prepare propagates the rejection and stays unprepared, so a
/// NaN filter can never poison the TDF-II state.
#[test]
fn filter_effect_prepare_rejects_tiny_q() {
    let mut f = FilterEffect::new(RbjKind::Peaking { gain_db: 6.0 }, 1000.0, 1e-309)
        .expect("construction validates ranges only");
    assert_invalid(f.prepare(48_000, 64), "FilterEffect tiny q");
    let mut b = Block::from_interleaved(4, 2, 48_000, vec![0.25; 8]).expect("blk");
    assert!(f.process(&mut b).is_err(), "must stay unprepared");
}
