use compositor::image::ImageRgba;
use compositor::white_balance::{
    ChromaticAdaptation, D50_XYZ, D65_XYZ, DAYLIGHT_MAX_K, DAYLIGHT_MIN_K, ILLUMINANT_A_XYZ,
    Illuminant, PLANCKIAN_MAX_K, PLANCKIAN_MIN_K, WhiteBalance, WhiteBalanceError,
    adaptation_matrix, cct_duv_to_xy, cct_to_xy, linear_srgb_to_xyz, mat3_mul, mat3_mul_vec,
    uv_to_xy, uv_to_xyz, xy_to_cct, xy_to_cct_duv, xy_to_uv, xy_to_xyz, xyz_to_linear_srgb,
    xyz_to_uv, xyz_to_xy,
};

const ALL_CATS: [ChromaticAdaptation; 4] = [
    ChromaticAdaptation::Bradford,
    ChromaticAdaptation::Cat02,
    ChromaticAdaptation::VonKries,
    ChromaticAdaptation::XyzScaling,
];

fn max_mat_diff(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> f64 {
    let mut max_err = 0.0_f64;
    for i in 0..3 {
        for j in 0..3 {
            max_err = max_err.max((a[i][j] - b[i][j]).abs());
        }
    }
    max_err
}

fn identity_mat3() -> [[f64; 3]; 3] {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

#[test]
fn daylight_d65_6504k_matches_cie_reference() {
    let [x, y] = cct_to_xy(6504.0, Illuminant::Daylight).expect("valid D65 daylight CCT");
    assert!(
        (x - 0.31271).abs() < 1e-4,
        "D65 x mismatch: got {x}, expected ~0.31271"
    );
    assert!(
        (y - 0.32902).abs() < 1e-4,
        "D65 y mismatch: got {y}, expected ~0.32902"
    );
}

#[test]
fn daylight_d50_5003k_matches_cie_reference() {
    let [x, y] = cct_to_xy(5003.0, Illuminant::Daylight).expect("valid D50 daylight CCT");
    assert!(
        (x - 0.34567).abs() < 1e-4,
        "D50 x mismatch: got {x}, expected ~0.34567"
    );
    assert!(
        (y - 0.35850).abs() < 1e-4,
        "D50 y mismatch: got {y}, expected ~0.35850"
    );
}

#[test]
fn planckian_illuminant_a_2856k_matches_cie_reference() {
    let [x, y] = cct_to_xy(2856.0, Illuminant::Planckian).expect("valid Illuminant A CCT");
    // Kim et al. (2002) cubic spline matches CIE Illuminant A (0.44757, 0.40745) within ~5e-4.
    assert!(
        (x - 0.44757).abs() < 1e-3,
        "Illuminant A x mismatch: got {x}, expected ~0.44757"
    );
    assert!(
        (y - 0.40745).abs() < 2e-4,
        "Illuminant A y mismatch: got {y}, expected ~0.40745"
    );
}

#[test]
fn locus_endpoints_and_monotonic_x_decrease() {
    let mut prev_x = f64::INFINITY;
    for t in [
        1667.0, 2000.0, 2222.0, 3000.0, 4000.0, 6504.0, 12000.0, 25000.0,
    ] {
        let [x, y] = cct_to_xy(t, Illuminant::Planckian).expect("valid Planckian CCT");
        assert!(x > 0.0 && y > 0.0 && x + y < 1.0);
        assert!(x < prev_x, "Planckian x should decrease with T at {t} K");
        prev_x = x;
    }

    let mut prev_dx = f64::INFINITY;
    for t in [4000.0, 5003.0, 6504.0, 7000.0, 10000.0, 25000.0] {
        let [x, y] = cct_to_xy(t, Illuminant::Daylight).expect("valid Daylight CCT");
        assert!(x > 0.0 && y > 0.0 && x + y < 1.0);
        assert!(x < prev_dx, "Daylight x should decrease with T at {t} K");
        prev_dx = x;
    }
}

#[test]
fn xy_to_cct_round_trip_2000_to_12000k() {
    for kelvin_i in (2000..=12000).step_by(100) {
        let kelvin = f64::from(kelvin_i);
        let [x, y] = cct_to_xy(kelvin, Illuminant::Planckian).expect("valid CCT");
        let recovered = xy_to_cct(x, y).expect("valid xy_to_cct");
        assert!(
            (recovered - kelvin).abs() < 1.0,
            "CCT round-trip failed at {kelvin} K: got {recovered} K"
        );
    }
}

#[test]
fn xy_to_cct_full_range_and_spline_seams() {
    let samples = [
        1667.0, 1800.0, 2221.5, 2222.0, 2222.5, 3999.0, 3999.9, 4000.0, 4000.1, 4001.0, 15000.0,
        20000.0, 25000.0,
    ];
    for &kelvin in &samples {
        let [x, y] = cct_to_xy(kelvin, Illuminant::Planckian).expect("valid Planckian CCT");
        let (recovered, duv) = xy_to_cct_duv(x, y).expect("valid xy_to_cct_duv");
        assert!(
            (recovered - kelvin).abs() < 1.0,
            "CCT seam/range round-trip failed at {kelvin} K: got {recovered} K"
        );
        assert!(
            duv.abs() < 1e-6,
            "On-locus point at {kelvin} K should have ~0 Duv, got {duv}"
        );
    }
}

#[test]
fn xy_to_cct_standard_illuminants() {
    let [x65, y65] = xyz_to_xy(D65_XYZ).expect("D65 xy");
    let cct65 = xy_to_cct(x65, y65).expect("D65 cct");
    assert!(
        (cct65 - 6504.0).abs() < 10.0,
        "D65 CCT expected ~6504 K, got {cct65}"
    );

    let [x50, y50] = xyz_to_xy(D50_XYZ).expect("D50 xy");
    let cct50 = xy_to_cct(x50, y50).expect("D50 cct");
    assert!(
        (cct50 - 5003.0).abs() < 10.0,
        "D50 CCT expected ~5003 K, got {cct50}"
    );

    let [xa, ya] = xyz_to_xy(ILLUMINANT_A_XYZ).expect("Illum A xy");
    let ccta = xy_to_cct(xa, ya).expect("Illum A cct");
    assert!(
        (ccta - 2856.0).abs() < 15.0,
        "Illuminant A CCT expected ~2856 K, got {ccta}"
    );
}

#[test]
fn xy_to_cct_handles_mccamy_pole_without_panic() {
    let cct = xy_to_cct(0.30, 0.1858).expect("McCamy pole y=0.1858 should succeed via fallback");
    assert!(cct.is_finite());
    assert!((PLANCKIAN_MIN_K..=PLANCKIAN_MAX_K).contains(&cct));
}

#[test]
fn xy_uv_xyz_round_trip_conversions() {
    let whites = [D65_XYZ, D50_XYZ, ILLUMINANT_A_XYZ];
    for xyz in whites {
        let [x, y] = xyz_to_xy(xyz).expect("xyz_to_xy");
        let [u, v] = xy_to_uv(x, y).expect("xy_to_uv");
        let [x2, y2] = uv_to_xy(u, v).expect("uv_to_xy");
        assert!((x - x2).abs() < 1e-14);
        assert!((y - y2).abs() < 1e-14);

        let xyz2 = xy_to_xyz(x, y, xyz[1]).expect("xy_to_xyz");
        let xyz3 = uv_to_xyz(u, v, xyz[1]).expect("uv_to_xyz");
        for i in 0..3 {
            assert!((xyz[i] - xyz2[i]).abs() < 1e-14);
            assert!((xyz[i] - xyz3[i]).abs() < 1e-14);
        }
    }
}

#[test]
fn xy_to_uv_matches_xyz_to_uv() {
    for xyz in [D65_XYZ, D50_XYZ, ILLUMINANT_A_XYZ, [0.4, 0.5, 0.6]] {
        let [x, y] = xyz_to_xy(xyz).expect("xyz_to_xy");
        let uv_from_xy = xy_to_uv(x, y).expect("xy_to_uv");
        let uv_from_xyz = xyz_to_uv(xyz).expect("xyz_to_uv");
        assert!((uv_from_xy[0] - uv_from_xyz[0]).abs() < 1e-15);
        assert!((uv_from_xy[1] - uv_from_xyz[1]).abs() < 1e-15);
    }
}

#[test]
fn duv_sign_convention_and_daylight_offset() {
    // Daylight illuminants D65 and D50 lie above the Planckian locus => positive Duv (~+0.0032).
    let [x65, y65] = xyz_to_xy(D65_XYZ).expect("D65 xy");
    let (_, duv65) = xy_to_cct_duv(x65, y65).expect("D65 cct/duv");
    assert!(
        duv65 > 0.0025 && duv65 < 0.0040,
        "D65 Duv should be ~+0.0032, got {duv65}"
    );

    let [x50, y50] = xyz_to_xy(D50_XYZ).expect("D50 xy");
    let (_, duv50) = xy_to_cct_duv(x50, y50).expect("D50 cct/duv");
    assert!(
        duv50 > 0.0025 && duv50 < 0.0040,
        "D50 Duv should be ~+0.0032, got {duv50}"
    );

    // Positive Duv moves strictly above the locus (higher CIE 1960 v, greener);
    // negative Duv moves strictly below the locus (lower CIE 1960 v, more magenta).
    let [x0, y0] = cct_to_xy(5500.0, Illuminant::Planckian).expect("base 5500K");
    let [_, v0] = xy_to_uv(x0, y0).expect("base uv");

    let [xp, yp] = cct_duv_to_xy(5500.0, 0.01, Illuminant::Planckian).expect("+Duv");
    let [_, vp] = xy_to_uv(xp, yp).expect("+Duv uv");
    assert!(vp > v0, "positive Duv must increase CIE 1960 v");

    let [xm, ym] = cct_duv_to_xy(5500.0, -0.01, Illuminant::Planckian).expect("-Duv");
    let [_, vm] = xy_to_uv(xm, ym).expect("-Duv uv");
    assert!(vm < v0, "negative Duv must decrease CIE 1960 v");
}

#[test]
fn cct_duv_round_trip_preserves_cct_and_duv() {
    for &kelvin in &[2500.0, 3500.0, 5000.0, 6500.0, 9000.0] {
        for &duv in &[-0.015, -0.005, 0.0, 0.005, 0.015] {
            let [x, y] = cct_duv_to_xy(kelvin, duv, Illuminant::Planckian).expect("cct_duv_to_xy");
            let (rec_k, rec_duv) = xy_to_cct_duv(x, y).expect("xy_to_cct_duv");
            assert!(
                (rec_k - kelvin).abs() < 1.0,
                "CCT mismatch for ({kelvin} K, {duv}): got {rec_k} K"
            );
            assert!(
                (rec_duv - duv).abs() < 1e-6,
                "Duv mismatch for ({kelvin} K, {duv}): got {rec_duv}"
            );
        }
    }
}

#[test]
fn daylight_duv_tint_offset_direction() {
    let base = cct_to_xy(6504.0, Illuminant::Daylight).expect("base");
    let zero = cct_duv_to_xy(6504.0, 0.0, Illuminant::Daylight).expect("zero duv");
    assert_eq!(base, zero);

    let [u0, v0] = xy_to_uv(base[0], base[1]).expect("base uv");
    let [xp, yp] = cct_duv_to_xy(6504.0, 0.008, Illuminant::Daylight).expect("+duv");
    let [up, vp] = xy_to_uv(xp, yp).expect("+duv uv");
    let dist = (up - u0).hypot(vp - v0);
    assert!(
        (dist - 0.008).abs() < 1e-12,
        "Euclidean uv offset must equal |Duv|, got {dist}"
    );
    assert!(vp > v0);
}

#[test]
fn bradford_d65_to_d50_matches_lindbloom_reference() {
    // Published Bruce Lindbloom Bradford D65 -> D50 adaptation matrix.
    let expected = [
        [1.0478112, 0.0228866, -0.0501270],
        [0.0295424, 0.9904844, -0.0170491],
        [-0.0092345, 0.0150436, 0.7521316],
    ];
    let actual =
        adaptation_matrix(D65_XYZ, D50_XYZ, ChromaticAdaptation::Bradford).expect("Bradford CAT");
    let err = max_mat_diff(actual, expected);
    assert!(
        err < 1e-4,
        "Bradford D65->D50 differed from Lindbloom by {err}: {actual:?}"
    );
    // In full f64 precision it matches all 7 published digits.
    assert!(
        err < 1e-6,
        "Bradford D65->D50 expected sub-1e-6 agreement, got {err}"
    );
}

#[test]
fn von_kries_d65_to_d50_matches_lindbloom_reference() {
    // Published Bruce Lindbloom Von Kries D65 -> D50 adaptation matrix.
    let expected = [
        [1.0160803, 0.0552297, -0.0521326],
        [0.0060666, 0.9955661, -0.0012235],
        [0.0000000, 0.0000000, 0.7578869],
    ];
    let actual =
        adaptation_matrix(D65_XYZ, D50_XYZ, ChromaticAdaptation::VonKries).expect("Von Kries CAT");
    let err = max_mat_diff(actual, expected);
    assert!(
        err < 1e-4,
        "Von Kries D65->D50 differed from Lindbloom by {err}: {actual:?}"
    );
}

#[test]
fn xyz_scaling_is_pure_diagonal_ratio() {
    let m =
        adaptation_matrix(D65_XYZ, D50_XYZ, ChromaticAdaptation::XyzScaling).expect("XYZ scaling");
    for (i, row) in m.iter().enumerate() {
        for (j, &val) in row.iter().enumerate() {
            let expected = if i == j { D50_XYZ[i] / D65_XYZ[i] } else { 0.0 };
            assert!((val - expected).abs() < 1e-15);
        }
    }
}

#[test]
fn cat02_d65_to_d50_maps_white_and_is_distinct() {
    let m_cat02 =
        adaptation_matrix(D65_XYZ, D50_XYZ, ChromaticAdaptation::Cat02).expect("CAT02 CAT");
    let m_bradford =
        adaptation_matrix(D65_XYZ, D50_XYZ, ChromaticAdaptation::Bradford).expect("Bradford CAT");
    let mapped = mat3_mul_vec(m_cat02, D65_XYZ);
    for i in 0..3 {
        assert!((mapped[i] - D50_XYZ[i]).abs() < 1e-14);
    }
    assert!(
        max_mat_diff(m_cat02, m_bradford) > 1e-3,
        "CAT02 should produce a distinct matrix from Bradford"
    );
}

#[test]
fn self_adaptation_is_identity_within_1e_12() {
    let whites = [D65_XYZ, D50_XYZ, ILLUMINANT_A_XYZ];
    for cat in ALL_CATS {
        for white in whites {
            let m = adaptation_matrix(white, white, cat).expect("self adaptation");
            let err = max_mat_diff(m, identity_mat3());
            assert!(
                err < 1e-12,
                "self adaptation for {cat:?} exceeded 1e-12: {err}"
            );

            let wb = WhiteBalance::from_white_points(white, white, cat).expect("self WB");
            let wb_err = max_mat_diff(wb.matrix, identity_mat3());
            assert!(
                wb_err < 1e-12,
                "self WhiteBalance for {cat:?} exceeded 1e-12: {wb_err}"
            );
        }
    }
}

#[test]
fn round_trip_composition_is_identity_within_1e_9() {
    let pairs = [
        (D65_XYZ, D50_XYZ),
        (D65_XYZ, ILLUMINANT_A_XYZ),
        (ILLUMINANT_A_XYZ, D50_XYZ),
    ];
    for cat in ALL_CATS {
        for (a, b) in pairs {
            let m_ab = adaptation_matrix(a, b, cat).expect("A->B");
            let m_ba = adaptation_matrix(b, a, cat).expect("B->A");
            let composed = mat3_mul(m_ba, m_ab);
            let err = max_mat_diff(composed, identity_mat3());
            assert!(
                err < 1e-9,
                "XYZ adaptation round-trip for {cat:?} exceeded 1e-9: {err}"
            );

            let wb_ab = WhiteBalance::from_white_points(a, b, cat).expect("WB A->B");
            let wb_ba = WhiteBalance::from_white_points(b, a, cat).expect("WB B->A");
            let wb_rt = wb_ab.compose(wb_ba);
            let wb_err = max_mat_diff(wb_rt.matrix, identity_mat3());
            assert!(
                wb_err < 1e-9,
                "WhiteBalance round-trip for {cat:?} exceeded 1e-9: {wb_err}"
            );
        }
    }
}

#[test]
fn cat_composition_is_transitive() {
    for cat in ALL_CATS {
        let ab = WhiteBalance::from_white_points(ILLUMINANT_A_XYZ, D50_XYZ, cat).expect("A->D50");
        let bc = WhiteBalance::from_white_points(D50_XYZ, D65_XYZ, cat).expect("D50->D65");
        let ac = WhiteBalance::from_white_points(ILLUMINANT_A_XYZ, D65_XYZ, cat).expect("A->D65");
        let composed = ab.compose(bc);
        let err = max_mat_diff(composed.matrix, ac.matrix);
        assert!(err < 1e-12, "transitivity failed for {cat:?}: {err}");
    }
}

#[test]
fn neutral_gray_maps_to_destination_neutral() {
    let gray_scale = 0.42;
    let src_whites = [ILLUMINANT_A_XYZ, D50_XYZ, [0.88, 1.0, 1.35]];
    for cat in ALL_CATS {
        for src_w in src_whites {
            // A neutral surface lit by `src_w` has linear sRGB equal to XYZ_TO_SRGB * (k * src_w).
            let src_neutral_xyz = [
                src_w[0] * gray_scale,
                src_w[1] * gray_scale,
                src_w[2] * gray_scale,
            ];
            let src_rgb = xyz_to_linear_srgb(src_neutral_xyz).expect("src neutral rgb");

            // Adapting src_w -> D65 must turn that pixel into exact neutral gray [k, k, k].
            let wb_to_d65 = WhiteBalance::from_white_points(src_w, D65_XYZ, cat).expect("to D65");
            let out_d65 = wb_to_d65.apply_rgb(src_rgb).expect("apply");
            for val in out_d65 {
                assert!(
                    (val - gray_scale).abs() < 1e-12,
                    "expected neutral {gray_scale} for {cat:?}, got {out_d65:?}"
                );
            }

            // Adapting D65 -> src_w maps neutral gray [k, k, k] to destination neutral XYZ = k * src_w.
            let wb_from_d65 =
                WhiteBalance::from_white_points(D65_XYZ, src_w, cat).expect("from D65");
            let out_rgb = wb_from_d65
                .apply_rgb([gray_scale, gray_scale, gray_scale])
                .expect("apply");
            let out_xyz = linear_srgb_to_xyz(out_rgb).expect("out xyz");
            for i in 0..3 {
                assert!(
                    (out_xyz[i] - src_neutral_xyz[i]).abs() < 1e-12,
                    "destination neutral XYZ mismatch for {cat:?}: {out_xyz:?} vs {src_neutral_xyz:?}"
                );
            }
        }
    }
}

#[test]
fn white_balance_directional_color_correction() {
    let neutral = [0.5, 0.5, 0.5];

    // Tungsten (2856 K) -> D65 cools the image: boosts blue relative to red.
    let cool = WhiteBalance::to_d65(
        2856.0,
        0.0,
        Illuminant::Planckian,
        ChromaticAdaptation::Bradford,
    )
    .expect("tungsten to D65");
    let cooled = cool.apply_rgb(neutral).expect("apply cool");
    assert!(
        cooled[2] > cooled[0],
        "adapting 2856K->D65 should boost blue over red: {cooled:?}"
    );

    // Cool sky (12000 K) -> D65 warms the image: boosts red relative to blue.
    let warm = WhiteBalance::to_d65(
        12000.0,
        0.0,
        Illuminant::Daylight,
        ChromaticAdaptation::Bradford,
    )
    .expect("12000K to D65");
    let warmed = warm.apply_rgb(neutral).expect("apply warm");
    assert!(
        warmed[0] > warmed[2],
        "adapting 12000K->D65 should boost red over blue: {warmed:?}"
    );

    // Greenish source (+0.02 Duv) -> zero Duv reduces green relative to red & blue.
    let untint = WhiteBalance::from_cct_duv(
        6504.0,
        0.02,
        6504.0,
        0.0,
        Illuminant::Daylight,
        ChromaticAdaptation::Bradford,
    )
    .expect("remove green tint");
    let untinted = untint.apply_rgb(neutral).expect("apply untint");
    assert!(
        untinted[1] < untinted[0] && untinted[1] < untinted[2],
        "adapting +Duv source to 0 Duv should attenuate green: {untinted:?}"
    );
}

#[test]
fn white_balance_image_and_rgba_preserve_alpha_and_linearity() {
    let wb = WhiteBalance::from_cct(
        3200.0,
        6504.0,
        Illuminant::Planckian,
        ChromaticAdaptation::Bradford,
    )
    .expect("3200K -> 6504K");

    let p1 = [0.25_f32, 0.40, 0.30, 0.75];
    let p2 = [0.50_f32, 0.80, 0.60, 0.25];
    let out1 = wb.apply_rgba_f32(p1).expect("apply p1");
    let out2 = wb.apply_rgba_f32(p2).expect("apply p2");
    assert_eq!(out1[3], 0.75);
    assert_eq!(out2[3], 0.25);
    // Linearity: 2 * rgb(p1) == rgb(p2).
    for c in 0..3 {
        assert!((out2[c] - 2.0 * out1[c]).abs() < 1e-6);
    }

    let img = ImageRgba {
        width: 2,
        height: 1,
        pixels: vec![p1, p2],
    };
    let balanced = wb.apply_image(&img).expect("apply_image");
    assert_eq!(balanced.width, 2);
    assert_eq!(balanced.height, 1);
    assert_eq!(balanced.pixels[0], out1);
    assert_eq!(balanced.pixels[1], out2);
}

#[test]
fn srgb_xyz_d65_round_trip_and_white_point() {
    let white_xyz = linear_srgb_to_xyz([1.0, 1.0, 1.0]).expect("white to xyz");
    for i in 0..3 {
        assert!((white_xyz[i] - D65_XYZ[i]).abs() < 1e-14);
    }

    let white_rgb = xyz_to_linear_srgb(D65_XYZ).expect("d65 to rgb");
    for c in white_rgb {
        assert!((c - 1.0).abs() < 1e-14);
    }

    for rgb in [[0.2, 0.7, 0.1], [0.9, 0.3, 0.8], [0.0, 0.0, 0.0]] {
        let xyz = linear_srgb_to_xyz(rgb).expect("to xyz");
        let back = xyz_to_linear_srgb(xyz).expect("to rgb");
        for i in 0..3 {
            assert!((rgb[i] - back[i]).abs() < 1e-14);
        }
    }
}

#[test]
fn kelvin_range_validation_per_illuminant() {
    // Planckian rejects < 1667 and > 25000.
    assert!(matches!(
        cct_to_xy(PLANCKIAN_MIN_K - 0.1, Illuminant::Planckian),
        Err(WhiteBalanceError::KelvinOutOfRange {
            illuminant: Illuminant::Planckian,
            ..
        })
    ));
    assert!(matches!(
        cct_to_xy(PLANCKIAN_MAX_K + 0.1, Illuminant::Planckian),
        Err(WhiteBalanceError::KelvinOutOfRange {
            illuminant: Illuminant::Planckian,
            ..
        })
    ));
    assert!(cct_to_xy(PLANCKIAN_MIN_K, Illuminant::Planckian).is_ok());
    assert!(cct_to_xy(PLANCKIAN_MAX_K, Illuminant::Planckian).is_ok());

    // Daylight rejects < 4000 (even when valid for Planckian!) and > 25000.
    assert!(matches!(
        cct_to_xy(3999.9, Illuminant::Daylight),
        Err(WhiteBalanceError::KelvinOutOfRange {
            illuminant: Illuminant::Daylight,
            ..
        })
    ));
    assert!(matches!(
        cct_to_xy(DAYLIGHT_MAX_K + 1.0, Illuminant::Daylight),
        Err(WhiteBalanceError::KelvinOutOfRange {
            illuminant: Illuminant::Daylight,
            ..
        })
    ));
    assert!(cct_to_xy(DAYLIGHT_MIN_K, Illuminant::Daylight).is_ok());
    assert!(cct_to_xy(DAYLIGHT_MAX_K, Illuminant::Daylight).is_ok());
}

#[test]
fn nan_and_inf_inputs_are_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            cct_to_xy(bad, Illuminant::Planckian),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            cct_to_xy(bad, Illuminant::Daylight),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            cct_duv_to_xy(6500.0, bad, Illuminant::Planckian),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            xy_to_cct(bad, 0.33),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            xy_to_cct(0.31, bad),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            xy_to_uv(bad, 0.33),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            uv_to_xy(0.2, bad),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            xy_to_xyz(0.31, 0.33, bad),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            xyz_to_xy([bad, 1.0, 1.0]),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            adaptation_matrix([bad, 1.0, 1.0], D65_XYZ, ChromaticAdaptation::Bradford),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            adaptation_matrix(D65_XYZ, [0.95, 1.0, bad], ChromaticAdaptation::Cat02),
            Err(WhiteBalanceError::NonFinite(_))
        ));
        assert!(matches!(
            WhiteBalance::identity().apply_rgb([bad, 0.5, 0.5]),
            Err(WhiteBalanceError::NonFinite(_))
        ));
    }
    assert!(matches!(
        WhiteBalance::identity().apply_rgba_f32([0.5, 0.5, 0.5, f32::NAN]),
        Err(WhiteBalanceError::NonFinite(_))
    ));
}

#[test]
fn invalid_chromaticity_and_white_point_rejected() {
    // y <= 0 rejected everywhere chromaticity is consumed.
    assert!(matches!(
        xy_to_cct(0.31, 0.0),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        xy_to_cct(0.31, -0.1),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        xy_to_uv(0.31, 0.0),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        uv_to_xy(0.2, 0.0),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        uv_to_xy(0.2, -0.1),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        xy_to_xyz(0.31, 0.0, 1.0),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    // Extreme Duv pushing uv out of valid chromaticity domain fails closed.
    assert!(matches!(
        cct_duv_to_xy(6500.0, 5.0, Illuminant::Planckian),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));
    assert!(matches!(
        cct_duv_to_xy(6500.0, -5.0, Illuminant::Planckian),
        Err(WhiteBalanceError::InvalidChromaticity(_))
    ));

    // Non-positive white luminance rejected.
    assert!(matches!(
        xy_to_xyz(0.31, 0.33, 0.0),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        xy_to_xyz(0.31, 0.33, -1.0),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        xyz_to_xy([0.95, 0.0, 1.08]),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        xyz_to_uv([0.95, -0.5, 1.08]),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        adaptation_matrix([0.95, 0.0, 1.08], D65_XYZ, ChromaticAdaptation::Bradford),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        adaptation_matrix(D65_XYZ, [0.95, -1.0, 1.08], ChromaticAdaptation::Bradford),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));
    assert!(matches!(
        adaptation_matrix([-0.1, 1.0, 1.0], D65_XYZ, ChromaticAdaptation::Bradford),
        Err(WhiteBalanceError::InvalidWhitePoint(_))
    ));

    // Zero cone response (e.g., Z=0 under XyzScaling or VonKries) rejected cleanly.
    assert!(matches!(
        adaptation_matrix([0.95, 1.0, 0.0], D65_XYZ, ChromaticAdaptation::XyzScaling),
        Err(WhiteBalanceError::DegenerateConeResponse(_))
    ));
    assert!(matches!(
        adaptation_matrix([0.95, 1.0, 0.0], D65_XYZ, ChromaticAdaptation::VonKries),
        Err(WhiteBalanceError::DegenerateConeResponse(_))
    ));
}

#[test]
fn deterministic_bit_identical_output() {
    let run = || {
        let xy = cct_duv_to_xy(4321.5, -0.0042, Illuminant::Daylight).expect("xy");
        let (cct, duv) = xy_to_cct_duv(xy[0], xy[1]).expect("cct_duv");
        let wb = WhiteBalance::from_cct_duv(
            4321.5,
            -0.0042,
            6504.0,
            0.0,
            Illuminant::Daylight,
            ChromaticAdaptation::Bradford,
        )
        .expect("wb");
        let px = wb.apply_rgb([0.37, 0.51, 0.29]).expect("px");
        (xy, cct, duv, wb.matrix, px)
    };

    let first = run();
    for _ in 0..8 {
        let next = run();
        assert_eq!(first.0[0].to_bits(), next.0[0].to_bits());
        assert_eq!(first.0[1].to_bits(), next.0[1].to_bits());
        assert_eq!(first.1.to_bits(), next.1.to_bits());
        assert_eq!(first.2.to_bits(), next.2.to_bits());
        for i in 0..3 {
            assert_eq!(first.4[i].to_bits(), next.4[i].to_bits());
            for j in 0..3 {
                assert_eq!(first.3[i][j].to_bits(), next.3[i][j].to_bits());
            }
        }
    }
}

#[test]
fn apply_rgb_rejects_non_finite_overflow_and_nan_output() {
    let wb = WhiteBalance::to_d65(
        2856.0,
        0.0,
        Illuminant::Planckian,
        ChromaticAdaptation::Bradford,
    )
    .expect("2856K -> D65 Bradford");

    // Blue gain > 1 overflows f64::MAX to +inf / -inf.
    assert_eq!(
        wb.apply_rgb([0.0, 0.0, f64::MAX]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
    assert_eq!(
        wb.apply_rgb([0.0, 0.0, -f64::MAX]),
        Err(WhiteBalanceError::NonFinite("output"))
    );

    // Opposite-sign matrix entries with f64::MAX produce inf - inf = NaN.
    let cancel_wb = WhiteBalance {
        matrix: [[2.0, -2.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };
    assert_eq!(
        cancel_wb.apply_rgb([f64::MAX, f64::MAX, 0.0]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
}

#[test]
fn apply_rgb_f32_and_rgba_f32_reject_f32_cast_overflow() {
    let wb = WhiteBalance::to_d65(
        2856.0,
        0.0,
        Illuminant::Planckian,
        ChromaticAdaptation::Bradford,
    )
    .expect("2856K -> D65 Bradford");

    // Finite in f64 (exceeds f32::MAX), so apply_rgb succeeds while f32 variants must fail.
    let f64_out = wb
        .apply_rgb([0.0, 0.0, f64::from(3.0e38_f32)])
        .expect("finite in f64");
    assert!(f64_out[2].is_finite() && f64_out[2] > f64::from(f32::MAX));

    assert_eq!(
        wb.apply_rgb_f32([0.0, 0.0, 3.0e38_f32]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
    assert_eq!(
        wb.apply_rgb_f32([0.0, 0.0, -3.0e38_f32]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
    assert_eq!(
        wb.apply_rgb_f32([3.0e38_f32, 3.0e38_f32, 3.0e38_f32]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
    assert_eq!(
        wb.apply_rgba_f32([0.0, 0.0, 3.0e38_f32, 1.0]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
    assert_eq!(
        wb.apply_rgba_f32([3.0e38_f32, 3.0e38_f32, 3.0e38_f32, 0.5]),
        Err(WhiteBalanceError::NonFinite("output"))
    );
}

#[test]
fn apply_image_rejects_pixel_overflow_to_non_finite_f32() {
    let wb = WhiteBalance::to_d65(
        2856.0,
        0.0,
        Illuminant::Planckian,
        ChromaticAdaptation::Bradford,
    )
    .expect("2856K -> D65 Bradford");

    let img = ImageRgba {
        width: 2,
        height: 1,
        pixels: vec![[0.25, 0.5, 0.75, 1.0], [0.5, 0.5, 3.0e38_f32, 1.0]],
    };
    // Confirm the input image itself is valid.
    assert!(WhiteBalance::identity().apply_image(&img).is_ok());

    // Transforming through 2856K -> D65 Bradford overflows the blue channel past f32::MAX.
    assert_eq!(
        wb.apply_image(&img),
        Err(WhiteBalanceError::NonFinite("output"))
    );
}
