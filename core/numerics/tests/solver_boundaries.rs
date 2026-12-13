use numerics::NumericsError;
use numerics::dense::{DMatrix, DVector};
use numerics::ode::rk45;
use numerics::sparse::{CsrMatrix, SparseCholeskyFactor};

#[test]
fn rk45_last_attempt_can_finish_the_interval() {
    for budget in [0, 1, 2, 3] {
        assert_eq!(
            rk45(|_, _| vec![0.0], 0.0, 1.0, &[7.0], 1e-6, 1e-8, budget).unwrap_err(),
            NumericsError::DidNotConverge { iterations: budget }
        );
    }
    for budget in [4, 5] {
        let sol = rk45(|_, _| vec![0.0], 0.0, 1.0, &[7.0], 1e-6, 1e-8, budget).unwrap();
        assert_eq!(sol.t.len(), 5);
        assert_eq!(sol.t[0], 0.0);
        assert_eq!(sol.t[4], 1.0);
        assert!(sol.t.windows(2).all(|w| w[1] > w[0]));
        assert_eq!(sol.y, vec![vec![7.0]; 5]);
    }
}

#[test]
fn rk45_rejected_attempts_count_but_do_not_publish_samples() {
    let solve = |budget| {
        let mut calls = 0;
        let result = rk45(
            |_, y| {
                calls += 1;
                vec![-20.0 * y[0]]
            },
            0.0,
            0.5,
            &[1.0],
            1e-10,
            1e-12,
            budget,
        );
        // Dormand-Prince reuses the first derivative between trials.
        assert_eq!((calls - 1) % 6, 0);
        (result, (calls - 1) / 6)
    };
    let (solution, attempts) = solve(2000);
    let solution = solution.unwrap();
    assert!(
        attempts > solution.t.len() - 1,
        "exercise at least one rejected step"
    );
    assert_eq!(
        solve(attempts - 1).0.unwrap_err(),
        NumericsError::DidNotConverge {
            iterations: attempts - 1
        }
    );
    let (exact, used) = solve(attempts);
    let exact = exact.unwrap();
    assert_eq!(used, attempts);
    assert_eq!(exact.t.last(), Some(&0.5));
    assert_eq!(exact.t.len(), exact.y.len());
    assert!(exact.t.windows(2).all(|w| w[1] > w[0]));
    for (t, y) in exact.t.iter().zip(exact.y) {
        assert!(
            (y[0] - (-20.0 * t).exp()).abs() < 1e-10,
            "wrong decay at {t}"
        );
    }
}

#[test]
fn rk45_advances_at_large_time_origins_without_duplicate_samples() {
    let start = 1e16;
    let end = start + 2.0;
    let sol = rk45(|_, _| vec![3.0], start, end, &[5.0], 1e-6, 1e-8, 10).unwrap();
    assert_eq!(sol.t, [start, end]);
    assert!((sol.y[1][0] - 11.0).abs() < 1e-13);
}

#[test]
fn rk45_cannot_accept_an_unrepresentable_retry() {
    let start = 1e16;
    let result = rk45(
        |_, y| vec![y[0]],
        start,
        start + 2.0,
        &[1.0],
        1e-12,
        1e-14,
        8,
    );
    assert!(matches!(result, Err(NumericsError::DidNotConverge { .. })));
}

fn matrix(upper: f64, lower: f64, scale: f64) -> DMatrix {
    DMatrix::from_row_major(
        2,
        2,
        vec![4.0 * scale, upper * scale, lower * scale, 3.0 * scale],
    )
    .unwrap()
}

fn sparse(a: &DMatrix) -> CsrMatrix {
    let mut entries = Vec::new();
    for i in 0..a.rows {
        for j in 0..a.cols {
            if a[(i, j)] != 0.0 {
                entries.push((i, j, a[(i, j)]));
            }
        }
    }
    CsrMatrix::from_triplets(a.rows, a.cols, &entries).unwrap()
}

#[test]
fn dense_cholesky_rejects_contradictory_triangles_before_factoring() {
    for factor in [
        DMatrix::cholesky,
        DMatrix::cholesky_faer,
        DMatrix::cholesky_std,
    ] {
        for scale in [1.0, 1e-180, 1e180] {
            for (a, b) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 1.0), (1.0, 1.01)] {
                assert_eq!(
                    factor(&matrix(a, b, scale)).unwrap_err(),
                    NumericsError::NotPositiveDefinite
                );
            }
        }
    }
}

#[test]
fn dense_cholesky_never_solves_a_different_system() {
    let a = DMatrix::from_row_major(2, 2, vec![1.0, 10.0, 0.0, 1.0]).unwrap();
    let b = DVector::from_vec(vec![1.0, 1.0]);
    assert_eq!(a.solve_lu(&b).unwrap().data, [-9.0, 1.0]);
    for solve in [
        DMatrix::solve_cholesky,
        DMatrix::solve_cholesky_faer,
        DMatrix::solve_cholesky_std,
    ] {
        assert_eq!(
            solve(&a, &b).unwrap_err(),
            NumericsError::NotPositiveDefinite
        );
        assert_eq!(
            solve(&matrix(0.0, 1.0, 1.0), &b).unwrap_err(),
            NumericsError::NotPositiveDefinite
        );
    }
}

#[test]
fn sparse_cholesky_checks_missing_and_conflicting_mirrors() {
    let b = DVector::from_vec(vec![1.0, 1.0]);
    for (upper, lower) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 1.0), (1.0, 1.01)] {
        let a = sparse(&matrix(upper, lower, 1.0));
        assert_eq!(
            a.cholesky_solve_faer(&b).unwrap_err(),
            NumericsError::NotPositiveDefinite
        );
        assert!(matches!(
            SparseCholeskyFactor::factorize(&a),
            Err(NumericsError::NotPositiveDefinite)
        ));
    }
}

#[test]
fn symmetric_inputs_reconstruct_and_solve_at_different_scales() {
    for scale in [1.0, 1e-180, 1e180] {
        for upper in [1.0, 1.0_f64.next_up()] {
            let a = matrix(upper, 1.0, scale);
            let rhs = DVector::from_vec(vec![7.0 * scale, -scale]);
            for l in [a.cholesky().unwrap(), a.cholesky_std().unwrap()] {
                let reconstructed = l.matmul(&l.transpose()).unwrap();
                for (actual, expected) in reconstructed.data.iter().zip(&a.data) {
                    assert!(((actual - expected) / scale).abs() < 1e-14);
                }
            }
            for x in [
                a.solve_cholesky(&rhs).unwrap(),
                a.solve_cholesky_std(&rhs).unwrap(),
                sparse(&a).cholesky_solve_faer(&rhs).unwrap(),
            ] {
                assert!((x.data[0] - 2.0).abs() < 1e-14);
                assert!((x.data[1] + 1.0).abs() < 1e-14);
                let ax = a.mul_vec(&x).unwrap();
                for (v, w) in ax.data.iter().zip(&rhs.data) {
                    assert!(((v - w) / scale).abs() < 1e-14);
                }
            }
        }
    }
}

#[test]
fn explicit_zero_matches_an_implicit_sparse_zero() {
    let a = CsrMatrix::from_triplets(2, 2, &[(0, 0, 4.0), (1, 1, 1.0), (1, 0, -0.0)]).unwrap();
    let x = a
        .cholesky_solve_faer(&DVector::from_vec(vec![8.0, -1.0]))
        .unwrap();
    assert_eq!(x.data, [2.0, -1.0]);
}
