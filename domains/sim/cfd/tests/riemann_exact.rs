//! Exact Euler Riemann solver: Toro chapter 4 benchmarks, Sod tube sampling,
//! jump conditions, symmetry and input validation.

use cfd::riemann_exact::{GasState, RiemannError, RiemannProblem, RiemannSolution, WaveKind};

const GAMMA: f64 = 1.4;

fn solve(left: (f64, f64, f64), right: (f64, f64, f64)) -> RiemannSolution {
    RiemannProblem::new(
        GasState::new(left.0, left.1, left.2),
        GasState::new(right.0, right.1, right.2),
        GAMMA,
    )
    .expect("valid problem")
    .solve()
    .expect("solvable problem")
}

fn assert_rel(actual: f64, expected: f64, rel: f64, what: &str) {
    let err = (actual - expected).abs() / expected.abs().max(1e-300);
    assert!(
        err <= rel,
        "{what}: got {actual}, expected {expected} (rel err {err:e} > {rel:e})"
    );
}

fn assert_abs(actual: f64, expected: f64, tol: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{what}: got {actual}, expected {expected} (abs tol {tol:e})"
    );
}

fn assert_state_close(a: GasState, b: GasState, tol: f64, what: &str) {
    assert_abs(a.rho, b.rho, tol, &format!("{what} rho"));
    assert_abs(a.u, b.u, tol, &format!("{what} u"));
    assert_abs(a.p, b.p, tol, &format!("{what} p"));
}

fn sod() -> RiemannSolution {
    solve((1.0, 0.0, 1.0), (0.125, 0.0, 0.1))
}

fn toro5() -> RiemannSolution {
    solve((5.99924, 19.5975, 460.894), (5.99242, -6.19633, 46.0950))
}

// ---------------------------------------------------------------------------
// Toro Table 4.3 star values (published to 5-6 significant digits).
// ---------------------------------------------------------------------------

#[test]
fn toro_test1_sod_star_state() {
    let sol = sod();
    let s = sol.star();
    assert_rel(s.p_star, 0.30313, 5e-5, "p*");
    assert_rel(s.u_star, 0.92745, 5e-5, "u*");
    assert_rel(s.rho_star_l, 0.42632, 5e-5, "rho*L");
    assert_rel(s.rho_star_r, 0.26557, 5e-5, "rho*R");
    assert_eq!(sol.left_wave(), WaveKind::Rarefaction);
    assert_eq!(sol.right_wave(), WaveKind::Shock);
}

#[test]
fn toro_test2_123_problem_star_state() {
    let sol = solve((1.0, -2.0, 0.4), (1.0, 2.0, 0.4));
    let s = sol.star();
    // Published as 0.00189 (3 significant digits); exact value is 0.0018938.
    assert_abs(s.p_star, 0.00189, 5e-6, "p*");
    assert_abs(s.u_star, 0.0, 1e-12, "u*");
    assert_rel(s.rho_star_l, 0.02185, 5e-4, "rho*L");
    assert_rel(s.rho_star_r, 0.02185, 5e-4, "rho*R");
    assert_eq!(sol.left_wave(), WaveKind::Rarefaction);
    assert_eq!(sol.right_wave(), WaveKind::Rarefaction);
}

#[test]
fn toro_test3_strong_left_blast_star_state() {
    let sol = solve((1.0, 0.0, 1000.0), (1.0, 0.0, 0.01));
    let s = sol.star();
    assert_rel(s.p_star, 460.894, 5e-6, "p*");
    assert_rel(s.u_star, 19.5975, 5e-6, "u*");
    assert_rel(s.rho_star_l, 0.57506, 5e-5, "rho*L");
    assert_rel(s.rho_star_r, 5.99924, 5e-6, "rho*R");
    assert_eq!(sol.left_wave(), WaveKind::Rarefaction);
    assert_eq!(sol.right_wave(), WaveKind::Shock);
}

#[test]
fn toro_test4_strong_right_blast_star_state() {
    let sol = solve((1.0, 0.0, 0.01), (1.0, 0.0, 100.0));
    let s = sol.star();
    assert_rel(s.p_star, 46.0950, 5e-6, "p*");
    assert_rel(s.u_star, -6.19633, 5e-6, "u*");
    assert_rel(s.rho_star_l, 5.99242, 5e-6, "rho*L");
    assert_rel(s.rho_star_r, 0.57511, 5e-5, "rho*R");
    assert_eq!(sol.left_wave(), WaveKind::Shock);
    assert_eq!(sol.right_wave(), WaveKind::Rarefaction);
}

#[test]
fn toro_test5_colliding_shocks_star_state() {
    let sol = toro5();
    let s = sol.star();
    assert_rel(s.p_star, 1691.64, 5e-6, "p*");
    assert_rel(s.u_star, 8.68975, 5e-6, "u*");
    assert_rel(s.rho_star_l, 14.2823, 5e-6, "rho*L");
    assert_rel(s.rho_star_r, 31.0426, 5e-6, "rho*R");
    assert_eq!(sol.left_wave(), WaveKind::Shock);
    assert_eq!(sol.right_wave(), WaveKind::Shock);
}

#[test]
fn star_pressure_satisfies_pressure_function_root() {
    // u* computed from either side must agree: u* = uL - fL(p*) = uR + fR(p*).
    // Equivalently, the sampled star velocity on both sides of the contact match
    // and the solver used a small number of Newton iterations.
    for sol in [sod(), toro5(), solve((1.0, 0.0, 1000.0), (1.0, 0.0, 0.01))] {
        let c = sol.wave_speeds().contact;
        let l = sol.sample(c - 1e-9);
        let r = sol.sample(c + 1e-9);
        assert_abs(l.u, r.u, 1e-10 * (1.0 + l.u.abs()), "u continuity");
        assert!(sol.iterations() <= 100, "iterations {}", sol.iterations());
    }
}

// ---------------------------------------------------------------------------
// Sod shock tube sampled at t = 0.2 with the diaphragm at x0 = 0.5.
// ---------------------------------------------------------------------------

#[test]
fn sod_wave_positions_at_t02() {
    let sol = sod();
    let w = sol.wave_speeds();
    let t = 0.2;
    assert_rel(0.5 + w.left_head * t, 0.263_340, 1e-4, "fan head");
    assert_rel(0.5 + w.left_tail * t, 0.485_946, 1e-4, "fan tail");
    assert_rel(0.5 + w.contact * t, 0.685_491, 1e-4, "contact");
    assert_rel(0.5 + w.right_head * t, 0.850_431, 1e-4, "shock");
    assert_eq!(w.right_head, w.right_tail, "shock has zero width");
}

#[test]
fn sod_density_profile_at_t02() {
    let sol = sod();
    let xs = [0.1, 0.4, 0.6, 0.75, 0.9];
    let prof = sol.sample_profile(0.5, 0.2, &xs).unwrap();
    assert_rel(prof[0].rho, 1.0, 1e-15, "left rho");
    assert_rel(prof[1].rho, 0.602_94, 1e-4, "fan rho at x=0.4");
    assert_rel(prof[2].rho, 0.42632, 5e-5, "star-L rho");
    assert_rel(prof[3].rho, 0.26557, 5e-5, "star-R rho");
    assert_rel(prof[4].rho, 0.125, 1e-15, "right rho");
}

#[test]
fn sod_velocity_profile_at_t02() {
    let sol = sod();
    let xs = [0.1, 0.4, 0.6, 0.75, 0.9];
    let prof = sol.sample_profile(0.5, 0.2, &xs).unwrap();
    assert_abs(prof[0].u, 0.0, 0.0, "left u");
    assert_rel(prof[1].u, 0.569_34, 1e-4, "fan u at x=0.4");
    assert_rel(prof[2].u, 0.92745, 5e-5, "star-L u");
    assert_rel(prof[3].u, 0.92745, 5e-5, "star-R u");
    assert_abs(prof[4].u, 0.0, 0.0, "right u");
}

#[test]
fn sod_pressure_profile_at_t02() {
    let sol = sod();
    let xs = [0.1, 0.4, 0.6, 0.75, 0.9];
    let prof = sol.sample_profile(0.5, 0.2, &xs).unwrap();
    assert_rel(prof[0].p, 1.0, 1e-15, "left p");
    assert_rel(prof[1].p, 0.492_48, 1e-4, "fan p at x=0.4");
    assert_rel(prof[2].p, 0.30313, 5e-5, "star-L p");
    assert_rel(prof[3].p, 0.30313, 5e-5, "star-R p");
    assert_rel(prof[4].p, 0.1, 1e-15, "right p");
}

#[test]
fn sample_profile_matches_pointwise_sampling() {
    let sol = sod();
    let xs: Vec<f64> = (0..=100).map(|i| f64::from(i) / 100.0).collect();
    let prof = sol.sample_profile(0.5, 0.2, &xs).unwrap();
    assert_eq!(prof.len(), xs.len());
    for (x, st) in xs.iter().zip(&prof) {
        assert_eq!(*st, sol.sample((x - 0.5) / 0.2));
    }
    assert!(sol.sample_profile(0.5, 0.2, &[]).unwrap().is_empty());
}

#[test]
fn sod_profile_is_continuous_across_rarefaction_edges() {
    let sol = sod();
    let w = *sol.wave_speeds();
    let eps = 1e-9;
    assert_state_close(
        sol.sample(w.left_head - eps),
        sol.sample(w.left_head + eps),
        1e-8,
        "fan head",
    );
    assert_state_close(
        sol.sample(w.left_tail - eps),
        sol.sample(w.left_tail + eps),
        1e-8,
        "fan tail",
    );
}

// ---------------------------------------------------------------------------
// Physical invariants.
// ---------------------------------------------------------------------------

#[test]
fn symmetric_collision_has_zero_contact_velocity() {
    let sol = solve((1.0, 1.5, 1.0), (1.0, -1.5, 1.0));
    let s = sol.star();
    assert_abs(s.u_star, 0.0, 1e-13, "u*");
    assert_rel(s.rho_star_l, s.rho_star_r, 1e-13, "symmetric densities");
    assert!(s.p_star > 1.0);
    assert_eq!(sol.left_wave(), WaveKind::Shock);
    assert_eq!(sol.right_wave(), WaveKind::Shock);
    let w = sol.wave_speeds();
    assert_abs(w.left_head, -w.right_head, 1e-13, "mirrored shock speeds");
}

#[test]
fn identical_states_produce_no_waves() {
    let st = GasState::new(0.7, 0.3, 2.5);
    let sol = RiemannProblem::new(st, st, GAMMA).unwrap().solve().unwrap();
    let s = sol.star();
    assert_rel(s.p_star, st.p, 1e-12, "p*");
    assert_rel(s.u_star, st.u, 1e-12, "u*");
    assert_rel(s.rho_star_l, st.rho, 1e-12, "rho*L");
    assert_rel(s.rho_star_r, st.rho, 1e-12, "rho*R");
    for i in -50..=50 {
        let xi = f64::from(i) * 0.1;
        assert_state_close(sol.sample(xi), st, 1e-11, &format!("xi={xi}"));
    }
}

/// Checks mass, momentum and energy flux continuity in the shock frame.
fn assert_rankine_hugoniot(a: GasState, b: GasState, s: f64, gamma: f64) {
    let e = |q: GasState| q.p / (gamma - 1.0) + 0.5 * q.rho * q.u * q.u;
    let mass = |q: GasState| q.rho * (q.u - s);
    let mom = |q: GasState| q.rho * q.u * (q.u - s) + q.p;
    let energy = |q: GasState| e(q) * (q.u - s) + q.p * q.u;
    let scale_m = mass(a).abs().max(1.0);
    let scale_p = mom(a).abs().max(1.0);
    let scale_e = energy(a).abs().max(1.0);
    assert_abs(mass(a), mass(b), 1e-9 * scale_m, "mass flux");
    assert_abs(mom(a), mom(b), 1e-9 * scale_p, "momentum flux");
    assert_abs(energy(a), energy(b), 1e-9 * scale_e, "energy flux");
}

#[test]
fn rankine_hugoniot_holds_across_sod_right_shock() {
    let sol = sod();
    let s = sol.wave_speeds().right_head;
    let ahead = sol.sample(s + 1e-9);
    let behind = sol.sample(s - 1e-9);
    assert_eq!(ahead, sol.problem().right);
    assert!(behind.rho > ahead.rho, "shock compresses");
    assert_rankine_hugoniot(behind, ahead, s, GAMMA);
}

#[test]
fn rankine_hugoniot_holds_across_both_colliding_shocks() {
    let sol = toro5();
    let w = *sol.wave_speeds();
    assert_rankine_hugoniot(
        sol.sample(w.left_head - 1e-9),
        sol.sample(w.left_head + 1e-9),
        w.left_head,
        GAMMA,
    );
    assert_rankine_hugoniot(
        sol.sample(w.right_head - 1e-9),
        sol.sample(w.right_head + 1e-9),
        w.right_head,
        GAMMA,
    );
}

#[test]
fn isentropic_invariants_hold_inside_rarefaction_fans() {
    // Test 2 has two fans; check entropy and the outgoing Riemann invariant.
    let sol = solve((1.0, -2.0, 0.4), (1.0, 2.0, 0.4));
    let pr = *sol.problem();
    let w = *sol.wave_speeds();
    let g = GAMMA;
    let entropy = |q: GasState| q.p / q.rho.powf(g);
    let a = |q: GasState| q.sound_speed(g);
    for k in 1..20 {
        let f = f64::from(k) / 20.0;
        let xl = w.left_head + f * (w.left_tail - w.left_head);
        let ql = sol.sample(xl);
        assert_rel(entropy(ql), entropy(pr.left), 1e-11, "left entropy");
        assert_rel(
            ql.u + 2.0 * a(ql) / (g - 1.0),
            pr.left.u + 2.0 * a(pr.left) / (g - 1.0),
            1e-11,
            "left J+",
        );
        // Inside the fan the local C- characteristic speed equals x/t.
        assert_abs(ql.u - a(ql), xl, 1e-11, "left fan characteristic");

        let xr = w.right_tail + f * (w.right_head - w.right_tail);
        let qr = sol.sample(xr);
        assert_rel(entropy(qr), entropy(pr.right), 1e-11, "right entropy");
        assert_rel(
            qr.u - 2.0 * a(qr) / (g - 1.0),
            pr.right.u - 2.0 * a(pr.right) / (g - 1.0),
            1e-11,
            "right J-",
        );
        assert_abs(qr.u + a(qr), xr, 1e-11, "right fan characteristic");
    }
}

#[test]
fn contact_preserves_pressure_and_velocity_but_jumps_density() {
    for sol in [sod(), toro5(), solve((1.0, 0.0, 0.01), (1.0, 0.0, 100.0))] {
        let c = sol.wave_speeds().contact;
        let l = sol.sample(c - 1e-9);
        let r = sol.sample(c + 1e-9);
        assert_rel(l.p, r.p, 1e-12, "contact pressure");
        assert_abs(l.u, r.u, 1e-12 * (1.0 + l.u.abs()), "contact velocity");
        assert!((l.rho - r.rho).abs() > 1e-3, "density jump at contact");
        assert_eq!(l.rho, sol.star().rho_star_l);
        assert_eq!(r.rho, sol.star().rho_star_r);
    }
}

#[test]
fn mirror_symmetry_swapping_sides_and_negating_velocity() {
    let cases = [
        ((1.0, 0.0, 1.0), (0.125, 0.0, 0.1)),
        ((1.0, -2.0, 0.4), (1.0, 2.0, 0.4)),
        ((5.99924, 19.5975, 460.894), (5.99242, -6.19633, 46.0950)),
        ((2.0, 0.4, 3.0), (0.5, -1.2, 0.2)),
    ];
    for (l, r) in cases {
        let a = solve(l, r);
        let b = solve((r.0, -r.1, r.2), (l.0, -l.1, l.2));
        assert_rel(a.star().p_star, b.star().p_star, 1e-12, "mirror p*");
        assert_abs(
            a.star().u_star,
            -b.star().u_star,
            1e-12 * (1.0 + a.star().u_star.abs()),
            "mirror u*",
        );
        assert_rel(
            a.star().rho_star_l,
            b.star().rho_star_r,
            1e-12,
            "mirror rho*",
        );
        assert_eq!(a.left_wave(), b.right_wave());
        assert_eq!(a.right_wave(), b.left_wave());
        for i in -40..=40 {
            let xi = f64::from(i) * 0.37;
            let qa = a.sample(xi);
            let qb = b.sample(-xi);
            assert_abs(qa.rho, qb.rho, 1e-9 * qa.rho.max(1.0), "mirror rho");
            assert_abs(qa.u, -qb.u, 1e-9 * qa.u.abs().max(1.0), "mirror u");
            assert_abs(qa.p, qb.p, 1e-9 * qa.p.max(1.0), "mirror p");
        }
    }
}

#[test]
fn extreme_pressure_ratio_converges_with_positive_star_state() {
    let sol = solve((1.0, 0.0, 1e10), (1.0, 0.0, 1e-10));
    let s = sol.star();
    assert!(s.p_star > 1e-10 && s.p_star < 1e10);
    assert!(s.u_star > 0.0);
    let c = sol.wave_speeds().contact;
    let l = sol.sample(c - 1e-6);
    let r = sol.sample(c + 1e-6);
    assert_rel(l.p, r.p, 1e-10, "contact pressure");
    // Near-vacuum expansion that is still admissible.
    let a = (GAMMA * 1.0f64).sqrt();
    let limit = 2.0 / (GAMMA - 1.0) * 2.0 * a;
    let near = solve((1.0, -0.49 * limit, 1.0), (1.0, 0.49 * limit, 1.0));
    assert!(near.star().p_star > 0.0 && near.star().p_star < 1e-6);
    assert_abs(near.star().u_star, 0.0, 1e-9, "near-vacuum u*");
}

#[test]
fn solution_is_deterministic() {
    let a = toro5();
    let b = toro5();
    assert_eq!(a, b);
    assert_eq!(a.star().p_star.to_bits(), b.star().p_star.to_bits());
    let xs: Vec<f64> = (0..64).map(|i| -0.5 + f64::from(i) / 32.0).collect();
    assert_eq!(
        a.sample_profile(0.0, 0.035, &xs).unwrap(),
        b.sample_profile(0.0, 0.035, &xs).unwrap()
    );
}

#[test]
fn other_gamma_values_satisfy_invariants() {
    for gamma in [1.0001, 5.0 / 3.0, 3.0] {
        let sol = RiemannProblem::new(
            GasState::new(1.0, 0.0, 1.0),
            GasState::new(0.125, 0.0, 0.1),
            gamma,
        )
        .unwrap()
        .solve()
        .unwrap();
        let w = *sol.wave_speeds();
        assert!(w.left_head < w.left_tail && w.left_tail < w.contact);
        assert!(w.contact < w.right_head);
        let s = w.right_head;
        assert_rankine_hugoniot(sol.sample(s - 1e-9), sol.sample(s + 1e-9), s, gamma);
    }
}

// ---------------------------------------------------------------------------
// Vacuum and invalid-input rejection.
// ---------------------------------------------------------------------------

#[test]
fn vacuum_generation_is_detected() {
    let a = (GAMMA * 0.4f64 / 1.0).sqrt();
    let limit = 2.0 / (GAMMA - 1.0) * 2.0 * a;
    for du in [limit, limit * 1.0001, limit * 10.0] {
        let prob = RiemannProblem::new(
            GasState::new(1.0, -0.5 * du, 0.4),
            GasState::new(1.0, 0.5 * du, 0.4),
            GAMMA,
        )
        .unwrap();
        assert_eq!(prob.solve(), Err(RiemannError::VacuumGenerated), "du={du}");
    }
}

#[test]
fn invalid_states_are_rejected() {
    let good = GasState::new(1.0, 0.0, 1.0);
    let cases = [
        (GasState::new(f64::NAN, 0.0, 1.0), RiemannError::NonFinite),
        (
            GasState::new(1.0, f64::INFINITY, 1.0),
            RiemannError::NonFinite,
        ),
        (
            GasState::new(1.0, 0.0, f64::NEG_INFINITY),
            RiemannError::NonFinite,
        ),
        (
            GasState::new(0.0, 0.0, 1.0),
            RiemannError::NonPositiveDensity,
        ),
        (
            GasState::new(-1.0, 0.0, 1.0),
            RiemannError::NonPositiveDensity,
        ),
        (
            GasState::new(1.0, 0.0, 0.0),
            RiemannError::NonPositivePressure,
        ),
        (
            GasState::new(1.0, 0.0, -0.1),
            RiemannError::NonPositivePressure,
        ),
    ];
    for (bad, err) in cases {
        assert_eq!(
            RiemannProblem::new(bad, good, GAMMA),
            Err(err),
            "{bad:?} left"
        );
        assert_eq!(
            RiemannProblem::new(good, bad, GAMMA),
            Err(err),
            "{bad:?} right"
        );
        // A hand-built problem is still validated in solve().
        let raw = RiemannProblem {
            left: good,
            right: bad,
            gamma: GAMMA,
        };
        assert_eq!(raw.solve(), Err(err));
    }
}

#[test]
fn invalid_gamma_is_rejected() {
    let st = GasState::new(1.0, 0.0, 1.0);
    for g in [1.0, 0.5, 0.0, -1.4] {
        assert_eq!(
            RiemannProblem::new(st, st, g),
            Err(RiemannError::InvalidGamma)
        );
    }
    for g in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(RiemannProblem::new(st, st, g), Err(RiemannError::NonFinite));
    }
}

#[test]
fn invalid_sampling_inputs_are_rejected() {
    let sol = sod();
    assert_eq!(sol.try_sample(f64::NAN), Err(RiemannError::NonFinite));
    assert_eq!(sol.try_sample(f64::INFINITY), Err(RiemannError::NonFinite));
    assert_eq!(sol.try_sample(0.3), Ok(sol.sample(0.3)));
    let xs = [0.1, 0.5];
    assert_eq!(
        sol.sample_profile(0.5, 0.0, &xs),
        Err(RiemannError::NonPositiveTime)
    );
    assert_eq!(
        sol.sample_profile(0.5, -0.2, &xs),
        Err(RiemannError::NonPositiveTime)
    );
    assert_eq!(
        sol.sample_profile(0.5, f64::NAN, &xs),
        Err(RiemannError::NonFinite)
    );
    assert_eq!(
        sol.sample_profile(f64::INFINITY, 0.2, &xs),
        Err(RiemannError::NonFinite)
    );
    assert_eq!(
        sol.sample_profile(0.5, 0.2, &[0.1, f64::NAN]),
        Err(RiemannError::NonFinite)
    );
    // Plain sample never panics on NaN and stays finite.
    let q = sol.sample(f64::NAN);
    assert!(q.rho.is_finite() && q.u.is_finite() && q.p.is_finite());
    // Far-field samples return the initial states exactly.
    assert_eq!(sol.sample(-1e300), sol.problem().left);
    assert_eq!(sol.sample(1e300), sol.problem().right);
}

#[test]
fn errors_have_display_messages() {
    let all = [
        RiemannError::NonFinite,
        RiemannError::NonPositiveDensity,
        RiemannError::NonPositivePressure,
        RiemannError::InvalidGamma,
        RiemannError::VacuumGenerated,
        RiemannError::NoConvergence,
        RiemannError::NonPositiveTime,
    ];
    let mut msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    assert!(msgs.iter().all(|m| !m.is_empty()));
    msgs.sort();
    msgs.dedup();
    assert_eq!(msgs.len(), all.len(), "messages are distinct");
}

// ---------------------------------------------------------------------------
// HR-G2402 regressions: overflow-safe Newton convergence near f64::MAX.
// ---------------------------------------------------------------------------

/// Symmetric collision `(rho, +-u, p)`: both waves are shocks and the exact
/// root satisfies `f_K(p*) = u` with Toro's shock branch. Evaluated here in an
/// overflow-safe order so the check is valid for `p*` close to `f64::MAX`.
fn assert_symmetric_collision_root(rho: f64, u: f64, p: f64) {
    let sol = solve((rho, u, p), (rho, -u, p));
    let s = sol.star();
    assert!(s.p_star.is_finite() && s.p_star > p, "p* {:e}", s.p_star);
    assert_eq!(sol.left_wave(), WaveKind::Shock);
    assert_eq!(sol.right_wave(), WaveKind::Shock);
    let a = 2.0 / ((GAMMA + 1.0) * rho);
    let b = (GAMMA - 1.0) / (GAMMA + 1.0) * p;
    let f = (s.p_star - p) * (a / (s.p_star + b)).sqrt();
    assert_rel(f, u, 1e-10, "f_K(p*) = u residual");
    assert_abs(s.u_star, 0.0, 1e-10 * u, "symmetric u*");
}

#[test]
fn newton_does_not_falsely_converge_when_iterate_sum_overflows() {
    // Each case previously returned p* with a 3-17% residual because
    // `p_new + p` overflowed and the relative change evaluated to 0.
    assert_symmetric_collision_root(1.0, 1e154, 1e307);
    assert_symmetric_collision_root(1.0, 0.9e154, 1e307);
    assert_symmetric_collision_root(1.0, 1.0e154, 1.0);
}

// ---------------------------------------------------------------------------
// HR-G2402-R2 regressions: shock-branch `p + b` overflow in `f_K(p)`.
// ---------------------------------------------------------------------------

/// Toro's `f_K(p)` evaluated with `p` factored out of `p + b`, so it stays
/// finite for `p` close to `f64::MAX`.
fn overflow_safe_f(p: f64, k: GasState, gamma: f64) -> f64 {
    if p <= k.p {
        let a_k = k.sound_speed(gamma);
        2.0 * a_k / (gamma - 1.0) * ((p / k.p).powf((gamma - 1.0) / (2.0 * gamma)) - 1.0)
    } else {
        let a = 2.0 / ((gamma + 1.0) * k.rho);
        let b_over_p = (gamma - 1.0) / (gamma + 1.0) * k.p / p;
        (p - k.p) * (a / (1.0 + b_over_p)).sqrt() / p.sqrt()
    }
}

fn assert_near_max_root(
    gamma: f64,
    left: (f64, f64, f64),
    right: (f64, f64, f64),
    p_ref: f64,
    u_ref: f64,
) {
    let l = GasState::new(left.0, left.1, left.2);
    let r = GasState::new(right.0, right.1, right.2);
    let sol = RiemannProblem::new(l, r, gamma)
        .expect("valid problem")
        .solve()
        .expect("solvable problem");
    let s = sol.star();
    assert!(s.p_star.is_finite(), "p* {:e}", s.p_star);
    assert_rel(s.p_star, p_ref, 1e-5, "p* near f64::MAX");
    assert_rel(s.u_star, u_ref, 1e-3, "u* near f64::MAX");
    let du = r.u - l.u;
    let residual = overflow_safe_f(s.p_star, l, gamma) + overflow_safe_f(s.p_star, r, gamma) + du;
    assert!(
        residual.abs() <= 1e-12 * du.abs(),
        "f_L + f_R + du residual {residual:e} vs du {du:e}"
    );
    let u_check = 0.5 * (l.u + r.u)
        + 0.5 * (overflow_safe_f(s.p_star, r, gamma) - overflow_safe_f(s.p_star, l, gamma));
    assert_rel(s.u_star, u_check, 1e-10, "u* consistent with f_K(p*)");
}

#[test]
fn shock_branch_does_not_collapse_when_p_plus_b_overflows_gamma_1_4() {
    // Previously returned Ok with p* = 1.7328e308 (+36%) and u* = -4.8e138.
    assert_near_max_root(
        1.4,
        (1.0, 0.0, 1.2e308),
        (10.0, -3.8e153, 1e10),
        1.27229e308,
        -5.439e152,
    );
}

#[test]
fn shock_branch_does_not_collapse_when_p_plus_b_overflows_gamma_5_3() {
    // Previously returned Ok with p* = 1.7500e308 (+51%) and u* = +1.9e138.
    assert_near_max_root(
        5.0 / 3.0,
        (1.0, 0.0, 1.067829642e308),
        (10.0, -3.622844186547354e153, 1e10),
        1.16061e308,
        -6.725e152,
    );
}
