use std::path::Path;

use game_runtime::play::{
    PlayableGame, run_game_smoke_session, run_game_smoke_session_with_level,
};
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};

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
        assert!(
            rhs.contains("path = \"../../../core/"),
            "ADR 0004 & zero-registry violation for dependency `{name}` = `{rhs}`"
        );
        assert!(
            !rhs.contains("groups/"),
            "ADR 0004 violation: dependency `{name}` references another group: `{rhs}`"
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
