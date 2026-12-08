//! Versioned binary character exchange contract (`BSCHAR01`, schema 1).
//!
//! Serves as the ADR-0004-compliant shared exchange layer across `character-assets`,
//! `texture-author`, `soft-body`, `path-tracer`, and `studio-render`.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

pub const BSCHAR_MAGIC: &[u8; 8] = b"BSCHAR01";
pub const BSCHAR_SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CharacterError {
    Io(String),
    BadMagic,
    UnsupportedSchema(u32),
    Truncated,
    TrailingBytes(usize),
    InvalidUtf8,
    InvalidEnumTag { kind: &'static str, tag: u8 },
    NonFinite(&'static str),
    InvalidIndex { what: &'static str, index: usize, len: usize },
    InvalidTopology(&'static str),
    MismatchedLength { what: &'static str, expected: usize, found: usize },
    UnnormalizedSkinWeights { submesh: usize, vertex: usize, sum: String },
    InvalidQuaternion(&'static str),
    InvalidValue(&'static str),
    DuplicateId(String),
}

impl fmt::Display for CharacterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for CharacterError {}

impl From<io::Error> for CharacterError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// UV atlas region identifier. Each region maps to a dedicated texture set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AtlasRegionId {
    HeadFace = 0,
    BodySkin = 1,
    Eyes = 2,
    CamisoleTop = 3,
    Leggings = 4,
}

impl AtlasRegionId {
    pub const ALL: [Self; 5] = [
        Self::HeadFace,
        Self::BodySkin,
        Self::Eyes,
        Self::CamisoleTop,
        Self::Leggings,
    ];

    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::HeadFace | Self::BodySkin | Self::CamisoleTop | Self::Leggings => (4096, 4096),
            Self::Eyes => (2048, 2048),
        }
    }

    fn to_tag(self) -> u8 {
        self as u8
    }

    fn from_tag(tag: u8) -> Result<Self, CharacterError> {
        match tag {
            0 => Ok(Self::HeadFace),
            1 => Ok(Self::BodySkin),
            2 => Ok(Self::Eyes),
            3 => Ok(Self::CamisoleTop),
            4 => Ok(Self::Leggings),
            _ => Err(CharacterError::InvalidEnumTag {
                kind: "AtlasRegionId",
                tag,
            }),
        }
    }
}

/// Normalized `[0..1]` UV chart rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtlasRect {
    pub u_min: f32,
    pub u_max: f32,
    pub v_min: f32,
    pub v_max: f32,
}

impl AtlasRect {
    pub const fn new(u_min: f32, u_max: f32, v_min: f32, v_max: f32) -> Self {
        Self {
            u_min,
            u_max,
            v_min,
            v_max,
        }
    }

    pub fn contains(self, u: f32, v: f32) -> bool {
        u >= self.u_min && u <= self.u_max && v >= self.v_min && v <= self.v_max
    }

    pub fn map_uv(self, local_u: f32, local_v: f32) -> [f32; 2] {
        [
            self.u_min + local_u * (self.u_max - self.u_min),
            self.v_min + local_v * (self.v_max - self.v_min),
        ]
    }

    pub fn unmap_uv(self, u: f32, v: f32) -> [f32; 2] {
        let du = (self.u_max - self.u_min).max(1e-8);
        let dv = (self.v_max - self.v_min).max(1e-8);
        [(u - self.u_min) / du, (v - self.v_min) / dv]
    }
}

/// Shared UV chart and landmark contract between geometry (`character-assets`)
/// and texture synthesis (`texture-author`).
pub struct AtlasLayout;

impl AtlasLayout {
    // HeadFace (4096x4096)
    pub const HEAD_FACE_FRONT: AtlasRect = AtlasRect::new(0.05, 0.65, 0.05, 0.75);
    pub const HEAD_FACE_EARS: AtlasRect = AtlasRect::new(0.68, 0.95, 0.05, 0.35);
    pub const HEAD_FACE_NECK: AtlasRect = AtlasRect::new(0.68, 0.95, 0.38, 0.95);
    pub const HEAD_LIP_CENTER: [f32; 2] = [0.35, 0.22];
    pub const HEAD_LIP_WIDTH: f32 = 0.14;
    pub const HEAD_LEFT_EYE_CENTER: [f32; 2] = [0.24, 0.48];
    pub const HEAD_RIGHT_EYE_CENTER: [f32; 2] = [0.46, 0.48];
    pub const HEAD_LEFT_BROW_CENTER: [f32; 2] = [0.24, 0.56];
    pub const HEAD_RIGHT_BROW_CENTER: [f32; 2] = [0.46, 0.56];

    // BodySkin (4096x4096)
    pub const BODY_FRONT_TORSO: AtlasRect = AtlasRect::new(0.04, 0.48, 0.04, 0.52);
    pub const BODY_CLEAVAGE_U: f32 = 0.26;
    pub const BODY_BACK_TORSO: AtlasRect = AtlasRect::new(0.52, 0.96, 0.04, 0.52);
    pub const BODY_ARMS_HANDS: AtlasRect = AtlasRect::new(0.04, 0.48, 0.56, 0.96);
    pub const BODY_LEGS_ANKLES: AtlasRect = AtlasRect::new(0.52, 0.96, 0.56, 0.96);

    // Eyes (2048x2048)
    pub const EYES_IRIS_RECT: AtlasRect = AtlasRect::new(0.05, 0.45, 0.05, 0.45);
    pub const EYES_IRIS_CENTER: [f32; 2] = [0.25, 0.25];
    pub const EYES_PUPIL_RADIUS: f32 = 0.06;
    pub const EYES_IRIS_RADIUS: f32 = 0.18;
    pub const EYES_LIMBAL_RING_INNER: f32 = 0.17;
    pub const EYES_LIMBAL_RING_OUTER: f32 = 0.185;
    pub const EYES_SCLERA_RECT: AtlasRect = AtlasRect::new(0.50, 0.95, 0.05, 0.95);

    // CamisoleTop (4096x4096)
    pub const CAMISOLE_FRONT_BODICE: AtlasRect = AtlasRect::new(0.05, 0.55, 0.05, 0.65);
    pub const CAMISOLE_CENTER_FRONT_SEAM_U: f32 = 0.30;
    pub const CAMISOLE_LEFT_PRINCESS_SEAM_U: f32 = 0.18;
    pub const CAMISOLE_RIGHT_PRINCESS_SEAM_U: f32 = 0.42;
    pub const CAMISOLE_SWEETHEART_NECKLINE_V: f32 = 0.62;
    pub const CAMISOLE_CURVED_BOTTOM_HEM_V: f32 = 0.08;
    pub const CAMISOLE_BACK_PANEL: AtlasRect = AtlasRect::new(0.58, 0.95, 0.05, 0.65);
    pub const CAMISOLE_STRAPS_BINDING: AtlasRect = AtlasRect::new(0.05, 0.95, 0.70, 0.95);

    // Leggings (4096x4096)
    pub const LEGGINGS_LEFT_LEG: AtlasRect = AtlasRect::new(0.05, 0.48, 0.05, 0.82);
    pub const LEGGINGS_RIGHT_LEG: AtlasRect = AtlasRect::new(0.52, 0.95, 0.05, 0.82);
    pub const LEGGINGS_LEFT_RISE_SEAM_U: f32 = 0.48;
    pub const LEGGINGS_RIGHT_RISE_SEAM_U: f32 = 0.52;
    pub const LEGGINGS_ANKLE_CUFF_V_MIN: f32 = 0.05;
    pub const LEGGINGS_ANKLE_CUFF_V_MAX: f32 = 0.09;
    pub const LEGGINGS_WAISTBAND: AtlasRect = AtlasRect::new(0.05, 0.95, 0.85, 0.96);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhysicsRole {
    RigidCollider = 0,
    SoftTissue = 1,
    ClothTop = 2,
    ClothStrap = 3,
    ClothLeggings = 4,
    StaticEyeOrLash = 5,
    HairCardOrBraid = 6,
}

impl PhysicsRole {
    fn to_tag(self) -> u8 {
        self as u8
    }

    fn from_tag(tag: u8) -> Result<Self, CharacterError> {
        match tag {
            0 => Ok(Self::RigidCollider),
            1 => Ok(Self::SoftTissue),
            2 => Ok(Self::ClothTop),
            3 => Ok(Self::ClothStrap),
            4 => Ok(Self::ClothLeggings),
            5 => Ok(Self::StaticEyeOrLash),
            6 => Ok(Self::HairCardOrBraid),
            _ => Err(CharacterError::InvalidEnumTag {
                kind: "PhysicsRole",
                tag,
            }),
        }
    }
}

/// Self-contained character submesh owning per-vertex geometry, skinning, and physics bindings.
#[derive(Clone, Debug, PartialEq)]
pub struct SubMesh {
    pub name: String,
    pub material_id: u32,
    pub atlas_region: AtlasRegionId,
    pub physics_role: PhysicsRole,
    /// Layer ordering for cloth/skin separation: `0` = skin, `1` = leggings, `2` = camisole/straps.
    pub layer_id: u8,
    /// Isolates random-walk subsurface scattering across internal interfaces (e.g., skin vs eyes/mouth).
    pub sss_group_id: u32,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub indices: Vec<[u32; 3]>,
    pub skin_indices: Vec<[u16; 4]>,
    pub skin_weights: Vec<[f32; 4]>,
    /// `0.0` = fully dynamic, `1.0` = pinned to skinned body/hem.
    pub pin_weights: Vec<f32>,
    /// High-stiffness seam constraints (princess seams, rise seams, waistbands).
    pub seam_edges: Vec<[u32; 2]>,
    /// Tetrahedral elements for soft-tissue adipose/bust/gluteal volume preservation.
    pub tet_elements: Vec<[u32; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HairStrand {
    pub points: Vec<[f32; 3]>,
    pub radii: Vec<f32>,
    pub uvs: Vec<[f32; 2]>,
    pub pin_weights: Vec<f32>,
    pub braid_group: Option<u32>,
    pub melanin: f32,
    pub pheomelanin: f32,
    pub roughness: f32,
    pub material_id: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HairStrandSet {
    pub strands: Vec<HairStrand>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoneSpec {
    pub name: String,
    pub parent: Option<usize>,
    pub rest_local_pos: [f64; 3],
    pub rest_local_rot: [f64; 4],
    pub length: f64,
    pub swing_limit_rad: [f64; 2],
    pub twist_limit_rad: [f64; 2],
    pub hinge_axis: Option<[f64; 3]>,
    pub mass_kg: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkeletonAsset {
    pub bones: Vec<BoneSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColliderPrimitive {
    Capsule {
        bone: usize,
        a: [f64; 3],
        b: [f64; 3],
        radius_a: f64,
        radius_b: f64,
    },
    Ellipsoid {
        bone: usize,
        center: [f64; 3],
        axes: [[f64; 3]; 3],
        radii: [f64; 3],
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextureAsset {
    pub id: String,
    pub atlas_region: AtlasRegionId,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub is_srgb: bool,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaterialKind {
    SkinSss = 0,
    EyeCornea = 1,
    EyeIris = 2,
    Lip = 3,
    Hair = 4,
    Cloth = 5,
    Eyelash = 6,
}

impl MaterialKind {
    fn to_tag(self) -> u8 {
        self as u8
    }

    fn from_tag(tag: u8) -> Result<Self, CharacterError> {
        match tag {
            0 => Ok(Self::SkinSss),
            1 => Ok(Self::EyeCornea),
            2 => Ok(Self::EyeIris),
            3 => Ok(Self::Lip),
            4 => Ok(Self::Hair),
            5 => Ok(Self::Cloth),
            6 => Ok(Self::Eyelash),
            _ => Err(CharacterError::InvalidEnumTag {
                kind: "MaterialKind",
                tag,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MaterialSpec {
    pub name: String,
    pub kind: MaterialKind,
    pub base_color_linear: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub ior: f32,
    pub transmission: f32,
    pub sss_radius_m: [f32; 3],
    pub sss_weight: f32,
    pub sheen: f32,
    pub sheen_roughness: f32,
    pub coat_weight: f32,
    pub coat_roughness: f32,
    pub anisotropy: f32,
    pub albedo_tex: Option<String>,
    pub normal_tex: Option<String>,
    pub roughness_tex: Option<String>,
    pub sss_tex: Option<String>,
    pub alpha_tex: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CameraSpec {
    pub eye: [f64; 3],
    pub target: [f64; 3],
    pub up: [f64; 3],
    pub fov_y_deg: f64,
    pub near: f64,
    pub far: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BonePoseTarget {
    pub bone_index: usize,
    pub local_rot: [f64; 4],
    pub local_pos_offset: [f64; 3],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoseSpec {
    pub name: String,
    pub root_pos: [f64; 3],
    pub root_rot: [f64; 4],
    pub bone_targets: Vec<BonePoseTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HairDrapeMode {
    ForwardOverClavicles = 0,
    LeftProfileSweep = 1,
    BehindShoulders = 2,
    ThreeQuarterSweep = 3,
}

impl HairDrapeMode {
    fn to_tag(self) -> u8 {
        self as u8
    }

    fn from_tag(tag: u8) -> Result<Self, CharacterError> {
        match tag {
            0 => Ok(Self::ForwardOverClavicles),
            1 => Ok(Self::LeftProfileSweep),
            2 => Ok(Self::BehindShoulders),
            3 => Ok(Self::ThreeQuarterSweep),
            _ => Err(CharacterError::InvalidEnumTag {
                kind: "HairDrapeMode",
                tag,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelSpec {
    pub panel_index: u32,
    pub viewport_px: [u32; 4],
    pub camera: CameraSpec,
    pub pose: PoseSpec,
    pub light_scale: [f32; 3],
    pub hair_drape_target: HairDrapeMode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AreaLightSpec {
    pub name: String,
    pub center: [f32; 3],
    pub u_axis: [f32; 3],
    pub v_axis: [f32; 3],
    pub half_extents: [f32; 2],
    pub color_linear: [f32; 3],
    pub intensity: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StudioLightingSpec {
    pub area_lights: Vec<AreaLightSpec>,
    pub backdrop_top_srgb: [u8; 3],
    pub backdrop_mid_srgb: [u8; 3],
    pub backdrop_bot_srgb: [u8; 3],
    pub floor_bounce_linear: [f32; 3],
    pub exposure_ev: f32,
}

impl Default for StudioLightingSpec {
    fn default() -> Self {
        Self {
            area_lights: Vec::new(),
            backdrop_top_srgb: [189, 186, 184],
            backdrop_mid_srgb: [205, 204, 202],
            backdrop_bot_srgb: [213, 212, 210],
            floor_bounce_linear: [0.65, 0.64, 0.63],
            exposure_ev: 0.0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnaroundRig {
    pub panels: Vec<PanelSpec>,
    pub lighting: StudioLightingSpec,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettledPanelSnapshot {
    pub panel_index: u32,
    pub bone_world_poses: Vec<([f64; 3], [f64; 4])>,
    pub submesh_positions: Vec<Vec<[f32; 3]>>,
    pub submesh_normals: Vec<Vec<[f32; 3]>>,
    pub submesh_tangents: Vec<Vec<[f32; 4]>>,
    pub strand_points: Vec<Vec<[f32; 3]>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CharacterBundle {
    pub schema_version: u32,
    pub name: String,
    pub skeleton: SkeletonAsset,
    pub colliders: Vec<ColliderPrimitive>,
    pub submeshes: Vec<SubMesh>,
    pub hair: HairStrandSet,
    pub materials: Vec<MaterialSpec>,
    pub textures: Vec<TextureAsset>,
    pub turnaround: TurnaroundRig,
    pub settled_panels: Vec<SettledPanelSnapshot>,
}

impl Default for CharacterBundle {
    fn default() -> Self {
        Self {
            schema_version: BSCHAR_SCHEMA,
            name: String::new(),
            skeleton: SkeletonAsset::default(),
            colliders: Vec::new(),
            submeshes: Vec::new(),
            hair: HairStrandSet::default(),
            materials: Vec::new(),
            textures: Vec::new(),
            turnaround: TurnaroundRig::default(),
            settled_panels: Vec::new(),
        }
    }
}

fn check_f32_slice(slice: &[f32], what: &'static str) -> Result<(), CharacterError> {
    if slice.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(CharacterError::NonFinite(what))
    }
}

fn check_f64_slice(slice: &[f64], what: &'static str) -> Result<(), CharacterError> {
    if slice.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(CharacterError::NonFinite(what))
    }
}

fn check_unit_quat(q: [f64; 4], what: &'static str) -> Result<(), CharacterError> {
    check_f64_slice(&q, what)?;
    let n2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !n2.is_finite() || (n2.sqrt() - 1.0).abs() > 1e-3 {
        return Err(CharacterError::InvalidQuaternion(what));
    }
    Ok(())
}

impl CharacterBundle {
    pub fn validate(&self) -> Result<(), CharacterError> {
        if self.schema_version != BSCHAR_SCHEMA {
            return Err(CharacterError::UnsupportedSchema(self.schema_version));
        }

        let bone_count = self.skeleton.bones.len();
        for (bi, bone) in self.skeleton.bones.iter().enumerate() {
            check_f64_slice(&bone.rest_local_pos, "BoneSpec.rest_local_pos")?;
            check_unit_quat(bone.rest_local_rot, "BoneSpec.rest_local_rot")?;
            check_f64_slice(&bone.swing_limit_rad, "BoneSpec.swing_limit_rad")?;
            check_f64_slice(&bone.twist_limit_rad, "BoneSpec.twist_limit_rad")?;
            if !bone.length.is_finite() || bone.length < 0.0 {
                return Err(CharacterError::InvalidValue("BoneSpec.length"));
            }
            if !bone.mass_kg.is_finite() || bone.mass_kg < 0.0 {
                return Err(CharacterError::InvalidValue("BoneSpec.mass_kg"));
            }
            if bone.swing_limit_rad[0] < 0.0 || bone.swing_limit_rad[1] < 0.0 {
                return Err(CharacterError::InvalidValue("BoneSpec.swing_limit_rad"));
            }
            if bone.twist_limit_rad[0] > bone.twist_limit_rad[1] {
                return Err(CharacterError::InvalidValue("BoneSpec.twist_limit_rad"));
            }
            if let Some(axis) = bone.hinge_axis {
                check_f64_slice(&axis, "BoneSpec.hinge_axis")?;
                let len2 = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
                if len2 <= 1e-12 {
                    return Err(CharacterError::InvalidValue("BoneSpec.hinge_axis"));
                }
            }
            if let Some(p) = bone.parent {
                if p >= bone_count || p == bi {
                    return Err(CharacterError::InvalidIndex {
                        what: "BoneSpec.parent",
                        index: p,
                        len: bone_count,
                    });
                }
            }
        }

        // Acyclic skeleton check
        for start in 0..bone_count {
            let mut cur = self.skeleton.bones[start].parent;
            let mut steps = 0usize;
            while let Some(p) = cur {
                steps += 1;
                if steps > bone_count || p == start {
                    return Err(CharacterError::InvalidTopology("SkeletonAsset cycle"));
                }
                cur = self.skeleton.bones[p].parent;
            }
        }

        for col in &self.colliders {
            match col {
                ColliderPrimitive::Capsule {
                    bone,
                    a,
                    b,
                    radius_a,
                    radius_b,
                } => {
                    if *bone >= bone_count {
                        return Err(CharacterError::InvalidIndex {
                            what: "ColliderPrimitive::Capsule.bone",
                            index: *bone,
                            len: bone_count,
                        });
                    }
                    check_f64_slice(a, "ColliderPrimitive::Capsule.a")?;
                    check_f64_slice(b, "ColliderPrimitive::Capsule.b")?;
                    if !radius_a.is_finite()
                        || *radius_a < 0.0
                        || !radius_b.is_finite()
                        || *radius_b < 0.0
                    {
                        return Err(CharacterError::InvalidValue(
                            "ColliderPrimitive::Capsule.radius",
                        ));
                    }
                }
                ColliderPrimitive::Ellipsoid {
                    bone,
                    center,
                    axes,
                    radii,
                } => {
                    if *bone >= bone_count {
                        return Err(CharacterError::InvalidIndex {
                            what: "ColliderPrimitive::Ellipsoid.bone",
                            index: *bone,
                            len: bone_count,
                        });
                    }
                    check_f64_slice(center, "ColliderPrimitive::Ellipsoid.center")?;
                    for row in axes {
                        check_f64_slice(row, "ColliderPrimitive::Ellipsoid.axes")?;
                    }
                    check_f64_slice(radii, "ColliderPrimitive::Ellipsoid.radii")?;
                    if radii.iter().any(|&r| r <= 0.0) {
                        return Err(CharacterError::InvalidValue(
                            "ColliderPrimitive::Ellipsoid.radii",
                        ));
                    }
                }
            }
        }

        let mat_count = self.materials.len();
        for mat in &self.materials {
            check_f32_slice(&mat.base_color_linear, "MaterialSpec.base_color_linear")?;
            check_f32_slice(&mat.sss_radius_m, "MaterialSpec.sss_radius_m")?;
            for (val, label) in [
                (mat.roughness, "MaterialSpec.roughness"),
                (mat.metallic, "MaterialSpec.metallic"),
                (mat.transmission, "MaterialSpec.transmission"),
                (mat.sss_weight, "MaterialSpec.sss_weight"),
                (mat.sheen, "MaterialSpec.sheen"),
                (mat.sheen_roughness, "MaterialSpec.sheen_roughness"),
                (mat.coat_weight, "MaterialSpec.coat_weight"),
                (mat.coat_roughness, "MaterialSpec.coat_roughness"),
                (mat.anisotropy, "MaterialSpec.anisotropy"),
            ] {
                if !val.is_finite() || val < 0.0 {
                    return Err(CharacterError::InvalidValue(label));
                }
            }
            if !mat.ior.is_finite() || mat.ior < 1.0 {
                return Err(CharacterError::InvalidValue("MaterialSpec.ior"));
            }
            if mat.sss_radius_m.iter().any(|&r| r < 0.0) {
                return Err(CharacterError::InvalidValue("MaterialSpec.sss_radius_m"));
            }
        }

        let mut tex_ids = HashSet::with_capacity(self.textures.len());
        for tex in &self.textures {
            if tex.id.is_empty() || !tex_ids.insert(tex.id.as_str()) {
                return Err(CharacterError::DuplicateId(tex.id.clone()));
            }
            if tex.width == 0 || tex.height == 0 || !matches!(tex.channels, 1 | 3 | 4) {
                return Err(CharacterError::InvalidValue("TextureAsset dimensions"));
            }
            let expected_len = (tex.width as usize)
                .checked_mul(tex.height as usize)
                .and_then(|px| px.checked_mul(tex.channels as usize))
                .ok_or(CharacterError::InvalidValue("TextureAsset size overflow"))?;
            if tex.data.len() != expected_len {
                return Err(CharacterError::MismatchedLength {
                    what: "TextureAsset.data",
                    expected: expected_len,
                    found: tex.data.len(),
                });
            }
        }

        for (si, sub) in self.submeshes.iter().enumerate() {
            if (sub.material_id as usize) >= mat_count {
                return Err(CharacterError::InvalidIndex {
                    what: "SubMesh.material_id",
                    index: sub.material_id as usize,
                    len: mat_count,
                });
            }
            let v_count = sub.positions.len();
            for (len, what) in [
                (sub.normals.len(), "SubMesh.normals"),
                (sub.uvs.len(), "SubMesh.uvs"),
                (sub.tangents.len(), "SubMesh.tangents"),
                (sub.skin_indices.len(), "SubMesh.skin_indices"),
                (sub.skin_weights.len(), "SubMesh.skin_weights"),
                (sub.pin_weights.len(), "SubMesh.pin_weights"),
            ] {
                if len != v_count {
                    return Err(CharacterError::MismatchedLength {
                        what,
                        expected: v_count,
                        found: len,
                    });
                }
            }

            for (vi, p) in sub.positions.iter().enumerate() {
                check_f32_slice(p, "SubMesh.positions")?;
                check_f32_slice(&sub.normals[vi], "SubMesh.normals")?;
                check_f32_slice(&sub.uvs[vi], "SubMesh.uvs")?;
                check_f32_slice(&sub.tangents[vi], "SubMesh.tangents")?;
                let w_hand = sub.tangents[vi][3];
                if (w_hand.abs() - 1.0).abs() > 1e-4 {
                    return Err(CharacterError::InvalidValue("SubMesh.tangents.w"));
                }
                let pin = sub.pin_weights[vi];
                if !pin.is_finite() || !(0.0..=1.0).contains(&pin) {
                    return Err(CharacterError::InvalidValue("SubMesh.pin_weights"));
                }
                let weights = sub.skin_weights[vi];
                check_f32_slice(&weights, "SubMesh.skin_weights")?;
                if weights.iter().any(|&w| w < 0.0) {
                    return Err(CharacterError::InvalidValue("SubMesh.skin_weights"));
                }
                let sum: f64 = weights.iter().map(|&w| f64::from(w)).sum();
                if (sum - 1.0).abs() > 1e-3 {
                    return Err(CharacterError::UnnormalizedSkinWeights {
                        submesh: si,
                        vertex: vi,
                        sum: format!("{sum:.6}"),
                    });
                }
                for (k, &idx) in sub.skin_indices[vi].iter().enumerate() {
                    if (weights[k] > 0.0 || bone_count > 0) && (idx as usize) >= bone_count {
                        return Err(CharacterError::InvalidIndex {
                            what: "SubMesh.skin_indices",
                            index: idx as usize,
                            len: bone_count,
                        });
                    }
                }
            }

            for &[a, b, c] in &sub.indices {
                for idx in [a, b, c] {
                    if (idx as usize) >= v_count {
                        return Err(CharacterError::InvalidIndex {
                            what: "SubMesh.indices",
                            index: idx as usize,
                            len: v_count,
                        });
                    }
                }
                if a == b || b == c || c == a {
                    return Err(CharacterError::InvalidTopology("SubMesh degenerate triangle"));
                }
            }

            for &[a, b] in &sub.seam_edges {
                if (a as usize) >= v_count || (b as usize) >= v_count || a == b {
                    return Err(CharacterError::InvalidTopology("SubMesh.seam_edges"));
                }
            }

            for &[a, b, c, d] in &sub.tet_elements {
                for idx in [a, b, c, d] {
                    if (idx as usize) >= v_count {
                        return Err(CharacterError::InvalidIndex {
                            what: "SubMesh.tet_elements",
                            index: idx as usize,
                            len: v_count,
                        });
                    }
                }
                if a == b || a == c || a == d || b == c || b == d || c == d {
                    return Err(CharacterError::InvalidTopology("SubMesh.tet_elements"));
                }
            }
        }

        for strand in &self.hair.strands {
            let m = strand.points.len();
            if m < 2 {
                return Err(CharacterError::InvalidTopology("HairStrand points < 2"));
            }
            for (len, what) in [
                (strand.radii.len(), "HairStrand.radii"),
                (strand.uvs.len(), "HairStrand.uvs"),
                (strand.pin_weights.len(), "HairStrand.pin_weights"),
            ] {
                if len != m {
                    return Err(CharacterError::MismatchedLength {
                        what,
                        expected: m,
                        found: len,
                    });
                }
            }
            for i in 0..m {
                check_f32_slice(&strand.points[i], "HairStrand.points")?;
                check_f32_slice(&strand.uvs[i], "HairStrand.uvs")?;
                if !strand.radii[i].is_finite() || strand.radii[i] <= 0.0 {
                    return Err(CharacterError::InvalidValue("HairStrand.radii"));
                }
                if !strand.pin_weights[i].is_finite()
                    || !(0.0..=1.0).contains(&strand.pin_weights[i])
                {
                    return Err(CharacterError::InvalidValue("HairStrand.pin_weights"));
                }
            }
            if !strand.melanin.is_finite()
                || !(0.0..=1.0).contains(&strand.melanin)
                || !strand.pheomelanin.is_finite()
                || !(0.0..=1.0).contains(&strand.pheomelanin)
                || !strand.roughness.is_finite()
                || !(0.0..=1.0).contains(&strand.roughness)
            {
                return Err(CharacterError::InvalidValue("HairStrand properties"));
            }
            if (strand.material_id as usize) >= mat_count {
                return Err(CharacterError::InvalidIndex {
                    what: "HairStrand.material_id",
                    index: strand.material_id as usize,
                    len: mat_count,
                });
            }
        }

        for panel in &self.turnaround.panels {
            check_f64_slice(&panel.camera.eye, "CameraSpec.eye")?;
            check_f64_slice(&panel.camera.target, "CameraSpec.target")?;
            check_f64_slice(&panel.camera.up, "CameraSpec.up")?;
            let dx = panel.camera.target[0] - panel.camera.eye[0];
            let dy = panel.camera.target[1] - panel.camera.eye[1];
            let dz = panel.camera.target[2] - panel.camera.eye[2];
            if dx * dx + dy * dy + dz * dz <= 1e-12 {
                return Err(CharacterError::InvalidValue("CameraSpec eye == target"));
            }
            if !panel.camera.fov_y_deg.is_finite()
                || panel.camera.fov_y_deg <= 0.0
                || panel.camera.fov_y_deg >= 180.0
                || !panel.camera.near.is_finite()
                || panel.camera.near <= 0.0
                || !panel.camera.far.is_finite()
                || panel.camera.far <= panel.camera.near
            {
                return Err(CharacterError::InvalidValue("CameraSpec frustum"));
            }
            check_f64_slice(&panel.pose.root_pos, "PoseSpec.root_pos")?;
            check_unit_quat(panel.pose.root_rot, "PoseSpec.root_rot")?;
            for bt in &panel.pose.bone_targets {
                if bt.bone_index >= bone_count {
                    return Err(CharacterError::InvalidIndex {
                        what: "BonePoseTarget.bone_index",
                        index: bt.bone_index,
                        len: bone_count,
                    });
                }
                check_unit_quat(bt.local_rot, "BonePoseTarget.local_rot")?;
                check_f64_slice(&bt.local_pos_offset, "BonePoseTarget.local_pos_offset")?;
            }
            check_f32_slice(&panel.light_scale, "PanelSpec.light_scale")?;
            if panel.light_scale.iter().any(|&v| v < 0.0) {
                return Err(CharacterError::InvalidValue("PanelSpec.light_scale"));
            }
        }

        for light in &self.turnaround.lighting.area_lights {
            check_f32_slice(&light.center, "AreaLightSpec.center")?;
            check_f32_slice(&light.u_axis, "AreaLightSpec.u_axis")?;
            check_f32_slice(&light.v_axis, "AreaLightSpec.v_axis")?;
            check_f32_slice(&light.half_extents, "AreaLightSpec.half_extents")?;
            check_f32_slice(&light.color_linear, "AreaLightSpec.color_linear")?;
            if !light.intensity.is_finite()
                || light.intensity < 0.0
                || light.half_extents.iter().any(|&h| h <= 0.0)
            {
                return Err(CharacterError::InvalidValue("AreaLightSpec"));
            }
        }
        check_f32_slice(
            &self.turnaround.lighting.floor_bounce_linear,
            "StudioLightingSpec.floor_bounce_linear",
        )?;
        if !self.turnaround.lighting.exposure_ev.is_finite() {
            return Err(CharacterError::NonFinite("StudioLightingSpec.exposure_ev"));
        }

        for snap in &self.settled_panels {
            if snap.bone_world_poses.len() != bone_count {
                return Err(CharacterError::MismatchedLength {
                    what: "SettledPanelSnapshot.bone_world_poses",
                    expected: bone_count,
                    found: snap.bone_world_poses.len(),
                });
            }
            for (pos, rot) in &snap.bone_world_poses {
                check_f64_slice(pos, "SettledPanelSnapshot.bone_world_poses.pos")?;
                check_unit_quat(*rot, "SettledPanelSnapshot.bone_world_poses.rot")?;
            }
            if snap.submesh_positions.len() != self.submeshes.len() {
                return Err(CharacterError::MismatchedLength {
                    what: "SettledPanelSnapshot.submesh_positions",
                    expected: self.submeshes.len(),
                    found: snap.submesh_positions.len(),
                });
            }
            if snap.submesh_normals.len() != self.submeshes.len() {
                return Err(CharacterError::MismatchedLength {
                    what: "SettledPanelSnapshot.submesh_normals",
                    expected: self.submeshes.len(),
                    found: snap.submesh_normals.len(),
                });
            }
            if snap.submesh_tangents.len() != self.submeshes.len() {
                return Err(CharacterError::MismatchedLength {
                    what: "SettledPanelSnapshot.submesh_tangents",
                    expected: self.submeshes.len(),
                    found: snap.submesh_tangents.len(),
                });
            }
            for (si, sub) in self.submeshes.iter().enumerate() {
                let v_count = sub.positions.len();
                if snap.submesh_positions[si].len() != v_count {
                    return Err(CharacterError::MismatchedLength {
                        what: "SettledPanelSnapshot.submesh_positions[i]",
                        expected: v_count,
                        found: snap.submesh_positions[si].len(),
                    });
                }
                if snap.submesh_normals[si].len() != v_count {
                    return Err(CharacterError::MismatchedLength {
                        what: "SettledPanelSnapshot.submesh_normals[i]",
                        expected: v_count,
                        found: snap.submesh_normals[si].len(),
                    });
                }
                if snap.submesh_tangents[si].len() != v_count {
                    return Err(CharacterError::MismatchedLength {
                        what: "SettledPanelSnapshot.submesh_tangents[i]",
                        expected: v_count,
                        found: snap.submesh_tangents[si].len(),
                    });
                }
                for p in &snap.submesh_positions[si] {
                    check_f32_slice(p, "SettledPanelSnapshot.submesh_positions")?;
                }
                for n in &snap.submesh_normals[si] {
                    check_f32_slice(n, "SettledPanelSnapshot.submesh_normals")?;
                }
                for t in &snap.submesh_tangents[si] {
                    check_f32_slice(t, "SettledPanelSnapshot.submesh_tangents")?;
                }
            }
            if snap.strand_points.len() != self.hair.strands.len() {
                return Err(CharacterError::MismatchedLength {
                    what: "SettledPanelSnapshot.strand_points",
                    expected: self.hair.strands.len(),
                    found: snap.strand_points.len(),
                });
            }
            for (hi, strand) in self.hair.strands.iter().enumerate() {
                if snap.strand_points[hi].len() != strand.points.len() {
                    return Err(CharacterError::MismatchedLength {
                        what: "SettledPanelSnapshot.strand_points[i]",
                        expected: strand.points.len(),
                        found: snap.strand_points[hi].len(),
                    });
                }
                for p in &snap.strand_points[hi] {
                    check_f32_slice(p, "SettledPanelSnapshot.strand_points")?;
                }
            }
        }

        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, CharacterError> {
        self.validate()?;
        let mut w = BinWriter::new();
        w.bytes(BSCHAR_MAGIC);
        w.u32(self.schema_version);
        w.str(&self.name);

        // Skeleton
        w.u32(self.skeleton.bones.len() as u32);
        for bone in &self.skeleton.bones {
            w.str(&bone.name);
            w.opt_u32(bone.parent.map(|p| p as u32));
            w.f64_arr(&bone.rest_local_pos);
            w.f64_arr(&bone.rest_local_rot);
            w.f64(bone.length);
            w.f64_arr(&bone.swing_limit_rad);
            w.f64_arr(&bone.twist_limit_rad);
            match bone.hinge_axis {
                Some(ax) => {
                    w.u8(1);
                    w.f64_arr(&ax);
                }
                None => w.u8(0),
            }
            w.f64(bone.mass_kg);
        }

        // Colliders
        w.u32(self.colliders.len() as u32);
        for col in &self.colliders {
            match col {
                ColliderPrimitive::Capsule {
                    bone,
                    a,
                    b,
                    radius_a,
                    radius_b,
                } => {
                    w.u8(0);
                    w.u32(*bone as u32);
                    w.f64_arr(a);
                    w.f64_arr(b);
                    w.f64(*radius_a);
                    w.f64(*radius_b);
                }
                ColliderPrimitive::Ellipsoid {
                    bone,
                    center,
                    axes,
                    radii,
                } => {
                    w.u8(1);
                    w.u32(*bone as u32);
                    w.f64_arr(center);
                    for row in axes {
                        w.f64_arr(row);
                    }
                    w.f64_arr(radii);
                }
            }
        }

        // Materials
        w.u32(self.materials.len() as u32);
        for mat in &self.materials {
            w.str(&mat.name);
            w.u8(mat.kind.to_tag());
            w.f32_arr(&mat.base_color_linear);
            w.f32(mat.roughness);
            w.f32(mat.metallic);
            w.f32(mat.ior);
            w.f32(mat.transmission);
            w.f32_arr(&mat.sss_radius_m);
            w.f32(mat.sss_weight);
            w.f32(mat.sheen);
            w.f32(mat.sheen_roughness);
            w.f32(mat.coat_weight);
            w.f32(mat.coat_roughness);
            w.f32(mat.anisotropy);
            w.opt_str(mat.albedo_tex.as_deref());
            w.opt_str(mat.normal_tex.as_deref());
            w.opt_str(mat.roughness_tex.as_deref());
            w.opt_str(mat.sss_tex.as_deref());
            w.opt_str(mat.alpha_tex.as_deref());
        }

        // Textures
        w.u32(self.textures.len() as u32);
        for tex in &self.textures {
            w.str(&tex.id);
            w.u8(tex.atlas_region.to_tag());
            w.u32(tex.width);
            w.u32(tex.height);
            w.u8(tex.channels);
            w.u8(u8::from(tex.is_srgb));
            w.u64(tex.data.len() as u64);
            w.bytes(&tex.data);
        }

        // Submeshes
        w.u32(self.submeshes.len() as u32);
        for sub in &self.submeshes {
            w.str(&sub.name);
            w.u32(sub.material_id);
            w.u8(sub.atlas_region.to_tag());
            w.u8(sub.physics_role.to_tag());
            w.u8(sub.layer_id);
            w.u32(sub.sss_group_id);

            w.u32(sub.positions.len() as u32);
            for p in &sub.positions {
                w.f32_arr(p);
            }
            for n in &sub.normals {
                w.f32_arr(n);
            }
            for uv in &sub.uvs {
                w.f32_arr(uv);
            }
            for t in &sub.tangents {
                w.f32_arr(t);
            }
            for si in &sub.skin_indices {
                for &idx in si {
                    w.u16(idx);
                }
            }
            for sw in &sub.skin_weights {
                w.f32_arr(sw);
            }
            for &pin in &sub.pin_weights {
                w.f32(pin);
            }

            w.u32(sub.indices.len() as u32);
            for &[a, b, c] in &sub.indices {
                w.u32(a);
                w.u32(b);
                w.u32(c);
            }
            w.u32(sub.seam_edges.len() as u32);
            for &[a, b] in &sub.seam_edges {
                w.u32(a);
                w.u32(b);
            }
            w.u32(sub.tet_elements.len() as u32);
            for &[a, b, c, d] in &sub.tet_elements {
                w.u32(a);
                w.u32(b);
                w.u32(c);
                w.u32(d);
            }
        }

        // Hair strands
        w.u32(self.hair.strands.len() as u32);
        for strand in &self.hair.strands {
            w.u32(strand.points.len() as u32);
            for p in &strand.points {
                w.f32_arr(p);
            }
            for &r in &strand.radii {
                w.f32(r);
            }
            for uv in &strand.uvs {
                w.f32_arr(uv);
            }
            for &pin in &strand.pin_weights {
                w.f32(pin);
            }
            w.opt_u32(strand.braid_group);
            w.f32(strand.melanin);
            w.f32(strand.pheomelanin);
            w.f32(strand.roughness);
            w.u32(strand.material_id);
        }

        // TurnaroundRig
        w.u32(self.turnaround.panels.len() as u32);
        for panel in &self.turnaround.panels {
            w.u32(panel.panel_index);
            for &vp in &panel.viewport_px {
                w.u32(vp);
            }
            w.f64_arr(&panel.camera.eye);
            w.f64_arr(&panel.camera.target);
            w.f64_arr(&panel.camera.up);
            w.f64(panel.camera.fov_y_deg);
            w.f64(panel.camera.near);
            w.f64(panel.camera.far);

            w.str(&panel.pose.name);
            w.f64_arr(&panel.pose.root_pos);
            w.f64_arr(&panel.pose.root_rot);
            w.u32(panel.pose.bone_targets.len() as u32);
            for bt in &panel.pose.bone_targets {
                w.u32(bt.bone_index as u32);
                w.f64_arr(&bt.local_rot);
                w.f64_arr(&bt.local_pos_offset);
            }

            w.f32_arr(&panel.light_scale);
            w.u8(panel.hair_drape_target.to_tag());
        }

        w.u32(self.turnaround.lighting.area_lights.len() as u32);
        for light in &self.turnaround.lighting.area_lights {
            w.str(&light.name);
            w.f32_arr(&light.center);
            w.f32_arr(&light.u_axis);
            w.f32_arr(&light.v_axis);
            w.f32_arr(&light.half_extents);
            w.f32_arr(&light.color_linear);
            w.f32(light.intensity);
        }
        w.bytes(&self.turnaround.lighting.backdrop_top_srgb);
        w.bytes(&self.turnaround.lighting.backdrop_mid_srgb);
        w.bytes(&self.turnaround.lighting.backdrop_bot_srgb);
        w.f32_arr(&self.turnaround.lighting.floor_bounce_linear);
        w.f32(self.turnaround.lighting.exposure_ev);

        // Settled panels
        w.u32(self.settled_panels.len() as u32);
        for snap in &self.settled_panels {
            w.u32(snap.panel_index);
            w.u32(snap.bone_world_poses.len() as u32);
            for (pos, rot) in &snap.bone_world_poses {
                w.f64_arr(pos);
                w.f64_arr(rot);
            }
            w.u32(snap.submesh_positions.len() as u32);
            for si in 0..snap.submesh_positions.len() {
                w.u32(snap.submesh_positions[si].len() as u32);
                for p in &snap.submesh_positions[si] {
                    w.f32_arr(p);
                }
                for n in &snap.submesh_normals[si] {
                    w.f32_arr(n);
                }
                for t in &snap.submesh_tangents[si] {
                    w.f32_arr(t);
                }
            }
            w.u32(snap.strand_points.len() as u32);
            for strand in &snap.strand_points {
                w.u32(strand.len() as u32);
                for p in strand {
                    w.f32_arr(p);
                }
            }
        }

        Ok(w.buf)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CharacterError> {
        let mut r = BinReader::new(bytes);
        let magic = r.slice(8)?;
        if magic != BSCHAR_MAGIC {
            return Err(CharacterError::BadMagic);
        }
        let schema_version = r.u32()?;
        if schema_version != BSCHAR_SCHEMA {
            return Err(CharacterError::UnsupportedSchema(schema_version));
        }
        let name = r.str()?;

        // Skeleton
        let bone_count = r.count(48)?;
        let mut bones = Vec::with_capacity(bone_count);
        for _ in 0..bone_count {
            let b_name = r.str()?;
            let parent = r.opt_u32()?.map(|p| p as usize);
            let rest_local_pos = r.f64_arr()?;
            let rest_local_rot = r.f64_arr()?;
            let length = r.f64()?;
            let swing_limit_rad = r.f64_arr()?;
            let twist_limit_rad = r.f64_arr()?;
            let hinge_tag = r.u8()?;
            let hinge_axis = match hinge_tag {
                0 => None,
                1 => Some(r.f64_arr()?),
                _ => {
                    return Err(CharacterError::InvalidEnumTag {
                        kind: "Option<hinge_axis>",
                        tag: hinge_tag,
                    })
                }
            };
            let mass_kg = r.f64()?;
            bones.push(BoneSpec {
                name: b_name,
                parent,
                rest_local_pos,
                rest_local_rot,
                length,
                swing_limit_rad,
                twist_limit_rad,
                hinge_axis,
                mass_kg,
            });
        }

        // Colliders
        let col_count = r.count(32)?;
        let mut colliders = Vec::with_capacity(col_count);
        for _ in 0..col_count {
            let tag = r.u8()?;
            let bone = r.u32()? as usize;
            match tag {
                0 => {
                    let a = r.f64_arr()?;
                    let b = r.f64_arr()?;
                    let radius_a = r.f64()?;
                    let radius_b = r.f64()?;
                    colliders.push(ColliderPrimitive::Capsule {
                        bone,
                        a,
                        b,
                        radius_a,
                        radius_b,
                    });
                }
                1 => {
                    let center = r.f64_arr()?;
                    let axes = [r.f64_arr()?, r.f64_arr()?, r.f64_arr()?];
                    let radii = r.f64_arr()?;
                    colliders.push(ColliderPrimitive::Ellipsoid {
                        bone,
                        center,
                        axes,
                        radii,
                    });
                }
                _ => {
                    return Err(CharacterError::InvalidEnumTag {
                        kind: "ColliderPrimitive",
                        tag,
                    })
                }
            }
        }

        // Materials
        let mat_count = r.count(32)?;
        let mut materials = Vec::with_capacity(mat_count);
        for _ in 0..mat_count {
            let m_name = r.str()?;
            let kind = MaterialKind::from_tag(r.u8()?)?;
            let base_color_linear = r.f32_arr()?;
            let roughness = r.f32()?;
            let metallic = r.f32()?;
            let ior = r.f32()?;
            let transmission = r.f32()?;
            let sss_radius_m = r.f32_arr()?;
            let sss_weight = r.f32()?;
            let sheen = r.f32()?;
            let sheen_roughness = r.f32()?;
            let coat_weight = r.f32()?;
            let coat_roughness = r.f32()?;
            let anisotropy = r.f32()?;
            let albedo_tex = r.opt_str()?;
            let normal_tex = r.opt_str()?;
            let roughness_tex = r.opt_str()?;
            let sss_tex = r.opt_str()?;
            let alpha_tex = r.opt_str()?;
            materials.push(MaterialSpec {
                name: m_name,
                kind,
                base_color_linear,
                roughness,
                metallic,
                ior,
                transmission,
                sss_radius_m,
                sss_weight,
                sheen,
                sheen_roughness,
                coat_weight,
                coat_roughness,
                anisotropy,
                albedo_tex,
                normal_tex,
                roughness_tex,
                sss_tex,
                alpha_tex,
            });
        }

        // Textures
        let tex_count = r.count(20)?;
        let mut textures = Vec::with_capacity(tex_count);
        for _ in 0..tex_count {
            let id = r.str()?;
            let atlas_region = AtlasRegionId::from_tag(r.u8()?)?;
            let width = r.u32()?;
            let height = r.u32()?;
            let channels = r.u8()?;
            let is_srgb = match r.u8()? {
                0 => false,
                1 => true,
                tag => {
                    return Err(CharacterError::InvalidEnumTag {
                        kind: "bool",
                        tag,
                    })
                }
            };
            let data_len_u64 = r.u64()?;
            let data_len = usize::try_from(data_len_u64).map_err(|_| CharacterError::Truncated)?;
            let data = r.slice(data_len)?.to_vec();
            textures.push(TextureAsset {
                id,
                atlas_region,
                width,
                height,
                channels,
                is_srgb,
                data,
            });
        }

        // Submeshes
        let sub_count = r.count(32)?;
        let mut submeshes = Vec::with_capacity(sub_count);
        for _ in 0..sub_count {
            let s_name = r.str()?;
            let material_id = r.u32()?;
            let atlas_region = AtlasRegionId::from_tag(r.u8()?)?;
            let physics_role = PhysicsRole::from_tag(r.u8()?)?;
            let layer_id = r.u8()?;
            let sss_group_id = r.u32()?;

            // 12+12+8+16+8+16+4 = 76 bytes per vertex
            let v_count = r.count(76)?;
            let mut positions = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                positions.push(r.f32_arr()?);
            }
            let mut normals = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                normals.push(r.f32_arr()?);
            }
            let mut uvs = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                uvs.push(r.f32_arr()?);
            }
            let mut tangents = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                tangents.push(r.f32_arr()?);
            }
            let mut skin_indices = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                skin_indices.push([r.u16()?, r.u16()?, r.u16()?, r.u16()?]);
            }
            let mut skin_weights = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                skin_weights.push(r.f32_arr()?);
            }
            let mut pin_weights = Vec::with_capacity(v_count);
            for _ in 0..v_count {
                pin_weights.push(r.f32()?);
            }

            let idx_count = r.count(12)?;
            let mut indices = Vec::with_capacity(idx_count);
            for _ in 0..idx_count {
                indices.push([r.u32()?, r.u32()?, r.u32()?]);
            }
            let seam_count = r.count(8)?;
            let mut seam_edges = Vec::with_capacity(seam_count);
            for _ in 0..seam_count {
                seam_edges.push([r.u32()?, r.u32()?]);
            }
            let tet_count = r.count(16)?;
            let mut tet_elements = Vec::with_capacity(tet_count);
            for _ in 0..tet_count {
                tet_elements.push([r.u32()?, r.u32()?, r.u32()?, r.u32()?]);
            }

            submeshes.push(SubMesh {
                name: s_name,
                material_id,
                atlas_region,
                physics_role,
                layer_id,
                sss_group_id,
                positions,
                normals,
                uvs,
                tangents,
                indices,
                skin_indices,
                skin_weights,
                pin_weights,
                seam_edges,
                tet_elements,
            });
        }

        // Hair strands
        let strand_count = r.count(20)?;
        let mut strands = Vec::with_capacity(strand_count);
        for _ in 0..strand_count {
            // 12+4+8+4 = 28 bytes per point
            let p_count = r.count(28)?;
            let mut points = Vec::with_capacity(p_count);
            for _ in 0..p_count {
                points.push(r.f32_arr()?);
            }
            let mut radii = Vec::with_capacity(p_count);
            for _ in 0..p_count {
                radii.push(r.f32()?);
            }
            let mut uvs = Vec::with_capacity(p_count);
            for _ in 0..p_count {
                uvs.push(r.f32_arr()?);
            }
            let mut pin_weights = Vec::with_capacity(p_count);
            for _ in 0..p_count {
                pin_weights.push(r.f32()?);
            }
            let braid_group = r.opt_u32()?;
            let melanin = r.f32()?;
            let pheomelanin = r.f32()?;
            let roughness = r.f32()?;
            let material_id = r.u32()?;
            strands.push(HairStrand {
                points,
                radii,
                uvs,
                pin_weights,
                braid_group,
                melanin,
                pheomelanin,
                roughness,
                material_id,
            });
        }

        // TurnaroundRig
        let panel_count = r.count(64)?;
        let mut panels = Vec::with_capacity(panel_count);
        for _ in 0..panel_count {
            let panel_index = r.u32()?;
            let viewport_px = [r.u32()?, r.u32()?, r.u32()?, r.u32()?];
            let camera = CameraSpec {
                eye: r.f64_arr()?,
                target: r.f64_arr()?,
                up: r.f64_arr()?,
                fov_y_deg: r.f64()?,
                near: r.f64()?,
                far: r.f64()?,
            };
            let pose_name = r.str()?;
            let root_pos = r.f64_arr()?;
            let root_rot = r.f64_arr()?;
            let bt_count = r.count(60)?;
            let mut bone_targets = Vec::with_capacity(bt_count);
            for _ in 0..bt_count {
                bone_targets.push(BonePoseTarget {
                    bone_index: r.u32()? as usize,
                    local_rot: r.f64_arr()?,
                    local_pos_offset: r.f64_arr()?,
                });
            }
            let light_scale = r.f32_arr()?;
            let hair_drape_target = HairDrapeMode::from_tag(r.u8()?)?;
            panels.push(PanelSpec {
                panel_index,
                viewport_px,
                camera,
                pose: PoseSpec {
                    name: pose_name,
                    root_pos,
                    root_rot,
                    bone_targets,
                },
                light_scale,
                hair_drape_target,
            });
        }

        let light_count = r.count(32)?;
        let mut area_lights = Vec::with_capacity(light_count);
        for _ in 0..light_count {
            let l_name = r.str()?;
            let center = r.f32_arr()?;
            let u_axis = r.f32_arr()?;
            let v_axis = r.f32_arr()?;
            let half_extents = r.f32_arr()?;
            let color_linear = r.f32_arr()?;
            let intensity = r.f32()?;
            area_lights.push(AreaLightSpec {
                name: l_name,
                center,
                u_axis,
                v_axis,
                half_extents,
                color_linear,
                intensity,
            });
        }
        let backdrop_top_srgb: [u8; 3] = r.slice(3)?.try_into().unwrap();
        let backdrop_mid_srgb: [u8; 3] = r.slice(3)?.try_into().unwrap();
        let backdrop_bot_srgb: [u8; 3] = r.slice(3)?.try_into().unwrap();
        let floor_bounce_linear = r.f32_arr()?;
        let exposure_ev = r.f32()?;

        // Settled panels
        let snap_count = r.count(12)?;
        let mut settled_panels = Vec::with_capacity(snap_count);
        for _ in 0..snap_count {
            let panel_index = r.u32()?;
            let b_poses_len = r.count(56)?;
            let mut bone_world_poses = Vec::with_capacity(b_poses_len);
            for _ in 0..b_poses_len {
                bone_world_poses.push((r.f64_arr()?, r.f64_arr()?));
            }
            let subs_len = r.count(4)?;
            let mut submesh_positions = Vec::with_capacity(subs_len);
            let mut submesh_normals = Vec::with_capacity(subs_len);
            let mut submesh_tangents = Vec::with_capacity(subs_len);
            for _ in 0..subs_len {
                let v_len = r.count(40)?;
                let mut pos = Vec::with_capacity(v_len);
                for _ in 0..v_len {
                    pos.push(r.f32_arr()?);
                }
                let mut norm = Vec::with_capacity(v_len);
                for _ in 0..v_len {
                    norm.push(r.f32_arr()?);
                }
                let mut tang = Vec::with_capacity(v_len);
                for _ in 0..v_len {
                    tang.push(r.f32_arr()?);
                }
                submesh_positions.push(pos);
                submesh_normals.push(norm);
                submesh_tangents.push(tang);
            }
            let strands_len = r.count(4)?;
            let mut strand_points = Vec::with_capacity(strands_len);
            for _ in 0..strands_len {
                let p_len = r.count(12)?;
                let mut pts = Vec::with_capacity(p_len);
                for _ in 0..p_len {
                    pts.push(r.f32_arr()?);
                }
                strand_points.push(pts);
            }
            settled_panels.push(SettledPanelSnapshot {
                panel_index,
                bone_world_poses,
                submesh_positions,
                submesh_normals,
                submesh_tangents,
                strand_points,
            });
        }

        if r.remaining() != 0 {
            return Err(CharacterError::TrailingBytes(r.remaining()));
        }

        let bundle = Self {
            schema_version,
            name,
            skeleton: SkeletonAsset { bones },
            colliders,
            submeshes,
            hair: HairStrandSet { strands },
            materials,
            textures,
            turnaround: TurnaroundRig {
                panels,
                lighting: StudioLightingSpec {
                    area_lights,
                    backdrop_top_srgb,
                    backdrop_mid_srgb,
                    backdrop_bot_srgb,
                    floor_bounce_linear,
                    exposure_ev,
                },
            },
            settled_panels,
        };
        bundle.validate()?;
        Ok(bundle)
    }

    pub fn save(&self, path: &Path) -> Result<(), CharacterError> {
        let bytes = self.to_bytes()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(path, bytes)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, CharacterError> {
        let bytes = fs::read(path)?;
        Self::from_bytes(&bytes)
    }
}

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn bytes(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f32_arr<const N: usize>(&mut self, arr: &[f32; N]) {
        for &v in arr {
            self.f32(v);
        }
    }

    fn f64_arr<const N: usize>(&mut self, arr: &[f64; N]) {
        for &v in arr {
            self.f64(v);
        }
    }

    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(v) => {
                self.u8(1);
                self.str(v);
            }
            None => self.u8(0),
        }
    }

    fn opt_u32(&mut self, v: Option<u32>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u32(x);
            }
            None => self.u8(0),
        }
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn slice(&mut self, len: usize) -> Result<&'a [u8], CharacterError> {
        let end = self.pos.checked_add(len).ok_or(CharacterError::Truncated)?;
        if end > self.data.len() {
            return Err(CharacterError::Truncated);
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, CharacterError> {
        Ok(self.slice(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, CharacterError> {
        Ok(u16::from_le_bytes(self.slice(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, CharacterError> {
        Ok(u32::from_le_bytes(self.slice(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, CharacterError> {
        Ok(u64::from_le_bytes(self.slice(8)?.try_into().unwrap()))
    }

    fn f32(&mut self) -> Result<f32, CharacterError> {
        Ok(f32::from_le_bytes(self.slice(4)?.try_into().unwrap()))
    }

    fn f64(&mut self) -> Result<f64, CharacterError> {
        Ok(f64::from_le_bytes(self.slice(8)?.try_into().unwrap()))
    }

    fn f32_arr<const N: usize>(&mut self) -> Result<[f32; N], CharacterError> {
        let mut out = [0.0_f32; N];
        for item in &mut out {
            *item = self.f32()?;
        }
        Ok(out)
    }

    fn f64_arr<const N: usize>(&mut self) -> Result<[f64; N], CharacterError> {
        let mut out = [0.0_f64; N];
        for item in &mut out {
            *item = self.f64()?;
        }
        Ok(out)
    }

    fn count(&mut self, min_elem_bytes: usize) -> Result<usize, CharacterError> {
        let n = self.u32()? as usize;
        let needed = n
            .checked_mul(min_elem_bytes)
            .ok_or(CharacterError::Truncated)?;
        if needed > self.remaining() {
            return Err(CharacterError::Truncated);
        }
        Ok(n)
    }

    fn str(&mut self) -> Result<String, CharacterError> {
        let len = self.u32()? as usize;
        let bytes = self.slice(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| CharacterError::InvalidUtf8)
    }

    fn opt_str(&mut self) -> Result<Option<String>, CharacterError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.str()?)),
            tag => Err(CharacterError::InvalidEnumTag {
                kind: "Option<String>",
                tag,
            }),
        }
    }

    fn opt_u32(&mut self) -> Result<Option<u32>, CharacterError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u32()?)),
            tag => Err(CharacterError::InvalidEnumTag {
                kind: "Option<u32>",
                tag,
            }),
        }
    }
}
