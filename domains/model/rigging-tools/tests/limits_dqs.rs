use std::f64::consts::PI;

use rigging_tools::{
    clamp_pose_to_limits, default_biped_skeleton, deform_dqs, invert_world_poses,
    swing_twist_decompose, DualQuat, JointLimits, LocalPose, Quat, SkinWeightTable, Vec3,
    WeightError,
};

#[test]
fn swing_twist_decomposition_and_reconstruction() {
    let axis = Vec3::new(0.0, 1.0, 0.0);
    let q_swing_in = Quat::from_axis_angle(Vec3::new(0.6, 0.0, -0.8), 0.72);
    let q_twist_in = Quat::from_axis_angle(axis, -0.53);
    let q = q_swing_in.mul(q_twist_in).normalized().unwrap();

    let st = swing_twist_decompose(q, axis);
    let reconstructed = st.swing.mul(st.twist).normalized().unwrap();
    assert!(q.angular_distance(reconstructed) <= 1e-11);
    assert!((st.twist_angle_rad - (-0.53)).abs() <= 1e-11);
    assert!((st.swing_angle_rad - 0.72).abs() <= 1e-11);

    // Swing axis has zero component along `axis`.
    let swing_vec = Vec3::new(st.swing.x, st.swing.y, st.swing.z);
    assert!(swing_vec.dot(axis).abs() <= 1e-12);

    // Negated quaternion produces identical decomposition.
    let q_neg = Quat { x: -q.x, y: -q.y, z: -q.z, w: -q.w };
    let st_neg = swing_twist_decompose(q_neg, axis);
    assert!((st_neg.twist_angle_rad - st.twist_angle_rad).abs() <= 1e-12);
    assert!((st_neg.swing_angle_rad - st.swing_angle_rad).abs() <= 1e-12);

    // 180-degree swing edge case
    let q_180 = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), PI);
    let st_180 = swing_twist_decompose(q_180, axis);
    assert!((st_180.swing_angle_rad - PI).abs() <= 1e-9);
}

#[test]
fn joint_limits_clamp_cone_twist_and_hinge() {
    let skel = default_biped_skeleton();
    let mut limits = vec![JointLimits::default(); skel.bones.len()];

    let shoulder_l = skel.bone_index("shoulder_l").unwrap();
    let shin_l = skel.bone_index("shin_l").unwrap();
    let head = skel.bone_index("head").unwrap();

    limits[shoulder_l] = JointLimits {
        swing_limit_rad: [0.8, 0.45],
        twist_limit_rad: [-0.5, 0.5],
        hinge_axis: None,
        twist_axis: Vec3::new(0.0, -1.0, 0.0),
    };
    limits[shin_l] = JointLimits {
        swing_limit_rad: [0.0, 0.0],
        twist_limit_rad: [0.0, 2.3],
        hinge_axis: Some(Vec3::new(1.0, 0.0, 0.0)),
        twist_axis: Vec3::new(0.0, -1.0, 0.0),
    };
    limits[head] = JointLimits {
        swing_limit_rad: [0.5, 0.4],
        twist_limit_rad: [-0.9, 0.9],
        hinge_axis: None,
        twist_axis: Vec3::new(0.0, 1.0, 0.0),
    };

    let mut locals: Vec<LocalPose> = skel.rest_local_poses();
    // Violate elliptical swing + twist on shoulder_l
    locals[shoulder_l].rot = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), 1.4)
        .mul(Quat::from_axis_angle(Vec3::new(0.0, -1.0, 0.0), 1.1));
    // Violate hinge (hyperextension + out-of-plane wobble) on shin_l
    locals[shin_l].rot = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), 0.4)
        .mul(Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), -0.35));
    // Violate head twist
    locals[head].rot = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 1.5);

    let report = clamp_pose_to_limits(&skel, &limits, &mut locals).unwrap();
    assert!(report.max_violation_before_rad > 0.5);
    assert!(report.max_violation_after_rad <= 1e-9);
    assert_eq!(report.clamped_bone_count, 3);

    // Shin hinge rotation must now lie strictly around X within [0.0, 2.3].
    let shin_st = swing_twist_decompose(locals[shin_l].rot, Vec3::new(1.0, 0.0, 0.0));
    assert!(shin_st.swing_angle_rad <= 1e-10);
    assert!(shin_st.twist_angle_rad >= -1e-10 && shin_st.twist_angle_rad <= 2.3 + 1e-10);

    // Second clamp pass is a no-op with zero violation.
    let second = clamp_pose_to_limits(&skel, &limits, &mut locals).unwrap();
    assert!(second.max_violation_before_rad <= 1e-9);
    assert_eq!(second.clamped_bone_count, 0);
}

#[test]
fn dqs_antipodal_hemisphere_and_joint_volume_preservation() {
    // Antipodal hemisphere test: blending q and -q must produce identical rigid transform.
    let rot = Quat::from_axis_angle(Vec3::new(0.3, 0.8, 0.5), 1.1);
    let dq = DualQuat::from_rotation_translation(rot, Vec3::new(0.2, -0.4, 0.7));
    let dq_neg = DualQuat {
        real: Quat {
            x: -dq.real.x,
            y: -dq.real.y,
            z: -dq.real.z,
            w: -dq.real.w,
        },
        dual: Quat {
            x: -dq.dual.x,
            y: -dq.dual.y,
            z: -dq.dual.z,
            w: -dq.dual.w,
        },
    };
    let blended = DualQuat::blend(&[(dq, 0.6), (dq_neg, 0.4)]);
    let p = Vec3::new(1.0, 2.0, -0.5);
    assert!(blended.transform_point(p).vsub(dq.transform_point(p)).length() <= 1e-11);

    // Two-bone joint bend volume preservation: compare LBS vs DQS on a ring of vertices
    // around the knee joint (y = 0.48) when shin bends 130 degrees + twists 150 degrees.
    let skel = default_biped_skeleton();
    let thigh = skel.bone_index("thigh_l").unwrap();
    let shin = skel.bone_index("shin_l").unwrap();

    let rest_local = skel.rest_local_poses();
    let rest_world = skel.eval_world_poses(&rest_local).unwrap();
    let rest_world_inv = invert_world_poses(&rest_world);

    let mut bent_local = rest_local;
    bent_local[shin].rot = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), 130.0_f64.to_radians())
        .mul(Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 150.0_f64.to_radians()));
    let bent_world = skel.eval_world_poses(&bent_local).unwrap();

    let ring_center = rest_world[shin].pos;
    let ring_radius = 0.08;
    let n_ring = 16;
    let mut rest_pos = Vec::with_capacity(n_ring);
    let mut rest_norm = Vec::with_capacity(n_ring);
    let mut skin_idx = Vec::with_capacity(n_ring);
    let mut skin_w = Vec::with_capacity(n_ring);
    let mut weights = SkinWeightTable::empty(n_ring, skel.bones.len(), 1000).unwrap();

    for i in 0..n_ring {
        let ang = 2.0 * PI * (i as f64) / (n_ring as f64);
        let dir = Vec3::new(ang.cos(), 0.0, ang.sin());
        rest_pos.push(ring_center.vadd(dir.scale(ring_radius)));
        rest_norm.push(dir);
        skin_idx.push([thigh, shin, 0, 0]);
        skin_w.push([0.5, 0.5, 0.0, 0.0]);
        weights.assign_vertex(i, &[(thigh, 0.5), (shin, 0.5)]).unwrap();
    }

    let lbs_pos = weights.deform_lbs(&rest_pos, &rest_world, &bent_world).unwrap();
    let (dqs_pos, dqs_norm) = deform_dqs(
        &rest_pos,
        &rest_norm,
        &bent_world,
        &rest_world_inv,
        &skin_idx,
        &skin_w,
    )
    .unwrap();
    let (dqs_table_pos, _) = weights
        .deform_dqs(&rest_pos, &rest_norm, &rest_world, &bent_world)
        .unwrap();

    for i in 0..n_ring {
        assert!(dqs_pos[i].vsub(dqs_table_pos[i]).length() <= 1e-11);
        assert!((dqs_norm[i].length() - 1.0).abs() <= 1e-11);
    }

    // Measure average distance from joint center: LBS candy-wrapper collapses sharply, DQS preserves radius.
    let lbs_mean_r: f64 = lbs_pos
        .iter()
        .map(|p| p.vsub(bent_world[shin].pos).length())
        .sum::<f64>()
        / n_ring as f64;
    let dqs_mean_r: f64 = dqs_pos
        .iter()
        .map(|p| p.vsub(bent_world[shin].pos).length())
        .sum::<f64>()
        / n_ring as f64;

    assert!(lbs_mean_r < ring_radius * 0.65, "expected LBS collapse, got {lbs_mean_r}");
    assert!(
        (dqs_mean_r - ring_radius).abs() < ring_radius * 0.05,
        "expected DQS volume preservation near {ring_radius}, got {dqs_mean_r}"
    );
    assert!(dqs_mean_r > lbs_mean_r * 1.4);

    // Reject invalid weights
    let mut bad_w = skin_w.clone();
    bad_w[0] = [0.2, 0.2, 0.0, 0.0];
    assert!(matches!(
        deform_dqs(&rest_pos, &rest_norm, &bent_world, &rest_world_inv, &skin_idx, &bad_w),
        Err(WeightError::SumOutOfTolerance { .. })
    ));
}
