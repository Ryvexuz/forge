//! The caller identifies outputs with complete ancestry. Other worker records
//! are references to inputs or irrelevant to this publication.

#[path = "../src/asset_merge.rs"]
mod asset_merge;
mod scratch;

use asset_db::{
    AssetDb, AssetDbError, AssetId, AssetKind, ProvenanceRecord, sha256_hex, verify_store_dir,
};
use asset_merge::AssetIdMap;
use std::fs;
use std::path::PathBuf;

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "derived-replacement",
        ))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn put(db: &mut AssetDb, uri: &str, kind: AssetKind, bytes: &[u8]) -> AssetId {
    db.upsert(uri, kind, bytes.to_vec(), Default::default())
}

fn provenance(parents: &[&[u8]]) -> ProvenanceRecord {
    ProvenanceRecord {
        creator_tool: "baker".into(),
        creator_version: "1".into(),
        parent_hashes: parents.iter().map(|p| sha256_hex(p)).collect(),
        params: Default::default(),
        transform_id: "bake".into(),
        timestamp_unix_ms: 123,
    }
}

fn publish(
    target: &mut AssetDb,
    worker: &AssetDb,
    base: &AssetDb,
    outputs: &[AssetId],
) -> Result<AssetIdMap, AssetDbError> {
    asset_merge::merge_worker_assets(target, worker, Some((base, outputs)))
}

fn assert_same(actual: &AssetDb, expected: &AssetDb) {
    assert_eq!(actual.asset_count(), expected.asset_count());
    for r in expected.records() {
        assert_eq!(actual.get_by_uri(&r.uri), Some(r));
        assert_eq!(actual.get(r.id), Some(r));
        assert_eq!(actual.dependencies(r.id), expected.dependencies(r.id));
        assert_eq!(actual.dependents(r.id), expected.dependents(r.id));
        assert_eq!(actual.provenance(r.id), expected.provenance(r.id));
    }
}

fn rejected(
    target: &mut AssetDb,
    worker: &AssetDb,
    base: &AssetDb,
    outputs: &[AssetId],
) -> AssetDbError {
    let before = target.clone();
    let watch = target.subscribe("rejected publish", None);
    let error = publish(target, worker, base, outputs).unwrap_err();
    assert_same(target, &before);
    assert!(target.drain_events(watch).is_empty());
    error
}

#[test]
fn changed_source_and_removed_parent_publish_one_coherent_graph_and_store() {
    let mut target = AssetDb::new();
    let old = put(&mut target, "in://old", AssetKind::Texture, b"old");
    let input = put(&mut target, "in://base", AssetKind::Texture, b"before");
    let mesh = put(&mut target, "out://mesh", AssetKind::Mesh, b"same bytes");
    let scene = put(&mut target, "out://scene", AssetKind::Scene, b"viewer");
    let neighbor = put(&mut target, "other", AssetKind::Material, b"original");
    target.add_dependency(mesh, old).unwrap();
    target.add_dependency(mesh, input).unwrap();
    target.add_dependency(scene, mesh).unwrap();
    target.add_dependency(neighbor, old).unwrap();
    target
        .set_provenance(mesh, provenance(&[b"old", b"before"]))
        .unwrap();
    target
        .set_provenance(neighbor, provenance(&[b"old"]))
        .unwrap();
    let store = Store::new();
    let old_pin = target.save_revision(&store.0, mesh).unwrap();

    let base = target.clone();
    let mut worker = AssetDb::new();
    let baked = put(&mut worker, "out://mesh", AssetKind::Mesh, b"same bytes");
    put(&mut worker, "other", AssetKind::Generic, b"unrelated");
    let paint = put(&mut worker, "in://base", AssetKind::Texture, b"after");
    worker.add_dependency(baked, paint).unwrap();
    worker
        .set_provenance(baked, provenance(&[b"after"]))
        .unwrap();

    let all = target.subscribe("studio", None);
    let scenes = target.subscribe("viewer", Some(AssetKind::Scene));
    put(&mut target, "other", AssetKind::Material, b"current");
    let neighbor_record = target.get(neighbor).unwrap().clone();
    let map = publish(&mut target, &worker, &base, &[paint, baked]).unwrap();
    assert_eq!(map, AssetIdMap::from([(baked, mesh), (paint, input)]));
    assert_eq!(target.get(neighbor), Some(&neighbor_record));
    assert_eq!(target.provenance(neighbor), base.provenance(neighbor));
    assert_eq!(target.dependents(old), vec![neighbor]);
    assert_eq!(target.dependencies(mesh), vec![input]);
    assert_eq!(target.dependents(input), vec![mesh]);
    assert_eq!(target.dependents(mesh), vec![scene]);
    assert_eq!(target.provenance(mesh), worker.provenance(baked));
    assert_eq!(target.get(input).unwrap().payload.as_slice(), b"after");
    let events = target.drain_events(all);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.id, e.version, e.is_transitive))
            .collect::<Vec<_>>(),
        [
            (neighbor, 2, false),
            (input, 2, false),
            (mesh, 2, false),
            (scene, 1, true)
        ]
    );
    assert_eq!(target.drain_events(scenes), vec![events[3].clone()]);

    let once = target.clone();
    assert_eq!(
        publish(&mut target, &worker, &once, &[baked, paint]).unwrap(),
        map
    );
    assert_same(&target, &once);
    assert!(target.drain_events(all).is_empty());
    let pin = target.save_revision(&store.0, mesh).unwrap();
    assert_ne!(old_pin, pin);
    assert!(matches!(
        AssetDb::load_revision(&store.0, &old_pin),
        Err(AssetDbError::RevisionMismatch(id)) if id == mesh
    ));
    assert_same(&AssetDb::load_revision(&store.0, &pin).unwrap(), &target);
    let digest = sha256_hex(b"after");
    let blob = store.0.join("blobs").join(&digest);
    let held = store.0.join("held");
    fs::rename(&blob, &held).unwrap();
    assert_eq!(
        verify_store_dir(&store.0).unwrap().missing_blobs,
        vec![digest]
    );
    assert!(AssetDb::load_revision(&store.0, &pin).is_err());
    fs::rename(held, blob).unwrap();
    assert_same(&AssetDb::load_revision(&store.0, &pin).unwrap(), &target);
}

#[test]
fn absent_provenance_is_a_replacement_only_for_selected_outputs() {
    let mut worker = AssetDb::new();
    let input = put(&mut worker, "in", AssetKind::Texture, b"source");
    let output = put(&mut worker, "out", AssetKind::Mesh, b"result");
    worker.add_dependency(output, input).unwrap();
    let mut target = worker.clone();
    target
        .set_provenance(output, provenance(&[b"source"]))
        .unwrap();
    target.set_provenance(input, provenance(&[])).unwrap();
    let base = target.clone();
    asset_merge::merge_asset_db(&mut target, &worker).unwrap();
    assert_same(&target, &base);
    let watch = target.subscribe("observer", None);
    let map = publish(&mut target, &worker, &base, &[output]).unwrap();
    assert_eq!(map[&input], input);
    assert_eq!(target.provenance(output), None);
    assert_eq!(target.provenance(input), base.provenance(input));
    assert_eq!(target.dependencies(output), vec![input]);
    let events = target.drain_events(watch);
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].id, events[0].version), (output, 2));
    assert!(!events[0].is_transitive);
}

#[test]
fn required_inputs_must_exist_and_match_unless_explicitly_published() {
    let mut worker = AssetDb::new();
    let output = put(&mut worker, "out", AssetKind::Mesh, b"result");
    let input = put(&mut worker, "in", AssetKind::Texture, b"source");
    worker.add_dependency(output, input).unwrap();
    let mut target = AssetDb::new();
    let empty = target.clone();
    assert!(
        publish(&mut target, &worker, &empty, &[])
            .unwrap()
            .is_empty()
    );
    assert_same(&target, &empty);
    assert!(matches!(
        rejected(&mut target, &worker, &empty, &[output]),
        AssetDbError::NotFound(_)
    ));
    assert!(matches!(
        rejected(&mut target, &worker, &empty, &[AssetId(77)]),
        AssetDbError::NotFound(_)
    ));
    let incumbent = put(&mut target, "in", AssetKind::Texture, b"old");
    let base = target.clone();
    assert_eq!(
        rejected(&mut target, &worker, &base, &[output]),
        AssetDbError::RevisionMismatch(incumbent)
    );
    let map = publish(&mut target, &worker, &base, &[input, output]).unwrap();
    assert_eq!(map[&input], incumbent);
    assert_eq!(target.dependencies(map[&output]), vec![incumbent]);
}

#[test]
fn mismatched_parent_hashes_and_multiplicities_are_rejected() {
    let mut worker = AssetDb::new();
    let output = put(&mut worker, "out", AssetKind::Mesh, b"result");
    let a = put(&mut worker, "a", AssetKind::Texture, b"same");
    let b = put(&mut worker, "b", AssetKind::Texture, b"same");
    worker.add_dependency(output, a).unwrap();
    worker.add_dependency(output, b).unwrap();
    let mut target = AssetDb::new();
    let base = target.clone();
    for invalid in [provenance(&[b"same"]), provenance(&[b"wrong", b"same"])] {
        worker.set_provenance(output, invalid).unwrap();
        rejected(&mut target, &worker, &base, &[a, b, output]);
    }
    worker
        .set_provenance(output, provenance(&[b"same", b"same"]))
        .unwrap();
    let map = publish(&mut target, &worker, &base, &[b, a, output]).unwrap();
    assert_eq!(map[&output], AssetId(1));
    assert_eq!(target.dependencies(map[&output]), vec![map[&a], map[&b]]);
}

#[test]
fn stale_worker_cannot_roll_back_revisions_or_lineage_only_changes() {
    let mut base = AssetDb::new();
    let input = put(&mut base, "in", AssetKind::Texture, b"source");
    let output = put(&mut base, "out", AssetKind::Mesh, b"first");
    let mut worker = base.clone();
    put(&mut worker, "out", AssetKind::Mesh, b"second");
    worker.add_dependency(output, input).unwrap();
    let mut target = base.clone();
    put(&mut target, "in", AssetKind::Texture, b"edited");
    put(&mut target, "in", AssetKind::Texture, b"source");
    assert_eq!(
        rejected(&mut target, &worker, &base, &[output]),
        AssetDbError::RevisionMismatch(input)
    );
    for change in 0..4 {
        let mut target = base.clone();
        match change {
            0 => {
                put(&mut target, "out", AssetKind::Mesh, b"newer");
            }
            1 => {
                target.add_dependency(output, input).unwrap();
            }
            2 => {
                target.set_provenance(output, provenance(&[])).unwrap();
            }
            _ => {
                target.remove_by_uri("out").unwrap();
                assert_ne!(put(&mut target, "out", AssetKind::Mesh, b"first"), output);
            }
        }
        assert_eq!(
            rejected(&mut target, &worker, &base, &[output]),
            AssetDbError::RevisionMismatch(output)
        );
    }
}

#[test]
fn cycle_rolls_back_ids_queued_events_and_prior_graph_before_retry() {
    let mut target = AssetDb::new();
    let a = put(&mut target, "a", AssetKind::Mesh, b"a");
    let b = put(&mut target, "b", AssetKind::Mesh, b"b");
    target.add_dependency(a, b).unwrap();
    target.set_provenance(a, provenance(&[b"b"])).unwrap();
    let all = target.subscribe("studio", None);
    let unrelated = put(&mut target, "extra", AssetKind::Generic, b"pending");
    let base = target.clone();
    let mut worker = AssetDb::new();
    let new = put(&mut worker, "new", AssetKind::Texture, b"new");
    let dst = put(&mut worker, "b", AssetKind::Mesh, b"next");
    let src = put(&mut worker, "a", AssetKind::Mesh, b"a");
    worker.add_dependency(dst, src).unwrap();
    worker.add_dependency(dst, new).unwrap();
    worker
        .set_provenance(dst, provenance(&[b"a", b"new"]))
        .unwrap();
    assert!(matches!(
        rejected(&mut target, &worker, &base, &[new, dst]),
        AssetDbError::CycleDetected { .. }
    ));
    let queued = target.drain_events(all);
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, unrelated);
    // Both edge directions are replaced together. The final graph is acyclic.
    let map = publish(&mut target, &worker, &base, &[dst, src, new]).unwrap();
    assert_eq!(map[&new], AssetId(unrelated.0 + 1));
    assert_eq!(target.dependencies(b), vec![a, map[&new]]);
    assert!(target.dependencies(a).is_empty());
    assert_eq!(target.provenance(a), None);
    assert_eq!(target.provenance(b), worker.provenance(dst));
    assert_eq!(target.drain_events(all).len(), 3);
}
