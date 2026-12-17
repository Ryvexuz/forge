use desktop_studio::studio_shell::{StudioMode, all_studio_presets};
use desktop_studio::viewport::{STUDIO_ORDER, tab_rect};
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{AdaptiveVizMode, DesktopStudioApp, run_smoke_session};

fn ensure_broadsword_game_exe() {
    static BUILT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let res = BUILT.get_or_init(|| {
        if desktop_studio::resolve_broadsword_game_exe(None).is_ok() {
            return Ok(());
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo"));
        let cur_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let is_release = cur_exe
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("release"));
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let profile_name = if is_release { "release" } else { "debug" };
                cur_exe
                    .ancestors()
                    .find(|p| {
                        p.file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case(profile_name))
                    })
                    .and_then(|p| p.parent())
                    .map(std::path::Path::to_path_buf)
            });
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(&manifest_dir);
        let mut cmd = std::process::Command::new(cargo);
        cmd.current_dir(workspace_root).args([
            "build",
            "--locked",
            "--offline",
            "-p",
            "game-runtime",
            "--bin",
            "broadsword-game",
            "-j",
            "1",
        ]);
        if is_release {
            cmd.arg("--release");
        }
        if let Some(td) = target_dir {
            cmd.env("CARGO_TARGET_DIR", td);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("failed to build broadsword-game: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cargo build -p game-runtime --bin broadsword-game failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        desktop_studio::resolve_broadsword_game_exe(None).map(|_| ())
    });
    if let Err(err) = res {
        panic!("broadsword-game binary unavailable: {err}");
    }
}

#[test]
fn smoke_session_covers_all_9_studios_zero_copy() {
    let report = run_smoke_session(18, false).expect("smoke session succeeds");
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
    #[cfg(target_os = "linux")]
    {
        assert_eq!(report.window_backend, "headless");
        if gpu::shared_context().is_ok() {
            assert_eq!(report.presenter_mode, "headless-gpu");
            assert!(
                !report.presenter_adapter.is_empty() && report.presenter_adapter != "headless-gpu",
                "expected concrete adapter name in headless-gpu mode, got {:?}",
                report.presenter_adapter
            );
        } else {
            assert_eq!(report.presenter_mode, "headless-cpu");
        }
    }
    #[cfg(windows)]
    assert_eq!(report.window_backend, "win32");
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
        let quoted = rest.split('"').nth(1).expect("quoted dependency path");
        let is_same_host = quoted.starts_with("../") && !quoted.starts_with("../../");
        let is_allowed_layer = quoted.starts_with("../../core/")
            || quoted.starts_with("../../platform/")
            || quoted.starts_with("../../domains/");
        assert!(
            is_same_host || is_allowed_layer,
            "ADR 0005 violation: desktop-studio dependency path '{quoted}' is outside core/*, platform/*, domains/*/*, or host/*"
        );
    }

    assert!(
        dep_count >= 3,
        "expected workspace dependencies in Cargo.toml"
    );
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
    let far_clusters_hash = app
        .step_and_render()
        .expect("far ClusterIds render succeeds");

    assert!(app.handle_event(HostEvent::CycleAdaptiveViz).unwrap());
    assert_eq!(app.adaptive_viz, AdaptiveVizMode::VoxelFarField);
    let far_voxels_hash = app
        .step_and_render()
        .expect("far VoxelFarField render succeeds");

    assert_ne!(far_lit_hash, far_clusters_hash);
    assert_ne!(far_lit_hash, far_voxels_hash);
    assert_ne!(far_clusters_hash, far_voxels_hash);

    // Toggle adaptive off and back on via G event.
    assert!(app.handle_event(HostEvent::ToggleAdaptive).unwrap());
    assert!(!app.adaptive_enabled);
    let classic_hash = app
        .step_and_render()
        .expect("classic diorama render succeeds");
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

    let gpu_after = app
        .step_and_render()
        .expect("GPU render after sculpt succeeds");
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
    assert!(
        app.place_entity_at_norm(0.45, 0.52, LevelEntityKind::Crystal)
            .is_some()
    );

    assert!(app.handle_event(HostEvent::CyclePlacementTool).unwrap());
    assert_eq!(app.placement_tool, PlacementTool::PlaceDrone);
    assert!(
        app.place_entity_at_norm(0.56, 0.50, LevelEntityKind::PatrolDrone)
            .is_some()
    );

    let out_dir = std::env::temp_dir().join(format!("bs-studio-lvl-{}", std::process::id()));
    let out_path = out_dir.join("test_scene.bslevel");
    let exported = app
        .export_level_to_path(&out_path)
        .expect("export .bslevel");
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
    assert_eq!(
        picked,
        Some(id1),
        "expected screen-space pick on crystal #1"
    );
    assert!(app.handle_event(HostEvent::DeleteSelected).unwrap());
    assert_eq!(app.placed_entities.len(), 1);
    assert_eq!(app.placed_entities[0].id, id2);

    // Export, spin up a clean Studio instance, and reload from disk: terrain sculpt + entity restored.
    let out_dir = std::env::temp_dir().join(format!("bs-studio-reload-{}", std::process::id()));
    let out_path = out_dir.join("authored_world.bslevel");
    let expected_stamp_pos = app.sculpt_stamps[0].center;
    app.export_level_to_path(&out_path)
        .expect("export .bslevel");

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
    let reloaded_hash = reloaded_app
        .step_and_render()
        .expect("render reloaded studio");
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
    let reexported = app
        .export_level_to_path(&reexport_path)
        .expect("re-export level");
    assert!(reexported.heightfield.is_some());
    assert_eq!(reexported.entities.len(), 1);
    assert!((reexported.entities[0].pos[0] - moved_pos[0]).abs() < 1e-4);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn sculpt_brush_controls_coalesced_undo_redo_and_gpu_two_pass_refit() {
    use desktop_studio::viewport::VIEWPORT_RECT;
    use desktop_studio::{
        BRUSH_RADIUS_DEFAULT, BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, BRUSH_STRENGTH_DEFAULT,
        BRUSH_STRENGTH_MAX, BRUSH_STRENGTH_MIN,
    };
    use live_link::level::LevelEntityKind;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;
    assert!(app.use_gpu_two_pass);
    assert!((app.brush.radius - BRUSH_RADIUS_DEFAULT).abs() < 1e-5);
    assert!((app.brush.strength - BRUSH_STRENGTH_DEFAULT).abs() < 1e-5);

    // Brush size/strength controls via HostEvent clamp cleanly.
    for _ in 0..40 {
        app.handle_event(HostEvent::AdjustBrushRadius(1.0)).unwrap();
        app.handle_event(HostEvent::AdjustBrushStrength(0.5))
            .unwrap();
    }
    assert!((app.brush.radius - BRUSH_RADIUS_MAX).abs() < 1e-5);
    assert!((app.brush.strength - BRUSH_STRENGTH_MAX).abs() < 1e-5);
    for _ in 0..40 {
        app.handle_event(HostEvent::AdjustBrushRadius(-1.0))
            .unwrap();
        app.handle_event(HostEvent::AdjustBrushStrength(-0.5))
            .unwrap();
    }
    assert!((app.brush.radius - BRUSH_RADIUS_MIN).abs() < 1e-5);
    assert!((app.brush.strength - BRUSH_STRENGTH_MIN).abs() < 1e-5);

    let extract_3d_vp = |app: &DesktopStudioApp| -> Vec<u32> {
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

    app.set_brush(7.5, 2.2);
    app.handle_event(HostEvent::ToggleSculptMode).unwrap();
    assert!(app.sculpt_mode);

    let baseline_hash = app.step_and_render().expect("baseline two-pass render");
    let baseline_vp = extract_3d_vp(&app);
    assert!(
        app.last_gpu_cut_stats.is_some(),
        "expected AG-7/8 GpuDagCutStats in two-pass mode"
    );

    // Coalesced drag stroke inside 3D viewport pushes exactly ONE undo step.
    let cx = VIEWPORT_RECT.0 + VIEWPORT_RECT.2 / 2;
    let cy = VIEWPORT_RECT.1 + VIEWPORT_RECT.3 / 2;
    app.handle_event(HostEvent::ViewportPointerDown {
        x: cx,
        y: cy,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerDrag {
        x: cx + 18,
        y: cy + 8,
        dx: 18,
        dy: 8,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerDrag {
        x: cx + 32,
        y: cy + 14,
        dx: 14,
        dy: 6,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    assert_eq!(
        app.sculpt_undo_len(),
        1,
        "drag stroke must coalesce into a single undo entry"
    );
    assert_eq!(app.sculpt_stamps.len(), 3);
    let sculpted_hash = app.step_and_render().expect("sculpted two-pass render");
    let sculpted_vp = extract_3d_vp(&app);
    assert_ne!(sculpted_hash, baseline_hash);
    assert_ne!(sculpted_vp, baseline_vp);

    // Interleave an entity placement, then undo entity -> undo sculpt -> redo sculpt -> redo entity.
    let _ent_id = app
        .place_entity_at_norm(0.45, 0.50, LevelEntityKind::Crystal)
        .expect("place crystal after sculpt");
    assert_eq!(app.placed_entities.len(), 1);

    app.handle_event(HostEvent::Undo).unwrap();
    assert_eq!(app.placed_entities.len(), 0);
    assert_eq!(app.sculpt_stamps.len(), 3);

    app.handle_event(HostEvent::Undo).unwrap();
    assert_eq!(app.sculpt_stamps.len(), 0);
    let _ = app
        .step_and_render()
        .expect("undone sculpt two-pass render");
    let undone_vp = extract_3d_vp(&app);
    assert_eq!(
        undone_vp, baseline_vp,
        "sculpt undo must restore exact pre-stroke terrain & GPU VisBuffer pixels"
    );

    app.handle_event(HostEvent::Redo).unwrap();
    assert_eq!(app.sculpt_stamps.len(), 3);
    let _ = app
        .step_and_render()
        .expect("redone sculpt two-pass render");
    let redone_vp = extract_3d_vp(&app);
    assert_eq!(redone_vp, sculpted_vp);

    app.handle_event(HostEvent::Redo).unwrap();
    assert_eq!(app.placed_entities.len(), 1);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn obj_and_parametric_cad_visbuffer_render_and_sculpt_safety_guard() {
    use adaptive_geom::{BiomePropKind, DagScene, SourceMesh};
    use desktop_studio::VisBufferSceneSource;
    use desktop_studio::viewport::VIEWPORT_RECT;

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    let out_dir = std::env::temp_dir().join(format!("bs-studio-obj-{}", std::process::id()));
    std::fs::create_dir_all(&out_dir).expect("create temp obj dir");
    let obj_path = out_dir.join("unit_prism.obj");
    let obj_text = "\
v -1.0 -1.0 -1.0
v  1.0 -1.0 -1.0
v  1.0  1.0 -1.0
v -1.0  1.0 -1.0
v -1.0 -1.0  1.0
v  1.0 -1.0  1.0
v  1.0  1.0  1.0
v -1.0  1.0  1.0
f 1 2 3 4
f 5 6 7 8
f 1 2 6 5
f 2 3 7 6
f 3 4 8 7
f 4 1 5 8
";
    std::fs::write(&obj_path, obj_text).expect("write temp obj");

    app.load_obj_from_path(&obj_path)
        .expect("load OBJ into GPU VisBuffer");
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert!(!app.sculpt_mode);
    // Sculpt safety guard: must refuse to mutate or upload dirty terrain chunks over OBJ buffer.
    assert!(
        !app.apply_sculpt_brush(0.5, 0.5, true),
        "apply_sculpt_brush must return false when ImportedMesh is active"
    );

    let obj_hash = app.step_and_render().expect("render OBJ two-pass");
    assert_ne!(obj_hash, 0);
    let stats = app
        .last_gpu_cut_stats
        .expect("expected AG-7 stats after OBJ two-pass render");
    assert!(stats.total_on_cut > 0, "expected OBJ clusters on GPU cut");

    // Parametric CAD solid -> GPU VisBuffer.
    app.load_parametric_cad_to_visbuffer()
        .expect("load CAD solid into GPU VisBuffer");
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert!(!app.apply_sculpt_brush(0.5, 0.5, true));
    let cad_hash = app.step_and_render().expect("render CAD solid two-pass");
    assert_ne!(cad_hash, 0);
    assert_ne!(cad_hash, obj_hash);

    // Instanced DagScene -> GPU VisBuffer (AG-8).
    let prop_mesh = SourceMesh::biome_prop(BiomePropKind::AlpinePine, 7);
    let prop_dag = adaptive_geom::ClusterDag::build(&prop_mesh);
    let mut scene = DagScene::new();
    let mesh_id = scene.add_mesh("alpine_pine", prop_dag);
    for i in 0..4 {
        scene
            .add_instance_trs(
                (i + 1) as u64,
                mesh_id,
                [(i as f32 - 1.5) * 4.0, 0.0, 0.0],
                i as f32 * 0.4,
                1.0,
                [1.0, 1.0, 1.0],
            )
            .expect("add prop instance");
    }
    app.load_instanced_scene_to_visbuffer(scene);
    let inst_hash = app.step_and_render().expect("render instanced DagScene");
    assert_ne!(inst_hash, 0);
    assert!(app.last_gpu_cut_stats.is_some());

    // Returning to sculpt mode re-uploads terrain DAG and allows sculpting without panic.
    app.handle_event(HostEvent::ToggleSculptMode).unwrap();
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::Terrain);
    assert!(app.sculpt_mode);
    app.camera_zoom = 0.65;
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let terrain_hash = app.step_and_render().expect("render terrain after return");
    assert_ne!(terrain_hash, cad_hash);
    assert!(VIEWPORT_RECT.2 > 0);
    assert_eq!(app.workspace.context.core_copies, 0);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn interactive_mode_uis_cad_geo_image_dev_audio_zero_copy() {
    use asset_db::AssetKind;
    use desktop_studio::VisBufferSceneSource;
    use desktop_studio::modes_ui::{
        AUDIO_GRID_X0, AUDIO_GRID_Y0, AUDIO_PLAY_BTN, AUDIO_WAV_BTN, CAD_CYCLE_BTN,
        CAD_EXPORT_STEP_BTN, CAD_EXPORT_STL_BTN, CAD_FILLET_INC_BTN, CAD_IMPORT_VIS_BTN,
        DEV_CRATE_NEXT_BTN, DEV_EDIT_BTN, DEV_FILE_NEXT_BTN, DEV_LINE_DOWN_BTN, DEV_LOG_BTN,
        EDA_CLEAR_BTN, EDA_DRC_BTN, EDA_GERBER_BTN, EDA_GRID_RECT, EDA_LAYER_BTN,
        GEO_APPLY_TERRAIN_BTN, GEO_CYCLE_BTN, GEO_ELEV_INC_BTN, GEO_EXPORT_SVG_BTN,
        IMG_CANVAS_RECT, IMG_COLOR_BTN, IMG_ERASER_BTN, IMG_EXPORT_PNG_BTN, IMG_RAD_INC_BTN,
        IMG_REDO_BTN, IMG_UNDO_BTN, MEDIA_EDL_BTN, MEDIA_GAIN_INC_BTN, MEDIA_PLAY_BTN,
        MEDIA_SPLIT_BTN, MEDIA_TIMELINE_RECT, MEDIA_TRIM_INC_BTN, SIM_CHECK_MESH_BTN,
        SIM_FOOTPRINT_BTN, SIM_LOAD_INC_BTN, SIM_PRESET_BTN, SIM_SOLVE_BTN, SIM_STIFF_INC_BTN,
        UiRect, has_interactive_panel, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::StudioId;
    use live_link::LevelBiome;

    let click_rect = |app: &mut DesktopStudioApp, r: UiRect| {
        let x = r.x + r.w / 2;
        let y = r.y + r.h / 2;
        app.handle_event(HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        })
        .unwrap();
        app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    };

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. CAD interactive UI: cycle solid, adjust fillet, export STEP AP214, import to GPU VisBuffer.
    app.select_studio(StudioId::Cad);
    let initial_solid = app.workspace.interactive.cad.solid_name();
    click_rect(&mut app, CAD_CYCLE_BTN);
    assert_ne!(app.workspace.interactive.cad.solid_name(), initial_solid);
    let fillet_before = app.workspace.interactive.cad.fillet_r_m;
    click_rect(&mut app, CAD_FILLET_INC_BTN);
    assert!(app.workspace.interactive.cad.fillet_r_m > fillet_before);

    click_rect(&mut app, CAD_EXPORT_STEP_BTN);
    let step_path = app
        .last_step_export_path
        .clone()
        .expect("STEP export path recorded");
    let step_contents = std::fs::read_to_string(&step_path).expect("read exported STEP file");
    assert!(step_contents.contains("ISO-10303-21;"));
    assert!(step_contents.contains("MANIFOLD_SOLID_BREP"));
    let _ = std::fs::remove_file(&step_path);

    click_rect(&mut app, CAD_EXPORT_STL_BTN);
    assert!(app.workspace.interactive.cad.last_stl_bytes > 84);
    let stl_path = resolve_scratch_file(&format!(
        "{}.stl",
        app.workspace.interactive.cad.solid_name()
    ));
    assert!(
        stl_path.is_file(),
        "expected binary STL at {}",
        stl_path.display()
    );
    let _ = std::fs::remove_file(&stl_path);

    click_rect(&mut app, CAD_IMPORT_VIS_BTN);
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert_ne!(app.step_and_render().unwrap(), 0);
    app.restore_terrain_to_visbuffer();

    // 2. Geo interactive UI: cycle DEM preset, adjust elevation, apply DEM -> terrain + BSLEVEL.
    app.select_studio(StudioId::Geo);
    click_rect(&mut app, GEO_CYCLE_BTN);
    assert_eq!(app.workspace.interactive.geo.biome(), LevelBiome::Volcanic);
    let elev_before = app.workspace.interactive.geo.elevation_scale;
    click_rect(&mut app, GEO_ELEV_INC_BTN);
    assert!(app.workspace.interactive.geo.elevation_scale > elev_before);
    click_rect(&mut app, GEO_APPLY_TERRAIN_BTN);
    assert!(app.loaded_heightfield.is_some());
    assert_eq!(app.active_biome, LevelBiome::Volcanic);
    click_rect(&mut app, GEO_EXPORT_SVG_BTN);
    assert!(app.workspace.interactive.geo.last_svg_bytes > 500);
    let svg_path = resolve_scratch_file("volcanic_caldera_map.svg");
    assert!(
        svg_path.is_file(),
        "expected Geo SVG map at {}",
        svg_path.display()
    );
    let _ = std::fs::remove_file(&svg_path);
    assert_ne!(app.step_and_render().unwrap(), 0);

    // 3. Image interactive UI: pointer paint + color cycle + Undo/Redo + live AssetDb subscriber.
    let sub_id = app
        .workspace
        .context
        .doc
        .subscribe("studio_tex_watcher", Some(AssetKind::Texture));
    app.select_studio(StudioId::ImageTexture);
    let px_x = IMG_CANVAS_RECT.x + IMG_CANVAS_RECT.w / 2;
    let px_y = IMG_CANVAS_RECT.y + IMG_CANVAS_RECT.h / 2;
    app.handle_event(HostEvent::ViewportPointerDown {
        x: px_x,
        y: px_y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerDrag {
        x: px_x + 12,
        y: px_y + 8,
        dx: 12,
        dy: 8,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();

    click_rect(&mut app, IMG_COLOR_BTN);
    click_rect(&mut app, IMG_RAD_INC_BTN);
    assert!((app.workspace.interactive.paint.brush_radius - 5.0).abs() < 1e-4);
    click_rect(&mut app, IMG_CANVAS_RECT);
    let after_paint = app.workspace.interactive.paint.pixels.clone();
    click_rect(&mut app, IMG_UNDO_BTN);
    assert_ne!(app.workspace.interactive.paint.pixels, after_paint);
    click_rect(&mut app, IMG_REDO_BTN);
    assert_eq!(app.workspace.interactive.paint.pixels, after_paint);
    click_rect(&mut app, IMG_ERASER_BTN);
    assert!(app.workspace.interactive.paint.eraser);
    click_rect(&mut app, IMG_EXPORT_PNG_BTN);
    assert!(app.workspace.interactive.paint.last_png_bytes > 100);
    let png_path = resolve_scratch_file("hero_albedo.png");
    assert!(png_path.is_file());
    let _ = std::fs::remove_file(&png_path);

    let notifications = app.workspace.context.doc.db.drain_events(sub_id);
    assert!(
        notifications
            .iter()
            .any(|n| n.uri == "textures://hero/painted_albedo.png"),
        "expected AssetDb subscriber invalidation for painted_albedo.png"
    );
    assert_ne!(app.step_and_render().unwrap(), 0);

    // 4. Dev interactive UI: workspace scan + crate/file browse + preview (no nested cargo subprocess!).
    app.select_studio(StudioId::DevSelfHost);
    assert!(
        !app.workspace.interactive.dev.crates.is_empty(),
        "expected DevSelfHost auto-scan to discover forge crates"
    );
    let first_crate_idx = app.workspace.interactive.dev.selected_crate_idx;
    click_rect(&mut app, DEV_CRATE_NEXT_BTN);
    assert_ne!(
        app.workspace.interactive.dev.selected_crate_idx,
        first_crate_idx
    );
    if app.workspace.interactive.dev.files.len() > 1 {
        let first_file_idx = app.workspace.interactive.dev.selected_file_idx;
        click_rect(&mut app, DEV_FILE_NEXT_BTN);
        assert_ne!(
            app.workspace.interactive.dev.selected_file_idx,
            first_file_idx
        );
    }
    assert!(!app.workspace.interactive.dev.preview_lines.is_empty());
    assert_ne!(app.step_and_render().unwrap(), 0);

    // 5. Audio interactive UI: pad toggle, Play transport advance, spectrum update, WAV -> AssetDb.
    app.select_studio(StudioId::Audio);
    let before_pad = app.workspace.interactive.audio.steps[0][1];
    app.handle_event(HostEvent::ViewportPointerDown {
        x: AUDIO_GRID_X0 + 16 + 4,
        y: AUDIO_GRID_Y0 + 4,
        right_button: false,
        shift: false,
    })
    .unwrap();
    assert_ne!(app.workspace.interactive.audio.steps[0][1], before_pad);

    click_rect(&mut app, AUDIO_PLAY_BTN);
    assert!(app.workspace.interactive.audio.playing);
    let step_start = app.workspace.interactive.audio.playhead_step;
    for _ in 0..15 {
        let _ = app.step_and_render().unwrap();
    }
    assert_ne!(app.workspace.interactive.audio.playhead_step, step_start);
    assert!(
        app.workspace
            .interactive
            .audio
            .spectrum_bands
            .iter()
            .any(|&b| b > 0.0)
    );

    click_rect(&mut app, AUDIO_WAV_BTN);
    let wav_rec = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("audio://masters/track_01_master.wav")
        .expect("WAV asset published to AssetDb");
    assert_eq!(&wav_rec.payload[0..4], b"RIFF");
    assert_eq!(&wav_rec.payload[8..12], b"WAVE");
    assert_eq!(app.workspace.context.core_copies, 0);

    // 6. Media interactive UI: trim, split, scrub, playhead advance, and EDL export -> AssetDb + scratch.
    app.select_studio(StudioId::Media);
    assert!(has_interactive_panel(StudioId::Media));
    let clip0_len = app.workspace.interactive.media.clips[0].duration_sec;
    click_rect(&mut app, MEDIA_TRIM_INC_BTN);
    assert!(app.workspace.interactive.media.clips[0].duration_sec > clip0_len);
    click_rect(&mut app, MEDIA_GAIN_INC_BTN);
    let clips_before = app.workspace.interactive.media.clips.len();
    click_rect(&mut app, MEDIA_SPLIT_BTN);
    assert_eq!(
        app.workspace.interactive.media.clips.len(),
        clips_before + 1
    );
    click_rect(&mut app, MEDIA_TIMELINE_RECT);
    let playhead_before = app.workspace.interactive.media.playhead_sec;
    click_rect(&mut app, MEDIA_PLAY_BTN);
    let _ = app.step_and_render().unwrap();
    assert_ne!(
        app.workspace.interactive.media.playhead_sec,
        playhead_before
    );
    click_rect(&mut app, MEDIA_EDL_BTN);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("media://timelines/master.edl")
            .is_some()
    );
    let edl_path = resolve_scratch_file("media-master.edl");
    assert!(
        edl_path.is_file(),
        "expected scratch EDL at {}",
        edl_path.display()
    );
    let _ = std::fs::remove_file(&edl_path);

    // 7. EDA interactive UI: layer toggle, trace route, DRC edge check, and Gerber/Excellon export.
    app.select_studio(StudioId::Eda);
    assert!(has_interactive_panel(StudioId::Eda));
    click_rect(&mut app, EDA_LAYER_BTN);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    let edge_cell_x = EDA_GRID_RECT.x + 4;
    let edge_cell_y = EDA_GRID_RECT.y + 4;
    app.handle_event(HostEvent::ViewportPointerDown {
        x: edge_cell_x,
        y: edge_cell_y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    click_rect(&mut app, EDA_DRC_BTN);
    assert!(app.workspace.interactive.eda.drc_violations > 0);
    click_rect(&mut app, EDA_CLEAR_BTN);
    assert_eq!(app.workspace.interactive.eda.drc_violations, 2);
    click_rect(&mut app, EDA_GERBER_BTN);
    assert!(app.mode_status.contains("DRC failed"));
    app.run_script_text("eda_route vcc top\neda_route gnd bottom")
        .unwrap();
    assert_eq!(app.workspace.interactive.eda.drc_violations, 0);
    click_rect(&mut app, EDA_GERBER_BTN);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("eda://boards/main_top.gbr")
            .is_some()
    );
    let bundle = std::path::Path::new(app.mode_status.strip_prefix("Review bundle ").unwrap());
    for layer in ["top.gbr", "bottom.gbr", "outline.gbr", "holes.drl"] {
        assert!(bundle.join(layer).is_file());
    }

    // 8. SimAnalysis interactive UI: preset cycle, load/stiffness tuning, FEM solve -> AssetDb.
    app.select_studio(StudioId::SimAnalysis);
    assert!(has_interactive_panel(StudioId::SimAnalysis));
    let def0 = app.workspace.interactive.sim.max_deflection_mm;
    click_rect(&mut app, SIM_LOAD_INC_BTN);
    assert!(app.workspace.interactive.sim.max_deflection_mm > def0);
    let def1 = app.workspace.interactive.sim.max_deflection_mm;
    click_rect(&mut app, SIM_STIFF_INC_BTN);
    assert!(app.workspace.interactive.sim.max_deflection_mm < def1);
    click_rect(&mut app, SIM_PRESET_BTN);
    assert_eq!(
        app.workspace.interactive.sim.preset_name(),
        "SIMPLY_SUPPORTED"
    );
    click_rect(&mut app, SIM_SOLVE_BTN);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("sim://fem/beam_solution.json")
            .is_some()
    );

    let line_peak = app.workspace.interactive.sim.max_stress_mpa;
    click_rect(&mut app, SIM_FOOTPRINT_BTN);
    assert_eq!(
        app.workspace.interactive.sim.preset_name(),
        "SUPPORTED_STRIP"
    );
    assert!(app.workspace.interactive.sim.max_stress_mpa < line_peak);
    click_rect(&mut app, SIM_CHECK_MESH_BTN);
    assert_eq!(app.mode_status, "2X MESH PEAK -0.1% RMS +0.1%");
    click_rect(&mut app, SIM_FOOTPRINT_BTN);
    assert_eq!(
        app.workspace.interactive.sim.preset_name(),
        "SIMPLY_SUPPORTED"
    );

    // 9. Dev text edit buffer & cursor navigation without mutating real repo files.
    app.select_studio(StudioId::DevSelfHost);
    assert!(!app.is_dev_text_editing());
    click_rect(&mut app, DEV_LINE_DOWN_BTN);
    click_rect(&mut app, DEV_LOG_BTN);
    assert!(app.workspace.interactive.dev.show_output);
    click_rect(&mut app, DEV_LOG_BTN);
    assert!(!app.workspace.interactive.dev.show_output);
    app.handle_event(HostEvent::TextCursorMove(10)).unwrap();
    click_rect(&mut app, DEV_EDIT_BTN);
    assert!(app.is_dev_text_editing());
    app.handle_event(HostEvent::TextEnd).unwrap();
    app.handle_event(HostEvent::TextColMove(-1)).unwrap();
    app.handle_event(HostEvent::TextHome).unwrap();
    app.handle_event(HostEvent::TextChar('X')).unwrap();
    assert!(app.workspace.interactive.dev.dirty);
    app.handle_event(HostEvent::TextBackspace).unwrap();
    app.handle_event(HostEvent::DevFindNext).unwrap();
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert!(!app.is_dev_text_editing());
    assert_ne!(app.step_and_render().unwrap(), 0);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn dcc_glb_export_and_pie_audio_trigger_work_cleanly() {
    use desktop_studio::synthesize_pie_chime_pcm16;
    use live_link::level::LevelEntityKind;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.65;

    let out_dir = std::env::temp_dir().join(format!("bs-glb-test-{}", std::process::id()));
    let glb_path = out_dir.join("hero_character.glb");
    let glb_len = app.export_dcc_hero_glb(&glb_path).expect("export GLB");
    assert!(glb_len > 200);
    let glb_bytes = std::fs::read(&glb_path).unwrap();
    assert_eq!(&glb_bytes[0..4], b"glTF");
    let _ = std::fs::remove_dir_all(&out_dir);

    assert!(
        app.place_entity_at_norm(0.50, 0.50, LevelEntityKind::PlayerSpawn)
            .is_some()
    );
    assert!(
        app.place_entity_at_norm(0.50, 0.50, LevelEntityKind::Crystal)
            .is_some()
    );
    assert!(app.toggle_playtest());
    assert!(app.step_playtest(0.0, 0.0, 0.02));
    assert_eq!(app.pie_audio_trigger, Some(2));
    let pcm = synthesize_pie_chime_pcm16(2, 22_050);
    assert!(!pcm.is_empty());
    assert!(pcm.iter().any(|&s| s != 0));
}

#[test]
fn media_mp4_exporter_muxes_video_and_audio_with_ftyp_header() {
    let mut app = DesktopStudioApp::new();
    let out_dir = std::env::temp_dir().join(format!("bs-mp4-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&out_dir);
    let mp4_path = out_dir.join("test_reel.mp4");

    let byte_len = app
        .export_media_mp4(&mp4_path, 15)
        .expect("ffmpeg muxes Studio frames + WAV into valid MP4");
    assert!(byte_len > 2_000, "unexpectedly small MP4: {byte_len}");
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, byte_len);

    let data = std::fs::read(&mp4_path).unwrap();
    assert!(data.len() > 12);
    assert_eq!(&data[4..8], b"ftyp", "expected ISO BMFF ftyp header");
    assert_eq!(app.workspace.context.core_copies, 0);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn hero_glb_textured_roundtrip_live_paint_3d_anim_and_dev_error_jump() {
    use desktop_studio::modes_ui::{
        DEV_JMP_ERR_BTN, IMG_CANVAS_RECT, IMG_VIEW_HERO_BTN, hit_test_mode_ui,
    };
    use desktop_studio::studio_shell::StudioId;
    use live_link::import_glb_mesh_bytes;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.7;

    // 1. Activate hero mesh via Image APPLY -> 3D and verify live paint stroke updates 3D viewport pixels
    app.select_studio(StudioId::ImageTexture);
    let act_apply = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_VIEW_HERO_BTN.x + 10,
        IMG_VIEW_HERO_BTN.y + 8,
        false,
    )
    .expect("hit IMG_VIEW_HERO_BTN");
    app.execute_mode_ui_action(act_apply).unwrap();
    assert!(app.hero_mesh_active);

    let h_pre_paint = app.step_and_render().unwrap();
    let act_paint = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_CANVAS_RECT.x + IMG_CANVAS_RECT.w / 2,
        IMG_CANVAS_RECT.y + IMG_CANVAS_RECT.h / 2,
        false,
    )
    .expect("hit IMG_CANVAS_RECT");
    app.execute_mode_ui_action(act_paint).unwrap();
    let h_post_paint = app.step_and_render().unwrap();
    assert_ne!(
        h_pre_paint, h_post_paint,
        "live paint stroke must update 3D hero"
    );

    // 2. Export textured hero GLB, decode via pure-std importer, and reload via --glb path
    let out_dir = std::env::temp_dir().join(format!("bs-glb-rt-{}", std::process::id()));
    let glb_path = out_dir.join("hero_painted.glb");
    let _ = app
        .export_dcc_hero_glb(&glb_path)
        .expect("export textured hero GLB");
    let glb_bytes = std::fs::read(&glb_path).unwrap();
    let glb_str = String::from_utf8_lossy(&glb_bytes);
    assert!(glb_str.contains("\"baseColorTexture\""));
    assert!(glb_str.contains("\"image/png\""));

    let decoded = import_glb_mesh_bytes(&glb_bytes).expect("import exported hero GLB");
    assert!(!decoded.positions.is_empty());
    assert_eq!(decoded.positions.len(), decoded.colors.len());

    // 3. Toggle articulated hero animation and verify phase advance + distinct hashes
    app.paused = false;
    app.handle_event(HostEvent::ToggleHeroAnim).unwrap();
    assert!(app.hero_anim_playing);
    let h_anim0 = app.step_and_render().unwrap();
    let h_anim1 = app.step_and_render().unwrap();
    assert!(app.hero_anim_phase > 0.2);
    assert_ne!(h_anim0, h_anim1);

    let tris = app
        .load_glb_from_path(&glb_path)
        .expect("load_glb_from_path");
    assert_eq!(tris, decoded.indices.len());
    let _ = std::fs::remove_dir_all(&out_dir);

    // 4. Verify DevSelfHost HostEvent::Undo/Redo and ModeUiAction::DevJumpError
    app.select_studio(StudioId::DevSelfHost);
    app.handle_event(HostEvent::SelectStudio(StudioId::DevSelfHost))
        .unwrap();
    let initial_line0 = app.workspace.interactive.dev.edit_lines[0].clone();
    app.workspace.interactive.dev.toggle_editing();
    app.handle_event(HostEvent::TextChar('Z')).unwrap();
    assert_ne!(app.workspace.interactive.dev.edit_lines[0], initial_line0);
    app.handle_event(HostEvent::Undo).unwrap();
    assert_eq!(app.workspace.interactive.dev.edit_lines[0], initial_line0);
    app.handle_event(HostEvent::Redo).unwrap();
    assert_ne!(app.workspace.interactive.dev.edit_lines[0], initial_line0);

    app.workspace.interactive.dev.last_output_lines =
        vec!["  --> core/live-link/src/lib.rs:5:3".to_string()];
    let act_jmp = hit_test_mode_ui(
        StudioId::DevSelfHost,
        DEV_JMP_ERR_BTN.x + 8,
        DEV_JMP_ERR_BTN.y + 8,
        false,
    )
    .expect("hit DEV_JMP_ERR_BTN");
    app.execute_mode_ui_action(act_jmp).unwrap();
    let dev = &app.workspace.interactive.dev;
    assert_eq!(dev.crates[dev.selected_crate_idx], "core/live-link");
    assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
    assert_eq!((dev.cursor_line, dev.cursor_col), (4, 2));
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn gpu_albedo_texture_sun_gi_cad_gcode_and_audio_mute_work_cleanly() {
    use desktop_studio::modes_ui::{
        CAD_EXPORT_GCODE_BTN, IMG_CANVAS_RECT, IMG_VIEW_HERO_BTN, audio_track_mute_rect,
        hit_test_mode_ui, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::StudioId;

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.7;

    // 1. Live GPU albedo texture overlay from Image Studio -> 3D hero viewport
    app.select_studio(StudioId::ImageTexture);
    let act_paint = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_CANVAS_RECT.x + IMG_CANVAS_RECT.w / 2,
        IMG_CANVAS_RECT.y + IMG_CANVAS_RECT.h / 2,
        false,
    )
    .expect("hit IMG_CANVAS_RECT");
    app.execute_mode_ui_action(act_paint).unwrap();
    let act_apply = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_VIEW_HERO_BTN.x + 8,
        IMG_VIEW_HERO_BTN.y + 8,
        false,
    )
    .expect("hit IMG_VIEW_HERO_BTN");
    app.execute_mode_ui_action(act_apply).unwrap();
    let h_albedo = app.step_and_render().unwrap();

    // 2. Dynamic sun angle & GI re-propagation via CycleSunAngle ('L')
    app.handle_event(HostEvent::CycleSunAngle).unwrap();
    assert_eq!(app.sun_angle_idx, 1);
    let h_sun = app.step_and_render().unwrap();
    assert_ne!(
        h_albedo, h_sun,
        "sun angle + GI update must change rendered frame"
    );

    // 3. CAD G-code export button writes RS-274 .nc to scratch + AssetDb
    app.select_studio(StudioId::Cad);
    let act_gcode = hit_test_mode_ui(
        StudioId::Cad,
        CAD_EXPORT_GCODE_BTN.x + 8,
        CAD_EXPORT_GCODE_BTN.y + 8,
        false,
    )
    .expect("hit CAD_EXPORT_GCODE_BTN");
    app.execute_mode_ui_action(act_gcode).unwrap();
    assert!(app.workspace.interactive.cad.last_gcode_bytes > 100);
    let nc_path = resolve_scratch_file("filleted_bracket.nc");
    let nc_text = std::fs::read_to_string(&nc_path).expect("saved .nc file");
    assert!(nc_text.contains("G21"));
    assert!(nc_text.contains("M30"));
    let _ = std::fs::remove_file(&nc_path);

    // 4. Audio per-track mute UI hit-testing + silent WAV verification
    app.select_studio(StudioId::Audio);
    for track in 0..4 {
        let r = audio_track_mute_rect(track);
        let act =
            hit_test_mode_ui(StudioId::Audio, r.x + 4, r.y + 4, false).expect("hit mute track");
        app.execute_mode_ui_action(act).unwrap();
    }
    assert_eq!(app.workspace.interactive.audio.track_muted, [true; 4]);
    let _ = app.workspace.interactive.audio.synthesize_wav();
    assert_eq!(app.workspace.interactive.audio.last_peak, 0.0);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn wave_f_live_timeline_biome_switcher_and_stereo_audio_end_to_end() {
    use desktop_studio::modes_ui::{
        AUDIO_GAIN_DEC_BTN, AUDIO_SEL_TRACK_BTN, AUDIO_WAV_BTN, GEO_BIOME_BTN, MEDIA_TIMELINE_RECT,
        ModeUiAction, hit_test_mode_ui, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::StudioId;
    use live_link::level::{LevelBiome, PlayableLevel};
    use timeline::edit::Edit;
    use timeline::time::{TICKS_PER_SECOND, Time};

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.camera_zoom = 0.72;

    // 1. Live hosted 3-track timeline inside bws DesktopStudioApp
    assert_eq!(app.timeline_view.timeline.tracks.len(), 3);
    app.select_studio(StudioId::Media);
    app.handle_event(HostEvent::SelectStudio(StudioId::Media))
        .unwrap();

    // Scrub playhead across the timeline and verify AnimationDriver + AudioDriver + VideoDriver evaluate live
    app.execute_mode_ui_action(ModeUiAction::MediaScrub(0.65))
        .unwrap();
    let sample = app.timeline_sample;
    assert!(
        sample.anim_value > 1.0,
        "expected anim curve > 1.0, got {}",
        sample.anim_value
    );
    assert!(
        sample.video_frame > 100,
        "expected 30fps video frame > 100, got {}",
        sample.video_frame
    );
    assert!(
        (app.hero_anim_phase - sample.anim_value as f32).abs() < 1e-4,
        "Media studio playhead must drive hero_anim_phase"
    );
    let _ = app.step_and_render().unwrap();

    // Verify timeline::edit::UndoStack + Ctrl+Z / Ctrl+Y in Media studio
    let video_clips_before = app.timeline_view.timeline.tracks[2].clips.len();
    app.apply_timeline_edit(Edit::SplitClip {
        track: 2,
        clip: 0,
        at: Time(2 * TICKS_PER_SECOND),
    })
    .expect("split track 2 clip at 2s");
    assert_eq!(
        app.timeline_view.timeline.tracks[2].clips.len(),
        video_clips_before + 1
    );
    app.handle_event(HostEvent::Undo).unwrap();
    assert_eq!(
        app.timeline_view.timeline.tracks[2].clips.len(),
        video_clips_before
    );
    app.handle_event(HostEvent::Redo).unwrap();
    assert_eq!(
        app.timeline_view.timeline.tracks[2].clips.len(),
        video_clips_before + 1
    );

    // Hit-test MEDIA_TIMELINE_RECT scrub
    let act_scrub = hit_test_mode_ui(
        StudioId::Media,
        MEDIA_TIMELINE_RECT.x + MEDIA_TIMELINE_RECT.w / 4,
        MEDIA_TIMELINE_RECT.y + 10,
        false,
    )
    .expect("hit MEDIA_TIMELINE_RECT");
    app.execute_mode_ui_action(act_scrub).unwrap();

    // 2. Interactive Biome switcher (`HostEvent::CycleBiome` + `GEO_BIOME_BTN`) + BSLEVEL round-trip
    app.select_studio(StudioId::Geo);
    assert_eq!(app.active_biome, LevelBiome::Alpine);
    let h_alpine = app.step_and_render().unwrap();

    app.handle_event(HostEvent::CycleBiome).unwrap();
    assert_eq!(app.active_biome, LevelBiome::Forest);
    let h_forest = app.step_and_render().unwrap();
    assert_ne!(
        h_alpine, h_forest,
        "biome switch must visibly update viewport"
    );

    let act_biome = hit_test_mode_ui(
        StudioId::Geo,
        GEO_BIOME_BTN.x + 12,
        GEO_BIOME_BTN.y + 8,
        false,
    )
    .expect("hit GEO_BIOME_BTN");
    app.execute_mode_ui_action(act_biome).unwrap();
    assert_eq!(app.active_biome, LevelBiome::Volcanic);
    let h_volcanic = app.step_and_render().unwrap();
    assert_ne!(h_forest, h_volcanic);

    let lvl_path = resolve_scratch_file("wave_f_volcanic.bslevel");
    app.export_level_to_path(&lvl_path).unwrap();
    let loaded = PlayableLevel::load_from_path(&lvl_path).unwrap();
    assert_eq!(loaded.biome, LevelBiome::Volcanic);
    let _ = std::fs::remove_file(&lvl_path);

    // 3. Audio track select, per-track gain, and stereo WAV export (`channels == 2`)
    app.select_studio(StudioId::Audio);
    assert_eq!(app.workspace.interactive.audio.selected_track, 0);
    let act_sel = hit_test_mode_ui(
        StudioId::Audio,
        AUDIO_SEL_TRACK_BTN.x + 8,
        AUDIO_SEL_TRACK_BTN.y + 6,
        false,
    )
    .expect("hit AUDIO_SEL_TRACK_BTN");
    app.execute_mode_ui_action(act_sel).unwrap();
    assert_eq!(app.workspace.interactive.audio.selected_track, 1);

    let gain_before = app.workspace.interactive.audio.track_gain[1];
    let act_gain = hit_test_mode_ui(
        StudioId::Audio,
        AUDIO_GAIN_DEC_BTN.x + 6,
        AUDIO_GAIN_DEC_BTN.y + 6,
        false,
    )
    .expect("hit AUDIO_GAIN_DEC_BTN");
    app.execute_mode_ui_action(act_gain).unwrap();
    assert!(app.workspace.interactive.audio.track_gain[1] < gain_before);

    let act_wav = hit_test_mode_ui(
        StudioId::Audio,
        AUDIO_WAV_BTN.x + 8,
        AUDIO_WAV_BTN.y + 6,
        false,
    )
    .expect("hit AUDIO_WAV_BTN");
    app.execute_mode_ui_action(act_wav).unwrap();
    let wav_rec = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri("audio://masters/track_01_master.wav")
        .expect("WAV asset in AssetDb");
    assert_eq!(
        u16::from_le_bytes(wav_rec.payload[22..24].try_into().unwrap()),
        2
    );
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn wave_g_pen_pressure_latency_stereo_audio_dev_clippy_and_biome_handoff() {
    use desktop_studio::modes_ui::{
        DEV_RUN_CLIPPY_BTN, ModeUiAction, hit_test_mode_ui, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::synthesize_pie_chime_stereo_pcm16;
    use live_link::level::{LevelBiome, PlayableLevel};

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. Stylus PenPressure event modulates paint stroke & terrain sculpt strength
    app.handle_event(HostEvent::PenPressure {
        pressure: 0.20,
        tilt_x: 12,
        tilt_y: -6,
        is_pen: true,
    })
    .unwrap();
    assert!(app.pen_active);
    assert!((app.pen_pressure - 0.20).abs() < 1e-4);

    let pre_pixels = app.workspace.interactive.paint.pixels.clone();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    let changed_light = app
        .workspace
        .interactive
        .paint
        .pixels
        .iter()
        .zip(pre_pixels.iter())
        .filter(|(a, b)| a != b)
        .count();

    app.workspace.interactive.paint.undo();
    app.handle_event(HostEvent::PenPressure {
        pressure: 1.0,
        tilt_x: 0,
        tilt_y: 0,
        is_pen: false,
    })
    .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    let changed_heavy = app
        .workspace
        .interactive
        .paint
        .pixels
        .iter()
        .zip(pre_pixels.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed_heavy > changed_light);

    // Sculpt brush modulation at low vs high pressure
    app.handle_event(HostEvent::PenPressure {
        pressure: 0.25,
        tilt_x: 0,
        tilt_y: 0,
        is_pen: true,
    })
    .unwrap();
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let low_stamp = app.sculpt_stamps.last().unwrap().delta_y;
    app.handle_event(HostEvent::PenPressure {
        pressure: 1.0,
        tilt_x: 0,
        tilt_y: 0,
        is_pen: false,
    })
    .unwrap();
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let high_stamp = app.sculpt_stamps.last().unwrap().delta_y;
    assert!(high_stamp > low_stamp * 1.5);

    // 2. Latency telemetry + stereo PIE chimes + step playback PCM
    app.record_input_latency_ms(2.4);
    app.record_input_latency_ms(5.1);
    assert_eq!(app.input_latency_samples, 2);
    assert!((app.last_input_latency_ms - 5.1).abs() < 1e-4);
    assert!((app.max_input_latency_ms - 5.1).abs() < 1e-4);

    let chime = synthesize_pie_chime_stereo_pcm16(2, 22_050);
    assert!(chime.len() > 2000 && chime.len().is_multiple_of(2));
    assert!(chime.iter().any(|&s| s != 0));

    // 3. DevSelfHost DEV_RUN_CLIPPY_BTN hit-testing & syntax-tinted gutter frame render
    app.select_studio(StudioId::DevSelfHost);
    let act_clippy = hit_test_mode_ui(
        StudioId::DevSelfHost,
        DEV_RUN_CLIPPY_BTN.x + 8,
        DEV_RUN_CLIPPY_BTN.y + 8,
        false,
    )
    .expect("hit DEV_RUN_CLIPPY_BTN");
    assert_eq!(act_clippy, ModeUiAction::DevRunClippy);
    app.workspace.interactive.dev.preview_lines = vec![
        "// comment highlight".to_string(),
        "#[derive(Debug)]".to_string(),
        "pub fn demo() {}".to_string(),
        "    let x = 1;".to_string(),
    ];
    assert_ne!(app.step_and_render().unwrap(), 0);

    // 4. All 3 biomes round-trip through export_level_to_path
    for expected in [LevelBiome::Forest, LevelBiome::Volcanic, LevelBiome::Alpine] {
        let got = app.cycle_biome();
        assert_eq!(got, expected);
        let p = resolve_scratch_file(&format!("wave_g_{}.bslevel", expected.as_str()));
        app.export_level_to_path(&p).unwrap();
        let loaded = PlayableLevel::load_from_path(&p).unwrap();
        assert_eq!(loaded.biome, expected);
        let _ = std::fs::remove_file(&p);
    }
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn wave_h_live_nodegraph_session_roundtrip_script_and_latency_csv() {
    use desktop_studio::modes_ui::{IMG_PROC_GRAPH_BTN, hit_test_mode_ui, resolve_scratch_file};
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::{LatencyCsvLogger, StudioSessionData, run_studio_script_file};
    use live_link::level::LevelBiome;

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. Live hosted 4-node `nodegraph` procedural texture evaluation + lazy caching + Undo/Redo
    assert_eq!(app.proc_graph.node_count(), 4);
    assert_eq!(app.proc_graph.eval_calls(), 0);
    app.select_studio(StudioId::ImageTexture);
    let baseline = app.workspace.interactive.paint.pixels.clone();

    let act_node = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_PROC_GRAPH_BTN.x + 8,
        IMG_PROC_GRAPH_BTN.y + 8,
        false,
    )
    .expect("hit IMG_PROC_GRAPH_BTN");
    app.execute_mode_ui_action(act_node).unwrap();
    // First demand evaluates all 4 nodes; subsequent blend parameter edits re-evaluate ONLY the downstream blend node.
    assert_eq!(app.proc_graph.eval_calls(), 4);
    assert_ne!(app.workspace.interactive.paint.pixels, baseline);
    let b1 = app.proc_graph.blend_factor();

    app.execute_mode_ui_action(act_node).unwrap();
    assert_eq!(app.proc_graph.eval_calls(), 5);
    assert_ne!(app.proc_graph.blend_factor(), b1);

    assert!(app.proc_graph.undo().unwrap());
    assert!((app.proc_graph.blend_factor() - b1).abs() < 1e-6);
    assert!(app.proc_graph.redo().unwrap());

    // 2. Unified `BSSESSION 1` save/load round-trip + hostile malformed rejection
    app.select_studio(StudioId::Audio);
    app.cycle_biome(); // Alpine -> Forest
    app.cycle_sun_angle();
    app.workspace.interactive.cad.cycle_solid();
    app.workspace.interactive.audio.bpm = 138.0;
    app.workspace.interactive.audio.toggle_track_mute(2);
    app.workspace.interactive.audio.adjust_track_gain(1, -0.45);
    app.workspace.interactive.media.scrub_to(7.25);

    let sess_path = resolve_scratch_file("wave_h_test.bssession");
    app.save_session_to_path(&sess_path).unwrap();

    let mut restored = DesktopStudioApp::new();
    let loaded_data = restored.load_session_from_path(&sess_path).unwrap();
    let _ = std::fs::remove_file(&sess_path);
    assert_eq!(loaded_data.biome, LevelBiome::Forest);
    assert_eq!(restored.active_studio, StudioId::Audio);
    assert_eq!(restored.active_biome, LevelBiome::Forest);
    assert!((restored.workspace.interactive.audio.bpm - 138.0).abs() < 1e-2);
    assert!(restored.workspace.interactive.audio.track_muted[2]);
    assert!((restored.workspace.interactive.media.playhead_sec - 7.25).abs() < 1e-2);
    assert!((restored.proc_graph.blend_factor() - app.proc_graph.blend_factor()).abs() < 1e-4);
    assert!(StudioSessionData::from_text("BAD HEADER\nstudio=0").is_err());

    // 3. Studio CLI batch script execution
    let script_path = resolve_scratch_file("wave_h_recipe.bs");
    std::fs::write(
        &script_path,
        "# Wave H smoke recipe\nrun_studio cad\nquery core_copies\nquery asset_count\n",
    )
    .unwrap();
    let summary = run_studio_script_file(&script_path).unwrap();
    let _ = std::fs::remove_file(&script_path);
    assert!(summary.contains("script_ok cmds=3 core_copies=0"));

    // 4. Versioned tablet latency CSV logging
    let csv_path = resolve_scratch_file("wave_h_latency.csv");
    {
        let mut logger = LatencyCsvLogger::create(&csv_path).unwrap();
        logger.log_sample(1, 2.345, 0.45, true).unwrap();
        logger.log_sample(2, 4.100, 0.90, false).unwrap();
    }
    let csv = std::fs::read_to_string(&csv_path).unwrap();
    let _ = std::fs::remove_file(&csv_path);
    assert!(csv.starts_with("version,sample_idx,latency_ms,pen_pressure,pen_active"));
    assert!(csv.contains("1,1,2.345,0.450,1"));
    assert!(csv.contains("1,2,4.100,0.900,0"));
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn wave_i_nodegraph_controls_dev_symbol_jump_audio_fx_and_portable_game_package() {
    use desktop_studio::modes_ui::{
        AUDIO_FX_BTN, DEV_SYM_NEXT_BTN, IMG_NODE_REDO_BTN, IMG_NODE_SOLID_BTN, IMG_NODE_UNDO_BTN,
        IMG_PROC_GRAPH_BTN, hit_test_mode_ui, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::{AudioMasterFx, StudioId};
    use desktop_studio::{
        StudioSessionData, export_portable_game_package, run_smoke_session_with_options,
        verify_portable_game_package,
    };

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. Live nodegraph solid cycle + lazy cache + Undo/Redo UI buttons
    app.select_studio(StudioId::ImageTexture);
    let act_blend = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_PROC_GRAPH_BTN.x + 8,
        IMG_PROC_GRAPH_BTN.y + 8,
        false,
    )
    .expect("hit IMG_PROC_GRAPH_BTN");
    app.execute_mode_ui_action(act_blend).unwrap();
    assert_eq!(app.proc_graph.eval_calls(), 4);
    let after_blend_pixels = app.workspace.interactive.paint.pixels.clone();

    let act_solid = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_NODE_SOLID_BTN.x + 8,
        IMG_NODE_SOLID_BTN.y + 6,
        false,
    )
    .expect("hit IMG_NODE_SOLID_BTN");
    app.execute_mode_ui_action(act_solid).unwrap();
    // Only solid + downstream blend re-evaluate (lazy DAG skips gradient & blur -> +2 calls).
    assert_eq!(app.proc_graph.eval_calls(), 6);
    let s1 = app.proc_graph.solid_luma();
    assert!((s1 - 0.72).abs() > 1e-4);
    assert_ne!(app.workspace.interactive.paint.pixels, after_blend_pixels);
    let after_solid_pixels = app.workspace.interactive.paint.pixels.clone();

    let act_undo = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_NODE_UNDO_BTN.x + 8,
        IMG_NODE_UNDO_BTN.y + 6,
        false,
    )
    .expect("hit IMG_NODE_UNDO_BTN");
    app.execute_mode_ui_action(act_undo).unwrap();
    assert!((app.proc_graph.solid_luma() - 0.72).abs() < 1e-6);
    assert_eq!(app.proc_graph.undo_len(), 1);
    assert_eq!(app.proc_graph.redo_len(), 1);
    assert_eq!(app.workspace.interactive.paint.pixels, after_blend_pixels);

    let act_redo = hit_test_mode_ui(
        StudioId::ImageTexture,
        IMG_NODE_REDO_BTN.x + 8,
        IMG_NODE_REDO_BTN.y + 6,
        false,
    )
    .expect("hit IMG_NODE_REDO_BTN");
    app.execute_mode_ui_action(act_redo).unwrap();
    assert!((app.proc_graph.solid_luma() - s1).abs() < 1e-6);
    assert_eq!(app.proc_graph.undo_len(), 2);
    assert_eq!(app.proc_graph.redo_len(), 0);
    assert_eq!(app.workspace.interactive.paint.pixels, after_solid_pixels);

    // 2. DevSelfHost symbol jump button navigates real Rust definitions
    app.select_studio(StudioId::DevSelfHost);
    app.workspace.interactive.dev.edit_lines = vec![
        "// comment".to_string(),
        "pub struct DemoActor { hp: i32 }".to_string(),
        "impl DemoActor {".to_string(),
        "    pub fn step(&mut self) { self.hp += 1; }".to_string(),
        "}".to_string(),
    ];
    app.workspace.interactive.dev.cursor_line = 0;
    let act_sym = hit_test_mode_ui(
        StudioId::DevSelfHost,
        DEV_SYM_NEXT_BTN.x + 8,
        DEV_SYM_NEXT_BTN.y + 6,
        false,
    )
    .expect("hit DEV_SYM_NEXT_BTN");
    app.execute_mode_ui_action(act_sym).unwrap();
    let l1 = app.workspace.interactive.dev.cursor_line;
    assert!(
        app.workspace.interactive.dev.edit_lines[l1]
            .trim_start()
            .starts_with("pub struct")
    );
    app.execute_mode_ui_action(act_sym).unwrap();
    let l2 = app.workspace.interactive.dev.cursor_line;
    assert_ne!(l2, l1);
    assert!(
        app.workspace.interactive.dev.edit_lines[l2]
            .trim_start()
            .starts_with("impl ")
    );

    // 3. Audio master FX cycling (Clean -> WarmDrive -> LowPass) + BSSESSION 1 round-trip & backwards compatibility
    app.select_studio(StudioId::Audio);
    let pcm_clean = app
        .workspace
        .interactive
        .audio
        .synthesize_step_stereo_pcm16(4, 22_050);
    let act_fx = hit_test_mode_ui(
        StudioId::Audio,
        AUDIO_FX_BTN.x + 8,
        AUDIO_FX_BTN.y + 6,
        false,
    )
    .expect("hit AUDIO_FX_BTN");
    app.execute_mode_ui_action(act_fx).unwrap();
    assert_eq!(
        app.workspace.interactive.audio.master_fx,
        AudioMasterFx::WarmDrive
    );
    let pcm_warm = app
        .workspace
        .interactive
        .audio
        .synthesize_step_stereo_pcm16(4, 22_050);
    assert_ne!(pcm_warm, pcm_clean);

    app.execute_mode_ui_action(act_fx).unwrap();
    assert_eq!(
        app.workspace.interactive.audio.master_fx,
        AudioMasterFx::LowPass
    );
    let pcm_lpf = app
        .workspace
        .interactive
        .audio
        .synthesize_step_stereo_pcm16(4, 22_050);
    assert_ne!(pcm_lpf, pcm_clean);
    assert_ne!(pcm_lpf, pcm_warm);

    let sess_txt = app.capture_session().to_text();
    let parsed_sess = StudioSessionData::from_text(&sess_txt).unwrap();
    assert_eq!(parsed_sess.audio_fx, AudioMasterFx::LowPass);
    assert!((parsed_sess.nodegraph_solid - s1).abs() < 1e-4);

    let mut restored = DesktopStudioApp::new();
    restored.apply_session(&parsed_sess).unwrap();
    assert_eq!(
        restored.workspace.interactive.audio.master_fx,
        AudioMasterFx::LowPass
    );
    assert!((restored.proc_graph.solid_luma() - s1).abs() < 1e-4);

    // Backwards-compatibility: Wave H session without audio_fx / nodegraph_solid parses with defaults.
    let legacy_sess =
        StudioSessionData::from_text("BSSESSION 1\nstudio=0\nbiome=forest\n").unwrap();
    assert_eq!(legacy_sess.audio_fx, AudioMasterFx::Clean);
    assert!((legacy_sess.nodegraph_solid - 0.72).abs() < 1e-6);

    // 4. Portable game package export, checksum verification, negative controls, & isolated smoke boot
    ensure_broadsword_game_exe();
    let pkg_dir = resolve_scratch_file("wave_i_game_pkg");
    let _ = std::fs::remove_dir_all(&pkg_dir);
    let pkg_summary = export_portable_game_package(&pkg_dir, None).unwrap();
    assert!(pkg_summary.contains("game_pkg_ok"));
    let file_count = verify_portable_game_package(&pkg_dir).unwrap();
    assert!(
        file_count >= 6,
        "expected >= 6 packaged files, got {file_count}"
    );

    let level_path = pkg_dir.join("assets").join("level.bslevel");
    let manifest_path = pkg_dir.join("PACKAGE_MANIFEST.txt");
    let orig_level = std::fs::read(&level_path).unwrap();
    let orig_manifest = std::fs::read(&manifest_path).unwrap();

    // Tamper 1 byte in packaged level -> checksum verification must fail closed.
    let mut bad_level = orig_level.clone();
    bad_level[0] ^= 0xFF;
    std::fs::write(&level_path, &bad_level).unwrap();
    assert!(verify_portable_game_package(&pkg_dir).is_err());
    std::fs::write(&level_path, &orig_level).unwrap();

    // Path traversal inside manifest -> verification must fail closed.
    std::fs::write(
        &manifest_path,
        b"BSGAMEPKG 1\n../escape.txt|1|0000000000000000\n",
    )
    .unwrap();
    assert!(verify_portable_game_package(&pkg_dir).is_err());
    std::fs::write(&manifest_path, &orig_manifest).unwrap();

    let report = run_smoke_session_with_options(
        Some(&pkg_dir.join("assets").join("level.bslevel")),
        Some(&pkg_dir.join("assets").join("hero_character.glb")),
        Some(&pkg_dir.join("assets").join("session.bssession")),
        true,
        4,
        false,
    )
    .unwrap();
    assert_eq!(report.frames, 4);
    assert_eq!(report.core_copies, 0);
    assert_ne!(app.step_and_render().unwrap(), 0);

    let _ = std::fs::remove_dir_all(&pkg_dir);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn wave_j_script_parity_quicksave_hotkeys_authored_course_and_latency_analyzer() {
    use desktop_studio::modes_ui::{
        GEO_PKG_GAME_BTN, ModeUiAction, hit_test_mode_ui, resolve_scratch_file,
    };
    use desktop_studio::studio_shell::{AudioMasterFx, StudioId};
    use desktop_studio::{
        LatencyCsvLogger, analyze_latency_csv_path, analyze_latency_csv_text,
        run_studio_script_file, verify_portable_game_package,
    };
    use live_link::level::{LevelBiome, LevelEntityKind, PlayableLevel};
    use std::collections::BTreeMap;

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. End-to-end .bs script parity (set_audio_fx, set_biome, set_nodegraph, save_session, package_game, query)
    ensure_broadsword_game_exe();
    let sess_path = resolve_scratch_file("wave_j_script.bssession");
    let pkg_dir = resolve_scratch_file("wave_j_script_pkg");
    let script_path = resolve_scratch_file("wave_j_recipe.bs");
    let _ = std::fs::remove_file(&sess_path);
    let _ = std::fs::remove_dir_all(&pkg_dir);

    let script = format!(
        "# Wave J end-to-end pipeline recipe\n\
         run_studio audio\n\
         set_audio_fx warm\n\
         set_biome volcanic\n\
         set_nodegraph 0.65 0.40\n\
         save_session {}\n\
         package_game {}\n\
         query biome\n\
         query audio_fx\n\
         query nodegraph\n\
         query core_copies\n",
        sess_path.display(),
        pkg_dir.display()
    );
    let out = app.run_script_text(&script).expect("run Wave J script");
    assert_eq!(out.executed_commands, 10);
    let qmap: BTreeMap<_, _> = out.queries.into_iter().collect();
    assert_eq!(qmap["biome"], "volcanic");
    assert_eq!(qmap["audio_fx"], "warm");
    assert!(
        qmap["nodegraph"].contains("blend=0.65;solid=0.40"),
        "unexpected nodegraph query: {}",
        qmap["nodegraph"]
    );
    assert_eq!(qmap["core_copies"], "0");

    // Also exercise standalone CLI file runner
    std::fs::write(
        &script_path,
        "run_studio geo\nset_biome forest\nset_audio_fx lowpass\nquery biome\nquery audio_fx\n",
    )
    .unwrap();
    let cli_summary = run_studio_script_file(&script_path).unwrap();
    let _ = std::fs::remove_file(&script_path);
    assert!(cli_summary.contains("biome=forest"));
    assert!(cli_summary.contains("audio_fx=lowpass"));

    // Verify scripted BSSESSION 1 reload + packaged 8-entity authored playable course
    let mut reloaded = DesktopStudioApp::new();
    let loaded_sess = reloaded.load_session_from_path(&sess_path).unwrap();
    let _ = std::fs::remove_file(&sess_path);
    assert_eq!(loaded_sess.biome, LevelBiome::Volcanic);
    assert_eq!(loaded_sess.audio_fx, AudioMasterFx::WarmDrive);
    assert!((loaded_sess.nodegraph_blend - 0.65).abs() < 1e-4);
    assert!((loaded_sess.nodegraph_solid - 0.40).abs() < 1e-4);

    assert!(verify_portable_game_package(&pkg_dir).unwrap() >= 6);
    let pkg_level =
        PlayableLevel::load_from_path(&pkg_dir.join("assets").join("level.bslevel")).unwrap();
    assert_eq!(pkg_level.entities.len(), 8);
    assert_eq!(
        pkg_level
            .entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::Crystal)
            .count(),
        4
    );
    assert_eq!(
        pkg_level
            .entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::PatrolDrone)
            .count(),
        2
    );
    let _ = std::fs::remove_dir_all(&pkg_dir);

    // 2. In-window F6/F7 quicksave/reload & GEO_PKG_GAME_BTN UI button
    let quicksave_path = resolve_scratch_file("studio_quicksave.bssession");
    let _ = std::fs::remove_file(&quicksave_path);
    assert!(app.handle_event(HostEvent::QuickSaveSession).unwrap());
    assert!(quicksave_path.is_file());
    app.cycle_biome();
    app.workspace.interactive.audio.master_fx = AudioMasterFx::Clean;
    assert_ne!(app.active_biome, LevelBiome::Volcanic);
    assert!(app.handle_event(HostEvent::QuickLoadSession).unwrap());
    assert_eq!(app.active_biome, LevelBiome::Volcanic);
    assert_eq!(
        app.workspace.interactive.audio.master_fx,
        AudioMasterFx::WarmDrive
    );
    let _ = std::fs::remove_file(&quicksave_path);

    let pkg_act = hit_test_mode_ui(
        StudioId::Geo,
        GEO_PKG_GAME_BTN.x + 12,
        GEO_PKG_GAME_BTN.y + 8,
        false,
    )
    .expect("hit GEO_PKG_GAME_BTN");
    assert_eq!(pkg_act, ModeUiAction::GeoPackageGame);
    app.select_studio(StudioId::Geo);
    app.execute_mode_ui_action(pkg_act).unwrap();
    let studio_pkg_dir = resolve_scratch_file("studio_game_pkg");
    assert!(verify_portable_game_package(&studio_pkg_dir).unwrap() >= 6);
    let _ = std::fs::remove_dir_all(&studio_pkg_dir);

    // 3. Hardware latency CSV analyzer + negative controls
    let lat_csv = resolve_scratch_file("wave_j_latency_pass.csv");
    {
        let mut logger = LatencyCsvLogger::create(&lat_csv).unwrap();
        for (idx, (ms, pres, active)) in [
            (1.200_f32, 0.25_f32, false),
            (2.500, 0.40, true),
            (4.000, 0.65, true),
            (6.800, 0.85, true),
            (9.500, 1.00, false),
        ]
        .into_iter()
        .enumerate()
        {
            logger
                .log_sample((idx + 1) as u64, ms, pres, active)
                .unwrap();
        }
    }
    let report = analyze_latency_csv_path(&lat_csv).unwrap();
    let _ = std::fs::remove_file(&lat_csv);
    assert_eq!(report.sample_count, 5);
    assert_eq!(report.pen_active_count, 3);
    assert!((report.p50_ms - 4.0).abs() < 1e-3);
    assert!((report.p99_ms - 9.5).abs() < 1e-3);
    assert!((report.max_ms - 9.5).abs() < 1e-3);
    assert!(report.within_budget_16ms);
    assert!(report.summary_line().contains("budget_16ms=true"));

    // Over-budget, malformed header, and negative latency negative controls
    let over_budget = analyze_latency_csv_text(
        "version,sample_idx,latency_ms,pen_pressure,pen_active\n1,1,22.500,0.800,1\n",
    )
    .unwrap();
    assert!(!over_budget.within_budget_16ms);
    assert!(analyze_latency_csv_text("bad_header\n1,1,2.0,0.5,1\n").is_err());
    assert!(
        analyze_latency_csv_text(
            "version,sample_idx,latency_ms,pen_pressure,pen_active\n1,1,-0.5,0.5,1\n"
        )
        .is_err()
    );
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn editor_shell_dock_layout_has_zero_overlap_and_exact_bounds() {
    use desktop_studio::ui_compositor::StudioDockLayout;
    use desktop_studio::viewport::{VIEWPORT_HEIGHT, VIEWPORT_WIDTH};

    let layout = StudioDockLayout::compute(VIEWPORT_WIDTH as i32, VIEWPORT_HEIGHT as i32);
    assert!(
        layout.has_zero_overlap(),
        "editor-shell DockTree must produce non-overlapping positive panels"
    );
    assert_eq!(layout.top_bar.x, 0);
    assert_eq!(layout.top_bar.y, 0);
    assert_eq!(layout.top_bar.w, VIEWPORT_WIDTH as i32);
    assert_eq!(layout.inspector.x, 0);
    assert_eq!(layout.viewport.x, layout.inspector.x + layout.inspector.w);
    assert_eq!(
        layout.viewport.w + layout.inspector.w,
        VIEWPORT_WIDTH as i32
    );
    assert_eq!(
        layout.top_bar.h + layout.viewport.h + layout.bottom_legend.h,
        VIEWPORT_HEIGHT as i32
    );
}

#[test]
fn text_and_vector2d_ui_compositor_renders_deterministic_chrome_and_telemetry() {
    use desktop_studio::viewport::{StudioFramebuffer, VIEWPORT_HEIGHT, VIEWPORT_WIDTH};

    let mut app_a = DesktopStudioApp::new();
    let hash_a = app_a.step_and_render().expect("first render succeeds");
    let ui_ms = app_a.last_ui_composite_ms();
    assert!(ui_ms > 0.0 && ui_ms.is_finite(), "ui_composite_ms={ui_ms}");

    let mut app_b = DesktopStudioApp::new();
    let hash_b = app_b.step_and_render().expect("second render succeeds");
    assert_eq!(
        hash_a, hash_b,
        "UI + viewport composition must be deterministic"
    );

    // Verify top bar & legend chrome regions contain rendered non-background glyph/vector pixels.
    let fb = app_a.framebuffer();
    assert_eq!(fb.width(), VIEWPORT_WIDTH);
    assert_eq!(fb.height(), VIEWPORT_HEIGHT);
    let top_distinct: std::collections::BTreeSet<u32> =
        fb.pixels()[..VIEWPORT_WIDTH * 48].iter().copied().collect();
    assert!(
        top_distinct.len() >= 12,
        "expected rich text + vector2d chrome colors in top bar, got {}",
        top_distinct.len()
    );

    let mut direct_fb = StudioFramebuffer::new(320, 120);
    direct_fb.fill_rounded_rect(8, 8, 120, 32, 6, 0xFF1E293B);
    direct_fb.stroke_rounded_rect(8, 8, 120, 32, 6, 0xFF38BDF8);
    direct_fb.draw_text(18, 16, 1, "STUDIO", 0xFFF8FAFC);
    assert!(direct_fb.measure_text_w("STUDIO", 1) >= 24);
    assert!(
        direct_fb
            .pixels()
            .iter()
            .any(|&p| p == 0xFFF8FAFC || p != 0)
    );
}

#[cfg(windows)]
#[test]
fn win32_window_records_explicit_presenter_mode_and_supports_gdi_fallback() {
    use desktop_studio::viewport::{VIEWPORT_HEIGHT, VIEWPORT_WIDTH};
    use desktop_studio::win32_host::{Placement, PresenterMode, Win32Window};

    let mut offscreen = Win32Window::open(
        "Broadsword Studio Test OffScreen",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )
    .expect("offscreen Win32Window opens");
    let mode_str = offscreen.presenter_mode().as_str();
    assert!(
        mode_str == "wgpu-surface" || mode_str == "gdi-fallback",
        "unexpected presenter_mode: {mode_str}"
    );
    let mut app = DesktopStudioApp::new();
    let _ = app.step_and_render().expect("render succeeds");
    offscreen
        .present(app.framebuffer())
        .expect("offscreen present succeeds");

    // Minimized windows explicitly use GDI fallback without swapchain churn.
    let mut minimized = Win32Window::open(
        "Broadsword Studio Test Minimised",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Minimised,
    )
    .expect("minimised Win32Window opens");
    assert_eq!(minimized.presenter_mode(), PresenterMode::GdiFallback);
    assert_eq!(minimized.presenter_mode().as_str(), "gdi-fallback");
    minimized
        .present(app.framebuffer())
        .expect("minimised present is clean no-op");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_window_records_explicit_headless_presenter_mode_and_rejects_desktop_offscreen() {
    use desktop_studio::viewport::{StudioFramebuffer, VIEWPORT_HEIGHT, VIEWPORT_WIDTH};
    use desktop_studio::win32_host::{Placement, PresenterMode, Win32Window};
    use window_input::desktop::{DesktopPlacement, DesktopWindow, DesktopWindowOptions};

    // PLAN.md D3(a): DesktopWindow::open(OffScreen) returns Err on Linux.
    let desktop_err = match DesktopWindow::open(
        "Broadsword Studio Test OffScreen",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        DesktopPlacement::OffScreen,
        DesktopWindowOptions::default(),
    ) {
        Ok(_) => panic!("DesktopWindow::open(OffScreen) must return Err on Linux"),
        Err(err) => err,
    };
    assert!(
        desktop_err.contains("OffScreen is unsupported on Linux; use a headless host"),
        "unexpected Linux DesktopWindow OffScreen error: {desktop_err}"
    );

    // Explicit Headless placement records headless-gpu when a Vulkan adapter is available
    // (or headless-cpu otherwise) and presents cleanly.
    let gpu_available = gpu::shared_context().is_ok();
    let expected_mode = if gpu_available {
        PresenterMode::HeadlessGpu
    } else {
        PresenterMode::HeadlessCpu
    };
    let mut headless = Win32Window::open(
        "Broadsword Studio Test Headless",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Headless,
    )
    .expect("headless Win32Window opens on Linux");
    assert_eq!(headless.backend_name(), "headless");
    assert_eq!(headless.presenter_mode(), expected_mode);
    assert_eq!(headless.presenter_mode().as_str(), expected_mode.as_str());
    if gpu_available {
        let adapter = headless
            .presenter_adapter_name()
            .expect("headless-gpu must report adapter name");
        assert!(!adapter.is_empty(), "adapter name must be non-empty");
    } else {
        assert_eq!(headless.presenter_adapter_name(), None);
    }
    assert_eq!(headless.hwnd(), 0);
    assert!(headless.is_open());
    assert!(headless.pump().is_empty());
    // Headless has no SDL window (`inner` is None); real SDL3 text-input state
    // transitions are verified under `window-input` with SDL's dummy driver.
    headless.set_text_capture(true);
    headless.set_text_capture(false);

    let mut app = DesktopStudioApp::new();
    let _ = app.step_and_render().expect("render succeeds");
    headless
        .present(app.framebuffer())
        .expect("headless present succeeds");
    assert_eq!(headless.presenter_mode(), expected_mode);
    if gpu_available {
        let readback = headless
            .read_back_presented_rgba8()
            .expect("headless-gpu readback succeeds");
        let pixels = app.framebuffer().pixels();
        assert_eq!(readback.len(), pixels.len() * 4);
        for (i, (got, &px)) in readback
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels.iter())
            .enumerate()
        {
            let expected = [
                ((px >> 16) & 0xFF) as u8,
                ((px >> 8) & 0xFF) as u8,
                (px & 0xFF) as u8,
                255_u8,
            ];
            assert_eq!(
                *got, expected,
                "headless-gpu pixel mismatch at pixel {i}: got {got:?}, expected {expected:?}"
            );
        }
    }

    // Negative controls: mismatched framebuffer size and zero window size fail closed.
    let wrong_fb = StudioFramebuffer::new(320, 120);
    assert!(headless.present(&wrong_fb).is_err());
    assert!(Win32Window::open("Invalid Size", 0, VIEWPORT_HEIGHT, Placement::Headless).is_err());

    // PLAN.md D3(a): Studio's Placement::OffScreen maps to Headless on Linux.
    let mut offscreen = Win32Window::open(
        "Broadsword Studio Test OffScreen",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )
    .expect("OffScreen maps to Headless in Win32Window on Linux");
    assert_eq!(offscreen.backend_name(), "headless");
    assert_eq!(offscreen.presenter_mode(), expected_mode);
    assert_eq!(offscreen.presenter_mode().as_str(), expected_mode.as_str());
    offscreen
        .present(app.framebuffer())
        .expect("mapped headless present succeeds");
}

#[test]
fn window_input_pen_and_latency_recorder_integrate_end_to_end() {
    use window_input::events::{EventKind, InputEvent, WindowId, decode_log, encode_log};
    use window_input::latency::{Clock, LatencyRecorder, QpcClock};
    use window_input::pen::{decode_pen_pressure, decode_pen_tilt};

    assert_eq!(decode_pen_pressure(0), Ok(0.0));
    assert_eq!(decode_pen_pressure(1024), Ok(1.0));
    assert!((decode_pen_pressure(512).expect("valid") - 0.5).abs() < 1e-6);
    assert_eq!(decode_pen_tilt(90), Ok(90));
    assert_eq!(decode_pen_tilt(-90), Ok(-90));
    assert!(decode_pen_tilt(95).is_err());

    let clock = QpcClock::new();
    let t0 = clock.now_us();
    let mut rec = LatencyRecorder::new();
    rec.record(t0, t0 + 1200);
    rec.record(t0, t0 + 3400);
    let summary = rec.summary().expect("latency summary exists");
    assert_eq!(summary.count, 2);
    assert!(summary.p99_us >= summary.p50_us);

    let mut app = DesktopStudioApp::new();
    let pressure = decode_pen_pressure(768).expect("valid pressure");
    let tilt_x = decode_pen_tilt(15).expect("valid tilt") as i32;
    let tilt_y = decode_pen_tilt(-10).expect("valid tilt") as i32;
    assert!(
        app.handle_event(HostEvent::PenPressure {
            pressure,
            tilt_x,
            tilt_y,
            is_pen: true,
        })
        .expect("pen sample handled")
    );
    assert!((app.pen_pressure - 0.75).abs() < 1e-6);
    assert!(app.pen_active);

    let log = [InputEvent {
        window: WindowId(1),
        t0_us: 10,
        t1_us: 25,
        kind: EventKind::Pen {
            x: 640,
            y: 360,
            pressure,
            tilt_x: tilt_x as i16,
            tilt_y: tilt_y as i16,
            rotation: 0,
        },
    }];
    let encoded = encode_log(&log);
    let decoded = decode_log(&encoded).expect("log round-trips");
    assert_eq!(decoded.len(), 1);
}

#[cfg(windows)]
#[test]
fn desktop_studio_smoke_reports_metrics_and_rss() {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let report = run_smoke_session(18, false).expect("18-frame smoke succeeds");
    assert!(
        report.presenter_mode == "wgpu-surface" || report.presenter_mode == "gdi-fallback",
        "unexpected presenter_mode: {}",
        report.presenter_mode
    );
    assert!(report.ui_composite_us > 0);
    assert!(report.frame_p50_us > 0);
    assert!(report.frame_p95_us >= report.frame_p50_us);
    assert!(report.frame_p99_us >= report.frame_p95_us);

    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and `counters` is initialized with `cb`.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    assert_ne!(ok, 0, "K32GetProcessMemoryInfo succeeds");
    let rss_mib = counters.working_set_size as f64 / (1024.0 * 1024.0);
    let peak_rss_mib = counters.peak_working_set_size as f64 / (1024.0 * 1024.0);
    println!(
        "PHASEC_METRICS presenter_mode={} presenter_adapter=\"{}\" gpu_active={} ui_composite_ms={:.3} frame_p50_ms={:.3} frame_p95_ms={:.3} frame_p99_ms={:.3} rss_mib={:.2} peak_rss_mib={:.2}",
        report.presenter_mode,
        report.presenter_adapter,
        report.gpu_active,
        report.ui_composite_us as f64 / 1000.0,
        report.frame_p50_us as f64 / 1000.0,
        report.frame_p95_us as f64 / 1000.0,
        report.frame_p99_us as f64 / 1000.0,
        rss_mib,
        peak_rss_mib
    );
}

#[test]
fn package_game_exports_authored_scene_and_cli_inputs_without_demo_fallback() {
    use desktop_studio::modes_ui::resolve_scratch_file;
    use desktop_studio::studio_shell::{AudioMasterFx, StudioId};
    use desktop_studio::{
        DesktopStudioApp, GAME_EXE_PACKAGE_NAME, JsonValue, LAUNCHER_SCRIPT_NAME, STUDIO_EXE_NAME,
        StudioSessionData, parse_json, run_smoke_session_with_options,
        verify_portable_game_package,
    };
    use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};
    use live_link::{export_glb_bytes, import_glb_mesh_bytes};

    ensure_broadsword_game_exe();

    // 1. Author a non-demo scene in an active DesktopStudioApp (3 custom entities, 1 sculpt stamp,
    //    Volcanic biome, LowPass audio FX, custom paint dab, non-default nodegraph params).
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.select_studio(StudioId::Audio);
    app.run_script_text("set_biome volcanic").unwrap();
    app.workspace.interactive.audio.master_fx = AudioMasterFx::LowPass;
    app.workspace.interactive.audio.bpm = 138.0;
    app.proc_graph.set_blend_factor(0.35).unwrap();
    app.proc_graph.set_solid_luma(0.55).unwrap();
    app.workspace.interactive.paint.begin_stroke();
    app.workspace.interactive.paint.paint_dab(0.25, 0.75);

    app.sculpt_stamps.push(SculptStamp {
        center: [2.5, 0.0, -3.5],
        radius: 6.0,
        delta_y: 3.25,
    });
    app.placed_entities = vec![
        LevelEntity {
            id: 41,
            name: "authored_spawn_pad".to_string(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [-4.0, 1.5, 2.0],
            yaw: 0.75,
            speed: 0.0,
        },
        LevelEntity {
            id: 42,
            name: "authored_beacon_crystal".to_string(),
            kind: LevelEntityKind::Crystal,
            pos: [6.0, 2.0, -5.0],
            yaw: 0.0,
            speed: 0.0,
        },
        LevelEntity {
            id: 43,
            name: "authored_sentinel_prop".to_string(),
            kind: LevelEntityKind::Prop,
            pos: [1.0, 1.0, 8.0],
            yaw: 1.57,
            speed: 0.0,
        },
    ];

    let active_pkg_dir = resolve_scratch_file("authored_active_pkg");
    let _ = std::fs::remove_dir_all(&active_pkg_dir);
    let summary = app
        .export_portable_game_package(&active_pkg_dir, None)
        .unwrap();
    assert!(summary.contains("authored=true"), "summary={summary}");
    assert!(verify_portable_game_package(&active_pkg_dir).unwrap() >= 5);

    // Verify export_manifest.json flags and exact 3 authored entities (NOT the 8-entity demo)
    let manifest_json =
        parse_json(&std::fs::read_to_string(active_pkg_dir.join("export_manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest_json
            .get("schema_version")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        manifest_json
            .get("is_authored_scene")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        manifest_json
            .get("is_demo_fallback")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let scene_obj = manifest_json.get("scene").unwrap();
    assert_eq!(
        scene_obj.get("entity_count").and_then(JsonValue::as_u64),
        Some(3)
    );
    assert_eq!(
        scene_obj
            .get("sculpt_stamp_count")
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_eq!(
        scene_obj.get("biome").and_then(JsonValue::as_str),
        Some("volcanic")
    );

    // Reload packaged files into an independent DesktopStudioApp and assert exact parity
    let mut reloaded = DesktopStudioApp::new();
    let loaded_sess = reloaded
        .load_session_from_path(&active_pkg_dir.join("assets").join("session.bssession"))
        .unwrap();
    let loaded_lvl = reloaded
        .load_level_from_path(&active_pkg_dir.join("assets").join("level.bslevel"))
        .unwrap();
    assert_eq!(loaded_lvl.entities.len(), 3);
    assert_eq!(loaded_lvl.entities[0].name, "authored_spawn_pad");
    assert_eq!(loaded_lvl.entities[1].name, "authored_beacon_crystal");
    assert_eq!(loaded_lvl.entities[2].name, "authored_sentinel_prop");
    assert_eq!(loaded_lvl.sculpt_stamps.len(), 1);
    assert!((loaded_lvl.sculpt_stamps[0].delta_y - 3.25).abs() < 1e-4);
    assert_eq!(loaded_lvl.biome, LevelBiome::Volcanic);
    assert_eq!(loaded_sess.audio_fx, AudioMasterFx::LowPass);
    assert!((loaded_sess.audio_bpm - 138.0).abs() < 1e-4);
    assert!((loaded_sess.nodegraph_blend - 0.35).abs() < 1e-4);
    assert!((loaded_sess.nodegraph_solid - 0.55).abs() < 1e-4);
    assert_eq!(reloaded.active_studio, StudioId::Audio);

    // 2. Test CLI `--level` + `--glb` + `--session` + `--package-game` via the compiled binary
    let cli_inputs_dir = resolve_scratch_file("authored_cli_inputs");
    let cli_pkg_dir = resolve_scratch_file("authored_cli_pkg");
    let _ = std::fs::remove_dir_all(&cli_inputs_dir);
    let _ = std::fs::remove_dir_all(&cli_pkg_dir);
    std::fs::create_dir_all(&cli_inputs_dir).unwrap();

    let mut custom_level = PlayableLevel::new("cliffside_custom_level");
    custom_level.biome = LevelBiome::Forest;
    custom_level.entities = vec![
        LevelEntity {
            id: 7,
            name: "cli_spawn".to_string(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [0.0, 2.0, 0.0],
            yaw: 0.25,
            speed: 0.0,
        },
        LevelEntity {
            id: 8,
            name: "cli_drone".to_string(),
            kind: LevelEntityKind::PatrolDrone,
            pos: [5.0, 2.0, 5.0],
            yaw: 1.0,
            speed: 7.25,
        },
    ];
    let in_level_path = cli_inputs_dir.join("custom.bslevel");
    custom_level.save_to_path(&in_level_path).unwrap();

    // Distinct custom GLB pyramid (4 verts, 4 tris) so we verify it is NOT overwritten by hero GLB
    let custom_glb_bytes = export_glb_bytes(
        "authored_pyramid_prop",
        &[
            [0.0, 1.5, 0.0],
            [-1.0, 0.0, -1.0],
            [1.0, 0.0, -1.0],
            [0.0, 0.0, 1.2],
        ],
        &[
            [0.0, 1.0, 0.0],
            [-0.5, 0.5, -0.5],
            [0.5, 0.5, -0.5],
            [0.0, 0.5, 0.6],
        ],
        &[[0.9, 0.2, 0.1]; 4],
        &[[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
    )
    .unwrap();
    let in_glb_path = cli_inputs_dir.join("custom.glb");
    std::fs::write(&in_glb_path, &custom_glb_bytes).unwrap();

    let mut custom_sess =
        StudioSessionData::from_text("BSSESSION 1\nstudio=0\nbiome=forest\n").unwrap();
    custom_sess.biome = LevelBiome::Forest;
    custom_sess.audio_fx = AudioMasterFx::WarmDrive;
    custom_sess.nodegraph_blend = 0.80;
    let in_sess_path = cli_inputs_dir.join("custom.bssession");
    custom_sess.save_to_path(&in_sess_path).unwrap();

    let exe = env!("CARGO_BIN_EXE_broadsword-studio");
    let out = std::process::Command::new(exe)
        .arg("--level")
        .arg(&in_level_path)
        .arg("--glb")
        .arg(&in_glb_path)
        .arg("--session")
        .arg(&in_sess_path)
        .arg("--package-game")
        .arg(&cli_pkg_dir)
        .output()
        .expect("spawn broadsword-studio --package-game");
    assert!(
        out.status.success(),
        "broadsword-studio --package-game failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let verified_files = verify_portable_game_package(&cli_pkg_dir).unwrap();
    assert!(
        verified_files >= 7,
        "expected >=7 files incl. exe, got {verified_files}"
    );

    let cli_manifest =
        parse_json(&std::fs::read_to_string(cli_pkg_dir.join("export_manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        cli_manifest
            .get("is_authored_scene")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        cli_manifest
            .get("is_demo_fallback")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let exe_obj = cli_manifest.get("executable").unwrap();
    assert_eq!(
        exe_obj.get("present").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        exe_obj.get("package_path").and_then(JsonValue::as_str),
        Some(GAME_EXE_PACKAGE_NAME)
    );
    let exe_sha = exe_obj.get("sha256").and_then(JsonValue::as_str).unwrap();
    assert_eq!(exe_sha.len(), 64);
    let packaged_exe = cli_pkg_dir.join(GAME_EXE_PACKAGE_NAME);
    assert!(packaged_exe.is_file());
    assert!(!cli_pkg_dir.join(STUDIO_EXE_NAME).exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe_mode = std::fs::metadata(&packaged_exe)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            exe_mode & 0o111,
            0,
            "packaged {} must keep execute permission (mode={exe_mode:#o})",
            GAME_EXE_PACKAGE_NAME
        );
        let launcher_mode = std::fs::metadata(cli_pkg_dir.join(LAUNCHER_SCRIPT_NAME))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            launcher_mode & 0o111,
            0,
            "packaged {} must have execute permission (mode={launcher_mode:#o})",
            LAUNCHER_SCRIPT_NAME
        );

        // Negative control: stripping execute bit must fail package verification closed.
        std::fs::set_permissions(&packaged_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(verify_portable_game_package(&cli_pkg_dir).is_err());
        std::fs::set_permissions(&packaged_exe, std::fs::Permissions::from_mode(exe_mode)).unwrap();
        assert!(verify_portable_game_package(&cli_pkg_dir).is_ok());
    }

    let pkg_glb_bytes =
        std::fs::read(cli_pkg_dir.join("assets").join("hero_character.glb")).unwrap();
    assert_eq!(pkg_glb_bytes, custom_glb_bytes);
    let expected_glb_sha = asset_db::sha256_hex(&custom_glb_bytes);
    let decoded_glb = import_glb_mesh_bytes(&pkg_glb_bytes).unwrap();
    assert_eq!(decoded_glb.name, "authored_pyramid_prop");
    assert_eq!(decoded_glb.indices.len(), 4);

    let pkg_lvl =
        PlayableLevel::load_from_path(&cli_pkg_dir.join("assets").join("level.bslevel")).unwrap();
    assert_eq!(pkg_lvl.name, "cliffside_custom_level");
    assert_eq!(pkg_lvl.entities.len(), 2);
    assert_eq!(pkg_lvl.entities[1].name, "cli_drone");

    // 3. Genuine standalone execution in an isolated temp dir where broadsword-studio does NOT exist.
    let isolated_dir =
        std::env::temp_dir().join(format!("bs-isolated-game-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&isolated_dir);
    std::fs::create_dir_all(isolated_dir.join("assets")).unwrap();
    for rel in [
        GAME_EXE_PACKAGE_NAME,
        "export_manifest.json",
        "PACKAGE_MANIFEST.txt",
        LAUNCHER_SCRIPT_NAME,
        "assets/level.bslevel",
        "assets/hero_character.glb",
        "assets/hero_albedo.png",
        "assets/soundtrack.wav",
        "assets/session.bssession",
    ] {
        std::fs::copy(cli_pkg_dir.join(rel), isolated_dir.join(rel)).unwrap();
    }
    assert!(!isolated_dir.join(STUDIO_EXE_NAME).exists());
    let isolated_exe = isolated_dir.join(GAME_EXE_PACKAGE_NAME);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&isolated_exe)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            mode & 0o111,
            0,
            "isolated {} must retain execute permission",
            GAME_EXE_PACKAGE_NAME
        );
    }

    let mut cmd = std::process::Command::new(&isolated_exe);
    cmd.current_dir(&isolated_dir)
        .arg("--manifest")
        .arg(isolated_dir.join("export_manifest.json"))
        .arg("--smoke-frames")
        .arg("8");
    for (k, _) in std::env::vars() {
        if k.starts_with("BROADSWORD_") || k.starts_with("CARGO_") {
            cmd.env_remove(&k);
        }
    }
    let game_out = cmd
        .output()
        .unwrap_or_else(|e| panic!("launch standalone {GAME_EXE_PACKAGE_NAME}: {e}"));
    let game_stdout = String::from_utf8_lossy(&game_out.stdout);
    let game_stderr = String::from_utf8_lossy(&game_out.stderr);
    assert!(
        game_out.status.success(),
        "standalone {GAME_EXE_PACKAGE_NAME} failed: stdout={game_stdout} stderr={game_stderr}"
    );
    assert!(
        game_stdout.contains("manifest_verified=true"),
        "stdout={game_stdout}"
    );
    assert!(
        game_stdout.contains("level=cliffside_custom_level"),
        "stdout={game_stdout}"
    );
    assert!(game_stdout.contains("entities=2"), "stdout={game_stdout}");
    assert!(
        game_stdout.contains("entity_names=[cli_spawn,cli_drone]"),
        "stdout={game_stdout}"
    );
    assert!(
        game_stdout.contains("glb_name=authored_pyramid_prop"),
        "stdout={game_stdout}"
    );
    assert!(
        game_stdout.contains(&format!("glb_sha256={expected_glb_sha}")),
        "stdout={game_stdout}"
    );
    assert!(
        !game_stdout.contains("dist_moved=0.00"),
        "expected nonzero motion: {game_stdout}"
    );

    // Negative control: tamper 1 byte of hero_character.glb -> standalone game MUST fail closed!
    let iso_glb_path = isolated_dir.join("assets").join("hero_character.glb");
    let mut tampered_glb = std::fs::read(&iso_glb_path).unwrap();
    tampered_glb[0] ^= 0xFF;
    std::fs::write(&iso_glb_path, &tampered_glb).unwrap();
    let tampered_out = std::process::Command::new(&isolated_exe)
        .current_dir(&isolated_dir)
        .arg("--manifest")
        .arg(isolated_dir.join("export_manifest.json"))
        .arg("--smoke-frames")
        .arg("8")
        .output()
        .unwrap_or_else(|e| panic!("launch tampered {GAME_EXE_PACKAGE_NAME}: {e}"));
    assert!(
        !tampered_out.status.success(),
        "tampered asset must cause {GAME_EXE_PACKAGE_NAME} to fail closed"
    );
    let _ = std::fs::remove_dir_all(&isolated_dir);

    // Negative control: missing broadsword-game executable override must fail closed.
    let bad_pkg_dir = resolve_scratch_file("bad_missing_exe_pkg");
    let _ = std::fs::remove_dir_all(&bad_pkg_dir);
    assert!(
        desktop_studio::export_portable_game_package(
            &bad_pkg_dir,
            Some(std::path::Path::new("nonexistent_broadsword_game_xyz.exe")),
        )
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&bad_pkg_dir);

    let smoke = run_smoke_session_with_options(
        Some(&cli_pkg_dir.join("assets").join("level.bslevel")),
        Some(&cli_pkg_dir.join("assets").join("hero_character.glb")),
        Some(&cli_pkg_dir.join("assets").join("session.bssession")),
        true,
        2,
        false,
    )
    .unwrap();
    assert_eq!(smoke.frames, 2);
    assert_eq!(smoke.core_copies, 0);

    let _ = std::fs::remove_dir_all(&active_pkg_dir);
    let _ = std::fs::remove_dir_all(&cli_inputs_dir);
    let _ = std::fs::remove_dir_all(&cli_pkg_dir);
}

#[test]
fn typed_units_negative_control_100mm_cad_to_fem_cantilever_and_rigid_body() {
    use brep_kernel::brep::Solid;
    use desktop_studio::CapabilityPipeline;
    use desktop_studio::capability_pipeline::{
        CadFemExportSpec, default_brep_config, execute_real_rigid_body_sim,
    };
    use desktop_studio::modes_ui::resolve_scratch_file;
    use live_link::{LengthUnit, LiveDocument, MaterialSpec, SpatialFrame, UpAxis};

    // 100 mm x 20 mm x 20 mm Z-up corner CAD box in brep-kernel
    let cfg = default_brep_config().unwrap();
    let dims_mm = [100.0_f64, 20.0_f64, 20.0_f64];
    let solid = Solid::box_mm(dims_mm[0], dims_mm[1], dims_mm[2], &cfg).unwrap();
    let mp = solid.mass_properties().unwrap();
    assert!((mp.volume_mm3 - 40_000.0).abs() < 1e-6);

    let mat = MaterialSpec::structural_steel();
    let mut doc = LiveDocument::new();
    let rec = doc
        .publish_cad_part_in_frame(
            "cantilever_100mm",
            dims_mm,
            SpatialFrame::cad_brep(),
            mat.clone(),
            solid.vertices().len(),
            solid.faces().len() * 2,
        )
        .unwrap();

    // Verify 100 mm -> 0.100 m conversion and rigid mass within 0.1% of rho * V
    assert!((rec.dimensions_m[0] - 0.100).abs() < 1e-12);
    assert!((rec.dimensions_m[1] - 0.020).abs() < 1e-12);
    assert!((rec.dimensions_m[2] - 0.020).abs() < 1e-12);
    let expected_vol_m3 = LengthUnit::Millimeters.convert_volume(LengthUnit::Meters, mp.volume_mm3);
    let expected_mass_kg = expected_vol_m3 * mat.density_kg_m3;
    let rel_mass_err = (rec.phys.mass_kg - expected_mass_kg).abs() / expected_mass_kg;
    assert!(
        rel_mass_err < 1e-3,
        "rigid mass error {rel_mass_err} >= 0.1%"
    );

    let body = doc.spawn_game_body("cantilever_100mm").unwrap();
    assert_eq!(body.unit, LengthUnit::Meters);
    assert_eq!(body.up_axis, UpAxis::YUp);
    let rb_out = execute_real_rigid_body_sim(&body, 1.0, 12, 1.0 / 60.0).unwrap();
    assert!((rb_out.mass_kg - expected_mass_kg).abs() / expected_mass_kg < 1e-3);
    assert!(rb_out.final_y_m < 1.0, "expected Y-up gravity drop");

    // End-to-end CapabilityPipeline CAD -> SpatialFrame -> FEM -> Export (50 N tip load = 0.05 kN)
    let pipe = CapabilityPipeline::new();
    let out_a = resolve_scratch_file("neg_ctrl_100mm_a");
    let _ = std::fs::remove_dir_all(&out_a);
    let mut doc_a = LiveDocument::new();
    let rep_a = pipe
        .run_cad_fem_export(
            &mut doc_a,
            &CadFemExportSpec {
                part_id: "cantilever_100mm".to_string(),
                dims_mm,
                material: mat.clone(),
                tip_load_kn: 0.05,
            },
            &out_a,
        )
        .unwrap();
    assert_eq!(rep_a.part_id, "cantilever_100mm");
    assert!((rep_a.mass_kg - expected_mass_kg).abs() / expected_mass_kg < 1e-3);
    assert!(
        doc_a
            .get_part("cantilever_100mm")
            .and_then(|p| p.fem.as_ref())
            .is_some()
    );
    assert!(doc_a.get_part("sim_cantilever").is_none());

    let l_m = 0.100_f64;
    let h_m = 0.020_f64;
    let b_m = 0.020_f64;
    let inertia_z = (b_m * h_m * h_m * h_m) / 12.0;
    let tip_force_n = f64::from(0.05_f32) * 1000.0;
    let analytical_tip_def =
        (tip_force_n * l_m.powi(3)) / (3.0 * mat.youngs_modulus_pa * inertia_z);
    let rel_def_err = (rep_a.beam_tip_deflection_m - analytical_tip_def).abs() / analytical_tip_def;
    assert!(
        rel_def_err < 0.005,
        "pipeline FEM tip deflection {:.6e} m vs analytical {:.6e} m (err={rel_def_err:.5})",
        rep_a.beam_tip_deflection_m,
        analytical_tip_def,
    );

    // Negative control: double Z-up height (20 mm -> 40 mm) => I_z increases 8x => deflection drops 8x.
    let out_b = resolve_scratch_file("neg_ctrl_100mm_b");
    let _ = std::fs::remove_dir_all(&out_b);
    let mut doc_b = LiveDocument::new();
    let rep_b = pipe
        .run_cad_fem_export(
            &mut doc_b,
            &CadFemExportSpec {
                part_id: "cantilever_100mm_tall".to_string(),
                dims_mm: [100.0, 20.0, 40.0],
                material: mat,
                tip_load_kn: 0.05,
            },
            &out_b,
        )
        .unwrap();
    let beam_ratio = rep_a.beam_tip_deflection_m / rep_b.beam_tip_deflection_m;
    let tet_ratio = rep_a.tet_max_deflection_m / rep_b.tet_max_deflection_m;
    assert!(
        (beam_ratio - 8.0).abs() / 8.0 < 0.005,
        "doubling cross-section height must reduce beam deflection 8x, got {beam_ratio:.4}x"
    );
    assert!(
        tet_ratio > 5.0,
        "doubling cross-section height must sharply reduce 3D tet deflection, got {tet_ratio:.4}x"
    );
    let _ = std::fs::remove_dir_all(&out_a);
    let _ = std::fs::remove_dir_all(&out_b);
}

#[test]
fn layer3_capability_pipeline_executes_real_domain_workflows_and_agent_ops() {
    use agent_api::{
        AgentOperation, AgentRequest, AgentSession, ControlledComparisonSpec, FidelityMode,
        LightKind, PolicyBudget, ResponsePayload, ResponseStatus,
    };
    use desktop_studio::CapabilityPipeline;
    use desktop_studio::capability_pipeline::{CadFemExportSpec, ScenePhysicsRenderSpec};
    use desktop_studio::modes_ui::resolve_scratch_file;
    use live_link::{LiveDocument, MaterialSpec};
    use std::collections::BTreeMap;

    let pipe = CapabilityPipeline::new();
    assert!(!pipe.parameter_schemas().is_empty());

    // 1. Multi-stage CAD -> FEM -> Export workflow (240x140x80 mm Al-6061 bracket)
    let cad_fem_dir = resolve_scratch_file("cap_pipe_cad_fem");
    let _ = std::fs::remove_dir_all(&cad_fem_dir);
    let mut doc = LiveDocument::new();
    let al = MaterialSpec::aluminum_6061();
    let cad_fem = pipe
        .run_cad_fem_export(
            &mut doc,
            &CadFemExportSpec {
                part_id: "bracket_mm".to_string(),
                dims_mm: [240.0, 140.0, 80.0],
                material: al.clone(),
                tip_load_kn: 8.0,
            },
            &cad_fem_dir,
        )
        .unwrap();
    assert_eq!(cad_fem.part_id, "bracket_mm");
    assert!(cad_fem.step_bytes > 200);
    assert!(cad_fem.max_deflection_m > 0.0);
    let inertia_z = (0.140_f64 * 0.080_f64.powi(3)) / 12.0;
    let analytical = (8000.0_f64 * 0.240_f64.powi(3)) / (3.0 * al.youngs_modulus_pa * inertia_z);
    let rel_err = (cad_fem.beam_tip_deflection_m - analytical).abs() / analytical;
    assert!(
        rel_err < 0.005,
        "Al-6061 bracket beam deflection rel_err={rel_err:.5}"
    );
    assert!(
        doc.get_part("bracket_mm")
            .and_then(|p| p.fem.as_ref())
            .is_some()
    );
    assert!(cad_fem_dir.join("bracket_mm.step").is_file());
    assert!(cad_fem_dir.join("fem_solution.json").is_file());
    let _ = std::fs::remove_dir_all(&cad_fem_dir);

    // 2. Multi-stage Scene -> RigidBody -> PathTrace -> Denoise -> PNG Export workflow
    let pt_dir = resolve_scratch_file("cap_pipe_pt");
    let _ = std::fs::remove_dir_all(&pt_dir);
    let pt_res = pipe
        .run_scene_physics_pathtrace_export(
            &mut doc,
            &ScenePhysicsRenderSpec {
                part_id: "drop_cube".to_string(),
                dims_mm: [300.0, 300.0, 300.0],
                material: MaterialSpec::structural_steel(),
                drop_height_m: 1.5,
                physics_steps: 10,
                dt_s: 1.0 / 60.0,
                width: 32,
                height: 24,
                spp: 2,
                seed: 7,
                denoise: true,
            },
            &pt_dir,
        )
        .unwrap();
    assert!(pt_res.physics.final_y_m < 1.5);
    assert_eq!(&pt_res.png_bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    assert!(pt_dir.join("render.png").is_file());
    let _ = std::fs::remove_dir_all(&pt_dir);

    // 3. Real AgentRequest execution via CapabilityPipeline (path-tracer + mediaio::upscale/denoise/visual_eval)
    let mut sess = AgentSession::new(PolicyBudget::default());
    for (id, op) in [
        (
            "s1",
            AgentOperation::ConfigureScene {
                entity_id: "hero_cube".into(),
                role: "hero".into(),
                position: [0.0, 0.5, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation_deg: [0.0, 0.0, 0.0],
                visible: true,
            },
        ),
        (
            "m1",
            AgentOperation::ConfigureMaterial {
                entity_id: "hero_cube".into(),
                material_name: "Copper".into(),
                base_color: [0.90, 0.45, 0.25, 1.0],
                roughness: 0.25,
                metallic: 0.85,
                albedo_texture_uri: None,
            },
        ),
        (
            "l1",
            AgentOperation::ConfigureLighting {
                light_id: "sun".into(),
                light_type: LightKind::Directional,
                direction_or_pos: [-0.4, -0.8, -0.3],
                color_rgb: [1.0, 0.96, 0.90],
                intensity: 1.4,
                environment_hdri_uri: None,
            },
        ),
    ] {
        let r = pipe.execute_agent_request(&mut sess, AgentRequest::new(id, op));
        assert_eq!(r.status, ResponseStatus::Ok);
    }

    let r_ref = pipe.execute_agent_request(
        &mut sess,
        AgentRequest::new(
            "r-ref",
            AgentOperation::InvokeRender {
                output_uri: "renders/pt_ref.hdr".into(),
                width: 24,
                height: 24,
                samples_per_pixel: 8,
                aovs: vec!["albedo".into(), "normal".into()],
                seed: 11,
            },
        ),
    );
    assert_eq!(r_ref.status, ResponseStatus::Ok);

    let r_cand = pipe.execute_agent_request(
        &mut sess,
        AgentRequest::new(
            "r-cand",
            AgentOperation::InvokeRender {
                output_uri: "renders/pt_cand.hdr".into(),
                width: 24,
                height: 24,
                samples_per_pixel: 1,
                aovs: vec!["albedo".into(), "normal".into()],
                seed: 11,
            },
        ),
    );
    assert_eq!(r_cand.status, ResponseStatus::Ok);

    let r_enh = pipe.execute_agent_request(
        &mut sess,
        AgentRequest::new(
            "enh",
            AgentOperation::InvokeEnhancement {
                input_uri: "renders/pt_cand.hdr".into(),
                output_uri: "renders/pt_cand_2x.hdr".into(),
                scale_factor: 2,
                fidelity_mode: FidelityMode::FaithfulReconstruction,
                algorithm: "lanczos3".into(),
                denoise: true,
            },
        ),
    );
    assert_eq!(r_enh.status, ResponseStatus::Ok);

    let mut thresholds = BTreeMap::new();
    thresholds.insert("psnr_db".into(), 15.0);
    thresholds.insert("ciede2000".into(), 20.0);
    let r_cmp = pipe.execute_agent_request(
        &mut sess,
        AgentRequest::new(
            "cmp",
            AgentOperation::RunControlledComparison {
                spec: ControlledComparisonSpec {
                    comparison_id: "l3-cmp".into(),
                    reference_uri: "renders/pt_ref.hdr".into(),
                    candidate_uris: vec!["renders/pt_ref.hdr".into(), "renders/pt_cand.hdr".into()],
                    metrics: vec![
                        "rmse".into(),
                        "psnr_db".into(),
                        "ssim".into(),
                        "edge_similarity".into(),
                        "ciede2000".into(),
                        "silhouette_iou".into(),
                    ],
                    locked_seed: 11,
                    locked_camera_id: None,
                    roi_crop: Some([4, 4, 16, 16]),
                    fidelity_mode: FidelityMode::FaithfulReconstruction,
                    pass_thresholds: thresholds,
                },
            },
        ),
    );
    assert_eq!(r_cmp.status, ResponseStatus::Ok);
    match r_cmp.payload.unwrap() {
        ResponsePayload::ComparisonCompleted(rep) => {
            assert!((rep.candidates[0].metrics["ciede2000"] - 0.0).abs() < 1e-9);
            assert!(rep.candidates[1].metrics["rmse"] > 0.0);
        }
        other => panic!("unexpected payload: {other:?}"),
    }
}

#[test]
fn export_deliverables_bundle_exercises_real_cad_cam_eda_gis_and_audio_dsp_engines() {
    use brep_kernel::occt_native::OcctShape;
    use brep_kernel::step::import_step_solid;
    use cam::parse_gcode_rs274;
    use desktop_studio::cad_workspace::{
        CadBackend, CadWorkspace, active_cad_backend, parse_binary_stl_metrics,
    };
    use desktop_studio::capability_pipeline::{
        default_brep_config, execute_real_audio_dsp_wav, execute_real_cad_cam_bundle,
        execute_real_geo_deliverable,
    };
    use desktop_studio::export_deliverables_bundle;
    use desktop_studio::modes_ui::resolve_scratch_file;
    use desktop_studio::studio_shell::{
        AudioMasterFx, AudioPatternState, CadStudioState, GeoStudioState,
    };
    use live_link::LiveDocument;
    use live_link::level::PlayableLevel;

    let out_dir = resolve_scratch_file("test_wave5c_deliverables");
    let _ = std::fs::remove_dir_all(&out_dir);

    let summary = export_deliverables_bundle(&out_dir).expect("export_deliverables_bundle");
    assert!(summary.contains("cam_gouges=0"), "summary={summary}");
    assert!(summary.contains("dsp_nodes=9"), "summary={summary}");
    assert!(summary.contains("utm_zone=10"), "summary={summary}");
    assert!(summary.contains("core_copies=0"), "summary={summary}");

    // 1. Verify brep-kernel STEP AP214 + binary STL + cam RS-274 G-code
    let step_txt =
        std::fs::read_to_string(out_dir.join("4.5-cad/filleted_bracket.step")).expect("read STEP");
    assert!(step_txt.contains("ISO-10303-21;"));
    assert!(step_txt.contains("ADVANCED_FACE("));
    assert!(
        step_txt.contains("CYLINDRICAL_SURFACE("),
        "expected brep-kernel fillet cylindrical surface in STEP"
    );
    let brep_cfg = default_brep_config().unwrap();
    match active_cad_backend() {
        CadBackend::Occt => {
            let reimported = OcctShape::from_step_bytes(step_txt.as_bytes(), true)
                .expect("OCCT STEP AP214 roundtrip");
            assert!(reimported.shape.is_valid().expect("reimported is_valid"));
            let re_counts = reimported.shape.counts().expect("reimported counts");
            assert!(re_counts.faces > 6, "filleted solid must have >6 faces");
            let re_mass = reimported
                .shape
                .mass_properties()
                .expect("reimported mass_properties");
            assert!(
                re_mass.volume_mm3 > 0.0,
                "reimported STEP volume must be > 0"
            );
        }
        CadBackend::PureRust => {
            let imported =
                import_step_solid(&step_txt, &brep_cfg).expect("brep-kernel STEP roundtrip");
            assert!(
                imported.solid.faces().len() > 6,
                "filleted solid must have >6 faces"
            );
        }
    }
    // Unconditionally verify the pure-Rust STEP roundtrip path regardless of OCCT staging
    let pure_ws = CadWorkspace::from_cad_studio_state_with_backend(
        &CadStudioState::default(),
        CadBackend::PureRust,
    )
    .expect("pure-Rust CadWorkspace");
    let pure_step = pure_ws
        .export_step_ap214()
        .expect("pure-Rust STEP AP214 export");
    let pure_imported =
        import_step_solid(&pure_step.step_text, &brep_cfg).expect("pure-Rust STEP roundtrip");
    assert!(
        pure_imported.solid.faces().len() > 6,
        "pure-Rust filleted solid must have >6 faces"
    );

    let stl_bytes = std::fs::read(out_dir.join("4.5-cad/filleted_bracket.stl")).expect("read STL");
    assert!(stl_bytes.len() > 84);
    let (_stl_tris, stl_vol_m3, stl_min, stl_max) =
        parse_binary_stl_metrics(&stl_bytes).expect("parse default MetersYUp STL");
    assert!(
        stl_vol_m3 > 0.0 && stl_vol_m3 < 1.0,
        "expected STL volume in m^3, got {stl_vol_m3}"
    );
    for (axis, expected_m) in [0.24_f64, 0.14, 0.08].into_iter().enumerate() {
        let extent = stl_max[axis] - stl_min[axis];
        assert!(
            (extent - expected_m).abs() < 5e-3,
            "default STL extent[{axis}]={extent:.4} m vs expected {expected_m:.4} m (MetersYUp)"
        );
    }

    let nc_txt =
        std::fs::read_to_string(out_dir.join("4.5-cad/filleted_bracket.nc")).expect("read G-code");
    assert!(nc_txt.contains("(BROADSWORD CAM RS-274)"));
    let parsed_nc = parse_gcode_rs274(&nc_txt).expect("cam::parse_gcode_rs274");
    assert!(parsed_nc.metric_mm && parsed_nc.absolute_mode && parsed_nc.has_program_end);
    assert!(parsed_nc.moves.len() > 10);

    // 2. Verify eda-pcb RS-274X Gerber + Excellon drill
    let gbr_txt =
        std::fs::read_to_string(out_dir.join("4.10-eda/ctrl_board.gbr")).expect("read Gerber");
    assert!(gbr_txt.contains("%FSLAX"));
    assert!(gbr_txt.contains("M02*"));
    let drl_txt =
        std::fs::read_to_string(out_dir.join("4.10-eda/ctrl_board.drl")).expect("read Excellon");
    assert!(drl_txt.contains("M48"));
    assert!(drl_txt.contains("METRIC"));

    // 3. Verify gis-core DEM + WGS84/UTM provenance + contour SVG + .bslevel roundtrip
    let svg_txt =
        std::fs::read_to_string(out_dir.join("4.11-geo/alpine_ridge_map.svg")).expect("read SVG");
    assert!(svg_txt.contains("BROADSWORD GIS TOPO: alpine_ridge"));
    assert!(svg_txt.contains("ENGINE: gis-core"));
    assert!(svg_txt.contains("UTM: Z10N"));
    assert!(svg_txt.contains("WGS84:"));
    assert!(
        svg_txt.contains("<line "),
        "expected marching-squares contour lines"
    );
    let reloaded_lvl = PlayableLevel::load_from_path(&out_dir.join("4.11-geo/geo_terrain.bslevel"))
        .expect("reload .bslevel");
    let hf = reloaded_lvl.heightfield.expect("heightfield");
    assert_eq!((hf.ncols, hf.nrows), (33, 33));

    // 4. Verify audio-dsp multi-node MixerGraph WAV output (valid RIFF PCM16 stereo, non-silence)
    let wav_bytes = std::fs::read(out_dir.join("4.7-audio/track_01_master.wav")).expect("read WAV");
    assert!(wav_bytes.len() > 44);
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    assert_eq!(&wav_bytes[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes(wav_bytes[20..22].try_into().unwrap()), 1); // PCM
    assert_eq!(u16::from_le_bytes(wav_bytes[22..24].try_into().unwrap()), 2); // Stereo
    assert_eq!(
        u32::from_le_bytes(wav_bytes[24..28].try_into().unwrap()),
        22_050
    );
    let data_len = u32::from_le_bytes(wav_bytes[40..44].try_into().unwrap()) as usize;
    assert_eq!(wav_bytes.len(), 44 + data_len);
    let mut peak_i16 = 0i16;
    for &chunk in wav_bytes[44..].as_chunks::<2>().0 {
        let s = i16::from_le_bytes(chunk);
        peak_i16 = peak_i16.max(s.saturating_abs());
    }
    assert!(
        peak_i16 > 2_000,
        "expected audible non-silent audio-dsp WAV, peak_i16={peak_i16}"
    );

    // 5. Direct pipeline negative controls & provenance checks
    let mut doc = LiveDocument::new();
    let mut cad = CadStudioState::default();
    let cc =
        execute_real_cad_cam_bundle(&mut cad, &mut doc, live_link::MaterialSpec::aluminum_6061())
            .expect("execute_real_cad_cam_bundle");
    assert_eq!(cc.backplot.gouge_count, 0);
    assert_eq!(cc.backplot.rapid_crash_count, 0);
    assert!(cc.backplot.removed_volume_mm3 > 1000.0);

    let mut geo = GeoStudioState::default();
    geo.cycle_preset(); // volcanic_caldera
    let gres = execute_real_geo_deliverable(&mut geo, &mut doc).expect("execute_real_geo");
    assert!(gres.roundtrip_err_deg < 1e-8);
    assert!(gres.mean_slope_deg > 1.0);
    assert!(gres.svg_text.contains("ENGINE: gis-core"));

    let mut audio = AudioPatternState::default();
    let clean_res = execute_real_audio_dsp_wav(&mut audio, &mut doc.db).expect("clean audio");
    assert!(clean_res.peak > 0.1);
    audio.master_fx = AudioMasterFx::LowPass;
    let lpf_res = execute_real_audio_dsp_wav(&mut audio, &mut doc.db).expect("lpf audio");
    assert_ne!(clean_res.wav_bytes, lpf_res.wav_bytes);
    audio.track_muted = [true; 4];
    let muted_res = execute_real_audio_dsp_wav(&mut audio, &mut doc.db).expect("muted audio");
    assert_eq!(muted_res.peak, 0.0);

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn export_media_mp4_uses_manifest_lgpl_ffmpeg_without_path_or_libx264() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let lib_src = std::fs::read_to_string(manifest_dir.join("src").join("lib.rs"))
        .expect("read desktop-studio/src/lib.rs");
    assert!(
        !lib_src.contains("Command::new(\"ffmpeg\")"),
        "desktop-studio must never resolve bare `ffmpeg` from PATH"
    );
    assert!(
        !lib_src.contains("libx264"),
        "desktop-studio must never invoke GPL libx264"
    );

    let exe = desktop_studio::resolve_studio_ffmpeg()
        .expect("resolve staged LGPL ffmpeg via NativeLocator");
    assert!(
        exe.is_file(),
        "resolved ffmpeg binary does not exist: {}",
        exe.display()
    );
    assert!(
        exe.is_absolute(),
        "resolved ffmpeg path must be canonical absolute: {}",
        exe.display()
    );

    let missing_root =
        std::env::temp_dir().join(format!("forge_missing_ffmpeg_root_{}", std::process::id()));
    let err = mediaio::h264::resolve_ffmpeg_in_root(&missing_root)
        .expect_err("missing FORGE_FFMPEG_DIR root must fail closed");
    assert!(
        err.to_string().contains("staged ffmpeg binary not found"),
        "unexpected error: {err}"
    );
}
