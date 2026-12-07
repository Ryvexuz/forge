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

#[test]
fn playable_level_round_trip_and_hostile_rejections() {
    use live_link::level::{LevelEntity, LevelEntityKind, LevelError, PlayableLevel, SculptStamp};

    let mut lvl = PlayableLevel::new("habit_ridge");
    lvl.terrain_world_size = 96.0;
    lvl.terrain_height_scale = 12.0;
    lvl.player_spawn = [1.5, 6.0, 22.0];
    lvl.sculpt_stamps.push(SculptStamp {
        center: [4.0, 8.0, -3.0],
        radius: 6.5,
        delta_y: 2.25,
    });
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "crystal_alpha".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [10.0, 5.0, -4.0],
        yaw: 0.25,
        speed: 0.0,
    });
    lvl.entities.push(LevelEntity {
        id: 2,
        name: "drone_sentry".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [-8.0, 5.0, 6.0],
        yaw: 1.5,
        speed: 4.5,
    });

    let encoded = lvl.to_text().expect("serialize level");
    let decoded = PlayableLevel::from_text(&encoded).expect("parse level");
    let reencoded = decoded.to_text().expect("re-serialize level");
    assert_eq!(encoded, reencoded, "BSLEVEL serialization must be byte-deterministic");
    assert_eq!(decoded.sculpt_stamps.len(), 1);
    assert_eq!(decoded.entities.len(), 2);

    assert!(matches!(
        PlayableLevel::from_text("BADHDR 1\n"),
        Err(LevelError::InvalidHeader(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 99\nworld,x,96,10,0,0,0\n"),
        Err(LevelError::UnsupportedVersion(99))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,NaN,10,0,0,0\n"),
        Err(LevelError::NonFinite(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nentity,1,crystal,a,0,0,0,0,0\n"),
        Err(LevelError::Malformed(_))
    ));
}

#[test]
fn esri_ascii_dem_converts_to_bslevel_round_trip_and_rejects_bad_rows() {
    use live_link::level::{LevelError, PlayableLevel};
    let dem_asc = "\
ncols 4
nrows 4
xllcorner 0.0
yllcorner 0.0
cellsize 25.0
NODATA_value -9999
100.0 110.0 120.0 100.0
110.0 180.0 200.0 115.0
105.0 160.0 175.0 110.0
100.0 110.0 120.0 105.0
";
    let lvl = PlayableLevel::from_esri_ascii_dem("alpine_dem", dem_asc, 96.0, 14.0)
        .expect("parse ESRI ASCII DEM");
    let hf = lvl.heightfield.as_ref().expect("heightfield populated");
    assert_eq!((hf.ncols, hf.nrows), (4, 4));
    assert!((hf.heights[0] - 0.0).abs() < 1e-4);
    assert!((hf.heights[6] - 14.0).abs() < 1e-4);

    let encoded = lvl.to_text().expect("serialize DEM BSLEVEL");
    let decoded = PlayableLevel::from_text(&encoded).expect("reload DEM BSLEVEL");
    let decoded_hf = decoded.heightfield.as_ref().expect("reloaded heightfield");
    assert_eq!(decoded_hf.ncols, 4);
    assert_eq!(decoded_hf.nrows, 4);
    for (a, b) in hf.heights.iter().zip(decoded_hf.heights.iter()) {
        assert!((a - b).abs() < 1e-5);
    }

    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nheightfield,2,2\nhf_row,0,1.0,2.0\n"),
        Err(LevelError::Malformed(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nheightfield,2,2\nhf_row,0,1.0,NaN\nhf_row,1,1.0,2.0\n"),
        Err(LevelError::NonFinite(_))
    ));
}
