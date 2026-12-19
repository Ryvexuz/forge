use agent_api::level_brief::{Edit, LevelPlan, Object};
use agent_api::{
    AgentCommand, AgentError, AgentSession, BriefExecutionReport, BuiltLevel, CommandKind,
    PermissionScope, PolicyBudget, compile_plan_to_playable_level, decode_command_log_json,
    encode_command_log_json, execute_brief_to_playable_level,
};
use live_link::{LevelBiome, LevelEntityKind, PlayableLevel};

const COURSE: &str = "Create Alder Path
Start at 2 18
Line 4 crystals from 2 12 to 2 -6
Move crystal-2 to 2 5
Hill at -4 6 radius 3.5 height 2.25
Place prop lantern at 8 -4
Paint hero 0c8e33
Sprint after 2
Play forward for 70 ticks
Play sprint for 150 ticks";

fn spawn_cmd(id: &str, pos: [f64; 3], scale: [f64; 3], material: Option<&str>) -> AgentCommand {
    AgentCommand {
        kind: CommandKind::SpawnBox,
        entity_id: id.into(),
        pos,
        scale,
        material: material.map(str::to_string),
    }
}

fn marker_cmd(kind: CommandKind, id: &str, pos: [f64; 3]) -> AgentCommand {
    AgentCommand {
        kind,
        entity_id: id.into(),
        pos,
        scale: [0.0, 0.0, 0.0],
        material: None,
    }
}

fn minimal_plan(edits: Vec<Edit>) -> LevelPlan {
    LevelPlan {
        title: "Test Arena".into(),
        edits,
        hero: [48, 170, 187],
        sprint_after: 1,
        controls: "10 W\n".into(),
    }
}

#[test]
fn brief_executes_to_playable_level_and_round_trips_bslevel_1() {
    let budget = PolicyBudget::default();
    let report: BriefExecutionReport = execute_brief_to_playable_level(
        COURSE,
        PermissionScope::SceneMutate,
        &budget,
        LevelBiome::Forest,
        100.0,
        12.0,
    )
    .expect("brief should execute into playable level");

    // 1 Create + 1 Start + 4 crystals + 1 Move + 1 Hill + 1 Place prop + 1 Paint + 1 Sprint + 2 Play = 13
    assert_eq!(report.command_cost, 13);
    assert_eq!(report.plan.title, "Alder Path");
    assert_eq!(report.level.version, 1);
    assert_eq!(report.level.name, "Alder Path");
    assert_eq!(report.level.biome, LevelBiome::Forest);
    assert_eq!(report.level.terrain_world_size, 100.0);
    assert_eq!(report.level.terrain_height_scale, 12.0);
    assert_eq!(report.level.player_spawn, [2.0, 0.0, 18.0]);
    assert_eq!(report.level.entities.len(), 6);
    assert_eq!(report.level.sculpt_stamps.len(), 1);
    assert!(report.bslevel_text.starts_with("BSLEVEL 1\n"));

    // Sequential IDs start at 1
    let ids: Vec<u64> = report.level.entities.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);

    // Round-trip via BSLEVEL 1 text parser
    let parsed =
        PlayableLevel::from_text(&report.bslevel_text).expect("BSLEVEL 1 text must parse cleanly");
    assert_eq!(parsed, report.level);
}

#[test]
fn edit_move_updates_crystal_and_spawn_and_rejects_unknown_target() {
    let plan = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [1.0, 2.0]),
        Edit::Place(Object::Crystal, "crystal-1".into(), [5.0, -3.0]),
        Edit::Move("crystal-1".into(), [10.0, -8.0]),
        Edit::Move("start".into(), [-4.0, 6.0]),
    ]);

    let level = compile_plan_to_playable_level(&plan, LevelBiome::Alpine, 64.0, 8.0)
        .expect("valid moves should compile");

    let spawn = level
        .entities
        .iter()
        .find(|e| e.name == "start")
        .expect("spawn entity present");
    assert_eq!(spawn.kind, LevelEntityKind::PlayerSpawn);
    assert_eq!(spawn.pos, [-4.0, 0.0, 6.0]);
    assert_eq!(level.player_spawn, [-4.0, 0.0, 6.0]);

    let crystal = level
        .entities
        .iter()
        .find(|e| e.name == "crystal-1")
        .expect("crystal entity present");
    assert_eq!(crystal.kind, LevelEntityKind::Crystal);
    assert_eq!(crystal.pos, [10.0, 0.0, -8.0]);

    let unknown_plan = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Move("missing-prop".into(), [1.0, 1.0]),
    ]);
    let err = compile_plan_to_playable_level(&unknown_plan, LevelBiome::Alpine, 64.0, 8.0)
        .expect_err("unknown move target must fail");
    assert!(
        matches!(err, AgentError::UnknownEntity(ref name) if name == "missing-prop"),
        "unexpected error: {err:?}"
    );
}

#[test]
fn edit_hill_emits_sculpt_stamp_with_expected_geometry() {
    let plan = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Hill([-12.5, 7.25], 4.5, 3.75),
        Edit::Hill([2.0, -3.0], 1.25, 0.5),
    ]);

    let level = compile_plan_to_playable_level(&plan, LevelBiome::Volcanic, 80.0, 10.0)
        .expect("hills should compile");

    assert_eq!(level.sculpt_stamps.len(), 2);
    assert_eq!(level.sculpt_stamps[0].center, [-12.5, 0.0, 7.25]);
    assert_eq!(level.sculpt_stamps[0].radius, 4.5);
    assert_eq!(level.sculpt_stamps[0].delta_y, 3.75);
    assert_eq!(level.sculpt_stamps[1].center, [2.0, 0.0, -3.0]);
    assert_eq!(level.sculpt_stamps[1].radius, 1.25);
    assert_eq!(level.sculpt_stamps[1].delta_y, 0.5);
}

#[test]
fn compile_plan_rejects_invalid_inputs_and_edge_cases() {
    let base = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Place(Object::Crystal, "c1".into(), [2.0, 2.0]),
    ]);

    // Invalid world_size / height_scale
    for ws in [0.0_f32, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let err = compile_plan_to_playable_level(&base, LevelBiome::Alpine, ws, 5.0).unwrap_err();
        assert!(matches!(err, AgentError::ValidationFailed(_)), "ws={ws}: {err:?}");
    }
    for hs in [-0.1_f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let err = compile_plan_to_playable_level(&base, LevelBiome::Alpine, 50.0, hs).unwrap_err();
        assert!(matches!(err, AgentError::ValidationFailed(_)), "hs={hs}: {err:?}");
    }

    // height_scale == 0.0 is allowed (flat world)
    assert!(compile_plan_to_playable_level(&base, LevelBiome::Alpine, 50.0, 0.0).is_ok());

    // Out-of-bounds positions (world_size=20 => [-10, 10])
    for pos in [[-10.01, 0.0], [10.01, 0.0], [0.0, -10.01], [0.0, 10.01]] {
        let p = minimal_plan(vec![
            Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
            Edit::Place(Object::Prop, "edge".into(), pos),
        ]);
        let err = compile_plan_to_playable_level(&p, LevelBiome::Alpine, 20.0, 5.0).unwrap_err();
        assert!(matches!(err, AgentError::ValidationFailed(_)), "pos={pos:?}: {err:?}");
    }
    // Move out of bounds
    let move_oob = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Move("start".into(), [11.0, 0.0]),
    ]);
    assert!(matches!(
        compile_plan_to_playable_level(&move_oob, LevelBiome::Alpine, 20.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));
    // Hill out of bounds
    let hill_oob = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Hill([0.0, -11.0], 1.0, 1.0),
    ]);
    assert!(matches!(
        compile_plan_to_playable_level(&hill_oob, LevelBiome::Alpine, 20.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));

    // Duplicate entity names
    let dup = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Place(Object::Crystal, "gem".into(), [1.0, 0.0]),
        Edit::Place(Object::Prop, "gem".into(), [2.0, 0.0]),
    ]);
    assert!(matches!(
        compile_plan_to_playable_level(&dup, LevelBiome::Alpine, 50.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));

    // Duplicate spawn
    let dup_spawn = minimal_plan(vec![
        Edit::Place(Object::Spawn, "s1".into(), [0.0, 0.0]),
        Edit::Place(Object::Spawn, "s2".into(), [1.0, 0.0]),
    ]);
    assert!(matches!(
        compile_plan_to_playable_level(&dup_spawn, LevelBiome::Alpine, 50.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));

    // Missing spawn
    let no_spawn = minimal_plan(vec![Edit::Place(Object::Crystal, "c1".into(), [1.0, 0.0])]);
    assert!(matches!(
        compile_plan_to_playable_level(&no_spawn, LevelBiome::Alpine, 50.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));

    // NaN / Inf coordinates and f64 -> f32 overflow to infinity
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e39_f64, -1e39_f64] {
        let p = minimal_plan(vec![
            Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
            Edit::Place(Object::Crystal, "c1".into(), [bad, 0.0]),
        ]);
        let err = compile_plan_to_playable_level(&p, LevelBiome::Alpine, 50.0, 5.0).unwrap_err();
        match &err {
            AgentError::ValidationFailed(msg) if bad.abs() == 1e39_f64 => {
                assert!(
                    msg.contains("overflows f32"),
                    "expected f32 overflow error for {bad}, got: {msg}"
                );
            }
            AgentError::ValidationFailed(_) => {}
            other => panic!("unexpected error for bad={bad}: {other:?}"),
        }
    }

    // Hill invalid radius / height
    for (r, h) in [
        (0.0, 1.0),
        (-1.0, 1.0),
        (f32::NAN, 1.0),
        (f32::INFINITY, 1.0),
        (1.0, 0.0),
        (1.0, -1.0),
        (1.0, f32::NAN),
        (1.0, f32::INFINITY),
    ] {
        let p = minimal_plan(vec![
            Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
            Edit::Hill([0.0, 0.0], r, h),
        ]);
        assert!(
            matches!(
                compile_plan_to_playable_level(&p, LevelBiome::Alpine, 50.0, 5.0),
                Err(AgentError::ValidationFailed(_))
            ),
            "expected failure for hill r={r}, h={h}"
        );
    }

    // Invalid entity names and invalid title
    for bad_name in ["", "a,b", "a\nb", "a\rb", "a\0b"] {
        let p = minimal_plan(vec![
            Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
            Edit::Place(Object::Prop, bad_name.into(), [1.0, 1.0]),
        ]);
        assert!(
            matches!(
                compile_plan_to_playable_level(&p, LevelBiome::Alpine, 50.0, 5.0),
                Err(AgentError::ValidationFailed(_))
            ),
            "expected failure for entity name {bad_name:?}"
        );
    }
    let long_name = "x".repeat(129);
    let long_plan = minimal_plan(vec![
        Edit::Place(Object::Spawn, "start".into(), [0.0, 0.0]),
        Edit::Place(Object::Prop, long_name, [1.0, 1.0]),
    ]);
    assert!(matches!(
        compile_plan_to_playable_level(&long_plan, LevelBiome::Alpine, 50.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));
    let mut bad_title = base.clone();
    bad_title.title = "bad,title".into();
    assert!(matches!(
        compile_plan_to_playable_level(&bad_title, LevelBiome::Alpine, 50.0, 5.0),
        Err(AgentError::ValidationFailed(_))
    ));
}

#[test]
fn execute_brief_maps_scope_denial_and_budget_exceeded() {
    let budget = PolicyBudget::default();
    for scope in [
        PermissionScope::ReadOnly,
        PermissionScope::Compute,
        PermissionScope::Destructive,
    ] {
        let err = execute_brief_to_playable_level(
            COURSE,
            scope,
            &budget,
            LevelBiome::Alpine,
            100.0,
            10.0,
        )
        .unwrap_err();
        assert!(matches!(err, AgentError::PolicyDenied(_)), "scope={scope:?}: {err:?}");
    }

    let mut denied = PolicyBudget::default();
    denied.denied_commands.insert("hill".into());
    let err = execute_brief_to_playable_level(
        COURSE,
        PermissionScope::SceneMutate,
        &denied,
        LevelBiome::Alpine,
        100.0,
        10.0,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::PolicyDenied(_)), "got {err:?}");

    let short = PolicyBudget {
        max_commands: 5,
        ..Default::default()
    };
    let err = execute_brief_to_playable_level(
        COURSE,
        PermissionScope::SceneMutate,
        &short,
        LevelBiome::Alpine,
        100.0,
        10.0,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::BudgetExceeded(_)), "got {err:?}");
}

#[test]
fn json_command_log_round_trips_deterministically_and_rejects_invalid_payloads() {
    let commands = vec![
        spawn_cmd("floor", [0.0, -0.5, 0.0], [10.0, 1.0, 10.0], Some("Al-6061-T6")),
        marker_cmd(CommandKind::PlaceSpawn, "spawn", [-4.0, 0.5, 0.0]),
        marker_cmd(CommandKind::PlaceGoal, "goal", [4.0, 0.5, 0.0]),
        AgentCommand {
            kind: CommandKind::AssignMaterial,
            entity_id: "floor".into(),
            pos: [0.0, 0.0, 0.0],
            scale: [0.0, 0.0, 0.0],
            material: Some("ASTM-A36-Steel".into()),
        },
        marker_cmd(CommandKind::RemoveEntity, "floor", [0.0, 0.0, 0.0]),
    ];

    let json_a = encode_command_log_json(&commands).expect("encode succeeds");
    let json_b = encode_command_log_json(&commands).expect("second encode succeeds");
    assert_eq!(json_a, json_b, "canonical JSON must be deterministic");
    assert!(json_a.contains("\"schema_version\":\"v1\""));

    let decoded = decode_command_log_json(&json_a).expect("decode succeeds");
    assert_eq!(decoded, commands);

    // Unknown top-level field
    let err = decode_command_log_json(r#"{"schema_version":"v1","commands":[],"extra":1}"#)
        .unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");

    // Unknown entry field
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","commands":[{"kind":"SpawnBox","entity_id":"a","pos":[0,0,0],"scale":[1,1,1],"material":null,"extra":true}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");

    // Wrong schema_version
    let err = decode_command_log_json(r#"{"schema_version":"v2","commands":[]}"#).unwrap_err();
    assert!(
        matches!(err, AgentError::UnsupportedSchemaVersion(ref v) if v == "v2"),
        "got {err:?}"
    );

    // Missing schema_version
    let err = decode_command_log_json(r#"{"commands":[]}"#).unwrap_err();
    assert!(matches!(err, AgentError::SerializationError(_)), "got {err:?}");

    // Duplicate key rejected
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","schema_version":"v1","commands":[]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::SerializationError(_)), "got {err:?}");

    // Invalid kind
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","commands":[{"kind":"Teleport","entity_id":"a","pos":[0,0,0],"scale":[1,1,1],"material":null}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");

    // Blank entity_id
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","commands":[{"kind":"SpawnBox","entity_id":"   ","pos":[0,0,0],"scale":[1,1,1],"material":null}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");

    // Non-positive SpawnBox scale
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","commands":[{"kind":"SpawnBox","entity_id":"a","pos":[0,0,0],"scale":[1,0,1],"material":null}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");

    // Encode rejects non-finite pos/scale and blank entity_id
    for bad_cmd in [
        spawn_cmd("  ", [0.0; 3], [1.0; 3], None),
        spawn_cmd("a", [f64::NAN, 0.0, 0.0], [1.0; 3], None),
        spawn_cmd("a", [0.0, f64::INFINITY, 0.0], [1.0; 3], None),
        spawn_cmd("a", [0.0; 3], [1.0, f64::NAN, 1.0], None),
        spawn_cmd("a", [0.0; 3], [1.0, f64::NEG_INFINITY, 1.0], None),
        spawn_cmd("a", [0.0; 3], [1.0, -1.0, 1.0], None),
    ] {
        assert!(
            matches!(
                encode_command_log_json(std::slice::from_ref(&bad_cmd)),
                Err(AgentError::ValidationFailed(_))
            ),
            "expected encode failure for {bad_cmd:?}"
        );
    }

    // Overflowing JSON literal (becomes f64::INFINITY or parse error)
    let err = decode_command_log_json(
        r#"{"schema_version":"v1","commands":[{"kind":"SpawnBox","entity_id":"a","pos":[1e400,0,0],"scale":[1,1,1],"material":null}]}"#,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            AgentError::ValidationFailed(_) | AgentError::SerializationError(_)
        ),
        "got {err:?}"
    );
}

#[test]
fn apply_batch_atomic_rolls_back_all_state_on_mid_batch_error() {
    // Baseline session with 2 entities, spawn, goal, and 4 commands used.
    let budget = PolicyBudget {
        max_commands: 6,
        max_entities: 5,
        allow_destructive: false,
        ..Default::default()
    };
    let mut sess = AgentSession::new(budget);
    sess.apply(spawn_cmd("base_box", [0.0, 0.0, 0.0], [2.0, 1.0, 2.0], None))
        .unwrap();
    sess.apply(marker_cmd(CommandKind::PlaceSpawn, "spawn", [-5.0, 0.5, 0.0]))
        .unwrap();
    sess.apply(marker_cmd(CommandKind::PlaceGoal, "goal", [5.0, 0.5, 0.0]))
        .unwrap();

    let entities_before = sess.entities().clone();
    let log_before = sess.command_log();
    let level_before = sess.snapshot_level("before").unwrap();
    let assets_before = sess.doc.db.asset_count();

    // Case 1: mid-batch max_entities BudgetExceeded (first SpawnBox + PlaceSpawn + PlaceGoal mutate state before overflow_box hits max_entities=4)
    sess.budget.max_commands = 10;
    sess.budget.max_entities = 4;
    let batch_over_entities = vec![
        spawn_cmd("temp_box", [1.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
        marker_cmd(CommandKind::PlaceSpawn, "spawn", [20.0, 0.0, 0.0]),
        marker_cmd(CommandKind::PlaceGoal, "goal", [30.0, 0.0, 0.0]),
        spawn_cmd("overflow_box", [2.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
    ];
    let err = sess.apply_batch_atomic(&batch_over_entities).unwrap_err();
    assert!(matches!(err, AgentError::BudgetExceeded(_)), "got {err:?}");

    assert_eq!(sess.entities(), &entities_before);
    assert_eq!(sess.command_log(), log_before);
    assert_eq!(sess.doc.db.asset_count(), assets_before);
    assert_eq!(sess.snapshot_level("before").unwrap(), level_before);

    // Case 2: mid-batch UnknownEntity after mutating entity, spawn, goal, and AssetDb
    let batch_unknown = vec![
        spawn_cmd("temp_box_2", [3.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
        marker_cmd(CommandKind::PlaceSpawn, "spawn", [9.0, 0.0, 0.0]),
        marker_cmd(CommandKind::PlaceGoal, "goal", [15.0, 0.0, 0.0]),
        AgentCommand {
            kind: CommandKind::AssignMaterial,
            entity_id: "does_not_exist".into(),
            pos: [0.0; 3],
            scale: [0.0; 3],
            material: Some("Al-6061-T6".into()),
        },
    ];
    let err = sess.apply_batch_atomic(&batch_unknown).unwrap_err();
    assert!(
        matches!(err, AgentError::UnknownEntity(ref id) if id == "does_not_exist"),
        "got {err:?}"
    );
    assert_eq!(sess.entities(), &entities_before);
    assert_eq!(sess.command_log(), log_before);
    assert_eq!(sess.doc.db.asset_count(), assets_before);
    assert_eq!(sess.snapshot_level("before").unwrap(), level_before);

    // Case 3: mid-batch invalid command (non-finite pos) fails upfront with zero side effects
    let batch_invalid = vec![
        spawn_cmd("temp_box_3", [4.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
        spawn_cmd("bad_box", [f64::NAN, 0.0, 0.0], [1.0, 1.0, 1.0], None),
    ];
    let err = sess.apply_batch_atomic(&batch_invalid).unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(_)), "got {err:?}");
    assert_eq!(sess.entities(), &entities_before);
    assert_eq!(sess.command_log(), log_before);
    assert_eq!(sess.doc.db.asset_count(), assets_before);

    // Case 4: max_commands budget check rejects entire batch atomically
    sess.budget.max_commands = 4; // 3 already used, only 1 slot left
    let batch_over_cmds = vec![
        spawn_cmd("one", [1.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
        spawn_cmd("two", [2.0, 0.0, 0.0], [1.0, 1.0, 1.0], None),
    ];
    let err = sess.apply_batch_atomic(&batch_over_cmds).unwrap_err();
    assert!(matches!(err, AgentError::BudgetExceeded(_)), "got {err:?}");
    assert_eq!(sess.entities(), &entities_before);
    assert_eq!(sess.command_log(), log_before);
    assert_eq!(sess.doc.db.asset_count(), assets_before);

    // Verify commands_used stayed at exactly 3: 1 command succeeds, next hits BudgetExceeded.
    let applied = sess
        .apply_batch_atomic(&[spawn_cmd("fits", [1.0, 0.0, 0.0], [1.0, 1.0, 1.0], None)])
        .expect("exact remaining command slot should succeed");
    assert_eq!(applied, 1);
    let err = sess
        .apply_batch_atomic(&[spawn_cmd("over", [2.0, 0.0, 0.0], [1.0, 1.0, 1.0], None)])
        .unwrap_err();
    assert!(matches!(err, AgentError::BudgetExceeded(_)), "got {err:?}");
}

#[test]
fn session_export_and_replay_command_log_json_round_trip_and_rollback() {
    let mut source = AgentSession::new(PolicyBudget::default());
    let lvl_source = source
        .build_level_from_brief("aluminum course with 3 platforms")
        .unwrap();
    let exported = source
        .export_command_log_json()
        .expect("export command log JSON");
    assert!(exported.contains("\"schema_version\":\"v1\""));

    let mut target = AgentSession::new(PolicyBudget::default());
    let count = target
        .replay_command_log_json(&exported)
        .expect("replay succeeds");
    assert_eq!(count, source.command_log().len());
    assert_eq!(
        target
            .snapshot_level("aluminum course with 3 platforms")
            .unwrap(),
        lvl_source
    );

    // Snapshot target state, then replay a valid JSON log that fails mid-batch
    let entities_before = target.entities().clone();
    let log_before = target.command_log();
    let assets_before = target.doc.db.asset_count();
    let level_before = target
        .snapshot_level("aluminum course with 3 platforms")
        .unwrap();

    let failing_log = encode_command_log_json(&[
        spawn_cmd("ghost_box", [9.0, 1.0, 0.0], [1.0, 1.0, 1.0], None),
        marker_cmd(CommandKind::PlaceSpawn, "player_spawn", [99.0, 0.0, 0.0]),
        AgentCommand {
            kind: CommandKind::AssignMaterial,
            entity_id: "missing_id".into(),
            pos: [0.0; 3],
            scale: [0.0; 3],
            material: Some("Al-6061-T6".into()),
        },
    ])
    .unwrap();

    let err = target.replay_command_log_json(&failing_log).unwrap_err();
    assert!(
        matches!(err, AgentError::UnknownEntity(ref id) if id == "missing_id"),
        "got {err:?}"
    );
    assert_eq!(target.entities(), &entities_before);
    assert_eq!(target.command_log(), log_before);
    assert_eq!(target.doc.db.asset_count(), assets_before);
    assert_eq!(
        target
            .snapshot_level("aluminum course with 3 platforms")
            .unwrap(),
        level_before
    );
}

#[test]
fn validate_built_level_accepts_valid_and_rejects_all_corrupt_cases() {
    let mut sess = AgentSession::new(PolicyBudget::default());
    let valid: BuiltLevel = sess
        .build_level_from_brief("steel arena with 2 platforms")
        .unwrap();
    AgentSession::validate_built_level(&valid).expect("valid BuiltLevel passes");

    // NaN / Inf spawn & goal
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut lvl = valid.clone();
        lvl.spawn_pos[0] = bad;
        assert!(matches!(
            AgentSession::validate_built_level(&lvl),
            Err(AgentError::ValidationFailed(_))
        ));

        let mut lvl = valid.clone();
        lvl.goal_pos[2] = bad;
        assert!(matches!(
            AgentSession::validate_built_level(&lvl),
            Err(AgentError::ValidationFailed(_))
        ));
    }

    // Separation < 1.0
    let mut close = valid.clone();
    close.spawn_pos = [0.0, 0.0, 0.0];
    close.goal_pos = [0.99, 0.0, 0.0];
    assert!(matches!(
        AgentSession::validate_built_level(&close),
        Err(AgentError::ValidationFailed(_))
    ));

    // Exact separation == 1.0 passes
    let mut exact = valid.clone();
    exact.spawn_pos = [0.0, 0.0, 0.0];
    exact.goal_pos = [1.0, 0.0, 0.0];
    assert!(AgentSession::validate_built_level(&exact).is_ok());

    // Blank entity ID
    let mut blank_id = valid.clone();
    blank_id.entities[0].id = "   ".into();
    assert!(matches!(
        AgentSession::validate_built_level(&blank_id),
        Err(AgentError::ValidationFailed(_))
    ));

    // Duplicate entity ID
    let mut dup_id = valid.clone();
    dup_id.entities[1].id = dup_id.entities[0].id.clone();
    assert!(matches!(
        AgentSession::validate_built_level(&dup_id),
        Err(AgentError::ValidationFailed(_))
    ));

    // Non-finite entity pos
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut lvl = valid.clone();
        lvl.entities[0].pos[1] = bad;
        assert!(matches!(
            AgentSession::validate_built_level(&lvl),
            Err(AgentError::ValidationFailed(_))
        ));
    }

    // Non-finite or non-positive entity scale
    for bad in [0.0, -0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut lvl = valid.clone();
        lvl.entities[0].scale[2] = bad;
        assert!(matches!(
            AgentSession::validate_built_level(&lvl),
            Err(AgentError::ValidationFailed(_))
        ));
    }
}
