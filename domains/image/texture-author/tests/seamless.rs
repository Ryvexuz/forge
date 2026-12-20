use std::f32::consts::TAU;

use texture_author::seamless::{SeamlessError, TexBuf, make_tileable, offset_half, seam_error};

fn make_buf(w: usize, h: usize, f: impl Fn(usize, usize) -> [f32; 4]) -> TexBuf {
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            pixels.push(f(x, y));
        }
    }
    TexBuf::new(w, h, w.max(h).max(1), pixels).expect("valid test buffer")
}

#[test]
fn texbuf_new_accepts_valid_linear_and_hdr_buffers() {
    let pixels = vec![
        [0.0, 0.5, 1.0, 1.0],
        [-0.25, 2.5, 100.0, 0.5],
        [0.1, 0.2, 0.3, 0.0],
        [1.0, 0.0, -1.0, 0.75],
    ];
    let tex = TexBuf::new(2, 2, 16, pixels.clone()).expect("valid buffer");
    assert_eq!(tex.width, 2);
    assert_eq!(tex.height, 2);
    assert_eq!(tex.pixels, pixels);
    assert_eq!(tex.get(1, 0), Some([-0.25, 2.5, 100.0, 0.5]));
    assert_eq!(tex.get(2, 0), None);
    assert_eq!(tex.get(0, 2), None);
}

#[test]
fn texbuf_new_rejects_zero_dimensions() {
    assert_eq!(
        TexBuf::new(0, 4, 16, vec![]),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(
        TexBuf::new(4, 0, 16, vec![]),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(
        TexBuf::new(0, 0, 16, vec![]),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(
        TexBuf::new(4, 4, 0, vec![[0.0; 4]; 16]),
        Err(SeamlessError::InvalidDimensions)
    );
}

#[test]
fn texbuf_new_rejects_dimensions_exceeding_max_dim_and_overflow() {
    assert_eq!(
        TexBuf::new(17, 4, 16, vec![[0.0; 4]; 68]),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(
        TexBuf::new(4, 17, 16, vec![[0.0; 4]; 68]),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(
        TexBuf::new(usize::MAX, 2, usize::MAX, vec![]),
        Err(SeamlessError::InvalidDimensions)
    );
}

#[test]
fn texbuf_new_rejects_length_mismatch() {
    assert_eq!(
        TexBuf::new(4, 4, 16, vec![[0.0; 4]; 15]),
        Err(SeamlessError::LengthMismatch)
    );
    assert_eq!(
        TexBuf::new(4, 4, 16, vec![[0.0; 4]; 17]),
        Err(SeamlessError::LengthMismatch)
    );
}

#[test]
fn texbuf_new_rejects_non_finite_pixels_with_exact_index() {
    let mut pixels = vec![[0.5, 0.5, 0.5, 1.0]; 16];
    pixels[7][2] = f32::NAN;
    assert_eq!(
        TexBuf::new(4, 4, 16, pixels),
        Err(SeamlessError::NonFinite(7))
    );

    let mut pixels = vec![[0.5, 0.5, 0.5, 1.0]; 16];
    pixels[0][3] = f32::INFINITY;
    assert_eq!(
        TexBuf::new(4, 4, 16, pixels),
        Err(SeamlessError::NonFinite(0))
    );

    let mut pixels = vec![[0.5, 0.5, 0.5, 1.0]; 16];
    pixels[15][0] = f32::NEG_INFINITY;
    assert_eq!(
        TexBuf::new(4, 4, 16, pixels),
        Err(SeamlessError::NonFinite(15))
    );
}

#[test]
fn seam_error_constant_texture_is_exactly_zero() {
    let tex = make_buf(32, 32, |_, _| [0.2, 0.4, 0.8, 0.9]);
    assert_eq!(seam_error(&tex), 0.0);
}

#[test]
fn seam_error_periodic_symmetric_texture_is_zero() {
    // Symmetric about both center axes so left/right columns and top/bottom rows match exactly.
    let (w, h) = (32, 24);
    let tex = make_buf(w, h, |x, y| {
        let sx = x.min(w - 1 - x) as f32 / (w as f32 * 0.5);
        let sy = y.min(h - 1 - y) as f32 / (h as f32 * 0.5);
        [sx, sy, (sx + sy) * 0.5, 1.0]
    });
    assert_eq!(seam_error(&tex), 0.0);
}

#[test]
fn seam_error_periodic_cosine_at_texel_centers_is_near_zero() {
    let (w, h) = (64, 64);
    let tex = make_buf(w, h, |x, y| {
        let u = (x as f32 + 0.5) / w as f32;
        let v = (y as f32 + 0.5) / h as f32;
        let cx = (TAU * u).cos() * 0.5 + 0.5;
        let cy = (TAU * v).cos() * 0.5 + 0.5;
        [cx, cy, cx * cy, 1.0]
    });
    assert!(
        seam_error(&tex) < 1e-6,
        "periodic cosine texture should have ~0 seam error, got {}",
        seam_error(&tex)
    );
}

#[test]
fn seam_error_horizontal_gradient_matches_analytic_rms() {
    let (w, h) = (16, 16);
    // Horizontal ramp in R from 0 to 1, constant G/B/A.
    let tex = make_buf(w, h, |x, _| [x as f32 / (w - 1) as f32, 0.0, 0.0, 1.0]);
    // Horizontal seam: h pairs, each with R diff = 1.0 (sum_sq = h).
    // Vertical seam: w pairs, each with diff = 0.0.
    // Total channel comparisons = 4 * (h + w).
    let expected = (h as f64 / (4 * (h + w)) as f64).sqrt();
    let got = seam_error(&tex);
    assert!(
        (got - expected).abs() < 1e-12,
        "expected {expected}, got {got}"
    );
}

#[test]
fn seam_error_vertical_gradient_matches_analytic_rms() {
    let (w, h) = (20, 12);
    let tex = make_buf(w, h, |_, y| [0.0, y as f32 / (h - 1) as f32, 0.0, 1.0]);
    let expected = (w as f64 / (4 * (h + w)) as f64).sqrt();
    let got = seam_error(&tex);
    assert!(
        (got - expected).abs() < 1e-12,
        "expected {expected}, got {got}"
    );
}

#[test]
fn seam_error_detects_alpha_only_seam() {
    let (w, h) = (16, 16);
    let tex = make_buf(w, h, |x, _| [0.5, 0.5, 0.5, x as f32 / (w - 1) as f32]);
    let err = seam_error(&tex);
    assert!(err > 0.3, "expected non-zero alpha seam error, got {err}");
}

#[test]
fn offset_half_twice_is_identity_for_even_square_and_rectangular() {
    for &(w, h) in &[(2, 2), (4, 4), (8, 12), (16, 6), (32, 32)] {
        let tex = make_buf(w, h, |x, y| {
            [
                x as f32 * 0.01,
                y as f32 * 0.02,
                (x + y) as f32 * 0.005,
                0.25 + (x % 4) as f32 * 0.2,
            ]
        });
        let once = offset_half(&tex);
        let twice = offset_half(&once);
        assert_eq!(twice, tex, "double offset_half failed for {w}x{h}");
    }
}

#[test]
fn offset_half_wraps_pixels_by_exact_half_dimensions() {
    let (w, h) = (6, 4);
    let tex = make_buf(w, h, |x, y| [x as f32, y as f32, 0.0, 1.0]);
    let shifted = offset_half(&tex);
    for y in 0..h {
        for x in 0..w {
            let expected = tex.get((x + w / 2) % w, (y + h / 2) % h);
            assert_eq!(shifted.get(x, y), expected, "mismatch at ({x}, {y})");
        }
    }
}

#[test]
fn offset_half_odd_dimensions_is_bijection_and_periodic() {
    let (w, h) = (5, 7);
    let tex = make_buf(w, h, |x, y| [x as f32, y as f32, (x * h + y) as f32, 0.8]);
    let shifted = offset_half(&tex);

    // Every pixel must appear once (same sum of unique IDs in channel 2).
    let orig_sum: f64 = tex.pixels.iter().map(|p| f64::from(p[2])).sum();
    let shifted_sum: f64 = shifted.pixels.iter().map(|p| f64::from(p[2])).sum();
    assert_eq!(orig_sum, shifted_sum);

    // Applying lcm(5, 7) = 35 times returns exact identity.
    let mut cur = tex.clone();
    for _ in 0..35 {
        cur = offset_half(&cur);
    }
    assert_eq!(cur, tex);
}

#[test]
fn make_tileable_reduces_horizontal_gradient_seam_error_by_over_90_percent() {
    let (w, h) = (64, 64);
    let grad = make_buf(w, h, |x, _| {
        let t = x as f32 / (w - 1) as f32;
        [t, t * 0.5, 1.0 - t, 1.0]
    });
    let before = seam_error(&grad);
    let tiled = make_tileable(&grad, 16).expect("tileable");
    let after = seam_error(&tiled);

    assert!(before > 0.1, "expected significant initial seam error");
    assert!(
        after <= before * 0.10,
        "expected >=90% seam error reduction: before={before}, after={after}"
    );
}

#[test]
fn make_tileable_reduces_vertical_gradient_seam_error_by_over_90_percent() {
    let (w, h) = (64, 64);
    let grad = make_buf(w, h, |_, y| {
        let t = y as f32 / (h - 1) as f32;
        [1.0 - t, t, t * 0.25, 1.0]
    });
    let before = seam_error(&grad);
    let tiled = make_tileable(&grad, 12).expect("tileable");
    let after = seam_error(&tiled);

    assert!(before > 0.1);
    assert!(
        after <= before * 0.10,
        "expected >=90% seam error reduction: before={before}, after={after}"
    );
}

#[test]
fn make_tileable_reduces_2d_diagonal_gradient_seam_error_by_over_90_percent() {
    let (w, h) = (64, 64);
    let grad = make_buf(w, h, |x, y| {
        let u = x as f32 / (w - 1) as f32;
        let v = y as f32 / (h - 1) as f32;
        [u, v, (u + v) * 0.5, 1.0]
    });
    let before = seam_error(&grad);
    let tiled = make_tileable(&grad, 16).expect("tileable");
    let after = seam_error(&tiled);

    assert!(before > 0.2);
    assert!(
        after <= before * 0.10,
        "expected >=90% seam error reduction: before={before}, after={after}"
    );
}

#[test]
fn make_tileable_reduces_non_square_gradient_seam_error_by_over_90_percent() {
    let (w, h) = (64, 32);
    let grad = make_buf(w, h, |x, y| {
        let u = x as f32 / (w - 1) as f32;
        let v = y as f32 / (h - 1) as f32;
        [u, v, 0.3, 1.0]
    });
    let before = seam_error(&grad);
    let tiled = make_tileable(&grad, 8).expect("tileable");
    let after = seam_error(&tiled);

    assert!(before > 0.2);
    assert!(
        after <= before * 0.10,
        "expected >=90% seam error reduction: before={before}, after={after}"
    );
}

#[test]
fn make_tileable_reduces_odd_dimension_gradient_seam_error_by_over_90_percent() {
    let (w, h) = (33, 29);
    let grad = make_buf(w, h, |x, y| {
        let u = x as f32 / (w - 1) as f32;
        let v = y as f32 / (h - 1) as f32;
        [u, v, u * 0.5 + v * 0.5, 1.0]
    });
    let before = seam_error(&grad);
    let tiled = make_tileable(&grad, 8).expect("tileable");
    let after = seam_error(&tiled);

    assert!(before > 0.2);
    assert!(
        after <= before * 0.10,
        "expected >=90% seam error reduction on odd dims: before={before}, after={after}"
    );
}

#[test]
fn make_tileable_preserves_constant_alpha_bit_for_bit() {
    for &alpha in &[0.0_f32, 0.25, 0.37, 0.75, 1.0] {
        let grad = make_buf(32, 32, |x, y| {
            [x as f32 / 31.0, y as f32 / 31.0, 0.5, alpha]
        });
        let tiled = make_tileable(&grad, 8).expect("tileable");
        for (i, px) in tiled.pixels.iter().enumerate() {
            assert_eq!(
                px[3], alpha,
                "alpha modified at pixel {i}: expected {alpha}, got {}",
                px[3]
            );
        }
    }
}

#[test]
fn make_tileable_preserves_varying_alpha_range_and_removes_alpha_seam() {
    let (w, h) = (48, 48);
    let min_a = 0.2_f32;
    let max_a = 0.9_f32;
    let tex = make_buf(w, h, |x, y| {
        let t = x as f32 / (w - 1) as f32;
        let a = min_a + (max_a - min_a) * t;
        [0.4, 0.5, y as f32 / (h - 1) as f32, a]
    });
    let before = seam_error(&tex);
    let tiled = make_tileable(&tex, 10).expect("tileable");
    let after = seam_error(&tiled);

    assert!(after <= before * 0.10);
    for px in &tiled.pixels {
        assert!(
            px[3] >= min_a - 1e-6 && px[3] <= max_a + 1e-6,
            "alpha out of source range: {}",
            px[3]
        );
    }
    // Interior pixels retain exact original alpha.
    for y in 10..(h - 10) {
        for x in 10..(w - 10) {
            assert_eq!(tiled.get(x, y).unwrap()[3], tex.get(x, y).unwrap()[3]);
        }
    }
}

#[test]
fn make_tileable_preserves_interior_pixels_outside_blend_band() {
    let (w, h) = (32, 32);
    let blend_px = 6;
    let tex = make_buf(w, h, |x, y| {
        [
            (x * 7 % 29) as f32 / 28.0,
            (y * 11 % 31) as f32 / 30.0,
            ((x + y) % 13) as f32 / 12.0,
            0.85,
        ]
    });
    let tiled = make_tileable(&tex, blend_px).expect("tileable");
    let half = offset_half(&tex);

    // Strictly inside blend band: exact original pixels.
    for y in blend_px..(h - blend_px) {
        for x in blend_px..(w - blend_px) {
            assert_eq!(
                tiled.get(x, y),
                tex.get(x, y),
                "interior pixel ({x}, {y}) changed"
            );
        }
    }
    // On outer wrap border: exact half-offset pixels.
    for x in 0..w {
        assert_eq!(tiled.get(x, 0), half.get(x, 0));
        assert_eq!(tiled.get(x, h - 1), half.get(x, h - 1));
    }
    for y in 0..h {
        assert_eq!(tiled.get(0, y), half.get(0, y));
        assert_eq!(tiled.get(w - 1, y), half.get(w - 1, y));
    }
}

#[test]
fn make_tileable_constant_texture_is_exact_identity() {
    let tex = make_buf(24, 16, |_, _| [0.125, 0.375, 0.625, 0.875]);
    let tiled = make_tileable(&tex, 4).expect("tileable");
    assert_eq!(tiled, tex);
    assert_eq!(seam_error(&tiled), 0.0);
}

#[test]
fn make_tileable_accepts_min_and_max_blend_px_bounds() {
    let tex_2x2 = make_buf(2, 2, |x, y| [x as f32, y as f32, 0.0, 1.0]);
    let tiled_2x2 = make_tileable(&tex_2x2, 1).expect("blend_px=1 valid for 2x2");
    assert_eq!(tiled_2x2.width, 2);
    assert_eq!(tiled_2x2.height, 2);

    let tex_16x10 = make_buf(16, 10, |x, y| [x as f32 / 15.0, y as f32 / 9.0, 0.5, 1.0]);
    // min(16, 10) / 2 = 5
    assert!(make_tileable(&tex_16x10, 1).is_ok());
    assert!(make_tileable(&tex_16x10, 5).is_ok());
    assert_eq!(
        make_tileable(&tex_16x10, 6),
        Err(SeamlessError::BadBlend(6))
    );
}

#[test]
fn make_tileable_rejects_bad_blend_values() {
    let tex = make_buf(16, 16, |x, y| [x as f32 / 15.0, y as f32 / 15.0, 0.0, 1.0]);
    assert_eq!(make_tileable(&tex, 0), Err(SeamlessError::BadBlend(0)));
    assert_eq!(make_tileable(&tex, 9), Err(SeamlessError::BadBlend(9)));
    assert_eq!(
        make_tileable(&tex, usize::MAX),
        Err(SeamlessError::BadBlend(usize::MAX))
    );
}

#[test]
fn make_tileable_rejects_manually_constructed_invalid_texbuf() {
    let zero_dim = TexBuf {
        width: 0,
        height: 4,
        pixels: vec![],
    };
    assert_eq!(
        make_tileable(&zero_dim, 1),
        Err(SeamlessError::InvalidDimensions)
    );
    assert_eq!(seam_error(&zero_dim), 0.0);
    assert_eq!(offset_half(&zero_dim), zero_dim);

    let bad_len = TexBuf {
        width: 4,
        height: 4,
        pixels: vec![[0.0; 4]; 3],
    };
    assert_eq!(
        make_tileable(&bad_len, 1),
        Err(SeamlessError::LengthMismatch)
    );
    assert_eq!(seam_error(&bad_len), 0.0);
    assert_eq!(offset_half(&bad_len), bad_len);

    let mut bad_nan_pixels = vec![[0.0; 4]; 16];
    bad_nan_pixels[11][1] = f32::NAN;
    let bad_nan = TexBuf {
        width: 4,
        height: 4,
        pixels: bad_nan_pixels,
    };
    assert_eq!(
        make_tileable(&bad_nan, 1),
        Err(SeamlessError::NonFinite(11))
    );
}

#[test]
fn width_one_height_one_and_1x1_are_handled_cleanly() {
    // 1x1 texture
    let one = make_buf(1, 1, |_, _| [0.3, 0.6, 0.9, 0.5]);
    assert_eq!(seam_error(&one), 0.0);
    assert_eq!(offset_half(&one), one);
    assert_eq!(make_tileable(&one, 1), Err(SeamlessError::BadBlend(1)));
    assert_eq!(make_tileable(&one, 0), Err(SeamlessError::BadBlend(0)));

    // Width 1, height 8 (vertical strip)
    let col = make_buf(1, 8, |_, y| [y as f32 / 7.0, 0.0, 0.0, 1.0]);
    let col_err = seam_error(&col);
    // Only vertical seam exists (1 pair, R diff = 1.0 across 4 channels -> sqrt(1/4) = 0.5).
    assert!((col_err - 0.5).abs() < 1e-12, "got {col_err}");
    let col_shifted = offset_half(&col);
    assert_eq!(col_shifted.get(0, 0), col.get(0, 4));
    assert_eq!(offset_half(&col_shifted), col);
    assert_eq!(make_tileable(&col, 1), Err(SeamlessError::BadBlend(1)));

    // Width 8, height 1 (horizontal strip)
    let row = make_buf(8, 1, |x, _| [0.0, x as f32 / 7.0, 0.0, 1.0]);
    let row_err = seam_error(&row);
    assert!((row_err - 0.5).abs() < 1e-12, "got {row_err}");
    let row_shifted = offset_half(&row);
    assert_eq!(row_shifted.get(0, 0), row.get(4, 0));
    assert_eq!(offset_half(&row_shifted), row);
    assert_eq!(make_tileable(&row, 1), Err(SeamlessError::BadBlend(1)));
}

#[test]
fn seamless_error_display_messages_are_non_empty_and_distinct() {
    let msgs = [
        SeamlessError::InvalidDimensions.to_string(),
        SeamlessError::LengthMismatch.to_string(),
        SeamlessError::NonFinite(3).to_string(),
        SeamlessError::BadBlend(5).to_string(),
    ];
    for (i, a) in msgs.iter().enumerate() {
        assert!(!a.is_empty());
        for (j, b) in msgs.iter().enumerate() {
            if i != j {
                assert_ne!(a, b);
            }
        }
    }
    assert!(msgs[2].contains('3'));
    assert!(msgs[3].contains('5'));
}
