//! Comprehensive test suite for `adaptive_render::hilbert_curve`.

use std::error::Error;

use adaptive_render::hilbert_curve::{
    HilbertError, MAX_ORDER_2D, MAX_ORDER_3D, hilbert2_decode, hilbert2_encode, hilbert3_decode,
    hilbert3_encode, sort_by_hilbert2,
};

fn manhattan2(a: (u32, u32), b: (u32, u32)) -> u64 {
    u64::from(a.0.abs_diff(b.0)) + u64::from(a.1.abs_diff(b.1))
}

fn manhattan3(a: (u32, u32, u32), b: (u32, u32, u32)) -> u64 {
    u64::from(a.0.abs_diff(b.0)) + u64::from(a.1.abs_diff(b.1)) + u64::from(a.2.abs_diff(b.2))
}

fn lcg_next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state
}

#[test]
fn hilbert2_order1_golden_values() {
    let expected = [((0, 0), 0u64), ((0, 1), 1), ((1, 1), 2), ((1, 0), 3)];
    for &((x, y), d) in &expected {
        assert_eq!(hilbert2_encode(1, x, y), Ok(d));
        assert_eq!(hilbert2_decode(1, d), Ok((x, y)));
    }
}

#[test]
fn hilbert2_order2_full_golden_table() {
    let expected: [(u64, (u32, u32)); 16] = [
        (0, (0, 0)),
        (1, (1, 0)),
        (2, (1, 1)),
        (3, (0, 1)),
        (4, (0, 2)),
        (5, (0, 3)),
        (6, (1, 3)),
        (7, (1, 2)),
        (8, (2, 2)),
        (9, (2, 3)),
        (10, (3, 3)),
        (11, (3, 2)),
        (12, (3, 1)),
        (13, (2, 1)),
        (14, (2, 0)),
        (15, (3, 0)),
    ];

    for &(d, (x, y)) in &expected {
        assert_eq!(hilbert2_decode(2, d), Ok((x, y)), "decode failed for d={d}");
        assert_eq!(
            hilbert2_encode(2, x, y),
            Ok(d),
            "encode failed for ({x}, {y})"
        );
    }

    for pair in expected.windows(2) {
        assert_eq!(manhattan2(pair[0].1, pair[1].1), 1);
    }
}

#[test]
fn hilbert2_bijection_exhaustive_orders_1_to_5() {
    for order in 1..=5 {
        let side = 1u32 << order;
        let cells = 1usize << (2 * order);
        let mut seen_d = vec![false; cells];

        for y in 0..side {
            for x in 0..side {
                let d = hilbert2_encode(order, x, y).expect("valid 2D coord");
                assert!(d < cells as u64);
                let idx = usize::try_from(d).expect("fits usize");
                assert!(!seen_d[idx], "duplicate d={d} at order={order}");
                seen_d[idx] = true;
                assert_eq!(hilbert2_decode(order, d), Ok((x, y)));
            }
        }
        assert!(seen_d.into_iter().all(|v| v));

        for d in 0..(cells as u64) {
            let (x, y) = hilbert2_decode(order, d).expect("valid 2D index");
            assert!(x < side && y < side);
            assert_eq!(hilbert2_encode(order, x, y), Ok(d));
        }
    }
}

#[test]
fn hilbert2_adjacency_exhaustive_order_6() {
    let order = 6;
    let side = 1u32 << order;
    let cells = 1u64 << (2 * order);
    let mut visited = vec![false; (side as usize) * (side as usize)];

    let mut prev = hilbert2_decode(order, 0).expect("d=0 valid");
    assert_eq!(prev, (0, 0));
    visited[0] = true;

    for d in 1..cells {
        let curr = hilbert2_decode(order, d).expect("valid index");
        assert_eq!(
            manhattan2(prev, curr),
            1,
            "non-adjacent step at d={d}: {prev:?} -> {curr:?}"
        );
        assert_eq!(hilbert2_encode(order, curr.0, curr.1), Ok(d));
        let flat = (curr.1 as usize) * (side as usize) + (curr.0 as usize);
        assert!(!visited[flat], "revisited cell {curr:?} at d={d}");
        visited[flat] = true;
        prev = curr;
    }

    assert!(visited.into_iter().all(|v| v));
}

#[test]
fn hilbert3_order1_golden_values() {
    let expected: [(u64, (u32, u32, u32)); 8] = [
        (0, (0, 0, 0)),
        (1, (0, 0, 1)),
        (2, (0, 1, 1)),
        (3, (0, 1, 0)),
        (4, (1, 1, 0)),
        (5, (1, 1, 1)),
        (6, (1, 0, 1)),
        (7, (1, 0, 0)),
    ];

    for &(d, (x, y, z)) in &expected {
        assert_eq!(hilbert3_decode(1, d), Ok((x, y, z)));
        assert_eq!(hilbert3_encode(1, x, y, z), Ok(d));
    }

    for pair in expected.windows(2) {
        assert_eq!(manhattan3(pair[0].1, pair[1].1), 1);
    }
}

#[test]
fn hilbert3_bijection_exhaustive_orders_1_to_3() {
    for order in 1..=3 {
        let side = 1u32 << order;
        let cells = 1usize << (3 * order);
        let mut seen_d = vec![false; cells];

        for z in 0..side {
            for y in 0..side {
                for x in 0..side {
                    let d = hilbert3_encode(order, x, y, z).expect("valid 3D coord");
                    assert!(d < cells as u64);
                    let idx = usize::try_from(d).expect("fits usize");
                    assert!(!seen_d[idx], "duplicate d={d} at order={order}");
                    seen_d[idx] = true;
                    assert_eq!(hilbert3_decode(order, d), Ok((x, y, z)));
                }
            }
        }
        assert!(seen_d.into_iter().all(|v| v));

        for d in 0..(cells as u64) {
            let (x, y, z) = hilbert3_decode(order, d).expect("valid 3D index");
            assert!(x < side && y < side && z < side);
            assert_eq!(hilbert3_encode(order, x, y, z), Ok(d));
        }
    }
}

#[test]
fn hilbert3_adjacency_exhaustive_order_4() {
    let order = 4;
    let side = 1u32 << order;
    let cells = 1u64 << (3 * order);
    let side_usize = side as usize;
    let mut visited = vec![false; side_usize * side_usize * side_usize];

    let mut prev = hilbert3_decode(order, 0).expect("d=0 valid");
    assert_eq!(prev, (0, 0, 0));
    visited[0] = true;

    for d in 1..cells {
        let curr = hilbert3_decode(order, d).expect("valid 3D index");
        assert_eq!(
            manhattan3(prev, curr),
            1,
            "non-adjacent 3D step at d={d}: {prev:?} -> {curr:?}"
        );
        assert_eq!(hilbert3_encode(order, curr.0, curr.1, curr.2), Ok(d));
        let flat =
            ((curr.2 as usize) * side_usize + (curr.1 as usize)) * side_usize + (curr.0 as usize);
        assert!(!visited[flat], "revisited 3D cell {curr:?} at d={d}");
        visited[flat] = true;
        prev = curr;
    }

    assert!(visited.into_iter().all(|v| v));
}

#[test]
fn origin_maps_to_zero_2d_all_orders() {
    for order in 1..=MAX_ORDER_2D {
        assert_eq!(hilbert2_encode(order, 0, 0), Ok(0));
        assert_eq!(hilbert2_decode(order, 0), Ok((0, 0)));
    }
}

#[test]
fn origin_maps_to_zero_3d_all_orders() {
    for order in 1..=MAX_ORDER_3D {
        assert_eq!(hilbert3_encode(order, 0, 0, 0), Ok(0));
        assert_eq!(hilbert3_decode(order, 0), Ok((0, 0, 0)));
    }
}

#[test]
fn hilbert2_max_order_31_corners_and_boundaries() {
    let order = MAX_ORDER_2D;
    let max_coord = (1u32 << order) - 1;
    let max_index = (1u64 << (2 * order)) - 1;
    let mid = 1u32 << (order - 1);

    let coords = [
        (0, 0),
        (0, max_coord),
        (max_coord, max_coord),
        (max_coord, 0),
        (mid, mid),
        (mid - 1, mid - 1),
        (mid, mid - 1),
        (mid - 1, mid),
    ];

    for &(x, y) in &coords {
        let d = hilbert2_encode(order, x, y).expect("corner valid at order 31");
        assert!(d <= max_index);
        assert_eq!(hilbert2_decode(order, d), Ok((x, y)));
    }

    // Order 31 is odd, so the curve ends at (max_coord, 0).
    assert_eq!(hilbert2_decode(order, 0), Ok((0, 0)));
    assert_eq!(hilbert2_decode(order, max_index), Ok((max_coord, 0)));
    assert_eq!(hilbert2_encode(order, max_coord, 0), Ok(max_index));

    // Verify adjacency at extreme and quadrant-boundary indices.
    let quadrant = 1u64 << (2 * (order - 1));
    for &d in &[
        0u64,
        quadrant - 1,
        2 * quadrant - 1,
        3 * quadrant - 1,
        max_index - 1,
    ] {
        let a = hilbert2_decode(order, d).expect("d valid");
        let b = hilbert2_decode(order, d + 1).expect("d+1 valid");
        assert_eq!(manhattan2(a, b), 1);
    }
}

#[test]
fn hilbert3_max_order_21_corners_and_boundaries() {
    let order = MAX_ORDER_3D;
    let max_coord = (1u32 << order) - 1;
    let max_index = (1u64 << (3 * order)) - 1;
    let mid = 1u32 << (order - 1);

    let corners = [
        (0, 0, 0),
        (0, 0, max_coord),
        (0, max_coord, 0),
        (0, max_coord, max_coord),
        (max_coord, 0, 0),
        (max_coord, 0, max_coord),
        (max_coord, max_coord, 0),
        (max_coord, max_coord, max_coord),
        (mid, mid, mid),
        (mid - 1, mid, mid - 1),
    ];

    for &(x, y, z) in &corners {
        let d = hilbert3_encode(order, x, y, z).expect("3D corner valid at order 21");
        assert!(d <= max_index);
        assert_eq!(hilbert3_decode(order, d), Ok((x, y, z)));
    }

    // Verify adjacency at extreme and octant-boundary indices.
    let octant = 1u64 << (3 * (order - 1));
    let mut boundary_indices = vec![0u64, max_index - 1];
    for k in 1..8u64 {
        boundary_indices.push(k * octant - 1);
    }
    for d in boundary_indices {
        let a = hilbert3_decode(order, d).expect("d valid");
        let b = hilbert3_decode(order, d + 1).expect("d+1 valid");
        assert_eq!(manhattan3(a, b), 1);
        assert_eq!(hilbert3_encode(order, a.0, a.1, a.2), Ok(d));
        assert_eq!(hilbert3_encode(order, b.0, b.1, b.2), Ok(d + 1));
    }
}

#[test]
fn hilbert2_invalid_order_rejected() {
    for &bad_order in &[0u32, 32, 33, u32::MAX] {
        let expected = HilbertError::InvalidOrder {
            order: bad_order,
            max: MAX_ORDER_2D,
        };
        assert_eq!(hilbert2_encode(bad_order, 0, 0), Err(expected));
        assert_eq!(hilbert2_decode(bad_order, 0), Err(expected));
        assert_eq!(sort_by_hilbert2(bad_order, &[(0, 0)]), Err(expected));
        assert_eq!(sort_by_hilbert2(bad_order, &[]), Err(expected));
    }
}

#[test]
fn hilbert3_invalid_order_rejected() {
    for &bad_order in &[0u32, 22, 23, 31, u32::MAX] {
        let expected = HilbertError::InvalidOrder {
            order: bad_order,
            max: MAX_ORDER_3D,
        };
        assert_eq!(hilbert3_encode(bad_order, 0, 0, 0), Err(expected));
        assert_eq!(hilbert3_decode(bad_order, 0), Err(expected));
    }
}

#[test]
fn hilbert2_coord_out_of_range() {
    for &order in &[1u32, 4, 16, MAX_ORDER_2D] {
        let side = 1u64 << order;
        let bad = 1u32 << order;
        assert_eq!(
            hilbert2_encode(order, bad, 0),
            Err(HilbertError::CoordOutOfRange { coord: bad, side })
        );
        assert_eq!(
            hilbert2_encode(order, 0, bad),
            Err(HilbertError::CoordOutOfRange { coord: bad, side })
        );
        assert_eq!(
            hilbert2_encode(order, u32::MAX, 0),
            Err(HilbertError::CoordOutOfRange {
                coord: u32::MAX,
                side
            })
        );
    }
}

#[test]
fn hilbert3_coord_out_of_range() {
    for &order in &[1u32, 4, 10, MAX_ORDER_3D] {
        let side = 1u64 << order;
        let bad = 1u32 << order;
        assert_eq!(
            hilbert3_encode(order, bad, 0, 0),
            Err(HilbertError::CoordOutOfRange { coord: bad, side })
        );
        assert_eq!(
            hilbert3_encode(order, 0, bad, 0),
            Err(HilbertError::CoordOutOfRange { coord: bad, side })
        );
        assert_eq!(
            hilbert3_encode(order, 0, 0, bad),
            Err(HilbertError::CoordOutOfRange { coord: bad, side })
        );
        assert_eq!(
            hilbert3_encode(order, 0, 0, u32::MAX),
            Err(HilbertError::CoordOutOfRange {
                coord: u32::MAX,
                side
            })
        );
    }
}

#[test]
fn hilbert2_index_out_of_range() {
    for &order in &[1u32, 4, 16, MAX_ORDER_2D] {
        let cells = 1u64 << (2 * order);
        assert_eq!(
            hilbert2_decode(order, cells),
            Err(HilbertError::IndexOutOfRange {
                index: cells,
                cells
            })
        );
        assert_eq!(
            hilbert2_decode(order, cells + 1),
            Err(HilbertError::IndexOutOfRange {
                index: cells + 1,
                cells
            })
        );
        assert_eq!(
            hilbert2_decode(order, u64::MAX),
            Err(HilbertError::IndexOutOfRange {
                index: u64::MAX,
                cells
            })
        );
    }
}

#[test]
fn hilbert3_index_out_of_range() {
    for &order in &[1u32, 4, 10, MAX_ORDER_3D] {
        let cells = 1u64 << (3 * order);
        assert_eq!(
            hilbert3_decode(order, cells),
            Err(HilbertError::IndexOutOfRange {
                index: cells,
                cells
            })
        );
        assert_eq!(
            hilbert3_decode(order, cells + 1),
            Err(HilbertError::IndexOutOfRange {
                index: cells + 1,
                cells
            })
        );
        assert_eq!(
            hilbert3_decode(order, u64::MAX),
            Err(HilbertError::IndexOutOfRange {
                index: u64::MAX,
                cells
            })
        );
    }
}

#[test]
fn sort_by_hilbert2_permutation_validity_and_monotonic_keys() {
    let order = 16;
    let mask = (1u32 << order) - 1;
    let mut rng = 0xDEAD_BEEF_CAFE_BABEu64;
    let points: Vec<(u32, u32)> = (0..512)
        .map(|_| {
            let x = ((lcg_next(&mut rng) >> 16) as u32) & mask;
            let y = ((lcg_next(&mut rng) >> 16) as u32) & mask;
            (x, y)
        })
        .collect();

    let perm = sort_by_hilbert2(order, &points).expect("valid points");
    assert_eq!(perm.len(), points.len());

    // Must be a valid permutation of 0..points.len().
    let mut seen = vec![false; points.len()];
    for &idx in &perm {
        assert!(idx < points.len());
        assert!(!seen[idx], "duplicate index {idx} in permutation");
        seen[idx] = true;
    }
    assert!(seen.into_iter().all(|v| v));

    // Keys along the sorted permutation must be non-decreasing.
    let keys: Vec<u64> = perm
        .iter()
        .map(|&idx| {
            let (x, y) = points[idx];
            hilbert2_encode(order, x, y).expect("valid point")
        })
        .collect();
    for pair in keys.windows(2) {
        assert!(pair[0] <= pair[1]);
    }
}

#[test]
fn sort_by_hilbert2_stability_on_duplicate_points() {
    // At order 2:
    // (3, 0) -> 15, (0, 0) -> 0, (1, 1) -> 2, (0, 2) -> 4
    let points = [
        (3, 0), // 0 -> d=15
        (1, 1), // 1 -> d=2
        (0, 0), // 2 -> d=0
        (1, 1), // 3 -> d=2
        (0, 2), // 4 -> d=4
        (0, 0), // 5 -> d=0
        (3, 0), // 6 -> d=15
        (1, 1), // 7 -> d=2
        (0, 0), // 8 -> d=0
    ];

    let perm = sort_by_hilbert2(2, &points).expect("valid points");
    assert_eq!(perm, vec![2, 5, 8, 1, 3, 7, 4, 0, 6]);
}

#[test]
fn sort_by_hilbert2_empty_and_singleton_inputs() {
    for &order in &[1u32, 8, MAX_ORDER_2D] {
        assert_eq!(sort_by_hilbert2(order, &[]), Ok(Vec::new()));
        assert_eq!(sort_by_hilbert2(order, &[(0, 0)]), Ok(vec![0]));
    }
}

#[test]
fn sort_by_hilbert2_rejects_out_of_range_point() {
    let points = [(0, 0), (1, 1), (4, 0), (2, 2)];
    assert_eq!(
        sort_by_hilbert2(2, &points),
        Err(HilbertError::CoordOutOfRange { coord: 4, side: 4 })
    );
}

#[test]
fn determinism_across_repeated_calls() {
    let points = [(7, 3), (0, 0), (15, 15), (7, 3), (2, 14), (9, 1)];
    let first_perm = sort_by_hilbert2(4, &points).expect("valid");
    let first_2d = hilbert2_encode(19, 123_456, 345_678).expect("valid");
    let first_2d_dec = hilbert2_decode(19, first_2d).expect("valid");
    let first_3d = hilbert3_encode(15, 12_345, 23_456, 31_234).expect("valid");
    let first_3d_dec = hilbert3_decode(15, first_3d).expect("valid");

    for _ in 0..32 {
        assert_eq!(sort_by_hilbert2(4, &points), Ok(first_perm.clone()));
        assert_eq!(hilbert2_encode(19, 123_456, 345_678), Ok(first_2d));
        assert_eq!(hilbert2_decode(19, first_2d), Ok(first_2d_dec));
        assert_eq!(hilbert3_encode(15, 12_345, 23_456, 31_234), Ok(first_3d));
        assert_eq!(hilbert3_decode(15, first_3d), Ok(first_3d_dec));
    }
}

#[test]
fn hilbert2_and_3d_subquadrant_and_suboctant_locality() {
    // Every index in the first quadrant [0, 4^(order-1)) maps inside [0, 2^(order-1))^2.
    let order2 = 5;
    let half2 = 1u32 << (order2 - 1);
    let quad_cells = 1u64 << (2 * (order2 - 1));
    for d in 0..quad_cells {
        let (x, y) = hilbert2_decode(order2, d).expect("valid");
        assert!(x < half2 && y < half2);
    }

    // Every index in the first octant [0, 8^(order-1)) maps inside [0, 2^(order-1))^3.
    let order3 = 4;
    let half3 = 1u32 << (order3 - 1);
    let oct_cells = 1u64 << (3 * (order3 - 1));
    for d in 0..oct_cells {
        let (x, y, z) = hilbert3_decode(order3, d).expect("valid");
        assert!(x < half3 && y < half3 && z < half3);
    }
}

#[test]
fn hilbert2_and_3d_high_order_sampled_adjacency_and_roundtrip() {
    let mut rng = 0x1234_5678_9ABC_DEF0u64;

    for &order in &[10u32, 20, MAX_ORDER_2D] {
        let cells = 1u64 << (2 * order);
        let mask = cells - 1;
        for _ in 0..256 {
            let d = (lcg_next(&mut rng) & mask).min(cells - 2);
            let a = hilbert2_decode(order, d).expect("valid 2D d");
            let b = hilbert2_decode(order, d + 1).expect("valid 2D d+1");
            assert_eq!(manhattan2(a, b), 1);
            assert_eq!(hilbert2_encode(order, a.0, a.1), Ok(d));
            assert_eq!(hilbert2_encode(order, b.0, b.1), Ok(d + 1));
        }
    }

    for &order in &[8u32, 15, MAX_ORDER_3D] {
        let cells = 1u64 << (3 * order);
        let mask = cells - 1;
        for _ in 0..256 {
            let d = (lcg_next(&mut rng) & mask).min(cells - 2);
            let a = hilbert3_decode(order, d).expect("valid 3D d");
            let b = hilbert3_decode(order, d + 1).expect("valid 3D d+1");
            assert_eq!(manhattan3(a, b), 1);
            assert_eq!(hilbert3_encode(order, a.0, a.1, a.2), Ok(d));
            assert_eq!(hilbert3_encode(order, b.0, b.1, b.2), Ok(d + 1));
        }
    }
}

#[test]
fn hilbert_error_display_and_error_trait() {
    let errors: [HilbertError; 3] = [
        HilbertError::InvalidOrder { order: 0, max: 31 },
        HilbertError::CoordOutOfRange { coord: 8, side: 8 },
        HilbertError::IndexOutOfRange {
            index: 64,
            cells: 64,
        },
    ];

    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let dyn_err: &dyn Error = &err;
        assert!(dyn_err.source().is_none());
    }
    assert!(errors[0].to_string().contains("31"));
    assert!(errors[1].to_string().contains('8'));
    assert!(errors[2].to_string().contains("64"));
}
