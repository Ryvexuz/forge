use std::f64::consts::{FRAC_PI_4, PI};

use multiphysics::fin_efficiency::{
    Fin, FinError, TipCondition, effectiveness, efficiency, heat_rate, m, temperature_profile,
};

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let scale = expected.abs().max(1.0e-15);
    let rel_err = (actual - expected).abs() / scale;
    assert!(
        rel_err <= rel_tol,
        "{label}: actual={actual:.15e}, expected={expected:.15e}, rel_err={rel_err:.3e} > {rel_tol:.3e}"
    );
}

#[test]
fn rectangular_constructor_area_and_perimeter() {
    let k = 205.0;
    let h = 45.0;
    let length = 0.06;
    let thickness = 0.004;
    let width = 0.12;

    let fin = Fin::rectangular(k, h, length, thickness, width).expect("valid rectangular fin");
    assert_eq!(fin.conductivity, k);
    assert_eq!(fin.h, h);
    assert_eq!(fin.length, length);
    assert_rel_close(fin.area, thickness * width, 1.0e-14, "rectangular area");
    assert_rel_close(
        fin.perimeter,
        2.0 * (thickness + width),
        1.0e-14,
        "rectangular perimeter",
    );
}

#[test]
fn pin_constructor_area_and_perimeter() {
    let k = 240.0;
    let h = 100.0;
    let length = 0.05;
    let diameter = 0.005;

    let fin = Fin::pin(k, h, length, diameter).expect("valid pin fin");
    assert_eq!(fin.conductivity, k);
    assert_eq!(fin.h, h);
    assert_eq!(fin.length, length);
    assert_rel_close(
        fin.area,
        FRAC_PI_4 * diameter * diameter,
        1.0e-14,
        "pin area",
    );
    assert_rel_close(fin.perimeter, PI * diameter, 1.0e-14, "pin perimeter");
}

#[test]
fn m_formula_matches_definition() {
    let rect = Fin::rectangular(180.0, 60.0, 0.08, 0.003, 0.1).unwrap();
    let expected_rect_m = ((rect.h * rect.perimeter) / (rect.conductivity * rect.area)).sqrt();
    assert_rel_close(m(&rect), expected_rect_m, 1.0e-14, "rect m");

    // For a circular pin fin, P / A = 4 / D, so m = sqrt(4 * h / (k * D)).
    let d = 0.008;
    let pin = Fin::pin(390.0, 80.0, 0.1, d).unwrap();
    let expected_pin_m = (4.0 * 80.0 / (390.0 * d)).sqrt();
    assert_rel_close(m(&pin), expected_pin_m, 1.0e-14, "pin m");
}

#[test]
fn aluminium_pin_fin_textbook_values() {
    // Incropera-style aluminum pin fin:
    // k = 240 W/(m*K), h = 100 W/(m^2*K), D = 5 mm, L = 50 mm, theta_b = 75 K.
    let fin = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();
    let theta_b = 75.0;

    assert_rel_close(m(&fin), 18.257418583505537, 1.0e-6, "m");
    assert_rel_close(
        heat_rate(&fin, TipCondition::Infinite, theta_b).unwrap(),
        6.452704360738662,
        1.0e-6,
        "q_infinite",
    );
    assert_rel_close(
        heat_rate(&fin, TipCondition::Adiabatic, theta_b).unwrap(),
        4.662126381626956,
        1.0e-6,
        "q_adiabatic",
    );
    assert_rel_close(
        heat_rate(&fin, TipCondition::Convective, theta_b).unwrap(),
        4.731373398744944,
        1.0e-6,
        "q_convective",
    );
    assert_rel_close(
        efficiency(&fin, TipCondition::Adiabatic).unwrap(),
        0.791467156218733,
        1.0e-6,
        "eta_adiabatic",
    );
    assert_rel_close(
        efficiency(&fin, TipCondition::Convective).unwrap(),
        0.783632092642611,
        1.0e-6,
        "eta_convective",
    );
    assert_rel_close(
        effectiveness(&fin, TipCondition::Adiabatic).unwrap(),
        31.658686248749316,
        1.0e-6,
        "eps_adiabatic",
    );
    assert_rel_close(
        temperature_profile(&fin, TipCondition::Adiabatic, theta_b, fin.length).unwrap(),
        51.852242325565946,
        1.0e-6,
        "theta_L_adiabatic",
    );
    assert_rel_close(
        temperature_profile(&fin, TipCondition::Convective, theta_b, fin.length).unwrap(),
        51.01112503254457,
        1.0e-6,
        "theta_L_convective",
    );
    assert_rel_close(
        temperature_profile(&fin, TipCondition::Infinite, theta_b, fin.length).unwrap(),
        30.102769706868745,
        1.0e-6,
        "theta_L_infinite",
    );
}

#[test]
fn adiabatic_efficiency_equals_tanh_ml_over_ml() {
    for &length in &[0.002, 0.02, 0.08, 0.4] {
        let fin = Fin::rectangular(200.0, 50.0, length, 0.004, 0.05).unwrap();
        let ml = m(&fin) * fin.length;
        let eta = efficiency(&fin, TipCondition::Adiabatic).unwrap();
        let expected = ml.tanh() / ml;
        assert!(eta > 0.0 && eta <= 1.0, "eta={eta} out of (0, 1]");
        assert_rel_close(eta, expected, 1.0e-13, "tanh(mL)/(mL)");

        let theta_b = 42.0;
        let q = heat_rate(&fin, TipCondition::Adiabatic, theta_b).unwrap();
        let eta_from_q = q / (fin.h * fin.perimeter * fin.length * theta_b);
        assert_rel_close(eta, eta_from_q, 1.0e-13, "eta vs q/(h*P*L*theta_b)");
    }
}

#[test]
fn convective_efficiency_matches_area_definition() {
    for &length in &[0.002, 0.03, 0.1, 0.5] {
        let fin = Fin::pin(150.0, 75.0, length, 0.006).unwrap();
        let eta = efficiency(&fin, TipCondition::Convective).unwrap();
        assert!(
            eta > 0.0 && eta <= 1.0,
            "convective eta={eta} out of (0, 1]"
        );

        let theta_b = 60.0;
        let q = heat_rate(&fin, TipCondition::Convective, theta_b).unwrap();
        let a_fin = fin.perimeter * fin.length + fin.area;
        let eta_from_q = q / (fin.h * a_fin * theta_b);
        assert_rel_close(
            eta,
            eta_from_q,
            1.0e-13,
            "convective eta vs q/(h*A_fin*theta_b)",
        );
    }
}

#[test]
fn efficiency_limit_approaches_one_for_tiny_length() {
    for &length in &[1.0e-6, 1.0e-9, 1.0e-12] {
        let fin = Fin::pin(200.0, 50.0, length, 0.005).unwrap();
        let eta_adiab = efficiency(&fin, TipCondition::Adiabatic).unwrap();
        let eta_conv = efficiency(&fin, TipCondition::Convective).unwrap();

        assert!(eta_adiab > 0.0 && eta_adiab <= 1.0);
        assert!(eta_conv > 0.0 && eta_conv <= 1.0);
        assert_rel_close(eta_adiab, 1.0, 1.0e-7, "adiabatic eta -> 1");
        assert_rel_close(eta_conv, 1.0, 1.0e-6, "convective eta -> 1");
    }
}

#[test]
fn heat_rate_ordering_across_tip_conditions() {
    // Good fin (h / (m * k) < 1): q_adiabatic < q_convective < q_infinite.
    let good_fin = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();
    let theta_b = 80.0;
    let q_adiab = heat_rate(&good_fin, TipCondition::Adiabatic, theta_b).unwrap();
    let q_conv = heat_rate(&good_fin, TipCondition::Convective, theta_b).unwrap();
    let q_inf = heat_rate(&good_fin, TipCondition::Infinite, theta_b).unwrap();

    assert!(
        q_adiab < q_conv && q_conv < q_inf,
        "expected q_adiab ({q_adiab}) < q_conv ({q_conv}) < q_inf ({q_inf})"
    );

    // Even for an insulating fin (h / (m * k) > 1), adiabatic heat rate is
    // always <= infinite heat rate and <= convective heat rate.
    let poor_fin = Fin::pin(0.2, 500.0, 0.02, 0.02).unwrap();
    let q_adiab_p = heat_rate(&poor_fin, TipCondition::Adiabatic, theta_b).unwrap();
    let q_conv_p = heat_rate(&poor_fin, TipCondition::Convective, theta_b).unwrap();
    let q_inf_p = heat_rate(&poor_fin, TipCondition::Infinite, theta_b).unwrap();

    assert!(q_adiab_p <= q_inf_p);
    assert!(q_adiab_p <= q_conv_p);
}

#[test]
fn large_ml_stays_finite_and_matches_infinite() {
    // Choose lengths giving mL around 25, 100, and 1000 (cosh(1000) overflows f64).
    for &length in &[1.5, 6.0, 60.0] {
        let fin = Fin::pin(240.0, 100.0, length, 0.005).unwrap();
        let ml = m(&fin) * fin.length;
        assert!(ml > 20.0, "expected mL > 20, got {ml}");

        let theta_b = 100.0;
        let q_inf = heat_rate(&fin, TipCondition::Infinite, theta_b).unwrap();
        let q_adiab = heat_rate(&fin, TipCondition::Adiabatic, theta_b).unwrap();
        let q_conv = heat_rate(&fin, TipCondition::Convective, theta_b).unwrap();

        assert!(q_inf.is_finite() && q_adiab.is_finite() && q_conv.is_finite());
        assert_rel_close(
            q_adiab,
            q_inf,
            1.0e-14,
            "large mL adiabatic q == infinite q",
        );
        assert_rel_close(
            q_conv,
            q_inf,
            1.0e-14,
            "large mL convective q == infinite q",
        );

        let eps_inf = effectiveness(&fin, TipCondition::Infinite).unwrap();
        let eps_adiab = effectiveness(&fin, TipCondition::Adiabatic).unwrap();
        let eps_conv = effectiveness(&fin, TipCondition::Convective).unwrap();
        assert_rel_close(eps_adiab, eps_inf, 1.0e-14, "large mL adiabatic eps == inf");
        assert_rel_close(eps_conv, eps_inf, 1.0e-14, "large mL convective eps == inf");

        let eta_adiab = efficiency(&fin, TipCondition::Adiabatic).unwrap();
        let eta_conv = efficiency(&fin, TipCondition::Convective).unwrap();
        let eta_inf = efficiency(&fin, TipCondition::Infinite).unwrap();
        assert!(eta_adiab.is_finite() && eta_adiab > 0.0 && eta_adiab <= 1.0);
        assert!(eta_conv.is_finite() && eta_conv > 0.0 && eta_conv <= 1.0);
        assert_rel_close(
            eta_adiab,
            eta_inf,
            1.0e-14,
            "large mL adiabatic eta == 1/(mL)",
        );

        // Temperature profile near base matches infinite fin and stays finite at tip.
        let x_near = 0.05;
        let t_inf = temperature_profile(&fin, TipCondition::Infinite, theta_b, x_near).unwrap();
        let t_adiab = temperature_profile(&fin, TipCondition::Adiabatic, theta_b, x_near).unwrap();
        let t_conv = temperature_profile(&fin, TipCondition::Convective, theta_b, x_near).unwrap();
        assert_rel_close(
            t_adiab,
            t_inf,
            1.0e-12,
            "large mL near-base adiabatic theta",
        );
        assert_rel_close(
            t_conv,
            t_inf,
            1.0e-12,
            "large mL near-base convective theta",
        );

        for tip in [
            TipCondition::Adiabatic,
            TipCondition::Convective,
            TipCondition::Infinite,
        ] {
            let t_tip = temperature_profile(&fin, tip, theta_b, fin.length).unwrap();
            assert!(t_tip.is_finite() && t_tip >= 0.0);
        }
    }
}

#[test]
fn heat_rate_linearity_in_theta_base() {
    let fin = Fin::rectangular(160.0, 40.0, 0.05, 0.003, 0.08).unwrap();
    let a = 2.75;
    let b = -1.3;
    let theta_1 = 35.0;
    let theta_2 = 18.0;

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        let q1 = heat_rate(&fin, tip, theta_1).unwrap();
        let q2 = heat_rate(&fin, tip, theta_2).unwrap();
        let q_comb = heat_rate(&fin, tip, a * theta_1 + b * theta_2).unwrap();
        assert_rel_close(q_comb, a * q1 + b * q2, 1.0e-13, "linearity in theta_base");
    }
}

#[test]
fn zero_and_negative_theta_base() {
    let fin = Fin::pin(200.0, 60.0, 0.04, 0.006).unwrap();

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        let q_zero = heat_rate(&fin, tip, 0.0).unwrap();
        assert_eq!(q_zero, 0.0);

        let t_zero = temperature_profile(&fin, tip, 0.0, 0.02).unwrap();
        assert_eq!(t_zero, 0.0);

        let q_pos = heat_rate(&fin, tip, 50.0).unwrap();
        let q_neg = heat_rate(&fin, tip, -50.0).unwrap();
        assert!(q_neg < 0.0);
        assert_rel_close(q_neg, -q_pos, 1.0e-14, "negative theta_base q");

        let t_pos = temperature_profile(&fin, tip, 50.0, 0.02).unwrap();
        let t_neg = temperature_profile(&fin, tip, -50.0, 0.02).unwrap();
        assert!(t_neg < 0.0);
        assert_rel_close(t_neg, -t_pos, 1.0e-14, "negative theta_base theta(x)");
    }
}

#[test]
fn temperature_profile_at_base_and_tip_for_each_tip_condition() {
    let fin = Fin::rectangular(210.0, 80.0, 0.07, 0.005, 0.04).unwrap();
    let theta_b = 90.0;
    let m_val = m(&fin);
    let ml = m_val * fin.length;
    let beta = fin.h / (m_val * fin.conductivity);

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        let t0 = temperature_profile(&fin, tip, theta_b, 0.0).unwrap();
        assert_rel_close(t0, theta_b, 1.0e-14, "theta(0) == theta_b");
    }

    let t_tip_adiab =
        temperature_profile(&fin, TipCondition::Adiabatic, theta_b, fin.length).unwrap();
    let t_tip_conv =
        temperature_profile(&fin, TipCondition::Convective, theta_b, fin.length).unwrap();
    let t_tip_inf = temperature_profile(&fin, TipCondition::Infinite, theta_b, fin.length).unwrap();

    assert_rel_close(
        t_tip_adiab,
        theta_b / ml.cosh(),
        1.0e-13,
        "adiabatic tip temp",
    );
    assert_rel_close(
        t_tip_conv,
        theta_b / (ml.cosh() + beta * ml.sinh()),
        1.0e-13,
        "convective tip temp",
    );
    assert_rel_close(
        t_tip_inf,
        theta_b * (-ml).exp(),
        1.0e-13,
        "infinite tip temp",
    );
    assert!(t_tip_conv < t_tip_adiab);
}

#[test]
fn adiabatic_tip_has_zero_temperature_gradient() {
    let fin = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();
    let theta_b = 75.0;
    let dx = 1.0e-7;

    let t_l = temperature_profile(&fin, TipCondition::Adiabatic, theta_b, fin.length).unwrap();
    let t_l_1 =
        temperature_profile(&fin, TipCondition::Adiabatic, theta_b, fin.length - dx).unwrap();
    let t_l_2 = temperature_profile(
        &fin,
        TipCondition::Adiabatic,
        theta_b,
        fin.length - 2.0 * dx,
    )
    .unwrap();

    // First-order and second-order backward differences at x = L.
    let grad_1 = (t_l - t_l_1) / dx;
    let grad_2 = (3.0 * t_l - 4.0 * t_l_1 + t_l_2) / (2.0 * dx);
    assert!(
        grad_1.abs() < 1.0e-6 * theta_b * m(&fin),
        "first-order tip gradient too large: {grad_1:.3e}"
    );
    assert!(
        grad_2.abs() < 1.0e-6,
        "second-order tip gradient too large: {grad_2:.3e}"
    );

    // Also verify convective tip boundary condition: -k * dtheta/dx|_L = h * theta(L).
    let tc_l = temperature_profile(&fin, TipCondition::Convective, theta_b, fin.length).unwrap();
    let tc_l_1 =
        temperature_profile(&fin, TipCondition::Convective, theta_b, fin.length - dx).unwrap();
    let tc_l_2 = temperature_profile(
        &fin,
        TipCondition::Convective,
        theta_b,
        fin.length - 2.0 * dx,
    )
    .unwrap();
    let grad_conv = (3.0 * tc_l - 4.0 * tc_l_1 + tc_l_2) / (2.0 * dx);
    assert_rel_close(
        -fin.conductivity * grad_conv,
        fin.h * tc_l,
        1.0e-6,
        "convective tip Robin BC",
    );
}

#[test]
fn effectiveness_greater_than_one_for_good_fin() {
    // Thin, high-conductivity copper fin in air: very high effectiveness.
    let good_fin = Fin::rectangular(390.0, 25.0, 0.05, 0.002, 0.1).unwrap();
    let theta_b = 50.0;

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        let eps = effectiveness(&good_fin, tip).unwrap();
        assert!(
            eps > 1.0,
            "expected effectiveness > 1 for good fin, got {eps}"
        );
        let q = heat_rate(&good_fin, tip, theta_b).unwrap();
        let eps_from_q = q / (good_fin.h * good_fin.area * theta_b);
        assert_rel_close(eps, eps_from_q, 1.0e-13, "effectiveness vs q/(h*A*theta_b)");
    }

    // Thick, low-conductivity insulating fin in high-h liquid: effectiveness < 1.
    let poor_fin = Fin::pin(0.2, 1000.0, 0.05, 0.02).unwrap();
    let eps_poor = effectiveness(&poor_fin, TipCondition::Infinite).unwrap();
    assert!(
        eps_poor < 1.0,
        "expected effectiveness < 1 for poor fin, got {eps_poor}"
    );
}

#[test]
fn rejects_non_positive_conductivity() {
    for &bad_k in &[0.0, -1.0, -240.0] {
        assert_eq!(
            Fin::rectangular(bad_k, 50.0, 0.05, 0.004, 0.05),
            Err(FinError::NonPositive("conductivity"))
        );
        assert_eq!(
            Fin::pin(bad_k, 50.0, 0.05, 0.005),
            Err(FinError::NonPositive("conductivity"))
        );
        let bad_fin = Fin {
            conductivity: bad_k,
            h: 50.0,
            length: 0.05,
            area: 1.0e-4,
            perimeter: 0.04,
        };
        assert_eq!(
            heat_rate(&bad_fin, TipCondition::Adiabatic, 50.0),
            Err(FinError::NonPositive("conductivity"))
        );
        assert_eq!(
            efficiency(&bad_fin, TipCondition::Adiabatic),
            Err(FinError::NonPositive("conductivity"))
        );
        assert_eq!(
            effectiveness(&bad_fin, TipCondition::Adiabatic),
            Err(FinError::NonPositive("conductivity"))
        );
        assert_eq!(
            temperature_profile(&bad_fin, TipCondition::Adiabatic, 50.0, 0.01),
            Err(FinError::NonPositive("conductivity"))
        );
    }
}

#[test]
fn rejects_non_positive_h() {
    for &bad_h in &[0.0, -10.0] {
        assert_eq!(
            Fin::rectangular(200.0, bad_h, 0.05, 0.004, 0.05),
            Err(FinError::NonPositive("h"))
        );
        assert_eq!(
            Fin::pin(200.0, bad_h, 0.05, 0.005),
            Err(FinError::NonPositive("h"))
        );
        let bad_fin = Fin {
            conductivity: 200.0,
            h: bad_h,
            length: 0.05,
            area: 1.0e-4,
            perimeter: 0.04,
        };
        assert_eq!(
            heat_rate(&bad_fin, TipCondition::Convective, 50.0),
            Err(FinError::NonPositive("h"))
        );
        assert_eq!(
            efficiency(&bad_fin, TipCondition::Convective),
            Err(FinError::NonPositive("h"))
        );
        assert_eq!(
            effectiveness(&bad_fin, TipCondition::Convective),
            Err(FinError::NonPositive("h"))
        );
    }
}

#[test]
fn rejects_non_positive_length() {
    for &bad_l in &[0.0, -0.05] {
        assert_eq!(
            Fin::rectangular(200.0, 50.0, bad_l, 0.004, 0.05),
            Err(FinError::NonPositive("length"))
        );
        assert_eq!(
            Fin::pin(200.0, 50.0, bad_l, 0.005),
            Err(FinError::NonPositive("length"))
        );
        let bad_fin = Fin {
            conductivity: 200.0,
            h: 50.0,
            length: bad_l,
            area: 1.0e-4,
            perimeter: 0.04,
        };
        assert_eq!(
            heat_rate(&bad_fin, TipCondition::Infinite, 50.0),
            Err(FinError::NonPositive("length"))
        );
        assert_eq!(
            efficiency(&bad_fin, TipCondition::Infinite),
            Err(FinError::NonPositive("length"))
        );
    }
}

#[test]
fn rejects_non_positive_geometry_fields() {
    assert_eq!(
        Fin::rectangular(200.0, 50.0, 0.05, 0.0, 0.05),
        Err(FinError::NonPositive("thickness"))
    );
    assert_eq!(
        Fin::rectangular(200.0, 50.0, 0.05, -0.002, 0.05),
        Err(FinError::NonPositive("thickness"))
    );
    assert_eq!(
        Fin::rectangular(200.0, 50.0, 0.05, 0.004, 0.0),
        Err(FinError::NonPositive("width"))
    );
    assert_eq!(
        Fin::rectangular(200.0, 50.0, 0.05, 0.004, -0.05),
        Err(FinError::NonPositive("width"))
    );
    assert_eq!(
        Fin::pin(200.0, 50.0, 0.05, 0.0),
        Err(FinError::NonPositive("diameter"))
    );
    assert_eq!(
        Fin::pin(200.0, 50.0, 0.05, -0.005),
        Err(FinError::NonPositive("diameter"))
    );

    let bad_area = Fin {
        conductivity: 200.0,
        h: 50.0,
        length: 0.05,
        area: 0.0,
        perimeter: 0.04,
    };
    assert_eq!(
        heat_rate(&bad_area, TipCondition::Adiabatic, 50.0),
        Err(FinError::NonPositive("area"))
    );
    assert_eq!(
        efficiency(&bad_area, TipCondition::Adiabatic),
        Err(FinError::NonPositive("area"))
    );

    let bad_perimeter = Fin {
        conductivity: 200.0,
        h: 50.0,
        length: 0.05,
        area: 1.0e-4,
        perimeter: -0.04,
    };
    assert_eq!(
        heat_rate(&bad_perimeter, TipCondition::Adiabatic, 50.0),
        Err(FinError::NonPositive("perimeter"))
    );
    assert_eq!(
        effectiveness(&bad_perimeter, TipCondition::Adiabatic),
        Err(FinError::NonPositive("perimeter"))
    );
}

#[test]
fn rejects_nan_and_infinite_inputs() {
    let valid = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();

    for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(Fin::pin(bad, 100.0, 0.05, 0.005), Err(FinError::NonFinite));
        assert_eq!(Fin::pin(240.0, bad, 0.05, 0.005), Err(FinError::NonFinite));
        assert_eq!(Fin::pin(240.0, 100.0, bad, 0.005), Err(FinError::NonFinite));
        assert_eq!(Fin::pin(240.0, 100.0, 0.05, bad), Err(FinError::NonFinite));
        assert_eq!(
            Fin::rectangular(240.0, 100.0, 0.05, bad, 0.05),
            Err(FinError::NonFinite)
        );
        assert_eq!(
            Fin::rectangular(240.0, 100.0, 0.05, 0.004, bad),
            Err(FinError::NonFinite)
        );

        assert_eq!(
            heat_rate(&valid, TipCondition::Adiabatic, bad),
            Err(FinError::NonFinite)
        );
        assert_eq!(
            temperature_profile(&valid, TipCondition::Convective, bad, 0.02),
            Err(FinError::NonFinite)
        );
        assert_eq!(
            temperature_profile(&valid, TipCondition::Convective, 50.0, bad),
            Err(FinError::NonFinite)
        );

        let bad_area_fin = Fin { area: bad, ..valid };
        assert_eq!(
            efficiency(&bad_area_fin, TipCondition::Adiabatic),
            Err(FinError::NonFinite)
        );
        let bad_perim_fin = Fin {
            perimeter: bad,
            ..valid
        };
        assert_eq!(
            effectiveness(&bad_perim_fin, TipCondition::Adiabatic),
            Err(FinError::NonFinite)
        );
    }
}

#[test]
fn rejects_x_out_of_range() {
    let fin = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        assert_eq!(
            temperature_profile(&fin, tip, 75.0, -1.0e-12),
            Err(FinError::XOutOfRange)
        );
        assert_eq!(
            temperature_profile(&fin, tip, 75.0, -1.0),
            Err(FinError::XOutOfRange)
        );
        assert_eq!(
            temperature_profile(&fin, tip, 75.0, fin.length + 1.0e-12),
            Err(FinError::XOutOfRange)
        );
        assert_eq!(
            temperature_profile(&fin, tip, 75.0, 10.0 * fin.length),
            Err(FinError::XOutOfRange)
        );
    }
}

#[test]
fn temperature_profile_satisfies_fin_ode_and_monotonicity() {
    let fin = Fin::rectangular(190.0, 65.0, 0.08, 0.004, 0.05).unwrap();
    let theta_b = 100.0;
    let m_sq = m(&fin).powi(2);
    let dx = 1.0e-5;

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        // Strictly decreasing on [0, L] for theta_b > 0.
        let mut prev = theta_b + 1.0;
        for step in 0..=10 {
            let x = fin.length * (step as f64) / 10.0;
            let t = temperature_profile(&fin, tip, theta_b, x).unwrap();
            assert!(t > 0.0 && t <= theta_b);
            assert!(
                t < prev,
                "temperature not strictly decreasing at step {step}"
            );
            prev = t;
        }

        // Verify d^2(theta)/dx^2 == m^2 * theta(x) at interior point x = L/2.
        let x_mid = 0.5 * fin.length;
        let t_minus = temperature_profile(&fin, tip, theta_b, x_mid - dx).unwrap();
        let t_mid = temperature_profile(&fin, tip, theta_b, x_mid).unwrap();
        let t_plus = temperature_profile(&fin, tip, theta_b, x_mid + dx).unwrap();
        let d2_theta = (t_plus - 2.0 * t_mid + t_minus) / (dx * dx);
        assert_rel_close(
            d2_theta,
            m_sq * t_mid,
            1.0e-5,
            "fin ODE d2theta/dx2 = m^2*theta",
        );
    }
}

#[test]
fn base_heat_rate_matches_fourier_conduction_at_base() {
    let fin = Fin::pin(240.0, 100.0, 0.05, 0.005).unwrap();
    let theta_b = 75.0;
    let dx = 1.0e-7;

    for tip in [
        TipCondition::Adiabatic,
        TipCondition::Convective,
        TipCondition::Infinite,
    ] {
        let t0 = temperature_profile(&fin, tip, theta_b, 0.0).unwrap();
        let t1 = temperature_profile(&fin, tip, theta_b, dx).unwrap();
        let t2 = temperature_profile(&fin, tip, theta_b, 2.0 * dx).unwrap();
        let dtheta_dx_0 = (-3.0 * t0 + 4.0 * t1 - t2) / (2.0 * dx);
        let q_fourier = -fin.conductivity * fin.area * dtheta_dx_0;
        let q_exact = heat_rate(&fin, tip, theta_b).unwrap();
        assert_rel_close(q_fourier, q_exact, 1.0e-6, "q == -k*A*dtheta/dx|_{x=0}");
    }
}
