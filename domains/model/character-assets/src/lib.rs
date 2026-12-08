//! Anatomical character, tailored garment, and braided/wavy hair asset generator
//! producing ADR-0004-compliant `core/scene::character::CharacterBundle` (`.bschar`) assets.

pub mod body;
pub mod fit;
pub mod garments;
pub mod hair;
pub mod head_eyes;
pub mod mesh_ops;
pub mod skeleton_rig;

use scene::character::{
    CharacterBundle, CharacterError, MaterialKind, MaterialSpec, BSCHAR_SCHEMA,
};

pub use fit::{fit_bundle_to_reference, measure_landmarks, FitReport, FitTargetConfig, LandmarkMetrics};
pub use skeleton_rig::{build_anatomical_rig, AnatomicalRig, BoneIds};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharacterGenConfig {
    pub subdiv_levels: usize,
    pub hair_strands: usize,
}

impl Default for CharacterGenConfig {
    fn default() -> Self {
        Self {
            subdiv_levels: 2,
            hair_strands: 16_000,
        }
    }
}

/// Builds the complete validated `CharacterBundle` (42-bone skeleton, colliders,
/// subdivided & sculpted anatomical head/eyes/body/hands, tailored camisole & leggings,
/// braided + wavy blonde hair groom, materials, and calibrated 4-panel `TurnaroundRig`).
pub fn generate_character_bundle(cfg: &CharacterGenConfig) -> Result<CharacterBundle, CharacterError> {
    let rig = build_anatomical_rig();
    let colliders = skeleton_rig::build_colliders(&rig);
    let turnaround = skeleton_rig::build_turnaround_rig(&rig);
    let materials = build_materials();

    let body_skin = body::build_body_submesh(&rig, cfg.subdiv_levels, 2);
    let head_and_eyes = head_eyes::build_head_and_eyes(
        &rig,
        cfg.subdiv_levels,
        0,  // skin_head
        1,  // skin_lips
        3,  // eye_cornea
        4,  // eye_iris
        5,  // eye_sclera
        6,  // eyelash
        7,  // eyebrow
        11, // hair_scalp_roots cap
    );
    let (camisole_top, camisole_straps, leggings) = garments::build_garment_submeshes(
        &rig,
        &body_skin,
        cfg.subdiv_levels,
        8, // camisole_cloth
        9, // leggings_cloth
    );

    let mut submeshes = Vec::with_capacity(11);
    submeshes.extend(head_and_eyes);
    submeshes.push(body_skin);
    submeshes.push(camisole_top);
    submeshes.push(camisole_straps);
    submeshes.push(leggings);

    let hair = hair::build_hair_groom(cfg.hair_strands, 10);

    let bundle = CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: "studio_character_v1".to_owned(),
        skeleton: rig.asset,
        colliders,
        submeshes,
        hair,
        materials,
        textures: Vec::new(),
        turnaround,
        settled_panels: Vec::new(),
    };

    bundle.validate()?;
    Ok(bundle)
}

fn build_materials() -> Vec<MaterialSpec> {
    vec![
        // 0: skin_head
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
            sheen_roughness: 0.50,
            coat_weight: 0.10,
            coat_roughness: 0.28,
            anisotropy: 0.0,
            albedo_tex: Some("head_albedo".to_owned()),
            normal_tex: Some("head_normal".to_owned()),
            roughness_tex: Some("head_roughness".to_owned()),
            sss_tex: Some("head_sss".to_owned()),
            alpha_tex: None,
        },
        // 1: skin_lips
        MaterialSpec {
            name: "skin_lips".to_owned(),
            kind: MaterialKind::Lip,
            base_color_linear: [0.58, 0.28, 0.25],
            roughness: 0.26,
            metallic: 0.0,
            ior: 1.42,
            transmission: 0.0,
            sss_radius_m: [0.010, 0.003, 0.002],
            sss_weight: 0.80,
            sheen: 0.0,
            sheen_roughness: 0.40,
            coat_weight: 0.25,
            coat_roughness: 0.16,
            anisotropy: 0.0,
            albedo_tex: Some("head_albedo".to_owned()),
            normal_tex: Some("head_normal".to_owned()),
            roughness_tex: Some("head_roughness".to_owned()),
            sss_tex: Some("head_sss".to_owned()),
            alpha_tex: None,
        },
        // 2: skin_body
        MaterialSpec {
            name: "skin_body".to_owned(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.74, 0.50, 0.40],
            roughness: 0.44,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.012, 0.004, 0.002],
            sss_weight: 0.82,
            sheen: 0.0,
            sheen_roughness: 0.50,
            coat_weight: 0.08,
            coat_roughness: 0.30,
            anisotropy: 0.0,
            albedo_tex: Some("body_albedo".to_owned()),
            normal_tex: Some("body_normal".to_owned()),
            roughness_tex: Some("body_roughness".to_owned()),
            sss_tex: Some("body_sss".to_owned()),
            alpha_tex: None,
        },
        // 3: eye_cornea (refractive dome ior = 1.376)
        MaterialSpec {
            name: "eye_cornea".to_owned(),
            kind: MaterialKind::EyeCornea,
            base_color_linear: [1.0, 1.0, 1.0],
            roughness: 0.02,
            metallic: 0.0,
            ior: 1.376,
            transmission: 1.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.15,
            coat_roughness: 0.02,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 4: eye_iris
        MaterialSpec {
            name: "eye_iris".to_owned(),
            kind: MaterialKind::EyeIris,
            base_color_linear: [0.22, 0.30, 0.36],
            roughness: 0.18,
            metallic: 0.0,
            ior: 1.38,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.0,
            albedo_tex: Some("eyes_albedo".to_owned()),
            normal_tex: Some("eyes_normal".to_owned()),
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 5: eye_sclera
        MaterialSpec {
            name: "eye_sclera".to_owned(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.90, 0.87, 0.85],
            roughness: 0.16,
            metallic: 0.0,
            ior: 1.38,
            transmission: 0.0,
            sss_radius_m: [0.006, 0.003, 0.002],
            sss_weight: 0.40,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.45,
            coat_roughness: 0.04,
            anisotropy: 0.0,
            albedo_tex: Some("eyes_albedo".to_owned()),
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 6: eyelash
        MaterialSpec {
            name: "eyelash".to_owned(),
            kind: MaterialKind::Eyelash,
            base_color_linear: [0.08, 0.06, 0.045],
            roughness: 0.42,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.4,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 7: eyebrow
        MaterialSpec {
            name: "eyebrow".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.26, 0.18, 0.12],
            roughness: 0.40,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.65,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 8: camisole_cloth
        MaterialSpec {
            name: "camisole_cloth".to_owned(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.68, 0.66, 0.67],
            roughness: 0.58,
            metallic: 0.0,
            ior: 1.48,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.55,
            sheen_roughness: 0.45,
            coat_weight: 0.0,
            coat_roughness: 0.5,
            anisotropy: 0.0,
            albedo_tex: Some("camisole_albedo".to_owned()),
            normal_tex: Some("camisole_normal".to_owned()),
            roughness_tex: Some("camisole_roughness".to_owned()),
            sss_tex: None,
            alpha_tex: None,
        },
        // 9: leggings_cloth
        MaterialSpec {
            name: "leggings_cloth".to_owned(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.70, 0.68, 0.70],
            roughness: 0.62,
            metallic: 0.0,
            ior: 1.48,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.50,
            sheen_roughness: 0.48,
            coat_weight: 0.0,
            coat_roughness: 0.5,
            anisotropy: 0.0,
            albedo_tex: Some("leggings_albedo".to_owned()),
            normal_tex: Some("leggings_normal".to_owned()),
            roughness_tex: Some("leggings_roughness".to_owned()),
            sss_tex: None,
            alpha_tex: None,
        },
        // 10: hair_blonde (warm golden cream-blonde)
        MaterialSpec {
            name: "hair_blonde".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.85, 0.72, 0.48],
            roughness: 0.32,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            anisotropy: 0.78,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 11: hair_scalp_roots (warm blonde scalp + braided/layered hair card chart on HeadFace [0.05..0.65, 0.78..0.97])
        MaterialSpec {
            name: "hair_scalp_roots".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.82, 0.69, 0.47],
            roughness: 0.36,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.15,
            anisotropy: 0.75,
            albedo_tex: Some("head_albedo".to_owned()),
            normal_tex: Some("head_normal".to_owned()),
            roughness_tex: Some("head_roughness".to_owned()),
            sss_tex: None,
            alpha_tex: None,
        },
    ]
}
