use std::collections::BTreeMap;

use asset_db::{
    AssetDb, AssetDbError, AssetKind, migrate_manifest_v1_to_v2,
};

#[test]
fn live_texture_edit_notifies_engine_and_dcc_subscribers() {
    let mut db = AssetDb::new();
    let engine_sub = db.subscribe("game-engine", None);
    let dcc_sub = db.subscribe("dcc-viewport", Some(AssetKind::Texture));

    let albedo_id = db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![255, 0, 0, 255],
        BTreeMap::new(),
    );

    assert_eq!(db.drain_events(engine_sub).len(), 1);
    assert_eq!(db.drain_events(dcc_sub).len(), 1);

    // Identical write should be deduplicated without bumping version.
    db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![255, 0, 0, 255],
        BTreeMap::new(),
    );
    assert!(db.drain_events(engine_sub).is_empty());

    // Edit texture in Image Studio -> propagates live to Engine & DCC subscribers.
    db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![0, 255, 128, 255],
        BTreeMap::new(),
    );

    let eng_events = db.drain_events(engine_sub);
    let dcc_events = db.drain_events(dcc_sub);
    assert_eq!(eng_events.len(), 1);
    assert_eq!(dcc_events.len(), 1);
    assert_eq!(eng_events[0].id, albedo_id);
    assert_eq!(eng_events[0].version, 2);
    assert_eq!(dcc_events[0].content_hash, eng_events[0].content_hash);
    assert_eq!(db.get(albedo_id).unwrap().payload.as_slice(), &[0, 255, 128, 255]);
}

#[test]
fn dependency_graph_propagates_and_rejects_cycles() {
    let mut db = AssetDb::new();
    let tex = db.upsert("tex/metal.png", AssetKind::Texture, vec![1, 2], BTreeMap::new());
    let mat = db.upsert("mat/steel.mat", AssetKind::Material, vec![3, 4], BTreeMap::new());
    let mesh = db.upsert("mesh/bracket.msh", AssetKind::Mesh, vec![5, 6], BTreeMap::new());

    db.add_dependency(mat, tex).expect("mat -> tex");
    db.add_dependency(mesh, mat).expect("mesh -> mat");

    let sub = db.subscribe("renderer", None);
    let _ = db.drain_events(sub);

    // Editing root texture emits primary event + transitive invalidations for mat & mesh.
    db.upsert("tex/metal.png", AssetKind::Texture, vec![9, 9], BTreeMap::new());
    let events = db.drain_events(sub);
    assert_eq!(events.len(), 3);
    assert!(!events[0].is_transitive);
    assert!(events[1].is_transitive && events[2].is_transitive);

    // Adding back-edge tex -> mesh forms cycle mesh -> mat -> tex -> mesh.
    let err = db.add_dependency(tex, mesh).unwrap_err();
    assert!(matches!(err, AssetDbError::CycleDetected { .. }));
}

#[test]
fn schema_v1_to_v2_migration_deterministic_and_idempotent() {
    let v1 = "schema=v1\nmesh/hull.msh | Mesh | 3\ntex/albedo.png | Texture | 1\n";
    let v2 = migrate_manifest_v1_to_v2(v1).expect("v1 migration");
    assert!(v2.starts_with("schema=v2\n"));
    let al_pos = v2.find("tex/albedo.png").unwrap();
    let hu_pos = v2.find("mesh/hull.msh").unwrap();
    assert!(hu_pos < al_pos, "expected lexicographical URI ordering");
    assert!(v2.contains("checksum="));

    let v2_again = migrate_manifest_v1_to_v2(&v2).expect("idempotent");
    assert_eq!(v2_again, v2);
}

#[test]
fn missing_dependency_target_rejected() {
    let mut db = AssetDb::new();
    let tex = db.upsert("tex/a.png", AssetKind::Texture, vec![1], BTreeMap::new());
    let err = db.add_dependency(tex, asset_db::AssetId(999)).unwrap_err();
    assert!(matches!(err, AssetDbError::NotFound(_)));
}
