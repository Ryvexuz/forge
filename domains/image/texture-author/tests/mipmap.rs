use texture_author::mipmap::{
    MAX_KAISER_WIDTH, MAX_MIP_DIM, MipConfig, MipError, MipFilter, MipInput, WrapMode,
    f32_to_u8_round_half_up, generate_mipmaps, linear_to_srgb_f32, mip_level_count,
    srgb_to_linear_f32, u8_to_f32,
};

fn solid_input(width: usize, height: usize, rgba: [u8; 4]) -> MipInput {
    let mut data = Vec::with_capacity(width * height * 4);
    for _ in 0..(width * height) {
        data.extend_from_slice(&rgba);
    }
    MipInput::new(width, height, data).expect("valid solid input")
}

fn checkerboard_input(width: usize, height: usize, a: [u8; 4], b: [u8; 4]) -> MipInput {
    let mut data = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let px = if (x + y) % 2 == 0 { a } else { b };
            data.extend_from_slice(&px);
        }
    }
    MipInput::new(width, height, data).expect("valid checkerboard input")
}

fn channel_mean(rgba8: &[u8], ch: usize) -> f64 {
    let count = rgba8.len() / 4;
    let sum: u64 = rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| u64::from(px[ch]))
        .sum();
    sum as f64 / count as f64
}

fn coverage_fraction(rgba8: &[u8], cutoff: f32) -> f64 {
    let count = rgba8.len() / 4;
    let above = rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| u8_to_f32(px[3]) >= cutoff)
        .count();
    above as f64 / count as f64
}

#[test]
fn level_count_1x1() {
    let input = solid_input(1, 1, [42, 100, 200, 255]);
    let chain = generate_mipmaps(&input, &MipConfig::default()).unwrap();
    assert_eq!(mip_level_count(1, 1), 1);
    assert_eq!(chain.len(), 1);
    assert_eq!(chain.levels[0].width, 1);
    assert_eq!(chain.levels[0].height, 1);
    assert_eq!(chain.levels[0].rgba8, vec![42, 100, 200, 255]);
}

#[test]
fn level_count_256x256() {
    let input = solid_input(256, 256, [120, 80, 40, 255]);
    let chain = generate_mipmaps(&input, &MipConfig::default()).unwrap();
    assert_eq!(mip_level_count(256, 256), 9);
    assert_eq!(chain.len(), 9);
    let dims: Vec<(usize, usize)> = chain.levels.iter().map(|l| (l.width, l.height)).collect();
    assert_eq!(
        dims,
        vec![
            (256, 256),
            (128, 128),
            (64, 64),
            (32, 32),
            (16, 16),
            (8, 8),
            (4, 4),
            (2, 2),
            (1, 1),
        ]
    );
}

#[test]
fn level_count_300x17_non_pow2() {
    let input = solid_input(300, 17, [200, 150, 100, 255]);
    let chain = generate_mipmaps(&input, &MipConfig::default()).unwrap();
    assert_eq!(mip_level_count(300, 17), 9);
    assert_eq!(chain.len(), 9);
    let dims: Vec<(usize, usize)> = chain.levels.iter().map(|l| (l.width, l.height)).collect();
    assert_eq!(
        dims,
        vec![
            (300, 17),
            (150, 8),
            (75, 4),
            (37, 2),
            (18, 1),
            (9, 1),
            (4, 1),
            (2, 1),
            (1, 1),
        ]
    );
}

#[test]
fn last_level_is_always_1x1() {
    for &(w, h) in &[
        (1, 1),
        (1, 19),
        (19, 1),
        (3, 5),
        (17, 300),
        (64, 128),
        (127, 63),
    ] {
        let input = solid_input(w, h, [10, 20, 30, 255]);
        let chain = generate_mipmaps(&input, &MipConfig::default()).unwrap();
        assert!(!chain.is_empty());
        let last = chain.levels.last().unwrap();
        assert_eq!((last.width, last.height), (1, 1), "failed for {w}x{h}");
        assert_eq!(last.rgba8.len(), 4);
    }
}

#[test]
fn constant_image_stays_constant_box_srgb() {
    let color = [17, 128, 213, 191];
    let input = solid_input(37, 25, color);
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: false,
        wrap: WrapMode::Clamp,
        preserve_alpha_coverage: None,
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    for (idx, level) in chain.levels.iter().enumerate() {
        for px in level.rgba8.as_chunks::<4>().0 {
            assert_eq!(px, &color, "drift at level {idx}");
        }
    }
}

#[test]
fn constant_image_stays_constant_kaiser_and_premultiplied() {
    let color = [64, 180, 230, 200];
    let input = solid_input(32, 32, color);
    let cfg = MipConfig {
        filter: MipFilter::Kaiser {
            alpha: 4.0,
            width: 3.0,
        },
        srgb: true,
        premultiply_alpha: true,
        wrap: WrapMode::Repeat,
        preserve_alpha_coverage: None,
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    for (idx, level) in chain.levels.iter().enumerate() {
        for px in level.rgba8.as_chunks::<4>().0 {
            for c in 0..4 {
                let diff = (i32::from(px[c]) - i32::from(color[c])).abs();
                assert!(
                    diff <= 1,
                    "drift > 1 at level {idx} ch {c}: got {}, expected {}",
                    px[c],
                    color[c]
                );
            }
        }
    }
}

#[test]
fn srgb_black_white_checker_averages_to_188() {
    let input = checkerboard_input(64, 64, [0, 0, 0, 255], [255, 255, 255, 255]);
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    for level in &chain.levels[1..] {
        for px in level.rgba8.as_chunks::<4>().0 {
            assert_eq!(px[0], 188);
            assert_eq!(px[1], 188);
            assert_eq!(px[2], 188);
            assert_eq!(px[3], 255);
        }
    }
}

#[test]
fn linear_black_white_checker_averages_to_128() {
    let input = checkerboard_input(64, 64, [0, 0, 0, 255], [255, 255, 255, 255]);
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: false,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    for level in &chain.levels[1..] {
        for px in level.rgba8.as_chunks::<4>().0 {
            assert_eq!(px[0], 128);
            assert_eq!(px[1], 128);
            assert_eq!(px[2], 128);
            assert_eq!(px[3], 255);
        }
    }
}

#[test]
fn srgb_transfer_roundtrip_exact_for_all_u8() {
    for v in 0..=255u8 {
        let roundtrip =
            f32_to_u8_round_half_up(linear_to_srgb_f32(srgb_to_linear_f32(u8_to_f32(v))));
        assert_eq!(roundtrip, v, "roundtrip mismatch for {v}");
    }
}

#[test]
fn round_half_up_is_deterministic() {
    // 127.5 / 255.0 = 0.5 exactly in IEEE-754 f32 -> must round up to 128, not bankers' 128/even.
    assert_eq!(f32_to_u8_round_half_up(0.5), 128);
    // 126.5 / 255.0 -> half-to-even would give 126; round-half-up gives 127.
    let half_odd = 126.5_f32 / 255.0_f32;
    assert_eq!(f32_to_u8_round_half_up(half_odd), 127);
    assert_eq!(f32_to_u8_round_half_up(-0.5), 0);
    assert_eq!(f32_to_u8_round_half_up(1.5), 255);
}

#[test]
fn alpha_channel_stays_linear_in_srgb_mode() {
    let input = checkerboard_input(16, 16, [0, 0, 0, 0], [255, 255, 255, 255]);
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: false,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    for level in &chain.levels[1..] {
        for px in level.rgba8.as_chunks::<4>().0 {
            assert_eq!(px[0], 188, "RGB should be sRGB-averaged");
            assert_eq!(px[3], 128, "Alpha must remain linear");
        }
    }
}

#[test]
fn odd_dimension_polyphase_preserves_mean_within_one_u8() {
    let (w, h) = (31, 19);
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            // Deterministic high-contrast asymmetric pattern including the last row/column.
            let r = ((x * 37 + y * 13 + 7) % 256) as u8;
            let g = if x == w - 1 || y == h - 1 {
                255
            } else {
                ((x * 11 + y * 29) % 256) as u8
            };
            let b = ((x * 5 + y * 43 + 19) % 256) as u8;
            data.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let input = MipInput::new(w, h, data).unwrap();
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: false,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    let base_means = [
        channel_mean(&chain.levels[0].rgba8, 0),
        channel_mean(&chain.levels[0].rgba8, 1),
        channel_mean(&chain.levels[0].rgba8, 2),
    ];
    for (idx, level) in chain.levels.iter().enumerate().skip(1) {
        for (ch, &base_mean) in base_means.iter().enumerate() {
            let mean = channel_mean(&level.rgba8, ch);
            assert!(
                (mean - base_mean).abs() <= 1.0,
                "level {idx} ({}x{}) ch {ch} mean {mean:.3} vs base {base_mean:.3}",
                level.width,
                level.height
            );
        }
    }
}

#[test]
fn odd_dimension_last_texel_is_not_dropped() {
    // 3x3 image where only the bottom-right corner texel (2, 2) is white.
    let (w, h) = (3, 3);
    let mut data = vec![0u8; w * h * 4];
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let last_idx = ((h - 1) * w + (w - 1)) * 4;
    data[last_idx] = 255;
    data[last_idx + 1] = 255;
    data[last_idx + 2] = 255;

    let input = MipInput::new(w, h, data).unwrap();
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: false,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    assert_eq!(chain.len(), 2);
    // Nvidia 3-tap polyphase weights for 3 -> 1 are (1/3, 1/3, 1/3) on each axis => 1/9 total.
    let expected = f32_to_u8_round_half_up(1.0 / 9.0);
    let px = &chain.levels[1].rgba8;
    assert_eq!(px[0], expected);
    assert_eq!(px[1], expected);
    assert_eq!(px[2], expected);
    assert_eq!(px[3], 255);
}

#[test]
fn odd_dimension_5x1_exact_polyphase_weights() {
    // Impulse at x = 4 (last texel) of a 5x1 strip.
    // Nvidia polyphase for 5 -> 2: bin 0 = (2/5, 2/5, 1/5), bin 1 = (1/5, 2/5, 2/5).
    let mut data = vec![0u8; 5 * 4];
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    data[16] = 255;
    data[17] = 255;
    data[18] = 255;

    let input = MipInput::new(5, 1, data).unwrap();
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: false,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    assert_eq!(chain.levels[1].width, 2);
    assert_eq!(chain.levels[1].height, 1);
    assert_eq!(chain.levels[1].rgba8[0], 0);
    assert_eq!(chain.levels[1].rgba8[4], f32_to_u8_round_half_up(2.0 / 5.0));
}

#[test]
fn premultiplied_alpha_prevents_transparent_color_bleed() {
    // Left half: opaque pure red (255, 0, 0, 255).
    // Right half: fully transparent pure green (0, 255, 0, 0) — hidden garbage color.
    let (w, h) = (8, 8);
    let mut data = Vec::with_capacity(w * h * 4);
    for _y in 0..h {
        for x in 0..w {
            if x < w / 2 {
                data.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                data.extend_from_slice(&[0, 255, 0, 0]);
            }
        }
    }
    let input = MipInput::new(w, h, data).unwrap();

    let cfg_premul = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: true,
        ..MipConfig::default()
    };
    let chain_premul = generate_mipmaps(&input, &cfg_premul).unwrap();
    // At 1x1, premultiplied average must remain pure red with alpha 128 — zero green bleed!
    let top_pm = &chain_premul.levels.last().unwrap().rgba8;
    assert_eq!(top_pm[0], 255);
    assert_eq!(top_pm[1], 0);
    assert_eq!(top_pm[2], 0);
    assert_eq!(top_pm[3], 128);

    // Non-premultiplied bleeds green from transparent texels.
    let cfg_straight = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: false,
        ..MipConfig::default()
    };
    let chain_straight = generate_mipmaps(&input, &cfg_straight).unwrap();
    let top_st = &chain_straight.levels.last().unwrap().rgba8;
    assert!(
        top_st[1] > 100,
        "straight mode should bleed green, got {}",
        top_st[1]
    );
}

#[test]
fn premultiplied_zero_alpha_outputs_zero_rgb() {
    // Fully transparent image with non-zero RGB junk.
    let input = solid_input(16, 16, [255, 128, 64, 0]);
    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: true,
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();
    // Level 0 preserves input verbatim; levels >= 1 must zero RGB when alpha is 0.
    for level in &chain.levels[1..] {
        for px in level.rgba8.as_chunks::<4>().0 {
            assert_eq!(px, &[0, 0, 0, 0]);
        }
    }
}

#[test]
fn kaiser_repeat_vs_clamp_differs_at_border() {
    // Strong left-to-right gradient: x=0 is black (0), x=w-1 is white (255).
    let (w, h) = (32, 32);
    let mut data = Vec::with_capacity(w * h * 4);
    for _y in 0..h {
        for x in 0..w {
            let v = f32_to_u8_round_half_up(x as f32 / (w - 1) as f32);
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let input = MipInput::new(w, h, data).unwrap();

    let cfg_clamp = MipConfig {
        filter: MipFilter::Kaiser {
            alpha: 4.0,
            width: 3.0,
        },
        srgb: false,
        wrap: WrapMode::Clamp,
        ..MipConfig::default()
    };
    let cfg_repeat = MipConfig {
        wrap: WrapMode::Repeat,
        ..cfg_clamp
    };

    let c_chain = generate_mipmaps(&input, &cfg_clamp).unwrap();
    let r_chain = generate_mipmaps(&input, &cfg_repeat).unwrap();

    // At level 1 (16x16), left edge (x=0) wraps white neighbors in Repeat mode,
    // so it must be noticeably brighter than Clamp mode.
    let clamp_left = c_chain.levels[1].rgba8[0];
    let repeat_left = r_chain.levels[1].rgba8[0];
    assert!(
        repeat_left > clamp_left + 10,
        "expected Repeat left border ({repeat_left}) brighter than Clamp ({clamp_left})"
    );
    // And right edge (x=15) wraps black neighbors in Repeat mode, so darker than Clamp.
    let right_off = 15 * 4;
    let clamp_right = c_chain.levels[1].rgba8[right_off];
    let repeat_right = r_chain.levels[1].rgba8[right_off];
    assert!(
        clamp_right > repeat_right + 10,
        "expected Clamp right border ({clamp_right}) brighter than Repeat ({repeat_right})"
    );
}

#[test]
fn kaiser_huge_alpha_remains_finite_and_valid() {
    let input = checkerboard_input(16, 16, [20, 40, 60, 255], [220, 200, 180, 255]);
    for &alpha in &[50.0_f32, 1_000.0_f32, 1e10_f32, f32::MAX] {
        let cfg = MipConfig {
            filter: MipFilter::Kaiser { alpha, width: 3.0 },
            srgb: true,
            ..MipConfig::default()
        };
        let chain = generate_mipmaps(&input, &cfg).unwrap();
        assert_eq!(chain.len(), 5);
        assert_eq!(chain.levels.last().unwrap().width, 1);
    }
}

#[test]
fn alpha_coverage_preserved_within_two_percent() {
    // 128x128 foliage-like cutout mask: circular opaque disk (~45% coverage) with soft rim.
    let (w, h) = (128, 128);
    let mut data = Vec::with_capacity(w * h * 4);
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let radius = w as f32 * 0.38;
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            // Thin ring + disk with soft falloff produces coverage drift without preservation.
            let t = ((radius + 3.0 - dist) / 6.0).clamp(0.0, 1.0);
            let a = f32_to_u8_round_half_up(t);
            data.extend_from_slice(&[80, 160, 60, a]);
        }
    }
    let input = MipInput::new(w, h, data).unwrap();
    let cutoff = 0.5_f32;
    let base_cov = coverage_fraction(&input.rgba8, cutoff);

    let cfg = MipConfig {
        filter: MipFilter::Box,
        srgb: true,
        premultiply_alpha: true,
        wrap: WrapMode::Clamp,
        preserve_alpha_coverage: Some(cutoff),
    };
    let chain = generate_mipmaps(&input, &cfg).unwrap();

    // Check levels down to 16x16 where discrete quantization step is <= 1/256 (< 0.4%).
    for level in &chain.levels[1..=3] {
        let cov = coverage_fraction(&level.rgba8, cutoff);
        assert!(
            (cov - base_cov).abs() <= 0.02,
            "level {}x{} coverage {cov:.4} drifted from base {base_cov:.4}",
            level.width,
            level.height
        );
    }
}

#[test]
fn alpha_coverage_rescues_thin_lines_across_mips() {
    // High-frequency smooth foliage-like peaks with varied alpha values across the texture.
    // Under box downsampling, peak alphas attenuate below the cutoff so coverage drops sharply
    // without preservation; binary-search alpha scaling restores coverage to within 2%.
    let (w, h) = (64, 64);
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let fx = (x as f32 + 0.5) * 1.15;
            let fy = (y as f32 + 0.5) * 1.15;
            let peak = (0.5 + 0.5 * fx.cos()) * (0.5 + 0.5 * fy.cos());
            let a = f32_to_u8_round_half_up(peak * peak);
            data.extend_from_slice(&[40, 180, 40, a]);
        }
    }
    let input = MipInput::new(w, h, data).unwrap();
    let cutoff = 0.5_f32;
    let base_cov = coverage_fraction(&input.rgba8, cutoff);

    let cfg_no = MipConfig {
        filter: MipFilter::Box,
        srgb: false,
        preserve_alpha_coverage: None,
        ..MipConfig::default()
    };
    let cfg_yes = MipConfig {
        preserve_alpha_coverage: Some(cutoff),
        ..cfg_no
    };
    let c_no = generate_mipmaps(&input, &cfg_no).unwrap();
    let c_yes = generate_mipmaps(&input, &cfg_yes).unwrap();

    let cov_no_l1 = coverage_fraction(&c_no.levels[1].rgba8, cutoff);
    let cov_yes_l1 = coverage_fraction(&c_yes.levels[1].rgba8, cutoff);
    assert!(
        cov_no_l1 < base_cov - 0.03,
        "test fixture should lose coverage without preservation: base={base_cov:.3}, no={cov_no_l1:.3}"
    );
    assert!(
        (cov_yes_l1 - base_cov).abs() < (cov_no_l1 - base_cov).abs(),
        "coverage preservation should improve match: base={base_cov:.3}, yes={cov_yes_l1:.3}, no={cov_no_l1:.3}"
    );
    assert!(
        (cov_yes_l1 - base_cov).abs() <= 0.02,
        "level 1 coverage {cov_yes_l1:.4} vs base {base_cov:.4}"
    );
}

#[test]
fn determinism_identical_runs_byte_for_byte() {
    let (w, h) = (35, 27);
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            data.push(((x * 73 + y * 19) % 256) as u8);
            data.push(((x * 31 + y * 53) % 256) as u8);
            data.push(((x * 17 + y * 97) % 256) as u8);
            data.push(((x * 41 + y * 23) % 256) as u8);
        }
    }
    let input = MipInput::new(w, h, data).unwrap();
    let cfg = MipConfig {
        filter: MipFilter::Kaiser {
            alpha: 4.0,
            width: 3.0,
        },
        srgb: true,
        premultiply_alpha: true,
        wrap: WrapMode::Repeat,
        preserve_alpha_coverage: Some(0.4),
    };
    let a = generate_mipmaps(&input, &cfg).unwrap();
    let b = generate_mipmaps(&input, &cfg).unwrap();
    assert_eq!(a, b);
}

#[test]
fn invalid_dimensions_rejected() {
    assert_eq!(
        MipInput::new(0, 4, vec![]),
        Err(MipError::InvalidDimensions {
            width: 0,
            height: 4
        })
    );
    assert_eq!(
        MipInput::new(4, 0, vec![]),
        Err(MipError::InvalidDimensions {
            width: 4,
            height: 0
        })
    );
    assert_eq!(
        MipInput::new(MAX_MIP_DIM + 1, 1, vec![]),
        Err(MipError::InvalidDimensions {
            width: MAX_MIP_DIM + 1,
            height: 1
        })
    );
    assert_eq!(
        MipInput::new(1, usize::MAX, vec![]),
        Err(MipError::InvalidDimensions {
            width: 1,
            height: usize::MAX
        })
    );
}

#[test]
fn invalid_buffer_length_rejected() {
    let err = MipInput::new(4, 4, vec![0u8; 4 * 4 * 4 - 1]).unwrap_err();
    assert_eq!(
        err,
        MipError::LengthMismatch {
            expected: 64,
            actual: 63
        }
    );
    let raw = MipInput {
        width: 2,
        height: 2,
        rgba8: vec![0u8; 20],
    };
    assert_eq!(
        generate_mipmaps(&raw, &MipConfig::default()),
        Err(MipError::LengthMismatch {
            expected: 16,
            actual: 20
        })
    );
}

#[test]
fn invalid_kaiser_params_rejected() {
    let input = solid_input(4, 4, [128, 128, 128, 255]);
    for &bad in &[0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let cfg_alpha = MipConfig {
            filter: MipFilter::Kaiser {
                alpha: bad,
                width: 3.0,
            },
            ..MipConfig::default()
        };
        assert_eq!(
            generate_mipmaps(&input, &cfg_alpha),
            Err(MipError::InvalidKaiserAlpha),
            "alpha={bad}"
        );

        let cfg_width = MipConfig {
            filter: MipFilter::Kaiser {
                alpha: 4.0,
                width: bad,
            },
            ..MipConfig::default()
        };
        assert_eq!(
            generate_mipmaps(&input, &cfg_width),
            Err(MipError::InvalidKaiserWidth),
            "width={bad}"
        );
    }
}

#[test]
fn kaiser_width_above_max_rejected_and_max_accepted() {
    let input = checkerboard_input(8, 8, [20, 40, 60, 255], [220, 200, 180, 255]);
    for &bad in &[
        MAX_KAISER_WIDTH.next_up(),
        MAX_KAISER_WIDTH + 1.0,
        1e6_f32,
        f32::MAX,
    ] {
        let cfg = MipConfig {
            filter: MipFilter::Kaiser {
                alpha: 4.0,
                width: bad,
            },
            ..MipConfig::default()
        };
        assert_eq!(
            generate_mipmaps(&input, &cfg),
            Err(MipError::InvalidKaiserWidth),
            "width={bad}"
        );
    }

    let cfg_max = MipConfig {
        filter: MipFilter::Kaiser {
            alpha: 4.0,
            width: MAX_KAISER_WIDTH,
        },
        ..MipConfig::default()
    };
    let chain = generate_mipmaps(&input, &cfg_max).expect("MAX_KAISER_WIDTH should be accepted");
    assert_eq!(chain.len(), 4);
    assert_eq!(chain.levels.last().unwrap().width, 1);
    assert_eq!(chain.levels.last().unwrap().height, 1);
}

#[test]
fn invalid_alpha_coverage_cutoff_rejected() {
    let input = solid_input(4, 4, [128, 128, 128, 255]);
    for &bad in &[-0.01_f32, 1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let cfg = MipConfig {
            preserve_alpha_coverage: Some(bad),
            ..MipConfig::default()
        };
        assert_eq!(
            generate_mipmaps(&input, &cfg),
            Err(MipError::InvalidAlphaCoverageCutoff),
            "cutoff={bad}"
        );
    }
}

#[test]
fn mip_level_count_zero_on_zero_dims() {
    assert_eq!(mip_level_count(0, 16), 0);
    assert_eq!(mip_level_count(16, 0), 0);
    assert_eq!(mip_level_count(0, 0), 0);
}

#[test]
fn chain_helpers_and_error_display() {
    let input = solid_input(8, 4, [10, 20, 30, 40]);
    let chain = generate_mipmaps(&input, &MipConfig::default()).unwrap();
    assert!(!chain.is_empty());
    assert_eq!(chain.len(), 4);
    assert!(chain.level(0).is_some());
    assert!(chain.level(3).is_some());
    assert!(chain.level(4).is_none());

    // Ensure all error variants format cleanly.
    let errs = [
        MipError::InvalidDimensions {
            width: 0,
            height: 8,
        },
        MipError::BufferOverflow,
        MipError::LengthMismatch {
            expected: 16,
            actual: 8,
        },
        MipError::InvalidKaiserAlpha,
        MipError::InvalidKaiserWidth,
        MipError::InvalidAlphaCoverageCutoff,
    ];
    for e in errs {
        assert!(!e.to_string().is_empty());
    }
}
