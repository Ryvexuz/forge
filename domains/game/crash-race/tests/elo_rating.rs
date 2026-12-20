use crash_race::elo_rating::{
    DriverRating, RaceResult, RatingConfig, RatingError, RatingTable, expected_score,
};

fn uniform_k_config(k: f64) -> RatingConfig {
    RatingConfig {
        k_factor: k,
        scale: 400.0,
        initial: 1500.0,
        provisional_races: 0,
        provisional_k: k,
    }
}

fn assert_close(actual: f64, expected: f64, eps: f64) {
    assert!(
        (actual - expected).abs() <= eps,
        "expected {expected}, got {actual} (diff = {}, eps = {eps})",
        (actual - expected).abs()
    );
}

#[test]
fn two_player_equal_rating_win_gives_half_k() {
    let k = 32.0;
    let mut table = RatingTable::new(uniform_k_config(k)).unwrap();
    let deltas = table
        .record_race(&RaceResult::from_order(vec![1, 2]))
        .unwrap();

    assert_close(deltas[&1], k / 2.0, 1e-12);
    assert_close(deltas[&2], -k / 2.0, 1e-12);
    assert_close(table.rating_of(1), 1500.0 + k / 2.0, 1e-12);
    assert_close(table.rating_of(2), 1500.0 - k / 2.0, 1e-12);
    assert_eq!(table.races_of(1), 1);
    assert_eq!(table.races_of(2), 1);
}

#[test]
fn upset_gains_more_than_expected_win() {
    let cfg = uniform_k_config(32.0);

    let mut expected_win_table = RatingTable::new(cfg).unwrap();
    expected_win_table
        .set(
            1,
            DriverRating {
                rating: 1800.0,
                races: 10,
            },
        )
        .unwrap();
    expected_win_table
        .set(
            2,
            DriverRating {
                rating: 1400.0,
                races: 10,
            },
        )
        .unwrap();
    let expected_deltas = expected_win_table
        .record_race(&RaceResult::from_order(vec![1, 2]))
        .unwrap();

    let mut upset_table = RatingTable::new(cfg).unwrap();
    upset_table
        .set(
            1,
            DriverRating {
                rating: 1800.0,
                races: 10,
            },
        )
        .unwrap();
    upset_table
        .set(
            2,
            DriverRating {
                rating: 1400.0,
                races: 10,
            },
        )
        .unwrap();
    let upset_deltas = upset_table
        .record_race(&RaceResult::from_order(vec![2, 1]))
        .unwrap();

    assert!(expected_deltas[&1] > 0.0);
    assert!(upset_deltas[&2] > expected_deltas[&1]);
    // 400-point gap with scale 400 -> E(1800 vs 1400) = 10/11, E(1400 vs 1800) = 1/11.
    assert_close(expected_deltas[&1], 32.0 * (1.0 / 11.0), 1e-12);
    assert_close(upset_deltas[&2], 32.0 * (10.0 / 11.0), 1e-12);
    assert_close(upset_deltas[&1], -32.0 * (10.0 / 11.0), 1e-12);
}

#[test]
fn zero_sum_invariant_equal_k_across_field_sizes() {
    for n in [2_u32, 3, 5, 10, 24] {
        let mut table = RatingTable::new(uniform_k_config(40.0)).unwrap();
        let mut order = Vec::new();
        for id in 0..n {
            // Varied initial ratings with non-trivial spread.
            let rating = 1100.0 + (id as f64) * 57.5 + ((id * 7) % 5) as f64 * 13.0;
            table.set(id, DriverRating { rating, races: 10 }).unwrap();
            order.push(id);
        }
        // Reverse finishing order to produce large upsets across the grid.
        order.reverse();

        let deltas = table.record_race(&RaceResult::from_order(order)).unwrap();
        let total: f64 = deltas.values().sum();
        assert!(
            total.abs() <= 1e-9,
            "n={n}: deltas sum {total} exceeded zero-sum tolerance"
        );
    }
}

#[test]
fn zero_sum_invariant_with_mixed_finishers_and_dnfs() {
    let mut table = RatingTable::new(uniform_k_config(32.0)).unwrap();
    let seeded = [
        (1, 1720.0),
        (2, 1610.0),
        (3, 1500.0),
        (4, 1430.0),
        (5, 1380.0),
        (6, 1290.0),
    ];
    for (id, rating) in seeded {
        table.set(id, DriverRating { rating, races: 12 }).unwrap();
    }

    let result = RaceResult::new(vec![4, 1, 6], vec![2, 5, 3]);
    let deltas = table.record_race(&result).unwrap();

    let total: f64 = deltas.values().sum();
    assert!(
        total.abs() <= 1e-9,
        "mixed finisher/DNF deltas sum {total} exceeded zero-sum tolerance"
    );
}

#[test]
fn dnf_permutation_does_not_change_result() {
    let cfg = uniform_k_config(32.0);
    let seed = |t: &mut RatingTable| {
        for (id, rating) in [
            (10, 1650.0),
            (20, 1520.0),
            (30, 1480.0),
            (40, 1590.0),
            (50, 1410.0),
        ] {
            t.set(id, DriverRating { rating, races: 8 }).unwrap();
        }
    };

    let dnf_permutations = [
        vec![30, 40, 50],
        vec![30, 50, 40],
        vec![40, 30, 50],
        vec![40, 50, 30],
        vec![50, 30, 40],
        vec![50, 40, 30],
    ];

    let mut baseline_deltas = None;
    let mut baseline_table = None;

    for dnf in dnf_permutations {
        let mut table = RatingTable::new(cfg).unwrap();
        seed(&mut table);
        let deltas = table
            .record_race(&RaceResult::new(vec![20, 10], dnf))
            .unwrap();

        if let Some(ref base) = baseline_deltas {
            assert_eq!(&deltas, base, "DNF permutation altered deltas");
        } else {
            baseline_deltas = Some(deltas);
        }
        if let Some(ref base_t) = baseline_table {
            assert_eq!(&table, base_t, "DNF permutation altered resulting table");
        } else {
            baseline_table = Some(table);
        }
    }
}

#[test]
fn table_insertion_order_does_not_change_result() {
    let cfg = RatingConfig::default();
    let entries = [
        (
            101,
            DriverRating {
                rating: 1700.0,
                races: 6,
            },
        ),
        (
            5,
            DriverRating {
                rating: 1420.0,
                races: 2,
            },
        ),
        (
            42,
            DriverRating {
                rating: 1550.0,
                races: 5,
            },
        ),
        (
            19,
            DriverRating {
                rating: 1610.0,
                races: 1,
            },
        ),
    ];

    let mut table_a = RatingTable::new(cfg).unwrap();
    for (id, dr) in entries {
        table_a.set(id, dr).unwrap();
    }

    let mut table_b = RatingTable::new(cfg).unwrap();
    for (id, dr) in entries.into_iter().rev() {
        table_b.set(id, dr).unwrap();
    }

    let race = RaceResult::new(vec![19, 101], vec![42, 5]);
    let deltas_a = table_a.record_race(&race).unwrap();
    let deltas_b = table_b.record_race(&race).unwrap();

    assert_eq!(deltas_a, deltas_b);
    assert_eq!(table_a, table_b);
}

#[test]
fn simultaneous_pre_race_updates_match_exact_pairwise_formula() {
    let cfg = RatingConfig {
        k_factor: 30.0,
        scale: 400.0,
        initial: 1500.0,
        provisional_races: 0,
        provisional_k: 30.0,
    };
    let mut table = RatingTable::new(cfg).unwrap();
    let r = [1600.0, 1500.0, 1400.0];
    for (idx, &rating) in r.iter().enumerate() {
        table
            .set((idx + 1) as u32, DriverRating { rating, races: 10 })
            .unwrap();
    }

    // Finish order: 2 beats 3 beats 1.
    let deltas = table
        .record_race(&RaceResult::from_order(vec![2, 3, 1]))
        .unwrap();

    let e12 = expected_score(r[0], r[1], 400.0).unwrap();
    let e13 = expected_score(r[0], r[2], 400.0).unwrap();
    let e21 = expected_score(r[1], r[0], 400.0).unwrap();
    let e23 = expected_score(r[1], r[2], 400.0).unwrap();
    let e31 = expected_score(r[2], r[0], 400.0).unwrap();
    let e32 = expected_score(r[2], r[1], 400.0).unwrap();

    let expected_d1 = (30.0 / 2.0) * ((0.0 - e12) + (0.0 - e13));
    let expected_d2 = (30.0 / 2.0) * ((1.0 - e21) + (1.0 - e23));
    let expected_d3 = (30.0 / 2.0) * ((1.0 - e31) + (0.0 - e32));

    assert_close(deltas[&1], expected_d1, 1e-12);
    assert_close(deltas[&2], expected_d2, 1e-12);
    assert_close(deltas[&3], expected_d3, 1e-12);
}

#[test]
fn dnf_ties_among_dnfs_and_loses_to_every_finisher() {
    let mut table = RatingTable::new(uniform_k_config(32.0)).unwrap();
    // 4 equal-rated drivers: 10 and 20 finish, 30 and 40 DNF.
    let deltas = table
        .record_race(&RaceResult::new(vec![10, 20], vec![30, 40]))
        .unwrap();

    // K/(N-1) = 32/3
    // 10 beats 20,30,40 -> sum(S-E) = 3 * 0.5 = +1.5 -> +16.0
    // 20 loses to 10, beats 30,40 -> sum(S-E) = -0.5 + 0.5 + 0.5 = +0.5 -> +16/3
    // 30,40 lose to 10,20 and tie each other -> sum(S-E) = -0.5 - 0.5 + 0.0 = -1.0 -> -32/3
    assert_close(deltas[&10], 16.0, 1e-12);
    assert_close(deltas[&20], 16.0 / 3.0, 1e-12);
    assert_close(deltas[&30], -32.0 / 3.0, 1e-12);
    assert_close(deltas[&40], -32.0 / 3.0, 1e-12);
    assert_eq!(deltas[&30], deltas[&40]);
}

#[test]
fn all_dnf_race_ties_everyone_and_adjusts_by_pre_race_rating() {
    let cfg = uniform_k_config(32.0);

    // Equal ratings -> zero delta for everyone, but race counts increment.
    let mut equal_table = RatingTable::new(cfg).unwrap();
    let equal_deltas = equal_table
        .record_race(&RaceResult::new(vec![], vec![1, 2, 3]))
        .unwrap();
    for id in [1, 2, 3] {
        assert_eq!(equal_deltas[&id], 0.0);
        assert_eq!(equal_table.rating_of(id), 1500.0);
        assert_eq!(equal_table.races_of(id), 1);
    }

    // Unequal ratings -> drawing via double-DNF costs the favorite points and awards the underdog.
    let mut unequal_table = RatingTable::new(cfg).unwrap();
    unequal_table
        .set(
            1,
            DriverRating {
                rating: 1700.0,
                races: 5,
            },
        )
        .unwrap();
    unequal_table
        .set(
            2,
            DriverRating {
                rating: 1300.0,
                races: 5,
            },
        )
        .unwrap();
    let unequal_deltas = unequal_table
        .record_race(&RaceResult::new(vec![], vec![1, 2]))
        .unwrap();
    assert!(unequal_deltas[&1] < 0.0);
    assert!(unequal_deltas[&2] > 0.0);
    assert_close(unequal_deltas[&1] + unequal_deltas[&2], 0.0, 1e-12);
}

#[test]
fn provisional_k_used_until_provisional_races_reached() {
    let cfg = RatingConfig {
        k_factor: 20.0,
        scale: 400.0,
        initial: 1500.0,
        provisional_races: 3,
        provisional_k: 60.0,
    };
    let mut table = RatingTable::new(cfg).unwrap();

    // Driver 2 is already established (10 races) at 1500; Driver 1 is brand new (0 races) at 1500.
    table
        .set(
            2,
            DriverRating {
                rating: 1500.0,
                races: 10,
            },
        )
        .unwrap();

    assert!(table.is_provisional(1));
    assert!(!table.is_provisional(2));
    assert_eq!(table.effective_k(1), 60.0);
    assert_eq!(table.effective_k(2), 20.0);

    // Race 1 (driver 1 has 0 races -> provisional_k = 60, driver 2 uses k_factor = 20).
    let d1 = table
        .record_race(&RaceResult::from_order(vec![1, 2]))
        .unwrap();
    assert_close(d1[&1], 30.0, 1e-12);
    assert_close(d1[&2], -10.0, 1e-12);
    assert!(table.is_provisional(1));

    // Reset both ratings to 1500 while keeping race counts (1 and 11) to test races 2, 3, and 4 cleanly.
    for race_idx in 1..4_u32 {
        table
            .set(
                1,
                DriverRating {
                    rating: 1500.0,
                    races: race_idx,
                },
            )
            .unwrap();
        table
            .set(
                2,
                DriverRating {
                    rating: 1500.0,
                    races: 10 + race_idx,
                },
            )
            .unwrap();
        let deltas = table
            .record_race(&RaceResult::from_order(vec![1, 2]))
            .unwrap();

        let expected_k = if race_idx < 3 { 60.0 } else { 20.0 };
        assert_close(deltas[&1], expected_k / 2.0, 1e-12);
        assert_close(deltas[&2], -10.0, 1e-12);
    }

    assert!(!table.is_provisional(1));
    assert_eq!(table.effective_k(1), 20.0);
}

#[test]
fn new_drivers_start_at_configured_initial_rating() {
    for initial in [1500.0, 1000.0, 0.0, -250.0] {
        let cfg = RatingConfig {
            k_factor: 32.0,
            scale: 400.0,
            initial,
            provisional_races: 0,
            provisional_k: 32.0,
        };
        let mut table = RatingTable::new(cfg).unwrap();
        assert!(table.get(7).is_none());
        assert_eq!(table.rating_of(7), initial);
        assert_eq!(table.races_of(7), 0);

        let deltas = table
            .record_race(&RaceResult::from_order(vec![7, 8]))
            .unwrap();
        assert_close(deltas[&7], 16.0, 1e-12);
        assert_close(deltas[&8], -16.0, 1e-12);
        assert_close(table.rating_of(7), initial + 16.0, 1e-12);
        assert_close(table.rating_of(8), initial - 16.0, 1e-12);
        assert_eq!(table.races_of(7), 1);
        assert_eq!(table.races_of(8), 1);
    }
}

#[test]
fn repeated_wins_converge_upward_monotonically_with_diminishing_gains() {
    let mut table = RatingTable::new(uniform_k_config(32.0)).unwrap();
    let mut prev_rating = table.rating_of(1);
    let mut prev_delta = f64::INFINITY;

    for _ in 0..25 {
        let deltas = table
            .record_race(&RaceResult::from_order(vec![1, 2, 3, 4]))
            .unwrap();
        let new_rating = table.rating_of(1);
        let delta = deltas[&1];

        assert!(delta > 0.0, "winning driver must gain rating");
        assert!(
            new_rating > prev_rating,
            "rating must increase strictly monotonically"
        );
        assert!(
            delta < prev_delta,
            "per-race gain should diminish as winner pulls ahead"
        );

        prev_rating = new_rating;
        prev_delta = delta;
    }

    assert_eq!(table.races_of(1), 25);
    assert!(table.rating_of(1) > 1650.0);
}

#[test]
fn rejects_duplicate_driver_in_order() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    table
        .set(
            1,
            DriverRating {
                rating: 1600.0,
                races: 4,
            },
        )
        .unwrap();
    let snapshot = table.clone();

    let err = table
        .record_race(&RaceResult::from_order(vec![1, 2, 1]))
        .unwrap_err();
    assert_eq!(err, RatingError::DuplicateDriver(1));
    assert_eq!(table, snapshot);
}

#[test]
fn rejects_duplicate_driver_in_dnf() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    let err = table
        .record_race(&RaceResult::new(vec![1], vec![2, 3, 2]))
        .unwrap_err();
    assert_eq!(err, RatingError::DuplicateDriver(2));
    assert!(table.is_empty());
}

#[test]
fn rejects_duplicate_driver_across_order_and_dnf() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    let err = table
        .record_race(&RaceResult::new(vec![1, 2], vec![3, 2]))
        .unwrap_err();
    assert_eq!(err, RatingError::DuplicateDriver(2));
    assert!(table.is_empty());
}

#[test]
fn rejects_empty_and_singleton_races() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    let snapshot = table.clone();

    assert_eq!(
        table.record_race(&RaceResult::new(vec![], vec![])),
        Err(RatingError::TooFewParticipants)
    );
    assert_eq!(
        table.record_race(&RaceResult::from_order(vec![42])),
        Err(RatingError::TooFewParticipants)
    );
    assert_eq!(
        table.record_race(&RaceResult::new(vec![], vec![42])),
        Err(RatingError::TooFewParticipants)
    );
    assert_eq!(table, snapshot);
}

#[test]
fn rejects_nan_infinite_and_non_positive_config() {
    let base = RatingConfig::default();

    for bad_k in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
        let cfg = RatingConfig {
            k_factor: bad_k,
            ..base
        };
        assert_eq!(cfg.validate(), Err(RatingError::InvalidKFactor));
        assert_eq!(RatingTable::new(cfg), Err(RatingError::InvalidKFactor));
    }

    for bad_pk in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -32.0] {
        let cfg = RatingConfig {
            provisional_k: bad_pk,
            ..base
        };
        assert_eq!(cfg.validate(), Err(RatingError::InvalidProvisionalK));
        assert_eq!(RatingTable::new(cfg), Err(RatingError::InvalidProvisionalK));
    }

    for bad_scale in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -400.0] {
        let cfg = RatingConfig {
            scale: bad_scale,
            ..base
        };
        assert_eq!(cfg.validate(), Err(RatingError::InvalidScale));
        assert_eq!(RatingTable::new(cfg), Err(RatingError::InvalidScale));
    }

    for bad_initial in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let cfg = RatingConfig {
            initial: bad_initial,
            ..base
        };
        assert_eq!(cfg.validate(), Err(RatingError::InvalidInitialRating));
        assert_eq!(
            RatingTable::new(cfg),
            Err(RatingError::InvalidInitialRating)
        );
    }
}

#[test]
fn deterministic_btreemap_iteration_order() {
    let mut table = RatingTable::new(uniform_k_config(32.0)).unwrap();
    let deltas = table
        .record_race(&RaceResult::new(vec![500, 3, 99], vec![12, 42, 1]))
        .unwrap();

    let delta_keys: Vec<u32> = deltas.keys().copied().collect();
    assert_eq!(delta_keys, vec![1, 3, 12, 42, 99, 500]);

    let table_keys: Vec<u32> = table.iter().map(|(&id, _)| id).collect();
    assert_eq!(table_keys, vec![1, 3, 12, 42, 99, 500]);

    let into_iter_keys: Vec<u32> = (&table).into_iter().map(|(&id, _)| id).collect();
    assert_eq!(into_iter_keys, vec![1, 3, 12, 42, 99, 500]);

    let map_keys: Vec<u32> = table.drivers().keys().copied().collect();
    assert_eq!(map_keys, vec![1, 3, 12, 42, 99, 500]);
}

#[test]
fn expected_score_symmetry_extremes_and_validation() {
    assert_close(expected_score(1500.0, 1500.0, 400.0).unwrap(), 0.5, 1e-15);

    let e_ab = expected_score(1800.0, 1400.0, 400.0).unwrap();
    let e_ba = expected_score(1400.0, 1800.0, 400.0).unwrap();
    assert_close(e_ab, 10.0 / 11.0, 1e-12);
    assert_close(e_ba, 1.0 / 11.0, 1e-12);
    assert_close(e_ab + e_ba, 1.0, 1e-15);

    // Extreme spreads must not overflow to NaN.
    assert_eq!(expected_score(1e9, -1e9, 400.0).unwrap(), 1.0);
    assert_eq!(expected_score(-1e9, 1e9, 400.0).unwrap(), 0.0);

    // Validation failures.
    assert_eq!(
        expected_score(f64::NAN, 1500.0, 400.0),
        Err(RatingError::NonFiniteRating)
    );
    assert_eq!(
        expected_score(1500.0, f64::INFINITY, 400.0),
        Err(RatingError::NonFiniteRating)
    );
    assert_eq!(
        expected_score(1500.0, 1500.0, 0.0),
        Err(RatingError::InvalidScale)
    );
    assert_eq!(
        expected_score(1500.0, 1500.0, f64::NAN),
        Err(RatingError::InvalidScale)
    );
}

#[test]
fn preview_race_matches_record_race_without_mutating() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    table
        .set(
            1,
            DriverRating {
                rating: 1620.0,
                races: 8,
            },
        )
        .unwrap();
    table
        .set(
            2,
            DriverRating {
                rating: 1490.0,
                races: 2,
            },
        )
        .unwrap();
    let before = table.clone();

    let race = RaceResult::new(vec![2, 3], vec![1]);
    let preview = table.preview_race(&race).unwrap();
    assert_eq!(table, before, "preview_race must not mutate table");

    let recorded = table.record_race(&race).unwrap();
    assert_eq!(preview, recorded);
    assert_eq!(table.len(), 3);
}

#[test]
fn leaderboard_sorts_descending_and_breaks_ties_by_driver_id() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    table
        .set(
            30,
            DriverRating {
                rating: 1500.0,
                races: 2,
            },
        )
        .unwrap();
    table
        .set(
            10,
            DriverRating {
                rating: 1500.0,
                races: 5,
            },
        )
        .unwrap();
    table
        .set(
            20,
            DriverRating {
                rating: 1750.0,
                races: 9,
            },
        )
        .unwrap();
    table
        .set(
            5,
            DriverRating {
                rating: 1200.0,
                races: 1,
            },
        )
        .unwrap();

    let board = table.leaderboard();
    let ordered_ids: Vec<u32> = board.iter().map(|(id, _)| *id).collect();
    assert_eq!(ordered_ids, vec![20, 10, 30, 5]);
}

#[test]
fn set_rejects_non_finite_rating_and_preserves_existing_state() {
    let mut table = RatingTable::new(RatingConfig::default()).unwrap();
    table
        .set(
            1,
            DriverRating {
                rating: 1550.0,
                races: 3,
            },
        )
        .unwrap();
    let before = table.clone();

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            table.set(
                1,
                DriverRating {
                    rating: bad,
                    races: 4
                }
            ),
            Err(RatingError::NonFiniteRating)
        );
    }
    assert_eq!(table, before);
}

#[test]
fn multi_race_season_satisfies_k_weighted_zero_sum_and_tracks_race_counts() {
    let cfg = RatingConfig {
        k_factor: 24.0,
        scale: 400.0,
        initial: 1500.0,
        provisional_races: 2,
        provisional_k: 48.0,
    };
    let mut table = RatingTable::new(cfg).unwrap();
    // Pre-seed driver 1 as established; drivers 2..=5 start provisional.
    table
        .set(
            1,
            DriverRating {
                rating: 1650.0,
                races: 10,
            },
        )
        .unwrap();

    let schedule = [
        RaceResult::new(vec![1, 2, 3], vec![4]),
        RaceResult::new(vec![3, 1, 5], vec![2]),
        RaceResult::new(vec![5, 4, 2, 1], vec![3]),
        RaceResult::new(vec![2, 5, 1, 3, 4], vec![]),
    ];

    for race in &schedule {
        let ks: Vec<(u32, f64)> = race
            .order
            .iter()
            .chain(race.dnf.iter())
            .map(|&id| (id, table.effective_k(id)))
            .collect();
        let deltas = table.record_race(race).unwrap();

        // Even with mixed provisional/established K, sum(delta_i / K_i) == 0.
        let weighted_sum: f64 = ks.iter().map(|&(id, k)| deltas[&id] / k).sum();
        assert!(
            weighted_sum.abs() <= 1e-9,
            "k-weighted delta sum {weighted_sum} exceeded tolerance"
        );
    }

    assert_eq!(table.races_of(1), 14);
    assert_eq!(table.races_of(2), 4);
    assert_eq!(table.races_of(3), 4);
    assert_eq!(table.races_of(4), 3);
    assert_eq!(table.races_of(5), 3);

    // After race 3 everyone has >= 2 races, so race 4 is strictly zero-sum.
    let race5 = RaceResult::new(vec![4, 2, 1], vec![3, 5]);
    let deltas5 = table.record_race(&race5).unwrap();
    let sum5: f64 = deltas5.values().sum();
    assert!(sum5.abs() <= 1e-9);
}

#[test]
fn scale_parameter_controls_expected_score_sensitivity() {
    let narrow = RatingTable::new(RatingConfig {
        scale: 200.0,
        ..RatingConfig::default()
    })
    .unwrap();
    let wide = RatingTable::new(RatingConfig {
        scale: 800.0,
        ..RatingConfig::default()
    })
    .unwrap();

    let mut t_narrow = narrow;
    let mut t_wide = wide;
    for t in [&mut t_narrow, &mut t_wide] {
        t.set(
            1,
            DriverRating {
                rating: 1700.0,
                races: 5,
            },
        )
        .unwrap();
        t.set(
            2,
            DriverRating {
                rating: 1500.0,
                races: 5,
            },
        )
        .unwrap();
    }

    let e_narrow = t_narrow.expected_score(1, 2);
    let e_wide = t_wide.expected_score(1, 2);
    assert!(e_narrow > e_wide);
    assert!(e_wide > 0.5);
    assert_close(e_narrow, 10.0 / 11.0, 1e-12);
}

#[test]
fn rating_error_display_and_std_error_trait() {
    let errors = [
        RatingError::InvalidKFactor,
        RatingError::InvalidProvisionalK,
        RatingError::InvalidScale,
        RatingError::InvalidInitialRating,
        RatingError::NonFiniteRating,
        RatingError::TooFewParticipants,
        RatingError::DuplicateDriver(77),
    ];

    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let as_std_err: &dyn std::error::Error = &err;
        assert!(as_std_err.source().is_none());
    }
    assert!(RatingError::DuplicateDriver(77).to_string().contains("77"));
}
