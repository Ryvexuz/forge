use eda_pcb::placement_anneal::{
    AnnealSchedule, CostModel, CostWeights, PlaceComponent, PlaceNet, PlaceProblem, Placement,
    PlacementError, Rect, XorShift64Star, anneal, cost, legalize,
};

fn comp(id: &str, w: f64, h: f64) -> PlaceComponent {
    PlaceComponent {
        id: id.to_string(),
        w,
        h,
        fixed: None,
        allow_rotate: false,
    }
}

fn fixed(id: &str, w: f64, h: f64, at: [f64; 2]) -> PlaceComponent {
    PlaceComponent {
        fixed: Some(at),
        ..comp(id, w, h)
    }
}

fn net(pins: &[(usize, [f64; 2])], weight: f64) -> PlaceNet {
    PlaceNet {
        pins: pins.to_vec(),
        weight,
    }
}

fn board(w: f64, h: f64) -> Rect {
    Rect::new(0.0, 0.0, w, h)
}

fn schedule(seed: u64) -> AnnealSchedule {
    AnnealSchedule {
        t0: 10.0,
        alpha: 0.9,
        iters_per_temp: 200,
        t_min: 0.01,
        seed,
    }
}

/// A mixed problem: fixed connector, rotatable parts, same-size pairs, a keepout.
fn mixed_problem() -> PlaceProblem {
    let mut comps = vec![
        fixed("J1", 4.0, 2.0, [2.0, 10.0]),
        comp("U1", 4.0, 4.0),
        comp("U2", 4.0, 4.0),
        comp("R1", 1.0, 2.0),
        comp("R2", 1.0, 2.0),
        comp("C1", 3.0, 1.0),
    ];
    comps[5].allow_rotate = true;
    comps[3].allow_rotate = true;
    let nets = vec![
        net(&[(0, [1.5, 0.0]), (1, [-2.0, 1.0]), (3, [0.0, 0.5])], 1.0),
        net(&[(1, [2.0, 0.0]), (2, [-2.0, 0.0])], 2.0),
        net(&[(2, [0.0, -2.0]), (4, [0.0, 1.0]), (5, [1.5, 0.0])], 0.5),
        net(&[(3, [0.0, -1.0]), (4, [0.0, -1.0])], 1.0),
    ];
    PlaceProblem::new(
        board(20.0, 20.0),
        vec![Rect::new(14.0, 14.0, 4.0, 4.0)],
        comps,
        nets,
    )
}

fn arbitrary_placement(n: usize, seed: u64) -> Placement {
    let mut rng = XorShift64Star::new(seed);
    Placement {
        pos: (0..n)
            .map(|_| [rng.next_f64() * 24.0 - 2.0, rng.next_f64() * 24.0 - 2.0])
            .collect(),
        rot: (0..n).map(|_| (rng.next_u64() % 4) as u8).collect(),
    }
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * (1.0 + a.abs().max(b.abs()))
}

// ---------------------------------------------------------------- HPWL / cost

#[test]
fn hpwl_two_pin_hand_case() {
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![comp("A", 1.0, 1.0), comp("B", 1.0, 1.0)],
        vec![net(&[(0, [0.0, 0.0]), (1, [0.0, 0.0])], 1.0)],
    );
    let pl = Placement {
        pos: vec![[1.0, 1.0], [4.0, 5.0]],
        rot: vec![0, 0],
    };
    let c = cost(&p, &pl).unwrap();
    assert_eq!(c.hpwl, 7.0);
    assert_eq!(c.overlap, 0.0);
    assert_eq!(c.keepout, 0.0);
    assert_eq!(c.boundary, 0.0);
    assert_eq!(c.total, 7.0);
}

#[test]
fn hpwl_multi_pin_weighted_with_offsets() {
    let p = PlaceProblem::new(
        board(20.0, 20.0),
        vec![],
        vec![
            comp("A", 2.0, 2.0),
            comp("B", 2.0, 2.0),
            comp("C", 2.0, 2.0),
        ],
        vec![
            net(&[(0, [1.0, 0.0]), (1, [-1.0, 0.5]), (2, [0.0, -1.0])], 2.0),
            net(&[(0, [0.0, 0.0]), (2, [0.0, 0.0])], 0.5),
        ],
    );
    let pl = Placement {
        pos: vec![[2.0, 2.0], [10.0, 4.0], [6.0, 12.0]],
        rot: vec![0, 0, 0],
    };
    // Net 0 pins: (3,2), (9,4.5), (6,11) -> dx 6, dy 9 -> 15 * 2 = 30.
    // Net 1 pins: (2,2), (6,12) -> dx 4, dy 10 -> 14 * 0.5 = 7.
    let c = cost(&p, &pl).unwrap();
    assert_eq!(c.hpwl, 37.0);
}

#[test]
fn rotation_rotates_pin_offsets_and_footprint() {
    let p = PlaceProblem::new(
        board(20.0, 20.0),
        vec![],
        vec![comp("A", 4.0, 1.0), comp("B", 1.0, 1.0)],
        vec![net(&[(0, [2.0, 0.0]), (1, [0.0, 0.0])], 1.0)],
    );
    // rot 1: offset (2,0) -> (0,2); pin at (5,7); B at (5,10): hpwl 3.
    let pl = Placement {
        pos: vec![[5.0, 5.0], [5.0, 10.0]],
        rot: vec![1, 0],
    };
    assert_eq!(cost(&p, &pl).unwrap().hpwl, 3.0);
    // Rotated A spans y in [3,7]; B at (5,7) overlaps 1 x 0.5.
    let pl2 = Placement {
        pos: vec![[5.0, 5.0], [5.0, 7.0]],
        rot: vec![1, 0],
    };
    assert_eq!(cost(&p, &pl2).unwrap().overlap, 0.5);
}

#[test]
fn penalty_terms_hand_case() {
    let mut p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![Rect::new(8.0, 8.0, 2.0, 2.0)],
        vec![
            comp("A", 2.0, 2.0),
            comp("B", 2.0, 2.0),
            comp("C", 2.0, 2.0),
        ],
        vec![],
    );
    p.weights = CostWeights {
        overlap: 3.0,
        keepout: 5.0,
        boundary: 7.0,
    };
    let pl = Placement {
        // A/B overlap 1x2 = 2; C spans [8,10]^2: inside the board, keepout 2x2 = 4.
        pos: vec![[2.0, 2.0], [3.0, 2.0], [9.0, 9.0]],
        rot: vec![0, 0, 0],
    };
    let c = cost(&p, &pl).unwrap();
    assert_eq!(c.overlap, 2.0);
    assert_eq!(c.keepout, 4.0);
    assert_eq!(c.boundary, 0.0);
    assert_eq!(c.total, 3.0 * 2.0 + 5.0 * 4.0);

    // Move C so it hangs 1 unit past the left edge: outside area = 1 x 2 = 2.
    let pl2 = Placement {
        pos: vec![[2.0, 2.0], [6.0, 2.0], [0.0, 6.0]],
        rot: vec![0, 0, 0],
    };
    let c2 = cost(&p, &pl2).unwrap();
    assert_eq!(c2.overlap, 0.0);
    assert_eq!(c2.boundary, 2.0);
    assert_eq!(c2.total, 14.0);
}

#[test]
fn abutting_components_have_zero_overlap() {
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![comp("A", 2.0, 2.0), comp("B", 2.0, 2.0)],
        vec![],
    );
    let pl = Placement {
        pos: vec![[1.0, 1.0], [3.0, 1.0]],
        rot: vec![0, 0],
    };
    assert_eq!(cost(&p, &pl).unwrap().overlap, 0.0);
}

// ---------------------------------------------------------------- incremental deltas

#[test]
fn delta_move_matches_full_recompute() {
    let p = mixed_problem();
    let model = CostModel::new(&p).unwrap();
    let mut rng = XorShift64Star::new(99);
    for trial in 0..200u64 {
        let pl = arbitrary_placement(p.comps.len(), trial);
        let idx = rng.below(p.comps.len());
        let pos = [rng.next_f64() * 24.0 - 2.0, rng.next_f64() * 24.0 - 2.0];
        let rot = (rng.next_u64() % 4) as u8;
        let before = model.breakdown(&pl).unwrap().total;
        let mut after_pl = pl.clone();
        after_pl.pos[idx] = pos;
        after_pl.rot[idx] = rot;
        let after = model.breakdown(&after_pl).unwrap().total;
        let delta = model.delta_move(&pl, idx, pos, rot).unwrap();
        assert!(
            approx(delta, after - before),
            "trial {trial}: {delta} vs {}",
            after - before
        );
    }
}

#[test]
fn delta_swap_matches_full_recompute() {
    let p = mixed_problem();
    let model = CostModel::new(&p).unwrap();
    let mut rng = XorShift64Star::new(7);
    for trial in 0..200u64 {
        let pl = arbitrary_placement(p.comps.len(), 1000 + trial);
        let a = rng.below(p.comps.len());
        let mut b = rng.below(p.comps.len());
        if b == a {
            b = (a + 1) % p.comps.len();
        }
        let before = model.breakdown(&pl).unwrap().total;
        let mut after_pl = pl.clone();
        after_pl.pos.swap(a, b);
        let after = model.breakdown(&after_pl).unwrap().total;
        let delta = model.delta_swap(&pl, a, b).unwrap();
        assert!(
            approx(delta, after - before),
            "trial {trial}: {delta} vs {}",
            after - before
        );
    }
}

#[test]
fn delta_rejects_bad_arguments() {
    let p = mixed_problem();
    let model = CostModel::new(&p).unwrap();
    let pl = arbitrary_placement(p.comps.len(), 1);
    assert_eq!(
        model.delta_move(&pl, 99, [0.0, 0.0], 0),
        Err(PlacementError::BadIndex { index: 99 })
    );
    assert_eq!(
        model.delta_move(&pl, 1, [f64::NAN, 0.0], 0),
        Err(PlacementError::BadPosition { index: 1 })
    );
    assert_eq!(
        model.delta_move(&pl, 1, [0.0, 0.0], 4),
        Err(PlacementError::BadRotation { index: 1 })
    );
    assert_eq!(
        model.delta_swap(&pl, 2, 2),
        Err(PlacementError::SelfSwap { index: 2 })
    );
}

// ---------------------------------------------------------------- annealing

#[test]
fn fixed_parts_never_move() {
    let p = mixed_problem();
    for seed in [1u64, 2, 3] {
        let (pl, _) = anneal(&p, &schedule(seed)).unwrap();
        assert_eq!(pl.pos[0], [2.0, 10.0]);
        assert_eq!(pl.rot[0], 0);
    }
}

#[test]
fn non_rotatable_parts_keep_rotation_zero() {
    let p = mixed_problem();
    let (pl, _) = anneal(&p, &schedule(11)).unwrap();
    for (i, c) in p.comps.iter().enumerate() {
        if !c.allow_rotate {
            assert_eq!(pl.rot[i], 0, "component {}", c.id);
        }
    }
}

#[test]
fn identical_seed_gives_identical_result() {
    let p = mixed_problem();
    let (a, sa) = anneal(&p, &schedule(42)).unwrap();
    let (b, sb) = anneal(&p, &schedule(42)).unwrap();
    assert_eq!(a, b);
    assert_eq!(sa, sb);
    for (x, y) in a.pos.iter().zip(&b.pos) {
        assert_eq!(x[0].to_bits(), y[0].to_bits());
        assert_eq!(x[1].to_bits(), y[1].to_bits());
    }
}

#[test]
fn different_seed_gives_different_result() {
    let p = mixed_problem();
    let (a, _) = anneal(&p, &schedule(1)).unwrap();
    let (b, _) = anneal(&p, &schedule(2)).unwrap();
    assert_ne!(a.pos, b.pos);
}

#[test]
fn two_component_net_converges_to_adjacency() {
    let p = PlaceProblem::new(
        board(20.0, 20.0),
        vec![],
        vec![comp("A", 2.0, 2.0), comp("B", 2.0, 2.0)],
        vec![net(&[(0, [0.0, 0.0]), (1, [0.0, 0.0])], 1.0)],
    );
    let sched = AnnealSchedule {
        t0: 5.0,
        alpha: 0.9,
        iters_per_temp: 300,
        t_min: 0.001,
        seed: 5,
    };
    let (pl, stats) = anneal(&p, &sched).unwrap();
    assert!(stats.best.overlap < 0.05, "overlap {}", stats.best.overlap);
    let dx = (pl.pos[0][0] - pl.pos[1][0]).abs();
    let dy = (pl.pos[0][1] - pl.pos[1][1]).abs();
    // Adjacent squares: centres 2 apart along one axis, nearly aligned on the other.
    assert!(dx.max(dy) >= 1.95 && dx.max(dy) <= 2.3, "dx {dx} dy {dy}");
    assert!(dx.min(dy) <= 0.3, "dx {dx} dy {dy}");
    assert!(stats.best.hpwl <= 2.5, "hpwl {}", stats.best.hpwl);
    assert_eq!(stats.best.boundary, 0.0);
}

#[test]
fn best_cost_trace_is_monotone_and_improves() {
    let p = mixed_problem();
    let (pl, stats) = anneal(&p, &schedule(3)).unwrap();
    assert_eq!(stats.best_trace.len(), stats.temperature_steps);
    for w in stats.best_trace.windows(2) {
        assert!(w[1] <= w[0], "trace increased: {} -> {}", w[0], w[1]);
    }
    let last = *stats.best_trace.last().unwrap();
    assert!(last <= stats.initial_cost);
    assert!(stats.best.total < stats.initial_cost);
    assert!(approx(stats.best.total, last));
    assert_eq!(cost(&p, &pl).unwrap(), stats.best);
}

#[test]
fn stats_count_iterations() {
    let p = mixed_problem();
    let s = schedule(4);
    let (_, stats) = anneal(&p, &s).unwrap();
    // 10 * 0.9^k > 0.01  <=>  k < 65.56 -> 66 levels.
    assert_eq!(stats.temperature_steps, 66);
    assert_eq!(stats.iterations, 66 * s.iters_per_temp as u64);
    assert!(stats.accepted > 0 && stats.accepted <= stats.iterations);
}

#[test]
fn annealed_mixed_problem_respects_board_and_keepout() {
    let p = mixed_problem();
    let (pl, stats) = anneal(&p, &schedule(8)).unwrap();
    assert_eq!(stats.best.boundary, 0.0);
    assert!(stats.best.keepout < 0.5, "keepout {}", stats.best.keepout);
    assert!(stats.best.overlap < 0.5, "overlap {}", stats.best.overlap);
    assert_eq!(pl.pos.len(), p.comps.len());
}

#[test]
fn all_fixed_problem_returns_fixed_placement() {
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![
            fixed("A", 2.0, 2.0, [1.0, 1.0]),
            fixed("B", 2.0, 2.0, [5.0, 5.0]),
        ],
        vec![net(&[(0, [0.0, 0.0]), (1, [0.0, 0.0])], 1.0)],
    );
    let (pl, stats) = anneal(&p, &schedule(1)).unwrap();
    assert_eq!(pl.pos, vec![[1.0, 1.0], [5.0, 5.0]]);
    assert_eq!(stats.iterations, 0);
    assert_eq!(stats.best.hpwl, 8.0);
}

#[test]
fn oversized_part_is_rotated_to_fit() {
    let p = PlaceProblem::new(
        board(4.0, 12.0),
        vec![],
        vec![PlaceComponent {
            allow_rotate: true,
            ..comp("L", 10.0, 2.0)
        }],
        vec![],
    );
    let (pl, stats) = anneal(&p, &schedule(2)).unwrap();
    assert_eq!(pl.rot[0] % 2, 1);
    assert_eq!(stats.best.boundary, 0.0);
}

// ---------------------------------------------------------------- legalization

#[test]
fn legalization_yields_zero_overlap() {
    let p = mixed_problem();
    // Everything piled at the same spot.
    let pl = Placement {
        pos: vec![[2.0, 10.0]; p.comps.len()],
        rot: vec![0; p.comps.len()],
    };
    let legal = legalize(&p, &pl, 0.5).unwrap();
    let c = cost(&p, &legal).unwrap();
    assert_eq!(c.overlap, 0.0);
    assert_eq!(c.keepout, 0.0);
    assert_eq!(c.boundary, 0.0);
    assert_eq!(legal.pos[0], [2.0, 10.0]);
}

#[test]
fn legalization_after_anneal_is_clean_and_keeps_legal_parts() {
    let p = mixed_problem();
    let (pl, _) = anneal(&p, &schedule(21)).unwrap();
    let legal = legalize(&p, &pl, 0.25).unwrap();
    let c = cost(&p, &legal).unwrap();
    assert_eq!((c.overlap, c.keepout, c.boundary), (0.0, 0.0, 0.0));
    // Idempotent: a legal placement is left untouched.
    assert_eq!(legalize(&p, &legal, 0.25).unwrap(), legal);
}

#[test]
fn legalization_rejects_overlapping_fixed_parts_and_bad_grid() {
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![
            fixed("A", 2.0, 2.0, [2.0, 2.0]),
            fixed("B", 2.0, 2.0, [3.0, 2.0]),
        ],
        vec![],
    );
    let pl = Placement {
        pos: vec![[2.0, 2.0], [3.0, 2.0]],
        rot: vec![0, 0],
    };
    assert_eq!(
        legalize(&p, &pl, 1.0),
        Err(PlacementError::FixedOverlap { a: 0, b: 1 })
    );
    let ok = mixed_problem();
    let opl = arbitrary_placement(ok.comps.len(), 3);
    assert_eq!(legalize(&ok, &opl, 0.0), Err(PlacementError::BadGrid));
    assert_eq!(legalize(&ok, &opl, f64::NAN), Err(PlacementError::BadGrid));
    assert_eq!(legalize(&ok, &opl, 1e-6), Err(PlacementError::GridTooFine));
}

#[test]
fn legalization_reports_failure_when_no_site_exists() {
    // Board fully covered by a keepout except a 1x1 corner; a 2x2 part cannot fit.
    let p = PlaceProblem::new(
        board(5.0, 5.0),
        vec![Rect::new(1.0, 0.0, 4.0, 5.0), Rect::new(0.0, 1.0, 1.0, 4.0)],
        vec![comp("A", 2.0, 2.0)],
        vec![],
    );
    let pl = Placement {
        pos: vec![[1.0, 1.0]],
        rot: vec![0],
    };
    assert_eq!(
        legalize(&p, &pl, 0.5),
        Err(PlacementError::LegalizationFailed { index: 0 })
    );
}

#[test]
fn legalization_rejects_fixed_part_in_keepout() {
    // HR-G2306: a fixed part intruding into a keepout must fail closed instead
    // of returning a placement with non-zero keepout intrusion.
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![Rect::new(8.0, 8.0, 2.0, 2.0), Rect::new(2.0, 2.0, 2.0, 2.0)],
        vec![comp("M", 1.0, 1.0), fixed("F", 2.0, 2.0, [4.0, 4.0])],
        vec![],
    );
    let pl = Placement {
        pos: vec![[7.0, 1.0], [4.0, 4.0]],
        rot: vec![0, 0],
    };
    assert!(cost(&p, &pl).unwrap().keepout > 0.0);
    assert_eq!(
        legalize(&p, &pl, 0.5),
        Err(PlacementError::FixedKeepout {
            index: 1,
            keepout: 1
        })
    );
    // Merely abutting a keepout is legal.
    let mut abut = p.clone();
    abut.comps[1].fixed = Some([5.0, 5.0]);
    let apl = Placement {
        pos: vec![[7.0, 1.0], [5.0, 5.0]],
        rot: vec![0, 0],
    };
    let legal = legalize(&abut, &apl, 0.5).unwrap();
    assert_eq!(cost(&abut, &legal).unwrap().keepout, 0.0);
}

// ---------------------------------------------------------------- validation

fn expect_err(p: &PlaceProblem, err: PlacementError) {
    assert_eq!(anneal(p, &schedule(1)).map(|_| ()), Err(err.clone()));
    let pl = Placement {
        pos: vec![[1.0, 1.0]; p.comps.len()],
        rot: vec![0; p.comps.len()],
    };
    assert_eq!(cost(p, &pl).map(|_| ()), Err(err));
}

#[test]
fn rejects_non_positive_and_non_finite_sizes() {
    for (w, h) in [
        (0.0, 1.0),
        (-1.0, 1.0),
        (1.0, f64::NAN),
        (f64::INFINITY, 1.0),
    ] {
        let p = PlaceProblem::new(board(10.0, 10.0), vec![], vec![comp("A", w, h)], vec![]);
        expect_err(&p, PlacementError::InvalidSize { index: 0 });
    }
    let p = PlaceProblem::new(board(0.0, 10.0), vec![], vec![comp("A", 1.0, 1.0)], vec![]);
    expect_err(&p, PlacementError::InvalidBoard);
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![Rect::new(0.0, 0.0, f64::NAN, 1.0)],
        vec![comp("A", 1.0, 1.0)],
        vec![],
    );
    expect_err(&p, PlacementError::InvalidKeepout { index: 0 });
}

#[test]
fn rejects_board_too_small_for_total_area() {
    let p = PlaceProblem::new(
        board(4.0, 4.0),
        vec![],
        vec![comp("A", 3.0, 3.0), comp("B", 3.0, 3.0)],
        vec![],
    );
    expect_err(
        &p,
        PlacementError::BoardTooSmall {
            component_area: 18.0,
            board_area: 16.0,
        },
    );
    let p = PlaceProblem::new(board(4.0, 12.0), vec![], vec![comp("L", 10.0, 2.0)], vec![]);
    expect_err(&p, PlacementError::ComponentTooLarge { index: 0 });
}

#[test]
fn rejects_board_and_keepouts_whose_extent_overflows() {
    // HR-G2306: finite corner + size whose far corner or area overflows f64.
    let tiny = vec![comp("A", 1e-12, 1e-12)];
    for b in [
        Rect::new(1e308, 0.0, 1e308, 1e-10),
        Rect::new(0.0, 1e308, 1e-10, 1e308),
        Rect::new(0.0, 0.0, 1e200, 1e200),
    ] {
        let p = PlaceProblem::new(b, vec![], tiny.clone(), vec![]);
        expect_err(&p, PlacementError::InvalidBoard);
    }
    for k in [
        Rect::new(1e308, 0.0, 1e308, 1.0),
        Rect::new(0.0, 1e308, 1.0, 1e308),
        Rect::new(0.0, 0.0, 1e200, 1e200),
    ] {
        let p = PlaceProblem::new(board(10.0, 10.0), vec![k], tiny.clone(), vec![]);
        expect_err(&p, PlacementError::InvalidKeepout { index: 0 });
    }
}

#[test]
fn zero_weight_net_with_huge_span_costs_zero() {
    // HR-G2306: opposite 1e308 offsets give an infinite span; a zero weight
    // must contribute exactly 0 instead of `0 * inf = NaN`.
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![comp("A", 1.0, 1.0), comp("B", 1.0, 1.0)],
        vec![
            net(&[(0, [-1e308, 0.0]), (1, [1e308, 0.0])], 0.0),
            net(&[(0, [0.0, 0.0]), (1, [0.0, 0.0])], 1.0),
        ],
    );
    let pl = Placement {
        pos: vec![[2.0, 2.0], [6.0, 2.0]],
        rot: vec![0, 0],
    };
    let c = cost(&p, &pl).unwrap();
    assert_eq!(c.hpwl, 4.0);
    assert_eq!(c.total, 4.0);
    let model = CostModel::new(&p).unwrap();
    assert_eq!(model.delta_move(&pl, 1, [3.0, 2.0], 0), Ok(-3.0));
    let (best, stats) = anneal(&p, &schedule(5)).unwrap();
    assert!(stats.initial_cost.is_finite());
    assert!(stats.best_trace.iter().all(|v| v.is_finite()));
    assert!(stats.best.total.is_finite());
    assert_eq!(cost(&p, &best).unwrap(), stats.best);
}

#[test]
fn overflowing_pin_coordinates_fail_closed() {
    // HR-G2306: finite position + finite offset overflowing to inf must not
    // yield NaN costs or an `Ok` result.
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![comp("A", 1.0, 1.0), comp("B", 1.0, 1.0)],
        vec![net(&[(0, [1e308, 0.0]), (1, [1e308, 0.0])], 1.0)],
    );
    let far = Placement {
        pos: vec![[1e308, 0.0], [1e308, 0.0]],
        rot: vec![0, 0],
    };
    assert_eq!(cost(&p, &far), Err(PlacementError::CostOverflow));
    let near = Placement {
        pos: vec![[2.0, 2.0], [6.0, 2.0]],
        rot: vec![0, 0],
    };
    let model = CostModel::new(&p).unwrap();
    // Near the origin the pins sit at ~1e308 and the cost is still finite.
    let base = model.breakdown(&near).unwrap();
    assert!(base.hpwl.is_finite() && base.total.is_finite());
    assert_eq!(
        model.delta_move(&near, 0, [1e308, 2.0], 0),
        Err(PlacementError::CostOverflow)
    );
    assert_eq!(
        model.delta_move(&far, 0, [2.0, 2.0], 0),
        Err(PlacementError::CostOverflow)
    );

    // A board near f64::MAX whose interior pins overflow: anneal fails closed.
    let big = PlaceProblem::new(
        Rect::new(8e307, 0.0, 1e307, 10.0),
        vec![],
        vec![comp("A", 1.0, 1.0), comp("B", 1.0, 1.0)],
        vec![net(&[(0, [1e308, 0.0]), (1, [1e308, 0.0])], 1.0)],
    );
    assert_eq!(
        anneal(&big, &schedule(1)).map(|_| ()),
        Err(PlacementError::CostOverflow)
    );
}

#[test]
fn rejects_fixed_component_outside_board() {
    for at in [[0.5, 5.0], [20.0, 20.0], [f64::NAN, 1.0]] {
        let p = PlaceProblem::new(
            board(10.0, 10.0),
            vec![],
            vec![fixed("A", 2.0, 2.0, at), comp("B", 1.0, 1.0)],
            vec![],
        );
        expect_err(&p, PlacementError::FixedOutsideBoard { index: 0 });
    }
}

#[test]
fn rejects_bad_nets() {
    let comps = vec![comp("A", 1.0, 1.0), comp("B", 1.0, 1.0)];
    let mk = |n: PlaceNet| PlaceProblem::new(board(10.0, 10.0), vec![], comps.clone(), vec![n]);
    expect_err(
        &mk(net(&[(0, [0.0, 0.0])], 1.0)),
        PlacementError::NetTooSmall { net: 0 },
    );
    expect_err(&mk(net(&[], 1.0)), PlacementError::NetTooSmall { net: 0 });
    expect_err(
        &mk(net(&[(0, [0.0, 0.0]), (5, [0.0, 0.0])], 1.0)),
        PlacementError::BadPinComponent { net: 0, comp: 5 },
    );
    expect_err(
        &mk(net(&[(0, [f64::INFINITY, 0.0]), (1, [0.0, 0.0])], 1.0)),
        PlacementError::BadPinOffset { net: 0 },
    );
    expect_err(
        &mk(net(&[(0, [0.0, 0.0]), (1, [0.0, 0.0])], -1.0)),
        PlacementError::BadNetWeight { net: 0 },
    );
}

#[test]
fn rejects_alpha_outside_open_unit_interval() {
    let p = mixed_problem();
    for alpha in [0.0, 1.0, -0.5, 1.5, f64::NAN] {
        let s = AnnealSchedule {
            alpha,
            ..schedule(1)
        };
        assert_eq!(anneal(&p, &s).map(|_| ()), Err(PlacementError::BadAlpha));
    }
}

#[test]
fn rejects_bad_schedule_temperatures_and_iterations() {
    let p = mixed_problem();
    let base = schedule(1);
    for (t0, t_min) in [
        (0.0, 0.01),
        (1.0, 2.0),
        (1.0, 1.0),
        (f64::INFINITY, 0.1),
        (1.0, 0.0),
    ] {
        let s = AnnealSchedule { t0, t_min, ..base };
        assert_eq!(
            anneal(&p, &s).map(|_| ()),
            Err(PlacementError::BadTemperature)
        );
    }
    let s = AnnealSchedule {
        iters_per_temp: 0,
        ..base
    };
    assert_eq!(
        anneal(&p, &s).map(|_| ()),
        Err(PlacementError::ZeroIterations)
    );
    let s = AnnealSchedule {
        alpha: 0.999_999,
        iters_per_temp: 1_000,
        ..base
    };
    assert_eq!(
        anneal(&p, &s).map(|_| ()),
        Err(PlacementError::TooManyIterations)
    );
}

#[test]
fn rejects_bad_ids_weights_and_empty_problem() {
    let p = PlaceProblem::new(board(10.0, 10.0), vec![], vec![], vec![]);
    expect_err(&p, PlacementError::NoComponents);
    let p = PlaceProblem::new(
        board(10.0, 10.0),
        vec![],
        vec![comp("A", 1.0, 1.0), comp("A", 1.0, 1.0)],
        vec![],
    );
    expect_err(&p, PlacementError::DuplicateId { id: "A".into() });
    let p = PlaceProblem::new(board(10.0, 10.0), vec![], vec![comp("", 1.0, 1.0)], vec![]);
    expect_err(&p, PlacementError::EmptyId { index: 0 });
    let mut p = mixed_problem();
    p.weights.overlap = f64::NAN;
    expect_err(&p, PlacementError::BadCostWeight);
}

#[test]
fn cost_rejects_malformed_placement() {
    let p = mixed_problem();
    let n = p.comps.len();
    let short = Placement {
        pos: vec![[1.0, 1.0]; n - 1],
        rot: vec![0; n],
    };
    assert_eq!(
        cost(&p, &short),
        Err(PlacementError::PlacementLength {
            expected: n,
            pos: n - 1,
            rot: n
        })
    );
    let mut bad = arbitrary_placement(n, 5);
    bad.pos[2] = [f64::NAN, 0.0];
    assert_eq!(
        cost(&p, &bad),
        Err(PlacementError::BadPosition { index: 2 })
    );
    let mut bad = arbitrary_placement(n, 5);
    bad.rot[3] = 7;
    assert_eq!(
        cost(&p, &bad),
        Err(PlacementError::BadRotation { index: 3 })
    );
    assert_eq!(
        legalize(&p, &bad, 1.0),
        Err(PlacementError::BadRotation { index: 3 })
    );
}

#[test]
fn errors_have_readable_messages() {
    let msg = PlacementError::BadAlpha.to_string();
    assert!(msg.contains("alpha"));
    let msg = PlacementError::LegalizationFailed { index: 4 }.to_string();
    assert!(msg.contains('4'));
    let msg = PlacementError::FixedKeepout {
        index: 2,
        keepout: 7,
    }
    .to_string();
    assert!(msg.contains('2') && msg.contains('7') && msg.contains("keepout"));
    assert!(PlacementError::CostOverflow.to_string().contains("finite"));
}
