//! Tests for the Neumann solution of the Stefan melting problem.
//!
//! Reference values (erf, one-phase lambda, the equal-density two-phase
//! lambda) were computed independently with mpmath at 40 significant digits.

use multiphysics::stefan_melt::{
    PhaseProps, StefanError, StefanInput, erf, erfc, neumann_residual, one_phase_lambda,
    solve_two_phase,
};

const WATER: PhaseProps = PhaseProps {
    k: 0.6,
    rho: 1000.0,
    cp: 4180.0,
};
const ICE: PhaseProps = PhaseProps {
    k: 2.2,
    rho: 917.0,
    cp: 2050.0,
};

fn ice_melt() -> StefanInput {
    StefanInput {
        liquid: WATER,
        solid: ICE,
        latent_heat: 334_000.0,
        t_melt: 273.15,
        t_wall: 283.15,
        t_initial: 263.15,
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let err = (actual - expected).abs();
    assert!(
        err <= tol,
        "{label}: actual={actual:.17e} expected={expected:.17e} err={err:.3e} > {tol:.3e}"
    );
}

fn assert_rel(actual: f64, expected: f64, tol: f64, label: &str) {
    let rel = (actual - expected).abs() / expected.abs().max(1e-300);
    assert!(
        rel <= tol,
        "{label}: actual={actual:.17e} expected={expected:.17e} rel={rel:.3e} > {tol:.3e}"
    );
}

// ---------------------------------------------------------------- erf

#[test]
fn erf_known_values() {
    let cases = [
        (0.0, 0.0),
        (0.5, 0.5204998778130465),
        (1.0, 0.8427007929497149),
        (2.0, 0.9953222650189527),
        (-1.0, -0.8427007929497149),
        (3.5, 0.9999992569016276),
    ];
    for (x, expected) in cases {
        assert_close(erf(x), expected, 1e-13, &format!("erf({x})"));
    }
}

#[test]
fn erf_is_odd_and_continuous_across_series_switch() {
    let mut x = 0.0;
    while x < 6.0 {
        assert_eq!(erf(-x), -erf(x), "odd symmetry at {x}");
        x += 0.037;
    }
    // Both branches meet at x = 2 without a visible jump.
    let below = erf(2.0 - 1e-12);
    let above = erf(2.0);
    assert!((above - below).abs() < 1e-13, "jump {below} vs {above}");
}

#[test]
fn erf_limits_and_nan() {
    assert_eq!(erf(f64::INFINITY), 1.0);
    assert_eq!(erf(f64::NEG_INFINITY), -1.0);
    assert!(erf(f64::NAN).is_nan());
    assert!(erfc(f64::NAN).is_nan());
    assert_eq!(erfc(f64::INFINITY), 0.0);
    assert_eq!(erfc(f64::NEG_INFINITY), 2.0);
    assert_eq!(erf(40.0), 1.0);
}

#[test]
fn erfc_has_relative_accuracy_in_the_tail() {
    assert_rel(erfc(3.0), 2.209049699858544e-5, 1e-13, "erfc(3)");
    assert_rel(erfc(6.0), 2.1519736712498913e-17, 1e-13, "erfc(6)");
    for x in [-1.5, -0.3, 0.0, 0.7, 1.9, 2.1] {
        assert_close(erf(x) + erfc(x), 1.0, 1e-15, &format!("erf+erfc at {x}"));
    }
}

// ---------------------------------------------------------------- one-phase

#[test]
fn one_phase_lambda_matches_reference_table() {
    let cases = [
        (0.1, 0.22001627274293786),
        (0.5, 0.46478592064624447),
        (1.0, 0.6200626333135955),
        (2.0, 0.8006013628056082),
    ];
    for (st, expected) in cases {
        let lambda = one_phase_lambda(st).unwrap();
        assert_close(lambda, expected, 1e-6, &format!("lambda(St={st})"));
        // Far tighter than the published 1e-6 requirement.
        assert_close(lambda, expected, 1e-13, &format!("lambda(St={st}) tight"));
    }
}

#[test]
fn one_phase_small_stefan_asymptote() {
    // lambda = sqrt(St/2) (1 - St/6 + ...) for St -> 0.
    for st in [1e-3, 1e-5, 1e-8, 1e-12] {
        let lambda = one_phase_lambda(st).unwrap();
        let asym = (st / 2.0).sqrt();
        assert_rel(lambda, asym, st, &format!("asymptote St={st}"));
        assert_rel(
            lambda,
            asym * (1.0 - st / 6.0),
            st * st + 1e-14,
            &format!("2nd order St={st}"),
        );
    }
}

#[test]
fn one_phase_lambda_is_monotone_in_stefan_number() {
    let mut previous = 0.0;
    let mut st = 1e-6;
    while st <= 100.0 {
        let lambda = one_phase_lambda(st).unwrap();
        assert!(lambda > previous, "not increasing at St={st}");
        previous = lambda;
        st *= 1.3;
    }
}

#[test]
fn one_phase_large_stefan_100_converges() {
    let lambda = one_phase_lambda(100.0).unwrap();
    assert_close(lambda, 1.8509462147612088, 1e-12, "lambda(St=100)");
    let lhs = lambda * (lambda * lambda).exp() * erf(lambda);
    assert_rel(lhs, 100.0 / std::f64::consts::PI.sqrt(), 1e-13, "equation");
}

#[test]
fn one_phase_huge_stefan_converges_to_machine_precision() {
    // HR-G2905: |F| here exceeds 1e-12 absolute at the float-adjacent root,
    // so the fallback must judge the residual relative to the term scale.
    let sqrt_pi = std::f64::consts::PI.sqrt();
    for st in [1e200, 1e300] {
        let lambda = one_phase_lambda(st).unwrap_or_else(|e| panic!("St={st}: {e:?}"));
        let lead = lambda * sqrt_pi;
        // F = lead - St e^{-l^2}/erf(l); at the root both terms equal `lead`.
        let liquid = st * (-lambda * lambda).exp() / erf(lambda);
        assert_rel(liquid, lead, 1e-13, "one-phase equation at huge St");
    }
}

#[test]
fn one_phase_rejects_invalid_stefan_numbers() {
    assert_eq!(one_phase_lambda(0.0), Err(StefanError::NonPositiveProperty));
    assert_eq!(
        one_phase_lambda(-2.0),
        Err(StefanError::NonPositiveProperty)
    );
    assert_eq!(one_phase_lambda(f64::NAN), Err(StefanError::NonFinite));
    assert_eq!(one_phase_lambda(f64::INFINITY), Err(StefanError::NonFinite));
}

// ---------------------------------------------------------------- two-phase

#[test]
fn two_phase_reduces_to_one_phase_without_subcooling() {
    let mut input = ice_melt();
    input.t_initial = input.t_melt;
    let sol = solve_two_phase(&input).unwrap();
    let st = WATER.cp * (input.t_wall - input.t_melt) / input.latent_heat;
    assert_close(sol.stefan_solid, 0.0, 0.0, "St_s");
    assert_close(sol.lambda, one_phase_lambda(st).unwrap(), 1e-14, "lambda");
    // The solid stays exactly at t_melt.
    let t = 3600.0;
    let s = sol.front_position(t);
    assert_eq!(sol.temperature(2.0 * s, t), input.t_melt);
}

#[test]
fn two_phase_matches_equal_density_reference() {
    let mut input = ice_melt();
    input.solid.rho = input.liquid.rho;
    let sol = solve_two_phase(&input).unwrap();
    assert_close(sol.lambda, 0.20075181763501002, 1e-13, "lambda");
}

#[test]
fn two_phase_residual_below_tolerance() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    assert!(sol.residual < 1e-12, "reported residual {}", sol.residual);
    let recomputed = neumann_residual(&input, sol.lambda);
    assert!(recomputed.abs() < 1e-12, "recomputed residual {recomputed}");
    // The residual changes sign around the root (it is a genuine root).
    assert!(neumann_residual(&input, sol.lambda * 0.99) < 0.0);
    assert!(neumann_residual(&input, sol.lambda * 1.01) > 0.0);
}

#[test]
fn subcooling_slows_the_front() {
    let mut previous = f64::INFINITY;
    for t_initial in [273.15, 270.0, 260.0, 240.0, 200.0] {
        let mut input = ice_melt();
        input.t_initial = t_initial;
        let lambda = solve_two_phase(&input).unwrap().lambda;
        assert!(lambda < previous, "lambda not decreasing at Ti={t_initial}");
        previous = lambda;
    }
}

#[test]
fn two_phase_lambda_monotone_in_wall_superheat() {
    let mut previous = 0.0;
    for superheat in [0.1, 1.0, 5.0, 20.0, 80.0] {
        let mut input = ice_melt();
        input.t_wall = input.t_melt + superheat;
        let sol = solve_two_phase(&input).unwrap();
        assert!(sol.lambda > previous, "not increasing at dT={superheat}");
        assert!(sol.residual < 1e-12);
        previous = sol.lambda;
    }
}

#[test]
fn two_phase_large_stefan_100_converges() {
    let mut input = ice_melt();
    input.t_wall = input.t_melt + 100.0 * input.latent_heat / WATER.cp;
    let sol = solve_two_phase(&input).unwrap();
    assert_close(sol.stefan_liquid, 100.0, 1e-12, "St_l");
    assert!(sol.residual < 1e-12, "residual {}", sol.residual);
    assert!(sol.lambda < one_phase_lambda(100.0).unwrap());
    assert!(sol.lambda > 1.0);
}

#[test]
fn two_phase_huge_stefan_converges_to_machine_precision() {
    // HR-G2905: (a, beta, nu) = (1e4, 1e2, 1), (1e5, 1e3, 1), (1e6, 1e4, 1)
    // used to return NoConvergence one ulp from the root.
    let same = PhaseProps {
        k: 1.0,
        rho: 1.0,
        cp: 1.0,
    };
    let sqrt_pi = std::f64::consts::PI.sqrt();
    for (a, beta) in [(1e4, 1e2), (1e5, 1e3), (1e6, 1e4)] {
        let input = StefanInput {
            liquid: same,
            solid: same,
            latent_heat: 1.0,
            t_melt: 0.0,
            t_wall: a,
            t_initial: -beta,
        };
        let sol = solve_two_phase(&input).unwrap_or_else(|e| panic!("a={a}: {e:?}"));
        let l = sol.lambda;
        // Sum of term magnitudes: lead + liquid + solid = 2 (lead + solid) at the root.
        let scale = 2.0 * (l * sqrt_pi + beta * (-l * l).exp() / erfc(l));
        let f = neumann_residual(&input, l);
        assert!(f.abs() <= 1e-12 * scale, "a={a}: |F|={f:e}, scale={scale}");
        assert!(
            sol.residual <= 1e-12 * scale,
            "a={a}: residual {}",
            sol.residual
        );
    }
}

#[test]
fn extreme_property_ratios_converge() {
    // Very conductive, strongly subcooled solid: nu << 1 and nu >> 1.
    for (k_s, cp_s) in [(400.0, 100.0), (0.01, 5000.0), (1e4, 10.0)] {
        let mut input = ice_melt();
        input.solid = PhaseProps {
            k: k_s,
            rho: 2000.0,
            cp: cp_s,
        };
        input.t_initial = 100.0;
        let sol = solve_two_phase(&input).unwrap();
        assert!(sol.lambda > 0.0 && sol.lambda.is_finite());
        assert!(
            neumann_residual(&input, sol.lambda).abs() < 1e-12,
            "k_s={k_s}"
        );
    }
}

#[test]
fn solve_is_bitwise_deterministic() {
    let a = solve_two_phase(&ice_melt()).unwrap();
    let b = solve_two_phase(&ice_melt()).unwrap();
    assert_eq!(a.lambda.to_bits(), b.lambda.to_bits());
    assert_eq!(
        a.temperature(0.001, 50.0).to_bits(),
        b.temperature(0.001, 50.0).to_bits()
    );
}

// ---------------------------------------------------------------- front

#[test]
fn front_scales_with_sqrt_time() {
    let sol = solve_two_phase(&ice_melt()).unwrap();
    let s1 = sol.front_position(100.0);
    assert_rel(sol.front_position(400.0), 2.0 * s1, 1e-14, "s(4t)");
    assert_rel(sol.front_position(10_000.0), 10.0 * s1, 1e-14, "s(100t)");
    let alpha_l = WATER.k / (WATER.rho * WATER.cp);
    assert_rel(
        s1,
        2.0 * sol.lambda * (alpha_l * 100.0).sqrt(),
        1e-15,
        "formula",
    );
    // ds/dt = s / (2t).
    assert_rel(sol.front_velocity(100.0), s1 / 200.0, 1e-14, "velocity");
}

#[test]
fn front_at_non_positive_time_is_zero() {
    let sol = solve_two_phase(&ice_melt()).unwrap();
    assert_eq!(sol.front_position(0.0), 0.0);
    assert_eq!(sol.front_position(-5.0), 0.0);
    assert_eq!(sol.front_velocity(0.0), 0.0);
    assert!(sol.front_position(f64::NAN).is_nan());
}

// ---------------------------------------------------------------- temperature

#[test]
fn temperature_at_wall_and_front() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    for t in [1.0, 60.0, 3600.0, 86_400.0] {
        assert_eq!(sol.temperature(0.0, t), input.t_wall, "wall at t={t}");
        let s = sol.front_position(t);
        assert_close(
            sol.temperature(s, t),
            input.t_melt,
            1e-12,
            "front (liquid side)",
        );
        let just_past = s * (1.0 + 1e-12);
        assert_close(
            sol.temperature(just_past, t),
            input.t_melt,
            1e-9,
            "front (solid side)",
        );
    }
}

#[test]
fn temperature_far_field_is_initial() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    let t = 3600.0;
    let s = sol.front_position(t);
    assert_close(sol.temperature(1e3 * s, t), input.t_initial, 1e-12, "far");
    assert_eq!(sol.temperature(1e300, t), input.t_initial);
    assert_eq!(sol.temperature(f64::INFINITY, t), input.t_initial);
}

#[test]
fn temperature_before_heating_is_initial_state() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    assert_eq!(sol.temperature(0.0, 0.0), input.t_wall);
    assert_eq!(sol.temperature(0.01, 0.0), input.t_initial);
    assert_eq!(sol.temperature(0.01, -1.0), input.t_initial);
    assert!(sol.temperature(f64::NAN, 1.0).is_nan());
    assert!(sol.temperature(0.01, f64::NAN).is_nan());
}

#[test]
fn temperature_at_infinite_depth_and_time_is_nan() {
    // HR-G2905: x/sqrt(t) is undefined; `.min(1.0)` used to mask the NaN as t_melt.
    let sol = solve_two_phase(&ice_melt()).unwrap();
    assert!(sol.temperature(f64::INFINITY, f64::INFINITY).is_nan());
    // Either limit alone stays well defined.
    assert_eq!(sol.temperature(f64::INFINITY, 1.0), sol.t_initial);
    assert_eq!(sol.temperature(1.0, f64::INFINITY), sol.t_wall);
}

#[test]
fn temperature_decreases_monotonically_with_depth() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    let t = 1800.0;
    let s = sol.front_position(t);
    let mut previous = f64::INFINITY;
    for i in 0..=400 {
        let x = f64::from(i) * 3.0 * s / 400.0;
        let temp = sol.temperature(x, t);
        assert!(temp <= previous, "non-monotone at x={x}");
        if x < s {
            assert!(temp > input.t_melt, "liquid below melt at x={x}");
        } else if x > s {
            assert!(temp < input.t_melt, "solid above melt at x={x}");
        }
        previous = temp;
    }
}

#[test]
fn stefan_energy_balance_at_front() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    let t = 1200.0;
    let s = sol.front_position(t);
    let h = s * 1e-4;
    // Second-order one-sided differences from each phase.
    let grad_l = (3.0 * sol.temperature(s, t) - 4.0 * sol.temperature(s - h, t)
        + sol.temperature(s - 2.0 * h, t))
        / (2.0 * h);
    let s_plus = s * (1.0 + 1e-14);
    let grad_s = (-3.0 * sol.temperature(s_plus, t) + 4.0 * sol.temperature(s_plus + h, t)
        - sol.temperature(s_plus + 2.0 * h, t))
        / (2.0 * h);
    let latent = input.liquid.rho * input.latent_heat * sol.front_velocity(t);
    let conducted = -input.liquid.k * grad_l + input.solid.k * grad_s;
    assert_rel(conducted, latent, 1e-5, "Stefan condition");
}

#[test]
fn temperature_satisfies_heat_equation_in_each_phase() {
    let input = ice_melt();
    let sol = solve_two_phase(&input).unwrap();
    let t = 900.0;
    let s = sol.front_position(t);
    for (x, alpha) in [
        (0.4 * s, sol.alpha_liquid),
        (0.8 * s, sol.alpha_liquid),
        (1.5 * s, sol.alpha_solid),
        (3.0 * s, sol.alpha_solid),
    ] {
        let hx = s * 1e-3;
        let ht = t * 1e-4;
        let d2x = (sol.temperature(x + hx, t) - 2.0 * sol.temperature(x, t)
            + sol.temperature(x - hx, t))
            / (hx * hx);
        let dt = (sol.temperature(x, t + ht) - sol.temperature(x, t - ht)) / (2.0 * ht);
        assert_rel(dt, alpha * d2x, 1e-4, &format!("PDE at x={x}"));
    }
}

// ---------------------------------------------------------------- errors

#[test]
fn rejects_non_finite_inputs() {
    let mutations: [fn(&mut StefanInput); 7] = [
        |i| i.liquid.k = f64::NAN,
        |i| i.solid.rho = f64::INFINITY,
        |i| i.solid.cp = f64::NEG_INFINITY,
        |i| i.latent_heat = f64::NAN,
        |i| i.t_melt = f64::NAN,
        |i| i.t_wall = f64::INFINITY,
        |i| i.t_initial = f64::NEG_INFINITY,
    ];
    for mutate in mutations {
        let mut input = ice_melt();
        mutate(&mut input);
        assert_eq!(solve_two_phase(&input), Err(StefanError::NonFinite));
    }
}

#[test]
fn rejects_non_positive_properties() {
    let mutations: [fn(&mut StefanInput); 7] = [
        |i| i.liquid.k = 0.0,
        |i| i.liquid.rho = -1.0,
        |i| i.liquid.cp = 0.0,
        |i| i.solid.k = -2.0,
        |i| i.solid.rho = 0.0,
        |i| i.solid.cp = -0.0,
        |i| i.latent_heat = 0.0,
    ];
    for mutate in mutations {
        let mut input = ice_melt();
        mutate(&mut input);
        assert_eq!(
            solve_two_phase(&input),
            Err(StefanError::NonPositiveProperty)
        );
    }
    let mut input = ice_melt();
    input.latent_heat = -334_000.0;
    assert_eq!(
        solve_two_phase(&input),
        Err(StefanError::NonPositiveProperty)
    );
}

#[test]
fn rejects_wall_not_above_melt() {
    let mut input = ice_melt();
    input.t_wall = input.t_melt;
    assert_eq!(solve_two_phase(&input), Err(StefanError::WallNotAboveMelt));
    input.t_wall = input.t_melt - 5.0;
    assert_eq!(solve_two_phase(&input), Err(StefanError::WallNotAboveMelt));
}

#[test]
fn residual_rejects_non_finite_or_non_positive_lambda() {
    let input = ice_melt();
    for lambda in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, 0.0, -0.1] {
        assert!(neumann_residual(&input, lambda).is_nan(), "lambda={lambda}");
    }
    assert!(neumann_residual(&input, 0.2).is_finite());
}

#[test]
fn rejects_initial_above_melt() {
    let mut input = ice_melt();
    input.t_initial = input.t_melt + 0.5;
    assert_eq!(solve_two_phase(&input), Err(StefanError::InitialAboveMelt));
    assert!(neumann_residual(&input, 0.2).is_finite());
}

#[test]
fn errors_have_messages() {
    for err in [
        StefanError::NonFinite,
        StefanError::NonPositiveProperty,
        StefanError::WallNotAboveMelt,
        StefanError::InitialAboveMelt,
        StefanError::NoConvergence,
    ] {
        assert!(!err.to_string().is_empty());
    }
}

// ---------------------------------------------------------------- overflow

const UNIT: PhaseProps = PhaseProps {
    k: 1.0,
    rho: 1.0,
    cp: 1.0,
};

#[test]
fn huge_symmetric_temperatures_converge_to_erf_half() {
    // HR-G2905-R2 blocker 1: the term sum overflowed to +inf while F stayed
    // finite, so the first midpoint was accepted (23% error at 5.5e307).
    // With identical phases and t_wall = -t_initial = dt the Neumann equation
    // is l sqrt(pi) = (dt/sqrt(pi)) (h(l) - g(l)); for dt ~ 1e308 the lead
    // term is negligible and the root is erf(l) = erfc(l), i.e. erf(l) = 1/2.
    let erf_half = 0.476_936_276_204_469_9;
    assert_close(erf(erf_half), 0.5, 1e-15, "erf(erf_half)");
    for dt in [5.5e307, 1.0e308] {
        let input = StefanInput {
            liquid: UNIT,
            solid: UNIT,
            latent_heat: 1.0,
            t_melt: 0.0,
            t_wall: dt,
            t_initial: -dt,
        };
        let lambda = solve_two_phase(&input).unwrap().lambda;
        assert_rel(lambda, erf_half, 1e-12, &format!("dt={dt:e}"));
    }
}

#[test]
fn solid_term_overflow_moves_bracket_left() {
    // HR-G2905-R2 blocker 2: F = +inf from solid-term overflow at the upper
    // end used to move the bracket right until NoConvergence. Coefficients
    // are chosen so liquid = solid = 1.5e308 at the exact root lambda = 0.3.
    let input = StefanInput {
        liquid: PhaseProps {
            k: 1.0,
            rho: 1.0e-40,
            cp: 1.0,
        },
        solid: UNIT,
        latent_heat: 1.0,
        t_melt: 0.0,
        t_wall: 5.393624e307,
        t_initial: -2.820948e268,
    };
    let sol = solve_two_phase(&input).unwrap();
    assert_close(sol.lambda, 0.3, 1e-6, "lambda");
    assert!(sol.residual.is_finite());
}
