//! Sculpting & Character-Assets <-> Path-Tracer / Raster / AssetDb Bridge (`IW8-F`).
//!
//! Builds a deterministic character asset via `character_assets`, sculpts and smooths
//! its hero mesh via `sculpt_model`, renders a multi-angle turntable via `path_tracer`,
//! composites the turntable contact sheet and evaluates luminance stats via `raster`,
//! emits deterministic turntable metadata JSON + a SHA-256 manifest, writes every
//! artifact atomically (staging directory + rename, refusing symlinks), and publishes
//! them into `AssetDb` with dependency edges and full rollback on error.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use character_assets::mesh_ops::character_sculpt_config;
use character_assets::{CharacterGenConfig, generate_character_bundle};
use foundation::json::{JsonValue, to_json_pretty};
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::denoise::denoise_atrous;
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3, Vec3Ext};
use path_tracer::scene::{Camera, DirectionalLight, Scene as PtScene};
use path_tracer::studio::{ToneMapOp, apply_tonemap};
use raster::adjust::Adjustment;
use raster::histogram::Histogram;
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};
use sculpt_model::brush::{SculptDab, apply_dab};
use sculpt_model::mesh::SculptMesh;
use sculpt_model::taubin_smooth::{self, SmoothParams};
use sculpt_model::tri_quality::{self, QualityReport};

/// Canonical manifest schema identifier emitted by this bridge.
pub const SCULPT_PT_SCHEMA: &str = "forge.sculpt_path_tracer_bridge.v1";
/// Turntable metadata schema identifier emitted by this bridge.
pub const TURNTABLE_METADATA_SCHEMA: &str = "forge.sculpt_path_tracer_turntable.v1";
/// URI prefix of every asset published by this bridge.
pub const URI_PREFIX: &str = "render://sculpt_path_tracer";
/// Maximum length of the bridge name in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Maximum character subdivision level.
pub const MAX_SUBDIV_LEVELS: usize = 2;
/// Maximum hair strand count passed to `character_assets`.
pub const MAX_HAIR_STRANDS: usize = 24_000;
/// Maximum number of explicit sculpt dabs applied to the character mesh.
pub const MAX_SCULPT_DABS: usize = 64;
/// Maximum absolute coordinate allowed for sculpt dabs and mesh vertices.
pub const COORD_ABS_MAX: f64 = 100.0;
/// Minimum sculpt dab radius.
pub const MIN_DAB_RADIUS: f64 = 1e-3;
/// Maximum sculpt dab radius.
pub const MAX_DAB_RADIUS: f64 = 5.0;
/// Maximum absolute sculpt dab strength.
pub const MAX_DAB_STRENGTH: f64 = 0.5;
/// Maximum Taubin smoothing iterations.
pub const MAX_SMOOTH_ITERATIONS: u32 = 64;
/// Minimum triangle budget.
pub const MIN_TRIANGLE_BUDGET: usize = 64;
/// Maximum triangle budget.
pub const MAX_TRIANGLE_BUDGET: usize = 100_000;
/// Minimum number of turntable angles.
pub const MIN_TURNTABLE_ANGLES: usize = 1;
/// Maximum number of turntable angles.
pub const MAX_TURNTABLE_ANGLES: usize = 16;
/// Minimum rendered frame width/height in pixels.
pub const MIN_FRAME_DIM: u32 = 32;
/// Maximum rendered frame width/height in pixels.
pub const MAX_FRAME_DIM: u32 = 1_024;
/// Maximum contact-sheet gutter in pixels.
pub const MAX_GUTTER_PX: u32 = 64;
/// Maximum contact-sheet width or height in pixels.
pub const MAX_SHEET_DIM: u32 = 4_096;
/// Maximum samples per pixel.
pub const MAX_SPP: u32 = 64;
/// Maximum ray bounces.
pub const MAX_BOUNCES: u32 = 8;
/// Maximum exposure multiplier.
pub const MAX_EXPOSURE: f64 = 16.0;
/// Maximum brightness adjustment.
pub const MAX_BRIGHTNESS: f64 = 1.0;
/// Maximum contrast adjustment.
pub const MAX_CONTRAST: f64 = 4.0;
/// Minimum camera FOV in degrees.
pub const MIN_FOV_DEG: f64 = 15.0;
/// Maximum camera FOV in degrees.
pub const MAX_FOV_DEG: f64 = 90.0;
/// Minimum camera elevation in degrees.
pub const MIN_ELEVATION_DEG: f64 = -60.0;
/// Maximum camera elevation in degrees.
pub const MAX_ELEVATION_DEG: f64 = 75.0;
/// Minimum camera orbit distance multiplier relative to bounding-sphere radius.
pub const MIN_DISTANCE_SCALE: f64 = 1.2;
/// Maximum camera orbit distance multiplier relative to bounding-sphere radius.
pub const MAX_DISTANCE_SCALE: f64 = 10.0;
/// Minimum degenerate triangle area threshold passed to `sculpt_model::tri_quality`.
const DEGENERATE_AREA_EPS: f64 = 1e-18;

/// Windows reserved device basenames rejected in names for cross-platform safety.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

// ------------------------------------------------------------------ errors

/// Errors returned by [`run_sculpt_path_tracer_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub enum SculptPathTracerError {
    /// The bridge name is empty, too long, reserved, or not path-safe.
    InvalidName(String),
    /// A spec field is out of range, non-finite, or inconsistent.
    InvalidSpec(String),
    /// The output directory path is unsafe.
    InvalidOutputDir(String),
    /// Character generation or validation failed.
    Character(String),
    /// Sculpt mesh construction, dabbing, smoothing, or quality check failed.
    Sculpt(String),
    /// Path-tracer scene build or rendering failed.
    Render(String),
    /// Raster compositing, adjustment, histogram, or PNG encoding failed.
    Raster(String),
    /// A filesystem operation failed or was refused (e.g. symlink).
    Io {
        /// Path involved.
        path: String,
        /// Failure description.
        message: String,
    },
    /// Publishing into `AssetDb` failed.
    AssetDb(String),
}

impl fmt::Display for SculptPathTracerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(m) => write!(f, "invalid bridge name: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid sculpt path-tracer spec: {m}"),
            Self::InvalidOutputDir(m) => write!(f, "invalid output directory: {m}"),
            Self::Character(m) => write!(f, "character generation failure: {m}"),
            Self::Sculpt(m) => write!(f, "sculpt failure: {m}"),
            Self::Render(m) => write!(f, "path-tracer failure: {m}"),
            Self::Raster(m) => write!(f, "raster composite failure: {m}"),
            Self::Io { path, message } => write!(f, "I/O failure at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failure: {m}"),
        }
    }
}

impl std::error::Error for SculptPathTracerError {}

type BridgeResult<T> = Result<T, SculptPathTracerError>;

fn invalid(msg: impl Into<String>) -> SculptPathTracerError {
    SculptPathTracerError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// Deterministic brush dab specification applied to the character hero mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SculptDabSpec {
    /// Center position in character world space.
    pub position: [f64; 3],
    /// Brush falloff radius.
    pub radius: f64,
    /// Displacement strength along vertex normals.
    pub strength: f64,
    /// Pen pressure in `[0, 1]`.
    pub pressure: f64,
}

/// Taubin smoothing parameters applied after sculpting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothSpec {
    /// Number of lambda|mu pass pairs (`0..=MAX_SMOOTH_ITERATIONS`).
    pub iterations: u32,
    /// Shrink factor in `(0, 1)`.
    pub lambda: f64,
    /// Inflate factor in `[-1, 0)` with `|mu| > lambda`.
    pub mu: f64,
    /// Keep boundary vertices fixed during smoothing.
    pub pin_boundary: bool,
}

/// PBR material parameters for the sculpted character mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceMaterialSpec {
    /// Linear base color RGB in `[0, 1]`.
    pub base_color: [f64; 3],
    /// Metallic factor in `[0, 1]`.
    pub metallic: f64,
    /// Roughness factor in `[0, 1]`.
    pub roughness: f64,
    /// Dielectric specular weight in `[0, 1]`.
    pub specular_weight: f64,
}

/// Tone-mapping operator selection for beauty & turntable contact sheet output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeToneMap {
    Linear,
    KhronosPbrNeutral,
    AcesFitted,
    AgxPunchy,
}

impl BridgeToneMap {
    /// Stable identifier recorded in metadata and manifest JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::KhronosPbrNeutral => "khronos_pbr_neutral",
            Self::AcesFitted => "aces_fitted",
            Self::AgxPunchy => "agx_punchy",
        }
    }

    fn into_pt(self) -> ToneMapOp {
        match self {
            Self::Linear => ToneMapOp::Linear,
            Self::KhronosPbrNeutral => ToneMapOp::KhronosPbrNeutral,
            Self::AcesFitted => ToneMapOp::AcesFitted,
            Self::AgxPunchy => ToneMapOp::AgxPunchy,
        }
    }
}

/// Full input specification for [`run_sculpt_path_tracer_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct SculptPathTracerSpec {
    /// Path-safe bridge run name; artifacts go to `out_dir/<name>/`.
    pub name: String,
    /// Character cage subdivision level (`0..=MAX_SUBDIV_LEVELS`).
    pub character_subdiv_levels: usize,
    /// Hair strand count passed to `character_assets` (`0..=MAX_HAIR_STRANDS`).
    pub hair_strands: usize,
    /// Name of the character submesh extracted for sculpting (e.g. `"body_skin"`).
    pub target_submesh: String,
    /// Ordered deterministic sculpt dabs applied to the extracted mesh.
    pub sculpt_dabs: Vec<SculptDabSpec>,
    /// Taubin smoothing parameters applied after sculpt dabs.
    pub smoothing: SmoothSpec,
    /// Hard triangle budget on the sculpted hero mesh.
    pub max_triangles: usize,
    /// PBR material applied to the sculpted hero mesh.
    pub material: SurfaceMaterialSpec,
    /// Number of evenly spaced turntable orbit angles around 360 degrees.
    pub turntable_angles: usize,
    /// Number of columns in the contact sheet (`1..=turntable_angles`).
    pub turntable_columns: usize,
    /// Starting azimuth yaw angle in degrees (`-360..=360`).
    pub start_yaw_deg: f64,
    /// Camera elevation angle above the target plane in degrees.
    pub camera_elevation_deg: f64,
    /// Vertical field of view in degrees.
    pub camera_fov_deg: f64,
    /// Orbit distance as a multiplier on the mesh bounding-sphere radius.
    pub camera_distance_scale: f64,
    /// Per-angle frame width in pixels.
    pub frame_width: u32,
    /// Per-angle frame height in pixels.
    pub frame_height: u32,
    /// Gutter width in pixels between contact-sheet panels.
    pub gutter_px: u32,
    /// Path-tracer samples per pixel per angle.
    pub samples_per_pixel: u32,
    /// Maximum ray bounce depth.
    pub max_bounces: u32,
    /// Enable indirect bounces in the path tracer.
    pub allow_indirect: bool,
    /// Apply the joint edge-aware à-trous denoiser before tonemapping.
    pub denoise: bool,
    /// Deterministic RNG seed.
    pub seed: u64,
    /// Exposure multiplier applied before tonemapping.
    pub exposure: f64,
    /// Display tonemapping operator.
    pub tonemap: BridgeToneMap,
    /// Raster post-grade brightness offset in `[-1, 1]`.
    pub brightness: f32,
    /// Raster post-grade contrast multiplier in `[0, MAX_CONTRAST]`.
    pub contrast: f32,
    /// Background sRGB byte color of the contact sheet canvas.
    pub background_rgb: [u8; 3],
}

impl SculptPathTracerSpec {
    /// Fast, deterministic default spec: `body_skin` at subdiv 0, 2 sculpt dabs,
    /// 4-angle 64x64 turntable contact sheet in a 2x2 grid.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            character_subdiv_levels: 0,
            hair_strands: 120,
            target_submesh: "body_skin".to_owned(),
            sculpt_dabs: vec![
                SculptDabSpec {
                    position: [0.0, 1.18, 0.08],
                    radius: 0.16,
                    strength: 0.012,
                    pressure: 0.85,
                },
                SculptDabSpec {
                    position: [0.0, 0.96, -0.09],
                    radius: 0.18,
                    strength: 0.010,
                    pressure: 0.75,
                },
            ],
            smoothing: SmoothSpec {
                iterations: 2,
                lambda: 0.5,
                mu: -0.53,
                pin_boundary: true,
            },
            max_triangles: 50_000,
            material: SurfaceMaterialSpec {
                base_color: [0.80, 0.68, 0.60],
                metallic: 0.0,
                roughness: 0.42,
                specular_weight: 0.5,
            },
            turntable_angles: 4,
            turntable_columns: 2,
            start_yaw_deg: 0.0,
            camera_elevation_deg: 10.0,
            camera_fov_deg: 38.0,
            camera_distance_scale: 2.8,
            frame_width: 64,
            frame_height: 64,
            gutter_px: 4,
            samples_per_pixel: 2,
            max_bounces: 2,
            allow_indirect: false,
            denoise: true,
            seed: 0x1B8F_2026_0001_u64,
            exposure: 1.0,
            tonemap: BridgeToneMap::KhronosPbrNeutral,
            brightness: 0.0,
            contrast: 1.0,
            background_rgb: [24, 26, 32],
        }
    }

    /// Computes `(cols, rows, sheet_width, sheet_height)` with checked arithmetic.
    pub fn sheet_layout(&self) -> BridgeResult<(usize, usize, u32, u32)> {
        if self.turntable_angles == 0 || self.turntable_columns == 0 {
            return Err(invalid("turntable_angles and turntable_columns must be > 0"));
        }
        let cols = self.turntable_columns;
        let rows = self.turntable_angles.div_ceil(cols);
        let cols_u32 = u32::try_from(cols).map_err(|_| invalid("turntable_columns overflows u32"))?;
        let rows_u32 = u32::try_from(rows).map_err(|_| invalid("turntable_rows overflows u32"))?;
        let sheet_w = cols_u32
            .checked_mul(self.frame_width)
            .and_then(|v| {
                cols_u32
                    .checked_add(1)
                    .and_then(|g| g.checked_mul(self.gutter_px))
                    .and_then(|g| v.checked_add(g))
            })
            .ok_or_else(|| invalid("contact sheet width overflows u32"))?;
        let sheet_h = rows_u32
            .checked_mul(self.frame_height)
            .and_then(|v| {
                rows_u32
                    .checked_add(1)
                    .and_then(|g| g.checked_mul(self.gutter_px))
                    .and_then(|g| v.checked_add(g))
            })
            .ok_or_else(|| invalid("contact sheet height overflows u32"))?;
        if sheet_w == 0 || sheet_h == 0 || sheet_w > MAX_SHEET_DIM || sheet_h > MAX_SHEET_DIM {
            return Err(invalid(format!(
                "contact sheet dimensions {sheet_w}x{sheet_h} outside 1..={MAX_SHEET_DIM}"
            )));
        }
        Ok((cols, rows, sheet_w, sheet_h))
    }

    /// Fail-closed validation of every field.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        if self.character_subdiv_levels > MAX_SUBDIV_LEVELS {
            return Err(invalid(format!(
                "character_subdiv_levels {} exceeds {MAX_SUBDIV_LEVELS}",
                self.character_subdiv_levels
            )));
        }
        if self.hair_strands > MAX_HAIR_STRANDS {
            return Err(invalid(format!(
                "hair_strands {} exceeds {MAX_HAIR_STRANDS}",
                self.hair_strands
            )));
        }
        if self.target_submesh.is_empty()
            || self.target_submesh.len() > MAX_NAME_LEN
            || !self
                .target_submesh
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(invalid("target_submesh must be a non-empty ASCII identifier"));
        }
        if self.sculpt_dabs.len() > MAX_SCULPT_DABS {
            return Err(invalid(format!(
                "sculpt_dabs length {} exceeds {MAX_SCULPT_DABS}",
                self.sculpt_dabs.len()
            )));
        }
        for (i, d) in self.sculpt_dabs.iter().enumerate() {
            for (axis, &c) in d.position.iter().enumerate() {
                if !c.is_finite() || c.abs() > COORD_ABS_MAX {
                    return Err(invalid(format!(
                        "dab[{i}].position[{axis}]={c} is non-finite or exceeds {COORD_ABS_MAX}"
                    )));
                }
            }
            if !d.radius.is_finite() || !(MIN_DAB_RADIUS..=MAX_DAB_RADIUS).contains(&d.radius) {
                return Err(invalid(format!(
                    "dab[{i}].radius={} outside {MIN_DAB_RADIUS}..={MAX_DAB_RADIUS}",
                    d.radius
                )));
            }
            if !d.strength.is_finite() || d.strength.abs() > MAX_DAB_STRENGTH {
                return Err(invalid(format!(
                    "dab[{i}].strength={} outside -{MAX_DAB_STRENGTH}..={MAX_DAB_STRENGTH}",
                    d.strength
                )));
            }
            if !d.pressure.is_finite() || !(0.0..=1.0).contains(&d.pressure) {
                return Err(invalid(format!(
                    "dab[{i}].pressure={} outside 0..=1",
                    d.pressure
                )));
            }
        }
        let sm = self.smoothing;
        if sm.iterations > MAX_SMOOTH_ITERATIONS {
            return Err(invalid(format!(
                "smoothing.iterations {} exceeds {MAX_SMOOTH_ITERATIONS}",
                sm.iterations
            )));
        }
        if !sm.lambda.is_finite() || sm.lambda <= 0.0 || sm.lambda >= 1.0 {
            return Err(invalid(format!(
                "smoothing.lambda {} outside (0, 1)",
                sm.lambda
            )));
        }
        if !sm.mu.is_finite() || sm.mu < -1.0 || sm.mu >= 0.0 || sm.mu.abs() <= sm.lambda {
            return Err(invalid(format!(
                "smoothing.mu {} must be in [-1, 0) with |mu| > lambda",
                sm.mu
            )));
        }
        if !(MIN_TRIANGLE_BUDGET..=MAX_TRIANGLE_BUDGET).contains(&self.max_triangles) {
            return Err(invalid(format!(
                "max_triangles {} outside {MIN_TRIANGLE_BUDGET}..={MAX_TRIANGLE_BUDGET}",
                self.max_triangles
            )));
        }
        let m = self.material;
        for (i, &c) in m.base_color.iter().enumerate() {
            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                return Err(invalid(format!(
                    "material.base_color[{i}]={c} outside [0, 1]"
                )));
            }
        }
        for (what, v) in [
            ("material.metallic", m.metallic),
            ("material.roughness", m.roughness),
            ("material.specular_weight", m.specular_weight),
        ] {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err(invalid(format!("{what} {v} outside [0, 1]")));
            }
        }
        if !(MIN_TURNTABLE_ANGLES..=MAX_TURNTABLE_ANGLES).contains(&self.turntable_angles) {
            return Err(invalid(format!(
                "turntable_angles {} outside {MIN_TURNTABLE_ANGLES}..={MAX_TURNTABLE_ANGLES}",
                self.turntable_angles
            )));
        }
        if self.turntable_columns == 0 || self.turntable_columns > self.turntable_angles {
            return Err(invalid(format!(
                "turntable_columns {} outside 1..={}",
                self.turntable_columns, self.turntable_angles
            )));
        }
        if !self.start_yaw_deg.is_finite() || !(-360.0..=360.0).contains(&self.start_yaw_deg) {
            return Err(invalid(format!(
                "start_yaw_deg {} outside -360..=360",
                self.start_yaw_deg
            )));
        }
        if !self.camera_elevation_deg.is_finite()
            || !(MIN_ELEVATION_DEG..=MAX_ELEVATION_DEG).contains(&self.camera_elevation_deg)
        {
            return Err(invalid(format!(
                "camera_elevation_deg {} outside {MIN_ELEVATION_DEG}..={MAX_ELEVATION_DEG}",
                self.camera_elevation_deg
            )));
        }
        if !self.camera_fov_deg.is_finite()
            || !(MIN_FOV_DEG..=MAX_FOV_DEG).contains(&self.camera_fov_deg)
        {
            return Err(invalid(format!(
                "camera_fov_deg {} outside {MIN_FOV_DEG}..={MAX_FOV_DEG}",
                self.camera_fov_deg
            )));
        }
        if !self.camera_distance_scale.is_finite()
            || !(MIN_DISTANCE_SCALE..=MAX_DISTANCE_SCALE).contains(&self.camera_distance_scale)
        {
            return Err(invalid(format!(
                "camera_distance_scale {} outside {MIN_DISTANCE_SCALE}..={MAX_DISTANCE_SCALE}",
                self.camera_distance_scale
            )));
        }
        for (what, v) in [
            ("frame_width", self.frame_width),
            ("frame_height", self.frame_height),
        ] {
            if !(MIN_FRAME_DIM..=MAX_FRAME_DIM).contains(&v) {
                return Err(invalid(format!(
                    "{what} {v} outside {MIN_FRAME_DIM}..={MAX_FRAME_DIM}"
                )));
            }
        }
        if self.gutter_px > MAX_GUTTER_PX {
            return Err(invalid(format!(
                "gutter_px {} exceeds {MAX_GUTTER_PX}",
                self.gutter_px
            )));
        }
        self.sheet_layout()?;
        if self.samples_per_pixel == 0 || self.samples_per_pixel > MAX_SPP {
            return Err(invalid(format!(
                "samples_per_pixel {} outside 1..={MAX_SPP}",
                self.samples_per_pixel
            )));
        }
        if self.max_bounces == 0 || self.max_bounces > MAX_BOUNCES {
            return Err(invalid(format!(
                "max_bounces {} outside 1..={MAX_BOUNCES}",
                self.max_bounces
            )));
        }
        if !self.exposure.is_finite() || self.exposure <= 0.0 || self.exposure > MAX_EXPOSURE {
            return Err(invalid(format!(
                "exposure {} outside (0, {MAX_EXPOSURE}]",
                self.exposure
            )));
        }
        if !self.brightness.is_finite()
            || self.brightness < -(MAX_BRIGHTNESS as f32)
            || self.brightness > MAX_BRIGHTNESS as f32
        {
            return Err(invalid(format!(
                "brightness {} outside -{MAX_BRIGHTNESS}..={MAX_BRIGHTNESS}",
                self.brightness
            )));
        }
        if !self.contrast.is_finite()
            || self.contrast < 0.0
            || self.contrast > MAX_CONTRAST as f32
        {
            return Err(invalid(format!(
                "contrast {} outside 0..={MAX_CONTRAST}",
                self.contrast
            )));
        }
        Ok(())
    }
}

/// Validates a path-safe ASCII bridge name.
pub fn validate_bridge_name(name: &str) -> BridgeResult<()> {
    let bad = |m: &str| SculptPathTracerError::InvalidName(m.to_owned());
    if name.is_empty() {
        return Err(bad("name must not be empty"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(bad("name exceeds maximum length"));
    }
    if name.starts_with('.') || name.ends_with('.') || name.starts_with('-') || name.ends_with('-')
    {
        return Err(bad("name must not start or end with '.' or '-'"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(bad("name must contain only ASCII letters, digits, '_' or '-'"));
    }
    let upper = name.to_ascii_uppercase();
    if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
        return Err(bad("name is a reserved Windows device name"));
    }
    Ok(())
}

/// Returns the `AssetDb` URI prefix for `name`.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

// ------------------------------------------------------------------ report

/// Per-frame Rec.709 luminance histogram summary computed via `raster::histogram::Histogram`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaStats {
    pub mean: f64,
    pub min: u8,
    pub max: u8,
    pub p50: u8,
    pub p95: u8,
}

/// Per-angle turntable camera and image summary.
#[derive(Debug, Clone, PartialEq)]
pub struct TurntableFrameReport {
    pub angle_index: usize,
    pub yaw_deg: f64,
    pub eye: [f64; 3],
    pub look_at: [f64; 3],
    pub width: u32,
    pub height: u32,
    pub sheet_x: u32,
    pub sheet_y: u32,
    pub luma: LumaStats,
}

/// Character and sculpted hero mesh summary.
#[derive(Debug, Clone, PartialEq)]
pub struct SculptCharacterStats {
    pub character_name: String,
    pub bone_count: usize,
    pub submesh_count: usize,
    pub hair_strand_count: usize,
    pub target_submesh: String,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub boundary_edges: usize,
    pub dabs_applied: usize,
    pub vertices_touched: usize,
    pub smoothing_max_shift: f64,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub min_radius_ratio: f64,
    pub mean_radius_ratio: f64,
    pub degenerate_triangles: usize,
}

/// One published artifact recorded in the report and manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SculptPathTracerArtifact {
    pub role: String,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Full report returned by [`run_sculpt_path_tracer_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct SculptPathTracerReport {
    pub schema: String,
    pub name: String,
    pub out_dir: PathBuf,
    pub sheet_width: u32,
    pub sheet_height: u32,
    pub columns: usize,
    pub rows: usize,
    pub character: SculptCharacterStats,
    pub frames: Vec<TurntableFrameReport>,
    pub sheet_luma: LumaStats,
    pub beauty_luma: LumaStats,
    pub artifacts: Vec<SculptPathTracerArtifact>,
}

// --------------------------------------------------- character + sculpting

fn build_and_sculpt_character(
    spec: &SculptPathTracerSpec,
) -> BridgeResult<(SculptMesh, SculptCharacterStats)> {
    let cfg = CharacterGenConfig {
        subdiv_levels: spec.character_subdiv_levels,
        hair_strands: spec.hair_strands,
    };
    let bundle = generate_character_bundle(&cfg)
        .map_err(|e| SculptPathTracerError::Character(e.to_string()))?;
    let submesh = bundle
        .submeshes
        .iter()
        .find(|s| s.name == spec.target_submesh)
        .ok_or_else(|| {
            SculptPathTracerError::Character(format!(
                "submesh '{}' not found in generated character bundle",
                spec.target_submesh
            ))
        })?;

    if submesh.indices.len() > spec.max_triangles {
        return Err(SculptPathTracerError::Sculpt(format!(
            "submesh '{}' has {} triangles, exceeding max_triangles {}",
            spec.target_submesh,
            submesh.indices.len(),
            spec.max_triangles
        )));
    }

    let positions: Vec<[f64; 3]> = submesh
        .positions
        .iter()
        .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
        .collect();
    let vert_masks = vec![1.0_f64; positions.len()];
    let triangles: Vec<[usize; 3]> = submesh
        .indices
        .iter()
        .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
        .collect();

    let mut sculpt_cfg = character_sculpt_config();
    sculpt_cfg.coord_abs_max = COORD_ABS_MAX;
    sculpt_cfg.max_triangles = spec.max_triangles;
    sculpt_cfg.max_faces = spec.max_triangles;
    sculpt_cfg.radius_min = MIN_DAB_RADIUS;
    sculpt_cfg.radius_max = MAX_DAB_RADIUS;
    sculpt_cfg.strength_max = MAX_DAB_STRENGTH;

    let mut mesh = SculptMesh::from_parts(positions, vert_masks, triangles, &sculpt_cfg)
        .map_err(|e| SculptPathTracerError::Sculpt(e.to_string()))?;

    let mut vertices_touched = 0_usize;
    for (idx, dab_spec) in spec.sculpt_dabs.iter().enumerate() {
        let dab = SculptDab {
            x: dab_spec.position[0],
            y: dab_spec.position[1],
            z: dab_spec.position[2],
            radius: dab_spec.radius,
            strength: dab_spec.strength,
            pressure: dab_spec.pressure,
            spacing: 0.25,
            stabilizer: 0.0,
            timestamp_us: (idx as u64 + 1) * 1_000,
        };
        vertices_touched += apply_dab(&mut mesh, &dab, &sculpt_cfg)
            .map_err(|e| SculptPathTracerError::Sculpt(e.to_string()))?;
    }

    let tris_u32: Vec<[u32; 3]> = mesh
        .triangles
        .iter()
        .map(|t| {
            let a = u32::try_from(t[0])
                .map_err(|_| SculptPathTracerError::Sculpt("vertex index overflows u32".into()))?;
            let b = u32::try_from(t[1])
                .map_err(|_| SculptPathTracerError::Sculpt("vertex index overflows u32".into()))?;
            let c = u32::try_from(t[2])
                .map_err(|_| SculptPathTracerError::Sculpt("vertex index overflows u32".into()))?;
            Ok([a, b, c])
        })
        .collect::<BridgeResult<Vec<_>>>()?;

    let pre_smooth = mesh.positions.clone();
    if spec.smoothing.iterations > 0 {
        let params = SmoothParams {
            lambda: spec.smoothing.lambda,
            mu: spec.smoothing.mu,
            iterations: spec.smoothing.iterations,
            pin_boundary: spec.smoothing.pin_boundary,
        };
        taubin_smooth::smooth(&mut mesh.positions, &tris_u32, &params)
            .map_err(|e| SculptPathTracerError::Sculpt(e.to_string()))?;
        mesh.recompute_normals();
    }
    let smoothing_max_shift = pre_smooth
        .iter()
        .zip(&mesh.positions)
        .map(|(a, b)| {
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let dz = b[2] - a[2];
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .fold(0.0_f64, f64::max);

    let boundary_edges = mesh
        .boundary_edge_count()
        .map_err(|e| SculptPathTracerError::Sculpt(e.to_string()))?;
    let report: QualityReport =
        tri_quality::mesh_report(&mesh.positions, &tris_u32, DEGENERATE_AREA_EPS)
            .map_err(|e| SculptPathTracerError::Sculpt(e.to_string()))?;

    let (bbox_min, bbox_max) = compute_bbox(&mesh.positions)?;
    let stats = SculptCharacterStats {
        character_name: bundle.name,
        bone_count: bundle.skeleton.bones.len(),
        submesh_count: bundle.submeshes.len(),
        hair_strand_count: bundle.hair.strands.len(),
        target_submesh: spec.target_submesh.clone(),
        vertex_count: mesh.positions.len(),
        triangle_count: mesh.triangles.len(),
        boundary_edges,
        dabs_applied: spec.sculpt_dabs.len(),
        vertices_touched,
        smoothing_max_shift,
        bbox_min,
        bbox_max,
        min_radius_ratio: report.min_radius_ratio,
        mean_radius_ratio: report.mean_radius_ratio,
        degenerate_triangles: report.degenerate,
    };

    Ok((mesh, stats))
}

fn compute_bbox(positions: &[[f64; 3]]) -> BridgeResult<([f64; 3], [f64; 3])> {
    if positions.is_empty() {
        return Err(SculptPathTracerError::Sculpt("mesh has zero vertices".into()));
    }
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in positions {
        for k in 0..3 {
            if !p[k].is_finite() {
                return Err(SculptPathTracerError::Sculpt("non-finite vertex position".into()));
            }
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    Ok((lo, hi))
}

// ------------------------------------------------------------ path-tracing

fn build_pt_bvh(
    mesh: &SculptMesh,
    bbox_min: [f64; 3],
    bbox_max: [f64; 3],
    max_triangles: usize,
) -> BridgeResult<Bvh> {
    let mut pt_tris = Vec::with_capacity(mesh.triangles.len() + 2);
    for tri in &mesh.triangles {
        let v0 = to_vec3(mesh.positions[tri[0]]);
        let v1 = to_vec3(mesh.positions[tri[1]]);
        let v2 = to_vec3(mesh.positions[tri[2]]);
        let gn = match (v1 - v0).cross(v2 - v0).normalize_checked() {
            Some(n) => n,
            None => continue,
        };
        let mut n = [gn; 3];
        for (slot, &vi) in n.iter_mut().zip(tri.iter()) {
            if let Some(sn) = to_vec3(mesh.normals[vi]).normalize_checked() {
                *slot = sn;
            }
        }
        let candidate = Triangle {
            v: [v0, v1, v2],
            n,
            material_id: 0,
        };
        if candidate.area() > 1e-18 {
            pt_tris.push(candidate);
        }
    }
    if pt_tris.is_empty() {
        return Err(SculptPathTracerError::Render(
            "sculpted mesh produced zero renderable triangles".into(),
        ));
    }

    // Studio ground plinth quad under the character for clean contact grounding.
    let cx = 0.5 * (bbox_min[0] + bbox_max[0]);
    let cz = 0.5 * (bbox_min[2] + bbox_max[2]);
    let span = (bbox_max[0] - bbox_min[0])
        .max(bbox_max[1] - bbox_min[1])
        .max(bbox_max[2] - bbox_min[2])
        .max(0.5);
    let half = (span * 1.4).min(COORD_ABS_MAX * 0.5);
    let gy = bbox_min[1] - 0.002;
    let p0 = Vec3::new(cx - half, gy, cz - half);
    let p1 = Vec3::new(cx - half, gy, cz + half);
    let p2 = Vec3::new(cx + half, gy, cz + half);
    let p3 = Vec3::new(cx + half, gy, cz - half);
    pt_tris.push(
        Triangle::from_vertices_flat(p0, p1, p2, 1, COORD_ABS_MAX)
            .map_err(|e| SculptPathTracerError::Render(e.to_string()))?,
    );
    pt_tris.push(
        Triangle::from_vertices_flat(p0, p2, p3, 1, COORD_ABS_MAX)
            .map_err(|e| SculptPathTracerError::Render(e.to_string()))?,
    );

    Bvh::build(pt_tris, max_triangles.saturating_add(2), COORD_ABS_MAX)
        .map_err(|e| SculptPathTracerError::Render(e.to_string()))
}

fn to_vec3(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0], p[1], p[2])
}

struct RenderedFrame {
    yaw_deg: f64,
    eye: [f64; 3],
    look_at: [f64; 3],
    linear_rgb: Vec<[f32; 3]>,
}

fn render_turntable_frames(
    spec: &SculptPathTracerSpec,
    mesh: &SculptMesh,
    stats: &SculptCharacterStats,
) -> BridgeResult<Vec<RenderedFrame>> {
    let bvh = build_pt_bvh(mesh, stats.bbox_min, stats.bbox_max, spec.max_triangles)?;

    let hero_mat = PbrMaterial::new(
        to_vec3(spec.material.base_color),
        spec.material.metallic,
        spec.material.roughness,
        spec.material.specular_weight,
        Vec3::ZERO,
    )
    .map_err(|e| SculptPathTracerError::Render(e.to_string()))?;
    let floor_mat = PbrMaterial::new(Vec3::new(0.24, 0.25, 0.28), 0.0, 0.85, 0.25, Vec3::ZERO)
        .map_err(|e| SculptPathTracerError::Render(e.to_string()))?;

    let center = Vec3::new(
        0.5 * (stats.bbox_min[0] + stats.bbox_max[0]),
        0.5 * (stats.bbox_min[1] + stats.bbox_max[1]),
        0.5 * (stats.bbox_min[2] + stats.bbox_max[2]),
    );
    let extents = Vec3::new(
        stats.bbox_max[0] - stats.bbox_min[0],
        stats.bbox_max[1] - stats.bbox_min[1],
        stats.bbox_max[2] - stats.bbox_min[2],
    );
    let radius = (0.5 * extents.length()).max(0.1);
    let dist = radius * spec.camera_distance_scale;
    let elev_rad = spec.camera_elevation_deg.to_radians();
    let horiz = dist * elev_rad.cos();
    let eye_y = center.y + dist * elev_rad.sin();

    // Fixed studio key sun so rotating the camera reveals real shading differences per angle.
    let key_dir = Vec3::new(0.55, 0.72, 0.42)
        .normalize_checked()
        .ok_or_else(|| SculptPathTracerError::Render("degenerate key light direction".into()))?;
    let sun = DirectionalLight {
        to_light: key_dir,
        radiance: Vec3::new(2.8, 2.65, 2.45),
    };
    let env_radiance = Vec3::new(0.18, 0.20, 0.24);
    let tonemap = spec.tonemap.into_pt();

    let mut frames = Vec::with_capacity(spec.turntable_angles);
    let step_deg = 360.0 / (spec.turntable_angles as f64);

    for k in 0..spec.turntable_angles {
        let yaw_deg = spec.start_yaw_deg + (k as f64) * step_deg;
        let yaw_rad = yaw_deg.to_radians();
        let eye = Vec3::new(
            center.x + horiz * yaw_rad.sin(),
            eye_y,
            center.z + horiz * yaw_rad.cos(),
        );
        let scene = PtScene {
            camera: Camera {
                eye,
                look_at: center,
                up: Vec3::new(0.0, 1.0, 0.0),
                fov_y_deg: spec.camera_fov_deg,
            },
            materials: vec![hero_mat, floor_mat],
            bvh: bvh.clone(),
            lights: Vec::new(),
            sun: Some(sun),
            env_radiance,
        };
        let params = RenderParams {
            width: spec.frame_width,
            height: spec.frame_height,
            spp: spec.samples_per_pixel,
            max_depth: spec.max_bounces,
            seed: spec.seed.wrapping_add((k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
            allow_indirect: spec.allow_indirect,
        };
        let output = render_candidate(&scene, params);
        let radiance = if spec.denoise {
            denoise_atrous(&output, 0.35, 0.25, 0.25)
        } else {
            output.radiance
        };
        let mut linear_rgb = Vec::with_capacity(radiance.len());
        for (pi, px) in radiance.iter().enumerate() {
            if !px.is_finite() {
                return Err(SculptPathTracerError::Render(format!(
                    "non-finite radiance at angle {k} pixel {pi}"
                )));
            }
            let toned = apply_tonemap(*px, spec.exposure, tonemap);
            linear_rgb.push([
                toned.x.clamp(0.0, 1.0) as f32,
                toned.y.clamp(0.0, 1.0) as f32,
                toned.z.clamp(0.0, 1.0) as f32,
            ]);
        }
        frames.push(RenderedFrame {
            yaw_deg,
            eye: [eye.x, eye.y, eye.z],
            look_at: [center.x, center.y, center.z],
            linear_rgb,
        });
    }

    Ok(frames)
}

// ------------------------------------------------------ raster compositing

fn srgb_u8_to_linear_f32(v: u8) -> f32 {
    let s = f64::from(v) / 255.0;
    let l = if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    };
    l.clamp(0.0, 1.0) as f32
}

fn linear_f32_to_srgb_u8(v: f32) -> u8 {
    let l = f64::from(v).clamp(0.0, 1.0);
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

struct RasterPlacement<'a> {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    pixels: &'a [[f32; 3]],
}

fn composite_raster_canvas(
    width: u32,
    height: u32,
    bg_linear: [f32; 3],
    placements: &[RasterPlacement<'_>],
    brightness: f32,
    contrast: f32,
) -> BridgeResult<Vec<u8>> {
    let tiles_x = width.div_ceil(TILE_SIZE as u32);
    let tiles_y = height.div_ceil(TILE_SIZE as u32);

    let mut bg_store = TileStore::new();
    let mut fg_store = TileStore::new();
    let adj = (brightness != 0.0 || (contrast - 1.0).abs() > f32::EPSILON)
        .then_some(Adjustment::BrightnessContrast {
            brightness,
            contrast,
        });

    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let ox = tx * TILE_SIZE as u32;
            let oy = ty * TILE_SIZE as u32;
            let mut bg_px = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];
            let mut fg_px = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];
            let mut fg_any = false;

            for y in 0..TILE_SIZE as u32 {
                let py = oy + y;
                if py >= height {
                    continue;
                }
                for x in 0..TILE_SIZE as u32 {
                    let px = ox + x;
                    if px >= width {
                        continue;
                    }
                    let idx = (y as usize) * TILE_SIZE + (x as usize);
                    bg_px[idx] = [bg_linear[0], bg_linear[1], bg_linear[2], 1.0];
                }
            }

            for p in placements {
                let x_start = p.x.max(ox);
                let y_start = p.y.max(oy);
                let x_end = p
                    .x
                    .saturating_add(p.width)
                    .min(ox.saturating_add(TILE_SIZE as u32))
                    .min(width);
                let y_end = p
                    .y
                    .saturating_add(p.height)
                    .min(oy.saturating_add(TILE_SIZE as u32))
                    .min(height);
                if x_start >= x_end || y_start >= y_end {
                    continue;
                }
                fg_any = true;
                for py in y_start..y_end {
                    let sy = (py - p.y) as usize;
                    let dy = (py - oy) as usize;
                    for px in x_start..x_end {
                        let sx = (px - p.x) as usize;
                        let dx = (px - ox) as usize;
                        let rgb = p.pixels[sy * (p.width as usize) + sx];
                        fg_px[dy * TILE_SIZE + dx] = [
                            rgb[0].clamp(0.0, 1.0),
                            rgb[1].clamp(0.0, 1.0),
                            rgb[2].clamp(0.0, 1.0),
                            1.0,
                        ];
                    }
                }
            }

            bg_store.write_tile(
                tx as i32,
                ty as i32,
                Tile::from_pixels(bg_px).map_err(|e| SculptPathTracerError::Raster(e.to_string()))?,
            );
            if fg_any {
                let mut tile = Tile::from_pixels(fg_px)
                    .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
                if let Some(ref adjustment) = adj {
                    tile = adjustment
                        .apply(&tile)
                        .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
                }
                fg_store.write_tile(tx as i32, ty as i32, tile);
            }
        }
    }

    let mut doc =
        Document::new(width, height).map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
    doc.push_layer(
        Layer::new(bg_store, 1.0, BlendMode::Normal, None)
            .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?,
    );
    doc.push_layer(
        Layer::new(fg_store, 1.0, BlendMode::Normal, None)
            .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?,
    );
    let composited =
        composite_document(&doc).map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;

    let mut rgba = vec![0_u8; (width as usize) * (height as usize) * 4];
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let Some(tile) = composited.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let ox = tx * TILE_SIZE as u32;
            let oy = ty * TILE_SIZE as u32;
            let pixels = tile.pixels();
            for y in 0..TILE_SIZE as u32 {
                let py = oy + y;
                if py >= height {
                    continue;
                }
                for x in 0..TILE_SIZE as u32 {
                    let px = ox + x;
                    if px >= width {
                        continue;
                    }
                    let src = pixels[(y as usize) * TILE_SIZE + (x as usize)];
                    let dst = ((py as usize) * (width as usize) + (px as usize)) * 4;
                    rgba[dst] = linear_f32_to_srgb_u8(src[0]);
                    rgba[dst + 1] = linear_f32_to_srgb_u8(src[1]);
                    rgba[dst + 2] = linear_f32_to_srgb_u8(src[2]);
                    rgba[dst + 3] = (src[3] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    Ok(rgba)
}

fn compute_luma_stats(rgba: &[u8]) -> BridgeResult<LumaStats> {
    let hist =
        Histogram::from_rgba8_luma(rgba).map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
    let (min, max) = hist.min_max();
    let p50 = hist
        .percentile(50.0)
        .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
    let p95 = hist
        .percentile(95.0)
        .map_err(|e| SculptPathTracerError::Raster(e.to_string()))?;
    Ok(LumaStats {
        mean: hist.mean(),
        min,
        max,
        p50,
        p95,
    })
}

// ------------------------------------------------------------------ export

fn fmt_f(v: f64, prec: usize) -> String {
    let s = format!("{v:.prec$}");
    if s.starts_with('-') && s[1..].bytes().all(|c| c == b'0' || c == b'.') {
        s[1..].to_owned()
    } else {
        s
    }
}

fn format_obj(name: &str, role: &str, mesh: &SculptMesh) -> String {
    let mut s = String::with_capacity(mesh.positions.len() * 48 + mesh.triangles.len() * 24 + 128);
    let _ = writeln!(s, "# {SCULPT_PT_SCHEMA}");
    let _ = writeln!(s, "# bridge {name} role {role}");
    let _ = writeln!(
        s,
        "# vertices {} triangles {}",
        mesh.positions.len(),
        mesh.triangles.len()
    );
    let _ = writeln!(s, "o {name}_{role}");
    for p in &mesh.positions {
        let _ = writeln!(
            s,
            "v {} {} {}",
            fmt_f(p[0], 7),
            fmt_f(p[1], 7),
            fmt_f(p[2], 7)
        );
    }
    for n in &mesh.normals {
        let _ = writeln!(
            s,
            "vn {} {} {}",
            fmt_f(n[0], 6),
            fmt_f(n[1], 6),
            fmt_f(n[2], 6)
        );
    }
    for t in &mesh.triangles {
        let a = t[0] + 1;
        let b = t[1] + 1;
        let c = t[2] + 1;
        let _ = writeln!(s, "f {a}//{a} {b}//{b} {c}//{c}");
    }
    s
}

fn jf(v: f64) -> JsonValue {
    if v.is_finite() {
        JsonValue::Float(if v == 0.0 { 0.0 } else { v })
    } else {
        JsonValue::Null
    }
}

fn ju(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn js(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn jobj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn jvec3(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(v.iter().map(|&c| jf(c)).collect())
}

fn luma_json(l: &LumaStats) -> JsonValue {
    jobj(vec![
        ("mean", jf(l.mean)),
        ("min", ju(usize::from(l.min))),
        ("max", ju(usize::from(l.max))),
        ("p50", ju(usize::from(l.p50))),
        ("p95", ju(usize::from(l.p95))),
    ])
}

struct MetadataInput<'a> {
    spec: &'a SculptPathTracerSpec,
    cols: usize,
    rows: usize,
    sheet_w: u32,
    sheet_h: u32,
    character: &'a SculptCharacterStats,
    frames: &'a [TurntableFrameReport],
    sheet_luma: &'a LumaStats,
    beauty_luma: &'a LumaStats,
}

fn metadata_json(input: &MetadataInput<'_>) -> BridgeResult<String> {
    let MetadataInput {
        spec,
        cols,
        rows,
        sheet_w,
        sheet_h,
        character,
        frames,
        sheet_luma,
        beauty_luma,
    } = *input;
    let frames_json: Vec<JsonValue> = frames
        .iter()
        .map(|f| {
            jobj(vec![
                ("angle_index", ju(f.angle_index)),
                ("yaw_deg", jf(f.yaw_deg)),
                ("eye", jvec3(f.eye)),
                ("look_at", jvec3(f.look_at)),
                ("width", ju(f.width as usize)),
                ("height", ju(f.height as usize)),
                ("sheet_x", ju(f.sheet_x as usize)),
                ("sheet_y", ju(f.sheet_y as usize)),
                ("luma", luma_json(&f.luma)),
            ])
        })
        .collect();

    let root = jobj(vec![
        ("schema", js(TURNTABLE_METADATA_SCHEMA)),
        ("name", js(&spec.name)),
        ("uri_prefix", js(&bridge_uri_prefix(&spec.name))),
        (
            "character",
            jobj(vec![
                ("character_name", js(&character.character_name)),
                ("subdiv_levels", ju(spec.character_subdiv_levels)),
                ("bone_count", ju(character.bone_count)),
                ("submesh_count", ju(character.submesh_count)),
                ("hair_strand_count", ju(character.hair_strand_count)),
                ("target_submesh", js(&character.target_submesh)),
                ("vertex_count", ju(character.vertex_count)),
                ("triangle_count", ju(character.triangle_count)),
                ("boundary_edges", ju(character.boundary_edges)),
                ("dabs_applied", ju(character.dabs_applied)),
                ("vertices_touched", ju(character.vertices_touched)),
                ("smoothing_max_shift", jf(character.smoothing_max_shift)),
                ("bbox_min", jvec3(character.bbox_min)),
                ("bbox_max", jvec3(character.bbox_max)),
                ("min_radius_ratio", jf(character.min_radius_ratio)),
                ("mean_radius_ratio", jf(character.mean_radius_ratio)),
                ("degenerate_triangles", ju(character.degenerate_triangles)),
            ]),
        ),
        (
            "render",
            jobj(vec![
                ("frame_width", ju(spec.frame_width as usize)),
                ("frame_height", ju(spec.frame_height as usize)),
                ("sheet_width", ju(sheet_w as usize)),
                ("sheet_height", ju(sheet_h as usize)),
                ("columns", ju(cols)),
                ("rows", ju(rows)),
                ("gutter_px", ju(spec.gutter_px as usize)),
                ("turntable_angles", ju(spec.turntable_angles)),
                ("start_yaw_deg", jf(spec.start_yaw_deg)),
                ("camera_elevation_deg", jf(spec.camera_elevation_deg)),
                ("camera_fov_deg", jf(spec.camera_fov_deg)),
                ("camera_distance_scale", jf(spec.camera_distance_scale)),
                ("samples_per_pixel", ju(spec.samples_per_pixel as usize)),
                ("max_bounces", ju(spec.max_bounces as usize)),
                ("allow_indirect", JsonValue::Bool(spec.allow_indirect)),
                ("denoise", JsonValue::Bool(spec.denoise)),
                ("seed", js(&spec.seed.to_string())),
                ("exposure", jf(spec.exposure)),
                ("tonemap", js(spec.tonemap.as_str())),
                ("brightness", jf(f64::from(spec.brightness))),
                ("contrast", jf(f64::from(spec.contrast))),
            ]),
        ),
        ("beauty_luma", luma_json(beauty_luma)),
        ("sheet_luma", luma_json(sheet_luma)),
        ("frames", JsonValue::Array(frames_json)),
    ]);
    to_json_pretty(&root).map_err(|e| SculptPathTracerError::AssetDb(e.to_string()))
}

/// Staged artifact bytes: (role, file, kind, bytes).
type Entry = (String, String, AssetKind, Vec<u8>);

fn manifest_json(
    spec: &SculptPathTracerSpec,
    entries: &[Entry],
    edges: &[(&str, &str)],
) -> BridgeResult<String> {
    let prefix = bridge_uri_prefix(&spec.name);
    let artifacts = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            (
                role.clone(),
                jobj(vec![
                    ("file", js(file)),
                    ("uri", js(&format!("{prefix}/{file}"))),
                    ("kind", js(&kind.to_string())),
                    ("sha256", js(&sha256_hex(bytes))),
                    ("bytes", ju(bytes.len())),
                ]),
            )
        })
        .collect();
    let deps: Vec<JsonValue> = edges
        .iter()
        .map(|&(dependent, depends_on)| {
            jobj(vec![
                ("dependent", js(dependent)),
                ("depends_on", js(depends_on)),
            ])
        })
        .collect();
    let root = jobj(vec![
        ("schema", js(SCULPT_PT_SCHEMA)),
        ("name", js(&spec.name)),
        ("uri_prefix", js(&prefix)),
        ("artifacts", JsonValue::Object(artifacts)),
        ("dependencies", JsonValue::Array(deps)),
    ]);
    to_json_pretty(&root).map_err(|e| SculptPathTracerError::AssetDb(e.to_string()))
}

// --------------------------------------------------------- safe file output

fn io_msg(path: &Path, message: impl fmt::Display) -> SculptPathTracerError {
    SculptPathTracerError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rejects empty, non-UTF-8, control-character, and `..` output paths.
fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let bad = |m: &str| SculptPathTracerError::InvalidOutputDir(m.to_owned());
    if out_dir.as_os_str().is_empty() {
        return Err(bad("out_dir must not be empty"));
    }
    let Some(s) = out_dir.to_str() else {
        return Err(bad("out_dir must be valid UTF-8"));
    };
    if s.chars().any(char::is_control) {
        return Err(bad("out_dir contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(bad("out_dir must not contain '..' traversal"));
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(bad("out_dir normalizes to an empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` without following symlinks, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_msg(path, e)),
    }
}

fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = dir;
    loop {
        match lstat(cur)? {
            Some(meta) => {
                if missing.is_empty() {
                    require_real_dir(cur, &meta)?;
                }
                break;
            }
            None => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_msg(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.spt-staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_msg(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

/// Record files actually acquired by this attempt. A recovery directory can
/// also hold un-restored originals and entries deposited by other writers.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: std::fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

fn check_publication_dir(path: &Path) -> BridgeResult<()> {
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "directory vanished during publication"))?;
    require_real_dir(path, &meta)
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn unchanged_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.modified().ok() == b.meta.modified().ok()
        && a.meta.permissions() == b.meta.permissions()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !unchanged_file(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let expected = self.files.get(path).ok_or_else(changed)?;
        let Some(_) = lstat(path)? else {
            return Err(changed());
        };
        if !TrackedFile::from_path(path).is_ok_and(|current| unchanged_file(expected, &current)) {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        check_publication_dir(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            check_publication_dir(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_msg(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_msg(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_msg(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_msg(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    let identity = TrackedFile::from_file(&f).map_err(|e| io_msg(path, e))?;
    drop(f);
    let _ = lstat(path)?.ok_or_else(|| io_msg(path, "staging file disappeared"))?;
    let current = TrackedFile::from_path(path).map_err(|e| io_msg(path, e))?;
    if !same_file(&identity, &current) {
        return Err(io_msg(path, "staging file replaced"));
    }
    cleanup.files.insert(path.to_owned(), current);
    written.map_err(|e| io_msg(path, e))
}

/// Writes `files` into `job_dir` all-or-nothing, refusing symlinks.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }
    let staging = create_staging_dir(out_dir, name)?;
    #[cfg(test)]
    tests::before_writes(&staging);
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename consumes the stage. Never clean a reused path.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(SculptPathTracerError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The new files are committed. Keep DB adoption possible even if
            // cleanup or the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Sculpt turntable published, cleanup failed: {error}"
            );
        }
    }

    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> BridgeResult<()> {
    check_publication_dir(staging)?;
    for &(file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        for &(file, _) in files {
            cleanup.check_file(&staging.join(file))?;
        }
        if std::fs::read_dir(staging)
            .map_err(|e| io_msg(staging, e))?
            .count()
            != files.len()
        {
            return Err(io_msg(staging, "unexpected files in staging directory"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_msg(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_msg(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            check_publication_dir(job_dir)?;
            check_publication_dir(&backup)?;
            let old = match lstat(&target)? {
                Some(meta) => Some(TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_msg(&target, e))?,
                    meta,
                }),
                None => None,
            };
            let had_previous = old.is_some();
            if let Some(entry) = &old {
                let meta = &entry.meta;
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                std::fs::rename(&target, &previous).map_err(|e| io_msg(&target, e))?;
            }
            // Track even the final member between backup and installation.
            done.push((file, had_previous, None));
            if let Some(meta) = old {
                let owner = cleanup.files.entry(previous.clone()).or_insert(meta);
                capture_renamed(&previous, owner).map_err(|e| io_msg(&previous, e))?;
            }
            #[cfg(test)]
            if done.len() == files.len() {
                tests::before_last_install(staging, &target);
            }
            check_publication_dir(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            check_publication_dir(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_msg(&target, e))?;
            let installed = cleanup.files.remove(&staged).expect("checked staged file");
            let (_, owner) = done
                .last_mut()
                .expect("tracked install")
                .2
                .insert((bytes, installed));
            capture_renamed(&target, owner).map_err(|e| io_msg(&target, e))?;
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            check_publication_dir(job_dir)?;
            let current = lstat(&target)?;
            if lstat(&target)?.is_some() {
                let changed = || io_msg(&target, "target occupied or edited");
                let (expected, installed) = installed.as_ref().ok_or_else(changed)?;
                let current = TrackedFile::from_path(&target).map_err(|e| io_msg(&target, e))?;
                if !unchanged_file(&current, installed) {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_msg(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_msg(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                check_publication_dir(&backup)?;
                cleanup.check_file(&previous)?;
                // Never unlink the current file to force a replacement.
                std::fs::rename(&previous, &target).map_err(|e| io_msg(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_msg(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore of {} failed: {problem}. Recovery backup: {}",
                    target.display(),
                    previous.display()
                )
            } else {
                format!("rollback of {} failed: {problem}", target.display())
            };
            if let SculptPathTracerError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}


// ------------------------------------------------------------- entry point

/// Executes the Sculpting & Character-Assets <-> Path-Tracer / Raster / AssetDb bridge.
///
/// Fails closed: `spec` and `out_dir` are validated and every artifact is built,
/// rendered, composited, and verified before touching the filesystem or `db`.
/// `AssetDb` updates are staged on a clone and committed only after all files are
/// atomically renamed into place, so any failure leaves both `db` and disk unchanged.
pub fn run_sculpt_path_tracer_bridge(
    spec: &SculptPathTracerSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<SculptPathTracerReport, SculptPathTracerError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let (cols, rows, sheet_w, sheet_h) = spec.sheet_layout()?;
    let job_dir = out_dir.join(&spec.name);

    // 1. Character generation & sculpting.
    let (mesh, character) = build_and_sculpt_character(spec)?;

    // 2. Multi-angle path-tracer turntable rendering.
    let rendered = render_turntable_frames(spec, &mesh, &character)?;
    #[cfg(test)]
    tests::record_render(&rendered);

    // 3. Raster compositing of hero beauty frame and multi-angle contact sheet.
    let bg_linear = [
        srgb_u8_to_linear_f32(spec.background_rgb[0]),
        srgb_u8_to_linear_f32(spec.background_rgb[1]),
        srgb_u8_to_linear_f32(spec.background_rgb[2]),
    ];

    let beauty_placement = [RasterPlacement {
        x: 0,
        y: 0,
        width: spec.frame_width,
        height: spec.frame_height,
        pixels: rendered[0].linear_rgb.as_slice(),
    }];
    let beauty_rgba = composite_raster_canvas(
        spec.frame_width,
        spec.frame_height,
        bg_linear,
        &beauty_placement,
        spec.brightness,
        spec.contrast,
    )?;
    let beauty_luma = compute_luma_stats(&beauty_rgba)?;
    let beauty_png = mediaio::export_rgba_png_bytes(spec.frame_width, spec.frame_height, &beauty_rgba)
        .map_err(SculptPathTracerError::Raster)?;

    let mut sheet_placements = Vec::with_capacity(rendered.len());
    let mut frame_reports = Vec::with_capacity(rendered.len());
    for (k, frame) in rendered.iter().enumerate() {
        let col = (k % cols) as u32;
        let row = (k / cols) as u32;
        let sheet_x = spec.gutter_px + col * (spec.frame_width + spec.gutter_px);
        let sheet_y = spec.gutter_px + row * (spec.frame_height + spec.gutter_px);
        sheet_placements.push(RasterPlacement {
            x: sheet_x,
            y: sheet_y,
            width: spec.frame_width,
            height: spec.frame_height,
            pixels: frame.linear_rgb.as_slice(),
        });
        let luma = if k == 0 {
            beauty_luma
        } else {
            let single = [RasterPlacement {
                x: 0,
                y: 0,
                width: spec.frame_width,
                height: spec.frame_height,
                pixels: frame.linear_rgb.as_slice(),
            }];
            let frame_rgba = composite_raster_canvas(
                spec.frame_width,
                spec.frame_height,
                bg_linear,
                &single,
                spec.brightness,
                spec.contrast,
            )?;
            compute_luma_stats(&frame_rgba)?
        };
        frame_reports.push(TurntableFrameReport {
            angle_index: k,
            yaw_deg: frame.yaw_deg,
            eye: frame.eye,
            look_at: frame.look_at,
            width: spec.frame_width,
            height: spec.frame_height,
            sheet_x,
            sheet_y,
            luma,
        });
    }
    let sheet_rgba = composite_raster_canvas(
        sheet_w,
        sheet_h,
        bg_linear,
        &sheet_placements,
        spec.brightness,
        spec.contrast,
    )?;
    let sheet_luma = compute_luma_stats(&sheet_rgba)?;
    let sheet_png = mediaio::export_rgba_png_bytes(sheet_w, sheet_h, &sheet_rgba)
        .map_err(SculptPathTracerError::Raster)?;

    // 4. Deterministic OBJ, turntable metadata JSON, and SHA-256 manifest.
    let obj_bytes = format_obj(&spec.name, "sculpted_character", &mesh).into_bytes();
    let metadata_bytes = metadata_json(&MetadataInput {
        spec,
        cols,
        rows,
        sheet_w,
        sheet_h,
        character: &character,
        frames: &frame_reports,
        sheet_luma: &sheet_luma,
        beauty_luma: &beauty_luma,
    })?
    .into_bytes();

    let dep_edges: [(&str, &str); 9] = [
        ("beauty_png", "character_mesh"),
        ("contact_sheet_png", "character_mesh"),
        ("turntable_metadata", "character_mesh"),
        ("turntable_metadata", "beauty_png"),
        ("turntable_metadata", "contact_sheet_png"),
        ("manifest", "character_mesh"),
        ("manifest", "beauty_png"),
        ("manifest", "contact_sheet_png"),
        ("manifest", "turntable_metadata"),
    ];

    let mut entries: Vec<Entry> = vec![
        (
            "character_mesh".into(),
            "sculpted_character.obj".into(),
            AssetKind::Mesh,
            obj_bytes,
        ),
        (
            "beauty_png".into(),
            "turntable_beauty.png".into(),
            AssetKind::Texture,
            beauty_png,
        ),
        (
            "contact_sheet_png".into(),
            "turntable_contact_sheet.png".into(),
            AssetKind::Texture,
            sheet_png,
        ),
        (
            "turntable_metadata".into(),
            "turntable_metadata.json".into(),
            AssetKind::Generic,
            metadata_bytes,
        ),
    ];
    let manifest_bytes = manifest_json(spec, &entries, &dep_edges)?.into_bytes();
    entries.push((
        "manifest".into(),
        "manifest.json".into(),
        AssetKind::Generic,
        manifest_bytes,
    ));

    // 5. Publish into a staged copy of AssetDb and verify digests & dependency edges.
    let prefix = bridge_uri_prefix(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for (role, file, kind, bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_owned(), "sculpt_path_tracer_bridge".to_owned()),
            ("schema".to_owned(), SCULPT_PT_SCHEMA.to_owned()),
            ("name".to_owned(), spec.name.clone()),
            ("role".to_owned(), role.clone()),
            (
                "format".to_owned(),
                file.rsplit('.').next().unwrap_or("").to_owned(),
            ),
            ("sha256".to_owned(), sha256.clone()),
        ]);
        let asset_id = staged.upsert(uri.clone(), *kind, bytes.clone(), metadata);
        artifacts.push(SculptPathTracerArtifact {
            role: role.clone(),
            file: file.clone(),
            uri,
            path: job_dir.join(file),
            asset_id,
            kind: *kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id_of = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| SculptPathTracerError::AssetDb(format!("{role} not published")))
    };
    for &(dependent, depends_on) in &dep_edges {
        staged
            .add_dependency(id_of(dependent)?, id_of(depends_on)?)
            .map_err(|e| SculptPathTracerError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(SculptPathTracerError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    // 6. Write all artifacts atomically, then commit the database.
    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(SculptPathTracerReport {
        schema: SCULPT_PT_SCHEMA.to_owned(),
        name: spec.name.clone(),
        out_dir: job_dir,
        sheet_width: sheet_w,
        sheet_height: sheet_h,
        columns: cols,
        rows,
        character,
        frames: frame_reports,
        sheet_luma,
        beauty_luma,
        artifacts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    thread_local! { static LINEAR: std::cell::Cell<Option<Vec<[f32;3]>>> = const {std::cell::Cell::new(None)}; }
    pub(super) fn record_render(frames: &[RenderedFrame]) {
        if LINEAR.take().is_some() {
            LINEAR.set(Some(frames[0].linear_rgb.clone()));
        }
    }
    // Synchronize a real filesystem change with a precise publication phase.
    // No operation or result in the bridge is stubbed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Obstruction {
        LastWrite,
        MissingStage,
        Directory,
        RegularFile,
        EditedEarlier,
        Cleanup,
    }
    thread_local! { static CHANGE: std::cell::Cell<Option<Obstruction>> = const { std::cell::Cell::new(None) }; }
    const LAST: &str = "manifest.json";
    const EARLIER: &str = "sculpted_character.obj";
    const PREVIOUS: &str = ".previous";
    pub(super) fn before_writes(stage: &Path) {
        if CHANGE.get() == Some(Obstruction::LastWrite) {
            CHANGE.take();
            std::fs::write(stage.join(LAST), b"another writer").unwrap();
        }
    }
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        use std::fs;
        if let Some(change) = CHANGE.take() {
            assert_eq!(target.file_name().unwrap(), LAST);
            match change {
                Obstruction::Directory => {
                    fs::create_dir(target).unwrap();
                    fs::write(target.join("notes"), b"another writer").unwrap();
                }
                Obstruction::RegularFile => fs::write(target, b"another writer").unwrap(),
                Obstruction::EditedEarlier | Obstruction::MissingStage => {
                    if change == Obstruction::EditedEarlier {
                        fs::write(target.with_file_name(EARLIER), b"another writer").unwrap();
                    }
                    fs::rename(stage.join(LAST), stage.parent().unwrap().join("held")).unwrap();
                }
                Obstruction::Cleanup => {
                    fs::write(stage.join(PREVIOUS).join("notes"), b"another writer").unwrap()
                }
                Obstruction::LastWrite => unreachable!(),
            }
        }
    }
    struct RollbackScratch(PathBuf);
    impl Drop for RollbackScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn exercise_rollback(change: Obstruction) {
        use std::fs;
        let root = RollbackScratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "tracer-rollback",
        ));
        let mut spec = SculptPathTracerSpec {
            frame_width: 32,
            frame_height: 32,
            turntable_angles: 1,
            turntable_columns: 1,
            samples_per_pixel: 1,
            hair_strands: 0,
            ..SculptPathTracerSpec::new("portrait")
        };
        let mut db = AssetDb::new();
        let first = run_sculpt_path_tracer_bridge(&spec, &root.0, &mut db).unwrap();
        let notes = first.out_dir.join("unrelated");
        fs::write(&notes, b"user notes").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&first.artifacts[0].path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let old = db.clone();
        let modes: Vec<_> = first
            .artifacts
            .iter()
            .map(|a| fs::metadata(&a.path).unwrap().permissions())
            .collect();
        spec.start_yaw_deg = 40.0;
        spec.sculpt_dabs[0].strength *= 1.5;
        spec.exposure *= 1.5;
        CHANGE.set(Some(change));
        LINEAR.set(Some(Vec::new()));
        let result = run_sculpt_path_tracer_bridge(&spec, &root.0, &mut db);
        assert_eq!(CHANGE.take(), None, "did not reach the requested phase");
        let attempted = LINEAR.take().unwrap();
        assert_eq!(
            attempted.len(),
            (spec.frame_width * spec.frame_height) as usize
        );
        assert!(attempted.iter().flatten().all(|v| v.is_finite()));
        let stages: Vec<_> = fs::read_dir(&root.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("."))
            .collect();
        let mut retained = None;
        if change == Obstruction::Cleanup {
            let published = result.unwrap();
            assert_eq!(stages.len(), 1);
            let foreign = stages[0].join(PREVIOUS).join("notes");
            assert_eq!(fs::read(&foreign).unwrap(), b"another writer");
            for art in &published.artifacts {
                assert!(
                    fs::read(&art.path).unwrap()
                        == db.get(art.asset_id).unwrap().payload.as_slice()
                );
            }
            retained = Some((foreign, b"another writer".to_vec()));
        } else {
            let error = result.expect_err("publication should have failed");
            assert!(matches!(error, SculptPathTracerError::Io { .. }));
            assert!(db.records().eq(old.records()));
            for record in old.records() {
                assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            }
            let blocked = match change {
                Obstruction::Directory | Obstruction::RegularFile => Some(LAST),
                Obstruction::EditedEarlier => Some(EARLIER),
                _ => None,
            };
            for (art, mode) in first.artifacts.iter().zip(modes) {
                let old_data = old.get(art.asset_id).unwrap().payload.as_slice();
                let file = art.path.file_name().unwrap();
                let original = if Some(file) == blocked.map(std::ffi::OsStr::new) {
                    let occupied = if art.path.is_dir() {
                        art.path.join("notes")
                    } else {
                        art.path.clone()
                    };
                    assert_eq!(fs::read(&occupied).unwrap(), b"another writer");
                    assert_eq!(stages.len(), 1, "lost original: {error}");
                    let backup = stages[0].join(PREVIOUS).join(file);
                    assert!(
                        error.to_string().contains(&backup.display().to_string()),
                        "{error}"
                    );
                    assert!(
                        error.to_string().contains(&art.path.display().to_string()),
                        "{error}"
                    );
                    fs::rename(&art.path, root.0.join("moved")).unwrap();
                    retained = Some((backup.clone(), old_data.to_vec()));
                    backup
                } else {
                    art.path.clone()
                };
                assert!(
                    fs::read(&original).unwrap() == old_data,
                    "{}",
                    art.path.display()
                );
                assert_eq!(fs::metadata(&original).unwrap().permissions(), mode);
            }
            if change == Obstruction::LastWrite {
                assert_eq!(stages.len(), 1, "removed another writer’s file");
                let path = stages[0].join(LAST);
                assert_eq!(fs::read(&path).unwrap(), b"another writer");
                assert!(
                    error.to_string().contains(&path.display().to_string()),
                    "{error}"
                );
                retained = Some((path, b"another writer".to_vec()));
            } else if change == Obstruction::MissingStage {
                assert!(stages.is_empty());
            }
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
        LINEAR.set(Some(Vec::new()));
        let retry = run_sculpt_path_tracer_bridge(&spec, &root.0, &mut db).unwrap();
        let final_image = LINEAR.take().unwrap();
        assert!(
            attempted == final_image,
            "linear frame changed across retry"
        );
        assert_ne!(first.artifacts[1].sha256, retry.artifacts[1].sha256);
        for art in &retry.artifacts {
            let bytes = fs::read(&art.path).unwrap();
            assert_eq!(sha256_hex(&bytes), art.sha256);
            assert!(bytes == db.get_by_uri(&art.uri).unwrap().payload.as_slice());
        }
        if let Some((path, bytes)) = retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
    }

    #[test]
    fn tracer_rollback_last_write_keeps_unrelated_stage_file() {
        exercise_rollback(Obstruction::LastWrite);
    }
    #[test]
    fn tracer_rollback_missing_final_install_restores_all_members() {
        exercise_rollback(Obstruction::MissingStage);
    }
    #[test]
    fn tracer_rollback_blocked_restore_retains_old_report() {
        exercise_rollback(Obstruction::Directory);
    }
    #[test]
    fn tracer_rollback_late_file_survives_install() {
        exercise_rollback(Obstruction::RegularFile);
    }
    #[test]
    fn tracer_rollback_earlier_edit_and_backup_survive_rollback() {
        exercise_rollback(Obstruction::EditedEarlier);
    }
    #[test]
    fn tracer_rollback_cleanup_retains_notes_after_success() {
        exercise_rollback(Obstruction::Cleanup);
    }
}
