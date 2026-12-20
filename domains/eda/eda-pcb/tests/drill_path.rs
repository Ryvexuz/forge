use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use eda_pcb::drill_path::{
    DrillPathError, Hole, MAX_COORD_NM, isqrt, plan, plan_naive, travel_length,
};

fn hole(id: u32, x_nm: i64, y_nm: i64, tool: u32) -> Hole {
    Hole {
        id,
        x_nm,
        y_nm,
        tool,
    }
}

fn travel_for_sequence(start: (i64, i64), holes: &[Hole], sequence: &[u32]) -> u128 {
    let ordered: Vec<Hole> = sequence
        .iter()
        .map(|id| *holes.iter().find(|h| h.id == *id).expect("id present"))
        .collect();
    travel_length(start, &ordered)
}

#[test]
fn single_hole_returns_its_id_and_exact_travel() {
    let holes = [hole(42, 300, 400, 1)];
    let p = plan(&holes, (0, 0), 10).unwrap();
    assert_eq!(p.tool_order, vec![1]);
    assert_eq!(p.sequence, vec![42]);
    assert_eq!(p.travel_nm, 500);
}

#[test]
fn collinear_holes_visited_in_sorted_order() {
    let holes = [
        hole(5, 500, 0, 1),
        hole(2, 200, 0, 1),
        hole(4, 400, 0, 1),
        hole(1, 100, 0, 1),
        hole(3, 300, 0, 1),
    ];
    let p = plan(&holes, (0, 0), 10).unwrap();
    assert_eq!(p.sequence, vec![1, 2, 3, 4, 5]);
    assert_eq!(p.travel_nm, 500);
}

#[test]
fn tour_is_permutation_of_input_ids() {
    let holes = [
        hole(10, 0, 0, 2),
        hole(20, 50, 10, 1),
        hole(30, 25, 75, 2),
        hole(40, 80, 80, 3),
        hole(50, 10, 90, 1),
        hole(60, 60, 20, 3),
    ];
    let p = plan(&holes, (0, 0), 20).unwrap();
    assert_eq!(p.sequence.len(), holes.len());
    let expected: BTreeSet<u32> = holes.iter().map(|h| h.id).collect();
    let actual: BTreeSet<u32> = p.sequence.iter().copied().collect();
    assert_eq!(actual, expected);
    assert_eq!(
        p.travel_nm,
        travel_for_sequence((0, 0), &holes, &p.sequence)
    );
}

#[test]
fn tools_are_processed_in_ascending_order() {
    let holes = [
        hole(1, 10, 0, 9),
        hole(2, 20, 0, 2),
        hole(3, 30, 0, 5),
        hole(4, 40, 0, 2),
        hole(5, 50, 0, 0),
    ];
    let p = plan(&holes, (0, 0), 5).unwrap();
    assert_eq!(p.tool_order, vec![0, 2, 5, 9]);
    let tool_seq: Vec<u32> = p
        .sequence
        .iter()
        .map(|id| holes.iter().find(|h| h.id == *id).unwrap().tool)
        .collect();
    assert_eq!(tool_seq, vec![0, 2, 2, 5, 9]);
}

#[test]
fn head_carries_over_between_tools() {
    // Tool 1 ends at (100, 0). For tool 2, hole 3 at (105, 0) is much closer
    // to the carried head than hole 2 at (10, 0) (which is closer to origin).
    let holes = [hole(1, 100, 0, 1), hole(2, 10, 0, 2), hole(3, 105, 0, 2)];
    let p = plan(&holes, (0, 0), 10).unwrap();
    assert_eq!(p.tool_order, vec![1, 2]);
    assert_eq!(p.sequence, vec![1, 3, 2]);
    assert_eq!(p.travel_nm, 200);
}

#[test]
fn plan_travel_is_le_naive_on_five_fixed_layouts() {
    let layouts: Vec<((i64, i64), Vec<Hole>)> = vec![
        // Layout 1: scrambled line
        (
            (0, 0),
            vec![
                hole(1, 1000, 0, 1),
                hole(2, 100, 0, 1),
                hole(3, 900, 0, 1),
                hole(4, 200, 0, 1),
                hole(5, 500, 0, 1),
            ],
        ),
        // Layout 2: crossed perimeter
        (
            (0, 0),
            vec![
                hole(1, 0, 0, 1),
                hole(2, 1000, 1000, 1),
                hole(3, 1000, 0, 1),
                hole(4, 0, 1000, 1),
            ],
        ),
        // Layout 3: two clusters
        (
            (0, 0),
            vec![
                hole(1, 10, 10, 1),
                hole(2, 500, 500, 1),
                hole(3, 20, 10, 1),
                hole(4, 510, 500, 1),
                hole(5, 30, 10, 1),
                hole(6, 520, 500, 1),
            ],
        ),
        // Layout 4: multi-tool zig-zag
        (
            (50, 50),
            vec![
                hole(1, 100, 0, 2),
                hole(2, 0, 100, 2),
                hole(3, 90, 5, 2),
                hole(4, 5, 95, 2),
                hole(5, 500, 500, 1),
                hole(6, -200, -200, 1),
                hole(7, 480, 510, 1),
                hole(8, -190, -210, 1),
            ],
        ),
        // Layout 5: 3x3 grid scrambled
        (
            (0, 0),
            vec![
                hole(1, 200, 200, 1),
                hole(2, 0, 100, 1),
                hole(3, 200, 0, 1),
                hole(4, 100, 200, 1),
                hole(5, 0, 0, 1),
                hole(6, 100, 100, 1),
                hole(7, 200, 100, 1),
                hole(8, 0, 200, 1),
                hole(9, 100, 0, 1),
            ],
        ),
    ];

    for (idx, (start, holes)) in layouts.iter().enumerate() {
        let naive = plan_naive(holes, *start).unwrap();
        let opt = plan(holes, *start, 50).unwrap();
        assert!(
            opt.travel_nm <= naive.travel_nm,
            "layout {idx}: opt {} > naive {}",
            opt.travel_nm,
            naive.travel_nm
        );
    }
}

#[test]
fn two_opt_improves_suboptimal_nearest_neighbor_tour() {
    // From (0, 0), NN picks 1 -> 2 -> 3 -> 4 (travel = 1 + 3 + 7 + 15 = 26).
    // First-improvement 2-opt (i, j ascending):
    //   Pass 1 reverses [0..=1] -> [2, 1, 3, 4] (travel = 2 + 3 + 4 + 15 = 24).
    //   Pass 2 reverses [0..=2] -> [3, 1, 2, 4] (travel = 5 + 4 + 3 + 8 = 20).
    let holes = [
        hole(1, 1, 0, 1),
        hole(2, -2, 0, 1),
        hole(3, 5, 0, 1),
        hole(4, -10, 0, 1),
    ];
    let nn = plan(&holes, (0, 0), 0).unwrap();
    let improved = plan(&holes, (0, 0), 10).unwrap();
    assert_eq!(nn.sequence, vec![1, 2, 3, 4]);
    assert_eq!(nn.travel_nm, 26);
    assert_eq!(improved.sequence, vec![3, 1, 2, 4]);
    assert_eq!(improved.travel_nm, 20);
}

#[test]
fn four_point_square_plan_is_optimal_without_crossing() {
    let holes = [
        hole(1, 0, 0, 1),
        hole(2, 100, 100, 1),
        hole(3, 100, 0, 1),
        hole(4, 0, 100, 1),
    ];
    let naive = plan_naive(&holes, (0, 0)).unwrap();
    let opt = plan(&holes, (0, 0), 10).unwrap();
    assert!(opt.travel_nm < naive.travel_nm);
    assert_eq!(opt.travel_nm, 300);
}

#[test]
fn zero_two_opt_passes_equals_pure_nearest_neighbour() {
    // Same layout as two_opt_improves_suboptimal_nearest_neighbor_tour:
    // with 0 passes, the suboptimal NN order is preserved verbatim.
    let holes = [
        hole(4, -10, 0, 1),
        hole(2, -2, 0, 1),
        hole(3, 5, 0, 1),
        hole(1, 1, 0, 1),
    ];
    let p0 = plan(&holes, (0, 0), 0).unwrap();
    assert_eq!(p0.sequence, vec![1, 2, 3, 4]);
    assert_eq!(p0.travel_nm, 26);
}

#[test]
fn more_two_opt_passes_never_increase_travel() {
    let holes = [
        hole(1, 1, 0, 1),
        hole(2, -2, 0, 1),
        hole(3, 5, 0, 1),
        hole(4, -10, 0, 1),
        hole(5, 18, 0, 1),
        hole(6, -30, 0, 1),
        hole(7, 50, 0, 1),
        hole(8, -80, 0, 1),
    ];
    let mut prev = plan(&holes, (0, 0), 0).unwrap().travel_nm;
    for passes in 1..=20 {
        let cur = plan(&holes, (0, 0), passes).unwrap().travel_nm;
        assert!(
            cur <= prev,
            "pass {passes} increased travel from {prev} to {cur}"
        );
        prev = cur;
    }
}

#[test]
fn ties_are_broken_by_lowest_id() {
    // All four holes sit at distance 100 from origin.
    let holes = [
        hole(40, 0, -100, 1),
        hole(20, 100, 0, 1),
        hole(30, 0, 100, 1),
        hole(10, -100, 0, 1),
    ];
    let p = plan(&holes, (0, 0), 0).unwrap();
    assert_eq!(p.sequence[0], 10);
    // From (-100, 0), both (0, 100) [id 30] and (0, -100) [id 40] are at sqrt(20000).
    assert_eq!(p.sequence[1], 30);
}

#[test]
fn isqrt_exact_on_squares_and_floor_otherwise() {
    assert_eq!(isqrt(0), 0);
    assert_eq!(isqrt(1), 1);
    assert_eq!(isqrt(2), 1);
    assert_eq!(isqrt(3), 1);
    assert_eq!(isqrt(4), 2);
    assert_eq!(isqrt(8), 2);
    assert_eq!(isqrt(9), 3);
    assert_eq!(isqrt(15), 3);
    assert_eq!(isqrt(16), 4);
    for k in [10u128, 123, 1_000_000, u64::MAX as u128] {
        let sq = k * k;
        assert_eq!(isqrt(sq), k);
        assert_eq!(isqrt(sq - 1), k - 1);
        if let Some(next) = sq.checked_add(1) {
            assert_eq!(isqrt(next), k);
        }
    }
    let max_root = isqrt(u128::MAX);
    assert_eq!(max_root, u64::MAX as u128);
}

#[test]
fn travel_length_exact_on_3_4_5_triangle() {
    let holes = [hole(1, 3, 4, 1), hole(2, 3, 0, 1), hole(3, 0, 0, 1)];
    // (0,0)->(3,4) = 5, (3,4)->(3,0) = 4, (3,0)->(0,0) = 3 => 12
    assert_eq!(travel_length((0, 0), &holes), 12);
    assert_eq!(travel_length((0, 0), &[]), 0);
}

#[test]
fn travel_length_exact_on_extreme_i64_coordinates() {
    // Public travel_length bypasses plan() validation and exercises the u128-overflow fallback.
    let diag = [hole(1, i64::MAX, i64::MAX, 1)];
    assert_eq!(
        travel_length((i64::MIN, i64::MIN), &diag),
        26_087_635_650_665_564_423_u128
    );

    // Exact transition across carry = false (2^64 - 1) -> carry = true (2^64).
    assert_eq!(
        travel_length(
            (i64::MIN, i64::MIN),
            &[hole(1, i64::MAX, i64::MIN + 6_074_000_999, 1)]
        ),
        (1u128 << 64) - 1
    );
    assert_eq!(
        travel_length(
            (i64::MIN, i64::MIN),
            &[hole(1, i64::MAX, i64::MIN + 6_074_001_000, 1)]
        ),
        1u128 << 64
    );
    // Exact transition past (2^64 + 1)^2 = 2^128 + 2^65 + 1.
    assert_eq!(
        travel_length(
            (i64::MIN, i64::MIN),
            &[hole(1, i64::MAX, i64::MIN + 8_589_934_592, 1)]
        ),
        (1u128 << 64) + 1
    );
}

#[test]
fn empty_input_is_rejected() {
    assert_eq!(plan(&[], (0, 0), 5), Err(DrillPathError::Empty));
    assert_eq!(plan_naive(&[], (0, 0)), Err(DrillPathError::Empty));
}

#[test]
fn duplicate_id_is_rejected() {
    let holes = [hole(7, 0, 0, 1), hole(7, 10, 0, 1)];
    assert_eq!(
        plan(&holes, (0, 0), 5),
        Err(DrillPathError::DuplicateId { id: 7 })
    );
    assert_eq!(
        plan_naive(&holes, (0, 0)),
        Err(DrillPathError::DuplicateId { id: 7 })
    );
}

#[test]
fn duplicate_hit_same_tool_is_rejected() {
    let holes = [hole(1, 50, -50, 3), hole(2, 50, -50, 3)];
    assert_eq!(
        plan(&holes, (0, 0), 5),
        Err(DrillPathError::DuplicateHit {
            tool: 3,
            x_nm: 50,
            y_nm: -50,
        })
    );
    assert_eq!(
        plan_naive(&holes, (0, 0)),
        Err(DrillPathError::DuplicateHit {
            tool: 3,
            x_nm: 50,
            y_nm: -50,
        })
    );
}

#[test]
fn out_of_range_coordinate_is_rejected() {
    let bad = 2_000_000_000_000_i64;
    let holes = [hole(1, bad, 0, 1)];
    assert_eq!(
        plan(&holes, (0, 0), 5),
        Err(DrillPathError::OutOfRange { value_nm: bad })
    );
    assert_eq!(
        plan_naive(&holes, (0, 0)),
        Err(DrillPathError::OutOfRange { value_nm: bad })
    );
    // Negative bound, i64::MIN, and start position are also checked.
    assert_eq!(
        plan(&[hole(1, 0, -(MAX_COORD_NM + 1), 1)], (0, 0), 0),
        Err(DrillPathError::OutOfRange {
            value_nm: -(MAX_COORD_NM + 1),
        })
    );
    assert_eq!(
        plan(&[hole(1, i64::MIN, 0, 1)], (0, 0), 0),
        Err(DrillPathError::OutOfRange { value_nm: i64::MIN })
    );
    assert_eq!(
        plan(&[hole(1, 0, 0, 1)], (bad, 0), 0),
        Err(DrillPathError::OutOfRange { value_nm: bad })
    );
    // Exact boundary MAX_COORD_NM is accepted.
    assert!(plan(&[hole(1, MAX_COORD_NM, -MAX_COORD_NM, 1)], (0, 0), 0).is_ok());
}

#[test]
fn negative_coordinates_are_supported() {
    let holes = [
        hole(1, -100, -100, 1),
        hole(2, -100, 0, 1),
        hole(3, 0, -100, 1),
    ];
    let p = plan(&holes, (-200, -200), 10).unwrap();
    assert_eq!(p.sequence, vec![1, 2, 3]);
    // (-200,-200)->(-100,-100): isqrt(20000) = 141
    // (-100,-100)->(-100,0):    100 (tie with (0,-100) broken by lower id 2)
    // (-100,0)->(0,-100):       isqrt(20000) = 141  =>  382
    assert_eq!(p.travel_nm, 382);
}

#[test]
fn deterministic_and_invariant_to_input_shuffle() {
    let base = vec![
        hole(1, 0, 0, 1),
        hole(2, 100, 0, 1),
        hole(3, 0, 100, 1),
        hole(4, 100, 100, 1),
        hole(5, 50, 50, 1),
        hole(6, 200, 200, 2),
        hole(7, 250, 200, 2),
        hole(8, 200, 250, 2),
    ];
    let reference = plan(&base, (0, 0), 15).unwrap();
    assert_eq!(plan(&base, (0, 0), 15).unwrap(), reference);

    let mut reversed = base.clone();
    reversed.reverse();
    assert_eq!(plan(&reversed, (0, 0), 15).unwrap(), reference);

    let shuffled = vec![
        base[5], base[2], base[7], base[0], base[4], base[6], base[1], base[3],
    ];
    assert_eq!(plan(&shuffled, (0, 0), 15).unwrap(), reference);
}

#[test]
fn two_hundred_hole_grid_finishes_well_under_one_second() {
    let mut holes = Vec::with_capacity(200);
    let mut id = 1u32;
    for row in 0..10i64 {
        for col in 0..20i64 {
            holes.push(hole(id, col * 1000, row * 1000, 1));
            id += 1;
        }
    }
    let start = Instant::now();
    let p = plan(&holes, (0, 0), 50).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(p.sequence.len(), 200);
    assert_eq!(p.travel_nm, 199 * 1000);
    assert!(
        elapsed < Duration::from_secs(1),
        "200-hole plan took {elapsed:?}"
    );
}

#[test]
fn grid_layout_reaches_optimal_travel() {
    let rows = 4i64;
    let cols = 5i64;
    let spacing = 1000i64;
    let mut holes = Vec::new();
    let mut id = 1u32;
    for r in 0..rows {
        for c in 0..cols {
            holes.push(hole(id, c * spacing, r * spacing, 1));
            id += 1;
        }
    }
    // Reverse input order so naive jumps between rows.
    holes.reverse();
    let naive = plan_naive(&holes, (0, 0)).unwrap();
    let p = plan(&holes, (0, 0), 20).unwrap();
    let optimal = ((rows * cols - 1) * spacing) as u128;
    assert_eq!(p.travel_nm, optimal);
    assert!(p.travel_nm < naive.travel_nm);
}

#[test]
fn different_tools_at_same_point_are_allowed() {
    let holes = [hole(1, 500, 500, 1), hole(2, 500, 500, 2)];
    let p = plan(&holes, (0, 0), 5).unwrap();
    assert_eq!(p.tool_order, vec![1, 2]);
    assert_eq!(p.sequence, vec![1, 2]);
    assert_eq!(p.travel_nm, isqrt(500 * 500 + 500 * 500));
}

#[test]
fn error_display_and_std_error_trait() {
    let errors: Vec<DrillPathError> = vec![
        DrillPathError::Empty,
        DrillPathError::DuplicateId { id: 3 },
        DrillPathError::OutOfRange { value_nm: 42 },
        DrillPathError::DuplicateHit {
            tool: 2,
            x_nm: 10,
            y_nm: 20,
        },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
