use scene::character::{
    AtlasLayout, AtlasRegionId, BoneSpec, CharacterBundle, MaterialKind, MaterialSpec,
    PhysicsRole, SkeletonAsset, SubMesh, TextureAsset, BSCHAR_SCHEMA,
};
use texture_author::character_maps::{
    populate_character_textures, synthesize_body_skin, synthesize_camisole_top, synthesize_eyes,
    synthesize_head_face, synthesize_leggings, CharacterTextureConfig,
};

fn sample_rgb(tex: &TextureAsset, u: f32, v: f32) -> [u8; 3] {
    assert_eq!(tex.channels, 3);
    let x = ((u.clamp(0.0, 0.9999) * tex.width as f32).floor() as usize).min(tex.width as usize - 1);
    let y = ((v.clamp(0.0, 0.9999) * tex.height as f32).floor() as usize).min(tex.height as usize - 1);
    let idx = (y * tex.width as usize + x) * 3;
    [tex.data[idx], tex.data[idx + 1], tex.data[idx + 2]]
}

fn sample_scalar(tex: &TextureAsset, u: f32, v: f32) -> f32 {
    assert_eq!(tex.channels, 1);
    let x = ((u.clamp(0.0, 0.9999) * tex.width as f32).floor() as usize).min(tex.width as usize - 1);
    let y = ((v.clamp(0.0, 0.9999) * tex.height as f32).floor() as usize).min(tex.height as usize - 1);
    f32::from(tex.data[y * tex.width as usize + x]) / 255.0
}

fn make_submesh(name: &str, mat_id: u32, region: AtlasRegionId, role: PhysicsRole) -> SubMesh {
    SubMesh {
        name: name.to_owned(),
        material_id: mat_id,
        atlas_region: region,
        physics_role: role,
        layer_id: 0,
        sss_group_id: 1,
        positions: vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.0, 0.1, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        uvs: vec![[0.2, 0.2], [0.4, 0.2], [0.2, 0.4]],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        indices: vec![[0, 1, 2]],
        skin_indices: vec![[0, 0, 0, 0]; 3],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
        pin_weights: vec![1.0; 3],
        seam_edges: Vec::new(),
        tet_elements: Vec::new(),
    }
}

fn make_mat(name: &str, kind: MaterialKind) -> MaterialSpec {
    MaterialSpec {
        name: name.to_owned(),
        kind,
        base_color_linear: [0.5, 0.5, 0.5],
        roughness: 0.5,
        metallic: 0.0,
        ior: 1.4,
        transmission: if kind == MaterialKind::EyeCornea { 0.98 } else { 0.0 },
        sss_radius_m: [0.012, 0.004, 0.002],
        sss_weight: 0.8,
        sheen: 0.0,
        sheen_roughness: 0.5,
        coat_weight: 0.0,
        coat_roughness: 0.2,
        anisotropy: 0.0,
        albedo_tex: None,
        normal_tex: None,
        roughness_tex: None,
        sss_tex: None,
        alpha_tex: None,
    }
}

#[test]
fn full_res_dimensions_match_atlas_contract() {
    let full = CharacterTextureConfig::from_full_res(true);
    assert_eq!(full.region_dimensions(AtlasRegionId::HeadFace), (4096, 4096));
    assert_eq!(full.region_dimensions(AtlasRegionId::BodySkin), (4096, 4096));
    assert_eq!(full.region_dimensions(AtlasRegionId::Eyes), (2048, 2048));
    assert_eq!(full.region_dimensions(AtlasRegionId::CamisoleTop), (4096, 4096));
    assert_eq!(full.region_dimensions(AtlasRegionId::Leggings), (4096, 4096));
}

#[test]
fn head_face_landmarks_and_calibration() {
    let cfg = CharacterTextureConfig::from_full_res(false);
    let head = synthesize_head_face(&cfg);
    assert_eq!(head.albedo.width, 512);
    assert!(head.albedo.is_srgb);

    let normal = head.normal.as_ref().expect("head normal map");
    let rough = head.roughness.as_ref().expect("head roughness map");
    let sss = head.sss_thickness.as_ref().expect("head sss map");
    assert!(!normal.is_srgb && !rough.is_srgb && !sss.is_srgb);

    // Forehead calibrated intrinsic warm-ivory diffuse reflectance (~[238, 206, 189])
    let forehead_rgb = sample_rgb(&head.albedo, 0.35, 0.64);
    assert!(
        forehead_rgb[0] >= 220 && forehead_rgb[0] <= 248
            && forehead_rgb[1] >= 180 && forehead_rgb[1] <= 220
            && forehead_rgb[2] >= 160 && forehead_rgb[2] <= 205,
        "unexpected forehead skin RGB: {forehead_rgb:?}"
    );

    // Lips at HEAD_LIP_CENTER: rose-peach (~#C57E76) & glossy roughness (~0.18)
    let lip_rgb = sample_rgb(
        &head.albedo,
        AtlasLayout::HEAD_LIP_CENTER[0],
        AtlasLayout::HEAD_LIP_CENTER[1] - 0.015,
    );
    assert!(
        lip_rgb[0] > lip_rgb[1] + 40 && lip_rgb[0] > lip_rgb[2] + 45,
        "lips should be rose-peach: {lip_rgb:?}"
    );
    let lip_r = sample_scalar(
        rough,
        AtlasLayout::HEAD_LIP_CENTER[0],
        AtlasLayout::HEAD_LIP_CENTER[1] - 0.015,
    );
    let cheek_r = sample_scalar(rough, 0.16, 0.28);
    assert!(
        lip_r < 0.28 && cheek_r > 0.38 && lip_r < cheek_r - 0.12,
        "lip roughness ({lip_r}) should be much glossier than matte cheek ({cheek_r})"
    );

    // Eyebrows at HEAD_LEFT_BROW_CENTER / HEAD_RIGHT_BROW_CENTER darker ash-blonde than forehead
    let brow_l = sample_rgb(
        &head.albedo,
        AtlasLayout::HEAD_LEFT_BROW_CENTER[0],
        AtlasLayout::HEAD_LEFT_BROW_CENTER[1],
    );
    let brow_r = sample_rgb(
        &head.albedo,
        AtlasLayout::HEAD_RIGHT_BROW_CENTER[0],
        AtlasLayout::HEAD_RIGHT_BROW_CENTER[1],
    );
    assert!(brow_l[0] < forehead_rgb[0] - 20, "left brow {brow_l:?} vs forehead {forehead_rgb:?}");
    assert!(brow_r[0] < forehead_rgb[0] - 20, "right brow {brow_r:?} vs forehead {forehead_rgb:?}");

    // Ears & lips have higher SSS scatter than thick jaw/cheek
    let ear_sss = sample_scalar(sss, 0.80, 0.20);
    let cheek_sss = sample_scalar(sss, 0.16, 0.28);
    assert!(
        ear_sss > cheek_sss + 0.20,
        "ear SSS ({ear_sss}) should exceed cheek SSS ({cheek_sss})"
    );

    // Normal map has genuine detail (not all flat [128, 128, 255])
    let non_flat = normal
        .data
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|px| (px[0] as i32 - 128).abs() > 2 || (px[1] as i32 - 128).abs() > 2)
        .count();
    assert!(non_flat > 1000, "expected detailed skin normal relief, got {non_flat} texels");

    // Hair-strand region [0.05..0.65, 0.78..0.97] has blonde root-to-tip gradient,
    // roughness in ~0.32..0.40, and zero SSS.
    let hair_root = sample_rgb(&head.albedo, 0.35, 0.79);
    let hair_mid = sample_rgb(&head.albedo, 0.35, 0.91);
    assert!(
        hair_mid[0] > hair_root[0] + 30 && hair_mid[0] >= 165 && hair_mid[2] >= 120,
        "hair region should transition from taupe root ({hair_root:?}) to sunlit cream-blonde ({hair_mid:?})"
    );
    let hair_r = sample_scalar(rough, 0.35, 0.91);
    assert!((0.30..=0.42).contains(&hair_r), "hair roughness {hair_r}");
    let hair_sss = sample_scalar(sss, 0.35, 0.91);
    assert!(hair_sss <= 0.01, "hair SSS should be 0.0, got {hair_sss}");
}

#[test]
fn body_skin_and_eyes_calibration() {
    let cfg = CharacterTextureConfig::from_full_res(false);
    let body = synthesize_body_skin(&cfg);
    let body_rough = body.roughness.as_ref().unwrap();
    let body_sss = body.sss_thickness.as_ref().unwrap();

    // Torso skin seamlessly matches HeadFace range
    let torso_rgb = sample_rgb(&body.albedo, 0.18, 0.18);
    assert!(torso_rgb[0] >= 215 && torso_rgb[0] <= 248, "torso RGB {torso_rgb:?}");
    // Cleavage upper slope has warm highlight & smoother sheen
    let cleavage_rgb = sample_rgb(&body.albedo, AtlasLayout::BODY_CLEAVAGE_U - 0.05, 0.34);
    assert!(cleavage_rgb[0] >= torso_rgb[0] - 5, "cleavage {cleavage_rgb:?} vs {torso_rgb:?}");
    let shoulder_r = sample_scalar(body_rough, 0.26, 0.60);
    assert!((0.33..=0.48).contains(&shoulder_r), "shoulder roughness {shoulder_r}");
    // Fingers have higher SSS than mid torso
    let finger_sss = sample_scalar(body_sss, 0.25, 0.94);
    let torso_sss = sample_scalar(body_sss, 0.15, 0.15);
    assert!(finger_sss > torso_sss + 0.20, "finger sss {finger_sss} vs torso {torso_sss}");

    // Eyes: pupil dark, iris blue-grey, limbal dark, sclera off-white
    let eyes = synthesize_eyes(&cfg);
    assert_eq!(eyes.albedo.width, 256);
    let pupil = sample_rgb(
        &eyes.albedo,
        AtlasLayout::EYES_IRIS_CENTER[0],
        AtlasLayout::EYES_IRIS_CENTER[1],
    );
    assert!(pupil[0] < 25 && pupil[1] < 25 && pupil[2] < 25, "pupil should be black: {pupil:?}");

    let iris_mid = sample_rgb(
        &eyes.albedo,
        AtlasLayout::EYES_IRIS_CENTER[0] + 0.115,
        AtlasLayout::EYES_IRIS_CENTER[1],
    );
    assert!(
        iris_mid[2] >= iris_mid[0] && iris_mid[1] > 60,
        "iris stroma should be cool blue-grey: {iris_mid:?}"
    );

    let limbal = sample_rgb(
        &eyes.albedo,
        AtlasLayout::EYES_IRIS_CENTER[0] + 0.176,
        AtlasLayout::EYES_IRIS_CENTER[1],
    );
    assert!(
        limbal[0] < iris_mid[0] && limbal[2] < iris_mid[2],
        "limbal ring ({limbal:?}) should be darker than mid-iris ({iris_mid:?})"
    );

    let sclera = sample_rgb(&eyes.albedo, 0.72, 0.50);
    assert!(
        sclera[0] >= 220 && sclera[0] <= 246 && sclera[1] >= 215 && sclera[2] >= 210,
        "sclera should be calibrated warm-white (unclipped): {sclera:?}"
    );
}

#[test]
fn garments_seams_colorimetry_and_roughness() {
    let cfg = CharacterTextureConfig::from_full_res(false);
    let cami = synthesize_camisole_top(&cfg);
    let cami_norm = cami.normal.as_ref().unwrap();
    let cami_rough = cami.roughness.as_ref().unwrap();

    // Intrinsic athletic white reflectance (~[243, 241, 243] sRGB -> #CFCBCD lit, never clipped 255)
    let body_rgb = sample_rgb(&cami.albedo, 0.24, 0.35);
    assert!(
        body_rgb[0] >= 232 && body_rgb[0] <= 250 && body_rgb[2] <= 250,
        "camisole albedo should match ~[243, 241, 243] intrinsic reflectance: {body_rgb:?}"
    );
    // Delicate white-on-white seam line along CAMISOLE_LEFT_PRINCESS_SEAM_U subtly darker than flat fabric
    let seam_rgb = sample_rgb(&cami.albedo, AtlasLayout::CAMISOLE_LEFT_PRINCESS_SEAM_U, 0.35);
    assert!(
        seam_rgb[0] < body_rgb[0] - 5 && seam_rgb[0] >= 218,
        "seam {seam_rgb:?} should show subtle white-on-white shadow vs {body_rgb:?}"
    );

    let cami_r = sample_scalar(cami_rough, 0.24, 0.35);
    assert!((0.50..=0.66).contains(&cami_r), "camisole roughness {cami_r}");

    // Leggings intrinsic matte white reflectance (~[245, 243, 246] sRGB -> #D5D2D6 lit, never clipped 255)
    let leg = synthesize_leggings(&cfg);
    let leg_rough = leg.roughness.as_ref().unwrap();
    let leg_rgb = sample_rgb(&leg.albedo, 0.25, 0.40);
    assert!(
        leg_rgb[0] >= 235 && leg_rgb[0] <= 252 && leg_rgb[2] <= 252,
        "leggings albedo should match ~[245, 243, 246] intrinsic reflectance: {leg_rgb:?}"
    );
    let rise_rgb = sample_rgb(&leg.albedo, AtlasLayout::LEGGINGS_LEFT_RISE_SEAM_U, 0.40);
    assert!(
        rise_rgb[0] < leg_rgb[0] - 5 && rise_rgb[0] >= 218,
        "rise seam {rise_rgb:?} should show subtle white-on-white tone vs {leg_rgb:?}"
    );
    let leg_r = sample_scalar(leg_rough, 0.25, 0.40);
    assert!((0.54..=0.69).contains(&leg_r), "leggings roughness {leg_r}");

    // Camisole normal map has seam & weave relief
    let seam_nonflat = cami_norm
        .data
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|px| (px[0] as i32 - 128).abs() > 3 || (px[1] as i32 - 128).abs() > 3)
        .count();
    assert!(seam_nonflat > 500, "camisole normal should have knit & seam relief");
}

#[test]
fn populate_character_textures_roundtrips_and_preserves_cornea_hair() {
    let mut bundle = CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: "test_char".to_owned(),
        skeleton: SkeletonAsset {
            bones: vec![BoneSpec {
                name: "root".to_owned(),
                parent: None,
                rest_local_pos: [0.0, 0.0, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.2,
                swing_limit_rad: [0.5, 0.5],
                twist_limit_rad: [-0.5, 0.5],
                hinge_axis: None,
                mass_kg: 10.0,
            }],
        },
        materials: vec![
            make_mat("head_skin", MaterialKind::SkinSss),
            make_mat("body_skin", MaterialKind::SkinSss),
            make_mat("eye_iris", MaterialKind::EyeIris),
            make_mat("eye_cornea", MaterialKind::EyeCornea),
            make_mat("camisole", MaterialKind::Cloth),
            make_mat("leggings", MaterialKind::Cloth),
            make_mat("hair", MaterialKind::Hair),
        ],
        submeshes: vec![
            make_submesh("head", 0, AtlasRegionId::HeadFace, PhysicsRole::SoftTissue),
            make_submesh("body", 1, AtlasRegionId::BodySkin, PhysicsRole::SoftTissue),
            make_submesh("iris", 2, AtlasRegionId::Eyes, PhysicsRole::StaticEyeOrLash),
            make_submesh("cornea", 3, AtlasRegionId::Eyes, PhysicsRole::StaticEyeOrLash),
            make_submesh("top", 4, AtlasRegionId::CamisoleTop, PhysicsRole::ClothTop),
            make_submesh("leggings", 5, AtlasRegionId::Leggings, PhysicsRole::ClothLeggings),
        ],
        ..CharacterBundle::default()
    };

    populate_character_textures(&mut bundle, false);
    // Calling a second time must upsert without duplicating IDs
    populate_character_textures(&mut bundle, false);

    assert_eq!(bundle.textures.len(), 15);
    bundle.validate().expect("populated bundle must validate");

    assert_eq!(bundle.materials[0].albedo_tex.as_deref(), Some("head_face_albedo"));
    assert_eq!(bundle.materials[0].normal_tex.as_deref(), Some("head_face_normal"));
    assert_eq!(bundle.materials[0].roughness_tex.as_deref(), Some("head_face_roughness"));
    assert_eq!(bundle.materials[0].sss_tex.as_deref(), Some("head_face_sss"));
    assert_eq!(bundle.materials[0].base_color_linear, [1.0, 1.0, 1.0]);

    assert_eq!(bundle.materials[1].albedo_tex.as_deref(), Some("body_skin_albedo"));
    assert_eq!(bundle.materials[2].albedo_tex.as_deref(), Some("eyes_albedo"));
    assert!(bundle.materials[3].albedo_tex.is_none(), "cornea must stay clear");
    assert_eq!(bundle.materials[4].albedo_tex.as_deref(), Some("camisole_albedo"));
    assert_eq!(bundle.materials[5].albedo_tex.as_deref(), Some("leggings_albedo"));
    assert!(bundle.materials[6].albedo_tex.is_none(), "hair must not bind cloth/skin tex");

    let bytes = bundle.to_bytes().expect("serialize");
    let decoded = CharacterBundle::from_bytes(&bytes).expect("deserialize");
    assert_eq!(decoded.textures.len(), 15);
    assert_eq!(decoded.materials, bundle.materials);

    // Determinism check
    let a = synthesize_head_face(&CharacterTextureConfig::from_full_res(false));
    let b = synthesize_head_face(&CharacterTextureConfig::from_full_res(false));
    assert_eq!(a, b);
}

#[test]
fn cli_author_character_textures_roundtrips_bschar() {
    let bundle = CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: "cli_test_char".to_owned(),
        skeleton: SkeletonAsset {
            bones: vec![BoneSpec {
                name: "root".to_owned(),
                parent: None,
                rest_local_pos: [0.0, 0.0, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.2,
                swing_limit_rad: [0.5, 0.5],
                twist_limit_rad: [-0.5, 0.5],
                hinge_axis: None,
                mass_kg: 10.0,
            }],
        },
        materials: vec![
            make_mat("head_skin", MaterialKind::SkinSss),
            make_mat("camisole", MaterialKind::Cloth),
        ],
        submeshes: vec![
            make_submesh("head", 0, AtlasRegionId::HeadFace, PhysicsRole::SoftTissue),
            make_submesh("top", 1, AtlasRegionId::CamisoleTop, PhysicsRole::ClothTop),
        ],
        ..CharacterBundle::default()
    };

    let dir = std::env::temp_dir().join("broadsword_texture_author_cli_test");
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let in_path = dir.join("rest.bschar");
    let out_path = dir.join("textured.bschar");
    bundle.save(&in_path).expect("save rest bundle");

    let exe = env!("CARGO_BIN_EXE_author_character_textures");
    let status = std::process::Command::new(exe)
        .args([
            "--in",
            in_path.to_str().unwrap(),
            "--out",
            out_path.to_str().unwrap(),
            "--scale",
            "8",
        ])
        .status()
        .expect("run author_character_textures");
    assert!(status.success(), "CLI exited with {status}");

    let textured = CharacterBundle::load(&out_path).expect("load textured bundle");
    textured.validate().expect("validate CLI output");
    assert_eq!(textured.textures.len(), 15);
    assert_eq!(
        textured.materials[0].albedo_tex.as_deref(),
        Some("head_face_albedo")
    );
    assert_eq!(
        textured.materials[1].albedo_tex.as_deref(),
        Some("camisole_albedo")
    );

    let _ = std::fs::remove_file(&in_path);
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_dir(&dir);
}
