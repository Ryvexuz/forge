//! Real E2E tests for Game Editor Authoring Surfaces (`GAP2-05`, Node 4.2):
//! - Prefab template prop propagation vs sticky instance overrides
//! - Biome switching (`Alpine` / `Forest` / `Volcanic`)
//! - PIE `ScriptGraph` rule execution & live `VfxEmitter` particle preview
//! - v1 + v2 `.bslevel` and `level.habit` save/load parity alongside the 5 fixed grid tools

use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    habit_editor::{Action as H, AuthoringAction, Tool},
    modes_ui::ModeUiAction as UI,
    win32_host::HostEvent as E,
};
use game_editor::{
    HabitProject, PrefabTemplate, ScriptGraph, ScriptOp, ScriptRule, VfxEmitterSpec,
};
use game_runtime::play::PlayableGame;
use live_link::level::{LevelBiome, PlayableLevel};
use std::collections::BTreeMap;
use std::fs;

fn unique_dir(tag: &str) -> std::path::PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), tag)
}

fn do_habit(app: &mut App, action: H) {
    app.execute_mode_ui_action(UI::Habit(action))
        .unwrap_or_else(|e| panic!("habit action {action:?} failed: {e}"));
}

#[test]
fn prefab_propagation_sticky_overrides_biome_pie_script_vfx_and_v1_v2_bslevel_parity() {
    // --- Track 1: Pure v1 trail remains HABIT 1 and exports parity-checked .bslevel ---
    let v1_dir = unique_dir("habit-auth-v1");
    let mut app_v1 = App::new_cpu_preview();
    app_v1
        .execute_mode_ui_action(UI::ImageApplyProcGraph)
        .unwrap();
    app_v1.open_trail_folder(&v1_dir).unwrap();

    // Exercise all 5 existing fixed grid tools (Spawn, Crystal, Prop, Rise, Erase).
    do_habit(&mut app_v1, H::Select(Tool::Spawn));
    do_habit(&mut app_v1, H::Place(0, 10));
    do_habit(&mut app_v1, H::Select(Tool::Crystal));
    do_habit(&mut app_v1, H::Place(0, 0));
    do_habit(&mut app_v1, H::Select(Tool::Prop));
    do_habit(&mut app_v1, H::Place(10, 0));
    do_habit(&mut app_v1, H::Select(Tool::Rise));
    do_habit(&mut app_v1, H::Place(-10, 0));
    do_habit(&mut app_v1, H::Select(Tool::Erase));
    do_habit(&mut app_v1, H::Place(10, 0));
    do_habit(&mut app_v1, H::Save);

    let v1_habit_text = fs::read_to_string(v1_dir.join("trail-001/level.habit")).unwrap();
    assert!(
        v1_habit_text.starts_with("HABIT 1\n"),
        "v1 trail without authoring extensions must remain HABIT 1"
    );
    let v1_bs_path = v1_dir.join("trail-v1.bslevel");
    let v1_exported = app_v1.habit_export_bslevel(&v1_bs_path).unwrap();
    let v1_reloaded = PlayableLevel::load_from_path(&v1_bs_path).unwrap();
    assert_eq!(v1_reloaded, v1_exported);
    assert_eq!(v1_reloaded.biome, LevelBiome::Alpine);
    assert_eq!(v1_reloaded.sculpt_stamps.len(), 1);
    let v1_game = PlayableGame::from_habit(&v1_reloaded).unwrap();
    assert_eq!(v1_game.crystals.len(), 1);

    // --- Track 2: Additive v2 authoring surfaces in Habit Editor ---
    let v2_dir = unique_dir("habit-auth-v2");
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    app.open_trail_folder(&v2_dir).unwrap();

    // Base grid placements via the unchanged 5 tools.
    do_habit(&mut app, H::Place(0, 10));
    do_habit(&mut app, H::Select(Tool::Crystal));
    do_habit(&mut app, H::Place(0, 0));
    do_habit(&mut app, H::Select(Tool::Rise));
    do_habit(&mut app, H::Place(-14, 4));

    // Biome switching via UI action and explicit setter.
    assert_eq!(app.habit_authoring_ext().unwrap().biome, LevelBiome::Alpine);
    do_habit(&mut app, H::Authoring(AuthoringAction::CycleBiome));
    assert_eq!(app.habit_authoring_ext().unwrap().biome, LevelBiome::Forest);
    do_habit(&mut app, H::Authoring(AuthoringAction::CycleBiome));
    assert_eq!(
        app.habit_authoring_ext().unwrap().biome,
        LevelBiome::Volcanic
    );

    // Prefab template registration, instantiation, propagation vs sticky override.
    let mut props = BTreeMap::new();
    props.insert("kind".into(), "prop".into());
    props.insert("tint".into(), "amber".into());
    props.insert("finish".into(), "matte".into());
    app.habit_register_prefab(PrefabTemplate {
        id: "watch_pillar".into(),
        default_mass_kg: 16.0,
        props,
    })
    .unwrap();
    app.habit_instantiate_prefab("watch_pillar", "pillar_west", -8, 0)
        .unwrap();
    app.habit_instantiate_prefab("watch_pillar", "pillar_east", 8, 0)
        .unwrap();

    // Sticky override on pillar_east for "tint".
    app.habit_set_prefab_instance_override("pillar_east", "tint", "emerald")
        .unwrap();

    // Propagate "tint" -> only pillar_west updates; pillar_east retains sticky "emerald".
    let updated = app
        .habit_update_prefab_prop("watch_pillar", "tint", "cobalt")
        .unwrap();
    assert_eq!(updated, 1);
    {
        let ext = app.habit_authoring_ext().unwrap();
        let west = ext
            .prefab_instances
            .iter()
            .find(|p| p.instance_name == "pillar_west")
            .unwrap();
        let east = ext
            .prefab_instances
            .iter()
            .find(|p| p.instance_name == "pillar_east")
            .unwrap();
        assert_eq!(west.props["tint"], "cobalt");
        assert!(!west.overridden_keys.contains("tint"));
        assert_eq!(east.props["tint"], "emerald");
        assert!(east.overridden_keys.contains("tint"));
    }

    // Propagate non-overridden "finish" -> both instances update.
    let updated_finish = app
        .habit_update_prefab_prop("watch_pillar", "finish", "gloss")
        .unwrap();
    assert_eq!(updated_finish, 2);

    // Add PIE ScriptGraph rules + VFX emitter spec.
    let mut score_rule = ScriptGraph::default();
    let c = score_rule.add_node(ScriptOp::Param("collected".into()));
    let w = score_rule.add_node(ScriptOp::Const(100.0));
    let m = score_rule.add_node(ScriptOp::Mul(c, w));
    let base = score_rule.add_node(ScriptOp::Const(50.0));
    let out = score_rule.add_node(ScriptOp::Add(m, base));
    app.habit_add_script_rule(ScriptRule {
        name: "score_bonus".into(),
        graph: score_rule,
        output: out,
    })
    .unwrap();

    let mut vfx_rate_rule = ScriptGraph::default();
    let c2 = vfx_rate_rule.add_node(ScriptOp::Param("collected".into()));
    let w2 = vfx_rate_rule.add_node(ScriptOp::Const(30.0));
    let m2 = vfx_rate_rule.add_node(ScriptOp::Mul(c2, w2));
    let b2 = vfx_rate_rule.add_node(ScriptOp::Const(15.0));
    let out2 = vfx_rate_rule.add_node(ScriptOp::Add(m2, b2));
    app.habit_add_script_rule(ScriptRule {
        name: "vfx_rate:ash_plume".into(),
        graph: vfx_rate_rule,
        output: out2,
    })
    .unwrap();

    app.habit_add_vfx_emitter(VfxEmitterSpec {
        name: "ash_plume".into(),
        origin: [0.0, 1.5, -4.0],
        emit_rate_hz: 15.0,
        particle_life_s: 1.2,
        initial_vel: [0.5, 4.2, -0.3],
    })
    .unwrap();

    // Live editor-side VFX particle preview advances deterministically and renders cleanly.
    let preview_particles = app.habit_step_vfx_preview(30, 1.0 / 60.0).unwrap();
    assert!(
        preview_particles > 0,
        "editor live VFX preview must spawn particles"
    );
    assert_eq!(
        app.habit_vfx_preview_particles().unwrap(),
        preview_particles
    );
    app.step_and_render().unwrap();

    // Start PIE and verify biome, ScriptGraph rules, and live VFX particle emission!
    do_habit(&mut app, H::Play);
    let snap0 = app.habit_pie_snapshot().unwrap();
    assert_eq!(snap0.biome, LevelBiome::Volcanic);
    assert_eq!(snap0.score, 0);
    assert!(!snap0.sprint_enabled);
    assert_eq!(snap0.rule_values.get("score_bonus"), Some(&50.0));
    assert_eq!(snap0.rule_values.get("vfx_rate:ash_plume"), Some(&15.0));
    assert_eq!(snap0.total_particles, 0);

    // Move forward to collect the crystal.
    for _ in 0..8 {
        do_habit(&mut app, H::Move(1, 0));
        if app.habit_pie_snapshot().unwrap().score == 1 {
            break;
        }
    }
    let snap1 = app.habit_pie_snapshot().unwrap();
    assert_eq!(snap1.score, 1);
    assert!(snap1.sprint_enabled);
    assert_eq!(snap1.rule_values.get("score_bonus"), Some(&150.0));
    assert_eq!(snap1.rule_values.get("vfx_rate:ash_plume"), Some(&45.0));
    assert!(
        snap1.total_particles > 0,
        "PIE VfxEmitter must emit particles during play"
    );
    assert!(*snap1.emitter_particle_counts.get("ash_plume").unwrap_or(&0) > 0);
    app.step_and_render().unwrap();

    // Stop Play, save v2 trail, and verify HABIT 2 persistence + reload in a fresh Studio instance.
    do_habit(&mut app, H::Play);
    do_habit(&mut app, H::Save);

    let v2_habit_path = v2_dir.join("trail-001/level.habit");
    let v2_habit_text = fs::read_to_string(&v2_habit_path).unwrap();
    assert!(
        v2_habit_text.starts_with("HABIT 2\n"),
        "v2 authoring trail must serialize as HABIT 2"
    );
    let parsed_v2 = HabitProject::from_text(&v2_habit_text).unwrap();
    assert_eq!(parsed_v2.to_text().unwrap(), v2_habit_text);
    assert_eq!(parsed_v2.scene.biome, LevelBiome::Volcanic);

    // Export v2 .bslevel and verify save/load parity with PlayableLevel and PlayableGame.
    let v2_bs_path = v2_dir.join("trail-v2.bslevel");
    let v2_exported = app.habit_export_bslevel(&v2_bs_path).unwrap();
    let v2_reloaded = PlayableLevel::load_from_path(&v2_bs_path).unwrap();
    assert_eq!(v2_reloaded, v2_exported);
    assert_eq!(v2_reloaded.biome, LevelBiome::Volcanic);
    assert_eq!(v2_reloaded.entities.len(), 4); // spawn + crystal + 2 prefab props
    assert_eq!(v2_reloaded.sculpt_stamps.len(), 1);
    let v2_game = PlayableGame::from_habit(&v2_reloaded).unwrap();
    assert_eq!(v2_game.biome_theme.biome, LevelBiome::Volcanic);
    assert_eq!(v2_game.props.len(), 2);
    assert_eq!(v2_game.crystals.len(), 1);

    // Reopen saved trail-001 in a brand-new DesktopStudioApp instance!
    let mut reopened = App::new_cpu_preview();
    reopened.open_trail_folder(&v2_dir).unwrap();
    reopened.handle_event(E::LoadLevel).unwrap();
    assert!(
        reopened.mode_status.contains("Opened trail-001"),
        "{}",
        reopened.mode_status
    );
    let ext = reopened.habit_authoring_ext().unwrap();
    assert_eq!(ext.biome, LevelBiome::Volcanic);
    assert_eq!(ext.prefabs.len(), 1);
    assert_eq!(ext.prefab_instances.len(), 2);
    let east = ext
        .prefab_instances
        .iter()
        .find(|p| p.instance_name == "pillar_east")
        .unwrap();
    let west = ext
        .prefab_instances
        .iter()
        .find(|p| p.instance_name == "pillar_west")
        .unwrap();
    assert_eq!(west.props["tint"], "cobalt");
    assert_eq!(east.props["tint"], "emerald");
    assert!(east.overridden_keys.contains("tint"));
    assert_eq!(ext.script_rules.len(), 2);
    assert_eq!(ext.vfx_emitters.len(), 1);

    // Re-export .bslevel from reopened app and assert exact parity with pre-reload .bslevel!
    let reopened_bs_path = v2_dir.join("trail-v2-reopened.bslevel");
    let reopened_bs = reopened.habit_export_bslevel(&reopened_bs_path).unwrap();
    assert_eq!(reopened_bs, v2_reloaded);
}

#[test]
fn authoring_panel_buttons_work_without_breaking_existing_grid_tools() {
    let dir = unique_dir("habit-auth-ui");
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    app.open_trail_folder(&dir).unwrap();

    // Occupy the first default prefab slot (-12, -12) with a grid prop first;
    // PlaceDefaultPrefab must respect layout occupancy and pick a free cell.
    do_habit(&mut app, H::Select(Tool::Prop));
    do_habit(&mut app, H::Place(-12, -12));

    // Click BIOME, PREFAB, RULE, VFX additive buttons in the left panel.
    assert!(app.click_mode_ui(80, 544).unwrap()); // BIOME -> Forest
    assert_eq!(app.habit_authoring_ext().unwrap().biome, LevelBiome::Forest);

    assert!(app.click_mode_ui(180, 544).unwrap()); // PREFAB -> places beacon_1 on free cell
    assert_eq!(app.habit_authoring_ext().unwrap().prefab_instances.len(), 1);
    let placed = &app.habit_authoring_ext().unwrap().prefab_instances[0];
    assert_ne!(
        (placed.x, placed.z),
        (-12, -12),
        "PlaceDefaultPrefab must skip cell occupied by layout item"
    );
    let (px, pz) = (placed.x, placed.z);

    // Grid placement onto a cell occupied by a prefab instance must be refused.
    do_habit(&mut app, H::Select(Tool::Crystal));
    let occ_err = app
        .execute_mode_ui_action(UI::Habit(H::Place(px, pz)))
        .expect_err("grid tool must not overwrite prefab cell");
    assert!(occ_err.contains("Cell occupied"), "{occ_err}");

    assert!(app.click_mode_ui(80, 574).unwrap()); // RULE -> adds score_bonus
    assert_eq!(app.habit_authoring_ext().unwrap().script_rules.len(), 1);

    assert!(app.click_mode_ui(180, 574).unwrap()); // VFX -> adds spark_fountain + steps preview
    assert_eq!(app.habit_authoring_ext().unwrap().vfx_emitters.len(), 1);
    assert!(app.habit_vfx_preview_particles().unwrap() > 0);

    // Existing SPAWN & CRYSTAL map clicks still work identically.
    do_habit(&mut app, H::Select(Tool::Spawn));
    assert!(app.click_mode_ui(660, 426).unwrap()); // Spawn
    assert!(app.click_mode_ui(108, 202).unwrap()); // Select Crystal
    assert!(app.click_mode_ui(660, 366).unwrap()); // Crystal
    app.step_and_render().unwrap();
}

#[cfg(unix)]
#[test]
fn habit_export_bslevel_refuses_symlinked_target_and_parent() {
    use std::os::unix::fs::symlink;

    let dir = unique_dir("habit-auth-symlink");
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    app.open_trail_folder(&dir).unwrap();
    do_habit(&mut app, H::Place(0, 10));
    do_habit(&mut app, H::Select(Tool::Crystal));
    do_habit(&mut app, H::Place(0, 0));

    let victim = dir.join("victim.txt");
    fs::write(&victim, "KEEP_ME").unwrap();
    let link_target = dir.join("evil.bslevel");
    symlink(&victim, &link_target).unwrap();
    let err = app
        .habit_export_bslevel(&link_target)
        .expect_err("Studio habit_export_bslevel must refuse symlinked target");
    assert!(err.contains("refusing"), "{err}");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "KEEP_ME");

    let real_sub = dir.join("real_sub");
    fs::create_dir_all(&real_sub).unwrap();
    let link_parent = dir.join("link_sub");
    symlink(&real_sub, &link_parent).unwrap();
    let err_parent = app
        .habit_export_bslevel(&link_parent.join("out.bslevel"))
        .expect_err("Studio habit_export_bslevel must refuse symlinked parent dir");
    assert!(err_parent.contains("symlink"), "{err_parent}");
    assert!(!real_sub.join("out.bslevel").exists());
}
