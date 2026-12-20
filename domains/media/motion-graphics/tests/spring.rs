//! Integration tests for `motion_graphics::spring`.

use motion_graphics::spring::{Regime, Spring, SpringError, SpringParams, spring_vec};

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{ctx}: expected {expected} +/- {tol}, got {actual} (diff = {diff})"
    );
}

fn params_for_zeta(stiffness: f64, mass: f64, zeta: f64) -> SpringParams {
    let c_crit = 2.0 * stiffness.sqrt() * mass.sqrt();
    SpringParams {
        stiffness,
        damping: zeta * c_crit,
        mass,
    }
}

// 1. value(0) = from across all three regimes.
#[test]
fn value_at_zero_equals_from() {
    for &(zeta, regime) in &[
        (0.4, Regime::Under),
        (1.0, Regime::Critical),
        (2.2, Regime::Over),
    ] {
        let params = params_for_zeta(150.0, 1.5, zeta);
        assert_eq!(params.regime(), regime);
        let spring = Spring::new(params, -12.5, 42.25, 7.5).unwrap();
        assert_eq!(spring.regime(), regime);
        assert_close(spring.value(0.0).unwrap(), -12.5, 1e-9, "value(0)");
    }
}

// 2. velocity(0) = v0 for each of the 3 regimes.
#[test]
fn velocity_at_zero_equals_v0_all_regimes() {
    for &(zeta, regime) in &[
        (0.35, Regime::Under),
        (1.0, Regime::Critical),
        (1.8, Regime::Over),
    ] {
        let params = params_for_zeta(100.0, 1.0, zeta);
        assert_eq!(params.regime(), regime);
        for &v0 in &[-25.0, 0.0, 18.75] {
            let spring = Spring::new(params, 0.0, 10.0, v0).unwrap();
            assert_close(spring.velocity(0.0).unwrap(), v0, 1e-9, "velocity(0)");
        }
    }
}

// 3. As t -> large, value -> to and velocity -> 0 in each regime.
#[test]
fn large_time_converges_to_target_all_regimes() {
    for &(zeta, regime) in &[
        (0.5, Regime::Under),
        (1.0, Regime::Critical),
        (2.0, Regime::Over),
    ] {
        let params = params_for_zeta(100.0, 1.0, zeta);
        assert_eq!(params.regime(), regime);
        let target = 73.5;
        let spring = Spring::new(params, -15.0, target, 12.0).unwrap();
        assert_close(spring.value(100.0).unwrap(), target, 1e-9, "value(100)");
        assert_close(spring.velocity(100.0).unwrap(), 0.0, 1e-9, "velocity(100)");
        // Extreme time beyond exp underflow must stay finite and equal to target.
        assert_close(spring.value(1e6).unwrap(), target, 1e-9, "value(1e6)");
        assert_close(spring.velocity(1e6).unwrap(), 0.0, 1e-9, "velocity(1e6)");
    }
}

// 4. Regime classification for chosen zeta = 0.5, 1, and 2 (plus near-critical tolerance).
#[test]
fn regime_classification_for_standard_zetas() {
    assert_eq!(params_for_zeta(100.0, 1.0, 0.5).regime(), Regime::Under);
    assert_eq!(params_for_zeta(100.0, 1.0, 1.0).regime(), Regime::Critical);
    assert_eq!(params_for_zeta(100.0, 1.0, 2.0).regime(), Regime::Over);

    // Within 1e-9 relative tolerance of 1.0 classifies as Critical.
    assert_eq!(
        params_for_zeta(100.0, 1.0, 1.0 + 5e-10).regime(),
        Regime::Critical
    );
    assert_eq!(
        params_for_zeta(100.0, 1.0, 1.0 - 5e-10).regime(),
        Regime::Critical
    );
    assert_eq!(
        params_for_zeta(100.0, 1.0, 1.0 - 5e-9).regime(),
        Regime::Under
    );
    assert_eq!(
        params_for_zeta(100.0, 1.0, 1.0 + 5e-9).regime(),
        Regime::Over
    );
}

// 5. Underdamped overshoot exceeds `to`.
#[test]
fn underdamped_overshoot_exceeds_target() {
    let params = params_for_zeta(100.0, 1.0, 0.3);
    assert_eq!(params.regime(), Regime::Under);

    // Upward motion: from 0 -> 1 should exceed 1.
    let up = Spring::new(params, 0.0, 1.0, 0.0).unwrap();
    let max_up = (0..500)
        .map(|i| up.value(f64::from(i) * 0.002).unwrap())
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_up > 1.2,
        "expected clear upward overshoot > 1.2, got {max_up}"
    );

    // Downward motion: from 1 -> 0 should dip below 0.
    let down = Spring::new(params, 1.0, 0.0, 0.0).unwrap();
    let min_down = (0..500)
        .map(|i| down.value(f64::from(i) * 0.002).unwrap())
        .fold(f64::INFINITY, f64::min);
    assert!(
        min_down < -0.2,
        "expected clear downward overshoot < -0.2, got {min_down}"
    );
}

// 6. Critical and over-damped have no overshoot when v0 = 0.
#[test]
fn critical_and_overdamped_have_no_overshoot_when_v0_zero() {
    for &zeta in &[1.0, 1.5, 4.0] {
        let params = params_for_zeta(100.0, 1.0, zeta);
        let up = Spring::new(params, 0.0, 1.0, 0.0).unwrap();
        let down = Spring::new(params, 1.0, 0.0, 0.0).unwrap();
        let mut prev_up = 0.0;
        let mut prev_down = 1.0;
        for i in 1..=2000 {
            let t = f64::from(i) * 0.002;
            let vu = up.value(t).unwrap();
            let vd = down.value(t).unwrap();
            assert!(vu <= 1.0 + 1e-12, "zeta={zeta} up overshot at t={t}: {vu}");
            assert!(
                vu >= prev_up - 1e-12,
                "zeta={zeta} up non-monotone at t={t}"
            );
            assert!(vd >= -1e-12, "zeta={zeta} down overshot at t={t}: {vd}");
            assert!(
                vd <= prev_down + 1e-12,
                "zeta={zeta} down non-monotone at t={t}"
            );
            prev_up = vu;
            prev_down = vd;
        }
    }
}

// 7. Finite-difference velocity matches the analytic velocity within 1e-6.
#[test]
fn finite_difference_velocity_matches_analytic() {
    let h = 1e-6;
    for &(zeta, regime) in &[
        (0.45, Regime::Under),
        (1.0, Regime::Critical),
        (2.5, Regime::Over),
    ] {
        let params = params_for_zeta(144.0, 1.2, zeta);
        assert_eq!(params.regime(), regime);
        let spring = Spring::new(params, -3.0, 5.0, 4.25).unwrap();
        for &t in &[0.01, 0.05, 0.15, 0.4, 1.0, 2.0] {
            let fd = (spring.value(t + h).unwrap() - spring.value(t - h).unwrap()) / (2.0 * h);
            let analytic = spring.velocity(t).unwrap();
            assert_close(analytic, fd, 1e-6, &format!("regime={regime:?} t={t}"));
        }
    }
}

// 8. ODE residual m*x'' + c*x' + k*(x - to) ~= 0 numerically across all regimes.
#[test]
fn ode_residual_is_near_zero_all_regimes() {
    let h = 1e-6;
    for &(zeta, regime) in &[
        (0.3, Regime::Under),
        (1.0, Regime::Critical),
        (2.4, Regime::Over),
    ] {
        let params = params_for_zeta(160.0, 2.0, zeta);
        assert_eq!(params.regime(), regime);
        let target = 12.0;
        let spring = Spring::new(params, 2.0, target, -8.0).unwrap();
        for &t in &[0.02, 0.1, 0.3, 0.75, 1.5] {
            let x = spring.value(t).unwrap();
            let v = spring.velocity(t).unwrap();
            let a = (spring.velocity(t + h).unwrap() - spring.velocity(t - h).unwrap()) / (2.0 * h);
            let residual = params.mass * a + params.damping * v + params.stiffness * (x - target);
            assert_close(
                residual,
                0.0,
                1e-5,
                &format!("ODE residual regime={regime:?} t={t}"),
            );
        }
    }
}

// 9. settle_time is monotone in epsilon, and the settled condition holds for all later t.
#[test]
fn settle_time_is_monotone_in_epsilon() {
    let epsilons = [1e-1, 1e-2, 1e-3, 1e-4, 1e-5];
    for &zeta in &[0.4, 1.0, 2.5] {
        let params = params_for_zeta(100.0, 1.0, zeta);
        let spring = Spring::new(params, 0.0, 1.0, 0.0).unwrap();

        let mut prev_t = 0.0;
        for &eps in &epsilons {
            let t_settle = spring.settle_time(eps).unwrap();
            assert!(
                t_settle >= prev_t,
                "zeta={zeta}: settle_time({eps}) = {t_settle} < prev {prev_t}"
            );
            // Verify |x - to| < eps and |v| < eps at and after t_settle.
            for k in 0..=200 {
                let s = t_settle + f64::from(k) * 0.005;
                let dx = (spring.value(s).unwrap() - spring.to()).abs();
                let dv = spring.velocity(s).unwrap().abs();
                assert!(dx < eps, "zeta={zeta} eps={eps} s={s}: |dx|={dx} >= {eps}");
                assert!(dv < eps, "zeta={zeta} eps={eps} s={s}: |dv|={dv} >= {eps}");
            }
            prev_t = t_settle;
        }
        // Tightest epsilon should settle strictly later than coarsest.
        assert!(
            spring.settle_time(1e-5).unwrap() > spring.settle_time(1e-1).unwrap(),
            "zeta={zeta}: expected strictly longer settle time for tighter epsilon"
        );
    }
}

// 10. Critical settles faster than strongly over-damped.
#[test]
fn critical_settles_faster_than_strongly_overdamped() {
    let crit = Spring::new(params_for_zeta(100.0, 1.0, 1.0), 0.0, 1.0, 0.0).unwrap();
    let over = Spring::new(params_for_zeta(100.0, 1.0, 5.0), 0.0, 1.0, 0.0).unwrap();

    let t_crit = crit.settle_time(1e-3).unwrap();
    let t_over = over.settle_time(1e-3).unwrap();
    assert!(
        t_crit < t_over,
        "expected critical ({t_crit}) to settle faster than overdamped ({t_over})"
    );
}

// 11. Zero damping gives NeverSettles (and conserves mechanical energy).
#[test]
fn zero_damping_gives_never_settles() {
    let params = SpringParams::new(100.0, 0.0, 2.0).unwrap();
    assert_eq!(params.regime(), Regime::Under);
    let spring = Spring::new(params, 0.0, 1.0, 0.0).unwrap();
    assert_eq!(spring.settle_time(1e-3), Err(SpringError::NeverSettles));

    // Mechanical energy E = 0.5*m*v^2 + 0.5*k*(x - to)^2 stays constant.
    let e0 = 0.5 * params.stiffness * (spring.from() - spring.to()).powi(2);
    for &t in &[0.1, 0.7, 3.3, 25.0] {
        let y = spring.value(t).unwrap() - spring.to();
        let v = spring.velocity(t).unwrap();
        let energy = 0.5 * params.mass * v * v + 0.5 * params.stiffness * y * y;
        assert_close(energy, e0, 1e-9, &format!("energy conservation at t={t}"));
    }
}

// 12. Negative damping is rejected.
#[test]
fn negative_damping_is_rejected() {
    let bad = SpringParams {
        stiffness: 100.0,
        damping: -0.1,
        mass: 1.0,
    };
    assert_eq!(
        SpringParams::new(100.0, -0.1, 1.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(bad, 0.0, 1.0, 0.0),
        Err(SpringError::InvalidParams)
    );
}

// 13. Zero or negative mass (and zero or negative stiffness) is rejected.
#[test]
fn zero_mass_and_nonpositive_stiffness_rejected() {
    assert_eq!(
        Spring::new(
            SpringParams {
                stiffness: 100.0,
                damping: 10.0,
                mass: 0.0
            },
            0.0,
            1.0,
            0.0
        ),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(
            SpringParams {
                stiffness: 100.0,
                damping: 10.0,
                mass: -1.0
            },
            0.0,
            1.0,
            0.0
        ),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(
            SpringParams {
                stiffness: 0.0,
                damping: 10.0,
                mass: 1.0
            },
            0.0,
            1.0,
            0.0
        ),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(
            SpringParams {
                stiffness: -50.0,
                damping: 10.0,
                mass: 1.0
            },
            0.0,
            1.0,
            0.0
        ),
        Err(SpringError::InvalidParams)
    );
}

// 14. NaN/Inf `from`, `to`, `v0`, or params are rejected.
#[test]
fn nan_and_inf_inputs_rejected() {
    let ok = SpringParams::gentle();
    assert_eq!(
        Spring::new(ok, f64::NAN, 1.0, 0.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(ok, 0.0, f64::INFINITY, 0.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        Spring::new(ok, 0.0, 1.0, f64::NEG_INFINITY),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::new(f64::NAN, 10.0, 1.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::new(100.0, f64::INFINITY, 1.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::new(100.0, 10.0, f64::NAN),
        Err(SpringError::InvalidParams)
    );
}

// 15. Negative and non-finite t are rejected.
#[test]
fn negative_and_nonfinite_time_rejected() {
    let spring = Spring::new(SpringParams::gentle(), 0.0, 1.0, 0.0).unwrap();
    for &bad_t in &[-1.0, -1e-12, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(spring.value(bad_t), Err(SpringError::InvalidTime));
        assert_eq!(spring.velocity(bad_t), Err(SpringError::InvalidTime));
        assert_eq!(
            spring_vec(SpringParams::gentle(), [0.0, 1.0], [1.0, 2.0], bad_t),
            Err(SpringError::InvalidTime)
        );
    }
}

// 16. `sample` length equals `frames` and matches pointwise evaluation.
#[test]
fn sample_length_and_values_match() {
    let spring = Spring::new(SpringParams::wobbly(), 0.0, 100.0, 5.0).unwrap();
    let fps = 60.0;
    let frames = 90;
    let samples = spring.sample(fps, frames).unwrap();
    assert_eq!(samples.len(), frames);
    for (i, &val) in samples.iter().enumerate() {
        let t = (i as f64) / fps;
        assert_close(val, spring.value(t).unwrap(), 1e-9, &format!("frame {i}"));
    }
}

// 17. `sample` with fps <= 0, non-finite fps, or frames == 0 is rejected.
#[test]
fn sample_invalid_fps_or_frames_rejected() {
    let spring = Spring::new(SpringParams::stiff(), 0.0, 1.0, 0.0).unwrap();
    assert_eq!(spring.sample(0.0, 60), Err(SpringError::InvalidSampling));
    assert_eq!(spring.sample(-30.0, 60), Err(SpringError::InvalidSampling));
    assert_eq!(
        spring.sample(f64::NAN, 60),
        Err(SpringError::InvalidSampling)
    );
    assert_eq!(
        spring.sample(f64::INFINITY, 60),
        Err(SpringError::InvalidSampling)
    );
    assert_eq!(spring.sample(60.0, 0), Err(SpringError::InvalidSampling));
}

// 18. `from_response(bounce = 0)` is critical; positive bounce is under; negative bounce is over.
#[test]
fn from_response_bounce_mapping_regimes() {
    let crit = SpringParams::from_response(0.5, 0.0).unwrap();
    assert_eq!(crit.regime(), Regime::Critical);
    assert_close(crit.damping_ratio(), 1.0, 1e-9, "bounce=0 zeta");

    let under = SpringParams::from_response(0.5, 0.4).unwrap();
    assert_eq!(under.regime(), Regime::Under);
    assert_close(under.damping_ratio(), 0.6, 1e-9, "bounce=0.4 zeta");

    let over = SpringParams::from_response(0.5, -0.5).unwrap();
    assert_eq!(over.regime(), Regime::Over);
    assert_close(over.damping_ratio(), 2.0, 1e-9, "bounce=-0.5 zeta");
}

// 19. `from_response` rejects bounce >= 1.0, bounce <= -1.0, duration <= 0, and non-finite inputs.
#[test]
fn from_response_invalid_inputs_rejected() {
    assert_eq!(
        SpringParams::from_response(0.5, 1.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(0.5, 1.5),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(0.5, -1.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(0.5, -1.2),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(0.0, 0.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(-0.5, 0.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(f64::NAN, 0.0),
        Err(SpringError::InvalidParams)
    );
    assert_eq!(
        SpringParams::from_response(0.5, f64::NAN),
        Err(SpringError::InvalidParams)
    );
}

// 20. Presets are valid and produce finite, settling trajectories.
#[test]
fn presets_are_valid_and_settle() {
    for (name, params) in [
        ("gentle", SpringParams::gentle()),
        ("wobbly", SpringParams::wobbly()),
        ("stiff", SpringParams::stiff()),
    ] {
        let spring = Spring::new(params, 0.0, 1.0, 0.0).unwrap();
        let t_settle = spring.settle_time(1e-3).unwrap();
        assert!(
            t_settle > 0.0 && t_settle.is_finite(),
            "{name}: invalid settle time {t_settle}"
        );
        assert_close(spring.value(t_settle).unwrap(), 1.0, 1e-3, name);
        let samples = spring.sample(60.0, 120).unwrap();
        assert!(
            samples.iter().all(|v| v.is_finite()),
            "{name}: non-finite sample"
        );
    }
}

// 21. `spring_vec` is component-wise equal to the scalar version.
#[test]
fn spring_vec_matches_scalar_component_wise() {
    let params = SpringParams::wobbly();
    let from = [-10.0, 0.0, 25.0, 100.0];
    let to = [5.0, 1.0, -15.0, 100.0];
    for &t in &[0.0, 0.05, 0.25, 1.2] {
        let vec_res = spring_vec(params, from, to, t).unwrap();
        for i in 0..4 {
            let scalar = Spring::new(params, from[i], to[i], 0.0)
                .unwrap()
                .value(t)
                .unwrap();
            assert_close(vec_res[i], scalar, 1e-9, &format!("vec[{i}] at t={t}"));
        }
    }

    // Invalid component in spring_vec fails closed.
    assert_eq!(
        spring_vec(params, [0.0, f64::NAN], [1.0, 2.0], 0.1),
        Err(SpringError::InvalidParams)
    );
}

// 22. Evaluation, sampling, and settle_time are deterministic.
#[test]
fn results_are_deterministic() {
    let params = SpringParams::from_response(0.4, 0.35).unwrap();
    let s1 = Spring::new(params, -5.0, 20.0, 3.0).unwrap();
    let s2 = Spring::new(params, -5.0, 20.0, 3.0).unwrap();

    assert_eq!(
        s1.settle_time(1e-4).unwrap().to_bits(),
        s2.settle_time(1e-4).unwrap().to_bits()
    );
    let samples1 = s1.sample(60.0, 120).unwrap();
    let samples2 = s2.sample(60.0, 120).unwrap();
    assert_eq!(samples1.len(), samples2.len());
    for (a, b) in samples1.iter().zip(samples2.iter()) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
}

// 23. from == to with v0 = 0 stays constant for all t >= 0.
#[test]
fn stationary_spring_stays_constant() {
    for &zeta in &[0.5, 1.0, 2.0] {
        let params = params_for_zeta(120.0, 1.0, zeta);
        let spring = Spring::new(params, 42.0, 42.0, 0.0).unwrap();
        for &t in &[0.0, 0.01, 1.0, 100.0] {
            assert_close(spring.value(t).unwrap(), 42.0, 1e-9, "stationary value");
            assert_close(
                spring.velocity(t).unwrap(),
                0.0,
                1e-9,
                "stationary velocity",
            );
        }
        assert_close(
            spring.settle_time(1e-6).unwrap(),
            0.0,
            1e-9,
            "stationary settle_time",
        );
    }
}

// 24. Invalid epsilon values are rejected with InvalidEpsilon.
#[test]
fn invalid_epsilon_rejected() {
    let spring = Spring::new(SpringParams::gentle(), 0.0, 1.0, 0.0).unwrap();
    for &bad_eps in &[0.0, -1e-3, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            spring.settle_time(bad_eps),
            Err(SpringError::InvalidEpsilon)
        );
    }
}

// 25. settle_time checks ALL later t even when |x(0) - to| < eps and |v(0)| < eps.
#[test]
fn settle_time_detects_later_excursion_when_initially_inside_epsilon() {
    // High natural frequency omega0 = 100: starting at y0 = 0.5*eps with v0 = 0
    // is inside eps at t = 0, but velocity accelerates to ~ -37*eps shortly after!
    let eps = 1e-2;
    let params = params_for_zeta(10_000.0, 1.0, 1.0);
    let spring = Spring::new(params, 0.5 * eps, 0.0, 0.0).unwrap();
    assert!((spring.value(0.0).unwrap() - spring.to()).abs() < eps);
    assert!(spring.velocity(0.0).unwrap().abs() < eps);

    let t_settle = spring.settle_time(eps).unwrap();
    assert!(
        t_settle > 0.01,
        "expected nonzero settle time due to velocity excursion, got {t_settle}"
    );
    for k in 0..=100 {
        let s = t_settle + f64::from(k) * 0.001;
        assert!((spring.value(s).unwrap() - spring.to()).abs() < eps);
        assert!(spring.velocity(s).unwrap().abs() < eps);
    }
}

// 26. Strongly overdamped spring (zeta = 1000) stays numerically accurate without cancellation.
#[test]
fn strongly_overdamped_no_cancellation() {
    let params = params_for_zeta(100.0, 1.0, 1000.0);
    assert_eq!(params.regime(), Regime::Over);
    let spring = Spring::new(params, 0.0, 1.0, 0.0).unwrap();

    // Slow mode rate r1 ~= -omega0 / (2*zeta) = -10 / 2000 = -0.005 s^-1.
    // At t = 200 s, y(t) ~= -exp(-1) = -0.367879..., so x(200) ~= 1 - exp(-1).
    let expected = 1.0 - (-1.0_f64).exp();
    assert_close(
        spring.value(200.0).unwrap(),
        expected,
        1e-4,
        "strongly overdamped slow mode",
    );
    let t_settle = spring.settle_time(1e-2).unwrap();
    assert!(
        t_settle > 500.0 && t_settle < 2000.0,
        "unexpected settle time {t_settle}"
    );
}
