use destruction::support_graph::{Bond, Island, SupportGraph, SupportGraphError};

#[test]
fn t01_single_anchored_chunk_forms_one_anchored_island() {
    let g = SupportGraph::new(1, &[0]).expect("valid graph");
    assert_eq!(
        g.islands(),
        vec![Island {
            chunks: vec![0],
            anchored: true,
        }]
    );
    assert!(g.detached().is_empty());
    assert_eq!(g.bond_count_alive(), 0);
    assert!(g.articulation_bonds().is_empty());
}

#[test]
fn t02_chain_anchored_at_one_end_has_no_detached_chunks() {
    let mut g = SupportGraph::new(5, &[0]).expect("valid graph");
    for i in 0..4u32 {
        let idx = g.add_bond(i, i + 1, 10.0, 2.0).expect("valid bond");
        assert_eq!(idx, i as usize);
    }
    assert!(g.detached().is_empty());
    assert_eq!(
        g.islands(),
        vec![Island {
            chunks: vec![0, 1, 2, 3, 4],
            anchored: true,
        }]
    );
}

#[test]
fn t03_breaking_middle_bond_detaches_far_half() {
    let mut g = SupportGraph::new(6, &[0]).expect("valid graph");
    for i in 0..5u32 {
        g.add_bond(i, i + 1, 10.0, 1.0).expect("valid bond");
    }
    g.break_bond(2).expect("break middle bond");
    assert_eq!(g.detached(), vec![3, 4, 5]);
    assert_eq!(
        g.islands(),
        vec![
            Island {
                chunks: vec![0, 1, 2],
                anchored: true,
            },
            Island {
                chunks: vec![3, 4, 5],
                anchored: false,
            },
        ]
    );
}

#[test]
fn t04_two_anchors_keep_chain_supported_after_one_break() {
    let mut g = SupportGraph::new(6, &[0, 5]).expect("valid graph");
    for i in 0..5u32 {
        g.add_bond(i, i + 1, 10.0, 1.0).expect("valid bond");
    }
    assert!(g.articulation_bonds().is_empty());
    g.break_bond(2).expect("break middle bond");
    assert!(g.detached().is_empty());
    assert_eq!(
        g.islands(),
        vec![
            Island {
                chunks: vec![0, 1, 2],
                anchored: true,
            },
            Island {
                chunks: vec![3, 4, 5],
                anchored: true,
            },
        ]
    );
}

#[test]
fn t05_bridge_detected_in_chain() {
    let mut g = SupportGraph::new(4, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 5.0, 1.0).expect("bond 0");
    let b1 = g.add_bond(1, 2, 5.0, 1.0).expect("bond 1");
    let b2 = g.add_bond(2, 3, 5.0, 1.0).expect("bond 2");
    assert_eq!(g.articulation_bonds(), vec![b0, b1, b2]);
}

#[test]
fn t06_cycle_has_no_bridges() {
    let mut g = SupportGraph::new(4, &[0]).expect("valid graph");
    g.add_bond(0, 1, 5.0, 1.0).expect("bond 0");
    g.add_bond(1, 2, 5.0, 1.0).expect("bond 1");
    g.add_bond(2, 3, 5.0, 1.0).expect("bond 2");
    g.add_bond(3, 0, 5.0, 1.0).expect("bond 3");
    assert!(g.articulation_bonds().is_empty());
}

#[test]
fn t07_apply_damage_breaks_bond_at_threshold() {
    let mut g = SupportGraph::new(2, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 10.0, 2.0).expect("bond 0");
    // impulse / area = 20.0 / 2.0 = 10.0 == strength -> breaks
    let broken = g.apply_damage(&[(b0, 20.0)]).expect("apply damage");
    assert_eq!(broken, vec![b0]);
    assert_eq!(g.detached(), vec![1]);
    assert_eq!(g.bond_count_alive(), 0);
}

#[test]
fn t08_damage_below_threshold_keeps_bond() {
    let mut g = SupportGraph::new(2, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 10.0, 2.0).expect("bond 0");
    let broken = g.apply_damage(&[(b0, 19.0)]).expect("apply damage");
    assert!(broken.is_empty());
    assert!(g.detached().is_empty());
    assert_eq!(g.bond_count_alive(), 1);
}

#[test]
fn t09_damage_is_cumulative() {
    let mut g = SupportGraph::new(2, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 10.0, 2.0).expect("bond 0");
    assert!(g.apply_damage(&[(b0, 8.0)]).expect("first hit").is_empty()); // remaining 6.0
    assert!(
        g.apply_damage(&[(b0, 10.0)])
            .expect("second hit")
            .is_empty()
    ); // remaining 1.0
    let broken = g.apply_damage(&[(b0, 2.0)]).expect("third hit"); // remaining 0.0
    assert_eq!(broken, vec![b0]);
    assert_eq!(g.detached(), vec![1]);

    // Multiple entries targeting the same bond in one call also accumulate.
    let mut g2 = SupportGraph::new(2, &[0]).expect("valid graph");
    let b = g2.add_bond(0, 1, 10.0, 1.0).expect("bond");
    let broken2 = g2
        .apply_damage(&[(b, 4.0), (b, 4.0), (b, 4.0)])
        .expect("cumulative single call");
    assert_eq!(broken2, vec![b]);
}

#[test]
fn t10_returned_broken_indices_are_sorted() {
    let mut g = SupportGraph::new(6, &[0]).expect("valid graph");
    for i in 0..5u32 {
        g.add_bond(i, i + 1, 1.0, 1.0).expect("bond");
    }
    let broken = g
        .apply_damage(&[(4, 2.0), (1, 2.0), (3, 0.5), (0, 1.0), (2, 5.0)])
        .expect("apply damage");
    assert_eq!(broken, vec![0, 1, 2, 4]);
}

#[test]
fn t11_islands_are_sorted_deterministically() {
    let mut g = SupportGraph::new(6, &[4]).expect("valid graph");
    // Add bonds in scrambled order across three disconnected islands:
    // {0, 3}, {1, 5}, {2, 4 (anchored)}.
    g.add_bond(5, 1, 10.0, 1.0).expect("bond");
    g.add_bond(4, 2, 10.0, 1.0).expect("bond");
    g.add_bond(3, 0, 10.0, 1.0).expect("bond");

    assert_eq!(
        g.islands(),
        vec![
            Island {
                chunks: vec![0, 3],
                anchored: false,
            },
            Island {
                chunks: vec![1, 5],
                anchored: false,
            },
            Island {
                chunks: vec![2, 4],
                anchored: true,
            },
        ]
    );
    assert_eq!(g.detached(), vec![0, 1, 3, 5]);
}

#[test]
fn t12_breaking_already_broken_bond_is_error() {
    let mut g = SupportGraph::new(2, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 5.0, 1.0).expect("bond");
    g.break_bond(b0).expect("first break");
    assert_eq!(g.break_bond(b0), Err(SupportGraphError::AlreadyBroken));

    // Also applies when broken via apply_damage.
    let mut g2 = SupportGraph::new(2, &[0]).expect("valid graph");
    let b = g2.add_bond(0, 1, 5.0, 1.0).expect("bond");
    assert_eq!(g2.apply_damage(&[(b, 5.0)]).expect("damage"), vec![b]);
    assert_eq!(g2.break_bond(b), Err(SupportGraphError::AlreadyBroken));
}

#[test]
fn t13_self_bond_is_rejected() {
    let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
    assert_eq!(
        g.add_bond(1, 1, 5.0, 1.0),
        Err(SupportGraphError::InvalidBond)
    );
    assert_eq!(g.bond_count_alive(), 0);
}

#[test]
fn t14_duplicate_pair_in_either_order_is_rejected() {
    let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
    assert_eq!(g.add_bond(2, 0, 5.0, 1.0), Ok(0));
    assert_eq!(
        g.add_bond(2, 0, 5.0, 1.0),
        Err(SupportGraphError::InvalidBond)
    );
    assert_eq!(
        g.add_bond(0, 2, 5.0, 1.0),
        Err(SupportGraphError::InvalidBond)
    );
    assert_eq!(g.bond_count_alive(), 1);
}

#[test]
fn t15_out_of_range_chunk_is_rejected() {
    assert_eq!(
        SupportGraph::new(0, &[]).err(),
        Some(SupportGraphError::Empty)
    );
    assert_eq!(
        SupportGraph::new(3, &[3]).err(),
        Some(SupportGraphError::InvalidChunk)
    );

    let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
    assert_eq!(
        g.add_bond(0, 3, 5.0, 1.0),
        Err(SupportGraphError::InvalidBond)
    );
    assert_eq!(
        g.add_bond(9, 1, 5.0, 1.0),
        Err(SupportGraphError::InvalidBond)
    );
}

#[test]
fn t16_invalid_strength_and_area_are_rejected() {
    let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
        assert_eq!(
            g.add_bond(0, 1, bad, 1.0),
            Err(SupportGraphError::InvalidParameter)
        );
        assert_eq!(
            g.add_bond(0, 1, 1.0, bad),
            Err(SupportGraphError::InvalidParameter)
        );
    }
    assert_eq!(g.bond_count_alive(), 0);
}

#[test]
fn t17_negative_or_non_finite_impulse_is_rejected_atomically() {
    let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
    let b0 = g.add_bond(0, 1, 10.0, 1.0).expect("bond 0");
    let b1 = g.add_bond(1, 2, 10.0, 1.0).expect("bond 1");

    for bad in [-0.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            g.apply_damage(&[(b0, 100.0), (b1, bad)]),
            Err(SupportGraphError::InvalidImpulse)
        );
    }
    // Earlier valid entry in the rejected batch must not have taken effect.
    assert_eq!(g.bond_count_alive(), 2);
    assert!(g.detached().is_empty());
}

#[test]
fn t18_unknown_bond_index_is_rejected() {
    let mut g = SupportGraph::new(2, &[0]).expect("valid graph");
    assert_eq!(g.break_bond(0), Err(SupportGraphError::UnknownBond));
    assert_eq!(
        g.apply_damage(&[(0, 1.0)]),
        Err(SupportGraphError::UnknownBond)
    );
    let b0 = g.add_bond(0, 1, 5.0, 1.0).expect("bond");
    assert_eq!(g.break_bond(b0 + 1), Err(SupportGraphError::UnknownBond));
    assert_eq!(
        g.apply_damage(&[(b0, 10.0), (b0 + 1, 1.0)]),
        Err(SupportGraphError::UnknownBond)
    );
    assert_eq!(g.bond_count_alive(), 1);
}

#[test]
fn t19_no_anchors_everything_is_detached() {
    let mut g = SupportGraph::new(4, &[]).expect("valid graph");
    g.add_bond(0, 1, 5.0, 1.0).expect("bond 0");
    g.add_bond(2, 3, 5.0, 1.0).expect("bond 1");
    assert_eq!(g.detached(), vec![0, 1, 2, 3]);
    assert!(g.articulation_bonds().is_empty());
}

#[test]
fn t20_ten_thousand_chunk_chain_bridge_finding_no_stack_overflow() {
    const N: usize = 10_000;
    let mut g = SupportGraph::new(N, &[0]).expect("valid graph");
    for i in 0..(N - 1) {
        let a = u32::try_from(i).expect("fits in u32");
        g.add_bond(a, a + 1, 10.0, 1.0).expect("valid bond");
    }

    let bridges = g.articulation_bonds();
    assert_eq!(bridges.len(), N - 1);
    assert_eq!(bridges[0], 0);
    assert_eq!(bridges[N - 2], N - 2);
    assert!(g.detached().is_empty());

    g.break_bond(5_000).expect("break mid chain");
    let detached = g.detached();
    assert_eq!(detached.len(), N - 5_001);
    assert_eq!(detached[0], 5_001);
    assert_eq!(
        *detached.last().expect("non-empty"),
        u32::try_from(N - 1).expect("fits in u32")
    );
}

#[test]
fn t21_alive_count_decrements() {
    let mut g = SupportGraph::new(4, &[0]).expect("valid graph");
    assert_eq!(g.bond_count_alive(), 0);
    let b0 = g.add_bond(0, 1, 5.0, 1.0).expect("bond 0");
    let b1 = g.add_bond(1, 2, 5.0, 1.0).expect("bond 1");
    let b2 = g.add_bond(2, 3, 5.0, 1.0).expect("bond 2");
    assert_eq!(g.bond_count_alive(), 3);

    g.break_bond(b2).expect("break b2");
    assert_eq!(g.bond_count_alive(), 2);

    assert_eq!(g.apply_damage(&[(b0, 2.0)]).expect("sub-threshold"), vec![]);
    assert_eq!(g.bond_count_alive(), 2);

    assert_eq!(g.apply_damage(&[(b0, 3.0)]).expect("break b0"), vec![b0]);
    assert_eq!(g.bond_count_alive(), 1);

    // Already broken bond in apply_damage is ignored and does not underflow alive count.
    assert_eq!(
        g.apply_damage(&[(b0, 10.0), (b2, 10.0)]).expect("repeat"),
        vec![]
    );
    assert_eq!(g.bond_count_alive(), 1);

    g.break_bond(b1).expect("break b1");
    assert_eq!(g.bond_count_alive(), 0);
}

#[test]
fn t22_cycle_with_tail_and_mixed_anchors_articulation_bonds() {
    // 0(A)-1-2-0 (cycle) with tail 2-3-4 and a separate unanchored pair 5-6.
    let mut g = SupportGraph::new(7, &[0]).expect("valid graph");
    g.add_bond(0, 1, 5.0, 1.0).expect("cycle 0");
    g.add_bond(1, 2, 5.0, 1.0).expect("cycle 1");
    g.add_bond(2, 0, 5.0, 1.0).expect("cycle 2");
    let tail0 = g.add_bond(2, 3, 5.0, 1.0).expect("tail 0");
    let tail1 = g.add_bond(3, 4, 5.0, 1.0).expect("tail 1");
    g.add_bond(5, 6, 5.0, 1.0).expect("unanchored pair");

    assert_eq!(g.articulation_bonds(), vec![tail0, tail1]);
    assert_eq!(g.detached(), vec![5, 6]);

    // Anchoring 0 and 2 keeps 0-1 and 1-2 safe; only 2-3 and 3-4 detach chunks.
    let mut g2 = SupportGraph::new(5, &[0, 2]).expect("valid graph");
    g2.add_bond(0, 1, 5.0, 1.0).expect("b0");
    g2.add_bond(1, 2, 5.0, 1.0).expect("b1");
    let b2 = g2.add_bond(2, 3, 5.0, 1.0).expect("b2");
    let b3 = g2.add_bond(3, 4, 5.0, 1.0).expect("b3");
    assert_eq!(g2.articulation_bonds(), vec![b2, b3]);
}

#[test]
fn t23_bond_struct_and_error_trait_contract() {
    let bond = Bond {
        a: 0,
        b: 1,
        strength: 2.5,
        area: 0.5,
    };
    assert_eq!(bond.a, 0);
    assert_eq!(bond.b, 1);

    let errors = [
        SupportGraphError::Empty,
        SupportGraphError::InvalidChunk,
        SupportGraphError::InvalidBond,
        SupportGraphError::InvalidParameter,
        SupportGraphError::InvalidImpulse,
        SupportGraphError::UnknownBond,
        SupportGraphError::AlreadyBroken,
    ];
    for err in errors {
        let dyn_err: &dyn std::error::Error = &err;
        assert!(!dyn_err.to_string().is_empty());
    }
}
