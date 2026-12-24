//! Convert the project mesh, hero or model shown in Preview into a path tracer scene.
//!
//! Every Preview mesh is a [`ClusterDag`], so its leaf clusters are the source here:
//! they hold each source triangle once, with positions rounded to 1/65535 of the
//! cluster size. Vertex colors become one palette texel per face, which keeps one
//! editable material per object however many colors the mesh has.
//!
//! Optional project material properties and 2D maps (albedo, tangent-space normal,
//! roughness, metallic and clearcoat) can be attached via [`UserMaterial`]. When none
//! are set, the default vertex-color material and UVs stay unchanged.

use std::collections::HashMap;

use adaptive_geom::{ClusterDag, DagScene};
use editor_shell::viewport_state::{InteractiveObjectTransform, OrbitCameraState};
use gpu::rt_types::{
    GpuAddressMode, GpuRtMaterial, GpuRtTriangle, GpuTextureAtlas, GpuTextureDesc,
    GpuTextureFilter, GpuTextureFormat, INVALID_ID, MAT_SKIN, RtScene,
};
use raster::tile::TILE_SIZE;
use scene::character::MaterialSpec as CharacterMaterialSpec;
use texture_author::FlattenedPbrMap;
use texture_author::export::WearMaps;

use crate::dcc_lookdev::LookdevMaterial;
use crate::studio_shell::ImageDocument;
use crate::studio_shell::image_doc::premul_linear_to_straight_linear;

use super::{LiveSceneObject, SceneState, build_live_object, xform_point};

/// Most triangles a project scene may have, counting every instance. Background
/// renders of the Preview mesh stop at the same count.
pub const MAX_USER_TRIANGLES: usize = 500_000;

/// Object ids of project geometry start here, clear of the showcase ids.
pub const USER_OBJECT_ID_BASE: u64 = 100;

/// Maximum width or height accepted for a single user material texture map.
pub const MAX_MATERIAL_MAP_DIM: u32 = 4096;

/// Maximum texel count accepted for a single user material texture map.
pub const MAX_MATERIAL_MAP_PIXELS: u64 = 4_194_304;

const PALETTE_WIDTH: usize = 1024;
const DEFAULT_ROUGHNESS: f32 = 0.7;
const DEFAULT_METALLIC: f32 = 0.0;
const DEFAULT_COAT_WEIGHT: f32 = 0.0;
const DEFAULT_COAT_ROUGHNESS: f32 = 0.05;
const DEFAULT_NORMAL_STRENGTH: f32 = 1.0;

/// Validated 2D linear scalar map (`[0, 1]` values, row-major top-to-bottom).
#[derive(Debug, Clone, PartialEq)]
pub struct ScalarMap {
    pub width: u32,
    pub height: u32,
    pub values: Vec<f32>,
}

impl ScalarMap {
    /// Creates a validated scalar map in `[0, 1]`. Rejects zero/oversized dimensions,
    /// mismatched lengths, and non-finite samples.
    pub fn new(width: u32, height: u32, values: Vec<f32>) -> Result<Self, String> {
        let expected = check_map_dimensions("scalar map", width, height)?;
        if values.len() != expected {
            return Err(format!(
                "Invalid scalar map: expected {expected} samples for {width}x{height}, got {}",
                values.len()
            ));
        }
        let mut clamped = Vec::with_capacity(expected);
        for (idx, v) in values.into_iter().enumerate() {
            if !v.is_finite() {
                return Err(format!(
                    "Invalid scalar map: non-finite value at index {idx}"
                ));
            }
            clamped.push(v.clamp(0.0, 1.0));
        }
        Ok(Self {
            width,
            height,
            values: clamped,
        })
    }

    /// Creates a validated scalar map from normalized 8-bit values (`0..=255 -> 0.0..=1.0`).
    pub fn from_u8(width: u32, height: u32, values: &[u8]) -> Result<Self, String> {
        let expected = check_map_dimensions("scalar map", width, height)?;
        if values.len() != expected {
            return Err(format!(
                "Invalid scalar map: expected {expected} bytes for {width}x{height}, got {}",
                values.len()
            ));
        }
        Ok(Self {
            width,
            height,
            values: values.iter().map(|&b| f32::from(b) / 255.0).collect(),
        })
    }

    fn validate(&self, label: &str) -> Result<(), String> {
        let expected = check_map_dimensions(label, self.width, self.height)?;
        if self.values.len() != expected {
            return Err(format!(
                "Invalid {label}: expected {expected} samples for {}x{}, got {}",
                self.width,
                self.height,
                self.values.len()
            ));
        }
        if self.values.iter().any(|v| !v.is_finite()) {
            return Err(format!("Invalid {label}: contains non-finite values"));
        }
        Ok(())
    }

    fn sample_bilinear(&self, u: f32, v: f32) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        let fu = u.rem_euclid(1.0) * (w as f32) - 0.5;
        let fv = v.rem_euclid(1.0) * (h as f32) - 0.5;
        let x0 = (fu.floor() as isize).rem_euclid(w as isize) as usize;
        let y0 = (fv.floor() as isize).rem_euclid(h as isize) as usize;
        let x1 = (x0 + 1) % w;
        let y1 = (y0 + 1) % h;
        let tx = fu - fu.floor();
        let ty = fv - fv.floor();
        let c00 = self.values[y0 * w + x0];
        let c10 = self.values[y0 * w + x1];
        let c01 = self.values[y1 * w + x0];
        let c11 = self.values[y1 * w + x1];
        let c0 = c00 + (c10 - c00) * tx;
        let c1 = c01 + (c11 - c01) * tx;
        (c0 + (c1 - c0) * ty).clamp(0.0, 1.0)
    }
}

/// Validated 2D tangent-space normal map encoded as linear RGBA8 (`[0, 255] -> [-1, 1]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalMap {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

impl NormalMap {
    /// Creates a validated RGBA8 tangent-space normal map.
    pub fn new(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, String> {
        let expected = check_rgba8_dimensions("normal map", width, height)?;
        if rgba8.len() != expected {
            return Err(format!(
                "Invalid normal map: expected {expected} bytes for {width}x{height}, got {}",
                rgba8.len()
            ));
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    /// Encodes tangent-space normal vectors `[-1, 1]^3` into RGBA8 unorm.
    pub fn from_xyz(width: u32, height: u32, normals: &[[f32; 3]]) -> Result<Self, String> {
        let expected = check_map_dimensions("normal map", width, height)?;
        if normals.len() != expected {
            return Err(format!(
                "Invalid normal map: expected {expected} vectors for {width}x{height}, got {}",
                normals.len()
            ));
        }
        let mut rgba8 = Vec::with_capacity(expected * 4);
        for (idx, &n) in normals.iter().enumerate() {
            if !n.iter().all(|v| v.is_finite()) {
                return Err(format!(
                    "Invalid normal map: non-finite vector at index {idx}"
                ));
            }
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            let u = if len > 1e-6 {
                [n[0] / len, n[1] / len, n[2] / len]
            } else {
                [0.0, 0.0, 1.0]
            };
            rgba8.extend_from_slice(&[
                ((u[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                ((u[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                ((u[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                255,
            ]);
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    fn validate(&self) -> Result<(), String> {
        let expected = check_rgba8_dimensions("normal map", self.width, self.height)?;
        if self.rgba8.len() != expected {
            return Err(format!(
                "Invalid normal map: expected {expected} bytes for {}x{}, got {}",
                self.width,
                self.height,
                self.rgba8.len()
            ));
        }
        Ok(())
    }
}

/// Validated 2D sRGB RGBA8 albedo texture map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbedoMap {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

impl AlbedoMap {
    /// Creates a validated sRGB RGBA8 albedo map.
    pub fn new(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, String> {
        let expected = check_rgba8_dimensions("albedo map", width, height)?;
        if rgba8.len() != expected {
            return Err(format!(
                "Invalid albedo map: expected {expected} bytes for {width}x{height}, got {}",
                rgba8.len()
            ));
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    fn validate(&self) -> Result<(), String> {
        let expected = check_rgba8_dimensions("albedo map", self.width, self.height)?;
        if self.rgba8.len() != expected {
            return Err(format!(
                "Invalid albedo map: expected {expected} bytes for {}x{}, got {}",
                self.width,
                self.height,
                self.rgba8.len()
            ));
        }
        Ok(())
    }
}

/// Material parameters and optional 2D PBR maps passed from the project's material
/// to a path-traced [`UserScene`] object.
///
/// When left at [`UserMaterial::default()`], the scene uses the default W17-C vertex-color
/// palette and metallic/roughness material unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct UserMaterial {
    /// Optional linear RGB base color override. When `None`, the object's vertex color
    /// (palette or averaged face color when using surface UVs) is preserved.
    pub base_color: Option<[f32; 3]>,
    /// Scalar roughness in `[0.02, 1.0]`. Multiplies `roughness_map` when present.
    pub roughness: f32,
    /// Scalar metallic in `[0.0, 1.0]`. Multiplies `metallic_map` when present.
    pub metallic: f32,
    /// Clearcoat weight in `[0.0, 1.0]`. Multiplies `coat_map` when present.
    ///
    /// Current path-tracer shader behavior: uniform non-metallic clearcoat uses the
    /// dual-lobe `MAT_SKIN` BRDF (with `subsurface_weight = 0.0`, where the shader clamps
    /// effective coat roughness to `[0.15, 0.95]`). Spatially varying `coat_map` and
    /// metallic materials stay on `MAT_METALLIC_ROUGHNESS` and modulate per-texel
    /// roughness toward `min(base_roughness, coat_roughness)` (so uncoated texels stay
    /// uncoated, and coat adds no extra gloss where base roughness is already as smooth as
    /// `coat_roughness`).
    pub coat_weight: f32,
    /// Clearcoat roughness in `[0.02, 1.0]`.
    ///
    /// Note: on uniform non-metallic clearcoat (`MAT_SKIN`), the path-tracer shader clamps
    /// the second lobe's effective roughness to `[0.15, 0.95]`. Spatially varying coat
    /// maps and metallic materials modulate roughness down to `0.02`.
    pub coat_roughness: f32,
    /// Tangent-space normal perturbation strength in `[0.0, 4.0]`.
    pub normal_strength: f32,
    /// Optional 2D sRGB albedo map.
    pub albedo_map: Option<AlbedoMap>,
    /// Optional 2D tangent-space normal map.
    pub normal_map: Option<NormalMap>,
    /// Optional 2D linear roughness map.
    pub roughness_map: Option<ScalarMap>,
    /// Optional 2D linear metallic map.
    pub metallic_map: Option<ScalarMap>,
    /// Optional 2D linear clearcoat weight map.
    ///
    /// When spatially varying, stays on `MAT_METALLIC_ROUGHNESS` and modulates per-texel
    /// roughness so texels with zero coat render identically to an uncoated surface.
    pub coat_map: Option<ScalarMap>,
    /// UV repeat scale for 2D material maps.
    pub uv_scale: [f32; 2],
}

impl Default for UserMaterial {
    fn default() -> Self {
        Self {
            base_color: None,
            roughness: DEFAULT_ROUGHNESS,
            metallic: DEFAULT_METALLIC,
            coat_weight: DEFAULT_COAT_WEIGHT,
            coat_roughness: DEFAULT_COAT_ROUGHNESS,
            normal_strength: DEFAULT_NORMAL_STRENGTH,
            albedo_map: None,
            normal_map: None,
            roughness_map: None,
            metallic_map: None,
            coat_map: None,
            uv_scale: [1.0, 1.0],
        }
    }
}

impl UserMaterial {
    /// True when any 2D texture map is attached (requiring surface UVs and tangents).
    #[must_use]
    pub fn has_maps(&self) -> bool {
        self.albedo_map.is_some()
            || self.normal_map.is_some()
            || self.roughness_map.is_some()
            || self.metallic_map.is_some()
            || self.coat_map.is_some()
    }

    /// True when this material carries no overrides over the W17-C default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    #[must_use]
    pub fn with_base_color(mut self, base_color: [f32; 3]) -> Self {
        self.base_color = Some(base_color);
        self
    }

    #[must_use]
    pub fn with_roughness(mut self, roughness: f32) -> Self {
        self.roughness = roughness;
        self
    }

    #[must_use]
    pub fn with_metallic(mut self, metallic: f32) -> Self {
        self.metallic = metallic;
        self
    }

    #[must_use]
    pub fn with_coat(mut self, coat_weight: f32, coat_roughness: f32) -> Self {
        self.coat_weight = coat_weight;
        self.coat_roughness = coat_roughness;
        self
    }

    #[must_use]
    pub fn with_albedo_map(mut self, map: AlbedoMap) -> Self {
        self.albedo_map = Some(map);
        self
    }

    #[must_use]
    pub fn with_normal_map(mut self, map: NormalMap, strength: f32) -> Self {
        self.normal_map = Some(map);
        self.normal_strength = strength;
        self
    }

    #[must_use]
    pub fn with_roughness_map(mut self, map: ScalarMap) -> Self {
        self.roughness_map = Some(map);
        self.roughness = 1.0;
        self
    }

    #[must_use]
    pub fn with_metallic_map(mut self, map: ScalarMap) -> Self {
        self.metallic_map = Some(map);
        self.metallic = 1.0;
        self
    }

    #[must_use]
    pub fn with_coat_map(mut self, map: ScalarMap, coat_roughness: f32) -> Self {
        self.coat_map = Some(map);
        self.coat_weight = 1.0;
        self.coat_roughness = coat_roughness;
        self
    }

    #[must_use]
    pub fn with_uv_scale(mut self, uv_scale: [f32; 2]) -> Self {
        self.uv_scale = uv_scale;
        self
    }

    /// Validates all scalar parameters and attached texture maps.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(bc) = self.base_color
            && !bc.iter().all(|v| v.is_finite())
        {
            return Err("Invalid material: base_color contains non-finite values".into());
        }
        for (name, val) in [
            ("roughness", self.roughness),
            ("metallic", self.metallic),
            ("coat_weight", self.coat_weight),
            ("coat_roughness", self.coat_roughness),
            ("normal_strength", self.normal_strength),
            ("uv_scale.x", self.uv_scale[0]),
            ("uv_scale.y", self.uv_scale[1]),
        ] {
            if !val.is_finite() {
                return Err(format!("Invalid material: {name} is non-finite"));
            }
        }
        if let Some(map) = &self.albedo_map {
            map.validate()?;
        }
        if let Some(map) = &self.normal_map {
            map.validate()?;
        }
        if let Some(map) = &self.roughness_map {
            map.validate("roughness map")?;
        }
        if let Some(map) = &self.metallic_map {
            map.validate("metallic map")?;
        }
        if let Some(map) = &self.coat_map {
            map.validate("coat map")?;
        }
        Ok(())
    }

    /// Adapts a decoded `texture-author` wear bundle (`albedo`, packed `ORM`, `normal`).
    pub fn from_wear_maps(maps: &WearMaps) -> Result<Self, String> {
        let w = maps.width;
        let h = maps.height;
        let expected_px = check_map_dimensions("wear bundle", w, h)?;
        let expected_bytes = expected_px
            .checked_mul(4)
            .ok_or_else(|| "wear bundle byte length overflow".to_string())?;
        if maps.orm.len() != expected_bytes {
            return Err(format!(
                "Invalid wear ORM map: expected {expected_bytes} bytes for {w}x{h}, got {}",
                maps.orm.len()
            ));
        }
        let albedo = AlbedoMap::new(w, h, maps.albedo.clone())?;
        let normal = NormalMap::new(w, h, maps.normal.clone())?;
        let mut roughness = Vec::with_capacity(expected_px);
        let mut metallic = Vec::with_capacity(expected_px);
        for px in maps.orm.as_chunks::<4>().0 {
            roughness.push(f32::from(px[1]) / 255.0);
            metallic.push(f32::from(px[2]) / 255.0);
        }
        Ok(Self {
            base_color: Some([1.0, 1.0, 1.0]),
            roughness: 1.0,
            metallic: 1.0,
            albedo_map: Some(albedo),
            normal_map: Some(normal),
            roughness_map: Some(ScalarMap::new(w, h, roughness)?),
            metallic_map: Some(ScalarMap::new(w, h, metallic)?),
            ..Self::default()
        })
    }

    /// Adapts a flattened `texture-author` PBR stack with an optional RGBA8 normal map.
    pub fn from_flattened_pbr(
        flat: &FlattenedPbrMap,
        normal_rgba8: Option<(u32, u32, &[u8])>,
    ) -> Result<Self, String> {
        let w = u32::try_from(flat.width).map_err(|_| "PBR map width exceeds u32".to_string())?;
        let h = u32::try_from(flat.height).map_err(|_| "PBR map height exceeds u32".to_string())?;
        let expected = check_map_dimensions("PBR map", w, h)?;
        if flat.albedo.len() != expected {
            return Err(format!(
                "Invalid PBR albedo buffer: expected {expected} pixels, got {}",
                flat.albedo.len()
            ));
        }
        let mut albedo_rgba = Vec::with_capacity(expected * 4);
        for rgb in &flat.albedo {
            albedo_rgba.extend_from_slice(&[
                linear_to_srgb_u8_clamped(rgb[0]),
                linear_to_srgb_u8_clamped(rgb[1]),
                linear_to_srgb_u8_clamped(rgb[2]),
                255,
            ]);
        }
        let normal_map = match normal_rgba8 {
            Some((nw, nh, bytes)) => Some(NormalMap::new(nw, nh, bytes.to_vec())?),
            None => None,
        };
        Ok(Self {
            base_color: Some([1.0, 1.0, 1.0]),
            roughness: 1.0,
            metallic: 1.0,
            albedo_map: Some(AlbedoMap::new(w, h, albedo_rgba)?),
            normal_map,
            roughness_map: Some(ScalarMap::new(w, h, flat.roughness.clone())?),
            metallic_map: Some(ScalarMap::new(w, h, flat.metallic.clone())?),
            ..Self::default()
        })
    }

    /// Adapts a DCC lookdev material (`base_color`, `roughness`, `metallic`, `coat`).
    pub fn from_lookdev_material(mat: &LookdevMaterial) -> Result<Self, String> {
        let out = Self {
            base_color: Some(mat.base_color_linear),
            roughness: mat.roughness,
            metallic: mat.metallic,
            coat_weight: mat.coat_weight,
            coat_roughness: mat.coat_roughness,
            ..Self::default()
        };
        out.validate()?;
        Ok(out)
    }

    /// Adapts a `scene::character::MaterialSpec` (`base_color`, `roughness`, `metallic`, `coat`).
    pub fn from_material_spec(spec: &CharacterMaterialSpec) -> Result<Self, String> {
        let out = Self {
            base_color: Some(spec.base_color_linear),
            roughness: spec.roughness,
            metallic: spec.metallic,
            coat_weight: spec.coat_weight,
            coat_roughness: spec.coat_roughness,
            ..Self::default()
        };
        out.validate()?;
        Ok(out)
    }

    /// Extracts normal, roughness, metallic, and coat maps (or weighted layer defaults)
    /// from a live Image & PBR Studio [`ImageDocument`].
    ///
    /// Visible layers named `Normal`, `Roughness`, `Metallic`, or `Coat` / `Clearcoat`
    /// populate their respective 2D maps. Non-channel layers supply the weighted default
    /// roughness and metallic values.
    pub fn from_image_document(doc: &ImageDocument) -> Result<Self, String> {
        let width = doc.width();
        let height = doc.height();
        let expected = check_map_dimensions("image document material", width, height)?;

        let mut r_sum = 0.0_f32;
        let mut m_sum = 0.0_f32;
        let mut w_sum = 0.0_f32;

        let mut normal_rgba: Option<Vec<u8>> = None;
        let mut rough_vals: Option<Vec<f32>> = None;
        let mut metal_vals: Option<Vec<f32>> = None;
        let mut coat_vals: Option<Vec<f32>> = None;

        for layer in doc.layers() {
            if !layer.visible || layer.opacity <= 0.0 {
                continue;
            }
            match classify_doc_layer(&layer.name) {
                DocLayerKind::Material => {
                    r_sum += layer.default_roughness * layer.opacity;
                    m_sum += layer.default_metallic * layer.opacity;
                    w_sum += layer.opacity;
                }
                DocLayerKind::Normal => {
                    let pixels = extract_data_layer_pixels(layer, width as usize, height as usize);
                    if pixels.iter().any(|p| p[3] > 0.0) {
                        let dst = normal_rgba.get_or_insert_with(|| {
                            let mut flat = Vec::with_capacity(expected * 4);
                            for _ in 0..expected {
                                flat.extend_from_slice(&[128, 128, 255, 255]);
                            }
                            flat
                        });
                        for (idx, px) in pixels.iter().enumerate() {
                            let w = (px[3] * layer.opacity).clamp(0.0, 1.0);
                            if w <= 0.0 {
                                continue;
                            }
                            let base = idx * 4;
                            for c in 0..3 {
                                let prev = f32::from(dst[base + c]) / 255.0;
                                let blended = prev + (px[c] - prev) * w;
                                dst[base + c] = (blended.clamp(0.0, 1.0) * 255.0).round() as u8;
                            }
                        }
                    }
                }
                DocLayerKind::Roughness => {
                    let pixels = extract_data_layer_pixels(layer, width as usize, height as usize);
                    if pixels.iter().any(|p| p[3] > 0.0) {
                        let base_r = if w_sum > 0.0 { r_sum / w_sum } else { 0.55 };
                        let dst = rough_vals.get_or_insert_with(|| vec![base_r; expected]);
                        blend_scalar_layer(dst, &pixels, layer.opacity);
                    }
                }
                DocLayerKind::Metallic => {
                    let pixels = extract_data_layer_pixels(layer, width as usize, height as usize);
                    if pixels.iter().any(|p| p[3] > 0.0) {
                        let base_m = if w_sum > 0.0 { m_sum / w_sum } else { 0.0 };
                        let dst = metal_vals.get_or_insert_with(|| vec![base_m; expected]);
                        blend_scalar_layer(dst, &pixels, layer.opacity);
                    }
                }
                DocLayerKind::Coat => {
                    let pixels = extract_data_layer_pixels(layer, width as usize, height as usize);
                    if pixels.iter().any(|p| p[3] > 0.0) {
                        let dst = coat_vals.get_or_insert_with(|| vec![0.0; expected]);
                        blend_scalar_layer(dst, &pixels, layer.opacity);
                    }
                }
            }
        }

        let avg_rough = if w_sum > 0.0 {
            (r_sum / w_sum).clamp(0.02, 1.0)
        } else {
            DEFAULT_ROUGHNESS
        };
        let avg_metal = if w_sum > 0.0 {
            (m_sum / w_sum).clamp(0.0, 1.0)
        } else {
            DEFAULT_METALLIC
        };

        let mut mat = Self {
            roughness: if rough_vals.is_some() { 1.0 } else { avg_rough },
            metallic: if metal_vals.is_some() { 1.0 } else { avg_metal },
            coat_weight: if coat_vals.is_some() { 1.0 } else { 0.0 },
            ..Self::default()
        };
        if let Some(rgba) = normal_rgba {
            mat.normal_map = Some(NormalMap::new(width, height, rgba)?);
        }
        if let Some(vals) = rough_vals {
            mat.roughness_map = Some(ScalarMap::new(width, height, vals)?);
        }
        if let Some(vals) = metal_vals {
            mat.metallic_map = Some(ScalarMap::new(width, height, vals)?);
        }
        if let Some(vals) = coat_vals {
            mat.coat_map = Some(ScalarMap::new(width, height, vals)?);
        }
        Ok(mat)
    }
}

/// Pick IDs follow the source ordering, even when an empty mesh is
/// omitted from the uploaded objects. Keep the generated ID for validation.
#[derive(Debug, Clone, Copy)]
pub(super) struct SourceInstance {
    pub(super) identity: (u64, usize),
    pub(super) pick_id: u64,
}

/// Project geometry ready for the live path tracer.
#[derive(Debug, Clone)]
pub struct UserScene {
    pub label: String,
    pub objects: Vec<LiveSceneObject>,
    pub triangle_count: usize,
    /// World-space bounds of every object.
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub(super) palette: Vec<[f32; 4]>,
    pub(super) palette_uvs: Vec<Vec<[f32; 2]>>,
    pub(super) object_tints: Vec<[f32; 3]>,
    pub(super) object_avg_colors: Vec<[f32; 3]>,
    /// Empty for a single DAG. Viewport IDs are positional, so also retain the
    /// source instance and mesh IDs to recognize a replacement in the same slot.
    pub(super) source_instances: Vec<SourceInstance>,
    /// None leaves the live material unspecified. Some(default) explicitly
    /// restores the palette. Any other material supplies a new override.
    pub(super) object_materials: Vec<Option<UserMaterial>>,
}

/// Persisted user-scene material/palette state kept by `LiveViewportEngine` so material
/// maps can be applied or cleared live without reconverting the `ClusterDag`.
pub(super) struct UserMaterialState {
    pub palette: Vec<[f32; 4]>,
    pub palette_uvs: Vec<Vec<[f32; 2]>>,
    pub object_tints: Vec<[f32; 3]>,
    pub object_avg_colors: Vec<[f32; 3]>,
    pub object_materials: Vec<Option<UserMaterial>>,
    pub surface_uv_active: Vec<bool>,
}

/// One face with its average vertex color and its palette index.
struct Face {
    p: [[f32; 3]; 3],
    n: [[f32; 3]; 3],
    color: [f32; 3],
    texel: usize,
}

#[derive(Default)]
struct Palette {
    texels: Vec<[f32; 4]>,
    index: HashMap<[u32; 3], usize>,
}

impl Palette {
    fn texel(&mut self, color: [f32; 3]) -> usize {
        *self
            .index
            .entry(color.map(f32::to_bits))
            .or_insert_with(|| {
                self.texels.push([color[0], color[1], color[2], 1.0]);
                self.texels.len() - 1
            })
    }
}

impl UserScene {
    /// Converts one mesh. Fails before allocating when it has more than `max_triangles`.
    pub fn from_dag(label: &str, dag: &ClusterDag, max_triangles: usize) -> Result<Self, String> {
        check_size(leaf_triangles(dag), max_triangles)?;
        let mut palette = Palette::default();
        let mut faces = leaf_faces(dag, &mut palette)?;
        // The gizmo sits at the object's origin and rotates about it, so put that at the
        // mesh center instead of wherever the file's origin is.
        let mut transform = object_transform(0, label);
        transform.translation = recenter(&mut faces);
        Self::assemble(label, vec![(transform, [1.0; 3], 0)], &[faces], palette)
    }

    /// Converts an instanced scene, one selectable object per instance.
    pub fn from_instances(
        label: &str,
        scene: &DagScene,
        max_triangles: usize,
    ) -> Result<Self, String> {
        let mut total = 0usize;
        for inst in &scene.instances {
            let slot = scene
                .meshes
                .get(inst.mesh_id)
                .ok_or_else(|| format!("Cannot path trace: no mesh {}", inst.mesh_id))?;
            total = total.saturating_add(leaf_triangles(&slot.dag));
        }
        check_size(total, max_triangles)?;

        let mut palette = Palette::default();
        let meshes = scene
            .meshes
            .iter()
            .enumerate()
            .map(|(id, slot)| {
                // A mesh without instances is not visible and was not counted above.
                if scene.instances.iter().any(|inst| inst.mesh_id == id) {
                    leaf_faces(&slot.dag, &mut palette)
                } else {
                    Ok(Vec::new())
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (placed, source_instances) = scene
            .instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !meshes[inst.mesh_id].is_empty())
            .map(|(i, inst)| {
                let m = &inst.model_matrix;
                let mut transform = object_transform(i, &scene.meshes[inst.mesh_id].name);
                transform.translation = [m[3][0], m[3][1], m[3][2]];
                transform.rotation_euler[1] = m[2][0].atan2(m[0][0]);
                transform.scale = [inst.uniform_scale; 3];
                let source = SourceInstance {
                    identity: (inst.id, inst.mesh_id),
                    pick_id: transform.object_id,
                };
                ((transform, inst.color_tint, inst.mesh_id), source)
            })
            .unzip();
        let mut scene = Self::assemble(label, placed, &meshes, palette)?;
        scene.source_instances = source_instances;
        Ok(scene)
    }

    /// Applies one [`UserMaterial`] to every object in the scene.
    pub fn with_material(mut self, material: UserMaterial) -> Result<Self, String> {
        material.validate()?;
        self.object_materials.fill(Some(material));
        Ok(self)
    }

    /// Sets or clears the [`UserMaterial`] for one object by index. Both `None`
    /// and the default material request a reset even when keeping viewport edits.
    pub fn set_object_material(
        &mut self,
        index: usize,
        material: Option<UserMaterial>,
    ) -> Result<(), String> {
        if index >= self.object_materials.len() {
            return Err(format!(
                "Invalid user scene object index {index} (scene has {} objects)",
                self.object_materials.len()
            ));
        }
        let material = material.unwrap_or_default();
        material.validate()?;
        self.object_materials[index] = Some(material);
        Ok(())
    }

    /// Returns the attached [`UserMaterial`] for object `index`, if any.
    #[must_use]
    pub fn object_material(&self, index: usize) -> Option<&UserMaterial> {
        self.object_materials
            .get(index)?
            .as_ref()
            .filter(|mat| !mat.is_default())
    }

    fn assemble(
        label: &str,
        placed: Vec<(InteractiveObjectTransform, [f32; 3], usize)>,
        meshes: &[Vec<Face>],
        palette: Palette,
    ) -> Result<Self, String> {
        let (width, height) = palette_size(palette.texels.len());
        let count = placed.len();
        let mut scene = Self {
            label: label.to_string(),
            objects: Vec::with_capacity(count),
            triangle_count: 0,
            bounds_min: [f32::INFINITY; 3],
            bounds_max: [f32::NEG_INFINITY; 3],
            palette: palette.texels,
            palette_uvs: Vec::with_capacity(count),
            object_tints: Vec::with_capacity(count),
            object_avg_colors: Vec::with_capacity(count),
            source_instances: Vec::new(),
            object_materials: vec![None; count],
        };
        for (index, (mut transform, tint, mesh)) in placed.into_iter().enumerate() {
            let material_id = index as u32;
            transform.material_id = material_id;
            let mut local = RtScene::new();
            let mut face_uvs = Vec::with_capacity(meshes[mesh].len());
            let mut color_sum = [0.0_f64; 3];
            for face in &meshes[mesh] {
                let uv = [
                    ((face.texel % width) as f32 + 0.5) / width as f32,
                    ((face.texel / width) as f32 + 0.5) / height as f32,
                ];
                face_uvs.push(uv);
                for k in 0..3 {
                    color_sum[k] += f64::from(face.color[k]);
                }
                let ([a, b, c], [na, nb, nc]) = (face.p, face.n);
                local.add_triangle_with_uvs(a, b, c, na, nb, nc, uv, uv, uv, material_id);
            }
            let face_count = meshes[mesh].len().max(1) as f64;
            let avg_color = std::array::from_fn(|k| {
                ((color_sum[k] / face_count) as f32 * tint[k]).clamp(0.0, 1.0)
            });
            let matrix = transform.to_row_major_3x4();
            for tri in &local.triangles {
                for p in triangle_corners(tri) {
                    let p = xform_point(matrix, p);
                    if !p.iter().all(|v| v.is_finite()) {
                        return Err("Cannot path trace: the mesh has invalid positions".into());
                    }
                    for (k, &v) in p.iter().enumerate() {
                        scene.bounds_min[k] = scene.bounds_min[k].min(v);
                        scene.bounds_max[k] = scene.bounds_max[k].max(v);
                    }
                }
            }
            scene.triangle_count += local.triangles.len();
            let mut object = build_live_object(
                transform.object_id,
                &transform.name,
                index as u32,
                material_id,
                transform.translation,
                local.triangles,
            );
            object.transform = transform;
            scene.objects.push(object);
            scene.palette_uvs.push(face_uvs);
            scene.object_tints.push(tint);
            scene.object_avg_colors.push(avg_color);
        }
        Ok(scene)
    }

    /// Center and radius of the world bounds.
    #[must_use]
    pub fn focus(&self) -> ([f32; 3], f32) {
        let (min, max) = (self.bounds_min, self.bounds_max);
        let center = std::array::from_fn(|k| min[k] * 0.5 + max[k] * 0.5);
        let half: [f32; 3] = std::array::from_fn(|k| max[k] * 0.5 - min[k] * 0.5);
        let radius = half.iter().fold(0.0_f32, |r, h| r.hypot(*h));
        (center, radius.max(0.05))
    }

    /// Builds the engine's scene and retained material state. World triangles are added
    /// when the scene is uploaded.
    pub(super) fn into_state(mut self) -> Result<(SceneState, UserMaterialState), String> {
        let mut mat_state = UserMaterialState {
            palette: self.palette,
            palette_uvs: self.palette_uvs,
            object_tints: self.object_tints,
            object_avg_colors: self.object_avg_colors,
            object_materials: self
                .object_materials
                .into_iter()
                .map(|slot| slot.filter(|mat| !mat.is_default()))
                .collect(),
            surface_uv_active: vec![false; self.objects.len()],
        };
        let (atlas, palette_id, materials, _) =
            build_user_atlas_and_materials(&mut self.objects, &mut mat_state)?;

        let mut rt_scene = RtScene::new();
        rt_scene.texture_atlas = atlas;
        for material in materials {
            rt_scene.add_material(material);
        }

        let scene_state = SceneState {
            base_emissions: rt_scene.materials.iter().map(|m| m.emission).collect(),
            material_names: self
                .objects
                .iter()
                .map(|o| format!("{} surface", o.transform.name))
                .collect(),
            rt_scene,
            scene_objects: self.objects,
            albedo_tex_id: palette_id,
        };
        Ok((scene_state, mat_state))
    }
}

/// Rebuilds the user scene's texture atlas, materials, and object UVs/tangents from
/// `mat_state`. Returns `(atlas, palette_tex_id, materials, geometry_uvs_changed)`.
pub(super) fn build_user_atlas_and_materials(
    objects: &mut [LiveSceneObject],
    mat_state: &mut UserMaterialState,
) -> Result<(GpuTextureAtlas, u32, Vec<GpuRtMaterial>, bool), String> {
    let mut atlas = GpuTextureAtlas::new();
    let (width, height) = palette_size(mat_state.palette.len());
    let mut texels = mat_state.palette.clone();
    texels.resize(width * height, [0.0, 0.0, 0.0, 1.0]);
    let palette_id = atlas
        .add_rgba32f(
            GpuTextureDesc {
                width: width as u32,
                height: height as u32,
                format: GpuTextureFormat::Rgba32Float,
                filter: GpuTextureFilter::Nearest,
                address_u: GpuAddressMode::Clamp,
                address_v: GpuAddressMode::Clamp,
                generate_mipmaps: false,
            },
            &texels,
        )
        .map_err(|e| format!("project color palette failed: {e}"))?;

    let mut materials = Vec::with_capacity(objects.len());
    let mut uvs_changed = false;

    for (index, obj) in objects.iter_mut().enumerate() {
        let tint = mat_state
            .object_tints
            .get(index)
            .copied()
            .unwrap_or([1.0; 3]);
        let avg_color = mat_state
            .object_avg_colors
            .get(index)
            .copied()
            .unwrap_or(tint);
        let user_mat = mat_state
            .object_materials
            .get(index)
            .and_then(Option::as_ref);
        let want_surface_uvs = user_mat.is_some_and(UserMaterial::has_maps);

        let currently_surface = mat_state
            .surface_uv_active
            .get(index)
            .copied()
            .unwrap_or(false);
        if want_surface_uvs != currently_surface {
            if want_surface_uvs {
                apply_box_projected_uvs(obj);
            } else if let Some(puvs) = mat_state.palette_uvs.get(index) {
                restore_palette_uvs(obj, puvs);
            }
            if let Some(flag) = mat_state.surface_uv_active.get_mut(index) {
                *flag = want_surface_uvs;
            }
            uvs_changed = true;
        }

        let gpu_mat = match user_mat {
            None => GpuRtMaterial::metallic_roughness(tint, DEFAULT_METALLIC, DEFAULT_ROUGHNESS)
                .with_albedo_tex(palette_id),
            Some(um) => compile_user_material(um, tint, avg_color, palette_id, &mut atlas)?,
        };
        materials.push(gpu_mat);
    }

    Ok((atlas, palette_id, materials, uvs_changed))
}

fn compile_user_material(
    um: &UserMaterial,
    tint: [f32; 3],
    avg_color: [f32; 3],
    palette_id: u32,
    atlas: &mut GpuTextureAtlas,
) -> Result<GpuRtMaterial, String> {
    um.validate()?;

    let base_rough = um.roughness.clamp(0.02, 1.0);
    let metallic_scalar = um.metallic.clamp(0.0, 1.0);
    let coat_scalar = um.coat_weight.clamp(0.0, 1.0);
    let coat_roughness = um.coat_roughness.clamp(0.02, 1.0);
    let normal_strength = um.normal_strength.clamp(0.0, 4.0);
    let uv_scale = [um.uv_scale[0].max(1e-4), um.uv_scale[1].max(1e-4)];

    let (coat_mean, coat_max, coat_varies) = match &um.coat_map {
        Some(cm) => {
            let mut sum = 0.0_f64;
            let mut min_v = 1.0_f32;
            let mut max_v = 0.0_f32;
            for &v in &cm.values {
                let c = (v * coat_scalar).clamp(0.0, 1.0);
                sum += f64::from(c);
                min_v = min_v.min(c);
                max_v = max_v.max(c);
            }
            let mean = (sum / cm.values.len().max(1) as f64) as f32;
            (mean, max_v, (max_v - min_v) > 1e-3)
        }
        None => (coat_scalar, coat_scalar, false),
    };
    let has_coat = coat_max > 1e-4;
    let has_metallic = metallic_scalar > 1e-4
        && um
            .metallic_map
            .as_ref()
            .is_none_or(|mm| mm.values.iter().any(|&v| v > 1e-4));

    let (base_color, albedo_tex) = if let Some(albedo) = &um.albedo_map {
        let tex_id = atlas
            .add_rgba8(
                GpuTextureDesc {
                    width: albedo.width,
                    height: albedo.height,
                    format: GpuTextureFormat::Rgba8Srgb,
                    filter: GpuTextureFilter::Trilinear,
                    address_u: GpuAddressMode::Repeat,
                    address_v: GpuAddressMode::Repeat,
                    generate_mipmaps: true,
                },
                &albedo.rgba8,
            )
            .map_err(|e| format!("upload material albedo map failed: {e}"))?;
        let bc = um.base_color.unwrap_or(tint).map(|c| c.clamp(0.0, 1.0));
        (bc, tex_id)
    } else if um.has_maps() {
        let bc = um
            .base_color
            .unwrap_or(avg_color)
            .map(|c| c.clamp(0.0, 1.0));
        (bc, INVALID_ID)
    } else if let Some(bc) = um.base_color {
        (bc.map(|c| c.clamp(0.0, 1.0)), INVALID_ID)
    } else {
        (tint, palette_id)
    };

    let mut mat = GpuRtMaterial::metallic_roughness(base_color, metallic_scalar, base_rough);
    mat.albedo_tex = albedo_tex;
    mat.uv_scale = uv_scale;

    if let Some(normal) = &um.normal_map {
        let normal_id = atlas
            .add_rgba8(
                GpuTextureDesc {
                    width: normal.width,
                    height: normal.height,
                    format: GpuTextureFormat::Rgba8Unorm,
                    filter: GpuTextureFilter::Bilinear,
                    address_u: GpuAddressMode::Repeat,
                    address_v: GpuAddressMode::Repeat,
                    generate_mipmaps: false,
                },
                &normal.rgba8,
            )
            .map_err(|e| format!("upload material normal map failed: {e}"))?;
        mat = mat.with_normal_tex(normal_id, normal_strength);
    }

    let use_skin_dual_lobe = has_coat && !has_metallic && !coat_varies;

    if !use_skin_dual_lobe
        && has_coat
        && let Some(coat_map) = &um.coat_map
    {
        let (out_w, out_h) = match &um.roughness_map {
            Some(rm) => (coat_map.width.max(rm.width), coat_map.height.max(rm.height)),
            None => (coat_map.width, coat_map.height),
        };
        let mut combined = Vec::with_capacity((out_w as usize) * (out_h as usize));
        for y in 0..out_h {
            let v = (y as f32 + 0.5) / out_h as f32;
            for x in 0..out_w {
                let u = (x as f32 + 0.5) / out_w as f32;
                let r_sample = match &um.roughness_map {
                    Some(rm) => (rm.sample_bilinear(u, v) * base_rough).clamp(0.02, 1.0),
                    None => base_rough,
                };
                let c_sample = (coat_map.sample_bilinear(u, v) * coat_scalar).clamp(0.0, 1.0);
                let r_eff = (r_sample + (r_sample.min(coat_roughness) - r_sample) * c_sample)
                    .clamp(0.02, 1.0);
                combined.push([r_eff, r_eff, r_eff, 1.0]);
            }
        }
        let rough_id = upload_linear_rgba32f(atlas, out_w, out_h, &combined, "roughness/coat")?;
        mat.roughness = 1.0;
        mat.roughness_tex = rough_id;
    } else if let Some(rm) = &um.roughness_map {
        let mut texels = Vec::with_capacity(rm.values.len());
        let fold_coat = has_coat && !use_skin_dual_lobe;
        for &v in &rm.values {
            let mut r = if fold_coat {
                (v * base_rough).clamp(0.02, 1.0)
            } else {
                v.clamp(0.0, 1.0)
            };
            if fold_coat {
                r = (r + (r.min(coat_roughness) - r) * coat_scalar).clamp(0.02, 1.0);
            }
            texels.push([r, r, r, 1.0]);
        }
        let rough_id = upload_linear_rgba32f(atlas, rm.width, rm.height, &texels, "roughness")?;
        mat.roughness = if fold_coat { 1.0 } else { base_rough };
        mat.roughness_tex = rough_id;
    } else if has_coat && !use_skin_dual_lobe {
        mat.roughness = (base_rough + (base_rough.min(coat_roughness) - base_rough) * coat_scalar)
            .clamp(0.02, 1.0);
    }

    if let Some(mm) = &um.metallic_map {
        let texels: Vec<[f32; 4]> = mm
            .values
            .iter()
            .map(|&v| {
                let m = v.clamp(0.0, 1.0);
                [m, m, m, 1.0]
            })
            .collect();
        let metal_id = upload_linear_rgba32f(atlas, mm.width, mm.height, &texels, "metallic")?;
        mat.metallic = metallic_scalar;
        mat.metallic_tex = metal_id;
    }

    mat.coat_weight = coat_mean.clamp(0.0, 1.0);
    mat.coat_roughness = coat_roughness;
    if use_skin_dual_lobe {
        // Uniform clearcoat on a non-metallic material uses the dual-lobe `MAT_SKIN` BRDF
        // with `subsurface_weight = 0.0` (preserving `normal_tex`, `roughness_tex`, and
        // `albedo_tex`). Spatially varying `coat_map` stays on `MAT_METALLIC_ROUGHNESS`
        // with per-texel roughness modulation above so zero-coat texels stay uncoated.
        mat.material_type = MAT_SKIN;
        mat.subsurface_weight = 0.0;
        mat.specular_lobe_mix = coat_mean.clamp(0.15, 0.90);
    }

    Ok(mat)
}

fn upload_linear_rgba32f(
    atlas: &mut GpuTextureAtlas,
    width: u32,
    height: u32,
    texels: &[[f32; 4]],
    label: &str,
) -> Result<u32, String> {
    atlas
        .add_rgba32f(
            GpuTextureDesc {
                width,
                height,
                format: GpuTextureFormat::Rgba32Float,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: false,
            },
            texels,
        )
        .map_err(|e| format!("upload material {label} map failed: {e}"))
}

/// Assigns deterministic box-projected `[0, 1]^2` surface UVs and computes valid tangent
/// vectors from each triangle's local positions and face normal.
fn apply_box_projected_uvs(obj: &mut LiveSceneObject) {
    let bmin = obj.local_bounds_min;
    let bmax = obj.local_bounds_max;
    let span = std::array::from_fn::<f32, 3, _>(|k| (bmax[k] - bmin[k]).max(1e-5));
    let mut rebuilt = RtScene::new();
    for tri in &obj.local_tris {
        let [p0, p1, p2] = triangle_corners(tri);
        let fn_raw = [
            tri.e1[1] * tri.e2[2] - tri.e1[2] * tri.e2[1],
            tri.e1[2] * tri.e2[0] - tri.e1[0] * tri.e2[2],
            tri.e1[0] * tri.e2[1] - tri.e1[1] * tri.e2[0],
        ];
        let ax = fn_raw[0].abs();
        let ay = fn_raw[1].abs();
        let az = fn_raw[2].abs();
        let project = |p: [f32; 3]| -> [f32; 2] {
            if az >= ax && az >= ay {
                [(p[0] - bmin[0]) / span[0], (p[1] - bmin[1]) / span[1]]
            } else if ay >= ax {
                [(p[0] - bmin[0]) / span[0], (p[2] - bmin[2]) / span[2]]
            } else {
                [(p[2] - bmin[2]) / span[2], (p[1] - bmin[1]) / span[1]]
            }
        };
        rebuilt.add_triangle_with_uvs(
            p0,
            p1,
            p2,
            tri.n0,
            tri.n1,
            tri.n2,
            project(p0),
            project(p1),
            project(p2),
            tri.material_id,
        );
    }
    obj.local_tris = rebuilt.triangles;
}

/// Restores the original W17-C per-face palette UVs on `obj`.
fn restore_palette_uvs(obj: &mut LiveSceneObject, palette_uvs: &[[f32; 2]]) {
    let mut rebuilt = RtScene::new();
    for (tri, &uv) in obj.local_tris.iter().zip(palette_uvs.iter()) {
        let [p0, p1, p2] = triangle_corners(tri);
        rebuilt.add_triangle_with_uvs(
            p0,
            p1,
            p2,
            tri.n0,
            tri.n1,
            tri.n2,
            uv,
            uv,
            uv,
            tri.material_id,
        );
    }
    obj.local_tris = rebuilt.triangles;
}

/// Points `camera` at the scene from the current angle, with the whole scene in view.
pub(crate) fn frame_camera(camera: &mut OrbitCameraState, (center, radius): ([f32; 3], f32)) {
    camera.target = center;
    camera.target_goal = center;
    camera.distance = radius * 2.8;
    camera.distance_goal = camera.distance;
    camera.focus_distance = camera.distance;
}

/// Reset View restores the showcase position. Frames the project scene again if that
/// happened, whatever the angle, and returns whether the camera moved.
pub(crate) fn reframe_after_reset(camera: &mut OrbitCameraState, focus: ([f32; 3], f32)) -> bool {
    let reset = OrbitCameraState::default();
    if camera.target != reset.target || camera.distance != reset.distance {
        return false;
    }
    frame_camera(camera, focus);
    camera.target != reset.target || camera.distance != reset.distance
}

pub(super) fn triangle_corners(tri: &GpuRtTriangle) -> [[f32; 3]; 3] {
    [
        tri.p0,
        super::add3(tri.p0, tri.e1),
        super::add3(tri.p0, tri.e2),
    ]
}

fn check_map_dimensions(label: &str, width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("Invalid {label} dimensions: {width}x{height}"));
    }
    if width > MAX_MATERIAL_MAP_DIM || height > MAX_MATERIAL_MAP_DIM {
        return Err(format!(
            "{label} dimensions {width}x{height} exceed limit {MAX_MATERIAL_MAP_DIM}x{MAX_MATERIAL_MAP_DIM}"
        ));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| format!("{label} dimensions overflow pixel count"))?;
    if pixels > MAX_MATERIAL_MAP_PIXELS {
        return Err(format!(
            "{label} pixel count {pixels} exceeds limit {MAX_MATERIAL_MAP_PIXELS}"
        ));
    }
    usize::try_from(pixels).map_err(|_| format!("{label} pixel count exceeds usize"))
}

fn check_rgba8_dimensions(label: &str, width: u32, height: u32) -> Result<usize, String> {
    let pixels = check_map_dimensions(label, width, height)?;
    pixels
        .checked_mul(4)
        .ok_or_else(|| format!("{label} byte length overflow"))
}

#[derive(Clone, Copy)]
enum DocLayerKind {
    Material,
    Normal,
    Roughness,
    Metallic,
    Coat,
}

fn matches_layer_token(lower: &str, token: &str) -> bool {
    lower == token
        || lower
            .strip_prefix(token)
            .is_some_and(|rest| rest.starts_with([':', '_', '-', ' ', '.']))
}

fn classify_doc_layer(name: &str) -> DocLayerKind {
    let lower = name.trim().to_ascii_lowercase();
    if ["normal", "normals", "normal_map", "normalmap"]
        .iter()
        .any(|t| matches_layer_token(&lower, t))
    {
        return DocLayerKind::Normal;
    }
    if ["roughness", "rough"]
        .iter()
        .any(|t| matches_layer_token(&lower, t))
    {
        return DocLayerKind::Roughness;
    }
    if ["metallic", "metalness", "metal"]
        .iter()
        .any(|t| matches_layer_token(&lower, t))
    {
        return DocLayerKind::Metallic;
    }
    if ["coat", "clearcoat", "coat_weight", "clearcoat_weight"]
        .iter()
        .any(|t| matches_layer_token(&lower, t))
    {
        return DocLayerKind::Coat;
    }
    DocLayerKind::Material
}

#[inline]
fn linear_to_srgb_unit(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        (c * 12.92).clamp(0.0, 1.0)
    } else {
        (1.055 * c.powf(1.0 / 2.4) - 0.055).clamp(0.0, 1.0)
    }
}

#[inline]
fn linear_to_srgb_u8_clamped(v: f32) -> u8 {
    (linear_to_srgb_unit(v) * 255.0).round() as u8
}

fn extract_data_layer_pixels(
    layer: &crate::studio_shell::ImageLayer,
    width: usize,
    height: usize,
) -> Vec<[f32; 4]> {
    let mut out = vec![[0.0_f32; 4]; width * height];
    let tiles_x = width.div_ceil(TILE_SIZE);
    let tiles_y = height.div_ceil(TILE_SIZE);
    for ty in 0..tiles_y {
        let y0 = ty * TILE_SIZE;
        let max_ly = TILE_SIZE.min(height - y0);
        for tx in 0..tiles_x {
            let Some(tile) = layer.tiles.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let pixels = tile.pixels();
            let mask_tile = layer
                .mask
                .as_ref()
                .and_then(|m| m.tile_at(tx as i32, ty as i32));
            let x0 = tx * TILE_SIZE;
            let max_lx = TILE_SIZE.min(width - x0);
            for ly in 0..max_ly {
                let src_row = ly * TILE_SIZE;
                let dst_row = (y0 + ly) * width + x0;
                for lx in 0..max_lx {
                    let straight = premul_linear_to_straight_linear(pixels[src_row + lx]);
                    let mask_w = match (&layer.mask, mask_tile) {
                        (None, _) => 1.0,
                        (Some(_), Some(mt)) => mt[src_row + lx].clamp(0.0, 1.0),
                        (Some(_), None) => 0.0,
                    };
                    let a = (straight[3] * mask_w).clamp(0.0, 1.0);
                    if a > 0.0 {
                        out[dst_row + lx] = [
                            linear_to_srgb_unit(straight[0]),
                            linear_to_srgb_unit(straight[1]),
                            linear_to_srgb_unit(straight[2]),
                            a,
                        ];
                    }
                }
            }
        }
    }
    out
}

fn blend_scalar_layer(dst: &mut [f32], pixels: &[[f32; 4]], opacity: f32) {
    for (slot, px) in dst.iter_mut().zip(pixels.iter()) {
        let w = (px[3] * opacity).clamp(0.0, 1.0);
        if w > 0.0 {
            let lum = (0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).clamp(0.0, 1.0);
            *slot = (*slot + (lum - *slot) * w).clamp(0.0, 1.0);
        }
    }
}

fn object_transform(index: usize, name: &str) -> InteractiveObjectTransform {
    InteractiveObjectTransform::new(USER_OBJECT_ID_BASE + index as u64, name, 0)
}

fn palette_size(texels: usize) -> (usize, usize) {
    let width = texels.clamp(1, PALETTE_WIDTH);
    (width, texels.div_ceil(width).max(1))
}

fn check_size(triangles: usize, max_triangles: usize) -> Result<(), String> {
    if triangles == 0 {
        return Err("Nothing to path trace: the mesh is empty".into());
    }
    if triangles > max_triangles {
        // The status line shows about 44 characters, so the counts come first.
        return Err(format!(
            "Too large to path trace: {triangles} triangles, limit {max_triangles}. \
             Simplify the mesh or use Preview."
        ));
    }
    Ok(())
}

/// Moves `faces` so their bounds are centered on the origin and returns the old center.
fn recenter(faces: &mut [Face]) -> [f32; 3] {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in faces.iter().flat_map(|f| &f.p) {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    let center: [f32; 3] = std::array::from_fn(|k| min[k] * 0.5 + max[k] * 0.5);
    for p in faces.iter_mut().flat_map(|f| &mut f.p) {
        for k in 0..3 {
            p[k] -= center[k];
        }
    }
    center
}

fn leaf_triangles(dag: &ClusterDag) -> usize {
    leaves(dag).map(|c| c.tris.len()).sum()
}

fn leaves(dag: &ClusterDag) -> impl Iterator<Item = &adaptive_geom::Cluster> {
    dag.levels
        .first()
        .into_iter()
        .flat_map(|level| &level.cluster_ids)
        .filter_map(|&id| dag.clusters.get(id))
}

fn leaf_faces(dag: &ClusterDag, palette: &mut Palette) -> Result<Vec<Face>, String> {
    let mut faces = Vec::with_capacity(leaf_triangles(dag));
    for cluster in leaves(dag) {
        for tri in &cluster.tris {
            let v = tri.map(usize::from);
            let color: [f32; 3] = std::array::from_fn(|k| {
                let sum: f32 = v.iter().map(|&i| cluster.colors[i][k]).sum();
                (sum / 3.0).clamp(0.0, 1.0)
            });
            if color.iter().any(|c| c.is_nan()) {
                return Err("Cannot path trace: the mesh has invalid colors".into());
            }
            faces.push(Face {
                p: v.map(|i| cluster.decode_vertex_pos(i)),
                n: v.map(|i| cluster.decode_vertex_normal(i)),
                color,
                texel: palette.texel(color),
            });
        }
    }
    Ok(faces)
}
