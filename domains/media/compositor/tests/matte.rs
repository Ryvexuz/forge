use compositor::{
    ChromaKeyParams, ColorDiffKeyParams, ImageError, ImageRgba, LumaKeyParams, MAX_MATTE_RADIUS,
    MatteCombineMode, MatteLevels, MatteRefineParams, ScreenKind, apply_alpha_levels,
    apply_chroma_key, apply_color_diff_key, apply_luma_key, apply_matte_levels, choke_matte,
    combine_matte_images, dilate_matte, erode_matte, premultiply_rgba, refine_alpha,
    unpremultiply_rgba,
};

fn img(width: usize, height: usize, pixels: Vec<[f32; 4]>) -> ImageRgba {
    ImageRgba {
        width,
        height,
        pixels,
    }
}

fn assert_close(actual: f32, expected: f32, tol: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: actual {actual} vs expected {expected} (diff {}, tol {tol})",
        (actual - expected).abs()
    );
}

fn assert_rgba_close(actual: [f32; 4], expected: [f32; 4], tol: f32, label: &str) {
    for c in 0..4 {
        assert_close(actual[c], expected[c], tol, &format!("{label}[{c}]"));
    }
}

fn smoothstep_ref(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn naive_morph_ref(matte: &[f32], width: usize, height: usize, radius: usize, is_min: bool) -> Vec<f32> {
    let mut out = vec![0.0_f32; width * height];
    let r = radius as isize;
    let max_x = (width - 1) as isize;
    let max_y = (height - 1) as isize;
    for y in 0..height {
        for x in 0..width {
            let mut acc = if is_min { f32::INFINITY } else { f32::NEG_INFINITY };
            for dy in -r..=r {
                let sy = (y as isize + dy).clamp(0, max_y) as usize;
                for dx in -r..=r {
                    let sx = (x as isize + dx).clamp(0, max_x) as usize;
                    let v = matte[sy * width + sx];
                    acc = if is_min { acc.min(v) } else { acc.max(v) };
                }
            }
            out[y * width + x] = acc;
        }
    }
    out
}

fn deterministic_matte(width: usize, height: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    let mut out = Vec::with_capacity(width * height);
    for _ in 0..(width * height) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let unit = ((state >> 40) as f32) / ((1_u32 << 24) as f32);
        out.push(unit);
    }
    out
}

#[test]
fn color_diff_key_green_and_blue_screens_and_subjects() {
    let green_params = ColorDiffKeyParams {
        screen: ScreenKind::Green,
        black_clip: 0.05,
        white_clip: 0.5,
        despill_strength: 1.0,
        despill_balance: 0.5,
    };
    let green_img = img(
        5,
        1,
        vec![
            [0.0, 1.0, 0.0, 1.0], // pure green screen -> alpha 0
            [0.5, 0.5, 0.5, 1.0], // neutral gray -> alpha 1
            [0.9, 0.1, 0.2, 1.0], // red subject -> alpha 1
            [0.1, 0.2, 0.9, 1.0], // blue subject -> alpha 1
            [0.0, 1.0, 0.0, 0.4], // semi-transparent screen -> alpha 0
        ],
    );
    let keyed_g = apply_color_diff_key(&green_img, &green_params).unwrap();
    assert_eq!(keyed_g.pixels[0][3], 0.0);
    assert_eq!(keyed_g.pixels[0][1], 0.0);
    assert_rgba_close(keyed_g.pixels[1], [0.5, 0.5, 0.5, 1.0], 1e-6, "green neutral");
    assert_rgba_close(keyed_g.pixels[2], [0.9, 0.1, 0.2, 1.0], 1e-6, "green red");
    assert_rgba_close(keyed_g.pixels[3], [0.1, 0.2, 0.9, 1.0], 1e-6, "green blue");
    assert_eq!(keyed_g.pixels[4][3], 0.0);

    let blue_params = ColorDiffKeyParams {
        screen: ScreenKind::Blue,
        black_clip: 0.05,
        white_clip: 0.5,
        despill_strength: 1.0,
        despill_balance: 0.5,
    };
    let blue_img = img(
        4,
        1,
        vec![
            [0.0, 0.0, 1.0, 1.0], // pure blue screen -> alpha 0
            [0.5, 0.5, 0.5, 1.0], // neutral gray -> alpha 1
            [0.9, 0.2, 0.1, 1.0], // red subject -> alpha 1
            [0.1, 0.9, 0.2, 1.0], // green subject -> alpha 1
        ],
    );
    let keyed_b = apply_color_diff_key(&blue_img, &blue_params).unwrap();
    assert_eq!(keyed_b.pixels[0][3], 0.0);
    assert_eq!(keyed_b.pixels[0][2], 0.0);
    assert_rgba_close(keyed_b.pixels[1], [0.5, 0.5, 0.5, 1.0], 1e-6, "blue neutral");
    assert_rgba_close(keyed_b.pixels[2], [0.9, 0.2, 0.1, 1.0], 1e-6, "blue red");
    assert_rgba_close(keyed_b.pixels[3], [0.1, 0.9, 0.2, 1.0], 1e-6, "blue green");
}

#[test]
fn color_diff_despill_preserves_hdr_and_respects_balance_and_strength() {
    // HDR pixel: R = 2.4, G = 3.0, B = 1.2 -> max(R, B) = 2.4, avg(R, B) = 1.8.
    let input = img(1, 1, vec![[2.4, 3.0, 1.2, 0.8]]);

    let max_bal = apply_color_diff_key(
        &input,
        &ColorDiffKeyParams {
            screen: ScreenKind::Green,
            black_clip: 0.1,
            white_clip: 0.9,
            despill_strength: 1.0,
            despill_balance: 0.0,
        },
    )
    .unwrap();
    // excess = 3.0 - 2.4 = 0.6 -> despilled G = 2.4, HDR R = 2.4 and B = 1.2 preserved.
    assert_close(max_bal.pixels[0][0], 2.4, 1e-6, "max bal R");
    assert_close(max_bal.pixels[0][1], 2.4, 1e-6, "max bal G");
    assert_close(max_bal.pixels[0][2], 1.2, 1e-6, "max bal B");

    let mid_bal = apply_color_diff_key(
        &input,
        &ColorDiffKeyParams {
            screen: ScreenKind::Green,
            black_clip: 0.1,
            white_clip: 0.9,
            despill_strength: 1.0,
            despill_balance: 0.5,
        },
    )
    .unwrap();
    // limit = 0.5 * 2.4 + 0.5 * 1.8 = 2.1 -> despilled G = 2.1.
    assert_close(mid_bal.pixels[0][1], 2.1, 1e-6, "mid bal G");
    assert_close(mid_bal.pixels[0][0], 2.4, 1e-6, "mid bal R");

    let avg_bal = apply_color_diff_key(
        &input,
        &ColorDiffKeyParams {
            screen: ScreenKind::Green,
            black_clip: 0.1,
            white_clip: 0.9,
            despill_strength: 1.0,
            despill_balance: 1.0,
        },
    )
    .unwrap();
    // limit = 1.8 -> excess = 1.2 -> despilled G = 1.8.
    assert_close(avg_bal.pixels[0][1], 1.8, 1e-6, "avg bal G");
    assert!(avg_bal.pixels[0][1] < mid_bal.pixels[0][1]);
    assert!(mid_bal.pixels[0][1] < max_bal.pixels[0][1]);

    // despill_strength = 0.0 leaves screen channel untouched; 0.5 removes half excess.
    let no_despill = apply_color_diff_key(
        &input,
        &ColorDiffKeyParams {
            screen: ScreenKind::Green,
            black_clip: 0.1,
            white_clip: 0.9,
            despill_strength: 0.0,
            despill_balance: 1.0,
        },
    )
    .unwrap();
    assert_close(no_despill.pixels[0][1], 3.0, 1e-6, "strength 0 G");

    let half_despill = apply_color_diff_key(
        &input,
        &ColorDiffKeyParams {
            screen: ScreenKind::Green,
            black_clip: 0.1,
            white_clip: 0.9,
            despill_strength: 0.5,
            despill_balance: 1.0,
        },
    )
    .unwrap();
    assert_close(half_despill.pixels[0][1], 2.4, 1e-6, "strength 0.5 G");

    // Blue screen HDR highlight: R = 1.5, G = 2.5, B = 3.5 -> max = 2.5, avg = 2.0.
    let blue_hdr = img(1, 1, vec![[1.5, 2.5, 3.5, 1.0]]);
    let blue_out = apply_color_diff_key(
        &blue_hdr,
        &ColorDiffKeyParams {
            screen: ScreenKind::Blue,
            black_clip: 0.0,
            white_clip: 1.0,
            despill_strength: 1.0,
            despill_balance: 1.0,
        },
    )
    .unwrap();
    assert_close(blue_out.pixels[0][0], 1.5, 1e-6, "blue hdr R");
    assert_close(blue_out.pixels[0][1], 2.5, 1e-6, "blue hdr G");
    assert_close(blue_out.pixels[0][2], 2.0, 1e-6, "blue hdr B");
}

#[test]
fn color_diff_smoothstep_transition_between_clips() {
    let black_clip = 0.2;
    let white_clip = 0.8;
    let params = ColorDiffKeyParams {
        screen: ScreenKind::Green,
        black_clip,
        white_clip,
        despill_strength: 0.0,
        despill_balance: 0.0,
    };

    // With R = 0, B = 0, limit = 0, excess = G, so 1.0 - excess = 1.0 - G.
    let excess_samples = [0.95_f32, 0.80, 0.65, 0.50, 0.35, 0.20, 0.05];
    let pixels: Vec<[f32; 4]> = excess_samples.iter().map(|&g| [0.0, g, 0.0, 1.0]).collect();
    let out = apply_color_diff_key(&img(pixels.len(), 1, pixels), &params).unwrap();

    for (i, &excess) in excess_samples.iter().enumerate() {
        let expected = smoothstep_ref(black_clip, white_clip, 1.0 - excess);
        assert_close(out.pixels[i][3], expected, 1e-6, &format!("smoothstep[{i}]"));
        if i > 0 {
            assert!(
                out.pixels[i][3] >= out.pixels[i - 1][3],
                "matte must increase monotonically as green excess drops"
            );
        }
    }
    assert_eq!(out.pixels[0][3], 0.0);
    assert_eq!(out.pixels[1][3], 0.0);
    assert_close(out.pixels[3][3], 0.5, 1e-6, "smoothstep midpoint");
    assert_eq!(out.pixels[5][3], 1.0);
    assert_eq!(out.pixels[6][3], 1.0);

    // Input alpha is multiplied into the extracted matte.
    let half_a = apply_color_diff_key(&img(1, 1, vec![[0.0, 0.5, 0.0, 0.6]]), &params).unwrap();
    assert_close(half_a.pixels[0][3], 0.3, 1e-6, "input alpha scaling");
}

#[test]
fn luma_key_uses_rec709_monotonic_ramp_and_invert() {
    let params = LumaKeyParams {
        low_clip: 0.0,
        high_clip: 1.0,
        invert: false,
    };
    let primaries = img(
        4,
        1,
        vec![
            [1.0, 0.0, 0.0, 1.0], // red:   luma 0.2126
            [0.0, 1.0, 0.0, 1.0], // green: luma 0.7152
            [0.0, 0.0, 1.0, 1.0], // blue:  luma 0.0722
            [2.0, 0.5, 0.1, 0.5], // HDR RGB untouched, alpha multiplied
        ],
    );
    let out = apply_luma_key(&primaries, &params).unwrap();
    let a_r = out.pixels[0][3];
    let a_g = out.pixels[1][3];
    let a_b = out.pixels[2][3];
    assert!(a_g > a_r && a_r > a_b, "Rec.709 order G > R > B violated");
    assert_close(a_r, smoothstep_ref(0.0, 1.0, 0.2126), 1e-6, "luma R");
    assert_close(a_g, smoothstep_ref(0.0, 1.0, 0.7152), 1e-6, "luma G");
    assert_close(a_b, smoothstep_ref(0.0, 1.0, 0.0722), 1e-6, "luma B");

    // HDR RGB strictly untouched and alpha scaled by input alpha (0.5).
    assert_eq!(out.pixels[3][0], 2.0);
    assert_eq!(out.pixels[3][1], 0.5);
    assert_eq!(out.pixels[3][2], 0.1);
    let hdr_luma = 0.2126 * 2.0 + 0.7152 * 0.5 + 0.0722 * 0.1;
    assert_close(
        out.pixels[3][3],
        0.5 * smoothstep_ref(0.0, 1.0, hdr_luma),
        1e-6,
        "luma HDR alpha",
    );

    // Monotonic ramp between low_clip and high_clip and exact complement under invert.
    let ramp_pixels: Vec<[f32; 4]> = (0..=10)
        .map(|i| {
            let v = i as f32 * 0.1;
            [v, v, v, 1.0]
        })
        .collect();
    let ramp_img = img(ramp_pixels.len(), 1, ramp_pixels);
    let normal = apply_luma_key(
        &ramp_img,
        &LumaKeyParams {
            low_clip: 0.2,
            high_clip: 0.8,
            invert: false,
        },
    )
    .unwrap();
    let inverted = apply_luma_key(
        &ramp_img,
        &LumaKeyParams {
            low_clip: 0.2,
            high_clip: 0.8,
            invert: true,
        },
    )
    .unwrap();

    for i in 0..normal.pixels.len() {
        let a_norm = normal.pixels[i][3];
        let a_inv = inverted.pixels[i][3];
        assert_close(a_inv, 1.0 - a_norm, 1e-6, &format!("luma invert[{i}]"));
        if i > 0 {
            assert!(a_norm >= normal.pixels[i - 1][3]);
            assert!(a_inv <= inverted.pixels[i - 1][3]);
        }
    }
    assert_eq!(normal.pixels[0][3], 0.0);
    assert_eq!(normal.pixels[2][3], 0.0);
    assert_close(normal.pixels[5][3], 0.5, 1e-6, "luma midpoint");
    assert_eq!(normal.pixels[8][3], 1.0);
    assert_eq!(normal.pixels[10][3], 1.0);
}

#[test]
fn morphology_matches_naive_reference_and_satisfies_duality_and_choke_signs() {
    let dims = [(1, 1), (1, 7), (7, 1), (5, 3), (11, 7), (4, 9)];
    let radii = [0, 1, 2, 3];

    for (idx, &(w, h)) in dims.iter().enumerate() {
        let matte = deterministic_matte(w, h, 0xCAFE_BABE_u64 + idx as u64);
        let inv_matte: Vec<f32> = matte.iter().map(|&v| 1.0 - v).collect();

        for &r in &radii {
            let eroded = erode_matte(&matte, w, h, r).unwrap();
            let dilated = dilate_matte(&matte, w, h, r).unwrap();
            let eroded_ref = naive_morph_ref(&matte, w, h, r, true);
            let dilated_ref = naive_morph_ref(&matte, w, h, r, false);
            assert_eq!(eroded, eroded_ref, "erode mismatch for {w}x{h} r={r}");
            assert_eq!(dilated, dilated_ref, "dilate mismatch for {w}x{h} r={r}");

            // Duality: erode(1 - m) == 1 - dilate(m).
            let eroded_inv = erode_matte(&inv_matte, w, h, r).unwrap();
            for (p, (&ei, &d)) in eroded_inv.iter().zip(dilated.iter()).enumerate() {
                assert_close(ei, 1.0 - d, 1e-6, &format!("duality {w}x{h} r={r} p={p}"));
            }

            // Choke sign semantics: +r == erode, -r == dilate, 0 == identity.
            let choke_pos = choke_matte(&matte, w, h, r as i32).unwrap();
            let choke_neg = choke_matte(&matte, w, h, -(r as i32)).unwrap();
            assert_eq!(choke_pos, eroded, "choke +{r} != erode for {w}x{h}");
            assert_eq!(choke_neg, dilated, "choke -{r} != dilate for {w}x{h}");
        }

        let choke_zero = choke_matte(&matte, w, h, 0).unwrap();
        assert_eq!(choke_zero, matte, "choke 0 != identity for {w}x{h}");
    }

    // Boundary radius MAX_MATTE_RADIUS (64) must succeed.
    let small = deterministic_matte(5, 4, 42);
    let e_max = erode_matte(&small, 5, 4, MAX_MATTE_RADIUS).unwrap();
    let d_max = dilate_matte(&small, 5, 4, MAX_MATTE_RADIUS).unwrap();
    assert_eq!(e_max, naive_morph_ref(&small, 5, 4, MAX_MATTE_RADIUS, true));
    assert_eq!(d_max, naive_morph_ref(&small, 5, 4, MAX_MATTE_RADIUS, false));
    assert_eq!(
        choke_matte(&small, 5, 4, MAX_MATTE_RADIUS as i32).unwrap(),
        e_max
    );
    assert_eq!(
        choke_matte(&small, 5, 4, -(MAX_MATTE_RADIUS as i32)).unwrap(),
        d_max
    );
}

#[test]
fn matte_levels_and_alpha_levels_clip_gamma_and_preserve_rgb() {
    let levels = MatteLevels {
        black_clip: 0.2,
        white_clip: 0.8,
        gamma: 2.0,
    };
    let samples = [-0.5_f32, 0.0, 0.2, 0.35, 0.5, 0.65, 0.8, 1.0, 1.5];
    let leveled = apply_matte_levels(&samples, &levels).unwrap();
    let expected = [
        0.0_f32,
        0.0,
        0.0,
        (0.25_f32).powf(0.5),
        (0.5_f32).powf(0.5),
        (0.75_f32).powf(0.5),
        1.0,
        1.0,
        1.0,
    ];
    for (i, (&act, &exp)) in leveled.iter().zip(expected.iter()).enumerate() {
        assert_close(act, exp, 1e-6, &format!("matte_levels[{i}]"));
    }

    // Empty slice succeeds for valid levels.
    assert_eq!(apply_matte_levels(&[], &levels).unwrap(), Vec::<f32>::new());

    // apply_alpha_levels leaves RGB (including HDR) untouched.
    let pixels = vec![
        [1.8, 0.3, 0.7, 0.1],
        [0.2, 2.5, 0.4, 0.5],
        [0.9, 0.1, 3.2, 0.9],
    ];
    let out = apply_alpha_levels(&img(3, 1, pixels.clone()), &levels).unwrap();
    for (i, (orig, res)) in pixels.iter().zip(out.pixels.iter()).enumerate() {
        assert_eq!(&res[..3], &orig[..3], "RGB changed at pixel {i}");
    }
    assert_eq!(out.pixels[0][3], 0.0);
    assert_close(out.pixels[1][3], (0.5_f32).powf(0.5), 1e-6, "alpha_levels mid");
    assert_eq!(out.pixels[2][3], 1.0);
}

#[test]
fn combine_matte_images_all_modes_preserve_base_rgb() {
    let base_rgb = [
        [1.7, 0.2, 0.4],
        [0.1, 2.3, 0.5],
        [0.6, 0.8, 0.9],
        [0.0, 0.0, 0.0],
    ];
    let a_vals = [0.6_f32, 0.3, 0.0, 1.0];
    let b_vals = [0.5_f32, 0.8, 0.7, 0.4];

    let base = img(
        2,
        2,
        base_rgb
            .iter()
            .zip(a_vals.iter())
            .map(|(rgb, &a)| [rgb[0], rgb[1], rgb[2], a])
            .collect(),
    );
    let matte = img(
        2,
        2,
        b_vals
            .iter()
            .map(|&b| [0.99, 0.88, 0.77, b])
            .collect(),
    );

    let cases: [(MatteCombineMode, [f32; 4]); 5] = [
        (
            MatteCombineMode::Union,
            [0.6 + 0.5 - 0.3, 0.3 + 0.8 - 0.24, 0.7, 1.0],
        ),
        (MatteCombineMode::Intersect, [0.3, 0.24, 0.0, 0.4]),
        (MatteCombineMode::Subtract, [0.1, 0.0, 0.0, 0.6]),
        (MatteCombineMode::CoreMax, [0.6, 0.8, 0.7, 1.0]),
        (MatteCombineMode::GarbageMin, [0.5, 0.3, 0.0, 0.4]),
    ];

    for (mode, expected_a) in cases {
        let out = combine_matte_images(&base, &matte, mode).unwrap();
        assert_eq!((out.width, out.height), (2, 2));
        for (i, (&rgb, &exp_a)) in base_rgb.iter().zip(expected_a.iter()).enumerate() {
            assert_eq!(out.pixels[i][..3], rgb, "{mode:?} must preserve base RGB[{i}]");
            assert_close(out.pixels[i][3], exp_a, 1e-6, &format!("{mode:?}[{i}]"));
        }
    }
}

#[test]
fn refine_alpha_pipeline_after_chroma_key_softens_edges_and_preserves_rgb() {
    let (w, h) = (17, 17);
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let inside = (5..12).contains(&x) && (5..12).contains(&y);
            if inside {
                // Subject color; `apply_chroma_key` clamps RGB to [0, 1], while HDR preservation
                // through `refine_alpha` is verified separately on `uniform` below.
                pixels.push([1.6, 0.4, 0.2, 1.0]);
            } else {
                pixels.push([0.05, 0.85, 0.12, 1.0]);
            }
        }
    }
    let keyed = apply_chroma_key(&img(w, h, pixels), &ChromaKeyParams::default());
    let levels = MatteLevels {
        black_clip: 0.05,
        white_clip: 0.95,
        gamma: 1.2,
    };

    // feather_sigma == 0.0 matches levels -> choke exactly without altering result.
    let unfeathered = refine_alpha(
        &keyed,
        &MatteRefineParams {
            levels,
            choke: 1,
            feather_sigma: 0.0,
        },
    )
    .unwrap();
    let leveled = apply_alpha_levels(&keyed, &levels).unwrap();
    let leveled_alpha: Vec<f32> = leveled.pixels.iter().map(|p| p[3]).collect();
    let choked_alpha = choke_matte(&leveled_alpha, w, h, 1).unwrap();
    for i in 0..(w * h) {
        assert_eq!(unfeathered.pixels[i][..3], keyed.pixels[i][..3]);
        assert_eq!(unfeathered.pixels[i][3], choked_alpha[i]);
    }
    // Choke +1 shrinks the 7x7 square (5..12) to 5x5 (6..11).
    assert_eq!(unfeathered.pixels[5 * w + 8][3], 0.0);
    assert!(unfeathered.pixels[8 * w + 8][3] > 0.99);

    // Positive feather_sigma softens alpha edges and leaves RGB strictly untouched.
    let feathered = refine_alpha(
        &keyed,
        &MatteRefineParams {
            levels,
            choke: 1,
            feather_sigma: 1.25,
        },
    )
    .unwrap();
    for i in 0..(w * h) {
        assert_eq!(feathered.pixels[i][..3], keyed.pixels[i][..3]);
    }
    // Edge pixel just outside the choked square gains partial coverage; center stays high.
    let edge_a = feathered.pixels[5 * w + 8][3];
    let inner_a = feathered.pixels[8 * w + 8][3];
    let corner_a = feathered.pixels[0][3];
    assert!(edge_a > 0.05 && edge_a < 0.95, "edge alpha should be feathered: {edge_a}");
    assert!(inner_a > edge_a, "interior alpha should exceed edge alpha");
    assert!(corner_a < 1e-3, "far corner should stay near zero: {corner_a}");

    // Max valid feather_sigma (256.0) is accepted.
    let uniform = img(2, 2, vec![[1.2, 0.5, 0.3, 0.75]; 4]);
    let max_sigma = refine_alpha(
        &uniform,
        &MatteRefineParams {
            levels: MatteLevels::default(),
            choke: 0,
            feather_sigma: 256.0,
        },
    )
    .unwrap();
    for p in &max_sigma.pixels {
        assert_eq!(p[..3], [1.2, 0.5, 0.3]);
        assert_close(p[3], 0.75, 1e-4, "uniform feather sigma 256");
    }
}

#[test]
fn premultiply_and_unpremultiply_round_trip_hdr_and_zero_alpha() {
    let straight = img(
        4,
        1,
        vec![
            [3.5, 1.8, 0.6, 1.0],  // HDR opaque
            [4.0, 2.0, 0.5, 0.25], // HDR fractional alpha
            [0.8, 0.4, 0.2, 0.7],  // LDR fractional alpha
            [5.0, 2.5, 1.2, 0.0],  // zero alpha must zero RGB
        ],
    );
    let premult = premultiply_rgba(&straight).unwrap();
    assert_rgba_close(premult.pixels[0], [3.5, 1.8, 0.6, 1.0], 1e-6, "premult HDR opaque");
    assert_rgba_close(premult.pixels[1], [1.0, 0.5, 0.125, 0.25], 1e-6, "premult HDR frac");
    assert_rgba_close(premult.pixels[2], [0.56, 0.28, 0.14, 0.7], 1e-6, "premult LDR frac");
    assert_eq!(premult.pixels[3], [0.0, 0.0, 0.0, 0.0]);

    let roundtrip = unpremultiply_rgba(&premult).unwrap();
    for i in 0..3 {
        assert_rgba_close(
            roundtrip.pixels[i],
            straight.pixels[i],
            1e-5,
            &format!("roundtrip[{i}]"),
        );
    }
    assert_eq!(roundtrip.pixels[3], [0.0, 0.0, 0.0, 0.0]);

    // unpremultiply_rgba also zeroes dirty RGB when alpha == 0.0.
    let dirty_zero = img(1, 1, vec![[9.0, 8.0, 7.0, 0.0]]);
    assert_eq!(
        unpremultiply_rgba(&dirty_zero).unwrap().pixels[0],
        [0.0, 0.0, 0.0, 0.0]
    );

    // Overflowing division by tiny positive alpha is rejected with InvalidValue.
    let overflow = img(1, 1, vec![[f32::MAX, 0.0, 0.0, 1e-30]]);
    assert_eq!(unpremultiply_rgba(&overflow), Err(ImageError::InvalidValue));
}

#[test]
fn validation_rejects_invalid_radii_non_finite_mismatches_and_bad_params() {
    let valid_img = img(2, 2, vec![[0.5, 0.5, 0.5, 1.0]; 4]);
    let valid_matte = [0.2_f32, 0.4, 0.6, 0.8];

    // Radius > MAX_MATTE_RADIUS (64) and i32::MIN / i32::MAX.
    assert_eq!(
        erode_matte(&valid_matte, 2, 2, MAX_MATTE_RADIUS + 1),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        dilate_matte(&valid_matte, 2, 2, MAX_MATTE_RADIUS + 1),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(choke_matte(&valid_matte, 2, 2, 65), Err(ImageError::InvalidValue));
    assert_eq!(choke_matte(&valid_matte, 2, 2, -65), Err(ImageError::InvalidValue));
    assert_eq!(
        choke_matte(&valid_matte, 2, 2, i32::MIN),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        choke_matte(&valid_matte, 2, 2, i32::MAX),
        Err(ImageError::InvalidValue)
    );

    // Dimension and buffer mismatches.
    assert_eq!(
        erode_matte(&[], 0, 2, 1),
        Err(ImageError::InvalidDimensions)
    );
    assert_eq!(
        dilate_matte(&[], 2, 0, 1),
        Err(ImageError::InvalidDimensions)
    );
    assert_eq!(
        choke_matte(&[], 0, 0, 0),
        Err(ImageError::InvalidDimensions)
    );
    assert_eq!(
        erode_matte(&[0.0; 3], 2, 2, 1),
        Err(ImageError::BufferMismatch)
    );
    assert_eq!(
        dilate_matte(&[0.0; 5], 2, 2, 1),
        Err(ImageError::BufferMismatch)
    );
    assert_eq!(
        choke_matte(&[0.0; 3], 2, 2, 0),
        Err(ImageError::BufferMismatch)
    );
    assert_eq!(
        erode_matte(&valid_matte, usize::MAX, 2, 1),
        Err(ImageError::InvalidDimensions)
    );
    let other_dims = img(3, 2, vec![[0.5, 0.5, 0.5, 0.5]; 6]);
    assert_eq!(
        combine_matte_images(&valid_img, &other_dims, MatteCombineMode::Union),
        Err(ImageError::InvalidDimensions)
    );

    // NaN / Inf in matte slices and images.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_matte = [0.1, bad, 0.3, 0.4];
        assert_eq!(
            erode_matte(&bad_matte, 2, 2, 1),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            dilate_matte(&bad_matte, 2, 2, 1),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            choke_matte(&bad_matte, 2, 2, 0),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_matte_levels(&bad_matte, &MatteLevels::default()),
            Err(ImageError::InvalidValue)
        );

        let bad_img = img(1, 1, vec![[bad, 0.2, 0.3, 0.5]]);
        assert_eq!(
            apply_color_diff_key(&bad_img, &ColorDiffKeyParams::default()),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_luma_key(&bad_img, &LumaKeyParams::default()),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_alpha_levels(&bad_img, &MatteLevels::default()),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            combine_matte_images(
                &img(1, 1, vec![[0.5, 0.5, 0.5, 0.5]]),
                &bad_img,
                MatteCombineMode::Intersect
            ),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            refine_alpha(&bad_img, &MatteRefineParams::default()),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(premultiply_rgba(&bad_img), Err(ImageError::InvalidValue));
        assert_eq!(unpremultiply_rgba(&bad_img), Err(ImageError::InvalidValue));
    }

    // Invalid alpha outside [0, 1].
    for bad_a in [-0.01_f32, 1.01] {
        let bad_alpha_img = img(1, 1, vec![[0.2, 0.3, 0.4, bad_a]]);
        assert_eq!(premultiply_rgba(&bad_alpha_img), Err(ImageError::InvalidValue));
        assert_eq!(
            unpremultiply_rgba(&bad_alpha_img),
            Err(ImageError::InvalidValue)
        );
    }

    // ColorDiffKeyParams validation.
    for bad_params in [
        ColorDiffKeyParams {
            black_clip: 0.5,
            white_clip: 0.5,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            black_clip: 0.7,
            white_clip: 0.3,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            black_clip: f32::NAN,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            white_clip: f32::INFINITY,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_strength: -0.1,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_strength: 1.1,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_strength: f32::NAN,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_balance: -0.01,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_balance: 1.01,
            ..ColorDiffKeyParams::default()
        },
        ColorDiffKeyParams {
            despill_balance: f32::INFINITY,
            ..ColorDiffKeyParams::default()
        },
    ] {
        assert_eq!(
            apply_color_diff_key(&valid_img, &bad_params),
            Err(ImageError::InvalidValue)
        );
    }

    // LumaKeyParams validation.
    for bad_params in [
        LumaKeyParams {
            low_clip: 0.5,
            high_clip: 0.5,
            invert: false,
        },
        LumaKeyParams {
            low_clip: 0.8,
            high_clip: 0.2,
            invert: true,
        },
        LumaKeyParams {
            low_clip: f32::NAN,
            high_clip: 0.9,
            invert: false,
        },
        LumaKeyParams {
            low_clip: 0.1,
            high_clip: f32::INFINITY,
            invert: false,
        },
    ] {
        assert_eq!(
            apply_luma_key(&valid_img, &bad_params),
            Err(ImageError::InvalidValue)
        );
    }

    // MatteLevels validation.
    for bad_levels in [
        MatteLevels {
            black_clip: 0.5,
            white_clip: 0.5,
            gamma: 1.0,
        },
        MatteLevels {
            black_clip: 0.8,
            white_clip: 0.2,
            gamma: 1.0,
        },
        MatteLevels {
            black_clip: 0.0,
            white_clip: 1.0,
            gamma: 0.0,
        },
        MatteLevels {
            black_clip: 0.0,
            white_clip: 1.0,
            gamma: -1.5,
        },
        MatteLevels {
            black_clip: f32::NAN,
            white_clip: 1.0,
            gamma: 1.0,
        },
        MatteLevels {
            black_clip: 0.0,
            white_clip: f32::INFINITY,
            gamma: 1.0,
        },
        MatteLevels {
            black_clip: 0.0,
            white_clip: 1.0,
            gamma: f32::NAN,
        },
    ] {
        assert_eq!(
            apply_matte_levels(&valid_matte, &bad_levels),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_alpha_levels(&valid_img, &bad_levels),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_matte_levels(&[], &bad_levels),
            Err(ImageError::InvalidValue)
        );
    }

    // MatteRefineParams validation.
    for bad_params in [
        MatteRefineParams {
            choke: 65,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            choke: -65,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            choke: i32::MIN,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            feather_sigma: -0.01,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            feather_sigma: 256.01,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            feather_sigma: f32::NAN,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            feather_sigma: f32::INFINITY,
            ..MatteRefineParams::default()
        },
        MatteRefineParams {
            levels: MatteLevels {
                black_clip: 0.5,
                white_clip: 0.5,
                gamma: 1.0,
            },
            ..MatteRefineParams::default()
        },
    ] {
        assert_eq!(
            refine_alpha(&valid_img, &bad_params),
            Err(ImageError::InvalidValue)
        );
    }
}
