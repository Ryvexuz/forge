//! Standalone integration tests for `game_bundle_bridge.rs` (IW6-D).

use desktop_studio::game_bundle_bridge;

use std::collections::BTreeSet;
use std::f64::consts::FRAC_PI_2;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_api::{AgentJsonValueExt, parse_json};
use asset_db::{AssetDb, AssetKind, fnv1a_64, sha256_hex};
use game_bundle_bridge::{
    BUNDLE_MANIFEST_SCHEMA, GameBundleEntitySpec, GameBundleError, GameBundleSpec, MAX_ENTITIES,
    MAX_SIM_TICKS, REPLAY_REPORT_SCHEMA, run_game_bundle_bridge,
};
use game_runtime::play::{FIXED_DT, PlayableGame};
use game_runtime::win32_game::InputState;
use game_runtime::{GameRuntime, InputTape, playable_game_checksum};
use live_link::level::{LevelBiome, LevelEntityKind, PlayableLevel};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("iw6_d_game_bundle_{tag}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn happy_path_builds_bundle_verifies_files_and_asset_db_dag() {
    let dir = TempDir::new("happy");
    let spec = GameBundleSpec::default_arena("iw6_arena");
    let mut db = AssetDb::new();

    let report = run_game_bundle_bridge(&spec, dir.path(), &mut db)
        .expect("default arena bundle bridge should succeed");

    // Verify simulation actually executed and advanced both player and drone state.
    assert!(report.bit_exact_replay);
    assert_eq!(report.run_a_checksum, report.run_b_checksum);
    assert!(report.full_delta_verified);
    assert!(report.full_delta_bytes > 0);
    assert!(
        report.player_dist_moved > 0.0,
        "player should move under deterministic input tape"
    );
    assert!(
        report.drones_moved >= 1,
        "patrol drone should move during simulation"
    );
    assert!(report.player_final_pos.iter().all(|v| v.is_finite()));
    assert_eq!(report.entities.len(), spec.entities.len());

    // Verify all output artifacts exist inside out_dir/bundle_name and match reported hashes.
    assert_eq!(report.bundle_dir, dir.path().join("iw6_arena"));
    let disk_pairs = [
        (&report.level_path, &report.level_sha256),
        (&report.runtime_path, &report.runtime_sha256),
        (&report.input_tape_path, &report.input_tape_sha256),
        (&report.replay_report_path, &report.replay_report_sha256),
        (&report.manifest_path, &report.manifest_sha256),
    ];
    for (path, expected_sha) in disk_pairs {
        let bytes = fs::read(path).expect("artifact file readable");
        assert!(!bytes.is_empty(), "artifact {} must be non-empty", path.display());
        assert_eq!(&sha256_hex(&bytes), expected_sha);
    }

    // Verify BSLEVEL 1, BSWGAME1, and BSWTAPE1 artifacts roundtrip cleanly.
    let loaded_level =
        PlayableLevel::load_from_path(&report.level_path).expect("level.bslevel loads");
    assert_eq!(loaded_level.name, "iw6_arena");
    assert_eq!(loaded_level.entities.len(), spec.entities.len());
    assert_eq!(loaded_level.biome, LevelBiome::Alpine);

    let runtime_bytes = fs::read(&report.runtime_path).expect("read runtime.bswgame");
    let unpacked = GameRuntime::unpack_portable_bundle(&runtime_bytes)
        .expect("runtime.bswgame unpacks");
    assert_eq!(unpacked.state_checksum(), report.runtime_bundle_checksum);
    assert!(
        unpacked
            .nav
            .astar_path(report.nav.start_cell, report.nav.goal_cell)
            .is_some()
    );

    let tape_text = fs::read_to_string(&report.input_tape_path).expect("read input_tape.bswtape");
    let tape = InputTape::decode_text(&tape_text).expect("input tape decodes");
    assert_eq!(tape.frames.len(), spec.sim_ticks);
    assert_eq!(tape.expected_final_checksum, report.run_a_checksum);

    // Parse and validate JSON manifest and replay verification report.
    let manifest_val = parse_json(&report.manifest_json).expect("manifest JSON valid");
    let manifest_obj = manifest_val.req_object().expect("manifest is object");
    assert_eq!(
        manifest_obj["schema"].req_str().expect("schema"),
        BUNDLE_MANIFEST_SCHEMA
    );
    assert_eq!(
        manifest_obj["bundle_name"].req_str().expect("bundle_name"),
        "iw6_arena"
    );
    assert_eq!(
        manifest_obj["entity_count"].req_usize().expect("entity_count"),
        spec.entities.len()
    );
    assert_eq!(
        manifest_obj["replay_checksum"]
            .req_str()
            .expect("replay_checksum"),
        format!("{:016x}", report.run_a_checksum)
    );

    let artifacts = manifest_obj["artifacts"]
        .req_array()
        .expect("artifacts array");
    assert_eq!(artifacts.len(), 4);
    for art in artifacts {
        let obj = art.req_object().expect("artifact entry");
        let rel = obj["path"].req_str().expect("artifact path");
        let full = report.bundle_dir.join(rel);
        let bytes = fs::read(full).expect("manifest artifact exists");
        assert_eq!(bytes.len(), obj["size_bytes"].req_usize().expect("size"));
        assert_eq!(sha256_hex(&bytes), obj["sha256"].req_str().expect("sha256"));
        assert_eq!(
            format!("{:016x}", fnv1a_64(&bytes)),
            obj["fnv1a64"].req_str().expect("fnv1a64")
        );
    }

    let replay_val = parse_json(&report.replay_report_json).expect("replay report JSON valid");
    let replay_obj = replay_val.req_object().expect("replay report is object");
    assert_eq!(
        replay_obj["schema"].req_str().expect("schema"),
        REPLAY_REPORT_SCHEMA
    );
    assert!(replay_obj["bit_exact_match"].req_bool().expect("bit_exact_match"));
    assert!(replay_obj["full_delta_verified"].req_bool().expect("full_delta_verified"));
    assert!(replay_obj["nav_reachable"].req_bool().expect("nav_reachable"));
    assert_eq!(
        replay_obj["sim_ticks"].req_usize().expect("sim_ticks"),
        spec.sim_ticks
    );
    assert_eq!(
        replay_obj["run_a_checksum"].req_str().expect("run_a"),
        replay_obj["run_b_checksum"].req_str().expect("run_b")
    );

    // Verify AssetDb records, kinds, metadata, provenance, and DAG dependency edges.
    assert_eq!(db.asset_count(), 5);
    assert_eq!(db.get(report.level_asset_id).unwrap().kind, AssetKind::Scene);
    assert_eq!(
        db.get(report.runtime_asset_id).unwrap().kind,
        AssetKind::Generic
    );
    assert_eq!(
        db.get(report.input_tape_asset_id).unwrap().kind,
        AssetKind::Script
    );
    assert_eq!(
        db.get(report.replay_report_asset_id).unwrap().kind,
        AssetKind::Generic
    );
    assert_eq!(
        db.get(report.manifest_asset_id).unwrap().kind,
        AssetKind::Generic
    );

    assert!(db.dependencies(report.level_asset_id).is_empty());
    assert_eq!(
        db.dependencies(report.runtime_asset_id),
        vec![report.level_asset_id]
    );
    assert_eq!(
        db.dependencies(report.input_tape_asset_id),
        vec![report.level_asset_id]
    );

    let replay_deps: BTreeSet<_> = db
        .dependencies(report.replay_report_asset_id)
        .into_iter()
        .collect();
    let expected_replay_deps: BTreeSet<_> = [
        report.level_asset_id,
        report.runtime_asset_id,
        report.input_tape_asset_id,
    ]
    .into_iter()
    .collect();
    assert_eq!(replay_deps, expected_replay_deps);

    let manifest_deps: BTreeSet<_> = db
        .dependencies(report.manifest_asset_id)
        .into_iter()
        .collect();
    let expected_manifest_deps: BTreeSet<_> = [
        report.level_asset_id,
        report.runtime_asset_id,
        report.input_tape_asset_id,
        report.replay_report_asset_id,
    ]
    .into_iter()
    .collect();
    assert_eq!(manifest_deps, expected_manifest_deps);

    let level_dependents: BTreeSet<_> = db
        .transitive_dependents(report.level_asset_id)
        .into_iter()
        .collect();
    assert_eq!(level_dependents.len(), 4);
    assert!(level_dependents.contains(&report.manifest_asset_id));

    let manifest_prov = db
        .provenance(report.manifest_asset_id)
        .expect("manifest provenance recorded");
    assert_eq!(manifest_prov.parent_hashes.len(), 4);
    assert!(manifest_prov.parent_hashes.contains(&report.level_sha256));
    assert!(manifest_prov.parent_hashes.contains(&report.replay_report_sha256));
}

#[test]
fn hierarchy_world_transforms_resolve_in_level_and_manifest() {
    let dir = TempDir::new("hierarchy");
    let mut db = AssetDb::new();

    // Parent at [10, 0, -5], rotated +90 deg around Y (x -> -z, z -> x), scaled [2, 1, 2].
    // Child at local [3, 1, 0] => scaled [6, 1, 0] => Ry(+pi/2) [0, 1, -6] => world [10, 1, -11].
    let mut root = GameBundleEntitySpec::new("zone_root", LevelEntityKind::Prop, [10.0, 0.0, -5.0]);
    root.rot_euler = [0.0, FRAC_PI_2, 0.0];
    root.scale = [2.0, 1.0, 2.0];

    let mut spawn =
        GameBundleEntitySpec::new("spawn_child", LevelEntityKind::PlayerSpawn, [3.0, 1.0, 0.0]);
    spawn.parent_index = Some(0);

    let mut crystal =
        GameBundleEntitySpec::new("crystal_goal", LevelEntityKind::Crystal, [-4.0, 1.0, 0.0]);
    crystal.parent_index = Some(0);

    // Note: intentionally give parent_index = 1 referencing spawn_child to test multi-level hierarchy.
    let mut drone =
        GameBundleEntitySpec::new("escort_drone", LevelEntityKind::PatrolDrone, [0.0, 1.0, 2.0]);
    drone.parent_index = Some(1);

    let spec = GameBundleSpec {
        bundle_name: "hier_test".into(),
        biome: LevelBiome::Forest,
        terrain_world_size: 96.0,
        terrain_height_scale: 10.0,
        entities: vec![root, spawn, crystal, drone],
        sculpt_stamps: Vec::new(),
        nav_cols: 32,
        nav_rows: 32,
        nav_cell_m: 3.0,
        blocked_cells: Vec::new(),
        nav_goal_xz: None,
        sim_ticks: 16,
        dt: FIXED_DT,
        input_frames: Vec::new(),
    };

    let report = run_game_bundle_bridge(&spec, dir.path(), &mut db)
        .expect("hierarchical level should compile and verify");

    let spawn_res = report
        .entities
        .iter()
        .find(|e| e.name == "spawn_child")
        .expect("spawn_child resolved");
    assert_eq!(spawn_res.parent_name.as_deref(), Some("zone_root"));
    assert!((spawn_res.world_pos[0] - 10.0).abs() < 1e-6);
    assert!((spawn_res.world_pos[1] - 1.0).abs() < 1e-6);
    assert!((spawn_res.world_pos[2] - (-11.0)).abs() < 1e-6);

    let drone_res = report
        .entities
        .iter()
        .find(|e| e.name == "escort_drone")
        .expect("escort_drone resolved");
    assert_eq!(drone_res.parent_name.as_deref(), Some("spawn_child"));
    // spawn_child local [3,1,0] + escort_drone local [0,1,2] => [3,2,2] in root local
    // scaled [6,2,4] => Ry(+pi/2) [4,2,-6] => translated [14,2,-11].
    assert!((drone_res.world_pos[0] - 14.0).abs() < 1e-6);
    assert!((drone_res.world_pos[1] - 2.0).abs() < 1e-6);
    assert!((drone_res.world_pos[2] - (-11.0)).abs() < 1e-6);

    // Check resolved world coords persisted into BSLEVEL 1.
    let level = PlayableLevel::load_from_path(&report.level_path).expect("level loads");
    assert!((level.player_spawn[0] - 10.0).abs() < 1e-4);
    assert!((level.player_spawn[2] - (-11.0)).abs() < 1e-4);
    assert_eq!(level.biome, LevelBiome::Forest);
}

#[test]
fn runtime_bundle_spawns_entities_at_resolved_world_positions() {
    let dir = TempDir::new("runtime_world_pos");
    let mut db = AssetDb::new();

    // Parent offset [10, 0, -5], rotated +90 deg around Y (x -> -z, z -> x), scaled [2, 1, 2].
    let mut root = GameBundleEntitySpec::new("zone_root", LevelEntityKind::Prop, [10.0, 0.0, -5.0]);
    root.rot_euler = [0.0, FRAC_PI_2, 0.0];
    root.scale = [2.0, 1.0, 2.0];

    // Child local [3, 1, 0] => world [10, 1, -11].
    let mut spawn =
        GameBundleEntitySpec::new("spawn_child", LevelEntityKind::PlayerSpawn, [3.0, 1.0, 0.0]);
    spawn.parent_index = Some(0);

    // Child local [-4, 1, 0] => world [10, 1, 3].
    let mut crystal =
        GameBundleEntitySpec::new("crystal_goal", LevelEntityKind::Crystal, [-4.0, 1.0, 0.0]);
    crystal.parent_index = Some(0);

    // Grandchild under spawn_child: local [0, 1, 2] => world [14, 2, -11].
    let mut drone =
        GameBundleEntitySpec::new("escort_drone", LevelEntityKind::PatrolDrone, [0.0, 1.0, 2.0]);
    drone.parent_index = Some(1);

    let spec = GameBundleSpec {
        bundle_name: "rt_world_pos".into(),
        biome: LevelBiome::Forest,
        terrain_world_size: 96.0,
        terrain_height_scale: 10.0,
        entities: vec![root, spawn, crystal, drone],
        sculpt_stamps: Vec::new(),
        nav_cols: 32,
        nav_rows: 32,
        nav_cell_m: 3.0,
        blocked_cells: Vec::new(),
        nav_goal_xz: None,
        sim_ticks: 16,
        dt: FIXED_DT,
        input_frames: Vec::new(),
    };

    let report = run_game_bundle_bridge(&spec, dir.path(), &mut db)
        .expect("hierarchical runtime bundle should succeed");

    let runtime_bytes = fs::read(&report.runtime_path).expect("read runtime.bswgame");
    let unpacked = GameRuntime::unpack_portable_bundle(&runtime_bytes)
        .expect("runtime.bswgame should unpack");
    assert_eq!(unpacked.entities.len(), report.entities.len());

    let level = PlayableLevel::load_from_path(&report.level_path).expect("level loads");

    for resolved in &report.entities {
        let rt_ent = unpacked
            .entities
            .values()
            .find(|e| e.name == resolved.name)
            .unwrap_or_else(|| panic!("missing runtime entity '{}'", resolved.name));

        for axis in 0..3 {
            assert!(
                (rt_ent.pos[axis] - resolved.world_pos[axis]).abs() < 1e-6,
                "entity '{}' axis {axis}: runtime pos {} != resolved world pos {}",
                resolved.name,
                rt_ent.pos[axis],
                resolved.world_pos[axis]
            );
        }

        if resolved.parent_name.is_some() {
            let max_diff_from_local = (0..3)
                .map(|axis| (rt_ent.pos[axis] - resolved.local_pos[axis]).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                max_diff_from_local > 1e-3,
                "parented entity '{}' runtime pos {:?} unexpectedly matched local pos {:?}",
                resolved.name,
                rt_ent.pos,
                resolved.local_pos
            );
        }

        let lvl_ent = level
            .entities
            .iter()
            .find(|e| e.name == resolved.name)
            .unwrap_or_else(|| panic!("missing level entity '{}'", resolved.name));
        for axis in 0..3 {
            assert!(
                (rt_ent.pos[axis] - lvl_ent.pos[axis] as f64).abs() < 1e-4,
                "entity '{}' axis {axis}: runtime pos {} != level pos {}",
                resolved.name,
                rt_ent.pos[axis],
                lvl_ent.pos[axis]
            );
        }
    }
}

#[test]
fn bit_exact_replay_determinism_across_independent_runs() {
    let dir_a = TempDir::new("det_a");
    let dir_b = TempDir::new("det_b");
    let spec = GameBundleSpec::default_arena("det_arena");

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let rep_a = run_game_bundle_bridge(&spec, dir_a.path(), &mut db_a).expect("run A");
    let rep_b = run_game_bundle_bridge(&spec, dir_b.path(), &mut db_b).expect("run B");

    assert_eq!(rep_a.authored_digest, rep_b.authored_digest);
    assert_eq!(rep_a.runtime_bundle_checksum, rep_b.runtime_bundle_checksum);
    assert_eq!(rep_a.seed_checksum, rep_b.seed_checksum);
    assert_eq!(rep_a.run_a_checksum, rep_b.run_a_checksum);
    assert_eq!(rep_a.run_b_checksum, rep_b.run_b_checksum);
    assert_eq!(rep_a.level_sha256, rep_b.level_sha256);
    assert_eq!(rep_a.runtime_sha256, rep_b.runtime_sha256);
    assert_eq!(rep_a.input_tape_sha256, rep_b.input_tape_sha256);
    assert_eq!(rep_a.replay_report_sha256, rep_b.replay_report_sha256);
    assert_eq!(rep_a.manifest_sha256, rep_b.manifest_sha256);
    assert_eq!(rep_a.manifest_json, rep_b.manifest_json);
    assert_eq!(rep_a.replay_report_json, rep_b.replay_report_json);

    // Independently replay saved tape on a third fresh PlayableGame instance.
    let level = PlayableLevel::load_from_path(&rep_a.level_path).expect("load level");
    let tape_text = fs::read_to_string(&rep_a.input_tape_path).expect("read tape");
    let mut tape = InputTape::decode_text(&tape_text).expect("decode tape");
    let mut game_c = PlayableGame::from_level(Some(&level), false);
    let checksum_c = tape.verify_on_game(&mut game_c).expect("third replay matches");
    assert_eq!(checksum_c, rep_a.run_a_checksum);
    assert_eq!(checksum_c, playable_game_checksum(&game_c));

    // Tampered expected checksum must fail closed.
    tape.expected_final_checksum ^= 1;
    let mut game_d = PlayableGame::from_level(Some(&level), false);
    assert!(tape.verify_on_game(&mut game_d).is_err());

    // Distinct input tape must produce a distinct final checksum.
    let mut alt_spec = spec.clone();
    alt_spec.bundle_name = "det_arena_alt".into();
    alt_spec.input_frames = (0..alt_spec.sim_ticks)
        .map(|_| InputState {
            backward: true,
            left: true,
            ..InputState::default()
        })
        .collect();
    let mut db_alt = AssetDb::new();
    let rep_alt = run_game_bundle_bridge(&alt_spec, dir_a.path(), &mut db_alt).expect("alt run");
    assert_ne!(rep_alt.run_a_checksum, rep_a.run_a_checksum);
}

#[test]
fn navgrid_routes_around_partial_wall_and_rejects_sealed_wall() {
    let dir = TempDir::new("nav");
    let mut db = AssetDb::new();

    // 16x16 grid with cell_m = 6.0 covers [-48, 48) x [-48, 48).
    let spawn = GameBundleEntitySpec::new("spawn", LevelEntityKind::PlayerSpawn, [-30.0, 0.0, 0.0]);
    let goal = GameBundleEntitySpec::new("goal", LevelEntityKind::Crystal, [30.0, 1.0, 0.0]);

    // Vertical wall along column 8 leaving row 0 open as a detour.
    let partial_wall: Vec<(usize, usize)> = (1..16).map(|r| (8, r)).collect();
    let passable_spec = GameBundleSpec {
        bundle_name: "nav_detour".into(),
        biome: LevelBiome::Alpine,
        terrain_world_size: 96.0,
        terrain_height_scale: 10.0,
        entities: vec![spawn.clone(), goal.clone()],
        sculpt_stamps: Vec::new(),
        nav_cols: 16,
        nav_rows: 16,
        nav_cell_m: 6.0,
        blocked_cells: partial_wall.clone(),
        nav_goal_xz: None,
        sim_ticks: 12,
        dt: FIXED_DT,
        input_frames: Vec::new(),
    };
    let rep = run_game_bundle_bridge(&passable_spec, dir.path(), &mut db)
        .expect("partial wall with gap should remain reachable");
    assert!(rep.nav.path_4way.contains(&(8, 0)));
    assert!(rep.nav.path_8way.contains(&(8, 0)));
    assert!(rep.nav.cost_8way > 0);
    assert!(rep.nav.smoothed_path.len() <= rep.nav.path_8way.len());
    for cell in rep.nav.path_4way.iter().chain(&rep.nav.path_8way) {
        assert!(
            !partial_wall.contains(cell),
            "path must never traverse blocked cell {cell:?}"
        );
    }

    // Seal row 0 as well -> fail closed with NavUnreachable.
    let sealed_wall: Vec<(usize, usize)> = (0..16).map(|r| (8, r)).collect();
    let blocked_spec = GameBundleSpec {
        bundle_name: "nav_blocked".into(),
        blocked_cells: sealed_wall,
        ..passable_spec
    };
    let err = run_game_bundle_bridge(&blocked_spec, dir.path(), &mut db)
        .expect_err("sealed wall must fail closed");
    assert!(
        matches!(err, GameBundleError::NavUnreachable { .. }),
        "expected NavUnreachable, got {err:?}"
    );

    // Prop sitting directly on the goal cell must also block reachability.
    let prop_on_goal =
        GameBundleEntitySpec::new("blocking_prop", LevelEntityKind::Prop, [30.0, 0.0, 0.0]);
    let prop_block_spec = GameBundleSpec {
        bundle_name: "nav_prop_block".into(),
        biome: LevelBiome::Alpine,
        terrain_world_size: 96.0,
        terrain_height_scale: 10.0,
        entities: vec![spawn, goal, prop_on_goal],
        sculpt_stamps: Vec::new(),
        nav_cols: 16,
        nav_rows: 16,
        nav_cell_m: 6.0,
        blocked_cells: Vec::new(),
        nav_goal_xz: None,
        sim_ticks: 12,
        dt: FIXED_DT,
        input_frames: Vec::new(),
    };
    let err = run_game_bundle_bridge(&prop_block_spec, dir.path(), &mut db)
        .expect_err("prop covering goal must fail closed");
    assert!(
        matches!(err, GameBundleError::NavUnreachable { .. }),
        "expected NavUnreachable, got {err:?}"
    );
}

#[test]
fn custom_input_frames_and_volcanic_biome_roundtrip() {
    let dir = TempDir::new("volcanic");
    let mut db = AssetDb::new();
    let mut spec = GameBundleSpec::default_arena("volcanic_run");
    spec.biome = LevelBiome::Volcanic;
    spec.sim_ticks = 24;
    spec.input_frames = (0..24)
        .map(|i| InputState {
            forward: true,
            sprint: i % 2 == 0,
            right: i >= 12,
            jump: i == 5,
            ..InputState::default()
        })
        .collect();

    let report = run_game_bundle_bridge(&spec, dir.path(), &mut db)
        .expect("volcanic custom input run succeeds");
    assert_eq!(report.biome, LevelBiome::Volcanic);
    assert!(report.bit_exact_replay);
    let level = PlayableLevel::load_from_path(&report.level_path).expect("load level");
    assert_eq!(level.biome, LevelBiome::Volcanic);
}

#[test]
fn fail_closed_validation_errors() {
    let dir = TempDir::new("invalid");
    let mut db = AssetDb::new();

    // Invalid bundle names.
    for bad in [
        "",
        "../escape",
        "sub/dir",
        "sub\\dir",
        "has.dot",
        "has space",
        "bad\nname",
        "CON",
        "lpt1",
        &"a".repeat(65),
    ] {
        let mut s = GameBundleSpec::default_arena(bad);
        s.bundle_name = bad.to_string();
        assert!(
            matches!(
                run_game_bundle_bridge(&s, dir.path(), &mut db),
                Err(GameBundleError::InvalidBundleName(_))
            ),
            "expected InvalidBundleName for {bad:?}"
        );
    }

    // Stored level dimensions follow the BSLEVEL limits.
    for (size, scale) in [
        (0.0, 10.0),
        (-1.0, 10.0),
        (f32::NAN, 10.0),
        (96.0, -1.0),
        (96.0, f32::INFINITY),
    ] {
        let mut s = GameBundleSpec::default_arena("bad_dimensions");
        s.terrain_world_size = size;
        s.terrain_height_scale = scale;
        assert!(
            matches!(
                run_game_bundle_bridge(&s, dir.path(), &mut db),
                Err(GameBundleError::LevelFormat(_))
            ),
            "expected LevelFormat for {size} m, scale {scale}"
        );
    }

    // Entity count bounds: 0, 1, MAX_ENTITIES + 1.
    let mut s = GameBundleSpec::default_arena("bad_count");
    s.entities.clear();
    assert!(matches!(
        s.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));
    s.entities
        .push(GameBundleEntitySpec::new("only", LevelEntityKind::PlayerSpawn, [0.0; 3]));
    assert!(matches!(
        s.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));
    let mut too_many = GameBundleSpec::default_arena("too_many");
    for i in 0..=MAX_ENTITIES {
        too_many.entities.push(GameBundleEntitySpec::new(
            format!("e_{i}"),
            LevelEntityKind::Crystal,
            [0.0, 0.0, 0.0],
        ));
    }
    assert!(matches!(
        too_many.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    // Missing / duplicate spawn and duplicate entity name.
    let mut no_spawn = GameBundleSpec::default_arena("no_spawn");
    no_spawn.entities[1].kind = LevelEntityKind::Crystal;
    assert!(matches!(
        no_spawn.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut two_spawns = GameBundleSpec::default_arena("two_spawns");
    two_spawns.entities[2].kind = LevelEntityKind::PlayerSpawn;
    assert!(matches!(
        two_spawns.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut dup_name = GameBundleSpec::default_arena("dup_name");
    dup_name.entities[2].name = dup_name.entities[1].name.clone();
    assert!(matches!(
        dup_name.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    // Non-finite floats in transform, mass, restitution, speed, dt, nav_cell_m, input mouse_dx.
    let mut nan_pos = GameBundleSpec::default_arena("nan_pos");
    nan_pos.entities[1].local_pos[0] = f64::NAN;
    assert!(matches!(
        nan_pos.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut inf_rot = GameBundleSpec::default_arena("inf_rot");
    inf_rot.entities[1].rot_euler[1] = f64::INFINITY;
    assert!(matches!(
        inf_rot.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut bad_scale = GameBundleSpec::default_arena("bad_scale");
    bad_scale.entities[1].scale[0] = 0.0;
    assert!(matches!(
        bad_scale.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut bad_mass = GameBundleSpec::default_arena("bad_mass");
    bad_mass.entities[1].mass_kg = -1.0;
    assert!(matches!(
        bad_mass.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut bad_rest = GameBundleSpec::default_arena("bad_rest");
    bad_rest.entities[1].restitution = 1.5;
    assert!(matches!(
        bad_rest.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    let mut bad_speed = GameBundleSpec::default_arena("bad_speed");
    bad_speed.entities[4].speed = f32::NAN;
    assert!(matches!(
        bad_speed.validate(),
        Err(GameBundleError::InvalidEntity(_))
    ));

    // Hierarchy errors: self-parent, out-of-range parent, 2-node cycle.
    let mut self_parent = GameBundleSpec::default_arena("self_parent");
    self_parent.entities[0].parent_index = Some(0);
    assert!(matches!(
        self_parent.validate(),
        Err(GameBundleError::InvalidHierarchy(_))
    ));

    let mut oob_parent = GameBundleSpec::default_arena("oob_parent");
    oob_parent.entities[1].parent_index = Some(999);
    assert!(matches!(
        oob_parent.validate(),
        Err(GameBundleError::InvalidHierarchy(_))
    ));

    let mut cycle = GameBundleSpec::default_arena("cycle");
    cycle.entities[0].parent_index = Some(1);
    cycle.entities[1].parent_index = Some(0);
    assert!(matches!(
        cycle.validate(),
        Err(GameBundleError::InvalidHierarchy(_))
    ));

    // Valid local offset pushed outside world bounds by parent transform fails closed.
    let mut oob_world = GameBundleSpec::default_arena("oob_world");
    oob_world.entities[0].local_pos = [40.0, 0.0, 0.0];
    oob_world.entities[2].local_pos = [15.0, 0.0, 0.0]; // world x = 55 > 46
    assert!(matches!(
        run_game_bundle_bridge(&oob_world, dir.path(), &mut db),
        Err(GameBundleError::InvalidEntity(_))
    ));

    // Simulation config bounds & non-finite input frames.
    let mut zero_ticks = GameBundleSpec::default_arena("zero_ticks");
    zero_ticks.sim_ticks = 0;
    assert!(matches!(
        zero_ticks.validate(),
        Err(GameBundleError::InvalidSimulationConfig(_))
    ));

    let mut many_ticks = GameBundleSpec::default_arena("many_ticks");
    many_ticks.sim_ticks = MAX_SIM_TICKS + 1;
    assert!(matches!(
        many_ticks.validate(),
        Err(GameBundleError::InvalidSimulationConfig(_))
    ));

    let mut bad_dt = GameBundleSpec::default_arena("bad_dt");
    bad_dt.dt = 0.0;
    assert!(matches!(
        bad_dt.validate(),
        Err(GameBundleError::InvalidSimulationConfig(_))
    ));

    let mut mismatch_frames = GameBundleSpec::default_arena("mismatch_frames");
    mismatch_frames.sim_ticks = 4;
    mismatch_frames.input_frames = vec![InputState::default(); 2];
    assert!(matches!(
        mismatch_frames.validate(),
        Err(GameBundleError::InvalidSimulationConfig(_))
    ));

    let mut nan_mouse = GameBundleSpec::default_arena("nan_mouse");
    nan_mouse.sim_ticks = 2;
    nan_mouse.input_frames = vec![
        InputState {
            mouse_dx: f32::NAN,
            ..InputState::default()
        },
        InputState::default(),
    ];
    assert!(matches!(
        nan_mouse.validate(),
        Err(GameBundleError::InvalidSimulationConfig(_))
    ));

    // Nav config errors.
    let mut small_nav = GameBundleSpec::default_arena("small_nav");
    small_nav.nav_cols = 2;
    assert!(matches!(
        small_nav.validate(),
        Err(GameBundleError::InvalidNavConfig(_))
    ));

    let mut nan_cell = GameBundleSpec::default_arena("nan_cell");
    nan_cell.nav_cell_m = f64::NAN;
    assert!(matches!(
        nan_cell.validate(),
        Err(GameBundleError::InvalidNavConfig(_))
    ));

    let mut oob_blocked = GameBundleSpec::default_arena("oob_blocked");
    oob_blocked.blocked_cells = vec![(32, 0)];
    assert!(matches!(
        oob_blocked.validate(),
        Err(GameBundleError::InvalidNavConfig(_))
    ));

    let mut oob_goal = GameBundleSpec::default_arena("oob_goal");
    oob_goal.nav_goal_xz = Some([100.0, 0.0]);
    assert!(matches!(
        oob_goal.validate(),
        Err(GameBundleError::InvalidNavConfig(_))
    ));

    // Path traversal & control char rejection on out_dir.
    let valid_spec = GameBundleSpec::default_arena("safe_bundle");
    for bad_dir in [
        Path::new(""),
        Path::new("../escape"),
        Path::new("foo/../bar"),
        Path::new("bad\ndir"),
    ] {
        assert!(
            matches!(
                run_game_bundle_bridge(&valid_spec, bad_dir, &mut db),
                Err(GameBundleError::InvalidPath(_))
            ),
            "expected InvalidPath for {bad_dir:?}"
        );
    }

    // No partial assets should have been registered in AssetDb on failed runs.
    assert_eq!(db.asset_count(), 0);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_bundle_directory() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink");
    let target = dir.path().join("real_target");
    fs::create_dir_all(&target).expect("create symlink target");
    let link = dir.path().join("symlink_bundle");
    symlink(&target, &link).expect("create symlink");

    let spec = GameBundleSpec::default_arena("symlink_bundle");
    let mut db = AssetDb::new();
    let err = run_game_bundle_bridge(&spec, dir.path(), &mut db)
        .expect_err("symlink output directory must be rejected");
    assert!(
        matches!(err, GameBundleError::InvalidPath(_)),
        "expected InvalidPath, got {err:?}"
    );
    assert_eq!(db.asset_count(), 0);
}
