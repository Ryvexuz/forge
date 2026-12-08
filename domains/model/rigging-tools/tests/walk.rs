use std::path::PathBuf;

use rigging_tools::{
    default_biped_mesh_vertices, default_biped_skeleton, verify_authored_walk, ClipKey,
    RiggingConfig, SkinWeightTable, Vec3, WalkClip, WalkError,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn rigging_authored_walk_cycle() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let skel = default_biped_skeleton();
    let verts = default_biped_mesh_vertices(&skel);
    let weights = SkinWeightTable::bind_by_distance(&skel, &verts, cfg.max_vertices).unwrap();
    let clip = WalkClip::authored_biped_walk(cfg.walk_period_sec);

    let report = verify_authored_walk(&skel, &weights, &clip, &cfg, 0.0).unwrap();
    assert!(report.max_foot_drift <= cfg.foot_drift_tol);
    assert!(report.max_swing_clearance >= cfg.swing_clearance_min);
    assert!(report.max_loop_deriv_jump <= cfg.loop_deriv_tol);
    assert!(report.l_foot_range_z > 0.4);
    assert!(report.min_pelvis_motion > 0.02);

    println!(
        "rigging_authored_walk_cycle: PASS drift={:.6} clearance={:.4} loop_jump={:.6}",
        report.max_foot_drift, report.max_swing_clearance, report.max_loop_deriv_jump
    );
}

#[test]
fn rigging_acceptance_rejects_broken_walk() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let skel = default_biped_skeleton();
    let verts = default_biped_mesh_vertices(&skel);
    let weights = SkinWeightTable::bind_by_distance(&skel, &verts, cfg.max_vertices).unwrap();
    let valid_clip = WalkClip::authored_biped_walk(cfg.walk_period_sec);

    // 1. Static clip fails
    let mut static_clip = valid_clip.clone();
    for k in &mut static_clip.keys {
        k.pelvis_offset = Vec3::ZERO;
        k.foot_l_z = 0.0;
        k.foot_r_z = 0.0;
    }
    assert_eq!(
        verify_authored_walk(&skel, &weights, &static_clip, &cfg, 0.0),
        Err(WalkError::StaticClip)
    );

    // 2. Unweighted vertex fails
    let bad_weights = SkinWeightTable::empty(verts.len(), skel.bones.len(), cfg.max_vertices).unwrap();
    assert!(matches!(
        verify_authored_walk(&skel, &bad_weights, &valid_clip, &cfg, 0.0),
        Err(WalkError::RigFailure(_))
    ));

    // 3. Missing keys fail
    let short_clip = WalkClip {
        period: cfg.walk_period_sec,
        keys: vec![ClipKey {
            time: 0.0,
            pelvis_offset: Vec3::ZERO,
            spine_twist: 0.0,
            arm_swing_l: 0.0,
            arm_swing_r: 0.0,
            foot_l_z: 0.0,
            foot_r_z: 0.0,
        }],
    };
    assert_eq!(
        verify_authored_walk(&skel, &weights, &short_clip, &cfg, 0.0),
        Err(WalkError::InsufficientKeys)
    );

    // 4. Loop seam break fails
    let mut seam_clip = valid_clip.clone();
    seam_clip.keys.last_mut().unwrap().foot_l_z += 0.15;
    assert!(matches!(
        verify_authored_walk(&skel, &weights, &seam_clip, &cfg, 0.0),
        Err(WalkError::LoopDiscontinuity(_))
    ));

    // 5. Drifting stance foot fails
    assert!(matches!(
        verify_authored_walk(&skel, &weights, &valid_clip, &cfg, 0.01),
        Err(WalkError::FootDriftExceeded(_))
    ));

    println!("rigging_acceptance_rejects_broken_walk: PASS");
}
