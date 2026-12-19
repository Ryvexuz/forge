use fem::{
    FailureCriterion, FemConfig, PrincipalStresses, SafetyFactorReport, StressAnalysisError,
    Tet10Mesh, TetMesh, Vec3, equivalent_stress, evaluate_field_safety,
    evaluate_von_mises_scalar_safety, hydrostatic_stress, principal_stresses, stress_triaxiality,
    tresca_stress, von_mises,
};

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected:.16e}, got {actual:.16e} (diff={:.3e}, tol={tol:.3e})",
        (actual - expected).abs()
    );
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn voigt_to_mat(v: &[f64; 6]) -> [[f64; 3]; 3] {
    let [xx, yy, zz, xy, yz, zx] = *v;
    [[xx, xy, zx], [xy, yy, yz], [zx, yz, zz]]
}

fn mat_vec(a: [[f64; 3]; 3], x: [f64; 3]) -> [f64; 3] {
    [
        a[0][0] * x[0] + a[0][1] * x[1] + a[0][2] * x[2],
        a[1][0] * x[0] + a[1][1] * x[1] + a[1][2] * x[2],
        a[2][0] * x[0] + a[2][1] * x[1] + a[2][2] * x[2],
    ]
}

fn det3(a: [[f64; 3]; 3]) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

fn rotation_matrix(alpha: f64, beta: f64, gamma: f64) -> [[f64; 3]; 3] {
    let (ca, sa) = (alpha.cos(), alpha.sin());
    let (cb, sb) = (beta.cos(), beta.sin());
    let (cg, sg) = (gamma.cos(), gamma.sin());
    // R = Rz(alpha) * Ry(beta) * Rx(gamma)
    [
        [ca * cb, ca * sb * sg - sa * cg, ca * sb * cg + sa * sg],
        [sa * cb, sa * sb * sg + ca * cg, sa * sb * cg - ca * sg],
        [-sb, cb * sg, cb * cg],
    ]
}

fn rotate_diag_to_voigt(r: [[f64; 3]; 3], d: [f64; 3]) -> [f64; 6] {
    let mut a = [[0.0_f64; 3]; 3];
    for (i, row) in a.iter_mut().enumerate() {
        for (j, entry) in row.iter_mut().enumerate() {
            *entry = (0..3).map(|k| r[i][k] * d[k] * r[j][k]).sum();
        }
    }
    [a[0][0], a[1][1], a[2][2], a[0][1], a[1][2], a[0][2]]
}

fn assert_right_handed_orthonormal(dirs: [[f64; 3]; 3], ctx: &str) {
    for (i, di) in dirs.iter().enumerate() {
        for (j, dj) in dirs.iter().enumerate() {
            let want = if i == j { 1.0 } else { 0.0 };
            assert_close(
                dot(*di, *dj),
                want,
                1e-12,
                &format!("{ctx}: dot(d{i}, d{j})"),
            );
        }
    }
    let handedness = dot(cross(dirs[0], dirs[1]), dirs[2]);
    assert_close(handedness, 1.0, 1e-12, &format!("{ctx}: det(directions)"));
}

fn assert_eigenpairs_and_invariants(voigt: &[f64; 6], p: &PrincipalStresses, rel_tol: f64, ctx: &str) {
    assert!(
        p.s1 >= p.s2 && p.s2 >= p.s3,
        "{ctx}: eigenvalues not sorted descending: {:?}",
        (p.s1, p.s2, p.s3)
    );
    assert_right_handed_orthonormal(p.directions, ctx);

    let a = voigt_to_mat(voigt);
    let scale = voigt.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
    let eig_tol = rel_tol * scale.max(1.0);
    let eigvals = [p.s1, p.s2, p.s3];
    for (i, (&s, &v)) in eigvals.iter().zip(&p.directions).enumerate() {
        let av = mat_vec(a, v);
        for k in 0..3 {
            assert_close(
                av[k],
                s * v[k],
                eig_tol,
                &format!("{ctx}: (A*v{i})[{k}] == s{i}*v{i}[{k}]"),
            );
        }
    }

    // Trace invariance: I1 = s1 + s2 + s3 == xx + yy + zz.
    let trace_a = voigt[0] + voigt[1] + voigt[2];
    assert_close(p.s1 + p.s2 + p.s3, trace_a, eig_tol, &format!("{ctx}: trace"));

    // Determinant invariance: I3 = s1 * s2 * s3 == det(A).
    let det_a = det3(a);
    let det_tol = rel_tol * scale.powi(3).max(1.0);
    assert_close(
        p.s1 * p.s2 * p.s3,
        det_a,
        det_tol,
        &format!("{ctx}: determinant"),
    );

    // Second invariant consistency: I2 = s1*s2 + s2*s3 + s3*s1.
    let i2_voigt = voigt[0] * voigt[1] + voigt[1] * voigt[2] + voigt[2] * voigt[0]
        - voigt[3] * voigt[3]
        - voigt[4] * voigt[4]
        - voigt[5] * voigt[5];
    let i2_eig = p.s1 * p.s2 + p.s2 * p.s3 + p.s3 * p.s1;
    let sq_tol = rel_tol * scale.powi(2).max(1.0);
    assert_close(i2_eig, i2_voigt, sq_tol, &format!("{ctx}: I2"));

    // Frobenius norm squared: s1^2 + s2^2 + s3^2 == sum(A_ij^2).
    let frob_a = voigt[0] * voigt[0]
        + voigt[1] * voigt[1]
        + voigt[2] * voigt[2]
        + 2.0 * (voigt[3] * voigt[3] + voigt[4] * voigt[4] + voigt[5] * voigt[5]);
    let frob_eig = p.s1 * p.s1 + p.s2 * p.s2 + p.s3 * p.s3;
    assert_close(frob_eig, frob_a, sq_tol, &format!("{ctx}: Frobenius^2"));
}

#[test]
fn uniaxial_tension_and_compression_all_axes() {
    let sigma = 250.0e6_f64;
    let tol = sigma * 1e-12;

    for (axis, voigt) in [
        ("x", [sigma, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ("y", [0.0, sigma, 0.0, 0.0, 0.0, 0.0]),
        ("z", [0.0, 0.0, sigma, 0.0, 0.0, 0.0]),
    ] {
        let ctx = format!("uniaxial tension {axis}");
        let p = principal_stresses(&voigt).unwrap();
        assert_close(p.s1, sigma, tol, &format!("{ctx}: s1"));
        assert_close(p.s2, 0.0, tol, &format!("{ctx}: s2"));
        assert_close(p.s3, 0.0, tol, &format!("{ctx}: s3"));
        assert_eigenpairs_and_invariants(&voigt, &p, 1e-12, &ctx);

        let vm = equivalent_stress(&voigt, FailureCriterion::VonMises).unwrap();
        let tr = tresca_stress(&voigt).unwrap();
        let mp = equivalent_stress(&voigt, FailureCriterion::MaxPrincipal).unwrap();
        assert_close(vm, sigma, tol, &format!("{ctx}: von_mises"));
        assert_close(vm, von_mises(&voigt), tol, &format!("{ctx}: vm matches elasticity"));
        assert_close(tr, sigma, tol, &format!("{ctx}: tresca"));
        assert_close(
            equivalent_stress(&voigt, FailureCriterion::Tresca).unwrap(),
            tr,
            tol,
            &format!("{ctx}: eq tresca"),
        );
        assert_close(mp, p.s1.abs().max(p.s3.abs()), tol, &format!("{ctx}: max principal"));
        assert_close(mp, sigma, tol, &format!("{ctx}: max principal == sigma"));
        assert_close(hydrostatic_stress(&voigt).unwrap(), sigma / 3.0, tol, &format!("{ctx}: hyd"));
        let triax = stress_triaxiality(&voigt).unwrap().expect("non-zero vm");
        assert_close(triax, 1.0 / 3.0, 1e-12, &format!("{ctx}: triaxiality"));
    }

    // Uniaxial compression along x.
    let comp = [-sigma, 0.0, 0.0, 0.0, 0.0, 0.0];
    let p = principal_stresses(&comp).unwrap();
    assert_close(p.s1, 0.0, tol, "compression: s1");
    assert_close(p.s2, 0.0, tol, "compression: s2");
    assert_close(p.s3, -sigma, tol, "compression: s3");
    assert_eigenpairs_and_invariants(&comp, &p, 1e-12, "uniaxial compression x");
    assert_close(
        equivalent_stress(&comp, FailureCriterion::VonMises).unwrap(),
        sigma,
        tol,
        "compression: von_mises",
    );
    assert_close(tresca_stress(&comp).unwrap(), sigma, tol, "compression: tresca");
    assert_close(
        equivalent_stress(&comp, FailureCriterion::MaxPrincipal).unwrap(),
        sigma,
        tol,
        "compression: max principal |s3|",
    );
    assert_close(
        hydrostatic_stress(&comp).unwrap(),
        -sigma / 3.0,
        tol,
        "compression: hydrostatic",
    );
    let triax = stress_triaxiality(&comp).unwrap().expect("non-zero vm");
    assert_close(triax, -1.0 / 3.0, 1e-12, "compression: triaxiality");
}

#[test]
fn pure_shear_all_planes() {
    let tau = 120.0e6_f64;
    let tol = tau * 1e-12;
    let sqrt3 = 3.0_f64.sqrt();

    for (plane, voigt) in [
        ("xy+", [0.0, 0.0, 0.0, tau, 0.0, 0.0]),
        ("yz+", [0.0, 0.0, 0.0, 0.0, tau, 0.0]),
        ("zx+", [0.0, 0.0, 0.0, 0.0, 0.0, tau]),
        ("xy-", [0.0, 0.0, 0.0, -tau, 0.0, 0.0]),
    ] {
        let ctx = format!("pure shear {plane}");
        let p = principal_stresses(&voigt).unwrap();
        assert_close(p.s1, tau, tol, &format!("{ctx}: s1"));
        assert_close(p.s2, 0.0, tol, &format!("{ctx}: s2"));
        assert_close(p.s3, -tau, tol, &format!("{ctx}: s3"));
        assert_eigenpairs_and_invariants(&voigt, &p, 1e-12, &ctx);

        assert_close(tresca_stress(&voigt).unwrap(), 2.0 * tau, tol, &format!("{ctx}: tresca"));
        assert_close(
            equivalent_stress(&voigt, FailureCriterion::VonMises).unwrap(),
            sqrt3 * tau,
            tol,
            &format!("{ctx}: von_mises"),
        );
        assert_close(
            equivalent_stress(&voigt, FailureCriterion::MaxPrincipal).unwrap(),
            tau,
            tol,
            &format!("{ctx}: max principal"),
        );
        assert_close(hydrostatic_stress(&voigt).unwrap(), 0.0, tol, &format!("{ctx}: hyd"));
        let triax = stress_triaxiality(&voigt).unwrap().expect("non-zero vm");
        assert_close(triax, 0.0, 1e-12, &format!("{ctx}: triaxiality"));
    }
}

#[test]
fn pure_hydrostatic_positive_negative_and_zero() {
    for pressure in [300.0e6_f64, -180.0e6_f64, 0.0] {
        let ctx = format!("hydrostatic {pressure:.1e}");
        let voigt = [pressure, pressure, pressure, 0.0, 0.0, 0.0];
        let tol = pressure.abs().max(1.0) * 1e-12;
        let p = principal_stresses(&voigt).unwrap();
        assert_close(p.s1, pressure, tol, &format!("{ctx}: s1"));
        assert_close(p.s2, pressure, tol, &format!("{ctx}: s2"));
        assert_close(p.s3, pressure, tol, &format!("{ctx}: s3"));
        assert_eigenpairs_and_invariants(&voigt, &p, 1e-12, &ctx);

        assert_close(tresca_stress(&voigt).unwrap(), 0.0, tol, &format!("{ctx}: tresca"));
        assert_close(
            equivalent_stress(&voigt, FailureCriterion::VonMises).unwrap(),
            0.0,
            tol,
            &format!("{ctx}: von_mises"),
        );
        assert_close(
            equivalent_stress(&voigt, FailureCriterion::MaxPrincipal).unwrap(),
            pressure.abs(),
            tol,
            &format!("{ctx}: max principal"),
        );
        assert_close(
            hydrostatic_stress(&voigt).unwrap(),
            pressure,
            tol,
            &format!("{ctx}: hydrostatic"),
        );
        assert_eq!(stress_triaxiality(&voigt).unwrap(), None, "{ctx}: triaxiality");
    }
}

#[test]
fn general_rotated_symmetric_tensors() {
    let cases = [
        ("distinct mixed", [140.0e6, -35.0e6, 20.0e6], (0.47, -0.83, 1.19)),
        ("distinct positive", [500.0e6, 120.0e6, 15.0e6], (2.1, 0.65, -0.92)),
        ("distinct negative", [-10.0e6, -90.0e6, -420.0e6], (-1.3, 0.42, 0.77)),
        ("repeated high", [80.0e6, 80.0e6, -25.0e6], (0.61, 0.94, -0.37)),
        ("repeated low", [110.0e6, -40.0e6, -40.0e6], (-0.75, 1.05, 2.02)),
    ];

    for (name, diag, (a, b, c)) in cases {
        let r = rotation_matrix(a, b, c);
        let voigt = rotate_diag_to_voigt(r, diag);
        let p = principal_stresses(&voigt).unwrap();
        let mut expected = diag;
        expected.sort_by(|x, y| y.partial_cmp(x).unwrap());
        let scale = expected.iter().fold(0.0_f64, |acc, &x| acc.max(x.abs()));
        let tol = scale * 1e-11;

        assert_close(p.s1, expected[0], tol, &format!("{name}: s1"));
        assert_close(p.s2, expected[1], tol, &format!("{name}: s2"));
        assert_close(p.s3, expected[2], tol, &format!("{name}: s3"));
        assert_eigenpairs_and_invariants(&voigt, &p, 1e-11, name);

        let vm = equivalent_stress(&voigt, FailureCriterion::VonMises).unwrap();
        let vm_from_principals = (0.5
            * ((p.s1 - p.s2).powi(2) + (p.s2 - p.s3).powi(2) + (p.s3 - p.s1).powi(2)))
        .sqrt();
        assert_close(vm, vm_from_principals, tol, &format!("{name}: vm principal form"));
        assert_close(vm, von_mises(&voigt), tol, &format!("{name}: vm elasticity form"));

        let tr = tresca_stress(&voigt).unwrap();
        assert_close(tr, expected[0] - expected[2], tol, &format!("{name}: tresca"));
        let mp = equivalent_stress(&voigt, FailureCriterion::MaxPrincipal).unwrap();
        assert_close(
            mp,
            expected[0].abs().max(expected[2].abs()),
            tol,
            &format!("{name}: max principal"),
        );
    }
}

#[test]
fn extreme_magnitude_scaling() {
    let base_diag = [3.0, -1.0, -2.0];
    let r = rotation_matrix(0.55, -0.4, 0.9);
    let base_voigt = rotate_diag_to_voigt(r, base_diag);

    for scale in [1e150_f64, 1e-150_f64, 1e200_f64, 1e-200_f64] {
        let voigt = base_voigt.map(|x| x * scale);
        let p = principal_stresses(&voigt).unwrap();
        assert_close(p.s1, 3.0 * scale, 1e-11 * scale, &format!("scale {scale:e} s1"));
        assert_close(p.s2, -scale, 1e-11 * scale, &format!("scale {scale:e} s2"));
        assert_close(p.s3, -2.0 * scale, 1e-11 * scale, &format!("scale {scale:e} s3"));
        assert_right_handed_orthonormal(p.directions, &format!("scale {scale:e}"));

        let a = voigt_to_mat(&voigt);
        for (i, (&s, &v)) in [p.s1, p.s2, p.s3].iter().zip(&p.directions).enumerate() {
            let av = mat_vec(a, v);
            for k in 0..3 {
                assert_close(
                    av[k],
                    s * v[k],
                    1e-11 * scale,
                    &format!("scale {scale:e} eig {i}[{k}]"),
                );
            }
        }
        assert_close(
            tresca_stress(&voigt).unwrap(),
            5.0 * scale,
            1e-11 * scale,
            &format!("scale {scale:e} tresca"),
        );
        // Hydrostatic stress for [3, -1, -2] is 0, check scaled pure hydrostatic overflow guard too.
        let hyd_voigt = [scale, scale, scale, 0.0, 0.0, 0.0];
        assert_close(
            hydrostatic_stress(&hyd_voigt).unwrap(),
            scale,
            1e-12 * scale,
            &format!("scale {scale:e} hydrostatic"),
        );
    }

    // Hydrostatic sum overflows f64::MAX, fallback per-term / 3.0 stays finite.
    let huge = f64::MAX * 0.5;
    let huge_hyd = [huge, huge, huge, 0.0, 0.0, 0.0];
    let h = hydrostatic_stress(&huge_hyd).unwrap();
    assert!(h.is_finite());
    assert_close(h, huge, huge * 1e-14, "huge hydrostatic fallback");
}

#[test]
fn non_finite_inputs_rejected_by_pointwise_functions() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for idx in 0..6 {
            let mut v = [0.0_f64; 6];
            v[idx] = bad;
            assert_eq!(principal_stresses(&v), Err(StressAnalysisError::NonFiniteStress));
            assert_eq!(hydrostatic_stress(&v), Err(StressAnalysisError::NonFiniteStress));
            assert_eq!(tresca_stress(&v), Err(StressAnalysisError::NonFiniteStress));
            assert_eq!(stress_triaxiality(&v), Err(StressAnalysisError::NonFiniteStress));
            for criterion in [
                FailureCriterion::VonMises,
                FailureCriterion::Tresca,
                FailureCriterion::MaxPrincipal,
            ] {
                assert_eq!(
                    equivalent_stress(&v, criterion),
                    Err(StressAnalysisError::NonFiniteStress)
                );
            }
        }
    }

    // Display and std::error::Error implementations produce non-empty text.
    for err in [
        StressAnalysisError::NonFiniteStress,
        StressAnalysisError::InvalidYieldStrength,
        StressAnalysisError::EmptyField,
    ] {
        let std_err: &dyn std::error::Error = &err;
        assert!(!std_err.to_string().is_empty());
    }
}

#[test]
fn safety_report_error_contracts_and_precedence() {
    let valid_field = [[100.0e6, 0.0, 0.0, 0.0, 0.0, 0.0]];
    let valid_scalar = [100.0e6];

    // Empty slice -> EmptyField (even if yield_pa is also invalid).
    for yield_pa in [250.0e6, 0.0, -1.0, f64::NAN, f64::INFINITY] {
        for criterion in [
            FailureCriterion::VonMises,
            FailureCriterion::Tresca,
            FailureCriterion::MaxPrincipal,
        ] {
            assert_eq!(
                evaluate_field_safety(&[], yield_pa, criterion),
                Err(StressAnalysisError::EmptyField)
            );
        }
        assert_eq!(
            evaluate_von_mises_scalar_safety(&[], yield_pa),
            Err(StressAnalysisError::EmptyField)
        );
    }

    // Invalid yield strength -> InvalidYieldStrength (wins over non-finite stress).
    for bad_yield in [0.0, -1.0, -1e9, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            evaluate_field_safety(&valid_field, bad_yield, FailureCriterion::VonMises),
            Err(StressAnalysisError::InvalidYieldStrength)
        );
        assert_eq!(
            evaluate_field_safety(&[[f64::NAN; 6]], bad_yield, FailureCriterion::Tresca),
            Err(StressAnalysisError::InvalidYieldStrength)
        );
        assert_eq!(
            evaluate_von_mises_scalar_safety(&valid_scalar, bad_yield),
            Err(StressAnalysisError::InvalidYieldStrength)
        );
        assert_eq!(
            evaluate_von_mises_scalar_safety(&[-5.0], bad_yield),
            Err(StressAnalysisError::InvalidYieldStrength)
        );
    }

    // Non-finite stress -> NonFiniteStress.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let field = [[10.0, 0.0, 0.0, 0.0, 0.0, 0.0], [0.0, 0.0, bad, 0.0, 0.0, 0.0]];
        assert_eq!(
            evaluate_field_safety(&field, 250.0e6, FailureCriterion::VonMises),
            Err(StressAnalysisError::NonFiniteStress)
        );
        assert_eq!(
            evaluate_von_mises_scalar_safety(&[10.0, bad], 250.0e6),
            Err(StressAnalysisError::NonFiniteStress)
        );
    }

    // Negative scalar von Mises stress -> NonFiniteStress.
    assert_eq!(
        evaluate_von_mises_scalar_safety(&[100.0, -1e-12, 50.0], 250.0e6),
        Err(StressAnalysisError::NonFiniteStress)
    );
}

#[test]
fn safety_report_zero_stress_and_mixed_field_boundaries() {
    let yield_pa = 200.0e6;
    let zeros = [[0.0; 6]; 4];
    for criterion in [
        FailureCriterion::VonMises,
        FailureCriterion::Tresca,
        FailureCriterion::MaxPrincipal,
    ] {
        let r = evaluate_field_safety(&zeros, yield_pa, criterion).unwrap();
        assert_eq!(
            r,
            SafetyFactorReport {
                criterion,
                yield_strength_pa: yield_pa,
                peak_equivalent_stress_pa: 0.0,
                peak_index: 0,
                min_safety_factor: f64::INFINITY,
                yielding_count: 0,
            }
        );
    }
    assert_eq!(
        evaluate_von_mises_scalar_safety(&[0.0; 4], yield_pa).unwrap(),
        SafetyFactorReport {
            criterion: FailureCriterion::VonMises,
            yield_strength_pa: yield_pa,
            peak_equivalent_stress_pa: 0.0,
            peak_index: 0,
            min_safety_factor: f64::INFINITY,
            yielding_count: 0,
        }
    );

    // Mixed field distinguishing VonMises, Tresca, and MaxPrincipal:
    // [0] zero
    // [1] uniaxial tension = yield_pa -> VM=yield, Tresca=yield, MaxPrincipal=yield (exact boundary)
    // [2] pure shear tau = 0.6 * yield_pa -> VM = 0.6*sqrt(3)*yield (~1.039*yield), Tresca = 1.2*yield, MaxPrincipal = 0.6*yield
    // [3] pure shear tau = 0.6 * yield_pa (tie for peak with [2] -> peak_index must stay 2)
    // [4] uniaxial compression = -1.1 * yield_pa -> VM=1.1*yield, Tresca=1.1*yield, MaxPrincipal=1.1*yield
    let tau = 0.6 * yield_pa;
    let field = [
        [0.0; 6],
        [yield_pa, 0.0, 0.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, tau, 0.0, 0.0],
        [0.0, 0.0, 0.0, 0.0, tau, 0.0],
        [-1.1 * yield_pa, 0.0, 0.0, 0.0, 0.0, 0.0],
    ];

    let vm_r = evaluate_field_safety(&field, yield_pa, FailureCriterion::VonMises).unwrap();
    assert_eq!(vm_r.criterion, FailureCriterion::VonMises);
    assert_eq!(vm_r.peak_index, 4);
    assert_eq!(vm_r.yielding_count, 4); // indices 1, 2, 3, 4
    assert_close(vm_r.peak_equivalent_stress_pa, 1.1 * yield_pa, 1e-6, "vm peak");
    assert_close(vm_r.min_safety_factor, 1.0 / 1.1, 1e-12, "vm sf");

    let tr_r = evaluate_field_safety(&field, yield_pa, FailureCriterion::Tresca).unwrap();
    assert_eq!(tr_r.criterion, FailureCriterion::Tresca);
    assert_eq!(tr_r.peak_index, 2); // first index achieving 1.2 * yield_pa
    assert_eq!(tr_r.yielding_count, 4); // indices 1, 2, 3, 4
    assert_close(tr_r.peak_equivalent_stress_pa, 1.2 * yield_pa, 1e-6, "tresca peak");
    assert_close(tr_r.min_safety_factor, 1.0 / 1.2, 1e-12, "tresca sf");

    let mp_r = evaluate_field_safety(&field, yield_pa, FailureCriterion::MaxPrincipal).unwrap();
    assert_eq!(mp_r.criterion, FailureCriterion::MaxPrincipal);
    assert_eq!(mp_r.peak_index, 4);
    assert_eq!(mp_r.yielding_count, 2); // indices 1 (== yield) and 4 (1.1 * yield); shear is 0.6 * yield
    assert_close(mp_r.peak_equivalent_stress_pa, 1.1 * yield_pa, 1e-6, "mp peak");
    assert_close(mp_r.min_safety_factor, 1.0 / 1.1, 1e-12, "mp sf");

    // Scalar von Mises report matches vector field von Mises report identically.
    let vm_scalars: Vec<f64> = field.iter().map(von_mises).collect();
    let scalar_r = evaluate_von_mises_scalar_safety(&vm_scalars, yield_pa).unwrap();
    assert_eq!(scalar_r, vm_r);
}

#[test]
fn scalar_safety_integrates_with_tet10_solution_vertex_peaks() {
    let cfg = FemConfig::load_from_crate_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mesh = Tet10Mesh::from_linear(&TetMesh::structured_box(2.0, 1.0, 1.0, 2, 1, 1), &cfg).unwrap();
    let (e, nu, tau) = (100.0e9, 0.25, 4.0e6);
    let mut fixed = Vec::new();
    for (i, p) in mesh.nodes().iter().enumerate() {
        if p.x == 0.0 {
            fixed.extend((0..3).map(|j| (3 * i + j, 0.0)));
        }
    }
    let mut loads = mesh
        .face_load(|v| (v.x == 2.0).then_some(Vec3::Y * tau))
        .unwrap();
    loads.extend(
        mesh.face_load(|v| (v.y == 1.0).then_some(Vec3::X * tau))
            .unwrap(),
    );
    loads.extend(
        mesh.face_load(|v| (v.y == 0.0).then_some(Vec3::X * (-tau)))
            .unwrap(),
    );

    let sol = mesh.solve(e, nu, &fixed, &loads, &cfg).unwrap();
    let expected_vm = 3.0_f64.sqrt() * tau;
    let yield_pa = 2.0 * expected_vm;
    let report = evaluate_von_mises_scalar_safety(&sol.vertex_peaks_pa, yield_pa).unwrap();

    assert_eq!(report.criterion, FailureCriterion::VonMises);
    assert_eq!(report.yielding_count, 0);
    assert_close(report.peak_equivalent_stress_pa, expected_vm, expected_vm * 1e-9, "tet10 peak");
    assert_close(report.min_safety_factor, 2.0, 1e-9, "tet10 sf");
}
