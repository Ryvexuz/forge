use compositor::{
    AscCdlParams, ColorWheelsGrade, HslQualifierParams, ImageError, ImageRgba,
    MAX_TONE_CURVE_POINTS, MIN_TONE_CURVE_POINTS, RgbToneCurves, ToneCurve, apply_asc_cdl,
    apply_secondary_grade, apply_tone_curves, asc_cdl_pixel, compute_histogram,
    compute_vectorscope, compute_waveform_and_parade, extract_hsl_qualifier_matte,
    grade_pixel_scalar, smpte75_targets,
};

const LUMA_R: f64 = 0.2126;
const LUMA_G: f64 = 0.7152;
const LUMA_B: f64 = 0.0722;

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

fn assert_rgb_close(actual: [f32; 3], expected: [f32; 3], tol: f32, label: &str) {
    for c in 0..3 {
        assert_close(actual[c], expected[c], tol, &format!("{label}[{c}]"));
    }
}

fn assert_rgba_close(actual: [f32; 4], expected: [f32; 4], tol: f32, label: &str) {
    for c in 0..4 {
        assert_close(actual[c], expected[c], tol, &format!("{label}[{c}]"));
    }
}

fn smoothstep_ref(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn asc_cdl_ref(rgb: [f32; 3], p: &AscCdlParams) -> [f32; 3] {
    let mut sop = [0.0_f64; 3];
    for c in 0..3 {
        let base = (f64::from(rgb[c]) * f64::from(p.slope[c]) + f64::from(p.offset[c])).max(0.0);
        let exp = f64::from(p.power[c]);
        sop[c] = if base == 0.0 && exp == 0.0 {
            1.0
        } else {
            base.powf(exp)
        };
    }
    let luma = LUMA_R * sop[0] + LUMA_G * sop[1] + LUMA_B * sop[2];
    let sat = f64::from(p.saturation);
    [
        (luma + sat * (sop[0] - luma)) as f32,
        (luma + sat * (sop[1] - luma)) as f32,
        (luma + sat * (sop[2] - luma)) as f32,
    ]
}

fn hsl_rgb(hue_deg: f64, sat: f64, luma_hsl: f64) -> [f32; 3] {
    let c = (1.0 - (2.0 * luma_hsl - 1.0).abs()) * sat;
    let h = hue_deg.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = luma_hsl - 0.5 * c;
    [(r1 + m) as f32, (g1 + m) as f32, (b1 + m) as f32]
}

fn vectorscope_coord(cb: f64, cr: f64, size: u32) -> (usize, usize) {
    let scale = f64::from(size - 1);
    let col = ((cb.clamp(-0.5, 0.5) + 0.5) * scale).round() as usize;
    let row = ((0.5 - cr.clamp(-0.5, 0.5)) * scale).round() as usize;
    (col, row)
}

fn peak_coord(scope: &[u32], size: usize) -> (usize, usize, u32) {
    let mut best_idx = 0;
    let mut best_val = 0;
    for (i, &v) in scope.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }
    (best_idx % size, best_idx / size, best_val)
}

// ============================================================================
// ASC-CDL v1.2
// ============================================================================

#[test]
fn asc_cdl_identity_and_alpha_preservation() {
    let params = AscCdlParams::default();
    assert_eq!(params.slope, [1.0, 1.0, 1.0]);
    assert_eq!(params.offset, [0.0, 0.0, 0.0]);
    assert_eq!(params.power, [1.0, 1.0, 1.0]);
    assert_eq!(params.saturation, 1.0);

    let samples = [
        [0.0_f32, 0.0, 0.0, 0.0],
        [0.18, 0.42, 0.77, 0.25],
        [1.0, 0.5, 0.25, 0.8],
        [2.5, 1.25, 4.0, 1.0],
    ];
    for p in samples {
        let out = asc_cdl_pixel([p[0], p[1], p[2]], &params).unwrap();
        assert_rgb_close(out, [p[0], p[1], p[2]], 1e-6, "identity pixel");
    }

    let src = img(2, 2, samples.to_vec());
    let dst = apply_asc_cdl(&src, &params).unwrap();
    assert_eq!(dst.width, 2);
    assert_eq!(dst.height, 2);
    for (i, (&actual, &expected)) in dst.pixels.iter().zip(samples.iter()).enumerate() {
        assert_rgba_close(actual, expected, 1e-6, &format!("identity img[{i}]"));
    }
}

#[test]
fn asc_cdl_analytic_sop_s_clamp_and_rec709_sat() {
    let params = AscCdlParams {
        slope: [1.3, 0.9, 1.15],
        offset: [-0.25, 0.05, -0.4],
        power: [1.4, 0.8, 2.2],
        saturation: 1.35,
    };

    let cases = [
        // Channel 0 and 2 go negative before power and must clamp to 0.0.
        [0.1, 0.4, 0.2],
        // Midtones and HDR highlights must stay unclipped above 1.0.
        [0.5, 0.6, 0.7],
        [1.8, 1.1, 2.0],
        [-0.5, 0.2, 0.9],
    ];
    for rgb in cases {
        let actual = asc_cdl_pixel(rgb, &params).unwrap();
        let expected = asc_cdl_ref(rgb, &params);
        assert_rgb_close(actual, expected, 1e-5, "sop+s parity");
    }

    // Verify negative value clamped before fractional power (would be NaN if unclamped).
    let clamped = asc_cdl_pixel(
        [0.1, 0.5, 0.1],
        &AscCdlParams {
            slope: [1.0; 3],
            offset: [-0.5, 0.0, -0.5],
            power: [0.5, 1.0, 0.5],
            saturation: 1.0,
        },
    )
    .unwrap();
    assert_rgb_close(clamped, [0.0, 0.5, 0.0], 1e-6, "clamp before powf");

    // Verify saturation == 0.0 collapses RGB to Rec.709 luminance.
    let desat = asc_cdl_pixel(
        [0.9, 0.3, 0.1],
        &AscCdlParams {
            slope: [1.0; 3],
            offset: [0.0; 3],
            power: [1.0; 3],
            saturation: 0.0,
        },
    )
    .unwrap();
    let expected_y = (LUMA_R * 0.9 + LUMA_G * 0.3 + LUMA_B * 0.1) as f32;
    assert_rgb_close(desat, [expected_y; 3], 1e-6, "rec709 desat");

    // Verify 0.0.powf(0.0) == 1.0.
    let zero_pow_zero = asc_cdl_pixel(
        [0.0, 0.0, 0.0],
        &AscCdlParams {
            slope: [1.0; 3],
            offset: [0.0; 3],
            power: [0.0; 3],
            saturation: 1.0,
        },
    )
    .unwrap();
    assert_rgb_close(zero_pow_zero, [1.0, 1.0, 1.0], 1e-6, "0^0 == 1");

    // Image alpha preserved unchanged across non-trivial SOP+S.
    let src = img(
        2,
        1,
        vec![[0.1, 0.4, 0.2, 0.33], [1.8, 1.1, 2.0, 0.77]],
    );
    let out = apply_asc_cdl(&src, &params).unwrap();
    assert_close(out.pixels[0][3], 0.33, 0.0, "alpha[0]");
    assert_close(out.pixels[1][3], 0.77, 0.0, "alpha[1]");
    assert_rgb_close(
        [out.pixels[1][0], out.pixels[1][1], out.pixels[1][2]],
        asc_cdl_ref([1.8, 1.1, 2.0], &params),
        1e-5,
        "img hdr sop+s",
    );
}

#[test]
fn asc_cdl_rejects_negative_and_non_finite() {
    let valid_rgb = [0.2, 0.4, 0.6];

    // Negative slope, power, saturation.
    let invalid_params = [
        AscCdlParams {
            slope: [-0.1, 1.0, 1.0],
            ..AscCdlParams::default()
        },
        AscCdlParams {
            power: [1.0, -0.01, 1.0],
            ..AscCdlParams::default()
        },
        AscCdlParams {
            saturation: -0.5,
            ..AscCdlParams::default()
        },
        AscCdlParams {
            slope: [f32::NAN, 1.0, 1.0],
            ..AscCdlParams::default()
        },
        AscCdlParams {
            offset: [0.0, f32::INFINITY, 0.0],
            ..AscCdlParams::default()
        },
        AscCdlParams {
            power: [1.0, 1.0, f32::NEG_INFINITY],
            ..AscCdlParams::default()
        },
        AscCdlParams {
            saturation: f32::NAN,
            ..AscCdlParams::default()
        },
    ];
    for p in invalid_params {
        assert_eq!(asc_cdl_pixel(valid_rgb, &p), Err(ImageError::InvalidValue));
        let src = img(1, 1, vec![[0.2, 0.4, 0.6, 1.0]]);
        assert_eq!(apply_asc_cdl(&src, &p), Err(ImageError::InvalidValue));
    }

    // Non-finite input pixels.
    for bad in [
        [f32::NAN, 0.5, 0.5],
        [0.5, f32::INFINITY, 0.5],
        [0.5, 0.5, f32::NEG_INFINITY],
    ] {
        assert_eq!(
            asc_cdl_pixel(bad, &AscCdlParams::default()),
            Err(ImageError::InvalidValue)
        );
        let src = img(1, 1, vec![[bad[0], bad[1], bad[2], 1.0]]);
        assert_eq!(
            apply_asc_cdl(&src, &AscCdlParams::default()),
            Err(ImageError::InvalidValue)
        );
    }

    // Overflowing output.
    let overflow = AscCdlParams {
        slope: [1e20, 1.0, 1.0],
        power: [4.0, 1.0, 1.0],
        ..AscCdlParams::default()
    };
    assert_eq!(
        asc_cdl_pixel([10.0, 0.5, 0.5], &overflow),
        Err(ImageError::InvalidValue)
    );

    // Invalid image dimensions.
    assert_eq!(
        apply_asc_cdl(&img(0, 1, vec![]), &AscCdlParams::default()),
        Err(ImageError::InvalidDimensions)
    );
}

// ============================================================================
// Fritsch-Carlson Monotone Tone Curves
// ============================================================================

#[test]
fn tone_curve_identity_and_clamping() {
    let id = ToneCurve::identity();
    assert_eq!(id, ToneCurve::default());
    assert_eq!(id.points(), &[[0.0, 0.0], [1.0, 1.0]]);

    for i in 0..=100 {
        let x = i as f32 / 100.0;
        assert_close(id.eval(x), x, 1e-6, "identity eval");
    }
    assert_close(id.eval(-0.5), 0.0, 1e-6, "clamp low");
    assert_close(id.eval(1.5), 1.0, 1e-6, "clamp high");
    assert!(id.eval(f32::NAN).is_nan());

    // Interior domain clamps to first/last control point values.
    let sub = ToneCurve::new(vec![[0.2, 0.15], [0.8, 0.85]]).unwrap();
    assert_close(sub.eval(0.0), 0.15, 1e-6, "sub clamp low");
    assert_close(sub.eval(0.2), 0.15, 1e-6, "sub left knot");
    assert_close(sub.eval(0.5), 0.5, 1e-6, "sub mid");
    assert_close(sub.eval(0.8), 0.85, 1e-6, "sub right knot");
    assert_close(sub.eval(1.0), 0.85, 1e-6, "sub clamp high");
}

#[test]
fn tone_curve_validation_errors() {
    assert_eq!(MIN_TONE_CURVE_POINTS, 2);
    assert_eq!(MAX_TONE_CURVE_POINTS, 64);

    // < 2 points.
    assert_eq!(ToneCurve::new(vec![]), Err(ImageError::InvalidValue));
    assert_eq!(
        ToneCurve::new(vec![[0.0, 0.0]]),
        Err(ImageError::InvalidValue)
    );

    // 64 points accepted, 65 rejected.
    let pts64: Vec<[f32; 2]> = (0..64)
        .map(|i| {
            let x = i as f32 / 63.0;
            [x, x * x]
        })
        .collect();
    assert!(ToneCurve::new(pts64).is_ok());

    let pts65: Vec<[f32; 2]> = (0..65)
        .map(|i| {
            let x = i as f32 / 64.0;
            [x, x]
        })
        .collect();
    assert_eq!(ToneCurve::new(pts65), Err(ImageError::InvalidValue));

    // Non-strictly-increasing x.
    assert_eq!(
        ToneCurve::new(vec![[0.0, 0.0], [0.5, 0.5], [0.5, 0.8], [1.0, 1.0]]),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        ToneCurve::new(vec![[0.0, 0.0], [0.6, 0.6], [0.4, 0.4], [1.0, 1.0]]),
        Err(ImageError::InvalidValue)
    );

    // Out-of-range x.
    assert_eq!(
        ToneCurve::new(vec![[-0.01, 0.0], [1.0, 1.0]]),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        ToneCurve::new(vec![[0.0, 0.0], [1.01, 1.0]]),
        Err(ImageError::InvalidValue)
    );

    // Non-finite x or y.
    for bad in [
        vec![[f32::NAN, 0.0], [1.0, 1.0]],
        vec![[0.0, f32::NAN], [1.0, 1.0]],
        vec![[0.0, 0.0], [f32::INFINITY, 1.0]],
        vec![[0.0, 0.0], [1.0, f32::NEG_INFINITY]],
    ] {
        assert_eq!(ToneCurve::new(bad), Err(ImageError::InvalidValue));
    }
}

#[test]
fn tone_curve_fritsch_carlson_monotonicity_and_zero_overshoot() {
    // Sharp step with flat plateaus that classic cubic splines badly overshoot.
    let step_pts = vec![
        [0.0, 0.0],
        [0.25, 0.0],
        [0.45, 0.0],
        [0.50, 0.9],
        [0.55, 0.9],
        [0.80, 0.9],
        [1.0, 1.0],
    ];
    let curve = ToneCurve::new(step_pts.clone()).unwrap();

    // Knots interpolated exactly.
    for &[x, y] in &step_pts {
        assert_close(curve.eval(x), y, 1e-6, "step knot");
    }

    // Dense monotonicity and plateau zero-overshoot check.
    let steps = 2000;
    let mut prev = curve.eval(0.0);
    for i in 1..=steps {
        let x = i as f32 / steps as f32;
        let y = curve.eval(x);
        assert!(
            y + 1e-6 >= prev,
            "monotonicity violated at x={x}: {y} < {prev}"
        );
        assert!(
            (0.0..=1.0).contains(&y),
            "range violated at x={x}: {y}"
        );
        if x <= 0.45 {
            assert_close(y, 0.0, 1e-6, "lower plateau");
        } else if (0.50..=0.80).contains(&x) {
            assert_close(y, 0.9, 1e-6, "upper plateau");
        }
        prev = y;
    }

    // Also test steep non-monotone peak (should have zero overshoot beyond [y_k, y_{k+1}]).
    let peak_pts = vec![[0.0, 0.1], [0.4, 0.1], [0.5, 0.95], [0.6, 0.1], [1.0, 0.1]];
    let peak = ToneCurve::new(peak_pts).unwrap();
    for i in 0..=1000 {
        let x = i as f32 / 1000.0;
        let y = peak.eval(x);
        assert!(
            (0.1 - 1e-6..=0.95 + 1e-6).contains(&y),
            "peak overshoot at x={x}: {y}"
        );
    }
}

#[test]
fn apply_tone_curves_order_and_alpha_preservation() {
    // Distinct per-channel and master curves so RGB-then-master order is distinguishable.
    let master = ToneCurve::new(vec![[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]]).unwrap();
    let red = ToneCurve::new(vec![[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]]).unwrap();
    let green = ToneCurve::new(vec![[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]).unwrap();
    let blue = ToneCurve::new(vec![[0.0, 0.2], [1.0, 0.8]]).unwrap();
    let curves = RgbToneCurves {
        master: master.clone(),
        red: red.clone(),
        green: green.clone(),
        blue: blue.clone(),
    };

    let src = img(
        2,
        1,
        vec![[0.5, 0.5, 0.5, 0.42], [0.2, 0.8, 0.1, 0.91]],
    );
    let out = apply_tone_curves(&src, &curves).unwrap();
    for (i, &p) in src.pixels.iter().enumerate() {
        let expected = [
            master.eval(red.eval(p[0])),
            master.eval(green.eval(p[1])),
            master.eval(blue.eval(p[2])),
            p[3],
        ];
        assert_rgba_close(out.pixels[i], expected, 1e-6, &format!("curve[{i}]"));
        assert_close(out.pixels[i][3], p[3], 0.0, "alpha preserved");
    }

    // Verify RGB-then-master differs from master-then-RGB on red=0.5.
    assert!((out.pixels[0][0] - red.eval(master.eval(0.5))).abs() > 0.05);

    // Default curves are identity.
    let id_out = apply_tone_curves(&src, &RgbToneCurves::default()).unwrap();
    for (a, b) in id_out.pixels.iter().zip(src.pixels.iter()) {
        assert_rgba_close(*a, *b, 1e-6, "identity curves");
    }
}

// ============================================================================
// HSL Secondary Qualifier
// ============================================================================

#[test]
fn hsl_qualifier_circular_hue_wraparound() {
    let params = HslQualifierParams {
        hue_center_deg: 0.0,
        hue_width_deg: 20.0, // core covers [-10°, +10°] == [350°, 360°) U [0°, 10°]
        hue_softness_deg: 0.0,
        sat_min: 0.5,
        sat_max: 1.0,
        sat_softness: 0.0,
        luma_min: 0.0,
        luma_max: 1.0,
        luma_softness: 0.0,
        invert: false,
    };

    let src = img(
        5,
        1,
        vec![
            [hsl_rgb(355.0, 1.0, 0.5)[0], hsl_rgb(355.0, 1.0, 0.5)[1], hsl_rgb(355.0, 1.0, 0.5)[2], 0.2],
            [hsl_rgb(0.0, 1.0, 0.5)[0], hsl_rgb(0.0, 1.0, 0.5)[1], hsl_rgb(0.0, 1.0, 0.5)[2], 0.4],
            [hsl_rgb(5.0, 1.0, 0.5)[0], hsl_rgb(5.0, 1.0, 0.5)[1], hsl_rgb(5.0, 1.0, 0.5)[2], 0.6],
            [hsl_rgb(180.0, 1.0, 0.5)[0], hsl_rgb(180.0, 1.0, 0.5)[1], hsl_rgb(180.0, 1.0, 0.5)[2], 0.8],
            [0.5, 0.5, 0.5, 1.0],
        ],
    );
    let matte = extract_hsl_qualifier_matte(&src, &params).unwrap();
    for (i, &px) in matte.pixels.iter().enumerate().take(3) {
        assert_rgba_close(px, [1.0, 1.0, 1.0, 1.0], 1e-6, &format!("wrap[{i}]"));
    }
    assert_rgba_close(matte.pixels[3], [0.0, 0.0, 0.0, 1.0], 1e-6, "cyan excluded");
    assert_rgba_close(matte.pixels[4], [0.0, 0.0, 0.0, 1.0], 1e-6, "neutral excluded");

    // Equivalent wrapped centers (-360°, 360°, 720°) match 0°.
    for center in [-360.0_f32, 360.0, 720.0] {
        let p2 = HslQualifierParams {
            hue_center_deg: center,
            ..params
        };
        let m2 = extract_hsl_qualifier_matte(&src, &p2).unwrap();
        assert_eq!(m2, matte);
    }
}

#[test]
fn hsl_qualifier_smoothstep_feathering_and_invert() {
    let params = HslQualifierParams {
        hue_center_deg: 0.0,
        hue_width_deg: 20.0,    // half-width = 10°
        hue_softness_deg: 20.0, // feather from 10° to 30°
        sat_min: 0.0,
        sat_max: 1.0,
        sat_softness: 0.0,
        luma_min: 0.0,
        luma_max: 1.0,
        luma_softness: 0.0,
        invert: false,
    };

    let test_hues = [5.0_f64, 15.0, 20.0, 25.0, 35.0, 340.0];
    let pixels: Vec<[f32; 4]> = test_hues
        .iter()
        .map(|&h| {
            let c = hsl_rgb(h, 1.0, 0.5);
            [c[0], c[1], c[2], 1.0]
        })
        .collect();
    let src = img(test_hues.len(), 1, pixels);
    let matte = extract_hsl_qualifier_matte(&src, &params).unwrap();

    for (i, &h) in test_hues.iter().enumerate() {
        let dist = h.min(360.0 - h);
        let expected = if dist <= 10.0 {
            1.0
        } else {
            1.0 - smoothstep_ref(10.0, 30.0, dist)
        } as f32;
        assert_close(matte.pixels[i][0], expected, 1e-4, &format!("hue feather {h}°"));
    }

    // Invert yields exact complement 1.0 - m.
    let inv_params = HslQualifierParams {
        invert: true,
        ..params
    };
    let inv_matte = extract_hsl_qualifier_matte(&src, &inv_params).unwrap();
    for (i, (&m, &mi)) in matte.pixels.iter().zip(inv_matte.pixels.iter()).enumerate() {
        assert_close(mi[0], 1.0 - m[0], 1e-6, &format!("invert[{i}]"));
        assert_close(mi[3], 1.0, 0.0, "matte alpha == 1");
    }

    // Saturation and luma smoothstep feathering:
    // sat core [0.4, 0.8] with 0.2 feather -> [0.2, 0.4] up and [0.8, 1.0] down.
    // luma core [0.3, 0.7] with 0.2 feather -> [0.1, 0.3] up and [0.7, 0.9] down.
    let sl_params = HslQualifierParams {
        hue_center_deg: 0.0,
        hue_width_deg: 360.0,
        hue_softness_deg: 0.0,
        sat_min: 0.4,
        sat_max: 0.8,
        sat_softness: 0.2,
        luma_min: 0.3,
        luma_max: 0.7,
        luma_softness: 0.2,
        invert: false,
    };
    // 1. Grayish red with sat=0.3 (midpoint of [0.2, 0.4] -> smoothstep = 0.5) and luma in [0.3, 0.7].
    let mid_sat_rgb = hsl_rgb(0.0, 0.3, 0.5);
    let mid_sat_luma = LUMA_R * f64::from(mid_sat_rgb[0])
        + LUMA_G * f64::from(mid_sat_rgb[1])
        + LUMA_B * f64::from(mid_sat_rgb[2]);
    assert!((0.3..=0.7).contains(&mid_sat_luma));
    // 2. Pure gray (sat=0.0, luma=0.5) -> sat matte = 0.0.
    // 3. Cyan with sat=0.6 (inside [0.4, 0.8]) and Rec.709 luma=0.8 (midpoint of [0.7, 0.9] -> 0.5).
    let high_luma_hsl = (0.8 - 0.34488) / 0.65512;
    let high_luma_rgb = hsl_rgb(180.0, 0.6, high_luma_hsl);
    let high_luma_y = LUMA_R * f64::from(high_luma_rgb[0])
        + LUMA_G * f64::from(high_luma_rgb[1])
        + LUMA_B * f64::from(high_luma_rgb[2]);
    assert_close(high_luma_y as f32, 0.8, 1e-5, "high luma target");
    // 4. Cyan with sat=0.6 (inside [0.4, 0.8]) and Rec.709 luma=0.2 (midpoint of [0.1, 0.3] -> 0.5).
    let low_luma_hsl = 0.2 / 1.34488;
    let low_luma_rgb = hsl_rgb(180.0, 0.6, low_luma_hsl);
    let low_luma_y = LUMA_R * f64::from(low_luma_rgb[0])
        + LUMA_G * f64::from(low_luma_rgb[1])
        + LUMA_B * f64::from(low_luma_rgb[2]);
    assert_close(low_luma_y as f32, 0.2, 1e-5, "low luma target");

    // 5. Cyan with sat=0.6 and Rec.709 luma=0.25 (75% across [0.1, 0.3] -> smoothstep = 0.84375).
    let q_low_luma_rgb = hsl_rgb(180.0, 0.6, 0.25 / 1.34488);
    let q_low_luma_y = LUMA_R * f64::from(q_low_luma_rgb[0])
        + LUMA_G * f64::from(q_low_luma_rgb[1])
        + LUMA_B * f64::from(q_low_luma_rgb[2]);
    assert_close(q_low_luma_y as f32, 0.25, 1e-5, "q_low luma target");

    let sl_src = img(
        5,
        1,
        vec![
            [mid_sat_rgb[0], mid_sat_rgb[1], mid_sat_rgb[2], 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [high_luma_rgb[0], high_luma_rgb[1], high_luma_rgb[2], 1.0],
            [low_luma_rgb[0], low_luma_rgb[1], low_luma_rgb[2], 1.0],
            [q_low_luma_rgb[0], q_low_luma_rgb[1], q_low_luma_rgb[2], 1.0],
        ],
    );
    let sl_matte = extract_hsl_qualifier_matte(&sl_src, &sl_params).unwrap();
    assert_close(sl_matte.pixels[0][0], 0.5, 1e-4, "sat feather midpoint");
    assert_close(sl_matte.pixels[1][0], 0.0, 1e-6, "achromatic outside sat");
    assert_close(
        sl_matte.pixels[2][0],
        0.5,
        1e-4,
        "high luma feather midpoint",
    );
    assert_close(
        sl_matte.pixels[3][0],
        0.5,
        1e-4,
        "low luma feather midpoint",
    );
    assert_close(
        sl_matte.pixels[4][0],
        smoothstep_ref(0.1, 0.3, 0.25) as f32,
        1e-4,
        "low luma feather 75%",
    );
}

#[test]
fn hsl_secondary_grade_isolates_red_patch_and_mix() {
    let red = [0.9_f32, 0.1, 0.1, 0.7];
    let blue = [0.1_f32, 0.1, 0.9, 0.4];
    let neutral = [0.5_f32, 0.5, 0.5, 0.9];
    let hdr_neutral = [1.8_f32, 1.8, 1.8, 0.6];
    let src = img(2, 2, vec![red, blue, neutral, hdr_neutral]);

    let params = HslQualifierParams {
        hue_center_deg: 0.0,
        hue_width_deg: 30.0,
        hue_softness_deg: 10.0,
        sat_min: 0.5,
        sat_max: 1.0,
        sat_softness: 0.05,
        luma_min: 0.0,
        luma_max: 1.0,
        luma_softness: 0.0,
        invert: false,
    };
    let grade = ColorWheelsGrade {
        lift: [0.05, -0.02, 0.0],
        gamma: [1.2, 0.9, 1.0],
        gain: [1.1, 0.8, 1.3],
        saturation: 0.4,
        exposure_stops: 0.2,
    };
    let expected_red = grade_pixel_scalar([red[0], red[1], red[2]], &grade);

    // mix = 1.0: red graded fully, blue/neutral/hdr_neutral bit-for-bit untouched.
    let full = apply_secondary_grade(&src, &params, &grade, 1.0).unwrap();
    assert_rgba_close(
        full.pixels[0],
        [expected_red[0], expected_red[1], expected_red[2], red[3]],
        1e-6,
        "red patch fully graded",
    );
    assert_eq!(full.pixels[1], blue);
    assert_eq!(full.pixels[2], neutral);
    assert_eq!(full.pixels[3], hdr_neutral);

    // mix = 0.0: every pixel bit-for-bit untouched.
    let zero = apply_secondary_grade(&src, &params, &grade, 0.0).unwrap();
    assert_eq!(zero.pixels, src.pixels);

    // mix = 0.35: exact linear blend on red, others unchanged.
    let mix = 0.35_f32;
    let partial = apply_secondary_grade(&src, &params, &grade, mix).unwrap();
    for c in 0..3 {
        let exp = red[c] * (1.0 - mix) + expected_red[c] * mix;
        assert_close(partial.pixels[0][c], exp, 1e-6, &format!("partial red[{c}]"));
    }
    assert_close(partial.pixels[0][3], red[3], 0.0, "partial red alpha");
    assert_eq!(partial.pixels[1], blue);
    assert_eq!(partial.pixels[2], neutral);
    assert_eq!(partial.pixels[3], hdr_neutral);
}

#[test]
fn hsl_qualifier_rejects_invalid_params() {
    let src = img(1, 1, vec![[0.5, 0.2, 0.2, 1.0]]);
    let grade = ColorWheelsGrade::default();

    let invalid = [
        HslQualifierParams {
            hue_center_deg: f32::NAN,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            hue_width_deg: -1.0,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            hue_width_deg: 361.0,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            hue_softness_deg: -0.1,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            hue_softness_deg: 361.0,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            sat_min: 0.7,
            sat_max: 0.3,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            sat_max: 1.1,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            sat_softness: -0.1,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            luma_min: 0.8,
            luma_max: 0.2,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            luma_min: -0.1,
            ..HslQualifierParams::default()
        },
        HslQualifierParams {
            luma_softness: 1.5,
            ..HslQualifierParams::default()
        },
    ];
    for p in invalid {
        assert_eq!(
            extract_hsl_qualifier_matte(&src, &p),
            Err(ImageError::InvalidValue)
        );
        assert_eq!(
            apply_secondary_grade(&src, &p, &grade, 1.0),
            Err(ImageError::InvalidValue)
        );
    }

    // Invalid mix.
    for bad_mix in [-0.01_f32, 1.01, f32::NAN, f32::INFINITY] {
        assert_eq!(
            apply_secondary_grade(&src, &HslQualifierParams::default(), &grade, bad_mix),
            Err(ImageError::InvalidValue)
        );
    }

    // Non-finite grade field.
    let bad_grade = ColorWheelsGrade {
        exposure_stops: f32::NAN,
        ..ColorWheelsGrade::default()
    };
    assert_eq!(
        apply_secondary_grade(&src, &HslQualifierParams::default(), &bad_grade, 1.0),
        Err(ImageError::InvalidValue)
    );
}

// ============================================================================
// Histogram
// ============================================================================

#[test]
fn histogram_conservation_distribution_and_hdr_clips() {
    let pixels = vec![
        [-0.2_f32, 0.0, 0.5, 1.0],
        [0.25, 0.5, 1.0, 1.0],
        [1.0, 1.4, -0.5, 1.0],
        [1.5, 0.75, 2.2, 1.0],
    ];
    let src = img(2, 2, pixels.clone());
    let total = 4_u64;
    let bins = 4;
    let h = compute_histogram(&src, bins).unwrap();

    assert_eq!(h.bins, bins);
    assert_eq!(h.r.iter().sum::<u64>(), total);
    assert_eq!(h.g.iter().sum::<u64>(), total);
    assert_eq!(h.b.iter().sum::<u64>(), total);
    assert_eq!(h.luma.iter().sum::<u64>(), total);

    // Exact bin distribution for bins=4: [0,0.25), [0.25,0.5), [0.5,0.75), [0.75,1.0].
    assert_eq!(h.r, vec![1, 1, 0, 2]);
    assert_eq!(h.g, vec![1, 0, 1, 2]);
    assert_eq!(h.b, vec![1, 0, 1, 2]);

    let expected_luma: Vec<usize> = pixels
        .iter()
        .map(|p| {
            let y = LUMA_R * f64::from(p[0]) + LUMA_G * f64::from(p[1]) + LUMA_B * f64::from(p[2]);
            (y.clamp(0.0, 1.0) * bins as f64)
                .floor()
                .min((bins - 1) as f64) as usize
        })
        .collect();
    let mut luma_ref = vec![0_u64; bins];
    for idx in expected_luma {
        luma_ref[idx] += 1;
    }
    assert_eq!(h.luma, luma_ref);

    // HDR clip counters: low (< 0.0) and high (> 1.0).
    assert_eq!(h.low_clip, [1, 0, 1]);
    assert_eq!(h.high_clip, [1, 1, 1]);

    // Reject bins == 0 and invalid images.
    assert_eq!(compute_histogram(&src, 0), Err(ImageError::InvalidValue));
    assert_eq!(
        compute_histogram(&img(0, 1, vec![]), 16),
        Err(ImageError::InvalidDimensions)
    );
}

// ============================================================================
// Waveform & RGB Parade
// ============================================================================

#[test]
fn waveform_and_parade_linear_ramp_diagonal_alignment() {
    let w = 16;
    let h = 4;
    let trace_h = 16_u32;
    let mut pixels = Vec::with_capacity(w * h);
    for _y in 0..h {
        for x in 0..w {
            let t = x as f32 / (w - 1) as f32;
            // Distinct channel ramps: R ascending, G descending, B half-scale ascending.
            pixels.push([t, 1.0 - t, 0.5 * t, 1.0]);
        }
    }
    let src = img(w, h, pixels);
    let scope = compute_waveform_and_parade(&src, trace_h).unwrap();

    assert_eq!(scope.width, w as u32);
    assert_eq!(scope.height, trace_h);
    assert_eq!(scope.luma.len(), w * trace_h as usize);
    assert_eq!(scope.r.len(), w * trace_h as usize);
    assert_eq!(scope.g.len(), w * trace_h as usize);
    assert_eq!(scope.b.len(), w * trace_h as usize);

    for x in 0..w {
        let t = f64::from(x as f32 / (w - 1) as f32);
        let r_val = t;
        let g_val = 1.0 - t;
        let b_val = 0.5 * t;
        let y_val = LUMA_R * r_val + LUMA_G * g_val + LUMA_B * b_val;

        let expected_row =
            |v: f64| ((1.0 - v.clamp(0.0, 1.0)) * f64::from(trace_h - 1)).round() as usize;

        // Every column has exactly h samples landing on its exact diagonal row (top-down: row 0 = 1.0).
        let rr = expected_row(r_val);
        let rg = expected_row(g_val);
        let rb = expected_row(b_val);
        let ry = expected_row(y_val);
        assert_eq!(scope.r[rr * w + x], h as u32, "R diagonal at col {x}");
        assert_eq!(scope.g[rg * w + x], h as u32, "G diagonal at col {x}");
        assert_eq!(scope.b[rb * w + x], h as u32, "B diagonal at col {x}");
        assert_eq!(scope.luma[ry * w + x], h as u32, "luma diagonal at col {x}");

        // Verify no stray hits in other rows of this column.
        let col_sum = |buf: &[u32]| (0..trace_h as usize).map(|r| buf[r * w + x]).sum::<u32>();
        assert_eq!(col_sum(&scope.r), h as u32);
        assert_eq!(col_sum(&scope.g), h as u32);
        assert_eq!(col_sum(&scope.b), h as u32);
        assert_eq!(col_sum(&scope.luma), h as u32);
    }

    // HDR values clamp to row 0 (top) and row trace_h - 1 (bottom).
    let hdr = img(2, 1, vec![[-0.5, 1.5, 0.5, 1.0], [1.5, -0.5, 0.5, 1.0]]);
    let hdr_scope = compute_waveform_and_parade(&hdr, 5).unwrap();
    assert_eq!(hdr_scope.r[4 * 2], 1);
    assert_eq!(hdr_scope.g[0], 1);
    assert_eq!(hdr_scope.r[1], 1);
    assert_eq!(hdr_scope.g[4 * 2 + 1], 1);

    // Reject trace_height == 0 and invalid images.
    assert_eq!(
        compute_waveform_and_parade(&src, 0),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        compute_waveform_and_parade(&img(0, 1, vec![]), 8),
        Err(ImageError::InvalidDimensions)
    );
}

// ============================================================================
// Vectorscope & 75% SMPTE Color Bars
// ============================================================================

#[test]
fn vectorscope_smpte75_targets_and_neutral_center() {
    let size = 129_u32; // odd size gives exact integer center (64, 64)
    let targets = smpte75_targets();
    assert_eq!(targets.len(), 6);

    let bar_rgb: [(&str, [f32; 3]); 6] = [
        ("Yellow", [0.75, 0.75, 0.0]),
        ("Cyan", [0.0, 0.75, 0.75]),
        ("Green", [0.0, 0.75, 0.0]),
        ("Magenta", [0.75, 0.0, 0.75]),
        ("Red", [0.75, 0.0, 0.0]),
        ("Blue", [0.0, 0.0, 0.75]),
    ];

    // Verify each target matches analytic Rec.709 YCbCr and peaks within 1 bin on its own patch.
    let mut combined_pixels = Vec::new();
    for ((target_name, cb, cr), (bar_name, rgb)) in targets.iter().zip(bar_rgb.iter()) {
        assert_eq!(target_name, bar_name);

        let y = LUMA_R * f64::from(rgb[0]) + LUMA_G * f64::from(rgb[1]) + LUMA_B * f64::from(rgb[2]);
        let exp_cb = (f64::from(rgb[2]) - y) / 1.8556;
        let exp_cr = (f64::from(rgb[0]) - y) / 1.5748;
        assert_close(*cb, exp_cb as f32, 1e-6, &format!("{bar_name} Cb"));
        assert_close(*cr, exp_cr as f32, 1e-6, &format!("{bar_name} Cr"));

        let patch = vec![[rgb[0], rgb[1], rgb[2], 1.0]; 16];
        combined_pixels.extend_from_slice(&patch);
        let scope = compute_vectorscope(&img(4, 4, patch), size).unwrap();
        assert_eq!(scope.size, size);
        assert_eq!(scope.density.len(), (size * size) as usize);

        let (exp_col, exp_row) = vectorscope_coord(f64::from(*cb), f64::from(*cr), size);
        let (act_col, act_row, count) = peak_coord(&scope.density, size as usize);
        assert_eq!(count, 16, "{bar_name} peak count");
        assert!(
            act_col.abs_diff(exp_col) <= 1 && act_row.abs_diff(exp_row) <= 1,
            "{bar_name} peak ({act_col}, {act_row}) != target ({exp_col}, {exp_row})"
        );
    }

    // Combined 6-bar synthetic SMPTE frame hits every target bin with exact count 16.
    let combined = compute_vectorscope(&img(24, 4, combined_pixels), size).unwrap();
    for &(name, cb, cr) in &targets {
        let (col, row) = vectorscope_coord(f64::from(cb), f64::from(cr), size);
        assert_eq!(
            combined.density[row * size as usize + col],
            16,
            "combined bar {name} missing at ({col}, {row})"
        );
    }

    // Neutral black, gray, white all land exactly at center (64, 64).
    let neutrals = img(
        4,
        1,
        vec![
            [0.0, 0.0, 0.0, 1.0],
            [0.18, 0.18, 0.18, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let nscope = compute_vectorscope(&neutrals, size).unwrap();
    let center = (size / 2) as usize;
    assert_eq!(nscope.density[center * size as usize + center], 4);
    assert_eq!(nscope.density.iter().sum::<u32>(), 4);

    // Reject size == 0 and invalid images.
    assert_eq!(compute_vectorscope(&neutrals, 0), Err(ImageError::InvalidValue));
    assert_eq!(
        compute_vectorscope(&img(0, 1, vec![]), 32),
        Err(ImageError::InvalidDimensions)
    );
}
