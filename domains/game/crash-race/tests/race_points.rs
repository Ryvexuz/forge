use crash_race::race_points::{Award, Championship, Finish, PointsError, PointsTable, award};

fn fin(driver_id: u32, position: Option<u32>, fastest_lap: bool) -> Finish {
    Finish {
        driver_id,
        position,
        fastest_lap,
    }
}

#[test]
fn standard_table_values_and_p1_to_p11() {
    let table = PointsTable::standard();
    assert_eq!(table.per_position, vec![25, 18, 15, 12, 10, 8, 6, 4, 2, 1]);
    assert_eq!(table.fastest_lap_bonus, 1);
    assert_eq!(table.fastest_lap_min_position, 10);

    let finishes: Vec<Finish> = (1u32..=12).map(|p| fin(p, Some(p), false)).collect();
    let awards = award(&table, &finishes).unwrap();
    let expected = [25, 18, 15, 12, 10, 8, 6, 4, 2, 1, 0, 0];
    assert_eq!(awards.len(), expected.len());
    for (idx, &pts) in expected.iter().enumerate() {
        assert_eq!(
            awards[idx],
            Award {
                driver_id: (idx + 1) as u32,
                points: pts,
            }
        );
    }
}

#[test]
fn dnf_scores_zero() {
    let table = PointsTable::standard();
    let finishes = vec![
        fin(1, Some(1), false),
        fin(2, None, false),
        fin(3, Some(2), false),
        fin(4, None, false),
    ];
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards,
        vec![
            Award {
                driver_id: 1,
                points: 25
            },
            Award {
                driver_id: 2,
                points: 0
            },
            Award {
                driver_id: 3,
                points: 18
            },
            Award {
                driver_id: 4,
                points: 0
            },
        ]
    );
}

#[test]
fn fastest_lap_bonus_inside_top_10() {
    let table = PointsTable::standard();
    let finishes: Vec<Finish> = (1u32..=10).map(|p| fin(p, Some(p), p == 10)).collect();
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards[9],
        Award {
            driver_id: 10,
            points: 2,
        }
    );

    let finishes_p1: Vec<Finish> = (1u32..=10).map(|p| fin(p, Some(p), p == 1)).collect();
    let awards_p1 = award(&table, &finishes_p1).unwrap();
    assert_eq!(
        awards_p1[0],
        Award {
            driver_id: 1,
            points: 26,
        }
    );
}

#[test]
fn fastest_lap_bonus_outside_top_10() {
    let table = PointsTable::standard();
    let finishes: Vec<Finish> = (1u32..=12).map(|p| fin(p, Some(p), p == 11)).collect();
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards[10],
        Award {
            driver_id: 11,
            points: 0,
        }
    );
    // No other driver gets the bonus either.
    assert_eq!(awards[0].points, 25);
    assert_eq!(awards[9].points, 1);
}

#[test]
fn fastest_lap_bonus_on_dnf() {
    let table = PointsTable::standard();
    let finishes = vec![fin(1, Some(1), false), fin(2, None, true)];
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards,
        vec![
            Award {
                driver_id: 1,
                points: 25
            },
            Award {
                driver_id: 2,
                points: 0
            },
        ]
    );
}

#[test]
fn multiple_fastest_laps_error() {
    let table = PointsTable::standard();
    let finishes = vec![fin(1, Some(1), true), fin(2, Some(2), true)];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::MultipleFastestLaps)
    );
}

#[test]
fn multiple_fastest_laps_including_dnf_error() {
    let table = PointsTable::standard();
    let finishes = vec![fin(1, Some(1), true), fin(2, None, true)];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::MultipleFastestLaps)
    );
}

#[test]
fn duplicate_driver_error() {
    let table = PointsTable::standard();
    let finishes = vec![fin(7, Some(1), false), fin(7, Some(2), false)];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::DuplicateDriver(7))
    );

    let finishes_dnf = vec![fin(42, Some(1), false), fin(42, None, false)];
    assert_eq!(
        award(&table, &finishes_dnf),
        Err(PointsError::DuplicateDriver(42))
    );
}

#[test]
fn duplicate_position_error() {
    let table = PointsTable::standard();
    let finishes = vec![
        fin(1, Some(1), false),
        fin(2, Some(2), false),
        fin(3, Some(2), false),
    ];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::DuplicatePosition(2))
    );
}

#[test]
fn position_zero_error() {
    let table = PointsTable::standard();
    let finishes = vec![fin(1, Some(0), false), fin(2, Some(1), false)];
    assert_eq!(award(&table, &finishes), Err(PointsError::PositionZero));
}

#[test]
fn gap_in_positions_missing_first_error() {
    let table = PointsTable::standard();
    let finishes = vec![fin(1, Some(2), false), fin(2, Some(3), false)];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::GapInPositions(1))
    );
}

#[test]
fn gap_in_positions_missing_middle_error() {
    let table = PointsTable::standard();
    let finishes = vec![
        fin(1, Some(1), false),
        fin(2, Some(3), false),
        fin(3, Some(4), false),
    ];
    assert_eq!(
        award(&table, &finishes),
        Err(PointsError::GapInPositions(2))
    );
}

#[test]
fn empty_table_error() {
    assert_eq!(
        PointsTable::new(vec![], 1, 10),
        Err(PointsError::EmptyTable)
    );

    let raw = PointsTable {
        per_position: vec![],
        fastest_lap_bonus: 1,
        fastest_lap_min_position: 10,
    };
    assert_eq!(award(&raw, &[]), Err(PointsError::EmptyTable));
}

#[test]
fn non_monotone_table_error() {
    assert_eq!(
        PointsTable::new(vec![10, 12, 8], 1, 3),
        Err(PointsError::NonMonotoneTable)
    );

    let raw = PointsTable {
        per_position: vec![25, 18, 19],
        fastest_lap_bonus: 1,
        fastest_lap_min_position: 10,
    };
    assert_eq!(
        award(&raw, &[fin(1, Some(1), false)]),
        Err(PointsError::NonMonotoneTable)
    );
}

#[test]
fn empty_finishes_ok_and_empty() {
    let table = PointsTable::standard();
    assert_eq!(award(&table, &[]), Ok(vec![]));

    let mut champ = Championship::new();
    assert_eq!(champ.add_race(&table, &[]), Ok(()));
    assert!(champ.totals.is_empty());
    assert!(champ.results.is_empty());
    assert!(champ.standings().is_empty());
}

#[test]
fn award_sorted_by_driver_id() {
    let table = PointsTable::standard();
    let finishes = vec![
        fin(50, Some(3), false),
        fin(5, Some(1), true),
        fin(20, None, false),
        fin(12, Some(2), false),
    ];
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards,
        vec![
            Award {
                driver_id: 5,
                points: 26
            },
            Award {
                driver_id: 12,
                points: 18
            },
            Award {
                driver_id: 20,
                points: 0
            },
            Award {
                driver_id: 50,
                points: 15
            },
        ]
    );
}

#[test]
fn multi_race_totals() {
    let table = PointsTable::standard();
    let mut champ = Championship::new();

    champ
        .add_race(
            &table,
            &[
                fin(1, Some(1), true),  // 26
                fin(2, Some(2), false), // 18
                fin(3, Some(3), false), // 15
            ],
        )
        .unwrap();
    champ
        .add_race(
            &table,
            &[
                fin(2, Some(1), false), // 25 -> 43
                fin(1, None, false),    // 0 -> 26
                fin(3, Some(2), true),  // 19 -> 34
            ],
        )
        .unwrap();
    champ
        .add_race(
            &table,
            &[
                fin(3, Some(1), false), // 25 -> 59
                fin(4, Some(2), false), // 18 -> 18 (late entrant)
                fin(2, Some(3), false), // 15 -> 58
            ],
        )
        .unwrap();

    assert_eq!(champ.standings(), vec![(3, 59), (2, 58), (1, 26), (4, 18)]);
    assert_eq!(champ.results[&1], vec![Some(1), None]);
    assert_eq!(champ.results[&4], vec![Some(2)]);
}

#[test]
fn countback_tiebreak_wins_then_seconds_then_thirds() {
    let table = PointsTable::new(vec![10, 5, 5, 0], 0, 0).unwrap();
    let mut champ = Championship::new();

    // Driver 1: P1(10)                       = 10 pts -> (P1:1)
    // Driver 2: P2(5), P2(5)                 = 10 pts -> (P2:2)
    // Driver 5: P2(5), P3(5), P4(0)          = 10 pts -> (P2:1, P3:1, P4:1)
    // Driver 3: P2(5), P3(5)                 = 10 pts -> (P2:1, P3:1)
    // Driver 4: P3(5), P3(5)                 = 10 pts -> (P3:2)
    // Driver 90 wins races 2..=5 (40 pts); driver 91 takes a single P2 (5 pts).
    champ
        .add_race(
            &table,
            &[
                fin(1, Some(1), false),
                fin(2, Some(2), false),
                fin(3, Some(3), false),
                fin(5, Some(4), false),
            ],
        )
        .unwrap();
    champ
        .add_race(
            &table,
            &[
                fin(90, Some(1), false),
                fin(2, Some(2), false),
                fin(4, Some(3), false),
            ],
        )
        .unwrap();
    champ
        .add_race(
            &table,
            &[
                fin(90, Some(1), false),
                fin(3, Some(2), false),
                fin(4, Some(3), false),
            ],
        )
        .unwrap();
    champ
        .add_race(&table, &[fin(90, Some(1), false), fin(5, Some(2), false)])
        .unwrap();
    champ
        .add_race(
            &table,
            &[
                fin(90, Some(1), false),
                fin(91, Some(2), false),
                fin(5, Some(3), false),
            ],
        )
        .unwrap();

    assert_eq!(
        champ.standings(),
        vec![
            (90, 40),
            (1, 10),
            (2, 10),
            (5, 10),
            (3, 10),
            (4, 10),
            (91, 5),
        ]
    );
}

#[test]
fn driver_id_final_tiebreak() {
    let table = PointsTable::new(vec![10, 10], 0, 0).unwrap();
    let mut champ = Championship::new();
    champ
        .add_race(&table, &[fin(99, Some(1), false), fin(12, Some(2), false)])
        .unwrap();
    champ
        .add_race(&table, &[fin(12, Some(1), false), fin(99, Some(2), false)])
        .unwrap();
    assert_eq!(champ.standings(), vec![(12, 20), (99, 20)]);
}

#[test]
fn atomic_add_race_on_error() {
    let table = PointsTable::standard();
    let mut champ = Championship::new();
    champ
        .add_race(&table, &[fin(1, Some(1), true), fin(2, Some(2), false)])
        .unwrap();

    let snapshot = champ.clone();
    let empty_table = PointsTable {
        per_position: vec![],
        fastest_lap_bonus: 1,
        fastest_lap_min_position: 10,
    };
    let non_mono_table = PointsTable {
        per_position: vec![10, 11],
        fastest_lap_bonus: 1,
        fastest_lap_min_position: 2,
    };

    let bad_calls: Vec<(&PointsTable, Vec<Finish>, PointsError)> = vec![
        (
            &empty_table,
            vec![fin(1, Some(1), false)],
            PointsError::EmptyTable,
        ),
        (
            &non_mono_table,
            vec![fin(1, Some(1), false)],
            PointsError::NonMonotoneTable,
        ),
        (
            &table,
            vec![fin(1, Some(1), false), fin(1, Some(2), false)],
            PointsError::DuplicateDriver(1),
        ),
        (
            &table,
            vec![fin(1, Some(1), false), fin(2, Some(1), false)],
            PointsError::DuplicatePosition(1),
        ),
        (
            &table,
            vec![fin(1, Some(0), false)],
            PointsError::PositionZero,
        ),
        (
            &table,
            vec![fin(1, Some(1), false), fin(3, Some(3), false)],
            PointsError::GapInPositions(2),
        ),
        (
            &table,
            vec![fin(1, Some(1), true), fin(3, Some(2), true)],
            PointsError::MultipleFastestLaps,
        ),
    ];

    for (t, finishes, expected_err) in bad_calls {
        assert_eq!(champ.add_race(t, &finishes), Err(expected_err));
        assert_eq!(champ, snapshot);
    }
}

#[test]
fn custom_table_equal_tiers_and_zero_min_pos() {
    let table = PointsTable::new(vec![10, 10, 5, 0], 2, 3).unwrap();
    let finishes_in = vec![
        fin(1, Some(1), false),
        fin(2, Some(2), false),
        fin(3, Some(3), true),
        fin(4, Some(4), false),
    ];
    let awards_in = award(&table, &finishes_in).unwrap();
    assert_eq!(awards_in[2].points, 7);

    let finishes_out = vec![
        fin(1, Some(1), false),
        fin(2, Some(2), false),
        fin(3, Some(3), false),
        fin(4, Some(4), true),
    ];
    let awards_out = award(&table, &finishes_out).unwrap();
    assert_eq!(awards_out[3].points, 0);

    let disabled = PointsTable::new(vec![10, 5], 3, 0).unwrap();
    let awards_disabled =
        award(&disabled, &[fin(1, Some(1), true), fin(2, Some(2), false)]).unwrap();
    assert_eq!(awards_disabled[0].points, 10);
}

#[test]
fn saturating_addition_on_totals_and_bonus() {
    let table = PointsTable::new(vec![u32::MAX, 10], 5, 2).unwrap();
    let finishes = vec![fin(1, Some(1), true), fin(2, Some(2), false)];
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(awards[0].points, u32::MAX);

    let mut champ = Championship::new();
    champ.add_race(&table, &finishes).unwrap();
    champ.add_race(&table, &finishes).unwrap();
    assert_eq!(champ.totals[&1], u32::MAX);
    assert_eq!(champ.totals[&2], 20);
}

#[test]
fn determinism_across_input_permutations() {
    let table = PointsTable::standard();
    let order_a = vec![
        fin(10, Some(1), false),
        fin(3, Some(2), true),
        fin(7, Some(3), false),
        fin(1, None, false),
    ];
    let order_b = vec![
        fin(1, None, false),
        fin(7, Some(3), false),
        fin(10, Some(1), false),
        fin(3, Some(2), true),
    ];
    let order_c = vec![
        fin(3, Some(2), true),
        fin(1, None, false),
        fin(10, Some(1), false),
        fin(7, Some(3), false),
    ];

    let awards_a = award(&table, &order_a).unwrap();
    assert_eq!(awards_a, award(&table, &order_b).unwrap());
    assert_eq!(awards_a, award(&table, &order_c).unwrap());

    let mut champ_a = Championship::new();
    let mut champ_b = Championship::new();
    champ_a.add_race(&table, &order_a).unwrap();
    champ_b.add_race(&table, &order_b).unwrap();
    assert_eq!(champ_a, champ_b);
    assert_eq!(champ_a.standings(), champ_b.standings());
}

#[test]
fn all_dnf_race_and_standings() {
    let table = PointsTable::standard();
    let finishes = vec![
        fin(30, None, false),
        fin(10, None, true),
        fin(20, None, false),
    ];
    let awards = award(&table, &finishes).unwrap();
    assert_eq!(
        awards,
        vec![
            Award {
                driver_id: 10,
                points: 0
            },
            Award {
                driver_id: 20,
                points: 0
            },
            Award {
                driver_id: 30,
                points: 0
            },
        ]
    );

    let mut champ = Championship::new();
    champ.add_race(&table, &finishes).unwrap();
    assert_eq!(champ.standings(), vec![(10, 0), (20, 0), (30, 0)]);
}
