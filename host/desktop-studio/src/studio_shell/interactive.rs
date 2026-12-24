//! Interactive state engines for CAD, Geo, Image/Texture Paint, Dev Self-Host, and Audio/DAW Studios.

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, AssetRevision, SubscriberId};
use live_link::{
    LevelBiome, LiveDocument, MaterialSpec, PlayableLevel, export_dem_contour_svg,
    export_parametric_gcode, export_parametric_step_ap214, export_pcb_excellon_drl,
    export_pcb_gerber_rs274x, generate_synthetic_dem_ascii, step_brep_summary,
};
use mediaio::{encode_pcm16_stereo_wav_bytes, encode_pcm16_wav_bytes};

#[path = "interactive/dev.rs"]
mod dev;
#[path = "interactive/media.rs"]
mod media;
#[path = "interactive/paint.rs"]
mod paint;

pub(crate) use dev::{read_cargo_package_name, replace_dev_file};
pub(crate) use paint::validate_hero_layout;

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
    source: Option<AssetId>,
    error: Option<String>,
    pending_upload: bool,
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
    // The subscription belongs to the database. A project with no material
    // keeps draining it without binding the next canvas to the previous source.
    preview_observer: Option<SubscriberId>,
    preview: Option<DccPreview>,
    layer: Option<PaintLayer>,
    dcc_mesh_descriptor: Option<Vec<u8>>,
    pending_commit: bool,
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
    /// The editable source while the 64×64 Habit canvas is in view.
    /// Only one of this and `image_doc` is populated at a time.
    pub inactive_image_doc: Option<crate::studio_shell::ImageDocument>,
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
        if self.image_doc.is_none()
            && self
                .inactive_image_doc
                .as_ref()
                .is_some_and(|d| d.width() == width && d.height() == height)
        {
            self.image_doc = self.inactive_image_doc.take();
            self.image_preview_cache.invalidate();
        }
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
            self.inactive_image_doc = None;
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

    /// The authored layer source, including a retained stack behind the Habit canvas.
    /// Use this for document operations that do not depend on the visible editor.
    #[must_use]
    pub fn editable_image_doc(&self) -> Option<&crate::studio_shell::ImageDocument> {
        self.image_doc.as_ref().or(self.inactive_image_doc.as_ref())
    }

    pub(crate) fn editable_image_layer_index(&self) -> usize {
        self.editable_image_doc().map_or(0, |doc| {
            self.image_active_layer
                .min(doc.layer_count().saturating_sub(1))
        })
    }

    /// A view switch resumes the original dimensions, including a picture
    /// smaller than the default canvas or one with a non-square aspect ratio.
    pub(crate) fn resume_image_doc(&mut self) -> Result<(u32, u32), String> {
        let (width, height) = self
            .editable_image_doc()
            .map_or((DEFAULT_IMAGE_DOC_DIM, DEFAULT_IMAGE_DOC_DIM), |d| {
                (d.width(), d.height())
            });
        self.ensure_image_doc(width, height)?;
        Ok((width, height))
    }

    pub(crate) fn image_doc_has_pending_sync(&self) -> bool {
        self.image_doc
            .as_ref()
            .is_some_and(crate::studio_shell::ImageDocument::needs_habit_sync)
    }

    /// Prepare the brush sync without giving up the source document. An
    /// import alone never implicitly flattens the artwork into the hero.
    pub(crate) fn prepare_image_doc_exit(&mut self) -> Result<Option<TexturePaintCanvas>, String> {
        let Some(doc) = self.image_doc.as_mut() else {
            return Ok(None);
        };
        if doc.has_active_stroke() {
            doc.finish_interactive_stroke().map_err(|e| e.to_string())?;
        }
        if !doc.needs_habit_sync() {
            return Ok(None);
        }
        let mut paint = self.paint.clone();
        let changed = doc
            .sync_to_habit_canvas_returning_changed(&mut paint)
            .map_err(|e| e.to_string())?;
        Ok(changed.then_some(paint))
    }

    pub(crate) fn hide_image_doc(&mut self, close_single_layer: bool) {
        if let Some(mut doc) = self.image_doc.take() {
            if close_single_layer && doc.layer_count() == 1 && !doc.has_layer_history() {
                self.inactive_image_doc = None;
                self.image_active_layer = 0;
            } else {
                doc.mark_habit_synced();
                self.inactive_image_doc = Some(doc);
            }
            self.image_preview_cache.invalidate();
        }
    }

    /// Ends layer editing after syncing any completed brush work. Unlike
    /// a view toggle, an explicit disable closes even a filled single layer
    /// when it has no edit history.
    pub fn disable_image_doc(&mut self) -> Result<(), String> {
        if let Some(paint) = self.prepare_image_doc_exit()? {
            self.paint = paint;
        }
        self.hide_image_doc(true);
        Ok(())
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

    /// Adds a new layer to `image_doc` (resuming or creating a document if inactive) and
    /// selects the newly created layer as active.
    pub fn add_image_layer(
        &mut self,
        name: Option<String>,
        blend_mode: raster::layer::BlendMode,
        opacity: f32,
    ) -> Result<usize, String> {
        if self.image_doc.is_none() {
            self.resume_image_doc()?;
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
            doc.finish_interactive_stroke().map_err(|e| e.to_string())?;
        }
        let changed = doc
            .sync_to_habit_canvas_returning_changed(&mut self.paint)
            .map_err(|e| e.to_string())?;
        doc.mark_habit_synced();
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::DevWorkspaceState;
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
        use std::fs;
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
