//! Integration tests for [`color::chromatic_adaptation`].

use color::chromatic_adaptation::{
    CatError, CatMethod, D50, D65, ILLUM_A, Mat3, Xyz, adapt, adaptation_matrix, cone_matrix,
    invert3,
};

const ALL_METHODS: [CatMethod; 4] = [
    CatMethod::XyzScaling,
    CatMethod::VonKries,
    CatMethod::Bradford,
    CatMethod::Cat02,
];

const IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn mat_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0_f64; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn assert_mat_close(actual: &Mat3, expected: &Mat3, tol: f64, label: &str) {
    for r in 0..3 {
        for c in 0..3 {
            let diff = (actual[r][c] - expected[r][c]).abs();
            assert!(
                diff <= tol,
                "{label} mismatch at [{r}][{c}]: actual={}, expected={}, diff={diff} > tol={tol}",
                actual[r][c],
                expected[r][c],
            );
        }
    }
}

fn assert_xyz_close(actual: Xyz, expected: Xyz, tol: f64, label: &str) {
    for i in 0..3 {
        let diff = (actual[i] - expected[i]).abs();
        assert!(
            diff <= tol,
            "{label} mismatch at [{i}]: actual={}, expected={}, diff={diff} > tol={tol}",
            actual[i],
            expected[i],
        );
    }
}

#[test]
fn bradford_d65_to_d50_matches_lindbloom() {
    let actual = adaptation_matrix(CatMethod::Bradford, D65, D50).unwrap();
    let expected: Mat3 = [
        [1.0478112, 0.0228866, -0.0501270],
        [0.0295424, 0.9904844, -0.0170491],
        [-0.0092345, 0.0150436, 0.7521316],
    ];
    assert_mat_close(&actual, &expected, 1e-6, "Bradford D65->D50");
}

#[test]
fn bradford_d50_to_d65_matches_lindbloom() {
    let actual = adaptation_matrix(CatMethod::Bradford, D50, D65).unwrap();
    let expected: Mat3 = [
        [0.9555766, -0.0230393, 0.0631636],
        [-0.0282895, 1.0099416, 0.0210077],
        [0.0122982, -0.0204830, 1.3299098],
    ];
    assert_mat_close(&actual, &expected, 1e-6, "Bradford D50->D65");
}

#[test]
fn von_kries_d65_to_d50_matches_lindbloom() {
    let actual = adaptation_matrix(CatMethod::VonKries, D65, D50).unwrap();
    let expected: Mat3 = [
        [1.0160803, 0.0552297, -0.0521326],
        [0.0060666, 0.9955661, -0.0012235],
        [0.0, 0.0, 0.7578869],
    ];
    assert_mat_close(&actual, &expected, 1e-6, "VonKries D65->D50");
}

#[test]
fn src_white_maps_exactly_to_dst_white_for_all_methods() {
    let pairs = [(D65, D50), (D50, D65), (D65, ILLUM_A), (ILLUM_A, D50)];
    for method in ALL_METHODS {
        for (src, dst) in pairs {
            let m = adaptation_matrix(method, src, dst).unwrap();
            let adapted = adapt(src, &m).unwrap();
            assert_xyz_close(adapted, dst, 1e-12, &format!("{method:?} white map"));
        }
    }
}

#[test]
fn same_white_gives_identity_for_all_methods() {
    let whites = [D65, D50, ILLUM_A];
    for method in ALL_METHODS {
        for w in whites {
            let m = adaptation_matrix(method, w, w).unwrap();
            assert_mat_close(&m, &IDENTITY, 1e-12, &format!("{method:?} same-white"));
        }
    }
}

#[test]
fn round_trip_a_to_b_to_a_gives_identity_for_all_methods() {
    let sample_colors: [Xyz; 4] = [
        [0.4124, 0.2126, 0.0193],
        [0.3576, 0.7152, 0.1192],
        [0.1805, 0.0722, 0.9505],
        [0.25, 0.50, 0.30],
    ];
    for method in ALL_METHODS {
        let fwd = adaptation_matrix(method, D65, D50).unwrap();
        let rev = adaptation_matrix(method, D50, D65).unwrap();
        let composed = mat_mul(&rev, &fwd);
        assert_mat_close(&composed, &IDENTITY, 1e-12, &format!("{method:?} A->B->A"));

        for c in sample_colors {
            let mid = adapt(c, &fwd).unwrap();
            let back = adapt(mid, &rev).unwrap();
            assert_xyz_close(back, c, 1e-12, &format!("{method:?} color round-trip"));
        }
    }
}

#[test]
fn cone_matrices_satisfy_m_times_m_inv_equals_identity() {
    for method in ALL_METHODS {
        let m = cone_matrix(method);
        let m_inv = invert3(&m).unwrap();
        let right = mat_mul(&m, &m_inv);
        let left = mat_mul(&m_inv, &m);
        assert_mat_close(&right, &IDENTITY, 1e-12, &format!("{method:?} M*M^-1"));
        assert_mat_close(&left, &IDENTITY, 1e-12, &format!("{method:?} M^-1*M"));
    }
}

#[test]
fn xyz_scaling_matrix_is_diagonal() {
    let m = adaptation_matrix(CatMethod::XyzScaling, D65, ILLUM_A).unwrap();
    let expected: Mat3 = [
        [ILLUM_A[0] / D65[0], 0.0, 0.0],
        [0.0, ILLUM_A[1] / D65[1], 0.0],
        [0.0, 0.0, ILLUM_A[2] / D65[2]],
    ];
    assert_mat_close(&m, &expected, 1e-15, "XyzScaling diagonal");
    // Off-diagonals must be strictly zero.
    assert_eq!(m[0][1], 0.0);
    assert_eq!(m[0][2], 0.0);
    assert_eq!(m[1][0], 0.0);
    assert_eq!(m[1][2], 0.0);
    assert_eq!(m[2][0], 0.0);
    assert_eq!(m[2][1], 0.0);
}

#[test]
fn adapting_black_stays_black() {
    let black = [0.0, 0.0, 0.0];
    for method in ALL_METHODS {
        let m = adaptation_matrix(method, D65, ILLUM_A).unwrap();
        let adapted = adapt(black, &m).unwrap();
        assert_eq!(adapted, [0.0, 0.0, 0.0], "{method:?} black stayed black");
    }
}

#[test]
fn adapt_is_linear_and_homogeneous() {
    let a: Xyz = [0.31, 0.42, 0.19];
    let b: Xyz = [0.14, 0.27, 0.53];
    let sum: Xyz = [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
    let k = 2.75_f64;
    let scaled: Xyz = [k * a[0], k * a[1], k * a[2]];

    for method in ALL_METHODS {
        let m = adaptation_matrix(method, D65, D50).unwrap();
        let fa = adapt(a, &m).unwrap();
        let fb = adapt(b, &m).unwrap();
        let fsum = adapt(sum, &m).unwrap();
        let fscaled = adapt(scaled, &m).unwrap();

        assert_xyz_close(
            fsum,
            [fa[0] + fb[0], fa[1] + fb[1], fa[2] + fb[2]],
            1e-14,
            &format!("{method:?} additivity"),
        );
        assert_xyz_close(
            fscaled,
            [k * fa[0], k * fa[1], k * fa[2]],
            1e-14,
            &format!("{method:?} homogeneity"),
        );
    }
}

#[test]
fn invert3_rejects_singular_matrices() {
    let zero: Mat3 = [[0.0; 3]; 3];
    assert_eq!(invert3(&zero), Err(CatError::Singular));

    // Duplicate rows => det = 0
    let dup_rows: Mat3 = [[1.0, 2.0, 3.0], [1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    assert_eq!(invert3(&dup_rows), Err(CatError::Singular));

    // Linearly dependent row 3 = row 1 + row 2 => det = 0
    let lin_dep: Mat3 = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [5.0, 7.0, 9.0]];
    assert_eq!(invert3(&lin_dep), Err(CatError::Singular));

    // Near-singular diagonal matrix with |det| = 1e-15 < 1e-14
    let near_singular: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1e-15]];
    assert_eq!(invert3(&near_singular), Err(CatError::Singular));
}

#[test]
fn invert3_threshold_boundary_and_general_inverse() {
    // |det| = 1e-13 >= 1e-14 must succeed.
    let invertible_small_det: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1e-13]];
    let inv = invert3(&invertible_small_det).unwrap();
    assert_mat_close(
        &mat_mul(&invertible_small_det, &inv),
        &IDENTITY,
        1e-12,
        "small det inverse",
    );

    // General non-symmetric matrix with known exact inverse.
    let m: Mat3 = [[2.0, -1.0, 0.0], [-1.0, 2.0, -1.0], [0.0, -1.0, 2.0]];
    let m_inv = invert3(&m).unwrap();
    let expected: Mat3 = [[0.75, 0.5, 0.25], [0.5, 1.0, 0.5], [0.25, 0.5, 0.75]];
    assert_mat_close(&m_inv, &expected, 1e-14, "tridiagonal inverse");

    // Double inverse recovers original matrix.
    let m_inv_inv = invert3(&m_inv).unwrap();
    assert_mat_close(&m_inv_inv, &m, 1e-14, "double inverse");
}

#[test]
fn nan_and_inf_white_points_rejected() {
    let bad_whites: [Xyz; 6] = [
        [f64::NAN, 1.0, 1.0],
        [1.0, f64::NAN, 1.0],
        [1.0, 1.0, f64::NAN],
        [f64::INFINITY, 1.0, 1.0],
        [1.0, f64::NEG_INFINITY, 1.0],
        [1.0, 1.0, f64::INFINITY],
    ];
    for method in ALL_METHODS {
        for bad in bad_whites {
            assert_eq!(
                adaptation_matrix(method, bad, D65),
                Err(CatError::NonFinite),
                "{method:?} src={bad:?}"
            );
            assert_eq!(
                adaptation_matrix(method, D65, bad),
                Err(CatError::NonFinite),
                "{method:?} dst={bad:?}"
            );
        }
    }
}

#[test]
fn zero_and_negative_white_points_rejected() {
    let bad_whites: [Xyz; 6] = [
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [-0.1, 1.0, 1.0],
        [1.0, -0.5, 1.0],
        [1.0, 1.0, -0.01],
    ];
    for method in ALL_METHODS {
        for bad in bad_whites {
            assert_eq!(
                adaptation_matrix(method, bad, D50),
                Err(CatError::NonPositiveWhite),
                "{method:?} src={bad:?}"
            );
            assert_eq!(
                adaptation_matrix(method, D50, bad),
                Err(CatError::NonPositiveWhite),
                "{method:?} dst={bad:?}"
            );
        }
    }
}

#[test]
fn positive_white_with_non_positive_cone_response_rejected() {
    // All XYZ components > 0, but row 1 of Bradford/VonKries/CAT02 has a negative X weight,
    // making the second cone response strictly negative.
    let extreme_x_white: Xyz = [100.0, 0.01, 0.01];
    for method in [CatMethod::VonKries, CatMethod::Bradford, CatMethod::Cat02] {
        assert_eq!(
            adaptation_matrix(method, extreme_x_white, D65),
            Err(CatError::NonPositiveWhite),
            "{method:?} src cone response <= 0"
        );
        assert_eq!(
            adaptation_matrix(method, D65, extreme_x_white),
            Err(CatError::NonPositiveWhite),
            "{method:?} dst cone response <= 0"
        );
    }

    // Exact zero cone response on Bradford row 0: 0.8951*X + 0.2664*Y - 0.1614*Z = 0
    // Choose X = 0.1, Y = 0.1 => Z = (0.8951 * 0.1 + 0.2664 * 0.1) / 0.1614
    let z_zero = (0.8951 * 0.1 + 0.2664 * 0.1) / 0.1614;
    let zero_cone_white: Xyz = [0.1, 0.1, z_zero];
    assert_eq!(
        adaptation_matrix(CatMethod::Bradford, zero_cone_white, D65),
        Err(CatError::NonPositiveWhite)
    );
}

#[test]
fn nan_and_inf_xyz_rejected_by_adapt() {
    let m = adaptation_matrix(CatMethod::Bradford, D65, D50).unwrap();
    let bad_inputs: [Xyz; 6] = [
        [f64::NAN, 0.5, 0.5],
        [0.5, f64::NAN, 0.5],
        [0.5, 0.5, f64::NAN],
        [f64::INFINITY, 0.5, 0.5],
        [0.5, f64::NEG_INFINITY, 0.5],
        [0.5, 0.5, f64::INFINITY],
    ];
    for xyz in bad_inputs {
        assert_eq!(adapt(xyz, &m), Err(CatError::NonFinite));
    }
}

#[test]
fn non_finite_matrix_rejected_by_adapt_and_invert3() {
    let mut bad_m = IDENTITY;
    bad_m[1][2] = f64::NAN;
    assert_eq!(adapt([0.5, 0.5, 0.5], &bad_m), Err(CatError::NonFinite));
    assert_eq!(invert3(&bad_m), Err(CatError::NonFinite));

    bad_m[1][2] = f64::INFINITY;
    assert_eq!(adapt([0.5, 0.5, 0.5], &bad_m), Err(CatError::NonFinite));
    assert_eq!(invert3(&bad_m), Err(CatError::NonFinite));
}

#[test]
fn negative_xyz_values_are_allowed() {
    let m = adaptation_matrix(CatMethod::Bradford, D65, D50).unwrap();
    let m_rev = adaptation_matrix(CatMethod::Bradford, D50, D65).unwrap();
    let neg_xyz: Xyz = [-0.15, 0.42, -0.08];

    let adapted = adapt(neg_xyz, &m).unwrap();
    assert!(adapted.iter().all(|v| v.is_finite()));

    let round_trip = adapt(adapted, &m_rev).unwrap();
    assert_xyz_close(round_trip, neg_xyz, 1e-12, "negative XYZ round-trip");
}

#[test]
fn cat02_d65_and_illuminant_a_round_trip_and_white_mapping() {
    let d65_to_a = adaptation_matrix(CatMethod::Cat02, D65, ILLUM_A).unwrap();
    let a_to_d65 = adaptation_matrix(CatMethod::Cat02, ILLUM_A, D65).unwrap();

    // Exact white point mapping in both directions.
    assert_xyz_close(
        adapt(D65, &d65_to_a).unwrap(),
        ILLUM_A,
        1e-12,
        "CAT02 D65->A white",
    );
    assert_xyz_close(
        adapt(ILLUM_A, &a_to_d65).unwrap(),
        D65,
        1e-12,
        "CAT02 A->D65 white",
    );

    // Composition is identity.
    assert_mat_close(
        &mat_mul(&a_to_d65, &d65_to_a),
        &IDENTITY,
        1e-12,
        "CAT02 D65->A->D65",
    );
    assert_mat_close(
        &mat_mul(&d65_to_a, &a_to_d65),
        &IDENTITY,
        1e-12,
        "CAT02 A->D65->A",
    );

    // Round-trip of an arbitrary mid-tone color.
    let color: Xyz = [0.22, 0.34, 0.18];
    let under_a = adapt(color, &d65_to_a).unwrap();
    let back_d65 = adapt(under_a, &a_to_d65).unwrap();
    assert_xyz_close(back_d65, color, 1e-12, "CAT02 color D65->A->D65");
}

#[test]
fn deterministic_bit_exact_across_repeated_calls() {
    let sample: Xyz = [0.1934, 0.4821, 0.7712];
    for method in ALL_METHODS {
        let m1 = adaptation_matrix(method, D65, ILLUM_A).unwrap();
        let m2 = adaptation_matrix(method, D65, ILLUM_A).unwrap();
        for r in 0..3 {
            for c in 0..3 {
                assert_eq!(
                    m1[r][c].to_bits(),
                    m2[r][c].to_bits(),
                    "{method:?} matrix bit determinism at [{r}][{c}]"
                );
            }
        }

        let y1 = adapt(sample, &m1).unwrap();
        let y2 = adapt(sample, &m2).unwrap();
        for i in 0..3 {
            assert_eq!(
                y1[i].to_bits(),
                y2[i].to_bits(),
                "{method:?} adapt bit determinism at [{i}]"
            );
        }

        let inv1 = invert3(&m1).unwrap();
        let inv2 = invert3(&m2).unwrap();
        for r in 0..3 {
            for c in 0..3 {
                assert_eq!(inv1[r][c].to_bits(), inv2[r][c].to_bits());
            }
        }
    }
}

#[test]
fn transitivity_d65_to_d50_to_a_equals_d65_to_a() {
    for method in ALL_METHODS {
        let m_65_50 = adaptation_matrix(method, D65, D50).unwrap();
        let m_50_a = adaptation_matrix(method, D50, ILLUM_A).unwrap();
        let m_65_a = adaptation_matrix(method, D65, ILLUM_A).unwrap();
        let composed = mat_mul(&m_50_a, &m_65_50);
        assert_mat_close(
            &composed,
            &m_65_a,
            1e-12,
            &format!("{method:?} transitivity"),
        );
    }
}

#[test]
fn inverse_of_forward_adaptation_equals_reverse_adaptation() {
    for method in ALL_METHODS {
        let fwd = adaptation_matrix(method, D65, ILLUM_A).unwrap();
        let rev = adaptation_matrix(method, ILLUM_A, D65).unwrap();
        let fwd_inv = invert3(&fwd).unwrap();
        assert_mat_close(
            &fwd_inv,
            &rev,
            1e-12,
            &format!("{method:?} invert3(A->B) == B->A"),
        );
    }
}

#[test]
fn non_unit_luminance_white_points_map_accurately() {
    let src: Xyz = [D65[0] * 100.0, D65[1] * 100.0, D65[2] * 100.0];
    let dst: Xyz = [D50[0] * 0.5, D50[1] * 0.5, D50[2] * 0.5];
    for method in ALL_METHODS {
        let m = adaptation_matrix(method, src, dst).unwrap();
        let mapped = adapt(src, &m).unwrap();
        assert_xyz_close(mapped, dst, 1e-11, &format!("{method:?} non-unit Y white"));
    }
}

#[test]
fn overflow_in_intermediate_or_output_returns_non_finite() {
    let huge_white: Xyz = [f64::MAX, f64::MAX, f64::MAX];
    assert_eq!(
        adaptation_matrix(CatMethod::Bradford, huge_white, D65),
        Err(CatError::NonFinite)
    );

    let tiny_white: Xyz = [1e-300, 1e-300, 1e-300];
    let large_white: Xyz = [1e300, 1e300, 1e300];
    assert_eq!(
        adaptation_matrix(CatMethod::XyzScaling, tiny_white, large_white),
        Err(CatError::NonFinite)
    );

    let huge_mat: Mat3 = [[1e308, 0.0, 0.0], [0.0, 1e308, 0.0], [0.0, 0.0, 1e308]];
    assert_eq!(invert3(&huge_mat), Err(CatError::NonFinite));
    assert_eq!(
        adapt([10.0, 10.0, 10.0], &huge_mat),
        Err(CatError::NonFinite)
    );
}

#[test]
fn cat_error_display_and_std_error_impl() {
    let errors: [CatError; 3] = [
        CatError::NonFinite,
        CatError::NonPositiveWhite,
        CatError::Singular,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display for {err:?} should be non-empty");
        let as_dyn: &dyn std::error::Error = &err;
        assert_eq!(as_dyn.to_string(), msg);
    }
}
