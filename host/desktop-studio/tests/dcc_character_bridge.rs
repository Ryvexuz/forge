#[path = "../src/dcc_character_bridge.rs"]
mod dcc_character_bridge;

use asset_db::{AssetDb, sha256_hex};
use dcc_character_bridge::{
    CHARACTER_BRIDGE_SCHEMA_VERSION, CharacterBundleSpec, JointWorldTransform,
    SampledCharacterPose, build_character_bundle,
};
use foundation::json::{JsonOptions, parse_json_with_options};

fn pos_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn max_joint_pos_diff(a: &SampledCharacterPose, b: &SampledCharacterPose) -> f32 {
    assert_eq!(a.joint_transforms.len(), b.joint_transforms.len());
    a.joint_transforms
        .iter()
        .zip(b.joint_transforms.iter())
        .map(|(ja, jb)| pos_dist(ja.position, jb.position))
        .fold(0.0_f32, f32::max)
}

fn quat_angular_error(a: [f32; 4], b: [f32; 4]) -> f32 {
    let a64 = [
        f64::from(a[0]),
        f64::from(a[1]),
        f64::from(a[2]),
        f64::from(a[3]),
    ];
    let b64 = [
        f64::from(b[0]),
        f64::from(b[1]),
        f64::from(b[2]),
        f64::from(b[3]),
    ];
    let na = (a64[0] * a64[0] + a64[1] * a64[1] + a64[2] * a64[2] + a64[3] * a64[3]).sqrt();
    let nb = (b64[0] * b64[0] + b64[1] * b64[1] + b64[2] * b64[2] + b64[3] * b64[3]).sqrt();
    let au = a64.map(|v| v / na);
    let bu = b64.map(|v| v / nb);
    let dot = au[0] * bu[0] + au[1] * bu[1] + au[2] * bu[2] + au[3] * bu[3];
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let diff_norm = ((au[0] - sign * bu[0]).powi(2)
        + (au[1] - sign * bu[1]).powi(2)
        + (au[2] - sign * bu[2]).powi(2)
        + (au[3] - sign * bu[3]).powi(2))
    .sqrt();
    let sum_norm = ((au[0] + sign * bu[0]).powi(2)
        + (au[1] + sign * bu[1]).powi(2)
        + (au[2] + sign * bu[2]).powi(2)
        + (au[3] + sign * bu[3]).powi(2))
    .sqrt();
    (2.0 * diff_norm.atan2(sum_norm)) as f32
}

fn max_joint_rot_diff(a: &SampledCharacterPose, b: &SampledCharacterPose) -> f32 {
    assert_eq!(a.joint_transforms.len(), b.joint_transforms.len());
    a.joint_transforms
        .iter()
        .zip(b.joint_transforms.iter())
        .map(|(ja, jb)| quat_angular_error(ja.rotation, jb.rotation))
        .fold(0.0_f32, f32::max)
}

#[test]
fn biped_bundle_builds_validates_animates_publishes_and_is_deterministic() {
    let spec = CharacterBundleSpec {
        character_name: "hero_runner_01".to_owned(),
        frame_count: 32,
        fps: 30.0,
        duration_sec: 1.2,
        enable_ik_clamp: true,
    };

    let mut db1 = AssetDb::new();
    let out1 = build_character_bundle(&spec, &mut db1).expect("first bundle build must succeed");

    // Verify rig, anatomical reference, skinning weights, and mesh deformation telemetry.
    assert_eq!(out1.spec, spec);
    assert_eq!(out1.bone_count, 14);
    assert_eq!(out1.anatomical_reference_bone_count, 42);
    assert!(out1.mesh_summary.vertex_count > 100);
    assert!(out1.mesh_summary.triangle_count > 100);
    assert!(out1.mesh_summary.rest_bounds.is_finite());
    assert!(out1.mesh_summary.animated_bounds.is_finite());
    assert!(
        out1.mesh_summary.max_weight_sum_error <= 1e-5,
        "expected normalized skin weights, got err {}",
        out1.mesh_summary.max_weight_sum_error
    );
    assert!(
        out1.mesh_summary.max_vertex_displacement_m > 0.05,
        "expected animated mesh deformation, got {} m",
        out1.mesh_summary.max_vertex_displacement_m
    );

    // Verify real root & limb articulation across the walk cycle.
    assert!(out1.motion_summary.root_motion_range_m > 0.01);
    assert!(out1.motion_summary.left_foot_range_z_m > 0.30);
    assert!(out1.motion_summary.right_foot_range_z_m > 0.30);
    assert!(out1.motion_summary.left_foot_lift_m > 0.05);
    assert!(out1.motion_summary.right_foot_lift_m > 0.05);
    assert!(
        out1.motion_summary.max_ik_limit_violation_after_rad <= 1e-6,
        "post-clamp limit violation should be ~0, got {}",
        out1.motion_summary.max_ik_limit_violation_after_rad
    );

    // Verify poses animate significantly between t = 0 and t = 0.5 * duration.
    let sampler = out1.sampler();
    assert_eq!(sampler.character_name(), "hero_runner_01");
    assert_eq!(sampler.duration_sec(), 1.2);
    assert_eq!(sampler.fps(), 30.0);
    assert_eq!(sampler.frame_count(), 32);
    assert_eq!(sampler.joint_count(), 14);
    assert_eq!(sampler.joint_names().len(), 14);

    let pose_t0 = sampler.sample_strict(0.0, true).expect("t=0 sample");
    let pose_half = sampler
        .sample_strict(0.5 * spec.duration_sec, true)
        .expect("t=0.5*dur sample");
    assert!(pose_t0.is_finite());
    assert!(pose_half.is_finite());
    assert!(pose_t0.looping);
    assert!(pose_half.looping);
    assert!((pose_t0.time_sec - 0.0).abs() < 1e-6);
    assert!((pose_half.time_sec - 0.5 * spec.duration_sec).abs() < 1e-6);

    let fl_0: JointWorldTransform = pose_t0.joint_by_name("foot_l").expect("foot_l at t=0");
    let fl_half: JointWorldTransform = pose_half
        .joint_by_name("foot_l")
        .expect("foot_l at t=0.5*dur");
    let fr_0 = pose_t0.joint_by_name("foot_r").expect("foot_r at t=0");
    let fr_half = pose_half
        .joint_by_name("foot_r")
        .expect("foot_r at t=0.5*dur");

    let fl_delta = pos_dist(fl_0.position, fl_half.position);
    let fr_delta = pos_dist(fr_0.position, fr_half.position);
    assert!(
        fl_delta > 0.25 && fr_delta > 0.25,
        "feet must animate substantially between t=0 and t=0.5*dur (fl={fl_delta}, fr={fr_delta})"
    );
    assert!(
        max_joint_pos_diff(&pose_t0, &pose_half) > 0.25,
        "overall skeleton must animate between t=0 and t=0.5*dur"
    );

    // Verify AssetDb URIs, payloads, dependency edge, and canonical JSON parsing.
    let expected_rig_uri = "dcc://character/hero_runner_01/rig.json";
    let expected_clip_uri = "dcc://character/hero_runner_01/clip.json";
    assert_eq!(out1.rig_uri, expected_rig_uri);
    assert_eq!(out1.clip_uri, expected_clip_uri);
    assert_eq!(db1.asset_count(), 2);

    let rig_rec = db1
        .get_by_uri(expected_rig_uri)
        .expect("rig.json must exist in AssetDb");
    let clip_rec = db1
        .get_by_uri(expected_clip_uri)
        .expect("clip.json must exist in AssetDb");
    assert_eq!(rig_rec.id, out1.rig_asset_id);
    assert_eq!(clip_rec.id, out1.clip_asset_id);
    assert_eq!(rig_rec.payload.as_slice(), out1.rig_json.as_bytes());
    assert_eq!(clip_rec.payload.as_slice(), out1.clip_json.as_bytes());
    assert_eq!(sha256_hex(&rig_rec.payload), out1.rig_sha256);
    assert_eq!(sha256_hex(&clip_rec.payload), out1.clip_sha256);
    assert_eq!(
        db1.dependencies(out1.clip_asset_id),
        vec![out1.rig_asset_id]
    );

    let rig_parsed =
        parse_json_with_options(&out1.rig_json, JsonOptions::strict(2 * 1024 * 1024, 16))
            .expect("rig.json must be valid strict RFC-8259 JSON");
    assert_eq!(
        rig_parsed.get("schema_version").and_then(|v| v.as_u32()),
        Some(CHARACTER_BRIDGE_SCHEMA_VERSION)
    );
    assert_eq!(
        rig_parsed.get("bone_count").and_then(|v| v.as_usize()),
        Some(14)
    );
    let clip_parsed =
        parse_json_with_options(&out1.clip_json, JsonOptions::strict(2 * 1024 * 1024, 16))
            .expect("clip.json must be valid strict RFC-8259 JSON");
    assert_eq!(
        clip_parsed.get("frame_count").and_then(|v| v.as_usize()),
        Some(32)
    );
    assert_eq!(
        clip_parsed.get("rig_sha256").and_then(|v| v.as_str()),
        Some(out1.rig_sha256.as_str())
    );

    // Determinism: second independent run must produce bit-identical JSON and hashes.
    let mut db2 = AssetDb::new();
    let out2 = build_character_bundle(&spec, &mut db2).expect("second bundle build must succeed");
    assert_eq!(out1.rig_json, out2.rig_json);
    assert_eq!(out1.clip_json, out2.clip_json);
    assert_eq!(out1.rig_sha256, out2.rig_sha256);
    assert_eq!(out1.clip_sha256, out2.clip_sha256);
    assert_eq!(
        db1.get(out1.rig_asset_id).unwrap().content_hash,
        db2.get(out2.rig_asset_id).unwrap().content_hash
    );
    assert_eq!(
        db1.get(out1.clip_asset_id).unwrap().content_hash,
        db2.get(out2.clip_asset_id).unwrap().content_hash
    );
}

#[test]
fn sampler_interpolates_smoothly_and_wraps_cleanly_in_loop_mode() {
    let spec = CharacterBundleSpec {
        character_name: "smooth_walker".to_owned(),
        frame_count: 24,
        fps: 24.0,
        duration_sec: 1.0,
        enable_ik_clamp: false,
    };
    let mut db = AssetDb::new();
    let bundle = build_character_bundle(&spec, &mut db).expect("bundle build must succeed");
    let sampler = bundle.sampler();

    // Fractional time interpolation smoothness check across many small steps.
    let steps = 200;
    let mut prev = sampler.sample(0.0, true);
    assert!(prev.is_finite());
    let mut max_step_pos_jump = 0.0_f32;
    let mut max_step_rot_jump = 0.0_f32;
    for i in 1..=steps {
        let t = (i as f32 / steps as f32) * spec.duration_sec;
        let cur = sampler.sample(t, true);
        assert!(cur.is_finite());
        max_step_pos_jump = max_step_pos_jump.max(max_joint_pos_diff(&prev, &cur));
        max_step_rot_jump = max_step_rot_jump.max(max_joint_rot_diff(&prev, &cur));
        prev = cur;
    }
    assert!(
        max_step_pos_jump < 0.05,
        "fractional interpolation should be smooth, max step pos jump = {max_step_pos_jump}"
    );
    assert!(
        max_step_rot_jump < 0.12,
        "fractional interpolation should be smooth, max step rot jump = {max_step_rot_jump}"
    );

    // Loop wrapping equivalence: t, t + duration, t + 3*duration, and t - duration must match.
    let t_frac = 0.373_f32;
    let base = sampler.sample(t_frac, true);
    let plus_1 = sampler.sample(t_frac + spec.duration_sec, true);
    let plus_3 = sampler.sample(t_frac + 3.0 * spec.duration_sec, true);
    let minus_1 = sampler.sample(t_frac - spec.duration_sec, true);
    assert!(max_joint_pos_diff(&base, &plus_1) < 1e-5);
    assert!(max_joint_rot_diff(&base, &plus_1) < 1e-4);
    assert!(max_joint_pos_diff(&base, &plus_3) < 1e-5);
    assert!(max_joint_rot_diff(&base, &plus_3) < 1e-4);
    assert!(max_joint_pos_diff(&base, &minus_1) < 1e-5);
    assert!(max_joint_rot_diff(&base, &minus_1) < 1e-4);

    // Periodic seam continuity across t = 0 and t = duration.
    let at_zero = sampler.sample(0.0, true);
    let at_dur_loop = sampler.sample(spec.duration_sec, true);
    let near_end = sampler.sample(spec.duration_sec - 0.002, true);
    assert!(max_joint_pos_diff(&at_zero, &at_dur_loop) < 1e-5);
    assert!(max_joint_rot_diff(&at_zero, &at_dur_loop) < 1e-4);
    assert!(max_joint_pos_diff(&at_zero, &near_end) < 0.02);

    // Clamped mode pins out-of-range times to [0, duration].
    let clamped_neg = sampler.sample(-5.0, false);
    let clamped_zero = sampler.sample(0.0, false);
    let clamped_hi = sampler.sample(99.0, false);
    let clamped_dur = sampler.sample(spec.duration_sec, false);
    assert!(!clamped_neg.looping);
    assert!(!clamped_dur.looping);
    assert!((clamped_neg.time_sec - 0.0).abs() < 1e-6);
    assert!((clamped_dur.time_sec - spec.duration_sec).abs() < 1e-6);
    assert!(max_joint_pos_diff(&clamped_neg, &clamped_zero) < 1e-6);
    assert!(max_joint_pos_diff(&clamped_hi, &clamped_dur) < 1e-6);

    // Non-finite inputs: `sample` remains finite for preview safety, `sample_strict` fails closed.
    for bad_t in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(sampler.sample(bad_t, true).is_finite());
        assert!(sampler.sample(bad_t, false).is_finite());
        assert!(sampler.sample_strict(bad_t, true).is_err());
    }
}

#[test]
fn minimum_two_frame_spec_succeeds_and_animates() {
    let spec = CharacterBundleSpec {
        character_name: "min_frames-2".to_owned(),
        frame_count: 2,
        fps: 1.0,
        duration_sec: 0.8,
        enable_ik_clamp: true,
    };
    let mut db = AssetDb::new();
    let out = build_character_bundle(&spec, &mut db).expect("2-frame spec must succeed");
    assert_eq!(out.sampler().frame_count(), 2);
    let p0 = out.sampler().sample(0.0, true);
    let p_mid = out.sampler().sample(0.4, true);
    assert!(max_joint_pos_diff(&p0, &p_mid) > 0.25);
}

#[test]
fn invalid_specs_are_rejected_fail_closed_without_mutating_asset_db() {
    let base = CharacterBundleSpec::default();
    let invalid_cases = [
        // Invalid frame_count
        CharacterBundleSpec {
            frame_count: 0,
            ..base.clone()
        },
        CharacterBundleSpec {
            frame_count: 1,
            ..base.clone()
        },
        CharacterBundleSpec {
            frame_count: 601,
            ..base.clone()
        },
        // Invalid fps
        CharacterBundleSpec {
            fps: f32::NAN,
            ..base.clone()
        },
        CharacterBundleSpec {
            fps: f32::INFINITY,
            ..base.clone()
        },
        CharacterBundleSpec {
            fps: 0.5,
            ..base.clone()
        },
        CharacterBundleSpec {
            fps: 240.5,
            ..base.clone()
        },
        // Invalid duration_sec
        CharacterBundleSpec {
            duration_sec: 0.0,
            ..base.clone()
        },
        CharacterBundleSpec {
            duration_sec: -1.0,
            ..base.clone()
        },
        CharacterBundleSpec {
            duration_sec: f32::NAN,
            ..base.clone()
        },
        CharacterBundleSpec {
            duration_sec: f32::INFINITY,
            ..base.clone()
        },
        // Empty or unsafe character names
        CharacterBundleSpec {
            character_name: String::new(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "   ".to_owned(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "../escape".to_owned(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "hero/nested".to_owned(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "hero\\win".to_owned(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "hero with spaces".to_owned(),
            ..base.clone()
        },
        CharacterBundleSpec {
            character_name: "a".repeat(129),
            ..base.clone()
        },
    ];

    let mut db = AssetDb::new();
    for spec in &invalid_cases {
        let res = build_character_bundle(spec, &mut db);
        assert!(
            res.is_err(),
            "expected invalid spec {:?} to be rejected fail-closed",
            spec
        );
    }
    assert_eq!(
        db.asset_count(),
        0,
        "failed builds must never mutate AssetDb"
    );
}
