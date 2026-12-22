//! Interactive state engines for CAD, Geo, Image/Texture Paint, Dev Self-Host, and Audio/DAW Studios.

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use asset_db::{AssetDb, AssetId, AssetKind, AssetRevision, SubscriberId};
use crate::session::SOURCE;
use live_link::{
    EdlClipSpec, LevelBiome, LiveDocument, MaterialSpec, PlayableLevel, export_dem_contour_svg,
    export_edl_text, export_parametric_gcode, export_parametric_step_ap214,
    export_pcb_excellon_drl, export_pcb_gerber_rs274x, generate_synthetic_dem_ascii,
    step_brep_summary,
};
use mediaio::{encode_pcm16_stereo_wav_bytes, encode_pcm16_wav_bytes, export_rgba_png_bytes};

const CAD_SOLID_NAMES: [&str; 3] = ["filleted_bracket", "flanged_plate", "chamfered_block"];
const GEO_PRESETS: [(&str, LevelBiome); 3] = [
    ("alpine_ridge", LevelBiome::Alpine),
    ("volcanic_caldera", LevelBiome::Volcanic),
    ("river_canyon", LevelBiome::Forest),
];
pub(crate) const PAINT_PALETTE: [[u8; 4]; 6] = [
    [235, 140, 52, 255],  // Forge Amber
    [68, 178, 224, 255],  // Glacier Cyan
    [88, 186, 98, 255],   // Alpine Moss
    [214, 72, 64, 255],   // Volcanic Ember
    [232, 232, 238, 255], // Chalk White
    [34, 38, 46, 255],    // Slate Charcoal
];

#[derive(Debug, Clone)]
pub struct CadStudioState {
    pub solid_kind_idx: usize,
    pub dims_m: [f32; 3],
    pub fillet_r_m: f32,
    pub last_step_bytes: usize,
    pub last_stl_bytes: usize,
    pub last_gcode_bytes: usize,
    pub last_tri_count: usize,
    pub last_vert_count: usize,
    pub last_step_face_count: usize,
}

impl Default for CadStudioState {
    fn default() -> Self {
        Self {
            solid_kind_idx: 0,
            dims_m: [0.24, 0.14, 0.08],
            fillet_r_m: 0.012,
            last_step_bytes: 0,
            last_stl_bytes: 0,
            last_gcode_bytes: 0,
            last_tri_count: 0,
            last_vert_count: 0,
            last_step_face_count: 0,
        }
    }
}

impl CadStudioState {
    pub fn solid_name(&self) -> &'static str {
        CAD_SOLID_NAMES[self.solid_kind_idx % CAD_SOLID_NAMES.len()]
    }

    pub fn cycle_solid(&mut self) {
        self.solid_kind_idx = (self.solid_kind_idx + 1) % CAD_SOLID_NAMES.len();
    }

    pub fn adjust_fillet(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let min_dim = self.dims_m[0].min(self.dims_m[1]).min(self.dims_m[2]);
        let max_fillet = (min_dim * 0.45).max(0.0);
        self.fillet_r_m = (self.fillet_r_m + delta).clamp(0.0, max_fillet);
    }

    pub fn adjust_scale(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        let factor = (1.0 + delta).clamp(0.25, 4.0);
        for d in &mut self.dims_m {
            *d = (*d * factor).clamp(0.02, 10.0);
        }
        let min_dim = self.dims_m[0].min(self.dims_m[1]).min(self.dims_m[2]);
        let max_fillet = (min_dim * 0.45).max(0.0);
        self.fillet_r_m = self.fillet_r_m.clamp(0.0, max_fillet);
    }

    pub fn export_step_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let part_name = self.solid_name();
        let step_text = export_parametric_step_ap214(part_name, self.dims_m, self.fillet_r_m)?;

        // Derive vertex, face, and fan-triangulated triangle counts directly from the exported STEP B-rep.
        let summary = step_brep_summary(&step_text);
        let step_face_count = summary.face_count;
        let vert_count = summary.vertex_count.max(1);
        let tri_count = summary.triangle_count.max(1);

        let rec = doc
            .publish_cad_part(
                part_name,
                [
                    f64::from(self.dims_m[0]),
                    f64::from(self.dims_m[1]),
                    f64::from(self.dims_m[2]),
                ],
                MaterialSpec::aluminum_6061(),
                vert_count,
                tri_count,
            )
            .map_err(|e| e.to_string())?;

        let uri = format!("cad://exports/{part_name}.step");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "STEP-AP214".into());
        meta.insert("part".into(), part_name.into());
        meta.insert("fillet_r_m".into(), format!("{:.4}", self.fillet_r_m));
        meta.insert("step_faces".into(), step_face_count.to_string());
        meta.insert("verts".into(), vert_count.to_string());
        meta.insert("tris".into(), tri_count.to_string());

        let step_bytes = step_text.as_bytes().to_vec();
        self.last_step_bytes = step_bytes.len();
        self.last_tri_count = tri_count;
        self.last_vert_count = vert_count;
        self.last_step_face_count = step_face_count;

        let step_id = doc.db.upsert(&uri, AssetKind::Generic, step_bytes, meta);
        let _ = doc.db.add_dependency(step_id, rec.asset_id);

        Ok((uri, step_text))
    }

    /// Updates CAD metrics from an authoritative `brep-kernel` solid and tessellation.
    pub fn apply_real_brep_metrics(
        &mut self,
        face_count: usize,
        vert_count: usize,
        tri_count: usize,
        step_bytes: usize,
    ) {
        self.last_step_face_count = face_count;
        self.last_vert_count = vert_count;
        self.last_tri_count = tri_count;
        self.last_step_bytes = step_bytes;
    }

    pub fn export_gcode_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let part_name = self.solid_name();
        let gcode = export_parametric_gcode(part_name, self.dims_m, self.fillet_r_m)?;
        let bytes = gcode.as_bytes().to_vec();
        self.last_gcode_bytes = bytes.len();
        let uri = format!("cad://cam/{part_name}.nc");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "RS274-GCODE".into());
        meta.insert("part".into(), part_name.into());
        meta.insert("fillet_r_m".into(), format!("{:.4}", self.fillet_r_m));
        doc.db.upsert(&uri, AssetKind::Generic, bytes, meta);
        Ok((uri, gcode))
    }

    /// Exports STEP AP214 for an explicit additive OCCT B-rep preset via the single-truth
    /// `CadWorkspace` and publishes into `LiveDocument`.
    ///
    /// Fails closed with a clear error when OCCT is absent. Publishes real tessellated mesh
    /// vertex and triangle counts (never `faces * 2` or B-rep vertex counts as mesh counts).
    pub fn export_occt_brep_step_and_publish(
        &mut self,
        preset: crate::cad_workspace::OcctBrepPreset,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let ws = crate::cad_workspace::CadWorkspace::from_occt_brep_preset(preset, self)?;
        let step = ws.export_step_ap214()?;
        let tess = ws.tessellate()?;
        let part_name = ws.part_id();
        let step_face_count = step.counts.faces as usize;
        let vert_count = tess.vertices.len();
        let tri_count = tess.triangles.len();

        let rec = doc
            .publish_cad_part(
                part_name,
                [
                    f64::from(self.dims_m[0]),
                    f64::from(self.dims_m[1]),
                    f64::from(self.dims_m[2]),
                ],
                MaterialSpec::aluminum_6061(),
                vert_count,
                tri_count,
            )
            .map_err(|e| e.to_string())?;

        let uri = format!("cad://exports/{part_name}.step");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "STEP-AP214".into());
        meta.insert("engine".into(), "brep-kernel::occt_native".into());
        meta.insert("part".into(), part_name.into());
        meta.insert("fillet_r_m".into(), format!("{:.4}", self.fillet_r_m));
        meta.insert("step_faces".into(), step_face_count.to_string());
        meta.insert("edges".into(), step.counts.edges.to_string());
        meta.insert("brep_verts".into(), step.counts.vertices.to_string());
        meta.insert("verts".into(), vert_count.to_string());
        meta.insert("tris".into(), tri_count.to_string());

        let step_bytes = step.step_bytes;
        self.last_step_bytes = step_bytes.len();
        self.last_tri_count = tri_count;
        self.last_vert_count = vert_count;
        self.last_step_face_count = step_face_count;

        let step_id = doc.db.upsert(&uri, AssetKind::Generic, step_bytes, meta);
        let _ = doc.db.add_dependency(step_id, rec.asset_id);

        Ok((uri, step.step_text))
    }

    /// Exports backplot-verified RS-274 CNC G-code for an explicit additive OCCT B-rep preset
    /// via the single-truth `CadWorkspace` and publishes into `LiveDocument`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_gcode_and_publish(
        &mut self,
        preset: crate::cad_workspace::OcctBrepPreset,
        doc: &mut LiveDocument,
        mode: crate::cad_workspace::CamPlanMode,
    ) -> Result<(String, String), String> {
        let ws = crate::cad_workspace::CadWorkspace::from_occt_brep_preset(preset, self)?;
        let cam_opts = ws.recommended_cam_options()?;
        let cam_art = ws.export_cam_gcode_with_mode(&cam_opts, mode)?;
        let part_name = ws.part_id();
        let gcode = cam_art.plan.gcode;
        let bytes = gcode.as_bytes().to_vec();
        self.last_gcode_bytes = bytes.len();
        let uri = format!("cad://cam/{part_name}.nc");
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "RS274-GCODE".into());
        meta.insert("engine".into(), cam_art.mode.engine_tag().into());
        meta.insert("part".into(), part_name.into());
        meta.insert("fillet_r_m".into(), format!("{:.4}", self.fillet_r_m));
        doc.db.upsert(&uri, AssetKind::Generic, bytes, meta);
        Ok((uri, gcode))
    }
}

#[derive(Debug, Clone)]
pub struct GeoStudioState {
    pub preset_idx: usize,
    pub elevation_scale: f32,
    pub seed: u64,
    pub loaded_dem_name: String,
    pub last_dem_dims: (usize, usize),
    pub last_svg_bytes: usize,
}

impl Default for GeoStudioState {
    fn default() -> Self {
        Self {
            preset_idx: 0,
            elevation_scale: 14.0,
            seed: 42,
            loaded_dem_name: GEO_PRESETS[0].0.to_string(),
            last_dem_dims: (0, 0),
            last_svg_bytes: 0,
        }
    }
}

impl GeoStudioState {
    pub fn preset_name(&self) -> &'static str {
        GEO_PRESETS[self.preset_idx % GEO_PRESETS.len()].0
    }

    pub fn biome(&self) -> LevelBiome {
        GEO_PRESETS[self.preset_idx % GEO_PRESETS.len()].1
    }

    pub fn cycle_preset(&mut self) {
        self.preset_idx = (self.preset_idx + 1) % GEO_PRESETS.len();
        self.loaded_dem_name = self.preset_name().to_string();
    }

    pub fn adjust_elevation(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        self.elevation_scale = (self.elevation_scale + delta).clamp(1.0, 80.0);
    }

    pub fn build_playable_level(&mut self, doc: &mut LiveDocument) -> Result<PlayableLevel, String> {
        let preset = self.preset_name();
        let grid_size = 33usize;
        let asc = generate_synthetic_dem_ascii(preset, grid_size, self.seed)?;
        let mut level = PlayableLevel::from_esri_ascii_dem(preset, &asc, 96.0, self.elevation_scale)
            .map_err(|e| e.to_string())?;
        level.biome = self.biome();

        let level_text = level.to_text().map_err(|e| e.to_string())?;
        let uri = format!("geo://levels/{preset}.bslevel");
        let mut meta = BTreeMap::new();
        meta.insert("preset".into(), preset.into());
        meta.insert("biome".into(), level.biome.as_str().into());
        meta.insert("dims".into(), format!("{grid_size}x{grid_size}"));
        doc.db
            .upsert(uri, AssetKind::Scene, level_text.into_bytes(), meta);

        self.loaded_dem_name = preset.to_string();
        self.last_dem_dims = (grid_size, grid_size);
        Ok(level)
    }

    pub fn export_contour_svg_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let level = self.build_playable_level(doc)?;
        let hf = level
            .heightfield
            .as_ref()
            .ok_or_else(|| "DEM build produced no heightfield".to_string())?;
        let svg = export_dem_contour_svg(
            &level.name,
            hf.ncols,
            hf.nrows,
            &hf.heights,
            level.biome.as_str(),
        )?;
        self.last_svg_bytes = svg.len();
        let uri = format!("geo://maps/{}.svg", level.name);
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "svg_topo_contours".into());
        meta.insert("biome".into(), level.biome.as_str().into());
        meta.insert("grid".into(), format!("{}x{}", hf.ncols, hf.nrows));
        doc.db
            .upsert(&uri, AssetKind::Generic, svg.as_bytes().to_vec(), meta);
        Ok((uri, svg))
    }
}

pub(crate) const PREVIEW: &str = "dcc://hero/albedo_preview";
pub(crate) const MESH: &str = "dcc://hero/character_mesh";
pub(crate) const EXPORTED_PNG: &str = "exports://hero/painted_albedo.png";

/// Deterministic canonical DCC stage mesh descriptor derived from `dcc_stage::DccStageSession::new()`.
/// Cached once so repeated `rebind=true` and `apply_session` reloads remain byte-identical.
pub(crate) fn default_dcc_stage_mesh_descriptor_bytes() -> &'static [u8] {
    static DEFAULT_DESCRIPTOR: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    DEFAULT_DESCRIPTOR
        .get_or_init(|| {
            crate::dcc_stage::DccStageSession::new()
                .map(|session| session.deterministic_mesh_descriptor_bytes())
                .unwrap_or_else(|_| b"dcc_stage=v1;stage=default_dcc_stage;clip=biped_walk;t=0.0000;usd=none;bones=0;verts=0;tris=0;min=0.0000,0.0000,0.0000;max=0.0000,0.0000,0.0000".to_vec())
        })
        .as_slice()
}

#[derive(Debug, Clone)]
struct DccPreview {
    observer: SubscriberId,
    source: Option<AssetId>,
    error: Option<String>,
    pending_upload: bool,
}

fn validate_rgba(width: usize, height: usize, bytes: usize) -> Result<(), String> {
    if (width, height) != (64, 64)
        || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(bytes)
    {
        return Err("expected a complete 64x64 RGBA8 hero texture".into());
    }
    Ok(())
}

fn source_pin(db: &AssetDb, bound: Option<AssetId>) -> Result<AssetRevision, String> {
    let source = db.get_by_uri(SOURCE).ok_or("missing hero source")?;
    if bound.is_some_and(|id| id != source.id) {
        return Err("hero source was replaced, rebind the DCC preset".into());
    }
    let pin = db.source_revision(source.id).map_err(|e| e.to_string())?;
    validate_hero_layout(&pin, source.payload.len())?;
    Ok(pin)
}

pub(crate) fn validate_hero_layout(pin: &AssetRevision, bytes: usize) -> Result<(), String> {
    let dimension = |key: &str| pin.metadata.get(key).and_then(|s| s.parse().ok()).unwrap_or(0);
    validate_rgba(dimension("width"), dimension("height"), bytes)?;
    if pin.kind != AssetKind::Texture || pin.format() != Some("rgba8")
        || pin.metadata.len() != 4
        || pin.metadata.get("strokes").and_then(|s| s.parse::<u64>().ok()).is_none()
    {
        return Err("invalid hero source kind, format or layout".into());
    }
    Ok(())
}

fn binding(pin: &AssetRevision, generation: u64) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("material".into(), "hero/base_color".into()),
        ("source_generation".into(), generation.to_string()),
        ("source_id".into(), pin.id.0.to_string()),
        ("source_uri".into(), pin.uri.clone()),
        ("source_version".into(), pin.version.to_string()),
        ("source_sha256".into(), pin.payload_sha256.clone()),
        ("source_manifest_sha256".into(), pin.manifest_sha256.clone()),
        ("source_layout".into(), "64x64/rgba8/srgb/straight/top-left".into()),
    ])
}

// Assigned graphs own the base layer. Track where a dab was actually applied,
// even when it produced the same RGBA value as a later graph evaluation.
#[derive(Debug, Clone)]
struct PaintLayer {
    source: Option<AssetRevision>,
    mask: Vec<bool>,
    undo: Vec<Vec<bool>>,
    redo: Vec<Vec<bool>>,
}

#[derive(Debug, Clone)]
pub struct TexturePaintCanvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
    pub brush_color: [u8; 4],
    pub brush_radius: f32,
    pub eraser: bool,
    pub last_png_bytes: usize,
    pub undo_stack: Vec<Vec<[u8; 4]>>,
    pub redo_stack: Vec<Vec<[u8; 4]>>,
    pub stroke_count: u64,
    pub(crate) palette_idx: usize,
    generation: u64,
    preview: Option<DccPreview>,
    layer: Option<PaintLayer>,
    dcc_mesh_descriptor: Option<Vec<u8>>,
    pending_commit: bool,
}

fn checker_pixel(x: usize, y: usize) -> [u8; 4] {
    if ((x / 8) + (y / 8)).is_multiple_of(2) {
        [44, 50, 62, 255]
    } else {
        [56, 63, 78, 255]
    }
}

impl Default for TexturePaintCanvas {
    fn default() -> Self {
        let width = 64usize;
        let height = 64usize;
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                pixels.push(checker_pixel(x, y));
            }
        }
        Self {
            width,
            height,
            pixels,
            brush_color: PAINT_PALETTE[0],
            brush_radius: 4.0,
            eraser: false,
            last_png_bytes: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            stroke_count: 0,
            palette_idx: 0,
            generation: 0,
            preview: None,
            layer: None,
            dcc_mesh_descriptor: None,
            pending_commit: false,
        }
    }
}

impl TexturePaintCanvas {
    pub(crate) fn set_dcc_mesh_descriptor(&mut self, descriptor: Vec<u8>) {
        self.dcc_mesh_descriptor = Some(descriptor);
    }

    pub(crate) fn dcc_mesh_descriptor_bytes(&self) -> Vec<u8> {
        self.dcc_mesh_descriptor
            .clone()
            .unwrap_or_else(|| default_dcc_stage_mesh_descriptor_bytes().to_vec())
    }
    pub(crate) fn start_layer(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.layer = Some(PaintLayer {
            source: None,
            mask: vec![false; self.pixels.len()],
            undo: Vec::new(),
            redo: Vec::new(),
        });
    }

    pub(crate) fn track_source(&mut self, source: &AssetRevision) {
        if let Some(layer) = &mut self.layer {
            layer.source = Some(source.clone());
        }
    }

    pub(crate) fn check_source(&self, db: &AssetDb) -> Result<(), String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let expected = self.layer.as_ref().and_then(|layer| layer.source.as_ref());
        if expected.is_none() && self.preview.is_none() && db.get_by_uri(SOURCE).is_none() {
            return Ok(());
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.version >= u64::MAX - 1 || self.stroke_count >= u64::MAX - 1 {
            return Err("hero asset version or stroke count exhausted".into());
        }
        if expected.is_some_and(|prior| *prior != pin)
            || pin.metadata != self.source_metadata()
            || db.get(pin.id).unwrap().payload.as_slice() != self.pixels.as_flattened()
        {
            return Err("hero source changed outside the graph, reload before editing".into());
        }
        Ok(())
    }

    pub(crate) fn check_source_for_stroke_drag(&self, db: &AssetDb) -> Result<(), String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let expected = self.layer.as_ref().and_then(|layer| layer.source.as_ref());
        if expected.is_none() && self.preview.is_none() && db.get_by_uri(SOURCE).is_none() {
            return Ok(());
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.version >= u64::MAX - 1 || self.stroke_count >= u64::MAX - 1 {
            return Err("hero asset version or stroke count exhausted".into());
        }
        if expected.is_some_and(|prior| *prior != pin) {
            return Err("hero source changed outside the graph, reload before editing".into());
        }
        Ok(())
    }

    pub fn has_pending_commit(&self) -> bool {
        self.pending_commit
    }

    pub(crate) fn mark_pending_commit(&mut self) {
        self.pending_commit = true;
    }

    pub(crate) fn clear_pending_commit(&mut self) {
        self.pending_commit = false;
    }

    /// Commits deferred paint stroke edits to `AssetDb` if dirty.
    pub fn flush_if_dirty(&mut self, db: &mut AssetDb) -> Result<Option<u64>, String> {
        if !self.pending_commit {
            return Ok(None);
        }
        self.commit_to_asset_db(db).map(Some)
    }

    pub(crate) fn mark_override(&mut self, index: usize) {
        if let Some(layer) = &mut self.layer
            && let Some(slot) = layer.mask.get_mut(index)
        {
            *slot = true;
        }
    }

    pub(crate) fn overridden(&self, index: usize) -> bool {
        self.layer.as_ref().is_some_and(|layer| layer.mask[index])
    }

    pub(crate) fn rebase_paint(&mut self, base: &[[u8; 4]]) {
        let layer = self.layer.as_ref().expect("assigned material");
        let apply = |pixels: &mut Vec<[u8; 4]>, mask: &[bool]| {
            for ((pixel, source), covered) in pixels.iter_mut().zip(base).zip(mask) {
                if !covered {
                    *pixel = *source;
                }
            }
        };
        apply(&mut self.pixels, &layer.mask);
        for (history, masks) in [(&mut self.undo_stack, &layer.undo), (&mut self.redo_stack, &layer.redo)] {
            for (pixels, mask) in history.iter_mut().zip(masks) {
                apply(pixels, mask);
            }
        }
    }

    pub fn begin_stroke(&mut self) {
        self.snapshot();
        self.stroke_count += 1;
    }

    pub(crate) fn snapshot(&mut self) {
        const MAX_UNDO: usize = 64;
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.pixels.clone());
        self.redo_stack.clear();
        if let Some(layer) = &mut self.layer {
            if layer.undo.len() >= MAX_UNDO {
                layer.undo.remove(0);
            }
            layer.undo.push(layer.mask.clone());
            layer.redo.clear();
        }
    }

    pub fn paint_dab(&mut self, u: f32, v: f32) {
        self.paint_dab_with_pressure(u, v, 1.0);
    }

    /// Stamps a brush dab at `(u, v)` modulated by normalized pen pressure (`0.05..=1.0`).
    pub fn paint_dab_with_pressure(&mut self, u: f32, v: f32, pressure: f32) {
        if !u.is_finite() || !v.is_finite() || self.width == 0 || self.height == 0 {
            return;
        }
        let p = if pressure.is_finite() {
            pressure.clamp(0.05, 1.0)
        } else {
            1.0
        };
        let cx = u.clamp(0.0, 1.0) * (self.width - 1) as f32;
        let cy = v.clamp(0.0, 1.0) * (self.height - 1) as f32;
        let r = (self.brush_radius * (0.35 + 0.65 * p)).clamp(0.5, 32.0);
        let alpha_scale = 0.25 + 0.75 * p;
        let r_sq = r * r;

        let min_x = (cx - r).floor().max(0.0) as usize;
        let max_x = ((cx + r).ceil().min((self.width - 1) as f32)) as usize;
        let min_y = (cy - r).floor().max(0.0) as usize;
        let max_y = ((cy + r).ceil().min((self.height - 1) as f32)) as usize;

        for y in min_y..=max_y {
            let dy = y as f32 - cy;
            for x in min_x..=max_x {
                let dx = x as f32 - cx;
                let d2 = dx * dx + dy * dy;
                if d2 <= r_sq {
                    let falloff = ((1.0 - (d2.sqrt() / r).powi(2)).clamp(0.2, 1.0) * alpha_scale)
                        .clamp(0.05, 1.0);
                    let idx = y * self.width + x;
                    self.mark_override(idx);
                    let dst = self.pixels[idx];
                    let target = if self.eraser {
                        checker_pixel(x, y)
                    } else {
                        self.brush_color
                    };
                    self.pixels[idx] = [
                        blend_channel(dst[0], target[0], falloff),
                        blend_channel(dst[1], target[1], falloff),
                        blend_channel(dst[2], target[2], falloff),
                        255,
                    ];
                }
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.pixels.clone());
        if let Some(layer) = &mut self.layer {
            let prior = layer.undo.pop().expect("paired paint undo");
            layer.redo.push(std::mem::replace(&mut layer.mask, prior));
        }
        self.pixels = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.pixels.clone());
        if let Some(layer) = &mut self.layer {
            let next_mask = layer.redo.pop().expect("paired paint redo");
            layer.undo.push(std::mem::replace(&mut layer.mask, next_mask));
        }
        self.pixels = next;
        true
    }

    pub fn cycle_color(&mut self) {
        self.eraser = false;
        self.palette_idx = (self.palette_idx + 1) % PAINT_PALETTE.len();
        self.brush_color = PAINT_PALETTE[self.palette_idx];
    }

    pub fn adjust_radius(&mut self, delta: f32) {
        if delta.is_finite() {
            self.brush_radius = (self.brush_radius + delta).clamp(1.0, 16.0);
        }
    }

    pub fn toggle_eraser(&mut self) {
        self.eraser = !self.eraser;
    }

    /// Syncs composited multi-layer [`crate::studio_shell::ImageDocument`] edits into this
    /// 64×64 Habit texture-paint canvas (1:1 when matching size, linear box-filtered otherwise).
    pub fn sync_from_image_doc(
        &mut self,
        doc: &crate::studio_shell::ImageDocument,
    ) -> Result<(), String> {
        doc.sync_to_habit_canvas(self).map_err(|e| e.to_string())
    }

    pub fn sample_rgb_f32(&self, u: f32, v: f32) -> [f32; 3] {
        Self::sample_pixels(&self.pixels, self.width, self.height, u, v)
    }

    pub(crate) fn sample_pixels(pixels: &[[u8; 4]], width: usize, height: usize, u: f32, v: f32) -> [f32; 3] {
        if width == 0 || height == 0 || pixels.is_empty() {
            return [0.75, 0.78, 0.82];
        }
        let u = if u.is_finite() { u.clamp(0.0, 1.0) } else { 0.5 };
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        let px = ((u * (width - 1) as f32).round() as usize).min(width - 1);
        let py = ((v * (height - 1) as f32).round() as usize).min(height - 1);
        let [r, g, b, _] = pixels[py * width + px];
        [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0]
    }

    pub fn export_png_and_publish(&mut self, db: &mut AssetDb) -> Result<Vec<u8>, String> {
        let mut meta = self.export_binding(db)?;
        let png = export_rgba_png_bytes(self.width as u32, self.height as u32, self.pixels.as_flattened())?;
        self.last_png_bytes = png.len();
        meta.extend(self.source_metadata());
        meta.insert("format".into(), "png".into());
        db.upsert(
            EXPORTED_PNG,
            AssetKind::Texture,
            png.clone(),
            meta,
        );
        Ok(png)
    }

    pub(crate) fn source_metadata(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("width".into(), self.width.to_string()),
            ("height".into(), self.height.to_string()),
            ("format".into(), "rgba8".into()),
            ("strokes".into(), self.stroke_count.to_string()),
        ])
    }

    /// Export the exact committed image. Never replace an existing source with a stale canvas.
    pub(crate) fn export_binding(&mut self, db: &mut AssetDb) -> Result<BTreeMap<String, String>, String> {
        if self.layer.is_some() {
            self.check_source(db)?;
        }
        if db.get_by_uri(SOURCE).is_none() && self.preview.is_none() {
            self.commit_to_asset_db(db)?;
        }
        let pin = source_pin(db, self.preview.as_ref().and_then(|p| p.source))?;
        if pin.metadata != self.source_metadata()
            || db.get(pin.id).unwrap().payload.as_slice() != self.pixels.as_flattened()
        {
            return Err("commit the current hero canvas before export".into());
        }
        Ok(binding(&pin, self.generation))
    }

    pub fn commit_to_asset_db(&mut self, db: &mut AssetDb) -> Result<u64, String> {
        validate_rgba(self.width, self.height, self.pixels.as_flattened().len())?;
        let id = db.upsert(
            SOURCE,
            AssetKind::Texture,
            self.pixels.as_flattened().to_vec(),
            self.source_metadata(),
        );
        let version = db.get(id).expect("just published source").version;
        if let Some(layer) = &mut self.layer {
            layer.source = Some(db.source_revision(id).map_err(|e| e.to_string())?);
        }
        self.pending_commit = false;
        // The source is committed even when a consumer is stale. Report that
        // separately through dcc_preview_error and the host's frame status.
        let _ = self.sync_dcc_preview(db);
        Ok(version)
    }

    pub(crate) fn pending_preview_upload(&self) -> bool {
        match &self.preview {
            Some(p) => p.pending_upload && p.error.is_none(),
            None => true,
        }
    }

    pub(crate) fn mark_preview_uploaded(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.pending_upload = false;
        }
    }

    pub(crate) fn preview_pixels<'a>(&self, db: &'a AssetDb) -> Result<Option<&'a [[u8; 4]]>, String> {
        let Some(preview) = &self.preview else { return Ok(None) };
        if let Some(error) = &preview.error {
            return Err(format!("DCC preview stale: {error}"));
        }
        let record = db.get_by_uri(PREVIEW).ok_or("missing DCC preview")?;
        validate_rgba(64, 64, record.payload.len())?;
        Ok(Some(record.payload.as_chunks::<4>().0))
    }

    pub fn dcc_preview_error(&self) -> Option<&str> {
        self.preview.as_ref()?.error.as_deref()
    }

    /// Only an explicit preset activation may accept a recreated source ID.
    pub(crate) fn rebind_generation(
        &mut self,
        db: &AssetDb,
        game_source: Option<AssetId>,
    ) -> Result<Option<u64>, String> {
        let Some(current) = db.get_by_uri(SOURCE) else { return Ok(None) };
        let prior = self.preview.as_ref().and_then(|p| p.source);
        if [prior, game_source].into_iter().flatten().any(|id| id != current.id) {
            source_pin(db, None)?;
            self.generation = self.generation.checked_add(1).ok_or("generation exhausted")?;
            Ok(Some(self.generation))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn bind_dcc_preview(&mut self, db: &mut AssetDb) -> Result<(), String> {
        let first = self.preview.is_none();
        self.preview.get_or_insert_with(|| DccPreview {
            observer: db.subscribe("DCC hero albedo", None),
            source: None,
            error: None,
            pending_upload: false,
        });
        // A fresh DCC preset can start on the built-in canvas. Never replace
        // a missing bound source on an automatic refresh.
        if first && db.get_by_uri(SOURCE).is_none() {
            self.commit_to_asset_db(db)?;
        }
        self.refresh_preview(db, true).map(|_| ())
    }

    pub(crate) fn resume_preview(&mut self, old: &mut Self, generation: u64, db: &mut AssetDb) {
        self.generation = generation;
        self.preview = old.preview.take();
        self.dcc_mesh_descriptor = old.dcc_mesh_descriptor.clone();
        if self.preview.is_some() {
            let _ = self.refresh_preview(db, true);
        }
    }

    /// Also drain on frame submission to catch edits from other document producers.
    pub fn sync_dcc_preview(&mut self, db: &mut AssetDb) -> Result<bool, String> {
        let Some(preview) = &self.preview else { return Ok(false) };
        if !db.drain_events(preview.observer).iter().any(|event|
            matches!(event.uri.as_str(), SOURCE | MESH | PREVIEW)
        ) {
            return match &preview.error {
                Some(e) => Err(e.clone()),
                None => Ok(false),
            };
        }
        self.refresh_preview(db, false)
    }

    fn refresh_preview(&mut self, db: &mut AssetDb, rebind: bool) -> Result<bool, String> {
        let mesh_descriptor = rebind.then(|| self.dcc_mesh_descriptor_bytes());
        let preview = self.preview.as_mut().expect("bound DCC preset");
        let bound = if rebind { None } else { preview.source };
        let result = (|| {
            let pin = source_pin(db, bound)?;
            let mut meta = binding(&pin, self.generation);
            meta.extend(pin.metadata.clone());
            meta.insert("studio".into(), "DCC Studio".into());
            meta.insert("node".into(), "4.3".into());
            let mesh = if let Some(payload) = mesh_descriptor {
                db.upsert(
                    MESH,
                    AssetKind::Mesh,
                    payload,
                    BTreeMap::from([
                        ("studio".into(), "DCC Studio".into()),
                        ("node".into(), "4.3".into()),
                    ]),
                )
            } else {
                db.get_by_uri(MESH).filter(|m| m.kind == AssetKind::Mesh)
                    .ok_or("missing DCC hero mesh")?.id
            };
            let bytes = db.get(pin.id).unwrap().payload.to_vec();
            let prior = db.get_by_uri(PREVIEW).map(|r| (r.id, r.version));
            let id = db.upsert(PREVIEW, AssetKind::Texture, bytes, meta);
            db.add_dependency(id, mesh).map_err(|e| e.to_string())?;
            db.add_dependency(id, pin.id).map_err(|e| e.to_string())?;
            preview.source = Some(pin.id);
            let changed = prior != Some((id, db.get(id).unwrap().version));
            preview.pending_upload |= changed;
            Ok(changed)
        })();
        // Publication is synchronous with exclusive access. Consume our own
        // notification without discarding any future source edit.
        db.drain_events(preview.observer);
        preview.error = result.as_ref().err().cloned();
        result
    }
}

fn blend_channel(dst: u8, src: u8, alpha: f32) -> u8 {
    let d = f32::from(dst);
    let s = f32::from(src);
    (d + (s - d) * alpha).round().clamp(0.0, 255.0) as u8
}

#[derive(Debug, Clone, Default)]
pub struct DevWorkspaceState {
    pub crates: Vec<String>,
    pub selected_crate_idx: usize,
    pub files: Vec<String>,
    pub selected_file_idx: usize,
    pub preview_lines: Vec<String>,
    pub edit_lines: Vec<String>,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub search_query: String,
    pub last_match_line: Option<usize>,
    pub editing: bool,
    pub dirty: bool,
    pub show_output: bool,
    pub output_scroll: usize,
    pub last_command: String,
    pub last_exit_code: Option<i32>,
    pub last_output_lines: Vec<String>,
    pub save_error: Option<String>,
    // A separator belongs to the gap between two editable lines. Keeping each
    // one preserves mixed endings as well as a missing final newline.
    endings: Vec<&'static str>,
    loaded: Option<(PathBuf, String)>,
    drafts: std::collections::BTreeMap<PathBuf, DevDraft>,
    edit_undo_stack: Vec<DevEdit>,
    edit_redo_stack: Vec<DevEdit>,
    /// `code-editor` Document + Highlighter mirror of the edit buffer (GAP-11).
    pub code: crate::dev_editor::DevCodeBuffer,
}

#[derive(Clone, Debug)]
struct DevEdit {
    lines: Vec<String>,
    endings: Vec<&'static str>,
    line: usize,
    col: usize,
}

#[derive(Clone, Debug)]
struct DevDraft {
    original: String,
    edit: DevEdit,
    undo: Vec<DevEdit>,
    redo: Vec<DevEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DevEditSnapshot {
    pub lines: Vec<String>,
    pub endings: Vec<&'static str>,
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DevDraftSnapshot {
    pub path: PathBuf,
    pub original: String,
    pub edit: DevEditSnapshot,
}

impl DevWorkspaceState {
    pub(crate) fn endings(&self) -> &[&'static str] {
        &self.endings
    }

    pub(crate) fn loaded(&self) -> Option<(&Path, &str)> {
        self.loaded
            .as_ref()
            .map(|(path, original)| (path.as_path(), original.as_str()))
    }

    pub(crate) fn drafts_empty(&self) -> bool {
        self.drafts.is_empty()
    }

    pub(crate) fn draft_snapshots(&self) -> Vec<DevDraftSnapshot> {
        self.drafts
            .iter()
            .map(|(path, draft)| DevDraftSnapshot {
                path: path.clone(),
                original: draft.original.clone(),
                edit: DevEditSnapshot {
                    lines: draft.edit.lines.clone(),
                    endings: draft.edit.endings.clone(),
                    line: draft.edit.line,
                    col: draft.edit.col,
                },
            })
            .collect()
    }

    pub(crate) fn restore_private_state(
        &mut self,
        endings: Vec<&'static str>,
        loaded: Option<(PathBuf, String)>,
        drafts: Vec<DevDraftSnapshot>,
    ) {
        self.endings = endings;
        self.loaded = loaded;
        self.drafts = drafts
            .into_iter()
            .map(|draft| {
                (
                    draft.path,
                    DevDraft {
                        original: draft.original,
                        edit: DevEdit {
                            lines: draft.edit.lines,
                            endings: draft.edit.endings,
                            line: draft.edit.line,
                            col: draft.edit.col,
                        },
                        undo: Vec::new(),
                        redo: Vec::new(),
                    },
                )
            })
            .collect();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
    }

    pub(crate) fn require_clean_buffers(&self) -> Result<(), String> {
        if self.dirty || !self.drafts.is_empty() || self.loaded.as_ref().is_some_and(|(_, original)| {
            self.edit_text().as_ref() != Some(original)
        }) {
            return Err("Save all source drafts first".into());
        }
        Ok(())
    }

    pub(crate) fn saved_source(&self, root: &Path) -> Result<(&Path, &str), String> {
        self.require_clean_buffers()?;
        let (file, original) = self.loaded.as_ref().ok_or("Select a complete saved file")?;
        let package = self.crates.get(self.selected_crate_idx).ok_or("Select a crate")?;
        let name = self.files.get(self.selected_file_idx).ok_or("Select a file")?;
        let base = root.canonicalize().map_err(|e| e.to_string())?;
        if !Path::new(package).components().chain(Path::new(name).components())
            .all(|p| matches!(p, std::path::Component::Normal(_)))
            || *file != root.join(package).join(name)
            || !file.canonicalize().is_ok_and(|p| p == base.join(package).join(name))
            || !fs::read(file).is_ok_and(|bytes| bytes == original.as_bytes())
        {
            return Err("Source changed on disk or outside workspace. Reload first".into());
        }
        Ok((file, original))
    }

    pub(crate) fn has_debug_draft(&self, path: &Path) -> bool {
        let same = |p: &PathBuf| p.canonicalize().is_ok_and(|current| current == path);
        self.drafts.keys().any(same)
            || self.loaded.as_ref().is_some_and(|(p, original)| {
                same(p) && (self.dirty || self.edit_text().as_ref() != Some(original))
            })
    }

    // A standalone view has no save target, Cargo package or writable buffer.
    pub(crate) fn debug_preview(path: &Path, body: &str) -> Self {
        let mut view = Self {
            files: vec![path.display().to_string()],
            edit_lines: body.lines().map(str::to_owned).collect(),
            ..Self::default()
        };
        view.refresh_preview();
        view
    }

    pub fn can_edit(&self) -> bool {
        self.loaded.is_some()
    }

    fn replace_edit(&mut self, edit: DevEdit) -> DevEdit {
        use std::mem::replace;
        DevEdit {
            lines: replace(&mut self.edit_lines, edit.lines),
            endings: replace(&mut self.endings, edit.endings),
            line: replace(&mut self.cursor_line, edit.line),
            col: replace(&mut self.cursor_col, edit.col),
        }
    }

    fn leave_file(&mut self) {
        use std::mem::take;
        self.save_error = None;
        if let Some((path, original)) = self.loaded.take()
            && self.dirty
        {
            self.drafts.insert(
                path,
                DevDraft {
                    original,
                    edit: DevEdit {
                        lines: take(&mut self.edit_lines),
                        endings: take(&mut self.endings),
                        line: self.cursor_line,
                        col: self.cursor_col,
                    },
                    undo: take(&mut self.edit_undo_stack),
                    redo: take(&mut self.edit_redo_stack),
                },
            );
        }
        self.edit_lines.clear();
        self.endings.clear();
        self.preview_lines.clear();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
        self.editing = false;
        self.dirty = false;
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.last_match_line = None;
    }

    pub fn scan_workspace(&mut self, forge_root: &Path) -> Result<usize, String> {
        if !forge_root.is_dir() {
            return Err(format!(
                "forge_root '{}' does not exist or is not a directory",
                forge_root.display()
            ));
        }

        let mut found = Vec::new();
        for layer in ["core", "platform", "host"] {
            let layer_dir = forge_root.join(layer);
            if layer_dir.is_dir()
                && let Ok(entries) = fs::read_dir(&layer_dir)
            {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir()
                        && p.join("Cargo.toml").is_file()
                        && let Some(name) = p.file_name().and_then(|s| s.to_str())
                    {
                        found.push(format!("{layer}/{name}"));
                    }
                }
            }
        }

        let domains_dir = forge_root.join("domains");
        if domains_dir.is_dir()
            && let Ok(domains) = fs::read_dir(&domains_dir)
        {
            for dom in domains.flatten() {
                let dp = dom.path();
                if !dp.is_dir() {
                    continue;
                }
                let Some(dname) = dp.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(crates) = fs::read_dir(&dp) {
                    for entry in crates.flatten() {
                        let p = entry.path();
                        if p.is_dir()
                            && p.join("Cargo.toml").is_file()
                            && let Some(cname) = p.file_name().and_then(|s| s.to_str())
                        {
                            found.push(format!("domains/{dname}/{cname}"));
                        }
                    }
                }
            }
        }

        found.sort();
        if found.is_empty() {
            return Err(format!(
                "no Cargo crates discovered under '{}'",
                forge_root.display()
            ));
        }

        self.crates = found;
        self.selected_crate_idx = 0;
        self.select_crate(0, forge_root);
        Ok(self.crates.len())
    }

    pub fn select_crate(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(idx).cloned() else {
            return;
        };
        self.selected_crate_idx = idx;
        let crate_dir = forge_root.join(&rel_crate);
        let mut files = Vec::new();
        collect_crate_files(&crate_dir, &crate_dir, &mut files);
        files.sort();
        self.files = files;
        self.selected_file_idx = 0;
        if self.files.is_empty() {
            self.leave_file();
        } else {
            self.select_file(0, forge_root);
        }
    }

    pub fn select_file(&mut self, idx: usize, forge_root: &Path) {
        let Some(rel_crate) = self.crates.get(self.selected_crate_idx) else {
            return;
        };
        let Some(rel_file) = self.files.get(idx) else {
            return;
        };
        let full_path = forge_root.join(rel_crate).join(rel_file);
        self.leave_file();
        self.selected_file_idx = idx;
        if let Some(draft) = self.drafts.remove(&full_path) {
            self.loaded = Some((full_path, draft.original));
            self.replace_edit(draft.edit);
            self.edit_undo_stack = draft.undo;
            self.edit_redo_stack = draft.redo;
            self.dirty = true;
            self.refresh_preview();
            return;
        }

        const MAX_LINES: usize = 32_768;
        match fs::read_to_string(&full_path) {
            Ok(content) => {
                for (i, raw) in content.split_inclusive('\n').enumerate() {
                    if i == MAX_LINES {
                        self.refresh_preview();
                        return; // A partial preview never receives a writable source.
                    }
                    if let Some(line) = raw.strip_suffix("\r\n") {
                        self.endings.push("\r\n");
                        self.edit_lines.push(line.to_string());
                    } else if let Some(line) = raw.strip_suffix('\n') {
                        self.endings.push("\n");
                        self.edit_lines.push(line.to_string());
                    } else {
                        self.edit_lines.push(raw.to_string());
                    }
                }
                if content.is_empty() || content.ends_with('\n') {
                    self.edit_lines.push(String::new());
                }
                self.loaded = Some((full_path, content));
                self.refresh_preview();
            }
            Err(e) => {
                self.preview_lines = vec![format!("Read only: {e} ({})", full_path.display())];
            }
        }
    }

    fn refresh_preview(&mut self) {
        if self.edit_lines.is_empty() {
            self.preview_lines.clear();
            self.cursor_line = 0;
            return;
        }
        self.cursor_line = self.cursor_line.min(self.edit_lines.len() - 1);
        let start = self.cursor_line.saturating_sub(6);
        let end = (start + 24).min(self.edit_lines.len());
        self.preview_lines = self.edit_lines[start..end].to_vec();
    }

    pub fn toggle_editing(&mut self) {
        if !self.can_edit() {
            return;
        }
        self.editing = !self.editing;
        self.refresh_preview();
    }

    pub fn toggle_output_view(&mut self) {
        self.show_output = !self.show_output;
        if self.show_output {
            self.output_scroll = self.output_scroll.min(self.last_output_lines.len().saturating_sub(1));
        }
    }

    pub fn scroll_output(&mut self, delta: isize) {
        if self.last_output_lines.is_empty() {
            self.output_scroll = 0;
            return;
        }
        let max_scroll = self.last_output_lines.len().saturating_sub(1) as isize;
        self.output_scroll = (self.output_scroll as isize + delta).clamp(0, max_scroll) as usize;
    }

    fn clamp_cursor(&mut self) {
        if self.edit_lines.is_empty() {
            self.cursor_line = 0;
            self.cursor_col = 0;
            return;
        }
        self.cursor_line = self.cursor_line.min(self.edit_lines.len() - 1);
        self.cursor_col = clamp_char_boundary(&self.edit_lines[self.cursor_line], self.cursor_col);
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.show_output {
            self.scroll_output(delta);
            return;
        }
        if self.edit_lines.is_empty() {
            self.cursor_line = 0;
            self.cursor_col = 0;
            return;
        }
        let max_idx = self.edit_lines.len() as isize - 1;
        self.cursor_line = (self.cursor_line as isize + delta).clamp(0, max_idx) as usize;
        self.clamp_cursor();
        self.refresh_preview();
    }

    pub fn page_cursor(&mut self, pages: isize) {
        self.move_cursor(pages * 10);
    }

    pub fn move_col(&mut self, delta: isize) {
        self.clamp_cursor();
        let Some(line) = self.edit_lines.get(self.cursor_line) else {
            return;
        };
        if delta < 0 {
            let steps = (-delta) as usize;
            let mut col = self.cursor_col;
            for _ in 0..steps {
                if col == 0 {
                    break;
                }
                col -= 1;
                while col > 0 && !line.is_char_boundary(col) {
                    col -= 1;
                }
            }
            self.cursor_col = col;
        } else if delta > 0 {
            let steps = delta as usize;
            let mut col = self.cursor_col;
            let len = line.len();
            for _ in 0..steps {
                if col >= len {
                    break;
                }
                col += 1;
                while col < len && !line.is_char_boundary(col) {
                    col += 1;
                }
            }
            self.cursor_col = col;
        }
    }

    pub fn cursor_home(&mut self) {
        self.cursor_col = 0;
    }

    pub fn cursor_end(&mut self) {
        self.clamp_cursor();
        if let Some(line) = self.edit_lines.get(self.cursor_line) {
            self.cursor_col = line.len();
        }
    }

    fn push_edit_undo(&mut self) {
        const MAX_UNDO: usize = 64;
        if self.edit_undo_stack.len() >= MAX_UNDO {
            self.edit_undo_stack.remove(0);
        }
        self.edit_undo_stack.push(DevEdit {
            lines: self.edit_lines.clone(),
            endings: self.endings.clone(),
            line: self.cursor_line,
            col: self.cursor_col,
        });
        self.edit_redo_stack.clear();
    }

    pub fn undo_edit(&mut self) -> bool {
        let Some(edit) = self.edit_undo_stack.pop() else {
            return false;
        };
        let previous = self.replace_edit(edit);
        self.edit_redo_stack.push(previous);
        self.finish_history_edit();
        true
    }

    pub fn redo_edit(&mut self) -> bool {
        let Some(edit) = self.edit_redo_stack.pop() else {
            return false;
        };
        let previous = self.replace_edit(edit);
        self.edit_undo_stack.push(previous);
        self.finish_history_edit();
        true
    }

    fn finish_history_edit(&mut self) {
        self.clamp_cursor();
        // Undoing a conflicted draft back to its original text must let the
        // user switch away and reopen the version now on disk.
        self.dirty = self
            .loaded
            .as_ref()
            .is_some_and(|(_, original)| self.edit_text().as_ref() != Some(original));
        if !self.dirty {
            self.save_error = None;
        }
        self.show_output = false;
        self.refresh_preview();
    }

    pub fn insert_char(&mut self, ch: char) {
        if !self.can_edit() || !ch.is_ascii() || ch.is_ascii_control() {
            return;
        }
        if self.edit_lines.is_empty() {
            self.edit_lines.push(String::new());
            self.cursor_line = 0;
            self.cursor_col = 0;
        }
        self.clamp_cursor();
        self.push_edit_undo();
        let line = &mut self.edit_lines[self.cursor_line];
        line.insert(self.cursor_col, ch);
        self.cursor_col += ch.len_utf8();
        self.dirty = true;
        self.refresh_preview();
    }

    pub fn backspace(&mut self) {
        if !self.can_edit() || self.edit_lines.is_empty() {
            return;
        }
        self.clamp_cursor();
        if self.cursor_col == 0 && self.cursor_line == 0 {
            return;
        }
        self.push_edit_undo();
        if self.cursor_col > 0 {
            let line = &mut self.edit_lines[self.cursor_line];
            let mut prev = self.cursor_col - 1;
            while prev > 0 && !line.is_char_boundary(prev) {
                prev -= 1;
            }
            line.remove(prev);
            self.cursor_col = prev;
            self.dirty = true;
        } else if self.cursor_line > 0 {
            let tail = self.edit_lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.endings.remove(self.cursor_line);
            let join_col = self.edit_lines[self.cursor_line].len();
            self.edit_lines[self.cursor_line].push_str(&tail);
            self.cursor_col = join_col;
            self.dirty = true;
        }
        self.refresh_preview();
    }

    pub fn insert_newline(&mut self) {
        if !self.can_edit() || self.edit_lines.is_empty() {
            return;
        }
        self.clamp_cursor();
        self.push_edit_undo();
        let tail = self.edit_lines[self.cursor_line].split_off(self.cursor_col);
        let ending = self
            .endings
            .get(self.cursor_line)
            .or(self.endings.last())
            .copied()
            .unwrap_or("\n");
        self.endings.insert(self.cursor_line, ending);
        self.cursor_line += 1;
        self.cursor_col = 0;
        self.edit_lines.insert(self.cursor_line, tail);
        self.dirty = true;
        self.refresh_preview();
    }

    /// Parses the first `--> <path>:<line>:<col>` location emitted by `cargo`/`rustc`.
    pub fn parse_rustc_error_location(lines: &[String]) -> Option<(String, usize, usize)> {
        for raw in lines {
            let trimmed = raw.trim();
            let Some(rest) = trimmed.strip_prefix("-->") else {
                continue;
            };
            let rest = rest.trim();
            let mut parts = rest.rsplitn(3, ':');
            let (Some(col_s), Some(line_s), Some(path_s)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(line) = line_s.trim().parse::<usize>() else {
                continue;
            };
            let Ok(col) = col_s.trim().parse::<usize>() else {
                continue;
            };
            if line == 0 || col == 0 {
                continue;
            }
            let norm = path_s.trim().replace('\\', "/");
            if norm.is_empty() {
                continue;
            }
            return Some((norm, line, col));
        }
        None
    }

    /// Opens the source file & 1-based `(line, col)` referenced by the first rustc diagnostic.
    pub fn jump_to_first_error(&mut self, forge_root: &Path) -> Result<(String, usize, usize), String> {
        let (raw_path, line, col) = Self::parse_rustc_error_location(&self.last_output_lines)
            .ok_or_else(|| "no rustc '--> file:line:col' location in Dev output".to_string())?;
        if self.crates.is_empty() {
            let _ = self.scan_workspace(forge_root)?;
        }
        let norm = raw_path
            .split_once("projects/forge/")
            .map_or(raw_path.as_str(), |(_, tail)| tail)
            .trim_start_matches("./");

        let mut matched: Option<(usize, String)> = None;
        for (ci, cpath) in self.crates.iter().enumerate() {
            let prefix = format!("{cpath}/");
            if let Some(rel) = norm.strip_prefix(&prefix) {
                matched = Some((ci, rel.to_string()));
                break;
            }
        }
        let (ci, target_rel) = matched
            .ok_or_else(|| format!("diagnostic path '{norm}' did not match any forge crate"))?;
        self.select_crate(ci, forge_root);
        let fi = self
            .files
            .iter()
            .position(|f| f == &target_rel)
            .ok_or_else(|| format!("diagnostic file '{target_rel}' not listed in crate"))?;
        self.select_file(fi, forge_root);
        self.cursor_line = line.saturating_sub(1);
        self.cursor_col = col.saturating_sub(1);
        self.clamp_cursor();
        self.show_output = false;
        self.refresh_preview();
        Ok((format!("{}/{target_rel}", self.crates[ci]), line, col))
    }

    pub fn find_next(&mut self, query: &str) -> Option<usize> {
        let q = query.trim();
        if q.is_empty() || self.edit_lines.is_empty() {
            return None;
        }
        let q_lower = q.to_ascii_lowercase();
        let changed = self.search_query != q;
        self.search_query = q.to_string();
        self.clamp_cursor();
        let n = self.edit_lines.len();
        let start = if changed {
            self.cursor_line
        } else {
            (self.cursor_line + 1) % n
        };
        for offset in 0..n {
            let li = (start + offset) % n;
            let lower = self.edit_lines[li].to_ascii_lowercase();
            if let Some(pos) = lower.find(&q_lower) {
                self.cursor_line = li;
                self.cursor_col = clamp_char_boundary(&self.edit_lines[li], pos);
                self.last_match_line = Some(li);
                self.show_output = false;
                self.refresh_preview();
                return Some(li);
            }
        }
        self.last_match_line = None;
        None
    }

    /// Moves the cursor cyclically to the next Rust item (`fn`/`struct`/`enum`/`trait`/`impl`) definition.
    pub fn jump_next_symbol(&mut self) -> Option<(usize, String)> {
        if self.edit_lines.is_empty() {
            return None;
        }
        self.clamp_cursor();
        let n = self.edit_lines.len();
        for offset in 0..n {
            let li = (self.cursor_line + 1 + offset) % n;
            let trimmed = self.edit_lines[li].trim_start();
            if let Some(sym) = extract_rust_symbol(trimmed) {
                self.cursor_line = li;
                self.cursor_col = 0;
                self.show_output = false;
                self.refresh_preview();
                return Some((li, sym));
            }
        }
        None
    }

    pub(crate) fn edit_text(&self) -> Option<String> {
        if self.edit_lines.len() != self.endings.len() + 1 {
            return None;
        }
        let mut body = String::new();
        for (line, ending) in self.edit_lines.iter().zip(&self.endings) {
            body.push_str(line);
            body.push_str(ending);
        }
        body.push_str(self.edit_lines.last()?);
        Some(body)
    }

    pub fn save_current_file(&mut self, forge_root: &Path) -> Result<PathBuf, String> {
        let rel_crate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or_else(|| "no crate selected to save".to_string())?
            .clone();
        let rel_file = self
            .files
            .get(self.selected_file_idx)
            .ok_or_else(|| "no file selected to save".to_string())?
            .clone();

        for rel in [&rel_crate, &rel_file] {
            let p = Path::new(rel);
            if p.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            }) {
                return Err(format!("unsafe path traversal rejected: '{rel}'"));
            }
        }

        let canon_root = fs::canonicalize(forge_root)
            .map_err(|e| format!("invalid forge_root '{}': {e}", forge_root.display()))?;
        let target = forge_root.join(&rel_crate).join(&rel_file);
        let parent = target
            .parent()
            .ok_or_else(|| format!("invalid target path '{}'", target.display()))?;
        let canon_parent = fs::canonicalize(parent)
            .map_err(|e| format!("target parent missing '{}': {e}", parent.display()))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(format!(
                "refusing write outside forge workspace: '{}'",
                canon_parent.display()
            ));
        }

        let body = self.edit_text().ok_or("incomplete source buffer")?;
        let (opened_path, original) = self
            .loaded
            .as_mut()
            .ok_or("read-only preview or incomplete read")?;
        if *opened_path != target {
            return Err("source selection changed".into());
        }

        replace_dev_file(&target, original, &body)?;
        self.last_output_lines = vec![format!("saved {} bytes", body.len())];
        *original = body;
        self.dirty = false;
        self.save_error = None;
        self.last_command = format!("save {rel_crate}/{rel_file}");
        Ok(target)
    }

    pub fn run_check_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        self.run_cargo_subcommand(repo_root, "check")
    }

    pub fn run_test_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        self.run_cargo_subcommand(repo_root, "test")
    }

    pub fn run_clippy_selected(&mut self, repo_root: &Path) -> Result<i32, String> {
        self.run_cargo_subcommand(repo_root, "clippy")
    }

    pub fn broadsword_harness_path(repo_root: &Path) -> PathBuf {
        repo_root
            .join("build")
            .join("bin")
            .join(format!("broadsword{}", std::env::consts::EXE_SUFFIX))
    }

    fn run_cargo_subcommand(&mut self, repo_root: &Path, subcommand: &str) -> Result<i32, String> {
        let rel_crate = self
            .crates
            .get(self.selected_crate_idx)
            .ok_or_else(|| "no crate selected in DevWorkspaceState".to_string())?
            .clone();
        if !repo_root.is_dir() {
            return Err(format!(
                "invalid repo_root '{}': directory does not exist",
                repo_root.display()
            ));
        }

        let forge_dir = if repo_root.join("projects").join("forge").join("Cargo.toml").is_file() {
            repo_root.join("projects").join("forge")
        } else if repo_root.join("Cargo.toml").is_file() {
            repo_root.to_path_buf()
        } else {
            return Err(format!(
                "invalid repo_root '{}': could not locate forge workspace",
                repo_root.display()
            ));
        };

        let crate_dir = forge_dir.join(&rel_crate);
        let pkg_name = read_cargo_package_name(&crate_dir).ok_or_else(|| {
            format!(
                "selected crate '{rel_crate}' missing readable Cargo.toml under '{}'",
                forge_dir.display()
            )
        })?;

        let broadsword_exe = Self::broadsword_harness_path(repo_root);
        let (output, cmd_desc) = if broadsword_exe.is_file() {
            let cmd = format!(
                "{} run forge -- cargo {subcommand} --offline -p {pkg_name}",
                broadsword_exe.display()
            );
            let out = Command::new(&broadsword_exe)
                .args([
                    "run",
                    "forge",
                    "--",
                    "cargo",
                    subcommand,
                    "--offline",
                    "-p",
                    &pkg_name,
                ])
                .current_dir(repo_root)
                .output()
                .map_err(|e| format!("failed to launch {}: {e}", broadsword_exe.display()))?;
            (out, cmd)
        } else {
            let cmd = format!("cargo {subcommand} --offline -p {pkg_name}");
            let out = Command::new("cargo")
                .args([subcommand, "--offline", "-p", &pkg_name])
                .current_dir(&forge_dir)
                .output()
                .map_err(|e| format!("failed to launch cargo {subcommand}: {e}"))?;
            (out, cmd)
        };

        let code = output.status.code().unwrap_or(-1);
        let mut lines = Vec::new();
        for l in String::from_utf8_lossy(&output.stdout).lines() {
            lines.push(l.to_string());
        }
        for l in String::from_utf8_lossy(&output.stderr).lines() {
            lines.push(l.to_string());
        }
        if lines.len() > 4096 {
            let omitted = lines.len() - 4095;
            lines.drain(0..omitted);
            lines.insert(0, format!("[{omitted} earlier output lines omitted]"));
        }

        self.last_command = cmd_desc;
        self.last_exit_code = Some(code);
        self.last_output_lines = lines;
        self.output_scroll = self.last_output_lines.len().saturating_sub(8);
        Ok(code)
    }
}

// Stage beside the original so the final rename stays on the same filesystem.
// Recheck the source after writing to catch outside edits made while staging.
pub(crate) fn replace_dev_file(target: &Path, original: &str, body: &str) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let meta = fs::symlink_metadata(target).map_err(|e| format!("source unavailable: {e}"))?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err("source is not a writable regular file".into());
    }
    let temp = target.with_file_name(format!(
        ".broadsword-save-{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&temp).map_err(|e| format!("cannot stage save: {e}"))?;
    let result = (|| {
        file.set_permissions(meta.permissions())
            .and_then(|_| file.write_all(body.as_bytes()))
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("cannot write draft: {e}"))?;
        drop(file);
        let current = fs::read(target).map_err(|e| format!("cannot recheck source: {e}"))?;
        if current != original.as_bytes() {
            return Err("file changed on disk, draft kept".into());
        }
        fs::rename(&temp, target).map_err(|e| format!("cannot replace source: {e}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn collect_crate_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p: PathBuf = entry.path();
        if p.is_dir() {
            // Below the crate root, descend into every folder so `src/bin/*.rs`
            // and nested modules are listed (GAP-11 fix: they were skipped).
            if let Some(name) = p.file_name().and_then(|s| s.to_str())
                && if dir == root {
                    matches!(name, "src" | "tests" | "examples")
                } else {
                    !name.starts_with('.') && !entry.file_type().is_ok_and(|t| t.is_symlink())
                }
            {
                collect_crate_files(root, &p, out);
            }
        } else if p.is_file() {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            let is_cargo = p.file_name().and_then(|s| s.to_str()) == Some("Cargo.toml");
            if (is_cargo || ext == "rs")
                && let Ok(rel) = p.strip_prefix(root)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

pub(crate) fn read_cargo_package_name(crate_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let mut in_pkg = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_pkg = line == "[package]";
            continue;
        }
        if in_pkg && let Some(rest) = line.strip_prefix("name") {
            let rest = rest.trim();
            if let Some(val) = rest.strip_prefix('=') {
                let name = val.trim().trim_matches('"').trim_matches('\'');
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut c = idx.min(s.len());
    while c > 0 && !s.is_char_boundary(c) {
        c -= 1;
    }
    c
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioMasterFx {
    #[default]
    Clean,
    WarmDrive,
    LowPass,
}

impl AudioMasterFx {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::WarmDrive => "warm",
            Self::LowPass => "lowpass",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Clean => "FX:CLN",
            Self::WarmDrive => "FX:WRM",
            Self::LowPass => "FX:LPF",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clean" => Ok(Self::Clean),
            "warm" => Ok(Self::WarmDrive),
            "lowpass" => Ok(Self::LowPass),
            other => Err(format!("unknown audio_fx '{other}'")),
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Clean => Self::WarmDrive,
            Self::WarmDrive => Self::LowPass,
            Self::LowPass => Self::Clean,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioPatternState {
    pub bpm: f32,
    pub playing: bool,
    pub playhead_step: usize,
    pub steps: [[bool; 16]; 4],
    pub track_muted: [bool; 4],
    pub track_gain: [f32; 4],
    pub selected_track: usize,
    pub stereo_export: bool,
    pub master_fx: AudioMasterFx,
    pub last_wav_bytes: usize,
    pub last_peak: f32,
    pub spectrum_bands: [f32; 8],
    step_accum_secs: f32,
}

impl Default for AudioPatternState {
    fn default() -> Self {
        let mut steps = [[false; 16]; 4];
        // Kick
        for s in [0, 4, 8, 12] {
            steps[0][s] = true;
        }
        // Snare
        for s in [4, 12] {
            steps[1][s] = true;
        }
        // Bass
        for s in [0, 3, 6, 8, 10, 14] {
            steps[2][s] = true;
        }
        // Lead
        for s in [2, 7, 11, 15] {
            steps[3][s] = true;
        }
        Self {
            bpm: 120.0,
            playing: false,
            playhead_step: 0,
            steps,
            track_muted: [false; 4],
            track_gain: [1.0; 4],
            selected_track: 0,
            stereo_export: true,
            master_fx: AudioMasterFx::Clean,
            last_wav_bytes: 0,
            last_peak: 0.0,
            spectrum_bands: [0.0; 8],
            step_accum_secs: 0.0,
        }
    }
}

impl AudioPatternState {
    pub fn toggle_step(&mut self, track: usize, step: usize) {
        if track < self.steps.len() && step < 16 {
            self.steps[track][step] = !self.steps[track][step];
        }
    }

    pub fn toggle_track_mute(&mut self, track: usize) {
        if track < self.track_muted.len() {
            self.track_muted[track] = !self.track_muted[track];
        }
    }

    pub fn adjust_track_gain(&mut self, track: usize, delta: f32) {
        if track < self.track_gain.len() && delta.is_finite() {
            self.track_gain[track] = (self.track_gain[track] + delta).clamp(0.0, 1.5);
        }
    }

    pub fn select_next_track(&mut self) {
        self.selected_track = (self.selected_track + 1) % self.steps.len();
    }

    pub fn toggle_stereo_export(&mut self) {
        self.stereo_export = !self.stereo_export;
    }

    pub fn cycle_master_fx(&mut self) -> AudioMasterFx {
        self.master_fx = self.master_fx.next();
        self.master_fx
    }

    pub fn apply_master_fx_mono(&self, mix: &mut [f32], sample_rate: u32) {
        if sample_rate == 0 || mix.is_empty() {
            return;
        }
        match self.master_fx {
            AudioMasterFx::Clean => {}
            AudioMasterFx::WarmDrive => {
                let norm = 2.2_f32.tanh();
                for s in mix.iter_mut() {
                    *s = ((*s * 2.2).tanh() / norm).clamp(-1.0, 1.0);
                }
            }
            AudioMasterFx::LowPass => {
                let dt = 1.0 / sample_rate as f32;
                let rc = 1.0 / (2.0 * std::f32::consts::PI * 900.0);
                let alpha = dt / (rc + dt);
                let mut state = 0.0_f32;
                for s in mix.iter_mut() {
                    state += alpha * (*s - state);
                    *s = state.clamp(-1.0, 1.0);
                }
            }
        }
    }

    pub fn apply_master_fx_stereo(&self, mix_lr: &mut [[f32; 2]], sample_rate: u32) {
        if sample_rate == 0 || mix_lr.is_empty() {
            return;
        }
        match self.master_fx {
            AudioMasterFx::Clean => {}
            AudioMasterFx::WarmDrive => {
                let norm = 2.2_f32.tanh();
                for [l, r] in mix_lr.iter_mut() {
                    *l = ((*l * 2.2).tanh() / norm).clamp(-1.0, 1.0);
                    *r = ((*r * 2.2).tanh() / norm).clamp(-1.0, 1.0);
                }
            }
            AudioMasterFx::LowPass => {
                let dt = 1.0 / sample_rate as f32;
                let rc = 1.0 / (2.0 * std::f32::consts::PI * 900.0);
                let alpha = dt / (rc + dt);
                let mut state_l = 0.0_f32;
                let mut state_r = 0.0_f32;
                for [l, r] in mix_lr.iter_mut() {
                    state_l += alpha * (*l - state_l);
                    state_r += alpha * (*r - state_r);
                    *l = state_l.clamp(-1.0, 1.0);
                    *r = state_r.clamp(-1.0, 1.0);
                }
            }
        }
    }

    pub const fn track_name(track: usize) -> &'static str {
        match track {
            0 => "KCK",
            1 => "SNR",
            2 => "BAS",
            3 => "LED",
            _ => "TRK",
        }
    }

    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    pub fn advance(&mut self, dt_secs: f32) {
        if !self.playing || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }
        let step_dur = 60.0 / (self.bpm.clamp(40.0, 240.0) * 4.0);
        self.step_accum_secs += dt_secs;
        while self.step_accum_secs >= step_dur {
            self.step_accum_secs -= step_dur;
            self.playhead_step = (self.playhead_step + 1) % 16;
            for band in &mut self.spectrum_bands {
                *band *= 0.65;
            }
            let st = self.playhead_step;
            let active_gain = |t: usize| -> f32 {
                if self.steps[t][st] && !self.track_muted[t] {
                    self.track_gain[t].clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let gk = active_gain(0);
            if gk > 0.0 {
                self.spectrum_bands[0] = (0.95 * gk).max(self.spectrum_bands[0]);
                self.spectrum_bands[1] = (0.72 * gk).max(self.spectrum_bands[1]);
            }
            let gs = active_gain(1);
            if gs > 0.0 {
                self.spectrum_bands[3] = (0.85 * gs).max(self.spectrum_bands[3]);
                self.spectrum_bands[5] = (0.65 * gs).max(self.spectrum_bands[5]);
            }
            let gb = active_gain(2);
            if gb > 0.0 {
                self.spectrum_bands[1] = self.spectrum_bands[1].max(0.82 * gb);
                self.spectrum_bands[2] = (0.78 * gb).max(self.spectrum_bands[2]);
            }
            let gl = active_gain(3);
            if gl > 0.0 {
                self.spectrum_bands[4] = (0.76 * gl).max(self.spectrum_bands[4]);
                self.spectrum_bands[6] = (0.88 * gl).max(self.spectrum_bands[6]);
                self.spectrum_bands[7] = (0.62 * gl).max(self.spectrum_bands[7]);
            }
        }
    }

    fn render_step_stems(
        &self,
        step: usize,
        sample_idx: usize,
        sample_rate: u32,
        gains: [f32; 4],
    ) -> [f32; 4] {
        let bass_freqs = [55.0_f32, 65.41, 73.42, 82.41];
        let lead_freqs = [440.0_f32, 523.25, 587.33, 659.25];
        let bass_f = bass_freqs[(step / 4) % bass_freqs.len()];
        let lead_f = lead_freqs[step % lead_freqs.len()];
        let t = sample_idx as f32 / sample_rate as f32;

        let kick = if gains[0] > 0.0 {
            let env = (-t * 22.0).exp();
            let freq = 48.0 + 120.0 * (-t * 36.0).exp();
            (TAU * freq * t).sin() * env * 0.55 * gains[0]
        } else {
            0.0
        };
        let snare = if gains[1] > 0.0 {
            let env = (-t * 28.0).exp();
            let noise = ((sample_idx as u32).wrapping_mul(1664525).wrapping_add(1013904223) >> 16)
                as f32
                / 32768.0
                - 1.0;
            let body = (TAU * 190.0 * t).sin();
            (noise * 0.65 + body * 0.35) * env * 0.40 * gains[1]
        } else {
            0.0
        };
        let bass = if gains[2] > 0.0 {
            let env = (-t * 9.0).exp();
            (TAU * bass_f * t).sin() * env * 0.35 * gains[2]
        } else {
            0.0
        };
        let lead = if gains[3] > 0.0 {
            let env = (-t * 11.0).exp();
            let tri = (TAU * lead_f * t).sin() + 0.25 * (TAU * lead_f * 2.0 * t).sin();
            tri * env * 0.28 * gains[3]
        } else {
            0.0
        };
        [kick, snare, bass, lead]
    }

    fn active_step_gains(&self, step: usize) -> [f32; 4] {
        let step = step % 16;
        let g = |t: usize| -> f32 {
            if self.steps[t][step] && !self.track_muted[t] {
                self.track_gain[t].clamp(0.0, 1.5)
            } else {
                0.0
            }
        };
        [g(0), g(1), g(2), g(3)]
    }

    fn synthesize_step_into(&self, step: usize, sample_rate: u32, out: &mut [f32]) {
        if sample_rate == 0 || out.is_empty() {
            return;
        }
        let step = step % 16;
        let gains = self.active_step_gains(step);
        for (i, slot) in out.iter_mut().enumerate() {
            let [kick, snare, bass, lead] = self.render_step_stems(step, i, sample_rate, gains);
            *slot = (kick + snare + bass + lead).clamp(-0.98, 0.98);
        }
    }

    fn synthesize_step_stereo_into(&self, step: usize, sample_rate: u32, out_lr: &mut [[f32; 2]]) {
        if sample_rate == 0 || out_lr.is_empty() {
            return;
        }
        let step = step % 16;
        let gains = self.active_step_gains(step);
        // Kick & Bass centered (0.75, 0.75); Snare slightly left (0.88, 0.52); Lead slightly right (0.52, 0.88).
        for (i, slot) in out_lr.iter_mut().enumerate() {
            let [kick, snare, bass, lead] = self.render_step_stems(step, i, sample_rate, gains);
            let left = (kick + bass) * 0.75 + snare * 0.88 + lead * 0.52;
            let right = (kick + bass) * 0.75 + snare * 0.52 + lead * 0.88;
            *slot = [left.clamp(-0.98, 0.98), right.clamp(-0.98, 0.98)];
        }
    }

    pub fn synthesize_step_pcm16(&self, step: usize, sample_rate: u32) -> Vec<i16> {
        if sample_rate == 0 {
            return Vec::new();
        }
        let bpm = self.bpm.clamp(40.0, 240.0);
        let step_secs = 60.0 / (bpm * 4.0);
        let samples_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
        let mut mix = vec![0.0_f32; samples_per_step];
        self.synthesize_step_into(step, sample_rate, &mut mix);
        self.apply_master_fx_mono(&mut mix, sample_rate);
        mix.into_iter()
            .map(|v| (v * i16::MAX as f32).round() as i16)
            .collect()
    }

    /// Synthesizes one sequencer step into interleaved stereo PCM16 (`[L0, R0, L1, R1, ...]`).
    pub fn synthesize_step_stereo_pcm16(&self, step: usize, sample_rate: u32) -> Vec<i16> {
        if sample_rate == 0 {
            return Vec::new();
        }
        let bpm = self.bpm.clamp(40.0, 240.0);
        let step_secs = 60.0 / (bpm * 4.0);
        let frames_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
        let mut mix_lr = vec![[0.0_f32; 2]; frames_per_step];
        self.synthesize_step_stereo_into(step, sample_rate, &mut mix_lr);
        self.apply_master_fx_stereo(&mut mix_lr, sample_rate);
        let mut out = Vec::with_capacity(frames_per_step * 2);
        for &[l, r] in &mix_lr {
            out.push((l * i16::MAX as f32).round() as i16);
            out.push((r * i16::MAX as f32).round() as i16);
        }
        out
    }

    pub fn synthesize_wav(&mut self) -> Vec<u8> {
        let sample_rate: u32 = 22_050;
        let bpm = self.bpm.clamp(40.0, 240.0);
        let step_secs = 60.0 / (bpm * 4.0);
        let samples_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
        let total_samples = samples_per_step * 16;
        let mut mix = vec![0.0_f32; total_samples];

        for step in 0..16 {
            let base = step * samples_per_step;
            self.synthesize_step_into(step, sample_rate, &mut mix[base..base + samples_per_step]);
        }
        self.apply_master_fx_mono(&mut mix, sample_rate);

        let (peak, bands) = analyze_peak_and_bands(&mix);
        let pcm: Vec<i16> = mix
            .iter()
            .map(|&v| (v * i16::MAX as f32).round() as i16)
            .collect();

        let wav = encode_pcm16_wav_bytes(sample_rate, &pcm);
        self.last_wav_bytes = wav.len();
        self.last_peak = peak;
        self.spectrum_bands = bands;
        wav
    }

    pub fn synthesize_stereo_wav(&mut self) -> Vec<u8> {
        let sample_rate: u32 = 22_050;
        let bpm = self.bpm.clamp(40.0, 240.0);
        let step_secs = 60.0 / (bpm * 4.0);
        let samples_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
        let total_frames = samples_per_step * 16;
        let mut mix_lr = vec![[0.0_f32; 2]; total_frames];

        for step in 0..16 {
            let base = step * samples_per_step;
            self.synthesize_step_stereo_into(
                step,
                sample_rate,
                &mut mix_lr[base..base + samples_per_step],
            );
        }
        self.apply_master_fx_stereo(&mut mix_lr, sample_rate);

        let mono_env: Vec<f32> = mix_lr
            .iter()
            .map(|&[l, r]| l.abs().max(r.abs()))
            .collect();
        let (peak, bands) = analyze_peak_and_bands(&mono_env);
        let mut interleaved = Vec::with_capacity(total_frames * 2);
        for &[l, r] in &mix_lr {
            interleaved.push((l * i16::MAX as f32).round() as i16);
            interleaved.push((r * i16::MAX as f32).round() as i16);
        }

        let wav = encode_pcm16_stereo_wav_bytes(sample_rate, &interleaved);
        self.last_wav_bytes = wav.len();
        self.last_peak = peak;
        self.spectrum_bands = bands;
        wav
    }

    pub fn synthesize_wav_and_publish(&mut self, db: &mut AssetDb) -> Vec<u8> {
        let wav = self.synthesize_wav();
        self.publish_wav_asset(db, "audio://masters/track_01_master.wav", "wav_pcm16", &wav);
        wav
    }

    pub fn synthesize_stereo_wav_and_publish(&mut self, db: &mut AssetDb) -> Vec<u8> {
        let wav = self.synthesize_stereo_wav();
        self.publish_wav_asset(
            db,
            "audio://studio/pattern_stereo.wav",
            "wav_pcm16_stereo",
            &wav,
        );
        wav
    }

    fn publish_wav_asset(&self, db: &mut AssetDb, uri: &str, format: &str, wav: &[u8]) {
        let bpm = self.bpm.clamp(40.0, 240.0);
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), format.into());
        meta.insert("sample_rate".into(), "22050".into());
        meta.insert("bpm".into(), format!("{bpm:.1}"));
        meta.insert("bytes".into(), wav.len().to_string());
        db.upsert(uri, AssetKind::Audio, wav.to_vec(), meta);
    }
}

fn analyze_peak_and_bands(samples: &[f32]) -> (f32, [f32; 8]) {
    let mut peak = 0.0_f32;
    let mut bands = [0.0_f32; 8];
    let band_chunk = (samples.len() / 8).max(1);
    for (idx, &v) in samples.iter().enumerate() {
        let av = v.abs();
        if av > peak {
            peak = av;
        }
        let b = (idx / band_chunk).min(7);
        if av > bands[b] {
            bands[b] = av;
        }
    }
    (peak, bands)
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaClip {
    pub id: u32,
    pub name: String,
    pub track: u8,
    pub start_sec: f32,
    pub duration_sec: f32,
    pub gain_db: f32,
}

#[derive(Debug, Clone)]
pub struct MediaStudioState {
    pub clips: Vec<MediaClip>,
    pub selected_clip_idx: usize,
    pub playhead_sec: f32,
    pub playing: bool,
    pub timeline_len_sec: f32,
    pub last_edl_bytes: usize,
    pub last_mp4_bytes: usize,
    next_clip_id: u32,
}

impl Default for MediaStudioState {
    fn default() -> Self {
        Self {
            clips: vec![
                MediaClip {
                    id: 1,
                    name: "INTRO_SHOT".to_string(),
                    track: 0,
                    start_sec: 0.0,
                    duration_sec: 4.5,
                    gain_db: 0.0,
                },
                MediaClip {
                    id: 2,
                    name: "TERRAIN_FLY".to_string(),
                    track: 0,
                    start_sec: 4.5,
                    duration_sec: 6.5,
                    gain_db: 0.0,
                },
                MediaClip {
                    id: 3,
                    name: "AMBIENT_BED".to_string(),
                    track: 1,
                    start_sec: 0.0,
                    duration_sec: 11.0,
                    gain_db: -4.0,
                },
                MediaClip {
                    id: 4,
                    name: "SFX_STING".to_string(),
                    track: 1,
                    start_sec: 11.0,
                    duration_sec: 3.0,
                    gain_db: -1.5,
                },
            ],
            selected_clip_idx: 0,
            playhead_sec: 2.0,
            playing: false,
            timeline_len_sec: 16.0,
            last_edl_bytes: 0,
            last_mp4_bytes: 0,
            next_clip_id: 5,
        }
    }
}

impl MediaStudioState {
    pub(crate) fn swap_edit_list(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.clips, &mut other.clips);
        std::mem::swap(&mut self.selected_clip_idx, &mut other.selected_clip_idx);
        std::mem::swap(&mut self.next_clip_id, &mut other.next_clip_id);
    }

    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    pub fn advance(&mut self, dt_secs: f32) {
        if !self.playing || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }
        self.playhead_sec = (self.playhead_sec + dt_secs) % self.timeline_len_sec.max(1.0);
    }

    pub fn scrub_to(&mut self, sec: f32) {
        if sec.is_finite() {
            self.playhead_sec = sec.clamp(0.0, self.timeline_len_sec);
        }
    }

    pub fn select_next_clip(&mut self) {
        if !self.clips.is_empty() {
            self.selected_clip_idx = (self.selected_clip_idx + 1) % self.clips.len();
        }
    }

    pub fn trim_selected(&mut self, delta_sec: f32) {
        if let Some(c) = self.clips.get_mut(self.selected_clip_idx)
            && delta_sec.is_finite()
        {
            c.duration_sec = (c.duration_sec + delta_sec).clamp(0.5, 12.0);
        }
    }

    pub fn adjust_gain(&mut self, delta_db: f32) {
        if let Some(c) = self.clips.get_mut(self.selected_clip_idx)
            && delta_db.is_finite()
        {
            c.gain_db = (c.gain_db + delta_db).clamp(-24.0, 12.0);
        }
    }

    /// Ensures `next_clip_id` is strictly greater than `max_existing_id`
    /// (saturating at `u32::MAX`) so subsequent splits do not collide with
    /// restored clip IDs.
    pub fn ensure_next_clip_id_above(&mut self, max_existing_id: u32) {
        self.next_clip_id = self.next_clip_id.max(max_existing_id.saturating_add(1));
    }

    pub fn split_selected_at_playhead(&mut self) -> bool {
        if self.clips.len() >= 16 || self.selected_clip_idx >= self.clips.len() {
            return false;
        }
        let orig = self.clips[self.selected_clip_idx].clone();
        if orig.duration_sec < 1.0 {
            return false;
        }
        let id = self.next_clip_id;
        if self.clips.iter().any(|c| c.id == id) {
            return false;
        }
        let split_at = if self.playhead_sec > orig.start_sec + 0.25
            && self.playhead_sec < orig.start_sec + orig.duration_sec - 0.25
        {
            self.playhead_sec
        } else {
            orig.start_sec + orig.duration_sec * 0.5
        };
        let d1 = (split_at - orig.start_sec).max(0.25);
        let d2 = (orig.duration_sec - d1).max(0.25);
        self.clips[self.selected_clip_idx].duration_sec = d1;
        self.next_clip_id = self.next_clip_id.saturating_add(1);
        let right = MediaClip {
            id,
            name: format!("{}_B", orig.name),
            track: orig.track,
            start_sec: split_at,
            duration_sec: d2,
            gain_db: orig.gain_db,
        };
        self.clips.insert(self.selected_clip_idx + 1, right);
        true
    }

    pub fn export_edl_and_publish(&mut self, doc: &mut LiveDocument) -> Result<(String, String), String> {
        let specs: Vec<EdlClipSpec<'_>> = self
            .clips
            .iter()
            .map(|c| EdlClipSpec {
                name: &c.name,
                track: if c.track == 0 { "V" } else { "A" },
                start_sec: c.start_sec,
                duration_sec: c.duration_sec,
                gain_db: c.gain_db,
            })
            .collect();
        let edl = export_edl_text("BROADSWORD_MEDIA_TIMELINE", &specs)?;
        self.last_edl_bytes = edl.len();

        let uri = "media://timelines/master.edl".to_string();
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "cmx3600_edl".into());
        meta.insert("clips".into(), self.clips.len().to_string());
        doc.db
            .upsert(&uri, AssetKind::Generic, edl.as_bytes().to_vec(), meta);
        Ok((uri, edl))
    }
}

#[derive(Debug, Clone)]
pub struct EdaPad {
    pub x: usize,
    pub y: usize,
    pub net: u8,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct EdaStudioState {
    pub width: usize,
    pub height: usize,
    pub active_layer: u8,
    pub pads: Vec<EdaPad>,
    pub top_copper: Vec<bool>,
    pub bottom_copper: Vec<bool>,
    pub drc_violations: usize,
    pub drc_summary: String,
    pub drc_engine: String,
    pub last_gerber_bytes: usize,
}

impl Default for EdaStudioState {
    fn default() -> Self {
        let width = 16;
        let height = 10;
        let mut state = Self {
            width,
            height,
            active_layer: 0,
            pads: vec![
                EdaPad {
                    x: 2,
                    y: 2,
                    net: 1,
                    label: "U1.VCC".to_string(),
                },
                EdaPad {
                    x: 13,
                    y: 2,
                    net: 1,
                    label: "J1.VCC".to_string(),
                },
                EdaPad {
                    x: 2,
                    y: 7,
                    net: 2,
                    label: "U1.GND".to_string(),
                },
                EdaPad {
                    x: 13,
                    y: 7,
                    net: 2,
                    label: "J1.GND".to_string(),
                },
            ],
            top_copper: vec![false; width * height],
            bottom_copper: vec![false; width * height],
            drc_violations: 0,
            drc_summary: "16x10 GRID DRC: 0 ERR".to_string(),
            drc_engine: "16x10_grid_clearance".to_string(),
            last_gerber_bytes: 0,
        };
        for gx in 3..=12 {
            state.top_copper[2 * width + gx] = true;
            state.bottom_copper[7 * width + gx] = true;
        }
        let _ = state.run_drc();
        state
    }
}

impl EdaStudioState {
    pub fn toggle_layer(&mut self) {
        self.active_layer = u8::from(self.active_layer == 0);
    }

    pub fn toggle_trace(&mut self, gx: usize, gy: usize) -> bool {
        if gx >= self.width || gy >= self.height {
            return false;
        }
        if self.pads.iter().any(|p| p.x == gx && p.y == gy) {
            return false;
        }
        let idx = gy * self.width + gx;
        if self.active_layer == 0 {
            self.top_copper[idx] = !self.top_copper[idx];
        } else {
            self.bottom_copper[idx] = !self.bottom_copper[idx];
        }
        let _ = self.run_drc();
        true
    }

    pub fn clear_traces(&mut self) {
        self.top_copper.fill(false);
        self.bottom_copper.fill(false);
        let _ = self.run_drc();
    }

    /// Checks simplified 16x10 grid board-edge clearance and pad-short rules (not a full `eda-pcb` DRC).
    pub fn run_drc(&mut self) -> usize {
        let mut violations = 0usize;
        for gy in 0..self.height {
            for gx in 0..self.width {
                let idx = gy * self.width + gx;
                for grid in [&self.top_copper, &self.bottom_copper] {
                    if !grid[idx] {
                        continue;
                    }
                    // Board-edge clearance keepout on the 16x10 interactive cell grid
                    if gx == 0 || gx + 1 == self.width || gy == 0 || gy + 1 == self.height {
                        violations += 1;
                        continue;
                    }
                    // Copper trace touching two different nets at once => short
                    let mut touched_nets = 0u8;
                    for p in &self.pads {
                        let manh = p.x.abs_diff(gx) + p.y.abs_diff(gy);
                        if manh <= 1 {
                            touched_nets |= p.net;
                        }
                    }
                    if touched_nets.count_ones() > 1 {
                        violations += 1;
                    }
                }
            }
        }
        self.drc_engine = "16x10_grid_clearance".to_string();
        self.drc_violations = violations;
        self.drc_summary = if violations == 0 {
            "16x10 GRID DRC: 0 ERR".to_string()
        } else {
            format!("16x10 GRID DRC: {violations} CLEARANCE")
        };
        violations
    }

    pub fn export_gerber_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String, String), String> {
        let _ = self.run_drc();
        let pads: Vec<(usize, usize)> = self.pads.iter().map(|p| (p.x, p.y)).collect();
        let mut traces = Vec::new();
        for gy in 0..self.height {
            for gx in 0..self.width {
                let idx = gy * self.width + gx;
                if self.top_copper[idx] {
                    traces.push((gx, gy, 0));
                }
                if self.bottom_copper[idx] {
                    traces.push((gx, gy, 1));
                }
            }
        }
        let gbr = export_pcb_gerber_rs274x(
            "BROADSWORD_CTRL",
            self.width,
            self.height,
            2.54,
            &pads,
            &traces,
            self.active_layer,
        )?;
        let drl = export_pcb_excellon_drl(&pads, 2.54)?;
        self.last_gerber_bytes = gbr.len() + drl.len();

        let uri = "eda://boards/main_top.gbr".to_string();
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "rs274x".into());
        meta.insert("layer".into(), self.active_layer.to_string());
        meta.insert("drc_engine".into(), self.drc_engine.clone());
        meta.insert("drc_violations".into(), self.drc_violations.to_string());
        doc.db
            .upsert(&uri, AssetKind::Generic, gbr.as_bytes().to_vec(), meta);

        let mut dmeta = BTreeMap::new();
        dmeta.insert("format".into(), "excellon".into());
        doc.db.upsert(
            "eda://boards/main.drl",
            AssetKind::Generic,
            drl.as_bytes().to_vec(),
            dmeta,
        );
        Ok((uri, gbr, drl))
    }

    /// Updates EDA DRC status from an authoritative `eda-pcb` DRC report.
    pub fn apply_real_drc_report(&mut self, violations: usize, engine: impl Into<String>) {
        self.drc_violations = violations;
        self.drc_engine = engine.into();
        self.drc_summary = if violations == 0 {
            "EDA-PCB DRC: 0 ERR".to_string()
        } else {
            format!("EDA-PCB DRC: {violations} ERR")
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeamCase {
    Cantilever,
    SimplySupported,
    CombinedCantilever,
}

impl BeamCase {
    pub(crate) fn force_n(self, load_kn: f32) -> [f64; 3] {
        let p = -f64::from(load_kn) * 1000.0;
        match self {
            Self::Cantilever | Self::SimplySupported => [0.0, p, 0.0],
            Self::CombinedCantilever => [0.25 * p, 0.5 * p, 0.0],
        }
    }
}

/// Display data for the base Tet10 solution, shared by transactional UI edits.
#[derive(Debug)]
pub struct FemSurface {
    pub(crate) dims_m: [f64; 3],
    pub(crate) nodes: Vec<FemSurfaceNode>,
    pub(crate) triangles: Vec<[usize; 3]>,
    pub(crate) peak_pa: f64,
    pub(crate) peak_position_m: Option<[f64; 3]>,
    pub(crate) rms_pa: f64,
    pub(crate) reaction_y_n: [f64; 2],
    pub(crate) load_location: &'static str,
    pub(crate) tet_count: usize,
    pub(crate) dof_count: usize,
}

#[derive(Debug)]
pub(crate) struct FemSurfaceNode {
    pub position_m: [f64; 3],
    pub displacement_m: [f64; 3],
    pub stress_pa: f64,
}

#[derive(Debug, Clone)]
pub struct SimStudioState {
    pub surface: Option<std::sync::Arc<FemSurface>>,
    pub preset_idx: usize,
    /// Spread the simply supported load uniformly over the middle quarter.
    pub supported_strip: bool,
    /// Per-station stress relative to the peak. Unavailable in analytical mode.
    pub relative_stress: Option<[f32; 16]>,
    pub load_kn: f32,
    pub stiffness_gpa: f32,
    pub length_m: f32,
    pub max_deflection_mm: f32,
    pub max_stress_mpa: f32,
    pub safety_factor: Option<f64>,
    pub natural_freq_hz: Option<f64>,
    pub solver_label: String,
    pub profile_y: [f32; 16],
    pub solve_count: u64,
}

impl Default for SimStudioState {
    fn default() -> Self {
        let mut s = Self {
            preset_idx: 0,
            surface: None,
            supported_strip: false,
            relative_stress: None,
            load_kn: 12.0,
            stiffness_gpa: 200.0,
            length_m: 2.0,
            max_deflection_mm: 0.0,
            max_stress_mpa: 0.0,
            safety_factor: None,
            natural_freq_hz: None,
            solver_label: "1D BEAM ANALYTIC".to_string(),
            profile_y: [0.0; 16],
            solve_count: 0,
        };
        s.solve_fem();
        s
    }
}

impl SimStudioState {
    pub(crate) fn load_case(&self) -> BeamCase {
        match self.preset_idx % 3 {
            0 => BeamCase::Cantilever,
            1 => BeamCase::SimplySupported,
            _ => BeamCase::CombinedCantilever,
        }
    }

    pub fn preset_name(&self) -> &'static str {
        match self.load_case() {
            BeamCase::Cantilever => "CANTILEVER_BEAM",
            BeamCase::SimplySupported if self.supported_strip => "SUPPORTED_STRIP",
            BeamCase::SimplySupported => "SIMPLY_SUPPORTED",
            BeamCase::CombinedCantilever => "COMBINED_CANTILEVER",
        }
    }

    /// Integrating the midspan influence function over a centred strip
    /// of width a*L gives a factor 1 - a^2/2 + a^3/8 relative to a line load.
    pub(crate) fn supported_beam_coefficients(&self) -> (f64, f64) {
        let a = if self.supported_strip { 0.25_f64 } else { 0.0 };
        ((1.0 - a * a / 2.0 + a * a * a / 8.0) / 48.0, (2.0 - a) / 8.0)
    }

    pub fn cycle_preset(&mut self) {
        self.preset_idx = (self.preset_idx + 1) % 3;
        self.solve_fem();
    }

    pub fn adjust_load(&mut self, delta_kn: f32) {
        if delta_kn.is_finite() {
            self.load_kn = (self.load_kn + delta_kn).clamp(1.0, 100.0);
            self.solve_fem();
        }
    }

    pub fn adjust_stiffness(&mut self, delta_gpa: f32) {
        if delta_gpa.is_finite() {
            self.stiffness_gpa = (self.stiffness_gpa + delta_gpa).clamp(20.0, 400.0);
            self.solve_fem();
        }
    }

    /// Evaluates the simplified 1D Euler-Bernoulli analytic beam estimator (not a full 3D `fem` mesh solve).
    pub fn solve_fem(&mut self) {
        let case = self.load_case();
        let [fx, fy, _] = case.force_n(self.load_kn);
        let p_n = fy.abs();
        let e_pa = f64::from(self.stiffness_gpa) * 1.0e9;
        let l = f64::from(self.length_m);
        // 100mm x 140mm rectangular steel/alloy section inertia I = b*h^3 / 12
        let b = 0.10_f64;
        let h = 0.14_f64;
        let inertia = (b * h * h * h) / 12.0;
        let section_z = inertia / (h * 0.5);
        let mass_per_len = 7850.0 * b * h;

        let (k_def, k_mom, beta) = match case {
            BeamCase::Cantilever => (1.0 / 3.0, 1.0, Some(1.875104)),
            BeamCase::SimplySupported => {
                let (deflection, moment) = self.supported_beam_coefficients();
                (deflection, moment, Some(std::f64::consts::PI))
            }
            BeamCase::CombinedCantilever => (1.0 / 3.0, 1.0, None),
        };

        let delta_m = k_def * p_n * l * l * l / (e_pa * inertia);
        let max_moment = k_mom * p_n * l;
        let stress_pa = max_moment / section_z + fx.abs() / (b * h);
        self.max_deflection_mm = (delta_m * 1000.0) as f32;
        self.max_stress_mpa = (stress_pa / 1.0e6) as f32;
        self.safety_factor = (stress_pa > 0.0).then(|| 250e6 / stress_pa);
        self.natural_freq_hz = beta.map(|v| {
            v.powi(2) * (e_pa * inertia / mass_per_len).sqrt() / (std::f64::consts::TAU * l * l)
        });
        self.solver_label = "1D BEAM ANALYTIC".into();
        self.surface = None;
        self.relative_stress = None;

        for (i, y) in self.profile_y.iter_mut().enumerate() {
            let u = i as f32 / 15.0;
            *y = if p_n == 0.0 {
                0.0
            } else if case == BeamCase::SimplySupported {
                let x = u.min(1.0 - u);
                if self.supported_strip {
                    // Integrate the bending moment up to x on the left half.
                    let start = 0.375_f32;
                    let slope = 0.5_f32.powi(2) / 4.0 - 0.125_f32.powi(3) / 1.5;
                    (slope * x - x.powi(3) / 12.0 + (x - start).max(0.).powi(4) / 6.0)
                        / k_def as f32
                } else {
                    x * (3.0 - 4.0 * x * x)
                }
            } else {
                0.5 * u * u * (3.0 - u)
            };
        }
        self.solve_count += 1;
    }

    pub fn publish_fem_to_live_doc(&mut self, doc: &mut LiveDocument) -> Result<String, String> {
        crate::capability_pipeline::execute_real_fem_solve(self, doc).map(|r| r.asset_uri)
    }

    /// Updates SimStudioState from an authoritative `fem` 3D elasticity / beam solution.
    pub fn apply_real_fem_solution(
        &mut self,
        max_deflection_mm: f32,
        max_stress_mpa: f32,
        safety_factor: Option<f64>,
        natural_freq_hz: Option<f64>,
        profile_y: [f32; 16],
        solver_label: impl Into<String>,
    ) {
        self.surface = None;
        self.relative_stress = None;
        self.max_deflection_mm = max_deflection_mm;
        self.max_stress_mpa = max_stress_mpa;
        self.safety_factor = safety_factor;
        self.natural_freq_hz = natural_freq_hz;
        self.profile_y = profile_y;
        self.solver_label = solver_label.into();
        self.solve_count += 1;
    }
}

/// Interactive DCC Stage state owned by [`StudioInteractiveState`] (`GAP2-04`).
///
/// Wraps [`crate::dcc_stage::DccStageSession`] lazily so constructing default workspaces
/// for unrelated studios stays zero-cost while DCC stage actions operate on real OpenUSD,
/// rigging/IK/DQS, open-human character ingest, and headless `studio-render` lookdev APIs.
#[derive(Debug, Clone)]
pub struct DccStudioState {
    session: Option<crate::dcc_stage::DccStageSession>,
    pub scrub_step_sec: f64,
    pub last_lookdev_png: Option<PathBuf>,
    pub last_status: String,
}

impl Default for DccStudioState {
    fn default() -> Self {
        Self {
            session: None,
            scrub_step_sec: 0.25,
            last_lookdev_png: None,
            last_status: "stage=default_dcc_stage t=0.00s ik=on".to_owned(),
        }
    }
}

impl DccStudioState {
    /// Returns a mutable reference to the live [`crate::dcc_stage::DccStageSession`],
    /// initializing it with the canonical 14-bone biped rig on first access.
    pub fn ensure_session(&mut self) -> Result<&mut crate::dcc_stage::DccStageSession, String> {
        if self.session.is_none() {
            let session = crate::dcc_stage::DccStageSession::new().map_err(|e| e.to_string())?;
            self.last_status = session.status_summary();
            self.session = Some(session);
        }
        Ok(self.session.as_mut().expect("session initialized above"))
    }

    /// Returns the live [`crate::dcc_stage::DccStageSession`] if already initialized.
    #[must_use]
    pub fn session(&self) -> Option<&crate::dcc_stage::DccStageSession> {
        self.session.as_ref()
    }

    /// Replaces the live session (e.g. after reloading a persisted stage file).
    pub fn set_session(&mut self, session: crate::dcc_stage::DccStageSession) {
        self.last_lookdev_png = session
            .state
            .last_lookdev_output_png
            .as_deref()
            .map(PathBuf::from);
        self.last_status = session.status_summary();
        self.session = Some(session);
    }

    /// Returns whether bipedal foot IK is currently enabled on the DCC stage session.
    #[must_use]
    pub fn foot_ik_enabled(&self) -> bool {
        self.session
            .as_ref()
            .is_none_or(|s| s.state.foot_ik.enabled)
    }

    /// Returns deterministic `dcc://hero/character_mesh` descriptor bytes for the active stage.
    #[must_use]
    pub fn deterministic_mesh_descriptor_bytes(&self) -> Vec<u8> {
        self.session
            .as_ref()
            .map(crate::dcc_stage::DccStageSession::deterministic_mesh_descriptor_bytes)
            .unwrap_or_else(|| default_dcc_stage_mesh_descriptor_bytes().to_vec())
    }

    /// Concise status line for the DCC Studio inspector panel.
    #[must_use]
    pub fn status_line(&self) -> String {
        if let Some(session) = &self.session {
            let ik = if session.state.foot_ik.enabled { "on" } else { "off" };
            let usd = match session.state.usd_active_backend {
                Some(crate::dcc_stage::UsdBackendKind::PixarNative) => "pxr",
                Some(crate::dcc_stage::UsdBackendKind::PureRust) => "rust",
                None => "none",
            };
            format!(
                "DCC t={:.2}s ik={ik} usd={usd} {}",
                session.state.scrub_time_sec, session.state.active_clip_name
            )
        } else {
            self.last_status.clone()
        }
    }

    /// Scrubs the active rig/clip at `time_sec` (solving IK and DQS skinning).
    pub fn scrub_pose(&mut self, time_sec: f64) -> Result<String, String> {
        let session = self.ensure_session()?;
        let _ = session.scrub_pose(time_sec).map_err(|e| e.to_string())?;
        let summary = session.status_summary();
        self.last_status = summary.clone();
        Ok(summary)
    }

    /// Advances the active walk/clip scrub timestamp by `scrub_step_sec` (wrapping at clip duration).
    pub fn scrub_next_step(&mut self) -> Result<String, String> {
        let step = if self.scrub_step_sec.is_finite() && self.scrub_step_sec > 0.0 {
            self.scrub_step_sec
        } else {
            0.25
        };
        let session = self.ensure_session()?;
        let period = session.state.clip_duration_sec.max(1e-3);
        let mut next = session.state.scrub_time_sec + step;
        if next >= period - 1e-6 {
            next = 0.0;
        }
        let _ = session.scrub_pose(next).map_err(|e| e.to_string())?;
        let summary = session.status_summary();
        self.last_status = summary.clone();
        Ok(summary)
    }

    /// Toggles bipedal foot IK on the active DCC stage session and re-evaluates the current pose.
    pub fn toggle_foot_ik(&mut self) -> Result<bool, String> {
        let session = self.ensure_session()?;
        session.state.foot_ik.enabled = !session.state.foot_ik.enabled;
        let enabled = session.state.foot_ik.enabled;
        let t = session.state.scrub_time_sec;
        let _ = session.scrub_pose(t).map_err(|e| e.to_string())?;
        self.last_status = session.status_summary();
        Ok(enabled)
    }

    /// Inspects an OpenUSD stage via `scene::usd_backend` and updates session state.
    pub fn open_usd_stage(
        &mut self,
        path: &Path,
        preferred_backend: Option<crate::dcc_stage::UsdBackendKind>,
        time_code: Option<f64>,
    ) -> Result<crate::dcc_stage::UsdStageInspection, String> {
        let session = self.ensure_session()?;
        let inspection = session
            .open_usd_stage(path, preferred_backend, time_code)
            .map_err(|e| e.to_string())?
            .clone();
        self.last_status = session.status_summary();
        Ok(inspection)
    }

    /// Loads a rigged glTF character (e.g. `rigged_biped.gltf`) into the active session.
    pub fn load_rig_gltf(&mut self, path: &Path) -> Result<String, String> {
        let session = self.ensure_session()?;
        let _ = session.load_rig_gltf(path).map_err(|e| e.to_string())?;
        let summary = session.status_summary();
        self.last_status = summary.clone();
        Ok(summary)
    }

    /// Ingests an artist-authored `.glb` or `.vrm` character via `open_human::load_open_character`.
    pub fn load_open_character(
        &mut self,
        path: &Path,
    ) -> Result<crate::dcc_stage::DccCharacterSummary, String> {
        let session = self.ensure_session()?;
        let summary = session
            .load_open_character(path)
            .map_err(|e| e.to_string())?
            .clone();
        self.last_status = session.status_summary();
        Ok(summary)
    }

    /// Persists the live [`crate::dcc_stage::DccStageState`] to JSON at `path`.
    pub fn save_state(&mut self, path: &Path) -> Result<(), String> {
        let session = self.ensure_session()?;
        session.save_state(path).map_err(|e| e.to_string())
    }

    /// Reloads [`crate::dcc_stage::DccStageSession`] from JSON at `path`.
    pub fn load_state(&mut self, path: &Path) -> Result<(), String> {
        let session = crate::dcc_stage::DccStageSession::load_state(path)
            .map_err(|e| e.to_string())?;
        self.set_session(session);
        Ok(())
    }

    /// Renders a headless single-frame `studio-render` lookdev PNG of the active DCC stage geometry.
    pub fn render_lookdev_png(
        &mut self,
        out_png: &Path,
        config: Option<&crate::dcc_lookdev::LookdevTurnaroundConfig>,
    ) -> Result<crate::dcc_lookdev::LookdevFrameResult, String> {
        let session = self.ensure_session()?;
        let geom = session
            .active_lookdev_geometry()
            .map_err(|e| e.to_string())?;
        let default_cfg = crate::dcc_lookdev::LookdevTurnaroundConfig::preview_from_camera_state(
            &session.state.lookdev,
        );
        let effective_cfg = config.unwrap_or(&default_cfg);
        let result = crate::dcc_lookdev::render_stage_geometry_png(&geom, effective_cfg, out_png)?;
        session.state.last_lookdev_output_png = Some(out_png.to_string_lossy().into_owned());
        self.last_lookdev_png = Some(out_png.to_path_buf());
        self.last_status = format!(
            "lookdev {}x{} ({})",
            result.verification.width, result.verification.height, result.active_backend
        );
        Ok(result)
    }

    /// Renders a headless multi-angle `studio-render` lookdev turnaround sequence into `out_dir`.
    pub fn render_lookdev_turnaround(
        &mut self,
        out_dir: &Path,
        config: Option<&crate::dcc_lookdev::LookdevTurnaroundConfig>,
    ) -> Result<crate::dcc_lookdev::LookdevTurnaroundResult, String> {
        let session = self.ensure_session()?;
        let geom = session
            .active_lookdev_geometry()
            .map_err(|e| e.to_string())?;
        let default_cfg =
            crate::dcc_lookdev::LookdevTurnaroundConfig::from_camera_state(&session.state.lookdev);
        let effective_cfg = config.unwrap_or(&default_cfg);
        let result = crate::dcc_lookdev::render_stage_turnaround(&geom, effective_cfg, out_dir)?;
        if let Some(first) = result.frames.first() {
            session.state.last_lookdev_output_png = Some(first.path.to_string_lossy().into_owned());
            self.last_lookdev_png = Some(first.path.clone());
        }
        self.last_status = format!(
            "turnaround {} frames ({})",
            result.frames.len(),
            result.active_backend
        );
        Ok(result)
    }
}

/// Default pixel dimension used when toggling interactive multi-layer Image Studio mode on.
pub const DEFAULT_IMAGE_DOC_DIM: u32 = 256;

#[derive(Debug, Clone, Default)]
pub struct StudioInteractiveState {
    pub dcc: DccStudioState,
    pub cad: CadStudioState,
    pub geo: GeoStudioState,
    pub paint: TexturePaintCanvas,
    pub image_doc: Option<crate::studio_shell::ImageDocument>,
    pub image_active_layer: usize,
    pub image_preview_channel: crate::studio_shell::ImagePreviewChannel,
    pub image_preview_cache: crate::studio_shell::ImagePreviewCache,
    pub image_stabilize: bool,
    pub dev: DevWorkspaceState,
    pub audio: AudioPatternState,
    pub daw_ui: crate::daw_workspace::DawUiSummary,
    pub media: MediaStudioState,
    pub eda: EdaStudioState,
    pub sim: SimStudioState,
    pub sim_suite: crate::sim_suite_panel::SimSuitePanel,
    pub motor: crate::motor_panel::MotorPanel,
}

impl StudioInteractiveState {
    /// Ensures a multi-layer [`crate::studio_shell::ImageDocument`] of `(width, height)` is active
    /// for Image Studio mode while leaving the 64×64 Habit `paint` canvas intact.
    ///
    /// Seeds layer 0 from `self.paint` (1:1 when sizes match, exact block-upsampled otherwise)
    /// so existing Habit artwork is preserved across multi-layer editing.
    pub fn ensure_image_doc(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<&mut crate::studio_shell::ImageDocument, String> {
        if self
            .image_doc
            .as_ref()
            .is_none_or(|d| d.width() != width || d.height() != height)
        {
            self.image_doc = Some(
                crate::studio_shell::ImageDocument::from_habit_canvas_scaled(
                    &self.paint,
                    width,
                    height,
                )
                .map_err(|e| e.to_string())?,
            );
            self.image_active_layer = 0;
            self.image_preview_cache.invalidate();
        }
        Ok(self.image_doc.as_mut().expect("initialized"))
    }

    /// Returns `true` when multi-layer [`crate::studio_shell::ImageDocument`] mode is active.
    #[must_use]
    pub fn image_doc_active(&self) -> bool {
        self.image_doc.is_some()
    }

    /// Returns `true` when multi-layer mode is active and has strokes that would sync back to
    /// `self.paint` on exit.
    pub(crate) fn image_doc_has_pending_sync(&self) -> bool {
        self.image_doc
            .as_ref()
            .is_some_and(crate::studio_shell::ImageDocument::has_strokes)
    }

    /// Exits multi-layer mode after syncing the composited result back to the 64×64 Habit `paint`
    /// canvas when strokes were drawn on the document, leaving `paint` untouched otherwise.
    pub fn disable_image_doc(&mut self) -> Result<(), String> {
        let _ = self.disable_image_doc_returning_synced()?;
        Ok(())
    }

    pub(crate) fn disable_image_doc_returning_synced(&mut self) -> Result<bool, String> {
        let mut synced = false;
        if let Some(mut doc) = self.image_doc.take() {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            if doc.undo_len() > 0 {
                synced = doc
                    .sync_to_habit_canvas_returning_changed(&mut self.paint)
                    .map_err(|e| e.to_string())?;
            }
        }
        self.image_active_layer = 0;
        self.image_preview_cache.invalidate();
        Ok(synced)
    }

    /// Returns the clamped active layer index within `image_doc` (or `0` when inactive).
    #[must_use]
    pub fn active_image_layer_index(&self) -> usize {
        match &self.image_doc {
            Some(doc) => self
                .image_active_layer
                .min(doc.layer_count().saturating_sub(1)),
            None => 0,
        }
    }

    /// Selects `index` as the active paint layer on `image_doc`, finishing any open stroke first.
    pub fn select_image_layer(&mut self, index: usize) -> Result<usize, String> {
        let Some(doc) = self.image_doc.as_mut() else {
            return Err("multi-layer ImageDocument is not active".into());
        };
        if index >= doc.layer_count() {
            return Err(format!(
                "layer index {index} out of bounds (layer_count={})",
                doc.layer_count()
            ));
        }
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        self.image_active_layer = index;
        Ok(index)
    }

    /// Cycles the active layer by `delta` (`+1` next, `-1` prev) modulo `layer_count`.
    pub fn cycle_image_layer(&mut self, delta: isize) -> Result<usize, String> {
        let Some(doc) = self.image_doc.as_mut() else {
            return Err("multi-layer ImageDocument is not active".into());
        };
        let count = doc.layer_count().max(1);
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let cur = self.image_active_layer.min(count - 1) as isize;
        let next = (cur + delta).rem_euclid(count as isize) as usize;
        self.image_active_layer = next;
        Ok(next)
    }

    /// Adds a new layer to `image_doc` (initializing a default 256×256 document if inactive) and
    /// selects the newly created layer as active.
    pub fn add_image_layer(
        &mut self,
        name: Option<String>,
        blend_mode: raster::layer::BlendMode,
        opacity: f32,
    ) -> Result<usize, String> {
        if self.image_doc.is_none() {
            let _ = self.ensure_image_doc(DEFAULT_IMAGE_DOC_DIM, DEFAULT_IMAGE_DOC_DIM)?;
        }
        let doc = self.image_doc.as_mut().expect("initialized");
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let label = name.unwrap_or_else(|| format!("Layer {}", doc.layer_count()));
        let idx = doc
            .add_layer(label, blend_mode, opacity)
            .map_err(|e| e.to_string())?;
        self.image_active_layer = idx;
        Ok(idx)
    }

    /// Toggles visibility of the active layer on `image_doc` and returns its new visibility state.
    pub fn toggle_active_image_layer_visibility(&mut self) -> Result<bool, String> {
        let idx = self.active_image_layer_index();
        let Some(doc) = self.image_doc.as_mut() else {
            return Err("multi-layer ImageDocument is not active".into());
        };
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let next_visible = !doc
            .layer(idx)
            .ok_or_else(|| format!("missing layer {idx}"))?
            .visible;
        doc.set_layer_visible(idx, next_visible)
            .map_err(|e| e.to_string())?;
        Ok(next_visible)
    }

    /// Sets the live PBR/layer preview channel for Image Studio.
    pub fn set_image_preview_channel(&mut self, channel: crate::studio_shell::ImagePreviewChannel) {
        self.image_preview_channel = channel;
    }

    /// Cycles the live PBR/layer preview channel (`Composite -> ActiveLayer -> Orm -> Normal`).
    pub fn cycle_image_preview_channel(&mut self) -> crate::studio_shell::ImagePreviewChannel {
        self.image_preview_channel = self.image_preview_channel.next();
        self.image_preview_channel
    }

    /// Incrementally updates `image_preview_cache` from `image_doc`'s dirty tiles.
    ///
    /// Returns `Ok(false)` on idle frames when nothing changed (zero recompositing).
    pub fn sync_image_doc_preview(&mut self) -> Result<bool, String> {
        let Some(doc) = self.image_doc.as_mut() else {
            return Ok(false);
        };
        let active_layer = self
            .image_active_layer
            .min(doc.layer_count().saturating_sub(1));
        self.image_active_layer = active_layer;
        self.image_preview_cache
            .sync(doc, self.image_preview_channel, active_layer)
            .map_err(|e| e.to_string())
    }

    /// Syncs the active multi-layer `image_doc` composite into the 64×64 Habit `paint` canvas
    /// without leaving multi-layer mode.
    pub fn sync_image_doc_to_habit_canvas(&mut self) -> Result<(), String> {
        let _ = self.sync_image_doc_to_habit_canvas_returning_changed()?;
        Ok(())
    }

    pub(crate) fn sync_image_doc_to_habit_canvas_returning_changed(
        &mut self,
    ) -> Result<bool, String> {
        let Some(doc) = self.image_doc.as_mut() else {
            return Err("multi-layer ImageDocument is not active".into());
        };
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        doc.sync_to_habit_canvas_returning_changed(&mut self.paint)
            .map_err(|e| e.to_string())
    }
}

fn extract_rust_symbol(trimmed: &str) -> Option<String> {
    const PREFIXES: [&str; 16] = [
        "pub async fn ",
        "pub const fn ",
        "pub unsafe fn ",
        "pub fn ",
        "async fn ",
        "const fn ",
        "unsafe fn ",
        "fn ",
        "pub struct ",
        "struct ",
        "pub enum ",
        "enum ",
        "pub trait ",
        "trait ",
        "impl ",
        "impl<",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let tail = if prefix == "impl<" {
                rest.find('>').map_or(rest, |idx| &rest[idx + 1..]).trim_start()
            } else {
                rest.trim_start()
            };
            let ident: String = tail
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if !ident.is_empty() {
                return Some(ident);
            }
            return Some(prefix.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::DevWorkspaceState;
    use std::fs;
    use std::path::Path;

    #[test]
    fn broadsword_harness_path_uses_platform_exe_suffix() {
        let root = Path::new("/repo-root");
        let resolved = DevWorkspaceState::broadsword_harness_path(root);
        let expected_name = format!("broadsword{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(
            resolved,
            root.join("build").join("bin").join(&expected_name)
        );
        if cfg!(target_os = "linux") {
            assert_eq!(
                resolved.file_name().and_then(|n| n.to_str()),
                Some("broadsword")
            );
        } else if cfg!(windows) {
            assert_eq!(
                resolved.file_name().and_then(|n| n.to_str()),
                Some("broadsword.exe")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn dev_workspace_runs_linux_broadsword_harness_binary_without_exe_suffix() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "dev-harness-path",
        );
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/demo\"]\n",
        )
        .unwrap();
        let crate_dir = dir.join("crates").join("demo");
        fs::create_dir_all(&crate_dir).unwrap();
        fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"demo-pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();

        let harness = DevWorkspaceState::broadsword_harness_path(&dir);
        assert_eq!(
            harness,
            dir.join("build").join("bin").join("broadsword"),
            "Linux harness path must resolve build/bin/broadsword"
        );
        fs::create_dir_all(harness.parent().unwrap()).unwrap();
        fs::write(&harness, "#!/bin/sh\necho \"HARNESS_OK:$*\"\n").unwrap();
        fs::set_permissions(&harness, fs::Permissions::from_mode(0o755)).unwrap();

        let mut dev = DevWorkspaceState {
            crates: vec!["crates/demo".to_string()],
            selected_crate_idx: 0,
            ..Default::default()
        };

        let code = dev
            .run_check_selected(&dir)
            .expect("run_check_selected should launch build/bin/broadsword");
        assert_eq!(code, 0);
        assert!(
            dev.last_command.starts_with(&harness.display().to_string()),
            "expected harness invocation, got: {}",
            dev.last_command
        );
        assert!(
            !dev.last_command.contains("broadsword.exe"),
            "Linux harness command must not reference broadsword.exe: {}",
            dev.last_command
        );
        assert!(
            dev.last_output_lines
                .iter()
                .any(|line| line == "HARNESS_OK:run forge -- cargo check --offline -p demo-pkg"),
            "unexpected harness output: {:?}",
            dev.last_output_lines
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
