use assemblies_drawings::bolt_preload::{
    MetricThread, PreloadError, PropertyClass, preload_from_torque, proof_load_n,
    recommended_preload_n, tensile_stress_area_mm2, torque_from_preload, utilization,
};

fn thread(nominal_d_mm: f64, pitch_mm: f64) -> MetricThread {
    MetricThread {
        nominal_d_mm,
        pitch_mm,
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
fn stress_area_m6_x_1() {
    let area = tensile_stress_area_mm2(&thread(6.0, 1.0)).unwrap();
    assert!((area - 20.12).abs() < 0.01, "M6x1 area = {area}");
}

#[test]
fn stress_area_m8_x_1_25() {
    let area = tensile_stress_area_mm2(&thread(8.0, 1.25)).unwrap();
    assert!((area - 36.6).abs() < 0.02, "M8x1.25 area = {area}");
}

#[test]
fn stress_area_m10_x_1_5() {
    let area = tensile_stress_area_mm2(&thread(10.0, 1.5)).unwrap();
    assert!((area - 57.99).abs() <= 0.01, "M10x1.5 area = {area}");
    assert!((area - 58.0).abs() <= 0.02, "M10x1.5 area = {area}");
}

#[test]
fn stress_area_m12_x_1_75() {
    let area = tensile_stress_area_mm2(&thread(12.0, 1.75)).unwrap();
    assert!((area - 84.3).abs() < 0.05, "M12x1.75 area = {area}");
}

#[test]
fn stress_area_m16_x_2() {
    let area = tensile_stress_area_mm2(&thread(16.0, 2.0)).unwrap();
    assert!((area - 157.0).abs() < 0.5, "M16x2 area = {area}");
}

#[test]
fn property_class_8_8_proof_strength_split_at_16mm() {
    assert_eq!(PropertyClass::C8_8.proof_strength_mpa(10.0), 580.0);
    assert_eq!(PropertyClass::C8_8.proof_strength_mpa(16.0), 580.0);
    assert_eq!(PropertyClass::C8_8.proof_strength_mpa(16.0001), 600.0);
    assert_eq!(PropertyClass::C8_8.proof_strength_mpa(20.0), 600.0);
    assert_eq!(PropertyClass::C8_8.proof_strength_mpa(30.0), 600.0);

    assert_eq!(PropertyClass::C8_8.yield_strength_mpa(10.0), 640.0);
    assert_eq!(PropertyClass::C8_8.yield_strength_mpa(16.0), 640.0);
    assert_eq!(PropertyClass::C8_8.yield_strength_mpa(16.0001), 660.0);
    assert_eq!(PropertyClass::C8_8.yield_strength_mpa(20.0), 660.0);
}

#[test]
fn property_class_strength_ordering_and_values() {
    for d in [6.0, 10.0, 16.0, 20.0, 30.0] {
        let p88 = PropertyClass::C8_8.proof_strength_mpa(d);
        let p109 = PropertyClass::C10_9.proof_strength_mpa(d);
        let p129 = PropertyClass::C12_9.proof_strength_mpa(d);
        assert_eq!(p109, 830.0);
        assert_eq!(p129, 970.0);
        assert!(p88 < p109 && p109 < p129);

        let y88 = PropertyClass::C8_8.yield_strength_mpa(d);
        let y109 = PropertyClass::C10_9.yield_strength_mpa(d);
        let y129 = PropertyClass::C12_9.yield_strength_mpa(d);
        assert_eq!(y109, 940.0);
        assert_eq!(y129, 1100.0);
        assert!(y88 < y109 && y109 < y129);
        assert!(p88 < y88 && p109 < y109 && p129 < y129);
    }
}

#[test]
fn proof_loads_for_standard_bolts() {
    let m10 = thread(10.0, 1.5);
    let area_m10 = tensile_stress_area_mm2(&m10).unwrap();
    assert_rel_close(
        proof_load_n(&m10, PropertyClass::C8_8).unwrap(),
        area_m10 * 580.0,
        1e-12,
    );
    assert_rel_close(
        proof_load_n(&m10, PropertyClass::C10_9).unwrap(),
        area_m10 * 830.0,
        1e-12,
    );
    assert_rel_close(
        proof_load_n(&m10, PropertyClass::C12_9).unwrap(),
        area_m10 * 970.0,
        1e-12,
    );

    let m20 = thread(20.0, 2.5);
    let area_m20 = tensile_stress_area_mm2(&m20).unwrap();
    assert_rel_close(
        proof_load_n(&m20, PropertyClass::C8_8).unwrap(),
        area_m20 * 600.0,
        1e-12,
    );
}

#[test]
fn proof_load_ordering_across_classes() {
    for t in [
        thread(6.0, 1.0),
        thread(10.0, 1.5),
        thread(16.0, 2.0),
        thread(20.0, 2.5),
    ] {
        let f88 = proof_load_n(&t, PropertyClass::C8_8).unwrap();
        let f109 = proof_load_n(&t, PropertyClass::C10_9).unwrap();
        let f129 = proof_load_n(&t, PropertyClass::C12_9).unwrap();
        assert!(f88 < f109 && f109 < f129);
    }
}

#[test]
fn preload_from_torque_known_m10_example() {
    let force_n = preload_from_torque(50.0, 10.0, 0.2).unwrap();
    assert_rel_close(force_n, 25_000.0, 1e-12);
}

#[test]
fn torque_preload_torque_round_trip() {
    for d in [6.0, 8.0, 10.0, 12.0, 16.0, 24.0] {
        for k in [0.05, 0.12, 0.2, 0.35, 0.5] {
            for t_nm in [1.5, 25.0, 50.0, 400.0] {
                let f = preload_from_torque(t_nm, d, k).unwrap();
                let t_back = torque_from_preload(f, d, k).unwrap();
                assert_rel_close(t_back, t_nm, 1e-12);
            }
        }
    }
}

#[test]
fn preload_torque_preload_round_trip() {
    for d in [6.0, 10.0, 16.0, 20.0] {
        for k in [0.05, 0.18, 0.2, 0.5] {
            for force in [500.0, 25_000.0, 150_000.0] {
                let t_nm = torque_from_preload(force, d, k).unwrap();
                let f_back = preload_from_torque(t_nm, d, k).unwrap();
                assert_rel_close(f_back, force, 1e-12);
            }
        }
    }
}

#[test]
fn preload_is_linear_in_torque() {
    let base = preload_from_torque(25.0, 10.0, 0.2).unwrap();
    for factor in [0.5, 2.0, 3.7, 10.0] {
        let scaled = preload_from_torque(25.0 * factor, 10.0, 0.2).unwrap();
        assert_rel_close(scaled, base * factor, 1e-12);
    }
}

#[test]
fn preload_is_inversely_proportional_to_nut_factor() {
    let base_k = 0.1;
    let base = preload_from_torque(60.0, 12.0, base_k).unwrap();
    for factor in [0.5, 1.5, 2.0, 4.0, 5.0] {
        let k = base_k * factor;
        let scaled = preload_from_torque(60.0, 12.0, k).unwrap();
        assert_rel_close(scaled, base / factor, 1e-12);
    }
}

#[test]
fn utilization_recommended_preload_round_trip() {
    let classes = [
        PropertyClass::C8_8,
        PropertyClass::C10_9,
        PropertyClass::C12_9,
    ];
    let threads = [thread(6.0, 1.0), thread(10.0, 1.5), thread(20.0, 2.5)];
    let utils = [0.05, 0.5, 0.75, 0.9, 1.0];

    for t in threads {
        for c in classes {
            for u in utils {
                let f_rec = recommended_preload_n(&t, c, u).unwrap();
                let u_back = utilization(f_rec, &t, c).unwrap();
                assert_rel_close(u_back, u, 1e-12);
            }
        }
    }
}

#[test]
fn utilization_reports_overtightened_above_one() {
    let m10 = thread(10.0, 1.5);
    let proof = proof_load_n(&m10, PropertyClass::C8_8).unwrap();
    let u = utilization(proof * 1.25, &m10, PropertyClass::C8_8).unwrap();
    assert_rel_close(u, 1.25, 1e-12);
}

#[test]
fn error_non_finite_all_functions() {
    let m10 = thread(10.0, 1.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            tensile_stress_area_mm2(&thread(bad, 1.5)),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            tensile_stress_area_mm2(&thread(10.0, bad)),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            preload_from_torque(bad, 10.0, 0.2),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            preload_from_torque(50.0, bad, 0.2),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            preload_from_torque(50.0, 10.0, bad),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            torque_from_preload(bad, 10.0, 0.2),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            torque_from_preload(1000.0, bad, 0.2),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            torque_from_preload(1000.0, 10.0, bad),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            proof_load_n(&thread(bad, 1.5), PropertyClass::C8_8),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            recommended_preload_n(&m10, PropertyClass::C8_8, bad),
            Err(PreloadError::NonFinite)
        );
        assert_eq!(
            utilization(bad, &m10, PropertyClass::C8_8),
            Err(PreloadError::NonFinite)
        );
    }
}

#[test]
fn error_non_positive_reports_field_name() {
    let m10 = thread(10.0, 1.5);
    for bad in [0.0, -0.0, -1.0] {
        assert_eq!(
            tensile_stress_area_mm2(&thread(bad, 1.5)),
            Err(PreloadError::NonPositive("nominal_d_mm"))
        );
        assert_eq!(
            tensile_stress_area_mm2(&thread(10.0, bad)),
            Err(PreloadError::NonPositive("pitch_mm"))
        );
        assert_eq!(
            preload_from_torque(bad, 10.0, 0.2),
            Err(PreloadError::NonPositive("torque_nm"))
        );
        assert_eq!(
            preload_from_torque(50.0, bad, 0.2),
            Err(PreloadError::NonPositive("d_mm"))
        );
        assert_eq!(
            preload_from_torque(50.0, 10.0, bad),
            Err(PreloadError::NonPositive("k"))
        );
        assert_eq!(
            torque_from_preload(bad, 10.0, 0.2),
            Err(PreloadError::NonPositive("force_n"))
        );
        assert_eq!(
            torque_from_preload(1000.0, bad, 0.2),
            Err(PreloadError::NonPositive("d_mm"))
        );
        assert_eq!(
            torque_from_preload(1000.0, 10.0, bad),
            Err(PreloadError::NonPositive("k"))
        );
        assert_eq!(
            utilization(bad, &m10, PropertyClass::C10_9),
            Err(PreloadError::NonPositive("force_n"))
        );
    }
}

#[test]
fn error_pitch_too_large() {
    assert_eq!(
        tensile_stress_area_mm2(&thread(10.0, 5.0)),
        Err(PreloadError::PitchTooLarge)
    );
    assert_eq!(
        tensile_stress_area_mm2(&thread(10.0, 6.0)),
        Err(PreloadError::PitchTooLarge)
    );
    assert!(tensile_stress_area_mm2(&thread(10.0, 4.999)).is_ok());
}

#[test]
fn error_nut_factor_out_of_range() {
    for bad_k in [0.001, 0.0499999, 0.5000001, 1.0] {
        assert_eq!(
            preload_from_torque(50.0, 10.0, bad_k),
            Err(PreloadError::NutFactorOutOfRange)
        );
        assert_eq!(
            torque_from_preload(25_000.0, 10.0, bad_k),
            Err(PreloadError::NutFactorOutOfRange)
        );
    }
    assert!(preload_from_torque(50.0, 10.0, 0.05).is_ok());
    assert!(preload_from_torque(50.0, 10.0, 0.5).is_ok());
}

#[test]
fn error_utilization_out_of_range() {
    let m10 = thread(10.0, 1.5);
    for bad_u in [0.0, -0.0, -0.5, 1.0 + 1e-12, 2.0] {
        assert_eq!(
            recommended_preload_n(&m10, PropertyClass::C10_9, bad_u),
            Err(PreloadError::UtilizationOutOfRange)
        );
    }
    assert!(recommended_preload_n(&m10, PropertyClass::C10_9, 1.0).is_ok());
    assert!(recommended_preload_n(&m10, PropertyClass::C10_9, 1e-6).is_ok());
}

#[test]
fn error_display_and_std_error_impl() {
    let errors = [
        PreloadError::NonFinite,
        PreloadError::NonPositive("d_mm"),
        PreloadError::PitchTooLarge,
        PreloadError::NutFactorOutOfRange,
        PreloadError::UtilizationOutOfRange,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
    assert!(
        PreloadError::NonPositive("d_mm")
            .to_string()
            .contains("d_mm")
    );
}

#[test]
fn determinism_across_repeated_calls() {
    let m12 = thread(12.0, 1.75);
    let area0 = tensile_stress_area_mm2(&m12).unwrap().to_bits();
    let proof0 = proof_load_n(&m12, PropertyClass::C12_9).unwrap().to_bits();
    let rec0 = recommended_preload_n(&m12, PropertyClass::C12_9, 0.75)
        .unwrap()
        .to_bits();
    let force0 = preload_from_torque(120.0, 12.0, 0.18).unwrap().to_bits();
    let torque0 = torque_from_preload(55_000.0, 12.0, 0.18).unwrap().to_bits();
    let util0 = utilization(55_000.0, &m12, PropertyClass::C12_9)
        .unwrap()
        .to_bits();

    for _ in 0..10 {
        assert_eq!(tensile_stress_area_mm2(&m12).unwrap().to_bits(), area0);
        assert_eq!(
            proof_load_n(&m12, PropertyClass::C12_9).unwrap().to_bits(),
            proof0
        );
        assert_eq!(
            recommended_preload_n(&m12, PropertyClass::C12_9, 0.75)
                .unwrap()
                .to_bits(),
            rec0
        );
        assert_eq!(
            preload_from_torque(120.0, 12.0, 0.18).unwrap().to_bits(),
            force0
        );
        assert_eq!(
            torque_from_preload(55_000.0, 12.0, 0.18).unwrap().to_bits(),
            torque0
        );
        assert_eq!(
            utilization(55_000.0, &m12, PropertyClass::C12_9)
                .unwrap()
                .to_bits(),
            util0
        );
    }
}

#[test]
fn no_panics_on_extreme_finite_values() {
    let huge_thread = thread(f64::MAX, f64::MAX * 0.25);
    assert_eq!(
        tensile_stress_area_mm2(&huge_thread),
        Err(PreloadError::NonFinite)
    );
    assert_eq!(
        proof_load_n(&huge_thread, PropertyClass::C12_9),
        Err(PreloadError::NonFinite)
    );

    let tiny_thread = thread(f64::MIN_POSITIVE, f64::MIN_POSITIVE * 0.25);
    assert!(matches!(
        tensile_stress_area_mm2(&tiny_thread),
        Err(PreloadError::NonPositive(_))
    ));

    assert_eq!(
        preload_from_torque(f64::MAX, 10.0, 0.2),
        Err(PreloadError::NonFinite)
    );
    assert_eq!(
        torque_from_preload(f64::MAX, 10_000.0, 0.5),
        Err(PreloadError::NonFinite)
    );

    let m10 = thread(10.0, 1.5);
    let u = utilization(f64::MAX, &m10, PropertyClass::C8_8).unwrap();
    assert!(u.is_finite());
}
