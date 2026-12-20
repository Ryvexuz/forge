//! Tests for `crash_race::start_grid`.

use crash_race::start_grid::{
    GridError, GridLayout, GridSlot, QualiEntry, build_grid, grid_order, reverse_top,
};

fn entry(car_id: u32, best_lap_ms: Option<u32>, set_at_ms: u64) -> QualiEntry {
    QualiEntry {
        car_id,
        best_lap_ms,
        set_at_ms,
    }
}

fn assert_offset_close(actual: [f32; 2], expected: [f32; 2]) {
    let eps = 1e-5;
    assert!(
        (actual[0] - expected[0]).abs() <= eps && (actual[1] - expected[1]).abs() <= eps,
        "expected offset {expected:?}, got {actual:?}"
    );
}

#[test]
fn simple_three_car_order() {
    let entries = [
        entry(10, Some(91_500), 1_000),
        entry(20, Some(89_200), 2_000),
        entry(30, Some(90_100), 1_500),
    ];
    assert_eq!(grid_order(&entries), Ok(vec![20, 30, 10]));
}

#[test]
fn tie_broken_by_earlier_set_at_ms() {
    let entries = [
        entry(1, Some(90_000), 5_000),
        entry(2, Some(90_000), 3_000),
        entry(3, Some(90_000), 4_000),
    ];
    assert_eq!(grid_order(&entries), Ok(vec![2, 3, 1]));
}

#[test]
fn full_tie_broken_by_lower_car_id() {
    let entries = [
        entry(42, Some(88_888), 10_000),
        entry(7, Some(88_888), 10_000),
        entry(19, Some(88_888), 10_000),
    ];
    assert_eq!(grid_order(&entries), Ok(vec![7, 19, 42]));
}

#[test]
fn no_time_cars_last_and_ordered_by_car_id() {
    let entries = [
        entry(99, None, 100),
        entry(5, Some(92_000), 2_000),
        entry(12, None, 50),
        entry(2, Some(91_000), 3_000),
        entry(30, None, 10),
    ];
    // Untimed cars ignore set_at_ms and are sorted strictly by car_id ascending.
    assert_eq!(grid_order(&entries), Ok(vec![2, 5, 12, 30, 99]));
}

#[test]
fn all_cars_without_times() {
    let entries = [
        entry(8, None, 900),
        entry(3, None, 100),
        entry(15, None, 500),
        entry(1, None, 1_200),
    ];
    assert_eq!(grid_order(&entries), Ok(vec![1, 3, 8, 15]));
}

#[test]
fn single_car_grid_order_and_build_grid() {
    let entries = [entry(77, Some(85_432), 4_200)];
    assert_eq!(grid_order(&entries), Ok(vec![77]));

    let layout = GridLayout::default();
    let slots = build_grid(&entries, &layout).expect("single car grid");
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].position, 1);
    assert_eq!(slots[0].car_id, 77);
    assert_eq!(slots[0].row, 0);
    assert_eq!(slots[0].column, 0);
    assert_offset_close(slots[0].offset, [-2.0, 0.0]);
}

#[test]
fn input_order_permutation_invariance() {
    let base = [
        entry(1, Some(90_000), 200),
        entry(2, Some(90_000), 100),
        entry(3, Some(90_000), 200),
        entry(4, None, 50),
        entry(5, None, 10),
    ];
    let expected = vec![2, 1, 3, 4, 5];

    // Check all cyclic shifts and reversed shifts.
    for shift in 0..base.len() {
        let mut rotated = Vec::with_capacity(base.len());
        for i in 0..base.len() {
            rotated.push(base[(i + shift) % base.len()]);
        }
        assert_eq!(grid_order(&rotated), Ok(expected.clone()));

        rotated.reverse();
        assert_eq!(grid_order(&rotated), Ok(expected.clone()));
    }

    // Check a permutation invariant for all 24 permutations of a 4-car set.
    let four = [
        entry(10, Some(80_000), 500),
        entry(20, Some(80_000), 500),
        entry(30, Some(81_000), 100),
        entry(40, None, 1),
    ];
    let expected_four = vec![10, 20, 30, 40];
    let mut indices = [0usize, 1, 2, 3];
    // Heap's algorithm over 4 elements (24 permutations).
    fn check_perms(k: usize, idx: &mut [usize; 4], four: &[QualiEntry; 4], expected: &[u32]) {
        if k == 1 {
            let perm = [four[idx[0]], four[idx[1]], four[idx[2]], four[idx[3]]];
            let order = grid_order(&perm).expect("valid permutation");
            assert_eq!(order, expected);
            let mut sorted_out = order.clone();
            sorted_out.sort_unstable();
            let mut sorted_in: Vec<u32> = perm.iter().map(|e| e.car_id).collect();
            sorted_in.sort_unstable();
            assert_eq!(sorted_out, sorted_in);
            return;
        }
        check_perms(k - 1, idx, four, expected);
        for i in 0..(k - 1) {
            if k.is_multiple_of(2) {
                idx.swap(i, k - 1);
            } else {
                idx.swap(0, k - 1);
            }
            check_perms(k - 1, idx, four, expected);
        }
    }
    check_perms(4, &mut indices, &four, &expected_four);
}

#[test]
fn duplicate_car_error() {
    let entries = [
        entry(3, Some(90_000), 100),
        entry(7, Some(89_000), 200),
        entry(3, Some(91_000), 300),
    ];
    assert_eq!(grid_order(&entries), Err(GridError::DuplicateCar(3)));
    assert_eq!(
        build_grid(&entries, &GridLayout::default()),
        Err(GridError::DuplicateCar(3))
    );
}

#[test]
fn empty_error() {
    assert_eq!(grid_order(&[]), Err(GridError::Empty));
    assert_eq!(
        build_grid(&[], &GridLayout::default()),
        Err(GridError::Empty)
    );
}

#[test]
fn default_layout_values() {
    let layout = GridLayout::default();
    assert_eq!(layout.columns, 2);
    assert_eq!(layout.row_spacing_m, 8.0);
    assert_eq!(layout.column_spacing_m, 4.0);
    assert_eq!(layout.stagger_m, 4.0);
}

#[test]
fn build_grid_row_and_column_for_two_columns() {
    let entries = [
        entry(1, Some(80_000), 1),
        entry(2, Some(81_000), 1),
        entry(3, Some(82_000), 1),
        entry(4, Some(83_000), 1),
        entry(5, Some(84_000), 1),
    ];
    let slots = build_grid(&entries, &GridLayout::default()).expect("2-column grid");
    let rc: Vec<(u32, u32)> = slots.iter().map(|s| (s.row, s.column)).collect();
    assert_eq!(rc, vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0)]);

    let expected_offsets = [
        [-2.0, 0.0],
        [2.0, 4.0],
        [-2.0, 8.0],
        [2.0, 12.0],
        [-2.0, 16.0],
    ];
    for (slot, expected) in slots.iter().zip(expected_offsets.iter()) {
        assert_offset_close(slot.offset, *expected);
    }
}

#[test]
fn three_columns_centred_lateral_offsets() {
    let entries = [
        entry(1, Some(80_000), 1),
        entry(2, Some(81_000), 1),
        entry(3, Some(82_000), 1),
        entry(4, Some(83_000), 1),
        entry(5, Some(84_000), 1),
        entry(6, Some(85_000), 1),
    ];
    let layout = GridLayout {
        columns: 3,
        row_spacing_m: 10.0,
        column_spacing_m: 3.5,
        stagger_m: 2.0,
    };
    let slots = build_grid(&entries, &layout).expect("3-column grid");
    assert_eq!(
        slots.iter().map(|s| (s.row, s.column)).collect::<Vec<_>>(),
        vec![(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)]
    );
    assert_offset_close(slots[0].offset, [-3.5, 0.0]);
    assert_offset_close(slots[1].offset, [0.0, 2.0]);
    assert_offset_close(slots[2].offset, [3.5, 4.0]);
    assert_offset_close(slots[3].offset, [-3.5, 10.0]);
    assert_offset_close(slots[4].offset, [0.0, 12.0]);
    assert_offset_close(slots[5].offset, [3.5, 14.0]);
}

#[test]
fn stagger_longitudinal_values() {
    let entries = [
        entry(1, Some(100), 1),
        entry(2, Some(200), 1),
        entry(3, Some(300), 1),
        entry(4, Some(400), 1),
    ];
    let layout = GridLayout {
        columns: 4,
        row_spacing_m: 9.0,
        column_spacing_m: 2.0,
        stagger_m: 1.5,
    };
    let slots = build_grid(&entries, &layout).expect("4-column stagger grid");
    let longs: Vec<f32> = slots.iter().map(|s| s.offset[1]).collect();
    assert_eq!(longs, vec![0.0, 1.5, 3.0, 4.5]);
}

#[test]
fn pole_at_offset_lateral_zero() {
    let entries = [entry(1, Some(70_000), 10), entry(2, Some(71_000), 10)];

    for columns in 1..=5 {
        let layout = GridLayout {
            columns,
            row_spacing_m: 8.0,
            column_spacing_m: 4.0,
            stagger_m: 3.0,
        };
        let slots = build_grid(&entries, &layout).expect("valid layout");
        let expected_lateral = -((columns - 1) as f32 / 2.0) * layout.column_spacing_m;
        assert_offset_close(slots[0].offset, [expected_lateral, 0.0]);
        assert_eq!(slots[0].offset[1].to_bits(), 0.0f32.to_bits());
    }
}

#[test]
fn zero_columns_error() {
    let entries = [entry(1, Some(80_000), 1)];
    let layout = GridLayout {
        columns: 0,
        ..GridLayout::default()
    };
    assert_eq!(build_grid(&entries, &layout), Err(GridError::ZeroColumns));
}

#[test]
fn nan_and_infinite_spacing_errors() {
    let entries = [entry(1, Some(80_000), 1), entry(2, Some(81_000), 1)];

    let bad_layouts = [
        GridLayout {
            row_spacing_m: f32::NAN,
            ..GridLayout::default()
        },
        GridLayout {
            column_spacing_m: f32::NAN,
            ..GridLayout::default()
        },
        GridLayout {
            stagger_m: f32::NAN,
            ..GridLayout::default()
        },
        GridLayout {
            row_spacing_m: f32::INFINITY,
            ..GridLayout::default()
        },
        GridLayout {
            column_spacing_m: f32::NEG_INFINITY,
            ..GridLayout::default()
        },
        GridLayout {
            stagger_m: f32::INFINITY,
            ..GridLayout::default()
        },
    ];

    for layout in bad_layouts {
        assert_eq!(
            build_grid(&entries, &layout),
            Err(GridError::NonFiniteLayout)
        );
    }
}

#[test]
fn computed_offset_overflow_is_non_finite_error() {
    let entries = [
        entry(1, Some(80_000), 1),
        entry(2, Some(81_000), 1),
        entry(3, Some(82_000), 1),
        entry(4, Some(83_000), 1),
    ];
    let layout = GridLayout {
        columns: 2,
        row_spacing_m: f32::MAX,
        column_spacing_m: 4.0,
        stagger_m: f32::MAX,
    };
    assert_eq!(
        build_grid(&entries, &layout),
        Err(GridError::NonFiniteLayout)
    );
}

#[test]
fn negative_spacing_errors() {
    let entries = [entry(1, Some(80_000), 1)];

    let bad_layouts = [
        GridLayout {
            row_spacing_m: -0.1,
            ..GridLayout::default()
        },
        GridLayout {
            column_spacing_m: -4.0,
            ..GridLayout::default()
        },
        GridLayout {
            stagger_m: -1.0,
            ..GridLayout::default()
        },
    ];

    for layout in bad_layouts {
        assert_eq!(
            build_grid(&entries, &layout),
            Err(GridError::NegativeSpacing)
        );
    }
}

#[test]
fn zero_and_negative_zero_spacing_normalize_to_positive_zero() {
    let entries = [entry(1, Some(80_000), 1), entry(2, Some(81_000), 1)];
    let layout = GridLayout {
        columns: 2,
        row_spacing_m: -0.0,
        column_spacing_m: -0.0,
        stagger_m: -0.0,
    };
    let slots = build_grid(&entries, &layout).expect("zero spacing allowed");
    for slot in slots {
        assert_eq!(slot.offset[0].to_bits(), 0.0f32.to_bits());
        assert_eq!(slot.offset[1].to_bits(), 0.0f32.to_bits());
    }
}

#[test]
fn reverse_top_zero_four_and_full() {
    let order = [10, 20, 30, 40, 50, 60];
    assert_eq!(reverse_top(&order, 0), Ok(order.to_vec()));
    assert_eq!(reverse_top(&order, 4), Ok(vec![40, 30, 20, 10, 50, 60]));
    assert_eq!(
        reverse_top(&order, order.len()),
        Ok(vec![60, 50, 40, 30, 20, 10])
    );
    assert_eq!(reverse_top(&[], 0), Ok(vec![]));
}

#[test]
fn reverse_top_twice_is_identity() {
    let order = [1, 2, 3, 4, 5, 6, 7];
    for n in 0..=order.len() {
        let once = reverse_top(&order, n).expect("first reverse");
        let twice = reverse_top(&once, n).expect("second reverse");
        assert_eq!(twice, order, "reverse twice failed for n={n}");
    }
}

#[test]
fn reverse_top_too_large_error() {
    let order = [1, 2, 3];
    assert_eq!(
        reverse_top(&order, 4),
        Err(GridError::ReverseCountTooLarge { n: 4, len: 3 })
    );
    assert_eq!(
        reverse_top(&[], 1),
        Err(GridError::ReverseCountTooLarge { n: 1, len: 0 })
    );
}

#[test]
fn positions_one_based_and_contiguous() {
    let entries: Vec<QualiEntry> = (0..12)
        .rev()
        .map(|i| entry(100 + i, Some(80_000 + i * 100), u64::from(i)))
        .collect();
    let slots = build_grid(&entries, &GridLayout::default()).expect("12-car grid");
    let positions: Vec<u32> = slots.iter().map(|s| s.position).collect();
    assert_eq!(positions, (1..=12).collect::<Vec<u32>>());
    assert_eq!(
        slots.iter().map(|s| s.car_id).collect::<Vec<u32>>(),
        grid_order(&entries).expect("order")
    );
    // Verify GridSlot public field construction matches expectations.
    let first: GridSlot = slots[0];
    assert_eq!(first.position, 1);
}

#[test]
fn grid_error_display_is_non_empty() {
    let errors = [
        GridError::Empty,
        GridError::DuplicateCar(42),
        GridError::ZeroColumns,
        GridError::NonFiniteLayout,
        GridError::NegativeSpacing,
        GridError::ReverseCountTooLarge { n: 5, len: 3 },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
    }
}
