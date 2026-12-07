use animation_core::clip::{blend_poses, parse_clip, serialize_clip, AnimationClip, JointTrack};
use animation_core::curve::{eval_bezier_1d, Curve, Interpolation, Keyframe};
use animation_core::gltf_import::import_rigged_gltf;
use animation_core::ik::{
    apply_foot_ik, solve_two_bone_ik, BipedFootConfig, Heightfield, LegChain, SlopeTerrain,
    StanceLock,
};
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Pose, Skeleton, SkinVertex};
use animation_core::AnimError;

#[test]
fn keyframes_hit_keys_exactly() {
    let keys = vec![
        Keyframe::with_tangents(0.0, -1.25, 0.0, 2.0),
        Keyframe::with_tangents(0.375, 3.5, 1.5, -0.5),
        Keyframe::with_tangents(1.25, 0.125, -1.0, 0.0),
        Keyframe::with_tangents(2.5, 7.75, 0.25, 0.0),
    ];
    for interp in [
        Interpolation::Step,
        Interpolation::Linear,
        Interpolation::CubicHermite,
        Interpolation::CubicBezier,
    ] {
        let curve = Curve::new(keys.clone(), interp).unwrap();
        for k in &keys {
            assert_eq!(curve.evaluate(k.time).unwrap(), k.value);
        }
    }
}

#[test]
fn curve_matches_reference_values() {
    // Hand-computed Hermite on [0, 2]: v0=1, m0=0.5, v1=4, m1=-1.5, dt=2:
    // At t=0.0 (u=0): 1.0
    // At t=1.0 (u=0.5): h00=0.5, h10=0.125, h01=0.5, h11=-0.125
    //   = 0.5*1 + 0.125*(2*0.5) + 0.5*4 + (-0.125)*(2*-1.5) = 0.5 + 0.125 + 2.0 + 0.375 = 3.0
    // At t=2.0 (u=1): 4.0
    let hermite = Curve::new(
        vec![
            Keyframe::with_tangents(0.0, 1.0, 0.0, 0.5),
            Keyframe::with_tangents(2.0, 4.0, -1.5, 0.0),
        ],
        Interpolation::CubicHermite,
    )
    .unwrap();
    assert!((hermite.evaluate(0.0).unwrap() - 1.0).abs() < 1e-9);
    assert!((hermite.evaluate(1.0).unwrap() - 3.0).abs() < 1e-9);
    assert!((hermite.evaluate(2.0).unwrap() - 4.0).abs() < 1e-9);

    // 1D cubic Bezier (p0=0, p1=1.2, p2=0.8, p3=2):
    // B(0) = 0, B(0.5) = (1/8)*0 + (3/8)*1.2 + (3/8)*0.8 + (1/8)*2 = 0.45 + 0.30 + 0.25 = 1.0, B(1) = 2
    assert!((eval_bezier_1d(0.0, 1.2, 0.8, 2.0, 0.0) - 0.0).abs() < 1e-9);
    assert!((eval_bezier_1d(0.0, 1.2, 0.8, 2.0, 0.5) - 1.0).abs() < 1e-9);
    assert!((eval_bezier_1d(0.0, 1.2, 0.8, 2.0, 1.0) - 2.0).abs() < 1e-9);

    let bez = Curve::new(
        vec![
            Keyframe::with_tangents(0.0, 0.0, 0.0, 3.0 * 1.2),
            Keyframe::with_tangents(1.0, 2.0, 3.0 * (2.0 - 0.8), 0.0),
        ],
        Interpolation::CubicBezier,
    )
    .unwrap();
    assert!((bez.evaluate(0.5).unwrap() - 1.0).abs() < 1e-9);
}

#[test]
fn slerp_is_unit_and_shortest_path() {
    let mut seed = 0x5EED_2603_u64;
    let mut next_f64 = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((seed >> 11) as f64) / ((1u64 << 53) as f64) * 2.0 - 1.0
    };

    for _ in 0..256 {
        let a = Quat::new(next_f64(), next_f64(), next_f64(), next_f64()).normalized();
        let mut b = Quat::new(next_f64(), next_f64(), next_f64(), next_f64()).normalized();
        if a.dot(b) > 0.0 {
            b = b.negated(); // Force negative dot product (antipodal hemisphere).
        }
        let max_angle = a.angle_between(b);
        for step in 0..=10 {
            let t = f64::from(step) / 10.0;
            let q = Quat::slerp(a, b, t);
            assert!((q.length() - 1.0).abs() < 1e-6);
            // Shortest path keeps angle from `a` <= total geodesic angle (never > pi).
            assert!(a.angle_between(q) <= max_angle + 1e-6);
            assert!(q.angle_between(b) <= max_angle + 1e-6);
        }
    }

    // Explicit q vs -q stays stationary instead of taking the long 360-degree path.
    let q = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.7);
    let mid = Quat::slerp(q, q.negated(), 0.5);
    assert!((mid.length() - 1.0).abs() < 1e-6);
    assert!(q.angle_between(mid) < 1e-6);
}

#[test]
fn skinning_matches_reference_chain() {
    // 3-bone chain along +Y: bone0 at (0,0,0), bone1 at (0,1,0), bone2 at (0,2,0).
    // Pose: bone1 rotates +90 deg around Z -> local +Y maps to -X!
    // Bone2 sits 1m out from bone1, so a vertex bound purely to bone2 at rest (0, 2.5, 0)
    // has offset (0, 0.5, 0) in bone2 local -> rotated +90 deg around Z -> (-0.5, 0, 0) from bone2
    // -> bone2 at (-1.0, 1.0, 0) if bone1 is rotated... wait:
    // Rest joint world positions: j0=(0,0,0), j1=(0,1,0), j2=(0,2,0).
    // Rotate j1 +90 deg around Z:
    //   j1 world origin = (0, 1, 0)
    //   j2 local (0, 1, 0) -> world j2 = (0,1,0) + Rz(+90)(0,1,0) = (-1, 1, 0)
    //   vertex at rest (0, 2.5, 0): j2 local (0, 0.5, 0) -> world = (-1.5, 1.0, 0)
    // 50/50 skin between j1 and j2:
    //   j1 transform on (0, 2.5, 0) -> local wrt j1 = (0, 1.5, 0) -> world = (-1.5, 1.0, 0) (both agree).
    // Now rotate j2 an EXTRA +90 deg around Z (total 180 deg = -Y):
    //   T(j1)(0, 2.5, 0) = (-1.5, 1.0, 0)
    //   T(j2)(0, 2.5, 0) = (-1.0, 1.0, 0) + Rz(180)(0, 0.5, 0) = (-1.0, 0.5, 0)
    //   50/50 blend = (-1.25, 0.75, 0.0).
    let half_pi = std::f64::consts::FRAC_PI_2;
    let skeleton = Skeleton::new(vec![
        Joint {
            name: "b0".into(),
            parent: None,
            rest: Transform::IDENTITY,
            inverse_bind: Mat4::IDENTITY,
        },
        Joint {
            name: "b1".into(),
            parent: Some(0),
            rest: Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::from_trs(Vec3::new(0.0, -1.0, 0.0), Quat::IDENTITY, Vec3::ONE),
        },
        Joint {
            name: "b2".into(),
            parent: Some(1),
            rest: Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::from_trs(Vec3::new(0.0, -2.0, 0.0), Quat::IDENTITY, Vec3::ONE),
        },
    ])
    .unwrap();

    let mut pose = skeleton.rest_pose();
    pose.locals[1].rotation = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), half_pi);
    pose.locals[2].rotation = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), half_pi);

    let verts = [
        SkinVertex {
            position: Vec3::new(0.0, 2.5, 0.0),
            joints: [2, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        },
        SkinVertex {
            position: Vec3::new(0.0, 2.5, 0.0),
            joints: [1, 2, 0, 0],
            weights: [0.5, 0.5, 0.0, 0.0],
        },
    ];
    let out = skeleton.skin_vertices(&pose, &verts).unwrap();
    assert!(out[0].distance(Vec3::new(-1.0, 0.5, 0.0)) < 1e-6);
    assert!(out[1].distance(Vec3::new(-1.25, 0.75, 0.0)) < 1e-6);
}

#[test]
fn blend_weight_zero_is_walk_one_is_run() {
    let imported = import_rigged_gltf(include_str!("fixtures/rigged_biped.gltf"), &[]).unwrap();
    let walk = &imported.clips[0];
    let run = &imported.clips[1];
    let pw = walk.sample(&imported.skeleton, 0.35, true);
    let pr = run.sample(&imported.skeleton, 0.35, true);
    assert_eq!(blend_poses(&pw, &pr, 0.0).unwrap(), pw);
    assert_eq!(blend_poses(&pw, &pr, 1.0).unwrap(), pr);
}

#[test]
fn blend_is_continuous() {
    let imported = import_rigged_gltf(include_str!("fixtures/rigged_biped.gltf"), &[]).unwrap();
    let walk = &imported.clips[0];
    let run = &imported.clips[1];

    let steps = 1000usize;
    let mut prev: Option<Pose> = None;
    for i in 0..=steps {
        let w = i as f64 / steps as f64;
        let t = (i as f64) / 200.0;
        let pw = walk.sample(&imported.skeleton, t, true);
        let pr = run.sample(&imported.skeleton, t, true);
        let blended = blend_poses(&pw, &pr, w).unwrap();
        if let Some(p) = prev {
            let root_delta = p.locals[0]
                .translation
                .distance(blended.locals[0].translation);
            assert!(
                root_delta < 0.05,
                "root translation jumped {root_delta} m at step {i}"
            );
            for (ja, jb) in p.locals.iter().zip(blended.locals.iter()) {
                let deg = ja.rotation.angle_between(jb.rotation).to_degrees();
                assert!(deg < 5.0, "joint angle jumped {deg} deg at step {i}");
            }
        }
        prev = Some(blended);
    }
}

#[test]
fn ik_two_bone_reaches_target() {
    let root = Vec3::ZERO;
    let mid = Vec3::new(0.0, -0.45, 0.0);
    let end = Vec3::new(0.0, -0.90, 0.0);
    let pole = Vec3::new(0.0, 0.0, 1.0);
    let total_reach = 0.90;

    let mut tested = 0usize;
    for ix in 0..21 {
        for iy in 0..21 {
            let x = -0.85 + 1.70 * f64::from(ix) / 20.0;
            let y = -0.95 + 1.90 * f64::from(iy) / 20.0;
            let target = Vec3::new(x, y, 0.15);
            let dist = target.distance(root);
            if dist >= 0.1 * total_reach && dist <= 0.99 * total_reach {
                let sol = solve_two_bone_ik(root, mid, end, target, pole).unwrap();
                let err = sol.end_pos.distance(target);
                assert!(err < 1e-5, "IK error {err} m for target {target:?}");
                tested += 1;
            }
        }
    }
    assert!(tested > 100);

    // Full extension & beyond reach must stay finite cleanly.
    let stretched = solve_two_bone_ik(root, mid, end, Vec3::new(0.0, -1.5, 0.0), pole).unwrap();
    assert!(stretched.end_pos.is_finite());
    assert!(stretched.clamped);
}

#[test]
fn foot_ik_plants_on_slope() {
    let imported = import_rigged_gltf(include_str!("fixtures/rigged_biped.gltf"), &[]).unwrap();
    let walk = &imported.clips[0];
    let left_leg = LegChain {
        hip: 1,
        knee: 2,
        ankle: 3,
    };
    let right_leg = LegChain {
        hip: 4,
        knee: 5,
        ankle: 6,
    };

    let biped_cfg = BipedFootConfig {
        pelvis_joint: 0,
        left: left_leg,
        right: right_leg,
        sole_offset: 0.0,
    };

    for slope_deg in [0.0, 10.0, 20.0, 30.0] {
        let terrain = SlopeTerrain { slope_deg };
        let mut stance_lock = StanceLock::default();
        let mut z_pos = 0.0;
        let speed = 0.45;
        let dt = 1.0 / 60.0;

        for frame in 0..180 {
            let t = frame as f64 * dt;
            z_pos += speed * dt;
            let phase = (t / walk.duration).fract();
            let left_stance = phase < 0.5;
            let right_stance = phase >= 0.5;

            let mut pose = walk.sample(&imported.skeleton, t, true);
            pose.locals[0].translation.z = z_pos;
            pose.locals[0].translation.y += terrain.height_at(0.0, z_pos);

            let report = apply_foot_ik(
                &imported.skeleton,
                &mut pose,
                &terrain,
                biped_cfg,
                left_stance,
                right_stance,
                &mut stance_lock,
            )
            .unwrap();

            assert!(
                report.max_ground_error <= 0.005,
                "slope {slope_deg} deg frame {frame} ground error {} > 0.005 m",
                report.max_ground_error
            );
            assert!(
                report.max_stance_slip <= 0.005,
                "slope {slope_deg} deg frame {frame} stance slip {} > 0.005 m",
                report.max_stance_slip
            );
        }
    }
}

#[test]
fn gltf_import_matches_reference_counts() {
    let gltf = include_str!("fixtures/rigged_biped.gltf");
    let imported = import_rigged_gltf(gltf, &[]).unwrap();
    assert_eq!(imported.skeleton.joints.len(), 7);
    assert_eq!(imported.skin_count, 1);
    assert_eq!(imported.clips.len(), 2);
    assert_eq!(imported.clips[0].name, "walk");
    assert_eq!(imported.clips[1].name, "run");

    // Unknown extension must fail with a named UnsupportedExtension error, not skip silently.
    let with_ext = gltf.replacen(
        "\"asset\"",
        "\"extensionsRequired\": [\"VENDOR_unknown_rig\"], \"asset\"",
        1,
    );
    let err = import_rigged_gltf(&with_ext, &[]).unwrap_err();
    assert_eq!(
        err,
        AnimError::UnsupportedExtension("VENDOR_unknown_rig".into())
    );
}

#[test]
fn clip_file_round_trip_and_version() {
    let golden = include_str!("fixtures/clip_v1.txt").replace("\r\n", "\n");
    let clip: AnimationClip = parse_clip(&golden).unwrap();
    let written = serialize_clip(&clip);
    assert_eq!(written, golden);

    let bad_ver = golden.replacen("format=1", "format=2", 1);
    assert_eq!(parse_clip(&bad_ver), Err(AnimError::UnsupportedVersion(2)));

    // Unused Track warning suppression & direct construction smoke check.
    let synthetic = AnimationClip {
        name: "check".into(),
        duration: 1.0,
        tracks: vec![JointTrack {
            joint: 0,
            translation: vec![(0.0, Vec3::ZERO)],
            rotation: Vec::new(),
            scale: Vec::new(),
        }],
    };
    assert_eq!(parse_clip(&serialize_clip(&synthetic)).unwrap(), synthetic);
}
