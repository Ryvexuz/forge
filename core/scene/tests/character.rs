use scene::character::{
    AreaLightSpec, AtlasLayout, AtlasRegionId, BonePoseTarget, BoneSpec, CameraSpec,
    CharacterBundle, CharacterError, ColliderPrimitive, HairDrapeMode, HairStrand, HairStrandSet,
    MaterialKind, MaterialSpec, PanelSpec, PhysicsRole, PoseSpec, SettledPanelSnapshot,
    SkeletonAsset, StudioLightingSpec, SubMesh, TextureAsset, TurnaroundRig, BSCHAR_MAGIC,
    BSCHAR_SCHEMA,
};

fn sample_bundle() -> CharacterBundle {
    let skeleton = SkeletonAsset {
        bones: vec![
            BoneSpec {
                name: "root".to_owned(),
                parent: None,
                rest_local_pos: [0.0, 0.95, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.15,
                swing_limit_rad: [0.3, 0.3],
                twist_limit_rad: [-0.2, 0.2],
                hinge_axis: None,
                mass_kg: 12.0,
            },
            BoneSpec {
                name: "head".to_owned(),
                parent: Some(0),
                rest_local_pos: [0.0, 0.55, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.22,
                swing_limit_rad: [0.6, 0.6],
                twist_limit_rad: [-0.8, 0.8],
                hinge_axis: Some([1.0, 0.0, 0.0]),
                mass_kg: 4.5,
            },
        ],
    };

    let colliders = vec![
        ColliderPrimitive::Capsule {
            bone: 0,
            a: [0.0, -0.1, 0.0],
            b: [0.0, 0.3, 0.0],
            radius_a: 0.14,
            radius_b: 0.13,
        },
        ColliderPrimitive::Ellipsoid {
            bone: 1,
            center: [0.0, 0.11, 0.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.08, 0.11, 0.095],
        },
    ];

    let materials = vec![
        MaterialSpec {
            name: "skin_head".to_owned(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.74, 0.50, 0.40],
            roughness: 0.42,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.012, 0.004, 0.002],
            sss_weight: 0.85,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.12,
            coat_roughness: 0.28,
            anisotropy: 0.0,
            albedo_tex: Some("head_albedo".to_owned()),
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        MaterialSpec {
            name: "blonde_hair".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.60, 0.46, 0.34],
            roughness: 0.35,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            anisotropy: 0.7,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
    ];

    let textures = vec![TextureAsset {
        id: "head_albedo".to_owned(),
        atlas_region: AtlasRegionId::HeadFace,
        width: 2,
        height: 2,
        channels: 3,
        is_srgb: true,
        data: vec![224, 188, 169, 224, 188, 169, 188, 144, 123, 224, 188, 169],
    }];

    let submeshes = vec![SubMesh {
        name: "head_skin".to_owned(),
        material_id: 0,
        atlas_region: AtlasRegionId::HeadFace,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 1,
        positions: vec![
            [-0.1, 1.5, 0.0],
            [0.1, 1.5, 0.0],
            [0.1, 1.7, 0.0],
            [-0.1, 1.7, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uvs: vec![
            AtlasLayout::HEAD_FACE_FRONT.map_uv(0.0, 0.0),
            AtlasLayout::HEAD_FACE_FRONT.map_uv(1.0, 0.0),
            AtlasLayout::HEAD_FACE_FRONT.map_uv(1.0, 1.0),
            AtlasLayout::HEAD_FACE_FRONT.map_uv(0.0, 1.0),
        ],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
        indices: vec![[0, 1, 2], [0, 2, 3]],
        skin_indices: vec![[1, 0, 0, 0]; 4],
        skin_weights: vec![[0.75, 0.25, 0.0, 0.0]; 4],
        pin_weights: vec![1.0, 1.0, 0.5, 0.5],
        seam_edges: vec![[0, 3]],
        tet_elements: vec![[0, 1, 2, 3]],
    }];

    let hair = HairStrandSet {
        strands: vec![HairStrand {
            points: vec![[0.0, 1.72, 0.0], [0.02, 1.60, -0.08], [0.04, 1.45, -0.10]],
            radii: vec![0.0004, 0.00035, 0.00025],
            uvs: vec![[0.5, 0.0], [0.5, 0.5], [0.5, 1.0]],
            pin_weights: vec![1.0, 0.3, 0.0],
            braid_group: Some(1),
            melanin: 0.14,
            pheomelanin: 0.28,
            roughness: 0.32,
            material_id: 1,
        }],
    };

    let turnaround = TurnaroundRig {
        panels: vec![PanelSpec {
            panel_index: 0,
            viewport_px: [0, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.0, 0.95, 5.2],
                target: [0.0, 0.90, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 18.0,
                near: 0.1,
                far: 20.0,
            },
            pose: PoseSpec {
                name: "front".to_owned(),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: [0.0, 0.0, 0.0, 1.0],
                bone_targets: vec![BonePoseTarget {
                    bone_index: 1,
                    local_rot: [0.0, 0.0, 0.0, 1.0],
                    local_pos_offset: [0.0, 0.0, 0.0],
                }],
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ForwardOverClavicles,
        }],
        lighting: StudioLightingSpec {
            area_lights: vec![AreaLightSpec {
                name: "key".to_owned(),
                center: [-1.5, 2.1, 2.4],
                u_axis: [1.0, 0.0, 0.0],
                v_axis: [0.0, 1.0, 0.0],
                half_extents: [0.9, 1.2],
                color_linear: [1.0, 0.98, 0.96],
                intensity: 3.2,
            }],
            ..StudioLightingSpec::default()
        },
    };

    let settled_panels = vec![SettledPanelSnapshot {
        panel_index: 0,
        bone_world_poses: vec![
            ([0.0, 0.95, 0.0], [0.0, 0.0, 0.0, 1.0]),
            ([0.0, 1.50, 0.0], [0.0, 0.0, 0.0, 1.0]),
        ],
        submesh_positions: vec![submeshes[0].positions.clone()],
        submesh_normals: vec![submeshes[0].normals.clone()],
        submesh_tangents: vec![submeshes[0].tangents.clone()],
        strand_points: vec![hair.strands[0].points.clone()],
    }];

    CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: "studio_character_v1".to_owned(),
        skeleton,
        colliders,
        submeshes,
        hair,
        materials,
        textures,
        turnaround,
        settled_panels,
    }
}

#[test]
fn character_bundle_binary_roundtrip_and_atlas_contract() {
    let bundle = sample_bundle();
    let bytes = bundle.to_bytes().unwrap();
    assert_eq!(&bytes[..8], BSCHAR_MAGIC);
    let decoded = CharacterBundle::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, bundle);

    assert_eq!(AtlasRegionId::HeadFace.dimensions(), (4096, 4096));
    assert_eq!(AtlasRegionId::Eyes.dimensions(), (2048, 2048));
    assert!(AtlasLayout::HEAD_FACE_FRONT.contains(
        AtlasLayout::HEAD_LIP_CENTER[0],
        AtlasLayout::HEAD_LIP_CENTER[1]
    ));
    assert!(AtlasLayout::EYES_IRIS_RECT.contains(
        AtlasLayout::EYES_IRIS_CENTER[0],
        AtlasLayout::EYES_IRIS_CENTER[1]
    ));
    assert!(AtlasLayout::CAMISOLE_FRONT_BODICE.contains(
        AtlasLayout::CAMISOLE_CENTER_FRONT_SEAM_U,
        AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V
    ));

    let temp_dir = std::env::temp_dir().join("broadsword_scene_character_test");
    let file_path = temp_dir.join("test_bundle.bschar");
    bundle.save(&file_path).unwrap();
    let from_disk = CharacterBundle::load(&file_path).unwrap();
    assert_eq!(from_disk, bundle);
    let _ = std::fs::remove_file(&file_path);
    let _ = std::fs::remove_dir(&temp_dir);
}

#[test]
fn character_bundle_validation_rejects_corrupt_inputs() {
    let base = sample_bundle();

    // Non-finite position
    let mut non_finite = base.clone();
    non_finite.submeshes[0].positions[0][1] = f32::NAN;
    assert!(matches!(
        non_finite.validate(),
        Err(CharacterError::NonFinite(_))
    ));

    // Invalid triangle index
    let mut bad_idx = base.clone();
    bad_idx.submeshes[0].indices[0][2] = 99;
    assert!(matches!(
        bad_idx.validate(),
        Err(CharacterError::InvalidIndex { .. })
    ));

    // Unnormalized skin weights
    let mut bad_weights = base.clone();
    bad_weights.submeshes[0].skin_weights[1] = [0.5, 0.1, 0.0, 0.0];
    assert!(matches!(
        bad_weights.validate(),
        Err(CharacterError::UnnormalizedSkinWeights { .. })
    ));

    // Mismatched buffer length
    let mut bad_len = base.clone();
    bad_len.submeshes[0].normals.pop();
    assert!(matches!(
        bad_len.validate(),
        Err(CharacterError::MismatchedLength { .. })
    ));

    // Truncated payload & bad magic & trailing bytes
    let bytes = base.to_bytes().unwrap();
    assert!(matches!(
        CharacterBundle::from_bytes(&bytes[..bytes.len() - 5]),
        Err(CharacterError::Truncated)
    ));
    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        CharacterBundle::from_bytes(&bad_magic),
        Err(CharacterError::BadMagic)
    );
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(
        CharacterBundle::from_bytes(&trailing),
        Err(CharacterError::TrailingBytes(1))
    );
}
