use std::path::Path;

use adaptive_geom::BiomePropKind;
use asset_db::fnv1a_64;
use game_runtime::GameAudioKind;
use game_runtime::play::{
    BiomeTheme, FIXED_DT, PlayableGame, run_game_smoke_session, run_game_smoke_session_with_level,
};
use game_runtime::win32_game::InputState;
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};

#[test]
fn playable_game_offscreen_smoke_session_passes() {
    let report = run_game_smoke_session(30, false).expect("off-screen Win32 smoke session");
    assert_eq!(report.frames, 30);
    assert!(
        report.dist_moved > 3.0,
        "expected dist_moved > 3.0, got {}",
        report.dist_moved
    );
    assert!(
        report.score >= 1,
        "expected score >= 1, got {}",
        report.score
    );
    assert!(
        report.distinct_hashes >= 10,
        "expected distinct_hashes >= 10, got {}",
        report.distinct_hashes
    );
    assert!(
        report.adaptive_tris > 0,
        "expected adaptive_tris > 0, got {}",
        report.adaptive_tris
    );
    assert!(
        report.drone_steps > 0,
        "expected drone_steps > 0, got {}",
        report.drone_steps
    );
    assert!(
        report.drones_moved > 0,
        "expected drones_moved > 0, got {}",
        report.drones_moved
    );
    assert_eq!(report.core_copies, 0);
}

#[test]
fn playable_game_corrupt_sim_fails_closed() {
    let res = run_game_smoke_session(30, true);
    assert!(
        res.is_err(),
        "corrupt simulation must fail closed, got {res:?}"
    );
}

#[test]
fn game_runtime_respects_adr0004_and_zero_external_deps() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read Cargo.toml");

    let mut in_deps = false;
    let mut deps = Vec::new();
    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_deps = line == "[dependencies]"
                || line == "[dev-dependencies]"
                || line == "[build-dependencies]";
            continue;
        }
        if in_deps && let Some((name, rhs)) = line.split_once('=') {
            deps.push((name.trim().to_string(), rhs.trim().to_string()));
        }
    }

    assert!(!deps.is_empty(), "expected core/* dependencies in Cargo.toml");
    for (name, rhs) in &deps {
        // GAP2-11 (4.1): the replaceable `physics::RapierPhysicsWorld` uses the workspace-pinned
        // Apache-2.0 `rapier3d` directly. That exact line is the only registry dependency allowed.
        let approved_registry = name == "rapier3d" && rhs == "{ workspace = true }";
        assert!(
            approved_registry
                || rhs.contains("path = \"../../../core/")
                || rhs.contains("path = \"../../../platform/"),
            "ADR 0005 & zero-registry violation for dependency `{name}` = `{rhs}`"
        );
        assert!(
            !rhs.contains("domains/") && !rhs.contains("host/") && !rhs.contains("groups/"),
            "ADR 0005 violation: dependency `{name}` references another domain or host: `{rhs}`"
        );
    }
}

#[test]
fn authored_level_applies_sculpt_stamps_and_runs_custom_entities() {
    let base_game = PlayableGame::new();
    let base_h = base_game.terrain_height_at(12.0, 8.0);

    let mut level = PlayableLevel::new("studio_bridge_test");
    level.player_spawn = [2.0, 0.0, 2.0];
    level.sculpt_stamps.push(SculptStamp {
        center: [12.0, base_h, 8.0],
        radius: 6.0,
        delta_y: 4.5,
    });
    level.entities.push(LevelEntity {
        id: 1,
        name: "crystal_near".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [6.0, 0.0, -2.0],
        yaw: 0.0,
        speed: 0.0,
    });
    level.entities.push(LevelEntity {
        id: 2,
        name: "crystal_far".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [18.0, 0.0, -14.0],
        yaw: 0.0,
        speed: 0.0,
    });
    level.entities.push(LevelEntity {
        id: 3,
        name: "drone_custom".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [-12.0, 0.0, 10.0],
        yaw: 0.0,
        speed: 6.0,
    });

    let encoded = level.to_text().expect("serialize level");
    let parsed = PlayableLevel::from_text(&encoded).expect("parse level");

    let custom_game = PlayableGame::from_level(Some(&parsed), false);
    let sculpted_h = custom_game.terrain_height_at(12.0, 8.0);
    assert!(
        sculpted_h > base_h + 3.0,
        "expected sculpted terrain peak at (12, 8): base={base_h:.2} sculpted={sculpted_h:.2}"
    );
    assert_eq!(custom_game.crystals.len(), 2);
    assert_eq!(custom_game.drones.len(), 1);

    let report = run_game_smoke_session_with_level(30, false, Some(&parsed))
        .expect("custom level smoke session succeeds");
    assert_eq!(report.total_crystals, 2);
    assert!(report.score >= 1);
    assert!(report.drones_moved > 0);
}

#[test]
fn dem_bslevel_terrain_and_hot_reload_preserves_elevations() {
    let dem_asc = "\
ncols 5
nrows 5
xllcorner 0.0
yllcorner 0.0
cellsize 24.0
NODATA_value -9999
10.0 10.0 10.0 10.0 10.0
10.0 10.0 20.0 10.0 10.0
10.0 20.0 90.0 20.0 10.0
10.0 10.0 20.0 10.0 10.0
10.0 10.0 10.0 10.0 10.0
";
    let mut lvl = PlayableLevel::from_esri_ascii_dem("dem_peak", dem_asc, 96.0, 14.0)
        .expect("parse DEM .asc");
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "peak_crystal".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [0.0, 14.0, 0.0],
        yaw: 0.0,
        speed: 0.0,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    let center_h = game.terrain_height_at(0.0, 0.0);
    let corner_h = game.terrain_height_at(-46.0, -46.0);
    assert!(
        center_h > corner_h + 10.0,
        "DEM peak at center ({center_h:.2}) must stand well above corner ({corner_h:.2})"
    );
    assert_eq!(game.crystals.len(), 1);

    // Hot-reload an edited version adding a stamp + second crystal cleanly in-place.
    let mut updated = lvl;
    updated.entities.push(LevelEntity {
        id: 2,
        name: "rim_crystal".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [12.0, 4.0, 12.0],
        yaw: 0.0,
        speed: 0.0,
    });
    game.reload_level(&updated);
    assert_eq!(game.crystals.len(), 2);
}

#[test]
fn prop_obstacle_blocks_player_penetration_and_navgrid_routes_around() {
    let base_game = PlayableGame::new();

    let mut level = PlayableLevel::new("prop_collision_test");
    level.biome = LevelBiome::Forest;
    level.player_spawn = [0.0, 0.0, 4.5];
    // Crystal directly behind the solid prop at z = -6.0
    level.entities.push(LevelEntity {
        id: 1,
        name: "crystal_north".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [0.0, 0.0, -6.0],
        yaw: 0.0,
        speed: 0.0,
    });
    // Solid redwood prop directly between spawn (0, 4.5) and crystal (0, -6.0)
    level.entities.push(LevelEntity {
        id: 2,
        name: "redwood_blocker".to_string(),
        kind: LevelEntityKind::Prop,
        pos: [0.0, 0.0, 0.0],
        yaw: 0.4,
        speed: 0.0,
    });
    level.entities.push(LevelEntity {
        id: 3,
        name: "drone_patrol".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [-6.0, 0.0, 0.0],
        yaw: 0.0,
        speed: 5.5,
    });

    let mut game = PlayableGame::from_level(Some(&level), false);
    assert_eq!(game.props.len(), 1);
    assert_eq!(game.props[0].kind, BiomePropKind::RedwoodTrunkCanopy);
    assert!(
        game.dag.source_tri_count > base_game.dag.source_tri_count,
        "expected prop mesh triangles to be built into ClusterDag"
    );

    // NavGrid cell at prop center (0, 0) -> (16, 16) must be blocked, and A* routes around it
    assert!(game.world.nav.is_blocked(16, 16), "prop cell must be blocked in NavGrid");
    let detour = game
        .world
        .nav
        .astar_path((14, 16), (18, 16))
        .expect("A* must find detour around prop obstacle");
    assert!(
        detour.iter().all(|&(c, r)| !game.world.nav.is_blocked(c, r)),
        "detour path must avoid blocked prop cells"
    );
    assert!(detour.len() > 5, "detour around blocked cell should take > 4 steps");

    // Drive player directly forward toward prop at (0, 0) for 90 ticks
    let min_allowed_dist = 0.55 + game.props[0].radius - 1e-3;
    let move_fwd = InputState {
        forward: true,
        sprint: true,
        ..InputState::default()
    };
    for _ in 0..90 {
        game.step(&move_fwd, FIXED_DT);
        let dx = game.player_pos[0] - game.props[0].pos[0];
        let dz = game.player_pos[2] - game.props[0].pos[2];
        let dist_xz = (dx * dx + dz * dz).sqrt();
        assert!(
            dist_xz >= min_allowed_dist,
            "player penetrated prop cylinder: dist_xz={dist_xz:.3} < min={min_allowed_dist:.3}"
        );
    }
}

#[test]
fn steep_slope_applies_downhill_slide_resistance_unless_jumping() {
    // Build a steep ramp DEM where +X is uphill and -X is downhill (ny < 0.65).
    let dem_asc = "\
ncols 5
nrows 5
xllcorner 0.0
yllcorner 0.0
cellsize 24.0
NODATA_value -9999
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
";
    let mut lvl = PlayableLevel::from_esri_ascii_dem("steep_ramp", dem_asc, 96.0, 120.0)
        .expect("parse steep ramp DEM");
    lvl.player_spawn = [0.0, 0.0, 0.0];
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "ramp_crystal".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [24.0, 0.0, 0.0],
        yaw: 0.0,
        speed: 0.0,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    let n = game.terrain_normal_at(0.0, 0.0);
    assert!(
        n[1] < 0.65,
        "expected steep slope ny < 0.65 at spawn, got ny={:.3}",
        n[1]
    );
    assert!(n[0] < 0.0, "expected downhill normal pointing toward -X");

    // Idle on steep slope: downhill slide moves player noticeably toward -X
    let start_x = game.player_pos[0];
    let idle = InputState::default();
    for _ in 0..45 {
        game.step(&idle, FIXED_DT);
    }
    assert!(
        game.player_pos[0] < start_x - 1.0,
        "expected downhill slide toward -X on steep slope: start={start_x:.2}, end={:.2}",
        game.player_pos[0]
    );

    // Pushing forward uphill (+X) on steep slope without jumping encounters slide resistance
    game.reset();
    let uphill_start = game.player_pos[0];
    let walk_uphill = InputState {
        forward: true,
        ..InputState::default()
    };
    for _ in 0..30 {
        game.step(&walk_uphill, FIXED_DT);
    }
    let flat_expected = 12.0 * 0.5 * 0.7;
    assert!(
        game.player_pos[0] - uphill_start < flat_expected,
        "expected steep slope uphill resistance (gained {:.2}m < {flat_expected:.2}m)",
        game.player_pos[0] - uphill_start
    );

    // Jumping lifts off slope and emits PlayerJump audio + VFX burst
    game.reset();
    let jump_input = InputState {
        jump: true,
        ..InputState::default()
    };
    game.step(&jump_input, FIXED_DT);
    assert!(!game.grounded, "jumping on slope should leave ground");
    assert!(
        game.audio
            .recent_events()
            .iter()
            .any(|e| e.kind == GameAudioKind::PlayerJump),
        "expected PlayerJump audio event"
    );
    assert!(!game.vfx_bursts.is_empty(), "expected jump VFX burst");
}

#[test]
fn multi_biome_scenes_differ_and_emit_combo_stamina_vfx_audio_and_toast() {
    let mut alpine = PlayableLevel::new("alpine_peaks");
    alpine.biome = LevelBiome::Alpine;
    let mut forest = PlayableLevel::new("redwood_valley");
    forest.biome = LevelBiome::Forest;
    let mut volcanic = PlayableLevel::new("volcanic_basalt");
    volcanic.biome = LevelBiome::Volcanic;

    // Also verify name-keyword fallback when biome is left default Alpine
    let keyword_forest = PlayableLevel::new("deep_redwood_trail");
    assert_eq!(BiomeTheme::from_level(&keyword_forest).biome, LevelBiome::Forest);
    let keyword_volcanic = PlayableLevel::new("obsidian_basalt_rim");
    assert_eq!(BiomeTheme::from_level(&keyword_volcanic).biome, LevelBiome::Volcanic);

    let mut hashes = Vec::new();
    for lvl in [&alpine, &forest, &volcanic] {
        let mut g = PlayableGame::from_level(Some(lvl), false);
        let mut buf = vec![0_u8; 320 * 180 * 4];
        g.render_frame(&mut buf, 320, 180);
        hashes.push(fnv1a_64(&buf));
    }
    assert_ne!(hashes[0], hashes[1], "Alpine and Forest frames must differ");
    assert_ne!(hashes[1], hashes[2], "Forest and Volcanic frames must differ");
    assert_ne!(hashes[0], hashes[2], "Alpine and Volcanic frames must differ");

    // Test stamina drain/recovery, combo increment, VFX burst, audio mix, and hot-reload toast
    let mut lvl = PlayableLevel::new("forest_run");
    lvl.biome = LevelBiome::Forest;
    lvl.player_spawn = [0.0, 0.0, 0.0];
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "c_close".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [0.0, 0.0, -3.5],
        yaw: 0.0,
        speed: 0.0,
    });
    lvl.entities.push(LevelEntity {
        id: 2,
        name: "c_second".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [0.0, 0.0, -7.0],
        yaw: 0.0,
        speed: 0.0,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    assert!((game.stamina - 100.0).abs() < 1e-4);

    let sprint_fwd = InputState {
        forward: true,
        sprint: true,
        ..InputState::default()
    };
    for _ in 0..40 {
        game.step(&sprint_fwd, FIXED_DT);
    }
    assert!(
        game.stamina < 95.0,
        "expected stamina drain while sprinting, got {}",
        game.stamina
    );
    assert_eq!(game.score(), 2, "expected both nearby crystals collected");
    assert_eq!(game.combo, 2, "expected combo == 2 after collecting 2 crystals");
    assert!(!game.vfx_bursts.is_empty(), "expected active pickup VFX bursts");
    assert!(
        game.audio
            .recent_events()
            .iter()
            .any(|e| e.kind == GameAudioKind::CrystalPickup),
        "expected CrystalPickup spatial audio event"
    );
    assert!(
        game.audio
            .recent_events()
            .iter()
            .any(|e| e.kind == GameAudioKind::MissionComplete),
        "expected MissionComplete audio event when all crystals collected"
    );
    let pcm = game.audio.mix_pcm16_block(48_000, 256);
    assert_eq!(pcm.len(), 512);
    assert!(pcm.iter().any(|&s| s != 0), "expected non-zero synthesized stereo PCM16 audio");

    // Stamina recovers when standing idle
    let after_sprint_stamina = game.stamina;
    let idle = InputState::default();
    for _ in 0..20 {
        game.step(&idle, FIXED_DT);
    }
    assert!(game.stamina > after_sprint_stamina, "stamina should regenerate when idle");

    // Hot-reload triggers toast & updates biome
    game.reload_level(&volcanic);
    assert_eq!(game.biome_theme.biome, LevelBiome::Volcanic);
    assert!(game.hot_reload_toast.is_some(), "expected hot-reload status toast");
    let mut hud_buf = vec![0_u8; 1280 * 720 * 4];
    game.render_frame(&mut hud_buf, 1280, 720);
}

#[test]
fn mute_toggle_and_live_pcm16_mix_respond_to_player_events() {
    let mut game = PlayableGame::new();
    assert!(!game.audio_muted);

    // M key toggles mute without interfering with simulation or reset.
    let mute_input = InputState {
        mute_toggled: true,
        jump: true,
        ..InputState::default()
    };
    game.step(&mute_input, FIXED_DT);
    assert!(game.audio_muted, "expected M toggle to mute audio");

    let pcm = game.audio.mix_pcm16_block(44_100, 735);
    assert_eq!(pcm.len(), 735 * 2);
    assert!(
        pcm.iter().any(|&s| s != 0),
        "expected PlayerJump event to synthesize non-silent stereo PCM16 block"
    );

    game.step(&mute_input, FIXED_DT);
    assert!(!game.audio_muted, "expected second M toggle to unmute audio");
}

#[test]
fn campaign_mode_advances_across_three_distinct_biomes() {
    use game_runtime::play::builtin_campaign_levels;

    let levels = builtin_campaign_levels();
    assert_eq!(levels.len(), 3);
    assert_eq!(levels[0].biome, LevelBiome::Alpine);
    assert_eq!(levels[1].biome, LevelBiome::Forest);
    assert_eq!(levels[2].biome, LevelBiome::Volcanic);

    let mut game = PlayableGame::from_campaign(levels, false);
    assert_eq!(game.campaign_index, 0);
    assert_eq!(game.biome_theme.biome, LevelBiome::Alpine);
    assert!(game.crystals.len() == 4);

    let next_btn = InputState {
        next_level_pressed: true,
        ..InputState::default()
    };
    game.step(&next_btn, FIXED_DT);
    assert_eq!(game.campaign_index, 1);
    assert_eq!(game.biome_theme.biome, LevelBiome::Forest);
    assert_eq!(game.crystals.len(), 5);
    assert!(game.hot_reload_toast.as_deref().unwrap_or("").contains("STAGE 2/3"));

    game.step(&next_btn, FIXED_DT);
    assert_eq!(game.campaign_index, 2);
    assert_eq!(game.biome_theme.biome, LevelBiome::Volcanic);
    assert_eq!(game.crystals.len(), 6);
    assert!(game.hot_reload_toast.as_deref().unwrap_or("").contains("STAGE 3/3"));

    let mut frame = vec![0_u8; 1280 * 720 * 4];
    game.render_frame(&mut frame, 1280, 720);
}
