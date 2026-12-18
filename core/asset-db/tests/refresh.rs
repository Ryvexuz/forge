use std::fs;
use std::path::PathBuf;

use asset_db::{AssetDb, AssetDbError, AssetId, AssetKind, SubscriberId};

struct TempStore(PathBuf);

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn insert(db: &mut AssetDb, uri: &str, kind: AssetKind) -> AssetId {
    db.upsert(uri, kind, vec![0], Default::default())
}

fn edit_textures(db: &mut AssetDb, x: AssetId, y: AssetId) -> SubscriberId {
    let sub = db.subscribe("scene editor", None);
    for (uri, id) in [("x", x), ("y", y)] {
        let edited = db.upsert(uri, AssetKind::Texture, vec![1], Default::default());
        assert_eq!(edited, id);
        assert_eq!(db.get(id).unwrap().version, 2);
    }
    sub
}

#[test]
fn reopened_scene_refreshes_once_without_changing_events_or_manifest() {
    let mut db = AssetDb::new();
    let scene = insert(&mut db, "scene", AssetKind::Scene);
    let a = insert(&mut db, "a", AssetKind::Material);
    let b = insert(&mut db, "b", AssetKind::Material);
    let x = insert(&mut db, "x", AssetKind::Texture);
    let y = insert(&mut db, "y", AssetKind::Texture);
    let unchanged = insert(&mut db, "unchanged", AssetKind::Texture);
    for (asset, input) in [
        (scene, a),
        (scene, b),
        (a, x),
        (a, unchanged),
        (b, x),
        (b, y),
    ] {
        db.add_dependency(asset, input).unwrap();
    }

    let path = std::env::temp_dir().join(format!("asset_db_refresh_{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let store = TempStore(path);
    db.save_to_dir(&store.0).unwrap();
    let mut db = AssetDb::load_from_dir(&store.0).unwrap();
    let mut control = AssetDb::load_from_dir(&store.0).unwrap();
    let sub = edit_textures(&mut db, x, y);
    let control_sub = edit_textures(&mut control, x, y);

    let manifest = store.0.join("manifest.txt");
    db.save_to_dir(&store.0).unwrap();
    let before = fs::read(&manifest).unwrap();
    let expected = vec![vec![x, y], vec![a, b], vec![scene]];
    for roots in [[y, x, x], [x, y, x], [x, x, y]] {
        assert_eq!(db.refresh_plan(&roots).unwrap(), expected);
    }
    assert_eq!(db.refresh_plan(&[x, y]).unwrap(), expected);
    for roots in [[a, x], [x, a]] {
        assert_eq!(
            db.refresh_plan(&roots).unwrap(),
            vec![vec![x], vec![a, b], vec![scene]]
        );
    }
    assert!(db.refresh_plan(&[]).unwrap().is_empty());
    let missing = AssetId(u64::MAX);
    assert_eq!(
        db.refresh_plan(&[x, missing, y]),
        Err(AssetDbError::NotFound(format!("{missing:?}")))
    );

    db.save_to_dir(&store.0).unwrap();
    assert_eq!(fs::read(&manifest).unwrap(), before);
    let events = control.drain_events(control_sub);
    assert_eq!(
        events.iter().map(|event| event.id).collect::<Vec<_>>(),
        [x, scene, a, b, y, scene, b]
    );
    assert_eq!(db.drain_events(sub), events);
}

#[test]
fn disconnected_components_only_join_when_changed_and_sort_by_id_after_slot_reuse() {
    let mut db = AssetDb::new();
    let removed = insert(&mut db, "old", AssetKind::Texture);
    let x = insert(&mut db, "x", AssetKind::Texture);
    let a = insert(&mut db, "a", AssetKind::Material);
    let b = insert(&mut db, "b", AssetKind::Material);
    db.add_dependency(a, x).unwrap();
    db.remove_by_uri("old").unwrap();
    let y = insert(&mut db, "y", AssetKind::Texture);
    db.add_dependency(b, y).unwrap();

    assert_eq!(db.refresh_plan(&[x]).unwrap(), vec![vec![x], vec![a]]);
    assert_eq!(db.refresh_plan(&[y]).unwrap(), vec![vec![y], vec![b]]);
    assert_eq!(
        db.refresh_plan(&[y, x]).unwrap(),
        vec![vec![x, y], vec![a, b]]
    );
    assert_eq!(
        db.refresh_plan(&[x, removed]),
        Err(AssetDbError::NotFound(format!("{removed:?}")))
    );
}

#[test]
fn long_chain_refreshes_from_last_inserted_to_first() {
    let mut db = AssetDb::new();
    let ids: Vec<_> = (0..20_000)
        .map(|i| insert(&mut db, &format!("chain/{i}"), AssetKind::Generic))
        .collect();
    // Add each edge before its prerequisite has dependencies of its own.
    for pair in ids.windows(2) {
        db.add_dependency(pair[0], pair[1]).unwrap();
    }
    let plan = db.refresh_plan(&[*ids.last().unwrap()]).unwrap();
    assert_eq!(plan.len(), ids.len());
    for (batch, &id) in plan.iter().zip(ids.iter().rev()) {
        assert_eq!(batch, &[id]);
    }
}
