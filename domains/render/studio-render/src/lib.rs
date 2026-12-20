//! Memory-bounded tiled 32K turnaround studio renderer (`studio-render`).
//!
//! Adapts `scene::character::CharacterBundle` (`BSCHAR01`) into per-panel
//! `path_tracer::studio::StudioScene` instances (building and freeing one `StudioBvh`
//! at a time), renders `256x256` interior tiles with 16 px halo overlap and joint
//! à-trous denoising into resumable `<tile_dir>/panel_<i>.rgb8` caches, and streams
//! horizontal scanlines into `png::Encoder::stream_writer` with `< 64 MB` assembly RAM.

pub mod aov_layout;

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpu::compute_rt::RayTracingBackend;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use mediaio::visual_eval::{
    CropRegion, EvalImage, VisualMetrics, evaluate, generate_comparison_sheet_png,
};
use mesh_kernel::tangent::compute_corner_tangents;
use mesh_kernel::vec3::Vec3 as MkVec3;
use path_tracer::color_pipeline::{ColorPipeline, write_hdr_exr, write_srgb_png};
use path_tracer::embree_rt::CpuRtBackend;
use path_tracer::hair::{CompactHairSegment, HairBsdfParams};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Aabb, Vec3, Vec3Ext};
use path_tracer::scene::Camera;
use path_tracer::studio::{
    AreaLightQuad, RichMaterial, StudioBackdrop, StudioScene, TileRenderParams, ToneMapOp,
    render_tile_mt, tonemap_to_srgb_u8,
};
use path_tracer::studio_bvh::{CompactTriangle, StudioBvh, StudioBvhError};
use path_tracer::texture::{Texture2D, TextureError, srgb_to_linear_f64};
use path_tracer::usd_rt::{
    CharacterLookdevFraming, DenoiserMode, PreparedRtScene, RenderBackend, RenderSession,
    RtJobOutput, RtJobParams,
};
use scene::character::{
    AreaLightSpec, CharacterBundle, CharacterError, MaterialKind, MaterialSpec, PanelSpec,
    SettledPanelSnapshot, StudioLightingSpec, SubMesh,
};
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::UsdBackendKind;

pub const DEFAULT_TILE_SIZE: u32 = 256;
pub const DEFAULT_HALO_PX: u32 = 16;
const DONE_MAGIC: &[u8; 8] = b"BSTILE01";
const DONE_HEADER_BYTES: usize = 56;
static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum RenderError {
    Character(CharacterError),
    Texture(TextureError),
    Bvh(StudioBvhError),
    Io(std::io::Error),
    Png(String),
    InvalidConfig(String),
    InvalidBundle(String),
    ResumeCacheMismatch(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Character(e) => write!(f, "character bundle error: {e}"),
            Self::Texture(e) => write!(f, "texture conversion error: {e}"),
            Self::Bvh(e) => write!(f, "studio BVH error: {e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Png(msg) => write!(f, "PNG encoding error: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid render configuration: {msg}"),
            Self::InvalidBundle(msg) => write!(f, "invalid character bundle: {msg}"),
            Self::ResumeCacheMismatch(msg) => write!(f, "resume cache mismatch: {msg}"),
        }
    }
}

impl std::error::Error for RenderError {}

impl From<CharacterError> for RenderError {
    fn from(err: CharacterError) -> Self {
        Self::Character(err)
    }
}

impl From<TextureError> for RenderError {
    fn from(err: TextureError) -> Self {
        Self::Texture(err)
    }
}

impl From<StudioBvhError> for RenderError {
    fn from(err: StudioBvhError) -> Self {
        Self::Bvh(err)
    }
}

impl From<std::io::Error> for RenderError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Optional 1:1 sub-rectangle crop in full-canvas `[0..width) x [0..height)` coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Scaled pixel rectangle occupied by a single turnaround panel inside the full output canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelLayout {
    pub panel_index: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Full configuration for tiled turnaround rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct StudioRenderConfig {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub min_spp: u32,
    pub variance_threshold: f64,
    pub max_depth: u32,
    pub sss_max_steps: u32,
    pub tile_size: u32,
    pub halo_px: u32,
    pub denoise: bool,
    pub tonemap: ToneMapOp,
    pub seed: u64,
    pub num_threads: usize,
    /// Panel indices to render; empty means all panels in `bundle.turnaround.panels`.
    pub panels: Vec<u32>,
    /// Optional persistent directory for resumable `<tile_dir>/panel_<i>.{rgb8,done}` caches.
    pub tile_dir: Option<PathBuf>,
    pub resume: bool,
    /// Optional 1:1 close-up crop in full-canvas `[0..width) x [0..height)` pixel coordinates.
    pub crop: Option<CropRect>,
}

impl Default for StudioRenderConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            spp: 32,
            min_spp: 8,
            variance_threshold: 0.0,
            max_depth: 6,
            sss_max_steps: 64,
            tile_size: DEFAULT_TILE_SIZE,
            halo_px: DEFAULT_HALO_PX,
            denoise: true,
            tonemap: ToneMapOp::KhronosPbrNeutral,
            seed: 1,
            num_threads: 0,
            panels: Vec::new(),
            tile_dir: None,
            resume: false,
            crop: None,
        }
    }
}

/// Summary statistics from a completed render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderStats {
    pub out_width: u32,
    pub out_height: u32,
    pub panels_rendered: usize,
    pub tiles_rendered: usize,
    pub tiles_skipped_resume: usize,
    pub peak_panel_bvh_bytes: usize,
}

/// Pre-decoded textures shared across all turnaround panels without duplication.
#[derive(Debug, Clone)]
pub struct SharedBundleAssets {
    pub textures: Vec<Texture2D>,
    pub texture_index_by_id: HashMap<String, usize>,
}

impl SharedBundleAssets {
    /// Converts every `TextureAsset` in `bundle` to a `path_tracer::texture::Texture2D` once.
    pub fn from_bundle(bundle: &CharacterBundle) -> Result<Self, RenderError> {
        let mut textures = Vec::with_capacity(bundle.textures.len());
        let mut texture_index_by_id = HashMap::with_capacity(bundle.textures.len());
        for (idx, asset) in bundle.textures.iter().enumerate() {
            let tex = Texture2D::from_raw(
                asset.width,
                asset.height,
                asset.channels,
                asset.is_srgb,
                asset.data.clone(),
            )?;
            texture_index_by_id.insert(asset.id.clone(), idx);
            textures.push(tex);
        }
        Ok(Self {
            textures,
            texture_index_by_id,
        })
    }
}

#[inline]
fn tonemap_to_tag(op: ToneMapOp) -> u8 {
    match op {
        ToneMapOp::Linear => 0,
        ToneMapOp::KhronosPbrNeutral => 1,
        ToneMapOp::AcesFitted => 2,
        ToneMapOp::AgxPunchy => 3,
    }
}

#[inline]
fn resolve_tex(map: &HashMap<String, usize>, id: &Option<String>) -> Option<usize> {
    id.as_ref().and_then(|name| map.get(name).copied())
}

#[inline]
fn clamp_unit_rgb(rgb: [f32; 3]) -> Vec3 {
    Vec3::new(
        f64::from(rgb[0]).clamp(0.0, 1.0),
        f64::from(rgb[1]).clamp(0.0, 1.0),
        f64::from(rgb[2]).clamp(0.0, 1.0),
    )
}

#[inline]
fn f0_specular_weight(ior: f64) -> f64 {
    if !ior.is_finite() || ior <= 1.0 {
        return 0.0;
    }
    let f0 = ((ior - 1.0) / (ior + 1.0)).powi(2);
    (f0 / 0.04).clamp(0.0, 1.0)
}

/// Converts a `scene::character::MaterialSpec` into a `path_tracer::studio::RichMaterial`.
#[must_use]
pub fn convert_material(
    spec: &MaterialSpec,
    tex_map: &HashMap<String, usize>,
    hair_override: Option<HairBsdfParams>,
) -> RichMaterial {
    let base_color = clamp_unit_rgb(spec.base_color_linear);
    let metallic = f64::from(spec.metallic).clamp(0.0, 1.0);
    let roughness = f64::from(spec.roughness).clamp(0.02, 1.0);
    let ior = f64::from(spec.ior).max(1.0);

    let albedo_tex = resolve_tex(tex_map, &spec.albedo_tex);
    let normal_tex = resolve_tex(tex_map, &spec.normal_tex);
    let roughness_tex = resolve_tex(tex_map, &spec.roughness_tex);
    let sss_tex = resolve_tex(tex_map, &spec.sss_tex);
    let alpha_tex = resolve_tex(tex_map, &spec.alpha_tex);

    let mut mat = RichMaterial::from_pbr(PbrMaterial {
        base_color,
        metallic,
        roughness,
        specular_weight: 1.0,
        emission: Vec3::ZERO,
    });
    mat.albedo_tex = albedo_tex;
    mat.normal_tex = normal_tex;
    mat.normal_strength = 1.0;
    mat.roughness_tex = roughness_tex;
    mat.sss_tex = sss_tex;
    mat.alpha_tex = alpha_tex;
    mat.ior = ior;

    match spec.kind {
        MaterialKind::SkinSss | MaterialKind::Lip => {
            mat.sss_weight = f64::from(spec.sss_weight).clamp(0.0, 1.0);
            mat.sss_radius_m = Vec3::new(
                f64::from(spec.sss_radius_m[0]).max(0.0),
                f64::from(spec.sss_radius_m[1]).max(0.0),
                f64::from(spec.sss_radius_m[2]).max(0.0),
            );
            mat.sss_group_id = 1;
            mat.coat_weight = f64::from(spec.coat_weight).clamp(0.0, 1.0);
            mat.coat_roughness = f64::from(spec.coat_roughness).clamp(0.02, 1.0);
            mat.coat_ior = ior.max(1.3);
            mat.base.specular_weight = if ior > 1.0 { 1.0 } else { 0.0 };
        }
        MaterialKind::EyeCornea => {
            mat.ior = if ior > 1.01 { ior } else { 1.376 };
            mat.transmission = if spec.transmission > 0.0 {
                f64::from(spec.transmission).clamp(0.0, 1.0)
            } else {
                1.0
            };
            mat.base.base_color = if base_color.max_component() < 1e-4 {
                Vec3::ONE
            } else {
                base_color
            };
            mat.base.roughness = roughness.min(0.15);
            mat.base.specular_weight = 1.0;
            mat.coat_weight = f64::from(spec.coat_weight).clamp(0.0, 1.0);
            mat.coat_roughness = f64::from(spec.coat_roughness).clamp(0.02, 1.0);
            mat.coat_ior = mat.ior;
        }
        MaterialKind::EyeIris => {
            mat.base.specular_weight = 0.5;
        }
        MaterialKind::Hair => {
            let default_hp = HairBsdfParams {
                longitudinal_roughness: roughness.clamp(0.05, 1.0),
                azimuthal_roughness: (roughness * 1.15).clamp(0.05, 1.0),
                ior: if ior > 1.01 { ior } else { 1.55 },
                ..HairBsdfParams::default()
            };
            mat.hair_params = Some(hair_override.unwrap_or(default_hp));
            mat.base.specular_weight = 0.6;
        }
        MaterialKind::Cloth => {
            mat.sheen = f64::from(spec.sheen).clamp(0.0, 2.0);
            mat.sheen_roughness = f64::from(spec.sheen_roughness).clamp(0.05, 1.0);
            mat.sheen_color = base_color.lerp(Vec3::ONE, 0.65);
            mat.base.specular_weight = if metallic > 0.5 {
                1.0
            } else {
                f0_specular_weight(ior).clamp(0.25, 0.85)
            };
            mat.coat_weight = f64::from(spec.coat_weight).clamp(0.0, 1.0);
            mat.coat_roughness = f64::from(spec.coat_roughness).clamp(0.02, 1.0);
            mat.coat_ior = ior;
        }
        MaterialKind::Eyelash => {
            mat.alpha_cutoff = 0.45;
            mat.base.specular_weight = 0.35;
            mat.base.roughness = roughness.clamp(0.15, 1.0);
        }
    }

    mat
}

/// Converts `StudioLightingSpec` + per-panel `light_scale` into `AreaLightQuad`s and `StudioBackdrop`.
#[must_use]
pub fn convert_lighting(
    lighting: &StudioLightingSpec,
    light_scale: [f32; 3],
) -> (Vec<AreaLightQuad>, StudioBackdrop) {
    let scale = Vec3::new(
        f64::from(light_scale[0]).max(0.0),
        f64::from(light_scale[1]).max(0.0),
        f64::from(light_scale[2]).max(0.0),
    );
    let lights = lighting
        .area_lights
        .iter()
        .filter_map(|spec| convert_area_light(spec, scale))
        .collect();

    let dec = |c: [u8; 3]| -> Vec3 {
        Vec3::new(
            srgb_to_linear_f64(f64::from(c[0]) / 255.0),
            srgb_to_linear_f64(f64::from(c[1]) / 255.0),
            srgb_to_linear_f64(f64::from(c[2]) / 255.0),
        )
    };

    let backdrop = StudioBackdrop {
        top_color: dec(lighting.backdrop_top_srgb),
        mid_color: dec(lighting.backdrop_mid_srgb),
        bot_color: dec(lighting.backdrop_bot_srgb),
        mid_y_frac: 0.5,
        floor_bounce_color: Vec3::new(
            f64::from(lighting.floor_bounce_linear[0]).max(0.0),
            f64::from(lighting.floor_bounce_linear[1]).max(0.0),
            f64::from(lighting.floor_bounce_linear[2]).max(0.0),
        ),
    };

    (lights, backdrop)
}

fn convert_area_light(spec: &AreaLightSpec, scale: Vec3) -> Option<AreaLightQuad> {
    let center = Vec3::new(
        f64::from(spec.center[0]),
        f64::from(spec.center[1]),
        f64::from(spec.center[2]),
    );
    let u_dir = Vec3::new(
        f64::from(spec.u_axis[0]),
        f64::from(spec.u_axis[1]),
        f64::from(spec.u_axis[2]),
    )
    .normalize_checked()?;
    let v_dir = Vec3::new(
        f64::from(spec.v_axis[0]),
        f64::from(spec.v_axis[1]),
        f64::from(spec.v_axis[2]),
    )
    .normalize_checked()?;
    let hu = f64::from(spec.half_extents[0]).abs();
    let hv = f64::from(spec.half_extents[1]).abs();
    if hu <= 1e-6 || hv <= 1e-6 {
        return None;
    }
    let edge_u = u_dir * (2.0 * hu);
    let edge_v = v_dir * (2.0 * hv);
    let corner = center - edge_u * 0.5 - edge_v * 0.5;
    let emission = Vec3::new(
        f64::from(spec.color_linear[0]).max(0.0) * f64::from(spec.intensity).max(0.0) * scale.x,
        f64::from(spec.color_linear[1]).max(0.0) * f64::from(spec.intensity).max(0.0) * scale.y,
        f64::from(spec.color_linear[2]).max(0.0) * f64::from(spec.intensity).max(0.0) * scale.z,
    );
    Some(AreaLightQuad::new(corner, edge_u, edge_v, emission, true))
}

fn validate_or_repair_submesh_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    tangents: &[[f32; 4]],
    indices: &[[u32; 3]],
) -> Option<Vec<[f32; 4]>> {
    let needs_repair = tangents.len() != positions.len()
        || tangents.iter().any(|t| {
            let len2 = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
            !len2.is_finite() || len2 < 1e-8 || !t[3].is_finite() || (t[3].abs() - 1.0).abs() > 0.25
        });
    if !needs_repair {
        return None;
    }

    let mk_pos: Vec<MkVec3> = positions
        .iter()
        .map(|p| MkVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2])))
        .collect();
    let mk_nrm: Vec<MkVec3> = normals
        .iter()
        .map(|n| {
            let v = MkVec3::new(f64::from(n[0]), f64::from(n[1]), f64::from(n[2]));
            if v.length() > 1e-8 {
                v.normalized()
            } else {
                MkVec3::new(0.0, 1.0, 0.0)
            }
        })
        .collect();
    let mk_uv: Vec<[f64; 2]> = uvs
        .iter()
        .map(|uv| [f64::from(uv[0]), f64::from(uv[1])])
        .collect();
    let mk_idx: Vec<[usize; 3]> = indices
        .iter()
        .map(|&[a, b, c]| [a as usize, b as usize, c as usize])
        .collect();

    if let Ok(corners) = compute_corner_tangents(&mk_pos, &mk_nrm, &mk_uv, &mk_idx) {
        return Some(
            corners
                .into_iter()
                .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32])
                .collect(),
        );
    }
    None
}

#[inline]
fn normalize_or_fallback(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len2 = f64::from(v[0]).powi(2) + f64::from(v[1]).powi(2) + f64::from(v[2]).powi(2);
    if len2.is_finite() && len2 >= 1e-16 {
        let inv = (1.0 / len2.sqrt()) as f32;
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

fn append_submesh_triangles(
    sub: &SubMesh,
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    tangents: &[[f32; 4]],
    out: &mut Vec<CompactTriangle>,
) {
    let corner_tangents =
        validate_or_repair_submesh_tangents(positions, normals, &sub.uvs, tangents, &sub.indices);
    out.reserve(sub.indices.len());

    for (tri_i, &[ia, ib, ic]) in sub.indices.iter().enumerate() {
        let i0 = ia as usize;
        let i1 = ib as usize;
        let i2 = ic as usize;
        let p0 = positions[i0];
        let p1 = positions[i1];
        let p2 = positions[i2];

        let e1 = Vec3::new(
            f64::from(p1[0]) - f64::from(p0[0]),
            f64::from(p1[1]) - f64::from(p0[1]),
            f64::from(p1[2]) - f64::from(p0[2]),
        );
        let e2 = Vec3::new(
            f64::from(p2[0]) - f64::from(p0[0]),
            f64::from(p2[1]) - f64::from(p0[1]),
            f64::from(p2[2]) - f64::from(p0[2]),
        );
        let Some(face_n) = e1.cross(e2).normalize_checked() else {
            continue;
        };
        let area = 0.5 * e1.cross(e2).length();
        if !area.is_finite() || area <= 1e-17 {
            continue;
        }
        let fn32 = [face_n.x as f32, face_n.y as f32, face_n.z as f32];

        let n0 = normalize_or_fallback(normals[i0], fn32);
        let n1 = normalize_or_fallback(normals[i1], fn32);
        let n2 = normalize_or_fallback(normals[i2], fn32);

        let tri_t = if let Some(ref ct) = corner_tangents {
            [ct[tri_i * 3], ct[tri_i * 3 + 1], ct[tri_i * 3 + 2]]
        } else {
            [tangents[i0], tangents[i1], tangents[i2]]
        };

        out.push(CompactTriangle {
            v: [p0, p1, p2],
            n: [n0, n1, n2],
            uv: [sub.uvs[i0], sub.uvs[i1], sub.uvs[i2]],
            tangent: tri_t,
            material_id: sub.material_id,
            sss_group_id: sub.sss_group_id,
        });
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
struct HairVariantKey {
    base_mat_id: u32,
    melanin_q: u16,
    pheomelanin_q: u16,
    roughness_q: u16,
}

fn build_panel_materials_and_hair(
    bundle: &CharacterBundle,
    shared: &SharedBundleAssets,
    snapshot: Option<&SettledPanelSnapshot>,
) -> (Vec<RichMaterial>, Vec<CompactHairSegment>) {
    let mut materials: Vec<RichMaterial> = bundle
        .materials
        .iter()
        .map(|spec| convert_material(spec, &shared.texture_index_by_id, None))
        .collect();

    // Update base hair material hair_params from the first matching strand if available.
    for (mat_idx, spec) in bundle.materials.iter().enumerate() {
        if spec.kind == MaterialKind::Hair
            && let Some(first_strand) = bundle
                .hair
                .strands
                .iter()
                .find(|s| s.material_id == mat_idx as u32)
        {
            let r = f64::from(first_strand.roughness).clamp(0.05, 1.0);
            let hp = HairBsdfParams {
                melanin: f64::from(first_strand.melanin).clamp(0.0, 2.0),
                pheomelanin: f64::from(first_strand.pheomelanin).clamp(0.0, 2.0),
                longitudinal_roughness: r,
                azimuthal_roughness: (r * 1.15).clamp(0.05, 1.0),
                ior: if spec.ior > 1.01 {
                    f64::from(spec.ior)
                } else {
                    1.55
                },
                ..HairBsdfParams::default()
            };
            materials[mat_idx].hair_params = Some(hp);
        }
    }

    let mut variant_map: HashMap<HairVariantKey, u32> = HashMap::new();
    let total_segs: usize = bundle
        .hair
        .strands
        .iter()
        .map(|s| s.points.len().saturating_sub(1))
        .sum();
    let mut hair_segments = Vec::with_capacity(total_segs);

    for (strand_idx, strand) in bundle.hair.strands.iter().enumerate() {
        let pts = match snapshot {
            Some(snap) => &snap.strand_points[strand_idx],
            None => &strand.points,
        };
        if pts.len() < 2 {
            continue;
        }

        let base_mat_id = strand.material_id;
        let base_spec = &bundle.materials[base_mat_id as usize];
        let key = HairVariantKey {
            base_mat_id,
            melanin_q: (strand.melanin.clamp(0.0, 2.0) * 200.0).round() as u16,
            pheomelanin_q: (strand.pheomelanin.clamp(0.0, 2.0) * 200.0).round() as u16,
            roughness_q: (strand.roughness.clamp(0.04, 1.0) * 200.0).round() as u16,
        };
        let resolved_mat_id = *variant_map.entry(key).or_insert_with(|| {
            let hp = HairBsdfParams {
                melanin: f64::from(strand.melanin).clamp(0.0, 2.0),
                pheomelanin: f64::from(strand.pheomelanin).clamp(0.0, 2.0),
                longitudinal_roughness: f64::from(strand.roughness).clamp(0.05, 1.0),
                azimuthal_roughness: (f64::from(strand.roughness) * 1.15).clamp(0.05, 1.0),
                ior: if base_spec.ior > 1.01 {
                    f64::from(base_spec.ior)
                } else {
                    1.55
                },
                ..HairBsdfParams::default()
            };
            if materials[base_mat_id as usize].hair_params == Some(hp) {
                base_mat_id
            } else {
                let mut cloned = materials[base_mat_id as usize];
                cloned.hair_params = Some(hp);
                let new_id = materials.len() as u32;
                materials.push(cloned);
                new_id
            }
        });

        for k in 0..(pts.len() - 1) {
            let p0 = pts[k];
            let p1 = pts[k + 1];
            let r0 = strand.radii[k];
            let r1 = strand.radii[k + 1];
            if !p0.iter().all(|v| v.is_finite())
                || !p1.iter().all(|v| v.is_finite())
                || !r0.is_finite()
                || !r1.is_finite()
                || r0 < 0.0
                || r1 < 0.0
                || (r0 == 0.0 && r1 == 0.0)
            {
                continue;
            }
            hair_segments.push(CompactHairSegment {
                p0,
                r0,
                p1,
                r1,
                u0: strand.uvs[k][0],
                u1: strand.uvs[k + 1][0],
                strand_id: strand_idx as u32,
                material_id: resolved_mat_id,
            });
        }
    }

    (materials, hair_segments)
}

/// Builds a self-contained `StudioScene` (and per-panel `StudioBvh`) for one turnaround panel.
///
/// Extracts geometry from `bundle.settled_panels` matching `panel.panel_index`, or falls back
/// to `bundle.submeshes`/`bundle.hair` when `bundle.settled_panels` is empty.
pub fn build_panel_scene(
    bundle: &CharacterBundle,
    shared: &SharedBundleAssets,
    panel: &PanelSpec,
) -> Result<StudioScene, RenderError> {
    let snapshot = if bundle.settled_panels.is_empty() {
        None
    } else {
        let snap = bundle
            .settled_panels
            .iter()
            .find(|s| s.panel_index == panel.panel_index)
            .ok_or_else(|| {
                RenderError::InvalidBundle(format!(
                    "settled_panels is non-empty but missing snapshot for panel_index {}",
                    panel.panel_index
                ))
            })?;
        Some(snap)
    };

    let total_tris: usize = bundle.submeshes.iter().map(|s| s.indices.len()).sum();
    let mut triangles = Vec::with_capacity(total_tris);
    for (si, sub) in bundle.submeshes.iter().enumerate() {
        let (pos, nrm, tang) = match snapshot {
            Some(snap) => (
                snap.submesh_positions[si].as_slice(),
                snap.submesh_normals[si].as_slice(),
                snap.submesh_tangents[si].as_slice(),
            ),
            None => (
                sub.positions.as_slice(),
                sub.normals.as_slice(),
                sub.tangents.as_slice(),
            ),
        };
        append_submesh_triangles(sub, pos, nrm, tang, &mut triangles);
    }

    let (materials, hair_segments) = build_panel_materials_and_hair(bundle, shared, snapshot);
    let bvh = StudioBvh::build(triangles, hair_segments, 1e4)?;
    let character_aabb: Aabb = bvh.bounds();

    let camera = Camera {
        eye: Vec3::new(panel.camera.eye[0], panel.camera.eye[1], panel.camera.eye[2]),
        look_at: Vec3::new(
            panel.camera.target[0],
            panel.camera.target[1],
            panel.camera.target[2],
        ),
        up: Vec3::new(panel.camera.up[0], panel.camera.up[1], panel.camera.up[2]),
        fov_y_deg: panel.camera.fov_y_deg,
    };

    let (lights, backdrop) = convert_lighting(&bundle.turnaround.lighting, panel.light_scale);

    Ok(StudioScene {
        camera,
        bvh,
        materials,
        textures: shared.textures.clone(),
        lights,
        backdrop,
        character_aabb: Some(character_aabb),
        lights_visible_to_camera: false,
    })
}

/// Computes scaled panel rectangles across `[0..width) x [0..height)` from `TurnaroundRig`.
pub fn compute_panel_layouts(
    bundle: &CharacterBundle,
    width: u32,
    height: u32,
) -> Result<Vec<PanelLayout>, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidConfig(
            "output width and height must be > 0".into(),
        ));
    }
    let panels = &bundle.turnaround.panels;
    if panels.is_empty() {
        return Err(RenderError::InvalidBundle(
            "TurnaroundRig contains zero panels".into(),
        ));
    }

    let mut max_rx = 0_u32;
    let mut max_ry = 0_u32;
    let all_nonzero = panels.iter().all(|p| p.viewport_px[2] > 0 && p.viewport_px[3] > 0);
    if all_nonzero {
        for p in panels {
            max_rx = max_rx.max(p.viewport_px[0].saturating_add(p.viewport_px[2]));
            max_ry = max_ry.max(p.viewport_px[1].saturating_add(p.viewport_px[3]));
        }
    }

    let mut layouts = Vec::with_capacity(panels.len());
    if all_nonzero && max_rx > 0 && max_ry > 0 {
        for p in panels {
            let [vx, vy, vw, vh] = p.viewport_px;
            let x0 = ((u64::from(vx) * u64::from(width)) / u64::from(max_rx)) as u32;
            let x1 = ((u64::from(vx + vw) * u64::from(width)) / u64::from(max_rx)) as u32;
            let y0 = ((u64::from(vy) * u64::from(height)) / u64::from(max_ry)) as u32;
            let y1 = ((u64::from(vy + vh) * u64::from(height)) / u64::from(max_ry)) as u32;
            layouts.push(PanelLayout {
                panel_index: p.panel_index,
                x: x0,
                y: y0,
                width: x1.saturating_sub(x0),
                height: y1.saturating_sub(y0),
            });
        }
    } else {
        let n = panels.len() as u64;
        for (i, p) in panels.iter().enumerate() {
            let idx = i as u64;
            let x0 = ((idx * u64::from(width)) / n) as u32;
            let x1 = (((idx + 1) * u64::from(width)) / n) as u32;
            layouts.push(PanelLayout {
                panel_index: p.panel_index,
                x: x0,
                y: 0,
                width: x1.saturating_sub(x0),
                height,
            });
        }
    }

    Ok(layouts)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DoneHeader {
    panel_w: u32,
    panel_h: u32,
    local_x0: u32,
    local_y0: u32,
    local_w: u32,
    local_h: u32,
    tile_size: u32,
    spp: u32,
    denoise: u8,
    tonemap: u8,
    seed: u64,
    num_tiles: u32,
}

impl DoneHeader {
    fn encode(&self) -> [u8; DONE_HEADER_BYTES] {
        let mut buf = [0_u8; DONE_HEADER_BYTES];
        buf[0..8].copy_from_slice(DONE_MAGIC);
        buf[8..12].copy_from_slice(&self.panel_w.to_le_bytes());
        buf[12..16].copy_from_slice(&self.panel_h.to_le_bytes());
        buf[16..20].copy_from_slice(&self.local_x0.to_le_bytes());
        buf[20..24].copy_from_slice(&self.local_y0.to_le_bytes());
        buf[24..28].copy_from_slice(&self.local_w.to_le_bytes());
        buf[28..32].copy_from_slice(&self.local_h.to_le_bytes());
        buf[32..36].copy_from_slice(&self.tile_size.to_le_bytes());
        buf[36..40].copy_from_slice(&self.spp.to_le_bytes());
        buf[40] = self.denoise;
        buf[41] = self.tonemap;
        buf[44..52].copy_from_slice(&self.seed.to_le_bytes());
        buf[52..56].copy_from_slice(&self.num_tiles.to_le_bytes());
        buf
    }

    fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < DONE_HEADER_BYTES || &buf[0..8] != DONE_MAGIC {
            return None;
        }
        Some(Self {
            panel_w: u32::from_le_bytes(buf[8..12].try_into().ok()?),
            panel_h: u32::from_le_bytes(buf[12..16].try_into().ok()?),
            local_x0: u32::from_le_bytes(buf[16..20].try_into().ok()?),
            local_y0: u32::from_le_bytes(buf[20..24].try_into().ok()?),
            local_w: u32::from_le_bytes(buf[24..28].try_into().ok()?),
            local_h: u32::from_le_bytes(buf[28..32].try_into().ok()?),
            tile_size: u32::from_le_bytes(buf[32..36].try_into().ok()?),
            spp: u32::from_le_bytes(buf[36..40].try_into().ok()?),
            denoise: buf[40],
            tonemap: buf[41],
            seed: u64::from_le_bytes(buf[44..52].try_into().ok()?),
            num_tiles: u32::from_le_bytes(buf[52..56].try_into().ok()?),
        })
    }
}

struct DoneBitmask {
    header: DoneHeader,
    bits: Vec<u8>,
}

impl DoneBitmask {
    fn new(header: DoneHeader) -> Self {
        let len = (header.num_tiles as usize).div_ceil(8);
        Self {
            header,
            bits: vec![0_u8; len],
        }
    }

    fn load_matching(path: &Path, expected: DoneHeader) -> Result<Option<Self>, RenderError> {
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        let Some(found) = DoneHeader::decode(&bytes) else {
            return Err(RenderError::ResumeCacheMismatch(format!(
                "corrupt or unrecognized checkpoint header in {}",
                path.display()
            )));
        };
        if found != expected {
            return Err(RenderError::ResumeCacheMismatch(format!(
                "checkpoint parameters in {} do not match current render config",
                path.display()
            )));
        }
        let expected_bits = (expected.num_tiles as usize).div_ceil(8);
        if bytes.len() != DONE_HEADER_BYTES + expected_bits {
            return Err(RenderError::ResumeCacheMismatch(format!(
                "checkpoint bitmask length mismatch in {}",
                path.display()
            )));
        }
        Ok(Some(Self {
            header: found,
            bits: bytes[DONE_HEADER_BYTES..].to_vec(),
        }))
    }

    #[inline]
    fn is_done(&self, tile_idx: usize) -> bool {
        (self.bits[tile_idx / 8] & (1 << (tile_idx % 8))) != 0
    }

    #[inline]
    fn mark_done(&mut self, tile_idx: usize) {
        self.bits[tile_idx / 8] |= 1 << (tile_idx % 8);
    }

    fn save(&self, path: &Path) -> Result<(), RenderError> {
        let mut payload = Vec::with_capacity(DONE_HEADER_BYTES + self.bits.len());
        payload.extend_from_slice(&self.header.encode());
        payload.extend_from_slice(&self.bits);
        fs::write(path, payload)?;
        Ok(())
    }
}

struct TempDirGuard {
    path: PathBuf,
    cleanup: bool,
}

impl TempDirGuard {
    fn create_temp() -> Result<Self, RenderError> {
        let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("broadsword_studio_render_{pid}_{id}"));
        fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            cleanup: true,
        })
    }

    fn persistent(path: &Path) -> Result<Self, RenderError> {
        fs::create_dir_all(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            cleanup: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct PanelIntersection {
    panel_index: u32,
    panel_w: u32,
    panel_h: u32,
    local_x0: u32,
    local_y0: u32,
    local_w: u32,
    local_h: u32,
    out_x0: u32,
    out_y0: u32,
}

/// Renders the requested turnaround panels (or crop) from `bundle` to an RGB8 PNG at `out_path`
/// using panel-by-panel BVH construction, `256x256` halo-overlapped tiled rendering, resumable
/// `.rgb8` + `.done` caches, and streaming scanline PNG encoding (`< 64 MB` assembly RAM).
pub fn render_turnaround_to_png(
    bundle: &CharacterBundle,
    out_path: &Path,
    config: &StudioRenderConfig,
) -> Result<RenderStats, RenderError> {
    bundle.validate()?;
    if config.spp == 0 {
        return Err(RenderError::InvalidConfig("spp must be > 0".into()));
    }
    if config.tile_size == 0 {
        return Err(RenderError::InvalidConfig("tile_size must be > 0".into()));
    }

    let layouts = compute_panel_layouts(bundle, config.width, config.height)?;
    let target = match config.crop {
        Some(c) => {
            if c.width == 0 || c.height == 0 {
                return Err(RenderError::InvalidConfig(
                    "crop width and height must be > 0".into(),
                ));
            }
            if c.x.saturating_add(c.width) > config.width
                || c.y.saturating_add(c.height) > config.height
            {
                return Err(RenderError::InvalidConfig(format!(
                    "crop {}x{}+{}+{} exceeds canvas {}x{}",
                    c.width, c.height, c.x, c.y, config.width, config.height
                )));
            }
            c
        }
        None => CropRect {
            x: 0,
            y: 0,
            width: config.width,
            height: config.height,
        },
    };

    let selected_set: Vec<u32> = if config.panels.is_empty() {
        bundle.turnaround.panels.iter().map(|p| p.panel_index).collect()
    } else {
        for &pi in &config.panels {
            if !bundle.turnaround.panels.iter().any(|p| p.panel_index == pi) {
                return Err(RenderError::InvalidConfig(format!(
                    "requested panel index {pi} not found in TurnaroundRig"
                )));
            }
        }
        config.panels.clone()
    };

    let tile_dir_guard = match &config.tile_dir {
        Some(dir) => TempDirGuard::persistent(dir)?,
        None => TempDirGuard::create_temp()?,
    };
    let tile_dir = tile_dir_guard.path();

    let shared = SharedBundleAssets::from_bundle(bundle)?;
    let exposure = 2.0_f64.powf(f64::from(bundle.turnaround.lighting.exposure_ev));
    let mut intersections = Vec::new();
    let mut panels_rendered = 0_usize;
    let mut tiles_rendered = 0_usize;
    let mut tiles_skipped_resume = 0_usize;
    let mut peak_panel_bvh_bytes = 0_usize;

    for layout in &layouts {
        let ix0 = layout.x.max(target.x);
        let iy0 = layout.y.max(target.y);
        let ix1 = layout
            .x
            .saturating_add(layout.width)
            .min(target.x.saturating_add(target.width));
        let iy1 = layout
            .y
            .saturating_add(layout.height)
            .min(target.y.saturating_add(target.height));
        if ix0 >= ix1 || iy0 >= iy1 {
            continue;
        }

        let inter = PanelIntersection {
            panel_index: layout.panel_index,
            panel_w: layout.width,
            panel_h: layout.height,
            local_x0: ix0 - layout.x,
            local_y0: iy0 - layout.y,
            local_w: ix1 - ix0,
            local_h: iy1 - iy0,
            out_x0: ix0 - target.x,
            out_y0: iy0 - target.y,
        };

        let rgb8_path = tile_dir.join(format!("panel_{}.rgb8", inter.panel_index));
        let done_path = tile_dir.join(format!("panel_{}.done", inter.panel_index));

        if selected_set.contains(&inter.panel_index) {
            let panel_spec = bundle
                .turnaround
                .panels
                .iter()
                .find(|p| p.panel_index == inter.panel_index)
                .ok_or_else(|| {
                    RenderError::InvalidBundle(format!("missing PanelSpec {}", inter.panel_index))
                })?;

            let tiles_x = inter.local_w.div_ceil(config.tile_size);
            let tiles_y = inter.local_h.div_ceil(config.tile_size);
            let num_tiles = tiles_x * tiles_y;
            let panel_seed = config
                .seed
                .wrapping_add(u64::from(inter.panel_index).wrapping_mul(0x9E37_79B9_7F4A_7C15));

            let expected_header = DoneHeader {
                panel_w: inter.panel_w,
                panel_h: inter.panel_h,
                local_x0: inter.local_x0,
                local_y0: inter.local_y0,
                local_w: inter.local_w,
                local_h: inter.local_h,
                tile_size: config.tile_size,
                spp: config.spp,
                denoise: u8::from(config.denoise),
                tonemap: tonemap_to_tag(config.tonemap),
                seed: panel_seed,
                num_tiles,
            };

            let mut bitmask = if config.resume && done_path.exists() && rgb8_path.exists() {
                DoneBitmask::load_matching(&done_path, expected_header)?
                    .unwrap_or_else(|| DoneBitmask::new(expected_header))
            } else {
                DoneBitmask::new(expected_header)
            };

            let all_cached = (0..num_tiles as usize).all(|ti| bitmask.is_done(ti));
            let expected_rgb_bytes =
                u64::from(inter.local_w) * u64::from(inter.local_h) * 3_u64;

            if !all_cached {
                let mut rgb_file = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .open(&rgb8_path)?;
                if rgb_file.metadata()?.len() != expected_rgb_bytes {
                    rgb_file.set_len(expected_rgb_bytes)?;
                }

                // Scoped per-panel scene + BVH: previous panel's BVH is freed before building next.
                let scene = build_panel_scene(bundle, &shared, panel_spec)?;
                peak_panel_bvh_bytes = peak_panel_bvh_bytes.max(scene.bvh.memory_bytes());
                panels_rendered += 1;

                let mut tile_rgb_row = vec![0_u8; (config.tile_size as usize) * 3];

                for ty_i in 0..tiles_y {
                    for tx_i in 0..tiles_x {
                        let tile_idx = (ty_i * tiles_x + tx_i) as usize;
                        if config.resume && bitmask.is_done(tile_idx) {
                            tiles_skipped_resume += 1;
                            continue;
                        }

                        let rel_x = tx_i * config.tile_size;
                        let rel_y = ty_i * config.tile_size;
                        let tw = config.tile_size.min(inter.local_w - rel_x);
                        let th = config.tile_size.min(inter.local_h - rel_y);

                        let tile_params = TileRenderParams {
                            full_width: inter.panel_w,
                            full_height: inter.panel_h,
                            tile_x: inter.local_x0 + rel_x,
                            tile_y: inter.local_y0 + rel_y,
                            tile_w: tw,
                            tile_h: th,
                            halo_px: if config.denoise { config.halo_px } else { 0 },
                            spp: config.spp,
                            min_spp: config.min_spp.clamp(1, config.spp),
                            variance_threshold: config.variance_threshold,
                            max_depth: config.max_depth,
                            sss_max_steps: config.sss_max_steps,
                            seed: panel_seed,
                            num_threads: config.num_threads,
                            denoise: config.denoise,
                            ..TileRenderParams::default()
                        };

                        let tile_out = render_tile_mt(&scene, tile_params);
                        let tw_u = tw as usize;
                        let th_u = th as usize;
                        let row_bytes = tw_u * 3;

                        for row in 0..th_u {
                            let src_off = row * tw_u;
                            for col in 0..tw_u {
                                let rad = tile_out.radiance[src_off + col];
                                let px = tonemap_to_srgb_u8(
                                    Vec3::new(
                                        f64::from(rad[0]),
                                        f64::from(rad[1]),
                                        f64::from(rad[2]),
                                    ),
                                    exposure,
                                    config.tonemap,
                                );
                                let dst = col * 3;
                                tile_rgb_row[dst] = px[0];
                                tile_rgb_row[dst + 1] = px[1];
                                tile_rgb_row[dst + 2] = px[2];
                            }
                            let file_off = (u64::from(rel_y + row as u32) * u64::from(inter.local_w)
                                + u64::from(rel_x))
                                * 3;
                            rgb_file.seek(SeekFrom::Start(file_off))?;
                            rgb_file.write_all(&tile_rgb_row[..row_bytes])?;
                        }
                        rgb_file.flush()?;
                        bitmask.mark_done(tile_idx);
                        bitmask.save(&done_path)?;
                        tiles_rendered += 1;
                    }
                }
            } else {
                tiles_skipped_resume += num_tiles as usize;
            }
        }

        intersections.push(inter);
    }

    stream_assemble_png(
        out_path,
        target.width,
        target.height,
        tile_dir,
        &intersections,
    )?;

    Ok(RenderStats {
        out_width: target.width,
        out_height: target.height,
        panels_rendered,
        tiles_rendered,
        tiles_skipped_resume,
        peak_panel_bvh_bytes,
    })
}

/// Streams horizontal scanlines across panel `.rgb8` strip caches directly into `png::Encoder`.
/// Memory footprint stays well under 64 MB even at 32768x18432.
fn stream_assemble_png(
    out_path: &Path,
    out_width: u32,
    out_height: u32,
    tile_dir: &Path,
    intersections: &[PanelIntersection],
) -> Result<(), RenderError> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    struct StripReader {
        inter_idx: usize,
        file: File,
        row_buf: Vec<u8>,
    }

    let mut readers: Vec<StripReader> = Vec::with_capacity(intersections.len());
    for (idx, inter) in intersections.iter().enumerate() {
        let rgb8_path = tile_dir.join(format!("panel_{}.rgb8", inter.panel_index));
        if rgb8_path.exists() {
            let expected_bytes = u64::from(inter.local_w) * u64::from(inter.local_h) * 3_u64;
            let file = File::open(&rgb8_path)?;
            if file.metadata()?.len() >= expected_bytes {
                readers.push(StripReader {
                    inter_idx: idx,
                    file,
                    row_buf: vec![0_u8; (inter.local_w as usize) * 3],
                });
            }
        }
    }

    let out_file = File::create(out_path)?;
    let buf_writer = BufWriter::with_capacity(1024 * 1024, out_file);
    let mut encoder = png::Encoder::new(buf_writer, out_width, out_height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| RenderError::Png(e.to_string()))?;
    {
        let mut stream_writer = writer
            .stream_writer_with_size(1024 * 1024)
            .map_err(|e| RenderError::Png(e.to_string()))?;

        let mut scanline = vec![0_u8; (out_width as usize) * 3];
        for y in 0..out_height {
            scanline.fill(0);
            for sr in &mut readers {
                let inter = &intersections[sr.inter_idx];
                if y >= inter.out_y0 && y < inter.out_y0 + inter.local_h {
                    let local_y = y - inter.out_y0;
                    let file_off = u64::from(local_y) * u64::from(inter.local_w) * 3_u64;
                    sr.file.seek(SeekFrom::Start(file_off))?;
                    sr.file.read_exact(&mut sr.row_buf)?;
                    let dst_off = (inter.out_x0 as usize) * 3;
                    scanline[dst_off..dst_off + sr.row_buf.len()].copy_from_slice(&sr.row_buf);
                }
            }
            stream_writer.write_all(&scanline)?;
        }
        stream_writer
            .finish()
            .map_err(|e| RenderError::Png(e.to_string()))?;
    }
    writer
        .finish()
        .map_err(|e| RenderError::Png(e.to_string()))?;

    Ok(())
}

/// Configuration for unified GPU/CPU DCC rendering (`--usd` or `--bundle` RT mode).
#[derive(Debug, Clone, PartialEq)]
pub struct DccRenderConfig {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub max_bounces: u32,
    pub seed: u32,
    pub exposure_scale: f32,
    pub exposure_ev: f32,
    pub white_balance_temp_k: f32,
    pub white_balance_tint: f32,
    pub backend: RenderBackend,
    pub rt_backend: RayTracingBackend,
    pub cpu_rt_backend: CpuRtBackend,
    pub color_pipeline: ColorPipeline,
    pub denoise: bool,
    pub denoiser_mode: DenoiserMode,
    pub output_aovs: bool,
    pub focal_mm: Option<f64>,
    pub sensor_width_mm: Option<f64>,
    pub f_stop: Option<f64>,
    pub focus_distance_m: Option<f64>,
    pub cam_eye: Option<[f64; 3]>,
    pub cam_target: Option<[f64; 3]>,
    pub panel_index: u32,
    pub include_hair: bool,
    pub usd_backend: Option<UsdBackendKind>,
}

impl Default for DccRenderConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            spp: 16,
            max_bounces: 10,
            seed: 1,
            exposure_scale: 1.0,
            exposure_ev: 0.0,
            white_balance_temp_k: 6500.0,
            white_balance_tint: 0.0,
            backend: RenderBackend::Gpu,
            rt_backend: RayTracingBackend::Auto,
            cpu_rt_backend: CpuRtBackend::Auto,
            color_pipeline: ColorPipeline::OcioAces2,
            denoise: false,
            denoiser_mode: DenoiserMode::Auto,
            output_aovs: false,
            focal_mm: None,
            sensor_width_mm: None,
            f_stop: None,
            focus_distance_m: None,
            cam_eye: None,
            cam_target: None,
            panel_index: 0,
            include_hair: true,
            usd_backend: None,
        }
    }
}

fn dcc_to_rt_job(cfg: &DccRenderConfig, width: u32, height: u32, seed: u32) -> RtJobParams {
    let want_denoise = match cfg.denoiser_mode {
        DenoiserMode::None => false,
        DenoiserMode::Auto => cfg.denoise,
        _ => true,
    };
    RtJobParams {
        width,
        height,
        spp: cfg.spp,
        max_bounces: cfg.max_bounces,
        seed,
        exposure_scale: cfg.exposure_scale,
        exposure_ev: cfg.exposure_ev,
        white_balance_temp_k: cfg.white_balance_temp_k,
        white_balance_tint: cfg.white_balance_tint,
        backend: cfg.backend,
        rt_backend: cfg.rt_backend,
        cpu_rt_backend: cfg.cpu_rt_backend,
        color_pipeline: cfg.color_pipeline,
        denoise: cfg.denoise,
        denoiser_mode: cfg.denoiser_mode,
        output_aovs: cfg.output_aovs || want_denoise,
    }
}

fn apply_camera_overrides(scene: &mut PreparedRtScene, cfg: &DccRenderConfig) {
    if let Some(eye) = cfg.cam_eye {
        scene.camera.eye = Vec3::new(eye[0], eye[1], eye[2]);
    }
    if let Some(target) = cfg.cam_target {
        scene.camera.look_at = Vec3::new(target[0], target[1], target[2]);
    }
    if let Some(fl) = cfg.focal_mm {
        scene.camera.focal_length_mm = fl.max(1.0);
        scene.camera.sensor_height_mm = None;
    }
    if let Some(sw) = cfg.sensor_width_mm {
        scene.camera.sensor_width_mm = sw.max(1.0);
        scene.camera.sensor_height_mm = None;
    }
    if let Some(fstop) = cfg.f_stop {
        scene.camera.f_stop = fstop.max(0.0);
    }
    if let Some(fd) = cfg.focus_distance_m {
        scene.camera.focus_distance_m = fd.max(0.01);
    } else if cfg.cam_eye.is_some() || cfg.cam_target.is_some() {
        scene.camera.focus_distance_m = (scene.camera.look_at - scene.camera.eye).length().max(0.05);
    }
}

fn emit_dcc_outputs(
    out: &RtJobOutput,
    scene: &PreparedRtScene,
    source_label: &str,
    png_path: Option<&Path>,
    exr_path: Option<&Path>,
    json_report_path: Option<&Path>,
) -> Result<(), RenderError> {
    let png_encode_ms = if let Some(png) = png_path {
        let t_png = std::time::Instant::now();
        write_srgb_png(png, out.width, out.height, 4, &out.display_rgba8)
            .map_err(RenderError::Png)?;
        t_png.elapsed().as_secs_f64() * 1e3
    } else {
        0.0
    };
    if let Some(exr) = exr_path {
        write_hdr_exr(exr, out.width, out.height, &out.hdr_rgba32f)
            .map_err(RenderError::InvalidConfig)?;
    }
    if let Some(json_path) = json_report_path {
        if let Some(parent) = json_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let extra = [
            ("source", format!("\"{}\"", source_label.replace('\\', "/").replace('"', "\\\""))),
            ("usd_backend", format!("\"{}\"", scene.usd_backend)),
            ("usd_selection_reason", format!("\"{}\"", scene.usd_selection_reason.replace('\\', "/").replace('"', "\\\""))),
            ("prototype_count", format!("{}", scene.prototype_count)),
            ("scene_instances", format!("{}", scene.instance_count)),
            ("up_axis", format!("\"{}\"", scene.up_axis)),
            ("scene_scale", format!("{:.6}", scene.scene_scale)),
            ("focal_length_mm", format!("{:.3}", scene.camera.focal_length_mm)),
            ("f_stop", format!("{:.3}", scene.camera.f_stop)),
            ("focus_distance_m", format!("{:.4}", scene.camera.focus_distance_m)),
            ("authored_cameras", format!("{}", scene.authored_camera_count)),
            ("authored_lights", format!("{}", scene.authored_light_count)),
            ("png_encode_ms", format!("{png_encode_ms:.3}")),
        ];
        fs::write(json_path, out.to_json_report(&extra))?;
    }
    Ok(())
}

/// Loads an OpenUSD stage (`usd`, `usda`, `usdc`, `usdz`), renders via GPU (`GpuPathTracer`) or CPU
/// reference, and writes optional PNG (`mediaio::png`), HDR OpenEXR (`mediaio::exr`), and JSON telemetry.
pub fn render_usd_to_outputs(
    usd_path: &Path,
    png_path: Option<&Path>,
    exr_path: Option<&Path>,
    json_report_path: Option<&Path>,
    cfg: &DccRenderConfig,
) -> Result<RtJobOutput, RenderError> {
    let (mut prepared, _decision) = PreparedRtScene::load_usd_with_backend(
        usd_path,
        &UsdLoadOptions::default(),
        cfg.usd_backend,
    )
    .map_err(RenderError::InvalidConfig)?;
    apply_camera_overrides(&mut prepared, cfg);
    let job = dcc_to_rt_job(cfg, cfg.width, cfg.height, cfg.seed);
    let mut session = RenderSession::new();
    let out = session
        .render(&mut prepared, &job)
        .map_err(RenderError::InvalidConfig)?;
    emit_dcc_outputs(
        &out,
        &prepared,
        &usd_path.display().to_string(),
        png_path,
        exr_path,
        json_report_path,
    )?;
    Ok(out)
}

/// Loads an artist-authored `.glb` / `.vrm` character asset (with optional external PBR map
/// directory) via `PreparedRtScene::load_glb_character`, renders via GPU/CPU RT, and emits outputs.
pub fn render_glb_to_outputs(
    glb_path: &Path,
    tex_dir: Option<&Path>,
    framing: CharacterLookdevFraming,
    png_path: Option<&Path>,
    exr_path: Option<&Path>,
    json_report_path: Option<&Path>,
    cfg: &DccRenderConfig,
) -> Result<RtJobOutput, RenderError> {
    let mut prepared = PreparedRtScene::load_glb_character(glb_path, tex_dir, framing)
        .map_err(RenderError::InvalidConfig)?;
    apply_camera_overrides(&mut prepared, cfg);
    let job = dcc_to_rt_job(cfg, cfg.width, cfg.height, cfg.seed);
    let mut session = RenderSession::new();
    let out = session
        .render(&mut prepared, &job)
        .map_err(RenderError::InvalidConfig)?;
    emit_dcc_outputs(
        &out,
        &prepared,
        &glb_path.display().to_string(),
        png_path,
        exr_path,
        json_report_path,
    )?;
    Ok(out)
}

/// Renders a `BSCHAR01` [`CharacterBundle`] panel via unified GPU/CPU compute RT + OCIO ACES 2.0 / Khronos,
/// writing optional PNG, HDR EXR, and deterministic JSON telemetry.
pub fn render_bundle_rt_to_outputs(
    bundle: &CharacterBundle,
    source_label: &str,
    png_path: Option<&Path>,
    exr_path: Option<&Path>,
    json_report_path: Option<&Path>,
    cfg: &DccRenderConfig,
) -> Result<RtJobOutput, RenderError> {
    let mut prepared =
        PreparedRtScene::from_character_bundle(bundle, cfg.panel_index, cfg.include_hair)
            .map_err(RenderError::InvalidBundle)?;
    apply_camera_overrides(&mut prepared, cfg);
    let job = dcc_to_rt_job(cfg, cfg.width, cfg.height, cfg.seed);
    let out = prepared.render(&job).map_err(RenderError::InvalidConfig)?;
    emit_dcc_outputs(
        &out,
        &prepared,
        source_label,
        png_path,
        exr_path,
        json_report_path,
    )?;
    Ok(out)
}

/// Summary telemetry for a stitched multi-panel GPU/CPU RT character turnaround.
#[derive(Debug, Clone)]
pub struct TurnaroundRtSummary {
    pub width: u32,
    pub height: u32,
    pub panels: usize,
    pub total_rays: u64,
    pub wall_ms: f64,
    pub denoise_ms: f64,
    pub panel_outputs: Vec<RtJobOutput>,
}

/// Renders a 4-panel `BSCHAR01` turnaround via GPU/CPU RT + optional JointATrous denoiser
/// + OCIO ACES 2.0 / Khronos and stitches all panels side-by-side into `out_png`.
pub fn render_bundle_turnaround_rt(
    bundle: &CharacterBundle,
    out_png: &Path,
    cfg: &DccRenderConfig,
) -> Result<TurnaroundRtSummary, RenderError> {
    let panel_count = bundle.turnaround.panels.len().max(1);
    let panel_w = cfg.width / (panel_count as u32);
    let panel_h = cfg.height;
    if panel_w == 0 || panel_h == 0 {
        return Err(RenderError::InvalidConfig(
            "turnaround dimensions must produce non-zero panel size".into(),
        ));
    }
    let full_w = panel_w * (panel_count as u32);
    let mut stitched_rgba8 = vec![0_u8; (full_w as usize) * (panel_h as usize) * 4];
    let mut panel_outputs = Vec::with_capacity(panel_count);
    let mut total_rays = 0_u64;
    let mut wall_ms = 0.0_f64;
    let mut denoise_ms = 0.0_f64;

    let mut session = RenderSession::new();
    for idx in 0..panel_count {
        let mut prepared =
            PreparedRtScene::from_character_bundle(bundle, idx as u32, cfg.include_hair)
                .map_err(RenderError::InvalidBundle)?;
        let mut panel_cfg = cfg.clone();
        panel_cfg.panel_index = idx as u32;
        if cfg.cam_eye.is_some() || cfg.cam_target.is_some() || cfg.focal_mm.is_some() {
            apply_camera_overrides(&mut prepared, &panel_cfg);
        }
        let job = dcc_to_rt_job(&panel_cfg, panel_w, panel_h, cfg.seed.wrapping_add(idx as u32));
        let out = session
            .render(&mut prepared, &job)
            .map_err(RenderError::InvalidConfig)?;

        for y in 0..(panel_h as usize) {
            let src_start = y * (panel_w as usize) * 4;
            let src_end = src_start + (panel_w as usize) * 4;
            let dst_start = (y * (full_w as usize) + idx * (panel_w as usize)) * 4;
            stitched_rgba8[dst_start..dst_start + (panel_w as usize) * 4]
                .copy_from_slice(&out.display_rgba8[src_start..src_end]);
        }

        total_rays = total_rays.saturating_add(out.total_rays);
        wall_ms += out.wall_ms;
        denoise_ms += out.denoise_ms;
        panel_outputs.push(out);
    }

    write_srgb_png(out_png, full_w, panel_h, 4, &stitched_rgba8).map_err(RenderError::Png)?;
    Ok(TurnaroundRtSummary {
        width: full_w,
        height: panel_h,
        panels: panel_count,
        total_rays,
        wall_ms,
        denoise_ms,
        panel_outputs,
    })
}

fn bilinear_resize_eval(img: &EvalImage, dst_w: u32, dst_h: u32) -> EvalImage {
    if img.width == dst_w && img.height == dst_h {
        return img.clone();
    }
    let sw = img.width as usize;
    let sh = img.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = vec![[0.0_f32; 4]; dw * dh];
    for dy in 0..dh {
        let fy = if dh > 1 {
            (dy as f32) * ((sh - 1) as f32) / ((dh - 1) as f32)
        } else {
            0.0
        };
        let y0 = (fy.floor() as usize).min(sh.saturating_sub(1));
        let y1 = (y0 + 1).min(sh.saturating_sub(1));
        let ty = fy - (y0 as f32);
        for dx in 0..dw {
            let fx = if dw > 1 {
                (dx as f32) * ((sw - 1) as f32) / ((dw - 1) as f32)
            } else {
                0.0
            };
            let x0 = (fx.floor() as usize).min(sw.saturating_sub(1));
            let x1 = (x0 + 1).min(sw.saturating_sub(1));
            let tx = fx - (x0 as f32);
            let c00 = img.rgba[y0 * sw + x0];
            let c10 = img.rgba[y0 * sw + x1];
            let c01 = img.rgba[y1 * sw + x0];
            let c11 = img.rgba[y1 * sw + x1];
            let mut px = [0.0_f32; 4];
            for ch in 0..4 {
                let top = c00[ch] * (1.0 - tx) + c10[ch] * tx;
                let bot = c01[ch] * (1.0 - tx) + c11[ch] * tx;
                px[ch] = top * (1.0 - ty) + bot * ty;
            }
            out[dy * dw + dx] = px;
        }
    }
    EvalImage {
        width: dst_w,
        height: dst_h,
        rgba: out,
        is_linear: img.is_linear,
    }
}

/// Evaluates `cand_png` against `ref_png` via `mediaio::visual_eval::evaluate`
/// (bilinearly resizing the candidate if dimensions differ) and optionally writes
/// a side-by-side reference/candidate/heatmap sheet to `sheet_png`.
pub fn evaluate_png_pair(
    ref_png: &Path,
    cand_png: &Path,
    sheet_png: Option<&Path>,
    crops: &[CropRegion],
) -> Result<VisualMetrics, RenderError> {
    let ref_dec = decode_png(&fs::read(ref_png)?, &DecodeLimits::standard_4k())
        .map_err(|e| RenderError::Png(format!("decode ref PNG failed: {e}")))?;
    let cand_dec = decode_png(&fs::read(cand_png)?, &DecodeLimits::standard_4k())
        .map_err(|e| RenderError::Png(format!("decode cand PNG failed: {e}")))?;
    let ref_eval = EvalImage::from_srgb_u8(
        ref_dec.width,
        ref_dec.height,
        ref_dec.channels,
        &ref_dec.data,
    )
    .map_err(|e| RenderError::Png(format!("ref EvalImage failed: {e}")))?;
    let cand_raw = EvalImage::from_srgb_u8(
        cand_dec.width,
        cand_dec.height,
        cand_dec.channels,
        &cand_dec.data,
    )
    .map_err(|e| RenderError::Png(format!("cand EvalImage failed: {e}")))?;
    let cand_eval = bilinear_resize_eval(&cand_raw, ref_eval.width, ref_eval.height);
    let metrics = evaluate(&ref_eval, &cand_eval)
        .map_err(|e| RenderError::Png(format!("visual_eval failed: {e}")))?;
    if let Some(sheet) = sheet_png {
        if let Some(parent) = sheet.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let png_bytes = generate_comparison_sheet_png(&ref_eval, &cand_eval, crops, 4.0)
            .map_err(|e| RenderError::Png(format!("comparison sheet failed: {e}")))?;
        fs::write(sheet, png_bytes)?;
    }
    Ok(metrics)
}

/// Exports a USD scene's prepared RT geometry (binary little-endian `.ply` per material),
/// camera, area lights, and material parameters into `out_dir` for feature-matched
/// Mitsuba 3 benchmarking.
pub fn export_usd_for_mitsuba(
    usd_path: &Path,
    out_dir: &Path,
    cfg: &DccRenderConfig,
) -> Result<(), RenderError> {
    let mut prepared = PreparedRtScene::load_usd_with_backend(
        usd_path,
        &UsdLoadOptions::default(),
        cfg.usd_backend,
    )
    .map(|(s, _)| s)
    .map_err(RenderError::InvalidConfig)?;
    apply_camera_overrides(&mut prepared, cfg);
    export_mitsuba_scene(&mut prepared.rt_scene, &prepared.camera, &prepared.env, out_dir)
}

fn export_mitsuba_scene(
    scene: &mut gpu::compute_rt::RtScene,
    cam: &path_tracer::camera::ThinLensCamera,
    env: &gpu::compute_rt::RtEnvironment,
    out_dir: &Path,
) -> Result<(), RenderError> {
    scene
        .ensure_lights_ready()
        .map_err(|e| RenderError::InvalidConfig(e.to_string()))?;
    scene
        .materialize_world_triangles()
        .map_err(|e| RenderError::InvalidConfig(format!("materialize world triangles: {e}")))?;
    let world_tris = &scene.triangles;
    fs::create_dir_all(out_dir)?;

    let mut by_mat: HashMap<u32, Vec<usize>> = HashMap::new();
    for (idx, tri) in world_tris.iter().enumerate() {
        if tri.light_id != u32::MAX {
            continue;
        }
        by_mat.entry(tri.material_id).or_default().push(idx);
    }

    let mut mat_ids: Vec<u32> = by_mat.keys().copied().collect();
    mat_ids.sort_unstable();

    let mut mat_entries = Vec::with_capacity(mat_ids.len());
    for mid in mat_ids {
        let tri_indices = &by_mat[&mid];
        let v_count = tri_indices.len() * 3;
        let f_count = tri_indices.len();
        let ply_name = format!("mat_{mid}.ply");
        let ply_path = out_dir.join(&ply_name);
        let mut buf = BufWriter::new(File::create(&ply_path)?);
        writeln!(buf, "ply")?;
        writeln!(buf, "format binary_little_endian 1.0")?;
        writeln!(buf, "element vertex {v_count}")?;
        writeln!(buf, "property float x")?;
        writeln!(buf, "property float y")?;
        writeln!(buf, "property float z")?;
        writeln!(buf, "property float nx")?;
        writeln!(buf, "property float ny")?;
        writeln!(buf, "property float nz")?;
        writeln!(buf, "element face {f_count}")?;
        writeln!(buf, "property list uchar int vertex_indices")?;
        writeln!(buf, "end_header")?;

        for &ti in tri_indices {
            let t = &world_tris[ti];
            let p1 = [t.p0[0] + t.e1[0], t.p0[1] + t.e1[1], t.p0[2] + t.e1[2]];
            let p2 = [t.p0[0] + t.e2[0], t.p0[1] + t.e2[1], t.p0[2] + t.e2[2]];
            for (p, n) in [(t.p0, t.n0), (p1, t.n1), (p2, t.n2)] {
                for f in [p[0], p[1], p[2], n[0], n[1], n[2]] {
                    buf.write_all(&f.to_le_bytes())?;
                }
            }
        }
        for fi in 0..f_count {
            buf.write_all(&[3_u8])?;
            let base = (fi * 3) as i32;
            for vi in [base, base + 1, base + 2] {
                buf.write_all(&vi.to_le_bytes())?;
            }
        }
        buf.flush()?;

        let m = &scene.materials[mid as usize];
        let mat_type_str = match m.material_type {
            gpu::compute_rt::MAT_EMISSIVE => "emissive",
            gpu::compute_rt::MAT_DIELECTRIC => "dielectric",
            gpu::compute_rt::MAT_SKIN => "skin",
            gpu::compute_rt::MAT_EYE => "eye",
            gpu::compute_rt::MAT_HAIR => "hair",
            gpu::compute_rt::MAT_CLOTH => "cloth",
            _ => "metallic_roughness",
        };
        let sigma_a = if (m.flags & gpu::compute_rt::MAT_FLAG_EXPLICIT_ABSORPTION) != 0 {
            m.subsurface_radius
        } else if m.material_type == gpu::compute_rt::MAT_DIELECTRIC {
            [
                -(m.base_color[0].clamp(1e-4, 1.0)).ln(),
                -(m.base_color[1].clamp(1e-4, 1.0)).ln(),
                -(m.base_color[2].clamp(1e-4, 1.0)).ln(),
            ]
        } else {
            [0.0; 3]
        };
        let thin_walled = (m.flags & gpu::compute_rt::MAT_FLAG_THIN_WALLED) != 0;
        mat_entries.push(format!(
            "    {{\"id\": {mid}, \"ply\": \"{ply_name}\", \"material_type\": \"{mat_type_str}\", \"base_color\": [{:.6}, {:.6}, {:.6}], \"roughness\": {:.6}, \"metallic\": {:.6}, \"ior\": {:.6}, \"transmission\": {:.6}, \"thin_walled\": {thin_walled}, \"absorption_sigma_a\": [{:.6}, {:.6}, {:.6}], \"emission\": [{:.6}, {:.6}, {:.6}]}}",
            m.base_color[0], m.base_color[1], m.base_color[2],
            m.roughness, m.metallic, m.ior, m.transmission,
            sigma_a[0], sigma_a[1], sigma_a[2],
            m.emission[0], m.emission[1], m.emission[2],
        ));
    }

    let mut light_entries = Vec::with_capacity(scene.lights.len());
    for l in &scene.lights {
        let p0 = l.p0;
        let p1 = [l.p0[0] + l.e1[0], l.p0[1] + l.e1[1], l.p0[2] + l.e1[2]];
        let p2 = [l.p0[0] + l.e2[0], l.p0[1] + l.e2[1], l.p0[2] + l.e2[2]];
        light_entries.push(format!(
            "    {{\"p0\": [{:.6}, {:.6}, {:.6}], \"p1\": [{:.6}, {:.6}, {:.6}], \"p2\": [{:.6}, {:.6}, {:.6}], \"emission\": [{:.6}, {:.6}, {:.6}]}}",
            p0[0], p0[1], p0[2], p1[0], p1[1], p1[2], p2[0], p2[1], p2[2],
            l.emission[0], l.emission[1], l.emission[2]
        ));
    }

    let fov_x_deg = 2.0
        * (cam.sensor_width_mm / (2.0 * cam.focal_length_mm))
            .atan()
            .to_degrees();
    let json = format!(
        "{{\n  \"camera\": {{\n    \"eye\": [{:.6}, {:.6}, {:.6}],\n    \"look_at\": [{:.6}, {:.6}, {:.6}],\n    \"up\": [{:.6}, {:.6}, {:.6}],\n    \"fov_x_deg\": {:.6}\n  }},\n  \"env\": {{\n    \"enabled\": {},\n    \"zenith\": [{:.6}, {:.6}, {:.6}],\n    \"horizon\": [{:.6}, {:.6}, {:.6}],\n    \"sun_enabled\": {},\n    \"sun_dir\": [{:.6}, {:.6}, {:.6}],\n    \"sun_half_angle_rad\": {:.6},\n    \"sun_radiance\": [{:.6}, {:.6}, {:.6}]\n  }},\n  \"materials\": [\n{}\n  ],\n  \"lights\": [\n{}\n  ]\n}}\n",
        cam.eye.x, cam.eye.y, cam.eye.z,
        cam.look_at.x, cam.look_at.y, cam.look_at.z,
        cam.up.x, cam.up.y, cam.up.z,
        fov_x_deg,
        env.enabled,
        env.zenith[0], env.zenith[1], env.zenith[2],
        env.horizon[0], env.horizon[1], env.horizon[2],
        env.sun_enabled,
        env.sun_dir[0], env.sun_dir[1], env.sun_dir[2],
        env.sun_half_angle_rad,
        env.sun_radiance[0], env.sun_radiance[1], env.sun_radiance[2],
        mat_entries.join(",\n"),
        light_entries.join(",\n"),
    );
    fs::write(out_dir.join("scene.json"), json)?;
    Ok(())
}

#[test]
fn mitsuba_export_includes_direct_and_transformed_triangles() {
    use gpu::compute_rt::{GpuRtMaterial, RtInstance, RtScene};

    let out = TempDirGuard::create_temp().unwrap();
    let mut scene = RtScene::new();
    scene.add_material(GpuRtMaterial::default());
    scene.add_triangle([1., 0., 0.], [2., 0., 0.], [1., 1., 0.], 0);
    let proto = scene.add_prototype(&[scene.triangles[0]]);
    let mut instance = RtInstance::identity(proto);
    instance.transform[3] = 4.;
    scene.add_instance(instance);

    export_mitsuba_scene(
        &mut scene,
        &Default::default(),
        &Default::default(),
        out.path(),
    )
    .unwrap();
    let json = fs::read_to_string(out.path().join("scene.json")).unwrap();
    assert!(json.contains("mat_0.ply"));
    let ply = fs::read(out.path().join("mat_0.ply")).unwrap();
    let marker = b"end_header\n";
    let offset = ply.windows(marker.len()).position(|w| w == marker).unwrap() + marker.len();
    let header = std::str::from_utf8(&ply[..offset]).unwrap();
    assert!(header.contains("element vertex 6\n"));
    assert!(header.contains("element face 2\n"));
    // Each face writes three vertices with xyz and normal, then a face record.
    let stride = 3 * 6 * size_of::<f32>();
    assert_eq!(ply.len() - offset, 2 * (stride + 1 + 3 * size_of::<i32>()));
    for (i, x) in [1_f32, 5.].into_iter().enumerate() {
        let start = offset + i * stride;
        assert_eq!(ply[start..start + 4], x.to_le_bytes());
    }
}

/// Crops `crop` from `src_png` and bilinearly scales it to `(target_w, target_h)` as an RGB8 PNG.
pub fn make_upscaled_crop_png(
    src_png: &Path,
    crop: CropRegion,
    target_w: u32,
    target_h: u32,
    out_png: &Path,
) -> Result<(), RenderError> {
    let raw = fs::read(src_png)?;
    let img = decode_png(&raw, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|e| RenderError::Png(format!("decode_png {}: {e}", src_png.display())))?;
    let eval = EvalImage::from_image(&img)
        .map_err(|e| RenderError::Png(format!("EvalImage {}: {e}", src_png.display())))?;
    let sx = crop.x.min(eval.width.saturating_sub(1));
    let sy = crop.y.min(eval.height.saturating_sub(1));
    let sw = crop.width.max(1).min(eval.width - sx);
    let sh = crop.height.max(1).min(eval.height - sy);
    let mut sub = Vec::with_capacity((sw as usize) * (sh as usize));
    for y in sy..(sy + sh) {
        let row = (y as usize) * (eval.width as usize);
        sub.extend_from_slice(&eval.rgba[(row + sx as usize)..(row + (sx + sw) as usize)]);
    }
    let cropped = EvalImage {
        width: sw,
        height: sh,
        rgba: sub,
        is_linear: eval.is_linear,
    };
    let scaled = bilinear_resize_eval(&cropped, target_w.max(1), target_h.max(1));
    let rgba8 = scaled.to_srgb_rgba8();
    let out_img = mediaio::image::Image::new(
        scaled.width,
        scaled.height,
        4,
        mediaio::image::SampleFormat::U8,
        mediaio::image::ColorTag::Srgb,
        rgba8,
    )
    .map_err(|e| RenderError::Png(format!("crop Image: {e}")))?;
    let encoded = mediaio::png::encode_png(&out_img)
        .map_err(|e| RenderError::Png(format!("crop encode_png: {e}")))?;
    if let Some(parent) = out_png.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_png, encoded)?;
    Ok(())
}

/// Extracts anatomical silhouette half-widths and sagittal front/back depth profiles from a
/// 4-panel studio turnaround reference PNG (`Panel 0` front, `Panel 1` right side profile).
pub fn extract_reference_silhouette_profile(
    ref_png: &Path,
    out_profile: &Path,
) -> Result<String, RenderError> {
    let raw = fs::read(ref_png)?;
    let img = decode_png(&raw, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|e| RenderError::Png(format!("decode_png {}: {e}", ref_png.display())))?;
    let w = img.width as usize;
    let h = img.height as usize;
    let ch = img.channels as usize;
    if w < 16 || h < 16 || ch < 3 {
        return Err(RenderError::InvalidConfig(format!(
            "reference image too small or invalid: {w}x{h} ch={ch}"
        )));
    }
    let panel_w = (w / 4).max(1);
    let px_rgb = |x: usize, y: usize| -> [f32; 3] {
        let i = (y * w + x) * ch;
        [
            f32::from(img.data[i]),
            f32::from(img.data[i + 1]),
            f32::from(img.data[i + 2]),
        ]
    };
    // Per-row backdrop from far-left border (x = 4..12) where studio backdrop gradient is unoccluded.
    let row_bg = |y: usize| -> [f32; 3] {
        let mut r = 0.0_f32;
        let mut g = 0.0_f32;
        let mut b = 0.0_f32;
        for x in 4..12 {
            let c = px_rgb(x.min(w - 1), y);
            r += c[0];
            g += c[1];
            b += c[2];
        }
        [r / 8.0, g / 8.0, b / 8.0]
    };
    let is_fg = |x: usize, y: usize| -> bool {
        let c = px_rgb(x, y);
        let bg = row_bg(y);
        let dr = (c[0] - bg[0]).abs();
        let dg = (c[1] - bg[1]).abs();
        let db = (c[2] - bg[2]).abs();
        let chroma = (c[0] - c[1]).abs().max((c[1] - c[2]).abs()).max((c[0] - c[2]).abs());
        (dr + dg + db) > 20.0 || chroma > 8.0
    };

    // Detect Panel 0 vertical span in left third of image
    let scan_p0_end = (w / 3).max(panel_w);
    let mut top_y = h;
    let mut bot_y = 0_usize;
    for y in 12..(h.saturating_sub(12)) {
        let mut row_fg = 0_usize;
        for x in 14..scan_p0_end {
            if is_fg(x, y) {
                row_fg += 1;
            }
        }
        if row_fg >= 6 {
            top_y = top_y.min(y);
            bot_y = bot_y.max(y);
        }
    }
    if bot_y <= top_y + 20 {
        return Err(RenderError::InvalidConfig(
            "failed to locate foreground silhouette in Panel 0".into(),
        ));
    }
    let span_px = (bot_y - top_y) as f64;
    let char_height_m = 1.69_f64;
    let m_per_px = char_height_m / span_px;

    // Auto-detect Panel 0 head center cx0 and Panel 1 side-view head center side_cx
    // from upper head band (normalized height 0.89..0.95).
    let mut p0_cxs = Vec::new();
    let mut p1_cxs = Vec::new();
    for y in top_y..=bot_y {
        let hf = (bot_y - y) as f64 / span_px;
        if !(0.89..=0.95).contains(&hf) {
            continue;
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut in_run = false;
        let mut r0 = 0_usize;
        for x in 14..((w * 5) / 8) {
            if is_fg(x, y) {
                if !in_run {
                    r0 = x;
                    in_run = true;
                }
            } else if in_run {
                if x - r0 >= 16 {
                    runs.push((r0, x - 1));
                }
                in_run = false;
            }
        }
        if in_run && ((w * 5) / 8) - r0 >= 16 {
            runs.push((r0, ((w * 5) / 8) - 1));
        }
        if !runs.is_empty() {
            p0_cxs.push(0.5 * (runs[0].0 + runs[0].1) as f64);
        }
        if runs.len() >= 2 {
            p1_cxs.push(0.5 * (runs[1].0 + runs[1].1) as f64);
        }
    }
    let cx0 = if p0_cxs.is_empty() {
        (panel_w / 2) as f64
    } else {
        p0_cxs.iter().sum::<f64>() / p0_cxs.len() as f64
    };
    let side_cx = if p1_cxs.is_empty() {
        (panel_w as f64) * 1.5
    } else {
        p1_cxs.iter().sum::<f64>() / p1_cxs.len() as f64
    };

    let p0_x0 = 14_usize;
    let p0_x1 = ((0.5 * (cx0 + side_cx)).round() as usize).min(w.saturating_sub(1));
    let p1_x0 = p0_x1;
    let p1_x1 = ((side_cx + (side_cx - cx0) * 0.45).round() as usize).min(w.saturating_sub(1));

    // Check facing direction in Panel 1 at nose height (0.915 * H) & bust height (0.715 * H)
    let bust_y = (bot_y as f64 - 0.715 * span_px).round().clamp(0.0, (h - 1) as f64) as usize;
    let max_b_px = (0.20 / m_per_px).round() as usize;
    let b_lo = ((side_cx - max_b_px as f64).round() as usize).max(p1_x0);
    let b_hi = ((side_cx + max_b_px as f64).round() as usize).min(p1_x1);
    let mut b_min = b_hi;
    let mut b_max = b_lo;
    for x in b_lo..=b_hi {
        if is_fg(x, bust_y) {
            b_min = b_min.min(x);
            b_max = b_max.max(x);
        }
    }
    let front_is_right = if (b_max as f64 - side_cx).abs() >= (side_cx - b_min as f64).abs() {
        1.0_f64
    } else {
        -1.0_f64
    };

    let sample_at_height = |h_m: f64| -> (f64, f64, f64) {
        let hf = (h_m / char_height_m).clamp(0.0, 1.0);
        let yc = (bot_y as f64 - hf * span_px).round() as isize;
        // Anatomical search half-window excludes A-pose abducted arms while spanning full torso core
        // (even when specular highlights on a light garment match studio backdrop brightness).
        let torso_window_m = if h_m > 1.43 {
            0.115
        } else if h_m > 1.32 {
            0.175
        } else if h_m > 1.01 && h_m < 1.15 {
            0.155
        } else {
            0.195
        };
        let half_px = (torso_window_m / m_per_px).round() as isize;
        let t_lo = ((cx0.round() as isize - half_px).max(p0_x0 as isize)) as usize;
        let t_hi = ((cx0.round() as isize + half_px).min(p0_x1 as isize)) as usize;

        let mut hws = Vec::new();
        let mut zfs = Vec::new();
        let mut zbs = Vec::new();
        for dy in -2_isize..=2_isize {
            let y = (yc + dy).clamp(top_y as isize, bot_y as isize) as usize;
            let mut tx_min = t_hi;
            let mut tx_max = t_lo;
            for x in t_lo..=t_hi {
                if is_fg(x, y) {
                    tx_min = tx_min.min(x);
                    tx_max = tx_max.max(x);
                }
            }
            if tx_max > tx_min + 12 {
                hws.push(0.5 * ((tx_max - tx_min) as f64) * m_per_px);
            }
            let max_side_px = (0.18 / m_per_px).round() as usize;
            let s_lo = ((side_cx - max_side_px as f64).round() as usize).max(p1_x0);
            let s_hi = ((side_cx + max_side_px as f64).round() as usize).min(p1_x1);
            let mut sx_min = s_hi;
            let mut sx_max = s_lo;
            for x in s_lo..=s_hi {
                if is_fg(x, y) {
                    sx_min = sx_min.min(x);
                    sx_max = sx_max.max(x);
                }
            }
            if sx_max > sx_min + 8 {
                let d_right = (sx_max as f64 - side_cx) * m_per_px;
                let d_left = (side_cx - sx_min as f64) * m_per_px;
                if front_is_right > 0.0 {
                    zfs.push(d_right.clamp(0.03, 0.16));
                    zbs.push(d_left.clamp(0.03, 0.16));
                } else {
                    zfs.push(d_left.clamp(0.03, 0.16));
                    zbs.push(d_right.clamp(0.03, 0.16));
                }
            }
        }
        let mean = |v: &[f64], def: f64| if v.is_empty() { def } else { v.iter().sum::<f64>() / v.len() as f64 };
        (mean(&hws, 0.13), mean(&zfs, 0.09), mean(&zbs, 0.09))
    };

    let (shoulder_hw, _, _) = sample_at_height(1.375);
    let (bust_hw, bust_zf, bust_zb) = sample_at_height(1.205);
    let (underbust_hw, _, _) = sample_at_height(1.135);
    let (waist_hw, waist_zf, waist_zb) = sample_at_height(1.065);
    let (hip_hw, hip_zf, hip_zb) = sample_at_height(0.895);
    let (neck_hw, _, _) = sample_at_height(1.460);
    let (jaw_hw, _, _) = sample_at_height(1.545);
    let (head_hw, head_zf, head_zb) = sample_at_height(1.605);

    let mut out = String::new();
    out.push_str("# BSCHAR01 Reference Silhouette Profile (extracted from turnaround PNG)\n");
    out.push_str(&format!("source_width={w}\nsource_height={h}\nchar_height_m={char_height_m:.4}\n"));
    out.push_str(&format!("shoulder_half_width_m={shoulder_hw:.5}\n"));
    out.push_str(&format!("bust_half_width_m={bust_hw:.5}\n"));
    out.push_str(&format!("bust_front_z_m={bust_zf:.5}\n"));
    out.push_str(&format!("bust_back_z_m={bust_zb:.5}\n"));
    out.push_str(&format!("underbust_half_width_m={underbust_hw:.5}\n"));
    out.push_str(&format!("waist_half_width_m={waist_hw:.5}\n"));
    out.push_str(&format!("waist_front_z_m={waist_zf:.5}\n"));
    out.push_str(&format!("waist_back_z_m={waist_zb:.5}\n"));
    out.push_str(&format!("hip_half_width_m={hip_hw:.5}\n"));
    out.push_str(&format!("hip_front_z_m={hip_zf:.5}\n"));
    out.push_str(&format!("hip_back_z_m={hip_zb:.5}\n"));
    out.push_str(&format!("neck_half_width_m={neck_hw:.5}\n"));
    out.push_str(&format!("jaw_half_width_m={jaw_hw:.5}\n"));
    out.push_str(&format!("head_half_width_m={head_hw:.5}\n"));
    out.push_str(&format!("head_front_z_m={head_zf:.5}\n"));
    out.push_str(&format!("head_back_z_m={head_zb:.5}\n"));

    let station_heights = [
        0.86, 0.90, 0.95, 1.01, 1.065, 1.135, 1.185, 1.235, 1.29, 1.35, 1.39, 1.44, 1.48, 1.54,
        1.57, 1.61, 1.65,
    ];
    for &hm in &station_heights {
        let (hw, zf, zb) = sample_at_height(hm);
        out.push_str(&format!("slice={hm:.4},{hw:.5},{zf:.5},{zb:.5}\n"));
    }

    if let Some(parent) = out_profile.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_profile, &out)?;
    Ok(out)
}
