//! Multi-layer Image & PBR Studio document backed by `raster`, `brush-engine`,
//! and `texture-author`, with 64×64 Habit `TexturePaintCanvas` compatibility and
//! `live_viewport` synchronization.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use editor_shell::viewport_state::ViewportInspectorState;
use raster::brush_engine::lag::{LagError, LagRecorder, LagSample, LagStats};
use raster::brush_engine::tiles::{
    DEFAULT_TILE_SIZE, DirtyTiles, TileCoord, TileError as BrushTileError, TileRect,
};
use raster::layer::{BlendMode, Document, Layer, LayerError, composite_document, composite_pixel};
use raster::mask::{Mask, MaskError};
use raster::paint::{
    BrushOptions, PaintChange, PaintError, StrokeStabilizer, StylusDab, TiltDab, smudge_tiles,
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

static NEXT_IMAGE_DOC_ID: AtomicU64 = AtomicU64::new(1);

fn next_image_doc_id() -> u64 {
    NEXT_IMAGE_DOC_ID.fetch_add(1, Ordering::Relaxed)
}

fn remap_revisions_after_remove(revisions: &mut VecDeque<TileRevision>, removed_index: usize) {
    revisions.retain_mut(|rev| {
        if rev.layer == removed_index {
            false
        } else {
            if rev.layer > removed_index {
                rev.layer -= 1;
            }
            true
        }
    });
}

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
    // A document-local sequence independent of layer indices and the
    // persisted stroke counter. Survives undo and redo of the same edit.
    id: u64,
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

// A detached import owns all later redo strokes, including edits on
// surviving layers. Their layer indices become valid again on reinsertion.
#[derive(Clone, Debug)]
struct DetachedImport {
    index: usize,
    id: u64,
    layer: ImageLayer,
    later_strokes: Vec<TileRevision>,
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
    doc_id: u64,
    next_layer_id: u64,
    layer_ids: Vec<u64>,
    width: u32,
    height: u32,
    layers: Vec<ImageLayer>,
    dirty_tiles: DirtyTiles,
    lag_recorder: LagRecorder,
    undo_stack: VecDeque<TileRevision>,
    redo_stack: Vec<TileRevision>,
    next_brush_id: u64,
    detached_imports: Vec<DetachedImport>,
    pending_brush_sync: bool,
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
            doc_id: next_image_doc_id(),
            next_layer_id: 2,
            layer_ids: vec![1],
            width,
            height,
            layers: vec![base],
            dirty_tiles,
            lag_recorder: LagRecorder::new(),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            next_brush_id: 1,
            detached_imports: Vec::new(),
            pending_brush_sync: false,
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

    /// Reconstructs an [`ImageDocument`] from fully validated persisted layers and
    /// metadata, marking all tiles dirty so preview caches rebuild cleanly on sync.
    pub fn from_restored_parts(
        width: u32,
        height: u32,
        layers: Vec<ImageLayer>,
        stroke_count: u64,
    ) -> Result<Self, ImageDocError> {
        if width == 0 || height == 0 {
            return Err(ImageDocError::ZeroDimensions { width, height });
        }
        if layers.is_empty() {
            return Err(ImageDocError::MissingLayer(0));
        }
        for layer in &layers {
            if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
                return Err(ImageDocError::InvalidOpacity(layer.opacity));
            }
            if !layer.default_roughness.is_finite()
                || !(0.0..=1.0).contains(&layer.default_roughness)
            {
                return Err(ImageDocError::InvalidPbrParameter("roughness"));
            }
            if !layer.default_metallic.is_finite() || !(0.0..=1.0).contains(&layer.default_metallic)
            {
                return Err(ImageDocError::InvalidPbrParameter("metallic"));
            }
        }
        let mut dirty_tiles = DirtyTiles::new(width as usize, height as usize, DEFAULT_TILE_SIZE)?;
        let full = TileRect::new(0, 0, width as usize, height as usize);
        let _ = dirty_tiles.mark_rect(full)?;
        let layer_ids: Vec<u64> = (1..=layers.len() as u64).collect();
        let next_layer_id = (layers.len() as u64).saturating_add(1);
        Ok(Self {
            doc_id: next_image_doc_id(),
            next_layer_id,
            layer_ids,
            width,
            height,
            layers,
            dirty_tiles,
            lag_recorder: LagRecorder::new(),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            next_brush_id: 1,
            detached_imports: Vec::new(),
            pending_brush_sync: false,
            max_undo: DEFAULT_MAX_UNDO,
            active_stroke: None,
            stroke_count,
        })
    }

    /// Unique runtime identity assigned when this document instance is created or restored.
    #[must_use]
    pub fn doc_id(&self) -> u64 {
        self.doc_id
    }

    /// Unique per-document identity of the layer at `index`, if present.
    #[must_use]
    pub fn layer_id(&self, index: usize) -> Option<u64> {
        self.layer_ids.get(index).copied()
    }

    fn alloc_layer_id(&mut self) -> u64 {
        let id = self.next_layer_id;
        self.next_layer_id = self.next_layer_id.saturating_add(1);
        id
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

    /// Returns `true` while an interactive streaming stroke is open.
    #[must_use]
    pub fn has_active_stroke(&self) -> bool {
        self.active_stroke.is_some()
    }

    /// Returns `true` if any completed stroke is on the undo stack or an active stroke
    /// has already modified at least one tile.
    #[must_use]
    pub fn has_strokes(&self) -> bool {
        !self.undo_stack.is_empty()
            || self
                .active_stroke
                .as_ref()
                .is_some_and(|active| !active.before_tiles.is_empty())
    }

    pub(crate) fn has_layer_history(&self) -> bool {
        !self.undo_stack.is_empty()
            || !self.redo_stack.is_empty()
            || !self.detached_imports.is_empty()
    }

    pub(crate) fn needs_habit_sync(&self) -> bool {
        (self.pending_brush_sync && !self.undo_stack.is_empty())
            || self
                .active_stroke
                .as_ref()
                .is_some_and(|stroke| !stroke.before_tiles.is_empty())
    }

    pub(crate) fn mark_habit_synced(&mut self) {
        self.pending_brush_sync = false;
    }

    /// Number of undo revisions currently available on the undo stack.
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of redo revisions currently available on the redo stack.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Appends a pre-built layer on top of the stack without clearing paint undo/redo history.
    pub fn push_layer(&mut self, layer: ImageLayer) -> Result<usize, ImageDocError> {
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(ImageDocError::InvalidOpacity(layer.opacity));
        }
        if !layer.default_roughness.is_finite() || !(0.0..=1.0).contains(&layer.default_roughness) {
            return Err(ImageDocError::InvalidPbrParameter("roughness"));
        }
        if !layer.default_metallic.is_finite() || !(0.0..=1.0).contains(&layer.default_metallic) {
            return Err(ImageDocError::InvalidPbrParameter("metallic"));
        }
        self.detached_imports.clear();
        let id = self.alloc_layer_id();
        self.layers.push(layer);
        self.layer_ids.push(id);
        self.mark_all_dirty()?;
        Ok(self.layers.len() - 1)
    }

    /// Appends a new empty layer on top of the stack and returns its index.
    pub fn add_layer(
        &mut self,
        name: impl Into<String>,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> Result<usize, ImageDocError> {
        let layer = ImageLayer::new(name, blend_mode, opacity)?;
        self.push_layer(layer)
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
        self.detached_imports.clear();
        let removed = self.layers.remove(index);
        self.layer_ids.remove(index);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.active_stroke = None;
        self.mark_all_dirty()?;
        Ok(removed)
    }

    /// Removes a layer by index (protecting the last remaining layer) while preserving
    /// paint undo/redo revisions for all surviving layers (re-indexing layers above `index`).
    pub fn remove_layer_preserving_history(
        &mut self,
        index: usize,
    ) -> Result<ImageLayer, ImageDocError> {
        if index >= self.layers.len() {
            return Err(ImageDocError::MissingLayer(index));
        }
        if self.layers.len() <= 1 {
            return Err(ImageDocError::LastLayerProtected);
        }
        self.detached_imports.clear();
        let removed = self.layers.remove(index);
        self.layer_ids.remove(index);
        remap_revisions_after_remove(&mut self.undo_stack, index);
        self.redo_stack.retain_mut(|rev| {
            if rev.layer == index {
                false
            } else {
                if rev.layer > index {
                    rev.layer -= 1;
                }
                true
            }
        });
        if let Some(active) = &mut self.active_stroke {
            if active.layer == index {
                self.active_stroke = None;
            } else if active.layer > index {
                active.layer -= 1;
            }
        }
        self.mark_all_dirty()?;
        Ok(removed)
    }

    pub(crate) fn last_brush_id(&self) -> Option<u64> {
        self.undo_stack.back().map(|rev| rev.id)
    }

    /// Called only for an identity-checked import. Older brush revisions
    /// cannot refer to this layer or one after it. Later ones have to be
    /// undone first and then travel with the removed layer.
    pub(crate) fn undo_import_if_latest(
        &mut self,
        index: usize,
        prior_brush: Option<u64>,
    ) -> Result<bool, ImageDocError> {
        let id = self
            .layer_id(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        if self.last_brush_id() > prior_brush {
            return Ok(false);
        }
        self.mark_all_dirty()?;
        self.layer_ids.remove(index);
        self.detached_imports.push(DetachedImport {
            index,
            id,
            layer: self.layers.remove(index),
            later_strokes: std::mem::take(&mut self.redo_stack),
        });
        Ok(true)
    }

    /// Restore the exact layer and ID before offering its later brush strokes.
    pub(crate) fn redo_import_if_next(&mut self) -> Result<Option<usize>, ImageDocError> {
        if !self.redo_stack.is_empty() || self.detached_imports.is_empty() {
            return Ok(None);
        }
        self.mark_all_dirty()?;
        let saved = self.detached_imports.pop().expect("checked above");
        self.layers.insert(saved.index, saved.layer);
        self.layer_ids.insert(saved.index, saved.id);
        self.redo_stack = saved.later_strokes;
        Ok(Some(saved.index))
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
        self.mark_all_dirty()?;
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
        let change = self.commit_tile_diff_without_dirty(layer, working, changed_coords);
        if !change.tiles.is_empty() {
            self.mark_dabs_dirty(dabs, options, clip, &change)?;
        }
        Ok(change)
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
            self.push_revision(active.layer, active.before_tiles);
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
        if !change.tiles.is_empty() {
            self.mark_dabs_dirty(&[dab], single_opts, None, &change)?;
        }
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
        let change = self.commit_tile_diff_without_dirty(layer, working, changed_coords);
        if !change.tiles.is_empty() {
            change.mark_dirty(&mut self.dirty_tiles)?;
        }
        Ok(change)
    }

    fn commit_tile_diff_without_dirty(
        &mut self,
        layer: usize,
        working: TileStore,
        changed_coords: BTreeSet<(i32, i32)>,
    ) -> PaintChange {
        if changed_coords.is_empty() {
            return PaintChange {
                layer,
                tiles: changed_coords,
            };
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
        self.push_revision(layer, before);
        self.stroke_count = self.stroke_count.saturating_add(1);
        PaintChange {
            layer,
            tiles: changed_coords,
        }
    }

    fn mark_dabs_dirty(
        &mut self,
        dabs: &[StylusDab],
        options: BrushOptions,
        clip: Option<TileRect>,
        fallback: &PaintChange,
    ) -> Result<(), ImageDocError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut marked_any = false;
        let clamp_and_mark = |dirty: &mut DirtyTiles,
                              x0: usize,
                              y0: usize,
                              x1: usize,
                              y1: usize|
         -> Result<bool, ImageDocError> {
            let mut rx0 = x0.min(w);
            let mut ry0 = y0.min(h);
            let mut rx1 = x1.min(w);
            let mut ry1 = y1.min(h);
            if let Some(c) = clip {
                rx0 = rx0.max(c.x);
                ry0 = ry0.max(c.y);
                rx1 = rx1.min(c.x.saturating_add(c.width));
                ry1 = ry1.min(c.y.saturating_add(c.height));
            }
            if rx0 < rx1 && ry0 < ry1 {
                let rect = TileRect::new(rx0, ry0, rx1 - rx0, ry1 - ry0);
                let _ = dirty.mark_rect(rect)?;
                return Ok(true);
            }
            Ok(false)
        };

        if options.stabilize {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for &dab in dabs {
                if let Ok(td) = TiltDab::from_stylus(dab, options) {
                    let (hx, hy) = td.half_extents();
                    min_x = min_x.min(dab.center[0] - hx - 2.0);
                    min_y = min_y.min(dab.center[1] - hy - 2.0);
                    max_x = max_x.max(dab.center[0] + hx + 2.0);
                    max_y = max_y.max(dab.center[1] + hy + 2.0);
                }
            }
            if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
                let x0 = min_x.floor().max(0.0) as usize;
                let y0 = min_y.floor().max(0.0) as usize;
                let x1 = max_x.ceil().max(0.0) as usize;
                let y1 = max_y.ceil().max(0.0) as usize;
                marked_any = clamp_and_mark(&mut self.dirty_tiles, x0, y0, x1, y1)?;
            }
        } else {
            for &dab in dabs {
                if let Ok(td) = TiltDab::from_stylus(dab, options) {
                    let (hx, hy) = td.half_extents();
                    let x0 = (dab.center[0] - hx - 2.0).floor().max(0.0) as usize;
                    let y0 = (dab.center[1] - hy - 2.0).floor().max(0.0) as usize;
                    let x1 = (dab.center[0] + hx + 2.0).ceil().max(0.0) as usize;
                    let y1 = (dab.center[1] + hy + 2.0).ceil().max(0.0) as usize;
                    if clamp_and_mark(&mut self.dirty_tiles, x0, y0, x1, y1)? {
                        marked_any = true;
                    }
                }
            }
        }
        if !marked_any {
            fallback.mark_dirty(&mut self.dirty_tiles)?;
        }
        Ok(())
    }

    fn push_revision(&mut self, layer: usize, tiles: BTreeMap<(i32, i32), Tile>) {
        if self.undo_stack.len() >= self.max_undo {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(TileRevision {
            id: self.next_brush_id,
            layer,
            tiles,
        });
        self.next_brush_id = self.next_brush_id.saturating_add(1);
        self.redo_stack.clear();
        self.detached_imports.clear();
        self.pending_brush_sync = true;
    }

    /// Undoes the last brush/smudge edit and marks affected tiles dirty.
    pub fn undo(&mut self) -> Option<PaintChange> {
        let mut rev = self.undo_stack.pop_back()?;
        let change = rev.swap(&mut self.layers)?;
        let _ = change.mark_dirty(&mut self.dirty_tiles);
        self.redo_stack.push(rev);
        self.pending_brush_sync = !self.undo_stack.is_empty();
        Some(change)
    }

    /// Redoes the most recently undone edit and marks affected tiles dirty.
    pub fn redo(&mut self) -> Option<PaintChange> {
        let mut rev = self.redo_stack.pop()?;
        let change = rev.swap(&mut self.layers)?;
        let _ = change.mark_dirty(&mut self.dirty_tiles);
        self.undo_stack.push_back(rev);
        self.pending_brush_sync = true;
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

    /// Composites all visible layers within `rect` into a full-image row-major straight
    /// linear RGBA32F buffer (`out.len() == width * height`), touching only pixels inside `rect`.
    pub fn composite_region_linear_into(
        &self,
        rect: TileRect,
        out: &mut [[f32; 4]],
    ) -> Result<(), ImageDocError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let expected = w.saturating_mul(h);
        if out.len() != expected {
            return Err(ImageDocError::InvalidMaskLength {
                expected,
                actual: out.len(),
            });
        }
        let x0 = rect.x.min(w);
        let y0 = rect.y.min(h);
        let x1 = rect.x.saturating_add(rect.width).min(w);
        let y1 = rect.y.saturating_add(rect.height).min(h);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        let side = TILE_SIZE;
        for y in y0..y1 {
            let ty = (y / side) as i32;
            let ly = y % side;
            let row_off = y * w;
            for x in x0..x1 {
                let tx = (x / side) as i32;
                let lx = x % side;
                let tile_idx = ly * TILE_SIZE + lx;
                let mut acc = [0.0_f32; 4];
                for layer in &self.layers {
                    if !layer.visible {
                        continue;
                    }
                    let Some(tile) = layer.tiles.tile_at(tx, ty) else {
                        continue;
                    };
                    let mask_cov = match &layer.mask {
                        Some(mask) => match mask.tile_at(tx, ty) {
                            Some(values) => values[tile_idx],
                            None => continue,
                        },
                        None => 1.0,
                    };
                    let coverage = (layer.opacity * mask_cov).clamp(0.0, 1.0);
                    acc = composite_pixel(acc, tile.pixels()[tile_idx], layer.blend_mode, coverage);
                }
                out[row_off + x] = premul_linear_to_straight_linear(acc);
            }
        }
        Ok(())
    }

    /// Renders a single layer's pixels within `rect` into `out` (straight sRGB RGBA8 over a
    /// subtle checkerboard for transparent pixels), honoring layer visibility, opacity, and mask.
    pub fn render_layer_region_rgba8_into(
        &self,
        index: usize,
        rect: TileRect,
        out: &mut [[u8; 4]],
    ) -> Result<(), ImageDocError> {
        let layer = self
            .layers
            .get(index)
            .ok_or(ImageDocError::MissingLayer(index))?;
        let w = self.width as usize;
        let h = self.height as usize;
        let expected = w.saturating_mul(h);
        if out.len() != expected {
            return Err(ImageDocError::InvalidMaskLength {
                expected,
                actual: out.len(),
            });
        }
        let x0 = rect.x.min(w);
        let y0 = rect.y.min(h);
        let x1 = rect.x.saturating_add(rect.width).min(w);
        let y1 = rect.y.saturating_add(rect.height).min(h);
        let side = TILE_SIZE;
        for y in y0..y1 {
            let ty = (y / side) as i32;
            let ly = y % side;
            let row_off = y * w;
            for x in x0..x1 {
                let bg = preview_checker_rgba(x, y, !layer.visible);
                if !layer.visible {
                    out[row_off + x] = bg;
                    continue;
                }
                let tx = (x / side) as i32;
                let lx = x % side;
                let tile_idx = ly * TILE_SIZE + lx;
                let Some(tile) = layer.tiles.tile_at(tx, ty) else {
                    out[row_off + x] = bg;
                    continue;
                };
                let mask_cov = match &layer.mask {
                    Some(mask) => match mask.tile_at(tx, ty) {
                        Some(values) => values[tile_idx],
                        None => 0.0,
                    },
                    None => 1.0,
                };
                let coverage = (layer.opacity * mask_cov).clamp(0.0, 1.0);
                let src = composite_pixel(
                    [0.0; 4],
                    tile.pixels()[tile_idx],
                    BlendMode::Normal,
                    coverage,
                );
                let srgb = premul_linear_to_rgba8_srgb(src);
                out[row_off + x] = blend_srgb_over_bg(bg, srgb);
            }
        }
        Ok(())
    }

    /// Computes a deterministic preview buffer for `channel` (and `active_layer` when
    /// `channel == ImagePreviewChannel::ActiveLayer`) without mutating dirty-tile flags.
    pub fn preview_rgba8_pixels(
        &self,
        channel: ImagePreviewChannel,
        active_layer: usize,
    ) -> Result<Vec<[u8; 4]>, ImageDocError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let full = TileRect::new(0, 0, w, h);
        let mut out = vec![[0_u8; 4]; w * h];
        match channel {
            ImagePreviewChannel::ActiveLayer => {
                let clamped = active_layer.min(self.layers.len().saturating_sub(1));
                self.render_layer_region_rgba8_into(clamped, full, &mut out)?;
            }
            ImagePreviewChannel::Composite
            | ImagePreviewChannel::Orm
            | ImagePreviewChannel::Normal => {
                let mut linear = vec![[0.0_f32; 4]; w * h];
                self.composite_region_linear_into(full, &mut linear)?;
                let (avg_rough, avg_metal) = self.effective_layer_pbr_defaults();
                fill_channel_preview_region(
                    channel, &linear, w, h, full, avg_rough, avg_metal, &mut out,
                );
            }
        }
        Ok(out)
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
        Self::from_habit_canvas_scaled(canvas, width, height)
    }

    /// Imports an existing Habit [`TexturePaintCanvas`] into a single-layer [`ImageDocument`]
    /// of `(width, height)`, copying 1:1 when sizes match or upsampling via exact block mapping
    /// so untouched Habit texels round-trip bit-exact through [`Self::sync_to_habit_canvas`].
    pub fn from_habit_canvas_scaled(
        canvas: &TexturePaintCanvas,
        width: u32,
        height: u32,
    ) -> Result<Self, ImageDocError> {
        let mut doc = Self::new(width, height)?;
        let expected = canvas.width.saturating_mul(canvas.height);
        if canvas.width == 0 || canvas.height == 0 || canvas.pixels.len() != expected {
            return Err(ImageDocError::ZeroDimensions {
                width: 0,
                height: 0,
            });
        }
        let dst_w = width as usize;
        let dst_h = height as usize;
        if canvas.width == dst_w && canvas.height == dst_h {
            doc.layers[0].tiles = rgba8_pixels_to_tile_store(width, height, &canvas.pixels)?;
        } else {
            let mut scaled = Vec::with_capacity(dst_w.saturating_mul(dst_h));
            for dy in 0..dst_h {
                let sy = (dy * canvas.height) / dst_h;
                let src_row = sy * canvas.width;
                for dx in 0..dst_w {
                    let sx = (dx * canvas.width) / dst_w;
                    scaled.push(canvas.pixels[src_row + sx]);
                }
            }
            doc.layers[0].tiles = rgba8_pixels_to_tile_store(width, height, &scaled)?;
        }
        doc.stroke_count = canvas.stroke_count;
        doc.mark_all_dirty()?;
        Ok(doc)
    }

    /// Composites this document into an existing Habit [`TexturePaintCanvas`].
    ///
    /// - When dimensions match (e.g. 64×64 → 64×64), pixels transfer 1:1.
    /// - When dimensions differ (e.g. 512×512 → 64×64), pixels are box-filtered in
    ///   linear light so high-res multi-layer work previews accurately in Habit Studio.
    /// - Takes an undoable `canvas.snapshot()` and records `mark_override` on modified texels
    ///   whenever any pixel changes.
    pub fn sync_to_habit_canvas(
        &self,
        canvas: &mut TexturePaintCanvas,
    ) -> Result<(), ImageDocError> {
        let _ = self.sync_to_habit_canvas_returning_changed(canvas)?;
        Ok(())
    }

    pub(crate) fn sync_to_habit_canvas_returning_changed(
        &self,
        canvas: &mut TexturePaintCanvas,
    ) -> Result<bool, ImageDocError> {
        if canvas.width == 0 || canvas.height == 0 {
            return Err(ImageDocError::ZeroDimensions {
                width: canvas.width as u32,
                height: canvas.height as u32,
            });
        }
        let next_pixels =
            if canvas.width == self.width as usize && canvas.height == self.height as usize {
                self.composite_rgba8_pixels()?
            } else {
                let linear = self.composite_linear_straight()?;
                resample_linear_to_rgba8_srgb(
                    &linear,
                    self.width as usize,
                    self.height as usize,
                    canvas.width,
                    canvas.height,
                )
            };
        if next_pixels == canvas.pixels {
            return Ok(false);
        }
        canvas.snapshot();
        for (i, pixel) in next_pixels.iter().enumerate() {
            if canvas.pixels.get(i) != Some(pixel) {
                canvas.mark_override(i);
            }
        }
        canvas.pixels = next_pixels;
        Ok(true)
    }

    /// Creates a standard 64×64 Habit [`TexturePaintCanvas`] from this document.
    pub fn to_habit_canvas(&self) -> Result<TexturePaintCanvas, ImageDocError> {
        let mut canvas = TexturePaintCanvas::default();
        self.sync_to_habit_canvas(&mut canvas)?;
        canvas.undo_stack.clear();
        canvas.redo_stack.clear();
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

/// Selectable preview channel for the live Image & PBR Studio viewport canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImagePreviewChannel {
    /// Full multi-layer W3C composited albedo preview.
    #[default]
    Composite,
    /// Isolated active layer preview (transparent regions shown on a checkerboard).
    ActiveLayer,
    /// Live PBR Occlusion / Roughness / Metallic channel preview (`R=AO, G=Roughness, B=Metallic`).
    Orm,
    /// Live tangent-space normal preview derived from the composited luminance relief.
    Normal,
}

impl ImagePreviewChannel {
    /// Cycles `Composite -> ActiveLayer -> Orm -> Normal -> Composite`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Composite => Self::ActiveLayer,
            Self::ActiveLayer => Self::Orm,
            Self::Orm => Self::Normal,
            Self::Normal => Self::Composite,
        }
    }

    /// Short UI badge label for this channel.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Composite => "ALBEDO",
            Self::ActiveLayer => "LAYER",
            Self::Orm => "ORM",
            Self::Normal => "NORMAL",
        }
    }

    /// Stable serialization key for this preview channel.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Composite => "composite",
            Self::ActiveLayer => "active_layer",
            Self::Orm => "orm",
            Self::Normal => "normal",
        }
    }

    /// Parses a serialized preview channel key strictly.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "composite" => Some(Self::Composite),
            "active_layer" => Some(Self::ActiveLayer),
            "orm" => Some(Self::Orm),
            "normal" => Some(Self::Normal),
            _ => None,
        }
    }
}

/// Dirty-tile-driven preview cache for [`ImageDocument`] so idle UI frames perform zero
/// recompositing and localized brush strokes only update affected 64×64 tiles.
#[derive(Clone, Debug, Default)]
pub struct ImagePreviewCache {
    pub width: u32,
    pub height: u32,
    pub channel: ImagePreviewChannel,
    pub active_layer: usize,
    composite_linear: Vec<[f32; 4]>,
    preview_rgba: Vec<[u8; 4]>,
    pub update_count: u64,
    pub last_dirty_tiles: usize,
    valid: bool,
}

impl ImagePreviewCache {
    /// Marks the cached buffers invalid so the next [`Self::sync`] performs a full rebuild.
    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    /// Returns `true` when the cache holds valid preview pixels matching `doc`, `channel`,
    /// and `active_layer` with no pending dirty tiles on `doc`.
    #[must_use]
    pub fn is_valid_for(
        &self,
        doc: &ImageDocument,
        channel: ImagePreviewChannel,
        active_layer: usize,
    ) -> bool {
        let clamped = active_layer.min(doc.layer_count().saturating_sub(1));
        self.valid
            && self.width == doc.width()
            && self.height == doc.height()
            && self.channel == channel
            && (channel != ImagePreviewChannel::ActiveLayer || self.active_layer == clamped)
            && doc.dirty_tiles().is_empty()
            && self.preview_rgba.len() == (self.width as usize).saturating_mul(self.height as usize)
    }

    /// Cached straight sRGB RGBA8 preview pixels (`width * height`).
    #[must_use]
    pub fn pixels(&self) -> &[[u8; 4]] {
        &self.preview_rgba
    }

    /// Incrementally synchronizes the cached preview with `doc` using `doc`'s dirty-tile queue.
    ///
    /// Returns `Ok(false)` on idle frames when nothing changed (zero pixels recomposited).
    /// Returns `Ok(true)` when a dirty-tile or channel/layer update was applied.
    pub fn sync(
        &mut self,
        doc: &mut ImageDocument,
        channel: ImagePreviewChannel,
        active_layer: usize,
    ) -> Result<bool, ImageDocError> {
        let w = doc.width();
        let h = doc.height();
        let wu = w as usize;
        let hu = h as usize;
        let clamped_layer = active_layer.min(doc.layer_count().saturating_sub(1));
        let full_rebuild = !self.valid
            || self.width != w
            || self.height != h
            || self.composite_linear.len() != wu * hu
            || self.preview_rgba.len() != wu * hu;
        let view_changed = self.channel != channel
            || (channel == ImagePreviewChannel::ActiveLayer && self.active_layer != clamped_layer);
        let dirty = doc.take_dirty_tiles();

        if !full_rebuild && dirty.is_empty() && !view_changed {
            return Ok(false);
        }

        let full_rect = TileRect::new(0, 0, wu, hu);
        let (avg_rough, avg_metal) = doc.effective_layer_pbr_defaults();

        if full_rebuild {
            self.width = w;
            self.height = h;
            self.composite_linear.resize(wu * hu, [0.0; 4]);
            self.preview_rgba.resize(wu * hu, [0; 4]);
            doc.composite_region_linear_into(full_rect, &mut self.composite_linear)?;
            match channel {
                ImagePreviewChannel::ActiveLayer => {
                    doc.render_layer_region_rgba8_into(
                        clamped_layer,
                        full_rect,
                        &mut self.preview_rgba,
                    )?;
                }
                _ => {
                    fill_channel_preview_region(
                        channel,
                        &self.composite_linear,
                        wu,
                        hu,
                        full_rect,
                        avg_rough,
                        avg_metal,
                        &mut self.preview_rgba,
                    );
                }
            }
            self.channel = channel;
            self.active_layer = clamped_layer;
            self.valid = true;
            self.last_dirty_tiles = dirty.len().max(1);
            self.update_count = self.update_count.saturating_add(1);
            return Ok(true);
        }

        // Update dirty tiles in `composite_linear` first (only the affected 64×64 tiles).
        let mut dirty_rects = Vec::with_capacity(dirty.len());
        for coord in &dirty {
            let x0 = coord.x.saturating_mul(DEFAULT_TILE_SIZE).min(wu);
            let y0 = coord.y.saturating_mul(DEFAULT_TILE_SIZE).min(hu);
            let x1 = x0.saturating_add(DEFAULT_TILE_SIZE).min(wu);
            let y1 = y0.saturating_add(DEFAULT_TILE_SIZE).min(hu);
            if x0 < x1 && y0 < y1 {
                let rect = TileRect::new(x0, y0, x1 - x0, y1 - y0);
                doc.composite_region_linear_into(rect, &mut self.composite_linear)?;
                dirty_rects.push(rect);
            }
        }

        if view_changed {
            match channel {
                ImagePreviewChannel::ActiveLayer => {
                    doc.render_layer_region_rgba8_into(
                        clamped_layer,
                        full_rect,
                        &mut self.preview_rgba,
                    )?;
                }
                _ => {
                    fill_channel_preview_region(
                        channel,
                        &self.composite_linear,
                        wu,
                        hu,
                        full_rect,
                        avg_rough,
                        avg_metal,
                        &mut self.preview_rgba,
                    );
                }
            }
        } else {
            for rect in dirty_rects {
                match channel {
                    ImagePreviewChannel::ActiveLayer => {
                        doc.render_layer_region_rgba8_into(
                            clamped_layer,
                            rect,
                            &mut self.preview_rgba,
                        )?;
                    }
                    ImagePreviewChannel::Composite => {
                        fill_channel_preview_region(
                            channel,
                            &self.composite_linear,
                            wu,
                            hu,
                            rect,
                            avg_rough,
                            avg_metal,
                            &mut self.preview_rgba,
                        );
                    }
                    ImagePreviewChannel::Orm | ImagePreviewChannel::Normal => {
                        // Expand by 1px halo so 3×3 Sobel/AO neighborhoods across tile edges stay exact.
                        let hx0 = rect.x.saturating_sub(1);
                        let hy0 = rect.y.saturating_sub(1);
                        let hx1 = rect.x.saturating_add(rect.width).saturating_add(1).min(wu);
                        let hy1 = rect.y.saturating_add(rect.height).saturating_add(1).min(hu);
                        let halo = TileRect::new(hx0, hy0, hx1 - hx0, hy1 - hy0);
                        fill_channel_preview_region(
                            channel,
                            &self.composite_linear,
                            wu,
                            hu,
                            halo,
                            avg_rough,
                            avg_metal,
                            &mut self.preview_rgba,
                        );
                    }
                }
            }
        }

        self.channel = channel;
        self.active_layer = clamped_layer;
        self.last_dirty_tiles = dirty.len();
        self.update_count = self.update_count.saturating_add(1);
        Ok(true)
    }
}

#[inline]
fn preview_checker_rgba(x: usize, y: usize, dimmed: bool) -> [u8; 4] {
    let dark = ((x / 8) + (y / 8)).is_multiple_of(2);
    if dimmed {
        if dark {
            [28, 32, 40, 255]
        } else {
            [36, 40, 50, 255]
        }
    } else if dark {
        [44, 50, 62, 255]
    } else {
        [56, 63, 78, 255]
    }
}

#[inline]
fn blend_srgb_over_bg(bg: [u8; 4], fg: [u8; 4]) -> [u8; 4] {
    if fg[3] == 255 {
        return fg;
    }
    if fg[3] == 0 {
        return bg;
    }
    let a = f32::from(fg[3]) / 255.0;
    let inv = 1.0 - a;
    [
        (f32::from(fg[0]) * a + f32::from(bg[0]) * inv).round() as u8,
        (f32::from(fg[1]) * a + f32::from(bg[1]) * inv).round() as u8,
        (f32::from(fg[2]) * a + f32::from(bg[2]) * inv).round() as u8,
        255,
    ]
}

#[inline]
fn linear_luma(px: [f32; 4]) -> f32 {
    (0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).clamp(0.0, 1.0)
}

#[allow(clippy::too_many_arguments)]
fn fill_channel_preview_region(
    channel: ImagePreviewChannel,
    composite_linear: &[[f32; 4]],
    width: usize,
    height: usize,
    rect: TileRect,
    avg_roughness: f32,
    avg_metallic: f32,
    out: &mut [[u8; 4]],
) {
    let x0 = rect.x.min(width);
    let y0 = rect.y.min(height);
    let x1 = rect.x.saturating_add(rect.width).min(width);
    let y1 = rect.y.saturating_add(rect.height).min(height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cfg = PbrAuthoringConfig::default();
    let base_rough = (cfg.base_roughness * 0.5 + avg_roughness * 0.5).clamp(0.04, 0.98);
    let base_metal = (cfg.base_metallic * 0.5 + avg_metallic * 0.5).clamp(0.0, 1.0);

    let sample_luma = |sx: isize, sy: isize| -> f32 {
        let cx = sx.clamp(0, width.saturating_sub(1) as isize) as usize;
        let cy = sy.clamp(0, height.saturating_sub(1) as isize) as usize;
        linear_luma(composite_linear[cy * width + cx])
    };

    for y in y0..y1 {
        let row = y * width;
        for x in x0..x1 {
            let px = composite_linear[row + x];
            out[row + x] = match channel {
                ImagePreviewChannel::Composite | ImagePreviewChannel::ActiveLayer => {
                    let srgb = [
                        linear_to_srgb_u8(px[0]),
                        linear_to_srgb_u8(px[1]),
                        linear_to_srgb_u8(px[2]),
                        (px[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                    ];
                    blend_srgb_over_bg(preview_checker_rgba(x, y, false), srgb)
                }
                ImagePreviewChannel::Orm => {
                    let ix = x as isize;
                    let iy = y as isize;
                    let center = linear_luma(px);
                    let avg_nb = (sample_luma(ix - 1, iy)
                        + sample_luma(ix + 1, iy)
                        + sample_luma(ix, iy - 1)
                        + sample_luma(ix, iy + 1))
                        * 0.25;
                    let cavity = (avg_nb - center).max(0.0);
                    let ao = (1.0 - cavity * 2.5).clamp(0.15, 1.0);
                    let rough = (base_rough + (0.5 - center) * cfg.luminance_roughness_contrast)
                        .clamp(0.04, 0.98);
                    let metal =
                        (base_metal + center * cfg.luminance_metallic_contrast).clamp(0.0, 1.0);
                    [
                        (ao * 255.0).round() as u8,
                        (rough * 255.0).round() as u8,
                        (metal * 255.0).round() as u8,
                        255,
                    ]
                }
                ImagePreviewChannel::Normal => {
                    let ix = x as isize;
                    let iy = y as isize;
                    let tl = sample_luma(ix - 1, iy - 1);
                    let tc = sample_luma(ix, iy - 1);
                    let tr = sample_luma(ix + 1, iy - 1);
                    let ml = sample_luma(ix - 1, iy);
                    let mr = sample_luma(ix + 1, iy);
                    let bl = sample_luma(ix - 1, iy + 1);
                    let bc = sample_luma(ix, iy + 1);
                    let br = sample_luma(ix + 1, iy + 1);
                    let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
                    let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);
                    let strength = 2.4_f32;
                    let nx = -gx * strength;
                    let ny = -gy * strength;
                    let nz = 1.0_f32;
                    let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                    [
                        (((nx * inv_len) * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                        (((ny * inv_len) * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                        (((nz * inv_len) * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                        255,
                    ]
                }
            };
        }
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

    #[test]
    fn preview_cache_idle_frame_is_noop_and_dirty_tile_matches_full_composite() {
        let mut doc = ImageDocument::with_background_srgb(128, 128, [216, 198, 174, 255])
            .expect("128x128 doc");
        let mut cache = ImagePreviewCache::default();

        assert!(
            cache
                .sync(&mut doc, ImagePreviewChannel::Composite, 0)
                .expect("initial sync")
        );
        assert_eq!(cache.update_count, 1);
        assert!(cache.is_valid_for(&doc, ImagePreviewChannel::Composite, 0));

        // Idle frame: no dirty tiles, no channel change => zero recomposite work.
        assert!(
            !cache
                .sync(&mut doc, ImagePreviewChannel::Composite, 0)
                .expect("idle sync")
        );
        assert_eq!(cache.update_count, 1);

        // Localized stroke in bottom-right tile (tile (1,1) of 2x2 64px tiles).
        let dab = [StylusDab::new([108.0, 108.0], 0.85, 20.0, -10.0, 30.0)];
        doc.paint_stylus_stroke(0, &dab, [224, 68, 42, 255], BrushOptions::new(0.8))
            .expect("paint localized dab");
        assert!(
            cache
                .sync(&mut doc, ImagePreviewChannel::Composite, 0)
                .expect("dirty sync")
        );
        assert_eq!(cache.update_count, 2);
        assert!(cache.last_dirty_tiles >= 1 && cache.last_dirty_tiles < 4);
        assert_eq!(
            cache.pixels(),
            doc.composite_rgba8_pixels().unwrap().as_slice()
        );

        // Switching to ORM and Normal produces distinct, non-flat previews.
        assert!(
            cache
                .sync(&mut doc, ImagePreviewChannel::Orm, 0)
                .expect("orm sync")
        );
        let orm_pixels = cache.pixels().to_vec();
        assert_ne!(orm_pixels, doc.composite_rgba8_pixels().unwrap());

        assert!(
            cache
                .sync(&mut doc, ImagePreviewChannel::Normal, 0)
                .expect("normal sync")
        );
        let normal_pixels = cache.pixels().to_vec();
        assert_ne!(normal_pixels, orm_pixels);
        assert!(
            normal_pixels.iter().any(|px| px[0] != 128 || px[1] != 128),
            "painted stroke edge must yield non-flat tangent normal preview"
        );
    }
}
