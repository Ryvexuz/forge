//! Integration tests for `debugger_profiler::log_histogram`.

use debugger_profiler::log_histogram::{HistError, LogHistogram};

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

fn hist(bits: u8, max: u64) -> LogHistogram {
    LogHistogram::new(bits, max).expect("valid histogram parameters")
}

/// Relative bucket width of the bucket holding `v`.
fn rel_width(h: &LogHistogram, v: u64) -> f64 {
    let (lo, hi) = h.bucket_bounds(h.bucket_index(v));
    (hi - lo) as f64 / lo.max(1) as f64
}

#[test]
fn small_values_are_exact() {
    for bits in 1..=10u8 {
        let h = hist(bits, u64::MAX);
        for v in 0..(1u64 << bits) {
            let idx = h.bucket_index(v);
            assert_eq!(idx as u64, v, "bits {bits} value {v}");
            assert_eq!(h.bucket_bounds(idx), (v, v), "bits {bits} value {v}");
        }
    }
}

#[test]
fn first_octave_above_sub_range_is_exact_too() {
    let h = hist(3, 1000);
    for v in 8..16u64 {
        assert_eq!(h.bucket_bounds(h.bucket_index(v)), (v, v));
    }
    // 16..=17 shares one bucket of width 2 at 3 bits.
    assert_eq!(h.bucket_index(16), h.bucket_index(17));
    assert_eq!(h.bucket_bounds(h.bucket_index(16)), (16, 17));
}

#[test]
fn relative_error_bound_holds_over_lcg_values() {
    let mut rng = Lcg(0x5eed_1234_abcd_0001);
    for bits in [1u8, 2, 5, 7, 10] {
        let h = hist(bits, u64::MAX);
        let bound = 1.0 / (1u64 << bits) as f64;
        for _ in 0..10_000 {
            // Mix magnitudes: shift the raw value right by 0..63 bits.
            let raw = rng.next();
            let v = raw >> (rng.next() % 64);
            let (lo, hi) = h.bucket_bounds(h.bucket_index(v));
            assert!(lo <= v && v <= hi, "bits {bits}: {v} not in [{lo}, {hi}]");
            let err = rel_width(&h, v);
            assert!(err <= bound, "bits {bits}: value {v} width {err} > {bound}");
        }
    }
}

#[test]
fn extreme_values_fall_in_their_buckets() {
    for bits in 1..=10u8 {
        let h = hist(bits, u64::MAX);
        for v in [0, 1, u64::MAX, u64::MAX - 1, 1 << 63, (1 << 63) - 1] {
            let (lo, hi) = h.bucket_bounds(h.bucket_index(v));
            assert!(lo <= v && v <= hi, "bits {bits}: {v} not in [{lo}, {hi}]");
        }
        let last = h.bucket_index(u64::MAX);
        assert_eq!(h.bucket_count(), last + 1);
        assert_eq!(h.bucket_bounds(last).1, u64::MAX);
    }
}

#[test]
fn buckets_are_monotonic_and_contiguous() {
    for bits in [1u8, 4, 10] {
        let h = hist(bits, u64::MAX);
        let (lo0, _) = h.bucket_bounds(0);
        assert_eq!(lo0, 0);
        for i in 0..h.bucket_count() - 1 {
            let (lo, hi) = h.bucket_bounds(i);
            let (next_lo, next_hi) = h.bucket_bounds(i + 1);
            assert!(lo <= hi, "bits {bits} bucket {i}");
            assert!(next_lo <= next_hi, "bits {bits} bucket {}", i + 1);
            assert_eq!(hi + 1, next_lo, "bits {bits} gap after bucket {i}");
            assert_eq!(h.bucket_index(lo), i);
            assert_eq!(h.bucket_index(hi), i);
        }
    }
}

#[test]
fn bucket_index_is_monotonic_in_value() {
    let h = hist(4, 1 << 20);
    let mut prev = 0usize;
    for v in 0..=(1u64 << 20) {
        let idx = h.bucket_index(v);
        assert!(idx == prev || idx == prev + 1, "value {v}: {prev} -> {idx}");
        prev = idx;
    }
    assert_eq!(prev + 1, h.bucket_count());
}

#[test]
fn out_of_range_bucket_bounds_are_saturated() {
    let h = hist(2, u64::MAX);
    assert_eq!(h.bucket_bounds(usize::MAX), (u64::MAX, u64::MAX));
    assert_eq!(h.bucket_bounds(h.bucket_count()), (u64::MAX, u64::MAX));
}

#[test]
fn uniform_quantiles_within_tolerance() {
    let bits = 7u8;
    let mut h = hist(bits, 10_000);
    for v in 1..=1000u64 {
        h.record(v).unwrap();
    }
    let tol = 1.0 / (1u64 << bits) as f64;
    for (q, expected) in [(0.5, 500.0), (0.9, 900.0), (0.99, 990.0), (0.25, 250.0)] {
        let got = h.quantile(q).unwrap() as f64;
        assert!(got >= expected, "q {q}: {got} < {expected}");
        assert!(
            (got - expected) / expected <= tol,
            "q {q}: {got} too far from {expected}"
        );
    }
}

#[test]
fn quantile_extremes_hit_min_bucket_and_max() {
    let mut h = hist(3, 1_000_000);
    for v in [37u64, 1000, 5000, 123_456] {
        h.record(v).unwrap();
    }
    let q0 = h.quantile(0.0).unwrap();
    let (lo, hi) = h.bucket_bounds(h.bucket_index(37));
    assert!(
        q0 >= lo && q0 <= hi,
        "q0 {q0} outside min bucket [{lo}, {hi}]"
    );
    assert_eq!(h.quantile(1.0).unwrap(), 123_456);
}

#[test]
fn quantile_is_clamped_to_recorded_max() {
    let mut h = hist(1, 1 << 40);
    h.record(1_000_001).unwrap();
    let (_, hi) = h.bucket_bounds(h.bucket_index(1_000_001));
    assert!(hi > 1_000_001);
    assert_eq!(h.quantile(0.5).unwrap(), 1_000_001);
    assert!(h.quantile(0.5).unwrap() <= h.max_value());
}

#[test]
fn quantiles_are_monotonic_in_q() {
    let mut rng = Lcg(42);
    let mut h = hist(5, 1 << 30);
    for _ in 0..5000 {
        h.record(rng.next() % (1 << 30)).unwrap();
    }
    let mut prev = 0;
    for i in 0..=1000 {
        let q = f64::from(i) / 1000.0;
        let v = h.quantile(q).unwrap();
        assert!(v >= prev, "q {q}: {v} < {prev}");
        prev = v;
    }
}

#[test]
fn merge_equals_recording_the_union() {
    let mut rng = Lcg(7);
    let mut a = hist(6, 1 << 32);
    let mut b = hist(6, 1 << 32);
    let mut union = hist(6, 1 << 32);
    for i in 0..4000 {
        let v = rng.next() % (1 << 32);
        if i % 3 == 0 {
            a.record(v).unwrap();
        } else {
            b.record(v).unwrap();
        }
        union.record(v).unwrap();
    }
    a.merge(&b).unwrap();
    assert_eq!(a, union);
    assert_eq!(a.summary(), union.summary());
}

#[test]
fn merge_with_empty_is_identity_both_ways() {
    let mut full = hist(4, 1000);
    for v in [3u64, 99, 512] {
        full.record(v).unwrap();
    }
    let before = full.clone();
    full.merge(&hist(4, 1000)).unwrap();
    assert_eq!(full, before);

    let mut empty = hist(4, 1000);
    empty.merge(&before).unwrap();
    assert_eq!(empty, before);
}

#[test]
fn merge_mismatch_is_rejected_without_change() {
    let mut a = hist(4, 1000);
    a.record(10).unwrap();
    let before = a.clone();
    let mut other_bits = hist(5, 1000);
    other_bits.record(10).unwrap();
    let mut other_max = hist(4, 2000);
    other_max.record(10).unwrap();
    assert_eq!(a.merge(&other_bits), Err(HistError::PrecisionMismatch));
    assert_eq!(a.merge(&other_max), Err(HistError::PrecisionMismatch));
    assert_eq!(a, before);
}

#[test]
fn record_n_equals_repeated_record() {
    let mut a = hist(3, 1 << 20);
    let mut b = hist(3, 1 << 20);
    for (v, n) in [(5u64, 4u64), (777, 10), (1 << 19, 3), (0, 2)] {
        a.record_n(v, n).unwrap();
        for _ in 0..n {
            b.record(v).unwrap();
        }
    }
    assert_eq!(a, b);
    assert_eq!(a.total(), 19);
}

#[test]
fn record_n_zero_changes_nothing_but_still_validates() {
    let mut h = hist(3, 100);
    h.record_n(50, 0).unwrap();
    assert!(h.is_empty());
    assert_eq!(h.min(), None);
    assert_eq!(
        h.record_n(101, 0),
        Err(HistError::ValueOutOfRange {
            value: 101,
            max: 100
        })
    );
}

#[test]
fn counts_sum_to_total() {
    let mut rng = Lcg(99);
    let mut h = hist(8, 1 << 48);
    for _ in 0..3000 {
        let v = rng.next() % (1 << 48);
        h.record_n(v, rng.next() % 5).unwrap();
    }
    assert_eq!(h.counts().iter().sum::<u64>(), h.total());
    assert_eq!(h.iter_nonzero().map(|(_, _, c)| c).sum::<u64>(), h.total());
}

#[test]
fn summary_is_none_when_empty() {
    let h = hist(4, 1000);
    assert_eq!(h.summary(), None);
    assert_eq!(h.quantile(0.5), Err(HistError::Empty));
    assert_eq!(h.iter_nonzero().count(), 0);
}

#[test]
fn summary_reports_exact_min_max_and_close_mean() {
    let bits = 6u8;
    let mut h = hist(bits, 1 << 20);
    let values: Vec<u64> = (1..=2000u64).map(|i| i * 37).collect();
    for &v in &values {
        h.record(v).unwrap();
    }
    let s = h.summary().unwrap();
    assert_eq!(s.count, 2000);
    assert_eq!(s.min, 37);
    assert_eq!(s.max, 74_000);
    let true_mean = values.iter().sum::<u64>() as f64 / values.len() as f64;
    assert!((s.mean - true_mean).abs() / true_mean <= 1.0 / (1u64 << bits) as f64);
    assert!(s.p50 <= s.p90 && s.p90 <= s.p99 && s.p99 <= s.p999 && s.p999 <= s.max);
    assert_eq!(s.p50, h.quantile(0.5).unwrap());
}

#[test]
fn summary_of_single_value_is_that_value() {
    let mut h = hist(2, 1000);
    h.record(7).unwrap();
    let s = h.summary().unwrap();
    assert_eq!((s.count, s.min, s.max), (1, 7, 7));
    assert_eq!(s.mean, 7.0);
    assert_eq!((s.p50, s.p90, s.p99, s.p999), (7, 7, 7, 7));
}

#[test]
fn counts_saturate_instead_of_overflowing() {
    let mut h = hist(2, 100);
    h.record_n(10, u64::MAX - 1).unwrap();
    h.record_n(10, 5).unwrap();
    h.record(20).unwrap();
    assert_eq!(h.total(), u64::MAX);
    assert_eq!(h.counts()[h.bucket_index(10)], u64::MAX);

    let copy = h.clone();
    h.merge(&copy).unwrap();
    assert_eq!(h.total(), u64::MAX);
    assert_eq!(h.counts()[h.bucket_index(10)], u64::MAX);
    assert_eq!(h.quantile(1.0).unwrap(), 20);
}

#[test]
fn iter_nonzero_is_ascending_and_contains_values() {
    let mut h = hist(3, 1 << 16);
    let values = [60_000u64, 3, 3, 900, 17, 60_001, 0];
    for v in values {
        h.record(v).unwrap();
    }
    let buckets: Vec<_> = h.iter_nonzero().collect();
    for pair in buckets.windows(2) {
        assert!(pair[0].1 < pair[1].0, "not ascending: {pair:?}");
    }
    for v in values {
        assert!(buckets.iter().any(|&(lo, hi, _)| lo <= v && v <= hi));
    }
    assert_eq!(buckets[0], (0, 0, 1));
    assert_eq!(buckets[1], (3, 3, 2));
}

#[test]
fn bad_precision_is_rejected() {
    assert_eq!(LogHistogram::new(0, 100), Err(HistError::BadPrecision));
    assert_eq!(LogHistogram::new(11, 100), Err(HistError::BadPrecision));
    assert_eq!(
        LogHistogram::new(u8::MAX, 100),
        Err(HistError::BadPrecision)
    );
    assert!(LogHistogram::new(1, 100).is_ok());
    assert!(LogHistogram::new(10, 100).is_ok());
}

#[test]
fn zero_max_is_rejected() {
    assert_eq!(LogHistogram::new(4, 0), Err(HistError::ZeroMax));
    assert_eq!(LogHistogram::new(0, 0), Err(HistError::BadPrecision));
}

#[test]
fn value_above_max_is_rejected_without_change() {
    let mut h = hist(4, 1000);
    h.record(1000).unwrap();
    let before = h.clone();
    let err = h.record(1001).unwrap_err();
    assert_eq!(
        err,
        HistError::ValueOutOfRange {
            value: 1001,
            max: 1000
        }
    );
    assert!(err.to_string().contains("1001"));
    assert!(h.record_n(u64::MAX, 3).is_err());
    assert_eq!(h, before);
}

#[test]
fn bad_quantiles_are_rejected() {
    let mut h = hist(4, 1000);
    h.record(5).unwrap();
    for q in [
        f64::NAN,
        -0.0001,
        1.0001,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -1.0,
    ] {
        assert_eq!(h.quantile(q), Err(HistError::BadQuantile), "q {q}");
    }
    // Bad q is reported before emptiness.
    assert_eq!(hist(4, 10).quantile(f64::NAN), Err(HistError::BadQuantile));
}

#[test]
fn errors_display_and_implement_error() {
    let errs = [
        HistError::BadPrecision,
        HistError::ZeroMax,
        HistError::ValueOutOfRange { value: 2, max: 1 },
        HistError::PrecisionMismatch,
        HistError::BadQuantile,
        HistError::Empty,
    ];
    for e in errs {
        let as_dyn: &dyn std::error::Error = &e;
        assert!(!as_dyn.to_string().is_empty());
    }
}

#[test]
fn deterministic_across_runs() {
    let build = || {
        let mut rng = Lcg(0xdead_beef);
        let mut h = hist(5, 1 << 40);
        for _ in 0..2000 {
            h.record(rng.next() % (1 << 40)).unwrap();
        }
        let buckets: Vec<_> = h.iter_nonzero().collect();
        (h.summary().unwrap(), buckets)
    };
    let (s1, b1) = build();
    let (s2, b2) = build();
    assert_eq!(s1, s2);
    assert_eq!(s1.mean.to_bits(), s2.mean.to_bits());
    assert_eq!(b1, b2);
}

#[test]
fn max_value_bucket_is_last_and_recordable() {
    for max in [1u64, 2, 63, 64, 1000, (1 << 33) + 5, u64::MAX] {
        let mut h = hist(3, max);
        assert_eq!(h.bucket_count(), h.bucket_index(max) + 1);
        h.record(max).unwrap();
        h.record(0).unwrap();
        assert_eq!(h.quantile(1.0).unwrap(), max);
        assert_eq!(h.quantile(0.0).unwrap(), 0);
    }
}

#[test]
fn quantile_one_is_exact_max_when_total_rounds_down_above_2_pow_53() {
    // total = 2^53 + 1, which `as f64` rounds down to 2^53.
    let mut h = hist(4, u64::MAX);
    h.record_n(10, 1 << 53).expect("in range");
    h.record(1_000_000).expect("in range");
    assert_eq!(h.total(), (1 << 53) + 1);
    assert_eq!(h.quantile(1.0).expect("non-empty"), 1_000_000);
}

#[test]
fn quantile_one_is_exact_max_near_u64_max_total() {
    // total = u64::MAX - 1025, which `as f64` rounds down by 1022, below the
    // rank of every one of the 1022 max outliers.
    let mut h = hist(4, u64::MAX);
    h.record_n(10, u64::MAX - 2047).expect("in range");
    h.record_n(1_000_000, 1022).expect("in range");
    assert_eq!(h.total(), u64::MAX - 1025);
    assert_eq!(h.quantile(1.0).expect("non-empty"), 1_000_000);
}
