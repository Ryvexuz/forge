//! A rejected level must leave the current scene, edit history and source intact.

use crate::scratch;

use desktop_studio::{DesktopStudioApp, StudioDoc};
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, MAX_LEVEL_ENTITIES, PlayableLevel, TerrainHeightfield,
};
use std::fs;
use std::path::PathBuf;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "level-adoption",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entity(id: u64) -> LevelEntity {
    LevelEntity {
        id,
        name: format!("pickup_{id}"),
        kind: LevelEntityKind::Crystal,
        pos: [-3.0, 1.0, 2.0],
        yaw: 0.0,
        speed: 0.0,
    }
}

fn level(id: u64) -> PlayableLevel {
    let mut level = PlayableLevel::new("incoming");
    level.biome = LevelBiome::Forest;
    level.terrain_world_size = 64.0;
    level.terrain_height_scale = 12.0;
    level.player_spawn = [2.0, 3.0, 4.0];
    level.entities.push(entity(id));
    level
}

fn place(app: &mut DesktopStudioApp) -> Option<u64> {
    app.place_entity_at_norm(0.5, 0.5, LevelEntityKind::Prop)
}

#[test]
fn invalid_values_and_ids_cannot_replace_dirty_scene_or_history() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.camera_zoom = 0.65;
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert_eq!(place(&mut app), Some(1));
    assert_eq!(place(&mut app), Some(2));
    assert!(app.undo_entity_edit());
    app.selected_entity_id = Some(1);
    assert!(app.toggle_playtest());
    let player = app.playtest.as_ref().unwrap().player_pos;
    let scene = app.export_playable_level("original");
    let positions = app.mutable_grid.mesh.positions.clone();
    let normals = app.mutable_grid.mesh.normals.clone();
    let dirty = app.dirty_documents();
    assert!(dirty.contains(&StudioDoc::Terrain));

    let mut duplicate = level(7);
    duplicate.entities.push(entity(7));
    let mut bad_position = level(7);
    bad_position.entities[0].pos[1] = f32::NAN;
    let mut bad_spawn = level(7);
    bad_spawn.player_spawn[2] = f32::INFINITY;
    let mut bad_world = level(7);
    bad_world.terrain_world_size = 0.0;
    let mut bad_grid = level(7);
    bad_grid.heightfield = Some(TerrainHeightfield {
        ncols: usize::MAX,
        nrows: 2,
        heights: Vec::new(),
    });
    for invalid in [
        duplicate,
        level(0),
        level(u64::MAX),
        bad_position,
        bad_spawn,
        bad_world,
        bad_grid,
    ] {
        assert!(app.apply_playable_level(&invalid).is_err(), "{invalid:?}");
        assert_eq!(app.export_playable_level("original"), scene);
        assert!(app.mutable_grid.mesh.positions == positions);
        assert!(app.mutable_grid.mesh.normals == normals);
        assert_eq!(app.selected_entity_id, Some(1));
        assert_eq!(app.playtest.as_ref().unwrap().player_pos, player);
        assert_eq!(app.sculpt_undo_len(), 1);
        assert_eq!(app.dirty_documents(), dirty);
    }
    assert!(!app.toggle_playtest());
    assert!(app.redo_entity_edit());
    assert_eq!(app.placed_entities[1].id, 2);
    assert!(app.undo_entity_edit());
    assert!(app.undo_entity_edit());
    assert!(app.undo_sculpt());
    assert_eq!(place(&mut app), Some(3));
}

#[test]
fn damaged_file_does_not_change_loaded_level_or_saved_baseline() {
    let dir = Scratch::new();
    let original = dir.0.join("original.bslevel");
    let invalid = dir.0.join("damaged.bslevel");
    let source = level(11);
    source.save_to_path(&original).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(app.load_level_from_path(&original).unwrap(), source);
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
    let status = app.last_level_status.clone();
    assert_eq!(place(&mut app), Some(12));
    let scene = app.export_playable_level("edited");
    let text = level(5).to_text().unwrap();
    for id in [0, 5, u64::MAX] {
        // Construct damaged wire data independently of the writer's own checks.
        let contents = format!("{text}entity,{id},prop,duplicate,0,0,0,0,0\n");
        fs::write(&invalid, contents).unwrap();
        assert!(app.load_level_from_path(&invalid).is_err());
        assert_eq!(app.last_level_status, status);
        assert_eq!(app.export_playable_level("edited"), scene);
        assert!(app.dirty_documents().contains(&StudioDoc::Terrain));
    }
    assert!(app.undo_entity_edit());
    assert_eq!(app.placed_entities, source.entities);
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
}

#[test]
fn exhausted_ids_never_consume_an_edit_or_clear_redo() {
    let dir = Scratch::new();
    let path = dir.0.join("last.bslevel");
    let last = level(u64::MAX - 1);
    last.save_to_path(&path).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(app.load_level_from_path(&path).unwrap(), last);
    assert_eq!(place(&mut app), None);
    assert!(!app.undo_entity_edit());
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));

    app.apply_playable_level(&level(u64::MAX - 2)).unwrap();
    assert_eq!(place(&mut app), Some(u64::MAX - 1));
    assert_eq!(place(&mut app), None);
    assert_eq!(app.selected_entity_id, Some(u64::MAX - 1));
    assert!(app.undo_entity_edit());
    assert_eq!(app.placed_entities, [entity(u64::MAX - 2)]);
    assert_eq!(place(&mut app), None);
    assert!(app.redo_entity_edit());
    assert_eq!(app.placed_entities[1].id, u64::MAX - 1);
    app.export_playable_level("checked").validate().unwrap();
}

#[test]
fn full_level_and_demo_fallback_check_capacity_before_editing() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut full = level(1);
    full.entities = (1..=MAX_LEVEL_ENTITIES as u64).map(entity).collect();
    app.apply_playable_level(&full).unwrap();
    assert_eq!(place(&mut app), None);
    assert_eq!(app.placed_entities.len(), MAX_LEVEL_ENTITIES);
    assert!(!app.undo_entity_edit());

    // A demo is a complete course. A few remaining IDs cannot fit all eight.
    for id in [u64::MAX - 4, u64::MAX - 1] {
        app.apply_playable_level(&level(id)).unwrap();
        app.selected_entity_id = Some(id);
        assert!(app.delete_selected_entity());
        app.populate_authored_demo_course();
        assert!(app.placed_entities.is_empty());
        assert!(app.undo_entity_edit());
        assert_eq!(app.placed_entities, [entity(id)]);
        assert!(!app.undo_entity_edit());
    }
}

#[test]
fn level_adoption_keeps_all_nine_studio_mounts_zero_copy() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut legacy = level(10);
    for id in [1, 2] {
        let mut spawn = entity(id);
        spawn.kind = LevelEntityKind::PlayerSpawn;
        legacy.entities.push(spawn);
    }
    app.apply_playable_level(&legacy).unwrap();
    assert_eq!(app.placed_entities, legacy.entities);
    assert_eq!(place(&mut app), Some(11));
    let studios: Vec<_> = app.presets.iter().map(|preset| preset.id).collect();
    assert_eq!(studios.len(), 9);
    for studio in studios {
        app.select_studio(studio);
        assert_eq!(app.active_studio, studio);
        assert_eq!(app.workspace.mounted_modes(), [app.workspace.active_mode]);
        assert_eq!(app.workspace.context.core_copies, 0);
        app.verify_invariants().unwrap();
    }
}
