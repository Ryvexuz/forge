//! BSLEVEL 1 has its own saved state. A project or a play copy cannot
//! stand in for an edited level at a different destination.

use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, StudioDoc, session::recovery::Recovery, win32_host::HostEvent,
};
use live_link::level::{
    LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Site(PathBuf);
impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "level-save",
        ))
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn source() -> PlayableLevel {
    let mut level = PlayableLevel::new("harbour");
    level.terrain_world_size = 58.25;
    level.terrain_height_scale = 19.5;
    level.player_spawn = [4., 1., 14.];
    level.entities.push(LevelEntity {
        id: 37,
        name: "legacy".into(),
        kind: LevelEntityKind::PlayerSpawn,
        pos: [2., 1., 2.],
        yaw: 0.25,
        speed: 0.,
    });
    level.heightfield = Some(TerrainHeightfield {
        ncols: 3,
        nrows: 3,
        heights: vec![-2., -1., 0., 0.25, 0.5, 1., 2., 1., 0.],
    });
    level.sculpt_stamps.push(SculptStamp {
        center: [1., 0., -3.],
        radius: 4.,
        delta_y: 0.5,
    });
    level
}

fn load(path: &Path, level: &PlayableLevel) -> App {
    level.save_to_path(path).unwrap();
    let mut app = App::new_cpu_preview();
    assert_eq!(&app.load_level_from_path(path).unwrap(), level);
    assert!(!dirty(&app));
    app
}

fn dirty(app: &App) -> bool {
    app.dirty_documents().contains(&StudioDoc::Terrain)
}

#[test]
fn named_cold_reopen_keeps_source_dimensions_spawn_and_every_vertex() {
    let dir = Site::new();
    let path = dir.0.join("harbour.bslevel");
    for marker in [true, false] {
        let mut expected = source();
        if !marker {
            expected.entities.clear();
        }
        let mut app = load(&path, &expected);
        expected.heightfield.as_mut().unwrap().heights[4] += 1.;
        app.apply_playable_level(&expected).unwrap();
        let positions = app.mutable_grid.mesh.positions.clone();
        let normals = app.mutable_grid.mesh.normals.clone();
        let colors = app.mutable_grid.mesh.colors.clone();
        let saved = app.export_level_to_path(&path).unwrap();
        assert!(!dirty(&app));
        drop(app);
        let from_disk = PlayableLevel::load_from_path(&path).unwrap();
        assert_eq!(from_disk, expected);
        assert_eq!(saved, from_disk);
        let mut reopened = App::new_cpu_preview();
        reopened.load_level_from_path(&path).unwrap();
        assert!(reopened.last_level_status.contains("96 m"));
        assert!(reopened.last_level_status.contains("58.25 m"));
        assert!(reopened.last_level_status.contains("scale 19.5"));
        assert_eq!(reopened.export_playable_level("harbour"), expected);
        assert_eq!(reopened.mutable_grid.mesh.positions, positions);
        assert_eq!(reopened.mutable_grid.mesh.normals, normals);
        assert_eq!(reopened.mutable_grid.mesh.colors, colors);
        assert!(reopened.toggle_playtest());
        assert_eq!(
            reopened.playtest.as_ref().unwrap().player_pos,
            expected.player_spawn
        );
    }
}

#[test]
fn standalone_spawn_survives_marker_edits_and_playtest() {
    let dir = Site::new();
    let level = source();
    let mut app = load(&dir.0.join("separate.bslevel"), &level);
    app.camera_zoom = 0.65;
    app.selected_entity_id = Some(37);
    assert!(app.move_selected_entity_to_norm(0.5, 0.5, true));
    let edited = app.export_playable_level("alternate");
    assert_eq!(edited.name, "alternate");
    assert_ne!(edited.entities, level.entities);
    assert_eq!(edited.player_spawn, level.player_spawn);
    assert!(app.toggle_playtest());
    assert_eq!(
        app.playtest.as_ref().unwrap().player_pos,
        level.player_spawn
    );
}

#[test]
fn matching_spawn_marker_remains_editable_with_undo_and_redo() {
    let dir = Site::new();
    let mut level = source();
    level.player_spawn = level.entities[0].pos;
    let mut app = load(&dir.0.join("linked.bslevel"), &level);
    app.camera_zoom = 0.65;
    app.selected_entity_id = Some(37);
    assert!(app.move_selected_entity_to_norm(0.5, 0.5, true));
    let edited = app.export_playable_level("harbour");
    assert_ne!(edited.player_spawn, level.player_spawn);
    assert_eq!(edited.player_spawn, edited.entities[0].pos);
    assert!(dirty(&app));
    assert!(app.undo_entity_edit());
    assert_eq!(
        app.export_playable_level("harbour").player_spawn,
        level.player_spawn
    );
    assert!(!dirty(&app));
    assert!(app.redo_entity_edit());
    assert_eq!(app.export_playable_level("harbour"), edited);
    assert!(dirty(&app));
}

#[test]
fn only_heightfield_changed_failed_save_preserves_the_named_baseline() {
    let dir = Site::new();
    let path = dir.0.join("harbour.bslevel");
    let level = source();
    let mut app = load(&path, &level);
    let old = fs::read(&path).unwrap();
    let mut edited = level.clone();
    edited.heightfield.as_mut().unwrap().heights[0] += 0.25;
    app.apply_playable_level(&edited).unwrap();
    assert!(dirty(&app));
    assert!(app.export_level_to_path(&dir.0).is_err());
    assert_eq!(fs::read(&path).unwrap(), old);
    assert!(dirty(&app));
    app.apply_playable_level(&level).unwrap();
    assert!(!dirty(&app));
    app.apply_playable_level(&edited).unwrap();
    app.export_level_to_path(&path).unwrap();
    assert_eq!(PlayableLevel::load_from_path(&path).unwrap(), edited);
    assert!(!dirty(&app));
}

#[test]
fn each_level_metadata_change_is_independently_dirty() {
    let dir = Site::new();
    let level = source();
    let mut app = load(&dir.0.join("named.bslevel"), &level);
    for property in ["world size", "height scale", "spawn", "name", "biome"] {
        let mut changed = level.clone();
        match property {
            "world size" => changed.terrain_world_size += 1.,
            "height scale" => changed.terrain_height_scale += 1.,
            "spawn" => changed.player_spawn[1] += 1.,
            "name" => changed.name = "estuary".into(),
            "biome" => changed.biome = live_link::level::LevelBiome::Forest,
            _ => unreachable!(),
        }
        app.apply_playable_level(&changed).unwrap();
        assert!(dirty(&app), "{property}");
        app.apply_playable_level(&level).unwrap();
        assert!(!dirty(&app), "{property}");
    }
}

#[test]
fn project_session_and_recovery_disclose_the_separate_level_and_leave_close_dirty() {
    let dir = Site::new();
    let named = dir.0.join("named.bslevel");
    let mut app = load(&named, &source());
    let original = fs::read(&named).unwrap();
    app.camera_zoom = 0.65;
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(dirty(&app));
    let project = app
        .save_project_as(&dir.0.join("project.bssession"))
        .unwrap();
    let saved = app.mode_status.clone();
    assert!(dirty(&app));
    let session = dir.0.join("session.bssession");
    app.save_session_to_path(&session).unwrap();
    let mut recovery = Recovery::new(&project);
    let fatal = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    assert!(fatal.contains("presentation failed"));
    for path in [
        project.as_path(),
        session.as_path(),
        recovery.path().unwrap(),
    ] {
        let mut cold = App::new_cpu_preview();
        cold.load_session_from_path(path).unwrap();
        assert!(!dirty(&cold));
        let blank = cold.export_playable_level("blank");
        assert!(blank.sculpt_stamps.is_empty());
        assert!(blank.heightfield.is_none());
        assert!(blank.entities.is_empty());
        assert_ne!(blank.player_spawn, source().player_spawn);
    }
    assert_eq!(fs::read(&named).unwrap(), original);
    assert!(dirty(&app));
    assert!(app.handle_event(HostEvent::Close).unwrap());
    for notice in [saved, fatal] {
        assert!(notice.contains(".bslevel"), "{notice}");
        assert!(
            notice.contains("terrain") && notice.contains("spawn") && notice.contains("entities"),
            "{notice}"
        );
    }
}

#[test]
fn scratch_round_trip_respects_an_existing_named_destination() {
    // Run only this test with a private scratch root. No global environment
    // changes and no write to the developer's Ctrl+S slot.
    const CHILD: &str = "STUDIO_LEVEL_SAVE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = Site::new();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(
                    module_path!(),
                    "scratch_round_trip_respects_an_existing_named_destination",
                ),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("FORGE_SCRATCH_DIR", &dir.0)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(dir.0.join("studio-level.bslevel").is_file());
        return;
    }
    let dir = PathBuf::from(std::env::var_os("FORGE_SCRATCH_DIR").unwrap());
    let scratch = dir.join("studio-level.bslevel");
    let mut fresh = App::new_cpu_preview();
    fresh.camera_zoom = 0.65;
    assert!(fresh.apply_sculpt_brush(0.5, 0.5, true));
    assert!(dirty(&fresh));
    fresh.handle_event(HostEvent::SaveLevel).unwrap();
    assert_eq!(
        fresh.last_level_status,
        format!("saved {}", scratch.display())
    );
    assert!(!dirty(&fresh));
    fresh.handle_event(HostEvent::LoadLevel).unwrap();
    assert!(!dirty(&fresh));
    let named = dir.join("named.bslevel");
    let mut app = load(&named, &source());
    let original = fs::read(&named).unwrap();
    app.camera_zoom = 0.65;
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(dirty(&app));
    app.handle_event(HostEvent::SaveLevel).unwrap();
    assert_eq!(fs::read(&named).unwrap(), original);
    assert!(dirty(&app));
    assert!(app.undo_sculpt());
    assert!(!dirty(&app));
    app.handle_event(HostEvent::LoadLevel).unwrap();
    assert!(dirty(&app));
    assert_eq!(fs::read(&named).unwrap(), original);
    let expected = PlayableLevel::load_from_path(&scratch).unwrap();
    assert_eq!(app.export_level_to_path(&named).unwrap(), expected);
    assert_eq!(PlayableLevel::load_from_path(&named).unwrap(), expected);
    assert!(!dirty(&app));
}

#[test]
fn biome_is_a_project_setting_and_also_belongs_to_an_open_level() {
    let dir = Site::new();
    let project = dir.0.join("project.bssession");
    let mut app = App::new_cpu_preview();
    let biome = app.cycle_biome();
    app.save_project_as(&project).unwrap();
    assert!(!dirty(&app));
    let named = dir.0.join("plain.bslevel");
    app.export_level_to_path(&named).unwrap();
    let next = app.cycle_biome();
    app.save_project().unwrap();
    assert!(dirty(&app));
    assert_eq!(PlayableLevel::load_from_path(&named).unwrap().biome, biome);
    let mut cold = App::new_cpu_preview();
    cold.load_session_from_path(&project).unwrap();
    assert_eq!(cold.active_biome, next);
    assert!(!dirty(&cold));
    app.export_level_to_path(&named).unwrap();
    assert_eq!(PlayableLevel::load_from_path(&named).unwrap().biome, next);
    assert!(!dirty(&app));
}
