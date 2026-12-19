use crash_race::sectors::{Ghost, SectorError, SectorMap, SectorTimer, arc_position};
use crash_race::track::Track;

fn file(lines: &[&str]) -> String {
    lines.join("\n") + "\n"
}

/// 100 m x 100 m square track (400 m perimeter), start at (0, 0), checkpoint at (100, 100).
fn square_track() -> Track {
    Track::parse(&file(&[
        "track 1",
        "width 10",
        "start 0",
        "grid 5",
        "checkpoint 2",
        "point 0 0",
        "point 100 0",
        "point 100 100",
        "point 0 100",
    ]))
    .unwrap()
}

/// 200 m x 100 m rectangle (600 m perimeter) with start at index 1 ((200, 0))
/// and cyclic checkpoints at indices 2, 3, 0.
fn offset_start_rect() -> Track {
    Track::parse(&file(&[
        "track 1",
        "width 12",
        "start 1",
        "grid 10",
        "checkpoint 2",
        "checkpoint 3",
        "checkpoint 0",
        "point 0 0",
        "point 200 0",
        "point 200 100",
        "point 0 100",
    ]))
    .unwrap()
}

// ---------------------------------------------------------------- SectorMap

#[test]
fn equal_split_lengths_sum_to_lap_length() {
    let t = square_track();
    for sectors in [1, 2, 3, 4, 7, 13] {
        let map = SectorMap::from_track(&t, sectors).unwrap();
        assert_eq!(map.sector_count(), sectors);
        assert_eq!(map.boundaries_m.len(), sectors);
        assert!((map.lap_length_m - t.centre_length()).abs() < 1e-9);
        assert_eq!(map.boundaries_m.last().copied(), Some(map.lap_length_m));

        let expected_len = map.lap_length_m / (sectors as f64);
        let mut sum = 0.0;
        let mut prev = 0.0;
        for i in 0..sectors {
            let b = map.boundaries_m[i];
            assert!(b > prev, "boundary {i} must be strictly increasing");
            let seg = map.sector_length(i).unwrap();
            assert!((seg - expected_len).abs() < 1e-9, "sector {i} len {seg}");
            sum += seg;
            prev = b;
        }
        assert!((sum - map.lap_length_m).abs() < 1e-9);
        assert_eq!(map.sector_length(sectors), None);
    }
}

#[test]
fn from_track_single_sector_has_full_lap_boundary() {
    let t = square_track();
    let map = SectorMap::from_track(&t, 1).unwrap();
    assert_eq!(map.boundaries_m, vec![400.0]);
    assert_eq!(map.lap_length_m, 400.0);
    assert_eq!(map.sector_length(0), Some(400.0));
}

#[test]
fn from_track_zero_sectors_returns_error() {
    let t = square_track();
    assert_eq!(SectorMap::from_track(&t, 0), Err(SectorError::ZeroSectors));
}

#[test]
fn from_track_with_offset_start_uses_full_loop_length() {
    let t = offset_start_rect();
    let map = SectorMap::from_track(&t, 3).unwrap();
    assert_eq!(map.lap_length_m, 600.0);
    assert_eq!(map.boundaries_m, vec![200.0, 400.0, 600.0]);
}

#[test]
fn from_checkpoints_square_track() {
    let t = square_track();
    let map = SectorMap::from_checkpoints(&t).unwrap();
    assert_eq!(map.lap_length_m, 400.0);
    assert_eq!(map.boundaries_m, vec![200.0, 400.0]);
}

#[test]
fn from_checkpoints_respects_cyclic_order_from_start() {
    let t = offset_start_rect();
    // From start index 1 (200, 0):
    //   cp 2 (200, 100) is 100 m
    //   cp 3 (0, 100)   is 300 m
    //   cp 0 (0, 0)     is 400 m
    //   finish (200, 0) is 600 m
    let map = SectorMap::from_checkpoints(&t).unwrap();
    assert_eq!(map.lap_length_m, 600.0);
    assert_eq!(map.boundaries_m, vec![100.0, 300.0, 400.0, 600.0]);
}

#[test]
fn from_checkpoints_rejects_empty_and_invalid_checkpoints() {
    let mut empty = square_track();
    empty.checkpoints.clear();
    assert_eq!(
        SectorMap::from_checkpoints(&empty),
        Err(SectorError::ZeroSectors)
    );

    let mut out_of_order = square_track();
    out_of_order.checkpoints = vec![3, 1];
    assert_eq!(
        SectorMap::from_checkpoints(&out_of_order),
        Err(SectorError::OutOfOrder)
    );

    let mut out_of_range = square_track();
    out_of_range.checkpoints = vec![99];
    assert_eq!(
        SectorMap::from_checkpoints(&out_of_range),
        Err(SectorError::OutOfOrder)
    );

    let mut is_start = square_track();
    is_start.checkpoints = vec![0];
    assert_eq!(
        SectorMap::from_checkpoints(&is_start),
        Err(SectorError::OutOfOrder)
    );
}

#[test]
fn rejects_non_finite_and_degenerate_tracks() {
    let mut nan_track = square_track();
    nan_track.points[1][0] = f64::NAN;
    assert_eq!(
        SectorMap::from_track(&nan_track, 2),
        Err(SectorError::NonFinite)
    );
    assert_eq!(
        arc_position(&nan_track, [0.0, 0.0]),
        Err(SectorError::NonFinite)
    );

    let mut inf_track = square_track();
    inf_track.points[2][1] = f64::INFINITY;
    assert_eq!(
        SectorMap::from_track(&inf_track, 2),
        Err(SectorError::NonFinite)
    );

    let mut collapsed = square_track();
    collapsed.points = vec![[1.0, 1.0], [1.0, 1.0], [1.0, 1.0]];
    assert_eq!(
        SectorMap::from_track(&collapsed, 2),
        Err(SectorError::NonFinite)
    );

    let mut too_short = square_track();
    too_short.points = vec![[0.0, 0.0]];
    assert_eq!(
        SectorMap::from_track(&too_short, 2),
        Err(SectorError::ZeroSectors)
    );
}

// ---------------------------------------------------------------- arc_position

#[test]
fn arc_position_projects_onto_square_track() {
    let t = square_track();
    let cases = [
        ([0.0, 0.0], 0.0),
        ([50.0, 0.0], 50.0),
        ([50.0, 4.0], 50.0),
        ([50.0, -4.0], 50.0),
        ([100.0, 0.0], 100.0),
        ([100.0, 25.0], 125.0),
        ([108.0, 25.0], 125.0),
        ([100.0, 100.0], 200.0),
        ([30.0, 100.0], 270.0),
        ([0.0, 100.0], 300.0),
        ([0.0, 40.0], 360.0),
        ([-6.0, 40.0], 360.0),
    ];
    for (pos, want) in cases {
        let got = arc_position(&t, pos).unwrap();
        assert!((got - want).abs() < 1e-9, "pos {pos:?}: {got} vs {want}");
    }
}

#[test]
fn arc_position_clamps_to_outer_corner() {
    let t = square_track();
    // Past the corner (100, 0) in both +x and -z: nearest point is corner (100, 0) -> 100 m.
    let got = arc_position(&t, [120.0, -20.0]).unwrap();
    assert!((got - 100.0).abs() < 1e-9, "{got}");
}

#[test]
fn arc_position_respects_offset_start() {
    let t = offset_start_rect();
    assert!((arc_position(&t, [200.0, 0.0]).unwrap() - 0.0).abs() < 1e-9);
    assert!((arc_position(&t, [200.0, 50.0]).unwrap() - 50.0).abs() < 1e-9);
    assert!((arc_position(&t, [100.0, 100.0]).unwrap() - 200.0).abs() < 1e-9);
    assert!((arc_position(&t, [0.0, 50.0]).unwrap() - 350.0).abs() < 1e-9);
    assert!((arc_position(&t, [100.0, 0.0]).unwrap() - 500.0).abs() < 1e-9);
}

#[test]
fn arc_position_rejects_non_finite_position() {
    let t = square_track();
    assert_eq!(
        arc_position(&t, [f64::NAN, 0.0]),
        Err(SectorError::NonFinite)
    );
    assert_eq!(
        arc_position(&t, [0.0, f64::INFINITY]),
        Err(SectorError::NonFinite)
    );
    assert_eq!(
        arc_position(&t, [f64::NEG_INFINITY, 10.0]),
        Err(SectorError::NonFinite)
    );
}

// ---------------------------------------------------------------- SectorTimer

#[test]
fn sector_timer_emits_splits_in_order() {
    let map = SectorMap::from_track(&square_track(), 4).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(0.0, 0), Ok(None));
    assert_eq!(timer.update(50.0, 2_500), Ok(None));
    assert_eq!(timer.update(100.0, 5_000), Ok(Some((0, 5_000))));
    assert_eq!(timer.update(150.0, 8_000), Ok(None));
    assert_eq!(timer.update(200.0, 11_000), Ok(Some((1, 6_000))));
    assert_eq!(timer.update(300.0, 16_500), Ok(Some((2, 5_500))));
    assert_eq!(timer.update(400.0, 21_250), Ok(Some((3, 4_750))));

    assert_eq!(timer.splits(), &[5_000, 6_000, 5_500, 4_750]);
    assert_eq!(timer.splits().iter().sum::<u64>(), 21_250);
}

#[test]
fn sector_timer_completes_final_sector_on_wraparound() {
    let map = SectorMap::from_track(&square_track(), 4).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(0.0, 0), Ok(None));
    assert_eq!(timer.update(100.0, 5_000), Ok(Some((0, 5_000))));
    assert_eq!(timer.update(200.0, 10_000), Ok(Some((1, 5_000))));
    assert_eq!(timer.update(300.0, 15_000), Ok(Some((2, 5_000))));
    assert_eq!(timer.update(395.0, 19_750), Ok(None));
    assert_eq!(timer.update(5.0, 20_250), Ok(Some((3, 5_250))));
    assert_eq!(timer.splits(), &[5_000, 5_000, 5_000, 5_250]);
}

#[test]
fn sector_timer_returns_none_after_all_sectors_complete() {
    let map = SectorMap::from_track(&square_track(), 2).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(200.0, 10_000), Ok(Some((0, 10_000))));
    assert_eq!(timer.update(400.0, 20_000), Ok(Some((1, 10_000))));
    assert_eq!(timer.update(410.0, 21_000), Ok(None));
    assert_eq!(timer.update(10.0, 22_000), Ok(None));
    assert_eq!(timer.splits(), &[10_000, 10_000]);
}

#[test]
fn sector_timer_rejects_time_going_backwards() {
    let map = SectorMap::from_track(&square_track(), 4).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(50.0, 2_500), Ok(None));
    assert_eq!(timer.update(100.0, 2_499), Err(SectorError::OutOfOrder));
    assert!(timer.splits().is_empty());

    // State was preserved, so a subsequent valid update still emits sector 0.
    assert_eq!(timer.update(100.0, 5_000), Ok(Some((0, 5_000))));
}

#[test]
fn sector_timer_rejects_non_finite_and_negative_arc() {
    let map = SectorMap::from_track(&square_track(), 4).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(f64::NAN, 100), Err(SectorError::NonFinite));
    assert_eq!(
        timer.update(f64::INFINITY, 100),
        Err(SectorError::NonFinite)
    );
    assert_eq!(timer.update(-1.0, 100), Err(SectorError::OutOfOrder));
    assert!(timer.splits().is_empty());
    assert_eq!(timer.update(100.0, 5_000), Ok(Some((0, 5_000))));
}

#[test]
fn sector_timer_handles_nonzero_start_time_and_mid_sector_jitter() {
    let map = SectorMap::from_track(&square_track(), 2).unwrap();
    let mut timer = SectorTimer::new(map);

    assert_eq!(timer.update(0.0, 10_000), Ok(None));
    assert_eq!(timer.update(120.0, 14_000), Ok(None));
    assert_eq!(timer.update(110.0, 14_500), Ok(None));
    assert_eq!(timer.update(200.0, 18_000), Ok(Some((0, 8_000))));
    assert_eq!(timer.update(400.0, 25_000), Ok(Some((1, 7_000))));
}

// ---------------------------------------------------------------- Ghost

#[test]
fn ghost_delta_is_zero_for_identical_run() {
    let mut ghost = Ghost::new();
    ghost.record(0.0, 0).unwrap();
    ghost.record(100.0, 5_000).unwrap();
    ghost.record(200.0, 10_000).unwrap();
    ghost.record(400.0, 20_000).unwrap();

    assert_eq!(ghost.delta_ms(0.0, 0), Ok(0));
    assert_eq!(ghost.delta_ms(50.0, 2_500), Ok(0));
    assert_eq!(ghost.delta_ms(100.0, 5_000), Ok(0));
    assert_eq!(ghost.delta_ms(150.0, 7_500), Ok(0));
    assert_eq!(ghost.delta_ms(300.0, 15_000), Ok(0));
    assert_eq!(ghost.delta_ms(400.0, 20_000), Ok(0));
}

#[test]
fn ghost_delta_positive_when_slower_negative_when_faster() {
    let mut ghost = Ghost::new();
    ghost.record(0.0, 0).unwrap();
    ghost.record(100.0, 4_000).unwrap();
    ghost.record(200.0, 10_000).unwrap();

    // Ghost at 100 m is 4_000 ms.
    assert_eq!(ghost.delta_ms(100.0, 4_350), Ok(350));
    assert_eq!(ghost.delta_ms(100.0, 3_600), Ok(-400));

    // Ghost at 125 m is 4_000 + 0.25 * 6_000 = 5_500 ms.
    assert_eq!(ghost.delta_ms(125.0, 5_500), Ok(0));
    assert_eq!(ghost.delta_ms(125.0, 6_000), Ok(500));
    assert_eq!(ghost.delta_ms(125.0, 5_200), Ok(-300));
}

#[test]
fn ghost_delta_interpolates_and_clamps_bounds() {
    let mut ghost = Ghost::new();
    ghost.record(10.0, 1_000).unwrap();
    ghost.record(110.0, 3_000).unwrap();

    // Below first sample clamps to 1_000 ms.
    assert_eq!(ghost.delta_ms(0.0, 1_200), Ok(200));
    // Above last sample clamps to 3_000 ms.
    assert_eq!(ghost.delta_ms(200.0, 2_750), Ok(-250));
    // 30% between 10 and 110 -> arc 40.0, ghost time 1_600 ms.
    assert_eq!(ghost.delta_ms(40.0, 1_600), Ok(0));

    let mut single = Ghost::new();
    single.record(50.0, 2_000).unwrap();
    assert_eq!(single.delta_ms(0.0, 2_100), Ok(100));
    assert_eq!(single.delta_ms(50.0, 2_000), Ok(0));
    assert_eq!(single.delta_ms(100.0, 1_900), Ok(-100));
}

#[test]
fn ghost_rejects_empty_and_non_finite_queries() {
    let ghost = Ghost::new();
    assert_eq!(ghost.delta_ms(0.0, 0), Err(SectorError::EmptyGhost));
    assert_eq!(ghost.delta_ms(f64::NAN, 0), Err(SectorError::NonFinite));
    assert_eq!(
        ghost.delta_ms(f64::NEG_INFINITY, 0),
        Err(SectorError::NonFinite)
    );
}

#[test]
fn ghost_record_rejects_out_of_order_and_non_finite_without_mutating() {
    let mut ghost = Ghost::new();
    assert_eq!(ghost.record(f64::NAN, 0), Err(SectorError::NonFinite));
    assert_eq!(ghost.record(f64::INFINITY, 0), Err(SectorError::NonFinite));
    assert!(ghost.samples().is_empty());

    ghost.record(50.0, 2_000).unwrap();
    // Equal arc with non-decreasing time is allowed (stationary).
    ghost.record(50.0, 2_100).unwrap();
    // Decreasing arc is rejected.
    assert_eq!(ghost.record(49.9, 2_200), Err(SectorError::OutOfOrder));
    // Decreasing time is rejected.
    assert_eq!(ghost.record(60.0, 2_050), Err(SectorError::OutOfOrder));

    assert_eq!(ghost.samples(), &[(50.0, 2_000), (50.0, 2_100)]);
}

#[test]
fn sector_error_display_and_error_trait() {
    for err in [
        SectorError::ZeroSectors,
        SectorError::NonFinite,
        SectorError::OutOfOrder,
        SectorError::EmptyGhost,
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn end_to_end_square_lap_with_projection_timer_and_ghost() {
    let track = square_track();
    let map = SectorMap::from_track(&track, 4).unwrap();
    let mut ref_ghost = Ghost::new();
    let mut timer = SectorTimer::new(map);

    // Reference car drives perimeter at 20 m/s (5 s per 100 m edge).
    let waypoints = [
        ([0.0, 0.0], 0_u64),
        ([50.0, 0.0], 2_500),
        ([100.0, 0.0], 5_000),
        ([100.0, 50.0], 7_500),
        ([100.0, 100.0], 10_000),
        ([50.0, 100.0], 12_500),
        ([0.0, 100.0], 15_000),
        ([0.0, 50.0], 17_500),
        ([0.0, 1.0], 19_950),
    ];

    let mut emitted = Vec::new();
    for (pos, t_ms) in waypoints {
        let arc = arc_position(&track, pos).unwrap();
        ref_ghost.record(arc, t_ms).unwrap();
        assert_eq!(ref_ghost.delta_ms(arc, t_ms), Ok(0));
        if let Some(split) = timer.update(arc, t_ms).unwrap() {
            emitted.push(split);
        }
    }

    // Wrap across finish line.
    let finish_arc = arc_position(&track, [2.0, 0.0]).unwrap();
    if let Some(split) = timer.update(finish_arc, 20_100).unwrap() {
        emitted.push(split);
    }

    assert_eq!(
        emitted,
        vec![(0, 5_000), (1, 5_000), (2, 5_000), (3, 5_100)]
    );
    assert_eq!(timer.splits(), &[5_000, 5_000, 5_000, 5_100]);
}
