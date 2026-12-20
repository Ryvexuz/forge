use std::error::Error;
use std::f64::consts::{FRAC_1_SQRT_2, PI};

use daw::clip_fades::{
    ClipFadesError, Crossfade, Fade, FadeCurve, apply_fades, crossfade, crossfade_power_sum,
    fade_gain,
};

const F64_TOL: f64 = 1e-9;
const F32_TOL: f32 = 1e-6;

fn all_curves() -> [FadeCurve; 5] {
    [
        FadeCurve::Linear,
        FadeCurve::EqualPower,
        FadeCurve::Exponential { db_range: 60.0 },
        FadeCurve::SCurve,
        FadeCurve::Logarithmic,
    ]
}

fn assert_approx_f64(actual: f64, expected: f64, tol: f64, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected}, got {actual} (diff={}, tol={tol})",
        (actual - expected).abs()
    );
}

fn assert_approx_f32(actual: f32, expected: f32, tol: f32, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected}, got {actual} (diff={}, tol={tol})",
        (actual - expected).abs()
    );
}

#[test]
fn every_curve_endpoints_zero_and_one() {
    for curve in all_curves() {
        let g0 = fade_gain(curve, 0.0).expect("x=0 must succeed");
        let g1 = fade_gain(curve, 1.0).expect("x=1 must succeed");
        assert_approx_f64(g0, 0.0, F64_TOL, &format!("{curve:?} at 0.0"));
        assert_approx_f64(g1, 1.0, F64_TOL, &format!("{curve:?} at 1.0"));
    }
}

#[test]
fn every_curve_monotone_on_101_point_grid() {
    for curve in all_curves() {
        let mut prev = fade_gain(curve, 0.0).expect("x=0 must succeed");
        assert!((0.0..=1.0).contains(&prev));
        for i in 1..=100 {
            let x = i as f64 / 100.0;
            let curr = fade_gain(curve, x).expect("valid grid point");
            assert!(
                curr >= prev,
                "{curve:?} not monotone at i={i} (x={x}): prev={prev}, curr={curr}"
            );
            assert!(
                (0.0..=1.0).contains(&curr),
                "{curve:?} out of [0, 1] at x={x}: {curr}"
            );
            prev = curr;
        }
    }
}

#[test]
fn equal_power_sum_is_one_everywhere() {
    for i in 0..=100 {
        let x = i as f64 / 100.0;
        let sum = crossfade_power_sum(FadeCurve::EqualPower, x).expect("valid x");
        assert_approx_f64(sum, 1.0, F64_TOL, &format!("EqualPower sum at x={x}"));
    }
}

#[test]
fn linear_power_sum_is_half_at_midpoint() {
    let sum = crossfade_power_sum(FadeCurve::Linear, 0.5).expect("valid x");
    assert_approx_f64(sum, 0.5, F64_TOL, "Linear power sum at x=0.5");
}

#[test]
fn s_curve_is_symmetric() {
    for i in 0..=100 {
        let x = i as f64 / 100.0;
        let g = fade_gain(FadeCurve::SCurve, x).expect("valid x");
        let g_rev = fade_gain(FadeCurve::SCurve, 1.0 - x).expect("valid 1-x");
        assert_approx_f64(
            g + g_rev,
            1.0,
            F64_TOL,
            &format!("SCurve symmetry at x={x}"),
        );
    }
}

#[test]
fn exponential_rejects_zero_and_invalid_db_range() {
    for bad_db in [0.0, -0.0, -12.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let curve = FadeCurve::Exponential { db_range: bad_db };
        assert_eq!(fade_gain(curve, 0.5), Err(ClipFadesError::InvalidCurve));
        assert_eq!(fade_gain(curve, 0.0), Err(ClipFadesError::InvalidCurve));
        assert_eq!(fade_gain(curve, 1.0), Err(ClipFadesError::InvalidCurve));
    }
}

#[test]
fn x_out_of_range_rejected() {
    for curve in all_curves() {
        for bad_x in [1.1, -0.01, -1.0, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                fade_gain(curve, bad_x),
                Err(ClipFadesError::OutOfRange),
                "expected OutOfRange for {curve:?} at x={bad_x}"
            );
        }
    }
}

#[test]
fn nan_x_rejected() {
    for curve in all_curves() {
        assert_eq!(fade_gain(curve, f64::NAN), Err(ClipFadesError::OutOfRange));
    }
}

#[test]
fn fade_in_on_all_ones_reproduces_curve() {
    let total_frames = 16usize;
    let fade_len = 11usize;
    for curve in all_curves() {
        let mut buf = vec![1.0_f32; total_frames];
        apply_fades(
            &mut buf,
            1,
            Some(Fade {
                curve,
                length_samples: fade_len as u64,
            }),
            None,
        )
        .expect("fade-in must succeed");

        for (i, &sample) in buf.iter().enumerate().take(fade_len) {
            let x = i as f64 / (fade_len - 1) as f64;
            let expected = fade_gain(curve, x).expect("valid x") as f32;
            assert_approx_f32(
                sample,
                expected,
                F32_TOL,
                &format!("{curve:?} fade-in[{i}]"),
            );
        }
        for (i, &sample) in buf.iter().enumerate().skip(fade_len) {
            assert_approx_f32(sample, 1.0, F32_TOL, &format!("{curve:?} untouched[{i}]"));
        }
    }
}

#[test]
fn fade_out_on_all_ones_reproduces_reversed_curve() {
    let total_frames = 16usize;
    let fade_len = 11usize;
    let out_start = total_frames - fade_len;
    for curve in all_curves() {
        let mut buf_out = vec![1.0_f32; total_frames];
        apply_fades(
            &mut buf_out,
            1,
            None,
            Some(Fade {
                curve,
                length_samples: fade_len as u64,
            }),
        )
        .expect("fade-out must succeed");

        let mut buf_in = vec![1.0_f32; fade_len];
        apply_fades(
            &mut buf_in,
            1,
            Some(Fade {
                curve,
                length_samples: fade_len as u64,
            }),
            None,
        )
        .expect("fade-in must succeed");

        for (i, &sample) in buf_out.iter().enumerate().take(out_start) {
            assert_approx_f32(sample, 1.0, F32_TOL, &format!("{curve:?} pre-fade[{i}]"));
        }
        for j in 0..fade_len {
            let expected_rev = buf_in[fade_len - 1 - j];
            assert_approx_f32(
                buf_out[out_start + j],
                expected_rev,
                F32_TOL,
                &format!("{curve:?} fade-out[{j}]"),
            );
        }
    }
}

#[test]
fn overlapping_fades_multiply() {
    let total_frames = 10usize;
    let in_len = 8usize;
    let out_len = 7usize;
    let out_start = total_frames - out_len; // 3
    let fi_curve = FadeCurve::EqualPower;
    let fo_curve = FadeCurve::SCurve;

    let mut buf = vec![1.0_f32; total_frames];
    apply_fades(
        &mut buf,
        1,
        Some(Fade {
            curve: fi_curve,
            length_samples: in_len as u64,
        }),
        Some(Fade {
            curve: fo_curve,
            length_samples: out_len as u64,
        }),
    )
    .expect("overlapping fades must succeed");

    for (frame, &sample) in buf.iter().enumerate() {
        let g_in = if frame < in_len {
            fade_gain(fi_curve, frame as f64 / (in_len - 1) as f64).expect("valid")
        } else {
            1.0
        };
        let g_out = if frame >= out_start {
            let offset = frame - out_start;
            fade_gain(
                fo_curve,
                (out_len - 1 - offset) as f64 / (out_len - 1) as f64,
            )
            .expect("valid")
        } else {
            1.0
        };
        let expected = (g_in * g_out) as f32;
        assert_approx_f32(sample, expected, F32_TOL, &format!("overlap frame {frame}"));
    }
}

#[test]
fn stereo_channels_get_identical_gains() {
    let frames = 12usize;
    let left_val = 0.75_f32;
    let right_val = -0.25_f32;
    let mut buf = Vec::with_capacity(frames * 2);
    for _ in 0..frames {
        buf.push(left_val);
        buf.push(right_val);
    }

    apply_fades(
        &mut buf,
        2,
        Some(Fade {
            curve: FadeCurve::Logarithmic,
            length_samples: 6,
        }),
        Some(Fade {
            curve: FadeCurve::Exponential { db_range: 48.0 },
            length_samples: 5,
        }),
    )
    .expect("stereo fades must succeed");

    for frame in 0..frames {
        let l = buf[frame * 2];
        let r = buf[frame * 2 + 1];
        let g_l = l / left_val;
        let g_r = r / right_val;
        assert_approx_f32(g_l, g_r, F32_TOL, &format!("stereo gain frame {frame}"));
    }
}

#[test]
fn three_channels_with_length_7_gives_invalid_layout() {
    let mut buf = vec![0.5_f32; 7];
    let err = apply_fades(
        &mut buf,
        3,
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 1,
        }),
        None,
    );
    assert_eq!(err, Err(ClipFadesError::InvalidLayout));

    let xf_err = crossfade(
        &[0.5_f32; 7],
        &[0.5_f32; 7],
        3,
        Crossfade {
            curve: FadeCurve::Linear,
            length_samples: 2,
            symmetric: true,
        },
    );
    assert_eq!(xf_err, Err(ClipFadesError::InvalidLayout));
}

#[test]
fn fade_longer_than_buffer_rejected() {
    let mut buf = vec![1.0_f32; 8]; // 4 stereo frames
    let orig = buf.clone();

    let err_in = apply_fades(
        &mut buf,
        2,
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 5,
        }),
        None,
    );
    assert_eq!(err_in, Err(ClipFadesError::FadeTooLong));
    assert_eq!(buf, orig);

    let err_out = apply_fades(
        &mut buf,
        2,
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 2,
        }),
        Some(Fade {
            curve: FadeCurve::EqualPower,
            length_samples: 5,
        }),
    );
    assert_eq!(err_out, Err(ClipFadesError::FadeTooLong));
    assert_eq!(buf, orig);
}

#[test]
fn fade_length_zero_is_noop() {
    let orig = vec![0.1_f32, -0.2, 0.3, -0.4, 0.5, -0.6];
    let mut buf = orig.clone();
    apply_fades(
        &mut buf,
        2,
        Some(Fade {
            curve: FadeCurve::EqualPower,
            length_samples: 0,
        }),
        Some(Fade {
            curve: FadeCurve::Exponential { db_range: 60.0 },
            length_samples: 0,
        }),
    )
    .expect("zero-length fades must succeed as no-op");

    let orig_bits: Vec<u32> = orig.iter().map(|s| s.to_bits()).collect();
    let buf_bits: Vec<u32> = buf.iter().map(|s| s.to_bits()).collect();
    assert_eq!(buf_bits, orig_bits);
}

#[test]
fn crossfade_equal_constant_linear_gives_constant_output() {
    let c = 0.625_f32;
    let frames = 32usize;
    let a = vec![c; frames * 2];
    let b = vec![c; frames * 2];
    let out = crossfade(
        &a,
        &b,
        2,
        Crossfade {
            curve: FadeCurve::Linear,
            length_samples: frames as u64,
            symmetric: true,
        },
    )
    .expect("linear crossfade must succeed");

    assert_eq!(out.len(), frames * 2);
    for (i, &sample) in out.iter().enumerate() {
        assert_approx_f32(sample, c, F32_TOL, &format!("linear constant[{i}]"));
    }
}

#[test]
fn equal_power_crossfade_uncorrelated_signals_preserves_reference_rms() {
    let n = 4096usize;
    // Two orthogonal (uncorrelated) sinusoids with integer cycles over `n`.
    // Each has exact RMS = 1 / sqrt(2).
    let k1 = 37.0_f64;
    let k2 = 83.0_f64;
    let a: Vec<f32> = (0..n)
        .map(|i| (2.0 * PI * k1 * i as f64 / n as f64).sin() as f32)
        .collect();
    let b: Vec<f32> = (0..n)
        .map(|i| (2.0 * PI * k2 * i as f64 / n as f64).sin() as f32)
        .collect();

    let rms = |slice: &[f32]| -> f64 {
        let sum_sq: f64 = slice.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum_sq / slice.len() as f64).sqrt()
    };

    let ref_rms = FRAC_1_SQRT_2;
    assert_approx_f64(rms(&a), ref_rms, 1e-5, "signal A reference RMS");
    assert_approx_f64(rms(&b), ref_rms, 1e-5, "signal B reference RMS");

    let eq_out = crossfade(
        &a,
        &b,
        1,
        Crossfade {
            curve: FadeCurve::EqualPower,
            length_samples: n as u64,
            symmetric: true,
        },
    )
    .expect("equal-power crossfade must succeed");

    // Whole-crossfade RMS matches reference RMS closely.
    assert_approx_f64(rms(&eq_out), ref_rms, 2e-3, "EqualPower whole RMS");

    // Middle window (around x = 0.5) also maintains reference RMS (no 3 dB dip).
    let mid_rms = rms(&eq_out[n / 4..3 * n / 4]);
    assert_approx_f64(mid_rms, ref_rms, 5e-3, "EqualPower middle-half RMS");

    // By contrast, a linear crossfade of the same uncorrelated signals dips noticeably.
    let lin_out = crossfade(
        &a,
        &b,
        1,
        Crossfade {
            curve: FadeCurve::Linear,
            length_samples: n as u64,
            symmetric: true,
        },
    )
    .expect("linear crossfade must succeed");
    let lin_mid_rms = rms(&lin_out[n / 4..3 * n / 4]);
    assert!(
        lin_mid_rms < ref_rms * 0.85,
        "Linear midpoint RMS should dip below reference: {lin_mid_rms} vs {ref_rms}"
    );
}

#[test]
fn crossfade_length_mismatch_rejected() {
    let xf = Crossfade {
        curve: FadeCurve::EqualPower,
        length_samples: 4,
        symmetric: true,
    };
    // Stereo expects 8 samples.
    assert_eq!(
        crossfade(&[0.0; 6], &[0.0; 8], 2, xf),
        Err(ClipFadesError::LengthMismatch)
    );
    assert_eq!(
        crossfade(&[0.0; 8], &[0.0; 10], 2, xf),
        Err(ClipFadesError::LengthMismatch)
    );
    // Overflowing length_samples * channels also maps to LengthMismatch.
    let huge = Crossfade {
        curve: FadeCurve::Linear,
        length_samples: u64::MAX,
        symmetric: true,
    };
    assert_eq!(
        crossfade(&[0.0; 4], &[0.0; 4], 2, huge),
        Err(ClipFadesError::LengthMismatch)
    );
}

#[test]
fn crossfade_length_zero_rejected() {
    let xf = Crossfade {
        curve: FadeCurve::Linear,
        length_samples: 0,
        symmetric: true,
    };
    assert_eq!(
        crossfade(&[], &[], 1, xf),
        Err(ClipFadesError::InvalidLength)
    );
    assert_eq!(
        crossfade(&[], &[], 2, xf),
        Err(ClipFadesError::InvalidLength)
    );
}

#[test]
fn nan_and_inf_samples_rejected() {
    // apply_fades rejects NaN and Inf without modifying buffer.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut buf = vec![0.25_f32, 0.5, 0.75, bad];
        let orig_bits: Vec<u32> = buf.iter().map(|s| s.to_bits()).collect();
        let err = apply_fades(
            &mut buf,
            1,
            Some(Fade {
                curve: FadeCurve::Linear,
                length_samples: 2,
            }),
            None,
        );
        assert_eq!(err, Err(ClipFadesError::NonFinite));
        let after_bits: Vec<u32> = buf.iter().map(|s| s.to_bits()).collect();
        assert_eq!(after_bits, orig_bits, "buffer must stay untouched on error");
    }

    // crossfade rejects NaN and Inf in either input.
    let xf = Crossfade {
        curve: FadeCurve::EqualPower,
        length_samples: 4,
        symmetric: true,
    };
    assert_eq!(
        crossfade(&[0.0, f32::NAN, 0.0, 0.0], &[1.0; 4], 1, xf),
        Err(ClipFadesError::NonFinite)
    );
    assert_eq!(
        crossfade(&[1.0; 4], &[0.0, 0.0, f32::INFINITY, 0.0], 1, xf),
        Err(ClipFadesError::NonFinite)
    );
    assert_eq!(
        crossfade(&[1.0; 4], &[0.0, 0.0, f32::NEG_INFINITY, 0.0], 1, xf),
        Err(ClipFadesError::NonFinite)
    );
}

#[test]
fn output_is_deterministic() {
    let mut buf1: Vec<f32> = (0..64).map(|i| (i as f32 * 0.13).sin()).collect();
    let mut buf2 = buf1.clone();

    let fi = Some(Fade {
        curve: FadeCurve::Exponential { db_range: 48.0 },
        length_samples: 18,
    });
    let fo = Some(Fade {
        curve: FadeCurve::EqualPower,
        length_samples: 20,
    });
    apply_fades(&mut buf1, 2, fi, fo).expect("first apply_fades");
    apply_fades(&mut buf2, 2, fi, fo).expect("second apply_fades");

    let bits1: Vec<u32> = buf1.iter().map(|s| s.to_bits()).collect();
    let bits2: Vec<u32> = buf2.iter().map(|s| s.to_bits()).collect();
    assert_eq!(bits1, bits2);

    let a: Vec<f32> = (0..40).map(|i| (i as f32 * 0.21).cos()).collect();
    let b: Vec<f32> = (0..40).map(|i| (i as f32 * 0.37).sin()).collect();
    let xf = Crossfade {
        curve: FadeCurve::EqualPower,
        length_samples: 20,
        symmetric: true,
    };
    let out1 = crossfade(&a, &b, 2, xf).expect("first crossfade");
    let out2 = crossfade(&a, &b, 2, xf).expect("second crossfade");
    let xf_bits1: Vec<u32> = out1.iter().map(|s| s.to_bits()).collect();
    let xf_bits2: Vec<u32> = out2.iter().map(|s| s.to_bits()).collect();
    assert_eq!(xf_bits1, xf_bits2);
}

#[test]
fn crossfade_endpoints_equal_a_tail_first_and_b_head_last() {
    let a_mono = vec![0.91_f32, 0.4, -0.2, 0.1, -0.5, 0.33];
    let b_mono = vec![-0.8, 0.2, 0.6, -0.1, 0.7, -0.47];
    let a_stereo = vec![0.91_f32, -0.63, 0.4, -0.2, 0.1, -0.5, 0.33, 0.12];
    let b_stereo = vec![-0.8, 0.25, 0.2, 0.6, -0.1, 0.7, -0.47, 0.88];

    for curve in all_curves() {
        for symmetric in [true, false] {
            let out_m = crossfade(
                &a_mono,
                &b_mono,
                1,
                Crossfade {
                    curve,
                    length_samples: a_mono.len() as u64,
                    symmetric,
                },
            )
            .expect("mono crossfade");
            assert_approx_f32(
                out_m[0],
                a_mono[0],
                F32_TOL,
                &format!("mono start {curve:?} sym={symmetric}"),
            );
            assert_approx_f32(
                *out_m.last().expect("non-empty"),
                *b_mono.last().expect("non-empty"),
                F32_TOL,
                &format!("mono end {curve:?} sym={symmetric}"),
            );

            let out_s = crossfade(
                &a_stereo,
                &b_stereo,
                2,
                Crossfade {
                    curve,
                    length_samples: (a_stereo.len() / 2) as u64,
                    symmetric,
                },
            )
            .expect("stereo crossfade");
            assert_approx_f32(
                out_s[0],
                a_stereo[0],
                F32_TOL,
                &format!("stereo L start {curve:?} sym={symmetric}"),
            );
            assert_approx_f32(
                out_s[1],
                a_stereo[1],
                F32_TOL,
                &format!("stereo R start {curve:?} sym={symmetric}"),
            );
            let n = out_s.len();
            assert_approx_f32(
                out_s[n - 2],
                b_stereo[n - 2],
                F32_TOL,
                &format!("stereo L end {curve:?} sym={symmetric}"),
            );
            assert_approx_f32(
                out_s[n - 1],
                b_stereo[n - 1],
                F32_TOL,
                &format!("stereo R end {curve:?} sym={symmetric}"),
            );
        }
    }
}

#[test]
fn curve_analytic_values_match_spec_formulas() {
    assert_approx_f64(
        fade_gain(FadeCurve::Linear, 0.25).expect("valid"),
        0.25,
        F64_TOL,
        "Linear(0.25)",
    );
    assert_approx_f64(
        fade_gain(FadeCurve::EqualPower, 0.5).expect("valid"),
        FRAC_1_SQRT_2,
        F64_TOL,
        "EqualPower(0.5)",
    );
    assert_approx_f64(
        fade_gain(FadeCurve::Exponential { db_range: 60.0 }, 0.5).expect("valid"),
        10.0_f64.powf(-1.5),
        F64_TOL,
        "Exponential(60dB, 0.5)",
    );
    assert_approx_f64(
        fade_gain(FadeCurve::SCurve, 0.25).expect("valid"),
        0.15625,
        F64_TOL,
        "SCurve(0.25)",
    );
    assert_approx_f64(
        fade_gain(FadeCurve::Logarithmic, 0.5).expect("valid"),
        0.75,
        F64_TOL,
        "Logarithmic(0.5)",
    );
}

#[test]
fn zero_channels_and_misaligned_buffers_rejected() {
    let mut buf = vec![0.0_f32; 4];
    assert_eq!(
        apply_fades(&mut buf, 0, None, None),
        Err(ClipFadesError::InvalidLayout)
    );
    assert_eq!(
        crossfade(
            &[0.0; 4],
            &[0.0; 4],
            0,
            Crossfade {
                curve: FadeCurve::Linear,
                length_samples: 4,
                symmetric: true,
            },
        ),
        Err(ClipFadesError::InvalidLayout)
    );
    assert_eq!(
        crossfade(
            &[0.0; 4],
            &[0.0; 5],
            2,
            Crossfade {
                curve: FadeCurve::Linear,
                length_samples: 2,
                symmetric: true,
            },
        ),
        Err(ClipFadesError::InvalidLayout)
    );
}

#[test]
fn asymmetric_crossfade_uses_complementary_gains() {
    let c = 0.5_f32;
    let frames = 17usize;
    let a = vec![c; frames];
    let b = vec![c; frames];

    // With symmetric: false, g_out(x) = 1 - g_in(x), so equal constants stay constant for every curve.
    for curve in all_curves() {
        let out = crossfade(
            &a,
            &b,
            1,
            Crossfade {
                curve,
                length_samples: frames as u64,
                symmetric: false,
            },
        )
        .expect("asymmetric crossfade must succeed");
        for (i, &sample) in out.iter().enumerate() {
            assert_approx_f32(
                sample,
                c,
                F32_TOL,
                &format!("asymmetric {curve:?} constant[{i}]"),
            );
        }
    }

    // With symmetric: true on Logarithmic, g_in(0.5) + g_out(0.5) = 0.75 + 0.75 = 1.5 -> midpoint = 0.75.
    let sym_log = crossfade(
        &a,
        &b,
        1,
        Crossfade {
            curve: FadeCurve::Logarithmic,
            length_samples: frames as u64,
            symmetric: true,
        },
    )
    .expect("symmetric logarithmic crossfade");
    assert_approx_f32(
        sym_log[frames / 2],
        0.75,
        F32_TOL,
        "symmetric Logarithmic midpoint",
    );
}

#[test]
fn single_frame_and_empty_buffer_edge_cases() {
    // 1-frame fade-in and fade-out zero out the boundary sample.
    let mut buf = vec![0.8_f32, 0.8, 0.8];
    apply_fades(
        &mut buf,
        1,
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 1,
        }),
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 1,
        }),
    )
    .expect("1-frame fades");
    assert_approx_f32(buf[0], 0.0, F32_TOL, "1-frame fade-in");
    assert_approx_f32(buf[1], 0.8, F32_TOL, "middle untouched");
    assert_approx_f32(buf[2], 0.0, F32_TOL, "1-frame fade-out");

    // 1-frame Linear crossfade blends 50/50 at midpoint x = 0.5.
    let out = crossfade(
        &[1.0_f32],
        &[0.2_f32],
        1,
        Crossfade {
            curve: FadeCurve::Linear,
            length_samples: 1,
            symmetric: true,
        },
    )
    .expect("1-frame crossfade");
    assert_approx_f32(out[0], 0.6, F32_TOL, "1-frame linear crossfade midpoint");

    // Empty buffer with zero-length fade is a no-op; non-zero fade fails closed.
    let mut empty: Vec<f32> = Vec::new();
    apply_fades(
        &mut empty,
        2,
        Some(Fade {
            curve: FadeCurve::Linear,
            length_samples: 0,
        }),
        None,
    )
    .expect("empty buffer with zero fade");
    assert_eq!(
        apply_fades(
            &mut empty,
            2,
            Some(Fade {
                curve: FadeCurve::Linear,
                length_samples: 1,
            }),
            None,
        ),
        Err(ClipFadesError::FadeTooLong)
    );
}

#[test]
fn error_display_and_std_error_impl() {
    let errors = [
        ClipFadesError::OutOfRange,
        ClipFadesError::InvalidCurve,
        ClipFadesError::InvalidLayout,
        ClipFadesError::InvalidLength,
        ClipFadesError::FadeTooLong,
        ClipFadesError::LengthMismatch,
        ClipFadesError::NonFinite,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display must be non-empty for {err:?}");
        let dyn_err: &dyn Error = &err;
        assert!(dyn_err.source().is_none());
    }
}

#[test]
fn crossfade_power_sum_rejects_invalid_inputs() {
    assert_eq!(
        crossfade_power_sum(FadeCurve::EqualPower, -0.1),
        Err(ClipFadesError::OutOfRange)
    );
    assert_eq!(
        crossfade_power_sum(FadeCurve::EqualPower, 1.5),
        Err(ClipFadesError::OutOfRange)
    );
    assert_eq!(
        crossfade_power_sum(FadeCurve::EqualPower, f64::NAN),
        Err(ClipFadesError::OutOfRange)
    );
    assert_eq!(
        crossfade_power_sum(FadeCurve::Exponential { db_range: 0.0 }, 0.5),
        Err(ClipFadesError::InvalidCurve)
    );
}
