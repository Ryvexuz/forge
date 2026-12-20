//! Integration tests for `block_sim::ziegler_nichols`.

use std::error::Error;

use block_sim::ziegler_nichols::{
    ControllerKind, PidGains, TuningError, cohen_coon, zn_step, zn_ultimate,
};

const TOL: f64 = 1e-12;

fn assert_approx(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected:?}, got {actual:?} (diff = {:e}, tol = {:e})",
        (actual - expected).abs(),
        tol
    );
}

#[test]
fn zn_ultimate_p_exact_ku10_tu2() {
    let g = zn_ultimate(10.0, 2.0, ControllerKind::P).unwrap();
    assert_eq!(g.kp, 5.0);
    assert!(g.ti.is_infinite() && g.ti.is_sign_positive());
    assert_eq!(g.td, 0.0);
    assert_eq!(g.ki(), 0.0);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn zn_ultimate_pi_exact_ku10_tu2() {
    let g = zn_ultimate(10.0, 2.0, ControllerKind::Pi).unwrap();
    assert_eq!(g.kp, 4.5);
    assert_eq!(g.ti, 2.0 / 1.2);
    assert_approx(g.ti, 5.0 / 3.0, TOL);
    assert_eq!(g.td, 0.0);
    assert_approx(g.ki(), 2.7, TOL);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn zn_ultimate_pid_exact_ku10_tu2() {
    let g = zn_ultimate(10.0, 2.0, ControllerKind::Pid).unwrap();
    assert_eq!(g.kp, 6.0);
    assert_eq!(g.ti, 1.0);
    assert_eq!(g.td, 0.25);
    assert_eq!(g.ki(), 6.0);
    assert_eq!(g.kd(), 1.5);
}

#[test]
fn zn_step_p_exact_k2_l1_t5() {
    let g = zn_step(2.0, 1.0, 5.0, ControllerKind::P).unwrap();
    assert_eq!(g.kp, 2.5);
    assert!(g.ti.is_infinite() && g.ti.is_sign_positive());
    assert_eq!(g.td, 0.0);
    assert_eq!(g.ki(), 0.0);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn zn_step_pi_exact_k2_l1_t5() {
    let g = zn_step(2.0, 1.0, 5.0, ControllerKind::Pi).unwrap();
    assert_eq!(g.kp, 2.25);
    assert_eq!(g.ti, 1.0 / 0.3);
    assert_approx(g.ti, 10.0 / 3.0, TOL);
    assert_eq!(g.td, 0.0);
    assert_approx(g.ki(), 0.675, TOL);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn zn_step_pid_exact_k2_l1_t5() {
    let g = zn_step(2.0, 1.0, 5.0, ControllerKind::Pid).unwrap();
    assert_eq!(g.kp, 3.0);
    assert_eq!(g.ti, 2.0);
    assert_eq!(g.td, 0.5);
    assert_eq!(g.ki(), 1.5);
    assert_eq!(g.kd(), 1.5);
}

#[test]
fn cohen_coon_p_hand_computed_k1_l1_t4() {
    // r = 1/4 = 0.25, T/(K*L) = 4
    // kp = 4 * (1 + 0.25/3) = 13/3
    let g = cohen_coon(1.0, 1.0, 4.0, ControllerKind::P).unwrap();
    assert_approx(g.kp, 13.0 / 3.0, TOL);
    assert!(g.ti.is_infinite() && g.ti.is_sign_positive());
    assert_eq!(g.td, 0.0);
    assert_eq!(g.ki(), 0.0);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn cohen_coon_pi_hand_computed_k1_l1_t4() {
    // r = 0.25, T/(K*L) = 4
    // kp = 4 * (0.9 + 0.25/12) = 221/60
    // ti = 1 * (30 + 0.75) / (9 + 5) = 30.75 / 14 = 123/56
    let g = cohen_coon(1.0, 1.0, 4.0, ControllerKind::Pi).unwrap();
    assert_approx(g.kp, 221.0 / 60.0, TOL);
    assert_approx(g.ti, 123.0 / 56.0, TOL);
    assert_eq!(g.td, 0.0);
    assert_approx(g.ki(), 3094.0 / 1845.0, TOL);
    assert_eq!(g.kd(), 0.0);
}

#[test]
fn cohen_coon_pid_hand_computed_k1_l1_t4() {
    // r = 0.25, T/(K*L) = 4
    // kp = 4 * (4/3 + 0.25/4) = 67/12
    // ti = 1 * (32 + 1.5) / (13 + 2) = 33.5 / 15 = 67/30
    // td = 1 * 4 / (11 + 0.5) = 8/23
    // ki = (67/12) / (67/30) = 2.5
    // kd = (67/12) * (8/23) = 134/69
    let g = cohen_coon(1.0, 1.0, 4.0, ControllerKind::Pid).unwrap();
    assert_approx(g.kp, 67.0 / 12.0, TOL);
    assert_approx(g.ti, 67.0 / 30.0, TOL);
    assert_approx(g.td, 8.0 / 23.0, TOL);
    assert_approx(g.ki(), 2.5, TOL);
    assert_approx(g.kd(), 134.0 / 69.0, TOL);
}

#[test]
fn ki_and_kd_derivations() {
    let g = PidGains {
        kp: 8.0,
        ti: 4.0,
        td: 0.5,
    };
    assert_eq!(g.ki(), 2.0);
    assert_eq!(g.kd(), 4.0);

    for g in [
        zn_ultimate(7.5, 3.2, ControllerKind::Pid).unwrap(),
        zn_step(1.8, 0.6, 4.2, ControllerKind::Pid).unwrap(),
        cohen_coon(1.8, 0.6, 4.2, ControllerKind::Pid).unwrap(),
    ] {
        assert_approx(g.ki(), g.kp / g.ti, TOL);
        assert_approx(g.kd(), g.kp * g.td, TOL);
    }
}

#[test]
fn p_controller_has_infinite_ti_and_zero_ki() {
    for g in [
        zn_ultimate(4.0, 1.5, ControllerKind::P).unwrap(),
        zn_step(1.5, 0.8, 3.2, ControllerKind::P).unwrap(),
        cohen_coon(1.5, 0.8, 3.2, ControllerKind::P).unwrap(),
    ] {
        assert!(g.ti.is_infinite() && g.ti.is_sign_positive());
        assert_eq!(g.ki(), 0.0);
        assert_eq!(g.td, 0.0);
        assert_eq!(g.kd(), 0.0);
    }

    let manual_pos_inf = PidGains {
        kp: 3.0,
        ti: f64::INFINITY,
        td: 0.0,
    };
    assert_eq!(manual_pos_inf.ki(), 0.0);

    let manual_neg_inf = PidGains {
        kp: 3.0,
        ti: f64::NEG_INFINITY,
        td: 0.0,
    };
    assert_eq!(manual_neg_inf.ki(), 0.0);
}

#[test]
fn pi_controller_has_zero_td_and_kd() {
    for g in [
        zn_ultimate(4.0, 1.5, ControllerKind::Pi).unwrap(),
        zn_step(1.5, 0.8, 3.2, ControllerKind::Pi).unwrap(),
        cohen_coon(1.5, 0.8, 3.2, ControllerKind::Pi).unwrap(),
    ] {
        assert!(g.ti.is_finite() && g.ti > 0.0);
        assert_eq!(g.td, 0.0);
        assert_eq!(g.kd(), 0.0);
    }
}

#[test]
fn zn_ultimate_kp_scales_linearly_with_ku() {
    let scale = 3.7;
    for kind in [ControllerKind::P, ControllerKind::Pi, ControllerKind::Pid] {
        let base = zn_ultimate(2.5, 4.0, kind).unwrap();
        let scaled = zn_ultimate(2.5 * scale, 4.0, kind).unwrap();
        assert_approx(scaled.kp, base.kp * scale, TOL);
        assert_eq!(scaled.ti, base.ti);
        assert_eq!(scaled.td, base.td);
    }
}

#[test]
fn zn_ultimate_ti_and_td_scale_linearly_with_tu() {
    let scale = 2.4;
    let base_pi = zn_ultimate(5.0, 1.5, ControllerKind::Pi).unwrap();
    let scaled_pi = zn_ultimate(5.0, 1.5 * scale, ControllerKind::Pi).unwrap();
    assert_eq!(scaled_pi.kp, base_pi.kp);
    assert_approx(scaled_pi.ti, base_pi.ti * scale, TOL);

    let base_pid = zn_ultimate(5.0, 1.5, ControllerKind::Pid).unwrap();
    let scaled_pid = zn_ultimate(5.0, 1.5 * scale, ControllerKind::Pid).unwrap();
    assert_eq!(scaled_pid.kp, base_pid.kp);
    assert_approx(scaled_pid.ti, base_pid.ti * scale, TOL);
    assert_approx(scaled_pid.td, base_pid.td * scale, TOL);
}

#[test]
fn step_rules_kp_inversely_proportional_to_k() {
    let factor = 4.0;
    for kind in [ControllerKind::P, ControllerKind::Pi, ControllerKind::Pid] {
        let zn1 = zn_step(1.5, 0.7, 3.5, kind).unwrap();
        let zn2 = zn_step(1.5 * factor, 0.7, 3.5, kind).unwrap();
        assert_approx(zn2.kp, zn1.kp / factor, TOL);
        assert_eq!(zn2.ti, zn1.ti);
        assert_eq!(zn2.td, zn1.td);

        let cc1 = cohen_coon(1.5, 0.7, 3.5, kind).unwrap();
        let cc2 = cohen_coon(1.5 * factor, 0.7, 3.5, kind).unwrap();
        assert_approx(cc2.kp, cc1.kp / factor, TOL);
        assert_eq!(cc2.ti, cc1.ti);
        assert_eq!(cc2.td, cc1.td);
    }
}

#[test]
fn ti_proportional_to_l() {
    let scale = 3.5;

    // For ZN step rules, ti and td scale linearly with L independently of T.
    for kind in [ControllerKind::Pi, ControllerKind::Pid] {
        let base = zn_step(2.0, 0.8, 6.0, kind).unwrap();
        let scaled = zn_step(2.0, 0.8 * scale, 6.0, kind).unwrap();
        assert_approx(scaled.ti, base.ti * scale, TOL);
        assert_approx(scaled.td, base.td * scale, TOL);
    }

    // For Cohen-Coon, holding r = L/T constant makes ti and td scale linearly with L
    // while kp remains invariant.
    for kind in [ControllerKind::Pi, ControllerKind::Pid] {
        let base = cohen_coon(2.0, 0.8, 4.0, kind).unwrap();
        let scaled = cohen_coon(2.0, 0.8 * scale, 4.0 * scale, kind).unwrap();
        assert_approx(scaled.kp, base.kp, TOL);
        assert_approx(scaled.ti, base.ti * scale, TOL);
        assert_approx(scaled.td, base.td * scale, TOL);
    }
}

#[test]
fn nan_rejected_for_every_argument() {
    for kind in [ControllerKind::P, ControllerKind::Pi, ControllerKind::Pid] {
        assert_eq!(
            zn_ultimate(f64::NAN, 2.0, kind),
            Err(TuningError::NonFinite("ku"))
        );
        assert_eq!(
            zn_ultimate(10.0, f64::NAN, kind),
            Err(TuningError::NonFinite("tu"))
        );

        assert_eq!(
            zn_step(f64::NAN, 1.0, 5.0, kind),
            Err(TuningError::NonFinite("k"))
        );
        assert_eq!(
            zn_step(2.0, f64::NAN, 5.0, kind),
            Err(TuningError::NonFinite("l"))
        );
        assert_eq!(
            zn_step(2.0, 1.0, f64::NAN, kind),
            Err(TuningError::NonFinite("t"))
        );

        assert_eq!(
            cohen_coon(f64::NAN, 1.0, 4.0, kind),
            Err(TuningError::NonFinite("k"))
        );
        assert_eq!(
            cohen_coon(1.0, f64::NAN, 4.0, kind),
            Err(TuningError::NonFinite("l"))
        );
        assert_eq!(
            cohen_coon(1.0, 1.0, f64::NAN, kind),
            Err(TuningError::NonFinite("t"))
        );
    }
}

#[test]
fn infinity_rejected_for_every_argument() {
    for inf in [f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            zn_ultimate(inf, 2.0, ControllerKind::Pid),
            Err(TuningError::NonFinite("ku"))
        );
        assert_eq!(
            zn_ultimate(10.0, inf, ControllerKind::Pid),
            Err(TuningError::NonFinite("tu"))
        );

        assert_eq!(
            zn_step(inf, 1.0, 5.0, ControllerKind::Pid),
            Err(TuningError::NonFinite("k"))
        );
        assert_eq!(
            zn_step(2.0, inf, 5.0, ControllerKind::Pid),
            Err(TuningError::NonFinite("l"))
        );
        assert_eq!(
            zn_step(2.0, 1.0, inf, ControllerKind::Pid),
            Err(TuningError::NonFinite("t"))
        );

        assert_eq!(
            cohen_coon(inf, 1.0, 4.0, ControllerKind::Pid),
            Err(TuningError::NonFinite("k"))
        );
        assert_eq!(
            cohen_coon(1.0, inf, 4.0, ControllerKind::Pid),
            Err(TuningError::NonFinite("l"))
        );
        assert_eq!(
            cohen_coon(1.0, 1.0, inf, ControllerKind::Pid),
            Err(TuningError::NonFinite("t"))
        );
    }
}

#[test]
fn zero_rejected_for_every_argument() {
    for zero in [0.0, -0.0] {
        assert_eq!(
            zn_ultimate(zero, 2.0, ControllerKind::Pi),
            Err(TuningError::NonPositive("ku"))
        );
        assert_eq!(
            zn_ultimate(10.0, zero, ControllerKind::Pi),
            Err(TuningError::NonPositive("tu"))
        );

        assert_eq!(
            zn_step(zero, 1.0, 5.0, ControllerKind::Pi),
            Err(TuningError::NonPositive("k"))
        );
        assert_eq!(
            zn_step(2.0, zero, 5.0, ControllerKind::Pi),
            Err(TuningError::NonPositive("l"))
        );
        assert_eq!(
            zn_step(2.0, 1.0, zero, ControllerKind::Pi),
            Err(TuningError::NonPositive("t"))
        );

        assert_eq!(
            cohen_coon(zero, 1.0, 4.0, ControllerKind::Pi),
            Err(TuningError::NonPositive("k"))
        );
        assert_eq!(
            cohen_coon(1.0, zero, 4.0, ControllerKind::Pi),
            Err(TuningError::NonPositive("l"))
        );
        assert_eq!(
            cohen_coon(1.0, 1.0, zero, ControllerKind::Pi),
            Err(TuningError::NonPositive("t"))
        );
    }
}

#[test]
fn negative_rejected_for_every_argument() {
    assert_eq!(
        zn_ultimate(-10.0, 2.0, ControllerKind::P),
        Err(TuningError::NonPositive("ku"))
    );
    assert_eq!(
        zn_ultimate(10.0, -2.0, ControllerKind::P),
        Err(TuningError::NonPositive("tu"))
    );

    assert_eq!(
        zn_step(-2.0, 1.0, 5.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("k"))
    );
    assert_eq!(
        zn_step(2.0, -1.0, 5.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("l"))
    );
    assert_eq!(
        zn_step(2.0, 1.0, -5.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("t"))
    );

    assert_eq!(
        cohen_coon(-1.0, 1.0, 4.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("k"))
    );
    assert_eq!(
        cohen_coon(1.0, -1.0, 4.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("l"))
    );
    assert_eq!(
        cohen_coon(1.0, 1.0, -4.0, ControllerKind::Pid),
        Err(TuningError::NonPositive("t"))
    );
}

#[test]
fn deterministic_repeated_calls() {
    for kind in [ControllerKind::P, ControllerKind::Pi, ControllerKind::Pid] {
        let u0 = zn_ultimate(12.34, 5.67, kind).unwrap();
        let s0 = zn_step(2.34, 0.89, 7.65, kind).unwrap();
        let c0 = cohen_coon(2.34, 0.89, 7.65, kind).unwrap();
        for _ in 0..32 {
            let u = zn_ultimate(12.34, 5.67, kind).unwrap();
            let s = zn_step(2.34, 0.89, 7.65, kind).unwrap();
            let c = cohen_coon(2.34, 0.89, 7.65, kind).unwrap();
            assert_eq!(u.kp.to_bits(), u0.kp.to_bits());
            assert_eq!(u.ti.to_bits(), u0.ti.to_bits());
            assert_eq!(u.td.to_bits(), u0.td.to_bits());
            assert_eq!(s.kp.to_bits(), s0.kp.to_bits());
            assert_eq!(s.ti.to_bits(), s0.ti.to_bits());
            assert_eq!(s.td.to_bits(), s0.td.to_bits());
            assert_eq!(c.kp.to_bits(), c0.kp.to_bits());
            assert_eq!(c.ti.to_bits(), c0.ti.to_bits());
            assert_eq!(c.td.to_bits(), c0.td.to_bits());
        }
    }
}

fn assert_clone<T: Clone>(value: &T) -> T {
    value.clone()
}

#[test]
fn pid_gains_equality_debug_and_clone() {
    let a = zn_ultimate(10.0, 2.0, ControllerKind::Pid).unwrap();
    let b = assert_clone(&a);
    let c = zn_ultimate(10.0, 2.0, ControllerKind::Pi).unwrap();

    assert_eq!(a, b);
    assert_ne!(a, c);

    let dbg = format!("{a:?}");
    assert!(dbg.contains("PidGains"));
    assert!(dbg.contains("kp"));
    assert!(dbg.contains("ti"));
    assert!(dbg.contains("td"));
}

#[test]
fn tuning_error_display_debug_and_error_trait() {
    let e1 = TuningError::NonFinite("ku");
    let e2 = TuningError::NonPositive("k");

    assert_eq!(e1, assert_clone(&e1));
    assert_ne!(e1, e2);
    assert!(e1.to_string().contains("ku"));
    assert!(e1.to_string().contains("finite"));
    assert!(e2.to_string().contains("k"));
    assert!(e2.to_string().contains("positive"));
    assert!(format!("{e1:?}").contains("NonFinite"));

    let err_obj: &dyn Error = &e1;
    assert!(err_obj.source().is_none());
}

#[test]
fn cohen_coon_converges_to_zn_step_as_dead_time_ratio_vanishes() {
    // As r = L / T -> 0, Cohen-Coon P and PI formulas approach ZN step rules:
    //   P:  kp -> T/(K*L)
    //   PI: kp -> 0.9*T/(K*L), ti -> 30/9 * L = L / 0.3
    let k = 1.5;
    let l = 1e-6;
    let t = 10.0;

    let cc_p = cohen_coon(k, l, t, ControllerKind::P).unwrap();
    let zn_p = zn_step(k, l, t, ControllerKind::P).unwrap();
    assert!(((cc_p.kp - zn_p.kp) / zn_p.kp).abs() < 1e-6);

    let cc_pi = cohen_coon(k, l, t, ControllerKind::Pi).unwrap();
    let zn_pi = zn_step(k, l, t, ControllerKind::Pi).unwrap();
    assert!(((cc_pi.kp - zn_pi.kp) / zn_pi.kp).abs() < 1e-6);
    assert!(((cc_pi.ti - zn_pi.ti) / zn_pi.ti).abs() < 1e-5);
}

#[test]
fn overflow_inputs_fail_closed() {
    assert_eq!(
        zn_step(1e-300, 1e-300, 1e300, ControllerKind::Pid),
        Err(TuningError::NonFinite("kp"))
    );
    assert_eq!(
        cohen_coon(1.0, 1e300, 1e-300, ControllerKind::Pid),
        Err(TuningError::NonFinite("l/t"))
    );
    assert_eq!(
        zn_step(1.0, f64::MAX, 1.0, ControllerKind::Pid),
        Err(TuningError::NonFinite("ti"))
    );
}
