//! Open-licensed artist-authored character ingestion (`.glb` / `.vrm`, Section 14),
//! replacing procedural trigonometric-cage anatomy iteration for lookdev and character rendering.

use std::fs;
use std::path::Path;

use scene::gltf::{import_glb, GlbAlphaMode, GlbDocument, GltfError};

/// Physically-based lookdev role inferred from artist-authored `.glb` / `.vrm` material & mesh names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMaterialRole {
    Skin,
    EyeSclera,
    EyeIris,
    EyeHighlight,
    EyelashOrBrow,
    HairCard,
    Cloth,
    MouthOrInner,
    PbrDefault,
}

/// Inspectable summary of an ingested `.glb` / `.vrm` artist character asset.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCharacterAsset {
    pub doc: GlbDocument,
    pub mesh_count: usize,
    pub primitive_count: usize,
    pub triangle_count: usize,
    pub vertex_count: usize,
    pub embedded_image_count: usize,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub material_roles: Vec<OpenMaterialRole>,
    pub has_vrm_metadata: bool,
}

/// Classifies an artist-authored glTF/VRM material into a Broadsword lookdev role.
#[must_use]
pub fn classify_open_material(
    mat_name: Option<&str>,
    mesh_name: Option<&str>,
    alpha_mode: GlbAlphaMode,
) -> OpenMaterialRole {
    let m = mat_name.unwrap_or("").to_ascii_lowercase();
    let mesh = mesh_name.unwrap_or("").to_ascii_lowercase();
    if m.contains("eyelash") || m.contains("eyeline") || m.contains("brow") || m.contains("lash") {
        return OpenMaterialRole::EyelashOrBrow;
    }
    if m.contains("eyehighlight") || m.contains("eyeextra") || m.contains("cornea") {
        return OpenMaterialRole::EyeHighlight;
    }
    if m.contains("eyeiris") || m.contains("iris") {
        return OpenMaterialRole::EyeIris;
    }
    if m.contains("eyewhite") || m.contains("sclera") || m.contains("eye") {
        return OpenMaterialRole::EyeSclera;
    }
    if m.contains("mouth") || m.contains("teeth") || m.contains("tongue") {
        return OpenMaterialRole::MouthOrInner;
    }
    if m.contains("hair") || mesh.contains("hair") {
        return OpenMaterialRole::HairCard;
    }
    if m.contains("cloth")
        || m.contains("tops")
        || m.contains("bottoms")
        || m.contains("shoes")
        || m.contains("shirt")
        || m.contains("skirt")
        || m.contains("dress")
    {
        return OpenMaterialRole::Cloth;
    }
    if m.contains("skin")
        || m.contains("face")
        || m.contains("body")
        || m.contains("leeperry")
        || (alpha_mode == GlbAlphaMode::Opaque && mesh.contains("face"))
    {
        return OpenMaterialRole::Skin;
    }
    OpenMaterialRole::PbrDefault
}

/// Loads and validates an artist-authored `.glb` or `.vrm` character file from disk.
pub fn load_open_character(path: &Path) -> Result<OpenCharacterAsset, String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("failed to read open character `{}`: {e}", path.display()))?;
    parse_open_character(&bytes).map_err(|e| format!("failed to parse `{}`: {e}", path.display()))
}

/// Parses an in-memory `.glb` or `.vrm` container into [`OpenCharacterAsset`].
pub fn parse_open_character(bytes: &[u8]) -> Result<OpenCharacterAsset, GltfError> {
    let doc = import_glb(bytes)?;
    let mut primitive_count = 0_usize;
    let mut triangle_count = 0_usize;
    let mut vertex_count = 0_usize;
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];

    let mut mat_mesh_hint: Vec<Option<String>> = vec![None; doc.materials.len()];
    for node in &doc.nodes {
        let Some(mi) = node.mesh else {
            continue;
        };
        let Some(mesh) = doc.meshes.get(mi) else {
            continue;
        };
        let wm = &node.world_matrix;
        for prim in &mesh.primitives {
            primitive_count += 1;
            vertex_count += prim.positions.len();
            triangle_count += prim.indices.len() / 3;
            if let Some(mat_idx) = prim.material
                && let Some(slot) = mat_mesh_hint.get_mut(mat_idx)
                && slot.is_none()
            {
                *slot = mesh.name.clone().or_else(|| node.name.clone());
            }
            for &p in &prim.positions {
                let wx = (wm[0][0] * f64::from(p[0])
                    + wm[0][1] * f64::from(p[1])
                    + wm[0][2] * f64::from(p[2])
                    + wm[0][3]) as f32;
                let wy = (wm[1][0] * f64::from(p[0])
                    + wm[1][1] * f64::from(p[1])
                    + wm[1][2] * f64::from(p[2])
                    + wm[1][3]) as f32;
                let wz = (wm[2][0] * f64::from(p[0])
                    + wm[2][1] * f64::from(p[1])
                    + wm[2][2] * f64::from(p[2])
                    + wm[2][3]) as f32;
                for (c, val) in [wx, wy, wz].into_iter().enumerate() {
                    if val.is_finite() {
                        bmin[c] = bmin[c].min(val);
                        bmax[c] = bmax[c].max(val);
                    }
                }
            }
        }
    }
    // Fallback for unreferenced meshes without scene nodes.
    if doc.nodes.iter().all(|n| n.mesh.is_none()) {
        for mesh in &doc.meshes {
            for prim in &mesh.primitives {
                primitive_count += 1;
                vertex_count += prim.positions.len();
                triangle_count += prim.indices.len() / 3;
                for &p in &prim.positions {
                    for c in 0..3 {
                        bmin[c] = bmin[c].min(p[c]);
                        bmax[c] = bmax[c].max(p[c]);
                    }
                }
            }
        }
    }

    let material_roles = doc
        .materials
        .iter()
        .enumerate()
        .map(|(i, m)| {
            classify_open_material(
                m.name.as_deref(),
                mat_mesh_hint.get(i).and_then(|o| o.as_deref()),
                m.alpha_mode,
            )
        })
        .collect();

    Ok(OpenCharacterAsset {
        mesh_count: doc.meshes.len(),
        primitive_count,
        triangle_count,
        vertex_count,
        embedded_image_count: doc.images.len(),
        bounds_min: bmin,
        bounds_max: bmax,
        material_roles,
        has_vrm_metadata: doc.vrm.is_some(),
        doc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_vrm_and_scan_materials() {
        assert_eq!(
            classify_open_material(Some("F00_000_00_EyeIris_00_EYE"), Some("Face.baked"), GlbAlphaMode::Mask),
            OpenMaterialRole::EyeIris
        );
        assert_eq!(
            classify_open_material(Some("F00_000_00_FaceEyelash_00_FACE"), Some("Face.baked"), GlbAlphaMode::Blend),
            OpenMaterialRole::EyelashOrBrow
        );
        assert_eq!(
            classify_open_material(Some("F00_000_Hair_00_HAIR_01"), Some("Hair001.baked"), GlbAlphaMode::Mask),
            OpenMaterialRole::HairCard
        );
        assert_eq!(
            classify_open_material(Some("F00_000_00_Face_00_SKIN"), Some("Face.baked"), GlbAlphaMode::Opaque),
            OpenMaterialRole::Skin
        );
        assert_eq!(
            classify_open_material(Some("F00_006_01_Tops_01_CLOTH"), Some("Body.baked"), GlbAlphaMode::Mask),
            OpenMaterialRole::Cloth
        );
    }
}
