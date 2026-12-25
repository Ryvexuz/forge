use std::collections::BTreeMap;

use game_editor::{PrefabTemplate, SceneEditor, ScriptGraph, ScriptOp, StreamingWorld, VfxEmitter};
use game_runtime::NavGrid;
use live_link::level::{LevelBiome, SculptStamp};
use live_link::{LiveDocument, MaterialSpec};

#[test]
fn scene_editor_undo_redo_and_pie_isolation() {
    let mut ed = SceneEditor::new();
    let player = ed.create_node("player", None, [0.0, 5.0, 0.0], 75.0);
    ed.move_node(player, [2.0, 10.0, 0.0]).unwrap();
    let before_digest = ed.authored_digest();

    // PIE simulates physics falling down without mutating authored scene.
    let mut pie = ed.start_pie(NavGrid::new(8, 8, 1.0));
    pie.step_frames(60, 1.0 / 60.0);
    let pie_y = pie.runtime.entities.values().next().unwrap().pos[1];
    assert!(pie_y < 10.0, "expected gravity fall in PIE, got y={pie_y}");
    assert_eq!(ed.authored_digest(), before_digest);

    // Undo / redo transform edit cleanly.
    assert!(ed.undo());
    assert!((ed.nodes[&player].pos[0] - 0.0).abs() < 1e-12);
    assert!(ed.redo());
    assert_eq!(ed.authored_digest(), before_digest);
}

#[test]
fn prefabs_propagate_base_updates_while_preserving_instance_overrides() {
    let mut ed = SceneEditor::new();
    let mut props = BTreeMap::new();
    props.insert("color".into(), "olive".into());
    props.insert("hp".into(), "100".into());
    ed.register_prefab(PrefabTemplate {
        id: "crate_tpl".into(),
        default_mass_kg: 40.0,
        props,
    });

    let c1 = ed
        .instantiate_prefab("crate_tpl", "crate_a", [0.0; 3])
        .unwrap();
    let c2 = ed
        .instantiate_prefab("crate_tpl", "crate_b", [3.0, 0.0, 0.0])
        .unwrap();
    ed.set_instance_override(c1, "hp", "250").unwrap();

    // Update base prefab hp -> only un-overridden crate_b updates, crate_a keeps 250.
    let changed = ed.update_prefab_prop("crate_tpl", "hp", "120").unwrap();
    assert_eq!(changed, 1);
    assert_eq!(ed.nodes[&c1].props["hp"], "250");
    assert_eq!(ed.nodes[&c2].props["hp"], "120");
}

#[test]
fn visual_scripting_dag_evaluates_correctly() {
    let mut g = ScriptGraph::default();
    let speed = g.add_node(ScriptOp::Param("speed".into()));
    let mult = g.add_node(ScriptOp::Const(2.5));
    let boost = g.add_node(ScriptOp::Const(10.0));
    let scaled = g.add_node(ScriptOp::Mul(speed, mult));
    let sum = g.add_node(ScriptOp::Add(scaled, boost));
    let clamped = g.add_node(ScriptOp::Clamp {
        src: sum,
        min: 0.0,
        max: 50.0,
    });

    let mut params = BTreeMap::new();
    params.insert("speed".into(), 12.0);
    assert!((g.eval(clamped, &params).unwrap() - 40.0).abs() < 1e-12);
    params.insert("speed".into(), 30.0);
    assert!((g.eval(clamped, &params).unwrap() - 50.0).abs() < 1e-12);
}

#[test]
fn vfx_emitter_and_level_streaming_zones_work() {
    let mut fx = VfxEmitter::new([0.0, 1.0, 0.0], 20.0, 0.5, [1.0, 3.0, 0.0]);
    for _ in 0..10 {
        fx.step(0.05);
    }
    assert!(!fx.particles.is_empty());
    assert!(fx.particles.len() <= 11);

    let mut world = StreamingWorld::new(32.0);
    let (loaded1, unloaded1) = world.update_viewer([16.0, 0.0, 16.0], 24.0);
    assert!(!loaded1.is_empty());
    assert!(unloaded1.is_empty());

    let (loaded2, unloaded2) = world.update_viewer([200.0, 0.0, 200.0], 24.0);
    assert!(!loaded2.is_empty());
    assert!(!unloaded2.is_empty());
}

#[test]
fn live_link_cad_part_spawns_into_editor_and_pie() {
    let mut doc = LiveDocument::new();
    doc.publish_cad_part(
        "bridge_deck",
        [4.0, 0.5, 2.0],
        MaterialSpec::structural_steel(),
        64,
        96,
    )
    .unwrap();
    let mut ed = SceneEditor::new();
    let nid = ed
        .spawn_live_part_node(&doc, "bridge_deck", [0.0, 2.0, 0.0])
        .unwrap();
    assert!((ed.nodes[&nid].mass_kg - (4.0 * 7850.0)).abs() < 1e-9);
    let pie = ed.start_pie(NavGrid::new(4, 4, 1.0));
    assert_eq!(pie.runtime.entities.len(), 1);
}

#[test]
fn playable_level_export_and_import_round_trip() {
    let mut ed = SceneEditor::new();
    let spawn = ed.create_node("player_spawn", None, [2.0, 5.0, 18.0], 75.0);
    let _ = ed.set_instance_override(spawn, "kind", "spawn");
    let c1 = ed.create_node("crystal_north", None, [6.0, 6.0, -10.0], 1.0);
    let _ = ed.set_instance_override(c1, "kind", "crystal");
    let d1 = ed.create_node("drone_guard", None, [-12.0, 6.0, 4.0], 20.0);
    let _ = ed.set_instance_override(d1, "kind", "drone");

    let exported = ed.export_playable_level("habit_test");
    assert_eq!(exported.player_spawn, [2.0, 5.0, 18.0]);
    assert_eq!(exported.entities.len(), 3);

    let text = exported.to_text().expect("serialize");
    let parsed = live_link::level::PlayableLevel::from_text(&text).expect("parse");

    let mut reimported = SceneEditor::new();
    reimported.import_playable_level(&parsed);
    assert_eq!(reimported.nodes.len(), 3);
    let reexported = reimported.export_playable_level("habit_test");
    assert_eq!(reexported.entities.len(), 3);
    assert_eq!(reexported.player_spawn, [2.0, 5.0, 18.0]);
}

#[test]
fn scene_editor_brush_clamping_sculpt_undo_redo_and_bslevel_roundtrip() {
    let mut ed = SceneEditor::new();
    assert!((ed.brush_radius - 6.0).abs() < 1e-6);
    assert!((ed.brush_strength - 1.8).abs() < 1e-6);
    assert_eq!(ed.biome, LevelBiome::Alpine);
    assert!(ed.sculpt_stamps.is_empty());

    // Brush size and strength clamping + non-finite guard
    ed.set_brush(0.1, 99.0);
    assert!((ed.brush_radius - 1.5).abs() < 1e-6);
    assert!((ed.brush_strength - 6.0).abs() < 1e-6);

    ed.set_brush(50.0, 0.01);
    assert!((ed.brush_radius - 20.0).abs() < 1e-6);
    assert!((ed.brush_strength - 0.25).abs() < 1e-6);

    ed.set_brush(f32::NAN, 3.25);
    assert!((ed.brush_radius - 20.0).abs() < 1e-6);
    assert!((ed.brush_strength - 3.25).abs() < 1e-6);

    // Sculpt stamp Undo/Redo stack
    let s1 = SculptStamp {
        center: [4.0, 2.0, -6.0],
        radius: 6.0,
        delta_y: 2.5,
    };
    let s2 = SculptStamp {
        center: [-8.0, 3.0, 10.0],
        radius: 10.0,
        delta_y: -1.5,
    };
    ed.add_sculpt_stamp(s1);
    ed.add_sculpt_stamp(s2);
    assert_eq!(ed.sculpt_stamps.len(), 2);

    assert!(ed.undo_sculpt());
    assert_eq!(ed.sculpt_stamps, vec![s1]);
    assert!(ed.undo_sculpt());
    assert!(ed.sculpt_stamps.is_empty());
    assert!(!ed.undo_sculpt());

    assert!(ed.redo_sculpt());
    assert_eq!(ed.sculpt_stamps, vec![s1]);
    assert!(ed.redo_sculpt());
    assert_eq!(ed.sculpt_stamps, vec![s1, s2]);
    assert!(!ed.redo_sculpt());

    // BSLEVEL export -> text -> parse -> import preserves sculpt_stamps + biome
    ed.biome = LevelBiome::Volcanic;
    let spawn = ed.create_node("player_spawn", None, [0.0, 4.0, 12.0], 75.0);
    ed.set_instance_override(spawn, "kind", "spawn").unwrap();

    let exported = ed.export_playable_level("volcanic_arena");
    assert_eq!(exported.biome, LevelBiome::Volcanic);
    assert_eq!(exported.sculpt_stamps, vec![s1, s2]);

    let text = exported.to_text().expect("serialize volcanic level");
    assert!(text.contains("biome,volcanic\n"));
    let parsed = live_link::level::PlayableLevel::from_text(&text).expect("parse volcanic level");

    let mut reimported = SceneEditor::new();
    reimported.import_playable_level(&parsed);
    assert_eq!(reimported.biome, LevelBiome::Volcanic);
    assert_eq!(reimported.sculpt_stamps, vec![s1, s2]);
    let reexported = reimported.export_playable_level("volcanic_arena");
    assert_eq!(reexported.biome, LevelBiome::Volcanic);
    assert_eq!(reexported.sculpt_stamps, vec![s1, s2]);
}
