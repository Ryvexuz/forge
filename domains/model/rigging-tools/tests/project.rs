use std::path::PathBuf;

use rigging_tools::{
    apply_constraints, default_biped_mesh_vertices, default_biped_skeleton, ConfigError, Quat,
    RigConstraint, RigError, RigProject, RiggingConfig, SkinWeightTable, Vec3, WalkClip,
    WeightError,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn rigging_inventory_and_rejections() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_bones, 256);
    assert!((cfg.weight_sum_tol - 1e-6).abs() < 1e-12);

    assert_eq!(
        RiggingConfig::parse_toml_str("bad_entry"),
        Err(ConfigError::MalformedLine(1))
    );
    assert!(matches!(
        RiggingConfig::parse_toml_str("rig39_max_config_bytes = 65536\nrig39_max_bones = 0\n"),
        Err(ConfigError::InvalidValue("rig39_max_bones"))
    ));

    println!("rigging_inventory_and_rejections: PASS");
}

#[test]
fn rigging_bones_and_weights() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut skel = default_biped_skeleton();
    skel.validate(cfg.max_bones).unwrap();

    // Cycle detection fails closed
    skel.bones[0].parent = Some(1);
    assert!(matches!(
        skel.validate(cfg.max_bones),
        Err(RigError::InvalidHierarchy(_))
    ));
    skel.bones[0].parent = None;

    let verts = default_biped_mesh_vertices(&skel);
    let mut weights = SkinWeightTable::bind_by_distance(&skel, &verts, cfg.max_vertices).unwrap();
    weights.validate(cfg.weight_sum_tol).unwrap();

    // Paint vertex deterministically and verify partition of unity within 1e-6
    weights.paint_vertex(0, 1, 0.75, 0.5).unwrap();
    weights.validate(cfg.weight_sum_tol).unwrap();

    // Failed weight paint leaves existing weights intact
    let before = weights.clone();
    assert!(matches!(
        weights.paint_vertex(0, 999, 0.5, 0.5),
        Err(WeightError::InvalidBoneIndex(999))
    ));
    assert_eq!(weights, before);

    // Rigid translation moves all skinned vertices equally
    let rest_local = skel.rest_local_poses();
    let rest_world = skel.eval_world_poses(&rest_local).unwrap();
    let mut shifted_local = rest_local;
    shifted_local[0].pos.x += 0.5;
    let shifted_world = skel.eval_world_poses(&shifted_local).unwrap();
    let deformed = weights.deform_lbs(&verts, &rest_world, &shifted_world).unwrap();
    for (v_rest, v_def) in verts.iter().zip(deformed.iter()) {
        assert!(((*v_def - *v_rest) - Vec3::new(0.5, 0.0, 0.0)).length() <= 1e-6);
    }

    println!("rigging_bones_and_weights: PASS");
}

#[test]
fn rigging_constraints_and_controls() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let skel = default_biped_skeleton();
    let mut locals = skel.rest_local_poses();

    let head = skel.bone_index("head").unwrap();
    let spine = skel.bone_index("spine").unwrap();
    let chest = skel.bone_index("chest").unwrap();
    let thigh_l = skel.bone_index("thigh_l").unwrap();
    let shin_l = skel.bone_index("shin_l").unwrap();
    let foot_l = skel.bone_index("foot_l").unwrap();

    locals[spine].rot = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.35);
    let target = Vec3::new(0.4, 1.65, 1.2);
    let ik_target = Vec3::new(-0.11, 0.08, 0.18);

    apply_constraints(
        &skel,
        &mut locals,
        &[
            RigConstraint::CopyRotation {
                driven: chest,
                source: spine,
                influence: 0.5,
            },
            RigConstraint::AimAt {
                bone: head,
                local_forward: Vec3::new(0.0, 0.0, 1.0),
                world_target: target,
            },
            RigConstraint::TwoBoneIk {
                upper: thigh_l,
                lower: shin_l,
                end: foot_l,
                world_target: ik_target,
                pole_dir: Vec3::new(0.0, 0.0, 1.0),
            },
        ],
    )
    .unwrap();

    let world = skel.eval_world_poses(&locals).unwrap();
    let head_fwd = world[head].rot.rotate_vec(Vec3::new(0.0, 0.0, 1.0)).try_normalize(1e-12).unwrap();
    let to_target = (target - world[head].pos).try_normalize(1e-12).unwrap();
    let ang_err = head_fwd.dot(to_target).clamp(-1.0, 1.0).acos();
    assert!(ang_err <= cfg.quat_angle_tol, "AimAt angular error {ang_err} > tol");

    let ik_err = (world[foot_l].pos - ik_target).length() / skel.rest_height;
    assert!(ik_err <= cfg.foot_drift_tol, "TwoBoneIk error {ik_err} > tol");

    println!("rigging_constraints_and_controls: PASS");
}

#[test]
fn rigging_project_round_trip() {
    let cfg = RiggingConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let skel = default_biped_skeleton();
    let verts = default_biped_mesh_vertices(&skel);
    let weights = SkinWeightTable::bind_by_distance(&skel, &verts, cfg.max_vertices).unwrap();
    let clip = WalkClip::authored_biped_walk(cfg.walk_period_sec);

    let proj = RigProject {
        skeleton: skel,
        weights,
        clip,
    };
    let encoded = proj.to_canonical_string();
    let decoded = RigProject::from_canonical_string(&encoded).unwrap();
    assert_eq!(proj.to_canonical_string(), decoded.to_canonical_string());
    decoded.skeleton.validate(cfg.max_bones).unwrap();
    decoded.weights.validate(cfg.weight_sum_tol).unwrap();

    println!("rigging_project_round_trip: PASS");
}
