use std::f64::consts::{FRAC_1_SQRT_2, PI};

use daw::metering::{
    ABSOLUTE_GATE_LKFS, K_WEIGHT_HIGHPASS_48K, K_WEIGHT_SHELF_48K, TRUE_PEAK_COEFFICIENTS,
};
use daw::{
    BiquadCoefficients, DawSession, KWeightFilter, MeterError, TruePeakDetector, measure_pcm16,
    measure_stereo, normalize_to_lufs, normalize_to_true_peak,
};

const FS: u32 = 48_000;

fn sine(freq: f64, amp: f64, phase: f64, seconds: f64, fs: u32) -> Vec<f64> {
    let n = (seconds * f64::from(fs)).round() as usize;
    (0..n)
        .map(|i| amp * (2.0 * PI * freq * i as f64 / f64::from(fs) + phase).sin())
        .collect()
}

/// `amp * sin(pi n / 2 + pi / 4)` built from its exact sample values `amp / sqrt(2) * [1, 1, -1, -1]`:
/// a quarter-rate sine whose samples all sit 3.01 dB below its continuous-time peak.
fn quarter_rate_sine(amp: f64, frames: usize) -> Vec<f64> {
    (0..frames)
        .map(|n| {
            if n % 4 < 2 {
                amp * FRAC_1_SQRT_2
            } else {
                -amp * FRAC_1_SQRT_2
            }
        })
        .collect()
}

fn dual(mono: &[f64]) -> Vec<[f64; 2]> {
    mono.iter().map(|&x| [x, x]).collect()
}

fn db(amp: f64) -> f64 {
    10f64.powf(amp / 20.0)
}

fn close(actual: f64, expected: f64, tol: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{what}: got {actual}, expected {expected} ± {tol}"
    );
}

#[test]
fn full_scale_1khz_dual_mono_reads_zero_lufs() {
    let r = measure_stereo(&dual(&sine(1000.0, 1.0, 0.0, 5.0, FS)), FS).unwrap();
    close(r.integrated_lufs, 0.0, 0.1, "integrated");
    close(r.momentary_max_lufs, 0.0, 0.1, "momentary");
    close(r.short_term_max_lufs, 0.0, 0.1, "short-term");
    close(r.loudness_range_lu, 0.0, 0.1, "constant LRA");
    close(r.sample_peak_dbfs, 0.0, 1e-9, "sample peak");
    close(r.rms_dbfs, -3.0103, 1e-3, "rms");
    close(r.crest_factor_db, 3.0103, 1e-3, "crest");
    assert!(r.true_peak >= r.sample_peak);
    assert_eq!(r.frames, 240_000);
    assert_eq!(r.sample_rate, FS);
}

#[test]
fn single_channel_1khz_reads_minus_3_01_lufs() {
    let s: Vec<[f64; 2]> = sine(1000.0, 1.0, 0.0, 5.0, FS)
        .iter()
        .map(|&x| [x, 0.0])
        .collect();
    let r = measure_stereo(&s, FS).unwrap();
    close(r.integrated_lufs, -3.01, 0.1, "integrated");
}

#[test]
fn loudness_is_linear_in_level_and_holds_across_sample_rates() {
    for fs in [44_100, 48_000, 96_000] {
        let r = measure_stereo(&dual(&sine(1000.0, db(-20.0), 0.0, 4.0, fs)), fs).unwrap();
        close(r.integrated_lufs, -20.0, 0.1, &format!("integrated @ {fs}"));
        close(
            r.momentary_max_lufs,
            -20.0,
            0.1,
            &format!("momentary @ {fs}"),
        );
    }
}

#[test]
fn derived_k_weighting_matches_the_48k_reference() {
    let shelf = BiquadCoefficients::k_weight_shelf(48_000).unwrap();
    let hp = BiquadCoefficients::k_weight_highpass(48_000).unwrap();
    for (d, r) in [(shelf, K_WEIGHT_SHELF_48K), (hp, K_WEIGHT_HIGHPASS_48K)] {
        for (a, b) in [
            (d.b0, r.b0),
            (d.b1, r.b1),
            (d.b2, r.b2),
            (d.a1, r.a1),
            (d.a2, r.a2),
        ] {
            close(a, b, 1e-8, "coefficient");
        }
    }
    let f = KWeightFilter::new(48_000).unwrap();
    assert_eq!(
        f.coefficients(),
        (K_WEIGHT_SHELF_48K, K_WEIGHT_HIGHPASS_48K)
    );
    assert_eq!(f.sample_rate(), 48_000);
    assert!(KWeightFilter::new(8_000).is_ok());
    assert!(KWeightFilter::new(384_000).is_ok());
    assert_eq!(
        KWeightFilter::new(7_999),
        Err(MeterError::InvalidSampleRate)
    );
    assert_eq!(
        KWeightFilter::new(384_001),
        Err(MeterError::InvalidSampleRate)
    );
}

#[test]
fn k_filter_reset_restores_initial_response() {
    let mut f = KWeightFilter::new(44_100).unwrap();
    let first: Vec<f64> = (0..32)
        .map(|i| f.process(if i == 0 { 1.0 } else { 0.0 }))
        .collect();
    f.reset();
    let again: Vec<f64> = (0..32)
        .map(|i| f.process(if i == 0 { 1.0 } else { 0.0 }))
        .collect();
    assert_eq!(first, again);
}

#[test]
fn inter_sample_peak_of_quarter_rate_sine_is_3_01_db_above_sample_peak() {
    let s = dual(&quarter_rate_sine(1.0, FS as usize));
    let r = measure_stereo(&s, FS).unwrap();
    assert_eq!(r.sample_peak, FRAC_1_SQRT_2);
    close(
        r.true_peak_dbtp - r.sample_peak_dbfs,
        3.01,
        0.1,
        "true-peak excess",
    );
    close(r.true_peak_dbtp, 0.0, 0.1, "true peak");
}

#[test]
fn true_peak_detector_never_reports_below_sample_peak() {
    let taps: f64 = TRUE_PEAK_COEFFICIENTS[0].iter().sum();
    close(taps, 1.0, 0.01, "phase-0 DC gain");
    let mut d = TruePeakDetector::new();
    assert!(d.process(0.5) >= 0.5);
    d.process(-0.25);
    assert!(d.flush() >= 0.5);
    assert!(d.peak() >= 0.5);
    d.reset();
    assert_eq!(d.peak(), 0.0);
}

#[test]
fn silence_and_sub_gate_signals_read_negative_infinity() {
    let silence = vec![[0.0; 2]; 48_000];
    let r = measure_stereo(&silence, FS).unwrap();
    assert_eq!(r.integrated_lufs, f64::NEG_INFINITY);
    assert_eq!(r.momentary_max_lufs, f64::NEG_INFINITY);
    assert_eq!(r.short_term_max_lufs, f64::NEG_INFINITY);
    assert_eq!(r.sample_peak_dbfs, f64::NEG_INFINITY);
    assert_eq!(r.true_peak_dbtp, f64::NEG_INFINITY);
    assert_eq!(r.rms_dbfs, f64::NEG_INFINITY);
    assert_eq!(r.crest_factor_db, 0.0);
    assert_eq!(r.loudness_range_lu, 0.0);
    assert_eq!(
        normalize_to_lufs(&silence, FS, -23.0, None),
        Err(MeterError::SilentSignal)
    );
    assert_eq!(
        normalize_to_true_peak(&silence, FS, -1.0),
        Err(MeterError::SilentSignal)
    );

    let quiet = dual(&sine(1000.0, db(-80.0), 0.0, 2.0, FS));
    let r = measure_stereo(&quiet, FS).unwrap();
    assert!(r.momentary_max_lufs < ABSOLUTE_GATE_LKFS);
    close(r.momentary_max_lufs, -80.0, 0.1, "sub-gate momentary");
    assert_eq!(r.integrated_lufs, f64::NEG_INFINITY);
    assert_eq!(
        normalize_to_lufs(&quiet, FS, -23.0, None),
        Err(MeterError::SilentSignal)
    );
}

#[test]
fn short_clip_falls_back_to_a_single_full_buffer_block() {
    let clip = dual(&sine(1000.0, db(-20.0), 0.0, 0.2, FS));
    let r = measure_stereo(&clip, FS).unwrap();
    close(r.integrated_lufs, -20.0, 0.15, "integrated");
    close(
        r.momentary_max_lufs,
        r.integrated_lufs,
        1e-9,
        "momentary == integrated",
    );
    close(
        r.short_term_max_lufs,
        r.integrated_lufs,
        1e-9,
        "short-term == integrated",
    );
    assert_eq!(r.loudness_range_lu, 0.0);
    let one = measure_stereo(&[[0.5, -0.5]], FS).unwrap();
    assert!(one.integrated_lufs.is_finite());
}

#[test]
fn dc_offset_and_clipped_samples_are_reported() {
    let mut s: Vec<[f64; 2]> = (0..4_800)
        .map(|i| [0.25, if i % 2 == 0 { -0.1 } else { 0.1 }])
        .collect();
    s[10] = [1.0, -1.5];
    s[11] = [0.999, 0.0];
    let r = measure_stereo(&s, FS).unwrap();
    close(
        r.dc_offset[0],
        (0.25 * 4_798.0 + 1.0 + 0.999) / 4_800.0,
        1e-12,
        "left dc",
    );
    close(
        r.dc_offset[1],
        (-1.5 - 0.0 - (-0.1) - 0.1) / 4_800.0,
        1e-12,
        "right dc",
    );
    assert_eq!(r.clipped_samples, 2);
    close(r.sample_peak, 1.5, 0.0, "sample peak");
}

#[test]
fn integrated_dual_gate_ignores_silence_and_quiet_passages() {
    let mut program = dual(&sine(1000.0, db(-20.0), 0.0, 10.0, FS));
    program.extend(dual(&sine(1000.0, db(-40.0), 0.0, 10.0, FS)));
    program.extend(vec![[0.0; 2]; 10 * FS as usize]);
    let r = measure_stereo(&program, FS).unwrap();
    // The quiet half sits 20 LU down, below the relative gate (~-33 LUFS); silence is
    // removed by the absolute gate. Without gating the mean would read about -24.7 LUFS.
    close(r.integrated_lufs, -20.0, 0.1, "integrated");

    // Halves 4 LU apart both pass the relative gate and are energy-averaged.
    let mut close_levels = dual(&sine(1000.0, db(-26.0), 0.0, 10.0, FS));
    close_levels.extend(dual(&sine(1000.0, db(-30.0), 0.0, 10.0, FS)));
    let r = measure_stereo(&close_levels, FS).unwrap();
    let expected = 10.0 * ((db(-26.0).powi(2) + db(-30.0).powi(2)) / 2.0).log10();
    close(
        r.integrated_lufs,
        expected,
        0.1,
        "both halves inside relative gate",
    );
}

#[test]
fn loudness_range_is_zero_for_constant_and_ten_lu_for_two_level_program() {
    let constant = dual(&sine(1000.0, db(-23.0), 0.0, 20.0, FS));
    let r = measure_stereo(&constant, FS).unwrap();
    close(r.loudness_range_lu, 0.0, 0.05, "constant LRA");

    let mut dynamic = dual(&sine(1000.0, db(-20.0), 0.0, 10.0, FS));
    dynamic.extend(dual(&sine(1000.0, db(-30.0), 0.0, 10.0, FS)));
    let r = measure_stereo(&dynamic, FS).unwrap();
    close(r.loudness_range_lu, 10.0, 0.2, "dynamic LRA");
    close(r.short_term_max_lufs, -20.0, 0.1, "short-term max");
}

#[test]
fn normalize_to_lufs_hits_target_and_respects_true_peak_ceiling() {
    let s = dual(&sine(1000.0, db(-20.0), 0.0, 5.0, FS));
    let (out, gain_db) = normalize_to_lufs(&s, FS, -23.0, None).unwrap();
    let r = measure_stereo(&out, FS).unwrap();
    close(r.integrated_lufs, -23.0, 1e-6, "normalized loudness");
    close(gain_db, -3.0, 0.1, "gain");

    // Raising to -5 LUFS would need a ~-5 dBTP peak; a -8 dBTP ceiling caps it.
    let (out, gain_db) = normalize_to_lufs(&s, FS, -5.0, Some(-8.0)).unwrap();
    let r = measure_stereo(&out, FS).unwrap();
    assert!(
        r.true_peak <= db(-8.0) * (1.0 + 1e-12),
        "true peak {}",
        r.true_peak_dbtp
    );
    close(r.true_peak_dbtp, -8.0, 1e-6, "capped true peak");
    assert!(gain_db < 15.0);
    assert!(r.integrated_lufs < -5.0);

    // A generous ceiling does not limit the gain.
    let (_, uncapped) = normalize_to_lufs(&s, FS, -5.0, Some(0.0)).unwrap();
    close(uncapped, 15.0, 0.1, "uncapped gain");

    assert!(matches!(
        normalize_to_lufs(&s, FS, f64::NAN, None),
        Err(MeterError::InvalidTarget(_))
    ));
    assert!(matches!(
        normalize_to_lufs(&s, FS, -23.0, Some(f64::INFINITY)),
        Err(MeterError::InvalidTarget(_))
    ));
}

#[test]
fn normalize_to_true_peak_sets_the_peak() {
    let s = dual(&quarter_rate_sine(0.5, FS as usize));
    let (out, gain_db) = normalize_to_true_peak(&s, FS, -1.0).unwrap();
    let r = measure_stereo(&out, FS).unwrap();
    close(r.true_peak_dbtp, -1.0, 1e-9, "true peak");
    close(gain_db, 5.02, 0.1, "gain");
    assert!(matches!(
        normalize_to_true_peak(&s, FS, f64::NEG_INFINITY),
        Err(MeterError::InvalidTarget(_))
    ));
}

#[test]
fn measure_pcm16_uses_the_project_scale() {
    let pcm: Vec<[i16; 2]> = sine(1000.0, 0.5, 0.0, 3.0, FS)
        .iter()
        .map(|&x| {
            let v = (x * 32768.0).round() as i16;
            [v, v]
        })
        .collect();
    let r = measure_pcm16(&pcm, FS).unwrap();
    close(r.sample_peak, 0.5, 1e-12, "half-scale peak");
    close(r.integrated_lufs, -6.02, 0.1, "integrated");

    let r = measure_pcm16(&[[i16::MIN, i16::MAX]], FS).unwrap();
    assert_eq!(r.sample_peak, 1.0);
    assert_eq!(r.clipped_samples, 1);
    assert_eq!(measure_pcm16(&[], FS), Err(MeterError::EmptyBuffer));
}

#[test]
fn mixdown_stereo_output_can_be_metered() {
    let mut session = DawSession::new(FS, 2, 2, 0.98);
    let track = session.add_track("Tone").unwrap();
    session.tracks.get_mut(&track).unwrap().audio_clip =
        dual(&sine(1000.0, db(-20.0), 0.0, 2.0, FS));
    let (mix, stats) = session.mixdown_stereo(2 * FS as usize, 120.0).unwrap();
    let r = measure_stereo(&mix, FS).unwrap();
    close(
        r.sample_peak,
        stats.peak,
        1e-12,
        "peak agrees with MixStats",
    );
    close(
        20.0 * stats.rms.log10(),
        r.rms_dbfs,
        1e-9,
        "rms agrees with MixStats",
    );
    // Centre pan with sqrt(2) fader compensation is unity on each channel.
    close(r.integrated_lufs, -20.0, 0.1, "integrated");
    assert!(r.true_peak <= 0.98 + 1e-3);
}

#[test]
fn invalid_inputs_are_rejected() {
    let ok = vec![[0.1, 0.1]; 100];
    assert_eq!(measure_stereo(&[], FS), Err(MeterError::EmptyBuffer));
    assert_eq!(measure_stereo(&ok, 0), Err(MeterError::InvalidSampleRate));
    assert_eq!(
        measure_stereo(&ok, 7_999),
        Err(MeterError::InvalidSampleRate)
    );
    assert_eq!(
        measure_stereo(&ok, 400_000),
        Err(MeterError::InvalidSampleRate)
    );
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut s = ok.clone();
        s[50][1] = bad;
        assert_eq!(measure_stereo(&s, FS), Err(MeterError::NonFiniteSample));
        assert_eq!(
            normalize_to_lufs(&s, FS, -23.0, None),
            Err(MeterError::NonFiniteSample)
        );
        assert_eq!(
            normalize_to_true_peak(&s, FS, -1.0),
            Err(MeterError::NonFiniteSample)
        );
    }
    assert_eq!(
        normalize_to_lufs(&[], FS, -23.0, None),
        Err(MeterError::EmptyBuffer)
    );
    assert_eq!(
        normalize_to_true_peak(&ok, 1_000, -1.0),
        Err(MeterError::InvalidSampleRate)
    );
    assert!(!MeterError::InvalidTarget("x").to_string().is_empty());
}
