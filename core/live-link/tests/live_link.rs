use live_link::{FemAnalysisPayload, LiveDocument, LiveLinkError, MaterialSpec};

#[test]
fn cad_to_fem_to_game_preserves_physical_properties_exactly() {
    let mut doc = LiveDocument::new();
    let cad_part = doc
        .publish_cad_part("bracket_01", [0.4, 0.2, 0.1], MaterialSpec::aluminum_6061(), 256, 480)
        .expect("publish cad part");

    let expected_vol = 0.4 * 0.2 * 0.1;
    let expected_mass = expected_vol * 2700.0;
    assert!((cad_part.phys.mass_kg - expected_mass).abs() < 1e-12);

    let after_fem = doc
        .attach_fem_result(
            "bracket_01",
            FemAnalysisPayload {
                max_von_mises_pa: 64.0e6,
                safety_factor: 276.0e6 / 64.0e6,
                max_displacement_m: 1.2e-4,
                natural_freq_hz: 185.5,
            },
        )
        .expect("attach fem result");

    let body = doc.spawn_game_body("bracket_01").expect("spawn game rigid body");
    assert_eq!(body.source_asset, cad_part.asset_id);
    assert!((body.mass_kg - after_fem.phys.mass_kg).abs() < 1e-12);
    for axis in 0..3 {
        assert!((body.inertia_diag[axis] - after_fem.phys.inertia_diag[axis]).abs() < 1e-12);
    }
    assert!((body.friction_coeff - 0.35).abs() < 1e-12);
    assert!((body.restitution_coeff - 0.30).abs() < 1e-12);
    assert!((body.fem_safety_factor.unwrap() - (276.0 / 64.0)).abs() < 1e-9);
    assert_eq!(body.mesh_triangles, 480);
}

#[test]
fn atomic_transaction_rollback_restores_previous_state() {
    let mut doc = LiveDocument::new();
    let orig = doc
        .publish_cad_part("beam", [1.0, 0.1, 0.1], MaterialSpec::structural_steel(), 64, 96)
        .expect("initial beam");

    doc.begin_transaction();
    let edited = doc
        .publish_cad_part("beam", [2.0, 0.2, 0.2], MaterialSpec::aluminum_6061(), 64, 96)
        .expect("edited beam");
    assert!(edited.phys.mass_kg != orig.phys.mass_kg);
    doc.rollback_transaction().expect("rollback");

    let restored = doc.get_part("beam").expect("restored");
    assert_eq!(restored.revision, orig.revision);
    assert!((restored.phys.mass_kg - orig.phys.mass_kg).abs() < 1e-12);
    assert_eq!(restored.phys.material.name, orig.phys.material.name);
}

#[test]
fn rejects_invalid_physical_parameters() {
    let mut doc = LiveDocument::new();
    let mut bad_mat = MaterialSpec::structural_steel();
    bad_mat.poisson_ratio = 0.55;
    let err = doc
        .publish_cad_part("invalid_part", [1.0, 1.0, 1.0], bad_mat, 8, 12)
        .unwrap_err();
    assert!(matches!(err, LiveLinkError::InvalidPhysics(_)));
    assert_eq!(doc.part_count(), 0);
}
