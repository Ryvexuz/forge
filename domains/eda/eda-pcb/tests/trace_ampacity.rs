use eda_pcb::trace_ampacity::{
    AmpacityError, Layer, MIL_PER_OZ, Trace, dc_resistance_ohm, max_current, mil_to_mm, mm_to_mil,
    required_width_mil, voltage_drop,
};

fn assert_close_rel(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    let scale = expected.abs().max(1.0);
    assert!(
        diff <= rel_tol * scale,
        "{label}: actual={actual:.15}, expected={expected:.15}, diff={diff:.3e}, rel_tol={rel_tol:.3e}"
    );
}

#[test]
fn mil_per_oz_constant_matches_spec() {
    assert_eq!(MIL_PER_OZ, 1.378);
}

#[test]
fn external_10mil_1oz_10c_golden() {
    let current = max_current(Layer::External, 10.0, 1.0, 10.0).unwrap();
    assert_close_rel(current, 0.885_517_034_662, 1e-10, "external 10mil 1oz 10C");
}

#[test]
fn internal_10mil_1oz_10c_golden() {
    let ext = max_current(Layer::External, 10.0, 1.0, 10.0).unwrap();
    let int = max_current(Layer::Internal, 10.0, 1.0, 10.0).unwrap();
    assert_close_rel(int, 0.442_758_517_331, 1e-10, "internal 10mil 1oz 10C");
    assert_close_rel(int, ext * 0.5, 1e-12, "internal is half of external");
}

#[test]
fn required_width_external_1a_1oz_10c_golden() {
    let width = required_width_mil(Layer::External, 1.0, 1.0, 10.0).unwrap();
    assert_close_rel(
        width,
        11.825_835_520_471,
        1e-10,
        "external width 1A 1oz 10C",
    );
}

#[test]
fn inverse_round_trip_sweep() {
    for &layer in &[Layer::External, Layer::Internal] {
        for &thickness_oz in &[0.5, 1.0, 2.0, 3.0] {
            for &temp_rise_c in &[10.0, 20.0, 45.0, 100.0] {
                for &width_mil in &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0] {
                    let current = max_current(layer, width_mil, thickness_oz, temp_rise_c).unwrap();
                    let recovered =
                        required_width_mil(layer, current, thickness_oz, temp_rise_c).unwrap();
                    let rel_err = (recovered - width_mil).abs() / width_mil;
                    assert!(
                        rel_err < 1e-9,
                        "round-trip failed: layer={layer:?} t={thickness_oz} dT={temp_rise_c} w={width_mil} -> I={current} -> w'={recovered} (rel_err={rel_err:.3e})"
                    );
                }
            }
        }
    }
}

#[test]
fn internal_to_external_width_ratio() {
    let expected_ratio = (0.048_f64 / 0.024_f64).powf(1.0 / 0.725);
    assert_close_rel(expected_ratio, 2.601_439_840_712, 1e-10, "ratio constant");
    for &current_a in &[0.5, 1.0, 3.5, 10.0] {
        for &thickness_oz in &[0.5, 1.0, 2.0] {
            let w_ext = required_width_mil(Layer::External, current_a, thickness_oz, 20.0).unwrap();
            let w_int = required_width_mil(Layer::Internal, current_a, thickness_oz, 20.0).unwrap();
            assert_close_rel(w_int / w_ext, expected_ratio, 1e-12, "int/ext width ratio");
            assert!(w_int > w_ext);
        }
    }
}

#[test]
fn two_oz_halves_required_width() {
    for &layer in &[Layer::External, Layer::Internal] {
        for &current_a in &[0.5, 1.0, 5.0] {
            let w_1oz = required_width_mil(layer, current_a, 1.0, 10.0).unwrap();
            let w_2oz = required_width_mil(layer, current_a, 2.0, 10.0).unwrap();
            assert_close_rel(w_2oz, w_1oz * 0.5, 1e-12, "2oz halves width");
        }
    }
}

#[test]
fn max_current_monotone_in_width() {
    let widths = [1.0, 5.0, 10.0, 20.0, 50.0, 100.0, 250.0];
    for &layer in &[Layer::External, Layer::Internal] {
        let mut prev = 0.0;
        for &w in &widths {
            let i = max_current(layer, w, 1.0, 10.0).unwrap();
            assert!(i > prev, "width={w}: {i} not > {prev}");
            prev = i;
        }
    }
}

#[test]
fn max_current_monotone_in_thickness() {
    let thicknesses = [0.5, 1.0, 1.5, 2.0, 2.5, 3.0];
    for &layer in &[Layer::External, Layer::Internal] {
        let mut prev = 0.0;
        for &t in &thicknesses {
            let i = max_current(layer, 10.0, t, 20.0).unwrap();
            assert!(i > prev, "thickness={t}: {i} not > {prev}");
            prev = i;
        }
    }
}

#[test]
fn max_current_monotone_in_temp_rise() {
    let rises = [10.0, 15.0, 20.0, 40.0, 60.0, 80.0, 100.0];
    for &layer in &[Layer::External, Layer::Internal] {
        let mut prev = 0.0;
        for &dt in &rises {
            let i = max_current(layer, 10.0, 1.0, dt).unwrap();
            assert!(i > prev, "temp_rise={dt}: {i} not > {prev}");
            prev = i;
        }
    }
}

#[test]
fn dc_resistance_100mm_10mil_1oz_at_20c_golden() {
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 1.0,
        length_mm: 100.0,
    };
    let r = dc_resistance_ohm(&trace, 20.0).unwrap();
    assert_close_rel(r, 0.193_919_110_625, 1e-10, "R at 20C");
}

#[test]
fn dc_resistance_temp_coeff_at_70c_and_monotonic() {
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 1.0,
        length_mm: 100.0,
    };
    let r20 = dc_resistance_ohm(&trace, 20.0).unwrap();
    let r70 = dc_resistance_ohm(&trace, 70.0).unwrap();
    assert_close_rel(r70, 0.232_024_215_863, 1e-10, "R at 70C");
    assert_close_rel(r70 / r20, 1.1965, 1e-12, "R70/R20 ratio");

    let temps = [-55.0, 0.0, 20.0, 50.0, 70.0, 125.0, 200.0];
    let mut prev = 0.0;
    for &temp in &temps {
        let r = dc_resistance_ohm(&trace, temp).unwrap();
        assert!(r > prev, "temp={temp}: {r} not > {prev}");
        prev = r;
    }
}

#[test]
fn dc_resistance_linear_in_length() {
    let base = Trace {
        width_mil: 12.0,
        thickness_oz: 1.0,
        length_mm: 25.0,
    };
    let r_base = dc_resistance_ohm(&base, 25.0).unwrap();
    for &factor in &[0.5, 2.0, 3.0, 4.0, 10.0] {
        let scaled = Trace {
            length_mm: base.length_mm * factor,
            ..base
        };
        let r_scaled = dc_resistance_ohm(&scaled, 25.0).unwrap();
        assert_close_rel(r_scaled, r_base * factor, 1e-12, "length linearity");
    }
}

#[test]
fn voltage_drop_equals_i_times_r() {
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 1.0,
        length_mm: 100.0,
    };
    for &temp_c in &[20.0, 70.0] {
        let r = dc_resistance_ohm(&trace, temp_c).unwrap();
        for &current_a in &[0.25, 1.0, 2.0, 5.5] {
            let v = voltage_drop(&trace, current_a, temp_c).unwrap();
            assert_close_rel(v, current_a * r, 1e-12, "V = I * R");
        }
    }
    let v_2a_20c = voltage_drop(&trace, 2.0, 20.0).unwrap();
    assert_close_rel(v_2a_20c, 0.387_838_221_250, 1e-10, "V drop 2A 20C golden");
}

#[test]
fn mil_mm_conversion_round_trip() {
    assert_close_rel(mil_to_mm(10.0), 0.254, 1e-15, "10 mil to mm");
    assert_close_rel(mm_to_mil(0.254), 10.0, 1e-14, "0.254 mm to mil");
    for &mil in &[0.0, 1.0, 6.0, 10.0, 13.78, 100.0, 1000.0] {
        assert_close_rel(mm_to_mil(mil_to_mm(mil)), mil, 1e-14, "mil->mm->mil");
    }
    for &mm in &[0.0, 0.1, 0.254, 1.0, 2.54, 25.4, 100.0] {
        assert_close_rel(mil_to_mm(mm_to_mil(mm)), mm, 1e-14, "mm->mil->mm");
    }
}

#[test]
fn temp_rise_below_10_rejected() {
    assert_eq!(
        max_current(Layer::External, 10.0, 1.0, 9.999),
        Err(AmpacityError::OutOfValidity {
            what: "temp_rise_c",
            value: 9.999,
        })
    );
    assert_eq!(
        required_width_mil(Layer::Internal, 1.0, 1.0, 5.0),
        Err(AmpacityError::OutOfValidity {
            what: "temp_rise_c",
            value: 5.0,
        })
    );
}

#[test]
fn temp_rise_above_100_rejected() {
    assert_eq!(
        max_current(Layer::External, 10.0, 1.0, 100.001),
        Err(AmpacityError::OutOfValidity {
            what: "temp_rise_c",
            value: 100.001,
        })
    );
    assert_eq!(
        required_width_mil(Layer::Internal, 1.0, 1.0, 150.0),
        Err(AmpacityError::OutOfValidity {
            what: "temp_rise_c",
            value: 150.0,
        })
    );
}

#[test]
fn current_above_35a_rejected() {
    assert_eq!(
        required_width_mil(Layer::External, 35.001, 1.0, 20.0),
        Err(AmpacityError::OutOfValidity {
            what: "current_a",
            value: 35.001,
        })
    );
    let err = max_current(Layer::External, 200.0, 3.0, 100.0).unwrap_err();
    match err {
        AmpacityError::OutOfValidity { what, value } => {
            assert_eq!(what, "current_a");
            assert!(value > 35.0);
        }
        other => panic!("expected OutOfValidity(current_a), got {other:?}"),
    }
}

#[test]
fn thickness_out_of_range_rejected() {
    let trace_low = Trace {
        width_mil: 10.0,
        thickness_oz: 0.49,
        length_mm: 50.0,
    };
    let trace_high = Trace {
        width_mil: 10.0,
        thickness_oz: 3.1,
        length_mm: 50.0,
    };
    for &t_bad in &[0.49, 3.1] {
        assert_eq!(
            max_current(Layer::External, 10.0, t_bad, 10.0),
            Err(AmpacityError::OutOfValidity {
                what: "thickness_oz",
                value: t_bad,
            })
        );
        assert_eq!(
            required_width_mil(Layer::Internal, 1.0, t_bad, 10.0),
            Err(AmpacityError::OutOfValidity {
                what: "thickness_oz",
                value: t_bad,
            })
        );
    }
    assert_eq!(
        dc_resistance_ohm(&trace_low, 25.0),
        Err(AmpacityError::OutOfValidity {
            what: "thickness_oz",
            value: 0.49,
        })
    );
    assert_eq!(
        voltage_drop(&trace_high, 1.0, 25.0),
        Err(AmpacityError::OutOfValidity {
            what: "thickness_oz",
            value: 3.1,
        })
    );
}

#[test]
fn temp_c_out_of_range_rejected() {
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 1.0,
        length_mm: 50.0,
    };
    assert_eq!(
        dc_resistance_ohm(&trace, -55.1),
        Err(AmpacityError::OutOfValidity {
            what: "temp_c",
            value: -55.1,
        })
    );
    assert_eq!(
        dc_resistance_ohm(&trace, 200.1),
        Err(AmpacityError::OutOfValidity {
            what: "temp_c",
            value: 200.1,
        })
    );
    assert_eq!(
        voltage_drop(&trace, 1.0, 250.0),
        Err(AmpacityError::OutOfValidity {
            what: "temp_c",
            value: 250.0,
        })
    );
}

#[test]
fn exact_validity_boundaries_succeed() {
    assert!(max_current(Layer::External, 10.0, 0.5, 10.0).is_ok());
    assert!(max_current(Layer::External, 10.0, 3.0, 100.0).is_ok());
    assert!(required_width_mil(Layer::External, 35.0, 1.0, 20.0).is_ok());
    assert!(required_width_mil(Layer::Internal, 35.0, 0.5, 10.0).is_ok());
    assert!(required_width_mil(Layer::Internal, 35.0, 3.0, 100.0).is_ok());
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 0.5,
        length_mm: 10.0,
    };
    assert!(dc_resistance_ohm(&trace, -55.0).is_ok());
    assert!(dc_resistance_ohm(&trace, 200.0).is_ok());
}

#[test]
fn non_positive_fields_rejected() {
    for &bad in &[0.0, -1.0, -0.001] {
        assert_eq!(
            max_current(Layer::External, bad, 1.0, 10.0),
            Err(AmpacityError::NonPositive("width_mil"))
        );
        assert_eq!(
            max_current(Layer::External, 10.0, bad, 10.0),
            Err(AmpacityError::NonPositive("thickness_oz"))
        );
        assert_eq!(
            max_current(Layer::External, 10.0, 1.0, bad),
            Err(AmpacityError::NonPositive("temp_rise_c"))
        );

        assert_eq!(
            required_width_mil(Layer::Internal, bad, 1.0, 10.0),
            Err(AmpacityError::NonPositive("current_a"))
        );
        assert_eq!(
            required_width_mil(Layer::Internal, 1.0, bad, 10.0),
            Err(AmpacityError::NonPositive("thickness_oz"))
        );
        assert_eq!(
            required_width_mil(Layer::Internal, 1.0, 1.0, bad),
            Err(AmpacityError::NonPositive("temp_rise_c"))
        );

        let bad_w = Trace {
            width_mil: bad,
            thickness_oz: 1.0,
            length_mm: 10.0,
        };
        let bad_t = Trace {
            width_mil: 10.0,
            thickness_oz: bad,
            length_mm: 10.0,
        };
        let bad_l = Trace {
            width_mil: 10.0,
            thickness_oz: 1.0,
            length_mm: bad,
        };
        assert_eq!(
            dc_resistance_ohm(&bad_w, 20.0),
            Err(AmpacityError::NonPositive("width_mil"))
        );
        assert_eq!(
            dc_resistance_ohm(&bad_t, 20.0),
            Err(AmpacityError::NonPositive("thickness_oz"))
        );
        assert_eq!(
            dc_resistance_ohm(&bad_l, 20.0),
            Err(AmpacityError::NonPositive("length_mm"))
        );

        let valid = Trace {
            width_mil: 10.0,
            thickness_oz: 1.0,
            length_mm: 10.0,
        };
        assert_eq!(
            voltage_drop(&valid, bad, 20.0),
            Err(AmpacityError::NonPositive("current_a"))
        );
    }
}

#[test]
fn nan_and_inf_inputs_rejected() {
    let trace = Trace {
        width_mil: 10.0,
        thickness_oz: 1.0,
        length_mm: 10.0,
    };
    for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            max_current(Layer::External, bad, 1.0, 10.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            max_current(Layer::External, 10.0, bad, 10.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            max_current(Layer::External, 10.0, 1.0, bad),
            Err(AmpacityError::NonFinite)
        );

        assert_eq!(
            required_width_mil(Layer::Internal, bad, 1.0, 10.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            required_width_mil(Layer::Internal, 1.0, bad, 10.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            required_width_mil(Layer::Internal, 1.0, 1.0, bad),
            Err(AmpacityError::NonFinite)
        );

        let bad_w = Trace {
            width_mil: bad,
            ..trace
        };
        let bad_t = Trace {
            thickness_oz: bad,
            ..trace
        };
        let bad_l = Trace {
            length_mm: bad,
            ..trace
        };
        assert_eq!(
            dc_resistance_ohm(&bad_w, 20.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            dc_resistance_ohm(&bad_t, 20.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            dc_resistance_ohm(&bad_l, 20.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            dc_resistance_ohm(&trace, bad),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            voltage_drop(&trace, bad, 20.0),
            Err(AmpacityError::NonFinite)
        );
        assert_eq!(
            voltage_drop(&trace, 1.0, bad),
            Err(AmpacityError::NonFinite)
        );
    }
}

#[test]
fn extreme_finite_inputs_do_not_panic() {
    assert_eq!(
        max_current(Layer::External, f64::MAX, 1.0, 10.0),
        Err(AmpacityError::NonFinite)
    );
    let huge_len = Trace {
        width_mil: 1e-300,
        thickness_oz: 0.5,
        length_mm: f64::MAX,
    };
    assert_eq!(
        dc_resistance_ohm(&huge_len, 20.0),
        Err(AmpacityError::NonFinite)
    );
    let high_r = Trace {
        width_mil: 1.0,
        thickness_oz: 0.5,
        length_mm: 1000.0,
    };
    assert_eq!(
        voltage_drop(&high_r, f64::MAX, 20.0),
        Err(AmpacityError::NonFinite)
    );
}

#[test]
fn error_display_is_informative() {
    assert!(AmpacityError::NonFinite.to_string().contains("non-finite"));
    assert!(
        AmpacityError::NonPositive("width_mil")
            .to_string()
            .contains("width_mil")
    );
    let out = AmpacityError::OutOfValidity {
        what: "temp_rise_c",
        value: 120.0,
    }
    .to_string();
    assert!(out.contains("temp_rise_c") && out.contains("120"));
}
