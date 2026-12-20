use color::cct_estimate::{
    CctError, KANG_MAX_CCT, KANG_MIN_CCT, cct_to_xy_kang, duv, uv1960_to_xy, xy_to_cct_mccamy,
    xy_to_uv1960,
};

#[test]
fn mccamy_d65_illuminant() {
    let cct = xy_to_cct_mccamy(0.3127, 0.3290).expect("D65 xy should be valid");
    assert!(
        (cct - 6504.0).abs() <= 10.0,
        "expected D65 CCT within +-10 K of 6504 K, got {cct}"
    );
}

#[test]
fn mccamy_illuminant_a() {
    let cct = xy_to_cct_mccamy(0.44757, 0.40745).expect("Illuminant A xy should be valid");
    assert!(
        (cct - 2856.0).abs() <= 10.0,
        "expected Illuminant A CCT within +-10 K of 2856 K, got {cct}"
    );
}

#[test]
fn mccamy_d50_illuminant() {
    let cct = xy_to_cct_mccamy(0.34567, 0.35850).expect("D50 xy should be valid");
    assert!(
        (cct - 5003.0).abs() <= 15.0,
        "expected D50 CCT within +-15 K of 5003 K, got {cct}"
    );
}

#[test]
fn kang_6500k_near_planckian_and_d65() {
    let (x, y) = cct_to_xy_kang(6500.0).expect("6500 K should be in range");
    // Exact CIE 1931 2-degree Planckian blackbody at 6500 K is ~(0.3135, 0.3237).
    assert!(
        (x - 0.3135).abs() <= 0.0005 && (y - 0.3237).abs() <= 0.0005,
        "expected Kang(6500 K) near Planckian (0.3135, 0.3237), got ({x}, {y})"
    );
    // D65 (0.3127, 0.3290) lies on the daylight locus ~0.0032 Duv above the Planckian locus,
    // so x is within 0.003 and y is ~0.0053 below D65.
    assert!(
        (x - 0.3127).abs() <= 0.003,
        "expected Kang(6500 K) x within 0.003 of D65, got {x}"
    );
    assert!(
        (y - 0.3290).abs() <= 0.006,
        "expected Kang(6500 K) y within 0.006 of D65 daylight locus, got {y}"
    );
}

#[test]
fn kang_endpoints_1667k_and_25000k() {
    let (x_lo, y_lo) = cct_to_xy_kang(KANG_MIN_CCT).expect("1667 K endpoint should succeed");
    assert!(x_lo > 0.0 && y_lo > 0.0 && x_lo + y_lo <= 1.0);
    assert!(
        (x_lo - 0.5646).abs() < 0.001 && (y_lo - 0.4029).abs() < 0.001,
        "unexpected Kang(1667 K): ({x_lo}, {y_lo})"
    );

    let (x_hi, y_hi) = cct_to_xy_kang(KANG_MAX_CCT).expect("25000 K endpoint should succeed");
    assert!(x_hi > 0.0 && y_hi > 0.0 && x_hi + y_hi <= 1.0);
    assert!(
        (x_hi - 0.2525).abs() < 0.001 && (y_hi - 0.2523).abs() < 0.001,
        "unexpected Kang(25000 K): ({x_hi}, {y_hi})"
    );
}

#[test]
fn kang_out_of_range_low_and_high() {
    assert_eq!(
        cct_to_xy_kang(1666.0),
        Err(CctError::CctOutOfRange { cct: 1666.0 })
    );
    assert_eq!(
        cct_to_xy_kang(25001.0),
        Err(CctError::CctOutOfRange { cct: 25001.0 })
    );
    assert_eq!(
        cct_to_xy_kang(0.0),
        Err(CctError::CctOutOfRange { cct: 0.0 })
    );
    assert_eq!(
        cct_to_xy_kang(-1000.0),
        Err(CctError::CctOutOfRange { cct: -1000.0 })
    );
}

#[test]
fn kang_piece_boundary_continuity_2222k() {
    let (xl, yl) = cct_to_xy_kang(2222.0).expect("2222 K should succeed");
    let (xr, yr) = cct_to_xy_kang(2222.0 + 1e-6).expect("2222 K + eps should succeed");
    assert!(
        (xr - xl).abs() < 1e-3 && (yr - yl).abs() < 1e-3,
        "discontinuity at 2222 K: left=({xl}, {yl}), right=({xr}, {yr})"
    );
}

#[test]
fn kang_piece_boundary_continuity_4000k() {
    let (xl, yl) = cct_to_xy_kang(4000.0).expect("4000 K should succeed");
    let (xr, yr) = cct_to_xy_kang(4000.0 + 1e-6).expect("4000 K + eps should succeed");
    assert!(
        (xr - xl).abs() < 1e-3 && (yr - yl).abs() < 1e-3,
        "discontinuity at 4000 K: left=({xl}, {yl}), right=({xr}, {yr})"
    );
}

#[test]
fn kang_x_monotone_decreasing_sweep() {
    let mut prev_x = f64::INFINITY;
    // Sweep across the entire valid range including piece boundaries at 2222 K and 4000 K.
    let mut temps: Vec<f64> = (1667..=25000).step_by(25).map(f64::from).collect();
    temps.extend([2221.5, 2222.0, 2222.5, 3999.5, 4000.0, 4000.5, 25000.0]);
    temps.sort_by(f64::total_cmp);
    temps.dedup();

    for t in temps {
        let (x, y) = cct_to_xy_kang(t).expect("in-range CCT should succeed");
        assert!(
            x < prev_x,
            "Kang x must be strictly monotone decreasing: at T={t} K got x={x} >= prev={prev_x}"
        );
        assert!(x > 0.0 && y > 0.0 && x + y <= 1.0);
        prev_x = x;
    }
}

#[test]
fn kang_to_mccamy_round_trip_sweep() {
    // McCamy's cubic is within 2% of Kang over 2000..=10500 K, and drifts to ~3.02% by 12000 K.
    for t_int in (2000..=10500).step_by(100) {
        let t = f64::from(t_int);
        let (x, y) = cct_to_xy_kang(t).expect("in-range CCT");
        let est = xy_to_cct_mccamy(x, y).expect("locus xy should yield finite McCamy CCT");
        let rel_err = (est - t).abs() / t;
        assert!(
            rel_err < 0.02,
            "round-trip error > 2% at T={t} K: est={est} K (rel={:.4}%)",
            rel_err * 100.0
        );
    }

    for t_int in (10600..=12000).step_by(200) {
        let t = f64::from(t_int);
        let (x, y) = cct_to_xy_kang(t).expect("in-range CCT");
        let est = xy_to_cct_mccamy(x, y).expect("locus xy should yield finite McCamy CCT");
        let rel_err = (est - t).abs() / t;
        assert!(
            rel_err < 0.035,
            "round-trip error > 3.5% at T={t} K: est={est} K (rel={:.4}%)",
            rel_err * 100.0
        );
    }
}

#[test]
fn xy_uv1960_round_trip_interior_and_boundary() {
    let mut samples = vec![
        (0.3127, 0.3290),   // D65
        (0.34567, 0.35850), // D50
        (0.44757, 0.40745), // Illuminant A
        (1.0 / 3.0, 1.0 / 3.0),
        (0.15, 0.06),
        (0.64, 0.33),
        (0.30, 0.60),
        (0.01, 0.01),
        (0.5, 0.5),   // Exact x + y == 1 boundary
        (0.3, 0.7),   // Exact x + y == 1 boundary with potential rounding overshoot
        (0.73, 0.27), // Exact x + y == 1 boundary
    ];

    // Add locus points across the entire Kang range.
    for t_int in (2000..=24000).step_by(2000) {
        samples.push(cct_to_xy_kang(f64::from(t_int)).expect("in-range CCT"));
    }

    for (x, y) in samples {
        let (u, v) = xy_to_uv1960(x, y).expect("valid xy should convert to uv");
        let (x2, y2) = uv1960_to_xy(u, v).expect("valid uv should convert back to xy");
        assert!(
            (x2 - x).abs() < 1e-12 && (y2 - y).abs() < 1e-12,
            "xy->uv->xy round-trip exceeded 1e-12 for ({x}, {y}): got ({x2}, {y2})"
        );
        // Feed back into xy_to_uv1960 to guarantee uv->xy->uv round-trip as well.
        let (u2, v2) = xy_to_uv1960(x2, y2).expect("round-tripped xy must stay valid");
        assert!(
            (u2 - u).abs() < 1e-12 && (v2 - v).abs() < 1e-12,
            "uv->xy->uv round-trip exceeded 1e-12 for ({u}, {v}): got ({u2}, {v2})"
        );
    }
}

#[test]
fn known_uv1960_of_d65() {
    let (u, v) = xy_to_uv1960(0.3127, 0.3290).expect("D65 xy should succeed");
    assert!(
        (u - 0.1978).abs() < 1e-4 && (v - 0.3122).abs() < 1e-4,
        "expected D65 uv1960 near (0.1978, 0.3122), got ({u}, {v})"
    );
}

#[test]
fn known_uv1960_of_illuminant_a_and_d50() {
    let (ua, va) = xy_to_uv1960(0.44757, 0.40745).expect("Illuminant A xy should succeed");
    assert!(
        (ua - 0.25597).abs() < 1e-4 && (va - 0.34954).abs() < 1e-4,
        "expected Illuminant A uv1960 near (0.25597, 0.34954), got ({ua}, {va})"
    );

    let (ud50, vd50) = xy_to_uv1960(0.34567, 0.35850).expect("D50 xy should succeed");
    assert!(
        (ud50 - 0.20916).abs() < 1e-4 && (vd50 - 0.32539).abs() < 1e-4,
        "expected D50 uv1960 near (0.20916, 0.32539), got ({ud50}, {vd50})"
    );
}

#[test]
fn duv_near_zero_on_kang_locus() {
    for t_int in [2500, 2856, 3500, 4000, 5000, 6500, 8000, 9000] {
        let (x, y) = cct_to_xy_kang(f64::from(t_int)).expect("in-range CCT");
        let d = duv(x, y).expect("locus point should produce valid duv");
        assert!(
            d.abs() < 1e-3,
            "expected |duv| < 1e-3 on locus at {t_int} K, got {d}"
        );
    }

    let (x65, y65) = cct_to_xy_kang(6500.0).expect("6500 K");
    let d65 = duv(x65, y65).expect("duv at 6500 K locus");
    assert!(
        d65.abs() < 1e-4,
        "expected |duv| < 1e-4 at 6500 K locus, got {d65}"
    );
}

#[test]
fn duv_sign_above_and_below_locus() {
    for t in [2856.0, 5000.0, 6500.0, 15000.0] {
        let (x, y) = cct_to_xy_kang(t).expect("in-range CCT");
        let d_above = duv(x, y + 0.008).expect("above locus should succeed");
        let d_below = duv(x, y - 0.008).expect("below locus should succeed");
        assert!(
            d_above > 0.001,
            "expected positive duv above locus at {t} K, got {d_above}"
        );
        assert!(
            d_below < -0.001,
            "expected negative duv below locus at {t} K, got {d_below}"
        );
    }
}

#[test]
fn duv_d65_matches_cie_daylight_offset() {
    let d = duv(0.3127, 0.3290).expect("D65 duv should succeed");
    // CIE D65 sits approximately +0.0032 above the Planckian locus in CIE 1960 uv.
    assert!(
        (d - 0.0032).abs() < 0.0002,
        "expected D65 duv near +0.0032, got {d}"
    );
}

#[test]
fn mccamy_singular_at_y_0_1858() {
    assert_eq!(xy_to_cct_mccamy(0.30, 0.1858), Err(CctError::Singular));
    assert_eq!(xy_to_cct_mccamy(0.3320, 0.1858), Err(CctError::Singular));
    assert_eq!(
        xy_to_cct_mccamy(0.30, 0.1858 + 5e-13),
        Err(CctError::Singular)
    );
    assert_eq!(
        xy_to_cct_mccamy(0.30, 0.1858 - 5e-13),
        Err(CctError::Singular)
    );
    assert_eq!(duv(0.30, 0.1858), Err(CctError::Singular));
}

#[test]
fn uv1960_to_xy_singular_denominator() {
    // 2u - 8v + 4 == 0 along v = (u + 2) / 4.
    assert_eq!(uv1960_to_xy(0.0, 0.5), Err(CctError::Singular));
    assert_eq!(uv1960_to_xy(0.4, 0.6), Err(CctError::Singular));
    assert_eq!(uv1960_to_xy(0.4, 0.6 + 1e-14), Err(CctError::Singular));
    assert_eq!(uv1960_to_xy(-2.0, 0.0), Err(CctError::Singular));
}

#[test]
fn out_of_gamut_x_plus_y_gt_1() {
    for (x, y) in [(0.6, 0.5), (0.5, 0.500_001), (0.9, 0.9)] {
        assert_eq!(xy_to_cct_mccamy(x, y), Err(CctError::OutOfGamut));
        assert_eq!(xy_to_uv1960(x, y), Err(CctError::OutOfGamut));
        assert_eq!(duv(x, y), Err(CctError::OutOfGamut));
    }
}

#[test]
fn out_of_gamut_zero_and_negative_xy() {
    for (x, y) in [
        (0.0, 0.3),
        (0.3, 0.0),
        (0.0, 0.0),
        (-0.1, 0.3),
        (0.3, -0.1),
        (-0.2, -0.2),
    ] {
        assert_eq!(xy_to_cct_mccamy(x, y), Err(CctError::OutOfGamut));
        assert_eq!(xy_to_uv1960(x, y), Err(CctError::OutOfGamut));
        assert_eq!(duv(x, y), Err(CctError::OutOfGamut));
    }
}

#[test]
fn uv1960_to_xy_out_of_gamut() {
    assert_eq!(uv1960_to_xy(0.0, 0.3), Err(CctError::OutOfGamut));
    assert_eq!(uv1960_to_xy(0.2, 0.0), Err(CctError::OutOfGamut));
    assert_eq!(uv1960_to_xy(-0.1, 0.2), Err(CctError::OutOfGamut));
    // u + 10v > 4 with positive denominator 2u - 8v + 4 > 0 maps to x + y > 1.
    assert_eq!(uv1960_to_xy(0.5, 0.4), Err(CctError::OutOfGamut));
}

#[test]
fn non_finite_nan_and_inf_all_functions() {
    let bad_vals = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];

    for &bad in &bad_vals {
        assert_eq!(xy_to_cct_mccamy(bad, 0.3), Err(CctError::NonFinite));
        assert_eq!(xy_to_cct_mccamy(0.3, bad), Err(CctError::NonFinite));
        assert_eq!(xy_to_cct_mccamy(bad, bad), Err(CctError::NonFinite));

        assert_eq!(cct_to_xy_kang(bad), Err(CctError::NonFinite));

        assert_eq!(xy_to_uv1960(bad, 0.3), Err(CctError::NonFinite));
        assert_eq!(xy_to_uv1960(0.3, bad), Err(CctError::NonFinite));

        assert_eq!(uv1960_to_xy(bad, 0.3), Err(CctError::NonFinite));
        assert_eq!(uv1960_to_xy(0.2, bad), Err(CctError::NonFinite));

        assert_eq!(duv(bad, 0.3), Err(CctError::NonFinite));
        assert_eq!(duv(0.3, bad), Err(CctError::NonFinite));
    }
}

#[test]
fn duv_propagates_cct_out_of_range() {
    // Warm chromaticity (0.60, 0.39) yields McCamy CCT ~1622 K (< 1667 K).
    let low_cct = xy_to_cct_mccamy(0.60, 0.39).expect("valid xy should compute McCamy CCT");
    assert!(
        low_cct < KANG_MIN_CCT,
        "expected cct < 1667 K, got {low_cct}"
    );
    assert_eq!(
        duv(0.60, 0.39),
        Err(CctError::CctOutOfRange { cct: low_cct })
    );

    // Cool blue chromaticity (0.20, 0.20) yields McCamy CCT > 25000 K.
    let high_cct = xy_to_cct_mccamy(0.20, 0.20).expect("valid xy should compute McCamy CCT");
    assert!(
        high_cct > KANG_MAX_CCT,
        "expected cct > 25000 K, got {high_cct}"
    );
    assert_eq!(
        duv(0.20, 0.20),
        Err(CctError::CctOutOfRange { cct: high_cct })
    );
}

#[test]
fn cct_error_display_and_std_error() {
    let errors: [CctError; 4] = [
        CctError::NonFinite,
        CctError::OutOfGamut,
        CctError::CctOutOfRange { cct: 1234.5 },
        CctError::Singular,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display output should be non-empty");
        let as_std_err: &dyn std::error::Error = &err;
        assert!(as_std_err.source().is_none());
    }
}
