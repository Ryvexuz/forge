use asset_db::{AssetKind, ProvenanceRecord};
use live_link::{FemAnalysisPayload, LiveDocument, MaterialSpec, PartGeometry};
use std::sync::Arc;

const ID: &str = "spar";

fn new_part() -> LiveDocument {
    let mut doc = LiveDocument::new();
    doc.publish_cad_part(
        ID,
        [0.35, 0.07, 0.042],
        MaterialSpec::aluminum_6061(),
        8,
        12,
    )
    .unwrap();
    doc
}

fn result() -> FemAnalysisPayload {
    FemAnalysisPayload {
        max_von_mises_pa: 69e6,
        safety_factor: Some(4.),
        max_displacement_m: 0.0002,
        natural_freq_hz: None,
    }
}

#[test]
fn a_revision_replay_cannot_reuse_the_old_binding() {
    let mut doc = new_part();
    let part = doc.verified_part(ID).unwrap().clone();
    let pin = doc.db.get(part.asset_id).unwrap().clone();
    let body = doc.spawn_bound_game_body(ID).unwrap();
    doc.db
        .upsert(&pin.uri, pin.kind, vec![1], pin.metadata.clone());
    doc.db.upsert(
        &pin.uri,
        pin.kind,
        (*pin.payload).clone(),
        pin.metadata.clone(),
    );
    let replay = doc.db.source_revision(pin.id).unwrap();
    assert_eq!(replay.payload_sha256, part.source.payload_sha256);
    assert_eq!(replay.version, part.source.version + 2);
    assert!(
        doc.validate_game_body(&body).is_err(),
        "version replay accepted"
    );
    assert!(
        doc.attach_fem_study_at(&part, result(), "cantilever", "none")
            .is_err()
    );
    assert_eq!(doc.get_part(ID), Some(&part));
    doc.db.remove_by_uri(&pin.uri).unwrap();
    assert!(doc.spawn_game_body(ID).is_err());
    let replaced = doc
        .db
        .upsert(&pin.uri, pin.kind, (*pin.payload).clone(), pin.metadata);
    assert_ne!(replaced, pin.id);
    assert!(doc.spawn_game_body(ID).is_err());
}

#[test]
fn body_study_and_material_are_one_revision() {
    let mut doc = new_part();
    let part = doc.verified_part(ID).unwrap().clone();
    let study = doc
        .attach_fem_study_at(&part, result(), "cantilever", "none")
        .unwrap();
    let body = doc.spawn_bound_game_body(ID).unwrap();
    let unrelated = doc
        .db
        .upsert("other", AssetKind::Texture, vec![42], Default::default());
    doc.validate_game_body(&body).unwrap();
    let mut altered = body.clone();
    altered.desc.friction_coeff += 0.1;
    assert!(doc.validate_game_body(&altered).is_err());
    assert!(
        doc.attach_fem_study_at(&part, result(), "stale load", "none")
            .is_err()
    );
    let mut wrong = result();
    wrong.safety_factor = Some(99.);
    assert!(
        doc.attach_fem_study_at(&study, wrong, "wrong material", "none")
            .is_err()
    );
    assert_eq!(doc.get_part(ID), Some(&study));
    let mut material = study.phys.material.clone();
    material.restitution_coeff = 0.7;
    let edited = doc
        .publish_cad_part(ID, part.dimensions_m, material, 8, 12)
        .unwrap();
    assert_eq!(edited.asset_id, study.asset_id);
    assert!(edited.geometry_revision > study.revision);
    assert!(edited.fem.is_none() && edited.fem_asset.is_none());
    assert_ne!(edited.source.manifest_sha256, study.source.manifest_sha256);
    assert!(doc.validate_game_body(&body).is_err());
    assert!(doc.attach_fem_result(ID, result()).is_err());
    assert!(
        doc.attach_fem_study_at(&study, result(), "late", "none")
            .is_err()
    );
    let fresh = doc.spawn_bound_game_body(ID).unwrap();
    assert_eq!(fresh.desc.restitution_coeff, 0.7);
    assert_eq!(fresh.desc.fem_safety_factor, None);
    let next = doc
        .attach_fem_study_at(&edited, result(), "new", "none")
        .unwrap();
    let fem_id = next.fem_asset.unwrap().id;
    doc.db.add_dependency(fem_id, unrelated).unwrap();
    assert!(doc.spawn_game_body(ID).is_err());
    assert!(doc.db.remove_dependency(fem_id, unrelated));
    assert!(doc.db.remove_dependency(fem_id, edited.asset_id));
    assert!(doc.spawn_game_body(ID).is_err());
    doc.db.add_dependency(fem_id, edited.asset_id).unwrap();
    doc.spawn_bound_game_body(ID).unwrap();
    doc.db.remove_by_uri("live://fem/spar").unwrap();
    assert!(doc.spawn_game_body(ID).is_err());
}

#[test]
fn rollback_restores_queue_dependencies_allocator_and_provenance() {
    let mut doc = new_part();
    let queue = doc.subscribe("inspector", None);
    let prior = doc.attach_fem_result(ID, result()).unwrap();
    let fem_id = prior.fem_asset.as_ref().unwrap().id;
    let provenance = ProvenanceRecord::new("solver", "1", "beam", vec![], Default::default());
    doc.db.set_provenance(fem_id, provenance.clone()).unwrap();
    let before = doc.db.get(prior.asset_id).unwrap().payload.clone();
    doc.begin_transaction();
    assert!(Arc::ptr_eq(
        &before,
        &doc.db.get(prior.asset_id).unwrap().payload
    ));
    doc.publish_cad_part(ID, [0.5, 0.1, 0.2], MaterialSpec::structural_steel(), 8, 12)
        .unwrap();
    let abandoned = doc
        .db
        .upsert("temp", AssetKind::Generic, vec![42], Default::default());
    doc.begin_transaction();
    doc.db.remove_by_uri("live://fem/spar").unwrap();
    doc.commit_transaction().unwrap();
    doc.rollback_transaction().unwrap();
    assert_eq!(doc.verified_part(ID).unwrap(), &prior);
    assert_eq!(doc.db.dependencies(fem_id), [prior.asset_id]);
    assert_eq!(doc.db.provenance(fem_id), Some(&provenance));
    assert!(Arc::ptr_eq(
        &before,
        &doc.db.get(prior.asset_id).unwrap().payload
    ));
    assert!(doc.db.get_by_uri("temp").is_none());
    let retained = doc.db.drain_events(queue);
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].id, fem_id);
    let next = doc
        .db
        .upsert("kept", AssetKind::Generic, vec![7], Default::default());
    assert_eq!(next, abandoned);
}

#[test]
fn a_preview_proxy_is_not_a_bound_physical_shape() {
    let mut doc = LiveDocument::new();
    let proxy = doc
        .publish_cad_part(
            "proxy",
            [1., 2., 3.],
            MaterialSpec::aluminum_6061(),
            256,
            480,
        )
        .unwrap();
    assert_eq!(proxy.geometry, PartGeometry::BoundsProxy);
    assert!(doc.spawn_bound_game_body("proxy").is_err());
    assert!(
        doc.attach_fem_study_at(&proxy, result(), "beam", "none")
            .is_err()
    );
    assert_eq!(
        doc.spawn_game_body("proxy").unwrap().half_extents_m,
        [0.5, 1., 1.5]
    );
}
