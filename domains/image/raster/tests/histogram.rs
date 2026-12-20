use raster::histogram::{
    HistError, Histogram, apply_lut, equalize_lut, otsu_threshold, stretch_lut,
};

#[test]
fn constant_image_histogram() {
    let pixels = vec![73u8; 64];
    let h = Histogram::from_u8(&pixels).expect("non-empty constant image");
    assert_eq!(h.total, 64);
    for (bin, &count) in h.bins.iter().enumerate() {
        if bin == 73 {
            assert_eq!(count, 64);
        } else {
            assert_eq!(count, 0);
        }
    }
}

#[test]
fn ramp_0_to_255_histogram() {
    let pixels: Vec<u8> = (0..=255).collect();
    let h = Histogram::from_u8(&pixels).expect("ramp 0..=255");
    assert_eq!(h.total, 256);
    assert!(h.bins.iter().all(|&c| c == 1));
}

#[test]
fn total_and_bin_sum_agree() {
    let pixels: Vec<u8> = (0..1024).map(|i| ((i * 37 + 13) % 256) as u8).collect();
    let h = Histogram::from_u8(&pixels).expect("pseudo-random pattern");
    let sum: u64 = h.bins.iter().sum();
    assert_eq!(sum, h.total);
    assert_eq!(h.total, 1024);
}

#[test]
fn cdf_monotone_and_final_value() {
    let pixels = [10u8, 10, 50, 120, 120, 120, 240];
    let h = Histogram::from_u8(&pixels).expect("valid pixels");
    let cdf = h.cdf();
    for pair in cdf.windows(2) {
        assert!(pair[0] <= pair[1], "CDF must be monotone non-decreasing");
    }
    assert_eq!(cdf[0], 0);
    assert_eq!(cdf[9], 0);
    assert_eq!(cdf[10], 2);
    assert_eq!(cdf[50], 3);
    assert_eq!(cdf[120], 6);
    assert_eq!(cdf[240], 7);
    assert_eq!(cdf[255], h.total);
}

#[test]
fn mean_of_known_set() {
    let pixels = [0u8, 100, 200, 200];
    let h = Histogram::from_u8(&pixels).expect("known set");
    assert!((h.mean() - 125.0).abs() < 1e-12);

    let ramp: Vec<u8> = (0..=255).collect();
    let h_ramp = Histogram::from_u8(&ramp).expect("ramp");
    assert!((h_ramp.mean() - 127.5).abs() < 1e-12);
}

#[test]
fn percentile_0_50_and_100() {
    let pixels = [20u8, 40, 60, 80, 100];
    let h = Histogram::from_u8(&pixels).expect("five values");
    assert_eq!(h.percentile(0.0), Ok(20));
    assert_eq!(h.percentile(50.0), Ok(60));
    assert_eq!(h.percentile(100.0), Ok(100));

    let ramp: Vec<u8> = (0..=255).collect();
    let h_ramp = Histogram::from_u8(&ramp).expect("ramp");
    assert_eq!(h_ramp.percentile(0.0), Ok(0));
    assert_eq!(h_ramp.percentile(50.0), Ok(127));
    assert_eq!(h_ramp.percentile(100.0), Ok(255));
}

#[test]
fn percentile_out_of_range_errors() {
    let h = Histogram::from_u8(&[10, 20, 30]).expect("valid");
    for bad in [
        -0.001,
        -100.0,
        100.001,
        150.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(
            h.percentile(bad),
            Err(HistError::PercentileOutOfRange),
            "expected PercentileOutOfRange for p={bad}"
        );
    }
}

#[test]
fn rgba_luma_pure_r_g_b_white_and_black() {
    // Rec.709 integer luma: (54*R + 183*G + 19*B + 128) >> 8
    // Pure R (255,0,0):   (54*255 + 128) >> 8 = 13898 >> 8 = 54
    // Pure G (0,255,0):   (183*255 + 128) >> 8 = 46793 >> 8 = 182
    // Pure B (0,0,255):   (19*255 + 128) >> 8 = 4973 >> 8 = 19
    // White  (255,255,255): (256*255 + 128) >> 8 = 65408 >> 8 = 255
    // Black  (0,0,0):     128 >> 8 = 0
    let cases: &[([u8; 4], u8)] = &[
        ([255, 0, 0, 255], 54),
        ([0, 255, 0, 128], 182),
        ([0, 0, 255, 0], 19),
        ([255, 255, 255, 255], 255),
        ([0, 0, 0, 64], 0),
    ];

    for &(rgba, expected_luma) in cases {
        let h = Histogram::from_rgba8_luma(&rgba).expect("single RGBA pixel");
        assert_eq!(h.total, 1);
        assert_eq!(h.bins[usize::from(expected_luma)], 1);
        assert_eq!(h.min_max(), (expected_luma, expected_luma));
    }

    let combined: Vec<u8> = cases
        .iter()
        .flat_map(|(px, _)| px.iter().copied())
        .collect();
    let h_all = Histogram::from_rgba8_luma(&combined).expect("5 RGBA pixels");
    assert_eq!(h_all.total, 5);
    assert_eq!(h_all.bins.iter().sum::<u64>(), 5);
    for &(_, expected_luma) in cases {
        assert_eq!(h_all.bins[usize::from(expected_luma)], 1);
    }
}

#[test]
fn rgba_bad_length_errors() {
    for bad_len in [1usize, 2, 3, 5, 6, 7, 9] {
        let buf = vec![0u8; bad_len];
        assert_eq!(
            Histogram::from_rgba8_luma(&buf),
            Err(HistError::BadLength),
            "len={bad_len} should fail with BadLength"
        );
    }
}

#[test]
fn empty_input_errors() {
    assert_eq!(Histogram::from_u8(&[]), Err(HistError::Empty));
    assert_eq!(Histogram::from_rgba8_luma(&[]), Err(HistError::Empty));
}

#[test]
fn equalize_lut_is_monotone_non_decreasing() {
    let mut pixels = Vec::new();
    pixels.extend(std::iter::repeat_n(30u8, 40));
    pixels.extend(std::iter::repeat_n(35u8, 120));
    pixels.extend(std::iter::repeat_n(90u8, 15));
    pixels.extend(std::iter::repeat_n(180u8, 25));
    pixels.extend(std::iter::repeat_n(220u8, 10));

    let h = Histogram::from_u8(&pixels).expect("skewed histogram");
    let lut = equalize_lut(&h);
    for pair in lut.windows(2) {
        assert!(
            pair[0] <= pair[1],
            "equalize_lut must be monotone non-decreasing"
        );
    }
}

#[test]
fn single_value_image_gives_identity_lut() {
    for value in [0u8, 1, 127, 200, 255] {
        let pixels = vec![value; 32];
        let h = Histogram::from_u8(&pixels).expect("constant image");
        let lut = equalize_lut(&h);
        for (i, &mapped) in lut.iter().enumerate() {
            assert_eq!(
                mapped, i as u8,
                "expected identity LUT for constant {value}"
            );
        }
    }
}

#[test]
fn uniform_full_range_equalize_lut_near_identity() {
    let mut pixels = Vec::with_capacity(256 * 4);
    for _ in 0..4 {
        pixels.extend(0u8..=255);
    }
    let h = Histogram::from_u8(&pixels).expect("uniform full-range");
    let lut = equalize_lut(&h);
    for (i, &mapped) in lut.iter().enumerate() {
        let diff = mapped.abs_diff(i as u8);
        assert!(
            diff <= 1,
            "uniform full-range LUT entry {i} mapped to {mapped} (diff {diff} > 1)"
        );
    }
}

#[test]
fn low_contrast_image_equalized_to_span_0_255() {
    let mut pixels: Vec<u8> = (100u8..=140).cycle().take(410).collect();
    let h = Histogram::from_u8(&pixels).expect("low contrast");
    assert_eq!(h.min_max(), (100, 140));

    let lut = equalize_lut(&h);
    apply_lut(&mut pixels, &lut);

    let h_eq = Histogram::from_u8(&pixels).expect("equalized");
    assert_eq!(h_eq.min_max(), (0, 255));
}

#[test]
fn apply_lut_transforms_pixels_in_place() {
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = 255 - (i as u8);
    }
    let mut pixels = vec![0u8, 1, 127, 128, 254, 255];
    apply_lut(&mut pixels, &lut);
    assert_eq!(pixels, vec![255, 254, 128, 127, 1, 0]);

    // Empty slice is a safe no-op.
    let mut empty: Vec<u8> = Vec::new();
    apply_lut(&mut empty, &lut);
    assert!(empty.is_empty());
}

#[test]
fn otsu_bimodal_clusters_40_and_200() {
    let mut pixels = Vec::new();
    // Cluster centered at 40 (34..=46 with triangular weights peaking at 40)
    for offset in -6i16..=6 {
        let v = (40 + offset) as u8;
        let weight = (7 - offset.abs()) as usize * 10;
        pixels.extend(std::iter::repeat_n(v, weight));
    }
    // Cluster centered at 200 (194..=206 with triangular weights peaking at 200)
    for offset in -6i16..=6 {
        let v = (200 + offset) as u8;
        let weight = (7 - offset.abs()) as usize * 10;
        pixels.extend(std::iter::repeat_n(v, weight));
    }

    let h = Histogram::from_u8(&pixels).expect("bimodal 40/200");
    let t = otsu_threshold(&h);
    assert!(
        t > 40 && t < 200,
        "Otsu threshold {t} must lie strictly between modes 40 and 200"
    );
    // Every pixel in cluster 1 is <= t and every pixel in cluster 2 is > t.
    assert!(
        (46..194).contains(&t),
        "threshold {t} should cleanly separate clusters"
    );
}

#[test]
fn otsu_two_value_image() {
    let mut pixels = Vec::new();
    pixels.extend(std::iter::repeat_n(50u8, 120));
    pixels.extend(std::iter::repeat_n(210u8, 80));

    let h = Histogram::from_u8(&pixels).expect("two-value image");
    let t = otsu_threshold(&h);
    // All t in 50..210 produce the exact same optimal split; lowest tie-break selects 50.
    assert_eq!(t, 50);
    // Threshold separates the two classes: 50 <= t < 210.
    assert!((50..210).contains(&t));
}

#[test]
fn otsu_tie_determinism_picks_lowest_threshold() {
    // Symmetric 3-peak distribution {11: 10, 100: 20, 189: 10}:
    // Splitting at t=11 (C0={11}, C1={100,189}) and t=100 (C0={11,100}, C1={189})
    // yields the exact same between-class variance (12673600 / 3).
    // Lowest-threshold tie-breaking must deterministically select 11.
    let mut pixels = Vec::new();
    pixels.extend(std::iter::repeat_n(11u8, 10));
    pixels.extend(std::iter::repeat_n(100u8, 20));
    pixels.extend(std::iter::repeat_n(189u8, 10));
    let h = Histogram::from_u8(&pixels).expect("symmetric tie");

    let first = otsu_threshold(&h);
    assert_eq!(first, 11);
    for _ in 0..8 {
        assert_eq!(otsu_threshold(&h), first);
    }
}

#[test]
fn stretch_lut_endpoints_and_clamping() {
    let lut = stretch_lut(50, 150).expect("valid stretch range");

    for (v, &mapped) in lut.iter().enumerate().take(51) {
        assert_eq!(mapped, 0, "values <= lo must clamp to 0 (v={v})");
    }
    for (v, &mapped) in lut.iter().enumerate().skip(150) {
        assert_eq!(mapped, 255, "values >= hi must clamp to 255 (v={v})");
    }
    // Midpoint 100 maps to round(50/100 * 255) = round(127.5) = 128.
    assert_eq!(lut[100], 128);
    // Monotone non-decreasing across full domain.
    for pair in lut.windows(2) {
        assert!(pair[0] <= pair[1]);
    }

    // Full-range stretch [0, 255] is the exact identity LUT.
    let full = stretch_lut(0, 255).expect("full range");
    for (i, &mapped) in full.iter().enumerate() {
        assert_eq!(mapped, i as u8);
    }
}

#[test]
fn stretch_lut_inverted_or_equal_range_errors() {
    assert_eq!(stretch_lut(100, 100), Err(HistError::InvertedRange));
    assert_eq!(stretch_lut(0, 0), Err(HistError::InvertedRange));
    assert_eq!(stretch_lut(255, 255), Err(HistError::InvertedRange));
    assert_eq!(stretch_lut(200, 100), Err(HistError::InvertedRange));
    assert_eq!(stretch_lut(255, 0), Err(HistError::InvertedRange));
}

#[test]
fn min_max_reports_occupied_extrema() {
    let h_single = Histogram::from_u8(&[99, 99, 99]).expect("single");
    assert_eq!(h_single.min_max(), (99, 99));

    let h_spread = Histogram::from_u8(&[200, 12, 88, 12, 244, 50]).expect("spread");
    assert_eq!(h_spread.min_max(), (12, 244));

    let ramp: Vec<u8> = (0..=255).collect();
    let h_ramp = Histogram::from_u8(&ramp).expect("ramp");
    assert_eq!(h_ramp.min_max(), (0, 255));
}

#[test]
fn manually_constructed_empty_histogram_never_panics() {
    let empty = Histogram {
        bins: [0u64; 256],
        total: 0,
    };
    assert_eq!(empty.cdf(), [0u64; 256]);
    assert_eq!(empty.mean(), 0.0);
    assert_eq!(empty.min_max(), (0, 0));
    assert_eq!(empty.percentile(50.0), Err(HistError::Empty));
    assert_eq!(otsu_threshold(&empty), 0);

    let lut = equalize_lut(&empty);
    for (i, &mapped) in lut.iter().enumerate() {
        assert_eq!(mapped, i as u8);
    }
}

#[test]
fn otsu_uniform_ramp_and_constant_image() {
    let ramp: Vec<u8> = (0..=255).collect();
    let h_ramp = Histogram::from_u8(&ramp).expect("ramp");
    assert_eq!(otsu_threshold(&h_ramp), 127);

    let constant = vec![128u8; 50];
    let h_const = Histogram::from_u8(&constant).expect("constant");
    assert_eq!(otsu_threshold(&h_const), 0);
}

#[test]
fn hist_error_display_and_std_error_impl() {
    for err in [
        HistError::Empty,
        HistError::BadLength,
        HistError::PercentileOutOfRange,
        HistError::InvertedRange,
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
