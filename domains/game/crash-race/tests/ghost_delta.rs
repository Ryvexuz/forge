//! Integration tests for `crash_race::ghost_delta`.

use crash_race::ghost_delta::{
    GhostError, GhostLap, GhostSample, MAX_DELTA_TRACE_POINTS, delta_trace,
};

fn sample(distance_m: f64, time_s: f64) -> GhostSample {
    GhostSample { distance_m, time_s }
}

fn assert_close(actual: f64, expected: f64, eps: f64) {
    assert!(
        (actual - expected).abs() <= eps,
        "expected {expected} ± {eps}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

#[test]
fn two_sample_linear_ghost_interpolation() {
    let lap = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    assert_close(lap.time_at(25.0).unwrap(), 2.5, 1e-12);
    assert_close(lap.time_at(75.0).unwrap(), 7.5, 1e-12);
    assert_close(lap.time_at(12.5).unwrap(), 1.25, 1e-12);
}

#[test]
fn exact_sample_hit() {
    let lap = GhostLap::new(vec![
        sample(0.0, 0.0),
        sample(50.0, 3.2),
        sample(120.0, 9.75),
        sample(200.0, 14.0),
    ])
    .unwrap();
    assert_eq!(lap.time_at(0.0).unwrap().to_bits(), 0.0f64.to_bits());
    assert_eq!(lap.time_at(50.0).unwrap().to_bits(), 3.2f64.to_bits());
    assert_eq!(lap.time_at(120.0).unwrap().to_bits(), 9.75f64.to_bits());
    assert_eq!(lap.time_at(200.0).unwrap().to_bits(), 14.0f64.to_bits());
}

#[test]
fn midpoint_interpolation() {
    let lap = GhostLap::new(vec![
        sample(0.0, 1.0),
        sample(100.0, 5.0),
        sample(300.0, 17.0),
    ])
    .unwrap();
    assert_close(lap.time_at(50.0).unwrap(), 3.0, 1e-12);
    assert_close(lap.time_at(200.0).unwrap(), 11.0, 1e-12);
}

#[test]
fn delta_zero_against_itself() {
    let lap = GhostLap::new(vec![
        sample(0.0, 0.0),
        sample(40.0, 2.5),
        sample(100.0, 8.0),
    ])
    .unwrap();
    for d in [0.0, 20.0, 40.0, 70.0, 100.0] {
        let t = lap.time_at(d).unwrap();
        assert_close(lap.delta(d, t).unwrap(), 0.0, 1e-12);
    }
    let trace = delta_trace(&lap, &lap, 25.0).unwrap();
    assert!(trace.iter().all(|&(_, dt)| dt == 0.0));
}

#[test]
fn constant_offset_lap_gives_constant_delta() {
    let offset = 1.5;
    let ghost = GhostLap::new(vec![
        sample(0.0, 0.0),
        sample(50.0, 4.0),
        sample(100.0, 9.0),
        sample(200.0, 16.0),
    ])
    .unwrap();
    let current = GhostLap::new(vec![
        sample(0.0, offset),
        sample(50.0, 4.0 + offset),
        sample(100.0, 9.0 + offset),
        sample(200.0, 16.0 + offset),
    ])
    .unwrap();

    for d in [0.0, 25.0, 50.0, 75.0, 150.0, 200.0] {
        assert_close(
            ghost.delta(d, current.time_at(d).unwrap()).unwrap(),
            offset,
            1e-12,
        );
    }
    let trace = delta_trace(&ghost, &current, 30.0).unwrap();
    assert!(trace.iter().all(|&(_, dt)| (dt - offset).abs() <= 1e-12));
}

#[test]
fn faster_current_lap_gives_negative_delta() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    let d = ghost.delta(50.0, 4.25).unwrap();
    assert!(d < 0.0);
    assert_close(d, -0.75, 1e-12);
}

#[test]
fn lap_length_and_lap_time() {
    let lap = GhostLap::new(vec![
        sample(25.0, 1.5),
        sample(100.0, 6.0),
        sample(275.0, 19.25),
    ])
    .unwrap();
    assert_close(lap.lap_length(), 250.0, 1e-12);
    assert_close(lap.lap_time(), 17.75, 1e-12);
    assert_eq!(lap.samples().len(), 3);
}

#[test]
fn best_of_picks_minimum() {
    let l0 = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 12.0)]).unwrap();
    let l1 = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 9.5)]).unwrap();
    let l2 = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.2)]).unwrap();
    assert_eq!(GhostLap::best_of(&[l0, l1, l2]), Some(1));
}

#[test]
fn best_of_tie_goes_to_lowest_index() {
    let l0 = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 11.0)]).unwrap();
    let l1 = GhostLap::new(vec![sample(0.0, 1.0), sample(100.0, 10.5)]).unwrap();
    let l2 = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 9.5)]).unwrap();
    let l3 = GhostLap::new(vec![sample(0.0, 5.0), sample(100.0, 14.5)]).unwrap();
    assert_eq!(GhostLap::best_of(&[l0, l1, l2, l3]), Some(1));
}

#[test]
fn best_of_empty_returns_none() {
    assert_eq!(GhostLap::best_of(&[]), None);
}

#[test]
fn delta_trace_length_and_final_point() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    let current = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 12.0)]).unwrap();

    // Non-dividing step: 0, 30, 60, 90, 100 -> 5 points.
    let trace = delta_trace(&ghost, &current, 30.0).unwrap();
    assert_eq!(trace.len(), 5);
    assert_close(trace[0].0, 0.0, 1e-12);
    assert_close(trace[1].0, 30.0, 1e-12);
    assert_close(trace[2].0, 60.0, 1e-12);
    assert_close(trace[3].0, 90.0, 1e-12);
    assert_eq!(trace[4].0.to_bits(), 100.0f64.to_bits());
    assert_close(trace[4].1, 2.0, 1e-12);

    // Exact divisor step: 0, 25, 50, 75, 100 -> 5 points (no duplicate end).
    let exact = delta_trace(&ghost, &current, 25.0).unwrap();
    assert_eq!(exact.len(), 5);
    assert_eq!(exact.last().unwrap().0.to_bits(), 100.0f64.to_bits());
    assert_close(exact.last().unwrap().1, 2.0, 1e-12);
}

#[test]
fn delta_trace_step_larger_than_overlap_gives_endpoints_only() {
    let ghost = GhostLap::new(vec![sample(10.0, 1.0), sample(60.0, 6.0)]).unwrap();
    let current = GhostLap::new(vec![sample(10.0, 1.0), sample(60.0, 8.5)]).unwrap();

    let trace = delta_trace(&ghost, &current, 500.0).unwrap();
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[0].0.to_bits(), 10.0f64.to_bits());
    assert_close(trace[0].1, 0.0, 1e-12);
    assert_eq!(trace[1].0.to_bits(), 60.0f64.to_bits());
    assert_close(trace[1].1, 2.5, 1e-12);
}

#[test]
fn too_few_samples_rejected() {
    assert_eq!(
        GhostLap::new(vec![]),
        Err(GhostError::TooFewSamples { got: 0 })
    );
    assert_eq!(
        GhostLap::new(vec![sample(0.0, 0.0)]),
        Err(GhostError::TooFewSamples { got: 1 })
    );
}

#[test]
fn nan_distance_index_reported() {
    assert_eq!(
        GhostLap::new(vec![sample(f64::NAN, 0.0), sample(10.0, 1.0)]),
        Err(GhostError::NonFinite { index: 0 })
    );
    assert_eq!(
        GhostLap::new(vec![
            sample(0.0, 0.0),
            sample(5.0, 0.5),
            sample(f64::NAN, 1.0),
        ]),
        Err(GhostError::NonFinite { index: 2 })
    );
}

#[test]
fn inf_time_rejected() {
    assert_eq!(
        GhostLap::new(vec![sample(0.0, 0.0), sample(10.0, f64::INFINITY)]),
        Err(GhostError::NonFinite { index: 1 })
    );
    assert_eq!(
        GhostLap::new(vec![sample(0.0, f64::NEG_INFINITY), sample(10.0, 1.0)]),
        Err(GhostError::NonFinite { index: 0 })
    );
    assert_eq!(
        GhostLap::new(vec![sample(0.0, 0.0), sample(10.0, f64::NAN)]),
        Err(GhostError::NonFinite { index: 1 })
    );
}

#[test]
fn duplicate_distance_rejected() {
    assert_eq!(
        GhostLap::new(vec![sample(0.0, 0.0), sample(10.0, 1.0), sample(10.0, 2.0),]),
        Err(GhostError::NonMonotonicDistance { index: 2 })
    );
    assert_eq!(
        GhostLap::new(vec![sample(0.0, 0.0), sample(10.0, 1.0), sample(9.0, 2.0)]),
        Err(GhostError::NonMonotonicDistance { index: 2 })
    );
}

#[test]
fn time_going_backwards_rejected() {
    assert_eq!(
        GhostLap::new(vec![
            sample(0.0, 0.0),
            sample(10.0, 5.0),
            sample(20.0, 4.999),
        ]),
        Err(GhostError::NonMonotonicTime { index: 2 })
    );
}

#[test]
fn negative_start_rejected() {
    assert_eq!(
        GhostLap::new(vec![sample(-0.1, 0.0), sample(10.0, 1.0)]),
        Err(GhostError::NegativeStart)
    );
    assert_eq!(
        GhostLap::new(vec![sample(0.0, -0.01), sample(10.0, 1.0)]),
        Err(GhostError::NegativeStart)
    );
}

#[test]
fn out_of_range_below_and_above() {
    let lap = GhostLap::new(vec![sample(10.0, 1.0), sample(110.0, 11.0)]).unwrap();
    assert_eq!(
        lap.time_at(9.99),
        Err(GhostError::OutOfRange {
            distance: 9.99,
            max: 110.0
        })
    );
    assert_eq!(
        lap.time_at(110.01),
        Err(GhostError::OutOfRange {
            distance: 110.01,
            max: 110.0
        })
    );
    assert!(matches!(
        lap.time_at(f64::NAN),
        Err(GhostError::OutOfRange { max, .. }) if max == 110.0
    ));
    assert_eq!(
        lap.time_at(f64::INFINITY),
        Err(GhostError::OutOfRange {
            distance: f64::INFINITY,
            max: 110.0
        })
    );
}

#[test]
fn step_zero_and_nan_rejected() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    let current = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 11.0)]).unwrap();

    assert!(matches!(
        delta_trace(&ghost, &current, 0.0),
        Err(GhostError::OutOfRange { .. })
    ));
    assert!(matches!(
        delta_trace(&ghost, &current, -5.0),
        Err(GhostError::OutOfRange { .. })
    ));
    assert!(matches!(
        delta_trace(&ghost, &current, f64::NAN),
        Err(GhostError::NonFinite { .. })
    ));
    assert!(matches!(
        delta_trace(&ghost, &current, f64::INFINITY),
        Err(GhostError::NonFinite { .. })
    ));
}

#[test]
fn stationary_pit_stop_segment_handled() {
    // Car creeps 0.01 m over 20 s in the pit box while distance strictly increases.
    let pit_lap = GhostLap::new(vec![
        sample(0.0, 0.0),
        sample(100.0, 5.0),
        sample(100.01, 25.0),
        sample(200.0, 30.0),
    ])
    .unwrap();
    let clean_lap = GhostLap::new(vec![sample(0.0, 0.0), sample(200.0, 10.0)]).unwrap();

    // (100.01 - 100.0) loses ~13 bits of mantissa in binary64, giving ~1.4e-11 error over 20 s.
    assert_close(pit_lap.time_at(100.005).unwrap(), 15.0, 1e-10);
    assert_close(
        clean_lap
            .delta(100.01, pit_lap.time_at(100.01).unwrap())
            .unwrap(),
        25.0 - 5.0005,
        1e-12,
    );

    // Equal timestamps across strictly increasing distance are also accepted.
    let flat_time = GhostLap::new(vec![
        sample(0.0, 1.0),
        sample(50.0, 1.0),
        sample(100.0, 2.0),
    ])
    .unwrap();
    assert_close(flat_time.time_at(25.0).unwrap(), 1.0, 1e-12);
}

#[test]
fn determinism() {
    let ghost = GhostLap::new(vec![
        sample(0.0, 0.0),
        sample(33.3, 2.7),
        sample(100.0, 7.9),
        sample(175.5, 13.1),
        sample(250.0, 19.4),
    ])
    .unwrap();
    let current = GhostLap::new(vec![
        sample(12.5, 1.1),
        sample(66.6, 5.2),
        sample(150.0, 11.4),
        sample(240.0, 18.8),
    ])
    .unwrap();

    let first = delta_trace(&ghost, &current, 0.3).unwrap();
    let second = delta_trace(&ghost, &current, 0.3).unwrap();
    assert_eq!(first.len(), second.len());
    for (a, b) in first.iter().zip(second.iter()) {
        assert_eq!(a.0.to_bits(), b.0.to_bits());
        assert_eq!(a.1.to_bits(), b.1.to_bits());
    }
    // Check integer step counter formula matches exactly (no accumulation drift).
    for (k, &(d, _)) in first.iter().take(first.len() - 1).enumerate() {
        let expected_d = 12.5 + (k as f64) * 0.3;
        assert_eq!(d.to_bits(), expected_d.to_bits());
    }
}

#[test]
fn delta_trace_partial_overlap() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    let current = GhostLap::new(vec![sample(20.0, 3.0), sample(80.0, 9.0)]).unwrap();

    let trace = delta_trace(&ghost, &current, 20.0).unwrap();
    assert_eq!(trace.len(), 4);
    assert_close(trace[0].0, 20.0, 1e-12);
    assert_close(trace[0].1, 1.0, 1e-12);
    assert_close(trace[3].0, 80.0, 1e-12);
    assert_close(trace[3].1, 1.0, 1e-12);
}

#[test]
fn delta_trace_disjoint_laps_rejected() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(50.0, 5.0)]).unwrap();
    let current = GhostLap::new(vec![sample(60.0, 6.0), sample(100.0, 10.0)]).unwrap();
    assert_eq!(
        delta_trace(&ghost, &current, 10.0),
        Err(GhostError::OutOfRange {
            distance: 60.0,
            max: 50.0
        })
    );
}

#[test]
fn delta_trace_single_point_overlap() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(50.0, 5.0)]).unwrap();
    let current = GhostLap::new(vec![sample(50.0, 6.5), sample(100.0, 11.5)]).unwrap();
    let trace = delta_trace(&ghost, &current, 10.0).unwrap();
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].0.to_bits(), 50.0f64.to_bits());
    assert_close(trace[0].1, 1.5, 1e-12);
}

#[test]
fn delta_rejects_non_finite_current_time() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    assert_eq!(
        ghost.delta(50.0, f64::NAN),
        Err(GhostError::NonFinite { index: 0 })
    );
    assert_eq!(
        ghost.delta(50.0, f64::INFINITY),
        Err(GhostError::NonFinite { index: 0 })
    );
}

#[test]
fn delta_trace_rejects_non_advancing_step() {
    // Ratio is finite (~1e302) so the old is_finite() guard let this through.
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 10.0)]).unwrap();
    let current = GhostLap::new(vec![sample(0.0, 0.0), sample(100.0, 11.0)]).unwrap();
    assert_eq!(
        delta_trace(&ghost, &current, 1e-300),
        Err(GhostError::OutOfRange {
            distance: 1e-300,
            max: 100.0,
        })
    );

    // Non-zero start where start + step_m == start directly.
    let offset_ghost = GhostLap::new(vec![sample(100.0, 10.0), sample(200.0, 20.0)]).unwrap();
    let offset_current = GhostLap::new(vec![sample(100.0, 10.0), sample(200.0, 21.0)]).unwrap();
    assert_eq!(
        delta_trace(&offset_ghost, &offset_current, 1e-300),
        Err(GhostError::OutOfRange {
            distance: 1e-300,
            max: 100.0,
        })
    );

    // Step count (100) is well under the point cap, but f64 precision at 1e16
    // means start + step_m == start.
    let far_start = 1e16;
    let far_end = far_start + 100.0;
    let far_ghost = GhostLap::new(vec![sample(far_start, 0.0), sample(far_end, 10.0)]).unwrap();
    let far_current = GhostLap::new(vec![sample(far_start, 0.0), sample(far_end, 11.0)]).unwrap();
    assert_eq!(
        delta_trace(&far_ghost, &far_current, 1.0),
        Err(GhostError::OutOfRange {
            distance: 1.0,
            max: far_end - far_start,
        })
    );
}

#[test]
fn delta_trace_rejects_too_fine_step() {
    let ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(1e6, 1000.0)]).unwrap();
    let current = GhostLap::new(vec![sample(0.0, 0.0), sample(1e6, 1001.0)]).unwrap();
    assert_eq!(
        delta_trace(&ghost, &current, 1e-9),
        Err(GhostError::OutOfRange {
            distance: 1e-9,
            max: 1e6,
        })
    );

    // Verify the exact MAX_DELTA_TRACE_POINTS boundary.
    let over_span = (MAX_DELTA_TRACE_POINTS - 1) as f64;
    let over_ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(over_span, 10.0)]).unwrap();
    let over_current = GhostLap::new(vec![sample(0.0, 0.0), sample(over_span, 11.0)]).unwrap();
    assert_eq!(
        delta_trace(&over_ghost, &over_current, 1.0),
        Err(GhostError::OutOfRange {
            distance: 1.0,
            max: over_span,
        })
    );

    let ok_span = (MAX_DELTA_TRACE_POINTS - 2) as f64;
    let ok_ghost = GhostLap::new(vec![sample(0.0, 0.0), sample(ok_span, 10.0)]).unwrap();
    let ok_current = GhostLap::new(vec![sample(0.0, 0.0), sample(ok_span, 11.0)]).unwrap();
    let trace = delta_trace(&ok_ghost, &ok_current, 1.0).unwrap();
    assert_eq!(trace.len(), MAX_DELTA_TRACE_POINTS - 1);
    assert_eq!(trace.last().unwrap().0.to_bits(), ok_span.to_bits());
}

#[test]
fn error_display_messages() {
    let errors = [
        GhostError::TooFewSamples { got: 1 },
        GhostError::NonFinite { index: 2 },
        GhostError::NonMonotonicDistance { index: 3 },
        GhostError::NonMonotonicTime { index: 4 },
        GhostError::NegativeStart,
        GhostError::OutOfRange {
            distance: 150.0,
            max: 100.0,
        },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
    }
}
