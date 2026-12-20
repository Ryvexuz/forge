//! Comprehensive tests for `color::delta_e`.

use color::delta_e::{
    CIE_EPSILON, CIE_KAPPA, Cie94App, D50_XYZ, D65_XYZ, LCh, Lab, WhitePoint, Xyz, delta_e_cmc,
    delta_e76, delta_e94, delta_e2000, lab_to_lch, lab_to_xyz, lch_to_lab, srgb_to_lab_d65,
    xyz_to_lab,
};

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected:.12}, got {actual:.12} (diff {:.3e} > tol {tol:.3e})",
        (actual - expected).abs()
    );
}

/// Deterministic xorshift64 PRNG for fixed-seed test suites.
struct Xorshift64(u64);

impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform in `[0.0, 1.0)`.
    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1_u64 << 53) as f64)
    }

    /// Uniform in `[lo, hi)`.
    fn next_range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_unit()
    }
}

/// All 34 pairs from Table 1 of Sharma, Wu, and Dalal (2005),
/// "The CIEDE2000 Color-Difference Formula: Implementation Notes, Supplementary Test Data,
/// and Mathematical Observations", Color Research and Application 30(1):21-30.
const SHARMA_2005_PAIRS: [(Lab, Lab, f64); 34] = [
    (
        Lab::new(50.0000, 2.6772, -79.7751),
        Lab::new(50.0000, 0.0000, -82.7485),
        2.0425,
    ),
    (
        Lab::new(50.0000, 3.1571, -77.2803),
        Lab::new(50.0000, 0.0000, -82.7485),
        2.8615,
    ),
    (
        Lab::new(50.0000, 2.8361, -74.0200),
        Lab::new(50.0000, 0.0000, -82.7485),
        3.4412,
    ),
    (
        Lab::new(50.0000, -1.3802, -84.2814),
        Lab::new(50.0000, 0.0000, -82.7485),
        1.0000,
    ),
    (
        Lab::new(50.0000, -1.1848, -84.8006),
        Lab::new(50.0000, 0.0000, -82.7485),
        1.0000,
    ),
    (
        Lab::new(50.0000, -0.9009, -85.5211),
        Lab::new(50.0000, 0.0000, -82.7485),
        1.0000,
    ),
    (
        Lab::new(50.0000, 0.0000, 0.0000),
        Lab::new(50.0000, -1.0000, 2.0000),
        2.3669,
    ),
    (
        Lab::new(50.0000, -1.0000, 2.0000),
        Lab::new(50.0000, 0.0000, 0.0000),
        2.3669,
    ),
    (
        Lab::new(50.0000, 2.4900, -0.0010),
        Lab::new(50.0000, -2.4900, 0.0009),
        7.1792,
    ),
    (
        Lab::new(50.0000, 2.4900, -0.0010),
        Lab::new(50.0000, -2.4900, 0.0010),
        7.1792,
    ),
    (
        Lab::new(50.0000, 2.4900, -0.0010),
        Lab::new(50.0000, -2.4900, 0.0011),
        7.2195,
    ),
    (
        Lab::new(50.0000, 2.4900, -0.0010),
        Lab::new(50.0000, -2.4900, 0.0012),
        7.2195,
    ),
    (
        Lab::new(50.0000, -0.0010, 2.4900),
        Lab::new(50.0000, 0.0009, -2.4900),
        4.8045,
    ),
    (
        Lab::new(50.0000, -0.0010, 2.4900),
        Lab::new(50.0000, 0.0010, -2.4900),
        4.8045,
    ),
    (
        Lab::new(50.0000, -0.0010, 2.4900),
        Lab::new(50.0000, 0.0011, -2.4900),
        4.7461,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(50.0000, 0.0000, -2.5000),
        4.3065,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(73.0000, 25.0000, -18.0000),
        27.1492,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(61.0000, -5.0000, 29.0000),
        22.8977,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(56.0000, -27.0000, -3.0000),
        31.9030,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(58.0000, 24.0000, 15.0000),
        19.4535,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(50.0000, 3.1736, 0.5854),
        1.0000,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(50.0000, 3.2972, 0.0000),
        1.0000,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(50.0000, 1.8634, 0.5757),
        1.0000,
    ),
    (
        Lab::new(50.0000, 2.5000, 0.0000),
        Lab::new(50.0000, 3.2592, 0.3350),
        1.0000,
    ),
    (
        Lab::new(60.2574, -34.0099, 36.2677),
        Lab::new(60.4626, -34.1751, 39.4387),
        1.2644,
    ),
    (
        Lab::new(63.0109, -31.0961, -5.8663),
        Lab::new(62.8187, -29.7946, -4.0864),
        1.2630,
    ),
    (
        Lab::new(61.2901, 3.7196, -5.3901),
        Lab::new(61.4292, 2.2480, -4.9620),
        1.8731,
    ),
    (
        Lab::new(35.0831, -44.1164, 3.7933),
        Lab::new(35.0232, -40.0716, 1.5901),
        1.8645,
    ),
    (
        Lab::new(22.7233, 20.0904, -46.6940),
        Lab::new(23.0331, 14.9730, -42.5619),
        2.0373,
    ),
    (
        Lab::new(36.4612, 47.8580, 18.3852),
        Lab::new(36.2715, 50.5065, 21.2231),
        1.4146,
    ),
    (
        Lab::new(90.8027, -2.0831, 1.4410),
        Lab::new(91.1528, -1.6435, 0.0447),
        1.4441,
    ),
    (
        Lab::new(90.9257, -0.5406, -0.9208),
        Lab::new(88.6381, -0.8985, -0.7239),
        1.5381,
    ),
    (
        Lab::new(6.7747, -0.2908, -2.4247),
        Lab::new(5.8714, -0.0985, -2.2286),
        0.6377,
    ),
    (
        Lab::new(2.0776, 0.0795, -1.1350),
        Lab::new(0.9033, -0.0636, -0.5514),
        0.9082,
    ),
];

#[test]
fn sharma_2005_all_34_pairs() {
    for (idx, &(a, b, expected)) in SHARMA_2005_PAIRS.iter().enumerate() {
        let pair_num = idx + 1;
        let forward = delta_e2000(a, b, 1.0, 1.0, 1.0);
        let reverse = delta_e2000(b, a, 1.0, 1.0, 1.0);
        assert_close(forward, expected, 1e-4, &format!("Sharma pair {pair_num}"));
        assert_close(
            forward,
            reverse,
            1e-12,
            &format!("Sharma pair {pair_num} symmetry"),
        );
    }
}

#[test]
fn delta_e2000_parametric_weights() {
    // Pure lightness difference: ΔE00 scales exactly as 1 / k_L.
    let l1 = Lab::new(40.0, 0.0, 0.0);
    let l2 = Lab::new(60.0, 0.0, 0.0);
    let base_l = delta_e2000(l1, l2, 1.0, 1.0, 1.0);
    assert_close(base_l, 20.0, 1e-12, "pure L* around 50 has S_L=1");
    assert_close(
        delta_e2000(l1, l2, 2.0, 1.0, 1.0),
        base_l / 2.0,
        1e-12,
        "k_L=2 halves pure lightness ΔE00",
    );

    // Pure chroma difference along +b* axis (h' = 90° for both -> ΔH' = 0): scales as 1 / k_C.
    let c1 = Lab::new(50.0, 0.0, 20.0);
    let c2 = Lab::new(50.0, 0.0, 40.0);
    let base_c = delta_e2000(c1, c2, 1.0, 1.0, 1.0);
    assert_close(
        delta_e2000(c1, c2, 1.0, 2.5, 1.0),
        base_c / 2.5,
        1e-12,
        "k_C=2.5 scales pure chroma ΔE00",
    );

    // Pure hue difference at equal C' (symmetric across b* axis): scales as 1 / k_H.
    let h1 = Lab::new(50.0, 30.0, 30.0);
    let h2 = Lab::new(50.0, 30.0, -30.0);
    let base_h = delta_e2000(h1, h2, 1.0, 1.0, 1.0);
    assert_close(
        delta_e2000(h1, h2, 1.0, 1.0, 2.0),
        base_h / 2.0,
        1e-12,
        "k_H=2 halves pure hue ΔE00",
    );
}

#[test]
fn delta_e2000_hue_wrap_and_zero_chroma_mean_hue() {
    // Pairs straddling 0° / 360° must have a tiny hue difference, not ~359.8°.
    let a = lch_to_lab(LCh::new(50.0, 40.0, 359.9));
    let b = lch_to_lab(LCh::new(50.0, 40.0, 0.1));
    let de = delta_e2000(a, b, 1.0, 1.0, 1.0);
    assert!(
        de > 0.0 && de < 0.2,
        "wrapped hue ΔE00 should be tiny, got {de}"
    );

    // Case |h1' - h2'| > 180 and h1' + h2' < 360 vs >= 360.
    let c = lch_to_lab(LCh::new(50.0, 35.0, 10.0));
    let d = lch_to_lab(LCh::new(50.0, 35.0, 350.0));
    let de_cd = delta_e2000(c, d, 1.0, 1.0, 1.0);
    let de_dc = delta_e2000(d, c, 1.0, 1.0, 1.0);
    assert_close(de_cd, de_dc, 1e-12, "hue wrap symmetry");

    // Zero-chroma mean-hue branch: when one color is neutral (C' = 0), ΔH' = 0 and h_bar' = h1' + h2'.
    let neutral = Lab::new(50.0, 0.0, 0.0);
    let chromatic = Lab::new(50.0, 20.0, -30.0);
    let de_nc = delta_e2000(neutral, chromatic, 1.0, 1.0, 1.0);
    let de_cn = delta_e2000(chromatic, neutral, 1.0, 1.0, 1.0);
    assert_close(de_nc, de_cn, 1e-12, "zero-chroma symmetry");
    assert!(de_nc.is_finite() && de_nc > 0.0);
}

#[test]
fn delta_e2000_symmetry_random_and_antipodal() {
    let mut rng = Xorshift64(0x5EED_2000_D00D_CAFE);
    for i in 0..200 {
        let a = Lab::new(
            rng.next_range(0.0, 100.0),
            rng.next_range(-128.0, 128.0),
            rng.next_range(-128.0, 128.0),
        );
        let b = Lab::new(
            rng.next_range(0.0, 100.0),
            rng.next_range(-128.0, 128.0),
            rng.next_range(-128.0, 128.0),
        );
        let ab = delta_e2000(a, b, 1.0, 1.0, 1.0);
        let ba = delta_e2000(b, a, 1.0, 1.0, 1.0);
        assert_close(ab, ba, 1e-12, &format!("random pair {i} symmetry"));
    }

    // Exact 180° opposite hues (|h2' - h1'| == 180°).
    let opp_a = Lab::new(55.0, 0.0, 25.0);
    let opp_b = Lab::new(55.0, 0.0, -25.0);
    assert_close(
        delta_e2000(opp_a, opp_b, 1.0, 1.0, 1.0),
        delta_e2000(opp_b, opp_a, 1.0, 1.0, 1.0),
        1e-12,
        "exact 180-deg antipodal symmetry",
    );
}

#[test]
fn delta_e76_hand_values() {
    // 3-4-0 right triangle -> 5.0
    let a = Lab::new(50.0, 10.0, 20.0);
    let b = Lab::new(53.0, 14.0, 20.0);
    assert_close(delta_e76(a, b), 5.0, 1e-12, "3-4-5 triangle");
    assert_close(delta_e76(b, a), 5.0, 1e-12, "3-4-5 symmetry");

    // 2-3-6 box diagonal -> sqrt(4 + 9 + 36) = 7.0
    let c = Lab::new(10.0, -5.0, 8.0);
    let d = Lab::new(12.0, -2.0, 2.0);
    assert_close(delta_e76(c, d), 7.0, 1e-12, "2-3-6 diagonal");

    // Pure axis-aligned shifts.
    assert_close(
        delta_e76(Lab::new(0.0, 0.0, 0.0), Lab::new(100.0, 0.0, 0.0)),
        100.0,
        1e-12,
        "black to white L* shift",
    );
    assert_close(
        delta_e76(Lab::new(50.0, -25.5, 0.0), Lab::new(50.0, 25.5, 0.0)),
        51.0,
        1e-12,
        "a* axis shift",
    );
}

#[test]
fn delta_e94_graphics_reference() {
    // Sharma pair 1 evaluated under CIE94 Graphics:
    // C1 = hypot(2.6772, -79.7751) = 79.820006..., C2 = 82.7485
    // S_C = 1 + 0.045 * C1, S_H = 1 + 0.015 * C1
    let p1 = Lab::new(50.0, 2.6772, -79.7751);
    let p2 = Lab::new(50.0, 0.0, -82.7485);
    assert_close(
        delta_e94(p1, p2, Cie94App::Graphics),
        1.395_038_87,
        1e-6,
        "CIE94 Graphics Sharma pair 1",
    );

    let r1 = Lab::new(50.0, 20.0, 30.0);
    let r2 = Lab::new(55.0, 25.0, 35.0);
    assert_close(
        delta_e94(r1, r2, Cie94App::Graphics),
        5.719_686_09,
        1e-6,
        "CIE94 Graphics general pair",
    );

    // Pure chroma difference from neutral (C1 = 0 -> S_C = 1): equals |dC|.
    assert_close(
        delta_e94(
            Lab::new(50.0, 0.0, 0.0),
            Lab::new(50.0, 3.0, 4.0),
            Cie94App::Graphics,
        ),
        5.0,
        1e-12,
        "CIE94 Graphics from neutral",
    );
}

#[test]
fn delta_e94_textiles_reference() {
    let p1 = Lab::new(50.0, 2.6772, -79.7751);
    let p2 = Lab::new(50.0, 0.0, -82.7485);
    assert_close(
        delta_e94(p1, p2, Cie94App::Textiles),
        1.423_046_21,
        1e-6,
        "CIE94 Textiles Sharma pair 1",
    );

    let r1 = Lab::new(50.0, 20.0, 30.0);
    let r2 = Lab::new(55.0, 25.0, 35.0);
    assert_close(
        delta_e94(r1, r2, Cie94App::Textiles),
        3.667_614_72,
        1e-6,
        "CIE94 Textiles general pair",
    );

    // Textiles uses k_L = 2.0 vs Graphics k_L = 1.0 -> pure lightness distance is halved.
    let l_a = Lab::new(40.0, 10.0, -10.0);
    let l_b = Lab::new(50.0, 10.0, -10.0);
    assert_close(
        delta_e94(l_a, l_b, Cie94App::Graphics),
        10.0,
        1e-12,
        "CIE94 Graphics pure L*",
    );
    assert_close(
        delta_e94(l_a, l_b, Cie94App::Textiles),
        5.0,
        1e-12,
        "CIE94 Textiles pure L*",
    );
}

#[test]
fn delta_e94_documented_asymmetry() {
    // Different chromas -> S_C(a) != S_C(b) -> strictly asymmetric.
    let low_c = Lab::new(50.0, 5.0, 0.0);
    let high_c = Lab::new(50.0, 50.0, 0.0);
    let ab = delta_e94(low_c, high_c, Cie94App::Graphics);
    let ba = delta_e94(high_c, low_c, Cie94App::Graphics);
    assert!(
        (ab - ba).abs() > 10.0,
        "CIE94 should be asymmetric when C1 != C2: ab={ab}, ba={ba}"
    );
    // Exact hand values: |dC| = 45; S_C(5) = 1.225, S_C(50) = 3.25.
    assert_close(ab, 45.0 / 1.225, 1e-12, "CIE94 low->high");
    assert_close(ba, 45.0 / 3.25, 1e-12, "CIE94 high->low");

    // Equal chromas -> symmetric.
    let eq_a = Lab::new(50.0, 30.0, 40.0);
    let eq_b = Lab::new(55.0, -40.0, 30.0);
    assert_close(
        delta_e94(eq_a, eq_b, Cie94App::Graphics),
        delta_e94(eq_b, eq_a, Cie94App::Graphics),
        1e-12,
        "CIE94 equal chroma is symmetric",
    );
}

#[test]
fn delta_e_cmc_2_1_reference() {
    // L >= 16, hue outside [164°, 345°] (h1 ≈ 56.31°).
    let r1 = Lab::new(50.0, 20.0, 30.0);
    let r2 = Lab::new(55.0, 25.0, 35.0);
    assert_close(
        delta_e_cmc(r1, r2, 2.0, 1.0),
        4.208_334_87,
        1e-6,
        "CMC(2:1) L>=16 h=56.3",
    );

    // L >= 16, hue inside [164°, 345°] (h1 = 225°).
    let s1 = Lab::new(40.0, -20.0, -20.0);
    let s2 = Lab::new(44.0, -23.0, -17.0);
    assert_close(
        delta_e_cmc(s1, s2, 2.0, 1.0),
        3.632_668_84,
        1e-6,
        "CMC(2:1) L>=16 h=225",
    );

    // L < 16 branch (S_L = 0.511).
    let d1 = Lab::new(10.0, 5.0, -8.0);
    let d2 = Lab::new(12.0, 6.0, -6.0);
    assert_close(
        delta_e_cmc(d1, d2, 2.0, 1.0),
        3.344_720_94,
        1e-6,
        "CMC(2:1) L<16 branch",
    );

    // Exact closed-form check on L < 16 pure lightness difference: dL / (2 * 0.511).
    assert_close(
        delta_e_cmc(Lab::new(10.0, 0.0, 0.0), Lab::new(12.0, 0.0, 0.0), 2.0, 1.0),
        2.0 / (2.0 * 0.511),
        1e-12,
        "CMC(2:1) pure L* for L<16",
    );
}

#[test]
fn delta_e_cmc_1_1_and_asymmetry() {
    let r1 = Lab::new(50.0, 20.0, 30.0);
    let r2 = Lab::new(55.0, 25.0, 35.0);
    assert_close(
        delta_e_cmc(r1, r2, 1.0, 1.0),
        5.791_419_01,
        1e-6,
        "CMC(1:1) reference",
    );

    // Pure lightness difference: CMC(1:1) == 2 * CMC(2:1).
    let a = Lab::new(60.0, 15.0, -10.0);
    let b = Lab::new(68.0, 15.0, -10.0);
    assert_close(
        delta_e_cmc(a, b, 1.0, 1.0),
        2.0 * delta_e_cmc(a, b, 2.0, 1.0),
        1e-12,
        "CMC(1:1) vs CMC(2:1) lightness ratio",
    );

    // Documented asymmetry when reference and sample differ in L/C/h.
    let ab = delta_e_cmc(r1, r2, 2.0, 1.0);
    let ba = delta_e_cmc(r2, r1, 2.0, 1.0);
    assert!(
        (ab - ba).abs() > 0.05,
        "CMC should be asymmetric: ab={ab}, ba={ba}"
    );
}

#[test]
fn lab_xyz_round_trip_1000_fixed_seed_d65() {
    let mut rng = Xorshift64(0x1234_5678_9ABC_DEF0);
    for i in 0..1000 {
        let xyz = if i < 150 {
            // Very dark / linear segment around and below CIE_EPSILON.
            Xyz::new(
                rng.next_range(-0.02, 0.02),
                rng.next_range(-0.02, 0.02),
                rng.next_range(-0.02, 0.02),
            )
        } else if i < 900 {
            // Normal visible gamut [0, 1.2].
            Xyz::new(
                rng.next_range(0.0, 1.2),
                rng.next_range(0.0, 1.2),
                rng.next_range(0.0, 1.2),
            )
        } else {
            // Bright HDR and extended negative values.
            Xyz::new(
                rng.next_range(-0.5, 5.0),
                rng.next_range(-0.5, 5.0),
                rng.next_range(-0.5, 5.0),
            )
        };

        let lab = xyz_to_lab(xyz, WhitePoint::D65);
        let back = lab_to_xyz(lab, WhitePoint::D65);
        assert_close(back.x, xyz.x, 1e-12, &format!("sample {i} X round-trip"));
        assert_close(back.y, xyz.y, 1e-12, &format!("sample {i} Y round-trip"));
        assert_close(back.z, xyz.z, 1e-12, &format!("sample {i} Z round-trip"));

        let lab_again = xyz_to_lab(back, WhitePoint::D65);
        assert_close(
            lab_again.l,
            lab.l,
            1e-10,
            &format!("sample {i} L round-trip"),
        );
        assert_close(
            lab_again.a,
            lab.a,
            1e-10,
            &format!("sample {i} a round-trip"),
        );
        assert_close(
            lab_again.b,
            lab.b,
            1e-10,
            &format!("sample {i} b round-trip"),
        );
    }
}

#[test]
fn lab_xyz_round_trip_d50_and_custom_whitepoint() {
    assert_eq!(WhitePoint::D65.xyz(), D65_XYZ);
    assert_eq!(WhitePoint::D50.xyz(), D50_XYZ);
    assert_eq!(D65_XYZ, Xyz::new(0.95047, 1.0, 1.08883));
    assert_eq!(D50_XYZ, Xyz::new(0.96422, 1.0, 0.82521));

    let custom_wp = WhitePoint::Custom(Xyz::new(1.09850, 1.0, 0.35585)); // Illuminant A
    let sample = Xyz::new(0.35, 0.42, 0.28);

    for (name, wp) in [
        ("D50", WhitePoint::D50),
        ("D65", WhitePoint::D65),
        ("Custom(A)", custom_wp),
    ] {
        let lab = xyz_to_lab(sample, wp);
        let back = lab_to_xyz(lab, wp);
        assert_close(back.x, sample.x, 1e-12, &format!("{name} X"));
        assert_close(back.y, sample.y, 1e-12, &format!("{name} Y"));
        assert_close(back.z, sample.z, 1e-12, &format!("{name} Z"));
    }

    // D50 and D65 should yield distinct Lab for the same XYZ.
    let lab_d50 = xyz_to_lab(sample, WhitePoint::D50);
    let lab_d65 = xyz_to_lab(sample, WhitePoint::D65);
    assert!((lab_d50.b - lab_d65.b).abs() > 5.0);
}

#[test]
fn white_maps_to_l100_a0_b0() {
    let custom = Xyz::new(0.99, 1.0, 0.88);
    for (name, wp) in [
        ("D65", WhitePoint::D65),
        ("D50", WhitePoint::D50),
        ("Custom", WhitePoint::Custom(custom)),
    ] {
        let w = wp.xyz();
        let lab = xyz_to_lab(w, wp);
        assert_close(lab.l, 100.0, 1e-12, &format!("{name} white L"));
        assert_close(lab.a, 0.0, 1e-12, &format!("{name} white a"));
        assert_close(lab.b, 0.0, 1e-12, &format!("{name} white b"));

        let back = lab_to_xyz(Lab::new(100.0, 0.0, 0.0), wp);
        assert_close(back.x, w.x, 1e-12, &format!("{name} white inverse X"));
        assert_close(back.y, w.y, 1e-12, &format!("{name} white inverse Y"));
        assert_close(back.z, w.z, 1e-12, &format!("{name} white inverse Z"));
    }
}

#[test]
fn black_maps_to_l0() {
    let black = Xyz::new(0.0, 0.0, 0.0);
    for (name, wp) in [
        ("D65", WhitePoint::D65),
        ("D50", WhitePoint::D50),
        ("Custom", WhitePoint::Custom(Xyz::new(0.95, 1.0, 1.05))),
    ] {
        let lab = xyz_to_lab(black, wp);
        assert_eq!(lab.l, 0.0, "{name} black L must be exact 0.0");
        assert_eq!(lab.a, 0.0, "{name} black a must be exact 0.0");
        assert_eq!(lab.b, 0.0, "{name} black b must be exact 0.0");

        let back = lab_to_xyz(lab, wp);
        assert_close(back.x, 0.0, 1e-15, &format!("{name} black inverse X"));
        assert_close(back.y, 0.0, 1e-15, &format!("{name} black inverse Y"));
        assert_close(back.z, 0.0, 1e-15, &format!("{name} black inverse Z"));
    }
}

#[test]
fn cie_epsilon_kappa_continuity() {
    // Verify exact rational constants.
    assert_close(CIE_EPSILON, 216.0 / 24_389.0, 1e-15, "CIE_EPSILON");
    assert_close(CIE_KAPPA, 24_389.0 / 27.0, 1e-12, "CIE_KAPPA");
    assert_close(CIE_EPSILON * CIE_KAPPA, 8.0, 1e-12, "ε * κ == 8");

    // Continuity across t = ε (where L* == 8.0).
    let w = WhitePoint::D65.xyz();
    let delta = 1e-12;
    let below = Xyz::new(
        (CIE_EPSILON - delta) * w.x,
        (CIE_EPSILON - delta) * w.y,
        (CIE_EPSILON - delta) * w.z,
    );
    let exact = Xyz::new(CIE_EPSILON * w.x, CIE_EPSILON * w.y, CIE_EPSILON * w.z);
    let above = Xyz::new(
        (CIE_EPSILON + delta) * w.x,
        (CIE_EPSILON + delta) * w.y,
        (CIE_EPSILON + delta) * w.z,
    );

    let lab_below = xyz_to_lab(below, WhitePoint::D65);
    let lab_exact = xyz_to_lab(exact, WhitePoint::D65);
    let lab_above = xyz_to_lab(above, WhitePoint::D65);
    assert_close(lab_exact.l, 8.0, 1e-12, "L* at t = ε");
    assert_close(lab_below.l, lab_exact.l, 1e-8, "L* continuous from below");
    assert_close(lab_above.l, lab_exact.l, 1e-8, "L* continuous from above");
}

#[test]
fn lch_hue_wrap_359_9_and_0_1() {
    let hi = LCh::new(50.0, 42.0, 359.9);
    let lo = LCh::new(50.0, 42.0, 0.1);

    let lab_hi = lch_to_lab(hi);
    let lab_lo = lch_to_lab(lo);

    // 359.9° has positive a*, tiny negative b*; 0.1° has positive a*, tiny positive b*.
    assert!(lab_hi.a > 41.9 && lab_hi.b < 0.0);
    assert!(lab_lo.a > 41.9 && lab_lo.b > 0.0);

    let back_hi = lab_to_lch(lab_hi);
    let back_lo = lab_to_lch(lab_lo);
    assert_close(back_hi.h_deg, 359.9, 1e-12, "359.9° round-trip");
    assert_close(back_lo.h_deg, 0.1, 1e-12, "0.1° round-trip");
    assert!(back_hi.h_deg >= 0.0 && back_hi.h_deg < 360.0);
    assert!(back_lo.h_deg >= 0.0 && back_lo.h_deg < 360.0);

    // Negative and >= 360° inputs normalize into [0, 360).
    let neg_wrap = lab_to_lch(lch_to_lab(LCh::new(50.0, 30.0, -0.1)));
    assert_close(neg_wrap.h_deg, 359.9, 1e-12, "-0.1° wraps to 359.9°");

    let over_wrap = lab_to_lch(lch_to_lab(LCh::new(50.0, 30.0, 360.0)));
    assert_close(over_wrap.h_deg, 0.0, 1e-12, "360.0° wraps to 0.0°");
    assert!(over_wrap.h_deg >= 0.0 && over_wrap.h_deg < 360.0);

    // Tiny negative b* near 0° must never round to 360.0.
    let tiny_neg = lab_to_lch(Lab::new(50.0, 100.0, -1e-20));
    assert!(
        tiny_neg.h_deg >= 0.0 && tiny_neg.h_deg < 360.0,
        "hue must stay strictly < 360, got {}",
        tiny_neg.h_deg
    );
}

#[test]
fn lch_chroma_zero_hue_is_zero() {
    for lab in [
        Lab::new(0.0, 0.0, 0.0),
        Lab::new(50.0, 0.0, 0.0),
        Lab::new(100.0, -0.0, -0.0),
        Lab::new(73.5, 0.0, -0.0),
    ] {
        let lch = lab_to_lch(lab);
        assert_eq!(lch.l, lab.l);
        assert_eq!(lch.c, 0.0);
        assert_eq!(lch.h_deg, 0.0);
        assert!(lch.h_deg.is_sign_positive());
    }

    let neutral = lch_to_lab(LCh::new(65.0, 0.0, 217.5));
    assert_eq!(neutral, Lab::new(65.0, 0.0, 0.0));
}

#[test]
fn lch_lab_round_trip_all_quadrants() {
    let angles = [
        0.0, 15.0, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0, 359.5,
    ];
    for &h in &angles {
        let lch = LCh::new(62.5, 48.25, h);
        let lab = lch_to_lab(lch);
        let back = lab_to_lch(lab);
        assert_close(back.l, lch.l, 1e-12, &format!("L at {h}°"));
        assert_close(back.c, lch.c, 1e-12, &format!("C at {h}°"));
        assert_close(back.h_deg, h, 1e-12, &format!("h at {h}°"));
        assert!(back.h_deg >= 0.0 && back.h_deg < 360.0);
    }
}

#[test]
fn srgb_primaries_known_lab_values() {
    // Red: (53.2408, 80.0925, 67.2032)
    let red = srgb_to_lab_d65([1.0, 0.0, 0.0]);
    assert_close(red.l, 53.2408, 0.01, "sRGB red L*");
    assert_close(red.a, 80.0925, 0.01, "sRGB red a*");
    assert_close(red.b, 67.2032, 0.01, "sRGB red b*");

    // Green: (87.7347, -86.1827, 83.1793)
    let green = srgb_to_lab_d65([0.0, 1.0, 0.0]);
    assert_close(green.l, 87.7347, 0.01, "sRGB green L*");
    assert_close(green.a, -86.1827, 0.01, "sRGB green a*");
    assert_close(green.b, 83.1793, 0.01, "sRGB green b*");

    // Blue: (32.2970, 79.1875, -107.8602)
    let blue = srgb_to_lab_d65([0.0, 0.0, 1.0]);
    assert_close(blue.l, 32.2970, 0.01, "sRGB blue L*");
    assert_close(blue.a, 79.1875, 0.01, "sRGB blue a*");
    assert_close(blue.b, -107.8602, 0.01, "sRGB blue b*");

    // White & Black.
    let white = srgb_to_lab_d65([1.0, 1.0, 1.0]);
    assert_close(white.l, 100.0, 1e-10, "sRGB white L*");
    assert_close(white.a, 0.0, 1e-10, "sRGB white a*");
    assert_close(white.b, 0.0, 1e-10, "sRGB white b*");

    let black = srgb_to_lab_d65([0.0, 0.0, 0.0]);
    assert_eq!(black, Lab::new(0.0, 0.0, 0.0));

    // Mid-gray [0.5, 0.5, 0.5] -> achromatic, L* ≈ 53.3890.
    let gray = srgb_to_lab_d65([0.5, 0.5, 0.5]);
    assert_close(gray.l, 53.3890, 0.01, "sRGB mid-gray L*");
    assert_close(gray.a, 0.0, 1e-10, "sRGB mid-gray a*");
    assert_close(gray.b, 0.0, 1e-10, "sRGB mid-gray b*");
}

#[test]
fn srgb_to_lab_d65_unclamped_hdr_and_negative() {
    // HDR > 1.0 is not clamped to white.
    let hdr = srgb_to_lab_d65([1.5, 1.5, 1.5]);
    assert!(
        hdr.is_finite() && hdr.l > 120.0,
        "HDR sRGB must not clamp: {hdr:?}"
    );
    assert_close(hdr.a, 0.0, 1e-10, "HDR gray a*");
    assert_close(hdr.b, 0.0, 1e-10, "HDR gray b*");

    // Negative extended sRGB is not clamped to black and does not produce NaN.
    let neg_small = srgb_to_lab_d65([-0.02, -0.02, -0.02]);
    assert!(
        neg_small.is_finite() && neg_small.l < 0.0,
        "small negative sRGB must not clamp: {neg_small:?}"
    );
    let neg_large = srgb_to_lab_d65([-0.5, 0.0, 0.0]);
    assert!(
        neg_large.is_finite() && neg_large.l < 0.0 && neg_large.a < 0.0,
        "negative red sRGB must not clamp or NaN: {neg_large:?}"
    );
}

#[test]
fn zero_self_distance_all_metrics() {
    let samples = [
        Lab::new(0.0, 0.0, 0.0),
        Lab::new(100.0, 0.0, 0.0),
        Lab::new(50.0, 2.6772, -79.7751),
        Lab::new(12.5, -34.0, 18.2),
        Lab::new(88.1, 45.3, -62.7),
        Lab::new(50.0, 0.0, 0.0),
        Lab::new(-5.0, 12.0, -9.0),
    ];
    for &c in &samples {
        assert_eq!(delta_e76(c, c), 0.0, "ΔE76 self-distance for {c:?}");
        assert_eq!(
            delta_e94(c, c, Cie94App::Graphics),
            0.0,
            "ΔE94 Graphics self-distance for {c:?}"
        );
        assert_eq!(
            delta_e94(c, c, Cie94App::Textiles),
            0.0,
            "ΔE94 Textiles self-distance for {c:?}"
        );
        assert_eq!(
            delta_e2000(c, c, 1.0, 1.0, 1.0),
            0.0,
            "ΔE2000 self-distance for {c:?}"
        );
        assert_eq!(
            delta_e_cmc(c, c, 2.0, 1.0),
            0.0,
            "CMC(2:1) self-distance for {c:?}"
        );
        assert_eq!(
            delta_e_cmc(c, c, 1.0, 1.0),
            0.0,
            "CMC(1:1) self-distance for {c:?}"
        );
    }
}

#[test]
fn nan_propagation_all_functions() {
    let ok_lab = Lab::new(50.0, 10.0, -20.0);
    let nan_labs = [
        Lab::new(f64::NAN, 10.0, -20.0),
        Lab::new(50.0, f64::NAN, -20.0),
        Lab::new(50.0, 10.0, f64::NAN),
    ];

    for nan_lab in nan_labs {
        assert!(delta_e76(nan_lab, ok_lab).is_nan());
        assert!(delta_e76(ok_lab, nan_lab).is_nan());
        assert!(delta_e94(nan_lab, ok_lab, Cie94App::Graphics).is_nan());
        assert!(delta_e94(ok_lab, nan_lab, Cie94App::Textiles).is_nan());
        assert!(delta_e2000(nan_lab, ok_lab, 1.0, 1.0, 1.0).is_nan());
        assert!(delta_e2000(ok_lab, nan_lab, 1.0, 1.0, 1.0).is_nan());
        assert!(delta_e_cmc(nan_lab, ok_lab, 2.0, 1.0).is_nan());
        assert!(delta_e_cmc(ok_lab, nan_lab, 2.0, 1.0).is_nan());

        let xyz = lab_to_xyz(nan_lab, WhitePoint::D65);
        assert!(xyz.x.is_nan() && xyz.y.is_nan() && xyz.z.is_nan());

        let lch = lab_to_lch(nan_lab);
        assert!(lch.l.is_nan() && lch.c.is_nan() && lch.h_deg.is_nan());
    }

    // NaN in parametric factors.
    assert!(delta_e2000(ok_lab, ok_lab, f64::NAN, 1.0, 1.0).is_nan());
    assert!(delta_e2000(ok_lab, ok_lab, 1.0, f64::NAN, 1.0).is_nan());
    assert!(delta_e2000(ok_lab, ok_lab, 1.0, 1.0, f64::NAN).is_nan());
    assert!(delta_e_cmc(ok_lab, ok_lab, f64::NAN, 1.0).is_nan());
    assert!(delta_e_cmc(ok_lab, ok_lab, 2.0, f64::NAN).is_nan());

    // NaN in XYZ / LCh / sRGB / Custom WhitePoint.
    for xyz in [
        Xyz::new(f64::NAN, 0.5, 0.5),
        Xyz::new(0.5, f64::NAN, 0.5),
        Xyz::new(0.5, 0.5, f64::NAN),
    ] {
        let lab = xyz_to_lab(xyz, WhitePoint::D65);
        assert!(lab.l.is_nan() && lab.a.is_nan() && lab.b.is_nan());
    }
    let bad_wp = WhitePoint::Custom(Xyz::new(f64::NAN, 1.0, 1.0));
    assert!(xyz_to_lab(D65_XYZ, bad_wp).l.is_nan());
    assert!(lab_to_xyz(ok_lab, bad_wp).x.is_nan());

    for lch in [
        LCh::new(f64::NAN, 10.0, 30.0),
        LCh::new(50.0, f64::NAN, 30.0),
        LCh::new(50.0, 10.0, f64::NAN),
    ] {
        let lab = lch_to_lab(lch);
        assert!(lab.l.is_nan() && lab.a.is_nan() && lab.b.is_nan());
    }

    for rgb in [
        [f64::NAN, 0.5, 0.5],
        [0.5, f64::NAN, 0.5],
        [0.5, 0.5, f64::NAN],
    ] {
        let lab = srgb_to_lab_d65(rgb);
        assert!(lab.l.is_nan() && lab.a.is_nan() && lab.b.is_nan());
    }
}

#[test]
fn invalid_inputs_fail_closed() {
    let ok = Lab::new(50.0, 10.0, -20.0);

    // Infinite inputs fail closed to NaN.
    let inf_lab = Lab::new(f64::INFINITY, 0.0, 0.0);
    let ninf_lab = Lab::new(50.0, f64::NEG_INFINITY, 0.0);
    assert!(delta_e76(inf_lab, ok).is_nan());
    assert!(delta_e94(ninf_lab, ok, Cie94App::Graphics).is_nan());
    assert!(delta_e2000(inf_lab, ok, 1.0, 1.0, 1.0).is_nan());
    assert!(delta_e_cmc(ok, ninf_lab, 2.0, 1.0).is_nan());
    assert!(
        xyz_to_lab(Xyz::new(f64::INFINITY, 0.5, 0.5), WhitePoint::D65)
            .l
            .is_nan()
    );
    assert!(lab_to_xyz(inf_lab, WhitePoint::D65).x.is_nan());
    assert!(lab_to_lch(inf_lab).l.is_nan());
    assert!(lch_to_lab(LCh::new(50.0, f64::INFINITY, 0.0)).l.is_nan());
    assert!(srgb_to_lab_d65([f64::INFINITY, 0.0, 0.0]).l.is_nan());

    // Zero or negative white point components fail closed.
    for bad_wp in [
        WhitePoint::Custom(Xyz::new(0.0, 1.0, 1.0)),
        WhitePoint::Custom(Xyz::new(1.0, -1.0, 1.0)),
        WhitePoint::Custom(Xyz::new(1.0, 1.0, 0.0)),
        WhitePoint::Custom(Xyz::new(f64::INFINITY, 1.0, 1.0)),
    ] {
        assert!(xyz_to_lab(D65_XYZ, bad_wp).l.is_nan());
        assert!(lab_to_xyz(ok, bad_wp).x.is_nan());
    }

    // Negative chroma in LCh fails closed.
    assert!(lch_to_lab(LCh::new(50.0, -0.001, 45.0)).l.is_nan());

    // Non-positive or infinite weighting factors fail closed.
    for bad_w in [0.0, -1.0, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(delta_e2000(ok, ok, bad_w, 1.0, 1.0).is_nan());
        assert!(delta_e2000(ok, ok, 1.0, bad_w, 1.0).is_nan());
        assert!(delta_e2000(ok, ok, 1.0, 1.0, bad_w).is_nan());
        assert!(delta_e_cmc(ok, ok, bad_w, 1.0).is_nan());
        assert!(delta_e_cmc(ok, ok, 2.0, bad_w).is_nan());
    }
}

#[test]
fn extreme_finite_values_no_overflow_or_panic() {
    // Large chroma must not overflow c^7 in ΔE2000 or c^4 in CMC into NaN.
    let big_a = Lab::new(50.0, 1e50, 1e50);
    let big_b = Lab::new(50.0, 1e50, -1e50);
    let de00 = delta_e2000(big_a, big_b, 1.0, 1.0, 1.0);
    assert!(
        de00.is_finite() && de00 > 0.0,
        "ΔE2000 should not overflow for large finite chroma, got {de00}"
    );
    let de_cmc = delta_e_cmc(big_a, big_b, 2.0, 1.0);
    assert!(
        de_cmc.is_finite() && de_cmc > 0.0,
        "CMC should not overflow for large finite chroma, got {de_cmc}"
    );
}
