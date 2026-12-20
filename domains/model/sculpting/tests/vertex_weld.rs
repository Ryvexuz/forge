use std::time::Instant;

use sculpt::vertex_weld::{P3, WeldError, WeldResult, compact_unused, weld};

/// Builds a unit cube with 24 split vertices (4 per face, 6 faces, 12 triangles).
fn split_cube() -> (Vec<P3>, Vec<[u32; 3]>) {
    let faces: [[P3; 4]; 6] = [
        // +Z
        [
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [0.0, 1.0, 1.0],
        ],
        // -Z
        [
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ],
        // +X
        [
            [1.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 1.0, 1.0],
        ],
        // -X
        [
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
            [0.0, 1.0, 0.0],
        ],
        // +Y
        [
            [0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        // -Y
        [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
        ],
    ];

    let mut positions = Vec::with_capacity(24);
    let mut tris = Vec::with_capacity(12);
    for face in faces {
        let base = positions.len() as u32;
        positions.extend_from_slice(&face);
        tris.push([base, base + 1, base + 2]);
        tris.push([base, base + 2, base + 3]);
    }
    (positions, tris)
}

#[test]
fn empty_mesh() {
    let res = weld(&[], &[], 1e-6).expect("empty mesh succeeds");
    assert!(res.positions.is_empty());
    assert!(res.indices.is_empty());
    assert!(res.remap.is_empty());
    assert_eq!(res.removed_triangles, 0);

    let res_zero = weld(&[], &[], 0.0).expect("empty mesh with eps=0 succeeds");
    assert_eq!(res, res_zero);
}

#[test]
fn no_duplicates_unchanged() {
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let tris = vec![[0, 1, 2], [0, 2, 3], [0, 3, 1], [1, 3, 2]];

    let res = weld(&positions, &tris, 1e-4).expect("weld succeeds");
    assert_eq!(res.positions, positions);
    assert_eq!(res.indices, tris);
    assert_eq!(res.remap, vec![0, 1, 2, 3]);
    assert_eq!(res.removed_triangles, 0);
}

#[test]
fn cube_24_split_vertices_welds_to_8() {
    let (positions, tris) = split_cube();
    assert_eq!(positions.len(), 24);
    assert_eq!(tris.len(), 12);

    let res = weld(&positions, &tris, 1e-9).expect("cube weld succeeds");
    assert_eq!(res.positions.len(), 8);
    assert_eq!(res.indices.len(), 12);
    assert_eq!(res.removed_triangles, 0);
    assert_eq!(res.remap.len(), 24);

    // Every original vertex maps to an identical position in the welded output.
    for (orig_idx, &orig_pos) in positions.iter().enumerate() {
        let welded_idx = res.remap[orig_idx] as usize;
        assert_eq!(res.positions[welded_idx], orig_pos);
    }

    // All 12 triangles preserve exact vertex coordinates.
    for (orig_tri, welded_tri) in tris.iter().zip(res.indices.iter()) {
        for corner in 0..3 {
            assert_eq!(
                positions[orig_tri[corner] as usize],
                res.positions[welded_tri[corner] as usize]
            );
        }
    }
}

#[test]
fn eps_zero_exact_duplicates_only() {
    let tiny = f64::EPSILON;
    let positions: Vec<P3> = vec![
        [1.0, 2.0, 3.0],
        [1.0, 2.0, 3.0],        // exact duplicate of 0
        [1.0 + tiny, 2.0, 3.0], // differs by 1 ULP -> must stay separate
        [4.0, 5.0, 6.0],
        [4.0, 5.0, 6.0], // exact duplicate of 3
    ];
    let tris = vec![[0, 2, 3], [1, 2, 4]];

    let res = weld(&positions, &tris, 0.0).expect("eps=0 succeeds");
    assert_eq!(res.positions.len(), 3);
    assert_eq!(res.remap, vec![0, 0, 1, 2, 2]);
    assert_eq!(res.indices, vec![[0, 1, 2], [0, 1, 2]]);
    assert_eq!(res.removed_triangles, 0);
}

#[test]
fn neg_zero_and_pos_zero_merge_bit_exact_representative() {
    let positions: Vec<P3> = vec![
        [-0.0, 0.0, -0.0],
        [0.0, -0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    ];
    let tris = vec![[1, 2, 3]];

    // Exact mode (eps == 0.0)
    let res0 = weld(&positions, &tris, 0.0).expect("eps=0 merges -0.0 and 0.0");
    assert_eq!(res0.positions.len(), 3);
    assert_eq!(res0.remap, vec![0, 0, 1, 2]);
    assert_eq!(res0.indices, vec![[0, 1, 2]]);
    // Representative is index 0: its exact bits (including -0.0 sign) are preserved.
    assert_eq!(res0.positions[0][0].to_bits(), (-0.0_f64).to_bits());
    assert_eq!(res0.positions[0][1].to_bits(), (0.0_f64).to_bits());
    assert_eq!(res0.positions[0][2].to_bits(), (-0.0_f64).to_bits());

    // Positive eps also merges -0.0 and +0.0 and keeps representative bits.
    let res_eps = weld(&positions, &tris, 1e-9).expect("eps>0 merges -0.0 and 0.0");
    assert_eq!(res_eps.positions.len(), 3);
    assert_eq!(res_eps.remap, vec![0, 0, 1, 2]);
    assert_eq!(res_eps.positions[0][0].to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn near_duplicates_within_eps_merge() {
    let eps = 1e-3;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],
        [0.5 * eps, 0.5 * eps, 0.5 * eps], // dist = sqrt(0.75)*eps < eps
        [eps, 0.0, 0.0],                   // dist = eps (boundary inclusive)
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    ];
    let tris = vec![[1, 3, 4], [2, 3, 4]];

    let res = weld(&positions, &tris, eps).expect("near duplicates weld");
    assert_eq!(res.positions.len(), 3);
    assert_eq!(res.remap, vec![0, 0, 0, 1, 2]);
    // Representative is exact copy of index 0, no averaging.
    assert_eq!(res.positions[0], [0.0, 0.0, 0.0]);
    assert_eq!(res.indices, vec![[0, 1, 2], [0, 1, 2]]);
}

#[test]
fn just_outside_eps_does_not_merge() {
    let eps = 1e-3;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],
        [eps * 1.000_001, 0.0, 0.0], // axis-aligned just outside eps
        [-0.6 * eps, -0.6 * eps, -0.6 * eps], // L_inf <= eps, but L2 = sqrt(1.08)*eps > eps
    ];
    let tris = vec![[0, 1, 2]];

    let res = weld(&positions, &tris, eps).expect("weld succeeds");
    assert_eq!(res.positions.len(), 3);
    assert_eq!(res.remap, vec![0, 1, 2]);
    assert_eq!(res.indices, vec![[0, 1, 2]]);
    assert_eq!(res.removed_triangles, 0);
}

#[test]
fn chaining_is_greedy_representative_based() {
    // a-b within eps (0.7*eps), b-c within eps (0.7*eps), a-c NOT within eps (1.4*eps).
    // Greedy representative clustering: b joins a, c stays separate from a.
    let eps = 1e-2;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],       // a -> rep 0
        [0.7 * eps, 0.0, 0.0], // b -> joins rep 0 (a)
        [1.4 * eps, 0.0, 0.0], // c -> dist(a, c) = 1.4*eps > eps -> new rep 1
        [2.0 * eps, 0.0, 0.0], // d -> dist(c, d) = 0.6*eps <= eps -> joins rep 1 (c)
    ];

    let res = weld(&positions, &[], eps).expect("chaining test succeeds");
    assert_eq!(res.positions.len(), 2);
    assert_eq!(res.positions[0], positions[0]);
    assert_eq!(res.positions[1], positions[2]);
    assert_eq!(res.remap, vec![0, 0, 1, 1]);
}

#[test]
fn degenerate_triangle_removal_count() {
    let eps = 1e-3;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],
        [1e-4, 0.0, 0.0], // welds to 0
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1e-4, 0.0], // welds to 2
    ];
    let tris = vec![
        [0, 2, 3], // survives -> [0, 1, 2]
        [0, 1, 2], // 0 and 1 collapse -> degenerate
        [2, 4, 3], // 2 and 4 collapse -> degenerate
        [1, 3, 0], // 1 and 0 collapse -> degenerate
        [1, 4, 3], // survives -> [0, 1, 2] (duplicate triangle kept)
    ];

    let res = weld(&positions, &tris, eps).expect("weld succeeds");
    assert_eq!(res.positions.len(), 3);
    assert_eq!(res.removed_triangles, 3);
    assert_eq!(res.indices, vec![[0, 1, 2], [0, 1, 2]]);
}

#[test]
fn all_degenerate_mesh() {
    let eps = 1e-2;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],
        [1e-3, 0.0, 0.0],
        [0.0, 1e-3, 0.0],
        [5.0, 5.0, 5.0],
    ];
    let tris = vec![[0, 1, 2], [0, 1, 3], [1, 2, 3], [0, 0, 3]];

    let res = weld(&positions, &tris, eps).expect("all-degenerate weld succeeds");
    assert_eq!(res.positions.len(), 2);
    assert!(res.indices.is_empty());
    assert_eq!(res.removed_triangles, 4);
    assert_eq!(res.remap, vec![0, 0, 0, 1]);
}

#[test]
fn remap_correctness_and_bit_exact_positions() {
    let eps = 1e-2;
    let positions: Vec<P3> = vec![
        [10.123_456_789, -2.5, 3.25],
        [20.0, 0.0, 0.0],
        [10.123_456_789 + 5e-3, -2.5, 3.25], // merges into 0
        [30.0, 1.0, -1.0],
        [20.0, 3e-3, -3e-3],                 // merges into 1
        [10.123_456_789, -2.5 + 1e-3, 3.25], // merges into 0
    ];
    let tris = vec![[2, 4, 3], [5, 1, 3]];

    let res = weld(&positions, &tris, eps).expect("weld succeeds");
    assert_eq!(res.remap.len(), positions.len());
    assert_eq!(res.remap, vec![0, 1, 0, 2, 1, 0]);
    assert_eq!(res.positions.len(), 3);

    // Every output position is bit-exact equal to its representative.
    assert_eq!(res.positions[0][0].to_bits(), positions[0][0].to_bits());
    assert_eq!(res.positions[1][0].to_bits(), positions[1][0].to_bits());
    assert_eq!(res.positions[2][0].to_bits(), positions[3][0].to_bits());

    // Every original vertex is within eps of its mapped output position.
    for (i, &p) in positions.iter().enumerate() {
        let q = res.positions[res.remap[i] as usize];
        let d2 = (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
        assert!(d2 <= eps * eps);
    }
}

#[test]
fn representative_is_lowest_original_index_across_cells() {
    // Place two representatives in different grid cells that are BOTH within eps of a third
    // vertex. The third vertex must join the lower-index representative, regardless of which
    // neighbour cell happens to be visited first.
    let eps = 1.0;
    let positions: Vec<P3> = vec![
        [1.1, 0.0, 0.0], // rep 0 in cell (1, 0, 0)
        [0.0, 0.0, 0.0], // rep 1 in cell (0, 0, 0), dist to rep 0 is 1.1 > eps
        [0.6, 0.0, 0.0], // in cell (0, 0, 0): dist to rep 0 is 0.5 <= eps, dist to rep 1 is 0.6 <= eps
    ];

    let res = weld(&positions, &[], eps).expect("weld succeeds");
    assert_eq!(res.positions.len(), 2);
    assert_eq!(res.positions[0], positions[0]);
    assert_eq!(res.positions[1], positions[1]);
    // Vertex 2 MUST join rep 0 (lowest original index), even though rep 1 shares cell (0,0,0).
    assert_eq!(res.remap, vec![0, 1, 0]);
}

#[test]
fn stable_ordering_by_first_representative_appearance() {
    let eps = 1e-4;
    let positions: Vec<P3> = vec![
        [5.0, 0.0, 0.0],   // rep 0
        [1.0, 0.0, 0.0],   // rep 1
        [5.0, 1e-5, 0.0],  // joins 0
        [9.0, 0.0, 0.0],   // rep 2
        [1.0, -1e-5, 0.0], // joins 1
        [-3.0, 0.0, 0.0],  // rep 3
        [9.0, 0.0, 1e-5],  // joins 2
    ];

    let res = weld(&positions, &[], eps).expect("weld succeeds");
    assert_eq!(
        res.positions,
        vec![
            [5.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [9.0, 0.0, 0.0],
            [-3.0, 0.0, 0.0],
        ]
    );
    assert_eq!(res.remap, vec![0, 1, 0, 2, 1, 3, 2]);
}

#[test]
fn compact_unused_drops_unreferenced_vertices_and_updates_remap() {
    let eps = 1e-3;
    let positions: Vec<P3> = vec![
        [0.0, 0.0, 0.0],  // rep 0 - unused (only in collapsed tri)
        [1e-4, 0.0, 0.0], // joins 0 - unused
        [1.0, 0.0, 0.0],  // rep 1 - used -> compacted 0
        [2.0, 0.0, 0.0],  // rep 2 - isolated, unused
        [0.0, 1.0, 0.0],  // rep 3 - used -> compacted 1
        [0.0, 0.0, 1.0],  // rep 4 - used -> compacted 2
        [1.0, 1e-4, 0.0], // joins 1 -> compacted 0
    ];
    let tris = vec![
        [0, 1, 2], // degenerate (0 and 1 weld) -> removed
        [6, 4, 5], // survives: welded [1, 3, 4] -> compacted [0, 1, 2]
    ];

    let welded = weld(&positions, &tris, eps).expect("weld succeeds");
    assert_eq!(welded.positions.len(), 5);
    assert_eq!(welded.indices, vec![[1, 3, 4]]);
    assert_eq!(welded.removed_triangles, 1);

    let compacted = compact_unused(welded);
    assert_eq!(
        compacted.positions,
        vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    );
    assert_eq!(compacted.indices, vec![[0, 1, 2]]);
    assert_eq!(compacted.removed_triangles, 1);
    assert_eq!(
        compacted.remap,
        vec![u32::MAX, u32::MAX, 0, u32::MAX, 1, 2, 0]
    );

    // Compaction is idempotent.
    let again = compact_unused(compacted.clone());
    assert_eq!(again, compacted);
}

#[test]
fn compact_unused_when_all_triangles_removed() {
    let welded = WeldResult {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        indices: vec![],
        remap: vec![0, 0, 1],
        removed_triangles: 2,
    };
    let compacted = compact_unused(welded);
    assert!(compacted.positions.is_empty());
    assert!(compacted.indices.is_empty());
    assert_eq!(compacted.remap, vec![u32::MAX, u32::MAX, u32::MAX]);
    assert_eq!(compacted.removed_triangles, 2);
}

#[test]
fn vertices_on_grid_cell_boundaries_merge() {
    let eps = 0.01;
    let delta = 1e-6;
    // Pairs straddling 0, +eps, -eps, and a 3D cell corner (eps, -eps, 2*eps).
    let positions: Vec<P3> = vec![
        [-delta, -delta, -delta],
        [delta, delta, delta], // merges with 0 across origin corner
        [eps - delta, 0.0, 0.0],
        [eps + delta, 0.0, 0.0], // merges with 2 across +eps plane
        [-eps - delta, -eps - delta, 2.0 * eps - delta],
        [-eps + delta, -eps + delta, 2.0 * eps + delta], // merges with 4 across 3D corner
        [10.0 * eps - 0.4 * eps, 0.0, 0.0],
        [10.0 * eps + 0.4 * eps, 0.0, 0.0], // dist = 0.8*eps across 10*eps boundary
    ];

    let res = weld(&positions, &[], eps).expect("boundary weld succeeds");
    assert_eq!(res.positions.len(), 4);
    assert_eq!(res.remap, vec![0, 0, 1, 1, 2, 2, 3, 3]);
}

#[test]
fn large_coordinates_1e9_with_eps_1e_3() {
    let base = 1e9_f64;
    let eps = 1e-3_f64;
    // Note: at 1e9, f64 ULP is ~1.19e-7, so 9e-4 is unambiguously <= 1e-3.
    let positions: Vec<P3> = vec![
        [base, -base, base],
        [base + 5e-4, -base - 5e-4, base + 5e-4], // dist = sqrt(3)*5e-4 ≈ 8.66e-4 <= 1e-3 -> merges
        [base + 9e-4, -base, base],               // dist = 9e-4 <= 1e-3 -> merges
        [base + 2e-3, -base, base],               // dist = 2e-3 > 1e-3 -> separate
        [base + 2e-3 - 1e-5, -base + 1e-5, base], // merges into 3 (dist ≈ 1.41e-5)
        [base, -base + 1.0, base],                // distant vertex
    ];
    let tris = vec![[0, 3, 5], [1, 4, 5], [0, 1, 2]];

    let res = weld(&positions, &tris, eps).expect("large-coord weld succeeds");
    assert_eq!(res.positions.len(), 3);
    assert_eq!(res.remap, vec![0, 0, 0, 1, 1, 2]);
    assert_eq!(res.indices, vec![[0, 1, 2], [0, 1, 2]]);
    assert_eq!(res.removed_triangles, 1);
    assert_eq!(res.positions[0], positions[0]);
    assert_eq!(res.positions[1], positions[3]);
    assert_eq!(res.positions[2], positions[5]);
}

#[test]
fn index_out_of_range_errors() {
    let positions: Vec<P3> = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let tris = vec![[0, 1, 2], [0, 3, 2], [99, 1, 2]];
    let err = weld(&positions, &tris, 1e-5).expect_err("must reject out-of-range index");
    assert_eq!(err, WeldError::IndexOutOfRange { tri: 1 });

    // Empty positions with non-empty triangles must also fail cleanly.
    let err_empty = weld(&[], &[[0, 0, 0]], 1e-5).expect_err("empty positions with tri must fail");
    assert_eq!(err_empty, WeldError::IndexOutOfRange { tri: 0 });
}

#[test]
fn non_finite_positions_and_epsilon_errors() {
    let valid_pos = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];

    assert_eq!(
        weld(&[[f64::NAN, 0.0, 0.0]], &[], 1e-5),
        Err(WeldError::NonFinite)
    );
    assert_eq!(
        weld(&[[0.0, f64::INFINITY, 0.0]], &[], 1e-5),
        Err(WeldError::NonFinite)
    );
    assert_eq!(
        weld(&[[0.0, 0.0, f64::NEG_INFINITY]], &[], 1e-5),
        Err(WeldError::NonFinite)
    );
    assert_eq!(weld(&valid_pos, &[], f64::NAN), Err(WeldError::NonFinite));
    assert_eq!(
        weld(&valid_pos, &[], f64::INFINITY),
        Err(WeldError::NonFinite)
    );
    assert_eq!(
        weld(&valid_pos, &[], f64::NEG_INFINITY),
        Err(WeldError::NonFinite)
    );
}

#[test]
fn negative_epsilon_errors_and_neg_zero_allowed() {
    let positions = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]];
    assert_eq!(
        weld(&positions, &[], -1e-12),
        Err(WeldError::NegativeEpsilon)
    );
    assert_eq!(weld(&positions, &[], -1.0), Err(WeldError::NegativeEpsilon));

    // -0.0 is equal to 0.0 in IEEE-754 and performs exact welding.
    let res = weld(&positions, &[], -0.0).expect("-0.0 eps is treated as 0.0");
    assert_eq!(res.positions.len(), 1);
    assert_eq!(res.remap, vec![0, 0]);
}

#[test]
fn deterministic_across_repeated_runs() {
    // Build a deterministic pseudo-random cloud with near-duplicates.
    let mut positions = Vec::with_capacity(2000);
    let mut state: u64 = 0x5EED_CAFE_BABE_1234;
    let mut next_f64 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let bits = (state >> 11) as f64 / ((1_u64 << 53) as f64);
        bits * 10.0 - 5.0
    };

    for _ in 0..1000 {
        let p = [next_f64(), next_f64(), next_f64()];
        positions.push(p);
        positions.push([
            p[0] + (next_f64() * 1e-4),
            p[1] + (next_f64() * 1e-4),
            p[2] + (next_f64() * 1e-4),
        ]);
    }
    let tris: Vec<[u32; 3]> = (0..600)
        .map(|i| [(i * 3) as u32, (i * 3 + 1) as u32, (i * 3 + 2) as u32])
        .collect();

    let first = weld(&positions, &tris, 1e-3).expect("run 0 succeeds");
    for _ in 0..5 {
        let next = weld(&positions, &tris, 1e-3).expect("repeat run succeeds");
        assert_eq!(first, next);
    }
}

#[test]
fn extreme_epsilon_values_no_overflow_or_underflow() {
    // Subnormal / tiny eps where eps * eps underflows to 0.0.
    let tiny = 1e-200;
    let pos_tiny = vec![
        [0.0, 0.0, 0.0],
        [0.5 * tiny, 0.0, 0.0],
        [2.0 * tiny, 0.0, 0.0],
    ];
    let res_tiny = weld(&pos_tiny, &[], tiny).expect("tiny eps succeeds");
    assert_eq!(res_tiny.positions.len(), 2);
    assert_eq!(res_tiny.remap, vec![0, 0, 1]);

    // Huge eps where eps * eps overflows to +Inf.
    let huge = 1e200;
    let pos_huge = vec![
        [0.0, 0.0, 0.0],
        [0.5 * huge, 0.0, 0.0],
        [2.0 * huge, 0.0, 0.0],
    ];
    let res_huge = weld(&pos_huge, &[], huge).expect("huge eps succeeds");
    assert_eq!(res_huge.positions.len(), 2);
    assert_eq!(res_huge.remap, vec![0, 0, 1]);
}

#[test]
fn error_display_messages_are_non_empty() {
    let errors = [
        WeldError::NonFinite,
        WeldError::NegativeEpsilon,
        WeldError::IndexOutOfRange { tri: 7 },
        WeldError::TooManyVertices,
    ];
    for e in errors {
        let msg = e.to_string();
        assert!(!msg.is_empty());
    }
    assert!(
        WeldError::IndexOutOfRange { tri: 7 }
            .to_string()
            .contains('7')
    );
}

#[test]
fn performance_100k_vertices_under_500ms() {
    // 100,000 vertices arranged as 50,000 distinct grid points each duplicated once with small jitter.
    const UNIQUE: usize = 50_000;
    const TOTAL: usize = UNIQUE * 2;
    let mut positions = Vec::with_capacity(TOTAL);
    for i in 0..UNIQUE {
        let x = (i % 100) as f64;
        let y = ((i / 100) % 100) as f64;
        let z = (i / 10_000) as f64;
        positions.push([x, y, z]);
        positions.push([x + 1e-6, y - 1e-6, z + 1e-6]);
    }
    let mut tris = Vec::with_capacity(UNIQUE);
    for i in 0..UNIQUE {
        let a = (2 * i) as u32;
        let b = (2 * ((i + 1) % UNIQUE)) as u32;
        let c = (2 * ((i + 100) % UNIQUE) + 1) as u32;
        tris.push([a, b, c]);
    }

    let start = Instant::now();
    let res = weld(&positions, &tris, 1e-4).expect("100k weld succeeds");
    let elapsed = start.elapsed();

    assert_eq!(res.positions.len(), UNIQUE);
    assert_eq!(res.remap.len(), TOTAL);
    assert_eq!(res.removed_triangles, 0);
    assert!(
        elapsed.as_millis() < 500,
        "100k-vertex weld took {:?}, expected < 500ms",
        elapsed
    );
}
