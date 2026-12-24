//! Headless `studio-render` lookdev single-frame and multi-angle turnaround bridge for DCC Stage.
//!
//! Converts posed/skinned [`crate::dcc_stage::DccStageGeometry`] (or standalone [`LookdevMeshInput`])
//! into validated `BSCHAR01` [`scene::character::CharacterBundle`] scenes with AABB-fitted
//! turntable cameras and scale-invariant 3-point studio cyclorama lighting, renders headlessly via
//! `studio-render` (deterministic tiled CPU path tracer or unified RT CPU/GPU with fallback), and
//! verifies rendered PNGs for genuine non-blank foreground geometry and pose/angle fidelity.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use character_assets::OpenMaterialRole;
use foundation::sha256::sha256_hex;
use gpu::compute_rt::RayTracingBackend;
use mediaio::image::{ColorTag, Image, SampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::png::{decode_png, encode_png};
use path_tracer::color_pipeline::ColorPipeline;
use path_tracer::embree_rt::CpuRtBackend;
use path_tracer::studio::ToneMapOp;
use path_tracer::usd_rt::{DenoiserMode, RenderBackend};
use scene::character::{
    AreaLightSpec, AtlasRegionId, BSCHAR_SCHEMA, BoneSpec, CameraSpec, CharacterBundle,
    HairDrapeMode, HairStrandSet, MaterialKind, MaterialSpec, PanelSpec, PhysicsRole, PoseSpec,
    SkeletonAsset, StudioLightingSpec, SubMesh, TurnaroundRig,
};
use studio_render::{
    CropRect, DccRenderConfig, StudioRenderConfig, render_bundle_rt_to_outputs,
    render_bundle_turnaround_rt, render_turnaround_to_png,
};

use crate::dcc_stage::{
    Aabb3, DccLookdevCameraState, DccStageGeometry, DccStageMesh, DccStageSession,
    MAX_LOOKDEV_DIMENSION, MAX_LOOKDEV_SPP, MAX_LOOKDEV_TURNTABLE_FRAMES, compute_vertex_normals,
    ensure_safe_dir, next_staging_sibling_path, read_regular_file_capped, reject_source_alias,
    validate_safe_write_target, write_safe_file_checked,
};

/// Maximum stitched turnaround sheet width in pixels (aligned with `DecodeLimits::standard_4k()`).
pub const MAX_LOOKDEV_SHEET_WIDTH: u32 = 8192;
/// Maximum stitched turnaround sheet pixel count (aligned with `DecodeLimits::standard_4k()`).
pub const MAX_LOOKDEV_SHEET_PIXELS: u64 = 33_177_600;

const MAX_LOOKDEV_PNG_BYTES: u64 = 64 * 1024 * 1024;

/// Material appearance parameters for a DCC lookdev mesh or submesh.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevMaterial {
    pub name: String,
    pub base_color_linear: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub ior: f32,
    pub coat_weight: f32,
    pub coat_roughness: f32,
    pub role: Option<OpenMaterialRole>,
}

impl Default for LookdevMaterial {
    fn default() -> Self {
        Self::neutral_clay()
    }
}

impl LookdevMaterial {
    /// Warm matte clay with strong silhouette contrast against a neutral studio cyclorama.
    #[must_use]
    pub fn neutral_clay() -> Self {
        Self {
            name: "lookdev_clay".to_owned(),
            base_color_linear: [0.54, 0.38, 0.30],
            roughness: 0.48,
            metallic: 0.0,
            ior: 1.45,
            coat_weight: 0.06,
            coat_roughness: 0.32,
            role: None,
        }
    }
}

/// One posed/skinned submesh in world space ready for headless lookdev rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevSubMesh {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<[u32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub material: LookdevMaterial,
}

impl LookdevSubMesh {
    /// Adapts a [`DccStageMesh`] from `dcc_stage` into a [`LookdevSubMesh`].
    #[must_use]
    pub fn from_stage_mesh(mesh: &DccStageMesh) -> Self {
        Self {
            name: mesh.name.clone(),
            positions: mesh.positions.clone(),
            normals: mesh.normals.clone(),
            indices: mesh.indices.clone(),
            uvs: mesh.uvs.clone(),
            material: LookdevMaterial {
                name: mesh.material.name.clone(),
                base_color_linear: mesh.material.base_color_linear,
                roughness: mesh.material.roughness,
                metallic: mesh.material.metallic,
                ior: 1.45,
                coat_weight: if matches!(mesh.material.role, Some(OpenMaterialRole::Skin)) {
                    0.10
                } else {
                    0.04
                },
                coat_roughness: 0.30,
                role: mesh.material.role,
            },
        }
    }
}

/// Complete posed/skinned DCC mesh input for headless `studio-render` lookdev rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevMeshInput {
    pub name: String,
    pub submeshes: Vec<LookdevSubMesh>,
    pub bounds_min: Option<[f32; 3]>,
    pub bounds_max: Option<[f32; 3]>,
    pub pose_label: Option<String>,
}

impl LookdevMeshInput {
    /// Creates a single-submesh lookdev input with the default clay material.
    #[must_use]
    pub fn from_single_mesh(
        name: impl Into<String>,
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
    ) -> Self {
        Self::from_single_mesh_with_material(
            name,
            positions,
            normals,
            indices,
            LookdevMaterial::neutral_clay(),
        )
    }

    /// Creates a single-submesh lookdev input with an explicit material.
    #[must_use]
    pub fn from_single_mesh_with_material(
        name: impl Into<String>,
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
        material: LookdevMaterial,
    ) -> Self {
        let label = name.into();
        Self {
            name: label.clone(),
            submeshes: vec![LookdevSubMesh {
                name: label,
                positions,
                normals,
                indices,
                uvs: Vec::new(),
                material,
            }],
            bounds_min: None,
            bounds_max: None,
            pose_label: None,
        }
    }

    /// Adapts a posed [`DccStageGeometry`] from `dcc_stage` into a [`LookdevMeshInput`].
    #[must_use]
    pub fn from_stage_geometry(geom: &DccStageGeometry) -> Self {
        let bounds = if geom.bounds.is_finite() {
            Some((geom.bounds.min, geom.bounds.max))
        } else {
            None
        };
        let pose_label = geom
            .pose_time_sec
            .map(|t| format!("{}@t={t:.3}s", geom.label))
            .or_else(|| Some(geom.label.clone()));
        Self {
            name: geom.label.clone(),
            submeshes: geom
                .meshes
                .iter()
                .map(LookdevSubMesh::from_stage_mesh)
                .collect(),
            bounds_min: bounds.map(|(mn, _)| mn),
            bounds_max: bounds.map(|(_, mx)| mx),
            pose_label,
        }
    }

    /// Sets an informational pose label.
    #[must_use]
    pub fn with_pose_label(mut self, label: impl Into<String>) -> Self {
        self.pose_label = Some(label.into());
        self
    }

    /// Computes (or validates explicit) finite world-space AABB bounds `[min, max]`.
    pub fn compute_bounds(&self) -> Result<([f32; 3], [f32; 3]), String> {
        if let (Some(mn), Some(mx)) = (self.bounds_min, self.bounds_max)
            && (Aabb3 { min: mn, max: mx }).is_finite()
        {
            return Ok((mn, mx));
        }

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut any = false;
        for sub in &self.submeshes {
            for &p in &sub.positions {
                if !p.iter().all(|v| v.is_finite()) {
                    continue;
                }
                any = true;
                for c in 0..3 {
                    bmin[c] = bmin[c].min(p[c]);
                    bmax[c] = bmax[c].max(p[c]);
                }
            }
        }
        if !any
            || !(Aabb3 {
                min: bmin,
                max: bmax,
            })
            .is_finite()
        {
            return Err(format!(
                "lookdev mesh `{}` contains no finite vertex positions",
                self.name
            ));
        }
        Ok((bmin, bmax))
    }
}

/// Studio lighting & cyclorama preset for headless DCC lookdev rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LookdevLightingPreset {
    /// Calibrated 3-point softbox key/fill/rim on neutral light-gray studio cyclorama.
    #[default]
    NeutralStudio,
    /// Warm key with cool fill on mid-gray cyclorama.
    WarmKeyCoolFill,
    /// High-contrast sculptural rim lighting on dark charcoal backdrop.
    HighContrastRim,
    /// Balanced inspection clay turntable on bright neutral cyclorama.
    ClayTurntable,
}

impl LookdevLightingPreset {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NeutralStudio => "neutral_studio",
            Self::WarmKeyCoolFill => "warm_key_cool_fill",
            Self::HighContrastRim => "high_contrast_rim",
            Self::ClayTurntable => "clay_turntable",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "neutral" | "neutral_studio" | "studio" | "studio_three_point" | "default"
            | "three_point" => Ok(Self::NeutralStudio),
            "warm" | "warm_key" | "warm_key_cool_fill" | "cinematic" => Ok(Self::WarmKeyCoolFill),
            "rim" | "high_contrast" | "high_contrast_rim" | "dark" => Ok(Self::HighContrastRim),
            "clay" | "clay_turntable" | "turntable" => Ok(Self::ClayTurntable),
            other => Err(format!(
                "unknown lookdev lighting preset `{other}` (expected neutral_studio, warm_key_cool_fill, high_contrast_rim, or clay_turntable)"
            )),
        }
    }
}

/// Headless `studio-render` execution backend preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LookdevBackendPreference {
    /// Deterministic headless CPU tiled `studio-render` path tracer (zero display/GPU/OCIO deps).
    #[default]
    Auto,
    /// Explicitly run `studio_render::render_turnaround_to_png` (tiled CPU path tracer).
    StudioTiledCpu,
    /// Run `studio-render` unified RT engine on CPU (`RenderBackend::Cpu`, `ColorPipeline::Khronos`).
    RtCpu,
    /// Try `studio-render` unified RT engine on headless GPU (`RenderBackend::Gpu`, `ColorPipeline::Khronos`),
    /// falling back cleanly to `RtCpu` (and `StudioTiledCpu` if needed) when no GPU adapter is present.
    RtGpuWithFallback,
}

/// Computed camera pose framed from a mesh AABB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookdevCameraFrame {
    pub azimuth_deg: f64,
    pub elevation_deg: f64,
    pub eye: [f64; 3],
    pub target: [f64; 3],
    pub up: [f64; 3],
    pub fov_y_deg: f64,
    pub distance: f64,
    pub near: f64,
    pub far: f64,
}

impl LookdevCameraFrame {
    #[must_use]
    pub fn to_camera_spec(self) -> CameraSpec {
        CameraSpec {
            eye: self.eye,
            target: self.target,
            up: self.up,
            fov_y_deg: self.fov_y_deg,
            near: self.near,
            far: self.far,
        }
    }
}

/// Configuration for headless `studio-render` single-frame and multi-angle lookdev turnarounds.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevTurnaroundConfig {
    /// Per-frame output width in pixels.
    pub width: u32,
    /// Per-frame output height in pixels.
    pub height: u32,
    /// Samples per pixel for path tracing.
    pub spp: u32,
    /// Maximum ray bounce depth.
    pub max_depth: u32,
    /// Turntable azimuth angles in degrees (e.g. `[0.0, 90.0, 180.0, 270.0]`).
    pub turntable_angles_deg: Vec<f64>,
    /// Camera elevation above the mesh center horizontal plane in degrees.
    pub camera_elevation_deg: f64,
    /// Vertical field of view in degrees.
    pub fov_y_deg: f64,
    /// Framing safety margin multiplier (> 1.0 keeps silhouette comfortably inside frame).
    pub framing_margin: f64,
    /// Optional explicit camera target override (defaults to AABB center).
    pub camera_target_override: Option<[f64; 3]>,
    /// Optional explicit camera distance override (defaults to AABB-fitted distance).
    pub camera_distance_override: Option<f64>,
    /// Studio lighting & cyclorama preset.
    pub lighting_preset: LookdevLightingPreset,
    /// Optional uniform studio backdrop sRGB override `[r, g, b]`.
    pub background_srgb: Option<[u8; 3]>,
    /// Exposure offset in EV stops.
    pub exposure_ev: f32,
    /// Enable edge-aware denoising where supported.
    pub denoise: bool,
    /// Tone mapping operator for tiled CPU `studio-render`.
    pub tonemap: ToneMapOp,
    /// Deterministic RNG seed.
    pub seed: u64,
    /// Worker threads for CPU tiled rendering (`0` = auto).
    pub num_threads: usize,
    /// Headless backend selection.
    pub backend: LookdevBackendPreference,
    /// Optional default output directory for multi-angle PNG sequences.
    pub output_dir: Option<PathBuf>,
    /// Optional default output PNG path for single-frame or stitched sheet renders.
    pub output_png: Option<PathBuf>,
    /// When rendering a multi-angle sequence into a directory, also emit `turnaround_sheet.png`.
    pub emit_stitched_sheet: bool,
}

impl Default for LookdevTurnaroundConfig {
    fn default() -> Self {
        Self {
            width: 256,
            height: 256,
            spp: 4,
            max_depth: 4,
            turntable_angles_deg: vec![0.0, 90.0, 180.0, 270.0],
            camera_elevation_deg: 8.0,
            fov_y_deg: 28.0,
            framing_margin: 1.32,
            camera_target_override: None,
            camera_distance_override: None,
            lighting_preset: LookdevLightingPreset::NeutralStudio,
            background_srgb: None,
            exposure_ev: 0.0,
            denoise: true,
            tonemap: ToneMapOp::KhronosPbrNeutral,
            seed: 2026,
            num_threads: 2,
            backend: LookdevBackendPreference::Auto,
            output_dir: None,
            output_png: None,
            emit_stitched_sheet: false,
        }
    }
}

impl LookdevTurnaroundConfig {
    /// Fast headless preview configuration suited for interactive triggers and E2E tests.
    #[must_use]
    pub fn fast_preview(width: u32, height: u32, frame_count: usize) -> Self {
        Self {
            width: width.max(16),
            height: height.max(16),
            spp: 4,
            max_depth: 4,
            denoise: true,
            ..Self::default()
        }
        .with_frame_count(frame_count)
    }

    /// Single-angle lookdev configuration at `azimuth_deg`.
    #[must_use]
    pub fn single_angle(width: u32, height: u32, azimuth_deg: f64) -> Self {
        Self {
            width: width.max(16),
            height: height.max(16),
            turntable_angles_deg: vec![azimuth_deg],
            ..Self::default()
        }
    }

    /// Replaces `turntable_angles_deg` with `frame_count` evenly spaced angles over `[0°, 360°)`.
    #[must_use]
    pub fn with_frame_count(mut self, frame_count: usize) -> Self {
        let n = frame_count.max(1);
        self.turntable_angles_deg = (0..n).map(|i| 360.0 * (i as f64) / (n as f64)).collect();
        self
    }

    /// Builds a [`LookdevTurnaroundConfig`] from persisted [`DccLookdevCameraState`],
    /// clamping numeric parameters into validated bounds.
    #[must_use]
    pub fn from_camera_state(cam: &DccLookdevCameraState) -> Self {
        let n = cam.turntable_frames.clamp(1, MAX_LOOKDEV_TURNTABLE_FRAMES) as usize;
        let base_yaw = if cam.turntable_yaw_deg.is_finite() {
            cam.turntable_yaw_deg
        } else {
            0.0
        };
        let angles = (0..n)
            .map(|i| base_yaw + 360.0 * (i as f64) / (n as f64))
            .collect();
        let focal_mm = if cam.focal_length_mm.is_finite() {
            cam.focal_length_mm.clamp(12.0, 200.0)
        } else {
            50.0
        };
        // Vertical FOV for a 24mm full-frame sensor height.
        let fov_y_deg = 2.0 * (12.0 / focal_mm).atan().to_degrees();
        let dist_scale = if cam.distance_scale.is_finite() {
            cam.distance_scale.clamp(0.4, 5.0)
        } else {
            1.0
        };
        let elev = if cam.elevation_deg.is_finite() {
            cam.elevation_deg.clamp(-75.0, 75.0)
        } else {
            8.0
        };
        Self {
            width: cam.resolution[0].clamp(16, MAX_LOOKDEV_DIMENSION),
            height: cam.resolution[1].clamp(16, MAX_LOOKDEV_DIMENSION),
            spp: cam.spp.clamp(1, MAX_LOOKDEV_SPP),
            turntable_angles_deg: angles,
            camera_elevation_deg: elev,
            fov_y_deg,
            framing_margin: (1.32 * dist_scale).max(1.05),
            lighting_preset: LookdevLightingPreset::parse(&cam.lighting_preset).unwrap_or_default(),
            ..Self::default()
        }
    }

    /// Builds a fast single-frame interactive preview configuration (capped at `128x128`, `1 spp`)
    /// sharing camera framing, yaw, elevation, focal length, and lighting preset with
    /// [`Self::from_camera_state`].
    #[must_use]
    pub fn preview_from_camera_state(cam: &DccLookdevCameraState) -> Self {
        let mut cfg = Self::from_camera_state(cam);
        cfg.width = cfg.width.min(128);
        cfg.height = cfg.height.min(128);
        cfg.spp = 1;
        cfg.max_depth = 3;
        cfg.denoise = false;
        cfg.turntable_angles_deg.truncate(1);
        cfg.emit_stitched_sheet = false;
        cfg
    }

    fn effective_angles(&self) -> Vec<f64> {
        if self.turntable_angles_deg.is_empty() {
            vec![0.0]
        } else {
            self.turntable_angles_deg
                .iter()
                .map(|&a| if a.is_finite() { a } else { 0.0 })
                .collect()
        }
    }

    /// Validates dimensions, sample count, turntable frame count, and camera parameters.
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.width > MAX_LOOKDEV_DIMENSION {
            return Err(format!(
                "lookdev render width {} out of bounds (1..={MAX_LOOKDEV_DIMENSION})",
                self.width
            ));
        }
        if self.height == 0 || self.height > MAX_LOOKDEV_DIMENSION {
            return Err(format!(
                "lookdev render height {} out of bounds (1..={MAX_LOOKDEV_DIMENSION})",
                self.height
            ));
        }
        if self.spp == 0 || self.spp > MAX_LOOKDEV_SPP {
            return Err(format!(
                "lookdev spp {} out of bounds (1..={MAX_LOOKDEV_SPP})",
                self.spp
            ));
        }
        if self.turntable_angles_deg.len() > MAX_LOOKDEV_TURNTABLE_FRAMES as usize {
            return Err(format!(
                "lookdev turntable frame count {} exceeds limit ({MAX_LOOKDEV_TURNTABLE_FRAMES})",
                self.turntable_angles_deg.len()
            ));
        }
        if !self.fov_y_deg.is_finite() || self.fov_y_deg <= 1.0 || self.fov_y_deg >= 175.0 {
            return Err(format!("invalid lookdev fov_y_deg: {}", self.fov_y_deg));
        }
        if !self.framing_margin.is_finite() || self.framing_margin <= 0.1 {
            return Err(format!(
                "invalid lookdev framing_margin: {}",
                self.framing_margin
            ));
        }
        if !self.exposure_ev.is_finite() {
            return Err("lookdev exposure_ev must be finite".to_owned());
        }
        Ok(())
    }
}

/// Real decoded PNG verification metrics proving non-blank rendered geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevImageVerification {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub file_bytes: u64,
    /// SHA-256 hex digest of the encoded PNG file bytes on disk.
    pub png_sha256: String,
    /// SHA-256 hex digest of the decoded raw pixel buffer.
    pub pixel_sha256: String,
    pub total_pixels: usize,
    pub non_zero_rgb_pixels: usize,
    /// Pixels significantly differing from the per-row studio backdrop estimate.
    pub foreground_pixel_count: usize,
    pub foreground_fraction: f64,
    pub mean_luma: f64,
    pub luma_std_dev: f64,
    pub min_rgb: [u8; 3],
    pub max_rgb: [u8; 3],
    /// Mean RGB of the vertical image borders (estimated backdrop color).
    pub border_backdrop_rgb: [u8; 3],
    /// Number of occupied 4-bit quantized RGB color buckets (proves shading variation).
    pub distinct_color_buckets: usize,
    /// True only when the PNG decodes validly and contains genuine shaded foreground geometry.
    pub is_non_blank: bool,
}

/// Pixel-level comparison between two rendered lookdev PNGs (e.g. two poses or two angles).
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevFrameDiff {
    pub width: u32,
    pub height: u32,
    pub mean_abs_diff_rgb: f64,
    pub max_abs_diff_rgb: u8,
    pub changed_pixel_count: usize,
    pub changed_pixel_fraction: f64,
    pub pixel_sha256_equal: bool,
}

/// Complete result for a single rendered headless lookdev PNG.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevFrameResult {
    pub path: PathBuf,
    pub azimuth_deg: f64,
    pub camera: LookdevCameraFrame,
    pub verification: LookdevImageVerification,
    pub active_backend: String,
    pub fallback_reason: Option<String>,
    pub triangle_count: usize,
    pub wall_ms: f64,
}

/// Complete result for a stitched multi-panel turnaround sheet PNG.
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevTurnaroundSheetResult {
    pub path: PathBuf,
    pub panel_angles_deg: Vec<f64>,
    pub panel_width: u32,
    pub panel_height: u32,
    pub verification: LookdevImageVerification,
    pub active_backend: String,
    pub fallback_reason: Option<String>,
    pub triangle_count: usize,
    pub wall_ms: f64,
}

/// Complete result for a multi-angle turnaround PNG sequence (and optional stitched sheet).
#[derive(Clone, Debug, PartialEq)]
pub struct LookdevTurnaroundResult {
    pub output_dir: PathBuf,
    pub frames: Vec<LookdevFrameResult>,
    pub stitched_sheet: Option<LookdevTurnaroundSheetResult>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub active_backend: String,
    pub fallback_reason: Option<String>,
    pub total_wall_ms: f64,
}

impl LookdevTurnaroundResult {
    /// Returns true if at least one frame was rendered and every frame (and optional sheet)
    /// passes non-blank geometry verification.
    #[must_use]
    pub fn all_non_blank(&self) -> bool {
        !self.frames.is_empty()
            && self.frames.iter().all(|f| f.verification.is_non_blank)
            && self
                .stitched_sheet
                .as_ref()
                .is_none_or(|s| s.verification.is_non_blank)
    }
}

/// Built, validated `CharacterBundle` and camera rig produced from [`LookdevMeshInput`].
#[derive(Clone, Debug)]
pub struct BuiltLookdevBundle {
    pub bundle: CharacterBundle,
    pub cameras: Vec<LookdevCameraFrame>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub triangle_count: usize,
}

/// Computes a framed turntable [`LookdevCameraFrame`] looking at the mesh AABB center.
#[must_use]
pub fn frame_camera_from_bounds(
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    azimuth_deg: f64,
    elevation_deg: f64,
    fov_y_deg: f64,
    aspect: f64,
    framing_margin: f64,
) -> LookdevCameraFrame {
    frame_camera_with_overrides(
        bounds_min,
        bounds_max,
        azimuth_deg,
        elevation_deg,
        fov_y_deg,
        aspect,
        framing_margin,
        None,
        None,
    )
}

/// Computes a framed turntable [`LookdevCameraFrame`] using all overrides from [`LookdevTurnaroundConfig`].
#[must_use]
pub fn frame_camera_for_config(
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    azimuth_deg: f64,
    config: &LookdevTurnaroundConfig,
) -> LookdevCameraFrame {
    let aspect = f64::from(config.width.max(1)) / f64::from(config.height.max(1));
    frame_camera_with_overrides(
        bounds_min,
        bounds_max,
        azimuth_deg,
        config.camera_elevation_deg,
        config.fov_y_deg,
        aspect,
        config.framing_margin,
        config.camera_target_override,
        config.camera_distance_override,
    )
}

#[allow(clippy::too_many_arguments)]
fn frame_camera_with_overrides(
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    azimuth_deg: f64,
    elevation_deg: f64,
    fov_y_deg: f64,
    aspect: f64,
    framing_margin: f64,
    target_override: Option<[f64; 3]>,
    distance_override: Option<f64>,
) -> LookdevCameraFrame {
    let center = target_override.unwrap_or([
        0.5 * (f64::from(bounds_min[0]) + f64::from(bounds_max[0])),
        0.5 * (f64::from(bounds_min[1]) + f64::from(bounds_max[1])),
        0.5 * (f64::from(bounds_min[2]) + f64::from(bounds_max[2])),
    ]);
    let hx = 0.5 * (f64::from(bounds_max[0]) - f64::from(bounds_min[0])).abs();
    let hy = 0.5 * (f64::from(bounds_max[1]) - f64::from(bounds_min[1])).abs();
    let hz = 0.5 * (f64::from(bounds_max[2]) - f64::from(bounds_min[2])).abs();
    let radius = (hx * hx + hy * hy + hz * hz).sqrt().max(0.05);

    let clamped_fov = fov_y_deg.clamp(5.0, 120.0);
    let half_fov_y = clamped_fov.to_radians() * 0.5;
    let safe_aspect = if aspect.is_finite() && aspect > 0.05 {
        aspect
    } else {
        1.0
    };
    let half_fov_x = (half_fov_y.tan() * safe_aspect).atan();
    let limiting_half_fov = half_fov_y.min(half_fov_x).max(0.04);

    let margin = if framing_margin.is_finite() {
        framing_margin.clamp(1.02, 8.0)
    } else {
        1.32
    };
    let fitted_dist = (radius / limiting_half_fov.sin()) * margin;
    let distance = match distance_override {
        Some(d) if d.is_finite() && d > 1e-3 => d,
        _ => fitted_dist.max(radius * 1.25),
    };

    let az = if azimuth_deg.is_finite() {
        azimuth_deg.to_radians()
    } else {
        0.0
    };
    let el = if elevation_deg.is_finite() {
        elevation_deg.clamp(-80.0, 80.0).to_radians()
    } else {
        0.0
    };
    let horiz = distance * el.cos();
    let eye = [
        center[0] + horiz * az.sin(),
        center[1] + distance * el.sin(),
        center[2] + horiz * az.cos(),
    ];
    let near = (distance * 0.01).clamp(1e-3, 0.5);
    let far = (distance * 10.0 + radius * 4.0).max(near + 10.0);

    LookdevCameraFrame {
        azimuth_deg,
        elevation_deg: el.to_degrees(),
        eye,
        target: center,
        up: [0.0, 1.0, 0.0],
        fov_y_deg: clamped_fov,
        distance,
        near,
        far,
    }
}

fn normalize3_f32(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len2 = f64::from(v[0]).powi(2) + f64::from(v[1]).powi(2) + f64::from(v[2]).powi(2);
    if len2.is_finite() && len2 > 1e-16 {
        let inv = (1.0 / len2.sqrt()) as f32;
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

fn cross3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn oriented_area_light(
    name: &str,
    pos: [f32; 3],
    target: [f32; 3],
    half_extents: [f32; 2],
    color_linear: [f32; 3],
    intensity: f32,
) -> AreaLightSpec {
    let dir = normalize3_f32(
        [target[0] - pos[0], target[1] - pos[1], target[2] - pos[2]],
        [0.0, 0.0, -1.0],
    );
    let world_up = if dir[1].abs() > 0.92 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u_axis = normalize3_f32(cross3_f32(world_up, dir), [1.0, 0.0, 0.0]);
    let v_axis = normalize3_f32(cross3_f32(dir, u_axis), [0.0, 1.0, 0.0]);
    AreaLightSpec {
        name: name.to_owned(),
        center: pos,
        u_axis,
        v_axis,
        half_extents: [half_extents[0].max(0.05), half_extents[1].max(0.05)],
        color_linear,
        intensity: intensity.max(0.0),
    }
}

fn build_studio_lighting(
    preset: LookdevLightingPreset,
    background_srgb: Option<[u8; 3]>,
    exposure_ev: f32,
    center: [f64; 3],
    radius: f64,
) -> StudioLightingSpec {
    let scale = radius.max(0.4) as f32;
    let c = [center[0] as f32, center[1] as f32, center[2] as f32];
    let at = |dx: f32, dy: f32, dz: f32| [c[0] + dx * scale, c[1] + dy * scale, c[2] + dz * scale];

    let (key_col, key_int, fill_col, fill_int, rim_col, rim_int, top, mid, bot, bounce) =
        match preset {
            LookdevLightingPreset::NeutralStudio => (
                [1.0, 0.98, 0.95],
                7.5,
                [0.92, 0.96, 1.0],
                3.4,
                [0.98, 0.99, 1.0],
                4.2,
                [189, 186, 184],
                [205, 204, 202],
                [213, 212, 210],
                [0.62, 0.61, 0.60],
            ),
            LookdevLightingPreset::WarmKeyCoolFill => (
                [1.0, 0.88, 0.74],
                8.8,
                [0.72, 0.86, 1.0],
                3.6,
                [0.95, 0.97, 1.0],
                4.8,
                [162, 166, 174],
                [182, 184, 190],
                [196, 196, 200],
                [0.52, 0.54, 0.58],
            ),
            LookdevLightingPreset::HighContrastRim => (
                [1.0, 0.96, 0.90],
                9.5,
                [0.70, 0.78, 0.95],
                1.6,
                [0.96, 0.98, 1.0],
                8.5,
                [26, 28, 34],
                [34, 36, 42],
                [42, 44, 50],
                [0.14, 0.15, 0.17],
            ),
            LookdevLightingPreset::ClayTurntable => (
                [1.0, 0.99, 0.97],
                6.5,
                [0.96, 0.97, 1.0],
                4.4,
                [1.0, 1.0, 1.0],
                3.5,
                [212, 212, 214],
                [224, 224, 226],
                [232, 232, 234],
                [0.70, 0.70, 0.70],
            ),
        };

    let (backdrop_top_srgb, backdrop_mid_srgb, backdrop_bot_srgb) = match background_srgb {
        Some(bg) => (bg, bg, bg),
        None => (top, mid, bot),
    };

    // Scale-invariant softboxes: both offsets and extents scale by `scale`,
    // keeping solid angle and surface irradiance constant across mesh sizes.
    let area_lights = vec![
        oriented_area_light(
            "lookdev_key",
            at(-1.8, 1.8, 2.6),
            c,
            [1.05 * scale, 1.05 * scale],
            key_col,
            key_int,
        ),
        oriented_area_light(
            "lookdev_fill",
            at(2.1, 0.9, 2.3),
            c,
            [1.25 * scale, 1.15 * scale],
            fill_col,
            fill_int,
        ),
        oriented_area_light(
            "lookdev_rim",
            at(0.4, 2.0, -2.7),
            c,
            [1.15 * scale, 0.85 * scale],
            rim_col,
            rim_int,
        ),
    ];

    StudioLightingSpec {
        area_lights,
        backdrop_top_srgb,
        backdrop_mid_srgb,
        backdrop_bot_srgb,
        floor_bounce_linear: bounce,
        exposure_ev,
    }
}

fn material_to_spec(mat: &LookdevMaterial) -> MaterialSpec {
    let base_color_linear = [
        if mat.base_color_linear[0].is_finite() {
            mat.base_color_linear[0].clamp(0.01, 1.0)
        } else {
            0.54
        },
        if mat.base_color_linear[1].is_finite() {
            mat.base_color_linear[1].clamp(0.01, 1.0)
        } else {
            0.38
        },
        if mat.base_color_linear[2].is_finite() {
            mat.base_color_linear[2].clamp(0.01, 1.0)
        } else {
            0.30
        },
    ];
    let roughness = if mat.roughness.is_finite() {
        mat.roughness.clamp(0.04, 1.0)
    } else {
        0.48
    };
    let metallic = if mat.metallic.is_finite() {
        mat.metallic.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ior = if mat.ior.is_finite() {
        mat.ior.clamp(1.0, 2.6)
    } else {
        1.45
    };
    let coat_weight = if mat.coat_weight.is_finite() {
        mat.coat_weight.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let coat_roughness = if mat.coat_roughness.is_finite() {
        mat.coat_roughness.clamp(0.04, 1.0)
    } else {
        0.30
    };

    // Map skin roles to SkinSss and all other DCC submeshes to Cloth (double-sided in RtScene
    // and never skipped by PreparedRtScene::from_character_bundle).
    let is_skin = matches!(mat.role, Some(OpenMaterialRole::Skin));
    let kind = if is_skin {
        MaterialKind::SkinSss
    } else {
        MaterialKind::Cloth
    };

    MaterialSpec {
        name: if mat.name.is_empty() {
            "lookdev_mat".to_owned()
        } else {
            mat.name.clone()
        },
        kind,
        base_color_linear,
        roughness,
        metallic,
        ior,
        transmission: 0.0,
        sss_radius_m: if is_skin {
            [0.014, 0.006, 0.004]
        } else {
            [0.0; 3]
        },
        sss_weight: if is_skin { 0.35 } else { 0.0 },
        sheen: if matches!(mat.role, Some(OpenMaterialRole::Cloth)) {
            0.25
        } else {
            0.0
        },
        sheen_roughness: 0.45,
        coat_weight,
        coat_roughness,
        anisotropy: 0.0,
        albedo_tex: None,
        normal_tex: None,
        roughness_tex: None,
        sss_tex: None,
        alpha_tex: None,
    }
}

/// Converts a [`LookdevMeshInput`] and turntable angles into a validated [`BuiltLookdevBundle`].
pub fn build_lookdev_bundle(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    angles_deg: &[f64],
) -> Result<BuiltLookdevBundle, String> {
    config.validate()?;
    if angles_deg.is_empty() {
        return Err("at least one turntable angle is required".to_owned());
    }
    let (bmin, bmax) = mesh.compute_bounds()?;

    let mut materials = Vec::with_capacity(mesh.submeshes.len());
    let mut submeshes = Vec::with_capacity(mesh.submeshes.len());
    let mut valid_triangles = 0_usize;

    for (si, src) in mesh.submeshes.iter().enumerate() {
        let v_count = src.positions.len();
        if v_count < 3 || src.indices.is_empty() {
            continue;
        }
        let mut clean_positions = Vec::with_capacity(v_count);
        for &p in &src.positions {
            if p.iter().all(|v| v.is_finite()) {
                clean_positions.push(p);
            } else {
                clean_positions.push([0.0, 0.0, 0.0]);
            }
        }

        let mut clean_indices = Vec::with_capacity(src.indices.len());
        for &[a, b, c] in &src.indices {
            if (a as usize) >= v_count || (b as usize) >= v_count || (c as usize) >= v_count {
                continue;
            }
            if a == b || b == c || c == a {
                continue;
            }
            let p0 = clean_positions[a as usize];
            let p1 = clean_positions[b as usize];
            let p2 = clean_positions[c as usize];
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let cr = cross3_f32(e1, e2);
            let area2 =
                f64::from(cr[0]).powi(2) + f64::from(cr[1]).powi(2) + f64::from(cr[2]).powi(2);
            if !area2.is_finite() || area2 <= 1e-18 {
                continue;
            }
            clean_indices.push([a, b, c]);
        }
        if clean_indices.is_empty() {
            continue;
        }
        valid_triangles += clean_indices.len();

        let clean_normals = if src.normals.len() == v_count {
            let mut nrms = Vec::with_capacity(v_count);
            let fallback = compute_vertex_normals(&clean_positions, &clean_indices);
            for (vi, &n) in src.normals.iter().enumerate() {
                nrms.push(normalize3_f32(n, fallback[vi]));
            }
            nrms
        } else {
            compute_vertex_normals(&clean_positions, &clean_indices)
        };

        let clean_uvs = if src.uvs.len() == v_count {
            src.uvs
                .iter()
                .map(|&uv| {
                    if uv[0].is_finite() && uv[1].is_finite() {
                        uv
                    } else {
                        [0.5, 0.5]
                    }
                })
                .collect()
        } else {
            vec![[0.5, 0.5]; v_count]
        };

        let mat_id = materials.len() as u32;
        materials.push(material_to_spec(&src.material));

        let is_skin = matches!(src.material.role, Some(OpenMaterialRole::Skin));
        submeshes.push(SubMesh {
            name: if src.name.is_empty() {
                format!("submesh_{si}")
            } else {
                src.name.clone()
            },
            material_id: mat_id,
            atlas_region: if is_skin {
                AtlasRegionId::BodySkin
            } else {
                AtlasRegionId::CamisoleTop
            },
            physics_role: PhysicsRole::RigidCollider,
            layer_id: 0,
            sss_group_id: u32::from(is_skin),
            positions: clean_positions,
            normals: clean_normals,
            uvs: clean_uvs,
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; v_count],
            indices: clean_indices,
            skin_indices: vec![[0, 0, 0, 0]; v_count],
            skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
            pin_weights: vec![1.0; v_count],
            seam_edges: Vec::new(),
            tet_elements: Vec::new(),
        });
    }

    if submeshes.is_empty() || valid_triangles == 0 {
        return Err(format!(
            "lookdev mesh `{}` contains zero valid non-degenerate triangles",
            mesh.name
        ));
    }

    let skeleton = SkeletonAsset {
        bones: vec![BoneSpec {
            name: "root".to_owned(),
            parent: None,
            rest_local_pos: [0.0, 0.0, 0.0],
            rest_local_rot: [0.0, 0.0, 0.0, 1.0],
            length: 1.0,
            swing_limit_rad: [1.0, 1.0],
            twist_limit_rad: [-0.5, 0.5],
            hinge_axis: None,
            mass_kg: 1.0,
        }],
    };

    let mut camera_frames = Vec::with_capacity(angles_deg.len());
    let mut panels = Vec::with_capacity(angles_deg.len());

    for (idx, &azimuth) in angles_deg.iter().enumerate() {
        let frame = frame_camera_for_config(bmin, bmax, azimuth, config);
        panels.push(PanelSpec {
            panel_index: idx as u32,
            viewport_px: [(idx as u32) * config.width, 0, config.width, config.height],
            camera: frame.to_camera_spec(),
            pose: PoseSpec {
                name: mesh
                    .pose_label
                    .clone()
                    .unwrap_or_else(|| format!("angle_{idx}")),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: [0.0, 0.0, 0.0, 1.0],
                bone_targets: Vec::new(),
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ForwardOverClavicles,
        });
        camera_frames.push(frame);
    }

    let center = camera_frames[0].target;
    let hx = 0.5 * (f64::from(bmax[0]) - f64::from(bmin[0])).abs();
    let hy = 0.5 * (f64::from(bmax[1]) - f64::from(bmin[1])).abs();
    let hz = 0.5 * (f64::from(bmax[2]) - f64::from(bmin[2])).abs();
    let radius = (hx * hx + hy * hy + hz * hz).sqrt().max(0.05);

    let lighting = build_studio_lighting(
        config.lighting_preset,
        config.background_srgb,
        config.exposure_ev,
        center,
        radius,
    );

    let bundle = CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: if mesh.name.is_empty() {
            "dcc_lookdev".to_owned()
        } else {
            mesh.name.clone()
        },
        skeleton,
        colliders: Vec::new(),
        submeshes,
        hair: HairStrandSet::default(),
        materials,
        textures: Vec::new(),
        turnaround: TurnaroundRig { panels, lighting },
        settled_panels: Vec::new(),
    };

    bundle
        .validate()
        .map_err(|e| format!("failed to validate constructed lookdev CharacterBundle: {e}"))?;

    Ok(BuiltLookdevBundle {
        bundle,
        cameras: camera_frames,
        bounds_min: bmin,
        bounds_max: bmax,
        triangle_count: valid_triangles,
    })
}

fn make_dcc_rt_config(
    config: &LookdevTurnaroundConfig,
    width: u32,
    height: u32,
    panel_index: u32,
    backend: RenderBackend,
    seed_offset: u32,
) -> DccRenderConfig {
    DccRenderConfig {
        width,
        height,
        spp: config.spp.max(1),
        max_bounces: config.max_depth.clamp(1, 16),
        seed: (config.seed as u32).wrapping_add(seed_offset),
        exposure_scale: 1.0,
        exposure_ev: config.exposure_ev,
        white_balance_temp_k: 6500.0,
        white_balance_tint: 0.0,
        backend,
        rt_backend: RayTracingBackend::Auto,
        cpu_rt_backend: CpuRtBackend::Auto,
        // Pure-Rust Khronos PBR Neutral display transform requires no external OCIO runtime.
        color_pipeline: ColorPipeline::Khronos,
        denoise: config.denoise,
        denoiser_mode: if config.denoise {
            DenoiserMode::ATrous
        } else {
            DenoiserMode::None
        },
        output_aovs: false,
        focal_mm: None,
        sensor_width_mm: None,
        f_stop: Some(0.0),
        focus_distance_m: None,
        cam_eye: None,
        cam_target: None,
        panel_index,
        include_hair: false,
        usd_backend: None,
    }
}

fn make_studio_render_config(
    config: &LookdevTurnaroundConfig,
    width: u32,
    panels: Vec<u32>,
    crop: Option<CropRect>,
) -> StudioRenderConfig {
    let tile_size = config.width.max(config.height).clamp(64, 256);
    StudioRenderConfig {
        width,
        height: config.height,
        spp: config.spp,
        min_spp: config.spp.clamp(1, 4),
        variance_threshold: 0.0,
        max_depth: config.max_depth.clamp(1, 16),
        sss_max_steps: 16,
        tile_size,
        halo_px: if config.denoise { 8 } else { 0 },
        denoise: config.denoise,
        tonemap: config.tonemap,
        seed: config.seed,
        num_threads: config.num_threads,
        panels,
        tile_dir: None,
        resume: false,
        crop,
    }
}

fn validate_sheet_dimensions(
    panel_width: u32,
    panel_height: u32,
    panel_count: u32,
) -> Result<u32, String> {
    if panel_count == 0 || panel_count > MAX_LOOKDEV_TURNTABLE_FRAMES {
        return Err(format!(
            "turnaround sheet panel count {panel_count} out of bounds (1..={MAX_LOOKDEV_TURNTABLE_FRAMES})"
        ));
    }
    let total_width = panel_width
        .checked_mul(panel_count)
        .ok_or_else(|| "turnaround sheet width overflow".to_owned())?;
    if total_width == 0 || total_width > MAX_LOOKDEV_SHEET_WIDTH {
        return Err(format!(
            "turnaround sheet width {total_width} exceeds limit ({MAX_LOOKDEV_SHEET_WIDTH})"
        ));
    }
    let total_pixels = u64::from(total_width)
        .checked_mul(u64::from(panel_height))
        .ok_or_else(|| "turnaround sheet pixel count overflow".to_owned())?;
    if total_pixels > MAX_LOOKDEV_SHEET_PIXELS {
        return Err(format!(
            "turnaround sheet pixel count {total_pixels} exceeds limit ({MAX_LOOKDEV_SHEET_PIXELS})"
        ));
    }
    Ok(total_width)
}

// A bare mesh is a self-contained snapshot. A live session can additionally
// verify its complete input set after a slow render and before each rename.
enum RenderOrigin<'a> {
    Snapshot(Option<&'a Path>),
    Session(&'a mut DccStageSession),
}

impl RenderOrigin<'_> {
    fn check_target(&self, output: &Path) -> Result<(), String> {
        match self {
            Self::Snapshot(None) => Ok(()),
            Self::Snapshot(Some(source)) => reject_source_alias(source, output),
            Self::Session(stage) => stage.check_output_path(output),
        }
    }

    fn before_publish(&mut self, output: &Path) -> Result<(), String> {
        match self {
            Self::Session(stage) => stage.before_output_publish(output),
            Self::Snapshot(_) => self.check_target(output),
        }
    }
}

#[cfg(test)]
type StagedPngProbe = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    static STAGED_PNG_PROBE: std::cell::Cell<Option<StagedPngProbe>> = const { std::cell::Cell::new(None) };
}

fn with_safe_staged_png_output<T>(
    out_png: &Path,
    label: &str,
    origin: &mut RenderOrigin<'_>,
    render_fn: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    validate_safe_write_target(out_png, label)?;
    let tmp = next_staging_sibling_path(out_png, ".png");
    if fs::symlink_metadata(&tmp).is_ok() {
        return Err(format!(
            "staging {label} output path already exists: {}",
            tmp.display()
        ));
    }
    match render_fn(&tmp) {
        Ok(val) => {
            let publish = (|| -> Result<(), String> {
                validate_safe_write_target(out_png, label)?;
                let tmp_meta = fs::symlink_metadata(&tmp)
                    .map_err(|e| format!("missing staged {label} output {}: {e}", tmp.display()))?;
                if tmp_meta.file_type().is_symlink() || !tmp_meta.is_file() {
                    return Err(format!(
                        "staged {label} output {} is not a regular file",
                        tmp.display()
                    ));
                }
                #[cfg(test)]
                if let Some(probe) = STAGED_PNG_PROBE.take() {
                    probe(&tmp);
                }
                origin.before_publish(out_png)?;
                fs::rename(&tmp, out_png).map_err(|e| {
                    format!(
                        "failed to publish {label} PNG to {}: {e}",
                        out_png.display()
                    )
                })
            })();
            if let Err(err) = publish {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
            Ok(val)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn render_bundle_panel_to_png(
    bundle: &CharacterBundle,
    panel_index: u32,
    panel_count: u32,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
    origin: &mut RenderOrigin<'_>,
) -> Result<(String, Option<String>), String> {
    with_safe_staged_png_output(out_png, "lookdev output", origin, |staged_png| {
        render_bundle_panel_to_staged_png(bundle, panel_index, panel_count, config, staged_png)
    })
}

fn render_bundle_panel_to_staged_png(
    bundle: &CharacterBundle,
    panel_index: u32,
    panel_count: u32,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
) -> Result<(String, Option<String>), String> {
    match config.backend {
        LookdevBackendPreference::Auto | LookdevBackendPreference::StudioTiledCpu => {
            let full_w = config
                .width
                .checked_mul(panel_count.max(1))
                .ok_or_else(|| "lookdev canvas width overflow".to_owned())?;
            let crop = if panel_count > 1 {
                Some(CropRect {
                    x: panel_index * config.width,
                    y: 0,
                    width: config.width,
                    height: config.height,
                })
            } else {
                None
            };
            let studio_cfg = make_studio_render_config(config, full_w, vec![panel_index], crop);
            render_turnaround_to_png(bundle, out_png, &studio_cfg)
                .map_err(|e| format!("studio-render tiled CPU failed: {e}"))?;
            Ok(("studio-render/tiled-cpu".to_owned(), None))
        }
        LookdevBackendPreference::RtCpu => {
            let rt_cfg = make_dcc_rt_config(
                config,
                config.width,
                config.height,
                panel_index,
                RenderBackend::Cpu,
                panel_index,
            );
            let out = render_bundle_rt_to_outputs(
                bundle,
                &bundle.name,
                Some(out_png),
                None,
                None,
                &rt_cfg,
            )
            .map_err(|e| format!("studio-render RT CPU failed: {e}"))?;
            Ok((format!("studio-render/rt-cpu ({})", out.adapter_name), None))
        }
        LookdevBackendPreference::RtGpuWithFallback => {
            let gpu_cfg = make_dcc_rt_config(
                config,
                config.width,
                config.height,
                panel_index,
                RenderBackend::Gpu,
                panel_index,
            );
            match render_bundle_rt_to_outputs(
                bundle,
                &bundle.name,
                Some(out_png),
                None,
                None,
                &gpu_cfg,
            ) {
                Ok(out) => Ok((format!("studio-render/rt-gpu ({})", out.adapter_name), None)),
                Err(gpu_err) => {
                    let cpu_cfg = make_dcc_rt_config(
                        config,
                        config.width,
                        config.height,
                        panel_index,
                        RenderBackend::Cpu,
                        panel_index,
                    );
                    match render_bundle_rt_to_outputs(
                        bundle,
                        &bundle.name,
                        Some(out_png),
                        None,
                        None,
                        &cpu_cfg,
                    ) {
                        Ok(out) => Ok((
                            format!("studio-render/rt-cpu ({})", out.adapter_name),
                            Some(format!("GPU unavailable ({gpu_err}); fell back to RT CPU")),
                        )),
                        Err(cpu_err) => {
                            let mut tiled_fallback = config.clone();
                            tiled_fallback.backend = LookdevBackendPreference::StudioTiledCpu;
                            let (backend_label, _) = render_bundle_panel_to_staged_png(
                                bundle,
                                panel_index,
                                panel_count,
                                &tiled_fallback,
                                out_png,
                            )?;
                            Ok((
                                backend_label,
                                Some(format!(
                                    "GPU ({gpu_err}) and RT CPU ({cpu_err}) unavailable; fell back to tiled CPU"
                                )),
                            ))
                        }
                    }
                }
            }
        }
    }
}

/// Renders a single headless lookdev PNG from posed/skinned [`LookdevMeshInput`].
pub fn render_lookdev_png(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
) -> Result<LookdevFrameResult, String> {
    render_frame(mesh, config, out_png, RenderOrigin::Snapshot(None))
}

fn render_frame(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
    mut origin: RenderOrigin<'_>,
) -> Result<LookdevFrameResult, String> {
    let t0 = Instant::now();
    config.validate()?;
    validate_safe_write_target(out_png, "lookdev output")?;
    origin.check_target(out_png)?;
    let angles = config.effective_angles();
    let angle = angles[0];
    let built = build_lookdev_bundle(mesh, config, &[angle])?;
    let (active_backend, fallback_reason) =
        render_bundle_panel_to_png(&built.bundle, 0, 1, config, out_png, &mut origin)?;
    let verification = verify_rendered_png(out_png)?;
    if verification.width != config.width || verification.height != config.height {
        return Err(format!(
            "rendered PNG dimensions {}x{} do not match requested {}x{}",
            verification.width, verification.height, config.width, config.height
        ));
    }
    Ok(LookdevFrameResult {
        path: out_png.to_path_buf(),
        azimuth_deg: angle,
        camera: built.cameras[0],
        verification,
        active_backend,
        fallback_reason,
        triangle_count: built.triangle_count,
        wall_ms: t0.elapsed().as_secs_f64() * 1e3,
    })
}

fn render_turnaround_sheet_to_staged_png(
    bundle: &CharacterBundle,
    config: &LookdevTurnaroundConfig,
    total_width: u32,
    staged_png: &Path,
) -> Result<(String, Option<String>), String> {
    match config.backend {
        LookdevBackendPreference::Auto | LookdevBackendPreference::StudioTiledCpu => {
            let studio_cfg = make_studio_render_config(config, total_width, Vec::new(), None);
            render_turnaround_to_png(bundle, staged_png, &studio_cfg)
                .map_err(|e| format!("studio-render turnaround sheet failed: {e}"))?;
            Ok(("studio-render/tiled-cpu".to_owned(), None))
        }
        LookdevBackendPreference::RtCpu => {
            let rt_cfg =
                make_dcc_rt_config(config, total_width, config.height, 0, RenderBackend::Cpu, 0);
            let summary = render_bundle_turnaround_rt(bundle, staged_png, &rt_cfg)
                .map_err(|e| format!("studio-render RT CPU turnaround failed: {e}"))?;
            let adapter = summary
                .panel_outputs
                .first()
                .map_or("cpu", |o| o.adapter_name.as_str());
            Ok((format!("studio-render/rt-cpu ({adapter})"), None))
        }
        LookdevBackendPreference::RtGpuWithFallback => {
            let gpu_cfg =
                make_dcc_rt_config(config, total_width, config.height, 0, RenderBackend::Gpu, 0);
            match render_bundle_turnaround_rt(bundle, staged_png, &gpu_cfg) {
                Ok(summary) => {
                    let adapter = summary
                        .panel_outputs
                        .first()
                        .map_or("gpu", |o| o.adapter_name.as_str());
                    Ok((format!("studio-render/rt-gpu ({adapter})"), None))
                }
                Err(gpu_err) => {
                    let cpu_cfg = make_dcc_rt_config(
                        config,
                        total_width,
                        config.height,
                        0,
                        RenderBackend::Cpu,
                        0,
                    );
                    let summary = render_bundle_turnaround_rt(bundle, staged_png, &cpu_cfg)
                        .map_err(|e| {
                            format!(
                                "studio-render RT GPU ({gpu_err}) and CPU fallback ({e}) failed"
                            )
                        })?;
                    let adapter = summary
                        .panel_outputs
                        .first()
                        .map_or("cpu", |o| o.adapter_name.as_str());
                    Ok((
                        format!("studio-render/rt-cpu ({adapter})"),
                        Some(format!("GPU unavailable ({gpu_err}); fell back to RT CPU")),
                    ))
                }
            }
        }
    }
}

/// Renders a stitched multi-panel turnaround PNG sheet (`panel_count * width` by `height`).
pub fn render_lookdev_turnaround_sheet(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
) -> Result<LookdevTurnaroundSheetResult, String> {
    let t0 = Instant::now();
    config.validate()?;
    let angles = config.effective_angles();
    let panel_count = angles.len() as u32;
    let total_width = validate_sheet_dimensions(config.width, config.height, panel_count)?;
    validate_safe_write_target(out_png, "turnaround sheet")?;
    let built = build_lookdev_bundle(mesh, config, &angles)?;
    let bundle = &built.bundle;
    let triangle_count = built.triangle_count;

    let (active_backend, fallback_reason) = with_safe_staged_png_output(
        out_png,
        "turnaround sheet",
        &mut RenderOrigin::Snapshot(None),
        |staged_png| render_turnaround_sheet_to_staged_png(bundle, config, total_width, staged_png),
    )?;

    let verification = verify_rendered_png(out_png)?;
    if verification.width != total_width || verification.height != config.height {
        return Err(format!(
            "turnaround sheet dimensions {}x{} do not match expected {}x{}",
            verification.width, verification.height, total_width, config.height
        ));
    }

    Ok(LookdevTurnaroundSheetResult {
        path: out_png.to_path_buf(),
        panel_angles_deg: angles,
        panel_width: config.width,
        panel_height: config.height,
        verification,
        active_backend,
        fallback_reason,
        triangle_count,
        wall_ms: t0.elapsed().as_secs_f64() * 1e3,
    })
}

fn stitch_rendered_frames_to_sheet(
    frames: &[LookdevFrameResult],
    config: &LookdevTurnaroundConfig,
    sheet_path: &Path,
    active_backend: &str,
    fallback_reason: Option<String>,
    triangle_count: usize,
    origin: &mut RenderOrigin<'_>,
) -> Result<LookdevTurnaroundSheetResult, String> {
    let t0 = Instant::now();
    let panel_count =
        u32::try_from(frames.len()).map_err(|_| "turnaround panel count overflow".to_owned())?;
    let total_width = validate_sheet_dimensions(config.width, config.height, panel_count)?;
    let panel_w = config.width as usize;
    let panel_h = config.height as usize;
    let total_w = total_width as usize;
    let out_ch = 4_usize;
    let mut sheet_rgba = vec![0_u8; total_w * panel_h * out_ch];
    let mut panel_angles_deg = Vec::with_capacity(frames.len());

    for (idx, frame) in frames.iter().enumerate() {
        let raw =
            read_regular_file_capped(&frame.path, MAX_LOOKDEV_PNG_BYTES, "turnaround frame PNG")?;
        if sha256_hex(&raw) != frame.verification.png_sha256 {
            return Err(format!(
                "turnaround frame {} changed before stitching",
                frame.path.display()
            ));
        }
        let img = decode_png(&raw, &DecodeLimits::standard_4k()).map_err(|e| {
            format!(
                "failed to decode rendered frame {} for sheet stitching: {e}",
                frame.path.display()
            )
        })?;
        if img.width != config.width || img.height != config.height || img.channels < 3 {
            return Err(format!(
                "frame {idx} has incompatible layout {}x{} ch={} for {}x{} sheet",
                img.width, img.height, img.channels, config.width, config.height
            ));
        }
        let src_ch = img.channels as usize;
        let dst_x_off = idx * panel_w;
        for y in 0..panel_h {
            for x in 0..panel_w {
                let src = (y * panel_w + x) * src_ch;
                let dst = (y * total_w + dst_x_off + x) * out_ch;
                sheet_rgba[dst] = img.data[src];
                sheet_rgba[dst + 1] = img.data[src + 1];
                sheet_rgba[dst + 2] = img.data[src + 2];
                sheet_rgba[dst + 3] = if src_ch >= 4 { img.data[src + 3] } else { 255 };
            }
        }
        panel_angles_deg.push(frame.azimuth_deg);
    }

    let sheet_img = Image::new(
        total_width,
        config.height,
        4,
        SampleFormat::U8,
        ColorTag::Srgb,
        sheet_rgba,
    )
    .map_err(|e| format!("failed to construct stitched turnaround image: {e}"))?;
    let encoded = encode_png(&sheet_img)
        .map_err(|e| format!("failed to encode stitched turnaround sheet PNG: {e}"))?;
    write_safe_file_checked(sheet_path, &encoded, "turnaround sheet", || {
        for frame in frames {
            reject_source_alias(&frame.path, sheet_path)?;
        }
        origin.before_publish(sheet_path)
    })?;
    let verification = verify_rendered_png(sheet_path)?;
    if verification.width != total_width || verification.height != config.height {
        return Err(format!(
            "turnaround sheet dimensions {}x{} do not match expected {}x{}",
            verification.width, verification.height, total_width, config.height
        ));
    }

    Ok(LookdevTurnaroundSheetResult {
        path: sheet_path.to_path_buf(),
        panel_angles_deg,
        panel_width: config.width,
        panel_height: config.height,
        verification,
        active_backend: active_backend.to_owned(),
        fallback_reason,
        triangle_count,
        wall_ms: t0.elapsed().as_secs_f64() * 1e3,
    })
}

/// Renders a multi-angle turnaround PNG sequence (`frame_000.png`, `frame_001.png`, ...)
/// into `out_dir`, plus an optional stitched `turnaround_sheet.png` assembled from the
/// already-rendered frames without re-rendering.
pub fn render_lookdev_turnaround(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    out_dir: &Path,
) -> Result<LookdevTurnaroundResult, String> {
    render_sequence(mesh, config, out_dir, RenderOrigin::Snapshot(None))
}

fn render_sequence(
    mesh: &LookdevMeshInput,
    config: &LookdevTurnaroundConfig,
    out_dir: &Path,
    mut origin: RenderOrigin<'_>,
) -> Result<LookdevTurnaroundResult, String> {
    let t_total = Instant::now();
    config.validate()?;
    let angles = config.effective_angles();
    let panel_count = angles.len() as u32;
    let sheet_path = if config.emit_stitched_sheet {
        let _ = validate_sheet_dimensions(config.width, config.height, panel_count)?;
        Some(
            config
                .output_png
                .clone()
                .unwrap_or_else(|| out_dir.join("turnaround_sheet.png")),
        )
    } else {
        None
    };

    ensure_safe_dir(out_dir, "turnaround")?;
    if let Some(sheet) = &sheet_path {
        validate_safe_write_target(sheet, "turnaround sheet")?;
        origin.check_target(sheet)?;
    }
    for idx in 0..angles.len() {
        let frame_path = out_dir.join(format!("frame_{idx:03}.png"));
        validate_safe_write_target(&frame_path, "turnaround frame")?;
        origin.check_target(&frame_path)?;
        if let Some(sheet) = &sheet_path {
            reject_source_alias(&frame_path, sheet)?;
        }
    }

    let built = build_lookdev_bundle(mesh, config, &angles)?;

    let mut frames = Vec::with_capacity(angles.len());
    let mut last_backend = String::new();
    let mut last_fallback: Option<String> = None;

    // Existing sequence semantics are frame by frame. A later revision
    // invalidates pending frames and the sheet, leaving published frames.
    for (idx, (&angle, &camera)) in angles.iter().zip(built.cameras.iter()).enumerate() {
        let t_frame = Instant::now();
        let frame_path = out_dir.join(format!("frame_{idx:03}.png"));
        let (backend, fallback) = render_bundle_panel_to_png(
            &built.bundle,
            idx as u32,
            panel_count,
            config,
            &frame_path,
            &mut origin,
        )?;
        let verification = verify_rendered_png(&frame_path)?;
        if verification.width != config.width || verification.height != config.height {
            return Err(format!(
                "frame {idx} dimensions {}x{} do not match requested {}x{}",
                verification.width, verification.height, config.width, config.height
            ));
        }
        last_backend = backend.clone();
        if fallback.is_some() {
            last_fallback = fallback.clone();
        }
        frames.push(LookdevFrameResult {
            path: frame_path,
            azimuth_deg: angle,
            camera,
            verification,
            active_backend: backend,
            fallback_reason: fallback,
            triangle_count: built.triangle_count,
            wall_ms: t_frame.elapsed().as_secs_f64() * 1e3,
        });
    }

    let stitched_sheet = if let Some(sheet) = &sheet_path {
        Some(stitch_rendered_frames_to_sheet(
            &frames,
            config,
            sheet,
            &last_backend,
            last_fallback.clone(),
            built.triangle_count,
            &mut origin,
        )?)
    } else {
        None
    };

    Ok(LookdevTurnaroundResult {
        output_dir: out_dir.to_path_buf(),
        frames,
        stitched_sheet,
        bounds_min: built.bounds_min,
        bounds_max: built.bounds_max,
        active_backend: last_backend,
        fallback_reason: last_fallback,
        total_wall_ms: t_total.elapsed().as_secs_f64() * 1e3,
    })
}

/// Renders a single headless lookdev PNG directly from [`DccStageGeometry`].
pub fn render_stage_geometry_png(
    geom: &DccStageGeometry,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
) -> Result<LookdevFrameResult, String> {
    let input = LookdevMeshInput::from_stage_geometry(geom);
    render_frame(
        &input,
        config,
        out_png,
        RenderOrigin::Snapshot(geom.source_path.as_deref()),
    )
}

/// Renders a multi-angle turnaround PNG sequence directly from [`DccStageGeometry`].
pub fn render_stage_turnaround(
    geom: &DccStageGeometry,
    config: &LookdevTurnaroundConfig,
    out_dir: &Path,
) -> Result<LookdevTurnaroundResult, String> {
    let input = LookdevMeshInput::from_stage_geometry(geom);
    render_sequence(
        &input,
        config,
        out_dir,
        RenderOrigin::Snapshot(geom.source_path.as_deref()),
    )
}

pub(crate) fn render_active_turnaround(
    session: &mut DccStageSession,
    config: &LookdevTurnaroundConfig,
    out_dir: &Path,
) -> Result<LookdevTurnaroundResult, String> {
    let geometry = session
        .active_lookdev_geometry()
        .map_err(|e| e.to_string())?;
    let mesh = LookdevMeshInput::from_stage_geometry(&geometry);
    render_sequence(&mesh, config, out_dir, RenderOrigin::Session(session))
}

/// Renders a single headless lookdev PNG directly from an active [`DccStageSession`],
/// using `session.active_lookdev_geometry()` and `session.state.lookdev` camera settings.
pub fn render_stage_session_lookdev_png(
    session: &mut DccStageSession,
    out_png: &Path,
) -> Result<LookdevFrameResult, String> {
    let cfg = LookdevTurnaroundConfig::from_camera_state(&session.state.lookdev);
    render_active_frame(session, &cfg, out_png)
}

pub(crate) fn render_active_frame(
    session: &mut DccStageSession,
    config: &LookdevTurnaroundConfig,
    out_png: &Path,
) -> Result<LookdevFrameResult, String> {
    let geom = session
        .active_lookdev_geometry()
        .map_err(|e| format!("failed to extract active DCC stage geometry: {e}"))?;
    let mesh = LookdevMeshInput::from_stage_geometry(&geom);
    render_frame(&mesh, config, out_png, RenderOrigin::Session(session))
}

/// Decodes a rendered PNG from disk (regular non-symlink file, size-capped) and computes
/// real non-blank geometry verification stats and SHA-256 digests.
pub fn verify_rendered_png(path: &Path) -> Result<LookdevImageVerification, String> {
    let raw = read_regular_file_capped(path, MAX_LOOKDEV_PNG_BYTES, "rendered PNG")?;
    if raw.len() < 8 {
        return Err(format!(
            "rendered PNG {} is truncated ({} bytes)",
            path.display(),
            raw.len()
        ));
    }
    let png_sha256 = sha256_hex(&raw);
    let img = decode_png(&raw, &DecodeLimits::standard_4k())
        .map_err(|e| format!("failed to decode rendered PNG {}: {e}", path.display()))?;
    let w = img.width as usize;
    let h = img.height as usize;
    let ch = img.channels as usize;
    if w == 0 || h == 0 || ch < 3 {
        return Err(format!(
            "invalid decoded PNG {}: {w}x{h} channels={ch}",
            path.display()
        ));
    }
    let total_pixels = w
        .checked_mul(h)
        .ok_or_else(|| "decoded PNG pixel count overflow".to_owned())?;
    if img.data.len() < total_pixels * ch {
        return Err(format!(
            "decoded PNG {} buffer truncated: got {}, expected {}",
            path.display(),
            img.data.len(),
            total_pixels * ch
        ));
    }

    let pixel_sha256 = sha256_hex(&img.data);
    let px_rgb = |x: usize, y: usize| -> [u8; 3] {
        let off = (y * w + x) * ch;
        [img.data[off], img.data[off + 1], img.data[off + 2]]
    };

    // Estimate per-row backdrop from left/right image borders so vertical cyclorama gradients
    // are not mistaken for foreground geometry.
    let border_w = (w / 24).clamp(1, 4);
    let mut border_sum = [0_u64; 3];
    let mut border_cnt = 0_u64;
    let mut row_bg = vec![[0_i32; 3]; h];
    for (y, bg_slot) in row_bg.iter_mut().enumerate() {
        let mut r = 0_i32;
        let mut g = 0_i32;
        let mut b = 0_i32;
        let mut n = 0_i32;
        for x in 0..border_w {
            let left = px_rgb(x, y);
            r += i32::from(left[0]);
            g += i32::from(left[1]);
            b += i32::from(left[2]);
            n += 1;
            let right_x = w.saturating_sub(1 + x);
            if right_x >= border_w {
                let right = px_rgb(right_x, y);
                r += i32::from(right[0]);
                g += i32::from(right[1]);
                b += i32::from(right[2]);
                n += 1;
            }
        }
        let avg = [r / n.max(1), g / n.max(1), b / n.max(1)];
        *bg_slot = avg;
        border_sum[0] += avg[0].max(0) as u64;
        border_sum[1] += avg[1].max(0) as u64;
        border_sum[2] += avg[2].max(0) as u64;
        border_cnt += 1;
    }
    let border_backdrop_rgb = [
        (border_sum[0] / border_cnt.max(1)) as u8,
        (border_sum[1] / border_cnt.max(1)) as u8,
        (border_sum[2] / border_cnt.max(1)) as u8,
    ];

    let mut non_zero_rgb_pixels = 0_usize;
    let mut foreground_pixel_count = 0_usize;
    let mut luma_sum = 0.0_f64;
    let mut luma_sq_sum = 0.0_f64;
    let mut min_rgb = [255_u8; 3];
    let mut max_rgb = [0_u8; 3];
    let mut buckets: HashSet<u16> = HashSet::with_capacity(256);

    for (y, bg) in row_bg.iter().enumerate() {
        let bg_chroma = (bg[0] - bg[1])
            .abs()
            .max((bg[1] - bg[2]).abs())
            .max((bg[0] - bg[2]).abs());
        for x in 0..w {
            let rgb = px_rgb(x, y);
            if rgb[0] > 0 || rgb[1] > 0 || rgb[2] > 0 {
                non_zero_rgb_pixels += 1;
            }
            for c in 0..3 {
                min_rgb[c] = min_rgb[c].min(rgb[c]);
                max_rgb[c] = max_rgb[c].max(rgb[c]);
            }
            let luma = 0.2126 * f64::from(rgb[0])
                + 0.7152 * f64::from(rgb[1])
                + 0.0722 * f64::from(rgb[2]);
            luma_sum += luma;
            luma_sq_sum += luma * luma;

            let bucket = (u16::from(rgb[0] >> 4) << 8)
                | (u16::from(rgb[1] >> 4) << 4)
                | u16::from(rgb[2] >> 4);
            buckets.insert(bucket);

            let dr = (i32::from(rgb[0]) - bg[0]).abs();
            let dg = (i32::from(rgb[1]) - bg[1]).abs();
            let db = (i32::from(rgb[2]) - bg[2]).abs();
            let px_chroma = (i32::from(rgb[0]) - i32::from(rgb[1]))
                .abs()
                .max((i32::from(rgb[1]) - i32::from(rgb[2])).abs())
                .max((i32::from(rgb[0]) - i32::from(rgb[2])).abs());
            if (dr + dg + db) > 18 || (px_chroma - bg_chroma).abs() > 10 {
                foreground_pixel_count += 1;
            }
        }
    }

    let n_f = total_pixels as f64;
    let mean_luma = luma_sum / n_f;
    let variance = ((luma_sq_sum / n_f) - mean_luma * mean_luma).max(0.0);
    let luma_std_dev = variance.sqrt();
    let foreground_fraction = (foreground_pixel_count as f64) / n_f;
    let distinct_color_buckets = buckets.len();
    let min_fg_pixels = (total_pixels / 200).max(4);
    let is_non_blank = luma_std_dev > 1.0
        && foreground_pixel_count >= min_fg_pixels
        && distinct_color_buckets >= 4;

    Ok(LookdevImageVerification {
        path: path.to_path_buf(),
        width: img.width,
        height: img.height,
        channels: img.channels,
        file_bytes: raw.len() as u64,
        png_sha256,
        pixel_sha256,
        total_pixels,
        non_zero_rgb_pixels,
        foreground_pixel_count,
        foreground_fraction,
        mean_luma,
        luma_std_dev,
        min_rgb,
        max_rgb,
        border_backdrop_rgb,
        distinct_color_buckets,
        is_non_blank,
    })
}

/// Compares two rendered lookdev PNGs to quantify pose or turntable angle differences.
pub fn compare_rendered_pngs(path_a: &Path, path_b: &Path) -> Result<LookdevFrameDiff, String> {
    let raw_a = read_regular_file_capped(path_a, MAX_LOOKDEV_PNG_BYTES, "PNG")?;
    let raw_b = read_regular_file_capped(path_b, MAX_LOOKDEV_PNG_BYTES, "PNG")?;
    let img_a = decode_png(&raw_a, &DecodeLimits::standard_4k())
        .map_err(|e| format!("failed to decode PNG {}: {e}", path_a.display()))?;
    let img_b = decode_png(&raw_b, &DecodeLimits::standard_4k())
        .map_err(|e| format!("failed to decode PNG {}: {e}", path_b.display()))?;
    if img_a.width != img_b.width || img_a.height != img_b.height {
        return Err(format!(
            "cannot compare PNGs of different dimensions: {}x{} vs {}x{}",
            img_a.width, img_a.height, img_b.width, img_b.height
        ));
    }
    let ch_a = img_a.channels as usize;
    let ch_b = img_b.channels as usize;
    if ch_a < 3 || ch_b < 3 {
        return Err("cannot compare PNGs with fewer than 3 channels".to_owned());
    }
    let total_pixels = (img_a.width as usize) * (img_a.height as usize);
    let mut sum_diff = 0_u64;
    let mut max_diff = 0_u8;
    let mut changed_pixel_count = 0_usize;

    for i in 0..total_pixels {
        let oa = i * ch_a;
        let ob = i * ch_b;
        let dr = img_a.data[oa].abs_diff(img_b.data[ob]);
        let dg = img_a.data[oa + 1].abs_diff(img_b.data[ob + 1]);
        let db = img_a.data[oa + 2].abs_diff(img_b.data[ob + 2]);
        let m = dr.max(dg).max(db);
        max_diff = max_diff.max(m);
        sum_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
        if (u16::from(dr) + u16::from(dg) + u16::from(db)) > 12 {
            changed_pixel_count += 1;
        }
    }

    let mean_abs_diff_rgb = (sum_diff as f64) / ((total_pixels.max(1) * 3) as f64);
    let changed_pixel_fraction = (changed_pixel_count as f64) / (total_pixels.max(1) as f64);
    let pixel_sha256_equal = sha256_hex(&img_a.data) == sha256_hex(&img_b.data);

    Ok(LookdevFrameDiff {
        width: img_a.width,
        height: img_a.height,
        mean_abs_diff_rgb,
        max_abs_diff_rgb: max_diff,
        changed_pixel_count,
        changed_pixel_fraction,
        pixel_sha256_equal,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::dcc_stage::{Aabb3, DccGeometrySourceKind, DccLookdevMaterial};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "broadsword_dcc_lookdev_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn edit_after_render(path: PathBuf) {
        STAGED_PNG_PROBE.set(Some(Box::new(move |staged| {
            let png = verify_rendered_png(staged).unwrap();
            assert_eq!((png.width, png.height), (64, 64));
            fs::write(
                path,
                include_bytes!("../../../core/scene/tests/fixtures/usd/hierarchy.usda"),
            )
            .unwrap();
        })));
    }

    fn tracked_usd(folder: &Path) -> PathBuf {
        let source = folder.join("shot.usda");
        fs::write(
            &source,
            include_bytes!("../../../core/scene/tests/fixtures/usd/transforms.usda"),
        )
        .unwrap();
        source
    }

    #[test]
    fn stage_publication_rechecks_session_after_staging_a_real_png() {
        let dir = TestDir::new("source_revision");
        let source = tracked_usd(dir.path());
        let mut session = DccStageSession::new().unwrap();
        session
            .open_usd_stage(
                &source,
                Some(crate::dcc_stage::UsdBackendKind::PureRust),
                None,
            )
            .unwrap();
        session.state.lookdev.resolution = [64, 64];
        let output = dir.path().join("prior.png");
        fs::write(&output, b"prior frame").unwrap();
        edit_after_render(source);
        let result = render_stage_session_lookdev_png(&mut session, &output);
        assert!(
            STAGED_PNG_PROBE.take().is_none(),
            "no real render: {result:?}"
        );
        let error = result.unwrap_err();
        assert!(error.contains("changed"), "{error}");
        assert_eq!(fs::read(output).unwrap(), b"prior frame");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn stage_publication_checks_each_turnaround_frame_before_replacement() {
        let dir = TestDir::new("source_revision_turnaround");
        let source = tracked_usd(dir.path());
        let mut app = crate::DesktopStudioApp::new_cpu_preview();
        app.dcc_stage_inspect_usd(
            &source,
            Some(crate::dcc_stage::UsdBackendKind::PureRust),
            None,
        )
        .unwrap();
        let out = dir.path().join("frames");
        fs::create_dir(&out).unwrap();
        let second = out.join("frame_001.png");
        fs::write(&second, b"prior frame").unwrap();
        STAGED_PNG_PROBE.set(Some(Box::new(move |_| edit_after_render(source))));
        let config = LookdevTurnaroundConfig::single_angle(64, 64, 15.0).with_frame_count(3);
        let result = app.dcc_stage_render_turnaround(&out, Some(&config));
        assert!(
            STAGED_PNG_PROBE.take().is_none(),
            "no second frame: {result:?}"
        );
        let error = result.unwrap_err();
        assert!(error.contains("changed"), "{error}");
        verify_rendered_png(&out.join("frame_000.png")).unwrap();
        assert_eq!(fs::read(second).unwrap(), b"prior frame");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
        assert!(app.workspace.interactive.dcc.last_lookdev_png.is_none());
    }

    #[test]
    fn stage_publication_cannot_stitch_a_substituted_earlier_frame() {
        let dir = TestDir::new("sheet_source_revision");
        let source = tracked_usd(dir.path());
        let mut app = crate::DesktopStudioApp::new_cpu_preview();
        app.dcc_stage_inspect_usd(
            &source,
            Some(crate::dcc_stage::UsdBackendKind::PureRust),
            None,
        )
        .unwrap();
        let out = dir.path().join("frames");
        fs::create_dir(&out).unwrap();
        let sheet = out.join("turnaround_sheet.png");
        fs::write(&sheet, b"prior sheet").unwrap();
        let first = out.join("frame_000.png");
        STAGED_PNG_PROBE.set(Some(Box::new(move |_| {
            STAGED_PNG_PROBE.set(Some(Box::new(move |second| {
                let a = verify_rendered_png(&first).unwrap();
                let b = verify_rendered_png(second).unwrap();
                assert_ne!(a.pixel_sha256, b.pixel_sha256);
                fs::copy(second, first).unwrap();
            })));
        })));
        let mut config = LookdevTurnaroundConfig::single_angle(64, 64, 0.0);
        config.turntable_angles_deg.push(55.0);
        config.emit_stitched_sheet = true;
        let result = app.dcc_stage_render_turnaround(&out, Some(&config));
        assert!(
            STAGED_PNG_PROBE.take().is_none(),
            "no second frame: {result:?}"
        );
        let error = result.unwrap_err();
        assert!(
            error.contains("changed") && error.contains("frame_000.png"),
            "{error}"
        );
        assert_eq!(fs::read(sheet).unwrap(), b"prior sheet");
        assert_eq!(
            fs::read(out.join("frame_000.png")).unwrap(),
            fs::read(out.join("frame_001.png")).unwrap()
        );
        assert_eq!(fs::read_dir(out).unwrap().count(), 3);
    }

    /// Builds a clean closed box mesh (12 triangles) for deterministic geometry tests.
    fn append_box(
        positions: &mut Vec<[f32; 3]>,
        indices: &mut Vec<[u32; 3]>,
        min: [f32; 3],
        max: [f32; 3],
    ) {
        let base = positions.len() as u32;
        let corners = [
            [min[0], min[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], max[1], min[2]],
            [min[0], max[1], min[2]],
            [min[0], min[1], max[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [min[0], max[1], max[2]],
        ];
        positions.extend_from_slice(&corners);
        let tris = [
            [4, 5, 6],
            [4, 6, 7], // +Z
            [1, 0, 3],
            [1, 3, 2], // -Z
            [5, 1, 2],
            [5, 2, 6], // +X
            [0, 4, 7],
            [0, 7, 3], // -X
            [7, 6, 2],
            [7, 2, 3], // +Y
            [0, 1, 5],
            [0, 5, 4], // -Y
        ];
        for [a, b, c] in tris {
            indices.push([base + a, base + b, base + c]);
        }
    }

    /// Builds an asymmetric posed biped figure whose silhouette differs across pose & yaw angles.
    fn make_posed_biped_mesh(arm_raise_y: f32, stride_z: f32) -> LookdevMeshInput {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        // Torso (wider in X than Z so front 0° vs side 90° silhouettes differ sharply)
        append_box(
            &mut positions,
            &mut indices,
            [-0.24, 0.85, -0.11],
            [0.24, 1.42, 0.11],
        );
        // Head
        append_box(
            &mut positions,
            &mut indices,
            [-0.11, 1.44, -0.11],
            [0.11, 1.70, 0.13],
        );
        // Left & right legs with stride offset
        append_box(
            &mut positions,
            &mut indices,
            [-0.18, 0.0, -0.09 + stride_z],
            [-0.04, 0.85, 0.09 + stride_z],
        );
        append_box(
            &mut positions,
            &mut indices,
            [0.04, 0.0, -0.09 - stride_z],
            [0.18, 0.85, 0.09 - stride_z],
        );
        // Right arm raised asymmetrically
        append_box(
            &mut positions,
            &mut indices,
            [0.24, 1.15 + arm_raise_y, -0.07],
            [0.72, 1.32 + arm_raise_y, 0.09],
        );
        // Left arm down
        append_box(
            &mut positions,
            &mut indices,
            [-0.40, 0.72, -0.07],
            [-0.24, 1.35, 0.07],
        );

        LookdevMeshInput::from_single_mesh("posed_biped", positions, Vec::new(), indices)
            .with_pose_label(format!("arm={arm_raise_y:.2}_stride={stride_z:.2}"))
    }

    #[test]
    fn camera_framing_fits_offset_and_scaled_aabb() {
        let small =
            frame_camera_from_bounds([0.0, 0.0, 0.0], [1.0, 2.0, 1.0], 0.0, 10.0, 28.0, 1.0, 1.3);
        let big = frame_camera_from_bounds(
            [10.0, 5.0, -4.0],
            [12.0, 9.0, -2.0],
            90.0,
            10.0,
            28.0,
            1.0,
            1.3,
        );
        assert!((big.distance / small.distance - 2.0).abs() < 1e-4);
        assert!((big.target[0] - 11.0).abs() < 1e-6);
        assert!((big.target[1] - 7.0).abs() < 1e-6);
        assert!((big.target[2] + 3.0).abs() < 1e-6);
        assert!(
            big.eye[0] > big.target[0],
            "azimuth 90° should place eye at +X"
        );
    }

    #[test]
    fn build_character_bundle_repairs_normals_and_filters_degenerate_tris() {
        let mut mesh = make_posed_biped_mesh(0.0, 0.0);
        // Inject degenerate and out-of-range triangles; bundle builder must sanitize cleanly.
        mesh.submeshes[0].indices.push([0, 0, 1]);
        mesh.submeshes[0].indices.push([9999, 1, 2]);
        let cfg = LookdevTurnaroundConfig::fast_preview(96, 96, 2);
        let built = build_lookdev_bundle(&mesh, &cfg, &[0.0, 90.0]).expect("build bundle");
        built.bundle.validate().expect("bundle validates");
        assert_eq!(built.cameras.len(), 2);
        assert_eq!(built.triangle_count, 6 * 12);
        assert!(built.bounds_min[1] <= 0.01 && built.bounds_max[1] >= 1.69);
    }

    #[test]
    fn single_lookdev_png_renders_non_blank_and_reflects_pose() {
        let dir = TestDir::new("single_pose");
        let cfg = LookdevTurnaroundConfig::single_angle(128, 128, 15.0);
        let pose_a = make_posed_biped_mesh(0.0, 0.0);
        let pose_b = make_posed_biped_mesh(0.32, 0.28);

        let png_a = dir.path().join("pose_a.png");
        let png_b = dir.path().join("pose_b.png");
        let res_a = render_lookdev_png(&pose_a, &cfg, &png_a).expect("render pose A");
        let res_b = render_lookdev_png(&pose_b, &cfg, &png_b).expect("render pose B");

        assert!(
            res_a.verification.is_non_blank,
            "pose A blank: {:?}",
            res_a.verification
        );
        assert!(
            res_b.verification.is_non_blank,
            "pose B blank: {:?}",
            res_b.verification
        );
        assert_eq!(
            (res_a.verification.width, res_a.verification.height),
            (128, 128)
        );
        assert_eq!(res_a.verification.png_sha256.len(), 64);
        assert!(res_a.active_backend.contains("studio-render"));
        assert!(res_a.verification.foreground_fraction > 0.04);

        let diff = compare_rendered_pngs(&png_a, &png_b).expect("compare poses");
        assert!(
            !diff.pixel_sha256_equal,
            "distinct poses rendered identical pixels"
        );
        assert!(
            diff.changed_pixel_fraction > 0.01,
            "expected pose change in rendered pixels, got {diff:?}"
        );
    }

    #[test]
    fn turnaround_sequence_and_sheet_render_distinct_angles() {
        let dir = TestDir::new("turnaround");
        let mesh = make_posed_biped_mesh(0.22, 0.14);
        let mut cfg = LookdevTurnaroundConfig::fast_preview(96, 96, 4);
        cfg.emit_stitched_sheet = true;
        cfg.lighting_preset = LookdevLightingPreset::WarmKeyCoolFill;

        let res = render_lookdev_turnaround(&mesh, &cfg, dir.path()).expect("render turnaround");
        assert_eq!(res.frames.len(), 4);
        assert!(
            res.all_non_blank(),
            "expected all turnaround frames non-blank"
        );

        let sheet = res
            .stitched_sheet
            .as_ref()
            .expect("expected stitched turnaround sheet");
        assert_eq!(
            (sheet.verification.width, sheet.verification.height),
            (384, 96)
        );
        assert!(sheet.verification.is_non_blank);

        let diff_0_90 = compare_rendered_pngs(&res.frames[0].path, &res.frames[1].path)
            .expect("compare 0 vs 90");
        assert!(!diff_0_90.pixel_sha256_equal);
        assert!(
            diff_0_90.changed_pixel_fraction > 0.02,
            "expected distinct 0° vs 90° silhouettes: {diff_0_90:?}"
        );
    }

    #[test]
    fn rt_cpu_backend_renders_non_blank_png() {
        let dir = TestDir::new("rt_cpu");
        let mesh = make_posed_biped_mesh(0.15, 0.10);
        let mut cfg = LookdevTurnaroundConfig::single_angle(96, 96, 25.0);
        cfg.backend = LookdevBackendPreference::RtCpu;
        cfg.spp = 4;
        cfg.denoise = false;

        let png = dir.path().join("rt_cpu.png");
        let res = render_lookdev_png(&mesh, &cfg, &png).expect("render RT CPU");
        assert!(
            res.verification.is_non_blank,
            "RT CPU blank: {:?}",
            res.verification
        );
        assert!(res.active_backend.starts_with("studio-render/rt-cpu"));
        assert_eq!((res.verification.width, res.verification.height), (96, 96));
    }

    #[test]
    fn verify_rendered_png_rejects_blank_and_gradient_only_images() {
        let dir = TestDir::new("blank_reject");
        let write_test_png = |name: &str, data: Vec<u8>| -> PathBuf {
            let p = dir.path().join(name);
            let img = Image::new(64, 64, 4, SampleFormat::U8, ColorTag::Srgb, data).unwrap();
            fs::write(&p, encode_png(&img).unwrap()).unwrap();
            p
        };

        // 1. Solid black
        let black = write_test_png("black.png", vec![0_u8; 64 * 64 * 4]);
        assert!(!verify_rendered_png(&black).unwrap().is_non_blank);

        // 2. Solid mid-gray
        let mut gray_buf = vec![0_u8; 64 * 64 * 4];
        for px in gray_buf.as_chunks_mut::<4>().0 {
            *px = [190, 190, 190, 255];
        }
        let gray = write_test_png("gray.png", gray_buf);
        assert!(!verify_rendered_png(&gray).unwrap().is_non_blank);

        // 3. Empty vertical studio gradient with zero foreground geometry
        let mut grad_buf = vec![0_u8; 64 * 64 * 4];
        for y in 0..64 {
            let v = (188 + (y * 24) / 63) as u8;
            for x in 0..64 {
                let off = (y * 64 + x) * 4;
                grad_buf[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let grad = write_test_png("grad.png", grad_buf);
        let grad_ver = verify_rendered_png(&grad).unwrap();
        assert_eq!(grad_ver.foreground_pixel_count, 0);
        assert!(!grad_ver.is_non_blank);
    }

    #[test]
    fn stage_geometry_and_camera_state_integration() {
        let dir = TestDir::new("stage_integ");
        let raw = make_posed_biped_mesh(0.18, 0.12);
        let sub = &raw.submeshes[0];
        let bounds = Aabb3::from_positions(&sub.positions).expect("finite biped bounds");
        let geom = DccStageGeometry {
            label: "rigged_biped_walk".to_owned(),
            source_kind: DccGeometrySourceKind::SkinnedRig,
            meshes: vec![DccStageMesh {
                name: sub.name.clone(),
                positions: sub.positions.clone(),
                normals: sub.normals.clone(),
                uvs: sub.uvs.clone(),
                indices: sub.indices.clone(),
                bounds,
                material: DccLookdevMaterial {
                    name: "biped_skin".to_owned(),
                    base_color_linear: [0.62, 0.40, 0.32],
                    roughness: 0.45,
                    metallic: 0.0,
                    role: Some(OpenMaterialRole::Skin),
                },
            }],
            bounds,
            total_vertices: sub.positions.len(),
            total_triangles: sub.indices.len(),
            source_path: None,
            pose_time_sec: Some(0.25),
        };
        let cam_state = DccLookdevCameraState {
            resolution: [96, 96],
            spp: 4,
            turntable_frames: 2,
            turntable_yaw_deg: 20.0,
            elevation_deg: 8.0,
            distance_scale: 1.0,
            focal_length_mm: 50.0,
            lighting_preset: "neutral_studio".to_owned(),
        };
        let cfg = LookdevTurnaroundConfig::from_camera_state(&cam_state);
        assert_eq!(cfg.turntable_angles_deg.len(), 2);
        let out_png = dir.path().join("stage_frame.png");
        let res = render_stage_geometry_png(&geom, &cfg, &out_png).expect("render stage geometry");
        assert!(res.verification.is_non_blank);
        assert_eq!(res.triangle_count, sub.indices.len());
    }

    #[test]
    fn stage_session_scrubbed_rig_poses_render_distinct_lookdev_pngs() {
        let dir = TestDir::new("session_scrub");
        let mut session = DccStageSession::new().expect("create DccStageSession");
        session.state.lookdev.resolution = [112, 112];
        session.state.lookdev.spp = 4;
        session.state.lookdev.turntable_frames = 1;
        session.state.lookdev.turntable_yaw_deg = 35.0;

        session.scrub_pose(0.0).expect("scrub pose t=0.0");
        let png_t0 = dir.path().join("walk_t0.png");
        let res_t0 =
            render_stage_session_lookdev_png(&mut session, &png_t0).expect("render walk t=0.0");

        session.scrub_pose(0.45).expect("scrub pose t=0.45");
        let png_t1 = dir.path().join("walk_t1.png");
        let res_t1 =
            render_stage_session_lookdev_png(&mut session, &png_t1).expect("render walk t=0.45");

        assert!(
            res_t0.verification.is_non_blank,
            "walk t=0.0 blank: {:?}",
            res_t0.verification
        );
        assert!(
            res_t1.verification.is_non_blank,
            "walk t=0.45 blank: {:?}",
            res_t1.verification
        );

        let diff = compare_rendered_pngs(&png_t0, &png_t1).expect("compare walk frames");
        assert!(
            !diff.pixel_sha256_equal && diff.changed_pixel_count > 16,
            "expected distinct walk poses in rendered lookdev PNGs: {diff:?}"
        );
    }

    #[test]
    fn lookdev_config_bounds_validation_and_camera_state_clamping() {
        let dir = TestDir::new("bounds_validation");
        let mesh = make_posed_biped_mesh(0.0, 0.0);

        let mut bad_w = LookdevTurnaroundConfig::fast_preview(64, 64, 1);
        bad_w.width = MAX_LOOKDEV_DIMENSION + 1;
        assert!(bad_w.validate().unwrap_err().contains("out of bounds"));
        let png_bad = dir.path().join("should_not_exist.png");
        assert!(
            render_lookdev_png(&mesh, &bad_w, &png_bad)
                .unwrap_err()
                .contains("out of bounds")
        );
        assert!(!png_bad.exists());

        let mut bad_spp = LookdevTurnaroundConfig::fast_preview(64, 64, 1);
        bad_spp.spp = MAX_LOOKDEV_SPP + 1;
        assert!(bad_spp.validate().unwrap_err().contains("out of bounds"));

        let mut bad_frames = LookdevTurnaroundConfig::fast_preview(64, 64, 1);
        bad_frames.turntable_angles_deg = vec![0.0; (MAX_LOOKDEV_TURNTABLE_FRAMES as usize) + 1];
        assert!(bad_frames.validate().unwrap_err().contains("exceeds limit"));

        // Stitched sheet width > MAX_LOOKDEV_SHEET_WIDTH must fail before rendering or creating files.
        let mut oversized_sheet = LookdevTurnaroundConfig::fast_preview(2048, 64, 8);
        oversized_sheet.emit_stitched_sheet = true;
        let sheet_dir = dir.path().join("oversized_sheet");
        let err = render_lookdev_turnaround(&mesh, &oversized_sheet, &sheet_dir)
            .expect_err("oversized turnaround sheet must be rejected");
        assert!(err.contains("exceeds limit"), "{err}");
        assert!(!sheet_dir.exists());

        // from_camera_state clamps extreme camera state values; preview_from_camera_state caps to 128/1spp.
        let extreme_cam = DccLookdevCameraState {
            resolution: [99_999, 99_999],
            spp: 99_999,
            turntable_frames: 999,
            turntable_yaw_deg: 35.0,
            elevation_deg: 15.0,
            distance_scale: 1.0,
            focal_length_mm: 50.0,
            lighting_preset: "warm_key_cool_fill".to_owned(),
        };
        let clamped = LookdevTurnaroundConfig::from_camera_state(&extreme_cam);
        assert_eq!(
            (clamped.width, clamped.height),
            (MAX_LOOKDEV_DIMENSION, MAX_LOOKDEV_DIMENSION)
        );
        assert_eq!(clamped.spp, MAX_LOOKDEV_SPP);
        assert_eq!(
            clamped.turntable_angles_deg.len(),
            MAX_LOOKDEV_TURNTABLE_FRAMES as usize
        );
        clamped.validate().expect("clamped config must validate");

        let preview = LookdevTurnaroundConfig::preview_from_camera_state(&extreme_cam);
        assert_eq!((preview.width, preview.height, preview.spp), (128, 128, 1));
        assert_eq!(preview.turntable_angles_deg, vec![35.0]);
        assert_eq!(
            preview.lighting_preset,
            LookdevLightingPreset::WarmKeyCoolFill
        );
    }

    #[test]
    fn lookdev_writes_refuse_symlinks_and_non_regular_targets() {
        let dir = TestDir::new("symlink_guard");
        let mesh = make_posed_biped_mesh(0.0, 0.0);
        let cfg = LookdevTurnaroundConfig::single_angle(48, 48, 0.0);

        // Cross-platform: refuse rendering a PNG over an existing directory.
        let dir_target = dir.path().join("existing_dir");
        fs::create_dir_all(&dir_target).expect("create existing dir");
        let err = render_lookdev_png(&mesh, &cfg, &dir_target)
            .expect_err("rendering PNG over directory must fail");
        assert!(err.contains("non-regular"), "{err}");

        // Cross-platform: refuse turnaround into a regular file path.
        let file_as_dir = dir.path().join("regular_file.txt");
        fs::write(&file_as_dir, "keep").expect("write regular file");
        let err = render_lookdev_turnaround(&mesh, &cfg, &file_as_dir)
            .expect_err("turnaround into regular file must fail");
        assert!(err.contains("not a directory"), "{err}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = dir.path().join("outside");
            fs::create_dir_all(&outside).expect("create outside dir");
            let sentinel = outside.join("sentinel.png");
            fs::write(&sentinel, b"KEEP_ME_INTACT").expect("write sentinel");

            // 1. Single PNG symlink target.
            let png_link = dir.path().join("dcc_stage_lookdev.png");
            symlink(&sentinel, &png_link).expect("symlink png target");
            let err = render_lookdev_png(&mesh, &cfg, &png_link)
                .expect_err("must refuse symlink lookdev PNG target");
            assert!(err.contains("symlink"), "{err}");
            assert_eq!(
                fs::read(&sentinel).expect("read sentinel"),
                b"KEEP_ME_INTACT"
            );

            // 2. Single PNG inside symlinked parent directory (e.g. symlinked scratch/).
            let linked_scratch = dir.path().join("scratch_link");
            symlink(&outside, &linked_scratch).expect("symlink scratch dir");
            let err =
                render_lookdev_png(&mesh, &cfg, &linked_scratch.join("dcc_stage_lookdev.png"))
                    .expect_err("must refuse symlinked parent directory");
            assert!(err.contains("symlink"), "{err}");
            assert!(!outside.join("dcc_stage_lookdev.png").exists());

            // 3. Turnaround into symlinked output directory.
            let linked_turn_dir = dir.path().join("turn_dir_link");
            symlink(&outside, &linked_turn_dir).expect("symlink turnaround dir");
            let err = render_lookdev_turnaround(&mesh, &cfg, &linked_turn_dir)
                .expect_err("must refuse symlinked turnaround dir");
            assert!(err.contains("symlink"), "{err}");
            assert!(!outside.join("frame_000.png").exists());

            // 4. Turnaround with symlinked frame_000.png inside real output dir.
            let real_turn_dir = dir.path().join("turn_real_frame_link");
            fs::create_dir_all(&real_turn_dir).expect("create real turn dir");
            symlink(&sentinel, real_turn_dir.join("frame_000.png")).expect("symlink frame_000");
            let err = render_lookdev_turnaround(&mesh, &cfg, &real_turn_dir)
                .expect_err("must refuse symlinked frame_000.png");
            assert!(err.contains("symlink"), "{err}");
            assert_eq!(
                fs::read(&sentinel).expect("read sentinel"),
                b"KEEP_ME_INTACT"
            );

            // 5. Turnaround with emit_stitched_sheet=true and symlinked turnaround_sheet.png
            // must fail BEFORE rendering frame_000.png.
            let mut sheet_cfg = LookdevTurnaroundConfig::fast_preview(48, 48, 2);
            sheet_cfg.emit_stitched_sheet = true;
            let real_sheet_dir = dir.path().join("turn_real_sheet_link");
            fs::create_dir_all(&real_sheet_dir).expect("create real sheet dir");
            symlink(&sentinel, real_sheet_dir.join("turnaround_sheet.png"))
                .expect("symlink turnaround_sheet");
            let err = render_lookdev_turnaround(&mesh, &sheet_cfg, &real_sheet_dir)
                .expect_err("must refuse symlinked turnaround_sheet.png");
            assert!(err.contains("symlink"), "{err}");
            assert!(
                !real_sheet_dir.join("frame_000.png").exists(),
                "must reject symlinked sheet before rendering frame_000.png"
            );
            assert_eq!(
                fs::read(&sentinel).expect("read sentinel"),
                b"KEEP_ME_INTACT"
            );

            // 6. Direct render_lookdev_turnaround_sheet symlink target.
            let direct_sheet_link = dir.path().join("direct_sheet.png");
            symlink(&sentinel, &direct_sheet_link).expect("symlink direct sheet");
            let err = render_lookdev_turnaround_sheet(&mesh, &sheet_cfg, &direct_sheet_link)
                .expect_err("must refuse symlinked direct sheet target");
            assert!(err.contains("symlink"), "{err}");
            assert_eq!(
                fs::read(&sentinel).expect("read sentinel"),
                b"KEEP_ME_INTACT"
            );
        }
    }
}
