//! Multi-layer Image & PBR Studio document backed by `raster`, `brush-engine`,
//! and `texture-author`, with 64×64 Habit `TexturePaintCanvas` compatibility and
//! `live_viewport` synchronization.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use editor_shell::viewport_state::ViewportInspectorState;
use raster::brush_engine::lag::{LagError, LagRecorder, LagSample, LagStats};
use raster::brush_engine::tiles::{
    DEFAULT_TILE_SIZE, DirtyTiles, TileCoord, TileError as BrushTileError, TileRect,
};
use raster::layer::{BlendMode, Document, Layer, LayerError, composite_document};
use raster::mask::{Mask, MaskError};
use raster::paint::{
    BrushOptions, PaintChange, PaintError, StrokeStabilizer, StylusDab, smudge_tiles,
    stabilize_points, stamp_tilt_dabs, stamp_tilt_dabs_clipped,
};
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileError, TileStore};
use texture_author::export::{WearMaps, decode_wear_bundle};
use texture_author::{
    BakeError, BakeOptions, BakeResult, BlendMode as PbrBlendMode, ExportError, ExportManifest,
    FlattenedPbrMap, MaterialStack, MeshSurface, MeshTriangle, MeshVertex, PbrLayer,
    SmartWearParams, StackError, Vec2, Vec3, bake_high_to_low, export_wear_bundle,
    linear_to_srgb_u8,
};
use window_input::pen::PenSample;

use crate::live_viewport::{LiveViewportEngine, add_wear_material};
use crate::modes_ui::UiRect;
use crate::pen_input::{PaintedSample, painted_sample_to_lag, pen_sample_to_stylus_dab};
use crate::session::fnv1a64;
use crate::studio_shell::TexturePaintCanvas;

const DEFAULT_MAX_UNDO: usize = 64;
const DEFAULT_PBR_MAX_DIM: usize = 4096;

/// Default studio showcase object IDs (`StudioFloor`, `SkinBust`, `ClothBanner`)
/// used when syncing an authored PBR material into [`LiveViewportEngine`].
pub const DEFAULT_VIEWPORT_PBR_TARGETS: [u64; 3] = [1, 4, 5];

/// Errors produced by [`ImageDocument`] operations and PBR authoring/export.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageDocError {
    ZeroDimensions { width: u32, height: u32 },
    MissingLayer(usize),
    LastLayerProtected,
    InvalidOpacity(f32),
    InvalidPbrParameter(&'static str),
    InvalidMaskLength { expected: usize, actual: usize },
    NoActiveStroke,
    Layer(LayerError),
    Tile(TileError),
    Mask(MaskError),
    Paint(PaintError),
    BrushTile(BrushTileError),
    Bake(BakeError),
    Stack(StackError),
    Export(ExportError),
    TexturePaint(texture_author::PaintError),
    Io(String),
}

impl fmt::Display for ImageDocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions { width, height } => {
                write!(
                    f,
                    "image document dimensions must be non-zero: {width}x{height}"
                )
            }
            Self::MissingLayer(idx) => write!(f, "image layer index {idx} does not exist"),
            Self::LastLayerProtected => {
                f.write_str("cannot remove the final remaining layer from an image document")
            }
            Self::InvalidOpacity(v) => write!(f, "layer opacity {v} must be finite and in [0, 1]"),
            Self::InvalidPbrParameter(name) => write!(f, "invalid PBR authoring parameter: {name}"),
            Self::InvalidMaskLength { expected, actual } => {
                write!(
                    f,
                    "mask slice length {actual} does not match expected {expected}"
                )
            }
            Self::NoActiveStroke => f.write_str("no interactive stroke is currently active"),
            Self::Layer(e) => write!(f, "{e}"),
            Self::Tile(e) => write!(f, "{e}"),
            Self::Mask(e) => write!(f, "{e}"),
            Self::Paint(e) => write!(f, "{e}"),
            Self::BrushTile(e) => write!(f, "{e}"),
            Self::Bake(e) => write!(f, "{e}"),
            Self::Stack(e) => write!(f, "{e}"),
            Self::Export(e) => write!(f, "{e}"),
            Self::TexturePaint(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for ImageDocError {}

impl From<LayerError> for ImageDocError {
    fn from(value: LayerError) -> Self {
        Self::Layer(value)
    }
}

impl From<TileError> for ImageDocError {
    fn from(value: TileError) -> Self {
        Self::Tile(value)
    }
}

impl From<MaskError> for ImageDocError {
    fn from(value: MaskError) -> Self {
        Self::Mask(value)
    }
}

impl From<PaintError> for ImageDocError {
    fn from(value: PaintError) -> Self {
        Self::Paint(value)
    }
}

impl From<BrushTileError> for ImageDocError {
    fn from(value: BrushTileError) -> Self {
        Self::BrushTile(value)
    }
}

impl From<BakeError> for ImageDocError {
    fn from(value: BakeError) -> Self {
        Self::Bake(value)
    }
}

impl From<StackError> for ImageDocError {
    fn from(value: StackError) -> Self {
        Self::Stack(value)
    }
}

impl From<ExportError> for ImageDocError {
    fn from(value: ExportError) -> Self {
        Self::Export(value)
    }
}

impl From<texture_author::PaintError> for ImageDocError {
    fn from(value: texture_author::PaintError) -> Self {
        Self::TexturePaint(value)
    }
}

/// Converts one 8-bit sRGB channel to linear `[0, 1]`.
#[inline]
#[must_use]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts straight sRGB RGBA8 to linear premultiplied RGBA32F validated for `raster::tile::Tile`.
#[inline]
#[must_use]
pub fn rgba8_srgb_to_premul_linear(rgba: [u8; 4]) -> [f32; 4] {
    let a = (f32::from(rgba[3]) / 255.0).clamp(0.0, 1.0);
    if a == 0.0 {
        return [0.0; 4];
    }
    let r = (srgb_u8_to_linear(rgba[0]) * a).clamp(0.0, a);
    let g = (srgb_u8_to_linear(rgba[1]) * a).clamp(0.0, a);
    let b = (srgb_u8_to_linear(rgba[2]) * a).clamp(0.0, a);
    [r, g, b, a]
}

/// Converts linear premultiplied RGBA32F to straight linear RGBA32F.
#[inline]
#[must_use]
pub fn premul_linear_to_straight_linear(px: [f32; 4]) -> [f32; 4] {
    let a = px[3].clamp(0.0, 1.0);
    if a <= 1e-7 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [
        (px[0] / a).clamp(0.0, 1.0),
        (px[1] / a).clamp(0.0, 1.0),
        (px[2] / a).clamp(0.0, 1.0),
        a,
    ]
}

/// Converts linear premultiplied RGBA32F to straight sRGB RGBA8.
#[inline]
#[must_use]
pub fn premul_linear_to_rgba8_srgb(px: [f32; 4]) -> [u8; 4] {
    let straight = premul_linear_to_straight_linear(px);
    [
        linear_to_srgb_u8(straight[0]),
        linear_to_srgb_u8(straight[1]),
        linear_to_srgb_u8(straight[2]),
        (straight[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// One layer in a multi-layer [`ImageDocument`].
#[derive(Clone, Debug)]
pub struct ImageLayer {
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub tiles: TileStore,
    pub mask: Option<Mask>,
    pub default_roughness: f32,
    pub default_metallic: f32,
}

impl ImageLayer {
    /// Creates an empty transparent layer with validated opacity and PBR defaults.
    pub fn new(
        name: impl Into<String>,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> Result<Self, ImageDocError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(ImageDocError::InvalidOpacity(opacity));
        }
        Ok(Self {
            name: name.into(),
            visible: true,
            opacity,
            blend_mode,
            tiles: TileStore::new(),
            mask: None,
            default_roughness: 0.55,
            default_metallic: 0.05,
        })
    }

    /// Converts this layer into a `raster::layer::Layer` for W3C compositing.
    pub fn to_raster_layer(&self) -> Result<Layer, LayerError> {
        Layer::new(
            self.tiles.clone(),
            self.opacity,
            self.blend_mode,
            self.mask.clone(),
        )
    }
}

#[derive(Clone, Debug)]
struct TileRevision {
    layer: usize,
    tiles: BTreeMap<(i32, i32), Tile>,
}

impl TileRevision {
    fn swap(&mut self, layers: &mut [ImageLayer]) -> Option<PaintChange> {
        let layer = layers.get_mut(self.layer)?;
        for (&(tx, ty), saved) in &mut self.tiles {
            let current = layer.tiles.tile_at(tx, ty).cloned().unwrap_or_default();
            layer
                .tiles
                .write_tile(tx, ty, std::mem::replace(saved, current));
        }
        Some(PaintChange {
            layer: self.layer,
            tiles: self.tiles.keys().copied().collect(),
        })
    }
}

#[derive(Clone, Debug)]
struct ActiveStroke {
    layer: usize,
    colour: [f32; 4],
    options: BrushOptions,
    stabilizer: StrokeStabilizer,
    before_tiles: BTreeMap<(i32, i32), Tile>,
}

/// Multi-layer Image & PBR Studio document backed by `raster` W3C compositing,
/// `brush-engine` dirty-tile tracking & lag telemetry, and `texture-author` PBR export.
#[derive(Clone, Debug)]
pub struct ImageDocument {
    width: u32,
    height: u32,
    layers: Vec<ImageLayer>,
    dirty_tiles: DirtyTiles,
    lag_recorder: LagRecorder,
    undo_stack: VecDeque<TileRevision>,
    redo_stack: Vec<TileRevision>,
    max_undo: usize,
    active_stroke: Option<ActiveStroke>,
    stroke_count: u64,
}

impl ImageDocument {
    /// Creates an empty multi-layer document with a single `"Base"` `Normal` layer.
    pub fn new(width: u32, height: u32) -> Result<Self, ImageDocError> {
        if width == 0 || height == 0 {
            return Err(ImageDocError::ZeroDimensions { width, height });
        }
        let dirty_tiles = DirtyTiles::new(width as usize, height as usize, DEFAULT_TILE_SIZE)?;
        let base = ImageLayer::new("Base", BlendMode::Normal, 1.0)?;
        Ok(Self {
            width,
            height,
            layers: vec![base],
            dirty_tiles,
            lag_recorder: LagRecorder::new(),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_undo: DEFAULT_MAX_UNDO,
            active_stroke: None,
            stroke_count: 0,
        })
    }

    /// Creates a document with a solid sRGB RGBA8 background on layer 0 (`"Base"`).
    pub fn with_background_srgb(
        width: u32,
        height: u32,
        rgba: [u8; 4],
    ) -> Result<Self, ImageDocError> {
        let mut doc = Self::new(width, height)?;
        doc.fill_layer_srgb(0, rgba)?;
        Ok(doc)
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn layers(&self) -> &[ImageLayer] {
        &self.layers
    }

    #[must_use]
    pub fn layer(&self, index: usize) -> Option<&ImageLayer> {
        self.layers.get(index)
    }

    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    #[must_use]
    pub fn stroke_count(&self) -> u64 {
        self.stroke_count
    }

    /// Appends a new empty layer on top of the stack and returns its index.
    pub fn add_layer(
        &mut self,
        name: impl Into<String>,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> Result<usize, ImageDocError> {
        let layer = ImageLayer::new(name, blend_mode, opacity)?;
        self.layers.push(layer);
        Ok(self.layers.len() - 1)
    }

    /// Appends a new solid-filled layer with explicit PBR roughness/metallic defaults.
    pub fn add_solid_layer_srgb(
        &mut self,
        name: impl Into<String>,
        blend_mode: BlendMode,
        opacity: f32,
        rgba: [u8; 4],
        roughness: f32,
        metallic: f32,
    ) -> Result<usize, ImageDocError> {
        let idx = self.add_layer(name, blend_mode, opacity)?;
        self.set_layer_pbr_params(idx, roughness, metallic)?;
        self.fill_layer_srgb(idx, rgba)?;
        Ok(idx)
    }

    /// Removes a layer by index (protecting the last remaining layer).
    pub fn remove_layer(&mut self, index: usize) -> Result<ImageLayer, ImageDocError> {
        if index >= self.layers.len() {
            return Err(ImageDocError::MissingLayer(index));
        }
        if self.layers.len() <= 1 {
            return Err(ImageDocError::LastLayerProtected);
        }
        let removed = self.layers.remove(index);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.active_stroke = None;
        self.mark_all_dirty()?;
        Ok(removed)
    }

    /// Toggles a layer's visibility and marks the document dirty if changed.
    pub fn set_layer_visible(&mut self, index: usize, visible: bool) -> Result<(), ImageDocError> {
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        if layer.visible != visible {
            layer.visible = visible;
            self.mark_all_dirty()?;
        }
        Ok(())
    }

    /// Updates a layer's opacity (`0.0..=1.0`) and marks the document dirty.
    pub fn set_layer_opacity(&mut self, index: usize, opacity: f32) -> Result<(), ImageDocError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(ImageDocError::InvalidOpacity(opacity));
        }
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        layer.opacity = opacity;
        self.mark_all_dirty()?;
        Ok(())
    }

    /// Updates a layer's W3C blend mode and marks the document dirty.
    pub fn set_layer_blend_mode(
        &mut self,
        index: usize,
        mode: BlendMode,
    ) -> Result<(), ImageDocError> {
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        layer.blend_mode = mode;
        self.mark_all_dirty()?;
        Ok(())
    }

    /// Sets per-layer PBR roughness and metallic defaults (`0.0..=1.0`).
    pub fn set_layer_pbr_params(
        &mut self,
        index: usize,
        roughness: f32,
        metallic: f32,
    ) -> Result<(), ImageDocError> {
        if !roughness.is_finite() || !(0.0..=1.0).contains(&roughness) {
            return Err(ImageDocError::InvalidPbrParameter("roughness"));
        }
        if !metallic.is_finite() || !(0.0..=1.0).contains(&metallic) {
            return Err(ImageDocError::InvalidPbrParameter("metallic"));
        }
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        layer.default_roughness = roughness;
        layer.default_metallic = metallic;
        Ok(())
    }

    /// Replaces a layer's optional sparse `raster::mask::Mask` and marks the document dirty.
    pub fn set_layer_mask(
        &mut self,
        index: usize,
        mask: Option<Mask>,
    ) -> Result<(), ImageDocError> {
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        layer.mask = mask;
        self.mark_all_dirty()?;
        Ok(())
    }

    /// Builds a sparse `raster::mask::Mask` from a row-major `width * height` slice in `[0, 1]`.
    pub fn set_layer_mask_from_slice(
        &mut self,
        index: usize,
        values: &[f32],
    ) -> Result<(), ImageDocError> {
        if index >= self.layers.len() {
            return Err(ImageDocError::MissingLayer(index));
        }
        let expected = (self.width as usize) * (self.height as usize);
        if values.len() != expected {
            return Err(ImageDocError::InvalidMaskLength {
                expected,
                actual: values.len(),
            });
        }
        let mask = build_mask_from_fn(self.width, self.height, |x, y| {
            values[(y as usize) * (self.width as usize) + (x as usize)]
        })?;
        self.set_layer_mask(index, Some(mask))
    }

    /// Attaches a rectangular coverage mask (`inside` within `[x..x+w, y..y+h)`, `outside` elsewhere).
    #[allow(clippy::too_many_arguments)]
    pub fn set_layer_mask_rect(
        &mut self,
        index: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        inside: f32,
        outside: f32,
    ) -> Result<(), ImageDocError> {
        if index >= self.layers.len() {
            return Err(ImageDocError::MissingLayer(index));
        }
        let x1 = x.saturating_add(w);
        let y1 = y.saturating_add(h);
        let mask = build_mask_from_fn(self.width, self.height, |px, py| {
            if px >= x && px < x1 && py >= y && py < y1 {
                inside
            } else {
                outside
            }
        })?;
        self.set_layer_mask(index, Some(mask))
    }

    /// Fills an entire layer with a solid sRGB RGBA8 color.
    pub fn fill_layer_srgb(&mut self, index: usize, rgba: [u8; 4]) -> Result<(), ImageDocError> {
        let premul = rgba8_srgb_to_premul_linear(rgba);
        let store = build_solid_tile_store(self.width, self.height, premul)?;
        let layer = self
            .layers
            .get_mut(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        layer.tiles = store;
        self.mark_all_dirty()?;
        Ok(())
    }

    /// Paints a pressure + tilt (`TiltEllipse`) stroke onto `layer` via `raster::paint::stamp_tilt_dabs`,
    /// recording undo state and updating `brush_engine::tiles::DirtyTiles`.
    pub fn paint_stylus_stroke(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        srgb_rgba: [u8; 4],
        options: BrushOptions,
    ) -> Result<PaintChange, ImageDocError> {
        self.paint_stylus_stroke_internal(layer, dabs, srgb_rgba, options, None)
    }

    /// Paints a pressure + tilt stroke clipped strictly to `clip` (canvas pixels).
    pub fn paint_stylus_stroke_clipped(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        srgb_rgba: [u8; 4],
        options: BrushOptions,
        clip: TileRect,
    ) -> Result<PaintChange, ImageDocError> {
        self.paint_stylus_stroke_internal(layer, dabs, srgb_rgba, options, Some(clip))
    }

    fn paint_stylus_stroke_internal(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        srgb_rgba: [u8; 4],
        options: BrushOptions,
        clip: Option<TileRect>,
    ) -> Result<PaintChange, ImageDocError> {
        let store = &self
            .layers
            .get(layer)
            .ok_or(ImageDocError::MissingLayer(layer))?
            .tiles;
        let colour = rgba8_srgb_to_premul_linear(srgb_rgba);
        let mut working = store.clone();
        let changed_coords = match clip {
            Some(rect) => stamp_tilt_dabs_clipped(
                &mut working,
                self.width,
                self.height,
                dabs,
                colour,
                options,
                rect,
            )?,
            None => stamp_tilt_dabs(&mut working, self.width, self.height, dabs, colour, options)?,
        };
        self.commit_tile_diff(layer, working, changed_coords)
    }

    /// Maps `window_input::pen::PenSample` events inside `canvas_rect` to `StylusDab`s
    /// and paints them onto `layer`.
    pub fn paint_pen_samples(
        &mut self,
        layer: usize,
        samples: &[PenSample],
        canvas_rect: UiRect,
        srgb_rgba: [u8; 4],
        options: BrushOptions,
        rotation_deg: f32,
    ) -> Result<PaintChange, ImageDocError> {
        let dabs: Vec<StylusDab> = samples
            .iter()
            .filter_map(|&s| {
                pen_sample_to_stylus_dab(s, canvas_rect, self.width, self.height, rotation_deg)
            })
            .collect();
        self.paint_stylus_stroke(layer, &dabs, srgb_rgba, options)
    }

    /// Starts an interactive streaming stroke with `raster::paint::StrokeStabilizer`.
    pub fn begin_interactive_stroke(
        &mut self,
        layer: usize,
        srgb_rgba: [u8; 4],
        options: BrushOptions,
    ) -> Result<(), ImageDocError> {
        if layer >= self.layers.len() {
            return Err(ImageDocError::MissingLayer(layer));
        }
        self.active_stroke = Some(ActiveStroke {
            layer,
            colour: rgba8_srgb_to_premul_linear(srgb_rgba),
            options,
            stabilizer: StrokeStabilizer::new(),
            before_tiles: BTreeMap::new(),
        });
        Ok(())
    }

    /// Streams one live stylus sample into the active interactive stroke.
    pub fn push_interactive_dab(&mut self, dab: StylusDab) -> Result<PaintChange, ImageDocError> {
        let Some(mut active) = self.active_stroke.take() else {
            return Err(ImageDocError::NoActiveStroke);
        };
        let effective = if active.options.stabilize {
            match active.stabilizer.push(dab) {
                Ok(smoothed) => smoothed,
                Err(e) => {
                    self.active_stroke = Some(active);
                    return Err(e.into());
                }
            }
        } else {
            dab
        };
        let single_opts = BrushOptions {
            stabilize: false,
            ..active.options
        };
        let result = self.stamp_live_dab(&mut active, effective, single_opts);
        self.active_stroke = Some(active);
        result
    }

    /// Finishes the active interactive stroke, flushing the exact raw endpoint from
    /// `StrokeStabilizer::finish()` and pushing one undo revision for the full stroke.
    pub fn finish_interactive_stroke(&mut self) -> Result<Option<PaintChange>, ImageDocError> {
        let Some(mut active) = self.active_stroke.take() else {
            return Err(ImageDocError::NoActiveStroke);
        };
        let mut flushed_change = None;
        if active.options.stabilize
            && let Some(endpoint) = active.stabilizer.finish()
        {
            let single_opts = BrushOptions {
                stabilize: false,
                ..active.options
            };
            flushed_change = Some(self.stamp_live_dab(&mut active, endpoint, single_opts)?);
        }
        if !active.before_tiles.is_empty() {
            self.push_revision(TileRevision {
                layer: active.layer,
                tiles: active.before_tiles,
            });
            self.stroke_count = self.stroke_count.saturating_add(1);
        }
        Ok(flushed_change)
    }

    fn stamp_live_dab(
        &mut self,
        active: &mut ActiveStroke,
        dab: StylusDab,
        single_opts: BrushOptions,
    ) -> Result<PaintChange, ImageDocError> {
        let store = &self
            .layers
            .get(active.layer)
            .ok_or(ImageDocError::MissingLayer(active.layer))?
            .tiles;
        let mut working = store.clone();
        let changed_coords = stamp_tilt_dabs(
            &mut working,
            self.width,
            self.height,
            &[dab],
            active.colour,
            single_opts,
        )?;
        let layer_store = &mut self.layers[active.layer].tiles;
        for &coord in &changed_coords {
            active.before_tiles.entry(coord).or_insert_with(|| {
                layer_store
                    .tile_at(coord.0, coord.1)
                    .cloned()
                    .unwrap_or_default()
            });
        }
        *layer_store = working;
        let change = PaintChange {
            layer: active.layer,
            tiles: changed_coords,
        };
        change.mark_dirty(&mut self.dirty_tiles)?;
        Ok(change)
    }

    /// Smudges pixels on `layer` using `raster::paint::smudge_tiles` (with optional
    /// `Stabilizer` smoothing and endpoint flush), updating undo state and `DirtyTiles`.
    pub fn smudge_stroke(
        &mut self,
        layer: usize,
        centers: &[[f64; 2]],
        diameter: f64,
        hardness: f64,
        opacity: f64,
        stabilize: bool,
    ) -> Result<PaintChange, ImageDocError> {
        let store = &self
            .layers
            .get(layer)
            .ok_or(ImageDocError::MissingLayer(layer))?
            .tiles;
        let effective = if stabilize {
            stabilize_points(centers)?
        } else {
            centers.to_vec()
        };
        let mut working = store.clone();
        let changed_coords = smudge_tiles(
            &mut working,
            self.width,
            self.height,
            &effective,
            diameter,
            hardness,
            opacity,
        )?;
        self.commit_tile_diff(layer, working, changed_coords)
    }

    fn commit_tile_diff(
        &mut self,
        layer: usize,
        working: TileStore,
        changed_coords: BTreeSet<(i32, i32)>,
    ) -> Result<PaintChange, ImageDocError> {
        if changed_coords.is_empty() {
            return Ok(PaintChange {
                layer,
                tiles: changed_coords,
            });
        }
        let target = &mut self.layers[layer].tiles;
        let mut before = BTreeMap::new();
        for &coord in &changed_coords {
            let prev = target
                .tile_at(coord.0, coord.1)
                .cloned()
                .unwrap_or_default();
            before.insert(coord, prev);
        }
        *target = working;
        self.push_revision(TileRevision {
            layer,
            tiles: before,
        });
        self.stroke_count = self.stroke_count.saturating_add(1);
        let change = PaintChange {
            layer,
            tiles: changed_coords,
        };
        change.mark_dirty(&mut self.dirty_tiles)?;
        Ok(change)
    }

    fn push_revision(&mut self, rev: TileRevision) {
        if self.undo_stack.len() >= self.max_undo {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(rev);
        self.redo_stack.clear();
    }

    /// Undoes the last brush/smudge edit and marks affected tiles dirty.
    pub fn undo(&mut self) -> Option<PaintChange> {
        let mut rev = self.undo_stack.pop_back()?;
        let change = rev.swap(&mut self.layers)?;
        let _ = change.mark_dirty(&mut self.dirty_tiles);
        self.redo_stack.push(rev);
        Some(change)
    }

    /// Redoes the most recently undone edit and marks affected tiles dirty.
    pub fn redo(&mut self) -> Option<PaintChange> {
        let mut rev = self.redo_stack.pop()?;
        let change = rev.swap(&mut self.layers)?;
        let _ = change.mark_dirty(&mut self.dirty_tiles);
        self.undo_stack.push_back(rev);
        Some(change)
    }

    /// Returns the dirty-tile tracker (`raster::brush_engine::tiles::DirtyTiles`).
    #[must_use]
    pub fn dirty_tiles(&self) -> &DirtyTiles {
        &self.dirty_tiles
    }

    /// Drains and returns all currently dirty tile coordinates in row-major order.
    pub fn take_dirty_tiles(&mut self) -> Vec<TileCoord> {
        self.dirty_tiles.take()
    }

    /// Clears all dirty-tile flags.
    pub fn clear_dirty_tiles(&mut self) {
        self.dirty_tiles.clear();
    }

    fn mark_all_dirty(&mut self) -> Result<(), ImageDocError> {
        let full = TileRect::new(0, 0, self.width as usize, self.height as usize);
        let _ = self.dirty_tiles.mark_rect(full)?;
        Ok(())
    }

    /// Records a validated `t0 -> t1 -> t2` stroke-to-display latency sample.
    pub fn record_lag(
        &mut self,
        t0_input_us: u64,
        t1_raster_us: u64,
        t2_present_us: u64,
    ) -> Result<LagSample, LagError> {
        self.lag_recorder
            .record(t0_input_us, t1_raster_us, t2_present_us)
    }

    /// Records a lag sample from a [`PaintedSample`] plus display presentation time.
    pub fn record_painted_lag(
        &mut self,
        painted: PaintedSample,
        present_us: u64,
    ) -> Result<LagSample, LagError> {
        let sample = painted_sample_to_lag(painted, present_us)?;
        self.lag_recorder.record_sample(sample)?;
        Ok(sample)
    }

    /// Returns the underlying `brush_engine::lag::LagRecorder`.
    #[must_use]
    pub fn lag_recorder(&self) -> &LagRecorder {
        &self.lag_recorder
    }

    /// Computes summary latency percentiles (`min`, `mean`, `p50`, `p95`, `p99`, `max`).
    pub fn lag_stats(&self) -> Result<LagStats, LagError> {
        self.lag_recorder.stats()
    }

    /// Builds a `raster::layer::Document` from all visible layers in bottom-to-top order.
    pub fn to_raster_document(&self) -> Result<Document, ImageDocError> {
        let mut doc = Document::new(self.width, self.height)?;
        for layer in &self.layers {
            if layer.visible {
                doc.push_layer(layer.to_raster_layer()?);
            }
        }
        Ok(doc)
    }

    /// Composites all visible layers using `raster::layer::composite_document` (W3C blend modes + masks).
    pub fn composite_tiles(&self) -> Result<TileStore, ImageDocError> {
        let doc = self.to_raster_document()?;
        Ok(composite_document(&doc)?)
    }

    /// Composites all visible layers into row-major straight linear RGBA32F pixels.
    pub fn composite_linear_straight(&self) -> Result<Vec<[f32; 4]>, ImageDocError> {
        let store = self.composite_tiles()?;
        Ok(tile_store_to_linear_straight(
            &store,
            self.width,
            self.height,
        ))
    }

    /// Composites all visible layers into row-major straight sRGB RGBA8 pixels (`[u8; 4]`).
    pub fn composite_rgba8_pixels(&self) -> Result<Vec<[u8; 4]>, ImageDocError> {
        let store = self.composite_tiles()?;
        Ok(tile_store_to_rgba8_srgb(&store, self.width, self.height))
    }

    /// Composites all visible layers into tightly packed straight sRGB RGBA8 bytes.
    pub fn composite_rgba8(&self) -> Result<Vec<u8>, ImageDocError> {
        let pixels = self.composite_rgba8_pixels()?;
        Ok(pixels.as_flattened().to_vec())
    }

    /// Computes a deterministic FNV-1a 64-bit checksum of the composited RGBA8 image.
    pub fn composite_checksum(&self) -> Result<u64, ImageDocError> {
        let rgba = self.composite_rgba8()?;
        Ok(fnv1a64(&rgba))
    }

    /// Imports an existing 64×64 (or arbitrary-size) Habit [`TexturePaintCanvas`]
    /// into a single-layer [`ImageDocument`] preserving pixel values cleanly.
    pub fn from_habit_canvas(canvas: &TexturePaintCanvas) -> Result<Self, ImageDocError> {
        let width = u32::try_from(canvas.width).unwrap_or(0);
        let height = u32::try_from(canvas.height).unwrap_or(0);
        let mut doc = Self::new(width, height)?;
        let expected = canvas.width.saturating_mul(canvas.height);
        if canvas.pixels.len() != expected {
            return Err(ImageDocError::ZeroDimensions {
                width: 0,
                height: 0,
            });
        }
        doc.layers[0].tiles = rgba8_pixels_to_tile_store(width, height, &canvas.pixels)?;
        doc.stroke_count = canvas.stroke_count;
        doc.mark_all_dirty()?;
        Ok(doc)
    }

    /// Composites this document into an existing Habit [`TexturePaintCanvas`].
    ///
    /// - When dimensions match (e.g. 64×64 → 64×64), pixels transfer 1:1.
    /// - When dimensions differ (e.g. 512×512 → 64×64), pixels are box-filtered in
    ///   linear light so high-res multi-layer work previews accurately in Habit Studio.
    pub fn sync_to_habit_canvas(
        &self,
        canvas: &mut TexturePaintCanvas,
    ) -> Result<(), ImageDocError> {
        if canvas.width == 0 || canvas.height == 0 {
            return Err(ImageDocError::ZeroDimensions {
                width: canvas.width as u32,
                height: canvas.height as u32,
            });
        }
        if canvas.width == self.width as usize && canvas.height == self.height as usize {
            canvas.pixels = self.composite_rgba8_pixels()?;
        } else {
            let linear = self.composite_linear_straight()?;
            canvas.pixels = resample_linear_to_rgba8_srgb(
                &linear,
                self.width as usize,
                self.height as usize,
                canvas.width,
                canvas.height,
            );
        }
        Ok(())
    }

    /// Creates a standard 64×64 Habit [`TexturePaintCanvas`] from this document.
    pub fn to_habit_canvas(&self) -> Result<TexturePaintCanvas, ImageDocError> {
        let mut canvas = TexturePaintCanvas::default();
        self.sync_to_habit_canvas(&mut canvas)?;
        canvas.stroke_count = self.stroke_count;
        Ok(canvas)
    }

    /// Builds a `texture_author::MaterialStack` from this document's composited albedo,
    /// layer-driven PBR roughness/metallic channels, and high-to-low baked curvature/AO
    /// smart-wear layer, then exports `albedo.png`, `orm.png`, `normal.png`, and
    /// `material_manifest.json` via `texture_author::export_wear_bundle`.
    pub fn export_pbr_bundle(
        &self,
        out_dir: &Path,
        run_id: &str,
        config: &PbrAuthoringConfig,
    ) -> Result<PbrExport, ImageDocError> {
        let (low_poly, high_poly) = default_studio_bake_meshes(config.high_poly_subdivisions);
        self.export_pbr_bundle_with_meshes(out_dir, run_id, &low_poly, &high_poly, config)
    }

    /// Exports a full albedo + ORM + normal PBR bundle using caller-supplied low/high meshes.
    pub fn export_pbr_bundle_with_meshes(
        &self,
        out_dir: &Path,
        run_id: &str,
        low_poly: &MeshSurface,
        high_poly: &MeshSurface,
        config: &PbrAuthoringConfig,
    ) -> Result<PbrExport, ImageDocError> {
        config.validate()?;
        let width = self.width as usize;
        let height = self.height as usize;
        let bake_w = config.bake_resolution.min(width).max(8);
        let bake_h = config.bake_resolution.min(height).max(8);

        let bake_opts = BakeOptions {
            width: bake_w,
            height: bake_h,
            max_dim: DEFAULT_PBR_MAX_DIM,
            padding_px: config.padding_px,
            cage_distance: config.cage_distance,
            ao_samples: config.ao_samples,
            ao_radius: config.ao_radius,
            compute_curvature: true,
            compute_ao: true,
            compute_thickness: false,
            curvature_step: config.curvature_step,
        };
        let raw_bake = bake_high_to_low(low_poly, high_poly, &bake_opts)?;
        let bake = if raw_bake.width == width && raw_bake.height == height {
            raw_bake
        } else {
            resample_bake_result(&raw_bake, width, height)
        };

        let albedo_linear = self.composite_linear_straight()?;
        let n = width * height;
        let mut roughness = Vec::with_capacity(n);
        let mut metallic = Vec::with_capacity(n);

        // Compute spatially varying roughness & metallic from layer PBR defaults + painted luminance.
        let (avg_rough, avg_metal) = self.effective_layer_pbr_defaults();
        let base_rough = (config.base_roughness * 0.5 + avg_rough * 0.5).clamp(0.04, 0.98);
        let base_metal = (config.base_metallic * 0.5 + avg_metal * 0.5).clamp(0.0, 1.0);

        for px in &albedo_linear {
            let luma = (0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).clamp(0.0, 1.0);
            let r =
                (base_rough + (0.5 - luma) * config.luminance_roughness_contrast).clamp(0.04, 0.98);
            let m = (base_metal + luma * config.luminance_metallic_contrast).clamp(0.0, 1.0);
            roughness.push(r);
            metallic.push(m);
        }

        let mut stack = MaterialStack::new(width, height, 8, DEFAULT_PBR_MAX_DIM)?;
        stack.push_layer(PbrLayer {
            name: "studio_painted_base".to_string(),
            visible: true,
            opacity: 1.0,
            blend_mode: PbrBlendMode::Normal,
            albedo: albedo_linear,
            roughness,
            metallic,
            mask: vec![1.0; n],
        })?;
        stack.add_smart_wear_layer(
            "baked_smart_wear",
            &bake.curvature,
            &bake.ao,
            &bake.island_ids,
            &config.wear,
        )?;
        let flattened = stack.flatten();
        let manifest = export_wear_bundle(out_dir, run_id, &flattened, &bake)?;

        let read_file = |name: &str| -> Result<Vec<u8>, ImageDocError> {
            fs::read(out_dir.join(name)).map_err(|e| ImageDocError::Io(format!("read {name}: {e}")))
        };
        let manifest_json = fs::read_to_string(out_dir.join("material_manifest.json"))
            .map_err(|e| ImageDocError::Io(format!("read material_manifest.json: {e}")))?;
        let albedo_png = read_file("albedo.png")?;
        let orm_png = read_file("orm.png")?;
        let normal_png = read_file("normal.png")?;

        Ok(PbrExport {
            out_dir: out_dir.to_path_buf(),
            run_id: run_id.to_string(),
            width,
            height,
            manifest,
            manifest_json,
            albedo_png,
            orm_png,
            normal_png,
            flattened,
            bake,
        })
    }

    fn effective_layer_pbr_defaults(&self) -> (f32, f32) {
        let mut r_sum = 0.0_f32;
        let mut m_sum = 0.0_f32;
        let mut w_sum = 0.0_f32;
        for layer in &self.layers {
            if layer.visible && layer.opacity > 0.0 {
                r_sum += layer.default_roughness * layer.opacity;
                m_sum += layer.default_metallic * layer.opacity;
                w_sum += layer.opacity;
            }
        }
        if w_sum > 0.0 {
            (r_sum / w_sum, m_sum / w_sum)
        } else {
            (0.55, 0.05)
        }
    }

    /// Uploads the composited RGBA8 albedo of this document directly into
    /// [`LiveViewportEngine`] (`reload_albedo_texture_rgba8`), renders one
    /// deterministic path-traced frame, and returns pixel checksum & stats.
    pub fn sync_albedo_to_live_viewport(
        &self,
        engine: &mut LiveViewportEngine,
        inspector: &mut ViewportInspectorState,
        render_w: u32,
        render_h: u32,
    ) -> Result<LiveViewportSyncResult, String> {
        let rgba = self.composite_rgba8().map_err(|e| e.to_string())?;
        let source_checksum = fnv1a64(&rgba);
        engine.reload_albedo_texture_rgba8(self.width, self.height, &rgba)?;
        inspector.accum_dirty = true;
        inspector.accum.accumulated_spp = 0;
        inspector.accum.converged = false;
        let (w, h, pixels) = engine.render_step(inspector, render_w, render_h)?;
        Ok(build_viewport_sync_result(
            w,
            h,
            0,
            source_checksum,
            pixels,
            inspector.accum.last_pass_ms,
        ))
    }
}

/// Configuration for high-to-low geometry baking and smart-wear PBR authoring.
#[derive(Clone, Debug, PartialEq)]
pub struct PbrAuthoringConfig {
    /// Resolution used for ray-traced `bake_high_to_low` (clamped to document size,
    /// then bilinearly upsampled to full document resolution when smaller).
    pub bake_resolution: usize,
    pub high_poly_subdivisions: usize,
    pub padding_px: usize,
    pub cage_distance: f64,
    pub ao_samples: usize,
    pub ao_radius: f64,
    pub curvature_step: f64,
    pub base_roughness: f32,
    pub base_metallic: f32,
    pub luminance_roughness_contrast: f32,
    pub luminance_metallic_contrast: f32,
    pub wear: SmartWearParams,
}

impl Default for PbrAuthoringConfig {
    fn default() -> Self {
        Self {
            bake_resolution: 32,
            high_poly_subdivisions: 6,
            padding_px: 2,
            cage_distance: 0.35,
            ao_samples: 8,
            ao_radius: 0.75,
            curvature_step: 0.02,
            base_roughness: 0.52,
            base_metallic: 0.12,
            luminance_roughness_contrast: 0.35,
            luminance_metallic_contrast: 0.25,
            wear: SmartWearParams {
                edge_curvature_gain: 0.35,
                cavity_ao_gain: 1.0,
                wear_albedo: [0.82, 0.78, 0.72],
                wear_roughness: 0.18,
                wear_metallic: 0.88,
                cavity_albedo: [0.06, 0.05, 0.04],
                cavity_roughness: 0.92,
            },
        }
    }
}

impl PbrAuthoringConfig {
    fn validate(&self) -> Result<(), ImageDocError> {
        if self.bake_resolution == 0 {
            return Err(ImageDocError::InvalidPbrParameter("bake_resolution"));
        }
        if self.high_poly_subdivisions < 2 {
            return Err(ImageDocError::InvalidPbrParameter("high_poly_subdivisions"));
        }
        if !self.base_roughness.is_finite() || !(0.0..=1.0).contains(&self.base_roughness) {
            return Err(ImageDocError::InvalidPbrParameter("base_roughness"));
        }
        if !self.base_metallic.is_finite() || !(0.0..=1.0).contains(&self.base_metallic) {
            return Err(ImageDocError::InvalidPbrParameter("base_metallic"));
        }
        if !self.luminance_roughness_contrast.is_finite()
            || !self.luminance_metallic_contrast.is_finite()
        {
            return Err(ImageDocError::InvalidPbrParameter("luminance_contrast"));
        }
        Ok(())
    }
}

/// Spatial distribution statistics for one 8-bit image channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PbrChannelSummary {
    pub min: u8,
    pub max: u8,
    pub unique_values: usize,
    pub mean: f64,
    pub std_dev: f64,
}

impl PbrChannelSummary {
    /// Returns `true` when the channel exhibits genuine spatial variance (not constant/flat).
    #[must_use]
    pub fn is_non_flat(&self) -> bool {
        self.max > self.min && self.unique_values >= 2 && self.std_dev > 0.0
    }
}

/// Per-channel variance diagnostics for decoded PBR normal and ORM maps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PbrChannelStats {
    pub normal_x: PbrChannelSummary,
    pub normal_y: PbrChannelSummary,
    pub normal_z: PbrChannelSummary,
    pub occlusion: PbrChannelSummary,
    pub roughness: PbrChannelSummary,
    pub metallic: PbrChannelSummary,
}

impl PbrChannelStats {
    /// Returns `true` when both the normal map (X/Y/Z) and ORM map (O/R/M) are non-flat.
    #[must_use]
    pub fn all_non_flat(&self) -> bool {
        self.normal_x.is_non_flat()
            && self.normal_y.is_non_flat()
            && self.normal_z.is_non_flat()
            && self.occlusion.is_non_flat()
            && self.roughness.is_non_flat()
            && self.metallic.is_non_flat()
    }
}

/// Exported albedo + ORM + tangent-normal PBR bundle written by `texture_author`.
#[derive(Clone, Debug)]
pub struct PbrExport {
    pub out_dir: PathBuf,
    pub run_id: String,
    pub width: usize,
    pub height: usize,
    pub manifest: ExportManifest,
    pub manifest_json: String,
    pub albedo_png: Vec<u8>,
    pub orm_png: Vec<u8>,
    pub normal_png: Vec<u8>,
    pub flattened: FlattenedPbrMap,
    pub bake: BakeResult,
}

impl PbrExport {
    /// Validates manifest checksums, color-space PNG tags, and decodes all 3 RGBA8 maps.
    pub fn decode_verified(&self) -> Result<WearMaps, ExportError> {
        decode_wear_bundle(
            &self.manifest_json,
            &self.albedo_png,
            &self.orm_png,
            &self.normal_png,
        )
    }

    /// Computes spatial channel variance stats across decoded normal and ORM maps.
    pub fn channel_stats(&self) -> Result<PbrChannelStats, ExportError> {
        let maps = self.decode_verified()?;
        Ok(PbrChannelStats {
            normal_x: summarize_rgba_channel(&maps.normal, 0),
            normal_y: summarize_rgba_channel(&maps.normal, 1),
            normal_z: summarize_rgba_channel(&maps.normal, 2),
            occlusion: summarize_rgba_channel(&maps.orm, 0),
            roughness: summarize_rgba_channel(&maps.orm, 1),
            metallic: summarize_rgba_channel(&maps.orm, 2),
        })
    }

    /// Imports this full PBR bundle (albedo sRGB + linear ORM + linear tangent normal)
    /// into [`LiveViewportEngine`] via [`add_wear_material`], assigns it to `target_object_ids`,
    /// re-uploads scene geometry, and renders a deterministic path-traced frame.
    pub fn sync_to_live_viewport(
        &self,
        engine: &mut LiveViewportEngine,
        inspector: &mut ViewportInspectorState,
        target_object_ids: &[u64],
        render_w: u32,
        render_h: u32,
    ) -> Result<LiveViewportSyncResult, String> {
        let mat_id = add_wear_material(
            &mut engine.rt_scene,
            &self.manifest_json,
            &self.albedo_png,
            &self.orm_png,
            &self.normal_png,
        )?;
        engine
            .material_names
            .push(format!("ImageStudioPbr_{}", self.run_id));
        engine.base_emissions.push([0.0; 3]);

        let targets = if target_object_ids.is_empty() {
            &DEFAULT_VIEWPORT_PBR_TARGETS[..]
        } else {
            target_object_ids
        };
        for &obj_id in targets {
            if let Some(obj) = engine.find_object_mut(obj_id) {
                obj.transform.material_id = mat_id;
            }
        }
        let _ = engine.sync_object_transforms()?;

        inspector.accum_dirty = true;
        inspector.accum.accumulated_spp = 0;
        inspector.accum.converged = false;
        let (w, h, pixels) = engine.render_step(inspector, render_w, render_h)?;
        let bundle_checksum = self.manifest.albedo_hash
            ^ self.manifest.orm_hash.rotate_left(17)
            ^ self.manifest.normal_hash.rotate_left(33);
        Ok(build_viewport_sync_result(
            w,
            h,
            mat_id,
            bundle_checksum,
            pixels,
            inspector.accum.last_pass_ms,
        ))
    }
}

/// Deterministic output summary from presenting an [`ImageDocument`] or [`PbrExport`]
/// through [`LiveViewportEngine`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveViewportSyncResult {
    pub width: u32,
    pub height: u32,
    pub material_id: u32,
    pub source_checksum: u64,
    pub viewport_checksum: u64,
    pub non_black_pixels: usize,
    pub render_ms: f64,
}

fn build_viewport_sync_result(
    width: u32,
    height: u32,
    material_id: u32,
    source_checksum: u64,
    rgba8: &[u8],
    render_ms: f64,
) -> LiveViewportSyncResult {
    let non_black_pixels = rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
        .count();
    LiveViewportSyncResult {
        width,
        height,
        material_id,
        source_checksum,
        viewport_checksum: fnv1a64(rgba8),
        non_black_pixels,
        render_ms,
    }
}

/// Generates a matched low-poly UV quad (`[0..1]×[0..1]`) and sculpted high-poly
/// relief surface with ridges and recessed valleys so `bake_high_to_low` yields
/// genuinely non-flat tangent normals, mean curvature, and cosine-hemisphere AO.
#[must_use]
pub fn default_studio_bake_meshes(grid_subdivisions: usize) -> (MeshSurface, MeshSurface) {
    let n = Vec3::new(0.0, 0.0, 1.0);
    let t = Vec3::new(1.0, 0.0, 0.0);
    let low_poly = MeshSurface {
        vertices: vec![
            MeshVertex {
                pos: Vec3::new(-0.5, -0.5, 0.0),
                normal: n,
                tangent: t,
                bitangent_sign: 1.0,
                uv: Vec2::new(0.0, 0.0),
            },
            MeshVertex {
                pos: Vec3::new(0.5, -0.5, 0.0),
                normal: n,
                tangent: t,
                bitangent_sign: 1.0,
                uv: Vec2::new(1.0, 0.0),
            },
            MeshVertex {
                pos: Vec3::new(0.5, 0.5, 0.0),
                normal: n,
                tangent: t,
                bitangent_sign: 1.0,
                uv: Vec2::new(1.0, 1.0),
            },
            MeshVertex {
                pos: Vec3::new(-0.5, 0.5, 0.0),
                normal: n,
                tangent: t,
                bitangent_sign: 1.0,
                uv: Vec2::new(0.0, 1.0),
            },
        ],
        triangles: vec![
            MeshTriangle {
                indices: [0, 1, 2],
                island_id: 1,
                material_id: 1,
            },
            MeshTriangle {
                indices: [0, 2, 3],
                island_id: 1,
                material_id: 1,
            },
        ],
    };

    let sub = grid_subdivisions.max(4);
    let mut vertices = Vec::with_capacity((sub + 1) * (sub + 1));
    let tau = std::f64::consts::TAU;
    for iy in 0..=sub {
        let fy = iy as f64 / sub as f64;
        let y = -0.62 + 1.24 * fy;
        for ix in 0..=sub {
            let fx = ix as f64 / sub as f64;
            let x = -0.62 + 1.24 * fx;
            // Multi-frequency sculpted relief with crests (ao~1) and valleys (occluded ao<1).
            let z =
                0.14 * (tau * x).cos() * (tau * y).cos() + 0.04 * (2.0 * tau * x + tau * y).sin();
            let dz_dx = -0.14 * tau * (tau * x).sin() * (tau * y).cos()
                + 0.08 * tau * (2.0 * tau * x + tau * y).cos();
            let dz_dy = -0.14 * tau * (tau * x).cos() * (tau * y).sin()
                + 0.04 * tau * (2.0 * tau * x + tau * y).cos();
            let normal = Vec3::new(-dz_dx, -dz_dy, 1.0)
                .try_normalize(1e-12)
                .unwrap_or(n);
            let t_ortho = (t - normal * t.dot(normal))
                .try_normalize(1e-12)
                .unwrap_or(Vec3::new(0.0, 1.0, 0.0));
            vertices.push(MeshVertex {
                pos: Vec3::new(x, y, z),
                normal,
                tangent: t_ortho,
                bitangent_sign: 1.0,
                uv: Vec2::new(fx, fy),
            });
        }
    }
    let stride = sub + 1;
    let mut triangles = Vec::with_capacity(sub * sub * 2);
    for iy in 0..sub {
        for ix in 0..sub {
            let i00 = iy * stride + ix;
            let i10 = i00 + 1;
            let i11 = i10 + stride;
            let i01 = i00 + stride;
            triangles.push(MeshTriangle {
                indices: [i00, i10, i11],
                island_id: 1,
                material_id: 1,
            });
            triangles.push(MeshTriangle {
                indices: [i00, i11, i01],
                island_id: 1,
                material_id: 1,
            });
        }
    }
    let high_poly = MeshSurface {
        vertices,
        triangles,
    };
    (low_poly, high_poly)
}

fn build_mask_from_fn(
    width: u32,
    height: u32,
    mut sample: impl FnMut(u32, u32) -> f32,
) -> Result<Mask, MaskError> {
    let mut mask = Mask::new();
    let side = TILE_SIZE as u32;
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let mut tile_vals = vec![0.0_f32; TILE_PIXEL_COUNT];
            let x0 = tx * side;
            let y0 = ty * side;
            let max_lx = side.min(width - x0);
            let max_ly = side.min(height - y0);
            for ly in 0..max_ly {
                let row = (ly as usize) * TILE_SIZE;
                for lx in 0..max_lx {
                    tile_vals[row + lx as usize] = sample(x0 + lx, y0 + ly);
                }
            }
            mask.write_tile(tx as i32, ty as i32, tile_vals)?;
        }
    }
    Ok(mask)
}

fn build_solid_tile_store(
    width: u32,
    height: u32,
    premul: [f32; 4],
) -> Result<TileStore, TileError> {
    let mut store = TileStore::new();
    if premul == [0.0; 4] {
        return Ok(store);
    }
    let side = TILE_SIZE as u32;
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let mut pixels = vec![[0.0; 4]; TILE_PIXEL_COUNT];
            let x0 = tx * side;
            let y0 = ty * side;
            let max_lx = side.min(width - x0);
            let max_ly = side.min(height - y0);
            for ly in 0..max_ly {
                let row = (ly as usize) * TILE_SIZE;
                for lx in 0..max_lx {
                    pixels[row + lx as usize] = premul;
                }
            }
            let tile = Tile::from_pixels(pixels)?;
            store.write_tile(tx as i32, ty as i32, tile);
        }
    }
    Ok(store)
}

fn rgba8_pixels_to_tile_store(
    width: u32,
    height: u32,
    pixels: &[[u8; 4]],
) -> Result<TileStore, TileError> {
    let mut store = TileStore::new();
    let side = TILE_SIZE as u32;
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let mut tile_px = vec![[0.0; 4]; TILE_PIXEL_COUNT];
            let x0 = tx * side;
            let y0 = ty * side;
            let max_lx = side.min(width - x0);
            let max_ly = side.min(height - y0);
            for ly in 0..max_ly {
                let src_row = (y0 + ly) as usize * width as usize;
                let dst_row = ly as usize * TILE_SIZE;
                for lx in 0..max_lx {
                    tile_px[dst_row + lx as usize] =
                        rgba8_srgb_to_premul_linear(pixels[src_row + (x0 + lx) as usize]);
                }
            }
            let tile = Tile::from_pixels(tile_px)?;
            store.write_tile(tx as i32, ty as i32, tile);
        }
    }
    Ok(store)
}

fn tile_store_to_linear_straight(store: &TileStore, width: u32, height: u32) -> Vec<[f32; 4]> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![[0.0_f32; 4]; w * h];
    let side = TILE_SIZE as u32;
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let Some(tile) = store.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let pixels = tile.pixels();
            let x0 = (tx * side) as usize;
            let y0 = (ty * side) as usize;
            let max_lx = TILE_SIZE.min(w - x0);
            let max_ly = TILE_SIZE.min(h - y0);
            for ly in 0..max_ly {
                let src_row = ly * TILE_SIZE;
                let dst_row = (y0 + ly) * w + x0;
                for lx in 0..max_lx {
                    out[dst_row + lx] = premul_linear_to_straight_linear(pixels[src_row + lx]);
                }
            }
        }
    }
    out
}

fn tile_store_to_rgba8_srgb(store: &TileStore, width: u32, height: u32) -> Vec<[u8; 4]> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![[0_u8; 4]; w * h];
    let side = TILE_SIZE as u32;
    for ty in 0..height.div_ceil(side) {
        for tx in 0..width.div_ceil(side) {
            let Some(tile) = store.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let pixels = tile.pixels();
            let x0 = (tx * side) as usize;
            let y0 = (ty * side) as usize;
            let max_lx = TILE_SIZE.min(w - x0);
            let max_ly = TILE_SIZE.min(h - y0);
            for ly in 0..max_ly {
                let src_row = ly * TILE_SIZE;
                let dst_row = (y0 + ly) * w + x0;
                for lx in 0..max_lx {
                    out[dst_row + lx] = premul_linear_to_rgba8_srgb(pixels[src_row + lx]);
                }
            }
        }
    }
    out
}

fn resample_linear_to_rgba8_srgb(
    src: &[[f32; 4]],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<[u8; 4]> {
    let mut out = Vec::with_capacity(dst_w * dst_h);
    for dy in 0..dst_h {
        let y0 = (dy * src_h) / dst_h;
        let y1 = (((dy + 1) * src_h) / dst_h).max(y0 + 1).min(src_h);
        for dx in 0..dst_w {
            let x0 = (dx * src_w) / dst_w;
            let x1 = (((dx + 1) * src_w) / dst_w).max(x0 + 1).min(src_w);
            let mut acc = [0.0_f64; 4];
            let mut count = 0.0_f64;
            for sy in y0..y1 {
                let row = sy * src_w;
                for sx in x0..x1 {
                    let px = src[row + sx];
                    for c in 0..4 {
                        acc[c] += f64::from(px[c]);
                    }
                    count += 1.0;
                }
            }
            let inv = if count > 0.0 { 1.0 / count } else { 1.0 };
            out.push([
                linear_to_srgb_u8((acc[0] * inv) as f32),
                linear_to_srgb_u8((acc[1] * inv) as f32),
                linear_to_srgb_u8((acc[2] * inv) as f32),
                ((acc[3] * inv).clamp(0.0, 1.0) * 255.0).round() as u8,
            ]);
        }
    }
    out
}

fn resample_bake_result(src: &BakeResult, dst_w: usize, dst_h: usize) -> BakeResult {
    let n = dst_w * dst_h;
    let mut hit_mask = Vec::with_capacity(n);
    let mut island_ids = Vec::with_capacity(n);
    let mut material_ids = Vec::with_capacity(n);
    let mut tangent_normals = Vec::with_capacity(n);
    let mut tangent_normals_rgba8 = Vec::with_capacity(n);
    let mut curvature = Vec::with_capacity(n);
    let mut ao = Vec::with_capacity(n);
    let mut thickness = Vec::with_capacity(n);

    let max_sx = (src.width.saturating_sub(1)) as f32;
    let max_sy = (src.height.saturating_sub(1)) as f32;

    for dy in 0..dst_h {
        let fy = if dst_h > 1 {
            (dy as f32 / (dst_h - 1) as f32) * max_sy
        } else {
            0.0
        };
        let y0 = (fy.floor() as usize).min(src.height - 1);
        let y1 = (y0 + 1).min(src.height - 1);
        let ty = fy - y0 as f32;

        for dx in 0..dst_w {
            let fx = if dst_w > 1 {
                (dx as f32 / (dst_w - 1) as f32) * max_sx
            } else {
                0.0
            };
            let x0 = (fx.floor() as usize).min(src.width - 1);
            let x1 = (x0 + 1).min(src.width - 1);
            let tx = fx - x0 as f32;

            let i00 = y0 * src.width + x0;
            let i10 = y0 * src.width + x1;
            let i01 = y1 * src.width + x0;
            let i11 = y1 * src.width + x1;

            let w00 = (1.0 - tx) * (1.0 - ty);
            let w10 = tx * (1.0 - ty);
            let w01 = (1.0 - tx) * ty;
            let w11 = tx * ty;

            let near = (fy.round() as usize).min(src.height - 1) * src.width
                + (fx.round() as usize).min(src.width - 1);

            let island = src.island_ids[near];
            hit_mask.push(src.hit_mask[near]);
            island_ids.push(island);
            material_ids.push(src.material_ids[near]);

            let bilerp = |vals: &[f32]| -> f32 {
                vals[i00] * w00 + vals[i10] * w10 + vals[i01] * w01 + vals[i11] * w11
            };
            let n00 = src.tangent_normals[i00];
            let n10 = src.tangent_normals[i10];
            let n01 = src.tangent_normals[i01];
            let n11 = src.tangent_normals[i11];
            let nx = n00[0] * w00 + n10[0] * w10 + n01[0] * w01 + n11[0] * w11;
            let ny = n00[1] * w00 + n10[1] * w10 + n01[1] * w01 + n11[1] * w11;
            let nz = n00[2] * w00 + n10[2] * w10 + n01[2] * w01 + n11[2] * w11;
            let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-7);
            let nvec = [nx / len, ny / len, nz / len];
            tangent_normals.push(nvec);
            tangent_normals_rgba8.push(if island == 0 {
                [128, 128, 255, 0]
            } else {
                [
                    ((nvec[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((nvec[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((nvec[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]
            });
            curvature.push(bilerp(&src.curvature));
            ao.push(bilerp(&src.ao).clamp(0.0, 1.0));
            thickness.push(bilerp(&src.thickness));
        }
    }

    BakeResult {
        width: dst_w,
        height: dst_h,
        hit_mask,
        island_ids,
        material_ids,
        tangent_normals,
        tangent_normals_rgba8,
        curvature,
        ao,
        thickness,
    }
}

fn summarize_rgba_channel(rgba: &[u8], channel: usize) -> PbrChannelSummary {
    let mut min = u8::MAX;
    let mut max = u8::MIN;
    let mut seen = [false; 256];
    let mut sum = 0.0_f64;
    let mut count = 0_usize;

    for px in rgba.as_chunks::<4>().0 {
        let v = px[channel];
        min = min.min(v);
        max = max.max(v);
        seen[v as usize] = true;
        sum += f64::from(v);
        count += 1;
    }
    if count == 0 {
        return PbrChannelSummary {
            min: 0,
            max: 0,
            unique_values: 0,
            mean: 0.0,
            std_dev: 0.0,
        };
    }
    let mean = sum / count as f64;
    let mut var_sum = 0.0_f64;
    for px in rgba.as_chunks::<4>().0 {
        let d = f64::from(px[channel]) - mean;
        var_sum += d * d;
    }
    PbrChannelSummary {
        min,
        max,
        unique_values: seen.iter().filter(|&&b| b).count(),
        mean,
        std_dev: (var_sum / count as f64).sqrt(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_u8_linear_round_trip_is_exact_for_opaque_pixels() {
        for v in 0..=255_u8 {
            let premul = rgba8_srgb_to_premul_linear([v, v, v, 255]);
            let back = premul_linear_to_rgba8_srgb(premul);
            assert_eq!(back, [v, v, v, 255], "sRGB u8 value {v} failed round-trip");
        }
    }

    #[test]
    fn habit_canvas_round_trip_preserves_64x64_pixels() {
        let mut canvas = TexturePaintCanvas::default();
        canvas.begin_stroke();
        canvas.paint_dab_with_pressure(0.25, 0.5, 0.8);
        canvas.paint_dab_with_pressure(0.75, 0.25, 0.5);

        let doc = ImageDocument::from_habit_canvas(&canvas).expect("import 64x64 canvas");
        assert_eq!((doc.width(), doc.height()), (64, 64));

        let restored = doc.to_habit_canvas().expect("export 64x64 canvas");
        assert_eq!(restored.pixels, canvas.pixels);
        assert_eq!(restored.stroke_count, canvas.stroke_count);
    }
}
