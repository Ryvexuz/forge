use std::f64::consts::PI;

use assemblies_drawings::helical_spring::{
    EndType, SpringError, SpringInput, analyze, force_at_deflection, is_buckling_stable,
    shear_stress_mpa,
};

fn base_spring() -> SpringInput {
    SpringInput {
        wire_d_mm: 2.5,
        mean_d_mm: 20.0,
        active_coils: 10.0,
        free_length_mm: 60.0,
        shear_modulus_mpa: 81_000.0,
        end_type: EndType::SquaredGround,
    }
}

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64) {
    let diff = (actual - expected).abs();
    let scale = expected.abs().max(1.0);
    assert!(
        diff <= rel_tol * scale,
        "expected {expected}, got {actual} (abs diff {diff:e}, rel diff {:e}, tol {rel_tol:e})",
        diff / scale
    );
}

#[test]
fn spring_rate_music_wire_example() {
    // G = 81 GPa = 81_000 MPa, d = 2.5 mm, D = 20 mm, Na = 10:
    // k = 81000 * 2.5^4 / (8 * 20^3 * 10) = 3_164_062.5 / 640_000 = 4.94384765625 N/mm.
    let s10 = base_spring();
    let r10 = analyze(&s10).unwrap();
    assert_rel_close(r10.rate_n_per_mm, 4.943_847_656_25, 1e-12);

    // At Na = 20, k is halved to 2.471923828125 N/mm (approx. 2.47 N/mm within 0.5%).
    let s20 = SpringInput {
        active_coils: 20.0,
        free_length_mm: 90.0,
        ..s10
    };
    let r20 = analyze(&s20).unwrap();
    assert_rel_close(r20.rate_n_per_mm, 2.47, 0.005);
}

#[test]
fn wahl_factor_at_index_8() {
    let report = analyze(&base_spring()).unwrap();
    assert_rel_close(report.index, 8.0, 1e-12);
    let expected = 31.0 / 28.0 + 0.615 / 8.0;
    assert_rel_close(report.wahl_factor, expected, 1e-12);
    assert!((report.wahl_factor - 1.184).abs() < 1e-3);
}

#[test]
fn end_type_plain_coils_and_solid_length() {
    let input = SpringInput {
        end_type: EndType::Plain,
        ..base_spring()
    };
    let report = analyze(&input).unwrap();
    assert_rel_close(report.total_coils, 10.0, 1e-12);
    assert_rel_close(report.solid_length_mm, 2.5 * 11.0, 1e-12);
}

#[test]
fn end_type_plain_ground_coils_and_solid_length() {
    let input = SpringInput {
        end_type: EndType::PlainGround,
        ..base_spring()
    };
    let report = analyze(&input).unwrap();
    assert_rel_close(report.total_coils, 11.0, 1e-12);
    assert_rel_close(report.solid_length_mm, 2.5 * 11.0, 1e-12);
}

#[test]
fn end_type_squared_closed_coils_and_solid_length() {
    let input = SpringInput {
        end_type: EndType::SquaredClosed,
        ..base_spring()
    };
    let report = analyze(&input).unwrap();
    assert_rel_close(report.total_coils, 12.0, 1e-12);
    assert_rel_close(report.solid_length_mm, 2.5 * 13.0, 1e-12);
}

#[test]
fn end_type_squared_ground_coils_and_solid_length() {
    let input = SpringInput {
        end_type: EndType::SquaredGround,
        ..base_spring()
    };
    let report = analyze(&input).unwrap();
    assert_rel_close(report.total_coils, 12.0, 1e-12);
    assert_rel_close(report.solid_length_mm, 2.5 * 12.0, 1e-12);
}

#[test]
fn rate_scales_with_wire_diameter_fourth_power() {
    let base = base_spring();
    let r_base = analyze(&base).unwrap();
    for d in [1.5, 2.0, 3.0, 4.0, 5.0] {
        let scaled = SpringInput {
            wire_d_mm: d,
            free_length_mm: 120.0,
            ..base
        };
        let r_scaled = analyze(&scaled).unwrap();
        let ratio = r_scaled.rate_n_per_mm / r_base.rate_n_per_mm;
        let expected = (d / base.wire_d_mm).powi(4);
        assert_rel_close(ratio, expected, 1e-12);
    }
}

#[test]
fn rate_scales_inversely_with_mean_diameter_cubed() {
    let base = base_spring();
    let r_base = analyze(&base).unwrap();
    for mean_d in [10.0, 15.0, 25.0, 30.0, 40.0] {
        let scaled = SpringInput {
            mean_d_mm: mean_d,
            ..base
        };
        let r_scaled = analyze(&scaled).unwrap();
        let ratio = r_scaled.rate_n_per_mm / r_base.rate_n_per_mm;
        let expected = (base.mean_d_mm / mean_d).powi(3);
        assert_rel_close(ratio, expected, 1e-12);
    }
}

#[test]
fn rate_scales_inversely_with_active_coils() {
    let base = base_spring();
    let r_base = analyze(&base).unwrap();
    for na in [4.0, 8.0, 15.0, 20.0, 32.0] {
        let scaled = SpringInput {
            active_coils: na,
            free_length_mm: 150.0,
            ..base
        };
        let r_scaled = analyze(&scaled).unwrap();
        let ratio = r_scaled.rate_n_per_mm / r_base.rate_n_per_mm;
        let expected = base.active_coils / na;
        assert_rel_close(ratio, expected, 1e-12);
    }
}

#[test]
fn wahl_factor_above_one_and_monotonically_decreasing() {
    let mut prev = f64::INFINITY;
    for c_tenths in 30..=160 {
        let c = f64::from(c_tenths) / 10.0;
        let input = SpringInput {
            wire_d_mm: 2.0,
            mean_d_mm: 2.0 * c,
            free_length_mm: 60.0,
            ..base_spring()
        };
        let report = analyze(&input).unwrap();
        assert!(report.wahl_factor > 1.0, "K_w at C={c} must exceed 1.0");
        assert!(
            report.wahl_factor < prev,
            "K_w must strictly decrease with C: at C={c}, {} >= {prev}",
            report.wahl_factor
        );
        prev = report.wahl_factor;
    }
}

#[test]
fn max_deflection_and_slenderness_invariants() {
    for end_type in [
        EndType::Plain,
        EndType::PlainGround,
        EndType::SquaredClosed,
        EndType::SquaredGround,
    ] {
        let input = SpringInput {
            end_type,
            free_length_mm: 85.0,
            ..base_spring()
        };
        let report = analyze(&input).unwrap();
        assert_rel_close(
            report.max_deflection_mm,
            input.free_length_mm - report.solid_length_mm,
            1e-12,
        );
        assert_rel_close(
            report.slenderness,
            input.free_length_mm / input.mean_d_mm,
            1e-12,
        );
    }
}

#[test]
fn shear_stress_matches_analytical_wahl_formula() {
    let input = base_spring();
    let force_n = 120.0;
    let c = input.mean_d_mm / input.wire_d_mm;
    let kw = (4.0 * c - 1.0) / (4.0 * c - 4.0) + 0.615 / c;
    let expected = kw * 8.0 * force_n * input.mean_d_mm / (PI * input.wire_d_mm.powi(3));

    let actual = shear_stress_mpa(&input, force_n).unwrap();
    assert_rel_close(actual, expected, 1e-12);
}

#[test]
fn shear_stress_zero_force_returns_zero() {
    let input = base_spring();
    let s_pos = shear_stress_mpa(&input, 0.0).unwrap();
    let s_neg = shear_stress_mpa(&input, -0.0).unwrap();
    assert_eq!(s_pos.to_bits(), 0.0_f64.to_bits());
    assert_eq!(s_neg.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn shear_stress_negative_force_rejected() {
    let input = base_spring();
    assert_eq!(
        shear_stress_mpa(&input, -1.0),
        Err(SpringError::NonPositive)
    );
    assert_eq!(
        shear_stress_mpa(&input, -1e-12),
        Err(SpringError::NonPositive)
    );
}

#[test]
fn force_at_deflection_linear_and_zero() {
    let report = analyze(&base_spring()).unwrap();
    assert_eq!(force_at_deflection(&report, 0.0).unwrap(), 0.0);
    assert_eq!(force_at_deflection(&report, -0.0).unwrap().to_bits(), 0);

    for x in [1.0, 5.0, 12.5, report.max_deflection_mm] {
        let f = force_at_deflection(&report, x).unwrap();
        assert_rel_close(f, report.rate_n_per_mm * x, 1e-12);
    }

    let f1 = force_at_deflection(&report, 6.0).unwrap();
    let f2 = force_at_deflection(&report, 18.0).unwrap();
    assert_rel_close(f2, 3.0 * f1, 1e-12);
}

#[test]
fn force_at_deflection_beyond_solid_rejected() {
    let report = analyze(&base_spring()).unwrap();
    assert_eq!(
        force_at_deflection(&report, report.max_deflection_mm + 1e-9),
        Err(SpringError::FreeLengthTooShort)
    );
    assert_eq!(
        force_at_deflection(&report, report.max_deflection_mm + 10.0),
        Err(SpringError::FreeLengthTooShort)
    );
}

#[test]
fn force_at_deflection_negative_rejected() {
    let report = analyze(&base_spring()).unwrap();
    assert_eq!(
        force_at_deflection(&report, -0.001),
        Err(SpringError::NonPositive)
    );
}

#[test]
fn buckling_stability_fixed_and_pinned_regimes() {
    // D = 20 mm => pinned limit = 2.63 * 20 = 52.6 mm, fixed limit = 5.26 * 20 = 105.2 mm.
    let short = SpringInput {
        free_length_mm: 52.5,
        ..base_spring()
    };
    assert_eq!(is_buckling_stable(&short, true), Ok(true));
    assert_eq!(is_buckling_stable(&short, false), Ok(true));

    let at_pinned_limit = SpringInput {
        free_length_mm: 52.6,
        ..base_spring()
    };
    assert_eq!(is_buckling_stable(&at_pinned_limit, true), Ok(true));
    assert_eq!(is_buckling_stable(&at_pinned_limit, false), Ok(false));

    let intermediate = SpringInput {
        free_length_mm: 105.1,
        ..base_spring()
    };
    assert_eq!(is_buckling_stable(&intermediate, true), Ok(true));
    assert_eq!(is_buckling_stable(&intermediate, false), Ok(false));

    let at_fixed_limit = SpringInput {
        free_length_mm: 105.2,
        ..base_spring()
    };
    assert_eq!(is_buckling_stable(&at_fixed_limit, true), Ok(false));
    assert_eq!(is_buckling_stable(&at_fixed_limit, false), Ok(false));

    let tall = SpringInput {
        free_length_mm: 150.0,
        ..base_spring()
    };
    assert_eq!(is_buckling_stable(&tall, true), Ok(false));
    assert_eq!(is_buckling_stable(&tall, false), Ok(false));
}

#[test]
fn spring_index_boundaries_accepted_and_rejected() {
    let at_min = SpringInput {
        mean_d_mm: 7.5, // C = 3.0
        ..base_spring()
    };
    assert_rel_close(analyze(&at_min).unwrap().index, 3.0, 1e-12);

    let at_max = SpringInput {
        mean_d_mm: 40.0, // C = 16.0
        ..base_spring()
    };
    assert_rel_close(analyze(&at_max).unwrap().index, 16.0, 1e-12);

    let below_min = SpringInput {
        mean_d_mm: 2.9 * 2.5, // C = 2.9
        ..base_spring()
    };
    assert_eq!(analyze(&below_min), Err(SpringError::IndexOutOfRange));

    let above_max = SpringInput {
        mean_d_mm: 16.1 * 2.5, // C = 16.1
        ..base_spring()
    };
    assert_eq!(analyze(&above_max), Err(SpringError::IndexOutOfRange));
}

#[test]
fn free_length_at_or_below_solid_rejected() {
    // SquaredGround with d=2.5, Na=10 => Nt=12, Ls=30.0 mm.
    let equal = SpringInput {
        free_length_mm: 30.0,
        ..base_spring()
    };
    assert_eq!(analyze(&equal), Err(SpringError::FreeLengthTooShort));

    let shorter = SpringInput {
        free_length_mm: 25.0,
        ..base_spring()
    };
    assert_eq!(analyze(&shorter), Err(SpringError::FreeLengthTooShort));
}

#[test]
fn non_finite_inputs_rejected_everywhere() {
    let base = base_spring();
    let report = analyze(&base).unwrap();

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut s = base;
        s.wire_d_mm = bad;
        assert_eq!(analyze(&s), Err(SpringError::NonFinite));
        assert_eq!(shear_stress_mpa(&s, 10.0), Err(SpringError::NonFinite));
        assert_eq!(is_buckling_stable(&s, true), Err(SpringError::NonFinite));

        s = base;
        s.mean_d_mm = bad;
        assert_eq!(analyze(&s), Err(SpringError::NonFinite));

        s = base;
        s.active_coils = bad;
        assert_eq!(analyze(&s), Err(SpringError::NonFinite));

        s = base;
        s.free_length_mm = bad;
        assert_eq!(analyze(&s), Err(SpringError::NonFinite));

        s = base;
        s.shear_modulus_mpa = bad;
        assert_eq!(analyze(&s), Err(SpringError::NonFinite));

        assert_eq!(shear_stress_mpa(&base, bad), Err(SpringError::NonFinite));
        assert_eq!(
            force_at_deflection(&report, bad),
            Err(SpringError::NonFinite)
        );
    }
}

#[test]
fn non_positive_values_rejected() {
    let base = base_spring();
    for bad in [0.0, -0.0, -1.0] {
        assert_eq!(
            analyze(&SpringInput {
                wire_d_mm: bad,
                ..base
            }),
            Err(SpringError::NonPositive)
        );
        assert_eq!(
            analyze(&SpringInput {
                mean_d_mm: bad,
                ..base
            }),
            Err(SpringError::NonPositive)
        );
        assert_eq!(
            analyze(&SpringInput {
                active_coils: bad,
                ..base
            }),
            Err(SpringError::NonPositive)
        );
        assert_eq!(
            analyze(&SpringInput {
                free_length_mm: bad,
                ..base
            }),
            Err(SpringError::NonPositive)
        );
        assert_eq!(
            analyze(&SpringInput {
                shear_modulus_mpa: bad,
                ..base
            }),
            Err(SpringError::NonPositive)
        );
    }
}

#[test]
fn error_display_and_std_error_impl() {
    for err in [
        SpringError::NonFinite,
        SpringError::NonPositive,
        SpringError::IndexOutOfRange,
        SpringError::FreeLengthTooShort,
    ] {
        assert!(!err.to_string().is_empty());
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn determinism_and_extreme_finite_values_no_panic() {
    let base = base_spring();
    let r0 = analyze(&base).unwrap();
    let s0 = shear_stress_mpa(&base, 75.0).unwrap().to_bits();
    let f0 = force_at_deflection(&r0, 10.0).unwrap().to_bits();
    for _ in 0..10 {
        let r = analyze(&base).unwrap();
        assert_eq!(r.rate_n_per_mm.to_bits(), r0.rate_n_per_mm.to_bits());
        assert_eq!(r.wahl_factor.to_bits(), r0.wahl_factor.to_bits());
        assert_eq!(shear_stress_mpa(&base, 75.0).unwrap().to_bits(), s0);
        assert_eq!(force_at_deflection(&r, 10.0).unwrap().to_bits(), f0);
    }

    let huge = SpringInput {
        wire_d_mm: f64::MAX * 0.01,
        mean_d_mm: f64::MAX * 0.08,
        active_coils: 10.0,
        free_length_mm: f64::MAX * 0.5,
        shear_modulus_mpa: 81_000.0,
        end_type: EndType::Plain,
    };
    assert_eq!(analyze(&huge), Err(SpringError::NonFinite));

    let tiny = SpringInput {
        wire_d_mm: f64::MIN_POSITIVE,
        mean_d_mm: f64::MIN_POSITIVE * 8.0,
        active_coils: 10.0,
        free_length_mm: f64::MIN_POSITIVE * 60.0,
        shear_modulus_mpa: f64::MIN_POSITIVE,
        end_type: EndType::SquaredGround,
    };
    assert_eq!(analyze(&tiny), Err(SpringError::NonPositive));
}
