use std::f64::consts::PI;

use eda_pcb::awg_gauge::{
    Awg, AwgError, Conductor, MAX_GAUGE, MIN_GAUGE, area_mm2, diameter_mm, min_gauge_for_area,
    nearest_gauge_for_diameter, resistance_ohm_per_m,
};

#[test]
fn diameter_36_awg_exact() {
    let d = diameter_mm(Awg(36));
    assert!(
        (d - 0.127).abs() < 1e-9,
        "expected 36 AWG = 0.127 mm, got {d}"
    );
}

#[test]
fn diameter_4_0_exact() {
    let d = diameter_mm(Awg(-3));
    assert!(
        (d - 11.684).abs() < 1e-9,
        "expected 4/0 = 11.684 mm, got {d}"
    );
}

#[test]
fn diameters_match_standard_table() {
    let table: &[(i32, f64)] = &[
        (-3, 11.684),
        (-2, 10.405),
        (-1, 9.266),
        (0, 8.251),
        (10, 2.588),
        (12, 2.053),
        (14, 1.628),
        (18, 1.024),
        (22, 0.644),
        (24, 0.511),
        (36, 0.127),
    ];
    for &(gauge, expected_mm) in table {
        let actual = diameter_mm(Awg(gauge));
        assert!(
            (actual - expected_mm).abs() <= 0.001,
            "AWG {gauge}: expected {expected_mm} mm (±0.001), got {actual} mm"
        );
    }
}

#[test]
fn areas_match_standard_table() {
    let table: &[(i32, f64, f64)] = &[
        (-3, 107.219, 0.05),
        (0, 53.475, 0.05),
        (10, 5.261, 0.01),
        (12, 3.309, 0.01),
        (14, 2.081, 0.01),
        (18, 0.823, 0.005),
        (22, 0.326, 0.005),
        (24, 0.205, 0.005),
        (36, 0.0127, 0.0005),
    ];
    for &(gauge, expected_mm2, tol) in table {
        let actual = area_mm2(Awg(gauge));
        assert!(
            (actual - expected_mm2).abs() <= tol,
            "AWG {gauge}: expected {expected_mm2} mm² (±{tol}), got {actual} mm²"
        );
    }
}

#[test]
fn area_matches_circle_formula_for_all_gauges() {
    for n in MIN_GAUGE..=MAX_GAUGE {
        let g = Awg(n);
        let d = diameter_mm(g);
        let expected = 0.25 * PI * d * d;
        assert!((area_mm2(g) - expected).abs() < 1e-12);
    }
}

#[test]
fn diameter_and_area_strictly_decrease_with_gauge() {
    for n in MIN_GAUGE..MAX_GAUGE {
        assert!(
            diameter_mm(Awg(n)) > diameter_mm(Awg(n + 1)),
            "diameter not strictly decreasing at {n} -> {}",
            n + 1
        );
        assert!(
            area_mm2(Awg(n)) > area_mm2(Awg(n + 1)),
            "area not strictly decreasing at {n} -> {}",
            n + 1
        );
    }
}

#[test]
fn consecutive_diameter_ratio_constant() {
    let expected_ratio = 92.0_f64.powf(1.0 / 39.0);
    for n in MIN_GAUGE..MAX_GAUGE {
        let ratio = diameter_mm(Awg(n)) / diameter_mm(Awg(n + 1));
        assert!(
            (ratio - expected_ratio).abs() < 1e-12,
            "ratio at {n}/{}: expected {expected_ratio}, got {ratio}",
            n + 1
        );
    }
}

#[test]
fn six_gauges_approximately_halves_diameter() {
    for n in MIN_GAUGE..=(MAX_GAUGE - 6) {
        let ratio = diameter_mm(Awg(n + 6)) / diameter_mm(Awg(n));
        let rel_err = (ratio - 0.5).abs() / 0.5;
        assert!(
            rel_err <= 0.015,
            "6-gauge ratio {n} -> {}: expected 0.5 (±1.5%), got {ratio}",
            n + 6
        );
    }
}

#[test]
fn copper_12_awg_resistance_at_20c() {
    let r = resistance_ohm_per_m(Awg(12), Conductor::Copper, 20.0).unwrap();
    let expected = 5.21e-3;
    let rel_err = (r - expected).abs() / expected;
    assert!(
        rel_err <= 0.01,
        "12 AWG copper at 20 °C: expected {expected} Ω/m (±1%), got {r} Ω/m"
    );
}

#[test]
fn aluminum_resistance_higher_than_copper() {
    let expected_ratio =
        Conductor::Aluminum.resistivity_20c_ohm_m() / Conductor::Copper.resistivity_20c_ohm_m();
    for n in [MIN_GAUGE, 0, 12, 24, MAX_GAUGE] {
        let r_cu = resistance_ohm_per_m(Awg(n), Conductor::Copper, 20.0).unwrap();
        let r_al = resistance_ohm_per_m(Awg(n), Conductor::Aluminum, 20.0).unwrap();
        assert!(r_al > r_cu);
        assert!(((r_al / r_cu) - expected_ratio).abs() < 1e-12);
    }
}

#[test]
fn temperature_coefficient_at_75c() {
    let dt = 75.0 - 20.0;
    for conductor in [Conductor::Copper, Conductor::Aluminum] {
        let r20 = resistance_ohm_per_m(Awg(12), conductor, 20.0).unwrap();
        let r75 = resistance_ohm_per_m(Awg(12), conductor, 75.0).unwrap();
        let expected_factor = 1.0 + conductor.temp_coeff_per_k() * dt;
        assert!(
            ((r75 / r20) - expected_factor).abs() < 1e-12,
            "{conductor:?}: expected factor {expected_factor}, got {}",
            r75 / r20
        );
    }
    let r20_cu = resistance_ohm_per_m(Awg(12), Conductor::Copper, 20.0).unwrap();
    let r75_cu = resistance_ohm_per_m(Awg(12), Conductor::Copper, 75.0).unwrap();
    assert!((r75_cu / r20_cu - 1.21615).abs() < 1e-9);
}

#[test]
fn nearest_gauge_exact_table_diameters() {
    for n in MIN_GAUGE..=MAX_GAUGE {
        let g = Awg(n);
        assert_eq!(nearest_gauge_for_diameter(diameter_mm(g)), Ok(g));
    }
}

#[test]
fn nearest_gauge_tie_breaks_toward_thicker() {
    for n in MIN_GAUGE..MAX_GAUGE {
        let thicker = Awg(n);
        let thinner = Awg(n + 1);
        let d_hi = diameter_mm(thicker);
        let d_lo = diameter_mm(thinner);
        let mid = 0.5 * (d_hi + d_lo);
        assert_eq!(
            nearest_gauge_for_diameter(mid),
            Ok(thicker),
            "tie between {n} and {} should pick thicker {n}",
            n + 1
        );
        let slightly_thinner = mid - (d_hi - d_lo) * 1e-4;
        assert_eq!(
            nearest_gauge_for_diameter(slightly_thinner),
            Ok(thinner),
            "value below midpoint between {n} and {} should pick thinner {}",
            n + 1,
            n + 1
        );
    }
}

#[test]
fn nearest_gauge_clamps_outside_table_bounds() {
    assert_eq!(nearest_gauge_for_diameter(50.0), Ok(Awg(MIN_GAUGE)));
    assert_eq!(nearest_gauge_for_diameter(0.001), Ok(Awg(MAX_GAUGE)));
}

#[test]
fn min_gauge_for_area_boundaries() {
    for n in MIN_GAUGE..=MAX_GAUGE {
        let g = Awg(n);
        let a = area_mm2(g);
        assert_eq!(min_gauge_for_area(a), Ok(g));
    }

    // Slightly above a gauge's area steps up to the next thicker gauge.
    for n in (MIN_GAUGE + 1)..=MAX_GAUGE {
        let a = area_mm2(Awg(n));
        let slightly_larger = a * (1.0 + 1e-9);
        assert_eq!(min_gauge_for_area(slightly_larger), Ok(Awg(n - 1)));
    }

    // Tiny positive area fits in 40 AWG.
    assert_eq!(min_gauge_for_area(1e-9), Ok(Awg(MAX_GAUGE)));

    // Larger than 4/0 returns OutOfRange.
    let over_max = area_mm2(Awg(MIN_GAUGE)) * (1.0 + 1e-9);
    assert_eq!(min_gauge_for_area(over_max), Err(AwgError::OutOfRange));
}

#[test]
fn parse_all_canonical_and_alias_forms() {
    assert_eq!(Awg::parse("4/0"), Ok(Awg(-3)));
    assert_eq!(Awg::parse("0000"), Ok(Awg(-3)));
    assert_eq!(Awg::parse("3/0"), Ok(Awg(-2)));
    assert_eq!(Awg::parse("000"), Ok(Awg(-2)));
    assert_eq!(Awg::parse("2/0"), Ok(Awg(-1)));
    assert_eq!(Awg::parse("00"), Ok(Awg(-1)));
    assert_eq!(Awg::parse("1/0"), Ok(Awg(0)));
    assert_eq!(Awg::parse("0"), Ok(Awg(0)));
    assert_eq!(Awg::parse("12"), Ok(Awg(12)));
    assert_eq!(Awg::parse(" 12 "), Ok(Awg(12)));
    assert_eq!(Awg::parse("1"), Ok(Awg(1)));
    assert_eq!(Awg::parse("40"), Ok(Awg(40)));
    assert_eq!("4/0".parse::<Awg>(), Ok(Awg(-3)));
    assert_eq!("22".parse::<Awg>(), Ok(Awg(22)));
}

#[test]
fn display_canonical_forms_and_roundtrip() {
    assert_eq!(Awg(-3).to_string(), "4/0");
    assert_eq!(Awg(-2).to_string(), "3/0");
    assert_eq!(Awg(-1).to_string(), "2/0");
    assert_eq!(Awg(0).to_string(), "0");
    assert_eq!(Awg(12).to_string(), "12");
    assert_eq!(Awg(40).to_string(), "40");

    for n in MIN_GAUGE..=MAX_GAUGE {
        let g = Awg(n);
        let text = g.to_string();
        assert_eq!(Awg::parse(&text), Ok(g), "roundtrip failed for {text}");
    }
}

#[test]
fn parse_rejects_invalid_and_out_of_range_strings() {
    let invalid_parse = [
        "", "   ", "abc", "5/0", "0/0", "00000", "4/1", "-1", "-3", "-4", "+12", "12.0", "12 AWG",
        "01", "012", "12a",
    ];
    for s in invalid_parse {
        assert_eq!(
            Awg::parse(s),
            Err(AwgError::Parse),
            "expected Parse for {s:?}"
        );
    }
    assert_eq!(Awg::parse("41"), Err(AwgError::OutOfRange));
    assert_eq!(Awg::parse("999"), Err(AwgError::OutOfRange));
    assert_eq!(
        Awg::parse("99999999999999999999"),
        Err(AwgError::OutOfRange)
    );
}

#[test]
fn out_of_range_gauge_rejected() {
    assert_eq!(Awg::new(-4), Err(AwgError::OutOfRange));
    assert_eq!(Awg::new(41), Err(AwgError::OutOfRange));
    assert_eq!(Awg::new(i32::MIN), Err(AwgError::OutOfRange));
    assert_eq!(Awg::new(i32::MAX), Err(AwgError::OutOfRange));
    assert_eq!(Awg::new(-3), Ok(Awg(-3)));
    assert_eq!(Awg::new(40), Ok(Awg(40)));

    assert_eq!(
        resistance_ohm_per_m(Awg(-4), Conductor::Copper, 20.0),
        Err(AwgError::OutOfRange)
    );
    assert_eq!(
        resistance_ohm_per_m(Awg(41), Conductor::Aluminum, 20.0),
        Err(AwgError::OutOfRange)
    );
    // Out-of-range gauges do not panic in geometry functions.
    let _ = diameter_mm(Awg(i32::MIN));
    let _ = diameter_mm(Awg(i32::MAX));
    let _ = area_mm2(Awg(i32::MIN));
    let _ = area_mm2(Awg(i32::MAX));
}

#[test]
fn non_finite_temperature_rejected() {
    for temp in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            resistance_ohm_per_m(Awg(12), Conductor::Copper, temp),
            Err(AwgError::NonFinite)
        );
    }
}

#[test]
fn temperature_below_absolute_zero_rejected() {
    assert_eq!(
        resistance_ohm_per_m(Awg(12), Conductor::Copper, -273.16),
        Err(AwgError::OutOfRange)
    );
    assert_eq!(
        resistance_ohm_per_m(Awg(12), Conductor::Aluminum, -300.0),
        Err(AwgError::OutOfRange)
    );
    // Exactly absolute zero is accepted by range validation.
    assert!(resistance_ohm_per_m(Awg(12), Conductor::Copper, -273.15).is_ok());
}

#[test]
fn non_positive_and_non_finite_geometry_inputs_rejected() {
    for bad in [0.0, -0.0, -1.0, -1e-9] {
        assert_eq!(nearest_gauge_for_diameter(bad), Err(AwgError::NonPositive));
        assert_eq!(min_gauge_for_area(bad), Err(AwgError::NonPositive));
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(nearest_gauge_for_diameter(bad), Err(AwgError::NonFinite));
        assert_eq!(min_gauge_for_area(bad), Err(AwgError::NonFinite));
    }
}

#[test]
fn error_display_messages_non_empty() {
    for err in [
        AwgError::OutOfRange,
        AwgError::NonFinite,
        AwgError::NonPositive,
        AwgError::Parse,
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
    }
}
