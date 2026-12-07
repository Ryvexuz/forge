use desktop_studio::viewport::{STUDIO_ORDER, tab_rect};
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{AdaptiveVizMode, DesktopStudioApp, run_smoke_session};
use studio_shell::{StudioMode, all_studio_presets};

#[test]
fn smoke_session_covers_all_9_studios_zero_copy_win32() {
    let report = run_smoke_session(18, false).expect("offscreen Win32 smoke session succeeds");
    assert_eq!(report.frames, 18);
    assert_eq!(report.studios_visited, 9);
    assert!(
        report.distinct_hashes >= 9,
        "expected distinct frame hashes per studio, got {}",
        report.distinct_hashes
    );
    assert_eq!(report.core_copies, 0);
    assert!(report.adaptive_source_tris >= 32_768);
    assert!(
        report.max_far_voxels > 0,
        "expected far zoom in smoke session to exercise voxel_bricks > 0"
    );
    assert!(
        report.sculpt_refits > 0,
        "expected live sculpt_refits > 0 in smoke session"
    );
    assert!(report.gpu_active, "expected GPU VisBuffer active");
    assert!(!report.last_uri.is_empty());
}

#[test]
fn top_tab_bar_hit_testing_selects_all_9_studios() {
    let mut app = DesktopStudioApp::new();
    let presets = all_studio_presets();

    assert_eq!(app.handle_click(500, 300), None);
    assert_eq!(app.handle_click(20, 20), None);

    for (idx, &expected_studio) in STUDIO_ORDER.iter().enumerate() {
        let (x, y, w, h) = tab_rect(idx);
        let cx = x + w / 2;
        let cy = y + h / 2;
        let selected = app.handle_click(cx, cy);
        assert_eq!(
            selected,
            Some(expected_studio),
            "tab {idx} at ({cx}, {cy}) should select {expected_studio:?}"
        );
        assert_eq!(app.active_studio, expected_studio);

        let preset = presets
            .iter()
            .find(|p| p.id == expected_studio)
            .expect("preset exists");
        assert_eq!(app.workspace.active_mode, preset.default_mode);
        assert_eq!(app.workspace.context.core_copies, 0);

        let hash = app.step_and_render().expect("render succeeds");
        assert_ne!(hash, 0);
    }
    assert_eq!(app.workspace.mounted_modes().len(), 1);
}

#[test]
fn adr_0004_manifest_has_no_cross_group_or_external_deps() {
    let manifest = include_str!("../Cargo.toml");
    let mut in_deps = false;
    let mut dep_count = 0usize;

    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if !in_deps {
            continue;
        }
        dep_count += 1;
        assert!(
            line.contains("path ="),
            "external registry dependency forbidden in desktop-studio: {line}"
        );
        let path_start = line.find("path =").expect("path attr") + "path =".len();
        let rest = line[path_start..].trim();
        let quoted = rest
            .split('"')
            .nth(1)
            .expect("quoted dependency path");
        let is_same_group = quoted.starts_with("../") && !quoted.starts_with("../../");
        let is_core = quoted.starts_with("../../../core/");
        assert!(
            is_same_group || is_core,
            "ADR 0004 violation: desktop-studio dependency path '{quoted}' is neither core/* nor sibling groups/shell/*"
        );
    }

    assert!(dep_count >= 3, "expected workspace dependencies in Cargo.toml");
}

#[test]
fn corrupt_studio_negative_control_fails_invariant() {
    let err = run_smoke_session(9, true).expect_err("corrupt mode must fail zero-copy invariant");
    assert!(
        err.contains("core_copies"),
        "expected core_copies invariant message, got: {err}"
    );

    let mut app = DesktopStudioApp::new();
    app.workspace.switch_mode(StudioMode::Geo);
    let mode_err = app
        .verify_invariants()
        .expect_err("mode mismatch must fail invariant check");
    assert!(mode_err.contains("studio mode mismatch"));
}

#[test]
fn adaptive_zoom_transitions_dag_cut_and_viz_modes_produce_distinct_hashes() {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    assert!(app.adaptive_enabled);
    assert_eq!(app.adaptive_viz, AdaptiveVizMode::LitGi);

    // Near zoom: high-detail triangle clusters active, no far-field voxel bricks yet.
    app.camera_zoom = 0.65;
    let near_hash = app.step_and_render().expect("near render succeeds");
    assert_ne!(near_hash, 0);
    let near_tris = app.last_cut.active_tris;
    let near_clusters = app.last_cut.hw_clusters.len() + app.last_cut.sw_clusters.len();
    assert!(near_tris > 0, "expected active triangles at near zoom");
    assert!(near_clusters > 0, "expected active clusters at near zoom");

    // Mid zoom: SW micro-clusters engaged, fewer active triangles or coarser cut.
    app.camera_zoom = 4.5;
    let _mid_hash = app.step_and_render().expect("mid render succeeds");
    assert!(
        !app.last_cut.sw_clusters.is_empty() || !app.last_cut.voxel_bricks.is_empty(),
        "expected SW micro-clusters or voxel bricks at mid zoom"
    );

    // Far zoom: engages VoxelBrickLod far-field bricks and reduces triangle count vs near.
    app.camera_zoom = 16.0;
    let far_lit_hash = app.step_and_render().expect("far LitGi render succeeds");
    let far_tris = app.last_cut.active_tris;
    let far_voxels = app.last_cut.voxel_bricks.len();
    assert!(
        far_voxels > 0,
        "expected voxel_bricks > 0 at far zoom, got {far_voxels}"
    );
    assert!(
        near_tris > far_tris,
        "expected near active_tris ({near_tris}) > far active_tris ({far_tris})"
    );

    // Cycle visualization modes at far zoom via HostEvent and verify distinct hashes.
    assert!(app.handle_event(HostEvent::CycleAdaptiveViz).unwrap());
    assert_eq!(app.adaptive_viz, AdaptiveVizMode::ClusterIds);
    let far_clusters_hash = app.step_and_render().expect("far ClusterIds render succeeds");

    assert!(app.handle_event(HostEvent::CycleAdaptiveViz).unwrap());
    assert_eq!(app.adaptive_viz, AdaptiveVizMode::VoxelFarField);
    let far_voxels_hash = app.step_and_render().expect("far VoxelFarField render succeeds");

    assert_ne!(far_lit_hash, far_clusters_hash);
    assert_ne!(far_lit_hash, far_voxels_hash);
    assert_ne!(far_clusters_hash, far_voxels_hash);

    // Toggle adaptive off and back on via G event.
    assert!(app.handle_event(HostEvent::ToggleAdaptive).unwrap());
    assert!(!app.adaptive_enabled);
    let classic_hash = app.step_and_render().expect("classic diorama render succeeds");
    assert_ne!(classic_hash, far_voxels_hash);
    assert!(app.handle_event(HostEvent::ToggleAdaptive).unwrap());
    assert!(app.adaptive_enabled);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn gpu_visbuffer_toggle_and_live_sculpt_refit_updates_pixels() {
    use desktop_studio::viewport::VIEWPORT_RECT;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;
    assert!(app.gpu_vis.is_some(), "expected GPU VisBuffer adapter");
    assert!(app.use_gpu_visbuffer);
    assert!(!app.sculpt_mode);

    let gpu_before = app.step_and_render().expect("GPU render succeeds");
    let before_vp: Vec<u32> = {
        let fb = app.framebuffer();
        let w = fb.width();
        let px = fb.pixels();
        let (vx, vy, vw, vh) = (
            VIEWPORT_RECT.0 as usize,
            VIEWPORT_RECT.1 as usize,
            VIEWPORT_RECT.2 as usize,
            (VIEWPORT_RECT.3 - 36).max(1) as usize,
        );
        (vy..vy + vh)
            .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
            .collect()
    };

    // Toggle U -> CPU fallback -> distinct framebuffer hash, then U back to GPU.
    assert!(app.handle_event(HostEvent::ToggleGpuVisBuffer).unwrap());
    assert!(!app.use_gpu_visbuffer);
    let cpu_frame = app.step_and_render().expect("CPU fallback render succeeds");
    assert_ne!(gpu_before, cpu_frame);

    assert!(app.handle_event(HostEvent::ToggleGpuVisBuffer).unwrap());
    assert!(app.use_gpu_visbuffer);

    // Toggle S -> Sculpt mode on, apply brush raise + lower, verify partial GPU upload & 3D viewport pixel change.
    assert!(app.handle_event(HostEvent::ToggleSculptMode).unwrap());
    assert!(app.sculpt_mode);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(app.apply_sculpt_brush(0.45, 0.52, false));
    assert_eq!(app.sculpt_refit_count, 2);
    assert!(app.last_refit_us > 0.0);

    let gpu_after = app.step_and_render().expect("GPU render after sculpt succeeds");
    assert_ne!(gpu_before, gpu_after);
    let after_vp: Vec<u32> = {
        let fb = app.framebuffer();
        let w = fb.width();
        let px = fb.pixels();
        let (vx, vy, vw, vh) = (
            VIEWPORT_RECT.0 as usize,
            VIEWPORT_RECT.1 as usize,
            VIEWPORT_RECT.2 as usize,
            (VIEWPORT_RECT.3 - 36).max(1) as usize,
        );
        (vy..vy + vh)
            .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
            .collect()
    };
    let vp_changed = before_vp
        .iter()
        .zip(after_vp.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        vp_changed > 50,
        "expected 3D viewport pixels to change after sculpt refit, got {vp_changed}"
    );
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn studio_sculpt_and_entity_placement_exports_valid_bslevel() {
    use desktop_studio::PlacementTool;
    use live_link::level::{LevelEntityKind, PlayableLevel};

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;

    assert!(app.handle_event(HostEvent::CyclePlacementTool).unwrap());
    assert_eq!(app.placement_tool, PlacementTool::Sculpt);
    assert!(app.sculpt_mode);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));

    assert!(app.handle_event(HostEvent::CyclePlacementTool).unwrap());
    assert_eq!(app.placement_tool, PlacementTool::PlaceCrystal);
    assert!(!app.sculpt_mode);
    assert!(app.place_entity_at_norm(0.45, 0.52, LevelEntityKind::Crystal).is_some());

    assert!(app.handle_event(HostEvent::CyclePlacementTool).unwrap());
    assert_eq!(app.placement_tool, PlacementTool::PlaceDrone);
    assert!(app.place_entity_at_norm(0.56, 0.50, LevelEntityKind::PatrolDrone).is_some());

    let out_dir = std::env::temp_dir().join(format!("bs-studio-lvl-{}", std::process::id()));
    let out_path = out_dir.join("test_scene.bslevel");
    let exported = app.export_level_to_path(&out_path).expect("export .bslevel");
    assert_eq!(exported.sculpt_stamps.len(), 1);
    assert_eq!(exported.entities.len(), 2);

    let reloaded = PlayableLevel::load_from_path(&out_path).expect("reload .bslevel");
    assert_eq!(reloaded.sculpt_stamps.len(), 1);
    assert_eq!(reloaded.entities.len(), 2);
    assert_eq!(reloaded.entities[0].kind, LevelEntityKind::Crystal);
    assert_eq!(reloaded.entities[1].kind, LevelEntityKind::PatrolDrone);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn studio_entity_undo_redo_delete_and_level_reload_round_trip() {
    use desktop_studio::PlacementTool;
    use live_link::level::LevelEntityKind;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;

    assert!(app.apply_sculpt_brush(0.50, 0.50, true));
    let id1 = app
        .place_entity_at_norm(0.45, 0.52, LevelEntityKind::Crystal)
        .expect("place first crystal");
    let id2 = app
        .place_entity_at_norm(0.55, 0.50, LevelEntityKind::PatrolDrone)
        .expect("place drone");
    assert_eq!(app.placed_entities.len(), 2);
    assert_eq!(app.selected_entity_id, Some(id2));

    // Undo removes the second entity; redo brings it back.
    assert!(app.undo_entity_edit());
    assert_eq!(app.placed_entities.len(), 1);
    assert!(app.redo_entity_edit());
    assert_eq!(app.placed_entities.len(), 2);

    // Switch back to Orbit mode and click near the first crystal to select & delete it.
    app.placement_tool = PlacementTool::Orbit;
    let picked = app.select_entity_at_norm(0.45, 0.52);
    assert_eq!(picked, Some(id1), "expected screen-space pick on crystal #1");
    assert!(app.handle_event(HostEvent::DeleteSelected).unwrap());
    assert_eq!(app.placed_entities.len(), 1);
    assert_eq!(app.placed_entities[0].id, id2);

    // Export, spin up a clean Studio instance, and reload from disk: terrain sculpt + entity restored.
    let out_dir = std::env::temp_dir().join(format!("bs-studio-reload-{}", std::process::id()));
    let out_path = out_dir.join("authored_world.bslevel");
    let expected_stamp_pos = app.sculpt_stamps[0].center;
    app.export_level_to_path(&out_path).expect("export .bslevel");

    let mut reloaded_app = DesktopStudioApp::new();
    reloaded_app.paused = true;
    reloaded_app.camera_zoom = 0.65;
    let loaded = reloaded_app
        .load_level_from_path(&out_path)
        .expect("reload authored level into clean studio");
    assert_eq!(loaded.entities.len(), 1);
    assert_eq!(reloaded_app.placed_entities.len(), 1);
    assert_eq!(reloaded_app.placed_entities[0].id, id2);
    assert_eq!(reloaded_app.sculpt_stamps.len(), 1);
    assert!((reloaded_app.sculpt_stamps[0].center[0] - expected_stamp_pos[0]).abs() < 1e-4);
    let reloaded_hash = reloaded_app.step_and_render().expect("render reloaded studio");
    assert_ne!(reloaded_hash, 0);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn studio_pie_playtest_collects_crystals_without_mutating_authored_scene() {
    use live_link::level::LevelEntityKind;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;

    assert!(app.apply_sculpt_brush(0.50, 0.50, true));
    // Place crystal slightly in front of spawn [0, y, 0] along camera forward (-sin(0.45), -cos(0.45)),
    // i.e., aim slightly above viewport center, and a patrol drone nearby.
    let crystal_id = app
        .place_entity_at_norm(0.50, 0.45, LevelEntityKind::Crystal)
        .expect("place forward crystal");
    let drone_id = app
        .place_entity_at_norm(0.58, 0.50, LevelEntityKind::PatrolDrone)
        .expect("place drone");
    let authored_snapshot = app.placed_entities.clone();
    let authored_stamps = app.sculpt_stamps.clone();

    // Enter PIE via 'P' -> HostEvent::TogglePlaytest
    assert!(app.handle_event(HostEvent::TogglePlaytest).unwrap());
    assert!(app.playtest.is_some());

    // Move forward repeatedly with W toward the crystal until collected (or timeout).
    for _ in 0..24 {
        assert!(
            app.handle_event(HostEvent::PlaytestMove {
                forward: 1.0,
                right: 0.0,
            })
            .unwrap()
        );
        let _ = app.step_and_render().expect("render PIE frame");
        if app
            .playtest
            .as_ref()
            .is_some_and(|p| p.collected_ids.contains(&crystal_id))
        {
            break;
        }
    }

    let pie = app.playtest.as_ref().expect("still in PIE");
    assert!(
        pie.collected_ids.contains(&crystal_id),
        "expected player movement in PIE to collect crystal #{crystal_id} (player_pos={:?}, active_entities={:?})",
        pie.player_pos,
        pie.active_entities
    );
    assert!(pie.distance_moved > 0.5);
    assert!(pie.active_entities.iter().any(|e| e.id == drone_id));

    // Exit PIE and confirm authored entities and sculpt stamps remained untouched.
    assert!(app.handle_event(HostEvent::TogglePlaytest).unwrap());
    assert!(app.playtest.is_none());
    assert_eq!(app.placed_entities, authored_snapshot);
    assert_eq!(app.sculpt_stamps, authored_stamps);
}

#[test]
fn studio_dem_level_load_entity_drag_move_undo_and_reexport() {
    use desktop_studio::PlacementTool;
    use live_link::level::{LevelEntityKind, PlayableLevel};

    let dem_asc = "\
ncols 4
nrows 4
xllcorner 0.0
yllcorner 0.0
cellsize 24.0
NODATA_value -9999
0.0 2.0 2.0 0.0
1.0 14.0 14.0 1.0
1.0 12.0 12.0 1.0
0.0 1.0 1.0 0.0
";
    let dem_lvl = PlayableLevel::from_esri_ascii_dem("studio_dem", dem_asc, 96.0, 14.0)
        .expect("parse DEM level");

    let out_dir = std::env::temp_dir().join(format!("bs-studio-dem-{}", std::process::id()));
    let dem_path = out_dir.join("ridge.bslevel");
    let reexport_path = out_dir.join("ridge_edited.bslevel");
    dem_lvl.save_to_path(&dem_path).expect("save DEM bslevel");

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;
    app.load_level_from_path(&dem_path)
        .expect("load DEM level into studio");
    assert!(app.loaded_heightfield.is_some());

    // Place a Prop, select it in Orbit mode, and move it via Shift+Drag-style norm move.
    let prop_id = app
        .place_entity_at_norm(0.45, 0.50, LevelEntityKind::Prop)
        .expect("place prop on DEM");
    assert_eq!(app.placed_entities.len(), 1);
    let orig_pos = app.placed_entities[0].pos;

    app.placement_tool = PlacementTool::Orbit;
    app.selected_entity_id = Some(prop_id);
    assert!(app.move_selected_entity_to_norm(0.58, 0.48, true));
    let moved_pos = app.placed_entities[0].pos;
    assert!(
        (moved_pos[0] - orig_pos[0]).abs() > 1.0 || (moved_pos[2] - orig_pos[2]).abs() > 1.0,
        "expected entity move to displace XZ position"
    );

    // Undo restores original placement; redo reapplies the move.
    assert!(app.undo_entity_edit());
    assert!((app.placed_entities[0].pos[0] - orig_pos[0]).abs() < 1e-4);
    assert!(app.redo_entity_edit());
    assert!((app.placed_entities[0].pos[0] - moved_pos[0]).abs() < 1e-4);

    // Re-export and verify both the DEM heightfield and moved entity persist.
    let reexported = app.export_level_to_path(&reexport_path).expect("re-export level");
    assert!(reexported.heightfield.is_some());
    assert_eq!(reexported.entities.len(), 1);
    assert!((reexported.entities[0].pos[0] - moved_pos[0]).abs() < 1e-4);

    let _ = std::fs::remove_dir_all(&out_dir);
}
