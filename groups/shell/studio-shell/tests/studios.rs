use studio_shell::{StudioId, StudioWorkspace, all_studio_presets, execute_studio_preset};

#[test]
fn all_nine_studio_presets_defined_and_executable() {
    let presets = all_studio_presets();
    assert_eq!(presets.len(), 9);

    let mut ws = StudioWorkspace::default();
    let expected_nodes = ["4.3", "4.4", "4.5", "4.6", "4.7", "4.8", "4.9", "4.10", "4.11"];

    for (preset, &node) in presets.iter().zip(expected_nodes.iter()) {
        assert_eq!(preset.roadmap_node, node);
        assert!(!preset.panels.is_empty());
        let outcome = execute_studio_preset(&mut ws, preset.id).expect("preset succeeds");
        assert_eq!(outcome.node, node);
        assert!(outcome.asset_version >= 1);
        assert_ne!(outcome.content_hash, 0);
    }

    assert_eq!(ws.context.core_copies, 0);
    assert!(ws.context.doc.db.asset_count() >= 9);
}

#[test]
fn cad_and_geo_presets_populate_live_link_bodies() {
    let mut ws = StudioWorkspace::default();
    execute_studio_preset(&mut ws, StudioId::Cad).unwrap();
    let cad_body = ws.context.doc.spawn_game_body("motor_mount_v1").unwrap();
    assert!(cad_body.mass_kg > 0.0);

    execute_studio_preset(&mut ws, StudioId::Geo).unwrap();
    let terrain_body = ws.context.doc.spawn_game_body("geo_terrain_patch").unwrap();
    assert!(terrain_body.mass_kg > 0.0);
}
