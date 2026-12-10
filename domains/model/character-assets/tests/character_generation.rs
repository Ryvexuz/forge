use std::collections::HashSet;

#[allow(deprecated)]
use character_assets::{
    build_anatomical_rig, fit_bundle_to_reference, generate_character_bundle, measure_landmarks,
    CharacterGenConfig, FitTargetConfig,
};
use rigging_tools::{clamp_pose_to_limits, deform_dqs, invert_world_poses, LocalPose, Quat};
use scene::character::{AtlasLayout, CharacterBundle, MaterialKind, PhysicsRole};

#[test]
fn character_bundle_generation_validation_and_roundtrip() {
    let cfg = CharacterGenConfig {
        subdiv_levels: 1,
        hair_strands: 480,
    };
    let bundle = generate_character_bundle(&cfg).expect("bundle generation");
    bundle.validate().expect("bundle validation");

    let bytes = bundle.to_bytes().expect("to_bytes");
    let decoded = CharacterBundle::from_bytes(&bytes).expect("from_bytes");
    assert_eq!(decoded, bundle);

    // 42-bone skeleton and 4 turnaround panels
    assert_eq!(bundle.skeleton.bones.len(), 42);
    assert_eq!(bundle.turnaround.panels.len(), 4);
    assert!(bundle.colliders.len() >= 17);

    // Every panel pose satisfies JointLimits
    let rig = build_anatomical_rig();
    for panel in &bundle.turnaround.panels {
        let mut locals: Vec<LocalPose> = rig.skeleton.rest_local_poses();
        for bt in &panel.pose.bone_targets {
            locals[bt.bone_index].rot = Quat {
                x: bt.local_rot[0],
                y: bt.local_rot[1],
                z: bt.local_rot[2],
                w: bt.local_rot[3],
            };
        }
        let report = clamp_pose_to_limits(&rig.skeleton, &rig.limits, &mut locals).unwrap();
        assert!(
            report.max_violation_before_rad <= 1e-6,
            "panel {} pose violated joint limits by {} rad",
            panel.panel_index,
            report.max_violation_before_rad
        );
    }
}

#[test]
fn character_submeshes_atlas_seams_eyes_and_tets() {
    let bundle = generate_character_bundle(&CharacterGenConfig {
        subdiv_levels: 1,
        hair_strands: 300,
    })
    .unwrap();

    let names: HashSet<&str> = bundle.submeshes.iter().map(|s| s.name.as_str()).collect();
    for req in [
        "head_face_neck",
        "lips",
        "eye_sclera",
        "eye_iris",
        "eye_cornea",
        "eyelashes",
        "eyebrows",
        "hair_scalp_cap",
        "hair_braid_and_locks",
        "body_skin",
        "camisole_top",
        "camisole_straps",
        "leggings",
    ] {
        assert!(names.contains(req), "missing submesh {req}");
    }

    let hair_cards = bundle.submeshes.iter().find(|s| s.name == "hair_braid_and_locks").unwrap();
    assert_eq!(hair_cards.physics_role, PhysicsRole::HairCardOrBraid);
    for &uv in &hair_cards.uvs {
        assert!(
            uv[0] >= 0.05 && uv[0] <= 0.65 && uv[1] >= 0.78 && uv[1] <= 0.97,
            "hair_braid_and_locks UV {uv:?} out of HeadFace hair chart [0.05..0.65, 0.78..0.97]"
        );
    }

    // Eye cornea refractive material + front placement relative to concave iris
    let cornea = bundle.submeshes.iter().find(|s| s.name == "eye_cornea").unwrap();
    let iris = bundle.submeshes.iter().find(|s| s.name == "eye_iris").unwrap();
    let cornea_mat = &bundle.materials[cornea.material_id as usize];
    assert_eq!(cornea_mat.kind, MaterialKind::EyeCornea);
    assert!((cornea_mat.ior - 1.376).abs() < 1e-4);
    assert!((cornea_mat.transmission - 1.0).abs() < 1e-4);

    let max_cornea_z = cornea.positions.iter().map(|p| p[2]).fold(f32::NEG_INFINITY, f32::max);
    let max_iris_z = iris.positions.iter().map(|p| p[2]).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_cornea_z > max_iris_z + 0.001,
        "cornea apex {max_cornea_z} must sit in front of iris {max_iris_z}"
    );

    // Iris UVs sit inside AtlasLayout::EYES_IRIS_RECT
    for uv in &iris.uvs {
        assert!(
            AtlasLayout::EYES_IRIS_RECT.contains(uv[0], uv[1]),
            "iris UV {uv:?} out of EYES_IRIS_RECT"
        );
    }

    // SSS isolation: skin shares group 1, eyes/lashes != 1, cloth == 0
    let head = bundle.submeshes.iter().find(|s| s.name == "head_face_neck").unwrap();
    let body = bundle.submeshes.iter().find(|s| s.name == "body_skin").unwrap();
    assert_eq!(head.sss_group_id, 1);
    assert_eq!(body.sss_group_id, 1);
    assert_ne!(cornea.sss_group_id, 1);
    assert_ne!(iris.sss_group_id, 1);
    assert!(!body.tet_elements.is_empty(), "body_skin must include bust/glute tet_elements");

    // Garments: layer ordering, seam_edges, and AtlasLayout compliance
    let camisole = bundle.submeshes.iter().find(|s| s.name == "camisole_top").unwrap();
    let straps = bundle.submeshes.iter().find(|s| s.name == "camisole_straps").unwrap();
    let leggings = bundle.submeshes.iter().find(|s| s.name == "leggings").unwrap();

    assert_eq!(leggings.layer_id, 1);
    assert_eq!(leggings.physics_role, PhysicsRole::ClothLeggings);
    assert!(!leggings.seam_edges.is_empty());
    // Leggings must never receive arm/hand/clavicle weights
    for (vi, si) in leggings.skin_indices.iter().enumerate() {
        for k in 0..4 {
            if leggings.skin_weights[vi][k] > 0.0 {
                assert!(
                    !(13..=30).contains(&si[k]),
                    "leggings vertex {vi} grabbed arm/hand bone {}",
                    si[k]
                );
            }
        }
    }

    assert_eq!(camisole.layer_id, 2);
    assert_eq!(camisole.physics_role, PhysicsRole::ClothTop);
    assert!(!camisole.seam_edges.is_empty());
    for (vi, si) in camisole.skin_indices.iter().enumerate() {
        for k in 0..4 {
            if camisole.skin_weights[vi][k] > 0.0 {
                assert!(
                    !(13..=38).contains(&si[k]),
                    "camisole vertex {vi} grabbed limb bone {}",
                    si[k]
                );
            }
        }
    }

    assert_eq!(straps.layer_id, 2);
    assert_eq!(straps.physics_role, PhysicsRole::ClothStrap);

    // Verify warm golden cream-blonde hair melanin/pheomelanin range & face clearance
    assert!(
        bundle.hair.strands.iter().all(|s| s.melanin >= 0.035 && s.melanin <= 0.09 && s.pheomelanin >= 0.13 && s.pheomelanin <= 0.24),
        "hair melanin/pheomelanin out of warm blonde range"
    );
    for (si, st) in bundle.hair.strands.iter().enumerate() {
        for &[px, py, pz] in &st.points {
            if py < 1.64 && py > 1.48 && pz > 0.025 {
                assert!(
                    px.abs() >= 0.056,
                    "strand {si} point ({px:.4}, {py:.4}, {pz:.4}) intrudes across eyes/face"
                );
            }
        }
    }

    // Verify no bust_l/r or glute_l/r colliders (bones 11, 12, 39, 40)
    for col in &bundle.colliders {
        let b_idx = match col {
            scene::character::ColliderPrimitive::Capsule { bone, .. } => *bone,
            scene::character::ColliderPrimitive::Ellipsoid { bone, .. } => *bone,
        };
        assert!(
            !matches!(b_idx, 11 | 12 | 39 | 40),
            "soft-tissue bone {b_idx} must not have an inner collider"
        );
    }

    // Verify arm/torso weight isolation on body_skin
    for (vi, p) in body.positions.iter().enumerate() {
        let ax = p[0].abs();
        let py = p[1];
        if py < 1.28 && ax < 0.160 {
            for k in 0..4 {
                if body.skin_weights[vi][k] > 0.0 {
                    assert!(
                        !(13..=30).contains(&body.skin_indices[vi][k]),
                        "torso vertex {vi} at ({:.3}, {:.3}) grabbed arm/clav bone {}",
                        p[0],
                        py,
                        body.skin_indices[vi][k]
                    );
                }
            }
        }
        if py < 1.30 && character_assets::skeleton_rig::is_body_arm_vertex(f64::from(p[0]), f64::from(py)) {
            for k in 0..4 {
                if body.skin_weights[vi][k] > 0.0 {
                    assert!(
                        (14..=30).contains(&body.skin_indices[vi][k]),
                        "arm vertex {vi} at ({:.3}, {:.3}) grabbed torso bone {}",
                        p[0],
                        py,
                        body.skin_indices[vi][k]
                    );
                }
            }
        }
    }

    // Verify zero initial penetration of camisole_top and leggings outside body_skin torso/leg surface
    let torso_verts: Vec<usize> = (0..body.positions.len())
        .filter(|&vi| !(14..=30).contains(&body.skin_indices[vi][0]))
        .collect();
    for cloth in [camisole, leggings] {
        for (vi, &cp) in cloth.positions.iter().enumerate() {
            let mut best_d2 = f32::INFINITY;
            let mut best_bi = 0_usize;
            for &bi in &torso_verts {
                let bp = body.positions[bi];
                if (bp[1] - cp[1]).abs() > 0.05 {
                    continue;
                }
                let dx = cp[0] - bp[0];
                let dy = cp[1] - bp[1];
                let dz = cp[2] - bp[2];
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_bi = bi;
                }
            }
            if best_d2.is_finite() {
                let bp = body.positions[best_bi];
                let bn = body.normals[best_bi];
                let sd = (cp[0] - bp[0]) * bn[0] + (cp[1] - bp[1]) * bn[1] + (cp[2] - bp[2]) * bn[2];
                assert!(
                    sd > -0.001,
                    "{} vertex {vi} at {:?} clipped inside body_skin (sd={sd:.5})",
                    cloth.name,
                    cp
                );
            }
        }
    }

    // Every submesh has valid [0..1] UVs and unit normals/tangents
    for sub in &bundle.submeshes {
        for &uv in &sub.uvs {
            assert!(
                uv[0] >= 0.0 && uv[0] <= 1.0 && uv[1] >= 0.0 && uv[1] <= 1.0,
                "{} UV out of [0..1]: {uv:?}",
                sub.name
            );
        }
        for &t in &sub.tangents {
            let len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-3, "{} tangent not unit length", sub.name);
            assert!((t[3].abs() - 1.0).abs() < 1e-4);
        }
    }

    // Check camisole_top has vertices around sweetheart neckline, princess seams, and bottom hem
    assert!(camisole
        .uvs
        .iter()
        .any(|uv| (uv[0] - AtlasLayout::CAMISOLE_CENTER_FRONT_SEAM_U).abs() < 0.02));
    assert!(camisole
        .uvs
        .iter()
        .any(|uv| (uv[0] - AtlasLayout::CAMISOLE_LEFT_PRINCESS_SEAM_U).abs() < 0.03));
    assert!(camisole
        .uvs
        .iter()
        .any(|uv| (uv[0] - AtlasLayout::CAMISOLE_RIGHT_PRINCESS_SEAM_U).abs() < 0.03));

    // Hair groom includes pinned occipital 3-strand braid + cascade waves
    let braid_count = bundle
        .hair
        .strands
        .iter()
        .filter(|s| s.braid_group == Some(1))
        .count();
    let free_count = bundle
        .hair
        .strands
        .iter()
        .filter(|s| s.braid_group.is_none())
        .count();
    assert!(braid_count >= 36, "expected >=36 braid strands, got {braid_count}");
    assert!(free_count >= 100, "expected >=100 free/cascade strands, got {free_count}");
}

#[test]
fn dqs_deformation_and_reference_fitting() {
    let mut bundle = generate_character_bundle(&CharacterGenConfig {
        subdiv_levels: 1,
        hair_strands: 240,
    })
    .unwrap();

    // Test DQS skinning of body_skin using Panel 0 arm-abducted pose
    let rig = build_anatomical_rig();
    let rest_inv = invert_world_poses(&rig.rest_world);
    let mut locals = rig.skeleton.rest_local_poses();
    for bt in &bundle.turnaround.panels[0].pose.bone_targets {
        locals[bt.bone_index].rot = Quat {
            x: bt.local_rot[0],
            y: bt.local_rot[1],
            z: bt.local_rot[2],
            w: bt.local_rot[3],
        };
    }
    let posed_world = rig.skeleton.eval_world_poses(&locals).unwrap();

    let body = bundle.submeshes.iter().find(|s| s.name == "body_skin").unwrap();
    let rest_pos: Vec<_> = body
        .positions
        .iter()
        .map(|p| rigging_tools::Vec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2])))
        .collect();
    let rest_norm: Vec<_> = body
        .normals
        .iter()
        .map(|n| rigging_tools::Vec3::new(f64::from(n[0]), f64::from(n[1]), f64::from(n[2])))
        .collect();
    let idx: Vec<[usize; 4]> = body
        .skin_indices
        .iter()
        .map(|s| [s[0] as usize, s[1] as usize, s[2] as usize, s[3] as usize])
        .collect();
    let w: Vec<[f64; 4]> = body
        .skin_weights
        .iter()
        .map(|s| [f64::from(s[0]), f64::from(s[1]), f64::from(s[2]), f64::from(s[3])])
        .collect();

    let (def_pos, def_norm) =
        deform_dqs(&rest_pos, &rest_norm, &posed_world, &rest_inv, &idx, &w).unwrap();
    assert_eq!(def_pos.len(), rest_pos.len());
    assert!(def_pos.iter().all(|p| p.is_finite()));
    assert!(def_norm.iter().all(|n| (n.length() - 1.0).abs() < 1e-6));

    // Verify Panel 0 and Panel 2 keep 100% of body/hand/finger vertices inside camera horizontal frustum!
    for pi in [0_usize, 2] {
        let panel = &bundle.turnaround.panels[pi];
        let mut p_locals = rig.skeleton.rest_local_poses();
        for bt in &panel.pose.bone_targets {
            p_locals[bt.bone_index].rot = Quat {
                x: bt.local_rot[0],
                y: bt.local_rot[1],
                z: bt.local_rot[2],
                w: bt.local_rot[3],
            };
        }
        let p_world = rig.skeleton.eval_world_poses(&p_locals).unwrap();
        let (p_def, _) = deform_dqs(&rest_pos, &rest_norm, &p_world, &rest_inv, &idx, &w).unwrap();
        let root_rot = Quat {
            x: panel.pose.root_rot[0],
            y: panel.pose.root_rot[1],
            z: panel.pose.root_rot[2],
            w: panel.pose.root_rot[3],
        };
        let asp = (panel.viewport_px[2] as f64) / (panel.viewport_px[3] as f64);
        let tan_half_y = (panel.camera.fov_y_deg.to_radians() * 0.5).tan();
        let eye = panel.camera.eye;
        for pt in &p_def {
            let wp = root_rot.rotate_vec(*pt);
            let dz = (eye[2] - wp.z).max(0.1);
            let half_w = dz * tan_half_y * asp;
            let rel_x = (wp.x - eye[0]).abs();
            assert!(
                rel_x < half_w - 0.005,
                "panel {pi} vertex ({:.3}, {:.3}, {:.3}) clips outside horizontal frustum ({rel_x:.3} >= {:.3})",
                wp.x,
                wp.y,
                wp.z,
                half_w
            );
        }
    }

    // Test fit_bundle_to_reference sculpt landmark fitting (legacy procedural CI smoke check)
    let before = measure_landmarks(&bundle);
    let fit_cfg = FitTargetConfig {
        waist_half_width_m: before.waist_half_width_m - 0.012,
        hip_half_width_m: before.hip_half_width_m + 0.010,
        bust_projection_z_m: before.bust_max_z_m + 0.010,
        ..FitTargetConfig::default()
    };
    #[allow(deprecated)]
    let report = fit_bundle_to_reference(&mut bundle, &fit_cfg).unwrap();
    assert!(report.displaced_vertices > 50);
    assert!(report.after.waist_half_width_m < report.before.waist_half_width_m);
    assert!(report.after.hip_half_width_m > report.before.hip_half_width_m);
    assert!(report.after.bust_max_z_m > report.before.bust_max_z_m);
    bundle.validate().unwrap();
}

#[test]
fn production_subdiv_level_2_generates_clean_high_res_mesh() {
    let bundle = generate_character_bundle(&CharacterGenConfig {
        subdiv_levels: 2,
        hair_strands: 1200,
    })
    .unwrap();
    bundle.validate().unwrap();

    let total_tris: usize = bundle.submeshes.iter().map(|s| s.indices.len()).sum();
    assert!(
        total_tris > 40_000,
        "expected >40k triangles at subdiv=2, got {total_tris}"
    );
}
