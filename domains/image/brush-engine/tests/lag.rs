use brush_engine::lag::{
    LagError, LagRecorder, LagSample, LagStats, StageStats, percentile_nearest_rank,
};

#[test]
fn rejects_non_monotonic_timestamps() {
    // t1 < t0
    assert_eq!(
        LagSample::new(1_000, 999, 2_000),
        Err(LagError::RasterBeforeInput {
            t0_us: 1_000,
            t1_us: 999,
        })
    );
    // t2 < t1
    assert_eq!(
        LagSample::new(1_000, 1_500, 1_499),
        Err(LagError::PresentBeforeRaster {
            t1_us: 1_500,
            t2_us: 1_499,
        })
    );
    // Both t1 < t0 and t2 < t1 reports RasterBeforeInput first.
    assert_eq!(
        LagSample::new(500, 400, 300),
        Err(LagError::RasterBeforeInput {
            t0_us: 500,
            t1_us: 400,
        })
    );
    // Sub-microsecond inversion in nanoseconds is caught before truncation.
    assert_eq!(
        LagSample::from_nanos(1_500, 1_499, 2_000),
        Err(LagError::RasterBeforeInput { t0_us: 1, t1_us: 1 })
    );
    assert_eq!(
        LagSample::from_nanos(1_000, 2_500, 2_499),
        Err(LagError::PresentBeforeRaster { t1_us: 2, t2_us: 2 })
    );

    // Manually constructed invalid samples are rejected by LagStats::from_samples and LagRecorder.
    let bad_t1 = LagSample {
        t0_input_us: 200,
        t1_raster_us: 150,
        t2_present_us: 300,
    };
    let bad_t2 = LagSample {
        t0_input_us: 200,
        t1_raster_us: 250,
        t2_present_us: 249,
    };
    assert_eq!(
        bad_t1.input_to_raster_us(),
        Err(LagError::RasterBeforeInput {
            t0_us: 200,
            t1_us: 150,
        })
    );
    assert_eq!(
        bad_t2.end_to_end_us(),
        Err(LagError::PresentBeforeRaster {
            t1_us: 250,
            t2_us: 249,
        })
    );
    assert_eq!(
        LagStats::from_samples(&[LagSample::new(10, 20, 30).unwrap(), bad_t1]),
        Err(LagError::RasterBeforeInput {
            t0_us: 200,
            t1_us: 150,
        })
    );
    assert_eq!(
        LagStats::from_samples(&[LagSample::new(10, 20, 30).unwrap(), bad_t2]),
        Err(LagError::PresentBeforeRaster {
            t1_us: 250,
            t2_us: 249,
        })
    );

    let mut recorder = LagRecorder::new();
    recorder.record_monotonic(100, 120, 150).unwrap();
    assert_eq!(
        recorder.record_monotonic(99, 120, 150),
        Err(LagError::NonMonotonicInput {
            previous_t0_us: 100,
            t0_us: 99,
        })
    );
    assert_eq!(
        recorder.record(100, 90, 150),
        Err(LagError::RasterBeforeInput {
            t0_us: 100,
            t1_us: 90,
        })
    );
    assert_eq!(
        recorder.record_sample(bad_t2),
        Err(LagError::PresentBeforeRaster {
            t1_us: 250,
            t2_us: 249,
        })
    );
    // Failed records must not mutate the recorder.
    assert_eq!(recorder.len(), 1);
}

#[test]
fn rejects_empty_sample_sets() {
    assert_eq!(LagStats::from_samples(&[]), Err(LagError::EmptySamples));
    assert_eq!(
        StageStats::from_durations_us(&[]),
        Err(LagError::EmptySamples)
    );
    assert_eq!(LagRecorder::new().stats(), Err(LagError::EmptySamples));
    assert_eq!(percentile_nearest_rank(&[], 50), None);
}

#[test]
fn exact_percentiles_and_summary_math_on_known_samples() {
    // Build 100 samples in non-sorted order:
    //   input_to_raster  = k      (1..=100)
    //   raster_to_present = 10*k  (10..=1000)
    //   end_to_end        = 11*k  (11..=1100)
    let mut recorder = LagRecorder::with_capacity(100);
    for step in 0..100u64 {
        // Deterministic permutation covering 1..=100 bijectively (gcd(37, 100) == 1).
        let k = ((step * 37) % 100) + 1;
        let t0 = 10_000 + step * 500;
        let t1 = t0 + k;
        let t2 = t1 + 10 * k;
        recorder.record_monotonic(t0, t1, t2).unwrap();
    }

    let stats = recorder.stats().unwrap();
    assert_eq!(stats.count, 100);

    assert_eq!(stats.input_to_raster.count, 100);
    assert_eq!(stats.input_to_raster.min_us, 1);
    assert_eq!(stats.input_to_raster.p50_us, 50);
    assert_eq!(stats.input_to_raster.p95_us, 95);
    assert_eq!(stats.input_to_raster.p99_us, 99);
    assert_eq!(stats.input_to_raster.max_us, 100);
    assert!((stats.input_to_raster.mean_us - 50.5).abs() < 1e-12);

    assert_eq!(stats.raster_to_present.count, 100);
    assert_eq!(stats.raster_to_present.min_us, 10);
    assert_eq!(stats.raster_to_present.p50_us, 500);
    assert_eq!(stats.raster_to_present.p95_us, 950);
    assert_eq!(stats.raster_to_present.p99_us, 990);
    assert_eq!(stats.raster_to_present.max_us, 1000);
    assert!((stats.raster_to_present.mean_us - 505.0).abs() < 1e-12);

    assert_eq!(stats.end_to_end.count, 100);
    assert_eq!(stats.end_to_end.min_us, 11);
    assert_eq!(stats.end_to_end.p50_us, 550);
    assert_eq!(stats.end_to_end.p95_us, 1045);
    assert_eq!(stats.end_to_end.p99_us, 1089);
    assert_eq!(stats.end_to_end.max_us, 1100);
    assert!((stats.end_to_end.mean_us - 555.5).abs() < 1e-12);

    // Check small sample sizes (n = 20): p50 -> 10th, p95 -> 19th, p99 -> 20th.
    let twenty: Vec<u64> = (1..=20).collect();
    let s20 = StageStats::from_durations_us(&twenty).unwrap();
    assert_eq!(s20.min_us, 1);
    assert_eq!(s20.p50_us, 10);
    assert_eq!(s20.p95_us, 19);
    assert_eq!(s20.p99_us, 20);
    assert_eq!(s20.max_us, 20);
    assert!((s20.mean_us - 10.5).abs() < 1e-12);
}

#[test]
fn handles_zero_lag_single_sample_and_u64_max_boundary() {
    // Zero-lag single sample (t0 == t1 == t2) is valid monotonic.
    let zero = LagSample::new(42, 42, 42).unwrap();
    assert_eq!(zero.input_to_raster_us().unwrap(), 0);
    assert_eq!(zero.raster_to_present_us().unwrap(), 0);
    assert_eq!(zero.end_to_end_us().unwrap(), 0);
    let stats = LagStats::from_samples(&[zero]).unwrap();
    assert_eq!(stats.count, 1);
    assert_eq!(stats.end_to_end.min_us, 0);
    assert_eq!(stats.end_to_end.p50_us, 0);
    assert_eq!(stats.end_to_end.p95_us, 0);
    assert_eq!(stats.end_to_end.p99_us, 0);
    assert_eq!(stats.end_to_end.max_us, 0);
    assert_eq!(stats.end_to_end.mean_us, 0.0);

    // Large timestamps near u64::MAX must not overflow mean or duration math.
    let large_samples = [
        LagSample::new(0, u64::MAX - 10, u64::MAX).unwrap(),
        LagSample::new(0, u64::MAX - 10, u64::MAX).unwrap(),
    ];
    let large_stats = LagStats::from_samples(&large_samples).unwrap();
    assert_eq!(large_stats.input_to_raster.max_us, u64::MAX - 10);
    assert_eq!(large_stats.raster_to_present.max_us, 10);
    assert_eq!(large_stats.end_to_end.max_us, u64::MAX);
    assert!(large_stats.end_to_end.mean_us.is_finite());
}
