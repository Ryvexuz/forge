//! Adapts painted image layers from a live [`ImageDocument`] (or 64x64 Habit
//! [`TexturePaintCanvas`]) into [`PbrLayersBridgeSpec`] for the PBR texture bridge.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use asset_db::AssetDb;
use raster::mask::Mask;
use raster::tile::{TILE_SIZE, TileStore};

use crate::pbr_texture_bridge::{
    PaintedPbrLayer, PbrLayerChannel, PbrLayersBridgeSpec, PbrTextureBridgeError,
    PbrTextureBridgeReport, run_pbr_texture_bridge_from_layers, validate_layers_spec,
};
use crate::studio_shell::image_doc::premul_linear_to_straight_linear;
use crate::studio_shell::{
    ImageDocError, ImageDocument, StudioInteractiveState, TexturePaintCanvas,
};

/// Errors produced when adapting a live image document into the PBR texture bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum PbrLayersAdapterError {
    /// The live document could not be extracted into a valid PBR layer stack.
    InvalidDocument(String),
    /// A configured channel override references a layer index outside the document.
    InvalidLayerIndex { index: usize, layer_count: usize },
    /// An underlying `ImageDocument` conversion failed.
    ImageDoc(ImageDocError),
    /// The PBR texture bridge rejected the inputs or failed during bake/write/registration.
    Bridge(PbrTextureBridgeError),
}

impl fmt::Display for PbrLayersAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDocument(msg) => write!(f, "invalid image document: {msg}"),
            Self::InvalidLayerIndex { index, layer_count } => write!(
                f,
                "channel override references layer index {index}, but document has {layer_count} layer(s)"
            ),
            Self::ImageDoc(err) => write!(f, "image document error: {err}"),
            Self::Bridge(err) => write!(f, "PBR texture bridge error: {err}"),
        }
    }
}

impl std::error::Error for PbrLayersAdapterError {}

impl From<ImageDocError> for PbrLayersAdapterError {
    fn from(value: ImageDocError) -> Self {
        Self::ImageDoc(value)
    }
}

impl From<PbrTextureBridgeError> for PbrLayersAdapterError {
    fn from(value: PbrTextureBridgeError) -> Self {
        Self::Bridge(value)
    }
}

/// Configuration controlling how live [`ImageDocument`] layers are extracted into a
/// [`PbrLayersBridgeSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct PbrLayerExtractConfig {
    /// Material name used for output paths and `AssetDb` URIs.
    pub material_name: String,
    /// When `true` (default), layer names such as `"Albedo"`, `"Normal"`, `"Roughness"`,
    /// `"Metallic"`, `"Height"`, `"AO"`, or `"Occlusion"` infer their target PBR channel
    /// unless explicitly overridden in [`Self::channel_overrides`].
    pub infer_channels_from_names: bool,
    /// Explicit per-layer PBR channel assignments keyed by layer index (`0` = bottom).
    /// Takes precedence over name inference.
    pub channel_overrides: BTreeMap<usize, PbrLayerChannel>,
    /// Optional opaque linear fallback albedo beneath transparent layers (`None` = transparent).
    pub default_albedo: Option<[f32; 3]>,
    /// Fallback roughness in `[0.0, 1.0]` before any layer writes roughness.
    pub default_roughness: f32,
    /// Fallback metallic in `[0.0, 1.0]` before any layer writes metallic.
    pub default_metallic: f32,
    /// Fallback ambient occlusion in `[0.0, 1.0]` before any layer writes occlusion.
    pub default_occlusion: f32,
    /// Height scale for tangent-space normals derived from `Height` layers.
    pub normal_strength: f32,
    /// How strongly occlusion darkens the ORM red channel (`0.0..=1.0`).
    pub ao_strength: f32,
}

impl Default for PbrLayerExtractConfig {
    fn default() -> Self {
        Self {
            material_name: "painted_material".to_owned(),
            infer_channels_from_names: true,
            channel_overrides: BTreeMap::new(),
            default_albedo: None,
            default_roughness: 0.55,
            default_metallic: 0.05,
            default_occlusion: 1.0,
            normal_strength: 2.0,
            ao_strength: 1.0,
        }
    }
}

impl PbrLayerExtractConfig {
    /// Creates an extraction config for `material_name` with standard defaults.
    #[must_use]
    pub fn new(material_name: impl Into<String>) -> Self {
        Self {
            material_name: material_name.into(),
            ..Self::default()
        }
    }

    /// Assigns an explicit PBR channel to layer `index` (bottom = `0`).
    #[allow(dead_code)]
    #[must_use]
    pub fn with_layer_channel(mut self, index: usize, channel: PbrLayerChannel) -> Self {
        self.channel_overrides.insert(index, channel);
        self
    }

    /// Resolve explicit assignments by bottom-up index, even for duplicate names.
    pub(crate) fn assignment(&self, index: usize, name: &str) -> (PbrLayerChannel, &'static str) {
        if let Some(&channel) = self.channel_overrides.get(&index) {
            return (channel, "explicit");
        }
        if self.infer_channels_from_names {
            let channel = infer_layer_channel(name);
            if channel != PbrLayerChannel::Material {
                return (channel, "inferred");
            }
        }
        (PbrLayerChannel::Material, "default")
    }
}

/// RGB transfer of the paint input. Mask and opacity are always linear.
pub(crate) fn is_color_layer(channel: PbrLayerChannel) -> bool {
    matches!(channel, PbrLayerChannel::Material | PbrLayerChannel::Albedo)
}

fn matches_channel_token(lower: &str, token: &str) -> bool {
    lower == token
        || lower
            .strip_prefix(token)
            .is_some_and(|rest| rest.starts_with([':', '_', '-', ' ', '.']))
}

/// Infers a [`PbrLayerChannel`] from a layer name using standard PBR naming tokens.
///
/// Unrecognized layer names (such as `"Base"`, `"Paint"`, or `"Highlights"`) map to
/// [`PbrLayerChannel::Material`].
#[must_use]
pub fn infer_layer_channel(name: &str) -> PbrLayerChannel {
    let lower = name.trim().to_ascii_lowercase();
    if [
        "albedo",
        "base_color",
        "basecolor",
        "base-color",
        "diffuse",
        "color",
    ]
    .iter()
    .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Albedo;
    }
    if ["normal", "normals", "normal_map", "normalmap"]
        .iter()
        .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Normal;
    }
    if ["roughness", "rough"]
        .iter()
        .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Roughness;
    }
    if ["metallic", "metalness", "metal"]
        .iter()
        .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Metallic;
    }
    if ["height", "bump", "displacement"]
        .iter()
        .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Height;
    }
    if ["ao", "occlusion", "ambient_occlusion", "ambientocclusion"]
        .iter()
        .any(|t| matches_channel_token(&lower, t))
    {
        return PbrLayerChannel::Occlusion;
    }
    PbrLayerChannel::Material
}

/// Exact inverse of `studio_shell::image_doc::srgb_u8_to_linear` in `[0.0, 1.0]`.
///
/// `ImageDocument` stores painted RGBA8 values in linear premultiplied tiles. For non-color
/// PBR data channels (`Normal`, `Roughness`, `Metallic`, `Height`, `Occlusion`), reversing
/// the sRGB transfer recovers the exact `[0, 1]` byte-normalized value painted by the user.
#[inline]
fn linear_to_srgb_unit(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        (c * 12.92).clamp(0.0, 1.0)
    } else {
        (1.055 * c.powf(1.0 / 2.4) - 0.055).clamp(0.0, 1.0)
    }
}

fn extract_layer_pixels(
    store: &TileStore,
    width: usize,
    height: usize,
    channel: PbrLayerChannel,
) -> Vec<[f32; 4]> {
    let mut out = vec![[0.0_f32; 4]; width * height];
    let decode_data_channel = !is_color_layer(channel);
    let tiles_x = width.div_ceil(TILE_SIZE);
    let tiles_y = height.div_ceil(TILE_SIZE);
    for ty in 0..tiles_y {
        let y0 = ty * TILE_SIZE;
        let max_ly = TILE_SIZE.min(height - y0);
        for tx in 0..tiles_x {
            let Some(tile) = store.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let pixels = tile.pixels();
            let x0 = tx * TILE_SIZE;
            let max_lx = TILE_SIZE.min(width - x0);
            for ly in 0..max_ly {
                let src_row = ly * TILE_SIZE;
                let dst_row = (y0 + ly) * width + x0;
                for lx in 0..max_lx {
                    let straight = premul_linear_to_straight_linear(pixels[src_row + lx]);
                    if decode_data_channel {
                        out[dst_row + lx] = if straight[3] <= 0.0 {
                            [0.0; 4]
                        } else {
                            [
                                linear_to_srgb_unit(straight[0]),
                                linear_to_srgb_unit(straight[1]),
                                linear_to_srgb_unit(straight[2]),
                                straight[3],
                            ]
                        };
                    } else {
                        out[dst_row + lx] = straight;
                    }
                }
            }
        }
    }
    out
}

fn extract_layer_mask(mask: &Mask, width: usize, height: usize) -> Vec<f32> {
    let mut out = vec![0.0_f32; width * height];
    let tiles_x = width.div_ceil(TILE_SIZE);
    let tiles_y = height.div_ceil(TILE_SIZE);
    for ty in 0..tiles_y {
        let y0 = ty * TILE_SIZE;
        let max_ly = TILE_SIZE.min(height - y0);
        for tx in 0..tiles_x {
            let Some(values) = mask.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let x0 = tx * TILE_SIZE;
            let max_lx = TILE_SIZE.min(width - x0);
            for ly in 0..max_ly {
                let src_row = ly * TILE_SIZE;
                let dst_row = (y0 + ly) * width + x0;
                out[dst_row..dst_row + max_lx].copy_from_slice(&values[src_row..src_row + max_lx]);
            }
        }
    }
    out
}

/// Extracts all layers, masks, blend modes, visibility, opacity, and PBR channel assignments
/// from a live [`ImageDocument`] into a validated [`PbrLayersBridgeSpec`].
pub fn extract_pbr_layers_spec(
    doc: &ImageDocument,
    config: &PbrLayerExtractConfig,
) -> Result<PbrLayersBridgeSpec, PbrLayersAdapterError> {
    let width = doc.width() as usize;
    let height = doc.height() as usize;
    if width == 0 || height == 0 {
        return Err(PbrLayersAdapterError::InvalidDocument(format!(
            "document dimensions must be non-zero, got {width}x{height}"
        )));
    }
    let layer_count = doc.layer_count();
    if layer_count == 0 {
        return Err(PbrLayersAdapterError::InvalidDocument(
            "document contains no layers".to_owned(),
        ));
    }
    for &idx in config.channel_overrides.keys() {
        if idx >= layer_count {
            return Err(PbrLayersAdapterError::InvalidLayerIndex {
                index: idx,
                layer_count,
            });
        }
    }

    let mut layers = Vec::with_capacity(layer_count);
    for (idx, layer) in doc.layers().iter().enumerate() {
        let (channel, _) = config.assignment(idx, &layer.name);
        let pixels = extract_layer_pixels(&layer.tiles, width, height, channel);
        let mask = layer
            .mask
            .as_ref()
            .map(|m| extract_layer_mask(m, width, height));
        let (roughness, metallic) = if channel == PbrLayerChannel::Material {
            (Some(layer.default_roughness), Some(layer.default_metallic))
        } else {
            (None, None)
        };
        layers.push(PaintedPbrLayer {
            name: layer.name.clone(),
            visible: layer.visible,
            opacity: layer.opacity,
            blend_mode: layer.blend_mode,
            channel,
            pixels,
            mask,
            roughness,
            metallic,
            roughness_map: None,
            metallic_map: None,
        });
    }

    let spec = PbrLayersBridgeSpec {
        material_name: config.material_name.clone(),
        width,
        height,
        layers,
        default_albedo: config.default_albedo,
        default_roughness: config.default_roughness,
        default_metallic: config.default_metallic,
        default_occlusion: config.default_occlusion,
        normal_strength: config.normal_strength,
        ao_strength: config.ao_strength,
    };
    validate_layers_spec(&spec)?;
    Ok(spec)
}

/// Extracts layers from a live [`ImageDocument`] and runs the PBR texture bridge to bake
/// `albedo.png`, `normal.png`, `orm.png`, and `material_set.json`.
#[allow(dead_code)]
pub fn run_pbr_layers_from_document(
    doc: &ImageDocument,
    config: &PbrLayerExtractConfig,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<PbrTextureBridgeReport, PbrLayersAdapterError> {
    let spec = extract_pbr_layers_spec(doc, config)?;
    Ok(run_pbr_texture_bridge_from_layers(&spec, out_dir, db)?)
}

/// Adapts a 64x64 Habit [`TexturePaintCanvas`] into a validated [`PbrLayersBridgeSpec`].
pub fn extract_pbr_layers_spec_from_canvas(
    canvas: &TexturePaintCanvas,
    config: &PbrLayerExtractConfig,
) -> Result<PbrLayersBridgeSpec, PbrLayersAdapterError> {
    let doc = ImageDocument::from_habit_canvas(canvas)?;
    extract_pbr_layers_spec(&doc, config)
}

/// Extracts the authored layers independently of editor visibility. Only a
/// project with no layer source bakes the 64x64 [`TexturePaintCanvas`].
pub fn extract_pbr_layers_spec_from_interactive(
    state: &StudioInteractiveState,
    config: &PbrLayerExtractConfig,
) -> Result<PbrLayersBridgeSpec, PbrLayersAdapterError> {
    match state.editable_image_doc() {
        Some(doc) => extract_pbr_layers_spec(doc, config),
        None => extract_pbr_layers_spec_from_canvas(&state.paint, config),
    }
}

/// Runs the PBR texture bridge directly from the live [`StudioInteractiveState`].
#[allow(dead_code)]
pub fn run_pbr_layers_from_interactive(
    state: &StudioInteractiveState,
    config: &PbrLayerExtractConfig,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<PbrTextureBridgeReport, PbrLayersAdapterError> {
    let spec = extract_pbr_layers_spec_from_interactive(state, config)?;
    Ok(run_pbr_texture_bridge_from_layers(&spec, out_dir, db)?)
}
