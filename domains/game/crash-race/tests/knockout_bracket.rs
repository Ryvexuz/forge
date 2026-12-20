use crash_race::knockout_bracket::{Bracket, BracketError, Slot, seed_order};

fn get_match(bracket: &Bracket, id: usize) -> crash_race::knockout_bracket::Match {
    bracket
        .rounds
        .iter()
        .flatten()
        .copied()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("match {id} not found"))
}

fn simulate_with(bracket: &mut Bracket, pick_winner: impl Fn(u32, u32) -> u32) -> usize {
    let mut played = 0usize;
    while let Some(&id) = bracket.ready_matches().first() {
        let m = get_match(bracket, id);
        let (Slot::Seed(a), Slot::Seed(b)) = (m.a, m.b) else {
            panic!("ready match {id} does not have two resolved seeds");
        };
        let winner = pick_winner(a, b);
        bracket.report(id, winner).expect("report should succeed");
        played += 1;
    }
    played
}

#[test]
fn seed_order_2_exact() {
    assert_eq!(seed_order(2), vec![1, 2]);
}

#[test]
fn seed_order_4_exact() {
    assert_eq!(seed_order(4), vec![1, 4, 2, 3]);
}

#[test]
fn seed_order_8_exact() {
    assert_eq!(seed_order(8), vec![1, 8, 4, 5, 2, 7, 3, 6]);
}

#[test]
fn seed_order_16_exact() {
    assert_eq!(
        seed_order(16),
        vec![1, 16, 8, 9, 4, 13, 5, 12, 2, 15, 7, 10, 3, 14, 6, 11]
    );
}

#[test]
fn seed_order_invalid_sizes_fail_closed() {
    for bad in [0, 3, 5, 6, 7, 9, 12, 100, 1000, 1023, usize::MAX] {
        assert!(seed_order(bad).is_empty(), "expected empty for size {bad}");
    }
    assert_eq!(seed_order(1), vec![1]);
}

#[test]
fn seed_order_permutation_and_pair_sum_up_to_1024() {
    let mut size = 2usize;
    while size <= 1024 {
        let order = seed_order(size);
        assert_eq!(order.len(), size);

        let mut sorted = order.clone();
        sorted.sort_unstable();
        let expected: Vec<u32> = (1..=size as u32).collect();
        assert_eq!(sorted, expected, "not a permutation for size {size}");

        let target_sum = size as u32 + 1;
        for pair in order.as_chunks::<2>().0 {
            assert_eq!(
                pair[0] + pair[1],
                target_sum,
                "pair ({}, {}) did not sum to {target_sum} for size {size}",
                pair[0],
                pair[1]
            );
        }

        size *= 2;
    }
}

#[test]
fn seeds_1_and_2_in_opposite_halves_up_to_1024() {
    let mut size = 2usize;
    while size <= 1024 {
        let order = seed_order(size);
        let pos1 = order.iter().position(|&s| s == 1).unwrap();
        let pos2 = order.iter().position(|&s| s == 2).unwrap();
        let half = size / 2;
        assert_ne!(
            pos1 / half,
            pos2 / half,
            "seeds 1 and 2 in same half for size {size}"
        );
        size *= 2;
    }
}

#[test]
fn seeds_1_to_4_in_different_quarters_up_to_1024() {
    let mut size = 4usize;
    while size <= 1024 {
        let order = seed_order(size);
        let quarter = size / 4;
        let mut quarters: Vec<usize> = (1..=4u32)
            .map(|seed| order.iter().position(|&s| s == seed).unwrap() / quarter)
            .collect();
        quarters.sort_unstable();
        assert_eq!(
            quarters,
            vec![0, 1, 2, 3],
            "seeds 1..=4 not in distinct quarters for size {size}"
        );
        size *= 2;
    }
}

#[test]
fn exact_power_of_two_8_has_no_byes() {
    let b = Bracket::new(8).unwrap();
    assert_eq!(b.size, 8);
    assert_eq!(b.num_rounds(), 3);
    assert_eq!(b.champion(), None);

    let total_matches: usize = b.rounds.iter().map(Vec::len).sum();
    assert_eq!(total_matches, 7);

    for m in &b.rounds[0] {
        assert!(matches!(m.a, Slot::Seed(_)));
        assert!(matches!(m.b, Slot::Seed(_)));
        assert_eq!(m.winner, None);
    }
    assert_eq!(b.ready_matches(), vec![0, 1, 2, 3]);
}

#[test]
fn five_entrants_gives_three_byes_to_seeds_1_to_3() {
    let b = Bracket::new(5).unwrap();
    assert_eq!(b.size, 8);
    assert_eq!(b.num_rounds(), 3);

    let mut bye_recipients = Vec::new();
    for m in &b.rounds[0] {
        match (m.a, m.b) {
            (Slot::Seed(s), Slot::Bye) | (Slot::Bye, Slot::Seed(s)) => {
                assert_eq!(m.winner, Some(s));
                bye_recipients.push(s);
            }
            (Slot::Seed(_), Slot::Seed(_)) => {
                assert_eq!(m.winner, None);
            }
            other => panic!("unexpected round-0 slots: {other:?}"),
        }
    }
    bye_recipients.sort_unstable();
    assert_eq!(bye_recipients, vec![1, 2, 3]);

    // Round 1 match 4 has Seed(1) vs WinnerOf(1); match 5 has Seed(2) vs Seed(3).
    assert_eq!(get_match(&b, 4).a, Slot::Seed(1));
    assert_eq!(get_match(&b, 4).b, Slot::WinnerOf(1));
    assert_eq!(get_match(&b, 5).a, Slot::Seed(2));
    assert_eq!(get_match(&b, 5).b, Slot::Seed(3));
}

#[test]
fn two_entrants_single_final() {
    let mut b = Bracket::new(2).unwrap();
    assert_eq!(b.size, 2);
    assert_eq!(b.num_rounds(), 1);
    assert_eq!(b.rounds[0].len(), 1);
    assert_eq!(b.rounds[0][0].id, 0);
    assert_eq!(b.rounds[0][0].round, 0);
    assert_eq!(b.rounds[0][0].a, Slot::Seed(1));
    assert_eq!(b.rounds[0][0].b, Slot::Seed(2));
    assert_eq!(b.ready_matches(), vec![0]);
    assert_eq!(b.champion(), None);

    b.report(0, 2).unwrap();
    assert_eq!(b.champion(), Some(2));
    assert!(b.ready_matches().is_empty());
}

#[test]
fn num_rounds_for_all_entrants_2_to_1024() {
    for n in 2..=1024u32 {
        let b = Bracket::new(n).unwrap();
        let expected_size = (n as usize).next_power_of_two();
        let expected_rounds = expected_size.trailing_zeros() as usize;
        assert_eq!(b.size, expected_size, "size mismatch for n={n}");
        assert_eq!(
            b.num_rounds(),
            expected_rounds,
            "num_rounds mismatch for n={n}"
        );
    }
}

#[test]
fn match_ids_consecutive_round_major() {
    for n in [2u32, 3, 5, 8, 13, 17, 64, 1024] {
        let b = Bracket::new(n).unwrap();
        let mut expected_id = 0usize;
        for (round_idx, round) in b.rounds.iter().enumerate() {
            for m in round {
                assert_eq!(m.id, expected_id, "id mismatch for n={n}");
                assert_eq!(m.round, round_idx, "round mismatch for n={n}");
                expected_id += 1;
            }
        }
        assert_eq!(expected_id, b.size - 1);
    }
}

#[test]
fn ready_matches_initially_ascending() {
    assert_eq!(Bracket::new(2).unwrap().ready_matches(), vec![0]);
    assert_eq!(Bracket::new(4).unwrap().ready_matches(), vec![0, 1]);
    assert_eq!(Bracket::new(5).unwrap().ready_matches(), vec![1, 5]);
    assert_eq!(Bracket::new(6).unwrap().ready_matches(), vec![1, 3]);
    assert_eq!(Bracket::new(8).unwrap().ready_matches(), vec![0, 1, 2, 3]);
    assert_eq!(Bracket::new(9).unwrap().ready_matches(), vec![1, 9, 10, 11]);
}

#[test]
fn report_propagates_to_winner_of_slots() {
    let mut b = Bracket::new(4).unwrap();
    // Round 0: match 0 (1 vs 4), match 1 (2 vs 3). Round 1: match 2 (W(0) vs W(1)).
    assert_eq!(get_match(&b, 2).a, Slot::WinnerOf(0));
    assert_eq!(get_match(&b, 2).b, Slot::WinnerOf(1));

    b.report(0, 1).unwrap();
    assert_eq!(get_match(&b, 0).winner, Some(1));
    assert_eq!(get_match(&b, 2).a, Slot::Seed(1));
    assert_eq!(get_match(&b, 2).b, Slot::WinnerOf(1));
    assert_eq!(b.ready_matches(), vec![1]);

    b.report(1, 3).unwrap();
    assert_eq!(get_match(&b, 1).winner, Some(3));
    assert_eq!(get_match(&b, 2).b, Slot::Seed(3));
    assert_eq!(b.ready_matches(), vec![2]);

    b.report(2, 1).unwrap();
    assert_eq!(b.champion(), Some(1));
}

#[test]
fn report_not_ready_when_slots_unresolved() {
    let mut b = Bracket::new(8).unwrap();
    assert_eq!(b.report(4, 1), Err(BracketError::NotReady));
    assert_eq!(b.report(6, 1), Err(BracketError::NotReady));

    // Resolve only one feeder into match 4.
    b.report(0, 1).unwrap();
    assert_eq!(b.report(4, 1), Err(BracketError::NotReady));
    assert_eq!(get_match(&b, 4).winner, None);
}

#[test]
fn report_invalid_winner() {
    let mut b = Bracket::new(4).unwrap();
    assert_eq!(b.report(0, 2), Err(BracketError::InvalidWinner));
    assert_eq!(b.report(0, 3), Err(BracketError::InvalidWinner));
    assert_eq!(b.report(0, 0), Err(BracketError::InvalidWinner));
    assert_eq!(b.report(0, 999), Err(BracketError::InvalidWinner));
    assert_eq!(get_match(&b, 0).winner, None);
}

#[test]
fn report_already_decided_real_and_bye_matches() {
    let mut b = Bracket::new(5).unwrap();
    // Match 0 was auto-decided by bye for seed 1.
    assert_eq!(b.report(0, 1), Err(BracketError::AlreadyDecided));
    assert_eq!(b.report(0, 8), Err(BracketError::AlreadyDecided));

    // Real match 1 (4 vs 5).
    b.report(1, 4).unwrap();
    assert_eq!(b.report(1, 4), Err(BracketError::AlreadyDecided));
    assert_eq!(b.report(1, 5), Err(BracketError::AlreadyDecided));
}

#[test]
fn report_unknown_match() {
    let mut b = Bracket::new(4).unwrap();
    assert_eq!(b.report(3, 1), Err(BracketError::UnknownMatch));
    assert_eq!(b.report(100, 1), Err(BracketError::UnknownMatch));
    assert_eq!(b.report(usize::MAX, 1), Err(BracketError::UnknownMatch));
}

#[test]
fn top_seed_always_wins_gives_champion_1() {
    for n in [2u32, 3, 5, 8, 13, 16, 64, 1024] {
        let mut b = Bracket::new(n).unwrap();
        let played = simulate_with(&mut b, |a, c| a.min(c));
        assert_eq!(played, (n - 1) as usize);
        assert_eq!(b.champion(), Some(1), "expected champion 1 for n={n}");
        assert!(b.ready_matches().is_empty());
    }
}

#[test]
fn upset_path_lowest_seed_wins() {
    let mut b = Bracket::new(8).unwrap();
    // Always pick the worse (larger-numbered) seed.
    let played = simulate_with(&mut b, |a, c| a.max(c));
    assert_eq!(played, 7);
    assert_eq!(b.champion(), Some(8));

    // Custom upset path with 5 entrants: 5 beats 4, 5 beats 1, 3 beats 2, 5 beats 3.
    let mut b5 = Bracket::new(5).unwrap();
    assert_eq!(b5.champion(), None);
    b5.report(1, 5).unwrap();
    assert_eq!(b5.champion(), None);
    b5.report(4, 5).unwrap();
    assert_eq!(b5.champion(), None);
    b5.report(5, 3).unwrap();
    assert_eq!(b5.champion(), None);
    b5.report(6, 5).unwrap();
    assert_eq!(b5.champion(), Some(5));
}

#[test]
fn total_real_matches_equals_n_minus_1_for_all_2_to_64() {
    for n in 2..=64u32 {
        let mut b = Bracket::new(n).unwrap();
        let played = simulate_with(&mut b, |a, c| a.min(c));
        assert_eq!(
            played,
            (n - 1) as usize,
            "expected {} real matches for n={n}, got {played}",
            n - 1
        );
        assert!(b.champion().is_some());
        assert!(b.ready_matches().is_empty());
    }
}

#[test]
fn no_bye_vs_bye_and_byes_only_against_top_seeds_for_2_to_64() {
    for n in 2..=64u32 {
        let b = Bracket::new(n).unwrap();
        let expected_byes = b.size - n as usize;
        let mut bye_seeds = Vec::new();
        for m in &b.rounds[0] {
            assert_ne!(
                (m.a, m.b),
                (Slot::Bye, Slot::Bye),
                "bye vs bye occurred for n={n}"
            );
            match (m.a, m.b) {
                (Slot::Seed(s), Slot::Bye) | (Slot::Bye, Slot::Seed(s)) => bye_seeds.push(s),
                _ => {}
            }
        }
        bye_seeds.sort_unstable();
        let expected_recipients: Vec<u32> = (1..=expected_byes as u32).collect();
        assert_eq!(
            bye_seeds, expected_recipients,
            "bye seeds mismatch for n={n}"
        );
    }
}

#[test]
fn too_few_and_too_many_entrants() {
    assert_eq!(Bracket::new(0), Err(BracketError::TooFewEntrants));
    assert_eq!(Bracket::new(1), Err(BracketError::TooFewEntrants));
    assert_eq!(Bracket::new(1025), Err(BracketError::TooManyEntrants));
    assert_eq!(Bracket::new(2048), Err(BracketError::TooManyEntrants));
    assert_eq!(Bracket::new(u32::MAX), Err(BracketError::TooManyEntrants));
}

#[test]
fn determinism_and_error_display() {
    let mut b1 = Bracket::new(19).unwrap();
    let mut b2 = Bracket::new(19).unwrap();
    assert_eq!(b1, b2);

    let p1 = simulate_with(&mut b1, |a, c| if (a + c) % 2 == 0 { a } else { c });
    let p2 = simulate_with(&mut b2, |a, c| if (a + c) % 2 == 0 { a } else { c });
    assert_eq!(p1, p2);
    assert_eq!(b1, b2);
    assert_eq!(b1.champion(), b2.champion());

    let errors = [
        BracketError::TooFewEntrants,
        BracketError::TooManyEntrants,
        BracketError::UnknownMatch,
        BracketError::NotReady,
        BracketError::InvalidWinner,
        BracketError::AlreadyDecided,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
