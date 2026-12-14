use asset_db::AssetKind;
use game_editor::{HabitProject, SceneEditor};
use live_link::LiveDocument;

#[test]
fn binding_a_published_asset_is_undoable_and_failed_lookups_preserve_redo() {
    let mut doc = LiveDocument::new();
    let hero = doc.db.upsert(
        "textures://hero/painted_albedo.png",
        AssetKind::Texture,
        vec![7, 9, 40, 255],
        Default::default(),
    );
    let mut scene = SceneEditor::new();
    let id = scene.create_node("Runner", None, [1., 0., 3.], 10.);
    scene.bind_asset(id, &doc, hero).unwrap();
    assert_eq!(scene.nodes[&id].asset_id, Some(hero));
    assert!(scene.undo());
    assert_eq!(scene.nodes[&id].asset_id, None);
    assert!(scene.bind_asset(id, &LiveDocument::new(), hero).is_err());
    assert!(scene.bind_asset(id + 1, &doc, hero).is_err());
    assert!(scene.redo());
    assert_eq!(scene.nodes[&id].asset_id, Some(hero));
}

#[test]
fn portable_and_preview_control_limits_are_explicit() {
    let keys = HabitProject::replay_inputs("1 A\n3598 S\n1 W+\n").unwrap();
    assert_eq!(keys.len(), 3600);
    assert!(keys[0].left && !keys[0].backward);
    assert!(keys[1..3599].iter().all(|k| k.backward && !k.sprint));
    assert!(keys[3599].forward && keys[3599].sprint);
    for bad in ["", "3601 W", "1 W\n3600 A", "0 A", "2 FLY"] {
        assert!(HabitProject::replay_inputs(bad).is_err(), "{bad:?}");
    }
    assert!(HabitProject::replay_inputs(&format!("1 {}", "W".repeat(65535))).is_err());
}
