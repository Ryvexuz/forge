//! IW5-F: Integration tests for the coupled rigid-body + soft-body physics sandbox bridge.

use desktop_studio::physics_sandbox_bridge;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::parse_json;
use live_link::level::{LevelEntityKind, PlayableLevel};
use physics_sandbox_bridge::{
    MAX_CLOTH_GRID_N, MAX_RIGID_BODY_COUNT, MAX_SANDBOX_DT_SEC, MAX_SANDBOX_GRAVITY_ABS,
    MAX_SANDBOX_STEPS, MAX_SCENE_NAME_LEN, MIN_CLOTH_GRID_N, MIN_RIGID_BODY_COUNT,
    MIN_SANDBOX_DT_SEC, MIN_SANDBOX_STEPS, PhysicsSandboxConfig, run_physics_sandbox,
    sandbox_report_uri,
};

#[test]
fn coupled_sandbox_is_deterministic_finite_and_publishes_to_asset_db() {
    let cfg = PhysicsSandboxConfig {
        scene_name: "coupled_drop_v1".to_owned(),
        steps: 30,
        dt_sec: 1.0 / 60.0,
        gravity_y: -9.81,
        rigid_body_count: 3,
        cloth_grid_n: 6,
    };

    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let report_a = run_physics_sandbox(&cfg, &mut db_a).expect("first sandbox run succeeds");
    let report_b = run_physics_sandbox(&cfg, &mut db_b).expect("second sandbox run succeeds");

    // Bit-exact replay digest and canonical JSON across two independent runs.
    assert_eq!(report_a.replay_sha256.len(), 64);
    assert_eq!(
        report_a.replay_sha256, report_b.replay_sha256,
        "replay SHA-256 must be bit-exact identical across independent runs"
    );
    assert_eq!(
        report_a.report_json, report_b.report_json,
        "canonical JSON payload must be bit-exact identical across independent runs"
    );

    // Actual gravity displacement for both rigid bodies and soft-body cloth.
    assert_eq!(report_a.steps_executed, cfg.steps);
    assert_eq!(report_a.telemetry.len(), cfg.steps);
    assert!(
        report_a.final_rigid_mean_y < report_a.initial_rigid_mean_y - 0.1,
        "rigid bodies should fall under gravity: init={} final={}",
        report_a.initial_rigid_mean_y,
        report_a.final_rigid_mean_y
    );
    assert!(
        report_a.final_soft_centroid_y < report_a.initial_soft_centroid_y - 0.01,
        "soft-body cloth centroid should displace downward under gravity: init={} final={}",
        report_a.initial_soft_centroid_y,
        report_a.final_soft_centroid_y
    );

    // Per-step finiteness, monotonic time, and energy sanity.
    let mut prev_t = 0.0_f64;
    for step in &report_a.telemetry {
        assert!(step.sim_time_sec > prev_t);
        prev_t = step.sim_time_sec;
        assert!(step.rigid_kinetic_energy.is_finite() && step.rigid_kinetic_energy >= 0.0);
        assert!(step.rigid_potential_energy.is_finite());
        assert!(step.soft_kinetic_energy.is_finite() && step.soft_kinetic_energy >= 0.0);
        assert!(step.soft_potential_energy.is_finite());
        assert!(step.soft_solver_initial_energy.is_finite());
        assert!(step.soft_solver_final_energy.is_finite());
        assert!(step.soft_max_penetration.is_finite() && step.soft_max_penetration >= 0.0);
        assert!(step.total_energy.is_finite());
        for axis in 0..3 {
            assert!(step.soft_centroid[axis].is_finite());
            assert!(step.soft_aabb_min[axis].is_finite());
            assert!(step.soft_aabb_max[axis].is_finite());
            assert!(step.soft_aabb_min[axis] <= step.soft_aabb_max[axis]);
        }
        assert_eq!(step.rigid_bodies.len(), cfg.rigid_body_count);
        for rb in &step.rigid_bodies {
            assert!(rb.position.iter().all(|v| v.is_finite()));
            assert!(rb.linear_velocity.iter().all(|v| v.is_finite()));
            assert!(rb.angular_velocity.iter().all(|v| v.is_finite()));
            assert!(rb.orientation.iter().all(|v| v.is_finite()));
        }
    }

    // Valid LevelEntity snapshot covering rigid bodies and 5 soft-body anchors.
    assert_eq!(report_a.entities.len(), cfg.rigid_body_count + 5);
    assert!(report_a.entities.iter().all(|e| {
        e.kind == LevelEntityKind::Prop
            && e.pos.iter().all(|c| c.is_finite())
            && e.yaw.is_finite()
            && e.speed.is_finite()
            && e.speed >= 0.0
    }));
    let mut level = PlayableLevel::new(&cfg.scene_name);
    level.entities = report_a.entities.clone();
    level
        .validate()
        .expect("exported entities form a valid PlayableLevel");
    let text = level
        .to_text()
        .expect("BSLEVEL text serialization succeeds");
    let roundtrip = PlayableLevel::from_text(&text).expect("BSLEVEL text roundtrip succeeds");
    assert_eq!(roundtrip.entities.len(), report_a.entities.len());

    // Published AssetDb record matches canonical JSON and metadata.
    let expected_uri = sandbox_report_uri(&cfg.scene_name);
    assert_eq!(
        expected_uri,
        "physics://sandbox/coupled_drop_v1/report.json"
    );
    assert_eq!(report_a.asset_uri, expected_uri);
    let rec = db_a
        .get_by_uri(&expected_uri)
        .expect("report must be published in AssetDb");
    assert_eq!(rec.id, report_a.asset_id);
    assert_eq!(rec.kind, AssetKind::Generic);
    assert_eq!(
        rec.metadata.get("format").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        rec.metadata.get("replay_sha256").map(String::as_str),
        Some(report_a.replay_sha256.as_str())
    );
    assert_eq!(rec.payload.as_slice(), report_a.report_json.as_bytes());
    assert_eq!(
        sha256_hex(&rec.payload),
        sha256_hex(report_b.report_json.as_bytes())
    );

    // Canonical JSON parses cleanly.
    let parsed = parse_json(&report_a.report_json).expect("report JSON must be valid");
    assert!(parsed.get("replay_sha256").is_some());
    assert!(parsed.get("telemetry").is_some());
    assert!(parsed.get("entities").is_some());

    // Different simulation parameters produce a different replay digest.
    let alt_cfg = PhysicsSandboxConfig { steps: 31, ..cfg };
    let mut db_alt = AssetDb::new();
    let report_alt = run_physics_sandbox(&alt_cfg, &mut db_alt).expect("alt run succeeds");
    assert_ne!(report_a.replay_sha256, report_alt.replay_sha256);
}

#[test]
fn rigid_stack_registers_contacts_after_falling_onto_ground() {
    let cfg = PhysicsSandboxConfig {
        scene_name: "stack_contacts".to_owned(),
        steps: 50,
        dt_sec: 1.0 / 60.0,
        gravity_y: -9.81,
        rigid_body_count: 4,
        cloth_grid_n: 4,
    };

    let mut db = AssetDb::new();
    let report = run_physics_sandbox(&cfg, &mut db).expect("stack contact run succeeds");
    let max_rigid_contacts = report
        .telemetry
        .iter()
        .map(|s| s.rigid_contact_count)
        .max()
        .unwrap_or(0);
    assert!(
        max_rigid_contacts > 0,
        "expected ground/stack rigid contacts after 50 steps, saw 0"
    );
    assert!(report.total_coupled_contacts < usize::MAX);
}

#[test]
fn rejects_invalid_configs_fail_closed() {
    let base = PhysicsSandboxConfig::default();
    let invalid_cases = vec![
        PhysicsSandboxConfig {
            steps: MIN_SANDBOX_STEPS - 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            steps: MAX_SANDBOX_STEPS + 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            dt_sec: f32::NAN,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            dt_sec: f32::INFINITY,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            dt_sec: 0.0,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            dt_sec: MIN_SANDBOX_DT_SEC * 0.5,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            dt_sec: MAX_SANDBOX_DT_SEC * 2.0,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            gravity_y: f32::NAN,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            gravity_y: f32::NEG_INFINITY,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            gravity_y: MAX_SANDBOX_GRAVITY_ABS + 1.0,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            rigid_body_count: MIN_RIGID_BODY_COUNT - 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            rigid_body_count: MAX_RIGID_BODY_COUNT + 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            cloth_grid_n: MIN_CLOTH_GRID_N - 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            cloth_grid_n: MAX_CLOTH_GRID_N + 1,
            ..base.clone()
        },
        PhysicsSandboxConfig {
            scene_name: String::new(),
            ..base.clone()
        },
        PhysicsSandboxConfig {
            scene_name: "bad/scene".to_owned(),
            ..base.clone()
        },
        PhysicsSandboxConfig {
            scene_name: "bad,name".to_owned(),
            ..base.clone()
        },
        PhysicsSandboxConfig {
            scene_name: "a".repeat(MAX_SCENE_NAME_LEN + 1),
            ..base
        },
    ];

    for (idx, cfg) in invalid_cases.iter().enumerate() {
        let mut db = AssetDb::new();
        let err = run_physics_sandbox(cfg, &mut db)
            .expect_err(&format!("invalid case {idx} must be rejected: {cfg:?}"));
        assert!(
            !err.is_empty(),
            "error message must be non-empty for case {idx}"
        );
        assert!(
            db.get_by_uri(&sandbox_report_uri(&cfg.scene_name))
                .is_none(),
            "rejected case {idx} must not publish into AssetDb"
        );
    }
}
