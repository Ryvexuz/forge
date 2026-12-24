//! Integration tests for `src/live_adapters/level_bundle.rs` (W10-C).

#[path = "../src/live_adapters/level_bundle.rs"]
mod level_bundle;

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::FRAC_PI_2;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetDb;
use desktop_studio::game_bundle_bridge::{
    GameBundleEntitySpec, GameBundleError, GameBundleSpec, run_game_bundle_bridge,
};
use game_editor::SceneEditor;
use game_runtime::play::{FIXED_DT, PlayableGame};
use game_runtime::win32_game::InputState;
use game_runtime::{GameRuntime, InputTape, playable_game_checksum};
use level_bundle::{
    AdaptedGameBundle, EntityMetadataOverride, LevelBundleError, LevelBundleOptions,
    TerrainBlockingConfig, adapt_level_and_editor, adapt_level_to_bundle, canonical_blocked_cells,
    terrain_blocked_cells,
};
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("w10_c_live_level_bundle_{tag}_{pid}_{id}"));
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

fn to_game_bundle_spec(adapted: &AdaptedGameBundle) -> GameBundleSpec {
    level_bundle::game_bundle_spec!(adapted, GameBundleSpec, GameBundleEntitySpec)
}

fn sample_level_and_metadata() -> (PlayableLevel, BTreeMap<u64, EntityMetadataOverride>) {
    let mut level = PlayableLevel::new("courtyard_live");
    level.biome = LevelBiome::Forest;
    level.terrain_world_size = 96.0;
    level.terrain_height_scale = 12.0;
    level.player_spawn = [-12.0, 0.0, 12.0];
    level.sculpt_stamps = vec![
        SculptStamp {
            center: [0.0, 0.0, 0.0],
            radius: 8.0,
            delta_y: 1.25,
        },
        SculptStamp {
            center: [12.0, 0.0, -6.0],
            radius: 6.0,
            delta_y: -0.75,
        },
    ];
    // Heightfield is omitted because GameBundleSpec / game_bundle_bridge has no heightfield field.
    level.heightfield = None;
    level.entities = vec![
        LevelEntity {
            id: 10,
            name: "arena_root".into(),
            kind: LevelEntityKind::Prop,
            pos: [0.0, 0.0, 0.0],
            yaw: FRAC_PI_2 as f32,
            speed: 0.0,
        },
        LevelEntity {
            id: 20,
            name: "player_spawn".into(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [-12.0, 0.0, 12.0],
            yaw: 0.25,
            speed: 0.0,
        },
        LevelEntity {
            id: 30,
            name: "wing_group".into(),
            kind: LevelEntityKind::Crystal,
            pos: [9.0, 1.0, -9.0],
            yaw: 0.5,
            speed: 0.0,
        },
        LevelEntity {
            id: 40,
            name: "patrol_drone_1".into(),
            kind: LevelEntityKind::PatrolDrone,
            pos: [6.0, 1.5, 6.0],
            yaw: -0.75,
            speed: 4.5,
        },
    ];

    let mut metadata = BTreeMap::new();
    metadata.insert(
        10,
        EntityMetadataOverride {
            parent_id: None,
            rot_euler: Some([0.0, FRAC_PI_2, 0.0]),
            scale: Some([2.0, 1.0, 2.0]),
            mass_kg: Some(12_000.0),
            restitution: Some(0.12),
        },
    );
    metadata.insert(
        20,
        EntityMetadataOverride {
            parent_id: Some(10),
            rot_euler: Some([0.0, 0.25, 0.0]),
            scale: Some([1.0, 1.0, 1.0]),
            mass_kg: Some(80.0),
            restitution: Some(0.05),
        },
    );
    metadata.insert(
        30,
        EntityMetadataOverride {
            parent_id: Some(10),
            rot_euler: Some([0.0, 0.5, 0.0]),
            scale: Some([1.2, 1.2, 1.2]),
            mass_kg: Some(6.0),
            restitution: Some(0.4),
        },
    );
    // Grandchild: 40 -> 30 -> 10
    metadata.insert(
        40,
        EntityMetadataOverride {
            parent_id: Some(30),
            rot_euler: Some([0.0, -0.75, 0.0]),
            scale: Some([1.0, 1.0, 1.0]),
            mass_kg: Some(28.0),
            restitution: Some(0.22),
        },
    );

    (level, metadata)
}

fn deterministic_inputs(ticks: usize) -> Vec<InputState> {
    (0..ticks)
        .map(|i| InputState {
            forward: true,
            right: (i / 15) % 2 == 1,
            left: (i / 25) % 2 == 1,
            sprint: i % 3 != 0,
            jump: i == 12,
            ..InputState::default()
        })
        .collect()
}

fn assert_vec3_close(a: [f64; 3], b: [f64; 3], eps: f64, label: &str) {
    for i in 0..3 {
        assert!(
            (a[i] - b[i]).abs() <= eps,
            "{label}[{i}] mismatch: left={} right={} (eps={eps})",
            a[i],
            b[i]
        );
    }
}

#[test]
fn entity_round_trip_preserves_identity_kind_transform_and_hierarchy() {
    let (level, metadata) = sample_level_and_metadata();
    let opts = LevelBundleOptions::new("roundtrip_level")
        .with_entity_metadata(metadata.clone())
        .with_sim(30, FIXED_DT);

    let adapted = adapt_level_to_bundle(&level, &opts).expect("adapt should succeed");
    assert_eq!(adapted.bundle_name, "roundtrip_level");
    assert_eq!(adapted.biome, level.biome);
    assert_eq!(adapted.terrain_world_size, level.terrain_world_size);
    assert_eq!(adapted.terrain_height_scale, level.terrain_height_scale);
    assert_eq!(adapted.player_spawn, level.player_spawn);
    assert_eq!(adapted.sculpt_stamps, level.sculpt_stamps);
    assert_eq!(adapted.heightfield, level.heightfield);
    assert_eq!(adapted.entities.len(), level.entities.len());

    // Topological invariant: every parent precedes its child.
    for (idx, ent) in adapted.entities.iter().enumerate() {
        if let Some(pidx) = ent.parent_index {
            assert!(
                pidx < idx,
                "entity '{}' parent index {pidx} must precede {idx}",
                ent.name
            );
            assert_eq!(
                Some(adapted.entities[pidx].source_id),
                ent.parent_id,
                "parent_index must match parent_id"
            );
            assert_eq!(
                Some(adapted.entities[pidx].name.as_str()),
                ent.parent_name.as_deref(),
                "parent_name must match parent entity name"
            );
        } else {
            assert_eq!(ent.parent_id, None);
            assert_eq!(ent.parent_name, None);
        }
    }

    // Verify every source entity is faithfully represented in the adapted bundle.
    for src in &level.entities {
        let got = adapted
            .entity_by_id(src.id)
            .unwrap_or_else(|| panic!("missing source entity id={}", src.id));
        let meta = &metadata[&src.id];
        assert_eq!(got.name, src.name);
        assert_eq!(got.kind, src.kind);
        assert_eq!(got.parent_id, meta.parent_id);
        assert_vec3_close(
            got.world_pos,
            [src.pos[0] as f64, src.pos[1] as f64, src.pos[2] as f64],
            1.0e-6,
            &format!("{}.world_pos", src.name),
        );
        assert_vec3_close(
            got.rot_euler,
            meta.rot_euler.unwrap(),
            1.0e-6,
            &format!("{}.rot_euler", src.name),
        );
        assert_vec3_close(
            got.scale,
            meta.scale.unwrap(),
            1.0e-6,
            &format!("{}.scale", src.name),
        );
        assert_eq!(got.mass_kg, meta.mass_kg.unwrap());
        assert_eq!(got.restitution, meta.restitution.unwrap());
        assert_eq!(got.speed, src.speed);
    }

    // Run through the real game_bundle_bridge and verify round-trip back out.
    let spec = to_game_bundle_spec(&adapted);
    let tmp = TempDir::new("roundtrip");
    let mut db = AssetDb::new();
    let report = run_game_bundle_bridge(&spec, tmp.path(), &mut db)
        .expect("game_bundle_bridge should accept adapted spec");
    assert_eq!(report.entities.len(), level.entities.len());

    let loaded_level =
        PlayableLevel::load_from_path(&report.level_path).expect("reload level.bslevel");
    assert_eq!(loaded_level.biome, level.biome);
    assert_eq!(loaded_level.terrain_world_size, level.terrain_world_size);
    assert_eq!(
        loaded_level.terrain_height_scale,
        level.terrain_height_scale
    );
    assert_eq!(loaded_level.heightfield, level.heightfield);
    assert_eq!(loaded_level.sculpt_stamps, level.sculpt_stamps);
    assert_eq!(loaded_level.entities.len(), level.entities.len());

    for src in &level.entities {
        let adapted_ent = adapted.entity_by_id(src.id).unwrap();
        let rep_ent = report
            .entities
            .iter()
            .find(|e| e.name == src.name)
            .unwrap_or_else(|| panic!("missing bridge report entity '{}'", src.name));
        assert_eq!(rep_ent.kind, src.kind);
        assert_eq!(rep_ent.parent_name, adapted_ent.parent_name);
        assert_vec3_close(
            rep_ent.local_pos,
            adapted_ent.local_pos,
            1.0e-6,
            &format!("report.{}.local_pos", src.name),
        );
        assert_vec3_close(
            rep_ent.world_pos,
            [src.pos[0] as f64, src.pos[1] as f64, src.pos[2] as f64],
            1.0e-5,
            &format!("report.{}.world_pos", src.name),
        );
        assert_vec3_close(
            rep_ent.rot_euler,
            adapted_ent.rot_euler,
            1.0e-6,
            &format!("report.{}.rot_euler", src.name),
        );
        assert_vec3_close(
            rep_ent.scale,
            adapted_ent.scale,
            1.0e-6,
            &format!("report.{}.scale", src.name),
        );
        assert_eq!(rep_ent.mass_kg, adapted_ent.mass_kg);
        assert_eq!(rep_ent.restitution, adapted_ent.restitution);
        assert_eq!(rep_ent.speed, src.speed);

        let disk_ent = loaded_level
            .entities
            .iter()
            .find(|e| e.name == src.name)
            .unwrap_or_else(|| panic!("missing disk entity '{}'", src.name));
        assert_eq!(disk_ent.kind, src.kind);
        assert_vec3_close(
            [
                disk_ent.pos[0] as f64,
                disk_ent.pos[1] as f64,
                disk_ent.pos[2] as f64,
            ],
            [src.pos[0] as f64, src.pos[1] as f64, src.pos[2] as f64],
            1.0e-4,
            &format!("disk.{}.pos", src.name),
        );
        assert!((disk_ent.yaw - src.yaw).abs() <= 1.0e-5);
        assert!((disk_ent.speed - src.speed).abs() <= 1.0e-5);
    }
}

#[test]
fn adapt_level_and_editor_extracts_scene_hierarchy_and_transforms() {
    let mut editor = SceneEditor::new();
    editor.set_biome(LevelBiome::Volcanic);
    let root = editor.create_node("world_root", None, [2.0, 0.0, -3.0], 5000.0);
    let spawn = editor.create_node("runner_spawn", Some(root), [-8.0, 0.0, 10.0], 72.0);
    let crystal = editor.create_node("gem_one", Some(root), [6.0, 1.0, -4.0], 4.0);

    for (id, kind, rot_y, scale) in [
        (root, LevelEntityKind::Prop, 0.4, [1.5, 1.0, 1.5]),
        (spawn, LevelEntityKind::PlayerSpawn, 0.1, [1.0, 1.0, 1.0]),
        (crystal, LevelEntityKind::Crystal, 0.9, [1.1, 1.1, 1.1]),
    ] {
        let node = editor.nodes.get_mut(&id).unwrap();
        node.props.insert("kind".into(), kind.as_str().into());
        node.rot_euler = [0.0, rot_y, 0.0];
        node.scale = scale;
        node.restitution = 0.33;
    }

    let mut level = editor.export_playable_level("editor_scene");
    for ent in &mut level.entities {
        let wp = editor.world_position(ent.id).expect("world position");
        ent.pos = [wp[0] as f32, wp[1] as f32, wp[2] as f32];
        if ent.kind == LevelEntityKind::PlayerSpawn {
            level.player_spawn = ent.pos;
        }
    }

    let opts = LevelBundleOptions::new("editor_bundle");
    let adapted = adapt_level_and_editor(&level, &editor, &opts).expect("adapt with editor");
    let got_spawn = adapted.entity_by_id(spawn).unwrap();
    assert_eq!(got_spawn.parent_id, Some(root));
    assert_eq!(got_spawn.parent_name.as_deref(), Some("world_root"));
    assert_vec3_close(
        got_spawn.local_pos,
        [-8.0, 0.0, 10.0],
        1.0e-5,
        "spawn.local",
    );
    assert_eq!(got_spawn.mass_kg, 72.0);
    assert_eq!(got_spawn.restitution, 0.33);

    let got_root = adapted.entity_by_id(root).unwrap();
    assert_vec3_close(got_root.scale, [1.5, 1.0, 1.5], 1.0e-6, "root.scale");
}

#[test]
fn deterministic_ordering_produces_byte_identical_bundles() {
    let (level_a, metadata) = sample_level_and_metadata();
    let mut level_b = level_a.clone();
    level_b.entities.reverse();
    // Flip -0.0 / +0.0 signs on level_b to ensure signed-zero canonicalization.
    level_b.entities.last_mut().unwrap().pos[0] = -0.0;

    let opts_a = LevelBundleOptions::new("det_bundle")
        .with_entity_metadata(metadata.clone())
        .with_blocked_cells(vec![(4, 5), (2, 3), (4, 5), (1, 1)])
        .with_sim(24, FIXED_DT);
    let opts_b = LevelBundleOptions::new("det_bundle")
        .with_entity_metadata(metadata)
        .with_blocked_cells(vec![(1, 1), (4, 5), (2, 3)])
        .with_sim(24, FIXED_DT);

    let adapted_a = adapt_level_to_bundle(&level_a, &opts_a).expect("adapt A");
    let adapted_b = adapt_level_to_bundle(&level_b, &opts_b).expect("adapt B");
    assert_eq!(adapted_a, adapted_b);

    let tmp_a = TempDir::new("det_a");
    let tmp_b = TempDir::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let rep_a = run_game_bundle_bridge(&to_game_bundle_spec(&adapted_a), tmp_a.path(), &mut db_a)
        .expect("bridge A");
    let rep_b = run_game_bundle_bridge(&to_game_bundle_spec(&adapted_b), tmp_b.path(), &mut db_b)
        .expect("bridge B");

    assert_eq!(rep_a.level_sha256, rep_b.level_sha256);
    assert_eq!(rep_a.runtime_sha256, rep_b.runtime_sha256);
    assert_eq!(rep_a.input_tape_sha256, rep_b.input_tape_sha256);
    assert_eq!(rep_a.replay_report_sha256, rep_b.replay_report_sha256);
    assert_eq!(rep_a.manifest_sha256, rep_b.manifest_sha256);
    assert_eq!(
        fs::read(&rep_a.manifest_path).unwrap(),
        fs::read(&rep_b.manifest_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.level_path).unwrap(),
        fs::read(&rep_b.level_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.runtime_path).unwrap(),
        fs::read(&rep_b.runtime_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.input_tape_path).unwrap(),
        fs::read(&rep_b.input_tape_path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.replay_report_path).unwrap(),
        fs::read(&rep_b.replay_report_path).unwrap()
    );
}

#[test]
fn exact_replay_matches_double_run_and_source_level_simulation() {
    let (level, metadata) = sample_level_and_metadata();

    let inputs = deterministic_inputs(48);
    let opts = LevelBundleOptions::new("replay_bundle")
        .with_entity_metadata(metadata)
        .with_sim(inputs.len(), FIXED_DT)
        .with_input_frames(inputs.clone());
    let adapted = adapt_level_to_bundle(&level, &opts).expect("adapt");
    let spec = to_game_bundle_spec(&adapted);

    let tmp = TempDir::new("replay");
    let mut db = AssetDb::new();
    let report = run_game_bundle_bridge(&spec, tmp.path(), &mut db).expect("bridge");

    assert!(report.bit_exact_replay);
    assert_eq!(report.run_a_checksum, report.run_b_checksum);
    assert!(report.full_delta_verified);

    // Load the recorded InputTape and generated level.bslevel, then replay twice.
    let tape_text = fs::read_to_string(&report.input_tape_path).expect("read tape");
    let tape = InputTape::decode_text(&tape_text).expect("decode tape");
    let bundle_level = PlayableLevel::load_from_path(&report.level_path).expect("load level");

    let mut game_1 = PlayableGame::from_level(Some(&bundle_level), false);
    let chk_1 = tape.verify_on_game(&mut game_1).expect("replay 1");

    let mut game_2 = PlayableGame::from_level(Some(&bundle_level), false);
    let chk_2 = tape.verify_on_game(&mut game_2).expect("replay 2");

    assert_eq!(chk_1, chk_2);
    assert_eq!(chk_1, report.run_a_checksum);
    assert_eq!(
        playable_game_checksum(&game_1),
        playable_game_checksum(&game_2)
    );
    assert_eq!(game_1.world.state_checksum(), game_2.world.state_checksum());

    // Compare against simulating the source level directly (with the same canonical order).
    let mut src_game = PlayableGame::from_level(Some(&level), false);
    for frame in &inputs {
        src_game.step(frame, FIXED_DT);
    }
    assert_eq!(game_1.player_pos, src_game.player_pos);
    assert_eq!(game_1.dist_moved, src_game.dist_moved);
    assert_eq!(game_1.score(), src_game.score());
    assert_eq!(game_1.drones_moved_count(), src_game.drones_moved_count());
}

#[test]
fn blocked_cells_are_carried_through_exactly() {
    let (level, metadata) = sample_level_and_metadata();
    let input_cells = vec![(14, 15), (2, 3), (14, 15), (3, 2), (20, 21), (2, 3)];
    let expected: Vec<(usize, usize)> = input_cells
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let opts = LevelBundleOptions::new("blocked_bundle")
        .with_entity_metadata(metadata.clone())
        .with_blocked_cells(input_cells)
        .with_sim(12, FIXED_DT);
    let adapted = adapt_level_to_bundle(&level, &opts).expect("adapt");
    assert_eq!(adapted.blocked_cells, expected);

    let tmp = TempDir::new("blocked");
    let mut db = AssetDb::new();
    let report = run_game_bundle_bridge(&to_game_bundle_spec(&adapted), tmp.path(), &mut db)
        .expect("bridge");

    let runtime_bytes = fs::read(&report.runtime_path).expect("read runtime");
    let unpacked = GameRuntime::unpack_portable_bundle(&runtime_bytes).expect("unpack");

    // Prop at (0, 0) also blocks cell (16, 16) in game_bundle_bridge.
    let mut expected_runtime_blocked: BTreeSet<(usize, usize)> = expected.into_iter().collect();
    expected_runtime_blocked.insert((16, 16));

    let mut actual_runtime_blocked = BTreeSet::new();
    for r in 0..32 {
        for c in 0..32 {
            if unpacked.nav.is_blocked(c, r) {
                actual_runtime_blocked.insert((c, r));
            }
        }
    }
    assert_eq!(actual_runtime_blocked, expected_runtime_blocked);

    // Optional include_prop_cells explicitly carries the prop's cell in adapted.blocked_cells.
    let opts_with_props = LevelBundleOptions::new("blocked_props")
        .with_entity_metadata(metadata.clone())
        .with_blocked_cells(vec![(2, 3)])
        .with_prop_cells(true);
    let adapted_with_props = adapt_level_to_bundle(&level, &opts_with_props).expect("adapt props");
    assert_eq!(adapted_with_props.blocked_cells, vec![(2, 3), (16, 16)]);

    // Wall cutting off the player spawn from all goals fails closed in the bridge.
    let mut wall = Vec::new();
    for c in 0..32 {
        wall.push((c, 18));
    }
    let wall_opts = LevelBundleOptions::new("blocked_wall")
        .with_entity_metadata(metadata)
        .with_blocked_cells(wall)
        .with_sim(12, FIXED_DT);
    let wall_adapted = adapt_level_to_bundle(&level, &wall_opts).expect("adapt wall");
    assert!(matches!(
        run_game_bundle_bridge(&to_game_bundle_spec(&wall_adapted), tmp.path(), &mut db),
        Err(GameBundleError::NavUnreachable { .. })
    ));
}

#[test]
fn terrain_blocking_marks_ridge_cells_and_leaves_flat_cells_open() {
    let ncols = 17usize;
    let nrows = 17usize;
    let mut heights = vec![0.0_f32; ncols * nrows];
    for r in 0..nrows {
        heights[r * ncols + 8] = 15.0; // high steep ridge along center column
    }
    let hf = TerrainHeightfield {
        ncols,
        nrows,
        heights,
    };

    let blocked = terrain_blocked_cells(
        &hf,
        96.0,
        32,
        32,
        3.0,
        TerrainBlockingConfig {
            max_walkable_height: 8.0,
            min_walkable_normal_y: 0.85,
        },
    )
    .expect("terrain blocked cells");
    assert!(blocked.contains(&(16, 16)), "center ridge must be blocked");
    assert!(!blocked.contains(&(2, 2)), "flat corner must stay walkable");
    assert!(
        !blocked.contains(&(29, 29)),
        "flat opposite corner must stay walkable"
    );

    // adapt_level_to_bundle rejects heightfield levels because game_bundle_bridge does not
    // carry heightfields in GameBundleSpec (BSLEVEL 1 itself supports them, but the bridge drops
    // them during export).
    let (mut level, metadata) = sample_level_and_metadata();
    level.heightfield = Some(hf);
    let opts = LevelBundleOptions::new("ridge_bundle")
        .with_entity_metadata(metadata.clone())
        .with_terrain_blocking(TerrainBlockingConfig::default());
    let err = adapt_level_to_bundle(&level, &opts)
        .expect_err("must reject heightfield unsupported by game_bundle_bridge");
    assert!(
        matches!(err, LevelBundleError::Terrain(ref msg) if msg.contains("heightfield")),
        "unexpected error: {err}"
    );

    // Missing heightfield also fails closed when terrain_blocking is requested.
    level.heightfield = None;
    let err = adapt_level_to_bundle(&level, &opts).expect_err("must reject missing heightfield");
    assert!(matches!(err, LevelBundleError::Terrain(_)));
}

#[test]
fn rejects_heightfield_and_lossy_drone_speeds() {
    let (base_level, base_meta) = sample_level_and_metadata();
    let base_opts = LevelBundleOptions::new("reject_bundle").with_entity_metadata(base_meta);

    // Heightfield without terrain_blocking must also fail closed.
    let mut with_hf = base_level.clone();
    with_hf.heightfield = Some(TerrainHeightfield {
        ncols: 2,
        nrows: 2,
        heights: vec![0.0, 0.5, 0.5, 1.0],
    });
    let err = adapt_level_to_bundle(&with_hf, &base_opts)
        .expect_err("heightfield must be rejected even without terrain_blocking");
    assert!(
        matches!(err, LevelBundleError::Terrain(ref msg) if msg.contains("heightfield")),
        "unexpected error: {err}"
    );

    // PatrolDrone with speed == 0.0 (or -0.0) must fail closed.
    for zero_speed in [0.0_f32, -0.0_f32] {
        let mut zero_drone = base_level.clone();
        zero_drone.entities[3].speed = zero_speed;
        let err = adapt_level_to_bundle(&zero_drone, &base_opts)
            .expect_err("zero PatrolDrone speed must be rejected");
        assert!(
            matches!(err, LevelBundleError::Entity(ref msg) if msg.contains("PatrolDrone")),
            "unexpected error for {zero_speed}: {err}"
        );
    }

    // Speeds that change when rounded to 3 decimals by game_bundle_bridge must fail closed.
    for bad_speed in [4.12345_f32, 0.0001_f32, 4.1234_f32] {
        let mut rounded_drone = base_level.clone();
        rounded_drone.entities[3].speed = bad_speed;
        let err = adapt_level_to_bundle(&rounded_drone, &base_opts)
            .expect_err("speed requiring >3 decimals must be rejected");
        assert!(
            matches!(err, LevelBundleError::Entity(ref msg) if msg.contains("3 decimals")),
            "unexpected error for {bad_speed}: {err}"
        );
    }

    // Non-drone entity with lossy speed must also fail closed.
    let mut rounded_prop = base_level.clone();
    rounded_prop.entities[0].speed = 1.2345_f32;
    let err = adapt_level_to_bundle(&rounded_prop, &base_opts)
        .expect_err("non-drone speed requiring >3 decimals must be rejected");
    assert!(
        matches!(err, LevelBundleError::Entity(ref msg) if msg.contains("3 decimals")),
        "unexpected error: {err}"
    );

    // Exact 3-decimal PatrolDrone speed is accepted and survives bridge round-trip identically.
    let mut exact_drone = base_level.clone();
    exact_drone.entities[3].speed = 4.123_f32;
    let adapted = adapt_level_to_bundle(&exact_drone, &base_opts)
        .expect("exact 3-decimal PatrolDrone speed should be accepted");
    let spec = to_game_bundle_spec(&adapted);
    let tmp = TempDir::new("exact_speed");
    let mut db = AssetDb::new();
    let report = run_game_bundle_bridge(&spec, tmp.path(), &mut db)
        .expect("bridge should accept exact 3-decimal speed");
    let rep_drone = report
        .entities
        .iter()
        .find(|e| e.name == "patrol_drone_1")
        .expect("drone in report");
    assert_eq!(rep_drone.speed, 4.123_f32);
    let loaded = PlayableLevel::load_from_path(&report.level_path).expect("reload level");
    let disk_drone = loaded
        .entities
        .iter()
        .find(|e| e.name == "patrol_drone_1")
        .expect("drone on disk");
    assert_eq!(disk_drone.speed, 4.123_f32);
}

#[test]
fn validation_fails_closed_with_descriptive_errors() {
    let (base_level, base_meta) = sample_level_and_metadata();
    let base_opts = LevelBundleOptions::new("valid_bundle").with_entity_metadata(base_meta.clone());

    // Invalid bundle names.
    for bad in ["", "bad name", "../escape", "CON"] {
        let mut opts = base_opts.clone();
        opts.bundle_name = bad.into();
        let err = adapt_level_to_bundle(&base_level, &opts).expect_err("bad bundle name");
        assert!(matches!(err, LevelBundleError::BundleName(_)), "{err}");
    }

    // Duplicate entity id.
    let mut dup_id = base_level.clone();
    dup_id.entities[1].id = dup_id.entities[0].id;
    assert!(matches!(
        adapt_level_to_bundle(&dup_id, &LevelBundleOptions::new("dup_id")),
        Err(LevelBundleError::Entity(_))
    ));

    // Duplicate entity name.
    let mut dup_name = base_level.clone();
    dup_name.entities[1].name = dup_name.entities[0].name.clone();
    assert!(matches!(
        adapt_level_to_bundle(&dup_name, &LevelBundleOptions::new("dup_name")),
        Err(LevelBundleError::Entity(_))
    ));

    // Missing PlayerSpawn.
    let mut no_spawn = base_level.clone();
    no_spawn
        .entities
        .retain(|e| e.kind != LevelEntityKind::PlayerSpawn);
    assert!(matches!(
        adapt_level_to_bundle(&no_spawn, &LevelBundleOptions::new("no_spawn")),
        Err(LevelBundleError::Spawn(_))
    ));

    // Multiple PlayerSpawns.
    let mut two_spawns = base_level.clone();
    two_spawns.entities[2].kind = LevelEntityKind::PlayerSpawn;
    assert!(matches!(
        adapt_level_to_bundle(&two_spawns, &LevelBundleOptions::new("two_spawns")),
        Err(LevelBundleError::Spawn(_))
    ));

    // Spawn position mismatch vs level.player_spawn.
    let mut bad_spawn = base_level.clone();
    bad_spawn.player_spawn = [5.0, 0.0, 5.0];
    assert!(matches!(
        adapt_level_to_bundle(&bad_spawn, &LevelBundleOptions::new("bad_spawn")),
        Err(LevelBundleError::Spawn(_))
    ));

    // Out-of-bounds entity position.
    let mut oob_ent = base_level.clone();
    oob_ent.entities[2].pos = [90.0, 0.0, 0.0];
    assert!(matches!(
        adapt_level_to_bundle(&oob_ent, &LevelBundleOptions::new("oob_ent")),
        Err(LevelBundleError::Entity(_))
    ));

    // Self-parenting hierarchy.
    let mut self_parent = BTreeMap::new();
    self_parent.insert(10, Some(10));
    let opts = LevelBundleOptions::new("self_parent").with_parent_map(self_parent);
    assert!(matches!(
        adapt_level_to_bundle(&base_level, &opts),
        Err(LevelBundleError::Hierarchy(_))
    ));

    // Dangling parent reference.
    let mut dangling = BTreeMap::new();
    dangling.insert(20, Some(999));
    let opts = LevelBundleOptions::new("dangling").with_parent_map(dangling);
    assert!(matches!(
        adapt_level_to_bundle(&base_level, &opts),
        Err(LevelBundleError::Hierarchy(_))
    ));

    // 3-node hierarchy cycle: 10 -> 30 -> 40 -> 10.
    let mut cycle = BTreeMap::new();
    cycle.insert(10, Some(40));
    cycle.insert(30, Some(10));
    cycle.insert(40, Some(30));
    let opts = LevelBundleOptions::new("cycle").with_parent_map(cycle);
    assert!(matches!(
        adapt_level_to_bundle(&base_level, &opts),
        Err(LevelBundleError::Hierarchy(_))
    ));

    // Invalid scale / mass / restitution overrides.
    for bad_meta in [
        EntityMetadataOverride {
            scale: Some([0.0, 1.0, 1.0]),
            ..Default::default()
        },
        EntityMetadataOverride {
            mass_kg: Some(-1.0),
            ..Default::default()
        },
        EntityMetadataOverride {
            restitution: Some(1.5),
            ..Default::default()
        },
    ] {
        let mut meta = BTreeMap::new();
        meta.insert(20, bad_meta);
        let opts = LevelBundleOptions::new("bad_meta").with_entity_metadata(meta);
        assert!(matches!(
            adapt_level_to_bundle(&base_level, &opts),
            Err(LevelBundleError::Entity(_))
        ));
    }

    // Out-of-bounds blocked cell.
    assert!(matches!(
        canonical_blocked_cells(&[(32, 0)], 32, 32),
        Err(LevelBundleError::NavConfig(_))
    ));

    // Invalid simulation config.
    let bad_sim = base_opts.clone().with_sim(0, FIXED_DT);
    assert!(matches!(
        adapt_level_to_bundle(&base_level, &bad_sim),
        Err(LevelBundleError::SimulationConfig(_))
    ));

    let bad_frames = base_opts
        .clone()
        .with_sim(4, FIXED_DT)
        .with_input_frames(vec![InputState::default(); 2]);
    assert!(matches!(
        adapt_level_to_bundle(&base_level, &bad_frames),
        Err(LevelBundleError::SimulationConfig(_))
    ));

    // Level entity missing from SceneEditor fails closed.
    let empty_editor = SceneEditor::new();
    assert!(matches!(
        adapt_level_and_editor(
            &base_level,
            &empty_editor,
            &LevelBundleOptions::new("missing")
        ),
        Err(LevelBundleError::Hierarchy(_))
    ));
}
