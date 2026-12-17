//! Real E2E tests for `HabitProject` v2 additive serialization, prefab propagation vs
//! sticky overrides, biome switching, PIE `ScriptGraph` + `VfxEmitter` evaluation,
//! and v1+v2 `.bslevel` save/load parity (`GAP2-05`).

use asset_db::AssetKind;
use game_editor::{
    HabitProject, PrefabTemplate, SceneEditor, ScriptGraph, ScriptOp::*, ScriptRule, VfxEmitterSpec,
};
use game_runtime::{play::PlayableGame, win32_game::InputState};
use live_link::{
    LiveDocument,
    level::{LevelBiome, PlayableLevel, SculptStamp},
};
use std::collections::BTreeMap;

const HERO: &str = "textures://hero/painted_albedo.png";

fn make_doc() -> (LiveDocument, asset_db::AssetId) {
    let mut doc = LiveDocument::new();
    let hero = doc.db.upsert(
        HERO,
        AssetKind::Texture,
        [220, 90, 40, 255].repeat(4),
        BTreeMap::from([
            ("width".into(), "2".into()),
            ("height".into(), "2".into()),
            ("format".into(), "rgba8".into()),
        ]),
    );
    (doc, hero)
}

fn make_v1_project(hero: asset_db::AssetId) -> HabitProject {
    let mut scene = SceneEditor::new();
    let spawn = scene.create_node("Spawn", None, [0.0, 0.0, 10.0], 10.0);
    scene.set_instance_override(spawn, "kind", "spawn").unwrap();
    scene.nodes.get_mut(&spawn).unwrap().asset_id = Some(hero);
    let gem = scene.create_node("Gem1", None, [0.0, 0.0, 2.0], 10.0);
    scene.set_instance_override(gem, "kind", "crystal").unwrap();
    scene.set_brush(6.0, 0.5);
    scene.add_sculpt_stamp(SculptStamp {
        center: [0.0, 0.0, 10.0],
        radius: 6.0,
        delta_y: 0.5,
    });
    let mut sprint = ScriptGraph::default();
    let output = sprint.add_node(Param("collected".into()));
    HabitProject {
        scene,
        name: "ParityTrail".into(),
        sprint,
        output,
    }
}

#[test]
fn v2_prefab_propagation_vs_sticky_overrides_biome_pie_rules_vfx_and_bslevel_parity() {
    let (mut doc, hero) = make_doc();

    // 1. Pure v1 project stays HABIT 1 and exports valid .bslevel with parity.
    let v1 = make_v1_project(hero);
    assert_eq!(v1.format_version(), 1);
    let v1_text = v1.to_text().unwrap();
    assert!(v1_text.starts_with("HABIT 1\n"));
    let v1_reloaded = HabitProject::from_text(&v1_text).unwrap();
    assert_eq!(v1_reloaded.to_text().unwrap(), v1_text);
    assert!(v1_reloaded.scene.prefabs.is_empty());
    assert!(v1_reloaded.scene.script_rules.is_empty());
    assert!(v1_reloaded.scene.vfx_emitters.is_empty());

    let dir = std::env::temp_dir().join(format!("habit-v2-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let v1_bs_path = dir.join("v1.bslevel");
    let v1_bs = v1.save_bslevel(&v1_bs_path).unwrap();
    let v1_bs_reloaded = PlayableLevel::load_from_path(&v1_bs_path).unwrap();
    assert_eq!(v1_bs_reloaded, v1_bs);
    assert_eq!(v1_bs_reloaded.biome, LevelBiome::Alpine);
    let v1_game = PlayableGame::from_habit(&v1_bs_reloaded).unwrap();
    assert_eq!(v1_game.crystals.len(), 1);

    // 2. Extend additively into v2: biome, prefabs + sticky override, ScriptGraph rules, VFX.
    let mut v2 = make_v1_project(hero);
    assert_eq!(v2.scene.cycle_biome(), LevelBiome::Forest);
    assert_eq!(v2.scene.cycle_biome(), LevelBiome::Volcanic);

    let mut tpl_props = BTreeMap::new();
    tpl_props.insert("kind".into(), "prop".into());
    tpl_props.insert("color".into(), "amber".into());
    tpl_props.insert("material".into(), "basalt".into());
    v2.scene.register_prefab(PrefabTemplate {
        id: "obelisk".into(),
        default_mass_kg: 24.0,
        props: tpl_props,
    });
    let inst_a = v2
        .scene
        .instantiate_prefab("obelisk", "ObeliskA", [-10.0, 0.0, 0.0])
        .unwrap();
    let inst_b = v2
        .scene
        .instantiate_prefab("obelisk", "ObeliskB", [10.0, 0.0, 0.0])
        .unwrap();
    // Sticky override on inst_b for "color".
    v2.scene
        .set_instance_override(inst_b, "color", "jade")
        .unwrap();

    // Propagate "color" -> only inst_a updates; inst_b keeps sticky "jade".
    let prop_count = v2
        .scene
        .update_prefab_prop("obelisk", "color", "crimson")
        .unwrap();
    assert_eq!(prop_count, 1);
    assert_eq!(v2.scene.nodes[&inst_a].props["color"], "crimson");
    assert!(!v2.scene.nodes[&inst_a].overridden_keys.contains("color"));
    assert_eq!(v2.scene.nodes[&inst_b].props["color"], "jade");
    assert!(v2.scene.nodes[&inst_b].overridden_keys.contains("color"));

    // Propagate non-overridden "material" -> both instances update.
    let mat_count = v2
        .scene
        .update_prefab_prop("obelisk", "material", "obsidian")
        .unwrap();
    assert_eq!(mat_count, 2);
    assert_eq!(v2.scene.nodes[&inst_a].props["material"], "obsidian");
    assert_eq!(v2.scene.nodes[&inst_b].props["material"], "obsidian");

    // Add PIE ScriptGraph rules: score_bonus = collected * 100 + 25, and vfx_rate:lava_vent = 10 + collected * 40
    let mut bonus_graph = ScriptGraph::default();
    let c = bonus_graph.add_node(Param("collected".into()));
    let h = bonus_graph.add_node(Const(100.0));
    let m = bonus_graph.add_node(Mul(c, h));
    let b = bonus_graph.add_node(Const(25.0));
    let bonus_out = bonus_graph.add_node(Add(m, b));
    v2.scene
        .add_script_rule(ScriptRule {
            name: "score_bonus".into(),
            graph: bonus_graph,
            output: bonus_out,
        })
        .unwrap();

    let mut rate_graph = ScriptGraph::default();
    let c2 = rate_graph.add_node(Param("collected".into()));
    let s2 = rate_graph.add_node(Const(40.0));
    let m2 = rate_graph.add_node(Mul(c2, s2));
    let base2 = rate_graph.add_node(Const(10.0));
    let rate_out = rate_graph.add_node(Add(m2, base2));
    v2.scene
        .add_script_rule(ScriptRule {
            name: "vfx_rate:lava_vent".into(),
            graph: rate_graph,
            output: rate_out,
        })
        .unwrap();

    v2.scene
        .add_vfx_emitter(VfxEmitterSpec {
            name: "lava_vent".into(),
            origin: [0.0, 1.0, -4.0],
            emit_rate_hz: 10.0,
            particle_life_s: 1.5,
            initial_vel: [0.2, 5.0, 0.0],
        })
        .unwrap();

    assert_eq!(v2.format_version(), 2);
    let v2_habit_path = dir.join("v2.habit");
    v2.save(&v2_habit_path).unwrap();
    let v2_text = std::fs::read_to_string(&v2_habit_path).unwrap();
    assert!(v2_text.starts_with("HABIT 2\n"));

    // Reload v2 .habit and verify exact canonical parity.
    let v2_reloaded = HabitProject::load(&v2_habit_path).unwrap();
    assert_eq!(v2_reloaded.to_text().unwrap(), v2_text);
    assert_eq!(v2_reloaded.scene.biome, LevelBiome::Volcanic);
    assert_eq!(v2_reloaded.scene.prefabs.len(), 1);
    assert_eq!(v2_reloaded.scene.nodes[&inst_a].props["color"], "crimson");
    assert_eq!(v2_reloaded.scene.nodes[&inst_b].props["color"], "jade");
    assert!(
        v2_reloaded.scene.nodes[&inst_b]
            .overridden_keys
            .contains("color")
    );
    assert_eq!(v2_reloaded.scene.script_rules.len(), 2);
    assert_eq!(v2_reloaded.scene.vfx_emitters.len(), 1);

    // Clear sticky override on reloaded project -> snaps back to template value.
    let mut v2_clear = HabitProject::load(&v2_habit_path).unwrap();
    v2_clear
        .scene
        .clear_instance_override(inst_b, "color")
        .unwrap();
    assert_eq!(v2_clear.scene.nodes[&inst_b].props["color"], "crimson");
    assert!(
        !v2_clear.scene.nodes[&inst_b]
            .overridden_keys
            .contains("color")
    );

    // 3. Export v2 .bslevel and verify round-trip parity & PlayableGame execution.
    let v2_bs_path = dir.join("v2.bslevel");
    let v2_bs = v2_reloaded.save_bslevel(&v2_bs_path).unwrap();
    let v2_bs_reloaded = PlayableLevel::load_from_path(&v2_bs_path).unwrap();
    assert_eq!(v2_bs_reloaded, v2_bs);
    assert_eq!(v2_bs_reloaded.biome, LevelBiome::Volcanic);
    assert_eq!(v2_bs_reloaded.entities.len(), 4); // spawn + gem + 2 prefab props
    let v2_game = PlayableGame::from_habit(&v2_bs_reloaded).unwrap();
    assert_eq!(v2_game.biome_theme.biome, LevelBiome::Volcanic);
    assert_eq!(v2_game.props.len(), 2);
    assert_eq!(v2_game.crystals.len(), 1);

    // 4. PIE evaluation of ScriptGraph rules + VfxEmitter particles + reset.
    let mut pie = v2_reloaded.start_pie(&mut doc).unwrap();
    assert_eq!(pie.game().biome_theme.biome, LevelBiome::Volcanic);
    assert_eq!(pie.rule_value("score_bonus"), Some(25.0));
    assert_eq!(pie.rule_value("vfx_rate:lava_vent"), Some(10.0));
    assert_eq!(pie.total_particles(), 0);

    let forward = InputState {
        forward: true,
        sprint: true,
        ..InputState::default()
    };
    for _ in 0..80 {
        pie.step(&forward);
        if pie.game().score() == 1 {
            break;
        }
    }
    assert_eq!(pie.game().score(), 1);
    assert!(pie.sprint_enabled());
    assert_eq!(pie.rule_value("score_bonus"), Some(125.0));
    assert_eq!(pie.rule_value("vfx_rate:lava_vent"), Some(50.0));
    assert!(
        pie.total_particles() > 0,
        "VFX emitter should have spawned particles"
    );
    assert!((pie.emitters()[0].1.emit_rate_hz - 50.0).abs() < 1e-9);

    // Reset clears tick, score, rules, and particles cleanly.
    pie.step(&InputState {
        reset_pressed: true,
        ..InputState::default()
    });
    assert_eq!(pie.game().score(), 0);
    assert_eq!(pie.tick(), 0);
    assert_eq!(pie.total_particles(), 0);
    assert_eq!(pie.rule_value("score_bonus"), Some(25.0));

    // 5. Negative fail-closed tests: v2 record inside HABIT 1, cyclic rule, dangling prefab.
    let v2_in_v1 = format!("{v1_text}prefab,bad,10\n");
    assert!(HabitProject::from_text(&v2_in_v1).is_err());

    let mut cyclic = make_v1_project(hero);
    let mut bad_graph = ScriptGraph::default();
    bad_graph.add_node(Add(0, 0));
    cyclic.scene.script_rules.push(ScriptRule {
        name: "bad_cycle".into(),
        graph: bad_graph,
        output: 0,
    });
    assert!(cyclic.to_text().unwrap_err().contains("cycle"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unsafe_script_param_names_in_rules_and_sprint() {
    let (_doc, hero) = make_doc();
    let mut project = make_v1_project(hero);

    let mut bad_rule_graph = ScriptGraph::default();
    let p = bad_rule_graph.add_node(Param("collected,injected".into()));
    let bad_rule = ScriptRule {
        name: "bad_param".into(),
        graph: bad_rule_graph,
        output: p,
    };
    assert!(
        project
            .scene
            .add_script_rule(bad_rule.clone())
            .unwrap_err()
            .contains("invalid param name")
    );

    // Direct mutation bypassing add_script_rule must still fail in HabitProject::level().
    project.scene.script_rules.push(bad_rule);
    assert!(
        project
            .to_text()
            .unwrap_err()
            .contains("invalid Habit script rule param")
    );
    project.scene.script_rules.clear();

    // Newline injection in sprint Param must also fail closed.
    project.sprint.ops[0] = Param("collected\nnode,99,evil,prop,0,0,0,1,0,-,false".into());
    assert!(
        project
            .to_text()
            .unwrap_err()
            .contains("invalid Habit sprint param")
    );
    assert!(project.export_bslevel().is_err());
}

#[cfg(unix)]
#[test]
fn save_bslevel_and_save_refuse_symlinked_targets_and_parents() {
    use std::os::unix::fs::symlink;

    let (_doc, hero) = make_doc();
    let project = make_v1_project(hero);

    let dir = std::env::temp_dir().join(format!("habit-v2-symlink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Existing symlinked .bslevel target must be refused without touching victim.
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "DO_NOT_OVERWRITE").unwrap();
    let linked_bs = dir.join("linked.bslevel");
    symlink(&victim, &linked_bs).unwrap();
    let err = project
        .save_bslevel(&linked_bs)
        .expect_err("symlinked .bslevel target must be refused");
    assert!(err.contains("refusing"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "DO_NOT_OVERWRITE"
    );

    // 2. Dangling symlinked .bslevel target must be refused without creating target.
    let dangling_target = dir.join("never_created.bslevel");
    let dangling_link = dir.join("dangling.bslevel");
    symlink(&dangling_target, &dangling_link).unwrap();
    assert!(project.save_bslevel(&dangling_link).is_err());
    assert!(!dangling_target.exists());

    // 3. Symlinked parent directory must be refused for both save_bslevel and save.
    let real_parent = dir.join("real_parent");
    std::fs::create_dir_all(&real_parent).unwrap();
    let linked_parent = dir.join("linked_parent");
    symlink(&real_parent, &linked_parent).unwrap();

    let nested_bs = linked_parent.join("out.bslevel");
    let err_parent = project
        .save_bslevel(&nested_bs)
        .expect_err("symlinked parent dir must be refused");
    assert!(err_parent.contains("symlink"), "{err_parent}");
    assert!(!real_parent.join("out.bslevel").exists());

    let nested_habit = linked_parent.join("out.habit");
    let err_habit_parent = project
        .save(&nested_habit)
        .expect_err("symlinked parent dir must be refused for .habit");
    assert!(err_habit_parent.contains("symlink"), "{err_habit_parent}");
    assert!(!real_parent.join("out.habit").exists());

    let linked_habit = dir.join("linked.habit");
    symlink(&victim, &linked_habit).unwrap();
    assert!(project.save(&linked_habit).is_err());
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "DO_NOT_OVERWRITE"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
