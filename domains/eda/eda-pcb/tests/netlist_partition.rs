use eda_pcb::netlist_partition::{
    Bisection, Hypergraph, PartitionConfig, PartitionError, balance_limit, bisect, cut_size,
    initial_partition, refine,
};

fn cfg(tol: f64) -> PartitionConfig {
    PartitionConfig {
        balance_tolerance: tol,
        max_passes: 64,
        seed: 0,
    }
}

fn unit(cells: usize, nets: Vec<Vec<u32>>) -> Hypergraph {
    Hypergraph::with_unit_net_weights(vec![1; cells], nets)
}

fn clique(base: u32, size: u32) -> Vec<Vec<u32>> {
    let mut nets = Vec::new();
    for a in 0..size {
        for b in a + 1..size {
            nets.push(vec![base + a, base + b]);
        }
    }
    nets
}

fn chain(n: u32) -> Hypergraph {
    let nets = (0..n - 1).map(|i| vec![i, i + 1]).collect();
    unit(n as usize, nets)
}

fn grid(k: u32) -> Hypergraph {
    let id = |r: u32, c: u32| r * k + c;
    let mut nets = Vec::new();
    for r in 0..k {
        for c in 0..k {
            if c + 1 < k {
                nets.push(vec![id(r, c), id(r, c + 1)]);
            }
            if r + 1 < k {
                nets.push(vec![id(r, c), id(r + 1, c)]);
            }
        }
    }
    unit((k * k) as usize, nets)
}

/// Deterministic pseudo-random hypergraph for property-style tests.
fn random_hypergraph(seed: u64, cells: u32, nets: u32, max_pins: u32) -> Hypergraph {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let cell_weights = (0..cells).map(|_| 1 + (next() % 5) as u32).collect();
    let mut net_list = Vec::new();
    let mut net_weights = Vec::new();
    for _ in 0..nets {
        let pins = 1 + (next() % u64::from(max_pins)) as u32;
        let mut net: Vec<u32> = Vec::new();
        while net.len() < pins as usize {
            let c = (next() % u64::from(cells)) as u32;
            if !net.contains(&c) {
                net.push(c);
            }
        }
        net_list.push(net);
        net_weights.push(1 + (next() % 3) as u32);
    }
    Hypergraph {
        cell_weights,
        nets: net_list,
        net_weights,
    }
}

fn assert_consistent(hg: &Hypergraph, config: &PartitionConfig, b: &Bisection) {
    assert_eq!(b.side.len(), hg.cell_weights.len());
    assert!(b.side.iter().all(|&s| s <= 1));
    assert_eq!(cut_size(hg, &b.side).unwrap(), b.cut);
    let mut pw = [0u64; 2];
    for (&w, &s) in hg.cell_weights.iter().zip(&b.side) {
        pw[s as usize] += u64::from(w);
    }
    assert_eq!(pw, b.part_weights);
    assert!(b.imbalance() <= balance_limit(hg, config).unwrap());
}

#[test]
fn two_cliques_joined_by_one_net_reach_cut_one() {
    let mut nets = clique(0, 5);
    nets.extend(clique(5, 5));
    nets.push(vec![2, 7]);
    let hg = unit(10, nets);
    let config = cfg(0.0);
    let b = bisect(&hg, &config).unwrap();
    assert_consistent(&hg, &config, &b);
    assert_eq!(b.cut, 1);
    assert_eq!(b.part_weights, [5, 5]);
    assert!(b.side[..5].iter().all(|&s| s == b.side[0]));
    assert!(b.side[5..].iter().all(|&s| s == b.side[5]));
    assert_ne!(b.side[0], b.side[5]);
}

#[test]
fn chain_reaches_optimal_cut() {
    for n in [2u32, 3, 4, 8, 9, 16, 33] {
        let hg = chain(n);
        let config = cfg(0.0);
        let b = bisect(&hg, &config).unwrap();
        assert_consistent(&hg, &config, &b);
        assert_eq!(b.cut, 1, "chain of {n}");
    }
}

#[test]
fn grid_cut_at_most_side_length() {
    // Even sides split exactly in half along a straight line. Odd sides need
    // enough tolerance for the uneven k*(k-1)/2 vs k*(k+1)/2 straight split; a
    // 5/4 split of a 3x3 grid cannot be cut by fewer than 4 nets.
    for (k, tol) in [
        (2u32, 0.0),
        (4, 0.0),
        (6, 0.0),
        (8, 0.0),
        (3, 0.25),
        (5, 0.25),
        (7, 0.25),
        (10, 0.0),
        (12, 0.0),
        (16, 0.0),
    ] {
        let hg = grid(k);
        let config = cfg(tol);
        let b = bisect(&hg, &config).unwrap();
        assert_consistent(&hg, &config, &b);
        assert!(b.cut <= u64::from(k), "grid {k}x{k} cut {}", b.cut);
    }
}

#[test]
fn weighted_cells_respect_balance() {
    let hg = Hypergraph::with_unit_net_weights(
        vec![9, 1, 1, 1, 7, 3, 2, 2, 5, 4],
        vec![
            vec![0, 1, 2],
            vec![2, 3],
            vec![3, 4, 5],
            vec![5, 6],
            vec![6, 7, 8],
            vec![8, 9, 0],
            vec![1, 9],
        ],
    );
    for tol in [0.0, 0.05, 0.2, 0.5, 1.0] {
        let config = cfg(tol);
        let b = bisect(&hg, &config).unwrap();
        assert_consistent(&hg, &config, &b);
        let total: u64 = 35;
        let limit = (tol * total as f64).floor() as u64 + 9;
        assert_eq!(balance_limit(&hg, &config).unwrap(), limit);
        assert!(b.imbalance() <= limit, "tol {tol}: {:?}", b.part_weights);
    }
}

#[test]
fn cut_never_worse_than_initial() {
    for seed in 1..40u64 {
        let hg = random_hypergraph(seed, 30, 45, 4);
        for config_seed in [0u64, 7] {
            let config = PartitionConfig {
                balance_tolerance: 0.1,
                max_passes: 16,
                seed: config_seed,
            };
            let init = initial_partition(&hg, &config).unwrap();
            let b = bisect(&hg, &config).unwrap();
            assert_eq!(init.passes, 0);
            assert!(b.cut <= init.cut, "seed {seed}: {} > {}", b.cut, init.cut);
        }
    }
}

#[test]
fn incremental_cut_equals_recomputed() {
    for seed in 1..60u64 {
        let hg = random_hypergraph(seed, 25, 40, 5);
        let config = cfg(0.15);
        let b = bisect(&hg, &config).unwrap();
        assert_consistent(&hg, &config, &b);
    }
}

#[test]
fn rerunning_on_output_is_idempotent() {
    for seed in 1..25u64 {
        let hg = random_hypergraph(seed, 24, 36, 4);
        let config = cfg(0.1);
        let b = bisect(&hg, &config).unwrap();
        let again = refine(&hg, &config, &b.side).unwrap();
        assert_eq!(again.side, b.side);
        assert_eq!(again.cut, b.cut);
        assert_eq!(again.part_weights, b.part_weights);
        assert_eq!(again.passes, 1);
    }
}

#[test]
fn deterministic_for_fixed_seed() {
    let hg = random_hypergraph(99, 40, 70, 4);
    for seed in [0u64, 1, 12345, u64::MAX] {
        let config = PartitionConfig {
            balance_tolerance: 0.1,
            max_passes: 20,
            seed,
        };
        let a = bisect(&hg, &config).unwrap();
        let b = bisect(&hg, &config).unwrap();
        assert_eq!(a, b);
        assert_eq!(
            initial_partition(&hg, &config).unwrap(),
            initial_partition(&hg, &config).unwrap()
        );
    }
}

#[test]
fn seed_breaks_weight_ties_in_initial_partition() {
    // All weights equal: with seed 0 the greedy fill alternates by index.
    let hg = unit(8, vec![]);
    let zero = initial_partition(&hg, &cfg(0.0)).unwrap();
    assert_eq!(zero.side, vec![0, 1, 0, 1, 0, 1, 0, 1]);
    let mut differs = false;
    for seed in 1..10u64 {
        let config = PartitionConfig { seed, ..cfg(0.0) };
        let init = initial_partition(&hg, &config).unwrap();
        assert_eq!(init.part_weights, [4, 4]);
        differs |= init.side != zero.side;
    }
    assert!(differs, "seeded tie-breaking never changed the order");
}

#[test]
fn seed_does_not_reorder_distinct_weights() {
    let hg = Hypergraph::with_unit_net_weights(vec![1, 2, 3, 4, 5], vec![]);
    let a = initial_partition(&hg, &cfg(0.2)).unwrap();
    let b = initial_partition(
        &hg,
        &PartitionConfig {
            seed: 42,
            ..cfg(0.2)
        },
    )
    .unwrap();
    assert_eq!(a.side, b.side);
}

#[test]
fn greedy_fill_follows_descending_weight() {
    // 5 -> side 0, 4 -> side 1, 3 -> side 1 (4 < 5), 2 -> side 0 (5 < 7).
    let hg = Hypergraph::with_unit_net_weights(vec![2, 5, 3, 4], vec![]);
    let init = initial_partition(&hg, &cfg(0.0)).unwrap();
    assert_eq!(init.side, vec![0, 0, 1, 1]);
    assert_eq!(init.part_weights, [7, 7]);
    assert_eq!(init.cut, 0);
}

#[test]
fn single_cell_rejected() {
    let hg = unit(1, vec![vec![0]]);
    assert_eq!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::Empty { cells: 1 })
    );
}

#[test]
fn empty_hypergraph_rejected() {
    let hg = Hypergraph::default();
    assert_eq!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::Empty { cells: 0 })
    );
    assert_eq!(cut_size(&hg, &[]), Err(PartitionError::Empty { cells: 0 }));
}

#[test]
fn out_of_range_pin_rejected() {
    let hg = unit(3, vec![vec![0, 1], vec![1, 3]]);
    assert_eq!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::CellOutOfRange {
            net: 1,
            cell: 3,
            cells: 3
        })
    );
    // Single-pin nets are still validated.
    let hg = unit(3, vec![vec![u32::MAX]]);
    assert!(matches!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::CellOutOfRange { net: 0, .. })
    ));
}

#[test]
fn duplicate_pin_rejected() {
    let hg = unit(4, vec![vec![0, 1], vec![2, 3, 2]]);
    assert_eq!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::DuplicatePinInNet { net: 1, cell: 2 })
    );
}

#[test]
fn invalid_tolerance_rejected() {
    let hg = chain(4);
    for tol in [-0.01, 1.0001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            matches!(
                bisect(&hg, &cfg(tol)),
                Err(PartitionError::InvalidTolerance(_))
            ),
            "tol {tol}"
        );
    }
    assert!(bisect(&hg, &cfg(0.0)).is_ok());
    assert!(bisect(&hg, &cfg(1.0)).is_ok());
}

#[test]
fn zero_total_weight_rejected() {
    let hg = Hypergraph::with_unit_net_weights(vec![0, 0, 0], vec![vec![0, 1, 2]]);
    assert_eq!(bisect(&hg, &cfg(0.1)), Err(PartitionError::ZeroTotalWeight));
}

#[test]
fn net_weight_count_mismatch_rejected() {
    let hg = Hypergraph {
        cell_weights: vec![1, 1],
        nets: vec![vec![0, 1]],
        net_weights: vec![],
    };
    assert_eq!(
        bisect(&hg, &cfg(0.1)),
        Err(PartitionError::NetWeightCountMismatch {
            nets: 1,
            net_weights: 0
        })
    );
}

#[test]
fn large_cell_makes_balance_infeasible() {
    // 100 vs 3: the big cell exceeds the rest by 97 > floor(0.5 * 103) = 51.
    let hg = Hypergraph::with_unit_net_weights(vec![1, 100, 1, 1], vec![vec![0, 1, 2, 3]]);
    assert_eq!(
        bisect(&hg, &cfg(0.5)),
        Err(PartitionError::Infeasible {
            max_cell_weight: 100,
            total_weight: 103,
            allowed_excess: 51
        })
    );
    // A tolerance wide enough to cover the excess makes it feasible.
    // With tol = 1 the bound is W + max_cell_weight, so keeping every cell on
    // one side (cut 0) is a legal and optimal answer.
    let config = cfg(1.0);
    let b = bisect(&hg, &config).unwrap();
    assert_consistent(&hg, &config, &b);
    assert_eq!(b.cut, 0);
    // Exactly at the boundary: excess 2 with floor(0.5 * 4) = 2 is allowed.
    let hg = Hypergraph::with_unit_net_weights(vec![3, 1], vec![vec![0, 1]]);
    assert!(bisect(&hg, &cfg(0.5)).is_ok());
    assert!(matches!(
        bisect(&hg, &cfg(0.49)),
        Err(PartitionError::Infeasible { .. })
    ));
}

#[test]
fn single_pin_and_empty_nets_ignored() {
    let hg = Hypergraph {
        cell_weights: vec![1, 1, 1, 1],
        nets: vec![vec![0], vec![1], vec![], vec![0, 1], vec![2, 3]],
        net_weights: vec![50, 50, 50, 1, 1],
    };
    let config = cfg(0.0);
    let b = bisect(&hg, &config).unwrap();
    assert_eq!(b.cut, 0);
    assert_eq!(cut_size(&hg, &[0, 1, 0, 1]).unwrap(), 2);
    assert_eq!(cut_size(&hg, &[0, 0, 1, 1]).unwrap(), 0);
}

#[test]
fn hyperedge_counts_once_and_uses_net_weight() {
    let hg = Hypergraph {
        cell_weights: vec![1, 1, 1, 1],
        nets: vec![vec![0, 1, 2, 3], vec![0, 1]],
        net_weights: vec![7, 3],
    };
    assert_eq!(cut_size(&hg, &[0, 1, 0, 1]).unwrap(), 10);
    assert_eq!(cut_size(&hg, &[0, 0, 1, 1]).unwrap(), 7);
    assert_eq!(cut_size(&hg, &[0, 0, 0, 0]).unwrap(), 0);
}

#[test]
fn heavy_net_kept_uncut() {
    // Square 0-1-2-3-0 with one heavy edge 0-1 and one heavy edge 2-3.
    let hg = Hypergraph {
        cell_weights: vec![1, 1, 1, 1],
        nets: vec![vec![0, 1], vec![1, 2], vec![2, 3], vec![3, 0]],
        net_weights: vec![10, 1, 10, 1],
    };
    let config = cfg(0.0);
    let b = bisect(&hg, &config).unwrap();
    assert_consistent(&hg, &config, &b);
    assert_eq!(b.cut, 2);
    assert_eq!(b.side[0], b.side[1]);
    assert_eq!(b.side[2], b.side[3]);
}

#[test]
fn zero_passes_returns_initial_partition() {
    let hg = chain(10);
    let config = PartitionConfig {
        max_passes: 0,
        ..cfg(0.0)
    };
    let b = bisect(&hg, &config).unwrap();
    assert_eq!(b, initial_partition(&hg, &config).unwrap());
    assert_eq!(b.passes, 0);
    assert_eq!(b.cut, 9);
}

#[test]
fn pass_count_bounded_by_max_passes() {
    let hg = grid(8);
    for max_passes in [1u32, 2, 3] {
        let config = PartitionConfig {
            max_passes,
            ..cfg(0.0)
        };
        let b = bisect(&hg, &config).unwrap();
        assert!(b.passes >= 1 && b.passes <= max_passes);
        assert_consistent(&hg, &config, &b);
    }
}

#[test]
fn refine_rejects_invalid_partitions() {
    let hg = chain(4);
    let config = cfg(0.0);
    assert_eq!(
        refine(&hg, &config, &[0, 1, 0]),
        Err(PartitionError::SideLengthMismatch { cells: 4, sides: 3 })
    );
    assert_eq!(
        refine(&hg, &config, &[0, 1, 2, 0]),
        Err(PartitionError::InvalidSide { cell: 2, value: 2 })
    );
    assert_eq!(
        cut_size(&hg, &[0, 1, 0, 9]),
        Err(PartitionError::InvalidSide { cell: 3, value: 9 })
    );
    assert_eq!(
        refine(&hg, &config, &[0, 0, 0, 1]),
        Err(PartitionError::Unbalanced {
            imbalance: 2,
            allowed: 1
        })
    );
}

#[test]
fn refine_improves_bad_balanced_start() {
    let hg = chain(12);
    let config = cfg(0.0);
    let start: Vec<u8> = (0..12).map(|i| (i % 2) as u8).collect();
    assert_eq!(cut_size(&hg, &start).unwrap(), 11);
    let b = refine(&hg, &config, &start).unwrap();
    assert_consistent(&hg, &config, &b);
    assert_eq!(b.cut, 1);
}

#[test]
fn errors_display_meaningfully() {
    let msg = PartitionError::DuplicatePinInNet { net: 4, cell: 2 }.to_string();
    assert!(msg.contains("net 4") && msg.contains("cell 2"));
    let msg = PartitionError::InvalidTolerance(f64::NAN).to_string();
    assert!(msg.contains("tolerance"));
}
