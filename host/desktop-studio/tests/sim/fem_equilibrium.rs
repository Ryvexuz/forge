//! Public CAD revision, equilibrium and mesh-comparison boundary.
use desktop_studio::{
    capability_pipeline::{
        check_cad_fem_mesh, execute_real_cad_solid, execute_real_fem_solve_with_spec,
    },
    studio_shell::{CadStudioState, SimStudioState},
};
use foundation::json::{JsonValue as Json, parse_json};
use live_link::{LiveDocument, MaterialSpec, SpatialFrame};
use std::collections::BTreeMap;

fn vector(data: &BTreeMap<String, Json>, field: &str, expected: [f64; 3]) {
    let values = data[field].as_array().unwrap();
    assert_eq!(values.len(), 3);
    for (value, target) in values.iter().zip(expected) {
        assert!(
            (value.as_f64().unwrap() - target).abs() < 1e-4,
            "{field}: {value:?} vs {target}"
        );
    }
}

#[test]
fn combined_cad_load_balances_on_both_meshes_and_tracks_yield_only_edits() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState {
        load_kn: 8.,
        preset_idx: 2,
        ..Default::default()
    };
    let mut material = MaterialSpec::aluminum_6061();
    material.yield_strength_pa = 215e6;
    let dims_mm = [1500., 80., 200.];
    let original = doc
        .publish_cad_part_in_frame(
            "alloy",
            dims_mm,
            SpatialFrame::cad_brep(),
            material.clone(),
            8,
            12,
        )
        .unwrap();
    let study = check_cad_fem_mesh(&mut sim, &mut doc, &original).unwrap();
    let part = doc.verified_part("alloy").unwrap().clone();
    let old_body = doc.spawn_bound_game_body("alloy").unwrap();
    let raw = &doc.db.get_by_uri(&study.asset_uri).unwrap().payload;
    let json = parse_json(std::str::from_utf8(raw).unwrap()).unwrap();
    let data = json.as_object().unwrap();
    assert_eq!(data["part_revision"].as_u64(), Some(part.revision));
    assert_eq!(
        data["source_sha256"].as_str(),
        Some(original.source.payload_sha256.as_str())
    );
    assert_eq!(data["source_unit"].as_str(), Some("mm"));
    assert_eq!(data["unit"].as_str(), Some("m"));
    vector(data, "dims_m", [1.5, 0.2, 0.08]);
    for key in [
        "stress_verified",
        "safety_factor_verified",
        "mesh_convergence_verified",
    ] {
        assert_eq!(data[key], Json::Bool(false));
    }
    assert_eq!(
        data["safety_factor_basis"].as_str(),
        Some("yield_over_preview_peak")
    );
    let fine = data["refinement"].as_object().unwrap();
    for level in [data, fine] {
        // Combined load acts through (1.5, 0.1, 0.04) m. Keep the axial
        // contribution to Mz and the offset about y.
        vector(level, "applied_force_n", [-2000., -4000., 0.]);
        vector(
            level,
            "applied_moment_about_origin_nm",
            [160., -80., -5800.],
        );
        vector(level, "left_reaction_n", [2000., 4000., 0.]);
        vector(level, "right_reaction_n", [0.; 3]);
        vector(
            level,
            "reaction_moment_about_origin_nm",
            [-160., 80., 5800.],
        );
        vector(level, "force_residual_n", [0.; 3]);
        vector(level, "moment_residual_nm", [0.; 3]);
    }
    for (field, change) in [
        ("max_abs_y_m", "max_y_change_pct"),
        ("loaded_mean_deflection_m", "loaded_mean_change_pct"),
        ("max_von_mises_pa", "peak_change_pct"),
        ("rms_von_mises_pa", "rms_change_pct"),
    ] {
        let base = data[field].as_f64().unwrap();
        let refined = fine[field].as_f64().unwrap();
        let pct = fine[change].as_f64().unwrap();
        assert!(base > 0. && refined > 0.);
        assert!((base * (1. + pct / 100.) - refined).abs() < 1e-9 * refined);
        println!("combined {field} base={base:e} fine={refined:e} pct={pct:e}");
    }
    assert!((study.max_von_mises_pa * study.safety_factor.unwrap() / 215e6 - 1.).abs() < 1e-10);
    let count = sim.solve_count;
    assert!(check_cad_fem_mesh(&mut sim, &mut doc, &original).is_err());
    assert_eq!(doc.get_part("alloy"), Some(&part));
    let mut wrong = part.fem.clone().unwrap();
    wrong.safety_factor = Some(study.safety_factor.unwrap() * 1.1);
    assert!(
        doc.attach_fem_study_at(&part, wrong, "bad", "none")
            .is_err()
    );
    assert_eq!(doc.get_part("alloy"), Some(&part));
    for invalid in [0., -1., f64::NAN, f64::INFINITY] {
        material.yield_strength_pa = invalid;
        assert!(
            doc.publish_cad_part_in_frame(
                "alloy",
                dims_mm,
                SpatialFrame::cad_brep(),
                material.clone(),
                8,
                12
            )
            .is_err()
        );
        doc.validate_game_body(&old_body).unwrap();
    }
    material.yield_strength_pa = 430e6;
    let edited = doc
        .publish_cad_part_in_frame(
            "alloy",
            dims_mm,
            SpatialFrame::cad_brep(),
            material.clone(),
            8,
            12,
        )
        .unwrap();
    assert_ne!(part.source, edited.source);
    assert!(edited.fem.is_none() && edited.fem_asset.is_none());
    assert!(doc.validate_game_body(&old_body).is_err());
    assert!(check_cad_fem_mesh(&mut sim, &mut doc, &part).is_err());
    assert_eq!(doc.get_part("alloy"), Some(&edited));
    assert_eq!(sim.solve_count, count);
    let next = execute_real_fem_solve_with_spec(
        &mut sim,
        &mut doc,
        "alloy",
        edited.dimensions_m,
        &material,
    )
    .unwrap();
    assert!((next.max_von_mises_pa / study.max_von_mises_pa - 1.).abs() < 1e-10);
    assert!((next.safety_factor.unwrap() / study.safety_factor.unwrap() - 2.).abs() < 1e-10);
}

#[test]
fn mesh_comparison_refuses_unbound_bounds_and_a_real_fillet() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let alloy = MaterialSpec::aluminum_6061();
    let proxy = doc
        .publish_cad_part("proxy", [1., 0.1, 0.2], alloy.clone(), 12, 20)
        .unwrap();
    let cad = execute_real_cad_solid(&mut CadStudioState::default(), &mut doc, alloy).unwrap();
    assert!(cad.face_count > 6);
    let fillet = doc.get_part(&cad.part_id).unwrap().clone();
    let count = sim.solve_count;
    for part in [&proxy, &fillet] {
        let err = check_cad_fem_mesh(&mut sim, &mut doc, part).unwrap_err();
        assert!(err.contains("rectangular"), "{err}");
        assert_eq!(doc.get_part(&part.part_id), Some(part));
        assert!(
            doc.db
                .get_by_uri(&format!("sim://fem/{}_solution.json", part.part_id))
                .is_none()
        );
    }
    assert_eq!(sim.solve_count, count);
}
