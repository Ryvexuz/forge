//! Tests for the WENO5-JS + SSP-RK3 scalar conservation-law solver.

use cfd::weno5::{
    Flux, Weno5Config, Weno5Error, advance, rhs, stable_dt, step_ssp_rk3, weno5_left, weno5_weights,
};
use std::f64::consts::PI;

const EPS: f64 = 1e-6;

fn cfg(n: usize, cfl: f64) -> Weno5Config {
    Weno5Config::new(1.0 / n as f64, cfl)
}

/// Exact cell averages of `sin(2 pi x)` on `[0, 1)` with `n` cells.
fn sin_averages(n: usize) -> Vec<f64> {
    let h = 1.0 / n as f64;
    (0..n)
        .map(|i| {
            let (a, b) = (i as f64 * h, (i + 1) as f64 * h);
            ((2.0 * PI * a).cos() - (2.0 * PI * b).cos()) / (2.0 * PI * h)
        })
        .collect()
}

/// Exact cell averages of `1 + 0.5 sin(2 pi x)`.
fn offset_sin(n: usize) -> Vec<f64> {
    sin_averages(n).iter().map(|s| 1.0 + 0.5 * s).collect()
}

/// Square wave: 1 on `[0.25, 0.5)`, 0 elsewhere (cell-centre sampled).
fn square_wave(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let x = (i as f64 + 0.5) / n as f64;
            if (0.25..0.5).contains(&x) { 1.0 } else { 0.0 }
        })
        .collect()
}

fn total(u: &[f64], dx: f64) -> f64 {
    u.iter().sum::<f64>() * dx
}

fn total_variation(u: &[f64]) -> f64 {
    let n = u.len();
    (0..n).map(|i| (u[(i + 1) % n] - u[i]).abs()).sum()
}

fn l1_error(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>() / a.len() as f64
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .fold(0.0, |m, (x, y)| f64::max(m, (x - y).abs()))
}

// ---------------------------------------------------------------- reconstruction

#[test]
fn reconstruction_exact_for_constant() {
    let r = weno5_left([3.25; 5], EPS);
    assert!((r - 3.25).abs() < 1e-14, "{r}");
}

#[test]
fn reconstruction_exact_for_linear() {
    // Cell averages of p(x) = 2x - 1 over unit cells centred at 0..4.
    let v = [-1.0, 1.0, 3.0, 5.0, 7.0];
    let r = weno5_left(v, EPS);
    assert!((r - 4.0).abs() < 1e-13, "{r}");
}

#[test]
fn reconstruction_exact_for_quadratic_cell_averages() {
    // p(x) = 3x^2 - x + 2, cell [j-1/2, j+1/2] average = p(j) + 3/12.
    let p = |x: f64| 3.0 * x * x - x + 2.0;
    let v: [f64; 5] = std::array::from_fn(|j| p(j as f64) + 0.25);
    let r = weno5_left(v, EPS);
    assert!((r - p(2.5)).abs() < 1e-12, "{r} vs {}", p(2.5));
}

#[test]
fn weights_near_linear_on_smooth_data() {
    let n = 200;
    let u = sin_averages(n);
    // Away from critical points of sin, the weights are within O(h^2) of linear.
    for i in [10usize, 30, 80, 130] {
        let v: [f64; 5] = std::array::from_fn(|k| u[(i + k + n - 2) % n]);
        let w = weno5_weights(v, EPS);
        for (wk, dk) in w.iter().zip([0.1, 0.6, 0.3]) {
            assert!((wk - dk).abs() < 5e-3, "i={i} w={w:?}");
        }
        assert!((w.iter().sum::<f64>() - 1.0).abs() < 1e-14);
    }
}

#[test]
fn weights_suppress_discontinuous_stencil() {
    // Jump between v_{i+1} and v_{i+2}: only substencil 2 crosses it.
    let w = weno5_weights([0.0, 0.0, 0.0, 0.0, 1.0], EPS);
    assert!(w[2] < 1e-6, "{w:?}");
    // Jump between v_{i-2} and v_{i-1}: only substencil 0 crosses it.
    let w = weno5_weights([1.0, 0.0, 0.0, 0.0, 0.0], EPS);
    assert!(w[0] < 1e-6, "{w:?}");
    // The reconstruction ignores the far side of the jump.
    let r = weno5_left([0.0, 0.0, 0.0, 0.0, 1.0], EPS);
    assert!(r.abs() < 1e-6, "{r}");
}

// ---------------------------------------------------------------- conservation

#[test]
fn conservation_linear_advection() {
    let n = 64;
    let c = cfg(n, 0.5);
    let u0 = offset_sin(n);
    let u = advance(&u0, Flux::LinearAdvection { a: 1.3 }, &c, 0.77).unwrap();
    let (m0, m1) = (total(&u0, c.dx), total(&u, c.dx));
    assert!(((m1 - m0) / m0).abs() < 1e-12, "{m0} -> {m1}");
}

#[test]
fn conservation_burgers_through_shock() {
    let n = 100;
    let c = cfg(n, 0.5);
    let u0 = offset_sin(n);
    // Shock forms at t = 1 / (0.5 * 2 pi) ~ 0.318; integrate past it.
    let u = advance(&u0, Flux::Burgers, &c, 0.6).unwrap();
    let (m0, m1) = (total(&u0, c.dx), total(&u, c.dx));
    assert!(((m1 - m0) / m0).abs() < 1e-12, "{m0} -> {m1}");
}

#[test]
fn rhs_sums_to_zero() {
    let n = 50;
    let c = cfg(n, 0.5);
    let l = rhs(&square_wave(n), Flux::Burgers, &c).unwrap();
    let s: f64 = l.iter().sum();
    let scale: f64 = l.iter().map(|x| x.abs()).sum();
    assert!(s.abs() <= 1e-13 * scale, "{s} vs {scale}");
}

// ---------------------------------------------------------------- accuracy

#[test]
fn full_period_advection_returns_sine() {
    let n = 200;
    let c = cfg(n, 0.5);
    let u0 = sin_averages(n);
    let u = advance(&u0, Flux::LinearAdvection { a: 1.0 }, &c, 1.0).unwrap();
    let err = max_abs_diff(&u, &u0);
    assert!(err < 1e-5, "max error {err}");
}

#[test]
fn smooth_convergence_order_at_least_4_5() {
    // Scale CFL like dx^(2/3) so the O(dt^3) RK3 error stays below the
    // O(dx^5) spatial error and the measured order is the WENO5 order.
    let err = |n: usize| {
        let c = cfg(n, 0.5 * (40.0 / n as f64).powf(2.0 / 3.0));
        let u0 = sin_averages(n);
        let u = advance(&u0, Flux::LinearAdvection { a: 1.0 }, &c, 1.0).unwrap();
        l1_error(&u, &u0)
    };
    let (e40, e80) = (err(40), err(80));
    let order = (e40 / e80).log2();
    assert!(order >= 4.5, "e40={e40:e} e80={e80:e} order={order}");
}

// ---------------------------------------------------------------- non-oscillation

/// The default `eps = 1e-6` is sized for O(1) smooth data; near the smeared
/// edges of a unit square wave the smoothness indicators drop below it and the
/// weights drift toward linear, leaving ~3e-4 over/undershoots (a known
/// WENO-JS property). Discontinuity-capturing runs use a smaller `eps`.
fn sharp_cfg(n: usize) -> Weno5Config {
    Weno5Config {
        eps: 1e-12,
        ..cfg(n, 0.4)
    }
}

#[test]
fn square_wave_no_new_extrema() {
    let n = 200;
    let c = sharp_cfg(n);
    let u0 = square_wave(n);
    let u = advance(&u0, Flux::LinearAdvection { a: 1.0 }, &c, 1.0).unwrap();
    let (lo, hi) = u
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), &x| (l.min(x), h.max(x)));
    assert!(lo >= -1e-6 && hi <= 1.0 + 1e-6, "range [{lo}, {hi}]");
}

#[test]
fn square_wave_total_variation_non_increasing() {
    let n = 200;
    let c = sharp_cfg(n);
    let flux = Flux::LinearAdvection { a: 1.0 };
    let mut u = square_wave(n);
    let mut tv = total_variation(&u);
    let tv0 = tv;
    let dt = stable_dt(&u, flux, &c).unwrap();
    // dt = 0.4 / 200 = 1/500: one full period.
    for step in 0..500 {
        u = step_ssp_rk3(&u, flux, &c, dt).unwrap();
        let next = total_variation(&u);
        assert!(next <= tv + 1e-6, "step {step}: TV {tv} -> {next}");
        tv = next;
    }
    // Over the period the scheme only smears: TV = 2 (max - min) for this
    // single hump, so it stays at 2 up to the bounded extrema.
    assert!((tv - tv0).abs() < 4e-6, "TV {tv0} -> {tv}");
}

// ---------------------------------------------------------------- Burgers

/// u = 2 on [0.2, 0.4), 1 elsewhere: rarefaction at 0.2, shock at 0.4.
fn burgers_pulse(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let x = (i as f64 + 0.5) / n as f64;
            if (0.2..0.4).contains(&x) { 2.0 } else { 1.0 }
        })
        .collect()
}

#[test]
fn burgers_shock_moves_at_rankine_hugoniot_speed() {
    let n = 400;
    let c = cfg(n, 0.5);
    let t = 0.2;
    let u = advance(&burgers_pulse(n), Flux::Burgers, &c, t).unwrap();
    // Shock speed (u_L + u_R) / 2 = 1.5: expected at 0.4 + 1.5 t = 0.7.
    let expected = 0.4 + 1.5 * t;
    // Locate the downward crossing of the mid-state 1.5 after the fan tail (0.6).
    let start = (0.62 * n as f64) as usize;
    let i = (start..n - 1)
        .find(|&i| u[i] >= 1.5 && u[i + 1] < 1.5)
        .expect("shock not found");
    let xi = (i as f64 + 0.5) * c.dx;
    let x = xi + c.dx * (u[i] - 1.5) / (u[i] - u[i + 1]);
    assert!(
        (x - expected).abs() < 1.5 * c.dx,
        "shock at {x}, expected {expected}"
    );
}

#[test]
fn burgers_rarefaction_profile() {
    let n = 400;
    let c = cfg(n, 0.5);
    let t = 0.2;
    let u = advance(&burgers_pulse(n), Flux::Burgers, &c, t).unwrap();
    // Fan between x = 0.2 + t and 0.2 + 2t with u = (x - 0.2) / t.
    for (i, &ui) in u.iter().enumerate() {
        let x = (i as f64 + 0.5) * c.dx;
        if (0.43..0.57).contains(&x) {
            let exact = (x - 0.2) / t;
            assert!((ui - exact).abs() < 0.02, "x={x} u={ui} exact={exact}");
        }
    }
    // Monotone non-decreasing across the fan.
    let a = (0.41 * n as f64) as usize;
    let b = (0.59 * n as f64) as usize;
    for i in a..b {
        assert!(u[i + 1] >= u[i] - 1e-9, "non-monotone at {i}");
    }
}

#[test]
fn zero_state_burgers_is_unchanged() {
    let n = 32;
    let c = cfg(n, 0.5);
    let u0 = vec![0.0; n];
    assert_eq!(rhs(&u0, Flux::Burgers, &c).unwrap(), vec![0.0; n]);
    assert_eq!(stable_dt(&u0, Flux::Burgers, &c).unwrap(), f64::INFINITY);
    assert_eq!(advance(&u0, Flux::Burgers, &c, 1.0).unwrap(), u0);
}

#[test]
fn zero_speed_advection_is_unchanged() {
    let n = 32;
    let c = cfg(n, 0.5);
    let u0 = square_wave(n);
    assert_eq!(
        advance(&u0, Flux::LinearAdvection { a: 0.0 }, &c, 2.0).unwrap(),
        u0
    );
}

// ---------------------------------------------------------------- symmetry and time control

#[test]
fn negative_speed_mirrors_positive_speed() {
    let n = 60;
    let c = cfg(n, 0.5);
    let u0: Vec<f64> = (0..n)
        .map(|i| {
            let x = (i as f64 + 0.5) / n as f64;
            if (0.1..0.3).contains(&x) {
                1.0
            } else {
                (4.0 * PI * x).sin() * 0.2
            }
        })
        .collect();
    let mirrored: Vec<f64> = u0.iter().rev().copied().collect();
    let left = advance(&u0, Flux::LinearAdvection { a: -1.0 }, &c, 0.37).unwrap();
    let right = advance(&mirrored, Flux::LinearAdvection { a: 1.0 }, &c, 0.37).unwrap();
    let right_back: Vec<f64> = right.into_iter().rev().collect();
    let d = max_abs_diff(&left, &right_back);
    assert!(d < 1e-13, "asymmetry {d}");
}

#[test]
fn t_end_zero_is_identity() {
    let u0 = offset_sin(20);
    let u = advance(&u0, Flux::Burgers, &cfg(20, 0.5), 0.0).unwrap();
    assert_eq!(u, u0);
}

#[test]
fn advance_hits_t_end_exactly() {
    // a = 1, dx = 0.01, cfl = 0.5 -> dt = 0.005; t_end = 0.0123 needs
    // steps 0.005, 0.005 and a final clamped 0.0023.
    let n = 100;
    let c = cfg(n, 0.5);
    let flux = Flux::LinearAdvection { a: 1.0 };
    let u0 = offset_sin(n);
    let dt = stable_dt(&u0, flux, &c).unwrap();
    assert_eq!(dt, 0.5 * c.dx);
    let mut manual = u0.clone();
    let mut t = 0.0;
    for _ in 0..2 {
        manual = step_ssp_rk3(&manual, flux, &c, dt).unwrap();
        t += dt;
    }
    manual = step_ssp_rk3(&manual, flux, &c, 0.0123 - t).unwrap();
    let auto = advance(&u0, flux, &c, 0.0123).unwrap();
    assert_eq!(auto, manual);
    // Overshooting by one more full step would differ measurably.
    let over = step_ssp_rk3(&manual, flux, &c, dt).unwrap();
    assert!(max_abs_diff(&over, &auto) > 1e-4);
}

#[test]
fn deterministic_bitwise() {
    let n = 128;
    let c = cfg(n, 0.6);
    let u0 = burgers_pulse(n);
    let a = advance(&u0, Flux::Burgers, &c, 0.3).unwrap();
    let b = advance(&u0, Flux::Burgers, &c, 0.3).unwrap();
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a), bits(&b));
}

// ---------------------------------------------------------------- errors

#[test]
fn too_few_cells() {
    let c = cfg(4, 0.5);
    let u = [1.0; 4];
    assert_eq!(rhs(&u, Flux::Burgers, &c), Err(Weno5Error::TooFewCells));
    assert_eq!(
        advance(&u, Flux::Burgers, &c, 0.1),
        Err(Weno5Error::TooFewCells)
    );
    assert_eq!(
        advance(&[], Flux::Burgers, &c, 0.1),
        Err(Weno5Error::TooFewCells)
    );
    assert!(rhs(&[1.0; 5], Flux::Burgers, &c).is_ok());
}

#[test]
fn invalid_config_variants() {
    let u = [1.0; 8];
    let flux = Flux::LinearAdvection { a: 1.0 };
    let bad = [
        Weno5Config {
            dx: 0.0,
            cfl: 0.5,
            eps: EPS,
        },
        Weno5Config {
            dx: -0.1,
            cfl: 0.5,
            eps: EPS,
        },
        Weno5Config {
            dx: f64::NAN,
            cfl: 0.5,
            eps: EPS,
        },
        Weno5Config {
            dx: 0.1,
            cfl: 0.0,
            eps: EPS,
        },
        Weno5Config {
            dx: 0.1,
            cfl: 1.0 + 1e-12,
            eps: EPS,
        },
        Weno5Config {
            dx: 0.1,
            cfl: f64::INFINITY,
            eps: EPS,
        },
        Weno5Config {
            dx: 0.1,
            cfl: 0.5,
            eps: 0.0,
        },
        Weno5Config {
            dx: 0.1,
            cfl: 0.5,
            eps: -1e-6,
        },
        Weno5Config {
            dx: 0.1,
            cfl: 0.5,
            eps: f64::NAN,
        },
    ];
    for c in bad {
        assert_eq!(rhs(&u, flux, &c), Err(Weno5Error::InvalidConfig), "{c:?}");
        assert_eq!(
            advance(&u, flux, &c, 0.1),
            Err(Weno5Error::InvalidConfig),
            "{c:?}"
        );
    }
    let ok = Weno5Config {
        dx: 0.1,
        cfl: 1.0,
        eps: EPS,
    };
    assert!(advance(&u, flux, &ok, 0.1).is_ok());
    assert_eq!(Weno5Config::new(0.1, 0.5).eps, 1e-6);
    // Non-finite flux parameter, time step and end time.
    let nan_flux = Flux::LinearAdvection { a: f64::NAN };
    assert_eq!(rhs(&u, nan_flux, &ok), Err(Weno5Error::InvalidConfig));
    assert_eq!(
        step_ssp_rk3(&u, flux, &ok, -0.1),
        Err(Weno5Error::InvalidConfig)
    );
    assert_eq!(
        step_ssp_rk3(&u, flux, &ok, f64::NAN),
        Err(Weno5Error::InvalidConfig)
    );
    assert_eq!(advance(&u, flux, &ok, -1.0), Err(Weno5Error::InvalidConfig));
    assert_eq!(
        advance(&u, flux, &ok, f64::INFINITY),
        Err(Weno5Error::InvalidConfig)
    );
}

#[test]
fn non_finite_input() {
    let c = cfg(8, 0.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut u = vec![1.0; 8];
        u[3] = bad;
        assert_eq!(rhs(&u, Flux::Burgers, &c), Err(Weno5Error::NonFinite));
        assert_eq!(
            step_ssp_rk3(&u, Flux::Burgers, &c, 0.01),
            Err(Weno5Error::NonFinite)
        );
        assert_eq!(
            advance(&u, Flux::Burgers, &c, 0.1),
            Err(Weno5Error::NonFinite)
        );
    }
}

#[test]
fn blow_up_reports_non_finite_state() {
    // Finite input whose Burgers flux u^2/2 overflows f64.
    let c = cfg(10, 0.5);
    let u: Vec<f64> = (0..10)
        .map(|i| if i < 5 { 1e200 } else { -1e200 })
        .collect();
    assert_eq!(
        advance(&u, Flux::Burgers, &c, 1.0),
        Err(Weno5Error::NonFiniteState)
    );
    // An oversized explicit step amplifies until overflow.
    let flux = Flux::LinearAdvection { a: 1.0 };
    let mut v = square_wave(10);
    let mut result = Ok(());
    for _ in 0..2000 {
        match step_ssp_rk3(&v, flux, &c, 50.0 * c.dx) {
            Ok(next) => v = next,
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    assert_eq!(result, Err(Weno5Error::NonFiniteState));
}

#[test]
fn tiny_eps_stays_finite() {
    // (eps + beta)^2 would underflow to zero for eps = 1e-200 on flat data.
    let w = weno5_weights([0.5; 5], 1e-200);
    assert_eq!(w, [0.1, 0.6, 0.3]);
    let w = weno5_weights([0.0, 0.0, 0.0, 0.0, 1.0], 1e-200);
    assert!(w.iter().all(|x| x.is_finite()) && w[2] < 1e-6, "{w:?}");
    let c = Weno5Config {
        eps: 1e-200,
        ..cfg(50, 0.4)
    };
    let u = advance(&square_wave(50), Flux::LinearAdvection { a: 1.0 }, &c, 0.3).unwrap();
    assert!(u.iter().all(|x| x.is_finite()));
}

#[test]
fn error_display_is_descriptive() {
    for e in [
        Weno5Error::NonFinite,
        Weno5Error::TooFewCells,
        Weno5Error::InvalidConfig,
        Weno5Error::NonFiniteState,
    ] {
        assert!(!e.to_string().is_empty());
    }
}
