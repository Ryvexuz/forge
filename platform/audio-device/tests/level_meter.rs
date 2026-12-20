use std::f64::consts::{FRAC_1_SQRT_2, PI};

use audio_device::level_meter::{
    BlockLevel, BlockMeter, LevelError, amplitude_to_dbfs, crest_factor_db, dbfs_to_amplitude,
    dc_offset, peak, rms,
};

fn generate_sine(len: usize, cycles: usize, amplitude: f64, bias: f64) -> Vec<f32> {
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let phase = 2.0 * PI * (cycles as f64) * (i as f64) / (len as f64);
        out.push((amplitude * phase.sin() + bias) as f32);
    }
    out
}

#[test]
fn full_scale_sine_rms_and_crest() {
    // 4800 samples = 100 exact cycles (e.g. 1 kHz at 48 kHz), sampling peak exactly at phase pi/2.
    let samples = generate_sine(4800, 100, 1.0, 0.0);

    let r = rms(&samples).expect("rms should succeed");
    assert!(
        (r - FRAC_1_SQRT_2).abs() < 1e-6,
        "expected RMS ≈ 1/sqrt(2) ({FRAC_1_SQRT_2}), got {r}"
    );

    let p = peak(&samples).expect("peak should succeed");
    assert!((p - 1.0).abs() < 1e-6, "expected peak ≈ 1.0, got {p}");

    let crest = crest_factor_db(&samples).expect("crest_factor_db should succeed");
    let expected_crest = 20.0 * 2.0_f64.sqrt().log10(); // 3.010299956639812 dB
    assert!(
        (crest - 3.0103).abs() < 1e-4,
        "expected crest ≈ 3.0103 dB, got {crest}"
    );
    assert!(
        (crest - expected_crest).abs() < 1e-5,
        "expected crest ≈ {expected_crest} dB, got {crest}"
    );
}

#[test]
fn square_wave_crest_is_zero_db() {
    let full_scale: Vec<f32> = (0..1024)
        .map(|i| if (i / 16) % 2 == 0 { 1.0 } else { -1.0 })
        .collect();
    let crest = crest_factor_db(&full_scale).expect("crest should succeed");
    assert_eq!(crest, 0.0);
    assert_eq!(peak(&full_scale).unwrap(), 1.0);
    assert_eq!(rms(&full_scale).unwrap(), 1.0);

    // Non-dyadic amplitude still produces 0 dB crest without negative rounding drift.
    let scaled: Vec<f32> = (0..1000)
        .map(|i| if i % 2 == 0 { 0.35_f32 } else { -0.35_f32 })
        .collect();
    let scaled_crest = crest_factor_db(&scaled).expect("scaled crest should succeed");
    assert!(
        (0.0..1e-12).contains(&scaled_crest),
        "expected 0 dB crest, got {scaled_crest}"
    );
}

#[test]
fn dc_signal_rms_and_dc_offset_exact() {
    for &dc in &[0.5_f32, -0.25_f32, -0.75_f32, 1.0_f32] {
        let samples = vec![dc; 512];
        let r = rms(&samples).expect("rms should succeed");
        let mean = dc_offset(&samples).expect("dc_offset should succeed");
        assert_eq!(
            r,
            f64::from(dc).abs(),
            "expected exact RMS = |dc| for dc={dc}"
        );
        assert_eq!(
            mean,
            f64::from(dc),
            "expected exact dc_offset = dc for dc={dc}"
        );
    }
}

#[test]
fn peak_picks_negative_extremes_by_magnitude() {
    let samples = [0.25_f32, -0.95_f32, 0.7_f32, -0.4_f32];
    assert_eq!(peak(&samples), Ok(0.95_f32));

    let all_negative = [-0.1_f32, -0.6_f32, -0.3_f32];
    assert_eq!(peak(&all_negative), Ok(0.6_f32));

    let neg_zeros = [-0.0_f32, -0.0_f32];
    let p = peak(&neg_zeros).expect("peak of -0.0 should succeed");
    assert_eq!(p, 0.0_f32);
    assert!(p.is_sign_positive());
}

#[test]
fn amplitude_one_is_zero_dbfs() {
    assert_eq!(amplitude_to_dbfs(1.0), Ok(0.0));
    assert_eq!(amplitude_to_dbfs(-1.0), Ok(0.0));
}

#[test]
fn amplitude_half_is_minus_six_point_zero_two_db() {
    let db = amplitude_to_dbfs(0.5).expect("0.5 should convert");
    assert!(
        (db - (-6.020599913279624)).abs() < 1e-12,
        "unexpected dBFS for 0.5: {db}"
    );
    assert!((db - (-6.0206)).abs() < 1e-4);

    let db_neg = amplitude_to_dbfs(-0.5).expect("-0.5 should convert");
    assert_eq!(db_neg, db);
}

#[test]
fn round_trip_dbfs_and_amplitude_sweep() {
    for step in -120..=24 {
        let db = step as f64;
        let amp = dbfs_to_amplitude(db).expect("finite dB should convert");
        assert!(amp > 0.0 && amp.is_finite());
        let back_db = amplitude_to_dbfs(amp).expect("positive amplitude should convert");
        assert!(
            (back_db - db).abs() < 1e-11,
            "dB round-trip mismatch at {db} dB: amp={amp}, back={back_db}"
        );
    }

    let amplitudes = [
        1e-6,
        1e-4,
        0.001,
        0.05,
        0.125,
        0.25,
        0.5,
        FRAC_1_SQRT_2,
        1.0,
        2.0,
        10.0,
    ];
    for &a in &amplitudes {
        let db = amplitude_to_dbfs(a).expect("amplitude should convert");
        let back_a = dbfs_to_amplitude(db).expect("dBFS should convert");
        assert!(
            (back_a - a).abs() <= a * 1e-12,
            "amplitude round-trip mismatch at {a}: db={db}, back={back_a}"
        );
    }
}

#[test]
fn zero_amplitude_returns_neg_infinity() {
    assert_eq!(amplitude_to_dbfs(0.0), Ok(f64::NEG_INFINITY));
    assert_eq!(amplitude_to_dbfs(-0.0), Ok(f64::NEG_INFINITY));
}

#[test]
fn neg_infinity_dbfs_returns_zero_amplitude() {
    let amp = dbfs_to_amplitude(f64::NEG_INFINITY).expect("-inf dB should map to 0");
    assert_eq!(amp, 0.0);
    assert!(amp.is_sign_positive());
}

#[test]
fn non_finite_rejected_in_both_conversions() {
    assert_eq!(
        amplitude_to_dbfs(f64::NAN),
        Err(LevelError::NonFinite { index: 0 })
    );
    assert_eq!(
        amplitude_to_dbfs(f64::INFINITY),
        Err(LevelError::NonFinite { index: 0 })
    );
    assert_eq!(
        amplitude_to_dbfs(f64::NEG_INFINITY),
        Err(LevelError::NonFinite { index: 0 })
    );

    assert_eq!(
        dbfs_to_amplitude(f64::NAN),
        Err(LevelError::NonFinite { index: 0 })
    );
    assert_eq!(
        dbfs_to_amplitude(f64::INFINITY),
        Err(LevelError::NonFinite { index: 0 })
    );
    // Overflowing positive dB is also rejected fail-closed instead of returning +Inf.
    assert_eq!(
        dbfs_to_amplitude(10_000.0),
        Err(LevelError::NonFinite { index: 0 })
    );
}

#[test]
fn empty_slice_returns_empty_for_every_function() {
    let empty: &[f32] = &[];
    assert_eq!(peak(empty), Err(LevelError::Empty));
    assert_eq!(rms(empty), Err(LevelError::Empty));
    assert_eq!(crest_factor_db(empty), Err(LevelError::Empty));
    assert_eq!(dc_offset(empty), Err(LevelError::Empty));

    let meter = BlockMeter::new(4).expect("valid block_len");
    assert_eq!(meter.measure(empty), Err(LevelError::Empty));
}

#[test]
fn nan_sample_reports_first_offending_index() {
    // Two non-finite samples: first is NaN at index 5, second is +Inf at index 8.
    let samples = [
        0.1,
        0.2,
        0.3,
        0.4,
        0.5,
        f32::NAN,
        0.6,
        0.7,
        f32::INFINITY,
        0.8,
    ];
    let expected = LevelError::NonFinite { index: 5 };

    assert_eq!(peak(&samples), Err(expected));
    assert_eq!(rms(&samples), Err(expected));
    assert_eq!(crest_factor_db(&samples), Err(expected));
    assert_eq!(dc_offset(&samples), Err(expected));

    // Index 5 lies in the second block when block_len = 4; must report global index 5.
    let meter = BlockMeter::new(4).expect("valid block_len");
    assert_eq!(meter.measure(&samples), Err(expected));
}

#[test]
fn inf_sample_reports_first_offending_index() {
    let pos_inf = [0.0, 0.5, -0.5, f32::INFINITY, f32::NAN];
    let expected_pos = LevelError::NonFinite { index: 3 };
    assert_eq!(peak(&pos_inf), Err(expected_pos));
    assert_eq!(rms(&pos_inf), Err(expected_pos));
    assert_eq!(crest_factor_db(&pos_inf), Err(expected_pos));
    assert_eq!(dc_offset(&pos_inf), Err(expected_pos));
    assert_eq!(
        BlockMeter::new(2).unwrap().measure(&pos_inf),
        Err(expected_pos)
    );

    let neg_inf = [0.25, f32::NEG_INFINITY, 0.75];
    let expected_neg = LevelError::NonFinite { index: 1 };
    assert_eq!(peak(&neg_inf), Err(expected_neg));
    assert_eq!(rms(&neg_inf), Err(expected_neg));
    assert_eq!(crest_factor_db(&neg_inf), Err(expected_neg));
    assert_eq!(dc_offset(&neg_inf), Err(expected_neg));
    assert_eq!(
        BlockMeter::new(2).unwrap().measure(&neg_inf),
        Err(expected_neg)
    );
}

#[test]
fn silent_crest_returns_silent() {
    let silence = [0.0_f32, -0.0_f32, 0.0_f32, -0.0_f32];
    assert_eq!(crest_factor_db(&silence), Err(LevelError::Silent));
    assert_eq!(peak(&silence), Ok(0.0_f32));
    assert_eq!(rms(&silence), Ok(0.0_f64));
    assert_eq!(dc_offset(&silence), Ok(0.0_f64));

    let blocks = BlockMeter::new(2).unwrap().measure(&silence).unwrap();
    assert_eq!(
        blocks,
        vec![
            BlockLevel {
                start: 0,
                len: 2,
                peak: 0.0,
                rms: 0.0,
            },
            BlockLevel {
                start: 2,
                len: 2,
                peak: 0.0,
                rms: 0.0,
            },
        ]
    );
}

#[test]
fn block_meter_exact_division() {
    let samples: Vec<f32> = (0..16).map(|i| (i as f32) * 0.05).collect();
    let meter = BlockMeter::new(4).expect("valid block_len");
    assert_eq!(meter.block_len(), 4);

    let blocks = meter.measure(&samples).expect("measure should succeed");
    assert_eq!(blocks.len(), 4);
    for (i, block) in blocks.iter().enumerate() {
        assert_eq!(block.start, i * 4);
        assert_eq!(block.len, 4);
    }
}

#[test]
fn block_meter_partial_final_block() {
    let samples: Vec<f32> = (0..10).map(|i| ((i as f32) - 4.5) * 0.1).collect();
    let meter = BlockMeter::new(4).expect("valid block_len");

    let blocks = meter.measure(&samples).expect("measure should succeed");
    assert_eq!(blocks.len(), 3);
    assert_eq!((blocks[0].start, blocks[0].len), (0, 4));
    assert_eq!((blocks[1].start, blocks[1].len), (4, 4));
    assert_eq!((blocks[2].start, blocks[2].len), (8, 2));
}

#[test]
fn block_meter_zero_block_len_rejected() {
    assert_eq!(BlockMeter::new(0), Err(LevelError::ZeroBlock));
}

#[test]
fn block_meter_block_len_greater_than_samples_gives_one_block() {
    let samples = [0.2_f32, -0.8_f32, 0.4_f32, 0.1_f32, -0.3_f32];
    let meter = BlockMeter::new(64).expect("valid block_len");

    let blocks = meter.measure(&samples).expect("measure should succeed");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].start, 0);
    assert_eq!(blocks[0].len, samples.len());
    assert_eq!(blocks[0].peak, peak(&samples).unwrap());
    assert_eq!(blocks[0].rms, rms(&samples).unwrap());
}

#[test]
fn block_meter_matches_whole_slice_functions_per_block() {
    // 137 samples with block_len 32 -> 4 full blocks + 1 partial block of 9 samples.
    let mut samples = Vec::with_capacity(137);
    for i in 0..137 {
        let t = i as f64 / 48_000.0;
        let val = 0.6 * (2.0 * PI * 440.0 * t).sin() + 0.35 * (2.0 * PI * 1760.0 * t).sin();
        samples.push(val as f32);
    }

    let meter = BlockMeter::new(32).expect("valid block_len");
    let blocks = meter.measure(&samples).expect("measure should succeed");
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks.last().unwrap().len, 9);

    let mut covered = 0usize;
    for block in &blocks {
        assert_eq!(block.start, covered);
        let slice = &samples[block.start..block.start + block.len];
        let expected_peak = peak(slice).expect("slice peak");
        let expected_rms = rms(slice).expect("slice rms");
        assert_eq!(block.peak.to_bits(), expected_peak.to_bits());
        assert_eq!(block.rms.to_bits(), expected_rms.to_bits());
        covered += block.len;
    }
    assert_eq!(covered, samples.len());
}

#[test]
fn deterministic_repeated_evaluation() {
    let mut samples = Vec::with_capacity(2048);
    for i in 0..2048 {
        let t = i as f64 / 44_100.0;
        let v = 0.5 * (2.0 * PI * 331.0 * t).sin() - 0.25 * (2.0 * PI * 1103.0 * t).sin() + 0.07;
        samples.push(v as f32);
    }

    let meter = BlockMeter::new(192).expect("valid block_len");

    let ref_peak = peak(&samples).unwrap().to_bits();
    let ref_rms = rms(&samples).unwrap().to_bits();
    let ref_crest = crest_factor_db(&samples).unwrap().to_bits();
    let ref_dc = dc_offset(&samples).unwrap().to_bits();
    let ref_blocks = meter.measure(&samples).unwrap();

    for _ in 0..10 {
        assert_eq!(peak(&samples).unwrap().to_bits(), ref_peak);
        assert_eq!(rms(&samples).unwrap().to_bits(), ref_rms);
        assert_eq!(crest_factor_db(&samples).unwrap().to_bits(), ref_crest);
        assert_eq!(dc_offset(&samples).unwrap().to_bits(), ref_dc);

        let blocks = meter.measure(&samples).unwrap();
        assert_eq!(blocks.len(), ref_blocks.len());
        for (a, b) in blocks.iter().zip(ref_blocks.iter()) {
            assert_eq!(a.start, b.start);
            assert_eq!(a.len, b.len);
            assert_eq!(a.peak.to_bits(), b.peak.to_bits());
            assert_eq!(a.rms.to_bits(), b.rms.to_bits());
        }
    }
}

#[test]
fn single_sample_metrics() {
    let neg = [-0.625_f32];
    assert_eq!(peak(&neg), Ok(0.625_f32));
    assert_eq!(rms(&neg), Ok(0.625_f64));
    assert_eq!(dc_offset(&neg), Ok(-0.625_f64));
    assert_eq!(crest_factor_db(&neg), Ok(0.0_f64));

    let zero = [0.0_f32];
    assert_eq!(peak(&zero), Ok(0.0_f32));
    assert_eq!(rms(&zero), Ok(0.0_f64));
    assert_eq!(dc_offset(&zero), Ok(0.0_f64));
    assert_eq!(crest_factor_db(&zero), Err(LevelError::Silent));
}

#[test]
fn block_meter_block_len_one() {
    let samples = [0.25_f32, -0.5_f32, 0.0_f32, 0.75_f32];
    let blocks = BlockMeter::new(1).unwrap().measure(&samples).unwrap();
    assert_eq!(blocks.len(), samples.len());
    for (i, (block, &s)) in blocks.iter().zip(samples.iter()).enumerate() {
        assert_eq!(block.start, i);
        assert_eq!(block.len, 1);
        assert_eq!(block.peak, s.abs());
        assert_eq!(block.rms, f64::from(s).abs());
    }
}

#[test]
fn crest_factor_unit_impulse() {
    // Unit impulse of length 100: peak = 1.0, rms = 1/10 = 0.1, crest = 20 dB.
    let mut impulse = vec![0.0_f32; 100];
    impulse[37] = -1.0_f32;

    assert_eq!(peak(&impulse), Ok(1.0_f32));
    assert!((rms(&impulse).unwrap() - 0.1).abs() < 1e-12);
    assert!((crest_factor_db(&impulse).unwrap() - 20.0).abs() < 1e-12);
}

#[test]
fn dc_offset_on_biased_sine_recovers_bias() {
    let bias = 0.25;
    let amp = 0.5;
    let samples = generate_sine(4800, 100, amp, bias);

    let dc = dc_offset(&samples).expect("dc_offset should succeed");
    assert!(
        (dc - bias).abs() < 1e-6,
        "expected dc_offset ≈ {bias}, got {dc}"
    );

    // Total RMS^2 = AC_RMS^2 + DC^2 = (amp / sqrt(2))^2 + bias^2.
    let expected_rms = (0.5 * amp * amp + bias * bias).sqrt();
    let r = rms(&samples).expect("rms should succeed");
    assert!(
        (r - expected_rms).abs() < 1e-6,
        "expected rms ≈ {expected_rms}, got {r}"
    );
}

#[test]
fn level_error_display_and_std_error() {
    let errors = [
        LevelError::Empty,
        LevelError::NonFinite { index: 42 },
        LevelError::ZeroBlock,
        LevelError::Silent,
    ];
    for err in errors {
        let dyn_err: &dyn std::error::Error = &err;
        let msg = dyn_err.to_string();
        assert!(!msg.is_empty());
    }
    assert!(
        LevelError::NonFinite { index: 42 }
            .to_string()
            .contains("42")
    );
}
