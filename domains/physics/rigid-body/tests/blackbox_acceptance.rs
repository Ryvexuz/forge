use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use rigid_body::body::{BodyDesc, BodyKindSpec};
use rigid_body::replay::{read_stream_header, read_step_frame, serialize_world_snapshot};
use rigid_body::settings::{Rigid31Settings, parse_strict_toml};
use rigid_body::step::World;
use rigid_body::{PhysicsError, Vec3};

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn blackbox_world_gravity_fall_and_plane_rest() {
    let settings = Rigid31Settings::load_from_crate_dir(crate_dir())
        .expect("load crate broadsword.toml settings");
    let dt = settings.rigid31_step_seconds;

    // 1. Unsupported box falls under gravity.
    let mut fall_world =
        World::new_determinism_oracle(settings.clone(), Vec3::new(0.0, -9.81, 0.0))
            .expect("construct fall world");
    let fall_id = fall_world
        .add_body(&BodyDesc::dynamic_box(
            1.0,
            Vec3::splat(0.5),
            Vec3::new(0.0, 5.0, 0.0),
        ))
        .expect("add falling box");

    for step in 0..60 {
        fall_world
            .step(dt)
            .unwrap_or_else(|e| panic!("fall step {step} failed: {e}"));
    }

    let fallen = fall_world.arena.get(fall_id).expect("get fallen box");
    assert!(fallen.position.is_finite(), "fallen position must be finite");
    assert!(
        fallen.linear_velocity.is_finite(),
        "fallen velocity must be finite"
    );
    assert!(
        fallen.position.y < 4.0,
        "unsupported box should fall under gravity, got y={}",
        fallen.position.y
    );
    assert!(
        fallen.linear_velocity.y < -4.0,
        "unsupported box should accelerate downward, got vy={}",
        fallen.linear_velocity.y
    );

    // 2. Box dropped above a static plane rests cleanly without penetration or NaN.
    let mut rest_world =
        World::new_determinism_oracle(settings.clone(), Vec3::new(0.0, -9.81, 0.0))
            .expect("construct rest world");
    rest_world
        .add_body(&BodyDesc::static_plane(Vec3::Y, 0.0))
        .expect("add static ground plane");
    let box_id = rest_world
        .add_body(&BodyDesc::dynamic_box(
            1.0,
            Vec3::splat(0.5),
            Vec3::new(0.0, 0.75, 0.0),
        ))
        .expect("add resting box");

    for step in 0..240 {
        rest_world
            .step(dt)
            .unwrap_or_else(|e| panic!("rest step {step} failed: {e}"));
        let b = rest_world.arena.get(box_id).expect("get resting box");
        assert!(b.position.is_finite(), "NaN/Inf in position at step {step}");
        assert!(
            b.orientation.is_finite(),
            "NaN/Inf in orientation at step {step}"
        );
        assert!(
            b.linear_velocity.is_finite(),
            "NaN/Inf in linear_velocity at step {step}"
        );
        assert!(
            b.angular_velocity.is_finite(),
            "NaN/Inf in angular_velocity at step {step}"
        );
        assert!(
            b.position.y >= 0.5 - settings.rigid31_max_penetration_edges,
            "excess plane penetration at step {step}: y={}",
            b.position.y
        );
    }

    let settled = rest_world.arena.get(box_id).expect("get settled box");
    assert!(
        (settled.position.y - 0.5).abs() <= settings.rigid31_max_penetration_edges,
        "settled y={} drifted from resting height 0.5",
        settled.position.y
    );
    assert!(
        settled.linear_velocity.norm() <= settings.rigid31_max_linear_speed,
        "settled linear speed {} exceeds bound {}",
        settled.linear_velocity.norm(),
        settings.rigid31_max_linear_speed
    );
    assert!(
        settled.angular_velocity.norm() <= settings.rigid31_max_angular_speed,
        "settled angular speed {} exceeds bound {}",
        settled.angular_velocity.norm(),
        settings.rigid31_max_angular_speed
    );
    assert!(
        (settled.orientation.norm() - 1.0).abs() <= 1e-12,
        "settled quaternion lost unit norm: {}",
        settled.orientation.norm()
    );
}

#[test]
fn blackbox_replay_probe_smoke_and_path_rejection() {
    let settings = Rigid31Settings::load_from_crate_dir(crate_dir())
        .expect("load crate broadsword.toml settings");
    let probe_exe = PathBuf::from(env!("CARGO_BIN_EXE_replay_probe"));
    let crate_str = crate_dir().to_str().expect("UTF-8 crate path");

    // 1. Valid replay_probe invocation on driven.scene + driven.inputs.
    let output = Command::new(&probe_exe)
        .args([
            "--crate-dir",
            crate_str,
            "--scene",
            "tests/fixtures/driven.scene",
            "--inputs",
            "tests/fixtures/driven.inputs",
            "--steps",
            "30",
        ])
        .output()
        .expect("spawn replay_probe");

    assert!(
        output.status.success(),
        "replay_probe failed with status {:?}: stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.starts_with(b"R31T"),
        "stdout missing R31T magic header"
    );

    let mut cursor = Cursor::new(&output.stdout);
    let (header, _) =
        read_stream_header(&mut cursor, &settings).expect("parse R31T stream header");
    assert_eq!(header.version, 1, "expected R31T version 1");
    assert_eq!(header.bodies.len(), 5, "driven.scene defines 5 bodies");

    for expected_step in 0..30u64 {
        let (frame, _) = read_step_frame(&mut cursor, &settings)
            .expect("parse R31T step frame")
            .unwrap_or_else(|| panic!("missing frame for step {expected_step}"));
        assert_eq!(frame.step, expected_step);
        assert_eq!(frame.bodies.len(), 5);
    }
    assert!(
        read_step_frame(&mut cursor, &settings)
            .expect("check EOF after final frame")
            .is_none(),
        "unexpected extra frame after 30 steps"
    );

    // 2. Reject outside and traversal paths passed via --crate-dir or --scene.
    let outside_dir = std::env::temp_dir();
    let bad_crate_out = Command::new(&probe_exe)
        .args([
            "--crate-dir",
            outside_dir.to_str().expect("UTF-8 temp dir"),
            "--scene",
            "tests/fixtures/driven.scene",
            "--steps",
            "5",
        ])
        .output()
        .expect("spawn replay_probe with outside --crate-dir");
    assert!(
        !bad_crate_out.status.success(),
        "outside --crate-dir must be rejected"
    );
    assert!(
        bad_crate_out.stdout.is_empty(),
        "rejected --crate-dir must not emit stream bytes"
    );

    let traversal_crate = crate_dir()
        .join("..")
        .join("..")
        .join("..")
        .join("outside_crate");
    let bad_traversal_out = Command::new(&probe_exe)
        .args([
            "--crate-dir",
            traversal_crate.to_str().expect("UTF-8 traversal dir"),
            "--scene",
            "tests/fixtures/driven.scene",
            "--steps",
            "5",
        ])
        .output()
        .expect("spawn replay_probe with traversal --crate-dir");
    assert!(
        !bad_traversal_out.status.success(),
        "traversal --crate-dir must be rejected"
    );
    assert!(bad_traversal_out.stdout.is_empty());

    let bad_scene_out = Command::new(&probe_exe)
        .args([
            "--crate-dir",
            crate_str,
            "--scene",
            "../rigid-body/tests/fixtures/driven.scene",
            "--steps",
            "5",
        ])
        .output()
        .expect("spawn replay_probe with traversal --scene");
    assert!(
        !bad_scene_out.status.success(),
        "traversal --scene must be rejected"
    );
    assert!(bad_scene_out.stdout.is_empty());
}

#[test]
fn blackbox_invalid_inputs_boundaries() {
    let settings = Rigid31Settings::load_from_crate_dir(crate_dir())
        .expect("load crate broadsword.toml settings");
    let mut world =
        World::new_determinism_oracle(settings.clone(), Vec3::new(0.0, -9.81, 0.0))
            .expect("construct world");
    let live_id = world
        .add_body(&BodyDesc::dynamic_box(
            1.0,
            Vec3::splat(0.5),
            Vec3::new(0.0, 2.0, 0.0),
        ))
        .expect("add valid dynamic box");
    let snapshot_before = serialize_world_snapshot(&world).expect("serialize baseline snapshot");

    // 1. Subnormal dynamic mass and out-of-band inertia are rejected before mutation.
    let subnormal_mass = f64::MIN_POSITIVE * 0.5;
    let subnormal_mass_desc = BodyDesc::dynamic_box(subnormal_mass, Vec3::splat(0.5), Vec3::ZERO);
    assert!(matches!(
        world.add_body(&subnormal_mass_desc),
        Err(PhysicsError::OutOfBand { .. })
    ));

    let low_inertia_desc = BodyDesc {
        kind: BodyKindSpec::Dynamic {
            mass: 1.0,
            inertia_local: Some(Vec3::new(1e-20, 1.0, 1.0)),
        },
        ..BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO)
    };
    assert!(matches!(
        world.add_body(&low_inertia_desc),
        Err(PhysicsError::OutOfBand { .. })
    ));

    let high_inertia_desc = BodyDesc {
        kind: BodyKindSpec::Dynamic {
            mass: 1.0,
            inertia_local: Some(Vec3::new(1.0, 1e25, 1.0)),
        },
        ..BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO)
    };
    assert!(matches!(
        world.add_body(&high_inertia_desc),
        Err(PhysicsError::OutOfBand { .. })
    ));

    let subnormal_inertia_desc = BodyDesc {
        kind: BodyKindSpec::Dynamic {
            mass: 1.0,
            inertia_local: Some(Vec3::new(1.0, 1.0, subnormal_mass)),
        },
        ..BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO)
    };
    assert!(matches!(
        world.add_body(&subnormal_inertia_desc),
        Err(PhysicsError::OutOfBand { .. })
    ));

    assert_eq!(
        serialize_world_snapshot(&world).expect("serialize snapshot after rejections"),
        snapshot_before,
        "failed add_body calls must leave world state byte-identical"
    );

    // 2. Stale BodyId after remove_body (including after slot reuse).
    let removed = world.remove_body(live_id).expect("remove live body");
    assert_eq!(removed.id, live_id);
    assert!(matches!(
        world.arena.get(live_id),
        Err(PhysicsError::StaleHandle { .. })
    ));
    assert!(matches!(
        world.remove_body(live_id),
        Err(PhysicsError::StaleHandle { .. })
    ));
    assert!(matches!(
        world.apply_impulse(live_id, Vec3::X, Vec3::ZERO),
        Err(PhysicsError::StaleHandle { .. })
    ));

    let reused_id = world
        .add_body(&BodyDesc::dynamic_box(
            2.0,
            Vec3::splat(0.5),
            Vec3::new(0.0, 3.0, 0.0),
        ))
        .expect("insert replacement body into freed slot");
    assert_eq!(reused_id.index, live_id.index);
    assert_ne!(reused_id.generation, live_id.generation);
    assert!(
        world.arena.get(live_id).is_err(),
        "stale handle must stay invalid after slot reuse"
    );
    assert!(world.arena.get(reused_id).is_ok());

    // 3. Non-LF TOML rejection.
    let valid_toml = std::fs::read_to_string(crate_dir().join("broadsword.toml"))
        .expect("read crate broadsword.toml");
    let crlf_toml = valid_toml.replace('\n', "\r\n");
    assert!(matches!(
        Rigid31Settings::parse_toml(&crlf_toml),
        Err(PhysicsError::MalformedSyntax { .. })
    ));

    for bad in [
        "key = 1\r",
        "key = 1\r\nother = 2\n",
        "key = 1\x0bother = 2\n",
        "key = 1\x0cother = 2\n",
        "key = 1\u{0085}other = 2\n",
        "key = 1\u{2028}other = 2\n",
        "key = 1\u{2029}other = 2\n",
    ] {
        assert!(
            matches!(
                parse_strict_toml(bad),
                Err(PhysicsError::MalformedSyntax { .. })
            ),
            "expected non-LF TOML {bad:?} to fail with MalformedSyntax"
        );
    }
}
