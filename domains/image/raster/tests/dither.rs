use raster::dither::{
    DitherError, DitherImage, DitherMethod, DitherOptions, Palette, Quantizer, bayer_matrix, dither,
};

fn solid_image(width: u32, height: u32, channels: u8, pixel: &[f32]) -> DitherImage {
    assert_eq!(pixel.len(), usize::from(channels));
    let mut data = Vec::with_capacity((width * height) as usize * usize::from(channels));
    for _ in 0..(width * height) {
        data.extend_from_slice(pixel);
    }
    DitherImage {
        width,
        height,
        channels,
        data,
    }
}

fn gradient_image(width: u32, height: u32, channels: u8) -> DitherImage {
    let ch = usize::from(channels);
    let mut data = Vec::with_capacity((width * height) as usize * ch);
    for y in 0..height {
        for x in 0..width {
            let t = if width > 1 {
                x as f32 / (width - 1) as f32
            } else {
                0.5
            };
            let v = if height > 1 {
                y as f32 / (height - 1) as f32
            } else {
                0.5
            };
            match channels {
                1 => data.push(t),
                2 => data.extend_from_slice(&[t, v]),
                3 => data.extend_from_slice(&[t, v, 0.5 * (t + v)]),
                4 => data.extend_from_slice(&[t, v, 1.0 - t, v]),
                _ => panic!("invalid channels"),
            }
        }
    }
    DitherImage {
        width,
        height,
        channels,
        data,
    }
}

fn fnv1a_hash(values: &[f32]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &v in values {
        for byte in v.to_bits().to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len() as f32
}

fn bw_palette() -> Palette {
    Palette {
        colors: vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]],
    }
}

fn assert_all_exact_levels(data: &[f32], levels: u8) {
    let max_idx = (levels - 1) as f32;
    let valid: Vec<f32> = (0..levels).map(|k| k as f32 / max_idx).collect();
    for &v in data {
        assert!(
            valid.contains(&v),
            "sample {v} is not an exact level value for levels={levels}"
        );
    }
}

#[test]
fn bayer_2_4_8_permutation_and_normalization() {
    for n in [2u8, 4, 8] {
        let m = bayer_matrix(n).expect("valid bayer size");
        let count = usize::from(n) * usize::from(n);
        assert_eq!(m.len(), count);
        let denom = count as f32;
        let mut seen = vec![false; count];
        for &val in &m {
            let scaled = val * denom - 0.5;
            let rounded = scaled.round();
            assert!(
                (scaled - rounded).abs() < 1e-6,
                "non-integer rank for {val}"
            );
            let idx = rounded as usize;
            assert!(idx < count);
            assert!(!seen[idx], "duplicate Bayer entry {idx} for n={n}");
            seen[idx] = true;
            assert!((val - (idx as f32 + 0.5) / denom).abs() < 1e-7);
        }
        assert!(seen.into_iter().all(|b| b));
    }
}

#[test]
fn bayer_2_known_values() {
    let m = bayer_matrix(2).unwrap();
    assert_eq!(m, vec![0.125, 0.625, 0.875, 0.375]);
}

#[test]
fn bayer_rejects_invalid_sizes() {
    for bad in [0u8, 1, 3, 5, 6, 7, 16, 255] {
        assert_eq!(
            bayer_matrix(bad),
            Err(DitherError::InvalidBayerSize { size: bad })
        );
    }
}

#[test]
fn floyd_steinberg_50_percent_gray_half_density() {
    let img = solid_image(128, 128, 1, &[0.5]);
    let out = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &Quantizer::Levels(2),
        DitherOptions {
            serpentine: true,
            levels_per_channel: None,
        },
    )
    .unwrap();
    assert!(out.indices.is_none());
    assert_all_exact_levels(&out.data, 2);
    let density = mean(&out.data);
    assert!(
        (density - 0.5).abs() < 0.02,
        "expected ~0.5 density, got {density}"
    );
}

#[test]
fn bw_palette_produces_indices_and_exact_colors() {
    let img = gradient_image(32, 16, 3);
    let pal = bw_palette();
    let out = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &Quantizer::Palette(pal.clone()),
        DitherOptions::default(),
    )
    .unwrap();
    let indices = out.indices.expect("palette mode must return indices");
    assert_eq!(indices.len(), 32 * 16);
    for (px, &idx) in indices.iter().enumerate() {
        let color = pal.colors[usize::from(idx)];
        assert_eq!(&out.data[px * 3..px * 3 + 3], &color[0..3]);
    }
}

#[test]
fn serpentine_and_raster_both_valid_and_differ() {
    let img = solid_image(64, 64, 1, &[0.37]);
    let q = Quantizer::Levels(2);
    let raster = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &q,
        DitherOptions {
            serpentine: false,
            levels_per_channel: None,
        },
    )
    .unwrap();
    let serp = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &q,
        DitherOptions {
            serpentine: true,
            levels_per_channel: None,
        },
    )
    .unwrap();
    assert_all_exact_levels(&raster.data, 2);
    assert_all_exact_levels(&serp.data, 2);
    assert!((mean(&raster.data) - 0.37).abs() < 0.05);
    assert!((mean(&serp.data) - 0.37).abs() < 0.05);
    assert_ne!(raster.data, serp.data);
}

#[test]
fn atkinson_exhibits_expected_energy_loss() {
    // Atkinson only propagates 6/8 of the quantization error. On a flat 0.25 gray
    // image with 2 levels, it systematically biases output darker than true mean,
    // unlike full-energy Floyd-Steinberg which tracks 0.25 closely.
    let img = solid_image(128, 128, 1, &[0.25]);
    let q = Quantizer::Levels(2);
    let opts = DitherOptions {
        serpentine: true,
        levels_per_channel: None,
    };
    let atk = dither(&img, DitherMethod::Atkinson, &q, opts).unwrap();
    let fs = dither(&img, DitherMethod::FloydSteinberg, &q, opts).unwrap();
    assert_all_exact_levels(&atk.data, 2);
    let atk_mean = mean(&atk.data);
    let fs_mean = mean(&fs.data);
    assert!(
        (fs_mean - 0.25).abs() < 0.02,
        "FS mean should stay near 0.25, got {fs_mean}"
    );
    assert!(
        atk_mean < fs_mean - 0.05,
        "expected Atkinson energy loss below FS: atk={atk_mean}, fs={fs_mean}"
    );
    assert!(atk_mean > 0.0, "Atkinson should still emit some white dots");
}

#[test]
fn palette_nearest_tie_goes_to_lowest_index() {
    let img = solid_image(4, 1, 3, &[0.5, 0.5, 0.5]);
    let bw = Palette {
        colors: vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]],
    };
    let wb = Palette {
        colors: vec![[1.0, 1.0, 1.0, 1.0], [0.0, 0.0, 0.0, 1.0]],
    };
    let out_bw = dither(
        &img,
        DitherMethod::Threshold,
        &Quantizer::Palette(bw),
        DitherOptions::default(),
    )
    .unwrap();
    let out_wb = dither(
        &img,
        DitherMethod::Threshold,
        &Quantizer::Palette(wb),
        DitherOptions::default(),
    )
    .unwrap();
    assert_eq!(out_bw.indices.unwrap(), vec![0, 0, 0, 0]);
    assert!(out_bw.data.iter().all(|&v| v == 0.0));
    assert_eq!(out_wb.indices.unwrap(), vec![0, 0, 0, 0]);
    assert!(out_wb.data.iter().all(|&v| v == 1.0));
}

#[test]
fn constant_image_at_exact_level_is_unchanged_for_all_methods() {
    let levels = 5u8;
    let exact = 3.0 / 4.0;
    let img = solid_image(16, 16, 3, &[exact, 0.0, 1.0]);
    let methods = [
        DitherMethod::FloydSteinberg,
        DitherMethod::JarvisJudiceNinke,
        DitherMethod::Atkinson,
        DitherMethod::Sierra2,
        DitherMethod::Bayer(2),
        DitherMethod::Bayer(4),
        DitherMethod::Bayer(8),
        DitherMethod::Threshold,
    ];
    for method in methods {
        let out = dither(
            &img,
            method,
            &Quantizer::Levels(levels),
            DitherOptions {
                serpentine: true,
                levels_per_channel: None,
            },
        )
        .unwrap();
        assert_eq!(
            out.data, img.data,
            "exact level image changed for method {method:?}"
        );
    }
}

#[test]
fn mean_intensity_preserved_within_one_over_levels() {
    let levels = 4u8;
    let tolerance = 1.0 / f32::from(levels);
    let img = solid_image(64, 64, 1, &[0.41]);
    let methods = [
        DitherMethod::FloydSteinberg,
        DitherMethod::JarvisJudiceNinke,
        DitherMethod::Atkinson,
        DitherMethod::Sierra2,
        DitherMethod::Bayer(2),
        DitherMethod::Bayer(4),
        DitherMethod::Bayer(8),
    ];
    for method in methods {
        let out = dither(
            &img,
            method,
            &Quantizer::Levels(levels),
            DitherOptions {
                serpentine: true,
                levels_per_channel: None,
            },
        )
        .unwrap();
        assert_all_exact_levels(&out.data, levels);
        let m = mean(&out.data);
        assert!(
            (m - 0.41).abs() <= tolerance,
            "method {method:?} mean {m} outside tolerance {tolerance}"
        );
    }
}

#[test]
fn one_by_one_image_all_methods_and_quantizers() {
    let img = solid_image(1, 1, 4, &[0.7, 0.2, 0.9, 0.4]);
    let methods = [
        DitherMethod::FloydSteinberg,
        DitherMethod::JarvisJudiceNinke,
        DitherMethod::Atkinson,
        DitherMethod::Sierra2,
        DitherMethod::Bayer(2),
        DitherMethod::Bayer(4),
        DitherMethod::Bayer(8),
        DitherMethod::Threshold,
    ];
    for method in methods {
        let out_levels = dither(
            &img,
            method,
            &Quantizer::Levels(2),
            DitherOptions::default(),
        )
        .expect("1x1 levels");
        assert_eq!(out_levels.data.len(), 4);
        assert_all_exact_levels(&out_levels.data[0..3], 2);
        assert_eq!(out_levels.data[3], 0.4);

        let out_pal = dither(
            &img,
            method,
            &Quantizer::Palette(bw_palette()),
            DitherOptions::default(),
        )
        .expect("1x1 palette");
        assert_eq!(out_pal.indices.unwrap().len(), 1);
        assert_eq!(out_pal.data[3], 0.4);
    }
}

#[test]
fn alpha_passed_through_for_levels_and_opaque_palette() {
    let img = DitherImage {
        width: 4,
        height: 4,
        channels: 4,
        data: (0..16)
            .flat_map(|i| {
                let a = i as f32 / 15.0;
                [0.33, 0.66, 0.5, a]
            })
            .collect(),
    };
    let out_levels = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &Quantizer::Levels(2),
        DitherOptions::default(),
    )
    .unwrap();
    for px in 0..16 {
        assert_eq!(out_levels.data[px * 4 + 3], img.data[px * 4 + 3]);
    }
    let out_pal = dither(
        &img,
        DitherMethod::FloydSteinberg,
        &Quantizer::Palette(bw_palette()),
        DitherOptions::default(),
    )
    .unwrap();
    for px in 0..16 {
        assert_eq!(out_pal.data[px * 4 + 3], img.data[px * 4 + 3]);
    }
}

#[test]
fn translucent_palette_quantizes_alpha_channel() {
    let pal = Palette {
        colors: vec![[0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]],
    };
    let img = DitherImage {
        width: 2,
        height: 1,
        channels: 4,
        data: vec![0.1, 0.1, 0.1, 0.2, 0.9, 0.9, 0.9, 0.8],
    };
    let out = dither(
        &img,
        DitherMethod::Threshold,
        &Quantizer::Palette(pal),
        DitherOptions::default(),
    )
    .unwrap();
    assert_eq!(out.indices.unwrap(), vec![0, 1]);
    assert_eq!(out.data, vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
}

#[test]
fn grayscale_alpha_channels_2_preserves_alpha_when_opaque_palette() {
    let img = DitherImage {
        width: 4,
        height: 2,
        channels: 2,
        data: vec![
            0.2, 0.1, 0.4, 0.3, 0.6, 0.5, 0.8, 0.7, 0.3, 0.9, 0.5, 0.2, 0.7, 0.4, 0.9, 0.6,
        ],
    };
    let out = dither(
        &img,
        DitherMethod::Sierra2,
        &Quantizer::Palette(bw_palette()),
        DitherOptions::default(),
    )
    .unwrap();
    for px in 0..8 {
        let g = out.data[px * 2];
        assert!(g == 0.0 || g == 1.0);
        assert_eq!(out.data[px * 2 + 1], img.data[px * 2 + 1]);
    }
}

#[test]
fn translucent_palette_quantizes_grayscale_alpha() {
    let pal = Palette {
        colors: vec![[0.0, 0.0, 0.0, 0.25], [1.0, 1.0, 1.0, 0.75]],
    };
    let img = DitherImage {
        width: 2,
        height: 1,
        channels: 2,
        data: vec![0.1, 0.2, 0.9, 0.8],
    };
    let out = dither(
        &img,
        DitherMethod::Threshold,
        &Quantizer::Palette(pal),
        DitherOptions::default(),
    )
    .unwrap();
    assert_eq!(out.indices.unwrap(), vec![0, 1]);
    assert_eq!(out.data, vec![0.0, 0.25, 1.0, 0.75]);
}

#[test]
fn determinism_hash_stable_across_runs() {
    let img = gradient_image(37, 29, 3);
    let q = Quantizer::Levels(3);
    let opts = DitherOptions {
        serpentine: true,
        levels_per_channel: None,
    };
    let methods = [
        DitherMethod::FloydSteinberg,
        DitherMethod::JarvisJudiceNinke,
        DitherMethod::Atkinson,
        DitherMethod::Sierra2,
        DitherMethod::Bayer(4),
    ];
    for method in methods {
        let a = dither(&img, method, &q, opts).unwrap();
        let b = dither(&img, method, &q, opts).unwrap();
        assert_eq!(fnv1a_hash(&a.data), fnv1a_hash(&b.data));
        assert_eq!(a.data, b.data);
    }
}

#[test]
fn bayer_ordered_dither_50_percent_gray_exact_half() {
    let img = solid_image(16, 16, 1, &[0.5]);
    for n in [2u8, 4, 8] {
        let out = dither(
            &img,
            DitherMethod::Bayer(n),
            &Quantizer::Levels(2),
            DitherOptions::default(),
        )
        .unwrap();
        assert_all_exact_levels(&out.data, 2);
        let ones = out.data.iter().filter(|&&v| v == 1.0).count();
        assert_eq!(
            ones, 128,
            "Bayer({n}) on 16x16 50% gray should yield 128 ones"
        );
    }
}

#[test]
fn bayer_palette_mode_produces_exact_palette_colors() {
    let pal = Palette {
        colors: vec![
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    };
    let img = gradient_image(24, 24, 3);
    let out = dither(
        &img,
        DitherMethod::Bayer(4),
        &Quantizer::Palette(pal.clone()),
        DitherOptions::default(),
    )
    .unwrap();
    let indices = out.indices.unwrap();
    assert_eq!(indices.len(), 24 * 24);
    for (px, &idx) in indices.iter().enumerate() {
        let c = pal.colors[usize::from(idx)];
        assert_eq!(&out.data[px * 3..px * 3 + 3], &c[0..3]);
    }
}

#[test]
fn rejects_zero_dimensions() {
    let q = Quantizer::Levels(2);
    let zero_w = DitherImage {
        width: 0,
        height: 4,
        channels: 1,
        data: vec![],
    };
    let zero_h = DitherImage {
        width: 4,
        height: 0,
        channels: 1,
        data: vec![],
    };
    assert_eq!(
        dither(
            &zero_w,
            DitherMethod::Threshold,
            &q,
            DitherOptions::default()
        ),
        Err(DitherError::ZeroDimension {
            width: 0,
            height: 4
        })
    );
    assert_eq!(
        dither(
            &zero_h,
            DitherMethod::Threshold,
            &q,
            DitherOptions::default()
        ),
        Err(DitherError::ZeroDimension {
            width: 4,
            height: 0
        })
    );
}

#[test]
fn rejects_invalid_channels_and_length_mismatch() {
    let q = Quantizer::Levels(2);
    for ch in [0u8, 5, 255] {
        let img = DitherImage {
            width: 2,
            height: 2,
            channels: ch,
            data: vec![],
        };
        assert_eq!(
            dither(&img, DitherMethod::Threshold, &q, DitherOptions::default()),
            Err(DitherError::InvalidChannels { channels: ch })
        );
    }
    let bad_len = DitherImage {
        width: 2,
        height: 2,
        channels: 3,
        data: vec![0.0; 11],
    };
    assert_eq!(
        dither(
            &bad_len,
            DitherMethod::Threshold,
            &q,
            DitherOptions::default()
        ),
        Err(DitherError::DataLengthMismatch {
            expected: 12,
            actual: 11
        })
    );
}

#[test]
fn rejects_non_finite_and_out_of_range_samples() {
    let q = Quantizer::Levels(2);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.001, 1.001] {
        let img = DitherImage {
            width: 2,
            height: 1,
            channels: 1,
            data: vec![0.5, bad],
        };
        let err = dither(&img, DitherMethod::Threshold, &q, DitherOptions::default()).unwrap_err();
        assert!(
            matches!(err, DitherError::InvalidSample { index: 1, .. }),
            "unexpected error for {bad}: {err:?}"
        );
    }
}

#[test]
fn rejects_empty_oversized_and_invalid_palettes() {
    let img = solid_image(2, 2, 3, &[0.5, 0.5, 0.5]);
    let empty = Quantizer::Palette(Palette { colors: vec![] });
    assert_eq!(
        dither(
            &img,
            DitherMethod::Threshold,
            &empty,
            DitherOptions::default()
        ),
        Err(DitherError::EmptyPalette)
    );
    let too_large = Quantizer::Palette(Palette {
        colors: vec![[0.0, 0.0, 0.0, 1.0]; 65_537],
    });
    assert_eq!(
        dither(
            &img,
            DitherMethod::Threshold,
            &too_large,
            DitherOptions::default()
        ),
        Err(DitherError::PaletteTooLarge { len: 65_537 })
    );
    let bad_entry = Quantizer::Palette(Palette {
        colors: vec![[0.0, 0.0, 0.0, 1.0], [0.5, f32::NAN, 0.5, 1.0]],
    });
    let err = dither(
        &img,
        DitherMethod::Threshold,
        &bad_entry,
        DitherOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        DitherError::InvalidPaletteSample {
            entry: 1,
            channel: 1,
            ..
        }
    ));
}

#[test]
fn palette_at_exact_65536_limit_is_accepted() {
    let img = solid_image(1, 1, 3, &[1.0, 1.0, 1.0]);
    let mut colors = vec![[0.0, 0.0, 0.0, 1.0]; 65_536];
    colors[65_535] = [1.0, 1.0, 1.0, 1.0];
    let out = dither(
        &img,
        DitherMethod::Threshold,
        &Quantizer::Palette(Palette { colors }),
        DitherOptions::default(),
    )
    .unwrap();
    assert_eq!(out.indices.unwrap(), vec![65_535]);
    assert_eq!(out.data, vec![1.0, 1.0, 1.0]);
}

#[test]
fn rejects_levels_below_two_and_invalid_bayer_method() {
    let img = solid_image(2, 2, 1, &[0.5]);
    for bad in [0u8, 1] {
        assert_eq!(
            dither(
                &img,
                DitherMethod::Threshold,
                &Quantizer::Levels(bad),
                DitherOptions::default()
            ),
            Err(DitherError::InvalidLevels { levels: bad })
        );
        assert_eq!(
            dither(
                &img,
                DitherMethod::Threshold,
                &Quantizer::Levels(4),
                DitherOptions {
                    serpentine: false,
                    levels_per_channel: Some(bad),
                }
            ),
            Err(DitherError::InvalidLevels { levels: bad })
        );
    }
    assert_eq!(
        dither(
            &img,
            DitherMethod::Bayer(3),
            &Quantizer::Levels(2),
            DitherOptions::default()
        ),
        Err(DitherError::InvalidBayerSize { size: 3 })
    );
}
