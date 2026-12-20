use color::wcag_contrast::{
    Conformance, ContrastError, LUMA_COEFF_B, LUMA_COEFF_G, LUMA_COEFF_R, SRGB_LINEAR_THRESHOLD,
    Srgb8, TextSize, conformance, contrast_ratio, parse_hex, relative_luminance,
    relative_luminance_f, srgb_channel_to_linear,
};

#[test]
fn black_white_contrast_is_21() {
    let ratio_bw = contrast_ratio(Srgb8::BLACK, Srgb8::WHITE);
    let ratio_wb = contrast_ratio(Srgb8::WHITE, Srgb8::BLACK);
    assert!(
        (ratio_bw - 21.0).abs() <= 1e-12,
        "expected black/white contrast 21.0, got {ratio_bw}"
    );
    assert_eq!(ratio_bw.to_bits(), ratio_wb.to_bits());
    assert_eq!(
        conformance(ratio_bw, TextSize::Normal),
        Ok(Conformance::Aaa)
    );
    assert_eq!(conformance(ratio_bw, TextSize::Large), Ok(Conformance::Aaa));
}

#[test]
fn white_white_and_identical_colors_contrast_is_1() {
    let samples = [
        Srgb8::WHITE,
        Srgb8::BLACK,
        Srgb8::new(255, 0, 0),
        Srgb8::new(0, 255, 0),
        Srgb8::new(0, 0, 255),
        Srgb8::new(119, 119, 119),
        Srgb8::new(12, 134, 219),
    ];
    for c in samples {
        let ratio = contrast_ratio(c, c);
        assert_eq!(
            ratio.to_bits(),
            1.0_f64.to_bits(),
            "expected identical color {c:?} contrast 1.0, got {ratio}"
        );
        assert_eq!(conformance(ratio, TextSize::Normal), Ok(Conformance::Fail));
        assert_eq!(conformance(ratio, TextSize::Large), Ok(Conformance::Fail));
    }
}

#[test]
fn hash_777_on_white_is_approx_4_48_fail_normal_aa_large() {
    let fg = parse_hex("#777").expect("#777 should parse");
    let bg = parse_hex("#fff").expect("#fff should parse");
    assert_eq!(fg, Srgb8::new(0x77, 0x77, 0x77));
    assert_eq!(bg, Srgb8::WHITE);

    let ratio = contrast_ratio(fg, bg);
    assert!(
        (ratio - 4.48).abs() < 0.01,
        "expected #777 on white ≈ 4.48, got {ratio}"
    );
    assert!(ratio < 4.5, "#777 on white must be strictly below 4.5");
    assert_eq!(conformance(ratio, TextSize::Normal), Ok(Conformance::Fail));
    assert_eq!(
        conformance(ratio, TextSize::Large),
        Ok(Conformance::AaLarge)
    );
}

#[test]
fn hash_767676_on_white_passes_aa_normal_and_aaa_large() {
    let fg = parse_hex("#767676").expect("#767676 should parse");
    let bg = parse_hex("#ffffff").expect("#ffffff should parse");
    assert_eq!(fg, Srgb8::new(0x76, 0x76, 0x76));

    let ratio = contrast_ratio(fg, bg);
    assert!(
        (4.5..4.6).contains(&ratio),
        "expected #767676 on white in [4.5, 4.6), got {ratio}"
    );
    assert_eq!(conformance(ratio, TextSize::Normal), Ok(Conformance::Aa));
    assert_eq!(conformance(ratio, TextSize::Large), Ok(Conformance::Aaa));
}

#[test]
fn pure_rgb_luminance_equals_wcag_coefficients() {
    let lr = relative_luminance(Srgb8::new(255, 0, 0));
    let lg = relative_luminance(Srgb8::new(0, 255, 0));
    let lb = relative_luminance(Srgb8::new(0, 0, 255));

    assert!(
        (lr - LUMA_COEFF_R).abs() <= 1e-15,
        "pure red luminance mismatch: {lr}"
    );
    assert!(
        (lg - LUMA_COEFF_G).abs() <= 1e-15,
        "pure green luminance mismatch: {lg}"
    );
    assert!(
        (lb - LUMA_COEFF_B).abs() <= 1e-15,
        "pure blue luminance mismatch: {lb}"
    );

    assert_eq!(
        relative_luminance_f([1.0, 0.0, 0.0]).map(f64::to_bits),
        Ok(lr.to_bits())
    );
    assert_eq!(
        relative_luminance_f([0.0, 1.0, 0.0]).map(f64::to_bits),
        Ok(lg.to_bits())
    );
    assert_eq!(
        relative_luminance_f([0.0, 0.0, 1.0]).map(f64::to_bits),
        Ok(lb.to_bits())
    );
}

#[test]
fn black_and_white_luminance_endpoints() {
    assert_eq!(
        relative_luminance(Srgb8::BLACK).to_bits(),
        0.0_f64.to_bits()
    );
    assert!((relative_luminance(Srgb8::WHITE) - 1.0).abs() <= 1e-15);
    assert_eq!(
        relative_luminance_f([0.0, 0.0, 0.0]).map(f64::to_bits),
        Ok(0.0_f64.to_bits())
    );
    // Negative zero should normalize to +0.0.
    assert_eq!(
        relative_luminance_f([-0.0, -0.0, -0.0]).map(f64::to_bits),
        Ok(0.0_f64.to_bits())
    );
    let lw = relative_luminance_f([1.0, 1.0, 1.0]).expect("white float should succeed");
    assert!((lw - 1.0).abs() <= 1e-15);
}

#[test]
fn linearization_threshold_continuity() {
    let at_t = srgb_channel_to_linear(SRGB_LINEAR_THRESHOLD).expect("threshold valid");
    let below_t = srgb_channel_to_linear(SRGB_LINEAR_THRESHOLD - 1e-9).expect("below valid");
    let above_t = srgb_channel_to_linear(SRGB_LINEAR_THRESHOLD + 1e-9).expect("above valid");

    // Verify exact piecewise formulas on either side of 0.04045.
    assert!((at_t - SRGB_LINEAR_THRESHOLD / 12.92).abs() <= 1e-15);
    let expected_right = ((SRGB_LINEAR_THRESHOLD + 0.055) / 1.055).powf(2.4);
    assert!(
        (at_t - expected_right).abs() < 1e-8,
        "piecewise jump at 0.04045 should be < 1e-8, got {}",
        (at_t - expected_right).abs()
    );
    assert!(
        (above_t - at_t).abs() < 1e-7 && (at_t - below_t).abs() < 1e-7,
        "continuity broken around 0.04045: below={below_t}, at={at_t}, above={above_t}"
    );
    assert!(
        below_t < at_t && at_t < above_t,
        "must remain strictly increasing across threshold"
    );
}

#[test]
fn linearization_known_values() {
    assert_eq!(
        srgb_channel_to_linear(0.0).map(f64::to_bits),
        Ok(0.0_f64.to_bits())
    );
    assert_eq!(
        srgb_channel_to_linear(-0.0).map(f64::to_bits),
        Ok(0.0_f64.to_bits())
    );
    let lin_02 = srgb_channel_to_linear(0.02).expect("0.02 valid");
    assert!((lin_02 - 0.02 / 12.92).abs() <= 1e-15);

    let lin_50 = srgb_channel_to_linear(0.5).expect("0.5 valid");
    let expected_50 = ((0.5 + 0.055) / 1.055_f64).powf(2.4);
    assert!((lin_50 - expected_50).abs() <= 1e-15);

    let lin_100 = srgb_channel_to_linear(1.0).expect("1.0 valid");
    assert!((lin_100 - 1.0).abs() <= 1e-15);
}

#[test]
fn contrast_ratio_symmetry_and_range() {
    let palette = [
        Srgb8::BLACK,
        Srgb8::WHITE,
        Srgb8::new(255, 0, 0),
        Srgb8::new(0, 255, 0),
        Srgb8::new(0, 0, 255),
        Srgb8::new(255, 255, 0),
        Srgb8::new(0, 255, 255),
        Srgb8::new(255, 0, 255),
        Srgb8::new(118, 118, 118),
        Srgb8::new(119, 119, 119),
        Srgb8::new(10, 20, 30),
        Srgb8::new(200, 150, 50),
    ];

    for a in palette {
        for b in palette {
            let ab = contrast_ratio(a, b);
            let ba = contrast_ratio(b, a);
            assert_eq!(
                ab.to_bits(),
                ba.to_bits(),
                "contrast_ratio not symmetric for {a:?} and {b:?}: {ab} vs {ba}"
            );
            assert!(
                ab.is_finite() && (1.0..=21.0).contains(&ab),
                "contrast_ratio out of [1, 21] for {a:?} and {b:?}: {ab}"
            );
        }
    }
}

#[test]
fn luminance_monotonicity_sweep_8bit_channels() {
    for base in [0u8, 128u8, 255u8] {
        // Red channel sweep
        let mut prev = relative_luminance(Srgb8::new(0, base, base));
        for v in 1..=255u8 {
            let cur = relative_luminance(Srgb8::new(v, base, base));
            assert!(cur > prev, "red channel not monotone at v={v}, base={base}");
            prev = cur;
        }
        // Green channel sweep
        let mut prev = relative_luminance(Srgb8::new(base, 0, base));
        for v in 1..=255u8 {
            let cur = relative_luminance(Srgb8::new(base, v, base));
            assert!(
                cur > prev,
                "green channel not monotone at v={v}, base={base}"
            );
            prev = cur;
        }
        // Blue channel sweep
        let mut prev = relative_luminance(Srgb8::new(base, base, 0));
        for v in 1..=255u8 {
            let cur = relative_luminance(Srgb8::new(base, base, v));
            assert!(
                cur > prev,
                "blue channel not monotone at v={v}, base={base}"
            );
            prev = cur;
        }
    }
}

#[test]
fn luminance_monotonicity_sweep_float_channels() {
    let steps = 500u32;
    let mut prev_lin = srgb_channel_to_linear(0.0).expect("0.0 valid");
    let mut prev_r = relative_luminance_f([0.0, 0.25, 0.75]).expect("valid");
    let mut prev_g = relative_luminance_f([0.25, 0.0, 0.75]).expect("valid");
    let mut prev_b = relative_luminance_f([0.25, 0.75, 0.0]).expect("valid");

    for i in 1..=steps {
        let c = f64::from(i) / f64::from(steps);
        let cur_lin = srgb_channel_to_linear(c).expect("valid");
        let cur_r = relative_luminance_f([c, 0.25, 0.75]).expect("valid");
        let cur_g = relative_luminance_f([0.25, c, 0.75]).expect("valid");
        let cur_b = relative_luminance_f([0.25, 0.75, c]).expect("valid");

        assert!(cur_lin > prev_lin, "linearization not monotone at {c}");
        assert!(cur_r > prev_r, "red float luminance not monotone at {c}");
        assert!(cur_g > prev_g, "green float luminance not monotone at {c}");
        assert!(cur_b > prev_b, "blue float luminance not monotone at {c}");

        prev_lin = cur_lin;
        prev_r = cur_r;
        prev_g = cur_g;
        prev_b = cur_b;
    }
}

#[test]
fn conformance_boundaries_exact_at_3_4_5_and_7() {
    let eps = 1e-12;

    // Normal text: Fail (< 4.5), Aa ([4.5, 7.0)), Aaa ([7.0, 21.0])
    assert_eq!(conformance(1.0, TextSize::Normal), Ok(Conformance::Fail));
    assert_eq!(
        conformance(3.0 - eps, TextSize::Normal),
        Ok(Conformance::Fail)
    );
    assert_eq!(conformance(3.0, TextSize::Normal), Ok(Conformance::Fail));
    assert_eq!(
        conformance(4.5 - eps, TextSize::Normal),
        Ok(Conformance::Fail)
    );
    assert_eq!(conformance(4.5, TextSize::Normal), Ok(Conformance::Aa));
    assert_eq!(
        conformance(7.0 - eps, TextSize::Normal),
        Ok(Conformance::Aa)
    );
    assert_eq!(conformance(7.0, TextSize::Normal), Ok(Conformance::Aaa));
    assert_eq!(conformance(21.0, TextSize::Normal), Ok(Conformance::Aaa));

    // Large text: Fail (< 3.0), AaLarge ([3.0, 4.5)), Aaa ([4.5, 21.0])
    assert_eq!(conformance(1.0, TextSize::Large), Ok(Conformance::Fail));
    assert_eq!(
        conformance(3.0 - eps, TextSize::Large),
        Ok(Conformance::Fail)
    );
    assert_eq!(conformance(3.0, TextSize::Large), Ok(Conformance::AaLarge));
    assert_eq!(
        conformance(4.5 - eps, TextSize::Large),
        Ok(Conformance::AaLarge)
    );
    assert_eq!(conformance(4.5, TextSize::Large), Ok(Conformance::Aaa));
    assert_eq!(conformance(7.0, TextSize::Large), Ok(Conformance::Aaa));
    assert_eq!(conformance(21.0, TextSize::Large), Ok(Conformance::Aaa));
}

#[test]
fn conformance_ord_is_strictly_increasing() {
    let mut levels = [
        Conformance::Aaa,
        Conformance::Fail,
        Conformance::Aa,
        Conformance::AaLarge,
    ];
    levels.sort();
    assert_eq!(
        levels,
        [
            Conformance::Fail,
            Conformance::AaLarge,
            Conformance::Aa,
            Conformance::Aaa,
        ]
    );
    assert!(Conformance::Fail < Conformance::AaLarge);
    assert!(Conformance::AaLarge < Conformance::Aa);
    assert!(Conformance::Aa < Conformance::Aaa);
}

#[test]
fn parse_hex_short_and_long_with_and_without_hash() {
    assert_eq!(parse_hex("#000"), Ok(Srgb8::BLACK));
    assert_eq!(parse_hex("000"), Ok(Srgb8::BLACK));
    assert_eq!(parse_hex("#fff"), Ok(Srgb8::WHITE));
    assert_eq!(parse_hex("fff"), Ok(Srgb8::WHITE));
    assert_eq!(parse_hex("#123"), Ok(Srgb8::new(0x11, 0x22, 0x33)));
    assert_eq!(parse_hex("123"), Ok(Srgb8::new(0x11, 0x22, 0x33)));

    assert_eq!(parse_hex("#000000"), Ok(Srgb8::BLACK));
    assert_eq!(parse_hex("000000"), Ok(Srgb8::BLACK));
    assert_eq!(parse_hex("#ffffff"), Ok(Srgb8::WHITE));
    assert_eq!(parse_hex("ffffff"), Ok(Srgb8::WHITE));
    assert_eq!(parse_hex("#123456"), Ok(Srgb8::new(0x12, 0x34, 0x56)));
    assert_eq!(parse_hex("123456"), Ok(Srgb8::new(0x12, 0x34, 0x56)));
}

#[test]
fn parse_hex_case_insensitivity() {
    let short_expected = Srgb8::new(0xaa, 0xbb, 0xcc);
    for input in ["#abc", "#ABC", "#aBc", "#AbC", "abc", "ABC", "aBc", "AbC"] {
        assert_eq!(parse_hex(input), Ok(short_expected), "input={input}");
    }

    let long_expected = Srgb8::new(0xde, 0xad, 0xbe);
    for input in [
        "#deadbe", "#DEADBE", "#DeAdBe", "#dEaDbE", "deadbe", "DEADBE", "DeAdBe",
    ] {
        assert_eq!(parse_hex(input), Ok(long_expected), "input={input}");
    }
}

#[test]
fn srgb_channel_to_linear_non_finite_errors() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(srgb_channel_to_linear(bad), Err(ContrastError::NonFinite));
    }
}

#[test]
fn srgb_channel_to_linear_out_of_range_errors() {
    for bad in [-1e-15, -0.001, -1.0, -100.0, 1.0 + 1e-15, 1.001, 2.0, 255.0] {
        assert_eq!(
            srgb_channel_to_linear(bad),
            Err(ContrastError::OutOfRange),
            "expected OutOfRange for {bad}"
        );
    }
}

#[test]
fn relative_luminance_f_errors() {
    // NonFinite in each channel
    assert_eq!(
        relative_luminance_f([f64::NAN, 0.5, 0.5]),
        Err(ContrastError::NonFinite)
    );
    assert_eq!(
        relative_luminance_f([0.5, f64::INFINITY, 0.5]),
        Err(ContrastError::NonFinite)
    );
    assert_eq!(
        relative_luminance_f([0.5, 0.5, f64::NEG_INFINITY]),
        Err(ContrastError::NonFinite)
    );
    // NonFinite takes precedence even if an earlier channel is out of range
    assert_eq!(
        relative_luminance_f([-1.0, f64::NAN, 0.5]),
        Err(ContrastError::NonFinite)
    );

    // OutOfRange in each channel
    assert_eq!(
        relative_luminance_f([-0.1, 0.5, 0.5]),
        Err(ContrastError::OutOfRange)
    );
    assert_eq!(
        relative_luminance_f([0.5, 1.1, 0.5]),
        Err(ContrastError::OutOfRange)
    );
    assert_eq!(
        relative_luminance_f([0.5, 0.5, -1e-12]),
        Err(ContrastError::OutOfRange)
    );
}

#[test]
fn conformance_non_finite_and_out_of_range_errors() {
    for size in [TextSize::Normal, TextSize::Large] {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(conformance(bad, size), Err(ContrastError::NonFinite));
        }
        for bad in [-10.0, 0.0, 0.999_999_999, 21.000_000_001, 42.0] {
            assert_eq!(
                conformance(bad, size),
                Err(ContrastError::OutOfRange),
                "expected OutOfRange for ratio={bad}, size={size:?}"
            );
        }
    }
}

#[test]
fn parse_hex_malformed_inputs_return_bad_hex() {
    let invalid = [
        "",
        "#",
        "##",
        "##fff",
        "##ffffff",
        "1",
        "12",
        "#1",
        "#12",
        "1234",
        "#1234",
        "12345",
        "#12345",
        "1234567",
        "#1234567",
        "12345678",
        "#12345678",
        "ggg",
        "#ggg",
        "#12g",
        "#12345g",
        "#zzzzzz",
        " #fff",
        "#fff ",
        "#fff\n",
        "#12 345",
        "-12345",
        "+12345",
        "0x1234",
        "#0x123",
    ];

    for input in invalid {
        assert_eq!(
            parse_hex(input),
            Err(ContrastError::BadHex),
            "expected BadHex for {input:?}"
        );
    }
}

#[test]
fn parse_hex_multibyte_utf8_never_panics() {
    // Carefully include byte lengths 3 and 6 made of multibyte UTF-8 characters.
    let multibyte = [
        "€",       // 3 UTF-8 bytes
        "#€",      // '#' + 3 UTF-8 bytes
        "€€",      // 6 UTF-8 bytes
        "#€€",     // '#' + 6 UTF-8 bytes
        "🦀",      // 4 UTF-8 bytes
        "#🦀",     // '#' + 4 UTF-8 bytes
        "éé",      // 4 UTF-8 bytes
        "#éé",     // '#' + 4 UTF-8 bytes
        "ééé",     // 6 UTF-8 bytes
        "#ééé",    // '#' + 6 UTF-8 bytes
        "aé",      // 3 UTF-8 bytes
        "#aé",     // '#' + 3 UTF-8 bytes
        "abcdeé",  // 7 UTF-8 bytes
        "abcdé",   // 6 UTF-8 bytes
        "#abcdé",  // '#' + 6 UTF-8 bytes
        "ｆｆｆ",  // fullwidth ASCII, 9 UTF-8 bytes
        "#ｆｆｆ", // '#' + fullwidth ASCII
        "日本語",  // 9 UTF-8 bytes
        "#日本語", // '#' + 9 UTF-8 bytes
        "\u{0000}ff",
        "#\u{0000}ff",
    ];

    for input in multibyte {
        assert_eq!(
            parse_hex(input),
            Err(ContrastError::BadHex),
            "expected BadHex for multibyte input {input:?}"
        );
    }
}

#[test]
fn relative_luminance_8bit_matches_float_bit_for_bit() {
    for v in 0..=255u8 {
        let c = Srgb8::new(v, v.wrapping_mul(3), v.wrapping_mul(7));
        let l8 = relative_luminance(c);
        let lf = relative_luminance_f([
            f64::from(c.r) / 255.0,
            f64::from(c.g) / 255.0,
            f64::from(c.b) / 255.0,
        ])
        .expect("normalized u8 channels are always valid");
        assert_eq!(
            l8.to_bits(),
            lf.to_bits(),
            "8-bit vs float luminance mismatch for {c:?}: {l8} vs {lf}"
        );
    }
}

#[test]
fn determinism_across_repeated_invocations() {
    let hex_pairs = [
        ("#000", "#fff"),
        ("#777", "#fff"),
        ("#767676", "#ffffff"),
        ("#1a2b3c", "#f4e5d6"),
        ("005fcc", "ffffff"),
    ];

    let compute_snapshot = || {
        hex_pairs
            .iter()
            .map(|&(a, b)| {
                let ca = parse_hex(a).expect("valid hex");
                let cb = parse_hex(b).expect("valid hex");
                let la = relative_luminance(ca).to_bits();
                let lb = relative_luminance(cb).to_bits();
                let r = contrast_ratio(ca, cb);
                let cn = conformance(r, TextSize::Normal).expect("valid ratio");
                let cl = conformance(r, TextSize::Large).expect("valid ratio");
                (ca, cb, la, lb, r.to_bits(), cn, cl)
            })
            .collect::<Vec<_>>()
    };

    let first = compute_snapshot();
    for _ in 0..16 {
        assert_eq!(compute_snapshot(), first);
    }
}

#[test]
fn contrast_error_display_and_std_error() {
    let errors = [
        ContrastError::NonFinite,
        ContrastError::OutOfRange,
        ContrastError::BadHex,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display for {err:?} must not be empty");
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
