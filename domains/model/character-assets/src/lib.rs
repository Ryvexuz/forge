//! Anatomical character, tailored garment, and braided/wavy hair asset generator
//! plus Section 14 open-licensed artist-authored `.glb` / `.vrm` ingestion (`open_human`).
//!
//! **Section 14 Status:** Procedural trigonometric-cage anatomy iteration (`fit`, `head_eyes`, `body`)
//! is formally deprecated in favor of vetted artist-authored `.glb` / `.vrm` character pipelines;
//! `generate_character_bundle` remains intact solely for minimal CI determinism & serialization smoke tests.

pub mod blend_shapes;
pub mod body;
pub mod fit;
pub mod garments;
pub mod hair;
pub mod head_eyes;
pub mod mesh_ops;
pub mod open_human;
pub mod skeleton_rig;

use scene::character::{
    CharacterBundle, CharacterError, MaterialKind, MaterialSpec, BSCHAR_SCHEMA,
};

#[allow(deprecated)]
pub use fit::{
    fit_bundle_to_reference, measure_landmarks, FitReport, FitTargetConfig, LandmarkMetrics,
    ReferenceSilhouetteProfile,
};
pub use open_human::{
    classify_open_material, load_open_character, parse_open_character, OpenCharacterAsset,
    OpenMaterialRole,
};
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
            hair_strands: 24_000,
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

    // Eliminate C1 normal seams where subdivided head_face_neck meets lips and body_skin collar
    weld_boundary_pair(&mut submeshes, "head_face_neck", "lips", 0.0022, true);
    weld_boundary_pair(&mut submeshes, "head_face_neck", "body_skin", 0.0030, false);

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

/// Welds shading normals (and optionally snaps boundary vertices) between two adjacent SubMeshes
/// so subdivided skin transitions (`head_face_neck <-> lips`, `head_face_neck <-> body_skin`) render
/// without visible normal creases.
pub(crate) fn weld_boundary_pair(
    submeshes: &mut [scene::character::SubMesh],
    a_name: &str,
    b_name: &str,
    max_dist: f32,
    snap_positions: bool,
) {
    let Some(ai) = submeshes.iter().position(|s| s.name == a_name) else {
        return;
    };
    let Some(bi) = submeshes.iter().position(|s| s.name == b_name) else {
        return;
    };
    if ai == bi {
        return;
    }
    let max_d2 = max_dist * max_dist;
    let a_pos = submeshes[ai].positions.clone();
    let a_nrm = submeshes[ai].normals.clone();
    let b_pos = &mut submeshes[bi].positions;
    let b_nrm = &mut submeshes[bi].normals;

    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for j in 0..b_pos.len() {
        let bp = b_pos[j];
        let mut best_d2 = max_d2;
        let mut best_i = None;
        for (i, &ap) in a_pos.iter().enumerate() {
            let dx = ap[0] - bp[0];
            let dy = ap[1] - bp[1];
            let dz = ap[2] - bp[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 < best_d2 {
                best_d2 = d2;
                best_i = Some(i);
            }
        }
        if let Some(i) = best_i {
            pairs.push((i, j));
            let na = a_nrm[i];
            let nb = b_nrm[j];
            let avg = [na[0] + nb[0], na[1] + nb[1], na[2] + nb[2]];
            let l = (avg[0] * avg[0] + avg[1] * avg[1] + avg[2] * avg[2]).sqrt();
            if l > 1e-6 {
                b_nrm[j] = [avg[0] / l, avg[1] / l, avg[2] / l];
            }
            if snap_positions {
                b_pos[j] = a_pos[i];
            }
        }
    }
    let b_nrm_ro = submeshes[bi].normals.clone();
    for (i, j) in pairs {
        submeshes[ai].normals[i] = b_nrm_ro[j];
    }
}

fn build_materials() -> Vec<MaterialSpec> {
    vec![
        // 0: skin_head (neutral albedo multiplier so head_face_albedo renders true warm skin without darkening)
        MaterialSpec {
            name: "skin_head".to_owned(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.92, 0.78, 0.70],
            roughness: 0.40,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.014, 0.0045, 0.0022],
            sss_weight: 0.88,
            sheen: 0.0,
            sheen_roughness: 0.50,
            coat_weight: 0.14,
            coat_roughness: 0.24,
            anisotropy: 0.0,
            albedo_tex: Some("head_albedo".to_owned()),
            normal_tex: Some("head_normal".to_owned()),
            roughness_tex: Some("head_roughness".to_owned()),
            sss_tex: Some("head_sss".to_owned()),
            alpha_tex: None,
        },
        // 1: skin_lips (same material shading & roughness baseline as skin_head so lip outer skirt has zero box halo)
        MaterialSpec {
            name: "skin_lips".to_owned(),
            kind: MaterialKind::Lip,
            base_color_linear: [0.92, 0.78, 0.70],
            roughness: 0.36,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.014, 0.0045, 0.0022],
            sss_weight: 0.88,
            sheen: 0.0,
            sheen_roughness: 0.45,
            coat_weight: 0.16,
            coat_roughness: 0.22,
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
            base_color_linear: [0.92, 0.78, 0.70],
            roughness: 0.42,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.014, 0.0045, 0.0022],
            sss_weight: 0.84,
            sheen: 0.0,
            sheen_roughness: 0.50,
            coat_weight: 0.10,
            coat_roughness: 0.28,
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
            base_color_linear: [0.14, 0.10, 0.075],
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
            base_color_linear: [0.48, 0.36, 0.24],
            roughness: 0.44,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.2,
            anisotropy: 0.55,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        // 8: camisole_cloth (crisp cotton knit)
        MaterialSpec {
            name: "camisole_cloth".to_owned(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.92, 0.91, 0.92],
            roughness: 0.66,
            metallic: 0.0,
            ior: 1.48,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.48,
            sheen_roughness: 0.52,
            coat_weight: 0.0,
            coat_roughness: 0.5,
            anisotropy: 0.0,
            albedo_tex: Some("camisole_albedo".to_owned()),
            normal_tex: Some("camisole_normal".to_owned()),
            roughness_tex: Some("camisole_roughness".to_owned()),
            sss_tex: None,
            alpha_tex: None,
        },
        // 9: leggings_cloth (sleek athletic stretch knit with subtle specular contrast vs cotton camisole)
        MaterialSpec {
            name: "leggings_cloth".to_owned(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.94, 0.94, 0.95],
            roughness: 0.46,
            metallic: 0.0,
            ior: 1.48,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.42,
            sheen_roughness: 0.36,
            coat_weight: 0.05,
            coat_roughness: 0.35,
            anisotropy: 0.0,
            albedo_tex: Some("leggings_albedo".to_owned()),
            normal_tex: Some("leggings_normal".to_owned()),
            roughness_tex: Some("leggings_roughness".to_owned()),
            sss_tex: None,
            alpha_tex: None,
        },
        // 10: hair_blonde (cool neutral champagne-blonde without orange bias)
        MaterialSpec {
            name: "hair_blonde".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.82, 0.75, 0.60],
            roughness: 0.34,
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
        // 11: hair_scalp_roots (champagne-blonde scalp cap & braided hair cards)
        MaterialSpec {
            name: "hair_scalp_roots".to_owned(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.92, 0.88, 0.80],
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
