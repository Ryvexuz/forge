//! Tests for `multiphysics::contact_resistance` (G2103).

use multiphysics::contact_resistance::{
    ContactResistanceError, Layer, LayeredWall, SteadyReport, WallBc, biot_number, steady,
    transient,
};

const TOL: f64 = 1e-9;

fn layer(thickness: f64, conductivity: f64) -> Layer {
    Layer {
        thickness,
        conductivity,
        density: 2000.0,
        specific_heat: 900.0,
    }
}

fn wall(layers: Vec<Layer>, contact_conductance: Vec<f64>) -> LayeredWall {
    LayeredWall {
        layers,
        contact_conductance,
    }
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * (1.0 + a.abs().max(b.abs()))
}

fn assert_close(a: f64, b: f64, tol: f64) {
    assert!(close(a, b, tol), "{a} != {b} (tol {tol})");
}

/// Steel / aluminium pair with a finite contact.
fn two_layer(hc: f64) -> LayeredWall {
    wall(vec![layer(0.02, 45.0), layer(0.03, 200.0)], vec![hc])
}

/// Analytic steady temperature at position `x` from a steady report.
fn steady_profile(w: &LayeredWall, r: &SteadyReport, x: f64) -> f64 {
    let mut t = r.surface_temps.0;
    let mut x0 = 0.0;
    for (i, l) in w.layers.iter().enumerate() {
        if x <= x0 + l.thickness {
            return t - r.heat_flux * (x - x0) / l.conductivity;
        }
        t -= r.heat_flux * l.thickness / l.conductivity;
        if let Some(&hc) = w.contact_conductance.get(i)
            && hc.is_finite()
        {
            t -= r.heat_flux / hc;
        }
        x0 += l.thickness;
    }
    t
}

// 1
#[test]
fn single_layer_dirichlet_gives_fourier_flux() {
    let w = wall(vec![layer(0.1, 2.5)], vec![]);
    let r = steady(&w, WallBc::Temperature(400.0), WallBc::Temperature(300.0)).unwrap();
    assert_close(r.heat_flux, 2.5 * 100.0 / 0.1, TOL);
    assert_close(r.total_resistance, 0.1 / 2.5, TOL);
    assert!(r.interface_temps.is_empty());
    assert_close(r.surface_temps.0, 400.0, TOL);
    assert_close(r.surface_temps.1, 300.0, TOL);
}

// 2
#[test]
fn two_layers_perfect_contact_equal_combined_resistance() {
    let w = two_layer(f64::INFINITY);
    let r = steady(&w, WallBc::Temperature(350.0), WallBc::Temperature(290.0)).unwrap();
    let r_expected = 0.02 / 45.0 + 0.03 / 200.0;
    assert_close(r.total_resistance, r_expected, TOL);
    // A single layer with the same total resistance carries the same flux.
    let single = wall(vec![layer(0.05, 0.05 / r_expected)], vec![]);
    let rs = steady(
        &single,
        WallBc::Temperature(350.0),
        WallBc::Temperature(290.0),
    )
    .unwrap();
    assert_close(r.heat_flux, rs.heat_flux, TOL);
    assert_close(r.heat_flux, 60.0 / r_expected, TOL);
}

// 3
#[test]
fn finite_contact_adds_inverse_conductance() {
    let perfect = steady(
        &two_layer(f64::INFINITY),
        WallBc::Temperature(350.0),
        WallBc::Temperature(290.0),
    )
    .unwrap();
    let hc = 5000.0;
    let imperfect = steady(
        &two_layer(hc),
        WallBc::Temperature(350.0),
        WallBc::Temperature(290.0),
    )
    .unwrap();
    assert_close(
        imperfect.total_resistance - perfect.total_resistance,
        1.0 / hc,
        TOL,
    );
    assert!(imperfect.heat_flux < perfect.heat_flux);
    assert_close(imperfect.heat_flux, 60.0 / imperfect.total_resistance, TOL);
}

// 4
#[test]
fn interface_temperature_jump_is_q_over_hc() {
    let hc = 2500.0;
    let r = steady(
        &two_layer(hc),
        WallBc::Temperature(350.0),
        WallBc::Temperature(290.0),
    )
    .unwrap();
    assert_eq!(r.interface_temps.len(), 1);
    let (tl, tr) = r.interface_temps[0];
    assert_close(tl - tr, r.heat_flux / hc, TOL);
    // Left-of-jump temperature follows from conduction through layer 0.
    assert_close(tl, 350.0 - r.heat_flux * 0.02 / 45.0, TOL);
    assert_close(tr - r.heat_flux * 0.03 / 200.0, 290.0, TOL);
}

// 5
#[test]
fn perfect_contact_has_no_jump() {
    let w = wall(
        vec![layer(0.01, 1.0), layer(0.02, 10.0), layer(0.03, 0.5)],
        vec![f64::INFINITY, f64::INFINITY],
    );
    let r = steady(&w, WallBc::Temperature(500.0), WallBc::Temperature(300.0)).unwrap();
    assert_eq!(r.interface_temps.len(), 2);
    for &(a, b) in &r.interface_temps {
        assert_close(a, b, TOL);
    }
}

// 6
#[test]
fn convection_both_sides_is_series_sum() {
    let hc = 3000.0;
    let (h1, h2) = (25.0, 10.0);
    let r = steady(
        &two_layer(hc),
        WallBc::Convection {
            h: h1,
            t_inf: 320.0,
        },
        WallBc::Convection {
            h: h2,
            t_inf: 270.0,
        },
    )
    .unwrap();
    let r_expected = 1.0 / h1 + 0.02 / 45.0 + 1.0 / hc + 0.03 / 200.0 + 1.0 / h2;
    assert_close(r.total_resistance, r_expected, TOL);
    assert_close(r.heat_flux, 50.0 / r_expected, TOL);
    assert_close(r.surface_temps.0, 320.0 - r.heat_flux / h1, TOL);
    assert_close(r.surface_temps.1, 270.0 + r.heat_flux / h2, TOL);
}

// 7
#[test]
fn left_flux_right_temperature_surface_temperature() {
    let hc = 4000.0;
    let w = two_layer(hc);
    let q = 1500.0;
    let r = steady(&w, WallBc::Flux(q), WallBc::Temperature(300.0)).unwrap();
    assert_close(r.heat_flux, q, TOL);
    let r_wall = 0.02 / 45.0 + 1.0 / hc + 0.03 / 200.0;
    assert_close(r.surface_temps.0, 300.0 + q * r_wall, TOL);
    assert_close(r.surface_temps.1, 300.0, TOL);
    assert_close(r.total_resistance, r_wall, TOL);
}

#[test]
fn right_flux_left_convection_sign_convention() {
    // Heat injected through the right face flows to the left.
    let w = two_layer(4000.0);
    let r = steady(
        &w,
        WallBc::Convection {
            h: 50.0,
            t_inf: 300.0,
        },
        WallBc::Flux(800.0),
    )
    .unwrap();
    assert_close(r.heat_flux, -800.0, TOL);
    assert_close(r.surface_temps.0, 300.0 + 800.0 / 50.0, TOL);
    assert!(r.surface_temps.1 > r.surface_temps.0);
}

// 8
#[test]
fn flux_on_both_sides_is_ill_posed_in_steady() {
    let err = steady(&two_layer(1000.0), WallBc::Flux(10.0), WallBc::Flux(-10.0)).unwrap_err();
    assert_eq!(err, ContactResistanceError::IllPosed);
}

// 9
#[test]
fn empty_layers_rejected() {
    let w = wall(vec![], vec![]);
    let err = steady(&w, WallBc::Temperature(1.0), WallBc::Temperature(0.0)).unwrap_err();
    assert_eq!(err, ContactResistanceError::Empty);
    let err = transient(
        &w,
        WallBc::Temperature(1.0),
        WallBc::Temperature(0.0),
        0.0,
        4,
        1.0,
        1,
    )
    .unwrap_err();
    assert_eq!(err, ContactResistanceError::Empty);
}

// 10
#[test]
fn wrong_conductance_count_rejected() {
    let w = wall(vec![layer(0.01, 1.0), layer(0.01, 1.0)], vec![]);
    let err = steady(&w, WallBc::Temperature(1.0), WallBc::Temperature(0.0)).unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::LengthMismatch {
            expected: 1,
            got: 0
        }
    );
    let w = wall(vec![layer(0.01, 1.0)], vec![100.0]);
    let err = steady(&w, WallBc::Temperature(1.0), WallBc::Temperature(0.0)).unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::LengthMismatch {
            expected: 0,
            got: 1
        }
    );
}

// 11
#[test]
fn zero_conductivity_rejected() {
    let w = wall(vec![layer(0.01, 1.0), layer(0.01, 0.0)], vec![100.0]);
    let err = steady(&w, WallBc::Temperature(1.0), WallBc::Temperature(0.0)).unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::InvalidLayer {
            index: 1,
            field: "conductivity"
        }
    );
}

#[test]
fn non_finite_or_nonpositive_layer_properties_rejected() {
    let base = layer(0.01, 1.0);
    let cases = [
        (
            Layer {
                thickness: -0.01,
                ..base
            },
            "thickness",
        ),
        (
            Layer {
                density: f64::NAN,
                ..base
            },
            "density",
        ),
        (
            Layer {
                specific_heat: f64::INFINITY,
                ..base
            },
            "specific_heat",
        ),
    ];
    for (bad, field) in cases {
        let w = wall(vec![bad], vec![]);
        let err = steady(&w, WallBc::Temperature(1.0), WallBc::Temperature(0.0)).unwrap_err();
        assert_eq!(
            err,
            ContactResistanceError::InvalidLayer { index: 0, field }
        );
    }
}

// 12
#[test]
fn nan_contact_rejected() {
    for hc in [f64::NAN, 0.0, -5.0, f64::NEG_INFINITY] {
        let err = steady(
            &two_layer(hc),
            WallBc::Temperature(1.0),
            WallBc::Temperature(0.0),
        )
        .unwrap_err();
        assert_eq!(err, ContactResistanceError::InvalidContact { index: 0 });
    }
}

// 13
#[test]
fn negative_h_rejected() {
    let w = two_layer(1000.0);
    for h in [-10.0, 0.0, f64::NAN] {
        let err = steady(
            &w,
            WallBc::Convection { h, t_inf: 300.0 },
            WallBc::Temperature(0.0),
        )
        .unwrap_err();
        assert!(
            matches!(err, ContactResistanceError::InvalidBc { side: "left", .. }),
            "{err:?}"
        );
        let err = transient(
            &w,
            WallBc::Temperature(0.0),
            WallBc::Convection { h, t_inf: 300.0 },
            0.0,
            2,
            1.0,
            1,
        )
        .unwrap_err();
        assert!(
            matches!(err, ContactResistanceError::InvalidBc { side: "right", .. }),
            "{err:?}"
        );
    }
}

// 14
#[test]
fn transient_converges_to_steady() {
    let w = wall(
        vec![layer(0.02, 1.5), layer(0.01, 0.2), layer(0.03, 5.0)],
        vec![800.0, f64::INFINITY],
    );
    let cases = [
        (WallBc::Temperature(400.0), WallBc::Temperature(300.0)),
        (
            WallBc::Convection {
                h: 40.0,
                t_inf: 380.0,
            },
            WallBc::Convection {
                h: 15.0,
                t_inf: 290.0,
            },
        ),
        (WallBc::Flux(600.0), WallBc::Temperature(300.0)),
    ];
    for (left, right) in cases {
        let s = steady(&w, left, right).unwrap();
        let tr = transient(&w, left, right, 300.0, 8, 1.0e4, 2000).unwrap();
        assert_eq!(tr.x.len(), 24);
        assert_eq!(tr.t.len(), 24);
        for (&x, &t) in tr.x.iter().zip(&tr.t) {
            let expected = steady_profile(&w, &s, x);
            assert!(
                (t - expected).abs() < 1e-6,
                "x={x}: transient {t} vs steady {expected}"
            );
        }
    }
}

// 15
#[test]
fn adiabatic_transient_conserves_energy() {
    // Flux(0) on both faces is ill-posed in steady but valid in transient.
    let w = two_layer(1500.0);
    assert_eq!(
        steady(&w, WallBc::Flux(0.0), WallBc::Flux(0.0)).unwrap_err(),
        ContactResistanceError::IllPosed
    );
    let r = transient(&w, WallBc::Flux(0.0), WallBc::Flux(0.0), 310.0, 6, 0.5, 100).unwrap();
    assert!(r.energy_in.abs() <= 1e-9);
    assert!(
        (r.energy_in - r.energy_stored_delta).abs() <= 1e-9 * (1.0 + r.energy_in.abs()),
        "{} vs {}",
        r.energy_in,
        r.energy_stored_delta
    );
    for &t in &r.t {
        assert_close(t, 310.0, 1e-12);
    }
}

#[test]
fn transient_energy_balance_with_net_flux() {
    let w = two_layer(1500.0);
    let (dt, steps) = (2.0, 250);
    let r = transient(
        &w,
        WallBc::Flux(5000.0),
        WallBc::Flux(-1000.0),
        300.0,
        10,
        dt,
        steps,
    )
    .unwrap();
    assert_close(r.energy_in, 4000.0 * dt * steps as f64, TOL);
    assert_close(r.energy_in, r.energy_stored_delta, TOL);

    // With Dirichlet/convective faces the balance is still exact.
    let r = transient(
        &w,
        WallBc::Temperature(500.0),
        WallBc::Convection {
            h: 30.0,
            t_inf: 280.0,
        },
        300.0,
        10,
        dt,
        steps,
    )
    .unwrap();
    assert!(r.energy_in > 0.0);
    assert_close(r.energy_in, r.energy_stored_delta, TOL);
}

// 16
#[test]
fn transient_obeys_maximum_principle_and_stays_monotone() {
    let w = wall(
        vec![layer(0.02, 1.0), layer(0.02, 0.3), layer(0.02, 3.0)],
        vec![200.0, 1000.0],
    );
    for steps in [1, 5, 50, 500] {
        let r = transient(
            &w,
            WallBc::Temperature(400.0),
            WallBc::Temperature(300.0),
            300.0,
            5,
            10.0,
            steps,
        )
        .unwrap();
        for &t in &r.t {
            assert!(
                (300.0 - 1e-9..=400.0 + 1e-9).contains(&t),
                "{t} outside bounds"
            );
        }
        for pair in r.t.windows(2) {
            assert!(pair[1] <= pair[0] + 1e-9, "not monotone: {pair:?}");
        }
    }
}

// 17
#[test]
fn zero_dt_rejected() {
    let w = two_layer(1000.0);
    for dt in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let err = transient(
            &w,
            WallBc::Temperature(1.0),
            WallBc::Temperature(0.0),
            0.0,
            4,
            dt,
            10,
        )
        .unwrap_err();
        assert_eq!(err, ContactResistanceError::InvalidParameter { name: "dt" });
    }
}

#[test]
fn zero_steps_rejected() {
    let err = transient(
        &two_layer(1000.0),
        WallBc::Temperature(1.0),
        WallBc::Temperature(0.0),
        0.0,
        4,
        1.0,
        0,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::InvalidParameter { name: "steps" }
    );
}

// 18
#[test]
fn zero_cells_per_layer_rejected() {
    let err = transient(
        &two_layer(1000.0),
        WallBc::Temperature(1.0),
        WallBc::Temperature(0.0),
        0.0,
        0,
        1.0,
        10,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::InvalidParameter {
            name: "cells_per_layer"
        }
    );
}

#[test]
fn non_finite_initial_temp_rejected() {
    let err = transient(
        &two_layer(1000.0),
        WallBc::Temperature(1.0),
        WallBc::Temperature(0.0),
        f64::NAN,
        2,
        1.0,
        10,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ContactResistanceError::InvalidParameter {
            name: "initial_temp"
        }
    );
}

// 19
#[test]
fn transient_is_deterministic() {
    let w = two_layer(750.0);
    let run = || {
        transient(
            &w,
            WallBc::Convection {
                h: 20.0,
                t_inf: 350.0,
            },
            WallBc::Flux(-100.0),
            300.0,
            7,
            3.0,
            123,
        )
        .unwrap()
    };
    let a = run();
    let b = run();
    assert_eq!(a.x.len(), b.x.len());
    for (p, q) in a.t.iter().zip(&b.t) {
        assert_eq!(p.to_bits(), q.to_bits());
    }
    assert_eq!(a.energy_in.to_bits(), b.energy_in.to_bits());
    assert_eq!(
        a.energy_stored_delta.to_bits(),
        b.energy_stored_delta.to_bits()
    );
}

#[test]
fn transient_cell_centres_follow_layers() {
    let w = two_layer(750.0);
    let r = transient(
        &w,
        WallBc::Temperature(1.0),
        WallBc::Temperature(0.0),
        0.0,
        4,
        1.0,
        1,
    )
    .unwrap();
    let expected = [
        0.0025, 0.0075, 0.0125, 0.0175, 0.02375, 0.03125, 0.03875, 0.04625,
    ];
    assert_eq!(r.x.len(), expected.len());
    for (&x, &e) in r.x.iter().zip(&expected) {
        assert_close(x, e, 1e-12);
    }
    for pair in r.x.windows(2) {
        assert!(pair[1] > pair[0]);
    }
}

// 20
#[test]
fn biot_number_is_correct() {
    assert_close(biot_number(25.0, 0.01, 0.5).unwrap(), 0.5, TOL);
    assert_close(biot_number(100.0, 0.002, 200.0).unwrap(), 1e-3, TOL);
}

// 21
#[test]
fn biot_nonpositive_inputs_rejected() {
    assert_eq!(
        biot_number(0.0, 0.01, 0.5).unwrap_err(),
        ContactResistanceError::InvalidParameter { name: "h" }
    );
    assert_eq!(
        biot_number(10.0, -0.01, 0.5).unwrap_err(),
        ContactResistanceError::InvalidParameter { name: "length" }
    );
    assert_eq!(
        biot_number(10.0, 0.01, f64::NAN).unwrap_err(),
        ContactResistanceError::InvalidParameter { name: "k" }
    );
}

// 22
#[test]
fn mirrored_wall_gives_mirrored_temperatures() {
    let a = layer(0.02, 1.5);
    let b = layer(0.05, 0.4);
    let fwd = wall(vec![a, b], vec![600.0]);
    let rev = wall(vec![b, a], vec![600.0]);
    let left = WallBc::Convection {
        h: 30.0,
        t_inf: 400.0,
    };
    let right = WallBc::Temperature(290.0);

    let sf = steady(&fwd, left, right).unwrap();
    let sr = steady(&rev, right, left).unwrap();
    assert_close(sf.heat_flux, -sr.heat_flux, TOL);
    assert_close(sf.total_resistance, sr.total_resistance, TOL);
    assert_close(sf.surface_temps.0, sr.surface_temps.1, TOL);
    assert_close(sf.surface_temps.1, sr.surface_temps.0, TOL);
    assert_close(sf.interface_temps[0].0, sr.interface_temps[0].1, TOL);
    assert_close(sf.interface_temps[0].1, sr.interface_temps[0].0, TOL);

    let tf = transient(&fwd, left, right, 300.0, 6, 5.0, 40).unwrap();
    let tr = transient(&rev, right, left, 300.0, 6, 5.0, 40).unwrap();
    let total = 0.07;
    for (i, (&x, &t)) in tf.x.iter().zip(&tf.t).enumerate() {
        let j = tf.x.len() - 1 - i;
        assert_close(x, total - tr.x[j], 1e-12);
        assert_close(t, tr.t[j], 1e-9);
    }
    assert_close(tf.energy_in, tr.energy_in, 1e-9);
}

// 23
#[test]
fn lower_contact_conductance_gives_larger_jump() {
    let mut prev_jump = 0.0;
    for hc in [1.0e5, 1.0e4, 1.0e3, 1.0e2] {
        let r = steady(
            &two_layer(hc),
            WallBc::Temperature(350.0),
            WallBc::Temperature(290.0),
        )
        .unwrap();
        let (a, b) = r.interface_temps[0];
        let jump = a - b;
        assert!(jump > prev_jump, "hc={hc}: jump {jump} <= {prev_jump}");
        assert!(jump < 60.0);
        prev_jump = jump;
    }
}

#[test]
fn errors_display_and_implement_error_trait() {
    let errs: Vec<Box<dyn std::error::Error>> = vec![
        Box::new(ContactResistanceError::Empty),
        Box::new(ContactResistanceError::IllPosed),
        Box::new(ContactResistanceError::InvalidContact { index: 2 }),
        Box::new(ContactResistanceError::LengthMismatch {
            expected: 1,
            got: 3,
        }),
    ];
    for e in errs {
        assert!(!e.to_string().is_empty());
    }
    assert!(
        ContactResistanceError::InvalidContact { index: 2 }
            .to_string()
            .contains('2')
    );
}

#[test]
fn non_finite_bc_values_rejected() {
    let w = two_layer(1000.0);
    let err = steady(&w, WallBc::Temperature(f64::NAN), WallBc::Temperature(0.0)).unwrap_err();
    assert!(matches!(
        err,
        ContactResistanceError::InvalidBc { side: "left", .. }
    ));
    let err = steady(&w, WallBc::Temperature(0.0), WallBc::Flux(f64::INFINITY)).unwrap_err();
    assert!(matches!(
        err,
        ContactResistanceError::InvalidBc { side: "right", .. }
    ));
}
