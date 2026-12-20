use std::f64::consts::PI;

use nle::loudness_meter::{
    ChannelRole, LoudnessError, LoudnessMeter, LoudnessReport, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE,
    k_weighting_coeffs,
};

fn db_to_amp(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

fn gen_sine_interleaved(
    sample_rate: u32,
    duration_secs: f64,
    freq_hz: f64,
    channel_amps: &[f64],
) -> Vec<f32> {
    let frames = (f64::from(sample_rate) * duration_secs).round() as usize;
    let num_channels = channel_amps.len();
    let mut out = Vec::with_capacity(frames * num_channels);
    let omega = 2.0 * PI * freq_hz / f64::from(sample_rate);
    for n in 0..frames {
        let s = (omega * (n as f64)).sin();
        for &amp in channel_amps {
            out.push((amp * s) as f32);
        }
    }
    out
}

fn assert_opt_f64_bits_eq(a: Option<f64>, b: Option<f64>, label: &str) {
    match (a, b) {
        (Some(x), Some(y)) => {
            assert_eq!(x.to_bits(), y.to_bits(), "{label} bit mismatch: {x} vs {y}")
        }
        (None, None) => {}
        _ => panic!("{label} presence mismatch: {a:?} vs {b:?}"),
    }
}

fn assert_reports_bit_identical(a: LoudnessReport, b: LoudnessReport) {
    assert_opt_f64_bits_eq(a.integrated_lufs, b.integrated_lufs, "integrated_lufs");
    assert_opt_f64_bits_eq(
        a.momentary_max_lufs,
        b.momentary_max_lufs,
        "momentary_max_lufs",
    );
    assert_opt_f64_bits_eq(
        a.short_term_max_lufs,
        b.short_term_max_lufs,
        "short_term_max_lufs",
    );
    assert_opt_f64_bits_eq(
        a.loudness_range_lu,
        b.loudness_range_lu,
        "loudness_range_lu",
    );
    assert_opt_f64_bits_eq(
        a.true_peak_dbtp_approx,
        b.true_peak_dbtp_approx,
        "true_peak_dbtp_approx",
    );
    assert_opt_f64_bits_eq(a.sample_peak_dbfs, b.sample_peak_dbfs, "sample_peak_dbfs");
}

#[test]
fn k_weighting_48khz_matches_bs1770_4_table() {
    let (s1, s2) = k_weighting_coeffs(48_000).expect("48 kHz must succeed");

    // ITU-R BS.1770-4 Table 1 (Stage 1 pre-filter)
    assert!((s1.b0 - 1.535_124_859_586_97).abs() < 1e-6);
    assert!((s1.b1 - (-2.691_696_189_406_38)).abs() < 1e-6);
    assert!((s1.b2 - 1.198_392_810_852_85).abs() < 1e-6);
    assert!((s1.a1 - (-1.690_659_293_182_41)).abs() < 1e-6);
    assert!((s1.a2 - 0.732_480_774_215_85).abs() < 1e-6);

    // ITU-R BS.1770-4 Table 2 (Stage 2 RLB high-pass)
    assert!((s2.b0 - 1.0).abs() < 1e-6);
    assert!((s2.b1 - (-2.0)).abs() < 1e-6);
    assert!((s2.b2 - 1.0).abs() < 1e-6);
    assert!((s2.a1 - (-1.990_047_454_833_98)).abs() < 1e-6);
    assert!((s2.a2 - 0.990_072_250_366_21).abs() < 1e-6);
}

#[test]
fn k_weighting_coeffs_arbitrary_sample_rates_are_stable() {
    for &sr in &[
        8_000, 16_000, 22_050, 44_100, 48_000, 96_000, 192_000, 384_000,
    ] {
        let (s1, s2) = k_weighting_coeffs(sr).expect("valid sample rate");
        for c in [s1, s2] {
            assert!(c.b0.is_finite() && c.b1.is_finite() && c.b2.is_finite());
            assert!(c.a1.is_finite() && c.a2.is_finite());
            // Jury stability criterion for 2nd-order denominator 1 + a1*z^-1 + a2*z^-2:
            assert!(c.a2.abs() < 1.0, "a2 out of unit circle at {sr} Hz");
            assert!(
                c.a1.abs() < 1.0 + c.a2,
                "poles outside unit circle at {sr} Hz"
            );
        }
    }
}

#[test]
fn ebu_3341_997hz_stereo_minus_23_lufs() {
    // EBU Tech 3341 Test 1: stereo 997 Hz sine at -23.0 dBFS peak on L & R -> -23.0 LUFS.
    let amp_23 = db_to_amp(-23.0);
    let signal = gen_sine_interleaved(48_000, 5.0, 997.0, &[amp_23, amp_23]);

    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter.push_interleaved(&signal).unwrap();
    let report = meter.report();

    let integrated = report.integrated_lufs.expect("integrated");
    let momentary = report.momentary_max_lufs.expect("momentary");
    let short_term = report.short_term_max_lufs.expect("short-term");
    assert!(
        (integrated - (-23.0)).abs() <= 0.1,
        "expected -23.0 +- 0.1 LUFS, got {integrated}"
    );
    assert!(
        (momentary - (-23.0)).abs() <= 0.1,
        "expected momentary -23.0 +- 0.1 LUFS, got {momentary}"
    );
    assert!(
        (short_term - (-23.0)).abs() <= 0.1,
        "expected short-term -23.0 +- 0.1 LUFS, got {short_term}"
    );

    // Equal-power stereo sine with combined -20 dBFS sine energy (amp = 10^(-20/20)/sqrt(2) per ch)
    // has total RMS -23.01 dBFS -> -23.01 LUFS (within -23.0 +- 0.1 LUFS).
    let amp_20_eq_power = db_to_amp(-20.0) / 2.0_f64.sqrt();
    let eq_signal = gen_sine_interleaved(48_000, 5.0, 997.0, &[amp_20_eq_power, amp_20_eq_power]);
    let mut eq_meter =
        LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    eq_meter.push_interleaved(&eq_signal).unwrap();
    let eq_integrated = eq_meter.report().integrated_lufs.expect("integrated");
    assert!(
        (eq_integrated - (-23.0)).abs() <= 0.1,
        "expected equal-power -20 dBFS stereo -> -23.0 +- 0.1 LUFS, got {eq_integrated}"
    );
}

#[test]
fn ebu_3341_997hz_mono_minus_20_dbfs_and_dual_mono_channel_sum() {
    // Mono 997 Hz sine at -20.0 dBFS peak has RMS = -23.0103 dBFS -> -23.01 LUFS.
    let amp_20 = db_to_amp(-20.0);
    let mono = gen_sine_interleaved(48_000, 4.0, 997.0, &[amp_20]);
    let mut mono_meter = LoudnessMeter::new(48_000, &[ChannelRole::Center]).unwrap();
    mono_meter.push_interleaved(&mono).unwrap();
    let mono_lufs = mono_meter.report().integrated_lufs.unwrap();
    assert!(
        (mono_lufs - (-23.01)).abs() <= 0.1,
        "mono -20 dBFS peak should be ~-23.01 LUFS, got {mono_lufs}"
    );

    // Dual-mono stereo at -20.0 dBFS peak on both L and R doubles power (+3.01 dB) -> -20.0 LUFS.
    let stereo = gen_sine_interleaved(48_000, 4.0, 997.0, &[amp_20, amp_20]);
    let mut stereo_meter =
        LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    stereo_meter.push_interleaved(&stereo).unwrap();
    let stereo_lufs = stereo_meter.report().integrated_lufs.unwrap();
    assert!(
        (stereo_lufs - (-20.0)).abs() <= 0.1,
        "dual-mono stereo -20 dBFS peak should be ~-20.0 LUFS, got {stereo_lufs}"
    );
    assert!(((stereo_lufs - mono_lufs) - 3.0103).abs() < 0.02);
}

#[test]
fn sample_rate_consistency_44100_48000_96000() {
    let amp = db_to_amp(-23.0);
    let measure = |sr: u32| {
        let sig = gen_sine_interleaved(sr, 4.0, 997.0, &[amp, amp]);
        let mut m = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
        m.push_interleaved(&sig).unwrap();
        m.report().integrated_lufs.unwrap()
    };

    let lufs_44k = measure(44_100);
    let lufs_48k = measure(48_000);
    let lufs_96k = measure(96_000);

    assert!(
        (lufs_44k - lufs_48k).abs() <= 0.1,
        "44.1k ({lufs_44k}) vs 48k ({lufs_48k}) exceeded 0.1 LU"
    );
    assert!(
        (lufs_96k - lufs_48k).abs() <= 0.1,
        "96k ({lufs_96k}) vs 48k ({lufs_48k}) exceeded 0.1 LU"
    );
    assert!(
        (lufs_44k - lufs_96k).abs() <= 0.1,
        "44.1k ({lufs_44k}) vs 96k ({lufs_96k}) exceeded 0.1 LU"
    );

    // Also verify extreme boundary sample rates remain consistent.
    let lufs_8k = measure(MIN_SAMPLE_RATE);
    let lufs_384k = measure(MAX_SAMPLE_RATE);
    assert!(
        (lufs_8k - lufs_48k).abs() <= 0.1,
        "8k ({lufs_8k}) vs 48k ({lufs_48k}) exceeded 0.1 LU"
    );
    assert!(
        (lufs_384k - lufs_48k).abs() <= 0.1,
        "384k ({lufs_384k}) vs 48k ({lufs_48k}) exceeded 0.1 LU"
    );
}

#[test]
fn silence_reports_none_never_nan_or_inf() {
    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();

    // Fresh meter before any input.
    let empty_report = meter.report();
    assert_eq!(empty_report.integrated_lufs, None);
    assert_eq!(empty_report.momentary_max_lufs, None);
    assert_eq!(empty_report.short_term_max_lufs, None);
    assert_eq!(empty_report.loudness_range_lu, None);
    assert_eq!(empty_report.true_peak_dbtp_approx, None);
    assert_eq!(empty_report.sample_peak_dbfs, None);

    // 5 seconds of silence (mix of +0.0 and -0.0).
    let mut silence = vec![0.0_f32; 48_000 * 5 * 2];
    for s in silence.iter_mut().step_by(2) {
        *s = -0.0_f32;
    }
    meter.push_interleaved(&silence).unwrap();
    let report = meter.report();
    assert_eq!(report.integrated_lufs, None);
    assert_eq!(report.momentary_max_lufs, None);
    assert_eq!(report.short_term_max_lufs, None);
    assert_eq!(report.loudness_range_lu, None);
    assert_eq!(report.true_peak_dbtp_approx, None);
    assert_eq!(report.sample_peak_dbfs, None);
}

#[test]
fn absolute_gate_excludes_sub_minus_70_lufs_and_silence() {
    // Signal below -70 LUFS (-80 dBFS stereo sine) is gated out from integrated and LRA.
    let quiet_amp = db_to_amp(-80.0);
    let quiet = gen_sine_interleaved(48_000, 4.0, 997.0, &[quiet_amp, quiet_amp]);
    let mut quiet_meter =
        LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    quiet_meter.push_interleaved(&quiet).unwrap();
    let qrep = quiet_meter.report();

    assert_eq!(qrep.integrated_lufs, None);
    assert_eq!(qrep.loudness_range_lu, None);
    // Ungated momentary/short-term/peak meters still report finite values.
    assert!(qrep.momentary_max_lufs.unwrap().is_finite());
    assert!(qrep.short_term_max_lufs.unwrap().is_finite());
    assert!((qrep.momentary_max_lufs.unwrap() - (-80.0)).abs() < 0.2);

    // Silence padded around a -23 LUFS tone must be excluded by the -70 LUFS absolute gate.
    // For a 4.0 s tone padded with silence on both sides, 37 full 400 ms blocks + 6 boundary
    // transition blocks (25%/50%/75% overlap entering and leaving, total energy = 40 blocks)
    // pass gating, giving exact BS.1770-4 value -23.0 + 10*log10(40/43) ~= -23.314 LUFS,
    // completely invariant to how many additional seconds of silence are padded.
    let tone_amp = db_to_amp(-23.0);
    let silence_4s = vec![0.0_f32; 48_000 * 4 * 2];
    let silence_12s = vec![0.0_f32; 48_000 * 12 * 2];
    let tone = gen_sine_interleaved(48_000, 4.0, 997.0, &[tone_amp, tone_amp]);

    let mut padded_short =
        LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    padded_short.push_interleaved(&silence_4s).unwrap();
    padded_short.push_interleaved(&tone).unwrap();
    padded_short.push_interleaved(&silence_4s).unwrap();
    let integrated_short = padded_short.report().integrated_lufs.unwrap();

    let mut padded_long =
        LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    padded_long.push_interleaved(&silence_12s).unwrap();
    padded_long.push_interleaved(&tone).unwrap();
    padded_long.push_interleaved(&silence_12s).unwrap();
    let integrated_long = padded_long.report().integrated_lufs.unwrap();

    let expected_padded = -23.0 + 10.0 * (40.0_f64 / 43.0_f64).log10();
    assert!(
        (integrated_short - expected_padded).abs() <= 0.02,
        "expected exact BS.1770-4 value {expected_padded:.4} LUFS, got {integrated_short:.4}"
    );
    assert_eq!(
        integrated_short.to_bits(),
        integrated_long.to_bits(),
        "extra silence must be completely excluded by -70 LUFS absolute gate"
    );
}

#[test]
fn relative_gate_minus_10_lu_excludes_quiet_passages() {
    let sr = 48_000;
    let loud_amp = db_to_amp(-20.0);
    let gated_out_amp = db_to_amp(-36.0);
    let kept_amp = db_to_amp(-26.0);

    // Case A: 5 s at -20 LUFS + 5 s at -36 LUFS.
    // Both exceed -70 LUFS, but -36 LUFS falls below the -10 LU relative gate (~-33 LUFS).
    let mut meter_a = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter_a
        .push_interleaved(&gen_sine_interleaved(sr, 5.0, 997.0, &[loud_amp, loud_amp]))
        .unwrap();
    meter_a
        .push_interleaved(&gen_sine_interleaved(
            sr,
            5.0,
            997.0,
            &[gated_out_amp, gated_out_amp],
        ))
        .unwrap();
    let lufs_a = meter_a.report().integrated_lufs.unwrap();
    assert!(
        (lufs_a - (-20.0)).abs() <= 0.25,
        "relative gate should exclude -36 LUFS section; expected ~-20.0, got {lufs_a}"
    );

    // Case B: 5 s at -20 LUFS + 5 s at -26 LUFS.
    // -26 LUFS exceeds the -10 LU relative gate (~-32 LUFS), so it contributes to the mean (~-22.0 LUFS).
    let mut meter_b = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter_b
        .push_interleaved(&gen_sine_interleaved(sr, 5.0, 997.0, &[loud_amp, loud_amp]))
        .unwrap();
    meter_b
        .push_interleaved(&gen_sine_interleaved(sr, 5.0, 997.0, &[kept_amp, kept_amp]))
        .unwrap();
    let lufs_b = meter_b.report().integrated_lufs.unwrap();
    let expected_b = 10.0 * ((10.0_f64.powf(-2.0) + 10.0_f64.powf(-2.6)) / 2.0).log10();
    assert!(
        (lufs_b - expected_b).abs() <= 0.25,
        "expected ~{expected_b:.2} LUFS when -26 LUFS passes relative gate, got {lufs_b:.2}"
    );
    assert!(
        lufs_a - lufs_b > 1.5,
        "Case A ({lufs_a}) should be notably louder than Case B ({lufs_b})"
    );
}

#[test]
fn lra_stepped_level_signal_ebu_3342() {
    let sr = 48_000;
    let low_amp = db_to_amp(-30.0);
    let high_amp = db_to_amp(-20.0);

    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 10.0, 997.0, &[low_amp, low_amp]))
        .unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(
            sr,
            10.0,
            997.0,
            &[high_amp, high_amp],
        ))
        .unwrap();

    let lra = meter.report().loudness_range_lu.expect("LRA must be Some");
    assert!(
        (lra - 10.0).abs() <= 0.2,
        "expected LRA ~10.0 LU for -30/-20 LUFS stepped signal, got {lra}"
    );
}

#[test]
fn lra_constant_tone_is_near_zero() {
    let sr = 48_000;
    let amp = db_to_amp(-23.0);
    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 6.0, 997.0, &[amp, amp]))
        .unwrap();

    let lra = meter.report().loudness_range_lu.expect("LRA must be Some");
    assert!(
        lra <= 0.05,
        "constant tone should have LRA near 0.0 LU, got {lra}"
    );
}

#[test]
fn lra_relative_gate_minus_20_lu_excludes_very_quiet_segment() {
    let sr = 48_000;
    let very_quiet = db_to_amp(-50.0);
    let loud = db_to_amp(-20.0);

    // 10 s at -50 LUFS + 10 s at -20 LUFS:
    // Both pass -70 LUFS, but mean is ~-23 LUFS -> relative LRA gate is ~-43 LUFS,
    // excluding the -50 LUFS plateau. Without -20 LU relative gating LRA would be ~30 LU.
    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(
            sr,
            10.0,
            997.0,
            &[very_quiet, very_quiet],
        ))
        .unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 10.0, 997.0, &[loud, loud]))
        .unwrap();

    let lra = meter.report().loudness_range_lu.expect("LRA must be Some");
    assert!(
        lra < 15.0,
        "-20 LU relative gate should exclude -50 LUFS segment (LRA must be well below 30 LU); got {lra}"
    );
}

#[test]
fn lfe_channel_excluded_from_loudness() {
    let sr = 48_000;
    let layout = [
        ChannelRole::Left,
        ChannelRole::Right,
        ChannelRole::Center,
        ChannelRole::Lfe,
        ChannelRole::LeftSurround,
        ChannelRole::RightSurround,
    ];
    let amp = db_to_amp(-23.0);

    // Same L/R content, one with silent LFE and one with full-scale 0 dBFS LFE.
    let sig_silent_lfe = gen_sine_interleaved(sr, 4.0, 997.0, &[amp, amp, 0.0, 0.0, 0.0, 0.0]);
    let sig_loud_lfe = gen_sine_interleaved(sr, 4.0, 997.0, &[amp, amp, 0.0, 1.0, 0.0, 0.0]);

    let mut m_silent = LoudnessMeter::new(sr, &layout).unwrap();
    m_silent.push_interleaved(&sig_silent_lfe).unwrap();
    let r_silent = m_silent.report();

    let mut m_loud = LoudnessMeter::new(sr, &layout).unwrap();
    m_loud.push_interleaved(&sig_loud_lfe).unwrap();
    let r_loud = m_loud.report();

    assert_opt_f64_bits_eq(
        r_silent.integrated_lufs,
        r_loud.integrated_lufs,
        "LFE must not affect integrated_lufs",
    );
    assert_opt_f64_bits_eq(
        r_silent.momentary_max_lufs,
        r_loud.momentary_max_lufs,
        "LFE must not affect momentary_max_lufs",
    );
    assert_opt_f64_bits_eq(
        r_silent.short_term_max_lufs,
        r_loud.short_term_max_lufs,
        "LFE must not affect short_term_max_lufs",
    );
    assert_opt_f64_bits_eq(
        r_silent.loudness_range_lu,
        r_loud.loudness_range_lu,
        "LFE must not affect loudness_range_lu",
    );

    // LFE-only signal produces None for all loudness metrics.
    let lfe_only = gen_sine_interleaved(sr, 4.0, 80.0, &[0.8]);
    let mut m_lfe_only = LoudnessMeter::new(sr, &[ChannelRole::Lfe]).unwrap();
    m_lfe_only.push_interleaved(&lfe_only).unwrap();
    let r_lfe_only = m_lfe_only.report();
    assert_eq!(r_lfe_only.integrated_lufs, None);
    assert_eq!(r_lfe_only.momentary_max_lufs, None);
    assert_eq!(r_lfe_only.short_term_max_lufs, None);
    assert_eq!(r_lfe_only.loudness_range_lu, None);
}

#[test]
fn surround_channel_weighting_1_41() {
    let sr = 48_000;
    let amp = db_to_amp(-20.0);
    let mono = gen_sine_interleaved(sr, 3.5, 997.0, &[amp]);

    let measure_role = |role: ChannelRole| {
        let mut m = LoudnessMeter::new(sr, &[role]).unwrap();
        m.push_interleaved(&mono).unwrap();
        m.report().integrated_lufs.unwrap()
    };

    let left = measure_role(ChannelRole::Left);
    let center = measure_role(ChannelRole::Center);
    let ls = measure_role(ChannelRole::LeftSurround);
    let rs = measure_role(ChannelRole::RightSurround);

    assert_eq!(left.to_bits(), center.to_bits());
    assert_eq!(ls.to_bits(), rs.to_bits());

    let expected_boost = 10.0 * 1.41_f64.log10(); // ~1.49219 LU
    assert!(
        ((ls - left) - expected_boost).abs() < 1e-9,
        "surround boost mismatch: got {}, expected {expected_boost}",
        ls - left
    );
}

#[test]
fn chunking_independence_1_vs_997_vs_full_bit_identical() {
    let sr = 48_000;
    let mut signal = Vec::new();
    signal.extend(gen_sine_interleaved(
        sr,
        2.0,
        997.0,
        &[db_to_amp(-28.0), db_to_amp(-26.0)],
    ));
    signal.extend(gen_sine_interleaved(
        sr,
        2.0,
        3_500.0,
        &[db_to_amp(-18.0), db_to_amp(-19.0)],
    ));

    let roles = [ChannelRole::Left, ChannelRole::Right];

    // Full buffer at once.
    let mut m_full = LoudnessMeter::new(sr, &roles).unwrap();
    m_full.push_interleaved(&signal).unwrap();
    let r_full = m_full.report();

    // 1-frame chunks (2 samples per call).
    let mut m_one = LoudnessMeter::new(sr, &roles).unwrap();
    for frame in signal.chunks(2) {
        m_one.push_interleaved(frame).unwrap();
    }
    let r_one = m_one.report();

    // 997-frame chunks (1994 samples per call).
    let mut m_997 = LoudnessMeter::new(sr, &roles).unwrap();
    for chunk in signal.chunks(997 * 2) {
        m_997.push_interleaved(chunk).unwrap();
    }
    let r_997 = m_997.report();

    assert_reports_bit_identical(r_full, r_one);
    assert_reports_bit_identical(r_full, r_997);
}

#[test]
fn sample_peak_dbfs_accuracy_positive_negative_and_overs() {
    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();

    // -6.0206 dBFS via negative peak -0.5.
    meter.push_interleaved(&[0.25, -0.5, 0.1, 0.0]).unwrap();
    let sp1 = meter.report().sample_peak_dbfs.unwrap();
    let expected_half = 20.0 * 0.5_f64.log10();
    assert!((sp1 - expected_half).abs() < 1e-6);

    // Floating-point overload (+6.0206 dBFS via amplitude 2.0).
    meter.push_interleaved(&[2.0, -0.1]).unwrap();
    let sp2 = meter.report().sample_peak_dbfs.unwrap();
    let expected_two = 20.0 * 2.0_f64.log10();
    assert!((sp2 - expected_two).abs() < 1e-6);
}

#[test]
fn true_peak_ge_sample_peak_and_detects_intersample_peaks() {
    // Classic inter-sample peak test: fs/4 sine at 45-degree phase has sample values
    // +-0.7071 (-3.0103 dBFS) while the bandlimited continuous peak is 1.0 (0.0 dBTP).
    let frames = 256;
    let mut stereo = Vec::with_capacity(frames * 2);
    for n in 0..frames {
        let s = (2.0 * PI * 0.25 * (n as f64) + PI / 4.0).sin() as f32;
        stereo.push(s);
        stereo.push(s);
    }

    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter.push_interleaved(&stereo).unwrap();
    let report = meter.report();

    let sp = report.sample_peak_dbfs.unwrap();
    let tp = report.true_peak_dbtp_approx.unwrap();
    assert!(
        (sp - (-3.0103)).abs() < 0.01,
        "expected sample peak ~-3.01 dBFS, got {sp}"
    );
    assert!(
        tp >= sp,
        "true peak ({tp}) must always be >= sample peak ({sp})"
    );
    assert!(
        tp > -0.1 && tp < 0.25,
        "expected inter-sample true peak near 0.0 dBTP, got {tp}"
    );

    // Also verify true_peak >= sample_peak for low-frequency 997 Hz sine.
    let sine = gen_sine_interleaved(48_000, 1.0, 997.0, &[0.5, 0.5]);
    let mut m2 = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    m2.push_interleaved(&sine).unwrap();
    let r2 = m2.report();
    assert!(r2.true_peak_dbtp_approx.unwrap() >= r2.sample_peak_dbfs.unwrap());
}

#[test]
fn true_peak_short_clip_and_report_is_non_mutating() {
    // Very short 8-frame inter-sample peak signal (shorter than the 12-tap FIR length).
    let short: Vec<f32> = (0..8)
        .map(|n| (2.0 * PI * 0.25 * (n as f64) + PI / 4.0).sin() as f32)
        .collect();

    let mut m_short = LoudnessMeter::new(48_000, &[ChannelRole::Center]).unwrap();
    m_short.push_interleaved(&short).unwrap();
    let r_short = m_short.report();
    assert!(r_short.true_peak_dbtp_approx.unwrap() > r_short.sample_peak_dbfs.unwrap() + 1.5);

    // Calling report() mid-stream must not mutate filter state for subsequent pushes.
    let part1 = gen_sine_interleaved(48_000, 1.5, 997.0, &[0.2, 0.2]);
    let part2 = gen_sine_interleaved(48_000, 2.0, 1_500.0, &[0.3, 0.3]);

    let mut m_mid = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    m_mid.push_interleaved(&part1).unwrap();
    let _mid_report = m_mid.report();
    m_mid.push_interleaved(&part2).unwrap();

    let mut m_ref = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    m_ref.push_interleaved(&part1).unwrap();
    m_ref.push_interleaved(&part2).unwrap();

    assert_reports_bit_identical(m_mid.report(), m_ref.report());
}

#[test]
fn momentary_and_short_term_window_durations() {
    let sr = 48_000;
    let amp = db_to_amp(-23.0);
    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();

    // 0.3 s (< 400 ms): no momentary or short-term blocks yet, but peaks exist.
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 0.3, 997.0, &[amp, amp]))
        .unwrap();
    let r1 = meter.report();
    assert_eq!(r1.momentary_max_lufs, None);
    assert_eq!(r1.integrated_lufs, None);
    assert_eq!(r1.short_term_max_lufs, None);
    assert_eq!(r1.loudness_range_lu, None);
    assert!(r1.sample_peak_dbfs.is_some());
    assert!(r1.true_peak_dbtp_approx.is_some());

    // Push +0.7 s -> 1.0 s total (>= 400 ms, < 3 s): momentary & integrated ready, short-term still None.
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 0.7, 997.0, &[amp, amp]))
        .unwrap();
    let r2 = meter.report();
    assert!(r2.momentary_max_lufs.is_some());
    assert!(r2.integrated_lufs.is_some());
    assert_eq!(r2.short_term_max_lufs, None);
    assert_eq!(r2.loudness_range_lu, None);

    // Push +2.2 s -> 3.2 s total (>= 3 s): all fields populated.
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 2.2, 997.0, &[amp, amp]))
        .unwrap();
    let r3 = meter.report();
    assert!(r3.momentary_max_lufs.is_some());
    assert!(r3.integrated_lufs.is_some());
    assert!(r3.short_term_max_lufs.is_some());
    assert!(r3.loudness_range_lu.is_some());
}

#[test]
fn momentary_overlap_captures_burst_above_short_term() {
    let sr = 48_000;
    let quiet = db_to_amp(-35.0);
    let burst = db_to_amp(-10.0);

    // 1.5 s quiet + 0.5 s loud burst + 2.0 s quiet (4.0 s total).
    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 1.5, 997.0, &[quiet, quiet]))
        .unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 0.5, 997.0, &[burst, burst]))
        .unwrap();
    meter
        .push_interleaved(&gen_sine_interleaved(sr, 2.0, 997.0, &[quiet, quiet]))
        .unwrap();

    let r = meter.report();
    let m_max = r.momentary_max_lufs.unwrap();
    let s_max = r.short_term_max_lufs.unwrap();

    // A full 400 ms window fits inside the 0.5 s burst -> momentary max ~ -10 LUFS.
    assert!(
        (m_max - (-10.0)).abs() <= 0.25,
        "momentary max should capture ~-10 LUFS burst, got {m_max}"
    );
    // In a 3 s short-term window, 0.5 s is 1/6 of the window -> ~10*log10(1/6) = -7.78 dB below burst (~-17.8 LUFS).
    assert!(
        m_max - s_max > 6.5,
        "momentary max ({m_max}) should be well above short-term max ({s_max})"
    );
}

#[test]
fn k_weighting_frequency_response_shelf_and_highpass() {
    let sr = 48_000;
    let amp = db_to_amp(-23.0);

    let measure_freq = |freq: f64| {
        let mut m = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
        m.push_interleaved(&gen_sine_interleaved(sr, 4.0, freq, &[amp, amp]))
            .unwrap();
        m.report().integrated_lufs.unwrap()
    };

    let lufs_30 = measure_freq(30.0);
    let lufs_997 = measure_freq(997.0);
    let lufs_5000 = measure_freq(5_000.0);

    // Stage 2 RLB high-pass attenuates 30 Hz strongly relative to 997 Hz.
    assert!(
        lufs_997 - lufs_30 > 2.5,
        "expected 30 Hz ({lufs_30}) attenuated by > 2.5 LU vs 997 Hz ({lufs_997})"
    );
    // Stage 1 high-shelf boosts 5 kHz by ~+3.3 LU relative to 997 Hz.
    assert!(
        lufs_5000 - lufs_997 > 2.8 && lufs_5000 - lufs_997 < 3.8,
        "expected 5 kHz ({lufs_5000}) boosted ~+3.3 LU vs 997 Hz ({lufs_997})"
    );
}

#[test]
fn validation_rejects_invalid_sample_rates() {
    for &bad_sr in &[0, 1, 7_999, 384_001, 1_000_000, u32::MAX] {
        assert_eq!(
            LoudnessMeter::new(bad_sr, &[ChannelRole::Left]).unwrap_err(),
            LoudnessError::UnsupportedSampleRate(bad_sr)
        );
        assert_eq!(
            k_weighting_coeffs(bad_sr).unwrap_err(),
            LoudnessError::UnsupportedSampleRate(bad_sr)
        );
    }

    assert!(LoudnessMeter::new(MIN_SAMPLE_RATE, &[ChannelRole::Left]).is_ok());
    assert!(LoudnessMeter::new(MAX_SAMPLE_RATE, &[ChannelRole::Left]).is_ok());
}

#[test]
fn validation_rejects_empty_channels() {
    assert_eq!(
        LoudnessMeter::new(48_000, &[]).unwrap_err(),
        LoudnessError::EmptyChannels
    );
}

#[test]
fn validation_rejects_misaligned_interleaved_length_atomically() {
    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    // Empty slice is a valid 0-frame push.
    assert!(meter.push_interleaved(&[]).is_ok());
    assert_eq!(meter.frames_processed(), 0);

    // Push valid frame first.
    meter.push_interleaved(&[0.25, -0.25]).unwrap();
    let before = meter.report();
    assert_eq!(meter.frames_processed(), 1);

    // Misaligned length (3 samples for 2 channels) fails closed without mutating state.
    assert_eq!(
        meter.push_interleaved(&[0.9, 0.9, 0.9]).unwrap_err(),
        LoudnessError::InvalidInterleavedLength {
            len: 3,
            channels: 2
        }
    );
    assert_eq!(meter.frames_processed(), 1);
    assert_reports_bit_identical(before, meter.report());
}

#[test]
fn validation_rejects_non_finite_samples_atomically() {
    let mut meter = LoudnessMeter::new(48_000, &[ChannelRole::Left, ChannelRole::Right]).unwrap();
    meter.push_interleaved(&[0.1, -0.1]).unwrap();
    let before = meter.report();

    for &bad in &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // Bad sample is placed after valid samples to confirm atomic rejection.
        let buf = [0.9_f32, 0.9_f32, 0.8_f32, bad];
        assert_eq!(
            meter.push_interleaved(&buf).unwrap_err(),
            LoudnessError::NonFiniteSample { index: 3 }
        );
        assert_eq!(meter.frames_processed(), 1);
        assert_reports_bit_identical(before, meter.report());
    }
}

#[test]
fn reset_restores_clean_state_for_reuse() {
    let sr = 48_000;
    let signal = gen_sine_interleaved(sr, 4.0, 997.0, &[db_to_amp(-23.0), db_to_amp(-23.0)]);
    let mut meter = LoudnessMeter::new(sr, &[ChannelRole::Left, ChannelRole::Right]).unwrap();

    meter.push_interleaved(&signal).unwrap();
    let first = meter.report();
    assert!(first.integrated_lufs.is_some());
    assert_eq!(meter.frames_processed(), 48_000 * 4);

    meter.reset();
    assert_eq!(meter.frames_processed(), 0);
    let cleared = meter.report();
    assert_eq!(cleared.integrated_lufs, None);
    assert_eq!(cleared.momentary_max_lufs, None);
    assert_eq!(cleared.short_term_max_lufs, None);
    assert_eq!(cleared.loudness_range_lu, None);
    assert_eq!(cleared.true_peak_dbtp_approx, None);
    assert_eq!(cleared.sample_peak_dbfs, None);

    meter.push_interleaved(&signal).unwrap();
    assert_reports_bit_identical(first, meter.report());
}
