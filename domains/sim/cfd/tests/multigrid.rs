//! GAP21-01: cell-centred geometric multigrid Poisson solver.

use cfd::multigrid::{
    Boundary, Grid2, MultigridConfig, MultigridError, prolong, residual, residual_norm, restrict,
    solve, v_cycle,
};
use std::f64::consts::PI;

fn filled(nx: usize, ny: usize, h: f64, f: impl Fn(f64, f64) -> f64) -> Grid2 {
    let mut g = Grid2::new(nx, ny, h).unwrap();
    for j in 0..ny {
        for i in 0..nx {
            let x = (i as f64 + 0.5) * h;
            let y = (j as f64 + 0.5) * h;
            g.set(i, j, f(x, y));
        }
    }
    g
}

/// `f = 2π² sin(πx) sin(πy)` on the unit square, exact `u = sin(πx) sin(πy)`.
fn manufactured_rhs(n: usize) -> Grid2 {
    let h = 1.0 / n as f64;
    filled(n, n, h, |x, y| {
        2.0 * PI * PI * (PI * x).sin() * (PI * y).sin()
    })
}

fn max_error_vs_exact(u: &Grid2) -> f64 {
    let mut err = 0.0_f64;
    for j in 0..u.ny {
        for i in 0..u.nx {
            let x = (i as f64 + 0.5) * u.h;
            let y = (j as f64 + 0.5) * u.h;
            let exact = (PI * x).sin() * (PI * y).sin();
            err = err.max((u.get(i, j) - exact).abs());
        }
    }
    err
}

fn mean(g: &Grid2) -> f64 {
    g.data.iter().sum::<f64>() / g.data.len() as f64
}

fn cycles_for(n: usize) -> u32 {
    let rep = solve(
        &manufactured_rhs(n),
        Boundary::Dirichlet(0.0),
        &MultigridConfig::default(),
    )
    .unwrap();
    assert!(
        rep.converged,
        "{n}^2 did not converge: {:?}",
        rep.residual_history
    );
    rep.cycles
}

#[test]
fn grid_new_rejects_zero_sizes() {
    for (nx, ny) in [(0, 4), (4, 0), (0, 0)] {
        assert!(matches!(
            Grid2::new(nx, ny, 0.1),
            Err(MultigridError::InvalidShape(_))
        ));
    }
    let g = Grid2::new(3, 5, 0.25).unwrap();
    assert_eq!(g.data.len(), 15);
    assert!(g.data.iter().all(|&v| v == 0.0));
}

#[test]
fn grid_new_rejects_bad_spacing() {
    for h in [0.0, -0.5, f64::NAN, f64::INFINITY] {
        let err = Grid2::new(4, 4, h).unwrap_err();
        assert!(
            matches!(err, MultigridError::InvalidSpacing(_)),
            "{h}: {err}"
        );
    }
}

#[test]
fn grid_get_set_row_major() {
    let mut g = Grid2::new(3, 2, 1.0).unwrap();
    g.set(2, 1, 7.0);
    assert_eq!(g.data[3 + 2], 7.0);
    assert_eq!(g.get(2, 1), 7.0);
}

#[test]
fn restrict_constant_stays_constant() {
    let g = filled(8, 4, 0.125, |_, _| 3.25);
    let c = restrict(&g).unwrap();
    assert_eq!((c.nx, c.ny), (4, 2));
    assert!((c.h - 0.25).abs() < 1e-15);
    assert!(c.data.iter().all(|&v| (v - 3.25).abs() < 1e-14));
}

#[test]
fn restrict_averages_two_by_two_blocks() {
    let mut g = Grid2::new(2, 2, 1.0).unwrap();
    g.data = vec![1.0, 2.0, 3.0, 6.0];
    let c = restrict(&g).unwrap();
    assert!((c.get(0, 0) - 3.0).abs() < 1e-15);
}

#[test]
fn restrict_rejects_odd_sizes() {
    for (nx, ny) in [(3, 4), (4, 5), (1, 1)] {
        let g = Grid2::new(nx, ny, 0.1).unwrap();
        assert!(matches!(restrict(&g), Err(MultigridError::InvalidShape(_))));
    }
}

#[test]
fn prolong_then_restrict_is_identity() {
    let coarse = filled(4, 8, 0.25, |x, y| (3.0 * x).sin() + y * y - 0.7);
    let fine = prolong(&coarse, 8, 16).unwrap();
    assert!((fine.h - 0.125).abs() < 1e-15);
    // Piecewise-constant injection: each fine child equals its parent.
    assert_eq!(fine.get(5, 11), coarse.get(2, 5));
    let back = restrict(&fine).unwrap();
    assert_eq!((back.nx, back.ny), (coarse.nx, coarse.ny));
    for (a, b) in back.data.iter().zip(&coarse.data) {
        assert!((a - b).abs() < 1e-14);
    }
}

#[test]
fn prolong_rejects_wrong_target_size() {
    let coarse = Grid2::new(4, 4, 0.25).unwrap();
    assert!(matches!(
        prolong(&coarse, 8, 9),
        Err(MultigridError::InvalidShape(_))
    ));
    assert!(matches!(
        prolong(&coarse, 4, 4),
        Err(MultigridError::InvalidShape(_))
    ));
}

#[test]
fn residual_of_exact_discrete_solution_is_zero() {
    // Build an arbitrary u, then define f as its discrete operator: r(u, f) = 0.
    let n = 16;
    let h = 1.0 / n as f64;
    let u = filled(n, n, h, |x, y| (2.0 * x).exp() * (1.0 + y) - x * y);
    for bc in [Boundary::Dirichlet(0.4), Boundary::Neumann] {
        let zero = Grid2::new(n, n, h).unwrap();
        // residual(u, 0) = -A u, so f = A u = -residual(u, 0).
        let mut f = residual(&u, &zero, bc).unwrap();
        for v in &mut f.data {
            *v = -*v;
        }
        let r = residual(&u, &f, bc).unwrap();
        assert!(residual_norm(&r) < 1e-9, "{bc:?}: {}", residual_norm(&r));
    }
}

#[test]
fn residual_norm_is_h_scaled_l2() {
    let r = filled(4, 4, 0.5, |_, _| 2.0);
    // sqrt(h^2 * 16 * 4) = 0.5 * 8 = 4
    assert!((residual_norm(&r) - 4.0).abs() < 1e-12);
}

#[test]
fn zero_rhs_dirichlet_zero_gives_zero() {
    let f = Grid2::new(32, 32, 1.0 / 32.0).unwrap();
    let rep = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap();
    assert!(rep.converged);
    assert!(rep.cycles <= 1);
    assert!(rep.u.data.iter().all(|&v| v == 0.0));
}

#[test]
fn manufactured_solution_is_second_order() {
    let errs: Vec<f64> = [16, 32, 64]
        .iter()
        .map(|&n| {
            let rep = solve(
                &manufactured_rhs(n),
                Boundary::Dirichlet(0.0),
                &MultigridConfig::default(),
            )
            .unwrap();
            assert!(rep.converged);
            max_error_vs_exact(&rep.u)
        })
        .collect();
    for w in errs.windows(2) {
        let ratio = w[0] / w[1];
        assert!((ratio - 4.0).abs() <= 0.6, "errors {errs:?}, ratio {ratio}");
    }
    assert!(errs[2] < 1e-3, "{errs:?}");
}

#[test]
fn residual_history_is_monotone_non_increasing() {
    let rep = solve(
        &manufactured_rhs(64),
        Boundary::Dirichlet(0.0),
        &MultigridConfig::default(),
    )
    .unwrap();
    assert_eq!(rep.residual_history.len(), rep.cycles as usize + 1);
    for w in rep.residual_history.windows(2) {
        assert!(w[1] <= w[0], "{:?}", rep.residual_history);
    }
}

#[test]
fn converges_within_fifteen_cycles_at_64() {
    let c = cycles_for(64);
    assert!(c <= 15, "{c} cycles");
}

#[test]
fn cycle_count_is_h_independent() {
    let c64 = cycles_for(64);
    let c128 = cycles_for(128);
    assert!(c64.abs_diff(c128) <= 3, "64^2: {c64}, 128^2: {c128}");
}

#[test]
fn constant_dirichlet_boundary_gives_constant_solution() {
    let n = 32;
    let f = Grid2::new(n, n, 1.0 / n as f64).unwrap();
    let rep = solve(&f, Boundary::Dirichlet(1.0), &MultigridConfig::default()).unwrap();
    assert!(rep.converged);
    for &v in &rep.u.data {
        assert!((v - 1.0).abs() < 1e-8, "{v}");
    }
}

#[test]
fn neumann_incompatible_rhs_is_rejected() {
    let n = 16;
    let f = filled(n, n, 1.0 / n as f64, |x, _| 1.0 + x);
    let err = solve(&f, Boundary::Neumann, &MultigridConfig::default()).unwrap_err();
    assert!(matches!(err, MultigridError::IncompatibleNeumann { .. }));
    let mut u = Grid2::new(n, n, 1.0 / n as f64).unwrap();
    let err = v_cycle(&mut u, &f, Boundary::Neumann, &MultigridConfig::default()).unwrap_err();
    assert!(matches!(err, MultigridError::IncompatibleNeumann { .. }));
}

#[test]
fn neumann_compatible_rhs_converges_with_zero_mean() {
    let n = 32;
    // cos(πx)cos(πy) has zero mean over cell centres and satisfies the Neumann condition.
    let f = filled(n, n, 1.0 / n as f64, |x, y| {
        2.0 * PI * PI * (PI * x).cos() * (PI * y).cos()
    });
    let rep = solve(&f, Boundary::Neumann, &MultigridConfig::default()).unwrap();
    assert!(rep.converged, "{:?}", rep.residual_history);
    assert!(mean(&rep.u).abs() < 1e-12);
    let mut err = 0.0_f64;
    for j in 0..n {
        for i in 0..n {
            let x = (i as f64 + 0.5) / n as f64;
            let y = (j as f64 + 0.5) / n as f64;
            err = err.max((rep.u.get(i, j) - (PI * x).cos() * (PI * y).cos()).abs());
        }
    }
    assert!(err < 5e-3, "max error {err}");
}

#[test]
fn nan_in_rhs_is_rejected() {
    let mut f = manufactured_rhs(16);
    f.set(3, 4, f64::NAN);
    let err = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap_err();
    assert!(matches!(err, MultigridError::NonFinite(_)));
}

#[test]
fn non_finite_u_and_boundary_are_rejected() {
    let f = manufactured_rhs(16);
    let mut u = Grid2::new(16, 16, f.h).unwrap();
    u.set(0, 0, f64::INFINITY);
    let cfg = MultigridConfig::default();
    assert!(matches!(
        v_cycle(&mut u, &f, Boundary::Dirichlet(0.0), &cfg),
        Err(MultigridError::NonFinite(_))
    ));
    assert!(matches!(
        solve(&f, Boundary::Dirichlet(f64::NAN), &cfg),
        Err(MultigridError::NonFinite(_))
    ));
}

#[test]
fn omega_two_is_rejected() {
    let cfg = MultigridConfig {
        omega: 2.0,
        ..MultigridConfig::default()
    };
    let err = solve(&manufactured_rhs(16), Boundary::Dirichlet(0.0), &cfg).unwrap_err();
    assert!(matches!(err, MultigridError::InvalidConfig(_)));
}

#[test]
fn omega_zero_is_rejected() {
    let cfg = MultigridConfig {
        omega: 0.0,
        ..MultigridConfig::default()
    };
    let err = solve(&manufactured_rhs(16), Boundary::Dirichlet(0.0), &cfg).unwrap_err();
    assert!(matches!(err, MultigridError::InvalidConfig(_)));
}

#[test]
fn zero_tolerance_and_zero_cycles_are_rejected() {
    let f = manufactured_rhs(16);
    for cfg in [
        MultigridConfig {
            tolerance: 0.0,
            ..MultigridConfig::default()
        },
        MultigridConfig {
            max_cycles: 0,
            ..MultigridConfig::default()
        },
        MultigridConfig {
            coarsest: 0,
            ..MultigridConfig::default()
        },
    ] {
        let err = solve(&f, Boundary::Dirichlet(0.0), &cfg).unwrap_err();
        assert!(matches!(err, MultigridError::InvalidConfig(_)), "{cfg:?}");
    }
}

#[test]
fn mismatched_u_f_shape_is_rejected() {
    let f = manufactured_rhs(16);
    let mut u = Grid2::new(16, 32, f.h).unwrap();
    let cfg = MultigridConfig::default();
    assert!(matches!(
        v_cycle(&mut u, &f, Boundary::Dirichlet(0.0), &cfg),
        Err(MultigridError::InvalidShape(_))
    ));
    assert!(matches!(
        residual(&u, &f, Boundary::Dirichlet(0.0)),
        Err(MultigridError::InvalidShape(_))
    ));
}

#[test]
fn non_hierarchical_size_is_rejected() {
    // 24 = 2 * 12 is not 2 * 2^k.
    let f = Grid2::new(24, 16, 0.1).unwrap();
    let err = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap_err();
    assert!(matches!(err, MultigridError::InvalidShape(_)));
}

#[test]
fn identical_runs_are_bitwise_equal() {
    let f = manufactured_rhs(32);
    let a = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap();
    let b = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap();
    assert_eq!(a.cycles, b.cycles);
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a.u.data), bits(&b.u.data));
    assert_eq!(bits(&a.residual_history), bits(&b.residual_history));
}

#[test]
fn non_square_32_by_64_converges() {
    let (nx, ny) = (32, 64);
    let h = 1.0 / 64.0;
    // Domain [0, 0.5] x [0, 1]: u = sin(2πx) sin(πy), f = 5π² u.
    let f = filled(nx, ny, h, |x, y| {
        5.0 * PI * PI * (2.0 * PI * x).sin() * (PI * y).sin()
    });
    let rep = solve(&f, Boundary::Dirichlet(0.0), &MultigridConfig::default()).unwrap();
    assert!(rep.converged, "{:?}", rep.residual_history);
    assert!(rep.cycles <= 20, "{} cycles", rep.cycles);
    let mut err = 0.0_f64;
    for j in 0..ny {
        for i in 0..nx {
            let x = (i as f64 + 0.5) * h;
            let y = (j as f64 + 0.5) * h;
            err = err.max((rep.u.get(i, j) - (2.0 * PI * x).sin() * (PI * y).sin()).abs());
        }
    }
    assert!(err < 2e-3, "max error {err}");
}

#[test]
fn single_cycle_with_tiny_tolerance_is_not_converged() {
    let cfg = MultigridConfig {
        max_cycles: 1,
        tolerance: 1e-14,
        ..MultigridConfig::default()
    };
    let rep = solve(&manufactured_rhs(32), Boundary::Dirichlet(0.0), &cfg).unwrap();
    assert!(!rep.converged);
    assert_eq!(rep.cycles, 1);
    assert_eq!(rep.residual_history.len(), 2);
    assert!(rep.residual_history[1] < rep.residual_history[0]);
}

#[test]
fn sor_omega_1_2_converges() {
    let cfg = MultigridConfig {
        omega: 1.2,
        ..MultigridConfig::default()
    };
    let rep = solve(&manufactured_rhs(64), Boundary::Dirichlet(0.0), &cfg).unwrap();
    assert!(rep.converged, "{:?}", rep.residual_history);
    assert!(max_error_vs_exact(&rep.u) < 1e-3);
}

#[test]
fn v_cycle_reduces_residual() {
    let f = manufactured_rhs(32);
    let bc = Boundary::Dirichlet(0.0);
    let mut u = Grid2::new(32, 32, f.h).unwrap();
    let r0 = residual_norm(&residual(&u, &f, bc).unwrap());
    v_cycle(&mut u, &f, bc, &MultigridConfig::default()).unwrap();
    let r1 = residual_norm(&residual(&u, &f, bc).unwrap());
    assert!(r1 < 0.5 * r0, "r0 {r0}, r1 {r1}");
}

#[test]
fn errors_display_and_are_std_errors() {
    let e: Box<dyn std::error::Error> = Box::new(MultigridError::Diverged { cycle: 3 });
    assert!(e.to_string().contains('3'));
    let e = MultigridError::IncompatibleNeumann {
        mean: 0.5,
        max_abs: 1.0,
    };
    assert!(e.to_string().contains("Neumann"));
}
