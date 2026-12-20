use crash_race::standings::{Entrant, Standing, StandingsError, Status, compute, position_changes};
use std::collections::BTreeSet;

fn racing(id: u32, laps_done: u32, lap_progress: f64, elapsed_ms: u64) -> Entrant {
    Entrant {
        id,
        laps_done,
        lap_progress,
        elapsed_ms,
        status: Status::Racing,
    }
}

fn finished(id: u32, laps_done: u32, total_ms: u64) -> Entrant {
    Entrant {
        id,
        laps_done,
        lap_progress: 0.0,
        elapsed_ms: total_ms,
        status: Status::Finished { total_ms },
    }
}

fn dnf(id: u32, laps_done: u32, lap_progress: f64, at_ms: u64) -> Entrant {
    Entrant {
        id,
        laps_done,
        lap_progress,
        elapsed_ms: at_ms,
        status: Status::Dnf { at_ms },
    }
}

fn dsq(id: u32, laps_done: u32, lap_progress: f64, elapsed_ms: u64) -> Entrant {
    Entrant {
        id,
        laps_done,
        lap_progress,
        elapsed_ms,
        status: Status::Dsq,
    }
}

fn assert_invariants(standings: &[Standing], expected_ids: &[u32]) {
    assert_eq!(standings.len(), expected_ids.len());
    let mut seen = BTreeSet::new();
    for (idx, s) in standings.iter().enumerate() {
        assert_eq!(s.position, (idx + 1) as u32);
        assert!(seen.insert(s.id), "duplicate id {} in standings", s.id);
    }
    let expected: BTreeSet<u32> = expected_ids.iter().copied().collect();
    assert_eq!(seen, expected);
}

#[test]
fn empty_list_returns_empty() {
    let out = compute(&[], 5, 60_000).unwrap();
    assert!(out.is_empty());
}

#[test]
fn single_racer_has_position_one_and_zero_gap() {
    let out = compute(&[racing(7, 1, 0.25, 75_000)], 5, 60_000).unwrap();
    assert_eq!(
        out,
        vec![Standing {
            position: 1,
            id: 7,
            gap_to_leader_ms: Some(0),
            gap_ahead_ms: None,
            laps_behind: 0,
        }]
    );
}

#[test]
fn orders_racing_by_laps_then_progress() {
    let entrants = vec![
        racing(1, 2, 0.1, 130_000),
        racing(2, 1, 0.99, 120_000),
        racing(3, 2, 0.6, 150_000),
        racing(4, 2, 0.3, 140_000),
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![3, 4, 1, 2]);
    assert_invariants(&out, &[1, 2, 3, 4]);
}

#[test]
fn equal_progress_tie_breaks_by_elapsed_then_id() {
    let entrants = vec![
        racing(9, 2, 0.5, 100_000),
        racing(3, 2, 0.5, 100_000),
        racing(5, 2, 0.5, 99_500),
        racing(1, 2, 0.5, 101_000),
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![5, 3, 9, 1]);
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_to_leader_ms, Some(0));
    assert_eq!(out[2].gap_to_leader_ms, Some(0));
    assert_eq!(out[3].gap_to_leader_ms, Some(0));
}

#[test]
fn finished_ranks_ahead_of_racing() {
    let entrants = vec![
        racing(10, 3, 0.9, 180_000),
        finished(20, 3, 179_000),
        racing(30, 2, 0.5, 180_000),
    ];
    let out = compute(&entrants, 3, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![20, 10, 30]);
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_to_leader_ms, None);
    assert_eq!(out[1].laps_behind, 0);
    assert_eq!(out[2].gap_to_leader_ms, None);
    assert_eq!(out[2].laps_behind, 0);
    assert_eq!(out[2].gap_ahead_ms, None); // > 1 lap behind racing car ahead (3.9 - 2.5 = 1.4)
}

#[test]
fn finished_ordered_by_total_ms_with_exact_gaps() {
    let entrants = vec![
        finished(3, 5, 302_500),
        finished(1, 5, 300_000),
        finished(2, 5, 301_200),
        finished(4, 5, 301_200),
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(
        out,
        vec![
            Standing {
                position: 1,
                id: 1,
                gap_to_leader_ms: Some(0),
                gap_ahead_ms: None,
                laps_behind: 0,
            },
            Standing {
                position: 2,
                id: 2,
                gap_to_leader_ms: Some(1_200),
                gap_ahead_ms: Some(1_200),
                laps_behind: 0,
            },
            Standing {
                position: 3,
                id: 4,
                gap_to_leader_ms: Some(1_200),
                gap_ahead_ms: Some(0),
                laps_behind: 0,
            },
            Standing {
                position: 4,
                id: 3,
                gap_to_leader_ms: Some(2_500),
                gap_ahead_ms: Some(1_300),
                laps_behind: 0,
            },
        ]
    );
}

#[test]
fn dnf_ordered_by_at_ms_descending_with_id_tiebreak() {
    let entrants = vec![
        dnf(4, 1, 0.2, 40_000),
        dnf(2, 3, 0.9, 180_000),
        dnf(8, 2, 0.5, 120_000),
        dnf(5, 2, 0.1, 120_000),
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![2, 5, 8, 4]);
    for s in &out {
        assert_eq!(s.gap_to_leader_ms, None);
        assert_eq!(s.gap_ahead_ms, None);
        assert_eq!(s.laps_behind, 0);
    }
}

#[test]
fn dsq_ranks_last_ordered_by_id() {
    let entrants = vec![
        dsq(99, 5, 0.0, 290_000),
        dnf(10, 0, 0.1, 5_000),
        racing(20, 0, 0.2, 6_000),
        finished(30, 5, 300_000),
        dsq(12, 4, 0.5, 250_000),
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![30, 20, 10, 12, 99]);
    assert_eq!(out[3].gap_to_leader_ms, None);
    assert_eq!(out[4].gap_to_leader_ms, None);
    assert_eq!(out[3].gap_ahead_ms, None);
    assert_eq!(out[4].gap_ahead_ms, None);
}

#[test]
fn lapped_car_reports_laps_behind_and_none_gap() {
    let entrants = vec![
        racing(1, 3, 0.4, 200_000),
        racing(2, 2, 0.3, 200_000), // 1.1 laps behind -> laps_behind 1
        racing(3, 1, 0.4, 200_000), // 2.0 laps behind -> laps_behind 2
        racing(4, 0, 0.9, 200_000), // 2.5 laps behind -> laps_behind 2
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(out[0].laps_behind, 0);
    assert_eq!(out[0].gap_to_leader_ms, Some(0));

    assert_eq!(out[1].id, 2);
    assert_eq!(out[1].laps_behind, 1);
    assert_eq!(out[1].gap_to_leader_ms, None);
    assert_eq!(out[1].gap_ahead_ms, None);

    assert_eq!(out[2].id, 3);
    assert_eq!(out[2].laps_behind, 2);
    assert_eq!(out[2].gap_to_leader_ms, None);
    // Relative to car 2 (2.3 - 1.4 = 0.9 < 1.0), gap_ahead_ms is defined!
    assert_eq!(out[2].gap_ahead_ms, Some(54_000));

    assert_eq!(out[3].id, 4);
    assert_eq!(out[3].laps_behind, 2);
    assert_eq!(out[3].gap_to_leader_ms, None);
    // Relative to car 3 (1.4 - 0.9 = 0.5 < 1.0)
    assert_eq!(out[3].gap_ahead_ms, Some(30_000));
}

#[test]
fn gap_computed_from_lap_ref_ms_with_rounding() {
    let entrants = vec![
        racing(1, 2, 0.50, 150_000),
        racing(2, 2, 0.25, 150_000),    // 0.25 * 60_000 = 15_000
        racing(3, 2, 0.2495, 150_000),  // 0.2505 * 60_000 = 15_030; ahead 0.0005 * 60_000 = 30
        racing(4, 2, 0.24949, 150_000), // ahead 0.00001 * 60_000 = 0.6 -> rounds to 1
    ];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[0].gap_ahead_ms, None);
    assert_eq!(out[1].gap_to_leader_ms, Some(15_000));
    assert_eq!(out[1].gap_ahead_ms, Some(15_000));
    assert_eq!(out[2].gap_to_leader_ms, Some(15_030));
    assert_eq!(out[2].gap_ahead_ms, Some(30));
    assert_eq!(out[3].gap_ahead_ms, Some(1));
}

#[test]
fn lead_lap_car_across_lap_boundary_gets_timed_gap() {
    let entrants = vec![racing(1, 2, 0.1, 125_000), racing(2, 1, 0.8, 125_000)];
    let out = compute(&entrants, 5, 100_000).unwrap();
    assert_eq!(out[1].laps_behind, 0);
    assert_eq!(out[1].gap_to_leader_ms, Some(30_000));
    assert_eq!(out[1].gap_ahead_ms, Some(30_000));
}

#[test]
fn exact_one_lap_down_reports_laps_behind_one_and_none_gap() {
    let entrants = vec![racing(1, 3, 0.3, 180_000), racing(2, 2, 0.3, 180_000)];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(out[1].laps_behind, 1);
    assert_eq!(out[1].gap_to_leader_ms, None);
    assert_eq!(out[1].gap_ahead_ms, None);
}

#[test]
fn duplicate_id_returns_error() {
    let entrants = vec![racing(42, 1, 0.2, 10_000), racing(42, 2, 0.5, 20_000)];
    assert_eq!(
        compute(&entrants, 5, 60_000),
        Err(StandingsError::DuplicateId)
    );
}

#[test]
fn duplicate_id_across_statuses_returns_error() {
    let entrants = vec![finished(7, 3, 180_000), dsq(7, 2, 0.4, 150_000)];
    assert_eq!(
        compute(&entrants, 3, 60_000),
        Err(StandingsError::DuplicateId)
    );
}

#[test]
fn negative_progress_returns_bad_progress() {
    let entrants = vec![racing(1, 0, -0.01, 1_000)];
    assert_eq!(
        compute(&entrants, 5, 60_000),
        Err(StandingsError::BadProgress)
    );
}

#[test]
fn progress_one_or_above_returns_bad_progress() {
    assert_eq!(
        compute(&[racing(1, 0, 1.0, 1_000)], 5, 60_000),
        Err(StandingsError::BadProgress)
    );
    assert_eq!(
        compute(&[racing(1, 0, 1.5, 1_000)], 5, 60_000),
        Err(StandingsError::BadProgress)
    );
}

#[test]
fn nan_and_infinite_progress_return_non_finite() {
    assert_eq!(
        compute(&[racing(1, 0, f64::NAN, 1_000)], 5, 60_000),
        Err(StandingsError::NonFinite)
    );
    assert_eq!(
        compute(&[racing(1, 0, f64::INFINITY, 1_000)], 5, 60_000),
        Err(StandingsError::NonFinite)
    );
    assert_eq!(
        compute(&[racing(1, 0, f64::NEG_INFINITY, 1_000)], 5, 60_000),
        Err(StandingsError::NonFinite)
    );
}

#[test]
fn invalid_progress_on_non_racing_entrant_still_fails() {
    assert_eq!(
        compute(
            &[finished(1, 3, 180_000), dnf(2, 1, f64::NAN, 50_000)],
            3,
            60_000
        ),
        Err(StandingsError::NonFinite)
    );
    assert_eq!(
        compute(&[dsq(3, 0, 1.0, 1_000)], 3, 60_000),
        Err(StandingsError::BadProgress)
    );
}

#[test]
fn negative_zero_progress_ties_with_positive_zero() {
    let entrants = vec![racing(2, 1, -0.0, 50_000), racing(1, 1, 0.0, 50_000)];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(out[0].id, 1);
    assert_eq!(out[1].id, 2);
    assert_eq!(out[1].gap_to_leader_ms, Some(0));

    let reversed = vec![racing(1, 1, 0.0, 50_000), racing(2, 1, -0.0, 50_000)];
    assert_eq!(out, compute(&reversed, 5, 60_000).unwrap());
}

#[test]
fn input_permutation_invariance() {
    let base = [
        finished(1, 5, 300_000),
        racing(2, 4, 0.75, 290_000),
        racing(3, 4, 0.75, 290_000),
        dnf(4, 2, 0.4, 150_000),
        dsq(5, 3, 0.1, 200_000),
    ];
    let expected = compute(&base, 5, 60_000).unwrap();
    assert_invariants(&expected, &[1, 2, 3, 4, 5]);

    // Check every permutation of 5 elements (5! = 120).
    let mut perm = base;
    fn check_all(items: &mut [Entrant], start: usize, expected: &[Standing]) {
        if start == items.len() {
            assert_eq!(compute(items, 5, 60_000).unwrap(), expected);
            return;
        }
        for i in start..items.len() {
            items.swap(start, i);
            check_all(items, start + 1, expected);
            items.swap(start, i);
        }
    }
    check_all(&mut perm, 0, &expected);
}

#[test]
fn position_changes_reports_overtake_sorted_by_id() {
    let prev = compute(
        &[
            racing(30, 1, 0.5, 50_000),
            racing(10, 1, 0.4, 50_000),
            racing(20, 1, 0.3, 50_000),
        ],
        5,
        60_000,
    )
    .unwrap();
    let next = compute(
        &[
            racing(20, 1, 0.9, 60_000), // P3 -> P1 (+2)
            racing(30, 1, 0.8, 60_000), // P1 -> P2 (-1)
            racing(10, 1, 0.7, 60_000), // P2 -> P3 (-1)
        ],
        5,
        60_000,
    )
    .unwrap();
    assert_eq!(
        position_changes(&prev, &next),
        vec![(10, -1), (20, 2), (30, -1)]
    );
}

#[test]
fn position_changes_empty_when_unchanged() {
    let snap = compute(
        &[racing(1, 2, 0.8, 100_000), racing(2, 2, 0.5, 100_000)],
        5,
        60_000,
    )
    .unwrap();
    assert!(position_changes(&snap, &snap).is_empty());
    assert!(position_changes(&[], &[]).is_empty());
}

#[test]
fn position_changes_ignores_entrants_in_only_one_snapshot() {
    let prev = vec![
        Standing {
            position: 1,
            id: 1,
            gap_to_leader_ms: Some(0),
            gap_ahead_ms: None,
            laps_behind: 0,
        },
        Standing {
            position: 2,
            id: 2,
            gap_to_leader_ms: Some(500),
            gap_ahead_ms: Some(500),
            laps_behind: 0,
        },
    ];
    let next = vec![
        Standing {
            position: 1,
            id: 2,
            gap_to_leader_ms: Some(0),
            gap_ahead_ms: None,
            laps_behind: 0,
        },
        Standing {
            position: 2,
            id: 3,
            gap_to_leader_ms: Some(100),
            gap_ahead_ms: Some(100),
            laps_behind: 0,
        },
    ];
    assert_eq!(position_changes(&prev, &next), vec![(2, 1)]);
}

#[test]
fn leader_gap_is_zero_for_finished_and_racing_leaders() {
    let r = compute(
        &[racing(5, 0, 0.1, 10_000), racing(6, 0, 0.0, 10_000)],
        3,
        60_000,
    )
    .unwrap();
    assert_eq!(r[0].gap_to_leader_ms, Some(0));
    assert_eq!(r[0].gap_ahead_ms, None);

    let f = compute(
        &[finished(5, 3, 180_000), racing(6, 2, 0.9, 180_000)],
        3,
        60_000,
    )
    .unwrap();
    assert_eq!(f[0].gap_to_leader_ms, Some(0));
    assert_eq!(f[0].gap_ahead_ms, None);
}

#[test]
fn total_laps_zero_edge_case() {
    let entrants = vec![
        racing(2, 0, 0.25, 10_000),
        racing(1, 0, 0.50, 10_000),
        finished(3, 0, 9_000),
    ];
    let out = compute(&entrants, 0, 60_000).unwrap();
    let ids: Vec<u32> = out.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![3, 1, 2]);
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_to_leader_ms, None);
    assert_eq!(out[2].gap_ahead_ms, Some(15_000));
    assert_invariants(&out, &[1, 2, 3]);
}

#[test]
fn lap_ref_ms_zero_yields_zero_ms_lead_lap_gaps() {
    let entrants = vec![
        racing(1, 1, 0.8, 10_000),
        racing(2, 1, 0.2, 10_000),
        racing(3, 0, 0.2, 10_000),
    ];
    let out = compute(&entrants, 5, 0).unwrap();
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_ahead_ms, Some(0));
    assert_eq!(out[2].laps_behind, 1);
    assert_eq!(out[2].gap_to_leader_ms, None);
}

#[test]
fn large_laps_done_preserves_progress_precision() {
    let a = racing(1, u32::MAX, 0.500_000_000_1, 1_000);
    let b = racing(2, u32::MAX, 0.500_000_000_0, 1_000);
    let out = compute(&[b, a], u32::MAX, 60_000).unwrap();
    assert_eq!(out[0].id, 1);
    assert_eq!(out[1].id, 2);
}

#[test]
fn finished_leader_with_lower_laps_done_does_not_underflow() {
    let entrants = vec![finished(1, 0, 100_000), racing(2, 3, 0.5, 95_000)];
    let out = compute(&entrants, 3, 60_000).unwrap();
    assert_eq!(out[0].id, 1);
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].id, 2);
    assert_eq!(out[1].laps_behind, 0);
    assert_eq!(out[1].gap_to_leader_ms, None);
}

#[test]
fn huge_finished_gap_returns_none_instead_of_overflowing() {
    let entrants = vec![finished(1, 5, 0), finished(2, 5, u64::MAX)];
    let out = compute(&entrants, 5, 60_000).unwrap();
    assert_eq!(out[0].gap_to_leader_ms, Some(0));
    assert_eq!(out[1].gap_to_leader_ms, None);
    assert_eq!(out[1].gap_ahead_ms, None);
}
