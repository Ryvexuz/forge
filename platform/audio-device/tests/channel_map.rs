use audio_device::channel_map::{
    ChannelLayout, ChannelMapError, MixOptions, Speaker, apply, build_matrix, remap,
};

const TOL: f32 = 1e-6;
const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn assert_approx(actual: f32, expected: f32, tol: f32, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

#[test]
fn preset_channel_counts_match_spec() {
    assert_eq!(ChannelLayout::mono().channels(), 1);
    assert_eq!(ChannelLayout::stereo().channels(), 2);
    assert_eq!(ChannelLayout::quad().channels(), 4);
    assert_eq!(ChannelLayout::surround_5_1().channels(), 6);
    assert_eq!(ChannelLayout::surround_7_1().channels(), 8);
}

#[test]
fn duplicate_speaker_is_rejected() {
    let err = ChannelLayout::new(vec![Speaker::FL, Speaker::FR, Speaker::FL]).unwrap_err();
    assert_eq!(err, ChannelMapError::DuplicateSpeaker);
}

#[test]
fn empty_layout_is_rejected() {
    let err = ChannelLayout::new(Vec::new()).unwrap_err();
    assert_eq!(err, ChannelMapError::Empty);
}

#[test]
fn stereo_to_stereo_is_identity_matrix() {
    let stereo = ChannelLayout::stereo();
    let m = build_matrix(&stereo, &stereo, MixOptions::default()).unwrap();
    assert_eq!(m.in_channels, 2);
    assert_eq!(m.out_channels, 2);
    assert_approx(m.coeffs[0], 1.0, TOL, "FL->FL");
    assert_approx(m.coeffs[1], 0.0, TOL, "FR->FL");
    assert_approx(m.coeffs[2], 0.0, TOL, "FL->FR");
    assert_approx(m.coeffs[3], 1.0, TOL, "FR->FR");
}

#[test]
fn mono_to_stereo_uses_inv_sqrt_2_per_side() {
    let m = build_matrix(
        &ChannelLayout::mono(),
        &ChannelLayout::stereo(),
        MixOptions::default(),
    )
    .unwrap();
    assert_eq!(m.in_channels, 1);
    assert_eq!(m.out_channels, 2);
    assert_approx(m.coeffs[0], INV_SQRT_2, TOL, "mono->FL");
    assert_approx(m.coeffs[1], INV_SQRT_2, TOL, "mono->FR");
}

#[test]
fn stereo_to_mono_uses_half_per_channel() {
    let m = build_matrix(
        &ChannelLayout::stereo(),
        &ChannelLayout::mono(),
        MixOptions::default(),
    )
    .unwrap();
    assert_eq!(m.in_channels, 2);
    assert_eq!(m.out_channels, 1);
    assert_approx(m.coeffs[0], 0.5, TOL, "FL->mono");
    assert_approx(m.coeffs[1], 0.5, TOL, "FR->mono");
}

#[test]
fn surround_5_1_to_stereo_fc_coeff_is_inv_sqrt_2_unnormalized() {
    let opts = MixOptions {
        normalize: false,
        ..MixOptions::default()
    };
    let from = ChannelLayout::surround_5_1();
    let to = ChannelLayout::stereo();
    let fc_idx = from.index_of(Speaker::FC).unwrap();
    let m = build_matrix(&from, &to, opts).unwrap();

    assert_approx(m.coeffs[fc_idx], INV_SQRT_2, TOL, "FC->FL");
    assert_approx(m.coeffs[m.in_channels + fc_idx], INV_SQRT_2, TOL, "FC->FR");
}

#[test]
fn surround_5_1_to_stereo_lfe_coeff_is_zero_by_default() {
    let from = ChannelLayout::surround_5_1();
    let to = ChannelLayout::stereo();
    let lfe_idx = from.index_of(Speaker::LFE).unwrap();
    let m = build_matrix(&from, &to, MixOptions::default()).unwrap();

    assert_approx(m.coeffs[lfe_idx], 0.0, TOL, "LFE->FL");
    assert_approx(m.coeffs[m.in_channels + lfe_idx], 0.0, TOL, "LFE->FR");
}

#[test]
fn normalize_keeps_row_absolute_sums_at_most_one() {
    let opts = MixOptions {
        lfe_gain: 0.5,
        normalize: true,
        ..MixOptions::default()
    };
    let m = build_matrix(
        &ChannelLayout::surround_7_1(),
        &ChannelLayout::stereo(),
        opts,
    )
    .unwrap();
    for (r, row) in m.coeffs.chunks_exact(m.in_channels).enumerate() {
        let abs_sum: f64 = row.iter().map(|&c| f64::from(c).abs()).sum();
        assert!(
            abs_sum <= 1.0 + 1e-6,
            "row {r} abs sum {abs_sum} exceeded 1.0"
        );
    }
}

#[test]
fn normalize_off_leaves_raw_coefficients() {
    let opts = MixOptions {
        center_gain: 0.8,
        surround_gain: 0.6,
        lfe_gain: 0.2,
        normalize: false,
    };
    let from = ChannelLayout::surround_5_1();
    let to = ChannelLayout::stereo();
    let m = build_matrix(&from, &to, opts).unwrap();

    // FL row: FL=1.0, FR=0.0, FC=0.8, LFE=0.2, BL=0.6, BR=0.0
    let expected_fl = [1.0, 0.0, 0.8, 0.2, 0.6, 0.0];
    let expected_fr = [0.0, 1.0, 0.8, 0.2, 0.0, 0.6];
    for (i, &exp) in expected_fl.iter().enumerate() {
        assert_approx(m.coeffs[i], exp, TOL, "raw FL row");
    }
    for (i, &exp) in expected_fr.iter().enumerate() {
        assert_approx(m.coeffs[m.in_channels + i], exp, TOL, "raw FR row");
    }
}

#[test]
fn apply_known_5_1_frame_produces_expected_stereo() {
    let from = ChannelLayout::surround_5_1();
    let to = ChannelLayout::stereo();
    let opts = MixOptions {
        normalize: false,
        ..MixOptions::default()
    };
    let m = build_matrix(&from, &to, opts).unwrap();

    // FL, FR, FC, LFE, BL, BR
    let input = [1.0_f32, 0.5, 0.25, 0.9, 0.4, 0.2];
    let mut output = [0.0_f32; 2];
    let frames = apply(&m, &input, &mut output).unwrap();
    assert_eq!(frames, 1);

    let expected_l = 1.0 + 0.25 * INV_SQRT_2 + 0.4 * INV_SQRT_2;
    let expected_r = 0.5 + 0.25 * INV_SQRT_2 + 0.2 * INV_SQRT_2;
    assert_approx(output[0], expected_l, TOL, "stereo L");
    assert_approx(output[1], expected_r, TOL, "stereo R");
}

#[test]
fn apply_returns_frame_count() {
    let m = build_matrix(
        &ChannelLayout::stereo(),
        &ChannelLayout::mono(),
        MixOptions::default(),
    )
    .unwrap();
    let input = [0.2_f32, 0.4, 0.6, 0.8, -0.5, 0.5];
    let mut output = [0.0_f32; 3];
    let frames = apply(&m, &input, &mut output).unwrap();
    assert_eq!(frames, 3);
    assert_approx(output[0], 0.3, TOL, "frame 0");
    assert_approx(output[1], 0.7, TOL, "frame 1");
    assert_approx(output[2], 0.0, TOL, "frame 2");
}

#[test]
fn apply_rejects_misaligned_input_length() {
    let m = build_matrix(
        &ChannelLayout::stereo(),
        &ChannelLayout::mono(),
        MixOptions::default(),
    )
    .unwrap();
    let input = [0.1_f32, 0.2, 0.3];
    let mut output = [0.0_f32; 1];
    assert_eq!(
        apply(&m, &input, &mut output).unwrap_err(),
        ChannelMapError::InvalidLayout
    );
}

#[test]
fn apply_rejects_wrong_output_length() {
    let m = build_matrix(
        &ChannelLayout::stereo(),
        &ChannelLayout::mono(),
        MixOptions::default(),
    )
    .unwrap();
    let input = [0.1_f32, 0.2, 0.3, 0.4];
    let mut output = [0.0_f32; 3];
    assert_eq!(
        apply(&m, &input, &mut output).unwrap_err(),
        ChannelMapError::InvalidLayout
    );
}

#[test]
fn apply_rejects_nan_sample() {
    let m = build_matrix(
        &ChannelLayout::stereo(),
        &ChannelLayout::stereo(),
        MixOptions::default(),
    )
    .unwrap();
    let input = [0.5_f32, f32::NAN];
    let mut output = [9.0_f32, 9.0];
    assert_eq!(
        apply(&m, &input, &mut output).unwrap_err(),
        ChannelMapError::NonFinite
    );
    // Output must remain untouched on validation failure.
    assert_approx(output[0], 9.0, TOL, "output untouched L");
    assert_approx(output[1], 9.0, TOL, "output untouched R");
}

#[test]
fn negative_gain_is_rejected() {
    let opts = MixOptions {
        center_gain: -0.1,
        ..MixOptions::default()
    };
    let err = build_matrix(
        &ChannelLayout::surround_5_1(),
        &ChannelLayout::stereo(),
        opts,
    )
    .unwrap_err();
    assert_eq!(err, ChannelMapError::InvalidGain);
}

#[test]
fn gain_five_is_rejected() {
    let opts = MixOptions {
        surround_gain: 5.0,
        ..MixOptions::default()
    };
    let err = build_matrix(
        &ChannelLayout::surround_5_1(),
        &ChannelLayout::stereo(),
        opts,
    )
    .unwrap_err();
    assert_eq!(err, ChannelMapError::InvalidGain);
}

#[test]
fn remap_reorders_fl_and_fr() {
    let from = ChannelLayout::stereo();
    let to = ChannelLayout::new(vec![Speaker::FR, Speaker::FL]).unwrap();
    let input = [0.25_f32, 0.75, -0.5, 0.125];
    let remapped = remap(&input, &from, &to).unwrap();
    assert_eq!(remapped, vec![0.75, 0.25, 0.125, -0.5]);
}

#[test]
fn remap_rejects_mismatched_speaker_sets() {
    let err = remap(
        &[0.1_f32, 0.2],
        &ChannelLayout::stereo(),
        &ChannelLayout::new(vec![Speaker::FL, Speaker::FC]).unwrap(),
    )
    .unwrap_err();
    assert_eq!(err, ChannelMapError::LayoutMismatch);
}

#[test]
fn surround_7_1_to_5_1_folds_side_into_back() {
    let from = ChannelLayout::surround_7_1();
    let to = ChannelLayout::surround_5_1();
    let opts = MixOptions {
        normalize: false,
        ..MixOptions::default()
    };
    let m = build_matrix(&from, &to, opts).unwrap();

    let sl_idx = from.index_of(Speaker::SL).unwrap();
    let sr_idx = from.index_of(Speaker::SR).unwrap();
    let bl_idx = from.index_of(Speaker::BL).unwrap();
    let br_idx = from.index_of(Speaker::BR).unwrap();
    let out_bl = to.index_of(Speaker::BL).unwrap();
    let out_br = to.index_of(Speaker::BR).unwrap();

    assert_approx(
        m.coeffs[out_bl * m.in_channels + bl_idx],
        1.0,
        TOL,
        "BL->BL",
    );
    assert_approx(
        m.coeffs[out_bl * m.in_channels + sl_idx],
        INV_SQRT_2,
        TOL,
        "SL->BL",
    );
    assert_approx(
        m.coeffs[out_bl * m.in_channels + sr_idx],
        0.0,
        TOL,
        "SR->BL",
    );
    assert_approx(
        m.coeffs[out_br * m.in_channels + br_idx],
        1.0,
        TOL,
        "BR->BR",
    );
    assert_approx(
        m.coeffs[out_br * m.in_channels + sr_idx],
        INV_SQRT_2,
        TOL,
        "SR->BR",
    );
    assert_approx(
        m.coeffs[out_br * m.in_channels + sl_idx],
        0.0,
        TOL,
        "SL->BR",
    );
}

#[test]
fn matrix_construction_is_deterministic() {
    let a = build_matrix(
        &ChannelLayout::surround_7_1(),
        &ChannelLayout::stereo(),
        MixOptions::default(),
    )
    .unwrap();
    let b = build_matrix(
        &ChannelLayout::surround_7_1(),
        &ChannelLayout::stereo(),
        MixOptions::default(),
    )
    .unwrap();
    assert_eq!(a.out_channels, b.out_channels);
    assert_eq!(a.in_channels, b.in_channels);
    assert_eq!(a.coeffs.len(), b.coeffs.len());
    for (i, (&x, &y)) in a.coeffs.iter().zip(b.coeffs.iter()).enumerate() {
        assert_eq!(x.to_bits(), y.to_bits(), "coeff {i} differed bitwise");
    }
}

#[test]
fn silence_in_gives_silence_out() {
    let m = build_matrix(
        &ChannelLayout::surround_7_1(),
        &ChannelLayout::stereo(),
        MixOptions::default(),
    )
    .unwrap();
    let input = [0.0_f32; 24];
    let mut output = [1.0_f32; 6];
    let frames = apply(&m, &input, &mut output).unwrap();
    assert_eq!(frames, 3);
    for (i, &s) in output.iter().enumerate() {
        assert_approx(s, 0.0, TOL, &format!("silence out[{i}]"));
    }
}

#[test]
fn stereo_to_5_1_upmix_routes_only_to_fl_and_fr() {
    let from = ChannelLayout::stereo();
    let to = ChannelLayout::surround_5_1();
    let m = build_matrix(&from, &to, MixOptions::default()).unwrap();

    let input = [0.7_f32, -0.3];
    let mut output = [0.0_f32; 6];
    let frames = apply(&m, &input, &mut output).unwrap();
    assert_eq!(frames, 1);

    assert_approx(output[to.index_of(Speaker::FL).unwrap()], 0.7, TOL, "FL");
    assert_approx(output[to.index_of(Speaker::FR).unwrap()], -0.3, TOL, "FR");
    assert_approx(output[to.index_of(Speaker::FC).unwrap()], 0.0, TOL, "FC");
    assert_approx(output[to.index_of(Speaker::LFE).unwrap()], 0.0, TOL, "LFE");
    assert_approx(output[to.index_of(Speaker::BL).unwrap()], 0.0, TOL, "BL");
    assert_approx(output[to.index_of(Speaker::BR).unwrap()], 0.0, TOL, "BR");
}

#[test]
fn non_finite_and_boundary_gains_are_validated() {
    let from = ChannelLayout::surround_5_1();
    let to = ChannelLayout::stereo();

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let opts = MixOptions {
            lfe_gain: bad,
            ..MixOptions::default()
        };
        assert_eq!(
            build_matrix(&from, &to, opts).unwrap_err(),
            ChannelMapError::InvalidGain
        );
    }

    let ok_bounds = MixOptions {
        center_gain: 0.0,
        surround_gain: 4.0,
        lfe_gain: 0.0,
        normalize: false,
    };
    let m = build_matrix(&from, &to, ok_bounds).unwrap();
    assert_approx(
        m.coeffs[from.index_of(Speaker::BL).unwrap()],
        4.0,
        TOL,
        "BL=4",
    );
}

#[test]
fn speaker_ordinals_are_fixed_and_distinct() {
    let all = [
        Speaker::FL,
        Speaker::FR,
        Speaker::FC,
        Speaker::LFE,
        Speaker::BL,
        Speaker::BR,
        Speaker::SL,
        Speaker::SR,
    ];
    for (idx, &speaker) in all.iter().enumerate() {
        assert_eq!(speaker.ordinal(), idx);
    }
}

#[test]
fn remap_rejects_infinite_and_misaligned_inputs() {
    let from = ChannelLayout::stereo();
    let to = ChannelLayout::new(vec![Speaker::FR, Speaker::FL]).unwrap();

    assert_eq!(
        remap(&[f32::INFINITY, 0.0], &from, &to).unwrap_err(),
        ChannelMapError::NonFinite
    );
    assert_eq!(
        remap(&[0.0, 1.0, 2.0], &from, &to).unwrap_err(),
        ChannelMapError::InvalidLayout
    );
}

#[test]
fn error_display_and_std_error_impl_work() {
    let errors = [
        ChannelMapError::Empty,
        ChannelMapError::DuplicateSpeaker,
        ChannelMapError::InvalidGain,
        ChannelMapError::InvalidLayout,
        ChannelMapError::NonFinite,
        ChannelMapError::LayoutMismatch,
    ];
    for err in errors {
        let _: &dyn std::error::Error = &err;
        assert!(!err.to_string().is_empty());
    }
}
