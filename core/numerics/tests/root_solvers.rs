use numerics::NumericsError;
use numerics::optimize::{brent_root, newton_raphson};

#[test]
fn brent_small_interpolation_step_does_not_close_a_wide_bracket() {
    for (a, b) in [(0.0_f64, 1e6), (1e6, 0.0), (-1e6, 2.0), (2.0, -1e6)] {
        for scale in [1.0, -1.0, 1e-200, 1e200] {
            let root = brent_root(
                |x| {
                    assert!((a.min(b)..=a.max(b)).contains(&x));
                    scale * (x * x * x - 1.0)
                },
                a,
                b,
                1e-8,
                100,
            )
            .unwrap();
            assert!((root - 1.0).abs() <= 1e-8, "{a} {b} {scale} -> {root}");
            assert!((root.powi(3) - 1.0).abs() <= 3.1e-8);
        }
    }
}

#[test]
fn brent_rejects_tiny_same_sign_values_on_both_sides_of_zero() {
    for scale in [1e-200, -1e-200] {
        assert!(matches!(
            brent_root(|x| scale * (1.0 + x), 0.0, 1.0, 1e-8, 100),
            Err(NumericsError::InvalidInput(_))
        ));
    }
}

#[test]
fn brent_checks_endpoints_and_the_last_permitted_step() {
    for (a, b) in [(0.0, 3.0), (3.0, 0.0)] {
        assert_eq!(brent_root(|x| -x, a, b, 1e-10, 0), Ok(0.0));
    }
    assert_eq!(brent_root(|x| x, -1.0, 1.0, 1e-10, 1), Ok(0.0));
    assert_eq!(
        brent_root(|x| x, -1.0, 1.0, 1e-10, 0),
        Err(NumericsError::DidNotConverge { iterations: 0 })
    );
}

#[test]
fn brent_handles_a_span_larger_than_f64_max() {
    let x = brent_root(
        |x| {
            assert!(x.abs() <= f64::MAX);
            x
        },
        -f64::MAX,
        f64::MAX,
        1e-9,
        1,
    );
    assert_eq!(x, Ok(0.0));
}

#[test]
fn brent_rejects_an_invalid_interior_evaluation() {
    let r = brent_root(|x| if x == 0.0 { f64::NAN } else { x }, -1.0, 1.0, 1e-8, 1);
    assert!(matches!(r, Err(NumericsError::InvalidInput(_))));
}

#[test]
fn newton_rejects_small_updates_without_a_root() {
    let result = newton_raphson(|x| vec![1.0 + 1e20 * x[0] * x[0]], &[0.0], 1e-9, 100);
    assert!(
        matches!(result, Err(NumericsError::DidNotConverge { .. })),
        "{result:?}"
    );
}

#[test]
fn newton_small_updates_can_still_make_progress() {
    let f = |x: &[f64]| vec![1e12 * x[0] + 1e18 * x[0] * x[0] - 1.0];
    let x = newton_raphson(f, &[0.0], 1e-9, 20).unwrap();
    assert!(f(&x)[0].abs() <= 1e-9, "{x:?}");
    assert!((x[0] - 2.0 / (1e12 + (1e24_f64 + 4e18).sqrt())).abs() <= 1e-21);
}

#[test]
fn newton_checks_initial_and_last_residuals_even_at_budget_limit() {
    let f = |x: &[f64]| vec![x[0] - 1.0];
    assert_eq!(newton_raphson(f, &[1.0], 1e-9, 0), Ok(vec![1.0]));
    assert_eq!(
        newton_raphson(f, &[0.0], 1e-9, 0),
        Err(NumericsError::DidNotConverge { iterations: 0 })
    );
    let x = newton_raphson(f, &[0.0], 1e-9, 1).unwrap();
    assert!(f(&x)[0].abs() <= 1e-9);
}

#[test]
fn newton_norm_does_not_lose_tiny_or_overflowing_squares() {
    let f = |x: &[f64]| vec![1e-200 * (x[0] - 1.0)];
    let x = newton_raphson(f, &[0.0], 1e-212, 8).unwrap();
    assert!((x[0] - 1.0).abs() <= 1e-12);
    let large = |_: &[f64]| vec![3e200, 4e200];
    assert_eq!(
        newton_raphson(large, &[2.0, 3.0], 5.1e200, 1),
        Ok(vec![2.0, 3.0])
    );
    let small = |_: &[f64]| vec![3e-200, 4e-200];
    assert_eq!(
        newton_raphson(small, &[0.0, 0.0], 4.5e-200, 0),
        Err(NumericsError::DidNotConverge { iterations: 0 })
    );
}

#[test]
fn newton_handles_the_upper_finite_boundary_without_sampling_infinity() {
    let mut sampled = Vec::new();
    let root = newton_raphson(
        |x| {
            sampled.push(x[0]);
            vec![x[0]]
        },
        &[f64::MAX],
        1e-9,
        1,
    );
    assert_eq!(root, Ok(vec![0.0]));
    assert_eq!(sampled, vec![f64::MAX, f64::MAX - 1e-7 * f64::MAX, 0.0]);

    let overflow = newton_raphson(|x| vec![0.5 * x[0] - f64::MAX], &[f64::MAX], 1e-9, 2);
    assert!(matches!(overflow, Err(NumericsError::InvalidInput(_))));
}

#[test]
fn newton_reports_stagnation_when_the_update_rounds_away() {
    // At 1e16, subtracting 0.5 leaves the same representable f64.
    let result = newton_raphson(|x| vec![2.0 * (x[0] - 1e16) + 1.0], &[1e16], 1e-9, 10);
    assert_eq!(result, Err(NumericsError::DidNotConverge { iterations: 1 }));
}

#[test]
fn newton_validates_the_final_candidate() {
    let bad_value = |x: &[f64]| vec![if x[0] > 0.5 { f64::NAN } else { x[0] - 1.0 }];
    assert!(matches!(
        newton_raphson(bad_value, &[0.0], 1e-9, 1),
        Err(NumericsError::InvalidInput(_))
    ));
    let wrong_size = |x: &[f64]| if x[0] > 0.5 { vec![] } else { vec![x[0] - 1.0] };
    assert!(matches!(
        newton_raphson(wrong_size, &[0.0], 1e-9, 1),
        Err(NumericsError::DimensionMismatch { .. })
    ));
}
