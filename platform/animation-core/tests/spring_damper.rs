use animation_core::spring_damper::{Regime, SpringError, SpringParams, settle_time, step, step3};
use std::f64::consts::PI;

fn spring(freq: f64, zeta: f64) -> SpringParams {
    SpringParams::from_frequency(freq, zeta).expect("valid spring")
}

fn energy(p: &SpringParams, x: f64, v: f64, target: f64) -> f64 {
    let y = x - target;
    0.5 * p.stiffness * y * y + 0.5 * p.mass * v * v
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn from_frequency_round_trips() {
    for &(f, z) in &[(0.5, 0.0), (2.0, 0.3), (3.0, 1.0), (10.0, 4.5)] {
        let p = spring(f, z);
        assert!(close(p.natural_frequency(), 2.0 * PI * f, 1e-12 * f));
        assert!(close(p.damping_ratio(), z, 1e-12));
        assert_eq!(p.mass, 1.0);
    }
}

#[test]
fn from_frequency_rejects_bad_inputs() {
    assert_eq!(
        SpringParams::from_frequency(0.0, 0.5),
        Err(SpringError::NonPositiveStiffness)
    );
    assert_eq!(
        SpringParams::from_frequency(-1.0, 0.5),
        Err(SpringError::NonPositiveStiffness)
    );
    assert_eq!(
        SpringParams::from_frequency(1.0, -0.1),
        Err(SpringError::NegativeDamping)
    );
    assert_eq!(
        SpringParams::from_frequency(f64::NAN, 0.5),
        Err(SpringError::NonFinite)
    );
    assert_eq!(
        SpringParams::from_frequency(1.0, f64::INFINITY),
        Err(SpringError::NonFinite)
    );
}

#[test]
fn regime_classification_all_cases_and_boundary() {
    assert_eq!(spring(1.0, 0.0).regime(), Regime::Underdamped);
    assert_eq!(spring(1.0, 0.5).regime(), Regime::Underdamped);
    assert_eq!(spring(1.0, 1.0).regime(), Regime::Critical);
    assert_eq!(spring(1.0, 2.0).regime(), Regime::Overdamped);
    // Exact critical from physical parameters: c = 2·√(k·m).
    let p = SpringParams {
        stiffness: 4.0,
        damping: 4.0,
        mass: 1.0,
    };
    assert_eq!(p.regime(), Regime::Critical);
    // Inside and outside the 1e-9 band.
    assert_eq!(spring(1.0, 1.0 + 5e-10).regime(), Regime::Critical);
    assert_eq!(spring(1.0, 1.0 - 5e-10).regime(), Regime::Critical);
    assert_eq!(spring(1.0, 1.0 + 1e-8).regime(), Regime::Overdamped);
    assert_eq!(spring(1.0, 1.0 - 1e-8).regime(), Regime::Underdamped);
}

#[test]
fn at_rest_at_target_stays_fixed() {
    for &z in &[0.0, 0.4, 1.0, 3.0] {
        let p = spring(2.0, z);
        for &dt in &[1e-3, 0.5, 10.0, 1e6] {
            let (x, v) = step(&p, 7.25, 0.0, 7.25, dt).unwrap();
            assert_eq!(x, 7.25);
            assert_eq!(v, 0.0);
        }
    }
}

#[test]
fn undamped_period_matches_two_pi_over_omega() {
    let p = spring(1.5, 0.0);
    let period = 2.0 * PI / p.natural_frequency();
    let (x, v) = step(&p, 1.0, 0.0, 0.0, period).unwrap();
    assert!(close(x, 1.0, 1e-12), "x after one period = {x}");
    assert!(close(v, 0.0, 1e-10), "v after one period = {v}");
    let (xh, _) = step(&p, 1.0, 0.0, 0.0, 0.5 * period).unwrap();
    assert!(close(xh, -1.0, 1e-12), "x after half period = {xh}");
    let (xq, vq) = step(&p, 1.0, 0.0, 0.0, 0.25 * period).unwrap();
    assert!(close(xq, 0.0, 1e-12));
    assert!(close(vq, -p.natural_frequency(), 1e-10));
}

#[test]
fn undamped_energy_conserved_over_1000_steps() {
    let p = SpringParams {
        stiffness: 37.0,
        damping: 0.0,
        mass: 2.5,
    };
    let (mut x, mut v, target) = (1.3, -0.7, 0.4);
    let e0 = energy(&p, x, v, target);
    for _ in 0..1000 {
        (x, v) = step(&p, x, v, target, 0.0137).unwrap();
        let e = energy(&p, x, v, target);
        assert!((e - e0).abs() <= 1e-10 * e0, "energy drift {e} vs {e0}");
    }
}

#[test]
fn underdamped_envelope_bound() {
    let p = spring(2.0, 0.2);
    let zeta = p.damping_ratio();
    let w0 = p.natural_frequency();
    let alpha = zeta * w0;
    let amp = 1.0 / (1.0 - zeta * zeta).sqrt();
    let mut crossed = false;
    for i in 1..=2000 {
        let t = i as f64 * 0.001;
        let (x, _) = step(&p, 1.0, 0.0, 0.0, t).unwrap();
        assert!(x.abs() <= amp * (-alpha * t).exp() + 1e-12, "t={t} x={x}");
        crossed |= x < 0.0;
    }
    assert!(
        crossed,
        "underdamped spring should oscillate through the target"
    );
}

#[test]
fn critical_never_overshoots_from_rest() {
    let p = spring(3.0, 1.0);
    let mut prev = 2.0;
    for i in 1..=5000 {
        let t = i as f64 * 0.001;
        let (x, v) = step(&p, 2.0, 0.0, 0.0, t).unwrap();
        assert!(x >= 0.0, "overshoot at t={t}: x={x}");
        assert!(x <= prev, "not monotone at t={t}");
        assert!(v <= 0.0);
        prev = x;
    }
}

#[test]
fn overdamped_monotone_approach() {
    let p = spring(1.0, 3.0);
    let mut prev = -5.0;
    for i in 1..=5000 {
        let t = i as f64 * 0.002;
        let (x, _) = step(&p, -5.0, 0.0, 1.0, t).unwrap();
        assert!(x >= prev, "not monotone at t={t}");
        assert!(x <= 1.0, "overshoot at t={t}");
        prev = x;
    }
    assert!(prev > -5.0);
}

fn assert_semigroup(p: &SpringParams) {
    let cases = [
        (1.0, 0.0, 0.0, 0.13, 0.29),
        (-2.0, 3.0, 0.5, 0.01, 0.7),
        (0.3, -4.0, -1.0, 1.1, 0.05),
    ];
    for &(x, v, target, dt1, dt2) in &cases {
        let (xa, va) = step(p, x, v, target, dt1).unwrap();
        let (xb, vb) = step(p, xa, va, target, dt2).unwrap();
        let (xc, vc) = step(p, x, v, target, dt1 + dt2).unwrap();
        assert!(close(xb, xc, 1e-9), "{:?}: x {xb} vs {xc}", p.regime());
        assert!(close(vb, vc, 1e-9), "{:?}: v {vb} vs {vc}", p.regime());
    }
}

#[test]
fn semigroup_underdamped() {
    assert_semigroup(&spring(1.7, 0.0));
    assert_semigroup(&spring(1.7, 0.35));
    assert_semigroup(&spring(1.7, 1.0 - 1e-8));
}

#[test]
fn semigroup_critical() {
    let p = spring(1.7, 1.0);
    assert_eq!(p.regime(), Regime::Critical);
    assert_semigroup(&p);
}

#[test]
fn semigroup_overdamped() {
    assert_semigroup(&spring(1.7, 1.0 + 1e-8));
    assert_semigroup(&spring(1.7, 2.5));
    assert_semigroup(&spring(0.2, 50.0));
}

#[test]
fn large_dt_stays_finite_and_converges() {
    for &z in &[0.05, 0.7, 1.0, 1.5, 20.0] {
        let p = spring(1.0, z);
        let (x, v) = step(&p, 100.0, -40.0, 3.0, 1e6).unwrap();
        assert!(x.is_finite() && v.is_finite());
        assert!(close(x, 3.0, 1e-9), "zeta={z} x={x}");
        assert!(close(v, 0.0, 1e-9), "zeta={z} v={v}");
    }
}

#[test]
fn convergence_as_dt_grows() {
    let p = spring(0.8, 0.6);
    let mut prev_err = f64::INFINITY;
    for &dt in &[5.0, 10.0, 20.0, 40.0] {
        let (x, v) = step(&p, 4.0, 1.0, -1.0, dt).unwrap();
        let err = energy(&p, x, v, -1.0);
        assert!(err < prev_err);
        prev_err = err;
    }
    assert!(prev_err < 1e-12);
}

#[test]
fn dt_zero_is_identity() {
    for &z in &[0.0, 0.5, 1.0, 2.0] {
        let p = spring(2.0, z);
        assert_eq!(step(&p, 1.25, -3.5, 9.0, 0.0), Ok((1.25, -3.5)));
        assert_eq!(
            step3(&p, [1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [0.0; 3], 0.0),
            Ok(([1.0, 2.0, 3.0], [4.0, 5.0, 6.0]))
        );
    }
}

#[test]
fn negative_dt_rejected() {
    let p = spring(1.0, 0.5);
    assert_eq!(step(&p, 0.0, 0.0, 1.0, -1e-9), Err(SpringError::NegativeDt));
    assert_eq!(
        step3(&p, [0.0; 3], [0.0; 3], [1.0; 3], -0.1),
        Err(SpringError::NegativeDt)
    );
}

#[test]
fn non_finite_inputs_rejected() {
    let p = spring(1.0, 0.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(step(&p, bad, 0.0, 0.0, 0.1), Err(SpringError::NonFinite));
        assert_eq!(step(&p, 0.0, bad, 0.0, 0.1), Err(SpringError::NonFinite));
        assert_eq!(step(&p, 0.0, 0.0, bad, 0.1), Err(SpringError::NonFinite));
        assert_eq!(step(&p, 0.0, 0.0, 0.0, bad), Err(SpringError::NonFinite));
        let bp = SpringParams {
            stiffness: bad,
            ..p
        };
        assert_eq!(step(&bp, 0.0, 0.0, 1.0, 0.1), Err(SpringError::NonFinite));
        let bp = SpringParams { damping: bad, ..p };
        assert_eq!(step(&bp, 0.0, 0.0, 1.0, 0.1), Err(SpringError::NonFinite));
        let bp = SpringParams { mass: bad, ..p };
        assert_eq!(step(&bp, 0.0, 0.0, 1.0, 0.1), Err(SpringError::NonFinite));
        assert_eq!(settle_time(&bp, 0.01), Err(SpringError::NonFinite));
    }
    // Finite inputs whose displacement overflows.
    assert_eq!(
        step(&p, f64::MAX, 0.0, -f64::MAX, 0.1),
        Err(SpringError::NonFinite)
    );
}

#[test]
fn zero_or_negative_mass_and_stiffness_rejected() {
    let base = spring(1.0, 0.5);
    for bad in [0.0, -1.0, -0.0] {
        let p = SpringParams { mass: bad, ..base };
        assert_eq!(
            step(&p, 0.0, 0.0, 1.0, 0.1),
            Err(SpringError::NonPositiveMass)
        );
        assert_eq!(settle_time(&p, 0.01), Err(SpringError::NonPositiveMass));
        let p = SpringParams {
            stiffness: bad,
            ..base
        };
        assert_eq!(
            step(&p, 0.0, 0.0, 1.0, 0.1),
            Err(SpringError::NonPositiveStiffness)
        );
        assert_eq!(
            settle_time(&p, 0.01),
            Err(SpringError::NonPositiveStiffness)
        );
    }
}

#[test]
fn negative_damping_rejected() {
    let p = SpringParams {
        stiffness: 10.0,
        damping: -0.01,
        mass: 1.0,
    };
    assert_eq!(
        step(&p, 0.0, 0.0, 1.0, 0.1),
        Err(SpringError::NegativeDamping)
    );
    assert_eq!(settle_time(&p, 0.01), Err(SpringError::NegativeDamping));
}

#[test]
fn step3_matches_per_axis_step() {
    let p = spring(2.2, 0.45);
    let x = [1.0, -2.0, 0.5];
    let v = [0.0, 3.0, -1.5];
    let target = [0.0, 1.0, 2.0];
    let (xo, vo) = step3(&p, x, v, target, 0.137).unwrap();
    for i in 0..3 {
        let (xi, vi) = step(&p, x[i], v[i], target[i], 0.137).unwrap();
        assert_eq!(xo[i].to_bits(), xi.to_bits());
        assert_eq!(vo[i].to_bits(), vi.to_bits());
    }
    // One bad axis fails the whole call.
    assert_eq!(
        step3(&p, [0.0, f64::NAN, 0.0], v, target, 0.1),
        Err(SpringError::NonFinite)
    );
}

#[test]
fn settle_time_monotone_in_zeta_below_one() {
    let mut prev = f64::INFINITY;
    for i in 1..100 {
        let z = i as f64 * 0.01;
        let t = settle_time(&spring(1.0, z), 1e-3).unwrap();
        assert!(t.is_finite() && t > 0.0);
        assert!(
            t < prev,
            "settle time not decreasing at zeta={z}: {t} >= {prev}"
        );
        prev = t;
    }
    // Continuous into the critical case.
    let tc = settle_time(&spring(1.0, 1.0), 1e-3).unwrap();
    assert!(tc <= prev && (prev - tc) / tc < 0.02);
    // Heavier overdamping settles more slowly.
    let t2 = settle_time(&spring(1.0, 2.0), 1e-3).unwrap();
    let t5 = settle_time(&spring(1.0, 5.0), 1e-3).unwrap();
    assert!(tc < t2 && t2 < t5);
}

#[test]
fn settle_time_bound_holds_in_simulation() {
    for &z in &[0.1, 0.5, 1.0, 1.0 + 1e-6, 3.0] {
        let p = spring(1.3, z);
        let tol = 0.01;
        let ts = settle_time(&p, tol).unwrap();
        for i in 0..2000 {
            let t = ts + i as f64 * 0.005;
            let (x, _) = step(&p, 2.0, 0.0, 0.0, t).unwrap();
            assert!(x.abs() < tol * 2.0, "zeta={z} t={t} x={x}");
        }
    }
}

#[test]
fn settle_time_undamped_is_infinite() {
    assert_eq!(settle_time(&spring(1.0, 0.0), 0.01), Ok(f64::INFINITY));
}

#[test]
fn settle_time_bad_tolerance() {
    let p = spring(1.0, 0.5);
    for bad in [0.0, -0.1, 1.0, 2.0, f64::NAN, f64::INFINITY] {
        assert_eq!(settle_time(&p, bad), Err(SpringError::BadTolerance));
    }
}

#[test]
fn results_are_deterministic() {
    let p = spring(1.9, 0.27);
    let a = step(&p, 0.3, -1.1, 2.0, 0.77).unwrap();
    let b = step(&p, 0.3, -1.1, 2.0, 0.77).unwrap();
    assert_eq!(a.0.to_bits(), b.0.to_bits());
    assert_eq!(a.1.to_bits(), b.1.to_bits());
    let s1 = settle_time(&p, 1e-4).unwrap();
    let s2 = settle_time(&p, 1e-4).unwrap();
    assert_eq!(s1.to_bits(), s2.to_bits());
}

#[test]
fn error_display_is_nonempty() {
    for e in [
        SpringError::NonFinite,
        SpringError::NonPositiveStiffness,
        SpringError::NegativeDamping,
        SpringError::NonPositiveMass,
        SpringError::NegativeDt,
        SpringError::BadTolerance,
    ] {
        assert!(!e.to_string().is_empty());
    }
}

// HR-G2605 regression: overdamped `β` must not be computed by squaring `ζ`.
#[test]
fn huge_damping_ratio_does_not_teleport() {
    let p = spring(1.0, 1e155);
    assert_eq!(p.regime(), Regime::Overdamped);
    // σ = ω0²/(α + β) ≈ π·1e-155, so the spring barely moves in a microsecond.
    let (x, v) = step(&p, 10.0, 0.0, 0.0, 1e-6).unwrap();
    assert!(close(x, 10.0, 1e-12), "x = {x}");
    assert!(v.abs() < 1e-100, "v = {v}");
    let (x1, v1) = step(&p, 10.0, 0.0, 0.0, 1e-6).unwrap();
    let (x2, v2) = step(&p, x1, v1, 0.0, 1e-6).unwrap();
    let (xs, vs) = step(&p, 10.0, 0.0, 0.0, 2e-6).unwrap();
    assert!(close(x2, xs, 1e-12), "{x2} vs {xs}");
    assert!(close(v2, vs, 1e-100), "{v2} vs {vs}");
    let t = settle_time(&p, 1e-3).unwrap();
    assert!(t.is_finite() && t > 1e150, "t = {t}");
}

// HR-G2605 regression: `α` near f64::MAX must not overflow `α + β` or `2β`.
#[test]
fn near_max_decay_rate_matches_slow_root() {
    // α = 1e307, ω0² = 1e307, so σ = ω0²/(α + β) = 0.5 to within rounding and
    // the fast mode vanishes instantly: y(t) = y0·e^{-t/2}, v = -y/2.
    let p = SpringParams {
        stiffness: 1e307,
        damping: 2e307,
        mass: 1.0,
    };
    assert_eq!(p.regime(), Regime::Overdamped);
    let expect = 10.0 * (-0.5_f64).exp();
    let (x, v) = step(&p, 10.0, 0.0, 0.0, 1.0).unwrap();
    assert!(close(x, expect, 1e-12), "x = {x}");
    assert!(close(v, -0.5 * expect, 1e-12), "v = {v}");
    let (xh, vh) = step(&p, 10.0, 0.0, 0.0, 0.5).unwrap();
    let (x2, v2) = step(&p, xh, vh, 0.0, 0.5).unwrap();
    assert!(
        close(x2, x, 1e-12) && close(v2, v, 1e-12),
        "{x2},{v2} vs {x},{v}"
    );
    let t = settle_time(&p, 1e-3).unwrap();
    assert!(t.is_finite() && t > 0.0, "t = {t}");
}

// HR-G2605 regression: `k·m` and `2·m` must not overflow or underflow.
#[test]
fn extreme_scale_parameters_keep_their_physics() {
    let unit_critical = SpringParams {
        stiffness: 1.0,
        damping: 2.0,
        mass: 1.0,
    };
    let reference = step(&unit_critical, 10.0, 0.0, 0.0, 1.0).unwrap();
    assert!(close(reference.0, 20.0 / std::f64::consts::E, 1e-12));
    for scale in [1e200, 1e-200] {
        let p = SpringParams {
            stiffness: scale,
            damping: 2.0 * scale,
            mass: scale,
        };
        assert!(close(p.damping_ratio(), 1.0, 1e-15), "scale {scale}");
        assert!(close(p.natural_frequency(), 1.0, 1e-15), "scale {scale}");
        assert_eq!(p.regime(), Regime::Critical, "scale {scale}");
        let (x, v) = step(&p, 10.0, 0.0, 0.0, 1.0).unwrap();
        assert!(close(x, reference.0, 1e-12), "scale {scale}: x = {x}");
        assert!(close(v, reference.1, 1e-12), "scale {scale}: v = {v}");
    }

    // True α = 0.5, ω0 = 1, ζ = 0.5; `2·m` alone would overflow.
    let big = SpringParams {
        stiffness: 1e308,
        damping: 1e308,
        mass: 1e308,
    };
    let unit = SpringParams {
        stiffness: 1.0,
        damping: 1.0,
        mass: 1.0,
    };
    assert!(close(big.damping_ratio(), 0.5, 1e-15));
    assert_eq!(big.regime(), Regime::Underdamped);
    let (xb, vb) = step(&big, 10.0, 0.0, 0.0, 1.3).unwrap();
    let (xu, vu) = step(&unit, 10.0, 0.0, 0.0, 1.3).unwrap();
    assert!(close(xb, xu, 1e-12) && close(vb, vu, 1e-12));
    let tb = settle_time(&big, 1e-3).unwrap();
    let tu = settle_time(&unit, 1e-3).unwrap();
    assert!(tb.is_finite() && close(tb, tu, 1e-9 * tu), "{tb} vs {tu}");
}

#[test]
fn underflowed_decay_rate_fails_closed() {
    // c/m underflows to zero although c > 0: refuse rather than run undamped.
    let p = SpringParams {
        stiffness: 1.0,
        damping: 1e-300,
        mass: 1e300,
    };
    assert_eq!(step(&p, 1.0, 0.0, 0.0, 0.1), Err(SpringError::NonFinite));
    assert_eq!(settle_time(&p, 1e-3), Err(SpringError::NonFinite));
}
