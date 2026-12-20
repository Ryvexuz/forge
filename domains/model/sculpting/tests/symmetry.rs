//! Integration tests for `sculpt::symmetry` (topological mirror symmetry mapping).

use sculpt::symmetry::{SymmetryAxis, SymmetryError, SymmetryMap, SymmetryOptions, SymmetrySide};

fn assert_involution(map: &SymmetryMap) {
    for (i, &mirror) in map.mirror_of.iter().enumerate() {
        if let Some(j) = mirror {
            let j_usize = j as usize;
            assert!(
                j_usize < map.mirror_of.len(),
                "mirror index {j} out of bounds for vertex {i}"
            );
            assert_eq!(
                map.mirror_of[j_usize],
                Some(i as u32),
                "involution violated: mirror_of[{i}] = Some({j}), but mirror_of[{j}] = {:?}",
                map.mirror_of[j_usize]
            );
        }
    }
    for &c in &map.center_verts {
        assert_eq!(
            map.mirror_of[c as usize],
            Some(c),
            "center vertex {c} does not map to itself"
        );
    }
    let self_mapped: Vec<u32> = map
        .mirror_of
        .iter()
        .enumerate()
        .filter_map(|(i, &m)| {
            if m == Some(i as u32) {
                Some(i as u32)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        map.center_verts, self_mapped,
        "center_verts must exactly match self-mapped vertices in ascending order"
    );
}

fn symmetric_cube_vertices(origin: [f64; 3], half: f64) -> Vec<[f64; 3]> {
    let mut verts = Vec::with_capacity(8);
    for &sx in &[-1.0, 1.0] {
        for &sy in &[-1.0, 1.0] {
            for &sz in &[-1.0, 1.0] {
                verts.push([
                    origin[0] + sx * half,
                    origin[1] + sy * half,
                    origin[2] + sz * half,
                ]);
            }
        }
    }
    verts
}

fn symmetric_grid_vertices(
    nx: i32,
    ny: i32,
    nz: i32,
    spacing: f64,
    origin: [f64; 3],
) -> Vec<[f64; 3]> {
    let mut verts = Vec::new();
    for ix in -nx..=nx {
        for iy in -ny..=ny {
            for iz in -nz..=nz {
                verts.push([
                    origin[0] + f64::from(ix) * spacing,
                    origin[1] + f64::from(iy) * spacing,
                    origin[2] + f64::from(iz) * spacing,
                ]);
            }
        }
    }
    verts
}

#[test]
fn symmetric_cube_full_mapping() {
    let positions = symmetric_cube_vertices([0.0, 0.0, 0.0], 1.0);
    let opts = SymmetryOptions::default();
    let map = SymmetryMap::build(&positions, opts).expect("valid symmetric cube");

    assert_eq!(map.len(), 8);
    assert!(!map.is_empty());
    assert_eq!(map.center_verts, Vec::<u32>::new());
    assert_eq!(map.asymmetric_vertices(), Vec::<u32>::new());
    assert!((map.coverage() - 1.0).abs() <= f64::EPSILON);
    assert_involution(&map);

    // Every vertex should map to its exact X-reflected partner.
    for (i, &p) in positions.iter().enumerate() {
        let j = map.mirror_of[i].expect("mapped") as usize;
        assert_ne!(i, j);
        assert_eq!(positions[j], [-p[0], p[1], p[2]]);
    }
}

#[test]
fn symmetric_grid_full_mapping_with_center_plane() {
    // 5 x 3 x 3 = 45 vertices; ix = 0 gives 3 * 3 = 9 center vertices.
    let positions = symmetric_grid_vertices(2, 1, 1, 0.5, [0.0, 0.0, 0.0]);
    let opts = SymmetryOptions::new(SymmetryAxis::X, 1e-5, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid symmetric grid");

    assert_eq!(map.len(), 45);
    assert_eq!(map.center_verts.len(), 9);
    assert_eq!(map.asymmetric_vertices(), Vec::<u32>::new());
    assert!((map.coverage() - 1.0).abs() <= f64::EPSILON);
    assert_involution(&map);

    for &c in &map.center_verts {
        assert!(map.is_center(c));
        assert_eq!(positions[c as usize][0], 0.0);
    }
}

#[test]
fn involution_holds_on_partial_and_noisy_mesh() {
    // Mix of exact pairs, noisy pairs, center vertices, asymmetric outliers, and near-duplicates.
    let positions = vec![
        [1.0, 0.0, 0.0],
        [-1.005, 0.002, -0.001], // within 0.02 of reflect(0)
        [0.01, 2.0, 0.0],        // center (|d| <= 0.02)
        [3.5, 1.0, -2.0],        // asymmetric
        [-1.015, 0.0, 0.0],      // competing near-duplicate on -X side
        [2.0, -1.0, 4.0],
        [-2.0, -1.0, 4.0],
        [-0.02, -3.0, 1.0], // center at exact boundary |d| == 0.02
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.02, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("partial symmetry allowed");

    assert_involution(&map);
    // Vertex 0 pairs with 1 (closer than 4); vertex 4 is rejected by mutual-pair check.
    assert_eq!(map.mirror_of[0], Some(1));
    assert_eq!(map.mirror_of[1], Some(0));
    assert_eq!(map.mirror_of[2], Some(2));
    assert_eq!(map.mirror_of[3], None);
    assert_eq!(map.mirror_of[4], None);
    assert_eq!(map.mirror_of[5], Some(6));
    assert_eq!(map.mirror_of[6], Some(5));
    assert_eq!(map.mirror_of[7], Some(7));
    assert_eq!(map.asymmetric_vertices(), vec![3, 4]);
    assert!((map.coverage() - 6.0 / 8.0).abs() <= 1e-12);
}

#[test]
fn single_asymmetric_vertex_reported_and_coverage_computed() {
    let mut positions = symmetric_cube_vertices([0.0, 0.0, 0.0], 1.0);
    positions.push([2.5, 0.3, -0.7]); // index 8 has no mirror
    let opts = SymmetryOptions::new(SymmetryAxis::X, 1e-4, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("partial map succeeds");

    assert_involution(&map);
    assert_eq!(map.asymmetric_vertices(), vec![8]);
    assert_eq!(map.mirror_of[8], None);
    assert!((map.coverage() - 8.0 / 9.0).abs() <= 1e-12);
}

#[test]
fn fully_asymmetric_mesh_has_zero_coverage() {
    let positions = vec![
        [1.0, 0.0, 0.0],
        [2.0, 1.0, 0.0],
        [3.0, -1.0, 2.0],
        [-5.0, 4.0, -3.0],
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 1e-3, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid build");

    assert_involution(&map);
    assert_eq!(map.coverage(), 0.0);
    assert_eq!(map.center_verts, Vec::<u32>::new());
    assert_eq!(map.asymmetric_vertices(), vec![0, 1, 2, 3]);
}

#[test]
fn center_vertices_snapped_onto_plane_by_symmetrize() {
    let positions = vec![
        [0.008, 1.0, 2.0],       // within tol=0.01 -> center
        [-0.01, -3.0, 0.5],      // exact boundary |d| == tol -> center
        [1.0, 0.2, -0.4],        // +X
        [-1.002, 0.201, -0.399], // -X partner within tol
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.01, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid build");

    assert_eq!(map.center_verts, vec![0, 1]);
    let sym_pos = map.symmetrize(&positions, SymmetrySide::Positive);
    assert_eq!(sym_pos[0], [0.0, 1.0, 2.0]);
    assert_eq!(sym_pos[1], [0.0, -3.0, 0.5]);
    assert_eq!(sym_pos[2], [1.0, 0.2, -0.4]);
    assert_eq!(sym_pos[3], [-1.0, 0.2, -0.4]);

    let sym_neg = map.symmetrize(&positions, SymmetrySide::Negative);
    assert_eq!(sym_neg[0], [0.0, 1.0, 2.0]);
    assert_eq!(sym_neg[1], [0.0, -3.0, 0.5]);
    assert_eq!(sym_neg[3], [-1.002, 0.201, -0.399]);
    assert_eq!(sym_neg[2], [1.002, 0.201, -0.399]);
}

#[test]
fn symmetry_axis_x_mapping_symmetrize_and_displacement() {
    let positions = vec![[2.0, 1.0, -3.0], [-2.001, 1.002, -3.0], [0.001, 5.0, 2.0]];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.01, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid X map");

    assert_eq!(map.axis(), SymmetryAxis::X);
    assert_eq!(map.mirror_of, vec![Some(1), Some(0), Some(2)]);
    assert_eq!(map.center_verts, vec![2]);

    let sym = map.symmetrize(&positions, SymmetrySide::Positive);
    assert_eq!(sym[0], [2.0, 1.0, -3.0]);
    assert_eq!(sym[1], [-2.0, 1.0, -3.0]);
    assert_eq!(sym[2], [0.0, 5.0, 2.0]);

    assert_eq!(
        map.mirror_displacement(0, [0.5, -0.25, 0.75]),
        Some((1, [-0.5, -0.25, 0.75]))
    );
    assert_eq!(
        map.mirror_displacement(2, [0.5, -0.25, 0.75]),
        Some((2, [0.0, -0.25, 0.75]))
    );
}

#[test]
fn symmetry_axis_y_mapping_symmetrize_and_displacement() {
    let positions = vec![[1.0, 3.0, -2.0], [1.002, -3.001, -2.0], [4.0, -0.003, 7.0]];
    let opts = SymmetryOptions::new(SymmetryAxis::Y, 0.01, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid Y map");

    assert_eq!(map.axis(), SymmetryAxis::Y);
    assert_eq!(map.mirror_of, vec![Some(1), Some(0), Some(2)]);
    assert_eq!(map.center_verts, vec![2]);

    let sym = map.symmetrize(&positions, SymmetrySide::Positive);
    assert_eq!(sym[0], [1.0, 3.0, -2.0]);
    assert_eq!(sym[1], [1.0, -3.0, -2.0]);
    assert_eq!(sym[2], [4.0, 0.0, 7.0]);

    assert_eq!(
        map.mirror_displacement(0, [0.5, -0.25, 0.75]),
        Some((1, [0.5, 0.25, 0.75]))
    );
    assert_eq!(
        map.mirror_displacement(2, [0.5, -0.25, 0.75]),
        Some((2, [0.5, 0.0, 0.75]))
    );
}

#[test]
fn symmetry_axis_z_mapping_symmetrize_and_displacement() {
    let positions = vec![[-1.0, 2.0, 4.0], [-1.0, 2.002, -4.001], [3.0, -2.0, 0.004]];
    let opts = SymmetryOptions::new(SymmetryAxis::Z, 0.01, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid Z map");

    assert_eq!(map.axis(), SymmetryAxis::Z);
    assert_eq!(map.mirror_of, vec![Some(1), Some(0), Some(2)]);
    assert_eq!(map.center_verts, vec![2]);

    let sym = map.symmetrize(&positions, SymmetrySide::Positive);
    assert_eq!(sym[0], [-1.0, 2.0, 4.0]);
    assert_eq!(sym[1], [-1.0, 2.0, -4.0]);
    assert_eq!(sym[2], [3.0, -2.0, 0.0]);

    assert_eq!(
        map.mirror_displacement(0, [0.5, -0.25, 0.75]),
        Some((1, [0.5, -0.25, -0.75]))
    );
    assert_eq!(
        map.mirror_displacement(2, [0.5, -0.25, 0.75]),
        Some((2, [0.5, -0.25, 0.0]))
    );
}

#[test]
fn non_zero_origin_across_all_axes() {
    let origin = [10.0, -25.0, 4.5];
    for axis in [SymmetryAxis::X, SymmetryAxis::Y, SymmetryAxis::Z] {
        let mut positions = symmetric_cube_vertices(origin, 2.0);
        // Add a center vertex slightly perturbed off the shifted plane.
        let mut center = origin;
        center[axis.index()] += 0.002;
        positions.push(center);

        let opts = SymmetryOptions::new(axis, 0.01, origin);
        let map = SymmetryMap::build(&positions, opts).expect("non-zero origin map");

        assert_eq!(map.origin(), origin);
        assert_eq!(map.center_verts, vec![8]);
        assert!((map.coverage() - 1.0).abs() <= f64::EPSILON);
        assert_involution(&map);

        let sym = map.symmetrize(&positions, SymmetrySide::Positive);
        assert_eq!(sym[8][axis.index()], origin[axis.index()]);
        for (i, &mirror) in map.mirror_of.iter().enumerate() {
            let j = mirror.expect("mapped") as usize;
            let reflected = axis.reflect_point(sym[i], origin);
            assert_eq!(sym[j], reflected, "exact symmetry failed for axis {axis:?}");
        }
    }
}

#[test]
fn tolerance_boundary_off_plane_exact_vs_exceeded() {
    let tol = 0.05;
    let opts = SymmetryOptions::new(SymmetryAxis::X, tol, [0.0, 0.0, 0.0]);

    // Exactly at Euclidean distance == tol along Y (dy = 0.05, dx = 0, dz = 0): must match.
    let exact = vec![[1.0, 0.0, 0.0], [-1.0, tol, 0.0]];
    let map_exact = SymmetryMap::build(&exact, opts).expect("valid");
    assert_eq!(map_exact.mirror_of, vec![Some(1), Some(0)]);

    // Just outside tolerance along Y: must NOT match.
    let outside = vec![[1.0, 0.0, 0.0], [-1.0, tol + 1e-9, 0.0]];
    let map_outside = SymmetryMap::build(&outside, opts).expect("valid");
    assert_eq!(map_outside.mirror_of, vec![None, None]);
}

#[test]
fn tolerance_boundary_euclidean_vs_linf() {
    // 3D offset (0.04, 0.04, 0.04) has L_inf = 0.04 <= 0.05,
    // but Euclidean norm = sqrt(0.0048) ~= 0.0693 > 0.05 -> MUST be rejected.
    let tol = 0.05;
    let opts = SymmetryOptions::new(SymmetryAxis::X, tol, [0.0, 0.0, 0.0]);
    let positions = vec![[1.0, 0.0, 0.0], [-1.04, 0.04, 0.04]];
    let map = SymmetryMap::build(&positions, opts).expect("valid");
    assert_eq!(map.mirror_of, vec![None, None]);

    // 3D offset (0.02, 0.02, 0.02) has Euclidean norm = sqrt(0.0012) ~= 0.0346 <= 0.05 -> matched.
    let inside = vec![[1.0, 0.0, 0.0], [-1.02, 0.02, 0.02]];
    let map_in = SymmetryMap::build(&inside, opts).expect("valid");
    assert_eq!(map_in.mirror_of, vec![Some(1), Some(0)]);
}

#[test]
fn tolerance_boundary_center_plane_exact_vs_exceeded() {
    let tol = 0.05;
    let opts = SymmetryOptions::new(SymmetryAxis::X, tol, [0.0, 0.0, 0.0]);

    // Vertex at d = +tol is center; vertex at d = -tol is center;
    // vertex at d = tol + 1e-9 is off-plane and unmapped (no mirror on negative side).
    let positions = vec![[tol, 0.0, 0.0], [-tol, 1.0, 0.0], [tol + 1e-9, 2.0, 0.0]];
    let map = SymmetryMap::build(&positions, opts).expect("valid");
    assert_eq!(map.center_verts, vec![0, 1]);
    assert_eq!(map.mirror_of, vec![Some(0), Some(1), None]);
    assert_eq!(map.asymmetric_vertices(), vec![2]);
}

#[test]
fn rejects_empty_vertex_set() {
    let err = SymmetryMap::build(&[], SymmetryOptions::default())
        .expect_err("empty vertex slice must fail");
    assert_eq!(err, SymmetryError::EmptyPositions);
    assert!(!err.to_string().is_empty());
}

#[test]
fn rejects_non_finite_vertex_coordinates() {
    let bad_cases = [
        ([f64::NAN, 0.0, 0.0], 0),
        ([0.0, f64::INFINITY, 0.0], 1),
        ([0.0, 0.0, f64::NEG_INFINITY], 1),
    ];
    let opts = SymmetryOptions::default();

    for (bad_coord, expected_idx) in bad_cases {
        let positions = if expected_idx == 0 {
            vec![bad_coord, [1.0, 0.0, 0.0]]
        } else {
            vec![[1.0, 0.0, 0.0], bad_coord]
        };
        let err = SymmetryMap::build(&positions, opts).expect_err("non-finite coord must fail");
        assert_eq!(
            err,
            SymmetryError::NonFiniteCoordinate {
                vertex: expected_idx
            }
        );
    }
}

#[test]
fn rejects_invalid_tolerance() {
    let positions = vec![[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]];
    for bad_tol in [
        0.0,
        -0.0,
        -1e-6,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
    ] {
        let opts = SymmetryOptions::new(SymmetryAxis::X, bad_tol, [0.0, 0.0, 0.0]);
        let err = SymmetryMap::build(&positions, opts).expect_err("invalid tolerance must fail");
        assert!(
            matches!(err, SymmetryError::InvalidTolerance(_)),
            "expected InvalidTolerance for {bad_tol:?}, got {err:?}"
        );
    }
}

#[test]
fn rejects_non_finite_origin() {
    let positions = vec![[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]];
    for bad_origin in [
        [f64::NAN, 0.0, 0.0],
        [0.0, f64::INFINITY, 0.0],
        [0.0, 0.0, f64::NEG_INFINITY],
    ] {
        let opts = SymmetryOptions::new(SymmetryAxis::X, 1e-4, bad_origin);
        let err = SymmetryMap::build(&positions, opts).expect_err("non-finite origin must fail");
        assert_eq!(err, SymmetryError::NonFiniteOrigin);
    }
}

#[test]
fn tie_breaking_selects_lowest_index_deterministically() {
    // Vertex 0 at [-1, 0, 0] has two equidistant candidates at [+1, 0.005, 0] (idx 1) and
    // [+1, -0.005, 0] (idx 2), plus an identical duplicate at idx 3.
    let positions = vec![
        [-1.0, 0.0, 0.0],
        [1.0, 0.005, 0.0],
        [1.0, -0.005, 0.0],
        [1.0, 0.005, 0.0],
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.01, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid");

    assert_involution(&map);
    assert_eq!(map.mirror_of[0], Some(1));
    assert_eq!(map.mirror_of[1], Some(0));
    assert_eq!(map.mirror_of[2], None);
    assert_eq!(map.mirror_of[3], None);
    assert_eq!(map.asymmetric_vertices(), vec![2, 3]);
}

#[test]
fn deterministic_across_repeated_builds() {
    let positions = symmetric_grid_vertices(3, 3, 2, 0.25, [1.5, -0.5, 2.0]);
    let opts = SymmetryOptions::new(SymmetryAxis::Y, 1e-4, [1.5, -0.5, 2.0]);

    let baseline = SymmetryMap::build(&positions, opts).expect("baseline build");
    for _ in 0..10 {
        let repeated = SymmetryMap::build(&positions, opts).expect("repeated build");
        assert_eq!(repeated, baseline);
    }
}

#[test]
fn center_vertex_does_not_shadow_valid_off_plane_mirror_pair() {
    // Center vertex at x = -0.09 (|d| <= 0.10) is closer to reflect(0.12) = -0.12 than
    // the actual off-plane partner at x = -0.15, yet off-plane pairing must ignore center
    // vertices and pair 0 <-> 2 while keeping 1 as a center vertex.
    let positions = vec![
        [0.12, 0.0, 0.0],  // off-plane +X
        [-0.09, 0.0, 0.0], // center (|d| <= 0.10)
        [-0.15, 0.0, 0.0], // off-plane -X (dist from -0.12 is 0.03 <= 0.10)
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.10, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid");

    assert_involution(&map);
    assert_eq!(map.mirror_of, vec![Some(2), Some(1), Some(0)]);
    assert_eq!(map.center_verts, vec![1]);
    assert_eq!(map.coverage(), 1.0);
}

#[test]
fn symmetrize_is_exact_and_idempotent_for_both_sides() {
    let positions = vec![
        [1.25, 0.5, -0.75],
        [-1.24, 0.505, -0.745],
        [0.004, -1.0, 2.0],
        [4.0, 3.0, -2.0], // asymmetric outlier
    ];
    let opts = SymmetryOptions::new(SymmetryAxis::X, 0.02, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("valid");

    for side in [SymmetrySide::Positive, SymmetrySide::Negative] {
        let once = map.symmetrize(&positions, side);
        let twice = map.symmetrize(&once, side);
        assert_eq!(once, twice, "symmetrize must be idempotent for {side:?}");

        // Exact reflection on paired vertices.
        assert_eq!(
            once[1],
            SymmetryAxis::X.reflect_point(once[0], [0.0, 0.0, 0.0])
        );
        assert_eq!(
            once[0],
            SymmetryAxis::X.reflect_point(once[1], [0.0, 0.0, 0.0])
        );
        // Center snapped exactly onto plane.
        assert_eq!(once[2][0], 0.0);
        // Asymmetric outlier untouched.
        assert_eq!(once[3], positions[3]);
    }
}

#[test]
fn symmetrize_handles_deformed_same_side_pair_and_mismatched_lengths_without_panicking() {
    let rest = vec![[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let map = SymmetryMap::build(&rest, SymmetryOptions::default()).expect("valid");

    // Both vertices sculpted onto the +X side: symmetrize still yields an exact mirror pair.
    let deformed = vec![[0.8, 0.2, 0.1], [0.3, -0.4, 0.5], [0.05, 1.2, 0.0]];
    let sym_pos = map.symmetrize(&deformed, SymmetrySide::Positive);
    assert_eq!(sym_pos[0], [0.8, 0.2, 0.1]);
    assert_eq!(sym_pos[1], [-0.8, 0.2, 0.1]);
    assert_eq!(sym_pos[2], [0.0, 1.2, 0.0]);

    // Shorter, empty, and longer slices never panic.
    assert_eq!(
        map.symmetrize(&[], SymmetrySide::Positive),
        Vec::<[f64; 3]>::new()
    );
    let short = map.symmetrize(&[[1.0, 0.0, 0.0]], SymmetrySide::Positive);
    assert_eq!(short.len(), 1);
    let long = map.symmetrize(
        &[
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.1, 0.0, 0.0],
            [9.0, 9.0, 9.0],
        ],
        SymmetrySide::Positive,
    );
    assert_eq!(long.len(), 4);
    assert_eq!(long[3], [9.0, 9.0, 9.0]);
}

#[test]
fn mirror_displacement_handles_involution_asymmetric_oob_and_non_finite() {
    let positions = vec![
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 2.0, 0.0],
        [5.0, 5.0, 5.0],
    ];
    let map = SymmetryMap::build(&positions, SymmetryOptions::default()).expect("valid");

    // Involution on off-plane displacement.
    let delta = [0.3, -0.4, 0.5];
    let (partner, mirrored) = map.mirror_displacement(0, delta).expect("paired");
    assert_eq!(partner, 1);
    assert_eq!(mirrored, [-0.3, -0.4, 0.5]);
    assert_eq!(map.mirror_displacement(partner, mirrored), Some((0, delta)));

    // Center vertex zeroes normal component and is idempotent.
    let (center_v, center_delta) = map.mirror_displacement(2, delta).expect("center");
    assert_eq!(center_v, 2);
    assert_eq!(center_delta, [0.0, -0.4, 0.5]);
    assert_eq!(
        map.mirror_displacement(center_v, center_delta),
        Some((2, center_delta))
    );

    // Asymmetric vertex, out-of-bounds index, and non-finite deltas return None safely.
    assert_eq!(map.mirror_displacement(3, delta), None);
    assert_eq!(map.mirror_displacement(999, delta), None);
    assert_eq!(map.mirror_displacement(0, [f64::NAN, 0.0, 0.0]), None);
    assert_eq!(map.mirror_displacement(0, [0.0, f64::INFINITY, 0.0]), None);
    assert_eq!(
        map.mirror_displacement(0, [0.0, 0.0, f64::NEG_INFINITY]),
        None
    );
}

#[test]
fn extreme_tiny_tolerance_and_large_coordinates_do_not_overflow_or_underflow() {
    // Very tiny tolerance where tol * tol underflows to 0.0 in f64:
    // normalized distance check must still distinguish within-tol vs outside-tol.
    let tiny_tol = 1e-200;
    let opts_tiny = SymmetryOptions::new(SymmetryAxis::X, tiny_tol, [0.0, 0.0, 0.0]);
    let p_in = vec![[1e-199, 0.0, 0.0], [-1e-199, 0.5e-200, 0.0]];
    let map_in = SymmetryMap::build(&p_in, opts_tiny).expect("tiny tol build");
    assert_eq!(map_in.mirror_of, vec![Some(1), Some(0)]);

    let p_out = vec![[1e-199, 0.0, 0.0], [-1e-199, 2.0e-200, 0.0]];
    let map_out = SymmetryMap::build(&p_out, opts_tiny).expect("tiny tol build");
    assert_eq!(map_out.mirror_of, vec![None, None]);

    // Large coordinates where coord / cell_size exceeds i64::MAX: grid clamp must not panic
    // and must still find exact mirrors.
    let opts_large = SymmetryOptions::new(SymmetryAxis::X, 1e-6, [0.0, 0.0, 0.0]);
    let p_large = vec![[1e25, 1e25, -1e25], [-1e25, 1e25, -1e25]];
    let map_large = SymmetryMap::build(&p_large, opts_large).expect("large coord build");
    assert_eq!(map_large.mirror_of, vec![Some(1), Some(0)]);
}

#[test]
fn large_symmetric_grid_mapping_and_symmetrization() {
    // 11 x 11 x 11 = 1,331 vertices (121 center vertices, 605 mirror pairs).
    let positions = symmetric_grid_vertices(5, 5, 5, 0.2, [0.0, 0.0, 0.0]);
    let opts = SymmetryOptions::new(SymmetryAxis::Z, 1e-4, [0.0, 0.0, 0.0]);
    let map = SymmetryMap::build(&positions, opts).expect("large grid build");

    assert_eq!(map.len(), 1331);
    assert_eq!(map.center_verts.len(), 121);
    assert_eq!(map.asymmetric_vertices(), Vec::<u32>::new());
    assert!((map.coverage() - 1.0).abs() <= f64::EPSILON);
    assert_involution(&map);

    let sym = map.symmetrize(&positions, SymmetrySide::Negative);
    for (i, &m) in map.mirror_of.iter().enumerate() {
        let j = m.expect("mapped") as usize;
        assert_eq!(
            sym[j],
            SymmetryAxis::Z.reflect_point(sym[i], [0.0, 0.0, 0.0])
        );
    }
}
