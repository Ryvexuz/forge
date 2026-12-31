//! Unified OpenUSD (`UsdRenderScene`) & Character Bundle (`BSCHAR01`) bridge to
//! `gpu::compute_rt::GpuPathTracer` + deterministic CPU reference + OCIO ACES 2.0 / Khronos.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::hash::fnv1a64;
use foundation::json::escape_json_string as json_escape;

use gpu::clean_net::CleanNet;
use gpu::compute_rt::{
    AccelBuildStats, GpuAddressMode, GpuHdriEnvMap, GpuLut3D, GpuPathTracer, GpuRtMaterial,
    GpuRtTriangle, GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, INVALID_ID,
    MAT_EMISSIVE, MAT_FLAG_ALPHA_STOCHASTIC, MAT_FLAG_DOUBLE_SIDED,
    MAT_FLAG_OPACITY_FROM_ALPHA, RayQueryService, RayTracingBackend, RtCamera,
    RtEnvironment, RtInstance, RtRenderOptions, RtRenderParams, RtScene, RtToneMapMode,
    TRI_FLAG_DOUBLE_SIDED,
};
use mediaio::clean_net::Net;
use mediaio::denoise::{
    AovBuffer, DenoiseInput, DenoiserBackendKind, DenoiserSelector, DenoiserWorkload,
    DetailPreservingOidnConfig, ImageDenoiser, JointATrousDenoiser, OidnConfig, OidnDenoiser,
    OidnDevicePreference, restore_detail_over_oidn,
};
use mediaio::image::{Image, SampleFormat};
use mediaio::jpeg::decode_jpeg;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use scene::character::{CharacterBundle, MaterialKind, MaterialSpec, TextureAsset};
use scene::gltf::{GlbAlphaMode, GlbDocument, GlbMaterial, import_glb};
use scene::openusd_bridge::{UsdLoadOptions, UsdMesh, UsdTextureRef};
use scene::usd_backend::{
    UsdBackendKind, UsdBackendSelector, UsdLightKind, UsdMaterialSpec, UsdRenderScene,
    UsdSelectionDecision, UsdSelectionPolicy, UsdWorkloadHints,
};

static NEXT_SCENE_ID: AtomicU64 = AtomicU64::new(1);

use crate::camera::ThinLensCamera;
use crate::cleaning::{self, Noisy};
use crate::color_pipeline::{
    Aces2ColorContext, ColorPipeline, apply_khronos_hdr_to_rgba8_parallel,
    bake_khronos_gpu_lut3d, peak_rss_mib,
};
use crate::cpu_rt::{cpu_trace_with_accel, rays_expected};
use crate::accel::CpuRtAccel;
use crate::tree::Use;
use crate::tree_accel::TreeAccel;
use crate::env::EnvironmentMap;
use crate::hair::sigma_a_from_melanin;
use crate::hash::sha256_hex;
use crate::math::Vec3;
use crate::texture::srgb_to_linear_f64;

/// Execution backend selectable via CLI and library API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderBackend {
    Gpu,
    Cpu,
}

impl RenderBackend {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gpu" | "wgpu" => Ok(Self::Gpu),
            "cpu" | "ref" | "reference" => Ok(Self::Cpu),
            other => Err(format!("unknown --backend `{other}` (expected gpu or cpu)")),
        }
    }
}

/// Converted scene ready for both `GpuPathTracer` and `cpu_trace_scene`.
#[derive(Debug, Clone)]
pub struct PreparedRtScene {
    pub scene_id: u64,
    pub rt_scene: RtScene,
    pub camera: ThinLensCamera,
    pub env: RtEnvironment,
    pub hdri_dome: Option<EnvironmentMap>,
    pub gpu_hdri: Option<GpuHdriEnvMap>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub triangle_count: usize,
    pub prototype_count: usize,
    pub instance_count: usize,
    pub authored_camera_count: usize,
    pub authored_light_count: usize,
    pub active_light_count: usize,
    pub up_axis: String,
    pub scene_scale: f64,
    pub usd_backend: String,
    pub usd_selection_reason: String,
    pub usd_load_ms: f64,
    pub scene_prep_ms: f64,
    pub bvh_prep_ms: f64,
}

/// Per-stage wall-clock timing breakdown (in milliseconds) for end-to-end profiling.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StageTimings {
    pub usd_load_ms: f64,
    pub scene_prep_ms: f64,
    pub bvh_prep_ms: f64,
    pub gpu_upload_ms: f64,
    pub trace_ms: f64,
    pub readback_ms: f64,
    pub denoise_ms: f64,
    pub display_encode_ms: f64,
}

/// Denoiser backend selection mode for [`RtJobParams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DenoiserMode {
    /// Workload-aware selection via [`DenoiserSelector`] (`OidnCuda` > `OidnCpu`) with albedo/edge
    /// high-frequency detail preservation, and our own net where neither is there or worth its start.
    #[default]
    Auto,
    /// Require Intel Open Image Denoise 2.5.1 on CUDA + albedo/edge detail preservation.
    OidnDetail,
    /// Require Intel Open Image Denoise 2.5.1 on CUDA (raw OIDN output).
    OidnCuda,
    /// Require Intel Open Image Denoise 2.5.1 on CPU (raw OIDN output).
    OidnCpu,
    /// Our own net (`mediaio::clean_net`), which needs nothing that Forge does not have itself.
    Own,
    /// Built-in edge-aware Joint A-trous denoiser (`mediaio::denoise::JointATrousDenoiser`).
    ATrous,
    /// Disable denoising and output raw linear HDR.
    None,
}

impl DenoiserMode {
    /// Whether our own net may have to clean the picture, which wants to see what each half of the samples saw.
    const fn halves(self) -> bool {
        matches!(self, Self::Auto | Self::Own)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OidnDetail => "oidn-detail",
            Self::OidnCuda => "oidn-cuda",
            Self::OidnCpu => "oidn-cpu",
            Self::Own => "own",
            Self::ATrous => "atrous",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "oidn-detail" | "detail" | "hybrid" => Ok(Self::OidnDetail),
            "oidn-cuda" | "cuda" => Ok(Self::OidnCuda),
            "oidn-cpu" | "cpu" => Ok(Self::OidnCpu),
            "own" => Ok(Self::Own),
            "atrous" | "a-trous" | "joint-atrous" => Ok(Self::ATrous),
            "none" | "off" | "disabled" => Ok(Self::None),
            other => Err(format!(
                "unknown --denoiser `{other}` (expected auto, oidn-detail, oidn-cuda, oidn-cpu, own, atrous, or none)"
            )),
        }
    }
}

/// Parameters for executing a unified GPU or CPU render pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtJobParams {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub max_bounces: u32,
    pub seed: u32,
    pub exposure_scale: f32,
    pub backend: RenderBackend,
    pub color_pipeline: ColorPipeline,
    pub rt_backend: RayTracingBackend,
    pub denoise: bool,
    pub denoiser_mode: DenoiserMode,
    pub output_aovs: bool,
    pub exposure_ev: f32,
    pub white_balance_temp_k: f32,
    pub white_balance_tint: f32,
}

impl RtJobParams {
    #[must_use]
    pub const fn effective_denoiser_mode(&self) -> DenoiserMode {
        match self.denoiser_mode {
            DenoiserMode::None => DenoiserMode::None,
            DenoiserMode::Auto => {
                if self.denoise {
                    DenoiserMode::Auto
                } else {
                    DenoiserMode::None
                }
            }
            explicit => explicit,
        }
    }
}

impl Default for RtJobParams {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            spp: 16,
            max_bounces: 10,
            seed: 1,
            exposure_scale: 1.0,
            backend: RenderBackend::Gpu,
            color_pipeline: ColorPipeline::OcioAces2,
            rt_backend: RayTracingBackend::Auto,
            denoise: false,
            denoiser_mode: DenoiserMode::Auto,
            output_aovs: false,
            exposure_ev: 0.0,
            white_balance_temp_k: 6500.0,
            white_balance_tint: 0.0,
        }
    }
}

/// Complete output + deterministic telemetry from a GPU or CPU render pass.
#[derive(Debug, Clone)]
pub struct RtJobOutput {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub backend: RenderBackend,
    pub active_rt_backend: RayTracingBackend,
    pub adapter_name: String,
    pub color_pipeline: ColorPipeline,
    pub triangle_count: usize,
    pub total_rays: u64,
    pub wall_ms: f64,
    pub mrays_per_sec: f64,
    pub peak_rss_mib: f64,
    pub accel_stats: AccelBuildStats,
    pub denoised: bool,
    pub denoiser_used: String,
    pub denoiser_reason: String,
    pub denoise_ms: f64,
    pub stage_timings: StageTimings,
    pub output_sha256: String,
    pub camera_count: usize,
    pub light_count: usize,
    pub display_rgba8: Vec<u8>,
    pub hdr_rgba32f: Vec<[f32; 4]>,
    pub noisy_hdr_rgba32f: Option<Vec<[f32; 4]>>,
    pub albedo_aov: Option<Vec<[f32; 4]>>,
    pub normal_aov: Option<Vec<[f32; 4]>>,
}

impl RtJobOutput {
    /// Formats a deterministic machine-readable JSON telemetry report.
    #[must_use]
    pub fn to_json_report(&self, extra_fields: &[(&str, String)]) -> String {
        let rt_str = match self.active_rt_backend {
            RayTracingBackend::Auto => "auto",
            RayTracingBackend::HardwareRayQuery => "hw_ray_query",
            RayTracingBackend::ComputeBvh => "compute_bvh",
        };
        let cpu_rt_str = match self.backend {
            RenderBackend::Cpu => "builtin_bvh",
            RenderBackend::Gpu => "none",
        };
        let mut s = String::with_capacity(768);
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"backend\": \"{}\",", json_escape(self.backend.as_str()));
        let _ = writeln!(s, "  \"rt_backend\": \"{rt_str}\",");
        let _ = writeln!(s, "  \"cpu_rt_backend\": \"{cpu_rt_str}\",");
        let _ = writeln!(s, "  \"adapter\": \"{}\",", json_escape(&self.adapter_name));
        let _ = writeln!(
            s,
            "  \"color_pipeline\": \"{}\",",
            json_escape(self.color_pipeline.as_str())
        );
        let _ = writeln!(s, "  \"width\": {},", self.width);
        let _ = writeln!(s, "  \"height\": {},", self.height);
        let _ = writeln!(s, "  \"spp\": {},", self.spp);
        let _ = writeln!(s, "  \"triangles\": {},", self.triangle_count);
        let _ = writeln!(s, "  \"rays\": {},", self.total_rays);
        let _ = writeln!(s, "  \"mrays_per_sec\": {:.6},", self.mrays_per_sec);
        let _ = writeln!(s, "  \"wall_ms\": {:.3},", self.wall_ms);
        let _ = writeln!(s, "  \"blas_build_ms\": {:.3},", self.accel_stats.blas_build_ms);
        let _ = writeln!(s, "  \"tlas_build_ms\": {:.3},", self.accel_stats.tlas_build_ms);
        let _ = writeln!(s, "  \"bvh_build_ms\": {:.3},", self.accel_stats.bvh_build_ms);
        let _ = writeln!(s, "  \"blas_count\": {},", self.accel_stats.blas_count);
        let _ = writeln!(s, "  \"instance_count\": {},", self.accel_stats.instance_count);
        let _ = writeln!(s, "  \"denoised\": {},", self.denoised);
        let _ = writeln!(s, "  \"denoiser_used\": \"{}\",", json_escape(&self.denoiser_used));
        let _ = writeln!(s, "  \"denoiser_reason\": \"{}\",", json_escape(&self.denoiser_reason));
        let _ = writeln!(s, "  \"denoise_ms\": {:.3},", self.denoise_ms);
        let _ = writeln!(s, "  \"usd_load_ms\": {:.3},", self.stage_timings.usd_load_ms);
        let _ = writeln!(s, "  \"scene_prep_ms\": {:.3},", self.stage_timings.scene_prep_ms);
        let _ = writeln!(s, "  \"bvh_prep_ms\": {:.3},", self.stage_timings.bvh_prep_ms);
        let _ = writeln!(s, "  \"gpu_upload_ms\": {:.3},", self.stage_timings.gpu_upload_ms);
        let _ = writeln!(s, "  \"trace_ms\": {:.3},", self.stage_timings.trace_ms);
        let _ = writeln!(s, "  \"readback_ms\": {:.3},", self.stage_timings.readback_ms);
        let _ = writeln!(s, "  \"display_encode_ms\": {:.3},", self.stage_timings.display_encode_ms);
        let _ = writeln!(s, "  \"peak_rss_mib\": {:.3},", self.peak_rss_mib);
        let _ = writeln!(s, "  \"output_sha256\": \"{}\",", json_escape(&self.output_sha256));
        let _ = writeln!(s, "  \"camera_count\": {},", self.camera_count);
        let comma = if extra_fields.is_empty() { "" } else { "," };
        let _ = writeln!(s, "  \"light_count\": {}{comma}", self.light_count);
        for (idx, (k, v)) in extra_fields.iter().enumerate() {
            let tail = if idx + 1 < extra_fields.len() { "," } else { "" };
            let _ = writeln!(s, "  \"{}\": {v}{tail}", json_escape(k));
        }
        let _ = writeln!(s, "}}");
        s
    }
}

/// Default OpenUSD policy for `path-tracer`: prefer provisioned `PixarNative` (`openusd-26.08`)
/// for speed, MaterialX, and `UsdSkel` coverage while falling back transparently to `PureRust`
/// in zero-install sandboxes.
#[must_use]
pub fn preferred_usd_policy() -> UsdSelectionPolicy {
    UsdSelectionPolicy {
        forced_backend: Some(UsdBackendKind::PixarNative),
        allow_fallback_to_pure_rust: true,
        extract_skel_time_samples: false,
        ..UsdSelectionPolicy::default()
    }
}

fn usd_backend_label(kind: UsdBackendKind) -> &'static str {
    match kind {
        UsdBackendKind::PureRust => "pure-rust",
        UsdBackendKind::PixarNative => "pixar-native",
    }
}

#[inline]
fn mesh_geom_fingerprint(mesh: &UsdMesh, is_left_handed: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x100_0000_01b3);
    };
    mix(&mut h, mesh.points.len() as u64);
    mix(&mut h, mesh.triangle_indices.len() as u64);
    mix(&mut h, mesh.triangle_corner_normals.len() as u64);
    mix(&mut h, mesh.triangle_corner_uvs.len() as u64);
    mix(&mut h, u64::from(is_left_handed));
    for idx in [0, mesh.points.len() / 2, mesh.points.len().saturating_sub(1)] {
        if let Some(&p) = mesh.points.get(idx) {
            mix(&mut h, u64::from(p[0].to_bits()));
            mix(&mut h, u64::from(p[1].to_bits()));
            mix(&mut h, u64::from(p[2].to_bits()));
        }
    }
    for idx in [
        0,
        mesh.triangle_indices.len() / 2,
        mesh.triangle_indices.len().saturating_sub(1),
    ] {
        if let Some(&ti) = mesh.triangle_indices.get(idx) {
            mix(&mut h, u64::from(ti));
        }
    }
    h
}

fn meshes_share_local_geometry(a: &UsdMesh, b: &UsdMesh) -> bool {
    a.points.len() == b.points.len()
        && a.triangle_indices.len() == b.triangle_indices.len()
        && a.triangle_corner_normals.len() == b.triangle_corner_normals.len()
        && a.triangle_corner_uvs.len() == b.triangle_corner_uvs.len()
        && a.orientation.eq_ignore_ascii_case(&b.orientation)
        && a.points == b.points
        && a.triangle_indices == b.triangle_indices
        && a.triangle_corner_normals == b.triangle_corner_normals
        && a.triangle_corner_uvs == b.triangle_corner_uvs
}

#[inline]
fn usd_to_bsw_instance_xform(m: &[[f64; 4]; 4], up_axis_z: bool, scene_scale: f64) -> [f32; 12] {
    let tx = m[0][3] * scene_scale;
    let ty = m[1][3] * scene_scale;
    let tz = m[2][3] * scene_scale;
    if up_axis_z {
        [
            m[0][0] as f32,
            m[0][1] as f32,
            m[0][2] as f32,
            tx as f32,
            m[2][0] as f32,
            m[2][1] as f32,
            m[2][2] as f32,
            tz as f32,
            (-m[1][0]) as f32,
            (-m[1][1]) as f32,
            (-m[1][2]) as f32,
            (-ty) as f32,
        ]
    } else {
        [
            m[0][0] as f32,
            m[0][1] as f32,
            m[0][2] as f32,
            tx as f32,
            m[1][0] as f32,
            m[1][1] as f32,
            m[1][2] as f32,
            ty as f32,
            m[2][0] as f32,
            m[2][1] as f32,
            m[2][2] as f32,
            tz as f32,
        ]
    }
}

/// Lookdev framing presets for artist-authored `.glb` / `.vrm` character ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CharacterLookdevFraming {
    #[default]
    HeadShoulders,
    FaceCrop,
    FullBody,
}

impl CharacterLookdevFraming {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "head" | "head-shoulders" | "bust" => Ok(Self::HeadShoulders),
            "face" | "face-crop" | "eyes" => Ok(Self::FaceCrop),
            "body" | "full" | "full-body" => Ok(Self::FullBody),
            other => Err(format!(
                "unknown --framing `{other}` (expected head|face|body)"
            )),
        }
    }
}

static KHRONOS_LUT65_CACHE: OnceLock<GpuLut3D> = OnceLock::new();

impl PreparedRtScene {
    /// Loads a `.usd`, `.usda`, `.usdc`, or `.usdz` stage via [`UsdBackendSelector`]
    /// (preferring provisioned `PixarNative`, falling back cleanly to `PureRust`).
    pub fn load_usd(path: &Path, options: &UsdLoadOptions) -> Result<Self, String> {
        let (scene, _decision) =
            Self::load_usd_with_backend(path, options, None)?;
        Ok(scene)
    }

    /// Loads a USD stage with an optional forced [`UsdBackendKind`] override and returns
    /// both the prepared scene and the backend selection decision.
    pub fn load_usd_with_backend(
        path: &Path,
        options: &UsdLoadOptions,
        forced_backend: Option<UsdBackendKind>,
    ) -> Result<(Self, UsdSelectionDecision), String> {
        let mut policy = preferred_usd_policy();
        if let Some(kind) = forced_backend {
            policy.forced_backend = Some(kind);
            policy.allow_fallback_to_pure_rust = false;
        }
        let selector = UsdBackendSelector::new(policy);
        let t0 = std::time::Instant::now();
        let (usd_scene, decision) = selector
            .load_render_scene(path, options, &UsdWorkloadHints::default())
            .map_err(|e| format!("failed to load USD {}: {e}", path.display()))?;
        let usd_load_ms = t0.elapsed().as_secs_f64() * 1e3;
        let mut prepared = Self::from_usd_render_scene(&usd_scene)?;
        prepared.usd_load_ms = usd_load_ms;
        prepared.usd_backend = usd_backend_label(decision.chosen).to_owned();
        prepared.usd_selection_reason = decision.reason.clone();
        Ok((prepared, decision))
    }

    /// Converts a composed [`UsdRenderScene`] into a GPU/CPU-ready [`RtScene`] + physical camera + lights.
    ///
    /// CPU BVH2 construction is deferred lazily until `ComputeBvh` or `Cpu` rendering is requested,
    /// eliminating wasted CPU BVH prep on `HardwareRayQuery` devices. Shared USD prototype meshes
    /// are emitted as deduplicated BLAS prototypes + TLAS instances.
    pub fn from_usd_render_scene(usd: &UsdRenderScene) -> Result<Self, String> {
        let t_prep = std::time::Instant::now();
        let up_axis_str = usd.metrics.up_axis.clone().unwrap_or_else(|| "Y".to_owned());
        let up_axis_z = up_axis_str.eq_ignore_ascii_case("Z");

        // Only scan raw bounds to detect cm-scale USD stages when `metersPerUnit` is unauthored.
        let scene_scale = match usd.metrics.meters_per_unit {
            Some(m) if m.is_finite() && m > 0.0 => m,
            _ => {
                let mut raw_min = [f64::INFINITY; 3];
                let mut raw_max = [f64::NEG_INFINITY; 3];
                for mesh in &usd.meshes {
                    if !mesh.visible {
                        continue;
                    }
                    let m = &mesh.world_transform_f64;
                    for &pt in &mesh.points {
                        let wp = xform_point(m, pt);
                        let yp = map_up(wp, up_axis_z);
                        for c in 0..3 {
                            if yp[c].is_finite() {
                                raw_min[c] = raw_min[c].min(yp[c]);
                                raw_max[c] = raw_max[c].max(yp[c]);
                            }
                        }
                    }
                }
                let raw_extent = if raw_min[0].is_finite() {
                    (raw_max[0] - raw_min[0])
                        .max(raw_max[1] - raw_min[1])
                        .max(raw_max[2] - raw_min[2])
                } else {
                    1.0
                };
                if raw_extent > 50.0 { 0.01 } else { 1.0 }
            }
        };

        let mut rt_scene = RtScene::new();
        let mut usd_tex_cache: HashMap<String, u32> = HashMap::new();
        let mut mat_map: HashMap<String, u32> = HashMap::with_capacity(usd.materials.len());
        for mat in &usd.materials {
            let gpu_mat = convert_usd_material(mat, &mut rt_scene, &mut usd_tex_cache);
            let id = rt_scene.add_material(gpu_mat);
            mat_map.insert(mat.path.clone(), id);
        }
        let default_mat_id = rt_scene.add_material(GpuRtMaterial::metallic_roughness(
            [0.72, 0.70, 0.67],
            0.0,
            0.55,
        ));
        let mut prim_mat_cache: HashMap<String, u32> = HashMap::new();

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut ceiling_light_centers: Vec<[f32; 3]> = Vec::new();

        // Detect shared local geometries across visible meshes so repeated props share 1 BLAS.
        let mut fp_groups: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut mesh_group_rep: Vec<Option<usize>> = vec![None; usd.meshes.len()];
        let mut rep_counts: HashMap<usize, usize> = HashMap::new();
        for (mi, mesh) in usd.meshes.iter().enumerate() {
            if !mesh.visible || mesh.points.is_empty() || mesh.triangle_indices.len() < 3 {
                continue;
            }
            let lh = mesh.orientation.eq_ignore_ascii_case("leftHanded");
            let fp = mesh_geom_fingerprint(mesh, lh);
            let group = fp_groups.entry(fp).or_default();
            let mut found_rep = None;
            for &rep in group.iter() {
                if meshes_share_local_geometry(&usd.meshes[rep], mesh) {
                    found_rep = Some(rep);
                    break;
                }
            }
            let rep = match found_rep {
                Some(r) => r,
                None => {
                    group.push(mi);
                    mi
                }
            };
            mesh_group_rep[mi] = Some(rep);
            *rep_counts.entry(rep).or_insert(0) += 1;
        }

        let has_shared_prototypes = rep_counts.values().any(|&c| c >= 2);
        let mut proto_id_by_rep: HashMap<usize, u32> = HashMap::new();
        let mut proto_scratch = RtScene::new();
        let mut static_world_tris: Vec<GpuRtTriangle> = Vec::new();
        let mut world_pts_scratch: Vec<[f32; 3]> = Vec::new();
        let mut world_nrms_scratch: Vec<[f32; 3]> = Vec::new();

        for (mi, mesh) in usd.meshes.iter().enumerate() {
            let Some(rep) = mesh_group_rep[mi] else {
                continue;
            };
            let mat_id = if let Some(ref mp) = mesh.material_path
                && let Some(&id) = mat_map.get(mp)
            {
                id
            } else if let Some(&cached) = prim_mat_cache.get(&mesh.path) {
                cached
            } else {
                let heuristic = infer_material_from_prim_path(&mesh.path);
                let id = rt_scene.add_material(heuristic);
                prim_mat_cache.insert(mesh.path.clone(), id);
                id
            };
            let is_emissive = rt_scene
                .materials
                .get(mat_id as usize)
                .is_some_and(|m| m.material_type == MAT_EMISSIVE);

            let m = &mesh.world_transform_f64;
            let det3 = mat3_det(m);
            let is_lh = mesh.orientation.eq_ignore_ascii_case("leftHanded");
            let use_proto = has_shared_prototypes && !is_emissive && rep_counts[&rep] >= 2;

            // Transform vertices ONCE per mesh (instead of per triangle corner) for bounds & static tris.
            world_pts_scratch.clear();
            world_pts_scratch.reserve(mesh.points.len());
            let mut mesh_center = [0.0_f64; 3];
            let mut mesh_vcount = 0_usize;
            for &pt in &mesh.points {
                let p = scale_map_up(xform_point(m, pt), up_axis_z, scene_scale);
                world_pts_scratch.push(p);
                if all_finite3(p) {
                    for c in 0..3 {
                        bmin[c] = bmin[c].min(p[c]);
                        bmax[c] = bmax[c].max(p[c]);
                    }
                    mesh_center[0] += f64::from(p[0]);
                    mesh_center[1] += f64::from(p[1]);
                    mesh_center[2] += f64::from(p[2]);
                    mesh_vcount += 1;
                }
            }

            if mesh_vcount > 0 && mesh.path.to_ascii_lowercase().contains("ceilinglight") {
                let inv = 1.0 / (mesh_vcount as f64);
                ceiling_light_centers.push([
                    (mesh_center[0] * inv) as f32,
                    (mesh_center[1] * inv) as f32,
                    (mesh_center[2] * inv) as f32,
                ]);
            }

            if use_proto {
                let proto_id = if let Some(&pid) = proto_id_by_rep.get(&rep) {
                    pid
                } else {
                    let rep_mesh = &usd.meshes[rep];
                    let has_corner_normals =
                        rep_mesh.triangle_corner_normals.len() == rep_mesh.triangle_indices.len();
                    let has_corner_uvs =
                        rep_mesh.triangle_corner_uvs.len() == rep_mesh.triangle_indices.len();
                    let s = scene_scale as f32;
                    proto_scratch.triangles.clear();
                    let tri_count = rep_mesh.triangle_indices.len() / 3;
                    for ti in 0..tri_count {
                        let base = ti * 3;
                        let i0 = rep_mesh.triangle_indices[base] as usize;
                        let (i1, i2, c1, c2) = if is_lh {
                            (
                                rep_mesh.triangle_indices[base + 2] as usize,
                                rep_mesh.triangle_indices[base + 1] as usize,
                                base + 2,
                                base + 1,
                            )
                        } else {
                            (
                                rep_mesh.triangle_indices[base + 1] as usize,
                                rep_mesh.triangle_indices[base + 2] as usize,
                                base + 1,
                                base + 2,
                            )
                        };
                        if i0 >= rep_mesh.points.len()
                            || i1 >= rep_mesh.points.len()
                            || i2 >= rep_mesh.points.len()
                        {
                            continue;
                        }
                        let p0 = [
                            rep_mesh.points[i0][0] * s,
                            rep_mesh.points[i0][1] * s,
                            rep_mesh.points[i0][2] * s,
                        ];
                        let p1 = [
                            rep_mesh.points[i1][0] * s,
                            rep_mesh.points[i1][1] * s,
                            rep_mesh.points[i1][2] * s,
                        ];
                        let p2 = [
                            rep_mesh.points[i2][0] * s,
                            rep_mesh.points[i2][1] * s,
                            rep_mesh.points[i2][2] * s,
                        ];
                        if !all_finite3(p0) || !all_finite3(p1) || !all_finite3(p2) {
                            continue;
                        }
                        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                        let area_vec = cross_f32(e1, e2);
                        if dot_f32(area_vec, area_vec) <= 1e-18 {
                            continue;
                        }
                        let geom_n = normalize_f32(area_vec);
                        let (n0, n1, n2) = if has_corner_normals {
                            (
                                normalize_or(rep_mesh.triangle_corner_normals[base], geom_n),
                                normalize_or(rep_mesh.triangle_corner_normals[c1], geom_n),
                                normalize_or(rep_mesh.triangle_corner_normals[c2], geom_n),
                            )
                        } else {
                            (geom_n, geom_n, geom_n)
                        };
                        if has_corner_uvs {
                            let uv0 = rep_mesh.triangle_corner_uvs[base];
                            let uv1 = rep_mesh.triangle_corner_uvs[c1];
                            let uv2 = rep_mesh.triangle_corner_uvs[c2];
                            proto_scratch.add_triangle_with_uvs(p0, p1, p2, n0, n1, n2, uv0, uv1, uv2, mat_id);
                        } else {
                            proto_scratch.add_triangle_with_normals(p0, p1, p2, n0, n1, n2, mat_id);
                        }
                    }
                    let pid = rt_scene.add_prototype(&proto_scratch.triangles);
                    proto_id_by_rep.insert(rep, pid);
                    pid
                };
                let inst_xform = usd_to_bsw_instance_xform(m, up_axis_z, scene_scale);
                rt_scene.add_instance(RtInstance::new(proto_id, inst_xform, mat_id));
                continue;
            }

            let flip_winding = (det3 < 0.0) ^ is_lh;
            let normal_m = mat3_cofactor_transpose(m);
            let has_corner_normals = mesh.triangle_corner_normals.len() == mesh.triangle_indices.len();
            let has_corner_uvs = mesh.triangle_corner_uvs.len() == mesh.triangle_indices.len();

            if has_corner_normals {
                world_nrms_scratch.clear();
                world_nrms_scratch.reserve(mesh.triangle_corner_normals.len());
                for &raw in &mesh.triangle_corner_normals {
                    let tn = xform_dir(&normal_m, raw);
                    let mn = map_up(tn, up_axis_z);
                    let f = if det3 < 0.0 {
                        [-mn[0] as f32, -mn[1] as f32, -mn[2] as f32]
                    } else {
                        [mn[0] as f32, mn[1] as f32, mn[2] as f32]
                    };
                    world_nrms_scratch.push(f);
                }
            }

            proto_scratch.triangles.clear();
            let tri_count = mesh.triangle_indices.len() / 3;
            for ti in 0..tri_count {
                let base = ti * 3;
                let i0 = mesh.triangle_indices[base] as usize;
                let (i1, i2, c1, c2) = if flip_winding {
                    (
                        mesh.triangle_indices[base + 2] as usize,
                        mesh.triangle_indices[base + 1] as usize,
                        base + 2,
                        base + 1,
                    )
                } else {
                    (
                        mesh.triangle_indices[base + 1] as usize,
                        mesh.triangle_indices[base + 2] as usize,
                        base + 1,
                        base + 2,
                    )
                };
                if i0 >= world_pts_scratch.len()
                    || i1 >= world_pts_scratch.len()
                    || i2 >= world_pts_scratch.len()
                {
                    continue;
                }
                let p0 = world_pts_scratch[i0];
                let p1 = world_pts_scratch[i1];
                let p2 = world_pts_scratch[i2];
                if !all_finite3(p0) || !all_finite3(p1) || !all_finite3(p2) {
                    continue;
                }
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let area_vec = cross_f32(e1, e2);
                if dot_f32(area_vec, area_vec) <= 1e-18 {
                    continue;
                }
                let geom_n = normalize_f32(area_vec);
                let (n0, n1, n2) = if has_corner_normals {
                    (
                        normalize_or(world_nrms_scratch[base], geom_n),
                        normalize_or(world_nrms_scratch[c1], geom_n),
                        normalize_or(world_nrms_scratch[c2], geom_n),
                    )
                } else {
                    (geom_n, geom_n, geom_n)
                };
                if has_corner_uvs {
                    let uv0 = mesh.triangle_corner_uvs[base];
                    let uv1 = mesh.triangle_corner_uvs[c1];
                    let uv2 = mesh.triangle_corner_uvs[c2];
                    proto_scratch.add_triangle_with_uvs(p0, p1, p2, n0, n1, n2, uv0, uv1, uv2, mat_id);
                } else {
                    proto_scratch.add_triangle_with_normals(p0, p1, p2, n0, n1, n2, mat_id);
                }
            }
            if has_shared_prototypes {
                static_world_tris.extend(proto_scratch.triangles.iter().copied());
            } else {
                rt_scene.triangles.extend(proto_scratch.triangles.iter().copied());
            }
        }

        if has_shared_prototypes && !static_world_tris.is_empty() {
            let static_pid = rt_scene.add_prototype(&static_world_tris);
            rt_scene.add_instance(RtInstance::identity(static_pid));
        }

        if rt_scene.logical_triangle_count() == 0 {
            return Err("USD stage produced zero visible valid triangles".into());
        }
        if !bmin[0].is_finite() {
            bmin = [-1.0, -1.0, -1.0];
            bmax = [1.0, 1.0, 1.0];
        }

        // Convert authored UsdLux lights
        let mut env = RtEnvironment::default();
        let mut hdri_dome: Option<EnvironmentMap> = None;
        let mut authored_area_lights = 0_usize;

        for light in &usd.lights {
            if !light.visible {
                continue;
            }
            let rad = light.effective_radiance();
            let rad_clamped = [rad[0].max(0.0), rad[1].max(0.0), rad[2].max(0.0)];
            match &light.kind {
                UsdLightKind::RectLight { width, height, .. } => {
                    let hw = f64::from(*width).abs().max(0.02) * 0.5;
                    let hh = f64::from(*height).abs().max(0.02) * 0.5;
                    let m = &light.world_transform_f64;
                    let c0 = scale_map_up(xform_point(m, [-hw as f32, -hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c1 = scale_map_up(xform_point(m, [hw as f32, -hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c2 = scale_map_up(xform_point(m, [hw as f32, hh as f32, 0.0]), up_axis_z, scene_scale);
                    let c3 = scale_map_up(xform_point(m, [-hw as f32, hh as f32, 0.0]), up_axis_z, scene_scale);
                    let area_scale = if light.normalize {
                        1.0 / (4.0 * hw * hh * scene_scale * scene_scale).max(1e-4) as f32
                    } else {
                        1.0
                    };
                    let emit_mat = rt_scene.add_material(GpuRtMaterial::emissive([
                        rad_clamped[0] * area_scale,
                        rad_clamped[1] * area_scale,
                        rad_clamped[2] * area_scale,
                    ]));
                    // USD RectLight shines along -Z in local coords; emit outward
                    rt_scene.add_quad(c0, c3, c2, c1, emit_mat);
                    authored_area_lights += 1;
                }
                UsdLightKind::SphereLight { radius, .. } => {
                    let r = (f64::from(*radius).abs() * scene_scale).max(0.03) as f32;
                    let center = scale_map_up(xform_point(&light.world_transform_f64, [0.0, 0.0, 0.0]), up_axis_z, scene_scale);
                    let emit_mat = rt_scene.add_material(GpuRtMaterial::emissive(rad_clamped));
                    rt_scene.add_uv_sphere(center, r, 6, 8, emit_mat);
                    authored_area_lights += 1;
                }
                UsdLightKind::DistantLight { angle_deg } => {
                    let dir = map_up(
                        xform_dir(&mat3_from_4x4(&light.world_transform_f64), [0.0, 0.0, 1.0]),
                        up_axis_z,
                    );
                    env.sun_enabled = true;
                    env.sun_dir = normalize_f32([dir[0] as f32, dir[1] as f32, dir[2] as f32]);
                    env.sun_half_angle_rad = (angle_deg.max(0.2) * 0.5).to_radians();
                    env.sun_radiance = rad_clamped;
                }
                UsdLightKind::DomeLight { .. } => {
                    let dome = EnvironmentMap::from_usd_dome_light(light, (64, 32));
                    let summary = dome.to_rt_environment();
                    env.enabled = true;
                    env.zenith = summary.zenith;
                    env.horizon = summary.horizon;
                    hdri_dome = Some(dome);
                }
            }
        }

        // If the USD stage authored zero lights (e.g. Pixar Kitchen_set.usd layout stage),
        // install physically calibrated interior + window daylight lighting.
        if authored_area_lights == 0 && !env.enabled && !env.sun_enabled {
            let cx = 0.5 * (bmin[0] + bmax[0]);
            let cz = 0.5 * (bmin[2] + bmax[2]);
            let ceiling_y = if !ceiling_light_centers.is_empty() {
                let mut sum_x = 0.0_f32;
                let mut sum_y = 0.0_f32;
                let mut sum_z = 0.0_f32;
                for p in &ceiling_light_centers {
                    sum_x += p[0];
                    sum_y += p[1];
                    sum_z += p[2];
                }
                let inv = 1.0 / (ceiling_light_centers.len() as f32);
                let lx = sum_x * inv;
                let ly = sum_y * inv - 0.14;
                let lz = sum_z * inv;
                let emit_ceiling = rt_scene.add_material(GpuRtMaterial::emissive([28.0, 24.5, 19.5]));
                rt_scene.add_quad(
                    [lx - 0.55, ly, lz - 0.55],
                    [lx + 0.55, ly, lz - 0.55],
                    [lx + 0.55, ly, lz + 0.55],
                    [lx - 0.55, ly, lz + 0.55],
                    emit_ceiling,
                );
                ly
            } else {
                let ly = bmin[1] + 0.85 * (bmax[1] - bmin[1]);
                let emit_ceiling = rt_scene.add_material(GpuRtMaterial::emissive([26.0, 22.5, 18.0]));
                rt_scene.add_quad(
                    [cx - 0.6, ly, cz - 0.6],
                    [cx + 0.6, ly, cz - 0.6],
                    [cx + 0.6, ly, cz + 0.6],
                    [cx - 0.6, ly, cz + 0.6],
                    emit_ceiling,
                );
                ly
            };
            // Directional cool window fill from the sink/curtain side (-X/+Z) for natural warm-cool depth.
            let fill_y = (ceiling_y - 0.30).max(bmin[1] + 1.15);
            let fill_mat = rt_scene.add_material(GpuRtMaterial::emissive([5.2, 6.0, 7.2]));
            let wx = bmin[0] + 0.14 * (bmax[0] - bmin[0]);
            rt_scene.add_quad(
                [wx - 0.7, fill_y, cz + 1.25],
                [wx + 0.7, fill_y, cz + 1.25],
                [wx + 0.7, fill_y - 0.55, cz + 0.85],
                [wx - 0.7, fill_y - 0.55, cz + 0.85],
                fill_mat,
            );
            env.enabled = true;
            env.zenith = [0.40, 0.52, 0.68];
            env.horizon = [0.48, 0.49, 0.52];
            env.sun_enabled = true;
            env.sun_dir = normalize_f32([-0.38, 0.64, 0.66]);
            env.sun_half_angle_rad = 2.0_f32.to_radians();
            env.sun_radiance = [15.5, 14.0, 12.0];
            hdri_dome = Some(EnvironmentMap::from_procedural_sky(
                64,
                32,
                Vec3::new(0.40, 0.52, 0.68),
                Vec3::new(0.48, 0.49, 0.52),
                Vec3::new(-0.38, 0.64, 0.66),
                Vec3::new(15.5, 14.0, 12.0),
                2.0_f64.to_radians(),
            ));
        }

        let _ = default_mat_id;
        if !rt_scene.instances.is_empty() && !rt_scene.triangles.is_empty() {
            let light_tris = std::mem::take(&mut rt_scene.triangles);
            let lpid = rt_scene.add_prototype(&light_tris);
            rt_scene.add_instance(RtInstance::identity(lpid));
        }
        rt_scene
            .ensure_lights_ready()
            .map_err(|e| format!("light extraction failed: {e}"))?;
        let scene_prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;
        let bvh_prep_ms = 0.0;

        let camera = if let Some(cam_spec) = usd.primary_camera() {
            ThinLensCamera::from_usd_camera(cam_spec, up_axis_z, scene_scale)
        } else {
            auto_frame_camera(&rt_scene, bmin, bmax, !ceiling_light_centers.is_empty())
        };

        let mut gpu_hdri: Option<GpuHdriEnvMap> = None;
        if let Some(ref dome) = hdri_dome
            && let Ok(g_hdri) = dome.to_gpu_hdri()
        {
            gpu_hdri = Some(g_hdri);
        }

        let active_light_count = rt_scene.lights.len() + usize::from(env.enabled) + usize::from(env.sun_enabled);
        let triangle_count = rt_scene.logical_triangle_count();
        let prototype_count = rt_scene.prototypes.len();
        let instance_count = rt_scene.instances.len();
        Ok(Self {
            scene_id: NEXT_SCENE_ID.fetch_add(1, Ordering::Relaxed),
            triangle_count,
            prototype_count,
            instance_count,
            rt_scene,
            camera,
            env,
            hdri_dome,
            gpu_hdri,
            bounds_min: bmin,
            bounds_max: bmax,
            authored_camera_count: usd.cameras.len(),
            authored_light_count: usd.lights.len(),
            active_light_count,
            up_axis: up_axis_str,
            scene_scale,
            usd_backend: usd_backend_label(usd.backend).to_owned(),
            usd_selection_reason: "from_usd_render_scene".to_owned(),
            usd_load_ms: 0.0,
            scene_prep_ms,
            bvh_prep_ms,
        })
    }

    /// Creates a [`RayQueryService`] populated with this scene's triangles for batched closest/any-hit queries.
    pub fn ray_query_service(&self, rt_backend: RayTracingBackend) -> Result<RayQueryService, String> {
        let mut svc = RayQueryService::new(rt_backend)
            .map_err(|e| format!("failed to initialize RayQueryService: {e}"))?;
        let mut scene_copy = self.rt_scene.clone();
        scene_copy
            .materialize_world_triangles()
            .map_err(|e| format!("RayQueryService materialize failed: {e}"))?;
        svc.upload_scene(&mut scene_copy)
            .map_err(|e| format!("RayQueryService upload_scene failed: {e}"))?;
        Ok(svc)
    }

    /// Converts one settled/rest panel of a `BSCHAR01` [`CharacterBundle`] into an [`RtScene`] + physical camera.
    pub fn from_character_bundle(
        bundle: &CharacterBundle,
        panel_index: u32,
        include_hair: bool,
    ) -> Result<Self, String> {
        bundle
            .validate()
            .map_err(|e| format!("invalid character bundle: {e}"))?;
        let panel = bundle
            .turnaround
            .panels
            .iter()
            .find(|p| p.panel_index == panel_index)
            .or_else(|| bundle.turnaround.panels.first())
            .ok_or_else(|| "character bundle contains zero panels".to_string())?;
        let snapshot = if bundle.settled_panels.is_empty() {
            None
        } else {
            bundle
                .settled_panels
                .iter()
                .find(|s| s.panel_index == panel.panel_index)
        };

        let t_prep = std::time::Instant::now();
        let mut rt_scene = RtScene::new();

        // Upload character & garment textures into GPU 2D mipmapped atlas within wgpu's 128 MB storage binding budget.
        let mut tex_ids: HashMap<String, u32> = HashMap::with_capacity(bundle.textures.len() + 1);
        for tex in &bundle.textures {
            if tex.id.ends_with("_sss") {
                continue;
            }
            let max_dim = if tex.id.contains("roughness") {
                256
            } else if tex.id.contains("alpha") {
                512
            } else if tex.id == "head_face_albedo" || tex.id == "head_albedo" || tex.id == "eyes_albedo" {
                1024
            } else {
                512
            };
            if let Ok(tid) = upload_texture_asset(&mut rt_scene, tex, max_dim) {
                tex_ids.insert(tex.id.clone(), tid);
            }
        }

        // Synthesize a 1x64 root-to-tip golden-blonde hair gradient texture (v=0 root -> v=1 tip).
        let hair_grad_tex = upload_hair_gradient_texture(&mut rt_scene).ok();

        let gpu_mats = bundle
            .materials
            .iter()
            .map(|spec| rt_scene.add_material(convert_character_material(spec, &tex_ids)))
            .collect::<Vec<_>>();

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];

        for (si, sub) in bundle.submeshes.iter().enumerate() {
            let mat_kind = bundle
                .materials
                .get(sub.material_id as usize)
                .map(|m| m.kind);
            // EyeCornea is handled via MAT_EYE's wet clearcoat on eye_iris/eye_sclera so shadow rays
            // through the cornea into the iris are never occluded as opaque dielectric geometry.
            if mat_kind == Some(MaterialKind::EyeCornea) {
                continue;
            }
            if mat_kind == Some(MaterialKind::Eyelash)
                && bundle
                    .materials
                    .get(sub.material_id as usize)
                    .is_some_and(|m| m.alpha_tex.is_none())
            {
                continue;
            }
            let (positions, normals, tangents) = match snapshot {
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
            let mat_id = gpu_mats
                .get(sub.material_id as usize)
                .copied()
                .unwrap_or(0);
            let tri_flags = if matches!(
                mat_kind,
                Some(MaterialKind::Cloth | MaterialKind::Hair | MaterialKind::Eyelash)
            ) {
                TRI_FLAG_DOUBLE_SIDED
            } else {
                0
            };
            let has_tangents = tangents.len() == positions.len();
            let has_uvs = sub.uvs.len() == positions.len();

            for &[ia, ib, ic] in &sub.indices {
                let (i0, i1, i2) = (ia as usize, ib as usize, ic as usize);
                if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                    continue;
                }
                let p0 = positions[i0];
                let p1 = positions[i1];
                let p2 = positions[i2];
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let area_v = cross_f32(e1, e2);
                if dot_f32(area_v, area_v) <= 1e-16 {
                    continue;
                }
                let fn_ = normalize_f32(area_v);
                let n0 = normalize_or(normals[i0], fn_);
                let n1 = normalize_or(normals[i1], fn_);
                let n2 = normalize_or(normals[i2], fn_);
                let uv0 = if has_uvs { sub.uvs[i0] } else { [0.0, 0.0] };
                let uv1 = if has_uvs { sub.uvs[i1] } else { [1.0, 0.0] };
                let uv2 = if has_uvs { sub.uvs[i2] } else { [0.0, 1.0] };
                let t0 = if has_tangents {
                    normalize_or([tangents[i0][0], tangents[i0][1], tangents[i0][2]], [1.0, 0.0, 0.0])
                } else {
                    [1.0, 0.0, 0.0]
                };
                let t1 = if has_tangents {
                    normalize_or([tangents[i1][0], tangents[i1][1], tangents[i1][2]], [1.0, 0.0, 0.0])
                } else {
                    [1.0, 0.0, 0.0]
                };
                let t2 = if has_tangents {
                    normalize_or([tangents[i2][0], tangents[i2][1], tangents[i2][2]], [1.0, 0.0, 0.0])
                } else {
                    [1.0, 0.0, 0.0]
                };
                let t_sign = if has_tangents { tangents[i0][3] } else { 1.0 };

                rt_scene.add_triangle_full(
                    p0, p1, p2, n0, n1, n2, t0, t1, t2, t_sign, uv0, uv1, uv2, tri_flags, mat_id,
                );
                for p in [p0, p1, p2] {
                    for c in 0..3 {
                        bmin[c] = bmin[c].min(p[c]);
                        bmax[c] = bmax[c].max(p[c]);
                    }
                }
            }
        }

        // Convert settled hair strands into continuous, parallel-transported 3-sided smooth tubes
        // (`BasisCurves` tube tessellation) — eliminates camera-facing ribbon starbursts & twists.
        if include_hair {
            let mut hair_mat_cache: HashMap<(u32, u16, u16, u16), u32> = HashMap::new();
            for (s_idx, strand) in bundle.hair.strands.iter().enumerate() {
                let pts = match snapshot {
                    Some(snap) => snap.strand_points[s_idx].as_slice(),
                    None => strand.points.as_slice(),
                };
                if pts.len() < 2 {
                    continue;
                }
                let key = (
                    strand.material_id,
                    (strand.melanin.clamp(0.0, 2.0) * 100.0).round() as u16,
                    (strand.pheomelanin.clamp(0.0, 2.0) * 100.0).round() as u16,
                    (strand.roughness.clamp(0.04, 1.0) * 100.0).round() as u16,
                );
                let hmat_id = *hair_mat_cache.entry(key).or_insert_with(|| {
                    let sigma_a = sigma_a_from_melanin(
                        f64::from(strand.melanin),
                        f64::from(strand.pheomelanin) * 0.45,
                    );
                    let col = [
                        ((-0.20 * sigma_a.x).exp() * 0.88).clamp(0.14, 0.90) as f32,
                        ((-0.22 * sigma_a.y).exp() * 0.84).clamp(0.11, 0.86) as f32,
                        ((-0.22 * sigma_a.z).exp() * 0.72).clamp(0.08, 0.78) as f32,
                    ];
                    let rough = strand.roughness.clamp(0.18, 0.60);
                    let mut gm = GpuRtMaterial::hair(col, rough, (rough * 1.15).clamp(0.12, 0.65), -0.04);
                    if let Some(gid) = hair_grad_tex {
                        gm = gm.with_albedo_tex(gid);
                    }
                    rt_scene.add_material(gm)
                });

                add_hair_strand_tube(&mut rt_scene, pts, &strand.radii, hmat_id);
            }
        }

        // Convert studio area lights (softboxes) into emissive quads in RtScene,
        // keeping quads outside the camera's forward view frustum with inverse-square irradiance compensation.
        let cam_eye = [
            panel.camera.eye[0] as f32,
            panel.camera.eye[1] as f32,
            panel.camera.eye[2] as f32,
        ];
        let cam_target = [
            panel.camera.target[0] as f32,
            panel.camera.target[1] as f32,
            panel.camera.target[2] as f32,
        ];
        let cam_fwd = normalize_f32([
            cam_target[0] - cam_eye[0],
            cam_target[1] - cam_eye[1],
            cam_target[2] - cam_eye[2],
        ]);
        let ls = panel.light_scale;
        for al in &bundle.turnaround.lighting.area_lights {
            let mut emit = [
                al.color_linear[0].max(0.0) * al.intensity.max(0.0) * ls[0].max(0.0),
                al.color_linear[1].max(0.0) * al.intensity.max(0.0) * ls[1].max(0.0),
                al.color_linear[2].max(0.0) * al.intensity.max(0.0) * ls[2].max(0.0),
            ];
            let u = normalize_f32(al.u_axis);
            let v = normalize_f32(al.v_axis);
            let hu = al.half_extents[0].abs();
            let hv = al.half_extents[1].abs();
            let orig_c = al.center;
            let mut c = orig_c;
            let rel_cam = [c[0] - cam_eye[0], c[1] - cam_eye[1], c[2] - cam_eye[2]];
            let fwd_dist = dot_f32(rel_cam, cam_fwd);
            if fwd_dist > -0.35 {
                let d_orig2 = (orig_c[0] - cam_target[0]).powi(2)
                    + (orig_c[1] - cam_target[1]).powi(2)
                    + (orig_c[2] - cam_target[2]).powi(2);
                let shift = fwd_dist + 0.65;
                c[0] -= cam_fwd[0] * shift;
                c[1] -= cam_fwd[1] * shift;
                c[2] -= cam_fwd[2] * shift;
                let d_new2 = (c[0] - cam_target[0]).powi(2)
                    + (c[1] - cam_target[1]).powi(2)
                    + (c[2] - cam_target[2]).powi(2);
                let comp = (d_new2 / d_orig2.max(0.25)).clamp(1.0, 6.0);
                emit[0] *= comp;
                emit[1] *= comp;
                emit[2] *= comp;
            }
            let lmat = rt_scene.add_material(GpuRtMaterial::emissive(emit));
            let p0 = [
                c[0] - u[0] * hu - v[0] * hv,
                c[1] - u[1] * hu - v[1] * hv,
                c[2] - u[2] * hu - v[2] * hv,
            ];
            let p1 = [
                c[0] + u[0] * hu - v[0] * hv,
                c[1] + u[1] * hu - v[1] * hv,
                c[2] + u[2] * hu - v[2] * hv,
            ];
            let p2 = [
                c[0] + u[0] * hu + v[0] * hv,
                c[1] + u[1] * hu + v[1] * hv,
                c[2] + u[2] * hu + v[2] * hv,
            ];
            let p3 = [
                c[0] - u[0] * hu + v[0] * hv,
                c[1] - u[1] * hu + v[1] * hv,
                c[2] - u[2] * hu + v[2] * hv,
            ];
            rt_scene.add_quad(p0, p1, p2, p3, lmat);
        }

        let dec = |c: [u8; 3]| -> [f32; 3] {
            [
                srgb_to_linear_f64(f64::from(c[0]) / 255.0) as f32,
                srgb_to_linear_f64(f64::from(c[1]) / 255.0) as f32,
                srgb_to_linear_f64(f64::from(c[2]) / 255.0) as f32,
            ]
        };
        let mid_lin = dec(bundle.turnaround.lighting.backdrop_mid_srgb);
        let bg_lin = [
            (mid_lin[0] * 1.45).clamp(0.75, 0.92),
            (mid_lin[1] * 1.45).clamp(0.75, 0.92),
            (mid_lin[2] * 1.45).clamp(0.75, 0.92),
        ];
        // Grounded neutral studio cyclorama floor + backdrop plane for crisp contact shadows and directional key/fill depth.
        let floor_y = if bmin[1].is_finite() { bmin[1] - 0.0005 } else { -0.0005 };
        let floor_mat = rt_scene.add_material(GpuRtMaterial::metallic_roughness(
            [
                (mid_lin[0] * 1.32).clamp(0.68, 0.88),
                (mid_lin[1] * 1.32).clamp(0.68, 0.88),
                (mid_lin[2] * 1.32).clamp(0.68, 0.88),
            ],
            0.0,
            0.90,
        ));
        rt_scene.add_quad(
            [-3.5, floor_y, -3.5],
            [3.5, floor_y, -3.5],
            [3.5, floor_y, 3.5],
            [-3.5, floor_y, 3.5],
            floor_mat,
        );

        rt_scene
            .ensure_lights_ready()
            .map_err(|e| format!("light extraction failed: {e}"))?;
        let scene_prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;
        let bvh_prep_ms = 0.0;

        let aspect = 16.0 / 9.0;
        let pinhole = crate::scene::Camera {
            eye: Vec3::new(panel.camera.eye[0], panel.camera.eye[1], panel.camera.eye[2]),
            look_at: Vec3::new(
                panel.camera.target[0],
                panel.camera.target[1],
                panel.camera.target[2],
            ),
            up: Vec3::new(panel.camera.up[0], panel.camera.up[1], panel.camera.up[2]),
            fov_y_deg: panel.camera.fov_y_deg,
        };
        let camera = ThinLensCamera::from_pinhole(&pinhole, 36.0, aspect, 0.0, None);

        let studio_dome = EnvironmentMap::studio_cyclorama_wrap(128, 64, bg_lin);
        let gpu_hdri = studio_dome.to_gpu_hdri().ok();
        let env = RtEnvironment {
            enabled: true,
            zenith: dec(bundle.turnaround.lighting.backdrop_top_srgb),
            horizon: mid_lin,
            sun_enabled: false,
            hdri_enabled: gpu_hdri.is_some(),
            hdri_intensity: 0.46,
            hdri_rotation_rad: 0.0,
            ..RtEnvironment::default()
        };

        let active_light_count = rt_scene.lights.len() + 1;
        let triangle_count = rt_scene.logical_triangle_count();
        Ok(Self {
            scene_id: NEXT_SCENE_ID.fetch_add(1, Ordering::Relaxed),
            triangle_count,
            prototype_count: rt_scene.prototypes.len(),
            instance_count: rt_scene.instances.len(),
            rt_scene,
            camera,
            env,
            hdri_dome: Some(studio_dome),
            gpu_hdri,
            bounds_min: bmin,
            bounds_max: bmax,
            authored_camera_count: bundle.turnaround.panels.len(),
            authored_light_count: bundle.turnaround.lighting.area_lights.len(),
            active_light_count,
            up_axis: "Y".to_owned(),
            scene_scale: 1.0,
            usd_backend: "bschar01".to_owned(),
            usd_selection_reason: "BSCHAR01 CharacterBundle".to_owned(),
            usd_load_ms: 0.0,
            scene_prep_ms,
            bvh_prep_ms,
        })
    }

    /// Loads an artist-authored `.glb` / `.vrm` character asset (with optional external PBR map
    /// directory such as `Map-COL.jpg`, `Map-SPEC.jpg`, `Infinite-Level_02_Tangent_SmoothUV.jpg`)
    /// into [`PreparedRtScene`] with calibrated 3-point softbox studio cyclorama lighting.
    pub fn load_glb_character(
        glb_path: &Path,
        tex_dir: Option<&Path>,
        framing: CharacterLookdevFraming,
    ) -> Result<Self, String> {
        let t_load = std::time::Instant::now();
        let bytes = fs::read(glb_path)
            .map_err(|e| format!("failed to read `{}`: {e}", glb_path.display()))?;
        let doc = import_glb(&bytes)
            .map_err(|e| format!("failed to parse GLB/VRM `{}`: {e}", glb_path.display()))?;
        let usd_load_ms = t_load.elapsed().as_secs_f64() * 1e3;

        let t_prep = std::time::Instant::now();
        Self::from_glb_document(&doc, glb_path, tex_dir, framing, usd_load_ms, t_prep)
    }

    fn from_glb_document(
        doc: &GlbDocument,
        glb_path: &Path,
        tex_dir: Option<&Path>,
        framing: CharacterLookdevFraming,
        usd_load_ms: f64,
        t_prep: std::time::Instant,
    ) -> Result<Self, String> {
        let is_vrm = doc.vrm.is_some();

        // Collect all drawable (node_world_matrix, mesh_idx) pairs (or unreferenced fallback).
        let mut instances: Vec<([[f64; 4]; 4], usize)> = Vec::new();
        for node in &doc.nodes {
            if let Some(mi) = node.mesh
                && mi < doc.meshes.len()
            {
                instances.push((node.world_matrix, mi));
            }
        }
        if instances.is_empty() {
            let id = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
            for mi in 0..doc.meshes.len() {
                instances.push((id, mi));
            }
        }

        // Scan raw bounds so multi-meter bust exports (e.g. LeePerrySmith ~8 units tall)
        // normalize cleanly to physical human meter scale for accurate Burley SSS radii.
        let mut raw_min = [f32::INFINITY; 3];
        let mut raw_max = [f32::NEG_INFINITY; 3];
        for (wm, mi) in &instances {
            for prim in &doc.meshes[*mi].primitives {
                for &p in &prim.positions {
                    let wp = xform_point(wm, p);
                    for c in 0..3 {
                        let f = wp[c] as f32;
                        if f.is_finite() {
                            raw_min[c] = raw_min[c].min(f);
                            raw_max[c] = raw_max[c].max(f);
                        }
                    }
                }
            }
        }
        let raw_h = if raw_min[1].is_finite() {
            (raw_max[1] - raw_min[1]).max(0.05)
        } else {
            1.0
        };
        let scale = if !is_vrm && raw_h > 2.6 {
            0.48 / f64::from(raw_h)
        } else {
            1.0
        };
        let shift_x = if !is_vrm {
            -0.5 * f64::from(raw_min[0] + raw_max[0]) * scale
        } else {
            0.0
        };
        let shift_y = if !is_vrm {
            -f64::from(raw_min[1]) * scale
        } else {
            0.0
        };
        let shift_z = if !is_vrm {
            -0.5 * f64::from(raw_min[2] + raw_max[2]) * scale
        } else {
            0.0
        };
        let to_world_pt = |wm: &[[f64; 4]; 4], p: [f32; 3]| -> [f32; 3] {
            let wp = xform_point(wm, p);
            [
                (wp[0] * scale + shift_x) as f32,
                (wp[1] * scale + shift_y) as f32,
                (wp[2] * scale + shift_z) as f32,
            ]
        };

        let many_images = doc.images.len() > 12;
        let mut rt_scene = RtScene::new();
        let mut img_tex_cache: HashMap<(usize, bool), u32> = HashMap::new();
        let mut get_glb_tex = |rt: &mut RtScene, tex_idx: usize, is_srgb: bool| -> Option<u32> {
            let img_idx = (*doc.textures.get(tex_idx)?)?;
            if let Some(&tid) = img_tex_cache.get(&(img_idx, is_srgb)) {
                return Some(tid);
            }
            let img_entry = doc.images.get(img_idx)?;
            if img_entry.data.is_empty() {
                return None;
            }
            let max_dim = if many_images {
                if is_srgb { 384 } else { 256 }
            } else {
                1024
            };
            let tid = upload_encoded_image_to_rt(
                rt,
                &img_entry.data.read().ok()?,
                img_entry.mime_type.as_deref(),
                is_srgb,
                max_dim,
            )?;
            img_tex_cache.insert((img_idx, is_srgb), tid);
            Some(tid)
        };

        // Optional external PBR maps (e.g. LeePerrySmith Map-COL / SPEC / Tangent_SmoothUV)
        let tex_root = tex_dir.or_else(|| glb_path.parent());
        let ext_albedo = tex_root.and_then(|d| {
            find_first_existing(d, &["Map-COL.jpg", "Map-COL.png", "albedo.jpg", "albedo.png"])
                .and_then(|p| fs::read(&p).ok())
                .and_then(|b| upload_encoded_image_to_rt(&mut rt_scene, &b, None, true, 1024))
        });
        let ext_normal = tex_root.and_then(|d| {
            find_first_existing(
                d,
                &[
                    "Infinite-Level_02_Tangent_SmoothUV.jpg",
                    "Infinite-Level_02_Tangent_SmoothUV.png",
                    "normal.jpg",
                    "normal.png",
                ],
            )
            .and_then(|p| fs::read(&p).ok())
            .and_then(|b| upload_encoded_image_to_rt(&mut rt_scene, &b, None, false, 1024))
        });
        let ext_roughness = tex_root.and_then(|d| {
            find_first_existing(d, &["Map-SPEC.jpg", "Map-SPEC.png", "roughness.jpg", "roughness.png"])
                .and_then(|p| fs::read(&p).ok())
                .and_then(|b| upload_spec_as_roughness_to_rt(&mut rt_scene, &b, 1024))
        });

        let mut gpu_mats: Vec<u32> = Vec::with_capacity(doc.materials.len().max(1));
        for mat in &doc.materials {
            let gpu_mat = convert_glb_material(
                mat,
                &mut rt_scene,
                &mut get_glb_tex,
                ext_albedo,
                ext_normal,
                ext_roughness,
            );
            gpu_mats.push(rt_scene.add_material(gpu_mat));
        }
        if gpu_mats.is_empty() {
            let mut m = GpuRtMaterial::skin([0.85, 0.68, 0.58], 0.42, 0.72, [0.95, 0.34, 0.18]);
            if let Some(tid) = ext_albedo {
                m = m.with_albedo_tex(tid);
                m.base_color = [1.0, 1.0, 1.0];
            }
            if let Some(nid) = ext_normal {
                m = m.with_normal_tex(nid, 0.65);
            }
            if let Some(rid) = ext_roughness {
                m = m.with_roughness_tex(rid);
            }
            gpu_mats.push(rt_scene.add_material(m));
        }

        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut face_min = [f32::INFINITY; 3];
        let mut face_max = [f32::NEG_INFINITY; 3];

        for (wm, mi) in &instances {
            let mesh = &doc.meshes[*mi];
            let is_face_mesh = mesh
                .name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains("face"));
            let det3 = mat3_det(wm);
            let flip_winding = det3 < 0.0;
            let norm_m = mat3_cofactor_transpose(wm);

            for prim in &mesh.primitives {
                if prim.positions.is_empty() || prim.indices.len() < 3 {
                    continue;
                }
                let mat_id = prim
                    .material
                    .and_then(|id| gpu_mats.get(id).copied())
                    .unwrap_or(gpu_mats[0]);
                let double_sided = doc
                    .materials
                    .get(prim.material.unwrap_or(0))
                    .is_some_and(|m| m.double_sided);
                let tri_flags = if double_sided { TRI_FLAG_DOUBLE_SIDED } else { 0 };

                let wpts: Vec<[f32; 3]> = prim
                    .positions
                    .iter()
                    .map(|&p| to_world_pt(wm, p))
                    .collect();
                let wnrms: Vec<[f32; 3]> = if prim.normals.len() == wpts.len() {
                    prim.normals
                        .iter()
                        .map(|&n| {
                            let d = xform_dir(&norm_m, n);
                            let v = if flip_winding {
                                [-d[0] as f32, -d[1] as f32, -d[2] as f32]
                            } else {
                                [d[0] as f32, d[1] as f32, d[2] as f32]
                            };
                            normalize_or(v, [0.0, 1.0, 0.0])
                        })
                        .collect()
                } else {
                    vec![[0.0, 1.0, 0.0]; wpts.len()]
                };
                let has_uvs = prim.texcoords.len() == wpts.len();
                // External Three.js/OBJ-convention JPG maps (e.g. LeePerrySmith Map-COL.jpg)
                // pair with bottom-up V (crown near v~1, neck near v~0); flip to glTF top-down V.
                let flip_v_external = has_uvs
                    && ext_albedo.is_some()
                    && !is_vrm
                    && {
                        let mut top_i = 0_usize;
                        let mut bot_i = 0_usize;
                        for (vi, p) in wpts.iter().enumerate() {
                            if p[1] > wpts[top_i][1] {
                                top_i = vi;
                            }
                            if p[1] < wpts[bot_i][1] {
                                bot_i = vi;
                            }
                        }
                        prim.texcoords[top_i][1] > 0.65 && prim.texcoords[bot_i][1] < 0.35
                    };
                let effective_uvs: Vec<[f32; 2]> = if flip_v_external {
                    prim.texcoords.iter().map(|&[u, v]| [u, 1.0 - v]).collect()
                } else {
                    prim.texcoords.clone()
                };
                let has_tangents = prim.tangents.len() == wpts.len();
                let computed_tangents = if !has_tangents && has_uvs {
                    Some(compute_smooth_vertex_tangents(
                        &wpts,
                        &wnrms,
                        &effective_uvs,
                        &prim.indices,
                        flip_winding,
                    ))
                } else {
                    None
                };

                for tri in prim.indices.as_chunks::<3>().0 {
                    let (i0, i1, i2) = if flip_winding {
                        (tri[0] as usize, tri[2] as usize, tri[1] as usize)
                    } else {
                        (tri[0] as usize, tri[1] as usize, tri[2] as usize)
                    };
                    if i0 >= wpts.len() || i1 >= wpts.len() || i2 >= wpts.len() {
                        continue;
                    }
                    let (p0, p1, p2) = (wpts[i0], wpts[i1], wpts[i2]);
                    if !all_finite3(p0) || !all_finite3(p1) || !all_finite3(p2) {
                        continue;
                    }
                    let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                    let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                    let area_v = cross_f32(e1, e2);
                    if dot_f32(area_v, area_v) <= 1e-18 {
                        continue;
                    }
                    let fn_ = normalize_f32(area_v);
                    let n0 = normalize_or(wnrms[i0], fn_);
                    let n1 = normalize_or(wnrms[i1], fn_);
                    let n2 = normalize_or(wnrms[i2], fn_);
                    let uv0 = if has_uvs { effective_uvs[i0] } else { [0.0, 0.0] };
                    let uv1 = if has_uvs { effective_uvs[i1] } else { [1.0, 0.0] };
                    let uv2 = if has_uvs { effective_uvs[i2] } else { [0.0, 1.0] };
                    let (t0, t1, t2, t_sign) = if has_tangents {
                        let d0 = xform_dir(&mat3_from_4x4(wm), [prim.tangents[i0][0], prim.tangents[i0][1], prim.tangents[i0][2]]);
                        let d1 = xform_dir(&mat3_from_4x4(wm), [prim.tangents[i1][0], prim.tangents[i1][1], prim.tangents[i1][2]]);
                        let d2 = xform_dir(&mat3_from_4x4(wm), [prim.tangents[i2][0], prim.tangents[i2][1], prim.tangents[i2][2]]);
                        (
                            normalize_or([d0[0] as f32, d0[1] as f32, d0[2] as f32], [1.0, 0.0, 0.0]),
                            normalize_or([d1[0] as f32, d1[1] as f32, d1[2] as f32], [1.0, 0.0, 0.0]),
                            normalize_or([d2[0] as f32, d2[1] as f32, d2[2] as f32], [1.0, 0.0, 0.0]),
                            prim.tangents[i0][3],
                        )
                    } else if let Some(ref ct) = computed_tangents {
                        (
                            [ct[i0][0], ct[i0][1], ct[i0][2]],
                            [ct[i1][0], ct[i1][1], ct[i1][2]],
                            [ct[i2][0], ct[i2][1], ct[i2][2]],
                            ct[i0][3],
                        )
                    } else {
                        ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0], 1.0)
                    };
                    rt_scene.add_triangle_full(
                        p0, p1, p2, n0, n1, n2, t0, t1, t2, t_sign, uv0, uv1, uv2, tri_flags, mat_id,
                    );
                    for p in [p0, p1, p2] {
                        for c in 0..3 {
                            bmin[c] = bmin[c].min(p[c]);
                            bmax[c] = bmax[c].max(p[c]);
                            if is_face_mesh {
                                face_min[c] = face_min[c].min(p[c]);
                                face_max[c] = face_max[c].max(p[c]);
                            }
                        }
                    }
                }
            }
        }

        if rt_scene.logical_triangle_count() == 0 {
            return Err("GLB/VRM stage produced zero valid triangles".into());
        }

        // Locate head/eye anchor using VRM humanoid bones or face mesh bounds.
        let mut head_anchor_y = bmax[1] - (bmax[1] - bmin[1]) * 0.25;
        let mut eye_anchor = [
            0.5 * (bmin[0] + bmax[0]),
            bmax[1] - (bmax[1] - bmin[1]) * 0.18,
            0.5 * (bmin[2] + bmax[2]),
        ];
        if face_min[1].is_finite() {
            head_anchor_y = 0.5 * (face_min[1] + face_max[1]);
            eye_anchor = [
                0.5 * (face_min[0] + face_max[0]),
                face_min[1] + (face_max[1] - face_min[1]) * 0.56,
                0.5 * (face_min[2] + face_max[2]),
            ];
        } else if !is_vrm {
            head_anchor_y = bmin[1] + (bmax[1] - bmin[1]) * 0.54;
            eye_anchor = [
                0.5 * (bmin[0] + bmax[0]),
                bmin[1] + (bmax[1] - bmin[1]) * 0.64,
                0.5 * (bmin[2] + bmax[2]) + (bmax[2] - bmin[2]) * 0.15,
            ];
        }
        if let Some(ref vrm) = doc.vrm
            && let (Some(&li), Some(&ri)) = (
                vrm.humanoid_bones.get("leftEye"),
                vrm.humanoid_bones.get("rightEye"),
            )
            && let (Some(ln), Some(rn)) = (doc.nodes.get(li), doc.nodes.get(ri))
        {
            eye_anchor = [
                0.5 * (ln.world_matrix[0][3] + rn.world_matrix[0][3]) as f32,
                0.5 * (ln.world_matrix[1][3] + rn.world_matrix[1][3]) as f32,
                0.5 * (ln.world_matrix[2][3] + rn.world_matrix[2][3]) as f32,
            ];
            head_anchor_y = eye_anchor[1] - 0.04;
        }

        // VRM 0.x models face -Z; glTF standard models (like LeePerrySmith) face +Z.
        let front_z: f64 = if is_vrm { -1.0 } else { 1.0 };
        let body_h = f64::from((bmax[1] - bmin[1]).max(0.2));
        let (target, eye, fov_deg) = match framing {
            CharacterLookdevFraming::FullBody => {
                let tgt = Vec3::new(
                    0.5 * f64::from(bmin[0] + bmax[0]),
                    f64::from(bmin[1]) + body_h * 0.52,
                    0.5 * f64::from(bmin[2] + bmax[2]),
                );
                let dist = body_h * 1.45;
                let e = Vec3::new(tgt.x + dist * 0.12, tgt.y + 0.05, tgt.z + front_z * dist);
                (tgt, e, 36.0)
            }
            CharacterLookdevFraming::HeadShoulders => {
                let tgt = if is_vrm {
                    Vec3::new(f64::from(eye_anchor[0]), f64::from(eye_anchor[1]) - 0.065, f64::from(eye_anchor[2]))
                } else {
                    Vec3::new(f64::from(eye_anchor[0]), f64::from(head_anchor_y), 0.0)
                };
                let dist = if is_vrm { 0.64 } else { 0.80 };
                let x_off = if is_vrm { -0.10 } else { 0.16 };
                let e = Vec3::new(tgt.x + x_off, tgt.y + 0.02, tgt.z + front_z * dist);
                (tgt, e, 34.0)
            }
            CharacterLookdevFraming::FaceCrop => {
                let tgt = Vec3::new(
                    f64::from(eye_anchor[0]),
                    f64::from(eye_anchor[1]) - 0.015,
                    if is_vrm { f64::from(eye_anchor[2]) - 0.03 } else { f64::from(eye_anchor[2]) },
                );
                let dist = if is_vrm { 0.34 } else { 0.44 };
                let x_off = if is_vrm { -0.025 } else { 0.055 };
                let e = Vec3::new(tgt.x + x_off, tgt.y + 0.008, tgt.z + front_z * dist);
                (tgt, e, 28.0)
            }
        };

        // Grounded neutral studio cyclorama floor + 3-point softbox lighting oriented to front_z.
        let floor_y = bmin[1] - 0.001;
        let floor_mat = rt_scene.add_material(GpuRtMaterial::metallic_roughness([0.52, 0.52, 0.54], 0.0, 0.88));
        rt_scene.add_quad(
            [-4.0, floor_y, -4.0],
            [4.0, floor_y, -4.0],
            [4.0, floor_y, 4.0],
            [-4.0, floor_y, 4.0],
            floor_mat,
        );

        let key_emit = rt_scene.add_material(GpuRtMaterial::emissive([5.8, 5.45, 4.95]));
        let fill_emit = rt_scene.add_material(GpuRtMaterial::emissive([2.2, 2.45, 2.95]));
        let rim_emit = rt_scene.add_material(GpuRtMaterial::emissive([4.2, 4.1, 4.0]));
        let cy = target.y as f32;
        let fz = front_z as f32;
        // Key softbox: front-right-upper quadrant
        add_oriented_softbox(&mut rt_scene, [0.95, cy + 0.65, fz * 1.15], [target.x as f32, cy, target.z as f32], 0.55, 0.65, key_emit);
        // Cool fill softbox: front-left
        add_oriented_softbox(&mut rt_scene, [-1.15, cy + 0.20, fz * 0.95], [target.x as f32, cy, target.z as f32], 0.70, 0.75, fill_emit);
        // Rim softbox: elevated rear-left-upper outside camera vertical FOV for crisp silhouette separation
        add_oriented_softbox(&mut rt_scene, [-0.85, cy + 1.25, -fz * 1.45], [target.x as f32, cy + 0.05, target.z as f32], 0.45, 0.35, rim_emit);

        rt_scene
            .ensure_lights_ready()
            .map_err(|e| format!("light extraction failed: {e}"))?;
        let scene_prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;

        let pinhole = crate::scene::Camera {
            eye,
            look_at: target,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: fov_deg,
        };
        let camera = ThinLensCamera::from_pinhole(&pinhole, 36.0, 16.0 / 9.0, 0.0, None);

        let studio_dome = EnvironmentMap::studio_cyclorama_wrap(128, 64, [0.36, 0.37, 0.40]);
        let gpu_hdri = studio_dome.to_gpu_hdri().ok();
        let env = RtEnvironment {
            enabled: true,
            zenith: [0.30, 0.32, 0.36],
            horizon: [0.22, 0.23, 0.26],
            sun_enabled: false,
            hdri_enabled: gpu_hdri.is_some(),
            hdri_intensity: 0.40,
            hdri_rotation_rad: 0.0,
            ..RtEnvironment::default()
        };

        let active_light_count = rt_scene.lights.len() + 1;
        let triangle_count = rt_scene.logical_triangle_count();
        Ok(Self {
            scene_id: NEXT_SCENE_ID.fetch_add(1, Ordering::Relaxed),
            triangle_count,
            prototype_count: rt_scene.prototypes.len(),
            instance_count: rt_scene.instances.len(),
            rt_scene,
            camera,
            env,
            hdri_dome: Some(studio_dome),
            gpu_hdri,
            bounds_min: bmin,
            bounds_max: bmax,
            authored_camera_count: 1,
            authored_light_count: 3,
            active_light_count,
            up_axis: "Y".to_owned(),
            scene_scale: scale,
            usd_backend: if is_vrm { "glb-vrm".to_owned() } else { "glb-pbr".to_owned() },
            usd_selection_reason: format!(
                "Section 14 open artist {} ({} meshes, {} textures)",
                glb_path.file_name().and_then(|s| s.to_str()).unwrap_or("character"),
                doc.meshes.len(),
                doc.images.len(),
            ),
            usd_load_ms,
            scene_prep_ms,
            bvh_prep_ms: 0.0,
        })
    }

    /// Executes the unified GPU or CPU path tracer using a single-shot [`RenderSession`].
    /// For warm multi-frame rendering without re-initializing GPU/OIDN/OCIO state, prefer [`RenderSession::render`].
    pub fn render(&mut self, params: &RtJobParams) -> Result<RtJobOutput, String> {
        let mut session = RenderSession::new();
        session.render(self, params)
    }
}

// Linear RGBA pixels, elapsed milliseconds, selected denoiser and selection reason.
type DenoisedFrame = (Vec<[f32; 4]>, f64, String, String);

type Pixels<'a> = &'a [[f32; 4]];

/// The same picture with only these samples.
fn only(options: &RtRenderOptions, samples: Range<u32>) -> RtRenderOptions {
    RtRenderOptions {
        params: RtRenderParams {
            samples_per_dispatch: samples.len() as u32,
            sample_offset: samples.start,
            reset_accum: samples.start == 0,
            ..options.params
        },
        ..*options
    }
}

/// What helps to clean a picture.
struct Aux<'a> {
    albedo: Option<&'a [[f32; 4]]>,
    normal: Option<&'a [[f32; 4]]>,
    /// Whether they are without noise themselves.
    clean: bool,
    depth: Option<&'a [f32]>,
    /// What each half of the samples saw, if [`DenoiserMode::halves`] asked for it. With one sample there
    /// is only one.
    halves: Option<(Pixels<'a>, Option<Pixels<'a>>)>,
    samples: u32,
    on_card: bool,
}

/// Persistent rendering session caching GPU device/pipelines, uploaded scene/BLAS/TLAS,
/// baked `65^3` ACES2/Khronos LUTs, and persistent `OidnDenoiser` CUDA/CPU device + filter buffers
/// across warm renders.
pub struct RenderSession {
    gpu: Option<GpuPathTracer>,
    uploaded_scene_id: Option<u64>,
    uploaded_rt_backend: Option<RayTracingBackend>,
    uploaded_lut_key: Option<(ColorPipeline, u32)>,
    uploaded_hdri_scene_id: Option<u64>,
    aces_ctx: Option<Aces2ColorContext>,
    khronos_lut: Option<GpuLut3D>,
    oidn_selector: Option<DenoiserSelector>,
    oidn_cuda: Option<OidnDenoiser>,
    oidn_cpu: Option<OidnDenoiser>,
    /// Our own net on the graphics card.
    own: Option<CleanNet>,
}

impl Default for RenderSession {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderSession {
    #[must_use]
    pub fn new() -> Self {
        Self {
            gpu: None,
            uploaded_scene_id: None,
            uploaded_rt_backend: None,
            uploaded_lut_key: None,
            uploaded_hdri_scene_id: None,
            aces_ctx: None,
            khronos_lut: None,
            oidn_selector: None,
            oidn_cuda: None,
            oidn_cpu: None,
            own: None,
        }
    }

    fn needs_upload(&self, scene_id: u64, active_rt: RayTracingBackend) -> bool {
        self.uploaded_scene_id != Some(scene_id) || self.uploaded_rt_backend != Some(active_rt)
    }

    /// Invalidates cached scene upload state (e.g. if `scene.rt_scene` was mutated externally).
    pub fn invalidate_scene(&mut self) {
        self.uploaded_scene_id = None;
        self.uploaded_hdri_scene_id = None;
    }

    /// Updates instance transforms/materials on an already-uploaded instanced scene via TLAS-only rebuild.
    pub fn update_tlas_instances(
        &mut self,
        scene: &mut PreparedRtScene,
        instances: &[RtInstance],
    ) -> Result<f64, String> {
        if self.uploaded_scene_id != Some(scene.scene_id) {
            return Err("scene is not currently uploaded to this RenderSession".to_owned());
        }
        let pt = self
            .gpu
            .as_mut()
            .ok_or_else(|| "GpuPathTracer not initialized".to_owned())?;
        scene.rt_scene.instances = instances.to_vec();
        pt.update_tlas_instances(instances)
            .map_err(|e| format!("TLAS update failed: {e}"))
    }

    fn ensure_aces(&mut self) -> Result<&Aces2ColorContext, String> {
        if self.aces_ctx.is_none() {
            self.aces_ctx = Some(Aces2ColorContext::new(65)?);
        }
        Ok(self.aces_ctx.as_ref().expect("aces_ctx initialized"))
    }

    fn ensure_khronos_lut(&mut self) -> Result<&GpuLut3D, String> {
        if self.khronos_lut.is_none() {
            let cached = if let Some(lut) = KHRONOS_LUT65_CACHE.get() {
                lut.clone()
            } else {
                let lut = bake_khronos_gpu_lut3d(65)?;
                let _ = KHRONOS_LUT65_CACHE.set(lut.clone());
                lut
            };
            self.khronos_lut = Some(cached);
        }
        Ok(self.khronos_lut.as_ref().expect("khronos_lut initialized"))
    }

    fn ensure_gpu(&mut self, rt_backend: RayTracingBackend) -> Result<&mut GpuPathTracer, String> {
        let need_new = match self.gpu.as_ref() {
            None => true,
            Some(pt) => {
                rt_backend == RayTracingBackend::HardwareRayQuery && !pt.supports_hardware_ray_query()
            }
        };
        if need_new {
            let pt = GpuPathTracer::with_rt_backend(rt_backend)
                .map_err(|e| format!("failed to initialize GpuPathTracer: {e}"))?;
            self.gpu = Some(pt);
            self.uploaded_scene_id = None;
            self.uploaded_rt_backend = None;
            self.uploaded_lut_key = None;
            self.uploaded_hdri_scene_id = None;
        }
        let pt = self.gpu.as_mut().expect("gpu initialized");
        pt.set_rt_backend(rt_backend)
            .map_err(|e| format!("set_rt_backend failed: {e}"))?;
        Ok(pt)
    }

    fn get_or_init_oidn(&mut self, pref: OidnDevicePreference) -> Result<&OidnDenoiser, String> {
        match pref {
            OidnDevicePreference::Cuda => {
                if self.oidn_cuda.is_none() {
                    let d = OidnDenoiser::discover(OidnConfig {
                        device: OidnDevicePreference::Cuda,
                        ..OidnConfig::default()
                    })
                    .map_err(|e| format!("OIDN 2.5.1 CUDA unavailable: {e}"))?;
                    self.oidn_cuda = Some(d);
                }
                Ok(self.oidn_cuda.as_ref().expect("oidn_cuda initialized"))
            }
            OidnDevicePreference::Cpu | OidnDevicePreference::Auto => {
                if self.oidn_cpu.is_none() {
                    let d = OidnDenoiser::discover(OidnConfig {
                        device: OidnDevicePreference::Cpu,
                        ..OidnConfig::default()
                    })
                    .map_err(|e| format!("OIDN 2.5.1 CPU unavailable: {e}"))?;
                    self.oidn_cpu = Some(d);
                }
                Ok(self.oidn_cpu.as_ref().expect("oidn_cpu initialized"))
            }
        }
    }

    /// Cleans with our own net.
    fn clean_ourselves(
        &mut self,
        (width, height): (u32, u32),
        aux: &Aux<'_>,
    ) -> Result<(Vec<f32>, String), String> {
        let missing = || format!("a part of the {width}x{height} picture is missing");
        if aux.on_card && self.own.is_none() {
            // Without it the processor does the same.
            self.own = gpu::shared_context()
                .and_then(|context| CleanNet::new(context, Net::ours()))
                .ok();
        }
        let noisy = Noisy {
            wide: width,
            samples: aux.samples,
            halves: aux.halves.ok_or_else(missing)?,
            albedo: aux.albedo.ok_or_else(missing)?,
            normal: aux.normal.ok_or_else(missing)?,
            depth: aux.depth.ok_or_else(missing)?,
            sharp: aux.clean,
        };
        cleaning::clean(&noisy, self.own.as_ref().filter(|_| aux.on_card))
    }

    fn denoise_cached(
        &mut self,
        width: u32,
        height: u32,
        beauty_rgba32f: &[[f32; 4]],
        aux: Aux<'_>,
        mode: DenoiserMode,
    ) -> Result<DenoisedFrame, String> {
        let px = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "denoiser image dimensions overflow".to_string())?;
        if beauty_rgba32f.len() != px {
            return Err(format!(
                "beauty buffer length {} != expected {px} ({width}x{height})",
                beauty_rgba32f.len()
            ));
        }
        if mode == DenoiserMode::None {
            return Ok((
                beauty_rgba32f.to_vec(),
                0.0,
                "none".to_owned(),
                "denoising disabled".to_owned(),
            ));
        }

        let beauty_flat = beauty_rgba32f.as_flattened();
        let albedo_flat = aux.albedo.map(<[[f32; 4]]>::as_flattened);
        let normal_flat = aux.normal.map(<[[f32; 4]]>::as_flattened);
        let input = DenoiseInput {
            width,
            height,
            beauty_rgba32f: beauty_flat,
            albedo: albedo_flat.map(AovBuffer::rgba32f),
            normal: normal_flat.map(AovBuffer::rgba32f),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        };

        let t0 = std::time::Instant::now();
        let (mut denoised_vec, used_label, reason) = match mode {
            DenoiserMode::None => unreachable!(),
            DenoiserMode::Own => {
                let (out, place) = self.clean_ourselves((width, height), &aux)?;
                (out, "own".to_owned(), format!("our own net was asked for, {place}"))
            }
            DenoiserMode::ATrous => {
                let d = JointATrousDenoiser::default();
                let out = d
                    .denoise(&input)
                    .map_err(|e| format!("JointATrousDenoiser failed: {e}"))?;
                (
                    out.rgba32f,
                    "joint-atrous".to_owned(),
                    "explicit JointATrousDenoiser requested".to_owned(),
                )
            }
            DenoiserMode::OidnCuda => {
                let d = self.get_or_init_oidn(OidnDevicePreference::Cuda)?;
                let out = d
                    .denoise_with_aux(&input, aux.clean)
                    .map_err(|e| format!("OIDN 2.5.1 CUDA denoise failed: {e}"))?;
                (
                    out.rgba32f,
                    "oidn-cuda".to_owned(),
                    format!("explicit OIDN 2.5.1 CUDA ({})", d.device_description()),
                )
            }
            DenoiserMode::OidnCpu => {
                let d = self.get_or_init_oidn(OidnDevicePreference::Cpu)?;
                let out = d
                    .denoise_with_aux(&input, aux.clean)
                    .map_err(|e| format!("OIDN 2.5.1 CPU denoise failed: {e}"))?;
                (
                    out.rgba32f,
                    "oidn-cpu".to_owned(),
                    format!("explicit OIDN 2.5.1 CPU ({})", d.device_description()),
                )
            }
            DenoiserMode::OidnDetail => {
                let d = self.get_or_init_oidn(OidnDevicePreference::Cuda)?;
                let mut out = d
                    .denoise_with_aux(&input, aux.clean)
                    .map_err(|e| format!("OIDN 2.5.1 CUDA denoise failed: {e}"))?;
                restore_detail_over_oidn(
                    width,
                    height,
                    beauty_flat,
                    &mut out.rgba32f,
                    input.albedo,
                    input.normal,
                    DetailPreservingOidnConfig::default(),
                )
                .map_err(|e| format!("detail-preserving OIDN blend failed: {e}"))?;
                (
                    out.rgba32f,
                    "oidn-detail".to_owned(),
                    format!(
                        "explicit detail-preserving OIDN 2.5.1 CUDA ({})",
                        d.device_description()
                    ),
                )
            }
            DenoiserMode::Auto => {
                if self.oidn_selector.is_none() {
                    self.oidn_selector = Some(DenoiserSelector::probe_runtime());
                }
                let selector = *self.oidn_selector.as_ref().expect("selector initialized");
                let workload = DenoiserWorkload {
                    width,
                    height,
                    frame_count: 1,
                    has_albedo: albedo_flat.is_some(),
                    has_normal: normal_flat.is_some(),
                    has_temporal_history: false,
                    prefer_quality: true,
                };
                let decision = selector.select(workload);
                match decision.backend {
                    DenoiserBackendKind::JointATrous => {
                        // What the selector says here is about the filter; our own net is better and
                        // faster than that.
                        let (out, place) = self.clean_ourselves((width, height), &aux)?;
                        let why = if selector.capabilities().oidn_staged {
                            "small picture or no device for Open Image Denoise"
                        } else {
                            "Open Image Denoise is not there"
                        };
                        (out, "own".to_owned(), format!("{why}: our own net, {place}"))
                    }
                    DenoiserBackendKind::OidnCuda | DenoiserBackendKind::OidnCpu => {
                        let pref = if decision.backend == DenoiserBackendKind::OidnCuda {
                            OidnDevicePreference::Cuda
                        } else {
                            OidnDevicePreference::Cpu
                        };
                        let res = self
                            .get_or_init_oidn(pref)
                            .and_then(|d| d.denoise_with_aux(&input, aux.clean).map_err(|e| e.to_string()));
                        match res {
                            Ok(mut out) => {
                                if input.albedo.is_some() || input.normal.is_some() {
                                    let _ = restore_detail_over_oidn(
                                        width,
                                        height,
                                        beauty_flat,
                                        &mut out.rgba32f,
                                        input.albedo,
                                        input.normal,
                                        DetailPreservingOidnConfig::default(),
                                    );
                                }
                                let lbl = if decision.backend == DenoiserBackendKind::OidnCuda {
                                    "oidn-detail-cuda"
                                } else {
                                    "oidn-detail-cpu"
                                };
                                (out.rgba32f, lbl.to_owned(), decision.reason)
                            }
                            Err(err) => {
                                let (out, place) = self
                                    .clean_ourselves((width, height), &aux)
                                    .map_err(|e| format!("our own net failed after `{err}`: {e}"))?;
                                (
                                    out,
                                    "own".to_owned(),
                                    format!(
                                        "{} runtime denoise failed ({err}); our own net instead, {place}",
                                        backend_label(decision.backend)
                                    ),
                                )
                            }
                        }
                    }
                }
            }
        };
        let denoise_ms = t0.elapsed().as_secs_f64() * 1e3;

        let mut rgba = Vec::with_capacity(px);
        for (idx, chunk) in denoised_vec.as_chunks::<4>().0.iter().enumerate() {
            let mut p = *chunk;
            p[3] = beauty_rgba32f[idx][3];
            rgba.push(p);
        }
        let _ = &mut denoised_vec;
        Ok((rgba, denoise_ms, used_label, reason))
    }

    /// Renders `scene` using cached GPU, LUT, and OIDN state where unchanged.
    pub fn render(
        &mut self,
        scene: &mut PreparedRtScene,
        params: &RtJobParams,
    ) -> Result<RtJobOutput, String> {
        let aspect = f64::from(params.width.max(1)) / f64::from(params.height.max(1));
        let rt_cam: RtCamera = scene.camera.to_rt_camera(aspect);
        // Behind a lens each sample sees another point, so what is out of focus has noise there too.
        let clean_aux = rt_cam.aperture_radius == 0.0;

        let effective_denoiser = params.effective_denoiser_mode();
        let need_aovs = params.output_aovs || effective_denoiser != DenoiserMode::None;
        // So many samples are traced first and seen by themselves.
        let half = if effective_denoiser.halves() { params.spp / 2 } else { 0 };

        match params.backend {
            RenderBackend::Gpu => {
                match params.color_pipeline {
                    ColorPipeline::OcioAces2 => {
                        self.ensure_aces()?;
                    }
                    ColorPipeline::Khronos => {
                        self.ensure_khronos_lut()?;
                    }
                }
                let active_rt = self.ensure_gpu(params.rt_backend)?.active_rt_backend();
                let need_upload = self.needs_upload(scene.scene_id, active_rt);

                let gpu_upload_ms = if need_upload {
                    let t_up = std::time::Instant::now();
                    self.gpu
                        .as_mut()
                        .unwrap()
                        .upload_scene(&mut scene.rt_scene)
                        .map_err(|e| format!("GPU upload_scene failed: {e}"))?;
                    self.uploaded_scene_id = Some(scene.scene_id);
                    self.uploaded_rt_backend = Some(active_rt);
                    self.uploaded_hdri_scene_id = None;
                    self.uploaded_lut_key = None;
                    t_up.elapsed().as_secs_f64() * 1e3
                } else {
                    0.0
                };

                let pt = self.gpu.as_mut().unwrap();
                let adapter_name = format!("{} ({})", pt.adapter_name(), pt.backend());
                let accel_stats = pt.last_accel_build_stats().unwrap_or_default();
                let bvh_prep_ms = if need_upload {
                    scene.bvh_prep_ms + accel_stats.bvh_build_ms
                } else {
                    0.0
                };

                if scene.env.hdri_enabled
                    && self.uploaded_hdri_scene_id != Some(scene.scene_id)
                    && let Some(ref hdri) = scene.gpu_hdri
                {
                    pt.set_hdri_env(Some(hdri))
                        .map_err(|e| format!("GPU set_hdri_env failed: {e}"))?;
                    self.uploaded_hdri_scene_id = Some(scene.scene_id);
                }

                let desired_lut_key = (params.color_pipeline, 65_u32);
                if self.uploaded_lut_key != Some(desired_lut_key) {
                    match params.color_pipeline {
                        ColorPipeline::OcioAces2 => {
                            let ctx = self.aces_ctx.as_ref().unwrap();
                            pt.set_lut3d(Some(&ctx.gpu_lut))
                                .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                        }
                        ColorPipeline::Khronos => {
                            let klut = self.khronos_lut.as_ref().unwrap();
                            pt.set_lut3d(Some(klut))
                                .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                        }
                    }
                    self.uploaded_lut_key = Some(desired_lut_key);
                }
                let tone_map = RtToneMapMode::Lut3D;

                let rt_options = RtRenderOptions {
                    params: RtRenderParams {
                        width: params.width,
                        height: params.height,
                        samples_per_dispatch: params.spp,
                        sample_offset: 0,
                        max_bounces: params.max_bounces,
                        base_seed: params.seed,
                        reset_accum: true,
                        exposure_scale: params.exposure_scale,
                        tone_map,
                        readback_hdr: true,
                    },
                    exposure_ev: params.exposure_ev,
                    white_balance_temp_k: params.white_balance_temp_k,
                    white_balance_tint: params.white_balance_tint,
                    output_aovs: need_aovs,
                    readback_display: effective_denoiser == DenoiserMode::None,
                };
                let t_trace_all = std::time::Instant::now();
                let mut trace = |samples: Range<u32>| {
                    pt.render_with_options(&rt_cam, &scene.env, &only(&rt_options, samples))
                        .map_err(|e| format!("GPU render failed: {e}"))
                };
                let first = (half > 0).then(|| trace(0..half)).transpose()?;
                // The card goes on with the sum of the first ones.
                let mut out = trace(half..params.spp)?;
                if let Some(first) = &first {
                    cleaning::count(first, &mut out);
                }
                let total_gpu_exec_ms = t_trace_all.elapsed().as_secs_f64() * 1e3;
                let readback_ms = (total_gpu_exec_ms - out.wall_ms).max(0.0);
                let raw_hdr = out.hdr_rgba32f.unwrap_or_default();
                let albedo_aov = out.albedo_aov;
                let normal_aov = out.normal_aov;
                let halves = first.and_then(|first| first.hdr_rgba32f).map(|first| {
                    let rest = cleaning::rest(&raw_hdr, &first, half, params.spp);
                    (first, rest)
                });

                let (
                    hdr,
                    display_rgba8,
                    noisy_hdr_rgba32f,
                    denoise_ms,
                    display_encode_ms,
                    denoiser_used,
                    denoiser_reason,
                ) = if effective_denoiser != DenoiserMode::None {
                    let (denoised_hdr, d_ms, used, reason) = self.denoise_cached(
                        out.width,
                        out.height,
                        &raw_hdr,
                        Aux {
                            albedo: albedo_aov.as_deref(),
                            normal: normal_aov.as_deref(),
                            clean: clean_aux,
                            depth: out.depth_aov.as_deref(),
                            halves: Some(match &halves {
                                Some((first, second)) => (first, Some(second)),
                                None => (&raw_hdr, None),
                            }),
                            samples: params.spp,
                            on_card: true,
                        },
                        effective_denoiser,
                    )?;
                    let t_disp = std::time::Instant::now();
                    let disp = encode_display_rgba8(
                        out.width,
                        out.height,
                        &denoised_hdr,
                        params.color_pipeline,
                        self.aces_ctx.as_ref(),
                    )?;
                    let disp_ms = t_disp.elapsed().as_secs_f64() * 1e3;
                    (denoised_hdr, disp, Some(raw_hdr), d_ms, disp_ms, used, reason)
                } else {
                    (
                        raw_hdr,
                        out.display_rgba8,
                        None,
                        0.0,
                        0.0,
                        "none".to_owned(),
                        "denoising disabled".to_owned(),
                    )
                };
                let output_sha256 = sha256_hex(&display_rgba8);

                Ok(RtJobOutput {
                    width: out.width,
                    height: out.height,
                    spp: out.total_samples,
                    backend: RenderBackend::Gpu,
                    active_rt_backend: out.active_backend,
                    adapter_name,
                    color_pipeline: params.color_pipeline,
                    triangle_count: scene.triangle_count,
                    total_rays: out.total_rays,
                    wall_ms: out.wall_ms,
                    mrays_per_sec: out.mrays_per_sec,
                    peak_rss_mib: peak_rss_mib(),
                    accel_stats,
                    denoised: effective_denoiser != DenoiserMode::None,
                    denoiser_used,
                    denoiser_reason,
                    denoise_ms,
                    stage_timings: StageTimings {
                        usd_load_ms: scene.usd_load_ms,
                        scene_prep_ms: scene.scene_prep_ms,
                        bvh_prep_ms,
                        gpu_upload_ms,
                        trace_ms: out.wall_ms,
                        readback_ms,
                        denoise_ms,
                        display_encode_ms,
                    },
                    output_sha256,
                    camera_count: scene.authored_camera_count.max(1),
                    light_count: scene.active_light_count,
                    display_rgba8,
                    hdr_rgba32f: hdr,
                    noisy_hdr_rgba32f,
                    albedo_aov: if params.output_aovs { albedo_aov } else { None },
                    normal_aov: if params.output_aovs { normal_aov } else { None },
                })
            }
            RenderBackend::Cpu => {
                if params.color_pipeline == ColorPipeline::OcioAces2 {
                    self.ensure_aces()?;
                }
                let rt_options = RtRenderOptions {
                    params: RtRenderParams {
                        width: params.width,
                        height: params.height,
                        samples_per_dispatch: params.spp,
                        sample_offset: 0,
                        max_bounces: params.max_bounces,
                        base_seed: params.seed,
                        reset_accum: true,
                        exposure_scale: params.exposure_scale,
                        tone_map: RtToneMapMode::RawSrgb,
                        readback_hdr: true,
                    },
                    exposure_ev: params.exposure_ev,
                    white_balance_temp_k: params.white_balance_temp_k,
                    white_balance_tint: params.white_balance_tint,
                    output_aovs: need_aovs,
                    readback_display: false,
                };
                let accel = TreeAccel::for_use(&scene.rt_scene, Use::Rays(rays_expected(&rt_options.params)))
                    .map_err(|e| e.to_string())?;
                let bvh_prep_ms = accel.build_ms();
                let gpu_hdri_ref = if scene.env.hdri_enabled {
                    scene.gpu_hdri.as_ref()
                } else {
                    None
                };
                let trace = |samples: Range<u32>| {
                    cpu_trace_with_accel(
                        &scene.rt_scene,
                        &accel,
                        &rt_cam,
                        &scene.env,
                        gpu_hdri_ref,
                        None,
                        &only(&rt_options, samples),
                    )
                    .map_err(|e| format!("CPU render failed: {e}"))
                };
                let first = (half > 0).then(|| trace(0..half)).transpose()?;
                let mut out = trace(half..params.spp)?;
                let mut halves = None;
                if let Some(first) = first {
                    let second = out.hdr_rgba32f.clone().unwrap_or_default();
                    out = cleaning::together(&first, out);
                    halves = first.hdr_rgba32f.map(|first| (first, second));
                }
                let raw_hdr = out.hdr_rgba32f.unwrap_or_default();
                let albedo_aov = out.albedo_aov;
                let normal_aov = out.normal_aov;

                let (
                    hdr,
                    noisy_hdr_rgba32f,
                    denoise_ms,
                    denoiser_used,
                    denoiser_reason,
                ) = if effective_denoiser != DenoiserMode::None {
                    let (denoised_hdr, d_ms, used, reason) = self.denoise_cached(
                        out.width,
                        out.height,
                        &raw_hdr,
                        Aux {
                            albedo: albedo_aov.as_deref(),
                            normal: normal_aov.as_deref(),
                            clean: clean_aux,
                            depth: out.depth_aov.as_deref(),
                            halves: Some(match &halves {
                                Some((first, second)) => (first, Some(second)),
                                None => (&raw_hdr, None),
                            }),
                            samples: params.spp,
                            on_card: false,
                        },
                        effective_denoiser,
                    )?;
                    (denoised_hdr, Some(raw_hdr), d_ms, used, reason)
                } else {
                    (
                        raw_hdr,
                        None,
                        0.0,
                        "none".to_owned(),
                        "denoising disabled".to_owned(),
                    )
                };

                let t_color = std::time::Instant::now();
                let display_rgba8 = encode_display_rgba8(
                    params.width,
                    params.height,
                    &hdr,
                    params.color_pipeline,
                    self.aces_ctx.as_ref(),
                )?;
                let color_ms = t_color.elapsed().as_secs_f64() * 1e3;
                let wall_ms = out.wall_ms + color_ms + denoise_ms;
                let mrays_per_sec = (out.total_rays as f64 / 1e6) / (wall_ms * 1e-3).max(1e-9);
                let output_sha256 = sha256_hex(&display_rgba8);

                Ok(RtJobOutput {
                    width: out.width,
                    height: out.height,
                    spp: out.total_samples,
                    backend: RenderBackend::Cpu,
                    active_rt_backend: RayTracingBackend::ComputeBvh,
                    adapter_name: format!("{} + OCIO2.6 parallel", accel.backend_label()),
                    color_pipeline: params.color_pipeline,
                    triangle_count: scene.triangle_count,
                    total_rays: out.total_rays,
                    wall_ms,
                    mrays_per_sec,
                    peak_rss_mib: peak_rss_mib(),
                    accel_stats: AccelBuildStats {
                        backend: RayTracingBackend::ComputeBvh,
                        tri_count: scene.triangle_count as u32,
                        bvh_build_ms: accel.build_ms(),
                        blas_build_ms: accel.blas_build_ms(),
                        tlas_build_ms: accel.tlas_build_ms(),
                        blas_count: accel.blas_count(),
                        instance_count: accel.instance_count(),
                    },
                    denoised: effective_denoiser != DenoiserMode::None,
                    denoiser_used,
                    denoiser_reason,
                    denoise_ms,
                    stage_timings: StageTimings {
                        usd_load_ms: scene.usd_load_ms,
                        scene_prep_ms: scene.scene_prep_ms,
                        bvh_prep_ms,
                        gpu_upload_ms: 0.0,
                        trace_ms: out.wall_ms,
                        readback_ms: 0.0,
                        denoise_ms,
                        display_encode_ms: color_ms,
                    },
                    output_sha256,
                    camera_count: scene.authored_camera_count.max(1),
                    light_count: scene.active_light_count,
                    display_rgba8,
                    hdr_rgba32f: hdr,
                    noisy_hdr_rgba32f,
                    albedo_aov: if params.output_aovs { albedo_aov } else { None },
                    normal_aov: if params.output_aovs { normal_aov } else { None },
                })
            }
        }
    }
}

/// Tessellates one hair strand into a continuous 3-sided parallel-transported (Bishop frame)
/// cylindrical tube (`BasisCurves` tube mesh) so strands never exhibit camera-facing ribbon
/// starbursts, bowtie twists, or segment gaps at any viewing angle.
fn add_hair_strand_tube(rt_scene: &mut RtScene, pts: &[[f32; 3]], radii: &[f32], mat_id: u32) {
    let n_pts = pts.len();
    if n_pts < 2 {
        return;
    }
    let seg_count = (n_pts - 1) as f32;
    let mut tangents = Vec::with_capacity(n_pts);
    for k in 0..n_pts {
        let dir = if k == 0 {
            [pts[1][0] - pts[0][0], pts[1][1] - pts[0][1], pts[1][2] - pts[0][2]]
        } else if k + 1 == n_pts {
            [
                pts[k][0] - pts[k - 1][0],
                pts[k][1] - pts[k - 1][1],
                pts[k][2] - pts[k - 1][2],
            ]
        } else {
            [
                pts[k + 1][0] - pts[k - 1][0],
                pts[k + 1][1] - pts[k - 1][1],
                pts[k + 1][2] - pts[k - 1][2],
            ]
        };
        tangents.push(normalize_or(dir, [0.0, -1.0, 0.0]));
    }

    // Initial Bishop frame perpendicular to tangents[0]
    let t0 = tangents[0];
    let seed_ax = if t0[2].abs() < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let mut u_ax = normalize_f32(cross_f32(t0, seed_ax));
    let mut v_ax = normalize_f32(cross_f32(t0, u_ax));

    const SIDES: usize = 3;
    const COS_ANG: [f32; 3] = [1.0, -0.5, -0.5];
    const SIN_ANG: [f32; 3] = [0.0, 0.866_025_4, -0.866_025_4];

    let mut rings_p: Vec<[[f32; 3]; SIDES]> = Vec::with_capacity(n_pts);
    let mut rings_n: Vec<[[f32; 3]; SIDES]> = Vec::with_capacity(n_pts);
    for k in 0..n_pts {
        let tk = tangents[k];
        if k > 0 {
            // Parallel transport u_ax onto plane perpendicular to tk
            let dot_tu = dot_f32(u_ax, tk);
            let proj = [
                u_ax[0] - tk[0] * dot_tu,
                u_ax[1] - tk[1] * dot_tu,
                u_ax[2] - tk[2] * dot_tu,
            ];
            u_ax = normalize_or(proj, u_ax);
            v_ax = normalize_or(cross_f32(tk, u_ax), v_ax);
        }
        let r = radii
            .get(k)
            .copied()
            .unwrap_or(0.00055)
            .clamp(0.00025, 0.015);
        let center = pts[k];
        let mut rp = [[0.0_f32; 3]; SIDES];
        let mut rn = [[0.0_f32; 3]; SIDES];
        for s in 0..SIDES {
            let nx = u_ax[0] * COS_ANG[s] + v_ax[0] * SIN_ANG[s];
            let ny = u_ax[1] * COS_ANG[s] + v_ax[1] * SIN_ANG[s];
            let nz = u_ax[2] * COS_ANG[s] + v_ax[2] * SIN_ANG[s];
            rn[s] = normalize_f32([nx, ny, nz]);
            rp[s] = [
                center[0] + rn[s][0] * r,
                center[1] + rn[s][1] * r,
                center[2] + rn[s][2] * r,
            ];
        }
        rings_p.push(rp);
        rings_n.push(rn);
    }

    for k in 0..(n_pts - 1) {
        let p_a = &rings_p[k];
        let p_b = &rings_p[k + 1];
        let n_a = &rings_n[k];
        let n_b = &rings_n[k + 1];
        let ta = tangents[k];
        let tb = tangents[k + 1];
        let v0 = (k as f32) / seg_count;
        let v1 = ((k + 1) as f32) / seg_count;
        for s in 0..SIDES {
            let s_next = (s + 1) % SIDES;
            let u0 = (s as f32) / (SIDES as f32);
            let u1 = ((s + 1) as f32) / (SIDES as f32);
            rt_scene.add_triangle_full(
                p_a[s],
                p_a[s_next],
                p_b[s_next],
                n_a[s],
                n_a[s_next],
                n_b[s_next],
                ta,
                ta,
                tb,
                1.0,
                [u0, v0],
                [u1, v0],
                [u1, v1],
                TRI_FLAG_DOUBLE_SIDED,
                mat_id,
            );
            rt_scene.add_triangle_full(
                p_a[s],
                p_b[s_next],
                p_b[s],
                n_a[s],
                n_b[s_next],
                n_b[s],
                ta,
                tb,
                tb,
                1.0,
                [u0, v0],
                [u1, v1],
                [u0, v1],
                TRI_FLAG_DOUBLE_SIDED,
                mat_id,
            );
        }
    }
}

fn encode_display_rgba8(
    width: u32,
    height: u32,
    hdr: &[[f32; 4]],
    color_pipeline: ColorPipeline,
    aces_ctx: Option<&Aces2ColorContext>,
) -> Result<Vec<u8>, String> {
    match color_pipeline {
        ColorPipeline::OcioAces2 => {
            let ctx = aces_ctx.ok_or_else(|| "missing Aces2ColorContext".to_string())?;
            ctx.transform_hdr_to_rgba8_parallel(width, height, hdr, 1.0)
        }
        ColorPipeline::Khronos => Ok(apply_khronos_hdr_to_rgba8_parallel(width, height, hdr, 1.0)),
    }
}

const fn backend_label(kind: DenoiserBackendKind) -> &'static str {
    match kind {
        DenoiserBackendKind::JointATrous => "joint-atrous",
        DenoiserBackendKind::OidnCpu => "oidn-cpu",
        DenoiserBackendKind::OidnCuda => "oidn-cuda",
    }
}

// Old `denoise_hdr_with_mode` replaced by `RenderSession::denoise_cached`.

fn auto_frame_camera(
    _rt_scene: &RtScene,
    bmin: [f32; 3],
    bmax: [f32; 3],
    has_ceiling_light: bool,
) -> ThinLensCamera {
    let ext = [bmax[0] - bmin[0], bmax[1] - bmin[1], bmax[2] - bmin[2]];
    let center = Vec3::new(
        f64::from(bmin[0] + bmax[0]) * 0.5,
        f64::from(bmin[1] + bmax[1]) * 0.5,
        f64::from(bmin[2] + bmax[2]) * 0.5,
    );
    if has_ceiling_light {
        // Interior architectural stage (e.g. Pixar Kitchen_set.usd): place physical camera
        // inside the front-right interior looking across stove/kettle, sink/dish-rack, and fridge
        // so room walls fill 100% of the viewport without staring past the right edge into void.
        let eye = Vec3::new(
            f64::from(bmin[0]) + f64::from(ext[0]) * 0.56,
            f64::from(bmin[1]) + f64::from(ext[1]) * 0.42,
            f64::from(bmin[2]) + f64::from(ext[2]) * 0.76,
        );
        let look_at = Vec3::new(
            f64::from(bmin[0]) + f64::from(ext[0]) * 0.35,
            f64::from(bmin[1]) + f64::from(ext[1]) * 0.34,
            f64::from(bmin[2]) + f64::from(ext[2]) * 0.28,
        );
        let focus_dist = (look_at - eye).length().max(0.5);
        ThinLensCamera::new(
            eye,
            look_at,
            Vec3::new(0.0, 1.0, 0.0),
            31.0,
            36.0,
            0.0,
            focus_dist,
        )
    } else {
        let radius = 0.5 * (f64::from(ext[0]).powi(2) + f64::from(ext[1]).powi(2) + f64::from(ext[2]).powi(2)).sqrt().max(0.5);
        let eye = center + Vec3::new(radius * 0.85, radius * 0.55, radius * 1.45);
        let focus_dist = (center - eye).length().max(0.5);
        ThinLensCamera::new(
            eye,
            center,
            Vec3::new(0.0, 1.0, 0.0),
            40.0,
            36.0,
            0.0,
            focus_dist,
        )
    }
}

fn convert_usd_material(
    spec: &UsdMaterialSpec,
    rt_scene: &mut RtScene,
    tex_cache: &mut HashMap<String, u32>,
) -> GpuRtMaterial {
    if let Some(ref ps) = spec.preview_surface {
        let base_color = ps
            .diffuse_color
            .value()
            .copied()
            .unwrap_or_else(|| infer_albedo_from_name(&spec.path));
        let emissive = ps.emissive_color.value().copied().unwrap_or([0.0; 3]);
        if emissive[0].max(emissive[1]).max(emissive[2]) > 1e-4 {
            return GpuRtMaterial::emissive(emissive);
        }
        let metallic = ps.metallic.value().copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let opacity = ps.opacity.value().copied().unwrap_or(1.0).clamp(0.0, 1.0);
        let ior = ps.ior.value().copied().unwrap_or(1.5).clamp(1.01, 2.5);
        if opacity < 0.98
            && ps.opacity.texture().is_none()
            && ps.opacity_threshold.value().is_none()
            && metallic < 0.1
        {
            let max_c = base_color[0].max(base_color[1]).max(base_color[2]);
            let glass_tint = if opacity < 0.35 && max_c < 0.25 {
                [0.97, 0.99, 1.0]
            } else {
                [
                    base_color[0].clamp(0.05, 1.0),
                    base_color[1].clamp(0.05, 1.0),
                    base_color[2].clamp(0.05, 1.0),
                ]
            };
            let glass_rough = ps.roughness.value().copied().unwrap_or(0.02).clamp(0.0, 1.0);
            return GpuRtMaterial::dielectric(glass_tint, ior)
                .with_roughness(glass_rough)
                .with_transmission(1.0 - opacity);
        }
        let roughness = ps.roughness.value().copied().unwrap_or(0.45).clamp(0.04, 1.0);
        let mut mat = GpuRtMaterial::metallic_roughness(base_color, metallic, roughness);
        if let Some(t) = ps.diffuse_color.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, true)
        {
            mat = mat.with_albedo_tex(tid);
        }
        if let Some(t) = ps.normal.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, false)
        {
            mat = mat.with_normal_tex(tid, 1.0);
        }
        if let Some(t) = ps.roughness.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, false)
        {
            mat = mat.with_roughness_tex(tid);
        }
        if let Some(t) = ps.metallic.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, false)
        {
            mat = mat.with_metallic_tex(tid);
        }
        if let Some(t) = ps.occlusion.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, false)
        {
            mat = mat.with_ao_tex(tid, 1.0);
        }
        if let Some(t) = ps.opacity.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, false)
        {
            let thresh = ps.opacity_threshold.value().copied().unwrap_or(0.0).max(0.25);
            mat = mat.with_opacity_tex(tid, thresh, false);
        }
        if let Some(t) = ps.emissive_color.texture()
            && let Some(tid) = load_usd_texture(rt_scene, tex_cache, t, true)
        {
            mat = mat.with_emissive_tex(tid);
        }
        return mat;
    }
    if let Some(ref mx) = spec.materialx
        && let Some(mat) = convert_materialx_standard_surface(mx, &spec.path)
    {
        return mat;
    }
    infer_material_from_prim_path(&spec.path)
}

fn parse_mx_f32(raw: &str) -> Option<f32> {
    raw.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_mx_vec3(raw: &str) -> Option<[f32; 3]> {
    let trimmed = raw.trim().trim_start_matches('(').trim_end_matches(')');
    let parts: Vec<f32> = trimmed.split(',').filter_map(parse_mx_f32).collect();
    if parts.len() >= 3 {
        Some([parts[0], parts[1], parts[2]])
    } else {
        None
    }
}

fn convert_materialx_standard_surface(
    mx: &scene::usd_backend::UsdMaterialXMetadata,
    spec_path: &str,
) -> Option<GpuRtMaterial> {
    if mx.inputs.is_empty() {
        return None;
    }
    let find = |key: &str| -> Option<&str> {
        mx.inputs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };
    let transmission = find("transmission").and_then(parse_mx_f32).unwrap_or(0.0);
    let base_color = find("base_color")
        .and_then(parse_mx_vec3)
        .unwrap_or_else(|| infer_albedo_from_name(spec_path));
    if transmission > 0.05 {
        let tint = find("transmission_color")
            .and_then(parse_mx_vec3)
            .unwrap_or(base_color);
        let ior = find("specular_ior")
            .or_else(|| find("ior"))
            .and_then(parse_mx_f32)
            .unwrap_or(1.5)
            .clamp(1.01, 2.5);
        let rough = find("specular_roughness")
            .or_else(|| find("roughness"))
            .and_then(parse_mx_f32)
            .unwrap_or(0.02)
            .clamp(0.0, 1.0);
        let thin_walled = find("thin_walled")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true") || v.trim() == "1");
        let mut mat = GpuRtMaterial::dielectric(tint, ior)
            .with_roughness(rough)
            .with_transmission(transmission)
            .with_thin_walled(thin_walled);
        if let Some(depth) = find("transmission_depth").and_then(parse_mx_f32)
            && depth > 1e-4
        {
            mat = mat.with_absorption([
                -tint[0].clamp(1e-4, 1.0).ln() / depth,
                -tint[1].clamp(1e-4, 1.0).ln() / depth,
                -tint[2].clamp(1e-4, 1.0).ln() / depth,
            ]);
        }
        return Some(mat);
    }
    let metallic = find("metalness")
        .or_else(|| find("metallic"))
        .and_then(parse_mx_f32)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let rough = find("specular_roughness")
        .or_else(|| find("roughness"))
        .and_then(parse_mx_f32)
        .unwrap_or(0.45)
        .clamp(0.04, 1.0);
    Some(GpuRtMaterial::metallic_roughness(base_color, metallic, rough))
}

fn load_usd_texture(
    rt_scene: &mut RtScene,
    tex_cache: &mut HashMap<String, u32>,
    tex_ref: &UsdTextureRef,
    is_srgb: bool,
) -> Option<u32> {
    let key = tex_ref
        .resolved_path
        .clone()
        .unwrap_or_else(|| tex_ref.asset_path.clone());
    if let Some(&id) = tex_cache.get(&key) {
        return Some(id);
    }
    let path = Path::new(tex_ref.resolved_path.as_deref().unwrap_or(&tex_ref.asset_path));
    if !path.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let img: Image = match ext.as_str() {
        "png" => decode_png(&bytes, &DecodeLimits::standard_4k()).ok()?,
        "jpg" | "jpeg" => decode_jpeg(&bytes, &DecodeLimits::standard_4k()).ok()?,
        _ => return None,
    };
    if img.sample != SampleFormat::U8 || img.width == 0 || img.height == 0 {
        return None;
    }
    let rgba = expand_to_rgba8(img.width, img.height, img.channels, &img.data)?;
    let (w, h, capped) = downsample_rgba8_to_max(img.width, img.height, &rgba, 512);
    let tid = rt_scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: w,
                height: h,
                format: if is_srgb {
                    GpuTextureFormat::Rgba8Srgb
                } else {
                    GpuTextureFormat::Rgba8Unorm
                },
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &capped,
        )
        .ok()?;
    tex_cache.insert(key, tid);
    Some(tid)
}

fn infer_albedo_from_name(path: &str) -> [f32; 3] {
    let lower = path.to_ascii_lowercase();
    if lower.contains("red") || lower.contains("cherry") || lower.contains("apple") {
        [0.62, 0.16, 0.14]
    } else if lower.contains("green") || lower.contains("leaf") || lower.contains("herb") {
        [0.20, 0.45, 0.18]
    } else if lower.contains("blue") {
        [0.18, 0.34, 0.62]
    } else if lower.contains("yellow") || lower.contains("cheerio") || lower.contains("butter") {
        [0.78, 0.62, 0.24]
    } else if lower.contains("wood") || lower.contains("chair") || lower.contains("table") || lower.contains("cabinet") || lower.contains("floor") || lower.contains("board") {
        [0.44, 0.29, 0.18]
    } else if lower.contains("dark") || lower.contains("iron") || lower.contains("cast") || lower.contains("stove") {
        [0.18, 0.18, 0.20]
    } else {
        [0.68, 0.66, 0.62]
    }
}

fn infer_material_from_prim_path(path: &str) -> GpuRtMaterial {
    let lower = path.to_ascii_lowercase();
    if lower.contains("ceilinglight") && (lower.contains("bulb") || lower.contains("lens") || lower.contains("globe")) {
        return GpuRtMaterial::emissive([12.0, 10.8, 9.0]);
    }
    if lower.contains("copper") || lower.contains("brass") {
        return GpuRtMaterial::metallic_roughness([0.85, 0.56, 0.34], 0.95, 0.22);
    }
    if lower.contains("chrome")
        || lower.contains("steel")
        || lower.contains("faucet")
        || lower.contains("sink")
        || lower.contains("spoon")
        || lower.contains("fork")
        || lower.contains("knife")
        || lower.contains("kettle")
        || lower.contains("pot")
        || lower.contains("pan")
        || lower.contains("nail")
        || lower.contains("handle")
        || lower.contains("knob")
        || lower.contains("toaster")
    {
        let tint = if lower.contains("dark") {
            [0.32, 0.32, 0.34]
        } else {
            [0.78, 0.79, 0.81]
        };
        return GpuRtMaterial::metallic_roughness(tint, 0.85, 0.26);
    }
    if lower.contains("glass") || lower.contains("bottle") || lower.contains("jar") {
        return GpuRtMaterial::dielectric([0.92, 0.96, 0.98], 1.5);
    }
    if lower.contains("ceramic") || lower.contains("bowl") || lower.contains("plate") || lower.contains("cup") || lower.contains("mug") || lower.contains("refrigerator") || lower.contains("fridge") {
        let base = if lower.contains("dark") {
            [0.24, 0.26, 0.30]
        } else {
            [0.82, 0.81, 0.79]
        };
        return GpuRtMaterial::metallic_roughness(base, 0.0, 0.22);
    }
    if lower.contains("wood")
        || lower.contains("cabinet")
        || lower.contains("chair")
        || lower.contains("table")
        || lower.contains("shelf")
        || lower.contains("drawer")
        || lower.contains("door")
        || lower.contains("floor")
        || lower.contains("cutting")
        || lower.contains("hanger")
    {
        let base = if lower.contains("dark") {
            [0.26, 0.17, 0.11]
        } else {
            [0.48, 0.33, 0.21]
        };
        return GpuRtMaterial::metallic_roughness(base, 0.0, 0.48);
    }
    if lower.contains("tile") || lower.contains("counter") || lower.contains("wall") || lower.contains("ceiling") {
        return GpuRtMaterial::metallic_roughness([0.74, 0.72, 0.68], 0.0, 0.58);
    }
    // Subtle deterministic albedo tint per prim path so distinct props read cleanly
    let h = fnv1a64(path.as_bytes());
    let b0 = (h & 0xff) as u8;
    let b1 = ((h >> 8) & 0xff) as u8;
    let b2 = ((h >> 16) & 0xff) as u8;
    let tone = infer_albedo_from_name(path);
    let tint = [
        (tone[0] * (0.85 + 0.30 * (f32::from(b0) / 255.0))).clamp(0.08, 0.92),
        (tone[1] * (0.85 + 0.30 * (f32::from(b1) / 255.0))).clamp(0.08, 0.92),
        (tone[2] * (0.85 + 0.30 * (f32::from(b2) / 255.0))).clamp(0.08, 0.92),
    ];
    GpuRtMaterial::metallic_roughness(tint, 0.0, 0.52)
}

fn convert_character_material(
    spec: &MaterialSpec,
    tex_ids: &HashMap<String, u32>,
) -> GpuRtMaterial {
    let base = [
        spec.base_color_linear[0].clamp(0.0, 1.0),
        spec.base_color_linear[1].clamp(0.0, 1.0),
        spec.base_color_linear[2].clamp(0.0, 1.0),
    ];
    let rough = spec.roughness.clamp(0.04, 1.0);
    let albedo_id = spec
        .albedo_tex
        .as_ref()
        .and_then(|id| tex_ids.get(id).copied())
        .unwrap_or(INVALID_ID);
    let normal_id = spec
        .normal_tex
        .as_ref()
        .and_then(|id| tex_ids.get(id).copied())
        .unwrap_or(INVALID_ID);
    let rough_id = spec
        .roughness_tex
        .as_ref()
        .and_then(|id| tex_ids.get(id).copied())
        .unwrap_or(INVALID_ID);
    let alpha_id = spec
        .alpha_tex
        .as_ref()
        .and_then(|id| tex_ids.get(id).copied())
        .unwrap_or(INVALID_ID);

    let mut mat = match spec.kind {
        MaterialKind::EyeCornea => GpuRtMaterial::dielectric(
            if base[0].max(base[1]).max(base[2]) < 0.02 {
                [0.98, 0.99, 1.0]
            } else {
                base
            },
            spec.ior.max(1.376),
        ),
        MaterialKind::SkinSss | MaterialKind::Lip => {
            let sss_r = [
                (spec.sss_radius_m[0] / 0.012).clamp(0.05, 1.5),
                (spec.sss_radius_m[1] / 0.012).clamp(0.05, 1.5),
                (spec.sss_radius_m[2] / 0.012).clamp(0.05, 1.5),
            ];
            let mut m = GpuRtMaterial::skin(
                base,
                rough,
                spec.sss_weight.clamp(0.0, 1.0),
                sss_r,
            );
            m.coat_weight = spec.coat_weight.clamp(0.0, 1.0);
            m.coat_roughness = spec.coat_roughness.clamp(0.08, 0.85);
            m
        }
        MaterialKind::EyeIris => {
            // iris_radius=0.0 disables procedural UV centering around (0.5,0.5) so calibrated
            // EYES_IRIS_RECT / EYES_SCLERA_RECT textures render with wet corneal clearcoat specular.
            GpuRtMaterial::eye(base, spec.ior.max(1.376), 0.0, 0.0, 0.0)
        }
        MaterialKind::Hair => {
            let col = if base[0].max(base[1]).max(base[2]) < 0.01 {
                [0.82, 0.69, 0.47]
            } else {
                base
            };
            GpuRtMaterial::hair(col, rough, (rough * 1.15).clamp(0.12, 0.85), -0.04)
        }
        MaterialKind::Cloth => {
            let mut m = GpuRtMaterial::cloth(
                base,
                rough,
                [0.98, 0.98, 0.99],
                spec.sheen_roughness.clamp(0.15, 0.85),
                spec.anisotropy.clamp(-0.9, 0.9),
                spec.transmission.clamp(0.0, 0.4),
            );
            m.flags = MAT_FLAG_DOUBLE_SIDED;
            m
        }
        MaterialKind::Eyelash => {
            let mut m = GpuRtMaterial::hair(base, rough.clamp(0.20, 0.65), 0.35, -0.03);
            m.flags |= MAT_FLAG_DOUBLE_SIDED;
            m
        }
    };

    if albedo_id != INVALID_ID {
        mat = mat.with_albedo_tex(albedo_id);
    }
    if normal_id != INVALID_ID {
        mat = mat.with_normal_tex(normal_id, 1.0);
    }
    if rough_id != INVALID_ID {
        mat = mat.with_roughness_tex(rough_id);
    }
    if alpha_id != INVALID_ID {
        let thresh = if spec.name.to_ascii_lowercase().contains("eyebrow") {
            0.66
        } else {
            0.38
        };
        mat = mat.with_opacity_tex(alpha_id, thresh, false);
    }
    mat
}

fn upload_texture_asset(
    rt_scene: &mut RtScene,
    tex: &TextureAsset,
    max_dim: u32,
) -> Result<u32, String> {
    let rgba = expand_to_rgba8(tex.width, tex.height, tex.channels, &tex.data)
        .ok_or_else(|| format!("unsupported texture asset `{}` channel count {}", tex.id, tex.channels))?;
    let (w, h, pixels) = downsample_rgba8_to_max(tex.width, tex.height, &rgba, max_dim);
    let format = if tex.is_srgb && tex.channels >= 3 {
        GpuTextureFormat::Rgba8Srgb
    } else {
        GpuTextureFormat::Rgba8Unorm
    };
    rt_scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: w,
                height: h,
                format,
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Clamp,
                address_v: GpuAddressMode::Clamp,
                generate_mipmaps: true,
            },
            &pixels,
        )
        .map_err(|e| format!("failed to add texture `{}`: {e}", tex.id))
}

fn upload_hair_gradient_texture(rt_scene: &mut RtScene) -> Result<u32, String> {
    let h = 64_u32;
    let mut bytes = Vec::with_capacity((h as usize) * 4);
    for y in 0..h {
        let t = (y as f32) / ((h - 1) as f32);
        // Soft neutral taupe-ash root (v=0..0.10) ramping smoothly to neutral luminance multiplier (1.0)
        // so strand base_color controls champagne-blonde hue without dark banding across the crown.
        let root_blend = ((t / 0.10).clamp(0.0, 1.0)).powf(0.8);
        let r = 0.88 + (1.00 - 0.88) * root_blend;
        let g = 0.84 + (0.98 - 0.84) * root_blend;
        let b = 0.78 + (0.95 - 0.78) * root_blend;
        bytes.push((r * 255.0).round() as u8);
        bytes.push((g * 255.0).round() as u8);
        bytes.push((b * 255.0).round() as u8);
        bytes.push(255);
    }
    rt_scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 1,
                height: h,
                format: GpuTextureFormat::Rgba8Srgb,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Clamp,
                address_v: GpuAddressMode::Clamp,
                generate_mipmaps: false,
            },
            &bytes,
        )
        .map_err(|e| format!("failed to add hair gradient texture: {e}"))
}

fn expand_to_rgba8(width: u32, height: u32, channels: u8, data: &[u8]) -> Option<Vec<u8>> {
    let px = (width as usize).checked_mul(height as usize)?;
    if data.len() != px.checked_mul(usize::from(channels))? {
        return None;
    }
    let mut out = Vec::with_capacity(px * 4);
    match channels {
        1 => {
            for &g in data {
                out.extend_from_slice(&[g, g, g, g]);
            }
        }
        3 => {
            for rgb in data.as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        4 => out.extend_from_slice(data),
        _ => return None,
    }
    Some(out)
}

fn downsample_rgba8_to_max(
    mut w: u32,
    mut h: u32,
    rgba: &[u8],
    max_dim: u32,
) -> (u32, u32, Vec<u8>) {
    let mut cur = rgba.to_vec();
    while (w > max_dim || h > max_dim) && w >= 2 && h >= 2 {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let mut next = vec![0_u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh {
            for x in 0..nw {
                let x0 = (x * 2).min(w - 1) as usize;
                let x1 = (x * 2 + 1).min(w - 1) as usize;
                let y0 = (y * 2).min(h - 1) as usize;
                let y1 = (y * 2 + 1).min(h - 1) as usize;
                let wu = w as usize;
                let i00 = (y0 * wu + x0) * 4;
                let i10 = (y0 * wu + x1) * 4;
                let i01 = (y1 * wu + x0) * 4;
                let i11 = (y1 * wu + x1) * 4;
                let dst = ((y as usize) * (nw as usize) + (x as usize)) * 4;
                for c in 0..4 {
                    let sum = u16::from(cur[i00 + c])
                        + u16::from(cur[i10 + c])
                        + u16::from(cur[i01 + c])
                        + u16::from(cur[i11 + c]);
                    next[dst + c] = ((sum + 2) >> 2) as u8;
                }
            }
        }
        cur = next;
        w = nw;
        h = nh;
    }
    (w, h, cur)
}

#[inline]
fn xform_point(m: &[[f64; 4]; 4], p: [f32; 3]) -> [f64; 3] {
    let x = f64::from(p[0]);
    let y = f64::from(p[1]);
    let z = f64::from(p[2]);
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3],
        m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3],
        m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3],
    ]
}

#[inline]
fn map_up(p: [f64; 3], up_axis_z: bool) -> [f64; 3] {
    if up_axis_z {
        [p[0], p[2], -p[1]]
    } else {
        p
    }
}

#[inline]
fn scale_map_up(p: [f64; 3], up_axis_z: bool, scale: f64) -> [f32; 3] {
    let m = map_up(p, up_axis_z);
    [(m[0] * scale) as f32, (m[1] * scale) as f32, (m[2] * scale) as f32]
}

#[inline]
fn mat3_from_4x4(m: &[[f64; 4]; 4]) -> [[f64; 3]; 3] {
    [
        [m[0][0], m[0][1], m[0][2]],
        [m[1][0], m[1][1], m[1][2]],
        [m[2][0], m[2][1], m[2][2]],
    ]
}

#[inline]
fn mat3_det(m: &[[f64; 4]; 4]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

#[inline]
fn mat3_cofactor_transpose(m: &[[f64; 4]; 4]) -> [[f64; 3]; 3] {
    [
        [
            m[1][1] * m[2][2] - m[1][2] * m[2][1],
            m[1][2] * m[2][0] - m[1][0] * m[2][2],
            m[1][0] * m[2][1] - m[1][1] * m[2][0],
        ],
        [
            m[0][2] * m[2][1] - m[0][1] * m[2][2],
            m[0][0] * m[2][2] - m[0][2] * m[2][0],
            m[0][1] * m[2][0] - m[0][0] * m[2][1],
        ],
        [
            m[0][1] * m[1][2] - m[0][2] * m[1][1],
            m[0][2] * m[1][0] - m[0][0] * m[1][2],
            m[0][0] * m[1][1] - m[0][1] * m[1][0],
        ],
    ]
}

#[inline]
fn xform_dir(m: &[[f64; 3]; 3], d: [f32; 3]) -> [f64; 3] {
    let x = f64::from(d[0]);
    let y = f64::from(d[1]);
    let z = f64::from(d[2]);
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z,
        m[1][0] * x + m[1][1] * y + m[1][2] * z,
        m[2][0] * x + m[2][1] * y + m[2][2] * z,
    ]
}

#[inline]
fn all_finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn dot_f32(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize_f32(a: [f32; 3]) -> [f32; 3] {
    let len = dot_f32(a, a).sqrt();
    if len.is_finite() && len > 1e-12 {
        let inv = 1.0 / len;
        [a[0] * inv, a[1] * inv, a[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn normalize_or(a: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = dot_f32(a, a).sqrt();
    if len.is_finite() && len > 1e-8 {
        let inv = 1.0 / len;
        [a[0] * inv, a[1] * inv, a[2] * inv]
    } else {
        fallback
    }
}

fn find_first_existing(dir: &Path, candidates: &[&str]) -> Option<std::path::PathBuf> {
    candidates.iter().map(|c| dir.join(c)).find(|p| p.is_file())
}

fn decode_image_bytes(bytes: &[u8], mime: Option<&str>) -> Option<Image> {
    let is_png = mime.is_some_and(|m| m.contains("png")) || bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let is_jpg = mime.is_some_and(|m| m.contains("jpeg") || m.contains("jpg"))
        || bytes.starts_with(&[0xFF, 0xD8]);
    let img = if is_png {
        decode_png(bytes, &DecodeLimits::standard_4k()).ok()?
    } else if is_jpg {
        decode_jpeg(bytes, &DecodeLimits::standard_4k()).ok()?
    } else {
        decode_png(bytes, &DecodeLimits::standard_4k())
            .or_else(|_| decode_jpeg(bytes, &DecodeLimits::standard_4k()))
            .ok()?
    };
    if img.sample != SampleFormat::U8 || img.width == 0 || img.height == 0 {
        return None;
    }
    Some(img)
}

fn upload_encoded_image_to_rt(
    rt_scene: &mut RtScene,
    bytes: &[u8],
    mime: Option<&str>,
    is_srgb: bool,
    max_dim: u32,
) -> Option<u32> {
    let (w, h, capped) = if picture_blocks::File::is_one(bytes) {
        let kind = if is_srgb {
            picture_blocks::Kind::Color
        } else {
            picture_blocks::Kind::Numbers
        };
        let file = picture_blocks::File::open(bytes.to_vec()).ok()?;
        file.pixels(max_dim, kind).ok()?
    } else {
        let img = decode_image_bytes(bytes, mime)?;
        let rgba = expand_to_rgba8(img.width, img.height, img.channels, &img.data)?;
        downsample_rgba8_to_max(img.width, img.height, &rgba, max_dim)
    };
    rt_scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: w,
                height: h,
                format: if is_srgb {
                    GpuTextureFormat::Rgba8Srgb
                } else {
                    GpuTextureFormat::Rgba8Unorm
                },
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &capped,
        )
        .ok()
}

fn upload_spec_as_roughness_to_rt(
    rt_scene: &mut RtScene,
    bytes: &[u8],
    max_dim: u32,
) -> Option<u32> {
    let img = decode_image_bytes(bytes, None)?;
    let rgba = expand_to_rgba8(img.width, img.height, img.channels, &img.data)?;
    let (w, h, mut capped) = downsample_rgba8_to_max(img.width, img.height, &rgba, max_dim);
    for px in capped.as_chunks_mut::<4>().0 {
        let spec = (f32::from(px[0]) + f32::from(px[1]) + f32::from(px[2])) / (3.0 * 255.0);
        // Map specular intensity to perceptual roughness [0.22..0.72] for realistic skin micro-sheen
        let r = ((0.72 - 0.50 * spec).clamp(0.20, 0.78) * 255.0).round() as u8;
        px[0] = r;
        px[1] = r;
        px[2] = r;
        px[3] = 255;
    }
    rt_scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: w,
                height: h,
                format: GpuTextureFormat::Rgba8Unorm,
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &capped,
        )
        .ok()
}

fn convert_glb_material(
    m: &GlbMaterial,
    rt_scene: &mut RtScene,
    get_tex: &mut dyn FnMut(&mut RtScene, usize, bool) -> Option<u32>,
    ext_albedo: Option<u32>,
    ext_normal: Option<u32>,
    ext_roughness: Option<u32>,
) -> GpuRtMaterial {
    let name = m.name.as_deref().unwrap_or("").to_ascii_lowercase();
    let base = [
        m.base_color_factor[0].clamp(0.0, 1.0),
        m.base_color_factor[1].clamp(0.0, 1.0),
        m.base_color_factor[2].clamp(0.0, 1.0),
    ];
    let alb_tid = m
        .base_color_texture
        .and_then(|t| get_tex(rt_scene, t.index, true))
        .or(ext_albedo);
    let norm_tid = m
        .normal_texture
        .and_then(|t| get_tex(rt_scene, t.index, false))
        .or(ext_normal);
    let rough_tid = m
        .metallic_roughness_texture
        .and_then(|t| get_tex(rt_scene, t.index, false))
        .or(ext_roughness);
    let effective_base = if m.base_color_texture.is_none() && ext_albedo.is_some() {
        [1.0, 1.0, 1.0]
    } else {
        base
    };

    let mut mat = if name.contains("eyelash") || name.contains("eyeline") || name.contains("brow") {
        GpuRtMaterial::hair(effective_base, 0.35, 0.45, -0.02)
    } else if name.contains("eyehighlight") || name.contains("eyeextra") {
        GpuRtMaterial::metallic_roughness(effective_base, 0.0, 0.08)
    } else if name.contains("eye") || name.contains("iris") || name.contains("sclera") {
        GpuRtMaterial::eye(effective_base, 1.38, 0.0, 0.0, 0.0)
    } else if name.contains("hair") {
        GpuRtMaterial::hair(effective_base, 0.34, 0.40, -0.04)
    } else if name.contains("cloth") || name.contains("tops") || name.contains("bottoms") || name.contains("shoes") {
        GpuRtMaterial::cloth(
            effective_base,
            m.roughness_factor.clamp(0.35, 0.92),
            [0.95, 0.95, 0.97],
            0.45,
            0.25,
            0.0,
        )
    } else if name.contains("skin") || name.contains("face") || ext_albedo.is_some() {
        let mut s = GpuRtMaterial::skin(effective_base, 0.42, 0.68, [0.95, 0.34, 0.18]);
        s.coat_weight = 0.24;
        s.coat_roughness = 0.38;
        s
    } else {
        GpuRtMaterial::metallic_roughness(
            effective_base,
            m.metallic_factor.clamp(0.0, 1.0),
            m.roughness_factor.clamp(0.08, 1.0),
        )
    };

    if let Some(tid) = alb_tid {
        mat = mat.with_albedo_tex(tid);
        if m.alpha_mode == GlbAlphaMode::Mask {
            mat = mat.with_opacity_tex(tid, m.alpha_cutoff.clamp(0.10, 0.70), false);
            mat.flags |= MAT_FLAG_OPACITY_FROM_ALPHA;
        } else if m.alpha_mode == GlbAlphaMode::Blend {
            mat = mat.with_opacity_tex(tid, 0.05, true);
            mat.flags |= MAT_FLAG_OPACITY_FROM_ALPHA | MAT_FLAG_ALPHA_STOCHASTIC;
        }
    }
    if let Some(tid) = norm_tid {
        mat = mat.with_normal_tex(tid, m.normal_scale.clamp(0.25, 0.70));
    }
    if let Some(tid) = rough_tid {
        mat = mat.with_roughness_tex(tid);
    }
    if m.double_sided {
        mat.flags |= MAT_FLAG_DOUBLE_SIDED;
    }
    mat
}

fn compute_smooth_vertex_tangents(
    pts: &[[f32; 3]],
    nrms: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
    flip_winding: bool,
) -> Vec<[f32; 4]> {
    let mut tan1 = vec![[0.0_f32; 3]; pts.len()];
    let mut tan2 = vec![[0.0_f32; 3]; pts.len()];
    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = if flip_winding {
            (tri[0] as usize, tri[2] as usize, tri[1] as usize)
        } else {
            (tri[0] as usize, tri[1] as usize, tri[2] as usize)
        };
        if i0 >= pts.len() || i1 >= pts.len() || i2 >= pts.len() {
            continue;
        }
        let (v0, v1, v2) = (pts[i0], pts[i1], pts[i2]);
        let (w0, w1, w2) = (uvs[i0], uvs[i1], uvs[i2]);
        let x1 = v1[0] - v0[0];
        let x2 = v2[0] - v0[0];
        let y1 = v1[1] - v0[1];
        let y2 = v2[1] - v0[1];
        let z1 = v1[2] - v0[2];
        let z2 = v2[2] - v0[2];
        let s1 = w1[0] - w0[0];
        let s2 = w2[0] - w0[0];
        let t1 = w1[1] - w0[1];
        let t2 = w2[1] - w0[1];
        let det = s1 * t2 - s2 * t1;
        if det.abs() <= 1e-10 {
            continue;
        }
        let r = 1.0 / det;
        let sd = [(t2 * x1 - t1 * x2) * r, (t2 * y1 - t1 * y2) * r, (t2 * z1 - t1 * z2) * r];
        let td = [(s1 * x2 - s2 * x1) * r, (s1 * y2 - s2 * y1) * r, (s1 * z2 - s2 * z1) * r];
        for idx in [i0, i1, i2] {
            for c in 0..3 {
                tan1[idx][c] += sd[c];
                tan2[idx][c] += td[c];
            }
        }
    }
    let mut out = vec![[1.0_f32, 0.0, 0.0, 1.0]; pts.len()];
    for i in 0..pts.len() {
        let n = normalize_or(nrms[i], [0.0, 1.0, 0.0]);
        let t = tan1[i];
        let d = dot_f32(n, t);
        let ortho = [t[0] - n[0] * d, t[1] - n[1] * d, t[2] - n[2] * d];
        let fallback = if n[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] };
        let t_norm = normalize_or(ortho, normalize_f32(cross_f32(fallback, n)));
        let sign = if dot_f32(cross_f32(n, t_norm), tan2[i]) < 0.0 { -1.0 } else { 1.0 };
        out[i] = [t_norm[0], t_norm[1], t_norm[2], sign];
    }
    out
}

fn add_oriented_softbox(
    rt_scene: &mut RtScene,
    center: [f32; 3],
    target: [f32; 3],
    hw: f32,
    hh: f32,
    mat_id: u32,
) {
    let fwd = normalize_f32([target[0] - center[0], target[1] - center[1], target[2] - center[2]]);
    let world_up = if fwd[1].abs() < 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let u = normalize_f32(cross_f32(fwd, world_up));
    let v = normalize_f32(cross_f32(u, fwd));
    let p0 = [
        center[0] - u[0] * hw - v[0] * hh,
        center[1] - u[1] * hw - v[1] * hh,
        center[2] - u[2] * hw - v[2] * hh,
    ];
    let p1 = [
        center[0] + u[0] * hw - v[0] * hh,
        center[1] + u[1] * hw - v[1] * hh,
        center[2] + u[2] * hw - v[2] * hh,
    ];
    let p2 = [
        center[0] + u[0] * hw + v[0] * hh,
        center[1] + u[1] * hw + v[1] * hh,
        center[2] + u[2] * hw + v[2] * hh,
    ];
    let p3 = [
        center[0] - u[0] * hw + v[0] * hh,
        center[1] - u[1] * hw + v[1] * hh,
        center[2] - u[2] * hw + v[2] * hh,
    ];
    rt_scene.add_quad(p0, p1, p2, p3, mat_id);
}

#[cfg(test)]
mod tests {
    use super::{RayTracingBackend::*, RenderSession, infer_material_from_prim_path, json_escape};

    /// Pinned from the pre-consolidation inline FNV-1a loop over the prim path.
    #[test]
    fn prim_path_tint_is_unchanged_by_foundation_fnv() {
        let bits = |path: &str| {
            infer_material_from_prim_path(path)
                .base_color
                .map(f32::to_bits)
        };
        assert_eq!(
            bits("/Geo/Box_17"),
            [1_058_622_197, 1_058_991_099, 1_060_317_880]
        );
        assert_eq!(
            bits("/Geo/Box_18"),
            [1_058_313_497, 1_058_704_505, 1_060_317_880]
        );
    }

    #[test]
    fn json_escape_matches_rfc8259_contents() {
        assert_eq!(
            json_escape("RTX 4050 \"Ada\" C:\\gpu"),
            "RTX 4050 \\\"Ada\\\" C:\\\\gpu"
        );
        assert_eq!(json_escape("a\nb\rc\td"), "a\\nb\\rc\\td");
        assert_eq!(json_escape("é漢"), "é漢");
        // Other C0 controls were emitted raw (invalid JSON) before consolidation.
        assert_eq!(json_escape("gpu\u{1}\u{8}"), "gpu\\u0001\\b");
    }

    #[test]
    fn upload_requires_matching_scene_and_active_backend() {
        let mut session = RenderSession::new();
        assert!(session.needs_upload(1, ComputeBvh));
        for (uploaded, next) in [(ComputeBvh, HardwareRayQuery), (HardwareRayQuery, ComputeBvh)] {
            session.uploaded_scene_id = Some(1);
            session.uploaded_rt_backend = Some(uploaded);
            assert!(!session.needs_upload(1, uploaded));
            assert!(session.needs_upload(2, uploaded));
            assert!(session.needs_upload(1, next), "{uploaded:?} -> {next:?}");
        }
    }
}
