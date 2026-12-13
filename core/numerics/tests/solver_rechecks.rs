//! Rechecks for the boundaries used by the numerical solver audit.
use numerics::{
    NumericsError,
    dense::{DMatrix, DVector},
    ode::rk45,
    optimize::{brent_root, newton_raphson},
    sparse::{CsrMatrix, SparseCholeskyFactor},
};

#[test]
fn brent_closes_a_subnormal_bracket_in_either_direction() {
    let unit = f64::from_bits(1);
    for (left, right) in [(2., 19.), (19., 2.)] {
        let root = brent_root(|x| x / unit - 7., left * unit, right * unit, unit, 32).unwrap();
        assert!((root / unit - 7.).abs() <= 1.);
        assert!(matches!(
            brent_root(|x| x / unit - 7., left * unit, right * unit, unit, 0),
            Err(NumericsError::DidNotConverge { iterations: 0 })
        ));
    }
}

#[test]
fn newton_requires_both_residuals_of_a_scaled_system() {
    // One root near the initial point, with very small changes in x needed
    // even when the second equation is already satisfied.
    let residual = |v: &[f64]| vec![1e12 * v[0] + v[1] * v[1] - 5., 1e12 * v[0] - v[1] + 1.];
    let x = newton_raphson(residual, &[0., 1.], 1e-9, 20).unwrap();
    assert!((x[0] - 1e-12).abs() < 1e-21);
    assert!((x[1] - 2.).abs() < 1e-9);
    let y = residual(&x);
    assert!(y[0].hypot(y[1]) <= 1e-9);
    assert_eq!(
        newton_raphson(residual, &[0., 1.], 1e-9, 1),
        Err(NumericsError::DidNotConverge { iterations: 1 })
    );
}

#[test]
fn rk45_keeps_representable_stages_finite_at_large_derivative_scale() {
    // y(t)=K*t. A stage's tableau coefficients can overflow when multiplied
    // by K individually, despite the increment h*c*K being representable.
    for k in [1e308, -1e308, 1.] {
        let result = rk45(
            |t, stage| {
                assert!(
                    (stage[0] / k - t).abs() < 1e-15,
                    "t={t} k={k:e} trial={:e}",
                    stage[0]
                );
                vec![k]
            },
            0.,
            0.01,
            &[0.],
            1e-9,
            1e-12,
            16,
        )
        .unwrap();
        assert_eq!(result.t.last(), Some(&0.01));
        for (t, y) in result.t.iter().zip(&result.y) {
            assert!((y[0] / k - t).abs() < 1e-15);
        }
    }
}

#[test]
fn rk45_rejects_unrepresentable_state_before_the_rhs_observes_it() {
    let result = rk45(
        |_, state| {
            assert_eq!(state[0], f64::MAX);
            vec![f64::MAX]
        },
        0.,
        1.,
        &[f64::MAX],
        1e-6,
        1e-8,
        16,
    );
    assert!(matches!(result, Err(NumericsError::InvalidInput(_))));
}

#[test]
fn cholesky_mirror_allowance_stops_after_eight_epsilons_on_each_path() {
    for scale in [2f64.powi(-500), 1., 2f64.powi(500)] {
        for ulps in [8., 9.] {
            let upper = scale * (1. + ulps * f64::EPSILON);
            let dense =
                DMatrix::from_row_major(2, 2, vec![4. * scale, upper, scale, 2. * scale]).unwrap();
            let sparse = CsrMatrix::from_triplets(
                2,
                2,
                &[
                    (0, 0, 4. * scale),
                    (0, 1, upper),
                    (1, 0, scale),
                    (1, 1, 2. * scale),
                ],
            )
            .unwrap();
            let rhs = DVector::from_vec(vec![6. * scale, 5. * scale]);
            for result in [
                dense.solve_cholesky(&rhs),
                dense.solve_cholesky_std(&rhs),
                dense.solve_cholesky_faer(&rhs),
                sparse.cholesky_solve_faer(&rhs),
                SparseCholeskyFactor::factorize(&sparse).and_then(|factor| factor.solve(&rhs)),
            ] {
                if ulps == 9. {
                    assert!(matches!(result, Err(NumericsError::NotPositiveDefinite)));
                } else {
                    let x = result.unwrap();
                    assert!((x.data[0] - 1.).abs() < 1e-14);
                    assert!((x.data[1] - 2.).abs() < 1e-14);
                    for (value, want) in dense.mul_vec(&x).unwrap().data.iter().zip(&rhs.data) {
                        assert!(((value - want) / scale).abs() < 1e-14);
                    }
                }
            }
        }
    }
}
