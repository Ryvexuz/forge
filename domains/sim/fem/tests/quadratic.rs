use fem::{FemConfig, SolverError, Tet10Mesh, TetMesh, Vec3};

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn quadratic_bending_reproduces_the_full_three_dimensional_field() {
    let cfg = config();
    let (l, h, b, e) = (2., 0.14, 0.10, 200e9);
    for (nx, nu, kappa) in [(2, 0., 0.002), (4, 0.3, -0.004), (3, -0.2, 0.003)] {
        let mesh =
            Tet10Mesh::from_linear(&TetMesh::structured_box(l, h, b, nx, 2, 2), &cfg).unwrap();
        // Exact pure bending. The free sides carry no traction. On the left
        // prescribe the Poisson warping, on the right apply only a moment.
        let exact = |v: Vec3| {
            let (x, y, z) = (v.x, v.y - h / 2., v.z - b / 2.);
            [
                -kappa * x * y,
                kappa * (x * x + nu * (y * y - z * z)) / 2.,
                kappa * nu * y * z,
            ]
        };
        let mut bcs = vec![];
        for (i, &v) in mesh.nodes().iter().enumerate() {
            if v.x == 0. {
                for (j, val) in exact(v).into_iter().enumerate() {
                    bcs.push((3 * i + j, val));
                }
            }
        }
        let loads = mesh
            .face_load(|v| (v.x == l).then(|| Vec3::X * (-e * kappa * (v.y - h / 2.))))
            .unwrap();
        let net = loads.iter().map(|(_, f)| f.x).sum::<f64>();
        let moment = loads
            .iter()
            .map(|&(i, f)| -(mesh.nodes()[i].y - h / 2.) * f.x)
            .sum::<f64>();
        assert!(net.abs() < 1e-8);
        assert!((moment / (e * kappa * b * h.powi(3) / 12.) - 1.).abs() < 1e-12);
        let r = mesh.solve(e, nu, &bcs, &loads, &cfg).unwrap();
        let peak = e * kappa.abs() * h / 2.;
        assert!((r.max_von_mises_pa / peak - 1.).abs() < 1e-7);
        // A linear through-thickness stress has RMS equal to peak / sqrt(3).
        assert!((r.rms_von_mises_pa * 3.0_f64.sqrt() / peak - 1.).abs() < 1e-7);
        let fixed_moment = bcs
            .iter()
            .zip(&r.reactions_n)
            .filter(|((d, _), _)| d % 3 == 0)
            .map(|(&(d, _), &f)| -(mesh.nodes()[d / 3].y - h / 2.) * f)
            .sum::<f64>();
        assert!((fixed_moment / moment + 1.).abs() < 1e-7);
        for (i, stress) in r.vertex_peaks_pa.iter().enumerate() {
            let expected = e * kappa.abs() * (mesh.nodes()[i].y - h / 2.).abs();
            assert!((stress - expected).abs() < peak * 1e-7);
        }
        for (i, &p) in mesh.nodes().iter().enumerate() {
            for (j, want) in exact(p).into_iter().enumerate() {
                let got = r.displacements[3 * i + j];
                assert!(
                    (got - want).abs() < 1e-10,
                    "node {i} axis {j}, {got} vs {want}"
                );
            }
        }
    }
}

#[test]
fn constant_shear_has_the_expected_stress_and_displacement() {
    let cfg = config();
    let mesh = Tet10Mesh::from_linear(&TetMesh::structured_box(2., 1., 1., 2, 1, 1), &cfg).unwrap();
    let (e, nu, tau) = (100e9, 0.25, 4e6);
    let gamma = tau * 2. * (1. + nu) / e;
    let mut fixed = vec![];
    for (i, p) in mesh.nodes().iter().enumerate() {
        if p.x == 0. {
            fixed.extend((0..3).map(|j| (3 * i + j, 0.)));
        }
    }
    let mut f = mesh
        .face_load(|v| (v.x == 2.).then_some(Vec3::Y * tau))
        .unwrap();
    f.extend(
        mesh.face_load(|v| (v.y == 1.).then_some(Vec3::X * tau))
            .unwrap(),
    );
    f.extend(
        mesh.face_load(|v| (v.y == 0.).then_some(Vec3::X * (-tau)))
            .unwrap(),
    );
    let r = mesh.solve(e, nu, &fixed, &f, &cfg).unwrap();
    assert!((r.max_von_mises_pa / tau - 3.0_f64.sqrt()).abs() < 1e-9);
    assert!((r.rms_von_mises_pa / tau - 3.0_f64.sqrt()).abs() < 1e-9);
    for (i, p) in mesh.nodes().iter().enumerate() {
        assert!((r.displacements[3 * i + 1] - gamma * p.x).abs() < 1e-12);
        assert!(r.displacements[3 * i].abs() < 1e-12);
        assert!(r.displacements[3 * i + 2].abs() < 1e-12);
    }
}

#[test]
fn shared_edges_and_consistent_traction_preserve_resultant_and_centroid() {
    let cfg = config();
    let linear = TetMesh::structured_box(2., 0.5, 0.25, 2, 1, 1);
    let mesh = Tet10Mesh::from_linear(&linear, &cfg).unwrap();
    // Twelve vertices, twenty grid edges and eleven face diagonals.
    assert_eq!(mesh.nodes().len(), 43);
    assert_eq!(&mesh.nodes()[..12], linear.nodes.as_slice());
    // Selecting the internal section would double the load.
    assert!(mesh.face_load(|p| (p.x == 1.).then_some(Vec3::Y)).is_err());
    let edge = mesh.midpoint(1, 4).unwrap();
    assert_eq!(mesh.midpoint(4, 1), Some(edge));
    assert_eq!(mesh.nodes()[edge], Vec3::new(1., 0.25, 0.));
    let loads = mesh
        .face_load(|v| (v.x == 2.).then_some(Vec3::Y * (-800.)))
        .unwrap();
    let mut resultant = 0.;
    let mut moment = Vec3::ZERO;
    for (id, f) in loads {
        if id < 12 {
            assert_eq!(f, Vec3::ZERO);
        }
        resultant += f.y;
        moment += mesh.nodes()[id].cross(f);
    }
    assert!((resultant + 100.).abs() < 1e-11);
    assert!((moment - Vec3::new(12.5, 0., -200.)).length() < 1e-11);
}

#[test]
fn malformed_tets_and_over_budget_enrichment_are_rejected() {
    let mut cfg = config();
    let linear = TetMesh::structured_box(1., 1., 1., 1, 1, 1);
    let mesh = Tet10Mesh::from_linear(&linear, &cfg).unwrap();
    assert!(mesh.face_load(|_| None).is_err());
    assert!(mesh.face_load(|_| Some(Vec3::X)).is_err());
    assert!(mesh.solve(1e9, 0.5, &[], &[], &cfg).is_err());
    assert!(
        mesh.solve(1e9, 0.3, &[], &[(mesh.nodes().len(), Vec3::X)], &cfg)
            .is_err()
    );
    assert!(
        mesh.solve(1e9, 0.3, &[], &[(0, Vec3::X * f64::NAN)], &cfg)
            .is_err()
    );
    let mut bad = linear.clone();
    bad.tets[0][0] = usize::MAX;
    assert!(Tet10Mesh::from_linear(&bad, &cfg).is_err());
    bad = linear.clone();
    bad.tets[0].swap(1, 2);
    assert!(Tet10Mesh::from_linear(&bad, &cfg).is_err());
    bad = linear.clone();
    bad.tets[0][1] = bad.tets[0][2];
    assert!(Tet10Mesh::from_linear(&bad, &cfg).is_err());
    cfg.max_dofs = 3 * mesh.nodes().len() - 1;
    assert!(matches!(
        Tet10Mesh::from_linear(&linear, &cfg),
        Err(SolverError::DofLimitExceeded)
    ));
    assert!(matches!(
        mesh.solve(1e9, 0.3, &[], &[], &cfg),
        Err(SolverError::DofLimitExceeded)
    ));
}

#[test]
fn reactions_include_loads_applied_directly_to_fixed_dofs() {
    let cfg = config();
    let solid =
        Tet10Mesh::from_linear(&TetMesh::structured_box(1., 1., 1., 1, 1, 1), &cfg).unwrap();
    let mut fixed = Vec::new();
    for (id, v) in solid.nodes().iter().enumerate() {
        if v.x == 0. {
            fixed.extend((0..3).map(|j| (3 * id + j, 0.)));
        }
    }
    let r = solid
        .solve(200e9, 0.3, &fixed, &[(0, Vec3::Y * (-42.))], &cfg)
        .unwrap();
    assert_eq!(r.reactions_n[1], 42.);
    assert_eq!(r.reactions_n.iter().map(|f| f.abs()).sum::<f64>(), 42.);
    assert_eq!(r.rms_von_mises_pa, 0.);
    fixed.push(fixed[0]);
    assert!(solid.solve(200e9, 0.3, &fixed, &[], &cfg).is_err());
}
