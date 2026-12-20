//! Integration tests for `crash_race::lap_timer`.

use crash_race::lap_timer::{CrossEvent, LapError, LapTimer, LapTimerConfig};

fn cfg(checkpoint_count: u32, min_lap_ms: u64) -> LapTimerConfig {
    LapTimerConfig {
        checkpoint_count,
        min_lap_ms,
    }
}

fn drive_lap(timer: &mut LapTimer, sector_splits: &[u64], start_ms: u64) -> (CrossEvent, u64) {
    let mut now = start_ms;
    let n = sector_splits.len();
    assert!(n >= 1);
    for (idx, &split) in sector_splits[..n - 1].iter().enumerate() {
        now = now.checked_add(split).expect("timestamp overflow in test");
        let ev = timer
            .cross((idx + 1) as u32, now)
            .expect("valid intermediate crossing");
        assert_eq!(
            ev,
            CrossEvent::SectorComplete {
                sector: idx as u32,
                split_ms: split,
            }
        );
    }
    now = now
        .checked_add(sector_splits[n - 1])
        .expect("timestamp overflow in test");
    let ev = timer.cross(0, now).expect("valid finish crossing");
    (ev, now)
}

#[test]
fn zero_checkpoints_returns_error() {
    assert_eq!(LapTimer::new(cfg(0, 0)), Err(LapError::ZeroCheckpoints));
    assert_eq!(LapTimer::new(cfg(0, 5_000)), Err(LapError::ZeroCheckpoints));
}

#[test]
fn arming_requires_first_crossing_of_zero() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();

    // Non-zero crossings before arming are ignored.
    assert_eq!(timer.cross(1, 100), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(2, 200), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());
    assert_eq!(timer.best_lap(), None);

    // First crossing of checkpoint 0 arms the timer and returns Ignored.
    assert_eq!(timer.cross(0, 300), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());
    assert_eq!(timer.best_lap(), None);
    assert_eq!(timer.best_sectors(), vec![None, None, None]);
    assert_eq!(timer.theoretical_best(), None);

    // Subsequent crossing of checkpoint 1 completes sector 0 relative to arming time 300.
    assert_eq!(
        timer.cross(1, 1_300),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 1_000,
        })
    );
}

#[test]
fn single_full_lap_records_events_and_state() {
    let mut timer = LapTimer::new(cfg(3, 1_000)).unwrap();
    assert_eq!(timer.cross(0, 5_000), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 6_200),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 1_200,
        })
    );
    assert_eq!(
        timer.cross(2, 8_000),
        Ok(CrossEvent::SectorComplete {
            sector: 1,
            split_ms: 1_800,
        })
    );
    assert_eq!(
        timer.cross(0, 10_500),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 5_500,
            is_best: true,
        })
    );

    assert_eq!(timer.laps().len(), 1);
    let lap = &timer.laps()[0];
    assert_eq!(lap.lap, 1);
    assert_eq!(lap.total_ms, 5_500);
    assert_eq!(lap.sector_ms, vec![1_200, 1_800, 2_500]);
    assert_eq!(timer.best_lap(), Some(lap));
    assert_eq!(
        timer.best_sectors(),
        vec![Some(1_200), Some(1_800), Some(2_500)]
    );
    assert_eq!(timer.theoretical_best(), Some(5_500));
}

#[test]
fn sector_splits_sum_exactly_to_lap_total() {
    let mut timer = LapTimer::new(cfg(5, 0)).unwrap();
    let mut t = 10_000u64;
    assert_eq!(timer.cross(0, t), Ok(CrossEvent::Ignored));

    let lap_splits = [
        vec![1_111, 2_222, 3_333, 4_444, 5_555],
        vec![999, 1_001, 2_500, 3_750, 1_234],
        vec![0, 500, 0, 500, 1],
    ];
    for splits in &lap_splits {
        let (_, end) = drive_lap(&mut timer, splits, t);
        t = end;
    }

    for rec in timer.laps() {
        let sum: u64 = rec.sector_ms.iter().copied().sum();
        assert_eq!(sum, rec.total_ms, "sector sum mismatch on lap {}", rec.lap);
    }
}

#[test]
fn skipped_checkpoint_is_ignored() {
    let mut timer = LapTimer::new(cfg(4, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    // Skip cp 1 and hit cp 2, cp 3, then finish line 0: all ignored.
    assert_eq!(timer.cross(2, 1_000), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(3, 2_000), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(0, 3_000), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());

    // Now cross in correct order 1, 2, 3, 0; lap still spans from t=0.
    assert_eq!(
        timer.cross(1, 4_000),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 4_000,
        })
    );
    assert_eq!(
        timer.cross(2, 5_000),
        Ok(CrossEvent::SectorComplete {
            sector: 1,
            split_ms: 1_000,
        })
    );
    assert_eq!(
        timer.cross(3, 6_000),
        Ok(CrossEvent::SectorComplete {
            sector: 2,
            split_ms: 1_000,
        })
    );
    assert_eq!(
        timer.cross(0, 7_000),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 7_000,
            is_best: true,
        })
    );
}

#[test]
fn reverse_driving_is_ignored() {
    let mut timer = LapTimer::new(cfg(4, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    // Drive backwards: 3 -> 2 -> 1 (1 is actually the expected next checkpoint).
    assert_eq!(timer.cross(3, 1_000), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(2, 2_000), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 3_000),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 3_000,
        })
    );
    // Going back to 0 right after 1 is also ignored.
    assert_eq!(timer.cross(0, 4_000), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());
}

#[test]
fn repeated_checkpoint_is_ignored() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 100), Ok(CrossEvent::Ignored));
    // Repeat start/finish line immediately.
    assert_eq!(timer.cross(0, 150), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());

    assert_eq!(
        timer.cross(1, 1_100),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 1_000,
        })
    );
    // Repeat checkpoint 1 multiple times.
    assert_eq!(timer.cross(1, 1_200), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(1, 1_300), Ok(CrossEvent::Ignored));

    assert_eq!(
        timer.cross(2, 2_100),
        Ok(CrossEvent::SectorComplete {
            sector: 1,
            split_ms: 1_000,
        })
    );
    assert_eq!(timer.cross(2, 2_200), Ok(CrossEvent::Ignored));

    assert_eq!(
        timer.cross(0, 3_100),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 3_000,
            is_best: true,
        })
    );
    assert_eq!(timer.laps()[0].sector_ms, vec![1_000, 1_000, 1_000]);
}

#[test]
fn min_lap_rejection_ignores_too_short_lap() {
    let mut timer = LapTimer::new(cfg(3, 5_000)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 1_000),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 1_000,
        })
    );
    assert_eq!(
        timer.cross(2, 2_000),
        Ok(CrossEvent::SectorComplete {
            sector: 1,
            split_ms: 1_000,
        })
    );

    // Too short: 4_999 < 5_000.
    assert_eq!(timer.cross(0, 4_999), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());
    assert_eq!(timer.best_lap(), None);
    assert_eq!(timer.best_sectors(), vec![None, None, None]);

    // Exactly min_lap_ms is accepted and splits still sum to total_ms.
    assert_eq!(
        timer.cross(0, 5_000),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 5_000,
            is_best: true,
        })
    );
    assert_eq!(timer.laps()[0].sector_ms, vec![1_000, 1_000, 3_000]);
    assert_eq!(timer.laps()[0].total_ms, 5_000);
}

#[test]
fn min_lap_rejection_guards_single_checkpoint_line_jitter() {
    let mut timer = LapTimer::new(cfg(1, 10_000)).unwrap();
    assert_eq!(timer.cross(0, 1_000), Ok(CrossEvent::Ignored));
    // Line jitter right after crossing.
    assert_eq!(timer.cross(0, 1_010), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(0, 1_050), Ok(CrossEvent::Ignored));
    assert_eq!(timer.cross(0, 10_999), Ok(CrossEvent::Ignored));
    assert!(timer.laps().is_empty());

    // Real finish at 12_000 -> lap_ms = 11_000 from original start 1_000.
    assert_eq!(
        timer.cross(0, 12_000),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 11_000,
            is_best: true,
        })
    );
}

#[test]
fn best_lap_updates_only_when_strictly_faster() {
    let mut timer = LapTimer::new(cfg(2, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    let (ev1, t1) = drive_lap(&mut timer, &[2_000, 3_000], 0);
    assert_eq!(
        ev1,
        CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 5_000,
            is_best: true,
        }
    );

    let (ev2, t2) = drive_lap(&mut timer, &[2_500, 3_000], t1);
    assert_eq!(
        ev2,
        CrossEvent::LapComplete {
            lap: 2,
            lap_ms: 5_500,
            is_best: false,
        }
    );
    assert_eq!(timer.best_lap().unwrap().lap, 1);

    let (ev3, _t3) = drive_lap(&mut timer, &[1_800, 2_700], t2);
    assert_eq!(
        ev3,
        CrossEvent::LapComplete {
            lap: 3,
            lap_ms: 4_500,
            is_best: true,
        }
    );
    assert_eq!(timer.best_lap().unwrap().lap, 3);
    assert_eq!(timer.best_lap().unwrap().total_ms, 4_500);
}

#[test]
fn best_lap_tie_goes_to_earliest_lap() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    let (ev1, t1) = drive_lap(&mut timer, &[1_000, 2_000, 3_000], 0);
    assert_eq!(
        ev1,
        CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 6_000,
            is_best: true,
        }
    );

    // Same total_ms with different sector distribution.
    let (ev2, t2) = drive_lap(&mut timer, &[1_500, 1_500, 3_000], t1);
    assert_eq!(
        ev2,
        CrossEvent::LapComplete {
            lap: 2,
            lap_ms: 6_000,
            is_best: false,
        }
    );
    assert_eq!(timer.best_lap().unwrap().lap, 1);
    assert_eq!(
        timer.best_lap().unwrap().sector_ms,
        vec![1_000, 2_000, 3_000]
    );

    // Third lap also tied.
    let (ev3, _t3) = drive_lap(&mut timer, &[2_000, 2_000, 2_000], t2);
    assert_eq!(
        ev3,
        CrossEvent::LapComplete {
            lap: 3,
            lap_ms: 6_000,
            is_best: false,
        }
    );
    assert_eq!(timer.best_lap().unwrap().lap, 1);
}

#[test]
fn best_sectors_come_from_different_laps() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    let (_, t1) = drive_lap(&mut timer, &[1_000, 2_500, 3_500], 0); // 7000
    let (_, t2) = drive_lap(&mut timer, &[1_400, 1_800, 3_600], t1); // 6800 (best lap)
    let (_, _t3) = drive_lap(&mut timer, &[1_500, 2_600, 2_900], t2); // 7000

    assert_eq!(timer.best_lap().unwrap().lap, 2);
    assert_eq!(
        timer.best_sectors(),
        vec![Some(1_000), Some(1_800), Some(2_900)]
    );
    assert_eq!(timer.theoretical_best(), Some(5_700));
    assert!(timer.theoretical_best().unwrap() < timer.best_lap().unwrap().total_ms);
}

#[test]
fn theoretical_best_always_less_than_or_equal_to_best_lap() {
    let mut timer = LapTimer::new(cfg(4, 0)).unwrap();
    let mut t = 0u64;
    assert_eq!(timer.cross(0, t), Ok(CrossEvent::Ignored));
    assert_eq!(timer.theoretical_best(), None);

    let laps = [
        [2_000, 2_000, 2_000, 2_000],
        [1_500, 2_500, 2_000, 2_000],
        [1_800, 1_700, 1_900, 2_100],
        [1_600, 1_800, 1_500, 1_600],
    ];
    for splits in &laps {
        let (_, end) = drive_lap(&mut timer, splits, t);
        t = end;
        let theo = timer.theoretical_best().unwrap();
        let best = timer.best_lap().unwrap().total_ms;
        assert!(theo <= best, "theoretical {theo} > best {best}");
    }
    assert_eq!(timer.theoretical_best(), Some(6_300));
    assert_eq!(timer.best_lap().unwrap().total_ms, 6_500);
}

#[test]
fn live_delta_positive_negative_and_zero() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));

    // Best lap: s0=1000 (cum 1000), s1=2000 (cum 3000), s2=3000 (cum 6000).
    let (_, t1) = drive_lap(&mut timer, &[1_000, 2_000, 3_000], 0);
    assert_eq!(t1, 6_000);

    // At cp 1: faster by 150ms -> negative delta.
    assert_eq!(timer.live_delta_ms(1, t1 + 850), Some(-150));
    // At cp 1: on pace -> zero delta.
    assert_eq!(timer.live_delta_ms(1, t1 + 1_000), Some(0));
    // At cp 1: slower by 250ms -> positive delta.
    assert_eq!(timer.live_delta_ms(1, t1 + 1_250), Some(250));

    // At cp 2 (cumulative 3000).
    assert_eq!(timer.live_delta_ms(2, t1 + 2_700), Some(-300));
    assert_eq!(timer.live_delta_ms(2, t1 + 3_400), Some(400));

    // At finish line cp 0 (cumulative 6000).
    assert_eq!(timer.live_delta_ms(0, t1 + 5_500), Some(-500));
    assert_eq!(timer.live_delta_ms(0, t1 + 6_750), Some(750));
}

#[test]
fn live_delta_with_no_best_or_invalid_inputs_returns_none() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    // Unarmed, no best lap.
    assert_eq!(timer.live_delta_ms(0, 100), None);
    assert_eq!(timer.live_delta_ms(1, 100), None);

    // Armed, still no completed best lap.
    assert_eq!(timer.cross(0, 1_000), Ok(CrossEvent::Ignored));
    assert_eq!(timer.live_delta_ms(1, 2_000), None);
    assert_eq!(timer.live_delta_ms(2, 3_000), None);
    assert_eq!(timer.live_delta_ms(0, 4_000), None);

    // Complete one lap starting at 1_000.
    let (_, t1) = drive_lap(&mut timer, &[1_000, 2_000, 3_000], 1_000);
    assert_eq!(t1, 7_000);

    // Out-of-range checkpoint returns None.
    assert_eq!(timer.live_delta_ms(3, t1 + 1_000), None);
    assert_eq!(timer.live_delta_ms(u32::MAX, t1 + 1_000), None);

    // Timestamp before current lap_start_ms returns None.
    assert_eq!(timer.live_delta_ms(1, t1 - 1), None);
}

#[test]
fn live_delta_on_single_checkpoint_track() {
    let mut timer = LapTimer::new(cfg(1, 0)).unwrap();
    assert_eq!(timer.cross(0, 100), Ok(CrossEvent::Ignored));
    assert_eq!(timer.live_delta_ms(0, 500), None);

    assert_eq!(
        timer.cross(0, 5_100),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 5_000,
            is_best: true,
        })
    );
    assert_eq!(timer.live_delta_ms(0, 9_600), Some(-500));
    assert_eq!(timer.live_delta_ms(0, 10_100), Some(0));
    assert_eq!(timer.live_delta_ms(0, 10_900), Some(800));
}

#[test]
fn time_going_backwards_errors_without_mutation() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 1_000), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 2_500),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 1_500,
        })
    );

    let snapshot = timer.clone();
    assert_eq!(
        timer.cross(2, 2_499),
        Err(LapError::TimeWentBackwards {
            prev: 2_500,
            now: 2_499,
        })
    );
    assert_eq!(timer, snapshot);

    // Even an ignored crossing with backwards time must error without mutation.
    assert_eq!(
        timer.cross(0, 0),
        Err(LapError::TimeWentBackwards {
            prev: 2_500,
            now: 0,
        })
    );
    assert_eq!(timer, snapshot);

    // Valid continuation still completes the lap properly.
    assert_eq!(
        timer.cross(2, 4_000),
        Ok(CrossEvent::SectorComplete {
            sector: 1,
            split_ms: 1_500,
        })
    );
    assert_eq!(
        timer.cross(0, 6_000),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 5_000,
            is_best: true,
        })
    );
    assert_eq!(timer.laps()[0].sector_ms, vec![1_500, 1_500, 2_000]);
}

#[test]
fn time_going_backwards_before_arming_errors_without_mutation() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(1, 500), Ok(CrossEvent::Ignored));
    let snapshot = timer.clone();
    assert_eq!(
        timer.cross(0, 499),
        Err(LapError::TimeWentBackwards {
            prev: 500,
            now: 499,
        })
    );
    assert_eq!(timer, snapshot);
}

#[test]
fn checkpoint_out_of_range_errors_without_mutation() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 1_000), Ok(CrossEvent::Ignored));
    let snapshot = timer.clone();

    assert_eq!(
        timer.cross(3, 2_000),
        Err(LapError::CheckpointOutOfRange(3))
    );
    assert_eq!(
        timer.cross(99, 5_000),
        Err(LapError::CheckpointOutOfRange(99))
    );
    assert_eq!(
        timer.cross(u32::MAX, 9_000),
        Err(LapError::CheckpointOutOfRange(u32::MAX))
    );
    assert_eq!(timer, snapshot);

    // last_time_ms was not advanced to 9_000 by the invalid crossing.
    assert_eq!(
        timer.cross(1, 1_500),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 500,
        })
    );
}

#[test]
fn single_checkpoint_track_completes_multiple_laps() {
    let mut timer = LapTimer::new(cfg(1, 1_000)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(0, 4_000),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 4_000,
            is_best: true,
        })
    );
    assert_eq!(
        timer.cross(0, 7_500),
        Ok(CrossEvent::LapComplete {
            lap: 2,
            lap_ms: 3_500,
            is_best: true,
        })
    );
    assert_eq!(
        timer.cross(0, 11_000),
        Ok(CrossEvent::LapComplete {
            lap: 3,
            lap_ms: 3_500,
            is_best: false,
        })
    );

    assert_eq!(timer.laps().len(), 3);
    assert_eq!(timer.best_lap().unwrap().lap, 2);
    assert_eq!(timer.laps()[0].sector_ms, vec![4_000]);
    assert_eq!(timer.laps()[1].sector_ms, vec![3_500]);
    assert_eq!(timer.laps()[2].sector_ms, vec![3_500]);
    assert_eq!(timer.best_sectors(), vec![Some(3_500)]);
    assert_eq!(timer.theoretical_best(), Some(3_500));
}

#[test]
fn many_laps_are_deterministic_and_preserve_invariants() {
    let run_once = || {
        let mut timer = LapTimer::new(cfg(4, 1_000)).unwrap();
        let mut t = 0u64;
        assert_eq!(timer.cross(0, t), Ok(CrossEvent::Ignored));

        let mut x = 0x1234_5678_9abc_def0u64;
        let mut next_split = || {
            // Simple deterministic xorshift64 for reproducible pseudo-random splits.
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            500 + (x % 4_500)
        };

        for expected_lap in 1..=200u32 {
            let splits = [next_split(), next_split(), next_split(), next_split()];
            let (ev, end) = drive_lap(&mut timer, &splits, t);
            t = end;
            match ev {
                CrossEvent::LapComplete { lap, lap_ms, .. } => {
                    assert_eq!(lap, expected_lap);
                    assert_eq!(lap_ms, splits.iter().copied().sum::<u64>());
                }
                other => panic!("expected LapComplete, got {other:?}"),
            }

            let best = timer.best_lap().unwrap();
            let theo = timer.theoretical_best().unwrap();
            assert!(theo <= best.total_ms);
        }

        // Verify best_lap is the earliest global minimum.
        let min_total = timer.laps().iter().map(|l| l.total_ms).min().unwrap();
        let earliest_min = timer
            .laps()
            .iter()
            .find(|l| l.total_ms == min_total)
            .unwrap();
        assert_eq!(timer.best_lap(), Some(earliest_min));

        // Verify every lap's sectors sum exactly to its total_ms.
        for rec in timer.laps() {
            let sum: u64 = rec.sector_ms.iter().copied().sum();
            assert_eq!(sum, rec.total_ms);
        }
        timer
    };

    let a = run_once();
    let b = run_once();
    assert_eq!(a, b);
}

#[test]
fn u64_time_near_max_does_not_overflow() {
    let base = u64::MAX - 20_000;
    let mut timer = LapTimer::new(cfg(3, 1_000)).unwrap();
    assert_eq!(timer.cross(0, base), Ok(CrossEvent::Ignored));

    let (ev1, t1) = drive_lap(&mut timer, &[2_000, 3_000, 4_000], base);
    assert_eq!(
        ev1,
        CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 9_000,
            is_best: true,
        }
    );
    assert_eq!(t1, base + 9_000);

    let (ev2, t2) = drive_lap(&mut timer, &[1_900, 2_900, 6_200], t1);
    assert_eq!(
        ev2,
        CrossEvent::LapComplete {
            lap: 2,
            lap_ms: 11_000,
            is_best: false,
        }
    );
    assert_eq!(t2, u64::MAX);

    assert_eq!(timer.best_lap().unwrap().total_ms, 9_000);
    assert_eq!(timer.theoretical_best(), Some(8_800));
    assert_eq!(timer.live_delta_ms(0, u64::MAX), Some(-9_000));
}

#[test]
fn live_delta_saturates_for_extreme_u64_elapsed_differences() {
    let mut timer = LapTimer::new(cfg(1, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));
    // First lap lasts u64::MAX ms.
    assert_eq!(
        timer.cross(0, u64::MAX),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: u64::MAX,
            is_best: true,
        })
    );
    // Current lap elapsed = 0, reference = u64::MAX -> saturates to i64::MIN.
    assert_eq!(timer.live_delta_ms(0, u64::MAX), Some(i64::MIN));

    // Fresh timer with a tiny best lap and huge current elapsed -> saturates to i64::MAX.
    let mut timer2 = LapTimer::new(cfg(1, 0)).unwrap();
    assert_eq!(timer2.cross(0, 0), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer2.cross(0, 1),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 1,
            is_best: true,
        })
    );
    assert_eq!(timer2.live_delta_ms(0, u64::MAX), Some(i64::MAX));
}

#[test]
fn zero_duration_laps_allowed_when_min_lap_is_zero() {
    let mut timer = LapTimer::new(cfg(2, 0)).unwrap();
    assert_eq!(timer.cross(0, 500), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 500),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 0,
        })
    );
    assert_eq!(
        timer.cross(0, 500),
        Ok(CrossEvent::LapComplete {
            lap: 1,
            lap_ms: 0,
            is_best: true,
        })
    );
    assert_eq!(timer.laps()[0].sector_ms, vec![0, 0]);
    assert_eq!(timer.theoretical_best(), Some(0));
    assert_eq!(timer.live_delta_ms(0, 500), Some(0));
}

#[test]
fn incomplete_lap_does_not_pollute_best_sectors() {
    let mut timer = LapTimer::new(cfg(3, 0)).unwrap();
    assert_eq!(timer.cross(0, 0), Ok(CrossEvent::Ignored));
    assert_eq!(
        timer.cross(1, 500),
        Ok(CrossEvent::SectorComplete {
            sector: 0,
            split_ms: 500,
        })
    );
    assert_eq!(timer.best_sectors(), vec![None, None, None]);
    assert_eq!(timer.theoretical_best(), None);
}

#[test]
fn lap_error_display_messages_are_descriptive() {
    assert!(!LapError::ZeroCheckpoints.to_string().is_empty());
    assert!(
        LapError::TimeWentBackwards { prev: 20, now: 10 }
            .to_string()
            .contains("20")
    );
    assert!(LapError::CheckpointOutOfRange(7).to_string().contains('7'));
    // Ensure std::error::Error is implemented.
    let _: &dyn std::error::Error = &LapError::ZeroCheckpoints;
}
