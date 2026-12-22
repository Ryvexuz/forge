//! Image/Texture <-> Lookdev PBR baker and channel-packer bridge.
//!
//! [`run_pbr_texture_bridge`] authors a layered `texture_author::MaterialStack`
//! (solid base layer, multiply grime layer and a procedural smart-wear layer
//! driven by `texture_author::SmartWearParams`) over a deterministic beveled
//! panel height field, flattens it to PBR maps and bakes:
//!
//! * an sRGB albedo PNG,
//! * a tangent-space normal PNG (+Y up, wrapped central differences so the
//!   texture tiles),
//! * a channel-packed ORM PNG (R = occlusion, G = roughness, B = metallic,
//!   A = 255), matching the glTF `occlusionTexture` / `metallicRoughnessTexture`
//!   channel conventions.
//!
//! Every map is encoded with `texture_author::encode_rgba8_png`, gets a full
//! `texture_author::mipmap` chain that is validated level by level, and is
//! described in a canonical Lookdev PBR material-set manifest JSON with SHA-256
//! hashes. The PNGs and the manifest are written under
//! `<out_dir>/<material_name>/` and registered in `asset_db::AssetDb` with
//! manifest -> texture dependency edges.
//!
//! The bridge is fail-closed: every input is validated and every artifact is
//! produced in memory before anything touches the disk or the database.
//! Identical specs produce byte-identical files, hashes and manifests.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use foundation::json::{JsonValue, to_json_canonical};
use raster::layer::{BlendMode as RasterBlendMode, composite_pixel};
use texture_author::mipmap::{
    MipChain, MipConfig, MipFilter, MipInput, WrapMode, generate_mipmaps, mip_level_count,
};
use texture_author::{
    BlendMode, FlattenedPbrMap, MaterialStack, PbrLayer, SmartWearParams, encode_rgba8_png,
    linear_to_srgb_u8,
};

/// Smallest accepted texture width/height in pixels.
pub const MIN_TEXTURE_DIM: usize = 4;
/// Largest accepted texture width/height in pixels.
pub const MAX_TEXTURE_DIM: usize = 2048;
/// Longest accepted material name, in bytes.
pub const MAX_MATERIAL_NAME_LEN: usize = 64;
/// Largest accepted panel count along one texture axis.
pub const MAX_PANELS: u32 = 64;
/// Largest accepted smart-wear edge/cavity gain.
pub const MAX_WEAR_GAIN: f32 = 16.0;
/// Largest accepted normal-map height scale.
pub const MAX_NORMAL_STRENGTH: f32 = 16.0;
/// Layer budget of the authored material stack.
pub const MAX_STACK_LAYERS: usize = 8;
/// Canonical manifest schema identifier.
pub const MANIFEST_SCHEMA: &str = "lookdev_pbr_material_set.v1";
/// File name of the manifest inside the material directory.
pub const MANIFEST_FILE_NAME: &str = "material_set.json";

/// Smallest panel edge in pixels, so every panel has a groove, a bevel and a plateau.
const MIN_PANEL_PIXELS: usize = 4;

/// Procedural smart-wear authoring parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WearSpec {
    /// Gain applied to convex curvature (edge wear). `0.0..=MAX_WEAR_GAIN`.
    pub edge_curvature_gain: f32,
    /// Gain applied to `1 - ao` (cavity grime). `0.0..=MAX_WEAR_GAIN`.
    pub cavity_ao_gain: f32,
    /// Linear albedo of worn edges, each channel `0.0..=1.0`.
    pub wear_albedo: [f32; 3],
    /// Roughness of worn edges, `0.0..=1.0`.
    pub wear_roughness: f32,
    /// Metallic of worn edges, `0.0..=1.0`.
    pub wear_metallic: f32,
    /// Linear albedo of cavities, each channel `0.0..=1.0`.
    pub cavity_albedo: [f32; 3],
    /// Roughness of cavities, `0.0..=1.0`.
    pub cavity_roughness: f32,
}

impl WearSpec {
    fn to_params(self) -> SmartWearParams {
        SmartWearParams {
            edge_curvature_gain: self.edge_curvature_gain,
            cavity_ao_gain: self.cavity_ao_gain,
            wear_albedo: self.wear_albedo,
            wear_roughness: self.wear_roughness,
            wear_metallic: self.wear_metallic,
            cavity_albedo: self.cavity_albedo,
            cavity_roughness: self.cavity_roughness,
        }
    }
}

impl Default for WearSpec {
    fn default() -> Self {
        Self {
            edge_curvature_gain: 4.0,
            cavity_ao_gain: 1.5,
            wear_albedo: [0.80, 0.78, 0.74],
            wear_roughness: 0.25,
            wear_metallic: 1.0,
            cavity_albedo: [0.06, 0.05, 0.04],
            cavity_roughness: 0.95,
        }
    }
}

/// Inputs of one PBR bake.
#[derive(Debug, Clone, PartialEq)]
pub struct PbrTextureBridgeSpec {
    /// Material name: 1..=64 bytes of `[A-Za-z0-9_.-]`, not starting with `.`.
    pub material_name: String,
    /// Texture width in pixels: a power of two in `MIN_TEXTURE_DIM..=MAX_TEXTURE_DIM`.
    pub width: usize,
    /// Texture height in pixels: a power of two in `MIN_TEXTURE_DIM..=MAX_TEXTURE_DIM`.
    pub height: usize,
    /// Number of beveled panels along each axis, `1..=MAX_PANELS`, each at least 4 px.
    pub panels: u32,
    /// Linear base albedo, each channel `0.0..=1.0`.
    pub base_albedo: [f32; 3],
    /// Base roughness, `0.0..=1.0`.
    pub base_roughness: f32,
    /// Base metallic, `0.0..=1.0`.
    pub base_metallic: f32,
    /// Linear grime tint multiplied into the panel grooves, each channel `0.0..=1.0`.
    pub grime_tint: [f32; 3],
    /// Grime layer opacity, `0.0..=1.0` (`0.0` hides the layer).
    pub grime_opacity: f32,
    /// Smart-wear layer parameters.
    pub wear: WearSpec,
    /// Height scale for the tangent-space normal map, `(0.0, MAX_NORMAL_STRENGTH]`.
    pub normal_strength: f32,
    /// How strongly baked AO darkens the ORM occlusion channel, `0.0..=1.0`.
    pub ao_strength: f32,
}

impl Default for PbrTextureBridgeSpec {
    fn default() -> Self {
        Self {
            material_name: "painted_steel".to_owned(),
            width: 64,
            height: 64,
            panels: 4,
            base_albedo: [0.18, 0.32, 0.55],
            base_roughness: 0.55,
            base_metallic: 0.0,
            grime_tint: [0.45, 0.40, 0.34],
            grime_opacity: 0.6,
            wear: WearSpec::default(),
            normal_strength: 2.0,
            ao_strength: 1.0,
        }
    }
}

/// Fail-closed error returned by [`run_pbr_texture_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PbrTextureBridgeError {
    /// The material name is empty, too long, or not a safe single path component.
    InvalidMaterialName(String),
    /// Width or height is not a power of two in the accepted range.
    InvalidDimensions { width: usize, height: usize },
    /// A numeric parameter is non-finite or out of range.
    InvalidParameter { field: &'static str, reason: String },
    /// The material stack rejected a layer.
    Stack(String),
    /// PNG encoding failed.
    Encode(String),
    /// Mip chain generation or validation failed.
    Mip(String),
    /// Manifest serialization failed.
    Manifest(String),
    /// Writing outputs failed.
    Io(String),
    /// Registering assets would corrupt the database graph.
    AssetDb(String),
}

impl fmt::Display for PbrTextureBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMaterialName(m) => write!(f, "invalid material name: {m}"),
            Self::InvalidDimensions { width, height } => write!(
                f,
                "invalid texture size {width}x{height}: each side must be a power of two in \
                 {MIN_TEXTURE_DIM}..={MAX_TEXTURE_DIM}"
            ),
            Self::InvalidParameter { field, reason } => {
                write!(f, "invalid parameter {field}: {reason}")
            }
            Self::Stack(m) => write!(f, "material stack error: {m}"),
            Self::Encode(m) => write!(f, "PNG encode error: {m}"),
            Self::Mip(m) => write!(f, "mip chain error: {m}"),
            Self::Manifest(m) => write!(f, "manifest error: {m}"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::AssetDb(m) => write!(f, "asset database error: {m}"),
        }
    }
}

impl std::error::Error for PbrTextureBridgeError {}

/// Which baked map an artifact holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PbrMapKind {
    /// sRGB base color with straight alpha.
    Albedo,
    /// Linear tangent-space normal, +Y up.
    Normal,
    /// Linear packed occlusion (R), roughness (G), metallic (B).
    Orm,
}

impl PbrMapKind {
    /// All map kinds in manifest and report order.
    pub const ALL: [Self; 3] = [Self::Albedo, Self::Normal, Self::Orm];

    /// Stable lowercase key.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Albedo => "albedo",
            Self::Normal => "normal",
            Self::Orm => "orm",
        }
    }

    /// File name inside the material directory.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Albedo => "albedo.png",
            Self::Normal => "normal.png",
            Self::Orm => "orm.png",
        }
    }

    /// Whether RGB holds sRGB-encoded color (alpha is always linear).
    #[must_use]
    pub const fn is_srgb(self) -> bool {
        matches!(self, Self::Albedo)
    }

    /// Human-readable channel layout recorded in the manifest and metadata.
    #[must_use]
    pub const fn channel_layout(self) -> &'static str {
        match self {
            Self::Albedo => "rgb=base_color(srgb),a=alpha(linear)",
            Self::Normal => "rgb=tangent_xyz(linear,+y),a=255",
            Self::Orm => "r=occlusion,g=roughness,b=metallic,a=255",
        }
    }
}

/// Validated statistics for one generated mip chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipChainStats {
    /// Number of levels, `floor(log2(max(w, h))) + 1`.
    pub level_count: usize,
    /// `(width, height)` of each level, level 0 first.
    pub level_dims: Vec<(usize, usize)>,
    /// Total RGBA8 bytes over all levels.
    pub total_bytes: usize,
    /// SHA-256 over all level payloads concatenated in order.
    pub chain_sha256: String,
    /// The single texel of the final `1x1` level.
    pub tail_rgba: [u8; 4],
}

/// One baked, encoded, written and registered texture.
#[derive(Debug, Clone, PartialEq)]
pub struct PbrMapArtifact {
    pub kind: PbrMapKind,
    pub file_name: String,
    pub path: PathBuf,
    pub uri: String,
    pub asset_id: AssetId,
    pub width: usize,
    pub height: usize,
    /// Encoded PNG bytes.
    pub png: Vec<u8>,
    /// SHA-256 of the encoded PNG.
    pub png_sha256: String,
    /// SHA-256 of the raw RGBA8 pixels.
    pub pixel_sha256: String,
    pub mip: MipChainStats,
}

/// Aggregate statistics of the flattened PBR maps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PbrChannelStats {
    /// Mean linear albedo RGB.
    pub mean_albedo: [f64; 3],
    pub mean_roughness: f64,
    pub min_roughness: f64,
    pub max_roughness: f64,
    pub mean_metallic: f64,
    pub max_metallic: f64,
    /// Mean of the packed occlusion channel (after `ao_strength`).
    pub mean_occlusion: f64,
    pub min_occlusion: f64,
    /// Fraction of texels where the smart-wear mask is non-zero.
    pub wear_coverage: f64,
}

/// Result of [`run_pbr_texture_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct PbrTextureBridgeReport {
    pub material_name: String,
    pub width: usize,
    pub height: usize,
    /// Directory that holds the PNGs and the manifest.
    pub material_dir: PathBuf,
    /// Names of the authored stack layers, bottom first.
    pub layer_names: Vec<String>,
    /// Albedo, normal and ORM artifacts, in [`PbrMapKind::ALL`] order.
    pub maps: Vec<PbrMapArtifact>,
    pub stats: PbrChannelStats,
    pub manifest_json: String,
    pub manifest_sha256: String,
    pub manifest_path: PathBuf,
    pub manifest_uri: String,
    pub manifest_asset_id: AssetId,
}

impl PbrTextureBridgeReport {
    /// Returns the artifact for `kind`.
    #[must_use]
    pub fn map(&self, kind: PbrMapKind) -> Option<&PbrMapArtifact> {
        self.maps.iter().find(|m| m.kind == kind)
    }
}

/// `AssetDb` URI prefix of a material's outputs.
#[must_use]
pub fn material_uri_prefix(material_name: &str) -> String {
    format!("texture://lookdev_pbr/{material_name}")
}

/// Validates a material name as a safe single path component.
pub fn validate_material_name(name: &str) -> Result<(), PbrTextureBridgeError> {
    let bad = |m: &str| Err(PbrTextureBridgeError::InvalidMaterialName(m.to_owned()));
    if name.is_empty() {
        return bad("must not be empty");
    }
    if name.len() > MAX_MATERIAL_NAME_LEN {
        return bad("longer than 64 bytes");
    }
    if name.starts_with('.') {
        return bad("must not start with '.' (hidden files, '.', '..')");
    }
    if name.contains("..") {
        return bad("must not contain '..'");
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return bad("only ASCII letters, digits, '_', '-' and '.' are allowed");
    }
    if name.ends_with('.') {
        return bad("must not end with '.' (Windows strips trailing dots)");
    }
    // Windows maps these device names to devices regardless of case or extension.
    let stem = name.split('.').next().unwrap_or(name);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|r| r.eq_ignore_ascii_case(stem))
    {
        return bad(
            "must not be a Windows reserved device name (CON, PRN, AUX, NUL, COM1-9, LPT1-9)",
        );
    }
    Ok(())
}

/// Windows reserved DOS device names, matched case-insensitively against the part of a name
/// before its first `.`.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn check_unit(field: &'static str, v: f32) -> Result<(), PbrTextureBridgeError> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(())
    } else {
        Err(PbrTextureBridgeError::InvalidParameter {
            field,
            reason: format!("{v} must be finite and in [0, 1]"),
        })
    }
}

fn check_rgb(field: &'static str, rgb: [f32; 3]) -> Result<(), PbrTextureBridgeError> {
    rgb.iter().try_for_each(|&c| check_unit(field, c))
}

fn check_range(
    field: &'static str,
    v: f32,
    min_exclusive: bool,
    max: f32,
) -> Result<(), PbrTextureBridgeError> {
    let lower_ok = if min_exclusive { v > 0.0 } else { v >= 0.0 };
    if v.is_finite() && lower_ok && v <= max {
        Ok(())
    } else {
        let lo = if min_exclusive { "(0" } else { "[0" };
        Err(PbrTextureBridgeError::InvalidParameter {
            field,
            reason: format!("{v} must be finite and in {lo}, {max}]"),
        })
    }
}

fn valid_dim(d: usize) -> bool {
    (MIN_TEXTURE_DIM..=MAX_TEXTURE_DIM).contains(&d) && d.is_power_of_two()
}

/// Fail-closed validation of every spec field.
pub fn validate_spec(spec: &PbrTextureBridgeSpec) -> Result<(), PbrTextureBridgeError> {
    validate_material_name(&spec.material_name)?;
    if !valid_dim(spec.width) || !valid_dim(spec.height) {
        return Err(PbrTextureBridgeError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
        });
    }
    if spec.panels == 0 || spec.panels > MAX_PANELS {
        return Err(PbrTextureBridgeError::InvalidParameter {
            field: "panels",
            reason: format!("{} must be in 1..={MAX_PANELS}", spec.panels),
        });
    }
    let panels = spec.panels as usize;
    if spec.width / panels < MIN_PANEL_PIXELS || spec.height / panels < MIN_PANEL_PIXELS {
        return Err(PbrTextureBridgeError::InvalidParameter {
            field: "panels",
            reason: format!(
                "{} panels leave fewer than {MIN_PANEL_PIXELS} px per panel on a {}x{} texture",
                spec.panels, spec.width, spec.height
            ),
        });
    }
    check_rgb("base_albedo", spec.base_albedo)?;
    check_unit("base_roughness", spec.base_roughness)?;
    check_unit("base_metallic", spec.base_metallic)?;
    check_rgb("grime_tint", spec.grime_tint)?;
    check_unit("grime_opacity", spec.grime_opacity)?;
    let w = &spec.wear;
    check_range(
        "wear.edge_curvature_gain",
        w.edge_curvature_gain,
        false,
        MAX_WEAR_GAIN,
    )?;
    check_range(
        "wear.cavity_ao_gain",
        w.cavity_ao_gain,
        false,
        MAX_WEAR_GAIN,
    )?;
    check_rgb("wear.wear_albedo", w.wear_albedo)?;
    check_unit("wear.wear_roughness", w.wear_roughness)?;
    check_unit("wear.wear_metallic", w.wear_metallic)?;
    check_rgb("wear.cavity_albedo", w.cavity_albedo)?;
    check_unit("wear.cavity_roughness", w.cavity_roughness)?;
    check_range(
        "normal_strength",
        spec.normal_strength,
        true,
        MAX_NORMAL_STRENGTH,
    )?;
    check_unit("ao_strength", spec.ao_strength)?;
    Ok(())
}

/// Procedural surface inputs shared by every layer and bake.
struct SurfaceFields {
    height: Vec<f32>,
    curvature: Vec<f32>,
    ao: Vec<f32>,
    island: Vec<u32>,
}

/// Distance in `[0, 0.5]` from `p` to the nearest panel border, in panel units.
fn border_distance(p: usize, size: usize, panels: usize) -> f32 {
    let u = (p as f64 + 0.5) * panels as f64 / size as f64;
    let f = u - u.floor();
    f.min(1.0 - f) as f32
}

fn build_surface(width: usize, height: usize, panels: u32) -> SurfaceFields {
    const GROOVE: f32 = 0.04;
    const BEVEL: f32 = 0.12;
    let panels = panels as usize;
    let n = width * height;
    let mut h = vec![0.0_f32; n];
    for y in 0..height {
        let dy = border_distance(y, height, panels);
        for x in 0..width {
            let d = border_distance(x, width, panels).min(dy);
            let t = ((d - GROOVE) / BEVEL).clamp(0.0, 1.0);
            // Smoothstep bevel from the groove floor up to the panel plateau.
            h[y * width + x] = t * t * (3.0 - 2.0 * t);
        }
    }
    let at = |x: isize, y: isize| {
        let xx = x.rem_euclid(width as isize) as usize;
        let yy = y.rem_euclid(height as isize) as usize;
        h[yy * width + xx]
    };
    let mut curvature = vec![0.0_f32; n];
    let mut ao = vec![1.0_f32; n];
    for y in 0..height as isize {
        for x in 0..width as isize {
            let c = at(x, y);
            let mut sum = 0.0_f32;
            let mut wide = 0.0_f32;
            for (ox, oy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                sum += at(x + ox, y + oy);
                wide += at(x + 2 * ox, y + 2 * oy);
            }
            let i = y as usize * width + x as usize;
            // Convex edges have a negative Laplacian.
            curvature[i] = c - 0.25 * sum;
            // Cavities sit below their neighborhood and are fully occluded on the groove floor.
            let occlusion = (0.125 * (sum + wide) - c).max(0.0);
            ao[i] = (0.35 + 0.65 * c - 2.0 * occlusion).clamp(0.0, 1.0);
        }
    }
    SurfaceFields {
        height: h,
        curvature,
        ao,
        island: vec![1; n],
    }
}

fn author_stack(
    spec: &PbrTextureBridgeSpec,
    surface: &SurfaceFields,
) -> Result<MaterialStack, PbrTextureBridgeError> {
    let (w, h) = (spec.width, spec.height);
    let stack_err = |e: &dyn fmt::Display| PbrTextureBridgeError::Stack(e.to_string());
    let mut stack = MaterialStack::new(w, h, MAX_STACK_LAYERS, MAX_TEXTURE_DIM)
        .map_err(|e| stack_err(&format!("{e:?}")))?;
    let [r, g, b] = spec.base_albedo;
    let base = PbrLayer::solid(
        "base",
        w,
        h,
        [r, g, b, 1.0],
        spec.base_roughness,
        spec.base_metallic,
    )
    .map_err(|e| stack_err(&format!("{e:?}")))?;
    stack.push_layer(base).map_err(|e| stack_err(&e))?;

    let [gr, gg, gb] = spec.grime_tint;
    let mut grime = PbrLayer::solid(
        "grime",
        w,
        h,
        [gr, gg, gb, 1.0],
        spec.wear.cavity_roughness,
        0.0,
    )
    .map_err(|e| stack_err(&format!("{e:?}")))?;
    grime.blend_mode = BlendMode::Multiply;
    grime.opacity = spec.grime_opacity;
    grime.visible = spec.grime_opacity > 0.0;
    grime.mask = surface.height.iter().map(|&v| 1.0 - v).collect();
    stack.push_layer(grime).map_err(|e| stack_err(&e))?;

    stack
        .add_smart_wear_layer(
            "smart_wear",
            &surface.curvature,
            &surface.ao,
            &surface.island,
            &spec.wear.to_params(),
        )
        .map_err(|e| stack_err(&e))?;
    Ok(stack)
}

fn unit_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn albedo_pixels(flat: &FlattenedPbrMap) -> Vec<[u8; 4]> {
    flat.albedo
        .iter()
        .map(|p| {
            [
                linear_to_srgb_u8(p[0]),
                linear_to_srgb_u8(p[1]),
                linear_to_srgb_u8(p[2]),
                unit_u8(p[3]),
            ]
        })
        .collect()
}

fn occlusion(ao: f32, strength: f32) -> f32 {
    (1.0 - strength * (1.0 - ao)).clamp(0.0, 1.0)
}

fn orm_pixels(flat: &FlattenedPbrMap, ao: &[f32], ao_strength: f32) -> Vec<[u8; 4]> {
    ao.iter()
        .zip(&flat.roughness)
        .zip(&flat.metallic)
        .map(|((&a, &r), &m)| {
            [
                unit_u8(occlusion(a, ao_strength)),
                unit_u8(r),
                unit_u8(m),
                255,
            ]
        })
        .collect()
}

fn normal_pixels(width: usize, height: usize, h: &[f32], strength: f32) -> Vec<[u8; 4]> {
    let at = |x: usize, y: usize| h[y * width + x];
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let (yu, yd) = ((y + height - 1) % height, (y + 1) % height);
        for x in 0..width {
            let (xl, xr) = ((x + width - 1) % width, (x + 1) % width);
            let dx = (at(xr, y) - at(xl, y)) * 0.5 * strength;
            // Image rows grow downward; +Y in tangent space points up the texture.
            let dy = (at(x, yu) - at(x, yd)) * 0.5 * strength;
            let (nx, ny, nz) = (-dx, -dy, 1.0_f32);
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            let enc = |c: f32| unit_u8(c / len * 0.5 + 0.5);
            out.push([enc(nx), enc(ny), enc(nz), 255]);
        }
    }
    out
}

fn channel_stats(
    flat: &FlattenedPbrMap,
    ao: &[f32],
    ao_strength: f32,
    wear_mask: &[f32],
) -> PbrChannelStats {
    let n = flat.roughness.len().max(1) as f64;
    let mut mean_albedo = [0.0_f64; 3];
    for p in &flat.albedo {
        for (acc, &c) in mean_albedo.iter_mut().zip(p.iter()) {
            *acc += f64::from(c);
        }
    }
    mean_albedo.iter_mut().for_each(|c| *c /= n);
    let fold = |v: &mut dyn Iterator<Item = f64>| {
        v.fold((0.0, f64::INFINITY, f64::NEG_INFINITY), |(s, lo, hi), x| {
            (s + x, lo.min(x), hi.max(x))
        })
    };
    let (rs, rlo, rhi) = fold(&mut flat.roughness.iter().map(|&v| f64::from(v)));
    let (ms, _, mhi) = fold(&mut flat.metallic.iter().map(|&v| f64::from(v)));
    let (os, olo, _) = fold(&mut ao.iter().map(|&a| f64::from(occlusion(a, ao_strength))));
    let worn = wear_mask.iter().filter(|&&m| m > 0.0).count() as f64;
    PbrChannelStats {
        mean_albedo,
        mean_roughness: rs / n,
        min_roughness: rlo,
        max_roughness: rhi,
        mean_metallic: ms / n,
        max_metallic: mhi,
        mean_occlusion: os / n,
        min_occlusion: olo,
        wear_coverage: worn / n,
    }
}

/// Generates and validates the full mip chain of an RGBA8 map.
fn mip_stats(
    kind: PbrMapKind,
    width: usize,
    height: usize,
    pixels: &[[u8; 4]],
) -> Result<MipChainStats, PbrTextureBridgeError> {
    let mip_err = |m: String| PbrTextureBridgeError::Mip(format!("{}: {m}", kind.as_str()));
    let input = MipInput::new(width, height, pixels.as_flattened().to_vec())
        .map_err(|e| mip_err(e.to_string()))?;
    let config = MipConfig {
        filter: MipFilter::Box,
        srgb: kind.is_srgb(),
        premultiply_alpha: false,
        // Every map is tileable, so downsampling wraps instead of clamping.
        wrap: WrapMode::Repeat,
        preserve_alpha_coverage: None,
    };
    let chain: MipChain = generate_mipmaps(&input, &config).map_err(|e| mip_err(e.to_string()))?;
    let expected_levels = mip_level_count(width, height);
    if chain.len() != expected_levels {
        return Err(mip_err(format!(
            "{} levels, expected {expected_levels}",
            chain.len()
        )));
    }
    let mut level_dims = Vec::with_capacity(chain.len());
    let mut total_bytes = 0usize;
    let mut concat = Vec::new();
    let (mut ew, mut eh) = (width, height);
    for (i, level) in chain.levels.iter().enumerate() {
        if level.width != ew || level.height != eh || level.rgba8.len() != ew * eh * 4 {
            return Err(mip_err(format!(
                "level {i} is {}x{} with {} bytes, expected {ew}x{eh}",
                level.width,
                level.height,
                level.rgba8.len()
            )));
        }
        level_dims.push((level.width, level.height));
        total_bytes += level.rgba8.len();
        concat.extend_from_slice(&level.rgba8);
        ew = (ew / 2).max(1);
        eh = (eh / 2).max(1);
    }
    let tail = chain
        .levels
        .last()
        .filter(|l| l.width == 1 && l.height == 1)
        .ok_or_else(|| mip_err("chain does not end at 1x1".to_owned()))?;
    let tail_rgba = [tail.rgba8[0], tail.rgba8[1], tail.rgba8[2], tail.rgba8[3]];
    Ok(MipChainStats {
        level_count: chain.len(),
        level_dims,
        total_bytes,
        chain_sha256: sha256_hex(&concat),
        tail_rgba,
    })
}

/// A map baked in memory, before any disk or database write.
struct BakedMap {
    kind: PbrMapKind,
    png: Vec<u8>,
    png_sha256: String,
    pixel_sha256: String,
    mip: MipChainStats,
}

fn bake_map(
    kind: PbrMapKind,
    width: usize,
    height: usize,
    pixels: &[[u8; 4]],
) -> Result<BakedMap, PbrTextureBridgeError> {
    let png = encode_rgba8_png(width, height, pixels)
        .map_err(|e| PbrTextureBridgeError::Encode(format!("{}: {e}", kind.as_str())))?;
    let mip = mip_stats(kind, width, height, pixels)?;
    Ok(BakedMap {
        kind,
        png_sha256: sha256_hex(&png),
        pixel_sha256: sha256_hex(pixels.as_flattened()),
        png,
        mip,
    })
}

fn jstr(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn jint(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn jf(v: f64) -> JsonValue {
    // Round to 6 decimals so the manifest is stable and readable.
    JsonValue::Float((v * 1e6).round() / 1e6)
}

fn jrgb(rgb: [f32; 3]) -> JsonValue {
    JsonValue::Array(rgb.iter().map(|&c| jf(f64::from(c))).collect())
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn map_uri(prefix: &str, kind: PbrMapKind) -> String {
    format!("{prefix}/{}", kind.file_name())
}

fn build_manifest(
    spec: &PbrTextureBridgeSpec,
    stack: &MaterialStack,
    baked: &[BakedMap],
    stats: &PbrChannelStats,
    prefix: &str,
) -> Result<String, PbrTextureBridgeError> {
    let maps = baked
        .iter()
        .map(|m| {
            let v = obj(vec![
                ("file", jstr(m.kind.file_name())),
                ("uri", jstr(&map_uri(prefix, m.kind))),
                (
                    "color_space",
                    jstr(if m.kind.is_srgb() { "srgb" } else { "linear" }),
                ),
                ("channels", jstr(m.kind.channel_layout())),
                ("png_bytes", jint(m.png.len())),
                ("png_sha256", jstr(&m.png_sha256)),
                ("pixel_sha256", jstr(&m.pixel_sha256)),
                (
                    "mips",
                    obj(vec![
                        ("levels", jint(m.mip.level_count)),
                        ("total_bytes", jint(m.mip.total_bytes)),
                        ("chain_sha256", jstr(&m.mip.chain_sha256)),
                        ("filter", jstr("box")),
                        ("wrap", jstr("repeat")),
                        (
                            "tail_rgba",
                            JsonValue::Array(
                                m.mip
                                    .tail_rgba
                                    .iter()
                                    .map(|&c| jint(usize::from(c)))
                                    .collect(),
                            ),
                        ),
                    ]),
                ),
            ]);
            (m.kind.as_str().to_owned(), v)
        })
        .collect::<BTreeMap<_, _>>();
    let layers = stack
        .layers
        .iter()
        .map(|l| {
            obj(vec![
                ("name", jstr(&l.name)),
                ("visible", JsonValue::Bool(l.visible)),
                ("opacity", jf(f64::from(l.opacity))),
                (
                    "blend",
                    jstr(match l.blend_mode {
                        BlendMode::Normal => "normal",
                        BlendMode::Multiply => "multiply",
                        BlendMode::Add => "add",
                        BlendMode::Overlay => "overlay",
                    }),
                ),
            ])
        })
        .collect();
    let w = &spec.wear;
    let doc = obj(vec![
        ("schema", jstr(MANIFEST_SCHEMA)),
        ("material_name", jstr(&spec.material_name)),
        ("width", jint(spec.width)),
        ("height", jint(spec.height)),
        ("maps", JsonValue::Object(maps)),
        (
            "lookdev_material",
            obj(vec![
                ("model", jstr("metallic_roughness")),
                (
                    "base_color_texture",
                    jstr(&map_uri(prefix, PbrMapKind::Albedo)),
                ),
                ("normal_texture", jstr(&map_uri(prefix, PbrMapKind::Normal))),
                ("occlusion_texture", jstr(&map_uri(prefix, PbrMapKind::Orm))),
                ("occlusion_channel", jstr("r")),
                (
                    "metallic_roughness_texture",
                    jstr(&map_uri(prefix, PbrMapKind::Orm)),
                ),
                ("roughness_channel", jstr("g")),
                ("metallic_channel", jstr("b")),
                ("normal_convention", jstr("opengl_+y")),
            ]),
        ),
        ("layers", JsonValue::Array(layers)),
        (
            "authoring",
            obj(vec![
                ("panels", jint(spec.panels as usize)),
                ("base_albedo", jrgb(spec.base_albedo)),
                ("base_roughness", jf(f64::from(spec.base_roughness))),
                ("base_metallic", jf(f64::from(spec.base_metallic))),
                ("grime_tint", jrgb(spec.grime_tint)),
                ("grime_opacity", jf(f64::from(spec.grime_opacity))),
                ("normal_strength", jf(f64::from(spec.normal_strength))),
                ("ao_strength", jf(f64::from(spec.ao_strength))),
                (
                    "wear",
                    obj(vec![
                        ("edge_curvature_gain", jf(f64::from(w.edge_curvature_gain))),
                        ("cavity_ao_gain", jf(f64::from(w.cavity_ao_gain))),
                        ("wear_albedo", jrgb(w.wear_albedo)),
                        ("wear_roughness", jf(f64::from(w.wear_roughness))),
                        ("wear_metallic", jf(f64::from(w.wear_metallic))),
                        ("cavity_albedo", jrgb(w.cavity_albedo)),
                        ("cavity_roughness", jf(f64::from(w.cavity_roughness))),
                    ]),
                ),
            ]),
        ),
        (
            "stats",
            obj(vec![
                (
                    "mean_albedo",
                    JsonValue::Array(stats.mean_albedo.iter().map(|&c| jf(c)).collect()),
                ),
                ("mean_roughness", jf(stats.mean_roughness)),
                ("min_roughness", jf(stats.min_roughness)),
                ("max_roughness", jf(stats.max_roughness)),
                ("mean_metallic", jf(stats.mean_metallic)),
                ("max_metallic", jf(stats.max_metallic)),
                ("mean_occlusion", jf(stats.mean_occlusion)),
                ("min_occlusion", jf(stats.min_occlusion)),
                ("wear_coverage", jf(stats.wear_coverage)),
            ]),
        ),
    ]);
    to_json_canonical(&doc).map_err(|e| PbrTextureBridgeError::Manifest(format!("{e:?}")))
}

fn io_err(path: &Path, e: &std::io::Error) -> PbrTextureBridgeError {
    PbrTextureBridgeError::Io(format!("{}: {e}", path.display()))
}

/// Fails if `path` exists as a symlink. Returns its metadata when it exists.
fn reject_symlink(path: &Path) -> Result<Option<fs::Metadata>, PbrTextureBridgeError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(PbrTextureBridgeError::Io(format!(
            "{}: refusing to follow a symlink",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, &e)),
    }
}

/// Creates `<out_dir>/<material_name>` as a real directory, refusing symlinks at `out_dir`
/// and at the material directory so writes cannot escape `out_dir`.
fn prepare_material_dir(out_dir: &Path, material_dir: &Path) -> Result<(), PbrTextureBridgeError> {
    for dir in [out_dir, material_dir] {
        if let Some(meta) = reject_symlink(dir)?
            && !meta.is_dir()
        {
            return Err(PbrTextureBridgeError::Io(format!(
                "{}: exists and is not a directory",
                dir.display()
            )));
        }
    }
    fs::create_dir_all(material_dir).map_err(|e| io_err(material_dir, &e))?;
    // Re-check after creation: a symlink planted in between must still be refused.
    for dir in [out_dir, material_dir] {
        match reject_symlink(dir)? {
            Some(meta) if meta.is_dir() => {}
            _ => {
                return Err(PbrTextureBridgeError::Io(format!(
                    "{}: is not a real directory",
                    dir.display()
                )));
            }
        }
    }
    Ok(())
}

/// Process-wide counter that keeps staging file names unique across calls and threads.
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removes staging files, ignoring errors (best-effort cleanup on a failure path).
fn remove_staged(staged: &[PathBuf]) {
    for tmp in staged {
        let _ = fs::remove_file(tmp);
    }
}

/// Creates a new, uniquely named staging file next to `dest` and writes `bytes` into it.
/// `create_new` never follows or reuses an existing path, symlinks included.
fn write_staging(dest: &Path, bytes: &[u8]) -> Result<PathBuf, PbrTextureBridgeError> {
    let dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{n}.staging", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| io_err(&tmp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(&tmp, &e));
    }
    Ok(tmp)
}

/// Writes every `(dest, bytes)` pair all-or-nothing as far as the filesystem allows.
///
/// All destinations are validated first (none may be a symlink, a directory or another
/// non-regular file), then every payload is written to its own unique staging file, and
/// only once all staging writes succeed are they renamed into place. Any failure before
/// the rename phase removes the staging files, leaving no partial output behind.
fn write_files_atomically(files: &[(PathBuf, &[u8])]) -> Result<(), PbrTextureBridgeError> {
    for (dest, _) in files {
        if let Some(meta) = reject_symlink(dest)?
            && !meta.is_file()
        {
            return Err(PbrTextureBridgeError::Io(format!(
                "{}: exists and is not a regular file",
                dest.display()
            )));
        }
    }
    let mut staged = Vec::with_capacity(files.len());
    for (dest, bytes) in files {
        match write_staging(dest, bytes) {
            Ok(tmp) => staged.push(tmp),
            Err(e) => {
                remove_staged(&staged);
                return Err(e);
            }
        }
    }
    // `rename` replaces the destination entry itself and never follows a symlink there.
    for (i, ((dest, _), tmp)) in files.iter().zip(&staged).enumerate() {
        if let Err(e) = fs::rename(tmp, dest) {
            remove_staged(&staged[i..]);
            return Err(io_err(dest, &e));
        }
    }
    Ok(())
}

/// Refuses to register when the manifest -> texture edges would close a dependency cycle
/// with edges already present in `db`.
fn check_graph(db: &AssetDb, prefix: &str) -> Result<(), PbrTextureBridgeError> {
    let manifest_uri = format!("{prefix}/{MANIFEST_FILE_NAME}");
    let Some(manifest) = db.get_by_uri(&manifest_uri) else {
        return Ok(());
    };
    let dependents = db.transitive_dependents(manifest.id);
    for kind in PbrMapKind::ALL {
        if let Some(tex) = db.get_by_uri(&map_uri(prefix, kind))
            && dependents.contains(&tex.id)
        {
            return Err(PbrTextureBridgeError::AssetDb(format!(
                "{} already depends on {manifest_uri}; linking would create a cycle",
                tex.uri
            )));
        }
    }
    Ok(())
}

/// Authors, bakes, channel-packs, writes and registers a Lookdev PBR material set.
///
/// Outputs go to `<out_dir>/<material_name>/{albedo,normal,orm}.png` and
/// `material_set.json`, and are registered under
/// [`material_uri_prefix`]`(material_name)` in `db`.
pub fn run_pbr_texture_bridge(
    spec: &PbrTextureBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<PbrTextureBridgeReport, PbrTextureBridgeError> {
    validate_spec(spec)?;
    let (width, height) = (spec.width, spec.height);
    let prefix = material_uri_prefix(&spec.material_name);
    check_graph(db, &prefix)?;

    // Author and flatten.
    let surface = build_surface(width, height, spec.panels);
    let stack = author_stack(spec, &surface)?;
    let flat = stack.flatten();
    let n = width * height;
    if flat.albedo.len() != n || flat.roughness.len() != n || flat.metallic.len() != n {
        return Err(PbrTextureBridgeError::Stack(
            "flattened map size does not match the stack".to_owned(),
        ));
    }
    if flat
        .albedo
        .iter()
        .flatten()
        .chain(&flat.roughness)
        .chain(&flat.metallic)
        .any(|v| !v.is_finite())
    {
        return Err(PbrTextureBridgeError::Stack(
            "flattened map has a non-finite channel".to_owned(),
        ));
    }
    let wear_mask = stack
        .layers
        .last()
        .map(|l| l.mask.as_slice())
        .unwrap_or_default();
    let stats = channel_stats(&flat, &surface.ao, spec.ao_strength, wear_mask);

    // Bake and channel-pack in memory.
    let baked = [
        bake_map(PbrMapKind::Albedo, width, height, &albedo_pixels(&flat))?,
        bake_map(
            PbrMapKind::Normal,
            width,
            height,
            &normal_pixels(width, height, &surface.height, spec.normal_strength),
        )?,
        bake_map(
            PbrMapKind::Orm,
            width,
            height,
            &orm_pixels(&flat, &surface.ao, spec.ao_strength),
        )?,
    ];
    let manifest_json = build_manifest(spec, &stack, &baked, &stats, &prefix)?;
    let manifest_sha256 = sha256_hex(manifest_json.as_bytes());

    // Write files.
    let material_dir = out_dir.join(&spec.material_name);
    prepare_material_dir(out_dir, &material_dir)?;
    let manifest_path = material_dir.join(MANIFEST_FILE_NAME);
    let mut files: Vec<(PathBuf, &[u8])> = baked
        .iter()
        .map(|map| (material_dir.join(map.kind.file_name()), map.png.as_slice()))
        .collect();
    // Manifest last, so it is never renamed into place ahead of the maps it describes.
    files.push((manifest_path.clone(), manifest_json.as_bytes()));
    write_files_atomically(&files)?;

    // Register in the asset database.
    let mut maps = Vec::with_capacity(baked.len());
    for map in baked {
        let uri = map_uri(&prefix, map.kind);
        let meta: BTreeMap<String, String> = [
            ("channels", map.kind.channel_layout().to_owned()),
            (
                "color_space",
                if map.kind.is_srgb() { "srgb" } else { "linear" }.to_owned(),
            ),
            ("format", "png".to_owned()),
            ("height", height.to_string()),
            ("map", map.kind.as_str().to_owned()),
            ("material_name", spec.material_name.clone()),
            ("mip_chain_sha256", map.mip.chain_sha256.clone()),
            ("mip_levels", map.mip.level_count.to_string()),
            ("sha256", map.png_sha256.clone()),
            ("width", width.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let asset_id = db.upsert(uri.clone(), AssetKind::Texture, map.png.clone(), meta);
        maps.push(PbrMapArtifact {
            kind: map.kind,
            file_name: map.kind.file_name().to_owned(),
            path: material_dir.join(map.kind.file_name()),
            uri,
            asset_id,
            width,
            height,
            png: map.png,
            png_sha256: map.png_sha256,
            pixel_sha256: map.pixel_sha256,
            mip: map.mip,
        });
    }
    let manifest_uri = format!("{prefix}/{MANIFEST_FILE_NAME}");
    let manifest_meta: BTreeMap<String, String> = [
        ("format", "json".to_owned()),
        ("material_name", spec.material_name.clone()),
        ("schema", MANIFEST_SCHEMA.to_owned()),
        ("sha256", manifest_sha256.clone()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let manifest_asset_id = db.upsert(
        manifest_uri.clone(),
        AssetKind::Material,
        manifest_json.as_bytes().to_vec(),
        manifest_meta,
    );
    for map in &maps {
        db.add_dependency(manifest_asset_id, map.asset_id)
            .map_err(|e| {
                PbrTextureBridgeError::AssetDb(format!("{} -> {}: {e}", manifest_uri, map.uri))
            })?;
    }

    Ok(PbrTextureBridgeReport {
        material_name: spec.material_name.clone(),
        width,
        height,
        material_dir,
        layer_names: stack.layers.iter().map(|l| l.name.clone()).collect(),
        maps,
        stats,
        manifest_json,
        manifest_sha256,
        manifest_path,
        manifest_uri,
        manifest_asset_id,
    })
}

/// Largest number of painted layers accepted by [`run_pbr_texture_bridge_from_layers`].
pub const MAX_PAINTED_LAYERS: usize = 64;

/// Which PBR map channel(s) a painted layer writes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PbrLayerChannel {
    /// Full material layer: painted RGBA composites into albedo, and pixel coverage
    /// weights optional roughness/metallic overrides (leaves normal and occlusion untouched).
    Material,
    /// Base color (albedo) only; leaves normal, roughness, metallic, and occlusion untouched.
    Albedo,
    /// Tangent-space normal map (+Y up, encoded in linear `[0, 1]` RGB where `0.5` is `0.0`);
    /// leaves albedo and ORM untouched.
    Normal,
    /// Scalar roughness in `[0, 1]` (ORM green channel); leaves albedo, normal, metallic,
    /// and occlusion untouched.
    Roughness,
    /// Scalar metallic in `[0, 1]` (ORM blue channel); leaves albedo, normal, roughness,
    /// and occlusion untouched.
    Metallic,
    /// Height field in `[0, 1]` converted to tangent-space normals via wrapped central
    /// differences; leaves albedo and ORM untouched.
    Height,
    /// Ambient occlusion in `[0, 1]` (ORM red channel); leaves albedo, normal, roughness,
    /// and metallic untouched.
    Occlusion,
}

impl PbrLayerChannel {
    /// Stable lowercase identifier recorded in manifests.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Material => "material",
            Self::Albedo => "albedo",
            Self::Normal => "normal",
            Self::Roughness => "roughness",
            Self::Metallic => "metallic",
            Self::Height => "height",
            Self::Occlusion => "occlusion",
        }
    }
}

/// One painted layer supplied to [`run_pbr_texture_bridge_from_layers`].
///
/// All pixel, mask, and optional channel buffers are row-major with length `width * height`
/// and store finite values in `[0.0, 1.0]`.
#[derive(Debug, Clone, PartialEq)]
pub struct PaintedPbrLayer {
    /// Display name recorded in the manifest and report.
    pub name: String,
    /// Hidden layers (`false`) are recorded in the manifest but contribute nothing to any map.
    pub visible: bool,
    /// Layer opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// W3C blend mode used when compositing this layer.
    pub blend_mode: RasterBlendMode,
    /// Target PBR channel(s) driven by this layer.
    pub channel: PbrLayerChannel,
    /// Row-major `width * height` straight linear RGBA pixels (`[r, g, b, a]` in `[0, 1]`).
    ///
    /// * `Material` / `Albedo`: linear base color RGB + straight alpha coverage.
    /// * `Normal`: tangent-space normal encoded in `[0, 1]` RGB (`0.5` = `0.0`, +Y up) + alpha.
    /// * `Roughness` / `Metallic` / `Height` / `Occlusion`: scalar value from RGB luminance
    ///   (exact for grayscale `r == g == b`) + alpha coverage.
    pub pixels: Vec<[f32; 4]>,
    /// Optional row-major `width * height` mask in `[0.0, 1.0]` (`None` = uniform `1.0`).
    pub mask: Option<Vec<f32>>,
    /// Optional scalar roughness override in `[0.0, 1.0]` for `PbrLayerChannel::Material`.
    pub roughness: Option<f32>,
    /// Optional scalar metallic override in `[0.0, 1.0]` for `PbrLayerChannel::Material`.
    pub metallic: Option<f32>,
    /// Optional per-pixel roughness map (`width * height`, `[0, 1]`) for
    /// `PbrLayerChannel::Material` (takes precedence over `roughness`).
    pub roughness_map: Option<Vec<f32>>,
    /// Optional per-pixel metallic map (`width * height`, `[0, 1]`) for
    /// `PbrLayerChannel::Material` (takes precedence over `metallic`).
    pub metallic_map: Option<Vec<f32>>,
}

impl PaintedPbrLayer {
    /// Creates an empty transparent layer sized for `width * height`.
    #[must_use]
    pub fn transparent(
        name: impl Into<String>,
        channel: PbrLayerChannel,
        width: usize,
        height: usize,
    ) -> Self {
        Self {
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: RasterBlendMode::Normal,
            channel,
            pixels: vec![[0.0; 4]; width.saturating_mul(height)],
            mask: None,
            roughness: None,
            metallic: None,
            roughness_map: None,
            metallic_map: None,
        }
    }
}

/// Inputs of one PBR bake driven by painted image layers.
#[derive(Debug, Clone, PartialEq)]
pub struct PbrLayersBridgeSpec {
    /// Material name: 1..=64 bytes of `[A-Za-z0-9_.-]`, not starting with `.`.
    pub material_name: String,
    /// Texture width in pixels: a power of two in `MIN_TEXTURE_DIM..=MAX_TEXTURE_DIM`.
    pub width: usize,
    /// Texture height in pixels: a power of two in `MIN_TEXTURE_DIM..=MAX_TEXTURE_DIM`.
    pub height: usize,
    /// Painted layers in bottom-to-top compositing order (`1..=MAX_PAINTED_LAYERS`).
    pub layers: Vec<PaintedPbrLayer>,
    /// Optional opaque linear fallback albedo behind transparent layers (`None` = transparent).
    pub default_albedo: Option<[f32; 3]>,
    /// Fallback roughness in `[0.0, 1.0]` before any layer writes roughness.
    pub default_roughness: f32,
    /// Fallback metallic in `[0.0, 1.0]` before any layer writes metallic.
    pub default_metallic: f32,
    /// Fallback occlusion in `[0.0, 1.0]` before any layer writes occlusion.
    pub default_occlusion: f32,
    /// Height scale for tangent-space normals derived from `Height` layers, `(0, MAX_NORMAL_STRENGTH]`.
    pub normal_strength: f32,
    /// How strongly occlusion darkens the ORM red channel, `[0.0, 1.0]`.
    pub ao_strength: f32,
}

fn check_pixel_buffer_unit(
    field: &'static str,
    layer_idx: usize,
    layer_name: &str,
    expected: usize,
    values: &[f32],
) -> Result<(), PbrTextureBridgeError> {
    if values.len() != expected {
        return Err(PbrTextureBridgeError::InvalidParameter {
            field,
            reason: format!(
                "layer {layer_idx} ({layer_name:?}) length {} does not match expected {expected}",
                values.len()
            ),
        });
    }
    for (i, &v) in values.iter().enumerate() {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(PbrTextureBridgeError::InvalidParameter {
                field,
                reason: format!(
                    "layer {layer_idx} ({layer_name:?}) index {i} value {v} must be finite and in [0, 1]"
                ),
            });
        }
    }
    Ok(())
}

/// Fail-closed validation of a [`PbrLayersBridgeSpec`].
pub fn validate_layers_spec(spec: &PbrLayersBridgeSpec) -> Result<(), PbrTextureBridgeError> {
    validate_material_name(&spec.material_name)?;
    if !valid_dim(spec.width) || !valid_dim(spec.height) {
        return Err(PbrTextureBridgeError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
        });
    }
    if spec.layers.is_empty() {
        return Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers",
            reason: "at least one painted layer is required".to_owned(),
        });
    }
    if spec.layers.len() > MAX_PAINTED_LAYERS {
        return Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers",
            reason: format!(
                "{} layers exceeds maximum {MAX_PAINTED_LAYERS}",
                spec.layers.len()
            ),
        });
    }
    if let Some(rgb) = spec.default_albedo {
        check_rgb("default_albedo", rgb)?;
    }
    check_unit("default_roughness", spec.default_roughness)?;
    check_unit("default_metallic", spec.default_metallic)?;
    check_unit("default_occlusion", spec.default_occlusion)?;
    check_range(
        "normal_strength",
        spec.normal_strength,
        true,
        MAX_NORMAL_STRENGTH,
    )?;
    check_unit("ao_strength", spec.ao_strength)?;

    let expected = spec.width * spec.height;
    for (idx, layer) in spec.layers.iter().enumerate() {
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(PbrTextureBridgeError::InvalidParameter {
                field: "layers.opacity",
                reason: format!(
                    "layer {idx} ({:?}) opacity {} must be finite and in [0, 1]",
                    layer.name, layer.opacity
                ),
            });
        }
        if layer.pixels.len() != expected {
            return Err(PbrTextureBridgeError::InvalidParameter {
                field: "layers.pixels",
                reason: format!(
                    "layer {idx} ({:?}) pixel count {} does not match {}x{} ({expected})",
                    layer.name,
                    layer.pixels.len(),
                    spec.width,
                    spec.height
                ),
            });
        }
        for (px_idx, px) in layer.pixels.iter().enumerate() {
            for (ch, &v) in px.iter().enumerate() {
                if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                    return Err(PbrTextureBridgeError::InvalidParameter {
                        field: "layers.pixels",
                        reason: format!(
                            "layer {idx} ({:?}) pixel {px_idx} channel {ch} = {v} must be finite and in [0, 1]",
                            layer.name
                        ),
                    });
                }
            }
            if layer.channel == PbrLayerChannel::Normal && px[3] > 0.0 {
                let nx = px[0] * 2.0 - 1.0;
                let ny = px[1] * 2.0 - 1.0;
                let nz = px[2] * 2.0 - 1.0;
                if nx * nx + ny * ny + nz * nz < 1e-8 {
                    return Err(PbrTextureBridgeError::InvalidParameter {
                        field: "layers.normal",
                        reason: format!(
                            "layer {idx} ({:?}) pixel {px_idx} encodes a degenerate zero-length normal",
                            layer.name
                        ),
                    });
                }
            }
        }
        if let Some(mask) = layer.mask.as_deref() {
            check_pixel_buffer_unit("layers.mask", idx, &layer.name, expected, mask)?;
        }
        if let Some(r) = layer.roughness
            && (!r.is_finite() || !(0.0..=1.0).contains(&r))
        {
            return Err(PbrTextureBridgeError::InvalidParameter {
                field: "layers.roughness",
                reason: format!(
                    "layer {idx} ({:?}) roughness {r} must be finite and in [0, 1]",
                    layer.name
                ),
            });
        }
        if let Some(m) = layer.metallic
            && (!m.is_finite() || !(0.0..=1.0).contains(&m))
        {
            return Err(PbrTextureBridgeError::InvalidParameter {
                field: "layers.metallic",
                reason: format!(
                    "layer {idx} ({:?}) metallic {m} must be finite and in [0, 1]",
                    layer.name
                ),
            });
        }
        if let Some(rm) = layer.roughness_map.as_deref() {
            check_pixel_buffer_unit("layers.roughness_map", idx, &layer.name, expected, rm)?;
        }
        if let Some(mm) = layer.metallic_map.as_deref() {
            check_pixel_buffer_unit("layers.metallic_map", idx, &layer.name, expected, mm)?;
        }
    }
    Ok(())
}

fn scalar_from_rgba(px: [f32; 4]) -> f32 {
    if px[0] == px[1] && px[1] == px[2] {
        px[0].clamp(0.0, 1.0)
    } else {
        (0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).clamp(0.0, 1.0)
    }
}

fn composite_scalar_channel(dst: f32, src: f32, mode: RasterBlendMode, weight: f32) -> f32 {
    if weight <= 0.0 {
        return dst;
    }
    let blended = mode.channel()(dst.clamp(0.0, 1.0), src.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    (dst * (1.0 - weight) + blended * weight).clamp(0.0, 1.0)
}

fn height_to_tangent_normals(
    width: usize,
    height: usize,
    h: &[f32],
    strength: f32,
) -> Vec<[f32; 3]> {
    let at = |x: usize, y: usize| h[y * width + x];
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let (yu, yd) = ((y + height - 1) % height, (y + 1) % height);
        for x in 0..width {
            let (xl, xr) = ((x + width - 1) % width, (x + 1) % width);
            let dx = (at(xr, y) - at(xl, y)) * 0.5 * strength;
            // Image rows grow downward; +Y in tangent space points up the texture.
            let dy = (at(x, yu) - at(x, yd)) * 0.5 * strength;
            let (nx, ny, nz) = (-dx, -dy, 1.0_f32);
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            out.push([nx / len, ny / len, nz / len]);
        }
    }
    out
}

fn normalize_tangent_normal(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-6 || !len.is_finite() {
        fallback
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn composite_tangent_normal(
    dst: [f32; 3],
    src_encoded: [f32; 4],
    mode: RasterBlendMode,
    weight: f32,
) -> [f32; 3] {
    if weight <= 0.0 {
        return dst;
    }
    let sn = normalize_tangent_normal(
        [
            src_encoded[0] * 2.0 - 1.0,
            src_encoded[1] * 2.0 - 1.0,
            src_encoded[2] * 2.0 - 1.0,
        ],
        [0.0, 0.0, 1.0],
    );
    if mode == RasterBlendMode::Normal {
        let mixed = [
            dst[0] * (1.0 - weight) + sn[0] * weight,
            dst[1] * (1.0 - weight) + sn[1] * weight,
            dst[2] * (1.0 - weight) + sn[2] * weight,
        ];
        return normalize_tangent_normal(mixed, sn);
    }
    let mut blended_vec = [0.0_f32; 3];
    for c in 0..3 {
        let d01 = (dst[c] * 0.5 + 0.5).clamp(0.0, 1.0);
        let s01 = (sn[c] * 0.5 + 0.5).clamp(0.0, 1.0);
        let b01 = mode.channel()(d01, s01).clamp(0.0, 1.0);
        let out01 = (d01 * (1.0 - weight) + b01 * weight).clamp(0.0, 1.0);
        blended_vec[c] = out01 * 2.0 - 1.0;
    }
    normalize_tangent_normal(blended_vec, sn)
}

fn encode_tangent_normals(normals: &[[f32; 3]]) -> Vec<[u8; 4]> {
    normals
        .iter()
        .map(|&[nx, ny, nz]| {
            let enc = |c: f32| unit_u8(c * 0.5 + 0.5);
            [enc(nx), enc(ny), enc(nz), 255]
        })
        .collect()
}

fn raster_blend_mode_str(mode: RasterBlendMode) -> &'static str {
    match mode {
        RasterBlendMode::Normal => "normal",
        RasterBlendMode::Multiply => "multiply",
        RasterBlendMode::Screen => "screen",
        RasterBlendMode::Overlay => "overlay",
        RasterBlendMode::Darken => "darken",
        RasterBlendMode::Lighten => "lighten",
        RasterBlendMode::ColorDodge => "color_dodge",
        RasterBlendMode::ColorBurn => "color_burn",
        RasterBlendMode::HardLight => "hard_light",
        RasterBlendMode::SoftLight => "soft_light",
        RasterBlendMode::Difference => "difference",
        RasterBlendMode::Exclusion => "exclusion",
    }
}

fn build_layers_manifest(
    spec: &PbrLayersBridgeSpec,
    baked: &[BakedMap],
    stats: &PbrChannelStats,
    prefix: &str,
) -> Result<String, PbrTextureBridgeError> {
    let maps = baked
        .iter()
        .map(|m| {
            let v = obj(vec![
                ("file", jstr(m.kind.file_name())),
                ("uri", jstr(&map_uri(prefix, m.kind))),
                (
                    "color_space",
                    jstr(if m.kind.is_srgb() { "srgb" } else { "linear" }),
                ),
                ("channels", jstr(m.kind.channel_layout())),
                ("png_bytes", jint(m.png.len())),
                ("png_sha256", jstr(&m.png_sha256)),
                ("pixel_sha256", jstr(&m.pixel_sha256)),
                (
                    "mips",
                    obj(vec![
                        ("levels", jint(m.mip.level_count)),
                        ("total_bytes", jint(m.mip.total_bytes)),
                        ("chain_sha256", jstr(&m.mip.chain_sha256)),
                        ("filter", jstr("box")),
                        ("wrap", jstr("repeat")),
                        (
                            "tail_rgba",
                            JsonValue::Array(
                                m.mip
                                    .tail_rgba
                                    .iter()
                                    .map(|&c| jint(usize::from(c)))
                                    .collect(),
                            ),
                        ),
                    ]),
                ),
            ]);
            (m.kind.as_str().to_owned(), v)
        })
        .collect::<BTreeMap<_, _>>();

    let layers = spec
        .layers
        .iter()
        .map(|l| {
            obj(vec![
                ("name", jstr(&l.name)),
                ("visible", JsonValue::Bool(l.visible)),
                ("opacity", jf(f64::from(l.opacity))),
                ("blend", jstr(raster_blend_mode_str(l.blend_mode))),
                ("channel", jstr(l.channel.as_str())),
            ])
        })
        .collect();

    let visible_layers = spec.layers.iter().filter(|l| l.visible).count();
    let mut authoring = vec![
        ("source", jstr("painted_layers")),
        ("layer_count", jint(spec.layers.len())),
        ("visible_layer_count", jint(visible_layers)),
        ("default_roughness", jf(f64::from(spec.default_roughness))),
        ("default_metallic", jf(f64::from(spec.default_metallic))),
        ("default_occlusion", jf(f64::from(spec.default_occlusion))),
        ("normal_strength", jf(f64::from(spec.normal_strength))),
        ("ao_strength", jf(f64::from(spec.ao_strength))),
    ];
    if let Some(rgb) = spec.default_albedo {
        authoring.push(("default_albedo", jrgb(rgb)));
    }

    let doc = obj(vec![
        ("schema", jstr(MANIFEST_SCHEMA)),
        ("material_name", jstr(&spec.material_name)),
        ("width", jint(spec.width)),
        ("height", jint(spec.height)),
        ("maps", JsonValue::Object(maps)),
        (
            "lookdev_material",
            obj(vec![
                ("model", jstr("metallic_roughness")),
                (
                    "base_color_texture",
                    jstr(&map_uri(prefix, PbrMapKind::Albedo)),
                ),
                ("normal_texture", jstr(&map_uri(prefix, PbrMapKind::Normal))),
                ("occlusion_texture", jstr(&map_uri(prefix, PbrMapKind::Orm))),
                ("occlusion_channel", jstr("r")),
                (
                    "metallic_roughness_texture",
                    jstr(&map_uri(prefix, PbrMapKind::Orm)),
                ),
                ("roughness_channel", jstr("g")),
                ("metallic_channel", jstr("b")),
                ("normal_convention", jstr("opengl_+y")),
            ]),
        ),
        ("layers", JsonValue::Array(layers)),
        ("authoring", obj(authoring)),
        (
            "stats",
            obj(vec![
                (
                    "mean_albedo",
                    JsonValue::Array(stats.mean_albedo.iter().map(|&c| jf(c)).collect()),
                ),
                ("mean_roughness", jf(stats.mean_roughness)),
                ("min_roughness", jf(stats.min_roughness)),
                ("max_roughness", jf(stats.max_roughness)),
                ("mean_metallic", jf(stats.mean_metallic)),
                ("max_metallic", jf(stats.max_metallic)),
                ("mean_occlusion", jf(stats.mean_occlusion)),
                ("min_occlusion", jf(stats.min_occlusion)),
                ("wear_coverage", jf(stats.wear_coverage)),
            ]),
        ),
    ]);
    to_json_canonical(&doc).map_err(|e| PbrTextureBridgeError::Manifest(format!("{e:?}")))
}

/// Composites painted image layers and PBR channels in bottom-to-top order, then bakes,
/// channel-packs, writes, and registers a Lookdev PBR material set.
///
/// This is the additive live-document entry point corresponding to [`run_pbr_texture_bridge`].
/// Visible layers are composited strictly in `spec.layers` order (index 0 at bottom), respecting
/// layer visibility, opacity, per-pixel masks, W3C blend modes, and channel assignment so painted
/// edits land exclusively in the map(s) targeted by each layer.
pub fn run_pbr_texture_bridge_from_layers(
    spec: &PbrLayersBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<PbrTextureBridgeReport, PbrTextureBridgeError> {
    validate_layers_spec(spec)?;
    let (width, height) = (spec.width, spec.height);
    let n = width * height;
    let prefix = material_uri_prefix(&spec.material_name);
    check_graph(db, &prefix)?;

    // Composite visible layers in bottom-to-top order into each PBR channel.
    let initial_albedo = match spec.default_albedo {
        Some([r, g, b]) => [r, g, b, 1.0],
        None => [0.0; 4],
    };
    let mut albedo_premul = vec![initial_albedo; n];
    let mut roughness = vec![spec.default_roughness; n];
    let mut metallic = vec![spec.default_metallic; n];
    let mut ao = vec![spec.default_occlusion; n];
    let mut height_field = vec![0.0_f32; n];
    let mut has_height = false;

    for layer in &spec.layers {
        if !layer.visible || layer.opacity <= 0.0 {
            continue;
        }
        let mask_slice = layer.mask.as_deref();
        match layer.channel {
            PbrLayerChannel::Material => {
                let rough_map = layer.roughness_map.as_deref();
                let metal_map = layer.metallic_map.as_deref();
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let coverage = (layer.opacity * mask_cov).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let px = layer.pixels[i];
                    let src_premul = [px[0] * px[3], px[1] * px[3], px[2] * px[3], px[3]];
                    albedo_premul[i] =
                        composite_pixel(albedo_premul[i], src_premul, layer.blend_mode, coverage);
                    let weight = (coverage * px[3]).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        if let Some(r) = rough_map.map(|m| m[i]).or(layer.roughness) {
                            roughness[i] = composite_scalar_channel(
                                roughness[i],
                                r,
                                RasterBlendMode::Normal,
                                weight,
                            );
                        }
                        if let Some(m) = metal_map.map(|m| m[i]).or(layer.metallic) {
                            metallic[i] = composite_scalar_channel(
                                metallic[i],
                                m,
                                RasterBlendMode::Normal,
                                weight,
                            );
                        }
                    }
                }
            }
            PbrLayerChannel::Albedo => {
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let coverage = (layer.opacity * mask_cov).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let px = layer.pixels[i];
                    let src_premul = [px[0] * px[3], px[1] * px[3], px[2] * px[3], px[3]];
                    albedo_premul[i] =
                        composite_pixel(albedo_premul[i], src_premul, layer.blend_mode, coverage);
                }
            }
            PbrLayerChannel::Roughness => {
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let px = layer.pixels[i];
                    let weight = (layer.opacity * mask_cov * px[3]).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        roughness[i] = composite_scalar_channel(
                            roughness[i],
                            scalar_from_rgba(px),
                            layer.blend_mode,
                            weight,
                        );
                    }
                }
            }
            PbrLayerChannel::Metallic => {
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let px = layer.pixels[i];
                    let weight = (layer.opacity * mask_cov * px[3]).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        metallic[i] = composite_scalar_channel(
                            metallic[i],
                            scalar_from_rgba(px),
                            layer.blend_mode,
                            weight,
                        );
                    }
                }
            }
            PbrLayerChannel::Occlusion => {
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let px = layer.pixels[i];
                    let weight = (layer.opacity * mask_cov * px[3]).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        ao[i] = composite_scalar_channel(
                            ao[i],
                            scalar_from_rgba(px),
                            layer.blend_mode,
                            weight,
                        );
                    }
                }
            }
            PbrLayerChannel::Height => {
                has_height = true;
                for i in 0..n {
                    let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
                    let px = layer.pixels[i];
                    let weight = (layer.opacity * mask_cov * px[3]).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        height_field[i] = composite_scalar_channel(
                            height_field[i],
                            scalar_from_rgba(px),
                            layer.blend_mode,
                            weight,
                        );
                    }
                }
            }
            PbrLayerChannel::Normal => {
                // Composited after height-derived normals are built below.
            }
        }
    }

    let mut normals = if has_height {
        height_to_tangent_normals(width, height, &height_field, spec.normal_strength)
    } else {
        vec![[0.0_f32, 0.0, 1.0]; n]
    };

    for layer in &spec.layers {
        if !layer.visible || layer.opacity <= 0.0 || layer.channel != PbrLayerChannel::Normal {
            continue;
        }
        let mask_slice = layer.mask.as_deref();
        for i in 0..n {
            let mask_cov = mask_slice.map_or(1.0, |m| m[i]);
            let px = layer.pixels[i];
            let weight = (layer.opacity * mask_cov * px[3]).clamp(0.0, 1.0);
            if weight > 0.0 {
                normals[i] = composite_tangent_normal(normals[i], px, layer.blend_mode, weight);
            }
        }
    }

    let albedo_straight: Vec<[f32; 4]> = albedo_premul
        .into_iter()
        .map(|px| {
            let a = px[3].clamp(0.0, 1.0);
            if a <= 1e-7 {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                [
                    (px[0] / a).clamp(0.0, 1.0),
                    (px[1] / a).clamp(0.0, 1.0),
                    (px[2] / a).clamp(0.0, 1.0),
                    a,
                ]
            }
        })
        .collect();

    let flat = FlattenedPbrMap {
        width,
        height,
        albedo: albedo_straight,
        roughness,
        metallic,
    };
    if flat
        .albedo
        .iter()
        .flatten()
        .chain(&flat.roughness)
        .chain(&flat.metallic)
        .chain(&ao)
        .chain(normals.iter().flatten())
        .any(|v| !v.is_finite())
    {
        return Err(PbrTextureBridgeError::Stack(
            "composited PBR map has a non-finite channel".to_owned(),
        ));
    }

    let stats = channel_stats(&flat, &ao, spec.ao_strength, &[]);

    // Bake and channel-pack in memory.
    let baked = [
        bake_map(PbrMapKind::Albedo, width, height, &albedo_pixels(&flat))?,
        bake_map(
            PbrMapKind::Normal,
            width,
            height,
            &encode_tangent_normals(&normals),
        )?,
        bake_map(
            PbrMapKind::Orm,
            width,
            height,
            &orm_pixels(&flat, &ao, spec.ao_strength),
        )?,
    ];
    let manifest_json = build_layers_manifest(spec, &baked, &stats, &prefix)?;
    let manifest_sha256 = sha256_hex(manifest_json.as_bytes());

    // Write files atomically (manifest last).
    let material_dir = out_dir.join(&spec.material_name);
    prepare_material_dir(out_dir, &material_dir)?;
    let manifest_path = material_dir.join(MANIFEST_FILE_NAME);
    let mut files: Vec<(PathBuf, &[u8])> = baked
        .iter()
        .map(|map| (material_dir.join(map.kind.file_name()), map.png.as_slice()))
        .collect();
    files.push((manifest_path.clone(), manifest_json.as_bytes()));
    write_files_atomically(&files)?;

    // Register in the asset database.
    let mut maps = Vec::with_capacity(baked.len());
    for map in baked {
        let uri = map_uri(&prefix, map.kind);
        let meta: BTreeMap<String, String> = [
            ("channels", map.kind.channel_layout().to_owned()),
            (
                "color_space",
                if map.kind.is_srgb() { "srgb" } else { "linear" }.to_owned(),
            ),
            ("format", "png".to_owned()),
            ("height", height.to_string()),
            ("map", map.kind.as_str().to_owned()),
            ("material_name", spec.material_name.clone()),
            ("mip_chain_sha256", map.mip.chain_sha256.clone()),
            ("mip_levels", map.mip.level_count.to_string()),
            ("sha256", map.png_sha256.clone()),
            ("width", width.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let asset_id = db.upsert(uri.clone(), AssetKind::Texture, map.png.clone(), meta);
        maps.push(PbrMapArtifact {
            kind: map.kind,
            file_name: map.kind.file_name().to_owned(),
            path: material_dir.join(map.kind.file_name()),
            uri,
            asset_id,
            width,
            height,
            png: map.png,
            png_sha256: map.png_sha256,
            pixel_sha256: map.pixel_sha256,
            mip: map.mip,
        });
    }
    let manifest_uri = format!("{prefix}/{MANIFEST_FILE_NAME}");
    let manifest_meta: BTreeMap<String, String> = [
        ("format", "json".to_owned()),
        ("material_name", spec.material_name.clone()),
        ("schema", MANIFEST_SCHEMA.to_owned()),
        ("sha256", manifest_sha256.clone()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let manifest_asset_id = db.upsert(
        manifest_uri.clone(),
        AssetKind::Material,
        manifest_json.as_bytes().to_vec(),
        manifest_meta,
    );
    for map in &maps {
        db.add_dependency(manifest_asset_id, map.asset_id)
            .map_err(|e| {
                PbrTextureBridgeError::AssetDb(format!("{} -> {}: {e}", manifest_uri, map.uri))
            })?;
    }

    Ok(PbrTextureBridgeReport {
        material_name: spec.material_name.clone(),
        width,
        height,
        material_dir,
        layer_names: spec.layers.iter().map(|l| l.name.clone()).collect(),
        maps,
        stats,
        manifest_json,
        manifest_sha256,
        manifest_path,
        manifest_uri,
        manifest_asset_id,
    })
}
