//! Unified OpenUSD (`UsdRenderScene`) & Character Bundle (`BSCHAR01`) bridge to
//! `gpu::compute_rt::GpuPathTracer` + deterministic CPU reference + OCIO ACES 2.0 / Khronos.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use gpu::compute_rt::{
    AccelBuildStats, GpuAddressMode, GpuHdriEnvMap, GpuPathTracer, GpuRtMaterial,
    GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, INVALID_ID, MAT_FLAG_DOUBLE_SIDED,
    RayQueryService, RayTracingBackend, RtCamera, RtEnvironment, RtRenderOptions, RtRenderParams,
    RtScene, RtToneMapMode, TRI_FLAG_DOUBLE_SIDED, cpu_trace_scene_with_options,
};
use mediaio::denoise::{
    AovBuffer, DenoiseInput, DenoiserBackendKind, DenoiserSelector, DenoiserWorkload,
    ImageDenoiser, JointATrousDenoiser, OidnConfig, OidnDenoiser, OidnDevicePreference,
};
use mediaio::image::{Image, SampleFormat};
use mediaio::jpeg::decode_jpeg;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use scene::character::{CharacterBundle, MaterialKind, MaterialSpec, TextureAsset};
use scene::openusd_bridge::{UsdLoadOptions, UsdTextureRef};
use scene::usd_backend::{
    PureRustUsdBackend, UsdBackend, UsdLightKind, UsdMaterialSpec, UsdRenderScene,
};

use crate::camera::ThinLensCamera;
use crate::color_pipeline::{
    Aces2ColorContext, ColorPipeline, apply_khronos_hdr_to_rgba8_parallel,
    bake_khronos_gpu_lut3d, peak_rss_mib,
};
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
    pub rt_scene: RtScene,
    pub camera: ThinLensCamera,
    pub env: RtEnvironment,
    pub hdri_dome: Option<EnvironmentMap>,
    pub gpu_hdri: Option<GpuHdriEnvMap>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub triangle_count: usize,
    pub authored_camera_count: usize,
    pub authored_light_count: usize,
    pub active_light_count: usize,
    pub up_axis: String,
    pub scene_scale: f64,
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
    /// Workload-aware selection via [`DenoiserSelector`] (`OidnCuda` > `OidnCpu` > `JointATrous`).
    #[default]
    Auto,
    /// Require Intel Open Image Denoise 2.5.1 on CUDA.
    OidnCuda,
    /// Require Intel Open Image Denoise 2.5.1 on CPU.
    OidnCpu,
    /// Built-in edge-aware Joint A-trous denoiser (`mediaio::denoise::JointATrousDenoiser`).
    ATrous,
    /// Disable denoising and output raw linear HDR.
    None,
}

impl DenoiserMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OidnCuda => "oidn-cuda",
            Self::OidnCpu => "oidn-cpu",
            Self::ATrous => "atrous",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "oidn-cuda" | "cuda" => Ok(Self::OidnCuda),
            "oidn-cpu" | "cpu" => Ok(Self::OidnCpu),
            "atrous" | "a-trous" | "joint-atrous" => Ok(Self::ATrous),
            "none" | "off" | "disabled" => Ok(Self::None),
            other => Err(format!(
                "unknown --denoiser `{other}` (expected auto, oidn-cuda, oidn-cpu, atrous, or none)"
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
            max_bounces: 5,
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
        let mut s = String::with_capacity(768);
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"backend\": \"{}\",", json_escape(self.backend.as_str()));
        let _ = writeln!(s, "  \"rt_backend\": \"{rt_str}\",");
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

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

impl PreparedRtScene {
    /// Loads a `.usd`, `.usda`, `.usdc`, or `.usdz` stage via `PureRustUsdBackend` (`dyn UsdBackend`).
    pub fn load_usd(path: &Path, options: &UsdLoadOptions) -> Result<Self, String> {
        let t0 = std::time::Instant::now();
        let backend: &dyn UsdBackend = &PureRustUsdBackend::new(false);
        let usd_scene = backend
            .load_render_scene(path, options)
            .map_err(|e| format!("failed to load USD {}: {e}", path.display()))?;
        let usd_load_ms = t0.elapsed().as_secs_f64() * 1e3;
        let mut prepared = Self::from_usd_render_scene(&usd_scene)?;
        prepared.usd_load_ms = usd_load_ms;
        Ok(prepared)
    }

    /// Converts a composed [`UsdRenderScene`] into a BVH-accelerated [`RtScene`] + physical camera + lights.
    pub fn from_usd_render_scene(usd: &UsdRenderScene) -> Result<Self, String> {
        let t_prep = std::time::Instant::now();
        let up_axis_str = usd.metrics.up_axis.clone().unwrap_or_else(|| "Y".to_owned());
        let up_axis_z = up_axis_str.eq_ignore_ascii_case("Z");

        // Compute raw world-space bounds across visible meshes to detect cm-scale USD stages
        // (e.g. Pixar Kitchen_set.usd uses centimeters without authored metersPerUnit).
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
        let scene_scale = match usd.metrics.meters_per_unit {
            Some(m) if m.is_finite() && m > 0.0 => m,
            _ if raw_extent > 50.0 => 0.01,
            _ => 1.0,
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

        for mesh in &usd.meshes {
            if !mesh.visible || mesh.points.is_empty() || mesh.triangle_indices.len() < 3 {
                continue;
            }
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

            let m = &mesh.world_transform_f64;
            let det3 = mat3_det(m);
            let flip_winding = (det3 < 0.0) ^ mesh.orientation.eq_ignore_ascii_case("leftHanded");
            let normal_m = mat3_cofactor_transpose(m);
            let has_corner_normals = mesh.triangle_corner_normals.len() == mesh.triangle_indices.len();
            let has_corner_uvs = mesh.triangle_corner_uvs.len() == mesh.triangle_indices.len();

            let mut mesh_center = [0.0_f64; 3];
            let mut mesh_vcount = 0_usize;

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
                if i0 >= mesh.points.len() || i1 >= mesh.points.len() || i2 >= mesh.points.len() {
                    continue;
                }
                let p0 = scale_map_up(xform_point(m, mesh.points[i0]), up_axis_z, scene_scale);
                let p1 = scale_map_up(xform_point(m, mesh.points[i1]), up_axis_z, scene_scale);
                let p2 = scale_map_up(xform_point(m, mesh.points[i2]), up_axis_z, scene_scale);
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
                    let xn = |idx: usize| -> [f32; 3] {
                        let raw = mesh.triangle_corner_normals[idx];
                        let tn = xform_dir(&normal_m, raw);
                        let mn = map_up(tn, up_axis_z);
                        let f = [mn[0] as f32, mn[1] as f32, mn[2] as f32];
                        if det3 < 0.0 {
                            normalize_or([-f[0], -f[1], -f[2]], geom_n)
                        } else {
                            normalize_or(f, geom_n)
                        }
                    };
                    (xn(base), xn(c1), xn(c2))
                } else {
                    (geom_n, geom_n, geom_n)
                };

                if has_corner_uvs {
                    let uv0 = mesh.triangle_corner_uvs[base];
                    let uv1 = mesh.triangle_corner_uvs[c1];
                    let uv2 = mesh.triangle_corner_uvs[c2];
                    rt_scene.add_triangle_with_uvs(p0, p1, p2, n0, n1, n2, uv0, uv1, uv2, mat_id);
                } else {
                    rt_scene.add_triangle_with_normals(p0, p1, p2, n0, n1, n2, mat_id);
                }
                for p in [p0, p1, p2] {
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
        }

        if rt_scene.triangles.is_empty() {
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
        let scene_prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;
        let t_bvh = std::time::Instant::now();
        rt_scene.build_bvh().map_err(|e| format!("BVH build failed: {e}"))?;
        let bvh_prep_ms = t_bvh.elapsed().as_secs_f64() * 1e3;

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
        Ok(Self {
            triangle_count: rt_scene.triangles.len(),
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

        // Convert settled hair strands into tangent-aligned anisotropic MAT_HAIR ribbons.
        let eye_pos = [
            panel.camera.eye[0] as f32,
            panel.camera.eye[1] as f32,
            panel.camera.eye[2] as f32,
        ];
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
                        ((-0.20 * sigma_a.x).exp() * 0.82).clamp(0.10, 0.85) as f32,
                        ((-0.22 * sigma_a.y).exp() * 0.78).clamp(0.08, 0.81) as f32,
                        ((-0.22 * sigma_a.z).exp() * 0.66).clamp(0.06, 0.72) as f32,
                    ];
                    let rough = strand.roughness.clamp(0.18, 0.60);
                    let mut gm = GpuRtMaterial::hair(col, rough, (rough * 1.15).clamp(0.12, 0.65), -0.04);
                    if let Some(gid) = hair_grad_tex {
                        gm = gm.with_albedo_tex(gid);
                    }
                    rt_scene.add_material(gm)
                });

                let seg_count = (pts.len() - 1).max(1) as f32;
                for k in 0..(pts.len() - 1) {
                    let p0 = pts[k];
                    let p1 = pts[k + 1];
                    let r0 = strand.radii[k].clamp(0.00045, 0.02);
                    let r1 = strand.radii[k + 1].clamp(0.00045, 0.02);
                    let seg = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                    if dot_f32(seg, seg) <= 1e-12 {
                        continue;
                    }
                    let strand_dir = normalize_f32(seg);
                    let mid = [
                        0.5 * (p0[0] + p1[0]),
                        0.5 * (p0[1] + p1[1]),
                        0.5 * (p0[2] + p1[2]),
                    ];
                    let to_cam = [eye_pos[0] - mid[0], eye_pos[1] - mid[1], eye_pos[2] - mid[2]];
                    let side = normalize_f32(cross_f32(seg, to_cam));
                    let front_n = normalize_f32(cross_f32(side, seg));
                    let a = [p0[0] - side[0] * r0, p0[1] - side[1] * r0, p0[2] - side[2] * r0];
                    let b = [p0[0] + side[0] * r0, p0[1] + side[1] * r0, p0[2] + side[2] * r0];
                    let c = [p1[0] + side[0] * r1, p1[1] + side[1] * r1, p1[2] + side[2] * r1];
                    let d = [p1[0] - side[0] * r1, p1[1] - side[1] * r1, p1[2] - side[2] * r1];
                    let v0 = (k as f32) / seg_count;
                    let v1 = ((k + 1) as f32) / seg_count;
                    rt_scene.add_triangle_full(
                        a, b, c, front_n, front_n, front_n, strand_dir, strand_dir, strand_dir, 1.0,
                        [0.0, v0], [1.0, v0], [1.0, v1], TRI_FLAG_DOUBLE_SIDED, hmat_id,
                    );
                    rt_scene.add_triangle_full(
                        a, c, d, front_n, front_n, front_n, strand_dir, strand_dir, strand_dir, 1.0,
                        [0.0, v0], [1.0, v1], [0.0, v1], TRI_FLAG_DOUBLE_SIDED, hmat_id,
                    );
                }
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
            (mid_lin[0] * 1.95).clamp(0.85, 1.55),
            (mid_lin[1] * 1.95).clamp(0.85, 1.55),
            (mid_lin[2] * 1.95).clamp(0.85, 1.55),
        ];
        // Grounded neutral studio cyclorama floor plane at character foot sole for crisp contact shadows.
        let floor_y = if bmin[1].is_finite() { bmin[1] - 0.0005 } else { -0.0005 };
        let floor_mat = rt_scene.add_material(GpuRtMaterial::metallic_roughness(
            [
                (mid_lin[0] * 1.32).clamp(0.55, 0.96),
                (mid_lin[1] * 1.32).clamp(0.55, 0.96),
                (mid_lin[2] * 1.32).clamp(0.55, 0.96),
            ],
            0.0,
            0.88,
        ));
        rt_scene.add_quad(
            [-3.5, floor_y, -3.5],
            [3.5, floor_y, -3.5],
            [3.5, floor_y, 3.5],
            [-3.5, floor_y, 3.5],
            floor_mat,
        );

        let scene_prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;
        let t_bvh = std::time::Instant::now();
        rt_scene.build_bvh().map_err(|e| format!("BVH build failed: {e}"))?;
        let bvh_prep_ms = t_bvh.elapsed().as_secs_f64() * 1e3;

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
            hdri_intensity: 0.92,
            hdri_rotation_rad: 0.0,
            ..RtEnvironment::default()
        };

        let active_light_count = rt_scene.lights.len() + 1;
        Ok(Self {
            triangle_count: rt_scene.triangles.len(),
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
            usd_load_ms: 0.0,
            scene_prep_ms,
            bvh_prep_ms,
        })
    }

    /// Executes the unified GPU or CPU path tracer with optional `JointATrousDenoiser` and OCIO ACES 2.0 / Khronos.
    pub fn render(&mut self, params: &RtJobParams) -> Result<RtJobOutput, String> {
        let aspect = f64::from(params.width.max(1)) / f64::from(params.height.max(1));
        let rt_cam: RtCamera = self.camera.to_rt_camera(aspect);

        let aces_ctx = match params.color_pipeline {
            ColorPipeline::OcioAces2 => Some(Aces2ColorContext::new(65)?),
            ColorPipeline::Khronos => None,
        };
        let khronos_lut = match (params.backend, params.color_pipeline) {
            (RenderBackend::Gpu, ColorPipeline::Khronos) => Some(bake_khronos_gpu_lut3d(65)?),
            _ => None,
        };
        let effective_denoiser = params.effective_denoiser_mode();
        let need_aovs = params.output_aovs || effective_denoiser != DenoiserMode::None;

        match params.backend {
            RenderBackend::Gpu => {
                let mut pt = GpuPathTracer::with_rt_backend(params.rt_backend)
                    .map_err(|e| format!("failed to initialize GpuPathTracer: {e}"))?;
                let adapter_name = format!("{} ({})", pt.adapter_name(), pt.backend());
                let t_up = std::time::Instant::now();
                pt.upload_scene(&mut self.rt_scene)
                    .map_err(|e| format!("GPU upload_scene failed: {e}"))?;
                let gpu_upload_ms = t_up.elapsed().as_secs_f64() * 1e3;
                let accel_stats = pt.last_accel_build_stats().unwrap_or_default();

                if self.env.hdri_enabled
                    && let Some(ref hdri) = self.gpu_hdri
                {
                    pt.set_hdri_env(Some(hdri))
                        .map_err(|e| format!("GPU set_hdri_env failed: {e}"))?;
                }

                let tone_map = if let Some(ref ctx) = aces_ctx {
                    pt.set_lut3d(Some(&ctx.gpu_lut))
                        .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                    RtToneMapMode::Lut3D
                } else if let Some(ref klut) = khronos_lut {
                    pt.set_lut3d(Some(klut))
                        .map_err(|e| format!("GPU set_lut3d failed: {e}"))?;
                    RtToneMapMode::Lut3D
                } else {
                    RtToneMapMode::AcesFilmic
                };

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
                };
                let t_trace_all = std::time::Instant::now();
                let out = pt
                    .render_with_options(&rt_cam, &self.env, &rt_options)
                    .map_err(|e| format!("GPU render failed: {e}"))?;
                let total_gpu_exec_ms = t_trace_all.elapsed().as_secs_f64() * 1e3;
                let readback_ms = (total_gpu_exec_ms - out.wall_ms).max(0.0);
                let raw_hdr = out.hdr_rgba32f.unwrap_or_default();
                let albedo_aov = out.albedo_aov;
                let normal_aov = out.normal_aov;

                let (
                    hdr,
                    display_rgba8,
                    noisy_hdr_rgba32f,
                    denoise_ms,
                    display_encode_ms,
                    denoiser_used,
                    denoiser_reason,
                ) = if effective_denoiser != DenoiserMode::None {
                    let (denoised_hdr, d_ms, used, reason) = denoise_hdr_with_mode(
                        out.width,
                        out.height,
                        &raw_hdr,
                        albedo_aov.as_deref(),
                        normal_aov.as_deref(),
                        effective_denoiser,
                    )?;
                    let t_disp = std::time::Instant::now();
                    let disp = encode_display_rgba8(
                        out.width,
                        out.height,
                        &denoised_hdr,
                        params.color_pipeline,
                        aces_ctx.as_ref(),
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
                    triangle_count: self.triangle_count,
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
                        usd_load_ms: self.usd_load_ms,
                        scene_prep_ms: self.scene_prep_ms,
                        bvh_prep_ms: self.bvh_prep_ms,
                        gpu_upload_ms,
                        trace_ms: out.wall_ms,
                        readback_ms,
                        denoise_ms,
                        display_encode_ms,
                    },
                    output_sha256,
                    camera_count: self.authored_camera_count.max(1),
                    light_count: self.active_light_count,
                    display_rgba8,
                    hdr_rgba32f: hdr,
                    noisy_hdr_rgba32f,
                    albedo_aov: if params.output_aovs { albedo_aov } else { None },
                    normal_aov: if params.output_aovs { normal_aov } else { None },
                })
            }
            RenderBackend::Cpu => {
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
                };
                let gpu_hdri_ref = if self.env.hdri_enabled {
                    self.gpu_hdri.as_ref()
                } else {
                    None
                };
                let out = cpu_trace_scene_with_options(
                    &mut self.rt_scene,
                    &rt_cam,
                    &self.env,
                    gpu_hdri_ref,
                    None,
                    &rt_options,
                )
                .map_err(|e| format!("CPU render failed: {e}"))?;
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
                    let (denoised_hdr, d_ms, used, reason) = denoise_hdr_with_mode(
                        out.width,
                        out.height,
                        &raw_hdr,
                        albedo_aov.as_deref(),
                        normal_aov.as_deref(),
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
                    aces_ctx.as_ref(),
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
                    adapter_name: "cpu_trace_scene + OCIO2.6 parallel".to_owned(),
                    color_pipeline: params.color_pipeline,
                    triangle_count: self.triangle_count,
                    total_rays: out.total_rays,
                    wall_ms,
                    mrays_per_sec,
                    peak_rss_mib: peak_rss_mib(),
                    accel_stats: AccelBuildStats {
                        backend: RayTracingBackend::ComputeBvh,
                        tri_count: self.triangle_count as u32,
                        ..AccelBuildStats::default()
                    },
                    denoised: effective_denoiser != DenoiserMode::None,
                    denoiser_used,
                    denoiser_reason,
                    denoise_ms,
                    stage_timings: StageTimings {
                        usd_load_ms: self.usd_load_ms,
                        scene_prep_ms: self.scene_prep_ms,
                        bvh_prep_ms: self.bvh_prep_ms,
                        gpu_upload_ms: 0.0,
                        trace_ms: out.wall_ms,
                        readback_ms: 0.0,
                        denoise_ms,
                        display_encode_ms: color_ms,
                    },
                    output_sha256,
                    camera_count: self.authored_camera_count.max(1),
                    light_count: self.active_light_count,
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

fn flatten_rgba32f(buf: &[[f32; 4]]) -> Vec<f32> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for p in buf {
        out.extend_from_slice(p);
    }
    out
}

fn denoise_hdr_with_mode(
    width: u32,
    height: u32,
    beauty_rgba32f: &[[f32; 4]],
    albedo_rgba32f: Option<&[[f32; 4]]>,
    normal_rgba32f: Option<&[[f32; 4]]>,
    mode: DenoiserMode,
) -> Result<(Vec<[f32; 4]>, f64, String, String), String> {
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

    let beauty_flat = flatten_rgba32f(beauty_rgba32f);
    let albedo_flat = albedo_rgba32f.map(flatten_rgba32f);
    let normal_flat = normal_rgba32f.map(flatten_rgba32f);
    let input = DenoiseInput {
        width,
        height,
        beauty_rgba32f: &beauty_flat,
        albedo: albedo_flat.as_deref().map(AovBuffer::rgba32f),
        normal: normal_flat.as_deref().map(AovBuffer::rgba32f),
        temporal_variance: None,
        prev_denoised_rgba32f: None,
    };

    let t0 = std::time::Instant::now();
    let (denoised, used_label, reason) = match mode {
        DenoiserMode::None => unreachable!(),
        DenoiserMode::ATrous => {
            let d = JointATrousDenoiser::default();
            let out = d
                .denoise(&input)
                .map_err(|e| format!("JointATrousDenoiser failed: {e}"))?;
            (
                out,
                "joint-atrous".to_owned(),
                "explicit JointATrousDenoiser requested".to_owned(),
            )
        }
        DenoiserMode::OidnCuda => {
            let d = OidnDenoiser::discover(OidnConfig {
                device: OidnDevicePreference::Cuda,
                ..OidnConfig::default()
            })
            .map_err(|e| format!("OIDN 2.5.1 CUDA unavailable: {e}"))?;
            let out = d
                .denoise(&input)
                .map_err(|e| format!("OIDN 2.5.1 CUDA denoise failed: {e}"))?;
            (
                out,
                "oidn-cuda".to_owned(),
                format!("explicit OIDN 2.5.1 CUDA ({})", d.device_description()),
            )
        }
        DenoiserMode::OidnCpu => {
            let d = OidnDenoiser::discover(OidnConfig {
                device: OidnDevicePreference::Cpu,
                ..OidnConfig::default()
            })
            .map_err(|e| format!("OIDN 2.5.1 CPU unavailable: {e}"))?;
            let out = d
                .denoise(&input)
                .map_err(|e| format!("OIDN 2.5.1 CPU denoise failed: {e}"))?;
            (
                out,
                "oidn-cpu".to_owned(),
                format!("explicit OIDN 2.5.1 CPU ({})", d.device_description()),
            )
        }
        DenoiserMode::Auto => {
            let selector = DenoiserSelector::probe_runtime();
            let workload = DenoiserWorkload {
                width,
                height,
                frame_count: 1,
                has_albedo: albedo_flat.is_some(),
                has_normal: normal_flat.is_some(),
                has_temporal_history: false,
                prefer_quality: true,
            };
            let (decision, denoiser) = selector.select_and_build(workload, OidnConfig::default());
            match denoiser.denoise(&input) {
                Ok(out) => (out, backend_label(decision.backend).to_owned(), decision.reason),
                Err(err) if decision.backend != DenoiserBackendKind::JointATrous => {
                    let fallback = JointATrousDenoiser::default();
                    let out = fallback
                        .denoise(&input)
                        .map_err(|e| format!("JointATrous fallback failed after `{err}`: {e}"))?;
                    (
                        out,
                        "joint-atrous".to_owned(),
                        format!(
                            "{} runtime denoise failed ({err}); fell back to JointATrousDenoiser",
                            backend_label(decision.backend)
                        ),
                    )
                }
                Err(err) => {
                    return Err(format!(
                        "denoiser `{}` failed: {err}",
                        backend_label(decision.backend)
                    ));
                }
            }
        }
    };
    let denoise_ms = t0.elapsed().as_secs_f64() * 1e3;

    let mut rgba = Vec::with_capacity(px);
    for (idx, chunk) in denoised.rgba32f.as_chunks::<4>().0.iter().enumerate() {
        let mut p = *chunk;
        p[3] = beauty_rgba32f[idx][3];
        rgba.push(p);
    }
    Ok((rgba, denoise_ms, used_label, reason))
}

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
        let opacity = ps.opacity.value().copied().unwrap_or(1.0);
        let ior = ps.ior.value().copied().unwrap_or(1.5).clamp(1.01, 2.5);
        if opacity < 0.5 && ps.opacity.texture().is_none() {
            return GpuRtMaterial::dielectric(base_color, ior);
        }
        let metallic = ps.metallic.value().copied().unwrap_or(0.0).clamp(0.0, 1.0);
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
    infer_material_from_prim_path(&spec.path)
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
    let h = sha256_hex(path.as_bytes());
    let b0 = u8::from_str_radix(&h[0..2], 16).unwrap_or(160);
    let b1 = u8::from_str_radix(&h[2..4], 16).unwrap_or(160);
    let b2 = u8::from_str_radix(&h[4..6], 16).unwrap_or(160);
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
        // Soft neutral taupe-ash root (v=0..0.22) ramping smoothly to neutral luminance multiplier (1.0)
        // so strand base_color controls champagne-blonde hue without double-multiplying yellow/orange chroma.
        let root_blend = ((t / 0.22).clamp(0.0, 1.0)).powf(0.75);
        let r = 0.72 + (1.00 - 0.72) * root_blend;
        let g = 0.70 + (0.98 - 0.70) * root_blend;
        let b = 0.67 + (0.95 - 0.67) * root_blend;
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
