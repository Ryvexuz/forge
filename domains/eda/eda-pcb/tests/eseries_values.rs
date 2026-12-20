use eda_pcb::eseries_values::{
    ESeries, ESeriesError, ceil_value, decade_values, floor_value, nearest, tolerance_percent,
};
use std::collections::BTreeSet;

const ALL_SERIES: [ESeries; 7] = [
    ESeries::E3,
    ESeries::E6,
    ESeries::E12,
    ESeries::E24,
    ESeries::E48,
    ESeries::E96,
    ESeries::E192,
];

#[test]
fn table_lengths_match_series_names() {
    let expected = [
        (ESeries::E3, 3),
        (ESeries::E6, 6),
        (ESeries::E12, 12),
        (ESeries::E24, 24),
        (ESeries::E48, 48),
        (ESeries::E96, 96),
        (ESeries::E192, 192),
    ];
    for (series, len) in expected {
        assert_eq!(series.count(), len);
        assert_eq!(series.mantissas().len(), len);
    }
}

#[test]
fn e12_contains_4_7_and_8_2() {
    let m = ESeries::E12.mantissas();
    assert!(m.contains(&470));
    assert!(m.contains(&820));
}

#[test]
fn e24_contains_historic_values() {
    let m = ESeries::E24.mantissas();
    for historic in [
        270, 300, 330, 360, 390, 430, 470, 510, 560, 620, 680, 820, 910,
    ] {
        assert!(m.contains(&historic), "E24 missing historic {historic}");
    }
}

#[test]
fn e96_first_and_last_values() {
    let m = ESeries::E96.mantissas();
    assert_eq!(m.first().copied(), Some(100));
    assert_eq!(m.last().copied(), Some(976));
}

#[test]
fn e192_first_iec_exception_and_last_values() {
    let m = ESeries::E192.mantissas();
    assert_eq!(m.first().copied(), Some(100));
    assert_eq!(m[185], 920);
    assert_eq!(m.last().copied(), Some(988));
}

#[test]
fn tables_are_strictly_increasing_and_in_decade() {
    for series in ALL_SERIES {
        let m = series.mantissas();
        assert_eq!(m[0], 100, "{series:?} must start at 100");
        assert!(*m.last().unwrap() < 1000, "{series:?} must stay below 1000");
        for pair in m.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{series:?} not strictly increasing: {} >= {}",
                pair[0],
                pair[1]
            );
        }
    }
}

#[test]
fn coarse_series_subset_property_e3_e6_e12_e24() {
    let e3: BTreeSet<u16> = ESeries::E3.mantissas().iter().copied().collect();
    let e6: BTreeSet<u16> = ESeries::E6.mantissas().iter().copied().collect();
    let e12: BTreeSet<u16> = ESeries::E12.mantissas().iter().copied().collect();
    let e24: BTreeSet<u16> = ESeries::E24.mantissas().iter().copied().collect();
    assert!(e3.is_subset(&e6));
    assert!(e6.is_subset(&e12));
    assert!(e12.is_subset(&e24));
}

#[test]
fn precision_series_subset_property_e48_e96_e192() {
    let e48: BTreeSet<u16> = ESeries::E48.mantissas().iter().copied().collect();
    let e96: BTreeSet<u16> = ESeries::E96.mantissas().iter().copied().collect();
    let e192: BTreeSet<u16> = ESeries::E192.mantissas().iter().copied().collect();
    assert!(e48.is_subset(&e96));
    assert!(e96.is_subset(&e192));
}

#[test]
fn nearest_e12_4500_is_4700() {
    assert_eq!(nearest(ESeries::E12, 4500.0).unwrap(), 4700.0);
}

#[test]
fn nearest_e24_1000_is_exact() {
    assert_eq!(nearest(ESeries::E24, 1000.0).unwrap(), 1000.0);
}

#[test]
fn nearest_decade_wrap_9_8_in_e12_is_10() {
    assert_eq!(nearest(ESeries::E12, 9.8).unwrap(), 10.0);
}

#[test]
fn nearest_sub_unit_decade_0_0047_exact() {
    assert_eq!(nearest(ESeries::E12, 0.0047).unwrap(), 0.0047);
}

#[test]
fn nearest_megohm_decade_1e6_in_e6() {
    assert_eq!(nearest(ESeries::E6, 1e6).unwrap(), 1e6);
    assert_eq!(nearest(ESeries::E6, 1.1e6).unwrap(), 1e6);
    assert_eq!(nearest(ESeries::E6, 9.5e5).unwrap(), 1e6);
}

#[test]
fn nearest_power_of_ten_boundaries_across_decades() {
    for exp in -15..=15 {
        let v = 10_f64.powi(exp);
        let got = nearest(ESeries::E24, v).unwrap();
        let rel_err = (got - v).abs() / v;
        assert!(
            rel_err <= 1e-15,
            "10^{exp}: expected {v}, got {got} (rel_err {rel_err})"
        );
        assert_eq!(floor_value(ESeries::E24, v).unwrap(), got);
        assert_eq!(ceil_value(ESeries::E24, v).unwrap(), got);
    }
}

#[test]
fn nearest_log_space_tie_goes_lower() {
    // Verify arithmetic midpoint vs geometric midpoint distinction first:
    // For E6 [1.0, 1.5], arithmetic mid = 1.25, geometric mid = sqrt(1.5) ≈ 1.2247.
    assert_eq!(nearest(ESeries::E6, 1.24).unwrap(), 1.5);
    assert_eq!(nearest(ESeries::E6, 1.21).unwrap(), 1.0);

    // Every adjacent pair tie (including decade wrap) in every series resolves lower.
    for series in ALL_SERIES {
        let m = series.mantissas();
        for i in 0..m.len() {
            let lo = f64::from(m[i]) / 100.0;
            let hi = if i + 1 < m.len() {
                f64::from(m[i + 1]) / 100.0
            } else {
                10.0
            };
            let gm = (lo * hi).sqrt();
            assert_eq!(
                nearest(series, gm).unwrap(),
                lo,
                "{series:?} tie at {gm} between {lo} and {hi} must go lower"
            );
            assert_eq!(
                nearest(series, gm * 1.0001).unwrap(),
                hi,
                "{series:?} above tie at {gm} must go higher"
            );
        }
    }

    // Scaled tie also resolves lower (covers log10 / scaling fp noise).
    let scaled_gm = (1.5_f64 * 1.8_f64).sqrt() * 1e6;
    assert_eq!(nearest(ESeries::E12, scaled_gm).unwrap(), 1.5e6);
}

#[test]
fn floor_and_ceil_bracket_value() {
    let samples = [
        (ESeries::E3, 3.0),
        (ESeries::E6, 4.0),
        (ESeries::E12, 4.8),
        (ESeries::E24, 2.85),
        (ESeries::E48, 3.25),
        (ESeries::E96, 4.17),
        (ESeries::E192, 9.81),
        (ESeries::E12, 0.0051),
        (ESeries::E24, 73_200.0),
    ];
    for (series, v) in samples {
        let lo = floor_value(series, v).unwrap();
        let hi = ceil_value(series, v).unwrap();
        assert!(lo <= v, "{series:?}: floor {lo} > {v}");
        assert!(v <= hi, "{series:?}: ceil {hi} < {v}");
        assert!(lo < hi, "{series:?}: non-member {v} should have lo < hi");
    }
}

#[test]
fn floor_equals_ceil_for_exact_members() {
    for series in ALL_SERIES {
        for exp in [-6, -3, 0, 3, 6] {
            for val in decade_values(series, exp).unwrap() {
                let lo = floor_value(series, val).unwrap();
                let hi = ceil_value(series, val).unwrap();
                let n = nearest(series, val).unwrap();
                assert_eq!(lo, val, "{series:?} floor mismatch at {val}");
                assert_eq!(hi, val, "{series:?} ceil mismatch at {val}");
                assert_eq!(n, val, "{series:?} nearest mismatch at {val}");
            }
        }
    }
}

#[test]
fn floor_and_ceil_relative_tolerance_and_decade_wrap() {
    // Within 1e-9 relative below 4.7 snaps up for floor_value too.
    assert_eq!(floor_value(ESeries::E12, 4.7 * (1.0 - 5e-10)).unwrap(), 4.7);
    // Outside 1e-9 relative below 4.7 stays at 3.9.
    assert_eq!(floor_value(ESeries::E12, 4.7 * (1.0 - 1e-8)).unwrap(), 3.9);
    // Within 1e-9 relative above 4.7 snaps down for ceil_value too.
    assert_eq!(ceil_value(ESeries::E12, 4.7 * (1.0 + 5e-10)).unwrap(), 4.7);
    // Outside 1e-9 relative above 4.7 moves up to 5.6.
    assert_eq!(ceil_value(ESeries::E12, 4.7 * (1.0 + 1e-8)).unwrap(), 5.6);
    // Decade wrap just below 10.0 within tolerance.
    assert_eq!(
        floor_value(ESeries::E12, 10.0 * (1.0 - 5e-10)).unwrap(),
        10.0
    );
    assert_eq!(ceil_value(ESeries::E12, 9.8).unwrap(), 10.0);
    assert_eq!(floor_value(ESeries::E12, 9.8).unwrap(), 8.2);
}

#[test]
fn decade_values_scaling_and_validation() {
    let e12_k = decade_values(ESeries::E12, 3).unwrap();
    assert_eq!(e12_k.len(), 12);
    assert_eq!(e12_k[0], 1000.0);
    assert_eq!(e12_k[8], 4700.0);
    assert_eq!(e12_k[11], 8200.0);

    let e12_m = decade_values(ESeries::E12, -3).unwrap();
    assert_eq!(e12_m[0], 0.001);
    assert_eq!(e12_m[8], 0.0047);

    assert_eq!(decade_values(ESeries::E3, -15).unwrap().len(), 3);
    assert_eq!(decade_values(ESeries::E3, 15).unwrap().len(), 3);

    for bad_exp in [-16, 16, -400, 400, i32::MIN, i32::MAX] {
        assert!(
            matches!(
                decade_values(ESeries::E12, bad_exp),
                Err(ESeriesError::OutOfRange(_))
            ),
            "expected OutOfRange for decade_exp={bad_exp}"
        );
    }
}

#[test]
fn invalid_values_non_finite_and_non_positive_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(nearest(ESeries::E12, bad), Err(ESeriesError::NonFinite));
        assert_eq!(floor_value(ESeries::E12, bad), Err(ESeriesError::NonFinite));
        assert_eq!(ceil_value(ESeries::E12, bad), Err(ESeriesError::NonFinite));
    }
    for bad in [0.0, -0.0, -1e-12, -1.0, -1000.0] {
        assert_eq!(nearest(ESeries::E12, bad), Err(ESeriesError::NonPositive));
        assert_eq!(
            floor_value(ESeries::E12, bad),
            Err(ESeriesError::NonPositive)
        );
        assert_eq!(
            ceil_value(ESeries::E12, bad),
            Err(ESeriesError::NonPositive)
        );
    }
}

#[test]
fn out_of_range_values_rejected() {
    for bad in [9.99e-16, 1e-16, f64::MIN_POSITIVE, 1.001e15, 1e16, f64::MAX] {
        assert_eq!(
            nearest(ESeries::E12, bad),
            Err(ESeriesError::OutOfRange(bad))
        );
        assert_eq!(
            floor_value(ESeries::E12, bad),
            Err(ESeriesError::OutOfRange(bad))
        );
        assert_eq!(
            ceil_value(ESeries::E12, bad),
            Err(ESeriesError::OutOfRange(bad))
        );
    }
    assert!(nearest(ESeries::E12, 1e-15).is_ok());
    assert!(nearest(ESeries::E12, 1e15).is_ok());
}

#[test]
fn tolerance_percent_matches_iec_values() {
    assert_eq!(tolerance_percent(ESeries::E3), 40.0);
    assert_eq!(tolerance_percent(ESeries::E6), 20.0);
    assert_eq!(tolerance_percent(ESeries::E12), 10.0);
    assert_eq!(tolerance_percent(ESeries::E24), 5.0);
    assert_eq!(tolerance_percent(ESeries::E48), 2.0);
    assert_eq!(tolerance_percent(ESeries::E96), 1.0);
    assert_eq!(tolerance_percent(ESeries::E192), 0.5);
}

#[test]
fn operations_are_deterministic() {
    let inputs = [0.0047, 9.8, 1000.0, 4500.0, 1e6, 3.15];
    for series in ALL_SERIES {
        let first_pass: Vec<_> = inputs
            .iter()
            .map(|&v| {
                (
                    nearest(series, v).unwrap().to_bits(),
                    floor_value(series, v).unwrap().to_bits(),
                    ceil_value(series, v).unwrap().to_bits(),
                )
            })
            .collect();
        let second_pass: Vec<_> = inputs
            .iter()
            .map(|&v| {
                (
                    nearest(series, v).unwrap().to_bits(),
                    floor_value(series, v).unwrap().to_bits(),
                    ceil_value(series, v).unwrap().to_bits(),
                )
            })
            .collect();
        assert_eq!(first_pass, second_pass);
        assert_eq!(
            decade_values(series, 2).unwrap(),
            decade_values(series, 2).unwrap()
        );
    }
}

#[test]
fn error_display_messages_are_non_empty() {
    let errs = [
        ESeriesError::NonFinite,
        ESeriesError::NonPositive,
        ESeriesError::OutOfRange(1e20),
    ];
    for err in errs {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
