use cfd::dimensionless::{
    DimError, Regime, darcy_laminar, flow_regime, grashof, haaland_friction,
    nusselt_churchill_bernstein, nusselt_dittus_boelter, peclet, prandtl, rayleigh, reynolds,
};

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64) {
    let denom = expected.abs().max(1e-30);
    let rel_err = (actual - expected).abs() / denom;
    assert!(
        rel_err <= rel_tol,
        "actual={actual:.12e}, expected={expected:.12e}, rel_err={rel_err:.3e} > tol={rel_tol:.3e}"
    );
}

#[test]
fn reynolds_water_pipe_golden() {
    // Water at 20 °C in a 50 mm pipe at 1.5 m/s:
    // rho = 998.2 kg/m^3, V = 1.5 m/s, D = 0.05 m, mu = 1.002e-3 Pa*s
    let re = reynolds(998.2, 1.5, 0.05, 1.002e-3).expect("valid water pipe inputs");
    let expected = 998.2 * 1.5 * 0.05 / 1.002e-3; // 74715.56886227545
    assert_rel_close(re, expected, 1e-12);
    assert_rel_close(re, 74_715.568_862_275_45, 1e-12);
}

#[test]
fn reynolds_negative_and_zero_velocity_symmetry() {
    let pos = reynolds(998.2, 2.35, 0.04, 1.002e-3).expect("positive velocity");
    let neg = reynolds(998.2, -2.35, 0.04, 1.002e-3).expect("negative velocity");
    assert_eq!(pos, neg);

    let zero = reynolds(998.2, 0.0, 0.04, 1.002e-3).expect("zero velocity");
    assert_eq!(zero, 0.0);
    let neg_zero = reynolds(998.2, -0.0, 0.04, 1.002e-3).expect("negative zero velocity");
    assert_eq!(neg_zero, 0.0);
    assert!(neg_zero.is_sign_positive());
}

#[test]
fn prandtl_air_tabulated_golden() {
    // Dry air at 20 °C, 1 atm: cp = 1005 J/(kg*K), mu = 1.825e-5 Pa*s, k = 0.02587 W/(m*K)
    let pr = prandtl(1005.0, 1.825e-5, 0.02587).expect("valid air properties");
    assert!(
        (pr - 0.71).abs() < 0.005,
        "air Prandtl expected ~0.71, got {pr}"
    );
    assert_rel_close(pr, 0.708_977_580_208_736, 1e-12);
}

#[test]
fn grashof_golden_and_delta_t_symmetry() {
    // Air near 300 K: g = 9.81 m/s^2, beta = 3.4e-3 1/K, dT = 20 K, L = 0.5 m, nu = 1.5e-5 m^2/s
    // Gr = 9.81 * 3.4e-3 * 20 * 0.125 / 2.25e-10 = 3.706e8
    let gr_pos = grashof(9.81, 3.4e-3, 20.0, 0.5, 1.5e-5).expect("valid Grashof");
    assert_rel_close(gr_pos, 3.706e8, 1e-12);

    let gr_neg = grashof(9.81, 3.4e-3, -20.0, 0.5, 1.5e-5).expect("negative delta_t");
    assert_eq!(gr_pos, gr_neg);

    let gr_zero = grashof(9.81, 3.4e-3, 0.0, 0.5, 1.5e-5).expect("isothermal delta_t = 0");
    assert_eq!(gr_zero, 0.0);
}

#[test]
fn rayleigh_equals_grashof_times_prandtl_product() {
    let gr = grashof(9.81, 3.4e-3, 25.0, 0.3, 1.568e-5).expect("valid Gr");
    let pr = prandtl(1007.0, 1.846e-5, 0.0263).expect("valid Pr");
    let ra = rayleigh(gr, pr).expect("valid Ra");
    assert_eq!(ra, gr * pr);

    // Zero Grashof (isothermal) yields Ra = 0
    let gr_zero = grashof(9.81, 3.4e-3, 0.0, 0.3, 1.568e-5).expect("zero Gr");
    let ra_zero = rayleigh(gr_zero, pr).expect("zero Ra");
    assert_eq!(ra_zero, 0.0);

    // Negative Grashof rejected
    assert_eq!(
        rayleigh(-1.0, pr),
        Err(DimError::OutOfValidity {
            what: "gr",
            value: -1.0,
        })
    );
}

#[test]
fn peclet_golden_and_reynolds_prandtl_product() {
    // Pe = Re * Pr = (rho * |V| * L / mu) * (cp * mu / k) = rho * |V| * L * cp / k
    let (rho, v, l, mu, cp, k) = (1.204, 3.0, 0.2, 1.825e-5, 1005.0, 0.02587);
    let re = reynolds(rho, v, l, mu).expect("valid Re");
    let pr = prandtl(cp, mu, k).expect("valid Pr");
    let pe = peclet(re, pr).expect("valid Pe");
    assert_eq!(pe, re * pr);
    assert_rel_close(pe, rho * v * l * cp / k, 1e-12);
    assert_rel_close(pe, 28_063.857_750_289_91, 1e-12);

    assert_eq!(peclet(0.0, pr).expect("zero Re"), 0.0);
    assert_eq!(
        peclet(-5.0, pr),
        Err(DimError::OutOfValidity {
            what: "re",
            value: -5.0,
        })
    );
}

#[test]
fn dittus_boelter_golden_re_1e5_pr_0_7() {
    // Re = 1e5 -> Re^0.8 = 1e4; Pr = 0.7
    // Heating (n = 0.4): 0.023 * 1e4 * 0.7^0.4 = 199.419237807658
    // Cooling (n = 0.3): 0.023 * 1e4 * 0.7^0.3 = 206.660391611847
    let nu_heat = nusselt_dittus_boelter(1e5, 0.7, true).expect("valid heating");
    let nu_cool = nusselt_dittus_boelter(1e5, 0.7, false).expect("valid cooling");
    assert_rel_close(nu_heat, 199.419_237_807_658, 1e-12);
    assert_rel_close(nu_cool, 206.660_391_611_847, 1e-12);
}

#[test]
fn dittus_boelter_heating_vs_cooling_ordering() {
    // When Pr > 1 (e.g. water Pr = 7.0), Pr^0.4 > Pr^0.3 => heating Nu > cooling Nu
    for &pr in &[1.5, 7.0, 50.0, 160.0] {
        let nu_heat = nusselt_dittus_boelter(5e4, pr, true).expect("heating");
        let nu_cool = nusselt_dittus_boelter(5e4, pr, false).expect("cooling");
        assert!(
            nu_heat > nu_cool,
            "expected heating Nu ({nu_heat}) > cooling Nu ({nu_cool}) for Pr={pr}"
        );
    }

    // At Pr = 1.0, heating and cooling exponents yield identical Nusselt numbers
    let nu_heat_1 = nusselt_dittus_boelter(5e4, 1.0, true).expect("heating Pr=1");
    let nu_cool_1 = nusselt_dittus_boelter(5e4, 1.0, false).expect("cooling Pr=1");
    assert_rel_close(nu_heat_1, nu_cool_1, 1e-15);

    // When Pr < 1 (e.g. air Pr = 0.7), cooling Nu > heating Nu
    let nu_heat_air = nusselt_dittus_boelter(5e4, 0.7, true).expect("heating air");
    let nu_cool_air = nusselt_dittus_boelter(5e4, 0.7, false).expect("cooling air");
    assert!(nu_cool_air > nu_heat_air);
}

#[test]
fn dittus_boelter_out_of_validity_re() {
    for &bad_re in &[-100.0, 0.0, 2300.0, 9999.999] {
        assert_eq!(
            nusselt_dittus_boelter(bad_re, 1.0, true),
            Err(DimError::OutOfValidity {
                what: "re",
                value: bad_re,
            })
        );
    }
}

#[test]
fn dittus_boelter_out_of_validity_pr() {
    for &bad_pr in &[-1.0, 0.0, 0.599_999, 160.000_001, 500.0] {
        assert_eq!(
            nusselt_dittus_boelter(1e5, bad_pr, false),
            Err(DimError::OutOfValidity {
                what: "pr",
                value: bad_pr,
            })
        );
    }
}

#[test]
fn dittus_boelter_validity_boundaries_inclusive() {
    assert!(nusselt_dittus_boelter(1e4, 0.6, true).is_ok());
    assert!(nusselt_dittus_boelter(1e4, 160.0, false).is_ok());
}

#[test]
fn churchill_bernstein_golden_re_1e4_pr_0_7() {
    // Churchill-Bernstein (1977) at Re = 1e4, Pr = 0.7:
    // Nu = 53.32778867021...
    let nu = nusselt_churchill_bernstein(1e4, 0.7).expect("valid Churchill-Bernstein");
    assert_rel_close(nu, 53.327_788_670_21, 1e-6);
}

#[test]
fn churchill_bernstein_validity_re_pr_threshold() {
    // Exact boundary Re * Pr == 0.2 is invalid (must be strictly > 0.2)
    assert_eq!(
        nusselt_churchill_bernstein(0.4, 0.5),
        Err(DimError::OutOfValidity {
            what: "re_pr",
            value: 0.2,
        })
    );

    // Below threshold
    assert!(matches!(
        nusselt_churchill_bernstein(0.1, 0.7),
        Err(DimError::OutOfValidity { what: "re_pr", .. })
    ));

    // Zero Re gives Re * Pr = 0 <= 0.2
    assert_eq!(
        nusselt_churchill_bernstein(0.0, 0.7),
        Err(DimError::OutOfValidity {
            what: "re_pr",
            value: 0.0,
        })
    );

    // Negative Re rejected
    assert_eq!(
        nusselt_churchill_bernstein(-10.0, 0.7),
        Err(DimError::OutOfValidity {
            what: "re",
            value: -10.0,
        })
    );

    // Just above threshold succeeds
    let nu = nusselt_churchill_bernstein(0.400_001, 0.5).expect("just above Pe=0.2");
    assert!(nu > 0.3 && nu.is_finite());
}

#[test]
fn darcy_laminar_golden_and_validity() {
    assert_rel_close(darcy_laminar(1000.0).expect("Re=1000"), 0.064, 1e-15);
    assert_rel_close(darcy_laminar(1600.0).expect("Re=1600"), 0.04, 1e-15);
    assert_rel_close(
        darcy_laminar(2299.999).expect("Re just under 2300"),
        64.0 / 2299.999,
        1e-15,
    );

    // Re = 2300 and above are outside laminar validity
    assert_eq!(
        darcy_laminar(2300.0),
        Err(DimError::OutOfValidity {
            what: "re",
            value: 2300.0,
        })
    );
    assert_eq!(
        darcy_laminar(4000.0),
        Err(DimError::OutOfValidity {
            what: "re",
            value: 4000.0,
        })
    );

    // Non-positive Re rejected
    assert_eq!(darcy_laminar(0.0), Err(DimError::NonPositive("re")));
    assert_eq!(darcy_laminar(-100.0), Err(DimError::NonPositive("re")));
}

#[test]
fn flow_regime_exact_boundaries_2300_and_4000() {
    // [0, 2300) -> Laminar
    assert_eq!(flow_regime(0.0), Ok(Regime::Laminar));
    assert_eq!(flow_regime(1200.0), Ok(Regime::Laminar));
    assert_eq!(flow_regime(2_299.999_999), Ok(Regime::Laminar));

    // [2300, 4000) -> Transitional
    assert_eq!(flow_regime(2300.0), Ok(Regime::Transitional));
    assert_eq!(flow_regime(3000.0), Ok(Regime::Transitional));
    assert_eq!(flow_regime(3_999.999_999), Ok(Regime::Transitional));

    // [4000, inf) -> Turbulent
    assert_eq!(flow_regime(4000.0), Ok(Regime::Turbulent));
    assert_eq!(flow_regime(1e7), Ok(Regime::Turbulent));
}

#[test]
fn flow_regime_negative_re_out_of_validity() {
    assert_eq!(
        flow_regime(-1e-9),
        Err(DimError::OutOfValidity {
            what: "re",
            value: -1e-9,
        })
    );
    assert_eq!(
        flow_regime(-500.0),
        Err(DimError::OutOfValidity {
            what: "re",
            value: -500.0,
        })
    );
}

#[test]
fn haaland_smooth_pipe_golden_re_1e5() {
    // Smooth pipe (eps/D = 0) at Re = 1e5:
    // Haaland gives f ≈ 0.0178249392 (close to Moody/Colebrook 0.0180)
    let f = haaland_friction(1e5, 0.0).expect("smooth pipe Re=1e5");
    assert!(
        (f - 0.0180).abs() < 3e-4,
        "smooth pipe f at Re=1e5 expected ~0.0180, got {f}"
    );
    assert_rel_close(f, 0.017_824_939_200_764_7, 1e-12);
}

#[test]
fn haaland_rough_pipe_golden_and_boundaries() {
    let f_rough = haaland_friction(1e5, 0.002).expect("rough pipe");
    assert_rel_close(f_rough, 0.024_976_533_916_435_1, 1e-12);

    // Exact boundary values are valid
    assert!(haaland_friction(4000.0, 0.0).is_ok());
    assert!(haaland_friction(4000.0, 0.05).is_ok());
    assert!(haaland_friction(1e8, 0.05).is_ok());
}

#[test]
fn haaland_monotone_decreasing_in_re() {
    let re_values = [4e3, 1e4, 5e4, 1e5, 5e5, 1e6, 1e7];
    for &eps in &[0.0, 1e-5, 1e-3, 1e-2, 0.05] {
        let mut prev = f64::INFINITY;
        for &re in &re_values {
            let f = haaland_friction(re, eps).expect("valid Haaland");
            assert!(
                f < prev,
                "expected Haaland f to strictly decrease with Re at eps/D={eps}: f({re})={f} >= prev={prev}"
            );
            prev = f;
        }
    }
}

#[test]
fn haaland_monotone_increasing_in_roughness() {
    let roughness_values = [0.0, 1e-6, 1e-4, 1e-3, 5e-3, 2e-2, 0.05];
    for &re in &[4e3, 2e4, 1e5, 1e6, 1e7] {
        let mut prev = 0.0;
        for &eps in &roughness_values {
            let f = haaland_friction(re, eps).expect("valid Haaland");
            assert!(
                f > prev,
                "expected Haaland f to strictly increase with roughness at Re={re}: f({eps})={f} <= prev={prev}"
            );
            prev = f;
        }
    }
}

#[test]
fn haaland_out_of_validity_bounds() {
    assert_eq!(
        haaland_friction(3999.999, 0.0),
        Err(DimError::OutOfValidity {
            what: "re",
            value: 3999.999,
        })
    );
    assert_eq!(
        haaland_friction(-100.0, 0.0),
        Err(DimError::OutOfValidity {
            what: "re",
            value: -100.0,
        })
    );
    assert_eq!(
        haaland_friction(1e5, -1e-6),
        Err(DimError::OutOfValidity {
            what: "rel_roughness",
            value: -1e-6,
        })
    );
    assert_eq!(
        haaland_friction(1e5, 0.050_001),
        Err(DimError::OutOfValidity {
            what: "rel_roughness",
            value: 0.050_001,
        })
    );
}

#[test]
fn non_positive_rejected_for_every_property() {
    for &bad in &[0.0, -1.0] {
        // reynolds properties: rho, length, mu
        assert_eq!(
            reynolds(bad, 1.0, 1.0, 1e-3),
            Err(DimError::NonPositive("rho"))
        );
        assert_eq!(
            reynolds(1000.0, 1.0, bad, 1e-3),
            Err(DimError::NonPositive("length"))
        );
        assert_eq!(
            reynolds(1000.0, 1.0, 1.0, bad),
            Err(DimError::NonPositive("mu"))
        );

        // prandtl properties: cp, mu, k
        assert_eq!(
            prandtl(bad, 1.8e-5, 0.026),
            Err(DimError::NonPositive("cp"))
        );
        assert_eq!(
            prandtl(1005.0, bad, 0.026),
            Err(DimError::NonPositive("mu"))
        );
        assert_eq!(
            prandtl(1005.0, 1.8e-5, bad),
            Err(DimError::NonPositive("k"))
        );

        // grashof properties: g, beta, length, nu
        assert_eq!(
            grashof(bad, 3e-3, 10.0, 0.5, 1.5e-5),
            Err(DimError::NonPositive("g"))
        );
        assert_eq!(
            grashof(9.81, bad, 10.0, 0.5, 1.5e-5),
            Err(DimError::NonPositive("beta"))
        );
        assert_eq!(
            grashof(9.81, 3e-3, 10.0, bad, 1.5e-5),
            Err(DimError::NonPositive("length"))
        );
        assert_eq!(
            grashof(9.81, 3e-3, 10.0, 0.5, bad),
            Err(DimError::NonPositive("nu"))
        );

        // pr in rayleigh, peclet, churchill_bernstein
        assert_eq!(rayleigh(1e6, bad), Err(DimError::NonPositive("pr")));
        assert_eq!(peclet(1e4, bad), Err(DimError::NonPositive("pr")));
        assert_eq!(
            nusselt_churchill_bernstein(1e4, bad),
            Err(DimError::NonPositive("pr"))
        );

        // re in darcy_laminar
        assert_eq!(darcy_laminar(bad), Err(DimError::NonPositive("re")));
    }
}

#[test]
fn nan_rejected_across_all_functions() {
    let nan = f64::NAN;

    assert_eq!(reynolds(nan, 1.0, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(reynolds(1.0, nan, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(reynolds(1.0, 1.0, nan, 1.0), Err(DimError::NonFinite));
    assert_eq!(reynolds(1.0, 1.0, 1.0, nan), Err(DimError::NonFinite));

    assert_eq!(prandtl(nan, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(prandtl(1.0, nan, 1.0), Err(DimError::NonFinite));
    assert_eq!(prandtl(1.0, 1.0, nan), Err(DimError::NonFinite));

    assert_eq!(grashof(nan, 1.0, 1.0, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(grashof(1.0, nan, 1.0, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(grashof(1.0, 1.0, nan, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(grashof(1.0, 1.0, 1.0, nan, 1.0), Err(DimError::NonFinite));
    assert_eq!(grashof(1.0, 1.0, 1.0, 1.0, nan), Err(DimError::NonFinite));

    assert_eq!(rayleigh(nan, 0.7), Err(DimError::NonFinite));
    assert_eq!(rayleigh(1e5, nan), Err(DimError::NonFinite));

    assert_eq!(peclet(nan, 0.7), Err(DimError::NonFinite));
    assert_eq!(peclet(1e4, nan), Err(DimError::NonFinite));

    assert_eq!(
        nusselt_dittus_boelter(nan, 0.7, true),
        Err(DimError::NonFinite)
    );
    assert_eq!(
        nusselt_dittus_boelter(1e5, nan, false),
        Err(DimError::NonFinite)
    );

    assert_eq!(
        nusselt_churchill_bernstein(nan, 0.7),
        Err(DimError::NonFinite)
    );
    assert_eq!(
        nusselt_churchill_bernstein(1e4, nan),
        Err(DimError::NonFinite)
    );

    assert_eq!(darcy_laminar(nan), Err(DimError::NonFinite));
    assert_eq!(flow_regime(nan), Err(DimError::NonFinite));

    assert_eq!(haaland_friction(nan, 0.0), Err(DimError::NonFinite));
    assert_eq!(haaland_friction(1e5, nan), Err(DimError::NonFinite));
}

#[test]
fn infinity_and_overflow_rejected_across_all_functions() {
    for &inf in &[f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(reynolds(inf, 1.0, 1.0, 1.0), Err(DimError::NonFinite));
        assert_eq!(reynolds(1.0, inf, 1.0, 1.0), Err(DimError::NonFinite));
        assert_eq!(reynolds(1.0, 1.0, inf, 1.0), Err(DimError::NonFinite));
        assert_eq!(reynolds(1.0, 1.0, 1.0, inf), Err(DimError::NonFinite));

        assert_eq!(prandtl(inf, 1.0, 1.0), Err(DimError::NonFinite));
        assert_eq!(prandtl(1.0, inf, 1.0), Err(DimError::NonFinite));
        assert_eq!(prandtl(1.0, 1.0, inf), Err(DimError::NonFinite));

        assert_eq!(grashof(inf, 1.0, 1.0, 1.0, 1.0), Err(DimError::NonFinite));
        assert_eq!(grashof(1.0, 1.0, inf, 1.0, 1.0), Err(DimError::NonFinite));
        assert_eq!(grashof(1.0, 1.0, 1.0, 1.0, inf), Err(DimError::NonFinite));

        assert_eq!(rayleigh(inf, 0.7), Err(DimError::NonFinite));
        assert_eq!(rayleigh(1e5, inf), Err(DimError::NonFinite));

        assert_eq!(peclet(inf, 0.7), Err(DimError::NonFinite));
        assert_eq!(peclet(1e4, inf), Err(DimError::NonFinite));

        assert_eq!(
            nusselt_dittus_boelter(inf, 0.7, true),
            Err(DimError::NonFinite)
        );
        assert_eq!(
            nusselt_dittus_boelter(1e5, inf, false),
            Err(DimError::NonFinite)
        );

        assert_eq!(
            nusselt_churchill_bernstein(inf, 0.7),
            Err(DimError::NonFinite)
        );
        assert_eq!(
            nusselt_churchill_bernstein(1e4, inf),
            Err(DimError::NonFinite)
        );

        assert_eq!(darcy_laminar(inf), Err(DimError::NonFinite));
        assert_eq!(flow_regime(inf), Err(DimError::NonFinite));

        assert_eq!(haaland_friction(inf, 0.0), Err(DimError::NonFinite));
        assert_eq!(haaland_friction(1e5, inf), Err(DimError::NonFinite));
    }

    // Overflow of finite inputs must also fail closed with NonFinite
    assert_eq!(reynolds(1e200, 1e200, 1.0, 1.0), Err(DimError::NonFinite));
    assert_eq!(
        grashof(9.81, 1.0, 1.0, 1e150, 1.0),
        Err(DimError::NonFinite)
    );
    assert_eq!(rayleigh(1e200, 1e200), Err(DimError::NonFinite));
    assert_eq!(peclet(1e200, 1e200), Err(DimError::NonFinite));
    assert_eq!(darcy_laminar(1e-320), Err(DimError::NonFinite));
}

#[test]
fn error_and_regime_display_and_traits() {
    let e1 = DimError::NonFinite;
    let e2 = DimError::NonPositive("mu");
    let e3 = DimError::OutOfValidity {
        what: "re",
        value: 500.0,
    };

    assert!(!e1.to_string().is_empty());
    assert!(e2.to_string().contains("mu"));
    assert!(e3.to_string().contains("re"));
    assert!(e3.to_string().contains("500"));

    // Ensure DimError implements std::error::Error
    let err_ref: &dyn std::error::Error = &e3;
    assert!(err_ref.source().is_none());

    assert_eq!(Regime::Laminar.to_string(), "laminar");
    assert_eq!(Regime::Transitional.to_string(), "transitional");
    assert_eq!(Regime::Turbulent.to_string(), "turbulent");
}
