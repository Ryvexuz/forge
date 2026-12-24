//! Moving a project's files keeps its levels playable, judged by the level's own file check.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use asset_db::catalog::{Catalog, Query, Sort};
use live_link::level_document::{
    Asset, AssetKind, Components, Entity, LevelDocument, LevelFormat, Model,
};

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_level_still_loads_after_its_files_were_reorganised() {
    let root = std::env::temp_dir().join(format!("level-catalog-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let project = Project(root);
    let root = &project.0;
    for (path, data) in [
        (
            "tree.gltf",
            r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"tree.bin","byteLength":4}],"images":[{"uri":"bark.png"}]}"#,
        ),
        ("tree.bin", "1234"),
        ("bark.png", "picture"),
        ("rules.luau", "return {}"),
    ] {
        fs::write(root.join(path), data).unwrap();
    }
    let mut level = LevelDocument::new("Forest");
    for (name, kind, path) in [
        ("tree", AssetKind::Model, "tree.gltf"),
        ("tree_data", AssetKind::Data, "tree.bin"),
        ("bark", AssetKind::Texture, "bark.png"),
        ("rules", AssetKind::Script, "rules.luau"),
    ] {
        let asset = Asset::from_file(root, kind, path).unwrap();
        level.assets.insert(name.into(), asset);
    }
    let model = Model {
        asset: "tree".into(),
        animation: None,
    };
    let components = Components {
        model: Some(model),
        ..Components::default()
    };
    level.entities.insert(1, Entity::new("Oak", components));
    level.save_to_path(&root.join("forest.bslevel")).unwrap();
    // A second level that already expected another model must keep saying so.
    level.assets.get_mut("tree").unwrap().sha256 = "0".repeat(64);
    level.save_to_path(&root.join("stale.bslevel")).unwrap();

    let mut catalog = Catalog::open(root, vec![Arc::new(LevelFormat)]).unwrap();
    catalog.refresh().unwrap();
    let query: Query = "entities=1 uses:bark".parse().unwrap();
    assert_eq!(catalog.search(&query, &Sort::Path, 0).len(), 2);
    let plan = catalog
        .plan_move(&[
            ("tree.gltf", "models/oak/tree.gltf"),
            ("tree.bin", "models/oak/tree.bin"),
            ("bark.png", "textures/oak bark.png"),
            ("rules.luau", "scripts/forest.luau"),
            ("forest.bslevel", "levels/forest.bslevel"),
        ])
        .unwrap();
    assert!(plan.refused.is_empty(), "{:?}", plan.refused);
    catalog.carry_out(plan).unwrap();
    assert!(catalog.missing().is_empty());

    let level = LevelDocument::load_from_path(&root.join("levels/forest.bslevel")).unwrap();
    assert_eq!(level.verify_assets(root), []);
    assert_eq!(level.assets["bark"].path, "textures/oak bark.png");
    assert!(level.entities.contains_key(&1));
    let stale = LevelDocument::load_from_path(&root.join("stale.bslevel")).unwrap();
    let problems = stale.verify_assets(root);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(stale.assets["tree"].sha256, "0".repeat(64));
}
