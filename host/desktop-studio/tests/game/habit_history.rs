//! Exercise the real Habit controls, extension API, copy format and offline replay.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    habit_editor::{Action as H, AuthoringAction as Extra, AuthoringExt, Tool},
    modes_ui::ModeUiAction as UI,
    win32_host::HostEvent,
};
use game_editor::{
    HabitProject, PrefabTemplate, ScriptGraph, ScriptOp, ScriptRule, VfxEmitterSpec,
};
use live_link::level::{LevelBiome, PlayableLevel};
use std::{collections::BTreeMap, fs, path::PathBuf};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "habit-history",
        ))
    }

    fn editor(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
        app.open_trail_folder(&self.0).unwrap();
        for action in [H::Place(0, 10), H::Select(Tool::Crystal), H::Place(0, 0)] {
            act(&mut app, action);
        }
        app
    }

    fn reopen(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.open_trail_folder(&self.0).unwrap();
        act(&mut app, H::Open);
        app
    }

    fn level(&self, app: &mut App) -> PlayableLevel {
        let path = self.0.join("current.bslevel");
        let exported = app.habit_export_bslevel(&path).unwrap();
        let loaded = PlayableLevel::load_from_path(&path).unwrap();
        assert_eq!(loaded, exported);
        loaded
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn act(app: &mut App, action: H) {
    app.execute_mode_ui_action(UI::Habit(action))
        .unwrap_or_else(|error| panic!("{action:?} failed {error}"));
}
fn fail(app: &mut App, action: H) -> String {
    app.execute_mode_ui_action(UI::Habit(action)).unwrap_err()
}
fn ext(app: &App) -> AuthoringExt {
    app.habit_authoring_ext().unwrap().clone()
}
fn dirty(app: &App) -> bool {
    app.unsaved_documents().contains(&"Level")
}
fn finish(app: &mut App) {
    act(app, H::Play);
    for _ in 0..5 {
        act(app, H::Move(1, 0));
    }
    let snapshot = app.habit_pie_snapshot().unwrap();
    assert_eq!(snapshot.score, 1);
    assert_eq!(snapshot.tick, 43);
    act(app, H::Play);
}
fn pillar() -> PrefabTemplate {
    PrefabTemplate {
        id: "pillar".into(),
        default_mass_kg: 8.,
        props: BTreeMap::from([
            ("kind".into(), "prop".into()),
            ("color".into(), "amber".into()),
        ]),
    }
}
fn rule() -> ScriptRule {
    let mut graph = ScriptGraph::default();
    let output = graph.add_node(ScriptOp::Param("collected".into()));
    ScriptRule {
        name: "picked".into(),
        graph,
        output,
    }
}
fn fountain() -> VfxEmitterSpec {
    VfxEmitterSpec {
        name: "fountain".into(),
        origin: [0., 1., 0.],
        emit_rate_hz: 30.,
        particle_life_s: 1.5,
        initial_vel: [0., 1., 0.],
    }
}

#[test]
fn panel_and_sculpt_undo_together_then_save_reopen_and_replay() {
    let dir = Folder::new();
    let mut app = dir.editor();
    act(&mut app, H::Save);
    let saved = fs::read_to_string(dir.0.join("trail-001/level.habit")).unwrap();
    assert!(saved.starts_with("HABIT 1\n"));
    let mut states = vec![(ext(&app), dir.level(&mut app))];
    for (x, y) in [(80, 544), (180, 544), (80, 574), (180, 574)] {
        assert!(app.click_mode_ui(x, y).unwrap());
        states.push((ext(&app), dir.level(&mut app)));
    }
    assert_eq!(states[1].0.biome, LevelBiome::Forest);
    assert_eq!(states[2].0.prefab_instances.len(), 1);
    assert_eq!(states[3].0.script_rules.len(), 1);
    assert_eq!(states[4].0.vfx_emitters.len(), 1);
    assert!(app.habit_vfx_preview_particles().unwrap() > 0);
    act(&mut app, H::Select(Tool::Rise));
    act(&mut app, H::Place(12, 4));
    states.push((ext(&app), dir.level(&mut app)));
    assert_eq!(states[5].1.sculpt_stamps.len(), 1);

    for (i, (expected, level)) in states[..5].iter().enumerate().rev() {
        app.handle_event(HostEvent::Undo).unwrap();
        assert_eq!(ext(&app), *expected, "undo {i}");
        assert_eq!(dir.level(&mut app), *level, "undo {i}");
        assert_eq!(dirty(&app), i != 0);
        if expected.vfx_emitters.is_empty() {
            assert_eq!(app.habit_vfx_preview_particles().unwrap(), 0);
        }
    }
    for (expected, level) in &states[1..] {
        app.handle_event(HostEvent::Redo).unwrap();
        assert_eq!(ext(&app), *expected);
        assert_eq!(dir.level(&mut app), *level);
    }
    assert!(app.habit_step_vfx_preview(30, 1. / 60.).unwrap() > 0);
    finish(&mut app);
    act(&mut app, H::Save);
    assert!(!dirty(&app));
    let text = fs::read_to_string(dir.0.join("trail-002/level.habit")).unwrap();
    let script = fs::read_to_string(dir.0.join("trail-002/run.txt")).unwrap();
    assert!(text.starts_with("HABIT 2\n"));
    let project = HabitProject::from_text(&text).unwrap();
    let expected = &states[5].0;
    assert_eq!(
        AuthoringExt::extract_from_project(&project).unwrap(),
        *expected
    );
    let mut pie = project.start_pie(&mut app.workspace.context.doc).unwrap();
    for frame in HabitProject::replay_inputs(&script).unwrap() {
        assert_eq!(pie.game().score(), 0);
        pie.step(&frame);
    }
    assert_eq!(pie.game().score(), 1);
    assert_eq!(pie.rule_values().get("score_bonus"), Some(&150.));
    assert!(pie.total_particles() > 0);
    let mut cold = dir.reopen();
    assert!(cold.mode_status.contains("verified run"));
    assert_eq!(ext(&cold), *expected);
    assert_eq!(dir.level(&mut cold), states[5].1);
    assert!(!dirty(&cold));
    assert!(fail(&mut cold, H::Undo).contains("Nothing to undo"));
    assert_eq!(
        fs::read_to_string(dir.0.join("trail-001/level.habit")).unwrap(),
        saved
    );
}

#[test]
fn direct_authoring_overrides_propagation_and_redo_branch_are_exact() {
    let dir = Folder::new();
    let mut app = dir.editor();
    act(&mut app, H::Save);
    let mut snapshots = vec![ext(&app)];
    app.habit_register_prefab(pillar()).unwrap();
    snapshots.push(ext(&app));
    app.habit_instantiate_prefab("pillar", "west", -10, 0)
        .unwrap();
    snapshots.push(ext(&app));
    app.habit_instantiate_prefab("pillar", "east", 10, 0)
        .unwrap();
    snapshots.push(ext(&app));
    app.habit_set_prefab_instance_override("east", "color", "blue")
        .unwrap();
    snapshots.push(ext(&app));
    assert_eq!(
        app.habit_update_prefab_prop("pillar", "color", "red")
            .unwrap(),
        1
    );
    assert_eq!(ext(&app).prefab_instances[0].props["color"], "red");
    assert_eq!(ext(&app).prefab_instances[1].props["color"], "blue");
    snapshots.push(ext(&app));
    app.habit_clear_prefab_instance_override("east", "color")
        .unwrap();
    assert_eq!(ext(&app).prefab_instances[1].props["color"], "red");
    snapshots.push(ext(&app));
    app.habit_set_biome(LevelBiome::Volcanic).unwrap();
    snapshots.push(ext(&app));
    app.habit_add_script_rule(rule()).unwrap();
    snapshots.push(ext(&app));
    app.habit_add_vfx_emitter(fountain()).unwrap();
    snapshots.push(ext(&app));
    assert!(app.habit_step_vfx_preview(30, 1. / 60.).unwrap() > 0);
    for expected in snapshots[..snapshots.len() - 1].iter().rev() {
        act(&mut app, H::Undo);
        assert_eq!(ext(&app), *expected);
        assert_eq!(app.habit_vfx_preview_particles().unwrap(), 0);
    }
    assert!(!dirty(&app));
    for expected in &snapshots[1..] {
        act(&mut app, H::Redo);
        assert_eq!(ext(&app), *expected);
    }
    act(&mut app, H::Undo);
    app.habit_set_biome(LevelBiome::Volcanic).unwrap();
    assert!(app.habit_add_script_rule(rule()).is_err());
    act(&mut app, H::Redo);
    assert_eq!(ext(&app), *snapshots.last().unwrap());
    act(&mut app, H::Undo);
    app.habit_set_biome(LevelBiome::Forest).unwrap();
    assert!(fail(&mut app, H::Redo).contains("Nothing to redo"));
    assert!(ext(&app).vfx_emitters.is_empty());
}

#[test]
fn a_substantive_extension_edit_cannot_revive_an_unsaved_run_by_value() {
    let dir = Folder::new();
    let mut app = dir.editor();
    finish(&mut app);
    app.habit_set_biome(LevelBiome::Forest).unwrap();
    app.habit_set_biome(LevelBiome::Alpine).unwrap();
    act(&mut app, H::Save);
    assert!(!dir.0.join("trail-001/run.txt").exists());
    finish(&mut app);
    act(&mut app, H::Save);
    assert!(dir.0.join("trail-002/run.txt").is_file());
    assert!(dir.reopen().mode_status.contains("verified run"));
}

#[test]
fn verified_run_needs_replay_after_edit_and_undo_but_old_copy_remains_intact() {
    let dir = Folder::new();
    let mut app = dir.editor();
    finish(&mut app);
    act(&mut app, H::Save);
    let path = dir.0.join("trail-001/run.txt");
    let script = fs::read(&path).unwrap();
    let mut cold = dir.reopen();
    act(&mut cold, H::Select(Tool::Rise));
    act(&mut cold, H::Place(12, 4));
    assert!(dirty(&cold));
    act(&mut cold, H::Undo);
    assert!(!dirty(&cold));
    act(&mut cold, H::Save);
    assert!(!dir.0.join("trail-002/run.txt").exists());
    assert_eq!(fs::read(&path).unwrap(), script);
    finish(&mut cold);
    act(&mut cold, H::Save);
    assert_eq!(fs::read(dir.0.join("trail-003/run.txt")).unwrap(), script);
}

#[test]
fn rejected_actions_no_ops_preview_and_failed_save_preserve_a_verified_run() {
    let dir = Folder::new();
    let mut app = dir.editor();
    act(&mut app, H::Authoring(Extra::AddDefaultRule));
    act(&mut app, H::Authoring(Extra::ToggleVfxEmitter));
    finish(&mut app);
    act(&mut app, H::Save);
    let path = dir.0.join("trail-001/run.txt");
    let script = fs::read(&path).unwrap();
    let mut app = dir.reopen();
    let original = ext(&app);
    assert!(fail(&mut app, H::Place(0, 0)).contains("occupied"));
    assert!(
        app.habit_register_prefab(PrefabTemplate {
            default_mass_kg: -1.,
            ..pillar()
        })
        .is_err()
    );
    assert!(
        app.habit_instantiate_prefab("unknown", "west", 4, 0)
            .is_err()
    );
    assert!(
        app.habit_add_script_rule(original.script_rules[0].clone())
            .is_err()
    );
    assert!(
        app.habit_add_vfx_emitter(original.vfx_emitters[0].clone())
            .is_err()
    );
    act(&mut app, H::Play);
    assert!(app.habit_set_biome(LevelBiome::Forest).is_err());
    assert!(fail(&mut app, H::Undo).contains("Stop Play"));
    act(&mut app, H::Play);
    app.habit_set_biome(original.biome).unwrap();
    for op in [
        Extra::AddDefaultRule,
        Extra::StepVfxPreview,
        Extra::ToggleVfxEmitter,
    ] {
        act(&mut app, H::Authoring(op));
    }
    assert!(app.habit_vfx_preview_particles().unwrap() > 0);
    assert!(fail(&mut app, H::Undo).contains("Nothing to undo"));
    let occupied = dir.0.join("trail-999");
    fs::create_dir(&occupied).unwrap();
    assert!(fail(&mut app, H::Save).contains("No empty trail slots"));
    assert!(app.execute_mode_ui_action(UI::Habit(H::Open)).is_err());
    fs::remove_dir(&occupied).unwrap();
    assert_eq!(ext(&app), original);
    assert!(!dirty(&app));
    act(&mut app, H::Save);
    assert_eq!(fs::read(dir.0.join("trail-002/run.txt")).unwrap(), script);
    assert!(dir.reopen().mode_status.contains("verified run"));
}

#[test]
fn rejected_compound_prefab_action_never_leaks_a_template() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.open_trail_folder(&dir.0).unwrap();
    act(&mut app, H::Select(Tool::Prop));
    for i in 0..64 {
        act(&mut app, H::Place(-12 + 4 * (i % 7), -12 + 4 * (i / 7)));
    }
    let before = ext(&app);
    assert!(fail(&mut app, H::Authoring(Extra::PlaceDefaultPrefab)).contains("No free cell"));
    assert_eq!(ext(&app), before);
    act(&mut app, H::Undo);
    act(&mut app, H::Authoring(Extra::PlaceDefaultPrefab));
    assert_eq!(ext(&app).prefab_instances.len(), 1);
    act(&mut app, H::Undo);
    assert_eq!(ext(&app), before);
}

#[test]
fn extension_edits_use_the_existing_sixty_four_edit_history() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.open_trail_folder(&dir.0).unwrap();
    for _ in 0..66 {
        act(&mut app, H::Authoring(Extra::CycleBiome));
    }
    assert_eq!(ext(&app).biome, LevelBiome::Alpine);
    for _ in 0..64 {
        act(&mut app, H::Undo);
    }
    assert_eq!(ext(&app).biome, LevelBiome::Volcanic);
    assert!(fail(&mut app, H::Undo).contains("Nothing to undo"));
    for _ in 0..64 {
        act(&mut app, H::Redo);
    }
    assert_eq!(ext(&app).biome, LevelBiome::Alpine);
}

const GRID_RUN: &str = "Create Grid Run
Start at 0 16
Place crystal North at 0 8
Place crystal South at 0 0
Place prop Gate at 10 4
Play forward for 300 ticks";

#[test]
fn briefs_share_history_and_cannot_replace_a_prefab_cell_or_its_run() {
    let dir = Folder::new();
    let mut app = dir.editor();
    app.habit_register_prefab(pillar()).unwrap();
    app.habit_instantiate_prefab("pillar", "gate", 10, 4)
        .unwrap();
    finish(&mut app);
    act(&mut app, H::Save);
    let script = fs::read(dir.0.join("trail-001/run.txt")).unwrap();
    let before = dir.level(&mut app);
    assert!(
        app.habit_load_brief(GRID_RUN)
            .unwrap_err()
            .contains("occupied")
    );
    assert_eq!(dir.level(&mut app), before);
    assert!(!dirty(&app));
    act(&mut app, H::Save);
    assert_eq!(fs::read(dir.0.join("trail-002/run.txt")).unwrap(), script);
    app.habit_load_brief(&GRID_RUN.replace("Gate at 10 4", "Gate at 12 4"))
        .unwrap();
    let after = dir.level(&mut app);
    assert_ne!(before, after);
    app.habit_set_biome(LevelBiome::Forest).unwrap();
    act(&mut app, H::Undo);
    assert_eq!(dir.level(&mut app), after);
    act(&mut app, H::Undo);
    assert_eq!(dir.level(&mut app), before);
    act(&mut app, H::Redo);
    assert_eq!(dir.level(&mut app), after);
    act(&mut app, H::Redo);
    assert_eq!(ext(&app).biome, LevelBiome::Forest);
}

#[test]
fn propagation_cannot_overfill_one_instance_or_partially_edit_another() {
    let dir = Folder::new();
    let mut app = dir.editor();
    app.habit_register_prefab(pillar()).unwrap();
    app.habit_instantiate_prefab("pillar", "west", -10, 0)
        .unwrap();
    app.habit_instantiate_prefab("pillar", "east", 10, 0)
        .unwrap();
    for i in 0..30 {
        app.habit_set_prefab_instance_override("east", &format!("extra_{i}"), "blue")
            .unwrap();
    }
    let before = ext(&app);
    assert_eq!(before.prefab_instances[1].props.len(), 32);
    finish(&mut app);
    act(&mut app, H::Save);
    let script = fs::read(dir.0.join("trail-001/run.txt")).unwrap();
    assert!(
        app.habit_update_prefab_prop("pillar", "finish", "gloss")
            .is_err()
    );
    assert_eq!(ext(&app), before);
    assert!(!dirty(&app));
    act(&mut app, H::Save);
    assert_eq!(fs::read(dir.0.join("trail-002/run.txt")).unwrap(), script);
    assert!(dir.reopen().mode_status.contains("verified run"));
    assert_eq!(
        app.habit_update_prefab_prop("pillar", "color", "red")
            .unwrap(),
        2
    );
    act(&mut app, H::Undo);
    assert_eq!(ext(&app), before);
    let mut updated = pillar();
    updated.props.insert("finish".into(), "gloss".into());
    app.habit_register_prefab(updated).unwrap();
    let changed = ext(&app);
    assert!(
        app.habit_clear_prefab_instance_override("east", "finish")
            .is_err()
    );
    assert_eq!(ext(&app), changed);
    act(&mut app, H::Undo);
    assert_eq!(ext(&app), before);
}

#[test]
fn undo_and_redo_preserve_the_explicit_grid_role_checks() {
    let dir = Folder::new();
    let mut app = dir.editor();
    act(&mut app, H::Select(Tool::Erase));
    act(&mut app, H::Place(0, 0));
    let mut template = pillar();
    template.props.insert("kind".into(), "crystal".into());
    app.habit_register_prefab(template).unwrap();
    app.habit_instantiate_prefab("pillar", "extra", 10, 4)
        .unwrap();
    for action in [H::Save, H::Play] {
        assert!(fail(&mut app, action).contains("Place at least one crystal"));
    }
    act(&mut app, H::Undo);
    assert!(ext(&app).prefab_instances.is_empty());
    act(&mut app, H::Redo);
    assert!(fail(&mut app, H::Save).contains("Place at least one crystal"));
    assert!(dir.0.read_dir().unwrap().next().is_none());
}
