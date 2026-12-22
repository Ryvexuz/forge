#[path = "../src/asset_merge.rs"]
mod asset_merge;

use std::collections::BTreeMap;

use asset_db::{AssetDb, AssetDbError, AssetId, AssetKind, ProvenanceRecord, sha256_hex};
use asset_merge::merge_asset_db;

fn put(db: &mut AssetDb, uri: &str, kind: AssetKind, payload: &[u8]) -> AssetId {
    let metadata = BTreeMap::from([("format".to_string(), "bin".to_string())]);
    db.upsert(uri, kind, payload.to_vec(), metadata)
}

fn provenance(transform: &str, parent: &[u8]) -> ProvenanceRecord {
    ProvenanceRecord {
        creator_tool: "worker".to_string(),
        creator_version: "1".to_string(),
        parent_hashes: vec![sha256_hex(parent)],
        params: BTreeMap::from([("quality".to_string(), "high".to_string())]),
        transform_id: transform.to_string(),
        timestamp_unix_ms: 1_000,
    }
}

/// A worker database whose mesh (lowest ID) depends on a later texture.
fn worker_db() -> (AssetDb, AssetId, AssetId) {
    let mut db = AssetDb::new();
    let mesh = put(&mut db, "job://mesh", AssetKind::Mesh, b"mesh");
    let texture = put(&mut db, "job://texture", AssetKind::Texture, b"texture");
    db.add_dependency(mesh, texture).unwrap();
    db.set_provenance(mesh, provenance("bake", b"texture"))
        .unwrap();
    (db, mesh, texture)
}

/// Every observable record, edge and provenance entry, keyed by ID.
fn state(db: &AssetDb) -> Vec<String> {
    let mut entries: Vec<String> = db
        .records()
        .map(|r| {
            format!(
                "{r:?} deps={:?} dependents={:?} prov={:?}",
                db.dependencies(r.id),
                db.dependents(r.id),
                db.provenance(r.id)
            )
        })
        .collect();
    entries.sort();
    entries
}

#[test]
fn copies_records_dependencies_and_provenance() {
    let (source, mesh, texture) = worker_db();
    let mut target = AssetDb::new();

    let map = merge_asset_db(&mut target, &source).unwrap();

    assert_eq!(map.len(), 2);
    assert_eq!(target.asset_count(), 2);
    for id in [mesh, texture] {
        let from = source.get(id).unwrap();
        let to = target.get(map[&id]).unwrap();
        assert_eq!(to.uri, from.uri);
        assert_eq!(to.kind, from.kind);
        assert_eq!(to.payload, from.payload);
        assert_eq!(to.metadata, from.metadata);
        assert_eq!(target.provenance(map[&id]), source.provenance(id));
    }
    assert_eq!(target.dependencies(map[&mesh]), vec![map[&texture]]);
}

#[test]
fn remaps_ids_that_collide_with_other_target_assets() {
    let (source, mesh, texture) = worker_db();
    let mut target = AssetDb::new();
    let scene = put(&mut target, "scene://main", AssetKind::Scene, b"scene");
    // Same URI as a source record, but under a different ID.
    let old_texture = put(&mut target, "job://texture", AssetKind::Texture, b"old");
    assert_eq!(scene, mesh, "the fixture must collide on IDs");

    let map = merge_asset_db(&mut target, &source).unwrap();

    assert_eq!(map[&texture], old_texture);
    assert_ne!(map[&mesh], scene);
    assert_eq!(target.asset_count(), 3);
    assert_eq!(target.get(scene).unwrap().uri, "scene://main");
    assert_eq!(target.get(scene).unwrap().payload.as_slice(), b"scene");
    assert!(target.dependencies(scene).is_empty());
    assert_eq!(target.provenance(scene), None);
    assert_eq!(
        target.get(old_texture).unwrap().payload.as_slice(),
        b"texture"
    );
    assert_eq!(target.get(old_texture).unwrap().version, 2);
    assert_eq!(target.dependencies(map[&mesh]), vec![old_texture]);
    assert_eq!(target.provenance(map[&mesh]), source.provenance(mesh));
}

#[test]
fn keeps_target_edges_and_provenance_the_source_does_not_mention() {
    let (source, mesh, texture) = worker_db();
    let mut target = AssetDb::new();
    let target_texture = put(&mut target, "job://texture", AssetKind::Texture, b"texture");
    let palette = put(&mut target, "lib://palette", AssetKind::Generic, b"palette");
    target.add_dependency(target_texture, palette).unwrap();
    target
        .set_provenance(target_texture, provenance("paint", b"palette"))
        .unwrap();

    let map = merge_asset_db(&mut target, &source).unwrap();

    assert_eq!(map[&texture], target_texture);
    assert_eq!(target.dependencies(target_texture), vec![palette]);
    assert_eq!(
        target.provenance(target_texture),
        Some(&provenance("paint", b"palette"))
    );
    assert_eq!(target.dependencies(map[&mesh]), vec![target_texture]);
}

#[test]
fn merging_twice_equals_merging_once() {
    let (source, ..) = worker_db();
    let mut target = AssetDb::new();
    put(&mut target, "scene://main", AssetKind::Scene, b"scene");

    let first = merge_asset_db(&mut target, &source).unwrap();
    let once = state(&target);
    let events = target.subscribe("studio", None);
    let second = merge_asset_db(&mut target, &source).unwrap();

    assert_eq!(second, first);
    assert_eq!(state(&target), once);
    assert!(target.drain_events(events).is_empty());
}

#[test]
fn equal_inputs_give_equal_results() {
    let (source, ..) = worker_db();
    let mut left = AssetDb::new();
    let mut right = AssetDb::new();

    let left_map = merge_asset_db(&mut left, &source).unwrap();
    let right_map = merge_asset_db(&mut right, &source).unwrap();

    assert_eq!(left_map, right_map);
    assert_eq!(state(&left), state(&right));
}

#[test]
fn cycle_with_target_edges_leaves_target_untouched() {
    let (mut source, mesh, _) = worker_db();
    // A new record that is staged before the failing edge is reached.
    let extra = put(&mut source, "job://extra", AssetKind::Generic, b"extra");
    source.add_dependency(extra, mesh).unwrap();

    let mut target = AssetDb::new();
    let texture = put(&mut target, "job://texture", AssetKind::Texture, b"old");
    let mesh_in_target = put(&mut target, "job://mesh", AssetKind::Mesh, b"old mesh");
    // The opposite direction of the source's mesh -> texture edge.
    target.add_dependency(texture, mesh_in_target).unwrap();
    let events = target.subscribe("studio", None);
    let before = state(&target);

    let error = merge_asset_db(&mut target, &source).unwrap_err();

    assert_eq!(
        error,
        AssetDbError::CycleDetected {
            from: mesh_in_target,
            to: texture,
        }
    );
    assert_eq!(state(&target), before);
    assert!(target.get_by_uri("job://extra").is_none());
    assert!(target.drain_events(events).is_empty());
    // No ID was consumed by the failed merge.
    let next = put(&mut target, "job://next", AssetKind::Generic, b"next");
    assert_eq!(next, AssetId(mesh_in_target.0 + 1));
}
