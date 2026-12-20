use cfd::pipe_friction::{
    COLEBROOK_MAX_ITER, FlowRegime, FrictionError, FrictionModel, colebrook,
    colebrook_with_max_iterations, darcy, haaland, head_loss, laminar, regime, swamee_jain,
};

const MODELS: [FrictionModel; 3] = [
    FrictionModel::Colebrook,
    FrictionModel::SwameeJain,
    FrictionModel::Haaland,
];
// Fully turbulent range. Swamee-Jain is stated to be within ~1-2% for
// 5e3 <= Re <= 1e8, but near Re ~ 5e3-1e4 with ε/D = 1e-2 it deviates by
// 2-3% from Colebrook (see `swamee_jain_degrades_near_transition`), so the
// 2% grid starts at Re = 2e4.
const GRID_RE: [f64; 6] = [2.0e4, 5.0e4, 1.0e5, 1.0e6, 1.0e7, 1.0e8];
const GRID_ROUGH: [f64; 5] = [0.0, 1.0e-5, 1.0e-4, 1.0e-3, 1.0e-2];

fn rel_err(actual: f64, expected: f64) -> f64 {
    (actual - expected).abs() / expected.abs()
}

/// Colebrook residual in `x = 1/sqrt(f)` form.
fn colebrook_residual(re: f64, rel_rough: f64, f: f64) -> f64 {
    let x = 1.0 / f.sqrt();
    x + 2.0 * (rel_rough / 3.7 + 2.51 * x / re).log10()
}

#[test]
fn laminar_is_exactly_64_over_re() {
    for re in [1.0e-3, 1.0, 100.0, 1000.0, 2299.0] {
        assert_eq!(laminar(re).unwrap(), 64.0 / re);
    }
    assert_eq!(laminar(64.0).unwrap(), 1.0);
}

#[test]
fn colebrook_matches_moody_rough_point() {
    let f = colebrook(1.0e5, 1.0e-4).unwrap();
    assert!((f - 0.0185).abs() < 2.0e-4, "f = {f}");
}

#[test]
fn colebrook_matches_moody_smooth_point() {
    let f = colebrook(1.0e6, 0.0).unwrap();
    assert!((f - 0.01165).abs() < 1.0e-4, "f = {f}");
}

#[test]
fn colebrook_residual_is_tiny_at_solution() {
    for &re in &GRID_RE {
        for &rr in &GRID_ROUGH {
            let f = colebrook(re, rr).unwrap();
            let r = colebrook_residual(re, rr, f);
            assert!(r.abs() < 1.0e-10, "re={re} rr={rr} residual={r:e}");
        }
    }
}

#[test]
fn swamee_jain_within_two_percent_of_colebrook_on_grid() {
    for &re in &GRID_RE {
        for &rr in &GRID_ROUGH {
            let c = colebrook(re, rr).unwrap();
            let s = swamee_jain(re, rr).unwrap();
            assert!(rel_err(s, c) < 0.02, "re={re} rr={rr} sj={s} cb={c}");
        }
    }
}

#[test]
fn swamee_jain_degrades_near_transition() {
    // Documented weakness of the explicit fit: still within 3.5% at the
    // rough corner just above the turbulent threshold.
    for re in [5.0e3, 1.0e4] {
        let c = colebrook(re, 1.0e-2).unwrap();
        let s = swamee_jain(re, 1.0e-2).unwrap();
        let e = rel_err(s, c);
        assert!(e > 0.02 && e < 0.035, "re={re} err={e}");
    }
}

#[test]
fn haaland_within_two_percent_of_colebrook_on_grid() {
    for &re in &GRID_RE {
        for &rr in &GRID_ROUGH {
            let c = colebrook(re, rr).unwrap();
            let h = haaland(re, rr).unwrap();
            assert!(rel_err(h, c) < 0.02, "re={re} rr={rr} ha={h} cb={c}");
        }
    }
}

#[test]
fn smooth_pipe_friction_decreases_with_reynolds() {
    for model in MODELS {
        let mut prev = f64::INFINITY;
        for re in [5.0e3, 1.0e4, 3.0e4, 1.0e5, 3.0e5, 1.0e6, 1.0e7, 1.0e8] {
            let f = darcy(re, 0.0, model).unwrap();
            assert!(f < prev, "{model:?}: f({re}) = {f} not < {prev}");
            prev = f;
        }
    }
}

#[test]
fn friction_increases_with_relative_roughness() {
    for model in MODELS {
        for re in [1.0e4, 1.0e6] {
            let mut prev = 0.0;
            for rr in [0.0, 1.0e-6, 1.0e-5, 1.0e-4, 1.0e-3, 1.0e-2, 0.05] {
                let f = darcy(re, rr, model).unwrap();
                assert!(f > prev, "{model:?} re={re}: f({rr}) = {f} not > {prev}");
                prev = f;
            }
        }
    }
}

#[test]
fn fully_rough_limit_matches_von_karman() {
    for rr in [1.0e-4, 1.0e-3, 1.0e-2, 0.05] {
        let inv = -2.0 * (rr / 3.7_f64).log10();
        let f_vk = 1.0 / (inv * inv);
        let f = colebrook(1.0e12, rr).unwrap();
        assert!(rel_err(f, f_vk) < 1.0e-4, "rr={rr} f={f} vk={f_vk}");
        // Far from the asymptote the turbulent friction is clearly higher.
        assert!(colebrook(1.0e4, rr).unwrap() > f_vk);
    }
}

#[test]
fn darcy_laminar_branch_is_64_over_re() {
    for model in MODELS {
        assert_eq!(darcy(1000.0, 1.0e-3, model).unwrap(), 64.0 / 1000.0);
        assert_eq!(darcy(2299.0, 0.0, model).unwrap(), 64.0 / 2299.0);
    }
}

#[test]
fn darcy_is_continuous_at_2300() {
    for model in MODELS {
        for rr in [0.0, 1.0e-3] {
            let at = darcy(2300.0, rr, model).unwrap();
            let below = darcy(2300.0 - 1.0e-9, rr, model).unwrap();
            let above = darcy(2300.0 + 1.0e-9, rr, model).unwrap();
            assert!((at - 64.0 / 2300.0).abs() < 1.0e-15);
            assert!(
                (below - at).abs() < 1.0e-12,
                "{model:?} below={below} at={at}"
            );
            assert!(
                (above - at).abs() < 1.0e-12,
                "{model:?} above={above} at={at}"
            );
        }
    }
}

#[test]
fn darcy_is_continuous_at_4000() {
    for model in MODELS {
        for rr in [0.0, 1.0e-3] {
            let at = darcy(4000.0, rr, model).unwrap();
            let below = darcy(4000.0 - 1.0e-9, rr, model).unwrap();
            let above = darcy(4000.0 + 1.0e-9, rr, model).unwrap();
            assert!(
                (below - at).abs() < 1.0e-12,
                "{model:?} below={below} at={at}"
            );
            assert!(
                (above - at).abs() < 1.0e-10,
                "{model:?} above={above} at={at}"
            );
        }
    }
}

#[test]
fn darcy_transition_is_linear_blend() {
    let rr = 1.0e-4;
    let lo = 64.0 / 2300.0;
    let hi = colebrook(4000.0, rr).unwrap();
    let mid = darcy(3150.0, rr, FrictionModel::Colebrook).unwrap();
    assert!((mid - 0.5 * (lo + hi)).abs() < 1.0e-15);
    let q = darcy(2725.0, rr, FrictionModel::Colebrook).unwrap();
    assert!((q - (0.75 * lo + 0.25 * hi)).abs() < 1.0e-15);
}

#[test]
fn darcy_turbulent_branch_dispatches_to_model() {
    let (re, rr) = (2.0e5, 5.0e-4);
    assert_eq!(
        darcy(re, rr, FrictionModel::Colebrook).unwrap(),
        colebrook(re, rr).unwrap()
    );
    assert_eq!(
        darcy(re, rr, FrictionModel::SwameeJain).unwrap(),
        swamee_jain(re, rr).unwrap()
    );
    assert_eq!(
        darcy(re, rr, FrictionModel::Haaland).unwrap(),
        haaland(re, rr).unwrap()
    );
}

#[test]
fn regime_boundaries() {
    assert_eq!(regime(1.0).unwrap(), FlowRegime::Laminar);
    assert_eq!(regime(2299.999).unwrap(), FlowRegime::Laminar);
    assert_eq!(regime(2300.0).unwrap(), FlowRegime::Transitional);
    assert_eq!(regime(3000.0).unwrap(), FlowRegime::Transitional);
    assert_eq!(regime(4000.0).unwrap(), FlowRegime::Transitional);
    assert_eq!(regime(4000.001).unwrap(), FlowRegime::Turbulent);
    assert_eq!(regime(1.0e9).unwrap(), FlowRegime::Turbulent);
}

#[test]
fn head_loss_known_value() {
    // f = 0.02, L = 100 m, D = 0.1 m, v = 2 m/s, g = 9.81 m/s^2.
    let h = head_loss(0.02, 100.0, 0.1, 2.0, 9.81).unwrap();
    let expected = 0.02 * 1000.0 * 4.0 / (2.0 * 9.81);
    assert!(rel_err(h, expected) < 1.0e-14, "h={h}");
}

#[test]
fn head_loss_is_linear_in_length() {
    let h1 = head_loss(0.02, 10.0, 0.05, 1.5, 9.81).unwrap();
    let h3 = head_loss(0.02, 30.0, 0.05, 1.5, 9.81).unwrap();
    assert!(rel_err(h3, 3.0 * h1) < 1.0e-14);
}

#[test]
fn head_loss_is_quadratic_in_velocity() {
    let h1 = head_loss(0.02, 10.0, 0.05, 1.5, 9.81).unwrap();
    let h2 = head_loss(0.02, 10.0, 0.05, 3.0, 9.81).unwrap();
    assert!(rel_err(h2, 4.0 * h1) < 1.0e-14);
}

#[test]
fn head_loss_rejects_invalid_arguments() {
    let good = [0.02, 10.0, 0.05, 1.5, 9.81];
    for i in 0..good.len() {
        for (bad, expected) in [
            (f64::NAN, FrictionError::NonFinite),
            (f64::INFINITY, FrictionError::NonFinite),
            (f64::NEG_INFINITY, FrictionError::NonFinite),
            (0.0, FrictionError::NonPositiveArgument),
            (-1.0, FrictionError::NonPositiveArgument),
        ] {
            let mut a = good;
            a[i] = bad;
            assert_eq!(
                head_loss(a[0], a[1], a[2], a[3], a[4]),
                Err(expected),
                "arg {i} = {bad}"
            );
        }
    }
    // Overflowing result is reported, not returned.
    assert_eq!(
        head_loss(1.0, f64::MAX, 1.0e-300, 1.0, 9.81),
        Err(FrictionError::NonFinite)
    );
}

#[test]
fn non_finite_inputs_are_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(regime(bad), Err(FrictionError::NonFinite));
        assert_eq!(laminar(bad), Err(FrictionError::NonFinite));
        assert_eq!(colebrook(bad, 1.0e-4), Err(FrictionError::NonFinite));
        assert_eq!(colebrook(1.0e5, bad), Err(FrictionError::NonFinite));
        assert_eq!(swamee_jain(bad, 1.0e-4), Err(FrictionError::NonFinite));
        assert_eq!(swamee_jain(1.0e5, bad), Err(FrictionError::NonFinite));
        assert_eq!(haaland(bad, 1.0e-4), Err(FrictionError::NonFinite));
        assert_eq!(haaland(1.0e5, bad), Err(FrictionError::NonFinite));
        for model in MODELS {
            assert_eq!(darcy(bad, 1.0e-4, model), Err(FrictionError::NonFinite));
            assert_eq!(darcy(1.0e5, bad, model), Err(FrictionError::NonFinite));
            assert_eq!(darcy(1000.0, bad, model), Err(FrictionError::NonFinite));
        }
    }
}

#[test]
fn non_positive_reynolds_is_rejected() {
    for bad in [0.0, -0.0, -1.0, -1.0e6] {
        assert_eq!(regime(bad), Err(FrictionError::NonPositiveReynolds));
        assert_eq!(laminar(bad), Err(FrictionError::NonPositiveReynolds));
        assert_eq!(colebrook(bad, 0.0), Err(FrictionError::NonPositiveReynolds));
        assert_eq!(
            swamee_jain(bad, 0.0),
            Err(FrictionError::NonPositiveReynolds)
        );
        assert_eq!(haaland(bad, 0.0), Err(FrictionError::NonPositiveReynolds));
        for model in MODELS {
            assert_eq!(
                darcy(bad, 0.0, model),
                Err(FrictionError::NonPositiveReynolds)
            );
        }
    }
}

#[test]
fn negative_roughness_is_rejected() {
    for bad in [-1.0e-12, -1.0e-3] {
        assert_eq!(colebrook(1.0e5, bad), Err(FrictionError::NegativeRoughness));
        assert_eq!(
            swamee_jain(1.0e5, bad),
            Err(FrictionError::NegativeRoughness)
        );
        assert_eq!(haaland(1.0e5, bad), Err(FrictionError::NegativeRoughness));
        for model in MODELS {
            // Roughness is validated in every regime, including laminar.
            for re in [1000.0, 3000.0, 1.0e5] {
                assert_eq!(darcy(re, bad, model), Err(FrictionError::NegativeRoughness));
            }
        }
    }
}

#[test]
fn excessive_roughness_is_rejected() {
    assert!(colebrook(1.0e5, 0.05).is_ok());
    for bad in [0.050_000_001, 0.1, 1.0] {
        assert_eq!(colebrook(1.0e5, bad), Err(FrictionError::RoughnessTooLarge));
        assert_eq!(
            swamee_jain(1.0e5, bad),
            Err(FrictionError::RoughnessTooLarge)
        );
        assert_eq!(haaland(1.0e5, bad), Err(FrictionError::RoughnessTooLarge));
        for model in MODELS {
            for re in [1000.0, 3000.0, 1.0e5] {
                assert_eq!(darcy(re, bad, model), Err(FrictionError::RoughnessTooLarge));
            }
        }
    }
}

#[test]
fn iteration_limit_reports_no_convergence() {
    assert_eq!(
        colebrook_with_max_iterations(1.0e5, 1.0e-4, 0),
        Err(FrictionError::NoConvergence)
    );
    // The Swamee-Jain seed is not within 1e-12, so a single step cannot converge.
    assert_eq!(
        colebrook_with_max_iterations(1.0e5, 1.0e-4, 1),
        Err(FrictionError::NoConvergence)
    );
    assert_eq!(
        colebrook_with_max_iterations(1.0e5, 1.0e-4, COLEBROOK_MAX_ITER),
        colebrook(1.0e5, 1.0e-4)
    );
}

#[test]
fn colebrook_converges_across_full_domain() {
    for re in [1.0e-3, 1.0, 100.0, 2300.0, 4000.0, 1.0e5, 1.0e9, 1.0e15] {
        for rr in [0.0, 1.0e-8, 1.0e-4, 0.05] {
            let f = colebrook(re, rr).unwrap();
            assert!(f.is_finite() && f > 0.0, "re={re} rr={rr} f={f}");
            let r = colebrook_residual(re, rr, f);
            assert!(r.abs() < 1.0e-10, "re={re} rr={rr} residual={r:e}");
        }
    }
}

#[test]
fn results_are_deterministic() {
    for &re in &GRID_RE {
        for &rr in &GRID_ROUGH {
            for model in MODELS {
                let a = darcy(re, rr, model).unwrap();
                let b = darcy(re, rr, model).unwrap();
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }
}

#[test]
fn error_display_is_descriptive() {
    let all = [
        FrictionError::NonFinite,
        FrictionError::NonPositiveReynolds,
        FrictionError::NegativeRoughness,
        FrictionError::RoughnessTooLarge,
        FrictionError::NoConvergence,
        FrictionError::NonPositiveArgument,
    ];
    let msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    for (i, m) in msgs.iter().enumerate() {
        assert!(!m.is_empty());
        for other in &msgs[i + 1..] {
            assert_ne!(m, other);
        }
    }
}

/// `re` values where `rel_rough / 3.7 + 5.74 / re^0.9 == 1` (Swamee-Jain pole).
const SJ_POLE_SMOOTH: f64 = 6.970_042_656_811_545;
const SJ_POLE_ROUGH: f64 = 7.076_211_997_930_08;

fn ulp_neighbourhood(center: f64, n: i64) -> impl Iterator<Item = f64> {
    (-n..=n).map(move |k| f64::from_bits((center.to_bits() as i64 + k) as u64))
}

#[test]
fn swamee_jain_fails_closed_outside_its_branch() {
    // ε/(3.7 D) + 5.74/Re^0.9 >= 1 makes the implied 1/sqrt(f) non-positive.
    for (rr, pole) in [(0.0, SJ_POLE_SMOOTH), (0.05, SJ_POLE_ROUGH)] {
        for re in [1.0e-12, 1.0e-10, 1.0e-3, 1.0, 5.0, pole * 0.999] {
            assert!(rr / 3.7 + 5.74 / re.powf(0.9) >= 1.0);
            assert_eq!(
                swamee_jain(re, rr),
                Err(FrictionError::NonFinite),
                "re={re} rr={rr}"
            );
        }
        let f = swamee_jain(10.0, rr).unwrap();
        assert!(f.is_finite() && f > 0.0);
    }
}

#[test]
fn colebrook_converges_at_swamee_jain_pole() {
    for (rr, pole) in [(0.0, SJ_POLE_SMOOTH), (0.05, SJ_POLE_ROUGH)] {
        for re in ulp_neighbourhood(pole, 50) {
            let f = colebrook(re, rr).unwrap();
            assert!((1.0..1.3).contains(&f), "re={re} rr={rr} f={f}");
            let r = colebrook_residual(re, rr, f);
            assert!(r.abs() < 1.0e-10, "re={re} rr={rr} residual={r:e}");
        }
    }
    let f = colebrook(SJ_POLE_SMOOTH, 0.0).unwrap();
    assert!(rel_err(f, 1.130_648_5) < 1.0e-6, "f={f}");
}

#[test]
fn colebrook_converges_at_very_low_reynolds() {
    for re in [1.0e-12, 1.0e-10, 1.0e-6] {
        for rr in [0.0, 0.05] {
            let f = colebrook(re, rr).unwrap();
            assert!(f.is_finite() && f > 0.0, "re={re} rr={rr} f={f}");
            let r = colebrook_residual(re, rr, f);
            assert!(r.abs() < 1.0e-10, "re={re} rr={rr} residual={r:e}");
        }
    }
}
